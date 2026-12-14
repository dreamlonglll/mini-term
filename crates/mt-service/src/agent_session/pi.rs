//! pi（earendil-works/pi）`pi --mode rpc` 结构化驱动（单会话按需进程），对标 orca `src/main/pi/rpc`。
//!
//! 协议口径（pi 1.9 `dist/modes/rpc/rpc-mode.js` 实读 + orca 实现）：
//! 1. **严格 JSONL**（只按 LF 切行）。命令 `{id, type, ...}`，回包 `{id, type: "response", command,
//!    success, data | error}`，id 原样带回；pi 并发处理命令，回包可能乱序，一律按 id 对。
//! 2. **`prompt` 的回包在「预检」之后才发**（技能展开、扩展命令、鉴权校验），`data.disposition` 为
//!    `started` / `queued` / `handled`；扩展命令里弹的对话框也在预检之内，回包可能等用户答完对话框
//!    才到 —— 发送不设超时，也不在持着驱动句柄锁时等它（见 `AgentSessionManager` 的 pi 分支）。
//! 3. **回合收尾照 orca**：`agent_start` … `agent_end{willRetry}` … `agent_settled{aborted}`，自动重试
//!    与自动压缩夹在 `agent_end` 与 `agent_settled` 之间。收到 `agent_settled`（或不再重试的
//!    `agent_end`，兼容没有 `agent_settled` 的旧版）后发 `get_state` 确认空闲（不在流式、不在压缩、
//!    没有排队消息）才收尾；确认期间来了新事件就作废这次确认（[`PiTurnState::revision`]）。
//! 4. **扩展对话框** `extension_ui_request`：`confirm` → 审批卡，`select` / `input` / `editor` →
//!    提问卡，回 `extension_ui_response {id, confirmed | value | cancelled}`；`notify` / `setStatus` /
//!    `setWidget` / `setTitle` / `set_editor_text` 是终端装饰，不进聊天（orca 同口径）。
//! 5. **没有权限档与 Plan**：工具一律直接执行，权限选择器不出（`PermissionMode::modes_for`）。
//! 6. **插话**：回合进行中发 `prompt(streamingBehavior = "steer")`；空闲时带 `followUp`（不在流式时
//!    pi 忽略它）。`/compact [说明]` 截下来走 RPC `compact`（TUI 内置命令经 `prompt` 不生效）；
//!    `$技能` 换成 pi 认的开头 `/skill:<名字> `。
//! 7. **续接 / 分叉**：会话 id（uuid）就是 `cli_session_id`，启动时按 id 在本项目的会话目录里找到
//!    会话文件，`--session <文件>` / `--fork <文件>`；不传 `--session <id>` —— id 只在别的项目里
//!    匹配到时 pi 会在 stdout 上问「要不要 fork 过来」，冲掉 RPC 帧。
//! 8. 关 stdin 即优雅退出。

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use base64::Engine as _;
use mt_ai::AgentKind;
use mt_app_core::agent_session::{
    AgentErrorInfo, ApprovalDecision, ApprovalDetail, CompactionSizes, ComposerSubmission,
    ContextUsageUpdate, DiffChangeKind, DriverEvent, EffortOption, InlineFileDiff,
    InteractionReply, InteractiveQuestion, InteractiveQuestionOption, MessageAttachment,
    ModelOption, NoticeKind, NoticeLevel, PendingInteraction, SkillOption, SlashCommandOption,
    ToolStatus, TurnOutcome, build_unified_file_patch, compaction_details_json,
    format_effort_label, plan_claude_skill_dispatch, retry_is_server_busy,
};
use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use tokio::process::ChildStdin;
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot};

use super::codex::count_patch_lines;
use super::transport::{read_jsonl_line, spawn_stdio_process, write_jsonl_line};

/// 普通命令（`get_state` / `set_model` / `get_session_stats` …）的回包超时。
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// 启动后第一条 `get_state`：pi 冷启要加载扩展与模型目录，给足时间（orca 不设超时）。
const STARTUP_TIMEOUT: Duration = Duration::from_secs(60);
/// `abort` 要等 pi 真停下来才回包。
const ABORT_TIMEOUT: Duration = Duration::from_secs(15);
/// pi 没有任何可用（已登录）模型时的提示（orca 同文）。
const NO_AUTH_MESSAGE: &str = "Pi has no authenticated model provider available.";
/// pi 的推理强度档位（`ThinkingLevel`），按从低到高排列。
const PI_THINKING_LEVELS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];
/// 编辑 / 写文件的预览补丁最多保留的正文行数。
const PREVIEW_PATCH_MAX_LINES: usize = 400;

/// 单个正在运行的 `pi --mode rpc` 进程。
pub struct PiSessionProcess {
    stdin: Arc<AsyncMutex<Option<ChildStdin>>>,
    req_seq: AtomicU64,
    pending: Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value>>>>>,
    graceful: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    event_tx: mpsc::UnboundedSender<DriverEvent>,
    turn: Mutex<PiTurnState>,
    parser: Mutex<PiEventParser>,
    /// 还挂着的扩展对话框（request id → 回包时要用的形状）。
    dialogs: Mutex<HashMap<String, PiDialog>>,
    /// `get_available_models` 的缓存（切模型时取档位表）。
    models: Mutex<Vec<PiModel>>,
}

/// 握手结果。
pub struct PiInitResult {
    pub process: Arc<PiSessionProcess>,
    pub session_id: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub models: Vec<ModelOption>,
    pub commands: Vec<SlashCommandOption>,
    pub skills: Vec<SkillOption>,
}

/// 启动参数里的会话来源。
#[derive(Clone, Copy, Debug)]
pub enum PiSessionSource<'a> {
    /// 新会话。
    Fresh,
    /// 不落会话文件（测试 / 一次性会话，`--no-session`）。
    Ephemeral,
    /// 续接这个会话文件。
    Resume(&'a Path),
    /// 把这个会话文件分叉到当前目录（新 id）。
    Fork(&'a Path),
}

impl PiSessionSource<'_> {
    fn args(self) -> Vec<String> {
        match self {
            Self::Fresh => Vec::new(),
            Self::Ephemeral => vec!["--no-session".to_string()],
            Self::Resume(file) => {
                vec!["--session".to_string(), file.to_string_lossy().into_owned()]
            }
            Self::Fork(file) => vec!["--fork".to_string(), file.to_string_lossy().into_owned()],
        }
    }
}

/// 回合进行状态（照 orca `PiRpcTurns`）。
#[derive(Debug, Default)]
struct PiTurnState {
    /// 宿主眼里有一个回合在跑（发了消息 / pi 自己开了一轮 / `/compact`）。
    open: bool,
    /// 每来一个会改变回合的事件就 +1：空闲确认发出后有新事件，确认作废。
    revision: u64,
    /// 已收到收尾信号、正在确认空闲。
    settling: bool,
    /// pi 正在压缩上下文（压缩期间不收尾）。
    compacting: bool,
    /// 用户发过 `/compact`：压缩失败由那条请求报，不由 `compaction_end` 再报一遍。
    compact_requested: bool,
    /// 用户点了停止。
    interrupt_requested: bool,
    /// pi 报这一轮是被打断的（`agent_settled{aborted}`）。
    aborted: bool,
    /// 这一轮的失败（assistant `stopReason = "error"` / 自动重试最终失败）。
    failure: Option<String>,
    /// pi 自己开的轮次计数（扩展唤醒等没有用户消息的轮次）。
    run_seq: u64,
}

impl PiTurnState {
    fn touch(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.settling = false;
    }

    fn open_for_send(&mut self) {
        self.open = true;
        self.touch();
        self.failure = None;
        self.interrupt_requested = false;
        self.aborted = false;
    }
}

/// 扩展对话框的回包形状。
#[derive(Clone, Debug, PartialEq, Eq)]
enum PiDialog {
    Confirm,
    /// 单选：回包要原样带回 pi 给的选项字符串（界面上空串显示成「Empty value」）。
    Select {
        options: Vec<String>,
    },
    /// `input` / `editor`：自由文本。
    Text,
}

/// `get_available_models` 的一项。
#[derive(Clone, Debug, PartialEq, Eq)]
struct PiModel {
    provider: String,
    id: String,
    name: Option<String>,
    context_window: Option<u64>,
    efforts: Vec<String>,
}

impl PiModel {
    fn option_id(&self) -> String {
        format!("{}/{}", self.provider, self.id)
    }
}

impl PiSessionProcess {
    /// `ssh_feed`：本会话的 SSH 交互抄送地址（见 `crate::ssh_activity`），有就注入进程环境。
    pub async fn spawn_and_initialize(
        binary_override: Option<&Path>,
        cwd: &Path,
        source: PiSessionSource<'_>,
        model: Option<&str>,
        effort: Option<&str>,
        ssh_feed: Option<&str>,
        tx: mpsc::UnboundedSender<DriverEvent>,
    ) -> Result<PiInitResult> {
        let mut args = vec!["--mode".to_string(), "rpc".to_string()];
        args.extend(source.args());
        let env: Vec<(&str, &str)> = ssh_feed
            .map(|feed| (crate::ssh_activity::feed_env_name(), feed))
            .into_iter()
            .collect();
        let transport = spawn_stdio_process("pi", &args, cwd, binary_override, &env)?;

        let generation = format!("{:x}", chrono::Utc::now().timestamp_millis());
        let proc_arc = Arc::new(Self {
            stdin: Arc::new(AsyncMutex::new(Some(transport.stdin))),
            req_seq: AtomicU64::new(1),
            pending: Arc::new(Mutex::new(HashMap::new())),
            graceful: Arc::new(AtomicBool::new(false)),
            alive: Arc::new(AtomicBool::new(true)),
            event_tx: tx.clone(),
            turn: Mutex::new(PiTurnState::default()),
            parser: Mutex::new(PiEventParser::new(generation)),
            dialogs: Mutex::new(HashMap::new()),
            models: Mutex::new(Vec::new()),
        });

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
                            Ok(val) => reader_proc.handle_inbound(val),
                            Err(err) => tracing::debug!(
                                target: "mt_service::pi",
                                error = %err,
                                raw = %line.chars().take(160).collect::<String>(),
                                "忽略非 JSON stdout 行"
                            ),
                        }
                    }
                    Ok(None) => break,
                    Err(err) => {
                        tracing::warn!(target: "mt_service::pi", error = %err, "读取 pi stdout 失败");
                        break;
                    }
                }
            }

            reader_proc.alive.store(false, Ordering::SeqCst);
            let exit_code = child.wait_or_kill(Duration::from_secs(2)).await;
            let stderr_tail = child.stderr_tail(8);
            let graceful = reader_proc.graceful.load(Ordering::SeqCst);
            let drained: Vec<_> = reader_proc.pending.lock().drain().collect();
            for (_, waiter) in drained {
                let _ = waiter.send(Err(anyhow!("pi 进程已关闭")));
            }
            reader_proc.dialogs.lock().clear();
            let _ = reader_proc.event_tx.send(DriverEvent::ProcessExited {
                graceful,
                exit_code,
                stderr_tail,
            });
        });

        match Self::handshake(&proc_arc, cwd, model, effort).await {
            Ok(res) => Ok(res),
            Err(err) => {
                proc_arc.shutdown().await;
                Err(err)
            }
        }
    }

    async fn handshake(
        proc_arc: &Arc<Self>,
        cwd: &Path,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<PiInitResult> {
        let mut state = proc_arc
            .request_with("get_state", json!({}), Some(STARTUP_TIMEOUT))
            .await
            .context("pi get_state 失败")?;

        let models = match proc_arc.request("get_available_models", json!({})).await {
            Ok(data) => parse_pi_models(&data),
            Err(err) => {
                tracing::debug!(target: "mt_service::pi", error = %err, "get_available_models 未成");
                Vec::new()
            }
        };
        *proc_arc.models.lock() = models.clone();

        if !pi_state_has_model(&state) {
            // pi 自身的启动竞态（1.9.0 真 CLI 实测约 1/20）：扩展注册的 provider 赶不上启动时选默认
            // 模型，整个进程的模型一直是 `unknown`，可用模型里却已经有它，`set_model` 一下就好。
            // 按「会话自带 → pi 设置里的默认 → 第一个可用」补选；一个可用模型都没有才是真没登录。
            let default = pi_settings_default_model(cwd);
            let Some((provider, model_id)) = pick_startup_model(model, default.as_ref(), &models)
            else {
                return Err(anyhow!(NO_AUTH_MESSAGE));
            };
            tracing::info!(
                target: "mt_service::pi",
                model = %format!("{provider}/{model_id}"),
                "pi 启动时没选上模型，补选"
            );
            proc_arc
                .request(
                    "set_model",
                    json!({ "provider": provider, "modelId": model_id }),
                )
                .await
                .map_err(|err| anyhow!("{NO_AUTH_MESSAGE} ({err:#})"))?;
            state = proc_arc
                .request("get_state", json!({}))
                .await
                .context("pi get_state 失败")?;
            if !pi_state_has_model(&state) {
                return Err(anyhow!(NO_AUTH_MESSAGE));
            }
        }

        // 会话自带的模型 / 强度（新会话沿用的上次配置、续接时库里记的）与 pi 当前的不同就切过去；
        // 切不成（模型没了、没登录）只记日志，按 pi 自己的来
        let mut changed = false;
        if let Some(wanted) = model.map(str::trim).filter(|m| !m.is_empty())
            && pi_state_model_id(&state).as_deref() != Some(wanted)
            && let Some((provider, model_id)) = split_pi_model_id(wanted)
            && models
                .iter()
                .any(|m| m.provider == provider && m.id == model_id)
        {
            match proc_arc
                .request(
                    "set_model",
                    json!({ "provider": provider, "modelId": model_id }),
                )
                .await
            {
                Ok(_) => changed = true,
                Err(err) => {
                    tracing::debug!(target: "mt_service::pi", error = %err, "启动时切模型未成")
                }
            }
        }
        if let Some(wanted) = effort.map(str::trim).filter(|e| !e.is_empty())
            && PI_THINKING_LEVELS.contains(&wanted)
            && state.get("thinkingLevel").and_then(Value::as_str) != Some(wanted)
        {
            match proc_arc
                .request("set_thinking_level", json!({ "level": wanted }))
                .await
            {
                Ok(_) => changed = true,
                Err(err) => {
                    tracing::debug!(target: "mt_service::pi", error = %err, "启动时切推理强度未成")
                }
            }
        }
        if changed && let Ok(fresh) = proc_arc.request("get_state", json!({})).await {
            state = fresh;
        }

        let commands = match proc_arc.request("get_commands", json!({})).await {
            Ok(data) => parse_pi_commands(&data),
            Err(err) => {
                tracing::debug!(target: "mt_service::pi", error = %err, "get_commands 未成");
                pi_builtin_commands()
            }
        };

        let scan_cwd = cwd.to_path_buf();
        let skills = tokio::task::spawn_blocking(move || {
            mt_ai::skills::discover_skills(&scan_cwd, Some(AgentKind::Pi))
                .iter()
                .map(SkillOption::from_discovered)
                .collect()
        })
        .await
        .unwrap_or_default();

        // 上下文窗口：先按当前模型报窗口，用量等第一回合的 `get_session_stats`
        if let Some(window) = pi_state_context_window(&state) {
            proc_arc.emit(DriverEvent::ContextUsageUpdated(
                ContextUsageUpdate::WindowOnly {
                    window_tokens: window,
                },
            ));
        }

        Ok(PiInitResult {
            process: Arc::clone(proc_arc),
            session_id: state
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from),
            model: pi_state_model_id(&state),
            effort: state
                .get("thinkingLevel")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(String::from),
            models: pi_model_options(&models),
            commands,
            skills,
        })
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    fn emit(&self, ev: DriverEvent) {
        let _ = self.event_tx.send(ev);
    }

    async fn send_raw(&self, payload: &Value) -> Result<()> {
        let mut guard = self.stdin.lock().await;
        let stdin = guard.as_mut().ok_or_else(|| anyhow!("pi stdin 已关闭"))?;
        write_jsonl_line(stdin, payload).await
    }

    async fn request(&self, command: &str, params: Value) -> Result<Value> {
        self.request_with(command, params, Some(REQUEST_TIMEOUT))
            .await
    }

    /// 发一条命令并等回包（`timeout = None` 一直等到回包或进程退出）。
    async fn request_with(
        &self,
        command: &str,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value> {
        let id = format!("mt_{}", self.req_seq.fetch_add(1, Ordering::Relaxed));
        let (tx, rx) = oneshot::channel();
        self.pending.lock().insert(id.clone(), tx);
        let mut frame = match params {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        frame.insert("id".into(), Value::String(id.clone()));
        frame.insert("type".into(), Value::String(command.to_string()));
        if let Err(err) = self.send_raw(&Value::Object(frame)).await {
            self.pending.lock().remove(&id);
            return Err(err);
        }
        let outcome = match timeout {
            Some(limit) => match tokio::time::timeout(limit, rx).await {
                Ok(res) => res,
                Err(_) => {
                    self.pending.lock().remove(&id);
                    return Err(anyhow!("pi {command} 超时"));
                }
            },
            None => rx.await,
        };
        outcome.map_err(|_| anyhow!("pi 进程已关闭"))?
    }

    /// 发一条用户消息。`steer` = 回合进行中插话（不开新回合）。
    pub async fn send_user_message(
        self: &Arc<Self>,
        submission: &ComposerSubmission,
        skills: &[SkillOption],
        steer: bool,
    ) -> Result<()> {
        if !steer && let Some(instructions) = parse_compact_command(&submission.text) {
            self.start_compact(instructions);
            return Ok(());
        }
        let (message, images) = build_pi_prompt(submission, skills);
        if !steer {
            self.turn.lock().open_for_send();
        }
        let mut params = json!({
            "message": message,
            "streamingBehavior": if steer { "steer" } else { "followUp" },
        });
        if !images.is_empty() {
            params["images"] = Value::Array(images);
        }
        match self.request_with("prompt", params, None).await {
            Ok(data) => {
                // 扩展命令当场处理完、没有开 agent 轮次：确认空闲后收尾
                let handled = data.get("disposition").and_then(Value::as_str) == Some("handled")
                    || data.get("agentInvoked").and_then(Value::as_bool) == Some(false);
                if handled && !steer {
                    self.schedule_idle_check();
                }
                Ok(())
            }
            Err(err) => {
                if !steer {
                    let mut t = self.turn.lock();
                    t.open = false;
                    t.settling = false;
                }
                Err(err)
            }
        }
    }

    /// `/compact [说明]`：RPC `compact`（压缩期间回合一直开着，压缩完确认空闲再收尾）。
    fn start_compact(self: &Arc<Self>, instructions: Option<String>) {
        {
            let mut t = self.turn.lock();
            t.open_for_send();
            t.compact_requested = true;
        }
        let me = Arc::clone(self);
        tokio::spawn(async move {
            let params = match instructions {
                Some(text) => json!({ "customInstructions": text }),
                None => json!({}),
            };
            let res = me.request_with("compact", params, None).await;
            me.turn.lock().compact_requested = false;
            if let Err(err) = res {
                let text = format!("{err:#}");
                let (level, kind) = if text.contains("Nothing to compact") {
                    (NoticeLevel::Warning, NoticeKind::Generic)
                } else {
                    (NoticeLevel::Error, NoticeKind::CompactFailed)
                };
                me.emit(DriverEvent::StructuredNotice {
                    level,
                    kind,
                    text,
                    details: None,
                    action: None,
                });
                // 压缩没跑起来就不会有 `compaction_end`：手动清掉压缩态
                let was_compacting = std::mem::take(&mut me.turn.lock().compacting);
                if was_compacting {
                    me.emit(DriverEvent::Compacting { active: false });
                }
            }
            me.schedule_idle_check();
        });
    }

    pub async fn set_model(&self, model: &str) -> Result<()> {
        let (provider, model_id) = split_pi_model_id(model)
            .ok_or_else(|| anyhow!("pi 模型需写成 provider/id：{model}"))?;
        self.request(
            "set_model",
            json!({ "provider": provider, "modelId": model_id }),
        )
        .await?;
        // 换模型会按新模型的档位表收紧推理强度：读回实际生效的那一套
        let state = self.request("get_state", json!({})).await?;
        let efforts = {
            let models = self.models.lock();
            models
                .iter()
                .find(|m| m.provider == provider && m.id == model_id)
                .map(|m| effort_options(&m.efforts))
        };
        self.emit(DriverEvent::ConfigOptionsUpdated {
            model: pi_state_model_id(&state),
            effort: state
                .get("thinkingLevel")
                .and_then(Value::as_str)
                .map(String::from),
            models: None,
            efforts,
            permission_mode: None,
        });
        if let Some(window) = pi_state_context_window(&state) {
            self.emit(DriverEvent::ContextUsageUpdated(
                ContextUsageUpdate::WindowOnly {
                    window_tokens: window,
                },
            ));
        }
        Ok(())
    }

    pub async fn set_effort(&self, effort: &str) -> Result<()> {
        self.request("set_thinking_level", json!({ "level": effort }))
            .await?;
        Ok(())
    }

    pub async fn interrupt(self: &Arc<Self>) -> Result<()> {
        self.turn.lock().interrupt_requested = true;
        // 先把挂着的对话框都取消：不带 signal 的扩展对话框会一直卡住工具，`abort` 就永远等不到空闲
        self.cancel_open_dialogs().await;
        self.request_with("abort", json!({}), Some(ABORT_TIMEOUT))
            .await?;
        // 没有 agent 轮次在跑（扩展命令 / 手动压缩）时不会再来 `agent_settled`：主动确认一次
        self.schedule_idle_check();
        Ok(())
    }

    /// 回复扩展对话框，返回是否算拒绝。
    pub async fn reply_interaction(&self, reply: &InteractionReply) -> Result<bool> {
        let request_id = match reply {
            InteractionReply::Approval { request_id, .. }
            | InteractionReply::QuestionAnswers { request_id, .. } => request_id.clone(),
        };
        let dialog = self.dialogs.lock().remove(&request_id);
        let (body, denied) = pi_dialog_reply(dialog.as_ref(), reply);
        let mut frame = match body {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        frame.insert("type".into(), json!("extension_ui_response"));
        frame.insert("id".into(), json!(request_id));
        self.send_raw(&Value::Object(frame)).await?;
        Ok(denied)
    }

    pub async fn shutdown(&self) {
        self.graceful.store(true, Ordering::SeqCst);
        let mut guard = self.stdin.lock().await;
        let _ = guard.take();
    }

    async fn cancel_open_dialogs(&self) {
        let open: Vec<String> = self.dialogs.lock().drain().map(|(id, _)| id).collect();
        for id in open {
            let frame = json!({ "type": "extension_ui_response", "id": id, "cancelled": true });
            if let Err(err) = self.send_raw(&frame).await {
                tracing::debug!(target: "mt_service::pi", error = %err, "取消扩展对话框未成");
            }
        }
    }

    fn handle_inbound(self: &Arc<Self>, msg: Value) {
        match msg.get("type").and_then(Value::as_str).unwrap_or("") {
            "response" => {
                let Some(id) = msg.get("id").and_then(Value::as_str) else {
                    return;
                };
                let Some(waiter) = self.pending.lock().remove(id) else {
                    return;
                };
                let res = if msg.get("success").and_then(Value::as_bool) == Some(true) {
                    Ok(msg.get("data").cloned().unwrap_or(Value::Null))
                } else {
                    let err = msg
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("pi command failed");
                    Err(anyhow!("{err}"))
                };
                let _ = waiter.send(res);
            }
            "extension_ui_request" => {
                if let Some((id, dialog, interaction)) = pi_dialog_interaction(&msg) {
                    self.dialogs.lock().insert(id, dialog);
                    self.emit(DriverEvent::InteractionRequested(interaction));
                }
            }
            "extension_error" => {
                tracing::debug!(target: "mt_service::pi", payload = %msg, "pi 扩展报错");
            }
            _ => self.handle_event(&msg),
        }
    }

    fn handle_event(self: &Arc<Self>, msg: &Value) {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let ty = msg.get("type").and_then(Value::as_str).unwrap_or("");
        let mut events = Vec::new();
        match ty {
            "agent_start" => {
                let mut t = self.turn.lock();
                t.touch();
                t.aborted = false;
                // 空闲时 pi 自己开了一轮（扩展唤醒）：没有用户消息的新回合
                if !t.open {
                    t.open = true;
                    t.failure = None;
                    t.run_seq += 1;
                    events.push(DriverEvent::TurnStarted {
                        turn_id: format!("pi-run-{}", t.run_seq),
                        user_submission: None,
                        now_ms,
                    });
                }
            }
            "message_start" | "message_update" | "message_end" => {
                {
                    let mut t = self.turn.lock();
                    t.touch();
                    if ty == "message_end"
                        && let Some(message) = msg.get("message")
                        && message.get("role").and_then(Value::as_str) == Some("assistant")
                    {
                        t.failure = assistant_failure(message);
                    }
                }
                events.extend(self.parser.lock().on_message(msg, now_ms));
            }
            "tool_execution_start" | "tool_execution_update" | "tool_execution_end" => {
                let interrupted = {
                    let mut t = self.turn.lock();
                    t.touch();
                    t.interrupt_requested || t.aborted
                };
                events.extend(self.parser.lock().on_tool(msg, now_ms, interrupted));
            }
            "turn_end" => self.spawn_refresh_usage(),
            "agent_end" => {
                // 兼容没有 `agent_settled` 的旧版 pi：不再重试的 agent_end 也去确认一次空闲
                if msg.get("willRetry").and_then(Value::as_bool) != Some(true) {
                    self.schedule_idle_check();
                }
            }
            "agent_settled" => {
                if msg.get("aborted").and_then(Value::as_bool) == Some(true) {
                    self.turn.lock().aborted = true;
                }
                self.schedule_idle_check();
            }
            "compaction_start" | "auto_compaction_start" => {
                {
                    let mut t = self.turn.lock();
                    t.touch();
                    t.compacting = true;
                }
                events.push(DriverEvent::Compacting { active: true });
                events.push(DriverEvent::ContextUsageUpdated(
                    ContextUsageUpdate::Unknown {
                        clear_window: false,
                    },
                ));
            }
            "compaction_end" | "auto_compaction_end" => {
                let (settling, requested) = {
                    let mut t = self.turn.lock();
                    t.compacting = false;
                    if msg.get("willRetry").and_then(Value::as_bool) == Some(true) {
                        t.failure = None;
                    }
                    (t.settling, t.compact_requested)
                };
                events.push(DriverEvent::Compacting { active: false });
                events.extend(compaction_end_notice(msg, requested));
                self.spawn_refresh_usage();
                if settling {
                    self.schedule_idle_check();
                }
            }
            "auto_retry_start" => {
                self.turn.lock().touch();
                events.push(pi_retry_event(msg, now_ms));
            }
            "auto_retry_end" => {
                let mut t = self.turn.lock();
                t.failure = if msg.get("success").and_then(Value::as_bool) == Some(true) {
                    None
                } else {
                    Some(
                        msg.get("finalError")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("Pi auto-retry failed")
                            .to_string(),
                    )
                };
            }
            "thinking_level_changed" => {
                if let Some(level) = msg.get("level").and_then(Value::as_str) {
                    events.push(DriverEvent::EffortChanged(Some(level.to_string())));
                }
            }
            _ => {}
        }
        for ev in events {
            self.emit(ev);
        }
    }

    /// 收到收尾信号：问 pi 是否真的空闲了（期间有新事件就作废）。
    fn schedule_idle_check(self: &Arc<Self>) {
        let revision = {
            let mut t = self.turn.lock();
            if !t.open {
                return;
            }
            t.settling = true;
            t.revision
        };
        let me = Arc::clone(self);
        tokio::spawn(async move {
            let mut attempt = 0;
            loop {
                match me.request("get_state", json!({})).await {
                    Ok(state) => {
                        if pi_state_idle(&state) {
                            me.finish_turn(revision).await;
                        }
                        return;
                    }
                    Err(err) => {
                        if !me.is_alive() {
                            return;
                        }
                        if attempt >= 2 {
                            // 状态一直问不出来：别让回合永远挂着，按当时的结论收尾
                            tracing::warn!(target: "mt_service::pi", error = %err, "确认 pi 空闲失败");
                            me.finish_turn(revision).await;
                            return;
                        }
                        attempt += 1;
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
            }
        });
    }

    async fn finish_turn(&self, revision: u64) {
        let (outcome, failure) = {
            let mut t = self.turn.lock();
            if !t.open || !t.settling || t.revision != revision || t.compacting {
                return;
            }
            t.open = false;
            t.settling = false;
            let interrupted =
                std::mem::take(&mut t.interrupt_requested) | std::mem::take(&mut t.aborted);
            let failure = t.failure.take();
            if interrupted {
                (TurnOutcome::Interrupted, None)
            } else if let Some(message) = failure {
                (TurnOutcome::Failed, Some(message))
            } else {
                (TurnOutcome::Completed, None)
            }
        };
        // 回合结束时还挂着的对话框作废（orca 同口径；归约器把挂着的交互记成已取消）
        self.cancel_open_dialogs().await;
        self.parser.lock().reset();
        self.emit(DriverEvent::TurnCompleted {
            outcome,
            error: failure.map(|message| {
                let auth_required = pi_error_needs_sign_in(&message);
                AgentErrorInfo {
                    code: if auth_required {
                        "unauthorized".into()
                    } else {
                        "pi_error".into()
                    },
                    message,
                    auth_required,
                }
            }),
            cost_usd: None,
            now_ms: chrono::Utc::now().timestamp_millis(),
        });
    }

    /// 回合 / 压缩结束后拉一次会话统计：上下文用量与累计 token、花费。
    fn spawn_refresh_usage(self: &Arc<Self>) {
        let me = Arc::clone(self);
        tokio::spawn(async move {
            match me.request("get_session_stats", json!({})).await {
                Ok(stats) => {
                    for ev in pi_stats_events(&stats) {
                        me.emit(ev);
                    }
                }
                Err(err) => {
                    tracing::debug!(target: "mt_service::pi", error = %err, "get_session_stats 未成");
                }
            }
        });
    }
}

/// 事件 → 时间线条目（纯逻辑，便于单测）。照 orca `PiRpcMessages`：每条 assistant 消息按
/// 「代号:序号:块下标」给条目编号，`*_delta` 流式追加，`*_end` / `message_end` 定稿。
struct PiEventParser {
    generation: String,
    ordinal: u64,
    /// 本条消息里收到过 delta 的块。
    streamed: HashSet<String>,
    /// 本条消息里已经定稿的块。
    closed: HashSet<String>,
    /// 思考块开始的时刻（算思考用时）。
    thinking_started: HashMap<String, i64>,
    tools: HashMap<String, PiToolTrack>,
}

struct PiToolTrack {
    args: Value,
    started_at_ms: i64,
    output: String,
}

impl PiEventParser {
    fn new(generation: String) -> Self {
        Self {
            generation,
            ordinal: 0,
            streamed: HashSet::new(),
            closed: HashSet::new(),
            thinking_started: HashMap::new(),
            tools: HashMap::new(),
        }
    }

    fn reset(&mut self) {
        self.streamed.clear();
        self.closed.clear();
        self.thinking_started.clear();
        self.tools.clear();
    }

    fn key(&self, index: u64, channel: &str) -> String {
        format!("pi:{}:{}:{index}:{channel}", self.generation, self.ordinal)
    }

    fn on_message(&mut self, ev: &Value, now_ms: i64) -> Vec<DriverEvent> {
        let ty = ev.get("type").and_then(Value::as_str).unwrap_or("");
        let role = ev
            .get("message")
            .and_then(|m| m.get("role"))
            .and_then(Value::as_str);
        let mut out = Vec::new();
        match ty {
            "message_start" => {
                if role == Some("assistant") {
                    self.ordinal += 1;
                    self.streamed.clear();
                    self.closed.clear();
                }
            }
            "message_update" => {
                let Some(update) = ev.get("assistantMessageEvent") else {
                    return out;
                };
                if self.ordinal == 0 {
                    self.ordinal = 1;
                }
                let index = update
                    .get("contentIndex")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let delta = update.get("delta").and_then(Value::as_str);
                let content = update.get("content").and_then(Value::as_str);
                match update.get("type").and_then(Value::as_str).unwrap_or("") {
                    "text_delta" => {
                        if let Some(delta) = delta.filter(|d| !d.is_empty()) {
                            let id = self.key(index, "text");
                            self.streamed.insert(id.clone());
                            out.push(DriverEvent::TextDelta {
                                item_id: id,
                                delta: delta.to_string(),
                            });
                        }
                    }
                    "text_end" => {
                        let id = self.key(index, "text");
                        self.closed.insert(id.clone());
                        out.push(DriverEvent::TextReplaced {
                            item_id: id,
                            markdown: content.unwrap_or_default().to_string(),
                            finished: true,
                        });
                    }
                    "thinking_delta" => {
                        if let Some(delta) = delta.filter(|d| !d.is_empty()) {
                            let id = self.key(index, "thinking");
                            self.thinking_started.entry(id.clone()).or_insert(now_ms);
                            self.streamed.insert(id.clone());
                            out.push(DriverEvent::ThinkingDelta {
                                item_id: id,
                                delta: delta.to_string(),
                            });
                        }
                    }
                    "thinking_end" => {
                        let id = self.key(index, "thinking");
                        out.extend(self.close_thinking(id, content, now_ms));
                    }
                    _ => {}
                }
            }
            "message_end" => {
                if role != Some("assistant") {
                    return out;
                }
                if self.ordinal == 0 {
                    self.ordinal = 1;
                }
                let blocks: Vec<Value> = match ev.get("message").and_then(|m| m.get("content")) {
                    Some(Value::String(text)) => vec![json!({ "type": "text", "text": text })],
                    Some(Value::Array(items)) => items.clone(),
                    _ => Vec::new(),
                };
                for (index, block) in blocks.iter().enumerate() {
                    let index = index as u64;
                    match block.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            let id = self.key(index, "text");
                            if self.closed.contains(&id) {
                                continue;
                            }
                            self.closed.insert(id.clone());
                            out.push(DriverEvent::TextReplaced {
                                item_id: id,
                                markdown: block
                                    .get("text")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_string(),
                                finished: true,
                            });
                        }
                        Some("thinking") => {
                            let id = self.key(index, "thinking");
                            if self.closed.contains(&id) {
                                continue;
                            }
                            let text = block.get("thinking").and_then(Value::as_str);
                            out.extend(self.close_thinking(id, text, now_ms));
                        }
                        _ => {}
                    }
                }
                self.streamed.clear();
                self.closed.clear();
            }
            _ => {}
        }
        out
    }

    fn close_thinking(&mut self, id: String, text: Option<&str>, now_ms: i64) -> Vec<DriverEvent> {
        let mut out = Vec::new();
        self.closed.insert(id.clone());
        // 没流式过的块（只给了定稿全文）也要出一行
        if !self.streamed.contains(&id)
            && let Some(text) = text.filter(|t| !t.trim().is_empty())
        {
            self.thinking_started.entry(id.clone()).or_insert(now_ms);
            out.push(DriverEvent::ThinkingDelta {
                item_id: id.clone(),
                delta: text.to_string(),
            });
        }
        if let Some(started) = self.thinking_started.remove(&id) {
            out.push(DriverEvent::ThinkingFinished {
                item_id: id,
                duration_ms: u64::try_from(now_ms.saturating_sub(started)).ok(),
            });
        }
        out
    }

    fn on_tool(&mut self, ev: &Value, now_ms: i64, interrupted: bool) -> Vec<DriverEvent> {
        let Some(id) = ev.get("toolCallId").and_then(Value::as_str) else {
            return Vec::new();
        };
        let name = ev
            .get("toolName")
            .and_then(Value::as_str)
            .unwrap_or("tool")
            .to_string();
        let mut out = Vec::new();
        match ev.get("type").and_then(Value::as_str).unwrap_or("") {
            "tool_execution_start" => {
                let args = ev.get("args").cloned().unwrap_or(Value::Null);
                out.push(self.start_tool(id, &name, args, now_ms));
            }
            "tool_execution_update" => {
                if !self.tools.contains_key(id) {
                    let args = ev.get("args").cloned().unwrap_or(Value::Null);
                    out.push(self.start_tool(id, &name, args, now_ms));
                }
                let Some(text) = ev.get("partialResult").and_then(pi_result_text) else {
                    return out;
                };
                if let Some(track) = self.tools.get_mut(id) {
                    // 部分结果是累计的：只追加新长出来的那一截；不是续写（被截断重排）就等收尾整段替换
                    if let Some(delta) = text.strip_prefix(track.output.as_str())
                        && !delta.is_empty()
                    {
                        out.push(DriverEvent::ToolOutputDelta {
                            item_id: id.to_string(),
                            delta: delta.to_string(),
                        });
                    }
                    track.output = text;
                }
            }
            "tool_execution_end" => {
                if !self.tools.contains_key(id) {
                    let args = ev.get("args").cloned().unwrap_or(Value::Null);
                    out.push(self.start_tool(id, &name, args, now_ms));
                }
                let track = self.tools.remove(id);
                let result = ev.get("result").unwrap_or(&Value::Null);
                let is_error = ev.get("isError").and_then(Value::as_bool) == Some(true);
                let output = pi_result_text(result)
                    .or_else(|| track.as_ref().map(|t| t.output.clone()))
                    .filter(|s| !s.is_empty());
                let status = if !is_error {
                    ToolStatus::Completed
                } else if interrupted {
                    ToolStatus::Interrupted
                } else {
                    ToolStatus::Failed
                };
                let args = track.as_ref().map(|t| &t.args).unwrap_or(&Value::Null);
                let file_diff = if is_error {
                    None
                } else {
                    pi_result_diff(&name, args, result)
                };
                let duration_ms = ev
                    .get("durationMs")
                    .and_then(Value::as_f64)
                    .filter(|ms| ms.is_finite() && *ms >= 0.0)
                    .map(|ms| ms.round() as u64)
                    .or_else(|| {
                        track.as_ref().and_then(|t| {
                            u64::try_from(now_ms.saturating_sub(t.started_at_ms)).ok()
                        })
                    });
                let exit_code = pi_exit_code(result);
                out.push(DriverEvent::ToolCompleted {
                    item_id: id.to_string(),
                    output_text: output,
                    file_diff,
                    status,
                    exit_code,
                    duration_ms,
                });
            }
            _ => {}
        }
        out
    }

    fn start_tool(&mut self, id: &str, name: &str, args: Value, now_ms: i64) -> DriverEvent {
        let summary = summarize_pi_tool(name, &args);
        let input_json = if args.is_null() {
            String::new()
        } else {
            serde_json::to_string(&args).unwrap_or_default()
        };
        let file_diff = pi_start_diff(name, &args);
        self.tools.insert(
            id.to_string(),
            PiToolTrack {
                args,
                started_at_ms: now_ms,
                output: String::new(),
            },
        );
        DriverEvent::ToolStarted {
            item_id: id.to_string(),
            name: name.to_string(),
            summary,
            input_json,
            file_diff,
            started_at_ms: Some(now_ms),
            parent_tool_use_id: None,
        }
    }
}

// ───────────────────────── 纯函数（单测覆盖） ─────────────────────────

/// `get_state` 判空闲（orca `piRpcIdle`）：不在流式、不在压缩、没有排队消息。
fn pi_state_idle(state: &Value) -> bool {
    state.get("isStreaming").and_then(Value::as_bool) != Some(true)
        && state.get("isCompacting").and_then(Value::as_bool) != Some(true)
        && state
            .get("pendingMessageCount")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            == 0
}

/// pi 有没有可用模型（没登录任何 provider 时 `model` 为空或 provider 为 `unknown`）。
fn pi_state_has_model(state: &Value) -> bool {
    state
        .get("model")
        .and_then(|m| m.get("provider"))
        .and_then(Value::as_str)
        .map(str::trim)
        .is_some_and(|p| !p.is_empty() && p != "unknown")
}

/// `get_state.model` → `provider/id`。
fn pi_state_model_id(state: &Value) -> Option<String> {
    let model = state.get("model")?;
    let provider = model.get("provider").and_then(Value::as_str)?;
    let id = model.get("id").and_then(Value::as_str)?;
    (!provider.is_empty() && !id.is_empty()).then(|| format!("{provider}/{id}"))
}

fn pi_state_context_window(state: &Value) -> Option<u64> {
    state
        .get("model")
        .and_then(|m| m.get("contextWindow"))
        .and_then(Value::as_u64)
        .filter(|w| *w > 0)
}

/// `provider/id` 拆开（id 自己可以带 `/`，如 openrouter 的 `anthropic/claude-x`）。
fn split_pi_model_id(raw: &str) -> Option<(&str, &str)> {
    let (provider, id) = raw.trim().split_once('/')?;
    (!provider.is_empty() && !id.is_empty()).then_some((provider, id))
}

/// pi 设置里的默认模型 `(defaultProvider, defaultModel)`：项目 `.pi/settings.json` 逐键压过
/// agent 目录的 `settings.json`（与 pi 合并设置的口径一致）。读不到 / 缺一样就是 `None`。
fn pi_settings_default_model(cwd: &Path) -> Option<(String, String)> {
    let read = |path: std::path::PathBuf| -> Option<Value> {
        serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
    };
    let project = read(cwd.join(".pi").join("settings.json"));
    let global = mt_ai::hook_registry::pi_agent_dir().and_then(|d| read(d.join("settings.json")));
    let key = |name: &str| -> Option<String> {
        [project.as_ref(), global.as_ref()]
            .into_iter()
            .flatten()
            .find_map(|s| s.get(name).and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
    };
    Some((key("defaultProvider")?, key("defaultModel")?))
}

/// pi 启动时没选上模型时补选哪个：会话自带的 → pi 设置里的默认 → 第一个可用的；
/// 候选必须在可用模型里（没登录的 provider 不在列表里）。
fn pick_startup_model(
    wanted: Option<&str>,
    default: Option<&(String, String)>,
    models: &[PiModel],
) -> Option<(String, String)> {
    let available =
        |provider: &str, id: &str| models.iter().any(|m| m.provider == provider && m.id == id);
    wanted
        .and_then(split_pi_model_id)
        .filter(|(p, id)| available(p, id))
        .map(|(p, id)| (p.to_string(), id.to_string()))
        .or_else(|| default.filter(|(p, id)| available(p, id)).cloned())
        .or_else(|| models.first().map(|m| (m.provider.clone(), m.id.clone())))
}

/// 一个模型支持的推理强度（orca `readPiRpcModelOptions`）：不推理的模型没有；`thinkingLevelMap`
/// 里映射成 `null` 的档不支持；`xhigh` / `max` 只在映射里明确给了才有。
fn pi_model_efforts(model: &Value) -> Vec<String> {
    if model.get("reasoning").and_then(Value::as_bool) != Some(true) {
        return Vec::new();
    }
    let map = model.get("thinkingLevelMap").and_then(Value::as_object);
    PI_THINKING_LEVELS
        .iter()
        .filter(|level| {
            let mapped = map.and_then(|m| m.get(**level));
            match mapped {
                Some(Value::Null) => false,
                Some(_) => true,
                None => !matches!(**level, "xhigh" | "max"),
            }
        })
        .map(|level| level.to_string())
        .collect()
}

fn parse_pi_models(data: &Value) -> Vec<PiModel> {
    let Some(arr) = data.get("models").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|m| {
            let provider = m.get("provider").and_then(Value::as_str)?.trim();
            let id = m.get("id").and_then(Value::as_str)?.trim();
            if provider.is_empty() || id.is_empty() || provider.contains('/') {
                return None;
            }
            Some(PiModel {
                provider: provider.to_string(),
                id: id.to_string(),
                name: m
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from),
                context_window: m
                    .get("contextWindow")
                    .and_then(Value::as_u64)
                    .filter(|w| *w > 0),
                efforts: pi_model_efforts(m),
            })
        })
        .collect()
}

fn effort_options(levels: &[String]) -> Vec<EffortOption> {
    levels
        .iter()
        .map(|level| EffortOption {
            id: level.clone(),
            label: format_effort_label(level),
            description: None,
        })
        .collect()
}

fn pi_model_options(models: &[PiModel]) -> Vec<ModelOption> {
    models
        .iter()
        .map(|m| {
            let id = m.option_id();
            ModelOption {
                label: m.name.clone().unwrap_or_else(|| id.clone()),
                description: Some(m.provider.clone()),
                resolved_id: None,
                supported_efforts: effort_options(&m.efforts),
                default_effort: None,
                is_default: false,
                id,
            }
        })
        .collect()
}

/// pi 自己在 RPC 里认、但 `get_commands` 不列的命令（由驱动截下来走专门的 RPC）。
fn pi_builtin_commands() -> Vec<SlashCommandOption> {
    vec![SlashCommandOption {
        name: "compact".into(),
        description: "Compact the conversation context".into(),
        builtin: true,
        aliases: Vec::new(),
        argument_hint: "[instructions]".into(),
    }]
}

/// `get_commands` → 斜杠命令（扩展命令、提示模板）。`skill:*` 不进命令表 —— 技能走技能菜单
/// （mt-ai 按 pi 的技能目录扫出来，发送时换成 `/skill:<名字>`）。
fn parse_pi_commands(data: &Value) -> Vec<SlashCommandOption> {
    let mut out = pi_builtin_commands();
    let Some(arr) = data.get("commands").and_then(Value::as_array) else {
        return out;
    };
    for c in arr {
        let Some(name) = c
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if c.get("source").and_then(Value::as_str) == Some("skill") || name.starts_with("skill:") {
            continue;
        }
        if out.iter().any(|o| o.name == name) {
            continue;
        }
        out.push(SlashCommandOption {
            name: name.to_string(),
            description: c
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            builtin: false,
            aliases: Vec::new(),
            argument_hint: String::new(),
        });
    }
    out
}

/// `/compact [说明]` → `Some(说明)`；不是这条命令返回 `None`。
fn parse_compact_command(text: &str) -> Option<Option<String>> {
    let trimmed = text.trim();
    let rest = trimmed.strip_prefix("/compact")?;
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let rest = rest.trim();
    Some((!rest.is_empty()).then(|| rest.to_string()))
}

/// 把输入框里的 `$技能` 提及换成 pi 认的开头 `/skill:<名字> <其余>`（pi 只展开消息开头的那一个，
/// 名字后面必须是空格）。没有提及已知技能就原样返回。
fn pi_skill_message(text: &str, skills: &[SkillOption]) -> String {
    let Some(dispatch) = plan_claude_skill_dispatch(text, skills) else {
        return text.to_string();
    };
    let command = dispatch.command_text.trim_start_matches('/');
    let (name, args) = match command.split_once(char::is_whitespace) {
        Some((name, args)) => (name, args.trim()),
        None => (command, ""),
    };
    let rest = dispatch
        .leading_text
        .as_deref()
        .map(str::trim)
        .unwrap_or(args);
    if rest.is_empty() {
        format!("/skill:{name}")
    } else {
        format!("/skill:{name} {rest}")
    }
}

/// 组 `prompt` 的正文与图片。
fn build_pi_prompt(sub: &ComposerSubmission, skills: &[SkillOption]) -> (String, Vec<Value>) {
    let prompt_text = sub.prompt_text_for_driver();
    let mut text = String::new();
    for att in &sub.attachments {
        if let MessageAttachment::FileMention { path, .. } = att
            && !prompt_text.contains(path.as_str())
        {
            text.push_str(&format!("@{path} "));
        }
    }
    text.push_str(&prompt_text);
    let message = pi_skill_message(&text, skills);

    let mut images = Vec::new();
    for att in &sub.attachments {
        if let MessageAttachment::LocalImage { path, .. } = att {
            match std::fs::read(path) {
                Ok(bytes) => images.push(json!({
                    "type": "image",
                    "data": base64::engine::general_purpose::STANDARD.encode(&bytes),
                    "mimeType": mt_app_core::agent_session::detect_image_mime(
                        &bytes,
                        Path::new(path),
                    ),
                })),
                Err(err) => tracing::warn!(
                    target: "mt_service::pi",
                    path = %path,
                    error = %err,
                    "读取本地图片附件失败，跳过该附件"
                ),
            }
        }
    }
    (message, images)
}

/// assistant 消息失败的原因（`stopReason = "error"`）。
fn assistant_failure(message: &Value) -> Option<String> {
    (message.get("stopReason").and_then(Value::as_str) == Some("error")).then(|| {
        message
            .get("errorMessage")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Pi request failed")
            .to_string()
    })
}

/// pi 的失败要不要引导重新登录（orca `piRpcFailureFact` 的 signInRequired 简化版）。
fn pi_error_needs_sign_in(error: &str) -> bool {
    let e = error.trim();
    e.starts_with("No API key found for ")
        || (e.starts_with("Authentication failed for ") && e.contains("/login"))
        || e.starts_with("401 ")
        || e.starts_with("401:")
        || e == NO_AUTH_MESSAGE
}

/// `auto_retry_start` → 限流 / 重试活动行。
fn pi_retry_event(msg: &Value, now_ms: i64) -> DriverEvent {
    let message = msg
        .get("errorMessage")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    let status = message
        .split(|c: char| !c.is_ascii_digit())
        .find(|part| part.len() == 3)
        .and_then(|code| code.parse::<u16>().ok())
        .filter(|code| (400..600).contains(code));
    DriverEvent::RateLimited {
        server_busy: retry_is_server_busy(status, None, &message),
        message,
        retry_attempt: msg
            .get("attempt")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok()),
        max_attempts: msg
            .get("maxAttempts")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok()),
        details: None,
        retry_at_ms: msg
            .get("delayMs")
            .and_then(Value::as_f64)
            .filter(|ms| ms.is_finite() && *ms >= 0.0)
            .map(|ms| now_ms.saturating_add(ms.round() as i64)),
    }
}

/// `compaction_end` → 「Context compacted」分隔行；失败（非用户发起、非打断）→ 错误行。
fn compaction_end_notice(msg: &Value, requested: bool) -> Option<DriverEvent> {
    if let Some(result) = msg.get("result").filter(|r| r.is_object()) {
        let sizes = CompactionSizes {
            before: result.get("tokensBefore").and_then(Value::as_u64),
            after: result.get("estimatedTokensAfter").and_then(Value::as_u64),
        };
        return Some(DriverEvent::StructuredNotice {
            level: NoticeLevel::Info,
            kind: NoticeKind::ContextCompacted,
            text: "Context compacted".to_string(),
            details: compaction_details_json(sizes),
            action: None,
        });
    }
    if requested || msg.get("aborted").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let error = msg
        .get("errorMessage")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    Some(DriverEvent::StructuredNotice {
        level: NoticeLevel::Error,
        kind: NoticeKind::CompactFailed,
        text: error.to_string(),
        details: None,
        action: None,
    })
}

/// `get_session_stats` → 上下文用量（权威报告 / 只有窗口）与累计 token、花费。
fn pi_stats_events(stats: &Value) -> Vec<DriverEvent> {
    let mut out = Vec::new();
    if let Some(ctx) = stats.get("contextUsage")
        && let Some(window) = ctx
            .get("contextWindow")
            .and_then(Value::as_u64)
            .filter(|w| *w > 0)
    {
        let update = match ctx.get("tokens").and_then(Value::as_u64) {
            Some(used) => ContextUsageUpdate::Report {
                used_tokens: used,
                window_tokens: window,
                percentage: ctx
                    .get("percent")
                    .and_then(Value::as_f64)
                    .filter(|p| p.is_finite())
                    .map(|p| p.round() as i32),
                categories: Vec::new(),
                auto_compact_at: None,
            },
            None => ContextUsageUpdate::WindowOnly {
                window_tokens: window,
            },
        };
        out.push(DriverEvent::ContextUsageUpdated(update));
    }
    let tokens = stats.get("tokens");
    let read = |key: &str| tokens.and_then(|t| t.get(key)).and_then(Value::as_u64);
    let cost = stats
        .get("cost")
        .and_then(Value::as_f64)
        .filter(|c| c.is_finite() && *c >= 0.0);
    if tokens.is_some() || cost.is_some() {
        out.push(DriverEvent::UsageUpdated {
            input_tokens: read("input"),
            output_tokens: read("output"),
            cache_read_tokens: read("cacheRead"),
            turn_cost_usd: None,
            total_cost_usd: cost,
            context_used_tokens: None,
            context_window_tokens: None,
        });
    }
    out
}

/// 工具行的摘要（命令 / 路径 / 搜索词）。
fn summarize_pi_tool(name: &str, args: &Value) -> String {
    let text = |key: &str| {
        args.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
    };
    let picked = match name {
        "bash" | "powershell" => text("command"),
        "read" | "edit" | "write" => text("path"),
        "grep" | "find" => text("pattern"),
        "ls" => text("path").or_else(|| Some(".".to_string())),
        _ => ["path", "command", "pattern", "query", "url", "description"]
            .into_iter()
            .find_map(text),
    };
    picked.unwrap_or_default()
}

/// 工具结果的文本（`content[].text` 拼起来；不是这个形状就整段 JSON）。
fn pi_result_text(result: &Value) -> Option<String> {
    match result {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        _ => match result.get("content").and_then(Value::as_array) {
            Some(blocks) => {
                let texts: Vec<&str> = blocks
                    .iter()
                    .filter_map(|b| b.get("text").and_then(Value::as_str))
                    .collect();
                Some(texts.join("\n"))
            }
            None => serde_json::to_string(result).ok(),
        },
    }
}

/// 工具结果里的退出码：pi 1.9.0 的 bash 放在 `structuredContent.exit_code`（真 CLI 实测），
/// 扩展工具惯用 `details.exit_code` / `exitCode`，两处都认。
fn pi_exit_code(result: &Value) -> Option<i32> {
    ["structuredContent", "details"]
        .iter()
        .filter_map(|key| result.get(*key))
        .find_map(|d| d.get("exit_code").or_else(|| d.get("exitCode")))
        .and_then(Value::as_i64)
        .and_then(|c| i32::try_from(c).ok())
}

/// 工具开始时的改动预览：`edit` 把各处替换拼成一段，`write` 当新文件。收尾时换成 pi 给的精确补丁。
fn pi_start_diff(name: &str, args: &Value) -> Option<InlineFileDiff> {
    let path = args.get("path").and_then(Value::as_str)?.trim();
    if path.is_empty() {
        return None;
    }
    let (kind, old, new) = match name {
        "edit" => {
            let edits: Vec<&Value> = match args.get("edits").and_then(Value::as_array) {
                Some(list) => list.iter().collect(),
                // 旧版 pi：单处替换直接写在顶层
                None => vec![args],
            };
            let pick = |key: &str| {
                edits
                    .iter()
                    .filter_map(|e| e.get(key).and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            let old = pick("oldText");
            let new = pick("newText");
            if old.is_empty() && new.is_empty() {
                return None;
            }
            (DiffChangeKind::Modified, old, new)
        }
        "write" => (
            DiffChangeKind::Added,
            String::new(),
            args.get("content")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        ),
        _ => return None,
    };
    let (patch, added, removed, truncated) =
        build_unified_file_patch(path, None, kind, &old, &new, 160);
    Some(InlineFileDiff {
        file_path: path.to_string(),
        old_path: None,
        change_kind: kind,
        added_lines: added,
        removed_lines: removed,
        preview_patch: patch,
        truncated,
    })
}

/// 工具收尾的改动：`edit` 用结果里的 `details.patch`（pi 自己算的统一补丁），`write` 当新文件。
fn pi_result_diff(name: &str, args: &Value, result: &Value) -> Option<InlineFileDiff> {
    match name {
        "edit" => {
            let path = args.get("path").and_then(Value::as_str)?.trim();
            let patch = result
                .get("details")
                .and_then(|d| d.get("patch"))
                .and_then(Value::as_str)?;
            pi_patch_diff(path, patch).or_else(|| pi_start_diff(name, args))
        }
        "write" => pi_start_diff(name, args),
        _ => None,
    }
}

/// pi 的补丁（`--- path` / `+++ path` 头 + `@@` 块）→ 统一成带 `diff --git` 头的预览。
fn pi_patch_diff(path: &str, patch: &str) -> Option<InlineFileDiff> {
    if path.is_empty() {
        return None;
    }
    let start = if patch.starts_with("@@") {
        0
    } else {
        patch.find("\n@@").map(|i| i + 1)?
    };
    let body = &patch[start..];
    let (added, removed) = count_patch_lines(body);
    let mut preview = format!("diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n");
    let mut truncated = false;
    for (n, line) in body.lines().enumerate() {
        if n >= PREVIEW_PATCH_MAX_LINES {
            truncated = true;
            break;
        }
        preview.push_str(line);
        preview.push('\n');
    }
    Some(InlineFileDiff {
        file_path: path.to_string(),
        old_path: None,
        change_kind: DiffChangeKind::Modified,
        added_lines: added,
        removed_lines: removed,
        preview_patch: preview,
        truncated,
    })
}

/// `extension_ui_request` → 交互卡（只认要回包的 confirm / select / input / editor）。
fn pi_dialog_interaction(msg: &Value) -> Option<(String, PiDialog, PendingInteraction)> {
    let id = match msg.get("id")? {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    let title = msg
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let message = msg
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let question_text = || {
        [
            Some(title.clone()).filter(|t| !t.is_empty()),
            message.clone(),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\n\n")
    };
    match msg.get("method").and_then(Value::as_str)? {
        "confirm" => Some((
            id.clone(),
            PiDialog::Confirm,
            PendingInteraction::ToolApproval {
                request_id: id,
                tool_use_id: None,
                tool_name: String::new(),
                title,
                detail: ApprovalDetail::Generic {
                    description: message.unwrap_or_default(),
                    input_json: String::new(),
                },
                suggestions: Vec::new(),
                decision_reason: None,
                blocked_path: None,
                available_decisions: vec!["accept".into(), "decline".into()],
            },
        )),
        "select" => {
            let options: Vec<String> = msg
                .get("options")
                .and_then(Value::as_array)?
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect();
            if options.is_empty() {
                return None;
            }
            let question = InteractiveQuestion {
                key: id.clone(),
                question: question_text(),
                options: options
                    .iter()
                    .map(|label| InteractiveQuestionOption {
                        label: select_label(label),
                        description: String::new(),
                        preview: None,
                    })
                    .collect(),
                allow_other: false,
                required: true,
                ..InteractiveQuestion::default()
            };
            Some((
                id.clone(),
                PiDialog::Select { options },
                PendingInteraction::UserQuestion {
                    request_id: id,
                    tool_use_id: None,
                    questions: vec![question],
                },
            ))
        }
        method @ ("input" | "editor") => {
            let question = InteractiveQuestion {
                key: id.clone(),
                question: question_text(),
                allow_other: true,
                multiline: method == "editor",
                // pi 用空串表示没有提示：去掉，卡片显示默认占位
                placeholder: msg
                    .get("placeholder")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from),
                ..InteractiveQuestion::default()
            };
            Some((
                id.clone(),
                PiDialog::Text,
                PendingInteraction::UserQuestion {
                    request_id: id,
                    tool_use_id: None,
                    questions: vec![question],
                },
            ))
        }
        // notify / setStatus / setWidget / setTitle / set_editor_text：终端装饰，不进聊天
        _ => None,
    }
}

/// 单选项的显示名：空串显示成「Empty value」（orca 同口径），回包仍带原值。
fn select_label(raw: &str) -> String {
    if raw.is_empty() {
        "Empty value".to_string()
    } else {
        raw.to_string()
    }
}

/// 交互卡的回复 → `extension_ui_response` 的正文（不含 type / id）与是否算拒绝。
fn pi_dialog_reply(dialog: Option<&PiDialog>, reply: &InteractionReply) -> (Value, bool) {
    let cancelled = (json!({ "cancelled": true }), true);
    match reply {
        InteractionReply::Approval { decision, .. } => match (dialog, decision) {
            // 提问卡上的「取消」也走 Approval(CancelTurn)
            (Some(PiDialog::Select { .. } | PiDialog::Text), _) => cancelled,
            (_, ApprovalDecision::CancelTurn) => cancelled,
            (_, ApprovalDecision::Deny { .. }) => (json!({ "confirmed": false }), true),
            (_, _) => (json!({ "confirmed": true }), false),
        },
        InteractionReply::QuestionAnswers {
            request_id,
            answers,
        } => {
            let answer = answers
                .get(request_id)
                .or_else(|| answers.values().next())
                .cloned();
            match (dialog, answer) {
                (Some(PiDialog::Select { options }), Some(label)) => {
                    let value = options
                        .iter()
                        .find(|o| select_label(o) == label)
                        .cloned()
                        .unwrap_or(label);
                    (json!({ "value": value }), false)
                }
                (Some(PiDialog::Confirm), Some(label)) => {
                    let yes = matches!(
                        label.trim().to_ascii_lowercase().as_str(),
                        "yes" | "y" | "true"
                    );
                    (json!({ "confirmed": yes }), !yes)
                }
                (_, Some(text)) => (json!({ "value": text }), false),
                (_, None) => cancelled,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parser() -> PiEventParser {
        PiEventParser::new("g".into())
    }

    #[test]
    fn 空闲判定要求不在流式不在压缩且没有排队() {
        assert!(pi_state_idle(
            &json!({ "isStreaming": false, "isCompacting": false })
        ));
        assert!(pi_state_idle(
            &json!({ "isStreaming": false, "isCompacting": false, "pendingMessageCount": 0 })
        ));
        assert!(!pi_state_idle(
            &json!({ "isStreaming": true, "isCompacting": false })
        ));
        assert!(!pi_state_idle(
            &json!({ "isStreaming": false, "isCompacting": true })
        ));
        assert!(!pi_state_idle(
            &json!({ "isStreaming": false, "isCompacting": false, "pendingMessageCount": 2 })
        ));
    }

    #[test]
    fn 没有登录任何_provider_时判无模型() {
        assert!(!pi_state_has_model(&json!({ "model": null })));
        assert!(!pi_state_has_model(&json!({})));
        assert!(!pi_state_has_model(
            &json!({ "model": { "provider": "unknown", "id": "x" } })
        ));
        let ok = json!({ "model": { "provider": "anthropic", "id": "claude-x", "contextWindow": 200000 } });
        assert!(pi_state_has_model(&ok));
        assert_eq!(
            pi_state_model_id(&ok).as_deref(),
            Some("anthropic/claude-x")
        );
        assert_eq!(pi_state_context_window(&ok), Some(200_000));
    }

    #[test]
    fn 模型_id_只按第一个斜杠拆() {
        assert_eq!(
            split_pi_model_id("openrouter/anthropic/claude"),
            Some(("openrouter", "anthropic/claude"))
        );
        assert_eq!(split_pi_model_id("noslash"), None);
        assert_eq!(split_pi_model_id("/x"), None);
    }

    #[test]
    fn 推理强度按_thinking_level_map_过滤() {
        assert!(pi_model_efforts(&json!({ "reasoning": false })).is_empty());
        assert_eq!(
            pi_model_efforts(&json!({ "reasoning": true })),
            ["off", "minimal", "low", "medium", "high"]
        );
        assert_eq!(
            pi_model_efforts(&json!({
                "reasoning": true,
                "thinkingLevelMap": { "minimal": null, "xhigh": "xhigh", "max": null }
            })),
            ["off", "low", "medium", "high", "xhigh"]
        );
    }

    #[test]
    fn 模型目录转成_provider_斜杠_id_的选项() {
        let models = parse_pi_models(&json!({ "models": [
            { "provider": "anthropic", "id": "claude-x", "name": "Claude X", "reasoning": true, "contextWindow": 1000 },
            { "provider": "openai", "id": "gpt-y" },
            { "provider": "", "id": "bad" },
            { "provider": "a/b", "id": "bad" },
        ]}));
        assert_eq!(models.len(), 2);
        let options = pi_model_options(&models);
        assert_eq!(options[0].id, "anthropic/claude-x");
        assert_eq!(options[0].label, "Claude X");
        assert_eq!(options[0].description.as_deref(), Some("anthropic"));
        assert_eq!(options[0].supported_efforts.len(), 5);
        assert_eq!(options[0].supported_efforts[1].label, "Minimal");
        assert_eq!(options[1].label, "openai/gpt-y");
        assert!(options[1].supported_efforts.is_empty());
    }

    #[test]
    fn 命令表去掉技能并补上_compact() {
        let cmds = parse_pi_commands(&json!({ "commands": [
            { "name": "review", "description": "Review code", "source": "extension" },
            { "name": "tmpl", "source": "prompt" },
            { "name": "skill:foo", "source": "skill" },
            { "name": "compact", "source": "extension" },
        ]}));
        let names: Vec<&str> = cmds.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["compact", "review", "tmpl"]);
        assert!(cmds[0].builtin);
        assert_eq!(cmds[1].description, "Review code");
    }

    #[test]
    fn 截下_compact_命令() {
        assert_eq!(parse_compact_command("/compact"), Some(None));
        assert_eq!(
            parse_compact_command("  /compact keep the API notes "),
            Some(Some("keep the API notes".into()))
        );
        assert_eq!(parse_compact_command("/compaction"), None);
        assert_eq!(parse_compact_command("please /compact"), None);
    }

    #[test]
    fn 技能提及换成开头的_skill_命令() {
        let skills = vec![SkillOption {
            name: "review".into(),
            ..SkillOption::default()
        }];
        assert_eq!(
            pi_skill_message("$review the diff", &skills),
            "/skill:review the diff"
        );
        assert_eq!(pi_skill_message("$review", &skills), "/skill:review");
        assert_eq!(
            pi_skill_message("please $review this", &skills),
            "/skill:review please /review this"
        );
        assert_eq!(pi_skill_message("$unknown x", &skills), "$unknown x");
        assert_eq!(pi_skill_message("plain", &[]), "plain");
    }

    #[test]
    fn 文件引用作为前缀拼进正文() {
        let sub = ComposerSubmission {
            text: "explain".into(),
            attachments: vec![MessageAttachment::FileMention {
                path: "src/main.rs".into(),
                display: "main.rs".into(),
            }],
            ..ComposerSubmission::default()
        };
        let (message, images) = build_pi_prompt(&sub, &[]);
        assert_eq!(message, "@src/main.rs explain");
        assert!(images.is_empty());
    }

    #[test]
    fn 文本流式追加并在结束时定稿() {
        let mut p = parser();
        assert!(p
            .on_message(&json!({ "type": "message_start", "message": { "role": "assistant", "content": [] } }), 0)
            .is_empty());
        let evs = p.on_message(
            &json!({ "type": "message_update", "assistantMessageEvent": { "type": "text_delta", "contentIndex": 0, "delta": "Hel" } }),
            1,
        );
        assert_eq!(
            evs,
            vec![DriverEvent::TextDelta {
                item_id: "pi:g:1:0:text".into(),
                delta: "Hel".into()
            }]
        );
        let evs = p.on_message(
            &json!({ "type": "message_update", "assistantMessageEvent": { "type": "text_end", "contentIndex": 0, "content": "Hello" } }),
            2,
        );
        assert_eq!(
            evs,
            vec![DriverEvent::TextReplaced {
                item_id: "pi:g:1:0:text".into(),
                markdown: "Hello".into(),
                finished: true
            }]
        );
        // message_end 不重复已定稿的块
        let evs = p.on_message(
            &json!({ "type": "message_end", "message": { "role": "assistant", "content": [{ "type": "text", "text": "Hello" }] } }),
            3,
        );
        assert!(evs.is_empty());
        // 下一条消息换序号
        p.on_message(
            &json!({ "type": "message_start", "message": { "role": "assistant" } }),
            4,
        );
        let evs = p.on_message(
            &json!({ "type": "message_end", "message": { "role": "assistant", "content": [
                { "type": "thinking", "thinking": "hmm" },
                { "type": "text", "text": "Done" }
            ] } }),
            9,
        );
        assert_eq!(
            evs,
            vec![
                DriverEvent::ThinkingDelta {
                    item_id: "pi:g:2:0:thinking".into(),
                    delta: "hmm".into()
                },
                DriverEvent::ThinkingFinished {
                    item_id: "pi:g:2:0:thinking".into(),
                    duration_ms: Some(0)
                },
                DriverEvent::TextReplaced {
                    item_id: "pi:g:2:1:text".into(),
                    markdown: "Done".into(),
                    finished: true
                },
            ]
        );
    }

    #[test]
    fn 用户消息不进时间线() {
        let mut p = parser();
        assert!(
            p.on_message(
                &json!({ "type": "message_start", "message": { "role": "user", "content": "hi" } }),
                0
            )
            .is_empty()
        );
        assert!(
            p.on_message(
                &json!({ "type": "message_end", "message": { "role": "user", "content": "hi" } }),
                0
            )
            .is_empty()
        );
    }

    #[test]
    fn 思考块记录用时() {
        let mut p = parser();
        p.on_message(
            &json!({ "type": "message_start", "message": { "role": "assistant" } }),
            0,
        );
        let evs = p.on_message(
            &json!({ "type": "message_update", "assistantMessageEvent": { "type": "thinking_delta", "contentIndex": 0, "delta": "a" } }),
            100,
        );
        assert_eq!(evs.len(), 1);
        let evs = p.on_message(
            &json!({ "type": "message_update", "assistantMessageEvent": { "type": "thinking_end", "contentIndex": 0, "content": "a" } }),
            350,
        );
        assert_eq!(
            evs,
            vec![DriverEvent::ThinkingFinished {
                item_id: "pi:g:1:0:thinking".into(),
                duration_ms: Some(250)
            }]
        );
    }

    #[test]
    fn 工具输出按累计结果追加并以最终结果收尾() {
        let mut p = parser();
        let evs = p.on_tool(
            &json!({ "type": "tool_execution_start", "toolCallId": "t1", "toolName": "bash", "args": { "command": "ls" } }),
            1000,
            false,
        );
        match &evs[0] {
            DriverEvent::ToolStarted {
                item_id,
                name,
                summary,
                input_json,
                ..
            } => {
                assert_eq!(item_id, "t1");
                assert_eq!(name, "bash");
                assert_eq!(summary, "ls");
                assert_eq!(input_json, r#"{"command":"ls"}"#);
            }
            other => panic!("{other:?}"),
        }
        let partial = |text: &str| {
            json!({ "type": "tool_execution_update", "toolCallId": "t1", "toolName": "bash",
                    "partialResult": { "content": [{ "type": "text", "text": text }] } })
        };
        assert_eq!(
            p.on_tool(&partial("a\n"), 1100, false),
            vec![DriverEvent::ToolOutputDelta {
                item_id: "t1".into(),
                delta: "a\n".into()
            }]
        );
        assert_eq!(
            p.on_tool(&partial("a\nb\n"), 1200, false),
            vec![DriverEvent::ToolOutputDelta {
                item_id: "t1".into(),
                delta: "b\n".into()
            }]
        );
        // 不是续写：不追加
        assert!(p.on_tool(&partial("x"), 1300, false).is_empty());
        // pi 1.9.0 真 CLI 的 bash 收尾形状：退出码在 structuredContent 里
        let evs = p.on_tool(
            &json!({ "type": "tool_execution_end", "toolCallId": "t1", "toolName": "bash",
                     "result": { "content": [{ "type": "text", "text": "a\nb\n" }],
                                 "structuredContent": { "output": "a\nb\n", "truncated": false, "exit_code": 0 } },
                     "isError": false }),
            1500,
            false,
        );
        assert_eq!(
            evs,
            vec![DriverEvent::ToolCompleted {
                item_id: "t1".into(),
                output_text: Some("a\nb\n".into()),
                file_diff: None,
                status: ToolStatus::Completed,
                exit_code: Some(0),
                duration_ms: Some(500),
            }]
        );
    }

    #[test]
    fn 启动没选上模型时的补选顺序() {
        let model = |provider: &str, id: &str| PiModel {
            provider: provider.into(),
            id: id.into(),
            name: None,
            context_window: None,
            efforts: Vec::new(),
        };
        let models = vec![model("faux", "faux-1"), model("faux", "faux-2")];
        let default = ("faux".to_string(), "faux-2".to_string());
        let pick = |wanted, default| pick_startup_model(wanted, default, &models);
        // 会话自带的优先
        assert_eq!(
            pick(Some("faux/faux-1"), Some(&default)),
            Some(("faux".into(), "faux-1".into()))
        );
        // 会话自带的不可用 → pi 设置里的默认
        assert_eq!(
            pick(Some("anthropic/opus"), Some(&default)),
            Some(("faux".into(), "faux-2".into()))
        );
        // 默认也不可用 → 第一个可用
        let gone = ("openai".to_string(), "gpt".to_string());
        assert_eq!(
            pick(None, Some(&gone)),
            Some(("faux".into(), "faux-1".into()))
        );
        // 一个可用的都没有：真没登录
        assert_eq!(
            pick_startup_model(Some("faux/faux-1"), Some(&default), &[]),
            None
        );
    }

    #[test]
    fn 退出码两处都认() {
        assert_eq!(
            pi_exit_code(&json!({ "structuredContent": { "exit_code": 2 } })),
            Some(2)
        );
        assert_eq!(
            pi_exit_code(&json!({ "details": { "exitCode": 1 } })),
            Some(1)
        );
        assert_eq!(
            pi_exit_code(&json!({ "details": {}, "structuredContent": { "exit_code": 0 } })),
            Some(0)
        );
        assert_eq!(pi_exit_code(&json!({ "content": [] })), None);
    }

    #[test]
    fn 工具失败与打断() {
        let mut p = parser();
        p.on_tool(
            &json!({ "type": "tool_execution_start", "toolCallId": "t", "toolName": "read", "args": { "path": "a.rs" } }),
            0,
            false,
        );
        let end = json!({ "type": "tool_execution_end", "toolCallId": "t", "toolName": "read",
                          "result": { "content": [{ "type": "text", "text": "boom" }] }, "isError": true, "durationMs": 12 });
        match &p.on_tool(&end, 5, false)[0] {
            DriverEvent::ToolCompleted {
                status,
                duration_ms,
                ..
            } => {
                assert_eq!(*status, ToolStatus::Failed);
                assert_eq!(*duration_ms, Some(12));
            }
            other => panic!("{other:?}"),
        }
        // 没见过开始的工具收尾：补一行开始
        let evs = p.on_tool(&end, 5, true);
        assert_eq!(evs.len(), 2);
        assert!(matches!(evs[0], DriverEvent::ToolStarted { .. }));
        assert!(matches!(
            evs[1],
            DriverEvent::ToolCompleted {
                status: ToolStatus::Interrupted,
                ..
            }
        ));
    }

    #[test]
    fn 编辑工具开始给预览收尾换成_pi_的补丁() {
        let mut p = parser();
        let evs = p.on_tool(
            &json!({ "type": "tool_execution_start", "toolCallId": "e", "toolName": "edit",
                     "args": { "path": "src/a.rs", "edits": [{ "oldText": "x", "newText": "y" }] } }),
            0,
            false,
        );
        match &evs[0] {
            DriverEvent::ToolStarted {
                file_diff: Some(diff),
                summary,
                ..
            } => {
                assert_eq!(summary, "src/a.rs");
                assert_eq!(diff.added_lines, 1);
                assert_eq!(diff.removed_lines, 1);
            }
            other => panic!("{other:?}"),
        }
        let patch = "--- src/a.rs\n+++ src/a.rs\n@@ -1,2 +1,2 @@\n ctx\n-x\n+y\n+z\n";
        let evs = p.on_tool(
            &json!({ "type": "tool_execution_end", "toolCallId": "e", "toolName": "edit",
                     "result": { "content": [{ "type": "text", "text": "ok" }], "details": { "patch": patch } } }),
            10,
            false,
        );
        match &evs[0] {
            DriverEvent::ToolCompleted {
                file_diff: Some(diff),
                ..
            } => {
                assert_eq!(diff.file_path, "src/a.rs");
                assert_eq!((diff.added_lines, diff.removed_lines), (2, 1));
                assert!(diff.preview_patch.starts_with("diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,2 +1,2 @@\n"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn 写文件当新文件() {
        let diff =
            pi_start_diff("write", &json!({ "path": "n.txt", "content": "a\nb\n" })).unwrap();
        assert_eq!(diff.change_kind, DiffChangeKind::Added);
        assert_eq!(diff.added_lines, 2);
        assert!(pi_start_diff("read", &json!({ "path": "n.txt" })).is_none());
    }

    #[test]
    fn 工具摘要() {
        assert_eq!(
            summarize_pi_tool("grep", &json!({ "pattern": "fn main" })),
            "fn main"
        );
        assert_eq!(summarize_pi_tool("ls", &json!({})), ".");
        assert_eq!(
            summarize_pi_tool("powershell", &json!({ "command": "dir" })),
            "dir"
        );
        assert_eq!(
            summarize_pi_tool("custom", &json!({ "url": "https://x" })),
            "https://x"
        );
        assert_eq!(summarize_pi_tool("custom", &json!({ "n": 1 })), "");
    }

    #[test]
    fn 确认框成审批卡并按选项回包() {
        let (id, dialog, interaction) = pi_dialog_interaction(&json!({
            "type": "extension_ui_request", "id": "d1", "method": "confirm",
            "title": "Delete branch?", "message": "This cannot be undone."
        }))
        .unwrap();
        assert_eq!(id, "d1");
        assert_eq!(dialog, PiDialog::Confirm);
        match &interaction {
            PendingInteraction::ToolApproval {
                title,
                detail,
                available_decisions,
                ..
            } => {
                assert_eq!(title, "Delete branch?");
                assert_eq!(
                    detail,
                    &ApprovalDetail::Generic {
                        description: "This cannot be undone.".into(),
                        input_json: String::new()
                    }
                );
                assert_eq!(available_decisions, &["accept", "decline"]);
            }
            other => panic!("{other:?}"),
        }
        let approve = |decision| InteractionReply::Approval {
            request_id: "d1".into(),
            decision,
        };
        assert_eq!(
            pi_dialog_reply(Some(&dialog), &approve(ApprovalDecision::AllowOnce)),
            (json!({ "confirmed": true }), false)
        );
        assert_eq!(
            pi_dialog_reply(
                Some(&dialog),
                &approve(ApprovalDecision::Deny { reason: None })
            ),
            (json!({ "confirmed": false }), true)
        );
        assert_eq!(
            pi_dialog_reply(Some(&dialog), &approve(ApprovalDecision::CancelTurn)),
            (json!({ "cancelled": true }), true)
        );
    }

    #[test]
    fn 单选框带回原始选项() {
        let (_, dialog, interaction) = pi_dialog_interaction(&json!({
            "id": "s1", "method": "select", "title": "Pick", "options": ["", "b"]
        }))
        .unwrap();
        match &interaction {
            PendingInteraction::UserQuestion { questions, .. } => {
                assert_eq!(questions[0].key, "s1");
                assert_eq!(questions[0].question, "Pick");
                assert!(!questions[0].allow_other);
                assert_eq!(questions[0].options[0].label, "Empty value");
            }
            other => panic!("{other:?}"),
        }
        let answer = |label: &str| InteractionReply::QuestionAnswers {
            request_id: "s1".into(),
            answers: HashMap::from([("s1".to_string(), label.to_string())]),
        };
        assert_eq!(
            pi_dialog_reply(Some(&dialog), &answer("Empty value")),
            (json!({ "value": "" }), false)
        );
        assert_eq!(
            pi_dialog_reply(Some(&dialog), &answer("b")),
            (json!({ "value": "b" }), false)
        );
        let none = InteractionReply::QuestionAnswers {
            request_id: "s1".into(),
            answers: HashMap::new(),
        };
        assert_eq!(
            pi_dialog_reply(Some(&dialog), &none),
            (json!({ "cancelled": true }), true)
        );
        // 提问卡上点取消走 Approval(CancelTurn)
        let cancel = InteractionReply::Approval {
            request_id: "s1".into(),
            decision: ApprovalDecision::CancelTurn,
        };
        assert_eq!(
            pi_dialog_reply(Some(&dialog), &cancel),
            (json!({ "cancelled": true }), true)
        );
    }

    #[test]
    fn 输入框与编辑框成自由文本题() {
        let (_, dialog, interaction) = pi_dialog_interaction(&json!({
            "id": "i1", "method": "editor", "title": "Commit message", "prefill": "x"
        }))
        .unwrap();
        assert_eq!(dialog, PiDialog::Text);
        match &interaction {
            PendingInteraction::UserQuestion { questions, .. } => {
                assert!(questions[0].multiline);
                assert!(questions[0].allow_other);
                assert!(questions[0].options.is_empty());
            }
            other => panic!("{other:?}"),
        }
        let (_, _, input) = pi_dialog_interaction(&json!({
            "id": "i2", "method": "input", "title": "Name", "placeholder": ""
        }))
        .unwrap();
        match &input {
            PendingInteraction::UserQuestion { questions, .. } => {
                assert!(!questions[0].multiline);
                assert_eq!(questions[0].placeholder, None);
            }
            other => panic!("{other:?}"),
        }
        let answer = InteractionReply::QuestionAnswers {
            request_id: "i1".into(),
            answers: HashMap::from([("i1".to_string(), "feat: x".to_string())]),
        };
        assert_eq!(
            pi_dialog_reply(Some(&dialog), &answer),
            (json!({ "value": "feat: x" }), false)
        );
    }

    #[test]
    fn 终端装饰类请求不进聊天() {
        for method in [
            "notify",
            "setStatus",
            "setWidget",
            "setTitle",
            "set_editor_text",
        ] {
            assert!(pi_dialog_interaction(&json!({ "id": "x", "method": method })).is_none());
        }
    }

    #[test]
    fn 会话统计转上下文用量与累计花费() {
        let evs = pi_stats_events(&json!({
            "tokens": { "input": 10, "output": 5, "cacheRead": 3, "cacheWrite": 0, "total": 18 },
            "cost": 0.25,
            "contextUsage": { "tokens": 5000, "contextWindow": 200000, "percent": 2.5 }
        }));
        assert_eq!(
            evs[0],
            DriverEvent::ContextUsageUpdated(ContextUsageUpdate::Report {
                used_tokens: 5000,
                window_tokens: 200_000,
                percentage: Some(3),
                categories: Vec::new(),
                auto_compact_at: None,
            })
        );
        assert!(matches!(
            evs[1],
            DriverEvent::UsageUpdated {
                input_tokens: Some(10),
                output_tokens: Some(5),
                cache_read_tokens: Some(3),
                ..
            }
        ));
        let after_compaction = pi_stats_events(&json!({
            "contextUsage": { "tokens": null, "contextWindow": 1000, "percent": null }
        }));
        assert_eq!(
            after_compaction,
            vec![DriverEvent::ContextUsageUpdated(
                ContextUsageUpdate::WindowOnly {
                    window_tokens: 1000
                }
            )]
        );
    }

    #[test]
    fn 压缩结束出分隔行失败出错误行() {
        match compaction_end_notice(
            &json!({ "result": { "tokensBefore": 100, "estimatedTokensAfter": 20 } }),
            false,
        ) {
            Some(DriverEvent::StructuredNotice { kind, details, .. }) => {
                assert_eq!(kind, NoticeKind::ContextCompacted);
                assert!(details.is_some());
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            compaction_end_notice(&json!({ "errorMessage": "boom" }), false),
            Some(DriverEvent::StructuredNotice {
                kind: NoticeKind::CompactFailed,
                ..
            })
        ));
        assert!(compaction_end_notice(&json!({ "errorMessage": "boom" }), true).is_none());
        assert!(
            compaction_end_notice(&json!({ "aborted": true, "errorMessage": "x" }), false)
                .is_none()
        );
    }

    #[test]
    fn 失败原因与登录引导() {
        assert_eq!(
            assistant_failure(&json!({ "stopReason": "error", "errorMessage": "rate" })).as_deref(),
            Some("rate")
        );
        assert_eq!(
            assistant_failure(&json!({ "stopReason": "error" })).as_deref(),
            Some("Pi request failed")
        );
        assert_eq!(assistant_failure(&json!({ "stopReason": "stop" })), None);
        assert!(pi_error_needs_sign_in("No API key found for anthropic."));
        assert!(pi_error_needs_sign_in(
            "Authentication failed for \"x\". Run '/login x' to re-authenticate."
        ));
        assert!(!pi_error_needs_sign_in("429 Too Many Requests"));
    }

    #[test]
    fn 自动重试转活动行() {
        match pi_retry_event(
            &json!({ "attempt": 1, "maxAttempts": 3, "delayMs": 2000, "errorMessage": "529 overloaded" }),
            1000,
        ) {
            DriverEvent::RateLimited {
                retry_attempt,
                max_attempts,
                retry_at_ms,
                server_busy,
                ..
            } => {
                assert_eq!(retry_attempt, Some(1));
                assert_eq!(max_attempts, Some(3));
                assert_eq!(retry_at_ms, Some(3000));
                assert!(server_busy);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn 启动参数按会话来源() {
        assert!(PiSessionSource::Fresh.args().is_empty());
        assert_eq!(PiSessionSource::Ephemeral.args(), ["--no-session"]);
        let file = Path::new("s.jsonl");
        assert_eq!(
            PiSessionSource::Resume(file).args(),
            ["--session", "s.jsonl"]
        );
        assert_eq!(PiSessionSource::Fork(file).args(), ["--fork", "s.jsonl"]);
    }
}
