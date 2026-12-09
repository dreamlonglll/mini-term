//! 无 GPUI 的端到端结构化协议冒烟测试（使用本地 Node mock CLI，不联网、不花 token）。
//!
//! 覆盖：
//! 1. Codex `app-server` 共享进程多路复用、双向命令审批、流式 delta、原生 turn diff、推理强度下发与 `MINITERM_PTY_ID` 隔离；
//! 2. Claude `stream-json` `--permission-prompt-tool stdio` 参数守门、`initialize` 元数据、
//!    `AskUserQuestion` + `Write` 双向 `can_use_tool`、`thinking_tokens`、运行中动态切模型/推理强度/模式与中断退码 1 容错；
//! 3. Antigravity (`agy acp`) 共享进程池、动态 `configOptions`（含 `gemini-4-hydrogen` 模型与 `thought_level` 随模型显隐）、
//!    `available_commands_update`、`session/request_permission` 双向审批、流式思考/工具/文本与回合用量。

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
    send({
      id: msg.id,
      result: {
        data: [{
          id: 'gpt-5.6-codex',
          displayName: 'GPT-5.6 Codex',
          defaultReasoningEffort: 'medium',
          supportedReasoningEfforts: [
            { reasoningEffort: 'low', description: 'Fast' },
            { reasoningEffort: 'medium', description: 'Balanced' },
            { reasoningEffort: 'high', description: 'Deep' }
          ]
        }]
      }
    });
  } else if (msg.method === 'skills/list') {
    send({ id: msg.id, result: { data: [{ skills: [{ name: 'tdd', description: 'Test driven' }] }] } });
  } else if (msg.method === 'thread/start') {
    const tid = `thr-${process.pid}-${threadSeq++}`;
    send({ id: msg.id, result: { thread: { id: tid }, model: 'gpt-5.6-codex', reasoningEffort: 'medium', approvalPolicy: 'untrusted', sandbox: { type: 'workspaceWrite' } } });
  } else if (msg.method === 'turn/start') {
    activeThread = msg.params.threadId;
    activeTurn = 'turn-101';
    if (msg.params.effort && msg.params.effort !== 'high' && msg.params.effort !== 'medium') {
      process.stderr.write('UNEXPECTED EFFORT: ' + msg.params.effort + '\n');
      process.exit(96);
    }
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
            models: [
              {
                value: 'opus',
                resolvedModel: 'claude-opus-5-5',
                displayName: 'Opus',
                supportsEffort: true,
                supportedEffortLevels: ['low', 'medium', 'high', 'xhigh', 'max']
              },
              {
                value: 'sonnet',
                resolvedModel: 'claude-sonnet-5-5',
                displayName: 'Sonnet',
                supportsEffort: true,
                supportedEffortLevels: ['low', 'medium', 'high']
              }
            ],
            commands: [{ name: 'commit', description: 'Create git commit' }],
            current_permission_mode: 'default',
          }
        }
      });
    } else if (sub === 'set_model') {
      const resolved = msg.request.model === 'sonnet' ? 'claude-sonnet-5-5' : 'claude-opus-5-5';
      send({ type: 'control_response', response: { subtype: 'success', request_id: msg.request_id, response: { model: resolved } } });
    } else if (sub === 'apply_flag_settings') {
      send({ type: 'control_response', response: { subtype: 'success', request_id: msg.request_id } });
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
    send({ type: 'system', subtype: 'init', session_id: 'claude-sess-77', model: 'claude-opus-5-5', permissionMode: 'default' });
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

const MOCK_AGY_ACP_JS: &str = r#"
import readline from 'node:readline';

if (process.env.MINITERM_PTY_ID) {
  process.stderr.write('LEAKED MINITERM_PTY_ID\n');
  process.exit(99);
}
if (process.argv[2] !== 'acp') {
  process.stderr.write('EXPECTED acp SUBCOMMAND\n');
  process.exit(98);
}

const send = (o) => process.stdout.write(JSON.stringify(o) + '\n');
let sessSeq = 1;
const sessions = new Map();

function buildConfigOptions(st) {
  const opts = [
    {
      id: 'model',
      name: 'Model',
      category: 'model',
      type: 'select',
      currentValue: st.model,
      options: [
        { value: 'gemini-4-neon', name: 'Gemini 4 Neon' },
        { value: 'gemini-4-hydrogen', name: 'Gemini 4 Hydrogen' },
        { value: 'gemini-pro-orchestrator-neon', name: 'Orchestrator (Neon)' }
      ]
    }
  ];
  if (st.model !== 'gemini-pro-orchestrator-neon') {
    opts.push({
      id: 'thought_level',
      name: 'Thinking Level',
      category: 'thought_level',
      type: 'select',
      currentValue: st.effort,
      options: [
        { value: 'low', name: 'Low' },
        { value: 'medium', name: 'Medium' },
        { value: 'high', name: 'High' },
        { value: 'xhigh', name: 'Extra' }
      ]
    });
  }
  opts.push({
    id: 'mode',
    name: 'Mode',
    category: 'mode',
    type: 'select',
    currentValue: st.mode,
    options: [
      { value: 'default', name: 'Default' },
      { value: 'accept-edits', name: 'Accept edits' },
      { value: 'auto', name: 'Auto' },
      { value: 'plan', name: 'Plan' }
    ]
  });
  return opts;
}

const pendingPrompts = new Map();

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === 'initialize') {
    send({
      jsonrpc: '2.0',
      id: msg.id,
      result: {
        protocolVersion: 1,
        agentCapabilities: { loadSession: true, promptCapabilities: { image: true } },
        agentInfo: { name: 'Mock Antigravity ACP', version: '1.5.27' }
      }
    });
  } else if (msg.method === 'session/new') {
    const sid = `agy-${process.pid}-${sessSeq++}`;
    const st = { model: 'gemini-4-neon', effort: 'high', mode: 'default' };
    sessions.set(sid, st);
    send({
      jsonrpc: '2.0',
      id: msg.id,
      result: { sessionId: sid, configOptions: buildConfigOptions(st) }
    });
    send({
      jsonrpc: '2.0',
      method: 'session/update',
      params: {
        sessionId: sid,
        update: {
          sessionUpdate: 'available_commands_update',
          availableCommands: [{ name: 'plan', description: 'Plan carefully' }]
        }
      }
    });
  } else if (msg.method === 'session/set_config_option') {
    const { sessionId, configId, value } = msg.params;
    const st = sessions.get(sessionId);
    if (st) {
      if (configId === 'model') st.model = value;
      if (configId === 'thought_level') st.effort = value;
      if (configId === 'mode') st.mode = value;
    }
    const cfg = buildConfigOptions(st);
    send({ jsonrpc: '2.0', id: msg.id, result: { configOptions: cfg } });
    send({
      jsonrpc: '2.0',
      method: 'session/update',
      params: { sessionId, update: { sessionUpdate: 'config_option_update', configOptions: cfg } }
    });
  } else if (msg.method === 'session/prompt') {
    const { sessionId } = msg.params;
    const st = sessions.get(sessionId);
    if (st.model !== 'gemini-4-hydrogen' || st.effort !== 'xhigh') {
      process.stderr.write(`EXPECTED gemini-4-hydrogen/xhigh got ${st.model}/${st.effort}\n`);
      process.exit(95);
    }
    pendingPrompts.set('perm-1', { promptRpcId: msg.id, sessionId });
    send({
      jsonrpc: '2.0',
      method: 'session/update',
      params: {
        sessionId,
        update: { sessionUpdate: 'agent_thought_chunk', content: { type: 'text', text: 'Checking command…' } }
      }
    });
    send({
      jsonrpc: '2.0',
      method: 'session/update',
      params: {
        sessionId,
        update: {
          sessionUpdate: 'tool_call',
          toolCallId: 'call_agy_1',
          name: 'run_command',
          kind: 'execute',
          title: 'echo ok',
          status: 'in_progress',
          rawInput: { CommandLine: 'echo ok' }
        }
      }
    });
    send({
      jsonrpc: '2.0',
      id: 'perm-1',
      method: 'session/request_permission',
      params: {
        sessionId,
        toolCall: {
          toolCallId: 'call_agy_1',
          name: 'run_command',
          kind: 'execute',
          title: 'echo ok',
          rawInput: { CommandLine: 'echo ok' }
        },
        options: [
          { optionId: 'allow', name: 'Allow', kind: 'allow_once' },
          { optionId: 'deny', name: 'Deny', kind: 'reject_once' }
        ]
      }
    });
  } else if (msg.id === 'perm-1' && msg.result) {
    const ctx = pendingPrompts.get('perm-1');
    pendingPrompts.delete('perm-1');
    const allowed = msg.result?.outcome?.outcome === 'selected' && msg.result?.outcome?.optionId === 'allow';
    send({
      jsonrpc: '2.0',
      method: 'session/update',
      params: {
        sessionId: ctx.sessionId,
        update: {
          sessionUpdate: 'tool_call_update',
          toolCallId: 'call_agy_1',
          name: 'run_command',
          status: allowed ? 'completed' : 'failed',
          rawOutput: allowed ? 'ok\n' : 'denied\n'
        }
      }
    });
    send({
      jsonrpc: '2.0',
      method: 'session/update',
      params: {
        sessionId: ctx.sessionId,
        update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: 'Agy DONE!' } }
      }
    });
    send({
      jsonrpc: '2.0',
      id: ctx.promptRpcId,
      result: {
        stopReason: 'end_turn',
        usage: { inputTokens: 1200, outputTokens: 34, cachedReadTokens: 200 }
      }
    });
  } else if (msg.method === 'session/close') {
    sessions.delete(msg.params.sessionId);
    send({ jsonrpc: '2.0', id: msg.id, result: {} });
  }
});
rl.on('close', () => process.exit(0));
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
                agy_path: None,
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
            effort: Some("high".into()),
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
        assert_eq!(final_snap.available_efforts.len(), 3);
        assert!(final_snap.available_skills.iter().any(|s| s.name == "tdd"));
        assert!(final_snap.available_commands.iter().any(|c| c.name == "compact"));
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
            effort: None,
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
                agy_path: None,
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
            effort: None,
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
        assert_eq!(snap.display_model_label().as_deref(), Some("Opus"));
        assert_eq!(snap.available_efforts.len(), 5);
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

        // 4. 动态切换模型 / 推理强度 / 模式 + 中断后优雅关闭（退码 1 不可误报 Error）
        mgr.set_model(&s1.id, "sonnet".into());
        mgr.set_effort(&s1.id, "high".into());
        mgr.set_permission_mode(&s1.id, PermissionMode::Plan);
        tokio::time::sleep(Duration::from_millis(150)).await;
        let updated = mgr.snapshot(&s1.id).unwrap();
        assert_eq!(updated.display_model_label().as_deref(), Some("Sonnet"));
        assert_eq!(updated.reasoning_effort.as_deref(), Some("high"));
        assert_eq!(updated.available_efforts.len(), 3);
        assert_eq!(updated.permission_mode, PermissionMode::Plan);

        mgr.interrupt_async(&s1.id).await.unwrap();
        tokio::time::sleep(Duration::from_millis(120)).await;
        mgr.close_tab(&s1.id);
    });

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn agy_mock_acp_config_switch_approval_and_pool_smoke() {
    let dir = make_temp_dir("agy-smoke");
    fs::create_dir_all(dir.join(".agents/skills/demo-release")).unwrap();
    fs::write(
        dir.join(".agents/skills/demo-release/SKILL.md"),
        "---\nname: demo-release\ndescription: Demo release checklist\n---\n",
    )
    .unwrap();
    let agy_bin = write_node_mock_bin(&dir, "mock-agy", MOCK_AGY_ACP_JS);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        let mgr = AgentSessionManager::open_in_memory(
            DriverBinaryConfig {
                codex_path: None,
                claude_path: None,
                agy_path: Some(agy_bin),
            },
            tokio::runtime::Handle::current(),
        )
        .unwrap();

        let s1 = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::AgyAcp,
            cwd: dir.clone(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });

        mgr.ensure_connected(&s1.id).await.unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;

        let init_snap = mgr.snapshot(&s1.id).unwrap();
        assert_eq!(init_snap.display_model_label().as_deref(), Some("Gemini 4 Neon"));
        assert_eq!(init_snap.display_effort_label().as_deref(), Some("High"));
        assert_eq!(init_snap.available_models.len(), 3);
        assert_eq!(init_snap.available_efforts.len(), 4);
        assert_eq!(init_snap.available_commands[0].name, "plan");
        assert!(
            init_snap
                .available_skills
                .iter()
                .any(|s| s.name == "demo-release" && s.scope == "project")
        );

        // 切到不支持 thought_level 的 Orchestrator 模型时，available_efforts 应自动清空
        mgr.set_model(&s1.id, "gemini-pro-orchestrator-neon".into());
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let st = mgr.snapshot(&s1.id).unwrap();
                if st.model.as_deref() == Some("gemini-pro-orchestrator-neon")
                    && st.available_efforts.is_empty()
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("orchestrator model should clear available_efforts");

        // 切到 gemini-4-hydrogen + xhigh 后再发消息
        mgr.set_model(&s1.id, "gemini-4-hydrogen".into());
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let st = mgr.snapshot(&s1.id).unwrap();
                if st.model.as_deref() == Some("gemini-4-hydrogen")
                    && !st.available_efforts.is_empty()
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("gemini-4-hydrogen should restore available_efforts");

        mgr.set_effort(&s1.id, "xhigh".into());
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            mgr.snapshot(&s1.id).unwrap().display_effort_label().as_deref(),
            Some("Extra")
        );

        mgr.send_submission_async(
            &s1.id,
            ComposerSubmission {
                text: "run echo".into(),
                attachments: vec![],
                steer: false,
            },
        )
        .await
        .unwrap();

        // 收到 ACP session/request_permission 审批
        let perm_id = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(snap) = mgr.snapshot(&s1.id)
                    && let Some(PendingInteraction::ToolApproval { request_id, .. }) =
                        snap.pending_interactions.first()
                {
                    return request_id.clone();
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("expected Agy ACP permission request");

        mgr.reply_interaction_async(
            &s1.id,
            InteractionReply::Approval {
                request_id: perm_id,
                decision: ApprovalDecision::AllowOnce,
            },
        )
        .await
        .unwrap();

        // 等待回合完成
        let final_snap = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let snap = mgr.snapshot(&s1.id).unwrap();
                if snap.status == AgentRunStatus::Idle && snap.usage.input_tokens > 0 {
                    return snap;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("expected Agy ACP turn completion");

        assert_eq!(final_snap.usage.input_tokens, 1200);
        assert_eq!(final_snap.usage.output_tokens, 34);
        assert_eq!(final_snap.usage.cache_read_tokens, 200);
        let turn = final_snap.turns.last().unwrap();
        assert!(turn.items.iter().any(|it| matches!(
            it,
            TimelineItem::Thinking { text, finished: true, .. } if text.contains("Checking command")
        )));
        assert!(turn.items.iter().any(|it| matches!(
            it,
            TimelineItem::ToolCall { name, output_text, .. } if name == "run_command" && output_text.contains("ok")
        )));
        assert!(turn.items.iter().any(|it| matches!(
            it,
            TimelineItem::AssistantText { markdown, .. } if markdown.contains("Agy DONE!")
        )));

        // 第二个 Agy 会话复用同一个 agy acp 进程（sessionId 前缀同 PID）
        let s2 = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::AgyAcp,
            cwd: dir.clone(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });
        mgr.ensure_connected(&s2.id).await.unwrap();
        let sid1 = mgr.snapshot(&s1.id).unwrap().cli_session_id.unwrap();
        let sid2 = mgr.snapshot(&s2.id).unwrap().cli_session_id.unwrap();
        let pid1 = sid1.split('-').nth(1).unwrap();
        let pid2 = sid2.split('-').nth(1).unwrap();
        assert_eq!(pid1, pid2, "两个 Agy 会话应共享同一个 agy acp 进程");

        mgr.close_tab(&s1.id);
        mgr.close_tab(&s2.id);
    });

    let _ = fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "需要本机已安装并登录的 agy.exe（不发送对话，零 token 消耗）"]
fn agy_real_binary_handshake_and_switch_smoke() {
    let cwd = std::env::current_dir().unwrap();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        let mgr = AgentSessionManager::open_in_memory(
            DriverBinaryConfig::default(),
            tokio::runtime::Handle::current(),
        )
        .unwrap();

        let s = mgr.create_session(CreateSessionRequest {
            project_id: "real-p".into(),
            driver: AgentDriverKind::AgyAcp,
            cwd,
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });

        mgr.ensure_connected(&s.id).await.unwrap();
        let snap = mgr.snapshot(&s.id).unwrap();
        assert!(!snap.available_models.is_empty(), "应从真实 agy acp 拉到模型表");
        assert!(
            snap.available_models
                .iter()
                .any(|m| m.id == "gemini-4-hydrogen"),
            "模型表应包含 gemini-4-hydrogen，实际为: {:?}",
            snap.available_models
                .iter()
                .map(|m| &m.id)
                .collect::<Vec<_>>()
        );

        mgr.set_model(&s.id, "gemini-4-hydrogen".into());
        mgr.set_effort(&s.id, "high".into());
        tokio::time::sleep(Duration::from_millis(400)).await;

        let after = mgr.snapshot(&s.id).unwrap();
        assert_eq!(after.model.as_deref(), Some("gemini-4-hydrogen"));
        assert_eq!(after.display_model_label().as_deref(), Some("Gemini 4 Hydrogen"));
        assert_eq!(after.reasoning_effort.as_deref(), Some("high"));
        assert_eq!(after.display_effort_label().as_deref(), Some("High"));

        mgr.close_tab(&s.id);
        tokio::time::sleep(Duration::from_millis(150)).await;
    });
}
