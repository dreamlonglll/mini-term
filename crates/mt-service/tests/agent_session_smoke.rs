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
    AgentDriverKind, AgentRunStatus, ApprovalDecision, ComposerSubmission, GoalChange,
    GoalStatusChange, InteractionReply, PendingInteraction, PendingRewind, PermissionMode,
    TimelineItem, TurnDiffRef,
};
use mt_app_core::agent_session::{QueuedEditOutcome, ToolStatus};
use mt_service::agent_session::{
    AgentSessionManager, CreateSessionRequest, DriverBinaryConfig, QueuedEditStart,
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

/// 等 mock Claude 记下的提示建议暂停请求（按到达顺序）变成 `expected`。
async fn wait_suggest_pause_log(dir: &Path, expected: &[&str]) {
    let log = dir.join("suggest-pause.log");
    let read = || -> Vec<String> {
        fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    };
    let ok = tokio::time::timeout(Duration::from_secs(5), async {
        while read() != expected {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(ok.is_ok(), "暂停请求应为 {expected:?}，实际 {:?}", read());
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
            format!(
                "#!/usr/bin/env sh\nexec node \"{}\" \"$@\"\n",
                js_path.display()
            ),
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
    send({ method: 'item/completed', params: { threadId: activeThread, item: { id: 'cmd-1', type: 'commandExecution', status: ok ? 'completed' : 'declined', exitCode: ok ? 0 : 1, durationMs: 320, aggregatedOutput: ok ? 'all passed\n' : 'denied\n' } } });
    send({ method: 'item/agentMessage/delta', params: { threadId: activeThread, itemId: 'msg-1', delta: 'Codex ' } });
    send({ method: 'item/agentMessage/delta', params: { threadId: activeThread, itemId: 'msg-1', delta: 'DONE!' } });
    send({ method: 'turn/diff/updated', params: { threadId: activeThread, diff: '--- a/x.rs\n+++ b/x.rs\n+let ok = true;\n' } });
    send({ method: 'thread/tokenUsage/updated', params: { threadId: activeThread, tokenUsage: { modelContextWindow: 272000, last: { totalTokens: 48000, inputTokens: 42000, cachedInputTokens: 6000 }, total: { inputTokens: 42000, outputTokens: 1200, cachedInputTokens: 6000 } } } });
    send({ method: 'turn/completed', params: { threadId: activeThread, turn: { id: activeTurn, status: 'completed' } } });
  } else if (msg.method === 'thread/sample') {
    // 提示建议（R1#42）：只认刚结束的那个回合
    if (msg.params.expectedTurnId !== activeTurn || !msg.params.prompt.includes('NO_PREDICTION')) {
      process.stderr.write('UNEXPECTED SAMPLE: ' + JSON.stringify(msg.params) + '\n');
      process.exit(95);
    }
    send({ id: msg.id, result: { responseId: 'resp-1', text: ' Run the full test suite ' } });
  } else if (msg.method === 'thread/unsubscribe') {
    send({ id: msg.id, result: {} });
  }
});
rl.on('close', () => process.exit(0));
"#;

const MOCK_CLAUDE_JS: &str = r#"
import fs from 'node:fs';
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
let suggests = false;
// 提示建议的暂停态（宿主只给有人在看的会话生成），每次请求按到达顺序记进 cwd 下的日志
let suggestionsPaused = false;

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.type === 'control_request') {
    const sub = msg.request?.subtype;
    if (sub === 'initialize') {
      suggests = msg.request.promptSuggestions === true;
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
    } else if (sub === 'set_prompt_suggestions_paused') {
      // 只有 initialize 开了建议的进程才该收到暂停 / 恢复
      if (!suggests || typeof msg.request.paused !== 'boolean') process.exit(94);
      suggestionsPaused = msg.request.paused;
      fs.appendFileSync('suggest-pause.log', String(msg.request.paused) + '\n');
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
    // 真 CLI 每回合都发一条额度快照；allowed = 额度正常，不该出任何提示
    send({ type: 'rate_limit_event', rate_limit_info: { status: 'allowed', resetsAt: 1796871000, rateLimitType: 'five_hour', overageStatus: 'rejected', unifiedWindows: { five_hour: { utilization: 0.07 } } } });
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
        content: [
          {
            type: 'tool_use',
            id: 'toolu_todo_1',
            name: 'TodoWrite',
            input: { todos: [{ content: 'Create demo.txt', status: 'in_progress' }] }
          },
          {
            type: 'tool_use',
            id: 'toolu_sub_1',
            name: 'Task',
            input: { description: 'Inspect workspace' }
          },
          {
            type: 'tool_use',
            id: 'toolu_write_1',
            name: 'Write',
            input: { file_path: 'demo.txt', content: 'hi\n' }
          }
        ],
        // 真 CLI 的 assistant 带单次调用的 usage：这一刻的主线上下文 = 18000
        usage: { input_tokens: 2000, output_tokens: 300, cache_read_input_tokens: 15000, cache_creation_input_tokens: 1000 }
      }
    });
    send({
      type: 'assistant',
      parent_tool_use_id: 'toolu_sub_1',
      message: {
        content: [{
          type: 'tool_use',
          id: 'toolu_sub_read_1',
          name: 'Read',
          input: { file_path: 'README.md' }
        }],
        // 子代理自己的上下文，不能算到主线头上
        usage: { input_tokens: 500, output_tokens: 80, cache_read_input_tokens: 90000, cache_creation_input_tokens: 0 }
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
    // 主线最后一次调用：上下文 = 100 + 21900 + 1000 = 23000
    send({ type: 'assistant', message: { content: [{ type: 'text', text: 'Claude DONE!' }], usage: { input_tokens: 100, output_tokens: 350, cache_read_input_tokens: 21900, cache_creation_input_tokens: 1000 } } });
    send({
      type: 'result',
      subtype: 'success',
      is_error: false,
      total_cost_usd: 0.015,
      // 整回合所有调用（含子代理）的累计，按旧算法会得出 131500 的「上下文」
      usage: { input_tokens: 2600, output_tokens: 730, cache_read_input_tokens: 126900, cache_creation_input_tokens: 2000 },
      modelUsage: { 'claude-opus-5-5': { contextWindow: 200000 } }
    });
    // 提示建议（R1#42）：initialize 开了、没被暂停才发，在 result 之后
    if (suggests && !suggestionsPaused) {
      send({ type: 'prompt_suggestion', suggestion: 'Commit demo.txt', uuid: 'sugg-1', session_id: 'claude-sess-77' });
    }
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
      method: 'session/update',
      params: {
        sessionId: ctx.sessionId,
        update: { sessionUpdate: 'usage_update', used: 750, size: 1000000 }
      }
    });
    send({
      jsonrpc: '2.0',
      id: ctx.promptRpcId,
      result: {
        stopReason: 'end_turn',
        usage: { inputTokens: 1200, outputTokens: 34, cachedReadTokens: 200, contextWindow: 1000000 }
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
                pi_path: None,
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
                reply_to: None,
            },
        )
        .await
        .unwrap();

        // 等待服务端审批请求落进状态
        let req_id = tokio::time::timeout(Duration::from_secs(10), async {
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
                    && snap.turns.last().is_some_and(|t| t.turn_diff.is_some())
                {
                    return snap;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("expected Codex turn completion");

        assert_eq!(final_snap.available_models.len(), 1);
        assert_eq!(final_snap.usage.context_used_tokens, Some(48000));
        assert_eq!(final_snap.usage.context_window_tokens, Some(272000));
        assert_eq!(final_snap.available_efforts.len(), 3);
        assert!(final_snap.available_skills.iter().any(|s| s.name == "tdd"));
        assert!(
            final_snap
                .available_commands
                .iter()
                .any(|c| c.name == "compact")
        );
        let turn = final_snap.turns.last().unwrap();
        assert!(turn.items.iter().any(|it| matches!(
            it,
            TimelineItem::AssistantText { markdown, .. } if markdown.contains("Codex DONE!")
        )));
        assert!(turn.items.iter().any(|it| matches!(
            it,
            TimelineItem::ToolCall {
                id,
                exit_code: Some(0),
                duration_ms: Some(320),
                ..
            } if id == "cmd-1"
        )));
        assert!(matches!(
            turn.turn_diff,
            Some(TurnDiffRef::UnifiedPatch { ref patch }) if patch.contains("+let ok = true;")
        ));

        // 提示建议（R1#42）：没人在看的会话回合结束不问 `thread/sample`（不白花额度）……
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(
            mgr.snapshot(&s1.id).unwrap().prompt_suggestion.is_none(),
            "没人在看：不采样"
        );
        // ……有人来看了才补问这个回合，回包成了会话的建议
        mgr.set_prompt_suggestion_readers([s1.id.clone()]);
        let suggested = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(s) = mgr.snapshot(&s1.id).unwrap().prompt_suggestion {
                    return s;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("expected Codex prompt suggestion");
        assert_eq!(suggested.text, "Run the full test suite");
        assert_eq!(suggested.id, "resp-1");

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
    // 项目级 local 设置压过本机 ~/.claude/settings.json：上下文环分母取它的自动压缩窗口
    // （150k，低于 mock 上报的 200k 模型窗口，不被封顶），也让断言不随跑测试的机器变
    fs::create_dir_all(dir.join(".claude")).unwrap();
    fs::write(
        dir.join(".claude").join("settings.local.json"),
        r#"{ "modelSettings": { "claude-opus-5-5": { "autoCompactWindow": 150000 } } }"#,
    )
    .unwrap();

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
                pi_path: None,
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
        // 有人在看（宿主推进来的读者）：进程起来后不暂停建议
        mgr.set_prompt_suggestion_readers([s1.id.clone()]);

        mgr.send_submission_async(
            &s1.id,
            ComposerSubmission {
                text: "ask then write".into(),
                attachments: vec![],
                steer: false,
                reply_to: None,
            },
        )
        .await
        .unwrap();

        // 1. 收到 AskUserQuestion 交互卡
        let ask_id = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(snap) = mgr.snapshot(&s1.id)
                    && let Some(PendingInteraction::UserQuestion { request_id, .. }) =
                        snap.pending_interactions.first()
                {
                    return request_id.clone();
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

        // 2. 收到 Write 工具权限审批（请求带 permission_suggestions）。建议不单独成按钮
        // （orca 只给 Allow / Allow for this session / Deny），由驱动留着，「本会话允许」时按 session 范围回传
        let write_id = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(snap) = mgr.snapshot(&s1.id)
                    && let Some(PendingInteraction::ToolApproval {
                        request_id,
                        suggestions,
                        ..
                    }) = snap.pending_interactions.first()
                {
                    assert!(suggestions.is_empty(), "建议不该挂到卡片上成为单独按钮");
                    return request_id.clone();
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
                decision: ApprovalDecision::AllowForSession,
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
        // 上下文 = 主线最后一次调用的 usage，不是 result 的整回合累计，也不是子代理的
        assert_eq!(snap.usage.context_used_tokens, Some(23000));
        assert_eq!(snap.usage.context_window_tokens, Some(150000));
        // result 的累计照样进本回合 token 统计
        assert_eq!(snap.usage.cache_read_tokens, 126900);
        // 额度正常的 rate_limit_event 不出提示卡、不挂限流横幅
        assert!(snap.rate_limit_banner.is_none());
        // （回合里本来就有「已回答 / 已允许」这类审批提示，只排查限流相关的）
        let rate_notices: Vec<_> = snap
            .turns
            .iter()
            .flat_map(|t| t.items.iter())
            .filter_map(|it| match it {
                TimelineItem::SystemNotice {
                    text, notice_kind, ..
                } => Some(format!("{notice_kind:?}: {text}")),
                _ => None,
            })
            .filter(|n| {
                n.starts_with("RateLimited") || n.contains("allowed") || n.contains("limit")
            })
            .collect();
        assert!(
            rate_notices.is_empty(),
            "status=allowed 的 rate_limit_event 不应产生提示: {rate_notices:?}"
        );
        assert_eq!(snap.display_model_label().as_deref(), Some("Opus"));
        assert_eq!(snap.available_efforts.len(), 5);
        assert_eq!(snap.available_commands[0].name, "commit");
        assert!(
            snap.turns[0]
                .items
                .iter()
                .any(|it| matches!(it, TimelineItem::Plan { steps, .. } if steps.len() == 1)),
            "D3: Claude TodoWrite 应转为 PlanUpdated"
        );
        assert!(
            snap.turns[0].items.iter().any(|it| matches!(
                it,
                TimelineItem::ToolCall {
                    id,
                    parent_tool_use_id: Some(parent),
                    ..
                } if id == "toolu_sub_read_1" && parent == "toolu_sub_1"
            )),
            "D4: 子代理内工具应保留 parent_tool_use_id"
        );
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
        // 提示建议（R1#42）：initialize 开了建议，CLI 在 result 之后发的 `prompt_suggestion` 记到会话上；
        // 关掉设置即作废，并让进程暂停生成
        let suggested = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(s) = mgr.snapshot(&s1.id).unwrap().prompt_suggestion {
                    return s;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("expected Claude prompt suggestion");
        assert_eq!(suggested.text, "Commit demo.txt");
        assert!(
            !dir.join("suggest-pause.log").exists(),
            "一直有人在看：没发过暂停 / 恢复"
        );
        // 只给有人在看的会话生成（orca `suggestionReaders`）：切走 → 暂停，切回 → 恢复；
        // 关设置也暂停；每次只在和上次告诉进程的不一样时才发
        mgr.set_prompt_suggestion_readers([]);
        wait_suggest_pause_log(&dir, &["true"]).await;
        mgr.set_prompt_suggestion_readers([s1.id.clone()]);
        wait_suggest_pause_log(&dir, &["true", "false"]).await;
        mgr.set_prompt_suggestions(false);
        assert!(mgr.snapshot(&s1.id).unwrap().prompt_suggestion.is_none());
        wait_suggest_pause_log(&dir, &["true", "false", "true"]).await;
        mgr.set_prompt_suggestion_readers([]);
        mgr.set_prompt_suggestion_readers([s1.id.clone()]);
        mgr.set_prompt_suggestions(true);
        wait_suggest_pause_log(&dir, &["true", "false", "true", "false"]).await;

        // 没人看的会话：进程一起来（initialize 答复后、第一条消息之前）就暂停
        let hidden = mgr.create_session(CreateSessionRequest {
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
        mgr.ensure_connected(&hidden.id).await.unwrap();
        wait_suggest_pause_log(&dir, &["true", "false", "true", "false", "true"]).await;
        mgr.close_tab(&hidden.id);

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
                pi_path: None,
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
                reply_to: None,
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
        assert_eq!(final_snap.usage.context_used_tokens, Some(750));
        assert_eq!(final_snap.usage.context_window_tokens, Some(1_000_000));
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

/// P0-3 验收：慢握手（600ms）下发送首条消息，用户气泡在 100ms 内即可见，
/// 状态为 Connecting，握手完成后转为 Working；若握手失败则回合标 Failed 且保留原文。
#[test]
fn optimistic_bubble_appears_before_slow_handshake_and_fails_cleanly() {
    let dir = make_temp_dir("agent-p03-opt");
    let slow_mock_js = r#"
import readline from 'node:readline';
const send = (o) => process.stdout.write(JSON.stringify(o) + '\n');
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === 'initialize') {
    setTimeout(() => {
      send({ id: msg.id, result: { userAgent: 'slow-codex', pid: process.pid } });
    }, 500);
  } else if (msg.method === 'model/list') {
    send({ id: msg.id, result: { data: [] } });
  } else if (msg.method === 'skills/list') {
    send({ id: msg.id, result: { data: [] } });
  } else if (msg.method === 'thread/start') {
    send({ id: msg.id, result: { thread: { id: 'thr-slow-1' } } });
  } else if (msg.method === 'turn/start') {
    send({ id: msg.id, result: { turn: { id: 'turn-slow-1', status: 'inProgress' } } });
    send({ method: 'turn/started', params: { threadId: 'thr-slow-1', turn: { id: 'turn-slow-1' } } });
    send({ method: 'item/agentMessage/delta', params: { threadId: 'thr-slow-1', itemId: 'm1', delta: 'slow-ok' } });
    send({ method: 'turn/completed', params: { threadId: 'thr-slow-1', turn: { id: 'turn-slow-1', status: 'completed' } } });
  }
});
"#;
    let mock_bin = write_node_mock_bin(&dir, "slow-codex", slow_mock_js);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    let managers = rt.block_on(async {
        let mgr = AgentSessionManager::open_in_memory(
            DriverBinaryConfig {
                codex_path: Some(mock_bin),
                claude_path: None,
                agy_path: None,
                pi_path: None,
            },
            tokio::runtime::Handle::current(),
        )
        .unwrap();

        let created = mgr.create_session(CreateSessionRequest {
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

        let started = std::time::Instant::now();
        mgr.send_submission(
            &created.id,
            ComposerSubmission {
                text: "立即显示我的消息".into(),
                attachments: vec![],
                steer: false,
                reply_to: None,
            },
        );
        let snap_immediate = mgr.snapshot(&created.id).unwrap();
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "同步推进乐观气泡应远小于 100ms"
        );
        assert_eq!(snap_immediate.status, AgentRunStatus::Connecting);
        assert_eq!(snap_immediate.turns.len(), 1);
        assert!(matches!(
            &snap_immediate.turns[0].items[0],
            TimelineItem::UserMessage { text, .. } if text == "立即显示我的消息"
        ));

        // 等待慢握手与回合完成
        let mut completed = false;
        for _ in 0..80 {
            if let Some(st) = mgr.snapshot(&created.id)
                && st.status == AgentRunStatus::Idle
                && st.turns.last().is_some_and(|t| {
                    t.items.iter().any(|it| {
                        matches!(it, TimelineItem::AssistantText { markdown, .. } if markdown.contains("slow-ok"))
                    })
                })
            {
                completed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        assert!(completed, "慢握手后应顺利完成同一乐观回合");

        // 握手失败时：气泡原文保留，回合标记为 Failed，不会卡在 Connecting
        let broken_mgr = AgentSessionManager::open_in_memory(
            DriverBinaryConfig {
                codex_path: Some(dir.join("definitely-missing-binary-xyz")),
                claude_path: None,
                agy_path: None,
                pi_path: None,
            },
            tokio::runtime::Handle::current(),
        )
        .unwrap();
        let broken = broken_mgr.create_session(CreateSessionRequest {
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
        let err = broken_mgr
            .send_submission_async(
                &broken.id,
                ComposerSubmission {
                    text: "保留我以便重发".into(),
                    attachments: vec![],
                    steer: false,
                    reply_to: None,
                },
            )
            .await;
        assert!(err.is_err());
        let failed_snap = broken_mgr.snapshot(&broken.id).unwrap();
        assert_eq!(failed_snap.turns.len(), 1);
        assert_eq!(
            failed_snap.turns[0].status,
            mt_app_core::agent_session::TurnStatus::Failed
        );
        assert!(matches!(
            &failed_snap.turns[0].items[0],
            TimelineItem::UserMessage { text, .. } if text == "保留我以便重发"
        ));
        assert_ne!(failed_snap.status, AgentRunStatus::Connecting);
        assert_ne!(failed_snap.status, AgentRunStatus::Working);
        // B2：没发出去的回合记投递失败通知（画在气泡下），不是通用错误卡
        assert!(failed_snap.turns[0].items.iter().any(|it| matches!(
            it,
            TimelineItem::SystemNotice {
                notice_kind: mt_app_core::agent_session::NoticeKind::SendFailed,
                ..
            }
        )));
        // 「重试 / 编辑」先把这一回合拿掉、拿回原消息；序号不对或不是投递失败的回合不动
        assert!(broken_mgr.discard_unsent_turn(&broken.id, 2).is_none());
        let restored = broken_mgr.discard_unsent_turn(&broken.id, 1).expect("应拿回原消息");
        assert_eq!(restored.text, "保留我以便重发");
        assert!(broken_mgr.snapshot(&broken.id).unwrap().turns.is_empty());
        assert!(broken_mgr.discard_unsent_turn(&broken.id, 1).is_none());

        (mgr, broken_mgr)
    });
    // `shutdown_all` 从同步主线程调用（与生产 `on_app_quit` 口径一致）
    let (mgr, broken_mgr) = managers;
    mgr.shutdown_all();
    broken_mgr.shutdown_all();

    let _ = fs::remove_dir_all(&dir);
}

/// P0-4 + §5.5 验收：
/// 1. 重启恢复带有 InProgress 回合与 Running 工具的持久化库时，自动转为 Interrupted / Failed 并追加带 Continue 的通知；
/// 2. 调用 `interrupt()` 立即进入 `Stopping` 态，停止期间新消息自动排队而不抢跑新回合。
#[test]
fn p0_4_restart_reconciles_interrupted_turn_and_stopping_queues_messages() {
    use mt_app_core::agent_session::{
        AgentTurn, DriverEvent, NoticeAction, NoticeKind, ToolCategory, ToolStatus, TurnStatus,
    };
    use mt_service::agent_session::AgentSessionDb;

    let dir = make_temp_dir("agent-p04-restart");
    let db_path = dir.join("agent_sessions.db");

    // 1. 模拟上次崩溃/强退遗留的进行中回合与运行中工具
    {
        let db = AgentSessionDb::open_path(&db_path).unwrap();
        let mut st = mt_app_core::agent_session::AgentThreadState::new(
            mt_app_core::agent_session::AgentSessionId("sess-crash-1".into()),
            "p1".into(),
            AgentDriverKind::ClaudeStream,
            dir.clone(),
            None,
            1000,
        );
        st.status = AgentRunStatus::Working;
        st.turns.push(AgentTurn {
            id: "t-unfinished".into(),
            seq: 1,
            status: TurnStatus::InProgress,
            started_at_ms: 1000,
            completed_at_ms: None,
            items: vec![
                TimelineItem::UserMessage {
                    id: "u1".into(),
                    text: "compile workspace".into(),
                    attachments: vec![],
                    reply_to: None,
                },
                TimelineItem::ToolCall {
                    id: "tc1".into(),
                    category: ToolCategory::Shell,
                    name: "Bash".into(),
                    summary: "cargo build".into(),
                    input_json: "{}".into(),
                    output_text: String::new(),
                    file_diff: None,
                    status: ToolStatus::Running,
                    exit_code: None,
                    duration_ms: None,
                    started_at_ms: Some(1100),
                    parent_tool_use_id: None,
                    meta: Default::default(),
                },
            ],
            turn_diff: None,
            cost_usd: None,
            cli_anchor: None,
        });
        db.save_thread(&st, true, 0).unwrap();
    }

    let mgr = AgentSessionManager::open(&dir, DriverBinaryConfig::default());
    let sid = mt_app_core::agent_session::AgentSessionId("sess-crash-1".into());
    let restored = mgr.snapshot(&sid).expect("restored session");
    assert_eq!(restored.status, AgentRunStatus::Detached);
    assert_eq!(restored.turns[0].status, TurnStatus::Interrupted);
    assert!(matches!(
        &restored.turns[0].items[1],
        TimelineItem::ToolCall {
            status: ToolStatus::Interrupted,
            ..
        }
    ));
    assert!(restored.turns[0].items.iter().any(|it| matches!(
        it,
        TimelineItem::SystemNotice {
            notice_kind: NoticeKind::InterruptedOnRestart,
            action: Some(NoticeAction::Continue),
            ..
        }
    )));

    // 2. 运行中触发 interrupt → 立刻进入 Stopping，期间发消息进队列
    mgr.apply_driver_events_batch(
        &sid,
        vec![DriverEvent::TurnStarted {
            turn_id: "t-2".into(),
            user_submission: None,
            now_ms: 2000,
        }],
    );
    mgr.interrupt(&sid);
    assert_eq!(mgr.snapshot(&sid).unwrap().status, AgentRunStatus::Stopping);
    mgr.send_submission(
        &sid,
        ComposerSubmission {
            text: "follow-up while stopping".into(),
            attachments: vec![],
            steer: false,
            reply_to: None,
        },
    );
    assert_eq!(mgr.snapshot(&sid).unwrap().queued_prompts.len(), 1);
    mgr.shutdown_all();
    let _ = fs::remove_dir_all(&dir);
}

/// M4 验收：排队编辑 / 重排 / 清空 / 失败暂停与 Resume、以及草稿按会话落盘重启恢复。
#[test]
fn m4_queue_management_and_draft_persistence_roundtrip() {
    use mt_app_core::agent_session::{
        AgentErrorInfo, ComposerDraft, DraftInlineToken, DriverEvent, TurnOutcome,
    };

    let dir = make_temp_dir("agent-m4-queue-draft");
    let mgr = AgentSessionManager::open(&dir, DriverBinaryConfig::default());

    let s = mgr.create_session(CreateSessionRequest {
        project_id: "p1".into(),
        driver: AgentDriverKind::ClaudeStream,
        cwd: dir.clone(),
        worktree_branch: None,
        model: Some("claude-sonnet-4-5".into()),
        effort: None,
        permission_mode: PermissionMode::Manual,
        warm_connect: false,
        ephemeral: true,
    });
    mgr.flush_persistence();

    // 1. 模拟运行中连续入队 3 条消息，验证编辑与重排
    mgr.apply_driver_events_batch(
        &s.id,
        vec![DriverEvent::TurnStarted {
            turn_id: "t-run".into(),
            user_submission: Some(ComposerSubmission {
                text: "turn 1".into(),
                attachments: vec![],
                steer: false,
                reply_to: None,
            }),
            now_ms: 1000,
        }],
    );
    for msg in ["first", "second", "third"] {
        mgr.send_submission(
            &s.id,
            ComposerSubmission {
                text: msg.into(),
                attachments: vec![],
                steer: false,
                reply_to: None,
            },
        );
    }
    let snap = mgr.snapshot(&s.id).unwrap();
    assert_eq!(snap.queued_prompts.len(), 3);

    // 按 id 编辑（编辑租约 + 比较后写入），按 id 重排
    let ids: Vec<u64> = snap.queued_prompts.iter().map(|q| q.id).collect();
    let QueuedEditStart::Held(before) = mgr.begin_edit_queued_prompt(&s.id, ids[1]) else {
        panic!("second 还在队列里");
    };
    assert_eq!(before.text, "second");
    let outcome = mgr.save_edit_queued_prompt(
        &s.id,
        ids[1],
        &before,
        ComposerSubmission {
            text: "second-edited".into(),
            attachments: vec![],
            steer: false,
            reply_to: None,
        },
    );
    assert_eq!(outcome, QueuedEditOutcome::Saved);
    mgr.reorder_queued_prompt(&s.id, ids[2], 0);
    let snap = mgr.snapshot(&s.id).unwrap();
    let texts: Vec<&str> = snap
        .queued_prompts
        .iter()
        .map(|q| q.text.as_str())
        .collect();
    assert_eq!(texts, vec!["third", "first", "second-edited"]);
    // 拿着旧内容去保存（期间被别处改过）→ 拒写，交给视图退回输入框
    let stale = mgr.save_edit_queued_prompt(
        &s.id,
        ids[1],
        &before,
        ComposerSubmission {
            text: "lost race".into(),
            ..ComposerSubmission::default()
        },
    );
    assert_eq!(stale, QueuedEditOutcome::Changed);

    // 编辑中的队首是屏障：回合正常收尾也不发它，也不越过它发后面的
    let QueuedEditStart::Held(_) = mgr.begin_edit_queued_prompt(&s.id, ids[2]) else {
        panic!("third 还在队列里");
    };
    mgr.apply_driver_events_batch(
        &s.id,
        vec![DriverEvent::TurnCompleted {
            outcome: TurnOutcome::Completed,
            error: None,
            cost_usd: None,
            now_ms: 1500,
        }],
    );
    let snap = mgr.snapshot(&s.id).unwrap();
    assert_eq!(snap.queued_prompts.len(), 3, "编辑中的那条不得被自动发出");
    assert!(snap.queue_drain_blocked);
    // 按 id 删除：id 不在（已发走 / 已删）时什么都不动，不会误删别的
    mgr.remove_queued_prompt(&s.id, 9_999);
    assert_eq!(mgr.snapshot(&s.id).unwrap().queued_prompts.len(), 3);
    // 新一回合开跑后取消编辑：放开租约，但会话不空闲，不补发（等下次收尾）
    mgr.apply_driver_events_batch(
        &s.id,
        vec![DriverEvent::TurnStarted {
            turn_id: "t-run-2".into(),
            user_submission: None,
            now_ms: 1600,
        }],
    );
    mgr.cancel_edit_queued_prompt(&s.id, ids[2]);
    assert!(mgr.snapshot(&s.id).unwrap().queue_edit_hold.is_none());

    // 2. 回合失败 → 队列自动暂停，不会自动弹出发送
    mgr.apply_driver_events_batch(
        &s.id,
        vec![DriverEvent::TurnCompleted {
            outcome: TurnOutcome::Failed,
            error: Some(AgentErrorInfo {
                code: "err".into(),
                message: "boom".into(),
                auth_required: false,
            }),
            cost_usd: None,
            now_ms: 2000,
        }],
    );
    let snap = mgr.snapshot(&s.id).unwrap();
    assert!(
        snap.queue_paused,
        "回合失败后存在排队消息应自动进入 queue_paused"
    );
    assert_eq!(snap.queued_prompts.len(), 3);

    mgr.clear_queued_prompts(&s.id);
    let snap = mgr.snapshot(&s.id).unwrap();
    assert!(snap.queued_prompts.is_empty());
    assert!(!snap.queue_paused);

    // 3. 草稿保存 → 重启恢复（含 InlineToken）
    let draft = ComposerDraft {
        text: "请检查 @src/main.rs".into(),
        tokens: vec![DraftInlineToken {
            start: 10,
            end: 22,
            id: "file:src/main.rs".into(),
            text: "@src/main.rs".into(),
            label: "@src/main.rs".into(),
        }],
        attachments: vec![],
        reply_quote: Some("上一条要点".into()),
        // 回复对象与原消息定位键一并落盘（orca R2#25）
        reply_author: Some("assistant".into()),
        reply_message_id: Some("1-a1".into()),
        updated_at_ms: 3000,
    };
    mgr.save_draft(&s.id, draft.clone());
    mgr.flush_persistence();
    assert_eq!(mgr.load_draft(&s.id), Some(draft.clone()));

    let sid = s.id.clone();
    mgr.shutdown_all();

    // 重新打开同一数据目录，验证草稿持久化落盘并恢复
    let mgr2 = AgentSessionManager::open(&dir, DriverBinaryConfig::default());
    assert_eq!(mgr2.load_draft(&sid), Some(draft));
    mgr2.clear_draft(&sid);
    mgr2.flush_persistence();
    assert_eq!(mgr2.load_draft(&sid), None);
    mgr2.shutdown_all();

    let _ = fs::remove_dir_all(&dir);
}

/// M5 + P0-6 验收：
/// 1. 「回到此处（rewind_to_turn）」截断目标回合及之后历史并回填原文；
/// 2. 勾选同时回滚工作区文件时，若同目录存在其他活跃会话则拒绝回滚；
/// 3. 无并发活跃会话时安全回滚（不破暂存区、不删用户新建文件、只恢复编辑类工具触及文件）；
/// 4. 重启后长会话按首屏预算分页加载，`load_older_turns` 补齐更早回合。
#[test]
fn m5_rewind_to_turn_and_concurrent_session_guard_and_pagination() {
    use mt_app_core::agent_session::{
        DriverEvent, InlineFileDiff, ToolStatus, TurnDiffRef, TurnOutcome,
    };

    let data_dir = make_temp_dir("agent-m5-data");
    let repo_dir = make_temp_dir("agent-m5-repo");

    // 初始化真实 Git 仓库（通过系统 git，无需给 mt-service 增加 git2 依赖）
    let run_git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&repo_dir)
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_git(&["init"]);
    run_git(&["config", "user.name", "test"]);
    run_git(&["config", "user.email", "t@t.local"]);
    fs::write(repo_dir.join("app.rs"), "fn v1() {}\n").unwrap();
    fs::write(repo_dir.join("README.md"), "readme\n").unwrap();
    run_git(&["add", "app.rs", "README.md"]);
    run_git(&["commit", "-m", "init"]);

    let mgr = AgentSessionManager::open(&data_dir, DriverBinaryConfig::default());
    let s1 = mgr.create_session(CreateSessionRequest {
        project_id: "p1".into(),
        driver: AgentDriverKind::ClaudeStream,
        cwd: repo_dir.clone(),
        worktree_branch: None,
        model: None,
        effort: None,
        permission_mode: PermissionMode::Manual,
        warm_connect: false,
        ephemeral: false,
    });
    let s2 = mgr.create_session(CreateSessionRequest {
        project_id: "p1".into(),
        driver: AgentDriverKind::ClaudeStream,
        cwd: repo_dir.clone(),
        worktree_branch: None,
        model: None,
        effort: None,
        permission_mode: PermissionMode::Manual,
        warm_connect: false,
        ephemeral: true,
    });

    // 回合 1（保持），回合 2（AI 改了 app.rs，用户同期建了 keep_me.txt）
    mgr.apply_driver_events_batch(
        &s1.id,
        vec![
            DriverEvent::TurnStarted {
                turn_id: "t1".into(),
                user_submission: Some(ComposerSubmission {
                    text: "第一轮问题".into(),
                    attachments: vec![],
                    steer: false,
                    reply_to: None,
                }),
                now_ms: 1000,
            },
            DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Completed,
                error: None,
                cost_usd: None,
                now_ms: 2000,
            },
        ],
    );

    let ns = mgr.checkpoint_namespace().clone();
    let before_cp = mt_project::git::create_checkpoint_snapshot(
        &repo_dir,
        &ns,
        s1.id.as_str(),
        2,
        mt_project::git::CheckpointPhase::Before,
    )
    .unwrap();
    fs::write(repo_dir.join("app.rs"), "fn v2_by_ai() {}\n").unwrap();
    fs::write(repo_dir.join("keep_me.txt"), "user scratch\n").unwrap();
    let after_cp = mt_project::git::create_checkpoint_snapshot(
        &repo_dir,
        &ns,
        s1.id.as_str(),
        2,
        mt_project::git::CheckpointPhase::After,
    )
    .unwrap();
    // 回合结束之后用户又手改了一个回合里没动过的已跟踪文件：回滚不能把它还原
    fs::write(repo_dir.join("README.md"), "later edit by user\n").unwrap();

    mgr.apply_driver_events_batch(
        &s1.id,
        vec![
            DriverEvent::TurnStarted {
                turn_id: "t2".into(),
                user_submission: Some(ComposerSubmission {
                    text: "把 app.rs 改成 v2".into(),
                    attachments: vec![],
                    steer: false,
                    reply_to: None,
                }),
                now_ms: 3000,
            },
            DriverEvent::ToolStarted {
                item_id: "edit-1".into(),
                name: "Edit".into(),
                summary: "app.rs".into(),
                input_json: "{}".into(),
                file_diff: Some(InlineFileDiff {
                    file_path: "app.rs".into(),
                    ..Default::default()
                }),
                started_at_ms: Some(3100),
                parent_tool_use_id: None,
            },
            DriverEvent::ToolCompleted {
                item_id: "edit-1".into(),
                output_text: None,
                file_diff: Some(InlineFileDiff {
                    file_path: "app.rs".into(),
                    ..Default::default()
                }),
                status: ToolStatus::Completed,
                exit_code: Some(0),
                duration_ms: Some(50),
            },
            DriverEvent::TurnDiffUpdated {
                turn_seq: None,
                diff: TurnDiffRef::GitCheckpoint {
                    before_ref: before_cp.ref_name.clone(),
                    after_ref: Some(after_cp.ref_name.clone()),
                    before_tree: before_cp.tree_oid,
                    after_tree: Some(after_cp.tree_oid),
                    skipped_large_files: before_cp.skipped_large_files,
                    cwd: None,
                },
            },
            DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Completed,
                error: None,
                cost_usd: None,
                now_ms: 4000,
            },
        ],
    );

    // 1. 同目录存在活跃中的 s2 → 带文件回滚的 rewind_to_turn 必须拒绝
    mgr.apply_driver_events_batch(
        &s2.id,
        vec![DriverEvent::TurnStarted {
            turn_id: "s2-busy".into(),
            user_submission: None,
            now_ms: 4500,
        }],
    );
    let err = mgr.rewind_to_turn(&s1.id, 2, true);
    assert!(err.is_err(), "同目录有其他活跃会话时应拒绝回滚工作区文件");

    // 2. s2 结束后再次 rewind_to_turn(seq=2, restore_files=true) → 成功截断 + 回填原文 + 安全恢复 app.rs，keep_me.txt 保留
    mgr.apply_driver_events_batch(
        &s2.id,
        vec![DriverEvent::TurnCompleted {
            outcome: TurnOutcome::Completed,
            error: None,
            cost_usd: None,
            now_ms: 4600,
        }],
    );
    let res = mgr.rewind_to_turn(&s1.id, 2, true).unwrap();
    assert_eq!(res.restored_text, "把 app.rs 改成 v2");
    let after_rewind = mgr.snapshot(&s1.id).unwrap();
    assert_eq!(after_rewind.turns.len(), 1);
    // 保留下来的回合 1 没有 Claude 截断锚点（本测没跑真驱动）：只能开新上下文，且须告知 UI
    assert!(res.context_reset);
    assert_eq!(after_rewind.pending_rewind, Some(PendingRewind::Fresh));
    assert_eq!(
        fs::read_to_string(repo_dir.join("README.md")).unwrap(),
        "later edit by user\n",
        "回滚范围外（回合结束后才手改）的文件不能被还原"
    );
    assert_eq!(
        fs::read_to_string(repo_dir.join("app.rs")).unwrap().trim(),
        "fn v1() {}"
    );
    assert_eq!(
        fs::read_to_string(repo_dir.join("keep_me.txt"))
            .unwrap()
            .trim(),
        "user scratch"
    );

    // 3. 写入 90 个历史回合落盘，重启管理器验证首屏分页加载 + load_older_turns 翻页补齐
    for i in 2..=90u64 {
        mgr.apply_driver_events_batch(
            &s1.id,
            vec![
                DriverEvent::TurnStarted {
                    turn_id: format!("tp-{i}"),
                    user_submission: Some(ComposerSubmission {
                        text: format!("q {i}"),
                        attachments: vec![],
                        steer: false,
                        reply_to: None,
                    }),
                    now_ms: (i as i64) * 1000,
                },
                DriverEvent::TextDelta {
                    item_id: format!("ap-{i}"),
                    delta: format!("answer {i}"),
                },
                DriverEvent::TurnCompleted {
                    outcome: TurnOutcome::Completed,
                    error: None,
                    cost_usd: None,
                    now_ms: (i as i64) * 1000 + 200,
                },
            ],
        );
    }
    let sid = s1.id.clone();
    mgr.flush_persistence();
    mgr.shutdown_all();

    let mgr2 = AgentSessionManager::open(&data_dir, DriverBinaryConfig::default());
    let initial = mgr2.snapshot(&sid).unwrap();
    // 「回到此处」的续接意图随会话落盘：重启后仍在，下次连接不会接回旧会话
    assert_eq!(initial.pending_rewind, Some(PendingRewind::Fresh));
    assert!(
        initial.has_older_turns,
        "90 回合首屏 300 行预算应只载入尾部并标 has_older_turns"
    );
    assert!(initial.turns.len() < 90);
    assert_eq!(initial.turns.last().unwrap().seq, 90);

    while mgr2.snapshot(&sid).unwrap().has_older_turns {
        mgr2.load_older_turns(&sid, 200).unwrap();
    }
    let full = mgr2.snapshot(&sid).unwrap();
    assert_eq!(full.turns.len(), 90);
    assert_eq!(full.turns.first().unwrap().seq, 1);
    assert_eq!(full.turns.last().unwrap().seq, 90);
    mgr2.shutdown_all();

    let _ = fs::remove_dir_all(&data_dir);
    let _ = fs::remove_dir_all(&repo_dir);
}

/// 长会话（库里有没载入内存的更早历史）的两条整段改写路径都不能删掉更早的历史：
/// 1. 运行中关应用 → 重启收尾中断回合（`reconcile_interrupted_on_load` 后整段写回已载入的尾部）；
/// 2. 「回到此处」截断到已载入的第一个回合（内存里一个回合都不剩，需从库里补载截断点前的一页，
///    下一回合也不能从 seq 1 重新编号）。
#[test]
fn paged_history_survives_restart_repair_and_rewind_into_unloaded_range() {
    use mt_app_core::agent_session::{DriverEvent, TurnOutcome, TurnStatus};

    let data_dir = make_temp_dir("agent-paged-data");
    let cwd = make_temp_dir("agent-paged-cwd");
    let total = 90u64;

    let push_turn = |mgr: &std::sync::Arc<AgentSessionManager>,
                     sid: &mt_app_core::agent_session::AgentSessionId,
                     i: u64,
                     complete: bool| {
        let mut events = vec![
            DriverEvent::TurnStarted {
                turn_id: format!("t-{i}"),
                user_submission: Some(ComposerSubmission {
                    text: format!("q {i}"),
                    attachments: vec![],
                    steer: false,
                    reply_to: None,
                }),
                now_ms: (i as i64) * 1000,
            },
            DriverEvent::TextDelta {
                item_id: format!("a-{i}"),
                delta: format!("answer {i}"),
            },
        ];
        if complete {
            events.push(DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Completed,
                error: None,
                cost_usd: None,
                now_ms: (i as i64) * 1000 + 200,
            });
        }
        mgr.apply_driver_events_batch(sid, events);
    };
    let load_all = |mgr: &std::sync::Arc<AgentSessionManager>,
                    sid: &mt_app_core::agent_session::AgentSessionId| {
        while mgr.snapshot(sid).unwrap().has_older_turns {
            mgr.load_older_turns(sid, 200).unwrap();
        }
        mgr.snapshot(sid).unwrap()
    };

    let mgr = AgentSessionManager::open(&data_dir, DriverBinaryConfig::default());
    let s = mgr.create_session(CreateSessionRequest {
        project_id: "p-paged".into(),
        driver: AgentDriverKind::ClaudeStream,
        cwd: cwd.clone(),
        worktree_branch: None,
        model: None,
        effort: None,
        permission_mode: PermissionMode::Manual,
        warm_connect: false,
        ephemeral: false,
    });
    let sid = s.id.clone();
    for i in 1..total {
        push_turn(&mgr, &sid, i, true);
    }
    // 最后一轮还在跑时「关应用」
    push_turn(&mgr, &sid, total, false);
    mgr.flush_persistence();
    mgr.shutdown_all();

    // 1. 重启：只载入尾部一页，收尾中断回合并整段写回已载入的部分
    let mgr2 = AgentSessionManager::open(&data_dir, DriverBinaryConfig::default());
    let paged = mgr2.snapshot(&sid).unwrap();
    assert!(paged.has_older_turns);
    assert_eq!(paged.turns.last().unwrap().status, TurnStatus::Interrupted);
    mgr2.flush_persistence();
    mgr2.shutdown_all();

    let mgr3 = AgentSessionManager::open(&data_dir, DriverBinaryConfig::default());
    let full = load_all(&mgr3, &sid);
    assert_eq!(
        full.turns.len() as u64,
        total,
        "重启收尾不能删掉没载入的更早历史"
    );
    assert_eq!(full.turns.first().unwrap().seq, 1);
    assert_eq!(full.turns.last().unwrap().status, TurnStatus::Interrupted);
    mgr3.shutdown_all();

    // 2. 重启后在分页状态下「回到此处」到已载入的第一个回合
    let mgr4 = AgentSessionManager::open(&data_dir, DriverBinaryConfig::default());
    let paged = mgr4.snapshot(&sid).unwrap();
    assert!(paged.has_older_turns);
    let cut = paged.turns.first().unwrap().seq;
    assert!(cut > 1);
    let res = mgr4.rewind_to_turn(&sid, cut, false).unwrap();
    assert_eq!(res.restored_text, format!("q {cut}"));
    let after = mgr4.snapshot(&sid).unwrap();
    assert!(!after.turns.is_empty(), "截断后应从库里补载截断点前的一页");
    assert_eq!(after.turns.last().unwrap().seq, cut - 1);
    // 下一回合接着编号，而不是从 1 开始覆盖库里的旧回合
    push_turn(&mgr4, &sid, cut, true);
    assert_eq!(mgr4.snapshot(&sid).unwrap().turns.last().unwrap().seq, cut);
    mgr4.flush_persistence();
    mgr4.shutdown_all();

    let mgr5 = AgentSessionManager::open(&data_dir, DriverBinaryConfig::default());
    let full = load_all(&mgr5, &sid);
    assert_eq!(full.turns.len() as u64, cut, "截断只删截断点及之后的回合");
    assert_eq!(full.turns.first().unwrap().seq, 1);
    assert_eq!(full.turns.first().unwrap().id, "t-1");
    assert_eq!(full.turns.last().unwrap().id, format!("t-{cut}"));
    mgr5.shutdown_all();

    let _ = fs::remove_dir_all(&data_dir);
    let _ = fs::remove_dir_all(&cwd);
}

/// 回合里只有 Bash 之类的非编辑工具（没有编辑类触及路径）：回滚范围退而取该回合前后快照的差异，
/// 用户在回合结束之后才手改 / 手建的文件不受影响（此前会按整个工作区差异强制 checkout）。
#[test]
fn rewind_with_bash_only_turn_spares_files_changed_after_the_turn() {
    use mt_app_core::agent_session::{DriverEvent, ToolStatus, TurnOutcome};
    use mt_project::git::CheckpointPhase;

    let data_dir = make_temp_dir("agent-bash-data");
    let repo_dir = make_temp_dir("agent-bash-repo");
    let run_git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&repo_dir)
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_git(&["init"]);
    run_git(&["config", "user.name", "test"]);
    run_git(&["config", "user.email", "t@t.local"]);
    fs::write(repo_dir.join("build.cfg"), "opt=1\n").unwrap();
    fs::write(repo_dir.join("notes.md"), "notes\n").unwrap();
    run_git(&["add", "build.cfg", "notes.md"]);
    run_git(&["commit", "-m", "init"]);

    let mgr = AgentSessionManager::open(&data_dir, DriverBinaryConfig::default());
    let s = mgr.create_session(CreateSessionRequest {
        project_id: "p-bash".into(),
        driver: AgentDriverKind::ClaudeStream,
        cwd: repo_dir.clone(),
        worktree_branch: None,
        model: None,
        effort: None,
        permission_mode: PermissionMode::Manual,
        warm_connect: false,
        ephemeral: false,
    });
    let ns = mgr.checkpoint_namespace().clone();
    let before = mt_project::git::create_checkpoint_snapshot(
        &repo_dir,
        &ns,
        s.id.as_str(),
        1,
        CheckpointPhase::Before,
    )
    .unwrap();
    // 回合里：AI 跑脚本改了 build.cfg、生成了 out.log
    fs::write(repo_dir.join("build.cfg"), "opt=2\n").unwrap();
    fs::write(repo_dir.join("out.log"), "log\n").unwrap();
    let after = mt_project::git::create_checkpoint_snapshot(
        &repo_dir,
        &ns,
        s.id.as_str(),
        1,
        CheckpointPhase::After,
    )
    .unwrap();
    mgr.apply_driver_events_batch(
        &s.id,
        vec![
            DriverEvent::TurnStarted {
                turn_id: "t1".into(),
                user_submission: Some(ComposerSubmission {
                    text: "跑一下构建脚本".into(),
                    attachments: vec![],
                    steer: false,
                    reply_to: None,
                }),
                now_ms: 1000,
            },
            DriverEvent::ToolStarted {
                item_id: "bash-1".into(),
                name: "Bash".into(),
                summary: "./build.sh".into(),
                input_json: "{}".into(),
                file_diff: None,
                started_at_ms: Some(1100),
                parent_tool_use_id: None,
            },
            DriverEvent::ToolCompleted {
                item_id: "bash-1".into(),
                output_text: Some("ok".into()),
                file_diff: None,
                status: ToolStatus::Completed,
                exit_code: Some(0),
                duration_ms: Some(10),
            },
            DriverEvent::TurnDiffUpdated {
                turn_seq: None,
                diff: TurnDiffRef::GitCheckpoint {
                    before_ref: before.ref_name.clone(),
                    after_ref: Some(after.ref_name.clone()),
                    before_tree: before.tree_oid.clone(),
                    after_tree: Some(after.tree_oid.clone()),
                    skipped_large_files: vec![],
                    cwd: None,
                },
            },
            DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Completed,
                error: None,
                cost_usd: None,
                now_ms: 2000,
            },
        ],
    );
    // 回合结束后：用户手改 notes.md、手建 mine.txt
    fs::write(repo_dir.join("notes.md"), "user edited later\n").unwrap();
    fs::write(repo_dir.join("mine.txt"), "mine\n").unwrap();

    let restored = mgr.rewind_turn(&s.id, 1).unwrap();
    assert_eq!(restored, 2);
    assert_eq!(
        fs::read_to_string(repo_dir.join("build.cfg"))
            .unwrap()
            .trim(),
        "opt=1"
    );
    assert!(!repo_dir.join("out.log").exists());
    assert_eq!(
        fs::read_to_string(repo_dir.join("notes.md")).unwrap(),
        "user edited later\n"
    );
    assert!(repo_dir.join("mine.txt").exists());

    mgr.shutdown_all();
    let _ = fs::remove_dir_all(&data_dir);
    let _ = fs::remove_dir_all(&repo_dir);
}

/// 「回到此处」协议验收用的 Claude mock：每条用户消息回一条主线 assistant（带 transcript uuid）、
/// 一条子代理 assistant（不应被当成锚点）和 result；启动参数逐行记进 `argv.log`。
const MOCK_CLAUDE_REWIND_JS: &str = r#"
import readline from 'node:readline';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const argv = process.argv.slice(2);
fs.appendFileSync(path.join(here, 'argv.log'), JSON.stringify(argv) + '\n');
const send = (o) => process.stdout.write(JSON.stringify(o) + '\n');
const ri = argv.indexOf('--resume');
const sid = argv.includes('--fork-session') ? 'claude-forked' : (ri >= 0 ? argv[ri + 1] : 'claude-orig');
let n = 0;

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.type === 'control_request') {
    const response = msg.request?.subtype === 'initialize'
      ? { models: [], commands: [], current_permission_mode: 'default' }
      : {};
    send({ type: 'control_response', response: { subtype: 'success', request_id: msg.request_id, response } });
  } else if (msg.type === 'user') {
    n += 1;
    send({ type: 'system', subtype: 'init', session_id: sid, model: 'claude-opus-5-5', permissionMode: 'default' });
    send({ type: 'assistant', uuid: `${sid}-asst-${n}`, message: { content: [{ type: 'text', text: `answer ${n}` }] } });
    send({ type: 'assistant', uuid: `${sid}-sub-${n}`, parent_tool_use_id: 'toolu_sub', message: { content: [{ type: 'text', text: 'sub' }] } });
    send({ type: 'result', subtype: 'success', is_error: false, total_cost_usd: 0.001 });
  }
});
rl.on('close', () => process.exit(0));
"#;

/// 「回到此处」与 Plan 沙箱验收用的 Codex mock：`turn/start` / `thread/fork` 的参数逐行记进 `calls.log`。
const MOCK_CODEX_REWIND_JS: &str = r#"
import readline from 'node:readline';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const log = (o) => fs.appendFileSync(path.join(here, 'calls.log'), JSON.stringify(o) + '\n');
const send = (o) => process.stdout.write(JSON.stringify(o) + '\n');
const threadSandbox = { type: 'workspaceWrite', networkAccess: true, writableRoots: [] };
const bgTerminals = new Map();
let n = 0;

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  const ok = (result) => send({ id: msg.id, result });
  switch (msg.method) {
    case 'initialize': ok({ userAgent: 'mock-codex', pid: process.pid }); break;
    case 'model/list': ok({ data: [] }); break;
    case 'skills/list': ok({ data: [] }); break;
    case 'thread/start':
      if (msg.params.sandbox === 'danger-full-access') {
        ok({ thread: { id: 'thr-orig' }, model: 'm', approvalPolicy: 'never', sandbox: { type: 'dangerFullAccess' } });
        break;
      }
      ok({ thread: { id: 'thr-orig' }, model: 'm', approvalPolicy: 'untrusted', sandbox: threadSandbox });
      break;
    case 'thread/settings/update': log({ method: 'thread/settings/update', params: msg.params }); ok({}); break;
    case 'thread/goal/set':
      log({ method: 'thread/goal/set', params: msg.params });
      ok({ goal: { threadId: msg.params.threadId, objective: msg.params.objective ?? 'g', status: msg.params.status,
                   tokensUsed: 0, timeUsedSeconds: 0, createdAt: 1, updatedAt: 1 } });
      break;
    case 'thread/fork':
      log({ method: 'thread/fork', params: msg.params });
      ok({
        thread: { id: 'thr-forked', turns: [{ id: msg.params.lastTurnId, status: 'completed', items: [] }] },
        model: 'm', approvalPolicy: 'untrusted', sandbox: threadSandbox,
      });
      break;
    case 'turn/start': {
      log({ method: 'turn/start', params: msg.params });
      n += 1;
      const tid = msg.params.threadId;
      const turn = `${tid}-turn-${n}`;
      ok({ turn: { id: turn, status: 'inProgress' } });
      send({ method: 'turn/started', params: { threadId: tid, turn: { id: turn } } });
      // 文本里带 hold 的回合挂着不结束，等 turn/interrupt；它起的命令是后台终端，打断后仍在跑
      // （codex 0.177 实测），只有 backgroundTerminals/terminate 才停
      if (JSON.stringify(msg.params.input).includes('hold')) {
        bgTerminals.set(tid, [`proc-${n}`]);
        break;
      }
      send({ method: 'item/agentMessage/delta', params: { threadId: tid, itemId: `msg-${n}`, delta: `answer ${n}` } });
      send({ method: 'turn/completed', params: { threadId: tid, turn: { id: turn, status: 'completed' } } });
      break;
    }
    case 'thread/unsubscribe': log({ method: 'thread/unsubscribe', params: msg.params }); ok({}); break;
    case 'turn/interrupt': {
      log({ method: 'turn/interrupt', params: msg.params });
      ok({});
      const p = msg.params;
      send({ method: 'turn/completed', params: { threadId: p.threadId, turn: { id: p.turnId, status: 'interrupted' } } });
      break;
    }
    case 'turn/steer': log({ method: 'turn/steer', params: msg.params }); ok({}); break;
    case 'thread/backgroundTerminals/list': {
      log({ method: 'thread/backgroundTerminals/list', params: msg.params });
      const ids = bgTerminals.get(msg.params.threadId) ?? [];
      ok({ data: ids.map((processId) => ({ itemId: `exec-${processId}`, processId, command: 'sleep 25' })), nextCursor: null });
      break;
    }
    case 'thread/backgroundTerminals/terminate': {
      log({ method: 'thread/backgroundTerminals/terminate', params: msg.params });
      const { threadId, processId } = msg.params;
      const ids = bgTerminals.get(threadId) ?? [];
      bgTerminals.set(threadId, ids.filter((p) => p !== processId));
      ok({ terminated: ids.includes(processId) });
      break;
    }
    // codex 0.175 实测：回包是空对象，压缩作为一个回合推过来
    case 'thread/compact/start': {
      log({ method: 'thread/compact/start', params: msg.params });
      ok({});
      n += 1;
      const tid = msg.params.threadId;
      const turn = `${tid}-compact-${n}`;
      const item = { type: 'contextCompaction', id: `cmp-${n}` };
      send({ method: 'turn/started', params: { threadId: tid, turn: { id: turn, status: 'inProgress' } } });
      send({ method: 'item/started', params: { threadId: tid, turnId: turn, item } });
      send({ method: 'item/completed', params: { threadId: tid, turnId: turn, item } });
      send({ method: 'turn/completed', params: { threadId: tid, turn: { id: turn, status: 'completed' } } });
      break;
    }
    default: if (msg.id !== undefined && msg.method) ok({});
  }
});
rl.on('close', () => process.exit(0));
"#;

fn read_jsonl(path: &Path) -> Vec<serde_json::Value> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

async fn send_and_wait_idle(
    mgr: &std::sync::Arc<AgentSessionManager>,
    id: &mt_app_core::agent_session::AgentSessionId,
    text: &str,
    turns: usize,
) {
    mgr.send_submission_async(
        id,
        ComposerSubmission {
            text: text.into(),
            attachments: vec![],
            steer: false,
            reply_to: None,
        },
    )
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let snap = mgr.snapshot(id).unwrap();
            if snap.status == AgentRunStatus::Idle
                && snap.turns.len() == turns
                && snap
                    .turns
                    .last()
                    .is_some_and(|t| t.completed_at_ms.is_some())
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "等待回合「{text}」完成超时: {:?}",
            mgr.snapshot(id).map(|s| (s.status, s.turns.len()))
        )
    });
}

/// Claude：每回合记下主线 assistant 的 transcript uuid 作为锚点（子代理的不算）；「回到此处」后
/// 下次连接以 `--resume <原会话> --fork-session --resume-session-at <保留回合的锚点>` 启动，
/// 拿到 fork 出的新会话 id 后续接意图清空。
#[test]
fn claude_rewind_forks_at_kept_turn_anchor() {
    let dir = make_temp_dir("claude-rewind");
    let bin = write_node_mock_bin(&dir, "mock-claude-rewind", MOCK_CLAUDE_REWIND_JS);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mgr = AgentSessionManager::open_in_memory(
            DriverBinaryConfig {
                codex_path: None,
                claude_path: Some(bin),
                agy_path: None,
                pi_path: None,
            },
            tokio::runtime::Handle::current(),
        )
        .unwrap();
        let s = mgr.create_session(CreateSessionRequest {
            project_id: "p".into(),
            driver: AgentDriverKind::ClaudeStream,
            cwd: dir.clone(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });
        send_and_wait_idle(&mgr, &s.id, "q1", 1).await;
        send_and_wait_idle(&mgr, &s.id, "q2", 2).await;
        let snap = mgr.snapshot(&s.id).unwrap();
        assert_eq!(snap.cli_session_id.as_deref(), Some("claude-orig"));
        assert_eq!(
            snap.turns[0].cli_anchor.as_deref(),
            Some("claude-orig-asst-1")
        );
        assert_eq!(
            snap.turns[1].cli_anchor.as_deref(),
            Some("claude-orig-asst-2")
        );

        let res = mgr.rewind_to_turn(&s.id, 2, false).unwrap();
        assert_eq!(res.restored_text, "q2");
        assert!(!res.context_reset);
        assert_eq!(
            mgr.snapshot(&s.id).unwrap().pending_rewind,
            Some(PendingRewind::Fork {
                anchor: "claude-orig-asst-1".into(),
                source_cli_session_id: None,
            })
        );

        send_and_wait_idle(&mgr, &s.id, "q2 again", 2).await;
        let argv = read_jsonl(&dir.join("argv.log"));
        let last: Vec<String> = serde_json::from_value(argv.last().unwrap().clone()).unwrap();
        let pos = |flag: &str| last.iter().position(|a| a == flag);
        let resume = pos("--resume").expect("应以 --resume 启动");
        assert_eq!(last[resume + 1], "claude-orig");
        assert!(pos("--fork-session").is_some());
        let at = pos("--resume-session-at").expect("应带 --resume-session-at");
        assert_eq!(last[at + 1], "claude-orig-asst-1");

        let snap = mgr.snapshot(&s.id).unwrap();
        assert_eq!(snap.cli_session_id.as_deref(), Some("claude-forked"));
        assert_eq!(
            snap.pending_rewind, None,
            "拿到 fork 出的新会话 id 后续接意图应清空"
        );
        mgr.close_tab(&s.id);
    });
    let _ = fs::remove_dir_all(&dir);
}

/// 权限启动参数验收用的 Claude mock（照真 CLI 的口径）：没带 `--dangerously-skip-permissions`
/// 启动的进程拒绝 `set_permission_mode bypassPermissions`；用户消息 `EXIT` 让进程直接退出
/// （模拟进程重启）。启动参数逐行记进 `argv.log`，收到的权限切换记进 `modes.log`。
const MOCK_CLAUDE_PERMS_JS: &str = r#"
import readline from 'node:readline';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const argv = process.argv.slice(2);
fs.appendFileSync(path.join(here, 'argv.log'), JSON.stringify(argv) + '\n');
const send = (o) => process.stdout.write(JSON.stringify(o) + '\n');
const flagged = argv.includes('--dangerously-skip-permissions');
const pi = argv.indexOf('--permission-mode');
let mode = flagged ? 'bypassPermissions' : (pi >= 0 ? argv[pi + 1] : 'default');
let n = 0;

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.type === 'control_request') {
    const sub = msg.request?.subtype;
    if (sub === 'set_permission_mode') {
      const want = msg.request.mode;
      fs.appendFileSync(path.join(here, 'modes.log'), JSON.stringify(want) + '\n');
      if (want === 'bypassPermissions' && !flagged) {
        send({ type: 'control_response', response: { subtype: 'error', request_id: msg.request_id,
          error: 'Cannot set permission mode to bypassPermissions because the session was not launched with --dangerously-skip-permissions' } });
        return;
      }
      mode = want;
      send({ type: 'control_response', response: { subtype: 'success', request_id: msg.request_id, response: { mode } } });
      return;
    }
    const response = sub === 'initialize'
      ? { models: [], commands: [], current_permission_mode: mode }
      : {};
    send({ type: 'control_response', response: { subtype: 'success', request_id: msg.request_id, response } });
  } else if (msg.type === 'user') {
    const text = JSON.stringify(msg.message?.content ?? '');
    if (text.includes('EXIT')) process.exit(0);
    n += 1;
    send({ type: 'system', subtype: 'init', session_id: 'claude-perms', model: 'claude-opus-5-5', permissionMode: mode });
    send({ type: 'assistant', uuid: `perms-asst-${n}`, message: { content: [{ type: 'text', text: `answer ${n}` }] } });
    send({ type: 'result', subtype: 'success', is_error: false, total_cost_usd: 0.001 });
  }
});
rl.on('close', () => process.exit(0));
"#;

/// 安全口径（B4 E2E 第 11 项，照 orca）：非完全访问档启动不带任何跳过权限的参数；中途切完全访问时
/// 进程拒绝 bypass → 按「请求审批 → 代我审批」退、出一条警告，下次拉起进程时以
/// `--dangerously-skip-permissions` 启动（不带 `--permission-mode`）。
#[test]
fn claude_full_access_flag_only_on_full_access_launch_and_midway_falls_back() {
    let dir = make_temp_dir("claude-perms");
    let bin = write_node_mock_bin(&dir, "mock-claude-perms", MOCK_CLAUDE_PERMS_JS);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mgr = AgentSessionManager::open_in_memory(
            DriverBinaryConfig {
                codex_path: None,
                claude_path: Some(bin),
                agy_path: None,
                pi_path: None,
            },
            tokio::runtime::Handle::current(),
        )
        .unwrap();
        let s = mgr.create_session(CreateSessionRequest {
            project_id: "p".into(),
            driver: AgentDriverKind::ClaudeStream,
            cwd: dir.clone(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });
        send_and_wait_idle(&mgr, &s.id, "q1", 1).await;
        let argv = read_jsonl(&dir.join("argv.log"));
        let first: Vec<String> = serde_json::from_value(argv[0].clone()).unwrap();
        assert!(
            first.iter().all(|a| !a.contains("dangerously")),
            "请求审批档启动不开跳过权限的口子：{first:?}"
        );
        let pm = first.iter().position(|a| a == "--permission-mode").expect("带 --permission-mode");
        assert_eq!(first[pm + 1], "manual");

        // 中途切完全访问：bypass 被拒 → 依次写 manual、auto，停在 auto，并出警告
        mgr.set_permission_mode(&s.id, PermissionMode::FullAccess);
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if mgr.snapshot(&s.id).unwrap().permission_mode == PermissionMode::Auto {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("退到代我审批");
        let modes: Vec<String> = read_jsonl(&dir.join("modes.log"))
            .into_iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        assert_eq!(modes, ["manual", "auto"], "进程不是完全访问启动的，不去碰 bypass");
        use mt_app_core::agent_session::NoticeLevel;
        let snap = mgr.snapshot(&s.id).unwrap();
        assert!(
            snap.turns.iter().flat_map(|t| t.items.iter()).any(|it| matches!(
                it,
                TimelineItem::SystemNotice { level: NoticeLevel::Warning, text, .. } if text.contains("Claude")
            )),
            "说明没切进完全访问、眼下按哪档跑"
        );

        // 进程退出后再发消息：以完全访问拉起
        let _ = mgr
            .send_submission_async(
                &s.id,
                ComposerSubmission {
                    text: "EXIT".into(),
                    attachments: vec![],
                    steer: false,
                    reply_to: None,
                },
            )
            .await;
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let snap = mgr.snapshot(&s.id).unwrap();
                if snap.status != AgentRunStatus::Working && snap.status != AgentRunStatus::Connecting {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("进程退出后回合收尾");
        let turns = mgr.snapshot(&s.id).unwrap().turns.len();
        send_and_wait_idle(&mgr, &s.id, "q3", turns + 1).await;
        let argv = read_jsonl(&dir.join("argv.log"));
        assert_eq!(argv.len(), 2, "进程重新拉起过一次");
        let second: Vec<String> = serde_json::from_value(argv[1].clone()).unwrap();
        assert!(second.iter().any(|a| a == "--dangerously-skip-permissions"), "{second:?}");
        assert!(
            !second.iter().any(|a| a == "--permission-mode" || a == "--allow-dangerously-skip-permissions"),
            "完全访问启动只带 --dangerously-skip-permissions：{second:?}"
        );
        assert_eq!(mgr.snapshot(&s.id).unwrap().permission_mode, PermissionMode::FullAccess);
        mgr.close_tab(&s.id);
    });
    let _ = fs::remove_dir_all(&dir);
}

/// 「Fork from this response」验收用的 Claude mock：同 [`MOCK_CLAUDE_REWIND_JS`]，另把每条用户消息记进
/// `user.log`；正文含 `noanchor` 的回合不带 uuid（拿不到锚点 → portable 分叉）。
const MOCK_CLAUDE_FORK_JS: &str = r#"
import readline from 'node:readline';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const argv = process.argv.slice(2);
fs.appendFileSync(path.join(here, 'argv.log'), JSON.stringify(argv) + '\n');
const send = (o) => process.stdout.write(JSON.stringify(o) + '\n');
const ri = argv.indexOf('--resume');
const sid = argv.includes('--fork-session') ? 'claude-forked' : (ri >= 0 ? argv[ri + 1] : 'claude-orig');
let n = 0;

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.type === 'control_request') {
    const response = msg.request?.subtype === 'initialize'
      ? { models: [], commands: [], current_permission_mode: 'default' }
      : {};
    send({ type: 'control_response', response: { subtype: 'success', request_id: msg.request_id, response } });
  } else if (msg.type === 'user') {
    n += 1;
    const body = JSON.stringify(msg.message);
    fs.appendFileSync(path.join(here, 'user.log'), JSON.stringify(body) + '\n');
    send({ type: 'system', subtype: 'init', session_id: sid, model: 'claude-opus-5-5', permissionMode: 'default' });
    const asst = { type: 'assistant', message: { content: [{ type: 'text', text: `answer ${n}` }] } };
    if (!body.includes('noanchor')) asst.uuid = `${sid}-asst-${n}`;
    send(asst);
    send({ type: 'result', subtype: 'success', is_error: false, total_cost_usd: 0.001 });
  }
});
rl.on('close', () => process.exit(0));
"#;

/// Fork：有锚点的回合走 Claude 自己的副本（新会话首次连接 `--resume <源> --fork-session
/// --resume-session-at <锚点>`，源会话不动）；拿不到锚点的回合退回 portable（开新上下文，第一条消息
/// 带上继承的历史，交出去后清标记）。
#[test]
fn claude_fork_copies_through_the_turn_native_or_portable() {
    let dir = make_temp_dir("claude-fork");
    let bin = write_node_mock_bin(&dir, "mock-claude-fork", MOCK_CLAUDE_FORK_JS);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mgr = AgentSessionManager::open_in_memory(
            DriverBinaryConfig {
                codex_path: None,
                claude_path: Some(bin),
                agy_path: None,
                pi_path: None,
            },
            tokio::runtime::Handle::current(),
        )
        .unwrap();
        let s = mgr.create_session(CreateSessionRequest {
            project_id: "p".into(),
            driver: AgentDriverKind::ClaudeStream,
            cwd: dir.clone(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });
        send_and_wait_idle(&mgr, &s.id, "q1", 1).await;
        send_and_wait_idle(&mgr, &s.id, "q2 noanchor", 2).await;

        // native：从第 1 回合分叉
        let native = mgr.fork_session(&s.id, 1).unwrap();
        assert_eq!(native.turns.len(), 1);
        assert_eq!(native.cli_session_id, None);
        assert_eq!(
            native.pending_rewind,
            Some(PendingRewind::Fork {
                anchor: "claude-orig-asst-1".into(),
                source_cli_session_id: Some("claude-orig".into()),
            })
        );
        let origin = native.forked_from.clone().expect("记着分叉来源");
        assert_eq!(origin.source_id, s.id.as_str());
        assert_eq!(origin.through_seq, 1);
        assert!(!origin.portable && !origin.owes_history);
        assert_eq!(mgr.snapshot(&s.id).unwrap().turns.len(), 2, "源会话不动");

        send_and_wait_idle(&mgr, &native.id, "f1", 2).await;
        let argv = read_jsonl(&dir.join("argv.log"));
        let last: Vec<String> = serde_json::from_value(argv.last().unwrap().clone()).unwrap();
        let pos = |flag: &str| last.iter().position(|a| a == flag);
        assert_eq!(last[pos("--resume").expect("--resume") + 1], "claude-orig");
        assert!(pos("--fork-session").is_some());
        assert_eq!(
            last[pos("--resume-session-at").expect("--resume-session-at") + 1],
            "claude-orig-asst-1"
        );
        let snap = mgr.snapshot(&native.id).unwrap();
        assert_eq!(snap.cli_session_id.as_deref(), Some("claude-forked"));
        assert_eq!(snap.pending_rewind, None);
        let users = read_jsonl(&dir.join("user.log"));
        let last_user = users.last().unwrap().as_str().unwrap().to_string();
        assert!(last_user.contains("f1") && !last_user.contains("saved chat history"));

        // portable：第 2 回合没有锚点
        let portable = mgr.fork_session(&s.id, 2).unwrap();
        assert_eq!(portable.turns.len(), 2);
        assert_eq!(portable.pending_rewind, None);
        let origin = portable.forked_from.clone().unwrap();
        assert!(origin.portable && origin.owes_history);
        send_and_wait_idle(&mgr, &portable.id, "f2", 3).await;
        let users = read_jsonl(&dir.join("user.log"));
        let last_user = users.last().unwrap().as_str().unwrap().to_string();
        assert!(last_user.contains("The saved chat history below provides context"));
        assert!(last_user.contains("q1") && last_user.contains("f2"));
        let snap = mgr.snapshot(&portable.id).unwrap();
        assert!(
            !snap.forked_from.clone().unwrap().owes_history,
            "交出去后清标记"
        );
        // 气泡只显示用户原文
        let shown = snap.turns[2]
            .items
            .iter()
            .find_map(|it| match it {
                TimelineItem::UserMessage { text, .. } => Some(text.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(shown, "f2");
        mgr.close_tab(&s.id);
        mgr.close_tab(&native.id);
        mgr.close_tab(&portable.id);
    });
    let _ = fs::remove_dir_all(&dir);
}

/// Codex：sandbox 逐回合下发（中途切 Plan 即只读，其余模式沿用线程自己的写入策略）；
/// 「回到此处」后下次连接走 `thread/fork` + `lastTurnId = 保留回合的 id`。
#[test]
fn codex_plan_sandbox_per_turn_and_rewind_forks_at_last_kept_turn() {
    let dir = make_temp_dir("codex-rewind");
    let bin = write_node_mock_bin(&dir, "mock-codex-rewind", MOCK_CODEX_REWIND_JS);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mgr = AgentSessionManager::open_in_memory(
            DriverBinaryConfig {
                codex_path: Some(bin),
                claude_path: None,
                agy_path: None,
                pi_path: None,
            },
            tokio::runtime::Handle::current(),
        )
        .unwrap();
        let s = mgr.create_session(CreateSessionRequest {
            project_id: "p".into(),
            driver: AgentDriverKind::CodexAppServer,
            cwd: dir.clone(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });
        send_and_wait_idle(&mgr, &s.id, "q1", 1).await;
        mgr.set_permission_mode(&s.id, PermissionMode::Plan);
        send_and_wait_idle(&mgr, &s.id, "q2", 2).await;

        let calls = read_jsonl(&dir.join("calls.log"));
        let starts: Vec<_> = calls.iter().filter(|c| c["method"] == "turn/start").collect();
        assert_eq!(starts.len(), 2);
        assert_eq!(
            starts[0]["params"]["sandboxPolicy"],
            serde_json::json!({ "type": "workspaceWrite", "networkAccess": true, "writableRoots": [] }),
            "写入模式沿用线程自己的 sandbox 策略（保住用户配置的网络权限）"
        );
        assert_eq!(
            starts[1]["params"]["sandboxPolicy"],
            serde_json::json!({ "type": "readOnly" }),
            "会话中途切到 Plan，下一回合必须只读"
        );

        let first_turn_id = mgr.snapshot(&s.id).unwrap().turns[0].id.clone();
        assert_eq!(first_turn_id, "thr-orig-turn-1");
        let res = mgr.rewind_to_turn(&s.id, 2, false).unwrap();
        assert!(!res.context_reset);

        send_and_wait_idle(&mgr, &s.id, "q2 again", 2).await;
        let calls = read_jsonl(&dir.join("calls.log"));
        let fork = calls
            .iter()
            .find(|c| c["method"] == "thread/fork")
            .expect("回到此处后应 fork 出新线程");
        assert_eq!(fork["params"]["threadId"], "thr-orig");
        assert_eq!(fork["params"]["lastTurnId"], first_turn_id);
        let snap = mgr.snapshot(&s.id).unwrap();
        assert_eq!(snap.cli_session_id.as_deref(), Some("thr-forked"));
        assert_eq!(snap.pending_rewind, None);
        // fork 回推的（有损）历史与本地保留的回合等长：保留本地富信息，不整段顶替
        assert_eq!(snap.turns[0].id, first_turn_id);
        mgr.close_tab(&s.id);
    });
    let _ = fs::remove_dir_all(&dir);
}

/// 从「完全访问」降档：自己发的回合进沙箱；Codex 自己开的回合（会话目标）沿用线程上的设置，
/// 所以降档当时、以及开目标之前都要用 `thread/settings/update` 把新档装到线程上。
#[test]
fn codex_leaving_full_access_reaches_turns_and_goals() {
    let dir = make_temp_dir("codex-downgrade");
    let bin = write_node_mock_bin(&dir, "mock-codex-downgrade", MOCK_CODEX_REWIND_JS);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mgr = AgentSessionManager::open_in_memory(
            DriverBinaryConfig {
                codex_path: Some(bin),
                claude_path: None,
                agy_path: None,
                pi_path: None,
            },
            tokio::runtime::Handle::current(),
        )
        .unwrap();
        let s = mgr.create_session(CreateSessionRequest {
            project_id: "p".into(),
            driver: AgentDriverKind::CodexAppServer,
            cwd: dir.clone(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::FullAccess,
            warm_connect: false,
            ephemeral: true,
        });
        send_and_wait_idle(&mgr, &s.id, "q1", 1).await;
        mgr.change_thread_goal(&s.id, GoalChange::Set("全绿".into()))
            .await
            .unwrap()
            .unwrap();

        mgr.set_permission_mode(&s.id, PermissionMode::Auto);
        mgr.change_thread_goal(&s.id, GoalChange::Status(GoalStatusChange::Resume))
            .await
            .unwrap()
            .unwrap();
        send_and_wait_idle(&mgr, &s.id, "q2", 2).await;

        let write = serde_json::json!({ "type": "workspaceWrite" });
        let calls: Vec<_> = read_jsonl(&dir.join("calls.log"))
            .into_iter()
            .map(|c| {
                let method = c["method"].as_str().unwrap().to_string();
                (method, c["params"]["sandboxPolicy"].clone())
            })
            .collect();
        let full = serde_json::json!({ "type": "dangerFullAccess" });
        assert_eq!(
            calls,
            [
                ("turn/start".to_string(), full),
                // 线程上本来就是完全访问，开目标前不必再装一遍
                ("thread/goal/set".to_string(), serde_json::Value::Null),
                // 降档只装一次：切档与恢复目标谁先到都行，另一个发现已经一致就不发
                ("thread/settings/update".to_string(), write.clone()),
                ("thread/goal/set".to_string(), serde_json::Value::Null),
                ("turn/start".to_string(), write),
            ]
        );
        mgr.close_tab(&s.id);
    });
    let _ = fs::remove_dir_all(&dir);
}

/// 关闭仍在运行的页签：先 `turn/interrupt` 中断回合，再退订线程。共享进程里只退订不中断的话，
/// 回合会在后台继续跑、继续改文件。
#[test]
fn closing_a_running_codex_tab_interrupts_the_turn_first() {
    let dir = make_temp_dir("codex-close");
    let bin = write_node_mock_bin(&dir, "mock-codex-close", MOCK_CODEX_REWIND_JS);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mgr = AgentSessionManager::open_in_memory(
            DriverBinaryConfig {
                codex_path: Some(bin),
                claude_path: None,
                agy_path: None,
                pi_path: None,
            },
            tokio::runtime::Handle::current(),
        )
        .unwrap();
        let s = mgr.create_session(CreateSessionRequest {
            project_id: "p".into(),
            driver: AgentDriverKind::CodexAppServer,
            cwd: dir.clone(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });
        mgr.send_submission_async(
            &s.id,
            ComposerSubmission {
                text: "hold on, long task".into(),
                attachments: vec![],
                steer: false,
                reply_to: None,
            },
        )
        .await
        .unwrap();
        let snap = mgr.snapshot(&s.id).unwrap();
        assert_eq!(snap.status, AgentRunStatus::Working);
        let turn_id = snap.turns.last().unwrap().id.clone();

        mgr.close_tab(&s.id);
        let calls = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let calls = read_jsonl(&dir.join("calls.log"));
                if calls.iter().any(|c| c["method"] == "thread/unsubscribe") {
                    return calls;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("关闭页签后应退订线程");
        let idx = |m: &str| calls.iter().position(|c| c["method"] == m);
        let interrupt = idx("turn/interrupt").expect("关闭运行中的页签必须先中断回合");
        let unsubscribe = idx("thread/unsubscribe").unwrap();
        assert!(interrupt < unsubscribe);
        assert_eq!(calls[interrupt]["params"]["turnId"], turn_id);
        // 打断回合不结束它起的后台终端（codex 0.177 实测）：退订前逐个停掉
        let terminate = idx("thread/backgroundTerminals/terminate")
            .expect("关页签必须停掉线程还在跑的后台终端，否则命令照样跑完写盘");
        assert!(idx("thread/backgroundTerminals/list").unwrap() < terminate);
        assert!(
            interrupt < terminate && terminate < unsubscribe,
            "{calls:?}"
        );
        assert_eq!(calls[terminate]["params"]["processId"], "proc-1");
    });
    let _ = fs::remove_dir_all(&dir);
}

/// agy `/compact` 验收用的 ACP mock，事件序列照 agy 1.5.29 实测：`/compact` 不发
/// `compaction_update`、不回话，只有一条压缩前的 stale `usage_update` 然后 `end_turn`；
/// `/compact 说明` 压缩完把说明当一句话回复，回复后的 `usage_update` 是压缩后的读数。
const MOCK_AGY_COMPACT_JS: &str = r#"
import readline from 'node:readline';

const send = (o) => process.stdout.write(JSON.stringify(o) + '\n');
const update = (sessionId, u) =>
  send({ jsonrpc: '2.0', method: 'session/update', params: { sessionId, update: u } });
const usage = (sessionId, used) => update(sessionId, { sessionUpdate: 'usage_update', used, size: 1048576 });
const say = (sessionId, text) =>
  update(sessionId, { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text } });

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  const ok = (result) => send({ jsonrpc: '2.0', id: msg.id, result });
  if (msg.method === 'initialize') {
    ok({ protocolVersion: 1, agentCapabilities: { loadSession: true }, agentInfo: { name: 'Mock agy', version: '1.5.29' } });
  } else if (msg.method === 'session/new') {
    ok({ sessionId: 'agy-compact-1' });
  } else if (msg.method === 'session/prompt') {
    const { sessionId } = msg.params;
    const text = msg.params.prompt.map((b) => b.text ?? '').join('');
    const end = (totalTokens) => ok({ stopReason: 'end_turn', usage: { inputTokens: totalTokens, outputTokens: 10, totalTokens } });
    if (text === '/compact') {
      usage(sessionId, 12919);
      end(12919);
    } else if (text.startsWith('/compact ')) {
      usage(sessionId, 13069);
      say(sessionId, 'Compacted; kept the river facts.');
      usage(sessionId, 11530);
      end(24599);
    } else {
      say(sessionId, 'Rivers flow to the sea.');
      usage(sessionId, 11336);
      end(11336);
    }
  } else if (msg.id !== undefined && msg.method) {
    ok({});
  }
});
rl.on('close', () => process.exit(0));
"#;

/// agy 的 `/compact`：活动行显示压缩、正常收尾补一条分隔行（不然时间线里什么都不留），
/// 压缩前的读数作废；带说明时分隔行落在回复前面，回复后的压缩后读数保留。
#[test]
fn agy_compact_turn_leaves_a_divider_and_drops_stale_usage() {
    use mt_app_core::agent_session::{NoticeKind, TurnStatus};

    let dir = make_temp_dir("agy-compact");
    let bin = write_node_mock_bin(&dir, "mock-agy-compact", MOCK_AGY_COMPACT_JS);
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
                agy_path: Some(bin),
                pi_path: None,
            },
            tokio::runtime::Handle::current(),
        )
        .unwrap();
        let s = mgr.create_session(CreateSessionRequest {
            project_id: "p".into(),
            driver: AgentDriverKind::AgyAcp,
            cwd: dir.clone(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });
        let is_divider = |it: &TimelineItem| {
            matches!(
                it,
                TimelineItem::SystemNotice {
                    notice_kind: NoticeKind::ContextCompacted,
                    ..
                }
            )
        };

        send_and_wait_idle(&mgr, &s.id, "tell me about rivers", 1).await;
        assert_eq!(
            mgr.snapshot(&s.id).unwrap().usage.context_used_tokens,
            Some(11336)
        );

        send_and_wait_idle(&mgr, &s.id, "/compact", 2).await;
        let snap = mgr.snapshot(&s.id).unwrap();
        assert!(!snap.compacting);
        let turn = snap.turns.last().unwrap();
        assert_eq!(turn.status, TurnStatus::Completed);
        assert_eq!(turn.items.iter().filter(|it| is_divider(it)).count(), 1);
        assert!(
            !turn
                .items
                .iter()
                .any(|it| matches!(it, TimelineItem::AssistantText { .. }))
        );
        assert_eq!(
            snap.usage.context_used_tokens, None,
            "压缩前的读数（含回合结果里压缩调用的总量）作废，等下一次真实读数"
        );

        send_and_wait_idle(&mgr, &s.id, "/compact keep the river facts", 3).await;
        let snap = mgr.snapshot(&s.id).unwrap();
        let turn = snap.turns.last().unwrap();
        let divider = turn.items.iter().position(is_divider).expect("分隔行");
        let reply = turn
            .items
            .iter()
            .position(|it| matches!(it, TimelineItem::AssistantText { .. }))
            .expect("说明的回复");
        assert!(divider < reply, "分隔行落在回复前面: {:?}", turn.items);
        assert_eq!(turn.items.iter().filter(|it| is_divider(it)).count(), 1);
        assert_eq!(snap.usage.context_used_tokens, Some(11530));
        mgr.close_tab(&s.id);
    });
    let _ = fs::remove_dir_all(&dir);
}

/// 真实 agy 1.5.30 多步回合（工具调用 + 缓存命中 + 回合中自动压缩）的 ACP 线缆重放：
/// - 回合中每步 `usage_update` 报的是**当前上下文窗口占用**（`used` / `size`）；
/// - 回合收尾 `session/prompt` 回包的 `usage` 是本回合所有 LLM 调用的**累计消耗**
///   （`inputTokens` + `cachedReadTokens` 会按步骤数成倍放大，不能覆盖 `context_used_tokens`）。
const MOCK_AGY_MULTI_STEP_USAGE_JS: &str = r#"
import readline from 'node:readline';

const send = (o) => process.stdout.write(JSON.stringify(o) + '\n');
const update = (sessionId, u) =>
  send({ jsonrpc: '2.0', method: 'session/update', params: { sessionId, update: u } });

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  const ok = (result) => send({ jsonrpc: '2.0', id: msg.id, result });
  if (msg.method === 'initialize') {
    ok({ protocolVersion: 1, agentCapabilities: { loadSession: true }, agentInfo: { name: 'Mock agy', version: '1.5.30' } });
  } else if (msg.method === 'session/new') {
    ok({ sessionId: 'agy-usage-1' });
  } else if (msg.method === 'session/prompt') {
    const { sessionId } = msg.params;
    const text = msg.params.prompt.map((b) => b.text ?? '').join('');
    if (text === 'turn-1') {
      update(sessionId, { sessionUpdate: 'usage_update', used: 0, size: 1048576 });
      update(sessionId, {
        sessionUpdate: 'usage_update',
        used: 14686,
        size: 1048576,
        _meta: { antigravity: { turnUsage: { inputTokens: 14545, outputTokens: 141, cachedReadTokens: 0, cachedWriteTokens: 0, thoughtTokens: 93, totalTokens: 14686 } } }
      });
      update(sessionId, { sessionUpdate: 'tool_call', toolCallId: 'call_1', name: 'read_file', status: 'in_progress' });
      update(sessionId, { sessionUpdate: 'tool_call_update', toolCallId: 'call_1', name: 'read_file', status: 'completed', rawOutput: 'ok' });
      update(sessionId, { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: 'hello-probe-line' } });
      update(sessionId, {
        sessionUpdate: 'usage_update',
        used: 14773,
        size: 1048576,
        _meta: { antigravity: { turnUsage: { inputTokens: 16936, outputTokens: 191, cachedReadTokens: 12332, cachedWriteTokens: 0, thoughtTokens: 137, totalTokens: 29459 } } }
      });
      ok({
        stopReason: 'end_turn',
        usage: { inputTokens: 16936, outputTokens: 191, cachedReadTokens: 12332, cachedWriteTokens: 0, thoughtTokens: 137, totalTokens: 29459 }
      });
    } else if (text === 'turn-2') {
      update(sessionId, { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: 'ok' } });
      update(sessionId, {
        sessionUpdate: 'usage_update',
        used: 14873,
        size: 1048576,
        _meta: { antigravity: { turnUsage: { inputTokens: 2177, outputTokens: 22, cachedReadTokens: 12674, cachedWriteTokens: 0, thoughtTokens: 20, totalTokens: 14873 } } }
      });
      ok({
        stopReason: 'end_turn',
        usage: { inputTokens: 2177, outputTokens: 22, cachedReadTokens: 12674, cachedWriteTokens: 0, thoughtTokens: 20, totalTokens: 14873 }
      });
    } else if (text === 'turn-3-auto-compact') {
      update(sessionId, { sessionUpdate: 'usage_update', used: 900000, size: 1048576 });
      update(sessionId, { sessionUpdate: 'compaction_update', status: 'in_progress' });
      update(sessionId, { sessionUpdate: 'usage_update', used: 920000, size: 1048576 });
      update(sessionId, { sessionUpdate: 'compaction_update', status: 'completed' });
      update(sessionId, { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: 'resumed after auto-compact' } });
      update(sessionId, { sessionUpdate: 'usage_update', used: 35000, size: 1048576 });
      ok({
        stopReason: 'end_turn',
        usage: { inputTokens: 200000, outputTokens: 1500, cachedReadTokens: 750000, totalTokens: 951500 }
      });
    }
  } else if (msg.id !== undefined && msg.method) {
    ok({});
  }
});
rl.on('close', () => process.exit(0));
"#;

/// 回归：agy `session/prompt` 回包的 `usage` 是整回合所有 LLM 调用的累计消耗，
/// 回合结束时不得用 `inputTokens + cachedReadTokens` 覆写 `usage_update` 报出的当前上下文占用。
#[test]
fn agy_multi_step_turn_preserves_usage_update_context_over_prompt_result() {
    let dir = make_temp_dir("agy-multi-step-usage");
    let bin = write_node_mock_bin(&dir, "mock-agy-usage", MOCK_AGY_MULTI_STEP_USAGE_JS);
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
                agy_path: Some(bin),
                pi_path: None,
            },
            tokio::runtime::Handle::current(),
        )
        .unwrap();
        let s = mgr.create_session(CreateSessionRequest {
            project_id: "p".into(),
            driver: AgentDriverKind::AgyAcp,
            cwd: dir.clone(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });

        // 回合 1（2 步工具调用）：上下文应保持 usage_update 的 14_773，而非回包累计 16_936 + 12_332 = 29_268
        send_and_wait_idle(&mgr, &s.id, "turn-1", 1).await;
        let snap1 = mgr.snapshot(&s.id).unwrap();
        assert_eq!(snap1.usage.context_used_tokens, Some(14_773));
        assert_eq!(snap1.usage.context_window_tokens, Some(1_048_576));
        assert_eq!(snap1.usage.input_tokens, 16_936);
        assert_eq!(snap1.usage.output_tokens, 191);
        assert_eq!(snap1.usage.cache_read_tokens, 12_332);

        // 回合 2（单步带缓存）：上下文应保持 usage_update 的 14_873，而非被回包 2_177 + 12_674 = 14_851 覆盖
        send_and_wait_idle(&mgr, &s.id, "turn-2", 2).await;
        let snap2 = mgr.snapshot(&s.id).unwrap();
        assert_eq!(snap2.usage.context_used_tokens, Some(14_873));
        assert_eq!(snap2.usage.context_window_tokens, Some(1_048_576));
        assert_eq!(snap2.usage.input_tokens, 2_177);
        assert_eq!(snap2.usage.output_tokens, 22);
        assert_eq!(snap2.usage.cache_read_tokens, 12_674);

        // 回合 3（普通回合中途自动压缩）：压缩后的新上下文 35_000 不得被回包累计 950_000 覆盖
        send_and_wait_idle(&mgr, &s.id, "turn-3-auto-compact", 3).await;
        let snap3 = mgr.snapshot(&s.id).unwrap();
        assert_eq!(snap3.usage.context_used_tokens, Some(35_000));
        assert_eq!(snap3.usage.context_window_tokens, Some(1_048_576));

        mgr.close_tab(&s.id);
    });
    let _ = fs::remove_dir_all(&dir);
}

/// Codex 的 `/compact` 走 `thread/compact/start`：app-server 的 `turn/start` 不解释斜杠命令，
/// 走那里只会被模型当普通文本回一句话（codex 0.175 实测）。压缩回合复用乐观回合、留一条分隔行；
/// 运行中按插话发的 `/compact` 不走 `turn/steer`，排队等这一回合收尾。
#[test]
fn codex_compact_uses_thread_compact_start_and_never_steers() {
    use mt_app_core::agent_session::{NoticeKind, TurnStatus};
    use mt_service::agent_session::SubmissionRoute;

    let dir = make_temp_dir("codex-compact");
    let bin = write_node_mock_bin(&dir, "mock-codex-compact", MOCK_CODEX_REWIND_JS);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mgr = AgentSessionManager::open_in_memory(
            DriverBinaryConfig {
                codex_path: Some(bin),
                claude_path: None,
                agy_path: None,
                pi_path: None,
            },
            tokio::runtime::Handle::current(),
        )
        .unwrap();
        let s = mgr.create_session(CreateSessionRequest {
            project_id: "p".into(),
            driver: AgentDriverKind::CodexAppServer,
            cwd: dir.clone(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });
        send_and_wait_idle(&mgr, &s.id, "q1", 1).await;
        // 协议不收压缩说明：照样压缩，说明只留在气泡里
        send_and_wait_idle(&mgr, &s.id, "/compact keep the API notes", 2).await;

        let calls = read_jsonl(&dir.join("calls.log"));
        let methods: Vec<_> = calls
            .iter()
            .map(|c| c["method"].as_str().unwrap_or_default())
            .collect();
        assert_eq!(methods, ["turn/start", "thread/compact/start"]);
        assert_eq!(
            calls[1]["params"],
            serde_json::json!({ "threadId": "thr-orig" })
        );

        let snap = mgr.snapshot(&s.id).unwrap();
        assert!(!snap.compacting);
        let turn = snap.turns.last().unwrap();
        assert_eq!(
            turn.id, "thr-orig-compact-2",
            "乐观回合由 turn/started 认领"
        );
        assert_eq!(turn.status, TurnStatus::Completed);
        assert!(matches!(
            turn.items.first(),
            Some(TimelineItem::UserMessage { text, .. }) if text == "/compact keep the API notes"
        ));
        let dividers = turn
            .items
            .iter()
            .filter(|it| {
                matches!(
                    it,
                    TimelineItem::SystemNotice {
                        notice_kind: NoticeKind::ContextCompacted,
                        ..
                    }
                )
            })
            .count();
        assert_eq!(dividers, 1);

        // 运行中按插话发 /compact：进队，不走 turn/steer
        mgr.send_submission_async(
            &s.id,
            ComposerSubmission {
                text: "hold on, long task".into(),
                attachments: vec![],
                steer: false,
                reply_to: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(mgr.snapshot(&s.id).unwrap().status, AgentRunStatus::Working);
        let route = mgr.send_submission(
            &s.id,
            ComposerSubmission {
                text: "/compact".into(),
                attachments: vec![],
                steer: true,
                reply_to: None,
            },
        );
        assert_eq!(route, SubmissionRoute::Queued);
        let snap = mgr.snapshot(&s.id).unwrap();
        assert_eq!(snap.queued_prompts.len(), 1);
        assert!(!snap.queued_prompts[0].submission.steer);
        tokio::time::sleep(Duration::from_millis(200)).await;
        let calls = read_jsonl(&dir.join("calls.log"));
        assert!(
            !calls.iter().any(|c| c["method"] == "turn/steer"),
            "{calls:?}"
        );
        mgr.close_tab(&s.id);
    });
    let _ = fs::remove_dir_all(&dir);
}

/// 带理由拒绝验收用的 Codex mock：文本里带 `approve-me` 的回合先发命令审批，收到决定后
/// 按决定收尾；审批回包与每次 `turn/start` 的参数逐行记进 `calls.log`。
const MOCK_CODEX_DECLINE_JS: &str = r#"
import readline from 'node:readline';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const log = (o) => fs.appendFileSync(path.join(here, 'calls.log'), JSON.stringify(o) + '\n');
const send = (o) => process.stdout.write(JSON.stringify(o) + '\n');
let n = 0;
let pending = null;

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  const ok = (result) => send({ id: msg.id, result });
  if (msg.id === 'srv-decline-1' && msg.result) {
    log({ method: 'approval/response', result: msg.result });
    const { tid, turn } = pending;
    const declined = msg.result.decision === 'decline';
    send({ method: 'serverRequest/resolved', params: { threadId: tid, requestId: 'srv-decline-1' } });
    send({ method: 'item/completed', params: { threadId: tid, item: { id: 'cmd-rm', type: 'commandExecution', status: declined ? 'declined' : 'completed', aggregatedOutput: '' } } });
    send({ method: 'item/agentMessage/delta', params: { threadId: tid, itemId: `msg-${n}`, delta: 'skipped' } });
    send({ method: 'turn/completed', params: { threadId: tid, turn: { id: turn, status: 'completed' } } });
    return;
  }
  switch (msg.method) {
    case 'initialize': ok({ userAgent: 'mock-codex', pid: process.pid }); break;
    case 'model/list': ok({ data: [] }); break;
    case 'skills/list': ok({ data: [] }); break;
    case 'thread/start':
      ok({ thread: { id: 'thr-decline' }, model: 'm', approvalPolicy: 'untrusted', sandbox: { type: 'workspaceWrite' } });
      break;
    case 'turn/start': {
      log({ method: 'turn/start', params: msg.params });
      n += 1;
      const tid = msg.params.threadId;
      const turn = `${tid}-turn-${n}`;
      ok({ turn: { id: turn, status: 'inProgress' } });
      send({ method: 'turn/started', params: { threadId: tid, turn: { id: turn } } });
      if (JSON.stringify(msg.params.input).includes('approve-me')) {
        pending = { tid, turn };
        send({ method: 'item/started', params: { threadId: tid, item: { id: 'cmd-rm', type: 'commandExecution', command: 'rm -rf build' } } });
        send({ id: 'srv-decline-1', method: 'item/commandExecution/requestApproval', params: { threadId: tid, turnId: turn, itemId: 'cmd-rm', command: 'rm -rf build' } });
        break;
      }
      send({ method: 'item/agentMessage/delta', params: { threadId: tid, itemId: `msg-${n}`, delta: `answer ${n}` } });
      send({ method: 'turn/completed', params: { threadId: tid, turn: { id: turn, status: 'completed' } } });
      break;
    }
    default: if (msg.id !== undefined && msg.method) ok({});
  }
});
rl.on('close', () => process.exit(0));
"#;

/// R4#5：Codex 的 `decline` 带不了话。带理由拒绝 = 先回 `decline`，再把理由作为下一条用户消息发出
/// （回合还在跑就排队，收尾后发）；没写理由的拒绝不额外发消息。
#[test]
fn codex_decline_with_reason_sends_the_reason_as_the_next_message() {
    let dir = make_temp_dir("codex-decline");
    let bin = write_node_mock_bin(&dir, "mock-codex-decline", MOCK_CODEX_DECLINE_JS);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mgr = AgentSessionManager::open_in_memory(
            DriverBinaryConfig {
                codex_path: Some(bin),
                claude_path: None,
                agy_path: None,
                pi_path: None,
            },
            tokio::runtime::Handle::current(),
        )
        .unwrap();
        let s = mgr.create_session(CreateSessionRequest {
            project_id: "p".into(),
            driver: AgentDriverKind::CodexAppServer,
            cwd: dir.clone(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });
        mgr.send_submission_async(
            &s.id,
            ComposerSubmission {
                text: "approve-me: clean the build".into(),
                ..ComposerSubmission::default()
            },
        )
        .await
        .unwrap();
        let req_id = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(PendingInteraction::ToolApproval { request_id, .. }) = mgr
                    .snapshot(&s.id)
                    .and_then(|st| st.pending_interactions.first().cloned())
                {
                    return request_id;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("应收到命令审批");

        let reason = "不要删 build，用 cargo clean";
        mgr.reply_interaction_async(
            &s.id,
            InteractionReply::Approval {
                request_id: req_id,
                decision: ApprovalDecision::Deny {
                    reason: Some(format!("  {reason}  ")),
                },
            },
        )
        .await
        .unwrap();

        let snap = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let snap = mgr.snapshot(&s.id).unwrap();
                if snap.status == AgentRunStatus::Idle
                    && snap.turns.len() == 2
                    && snap.turns[1].completed_at_ms.is_some()
                    && snap.queued_prompts.is_empty()
                {
                    return snap;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "理由应作为第二回合发出: {:?}",
                mgr.snapshot(&s.id)
                    .map(|s| (s.status, s.turns.len(), s.queued_prompts.len()))
            )
        });

        // 协议层：先回 decline（不带理由），理由走第二次 turn/start
        let calls = read_jsonl(&dir.join("calls.log"));
        let methods: Vec<&str> = calls.iter().filter_map(|c| c["method"].as_str()).collect();
        assert_eq!(
            methods,
            vec!["turn/start", "approval/response", "turn/start"]
        );
        assert_eq!(calls[1]["result"]["decision"], "decline");
        assert!(
            calls[2]["params"]["input"].to_string().contains(reason),
            "第二回合的输入应是拒绝理由: {}",
            calls[2]["params"]["input"]
        );
        // 时间线：第一回合里命令记「被拒」，第二回合是一条以理由为正文的用户消息
        assert!(snap.turns[0].items.iter().any(|it| matches!(
            it,
            TimelineItem::ToolCall { id, status: ToolStatus::Denied, .. } if id == "cmd-rm"
        )));
        assert!(matches!(
            snap.turns[1].items.first(),
            Some(TimelineItem::UserMessage { text, .. }) if text == reason
        ));

        // 没写理由的拒绝：只回 decline，不额外发消息
        mgr.send_submission_async(
            &s.id,
            ComposerSubmission {
                text: "approve-me again".into(),
                ..ComposerSubmission::default()
            },
        )
        .await
        .unwrap();
        let req_id = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(PendingInteraction::ToolApproval { request_id, .. }) = mgr
                    .snapshot(&s.id)
                    .and_then(|st| st.pending_interactions.first().cloned())
                {
                    return request_id;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("应收到第二次命令审批");
        mgr.reply_interaction_async(
            &s.id,
            InteractionReply::Approval {
                request_id: req_id,
                decision: ApprovalDecision::Deny { reason: None },
            },
        )
        .await
        .unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let snap = mgr.snapshot(&s.id).unwrap();
                if snap.status == AgentRunStatus::Idle && snap.turns.len() == 3 {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("第三回合应收尾");
        tokio::time::sleep(Duration::from_millis(200)).await;
        let snap = mgr.snapshot(&s.id).unwrap();
        assert_eq!(snap.turns.len(), 3, "没写理由不应多发一回合");
        assert!(snap.queued_prompts.is_empty());
        mgr.close_tab(&s.id);
    });
    let _ = fs::remove_dir_all(&dir);
}

/// 子代理流式输出与主线交错验收用的 Claude mock：主线派出 Task，子代理的流式正文 / 整块思考
/// 与主线下一条消息的流式正文交错到达，两边的块序号都从 0 数。
const MOCK_CLAUDE_SUBAGENT_JS: &str = r#"
import readline from 'node:readline';

const send = (o) => process.stdout.write(JSON.stringify(o) + '\n');
const main = (event) => send({ type: 'stream_event', parent_tool_use_id: null, event });
const sub = (event) => send({ type: 'stream_event', parent_tool_use_id: 'toolu_task', event });
const startText = (index) => ({ type: 'content_block_start', index, content_block: { type: 'text', text: '' } });
const delta = (index, text) => ({ type: 'content_block_delta', index, delta: { type: 'text_delta', text } });
const stop = (index) => ({ type: 'content_block_stop', index });

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.type === 'control_request') {
    const response = msg.request?.subtype === 'initialize'
      ? { models: [], commands: [], current_permission_mode: 'default' }
      : {};
    send({ type: 'control_response', response: { subtype: 'success', request_id: msg.request_id, response } });
  } else if (msg.type === 'user') {
    send({ type: 'system', subtype: 'init', session_id: 'claude-sub-sess', model: 'claude-opus-5-5', permissionMode: 'default' });
    // 主线第 1 条消息：派出 Task
    main({ type: 'message_start' });
    main({ type: 'content_block_start', index: 0, content_block: { type: 'tool_use', id: 'toolu_task', name: 'Task' } });
    main(stop(0));
    send({ type: 'assistant', message: { content: [{ type: 'tool_use', id: 'toolu_task', name: 'Task', input: { description: 'Inspect workspace' } }] } });
    // 子代理与主线第 2 条消息交错
    sub({ type: 'message_start' });
    sub(startText(0));
    sub(delta(0, 'SUB-TEXT streaming'));
    main({ type: 'message_start' });
    main(startText(0));
    main(delta(0, 'Main '));
    sub(delta(0, ' more SUB'));
    main(delta(0, 'reply.'));
    sub(stop(0));
    send({ type: 'assistant', parent_tool_use_id: 'toolu_task', message: { content: [
      { type: 'thinking', thinking: 'SUB-THINKING' },
      { type: 'text', text: 'SUB-TEXT streaming more SUB' }
    ] } });
    send({ type: 'user', message: { role: 'user', content: [{ type: 'tool_result', tool_use_id: 'toolu_task', content: 'sub done', is_error: false }] } });
    main(stop(0));
    send({ type: 'assistant', message: { content: [{ type: 'text', text: 'Main reply.' }] } });
    send({ type: 'result', subtype: 'success', is_error: false, total_cost_usd: 0.001 });
  }
});
rl.on('close', () => process.exit(0));
"#;

/// Claude 子代理的正文 / 思考与主线交错到达：主回复只有主线正文，子代理的挂在它的 Task 调用下。
#[test]
fn claude_subagent_prose_stays_out_of_the_main_reply() {
    let dir = make_temp_dir("claude-subagent");
    let bin = write_node_mock_bin(&dir, "mock-claude-subagent", MOCK_CLAUDE_SUBAGENT_JS);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mgr = AgentSessionManager::open_in_memory(
            DriverBinaryConfig {
                codex_path: None,
                claude_path: Some(bin),
                agy_path: None,
                pi_path: None,
            },
            tokio::runtime::Handle::current(),
        )
        .unwrap();
        let s = mgr.create_session(CreateSessionRequest {
            project_id: "p".into(),
            driver: AgentDriverKind::ClaudeStream,
            cwd: dir.clone(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });
        send_and_wait_idle(&mgr, &s.id, "inspect with a subagent", 1).await;
        let snap = mgr.snapshot(&s.id).unwrap();
        let items = &snap.turns[0].items;

        let main_text: Vec<&str> = items
            .iter()
            .filter_map(|it| match it {
                TimelineItem::AssistantText {
                    markdown,
                    parent_tool_use_id: None,
                    ..
                } => Some(markdown.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(main_text, vec!["Main reply."], "主回复只含主线正文");

        let sub_text: Vec<&str> = items
            .iter()
            .filter_map(|it| match it {
                TimelineItem::AssistantText {
                    markdown,
                    parent_tool_use_id: Some(p),
                    ..
                } if p == "toolu_task" => Some(markdown.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(sub_text, vec!["SUB-TEXT streaming more SUB"]);
        assert!(items.iter().any(|it| matches!(
            it,
            TimelineItem::Thinking { text, parent_tool_use_id: Some(p), .. }
                if p == "toolu_task" && text == "SUB-THINKING"
        )));
        assert!(!items.iter().any(|it| matches!(
            it,
            TimelineItem::Thinking { text, parent_tool_use_id: None, .. } if text.contains("SUB")
        )));
        let (_, final_idx) = mt_app_core::agent_session::split_turn_work_and_answer(items);
        assert!(matches!(
            &items[final_idx.expect("有最终答案")],
            TimelineItem::AssistantText { markdown, .. } if markdown == "Main reply."
        ));
        mgr.close_tab(&s.id);
    });
    let _ = fs::remove_dir_all(&dir);
}

/// 停止运行中工具的 Claude mock：照 CLI 2.1.340 实录，被停掉的工具回一条普通 `is_error`
/// 结果，随后是 `[Request interrupted by user for tool use]` 与 `error_during_execution`。
const MOCK_CLAUDE_STOP_JS: &str = r#"
import readline from 'node:readline';

const send = (o) => process.stdout.write(JSON.stringify(o) + '\n');
let holding = false;

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.type === 'control_request') {
    const sub = msg.request?.subtype;
    const response = sub === 'initialize'
      ? { models: [], commands: [], current_permission_mode: 'default' }
      : {};
    send({ type: 'control_response', response: { subtype: 'success', request_id: msg.request_id, response } });
    if (sub === 'interrupt' && holding) {
      holding = false;
      send({ type: 'user', message: { role: 'user', content: [{ type: 'tool_result', tool_use_id: 'toolu_ping', content: 'Error: this call was stopped while running', is_error: true }] } });
      send({ type: 'user', message: { role: 'user', content: [{ type: 'text', text: '[Request interrupted by user for tool use]' }] } });
      send({ type: 'result', subtype: 'error_during_execution', is_error: true, total_cost_usd: 0.001 });
    }
  } else if (msg.type === 'user') {
    send({ type: 'system', subtype: 'init', session_id: 'claude-stop-sess', model: 'claude-opus-5-5', permissionMode: 'default' });
    send({ type: 'assistant', message: { content: [{ type: 'tool_use', id: 'toolu_ping', name: 'Bash', input: { command: 'ping -n 60 127.0.0.1' } }] } });
    holding = true;
  }
});
rl.on('close', () => process.exit(1));
"#;

/// 停止运行中的工具：工具记「中断」、回合记「已中断」，不报失败、不出错误卡（12-10 E2E T8）。
#[test]
fn claude_stop_marks_the_running_tool_interrupted() {
    let dir = make_temp_dir("claude-stop");
    let bin = write_node_mock_bin(&dir, "mock-claude-stop", MOCK_CLAUDE_STOP_JS);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mgr = AgentSessionManager::open_in_memory(
            DriverBinaryConfig {
                codex_path: None,
                claude_path: Some(bin),
                agy_path: None,
                pi_path: None,
            },
            tokio::runtime::Handle::current(),
        )
        .unwrap();
        let s = mgr.create_session(CreateSessionRequest {
            project_id: "p".into(),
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
            &s.id,
            ComposerSubmission {
                text: "ping for a while".into(),
                attachments: vec![],
                steer: false,
                reply_to: None,
            },
        )
        .await
        .unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let snap = mgr.snapshot(&s.id).unwrap();
                if snap.turns.last().is_some_and(|t| {
                    t.items.iter().any(|it| {
                        matches!(it, TimelineItem::ToolCall { id, status: ToolStatus::Running, .. } if id == "toolu_ping")
                    })
                }) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("工具应先进入运行中");

        mgr.interrupt_async(&s.id).await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let snap = mgr.snapshot(&s.id).unwrap();
                if snap.status == AgentRunStatus::Idle
                    && snap.turns.last().is_some_and(|t| t.completed_at_ms.is_some())
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("停止后回合应收尾");

        use mt_app_core::agent_session::{NoticeLevel, TurnStatus};
        let snap = mgr.snapshot(&s.id).unwrap();
        let turn = snap.turns.last().unwrap();
        assert_eq!(turn.status, TurnStatus::Interrupted, "停止不算失败");
        assert!(turn.items.iter().any(|it| matches!(
            it,
            TimelineItem::ToolCall { id, status: ToolStatus::Interrupted, .. } if id == "toolu_ping"
        )));
        assert!(
            !turn.items.iter().any(|it| matches!(
                it,
                TimelineItem::SystemNotice { level: NoticeLevel::Error, .. }
            )),
            "停止不出错误卡"
        );
        mgr.close_tab(&s.id);
    });
    let _ = fs::remove_dir_all(&dir);
}

/// 压缩与回合收尾的 mock：`session_state_changed` 只在 `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS=1`
/// 时报（同真 CLI），按消息正文走不同剧本。帧形状照 claude 2.1.340 实录。
const MOCK_CLAUDE_COMPACT_JS: &str = r#"
import readline from 'node:readline';

const send = (o) => process.stdout.write(JSON.stringify(o) + '\n');
const emitsState = process.env.CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS === '1';
const state = (s) => { if (emitsState) send({ type: 'system', subtype: 'session_state_changed', state: s, session_id: 'claude-compact-sess' }); };
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const reply = (text) => send({ type: 'assistant', message: { model: 'claude-opus-5-5', content: [{ type: 'text', text }] } });
const result = (extra = {}) => send({ type: 'result', subtype: 'success', is_error: false, total_cost_usd: 0.001, ...extra });
const compacting = (extra = {}) => send({ type: 'system', subtype: 'status', status: 'compacting', ...extra });
const compactEnd = (compact_result, extra = {}) => send({ type: 'system', subtype: 'status', status: null, compact_result, ...extra });
const marker = (message) => send({ type: 'system', subtype: 'informational', message });
let holding = null;
let lateIdleSent = false;

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', async (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.type === 'control_request') {
    const sub = msg.request?.subtype;
    const response = sub === 'initialize'
      ? { models: [], commands: [], current_permission_mode: 'default' }
      : {};
    send({ type: 'control_response', response: { subtype: 'success', request_id: msg.request_id, response } });
    if (sub === 'interrupt' && holding === 'stop-idle') {
      // 停止后 CLI 直接回到空闲、不给 result
      holding = null;
      send({ type: 'user', message: { role: 'user', content: [{ type: 'text', text: '[Request interrupted by user]' }] } });
      state('idle');
    } else if (sub === 'interrupt' && holding === 'hold') {
      holding = null;
      result({ subtype: 'error_during_execution', is_error: true });
      state('idle');
    }
    return;
  }
  if (msg.type !== 'user') return;
  const content = msg.message?.content;
  const text = typeof content === 'string' ? content : (content || []).map((b) => b.text || '').join('');
  if (text === 'late-idle-2') {
    while (!lateIdleSent) await sleep(20);
  }
  send({ type: 'system', subtype: 'init', session_id: 'claude-compact-sess', model: 'claude-opus-5-5', permissionMode: 'default' });
  state('running');
  if (text === 'no-result') {
    // 自动压缩收尾后 CLI 回到空闲，却没有 result
    compacting();
    compactEnd('success');
    send({ type: 'system', subtype: 'compact_boundary', compact_metadata: { trigger: 'auto', pre_tokens: 471000, post_tokens: 17000 } });
    reply('reply after compaction');
    state('idle');
  } else if (text === 'stop-idle') {
    send({ type: 'assistant', message: { content: [{ type: 'tool_use', id: 'toolu_wait', name: 'Bash', input: { command: 'sleep 60' } }] } });
    holding = 'stop-idle';
  } else if (text === 'sub-compact') {
    compacting({ parent_tool_use_id: 'toolu_task' });
    marker('marker-sub');
    holding = 'hold';
  } else if (text === 'root-compact') {
    compacting({ parent_tool_use_id: null });
    marker('marker-root');
    holding = 'hold';
  } else if (text === 'auto-declined') {
    compacting();
    compactEnd('failed', { compact_error: 'too_few_groups' });
    reply('carried on');
    result();
    state('idle');
  } else if (text === 'auto-failed') {
    compacting();
    compactEnd('failed', { compact_error: 'Connection error.' });
    result({ subtype: 'error_during_execution', is_error: true, result: 'API Error: Connection error.' });
    state('idle');
  } else if (text.startsWith('/compact')) {
    compacting();
    compactEnd('failed', { compact_error: 'Not enough messages to compact.' });
    send({ type: 'user', message: { role: 'user', content: '<local-command-stdout>Error: Not enough messages to compact.</local-command-stdout>' } });
    result({ num_turns: 0 });
    state('idle');
  } else if (text === 'late-idle-1') {
    // 上一回合的 idle 晚到：下一条已经发出之后才来
    reply('first');
    result();
    setTimeout(() => { state('idle'); lateIdleSent = true; }, 800);
  } else if (text === 'late-idle-2') {
    await sleep(300);
    reply('second');
    result();
    state('idle');
  }
});
rl.on('close', () => process.exit(0));
"#;

/// Claude 压缩卡住的兜底（对照 orca）：
/// - 回合没有 `result` 就回到空闲 → 以 `session_state_changed: idle` 收尾，不一直转圈；
/// - 停止后 CLI 只报 idle → 回合记「中断」，不停在「停止中」；
/// - 子代理的压缩帧不点亮主线「Compacting context…」，主线的照常点亮；
/// - 压缩失败：CLI 自己放弃（`too_few_groups`）后照常跑完的不报；回合随后失败的报；`/compact`
///   失败直接报；
/// - 上一回合迟到的 idle 不会把刚发出的下一回合关掉。
#[test]
fn claude_compaction_and_turn_settle_on_session_idle() {
    use mt_app_core::agent_session::{AgentThreadState, NoticeKind, TurnStatus};

    let dir = make_temp_dir("claude-compact");
    let bin = write_node_mock_bin(&dir, "mock-claude-compact", MOCK_CLAUDE_COMPACT_JS);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mgr = AgentSessionManager::open_in_memory(
            DriverBinaryConfig {
                codex_path: None,
                claude_path: Some(bin),
                agy_path: None,
                pi_path: None,
            },
            tokio::runtime::Handle::current(),
        )
        .unwrap();
        let s = mgr.create_session(CreateSessionRequest {
            project_id: "p".into(),
            driver: AgentDriverKind::ClaudeStream,
            cwd: dir.clone(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });
        let send = |text: &str| {
            let mgr = mgr.clone();
            let id = s.id.clone();
            let text = text.to_string();
            async move {
                mgr.send_submission_async(
                    &id,
                    ComposerSubmission {
                        text,
                        attachments: vec![],
                        steer: false,
                        reply_to: None,
                    },
                )
                .await
                .unwrap();
            }
        };
        let wait_done = |turns: usize, what: &'static str| {
            let mgr = mgr.clone();
            let id = s.id.clone();
            async move {
                tokio::time::timeout(Duration::from_secs(10), async {
                    loop {
                        let snap = mgr.snapshot(&id).unwrap();
                        if snap.status == AgentRunStatus::Idle
                            && snap.turns.len() == turns
                            && snap.turns.last().is_some_and(|t| t.completed_at_ms.is_some())
                        {
                            return snap;
                        }
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                })
                .await
                .unwrap_or_else(|_| panic!("{what}：回合应收尾"))
            }
        };
        let wait_marker = |marker: &'static str| {
            let mgr = mgr.clone();
            let id = s.id.clone();
            async move {
                tokio::time::timeout(Duration::from_secs(10), async {
                    loop {
                        let snap = mgr.snapshot(&id).unwrap();
                        if snap.turns.last().is_some_and(|t| {
                            t.items.iter().any(|it| matches!(it, TimelineItem::SystemNotice { text, .. } if text == marker))
                        }) {
                            return snap;
                        }
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                })
                .await
                .unwrap_or_else(|_| panic!("应等到 {marker}"))
            }
        };
        let compact_failures = |snap: &AgentThreadState| -> Vec<String> {
            snap.turns
                .last()
                .unwrap()
                .items
                .iter()
                .filter_map(|it| match it {
                    TimelineItem::SystemNotice {
                        notice_kind: NoticeKind::CompactFailed,
                        text,
                        ..
                    } => Some(text.clone()),
                    _ => None,
                })
                .collect()
        };

        // 1. 没有 result，以 idle 收尾
        send("no-result").await;
        let snap = wait_done(1, "没有 result").await;
        let turn = snap.turns.last().unwrap();
        assert_eq!(turn.status, TurnStatus::Completed);
        assert!(!snap.compacting, "压缩态随 idle 清掉");
        assert!(turn.items.iter().any(|it| matches!(
            it,
            TimelineItem::SystemNotice { notice_kind: NoticeKind::ContextCompacted, .. }
        )));
        assert!(turn.items.iter().any(|it| matches!(
            it,
            TimelineItem::AssistantText { markdown, .. } if markdown == "reply after compaction"
        )));

        // 2. 停止后只有 idle：记中断
        send("stop-idle").await;
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let snap = mgr.snapshot(&s.id).unwrap();
                if snap.turns.len() == 2
                    && snap.turns[1].items.iter().any(|it| matches!(it, TimelineItem::ToolCall { id, .. } if id == "toolu_wait"))
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("工具应先出现");
        mgr.interrupt_async(&s.id).await.unwrap();
        let snap = wait_done(2, "停止后只有 idle").await;
        assert_eq!(snap.turns[1].status, TurnStatus::Interrupted);

        // 3. 子代理压缩不点亮主线；主线压缩点亮
        send("sub-compact").await;
        let snap = wait_marker("marker-sub").await;
        assert!(!snap.compacting, "子代理的压缩帧不能点亮主线活动行");
        mgr.interrupt_async(&s.id).await.unwrap();
        wait_done(3, "子代理压缩").await;

        send("root-compact").await;
        let snap = wait_marker("marker-root").await;
        assert!(snap.compacting, "主线压缩（parent_tool_use_id: null）照常点亮");
        mgr.interrupt_async(&s.id).await.unwrap();
        let snap = wait_done(4, "主线压缩").await;
        assert!(!snap.compacting);

        // 4. 压缩失败报不报
        send("auto-declined").await;
        let snap = wait_done(5, "自动压缩被放弃").await;
        assert_eq!(snap.turns[4].status, TurnStatus::Completed);
        assert!(compact_failures(&snap).is_empty(), "CLI 放弃压缩后照常跑完，不报失败");

        send("auto-failed").await;
        let snap = wait_done(6, "自动压缩失败").await;
        assert_eq!(snap.turns[5].status, TurnStatus::Failed);
        assert_eq!(compact_failures(&snap), vec!["Connection error.".to_string()]);

        send("/compact").await;
        let snap = wait_done(7, "/compact 失败").await;
        assert_eq!(snap.turns[6].status, TurnStatus::Completed);
        assert_eq!(
            compact_failures(&snap),
            vec!["Not enough messages to compact.".to_string()]
        );

        // 5. 上一回合迟到的 idle 不关下一回合
        send("late-idle-1").await;
        wait_done(8, "late-idle-1").await;
        send("late-idle-2").await;
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let snap = mgr.snapshot(&s.id).unwrap();
                if let Some(turn) = snap.turns.get(8) {
                    let has_reply = turn.items.iter().any(|it| matches!(
                        it,
                        TimelineItem::AssistantText { markdown, .. } if markdown == "second"
                    ));
                    if turn.completed_at_ms.is_some() {
                        assert!(has_reply, "迟到的 idle 不能在回复到达前把回合关掉");
                        if snap.status == AgentRunStatus::Idle {
                            return;
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("late-idle-2 应收尾");

        mgr.close_tab(&s.id);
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
        assert!(
            !snap.available_models.is_empty(),
            "应从真实 agy acp 拉到模型表"
        );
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
        assert_eq!(
            after.display_model_label().as_deref(),
            Some("Gemini 4 Hydrogen")
        );
        assert_eq!(after.reasoning_effort.as_deref(), Some("high"));
        assert_eq!(after.display_effort_label().as_deref(), Some("High"));

        mgr.close_tab(&s.id);
        tokio::time::sleep(Duration::from_millis(150)).await;
    });
}

/// B3：Claude 提问预览、子代理元数据、Read 图片、WebSearch 链接与审批记录的 mock。
const MOCK_CLAUDE_B3_JS: &str = r#"
import readline from 'node:readline';

const send = (o) => process.stdout.write(JSON.stringify(o) + '\n');
const result = (id, content, extra = {}) => send({
  type: 'user',
  message: { role: 'user', content: [{ type: 'tool_result', tool_use_id: id, content, is_error: false }] },
  ...extra
});

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.type === 'control_request') {
    const response = msg.request?.subtype === 'initialize'
      ? { models: [], commands: [], current_permission_mode: 'default' }
      : {};
    send({ type: 'control_response', response: { subtype: 'success', request_id: msg.request_id, response } });
  } else if (msg.type === 'user') {
    send({ type: 'system', subtype: 'init', session_id: 'claude-b3-sess', model: 'claude-opus-5-5', permissionMode: 'default' });
    send({
      type: 'control_request',
      request_id: 'ask-b3',
      request: {
        subtype: 'can_use_tool',
        tool_name: 'AskUserQuestion',
        tool_use_id: 'toolu_ask_b3',
        input: {
          questions: [
            {
              question: 'Which layout?',
              header: 'Layout',
              multiSelect: false,
              options: [
                { label: 'Grid', description: 'Two columns', preview: '+---+---+\n| a | b |\n+---+---+' },
                { label: 'List', description: 'One column', preview: '   ' }
              ]
            },
            {
              question: 'Which extras?',
              header: 'Extras',
              multiSelect: true,
              options: [{ label: 'Dark', description: '', preview: 'never shown' }, { label: 'Compact', description: '' }]
            }
          ]
        }
      }
    });
  } else if (msg.type === 'control_response' && msg.response?.request_id === 'ask-b3') {
    send({
      type: 'assistant',
      message: {
        content: [
          { type: 'tool_use', id: 'toolu_task', name: 'Task', input: { description: 'Survey', prompt: 'look around', subagent_type: 'Explore', model: 'haiku' } },
          { type: 'tool_use', id: 'toolu_img', name: 'Read', input: { file_path: 'shots/screen.png' } },
          { type: 'tool_use', id: 'toolu_txt', name: 'Read', input: { file_path: 'README.md' } },
          { type: 'tool_use', id: 'toolu_web', name: 'WebSearch', input: { query: 'gpui animation' } },
          { type: 'tool_use', id: 'toolu_bash', name: 'Bash', input: { command: 'rm -rf build' } }
        ]
      }
    });
    // 子代理任务帧带实时用量；后台 shell 的帧（task_type=local_bash）不算子代理
    send({ type: 'system', subtype: 'task_started', task_id: 't1', tool_use_id: 'toolu_task', task_type: 'local_agent', description: 'Survey' });
    send({ type: 'system', subtype: 'task_progress', task_id: 't1', tool_use_id: 'toolu_task', usage: { total_tokens: 1200, tool_uses: 3, duration_ms: 4000 } });
    send({ type: 'system', subtype: 'task_started', task_id: 't2', tool_use_id: 'toolu_bash', task_type: 'local_bash', usage: { total_tokens: 9 } });
    send({
      type: 'control_request',
      request_id: 'bash-b3',
      request: {
        subtype: 'can_use_tool',
        tool_name: 'Bash',
        tool_use_id: 'toolu_bash',
        input: { command: 'rm -rf build' },
        decision_reason: 'Deletes files'
      }
    });
  } else if (msg.type === 'control_response' && msg.response?.request_id === 'bash-b3') {
    send({
      type: 'control_request',
      request_id: 'write-b3',
      request: {
        subtype: 'can_use_tool',
        tool_name: 'Write',
        tool_use_id: 'toolu_write_b3',
        input: { file_path: 'notes.md', content: 'x\n' }
      }
    });
  } else if (msg.type === 'control_response' && msg.response?.request_id === 'write-b3') {
    result('toolu_img', [{ type: 'image', source: { type: 'base64', media_type: 'image/png', data: 'iVBORw0KGgo=' } }]);
    result('toolu_txt', [{ type: 'text', text: '# readme' }]);
    result('toolu_web', 'Web search results for query: "gpui animation"\n\nLinks: [{"title":"GPUI docs","url":"https://gpui.rs/docs"},{"title":"dup","url":"https://gpui.rs/docs"},{"url":"https://example.com/a"}]\n\nSummary text.');
    result('toolu_task', 'survey done', {
      tool_use_result: { status: 'completed', totalTokens: 34000, totalDurationMs: 12000, totalToolUseCount: 7 }
    });
    send({ type: 'assistant', message: { content: [{ type: 'text', text: 'B3 DONE' }] } });
    send({ type: 'result', subtype: 'success', is_error: false, total_cost_usd: 0.001 });
  }
});
rl.on('close', () => process.exit(0));
"#;

/// B3：Claude 驱动补报提问预览（仅单选）、子代理角色 / 模型 / 用量、Read 看过的图片、
/// WebSearch 结果链接，manager 给审批（拒绝带理由 / 允许）与提问留下结构化记录。
#[test]
fn claude_b3_question_preview_tool_meta_and_interaction_records() {
    use mt_app_core::agent_session::{
        ApprovalRecordTone, InteractionRecord, QuestionRecordAnswer, ToolCallMeta, WebSearchResult,
    };

    let dir = make_temp_dir("claude-b3");
    let bin = write_node_mock_bin(&dir, "mock-claude-b3", MOCK_CLAUDE_B3_JS);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mgr = AgentSessionManager::open_in_memory(
            DriverBinaryConfig {
                codex_path: None,
                claude_path: Some(bin),
                agy_path: None,
                pi_path: None,
            },
            tokio::runtime::Handle::current(),
        )
        .unwrap();
        let s = mgr.create_session(CreateSessionRequest {
            project_id: "p".into(),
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
            &s.id,
            ComposerSubmission {
                text: "b3".into(),
                attachments: vec![],
                steer: false,
                reply_to: None,
            },
        )
        .await
        .unwrap();

        let wait_pending = |want: &'static str| {
            let mgr = mgr.clone();
            let id = s.id.clone();
            async move {
                tokio::time::timeout(Duration::from_secs(10), async {
                    loop {
                        if let Some(p) = mgr.snapshot(&id).and_then(|snap| {
                            snap.pending_interactions
                                .iter()
                                .find(|p| p.request_id() == want)
                                .cloned()
                        }) {
                            return p;
                        }
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                })
                .await
                .unwrap_or_else(|_| panic!("等待交互 {want} 超时"))
            }
        };

        // 1. 提问：单选题的非空预览原样保留、空白预览丢掉；多选题不带预览
        let PendingInteraction::UserQuestion { questions, .. } = wait_pending("ask-b3").await else {
            panic!("应是提问");
        };
        assert_eq!(
            questions[0].options[0].preview.as_deref(),
            Some("+---+---+\n| a | b |\n+---+---+")
        );
        assert_eq!(questions[0].options[1].preview, None);
        assert!(questions[0].shows_previews());
        assert!(questions[1].options.iter().all(|o| o.preview.is_none()));
        assert!(questions.iter().all(|q| q.allow_other && q.shows_answer_field()));
        let mut answers = HashMap::new();
        answers.insert("Which layout?".to_string(), "Grid".to_string());
        mgr.reply_interaction_async(
            &s.id,
            InteractionReply::QuestionAnswers {
                request_id: "ask-b3".into(),
                answers,
            },
        )
        .await
        .unwrap();

        // 2. Bash 审批：带理由拒绝
        wait_pending("bash-b3").await;
        mgr.reply_interaction_async(
            &s.id,
            InteractionReply::Approval {
                request_id: "bash-b3".into(),
                decision: ApprovalDecision::Deny {
                    reason: Some("  use cargo clean  ".into()),
                },
            },
        )
        .await
        .unwrap();
        // 3. Write 审批：允许本次
        wait_pending("write-b3").await;
        mgr.reply_interaction_async(
            &s.id,
            InteractionReply::Approval {
                request_id: "write-b3".into(),
                decision: ApprovalDecision::AllowOnce,
            },
        )
        .await
        .unwrap();

        let snap = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let st = mgr.snapshot(&s.id).unwrap();
                if st.status == AgentRunStatus::Idle
                    && st.turns.last().is_some_and(|t| t.completed_at_ms.is_some())
                {
                    return st;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("回合应完成");
        let items = &snap.turns[0].items;
        let meta_of = |want: &str| -> ToolCallMeta {
            items
                .iter()
                .find_map(|it| match it {
                    TimelineItem::ToolCall { id, meta, .. } if id == want => Some(meta.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("缺工具 {want}"))
        };

        // 子代理：角色 / 模型来自调用参数，用量以 tool_use_result 的整趟数字为准
        let task = meta_of("toolu_task");
        assert_eq!(task.subagent.role.as_deref(), Some("Explore"));
        assert_eq!(task.subagent.model.as_deref(), Some("haiku"));
        assert_eq!(task.subagent.total_tokens, Some(34000));
        assert_eq!(task.subagent.total_duration_ms, Some(12000));
        assert_eq!(task.subagent.tool_use_count, Some(7));
        // 后台 shell 的任务帧不往 Bash 调用上挂子代理数据
        assert!(meta_of("toolu_bash").is_empty());
        // Read 读到图片才记路径；读文本不记
        assert_eq!(meta_of("toolu_img").output_images, vec!["shots/screen.png".to_string()]);
        assert!(meta_of("toolu_txt").is_empty());
        // WebSearch：按 url 去重，缺标题用 url 顶上
        assert_eq!(
            meta_of("toolu_web").web_results,
            vec![
                WebSearchResult {
                    title: "GPUI docs".into(),
                    url: "https://gpui.rs/docs".into()
                },
                WebSearchResult {
                    title: "https://example.com/a".into(),
                    url: "https://example.com/a".into()
                },
            ]
        );

        let records: Vec<&InteractionRecord> = items
            .iter()
            .filter_map(|it| match it {
                TimelineItem::SystemNotice {
                    record: Some(r), ..
                } => Some(r),
                _ => None,
            })
            .collect();
        assert_eq!(records.len(), 3, "提问 / 拒绝 / 允许各一条记录: {records:?}");
        assert!(matches!(
            records[0],
            InteractionRecord::Questions { answers, cancelled: false, at_ms: Some(_) }
                if answers == &vec![
                    QuestionRecordAnswer { question: "Which layout?".into(), answer: "Grid".into(), secret: false },
                    QuestionRecordAnswer { question: "Which extras?".into(), answer: String::new(), secret: false },
                ]
        ));
        assert!(matches!(
            records[1],
            InteractionRecord::Approval {
                tone: ApprovalRecordTone::Denied,
                tool,
                detail: Some(detail),
                reason: Some(reason),
                said: Some(said),
                at_ms: Some(_),
            } if tool == "Bash" && detail == "rm -rf build" && reason == "Deletes files" && said == "use cargo clean"
        ));
        assert!(matches!(
            records[2],
            InteractionRecord::Approval { tone: ApprovalRecordTone::Allowed, tool, said: None, .. }
                if tool == "Write"
        ));
        mgr.close_tab(&s.id);
    });
    let _ = fs::remove_dir_all(&dir);
}

/// B3：Codex 提问的 isOther / isSecret / required / multiline / placeholder 与 imageView 条目。
const MOCK_CODEX_B3_JS: &str = r#"
import readline from 'node:readline';

const send = (o) => process.stdout.write(JSON.stringify(o) + '\n');
let activeThread = null;

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === 'initialize') {
    send({ id: msg.id, result: { userAgent: 'mock-codex/0.145.0', pid: process.pid } });
  } else if (msg.method === 'model/list') {
    send({ id: msg.id, result: { data: [] } });
  } else if (msg.method === 'skills/list') {
    send({ id: msg.id, result: { data: [] } });
  } else if (msg.method === 'thread/start') {
    send({ id: msg.id, result: { thread: { id: 'thr-b3' }, model: 'gpt-5.6-codex', approvalPolicy: 'untrusted', sandbox: { type: 'workspaceWrite' } } });
  } else if (msg.method === 'turn/start') {
    activeThread = msg.params.threadId;
    send({ id: msg.id, result: { turn: { id: 'turn-b3', status: 'inProgress' } } });
    send({ method: 'turn/started', params: { threadId: activeThread, turn: { id: 'turn-b3' } } });
    // 只有 completed、没有 started 的 imageView 也要落成一条工具
    send({ method: 'item/completed', params: { threadId: activeThread, item: { id: 'img-1', type: 'imageView', path: 'C:/tmp/look.png' } } });
    send({ method: 'item/started', params: { threadId: activeThread, item: { id: 'img-2', type: 'imageView', path: 'C:/tmp/again.png' } } });
    send({ method: 'item/completed', params: { threadId: activeThread, item: { id: 'img-2', type: 'imageView', path: 'C:/tmp/again.png' } } });
    send({
      id: 'srv-ask-b3',
      method: 'item/tool/requestUserInput',
      params: {
        threadId: activeThread, turnId: 'turn-b3', itemId: 'ask-item',
        questions: [
          { id: 'q_env', header: 'Env', question: 'Which env?', isOther: false, options: [{ label: 'prod', description: '' }, { label: 'dev', description: '' }] },
          { id: 'q_token', header: 'Token', question: 'API token?', isOther: true, isSecret: true, required: true, placeholder: '  sk-...  ', options: null },
          { id: 'q_notes', header: 'Notes', question: 'Notes?', multiline: true, placeholder: '   ' }
        ]
      }
    });
  } else if (msg.id === 'srv-ask-b3' && msg.result) {
    send({ method: 'serverRequest/resolved', params: { threadId: activeThread, requestId: 'srv-ask-b3' } });
    send({ method: 'item/agentMessage/delta', params: { threadId: activeThread, itemId: 'msg-b3', delta: 'ok' } });
    send({ method: 'turn/completed', params: { threadId: activeThread, turn: { id: 'turn-b3', status: 'completed' } } });
  } else if (msg.method === 'thread/unsubscribe') {
    send({ id: msg.id, result: {} });
  }
});
rl.on('close', () => process.exit(0));
"#;

#[test]
fn codex_b3_question_flags_and_image_view_meta() {
    use mt_app_core::agent_session::{InteractionRecord, QuestionRecordAnswer, ToolCategory};

    let dir = make_temp_dir("codex-b3");
    let bin = write_node_mock_bin(&dir, "mock-codex-b3", MOCK_CODEX_B3_JS);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mgr = AgentSessionManager::open_in_memory(
            DriverBinaryConfig {
                codex_path: Some(bin),
                claude_path: None,
                agy_path: None,
                pi_path: None,
            },
            tokio::runtime::Handle::current(),
        )
        .unwrap();
        let s = mgr.create_session(CreateSessionRequest {
            project_id: "p".into(),
            driver: AgentDriverKind::CodexAppServer,
            cwd: dir.clone(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });
        mgr.send_submission_async(
            &s.id,
            ComposerSubmission {
                text: "b3".into(),
                attachments: vec![],
                steer: false,
                reply_to: None,
            },
        )
        .await
        .unwrap();

        let questions = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(PendingInteraction::UserQuestion { questions, .. }) = mgr
                    .snapshot(&s.id)
                    .and_then(|snap| snap.pending_interactions.first().cloned())
                {
                    return questions;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("应收到 Codex 提问");
        let [env, token, notes] = &questions[..] else {
            panic!("应有 3 题: {questions:?}");
        };
        // isOther=false 且有选项：不给手填框
        assert!(!env.allow_other && !env.shows_answer_field());
        assert!(!env.is_secret && !env.required && !env.multiline);
        // 秘密 + 必答 + 占位去空白
        assert!(token.allow_other && token.is_secret && token.required);
        assert_eq!(token.placeholder.as_deref(), Some("sk-..."));
        // 没写 isOther 的无选项题：仍显示手填框；空白占位当没给
        assert!(!notes.allow_other && notes.options.is_empty() && notes.shows_answer_field());
        assert!(notes.multiline && notes.placeholder.is_none());

        let mut answers = HashMap::new();
        answers.insert("q_env".to_string(), "prod".to_string());
        answers.insert("q_token".to_string(), "sk-secret".to_string());
        mgr.reply_interaction_async(
            &s.id,
            InteractionReply::QuestionAnswers {
                request_id: questions_request_id(&mgr, &s.id),
                answers,
            },
        )
        .await
        .unwrap();

        let snap = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let st = mgr.snapshot(&s.id).unwrap();
                if st.status == AgentRunStatus::Idle
                    && st.turns.last().is_some_and(|t| t.completed_at_ms.is_some())
                {
                    return st;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("回合应完成");
        let items = &snap.turns[0].items;
        for (want_id, want_path) in [("img-1", "C:/tmp/look.png"), ("img-2", "C:/tmp/again.png")] {
            assert!(
                items.iter().any(|it| matches!(
                    it,
                    TimelineItem::ToolCall { id, name, category: ToolCategory::Read, status: ToolStatus::Completed, meta, .. }
                        if id == want_id && name == "view_image" && meta.output_images == vec![want_path.to_string()]
                )),
                "imageView {want_id} 应落成带图片的 Read 工具: {items:?}"
            );
        }
        // 秘密答案进回执时打上 secret 标记，界面据此不回显原文
        assert!(items.iter().any(|it| matches!(
            it,
            TimelineItem::SystemNotice { record: Some(InteractionRecord::Questions { answers, .. }), .. }
                if answers == &vec![
                    QuestionRecordAnswer { question: "Which env?".into(), answer: "prod".into(), secret: false },
                    QuestionRecordAnswer { question: "API token?".into(), answer: "sk-secret".into(), secret: true },
                    QuestionRecordAnswer { question: "Notes?".into(), answer: String::new(), secret: false },
                ]
        )));
        mgr.close_tab(&s.id);
    });
    let _ = fs::remove_dir_all(&dir);
}

/// 当前挂着的提问的 request_id（Codex 的服务端请求 id 由驱动转写）。
fn questions_request_id(
    mgr: &std::sync::Arc<AgentSessionManager>,
    id: &mt_app_core::agent_session::AgentSessionId,
) -> String {
    mgr.snapshot(id)
        .and_then(|snap| {
            snap.pending_interactions
                .first()
                .map(|p| p.request_id().to_string())
        })
        .expect("应有挂着的提问")
}

/// B5 E2E：新会话（分叉出来的会话同理）后台握手期间状态是「连接中」，这时发的第一条消息进了队；
/// 连上（`Initialized`）之后要立刻发出去，不能一直停在「排队中」等一个不会来的回合结束。
#[test]
fn prompt_queued_while_connecting_is_sent_once_connected() {
    use mt_app_core::agent_session::DriverEvent;
    use mt_service::agent_session::SubmissionRoute;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        // 指向一个不存在的可执行文件：不去 PATH 上找真的 agy
        let mgr = AgentSessionManager::open_in_memory(
            DriverBinaryConfig {
                codex_path: None,
                claude_path: None,
                agy_path: Some(std::env::temp_dir().join("mt-no-such-agy-for-test.exe")),
                pi_path: None,
            },
            tokio::runtime::Handle::current(),
        )
        .unwrap();
        let s = mgr.create_session(CreateSessionRequest {
            project_id: "p".into(),
            driver: AgentDriverKind::AgyAcp,
            cwd: std::env::temp_dir(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });
        mgr.apply_driver_events_batch(&s.id, vec![DriverEvent::Connecting]);
        let route = mgr.send_submission(
            &s.id,
            ComposerSubmission {
                text: "first".into(),
                attachments: vec![],
                steer: false,
                reply_to: None,
            },
        );
        assert_eq!(route, SubmissionRoute::Queued, "连接中发的进队");
        assert_eq!(mgr.snapshot(&s.id).unwrap().queued_prompts.len(), 1);

        mgr.apply_driver_events_batch(
            &s.id,
            vec![DriverEvent::Initialized {
                cli_session_id: Some("agy-1".into()),
                model: None,
                effort: None,
                permission_mode: None,
                models: Vec::new(),
                efforts: Vec::new(),
                commands: Vec::new(),
                skills: Vec::new(),
            }],
        );
        let snap = mgr.snapshot(&s.id).unwrap();
        assert!(snap.queued_prompts.is_empty(), "连上就从队里取出来发");
        let sent = snap.turns.last().and_then(|t| {
            t.items.iter().find_map(|it| match it {
                TimelineItem::UserMessage { text, .. } => Some(text.clone()),
                _ => None,
            })
        });
        assert_eq!(sent.as_deref(), Some("first"), "发出去的那条起了回合");
        mgr.close_tab(&s.id);
    });
}

#[test]
fn three_drivers_populate_and_share_subscription_quota() {
    let dir = make_temp_dir("mt-quota-smoke");

    // 1. Mock Claude：initialize 声明 get_usage_detached_v1 + 回合中发 rate_limit_event(5h + 7d)
    let claude_js = r#"
import readline from 'node:readline';
const send = (o) => process.stdout.write(JSON.stringify(o) + '\n');
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.type === 'control_request' && msg.request?.subtype === 'initialize') {
    send({
      type: 'control_response',
      response: {
        subtype: 'success',
        request_id: msg.request_id,
        response: {
          account: { subscriptionType: 'Claude Max' },
          capabilities: ['get_usage_detached_v1'],
          models: [{ value: 'opus', displayName: 'Opus' }],
          commands: []
        }
      }
    });
  } else if (msg.type === 'control_request' && msg.request?.subtype === 'get_usage') {
    send({
      type: 'control_response',
      response: {
        subtype: 'success',
        request_id: msg.request_id,
        response: {
          subscription_type: 'max',
          rate_limits_available: true,
          rate_limits: {
            five_hour: { utilization: 61, resets_at: '2026-12-11T08:00:00Z' },
            seven_day: { utilization: 22, resets_at: '2026-12-15T00:00:00Z' }
          }
        }
      }
    });
  } else if (msg.type === 'user') {
    send({
      type: 'rate_limit_event',
      rate_limit_info: {
        status: 'allowed',
        rateLimitType: 'five_hour',
        resetsAt: 1796972400,
        unifiedWindows: {
          five_hour: { utilization: 0.78, resetsAt: 1796972400, status: 'allowed_warning' },
          seven_day: { utilization: 0.25, resetsAt: 1797166800, status: 'allowed' }
        }
      }
    });
    send({ type: 'assistant', message: { role: 'assistant', content: [{ type: 'text', text: 'ok' }] } });
    send({ type: 'result', is_error: false, total_cost_usd: 0.001 });
  }
});
rl.on('close', () => process.exit(0));
"#;

    // 2. Mock Codex：支持 account/rateLimits/read + 不带 threadId 的 account/rateLimits/updated 推送
    let codex_js = r#"
import readline from 'node:readline';
const send = (o) => process.stdout.write(JSON.stringify(o) + '\n');
let seq = 1;
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === 'initialize') {
    send({ id: msg.id, result: { userAgent: 'mock-codex' } });
  } else if (msg.method === 'model/list') {
    send({ id: msg.id, result: { data: [] } });
  } else if (msg.method === 'skills/list') {
    send({ id: msg.id, result: { data: [] } });
  } else if (msg.method === 'account/rateLimits/read') {
    send({
      id: msg.id,
      result: {
        rateLimits: {
          limitId: 'codex',
          primary: { usedPercent: 30, windowDurationMins: 300, resetsAt: 1796972400 },
          secondary: { usedPercent: 12, windowDurationMins: 10080, resetsAt: 1797166800 },
          planType: 'plus'
        }
      }
    });
  } else if (msg.method === 'thread/start') {
    send({ id: msg.id, result: { thread: { id: `t-${seq++}` }, model: 'gpt-5.6-codex' } });
  } else if (msg.method === 'turn/start') {
    const tid = msg.params.threadId;
    send({ id: msg.id, result: { turn: { id: 'turn-1', status: 'inProgress' } } });
    send({ method: 'turn/started', params: { threadId: tid, turn: { id: 'turn-1' } } });
    // 不带 threadId 的账户级稀疏推送（只更新 primary）
    send({
      method: 'account/rateLimits/updated',
      params: {
        rateLimits: {
          limitId: 'codex',
          primary: { usedPercent: 55, windowDurationMins: 300, resetsAt: 1796972400 },
          secondary: null
        }
      }
    });
    send({ method: 'turn/completed', params: { threadId: tid, turn: { id: 'turn-1', status: 'completed' } } });
  } else if (msg.method === 'thread/unsubscribe') {
    send({ id: msg.id, result: {} });
  }
});
rl.on('close', () => process.exit(0));
"#;

    // 3. Mock AGY：同时支持 `acp` 与 `usage --json`
    let agy_js = r#"
import readline from 'node:readline';
if (process.argv[2] === 'usage') {
  process.stdout.write(JSON.stringify({
    status: 'SUCCESS',
    command: {
      name: 'usage',
      data: {
        groups: [
          {
            name: 'Gemini Models',
            description: 'Models within this group: Gemini 4 Neon, Gemini 4 Carbon',
            buckets: [
              { id: 'gemini-weekly', window: 'weekly', remaining_fraction: 0.56, reset_time: '2026-12-13T03:38:20Z' },
              { id: 'gemini-5h', window: '5h', remaining_fraction: 0.85, reset_time: '2026-12-11T08:39:50Z' }
            ]
          },
          {
            name: 'Claude and GPT models',
            description: 'Models within this group: Claude Opus 5.5',
            buckets: [
              { id: '3p-weekly', window: 'weekly', remaining_fraction: 0.9 },
              { id: '3p-5h', window: '5h', remaining_fraction: 0.8 }
            ]
          }
        ]
      }
    }
  }) + '\n', () => process.exit(0));
} else {
const send = (o) => process.stdout.write(JSON.stringify(o) + '\n');
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === 'initialize') {
    send({ jsonrpc: '2.0', id: msg.id, result: { protocolVersion: 1, agentCapabilities: {} } });
  } else if (msg.method === 'session/new') {
    send({
      jsonrpc: '2.0',
      id: msg.id,
      result: {
        sessionId: 'agy-q-1',
        _meta: { antigravity: { tier: { name: 'Google AI Ultra' } } },
        configOptions: [
          {
            id: 'model', category: 'model', currentValue: 'gemini-4-neon',
            options: [
              { value: 'gemini-4-neon', name: 'Gemini 4 Neon' },
              { value: 'claude-opus-5-5', name: 'Claude Opus 5.5' }
            ]
          },
          {
            id: 'mode', category: 'mode', currentValue: 'default',
            options: [{ value: 'default', name: 'Default' }]
          }
        ]
      }
    });
  } else if (msg.method === 'session/close') {
    send({ jsonrpc: '2.0', id: msg.id, result: {} });
  }
});
rl.on('close', () => process.exit(0));
}
"#;

    let claude_bin = write_node_mock_bin(&dir, "mock-claude-q", claude_js);
    let codex_bin = write_node_mock_bin(&dir, "mock-codex-q", codex_js);
    let agy_bin = write_node_mock_bin(&dir, "mock-agy-q", agy_js);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        let mgr = AgentSessionManager::open_in_memory(
            DriverBinaryConfig {
                codex_path: Some(codex_bin),
                claude_path: Some(claude_bin),
                agy_path: Some(agy_bin),
                pi_path: None,
            },
            tokio::runtime::Handle::current(),
        )
        .unwrap();

        // ── Claude：热连拿 get_usage，发一轮拿 rate_limit_event 并同步到第二个 Claude 页签 ──
        let c1 = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::ClaudeStream,
            cwd: dir.clone(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: true,
            ephemeral: true,
        });
        let c2 = mgr.create_session(CreateSessionRequest {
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

        let c1_init = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let st = mgr.snapshot(&c1.id).unwrap();
                if st.subscription_quota.is_some() {
                    return st;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("Claude 握手后应拿到 get_usage 初始订阅额度");
        assert_eq!(
            c1_init.subscription_quota.as_ref().unwrap().groups[0].windows[0]
                .used_percent_rounded(),
            61
        );

        mgr.send_submission_async(
            &c1.id,
            ComposerSubmission {
                text: "hi".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let c1_after = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let st = mgr.snapshot(&c1.id).unwrap();
                if st
                    .subscription_quota
                    .as_ref()
                    .is_some_and(|q| q.groups[0].windows[0].used_percent_rounded() == 78)
                {
                    return st;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("Claude rate_limit_event 应刷新 5h/7d 额度");
        let cq = c1_after.subscription_quota.unwrap();
        assert_eq!(cq.groups[0].windows[0].label, "5h");
        assert_eq!(cq.groups[0].windows[0].used_percent_rounded(), 78);
        assert_eq!(cq.groups[0].windows[1].label, "7d");
        assert_eq!(cq.groups[0].windows[1].used_percent_rounded(), 25);
        // 第二个未连接的 Claude 页签也已收到跨页签同步
        let c2_q = mgr.snapshot(&c2.id).unwrap().subscription_quota.unwrap();
        assert_eq!(c2_q.groups[0].windows[0].used_percent_rounded(), 78);

        // ── Codex：初始 account/rateLimits/read + 回合内稀疏 account/rateLimits/updated（无 threadId）──
        let x1 = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::CodexAppServer,
            cwd: dir.clone(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: true,
            ephemeral: true,
        });
        let x1_init = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let st = mgr.snapshot(&x1.id).unwrap();
                if st.subscription_quota.is_some() {
                    return st;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("Codex 初始化应拿到 account/rateLimits/read");
        assert_eq!(
            x1_init.subscription_quota.as_ref().unwrap().groups[0].windows[0]
                .used_percent_rounded(),
            30
        );
        mgr.send_submission_async(
            &x1.id,
            ComposerSubmission {
                text: "run".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let x1_after = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let st = mgr.snapshot(&x1.id).unwrap();
                if st
                    .subscription_quota
                    .as_ref()
                    .is_some_and(|q| q.groups[0].windows[0].used_percent_rounded() == 55)
                {
                    return st;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("Codex 稀疏 account/rateLimits/updated 应更新 primary 且保留 secondary");
        let xq = x1_after.subscription_quota.unwrap();
        assert_eq!(xq.groups[0].windows[0].label, "5h");
        assert_eq!(xq.groups[0].windows[0].used_percent_rounded(), 55);
        assert_eq!(xq.groups[0].windows[1].label, "7d");
        assert_eq!(xq.groups[0].windows[1].used_percent_rounded(), 12);

        // ── AGY：热连后台调 `agy usage --json`，返回 Gemini 与 3P 两组 5h/7d ──
        let a1 = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::AgyAcp,
            cwd: dir.clone(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: true,
            ephemeral: true,
        });
        let a1_after = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let st = mgr.snapshot(&a1.id).unwrap();
                if st.subscription_quota.is_some() {
                    return st;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("AGY 热连后应经 `agy usage --json` 拿到订阅额度");
        let aq = a1_after.subscription_quota.unwrap();
        assert_eq!(aq.plan_label.as_deref(), Some("Google AI Ultra"));
        assert_eq!(aq.groups.len(), 2);
        let gem = aq
            .select_group(Some("gemini-4-neon"), Some("Gemini 4 Neon"))
            .unwrap();
        assert_eq!(gem.windows[0].label, "5h");
        assert_eq!(gem.windows[0].used_percent_rounded(), 15);
        assert_eq!(gem.windows[1].label, "7d");
        assert_eq!(gem.windows[1].used_percent_rounded(), 44);

        mgr.close_tab(&c1.id);
        mgr.close_tab(&c2.id);
        mgr.close_tab(&x1.id);
        mgr.close_tab(&a1.id);
        tokio::time::sleep(Duration::from_millis(150)).await;
    });

    let _ = fs::remove_dir_all(&dir);
}

/// 端到端验证 Claude `get_context_usage({ detail: "summary" })` 权威报告、
/// `autoCompactWindow` 优先收窄并重算百分比、分类明细（counted / deferred）、
/// `compact_boundary` 压缩后刷新以及切换模型后立即清空上下文用量。
#[test]
fn claude_get_context_usage_categories_autocompact_compaction_and_model_switch_smoke() {
    use mt_app_core::agent_session::ContextUsageKind;

    const MOCK_CLAUDE_CONTEXT_JS: &str = r#"
import readline from 'node:readline';

const send = (o) => process.stdout.write(JSON.stringify(o) + '\n');
let compacted = false;
let currentModel = 'claude-opus-5-5';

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
              { value: 'opus', resolvedModel: 'claude-opus-5-5', displayName: 'Opus' },
              { value: 'sonnet', resolvedModel: 'claude-sonnet-5-5', displayName: 'Sonnet' }
            ],
            commands: [],
            current_permission_mode: 'default'
          }
        }
      });
    } else if (sub === 'get_context_usage') {
      if (msg.request?.detail !== 'summary') {
        process.exit(91);
      }
      // 切到 sonnet 后模拟不支持或拒绝返回，验证前端保持清空不残留旧模型数据
      if (currentModel === 'claude-sonnet-5-5') {
        send({
          type: 'control_response',
          response: {
            subtype: 'error',
            request_id: msg.request_id,
            error: 'unavailable after switch'
          }
        });
        return;
      }
      const response = compacted
        ? {
            model: currentModel,
            totalTokens: 18000,
            rawMaxTokens: 200000,
            maxTokens: 200000,
            percentage: 9,
            categories: [
              { name: 'Messages', tokens: 12000 },
              { name: 'System prompt', tokens: 6000 },
              { name: 'MCP tools', tokens: 12000, isDeferred: true }
            ]
          }
        : {
            model: currentModel,
            totalTokens: 75000,
            rawMaxTokens: 200000,
            maxTokens: 200000,
            percentage: 38,
            isAutoCompactEnabled: true,
            autoCompactThreshold: 165000,
            categories: [
              { name: 'System prompt', tokens: 15000 },
              { name: 'Messages', tokens: 50000 },
              { name: 'Memory files', tokens: 10000 },
              { name: 'Empty bucket', tokens: 0 },
              { name: 'MCP tools', tokens: 12000, isDeferred: true }
            ]
          };
      send({
        type: 'control_response',
        response: {
          subtype: 'success',
          request_id: msg.request_id,
          response
        }
      });
    } else if (sub === 'set_model') {
      currentModel = msg.request.model === 'sonnet' ? 'claude-sonnet-5-5' : 'claude-opus-5-5';
      send({
        type: 'control_response',
        response: {
          subtype: 'success',
          request_id: msg.request_id,
          response: { model: currentModel }
        }
      });
    }
  } else if (msg.type === 'user') {
    const rawContent = msg.message?.content;
    const text = typeof rawContent === 'string'
      ? rawContent
      : (Array.isArray(rawContent) ? rawContent.map((b) => b.text || '').join('') : '');
    send({
      type: 'system',
      subtype: 'init',
      session_id: 'claude-ctx-1',
      model: currentModel,
      claude_code_version: '2.1.310',
      permissionMode: 'default'
    });
    if (text.includes('trigger-compact')) {
      compacted = true;
      send({ type: 'system', subtype: 'status', status: 'compacting' });
      send({
        type: 'system',
        subtype: 'compact_boundary',
        compact_metadata: { pre_tokens: 75000, post_tokens: 18000 }
      });
      send({
        type: 'result',
        subtype: 'success',
        is_error: false,
        total_cost_usd: 0.02,
        usage: { input_tokens: 1000, output_tokens: 100, cache_read_input_tokens: 17000 },
        modelUsage: { [currentModel]: { contextWindow: 200000 } }
      });
    } else {
      send({
        type: 'assistant',
        message: {
          model: currentModel,
          content: [{ type: 'text', text: 'Done!' }],
          usage: {
            input_tokens: 5000,
            output_tokens: 400,
            cache_read_input_tokens: 68000,
            cache_creation_input_tokens: 2000
          }
        }
      });
      send({
        type: 'result',
        subtype: 'success',
        is_error: false,
        total_cost_usd: 0.01,
        usage: {
          input_tokens: 5000,
          output_tokens: 400,
          cache_read_input_tokens: 68000,
          cache_creation_input_tokens: 2000
        },
        // 故意夹带一个 1M 辅助模型：不能按 .max() 错认成 1M
        modelUsage: {
          'claude-helper-1m': { contextWindow: 1000000 },
          [currentModel]: { contextWindow: 200000 }
        }
      });
    }
  }
});
rl.on('close', () => process.exit(0));
"#;

    let dir = make_temp_dir("claude-ctx-smoke");
    let claude_bin = write_node_mock_bin(&dir, "mock-claude-ctx", MOCK_CLAUDE_CONTEXT_JS);
    // 项目级 autoCompactWindow = 150000：优先于 200000 原始窗口，且应重算 percentage = 75000/150000 = 50%
    fs::create_dir_all(dir.join(".claude")).unwrap();
    fs::write(
        dir.join(".claude").join("settings.local.json"),
        r#"{ "modelSettings": { "claude-opus-5-5": { "autoCompactWindow": 150000 } } }"#,
    )
    .unwrap();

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
                pi_path: None,
            },
            tokio::runtime::Handle::current(),
        )
        .unwrap();

        let s1 = mgr.create_session(CreateSessionRequest {
            project_id: "p-ctx".into(),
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
                text: "first turn".into(),
                attachments: vec![],
                steer: false,
                reply_to: None,
            },
        )
        .await
        .unwrap();

        // 等 get_context_usage 权威报告落盘（Report + categories）
        let snap1 = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let st = mgr.snapshot(&s1.id).unwrap();
                if st.status == AgentRunStatus::Idle
                    && st.usage.context_usage_kind == Some(ContextUsageKind::Report)
                    && !st.usage.context_categories.is_empty()
                {
                    return st;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("expected Claude get_context_usage Report");

        let summary1 = snap1.usage.context_usage_summary().expect("summary1");
        assert_eq!(summary1.used_tokens, Some(75_000));
        assert_eq!(summary1.window_tokens, Some(150_000));
        assert_eq!(
            summary1.percentage, 50,
            "autoCompactWindow 收窄后应按 75k/150k 重算为 50%，而非 CLI 原报 38%"
        );
        assert!(!summary1.estimated);
        assert_eq!(
            summary1
                .counted_rows
                .iter()
                .map(|r| (r.name.as_str(), r.tokens))
                .collect::<Vec<_>>(),
            vec![
                ("Messages", 50_000),
                ("System prompt", 15_000),
                ("Memory files", 10_000),
            ]
        );
        assert_eq!(summary1.deferred_rows.len(), 1);
        assert_eq!(summary1.deferred_rows[0].name, "MCP tools");
        assert_eq!(summary1.deferred_rows[0].tokens, 12_000);

        // 第二轮触发 compact_boundary：刷新为压缩后的 18k/150k = 12%
        mgr.send_submission_async(
            &s1.id,
            ComposerSubmission {
                text: "trigger-compact".into(),
                attachments: vec![],
                steer: false,
                reply_to: None,
            },
        )
        .await
        .unwrap();

        let snap2 = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let st = mgr.snapshot(&s1.id).unwrap();
                if st.status == AgentRunStatus::Idle
                    && st.usage.context_usage_kind == Some(ContextUsageKind::Report)
                    && st.usage.context_used_tokens == Some(18_000)
                {
                    return st;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("expected post-compaction Report");

        let summary2 = snap2.usage.context_usage_summary().expect("summary2");
        assert_eq!(summary2.used_tokens, Some(18_000));
        assert_eq!(summary2.window_tokens, Some(150_000));
        assert_eq!(summary2.percentage, 12);

        // 切换模型：立即清空陈旧上下文用量（隐藏圆环）
        mgr.set_model(&s1.id, "sonnet".into());
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let st = mgr.snapshot(&s1.id).unwrap();
                if st.model.as_deref() == Some("sonnet")
                    && st.usage.context_usage_summary().is_none()
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("expected context usage cleared after model switch");

        // 等待异步 set_model + get_context_usage(error) 往返收尾后，仍保持清空
        tokio::time::sleep(Duration::from_millis(150)).await;
        let snap3 = mgr.snapshot(&s1.id).unwrap();
        assert!(snap3.usage.context_usage_summary().is_none());
        assert_eq!(snap3.usage.context_used_tokens, None);
        assert_eq!(snap3.usage.context_window_tokens, None);
        assert!(snap3.usage.context_categories.is_empty());

        mgr.close_tab(&s1.id);
    });
    let _ = fs::remove_dir_all(&dir);
}

const MOCK_AGY_MCP_APPROVAL_JS: &str = r#"
import readline from 'node:readline';

const send = (o) => process.stdout.write(JSON.stringify(o) + '\n');
let sessSeq = 1;
let permSeq = 1;
const sessions = new Map();
const pendingPerms = new Map();

function buildConfigOptions(st) {
  return [
    {
      id: 'model',
      name: 'Model',
      category: 'model',
      type: 'select',
      currentValue: st.model,
      options: [
        { value: 'gemini-4-neon', name: 'Gemini 4 Neon' },
        { value: 'gemini-4-hydrogen', name: 'Gemini 4 Hydrogen' }
      ]
    },
    {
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
    }
  ];
}

function sendNextStep(ctx) {
  const step = ctx.steps[ctx.idx];
  if (!step) {
    send({
      jsonrpc: '2.0',
      method: 'session/update',
      params: {
        sessionId: ctx.sessionId,
        update: {
          sessionUpdate: 'agent_message_chunk',
          content: { type: 'text', text: `completed:${ctx.approved}` }
        }
      }
    });
    send({
      jsonrpc: '2.0',
      id: ctx.promptRpcId,
      result: { stopReason: 'end_turn', usage: { inputTokens: 100, outputTokens: 10 } }
    });
    return;
  }
  const pid = `mcp-perm-${permSeq++}`;
  pendingPerms.set(pid, { ctx, step });
  send({
    jsonrpc: '2.0',
    id: pid,
    method: 'session/request_permission',
    params: {
      sessionId: ctx.sessionId,
      toolCall: {
        toolCallId: `call_${pid}`,
        name: 'call_mcp_tool',
        kind: 'execute',
        title: `MCP Tool ${step.tool}`,
        rawInput: {
          ServerName: step.server,
          ToolName: step.tool,
          Arguments: { path: step.path }
        }
      },
      options: [
        { optionId: 'allow', name: 'Allow', kind: 'allow_once' },
        { optionId: 'deny', name: 'Deny', kind: 'reject_once' }
      ]
    }
  });
}

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === 'initialize') {
    if (!msg.params?.clientCapabilities?.elicitation?.form) {
      process.stderr.write('MISSING elicitation.form CAPABILITY\n');
      process.exit(97);
    }
    send({
      jsonrpc: '2.0',
      id: msg.id,
      result: { protocolVersion: 1, agentInfo: { name: 'Mock Agy MCP', version: '1.5.29' } }
    });
  } else if (msg.method === 'session/new') {
    const sid = `agy-mcp-${sessSeq++}`;
    const st = { model: 'gemini-4-neon', mode: 'default' };
    sessions.set(sid, st);
    send({
      jsonrpc: '2.0',
      id: msg.id,
      result: { sessionId: sid, configOptions: buildConfigOptions(st) }
    });
  } else if (msg.method === 'session/set_config_option') {
    const { sessionId, configId, value } = msg.params;
    const st = sessions.get(sessionId);
    if (st) {
      if (configId === 'model') st.model = value;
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
    const text = msg.params?.prompt?.find((b) => b.type === 'text')?.text || '';
    if (text === 'ask-qa') {
      const eid = `elicit-${permSeq++}`;
      pendingPerms.set(eid, {
        kind: 'elicit',
        sessionId: msg.params.sessionId,
        promptRpcId: msg.id
      });
      send({
        jsonrpc: '2.0',
        id: eid,
        method: 'elicitation/create',
        params: {
          sessionId: msg.params.sessionId,
          toolCallId: `call_${eid}`,
          mode: 'form',
          message: 'The agent has 2 questions.',
          requestedSchema: {
            type: 'object',
            properties: {
              q1: {
                type: 'string',
                title: '清理范围',
                oneOf: [
                  { const: '1', title: '(Recommended) 仅清理增量缓存' },
                  { const: '2', title: '清空整个 target' }
                ]
              },
              q1_other: { type: 'string', title: 'Other' },
              q2: {
                type: 'array',
                title: '保留哪些目录',
                items: {
                  anyOf: [
                    { const: '1', title: 'deps' },
                    { const: '2', title: 'wt-mgui' }
                  ]
                }
              },
              q2_other: { type: 'string', title: 'Other' }
            }
          }
        }
      });
      return;
    }
    const ctx = {
      sessionId: msg.params.sessionId,
      promptRpcId: msg.id,
      idx: 0,
      approved: 0,
      steps: [
        { server: 'ai-memory', tool: 'memory_read_page', path: 'a.md' },
        { server: 'ai-memory', tool: 'memory_read_page', path: 'b.md' },
        { server: 'ai-memory', tool: 'memory_delete_page', path: 'c.md' }
      ]
    };
    sendNextStep(ctx);
  } else if (msg.id && msg.result && pendingPerms.has(msg.id)) {
    const entry = pendingPerms.get(msg.id);
    pendingPerms.delete(msg.id);
    if (entry.kind === 'elicit') {
      const res = msg.result;
      if (res?.action === 'accept') {
        send({
          jsonrpc: '2.0',
          method: 'session/update',
          params: {
            sessionId: entry.sessionId,
            update: {
              sessionUpdate: 'agent_message_chunk',
              content: { type: 'text', text: `qa:${JSON.stringify(res.content)}` }
            }
          }
        });
        send({
          jsonrpc: '2.0',
          id: entry.promptRpcId,
          result: { stopReason: 'end_turn', usage: { inputTokens: 80, outputTokens: 12 } }
        });
      } else {
        send({
          jsonrpc: '2.0',
          id: entry.promptRpcId,
          result: { stopReason: 'cancelled' }
        });
      }
      return;
    }
    const { ctx } = entry;
    if (msg.result?.outcome?.outcome === 'cancelled') {
      send({
        jsonrpc: '2.0',
        id: ctx.promptRpcId,
        result: { stopReason: 'cancelled' }
      });
      return;
    }
    if (msg.result?.outcome?.outcome === 'selected' && msg.result?.outcome?.optionId === 'allow') {
      ctx.approved++;
    }
    ctx.idx++;
    sendNextStep(ctx);
  } else if (msg.method === 'session/close') {
    sessions.delete(msg.params.sessionId);
    send({ jsonrpc: '2.0', id: msg.id, result: {} });
  }
});
rl.on('close', () => process.exit(0));
"#;

/// 端到端回归：
/// 1. `agy acp` 仅提供 `allow_once`/`reject_once` 时，MCP 工具点一次「本会话允许」后同工具后续自动放行，
///    但同 server 下的其他 MCP 工具仍会询问；且卡片按 Generic 渲染、不再误判为 Command；
/// 2. `FullAccess` 按会话隔离自动放行，切模型不丢 `FullAccess`，切进 `Plan` 立即停止自动放行，
///    同进程里的 `Manual` 会话不受影响。
#[test]
fn agy_mcp_session_allow_and_full_access_isolation_smoke() {
    use mt_app_core::agent_session::ApprovalDetail;

    let dir = make_temp_dir("agy-mcp-approval-smoke");
    let agy_bin = write_node_mock_bin(&dir, "mock-agy-mcp", MOCK_AGY_MCP_APPROVAL_JS);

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
                pi_path: None,
            },
            tokio::runtime::Handle::current(),
        )
        .unwrap();

        // ── 场景 1：Auto 模式下的 MCP 卡片分类与「本会话允许」精确匹配 ──
        let s1 = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::AgyAcp,
            cwd: dir.clone(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Auto,
            warm_connect: false,
            ephemeral: true,
        });

        mgr.send_submission_async(
            &s1.id,
            ComposerSubmission {
                text: "mcp-repeat".into(),
                attachments: vec![],
                steer: false,
                reply_to: None,
            },
        )
        .await
        .unwrap();

        // 第 1 次 memory_read_page 弹窗：必须是 Generic（不是 Command），且带 acceptForSession
        let req1 = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(snap) = mgr.snapshot(&s1.id)
                    && let Some(PendingInteraction::ToolApproval {
                        request_id,
                        tool_name,
                        detail,
                        available_decisions,
                        ..
                    }) = snap.pending_interactions.first()
                {
                    return (
                        request_id.clone(),
                        tool_name.clone(),
                        detail.clone(),
                        available_decisions.clone(),
                    );
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("expected first MCP permission prompt");
        assert_eq!(req1.1, "ai-memory / memory_read_page");
        assert!(matches!(req1.2, ApprovalDetail::Generic { .. }));
        assert!(req1.3.iter().any(|d| d == "acceptForSession"));

        // 点「本会话允许」：第 2 次 memory_read_page 应自动放行，直接跳到第 3 次 memory_delete_page
        mgr.reply_interaction_async(
            &s1.id,
            InteractionReply::Approval {
                request_id: req1.0,
                decision: ApprovalDecision::AllowForSession,
            },
        )
        .await
        .unwrap();

        let req3 = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(snap) = mgr.snapshot(&s1.id)
                    && let Some(PendingInteraction::ToolApproval {
                        request_id,
                        tool_name,
                        ..
                    }) = snap.pending_interactions.first()
                {
                    return (request_id.clone(), tool_name.clone());
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("expected prompt for different MCP tool memory_delete_page");
        assert_eq!(
            req3.1, "ai-memory / memory_delete_page",
            "第二次 memory_read_page 应自动放行，只为不同工具 memory_delete_page 弹窗"
        );

        mgr.reply_interaction_async(
            &s1.id,
            InteractionReply::Approval {
                request_id: req3.0,
                decision: ApprovalDecision::AllowOnce,
            },
        )
        .await
        .unwrap();

        let snap1 = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let st = mgr.snapshot(&s1.id).unwrap();
                if st.status == AgentRunStatus::Idle {
                    return st;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("s1 turn should complete");
        assert!(
            snap1
                .turns
                .last()
                .unwrap()
                .items
                .iter()
                .any(|it| matches!(it, TimelineItem::AssistantText { markdown, .. } if markdown.contains("completed:3"))),
            "3 次 MCP 调用都应执行通过"
        );

        // ── 场景 2：FullAccess 按会话隔离、切模型不丢、进 Plan 立即停用 ──
        let s2 = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::AgyAcp,
            cwd: dir.clone(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::FullAccess,
            warm_connect: false,
            ephemeral: true,
        });
        mgr.ensure_connected(&s2.id).await.unwrap();
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(
            mgr.snapshot(&s2.id).unwrap().permission_mode,
            PermissionMode::FullAccess,
            "握手后应保持完全访问，不被服务端回报的 auto 冲掉"
        );

        // 切模型后仍保持 FullAccess
        mgr.set_model(&s2.id, "gemini-4-hydrogen".into());
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let st = mgr.snapshot(&s2.id).unwrap();
                if st.model.as_deref() == Some("gemini-4-hydrogen") {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("model switch should finish");
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(
            mgr.snapshot(&s2.id).unwrap().permission_mode,
            PermissionMode::FullAccess,
            "切模型后 config_option_update 不应把完全访问冲回 Auto"
        );

        // FullAccess 会话发消息：3 次 MCP 审批全部静默自动放行
        mgr.send_submission_async(
            &s2.id,
            ComposerSubmission {
                text: "mcp-repeat".into(),
                attachments: vec![],
                steer: false,
                reply_to: None,
            },
        )
        .await
        .unwrap();
        let snap2 = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let st = mgr.snapshot(&s2.id).unwrap();
                if st.status == AgentRunStatus::Idle {
                    return st;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("FullAccess turn should auto-approve all MCP calls");
        assert!(snap2.pending_interactions.is_empty());
        assert!(
            snap2
                .turns
                .last()
                .unwrap()
                .items
                .iter()
                .any(|it| matches!(it, TimelineItem::AssistantText { markdown, .. } if markdown.contains("completed:3")))
        );

        // 同进程里的 Manual 会话 s3 绝不被 s2 的 FullAccess 污染
        let s3 = mgr.create_session(CreateSessionRequest {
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
        mgr.send_submission_async(
            &s3.id,
            ComposerSubmission {
                text: "mcp-repeat".into(),
                attachments: vec![],
                steer: false,
                reply_to: None,
            },
        )
        .await
        .unwrap();
        let s3_perm = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(snap) = mgr.snapshot(&s3.id)
                    && let Some(PendingInteraction::ToolApproval { request_id, .. }) =
                        snap.pending_interactions.first()
                {
                    return request_id.clone();
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("Manual session must still prompt even when sibling session is FullAccess");
        mgr.reply_interaction_async(
            &s3.id,
            InteractionReply::Approval {
                request_id: s3_perm,
                decision: ApprovalDecision::CancelTurn,
            },
        )
        .await
        .unwrap();

        // s2 切进 Plan 后立即停止自动放行，切回 FullAccess 后恢复自动放行
        mgr.set_permission_mode(&s2.id, PermissionMode::Plan);
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(
            mgr.snapshot(&s2.id).unwrap().permission_mode,
            PermissionMode::Plan
        );
        mgr.send_submission_async(
            &s2.id,
            ComposerSubmission {
                text: "mcp-repeat".into(),
                attachments: vec![],
                steer: false,
                reply_to: None,
            },
        )
        .await
        .unwrap();
        let s2_plan_perm = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(snap) = mgr.snapshot(&s2.id)
                    && let Some(PendingInteraction::ToolApproval { request_id, .. }) =
                        snap.pending_interactions.first()
                {
                    return request_id.clone();
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("Plan mode must not auto-approve");
        mgr.reply_interaction_async(
            &s2.id,
            InteractionReply::Approval {
                request_id: s2_plan_perm,
                decision: ApprovalDecision::CancelTurn,
            },
        )
        .await
        .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if mgr.snapshot(&s2.id).unwrap().status == AgentRunStatus::Idle {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("Plan turn should settle");

        mgr.set_permission_mode(&s2.id, PermissionMode::FullAccess);
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(
            mgr.snapshot(&s2.id).unwrap().permission_mode,
            PermissionMode::FullAccess
        );
        mgr.send_submission_async(
            &s2.id,
            ComposerSubmission {
                text: "mcp-repeat".into(),
                attachments: vec![],
                steer: false,
                reply_to: None,
            },
        )
        .await
        .unwrap();
        let snap2_again = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let st = mgr.snapshot(&s2.id).unwrap();
                if st.status == AgentRunStatus::Idle && st.turns.len() == 3 {
                    return st;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("FullAccess restored should auto-approve again");
        assert!(snap2_again.pending_interactions.is_empty());

        // ── 场景 3：即使处于 FullAccess，elicitation/create QA 提问卡仍会弹出并正常提交回传 ──
        mgr.send_submission_async(
            &s2.id,
            ComposerSubmission {
                text: "ask-qa".into(),
                attachments: vec![],
                steer: false,
                reply_to: None,
            },
        )
        .await
        .unwrap();
        let qa_req = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(snap) = mgr.snapshot(&s2.id)
                    && let Some(PendingInteraction::UserQuestion {
                        request_id,
                        questions,
                        ..
                    }) = snap.pending_interactions.first()
                {
                    return (request_id.clone(), questions.clone());
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("FullAccess session must still surface elicitation/create QA card");
        assert_eq!(qa_req.1.len(), 2);
        assert_eq!(qa_req.1[0].question, "清理范围");
        assert!(qa_req.1[0].allow_other);
        assert_eq!(qa_req.1[1].question, "保留哪些目录");
        assert!(qa_req.1[1].multi_select);

        let mut qa_answers = std::collections::HashMap::new();
        qa_answers.insert("q1".into(), "(Recommended) 仅清理增量缓存".into());
        qa_answers.insert("q2".into(), "deps, wt-mgui, custom-dir".into());
        mgr.reply_interaction_async(
            &s2.id,
            InteractionReply::QuestionAnswers {
                request_id: qa_req.0,
                answers: qa_answers,
            },
        )
        .await
        .unwrap();

        let snap2_qa = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let st = mgr.snapshot(&s2.id).unwrap();
                if st.status == AgentRunStatus::Idle && st.turns.len() == 4 {
                    return st;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("QA turn should complete with encoded answers");
        let qa_reply_text = snap2_qa
            .turns
            .last()
            .unwrap()
            .items
            .iter()
            .find_map(|it| match it {
                TimelineItem::AssistantText { markdown, .. } => Some(markdown.as_str()),
                _ => None,
            })
            .expect("expected assistant reply");
        assert!(
            qa_reply_text.contains(r#""q1":"1""#)
                && qa_reply_text.contains(r#""q2":["1","2"]"#)
                && qa_reply_text.contains(r#""q2_other":"custom-dir""#),
            "unexpected elicitation response payload: {qa_reply_text}"
        );

        mgr.close_tab(&s1.id);
        mgr.close_tab(&s2.id);
        mgr.close_tab(&s3.id);
    });

    let _ = fs::remove_dir_all(&dir);
}

/// mock `pi --mode rpc`：严格 JSONL，按 id 回包；`prompt` 预检后回 `disposition`，随后推一整轮事件
/// （思考 / 文本 / bash / edit，消息里带 `confirm` / `pick` 时中途弹扩展对话框等回复，带 `slow` 时
/// 停在流式中等 `abort`）；`compact` 推压缩事件；收到的每一帧记进 `calls.log`。
const MOCK_PI_RPC_JS: &str = r#"
import readline from 'node:readline';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

if (process.env.MINITERM_PTY_ID) {
  process.stderr.write('LEAKED MINITERM_PTY_ID\n');
  process.exit(99);
}
const here = path.dirname(fileURLToPath(import.meta.url));
const log = (o) => fs.appendFileSync(path.join(here, 'calls.log'), JSON.stringify(o) + '\n');
const send = (o) => process.stdout.write(JSON.stringify(o) + '\n');
const ok = (id, command, data) =>
  send(data === undefined ? { id, type: 'response', command, success: true }
                          : { id, type: 'response', command, success: true, data });
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
log({ argv: process.argv.slice(2) });

const models = [
  { provider: 'anthropic', id: 'claude-x', name: 'Claude X', reasoning: true, contextWindow: 200000 },
  { provider: 'openai', id: 'gpt-y', name: 'GPT Y', reasoning: true, contextWindow: 400000,
    thinkingLevelMap: { minimal: null, xhigh: 'xhigh' } },
];
// 标记文件模拟 pi 的启动形态：start-unknown = 扩展 provider 赶不上选默认模型（模型一直是 unknown，
// 直到 set_model）；no-models = 真没登录（unknown 且一个可用模型都没有）
const UNKNOWN = { provider: 'unknown', id: 'unknown', contextWindow: 0 };
if (fs.existsSync(path.join(here, 'no-models'))) models.length = 0;
let model = fs.existsSync(path.join(here, 'start-unknown')) || models.length === 0 ? UNKNOWN : models[0];
let thinkingLevel = 'medium';
let streaming = false;
let compacting = false;
let pendingDialog = null;
let abortRun = null;

const dialog = (req) => new Promise((resolve) => {
  const id = 'dlg-' + Math.random().toString(36).slice(2);
  pendingDialog = { id, resolve };
  send({ type: 'extension_ui_request', id, ...req });
});

async function run(message) {
  streaming = true;
  let aborted = false;
  const abortP = new Promise((r) => { abortRun = () => { aborted = true; r(); }; });
  send({ type: 'agent_start' });
  send({ type: 'message_start', message: { role: 'user', content: [{ type: 'text', text: message }] } });
  send({ type: 'message_end', message: { role: 'user', content: [{ type: 'text', text: message }] } });
  send({ type: 'turn_start' });
  send({ type: 'message_start', message: { role: 'assistant', content: [] } });
  if (message.includes('slow')) {
    send({ type: 'message_update', assistantMessageEvent: { type: 'text_delta', contentIndex: 0, delta: 'Working' } });
    await abortP;
    send({ type: 'message_end', message: { role: 'assistant', content: [{ type: 'text', text: 'Working' }], stopReason: 'aborted' } });
  } else {
    send({ type: 'message_update', assistantMessageEvent: { type: 'thinking_delta', contentIndex: 0, delta: 'Thinking about it' } });
    send({ type: 'message_update', assistantMessageEvent: { type: 'thinking_end', contentIndex: 0, content: 'Thinking about it' } });
    send({ type: 'message_update', assistantMessageEvent: { type: 'text_delta', contentIndex: 1, delta: 'Pi ' } });
    send({ type: 'message_update', assistantMessageEvent: { type: 'text_delta', contentIndex: 1, delta: 'DONE!' } });
    send({ type: 'message_update', assistantMessageEvent: { type: 'text_end', contentIndex: 1, content: 'Pi DONE!' } });
    send({ type: 'message_end', message: { role: 'assistant', content: [
      { type: 'thinking', thinking: 'Thinking about it' }, { type: 'text', text: 'Pi DONE!' } ] } });
    send({ type: 'tool_execution_start', toolCallId: 'bash-1', toolName: 'bash', args: { command: 'echo hi' } });
    send({ type: 'tool_execution_update', toolCallId: 'bash-1', toolName: 'bash', args: { command: 'echo hi' },
           partialResult: { content: [{ type: 'text', text: 'hi' }] } });
    send({ type: 'tool_execution_end', toolCallId: 'bash-1', toolName: 'bash',
           result: { content: [{ type: 'text', text: 'hi\n' }], details: { exit_code: 0 } }, isError: false });
    if (message.includes('confirm')) {
      const answer = await dialog({ method: 'confirm', title: 'Run deploy?', message: 'This deploys to prod.' });
      log({ dialogAnswer: answer });
    }
    if (message.includes('pick')) {
      const answer = await dialog({ method: 'select', title: 'Pick one', options: ['', 'beta'] });
      log({ dialogAnswer: answer });
    }
    send({ type: 'tool_execution_start', toolCallId: 'edit-1', toolName: 'edit',
           args: { path: 'a.txt', edits: [{ oldText: 'x', newText: 'y' }] } });
    send({ type: 'tool_execution_end', toolCallId: 'edit-1', toolName: 'edit',
           result: { content: [{ type: 'text', text: 'Successfully replaced 1 block(s) in a.txt.' }],
                     details: { patch: '--- a.txt\n+++ a.txt\n@@ -1,1 +1,2 @@\n-x\n+y\n+z\n' } } });
  }
  send({ type: 'turn_end' });
  streaming = false;
  abortRun = null;
  send({ type: 'agent_end', messages: [], willRetry: false });
  send({ type: 'agent_settled', aborted });
}

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', async (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  log(msg);
  if (msg.type === 'extension_ui_response') {
    if (pendingDialog && pendingDialog.id === msg.id) {
      const d = pendingDialog;
      pendingDialog = null;
      d.resolve(msg);
    }
    return;
  }
  switch (msg.type) {
    case 'get_state':
      ok(msg.id, 'get_state', { model, thinkingLevel, isStreaming: streaming, isCompacting: compacting,
        sessionFile: path.join(here, 'pi-sess-1.jsonl'), sessionId: 'pi-sess-1', pendingMessageCount: 0 });
      break;
    case 'get_available_models':
      ok(msg.id, 'get_available_models', { models });
      break;
    case 'get_commands':
      ok(msg.id, 'get_commands', { commands: [
        { name: 'review', description: 'Review code', source: 'extension' },
        { name: 'skill:demo-pi', description: 'Demo', source: 'skill' } ] });
      break;
    case 'set_model': {
      const m = models.find((x) => x.provider === msg.provider && x.id === msg.modelId);
      if (!m) {
        send({ id: msg.id, type: 'response', command: 'set_model', success: false, error: 'Model not found' });
        break;
      }
      model = m;
      if (m.thinkingLevelMap && m.thinkingLevelMap[thinkingLevel] === null) thinkingLevel = 'low';
      ok(msg.id, 'set_model', m);
      break;
    }
    case 'set_thinking_level':
      thinkingLevel = msg.level;
      ok(msg.id, 'set_thinking_level');
      send({ type: 'thinking_level_changed', level: msg.level });
      break;
    case 'get_session_stats':
      ok(msg.id, 'get_session_stats', { sessionId: 'pi-sess-1',
        tokens: { input: 1200, output: 34, cacheRead: 200, cacheWrite: 0, total: 1434 }, cost: 0.12,
        contextUsage: { tokens: 1400, contextWindow: model.contextWindow, percent: 0.7 } });
      break;
    case 'prompt':
      if (streaming) {
        ok(msg.id, 'prompt', { disposition: 'queued' });
        break;
      }
      ok(msg.id, 'prompt', { disposition: 'started' });
      run(msg.message);
      break;
    case 'abort':
      if (abortRun) { const a = abortRun; abortRun = null; a(); }
      await sleep(20);
      ok(msg.id, 'abort');
      break;
    case 'compact': {
      compacting = true;
      send({ type: 'compaction_start', reason: 'manual' });
      await sleep(30);
      compacting = false;
      const result = { summary: 's', firstKeptEntryId: 'e1', tokensBefore: 5000, estimatedTokensAfter: 800 };
      send({ type: 'compaction_end', reason: 'manual', result, aborted: false, willRetry: false });
      ok(msg.id, 'compact', result);
      break;
    }
    default:
      send({ id: msg.id, type: 'response', command: msg.type, success: false, error: `Unknown command: ${msg.type}` });
  }
});
rl.on('close', () => process.exit(0));
"#;

/// pi 自身的启动竞态：扩展注册的 provider 赶不上启动时选默认模型，`get_state` 的模型一直是
/// `unknown`。可用模型里有就按「会话自带 → pi 设置的默认 → 第一个」补选、照常开回合；
/// 一个可用模型都没有才报没登录。
#[test]
fn pi_mock_rpc_recovers_unknown_startup_model_smoke() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    // ── 竞态：补选会话自带的模型，回合照常
    let dir = make_temp_dir("pi-unknown");
    fs::write(dir.join("start-unknown"), "").unwrap();
    let pi_bin = write_node_mock_bin(&dir, "mock-pi", MOCK_PI_RPC_JS);
    rt.block_on(async {
        let mgr = AgentSessionManager::open_in_memory(
            DriverBinaryConfig {
                pi_path: Some(pi_bin),
                ..DriverBinaryConfig::default()
            },
            tokio::runtime::Handle::current(),
        )
        .unwrap();
        let s = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::PiRpc,
            cwd: dir.clone(),
            worktree_branch: None,
            model: Some("openai/gpt-y".into()),
            effort: None,
            permission_mode: PermissionMode::FullAccess,
            warm_connect: false,
            ephemeral: true,
        });
        mgr.ensure_connected(&s.id).await.unwrap();
        let snap = mgr.snapshot(&s.id).unwrap();
        assert_eq!(snap.model.as_deref(), Some("openai/gpt-y"));
        assert!(pi_calls(&dir).iter().any(|c| c["type"] == "set_model"
            && c["provider"] == "openai"
            && c["modelId"] == "gpt-y"));
        mgr.send_submission_async(
            &s.id,
            ComposerSubmission {
                text: "hello".into(),
                ..ComposerSubmission::default()
            },
        )
        .await
        .unwrap();
        let snap = wait_idle_turns(&mgr, &s.id, 1, "turn after recovered model").await;
        assert_eq!(
            snap.turns[0].status,
            mt_app_core::agent_session::TurnStatus::Completed
        );
        mgr.close_tab(&s.id);
    });
    let _ = fs::remove_dir_all(&dir);

    // ── 真没登录：一个可用模型都没有，连接失败并说明原因
    let dir = make_temp_dir("pi-nomodels");
    fs::write(dir.join("no-models"), "").unwrap();
    let pi_bin = write_node_mock_bin(&dir, "mock-pi", MOCK_PI_RPC_JS);
    rt.block_on(async {
        let mgr = AgentSessionManager::open_in_memory(
            DriverBinaryConfig {
                pi_path: Some(pi_bin),
                ..DriverBinaryConfig::default()
            },
            tokio::runtime::Handle::current(),
        )
        .unwrap();
        let s = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::PiRpc,
            cwd: dir.clone(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::FullAccess,
            warm_connect: false,
            ephemeral: true,
        });
        let err = mgr.ensure_connected(&s.id).await.unwrap_err();
        assert!(
            format!("{err:#}").contains("no authenticated model provider"),
            "{err:#}"
        );
        assert!(!pi_calls(&dir).iter().any(|c| c["type"] == "set_model"));
        mgr.close_tab(&s.id);
    });
    let _ = fs::remove_dir_all(&dir);
}

/// 等会话回到空闲且回合数为 `turns`、最后一回合已收尾。
async fn wait_idle_turns(
    mgr: &std::sync::Arc<AgentSessionManager>,
    id: &mt_app_core::agent_session::AgentSessionId,
    turns: usize,
    what: &str,
) -> mt_app_core::agent_session::AgentThreadState {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let snap = mgr.snapshot(id).unwrap();
            if snap.status == AgentRunStatus::Idle
                && snap.turns.len() == turns
                && snap
                    .turns
                    .last()
                    .is_some_and(|t| t.completed_at_ms.is_some())
            {
                return snap;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "等待「{what}」收尾超时: {:?}",
            mgr.snapshot(id).map(|s| (s.status, s.turns.len()))
        )
    })
}

fn pi_calls(dir: &Path) -> Vec<serde_json::Value> {
    read_jsonl(&dir.join("calls.log"))
}

/// pi `--mode rpc`：握手（模型目录按 provider/id、推理档位按 thinkingLevelMap、命令表去技能补
/// compact、pi 技能目录）、流式思考 / 文本 / 工具（编辑收尾换 pi 的补丁）、确认框与单选框双向
/// 回复、`agent_settled` + `get_state` 收尾、会话统计、切模型 / 强度、插话、打断、`/compact`。
#[test]
fn pi_mock_rpc_turn_dialogs_steer_interrupt_and_compact_smoke() {
    let dir = make_temp_dir("pi-smoke");
    fs::create_dir_all(dir.join(".pi/skills/demo-pi")).unwrap();
    fs::write(
        dir.join(".pi/skills/demo-pi/SKILL.md"),
        "---\nname: demo-pi\ndescription: Demo pi skill\n---\n",
    )
    .unwrap();
    let pi_bin = write_node_mock_bin(&dir, "mock-pi", MOCK_PI_RPC_JS);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        let mgr = AgentSessionManager::open_in_memory(
            DriverBinaryConfig {
                pi_path: Some(pi_bin),
                ..DriverBinaryConfig::default()
            },
            tokio::runtime::Handle::current(),
        )
        .unwrap();
        let s = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::PiRpc,
            cwd: dir.clone(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::FullAccess,
            warm_connect: false,
            ephemeral: true,
        });
        mgr.ensure_connected(&s.id).await.unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;

        let init = mgr.snapshot(&s.id).unwrap();
        assert_eq!(init.cli_session_id.as_deref(), Some("pi-sess-1"));
        assert_eq!(init.model.as_deref(), Some("anthropic/claude-x"));
        assert_eq!(init.reasoning_effort.as_deref(), Some("medium"));
        assert_eq!(init.permission_mode, PermissionMode::FullAccess);
        assert_eq!(init.available_models.len(), 2);
        assert_eq!(init.available_efforts.len(), 5, "claude-x：off..high");
        let commands: Vec<&str> = init
            .available_commands
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(commands, ["compact", "review"]);
        assert!(init.available_skills.iter().any(|sk| sk.name == "demo-pi"));
        assert_eq!(init.usage.context_window_tokens, Some(200_000));
        let argv = &pi_calls(&dir)[0]["argv"];
        assert_eq!(argv, &serde_json::json!(["--mode", "rpc", "--no-session"]));

        // ── 一整轮：思考 / 文本 / bash / 确认框 / edit
        mgr.send_submission_async(
            &s.id,
            ComposerSubmission {
                text: "please confirm the deploy".into(),
                ..ComposerSubmission::default()
            },
        )
        .await
        .unwrap();
        let confirm_id = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(snap) = mgr.snapshot(&s.id)
                    && let Some(PendingInteraction::ToolApproval {
                        request_id, title, ..
                    }) = snap.pending_interactions.first()
                {
                    assert_eq!(title, "Run deploy?");
                    return request_id.clone();
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("expected pi confirm dialog");
        mgr.reply_interaction_async(
            &s.id,
            InteractionReply::Approval {
                request_id: confirm_id.clone(),
                decision: ApprovalDecision::AllowOnce,
            },
        )
        .await
        .unwrap();
        let snap = wait_idle_turns(&mgr, &s.id, 1, "confirm turn").await;
        let turn = snap.turns.last().unwrap();
        assert!(turn.items.iter().any(|it| matches!(
            it,
            TimelineItem::Thinking { text, finished: true, .. } if text == "Thinking about it"
        )));
        assert!(turn.items.iter().any(|it| matches!(
            it,
            TimelineItem::AssistantText { markdown, finished: true, .. } if markdown == "Pi DONE!"
        )));
        assert!(turn.items.iter().any(|it| matches!(
            it,
            TimelineItem::ToolCall { name, output_text, status: ToolStatus::Completed, exit_code: Some(0), .. }
                if name == "bash" && output_text == "hi\n"
        )));
        assert!(turn.items.iter().any(|it| matches!(
            it,
            TimelineItem::ToolCall { name, file_diff: Some(diff), .. }
                if name == "edit" && diff.added_lines == 2 && diff.removed_lines == 1
        )));
        assert_eq!(snap.usage.input_tokens, 1200);
        assert_eq!(snap.usage.context_used_tokens, Some(1400));
        assert!(snap.pending_interactions.is_empty());
        let answer = pi_calls(&dir)
            .into_iter()
            .find_map(|c| c.get("dialogAnswer").cloned())
            .expect("confirm answer logged");
        assert_eq!(answer["confirmed"], serde_json::json!(true));
        assert_eq!(answer["id"], serde_json::json!(confirm_id));

        // ── 单选框：空串选项显示成「Empty value」，回包带回原值
        mgr.send_submission_async(
            &s.id,
            ComposerSubmission {
                text: "pick a channel".into(),
                ..ComposerSubmission::default()
            },
        )
        .await
        .unwrap();
        let (select_id, key) = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(snap) = mgr.snapshot(&s.id)
                    && let Some(PendingInteraction::UserQuestion {
                        request_id,
                        questions,
                        ..
                    }) = snap.pending_interactions.first()
                {
                    assert_eq!(questions[0].options[0].label, "Empty value");
                    return (request_id.clone(), questions[0].key.clone());
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("expected pi select dialog");
        mgr.reply_interaction_async(
            &s.id,
            InteractionReply::QuestionAnswers {
                request_id: select_id,
                answers: HashMap::from([(key, "Empty value".to_string())]),
            },
        )
        .await
        .unwrap();
        wait_idle_turns(&mgr, &s.id, 2, "select turn").await;
        let answers: Vec<serde_json::Value> = pi_calls(&dir)
            .into_iter()
            .filter_map(|c| c.get("dialogAnswer").cloned())
            .collect();
        assert_eq!(answers[1]["value"], serde_json::json!(""));

        // ── 切模型：推理档位按新模型的 thinkingLevelMap（minimal 被映射成 null → 不支持）
        mgr.set_model(&s.id, "openai/gpt-y".into());
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let st = mgr.snapshot(&s.id).unwrap();
                if st.model.as_deref() == Some("openai/gpt-y")
                    && st.available_efforts.iter().any(|e| e.id == "xhigh")
                    && st.usage.context_window_tokens == Some(400_000)
                {
                    assert!(!st.available_efforts.iter().any(|e| e.id == "minimal"));
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("set_model should switch to openai/gpt-y");
        mgr.set_effort(&s.id, "xhigh".into());
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(pi_calls(&dir).iter().any(|c| c["type"] == "set_thinking_level"
            && c["level"] == "xhigh"));
        assert!(pi_calls(&dir).iter().any(|c| c["type"] == "set_model"
            && c["provider"] == "openai"
            && c["modelId"] == "gpt-y"));

        // ── 慢回合：插话走 prompt(streamingBehavior = steer)，再打断
        mgr.send_submission_async(
            &s.id,
            ComposerSubmission {
                text: "slow task".into(),
                ..ComposerSubmission::default()
            },
        )
        .await
        .unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let st = mgr.snapshot(&s.id).unwrap();
                if st.status == AgentRunStatus::Working
                    && st.turns.last().is_some_and(|t| {
                        t.items.iter().any(|it| {
                            matches!(it, TimelineItem::AssistantText { markdown, .. } if markdown == "Working")
                        })
                    })
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("slow turn should be streaming");
        let route = mgr.send_submission(
            &s.id,
            ComposerSubmission {
                text: "also check tests".into(),
                steer: true,
                ..ComposerSubmission::default()
            },
        );
        assert_eq!(route, mt_service::agent_session::SubmissionRoute::Steered);
        tokio::time::timeout(Duration::from_secs(5), async {
            while !pi_calls(&dir).iter().any(|c| {
                c["type"] == "prompt"
                    && c["message"] == "also check tests"
                    && c["streamingBehavior"] == "steer"
            }) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("steer prompt should reach pi");
        mgr.interrupt_async(&s.id).await.unwrap();
        let snap = wait_idle_turns(&mgr, &s.id, 3, "interrupted turn").await;
        assert_eq!(
            snap.turns.last().unwrap().status,
            mt_app_core::agent_session::TurnStatus::Interrupted
        );

        // ── /compact 走 RPC compact，留「Context compacted」分隔行
        mgr.send_submission_async(
            &s.id,
            ComposerSubmission {
                text: "/compact keep API notes".into(),
                ..ComposerSubmission::default()
            },
        )
        .await
        .unwrap();
        let snap = wait_idle_turns(&mgr, &s.id, 4, "compact").await;
        assert!(pi_calls(&dir).iter().any(|c| c["type"] == "compact"
            && c["customInstructions"] == "keep API notes"));
        assert!(!pi_calls(&dir)
            .iter()
            .any(|c| c["type"] == "prompt" && c["message"] == "/compact keep API notes"));
        assert!(snap.turns.last().unwrap().items.iter().any(|it| matches!(
            it,
            TimelineItem::SystemNotice { notice_kind: mt_app_core::agent_session::NoticeKind::ContextCompacted, .. }
        )));

        mgr.close_tab(&s.id);
    });

    let _ = fs::remove_dir_all(&dir);
}
