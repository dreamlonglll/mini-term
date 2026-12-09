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
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use base64::Engine as _;
use mt_ai::AgentKind;
use mt_app_core::agent_session::{
    AgentErrorInfo, ApprovalDecision, ApprovalDetail, ApprovalSuggestion, ComposerSubmission,
    DriverEvent, EffortOption, InlineFileDiff, InteractionReply, InteractiveQuestion,
    InteractiveQuestionOption, MessageAttachment, ModelOption, PendingInteraction, PermissionMode,
    SkillOption, SlashCommandOption, ToolStatus, TurnOutcome, format_effort_label,
    plan_claude_skill_dispatch,
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::process::ChildStdin;
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot};

use super::transport::{read_jsonl_line, spawn_stdio_process, write_jsonl_line};

const CTRL_TIMEOUT: Duration = Duration::from_secs(20);

/// 单个正在运行的 `claude` 会话进程。
pub struct ClaudeSessionProcess {
    stdin: Arc<AsyncMutex<Option<ChildStdin>>>,
    req_seq: AtomicU64,
    pending_ctrl: Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value>>>>>,
    /// 挂起的 `can_use_tool` 原始 `input`（回发 `allow` 时必须原样或追加 `answers` 附在 `updatedInput` 里）。
    pending_tool_inputs: Arc<Mutex<HashMap<String, (String, Value)>>>,
    graceful: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
}

pub struct ClaudeInitResult {
    pub process: Arc<ClaudeSessionProcess>,
    pub models: Vec<ModelOption>,
    pub commands: Vec<SlashCommandOption>,
    pub skills: Vec<SkillOption>,
    pub permission_mode: Option<PermissionMode>,
}

impl ClaudeSessionProcess {
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn_and_initialize(
        binary_override: Option<&Path>,
        cwd: &Path,
        resume_session_id: Option<&str>,
        fork_session: bool,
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
        if let Some(sid) = resume_session_id.filter(|s| !s.is_empty()) {
            args.push("--resume".to_string());
            args.push(sid.to_string());
            if fork_session {
                args.push("--fork-session".to_string());
            }
        }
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
        let pending_tool_inputs: Arc<Mutex<HashMap<String, (String, Value)>>> =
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
                let (_, orig_input) = self
                    .pending_tool_inputs
                    .lock()
                    .remove(request_id)
                    .unwrap_or_else(|| (String::new(), json!({})));

                let mut denied = false;
                let resp_body = match decision {
                    ApprovalDecision::AllowOnce | ApprovalDecision::AllowForSession => json!({
                        "behavior": "allow",
                        "updatedInput": orig_input,
                    }),
                    ApprovalDecision::AllowWithSuggestion { payload_json } => {
                        let parsed = serde_json::from_str::<Value>(payload_json).ok();
                        let mut body = json!({
                            "behavior": "allow",
                            "updatedInput": orig_input,
                        });
                        if let Some(suggestion) = parsed {
                            body["updatedPermissions"] = json!([suggestion]);
                        }
                        body
                    }
                    ApprovalDecision::Deny { reason } => {
                        denied = true;
                        json!({
                            "behavior": "deny",
                            "message": reason.as_deref().unwrap_or("User denied tool execution"),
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
                let (_, mut orig_input) = self
                    .pending_tool_inputs
                    .lock()
                    .remove(request_id)
                    .unwrap_or_else(|| ("AskUserQuestion".into(), json!({})));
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
                    self.pending_tool_inputs
                        .lock()
                        .insert(req_id.clone(), (tool_name.clone(), input.clone()));
                    let interaction = build_claude_interaction(&req_id, &tool_name, req, &input);
                    let _ = tx.send(DriverEvent::InteractionRequested(interaction));
                }
            }
            "system" => {
                let sub = msg.get("subtype").and_then(Value::as_str).unwrap_or("");
                match sub {
                    "init" => {
                        let sid = msg
                            .get("session_id")
                            .and_then(Value::as_str)
                            .map(String::from);
                        let model = msg.get("model").and_then(Value::as_str).map(String::from);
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
                    _ => {}
                }
            }
            "stream_event" => {
                if let Some(ev) = msg.get("event") {
                    for drv_ev in stream_state.on_stream_event(ev) {
                        let _ = tx.send(drv_ev);
                    }
                }
            }
            "assistant" => {
                if let Some(blocks) = msg
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(Value::as_array)
                {
                    for drv_ev in stream_state.on_assistant_blocks(blocks) {
                        let _ = tx.send(drv_ev);
                    }
                }
            }
            "user" => {
                if let Some(content) = msg.get("message").and_then(|m| m.get("content")) {
                    if let Some(blocks) = content.as_array() {
                        for b in blocks {
                            if b.get("type").and_then(Value::as_str) == Some("tool_result") {
                                if let Some(tid) = b.get("tool_use_id").and_then(Value::as_str) {
                                    let is_err =
                                        b.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                                    let text = extract_tool_result_text(b.get("content"));
                                    let _ = tx.send(DriverEvent::ToolCompleted {
                                        item_id: tid.to_string(),
                                        output_text: Some(text),
                                        file_diff: None,
                                        status: if is_err {
                                            ToolStatus::Failed
                                        } else {
                                            ToolStatus::Completed
                                        },
                                    });
                                }
                            } else if b.get("type").and_then(Value::as_str) == Some("text") {
                                if let Some(t) = b.get("text").and_then(Value::as_str) {
                                    if t.contains("[Request interrupted by user]") {
                                        stream_state.saw_user_interrupt = true;
                                    }
                                }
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

                let (outcome, error) = if stream_state.saw_user_interrupt {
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

                if let Some(usage) = msg.get("usage") {
                    let _ = tx.send(DriverEvent::UsageUpdated {
                        input_tokens: usage.get("input_tokens").and_then(Value::as_u64),
                        output_tokens: usage.get("output_tokens").and_then(Value::as_u64),
                        cache_read_tokens: usage
                            .get("cache_read_input_tokens")
                            .and_then(Value::as_u64),
                        turn_cost_usd: cost_usd,
                        total_cost_usd: cost_usd,
                    });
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

/// 跟踪单个 Claude 回合内的 `stream_event` 内容块序号与文本/思考 ID 对账。
#[derive(Default)]
struct ClaudeStreamParser {
    turn_seq: u64,
    active_blocks: HashMap<usize, (String, String)>, // index -> (block_type, item_id)
    last_text_id: Option<String>,
    last_thinking_id: Option<String>,
    saw_user_interrupt: bool,
}

impl ClaudeStreamParser {
    fn current_thinking_id(&mut self) -> String {
        if let Some(id) = &self.last_thinking_id {
            return id.clone();
        }
        let id = format!("claude-think-{}", self.turn_seq);
        self.last_thinking_id = Some(id.clone());
        id
    }

    fn reset_for_next_turn(&mut self) {
        self.turn_seq += 1;
        self.active_blocks.clear();
        self.last_text_id = None;
        self.last_thinking_id = None;
        self.saw_user_interrupt = false;
    }

    fn on_stream_event(&mut self, ev: &Value) -> Vec<DriverEvent> {
        let etype = ev.get("type").and_then(Value::as_str).unwrap_or("");
        match etype {
            "content_block_start" => {
                let idx = ev.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let cb = ev.get("content_block").unwrap_or(&Value::Null);
                let btype = cb.get("type").and_then(Value::as_str).unwrap_or("");
                match btype {
                    "text" => {
                        let id = format!("claude-text-{}-{idx}", self.turn_seq);
                        self.last_text_id = Some(id.clone());
                        self.active_blocks.insert(idx, ("text".into(), id));
                    }
                    "thinking" => {
                        let id = self.current_thinking_id();
                        self.active_blocks.insert(idx, ("thinking".into(), id));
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
                        self.active_blocks.insert(idx, ("tool_use".into(), id.clone()));
                        return vec![DriverEvent::ToolStarted {
                            item_id: id,
                            summary: name.clone(),
                            name,
                            input_json: String::new(),
                            file_diff: None,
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
                        let id = self
                            .active_blocks
                            .get(&idx)
                            .map(|(_, id)| id.clone())
                            .or_else(|| self.last_text_id.clone())
                            .unwrap_or_else(|| {
                                let id = format!("claude-text-{}-{idx}", self.turn_seq);
                                self.last_text_id = Some(id.clone());
                                id
                            });
                        vec![DriverEvent::TextDelta {
                            item_id: id,
                            delta: text.to_string(),
                        }]
                    }
                    "thinking_delta" => {
                        let text = delta.get("thinking").and_then(Value::as_str).unwrap_or("");
                        if text.is_empty() {
                            return Vec::new();
                        }
                        let id = self.current_thinking_id();
                        vec![DriverEvent::ThinkingDelta {
                            item_id: id,
                            delta: text.to_string(),
                        }]
                    }
                    _ => Vec::new(),
                }
            }
            "content_block_stop" => {
                let idx = ev.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if let Some((btype, id)) = self.active_blocks.remove(&idx) {
                    if btype == "thinking" {
                        return vec![DriverEvent::ThinkingFinished {
                            item_id: id,
                            duration_ms: None,
                        }];
                    }
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn on_assistant_blocks(&mut self, blocks: &[Value]) -> Vec<DriverEvent> {
        let mut out = Vec::new();
        for (idx, b) in blocks.iter().enumerate() {
            let btype = b.get("type").and_then(Value::as_str).unwrap_or("");
            match btype {
                "text" => {
                    if let Some(text) = b.get("text").and_then(Value::as_str) {
                        let id = self
                            .last_text_id
                            .take()
                            .unwrap_or_else(|| format!("claude-text-{}-final-{idx}", self.turn_seq));
                        out.push(DriverEvent::TextReplaced {
                            item_id: id,
                            markdown: text.to_string(),
                            finished: true,
                        });
                    }
                }
                "thinking" => {
                    let id = self.current_thinking_id();
                    if let Some(t) = b.get("thinking").and_then(Value::as_str) {
                        if !t.is_empty() {
                            out.push(DriverEvent::ThinkingDelta {
                                item_id: id.clone(),
                                delta: String::new(),
                            });
                        }
                    }
                    out.push(DriverEvent::ThinkingFinished {
                        item_id: id,
                        duration_ms: None,
                    });
                    self.last_thinking_id = None;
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
                    let summary = summarize_claude_tool(&name, input);
                    let file_diff = extract_claude_tool_diff(&name, input);
                    out.push(DriverEvent::ToolStarted {
                        item_id: id,
                        name,
                        summary,
                        input_json: serde_json::to_string_pretty(input).unwrap_or_default(),
                        file_diff,
                    });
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

    // 拼接 @文件 引用前缀
    let mut text = String::new();
    for att in &sub.attachments {
        if let MessageAttachment::FileMention { path, .. } = att
            && !sub.text.contains(path)
        {
            text.push_str(&format!("@{path} "));
        }
    }
    text.push_str(&sub.text);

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
            let description = c
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            Some(SlashCommandOption { name, description })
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
                                        Some(InteractiveQuestionOption { label, description })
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

    let suggestions = req
        .get("permission_suggestions")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|s| {
                    let label = match (
                        s.get("type").and_then(Value::as_str),
                        s.get("mode").and_then(Value::as_str),
                    ) {
                        (Some("setMode"), Some("acceptEdits")) => "本会话自动允许编辑".into(),
                        (Some("setMode"), Some(m)) => format!("切换为 {m} 模式"),
                        _ => "记住本会话规则".into(),
                    };
                    ApprovalSuggestion {
                        label,
                        payload_json: s.to_string(),
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    PendingInteraction::ToolApproval {
        request_id: req_id.to_string(),
        tool_use_id,
        tool_name: tool_name.to_string(),
        title: format!("请求使用 {tool_name}"),
        detail,
        suggestions,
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

fn extract_claude_tool_diff(name: &str, input: &Value) -> Option<InlineFileDiff> {
    let path = input.get("file_path").and_then(Value::as_str)?.to_string();
    match name {
        "Edit" => {
            let old = input.get("old_string").and_then(Value::as_str).unwrap_or("");
            let new = input.get("new_string").and_then(Value::as_str).unwrap_or("");
            let mut patch = String::new();
            let mut removed = 0usize;
            let mut added = 0usize;
            for line in old.lines() {
                patch.push('-');
                patch.push_str(line);
                patch.push('\n');
                removed += 1;
            }
            for line in new.lines() {
                patch.push('+');
                patch.push_str(line);
                patch.push('\n');
                added += 1;
            }
            Some(InlineFileDiff {
                file_path: path,
                added_lines: added,
                removed_lines: removed,
                preview_patch: patch,
            })
        }
        "Write" => {
            let content = input.get("content").and_then(Value::as_str).unwrap_or("");
            let mut patch = String::new();
            let mut added = 0usize;
            for (idx, line) in content.lines().enumerate() {
                added += 1;
                if idx < 40 {
                    patch.push('+');
                    patch.push_str(line);
                    patch.push('\n');
                }
            }
            if added > 40 {
                patch.push_str(&format!("… (+{} 行)\n", added - 40));
            }
            Some(InlineFileDiff {
                file_path: path,
                added_lines: added,
                removed_lines: 0,
                preview_patch: patch,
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
