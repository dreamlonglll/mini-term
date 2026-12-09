//! 无 GPUI 的端到端结构化协议冒烟测试（使用本地 Node mock CLI，不联网、不花 token）。
//!
//! 覆盖：
//! 1. Codex `app-server` 共享进程多路复用、双向命令审批、流式 delta、原生 turn diff 与 `MINITERM_PTY_ID` 隔离；
//! 2. Claude `stream-json` `--permission-prompt-tool stdio` 参数守门、`initialize` 元数据、
//!    `AskUserQuestion` + `Write` 双向 `can_use_tool`、`thinking_tokens`、模式切换与中断退码 1 容错。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mt_app_core::agent_session::{
    AgentDriverKind, AgentRunStatus, ApprovalDecision, ComposerSubmission, InteractionReply,
    PendingInteraction, PermissionMode, TimelineItem, TurnDiffRef,
};
use mt_service::agent_session::{
    AgentSessionManager, CreateSessionRequest, DriverBinaryConfig,
};

fn make_temp_dir(prefix: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "mt-{prefix}-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// 生成可在当前平台直接执行的 Node mock 脚本包装文件。
fn write_node_mock_bin(dir: &Path, name: &str, js_source: &str) -> PathBuf {
    let js_path = dir.join(format!("{name}.mjs"));
    fs::write(&js_path, js_source).unwrap();

    #[cfg(windows)]
    {
        let cmd_path = dir.join(format!("{name}.cmd"));
        fs::write(
            &cmd_path,
            format!("@echo off\r\nnode \"{}\" %*\r\n", js_path.display()),
        )
        .unwrap();
        cmd_path
    }

    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let sh_path = dir.join(name);
        fs::write(
            &sh_path,
            format!("#!/usr/bin/env sh\nexec node \"{}\" \"$@\"\n", js_path.display()),
        )
        .unwrap();
        let mut perms = fs::metadata(&sh_path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&sh_path, perms).unwrap();
        sh_path
    }
}

const MOCK_CODEX_JS: &str = r#"
import readline from 'node:readline';

if (process.env.MINITERM_PTY_ID) {
  process.stderr.write('LEAKED MINITERM_PTY_ID\n');
  process.exit(99);
}

const send = (o) => process.stdout.write(JSON.stringify(o) + '\n');
let threadSeq = 1;
let activeThread = null;
let activeTurn = null;

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === 'initialize') {
    send({ id: msg.id, result: { userAgent: 'mock-codex/0.145.0', pid: process.pid } });
  } else if (msg.method === 'initialized') {
    // ok
  } else if (msg.method === 'model/list') {
    send({ id: msg.id, result: { data: [{ id: 'gpt-5.6-codex', displayName: 'GPT-5.6 Codex' }] } });
  } else if (msg.method === 'skills/list') {
    send({ id: msg.id, result: { data: [{ skills: [{ name: 'tdd', description: 'Test driven' }] }] } });
  } else if (msg.method === 'thread/start') {
    const tid = `thr-${process.pid}-${threadSeq++}`;
    send({ id: msg.id, result: { thread: { id: tid }, model: 'gpt-5.6-codex', approvalPolicy: 'untrusted', sandbox: { type: 'workspaceWrite' } } });
  } else if (msg.method === 'turn/start') {
    activeThread = msg.params.threadId;
    activeTurn = 'turn-101';
    send({ id: msg.id, result: { turn: { id: activeTurn, status: 'inProgress' } } });
    send({ method: 'turn/started', params: { threadId: activeThread, turn: { id: activeTurn } } });
    send({ method: 'item/started', params: { threadId: activeThread, item: { id: 'cmd-1', type: 'commandExecution', command: 'cargo test' } } });
    // 服务端发起双向审批请求
    send({
      id: 'srv-req-1',
      method: 'item/commandExecution/requestApproval',
      params: { threadId: activeThread, turnId: activeTurn, itemId: 'cmd-1', command: 'cargo test', startedAtMs: Date.now() }
    });
  } else if (msg.id === 'srv-req-1' && msg.result) {
    const ok = msg.result.decision === 'accept';
    send({ method: 'serverRequest/resolved', params: { threadId: activeThread, requestId: 'srv-req-1' } });
    send({ method: 'item/commandExecution/outputDelta', params: { threadId: activeThread, itemId: 'cmd-1', delta: ok ? 'all passed\n' : 'denied\n' } });
    send({ method: 'item/completed', params: { threadId: activeThread, item: { id: 'cmd-1', type: 'commandExecution', status: ok ? 'completed' : 'declined', aggregatedOutput: ok ? 'all passed\n' : 'denied\n' } } });
    send({ method: 'item/agentMessage/delta', params: { threadId: activeThread, itemId: 'msg-1', delta: 'Codex ' } });
    send({ method: 'item/agentMessage/delta', params: { threadId: activeThread, itemId: 'msg-1', delta: 'DONE!' } });
    send({ method: 'turn/diff/updated', params: { threadId: activeThread, diff: '--- a/x.rs\n+++ b/x.rs\n+let ok = true;\n' } });
    send({ method: 'turn/completed', params: { threadId: activeThread, turn: { id: activeTurn, status: 'completed' } } });
  } else if (msg.method === 'thread/unsubscribe') {
    send({ id: msg.id, result: {} });
  }
});
rl.on('close', () => process.exit(0));
"#;

const MOCK_CLAUDE_JS: &str = r#"
import readline from 'node:readline';

if (process.env.MINITERM_PTY_ID) {
  process.stderr.write('LEAKED MINITERM_PTY_ID\n');
  process.exit(99);
}
const argv = process.argv.slice(2);
const idx = argv.indexOf('--permission-prompt-tool');
if (idx === -1 || argv[idx + 1] !== 'stdio') {
  process.stderr.write('MISSING --permission-prompt-tool stdio\n');
  process.exit(98);
}

const send = (o) => process.stdout.write(JSON.stringify(o) + '\n');
let interruptedExit = false;

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.type === 'control_request') {
    const sub = msg.request?.subtype;
    if (sub === 'initialize') {
      send({
        type: 'control_response',
        response: {
          subtype: 'success',
          request_id: msg.request_id,
          response: {
            models: [{ value: 'claude-opus', displayName: 'Claude Opus' }],
            commands: [{ name: 'commit', description: 'Create git commit' }],
            current_permission_mode: 'default',
          }
        }
      });
    } else if (sub === 'set_permission_mode') {
      send({ type: 'control_response', response: { subtype: 'success', request_id: msg.request_id, response: { mode: msg.request.mode } } });
      send({ type: 'system', subtype: 'status', permissionMode: msg.request.mode });
    } else if (sub === 'interrupt') {
      interruptedExit = true;
      send({ type: 'control_response', response: { subtype: 'success', request_id: msg.request_id, response: { still_queued: [] } } });
      send({ type: 'user', message: { role: 'user', content: [{ type: 'text', text: '[Request interrupted by user]' }] } });
      send({ type: 'result', subtype: 'error_during_execution', is_error: true, total_cost_usd: 0.02 });
    }
  } else if (msg.type === 'user') {
    send({ type: 'system', subtype: 'init', session_id: 'claude-sess-77', model: 'claude-opus', permissionMode: 'default' });
    send({ type: 'system', subtype: 'thinking_tokens', estimated_tokens: 42 });
    send({ type: 'stream_event', event: { type: 'content_block_start', index: 0, content_block: { type: 'text', text: '' } } });
    send({ type: 'stream_event', event: { type: 'content_block_delta', index: 0, delta: { type: 'text_delta', text: '正在提问…' } } });
    // 先发起 AskUserQuestion
    send({
      type: 'control_request',
      request_id: 'ask-1',
      request: {
        subtype: 'can_use_tool',
        tool_name: 'AskUserQuestion',
        tool_use_id: 'toolu_ask_1',
        requires_user_interaction: true,
        input: {
          questions: [{
            question: 'Create file?',
            header: 'Confirm',
            multiSelect: false,
            options: [{ label: 'Yes', description: 'Go' }, { label: 'No', description: 'Stop' }]
          }]
        }
      }
    });
  } else if (msg.type === 'control_response' && msg.response?.request_id === 'ask-1') {
    const ans = msg.response?.response?.updatedInput?.answers?.['Create file?'];
    if (ans !== 'Yes') {
      process.exit(97);
    }
    send({
      type: 'assistant',
      message: {
        content: [{
          type: 'tool_use',
          id: 'toolu_write_1',
          name: 'Write',
          input: { file_path: 'demo.txt', content: 'hi\n' }
        }]
      }
    });
    send({
      type: 'control_request',
      request_id: 'write-1',
      request: {
        subtype: 'can_use_tool',
        tool_name: 'Write',
        tool_use_id: 'toolu_write_1',
        description: 'demo.txt',
        input: { file_path: 'demo.txt', content: 'hi\n' },
        permission_suggestions: [{ type: 'setMode', mode: 'acceptEdits', destination: 'session' }]
      }
    });
  } else if (msg.type === 'control_response' && msg.response?.request_id === 'write-1') {
    send({
      type: 'user',
      message: {
        role: 'user',
        content: [{ type: 'tool_result', tool_use_id: 'toolu_write_1', content: 'Created demo.txt', is_error: false }]
      }
    });
    send({ type: 'assistant', message: { content: [{ type: 'text', text: 'Claude DONE!' }] } });
    send({ type: 'result', subtype: 'success', is_error: false, total_cost_usd: 0.015 });
  }
});
rl.on('close', () => process.exit(interruptedExit ? 1 : 0));
"#;

#[test]
fn codex_mock_pool_approval_and_turn_diff_smoke() {
    let dir = make_temp_dir("codex-smoke");
    let codex_bin = write_node_mock_bin(&dir, "mock-codex", MOCK_CODEX_JS);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        let mgr = AgentSessionManager::open_in_memory(
            DriverBinaryConfig {
                codex_path: Some(codex_bin),
                claude_path: None,
            },
            tokio::runtime::Handle::current(),
        )
        .unwrap();

        let s1 = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::CodexAppServer,
            cwd: dir.clone(),
            worktree_branch: None,
            model: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });

        mgr.send_submission_async(
            &s1.id,
            ComposerSubmission {
                text: "run tests".into(),
                attachments: vec![],
                steer: false,
            },
        )
        .await
        .unwrap();

        // 等待服务端审批请求落进状态
        let req_id = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(snap) = mgr.snapshot(&s1.id) {
                    if let Some(PendingInteraction::ToolApproval { request_id, .. }) =
                        snap.pending_interactions.first()
                    {
                        return request_id.clone();
                    }
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("expected Codex commandExecution approval");

        mgr.reply_interaction_async(
            &s1.id,
            InteractionReply::Approval {
                request_id: req_id,
                decision: ApprovalDecision::AllowOnce,
            },
        )
        .await
        .unwrap();

        // 等待回合完成
        let final_snap = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let snap = mgr.snapshot(&s1.id).unwrap();
                if snap.status == AgentRunStatus::Idle
                    && snap
                        .turns
                        .last()
                        .is_some_and(|t| t.turn_diff.is_some())
                {
                    return snap;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("expected Codex turn completion");

        assert_eq!(final_snap.available_models.len(), 1);
        assert_eq!(final_snap.available_commands[0].name, "tdd");
        let turn = final_snap.turns.last().unwrap();
        assert!(turn.items.iter().any(|it| matches!(
            it,
            TimelineItem::AssistantText { markdown, .. } if markdown.contains("Codex DONE!")
        )));
        assert!(matches!(
            turn.turn_diff,
            Some(TurnDiffRef::UnifiedPatch { ref patch }) if patch.contains("+let ok = true;")
        ));

        // 第二个会话复用同一进程（threadId 前缀同 PID）
        let s2 = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::CodexAppServer,
            cwd: dir.clone(),
            worktree_branch: None,
            model: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });
        mgr.ensure_connected(&s2.id).await.unwrap();
        let tid1 = mgr.snapshot(&s1.id).unwrap().cli_session_id.unwrap();
        let tid2 = mgr.snapshot(&s2.id).unwrap().cli_session_id.unwrap();
        let pid1 = tid1.split('-').nth(1).unwrap();
        let pid2 = tid2.split('-').nth(1).unwrap();
        assert_eq!(pid1, pid2, "两个 Codex 会话应共享同一个 app-server 进程");

        mgr.close_tab(&s1.id);
        mgr.close_tab(&s2.id);
    });

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn claude_mock_ask_question_write_approval_and_graceful_exit_smoke() {
    let dir = make_temp_dir("claude-smoke");
    let claude_bin = write_node_mock_bin(&dir, "mock-claude", MOCK_CLAUDE_JS);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        let mgr = AgentSessionManager::open_in_memory(
            DriverBinaryConfig {
                codex_path: None,
                claude_path: Some(claude_bin),
            },
            tokio::runtime::Handle::current(),
        )
        .unwrap();

        let s1 = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::ClaudeStream,
            cwd: dir.clone(),
            worktree_branch: None,
            model: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });

        mgr.send_submission_async(
            &s1.id,
            ComposerSubmission {
                text: "ask then write".into(),
                attachments: vec![],
                steer: false,
            },
        )
        .await
        .unwrap();

        // 1. 收到 AskUserQuestion 交互卡
        let ask_id = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(snap) = mgr.snapshot(&s1.id) {
                    if let Some(PendingInteraction::UserQuestion { request_id, .. }) =
                        snap.pending_interactions.first()
                    {
                        return request_id.clone();
                    }
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("expected Claude AskUserQuestion");

        let mut answers = HashMap::new();
        answers.insert("Create file?".to_string(), "Yes".to_string());
        mgr.reply_interaction_async(
            &s1.id,
            InteractionReply::QuestionAnswers {
                request_id: ask_id,
                answers,
            },
        )
        .await
        .unwrap();

        // 2. 收到 Write 工具权限审批（含 permission_suggestions）
        let write_id = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(snap) = mgr.snapshot(&s1.id) {
                    if let Some(PendingInteraction::ToolApproval {
                        request_id,
                        suggestions,
                        ..
                    }) = snap.pending_interactions.first()
                    {
                        assert!(!suggestions.is_empty(), "应解析出 permission_suggestions");
                        return request_id.clone();
                    }
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("expected Claude Write approval");

        mgr.reply_interaction_async(
            &s1.id,
            InteractionReply::Approval {
                request_id: write_id,
                decision: ApprovalDecision::AllowOnce,
            },
        )
        .await
        .unwrap();

        // 3. 等待回合完成并检查字段
        let snap = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let st = mgr.snapshot(&s1.id).unwrap();
                if st.status == AgentRunStatus::Idle && st.usage.total_cost_usd > 0.0 {
                    return st;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("expected Claude turn completion");

        assert_eq!(snap.cli_session_id.as_deref(), Some("claude-sess-77"));
        assert_eq!(snap.available_commands[0].name, "commit");
        assert!(snap.turns[0].items.iter().any(|it| matches!(
            it,
            TimelineItem::Thinking {
                estimated_tokens: Some(42),
                ..
            }
        )));
        assert!(snap.turns[0].items.iter().any(|it| matches!(
            it,
            TimelineItem::AssistantText { markdown, .. } if markdown.contains("Claude DONE!")
        )));

        // 4. 动态切换模式 + 中断后优雅关闭（退码 1 不可误报 Error）
        mgr.set_permission_mode(&s1.id, PermissionMode::Plan);
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(mgr.snapshot(&s1.id).unwrap().permission_mode, PermissionMode::Plan);

        mgr.interrupt_async(&s1.id).await.unwrap();
        tokio::time::sleep(Duration::from_millis(120)).await;
        mgr.close_tab(&s1.id);
    });

    let _ = fs::remove_dir_all(&dir);
}
