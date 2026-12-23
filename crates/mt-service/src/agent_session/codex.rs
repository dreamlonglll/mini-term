//! Codex `app-server --stdio` 共享长驻进程池与双向 JSON-RPC 2.0-lite 驱动。
//!
//! 实测口径（`codex-cli 0.145.0` Spike）：
//! - 线缆为 JSONL over stdio，**省略 `"jsonrpc": "2.0"` 字段**，按 `{id, method}` 区分
//!   客户端请求、服务端推送通知与服务端发起的双向审批/提问请求；
//! - 单条 `codex app-server` 原生按 `threadId` 多路复用，冷启动 `initialize` 约 3.5s，
//!   因此进程级按需懒启并长驻复用，避免每个页签重复冷启；
//! - 历史线程续接必须走 `thread/resume(threadId)`，不应对分页线程调用 `thread/read(includeTurns=true)`；
//! - 收到 `error.codexErrorInfo == "unauthorized"` 时映射为 [`DriverEvent::AuthExpired`]，
//!   并提供 [`CodexServerPool::start_login`] 触发 `account/login/start`。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use mt_ai::AgentKind;
use mt_app_core::agent_session::{
    AgentErrorInfo, AgentTurn, ApprovalDecision, ApprovalDetail, CompactionSizes,
    ComposerSubmission, ContextUsageUpdate, DiffChangeKind, DriverEvent, EffortOption,
    InlineFileDiff, InteractionReply, InteractiveQuestion, InteractiveQuestionOption,
    MessageAttachment, ModelOption, NoticeKind, NoticeLevel, PendingInteraction, PermissionMode,
    PlanStep, PlanStepStatus, QuotaGroup, QuotaWindow, QuotaWindowStatus, SkillOption,
    SlashCommandOption, SubscriptionQuota, TimelineItem, ToolCallMeta, ToolStatus, TurnDiffRef,
    TurnOutcome, TurnStatus, classify_error_notice, classify_tool_category,
    compaction_details_json, format_effort_label, format_window_duration_mins,
    normalize_codex_skill_mentions, normalize_patch_for_diff_viewer, parse_codex_async_questions,
    parse_codex_thread_goal, parse_retry_attempt_ratio, retry_is_server_busy,
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::process::ChildStdin;
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot};

use super::transport::{read_jsonl_line, spawn_stdio_process, write_jsonl_line};

mod goal;
mod prompt_suggestion;

const RPC_TIMEOUT: Duration = Duration::from_secs(30);
/// 关页签时停后台终端的单次 RPC 上限（orca 10s）：app-server 不回话也不把收尾拖太久。
const BACKGROUND_TERMINAL_TIMEOUT: Duration = Duration::from_secs(5);
/// 后台终端列表最多读几页（orca `MAX_LIST_PAGES`）。
const BACKGROUND_TERMINAL_MAX_PAGES: usize = 32;

/// 按 `thread_id` 追踪 Codex 上下文用量与压缩期前后大小（对齐 orca `CodexJournalCompactions`）。
#[derive(Default)]
struct CodexCompactionState {
    /// 最近一次观测到的 `(last_used_tokens, total_spent_tokens)`。
    last_usage: Option<(u64, Option<u64>)>,
    /// 压缩进行中记录的 `(before, after)`；压缩完成前 Codex 会发一条不增加累计 spend 的重报，记作 `after`。
    running: Option<(Option<u64>, Option<u64>)>,
}

/// 单个正在运行的共享 `codex app-server` 实例。
struct CodexProcess {
    stdin: Arc<AsyncMutex<Option<ChildStdin>>>,
    next_id: AtomicI64,
    pending_rpc: Arc<Mutex<HashMap<i64, oneshot::Sender<Result<Value>>>>>,
    /// `thread_id` -> 会话事件发送端。
    subscribers: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<DriverEvent>>>>,
    /// `request_id`（字符串化） -> 原始 JSON-RPC `id` 值（数字或字符串），回发审批应答用。
    pending_server_requests: Arc<Mutex<HashMap<String, Value>>>,
    cached_models: Mutex<Vec<ModelOption>>,
    cached_skills: Mutex<Vec<SkillOption>>,
    /// 账户级最新订阅额度快照（来自 `account/rateLimits/read` 与稀疏 `account/rateLimits/updated` 合并）。
    cached_quota: Mutex<Option<SubscriptionQuota>>,
    tool_started_at: Mutex<HashMap<String, i64>>,
    compactions: Mutex<HashMap<String, CodexCompactionState>>,
    graceful: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    /// 这个进程不认识 `thread/sample`（Codex 0.164 之前）：不再问它要提示建议。
    sample_unsupported: AtomicBool,
}

impl CodexProcess {
    async fn spawn_and_initialize(
        binary_override: Option<&Path>,
        initial_cwd: &Path,
    ) -> Result<Arc<Self>> {
        let args = vec!["app-server".to_string(), "--stdio".to_string()];
        let transport = spawn_stdio_process("codex", &args, initial_cwd, binary_override, &[])?;

        let stdin = Arc::new(AsyncMutex::new(Some(transport.stdin)));
        let pending_rpc: Arc<Mutex<HashMap<i64, oneshot::Sender<Result<Value>>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let subscribers: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<DriverEvent>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let pending_server_requests: Arc<Mutex<HashMap<String, Value>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let graceful = Arc::new(AtomicBool::new(false));
        let alive = Arc::new(AtomicBool::new(true));

        let proc_arc = Arc::new(Self {
            stdin,
            next_id: AtomicI64::new(1),
            pending_rpc: Arc::clone(&pending_rpc),
            subscribers: Arc::clone(&subscribers),
            pending_server_requests: Arc::clone(&pending_server_requests),
            cached_models: Mutex::new(Vec::new()),
            cached_skills: Mutex::new(Vec::new()),
            cached_quota: Mutex::new(None),
            tool_started_at: Mutex::new(HashMap::new()),
            compactions: Mutex::new(HashMap::new()),
            graceful: Arc::clone(&graceful),
            alive: Arc::clone(&alive),
            sample_unsupported: AtomicBool::new(false),
        });

        // 后台 stdout 读取与分发任务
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
                                    target: "mt_service::codex",
                                    error = %err,
                                    raw = %line.chars().take(160).collect::<String>(),
                                    "忽略非 JSON stdout 行"
                                );
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(err) => {
                        tracing::warn!(target: "mt_service::codex", error = %err, "读取 codex stdout 失败");
                        break;
                    }
                }
            }

            reader_proc.alive.store(false, Ordering::SeqCst);
            let exit_code = child.wait_or_kill(Duration::from_secs(2)).await;
            let stderr_tail = child.stderr_tail(8);
            let is_graceful = reader_proc.graceful.load(Ordering::SeqCst);

            // 失败所有在途 RPC 请求
            let drained: Vec<_> = reader_proc.pending_rpc.lock().drain().collect();
            for (_, tx) in drained {
                let _ = tx.send(Err(anyhow!("codex app-server 连接已关闭")));
            }
            reader_proc.pending_server_requests.lock().clear();

            // 广播退出事件给所有已订阅线程
            let subs: Vec<_> = reader_proc.subscribers.lock().drain().collect();
            for (_, tx) in subs {
                let _ = tx.send(DriverEvent::ProcessExited {
                    graceful: is_graceful,
                    exit_code,
                    stderr_tail: stderr_tail.clone(),
                });
            }
        });

        // 执行 initialize → initialized 握手
        let _init = proc_arc
            .request(
                "initialize",
                json!({
                    "clientInfo": {
                        "name": "mini-term",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "capabilities": {
                        "experimentalApi": true,
                    }
                }),
            )
            .await
            .context("codex app-server initialize 失败")?;

        proc_arc.notify("initialized", None).await?;

        // 尽力拉取模型列表与技能列表（失败不阻断会话使用）
        if let Ok(models_val) = proc_arc.request("model/list", json!({ "limit": 50 })).await {
            let models = parse_model_list(&models_val);
            *proc_arc.cached_models.lock() = models;
        }
        if let Ok(skills_val) = proc_arc
            .request(
                "skills/list",
                json!({ "cwds": [initial_cwd.to_string_lossy()] }),
            )
            .await
        {
            let skills = parse_skills_list(&skills_val);
            *proc_arc.cached_skills.lock() = skills;
        }

        // 后台异步拉取一次账户订阅额度快照（`account/rateLimits/read`），不阻塞冷启动；
        // 后续稀疏推送 `account/rateLimits/updated` 会在此基础上就地合并。
        let quota_proc = Arc::clone(&proc_arc);
        tokio::spawn(async move {
            match quota_proc
                .request_with_timeout("account/rateLimits/read", json!({}), Duration::from_secs(5))
                .await
            {
                Ok(val) => {
                    let now_ms = chrono::Utc::now().timestamp_millis();
                    if let Some(quota) = parse_codex_rate_limits_response(&val, now_ms) {
                        quota_proc.merge_and_broadcast_quota(quota);
                    }
                }
                Err(err) => {
                    tracing::debug!(
                        target: "mt_service::codex",
                        error = %err,
                        "初始 account/rateLimits/read 未成（忽略）"
                    );
                }
            }
        });

        Ok(proc_arc)
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    async fn send_raw(&self, payload: &Value) -> Result<()> {
        let mut guard = self.stdin.lock().await;
        let stdin = guard
            .as_mut()
            .ok_or_else(|| anyhow!("codex app-server stdin 已关闭"))?;
        write_jsonl_line(stdin, payload).await
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value> {
        self.request_with_timeout(method, params, RPC_TIMEOUT).await
    }

    async fn request_with_timeout(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending_rpc.lock().insert(id, tx);

        let frame = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        if let Err(err) = self.send_raw(&frame).await {
            self.pending_rpc.lock().remove(&id);
            return Err(err);
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(anyhow!("codex RPC {method} 通道已关闭")),
            Err(_) => {
                self.pending_rpc.lock().remove(&id);
                Err(anyhow!("codex RPC {method} 超时 ({}s)", timeout.as_secs()))
            }
        }
    }

    async fn notify(&self, method: &str, params: Option<Value>) -> Result<()> {
        let frame = match params {
            Some(p) => json!({ "method": method, "params": p }),
            None => json!({ "method": method }),
        };
        self.send_raw(&frame).await
    }

    async fn respond_server_request(&self, request_id: &str, result: Value) -> Result<()> {
        let raw_id = self
            .pending_server_requests
            .lock()
            .remove(request_id)
            .unwrap_or_else(|| {
                request_id
                    .parse::<i64>()
                    .map(Value::from)
                    .unwrap_or_else(|_| Value::String(request_id.to_string()))
            });
        self.send_raw(&json!({ "id": raw_id, "result": result }))
            .await
    }

    fn subscribe(&self, thread_id: &str, tx: mpsc::UnboundedSender<DriverEvent>) {
        self.subscribers.lock().insert(thread_id.to_string(), tx);
    }

    fn unsubscribe(&self, thread_id: &str) {
        self.subscribers.lock().remove(thread_id);
        self.compactions.lock().remove(thread_id);
    }

    async fn shutdown(&self) {
        self.graceful.store(true, Ordering::SeqCst);
        let mut guard = self.stdin.lock().await;
        // 丢弃 ChildStdin 即关闭管道 EOF，codex app-server 会在 ~800ms 内干净退出
        let _ = guard.take();
    }

    fn dispatch_inbound(&self, msg: Value) {
        let has_id = msg.get("id").is_some();
        let method = msg.get("method").and_then(Value::as_str);

        // 1. 响应客户端 RPC
        if has_id && method.is_none() {
            if let Some(id_num) = msg.get("id").and_then(Value::as_i64)
                && let Some(tx) = self.pending_rpc.lock().remove(&id_num)
            {
                if let Some(err) = msg.get("error") {
                    let emsg = err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown rpc error");
                    let code = err.get("code").and_then(Value::as_i64).unwrap_or(-1);
                    let _ = tx.send(Err(anyhow!("codex rpc error ({code}): {emsg}")));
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

        // 2. 服务端发起的双向请求（审批 / 提问）
        if has_id {
            let raw_id = msg.get("id").cloned().unwrap_or(Value::Null);
            let req_id_str = raw_id_to_string(&raw_id);
            self.pending_server_requests
                .lock()
                .insert(req_id_str.clone(), raw_id);

            if let Some((thread_id, interaction)) =
                parse_server_request(method, &req_id_str, &params)
            {
                self.emit_to(&thread_id, DriverEvent::InteractionRequested(interaction));
            } else {
                tracing::debug!(
                    target: "mt_service::codex",
                    method,
                    "未处理的 codex ServerRequest，返回不支持"
                );
                let stdin = Arc::clone(&self.stdin);
                let raw = self.pending_server_requests.lock().remove(&req_id_str);
                if let Some(id_val) = raw {
                    tokio::spawn(async move {
                        let mut guard = stdin.lock().await;
                        if let Some(s) = guard.as_mut() {
                            let _ = write_jsonl_line(
                                s,
                                &json!({
                                    "id": id_val,
                                    "error": { "code": -32601, "message": "Method not supported by client" }
                                }),
                            )
                            .await;
                        }
                    });
                }
            }
            return;
        }

        // 3. 账户级单向通知（不带 threadId，需在按 threadId 分发前拦截）
        if method == "account/rateLimits/updated" {
            let now_ms = chrono::Utc::now().timestamp_millis();
            if let Some(quota) = parse_codex_rate_limits_notification(&params, now_ms) {
                self.merge_and_broadcast_quota(quota);
            }
            if params.get("threadId").is_none()
                && params.get("thread").and_then(|t| t.get("id")).is_none()
            {
                return;
            }
        }

        // 4. 线程级服务端单向通知
        if let Some((thread_id, events)) = parse_notification_with_compactions(
            method,
            &params,
            &self.tool_started_at,
            &self.compactions,
        ) {
            for ev in events {
                self.emit_to(&thread_id, ev);
            }
        }
    }

    fn merge_and_broadcast_quota(&self, incoming: SubscriptionQuota) {
        if incoming.is_empty() {
            return;
        }
        let merged = {
            let mut guard = self.cached_quota.lock();
            match guard.as_mut() {
                Some(existing) => {
                    existing.merge_from(incoming);
                    existing.clone()
                }
                None => {
                    *guard = Some(incoming.clone());
                    incoming
                }
            }
        };
        let subs: Vec<_> = self.subscribers.lock().values().cloned().collect();
        for tx in subs {
            let _ = tx.send(DriverEvent::SubscriptionQuotaUpdated(merged.clone()));
        }
    }

    fn emit_to(&self, thread_id: &str, event: DriverEvent) {
        let tx = self.subscribers.lock().get(thread_id).cloned();
        if let Some(tx) = tx {
            let _ = tx.send(event);
        }
    }
}

/// 进程级共享 Codex `app-server` 池（懒启、单飞初始化、断线自动重建）。
pub struct CodexServerPool {
    binary_override: Mutex<Option<PathBuf>>,
    proc: AsyncMutex<Option<Arc<CodexProcess>>>,
    /// 各线程建立时服务端回报的 sandbox 策略（已合入用户 `config.toml` 的可写目录 / 网络等设置），
    /// 离开 Plan 恢复写权限时原样下发，不用默认值覆盖用户配置。
    thread_sandbox: Mutex<HashMap<String, Value>>,
    /// 各线程此刻在服务端生效的权限，见 [`Self::sync_thread_permissions`]。
    thread_permissions: Mutex<HashMap<String, CodexPermissions>>,
}

/// 一条线程在服务端生效的权限：审批策略 + 沙箱类型（`SandboxPolicy.type` 的线缆取值）。
#[derive(Clone, Debug, PartialEq, Eq)]
struct CodexPermissions {
    approval: String,
    sandbox: String,
}

impl CodexPermissions {
    /// 缺一项就当不知道（`None`），让后面的同步照发一次。
    fn from_wire(approval: Option<&str>, sandbox_policy: Option<&Value>) -> Option<Self> {
        Some(Self {
            approval: approval?.to_string(),
            sandbox: sandbox_policy?.get("type")?.as_str()?.to_string(),
        })
    }
}

impl CodexServerPool {
    pub fn new(binary_override: Option<PathBuf>) -> Self {
        Self {
            binary_override: Mutex::new(binary_override),
            proc: AsyncMutex::new(None),
            thread_sandbox: Mutex::new(HashMap::new()),
            thread_permissions: Mutex::new(HashMap::new()),
        }
    }

    pub fn set_binary_override(&self, path: Option<PathBuf>) {
        *self.binary_override.lock() = path;
    }

    async fn ensure_process(&self, cwd: &Path) -> Result<Arc<CodexProcess>> {
        let mut guard = self.proc.lock().await;
        if let Some(existing) = guard.as_ref()
            && existing.is_alive()
        {
            return Ok(Arc::clone(existing));
        }
        let override_path = self.binary_override.lock().clone();
        let fresh = CodexProcess::spawn_and_initialize(override_path.as_deref(), cwd).await?;
        *guard = Some(Arc::clone(&fresh));
        Ok(fresh)
    }

    /// 新建或恢复/Fork 一条 Codex 线程，并返回 `(thread_id, Initialized 事件, 可选历史回合)`。
    ///
    /// `fork_last_turn_id`：fork 时只带到这个回合为止（含），之后的回合不进新线程
    /// （「回到此处」用；`thread/rollback` 已被官方标为弃用）。
    /// `ssh_feed`：本会话的 SSH 交互抄送地址，按线程注入命令环境（见 [`codex_thread_config`]）。
    #[allow(clippy::too_many_arguments)]
    pub async fn attach_thread(
        &self,
        cwd: &Path,
        resume_thread_id: Option<&str>,
        fork: bool,
        fork_last_turn_id: Option<&str>,
        model: Option<&str>,
        mode: PermissionMode,
        ephemeral: bool,
        ssh_feed: Option<&str>,
        tx: mpsc::UnboundedSender<DriverEvent>,
    ) -> Result<CodexAttachResult> {
        let proc_arc = self.ensure_process(cwd).await?;
        let approval = mode.as_codex_approval_policy();
        let sandbox = mode.as_codex_sandbox();
        let thread_config = codex_thread_config(ssh_feed);
        let with_config = |mut params: Value| {
            if let Some(config) = &thread_config {
                params["config"] = config.clone();
            }
            params
        };

        let (
            thread_id,
            resolved_model,
            resolved_effort,
            resolved_mode,
            history_turns,
            thread_sandbox,
            permissions,
        ) = if let Some(existing_id) = resume_thread_id {
            let res = if fork {
                let mut params = json!({
                    "threadId": existing_id,
                    "cwd": cwd.to_string_lossy(),
                    "approvalPolicy": approval,
                    "sandbox": sandbox,
                });
                if let Some(last) = fork_last_turn_id.filter(|s| !s.is_empty()) {
                    params["lastTurnId"] = Value::String(last.to_string());
                }
                proc_arc.request("thread/fork", with_config(params)).await?
            } else {
                proc_arc
                    .request(
                        "thread/resume",
                        with_config(json!({
                            "threadId": existing_id,
                            "cwd": cwd.to_string_lossy(),
                            "approvalPolicy": approval,
                            "sandbox": sandbox,
                        })),
                    )
                    .await?
            };
            let tid = extract_thread_id(&res).unwrap_or_else(|| existing_id.to_string());
            let m = res.get("model").and_then(Value::as_str).map(String::from);
            let ef = res
                .get("reasoningEffort")
                .and_then(Value::as_str)
                .map(String::from);
            let pm = res.get("approvalPolicy").and_then(Value::as_str).map(|ap| {
                let sb = res
                    .get("sandbox")
                    .and_then(|s| s.get("type").and_then(Value::as_str).or_else(|| s.as_str()));
                PermissionMode::from_codex_wire(ap, sb)
            });
            let turns = res
                .get("thread")
                .and_then(|t| t.get("turns"))
                .and_then(Value::as_array)
                .map(|arr| parse_codex_history_turns(arr))
                .unwrap_or_default();
            let permissions = CodexPermissions::from_wire(
                res.get("approvalPolicy").and_then(Value::as_str),
                res.get("sandbox"),
            );
            (
                tid,
                m,
                ef,
                pm,
                turns,
                res.get("sandbox").cloned(),
                permissions,
            )
        } else {
            let mut params = json!({
                "cwd": cwd.to_string_lossy(),
                "approvalPolicy": approval,
                "sandbox": sandbox,
                "ephemeral": ephemeral,
            });
            if let Some(m) = model.filter(|s| !s.is_empty()) {
                params["model"] = Value::String(m.to_string());
            }
            let res = proc_arc
                .request("thread/start", with_config(params))
                .await?;
            let tid = extract_thread_id(&res)
                .ok_or_else(|| anyhow!("codex thread/start 未返回 threadId"))?;
            let m = res.get("model").and_then(Value::as_str).map(String::from);
            let ef = res
                .get("reasoningEffort")
                .and_then(Value::as_str)
                .map(String::from);
            let pm = res.get("approvalPolicy").and_then(Value::as_str).map(|ap| {
                let sb = res
                    .get("sandbox")
                    .and_then(|s| s.get("type").and_then(Value::as_str).or_else(|| s.as_str()));
                PermissionMode::from_codex_wire(ap, sb)
            });
            let permissions = CodexPermissions::from_wire(
                res.get("approvalPolicy").and_then(Value::as_str),
                res.get("sandbox"),
            );
            (
                tid,
                m,
                ef,
                pm,
                Vec::new(),
                res.get("sandbox").cloned(),
                permissions,
            )
        };

        if let Some(policy) = thread_sandbox.filter(Value::is_object) {
            self.thread_sandbox.lock().insert(thread_id.clone(), policy);
        }
        self.record_thread_permissions(&thread_id, permissions);
        proc_arc.subscribe(&thread_id, tx);

        // 顺带拉取当前工作目录的 skills（优先走 Codex 原生 `skills/list`，空或失败时回落本地磁盘扫描）
        let mut skills = match proc_arc
            .request("skills/list", json!({ "cwds": [cwd.to_string_lossy()] }))
            .await
        {
            Ok(v) => {
                let parsed = parse_skills_list(&v);
                if parsed.is_empty() {
                    proc_arc.cached_skills.lock().clone()
                } else {
                    parsed
                }
            }
            Err(_) => proc_arc.cached_skills.lock().clone(),
        };
        if skills.is_empty() {
            let scan_cwd = cwd.to_path_buf();
            skills = tokio::task::spawn_blocking(move || {
                mt_ai::skills::discover_skills(&scan_cwd, Some(AgentKind::Codex))
                    .iter()
                    .map(SkillOption::from_discovered)
                    .collect()
            })
            .await
            .unwrap_or_default();
        }
        let commands = default_codex_slash_commands();
        let models = proc_arc.cached_models.lock().clone();
        let quota = proc_arc.cached_quota.lock().clone();

        Ok(CodexAttachResult {
            thread_id,
            model: resolved_model,
            effort: resolved_effort,
            permission_mode: resolved_mode,
            models,
            commands,
            skills,
            history_turns,
            quota,
        })
    }

    fn record_thread_permissions(&self, thread_id: &str, permissions: Option<CodexPermissions>) {
        let mut map = self.thread_permissions.lock();
        match permissions {
            Some(p) => map.insert(thread_id.to_string(), p),
            None => map.remove(thread_id),
        };
    }

    /// 让线程此后的回合按 `mode` 跑（`thread/settings/update`，实验接口，codex 0.177 实测）。
    ///
    /// 我们发起的回合用不着它：`turn/start` 每次都带审批与沙箱。要它的是 **Codex 自己开的回合**
    /// （会话目标）—— 那些回合沿用线程上一次的设置，用户已经降了权限也不知道。线程上本来就是
    /// 这一档时不发请求，旧版 Codex 没有这个方法时也就只在真的不一致时才报错。
    pub async fn sync_thread_permissions(
        &self,
        cwd: &Path,
        thread_id: &str,
        mode: PermissionMode,
    ) -> Result<()> {
        let approval = mode.as_codex_approval_policy();
        let policy = codex_turn_sandbox_policy(mode, self.thread_sandbox.lock().get(thread_id));
        let wanted = CodexPermissions::from_wire(Some(approval), Some(&policy));
        if self.thread_permissions.lock().get(thread_id) == wanted.as_ref() {
            return Ok(());
        }
        let proc_arc = self.ensure_process(cwd).await?;
        proc_arc
            .request(
                "thread/settings/update",
                json!({
                    "threadId": thread_id,
                    "approvalPolicy": approval,
                    "sandboxPolicy": policy,
                }),
            )
            .await?;
        self.record_thread_permissions(thread_id, wanted);
        Ok(())
    }

    pub async fn start_turn(
        &self,
        cwd: &Path,
        thread_id: &str,
        submission: &ComposerSubmission,
        model: Option<&str>,
        effort: Option<&str>,
        mode: PermissionMode,
    ) -> Result<String> {
        let proc_arc = self.ensure_process(cwd).await?;
        let input = encode_codex_user_inputs(submission);
        let sandbox_policy =
            codex_turn_sandbox_policy(mode, self.thread_sandbox.lock().get(thread_id));
        let permissions = CodexPermissions::from_wire(
            Some(mode.as_codex_approval_policy()),
            Some(&sandbox_policy),
        );
        // sandbox 与审批策略都逐回合下发：sandbox 只在建线程时定一次的话，会话中途切到 Plan
        // 仍是 workspace-write（Plan 与 AcceptEdits 的审批策略同为 on-request），AI 照样能写文件。
        let mut params = json!({
            "threadId": thread_id,
            "cwd": cwd.to_string_lossy(),
            "input": input,
            "approvalPolicy": mode.as_codex_approval_policy(),
            "sandboxPolicy": sandbox_policy,
        });
        if let Some(m) = model.filter(|s| !s.is_empty()) {
            params["model"] = Value::String(m.to_string());
        }
        if let Some(ef) = effort.filter(|s| !s.is_empty()) {
            params["effort"] = Value::String(ef.to_string());
        }
        let res = proc_arc.request("turn/start", params).await?;
        self.record_thread_permissions(thread_id, permissions);
        let turn_id = res
            .get("turn")
            .and_then(|t| t.get("id"))
            .and_then(Value::as_str)
            .or_else(|| res.get("turnId").and_then(Value::as_str))
            .unwrap_or("turn")
            .to_string();
        Ok(turn_id)
    }

    /// `/compact`：`thread/compact/start`（orca `CodexStructuredSessionAdapter.compact`）。
    /// app-server 的 `turn/start` 不解释斜杠命令，`/compact` 走那里只会被模型当普通文本回一句话。
    /// 回包是空对象，压缩随后作为一个普通回合推过来：`turn/started`（复用乐观回合）→
    /// `contextCompaction` 条目开始 / 完成（活动行与分隔行）→ `turn/completed`（codex 0.175 实测）。
    /// 协议不收压缩说明。
    pub async fn compact_thread(&self, cwd: &Path, thread_id: &str) -> Result<()> {
        let proc_arc = self.ensure_process(cwd).await?;
        proc_arc
            .request("thread/compact/start", json!({ "threadId": thread_id }))
            .await?;
        Ok(())
    }

    pub async fn steer_turn(
        &self,
        cwd: &Path,
        thread_id: &str,
        expected_turn_id: &str,
        submission: &ComposerSubmission,
    ) -> Result<()> {
        let proc_arc = self.ensure_process(cwd).await?;
        let input = encode_codex_user_inputs(submission);
        let _ = proc_arc
            .request(
                "turn/steer",
                json!({
                    "threadId": thread_id,
                    "expectedTurnId": expected_turn_id,
                    "input": input,
                }),
            )
            .await?;
        Ok(())
    }

    pub async fn interrupt_turn(&self, cwd: &Path, thread_id: &str, turn_id: &str) -> Result<()> {
        let proc_arc = self.ensure_process(cwd).await?;
        let _ = proc_arc
            .request(
                "turn/interrupt",
                json!({ "threadId": thread_id, "turnId": turn_id }),
            )
            .await?;
        Ok(())
    }

    pub async fn reply_interaction(&self, cwd: &Path, reply: &InteractionReply) -> Result<()> {
        let proc_arc = self.ensure_process(cwd).await?;
        match reply {
            InteractionReply::Approval {
                request_id,
                decision,
            } => {
                let decision_val = match decision {
                    ApprovalDecision::AllowOnce => Value::String("accept".into()),
                    ApprovalDecision::AllowForSession => Value::String("acceptForSession".into()),
                    ApprovalDecision::AllowWithSuggestion { payload_json } => {
                        serde_json::from_str::<Value>(payload_json)
                            .unwrap_or_else(|_| Value::String("accept".into()))
                    }
                    ApprovalDecision::Deny { .. } => Value::String("decline".into()),
                    ApprovalDecision::CancelTurn => Value::String("cancel".into()),
                };
                proc_arc
                    .respond_server_request(request_id, json!({ "decision": decision_val }))
                    .await
            }
            InteractionReply::QuestionAnswers {
                request_id,
                answers,
            } => {
                let mut map = serde_json::Map::new();
                for (k, v) in answers {
                    map.insert(k.clone(), json!({ "answers": [v] }));
                }
                proc_arc
                    .respond_server_request(request_id, json!({ "answers": map }))
                    .await
            }
        }
    }

    /// 关页签：先停掉这条线程还在跑的后台终端，再退订。
    pub async fn detach_thread(&self, thread_id: &str) {
        self.thread_sandbox.lock().remove(thread_id);
        self.thread_permissions.lock().remove(thread_id);
        let proc_opt = self.proc.lock().await.clone();
        if let Some(proc_arc) = proc_opt {
            proc_arc.unsubscribe(thread_id);
            if proc_arc.is_alive() {
                stop_background_terminals(&proc_arc, thread_id).await;
                let _ = proc_arc
                    .request("thread/unsubscribe", json!({ "threadId": thread_id }))
                    .await;
            }
        }
    }

    /// 触发 Codex 官方登录流程（如遇到 refresh token 过期时由 UI 按钮调用）。
    pub async fn start_login(&self, cwd: &Path) -> Result<Value> {
        let proc_arc = self.ensure_process(cwd).await?;
        proc_arc
            .request("account/login/start", json!({ "type": "chatgpt" }))
            .await
    }

    pub async fn shutdown(&self) {
        let proc_opt = self.proc.lock().await.take();
        if let Some(proc_arc) = proc_opt {
            proc_arc.shutdown().await;
        }
    }
}

/// 线程级 `config` 覆盖：把本会话的 SSH 交互抄送地址注入这条线程跑命令时的环境。
///
/// app-server 是全部 Codex GUI 会话共用的一个进程，进程环境分不出会话；`config` 覆盖却是按线程
/// 生效的（0.177 实测：同一进程两条线程的 `thread/shellCommand` 各拿到各的值）。键是点分路径，
/// 只写 `shell_environment_policy.set` 下这一个叶子 —— 用户 `config.toml` 里别的 `set` 项与
/// `inherit` / 排除规则照旧（`set` 在过滤之后叠上，变量名也刻意避开了默认排除的 KEY / TOKEN 类）。
fn codex_thread_config(ssh_feed: Option<&str>) -> Option<Value> {
    let feed = ssh_feed?;
    let mut config = serde_json::Map::new();
    config.insert(
        format!(
            "shell_environment_policy.set.{}",
            crate::ssh_activity::feed_env_name()
        ),
        Value::String(feed.to_string()),
    );
    Some(Value::Object(config))
}

/// 停掉一条线程还在跑的后台终端（orca `stopListedTerminals`），尽力而为、失败只记日志。
///
/// codex 0.177 的模型经 code mode 的 `exec` 调 `exec_command`，命令跑成线程的后台终端：
/// `turn/interrupt` 只中止外层 `exec`，退订也不结束它（共享 app-server 还活着），命令照样跑完、
/// 写盘（实测）。所以关页签要 `thread/backgroundTerminals/list` 逐个 `terminate`；拿不到列表
/// （不支持的旧版）退到 `thread/backgroundTerminals/clean`。回合内按「停止」不在这里：照 orca 与
/// Codex 自己的口径，打断回合不杀后台进程。
async fn stop_background_terminals(proc_arc: &CodexProcess, thread_id: &str) {
    let process_ids = match list_background_terminals(proc_arc, thread_id).await {
        Ok(ids) => ids,
        Err(err) => {
            tracing::debug!(thread_id, error = %err, "列不出后台终端，改用 clean");
            if let Err(err) = proc_arc
                .request_with_timeout(
                    "thread/backgroundTerminals/clean",
                    json!({ "threadId": thread_id }),
                    BACKGROUND_TERMINAL_TIMEOUT,
                )
                .await
            {
                tracing::debug!(thread_id, error = %err, "清理后台终端失败");
            }
            return;
        }
    };
    for process_id in process_ids {
        if let Err(err) = proc_arc
            .request_with_timeout(
                "thread/backgroundTerminals/terminate",
                json!({ "threadId": thread_id, "processId": process_id }),
                BACKGROUND_TERMINAL_TIMEOUT,
            )
            .await
        {
            tracing::warn!(thread_id, process_id, error = %err, "关页签时停止后台终端失败");
        }
    }
}

/// 一条线程还在跑的后台终端的 `processId`（分页读完）。
async fn list_background_terminals(
    proc_arc: &CodexProcess,
    thread_id: &str,
) -> Result<Vec<String>> {
    let mut ids = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..BACKGROUND_TERMINAL_MAX_PAGES {
        let mut params = json!({ "threadId": thread_id });
        if let Some(c) = &cursor {
            params["cursor"] = Value::String(c.clone());
        }
        let page = proc_arc
            .request_with_timeout(
                "thread/backgroundTerminals/list",
                params,
                BACKGROUND_TERMINAL_TIMEOUT,
            )
            .await?;
        let data = page
            .get("data")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("backgroundTerminals/list 回包没有 data"))?;
        ids.extend(
            data.iter()
                .filter_map(|t| t.get("processId").and_then(Value::as_str))
                .map(String::from),
        );
        cursor = page
            .get("nextCursor")
            .and_then(Value::as_str)
            .map(String::from);
        if cursor.is_none() {
            break;
        }
    }
    Ok(ids)
}

/// `turn/start.sandboxPolicy`：Plan 一律只读；其余模式用该线程建立时服务端回报的写入策略
/// （带着用户配置的可写目录 / 网络开关）。
///
/// ⚠️ 只有 `workspaceWrite` 才能沿用：线程是以完全访问建的，回报的就是 `dangerFullAccess`，照抄
/// 会让用户降到「代我审批」之后仍然不受沙箱限制（那一档的审批策略同样是 `never`，等于没降）。
/// 只读、没拿到策略、以及不认识的类型一律退回默认的 workspaceWrite。
fn codex_turn_sandbox_policy(mode: PermissionMode, thread_sandbox: Option<&Value>) -> Value {
    if mode == PermissionMode::Plan {
        return json!({ "type": "readOnly" });
    }
    // Full access：不受沙箱限制（orca `danger-full-access`：可改任意文件、可联网）
    if mode == PermissionMode::FullAccess {
        return json!({ "type": "dangerFullAccess" });
    }
    match thread_sandbox {
        Some(policy) if policy.get("type").and_then(Value::as_str) == Some("workspaceWrite") => {
            policy.clone()
        }
        _ => json!({ "type": "workspaceWrite" }),
    }
}

pub struct CodexAttachResult {
    pub thread_id: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission_mode: Option<PermissionMode>,
    pub models: Vec<ModelOption>,
    pub commands: Vec<SlashCommandOption>,
    pub skills: Vec<SkillOption>,
    pub history_turns: Vec<AgentTurn>,
    pub quota: Option<SubscriptionQuota>,
}

fn format_codex_plan_type(raw: &str) -> Option<String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "free" => Some("Free".into()),
        "go" => Some("Go".into()),
        "plus" => Some("Plus".into()),
        "pro" => Some("Pro".into()),
        "prolite" => Some("Pro Lite".into()),
        "team" => Some("Team".into()),
        "business" | "self_serve_business_usage_based" => Some("Business".into()),
        "enterprise" | "enterprise_cbp_usage_based" => Some("Enterprise".into()),
        "edu" => Some("Edu".into()),
        _ => None,
    }
}

fn parse_codex_rate_limit_window(
    win: &Value,
    id: &str,
    default_label: &str,
    default_mins: i64,
    bucket_reached: bool,
) -> Option<QuotaWindow> {
    let used_percent = win
        .get("usedPercent")
        .or_else(|| win.get("used_percent"))
        .and_then(Value::as_f64)
        .filter(|u| u.is_finite() && *u >= 0.0)?
        .clamp(0.0, 100.0) as f32;
    let duration_mins = win
        .get("windowDurationMins")
        .or_else(|| win.get("window_duration_mins"))
        .and_then(Value::as_i64)
        .filter(|&m| m > 0);
    let label = duration_mins
        .map(format_window_duration_mins)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default_label.to_string());
    let resets_at_secs = win
        .get("resetsAt")
        .or_else(|| win.get("resets_at"))
        .and_then(Value::as_i64);
    let status = if used_percent >= 100.0 || (bucket_reached && id == "primary") {
        QuotaWindowStatus::Exhausted
    } else {
        QuotaWindowStatus::Normal
    };
    Some(QuotaWindow {
        id: id.to_string(),
        label,
        used_percent,
        resets_at_secs,
        status,
        duration_mins: duration_mins.or(Some(default_mins)),
    })
}

fn parse_codex_snapshot(rl: &Value, fallback_id: &str) -> (Option<String>, Option<QuotaGroup>) {
    let plan_label = rl
        .get("planType")
        .or_else(|| rl.get("plan_type"))
        .and_then(Value::as_str)
        .and_then(format_codex_plan_type);
    let limit_id = rl
        .get("limitId")
        .or_else(|| rl.get("limit_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_id)
        .to_string();
    let limit_name = rl
        .get("limitName")
        .or_else(|| rl.get("limit_name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let reached = rl
        .get("rateLimitReachedType")
        .and_then(Value::as_str)
        .is_some()
        || rl
            .get("isLimited")
            .and_then(Value::as_bool)
            .unwrap_or(false);

    let mut windows = Vec::new();
    if let Some(primary) = rl.get("primary").filter(|v| v.is_object())
        && let Some(w) = parse_codex_rate_limit_window(primary, "primary", "5h", 300, reached)
    {
        windows.push(w);
    }
    if let Some(secondary) = rl.get("secondary").filter(|v| v.is_object())
        && let Some(w) =
            parse_codex_rate_limit_window(secondary, "secondary", "7d", 10_080, reached)
    {
        windows.push(w);
    }
    if windows.is_empty() {
        return (plan_label, None);
    }

    let mut model_hints = Vec::new();
    if let Some(name) = &limit_name {
        model_hints.push(name.clone());
    }
    let mut group = QuotaGroup {
        id: limit_id,
        label: limit_name,
        model_hints,
        windows,
    };
    group.sort_windows();
    (plan_label, Some(group))
}

/// 解析 `account/rateLimits/read` 响应（优先读 `rateLimitsByLimitId`，并把主桶 `"codex"` 排在最前）。
pub(crate) fn parse_codex_rate_limits_response(
    val: &Value,
    now_ms: i64,
) -> Option<SubscriptionQuota> {
    let mut plan_label = None;
    let mut groups = Vec::new();

    if let Some(by_id) = val.get("rateLimitsByLimitId").and_then(Value::as_object) {
        let mut keys: Vec<&String> = by_id.keys().collect();
        keys.sort_by(
            |a, b| match (a.as_str() == "codex", b.as_str() == "codex") {
                (true, false) => std::cmp::Ordering::Less,
                (false, true) => std::cmp::Ordering::Greater,
                _ => a.cmp(b),
            },
        );
        for key in keys {
            if let Some(snap) = by_id.get(key) {
                let (plan, grp) = parse_codex_snapshot(snap, key);
                if plan_label.is_none() {
                    plan_label = plan;
                }
                if let Some(g) = grp {
                    groups.push(g);
                }
            }
        }
    }

    if groups.is_empty()
        && let Some(rl) = val.get("rateLimits")
    {
        let (plan, grp) = parse_codex_snapshot(rl, "codex");
        if plan_label.is_none() {
            plan_label = plan;
        }
        if let Some(g) = grp {
            groups.push(g);
        }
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

/// 解析 `account/rateLimits/updated` 账户级推送通知。
pub(crate) fn parse_codex_rate_limits_notification(
    params: &Value,
    now_ms: i64,
) -> Option<SubscriptionQuota> {
    let rl = params.get("rateLimits").unwrap_or(params);
    let (plan_label, grp) = parse_codex_snapshot(rl, "codex");
    let group = grp?;
    Some(SubscriptionQuota {
        plan_label,
        groups: vec![group],
        updated_at_ms: now_ms,
    })
}

fn default_codex_slash_commands() -> Vec<SlashCommandOption> {
    vec![SlashCommandOption {
        name: "compact".into(),
        description: "Compact conversation context".into(),
        builtin: true,
        ..Default::default()
    }]
}

fn encode_codex_user_inputs(sub: &ComposerSubmission) -> Vec<Value> {
    let mut out = Vec::new();
    let prompt_text = sub.prompt_text_for_driver();
    if !prompt_text.is_empty() {
        let normalized = normalize_codex_skill_mentions(&prompt_text);
        out.push(json!({ "type": "text", "text": normalized }));
    }
    for att in &sub.attachments {
        match att {
            MessageAttachment::LocalImage { path, .. } => {
                out.push(json!({ "type": "localImage", "path": path }));
            }
            MessageAttachment::FileMention { path, display } => {
                let name = if display.is_empty() {
                    Path::new(path)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or(path)
                        .to_string()
                } else {
                    display.clone()
                };
                out.push(json!({ "type": "mention", "name": name, "path": path }));
            }
        }
    }
    if out.is_empty() {
        out.push(json!({ "type": "text", "text": "" }));
    }
    out
}

fn raw_id_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

fn extract_thread_id(v: &Value) -> Option<String> {
    v.get("thread")
        .and_then(|t| t.get("id"))
        .and_then(Value::as_str)
        .or_else(|| v.get("threadId").and_then(Value::as_str))
        .map(String::from)
}

fn parse_model_list(v: &Value) -> Vec<ModelOption> {
    let Some(arr) = v.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            let id = item
                .get("id")
                .or_else(|| item.get("model"))
                .and_then(Value::as_str)?
                .to_string();
            let label = item
                .get("displayName")
                .or_else(|| item.get("name"))
                .and_then(Value::as_str)
                .unwrap_or(&id)
                .to_string();
            let description = item
                .get("description")
                .and_then(Value::as_str)
                .map(String::from);
            let supported_efforts = item
                .get("supportedReasoningEfforts")
                .and_then(Value::as_array)
                .map(|effs| {
                    effs.iter()
                        .filter_map(|e| {
                            let eid = e
                                .get("reasoningEffort")
                                .or_else(|| e.get("id"))
                                .and_then(Value::as_str)
                                .or_else(|| e.as_str())?
                                .to_string();
                            let edesc = e
                                .get("description")
                                .and_then(Value::as_str)
                                .map(String::from);
                            Some(EffortOption {
                                label: format_effort_label(&eid),
                                id: eid,
                                description: edesc,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let default_effort = item
                .get("defaultReasoningEffort")
                .and_then(Value::as_str)
                .map(String::from);
            Some(ModelOption {
                id,
                label,
                description,
                resolved_id: None,
                supported_efforts,
                default_effort,
                is_default: item
                    .get("isDefault")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            })
        })
        .collect()
}

fn parse_skills_list(v: &Value) -> Vec<SkillOption> {
    let mut out = Vec::new();
    let Some(data) = v.get("data").and_then(Value::as_array) else {
        return out;
    };
    for entry in data {
        let skills = entry
            .get("skills")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_else(|| vec![entry.clone()]);
        for sk in skills {
            if let Some(name) = sk.get("name").and_then(Value::as_str) {
                let desc = sk
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let short_description = sk
                    .get("shortDescription")
                    .or_else(|| sk.get("short_description"))
                    .or_else(|| {
                        sk.get("interface")
                            .and_then(|iface| iface.get("shortDescription"))
                    })
                    .and_then(Value::as_str)
                    .map(String::from);
                let display_name = sk
                    .get("displayName")
                    .or_else(|| {
                        sk.get("interface")
                            .and_then(|iface| iface.get("displayName"))
                    })
                    .and_then(Value::as_str)
                    .map(String::from);
                let path = sk.get("path").and_then(Value::as_str).map(String::from);
                let scope = sk
                    .get("scope")
                    .and_then(Value::as_str)
                    .unwrap_or("user")
                    .to_string();
                let enabled = sk.get("enabled").and_then(Value::as_bool).unwrap_or(true);
                let user_invocable = sk
                    .get("userInvocable")
                    .or_else(|| sk.get("user-invocable"))
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                if !out
                    .iter()
                    .any(|c: &SkillOption| c.name.eq_ignore_ascii_case(name))
                {
                    out.push(SkillOption {
                        name: name.to_string(),
                        display_name,
                        description: desc,
                        short_description,
                        path,
                        scope,
                        enabled,
                        user_invocable,
                        user_invocation_only: false,
                    });
                }
            }
        }
    }
    out
}

fn parse_server_request(
    method: &str,
    req_id: &str,
    params: &Value,
) -> Option<(String, PendingInteraction)> {
    let thread_id = params.get("threadId").and_then(Value::as_str)?.to_string();
    let item_id = params
        .get("itemId")
        .and_then(Value::as_str)
        .map(String::from);

    match method {
        "item/commandExecution/requestApproval" | "execCommandApproval" => {
            let command = params
                .get("command")
                .and_then(|c| {
                    c.as_str().map(String::from).or_else(|| {
                        c.as_array().map(|arr| {
                            arr.iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                    })
                })
                .unwrap_or_else(|| "(command)".into());
            let cwd = params.get("cwd").and_then(Value::as_str).map(String::from);
            let reason = params
                .get("reason")
                .and_then(Value::as_str)
                .map(String::from);
            // `proposedExecpolicyAmendment`（记住此类命令规则）不单独成按钮：orca 只给
            // Allow / Allow for this session / Deny / Stop 四项（`codex-structured-prompt-items.ts`）
            let suggestions = Vec::new();
            let blocked_path = params
                .get("blockedPath")
                .or_else(|| params.get("grantRoot"))
                .and_then(Value::as_str)
                .map(String::from);
            Some((
                thread_id,
                PendingInteraction::ToolApproval {
                    request_id: req_id.to_string(),
                    tool_use_id: item_id,
                    tool_name: "commandExecution".into(),
                    title: "请求执行命令".into(),
                    detail: ApprovalDetail::Command {
                        command,
                        cwd,
                        reason: reason.clone(),
                    },
                    suggestions,
                    decision_reason: reason,
                    blocked_path,
                    available_decisions: codex_available_decisions(params),
                },
            ))
        }
        "item/fileChange/requestApproval" | "applyPatchApproval" => {
            let path = params
                .get("grantRoot")
                .or_else(|| params.get("path"))
                .and_then(Value::as_str)
                .unwrap_or("工作区文件")
                .to_string();
            let reason = params
                .get("reason")
                .and_then(Value::as_str)
                .map(String::from);
            let preview = params
                .get("patch")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let blocked_path = params
                .get("grantRoot")
                .or_else(|| params.get("blockedPath"))
                .and_then(Value::as_str)
                .map(String::from);
            Some((
                thread_id,
                PendingInteraction::ToolApproval {
                    request_id: req_id.to_string(),
                    tool_use_id: item_id,
                    tool_name: "fileChange".into(),
                    title: "请求修改文件".into(),
                    detail: ApprovalDetail::FileChange {
                        path,
                        preview,
                        reason: reason.clone(),
                    },
                    suggestions: Vec::new(),
                    decision_reason: reason,
                    blocked_path,
                    available_decisions: codex_available_decisions(params),
                },
            ))
        }
        "item/permissions/requestApproval" => {
            let reason = params
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("请求扩展权限")
                .to_string();
            let blocked_path = params
                .get("path")
                .or_else(|| params.get("blockedPath"))
                .and_then(Value::as_str)
                .map(String::from);
            Some((
                thread_id,
                PendingInteraction::ToolApproval {
                    request_id: req_id.to_string(),
                    tool_use_id: item_id,
                    tool_name: "permissions".into(),
                    title: "请求额外权限".into(),
                    detail: ApprovalDetail::Generic {
                        description: reason.clone(),
                        input_json: serde_json::to_string_pretty(params).unwrap_or_default(),
                    },
                    suggestions: Vec::new(),
                    decision_reason: Some(reason),
                    blocked_path,
                    available_decisions: codex_available_decisions(params),
                },
            ))
        }
        "item/tool/requestUserInput" => {
            let questions = params
                .get("questions")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .enumerate()
                        .map(|(idx, q)| {
                            let key = q
                                .get("id")
                                .and_then(Value::as_str)
                                .map(String::from)
                                .unwrap_or_else(|| format!("q_{idx}"));
                            let header = q
                                .get("header")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            let question = q
                                .get("question")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            let options = q
                                .get("options")
                                .and_then(Value::as_array)
                                .map(|opts| {
                                    opts.iter()
                                        .filter_map(|o| {
                                            let label =
                                                o.get("label").and_then(Value::as_str)?.to_string();
                                            let description = o
                                                .get("description")
                                                .and_then(Value::as_str)
                                                .unwrap_or("")
                                                .to_string();
                                            Some(InteractiveQuestionOption {
                                                label,
                                                description,
                                                preview: None,
                                            })
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                            let flag =
                                |name: &str| q.get(name).and_then(Value::as_bool).unwrap_or(false);
                            InteractiveQuestion {
                                key,
                                header,
                                question,
                                multi_select: flag("multiSelect"),
                                options,
                                // Codex `isOther`：缺省 false，此时有选项的题不给手填框
                                allow_other: flag("isOther"),
                                is_secret: flag("isSecret"),
                                required: flag("required"),
                                multiline: flag("multiline"),
                                placeholder: q
                                    .get("placeholder")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|p| !p.is_empty())
                                    .map(str::to_string),
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some((
                thread_id,
                PendingInteraction::UserQuestion {
                    request_id: req_id.to_string(),
                    tool_use_id: item_id,
                    questions,
                },
            ))
        }
        _ => None,
    }
}

#[cfg(test)]
fn parse_notification(
    method: &str,
    params: &Value,
    tool_started_at: &Mutex<HashMap<String, i64>>,
) -> Option<(String, Vec<DriverEvent>)> {
    let compactions = Mutex::new(HashMap::new());
    parse_notification_with_compactions(method, params, tool_started_at, &compactions)
}

fn parse_notification_with_compactions(
    method: &str,
    params: &Value,
    tool_started_at: &Mutex<HashMap<String, i64>>,
    compactions: &Mutex<HashMap<String, CodexCompactionState>>,
) -> Option<(String, Vec<DriverEvent>)> {
    let thread_id = params
        .get("threadId")
        .and_then(Value::as_str)
        .or_else(|| {
            params
                .get("thread")
                .and_then(|t| t.get("id"))
                .and_then(Value::as_str)
        })?
        .to_string();

    let now_ms = chrono::Utc::now().timestamp_millis();

    let events = match method {
        "turn/started" => {
            let turn_id = params
                .get("turn")
                .and_then(|t| t.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("turn")
                .to_string();
            vec![DriverEvent::TurnStarted {
                turn_id,
                user_submission: None,
                now_ms,
            }]
        }
        "item/agentMessage/delta" => {
            let item_id = params
                .get("itemId")
                .and_then(Value::as_str)
                .unwrap_or("agent-msg")
                .to_string();
            let delta = params
                .get("delta")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if delta.is_empty() {
                return None;
            }
            vec![DriverEvent::TextDelta { item_id, delta }]
        }
        "item/reasoning/textDelta" | "item/reasoning/summaryTextDelta" => {
            let item_id = params
                .get("itemId")
                .and_then(Value::as_str)
                .unwrap_or("reasoning")
                .to_string();
            let delta = params
                .get("delta")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if delta.is_empty() {
                return None;
            }
            vec![DriverEvent::ThinkingDelta { item_id, delta }]
        }
        "item/commandExecution/outputDelta" | "item/fileChange/outputDelta" => {
            let item_id = params
                .get("itemId")
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_string();
            let delta = params
                .get("delta")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if delta.is_empty() {
                return None;
            }
            vec![DriverEvent::ToolOutputDelta { item_id, delta }]
        }
        "item/started" => {
            let item = params.get("item")?;
            if item.get("type").and_then(Value::as_str) == Some("contextCompaction") {
                let mut map = compactions.lock();
                let st = map.entry(thread_id.clone()).or_default();
                let before = st.last_usage.map(|(u, _)| u);
                st.running = Some((before, None));
            }
            parse_codex_item_event(item, false, now_ms, tool_started_at)
        }
        "item/completed" => {
            let item = params.get("item")?;
            if item.get("type").and_then(Value::as_str) == Some("contextCompaction") {
                codex_finish_compaction(&thread_id, compactions)
            } else {
                parse_codex_item_event(item, true, now_ms, tool_started_at)
            }
        }
        "turn/plan/updated" => {
            let steps = params
                .get("plan")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|s| {
                            let label = s.get("step").and_then(Value::as_str)?.to_string();
                            let status = match s.get("status").and_then(Value::as_str) {
                                Some("completed") => PlanStepStatus::Completed,
                                Some("inProgress" | "in_progress") => PlanStepStatus::InProgress,
                                Some("cancelled" | "canceled") => PlanStepStatus::Cancelled,
                                Some("failed") => PlanStepStatus::Failed,
                                _ => PlanStepStatus::Pending,
                            };
                            Some(PlanStep { label, status })
                        })
                        .collect()
                })
                .unwrap_or_default();
            vec![DriverEvent::PlanUpdated {
                item_id: "codex-plan".into(),
                steps,
            }]
        }
        "turn/diff/updated" => {
            let patch = params
                .get("diff")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if patch.is_empty() {
                return None;
            }
            vec![DriverEvent::TurnDiffUpdated {
                turn_seq: None,
                diff: TurnDiffRef::UnifiedPatch { patch },
            }]
        }
        "thread/tokenUsage/updated" => {
            let usage = params.get("tokenUsage").unwrap_or(params);
            let total = usage.get("total").unwrap_or(usage);
            let last = usage.get("last");
            let input_tokens = total
                .get("inputTokens")
                .or_else(|| total.get("input_tokens"))
                .and_then(Value::as_u64);
            let output_tokens = total
                .get("outputTokens")
                .or_else(|| total.get("output_tokens"))
                .and_then(Value::as_u64);
            let cache_read_tokens = total
                .get("cachedInputTokens")
                .or_else(|| total.get("cached_input_tokens"))
                .and_then(Value::as_u64);
            let total_spent = total
                .get("totalTokens")
                .or_else(|| total.get("total_tokens"))
                .and_then(Value::as_u64);
            let context_window_tokens = usage
                .get("modelContextWindow")
                .or_else(|| usage.get("contextWindow"))
                .or_else(|| usage.get("maxContextTokens"))
                .or_else(|| params.get("modelContextWindow"))
                .and_then(Value::as_u64)
                .filter(|&w| w > 0);
            // 对齐 orca `readCodexContextUsage`：只看 `last.totalTokens`（单次请求上下文长度，
            // 压缩后也会更新）；绝不回退到 `total` 的整线程累计计费消耗，0 也视为无测量。
            let context_used_tokens = last.and_then(|l| {
                l.get("totalTokens")
                    .or_else(|| l.get("total_tokens"))
                    .and_then(Value::as_u64)
                    .filter(|&n| n > 0)
                    .or_else(|| {
                        let inp = l.get("inputTokens").and_then(Value::as_u64).unwrap_or(0);
                        let cached = l
                            .get("cachedInputTokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let sum = inp + cached;
                        (sum > 0).then_some(sum)
                    })
            });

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
            if let Some(used_tokens) = context_used_tokens {
                let is_compaction_summary_spend = {
                    let mut map = compactions.lock();
                    let st = map.entry(thread_id.clone()).or_default();
                    let prev_spent = st.last_usage.and_then(|(_, s)| s);
                    let mut summary_spend = false;
                    if let Some((_, ref mut after)) = st.running {
                        // 压缩期间，累计 spend 变化 = 压缩总结请求本身（不作压缩后上下文大小）；
                        // 累计 spend 不变 = Codex 压缩完后免费重报的新上下文大小
                        if prev_spent.is_some() && prev_spent != total_spent {
                            *after = None;
                            summary_spend = true;
                        } else {
                            *after = Some(used_tokens);
                        }
                    }
                    st.last_usage = Some((used_tokens, total_spent));
                    summary_spend
                };
                if !is_compaction_summary_spend {
                    let update = match context_window_tokens {
                        Some(window_tokens) => ContextUsageUpdate::Report {
                            used_tokens,
                            window_tokens,
                            percentage: None,
                            categories: Vec::new(),
                            auto_compact_at: None,
                        },
                        // 缺少窗口时显式置空，防拿新模型读数除以旧窗口
                        None => ContextUsageUpdate::Unknown { clear_window: true },
                    };
                    out.push(DriverEvent::ContextUsageUpdated(update));
                }
            }
            out
        }
        "serverRequest/resolved" => {
            let request_id = params
                .get("requestId")
                .map(raw_id_to_string)
                .unwrap_or_default();
            if request_id.is_empty() {
                return None;
            }
            vec![DriverEvent::InteractionResolved {
                request_id,
                denied: false,
                summary_text: None,
                record: None,
            }]
        }
        "account/rateLimits/updated" => {
            let rl = params.get("rateLimits").unwrap_or(params);
            let used_pct = rl
                .get("primary")
                .and_then(|p| p.get("usedPercent").or_else(|| p.get("used_percent")))
                .and_then(Value::as_f64);
            let is_limited = rl
                .get("isLimited")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || used_pct.is_some_and(|p| p >= 100.0);
            if !is_limited {
                return None;
            }
            vec![DriverEvent::RateLimited {
                message: "Codex rate limit reached".into(),
                retry_attempt: None,
                max_attempts: None,
                details: serde_json::to_string_pretty(params).ok(),
                retry_at_ms: None,
                server_busy: false,
            }]
        }
        "thread/compacted" => codex_finish_compaction(&thread_id, compactions),
        // 会话目标（R5#7）：读不懂的状态（更新的 Codex）整条忽略，不当成清掉
        "thread/goal/updated" => vec![DriverEvent::ThreadGoalUpdated {
            goal: Some(parse_codex_thread_goal(params.get("goal")?)?),
        }],
        "thread/goal/cleared" => vec![DriverEvent::ThreadGoalUpdated { goal: None }],
        "error" => {
            let err_obj = params.get("error").unwrap_or(params);
            let msg = err_obj
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Codex 错误")
                .to_string();
            let code = err_obj
                .get("codexErrorInfo")
                .and_then(Value::as_str)
                .unwrap_or("error");
            let will_retry = params
                .get("willRetry")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if code == "unauthorized" {
                vec![DriverEvent::AuthExpired { message: msg }]
            } else if will_retry
                || msg.to_ascii_lowercase().contains("rate limit")
                || msg.contains("429")
            {
                vec![codex_retry_event(params, msg)]
            } else {
                let info = AgentErrorInfo {
                    code: code.to_string(),
                    message: msg.clone(),
                    auth_required: false,
                };
                let (kind, action) = classify_error_notice(&info);
                vec![DriverEvent::StructuredNotice {
                    // 限流与额度用尽（`usageLimitExceeded`）都是提醒，不是错误，更不是未登录
                    level: if matches!(kind, NoticeKind::RateLimited | NoticeKind::QuotaExceeded) {
                        NoticeLevel::Warning
                    } else {
                        NoticeLevel::Error
                    },
                    kind,
                    text: msg,
                    details: serde_json::to_string_pretty(params).ok(),
                    action,
                }]
            }
        }
        "turn/completed" => {
            let turn = params.get("turn").unwrap_or(params);
            let status_str = turn
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("completed");
            let outcome = match status_str {
                "interrupted" | "cancelled" => TurnOutcome::Interrupted,
                "failed" => TurnOutcome::Failed,
                _ => TurnOutcome::Completed,
            };
            let error = turn.get("error").filter(|e| !e.is_null()).map(|e| {
                let code = e
                    .get("codexErrorInfo")
                    .and_then(Value::as_str)
                    .unwrap_or("error")
                    .to_string();
                let message = e
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("回合失败")
                    .to_string();
                AgentErrorInfo {
                    auth_required: code == "unauthorized",
                    code,
                    message,
                }
            });
            vec![DriverEvent::TurnCompleted {
                outcome,
                error,
                cost_usd: None,
                now_ms,
            }]
        }
        _ => return None,
    };

    if events.is_empty() {
        None
    } else {
        Some((thread_id, events))
    }
}

/// Codex 压缩完成的分隔行（`thread/compacted` 或 `contextCompaction` 条目收尾；两者都来时
/// reducer 只留一条），顺带附上压缩期间捕捉到的前后 token 数；若未捕捉到压缩后新用量则清空旧百分比。
fn codex_finish_compaction(
    thread_id: &str,
    compactions: &Mutex<HashMap<String, CodexCompactionState>>,
) -> Vec<DriverEvent> {
    let running = compactions
        .lock()
        .get_mut(thread_id)
        .and_then(|st| st.running.take());
    let (before, after) = running.unwrap_or((None, None));
    let details = compaction_details_json(CompactionSizes { before, after });
    let mut out = vec![
        DriverEvent::Compacting { active: false },
        codex_compaction_notice(details),
    ];
    if running.is_some() && after.is_none() {
        out.push(DriverEvent::ContextUsageUpdated(
            ContextUsageUpdate::Unknown {
                clear_window: false,
            },
        ));
    }
    out
}

fn codex_compaction_notice(details: Option<String>) -> DriverEvent {
    DriverEvent::StructuredNotice {
        level: NoticeLevel::Info,
        kind: NoticeKind::ContextCompacted,
        text: "Context compacted".to_string(),
        details,
        action: None,
    }
}

/// Codex `error` 通知 → 限流重试事件。`codexErrorInfo` 可能是字符串分类，也可能是带
/// `httpStatusCode` 的对象（如 `{"responseStreamDisconnected": {"httpStatusCode": 503}}`）；
/// 重连状态 `Reconnecting... 2/5` 里带次数（orca `parseRetryAttemptRatio`）。Codex 不报重试延迟。
fn codex_retry_event(params: &Value, message: String) -> DriverEvent {
    let err_obj = params.get("error").unwrap_or(params);
    let info = err_obj.get("codexErrorInfo");
    let error_code = info.and_then(Value::as_str);
    let status = info
        .and_then(Value::as_object)
        .and_then(|obj| {
            obj.values()
                .find_map(|v| v.get("httpStatusCode").and_then(Value::as_u64))
        })
        .and_then(|s| u16::try_from(s).ok());
    let ratio = parse_retry_attempt_ratio(&message).or_else(|| {
        err_obj
            .get("additionalDetails")
            .and_then(Value::as_str)
            .and_then(parse_retry_attempt_ratio)
    });
    let attempt = params
        .get("attempt")
        .and_then(Value::as_u64)
        .map(|v| v as u32)
        .or(ratio.map(|r| r.0));
    let max = params
        .get("maxAttempts")
        .and_then(Value::as_u64)
        .map(|v| v as u32)
        .or(ratio.map(|r| r.1));
    DriverEvent::RateLimited {
        server_busy: retry_is_server_busy(status, error_code, &message),
        message,
        retry_attempt: attempt,
        max_attempts: max,
        details: serde_json::to_string_pretty(params).ok(),
        retry_at_ms: None,
    }
}

fn parse_codex_item_event(
    item: &Value,
    completed: bool,
    now_ms: i64,
    tool_started_at: &Mutex<HashMap<String, i64>>,
) -> Vec<DriverEvent> {
    let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
    let item_id = item
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("item")
        .to_string();

    match item_type {
        // 上下文压缩：开始时活动行显示「Compacting context…」，结束留一条分隔行
        "contextCompaction" => {
            if completed {
                vec![
                    DriverEvent::Compacting { active: false },
                    codex_compaction_notice(None),
                ]
            } else {
                vec![DriverEvent::Compacting { active: true }]
            }
        }
        "agentMessage" => {
            let text = item
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if completed {
                // 异步提问（R4#22）：正文照常显示问题，另报一组待答提问给卡片
                let asked = parse_codex_async_questions(item).map(|questions| {
                    DriverEvent::AsyncQuestionsAsked {
                        item_id: item_id.clone(),
                        questions,
                    }
                });
                std::iter::once(DriverEvent::TextReplaced {
                    item_id,
                    markdown: text,
                    finished: true,
                })
                .chain(asked)
                .collect()
            } else if !text.is_empty() {
                vec![DriverEvent::TextDelta {
                    item_id,
                    delta: text,
                }]
            } else {
                Vec::new()
            }
        }
        // 推理时长 = `item/started` 到 `item/completed`（orca `codex-structured-journal-items.ts`：
        // 没记到开头的完成事件不报时长）。app-server 的 reasoning 条目不带 `durationMs`
        "reasoning" => {
            if completed {
                let started = tool_started_at.lock().remove(&item_id);
                let duration_ms = item.get("durationMs").and_then(Value::as_u64).or_else(|| {
                    started.and_then(|s| now_ms.checked_sub(s).map(|d| d.max(0) as u64))
                });
                vec![DriverEvent::ThinkingFinished {
                    item_id,
                    duration_ms,
                }]
            } else {
                tool_started_at.lock().entry(item_id).or_insert(now_ms);
                Vec::new()
            }
        }
        "commandExecution" => {
            let cmd = item
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if !completed {
                tool_started_at.lock().insert(item_id.clone(), now_ms);
                vec![DriverEvent::ToolStarted {
                    item_id,
                    name: "commandExecution".into(),
                    summary: cmd.clone(),
                    input_json: serde_json::to_string_pretty(item).unwrap_or_default(),
                    file_diff: None,
                    started_at_ms: Some(now_ms),
                    parent_tool_use_id: None,
                }]
            } else {
                let output = item
                    .get("aggregatedOutput")
                    .and_then(Value::as_str)
                    .map(String::from);
                let exit_code = item
                    .get("exitCode")
                    .or_else(|| item.get("exit_code"))
                    .and_then(Value::as_i64)
                    .map(|c| c as i32);
                let duration_ms = item
                    .get("durationMs")
                    .or_else(|| item.get("duration_ms"))
                    .and_then(Value::as_u64)
                    .or_else(|| {
                        tool_started_at
                            .lock()
                            .remove(&item_id)
                            .and_then(|s| now_ms.checked_sub(s).map(|d| d.max(0) as u64))
                    });
                let status = map_codex_tool_status(item.get("status").and_then(Value::as_str));
                vec![DriverEvent::ToolCompleted {
                    item_id,
                    output_text: output,
                    file_diff: None,
                    status,
                    exit_code,
                    duration_ms,
                }]
            }
        }
        "fileChange" => {
            let (summary, file_diff) = extract_codex_file_change(item);
            if !completed {
                tool_started_at.lock().insert(item_id.clone(), now_ms);
                vec![DriverEvent::ToolStarted {
                    item_id,
                    name: "fileChange".into(),
                    summary,
                    input_json: serde_json::to_string_pretty(item).unwrap_or_default(),
                    file_diff,
                    started_at_ms: Some(now_ms),
                    parent_tool_use_id: None,
                }]
            } else {
                let duration_ms = item.get("durationMs").and_then(Value::as_u64).or_else(|| {
                    tool_started_at
                        .lock()
                        .remove(&item_id)
                        .and_then(|s| now_ms.checked_sub(s).map(|d| d.max(0) as u64))
                });
                let status = map_codex_tool_status(item.get("status").and_then(Value::as_str));
                vec![DriverEvent::ToolCompleted {
                    item_id,
                    output_text: None,
                    file_diff,
                    status,
                    exit_code: None,
                    duration_ms,
                }]
            }
        }
        "mcpToolCall" | "dynamicToolCall" | "webSearch" => {
            let raw_tool = item
                .get("tool")
                .or_else(|| item.get("name"))
                .and_then(Value::as_str)
                .unwrap_or(item_type);
            let name = if item_type == "mcpToolCall" {
                if let Some(server) = item.get("server").and_then(Value::as_str)
                    && !server.is_empty()
                {
                    format!("mcp__{server}__{raw_tool}")
                } else {
                    raw_tool.to_string()
                }
            } else {
                raw_tool.to_string()
            };
            let summary = item
                .get("query")
                .or_else(|| item.get("url"))
                .and_then(Value::as_str)
                .unwrap_or(&name)
                .to_string();
            if !completed {
                tool_started_at.lock().insert(item_id.clone(), now_ms);
                vec![DriverEvent::ToolStarted {
                    item_id,
                    name,
                    summary,
                    input_json: serde_json::to_string_pretty(item).unwrap_or_default(),
                    file_diff: None,
                    started_at_ms: Some(now_ms),
                    parent_tool_use_id: None,
                }]
            } else {
                let duration_ms = item.get("durationMs").and_then(Value::as_u64).or_else(|| {
                    tool_started_at
                        .lock()
                        .remove(&item_id)
                        .and_then(|s| now_ms.checked_sub(s).map(|d| d.max(0) as u64))
                });
                let status = map_codex_tool_status(item.get("status").and_then(Value::as_str));
                let output = item.get("result").map(|r| {
                    r.as_str()
                        .map(String::from)
                        .unwrap_or_else(|| serde_json::to_string_pretty(r).unwrap_or_default())
                });
                vec![DriverEvent::ToolCompleted {
                    item_id,
                    output_text: output,
                    file_diff: None,
                    status,
                    exit_code: None,
                    duration_ms,
                }]
            }
        }
        // agent 查看本机图片（`view_image` 工具）：归 Read 类，图片路径补报进 meta，折叠的
        // 运行头下直接显示缩略图（orca `nativeChatToolRunViewedImages`）
        "imageView" => {
            let path = item
                .get("path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_string);
            let summary = path
                .clone()
                .unwrap_or_else(|| CODEX_IMAGE_VIEW_TOOL.to_string());
            let mut out = Vec::new();
            let was_started = tool_started_at.lock().contains_key(&item_id);
            if !completed || !was_started {
                if !completed {
                    tool_started_at.lock().insert(item_id.clone(), now_ms);
                }
                out.push(DriverEvent::ToolStarted {
                    item_id: item_id.clone(),
                    name: CODEX_IMAGE_VIEW_TOOL.into(),
                    summary,
                    input_json: serde_json::to_string_pretty(item).unwrap_or_default(),
                    file_diff: None,
                    started_at_ms: Some(now_ms),
                    parent_tool_use_id: None,
                });
            }
            if completed {
                let duration_ms = tool_started_at
                    .lock()
                    .remove(&item_id)
                    .and_then(|s| now_ms.checked_sub(s).map(|d| d.max(0) as u64));
                out.push(DriverEvent::ToolCompleted {
                    item_id: item_id.clone(),
                    output_text: None,
                    file_diff: None,
                    status: map_codex_tool_status(item.get("status").and_then(Value::as_str)),
                    exit_code: None,
                    duration_ms,
                });
            }
            if let Some(meta) = codex_image_view_meta(item) {
                out.push(DriverEvent::ToolMetaUpdated { item_id, meta });
            }
            out
        }
        _ => Vec::new(),
    }
}

/// Codex `imageView` 条目在时间线上的工具名（reducer 把它归 Read 类）。
const CODEX_IMAGE_VIEW_TOOL: &str = "view_image";

/// `imageView` 条目看过的图片路径。
fn codex_image_view_meta(item: &Value) -> Option<ToolCallMeta> {
    let path = item
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|p| !p.is_empty())?;
    Some(ToolCallMeta {
        output_images: vec![path.to_string()],
        ..Default::default()
    })
}

fn map_codex_tool_status(raw: Option<&str>) -> ToolStatus {
    match raw {
        Some("failed") => ToolStatus::Failed,
        Some("declined" | "denied") => ToolStatus::Denied,
        // 回合被打断时还在跑的命令：不是失败，也不是被拒
        Some("interrupted" | "cancelled" | "canceled") => ToolStatus::Interrupted,
        _ => ToolStatus::Completed,
    }
}

fn extract_codex_file_change(item: &Value) -> (String, Option<InlineFileDiff>) {
    let changes = item.get("changes").and_then(Value::as_array);
    let Some(first) = changes.and_then(|c| c.first()) else {
        return ("fileChange".into(), None);
    };
    let path = first
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or("file")
        .to_string();
    let old_path = first
        .get("oldPath")
        .or_else(|| first.get("old_path"))
        .or_else(|| first.get("movePath"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && *s != path)
        .map(String::from);
    let kind_raw = first
        .get("kind")
        .and_then(|k| k.as_str().or_else(|| k.get("type").and_then(Value::as_str)))
        .unwrap_or("");
    let change_kind = if old_path.is_some()
        || matches!(
            kind_raw.to_ascii_lowercase().as_str(),
            "rename" | "renamed" | "move"
        ) {
        DiffChangeKind::Renamed
    } else if matches!(
        kind_raw.to_ascii_lowercase().as_str(),
        "add" | "added" | "create"
    ) {
        DiffChangeKind::Added
    } else if matches!(
        kind_raw.to_ascii_lowercase().as_str(),
        "delete" | "deleted" | "remove"
    ) {
        DiffChangeKind::Deleted
    } else {
        DiffChangeKind::Modified
    };
    let raw_patch = first.get("diff").and_then(Value::as_str).unwrap_or("");
    let patch = normalize_patch_for_diff_viewer(&path, old_path.as_deref(), change_kind, raw_patch);
    let (added, removed) = count_patch_lines(&patch);
    let summary = if changes.map(|c| c.len()).unwrap_or(1) > 1 {
        format!("{path} (+{} 文件)", changes.unwrap().len() - 1)
    } else {
        path.clone()
    };
    (
        summary,
        Some(InlineFileDiff {
            file_path: path,
            old_path,
            change_kind,
            added_lines: added,
            removed_lines: removed,
            preview_patch: patch,
            truncated: false,
        }),
    )
}

pub(crate) fn count_patch_lines(patch: &str) -> (usize, usize) {
    let mut added = 0;
    let mut removed = 0;
    for line in patch.lines() {
        if line.starts_with("+++") || line.starts_with("---") {
            continue;
        }
        if line.starts_with('+') {
            added += 1;
        } else if line.starts_with('-') {
            removed += 1;
        }
    }
    (added, removed)
}

fn parse_codex_history_turns(arr: &[Value]) -> Vec<AgentTurn> {
    let mut out = Vec::new();
    for (idx, turn_val) in arr.iter().enumerate() {
        let turn_id = turn_val
            .get("id")
            .and_then(Value::as_str)
            .map(String::from)
            .unwrap_or_else(|| format!("hist-turn-{}", idx + 1));
        let status = match turn_val.get("status").and_then(Value::as_str) {
            Some("interrupted") => TurnStatus::Interrupted,
            Some("failed") => TurnStatus::Failed,
            Some("inProgress") => TurnStatus::InProgress,
            _ => TurnStatus::Completed,
        };
        let mut items = Vec::new();
        if let Some(raw_items) = turn_val.get("items").and_then(Value::as_array) {
            for raw in raw_items {
                let itype = raw.get("type").and_then(Value::as_str).unwrap_or("");
                let iid = raw
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("item")
                    .to_string();
                match itype {
                    "userMessage" => {
                        let text = raw
                            .get("content")
                            .and_then(Value::as_array)
                            .map(|parts| {
                                parts
                                    .iter()
                                    .filter_map(|p| p.get("text").and_then(Value::as_str))
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            })
                            .unwrap_or_default();
                        if !text.is_empty() {
                            items.push(TimelineItem::UserMessage {
                                id: iid,
                                text,
                                attachments: Vec::new(),
                                reply_to: None,
                            });
                        }
                    }
                    "agentMessage" => {
                        if let Some(text) = raw.get("text").and_then(Value::as_str) {
                            items.push(TimelineItem::AssistantText {
                                id: iid,
                                markdown: text.to_string(),
                                finished: true,
                                parent_tool_use_id: None,
                            });
                        }
                    }
                    "contextCompaction" => {
                        items.push(TimelineItem::SystemNotice {
                            id: iid,
                            level: NoticeLevel::Info,
                            text: "Context compacted".to_string(),
                            notice_kind: NoticeKind::ContextCompacted,
                            details: None,
                            action: None,
                            record: None,
                        });
                    }
                    "commandExecution" => {
                        let cmd = raw
                            .get("command")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let output = raw
                            .get("aggregatedOutput")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        items.push(TimelineItem::ToolCall {
                            id: iid,
                            category: classify_tool_category("commandExecution"),
                            name: "commandExecution".into(),
                            summary: cmd,
                            input_json: String::new(),
                            output_text: output,
                            file_diff: None,
                            status: map_codex_tool_status(
                                raw.get("status").and_then(Value::as_str),
                            ),
                            exit_code: raw
                                .get("exitCode")
                                .and_then(Value::as_i64)
                                .map(|c| c as i32),
                            duration_ms: raw.get("durationMs").and_then(Value::as_u64),
                            started_at_ms: None,
                            parent_tool_use_id: None,
                            meta: Default::default(),
                        });
                    }
                    "fileChange" => {
                        let (summary, file_diff) = extract_codex_file_change(raw);
                        items.push(TimelineItem::ToolCall {
                            id: iid,
                            category: classify_tool_category("fileChange"),
                            name: "fileChange".into(),
                            summary,
                            input_json: String::new(),
                            output_text: String::new(),
                            file_diff,
                            status: map_codex_tool_status(
                                raw.get("status").and_then(Value::as_str),
                            ),
                            exit_code: None,
                            duration_ms: raw.get("durationMs").and_then(Value::as_u64),
                            started_at_ms: None,
                            parent_tool_use_id: None,
                            meta: Default::default(),
                        });
                    }
                    "imageView" => {
                        let path = raw
                            .get("path")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        items.push(TimelineItem::ToolCall {
                            id: iid,
                            category: classify_tool_category(CODEX_IMAGE_VIEW_TOOL),
                            name: CODEX_IMAGE_VIEW_TOOL.into(),
                            summary: if path.is_empty() {
                                CODEX_IMAGE_VIEW_TOOL.into()
                            } else {
                                path
                            },
                            input_json: String::new(),
                            output_text: String::new(),
                            file_diff: None,
                            status: map_codex_tool_status(
                                raw.get("status").and_then(Value::as_str),
                            ),
                            exit_code: None,
                            duration_ms: None,
                            started_at_ms: None,
                            parent_tool_use_id: None,
                            meta: codex_image_view_meta(raw).unwrap_or_default(),
                        });
                    }
                    _ => {}
                }
            }
        }
        out.push(AgentTurn {
            id: turn_id,
            seq: (idx + 1) as u64,
            status,
            started_at_ms: turn_val
                .get("startedAt")
                .and_then(Value::as_i64)
                .map(|s| s * 1000)
                .unwrap_or(0),
            completed_at_ms: turn_val
                .get("completedAt")
                .and_then(Value::as_i64)
                .map(|s| s * 1000),
            items,
            turn_diff: None,
            cost_usd: None,
            cli_anchor: None,
        });
    }
    out
}

/// 审批请求声明的可选决定（orca `codexApprovalOptions`）：只留认得的四种（accept /
/// acceptForSession / decline / cancel），保持声明顺序；没声明或一个都不认得时为空（卡片给四项）。
fn codex_available_decisions(params: &Value) -> Vec<String> {
    const KNOWN: [&str; 4] = ["accept", "acceptForSession", "decline", "cancel"];
    params
        .get("availableDecisions")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .filter(|d| KNOWN.contains(d))
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod sandbox_policy_tests {
    use super::*;

    /// SSH 交互抄送地址按线程经 `config` 的点分键注入；没有地址时不带 `config`。
    #[test]
    fn thread_config_injects_ssh_feed_leaf_only() {
        assert_eq!(codex_thread_config(None), None);
        let feed = "127.0.0.1:1/0123456789abcdef0123456789abcdef";
        assert_eq!(
            codex_thread_config(Some(feed)),
            Some(serde_json::json!({ "shell_environment_policy.set.MINITERM_SSH_FEED": feed }))
        );
    }

    /// R4#22：`delivery: async` 的 agent 消息除了正文，另报一组待答提问；普通消息不报。
    #[test]
    fn async_delivered_agent_message_asks_questions() {
        let started = Mutex::new(HashMap::new());
        let item = serde_json::json!({
            "type": "agentMessage", "id": "m1", "text": "选一个", "delivery": "async",
            "questions": [{ "title": "用哪个？", "options": ["A", "B"] }]
        });
        let events = parse_codex_item_event(&item, true, 0, &started);
        assert!(
            matches!(&events[0], DriverEvent::TextReplaced { markdown, .. } if markdown == "选一个")
        );
        let DriverEvent::AsyncQuestionsAsked { item_id, questions } = &events[1] else {
            panic!("{events:?}");
        };
        assert_eq!(item_id, "m1");
        assert_eq!(questions[0].options, ["A", "B"]);
        let plain = serde_json::json!({ "type": "agentMessage", "id": "m2", "text": "hi" });
        assert_eq!(parse_codex_item_event(&plain, true, 0, &started).len(), 1);
        // 流式中途（未完成）不报提问
        assert!(
            parse_codex_item_event(&item, false, 0, &started)
                .iter()
                .all(|e| !matches!(e, DriverEvent::AsyncQuestionsAsked { .. }))
        );
    }

    /// 命令审批请求声明的 `availableDecisions` 原样（只留认得的、按顺序）进 `ToolApproval`。
    #[test]
    fn command_approval_keeps_declared_decisions() {
        let params = serde_json::json!({
            "threadId": "thr-1",
            "itemId": "item-1",
            "command": ["cargo", "build"],
            "availableDecisions": ["accept", {"acceptWithExecpolicyAmendment": {}}, "decline"]
        });
        let (_, pending) =
            parse_server_request("item/commandExecution/requestApproval", "7", &params).unwrap();
        let PendingInteraction::ToolApproval {
            available_decisions,
            ..
        } = pending
        else {
            panic!("expected a tool approval");
        };
        assert_eq!(available_decisions, vec!["accept", "decline"]);
        let bare = serde_json::json!({ "threadId": "thr-1", "command": "ls" });
        let (_, pending) =
            parse_server_request("item/commandExecution/requestApproval", "8", &bare).unwrap();
        assert!(matches!(
            pending,
            PendingInteraction::ToolApproval { available_decisions, .. } if available_decisions.is_empty()
        ));
    }

    /// 中途切到 Plan：不论线程建立时是什么写入策略，这一回合都必须只读。
    #[test]
    fn plan_is_always_read_only() {
        let write = json!({ "type": "workspaceWrite", "networkAccess": true });
        assert_eq!(
            codex_turn_sandbox_policy(PermissionMode::Plan, Some(&write)),
            json!({ "type": "readOnly" })
        );
        assert_eq!(
            codex_turn_sandbox_policy(PermissionMode::Plan, None),
            json!({ "type": "readOnly" })
        );
    }

    /// 离开 Plan：沿用线程建立时服务端回报的写入策略（保住用户配置的网络 / 可写目录）。
    #[test]
    fn write_modes_keep_the_threads_own_write_policy() {
        let write = json!({
            "type": "workspaceWrite",
            "networkAccess": true,
            "writableRoots": ["D:/extra"],
        });
        for mode in [
            PermissionMode::Manual,
            PermissionMode::AcceptEdits,
            PermissionMode::Auto,
        ] {
            assert_eq!(codex_turn_sandbox_policy(mode, Some(&write)), write);
        }
    }

    /// 以完全访问建立的线程降档之后必须真的进沙箱：服务端回报的 `dangerFullAccess`（以及别的
    /// 不认识的类型）不许沿用。
    #[test]
    fn leaving_full_access_restores_the_sandbox() {
        for stored in ["dangerFullAccess", "externalSandbox", "somethingNew"] {
            let stored = json!({ "type": stored });
            for mode in [
                PermissionMode::Manual,
                PermissionMode::AcceptEdits,
                PermissionMode::Auto,
            ] {
                assert_eq!(
                    codex_turn_sandbox_policy(mode, Some(&stored)),
                    json!({ "type": "workspaceWrite" }),
                    "{mode:?} / {stored}"
                );
            }
        }
        assert_eq!(
            codex_turn_sandbox_policy(PermissionMode::FullAccess, None),
            json!({ "type": "dangerFullAccess" })
        );
    }

    /// 线程是以只读（Plan）建立的、或没拿到策略：恢复写权限时用默认 workspaceWrite。
    #[test]
    fn read_only_or_unknown_thread_falls_back_to_default_write() {
        let ro = json!({ "type": "readOnly" });
        let default_write = json!({ "type": "workspaceWrite" });
        assert_eq!(
            codex_turn_sandbox_policy(PermissionMode::AcceptEdits, Some(&ro)),
            default_write
        );
        assert_eq!(
            codex_turn_sandbox_policy(PermissionMode::Manual, None),
            default_write
        );
    }

    /// 推理条目从 `item/started` 计时到 `item/completed`；只看到完成（历史回放）的不报时长。
    #[test]
    fn reasoning_duration_spans_started_to_completed() {
        let started_at = Mutex::new(HashMap::new());
        let item = json!({ "type": "reasoning", "id": "rs_1", "summary": [] });
        assert!(parse_codex_item_event(&item, false, 1_000, &started_at).is_empty());
        let done = parse_codex_item_event(&item, true, 7_250, &started_at);
        assert!(matches!(
            done.as_slice(),
            [DriverEvent::ThinkingFinished {
                duration_ms: Some(6_250),
                ..
            }]
        ));
        let replayed = parse_codex_item_event(&item, true, 9_000, &started_at);
        assert!(matches!(
            replayed.as_slice(),
            [DriverEvent::ThinkingFinished {
                duration_ms: None,
                ..
            }]
        ));
    }

    /// R1#9：`model/list` 的 `isDefault` 进 `ModelOption::is_default`（模型弹层里默认那一行从不折叠）。
    #[test]
    fn model_list_keeps_is_default() {
        let v = serde_json::json!({
            "data": [
                { "id": "gpt-6.1", "displayName": "GPT-6.1", "isDefault": true },
                { "id": "gpt-5.4", "displayName": "GPT-5.4" }
            ]
        });
        let models = parse_model_list(&v);
        assert!(models[0].is_default);
        assert!(!models[1].is_default);
    }

    #[test]
    fn codex_token_usage_ignores_cumulative_total_and_clears_when_window_missing() {
        let started = Mutex::new(HashMap::new());
        let compactions = Mutex::new(HashMap::new());

        // 没有 last 时，不拿 total 累计消耗当上下文用量
        let (_, evs_no_last) = parse_notification_with_compactions(
            "thread/tokenUsage/updated",
            &json!({
                "threadId": "th-1",
                "tokenUsage": {
                    "total": { "inputTokens": 500_000, "cachedInputTokens": 400_000, "totalTokens": 900_000 },
                    "modelContextWindow": 272_000
                }
            }),
            &started,
            &compactions,
        )
        .unwrap();
        assert!(
            !evs_no_last
                .iter()
                .any(|e| matches!(e, DriverEvent::ContextUsageUpdated(_))),
            "缺 last 时不应把 total 累计当上下文大小: {evs_no_last:?}"
        );

        // last 有效但缺 modelContextWindow 时显式发 Unknown { clear_window: true }
        let (_, evs_no_win) = parse_notification_with_compactions(
            "thread/tokenUsage/updated",
            &json!({
                "threadId": "th-1",
                "tokenUsage": {
                    "total": { "totalTokens": 50_000 },
                    "last": { "totalTokens": 48_000 }
                }
            }),
            &started,
            &compactions,
        )
        .unwrap();
        assert!(evs_no_win.iter().any(|e| matches!(
            e,
            DriverEvent::ContextUsageUpdated(ContextUsageUpdate::Unknown { clear_window: true })
        )));

        // 正常报出 Report
        let (_, evs_ok) = parse_notification_with_compactions(
            "thread/tokenUsage/updated",
            &json!({
                "threadId": "th-1",
                "tokenUsage": {
                    "total": { "totalTokens": 120_000 },
                    "last": { "totalTokens": 80_000 },
                    "modelContextWindow": 272_000
                }
            }),
            &started,
            &compactions,
        )
        .unwrap();
        assert!(evs_ok.iter().any(|e| matches!(
            e,
            DriverEvent::ContextUsageUpdated(ContextUsageUpdate::Report {
                used_tokens: 80_000,
                window_tokens: 272_000,
                percentage: None,
                ..
            })
        )));
    }

    #[test]
    fn codex_compaction_distinguishes_summary_spend_from_post_compaction_report() {
        let started = Mutex::new(HashMap::new());
        let compactions = Mutex::new(HashMap::new());

        // 压缩前读数：80k / 272k，累计 spend = 120k
        let _ = parse_notification_with_compactions(
            "thread/tokenUsage/updated",
            &json!({
                "threadId": "th-1",
                "tokenUsage": {
                    "total": { "totalTokens": 120_000 },
                    "last": { "totalTokens": 80_000 },
                    "modelContextWindow": 272_000
                }
            }),
            &started,
            &compactions,
        );
        // 开始压缩
        let _ = parse_notification_with_compactions(
            "item/started",
            &json!({ "threadId": "th-1", "item": { "type": "contextCompaction", "id": "cmp-1" } }),
            &started,
            &compactions,
        );
        // 压缩总结调用（spend 从 120k → 210k）：不应污染上下文环
        let (_, during_summary) = parse_notification_with_compactions(
            "thread/tokenUsage/updated",
            &json!({
                "threadId": "th-1",
                "tokenUsage": {
                    "total": { "totalTokens": 210_000 },
                    "last": { "totalTokens": 90_000 },
                    "modelContextWindow": 272_000
                }
            }),
            &started,
            &compactions,
        )
        .unwrap_or_else(|| ("th-1".into(), vec![]));
        assert!(
            !during_summary
                .iter()
                .any(|e| matches!(e, DriverEvent::ContextUsageUpdated(_)))
        );

        // 压缩后免费重报（spend 仍是 210k）：更新为 18k / 272k
        let (_, post_report) = parse_notification_with_compactions(
            "thread/tokenUsage/updated",
            &json!({
                "threadId": "th-1",
                "tokenUsage": {
                    "total": { "totalTokens": 210_000 },
                    "last": { "totalTokens": 18_000 },
                    "modelContextWindow": 272_000
                }
            }),
            &started,
            &compactions,
        )
        .unwrap();
        assert!(post_report.iter().any(|e| matches!(
            e,
            DriverEvent::ContextUsageUpdated(ContextUsageUpdate::Report {
                used_tokens: 18_000,
                window_tokens: 272_000,
                ..
            })
        )));

        // 完成压缩：保留新 Report，不发 Unknown，且分隔行带 before=80k / after=18k
        let (_, done) = parse_notification_with_compactions(
            "item/completed",
            &json!({ "threadId": "th-1", "item": { "type": "contextCompaction", "id": "cmp-1" } }),
            &started,
            &compactions,
        )
        .unwrap();
        assert!(!done.iter().any(|e| matches!(
            e,
            DriverEvent::ContextUsageUpdated(ContextUsageUpdate::Unknown { .. })
        )));
        let details = done.iter().find_map(|e| match e {
            DriverEvent::StructuredNotice {
                kind: NoticeKind::ContextCompacted,
                details,
                ..
            } => details.as_deref(),
            _ => None,
        });
        assert_eq!(
            mt_app_core::agent_session::parse_compaction_sizes(details),
            CompactionSizes {
                before: Some(80_000),
                after: Some(18_000),
            }
        );
    }

    #[test]
    fn codex_parses_rate_limits_read_and_sparse_update() {
        let read_resp = json!({
            "rateLimits": {
                "limitId": "codex",
                "limitName": null,
                "primary": { "usedPercent": 42, "windowDurationMins": 300, "resetsAt": 1796972400 },
                "secondary": { "usedPercent": 15, "windowDurationMins": 10080, "resetsAt": 1797166800 },
                "planType": "plus",
                "rateLimitReachedType": null
            },
            "rateLimitsByLimitId": {
                "codex": {
                    "limitId": "codex",
                    "limitName": null,
                    "primary": { "usedPercent": 42, "windowDurationMins": 300, "resetsAt": 1796972400 },
                    "secondary": { "usedPercent": 15, "windowDurationMins": 10080, "resetsAt": 1797166800 },
                    "planType": "plus",
                    "rateLimitReachedType": null
                }
            }
        });
        let mut q = parse_codex_rate_limits_response(&read_resp, 1000).unwrap();
        assert_eq!(q.plan_label.as_deref(), Some("Plus"));
        assert_eq!(q.groups.len(), 1);
        assert_eq!(q.groups[0].windows.len(), 2);
        assert_eq!(q.groups[0].windows[0].label, "5h");
        assert_eq!(q.groups[0].windows[0].used_percent_rounded(), 42);
        assert_eq!(q.groups[0].windows[1].label, "7d");
        assert_eq!(q.groups[0].windows[1].used_percent_rounded(), 15);

        // 稀疏推送（不带 threadId、仅更新 primary）应保留 secondary 与 plan_label
        let notif = json!({
            "rateLimits": {
                "limitId": "codex",
                "primary": { "usedPercent": 68, "windowDurationMins": 300, "resetsAt": 1796972400 },
                "secondary": null,
                "planType": null
            }
        });
        let delta = parse_codex_rate_limits_notification(&notif, 2000).unwrap();
        q.merge_from(delta);
        assert_eq!(q.plan_label.as_deref(), Some("Plus"));
        assert_eq!(q.groups[0].windows.len(), 2);
        assert_eq!(q.groups[0].windows[0].used_percent_rounded(), 68);
        assert_eq!(q.groups[0].windows[1].used_percent_rounded(), 15);

        // Free 账户 30 天单窗口
        let free_resp = json!({
            "rateLimits": {
                "limitId": "codex",
                "primary": { "usedPercent": 1, "windowDurationMins": 43200, "resetsAt": 1799487901 },
                "secondary": null,
                "planType": "free"
            }
        });
        let fq = parse_codex_rate_limits_response(&free_resp, 3000).unwrap();
        assert_eq!(fq.plan_label.as_deref(), Some("Free"));
        assert_eq!(fq.groups[0].windows.len(), 1);
        assert_eq!(fq.groups[0].windows[0].label, "30d");
        assert_eq!(fq.groups[0].windows[0].used_percent_rounded(), 1);
    }
}
