//! Claude Code 原生 `stream-json` 双向控制协议驱动（单会话按需进程）。
//!
//! 实测口径（`claude.exe 2.1.340` Spike）：
//! 1. **必须显式传递 `--permission-prompt-tool stdio`**：不传时 `AskUserQuestion` 不会注册进
//!    `system:init.tools`，且 `can_use_tool` 不会经 stdio 回调；
//! 2. **冷启仅 ~400ms**：`control_request { subtype: "initialize" }` 一次性返回 `commands`（含全部
//!    Skills）、`models`、`account`、`current_permission_mode` 与 `capabilities`；
//! 3. **模式名归一化**：CLI 传 `--permission-mode manual`，`system:init` 回报 `"default"`，双向映射；
//! 4. **中断后优雅退码为 `1`**：`graceful_shutdown` 置位后关闭 `stdin`，`code = 0 | 1` 均视为正常收场；
//! 5. **严禁使用 `--bare`**：否则会跳过 OAuth/Keychain 破坏订阅登录态；必须移除 `MINITERM_PTY_ID`。

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use base64::Engine as _;
use mt_ai::AgentKind;
use mt_app_core::agent_session::{
    AgentErrorInfo, ApprovalDecision, ApprovalDetail, BackgroundTask, BackgroundTaskKind,
    BackgroundTaskState, ClaudeGoalReport, CompactionSizes, ComposerSubmission, DiffChangeKind,
    DriverEvent, EffortOption, InlineFileDiff, InteractionReply, InteractiveQuestion,
    InteractiveQuestionOption, MessageAttachment, ModelOption, NoticeAction, NoticeKind,
    NoticeLevel, PendingInteraction, PermissionMode, PlanStep, PlanStepStatus, QuotaGroup,
    QuotaWindow, QuotaWindowStatus, SkillOption, SlashCommandOption, SubagentMeta,
    SubscriptionQuota, ToolCallMeta, ToolStatus, TurnOutcome, WebSearchResult,
    build_unified_file_patch, claude_window_duration_mins, claude_window_label_with_display_name,
    compaction_details_json, format_effort_label, is_compact_command, parse_claude_goal_report,
    parse_claude_prompt_suggestion, plan_claude_skill_dispatch, retry_fallback_message,
    retry_is_server_busy,
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::process::ChildStdin;
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot};

use super::claude_context::{
    ClaudeContextTracker, ContextReportRequest, ContextTrackerOutput, parse_claude_context_report,
};
use super::transport::{read_jsonl_line, spawn_stdio_process, write_jsonl_line};

const CTRL_TIMEOUT: Duration = Duration::from_secs(20);
/// `get_context_usage` 控制请求超时（对齐 orca `CLAUDE_CONTEXT_USAGE_TIMEOUT_MS = 5_000`）。
const CONTEXT_USAGE_TIMEOUT: Duration = Duration::from_secs(5);
/// 打开它 CLI 才报 `system/session_state_changed`（orca 同名常量；2.1.340 实测 running → idle）。
const CLAUDE_SESSION_STATE_EVENTS_ENV: &str = "CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS";

/// [`ClaudeSessionProcess::turn_open`]：没有开着的回合。
const TURN_IDLE: u8 = 0;
/// 用户消息已写出，CLI 还没报 `running`。
const TURN_SENT: u8 = 1;
/// CLI 已报 `running`：之后的 idle 才算这一回合的结束。
const TURN_RUNNING: u8 = 2;

/// 单个正在运行的 `claude` 会话进程。
pub struct ClaudeSessionProcess {
    stdin: Arc<AsyncMutex<Option<ChildStdin>>>,
    req_seq: AtomicU64,
    pending_ctrl: Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value>>>>>,
    /// 挂起的 `can_use_tool`（回发 `allow` 时原始 `input` 必须原样或追加 `answers` 附在 `updatedInput` 里）。
    pending_tool_inputs: Arc<Mutex<HashMap<String, PendingToolUse>>>,
    graceful: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    /// 本回合发过 `interrupt`：之后报错的工具结果与 `error_during_execution` 收尾都算「中断」
    /// 而不是「失败」。CLI 给被停掉的工具回的是普通 `is_error` 结果，单看结果分不出来。
    interrupt_requested: AtomicBool,
    /// 发出过用户消息、还没等到主线 `result` 的回合（[`TURN_IDLE`] / [`TURN_SENT`] / [`TURN_RUNNING`]）。
    /// CLI 确认在跑（`session_state_changed: running`）之后又报 idle 而回合还开着，说明这一回合没有
    /// `result` 就结束了（orca：idle 是权威的回合结束），以 idle 收尾。只认确认在跑之后的 idle：
    /// 上一回合 `result` 与 `idle` 之间刚好发出的下一条，不能被那条迟到的 idle 关掉。
    turn_open: AtomicU8,
    /// 本回合是用户发的 `/compact`：压缩失败直接报（自动压缩的失败只在回合随后失败时才报）。
    compact_command: AtomicBool,
    /// 以完全访问启动（带了 `--dangerously-skip-permissions`）：只有这样的进程中途才切得进
    /// `bypassPermissions`，别的进程 Claude 回「session was not launched with --dangerously-skip-permissions」。
    launched_full_access: bool,
    /// initialize 时开了提示建议（R1#42）：只有这样的进程才需要、也才认 `set_prompt_suggestions_paused`。
    prompt_suggestions: bool,
    /// 上次告诉这个进程的暂停态（orca `ClaudePromptSuggestionPause.paused`；新进程不暂停）。异步锁
    /// 顺带把几次同步串起来，见 [`Self::sync_prompt_suggestions_paused`]。
    suggestions_paused: AsyncMutex<bool>,
    /// 上下文窗口用量状态机（主线估算、模型切换防污染、`get_context_usage` 竞态锁、自动压缩窗口覆盖）。
    context: Arc<Mutex<ClaudeContextTracker>>,
    /// 向 manager 发送事件的通道（供 `set_model` 与异步 `get_context_usage` 回写事件）。
    event_tx: mpsc::UnboundedSender<DriverEvent>,
    /// 握手回报的订阅档位（如 `"Claude Max"`），附在额度快照上供 tooltip 展示。
    plan_label: Mutex<Option<String>>,
    /// 已收到过实时 `rate_limit_event`：避免较慢返回的初始 `get_usage` 覆盖更新的实时额度。
    saw_rate_limit_event: AtomicBool,
}

/// 权限相关的启动参数，口径照 orca `claudeStructuredPermissionOptions`
/// （`src/main/claude/structured/launch/claude-structured-permission-options.ts:25-35`）：
/// - 完全访问：只加 `--dangerously-skip-permissions`（不带 `--permission-mode`，CLI 以 bypass 启动）；
/// - 其余档：只传 `--permission-mode <mode>`。
///
/// **不再无条件加 `--allow-dangerously-skip-permissions`**：B4 为了「中途能切到完全访问」给每个
/// Claude 进程都开了这道口子，等于任何档位的进程都能被一条 `set_permission_mode` 提成免审批；
/// orca 从不传它（`claude-structured-launch-args.ts:20-21` 把它列为宿主独占参数、用户也加不进来）。
/// 中途切完全访问的处理见 `AgentSessionManager::set_permission_mode`。
/// 运行中切权限要依次写给进程的档位（最后一个被接受的生效），照 orca
/// `claudePermissionModeLadder`（`src/main/claude/structured/permissions/claude-permission-mode-ladder.ts:93-114`）：
/// 切完全访问而进程不是以完全访问启动的 —— Claude 必然拒绝 `bypassPermissions`
/// （「session was not launched with --dangerously-skip-permissions」），就按
/// 「请求审批 → 代我审批」依次退（代我审批被拒就停在请求审批）；用户选的完全访问照记在会话上，
/// 下次启动进程时带上 `--dangerously-skip-permissions`。其余情况直接写目标档。
pub(crate) fn claude_permission_ladder(
    requested: PermissionMode,
    launched_full_access: bool,
) -> Vec<PermissionMode> {
    if requested == PermissionMode::FullAccess && !launched_full_access {
        vec![PermissionMode::Manual, PermissionMode::Auto]
    } else {
        vec![requested]
    }
}

/// initialize 握手请求。开了提示建议时带 `promptSuggestions: true`（R1#42，SDK 的同名选项）：
/// 不认识这个字段的旧 CLI 照常握手、只是不出建议，比 `--prompt-suggestions` 启动参数稳妥
/// （旧 CLI 遇到不认识的参数直接退出）。
pub(crate) fn claude_initialize_request(prompt_suggestions: bool) -> Value {
    if prompt_suggestions {
        json!({ "subtype": "initialize", "promptSuggestions": true })
    } else {
        json!({ "subtype": "initialize" })
    }
}

pub(crate) fn claude_permission_args(mode: PermissionMode) -> Vec<String> {
    if mode == PermissionMode::FullAccess {
        vec!["--dangerously-skip-permissions".to_string()]
    } else {
        vec![
            "--permission-mode".to_string(),
            mode.as_claude_cli_arg().to_string(),
        ]
    }
}

pub struct ClaudeInitResult {
    pub process: Arc<ClaudeSessionProcess>,
    pub models: Vec<ModelOption>,
    pub commands: Vec<SlashCommandOption>,
    pub skills: Vec<SkillOption>,
    pub permission_mode: Option<PermissionMode>,
}

impl ClaudeSessionProcess {
    /// `resume_at`：只续到这条 assistant transcript 条目为止（`--resume-session-at`，需配合
    /// `--resume`；「回到此处」用，总是同时 `--fork-session`，原会话不被改写）。
    /// `ssh_feed`：本会话的 SSH 交互抄送地址（见 `crate::ssh_activity`），有就注入进程环境。
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn_and_initialize(
        binary_override: Option<&Path>,
        cwd: &Path,
        resume_session_id: Option<&str>,
        fork_session: bool,
        resume_at: Option<&str>,
        model: Option<&str>,
        effort: Option<&str>,
        permission_mode: PermissionMode,
        prompt_suggestions: bool,
        ssh_feed: Option<&str>,
        tx: mpsc::UnboundedSender<DriverEvent>,
    ) -> Result<ClaudeInitResult> {
        let mut args = vec![
            "--print".to_string(),
            "--output-format".to_string(),
            "stream-json".to_string(),
            "--input-format".to_string(),
            "stream-json".to_string(),
            "--verbose".to_string(),
            "--include-partial-messages".to_string(),
            "--replay-user-messages".to_string(),
        ];
        args.extend(claude_permission_args(permission_mode));
        args.extend([
            "--permission-prompt-tool".to_string(),
            "stdio".to_string(),
            "--forward-subagent-text".to_string(),
        ]);
        args.extend(claude_resume_args(
            resume_session_id,
            fork_session,
            resume_at,
        ));
        if let Some(m) = model.filter(|s| !s.is_empty()) {
            args.push("--model".to_string());
            args.push(m.to_string());
        }
        if let Some(ef) = effort.filter(|s| !s.is_empty()) {
            args.push("--effort".to_string());
            args.push(ef.to_string());
        }

        // 让 CLI 报 `system/session_state_changed`（running / idle / requires_action）：idle 是权威的
        // 回合结束，`result` 缺席时靠它收尾（orca `CLAUDE_SESSION_STATE_EVENTS_ENV`）
        let mut env = vec![(CLAUDE_SESSION_STATE_EVENTS_ENV, "1")];
        if let Some(feed) = ssh_feed {
            env.push((crate::ssh_activity::feed_env_name(), feed));
        }
        let transport = spawn_stdio_process("claude", &args, cwd, binary_override, &env)?;

        let stdin = Arc::new(AsyncMutex::new(Some(transport.stdin)));
        let pending_ctrl: Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value>>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let pending_tool_inputs: Arc<Mutex<HashMap<String, PendingToolUse>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let graceful = Arc::new(AtomicBool::new(false));
        let alive = Arc::new(AtomicBool::new(true));

        let mut initial_context = ClaudeContextTracker::with_cwd(Some(cwd.to_path_buf()));
        if let Some(m) = model.filter(|s| !s.is_empty()) {
            initial_context.on_launch_model(m);
        }

        let proc_arc = Arc::new(Self {
            stdin,
            req_seq: AtomicU64::new(1),
            pending_ctrl: Arc::clone(&pending_ctrl),
            pending_tool_inputs: Arc::clone(&pending_tool_inputs),
            graceful: Arc::clone(&graceful),
            alive: Arc::clone(&alive),
            interrupt_requested: AtomicBool::new(false),
            turn_open: AtomicU8::new(TURN_IDLE),
            compact_command: AtomicBool::new(false),
            launched_full_access: permission_mode == PermissionMode::FullAccess,
            prompt_suggestions,
            suggestions_paused: AsyncMutex::new(false),
            context: Arc::new(Mutex::new(initial_context)),
            event_tx: tx.clone(),
            plan_label: Mutex::new(None),
            saw_rate_limit_event: AtomicBool::new(false),
        });

        // 后台 stdout 读取循环
        let mut reader = transport.stdout;
        let mut child = transport.child;
        let reader_proc = Arc::clone(&proc_arc);
        let event_tx = tx.clone();
        tokio::spawn(async move {
            let mut line_buf = Vec::with_capacity(8192);
            let mut stream_state = ClaudeStreamParser::default();

            loop {
                match read_jsonl_line(&mut reader, &mut line_buf).await {
                    Ok(Some(line)) => {
                        if line.trim().is_empty() {
                            continue;
                        }
                        match serde_json::from_str::<Value>(&line) {
                            Ok(val) => {
                                reader_proc.handle_inbound(val, &mut stream_state, &event_tx);
                            }
                            Err(err) => {
                                tracing::debug!(
                                    target: "mt_service::claude",
                                    error = %err,
                                    raw = %line.chars().take(160).collect::<String>(),
                                    "忽略非 JSON stdout 行"
                                );
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(err) => {
                        tracing::warn!(target: "mt_service::claude", error = %err, "读取 claude stdout 失败");
                        break;
                    }
                }
            }

            reader_proc.alive.store(false, Ordering::SeqCst);
            let exit_code = child.wait_or_kill(Duration::from_secs(2)).await;
            let stderr_tail = child.stderr_tail(8);
            // Spike 实测：Claude 在中断回合后优雅关 stdin 会以 code=1 正常退出，不能误报崩溃
            let is_graceful = reader_proc.graceful.load(Ordering::SeqCst);

            let drained: Vec<_> = reader_proc.pending_ctrl.lock().drain().collect();
            for (_, tx) in drained {
                let _ = tx.send(Err(anyhow!("claude 进程已关闭")));
            }
            reader_proc.pending_tool_inputs.lock().clear();

            let _ = event_tx.send(DriverEvent::ProcessExited {
                graceful: is_graceful,
                exit_code,
                stderr_tail,
            });
        });

        // 发起 control_request initialize 握手
        let init_val = proc_arc
            .send_control(claude_initialize_request(prompt_suggestions))
            .await
            .context("claude stream-json initialize 失败")?;

        let models = parse_claude_models(&init_val);
        let commands = parse_claude_commands(&init_val);
        let init_mode = init_val
            .get("current_permission_mode")
            .and_then(Value::as_str)
            .map(PermissionMode::from_claude_wire);
        let plan_label = init_val
            .get("account")
            .and_then(|a| a.get("subscriptionType"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        *proc_arc.plan_label.lock() = plan_label.clone();

        // 若 CLI 声明支持 `get_usage_detached_v1`，后台异步查一次当前订阅额度（不阻塞握手，
        // 也不覆盖之后到达的实时 `rate_limit_event`）。
        let supports_get_usage = init_val
            .get("capabilities")
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                arr.iter()
                    .any(|v| v.as_str() == Some("get_usage_detached_v1"))
            });
        if supports_get_usage {
            let quota_proc = Arc::clone(&proc_arc);
            let quota_tx = tx.clone();
            tokio::spawn(async move {
                match quota_proc
                    .send_control_with_timeout(
                        json!({ "subtype": "get_usage" }),
                        Duration::from_secs(10),
                    )
                    .await
                {
                    Ok(usage_val) => {
                        if quota_proc.saw_rate_limit_event.load(Ordering::Acquire) {
                            return;
                        }
                        let now_ms = chrono::Utc::now().timestamp_millis();
                        if let Some(quota) =
                            parse_claude_get_usage_quota(&usage_val, plan_label, now_ms)
                        {
                            let _ = quota_tx.send(DriverEvent::SubscriptionQuotaUpdated(quota));
                        }
                    }
                    Err(err) => {
                        tracing::debug!(
                            target: "mt_service::claude",
                            error = %err,
                            "初始 get_usage 订阅额度拉取未成（忽略）"
                        );
                    }
                }
            });
        }

        let scan_cwd = cwd.to_path_buf();
        let skills = tokio::task::spawn_blocking(move || {
            mt_ai::skills::discover_skills(&scan_cwd, Some(AgentKind::Claude))
                .iter()
                .map(SkillOption::from_discovered)
                .collect()
        })
        .await
        .unwrap_or_default();

        Ok(ClaudeInitResult {
            process: proc_arc,
            models,
            commands,
            skills,
            permission_mode: init_mode,
        })
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    async fn send_raw(&self, payload: &Value) -> Result<()> {
        let mut guard = self.stdin.lock().await;
        let stdin = guard
            .as_mut()
            .ok_or_else(|| anyhow!("claude stdin 已关闭"))?;
        write_jsonl_line(stdin, payload).await
    }

    async fn send_control(&self, request: Value) -> Result<Value> {
        self.send_control_with_timeout(request, CTRL_TIMEOUT).await
    }

    async fn send_control_with_timeout(&self, request: Value, timeout: Duration) -> Result<Value> {
        let req_id = format!("mt_{}", self.req_seq.fetch_add(1, Ordering::Relaxed));
        let (tx, rx) = oneshot::channel();
        self.pending_ctrl.lock().insert(req_id.clone(), tx);

        let frame = json!({
            "type": "control_request",
            "request_id": req_id,
            "request": request,
        });
        if let Err(err) = self.send_raw(&frame).await {
            self.pending_ctrl.lock().remove(&req_id);
            return Err(err);
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(anyhow!("claude control_request 通道关闭")),
            Err(_) => {
                self.pending_ctrl.lock().remove(&req_id);
                Err(anyhow!("claude control_request 超时"))
            }
        }
    }

    /// 请求 CLI 返回 `/context` 分类明细与权威占用（`detail: "summary"`，5s 超时；老 CLI 不支持时静默忽略）。
    async fn fetch_context_usage(&self) -> Result<Value> {
        self.send_control_with_timeout(
            json!({
                "subtype": "get_context_usage",
                "detail": "summary",
            }),
            CONTEXT_USAGE_TIMEOUT,
        )
        .await
    }

    /// 推送上下文状态机产出的事件；若需要拉取权威报告则异步发起 `get_context_usage`。
    fn emit_context_output(
        self: &Arc<Self>,
        out: ContextTrackerOutput,
        tx: &mpsc::UnboundedSender<DriverEvent>,
    ) {
        for update in out.updates {
            let _ = tx.send(DriverEvent::ContextUsageUpdated(update));
        }
        if let Some(req) = out.request_report {
            self.spawn_context_report_request(req, tx.clone());
        }
    }

    fn spawn_context_report_request(
        self: &Arc<Self>,
        req: ContextReportRequest,
        tx: mpsc::UnboundedSender<DriverEvent>,
    ) {
        if !self.is_alive() {
            return;
        }
        let proc_arc = Arc::clone(self);
        tokio::spawn(async move {
            match proc_arc.fetch_context_usage().await {
                Ok(val) => {
                    let Some(report) = parse_claude_context_report(&val) else {
                        tracing::debug!(
                            target: "mt_service::claude",
                            "get_context_usage 返回体未包含有效上下文报告"
                        );
                        return;
                    };
                    let updates = proc_arc.context.lock().on_report(report, req);
                    for update in updates {
                        let _ = tx.send(DriverEvent::ContextUsageUpdated(update));
                    }
                }
                Err(err) => {
                    tracing::debug!(
                        target: "mt_service::claude",
                        error = %err,
                        "get_context_usage 未成（旧 CLI 不支持或已关闭）"
                    );
                }
            }
        });
    }

    pub async fn send_user_message(
        &self,
        submission: &ComposerSubmission,
        skills: &[SkillOption],
    ) -> Result<()> {
        let content = build_claude_user_content(submission, skills);
        // 停止中发的消息进排队、不会走到这里，所以新消息一定属于新回合（或正常插话）
        self.interrupt_requested.store(false, Ordering::SeqCst);
        // 先记下「回合开着」再写：CLI 回得再快，running / idle 也不会抢在标记之前到。插话（回合
        // 已开着）不动它
        let was_open = self
            .turn_open
            .compare_exchange(TURN_IDLE, TURN_SENT, Ordering::SeqCst, Ordering::SeqCst)
            .is_err();
        if !was_open {
            self.compact_command
                .store(is_compact_command(&submission.text), Ordering::SeqCst);
        }
        let res = self
            .send_raw(&json!({
                "type": "user",
                "message": {
                    "role": "user",
                    "content": content,
                }
            }))
            .await;
        if res.is_err() && !was_open {
            // 没写进去：CLI 不会为它开回合，也就不会有 result / idle 来关它
            self.turn_open.store(TURN_IDLE, Ordering::SeqCst);
            self.compact_command.store(false, Ordering::SeqCst);
        }
        res
    }

    /// 按「要不要建议」同步暂停态（`set_prompt_suggestions_paused`，orca
    /// `syncClaudePromptSuggestionPause`）：只给有人在看的会话生成。启动时没开建议的进程不用管；
    /// 跟上次告诉它的一样就不发；被拒 / 丢了不重试，暂停态按已告知的记（同 orca）。不认识这个
    /// 请求的旧 CLI 回错，忽略。
    ///
    /// `wanted` 在拿到串行锁之后才求值：几次同步排着队时（读者进进出出），每一次都按那一刻的
    /// 最新状态比对，最后落定的一定是最新的。只等请求写进 stdin、不等答复（orca 也是发了不管）：
    /// 连接时在第一条消息之前调，不为它多等一个来回，写入顺序就是生效顺序。
    pub async fn sync_prompt_suggestions_paused(&self, wanted: impl FnOnce() -> bool) {
        if !self.prompt_suggestions {
            return;
        }
        let mut told = self.suggestions_paused.lock().await;
        let paused = !wanted();
        if *told == paused {
            return;
        }
        *told = paused;
        if let Err(err) = self
            .send_control_detached(json!({
                "subtype": "set_prompt_suggestions_paused",
                "paused": paused,
            }))
            .await
        {
            tracing::debug!(target: "mt_service::claude", error = %err, "暂停 / 恢复提示建议未成");
        }
    }

    /// 发一条 control_request、不等答复：写进 stdin 就返回，答复（或超时）在后台收掉、只记日志。
    async fn send_control_detached(&self, request: Value) -> Result<()> {
        let req_id = format!("mt_{}", self.req_seq.fetch_add(1, Ordering::Relaxed));
        let (tx, rx) = oneshot::channel();
        self.pending_ctrl.lock().insert(req_id.clone(), tx);
        let frame = json!({
            "type": "control_request",
            "request_id": req_id,
            "request": request,
        });
        if let Err(err) = self.send_raw(&frame).await {
            self.pending_ctrl.lock().remove(&req_id);
            return Err(err);
        }
        let pending = Arc::clone(&self.pending_ctrl);
        tokio::spawn(async move {
            let outcome = match tokio::time::timeout(CTRL_TIMEOUT, rx).await {
                Ok(Ok(res)) => res.map(|_| ()),
                Ok(Err(_)) => Err(anyhow!("claude control_request 通道关闭")),
                Err(_) => {
                    pending.lock().remove(&req_id);
                    Err(anyhow!("claude control_request 超时"))
                }
            };
            if let Err(err) = outcome {
                tracing::debug!(target: "mt_service::claude", error = %err, "control_request 未成");
            }
        });
        Ok(())
    }

    /// 这个进程是不是以完全访问启动的（只有这样才切得进 `bypassPermissions`）。
    pub fn launched_full_access(&self) -> bool {
        self.launched_full_access
    }

    pub async fn set_permission_mode(&self, mode: PermissionMode) -> Result<()> {
        let _ = self
            .send_control(json!({
                "subtype": "set_permission_mode",
                "mode": mode.as_claude_cli_arg(),
            }))
            .await?;
        Ok(())
    }

    /// 运行中实时切换 Claude 模型（实测 `claude.exe` `control_request { subtype: "set_model" }` 返回解析后的模型名）。
    pub async fn set_model(self: &Arc<Self>, model: &str) -> Result<Option<String>> {
        let res = self
            .send_control(json!({
                "subtype": "set_model",
                "model": model,
            }))
            .await?;
        let resolved = res.get("model").and_then(Value::as_str).map(String::from);
        let applied = resolved.as_deref().unwrap_or(model);
        let out = self.context.lock().on_model_switched(applied);
        self.emit_context_output(out, &self.event_tx);
        Ok(resolved)
    }

    /// 运行中实时切换 Claude 推理强度（经 `apply_flag_settings` 下发 `effortLevel`）。
    pub async fn set_effort(&self, effort: &str) -> Result<()> {
        let _ = self
            .send_control(json!({
                "subtype": "apply_flag_settings",
                "settings": { "effortLevel": effort },
            }))
            .await?;
        Ok(())
    }

    /// 停掉一个子代理 / 后台任务（orca `stopTask`：`control_request { subtype: "stop_task", task_id }`）。
    /// 结果随之后的 `task_notification(status=killed|stopped)` 回来。
    pub async fn stop_task(&self, task_id: &str) -> Result<()> {
        let _ = self
            .send_control(json!({ "subtype": "stop_task", "task_id": task_id }))
            .await?;
        Ok(())
    }

    pub async fn interrupt(&self) -> Result<()> {
        self.interrupt_requested.store(true, Ordering::SeqCst);
        let _ = self.send_control(json!({ "subtype": "interrupt" })).await?;
        Ok(())
    }

    pub async fn reply_interaction(&self, reply: &InteractionReply) -> Result<bool> {
        match reply {
            InteractionReply::Approval {
                request_id,
                decision,
            } => {
                let PendingToolUse {
                    tool_name,
                    input: orig_input,
                    suggestions,
                } = self
                    .pending_tool_inputs
                    .lock()
                    .remove(request_id)
                    .unwrap_or_default();

                let mut denied = false;
                let resp_body = match decision {
                    ApprovalDecision::AllowOnce => json!({
                        "behavior": "allow",
                        "updatedInput": orig_input,
                    }),
                    ApprovalDecision::AllowForSession => {
                        let mut body = json!({
                            "behavior": "allow",
                            "updatedInput": orig_input,
                        });
                        if let Some(rules) = session_scoped_permissions(&tool_name, &suggestions) {
                            body["updatedPermissions"] = rules;
                        }
                        body
                    }
                    // 界面已不再产生这一项（建议并进 AllowForSession），留着兼容旧调用；
                    // 同样只按会话范围回传，不写 settings 文件
                    ApprovalDecision::AllowWithSuggestion { payload_json } => {
                        let parsed: Vec<Value> = serde_json::from_str::<Value>(payload_json)
                            .ok()
                            .into_iter()
                            .collect();
                        let mut body = json!({
                            "behavior": "allow",
                            "updatedInput": orig_input,
                        });
                        if let Some(rules) = session_scoped_permissions(&tool_name, &parsed) {
                            body["updatedPermissions"] = rules;
                        }
                        body
                    }
                    ApprovalDecision::Deny { reason } => {
                        denied = true;
                        json!({
                            "behavior": "deny",
                            "message": claude_deny_message(&tool_name, reason.as_deref()),
                        })
                    }
                    ApprovalDecision::CancelTurn => {
                        denied = true;
                        json!({
                            "behavior": "deny",
                            "message": "User cancelled turn",
                            "interrupt": true,
                        })
                    }
                };

                self.send_raw(&json!({
                    "type": "control_response",
                    "response": {
                        "subtype": "success",
                        "request_id": request_id,
                        "response": resp_body,
                    }
                }))
                .await?;
                Ok(denied)
            }
            InteractionReply::QuestionAnswers {
                request_id,
                answers,
            } => {
                let mut orig_input = self
                    .pending_tool_inputs
                    .lock()
                    .remove(request_id)
                    .map(|p| p.input)
                    .unwrap_or_else(|| json!({}));
                if let Some(obj) = orig_input.as_object_mut() {
                    obj.insert("answers".into(), json!(answers));
                }
                self.send_raw(&json!({
                    "type": "control_response",
                    "response": {
                        "subtype": "success",
                        "request_id": request_id,
                        "response": {
                            "behavior": "allow",
                            "updatedInput": orig_input,
                        }
                    }
                }))
                .await?;
                Ok(false)
            }
        }
    }

    pub async fn shutdown(&self) {
        self.graceful.store(true, Ordering::SeqCst);
        let mut guard = self.stdin.lock().await;
        let _ = guard.take();
    }

    fn handle_inbound(
        self: &Arc<Self>,
        msg: Value,
        stream_state: &mut ClaudeStreamParser,
        tx: &mpsc::UnboundedSender<DriverEvent>,
    ) {
        let mtype = msg.get("type").and_then(Value::as_str).unwrap_or("");
        match mtype {
            "control_response" => {
                let resp = msg.get("response").unwrap_or(&Value::Null);
                if let Some(rid) = resp.get("request_id").and_then(Value::as_str)
                    && let Some(waiter) = self.pending_ctrl.lock().remove(rid)
                {
                    if resp.get("subtype").and_then(Value::as_str) == Some("error") {
                        let err_msg = resp
                            .get("error")
                            .and_then(Value::as_str)
                            .unwrap_or("control_request error");
                        let _ = waiter.send(Err(anyhow!("{err_msg}")));
                    } else {
                        let _ =
                            waiter.send(Ok(resp.get("response").cloned().unwrap_or(Value::Null)));
                    }
                }
            }
            "control_request" => {
                let req_id = msg
                    .get("request_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let req = msg.get("request").unwrap_or(&Value::Null);
                if req.get("subtype").and_then(Value::as_str) == Some("can_use_tool") {
                    let tool_name = req
                        .get("tool_name")
                        .and_then(Value::as_str)
                        .unwrap_or("Tool")
                        .to_string();
                    let input = req.get("input").cloned().unwrap_or_else(|| json!({}));
                    let suggestions = req
                        .get("permission_suggestions")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    self.pending_tool_inputs.lock().insert(
                        req_id.clone(),
                        PendingToolUse {
                            tool_name: tool_name.clone(),
                            input: input.clone(),
                            suggestions,
                        },
                    );
                    let interaction = build_claude_interaction(&req_id, &tool_name, req, &input);
                    let _ = tx.send(DriverEvent::InteractionRequested(interaction));
                }
            }
            // 回合结束（`result` 之后）猜的下一句：不进回合 / 上下文 / 活动逻辑
            "prompt_suggestion" => {
                if let Some(suggestion) = parse_claude_prompt_suggestion(&msg) {
                    let _ = tx.send(DriverEvent::PromptSuggestion(suggestion));
                }
            }
            "conversation_reset" => {
                if msg.get("parent_tool_use_id").is_none() {
                    let out = self.context.lock().on_conversation_reset();
                    self.emit_context_output(out, tx);
                }
            }
            "system" => {
                let sub = msg.get("subtype").and_then(Value::as_str).unwrap_or("");
                // 子代理任务帧（task_started / task_progress / task_notification）带实时用量，
                // 按 tool_use_id 并到对应的 Task 调用上；帧本身照旧走下面的分支
                for ev in stream_state.on_task_frame(&msg) {
                    let _ = tx.send(ev);
                }
                match sub {
                    "init" => {
                        let sid = msg
                            .get("session_id")
                            .and_then(Value::as_str)
                            .map(String::from);
                        let model = msg.get("model").and_then(Value::as_str).map(String::from);
                        let cli_ver = msg.get("claude_code_version").and_then(Value::as_str);
                        if msg.get("parent_tool_use_id").is_none() {
                            self.context.lock().on_init(model.as_deref(), cli_ver);
                        }
                        let mode = msg
                            .get("permissionMode")
                            .and_then(Value::as_str)
                            .map(PermissionMode::from_claude_wire);
                        let _ = tx.send(DriverEvent::Initialized {
                            cli_session_id: sid,
                            model,
                            effort: None,
                            permission_mode: mode,
                            models: Vec::new(),
                            efforts: Vec::new(),
                            commands: Vec::new(),
                            skills: Vec::new(),
                        });
                        // 主线 init 报的会话目录：中途进了 worktree 而那次工具结果没认出来时，
                        // 下一回合的 init 在这里对账（同一目录归约器不动）
                        if is_root_frame(&msg)
                            && let Some(cwd) = msg
                                .get("cwd")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|c| !c.is_empty())
                        {
                            let _ = tx.send(DriverEvent::WorkingDirectoryChanged {
                                cwd: std::path::PathBuf::from(cwd),
                            });
                        }
                    }
                    "status" => {
                        if let Some(mode_raw) = msg.get("permissionMode").and_then(Value::as_str) {
                            let _ = tx.send(DriverEvent::ModeChanged(
                                PermissionMode::from_claude_wire(mode_raw),
                            ));
                        }
                        // 主线 `status: "compacting"` 开始压缩，`status: null` / 其它值收尾；子代理有
                        // 自己的上下文、自己压缩，不能点亮 / 熄灭主线的活动行（orca 只认主线帧）
                        if is_root_frame(&msg)
                            && let Some(status) = msg.get("status")
                        {
                            let _ = tx.send(DriverEvent::Compacting {
                                active: status.as_str() == Some("compacting"),
                            });
                            stream_state.observe_compaction_result(&msg);
                        }
                    }
                    "session_state_changed" if is_root_frame(&msg) => {
                        match msg.get("state").and_then(Value::as_str) {
                            Some("running") => {
                                let _ = self.turn_open.compare_exchange(
                                    TURN_SENT,
                                    TURN_RUNNING,
                                    Ordering::SeqCst,
                                    Ordering::SeqCst,
                                );
                            }
                            Some("idle") => self.settle_on_idle(stream_state, tx),
                            // `requires_action`（等审批 / 提问）：回合照旧开着
                            _ => {}
                        }
                    }
                    "thinking_tokens" => {
                        if let Some(tokens) = msg.get("estimated_tokens").and_then(Value::as_u64) {
                            let tid = stream_state.current_thinking_id();
                            let _ = tx.send(DriverEvent::ThinkingTokens {
                                item_id: tid,
                                estimated_tokens: tokens,
                            });
                        }
                    }
                    "compacting" => {
                        if is_root_frame(&msg) {
                            let _ = tx.send(DriverEvent::Compacting { active: true });
                        }
                    }
                    "compact_boundary" | "context_compacted" => {
                        // 压缩收尾：活动行退出「Compacting context…」，时间线留一条居中分隔行，
                        // 并立即重置上下文用量且请求压缩后的权威报告。子代理的压缩不替换主线历史
                        // （orca `journalClaudeCompaction`），主线时间线上不画
                        if is_root_frame(&msg) {
                            stream_state.held_compaction_failure = None;
                            let _ = tx.send(DriverEvent::Compacting { active: false });
                            let _ = tx.send(claude_compaction_notice(&msg));
                            let out = self.context.lock().on_compact_boundary();
                            self.emit_context_output(out, tx);
                        }
                    }
                    "clear" | "context_cleared" | "session_cleared" => {
                        if msg.get("parent_tool_use_id").is_none() {
                            let out = self.context.lock().on_conversation_reset();
                            self.emit_context_output(out, tx);
                        }
                        let _ = tx.send(DriverEvent::StructuredNotice {
                            level: NoticeLevel::Info,
                            kind: NoticeKind::ContextCleared,
                            text: "Context cleared".to_string(),
                            details: None,
                            action: None,
                        });
                    }
                    "retry" | "rate_limit" | "api_retry" => {
                        let _ = tx.send(claude_retry_event(
                            &msg,
                            chrono::Utc::now().timestamp_millis(),
                        ));
                    }
                    other => {
                        // D6：核查非 result 的 system 分支，避免丢弃告警/错误提示
                        if let Some(text) = msg
                            .get("message")
                            .or_else(|| msg.get("error"))
                            .and_then(Value::as_str)
                            .filter(|s| !s.trim().is_empty())
                        {
                            let level = if other.contains("err") || other.contains("fail") {
                                NoticeLevel::Error
                            } else if other.contains("warn") {
                                NoticeLevel::Warning
                            } else {
                                NoticeLevel::Info
                            };
                            let kind = if other.contains("compact") && level == NoticeLevel::Error {
                                NoticeKind::CompactFailed
                            } else {
                                NoticeKind::Generic
                            };
                            let _ = tx.send(DriverEvent::StructuredNotice {
                                level,
                                kind,
                                text: text.to_string(),
                                details: serde_json::to_string_pretty(&msg).ok(),
                                action: (level == NoticeLevel::Error)
                                    .then_some(NoticeAction::Retry),
                            });
                        }
                    }
                }
            }
            "rate_limit_event" => {
                // 提取实时订阅额度（5h / 7d 等）供输入框下方展示
                let now_ms = chrono::Utc::now().timestamp_millis();
                if let Some(quota) =
                    parse_claude_rate_limit_quota(&msg, self.plan_label.lock().clone(), now_ms)
                {
                    self.saw_rate_limit_event.store(true, Ordering::Release);
                    let _ = tx.send(DriverEvent::SubscriptionQuotaUpdated(quota));
                }
                // CLI 每回合都报一次额度快照，`allowed` 只是「额度正常」，不是限流
                if let Some(notice) = rate_limit_notice(&msg) {
                    let _ = tx.send(notice);
                }
            }
            "error" => {
                let err_text = msg
                    .get("error")
                    .and_then(|e| {
                        e.get("message")
                            .and_then(Value::as_str)
                            .or_else(|| e.as_str())
                    })
                    .or_else(|| msg.get("message").and_then(Value::as_str))
                    .unwrap_or("Claude Code error")
                    .to_string();
                let lower = err_text.to_ascii_lowercase();
                if lower.contains("not logged in")
                    || lower.contains("unauthorized")
                    || lower.contains("authentication")
                {
                    let _ = tx.send(DriverEvent::AuthExpired { message: err_text });
                } else {
                    let _ = tx.send(DriverEvent::StructuredNotice {
                        level: NoticeLevel::Error,
                        kind: NoticeKind::Generic,
                        text: err_text,
                        details: serde_json::to_string_pretty(&msg).ok(),
                        action: Some(NoticeAction::Retry),
                    });
                }
            }
            "stream_event" => {
                let parent_id = msg
                    .get("parent_tool_use_id")
                    .and_then(Value::as_str)
                    .map(String::from);
                if let Some(ev) = msg.get("event") {
                    for drv_ev in stream_state.on_stream_event(ev, parent_id.as_deref()) {
                        let _ = tx.send(drv_ev);
                    }
                }
            }
            "assistant" => {
                let parent_id = msg
                    .get("parent_tool_use_id")
                    .and_then(Value::as_str)
                    .map(String::from);
                // `/goal` 的合成回复（「Goal set: …」等）：只更新目标，不进时间线（orca 同样藏起
                // 目标行，目标看输入框上方的横幅）
                if parent_id.is_none()
                    && let Some(report) = claude_goal_report(&msg)
                {
                    let _ = tx.send(DriverEvent::ClaudeGoalReported {
                        objective: match report {
                            ClaudeGoalReport::Set(objective) => Some(objective),
                            ClaudeGoalReport::Cleared => None,
                        },
                        now_ms: chrono::Utc::now().timestamp_millis(),
                    });
                    return;
                }
                if parent_id.is_none()
                    && let Some(uuid) = msg
                        .get("uuid")
                        .and_then(Value::as_str)
                        .filter(|u| !u.is_empty())
                {
                    stream_state.last_main_assistant_uuid = Some(uuid.to_string());
                }
                // 单次主线 API 调用的 usage = 这一刻的上下文估算；子代理那份是子代理自己的上下文，
                // 不能拿来覆盖主线
                if parent_id.is_none() {
                    let response_model = msg
                        .get("message")
                        .and_then(|m| m.get("model"))
                        .and_then(Value::as_str);
                    if let Some(usage) = msg.get("message").and_then(|m| m.get("usage")) {
                        let input_tokens = usage.get("input_tokens").and_then(Value::as_u64);
                        let output_tokens = usage.get("output_tokens").and_then(Value::as_u64);
                        let cache_read =
                            usage.get("cache_read_input_tokens").and_then(Value::as_u64);
                        let cache_create = usage
                            .get("cache_creation_input_tokens")
                            .and_then(Value::as_u64);
                        let ctx_used = input_tokens.unwrap_or(0)
                            + cache_read.unwrap_or(0)
                            + cache_create.unwrap_or(0);
                        if ctx_used > 0 {
                            let out = self
                                .context
                                .lock()
                                .on_assistant_response(response_model, ctx_used);
                            self.emit_context_output(out, tx);
                        }
                        if ctx_used > 0 || output_tokens.is_some() {
                            let _ = tx.send(DriverEvent::UsageUpdated {
                                input_tokens,
                                output_tokens,
                                cache_read_tokens: cache_read,
                                turn_cost_usd: None,
                                total_cost_usd: None,
                                context_used_tokens: None,
                                context_window_tokens: None,
                            });
                        }
                    }
                }
                if let Some(blocks) = msg
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(Value::as_array)
                {
                    for drv_ev in stream_state.on_assistant_blocks(blocks, parent_id.as_deref()) {
                        let _ = tx.send(drv_ev);
                    }
                }
            }
            "user" => {
                let now_ms = chrono::Utc::now().timestamp_millis();
                // CLI 注入的「Stop hook feedback:」（目标检查或别的 Stop hook）
                if let Some(text) = claude_stop_hook_feedback(&msg) {
                    let _ = tx.send(DriverEvent::StopHookFeedback { text });
                    return;
                }
                if let Some(content) = msg.get("message").and_then(|m| m.get("content"))
                    && let Some(blocks) = content.as_array()
                {
                    // 顶层 `tool_use_result` 是整条消息一份：只有一个 tool_result 时才能确定归属
                    let result_count = blocks
                        .iter()
                        .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
                        .count();
                    let tool_use_result = msg.get("tool_use_result").filter(|_| result_count == 1);
                    let root = is_root_frame(&msg);
                    for b in blocks {
                        if b.get("type").and_then(Value::as_str) == Some("tool_result") {
                            if let Some(tid) = b.get("tool_use_id").and_then(Value::as_str) {
                                let interrupted = self.interrupt_requested.load(Ordering::SeqCst);
                                let tool_name =
                                    stream_state.tool_info.get(tid).map(|i| i.name.clone());
                                for ev in stream_state.on_tool_result(
                                    tid,
                                    b,
                                    tool_use_result,
                                    interrupted,
                                    now_ms,
                                ) {
                                    let _ = tx.send(ev);
                                }
                                // 主线进 / 出 worktree：会话 cwd 跟着走（子代理带 `cwd` 起在别处
                                // 不算，那是它自己的目录）
                                if root
                                    && let Some(cwd) = tool_name.as_deref().and_then(|name| {
                                        claude_worktree_switch_cwd(
                                            name,
                                            b.get("is_error")
                                                .and_then(Value::as_bool)
                                                .unwrap_or(false),
                                            tool_use_result,
                                        )
                                    })
                                {
                                    let _ = tx.send(DriverEvent::WorkingDirectoryChanged { cwd });
                                }
                            }
                        } else if b.get("type").and_then(Value::as_str) == Some("text")
                            && let Some(t) = b.get("text").and_then(Value::as_str)
                            // 2.1.340 写的是 `[Request interrupted by user for tool use]`
                            && t.contains("[Request interrupted by user")
                        {
                            stream_state.saw_user_interrupt = true;
                        }
                    }
                }
            }
            "result" => {
                let now_ms = chrono::Utc::now().timestamp_millis();
                let is_err = msg
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let result_text = msg
                    .get("result")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let cost_usd = msg.get("total_cost_usd").and_then(Value::as_f64);

                // 回合到此收尾：停止请求一并消费掉，别带到下一回合
                let stop_requested = self.interrupt_requested.swap(false, Ordering::SeqCst);
                let interrupted = stream_state.saw_user_interrupt || stop_requested;
                let (outcome, error) = if interrupted {
                    (TurnOutcome::Interrupted, None)
                } else if is_err {
                    let auth_required = result_text.contains("Not logged in")
                        || result_text.contains("/login")
                        || result_text.contains("authentication");
                    (
                        TurnOutcome::Failed,
                        Some(AgentErrorInfo {
                            code: if auth_required {
                                "unauthorized".into()
                            } else {
                                msg.get("subtype")
                                    .and_then(Value::as_str)
                                    .unwrap_or("error")
                                    .to_string()
                            },
                            message: if result_text.is_empty() {
                                "Claude Code 回合执行失败".into()
                            } else {
                                result_text
                            },
                            auth_required,
                        }),
                    )
                } else {
                    (TurnOutcome::Completed, None)
                };

                if msg.get("parent_tool_use_id").is_none() {
                    let out = self.context.lock().on_result(&msg);
                    self.emit_context_output(out, tx);
                }

                if let Some(usage) = msg.get("usage") {
                    // `result.usage` 是整个回合所有 API 调用的累计（实测：多轮工具调用后缓存读取
                    // 累到 1.0M），只当本回合 token 统计，不当上下文大小
                    let input_tokens = usage.get("input_tokens").and_then(Value::as_u64);
                    let output_tokens = usage.get("output_tokens").and_then(Value::as_u64);
                    let cache_read_tokens =
                        usage.get("cache_read_input_tokens").and_then(Value::as_u64);
                    let _ = tx.send(DriverEvent::UsageUpdated {
                        input_tokens,
                        output_tokens,
                        cache_read_tokens,
                        turn_cost_usd: cost_usd,
                        total_cost_usd: cost_usd,
                        context_used_tokens: None,
                        context_window_tokens: None,
                    });
                } else if cost_usd.is_some() {
                    let _ = tx.send(DriverEvent::UsageUpdated {
                        input_tokens: None,
                        output_tokens: None,
                        cache_read_tokens: None,
                        turn_cost_usd: cost_usd,
                        total_cost_usd: cost_usd,
                        context_used_tokens: None,
                        context_window_tokens: None,
                    });
                }

                self.turn_open.store(TURN_IDLE, Ordering::SeqCst);
                self.finish_turn(stream_state, tx, outcome, error, cost_usd, now_ms);
            }
            _ => {}
        }
    }

    /// 主线 `session_state_changed: idle`：CLI 说它空下来了。压缩不管有没有收尾帧都到此为止；
    /// 回合发出后一直没等到 `result`（如停止 / 压缩被打断后 CLI 直接回到空闲）就以 idle 收尾，
    /// 不让界面一直停在「执行中 / 压缩中 / 停止中」（orca `claudeSessionStateEndsTurn`：idle 只说
    /// 回合结束了，不说结局——停过就算中断，否则算完成）。正常回合 `result` 先到、已把回合关了，
    /// 这里只清压缩态。
    fn settle_on_idle(
        &self,
        stream_state: &mut ClaudeStreamParser,
        tx: &mpsc::UnboundedSender<DriverEvent>,
    ) {
        let _ = tx.send(DriverEvent::Compacting { active: false });
        if self
            .turn_open
            .compare_exchange(TURN_RUNNING, TURN_IDLE, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let stop_requested = self.interrupt_requested.swap(false, Ordering::SeqCst);
        let outcome = if stream_state.saw_user_interrupt || stop_requested {
            TurnOutcome::Interrupted
        } else {
            TurnOutcome::Completed
        };
        tracing::info!(
            target: "mt_service::claude",
            ?outcome,
            "回合没有 result 就回到空闲，以 session_state_changed: idle 收尾"
        );
        self.finish_turn(
            stream_state,
            tx,
            outcome,
            None,
            None,
            chrono::Utc::now().timestamp_millis(),
        );
    }

    /// 回合收尾（`result` 或 idle）：报扣着的压缩失败、落截断锚点、清本回合的流状态，再发
    /// `TurnCompleted`。
    fn finish_turn(
        &self,
        stream_state: &mut ClaudeStreamParser,
        tx: &mpsc::UnboundedSender<DriverEvent>,
        outcome: TurnOutcome,
        error: Option<AgentErrorInfo>,
        cost_usd: Option<f64>,
        now_ms: i64,
    ) {
        let compact_command = self.compact_command.swap(false, Ordering::SeqCst);
        if let Some(notice) =
            stream_state.take_compaction_failure_notice(compact_command, outcome, error.is_some())
        {
            let _ = tx.send(notice);
        }
        // 先把本回合的截断锚点落到回合上，再收尾（「回到此处」靠它 `--resume-session-at`）
        if let Some(anchor) = stream_state.last_main_assistant_uuid.take() {
            let _ = tx.send(DriverEvent::TurnAnchor { anchor });
        }
        stream_state.reset_for_next_turn();
        let _ = tx.send(DriverEvent::TurnCompleted {
            outcome,
            error,
            cost_usd,
            now_ms,
        });
    }
}

/// 主线帧：没有 `parent_tool_use_id` 或为 `null`（子代理的帧带着所属 Task 调用的 id；orca
/// `isRootClaudeFrame`）。
fn is_root_frame(msg: &Value) -> bool {
    msg.get("parent_tool_use_id").is_none_or(Value::is_null)
}

/// `EnterWorktree` / `ExitWorktree` 成功后主线会话到了哪个目录（2.1.340 的结构化结果：进 →
/// `worktreePath`；出 → `restoredCwd`，即落回的目录，原目录没了时是兜底目录）。别的工具、失败、
/// 字段缺失 → `None`（下一回合的 `system/init` 还会再对一次账）。
fn claude_worktree_switch_cwd(
    tool_name: &str,
    is_err: bool,
    tool_use_result: Option<&Value>,
) -> Option<std::path::PathBuf> {
    if is_err {
        return None;
    }
    let keys: &[&str] = if tool_name.eq_ignore_ascii_case("EnterWorktree") {
        &["worktreePath", "worktree_path"]
    } else if tool_name.eq_ignore_ascii_case("ExitWorktree") {
        &["restoredCwd", "originalCwd"]
    } else {
        return None;
    };
    let result = tool_use_result?;
    keys.iter()
        .find_map(|k| result.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
}

/// 主线 `<synthetic>` assistant 消息里的 `/goal` 报告（orca `claude-thread-goal.ts`
/// `syntheticReplyText` + `goalReport`）。
fn claude_goal_report(msg: &Value) -> Option<ClaudeGoalReport> {
    let reply = msg.get("message")?;
    if reply.get("model").and_then(Value::as_str) != Some("<synthetic>") {
        return None;
    }
    let text: String = reply
        .get("content")?
        .as_array()?
        .iter()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|b| b.get("text").and_then(Value::as_str))
        .collect();
    parse_claude_goal_report(&text)
}

/// 主线、只有一段文字、以「Stop hook feedback:」开头的用户消息（orca
/// `claudeEnvelopeStopHookFeedbackRow`）。
fn claude_stop_hook_feedback(msg: &Value) -> Option<String> {
    if msg.get("parent_tool_use_id").is_some_and(|p| !p.is_null()) {
        return None;
    }
    let content = msg.get("message")?.get("content")?;
    let text = match content {
        Value::String(s) => s.as_str(),
        Value::Array(blocks) if blocks.len() == 1 => {
            let block = &blocks[0];
            if block.get("type").and_then(Value::as_str) != Some("text") {
                return None;
            }
            block.get("text")?.as_str()?
        }
        _ => return None,
    };
    text.starts_with("Stop hook feedback:")
        .then(|| text.to_string())
}

/// 一条挂起的 `can_use_tool`：回包要用到的原始请求部分。
#[derive(Debug, Default)]
struct PendingToolUse {
    tool_name: String,
    input: Value,
    /// CLI 给的 `permission_suggestions` 原样留着，「Allow for this session」时用。
    suggestions: Vec<Value>,
}

/// 「Allow for this session」的 `updatedPermissions`（orca `claude-structured-prompt-replies.ts`
/// `sessionScopedPermission`）：Claude 建议的规则可能落 `localSettings` / `userSettings`，
/// 这里一律改成 `session`，只在本会话生效、绝不写进 settings 文件。计划审批与没有建议时不带。
fn session_scoped_permissions(tool_name: &str, suggestions: &[Value]) -> Option<Value> {
    if tool_name == "ExitPlanMode" || suggestions.is_empty() {
        return None;
    }
    let rules: Vec<Value> = suggestions
        .iter()
        .map(|s| {
            let mut rule = s.clone();
            if let Some(obj) = rule.as_object_mut() {
                obj.insert("destination".into(), Value::String("session".into()));
            }
            rule
        })
        .collect();
    Some(Value::Array(rules))
}

/// 拒绝审批时回给 Claude 的 `deny.message`。Claude 的 `can_use_tool` 回包本身就能带话，
/// 理由随拒绝一起送达（不必像 Codex / agy 那样另发一条消息）；措辞对齐 orca
/// `claude-structured-prompt-replies.ts`：计划审批（ExitPlanMode）被拒 = 「接着规划」。
fn claude_deny_message(tool_name: &str, reason: Option<&str>) -> String {
    let plan = tool_name == "ExitPlanMode";
    match reason.map(str::trim).filter(|r| !r.is_empty()) {
        Some(feedback) if plan => {
            format!("The user asked you to keep planning and said:\n{feedback}")
        }
        Some(feedback) => format!("The user denied this action and said:\n{feedback}"),
        None if plan => {
            "The user asked you to keep planning. Revise the plan and call ExitPlanMode again."
                .to_string()
        }
        None => "User denied this action.".to_string(),
    }
}

/// 工具结果 → 工具状态。用户按了停止之后报错的结果是被停掉的，不是工具自己失败。
fn claude_tool_result_status(is_error: bool, interrupt_requested: bool) -> ToolStatus {
    match (is_error, interrupt_requested) {
        (false, _) => ToolStatus::Completed,
        (true, true) => ToolStatus::Interrupted,
        (true, false) => ToolStatus::Failed,
    }
}

/// 续接相关的启动参数。`resume_at` 只在有 `--resume` 时生效，且总是带上 `--fork-session`：
/// 截断式续接不能改写原会话的 transcript。
fn claude_resume_args(
    resume_session_id: Option<&str>,
    fork_session: bool,
    resume_at: Option<&str>,
) -> Vec<String> {
    let Some(sid) = resume_session_id.filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    let resume_at = resume_at.filter(|s| !s.is_empty());
    let mut args = vec!["--resume".to_string(), sid.to_string()];
    if fork_session || resume_at.is_some() {
        args.push("--fork-session".to_string());
    }
    if let Some(at) = resume_at {
        args.push("--resume-session-at".to_string());
        args.push(at.to_string());
    }
    args
}

/// 一条内容流（主线，或某个子代理）里的内容块序号与文本 / 思考条目 id 对账。
///
/// 主线与子代理的输出交错到达（`--forward-subagent-text`），块序号各自从 0 数起：共用一份
/// 对账表会把子代理的正文续进主回复（或反过来），所以每条流各记各的。
#[derive(Default)]
struct StreamLane {
    /// 子代理流归属的 Task 调用 id；主线为 `None`。
    parent: Option<String>,
    /// 本回合内第几条 API 消息（`message_start` 递增）：下一条消息的块序号会从 0 重来，
    /// 不带它的话会撞上一条消息的文本 id，把两段正文续成一段。
    message_seq: u64,
    active_blocks: HashMap<usize, (String, String)>, // index -> (block_type, item_id)
    last_text_id: Option<String>,
    last_thinking_id: Option<String>,
    /// 本回合已收尾的思考块数：下一块换新 id，不续进上一块。
    finished_thinking: u64,
    /// 当前思考块流式收到过增量：整块到达时不再补全文。
    thinking_streamed: bool,
    /// 当前思考块第一次被看到（`content_block_start` / 首个增量）的时刻。只有流式看到过开头的
    /// 块才有时长（orca `claude-streamed-thinking.ts`：only streaming gives us an observed end time）。
    thinking_started_ms: Option<i64>,
    /// 当前思考块在 `content_block_stop` 时量出的时长；随后那条整块 assistant 帧沿用它。
    thinking_duration_ms: Option<u64>,
    /// 非流式整段正文的兜底 id 计数。
    final_text_seq: u64,
}

impl StreamLane {
    fn for_parent(parent: &str) -> Self {
        Self {
            parent: Some(parent.to_string()),
            ..Self::default()
        }
    }

    fn id_prefix(&self) -> String {
        match &self.parent {
            None => "claude-".to_string(),
            Some(p) => format!("claude-sub-{p}-"),
        }
    }

    fn text_id(&self, turn_seq: u64, idx: usize) -> String {
        let prefix = self.id_prefix();
        if self.message_seq == 0 {
            format!("{prefix}text-{turn_seq}-{idx}")
        } else {
            format!("{prefix}text-{turn_seq}-m{}-{idx}", self.message_seq)
        }
    }

    fn current_thinking_id(&mut self, turn_seq: u64) -> String {
        if let Some(id) = &self.last_thinking_id {
            return id.clone();
        }
        let prefix = self.id_prefix();
        let id = if self.finished_thinking == 0 {
            format!("{prefix}think-{turn_seq}")
        } else {
            format!("{prefix}think-{turn_seq}-{}", self.finished_thinking)
        };
        self.last_thinking_id = Some(id.clone());
        self.thinking_streamed = false;
        id
    }

    fn finish_thinking(&mut self) {
        if self.last_thinking_id.take().is_some() {
            self.finished_thinking += 1;
        }
        self.thinking_streamed = false;
        self.thinking_started_ms = None;
        self.thinking_duration_ms = None;
    }

    /// 流式看到思考块开头（重复调用不改起点）。
    fn note_thinking_start(&mut self, now_ms: i64) {
        self.thinking_started_ms.get_or_insert(now_ms);
    }

    /// 思考块到此结束的时长：`content_block_stop` 量过就用那次的，否则按流式起点算到现在；
    /// 没流式看到开头的（子代理整块到达、历史回放）不报时长。
    fn thinking_duration(&self, now_ms: i64) -> Option<u64> {
        self.thinking_duration_ms.or_else(|| {
            self.thinking_started_ms
                .map(|start| now_ms.saturating_sub(start).max(0) as u64)
        })
    }

    /// 子代理流的正文 / 思考事件包一层归属；主线原样返回。
    fn attribute(&self, ev: DriverEvent) -> DriverEvent {
        match &self.parent {
            None => ev,
            Some(parent) => DriverEvent::SubagentContent {
                parent_tool_use_id: parent.clone(),
                event: Box::new(ev),
            },
        }
    }
}

/// 跟踪单个 Claude 回合内的 `stream_event` 内容块序号与文本/思考 ID 对账。
///
/// 会话记录（JSONL）里的消息与 stream-json 是同一套内容块，读记录那一路
/// （[`super::subagent_transcript`]）也用它。
#[derive(Default)]
pub(super) struct ClaudeStreamParser {
    turn_seq: u64,
    /// 主线的对账表。
    main: StreamLane,
    /// 子代理各自的对账表（键是 Task 调用 id）。
    subagents: HashMap<String, StreamLane>,
    tool_started_at: HashMap<String, i64>,
    /// 工具 id → 名称与 Read 的目标路径：tool_result 到达时据此补报看过的图片 / 搜索结果 /
    /// 子代理用量（结果里只有 tool_use_id）。结果到了就摘掉；不随回合清，后台子代理的结果
    /// 可能落在之后的回合。
    tool_info: HashMap<String, ClaudeToolInfo>,
    saw_user_interrupt: bool,
    /// 主线压缩报了失败（`status` 帧 `compact_result: "failed"`）的原因，扣到回合收尾再定报不报：
    /// CLI 自己放弃的压缩（`too_few_groups`）或被停掉的压缩也报 failed，之后照常跑下去
    /// （orca `holdClaudeAutoCompactionFailure`）。之后压缩成功就作废。
    held_compaction_failure: Option<String>,
    /// 本回合最后一条主线（非子代理）assistant transcript 条目的 `uuid`。
    last_main_assistant_uuid: Option<String>,
    /// 跨回合保留：已发起、还没收到 `task_notification` 的后台子代理（Task / Agent 调用 id）。
    /// 调用本身立刻回「Async agent launched」，真正的回答、状态与耗时随通知才到。
    background_agents: HashSet<String>,
    /// 跨回合保留：后台任务（命令 / 监视器 / 工作流）的 `task_id` → 种类（见
    /// [`Self::background_task_update`]）。
    background_tasks: HashMap<String, BackgroundTaskKind>,
    /// 跨回合保留：`TaskCreate` / `TaskUpdate` 维护的任务清单（CLI 的清单是整个会话一份）。
    tasks: ClaudeTaskList,
    /// 钉住的时钟（毫秒）：读记录时是那一行自己的时间戳，单测里是定值；`None` 走系统时间。
    pub(super) clock_ms: Option<i64>,
}

impl ClaudeStreamParser {
    /// 主线当前思考条目 id（`system/thinking_tokens` 只针对主线）。
    fn current_thinking_id(&mut self) -> String {
        self.main.current_thinking_id(self.turn_seq)
    }

    fn now_ms(&self) -> i64 {
        self.clock_ms
            .unwrap_or_else(|| chrono::Utc::now().timestamp_millis())
    }

    fn lane_mut(&mut self, parent_tool_use_id: Option<&str>) -> &mut StreamLane {
        match parent_tool_use_id {
            None => &mut self.main,
            Some(p) => self
                .subagents
                .entry(p.to_string())
                .or_insert_with(|| StreamLane::for_parent(p)),
        }
    }

    fn record_tool_start(&mut self, id: &str, now_ms: i64) -> i64 {
        *self.tool_started_at.entry(id.to_string()).or_insert(now_ms)
    }

    /// 记下工具名（流式 `content_block_start` 只有名字，整条 assistant 消息才带 input）。
    fn record_tool_info(&mut self, id: &str, name: &str, input: Option<&Value>) {
        let info = self
            .tool_info
            .entry(id.to_string())
            .or_insert_with(|| ClaudeToolInfo {
                name: name.to_string(),
                read_path: None,
            });
        if let Some(path) = input
            .filter(|_| name.eq_ignore_ascii_case("Read"))
            .and_then(|i| i.get("file_path"))
            .and_then(Value::as_str)
            .filter(|p| !p.trim().is_empty())
        {
            info.read_path = Some(path.to_string());
        }
    }

    /// 某工具的结果到了：按工具名从结果块（与同条消息顶层的 `tool_use_result`）里抽附加数据。
    fn take_tool_result_meta(
        &mut self,
        id: &str,
        block: &Value,
        tool_use_result: Option<&Value>,
    ) -> Option<ToolCallMeta> {
        let info = self.tool_info.remove(id)?;
        claude_tool_result_meta(&info, block, tool_use_result)
    }

    fn finish_tool_duration(&mut self, id: &str, now_ms: i64) -> Option<u64> {
        let start = self.tool_started_at.remove(id)?;
        now_ms.checked_sub(start).map(|d| d.max(0) as u64)
    }

    /// 任务清单的当前全量（`TaskCreate` / `TaskUpdate` 每变一次报一次）。
    fn task_plan_event(&self) -> DriverEvent {
        DriverEvent::PlanUpdated {
            item_id: format!("claude-plan-{}", self.turn_seq),
            steps: self.tasks.steps(),
        }
    }

    /// 一个工具结果到了：把它化成要发的事件（结果、补报、任务清单、后台子代理）。
    ///
    /// 后台子代理（`run_in_background`）的调用立刻回「Async agent launched」，那只是发起回执：
    /// 行保持运行中、不记 179ms 这类发起耗时，也不显示回执正文；真正的回答、状态与耗时随之后的
    /// `task_notification` 并回这一行（见 [`Self::on_task_notification`]）。
    pub(super) fn on_tool_result(
        &mut self,
        tool_use_id: &str,
        block: &Value,
        tool_use_result: Option<&Value>,
        interrupted: bool,
        now_ms: i64,
    ) -> Vec<DriverEvent> {
        let mut out = Vec::new();
        let is_err = block
            .get("is_error")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let text = extract_tool_result_text(block.get("content"));
        let duration_ms = self.finish_tool_duration(tool_use_id, now_ms);
        let tool_name = self.tool_info.get(tool_use_id).map(|i| i.name.clone());
        if tool_name
            .as_deref()
            .is_some_and(|n| n.eq_ignore_ascii_case("TaskCreate"))
            && self
                .tasks
                .on_create_result(tool_use_id, is_err, &text, tool_use_result)
        {
            out.push(self.task_plan_event());
        }
        // `task_started(is_backgrounded)` 先到时已经记下了；回执正文 / `tool_use_result` 也认
        let async_launch = !is_err
            && tool_name.as_deref().is_some_and(is_claude_subagent_tool)
            && (self.background_agents.contains(tool_use_id)
                || is_claude_async_agent_launch(&text, tool_use_result));
        if async_launch {
            self.background_agents.insert(tool_use_id.to_string());
            // 先标后台，回合收尾时这一行才不会被跟着结算
            out.push(DriverEvent::ToolMetaUpdated {
                item_id: tool_use_id.to_string(),
                meta: ToolCallMeta {
                    subagent: SubagentMeta {
                        background: true,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            });
            out.push(DriverEvent::ToolCompleted {
                item_id: tool_use_id.to_string(),
                output_text: None,
                file_diff: None,
                status: ToolStatus::Running,
                exit_code: None,
                duration_ms: None,
            });
        } else {
            let exit_code = extract_claude_exit_code(block, &text, is_err);
            out.push(DriverEvent::ToolCompleted {
                item_id: tool_use_id.to_string(),
                output_text: Some(text),
                file_diff: None,
                status: claude_tool_result_status(is_err, interrupted),
                exit_code,
                duration_ms,
            });
        }
        if let Some(meta) = self.take_tool_result_meta(tool_use_id, block, tool_use_result) {
            out.push(DriverEvent::ToolMetaUpdated {
                item_id: tool_use_id.to_string(),
                meta,
            });
        }
        out
    }

    /// 子代理任务帧（`system` / `task_started|task_progress|task_notification|task_updated`）：
    /// 实时用量按 `tool_use_id` 并到对应的 Task 调用上；`task_started(is_backgrounded)` 记下后台
    /// 子代理，`task_notification` 把后台子代理的回答与耗时并回那一行。
    fn on_task_frame(&mut self, msg: &Value) -> Vec<DriverEvent> {
        let mut out = Vec::new();
        if let Some(task) = self.background_task_update(msg) {
            out.push(DriverEvent::BackgroundTaskUpdated(task));
            return out;
        }
        if let Some((item_id, meta)) = claude_task_frame_meta(msg) {
            if meta.subagent.background {
                self.background_agents.insert(item_id.clone());
            }
            out.push(DriverEvent::ToolMetaUpdated { item_id, meta });
        }
        if msg.get("subtype").and_then(Value::as_str) == Some("task_notification")
            && let Some(done) = self.on_task_notification(msg)
        {
            out.push(done);
        }
        out
    }

    /// 后台任务（命令 / 监视器 / 工作流，R4#43）的任务帧：`task_started` 带非子代理类的
    /// `task_type` 时记下它的 `task_id`，之后的 `task_notification` / `task_updated` 只带
    /// `task_id`，凭这张表认出是它。不是后台任务的帧返回 `None`，照子代理帧处理。
    fn background_task_update(&mut self, msg: &Value) -> Option<BackgroundTask> {
        let sub = msg.get("subtype").and_then(Value::as_str)?;
        let task_id = non_blank_str(msg.get("task_id"))?;
        let now_ms = self.now_ms();
        let description = non_blank_str(msg.get("description")).unwrap_or_default();
        match sub {
            "task_started" => {
                let kind = BackgroundTaskKind::from_claude_task_type(
                    msg.get("task_type").and_then(Value::as_str)?,
                )?;
                self.background_tasks.insert(task_id.clone(), kind);
                Some(BackgroundTask {
                    task_id,
                    kind,
                    description,
                    tool_use_id: non_blank_str(msg.get("tool_use_id")),
                    state: BackgroundTaskState::Running,
                    started_at_ms: now_ms,
                    ended_at_ms: None,
                    summary: None,
                })
            }
            "task_progress" | "task_notification" | "task_updated" => {
                let kind = *self.background_tasks.get(&task_id)?;
                let status = msg
                    .get("status")
                    .or_else(|| msg.get("patch").and_then(|p| p.get("status")))
                    .and_then(Value::as_str)
                    .map(BackgroundTaskState::from_claude_status)
                    .unwrap_or(BackgroundTaskState::Running);
                // 进度帧的 description 是「正在做什么」，不覆盖任务说明
                let description = if sub == "task_progress" {
                    String::new()
                } else {
                    description
                };
                Some(BackgroundTask {
                    task_id,
                    kind,
                    description,
                    tool_use_id: None,
                    state: status,
                    started_at_ms: now_ms,
                    ended_at_ms: (!status.is_running()).then_some(now_ms),
                    summary: non_blank_str(msg.get("summary")),
                })
            }
            _ => None,
        }
    }

    /// `system/task_notification`：后台子代理跑完（或失败 / 被停）。`summary` 就是它的最终回答，
    /// `usage.duration_ms` 是整趟耗时，一并回到发起它的那一行。前台子代理的通知不归这里管
    /// （它的回答随 tool_result 到）。
    pub(super) fn on_task_notification(&mut self, msg: &Value) -> Option<DriverEvent> {
        let tool_use_id = non_blank_str(msg.get("tool_use_id"))?;
        if !self.background_agents.remove(&tool_use_id) {
            return None;
        }
        let status = match msg.get("status").and_then(Value::as_str) {
            Some("failed" | "error") => ToolStatus::Failed,
            Some("killed" | "stopped" | "cancelled" | "canceled" | "interrupted") => {
                ToolStatus::Interrupted
            }
            _ => ToolStatus::Completed,
        };
        Some(DriverEvent::ToolCompleted {
            item_id: tool_use_id,
            output_text: non_blank_str(msg.get("summary")),
            file_diff: None,
            status,
            exit_code: None,
            duration_ms: msg
                .get("usage")
                .and_then(|u| u.get("duration_ms"))
                .and_then(Value::as_u64),
        })
    }

    pub(super) fn reset_for_next_turn(&mut self) {
        self.turn_seq += 1;
        self.main = StreamLane::default();
        self.subagents.clear();
        self.tool_started_at.clear();
        self.saw_user_interrupt = false;
        self.held_compaction_failure = None;
        self.last_main_assistant_uuid = None;
    }

    /// 主线 `status` 帧上的压缩结局：失败先扣着（见 [`Self::held_compaction_failure`]），成功作废。
    fn observe_compaction_result(&mut self, msg: &Value) {
        match msg.get("compact_result").and_then(Value::as_str) {
            Some("failed") => {
                let detail = msg
                    .get("compact_error")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Context compaction failed");
                self.held_compaction_failure = Some(detail.to_string());
            }
            Some("success") => self.held_compaction_failure = None,
            _ => {}
        }
    }

    /// 回合收尾时决定扣着的压缩失败报不报（orca `claudeCommandEnd` /
    /// `writeClaudeAutoCompactionFailure`）：被停掉的不报；用户发的 `/compact` 失败了报（`result`
    /// 自己报了错就由那条说，不重复）；自动压缩只在回合随后失败时报（压缩失败才是它失败的缘由）。
    fn take_compaction_failure_notice(
        &mut self,
        compact_command: bool,
        outcome: TurnOutcome,
        turn_failed: bool,
    ) -> Option<DriverEvent> {
        let detail = self.held_compaction_failure.take()?;
        let report = if compact_command {
            !turn_failed
        } else {
            turn_failed
        };
        if outcome == TurnOutcome::Interrupted || !report {
            return None;
        }
        Some(DriverEvent::StructuredNotice {
            level: NoticeLevel::Warning,
            kind: NoticeKind::CompactFailed,
            text: detail,
            details: None,
            action: None,
        })
    }

    fn on_stream_event(
        &mut self,
        ev: &Value,
        parent_tool_use_id: Option<&str>,
    ) -> Vec<DriverEvent> {
        let turn_seq = self.turn_seq;
        let now_ms = self.now_ms();
        let etype = ev.get("type").and_then(Value::as_str).unwrap_or("");
        match etype {
            "message_start" => {
                let lane = self.lane_mut(parent_tool_use_id);
                lane.message_seq += 1;
                lane.active_blocks.clear();
                Vec::new()
            }
            "content_block_start" => {
                let idx = ev.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let cb = ev.get("content_block").unwrap_or(&Value::Null);
                let btype = cb.get("type").and_then(Value::as_str).unwrap_or("");
                match btype {
                    "text" => {
                        let lane = self.lane_mut(parent_tool_use_id);
                        let id = lane.text_id(turn_seq, idx);
                        lane.last_text_id = Some(id.clone());
                        lane.active_blocks.insert(idx, ("text".into(), id));
                    }
                    "thinking" => {
                        let lane = self.lane_mut(parent_tool_use_id);
                        let id = lane.current_thinking_id(turn_seq);
                        lane.note_thinking_start(now_ms);
                        lane.active_blocks.insert(idx, ("thinking".into(), id));
                    }
                    "tool_use" => {
                        let id = cb
                            .get("id")
                            .and_then(Value::as_str)
                            .map(String::from)
                            .unwrap_or_else(|| format!("claude-tool-{}-{idx}", self.turn_seq));
                        let name = cb
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("Tool")
                            .to_string();
                        let now_ms = chrono::Utc::now().timestamp_millis();
                        let started = self.record_tool_start(&id, now_ms);
                        self.record_tool_info(&id, &name, None);
                        self.lane_mut(parent_tool_use_id)
                            .active_blocks
                            .insert(idx, ("tool_use".into(), id.clone()));
                        return vec![DriverEvent::ToolStarted {
                            item_id: id,
                            summary: name.clone(),
                            name,
                            input_json: String::new(),
                            file_diff: None,
                            started_at_ms: Some(started),
                            parent_tool_use_id: parent_tool_use_id.map(String::from),
                        }];
                    }
                    _ => {}
                }
                Vec::new()
            }
            "content_block_delta" => {
                let idx = ev.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let delta = ev.get("delta").unwrap_or(&Value::Null);
                let dtype = delta.get("type").and_then(Value::as_str).unwrap_or("");
                match dtype {
                    "text_delta" => {
                        let text = delta.get("text").and_then(Value::as_str).unwrap_or("");
                        if text.is_empty() {
                            return Vec::new();
                        }
                        let lane = self.lane_mut(parent_tool_use_id);
                        let id = lane
                            .active_blocks
                            .get(&idx)
                            .map(|(_, id)| id.clone())
                            .or_else(|| lane.last_text_id.clone())
                            .unwrap_or_else(|| {
                                let id = lane.text_id(turn_seq, idx);
                                lane.last_text_id = Some(id.clone());
                                id
                            });
                        vec![lane.attribute(DriverEvent::TextDelta {
                            item_id: id,
                            delta: text.to_string(),
                        })]
                    }
                    "thinking_delta" => {
                        let text = delta.get("thinking").and_then(Value::as_str).unwrap_or("");
                        if text.is_empty() {
                            return Vec::new();
                        }
                        let lane = self.lane_mut(parent_tool_use_id);
                        let id = lane.current_thinking_id(turn_seq);
                        lane.thinking_streamed = true;
                        lane.note_thinking_start(now_ms);
                        vec![lane.attribute(DriverEvent::ThinkingDelta {
                            item_id: id,
                            delta: text.to_string(),
                        })]
                    }
                    _ => Vec::new(),
                }
            }
            "content_block_stop" => {
                let idx = ev.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let lane = self.lane_mut(parent_tool_use_id);
                if let Some((btype, id)) = lane.active_blocks.remove(&idx)
                    && btype == "thinking"
                {
                    // 推理时长 = 块开头到块结束（orca 记的是开头到整块定稿帧，两者只差一帧）
                    let duration_ms = lane.thinking_duration(now_ms);
                    lane.thinking_duration_ms = duration_ms;
                    return vec![DriverEvent::ThinkingFinished {
                        item_id: id,
                        duration_ms,
                    }];
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    pub(super) fn on_assistant_blocks(
        &mut self,
        blocks: &[Value],
        parent_tool_use_id: Option<&str>,
    ) -> Vec<DriverEvent> {
        let mut out = Vec::new();
        let now_ms = self.now_ms();
        let turn_seq = self.turn_seq;
        for (idx, b) in blocks.iter().enumerate() {
            let btype = b.get("type").and_then(Value::as_str).unwrap_or("");
            match btype {
                "text" => {
                    if let Some(text) = b.get("text").and_then(Value::as_str) {
                        let lane = self.lane_mut(parent_tool_use_id);
                        let id = lane.last_text_id.take().unwrap_or_else(|| {
                            lane.final_text_seq += 1;
                            format!(
                                "{}text-{turn_seq}-final-{}",
                                lane.id_prefix(),
                                lane.final_text_seq
                            )
                        });
                        out.push(lane.attribute(DriverEvent::TextReplaced {
                            item_id: id,
                            markdown: text.to_string(),
                            finished: true,
                        }));
                    }
                }
                "thinking" => {
                    let lane = self.lane_mut(parent_tool_use_id);
                    let id = lane.current_thinking_id(turn_seq);
                    if let Some(t) = b.get("thinking").and_then(Value::as_str)
                        && !t.is_empty()
                    {
                        // 流式收到过增量的已经是全文；没流过的（子代理通常如此）补上整块
                        let delta = if lane.thinking_streamed {
                            String::new()
                        } else {
                            t.to_string()
                        };
                        out.push(lane.attribute(DriverEvent::ThinkingDelta {
                            item_id: id.clone(),
                            delta,
                        }));
                    }
                    out.push(DriverEvent::ThinkingFinished {
                        item_id: id,
                        duration_ms: lane.thinking_duration(now_ms),
                    });
                    lane.finish_thinking();
                }
                "tool_use" => {
                    let id = b
                        .get("id")
                        .and_then(Value::as_str)
                        .map(String::from)
                        .unwrap_or_else(|| format!("claude-tool-{}-{idx}", self.turn_seq));
                    let name = b
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("Tool")
                        .to_string();
                    let input = b.get("input").unwrap_or(&Value::Null);
                    let started = self.record_tool_start(&id, now_ms);
                    // D3：TodoWrite 映射为结构化 PlanUpdated（仍保留工具记录便于追踪耗时与状态）。
                    // 子代理自己的待办不能顶掉主线的计划
                    if parent_tool_use_id.is_none() && name.eq_ignore_ascii_case("TodoWrite") {
                        let steps = parse_claude_todo_steps(input);
                        if !steps.is_empty() {
                            out.push(DriverEvent::PlanUpdated {
                                item_id: format!("claude-plan-{}", self.turn_seq),
                                steps,
                            });
                        }
                    }
                    // 2.1.3xx 的 TaskCreate / TaskUpdate：一条条维护会话级任务清单，每变一次报全量
                    if parent_tool_use_id.is_none() {
                        let changed = if name.eq_ignore_ascii_case("TaskCreate") {
                            self.tasks.on_create(&id, input)
                        } else if name.eq_ignore_ascii_case("TaskUpdate") {
                            self.tasks.on_update(input)
                        } else {
                            false
                        };
                        if changed {
                            out.push(self.task_plan_event());
                        }
                    }
                    self.record_tool_info(&id, &name, Some(input));
                    let summary = summarize_claude_tool(&name, input);
                    let file_diff = extract_claude_tool_diff(&name, input);
                    let start_meta = claude_subagent_start_meta(&name, input);
                    out.push(DriverEvent::ToolStarted {
                        item_id: id.clone(),
                        name,
                        summary,
                        input_json: serde_json::to_string_pretty(input).unwrap_or_default(),
                        file_diff,
                        started_at_ms: Some(started),
                        parent_tool_use_id: parent_tool_use_id.map(String::from),
                    });
                    // 子代理的角色 / 模型来自调用参数，开跑就能补上
                    if let Some(meta) = start_meta {
                        out.push(DriverEvent::ToolMetaUpdated { item_id: id, meta });
                    }
                }
                _ => {}
            }
        }
        out
    }
}

fn build_claude_user_content(sub: &ComposerSubmission, skills: &[SkillOption]) -> Value {
    let has_images = sub
        .attachments
        .iter()
        .any(|a| matches!(a, MessageAttachment::LocalImage { .. }));

    // 拼接 @文件 引用前缀（包含结构化引用回复上下文）
    let prompt_text = sub.prompt_text_for_driver();
    let mut text = String::new();
    for att in &sub.attachments {
        if let MessageAttachment::FileMention { path, .. } = att
            && !prompt_text.contains(path)
        {
            text.push_str(&format!("@{path} "));
        }
    }
    text.push_str(&prompt_text);

    // 对齐 t3code `ClaudeSkillDispatch`：将消息中任意位置的 `$skill` 转为 Claude 原生可展开的末段 `/name` 块。
    let dispatch = plan_claude_skill_dispatch(&text, skills);

    if !has_images {
        return match dispatch {
            Some(d) => match d.leading_text {
                Some(leading) => Value::Array(vec![
                    json!({ "type": "text", "text": leading }),
                    json!({ "type": "text", "text": d.command_text }),
                ]),
                None => Value::String(d.command_text),
            },
            None => Value::String(text),
        };
    }

    // 图片必须放在命令/技能文本块之前，Claude Code 才会在末段文本块上展开 `/skill`
    let mut blocks = Vec::new();
    for att in &sub.attachments {
        if let MessageAttachment::LocalImage { path, .. } = att {
            match std::fs::read(path) {
                Ok(bytes) => {
                    let media_type =
                        mt_app_core::agent_session::detect_image_mime(&bytes, Path::new(path));
                    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                    blocks.push(json!({
                        "type": "image",
                        "source": {
                            "type": "base64",
                            "media_type": media_type,
                            "data": b64,
                        }
                    }));
                }
                Err(err) => {
                    tracing::warn!(
                        target: "mt_service::claude",
                        path = %path,
                        error = %err,
                        "读取本地图片附件失败，跳过该附件"
                    );
                }
            }
        }
    }
    match dispatch {
        Some(d) => {
            if let Some(leading) = d.leading_text {
                blocks.push(json!({ "type": "text", "text": leading }));
            }
            blocks.push(json!({ "type": "text", "text": d.command_text }));
        }
        None => {
            if !text.is_empty() || blocks.is_empty() {
                blocks.push(json!({ "type": "text", "text": text }));
            }
        }
    }
    Value::Array(blocks)
}

fn parse_claude_models(init: &Value) -> Vec<ModelOption> {
    let Some(arr) = init.get("models").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|m| {
            let id = m
                .get("value")
                .or_else(|| m.get("id"))
                .and_then(Value::as_str)
                .or_else(|| m.as_str())?
                .to_string();
            let label = m
                .get("displayName")
                .or_else(|| m.get("label"))
                .and_then(Value::as_str)
                .unwrap_or(&id)
                .to_string();
            let description = m
                .get("description")
                .and_then(Value::as_str)
                .map(String::from);
            let resolved_id = m
                .get("resolvedModel")
                .and_then(Value::as_str)
                .map(String::from);
            let supported_efforts = m
                .get("supportedEffortLevels")
                .and_then(Value::as_array)
                .map(|levels| {
                    levels
                        .iter()
                        .filter_map(Value::as_str)
                        .map(|lvl| EffortOption {
                            id: lvl.to_string(),
                            label: format_effort_label(lvl),
                            description: None,
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some(ModelOption {
                id,
                label,
                description,
                resolved_id,
                supported_efforts,
                default_effort: None,
                is_default: false,
            })
        })
        .collect()
}

/// `system/api_retry`（及旧名 `retry` / `rate_limit`）→ 限流重试事件。字段（Agent SDK
/// `SDKAPIRetryMessage`）：`attempt` / `max_retries` / `retry_delay_ms` / `error_status`（HTTP 码，
/// 连不上时为 null）/ `error`（错误分类，如 `rate_limit` / `server_error`）。下一次重试的时刻
/// 按 `now_ms + retry_delay_ms` 算，活动行据此倒计时；429 / 限流分类算限流，其余算服务端繁忙。
fn claude_retry_event(msg: &Value, now_ms: i64) -> DriverEvent {
    let status = msg
        .get("error_status")
        .or_else(|| msg.get("status"))
        .and_then(Value::as_u64)
        .and_then(|s| u16::try_from(s).ok());
    let error_code = msg.get("error").and_then(Value::as_str);
    let message = msg
        .get("error_message")
        .or_else(|| msg.get("message"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| retry_fallback_message(status))
        .or_else(|| error_code.map(String::from))
        .unwrap_or_default();
    let attempt = msg
        .get("attempt")
        .or_else(|| msg.get("retry_attempt"))
        .and_then(Value::as_u64)
        .map(|v| v as u32);
    let max = msg
        .get("max_retries")
        .or_else(|| msg.get("max_attempts"))
        .and_then(Value::as_u64)
        .map(|v| v as u32);
    let retry_at_ms = msg
        .get("retry_delay_ms")
        .and_then(Value::as_f64)
        .filter(|ms| ms.is_finite() && *ms >= 0.0)
        .map(|ms| now_ms.saturating_add(ms.round() as i64));
    DriverEvent::RateLimited {
        server_busy: retry_is_server_busy(status, error_code, &message),
        message,
        retry_attempt: attempt,
        max_attempts: max,
        details: serde_json::to_string_pretty(msg).ok(),
        retry_at_ms,
    }
}

/// `system/compact_boundary` → 「Context compacted」分隔行。`compact_metadata.pre_tokens` 是压缩前
/// 的上下文大小，有的版本还带 `post_tokens`；都没有就只画文字。会话记录里的同一条是驼峰写法。
pub(super) fn claude_compaction_notice(msg: &Value) -> DriverEvent {
    let meta = msg
        .get("compact_metadata")
        .or_else(|| msg.get("compactMetadata"))
        .unwrap_or(msg);
    let read = |key: &str| meta.get(key).and_then(Value::as_u64);
    let sizes = CompactionSizes {
        before: read("pre_tokens").or_else(|| read("preTokens")),
        after: read("post_tokens").or_else(|| read("postTokens")),
    };
    DriverEvent::StructuredNotice {
        level: NoticeLevel::Info,
        kind: NoticeKind::ContextCompacted,
        text: "Context compacted".to_string(),
        details: compaction_details_json(sizes),
        action: None,
    }
}

fn parse_claude_quota_status(raw: &str) -> QuotaWindowStatus {
    match raw {
        "rejected" => QuotaWindowStatus::Exhausted,
        "allowed_warning" => QuotaWindowStatus::Warning,
        _ => QuotaWindowStatus::Normal,
    }
}

fn parse_timestamp_secs(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| {
        v.as_str()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.timestamp())
    })
}

fn format_claude_subscription_type(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "max" => Some("Claude Max".into()),
        "pro" => Some("Claude Pro".into()),
        "team" => Some("Claude Team".into()),
        "enterprise" => Some("Claude Enterprise".into()),
        _ => Some(trimmed.to_string()),
    }
}

/// 从 Claude `rate_limit_event` 帧提取结构化订阅额度（`unifiedWindows.{five_hour, seven_day}`，
/// `utilization` 为 `0.0..=1.0`；无 `unifiedWindows` 时回退顶层单窗口字段）。
pub(crate) fn parse_claude_rate_limit_quota(
    msg: &Value,
    plan_label: Option<String>,
    now_ms: i64,
) -> Option<SubscriptionQuota> {
    let info = msg.get("rate_limit_info").unwrap_or(msg);
    let top_type = info.get("rateLimitType").and_then(Value::as_str);
    let top_status = info
        .get("status")
        .and_then(Value::as_str)
        .map(parse_claude_quota_status);
    let top_resets = info.get("resetsAt").and_then(parse_timestamp_secs);

    let mut windows = Vec::new();
    if let Some(unified) = info.get("unifiedWindows").and_then(Value::as_object) {
        for (key, entry) in unified {
            let Some(util) = entry
                .get("utilization")
                .and_then(Value::as_f64)
                .filter(|u| u.is_finite() && *u >= 0.0)
            else {
                continue;
            };
            let status = entry
                .get("status")
                .and_then(Value::as_str)
                .map(parse_claude_quota_status)
                .or_else(|| {
                    (top_type == Some(key.as_str()))
                        .then_some(top_status)
                        .flatten()
                })
                .unwrap_or(QuotaWindowStatus::Normal);
            let resets_at_secs = entry
                .get("resetsAt")
                .or_else(|| entry.get("resets_at"))
                .and_then(parse_timestamp_secs)
                .or_else(|| {
                    (top_type == Some(key.as_str()))
                        .then_some(top_resets)
                        .flatten()
                });
            let display_name = entry
                .get("displayName")
                .or_else(|| entry.get("display_name"))
                .and_then(Value::as_str);
            windows.push(QuotaWindow {
                id: key.clone(),
                label: claude_window_label_with_display_name(key, display_name),
                used_percent: (util * 100.0).clamp(0.0, 100.0) as f32,
                resets_at_secs,
                status,
                duration_mins: claude_window_duration_mins(key),
            });
        }
    }

    if windows.is_empty()
        && let Some(key) = top_type
    {
        let util = info
            .get("utilization")
            .and_then(Value::as_f64)
            .filter(|u| u.is_finite() && *u >= 0.0)
            .or_else(|| (top_status == Some(QuotaWindowStatus::Exhausted)).then_some(1.0));
        if let Some(u) = util {
            let display_name = info
                .get("displayName")
                .or_else(|| info.get("display_name"))
                .and_then(Value::as_str);
            windows.push(QuotaWindow {
                id: key.to_string(),
                label: claude_window_label_with_display_name(key, display_name),
                used_percent: (u * 100.0).clamp(0.0, 100.0) as f32,
                resets_at_secs: top_resets,
                status: top_status.unwrap_or(QuotaWindowStatus::Normal),
                duration_mins: claude_window_duration_mins(key),
            });
        }
    }

    if windows.is_empty() {
        return None;
    }
    let mut group = QuotaGroup {
        id: "default".into(),
        label: None,
        model_hints: Vec::new(),
        windows,
    };
    group.sort_windows();
    Some(SubscriptionQuota {
        plan_label,
        groups: vec![group],
        updated_at_ms: now_ms,
    })
}

/// 从 Claude `control_request { subtype: "get_usage" }` 响应提取初始订阅额度
///（`rate_limits.{five_hour, seven_day, ...}` 与 `model_scoped[]`，`utilization` 为 `0..=100`）。
pub(crate) fn parse_claude_get_usage_quota(
    val: &Value,
    plan_label: Option<String>,
    now_ms: i64,
) -> Option<SubscriptionQuota> {
    if val.get("rate_limits_available").and_then(Value::as_bool) == Some(false) {
        return None;
    }
    let rl = val.get("rate_limits")?.as_object()?;
    let resolved_plan = plan_label.or_else(|| {
        val.get("subscription_type")
            .and_then(Value::as_str)
            .and_then(format_claude_subscription_type)
    });

    let mut windows: Vec<QuotaWindow> = Vec::new();
    for key in [
        "five_hour",
        "seven_day",
        "seven_day_sonnet",
        "seven_day_opus",
        "seven_day_fable",
        "seven_day_overage_included",
        "seven_day_cowork",
        "seven_day_oauth_apps",
    ] {
        let Some(entry) = rl.get(key).filter(|v| v.is_object()) else {
            continue;
        };
        let display_name = entry
            .get("display_name")
            .or_else(|| entry.get("displayName"))
            .and_then(Value::as_str);
        if let Some(win) = parse_claude_get_usage_window(key.to_string(), display_name, entry) {
            windows.push(win);
        }
    }

    if let Some(model_scoped) = rl
        .get("model_scoped")
        .or_else(|| val.get("model_scoped"))
        .and_then(Value::as_array)
    {
        for entry in model_scoped.iter().filter(|v| v.is_object()) {
            let display_name = entry
                .get("display_name")
                .or_else(|| entry.get("displayName"))
                .or_else(|| entry.get("label"))
                .or_else(|| entry.get("model"))
                .and_then(Value::as_str);
            let Some(id) = canonical_model_scoped_window_id(entry, display_name) else {
                continue;
            };
            let Some(win) = parse_claude_get_usage_window(id, display_name, entry) else {
                continue;
            };
            if let Some(existing) = windows.iter_mut().find(|w| w.id == win.id) {
                *existing = win;
            } else {
                windows.push(win);
            }
        }
    }

    if windows.is_empty() {
        return None;
    }
    let mut group = QuotaGroup {
        id: "default".into(),
        label: None,
        model_hints: Vec::new(),
        windows,
    };
    group.sort_windows();
    Some(SubscriptionQuota {
        plan_label: resolved_plan,
        groups: vec![group],
        updated_at_ms: now_ms,
    })
}

fn parse_claude_get_usage_window(
    id: String,
    display_name: Option<&str>,
    entry: &Value,
) -> Option<QuotaWindow> {
    let util = entry
        .get("utilization_precise")
        .or_else(|| entry.get("utilization"))
        .and_then(Value::as_f64)
        .filter(|u| u.is_finite() && *u >= 0.0)?;
    let used_percent = util.clamp(0.0, 100.0) as f32;
    let resets_at_secs = entry
        .get("resets_at")
        .or_else(|| entry.get("resetsAt"))
        .and_then(parse_timestamp_secs);
    let locked = entry
        .get("locked_reason")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let status = if locked || used_percent >= 100.0 {
        QuotaWindowStatus::Exhausted
    } else {
        QuotaWindowStatus::Normal
    };
    let label = claude_window_label_with_display_name(&id, display_name);
    let duration_mins = claude_window_duration_mins(&id);
    Some(QuotaWindow {
        id,
        label,
        used_percent,
        resets_at_secs,
        status,
        duration_mins,
    })
}

fn canonical_model_scoped_window_id(entry: &Value, display_name: Option<&str>) -> Option<String> {
    if let Some(raw_key) = entry
        .get("rate_limit_type")
        .or_else(|| entry.get("rateLimitType"))
        .or_else(|| entry.get("window_type"))
        .or_else(|| entry.get("key"))
        .or_else(|| entry.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(raw_key.to_string());
    }
    let name = display_name.map(str::trim).filter(|s| !s.is_empty())?;
    let lower = name.to_ascii_lowercase();
    if lower.contains("fable") {
        // 与 `rate_limit_event.unifiedWindows.seven_day_overage_included` 对齐主键，
        // 避免初始 `get_usage` 与后续实时事件合并出两条重复的 `7d Fable` 窗口。
        return Some("seven_day_overage_included".to_string());
    }
    if lower.contains("sonnet") {
        return Some("seven_day_sonnet".to_string());
    }
    if lower.contains("opus") {
        return Some("seven_day_opus".to_string());
    }
    let mut slug = String::new();
    let mut prev_sep = false;
    for ch in lower.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
            prev_sep = false;
        } else if !prev_sep && !slug.is_empty() {
            slug.push('_');
            prev_sep = true;
        }
    }
    let slug = slug.trim_end_matches('_');
    (!slug.is_empty()).then(|| format!("seven_day_{slug}"))
}

/// `rate_limit_event` → 时间线提示。实测 2.1.340：CLI 每回合都发一条额度快照，
/// `rate_limit_info.status` 为 `allowed` / `allowed_warning` / `rejected`：
/// - `allowed`：额度正常，什么都不出（以前当成限流，每回合冒一张「allowed」警告卡）；
/// - `allowed_warning`：接近上限，出一条普通提醒；
/// - `rejected`：真撞线，出带「重试」的限流提示。
///
/// 都不挂「Rate limited · retrying」横幅：CLI 自己的退避重试走 `system/api_retry`，不在这里。
fn rate_limit_notice(msg: &Value) -> Option<DriverEvent> {
    let info = msg.get("rate_limit_info").unwrap_or(msg);
    let warning = match info.get("status").and_then(Value::as_str)? {
        "allowed_warning" => true,
        "rejected" => false,
        _ => return None,
    };
    let window_key = info.get("rateLimitType").and_then(Value::as_str);
    let window = window_key.map_or_else(|| "usage".to_string(), rate_limit_window_label);
    let mut text = if warning {
        let pct = info
            .get("utilization")
            .and_then(Value::as_f64)
            .or_else(|| {
                info.get("unifiedWindows")?
                    .get(window_key?)?
                    .get("utilization")?
                    .as_f64()
            })
            .map(|u| (u * 100.0).round() as u32);
        match pct {
            Some(p) => format!("Approaching {window} limit ({p}% used)"),
            None => format!("Approaching {window} limit"),
        }
    } else {
        let mut chars = window.chars();
        let capitalized: String = chars
            .next()
            .map(|c| c.to_uppercase().chain(chars).collect())
            .unwrap_or_default();
        format!("{capitalized} limit reached")
    };
    if let Some(at) = info
        .get("resetsAt")
        .and_then(Value::as_i64)
        .and_then(format_reset_time)
    {
        text.push_str(&format!(" · resets {at}"));
    }
    // 撞线 = 订阅额度用尽（orca `usageLimitReached`），不是可立即重试的限流：额度重置后「继续」
    Some(DriverEvent::StructuredNotice {
        level: NoticeLevel::Warning,
        kind: if warning {
            NoticeKind::Generic
        } else {
            NoticeKind::QuotaExceeded
        },
        text,
        details: serde_json::to_string_pretty(msg).ok(),
        action: (!warning).then_some(NoticeAction::Continue),
    })
}

fn rate_limit_window_label(key: &str) -> String {
    match key {
        "five_hour" => "5-hour".into(),
        "seven_day" => "weekly".into(),
        "seven_day_opus" => "weekly Opus".into(),
        "seven_day_sonnet" => "weekly Sonnet".into(),
        "seven_day_fable" | "seven_day_overage_included" => "weekly Fable".into(),
        "seven_day_cowork" => "weekly Cowork".into(),
        "seven_day_oauth_apps" => "weekly OAuth".into(),
        other => other.replace('_', " "),
    }
}

/// `resetsAt`（Unix 秒）→ 本地时间：当天只给 `HH:MM`，否则带上 `MM-DD`。
fn format_reset_time(epoch_secs: i64) -> Option<String> {
    let at = chrono::DateTime::from_timestamp(epoch_secs, 0)?.with_timezone(&chrono::Local);
    let fmt = if at.date_naive() == chrono::Local::now().date_naive() {
        "%H:%M"
    } else {
        "%m-%d %H:%M"
    };
    Some(at.format(fmt).to_string())
}

fn parse_claude_commands(init: &Value) -> Vec<SlashCommandOption> {
    let Some(arr) = init.get("commands").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|c| {
            let name = c
                .get("name")
                .and_then(Value::as_str)
                .or_else(|| c.as_str())?
                .to_string();
            // `__` 开头的是 CLI 内部用的（如 `__remote-workflow`），不给用户看
            if name.starts_with("__") {
                return None;
            }
            // 捆绑技能的 `description` 是整段技能说明，`menuDescription` 才是给菜单的短句
            let description = c
                .get("menuDescription")
                .or_else(|| c.get("description"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let builtin = c.get("builtin").and_then(Value::as_bool).unwrap_or(false);
            let aliases = c
                .get("aliases")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|a| !a.is_empty())
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();
            let argument_hint = c
                .get("argumentHint")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            Some(SlashCommandOption {
                name,
                description,
                builtin,
                aliases,
                argument_hint,
            })
        })
        .collect()
}

fn build_claude_interaction(
    req_id: &str,
    tool_name: &str,
    req: &Value,
    input: &Value,
) -> PendingInteraction {
    let tool_use_id = req
        .get("tool_use_id")
        .and_then(Value::as_str)
        .map(String::from);

    if tool_name == "AskUserQuestion" {
        let questions = input
            .get("questions")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|q| {
                        let question = q.get("question").and_then(Value::as_str)?.to_string();
                        let header = q
                            .get("header")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let multi_select = q
                            .get("multiSelect")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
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
                                        // 选项预览（示意稿 / 代码片段）只对单选题有意义：orca
                                        // 只在选中某项时在标签列下显示它
                                        let preview = (!multi_select)
                                            .then(|| o.get("preview").and_then(Value::as_str))
                                            .flatten()
                                            .filter(|p| !p.trim().is_empty())
                                            .map(str::to_string);
                                        Some(InteractiveQuestionOption {
                                            label,
                                            description,
                                            preview,
                                        })
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        Some(InteractiveQuestion {
                            key: question.clone(),
                            header,
                            question,
                            multi_select,
                            options,
                            // Claude 的 AskUserQuestion 总带「Other」手填
                            allow_other: true,
                            ..Default::default()
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        return PendingInteraction::UserQuestion {
            request_id: req_id.to_string(),
            tool_use_id,
            questions,
        };
    }

    if tool_name == "ExitPlanMode" {
        let plan_markdown = input
            .get("plan")
            .or_else(|| input.get("plan_markdown"))
            .or_else(|| req.get("description"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        return PendingInteraction::PlanApproval {
            request_id: req_id.to_string(),
            tool_use_id,
            plan_markdown,
            restore_mode: None,
        };
    }

    let decision_reason = req
        .get("decision_reason")
        .or_else(|| req.get("decisionReason"))
        .or_else(|| req.get("reason"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(String::from);
    let blocked_path = req
        .get("blocked_path")
        .or_else(|| req.get("blockedPath"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(String::from);

    let detail = match tool_name {
        "Bash" | "PowerShell" => ApprovalDetail::Command {
            command: input
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            cwd: None,
            reason: req
                .get("description")
                .and_then(Value::as_str)
                .map(String::from),
        },
        "Write" | "Edit" => {
            let path = input
                .get("file_path")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let preview = extract_claude_tool_diff(tool_name, input)
                .map(|d| d.preview_patch)
                .unwrap_or_default();
            ApprovalDetail::FileChange {
                path,
                preview,
                reason: req
                    .get("description")
                    .and_then(Value::as_str)
                    .map(String::from),
            }
        }
        _ => ApprovalDetail::Generic {
            description: req
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or(tool_name)
                .to_string(),
            input_json: serde_json::to_string_pretty(input).unwrap_or_default(),
        },
    };

    // `permission_suggestions` 不单独成按钮（orca 只给 Allow / Allow for this session / Deny），
    // 由驱动留着、「Allow for this session」时按会话范围整体回传（`session_scoped_permissions`）
    let suggestions = Vec::new();

    PendingInteraction::ToolApproval {
        request_id: req_id.to_string(),
        tool_use_id,
        tool_name: tool_name.to_string(),
        title: format!("请求使用 {tool_name}"),
        detail,
        suggestions,
        decision_reason,
        blocked_path,
        available_decisions: Vec::new(),
    }
}

fn summarize_claude_tool(name: &str, input: &Value) -> String {
    for key in [
        "file_path",
        "command",
        "pattern",
        "path",
        "query",
        "url",
        "description",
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

fn parse_claude_todo_steps(input: &Value) -> Vec<PlanStep> {
    let Some(arr) = input.get("todos").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            let label = item
                .get("content")
                .or_else(|| item.get("activeForm"))
                .or_else(|| item.get("subject"))
                .and_then(Value::as_str)?
                .trim()
                .to_string();
            if label.is_empty() {
                return None;
            }
            let status = claude_plan_status(item.get("status").and_then(Value::as_str));
            Some(PlanStep { label, status })
        })
        .collect()
}

fn claude_plan_status(raw: Option<&str>) -> PlanStepStatus {
    match raw {
        Some("completed" | "done") => PlanStepStatus::Completed,
        Some("in_progress" | "inProgress" | "working") => PlanStepStatus::InProgress,
        Some("cancelled" | "canceled") => PlanStepStatus::Cancelled,
        Some("failed" | "error") => PlanStepStatus::Failed,
        _ => PlanStepStatus::Pending,
    }
}

/// 任务号：CLI 给的是字符串（`"1"`），模型偶尔写成数字。
fn claude_task_id(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) => {
            Some(s.trim().trim_start_matches('#').to_string()).filter(|s| !s.is_empty())
        }
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// `TaskCreate` / `TaskUpdate` 维护的任务清单。Claude Code 2.1.3xx 起不再提供 TodoWrite，改成
/// 一次建 / 改一条、整个会话共用一份的任务清单；orca 只认 TodoWrite / `update_plan`，这里把
/// 它折回同一个 `PlanUpdated` 出口（全量步骤），任务清单 dock 与时间线不必分辨来源。
#[derive(Default)]
struct ClaudeTaskList {
    entries: Vec<ClaudeTaskEntry>,
}

struct ClaudeTaskEntry {
    /// CLI 分配的任务号；`TaskCreate` 的结果回来之前为空。
    id: Option<String>,
    /// 发起创建的工具调用 id：结果据此回填任务号。
    create_tool_id: Option<String>,
    subject: String,
    status: PlanStepStatus,
}

impl ClaudeTaskList {
    fn steps(&self) -> Vec<PlanStep> {
        self.entries
            .iter()
            .map(|e| PlanStep {
                label: e.subject.clone(),
                status: e.status,
            })
            .collect()
    }

    /// 模型发起 `TaskCreate`：先按调用参数挂上（`pending`），任务号等结果回填。清单变了返回 true。
    fn on_create(&mut self, tool_id: &str, input: &Value) -> bool {
        let Some(subject) = non_blank_str(input.get("subject"))
            .or_else(|| non_blank_str(input.get("description")))
            .map(|s| s.lines().next().unwrap_or("").trim().to_string())
            .filter(|s| !s.is_empty())
        else {
            return false;
        };
        if self
            .entries
            .iter()
            .any(|e| e.create_tool_id.as_deref() == Some(tool_id))
        {
            return false;
        }
        self.entries.push(ClaudeTaskEntry {
            id: None,
            create_tool_id: Some(tool_id.to_string()),
            subject,
            status: PlanStepStatus::Pending,
        });
        true
    }

    /// `TaskCreate` 的结果：成功则回填任务号（`tool_use_result.task.id`，或正文
    /// `Task #N created successfully`）；失败则撤掉挂上的那条。清单变了返回 true。
    fn on_create_result(
        &mut self,
        tool_id: &str,
        is_err: bool,
        text: &str,
        tool_use_result: Option<&Value>,
    ) -> bool {
        let Some(pos) = self
            .entries
            .iter()
            .position(|e| e.create_tool_id.as_deref() == Some(tool_id))
        else {
            return false;
        };
        if is_err {
            self.entries.remove(pos);
            return true;
        }
        let id = tool_use_result
            .and_then(|r| {
                claude_task_id(r.get("task").and_then(|t| t.get("id")))
                    .or_else(|| claude_task_id(r.get("taskId")))
            })
            .or_else(|| {
                let rest = text.trim_start().strip_prefix("Task #")?;
                let (id, tail) = rest.split_once(char::is_whitespace)?;
                tail.starts_with("created successfully")
                    .then(|| id.to_string())
                    .filter(|id| !id.is_empty())
            });
        let Some(id) = id else {
            return false;
        };
        // 压缩后 CLI 的任务号计数可能从头来过：同号的旧条目让位给新建的这条
        let stale = self
            .entries
            .iter()
            .enumerate()
            .find(|(i, e)| *i != pos && e.id.as_deref() == Some(id.as_str()))
            .map(|(i, _)| i);
        let entry = &mut self.entries[pos];
        entry.id = Some(id);
        entry.create_tool_id = None;
        if let Some(i) = stale {
            self.entries.remove(i);
            return true;
        }
        false
    }

    /// 模型发起 `TaskUpdate`：按任务号改状态 / 标题，`deleted` 摘掉。不认识的任务号带了标题就
    /// 补一条（续接前建的任务），没带标题就不猜。清单变了返回 true。
    fn on_update(&mut self, input: &Value) -> bool {
        let Some(id) = claude_task_id(input.get("taskId")) else {
            return false;
        };
        let status = input.get("status").and_then(Value::as_str);
        let subject = non_blank_str(input.get("subject"));
        let pos = self
            .entries
            .iter()
            .position(|e| e.id.as_deref() == Some(id.as_str()));
        if status == Some("deleted") {
            return match pos {
                Some(i) => {
                    self.entries.remove(i);
                    true
                }
                None => false,
            };
        }
        let Some(i) = pos else {
            let Some(subject) = subject else {
                return false;
            };
            self.entries.push(ClaudeTaskEntry {
                id: Some(id),
                create_tool_id: None,
                subject,
                status: claude_plan_status(status),
            });
            return true;
        };
        let entry = &mut self.entries[i];
        let mut changed = false;
        if let Some(raw) = status {
            let next = claude_plan_status(Some(raw));
            if entry.status != next {
                entry.status = next;
                changed = true;
            }
        }
        if let Some(subject) = subject
            && entry.subject != subject
        {
            entry.subject = subject;
            changed = true;
        }
        changed
    }
}

fn extract_claude_exit_code(block: &Value, text: &str, _is_err: bool) -> Option<i32> {
    if let Some(code) = block
        .get("exit_code")
        .or_else(|| block.get("exitCode"))
        .and_then(Value::as_i64)
    {
        return Some(code as i32);
    }
    // Claude Bash tool_result 常以 "Exit code 127\n..." 或 "... exit code: 1" 形式回传
    for line in text.lines().take(6) {
        let lower = line.trim().to_ascii_lowercase();
        for prefix in [
            "exit code ",
            "exit code: ",
            "exit status ",
            "exited with code ",
        ] {
            if let Some(rest) = lower.strip_prefix(prefix) {
                let digits: String = rest
                    .chars()
                    .take_while(|c| c.is_ascii_digit() || *c == '-')
                    .collect();
                if let Ok(code) = digits.parse::<i32>() {
                    return Some(code);
                }
            }
        }
    }
    None
}

fn extract_claude_tool_diff(name: &str, input: &Value) -> Option<InlineFileDiff> {
    let path = input.get("file_path").and_then(Value::as_str)?.to_string();
    match name {
        "Edit" => {
            let old = input
                .get("old_string")
                .and_then(Value::as_str)
                .unwrap_or("");
            let new = input
                .get("new_string")
                .and_then(Value::as_str)
                .unwrap_or("");
            let (patch, added, removed, truncated) =
                build_unified_file_patch(&path, None, DiffChangeKind::Modified, old, new, 160);
            Some(InlineFileDiff {
                file_path: path,
                old_path: None,
                change_kind: DiffChangeKind::Modified,
                added_lines: added,
                removed_lines: removed,
                preview_patch: patch,
                truncated,
            })
        }
        "Write" => {
            let content = input.get("content").and_then(Value::as_str).unwrap_or("");
            let (patch, added, removed, truncated) =
                build_unified_file_patch(&path, None, DiffChangeKind::Added, "", content, 160);
            Some(InlineFileDiff {
                file_path: path,
                old_path: None,
                change_kind: DiffChangeKind::Added,
                added_lines: added,
                removed_lines: removed,
                preview_patch: patch,
                truncated,
            })
        }
        _ => None,
    }
}

fn extract_tool_result_text(content: Option<&Value>) -> String {
    let Some(c) = content else {
        return String::new();
    };
    if let Some(s) = c.as_str() {
        return s.to_string();
    }
    if let Some(arr) = c.as_array() {
        return arr
            .iter()
            .filter_map(|item| {
                item.get("text")
                    .and_then(Value::as_str)
                    .or_else(|| item.as_str())
            })
            .collect::<Vec<_>>()
            .join("\n");
    }
    serde_json::to_string_pretty(c).unwrap_or_default()
}

/// 解析器记下的一个工具调用：名字与 Read 的目标路径。
#[derive(Debug, Clone)]
struct ClaudeToolInfo {
    name: String,
    read_path: Option<String>,
}

/// 网页搜索结果最多带几条链接（orca 工具行展开内容同口径）。
const MAX_WEB_RESULTS: usize = 5;

fn is_claude_subagent_tool(name: &str) -> bool {
    name.eq_ignore_ascii_case("Task") || name.eq_ignore_ascii_case("Agent")
}

/// 子代理调用的结果只是后台发起回执：`tool_use_result { isAsync: true, status: "async_launched" }`，
/// 正文 `Async agent launched successfully. …`（2.1.280 / 2.1.340 实测同口径）。
fn is_claude_async_agent_launch(text: &str, tool_use_result: Option<&Value>) -> bool {
    tool_use_result.is_some_and(|r| {
        r.get("isAsync").and_then(Value::as_bool) == Some(true)
            || r.get("status").and_then(Value::as_str) == Some("async_launched")
    }) || text.trim_start().starts_with("Async agent launched")
}

fn non_blank_str(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// 子代理调用参数里的角色（`subagent_type`）与模型（`model`）。
fn claude_subagent_start_meta(name: &str, input: &Value) -> Option<ToolCallMeta> {
    if !is_claude_subagent_tool(name) {
        return None;
    }
    let subagent = SubagentMeta {
        role: non_blank_str(input.get("subagent_type")),
        model: non_blank_str(input.get("model")),
        ..Default::default()
    };
    (!subagent.is_empty()).then(|| ToolCallMeta {
        subagent,
        ..Default::default()
    })
}

/// 工具结果里能补报的附加数据：Read 读到图片 → 看过的图片；WebSearch → 结果链接；
/// 子代理 → 整趟用量（同条消息顶层 `tool_use_result` 的 `totalTokens` 等）。
fn claude_tool_result_meta(
    info: &ClaudeToolInfo,
    block: &Value,
    tool_use_result: Option<&Value>,
) -> Option<ToolCallMeta> {
    let mut meta = ToolCallMeta::default();
    if let Some(path) = info.read_path.as_ref()
        && block
            .get("content")
            .and_then(Value::as_array)
            .is_some_and(|items| {
                items
                    .iter()
                    .any(|i| i.get("type").and_then(Value::as_str) == Some("image"))
            })
    {
        meta.output_images.push(path.clone());
    }
    if info.name.eq_ignore_ascii_case("WebSearch") {
        meta.web_results = tool_use_result
            .map(web_results_from_tool_use_result)
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| {
                web_results_from_links_text(&extract_tool_result_text(block.get("content")))
            });
    }
    if is_claude_subagent_tool(&info.name)
        && let Some(r) = tool_use_result
    {
        meta.subagent.total_tokens = r.get("totalTokens").and_then(Value::as_u64);
        meta.subagent.total_duration_ms = r.get("totalDurationMs").and_then(Value::as_u64);
        meta.subagent.tool_use_count = r.get("totalToolUseCount").and_then(Value::as_u64);
    }
    (!meta.is_empty()).then_some(meta)
}

fn web_result_from_value(v: &Value) -> Option<WebSearchResult> {
    let url = non_blank_str(v.get("url"))?;
    let title = non_blank_str(v.get("title")).unwrap_or_else(|| url.clone());
    Some(WebSearchResult { title, url })
}

fn push_web_result(out: &mut Vec<WebSearchResult>, hit: WebSearchResult) {
    if out.len() < MAX_WEB_RESULTS && !out.iter().any(|h| h.url == hit.url) {
        out.push(hit);
    }
}

/// `tool_use_result.results[]`：对象项的 `content[]` 是 `{title, url}`，字符串项是模型写的摘要。
fn web_results_from_tool_use_result(r: &Value) -> Vec<WebSearchResult> {
    let mut out = Vec::new();
    for item in r
        .get("results")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        for hit in item
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(hit) = web_result_from_value(hit) {
                push_web_result(&mut out, hit);
            }
        }
    }
    out
}

/// 工具结果文本里的 `Links: [{"title":..,"url":..}, ...]`（Claude Code 的 WebSearch 结果正文）。
fn web_results_from_links_text(text: &str) -> Vec<WebSearchResult> {
    let mut out = Vec::new();
    let Some(pos) = text.find("Links:") else {
        return out;
    };
    let rest = text[pos + "Links:".len()..].trim_start();
    if !rest.starts_with('[') {
        return out;
    }
    let Some(Ok(Value::Array(items))) = serde_json::Deserializer::from_str(rest)
        .into_iter::<Value>()
        .next()
    else {
        return out;
    };
    for item in &items {
        if let Some(hit) = web_result_from_value(item) {
            push_web_result(&mut out, hit);
        }
    }
    out
}

/// 子代理任务帧（`system` / `task_started|task_progress|task_notification|task_updated`）里按
/// `tool_use_id` 归属的用量：`usage.total_tokens` / `tool_uses` / `duration_ms`，以及
/// `subagent_type`（旧版）/ `agent_type` 作角色。
fn claude_task_frame_meta(msg: &Value) -> Option<(String, ToolCallMeta)> {
    let sub = msg.get("subtype").and_then(Value::as_str)?;
    if !matches!(
        sub,
        "task_started" | "task_progress" | "task_notification" | "task_updated"
    ) {
        return None;
    }
    // 只有 task_started 带 task_type：后台 shell / monitor 等不是子代理（orca
    // `classifyClaudeBackgroundTaskKind`）
    if let Some(kind) = msg.get("task_type").and_then(Value::as_str)
        && !matches!(
            kind,
            "local_agent" | "local_subagent" | "subagent" | "teammate"
        )
    {
        return None;
    }
    let tool_use_id = non_blank_str(msg.get("tool_use_id"))
        .or_else(|| non_blank_str(msg.get("patch").and_then(|p| p.get("tool_use_id"))))?;
    let usage = msg.get("usage");
    let subagent = SubagentMeta {
        role: non_blank_str(msg.get("subagent_type"))
            .or_else(|| non_blank_str(msg.get("agent_type"))),
        model: None,
        total_tokens: usage
            .and_then(|u| u.get("total_tokens"))
            .and_then(Value::as_u64),
        total_duration_ms: usage
            .and_then(|u| u.get("duration_ms"))
            .and_then(Value::as_u64),
        tool_use_count: usage
            .and_then(|u| u.get("tool_uses"))
            .and_then(Value::as_u64),
        // 只有 task_started 带 `is_backgrounded`
        background: msg.get("is_backgrounded").and_then(Value::as_bool) == Some(true),
        // 停掉子代理（`stop_task`）要用
        task_id: non_blank_str(msg.get("task_id")),
    };
    (!subagent.is_empty()).then(|| {
        (
            tool_use_id,
            ToolCallMeta {
                subagent,
                ..Default::default()
            },
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// R1#42：开了提示建议才在 initialize 里带 `promptSuggestions`，启动参数不变。
    #[test]
    fn initialize_请求按设置带提示建议() {
        assert_eq!(
            claude_initialize_request(true),
            json!({ "subtype": "initialize", "promptSuggestions": true })
        );
        assert_eq!(
            claude_initialize_request(false),
            json!({ "subtype": "initialize" })
        );
    }

    /// R5#7：`/goal` 的合成回复认成目标报告；模型的正常回复、子代理的、别的合成消息都不算。
    #[test]
    fn 合成的目标回复与_stop_hook_反馈() {
        let synthetic = |text: &str| {
            json!({
                "type": "assistant",
                "parent_tool_use_id": null,
                "message": { "model": "<synthetic>", "content": [{ "type": "text", "text": text }] }
            })
        };
        assert_eq!(
            claude_goal_report(&synthetic("Goal set: 全绿")),
            Some(ClaudeGoalReport::Set("全绿".into()))
        );
        assert_eq!(
            claude_goal_report(&synthetic("No goal set. Usage: /goal <condition>")),
            Some(ClaudeGoalReport::Cleared)
        );
        assert_eq!(claude_goal_report(&synthetic("API Error: 500")), None);
        let real = json!({
            "type": "assistant",
            "message": { "model": "claude-opus-5-5", "content": [{ "type": "text", "text": "Goal set: x" }] }
        });
        assert_eq!(claude_goal_report(&real), None, "模型自己说的不算");

        let feedback = json!({
            "type": "user",
            "parent_tool_use_id": null,
            "message": { "role": "user", "content": [{ "type": "text", "text": "Stop hook feedback:\n[全绿]: 还差" }] }
        });
        assert_eq!(
            claude_stop_hook_feedback(&feedback).as_deref(),
            Some("Stop hook feedback:\n[全绿]: 还差")
        );
        let as_string = json!({
            "type": "user",
            "message": { "role": "user", "content": "Stop hook feedback:\n[x]: y" }
        });
        assert!(claude_stop_hook_feedback(&as_string).is_some());
        let child = json!({
            "type": "user",
            "parent_tool_use_id": "toolu_1",
            "message": { "content": [{ "type": "text", "text": "Stop hook feedback:\n[x]: y" }] }
        });
        assert_eq!(claude_stop_hook_feedback(&child), None, "子代理的不算");
        let tool_result = json!({
            "type": "user",
            "message": { "content": [{ "type": "tool_result", "tool_use_id": "t", "content": "Stop hook feedback:" }] }
        });
        assert_eq!(claude_stop_hook_feedback(&tool_result), None);
    }

    /// 安全口径（B4 E2E 第 11 项，照 orca `claudeStructuredPermissionOptions`）：只有完全访问档带
    /// `--dangerously-skip-permissions`，任何档都不带 `--allow-dangerously-skip-permissions`。
    #[test]
    fn 只有完全访问档带跳过权限参数_其余档只传权限模式() {
        assert_eq!(
            claude_permission_args(PermissionMode::FullAccess),
            ["--dangerously-skip-permissions"]
        );
        for mode in [
            PermissionMode::Manual,
            PermissionMode::AcceptEdits,
            PermissionMode::Plan,
            PermissionMode::Auto,
        ] {
            let args = claude_permission_args(mode);
            assert_eq!(
                args,
                ["--permission-mode", mode.as_claude_cli_arg()],
                "{mode:?}"
            );
            assert!(
                args.iter().all(|a| !a.contains("dangerously")),
                "{mode:?} 不开跳过权限的口子：{args:?}"
            );
        }
        for mode in PermissionMode::all() {
            assert!(
                !claude_permission_args(*mode)
                    .iter()
                    .any(|a| a == "--allow-dangerously-skip-permissions"),
                "{mode:?}"
            );
        }
    }

    #[test]
    fn 中途切完全访问_非完全访问启动的进程按请求审批再代我审批退() {
        assert_eq!(
            claude_permission_ladder(PermissionMode::FullAccess, false),
            [PermissionMode::Manual, PermissionMode::Auto]
        );
        assert_eq!(
            claude_permission_ladder(PermissionMode::FullAccess, true),
            [PermissionMode::FullAccess]
        );
        for mode in [
            PermissionMode::Manual,
            PermissionMode::Auto,
            PermissionMode::Plan,
        ] {
            assert_eq!(claude_permission_ladder(mode, false), [mode]);
            assert_eq!(claude_permission_ladder(mode, true), [mode]);
        }
    }

    #[test]
    fn 进出worktree的结构化结果换算成会话目录() {
        let enter = json!({ "worktreePath": "D:\\repo\\.claude\\worktrees\\feat", "worktreeBranch": "worktree-feat" });
        assert_eq!(
            claude_worktree_switch_cwd("EnterWorktree", false, Some(&enter)),
            Some(std::path::PathBuf::from(
                "D:\\repo\\.claude\\worktrees\\feat"
            ))
        );
        let exit = json!({ "restoredCwd": "D:\\repo", "originalCwd": "D:\\old" });
        assert_eq!(
            claude_worktree_switch_cwd("ExitWorktree", false, Some(&exit)),
            Some(std::path::PathBuf::from("D:\\repo")),
            "落回的目录优先"
        );
        assert_eq!(
            claude_worktree_switch_cwd(
                "ExitWorktree",
                false,
                Some(&json!({ "originalCwd": "D:\\repo" }))
            ),
            Some(std::path::PathBuf::from("D:\\repo"))
        );
        // 失败、别的工具、没有结构化结果、空串都不算
        assert_eq!(
            claude_worktree_switch_cwd("EnterWorktree", true, Some(&enter)),
            None
        );
        assert_eq!(
            claude_worktree_switch_cwd("Bash", false, Some(&enter)),
            None
        );
        assert_eq!(
            claude_worktree_switch_cwd("EnterWorktree", false, None),
            None
        );
        assert_eq!(
            claude_worktree_switch_cwd(
                "EnterWorktree",
                false,
                Some(&json!({ "worktreePath": " " }))
            ),
            None
        );
    }

    #[test]
    fn 本会话允许把建议规则全部改成会话范围_计划审批与无建议不带() {
        let suggestions = vec![
            json!({ "type": "addRules", "rules": [{ "toolName": "Bash", "ruleContent": "ls:*" }],
                    "behavior": "allow", "destination": "localSettings" }),
            json!({ "type": "setMode", "mode": "acceptEdits", "destination": "userSettings" }),
        ];
        let rules = session_scoped_permissions("Bash", &suggestions).unwrap();
        let rules = rules.as_array().unwrap();
        assert_eq!(rules.len(), 2);
        assert!(
            rules.iter().all(|r| r["destination"] == "session"),
            "绝不写 settings 文件"
        );
        assert_eq!(rules[0]["rules"][0]["ruleContent"], "ls:*", "其余字段原样");
        assert_eq!(rules[1]["mode"], "acceptEdits");
        assert!(session_scoped_permissions("ExitPlanMode", &suggestions).is_none());
        assert!(session_scoped_permissions("Bash", &[]).is_none());
    }

    #[test]
    fn web_search_links_prefer_tool_use_result_and_cap_at_five() {
        let info = ClaudeToolInfo {
            name: "WebSearch".into(),
            read_path: None,
        };
        let hits: Vec<Value> = (0..7)
            .map(|i| json!({ "title": format!("t{i}"), "url": format!("https://e.com/{i}") }))
            .collect();
        let tool_use_result = json!({
            "query": "q",
            "results": ["model summary text", { "tool_use_id": "srvtoolu_1", "content": hits }]
        });
        let block = json!({ "type": "tool_result", "content": "Links: [{\"title\":\"x\",\"url\":\"https://x\"}]" });
        let meta = claude_tool_result_meta(&info, &block, Some(&tool_use_result)).unwrap();
        assert_eq!(meta.web_results.len(), MAX_WEB_RESULTS);
        assert_eq!(meta.web_results[0].url, "https://e.com/0");
        // 顶层结果解析不出时回落到正文里的 Links
        let meta = claude_tool_result_meta(&info, &block, Some(&json!({ "results": [] }))).unwrap();
        assert_eq!(meta.web_results[0].url, "https://x");
        // 正文没有 Links 也没顶层结果：不补报
        let plain = json!({ "type": "tool_result", "content": "nothing" });
        assert!(claude_tool_result_meta(&info, &plain, None).is_none());
    }

    #[test]
    fn subagent_start_meta_only_for_task_and_agent_with_fields() {
        let input = json!({ "subagent_type": "Explore", "model": " " });
        let meta = claude_subagent_start_meta("Agent", &input).unwrap();
        assert_eq!(meta.subagent.role.as_deref(), Some("Explore"));
        assert_eq!(meta.subagent.model, None);
        assert!(claude_subagent_start_meta("Task", &json!({ "description": "d" })).is_none());
        assert!(claude_subagent_start_meta("Bash", &input).is_none());
    }

    #[test]
    fn rate_limit_event_only_surfaces_warning_and_rejected() {
        // 形状取自 claude.exe 2.1.340 每回合都发的额度快照
        let event = |status: &str, utilization: f64| {
            json!({
                "type": "rate_limit_event",
                "rate_limit_info": {
                    "status": status,
                    "resetsAt": 1796871000,
                    "rateLimitType": "five_hour",
                    "overageStatus": "rejected",
                    "overageDisabledReason": "org_level_disabled",
                    "isUsingOverage": false,
                    "unifiedWindows": { "five_hour": { "utilization": utilization } }
                }
            })
        };
        assert!(rate_limit_notice(&event("allowed", 0.07)).is_none());
        assert!(rate_limit_notice(&json!({ "type": "rate_limit_event" })).is_none());

        match rate_limit_notice(&event("allowed_warning", 0.92)) {
            Some(DriverEvent::StructuredNotice {
                level,
                kind,
                text,
                action,
                ..
            }) => {
                assert_eq!(level, NoticeLevel::Warning);
                assert_eq!(kind, NoticeKind::Generic);
                assert!(
                    text.starts_with("Approaching 5-hour limit (92% used) · resets "),
                    "{text}"
                );
                assert!(action.is_none());
            }
            other => panic!("expected warning notice, got {other:?}"),
        }
        match rate_limit_notice(&event("rejected", 1.0)) {
            Some(DriverEvent::StructuredNotice {
                kind, text, action, ..
            }) => {
                // 额度用尽：不是登录问题，也不是立刻重试，额度重置后继续
                assert_eq!(kind, NoticeKind::QuotaExceeded);
                assert!(text.starts_with("5-hour limit reached · resets "), "{text}");
                assert_eq!(action, Some(NoticeAction::Continue));
            }
            other => panic!("expected usage-limit notice, got {other:?}"),
        }
    }

    #[test]
    fn api_retry_computes_retry_time_and_server_busy() {
        // Agent SDK `SDKAPIRetryMessage` 形状
        let overloaded = json!({
            "type": "system",
            "subtype": "api_retry",
            "attempt": 2,
            "max_retries": 10,
            "retry_delay_ms": 1500,
            "error_status": 529,
            "error": "server_error"
        });
        match claude_retry_event(&overloaded, 10_000) {
            DriverEvent::RateLimited {
                message,
                retry_attempt,
                max_attempts,
                retry_at_ms,
                server_busy,
                ..
            } => {
                assert_eq!(message, "529 Overloaded");
                assert_eq!((retry_attempt, max_attempts), (Some(2), Some(10)));
                assert_eq!(retry_at_ms, Some(11_500));
                assert!(server_busy);
            }
            other => panic!("expected RateLimited, got {other:?}"),
        }
        let limited = json!({
            "subtype": "api_retry",
            "attempt": 1,
            "max_retries": 10,
            "error_status": 429,
            "error": "rate_limit"
        });
        match claude_retry_event(&limited, 0) {
            DriverEvent::RateLimited {
                message,
                retry_at_ms,
                server_busy,
                ..
            } => {
                assert_eq!(message, "429 Too Many Requests");
                assert_eq!(retry_at_ms, None);
                assert!(!server_busy);
            }
            other => panic!("expected RateLimited, got {other:?}"),
        }
    }

    #[test]
    fn root_frame_accepts_missing_or_null_parent() {
        assert!(is_root_frame(
            &json!({ "type": "system", "subtype": "status" })
        ));
        assert!(is_root_frame(
            &json!({ "type": "system", "parent_tool_use_id": null })
        ));
        assert!(!is_root_frame(
            &json!({ "type": "system", "parent_tool_use_id": "toolu_1" })
        ));
    }

    #[test]
    fn held_compaction_failure_reports_only_when_it_mattered() {
        let failed = json!({
            "type": "system", "subtype": "status", "status": null,
            "compact_result": "failed", "compact_error": "Connection error."
        });
        let notice_text = |ev: Option<DriverEvent>| match ev {
            Some(DriverEvent::StructuredNotice {
                kind: NoticeKind::CompactFailed,
                text,
                ..
            }) => Some(text),
            Some(other) => panic!("unexpected {other:?}"),
            None => None,
        };
        let held = || {
            let mut p = ClaudeStreamParser::default();
            p.observe_compaction_result(&failed);
            p
        };
        // 自动压缩：回合照常完成不报，回合失败才报
        assert_eq!(
            notice_text(held().take_compaction_failure_notice(
                false,
                TurnOutcome::Completed,
                false
            )),
            None
        );
        assert_eq!(
            notice_text(held().take_compaction_failure_notice(false, TurnOutcome::Failed, true))
                .as_deref(),
            Some("Connection error.")
        );
        // /compact：没被 result 报成错就由这条说；result 已报错不重复；被停掉的都不报
        assert_eq!(
            notice_text(held().take_compaction_failure_notice(true, TurnOutcome::Completed, false))
                .as_deref(),
            Some("Connection error.")
        );
        assert_eq!(
            notice_text(held().take_compaction_failure_notice(true, TurnOutcome::Failed, true)),
            None
        );
        assert_eq!(
            notice_text(held().take_compaction_failure_notice(
                true,
                TurnOutcome::Interrupted,
                false
            )),
            None
        );
        // 之后压缩成功：先前的失败作废
        let mut p = held();
        p.observe_compaction_result(&json!({ "compact_result": "success" }));
        assert!(
            p.take_compaction_failure_notice(true, TurnOutcome::Completed, false)
                .is_none()
        );
        // 没给原因时用通用说法
        let mut p = ClaudeStreamParser::default();
        p.observe_compaction_result(&json!({ "compact_result": "failed" }));
        assert_eq!(
            notice_text(p.take_compaction_failure_notice(true, TurnOutcome::Completed, false))
                .as_deref(),
            Some("Context compaction failed")
        );
    }

    #[test]
    fn compact_boundary_becomes_compaction_divider_with_sizes() {
        let msg = json!({
            "type": "system",
            "subtype": "compact_boundary",
            "compact_metadata": { "trigger": "manual", "pre_tokens": 152000 }
        });
        match claude_compaction_notice(&msg) {
            DriverEvent::StructuredNotice {
                level,
                kind,
                details,
                action,
                ..
            } => {
                assert_eq!(level, NoticeLevel::Info);
                assert_eq!(kind, NoticeKind::ContextCompacted);
                assert!(action.is_none());
                let sizes = mt_app_core::agent_session::parse_compaction_sizes(details.as_deref());
                assert_eq!(sizes.before, Some(152_000));
                assert_eq!(sizes.after, None);
            }
            other => panic!("expected compaction notice, got {other:?}"),
        }
    }

    #[test]
    fn deny_message_carries_the_reason_like_orca() {
        assert_eq!(
            claude_deny_message("Bash", Some("  用 cargo check 就行 ")),
            "The user denied this action and said:\n用 cargo check 就行"
        );
        assert_eq!(
            claude_deny_message("Bash", Some("   ")),
            "User denied this action."
        );
        assert_eq!(
            claude_deny_message("Write", None),
            "User denied this action."
        );
        assert_eq!(
            claude_deny_message("ExitPlanMode", Some("先补测试")),
            "The user asked you to keep planning and said:\n先补测试"
        );
        assert!(claude_deny_message("ExitPlanMode", None).contains("call ExitPlanMode again"));
    }

    #[test]
    fn stopped_tool_results_count_as_interrupted_not_failed() {
        assert_eq!(
            claude_tool_result_status(false, false),
            ToolStatus::Completed
        );
        assert_eq!(
            claude_tool_result_status(false, true),
            ToolStatus::Completed
        );
        assert_eq!(claude_tool_result_status(true, false), ToolStatus::Failed);
        assert_eq!(
            claude_tool_result_status(true, true),
            ToolStatus::Interrupted
        );
    }

    #[test]
    fn parse_claude_commands_keeps_builtin_aliases_and_menu_description() {
        // 形状取自 claude.exe 2.1.340 的 `initialize.commands`
        let init = json!({ "commands": [
            { "name": "tdd", "description": "Test-driven development. (user)", "argumentHint": "", "descriptionEnding": " (user)" },
            { "name": "clear", "description": "Start a new session with empty context", "argumentHint": "[name]", "aliases": ["reset", "new"], "builtin": true },
            { "name": "design-sync", "description": "Long bundled skill text", "menuDescription": "Sync your design system", "builtin": true },
            { "name": "__remote-workflow", "description": "internal", "builtin": true }
        ] });
        let cmds = parse_claude_commands(&init);
        assert_eq!(cmds.len(), 3, "`__` 开头的内部命令不进菜单");
        assert!(!cmds[0].builtin && cmds[0].aliases.is_empty());
        assert!(cmds[1].builtin);
        assert_eq!(cmds[1].aliases, ["reset", "new"]);
        assert_eq!(cmds[2].description, "Sync your design system");
        // 参数提示原样带进菜单（空串 = 没有）
        assert_eq!(cmds[0].argument_hint, "");
        assert_eq!(cmds[1].argument_hint, "[name]");
    }

    #[test]
    fn resume_args_truncating_resume_always_forks() {
        assert!(claude_resume_args(None, true, Some("u-1")).is_empty());
        assert_eq!(
            claude_resume_args(Some("s-1"), false, None),
            ["--resume", "s-1"]
        );
        assert_eq!(
            claude_resume_args(Some("s-1"), true, None),
            ["--resume", "s-1", "--fork-session"]
        );
        assert_eq!(
            claude_resume_args(Some("s-1"), false, Some("u-9")),
            [
                "--resume",
                "s-1",
                "--fork-session",
                "--resume-session-at",
                "u-9"
            ]
        );
        assert_eq!(
            claude_resume_args(Some("s-1"), false, Some("")),
            ["--resume", "s-1"]
        );
    }

    #[test]
    fn build_claude_user_content_expands_leading_and_inline_skills() {
        let skills = vec![
            SkillOption {
                name: "deploy".into(),
                display_name: None,
                description: "Deploy".into(),
                short_description: None,
                path: Some("/repo/.claude/skills/deploy/SKILL.md".into()),
                scope: "project".into(),
                enabled: true,
                user_invocable: true,
                user_invocation_only: true,
            },
            SkillOption {
                name: "code-review".into(),
                display_name: None,
                description: "Review".into(),
                short_description: None,
                path: Some("/repo/.claude/skills/code-review/SKILL.md".into()),
                scope: "project".into(),
                enabled: true,
                user_invocable: true,
                user_invocation_only: false,
            },
        ];

        // 1. 开头单个 skill → 直接为 `/code-review ...` 字符串
        let sub1 = ComposerSubmission {
            text: "$code-review check diff".into(),
            attachments: vec![],
            steer: false,
            reply_to: None,
        };
        assert_eq!(
            build_claude_user_content(&sub1, &skills),
            Value::String("/code-review check diff".into())
        );

        // 2. 句中出现多个 skill → 拆成 leading + command 两个文本块
        let sub2 = ComposerSubmission {
            text: "先用 $deploy 上线，再用 $code-review 复核".into(),
            attachments: vec![],
            steer: false,
            reply_to: None,
        };
        let out = build_claude_user_content(&sub2, &skills);
        let arr = out.as_array().expect("expected two text blocks");
        assert_eq!(arr.len(), 2);
        assert!(
            arr[0]["text"]
                .as_str()
                .unwrap()
                .contains("/deploy [The user invoked this skill. Follow the instructions at: /repo/.claude/skills/deploy/SKILL.md]")
        );
        assert_eq!(arr[1]["text"].as_str(), Some("/code-review 复核"));
    }

    /// 12-10 E2E：推理块结束后标题一直是「思考过程」。流式看到开头的思考块在 `content_block_stop`
    /// 报出时长（开头 → 块结束），随后的整块 assistant 帧沿用同一个值；没流式看到开头的（子代理
    /// 整块到达）不报时长（orca 同口径：只有流式才有观察到的结束时间）。
    #[test]
    fn claude_streamed_thinking_reports_its_duration() {
        let mut p = ClaudeStreamParser {
            clock_ms: Some(1_000),
            ..Default::default()
        };
        let finished = |evs: &[DriverEvent]| {
            evs.iter().find_map(|e| match e {
                DriverEvent::ThinkingFinished { duration_ms, .. } => Some(*duration_ms),
                _ => None,
            })
        };
        p.on_stream_event(&json!({ "type": "message_start" }), None);
        p.on_stream_event(
            &json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "thinking", "thinking": "" } }),
            None,
        );
        p.clock_ms = Some(2_000);
        p.on_stream_event(
            &json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "thinking_delta", "thinking": "hmm" } }),
            None,
        );
        p.clock_ms = Some(4_500);
        let stop = p.on_stream_event(&json!({ "type": "content_block_stop", "index": 0 }), None);
        assert_eq!(finished(&stop), Some(Some(3_500)), "块开头到块结束");
        p.clock_ms = Some(4_700);
        let fin = p.on_assistant_blocks(&[json!({ "type": "thinking", "thinking": "hmm" })], None);
        assert_eq!(
            finished(&fin),
            Some(Some(3_500)),
            "整块帧沿用块结束时量的值"
        );

        // 子代理整块到达、没流式看到开头：不报时长
        let sub = p.on_assistant_blocks(
            &[json!({ "type": "thinking", "thinking": "sub thought" })],
            Some("toolu_task"),
        );
        assert_eq!(finished(&sub), Some(None));

        // 下一块重新计时
        p.clock_ms = Some(10_000);
        p.on_stream_event(
            &json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "thinking", "thinking": "" } }),
            None,
        );
        p.clock_ms = Some(10_800);
        let fin =
            p.on_assistant_blocks(&[json!({ "type": "thinking", "thinking": "again" })], None);
        assert_eq!(
            finished(&fin),
            Some(Some(800)),
            "没有块结束事件时按定稿帧算"
        );
    }

    /// 主线与子代理的流式块交错到达、块序号相同：各记各的 id，子代理的正文 / 思考带归属，
    /// 子代理的 TodoWrite 不顶主线计划；下一条 API 消息的块序号重来也不续进上一段正文。
    #[test]
    fn claude_keeps_subagent_stream_apart_from_the_main_reply() {
        let mut p = ClaudeStreamParser::default();
        let start_text = |idx: u64| json!({ "type": "content_block_start", "index": idx, "content_block": { "type": "text", "text": "" } });
        let text = |idx: u64, t: &str| json!({ "type": "content_block_delta", "index": idx, "delta": { "type": "text_delta", "text": t } });
        let sub = Some("toolu_task");

        let mut evs = Vec::new();
        evs.extend(p.on_stream_event(&json!({ "type": "message_start" }), None));
        evs.extend(p.on_stream_event(&start_text(0), None));
        evs.extend(p.on_stream_event(&text(0, "Main "), None));
        evs.extend(p.on_stream_event(&json!({ "type": "message_start" }), sub));
        evs.extend(p.on_stream_event(&start_text(0), sub));
        evs.extend(p.on_stream_event(&text(0, "sub says"), sub));
        evs.extend(p.on_stream_event(&text(0, "reply"), None));
        let main_ids: Vec<String> = evs
            .iter()
            .filter_map(|e| match e {
                DriverEvent::TextDelta { item_id, .. } => Some(item_id.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(main_ids.len(), 2);
        assert_eq!(main_ids[0], main_ids[1], "主线两段增量续在同一条正文上");
        let sub_ev = evs
            .iter()
            .find_map(|e| match e {
                DriverEvent::SubagentContent {
                    parent_tool_use_id,
                    event,
                } => Some((parent_tool_use_id.clone(), event.as_ref().clone())),
                _ => None,
            })
            .expect("子代理正文带归属");
        assert_eq!(sub_ev.0, "toolu_task");
        assert!(matches!(
            &sub_ev.1,
            DriverEvent::TextDelta { item_id, delta } if item_id != &main_ids[0] && delta == "sub says"
        ));

        // 子代理没流式的整块思考与正文：补全文、带归属；TodoWrite 不出计划
        let blocks = p.on_assistant_blocks(
            &[
                json!({ "type": "thinking", "thinking": "sub thinking" }),
                json!({ "type": "text", "text": "sub final" }),
                json!({ "type": "tool_use", "id": "sub-todo", "name": "TodoWrite", "input": { "todos": [{ "content": "x", "status": "pending" }] } }),
            ],
            sub,
        );
        assert!(blocks.iter().any(|e| matches!(
            e,
            DriverEvent::SubagentContent { event, .. }
                if matches!(event.as_ref(), DriverEvent::ThinkingDelta { delta, .. } if delta == "sub thinking")
        )));
        assert!(blocks.iter().any(|e| matches!(
            e,
            DriverEvent::SubagentContent { event, .. }
                if matches!(event.as_ref(), DriverEvent::TextReplaced { markdown, .. } if markdown == "sub final")
        )));
        assert!(
            !blocks
                .iter()
                .any(|e| matches!(e, DriverEvent::PlanUpdated { .. }))
        );

        // 主线定稿落在流式那条上
        let main_final =
            p.on_assistant_blocks(&[json!({ "type": "text", "text": "Main reply" })], None);
        assert!(matches!(
            main_final.as_slice(),
            [DriverEvent::TextReplaced { item_id, .. }] if item_id == &main_ids[0]
        ));

        // 下一条主线 API 消息：块序号又从 0 起，换新 id
        p.on_stream_event(&json!({ "type": "message_start" }), None);
        p.on_stream_event(&start_text(0), None);
        let next = p.on_stream_event(&text(0, "second"), None);
        assert!(matches!(
            next.as_slice(),
            [DriverEvent::TextDelta { item_id, .. }] if item_id != &main_ids[0]
        ));
    }

    #[test]
    fn claude_parses_d1_to_d4_todo_subagent_diff_and_exit_code() {
        let mut parser = ClaudeStreamParser::default();

        // D3: TodoWrite -> PlanUpdated
        let todo_events = parser.on_assistant_blocks(
            &[json!({
                "type": "tool_use",
                "id": "todo-1",
                "name": "TodoWrite",
                "input": {
                    "todos": [
                        { "content": "Inspect diff", "status": "completed" },
                        { "content": "Run tests", "status": "in_progress" },
                        { "content": "Cleanup", "status": "cancelled" }
                    ]
                }
            })],
            None,
        );
        assert!(todo_events.iter().any(|e| matches!(
            e,
            DriverEvent::PlanUpdated { steps, .. }
                if steps.len() == 3
                    && steps[0].status == PlanStepStatus::Completed
                    && steps[1].status == PlanStepStatus::InProgress
                    && steps[2].status == PlanStepStatus::Cancelled
        )));

        // D4: 子代理归属 parent_tool_use_id
        let child_events = parser.on_assistant_blocks(
            &[json!({
                "type": "tool_use",
                "id": "child-read-1",
                "name": "Read",
                "input": { "file_path": "src/lib.rs" }
            })],
            Some("subagent-task-1"),
        );
        assert!(matches!(
            child_events.first(),
            Some(DriverEvent::ToolStarted {
                item_id,
                parent_tool_use_id: Some(parent),
                ..
            }) if item_id == "child-read-1" && parent == "subagent-task-1"
        ));

        // D2: Write -> Added + unified diff
        let write_diff = extract_claude_tool_diff(
            "Write",
            &json!({ "file_path": "src/new.rs", "content": "fn hello() {}\n" }),
        )
        .expect("write diff");
        assert_eq!(write_diff.change_kind, DiffChangeKind::Added);
        assert_eq!(write_diff.added_lines, 1);
        assert!(write_diff.preview_patch.contains("+++ b/src/new.rs"));

        // D1: exit_code 解析
        assert_eq!(
            extract_claude_exit_code(&json!({}), "Exit code 2\nfailed", true),
            Some(2)
        );
        assert_eq!(
            extract_claude_exit_code(&json!({ "exit_code": 127 }), "", true),
            Some(127)
        );
    }

    fn completed_events(
        events: &[DriverEvent],
    ) -> Vec<(&str, ToolStatus, Option<&str>, Option<u64>)> {
        events
            .iter()
            .filter_map(|e| match e {
                DriverEvent::ToolCompleted {
                    item_id,
                    output_text,
                    status,
                    duration_ms,
                    ..
                } => Some((
                    item_id.as_str(),
                    *status,
                    output_text.as_deref(),
                    *duration_ms,
                )),
                _ => None,
            })
            .collect()
    }

    /// 真实帧：orca `claude-subagent-permission-frames.json` 的 bg-allow 场景（Claude Code
    /// 2.1.280 抓帧；2.1.340 的 E2E 回执正文与 `tool_use_result` 同口径）。
    #[test]
    fn 后台子代理_发起回执不结算_通知并回回答与耗时() {
        let tid = "toolu_0113cofGsD2kJXoxmbapdZbE";
        let mut parser = ClaudeStreamParser::default();
        parser.on_assistant_blocks(
            &[json!({
                "type": "tool_use", "id": tid, "name": "Agent",
                "input": {
                    "description": "Touch probe file", "subagent_type": "general-purpose",
                    "run_in_background": true, "prompt": "touch c9-probe-bg.txt"
                },
                "caller": { "type": "direct" }
            })],
            None,
        );
        let started = parser.on_task_frame(&json!({
            "type": "system", "subtype": "task_started", "task_id": "abf3e75543ca0d2a2",
            "tool_use_id": tid, "description": "Touch probe file",
            "subagent_type": "general-purpose", "is_backgrounded": true, "spawn_depth": 1,
            "task_type": "local_agent", "prompt": "touch c9-probe-bg.txt"
        }));
        assert!(started.iter().any(|e| matches!(
            e,
            DriverEvent::ToolMetaUpdated { item_id, meta } if item_id == tid && meta.subagent.background
        )));

        let receipt = json!({
            "tool_use_id": tid, "type": "tool_result",
            "content": [{ "type": "text", "text": "Async agent launched successfully. (This tool result is internal metadata — never quote or paste any part of it, including the agentId below, into a user-facing reply.)\nagentId: abf3e75543ca0d2a2 (internal ID - do not mention to user. Use SendMessage with to: 'abf3e75543ca0d2a2', summary: '<5-10 word recap>' to continue this agent.)\nThe agent is working in the background. You will be notified automatically when it completes." }]
        });
        let tool_use_result = json!({
            "isAsync": true, "status": "async_launched", "agentId": "abf3e75543ca0d2a2",
            "description": "Touch probe file", "resolvedModel": "claude-opus-5-5[1m]",
            "outputFile": "/private/tmp/tasks/abf3e75543ca0d2a2.output", "canReadOutputFile": true
        });
        let launched =
            parser.on_tool_result(tid, &receipt, Some(&tool_use_result), false, i64::MAX);
        // 回执不进行、不记发起耗时，行保持运行中
        assert_eq!(
            completed_events(&launched),
            vec![(tid, ToolStatus::Running, None, None)]
        );
        let bg_pos = launched
            .iter()
            .position(|e| matches!(e, DriverEvent::ToolMetaUpdated { meta, .. } if meta.subagent.background))
            .expect("回执也标后台");
        let done_pos = launched
            .iter()
            .position(|e| matches!(e, DriverEvent::ToolCompleted { .. }))
            .unwrap();
        assert!(bg_pos < done_pos, "先标后台，回合收尾才不会把它结算掉");

        // 主线回合收尾后，子代理还在跑：进度帧只补用量
        parser.reset_for_next_turn();
        let progress = parser.on_task_frame(&json!({
            "type": "system", "subtype": "task_progress", "task_id": "abf3e75543ca0d2a2",
            "tool_use_id": tid, "description": "Running Create empty probe file",
            "subagent_type": "general-purpose",
            "usage": { "total_tokens": 13595, "tool_uses": 1, "duration_ms": 2339 },
            "last_tool_name": "Bash"
        }));
        assert!(completed_events(&progress).is_empty());
        // task_updated 只有 task_id，没有 tool_use_id：不归任何一行
        assert!(
            parser
                .on_task_frame(&json!({
                    "type": "system", "subtype": "task_updated", "task_id": "abf3e75543ca0d2a2",
                    "patch": { "status": "completed", "end_time": 1790237089606u64 }
                }))
                .is_empty()
        );

        let summary = "Created `c9-probe-bg.txt` in `/Users/user/orca-qa/c9/capture/work`.";
        let notification = json!({
            "type": "system", "subtype": "task_notification", "task_id": "abf3e75543ca0d2a2",
            "tool_use_id": tid, "status": "completed",
            "output_file": "/private/tmp/tasks/abf3e75543ca0d2a2.output",
            "summary": summary,
            "usage": { "total_tokens": 17106, "tool_uses": 1, "duration_ms": 10017 }
        });
        let finished = parser.on_task_frame(&notification);
        assert_eq!(
            completed_events(&finished),
            vec![(tid, ToolStatus::Completed, Some(summary), Some(10017))]
        );
        assert!(finished.iter().any(|e| matches!(
            e,
            DriverEvent::ToolMetaUpdated { meta, .. }
                if meta.subagent.total_tokens == Some(17106) && meta.subagent.total_duration_ms == Some(10017)
        )));
        // 同一条通知再来一次不重复结算
        assert!(completed_events(&parser.on_task_frame(&notification)).is_empty());
    }

    #[test]
    fn 后台命令任务帧进名册_子代理任务帧带_task_id() {
        let mut parser = ClaudeStreamParser::default();
        let started = parser.on_task_frame(&json!({
            "type": "system", "subtype": "task_started", "task_id": "b1",
            "tool_use_id": "toolu_bash", "description": "npm run dev",
            "task_type": "local_bash"
        }));
        assert!(matches!(
            started.as_slice(),
            [DriverEvent::BackgroundTaskUpdated(t)]
                if t.task_id == "b1" && t.kind == BackgroundTaskKind::Command
                    && t.state == BackgroundTaskState::Running && t.description == "npm run dev"
                    && t.tool_use_id.as_deref() == Some("toolu_bash")
        ));
        // 只带 task_id 的 task_updated 也认得出是它
        let updated = parser.on_task_frame(&json!({
            "type": "system", "subtype": "task_updated", "task_id": "b1",
            "patch": { "status": "killed" }
        }));
        assert!(matches!(
            updated.as_slice(),
            [DriverEvent::BackgroundTaskUpdated(t)]
                if t.task_id == "b1" && t.state == BackgroundTaskState::Stopped
                    && t.ended_at_ms.is_some()
        ));
        // 子代理任务帧不进名册，`task_id` 随用量并到 Task 行上（停它要用）
        let agent = parser.on_task_frame(&json!({
            "type": "system", "subtype": "task_started", "task_id": "a1",
            "tool_use_id": "toolu_task", "task_type": "local_agent", "subagent_type": "Explore"
        }));
        assert!(matches!(
            agent.as_slice(),
            [DriverEvent::ToolMetaUpdated { item_id, meta }]
                if item_id == "toolu_task" && meta.subagent.task_id.as_deref() == Some("a1")
        ));
        // 不认识的 task_id 的通知不进名册
        assert!(
            parser
                .on_task_frame(&json!({
                    "type": "system", "subtype": "task_updated", "task_id": "zzz",
                    "patch": { "status": "completed" }
                }))
                .is_empty()
        );
    }

    #[test]
    fn 后台子代理_没有任务帧也认回执_被停算中断_前台子代理照常结算() {
        let mut parser = ClaudeStreamParser::default();
        parser.on_assistant_blocks(
            &[
                json!({ "type": "tool_use", "id": "bg", "name": "Task",
                        "input": { "description": "d", "prompt": "p", "run_in_background": true } }),
                json!({ "type": "tool_use", "id": "fg", "name": "Agent",
                        "input": { "description": "d", "prompt": "p" } }),
            ],
            None,
        );
        // 没有 task_started、一条消息里多个结果（顶层 tool_use_result 归属不定）：只看回执正文
        let launched = parser.on_tool_result(
            "bg",
            &json!({ "tool_use_id": "bg", "type": "tool_result",
                     "content": "Async agent launched successfully.\nagentId: a1" }),
            None,
            false,
            0,
        );
        assert_eq!(
            completed_events(&launched),
            vec![("bg", ToolStatus::Running, None, None)]
        );
        let report = "[Subagent hand-back] The subagent finished. The report follows:\n  all good\nagentId: a2";
        let fg = parser.on_tool_result(
            "fg",
            &json!({ "tool_use_id": "fg", "type": "tool_result", "content": [{ "type": "text", "text": report }] }),
            Some(&json!({ "status": "completed", "totalTokens": 900, "totalDurationMs": 4200, "totalToolUseCount": 2 })),
            false,
            0,
        );
        assert_eq!(completed_events(&fg)[0].1, ToolStatus::Completed);
        assert_eq!(
            completed_events(&fg)[0].2,
            Some(report),
            "包装由时间线剥，驱动原样交"
        );
        // 前台子代理的通知不归这里结算
        assert!(
            completed_events(&parser.on_task_frame(&json!({
                "type": "system", "subtype": "task_notification", "tool_use_id": "fg",
                "status": "completed", "summary": "x"
            })))
            .is_empty()
        );
        let killed = parser.on_task_frame(&json!({
            "type": "system", "subtype": "task_notification", "tool_use_id": "bg",
            "status": "killed", "usage": { "total_tokens": 10, "tool_uses": 0, "duration_ms": 800 }
        }));
        assert_eq!(
            completed_events(&killed),
            vec![("bg", ToolStatus::Interrupted, None, Some(800))]
        );
    }

    fn last_plan(events: &[DriverEvent]) -> Option<(&str, Vec<(String, PlanStepStatus)>)> {
        events.iter().rev().find_map(|e| match e {
            DriverEvent::PlanUpdated { item_id, steps } => Some((
                item_id.as_str(),
                steps.iter().map(|s| (s.label.clone(), s.status)).collect(),
            )),
            _ => None,
        })
    }

    #[test]
    fn 任务清单_taskcreate_taskupdate_折成全量计划_todowrite_照旧() {
        let mut parser = ClaudeStreamParser::default();
        let create = |id: &str, subject: &str| {
            json!({ "type": "tool_use", "id": id, "name": "TaskCreate",
                    "input": { "subject": subject, "description": format!("do {subject}"),
                               "activeForm": format!("Doing {subject}") } })
        };
        let events = parser.on_assistant_blocks(
            &[
                create("tc1", "Step A"),
                create("tc2", "Step B"),
                create("tc3", "Step C"),
            ],
            None,
        );
        let (_, steps) = last_plan(&events).expect("建一条报一次全量");
        assert_eq!(steps.len(), 3);
        assert!(steps.iter().all(|(_, s)| *s == PlanStepStatus::Pending));

        // 任务号：顶层 tool_use_result.task.id，或正文 `Task #N created successfully`
        let r1 = parser.on_tool_result(
            "tc1",
            &json!({ "tool_use_id": "tc1", "type": "tool_result",
                     "content": "Task #1 created successfully: Step A" }),
            Some(&json!({ "task": { "id": "1", "subject": "Step A" } })),
            false,
            0,
        );
        assert!(last_plan(&r1).is_none(), "回填任务号不改清单");
        parser.on_tool_result(
            "tc2",
            &json!({ "tool_use_id": "tc2", "type": "tool_result",
                     "content": [{ "type": "text", "text": "Task #2 created successfully: Step B" }] }),
            None,
            false,
            0,
        );
        // 建失败：撤掉挂上的那条
        let r3 = parser.on_tool_result(
            "tc3",
            &json!({ "tool_use_id": "tc3", "type": "tool_result", "is_error": true,
                     "content": "<tool_use_error>InputValidationError</tool_use_error>" }),
            None,
            false,
            0,
        );
        assert_eq!(last_plan(&r3).unwrap().1.len(), 2);

        let update = |id: &str, input: Value| json!({ "type": "tool_use", "id": id, "name": "TaskUpdate", "input": input });
        let ev = parser.on_assistant_blocks(
            &[update(
                "tu1",
                json!({ "taskId": "1", "status": "in_progress" }),
            )],
            None,
        );
        assert_eq!(
            last_plan(&ev).unwrap().1,
            vec![
                ("Step A".to_string(), PlanStepStatus::InProgress),
                ("Step B".to_string(), PlanStepStatus::Pending)
            ]
        );
        // 跨回合：清单是会话级的，下一回合接着改
        parser.reset_for_next_turn();
        let ev = parser.on_assistant_blocks(
            &[
                update("tu2", json!({ "taskId": 1, "status": "completed" })),
                update("tu3", json!({ "taskId": "2", "status": "deleted" })),
            ],
            None,
        );
        let (item_id, steps) = last_plan(&ev).unwrap();
        assert_eq!(item_id, "claude-plan-1");
        assert_eq!(
            steps,
            vec![("Step A".to_string(), PlanStepStatus::Completed)]
        );
        // 状态没变、不认识又没标题的任务号、子代理的任务：都不报
        let ev = parser.on_assistant_blocks(
            &[
                update("tu4", json!({ "taskId": "1", "status": "completed" })),
                update("tu5", json!({ "taskId": "9", "status": "in_progress" })),
            ],
            None,
        );
        assert!(last_plan(&ev).is_none());
        let ev = parser.on_assistant_blocks(&[create("sub-tc", "Sub step")], Some("toolu_parent"));
        assert!(last_plan(&ev).is_none());
        // 续接前建的任务：带标题的 TaskUpdate 补一条
        let ev = parser.on_assistant_blocks(
            &[update(
                "tu6",
                json!({ "taskId": "7", "subject": "Earlier", "status": "in_progress" }),
            )],
            None,
        );
        assert_eq!(last_plan(&ev).unwrap().1.len(), 2);

        // 旧版 TodoWrite 照旧整份替换
        let ev = parser.on_assistant_blocks(
            &[
                json!({ "type": "tool_use", "id": "todo", "name": "TodoWrite",
                      "input": { "todos": [{ "content": "x", "status": "pending" }] } }),
            ],
            None,
        );
        assert_eq!(
            last_plan(&ev).unwrap().1,
            vec![("x".to_string(), PlanStepStatus::Pending)]
        );
    }

    #[test]
    fn claude_parses_d5_plan_approval_and_decision_reason_and_blocked_path() {
        let plan = build_claude_interaction(
            "req-plan-1",
            "ExitPlanMode",
            &json!({ "tool_use_id": "tu-plan" }),
            &json!({ "plan": "## Step 1\nUpdate schema" }),
        );
        assert!(matches!(
            plan,
            PendingInteraction::PlanApproval {
                request_id,
                plan_markdown,
                ..
            } if request_id == "req-plan-1" && plan_markdown.contains("Update schema")
        ));

        let approval = build_claude_interaction(
            "req-bash-1",
            "Bash",
            &json!({
                "tool_use_id": "tu-bash",
                "decision_reason": "Command touches files outside workspace",
                "blocked_path": "/etc/hosts"
            }),
            &json!({ "command": "cat /etc/hosts" }),
        );
        assert!(matches!(
            approval,
            PendingInteraction::ToolApproval {
                decision_reason: Some(r),
                blocked_path: Some(p),
                ..
            } if r.contains("outside workspace") && p == "/etc/hosts"
        ));
    }

    #[test]
    fn claude_parses_rate_limit_event_and_get_usage_quotas() {
        let ev = json!({
            "type": "rate_limit_event",
            "rate_limit_info": {
                "status": "allowed",
                "resetsAt": 1796972400,
                "rateLimitType": "five_hour",
                "unifiedWindows": {
                    "seven_day": {
                        "utilization": 0.23,
                        "resetsAt": 1797166800,
                        "status": "allowed"
                    },
                    "five_hour": {
                        "utilization": 0.84,
                        "resetsAt": 1796972400,
                        "status": "allowed_warning"
                    }
                }
            }
        });
        let q = parse_claude_rate_limit_quota(&ev, Some("Claude Max".into()), 1234).unwrap();
        assert_eq!(q.plan_label.as_deref(), Some("Claude Max"));
        assert_eq!(q.groups.len(), 1);
        let wins = &q.groups[0].windows;
        assert_eq!(wins.len(), 2);
        assert_eq!(wins[0].label, "5h");
        assert_eq!(wins[0].used_percent_rounded(), 84);
        assert_eq!(wins[0].resets_at_secs, Some(1796972400));
        assert_eq!(wins[0].status, QuotaWindowStatus::Warning);
        assert_eq!(wins[1].label, "7d");
        assert_eq!(wins[1].used_percent_rounded(), 23);
        assert_eq!(wins[1].resets_at_secs, Some(1797166800));
        assert_eq!(wins[1].status, QuotaWindowStatus::Normal);

        let usage_resp = json!({
            "subscription_type": "max",
            "rate_limits_available": true,
            "rate_limits": {
                "five_hour": {
                    "utilization": 85,
                    "utilization_precise": 84.4,
                    "resets_at": "2026-12-11T06:59:59+00:00",
                    "locked_reason": null
                },
                "seven_day": {
                    "utilization": 23,
                    "utilization_precise": 22.8,
                    "resets_at": "2026-12-13T12:59:59+00:00",
                    "locked_reason": null
                },
                "seven_day_opus": null
            }
        });
        let q2 = parse_claude_get_usage_quota(&usage_resp, None, 2000).unwrap();
        assert_eq!(q2.plan_label.as_deref(), Some("Claude Max"));
        let wins2 = &q2.groups[0].windows;
        assert_eq!(wins2.len(), 2);
        assert_eq!(wins2[0].label, "5h");
        assert_eq!(wins2[0].used_percent_rounded(), 84);
        assert!(wins2[0].resets_at_secs.is_some());
        assert_eq!(wins2[1].label, "7d");
        assert_eq!(wins2[1].used_percent_rounded(), 23);

        // API key 等不可用场景返回 None
        let unavail = json!({ "rate_limits_available": false, "rate_limits": null });
        assert!(parse_claude_get_usage_quota(&unavail, None, 2000).is_none());
    }

    #[test]
    fn claude_fable_overage_included_标签与_model_scoped_去重合并及限流提示() {
        // 1. rate_limit_event 携带 seven_day_overage_included（Claude Max Fable 7 天额度）
        let ev = json!({
            "type": "rate_limit_event",
            "rate_limit_info": {
                "status": "allowed",
                "resetsAt": 1797166800,
                "rateLimitType": "five_hour",
                "unifiedWindows": {
                    "seven_day_overage_included": {
                        "utilization": 0.01,
                        "resetsAt": 1797166800,
                        "status": "allowed"
                    },
                    "seven_day": {
                        "utilization": 0.61,
                        "resetsAt": 1797166800,
                        "status": "allowed"
                    },
                    "five_hour": {
                        "utilization": 0.46,
                        "resetsAt": 1797166800,
                        "status": "allowed"
                    }
                }
            }
        });
        let q = parse_claude_rate_limit_quota(&ev, Some("Claude Max".into()), 3000).unwrap();
        let wins = &q.groups[0].windows;
        assert_eq!(
            wins.iter().map(|w| w.label.as_str()).collect::<Vec<_>>(),
            vec!["5h", "7d", "7d Fable"]
        );
        assert_eq!(wins[2].id, "seven_day_overage_included");
        assert_eq!(wins[2].used_percent_rounded(), 1);

        // 2. get_usage 经 model_scoped 返回 Fable，与后续 rate_limit_event 合并成同一条窗口不重复
        let usage_resp = json!({
            "subscription_type": "max",
            "rate_limits_available": true,
            "rate_limits": {
                "five_hour": {
                    "utilization": 40,
                    "resets_at": "2026-12-13T13:00:00+00:00"
                },
                "seven_day": {
                    "utilization": 60,
                    "resets_at": "2026-12-13T13:00:00+00:00"
                },
                "model_scoped": [
                    {
                        "display_name": "Fable",
                        "utilization": 1,
                        "utilization_precise": 0.8,
                        "resets_at": "2026-12-13T13:00:00+00:00"
                    }
                ],
                "extra_usage": {
                    "is_enabled": true,
                    "utilization": 99
                }
            }
        });
        let mut merged = parse_claude_get_usage_quota(&usage_resp, None, 2000).unwrap();
        assert_eq!(
            merged.groups[0]
                .windows
                .iter()
                .map(|w| (w.id.as_str(), w.label.as_str(), w.used_percent_rounded()))
                .collect::<Vec<_>>(),
            vec![
                ("five_hour", "5h", 40),
                ("seven_day", "7d", 60),
                ("seven_day_overage_included", "7d Fable", 1),
            ]
        );
        merged.merge_from(q);
        assert_eq!(merged.groups[0].windows.len(), 3);
        assert_eq!(merged.groups[0].windows[2].label, "7d Fable");
        assert_eq!(merged.groups[0].windows[0].used_percent_rounded(), 46);

        // 3. Fable 限流提醒同样输出可读的 weekly Fable 文案
        let warn = rate_limit_notice(&json!({
            "type": "rate_limit_event",
            "rate_limit_info": {
                "status": "allowed_warning",
                "rateLimitType": "seven_day_overage_included",
                "utilization": 0.82
            }
        }));
        assert!(matches!(
            warn,
            Some(DriverEvent::StructuredNotice { ref text, .. })
                if text == "Approaching weekly Fable limit (82% used)"
        ));
        let rej = rate_limit_notice(&json!({
            "type": "rate_limit_event",
            "rate_limit_info": {
                "status": "rejected",
                "rateLimitType": "seven_day_overage_included"
            }
        }));
        assert!(matches!(
            rej,
            Some(DriverEvent::StructuredNotice { ref text, kind: NoticeKind::QuotaExceeded, .. })
                if text == "Weekly Fable limit reached"
        ));
    }

    #[test]
    fn claude_image_block_uses_magic_bytes_mime_over_mismatched_extension() {
        let dir = std::env::temp_dir().join(format!("mt-claude-magic-mime-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let fake_png = dir.join("actually-jpeg.png");
        // JPEG 魔数 FF D8 FF，后缀却误写成 .png
        std::fs::write(&fake_png, b"\xff\xd8\xff\xe0\x00\x10JFIF").unwrap();

        let sub = ComposerSubmission {
            text: "look".into(),
            attachments: vec![MessageAttachment::LocalImage {
                path: fake_png.to_string_lossy().into_owned(),
                name: "actually-jpeg.png".into(),
            }],
            steer: false,
            reply_to: None,
        };
        let payload = build_claude_user_content(&sub, &[]);
        let arr = payload
            .as_array()
            .expect("带图片时应输出 content block 数组");
        assert_eq!(
            arr[0]["source"]["media_type"].as_str(),
            Some("image/jpeg"),
            "驱动必须以真实字节魔数为准，避免与扩展名矛盾被 Claude API 400 拒收"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
