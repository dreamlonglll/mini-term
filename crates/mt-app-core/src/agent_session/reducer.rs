//! GUI Agent Session 纯事件归并状态机（`reduce_event`）。
//!
//! 将各协议驱动发射的 [`DriverEvent`] 确定性地折算到 [`AgentThreadState`]，
//! 并返回宿主需要兑现的离散副作用（状态灯与提醒转换、刷新下一条排队消息、写盘快照等）。

use unicode_segmentation::UnicodeSegmentation;

use crate::tree::PaneStatus;

use super::model::*;

/// 自动从首条用户消息生成标题时的最大字素数。
const AUTO_TITLE_MAX_GRAPHEMES: usize = 24;

/// 单个工具输出在内存快照里的最大保留字节数，防止一次 `cat` 大文件撑爆内存与 SQLite。
const MAX_TOOL_OUTPUT_BYTES: usize = 64 * 1024;

/// 状态变化提醒信息，直接对齐 `mt_service::notify::StatusTransition` 的口径。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusChangeNotice {
    pub old_status: PaneStatus,
    pub new_status: PaneStatus,
    pub old_attention: bool,
    pub new_attention: bool,
    /// `"Stop"` / `"PermissionRequest"` / `"Elicitation"` / `"Interrupt"` / `"StopFailure"`。
    pub cause: Option<&'static str>,
}

/// `reduce_event` 产出的副作用指令。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReduceEffects {
    /// 结构/状态/标题/审批队列等变化（需要通知 `TitleBar` / `WorkbenchTabBar` / `ProjectList` / 托盘）。
    pub structural_changed: bool,
    /// 仅当前会话内容变化（静默刷新对应 `AgentSessionView`）。
    pub content_changed: bool,
    /// 需要持久化到 `agent_sessions.db`（流式 delta 为 `false`，回合边界/工具完成/审批为 `true`）。
    pub persist_dirty: bool,
    /// 回合结束后宿主可从 `queued_prompts` 弹出下一条发送。
    pub flush_queue: bool,
    /// 若状态或 attention 发生变化，交给 `DoneTracker` / `AlertHub` 处理。
    pub status_notice: Option<StatusChangeNotice>,
}

/// 根据工具名归一工具大类，供 UI 收束连续只读工具与抽取内联 Diff。
pub fn classify_tool_category(tool_name: &str) -> ToolCategory {
    let lower = tool_name.trim().to_ascii_lowercase();
    if lower.starts_with("mcp__") || lower.contains("mcp") {
        return ToolCategory::Mcp;
    }
    match lower.as_str() {
        "read" | "read_file" | "view_file" | "view_file_outline" | "view_code_item"
        | "notebookread" | "list_dir" | "read_resource" | "list_resources" => ToolCategory::Read,
        "grep" | "glob" | "search" | "find_by_name" | "grep_search" | "toolsearch"
        | "websearch" | "webfetch" | "search_web" => ToolCategory::Search,
        "edit" | "edit_file" | "write" | "write_file" | "replace_file_content"
        | "multi_replace_file_content" | "multi_edit" | "notebookedit" | "filechange"
        | "apply_patch" => ToolCategory::Edit,
        "bash" | "powershell" | "shell" | "commandexecution" | "run_command" => ToolCategory::Shell,
        "task" | "agent" | "subagent" | "collabagenttoolcall" | "invoke_subagent" => {
            ToolCategory::Subagent
        }
        _ => ToolCategory::Other,
    }
}

/// 按字素安全截断字符串作为默认会话标题（剥掉换行与首尾空白）。
pub fn derive_auto_title(text: &str) -> Option<String> {
    let first_line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())?;
    let mut out = String::new();
    let mut count = 0usize;
    let mut truncated = false;
    for g in first_line.graphemes(true) {
        if count >= AUTO_TITLE_MAX_GRAPHEMES {
            truncated = true;
            break;
        }
        out.push_str(g);
        count += 1;
    }
    if truncated {
        out.push('…');
    }
    Some(out)
}

/// 将一条 `DriverEvent` 归并进 `state`。
pub fn reduce_event(state: &mut AgentThreadState, event: DriverEvent) -> ReduceEffects {
    let old_status = state.status.to_pane_status();
    let old_attention = state.needs_attention();
    let mut effects = ReduceEffects::default();
    let mut explicit_cause: Option<&'static str> = None;

    match event {
        DriverEvent::Connecting => {
            state.status = AgentRunStatus::Connecting;
            state.last_error = None;
            effects.structural_changed = true;
        }
        DriverEvent::Initialized {
            cli_session_id,
            model,
            effort,
            permission_mode,
            models,
            efforts,
            commands,
            skills,
        } => {
            if let Some(sid) = cli_session_id.filter(|s| !s.is_empty()) {
                state.cli_session_id = Some(sid);
            }
            if let Some(m) = model.filter(|s| !s.is_empty()) {
                state.model = Some(m);
            }
            if let Some(ef) = effort.filter(|s| !s.is_empty()) {
                state.reasoning_effort = Some(ef);
            }
            if let Some(mode) = permission_mode {
                state.permission_mode = mode;
            }
            if !models.is_empty() {
                state.available_models = models;
            }
            if !efforts.is_empty() {
                state.available_efforts = efforts;
            } else {
                sync_efforts_from_active_model(state);
            }
            if !commands.is_empty() {
                state.available_commands = commands;
            }
            if !skills.is_empty() {
                state.available_skills = skills;
            }
            if matches!(
                state.status,
                AgentRunStatus::Detached | AgentRunStatus::Connecting | AgentRunStatus::Error
            ) {
                state.status = AgentRunStatus::Idle;
            }
            state.last_error = None;
            effects.structural_changed = true;
            effects.content_changed = true;
            effects.persist_dirty = true;
        }
        DriverEvent::ConfigOptionsUpdated {
            model,
            effort,
            models,
            efforts,
            permission_mode,
        } => {
            if let Some(m) = model.filter(|s| !s.is_empty()) {
                state.model = Some(m);
            }
            if let Some(models) = models
                && !models.is_empty()
            {
                state.available_models = models;
            }
            if let Some(efforts) = efforts {
                state.available_efforts = efforts;
                if state.available_efforts.is_empty() {
                    state.reasoning_effort = None;
                } else if let Some(ef) = effort.filter(|s| !s.is_empty()) {
                    state.reasoning_effort = Some(ef);
                } else if let Some(cur) = state.reasoning_effort.as_deref()
                    && !state
                        .available_efforts
                        .iter()
                        .any(|o| o.id.eq_ignore_ascii_case(cur))
                {
                    state.reasoning_effort = None;
                }
            } else if let Some(ef) = effort.filter(|s| !s.is_empty()) {
                state.reasoning_effort = Some(ef);
            }
            if let Some(mode) = permission_mode {
                state.permission_mode = mode;
            }
            effects.structural_changed = true;
            effects.content_changed = true;
            effects.persist_dirty = true;
        }
        DriverEvent::CommandsUpdated(commands) => {
            if !commands.is_empty() {
                state.available_commands = commands;
                effects.content_changed = true;
            }
        }
        DriverEvent::SkillsUpdated(skills) => {
            if state.available_skills != skills {
                state.available_skills = skills;
                effects.content_changed = true;
            }
        }
        DriverEvent::HistoryLoaded {
            cli_session_id,
            turns,
        } => {
            state.cli_session_id = Some(cli_session_id);
            if !turns.is_empty() {
                // 仅在本地还没有回合或历史更长时替换，避免覆盖更新的内存态
                if state.turns.len() <= turns.len() {
                    state.turns = turns;
                }
                if !state.custom_title {
                    if let Some(title) = first_user_title(&state.turns) {
                        state.title = title;
                    }
                }
            }
            effects.structural_changed = true;
            effects.content_changed = true;
            effects.persist_dirty = true;
        }
        DriverEvent::TurnStarted {
            turn_id,
            user_submission,
            now_ms,
        } => {
            state.status = AgentRunStatus::Working;
            state.last_error = None;
            state.updated_at_ms = now_ms;

            // 若当前最后一个回合就是同一个 InProgress 回合（例如宿主乐观追加后服务端再回推），复用它
            let reuse_last = state
                .turns
                .last()
                .is_some_and(|t| t.status == TurnStatus::InProgress && (t.id == turn_id || t.id.starts_with("optimistic-")));

            if reuse_last {
                if let Some(last) = state.turns.last_mut() {
                    last.id = turn_id;
                    if let Some(sub) = user_submission {
                        let has_user = last
                            .items
                            .iter()
                            .any(|it| matches!(it, TimelineItem::UserMessage { .. }));
                        if !has_user {
                            if !state.custom_title {
                                if let Some(t) = derive_auto_title(&sub.text) {
                                    state.title = t;
                                }
                            }
                            last.items.insert(
                                0,
                                TimelineItem::UserMessage {
                                    id: format!("user-{}", last.seq),
                                    text: sub.text,
                                    attachments: sub.attachments,
                                },
                            );
                        }
                    }
                }
            } else {
                let seq = state.turns.last().map(|t| t.seq + 1).unwrap_or(1);
                let mut items = Vec::new();
                if let Some(sub) = user_submission {
                    if !state.custom_title && state.turns.is_empty() {
                        if let Some(t) = derive_auto_title(&sub.text) {
                            state.title = t;
                        }
                    }
                    items.push(TimelineItem::UserMessage {
                        id: format!("user-{seq}"),
                        text: sub.text,
                        attachments: sub.attachments,
                    });
                }
                state.turns.push(AgentTurn {
                    id: turn_id,
                    seq,
                    status: TurnStatus::InProgress,
                    started_at_ms: now_ms,
                    completed_at_ms: None,
                    items,
                    turn_diff: None,
                    cost_usd: None,
                });
            }
            effects.structural_changed = true;
            effects.content_changed = true;
            effects.persist_dirty = true;
        }
        DriverEvent::ThinkingDelta { item_id, delta } => {
            let turn = ensure_active_turn(state);
            if let Some(TimelineItem::Thinking { text, .. }) =
                find_item_mut(turn, &item_id)
            {
                text.push_str(&delta);
            } else {
                turn.items.push(TimelineItem::Thinking {
                    id: item_id,
                    text: delta,
                    estimated_tokens: None,
                    duration_ms: None,
                    finished: false,
                });
            }
            effects.content_changed = true;
        }
        DriverEvent::ThinkingTokens {
            item_id,
            estimated_tokens,
        } => {
            let turn = ensure_active_turn(state);
            if let Some(TimelineItem::Thinking {
                estimated_tokens: tok,
                ..
            }) = find_item_mut(turn, &item_id)
            {
                *tok = Some(estimated_tokens);
            } else {
                turn.items.push(TimelineItem::Thinking {
                    id: item_id,
                    text: String::new(),
                    estimated_tokens: Some(estimated_tokens),
                    duration_ms: None,
                    finished: false,
                });
            }
            effects.content_changed = true;
        }
        DriverEvent::ThinkingFinished {
            item_id,
            duration_ms,
        } => {
            let turn = ensure_active_turn(state);
            if let Some(TimelineItem::Thinking {
                duration_ms: dur,
                finished,
                ..
            }) = find_item_mut(turn, &item_id)
            {
                *finished = true;
                if duration_ms.is_some() {
                    *dur = duration_ms;
                }
            }
            effects.content_changed = true;
            effects.persist_dirty = true;
        }
        DriverEvent::TextDelta { item_id, delta } => {
            let turn = ensure_active_turn(state);
            if let Some(TimelineItem::AssistantText { markdown, .. }) =
                find_item_mut(turn, &item_id)
            {
                markdown.push_str(&delta);
            } else {
                turn.items.push(TimelineItem::AssistantText {
                    id: item_id,
                    markdown: delta,
                    finished: false,
                });
            }
            effects.content_changed = true;
        }
        DriverEvent::TextReplaced {
            item_id,
            markdown,
            finished,
        } => {
            let turn = ensure_active_turn(state);
            if let Some(TimelineItem::AssistantText {
                markdown: md,
                finished: fin,
                ..
            }) = find_item_mut(turn, &item_id)
            {
                if !markdown.is_empty() {
                    *md = markdown;
                }
                *fin = finished;
            } else if !markdown.is_empty() {
                turn.items.push(TimelineItem::AssistantText {
                    id: item_id,
                    markdown,
                    finished,
                });
            }
            effects.content_changed = true;
            if finished {
                effects.persist_dirty = true;
            }
        }
        DriverEvent::ToolStarted {
            item_id,
            name,
            summary,
            input_json,
            file_diff,
        } => {
            let category = classify_tool_category(&name);
            let turn = ensure_active_turn(state);
            if let Some(TimelineItem::ToolCall {
                summary: s,
                input_json: inp,
                file_diff: fd,
                ..
            }) = find_item_mut(turn, &item_id)
            {
                if !summary.is_empty() {
                    *s = summary;
                }
                if !input_json.is_empty() {
                    *inp = input_json;
                }
                if file_diff.is_some() {
                    *fd = file_diff;
                }
            } else {
                turn.items.push(TimelineItem::ToolCall {
                    id: item_id,
                    category,
                    name,
                    summary,
                    input_json,
                    output_text: String::new(),
                    file_diff,
                    status: ToolStatus::Running,
                });
            }
            effects.content_changed = true;
            effects.persist_dirty = true;
        }
        DriverEvent::ToolOutputDelta { item_id, delta } => {
            let turn = ensure_active_turn(state);
            if let Some(TimelineItem::ToolCall { output_text, .. }) =
                find_item_mut(turn, &item_id)
            {
                append_capped(output_text, &delta, MAX_TOOL_OUTPUT_BYTES);
            }
            effects.content_changed = true;
        }
        DriverEvent::ToolCompleted {
            item_id,
            output_text,
            file_diff,
            status,
        } => {
            let turn = ensure_active_turn(state);
            if let Some(TimelineItem::ToolCall {
                output_text: out,
                file_diff: fd,
                status: st,
                ..
            }) = find_item_mut(turn, &item_id)
            {
                if let Some(text) = output_text {
                    if !text.is_empty() {
                        out.clear();
                        append_capped(out, &text, MAX_TOOL_OUTPUT_BYTES);
                    }
                }
                if file_diff.is_some() {
                    *fd = file_diff;
                }
                *st = status;
            }
            effects.content_changed = true;
            effects.persist_dirty = true;
        }
        DriverEvent::PlanUpdated { item_id, steps } => {
            let turn = ensure_active_turn(state);
            if let Some(TimelineItem::Plan { steps: s, .. }) = find_item_mut(turn, &item_id) {
                *s = steps;
            } else {
                turn.items.push(TimelineItem::Plan { id: item_id, steps });
            }
            effects.content_changed = true;
            effects.persist_dirty = true;
        }
        DriverEvent::TurnDiffUpdated { diff } => {
            let turn = ensure_active_turn(state);
            turn.turn_diff = Some(diff);
            effects.content_changed = true;
            effects.persist_dirty = true;
        }
        DriverEvent::InteractionRequested(interaction) => {
            explicit_cause = Some(interaction.attention_cause());
            if let PendingInteraction::ToolApproval {
                tool_use_id: Some(tid),
                ..
            } = &interaction
            {
                if let Some(turn) = state.turns.last_mut() {
                    if let Some(TimelineItem::ToolCall { status, .. }) = find_item_mut(turn, tid) {
                        *status = ToolStatus::WaitingApproval;
                    }
                }
            }
            if !state
                .pending_interactions
                .iter()
                .any(|p| p.request_id() == interaction.request_id())
            {
                state.pending_interactions.push(interaction);
            }
            effects.structural_changed = true;
            effects.content_changed = true;
            effects.persist_dirty = true;
        }
        DriverEvent::InteractionResolved { request_id, denied } => {
            let removed = state
                .pending_interactions
                .iter()
                .position(|p| p.request_id() == request_id)
                .map(|idx| state.pending_interactions.remove(idx));
            if let Some(PendingInteraction::ToolApproval {
                tool_use_id: Some(tid),
                ..
            }) = removed
            {
                if let Some(turn) = state.turns.last_mut() {
                    if let Some(TimelineItem::ToolCall { status, .. }) = find_item_mut(turn, &tid) {
                        *status = if denied {
                            ToolStatus::Denied
                        } else {
                            ToolStatus::Running
                        };
                    }
                }
            }
            effects.structural_changed = true;
            effects.content_changed = true;
            effects.persist_dirty = true;
        }
        DriverEvent::ModeChanged(mode) => {
            state.permission_mode = mode;
            effects.structural_changed = true;
            effects.content_changed = true;
            effects.persist_dirty = true;
        }
        DriverEvent::ModelChanged(model) => {
            state.model = Some(model);
            sync_efforts_from_active_model(state);
            effects.structural_changed = true;
            effects.content_changed = true;
            effects.persist_dirty = true;
        }
        DriverEvent::EffortChanged(effort) => {
            state.reasoning_effort = effort.filter(|s| !s.trim().is_empty());
            effects.structural_changed = true;
            effects.content_changed = true;
            effects.persist_dirty = true;
        }
        DriverEvent::UsageUpdated {
            input_tokens,
            output_tokens,
            cache_read_tokens,
            turn_cost_usd,
            total_cost_usd,
        } => {
            if let Some(v) = input_tokens {
                state.usage.input_tokens = v;
            }
            if let Some(v) = output_tokens {
                state.usage.output_tokens = v;
            }
            if let Some(v) = cache_read_tokens {
                state.usage.cache_read_tokens = v;
            }
            if let Some(v) = total_cost_usd {
                state.usage.total_cost_usd = v;
            } else if let Some(v) = turn_cost_usd {
                state.usage.total_cost_usd += v;
            }
            if let Some(c) = turn_cost_usd {
                if let Some(turn) = state.turns.last_mut() {
                    turn.cost_usd = Some(c);
                }
            }
            effects.content_changed = true;
        }
        DriverEvent::Notice { level, text } => {
            let turn = ensure_active_turn(state);
            let id = format!("notice-{}-{}", turn.seq, turn.items.len());
            turn.items.push(TimelineItem::SystemNotice { id, level, text });
            effects.content_changed = true;
            effects.persist_dirty = true;
        }
        DriverEvent::TurnCompleted {
            outcome,
            error,
            cost_usd,
            now_ms,
        } => {
            state.updated_at_ms = now_ms;
            state.pending_interactions.clear();

            if let Some(turn) = state.turns.last_mut() {
                turn.completed_at_ms = Some(now_ms);
                if cost_usd.is_some() {
                    turn.cost_usd = cost_usd;
                }
                turn.status = match outcome {
                    TurnOutcome::Completed => TurnStatus::Completed,
                    TurnOutcome::Interrupted => TurnStatus::Interrupted,
                    TurnOutcome::Failed => TurnStatus::Failed,
                };
                for item in &mut turn.items {
                    match item {
                        TimelineItem::AssistantText { finished, .. }
                        | TimelineItem::Thinking { finished, .. } => *finished = true,
                        TimelineItem::ToolCall { status, .. }
                            if matches!(*status, ToolStatus::Running | ToolStatus::WaitingApproval) =>
                        {
                            *status = match outcome {
                                TurnOutcome::Completed => ToolStatus::Completed,
                                TurnOutcome::Interrupted => ToolStatus::Denied,
                                TurnOutcome::Failed => ToolStatus::Failed,
                            };
                        }
                        _ => {}
                    }
                }
                if let Some(err) = &error {
                    let level = if err.auth_required {
                        NoticeLevel::AuthRequired
                    } else {
                        NoticeLevel::Error
                    };
                    let id = format!("err-{}-{}", turn.seq, turn.items.len());
                    turn.items.push(TimelineItem::SystemNotice {
                        id,
                        level,
                        text: err.message.clone(),
                    });
                }
            }

            if let Some(c) = cost_usd {
                if c > state.usage.total_cost_usd {
                    state.usage.total_cost_usd = c;
                }
            }

            match outcome {
                TurnOutcome::Completed => {
                    state.status = AgentRunStatus::Idle;
                    state.last_error = None;
                    explicit_cause = Some("Stop");
                    if !state.queued_prompts.is_empty() {
                        effects.flush_queue = true;
                    }
                }
                TurnOutcome::Interrupted => {
                    state.status = AgentRunStatus::Idle;
                    explicit_cause = Some("Interrupt");
                }
                TurnOutcome::Failed => {
                    state.status = if error.as_ref().is_some_and(|e| e.auth_required) {
                        AgentRunStatus::Error
                    } else {
                        AgentRunStatus::Idle
                    };
                    state.last_error = error;
                    explicit_cause = Some("StopFailure");
                }
            }

            effects.structural_changed = true;
            effects.content_changed = true;
            effects.persist_dirty = true;
        }
        DriverEvent::AuthExpired { message } => {
            state.status = AgentRunStatus::Error;
            state.last_error = Some(AgentErrorInfo {
                code: "unauthorized".to_string(),
                message: message.clone(),
                auth_required: true,
            });
            explicit_cause = Some("StopFailure");
            effects.structural_changed = true;
            effects.content_changed = true;
            effects.persist_dirty = true;
        }
        DriverEvent::ProcessExited {
            graceful,
            exit_code,
            stderr_tail,
        } => {
            state.pending_interactions.clear();
            if graceful {
                // 空闲回收或宿主主动关闭 stdin：静默回到 Detached，不丢内容也不报红
                if state.status != AgentRunStatus::Error {
                    state.status = AgentRunStatus::Detached;
                }
            } else {
                state.status = AgentRunStatus::Error;
                let detail = stderr_tail
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| format!(" ({})", s.trim()))
                    .unwrap_or_default();
                let msg = match exit_code {
                    Some(c) => format!("{} 进程异常退出 (exit={c}){detail}", state.driver.label()),
                    None => format!("{} 进程意外终止{detail}", state.driver.label()),
                };
                state.last_error = Some(AgentErrorInfo {
                    code: "process_exited".to_string(),
                    message: msg.clone(),
                    auth_required: false,
                });
                if let Some(turn) = state.turns.last_mut() {
                    if turn.status == TurnStatus::InProgress {
                        turn.status = TurnStatus::Failed;
                    }
                    let id = format!("exit-{}-{}", turn.seq, turn.items.len());
                    turn.items.push(TimelineItem::SystemNotice {
                        id,
                        level: NoticeLevel::Error,
                        text: msg,
                    });
                }
                explicit_cause = Some("StopFailure");
            }
            effects.structural_changed = true;
            effects.content_changed = true;
            effects.persist_dirty = true;
        }
    }

    let new_status = state.status.to_pane_status();
    let new_attention = state.needs_attention();
    if new_status != old_status || new_attention != old_attention || explicit_cause.is_some() {
        effects.status_notice = Some(StatusChangeNotice {
            old_status,
            new_status,
            old_attention,
            new_attention,
            cause: explicit_cause,
        });
    }

    effects
}

/// 按当前选中的模型（或其默认模型）同步 `available_efforts`（适用于 Codex / Claude 按模型声明推理强度的场景）。
fn sync_efforts_from_active_model(state: &mut AgentThreadState) {
    let model_opt = state
        .active_model_option()
        .or_else(|| state.available_models.first());
    let Some(opt) = model_opt else {
        return;
    };
    if opt.supported_efforts.is_empty() {
        return;
    }
    let efforts = opt.supported_efforts.clone();
    let default_effort = opt.default_effort.clone();
    state.available_efforts = efforts;
    if let Some(cur) = state.reasoning_effort.as_deref() {
        if !state
            .available_efforts
            .iter()
            .any(|e| e.id.eq_ignore_ascii_case(cur))
        {
            state.reasoning_effort = default_effort;
        }
    } else if state.reasoning_effort.is_none() {
        state.reasoning_effort = default_effort;
    }
}

fn ensure_active_turn(state: &mut AgentThreadState) -> &mut AgentTurn {
    if state.turns.is_empty() {
        state.turns.push(AgentTurn {
            id: "turn-1".to_string(),
            seq: 1,
            status: TurnStatus::InProgress,
            started_at_ms: state.updated_at_ms,
            completed_at_ms: None,
            items: Vec::new(),
            turn_diff: None,
            cost_usd: None,
        });
    }
    state.turns.last_mut().expect("turns non-empty")
}

fn find_item_mut<'a>(turn: &'a mut AgentTurn, item_id: &str) -> Option<&'a mut TimelineItem> {
    turn.items.iter_mut().rev().find(|it| match it {
        TimelineItem::UserMessage { id, .. }
        | TimelineItem::Thinking { id, .. }
        | TimelineItem::AssistantText { id, .. }
        | TimelineItem::ToolCall { id, .. }
        | TimelineItem::Plan { id, .. }
        | TimelineItem::SystemNotice { id, .. } => id == item_id,
    })
}

fn first_user_title(turns: &[AgentTurn]) -> Option<String> {
    for turn in turns {
        for item in &turn.items {
            if let TimelineItem::UserMessage { text, .. } = item {
                if let Some(t) = derive_auto_title(text) {
                    return Some(t);
                }
            }
        }
    }
    None
}

fn append_capped(buf: &mut String, chunk: &str, max_bytes: usize) {
    if buf.len() >= max_bytes {
        return;
    }
    let remaining = max_bytes - buf.len();
    if chunk.len() <= remaining {
        buf.push_str(chunk);
    } else {
        // 按 UTF-8 字符边界安全截断
        let mut end = remaining;
        while end > 0 && !chunk.is_char_boundary(end) {
            end -= 1;
        }
        buf.push_str(&chunk[..end]);
        buf.push_str("\n…[output truncated]");
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn new_state(driver: AgentDriverKind) -> AgentThreadState {
        AgentThreadState::new(
            AgentSessionId("sess-1".into()),
            "proj-1".into(),
            driver,
            PathBuf::from("/repo"),
            None,
            1000,
        )
    }

    #[test]
    fn turn_lifecycle_emits_stop_and_flushes_queue() {
        let mut st = new_state(AgentDriverKind::ClaudeStream);
        st.queued_prompts.push(ComposerSubmission {
            text: "second prompt".into(),
            attachments: vec![],
            steer: false,
        });

        let e1 = reduce_event(
            &mut st,
            DriverEvent::TurnStarted {
                turn_id: "t1".into(),
                user_submission: Some(ComposerSubmission {
                    text: "修复登录模块里面的 JWT 并发刷新竞态问题并且补充单元测试".into(),
                    attachments: vec![],
                    steer: false,
                }),
                now_ms: 2000,
            },
        );
        assert_eq!(st.status, AgentRunStatus::Working);
        assert!(st.title.ends_with('…'));
        assert!(e1.persist_dirty);

        let e2 = reduce_event(
            &mut st,
            DriverEvent::TextDelta {
                item_id: "msg-1".into(),
                delta: "Hello ".into(),
            },
        );
        assert!(!e2.persist_dirty);
        assert!(e2.content_changed);
        reduce_event(
            &mut st,
            DriverEvent::TextDelta {
                item_id: "msg-1".into(),
                delta: "world".into(),
            },
        );

        let e3 = reduce_event(
            &mut st,
            DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Completed,
                error: None,
                cost_usd: Some(0.05),
                now_ms: 3000,
            },
        );
        assert_eq!(st.status, AgentRunStatus::Idle);
        assert!(e3.flush_queue);
        let notice = e3.status_notice.expect("completion notice");
        assert_eq!(notice.old_status, PaneStatus::AiWorking);
        assert_eq!(notice.new_status, PaneStatus::AiIdle);
        assert_eq!(notice.cause, Some("Stop"));
    }

    #[test]
    fn approval_raises_and_clears_attention_light() {
        let mut st = new_state(AgentDriverKind::CodexAppServer);
        reduce_event(
            &mut st,
            DriverEvent::TurnStarted {
                turn_id: "t1".into(),
                user_submission: None,
                now_ms: 1000,
            },
        );
        reduce_event(
            &mut st,
            DriverEvent::ToolStarted {
                item_id: "tool-1".into(),
                name: "PowerShell".into(),
                summary: "cargo test".into(),
                input_json: "{}".into(),
                file_diff: None,
            },
        );

        let e_req = reduce_event(
            &mut st,
            DriverEvent::InteractionRequested(PendingInteraction::ToolApproval {
                request_id: "req-1".into(),
                tool_use_id: Some("tool-1".into()),
                tool_name: "PowerShell".into(),
                title: "Run cargo test".into(),
                detail: ApprovalDetail::Command {
                    command: "cargo test".into(),
                    cwd: None,
                    reason: None,
                },
                suggestions: vec![],
            }),
        );
        assert!(st.needs_attention());
        assert_eq!(st.status_light(), crate::tree::StatusLight::Attention);
        assert_eq!(
            e_req.status_notice.unwrap().cause,
            Some("PermissionRequest")
        );

        reduce_event(
            &mut st,
            DriverEvent::InteractionResolved {
                request_id: "req-1".into(),
                denied: false,
            },
        );
        assert!(!st.needs_attention());
        assert_eq!(st.status_light(), crate::tree::StatusLight::AiWorking);
    }

    #[test]
    fn interrupted_turn_does_not_flush_queue_and_graceful_exit_stays_detached() {
        let mut st = new_state(AgentDriverKind::ClaudeStream);
        st.queued_prompts.push(ComposerSubmission {
            text: "queued".into(),
            attachments: vec![],
            steer: false,
        });
        reduce_event(
            &mut st,
            DriverEvent::TurnStarted {
                turn_id: "t1".into(),
                user_submission: None,
                now_ms: 1000,
            },
        );
        let e = reduce_event(
            &mut st,
            DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Interrupted,
                error: None,
                cost_usd: None,
                now_ms: 1500,
            },
        );
        assert!(!e.flush_queue);
        assert_eq!(e.status_notice.unwrap().cause, Some("Interrupt"));

        // 模拟 Claude 中断后优雅关闭 stdin 返回 exit_code=1
        reduce_event(
            &mut st,
            DriverEvent::ProcessExited {
                graceful: true,
                exit_code: Some(1),
                stderr_tail: None,
            },
        );
        assert_eq!(st.status, AgentRunStatus::Detached);
        assert!(st.last_error.is_none());
    }

    #[test]
    fn tool_categories_classify_readonly_vs_edit() {
        assert!(classify_tool_category("Read").is_collapsible_readonly());
        assert!(classify_tool_category("Grep").is_collapsible_readonly());
        assert!(!classify_tool_category("Edit").is_collapsible_readonly());
        assert_eq!(classify_tool_category("Write"), ToolCategory::Edit);
        assert_eq!(classify_tool_category("PowerShell"), ToolCategory::Shell);
        assert_eq!(
            classify_tool_category("mcp__ai-memory__memory_query"),
            ToolCategory::Mcp
        );
        assert_eq!(classify_tool_category("edit_file"), ToolCategory::Edit);
    }

    #[test]
    fn model_and_effort_sync_and_config_options_update() {
        let mut st = new_state(AgentDriverKind::CodexAppServer);
        reduce_event(
            &mut st,
            DriverEvent::Initialized {
                cli_session_id: Some("th-1".into()),
                model: Some("gpt-5.6-sol".into()),
                effort: None,
                permission_mode: Some(PermissionMode::Manual),
                models: vec![
                    ModelOption {
                        id: "gpt-5.6-sol".into(),
                        label: "GPT-5.6-Sol".into(),
                        description: None,
                        resolved_id: None,
                        supported_efforts: vec![
                            EffortOption {
                                id: "low".into(),
                                label: "Low".into(),
                                description: None,
                            },
                            EffortOption {
                                id: "ultra".into(),
                                label: "Ultra".into(),
                                description: None,
                            },
                        ],
                        default_effort: Some("low".into()),
                    },
                    ModelOption {
                        id: "gpt-5.2".into(),
                        label: "GPT-5.2".into(),
                        description: None,
                        resolved_id: None,
                        supported_efforts: vec![
                            EffortOption {
                                id: "medium".into(),
                                label: "Medium".into(),
                                description: None,
                            },
                            EffortOption {
                                id: "high".into(),
                                label: "High".into(),
                                description: None,
                            },
                        ],
                        default_effort: Some("medium".into()),
                    },
                ],
                efforts: vec![],
                commands: vec![],
                skills: vec![],
            },
        );
        assert_eq!(st.display_model_label().as_deref(), Some("GPT-5.6-Sol"));
        assert_eq!(st.reasoning_effort.as_deref(), Some("low"));
        assert_eq!(st.available_efforts.len(), 2);

        // 切到 ultra 后再切到不支持 ultra 的 gpt-5.2，自动回落到 gpt-5.2 默认 medium
        reduce_event(&mut st, DriverEvent::EffortChanged(Some("ultra".into())));
        assert_eq!(st.display_effort_label().as_deref(), Some("Ultra"));
        reduce_event(&mut st, DriverEvent::ModelChanged("gpt-5.2".into()));
        assert_eq!(st.reasoning_effort.as_deref(), Some("medium"));
        assert_eq!(st.display_effort_label().as_deref(), Some("Medium"));

        // ACP 动态 configOptions 切到无 thought_level 的模型时应清空 available_efforts 与 reasoning_effort
        let mut agy = new_state(AgentDriverKind::AgyAcp);
        reduce_event(
            &mut agy,
            DriverEvent::ConfigOptionsUpdated {
                model: Some("gemini-4-hydrogen".into()),
                effort: Some("high".into()),
                models: Some(vec![ModelOption {
                    id: "gemini-4-hydrogen".into(),
                    label: "Gemini 4 Hydrogen".into(),
                    ..Default::default()
                }]),
                efforts: Some(vec![EffortOption {
                    id: "high".into(),
                    label: "High".into(),
                    description: None,
                }]),
                permission_mode: Some(PermissionMode::AcceptEdits),
            },
        );
        assert_eq!(agy.display_model_label().as_deref(), Some("Gemini 4 Hydrogen"));
        assert_eq!(agy.display_effort_label().as_deref(), Some("High"));
        assert_eq!(agy.permission_mode, PermissionMode::AcceptEdits);

        reduce_event(
            &mut agy,
            DriverEvent::ConfigOptionsUpdated {
                model: Some("gemini-pro-orchestrator-neon".into()),
                effort: None,
                models: None,
                efforts: Some(vec![]),
                permission_mode: None,
            },
        );
        assert!(agy.available_efforts.is_empty());
        assert!(agy.reasoning_effort.is_none());
    }
}
