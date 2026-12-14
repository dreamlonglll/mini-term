//! Google Antigravity CLI (`agy acp`) 原生 ACP (JSON-RPC 2.0 over stdio) 协议驱动（共享进程池）。
//!
//! 实测口径（`Antigravity ACP Server 1.5.27` 实机 Spike）：
//! 1. **标准 JSON-RPC 2.0 线缆**：所有请求/通知/响应均携带 `"jsonrpc": "2.0"`；
//! 2. **单进程多会话复用**：共享一个常驻 `agy acp` 子进程（避免每个页签重复冷启 language server），
//!    按 `sessionId` 多路分发 `session/update` 与 `session/request_permission`；
//! 3. **动态配置表（`configOptions`）**：`session/new` / `session/resume` / `session/fork` 与
//!    `session/set_config_option` 均返回权威 `configOptions` 数组，含 `category = "model"`、
//!    `"thought_level"`（思考/推理强度，按当前所选模型动态出现或隐藏）与 `"mode"`（`default` /
//!    `accept-edits` / `auto` / `plan`），全部支持会话内实时热切；
//! 4. **非阻塞回合分发**：`session/prompt` 在回合结束后才返回 `{ stopReason, usage }`，驱动在写入
//!    请求后立即返回并由后台任务等待回包，确保回合运行中 `session/cancel`、审批应答与配置切换零死锁；
//! 5. **环境隔离**：经 `transport::spawn_stdio_process` 强制清除 `MINITERM_PTY_ID`，Windows 下挂载
//!    `CREATE_NO_WINDOW` + Job Object。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use base64::Engine as _;
use mt_ai::AgentKind;
use mt_app_core::agent_session::{
    AgentErrorInfo, ApprovalDecision, ApprovalDetail, ApprovalSuggestion, ComposerSubmission,
    ContextUsageUpdate, DiffChangeKind, DriverEvent, EffortOption, InlineFileDiff,
    InteractionReply, InteractiveQuestion, InteractiveQuestionOption, MessageAttachment,
    ModelOption, NoticeKind, NoticeLevel, PendingInteraction, PermissionMode, PlanStep,
    PlanStepStatus, QuotaGroup, QuotaWindow, QuotaWindowStatus, SkillOption, SlashCommandOption,
    SubscriptionQuota, ToolStatus, TurnOutcome, build_unified_file_patch, format_effort_label,
    is_compact_command, parse_agy_model_hints, question_option_label,
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::process::ChildStdin;
use tokio::sync::{Mutex as AsyncMutex, Notify, mpsc, oneshot};

use super::transport::{read_jsonl_line, spawn_stdio_process, write_jsonl_line};

/// 控制类 RPC 超时（首次 `session/new` 会冷启 Antigravity language server，预留 45s）。
const CTRL_RPC_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Clone, Debug)]
struct AcpPermissionOption {
    option_id: String,
    kind: String,
}

/// 宿主侧「本会话允许」的精确匹配键（ACP 服务端未提供 `allow_always` 时由宿主按会话兜底）。
///
/// 不对 shell 命令（`run_command` 等）提供通配键，避免把单条命令的授权静默扩大成任意命令放行。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum AcpSessionAllowKey {
    /// 单个 MCP 工具：按 `(server, tool)` 精确匹配，避免允许读工具连带放行写/删工具。
    McpTool { server: String, tool: String },
    /// 具名非 shell 工具（如文件编辑 / 浏览器 / 具名集成）。
    Tool(String),
}

struct PendingAcpPermission {
    session_id: String,
    raw_id: Value,
    options: Vec<AcpPermissionOption>,
    session_allow_key: Option<AcpSessionAllowKey>,
}

#[derive(Clone, Debug)]
enum AcpElicitationFieldKind {
    SingleSelect {
        /// `(const_value, display_label)`
        options: Vec<(String, String)>,
        other_key: Option<String>,
    },
    MultiSelect {
        /// `(const_value, display_label)`
        options: Vec<(String, String)>,
        other_key: Option<String>,
    },
    Boolean,
    Text,
}

#[derive(Clone, Debug)]
struct AcpElicitationField {
    key: String,
    kind: AcpElicitationFieldKind,
}

struct PendingAcpElicitation {
    session_id: String,
    raw_id: Value,
    fields: Vec<AcpElicitationField>,
}

/// 每个 ACP 会话的流式分段状态：用于把无 block id 的连续 chunk 归并为时间线条目，
/// 并在工具调用前后切出新的文本/思考段以保留准确的时间顺序。
#[derive(Default)]
struct AcpSessionStreamState {
    segment_seq: u64,
    active_thinking_id: Option<String>,
    /// 当前思考段第一个 chunk 到达的时刻（推理时长的起点）。
    thinking_started_ms: Option<i64>,
    active_text_id: Option<String>,
    tool_started_at: HashMap<String, i64>,
    /// 正在执行上下文压缩（对齐 orca `ANTIGRAVITY_ACP_DIALECT.compactionUsageIsStale = true`：
    /// 压缩期间 `usage_update` 带的是压缩摘要调用的压缩前总量，必须忽略）。
    compacting: bool,
    /// 本回合是用户发的 `/compact`。
    compact_turn: bool,
    /// 本回合 agent 自己报过 `compaction_update`：压缩的结局以它为准。
    compaction_reported: bool,
    /// 本回合压缩已收尾（分隔行 / 失败行已出），不再补。
    compaction_settled: bool,
}

impl AcpSessionStreamState {
    fn reset_turn(&mut self) {
        self.active_thinking_id = None;
        self.thinking_started_ms = None;
        self.active_text_id = None;
        self.tool_started_at.clear();
        self.compacting = false;
        self.compact_turn = false;
        self.compaction_reported = false;
        self.compaction_settled = false;
    }

    /// 开一个 `/compact` 回合：活动行立刻显示「正在压缩」，之后的 usage 是压缩前的读数。
    fn begin_compact_turn(&mut self) -> DriverEvent {
        self.compact_turn = true;
        self.compacting = true;
        DriverEvent::Compacting { active: true }
    }

    /// `/compact` 回合的压缩到此算成功：收起活动行、补分隔行、作废压缩前的读数。
    ///
    /// agy 1.5.29 的 `/compact` 不发 `compaction_update`，也不回话：只有一条压缩前的 stale
    /// `usage_update` 然后 `end_turn`；带说明时压缩完再把说明当一句话回复（实测）。照 orca
    /// `acpCompactionEnd`，正常收尾即压缩成功；回合里先出了回复 / 工具，说明压缩已经做完，
    /// 分隔行就落在回复前面，回复之后的 usage 也是压缩后的真实读数。
    fn settle_compact_turn(&mut self) -> Vec<DriverEvent> {
        if !self.compact_turn || self.compaction_settled {
            return Vec::new();
        }
        self.compaction_settled = true;
        self.compacting = false;
        acp_compaction_done_events()
    }

    /// 回复 / 工具到了：agent 没自己报压缩进度时，`/compact` 回合的压缩就此收尾。
    fn settle_compact_turn_on_output(&mut self) -> Vec<DriverEvent> {
        if self.compaction_reported {
            return Vec::new();
        }
        self.settle_compact_turn()
    }

    /// 回合收尾：压缩还没收尾时的收尾事件（`session/prompt` 回包的 `usage` 始终是整回合累计消耗，
    /// 由 `parse_acp_prompt_result_usage` 只记 token 统计、绝不覆盖上下文占用）。
    fn finish_turn_compaction(&mut self, completed: bool) -> Vec<DriverEvent> {
        let events = if completed && self.compact_turn && !self.compaction_settled {
            self.settle_compact_turn()
        } else if self.compacting {
            // agent 自己开的压缩没报完就收尾了：成功收尾时压缩前的读数一样作废
            let mut out = vec![DriverEvent::Compacting { active: false }];
            if completed {
                out.push(DriverEvent::ContextUsageUpdated(
                    ContextUsageUpdate::Unknown {
                        clear_window: false,
                    },
                ));
            }
            out
        } else {
            Vec::new()
        };
        self.compacting = false;
        self.compaction_settled = true;
        events
    }

    fn next_thinking_id(&mut self) -> String {
        if let Some(id) = &self.active_thinking_id {
            return id.clone();
        }
        self.segment_seq += 1;
        let id = format!("agy-think-{}", self.segment_seq);
        self.active_thinking_id = Some(id.clone());
        self.thinking_started_ms = Some(chrono::Utc::now().timestamp_millis());
        id
    }

    /// 收尾当前思考段：时长 = 第一个 chunk 到下一个非思考块（正文 / 工具）开始或回合结束。
    fn finish_thinking(&mut self) -> Option<DriverEvent> {
        let started = self.thinking_started_ms.take();
        self.active_thinking_id
            .take()
            .map(|item_id| DriverEvent::ThinkingFinished {
                item_id,
                duration_ms: started.map(|s| {
                    chrono::Utc::now()
                        .timestamp_millis()
                        .saturating_sub(s)
                        .max(0) as u64
                }),
            })
    }

    fn next_text_id(&mut self) -> String {
        if let Some(id) = &self.active_text_id {
            return id.clone();
        }
        self.segment_seq += 1;
        let id = format!("agy-text-{}", self.segment_seq);
        self.active_text_id = Some(id.clone());
        id
    }

    fn close_text_segment(&mut self) {
        self.active_text_id = None;
    }
}

/// 从 ACP `session/new` / `session/set_config_option` / `config_option_update` 解析出的配置快照。
#[derive(Clone, Debug, Default)]
pub struct AcpParsedConfig {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission_mode: Option<PermissionMode>,
    pub models: Option<Vec<ModelOption>>,
    pub efforts: Option<Vec<EffortOption>>,
}

pub struct AgyAttachResult {
    pub session_id: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission_mode: Option<PermissionMode>,
    pub models: Vec<ModelOption>,
    pub efforts: Vec<EffortOption>,
    pub commands: Vec<SlashCommandOption>,
    pub skills: Vec<SkillOption>,
    pub quota: Option<SubscriptionQuota>,
}

/// 单条共享的 `agy acp` 长驻子进程。
struct AgyAcpProcess {
    stdin: Arc<AsyncMutex<Option<ChildStdin>>>,
    next_id: AtomicI64,
    pending_rpc: Arc<Mutex<HashMap<i64, oneshot::Sender<Result<Value>>>>>,
    pending_permissions: Arc<Mutex<HashMap<String, PendingAcpPermission>>>,
    pending_elicitations: Arc<Mutex<HashMap<String, PendingAcpElicitation>>>,
    subscribers: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<DriverEvent>>>>,
    stream_states: Arc<Mutex<HashMap<String, AcpSessionStreamState>>>,
    cached_commands: Arc<Mutex<HashMap<String, Vec<SlashCommandOption>>>>,
    /// 当前处于「完全访问」（`PermissionMode::FullAccess`）的 ACP `sessionId` 集合。
    /// 按会话隔离：只对该集合里的会话自动放行仍升级上来的 `session/request_permission`。
    full_access_sessions: Arc<Mutex<HashSet<String>>>,
    /// 各会话已点击「本会话允许」的工具规则（服务端只给 `allow_once` 时由宿主兜底生效）。
    session_allowed_rules: Arc<Mutex<HashMap<String, HashSet<AcpSessionAllowKey>>>>,
    graceful: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
}

impl AgyAcpProcess {
    async fn spawn_and_initialize(binary_override: Option<&Path>, cwd: &Path) -> Result<Arc<Self>> {
        let args = vec!["acp".to_string()];
        // SSH 交互抄送：全部 agy 会话共用这一个进程、ACP 也不收会话级环境变量，只能注入
        // 进程级的共享地址；一次调用归哪个会话由宿主按在跑的工具判（`ssh_activity::route`）
        let feed =
            crate::ssh_activity::shared_agent_feed_value(crate::ssh_activity::AGY_SHARED_KEY);
        let env: Vec<(&str, &str)> = feed
            .as_deref()
            .map(|feed| (crate::ssh_activity::feed_env_name(), feed))
            .into_iter()
            .collect();
        let transport = spawn_stdio_process("agy", &args, cwd, binary_override, &env)?;

        let stdin = Arc::new(AsyncMutex::new(Some(transport.stdin)));
        let pending_rpc: Arc<Mutex<HashMap<i64, oneshot::Sender<Result<Value>>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let pending_permissions: Arc<Mutex<HashMap<String, PendingAcpPermission>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let pending_elicitations: Arc<Mutex<HashMap<String, PendingAcpElicitation>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let subscribers: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<DriverEvent>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let stream_states: Arc<Mutex<HashMap<String, AcpSessionStreamState>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let cached_commands: Arc<Mutex<HashMap<String, Vec<SlashCommandOption>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let full_access_sessions: Arc<Mutex<HashSet<String>>> =
            Arc::new(Mutex::new(HashSet::new()));
        let session_allowed_rules: Arc<Mutex<HashMap<String, HashSet<AcpSessionAllowKey>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let graceful = Arc::new(AtomicBool::new(false));
        let alive = Arc::new(AtomicBool::new(true));

        let proc_arc = Arc::new(Self {
            stdin,
            next_id: AtomicI64::new(1),
            pending_rpc: Arc::clone(&pending_rpc),
            pending_permissions: Arc::clone(&pending_permissions),
            pending_elicitations: Arc::clone(&pending_elicitations),
            subscribers: Arc::clone(&subscribers),
            stream_states: Arc::clone(&stream_states),
            cached_commands: Arc::clone(&cached_commands),
            full_access_sessions: Arc::clone(&full_access_sessions),
            session_allowed_rules: Arc::clone(&session_allowed_rules),
            graceful: Arc::clone(&graceful),
            alive: Arc::clone(&alive),
        });

        // 后台 stdout 读取任务
        let mut reader = transport.stdout;
        let mut child = transport.child;
        let reader_proc = Arc::clone(&proc_arc);
        tokio::spawn(async move {
            let mut line_buf = Vec::with_capacity(8192);
            loop {
                match read_jsonl_line(&mut reader, &mut line_buf).await {
                    Ok(Some(line)) => {
                        if line.trim().is_empty() {
                            continue;
                        }
                        match serde_json::from_str::<Value>(&line) {
                            Ok(val) => reader_proc.dispatch_inbound(val),
                            Err(err) => {
                                tracing::debug!(
                                    target: "mt_service::agy",
                                    error = %err,
                                    raw = %line.chars().take(160).collect::<String>(),
                                    "忽略非 JSON stdout 行"
                                );
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(err) => {
                        tracing::warn!(target: "mt_service::agy", error = %err, "读取 agy acp stdout 失败");
                        break;
                    }
                }
            }

            reader_proc.alive.store(false, Ordering::SeqCst);
            let exit_code = child.wait_or_kill(Duration::from_secs(2)).await;
            let stderr_tail = child.stderr_tail(8);
            let is_graceful = reader_proc.graceful.load(Ordering::SeqCst);

            let drained: Vec<_> = reader_proc.pending_rpc.lock().drain().collect();
            for (_, tx) in drained {
                let _ = tx.send(Err(anyhow!("agy acp 进程已关闭")));
            }
            reader_proc.pending_permissions.lock().clear();
            reader_proc.pending_elicitations.lock().clear();
            reader_proc.full_access_sessions.lock().clear();
            reader_proc.session_allowed_rules.lock().clear();

            let subs: Vec<_> = reader_proc.subscribers.lock().values().cloned().collect();
            for tx in subs {
                let _ = tx.send(DriverEvent::ProcessExited {
                    graceful: is_graceful,
                    exit_code,
                    stderr_tail: stderr_tail.clone(),
                });
            }
        });

        // JSON-RPC 2.0 ACP initialize 握手
        proc_arc
            .request(
                "initialize",
                json!({
                    "protocolVersion": 1,
                    "clientCapabilities": {
                        "fs": {
                            "readTextFile": false,
                            "writeTextFile": false
                        },
                        "terminal": false,
                        "elicitation": {
                            "form": {}
                        }
                    },
                    "clientInfo": {
                        "name": "mini-term",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }),
                CTRL_RPC_TIMEOUT,
            )
            .await
            .context("agy acp initialize 握手失败")?;

        Ok(proc_arc)
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    async fn send_raw(&self, payload: &Value) -> Result<()> {
        let mut guard = self.stdin.lock().await;
        let stdin = guard
            .as_mut()
            .ok_or_else(|| anyhow!("agy acp stdin 已关闭"))?;
        write_jsonl_line(stdin, payload).await
    }

    /// 发出 JSON-RPC 2.0 请求并在写入 stdin 后返回等待响应的 `oneshot::Receiver`。
    async fn send_request_rx(
        &self,
        method: &str,
        params: Value,
    ) -> Result<(i64, oneshot::Receiver<Result<Value>>)> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending_rpc.lock().insert(id, tx);

        let frame = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        if let Err(err) = self.send_raw(&frame).await {
            self.pending_rpc.lock().remove(&id);
            return Err(err);
        }
        Ok((id, rx))
    }

    async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        let (id, rx) = self.send_request_rx(method, params).await?;
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(anyhow!("agy acp RPC {method} 通道已关闭")),
            Err(_) => {
                self.pending_rpc.lock().remove(&id);
                Err(anyhow!(
                    "agy acp RPC {method} 超时 ({}s)",
                    timeout.as_secs()
                ))
            }
        }
    }

    async fn notify(&self, method: &str, params: Value) -> Result<()> {
        let frame = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        self.send_raw(&frame).await
    }

    async fn respond_permission(&self, request_id: &str, outcome: Value) -> Result<()> {
        let pending = self
            .pending_permissions
            .lock()
            .remove(request_id)
            .ok_or_else(|| anyhow!("审批请求已不存在或已回复: {request_id}"))?;
        self.send_raw(&json!({
            "jsonrpc": "2.0",
            "id": pending.raw_id,
            "result": { "outcome": outcome },
        }))
        .await
    }

    async fn respond_elicitation(&self, request_id: &str, result: Value) -> Result<()> {
        let pending = self
            .pending_elicitations
            .lock()
            .remove(request_id)
            .ok_or_else(|| anyhow!("提问请求已不存在或已回复: {request_id}"))?;
        self.send_raw(&json!({
            "jsonrpc": "2.0",
            "id": pending.raw_id,
            "result": result,
        }))
        .await
    }

    fn subscribe(&self, session_id: &str, tx: mpsc::UnboundedSender<DriverEvent>) {
        self.subscribers.lock().insert(session_id.to_string(), tx);
        self.stream_states
            .lock()
            .entry(session_id.to_string())
            .or_default();
    }

    fn unsubscribe(&self, session_id: &str) {
        self.subscribers.lock().remove(session_id);
        self.stream_states.lock().remove(session_id);
        self.cached_commands.lock().remove(session_id);
        self.full_access_sessions.lock().remove(session_id);
        self.session_allowed_rules.lock().remove(session_id);
        self.pending_permissions
            .lock()
            .retain(|_, p| p.session_id != session_id);
        self.pending_elicitations
            .lock()
            .retain(|_, p| p.session_id != session_id);
    }

    fn set_session_full_access(&self, session_id: &str, enabled: bool) -> bool {
        let mut set = self.full_access_sessions.lock();
        let prev = set.contains(session_id);
        if enabled {
            set.insert(session_id.to_string());
        } else {
            set.remove(session_id);
        }
        prev
    }

    fn is_session_full_access(&self, session_id: &str) -> bool {
        self.full_access_sessions.lock().contains(session_id)
    }

    fn remember_session_allow(&self, session_id: &str, key: AcpSessionAllowKey) {
        self.session_allowed_rules
            .lock()
            .entry(session_id.to_string())
            .or_default()
            .insert(key);
    }

    fn is_session_rule_allowed(&self, session_id: &str, key: &AcpSessionAllowKey) -> bool {
        self.session_allowed_rules
            .lock()
            .get(session_id)
            .is_some_and(|rules| rules.contains(key))
    }

    /// 把服务端回报的 ACP `mode` 按本会话的「完全访问」状态归一：
    /// - 处于完全访问且服务端回报 `Auto` → 保持 `FullAccess`（避免切模型/配置更新把 UI 刷回 Auto）；
    /// - 服务端明确切到 `Plan` / `Manual` / `AcceptEdits` → 自动退出完全访问（避免 Plan 被误放行）。
    fn adjust_reported_mode(
        &self,
        session_id: &str,
        mode: Option<PermissionMode>,
    ) -> Option<PermissionMode> {
        let reported = mode?;
        let mut set = self.full_access_sessions.lock();
        if set.contains(session_id) {
            if reported == PermissionMode::Auto {
                return Some(PermissionMode::FullAccess);
            }
            set.remove(session_id);
        }
        Some(reported)
    }

    fn reset_turn_stream(&self, session_id: &str) {
        if let Some(st) = self.stream_states.lock().get_mut(session_id) {
            st.reset_turn();
        }
    }

    fn finish_open_thinking(&self, session_id: &str) {
        let ev = self
            .stream_states
            .lock()
            .get_mut(session_id)
            .and_then(|st| st.finish_thinking());
        if let Some(e) = ev {
            self.emit_to(session_id, e);
        }
    }

    async fn shutdown(&self) {
        self.graceful.store(true, Ordering::SeqCst);
        let mut guard = self.stdin.lock().await;
        let _ = guard.take();
    }

    fn dispatch_inbound(&self, msg: Value) {
        let has_id = msg.get("id").is_some() && !msg["id"].is_null();
        let method = msg.get("method").and_then(Value::as_str);

        // 1. 响应客户端发起的 RPC
        if has_id && method.is_none() {
            if let Some(id_num) = msg.get("id").and_then(Value::as_i64)
                && let Some(tx) = self.pending_rpc.lock().remove(&id_num)
            {
                if let Some(err) = msg.get("error") {
                    let emsg = err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown acp rpc error");
                    let code = err.get("code").and_then(Value::as_i64).unwrap_or(-1);
                    let _ = tx.send(Err(anyhow!("agy acp error ({code}): {emsg}")));
                } else {
                    let _ = tx.send(Ok(msg.get("result").cloned().unwrap_or(Value::Null)));
                }
            }
            return;
        }

        let Some(method) = method else {
            return;
        };
        let params = msg.get("params").cloned().unwrap_or(Value::Null);

        // 2. 服务端发起的双向请求（例如 session/request_permission）
        if has_id {
            let raw_id = msg.get("id").cloned().unwrap_or(Value::Null);
            let req_id_str = raw_id_to_string(&raw_id);
            if method == "session/request_permission"
                && let Some((session_id, options, session_allow_key, interaction)) =
                    parse_acp_permission_request(&req_id_str, &params)
            {
                let auto_reason = if self.is_session_full_access(&session_id) {
                    Some("full_access")
                } else if session_allow_key
                    .as_ref()
                    .is_some_and(|key| self.is_session_rule_allowed(&session_id, key))
                {
                    Some("session_allow_rule")
                } else {
                    None
                };
                if let Some(reason) = auto_reason
                    && let Some(opt_id) = find_auto_allow_option(&options)
                {
                    let tool_label = match &interaction {
                        PendingInteraction::ToolApproval { tool_name, .. } => tool_name.as_str(),
                        _ => "tool",
                    };
                    tracing::debug!(
                        target: "mt_service::agy",
                        session_id = %session_id,
                        tool = %tool_label,
                        reason,
                        option_id = %opt_id,
                        "自动放行 agy acp 权限请求"
                    );
                    let stdin = Arc::clone(&self.stdin);
                    tokio::spawn(async move {
                        let mut guard = stdin.lock().await;
                        if let Some(s) = guard.as_mut() {
                            let _ = write_jsonl_line(
                                s,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "id": raw_id,
                                    "result": {
                                        "outcome": {
                                            "outcome": "selected",
                                            "optionId": opt_id,
                                        }
                                    }
                                }),
                            )
                            .await;
                        }
                    });
                    return;
                }

                self.pending_permissions.lock().insert(
                    req_id_str,
                    PendingAcpPermission {
                        session_id: session_id.clone(),
                        raw_id,
                        options,
                        session_allow_key,
                    },
                );
                self.emit_to(&session_id, DriverEvent::InteractionRequested(interaction));
                return;
            }

            if method == "elicitation/create"
                && let Some((session_id, fields, interaction)) =
                    parse_acp_elicitation_request(&req_id_str, &params)
            {
                self.pending_elicitations.lock().insert(
                    req_id_str,
                    PendingAcpElicitation {
                        session_id: session_id.clone(),
                        raw_id,
                        fields,
                    },
                );
                self.emit_to(&session_id, DriverEvent::InteractionRequested(interaction));
                return;
            }

            tracing::debug!(
                target: "mt_service::agy",
                method,
                "未处理的 agy acp 服务端请求，返回 Method not found"
            );
            let stdin = Arc::clone(&self.stdin);
            tokio::spawn(async move {
                let mut guard = stdin.lock().await;
                if let Some(s) = guard.as_mut() {
                    let _ = write_jsonl_line(
                        s,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": raw_id,
                            "error": { "code": -32601, "message": "Method not supported by client" }
                        }),
                    )
                    .await;
                }
            });
            return;
        }

        // 3. 服务端单向通知（session/update）
        if method == "session/update" {
            let Some(session_id) = params.get("sessionId").and_then(Value::as_str) else {
                return;
            };
            let Some(update) = params.get("update") else {
                return;
            };
            let events = {
                let mut states = self.stream_states.lock();
                let st = states.entry(session_id.to_string()).or_default();
                parse_acp_session_update(update, st)
            };
            for ev in events {
                let ev = match ev {
                    DriverEvent::CommandsUpdated(cmds) => {
                        self.cached_commands
                            .lock()
                            .insert(session_id.to_string(), cmds.clone());
                        DriverEvent::CommandsUpdated(cmds)
                    }
                    DriverEvent::ConfigOptionsUpdated {
                        model,
                        effort,
                        models,
                        efforts,
                        permission_mode,
                    } => DriverEvent::ConfigOptionsUpdated {
                        model,
                        effort,
                        models,
                        efforts,
                        permission_mode: self.adjust_reported_mode(session_id, permission_mode),
                    },
                    DriverEvent::ModeChanged(mode) => DriverEvent::ModeChanged(
                        self.adjust_reported_mode(session_id, Some(mode))
                            .unwrap_or(mode),
                    ),
                    other => other,
                };
                self.emit_to(session_id, ev);
            }
        }
    }

    fn emit_to(&self, session_id: &str, event: DriverEvent) {
        let tx = self.subscribers.lock().get(session_id).cloned();
        if let Some(tx) = tx {
            let _ = tx.send(event);
        }
    }

    fn broadcast_all(&self, event: DriverEvent) {
        let subs: Vec<_> = self.subscribers.lock().values().cloned().collect();
        for tx in subs {
            let _ = tx.send(event.clone());
        }
    }
}

/// `agy usage --json` 读取超时与输出上限。
const AGY_USAGE_TIMEOUT: Duration = Duration::from_secs(15);
const AGY_USAGE_MAX_BYTES: u64 = 512 * 1024;
/// AGY 回合进行中后台定时刷新订阅额度的周期（60s）。
const AGY_IN_TURN_QUOTA_INTERVAL: Duration = Duration::from_secs(60);

/// 回合内定时刷新传给 `refresh_quota` 的节流下限：留出 10% 余量吸收定时器与墙钟几毫秒抖动，
/// 避免连续 tick 被隔次吞掉，同时仍可合并多个并发 AGY 会话的刷新请求。
fn in_turn_quota_min_interval_ms(interval: Duration) -> i64 {
    let ms = i64::try_from(interval.as_millis()).unwrap_or(i64::MAX);
    (ms.saturating_mul(9) / 10).max(1)
}

struct FetchingResetGuard(Arc<AtomicBool>);
impl Drop for FetchingResetGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// 池级唯一 60s 轮询器状态：无论同时打开多少个 AGY GUI 并在并发执行回合，
/// 整个进程池同一时刻最多只存在一个后台轮询任务，避免多个页签各自起定时器重复拉取。
#[derive(Default)]
struct TurnQuotaPollerState {
    /// 正在运行中的回合（单调令牌 → `(session_id, cwd)`）。
    active_turns: HashMap<u64, (String, PathBuf)>,
    /// 池级唯一轮询任务是否已在运行。
    poller_running: bool,
}

struct ActiveTurnGuard {
    pool: Arc<AgyAcpPool>,
    token: u64,
}

impl Drop for ActiveTurnGuard {
    fn drop(&mut self) {
        let became_empty = {
            let mut st = self.pool.turn_poller.lock();
            st.active_turns.remove(&self.token);
            st.active_turns.is_empty()
        };
        if became_empty {
            self.pool.turn_poller_wake.notify_one();
        }
    }
}

/// 进程级共享 Antigravity (`agy acp`) 服务池（懒启、单进程多会话复用、断线自动重建）。
pub struct AgyAcpPool {
    binary_override: Mutex<Option<PathBuf>>,
    proc: AsyncMutex<Option<Arc<AgyAcpProcess>>>,
    /// 从 `agy usage --json` 缓存的订阅额度快照（5h / 7d，按模型家族分组）。
    cached_quota: Arc<Mutex<Option<SubscriptionQuota>>>,
    /// 从 `session/new._meta.antigravity.tier.name` 缓存的订阅档位名（如 `"Google AI Ultra"`）。
    cached_tier: Arc<Mutex<Option<String>>>,
    /// 单飞标记：同一时刻最多跑一个 `agy usage --json` 子进程。
    quota_fetching: Arc<AtomicBool>,
    /// 上一次 `agy usage --json` 发起/完成的 Unix 毫秒时刻（用于跨页签节流防抖）。
    last_quota_fetch_ms: Arc<AtomicI64>,
    /// 回合进行中后台定时刷新订阅额度的周期（毫秒，默认 60s；单测可调短）。
    in_turn_quota_interval_ms: AtomicI64,
    /// 全局唯一 60s 轮询器的活跃回合表与运行态（同锁保护，杜绝丢唤醒与并发双启）。
    turn_poller: Mutex<TurnQuotaPollerState>,
    /// 活跃回合归零或关池时立即唤醒退出轮询器。
    turn_poller_wake: Arc<Notify>,
    next_turn_token: AtomicU64,
}

impl AgyAcpPool {
    pub fn new(binary_override: Option<PathBuf>) -> Self {
        Self {
            binary_override: Mutex::new(binary_override),
            proc: AsyncMutex::new(None),
            cached_quota: Arc::new(Mutex::new(None)),
            cached_tier: Arc::new(Mutex::new(None)),
            quota_fetching: Arc::new(AtomicBool::new(false)),
            last_quota_fetch_ms: Arc::new(AtomicI64::new(0)),
            in_turn_quota_interval_ms: AtomicI64::new(AGY_IN_TURN_QUOTA_INTERVAL.as_millis() as i64),
            turn_poller: Mutex::new(TurnQuotaPollerState::default()),
            turn_poller_wake: Arc::new(Notify::new()),
            next_turn_token: AtomicU64::new(1),
        }
    }

    fn in_turn_quota_interval(&self) -> Duration {
        let ms = self
            .in_turn_quota_interval_ms
            .load(Ordering::Acquire)
            .max(1) as u64;
        Duration::from_millis(ms)
    }

    #[cfg(test)]
    fn set_in_turn_quota_interval(&self, interval: Duration) {
        let ms = i64::try_from(interval.as_millis())
            .unwrap_or(i64::MAX)
            .max(1);
        self.in_turn_quota_interval_ms.store(ms, Ordering::Release);
    }

    /// 登记一条运行中的 AGY 回合，并确保池级唯一 60s 额度轮询器已启动。
    fn register_active_turn(self: &Arc<Self>, session_id: String, cwd: PathBuf) -> ActiveTurnGuard {
        let token = self.next_turn_token.fetch_add(1, Ordering::Relaxed);
        let should_spawn = {
            let mut st = self.turn_poller.lock();
            st.active_turns.insert(token, (session_id, cwd));
            if st.poller_running {
                false
            } else {
                st.poller_running = true;
                true
            }
        };
        if should_spawn {
            self.spawn_turn_quota_poller();
        }
        ActiveTurnGuard {
            pool: Arc::clone(self),
            token,
        }
    }

    /// 启动进程池唯一的回合内 60s 订阅额度轮询任务；所有活跃回合结束或关池时立即退出。
    fn spawn_turn_quota_poller(self: &Arc<Self>) {
        let pool = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                let interval = pool.in_turn_quota_interval();
                // 先注册通知再读状态，杜绝 `notify_one` 抢跑导致的丢唤醒
                let notified = pool.turn_poller_wake.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();

                let still_active = {
                    let mut st = pool.turn_poller.lock();
                    if st.active_turns.is_empty() {
                        st.poller_running = false;
                        false
                    } else {
                        true
                    }
                };
                if !still_active {
                    break;
                }

                tokio::select! {
                    _ = tokio::time::sleep(interval) => {}
                    _ = &mut notified => continue,
                }

                let cwd = {
                    let mut st = pool.turn_poller.lock();
                    if st.active_turns.is_empty() {
                        st.poller_running = false;
                        None
                    } else {
                        st.active_turns.values().next().map(|(_, cwd)| cwd.clone())
                    }
                };
                let Some(cwd) = cwd else {
                    break;
                };
                let min_interval_ms = in_turn_quota_min_interval_ms(interval);
                pool.refresh_quota(&cwd, min_interval_ms).await;
            }
        });
    }

    pub fn set_binary_override(&self, path: Option<PathBuf>) {
        *self.binary_override.lock() = path;
    }

    async fn ensure_process(&self, cwd: &Path) -> Result<Arc<AgyAcpProcess>> {
        let mut guard = self.proc.lock().await;
        if let Some(existing) = guard.as_ref()
            && existing.is_alive()
        {
            return Ok(Arc::clone(existing));
        }
        let override_path = self.binary_override.lock().clone();
        let fresh = AgyAcpProcess::spawn_and_initialize(override_path.as_deref(), cwd).await?;
        *guard = Some(Arc::clone(&fresh));
        Ok(fresh)
    }

    /// 创建、续接或 Fork 一条 ACP 会话，并在需要时把期望的模型 / 推理强度 / 权限模式同步到服务端。
    #[allow(clippy::too_many_arguments)]
    pub async fn attach_session(
        &self,
        cwd: &Path,
        resume_session_id: Option<&str>,
        fork: bool,
        desired_model: Option<&str>,
        desired_effort: Option<&str>,
        desired_mode: PermissionMode,
        tx: mpsc::UnboundedSender<DriverEvent>,
    ) -> Result<AgyAttachResult> {
        let proc_arc = self.ensure_process(cwd).await?;
        let cwd_str = cwd.to_string_lossy().into_owned();

        let res = if let Some(existing_id) = resume_session_id.filter(|s| !s.is_empty()) {
            let method = if fork {
                "session/fork"
            } else {
                "session/resume"
            };
            match proc_arc
                .request(
                    method,
                    json!({
                        "sessionId": existing_id,
                        "cwd": cwd_str,
                        "mcpServers": [],
                    }),
                    CTRL_RPC_TIMEOUT,
                )
                .await
            {
                Ok(v) => v,
                Err(err) if !fork => {
                    // 若 resume 失败尝试退回 session/load（部分 ACP 实现用 load 恢复）
                    tracing::debug!(
                        target: "mt_service::agy",
                        error = %err,
                        "session/resume 失败，尝试回退 session/load"
                    );
                    proc_arc
                        .request(
                            "session/load",
                            json!({
                                "sessionId": existing_id,
                                "cwd": cwd_str,
                                "mcpServers": [],
                            }),
                            CTRL_RPC_TIMEOUT,
                        )
                        .await
                        .with_context(|| format!("恢复 agy 会话 {existing_id} 失败"))?
                }
                Err(err) => return Err(err),
            }
        } else {
            proc_arc
                .request(
                    "session/new",
                    json!({
                        "cwd": cwd_str,
                        "mcpServers": [],
                    }),
                    CTRL_RPC_TIMEOUT,
                )
                .await
                .context("agy acp session/new 失败")?
        };

        let session_id = res
            .get("sessionId")
            .and_then(Value::as_str)
            .map(String::from)
            .or_else(|| resume_session_id.map(String::from))
            .ok_or_else(|| anyhow!("agy acp 未返回 sessionId"))?;

        proc_arc.subscribe(&session_id, tx);

        if let Some(tier_name) = res
            .pointer("/_meta/antigravity/tier/name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            *self.cached_tier.lock() = Some(tier_name.to_string());
        }

        let mut cfg = parse_acp_session_config(&res);

        // 若调用方指定了期望的权限模式 / 模型 / 推理强度，趁握手结束前立即同步生效。
        // 权限模式优先同步：后续切模型/强度时服务端回推的 configOptions 才会带着最终 mode，
        // 不会把 FullAccess 误判回旧的 default。
        let want_full_access = desired_mode == PermissionMode::FullAccess;
        let desired_acp_mode = desired_mode.as_acp_mode();
        let target_wire_mode = PermissionMode::from_acp_mode(desired_acp_mode);
        proc_arc.set_session_full_access(&session_id, want_full_access);
        if cfg.permission_mode != Some(target_wire_mode) {
            match proc_arc
                .request(
                    "session/set_config_option",
                    json!({
                        "sessionId": session_id,
                        "configId": "mode",
                        "value": desired_acp_mode,
                    }),
                    CTRL_RPC_TIMEOUT,
                )
                .await
            {
                Ok(updated) => cfg.merge_from(parse_acp_config_options_value(&updated)),
                Err(err) => {
                    tracing::warn!(
                        target: "mt_service::agy",
                        session_id = %session_id,
                        desired_mode = %desired_acp_mode,
                        error = %err,
                        "agy acp 握手同步权限模式失败"
                    );
                    if want_full_access && cfg.permission_mode != Some(PermissionMode::Auto) {
                        proc_arc.set_session_full_access(&session_id, false);
                    }
                }
            }
        }
        if let Some(m) = desired_model.filter(|s| !s.trim().is_empty())
            && cfg.model.as_deref() != Some(m)
            && let Ok(updated) = proc_arc
                .request(
                    "session/set_config_option",
                    json!({
                        "sessionId": session_id,
                        "configId": "model",
                        "value": m,
                    }),
                    CTRL_RPC_TIMEOUT,
                )
                .await
        {
            cfg.merge_from(parse_acp_config_options_value(&updated));
        }
        if let Some(ef) = desired_effort.filter(|s| !s.trim().is_empty()) {
            let effort_supported = cfg
                .efforts
                .as_ref()
                .is_some_and(|list| list.iter().any(|o| o.id.eq_ignore_ascii_case(ef)));
            if effort_supported
                && cfg.effort.as_deref() != Some(ef)
                && let Ok(updated) = proc_arc
                    .request(
                        "session/set_config_option",
                        json!({
                            "sessionId": session_id,
                            "configId": "thought_level",
                            "value": ef,
                        }),
                        CTRL_RPC_TIMEOUT,
                    )
                    .await
            {
                cfg.merge_from(parse_acp_config_options_value(&updated));
            }
        }
        cfg.permission_mode = proc_arc.adjust_reported_mode(&session_id, cfg.permission_mode);

        let commands = proc_arc
            .cached_commands
            .lock()
            .get(&session_id)
            .cloned()
            .unwrap_or_default();
        let scan_cwd = cwd.to_path_buf();
        let skills = tokio::task::spawn_blocking(move || {
            mt_ai::skills::discover_skills(&scan_cwd, Some(AgentKind::Agy))
                .iter()
                .map(SkillOption::from_discovered)
                .collect()
        })
        .await
        .unwrap_or_default();

        let quota = self.cached_quota.lock().clone();

        Ok(AgyAttachResult {
            session_id,
            model: cfg.model,
            effort: cfg.effort,
            permission_mode: cfg.permission_mode,
            models: cfg.models.unwrap_or_default(),
            efforts: cfg.efforts.unwrap_or_default(),
            commands,
            skills,
            quota,
        })
    }

    /// 发起一轮 `session/prompt`：写入请求后立即返回，后台任务等待回合完成并向订阅通道发射 `TurnCompleted`。
    /// 回合运行期间每 60s 异步调用一次 `agy usage --json` 刷新 5h/7d 订阅额度，回合结束即停止轮询。
    pub async fn start_turn(
        self: &Arc<Self>,
        cwd: &Path,
        session_id: &str,
        submission: &ComposerSubmission,
    ) -> Result<()> {
        let proc_arc = self.ensure_process(cwd).await?;
        proc_arc.reset_turn_stream(session_id);
        // 说明照原样交给 agy：它压缩完会把说明当下一句话回复（不是压缩说明，orca 因此对 agy 不收说明）
        if is_compact_command(&submission.text) {
            let begin = proc_arc
                .stream_states
                .lock()
                .get_mut(session_id)
                .map(AcpSessionStreamState::begin_compact_turn);
            if let Some(ev) = begin {
                proc_arc.emit_to(session_id, ev);
            }
        }
        let prompt = encode_acp_prompt_blocks(submission);
        let (_req_id, rx) = proc_arc
            .send_request_rx(
                "session/prompt",
                json!({
                    "sessionId": session_id,
                    "prompt": prompt,
                }),
            )
            .await?;

        // 池级唯一 60s 轮询器：多 AGY GUI 并发运行回合时共享同一轮询循环，不重复发起查询
        let turn_guard = self.register_active_turn(session_id.to_string(), cwd.to_path_buf());
        let proc_bg = Arc::clone(&proc_arc);
        let sid_bg = session_id.to_string();
        tokio::spawn(async move {
            let outcome_res = rx.await;
            drop(turn_guard);
            proc_bg.finish_open_thinking(&sid_bg);
            let now_ms = chrono::Utc::now().timestamp_millis();
            let finish_compaction = |completed: bool| {
                proc_bg
                    .stream_states
                    .lock()
                    .get_mut(&sid_bg)
                    .map(|st| st.finish_turn_compaction(completed))
                    .unwrap_or_default()
            };

            match outcome_res {
                Ok(Ok(val)) => {
                    let stop_reason = val
                        .get("stopReason")
                        .and_then(Value::as_str)
                        .unwrap_or("end_turn");
                    let outcome = match stop_reason {
                        "cancelled" | "canceled" => TurnOutcome::Interrupted,
                        _ => TurnOutcome::Completed,
                    };
                    let compaction_events = finish_compaction(outcome == TurnOutcome::Completed);
                    if let Some(usage) = val.get("usage") {
                        for ev in parse_acp_prompt_result_usage(usage) {
                            proc_bg.emit_to(&sid_bg, ev);
                        }
                    }
                    // 压缩到收尾都没出结局：正常收尾 = 压缩成功（分隔行 + 作废压缩前的读数）
                    for ev in compaction_events {
                        proc_bg.emit_to(&sid_bg, ev);
                    }
                    proc_bg.emit_to(
                        &sid_bg,
                        DriverEvent::TurnCompleted {
                            outcome,
                            error: None,
                            cost_usd: None,
                            now_ms,
                        },
                    );
                }
                Ok(Err(err)) => {
                    for ev in finish_compaction(false) {
                        proc_bg.emit_to(&sid_bg, ev);
                    }
                    let msg = format!("{err:#}");
                    let lower = msg.to_ascii_lowercase();
                    let auth_required = lower.contains("unauthorized")
                        || lower.contains("not authenticated")
                        || lower.contains("unauthenticated")
                        || lower.contains("login required")
                        || lower.contains("auth");
                    proc_bg.emit_to(
                        &sid_bg,
                        DriverEvent::TurnCompleted {
                            outcome: TurnOutcome::Failed,
                            error: Some(AgentErrorInfo {
                                code: if auth_required {
                                    "unauthorized".into()
                                } else {
                                    "acp_prompt_error".into()
                                },
                                message: msg,
                                auth_required,
                            }),
                            cost_usd: None,
                            now_ms,
                        },
                    );
                }
                Err(_) => {
                    for ev in finish_compaction(false) {
                        proc_bg.emit_to(&sid_bg, ev);
                    }
                    proc_bg.emit_to(
                        &sid_bg,
                        DriverEvent::TurnCompleted {
                            outcome: TurnOutcome::Failed,
                            error: Some(AgentErrorInfo {
                                code: "acp_channel_closed".into(),
                                message: "agy acp 回合响应通道已关闭".into(),
                                auth_required: false,
                            }),
                            cost_usd: None,
                            now_ms,
                        },
                    );
                }
            }
        });

        Ok(())
    }

    /// 中断当前正在执行的回合（ACP 单向通知 `session/cancel`）。
    pub async fn cancel_turn(&self, cwd: &Path, session_id: &str) -> Result<()> {
        let proc_arc = self.ensure_process(cwd).await?;
        proc_arc
            .notify("session/cancel", json!({ "sessionId": session_id }))
            .await
    }

    /// 动态切换配置项（`model` / `thought_level` / `mode`），返回服务端刷新后的权威配置快照。
    pub async fn set_config_option(
        &self,
        cwd: &Path,
        session_id: &str,
        config_id: &str,
        value: &str,
    ) -> Result<AcpParsedConfig> {
        let proc_arc = self.ensure_process(cwd).await?;
        let res = proc_arc
            .request(
                "session/set_config_option",
                json!({
                    "sessionId": session_id,
                    "configId": config_id,
                    "value": value,
                }),
                CTRL_RPC_TIMEOUT,
            )
            .await?;
        let mut cfg = parse_acp_config_options_value(&res);
        cfg.permission_mode = proc_arc.adjust_reported_mode(session_id, cfg.permission_mode);
        Ok(cfg)
    }

    /// 切换会话权限模式（支持按会话隔离的「完全访问」实时热切，底层下发 ACP `mode`）。
    pub async fn set_permission_mode(
        &self,
        cwd: &Path,
        session_id: &str,
        mode: PermissionMode,
    ) -> Result<AcpParsedConfig> {
        let proc_arc = self.ensure_process(cwd).await?;
        let prev_full_access =
            proc_arc.set_session_full_access(session_id, mode == PermissionMode::FullAccess);
        let res = proc_arc
            .request(
                "session/set_config_option",
                json!({
                    "sessionId": session_id,
                    "configId": "mode",
                    "value": mode.as_acp_mode(),
                }),
                CTRL_RPC_TIMEOUT,
            )
            .await;
        match res {
            Ok(val) => {
                let mut cfg = parse_acp_config_options_value(&val);
                cfg.permission_mode = proc_arc
                    .adjust_reported_mode(session_id, cfg.permission_mode)
                    .or(Some(mode));
                Ok(cfg)
            }
            Err(err) => {
                proc_arc.set_session_full_access(session_id, prev_full_access);
                Err(err)
            }
        }
    }

    /// 回复 `session/request_permission` 双向审批或 `elicitation/create` 提问表单。
    pub async fn reply_interaction(&self, cwd: &Path, reply: &InteractionReply) -> Result<()> {
        let proc_arc = self.ensure_process(cwd).await?;
        match reply {
            InteractionReply::Approval {
                request_id,
                decision,
            } => {
                // 提问卡点 ✕ / Esc / Skip 时 UI 也走 `Approval { CancelTurn }`，优先按提问表单取消回包
                let is_elicitation = proc_arc
                    .pending_elicitations
                    .lock()
                    .contains_key(request_id);
                if is_elicitation {
                    let action = match decision {
                        ApprovalDecision::Deny { .. } => "decline",
                        _ => "cancel",
                    };
                    return proc_arc
                        .respond_elicitation(request_id, json!({ "action": action }))
                        .await;
                }
                let (session_id, options, session_allow_key) = proc_arc
                    .pending_permissions
                    .lock()
                    .get(request_id)
                    .map(|p| {
                        (
                            p.session_id.clone(),
                            p.options.clone(),
                            p.session_allow_key.clone(),
                        )
                    })
                    .unwrap_or_default();
                // 点「本会话允许」时在写回 RPC 前登记规则，避免下一条并发/紧邻的 MCP 调用抢跑弹窗
                if matches!(decision, ApprovalDecision::AllowForSession)
                    && let Some(key) = session_allow_key
                {
                    proc_arc.remember_session_allow(&session_id, key);
                }
                let outcome = resolve_permission_outcome(&options, decision);
                proc_arc.respond_permission(request_id, outcome).await
            }
            InteractionReply::QuestionAnswers {
                request_id,
                answers,
            } => {
                let fields = proc_arc
                    .pending_elicitations
                    .lock()
                    .get(request_id)
                    .map(|p| p.fields.clone());
                if let Some(fields) = fields {
                    let result = encode_acp_elicitation_result(&fields, answers);
                    return proc_arc.respond_elicitation(request_id, result).await;
                }
                proc_arc
                    .respond_permission(request_id, json!({ "outcome": "cancelled" }))
                    .await
            }
        }
    }

    /// 关闭页签时解除订阅并通知 `agy acp` 关闭对应会话。
    pub async fn detach_session(&self, session_id: &str) {
        let became_empty = {
            let mut st = self.turn_poller.lock();
            st.active_turns.retain(|_, (sid, _)| sid != session_id);
            st.active_turns.is_empty()
        };
        if became_empty {
            self.turn_poller_wake.notify_one();
        }
        let proc_opt = self.proc.lock().await.clone();
        if let Some(proc_arc) = proc_opt {
            proc_arc.unsubscribe(session_id);
            if proc_arc.is_alive() {
                let _ = proc_arc
                    .request(
                        "session/close",
                        json!({ "sessionId": session_id }),
                        Duration::from_secs(5),
                    )
                    .await;
            }
        }
    }

    /// 通过 `agy usage --json` 后台刷新订阅额度（单飞 + 冷却节流），成功后广播给全部活跃 AGY 会话。
    ///
    /// `agy acp` 协议本身不推送 5h / 7d 订阅额度，故在连接成功、回合进行中每 60s（池级共享单轮询）
    /// 以及回合结束后异步查询；失败或未返回有效分组时静默忽略，不干扰会话。
    pub async fn refresh_quota(&self, cwd: &Path, min_interval_ms: i64) {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let prev = self.last_quota_fetch_ms.load(Ordering::Acquire);
        if prev > 0 && now_ms.saturating_sub(prev) < min_interval_ms {
            return;
        }
        if self
            .quota_fetching
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let _guard = FetchingResetGuard(Arc::clone(&self.quota_fetching));
        // 拿到单飞锁后再复核一次节流窗口，避免并发调用同时越过前一次检查后串行重拉
        let now_ms = chrono::Utc::now().timestamp_millis();
        let prev = self.last_quota_fetch_ms.load(Ordering::Acquire);
        if prev > 0 && now_ms.saturating_sub(prev) < min_interval_ms {
            return;
        }
        self.last_quota_fetch_ms.store(now_ms, Ordering::Release);

        let override_path = self.binary_override.lock().clone();
        let tier_label = self.cached_tier.lock().clone();
        let args = vec!["usage".to_string(), "--json".to_string()];
        let Ok(mut transport) =
            spawn_stdio_process("agy", &args, cwd, override_path.as_deref(), &[])
        else {
            return;
        };
        drop(transport.stdin);

        let mut buf = Vec::with_capacity(4096);
        let read_res = {
            use tokio::io::AsyncReadExt as _;
            tokio::time::timeout(
                AGY_USAGE_TIMEOUT,
                (&mut transport.stdout)
                    .take(AGY_USAGE_MAX_BYTES)
                    .read_to_end(&mut buf),
            )
            .await
        };
        let exit_code = transport.child.wait_or_kill(Duration::from_secs(2)).await;
        if read_res.is_err() || exit_code != Some(0) {
            return;
        }
        let raw = String::from_utf8_lossy(&buf);
        let fetched_ms = chrono::Utc::now().timestamp_millis();
        let Some(quota) = parse_agy_usage_json(&raw, tier_label, fetched_ms) else {
            return;
        };

        // 记录成功完成时刻，避免刚跑完几秒的刷新立刻被另一 AGY 页签紧接着重复拉取
        self.last_quota_fetch_ms
            .store(fetched_ms, Ordering::Release);
        *self.cached_quota.lock() = Some(quota.clone());
        let proc_opt = self.proc.lock().await.clone();
        if let Some(proc_arc) = proc_opt {
            proc_arc.broadcast_all(DriverEvent::SubscriptionQuotaUpdated(quota));
        }
    }

    pub async fn shutdown(&self) {
        {
            let mut st = self.turn_poller.lock();
            st.active_turns.clear();
        }
        self.turn_poller_wake.notify_one();
        let proc_opt = self.proc.lock().await.take();
        if let Some(proc_arc) = proc_opt {
            proc_arc.shutdown().await;
        }
    }
}

fn agy_group_id(name: &str, idx: usize) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() {
        format!("agy-group-{idx}")
    } else {
        slug.to_string()
    }
}

fn agy_window_label_and_mins(raw: &str) -> (String, Option<i64>) {
    match raw.trim().to_ascii_lowercase().as_str() {
        "5h" | "five_hour" | "five-hour" => ("5h".into(), Some(300)),
        "weekly" | "7d" | "seven_day" | "seven-day" => ("7d".into(), Some(10_080)),
        other if !other.is_empty() => (other.to_string(), None),
        _ => ("quota".into(), None),
    }
}

/// 解析 `agy usage --json` 输出为结构化 [`SubscriptionQuota`]。
///
/// 实测载荷：`{ status: "SUCCESS", command: { name: "usage", data: { groups: [{ name, description,
/// buckets: [{ id, window: "5h"|"weekly", remaining_fraction, reset_time? }] }] } } }`。
pub(crate) fn parse_agy_usage_json(
    raw: &str,
    plan_label: Option<String>,
    now_ms: i64,
) -> Option<SubscriptionQuota> {
    let trimmed = raw.trim();
    let val: Value = serde_json::from_str(trimmed).ok().or_else(|| {
        // 兼容前缀可能混入少量日志行的情况：回退解析最后一行 JSON
        trimmed
            .lines()
            .rev()
            .map(str::trim)
            .find(|line| line.starts_with('{'))
            .and_then(|line| serde_json::from_str::<Value>(line).ok())
    })?;

    if let Some(status) = val.get("status").and_then(Value::as_str)
        && !status.eq_ignore_ascii_case("SUCCESS")
    {
        return None;
    }

    let groups_arr = val
        .pointer("/command/data/groups")
        .or_else(|| val.pointer("/data/groups"))
        .or_else(|| val.get("groups"))
        .and_then(Value::as_array)?;

    let mut groups = Vec::new();
    for (idx, grp) in groups_arr.iter().enumerate() {
        let name = grp
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let desc = grp.get("description").and_then(Value::as_str).unwrap_or("");
        let model_hints = parse_agy_model_hints(desc);
        let Some(buckets) = grp.get("buckets").and_then(Value::as_array) else {
            continue;
        };

        let mut windows = Vec::new();
        for (bidx, bucket) in buckets.iter().enumerate() {
            let Some(remaining_frac) = bucket
                .get("remaining_fraction")
                .or_else(|| bucket.get("remainingFraction"))
                .and_then(Value::as_f64)
                .filter(|f| f.is_finite())
            else {
                continue;
            };
            let clamped_rem = remaining_frac.clamp(0.0, 1.0);
            let used_percent = ((1.0 - clamped_rem) * 100.0).clamp(0.0, 100.0) as f32;
            let id = bucket
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .unwrap_or_else(|| format!("bucket-{bidx}"));
            let window_raw = bucket.get("window").and_then(Value::as_str).unwrap_or(&id);
            let (label, duration_mins) = agy_window_label_and_mins(window_raw);
            let resets_at_secs = bucket
                .get("reset_time")
                .or_else(|| bucket.get("resetTime"))
                .and_then(Value::as_str)
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.timestamp());
            let status = if clamped_rem <= 0.0 {
                QuotaWindowStatus::Exhausted
            } else {
                QuotaWindowStatus::Normal
            };
            windows.push(QuotaWindow {
                id,
                label,
                used_percent,
                resets_at_secs,
                status,
                duration_mins,
            });
        }
        if windows.is_empty() {
            continue;
        }
        let mut group = QuotaGroup {
            id: agy_group_id(name.as_deref().unwrap_or(""), idx),
            label: name,
            model_hints,
            windows,
        };
        group.sort_windows();
        groups.push(group);
    }

    if groups.is_empty() {
        return None;
    }
    Some(SubscriptionQuota {
        plan_label,
        groups,
        updated_at_ms: now_ms,
    })
}

impl AcpParsedConfig {
    fn merge_from(&mut self, other: Self) {
        if other.model.is_some() {
            self.model = other.model;
        }
        if other.models.is_some() {
            self.models = other.models;
        }
        if other.efforts.is_some() {
            self.efforts = other.efforts;
            self.effort = other.effort;
        } else if other.effort.is_some() {
            self.effort = other.effort;
        }
        if other.permission_mode.is_some() {
            self.permission_mode = other.permission_mode;
        }
    }
}

fn raw_id_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

fn encode_acp_prompt_blocks(sub: &ComposerSubmission) -> Vec<Value> {
    let mut blocks = Vec::new();
    let mut text = sub.prompt_text_for_driver();
    let mentions: Vec<String> = sub
        .attachments
        .iter()
        .filter_map(|a| match a {
            MessageAttachment::FileMention { path, .. } => Some(format!("@{path}")),
            _ => None,
        })
        .collect();
    if !mentions.is_empty() {
        let prefix = mentions.join(" ");
        if text.is_empty() {
            text = prefix;
        } else {
            text = format!("{prefix}\n\n{text}");
        }
    }

    for att in &sub.attachments {
        if let MessageAttachment::LocalImage { path, .. } = att {
            match std::fs::read(path) {
                Ok(bytes) => {
                    let mime =
                        mt_app_core::agent_session::detect_image_mime(&bytes, Path::new(path));
                    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                    blocks.push(json!({
                        "type": "image",
                        "mimeType": mime,
                        "data": b64,
                    }));
                }
                Err(err) => {
                    tracing::warn!(
                        target: "mt_service::agy",
                        path = %path,
                        error = %err,
                        "读取本地图片附件失败，跳过该附件"
                    );
                }
            }
        }
    }

    if !text.is_empty() || blocks.is_empty() {
        blocks.push(json!({ "type": "text", "text": text }));
    }
    blocks
}

/// 解析 `session/new` / `session/resume` / `session/fork` 的完整配置（优先 `configOptions`，缺省回退 `models` / `modes`）。
fn parse_acp_session_config(res: &Value) -> AcpParsedConfig {
    let mut cfg = parse_acp_config_options_value(res);

    // 若服务端未返回 configOptions 中的 model，回退到旧式 models 字段
    if cfg.models.as_ref().is_none_or(Vec::is_empty)
        && let Some(models_obj) = res.get("models")
    {
        if cfg.model.is_none() {
            cfg.model = models_obj
                .get("currentModelId")
                .and_then(Value::as_str)
                .map(String::from);
        }
        if let Some(arr) = models_obj.get("availableModels").and_then(Value::as_array) {
            let parsed: Vec<ModelOption> = arr
                .iter()
                .filter_map(|m| {
                    let id = m.get("modelId").and_then(Value::as_str)?.to_string();
                    let label = m
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or(&id)
                        .to_string();
                    let description = m
                        .get("description")
                        .and_then(Value::as_str)
                        .map(String::from);
                    Some(ModelOption {
                        id,
                        label,
                        description,
                        resolved_id: None,
                        supported_efforts: Vec::new(),
                        default_effort: None,
                        is_default: false,
                    })
                })
                .collect();
            if !parsed.is_empty() {
                cfg.models = Some(parsed);
            }
        }
    }

    if cfg.permission_mode.is_none() {
        cfg.permission_mode = res
            .get("modes")
            .and_then(|m| m.get("currentModeId"))
            .and_then(Value::as_str)
            .map(PermissionMode::from_acp_mode);
    }

    cfg
}

/// 解析对象内的 `configOptions` 数组。若该数组存在但未含 `thought_level`，
/// 会显式返回 `efforts: Some(vec![])` 通知状态机隐藏推理强度选择器（例如 Orchestrator 模型）。
pub(crate) fn parse_acp_config_options_value(container: &Value) -> AcpParsedConfig {
    let Some(arr) = container.get("configOptions").and_then(Value::as_array) else {
        return AcpParsedConfig::default();
    };

    let mut out = AcpParsedConfig {
        efforts: Some(Vec::new()),
        ..Default::default()
    };

    for opt in arr {
        let id = opt.get("id").and_then(Value::as_str).unwrap_or("");
        let category = opt.get("category").and_then(Value::as_str).unwrap_or("");
        let current = opt
            .get("currentValue")
            .and_then(Value::as_str)
            .map(String::from);
        let flat_options = flatten_acp_select_options(opt.get("options"));

        if category == "model" || id == "model" {
            out.model = current;
            let models: Vec<ModelOption> = flat_options
                .into_iter()
                .map(|(val, name, desc)| ModelOption {
                    id: val,
                    label: name,
                    description: desc,
                    resolved_id: None,
                    supported_efforts: Vec::new(),
                    default_effort: None,
                    is_default: false,
                })
                .collect();
            if !models.is_empty() {
                out.models = Some(models);
            }
        } else if category == "thought_level" || id == "thought_level" {
            out.effort = current;
            let efforts: Vec<EffortOption> = flat_options
                .into_iter()
                .map(|(val, name, desc)| EffortOption {
                    label: if name.is_empty() {
                        format_effort_label(&val)
                    } else {
                        name
                    },
                    id: val,
                    description: desc,
                })
                .collect();
            out.efforts = Some(efforts);
        } else if category == "mode" || id == "mode" {
            out.permission_mode = current.as_deref().map(PermissionMode::from_acp_mode);
        }
    }

    out
}

/// 兼容 ACP 扁平选项列表与分组选项列表（`[{ value, name }]` 或 `[{ group, options: [...] }]`）。
fn flatten_acp_select_options(raw: Option<&Value>) -> Vec<(String, String, Option<String>)> {
    let Some(arr) = raw.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        if let Some(sub) = item.get("options").and_then(Value::as_array) {
            for s in sub {
                if let Some(entry) = parse_select_entry(s) {
                    out.push(entry);
                }
            }
        } else if let Some(entry) = parse_select_entry(item) {
            out.push(entry);
        }
    }
    out
}

fn parse_select_entry(v: &Value) -> Option<(String, String, Option<String>)> {
    let value = v.get("value").and_then(Value::as_str)?.to_string();
    let name = v
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(&value)
        .to_string();
    let desc = v
        .get("description")
        .and_then(Value::as_str)
        .map(String::from);
    Some((value, name, desc))
}

/// 从 `agy acp` 的 MCP 工具调用入参提取 `(server_name, tool_name, arguments)`。
fn extract_acp_mcp_info<'a>(
    raw_name: &str,
    input: &'a Value,
) -> Option<(Option<&'a str>, Option<&'a str>, Option<&'a Value>)> {
    let lower = raw_name.to_ascii_lowercase();
    if !matches!(
        lower.as_str(),
        "call_mcp_tool" | "list_resources" | "read_resource"
    ) {
        return None;
    }
    let server = input
        .get("ServerName")
        .or_else(|| input.get("server_name"))
        .or_else(|| input.get("serverName"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let tool = input
        .get("ToolName")
        .or_else(|| input.get("tool_name"))
        .or_else(|| input.get("toolName"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let args = input
        .get("Arguments")
        .or_else(|| input.get("arguments"))
        .filter(|v| !v.is_null());
    if server.is_none() && tool.is_none() {
        return None;
    }
    Some((server, tool, args))
}

fn find_auto_allow_option(options: &[AcpPermissionOption]) -> Option<String> {
    options
        .iter()
        .find(|o| o.kind == "allow_once")
        .or_else(|| options.iter().find(|o| o.kind == "allow_always"))
        .map(|o| o.option_id.clone())
}

fn acp_available_decisions(
    options: &[AcpPermissionOption],
    has_host_session_allow: bool,
) -> Vec<String> {
    let has_allow_once = options.iter().any(|o| o.kind == "allow_once");
    let has_allow_always = options.iter().any(|o| o.kind == "allow_always");
    let has_reject = options
        .iter()
        .any(|o| matches!(o.kind.as_str(), "reject_once" | "reject_always"));

    let mut out = Vec::new();
    if has_allow_once || has_allow_always {
        out.push("accept".to_string());
    }
    if has_allow_always || (has_allow_once && has_host_session_allow) {
        out.push("acceptForSession".to_string());
    }
    if has_reject {
        out.push("decline".to_string());
    }
    out
}

fn parse_acp_permission_request(
    req_id: &str,
    params: &Value,
) -> Option<(
    String,
    Vec<AcpPermissionOption>,
    Option<AcpSessionAllowKey>,
    PendingInteraction,
)> {
    let session_id = params.get("sessionId").and_then(Value::as_str)?.to_string();
    let tool_call = params.get("toolCall").unwrap_or(&Value::Null);
    let tool_use_id = tool_call
        .get("toolCallId")
        .and_then(Value::as_str)
        .map(String::from);
    let raw_name = tool_call
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let kind = tool_call.get("kind").and_then(Value::as_str).unwrap_or("");
    let base_name = raw_name
        .or_else(|| (!kind.trim().is_empty()).then_some(kind))
        .unwrap_or("tool");
    let title = tool_call
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(String::from)
        .unwrap_or_else(|| format!("请求使用 {base_name}"));
    let input = tool_call
        .get("rawInput")
        .or_else(|| tool_call.get("args"))
        .unwrap_or(&Value::Null);

    let name_lower = base_name.to_ascii_lowercase();
    let is_shell_tool = matches!(
        name_lower.as_str(),
        "run_command"
            | "bash"
            | "shell"
            | "powershell"
            | "commandexecution"
            | "exec_command"
            | "execcommand"
    );
    let has_command_arg = input
        .get("CommandLine")
        .or_else(|| input.get("command"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let is_mcp_tool = matches!(
        name_lower.as_str(),
        "call_mcp_tool" | "list_resources" | "read_resource"
    ) || name_lower.starts_with("mcp__");
    let is_file_tool = matches!(kind, "edit" | "delete")
        || matches!(
            name_lower.as_str(),
            "edit_file"
                | "write_file"
                | "write_to_file"
                | "replace_file_content"
                | "multi_replace_file_content"
        );
    // ACP 的 ToolKind 没有 mcp 分类，`agy acp` 会把 `call_mcp_tool` 也标成 `kind: "execute"`。
    // 只在明确是 shell 工具，或未具名/携带命令参数的 execute 时归为 Command，避免 MCP 误报「运行命令？」。
    let is_command = is_shell_tool
        || (kind == "execute" && !is_mcp_tool && (has_command_arg || raw_name.is_none()));

    let mut display_tool_name = base_name.to_string();
    let mut session_allow_key = None;

    let detail = if is_command {
        let command = input
            .get("CommandLine")
            .or_else(|| input.get("command"))
            .and_then(Value::as_str)
            .unwrap_or(&title)
            .to_string();
        let cwd = input
            .get("Cwd")
            .or_else(|| input.get("cwd"))
            .and_then(Value::as_str)
            .map(String::from);
        let reason = input
            .get("toolSummary")
            .or_else(|| input.get("description"))
            .and_then(Value::as_str)
            .map(String::from);
        ApprovalDetail::Command {
            command,
            cwd,
            reason,
        }
    } else if is_file_tool {
        if raw_name.is_some() {
            session_allow_key = Some(AcpSessionAllowKey::Tool(name_lower.clone()));
        }
        let path = input
            .get("Path")
            .or_else(|| input.get("TargetFile"))
            .or_else(|| input.get("file_path"))
            .or_else(|| input.get("path"))
            .and_then(Value::as_str)
            .unwrap_or(&title)
            .to_string();
        let preview = extract_acp_tool_diff(tool_call)
            .map(|d| d.preview_patch)
            .unwrap_or_default();
        ApprovalDetail::FileChange {
            path,
            preview,
            reason: None,
        }
    } else if let Some((server, mcp_tool, mcp_args)) = extract_acp_mcp_info(base_name, input) {
        let effective_tool = mcp_tool.unwrap_or(base_name);
        display_tool_name = match server {
            Some(srv) => format!("{srv} / {effective_tool}"),
            None => effective_tool.to_string(),
        };
        session_allow_key = Some(AcpSessionAllowKey::McpTool {
            server: server.unwrap_or("").to_ascii_lowercase(),
            tool: effective_tool.to_ascii_lowercase(),
        });
        let has_non_empty_args =
            mcp_args.is_some_and(|v| !v.as_object().is_some_and(|m| m.is_empty()));
        let input_json = if has_non_empty_args {
            mcp_args
                .and_then(|v| serde_json::to_string_pretty(v).ok())
                .unwrap_or_default()
        } else if mcp_tool.is_none() && !input.is_null() {
            serde_json::to_string_pretty(input).unwrap_or_default()
        } else {
            String::new()
        };
        let description = if has_non_empty_args {
            String::new()
        } else {
            title.clone()
        };
        ApprovalDetail::Generic {
            description,
            input_json,
        }
    } else {
        if raw_name.is_some() {
            session_allow_key = Some(AcpSessionAllowKey::Tool(name_lower.clone()));
        }
        ApprovalDetail::Generic {
            description: title.clone(),
            input_json: if input.is_null() {
                String::new()
            } else {
                serde_json::to_string_pretty(input).unwrap_or_default()
            },
        }
    };

    let options: Vec<AcpPermissionOption> = params
        .get("options")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|o| {
                    let option_id = o.get("optionId").and_then(Value::as_str)?.to_string();
                    let opt_kind = o
                        .get("kind")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    Some(AcpPermissionOption {
                        option_id,
                        kind: opt_kind,
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    // allow_always 由卡上的「Allow for this session」选中（`resolve_permission_outcome`），
    // 不再另出一个同义的建议按钮
    let suggestions: Vec<ApprovalSuggestion> = Vec::new();
    let available_decisions = acp_available_decisions(&options, session_allow_key.is_some());

    let decision_reason = tool_call
        .get("reason")
        .or_else(|| params.get("reason"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(String::from);
    let blocked_path = tool_call
        .get("blockedPath")
        .or_else(|| input.get("Path").or_else(|| input.get("file_path")))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(String::from);

    let interaction = PendingInteraction::ToolApproval {
        request_id: req_id.to_string(),
        tool_use_id,
        tool_name: display_tool_name,
        title,
        detail,
        suggestions,
        decision_reason,
        blocked_path,
        available_decisions,
    };

    Some((session_id, options, session_allow_key, interaction))
}

fn resolve_permission_outcome(
    options: &[AcpPermissionOption],
    decision: &ApprovalDecision,
) -> Value {
    let find_kind = |k: &str| {
        options
            .iter()
            .find(|o| o.kind == k)
            .map(|o| o.option_id.clone())
    };
    match decision {
        ApprovalDecision::AllowOnce => {
            if let Some(id) = find_kind("allow_once").or_else(|| find_kind("allow_always")) {
                json!({ "outcome": "selected", "optionId": id })
            } else {
                json!({ "outcome": "cancelled" })
            }
        }
        ApprovalDecision::AllowForSession => {
            if let Some(id) = find_kind("allow_always").or_else(|| find_kind("allow_once")) {
                json!({ "outcome": "selected", "optionId": id })
            } else {
                json!({ "outcome": "cancelled" })
            }
        }
        ApprovalDecision::AllowWithSuggestion { payload_json } => {
            let opt_id = serde_json::from_str::<Value>(payload_json)
                .ok()
                .and_then(|v| v.get("optionId").and_then(Value::as_str).map(String::from))
                .or_else(|| find_kind("allow_always"))
                .or_else(|| find_kind("allow_once"));
            if let Some(id) = opt_id {
                json!({ "outcome": "selected", "optionId": id })
            } else {
                json!({ "outcome": "cancelled" })
            }
        }
        ApprovalDecision::Deny { .. } => {
            if let Some(id) = find_kind("reject_once").or_else(|| find_kind("reject_always")) {
                json!({ "outcome": "selected", "optionId": id })
            } else {
                json!({ "outcome": "cancelled" })
            }
        }
        ApprovalDecision::CancelTurn => json!({ "outcome": "cancelled" }),
    }
}

fn schema_value_to_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// 从 JSON Schema 属性对象（或数组的 `items`）提取 `(const_value, label, description)` 选项列表。
fn extract_schema_options(container: &Value) -> Vec<(String, String, String)> {
    for key in ["oneOf", "anyOf"] {
        if let Some(arr) = container.get(key).and_then(Value::as_array) {
            let opts: Vec<_> = arr
                .iter()
                .filter_map(|item| {
                    let const_val = item
                        .get("const")
                        .and_then(schema_value_to_string)
                        .or_else(|| item.get("title").and_then(Value::as_str).map(String::from))?;
                    let label = item
                        .get("title")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .map(String::from)
                        .unwrap_or_else(|| const_val.clone());
                    let desc = item
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    Some((const_val, label, desc))
                })
                .collect();
            if !opts.is_empty() {
                return opts;
            }
        }
    }
    if let Some(arr) = container.get("enum").and_then(Value::as_array) {
        let names = container.get("enumNames").and_then(Value::as_array);
        return arr
            .iter()
            .enumerate()
            .filter_map(|(i, item)| {
                let const_val = schema_value_to_string(item)?;
                let label = names
                    .and_then(|ns| ns.get(i))
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(String::from)
                    .unwrap_or_else(|| const_val.clone());
                Some((const_val, label, String::new()))
            })
            .collect();
    }
    Vec::new()
}

fn schema_has_options(prop: &Value) -> bool {
    if !extract_schema_options(prop).is_empty() {
        return true;
    }
    prop.get("items")
        .is_some_and(|items| !extract_schema_options(items).is_empty())
}

fn elicitation_key_sort_tuple(key: &str) -> (u8, u64, &str) {
    if let Some(rest) = key.strip_prefix('q')
        && !rest.is_empty()
        && let Ok(n) = rest.parse::<u64>()
    {
        return (0, n, key);
    }
    (1, 0, key)
}

/// 解析 ACP `elicitation/create`（`mode: "form"`，如 `agy` 的 `ask_question` 工具）。
///
/// 实测 `Antigravity ACP Server 1.5.29` 会把每道题编成 `qN`（`oneOf` 单选或 `array/items.anyOf` 多选）
/// 外加配对的自由文本伴随字段 `qN_other`，这里把配对的 `*_other` 折叠成 `allow_other = true` 而不是
/// 拆成第二道题，并保留 `const` 映射表供作答回传。
fn parse_acp_elicitation_request(
    req_id: &str,
    params: &Value,
) -> Option<(String, Vec<AcpElicitationField>, PendingInteraction)> {
    if let Some(mode) = params.get("mode").and_then(Value::as_str)
        && mode != "form"
    {
        return None;
    }
    let session_id = params.get("sessionId").and_then(Value::as_str)?.to_string();
    let tool_use_id = params
        .get("toolCallId")
        .and_then(Value::as_str)
        .map(String::from);
    let schema = params.get("requestedSchema")?;
    let props = schema.get("properties").and_then(Value::as_object)?;
    if props.is_empty() {
        return None;
    }

    let required_keys: HashSet<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    // 识别 `q1` + `q1_other` 这种自由文本伴随字段，归并进主问题的「其他」手填框
    let mut companion_other_for: HashMap<&str, String> = HashMap::new();
    let mut skipped_companions: HashSet<&str> = HashSet::new();
    for (k, v) in props {
        if let Some(base) = k.strip_suffix("_other")
            && let Some(base_prop) = props.get(base)
            && schema_has_options(base_prop)
            && v.get("type").and_then(Value::as_str) == Some("string")
            && !schema_has_options(v)
        {
            companion_other_for.insert(base, k.clone());
            skipped_companions.insert(k.as_str());
        }
    }

    let mut primary_keys: Vec<&str> = props
        .keys()
        .map(String::as_str)
        .filter(|k| !skipped_companions.contains(*k))
        .collect();
    primary_keys.sort_by_key(|k| elicitation_key_sort_tuple(k));

    let fallback_message = params
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut fields = Vec::new();
    let mut questions = Vec::new();
    let total_primary = primary_keys.len();

    for key in primary_keys {
        let Some(prop) = props.get(key) else {
            continue;
        };
        let prop_type = prop.get("type").and_then(Value::as_str).unwrap_or("string");
        let title = prop
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let desc = prop
            .get("description")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let question_text = title
            .or(desc)
            .or_else(|| (total_primary == 1).then_some(fallback_message).flatten())
            .unwrap_or(key)
            .to_string();
        let required = required_keys.contains(key);
        let other_key = companion_other_for.get(key).cloned();

        match prop_type {
            "array" => {
                let raw_opts = prop
                    .get("items")
                    .map(extract_schema_options)
                    .unwrap_or_default();
                let options: Vec<InteractiveQuestionOption> = raw_opts
                    .iter()
                    .map(|(_, label, d)| InteractiveQuestionOption {
                        label: label.clone(),
                        description: d.clone(),
                        preview: None,
                    })
                    .collect();
                let option_map = raw_opts
                    .into_iter()
                    .map(|(c, label, _)| (c, label))
                    .collect();
                let allow_other = other_key.is_some() || options.is_empty();
                fields.push(AcpElicitationField {
                    key: key.to_string(),
                    kind: AcpElicitationFieldKind::MultiSelect {
                        options: option_map,
                        other_key,
                    },
                });
                questions.push(InteractiveQuestion {
                    key: key.to_string(),
                    header: String::new(),
                    question: question_text,
                    multi_select: true,
                    options,
                    allow_other,
                    required,
                    ..Default::default()
                });
            }
            "boolean" => {
                fields.push(AcpElicitationField {
                    key: key.to_string(),
                    kind: AcpElicitationFieldKind::Boolean,
                });
                questions.push(InteractiveQuestion {
                    key: key.to_string(),
                    header: String::new(),
                    question: question_text,
                    multi_select: false,
                    options: vec![
                        InteractiveQuestionOption {
                            label: "Yes".into(),
                            description: String::new(),
                            preview: None,
                        },
                        InteractiveQuestionOption {
                            label: "No".into(),
                            description: String::new(),
                            preview: None,
                        },
                    ],
                    allow_other: false,
                    required,
                    ..Default::default()
                });
            }
            _ => {
                let raw_opts = extract_schema_options(prop);
                if !raw_opts.is_empty() {
                    let options: Vec<InteractiveQuestionOption> = raw_opts
                        .iter()
                        .map(|(_, label, d)| InteractiveQuestionOption {
                            label: label.clone(),
                            description: d.clone(),
                            preview: None,
                        })
                        .collect();
                    let option_map = raw_opts
                        .into_iter()
                        .map(|(c, label, _)| (c, label))
                        .collect();
                    let allow_other = other_key.is_some();
                    fields.push(AcpElicitationField {
                        key: key.to_string(),
                        kind: AcpElicitationFieldKind::SingleSelect {
                            options: option_map,
                            other_key,
                        },
                    });
                    questions.push(InteractiveQuestion {
                        key: key.to_string(),
                        header: String::new(),
                        question: question_text,
                        multi_select: false,
                        options,
                        allow_other,
                        required,
                        ..Default::default()
                    });
                } else {
                    let is_secret = prop.get("format").and_then(Value::as_str) == Some("password");
                    fields.push(AcpElicitationField {
                        key: key.to_string(),
                        kind: AcpElicitationFieldKind::Text,
                    });
                    questions.push(InteractiveQuestion {
                        key: key.to_string(),
                        header: String::new(),
                        question: question_text,
                        multi_select: false,
                        options: Vec::new(),
                        allow_other: true,
                        is_secret,
                        required,
                        placeholder: desc
                            .filter(|d| title.is_some() && *d != title.unwrap_or(""))
                            .map(String::from),
                        ..Default::default()
                    });
                }
            }
        }
    }

    if questions.is_empty() {
        return None;
    }
    let interaction = PendingInteraction::UserQuestion {
        request_id: req_id.to_string(),
        tool_use_id,
        questions,
    };
    Some((session_id, fields, interaction))
}

fn match_option_const<'a>(options: &'a [(String, String)], answer: &str) -> Option<&'a str> {
    let trimmed = answer.trim();
    options
        .iter()
        .find(|(const_val, label)| {
            let label_t = label.trim();
            trimmed == label_t
                || trimmed == const_val
                || trimmed == question_option_label(label_t).0
        })
        .map(|(const_val, _)| const_val.as_str())
}

/// 将 UI 表单答案（`question.key -> 逗号拼接的标签与手填文本`）编码回 ACP `elicitation/create` 响应。
fn encode_acp_elicitation_result(
    fields: &[AcpElicitationField],
    answers: &HashMap<String, String>,
) -> Value {
    if answers.is_empty() {
        return json!({ "action": "cancel" });
    }
    let mut content = serde_json::Map::new();
    for field in fields {
        let Some(raw) = answers
            .get(&field.key)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        match &field.kind {
            AcpElicitationFieldKind::SingleSelect { options, other_key } => {
                if let Some(const_val) = match_option_const(options, raw) {
                    content.insert(field.key.clone(), Value::String(const_val.to_string()));
                } else if let Some(ok) = other_key {
                    content.insert(ok.clone(), Value::String(raw.to_string()));
                } else {
                    content.insert(field.key.clone(), Value::String(raw.to_string()));
                }
            }
            AcpElicitationFieldKind::MultiSelect { options, other_key } => {
                // `QuestionForm::answer_text` 按选项升序拼 `", "`，末段可选跟手填文本；
                // 按序做前缀匹配，选项文案自身含 `", "` 时也不会误拆。
                let mut remaining = raw;
                let mut picked: Vec<Value> = Vec::new();
                for (const_val, label) in options {
                    let label_t = label.trim();
                    if label_t.is_empty() {
                        continue;
                    }
                    let stripped = remaining.strip_prefix(label_t).or_else(|| {
                        let clean = question_option_label(label_t).0;
                        (clean != label_t)
                            .then(|| remaining.strip_prefix(clean))
                            .flatten()
                    });
                    if let Some(rest) = stripped {
                        if rest.is_empty() {
                            picked.push(Value::String(const_val.clone()));
                            remaining = "";
                            break;
                        } else if let Some(after) = rest.strip_prefix(", ") {
                            picked.push(Value::String(const_val.clone()));
                            remaining = after.trim_start();
                        }
                    }
                }
                // 兼容乱序逗号分隔答案（如移动端回传）
                let mut custom_parts: Vec<String> = Vec::new();
                if !remaining.is_empty() {
                    if let Some(const_val) = match_option_const(options, remaining) {
                        let v = Value::String(const_val.to_string());
                        if !picked.contains(&v) {
                            picked.push(v);
                        }
                    } else if picked.is_empty() {
                        for part in remaining.split(", ") {
                            let p = part.trim();
                            if p.is_empty() {
                                continue;
                            }
                            if let Some(const_val) = match_option_const(options, p) {
                                let v = Value::String(const_val.to_string());
                                if !picked.contains(&v) {
                                    picked.push(v);
                                }
                            } else {
                                custom_parts.push(p.to_string());
                            }
                        }
                    } else {
                        custom_parts.push(remaining.to_string());
                    }
                }
                let custom = custom_parts.join(", ");
                if !picked.is_empty() {
                    content.insert(field.key.clone(), Value::Array(picked));
                }
                if !custom.is_empty() {
                    if let Some(ok) = other_key {
                        content.insert(ok.clone(), Value::String(custom));
                    } else if let Some(Value::Array(arr)) = content.get_mut(&field.key) {
                        arr.push(Value::String(custom));
                    } else {
                        content
                            .insert(field.key.clone(), Value::Array(vec![Value::String(custom)]));
                    }
                }
            }
            AcpElicitationFieldKind::Boolean => {
                let lower = raw.to_ascii_lowercase();
                let val = matches!(lower.as_str(), "yes" | "true" | "1" | "是");
                content.insert(field.key.clone(), Value::Bool(val));
            }
            AcpElicitationFieldKind::Text => {
                content.insert(field.key.clone(), Value::String(raw.to_string()));
            }
        }
    }
    json!({
        "action": "accept",
        "content": Value::Object(content),
    })
}

fn parse_acp_session_update(
    update: &Value,
    stream: &mut AcpSessionStreamState,
) -> Vec<DriverEvent> {
    let kind = update
        .get("sessionUpdate")
        .and_then(Value::as_str)
        .unwrap_or("");

    match kind {
        "agent_thought_chunk" => {
            let text = extract_acp_content_text(update.get("content"));
            if text.is_empty() {
                return Vec::new();
            }
            stream.close_text_segment();
            let item_id = stream.next_thinking_id();
            vec![DriverEvent::ThinkingDelta {
                item_id,
                delta: text,
            }]
        }
        "agent_message_chunk" => {
            let text = extract_acp_content_text(update.get("content"));
            if text.is_empty() {
                return Vec::new();
            }
            let mut out = stream.settle_compact_turn_on_output();
            if let Some(fin) = stream.finish_thinking() {
                out.push(fin);
            }
            let item_id = stream.next_text_id();
            out.push(DriverEvent::TextDelta {
                item_id,
                delta: text,
            });
            out
        }
        "tool_call" | "tool_call_update" => {
            let Some(tool_id) = update.get("toolCallId").and_then(Value::as_str) else {
                return Vec::new();
            };
            let mut out = stream.settle_compact_turn_on_output();
            let status_raw = update
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("in_progress");
            let name = update
                .get("name")
                .and_then(Value::as_str)
                .or_else(|| update.get("kind").and_then(Value::as_str))
                .unwrap_or("tool")
                .to_string();
            let input = update
                .get("rawInput")
                .or_else(|| update.get("args"))
                .unwrap_or(&Value::Null);
            let summary = update
                .get("title")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(String::from)
                .unwrap_or_else(|| summarize_acp_tool(&name, input));
            let file_diff = extract_acp_tool_diff(update);

            match status_raw {
                "completed" | "failed" | "cancelled" | "canceled" | "denied" => {
                    let now_ms = chrono::Utc::now().timestamp_millis();
                    // cancelled = 回合被打断时没跑完（被用户拒绝的那条已由审批回执记成「被拒」，
                    // 归并时不会被这里覆盖）
                    let status = match status_raw {
                        "completed" => ToolStatus::Completed,
                        "failed" => ToolStatus::Failed,
                        "denied" => ToolStatus::Denied,
                        _ => ToolStatus::Interrupted,
                    };
                    let output_text = extract_acp_tool_output(update);
                    let exit_code = extract_acp_exit_code(update);
                    let duration_ms = update
                        .get("durationMs")
                        .or_else(|| update.get("duration_ms"))
                        .and_then(Value::as_u64)
                        .or_else(|| {
                            stream
                                .tool_started_at
                                .remove(tool_id)
                                .and_then(|s| now_ms.checked_sub(s).map(|d| d.max(0) as u64))
                        });
                    out.push(DriverEvent::ToolCompleted {
                        item_id: tool_id.to_string(),
                        output_text,
                        file_diff,
                        status,
                        exit_code,
                        duration_ms,
                    });
                }
                _ => {
                    let now_ms = chrono::Utc::now().timestamp_millis();
                    let started = *stream
                        .tool_started_at
                        .entry(tool_id.to_string())
                        .or_insert(now_ms);
                    if kind == "tool_call" {
                        if let Some(fin) = stream.finish_thinking() {
                            out.push(fin);
                        }
                        stream.close_text_segment();
                    }
                    let input_json = if input.is_null() {
                        String::new()
                    } else {
                        serde_json::to_string_pretty(input).unwrap_or_default()
                    };
                    out.push(DriverEvent::ToolStarted {
                        item_id: tool_id.to_string(),
                        name,
                        summary,
                        input_json,
                        file_diff,
                        started_at_ms: Some(started),
                        parent_tool_use_id: update
                            .get("parentToolCallId")
                            .or_else(|| update.get("parent_tool_use_id"))
                            .and_then(Value::as_str)
                            .map(String::from),
                    });
                }
            }
            out
        }
        "plan" => {
            let steps: Vec<PlanStep> = update
                .get("entries")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|e| {
                            let label = e.get("content").and_then(Value::as_str)?.to_string();
                            let status = match e.get("status").and_then(Value::as_str) {
                                Some("completed") => PlanStepStatus::Completed,
                                Some("in_progress" | "inProgress") => PlanStepStatus::InProgress,
                                Some("cancelled" | "canceled") => PlanStepStatus::Cancelled,
                                Some("failed") => PlanStepStatus::Failed,
                                _ => PlanStepStatus::Pending,
                            };
                            Some(PlanStep { label, status })
                        })
                        .collect()
                })
                .unwrap_or_default();
            if steps.is_empty() {
                Vec::new()
            } else {
                vec![DriverEvent::PlanUpdated {
                    item_id: "agy-plan".into(),
                    steps,
                }]
            }
        }
        "available_commands_update" => {
            let cmds: Vec<SlashCommandOption> = update
                .get("availableCommands")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|c| {
                            let name = c.get("name").and_then(Value::as_str)?.to_string();
                            let description = c
                                .get("description")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            // ACP `AvailableCommand.input.hint`：未结构化的参数提示
                            let argument_hint = c
                                .pointer("/input/hint")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .unwrap_or("")
                                .to_string();
                            Some(SlashCommandOption {
                                name,
                                description,
                                argument_hint,
                                ..Default::default()
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            if cmds.is_empty() {
                Vec::new()
            } else {
                vec![DriverEvent::CommandsUpdated(cmds)]
            }
        }
        "config_option_update" => {
            let cfg = parse_acp_config_options_value(update);
            vec![DriverEvent::ConfigOptionsUpdated {
                model: cfg.model,
                effort: cfg.effort,
                models: cfg.models,
                efforts: cfg.efforts,
                permission_mode: cfg.permission_mode,
            }]
        }
        "current_mode_update" => update
            .get("currentModeId")
            .and_then(Value::as_str)
            .map(|m| vec![DriverEvent::ModeChanged(PermissionMode::from_acp_mode(m))])
            .unwrap_or_default(),
        "compaction_update" => {
            let status = update.get("status").and_then(Value::as_str).unwrap_or("");
            stream.compaction_reported = true;
            match status {
                "in_progress" => {
                    stream.compacting = true;
                    vec![DriverEvent::Compacting { active: true }]
                }
                "completed" => {
                    stream.compacting = false;
                    // `/compact` 回合的分隔行只出一次；agent 自己的自动压缩每次都留
                    if stream.compact_turn
                        && std::mem::replace(&mut stream.compaction_settled, true)
                    {
                        vec![DriverEvent::Compacting { active: false }]
                    } else {
                        acp_compaction_done_events()
                    }
                }
                // 压缩失败 agent 照样正常收尾（orca `readAcpCompactionUpdate`）：失败行在这里出，
                // 收尾时不再补成功的分隔行
                "failed" => {
                    stream.compacting = false;
                    stream.compaction_settled = true;
                    let detail = update
                        .get("error")
                        .and_then(|e| e.as_str().or_else(|| e.get("message")?.as_str()))
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Context compaction failed");
                    vec![
                        DriverEvent::Compacting { active: false },
                        DriverEvent::StructuredNotice {
                            level: NoticeLevel::Warning,
                            kind: NoticeKind::CompactFailed,
                            text: detail.to_string(),
                            details: None,
                            action: None,
                        },
                    ]
                }
                "cancelled" | "canceled" => {
                    stream.compacting = false;
                    stream.compaction_settled = true;
                    vec![DriverEvent::Compacting { active: false }]
                }
                _ => Vec::new(),
            }
        }
        "usage_update" | "token_usage" | "usage" => {
            let usage_obj = update.get("usage").unwrap_or(update);
            parse_acp_usage_update(usage_obj, stream.compacting)
        }
        _ => Vec::new(),
    }
}

/// 压缩成功：收起活动行、留一条分隔行、作废压缩前的上下文读数（等下一次真实响应重报）。
fn acp_compaction_done_events() -> Vec<DriverEvent> {
    vec![
        DriverEvent::Compacting { active: false },
        DriverEvent::StructuredNotice {
            level: NoticeLevel::Info,
            kind: NoticeKind::ContextCompacted,
            text: "Context compacted".to_string(),
            details: None,
            action: None,
        },
        DriverEvent::ContextUsageUpdated(ContextUsageUpdate::Unknown {
            clear_window: false,
        }),
    ]
}

fn extract_acp_token_counts(usage: &Value) -> (Option<u64>, Option<u64>, Option<u64>) {
    let input_tokens = usage
        .get("inputTokens")
        .or_else(|| usage.get("input_tokens"))
        .and_then(Value::as_u64);
    let output_tokens = usage
        .get("outputTokens")
        .or_else(|| usage.get("output_tokens"))
        .and_then(Value::as_u64);
    let cache_read_tokens = usage
        .get("cachedReadTokens")
        .or_else(|| usage.get("cacheReadTokens"))
        .or_else(|| usage.get("cache_read_tokens"))
        .and_then(Value::as_u64);
    (input_tokens, output_tokens, cache_read_tokens)
}

fn extract_acp_context_window(usage: &Value) -> Option<u64> {
    usage
        .get("contextWindow")
        .or_else(|| usage.get("maxContextTokens"))
        .or_else(|| usage.get("modelContextWindow"))
        .or_else(|| usage.get("size"))
        .and_then(Value::as_u64)
        .filter(|&w| w > 0)
}

/// D7：从 ACP `session/update`（`usage_update`）提取当前上下文窗口占用（对齐 orca
/// `acpWindowUsage` + `ANTIGRAVITY_ACP_DIALECT.compactionUsageIsStale`：压缩期间丢弃 stale `used`，
/// 只保留有效窗口）。绝不回退到 `inputTokens + cachedReadTokens` 拼接上下文占用，避免把累计计费
/// token 当成窗口占用。
fn parse_acp_usage_update(usage: &Value, compacting: bool) -> Vec<DriverEvent> {
    let (input_tokens, output_tokens, cache_read_tokens) = extract_acp_token_counts(usage);
    let context_used_tokens = usage
        .get("contextTokens")
        .or_else(|| usage.get("contextUsedTokens"))
        .or_else(|| usage.get("totalContextTokens"))
        .or_else(|| usage.get("used"))
        .and_then(Value::as_u64)
        .filter(|&n| n > 0);
    let context_window_tokens = extract_acp_context_window(usage);

    let mut out = Vec::new();
    if input_tokens.is_some() || output_tokens.is_some() || cache_read_tokens.is_some() {
        out.push(DriverEvent::UsageUpdated {
            input_tokens,
            output_tokens,
            cache_read_tokens,
            turn_cost_usd: None,
            total_cost_usd: None,
            context_used_tokens: None,
            context_window_tokens: None,
        });
    }
    if compacting {
        if let Some(window_tokens) = context_window_tokens {
            out.push(DriverEvent::ContextUsageUpdated(
                ContextUsageUpdate::WindowOnly { window_tokens },
            ));
        }
    } else if let Some(used_tokens) = context_used_tokens {
        out.push(DriverEvent::ContextUsageUpdated(
            ContextUsageUpdate::Estimate {
                used_tokens,
                window_tokens: context_window_tokens,
            },
        ));
    } else if let Some(window_tokens) = context_window_tokens {
        out.push(DriverEvent::ContextUsageUpdated(
            ContextUsageUpdate::WindowOnly { window_tokens },
        ));
    }
    out
}

/// 从 ACP `session/prompt` 回包（`PromptResponse.usage`）提取本回合累计 token 统计。
///
/// 实测 `agy 1.5.30` 的 `PromptResponse.usage`（与 Claude `result.usage` 同口径）是整回合所有
/// LLM 调用的累计和（多步工具调用后 `inputTokens + cachedReadTokens` 会按步骤数成倍放大），
/// 只更新 token 统计与可选的窗口上限（`WindowOnly`），绝不覆写 `usage_update` 报出的当前上下文占用。
fn parse_acp_prompt_result_usage(usage: &Value) -> Vec<DriverEvent> {
    let (input_tokens, output_tokens, cache_read_tokens) = extract_acp_token_counts(usage);
    let context_window_tokens = extract_acp_context_window(usage);

    let mut out = Vec::new();
    if input_tokens.is_some() || output_tokens.is_some() || cache_read_tokens.is_some() {
        out.push(DriverEvent::UsageUpdated {
            input_tokens,
            output_tokens,
            cache_read_tokens,
            turn_cost_usd: None,
            total_cost_usd: None,
            context_used_tokens: None,
            context_window_tokens: None,
        });
    }
    if let Some(window_tokens) = context_window_tokens {
        out.push(DriverEvent::ContextUsageUpdated(
            ContextUsageUpdate::WindowOnly { window_tokens },
        ));
    }
    out
}

fn extract_acp_content_text(content: Option<&Value>) -> String {
    let Some(c) = content else {
        return String::new();
    };
    if let Some(s) = c.as_str() {
        return s.to_string();
    }
    if let Some(t) = c.get("text").and_then(Value::as_str) {
        return t.to_string();
    }
    if let Some(inner) = c.get("content") {
        return extract_acp_content_text(Some(inner));
    }
    String::new()
}

fn extract_acp_tool_output(update: &Value) -> Option<String> {
    if let Some(raw) = update.get("rawOutput") {
        if let Some(s) = raw.as_str() {
            if !s.is_empty() {
                return Some(s.to_string());
            }
        } else if !raw.is_null()
            && let Ok(pretty) = serde_json::to_string_pretty(raw)
            && !pretty.is_empty()
        {
            return Some(pretty);
        }
    }
    if let Some(arr) = update.get("content").and_then(Value::as_array) {
        let mut parts = Vec::new();
        for item in arr {
            let t = extract_acp_content_text(Some(item));
            if !t.is_empty() {
                parts.push(t);
            }
        }
        if !parts.is_empty() {
            return Some(parts.join("\n"));
        }
    }
    None
}

fn extract_acp_exit_code(update: &Value) -> Option<i32> {
    update
        .get("exitCode")
        .or_else(|| update.get("exit_code"))
        .or_else(|| {
            update
                .get("rawOutput")
                .and_then(|r| r.get("exitCode").or_else(|| r.get("exit_code")))
        })
        .and_then(Value::as_i64)
        .map(|c| c as i32)
}

fn extract_acp_tool_diff(update: &Value) -> Option<InlineFileDiff> {
    if let Some(arr) = update.get("content").and_then(Value::as_array) {
        for item in arr {
            if item.get("type").and_then(Value::as_str) == Some("diff") {
                let path = item
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or("file")
                    .to_string();
                let old_path = item
                    .get("oldPath")
                    .or_else(|| item.get("old_path"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty() && *s != path)
                    .map(String::from);
                let old_text = item.get("oldText").and_then(Value::as_str).unwrap_or("");
                let new_text = item.get("newText").and_then(Value::as_str).unwrap_or("");
                let change_kind = if old_path.is_some() {
                    DiffChangeKind::Renamed
                } else if old_text.is_empty() && !new_text.is_empty() {
                    DiffChangeKind::Added
                } else if new_text.is_empty() && !old_text.is_empty() {
                    DiffChangeKind::Deleted
                } else {
                    DiffChangeKind::Modified
                };
                let (patch, added, removed, truncated) = build_unified_file_patch(
                    &path,
                    old_path.as_deref(),
                    change_kind,
                    old_text,
                    new_text,
                    160,
                );
                return Some(InlineFileDiff {
                    file_path: path,
                    old_path,
                    change_kind,
                    added_lines: added,
                    removed_lines: removed,
                    preview_patch: patch,
                    truncated,
                });
            }
        }
    }
    None
}

fn summarize_acp_tool(name: &str, input: &Value) -> String {
    for key in [
        "toolSummary",
        "CommandLine",
        "command",
        "Path",
        "path",
        "TargetFile",
        "file_path",
        "query",
        "Query",
    ] {
        if let Some(s) = input.get(key).and_then(Value::as_str) {
            let first = s.lines().next().unwrap_or(s).trim();
            if !first.is_empty() {
                return first.chars().take(120).collect();
            }
        }
    }
    name.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_config_options_extracts_model_effort_and_mode() {
        let val = json!({
            "configOptions": [
                {
                    "id": "model",
                    "category": "model",
                    "currentValue": "gemini-4-hydrogen",
                    "options": [
                        { "value": "gemini-4-neon", "name": "Gemini 4 Neon" },
                        { "value": "gemini-4-hydrogen", "name": "Gemini 4 Hydrogen" }
                    ]
                },
                {
                    "id": "thought_level",
                    "category": "thought_level",
                    "currentValue": "high",
                    "options": [
                        { "value": "low", "name": "Low" },
                        { "value": "high", "name": "High" },
                        { "value": "xhigh", "name": "Extra" }
                    ]
                },
                {
                    "id": "mode",
                    "category": "mode",
                    "currentValue": "accept-edits",
                    "options": []
                }
            ]
        });

        let parsed = parse_acp_config_options_value(&val);
        assert_eq!(parsed.model.as_deref(), Some("gemini-4-hydrogen"));
        assert_eq!(parsed.effort.as_deref(), Some("high"));
        assert_eq!(parsed.permission_mode, Some(PermissionMode::AcceptEdits));
        assert_eq!(parsed.models.as_ref().unwrap().len(), 2);
        assert_eq!(parsed.efforts.as_ref().unwrap().len(), 3);
        assert_eq!(parsed.efforts.as_ref().unwrap()[2].label, "Extra");
    }

    #[test]
    fn parse_config_options_without_thought_level_yields_empty_efforts() {
        let val = json!({
            "configOptions": [
                {
                    "id": "model",
                    "category": "model",
                    "currentValue": "gemini-pro-orchestrator-neon",
                    "options": [
                        { "value": "gemini-pro-orchestrator-neon", "name": "Orchestrator (Neon)" }
                    ]
                }
            ]
        });
        let parsed = parse_acp_config_options_value(&val);
        assert_eq!(parsed.efforts, Some(vec![]));
        assert_eq!(parsed.effort, None);
    }

    #[test]
    fn stream_updates_interleave_thinking_tool_and_text_segments() {
        let mut st = AcpSessionStreamState::default();
        let e1 = parse_acp_session_update(
            &json!({
                "sessionUpdate": "agent_thought_chunk",
                "content": { "type": "text", "text": "thinking..." }
            }),
            &mut st,
        );
        assert!(matches!(e1.as_slice(), [DriverEvent::ThinkingDelta { .. }]));

        let e2 = parse_acp_session_update(
            &json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "hello" }
            }),
            &mut st,
        );
        // 思考段到下一个正文块开始时收尾，带上推理时长（12-10 E2E：标题一直是「思考过程」）
        assert!(matches!(
            e2.as_slice(),
            [
                DriverEvent::ThinkingFinished {
                    duration_ms: Some(_),
                    ..
                },
                DriverEvent::TextDelta { .. }
            ]
        ));

        let e3 = parse_acp_session_update(
            &json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "call_1",
                "name": "run_command",
                "title": "echo hi",
                "status": "in_progress",
                "rawInput": { "CommandLine": "echo hi" }
            }),
            &mut st,
        );
        assert!(matches!(e3.as_slice(), [DriverEvent::ToolStarted { .. }]));

        let e4 = parse_acp_session_update(
            &json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "after tool" }
            }),
            &mut st,
        );
        // 工具调用之后的新文本段应分配新的 item_id，避免覆盖前置文本
        let text1_id = match &e2[1] {
            DriverEvent::TextDelta { item_id, .. } => item_id.clone(),
            _ => unreachable!(),
        };
        let text2_id = match &e4[0] {
            DriverEvent::TextDelta { item_id, .. } => item_id.clone(),
            _ => unreachable!(),
        };
        assert_ne!(text1_id, text2_id);
    }

    #[test]
    fn agy_drops_stale_usage_during_compaction_and_resets_after_completion() {
        let mut st = AcpSessionStreamState::default();

        // 正常 usage_update → Estimate
        let normal = parse_acp_session_update(
            &json!({ "sessionUpdate": "usage_update", "used": 85_000, "size": 1_000_000 }),
            &mut st,
        );
        assert_eq!(
            normal,
            vec![DriverEvent::ContextUsageUpdated(
                ContextUsageUpdate::Estimate {
                    used_tokens: 85_000,
                    window_tokens: Some(1_000_000),
                }
            )]
        );

        // 进入压缩期：丢弃压缩前 stale used，仅保留 window
        let start = parse_acp_session_update(
            &json!({ "sessionUpdate": "compaction_update", "status": "in_progress" }),
            &mut st,
        );
        assert!(matches!(
            start.as_slice(),
            [DriverEvent::Compacting { active: true }]
        ));
        let during = parse_acp_session_update(
            &json!({ "sessionUpdate": "usage_update", "used": 180_000, "size": 1_000_000 }),
            &mut st,
        );
        assert_eq!(
            during,
            vec![DriverEvent::ContextUsageUpdated(
                ContextUsageUpdate::WindowOnly {
                    window_tokens: 1_000_000,
                }
            )]
        );

        // 压缩完成：清为 Unknown 等下一轮真实响应
        let done = parse_acp_session_update(
            &json!({ "sessionUpdate": "compaction_update", "status": "completed" }),
            &mut st,
        );
        assert!(done.iter().any(|e| matches!(
            e,
            DriverEvent::ContextUsageUpdated(ContextUsageUpdate::Unknown {
                clear_window: false
            })
        )));
        assert!(!st.compacting);
    }

    fn notice_kinds(events: &[DriverEvent]) -> Vec<NoticeKind> {
        events
            .iter()
            .filter_map(|e| match e {
                DriverEvent::StructuredNotice { kind, .. } => Some(*kind),
                _ => None,
            })
            .collect()
    }

    /// agy 1.5.29 的 `/compact`：不发 compaction_update、不回话，只有一条 stale usage 然后
    /// end_turn（实测）。正常收尾补分隔行，压缩期间与回合结果里的读数都不当上下文用量。
    #[test]
    fn agy_bare_compact_turn_settles_with_divider_at_end_turn() {
        let mut st = AcpSessionStreamState::default();
        st.reset_turn();
        assert_eq!(
            st.begin_compact_turn(),
            DriverEvent::Compacting { active: true }
        );
        let stale = parse_acp_session_update(
            &json!({ "sessionUpdate": "usage_update", "used": 12_919, "size": 1_048_576 }),
            &mut st,
        );
        assert_eq!(
            stale,
            vec![DriverEvent::ContextUsageUpdated(
                ContextUsageUpdate::WindowOnly {
                    window_tokens: 1_048_576
                }
            )]
        );
        let end = st.finish_turn_compaction(true);
        assert_eq!(
            end.first(),
            Some(&DriverEvent::Compacting { active: false })
        );
        assert_eq!(notice_kinds(&end), vec![NoticeKind::ContextCompacted]);
        assert!(end.iter().any(|e| matches!(
            e,
            DriverEvent::ContextUsageUpdated(ContextUsageUpdate::Unknown { .. })
        )));
    }

    /// `/compact 说明`：agy 压缩完把说明当一句话回复。分隔行落在回复前面，回复之后的 usage
    /// 是压缩后的真实读数，收尾时不再作废它、也不补第二条分隔行。
    #[test]
    fn agy_compact_turn_with_reply_settles_before_the_reply() {
        let mut st = AcpSessionStreamState::default();
        st.reset_turn();
        st.begin_compact_turn();
        let reply = parse_acp_session_update(
            &json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "上下文已压缩完成" }
            }),
            &mut st,
        );
        assert_eq!(notice_kinds(&reply), vec![NoticeKind::ContextCompacted]);
        assert!(matches!(reply.last(), Some(DriverEvent::TextDelta { .. })));
        let fresh = parse_acp_session_update(
            &json!({ "sessionUpdate": "usage_update", "used": 11_530, "size": 1_048_576 }),
            &mut st,
        );
        assert!(matches!(
            fresh.as_slice(),
            [DriverEvent::ContextUsageUpdated(
                ContextUsageUpdate::Estimate {
                    used_tokens: 11_530,
                    ..
                }
            )]
        ));
        let end = st.finish_turn_compaction(true);
        assert!(end.is_empty(), "{end:?}");
    }

    /// agent 自己报了压缩失败：出失败行，收尾不再补成功的分隔行；被打断的压缩回合只收起活动行。
    #[test]
    fn agy_compact_turn_failure_and_interrupt_leave_no_success_divider() {
        let mut st = AcpSessionStreamState::default();
        st.reset_turn();
        st.begin_compact_turn();
        let failed = parse_acp_session_update(
            &json!({ "sessionUpdate": "compaction_update", "status": "failed", "error": " too few messages " }),
            &mut st,
        );
        assert_eq!(notice_kinds(&failed), vec![NoticeKind::CompactFailed]);
        assert!(failed.iter().any(|e| matches!(
            e,
            DriverEvent::StructuredNotice { text, .. } if text == "too few messages"
        )));
        assert!(st.finish_turn_compaction(true).is_empty());

        st.reset_turn();
        st.begin_compact_turn();
        let end = st.finish_turn_compaction(false);
        assert_eq!(end, vec![DriverEvent::Compacting { active: false }]);
    }

    /// 普通回合里 agent 自己的自动压缩：每次 completed 都留分隔行，不被 `/compact` 的去重吞掉。
    #[test]
    fn agy_auto_compactions_each_leave_a_divider() {
        let mut st = AcpSessionStreamState::default();
        st.reset_turn();
        for _ in 0..2 {
            parse_acp_session_update(
                &json!({ "sessionUpdate": "compaction_update", "status": "in_progress" }),
                &mut st,
            );
            let done = parse_acp_session_update(
                &json!({ "sessionUpdate": "compaction_update", "status": "completed" }),
                &mut st,
            );
            assert_eq!(notice_kinds(&done), vec![NoticeKind::ContextCompacted]);
        }
        // 普通回合的回复不触发 `/compact` 的收尾
        let reply = parse_acp_session_update(
            &json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "ok" }
            }),
            &mut st,
        );
        assert!(notice_kinds(&reply).is_empty());
        assert!(st.finish_turn_compaction(true).is_empty());
    }

    /// `session/prompt` 回包的 `usage` 是整回合累计消耗（实测 `agy 1.5.30` 多步回合会成倍放大）：
    /// 只发 `UsageUpdated`（及可选的 `WindowOnly`），绝不发 `ContextUsageUpdate::Estimate`。
    #[test]
    fn agy_prompt_result_usage_does_not_overwrite_context_used_tokens() {
        let events = parse_acp_prompt_result_usage(&json!({
            "inputTokens": 16_936,
            "outputTokens": 191,
            "cachedReadTokens": 12_332,
            "cachedWriteTokens": 0,
            "thoughtTokens": 137,
            "totalTokens": 29_459,
        }));
        assert_eq!(
            events,
            vec![DriverEvent::UsageUpdated {
                input_tokens: Some(16_936),
                output_tokens: Some(191),
                cache_read_tokens: Some(12_332),
                turn_cost_usd: None,
                total_cost_usd: None,
                context_used_tokens: None,
                context_window_tokens: None,
            }]
        );

        let with_window = parse_acp_prompt_result_usage(&json!({
            "inputTokens": 1200,
            "outputTokens": 34,
            "cachedReadTokens": 200,
            "contextWindow": 1_000_000,
        }));
        assert_eq!(
            with_window,
            vec![
                DriverEvent::UsageUpdated {
                    input_tokens: Some(1200),
                    output_tokens: Some(34),
                    cache_read_tokens: Some(200),
                    turn_cost_usd: None,
                    total_cost_usd: None,
                    context_used_tokens: None,
                    context_window_tokens: None,
                },
                DriverEvent::ContextUsageUpdated(ContextUsageUpdate::WindowOnly {
                    window_tokens: 1_000_000,
                }),
            ]
        );
    }

    /// `usage_update` 在 `used == 0` 时只报窗口上限；`token_usage` 缺少显式 `used` 时不拼凑估算。
    #[test]
    fn agy_usage_update_handles_zero_used_and_never_falls_back_to_input_sum() {
        let mut st = AcpSessionStreamState::default();
        let init = parse_acp_session_update(
            &json!({ "sessionUpdate": "usage_update", "used": 0, "size": 1_048_576 }),
            &mut st,
        );
        assert_eq!(
            init,
            vec![DriverEvent::ContextUsageUpdated(
                ContextUsageUpdate::WindowOnly {
                    window_tokens: 1_048_576,
                }
            )]
        );

        let no_used = parse_acp_session_update(
            &json!({
                "sessionUpdate": "token_usage",
                "inputTokens": 50_000,
                "cachedReadTokens": 40_000,
                "outputTokens": 300,
            }),
            &mut st,
        );
        assert_eq!(
            no_used,
            vec![DriverEvent::UsageUpdated {
                input_tokens: Some(50_000),
                output_tokens: Some(300),
                cache_read_tokens: Some(40_000),
                turn_cost_usd: None,
                total_cost_usd: None,
                context_used_tokens: None,
                context_window_tokens: None,
            }]
        );
    }

    #[test]
    fn agy_parses_usage_json_groups_and_sorts_5h_before_7d() {
        let raw = r#"{
            "status": "SUCCESS",
            "command": {
                "name": "usage",
                "data": {
                    "groups": [
                        {
                            "name": "Gemini Models",
                            "description": "Models within this group: Gemini 4 Neon, Gemini 4 Carbon",
                            "buckets": [
                                {
                                    "id": "gemini-weekly",
                                    "window": "weekly",
                                    "remaining_fraction": 0.562456,
                                    "reset_time": "2026-12-13T03:38:20Z"
                                },
                                {
                                    "id": "gemini-5h",
                                    "window": "5h",
                                    "remaining_fraction": 0.850366,
                                    "reset_time": "2026-12-11T08:39:50Z"
                                }
                            ]
                        },
                        {
                            "name": "Claude and GPT models",
                            "description": "Models within this group: Claude Opus 5.5, Claude Sonnet 5.5",
                            "buckets": [
                                { "id": "3p-weekly", "window": "weekly", "remaining_fraction": 1 },
                                { "id": "3p-5h", "window": "5h", "remaining_fraction": 0.9 }
                            ]
                        }
                    ]
                }
            }
        }"#;
        let q = parse_agy_usage_json(raw, Some("Google AI Ultra".into()), 5000).unwrap();
        assert_eq!(q.plan_label.as_deref(), Some("Google AI Ultra"));
        assert_eq!(q.groups.len(), 2);

        let gem = q
            .select_group(Some("gemini-4-neon"), Some("Gemini 4 Neon"))
            .unwrap();
        assert_eq!(gem.label.as_deref(), Some("Gemini Models"));
        assert_eq!(gem.windows.len(), 2);
        // 5h 排在 7d 前面，且 remaining_fraction 正确折算为已用百分比
        assert_eq!(gem.windows[0].label, "5h");
        assert_eq!(gem.windows[0].used_percent_rounded(), 15);
        assert!(gem.windows[0].resets_at_secs.is_some());
        assert_eq!(gem.windows[1].label, "7d");
        assert_eq!(gem.windows[1].used_percent_rounded(), 44);

        let third = q
            .select_group(Some("claude-opus-5-5"), Some("Claude Opus 5.5"))
            .unwrap();
        assert_eq!(third.label.as_deref(), Some("Claude and GPT models"));
        assert_eq!(third.windows[0].label, "5h");
        assert_eq!(third.windows[0].used_percent_rounded(), 10);
        assert_eq!(third.windows[1].label, "7d");
        assert_eq!(third.windows[1].used_percent_rounded(), 0);
    }

    #[test]
    fn parse_acp_permission_request_mcp_tool_uses_generic_detail_and_scoped_allow_key() {
        use mt_app_core::agent_session::{AgentDriverKind, ApprovalTitle, approval_title};

        let params = json!({
            "sessionId": "sess-1",
            "toolCall": {
                "toolCallId": "call_1",
                "name": "call_mcp_tool",
                "kind": "execute",
                "title": "MCP Tool memory_read_page",
                "rawInput": {
                    "ServerName": "ai-memory",
                    "ToolName": "memory_read_page",
                    "Arguments": {
                        "path": "_rules/disk-space.md",
                        "workspace": "default"
                    }
                }
            },
            "options": [
                { "optionId": "allow", "name": "Allow", "kind": "allow_once" },
                { "optionId": "deny", "name": "Deny", "kind": "reject_once" }
            ]
        });

        let (sid, opts, key, interaction) =
            parse_acp_permission_request("1", &params).expect("parsed");
        assert_eq!(sid, "sess-1");
        assert_eq!(opts.len(), 2);
        assert_eq!(
            key,
            Some(AcpSessionAllowKey::McpTool {
                server: "ai-memory".into(),
                tool: "memory_read_page".into(),
            })
        );
        let PendingInteraction::ToolApproval {
            tool_name,
            detail,
            available_decisions,
            ..
        } = interaction
        else {
            panic!("expected ToolApproval");
        };
        assert_eq!(tool_name, "ai-memory / memory_read_page");
        assert_eq!(
            available_decisions,
            vec!["accept", "acceptForSession", "decline"]
        );
        match &detail {
            ApprovalDetail::Generic {
                description,
                input_json,
            } => {
                assert!(description.is_empty());
                assert!(input_json.contains("_rules/disk-space.md"));
            }
            other => panic!("MCP tool should use Generic detail, got {other:?}"),
        }
        assert_eq!(
            approval_title(AgentDriverKind::AgyAcp, &tool_name, &detail, false),
            ApprovalTitle::AllowTool("ai-memory / memory_read_page".into())
        );
    }

    #[test]
    fn parse_acp_permission_request_shell_command_respects_allow_always_availability() {
        let base_tool = json!({
            "toolCallId": "call_cmd",
            "name": "run_command",
            "kind": "execute",
            "title": "echo ok",
            "rawInput": { "CommandLine": "echo ok" }
        });

        let once_only = json!({
            "sessionId": "sess-1",
            "toolCall": base_tool,
            "options": [
                { "optionId": "allow", "name": "Allow", "kind": "allow_once" },
                { "optionId": "deny", "name": "Deny", "kind": "reject_once" }
            ]
        });
        let (_, _, key, interaction) =
            parse_acp_permission_request("1", &once_only).expect("parsed");
        assert_eq!(key, None, "shell 命令不建通配宿主规则");
        let PendingInteraction::ToolApproval {
            detail,
            available_decisions,
            ..
        } = interaction
        else {
            panic!("expected ToolApproval");
        };
        assert!(matches!(detail, ApprovalDetail::Command { command, .. } if command == "echo ok"));
        assert_eq!(available_decisions, vec!["accept", "decline"]);

        let with_always = json!({
            "sessionId": "sess-1",
            "toolCall": base_tool,
            "options": [
                { "optionId": "allow", "name": "Allow", "kind": "allow_once" },
                { "optionId": "always", "name": "Always", "kind": "allow_always" },
                { "optionId": "deny", "name": "Deny", "kind": "reject_once" }
            ]
        });
        let (_, _, _, interaction2) =
            parse_acp_permission_request("2", &with_always).expect("parsed");
        let PendingInteraction::ToolApproval {
            available_decisions: dec2,
            ..
        } = interaction2
        else {
            panic!("expected ToolApproval");
        };
        assert_eq!(dec2, vec!["accept", "acceptForSession", "decline"]);
    }

    #[test]
    fn parse_acp_permission_request_named_execute_tool_without_command_uses_generic() {
        let params = json!({
            "sessionId": "sess-1",
            "toolCall": {
                "toolCallId": "call_b",
                "name": "browser_open",
                "kind": "execute",
                "title": "Open https://example.com",
                "rawInput": { "url": "https://example.com" }
            },
            "options": [
                { "optionId": "allow", "name": "Allow", "kind": "allow_once" },
                { "optionId": "deny", "name": "Deny", "kind": "reject_once" }
            ]
        });
        let (_, _, key, interaction) = parse_acp_permission_request("3", &params).expect("parsed");
        assert_eq!(key, Some(AcpSessionAllowKey::Tool("browser_open".into())));
        let PendingInteraction::ToolApproval {
            tool_name, detail, ..
        } = interaction
        else {
            panic!("expected ToolApproval");
        };
        assert_eq!(tool_name, "browser_open");
        assert!(matches!(detail, ApprovalDetail::Generic { .. }));
    }

    #[test]
    fn parse_and_encode_acp_elicitation_ask_question_roundtrip() {
        let params = json!({
            "sessionId": "sess-qa",
            "toolCallId": "call_qa_1",
            "mode": "form",
            "message": "The agent has 2 questions.",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "q1": {
                        "type": "string",
                        "title": "Pick a color",
                        "oneOf": [
                            { "const": "1", "title": "(Recommended) Red, bright" },
                            { "const": "2", "title": "Blue" }
                        ]
                    },
                    "q1_other": {
                        "type": "string",
                        "title": "Other",
                        "description": "Optional free-form answer to: Pick a color"
                    },
                    "q2": {
                        "type": "array",
                        "title": "Pick fruits",
                        "items": {
                            "anyOf": [
                                { "const": "1", "title": "Apple, fresh" },
                                { "const": "2", "title": "Banana" }
                            ]
                        }
                    },
                    "q2_other": {
                        "type": "string",
                        "title": "Other",
                        "description": "Optional free-form answer to: Pick fruits"
                    }
                }
            }
        });

        let (sid, fields, interaction) =
            parse_acp_elicitation_request("req-qa", &params).expect("parsed elicitation");
        assert_eq!(sid, "sess-qa");
        assert_eq!(
            fields.len(),
            2,
            "q*_other 伴随字段应折叠为 allow_other，不单列成题"
        );
        let PendingInteraction::UserQuestion {
            request_id,
            tool_use_id,
            questions,
        } = interaction
        else {
            panic!("expected UserQuestion");
        };
        assert_eq!(request_id, "req-qa");
        assert_eq!(tool_use_id.as_deref(), Some("call_qa_1"));
        assert_eq!(questions.len(), 2);
        assert_eq!(questions[0].key, "q1");
        assert_eq!(questions[0].question, "Pick a color");
        assert!(!questions[0].multi_select);
        assert!(questions[0].allow_other);
        assert_eq!(questions[0].options.len(), 2);
        assert_eq!(questions[1].key, "q2");
        assert!(questions[1].multi_select);
        assert!(questions[1].allow_other);

        // 选项含 `", "` 且同时手填「其他」时，单选只填 q1（不误填 q1_other），多选精确还原 const + q2_other
        let mut answers = HashMap::new();
        answers.insert("q1".into(), "(Recommended) Red, bright".into());
        answers.insert("q2".into(), "Apple, fresh, Banana, Mango".into());
        let encoded = encode_acp_elicitation_result(&fields, &answers);
        assert_eq!(
            encoded,
            json!({
                "action": "accept",
                "content": {
                    "q1": "1",
                    "q2": ["1", "2"],
                    "q2_other": "Mango"
                }
            })
        );

        // 单选改为手填自定义文本 → 写入 q1_other，不写 q1
        let mut custom_answers = HashMap::new();
        custom_answers.insert("q1".into(), "Green".into());
        let encoded_custom = encode_acp_elicitation_result(&fields, &custom_answers);
        assert_eq!(
            encoded_custom,
            json!({
                "action": "accept",
                "content": {
                    "q1_other": "Green"
                }
            })
        );

        // 空答案走 cancel
        assert_eq!(
            encode_acp_elicitation_result(&fields, &HashMap::new()),
            json!({ "action": "cancel" })
        );
    }

    #[test]
    fn in_turn_quota_min_interval_leaves_jitter_slack() {
        assert_eq!(
            in_turn_quota_min_interval_ms(Duration::from_secs(60)),
            54_000
        );
        assert_eq!(
            in_turn_quota_min_interval_ms(Duration::from_millis(200)),
            180
        );
        assert_eq!(in_turn_quota_min_interval_ms(Duration::from_millis(1)), 1);
    }

    #[test]
    fn agy_in_turn_ticker_refreshes_quota_periodically_and_stops_after_turn() {
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};

        let dir = std::env::temp_dir().join(format!(
            "mt-agy-in-turn-quota-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();

        let count_file = dir.join("usage-count.txt");
        let finish_file = dir.join("finish-turn.flag");
        let js_source = r#"
import fs from 'node:fs';
import path from 'node:path';
import readline from 'node:readline';

const cwd = process.cwd();
const countFile = path.join(cwd, 'usage-count.txt');
const finishFile = path.join(cwd, 'finish-turn.flag');

if (process.argv[2] === 'usage') {
  let n = 0;
  try { n = parseInt(fs.readFileSync(countFile, 'utf8').trim(), 10) || 0; } catch {}
  n += 1;
  fs.writeFileSync(countFile, String(n));
  const usedPct = Math.min(90, 5 + n * 10);
  const rem = Math.max(0, (100 - usedPct) / 100);
  process.stdout.write(JSON.stringify({
    status: 'SUCCESS',
    command: {
      name: 'usage',
      data: {
        groups: [
          {
            name: 'Gemini Models',
            description: 'Models within this group: Gemini 4 Neon',
            buckets: [
              { id: 'gemini-5h', window: '5h', remaining_fraction: rem },
              { id: 'gemini-weekly', window: 'weekly', remaining_fraction: 0.9 }
            ]
          }
        ]
      }
    }
  }) + '\n', () => process.exit(0));
} else {
  let seq = 0;
  const send = (o) => process.stdout.write(JSON.stringify(o) + '\n');
  const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
  rl.on('line', (line) => {
    if (!line.trim()) return;
    const msg = JSON.parse(line);
    if (msg.method === 'initialize') {
      send({ jsonrpc: '2.0', id: msg.id, result: { protocolVersion: 1, agentCapabilities: {} } });
    } else if (msg.method === 'session/new') {
      seq += 1;
      send({
        jsonrpc: '2.0',
        id: msg.id,
        result: {
          sessionId: `agy-tick-${seq}`,
          _meta: { antigravity: { tier: { name: 'Google AI Ultra' } } },
          configOptions: [
            {
              id: 'model', category: 'model', currentValue: 'gemini-4-neon',
              options: [{ value: 'gemini-4-neon', name: 'Gemini 4 Neon' }]
            },
            {
              id: 'mode', category: 'mode', currentValue: 'default',
              options: [{ value: 'default', name: 'Default' }]
            }
          ]
        }
      });
    } else if (msg.method === 'session/prompt') {
      const waitFinish = () => {
        if (fs.existsSync(finishFile)) {
          send({ jsonrpc: '2.0', id: msg.id, result: { stopReason: 'end_turn' } });
        } else {
          setTimeout(waitFinish, 20);
        }
      };
      waitFinish();
    } else if (msg.method === 'session/close') {
      send({ jsonrpc: '2.0', id: msg.id, result: {} });
    }
  });
  rl.on('close', () => process.exit(0));
}
"#;
        let js_path = dir.join("mock-agy.mjs");
        fs::write(&js_path, js_source).unwrap();
        #[cfg(windows)]
        let mock_bin = {
            let cmd_path = dir.join("mock-agy.cmd");
            fs::write(
                &cmd_path,
                format!("@echo off\r\nnode \"{}\" %*\r\n", js_path.display()),
            )
            .unwrap();
            cmd_path
        };
        #[cfg(not(windows))]
        let mock_bin = {
            use std::os::unix::fs::PermissionsExt;
            let sh_path = dir.join("mock-agy");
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
        };

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();

        rt.block_on(async {
            let pool = Arc::new(AgyAcpPool::new(Some(mock_bin)));
            pool.set_in_turn_quota_interval(Duration::from_millis(180));

            let (tx1, mut rx1) = mpsc::unbounded_channel();
            let (tx2, mut rx2) = mpsc::unbounded_channel();
            let a1 = pool
                .attach_session(&dir, None, false, None, None, PermissionMode::Manual, tx1)
                .await
                .unwrap();
            let _a2 = pool
                .attach_session(&dir, None, false, None, None, PermissionMode::Manual, tx2)
                .await
                .unwrap();

            // 初始刷一次（call #1 → 15%）
            pool.refresh_quota(&dir, 0).await;
            let first = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if let Some(DriverEvent::SubscriptionQuotaUpdated(q)) = rx1.recv().await {
                        return q;
                    }
                }
            })
            .await
            .expect("应收到初始额度");
            assert_eq!(first.groups[0].windows[0].used_percent_rounded(), 15);
            let _ = rx2.try_recv();

            // 发起长回合：在 finish_file 出现前一直保持运行，期间应连续多次定时刷新额度
            pool.start_turn(
                &dir,
                &a1.session_id,
                &ComposerSubmission {
                    text: "long task".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

            let mut mid_turn_pcts = Vec::new();
            tokio::time::timeout(Duration::from_secs(10), async {
                while mid_turn_pcts.len() < 2 {
                    match rx1.recv().await.expect("通道不应提前关闭") {
                        DriverEvent::SubscriptionQuotaUpdated(q) => {
                            mid_turn_pcts.push(q.groups[0].windows[0].used_percent_rounded());
                        }
                        DriverEvent::TurnCompleted { .. } => {
                            panic!("未放行 finish_file 前回合不应结束");
                        }
                        _ => {}
                    }
                }
            })
            .await
            .expect("长回合期间应连续多次收到定时刷新的订阅额度");
            assert_eq!(mid_turn_pcts, vec![25, 35]);

            // 同池第二个会话也同步收到了广播
            let peer_pct = tokio::time::timeout(Duration::from_secs(5), async {
                let mut latest = 0;
                while let Some(ev) = rx2.recv().await {
                    if let DriverEvent::SubscriptionQuotaUpdated(q) = ev {
                        latest = q.groups[0].windows[0].used_percent_rounded();
                        if latest >= 35 {
                            return latest;
                        }
                    }
                }
                latest
            })
            .await
            .expect("同池第二个会话应收到广播额度");
            assert_eq!(peer_pct, 35);

            // 放行回合结束
            fs::write(&finish_file, "done").unwrap();
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if let Some(DriverEvent::TurnCompleted { .. }) = rx1.recv().await {
                        return;
                    }
                }
            })
            .await
            .expect("回合应正常结束");

            // 等在途的一次子进程收尾后再观察 3 个周期，确认回合结束后不再继续轮询
            tokio::time::sleep(Duration::from_millis(250)).await;
            let count_after_turn: usize = fs::read_to_string(&count_file)
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            tokio::time::sleep(Duration::from_millis(550)).await;
            let count_later: usize = fs::read_to_string(&count_file)
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            assert_eq!(
                count_later, count_after_turn,
                "回合结束后定时轮询应立即停止，不应继续调用 agy usage"
            );

            pool.shutdown().await;
        });

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn agy_multiple_concurrent_turns_share_single_poller_without_duplicate_usage_calls() {
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};

        let dir = std::env::temp_dir().join(format!(
            "mt-agy-multi-turn-quota-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();

        let count_file = dir.join("usage-count.txt");
        let overlap_file = dir.join("usage-overlap.txt");
        let js_source = r#"
import fs from 'node:fs';
import path from 'node:path';
import readline from 'node:readline';

const cwd = process.cwd();
const countFile = path.join(cwd, 'usage-count.txt');
const inflightFile = path.join(cwd, 'usage-inflight.lock');
const overlapFile = path.join(cwd, 'usage-overlap.txt');

if (process.argv[2] === 'usage') {
  let overlapped = false;
  try {
    fs.writeFileSync(inflightFile, String(process.pid), { flag: 'wx' });
  } catch {
    overlapped = true;
    fs.appendFileSync(overlapFile, `overlap pid=${process.pid}\n`);
  }
  let n = 0;
  try { n = parseInt(fs.readFileSync(countFile, 'utf8').trim(), 10) || 0; } catch {}
  n += 1;
  fs.writeFileSync(countFile, String(n));
  const usedPct = Math.min(90, 5 + n * 10);
  const rem = Math.max(0, (100 - usedPct) / 100);
  // 模拟一次有耗时的 usage 查询，检验是否发生并发重叠调用
  setTimeout(() => {
    if (!overlapped) {
      try { fs.unlinkSync(inflightFile); } catch {}
    }
    process.stdout.write(JSON.stringify({
      status: 'SUCCESS',
      command: {
        name: 'usage',
        data: {
          groups: [
            {
              name: 'Gemini Models',
              description: 'Models within this group: Gemini 4 Neon',
              buckets: [
                { id: 'gemini-5h', window: '5h', remaining_fraction: rem },
                { id: 'gemini-weekly', window: 'weekly', remaining_fraction: 0.9 }
              ]
            }
          ]
        }
      }
    }) + '\n', () => process.exit(0));
  }, 60);
} else {
  let seq = 0;
  const send = (o) => process.stdout.write(JSON.stringify(o) + '\n');
  const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
  rl.on('line', (line) => {
    if (!line.trim()) return;
    const msg = JSON.parse(line);
    if (msg.method === 'initialize') {
      send({ jsonrpc: '2.0', id: msg.id, result: { protocolVersion: 1, agentCapabilities: {} } });
    } else if (msg.method === 'session/new') {
      seq += 1;
      send({
        jsonrpc: '2.0',
        id: msg.id,
        result: {
          sessionId: `agy-multi-${seq}`,
          _meta: { antigravity: { tier: { name: 'Google AI Ultra' } } },
          configOptions: [
            {
              id: 'model', category: 'model', currentValue: 'gemini-4-neon',
              options: [{ value: 'gemini-4-neon', name: 'Gemini 4 Neon' }]
            },
            {
              id: 'mode', category: 'mode', currentValue: 'default',
              options: [{ value: 'default', name: 'Default' }]
            }
          ]
        }
      });
    } else if (msg.method === 'session/prompt') {
      const sid = msg.params?.sessionId;
      const flagFile = path.join(cwd, `finish-${sid}.flag`);
      const waitFinish = () => {
        if (fs.existsSync(flagFile)) {
          send({ jsonrpc: '2.0', id: msg.id, result: { stopReason: 'end_turn' } });
        } else {
          setTimeout(waitFinish, 20);
        }
      };
      waitFinish();
    } else if (msg.method === 'session/close') {
      send({ jsonrpc: '2.0', id: msg.id, result: {} });
    }
  });
  rl.on('close', () => process.exit(0));
}
"#;
        let js_path = dir.join("mock-agy-multi.mjs");
        fs::write(&js_path, js_source).unwrap();
        #[cfg(windows)]
        let mock_bin = {
            let cmd_path = dir.join("mock-agy-multi.cmd");
            fs::write(
                &cmd_path,
                format!("@echo off\r\nnode \"{}\" %*\r\n", js_path.display()),
            )
            .unwrap();
            cmd_path
        };
        #[cfg(not(windows))]
        let mock_bin = {
            use std::os::unix::fs::PermissionsExt;
            let sh_path = dir.join("mock-agy-multi");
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
        };

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();

        rt.block_on(async {
            let pool = Arc::new(AgyAcpPool::new(Some(mock_bin)));
            pool.set_in_turn_quota_interval(Duration::from_millis(200));

            let (tx1, mut rx1) = mpsc::unbounded_channel();
            let (tx2, mut rx2) = mpsc::unbounded_channel();
            let (tx3, mut rx3) = mpsc::unbounded_channel();
            let a1 = pool
                .attach_session(&dir, None, false, None, None, PermissionMode::Manual, tx1)
                .await
                .unwrap();
            let a2 = pool
                .attach_session(&dir, None, false, None, None, PermissionMode::Manual, tx2)
                .await
                .unwrap();
            let a3 = pool
                .attach_session(&dir, None, false, None, None, PermissionMode::Manual, tx3)
                .await
                .unwrap();

            // 三个 AGY GUI 同时发起回合
            for sid in [&a1.session_id, &a2.session_id, &a3.session_id] {
                pool.start_turn(
                    &dir,
                    sid,
                    &ComposerSubmission {
                        text: "concurrent long task".into(),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            }

            // 等全部 3 个会话都收到第 2 次周期广播（call #2 → 25%）
            async fn wait_for_pct(
                rx: &mut mpsc::UnboundedReceiver<DriverEvent>,
                target: u32,
            ) -> u32 {
                tokio::time::timeout(Duration::from_secs(10), async {
                    while let Some(ev) = rx.recv().await {
                        if let DriverEvent::SubscriptionQuotaUpdated(q) = ev
                            && q.groups[0].windows[0].used_percent_rounded() >= target
                        {
                            return q.groups[0].windows[0].used_percent_rounded();
                        }
                    }
                    panic!("通道提前关闭");
                })
                .await
                .expect("应收到周期广播的订阅额度")
            }
            assert_eq!(wait_for_pct(&mut rx1, 25).await, 25);
            assert_eq!(wait_for_pct(&mut rx2, 25).await, 25);
            assert_eq!(wait_for_pct(&mut rx3, 25).await, 25);

            // 确认 3 个会话并发期间从未同时跑过两个 `agy usage`，且总调用数仅 2 次（不是 3×2=6）
            assert!(
                !overlap_file.exists(),
                "多个 AGY GUI 并发运行回合时不应同时发起多个 agy usage: {:?}",
                fs::read_to_string(&overlap_file)
            );
            let count_mid: usize = fs::read_to_string(&count_file)
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            assert_eq!(
                count_mid, 2,
                "2 个周期应只发起 2 次 agy usage，不随页签数倍增"
            );

            // 仅结束 a1 与 a2，a3 仍在运行：池级轮询器继续工作，a3 收到下一轮（35%）
            fs::write(dir.join(format!("finish-{}.flag", a1.session_id)), "done").unwrap();
            fs::write(dir.join(format!("finish-{}.flag", a2.session_id)), "done").unwrap();
            assert_eq!(wait_for_pct(&mut rx3, 35).await, 35);

            // 结束最后一个活跃回合 a3：轮询器立即停止
            fs::write(dir.join(format!("finish-{}.flag", a3.session_id)), "done").unwrap();
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if let Some(DriverEvent::TurnCompleted { .. }) = rx3.recv().await {
                        return;
                    }
                }
            })
            .await
            .expect("a3 回合应正常结束");

            tokio::time::sleep(Duration::from_millis(120)).await;
            let count_after_all: usize = fs::read_to_string(&count_file)
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            tokio::time::sleep(Duration::from_millis(650)).await;
            let count_later: usize = fs::read_to_string(&count_file)
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            assert_eq!(
                count_later, count_after_all,
                "所有并发回合结束后池级轮询器应停止"
            );
            assert!(
                !overlap_file.exists(),
                "全程不应有并发重叠的 agy usage 调用"
            );

            pool.shutdown().await;
        });

        let _ = fs::remove_dir_all(&dir);
    }
}
