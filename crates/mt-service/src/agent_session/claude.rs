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

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use base64::Engine as _;
use mt_ai::AgentKind;
use mt_app_core::agent_session::{
    AgentErrorInfo, ApprovalDecision, ApprovalDetail, CompactionSizes, ComposerSubmission,
    DiffChangeKind, DriverEvent, EffortOption, InlineFileDiff, InteractionReply,
    InteractiveQuestion, InteractiveQuestionOption, MessageAttachment, ModelOption, NoticeAction,
    NoticeKind, NoticeLevel, PendingInteraction, PermissionMode, PlanStep, PlanStepStatus,
    SkillOption, SlashCommandOption, SubagentMeta, ToolCallMeta, ToolStatus, TurnOutcome,
    WebSearchResult, build_unified_file_patch, compaction_details_json, format_effort_label,
    plan_claude_skill_dispatch, retry_fallback_message, retry_is_server_busy,
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::process::ChildStdin;
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot};

use super::claude_autocompact::{normalize_model, resolve_autocompact_window};
use super::transport::{read_jsonl_line, spawn_stdio_process, write_jsonl_line};

const CTRL_TIMEOUT: Duration = Duration::from_secs(20);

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
            "--permission-mode".to_string(),
            permission_mode.as_claude_cli_arg().to_string(),
            "--permission-prompt-tool".to_string(),
            "stdio".to_string(),
            "--forward-subagent-text".to_string(),
        ];
        args.extend(claude_resume_args(resume_session_id, fork_session, resume_at));
        if let Some(m) = model.filter(|s| !s.is_empty()) {
            args.push("--model".to_string());
            args.push(m.to_string());
        }
        if let Some(ef) = effort.filter(|s| !s.is_empty()) {
            args.push("--effort".to_string());
            args.push(ef.to_string());
        }

        let transport = spawn_stdio_process("claude", &args, cwd, binary_override, &[])?;

        let stdin = Arc::new(AsyncMutex::new(Some(transport.stdin)));
        let pending_ctrl: Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value>>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let pending_tool_inputs: Arc<Mutex<HashMap<String, PendingToolUse>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let graceful = Arc::new(AtomicBool::new(false));
        let alive = Arc::new(AtomicBool::new(true));

        let proc_arc = Arc::new(Self {
            stdin,
            req_seq: AtomicU64::new(1),
            pending_ctrl: Arc::clone(&pending_ctrl),
            pending_tool_inputs: Arc::clone(&pending_tool_inputs),
            graceful: Arc::clone(&graceful),
            alive: Arc::clone(&alive),
            interrupt_requested: AtomicBool::new(false),
        });

        // 后台 stdout 读取循环
        let mut reader = transport.stdout;
        let mut child = transport.child;
        let reader_proc = Arc::clone(&proc_arc);
        let event_tx = tx.clone();
        let parser_cwd = cwd.to_path_buf();
        tokio::spawn(async move {
            let mut line_buf = Vec::with_capacity(8192);
            let mut stream_state = ClaudeStreamParser::default();
            stream_state.autocompact.cwd = Some(parser_cwd);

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
            .send_control(json!({ "subtype": "initialize" }))
            .await
            .context("claude stream-json initialize 失败")?;

        let models = parse_claude_models(&init_val);
        let commands = parse_claude_commands(&init_val);
        let init_mode = init_val
            .get("current_permission_mode")
            .and_then(Value::as_str)
            .map(PermissionMode::from_claude_wire);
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

        match tokio::time::timeout(CTRL_TIMEOUT, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(anyhow!("claude control_request 通道关闭")),
            Err(_) => {
                self.pending_ctrl.lock().remove(&req_id);
                Err(anyhow!("claude control_request 超时"))
            }
        }
    }

    pub async fn send_user_message(
        &self,
        submission: &ComposerSubmission,
        skills: &[SkillOption],
    ) -> Result<()> {
        let content = build_claude_user_content(submission, skills);
        // 停止中发的消息进排队、不会走到这里，所以新消息一定属于新回合（或正常插话）
        self.interrupt_requested.store(false, Ordering::SeqCst);
        self.send_raw(&json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": content,
            }
        }))
        .await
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
    pub async fn set_model(&self, model: &str) -> Result<Option<String>> {
        let res = self
            .send_control(json!({
                "subtype": "set_model",
                "model": model,
            }))
            .await?;
        Ok(res.get("model").and_then(Value::as_str).map(String::from))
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

    pub async fn interrupt(&self) -> Result<()> {
        self.interrupt_requested.store(true, Ordering::SeqCst);
        let _ = self
            .send_control(json!({ "subtype": "interrupt" }))
            .await?;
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
        &self,
        msg: Value,
        stream_state: &mut ClaudeStreamParser,
        tx: &mpsc::UnboundedSender<DriverEvent>,
    ) {
        let mtype = msg.get("type").and_then(Value::as_str).unwrap_or("");
        match mtype {
            "control_response" => {
                let resp = msg.get("response").unwrap_or(&Value::Null);
                if let Some(rid) = resp.get("request_id").and_then(Value::as_str) {
                    if let Some(waiter) = self.pending_ctrl.lock().remove(rid) {
                        if resp.get("subtype").and_then(Value::as_str) == Some("error") {
                            let err_msg = resp
                                .get("error")
                                .and_then(Value::as_str)
                                .unwrap_or("control_request error");
                            let _ = waiter.send(Err(anyhow!("{err_msg}")));
                        } else {
                            let _ = waiter.send(Ok(resp
                                .get("response")
                                .cloned()
                                .unwrap_or(Value::Null)));
                        }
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
            "system" => {
                let sub = msg.get("subtype").and_then(Value::as_str).unwrap_or("");
                // 子代理任务帧（task_started / task_progress / task_notification）带实时用量，
                // 按 tool_use_id 并到对应的 Task 调用上；帧本身照旧走下面的分支
                if let Some((item_id, meta)) = claude_task_frame_meta(&msg) {
                    let _ = tx.send(DriverEvent::ToolMetaUpdated { item_id, meta });
                }
                match sub {
                    "init" => {
                        let sid = msg
                            .get("session_id")
                            .and_then(Value::as_str)
                            .map(String::from);
                        let model = msg.get("model").and_then(Value::as_str).map(String::from);
                        if let Some(m) = model.as_deref() {
                            stream_state.autocompact.observe_model(m);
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
                    }
                    "status" => {
                        if let Some(mode_raw) = msg.get("permissionMode").and_then(Value::as_str) {
                            let _ = tx.send(DriverEvent::ModeChanged(
                                PermissionMode::from_claude_wire(mode_raw),
                            ));
                        }
                        // `status: "compacting"` 开始压缩，`status: null` / 其它值收尾
                        if let Some(status) = msg.get("status") {
                            let _ = tx.send(DriverEvent::Compacting {
                                active: status.as_str() == Some("compacting"),
                            });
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
                        let _ = tx.send(DriverEvent::Compacting { active: true });
                    }
                    "compact_boundary" | "context_compacted" => {
                        // 压缩收尾：活动行退出「Compacting context…」，时间线留一条居中分隔行
                        let _ = tx.send(DriverEvent::Compacting { active: false });
                        let _ = tx.send(claude_compaction_notice(&msg));
                    }
                    "clear" | "context_cleared" | "session_cleared" => {
                        let _ = tx.send(DriverEvent::StructuredNotice {
                            level: NoticeLevel::Info,
                            kind: NoticeKind::ContextCleared,
                            text: "Context cleared".to_string(),
                            details: None,
                            action: None,
                        });
                    }
                    "retry" | "rate_limit" | "api_retry" => {
                        let _ = tx.send(claude_retry_event(&msg, chrono::Utc::now().timestamp_millis()));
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
                                action: (level == NoticeLevel::Error).then_some(NoticeAction::Retry),
                            });
                        }
                    }
                }
            }
            "rate_limit_event" => {
                // CLI 每回合都报一次额度快照，`allowed` 只是「额度正常」，不是限流
                if let Some(notice) = rate_limit_notice(&msg) {
                    let _ = tx.send(notice);
                }
            }
            "error" => {
                let err_text = msg
                    .get("error")
                    .and_then(|e| e.get("message").and_then(Value::as_str).or_else(|| e.as_str()))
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
                if parent_id.is_none()
                    && let Some(uuid) = msg.get("uuid").and_then(Value::as_str).filter(|u| !u.is_empty())
                {
                    stream_state.last_main_assistant_uuid = Some(uuid.to_string());
                }
                // 主线 assistant 的 `message.model` 跟得上运行中 `set_model` 切换的模型
                if parent_id.is_none()
                    && let Some(m) = msg
                        .get("message")
                        .and_then(|m| m.get("model"))
                        .and_then(Value::as_str)
                {
                    stream_state.autocompact.observe_model(m);
                }
                // 单次 API 调用的 usage = 这一刻的上下文大小，上下文环只认它；子代理那份是
                // 子代理自己的上下文，不能拿来覆盖主线
                if parent_id.is_none()
                    && let Some(usage) = msg.get("message").and_then(|m| m.get("usage"))
                {
                    let input_tokens = usage.get("input_tokens").and_then(Value::as_u64);
                    let output_tokens = usage.get("output_tokens").and_then(Value::as_u64);
                    let cache_read = usage
                        .get("cache_read_input_tokens")
                        .and_then(Value::as_u64);
                    let cache_create = usage
                        .get("cache_creation_input_tokens")
                        .and_then(Value::as_u64);
                    let ctx_used = input_tokens.unwrap_or(0)
                        + cache_read.unwrap_or(0)
                        + cache_create.unwrap_or(0);
                    if ctx_used > 0 || output_tokens.is_some() {
                        let _ = tx.send(DriverEvent::UsageUpdated {
                            input_tokens,
                            output_tokens,
                            cache_read_tokens: cache_read,
                            turn_cost_usd: None,
                            total_cost_usd: None,
                            context_used_tokens: (ctx_used > 0).then_some(ctx_used),
                            context_window_tokens: stream_state.autocompact.effective(),
                        });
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
                if let Some(content) = msg.get("message").and_then(|m| m.get("content")) {
                    if let Some(blocks) = content.as_array() {
                        // 顶层 `tool_use_result` 是整条消息一份：只有一个 tool_result 时才能确定归属
                        let result_count = blocks
                            .iter()
                            .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
                            .count();
                        let tool_use_result =
                            msg.get("tool_use_result").filter(|_| result_count == 1);
                        for b in blocks {
                            if b.get("type").and_then(Value::as_str) == Some("tool_result") {
                                if let Some(tid) = b.get("tool_use_id").and_then(Value::as_str) {
                                    let is_err =
                                        b.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                                    let text = extract_tool_result_text(b.get("content"));
                                    let exit_code = extract_claude_exit_code(b, &text, is_err);
                                    let duration_ms = stream_state.finish_tool_duration(tid, now_ms);
                                    let interrupted =
                                        self.interrupt_requested.load(Ordering::SeqCst);
                                    let _ = tx.send(DriverEvent::ToolCompleted {
                                        item_id: tid.to_string(),
                                        output_text: Some(text),
                                        file_diff: None,
                                        status: claude_tool_result_status(is_err, interrupted),
                                        exit_code,
                                        duration_ms,
                                    });
                                    if let Some(meta) =
                                        stream_state.take_tool_result_meta(tid, b, tool_use_result)
                                    {
                                        let _ = tx.send(DriverEvent::ToolMetaUpdated {
                                            item_id: tid.to_string(),
                                            meta,
                                        });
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
            }
            "result" => {
                let now_ms = chrono::Utc::now().timestamp_millis();
                let is_err = msg.get("is_error").and_then(Value::as_bool).unwrap_or(false);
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

                let model_context_window = msg
                    .get("modelUsage")
                    .and_then(Value::as_object)
                    .and_then(|map| {
                        map.values()
                            .filter_map(|v| {
                                v.get("contextWindow")
                                    .or_else(|| v.get("context_window"))
                                    .and_then(Value::as_u64)
                            })
                            .filter(|&w| w > 0)
                            .max()
                    });
                // 上下文环的分母是用户设的自动压缩窗口（封顶到模型窗口），没设才是模型窗口
                if model_context_window.is_some() {
                    stream_state.autocompact.model_window = model_context_window;
                }
                let context_window_tokens =
                    stream_state.autocompact.effective().or(model_context_window);

                if let Some(usage) = msg.get("usage") {
                    // `result.usage` 是整个回合所有 API 调用的累计（实测：多轮工具调用后缓存读取
                    // 累到 1.0M），只当本回合 token 统计，不当上下文大小——那个以主线 assistant
                    // 最后一次调用的 usage 为准
                    let input_tokens = usage.get("input_tokens").and_then(Value::as_u64);
                    let output_tokens = usage.get("output_tokens").and_then(Value::as_u64);
                    let cache_read_tokens = usage
                        .get("cache_read_input_tokens")
                        .and_then(Value::as_u64);
                    let _ = tx.send(DriverEvent::UsageUpdated {
                        input_tokens,
                        output_tokens,
                        cache_read_tokens,
                        turn_cost_usd: cost_usd,
                        total_cost_usd: cost_usd,
                        context_used_tokens: None,
                        context_window_tokens,
                    });
                } else if context_window_tokens.is_some() || cost_usd.is_some() {
                    let _ = tx.send(DriverEvent::UsageUpdated {
                        input_tokens: None,
                        output_tokens: None,
                        cache_read_tokens: None,
                        turn_cost_usd: cost_usd,
                        total_cost_usd: cost_usd,
                        context_used_tokens: None,
                        context_window_tokens,
                    });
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
            _ => {}
        }
    }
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
#[derive(Default)]
struct ClaudeStreamParser {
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
    /// 本回合最后一条主线（非子代理）assistant transcript 条目的 `uuid`。
    last_main_assistant_uuid: Option<String>,
    /// 跨回合保留：主线模型的自动压缩窗口。
    autocompact: AutoCompactState,
}

/// 主线模型的自动压缩窗口：按「进程 × 模型」解析一次（CLI 也只在启动时读 `modelSettings`），
/// 再用 CLI 上报的模型窗口封顶。`cwd` 为空（单测直接构造解析器）时不读任何设置文件。
#[derive(Default)]
struct AutoCompactState {
    cwd: Option<PathBuf>,
    model: Option<String>,
    window: Option<u64>,
    model_window: Option<u64>,
}

impl AutoCompactState {
    fn observe_model(&mut self, raw: &str) {
        let Some(cwd) = self.cwd.as_deref() else {
            return;
        };
        let model = normalize_model(raw);
        // `<synthetic>` 是 CLI 自己合成的消息（API 报错 / 中断），不代表换了模型
        if model.is_empty() || model.starts_with('<') || self.model.as_deref() == Some(&model) {
            return;
        }
        self.window = resolve_autocompact_window(cwd, &model);
        self.model = Some(model);
        self.model_window = None;
    }

    fn effective(&self) -> Option<u64> {
        let window = self.window?;
        Some(self.model_window.map_or(window, |mw| window.min(mw)))
    }
}

impl ClaudeStreamParser {
    /// 主线当前思考条目 id（`system/thinking_tokens` 只针对主线）。
    fn current_thinking_id(&mut self) -> String {
        self.main.current_thinking_id(self.turn_seq)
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

    fn reset_for_next_turn(&mut self) {
        self.turn_seq += 1;
        self.main = StreamLane::default();
        self.subagents.clear();
        self.tool_started_at.clear();
        self.saw_user_interrupt = false;
        self.last_main_assistant_uuid = None;
    }

    fn on_stream_event(
        &mut self,
        ev: &Value,
        parent_tool_use_id: Option<&str>,
    ) -> Vec<DriverEvent> {
        let turn_seq = self.turn_seq;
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
                    return vec![DriverEvent::ThinkingFinished {
                        item_id: id,
                        duration_ms: None,
                    }];
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn on_assistant_blocks(
        &mut self,
        blocks: &[Value],
        parent_tool_use_id: Option<&str>,
    ) -> Vec<DriverEvent> {
        let mut out = Vec::new();
        let now_ms = chrono::Utc::now().timestamp_millis();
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
                        duration_ms: None,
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
                    let media_type = guess_image_mime(path);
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

fn guess_image_mime(path: &str) -> &'static str {
    match Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        _ => "image/png",
    }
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
/// 的上下文大小，有的版本还带 `post_tokens`；都没有就只画文字。
fn claude_compaction_notice(msg: &Value) -> DriverEvent {
    let meta = msg.get("compact_metadata").unwrap_or(msg);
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
            Some(SlashCommandOption {
                name,
                description,
                builtin,
                aliases,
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
    }
}

fn summarize_claude_tool(name: &str, input: &Value) -> String {
    for key in ["file_path", "command", "pattern", "path", "query", "url", "description"] {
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
            let status = match item.get("status").and_then(Value::as_str) {
                Some("completed" | "done") => PlanStepStatus::Completed,
                Some("in_progress" | "inProgress" | "working") => PlanStepStatus::InProgress,
                Some("cancelled" | "canceled") => PlanStepStatus::Cancelled,
                Some("failed" | "error") => PlanStepStatus::Failed,
                _ => PlanStepStatus::Pending,
            };
            Some(PlanStep { label, status })
        })
        .collect()
}

fn extract_claude_exit_code(block: &Value, text: &str, is_err: bool) -> Option<i32> {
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
        for prefix in ["exit code ", "exit code: ", "exit status ", "exited with code "] {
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
    if is_err { None } else { None }
}

fn extract_claude_tool_diff(name: &str, input: &Value) -> Option<InlineFileDiff> {
    let path = input.get("file_path").and_then(Value::as_str)?.to_string();
    match name {
        "Edit" => {
            let old = input.get("old_string").and_then(Value::as_str).unwrap_or("");
            let new = input.get("new_string").and_then(Value::as_str).unwrap_or("");
            let (patch, added, removed, truncated) = build_unified_file_patch(
                &path,
                None,
                DiffChangeKind::Modified,
                old,
                new,
                160,
            );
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
            let (patch, added, removed, truncated) = build_unified_file_patch(
                &path,
                None,
                DiffChangeKind::Added,
                "",
                content,
                160,
            );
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
    for item in r.get("results").and_then(Value::as_array).into_iter().flatten() {
        for hit in item.get("content").and_then(Value::as_array).into_iter().flatten() {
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
        total_tokens: usage.and_then(|u| u.get("total_tokens")).and_then(Value::as_u64),
        total_duration_ms: usage.and_then(|u| u.get("duration_ms")).and_then(Value::as_u64),
        tool_use_count: usage.and_then(|u| u.get("tool_uses")).and_then(Value::as_u64),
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
        assert!(rules.iter().all(|r| r["destination"] == "session"), "绝不写 settings 文件");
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
            Some(DriverEvent::StructuredNotice { level, kind, text, action, .. }) => {
                assert_eq!(level, NoticeLevel::Warning);
                assert_eq!(kind, NoticeKind::Generic);
                assert!(text.starts_with("Approaching 5-hour limit (92% used) · resets "), "{text}");
                assert!(action.is_none());
            }
            other => panic!("expected warning notice, got {other:?}"),
        }
        match rate_limit_notice(&event("rejected", 1.0)) {
            Some(DriverEvent::StructuredNotice { kind, text, action, .. }) => {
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
        assert_eq!(claude_deny_message("Bash", Some("   ")), "User denied this action.");
        assert_eq!(claude_deny_message("Write", None), "User denied this action.");
        assert_eq!(
            claude_deny_message("ExitPlanMode", Some("先补测试")),
            "The user asked you to keep planning and said:\n先补测试"
        );
        assert!(claude_deny_message("ExitPlanMode", None).contains("call ExitPlanMode again"));
    }

    #[test]
    fn stopped_tool_results_count_as_interrupted_not_failed() {
        assert_eq!(claude_tool_result_status(false, false), ToolStatus::Completed);
        assert_eq!(claude_tool_result_status(false, true), ToolStatus::Completed);
        assert_eq!(claude_tool_result_status(true, false), ToolStatus::Failed);
        assert_eq!(claude_tool_result_status(true, true), ToolStatus::Interrupted);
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
    }

    #[test]
    fn resume_args_truncating_resume_always_forks() {
        assert!(claude_resume_args(None, true, Some("u-1")).is_empty());
        assert_eq!(claude_resume_args(Some("s-1"), false, None), ["--resume", "s-1"]);
        assert_eq!(
            claude_resume_args(Some("s-1"), true, None),
            ["--resume", "s-1", "--fork-session"]
        );
        assert_eq!(
            claude_resume_args(Some("s-1"), false, Some("u-9")),
            ["--resume", "s-1", "--fork-session", "--resume-session-at", "u-9"]
        );
        assert_eq!(claude_resume_args(Some("s-1"), false, Some("")), ["--resume", "s-1"]);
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
                DriverEvent::SubagentContent { parent_tool_use_id, event } => {
                    Some((parent_tool_use_id.clone(), event.as_ref().clone()))
                }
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
        assert!(!blocks.iter().any(|e| matches!(e, DriverEvent::PlanUpdated { .. })));

        // 主线定稿落在流式那条上
        let main_final = p.on_assistant_blocks(&[json!({ "type": "text", "text": "Main reply" })], None);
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
}
