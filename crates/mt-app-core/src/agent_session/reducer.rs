//! GUI Agent Session 纯事件归并状态机（`reduce_event`）。
//!
//! 将各协议驱动发射的 [`DriverEvent`] 确定性地折算到 [`AgentThreadState`]，
//! 并返回宿主需要兑现的离散副作用（状态灯与提醒转换、刷新下一条排队消息、写盘快照等）。

use unicode_segmentation::UnicodeSegmentation;

use crate::tree::PaneStatus;

use super::context_usage::{ContextUsageKind, ContextUsageUpdate, models_effectively_equal};
use super::fork::is_context_clear_command;
use super::image_refs::{local_image_count, strip_sent_image_prompt_markers};
use super::model::*;
use super::thread_goal::{
    ThreadGoal, ThreadGoalStatus, goal_check_summary_text, parse_claude_goal_check,
};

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

/// 单次归约产生的精确增量持久化标记，供持久化写线程按条目/回合落盘并合并。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PersistDelta {
    /// 线程元数据行有变更（标题 / 模型 / 推理强度 / 权限模式 / CLI 会话 ID / 用量 / 更新时间）。
    pub thread_meta: bool,
    /// 需要 upsert 元数据的回合 `seq` 集合。
    pub dirty_turns: Vec<u64>,
    /// 需要 upsert 的原子条目 `(turn_seq, item_idx)` 集合。
    pub dirty_items: Vec<(u64, usize)>,
    /// 需要整表替换回合与条目（例如 `HistoryLoaded` / Rewind 截断）。
    pub replace_all_turns: bool,
    /// 必须立即刷盘，不得等待 300ms 合并窗口（回合结束 / 审批 / 进程退出 / 认证失效）。
    pub flush_immediately: bool,
}

impl PersistDelta {
    pub fn is_empty(&self) -> bool {
        !self.thread_meta
            && self.dirty_turns.is_empty()
            && self.dirty_items.is_empty()
            && !self.replace_all_turns
    }

    pub fn mark_turn(&mut self, seq: u64) {
        if !self.dirty_turns.contains(&seq) {
            self.dirty_turns.push(seq);
        }
    }

    pub fn mark_item(&mut self, seq: u64, idx: usize) {
        let key = (seq, idx);
        if !self.dirty_items.contains(&key) {
            self.dirty_items.push(key);
        }
    }

    pub fn merge_from(&mut self, other: Self) {
        self.thread_meta |= other.thread_meta;
        self.replace_all_turns |= other.replace_all_turns;
        self.flush_immediately |= other.flush_immediately;
        for seq in other.dirty_turns {
            self.mark_turn(seq);
        }
        for (seq, idx) in other.dirty_items {
            self.mark_item(seq, idx);
        }
    }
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
    /// 精确的增量写盘范围（P0-2：避免单次工具事件重写全部历史回合）。
    pub persist_delta: PersistDelta,
    /// 回合结束后宿主可从 `queued_prompts` 弹出下一条发送。
    pub flush_queue: bool,
    /// 若状态或 attention 发生变化，交给 `DoneTracker` / `AlertHub` 处理。
    pub status_notice: Option<StatusChangeNotice>,
}

/// 将积压队列中连续且针对同一 `item_id` 的流式 delta 合并为单条事件，
/// 减少高频流式输出时的写锁竞争与重复扫描（P0-5）。
pub fn coalesce_driver_events(events: Vec<DriverEvent>) -> Vec<DriverEvent> {
    let mut out: Vec<DriverEvent> = Vec::with_capacity(events.len());
    for ev in events {
        match (out.last_mut(), ev) {
            (
                Some(DriverEvent::TextDelta {
                    item_id: prev_id,
                    delta: prev_delta,
                }),
                DriverEvent::TextDelta { item_id, delta },
            ) if *prev_id == item_id => {
                prev_delta.push_str(&delta);
            }
            (
                Some(DriverEvent::ThinkingDelta {
                    item_id: prev_id,
                    delta: prev_delta,
                }),
                DriverEvent::ThinkingDelta { item_id, delta },
            ) if *prev_id == item_id => {
                prev_delta.push_str(&delta);
            }
            (
                Some(DriverEvent::ToolOutputDelta {
                    item_id: prev_id,
                    delta: prev_delta,
                }),
                DriverEvent::ToolOutputDelta { item_id, delta },
            ) if *prev_id == item_id => {
                prev_delta.push_str(&delta);
            }
            (_, ev) => out.push(ev),
        }
    }
    out
}

/// 在单次写锁内批量合并并归约一批 `DriverEvent`，聚合副作用与精确脏集。
pub fn reduce_events_batch(
    state: &mut AgentThreadState,
    events: Vec<DriverEvent>,
) -> ReduceEffects {
    let coalesced = coalesce_driver_events(events);
    if coalesced.is_empty() {
        return ReduceEffects::default();
    }
    let old_status = state.status.to_pane_status();
    let old_attention = state.needs_attention();
    let mut combined = ReduceEffects::default();
    let mut last_cause: Option<&'static str> = None;

    for ev in coalesced {
        let eff = reduce_event(state, ev);
        combined.structural_changed |= eff.structural_changed;
        combined.content_changed |= eff.content_changed;
        combined.persist_dirty |= eff.persist_dirty;
        combined.persist_delta.merge_from(eff.persist_delta);
        combined.flush_queue |= eff.flush_queue;
        if let Some(notice) = eff.status_notice
            && notice.cause.is_some()
        {
            last_cause = notice.cause;
        }
    }

    let new_status = state.status.to_pane_status();
    let new_attention = state.needs_attention();
    // GUI 会话是结构化协议，只有明确的 `"Stop"`（`TurnOutcome::Completed`）才算回合完成；
    // 其它 `AiWorking -> AiIdle` 下降沿绝不以 `cause == None` 出去，避免落进
    // `DoneTracker::is_completion` 为终端无 hook 降级路径保留的 `None` 口子。
    let cause = if last_cause.is_none()
        && old_status == PaneStatus::AiWorking
        && new_status == PaneStatus::AiIdle
    {
        Some("Quiet")
    } else {
        last_cause
    };
    if new_status != old_status || new_attention != old_attention || cause.is_some() {
        combined.status_notice = Some(StatusChangeNotice {
            old_status,
            new_status,
            old_attention,
            new_attention,
            cause,
        });
    }
    combined
}

/// 根据工具名归一工具大类，供 UI 图标、动词三态、摘要句与内联 Diff 使用（D1）。
pub fn classify_tool_category(tool_name: &str) -> ToolCategory {
    let lower = tool_name.trim().to_ascii_lowercase();
    if lower.starts_with("mcp__") || lower.contains("mcp") {
        return ToolCategory::Mcp;
    }
    match lower.as_str() {
        "read" | "read_file" | "view_file" | "view_file_outline" | "view_code_item"
        | "notebookread" | "read_resource" | "list_resources" | "view_image" | "imageview" => {
            ToolCategory::Read
        }
        "list_dir" | "list_files" | "ls" => ToolCategory::ListFiles,
        // orca `CATEGORY_BY_ROW_WORD`：Glob / find_by_name 归「搜索」，不归「列目录」；
        // pi 的内置工具是 read / bash / edit / write / grep / find / ls
        "grep" | "glob" | "find" | "find_by_name" | "search" | "grep_search" | "toolsearch" => {
            ToolCategory::Search
        }
        "webfetch" | "web_fetch" | "websearch" | "web_search" | "search_web" | "fetch_url"
        | "read_url_content" => ToolCategory::Web,
        "edit"
        | "edit_file"
        | "write"
        | "write_file"
        | "replace_file_content"
        | "multi_replace_file_content"
        | "multi_edit"
        | "notebookedit"
        | "filechange"
        | "apply_patch" => ToolCategory::Edit,
        "bash" | "powershell" | "shell" | "commandexecution" | "run_command" => ToolCategory::Shell,
        "task" | "agent" | "subagent" | "collabagenttoolcall" | "invoke_subagent" => {
            ToolCategory::Subagent
        }
        // Claude Code 2.1.3xx 起用 TaskCreate / TaskUpdate 一条条维护任务清单，取代 TodoWrite
        "todowrite" | "todo_write" | "update_plan" | "taskcreate" | "taskupdate" => {
            ToolCategory::Todo
        }
        _ => ToolCategory::Other,
    }
}

/// 按字素安全截断字符串作为默认会话标题（剥掉换行与首尾空白）。
pub fn derive_auto_title(text: &str) -> Option<String> {
    let first_line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let mut out = String::new();
    let mut truncated = false;
    for (count, g) in first_line.graphemes(true).enumerate() {
        if count >= AUTO_TITLE_MAX_GRAPHEMES {
            truncated = true;
            break;
        }
        out.push_str(g);
    }
    if truncated {
        out.push('…');
    }
    Some(out)
}

/// 用户消息生成的默认标题：先去掉这次发送写进去的 `[Image #k]`——标题说的是问了什么，标记只是
/// 图片的位置（orca `structured-agent-session-first-prompt.ts`）。
fn auto_title_of(text: &str, attachments: &[MessageAttachment]) -> Option<String> {
    derive_auto_title(&strip_sent_image_prompt_markers(
        text,
        local_image_count(attachments),
    ))
}

/// 将一条 `DriverEvent` 归并进 `state`。
pub fn reduce_event(state: &mut AgentThreadState, event: DriverEvent) -> ReduceEffects {
    let old_status = state.status.to_pane_status();
    let old_attention = state.needs_attention();
    let mut effects = ReduceEffects::default();
    let mut explicit_cause: Option<&'static str> = None;

    if matches!(
        event,
        DriverEvent::ThinkingDelta { .. }
            | DriverEvent::TextDelta { .. }
            | DriverEvent::ToolStarted { .. }
    ) {
        note_stream_resumed(state, &mut effects);
    }

    match event {
        DriverEvent::Connecting => {
            state.status = AgentRunStatus::Connecting;
            state.last_error = None;
            effects.structural_changed = true;
        }
        DriverEvent::ConnectFailed { message } => {
            // 连不上就别再挂着「连接中」：此前没有任何事件把它收回来，新建会话后台握手失败后
            // 一直转圈、发的消息一直排着（B9 E2E）。乐观回合不在这里收（发消息那条路随后
            // 另有 `TurnCompleted` 把它收成投递失败）
            if matches!(
                state.status,
                AgentRunStatus::Connecting | AgentRunStatus::Stopping
            ) {
                clear_transient_activity(state);
                state.status = AgentRunStatus::Error;
                state.last_error = Some(AgentErrorInfo {
                    code: CONNECT_FAILED_CODE.to_string(),
                    message,
                    auth_required: false,
                });
                // 连接中排进队的消息一条也没发出去：停住等用户处理（与回合失败同口径），
                // 不在之后某次连上时悄悄发走
                if !state.queued_prompts.is_empty() {
                    state.queue_paused = true;
                }
                effects.structural_changed = true;
                effects.content_changed = true;
                effects.persist_delta.thread_meta = true;
            }
        }
        DriverEvent::Stopping => {
            if matches!(
                state.status,
                AgentRunStatus::Working | AgentRunStatus::Connecting
            ) {
                state.status = AgentRunStatus::Stopping;
                effects.structural_changed = true;
                effects.content_changed = true;
            }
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
                adopt_cli_session_id(state, sid);
            }
            if let Some(m) = model.filter(|s| !s.is_empty()) {
                if let Some(prev) = state.model.as_deref()
                    && !models_effectively_equal(prev, &m)
                {
                    state.usage.clear_context(true);
                }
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
                let was_connecting = state.status == AgentRunStatus::Connecting;
                let has_in_progress = state
                    .turns
                    .last()
                    .is_some_and(|t| t.status == TurnStatus::InProgress);
                state.status = if has_in_progress {
                    AgentRunStatus::Working
                } else {
                    AgentRunStatus::Idle
                };
                // 握手收尾（Connecting → Idle）只是连上了，并不是回合完成：显式标非 Stop 成因，
                // 避免 `DoneTracker::is_completion` 把 `cause == None` 误判成完成下降沿。
                if was_connecting && state.status == AgentRunStatus::Idle {
                    explicit_cause = Some("Initialized");
                }
                // 连接中发的消息进了队（新建 / 分叉会话后台握手期间，状态是「连接中」）：连上了就发，
                // 不必等一个永远不会来的回合结束（B5 E2E：agy 分叉后的首条消息一直停在「排队中」）。
                // 重启还原的队列是暂停的，不在这里自动发
                if state.status == AgentRunStatus::Idle
                    && !state.queue_paused
                    && !state.queued_prompts.is_empty()
                {
                    effects.flush_queue = true;
                }
            }
            state.last_error = None;
            effects.structural_changed = true;
            effects.content_changed = true;
            effects.persist_delta.thread_meta = true;
        }
        DriverEvent::ConfigOptionsUpdated {
            model,
            effort,
            models,
            efforts,
            permission_mode,
        } => {
            if let Some(m) = model.filter(|s| !s.is_empty()) {
                if let Some(prev) = state.model.as_deref()
                    && !models_effectively_equal(prev, &m)
                {
                    state.usage.clear_context(true);
                }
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
            effects.persist_delta.thread_meta = true;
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
        DriverEvent::WorkingDirectoryChanged { cwd } => {
            if !cwd.as_os_str().is_empty() && !same_dir(&state.cwd, &cwd) {
                state.cwd = cwd;
                // 分支跟着目录变了，界面按新目录重新探
                state.worktree_branch = None;
                effects.structural_changed = true;
                effects.persist_delta.thread_meta = true;
            }
        }
        DriverEvent::HistoryLoaded {
            cli_session_id,
            turns,
        } => {
            adopt_cli_session_id(state, cli_session_id);
            if !turns.is_empty() {
                let pending_optimistic = state
                    .turns
                    .last()
                    .filter(|t| {
                        t.status == TurnStatus::InProgress && t.id.starts_with("optimistic-")
                    })
                    .cloned();
                let historical_len = state
                    .turns
                    .len()
                    .saturating_sub(usize::from(pending_optimistic.is_some()));
                if should_adopt_driver_history(state, historical_len, turns.len()) {
                    state.turns = turns;
                    if let Some(mut opt) = pending_optimistic {
                        opt.seq = state.turns.last().map(|t| t.seq + 1).unwrap_or(1);
                        state.turns.push(opt);
                    }
                    effects.persist_delta.replace_all_turns = true;
                }
                if !state.custom_title
                    && let Some(title) = first_user_title(&state.turns)
                {
                    state.title = title;
                }
            }
            effects.structural_changed = true;
            effects.content_changed = true;
            effects.persist_delta.thread_meta = true;
            effects.persist_delta.flush_immediately = true;
        }
        DriverEvent::TurnAnchor { anchor } => {
            if let Some(last) = state.turns.last_mut()
                && last.cli_anchor.as_deref() != Some(anchor.as_str())
            {
                last.cli_anchor = Some(anchor);
                effects.persist_delta.mark_turn(last.seq);
            }
        }
        DriverEvent::TurnStarted {
            turn_id,
            user_submission,
            now_ms,
        } => {
            // 用户发出了一条消息：之前的异步提问就算答过了（orca 送达的人类消息清掉待答提问）
            if user_submission.is_some() {
                state.async_questions.clear();
            }
            // 新回合开始：上一回合猜的下一句作废（orca `ClaudeOpenTurn.open` / Codex `turn/started`）
            state.prompt_suggestion = None;
            let is_optimistic = turn_id.starts_with("optimistic-");
            let was_cold = matches!(
                state.status,
                AgentRunStatus::Detached | AgentRunStatus::Connecting | AgentRunStatus::Error
            );
            state.status = if is_optimistic && was_cold {
                AgentRunStatus::Connecting
            } else {
                AgentRunStatus::Working
            };
            state.last_error = None;
            state.updated_at_ms = now_ms;
            // 名册里上一回合已结束的后台任务到此为止（还在跑的留着）
            state.background_tasks.retain(|t| t.state.is_running());

            // 若当前最后一个回合就是同一个 InProgress 回合（例如宿主乐观追加后服务端再回推），复用它
            let reuse_last = state.turns.last().is_some_and(|t| {
                t.status == TurnStatus::InProgress
                    && (t.id == turn_id || t.id.starts_with("optimistic-"))
            });

            let clears_claude_context = state.driver == AgentDriverKind::ClaudeStream
                && user_submission
                    .as_ref()
                    .is_some_and(|sub| is_context_clear_command(&sub.text));
            if clears_claude_context {
                state.usage.clear_context(false);
                effects.persist_delta.thread_meta = true;
            }

            if reuse_last {
                if let Some(last) = state.turns.last_mut() {
                    let seq = last.seq;
                    last.id = turn_id;
                    effects.persist_delta.mark_turn(seq);
                    if let Some(sub) = user_submission {
                        let has_user = last
                            .items
                            .iter()
                            .any(|it| matches!(it, TimelineItem::UserMessage { .. }));
                        if !has_user {
                            if !state.custom_title
                                && let Some(t) = auto_title_of(&sub.text, &sub.attachments)
                            {
                                state.title = t;
                            }
                            last.items.insert(
                                0,
                                TimelineItem::UserMessage {
                                    id: format!("user-{seq}"),
                                    text: sub.text,
                                    attachments: sub.attachments,
                                    reply_to: sub.reply_to,
                                },
                            );
                            for idx in 0..last.items.len() {
                                effects.persist_delta.mark_item(seq, idx);
                            }
                        }
                    }
                }
            } else {
                let seq = state.turns.last().map(|t| t.seq + 1).unwrap_or(1);
                let mut items = Vec::new();
                if let Some(sub) = user_submission {
                    // 只挂着通知的回合（后台握手失败的「连接失败」）不算问过：首条消息照样起标题
                    if !state.custom_title
                        && !has_user_message(&state.turns)
                        && let Some(t) = auto_title_of(&sub.text, &sub.attachments)
                    {
                        state.title = t;
                    }
                    items.push(TimelineItem::UserMessage {
                        id: format!("user-{seq}"),
                        text: sub.text,
                        attachments: sub.attachments,
                        reply_to: sub.reply_to,
                    });
                }
                let has_user = !items.is_empty();
                state.turns.push(AgentTurn {
                    id: turn_id,
                    seq,
                    status: TurnStatus::InProgress,
                    started_at_ms: now_ms,
                    completed_at_ms: None,
                    items,
                    turn_diff: None,
                    cost_usd: None,
                    cli_anchor: None,
                });
                effects.persist_delta.mark_turn(seq);
                if has_user {
                    effects.persist_delta.mark_item(seq, 0);
                }
            }
            effects.structural_changed = true;
            effects.content_changed = true;
            effects.persist_delta.thread_meta = true;
        }
        DriverEvent::ThinkingDelta { item_id, delta } => {
            apply_thinking_delta(state, item_id, delta, None, &mut effects);
        }
        DriverEvent::SubagentContent {
            parent_tool_use_id,
            event,
        } => match *event {
            DriverEvent::ThinkingDelta { item_id, delta } => {
                apply_thinking_delta(
                    state,
                    item_id,
                    delta,
                    Some(parent_tool_use_id),
                    &mut effects,
                );
            }
            DriverEvent::TextDelta { item_id, delta } => {
                apply_text_delta(
                    state,
                    item_id,
                    delta,
                    Some(parent_tool_use_id),
                    &mut effects,
                );
            }
            DriverEvent::TextReplaced {
                item_id,
                markdown,
                finished,
            } => {
                apply_text_replaced(
                    state,
                    item_id,
                    markdown,
                    finished,
                    Some(parent_tool_use_id),
                    &mut effects,
                );
            }
            // ThinkingFinished 等按 id 找已有条目，归属不影响结果
            other => return reduce_event(state, other),
        },
        DriverEvent::ThinkingTokens {
            item_id,
            estimated_tokens,
        } => {
            let (turn, created) = ensure_active_turn(state);
            if let Some((
                _,
                TimelineItem::Thinking {
                    estimated_tokens: tok,
                    ..
                },
            )) = find_item_mut(turn, &item_id)
            {
                *tok = Some(estimated_tokens);
            } else {
                turn.items.push(TimelineItem::Thinking {
                    id: item_id,
                    text: String::new(),
                    estimated_tokens: Some(estimated_tokens),
                    duration_ms: None,
                    finished: false,
                    parent_tool_use_id: None,
                });
            }
            if created {
                effects.persist_delta.mark_turn(turn.seq);
            }
            effects.content_changed = true;
        }
        DriverEvent::ThinkingFinished {
            item_id,
            duration_ms,
        } => {
            let (turn, created) = ensure_active_turn(state);
            let seq = turn.seq;
            if created {
                effects.persist_delta.mark_turn(seq);
            }
            if let Some((
                idx,
                TimelineItem::Thinking {
                    duration_ms: dur,
                    finished,
                    ..
                },
            )) = find_item_mut(turn, &item_id)
            {
                *finished = true;
                if duration_ms.is_some() {
                    *dur = duration_ms;
                }
                effects.persist_delta.mark_item(seq, idx);
            }
            effects.content_changed = true;
        }
        DriverEvent::TextDelta { item_id, delta } => {
            apply_text_delta(state, item_id, delta, None, &mut effects);
        }
        DriverEvent::TextReplaced {
            item_id,
            markdown,
            finished,
        } => {
            apply_text_replaced(state, item_id, markdown, finished, None, &mut effects);
        }
        DriverEvent::ToolStarted {
            item_id,
            name,
            summary,
            input_json,
            file_diff,
            started_at_ms,
            parent_tool_use_id,
        } => {
            let category = classify_tool_category(&name);
            let (turn, created) = ensure_active_turn(state);
            let seq = turn.seq;
            if created {
                effects.persist_delta.mark_turn(seq);
            }
            let idx = if let Some((
                idx,
                TimelineItem::ToolCall {
                    summary: s,
                    input_json: inp,
                    file_diff: fd,
                    started_at_ms: started,
                    parent_tool_use_id: parent,
                    ..
                },
            )) = find_item_mut(turn, &item_id)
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
                if started.is_none() && started_at_ms.is_some() {
                    *started = started_at_ms;
                }
                if parent.is_none() && parent_tool_use_id.is_some() {
                    *parent = parent_tool_use_id;
                }
                idx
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
                    exit_code: None,
                    duration_ms: None,
                    started_at_ms,
                    parent_tool_use_id,
                    meta: Default::default(),
                });
                turn.items.len() - 1
            };
            effects.content_changed = true;
            effects.persist_delta.mark_item(seq, idx);
        }
        DriverEvent::ToolOutputDelta { item_id, delta } => {
            let (turn, created) = ensure_active_turn(state);
            if let Some((_, TimelineItem::ToolCall { output_text, .. })) =
                find_item_mut(turn, &item_id)
            {
                append_capped(output_text, &delta, MAX_TOOL_OUTPUT_BYTES);
            }
            if created {
                effects.persist_delta.mark_turn(turn.seq);
            }
            effects.content_changed = true;
        }
        DriverEvent::ToolCompleted {
            item_id,
            output_text,
            file_diff,
            status,
            exit_code,
            duration_ms,
        } => {
            let (turn, created) = ensure_active_turn(state);
            if created {
                let seq = turn.seq;
                effects.persist_delta.mark_turn(seq);
            }
            // 一般落在最后一个回合；后台子代理的收尾可能晚到几个回合之后，所以往前找
            let found = state.turns.iter_mut().rev().find_map(|turn| {
                let seq = turn.seq;
                find_item_mut(turn, &item_id).map(|(idx, item)| (seq, idx, item))
            });
            if let Some((
                seq,
                idx,
                TimelineItem::ToolCall {
                    output_text: out,
                    file_diff: fd,
                    status: st,
                    exit_code: ec,
                    duration_ms: dur,
                    ..
                },
            )) = found
            {
                if let Some(text) = output_text
                    && !text.is_empty()
                {
                    out.clear();
                    append_capped(out, &text, MAX_TOOL_OUTPUT_BYTES);
                }
                if file_diff.is_some() {
                    *fd = file_diff;
                }
                if exit_code.is_some() {
                    *ec = exit_code;
                }
                if duration_ms.is_some() {
                    *dur = duration_ms;
                }
                // 用户拒绝后驱动再回报的 failed / cancelled 只是拒绝的后果：仍记「被拒」，
                // 不让它变成失败或中断
                let keep_denied = *st == ToolStatus::Denied
                    && matches!(status, ToolStatus::Failed | ToolStatus::Interrupted);
                if !keep_denied {
                    *st = status;
                }
                effects.persist_delta.mark_item(seq, idx);
            }
            effects.content_changed = true;
        }
        DriverEvent::ToolMetaUpdated { item_id, meta } => {
            // 补报可能晚于回合收尾（子代理结果随 tool_result 到达），所以从最后一个回合往前找
            let found = state.turns.iter_mut().rev().find_map(|turn| {
                let seq = turn.seq;
                find_item_mut(turn, &item_id).and_then(|(idx, item)| match item {
                    TimelineItem::ToolCall { meta: m, .. } => {
                        m.merge(meta.clone());
                        Some((seq, idx))
                    }
                    _ => None,
                })
            });
            if let Some((seq, idx)) = found {
                effects.persist_delta.mark_item(seq, idx);
                effects.content_changed = true;
            }
        }
        DriverEvent::BackgroundTaskUpdated(task) => {
            // 只活在进程里：不落盘，只通知视图重画名册
            if super::background_tasks::upsert_background_task(&mut state.background_tasks, task) {
                effects.content_changed = true;
            }
        }
        DriverEvent::PlanUpdated { item_id, steps } => {
            let (turn, created) = ensure_active_turn(state);
            let seq = turn.seq;
            if created {
                effects.persist_delta.mark_turn(seq);
            }
            let prev_from_turn = turn.items.iter().rev().find_map(|it| match it {
                TimelineItem::Plan { steps: s, .. } if !s.is_empty() => Some(s.clone()),
                _ => None,
            });
            let idx = if let Some((
                idx,
                TimelineItem::Plan {
                    steps: s,
                    prev_steps,
                    ..
                },
            )) = find_item_mut(turn, &item_id)
            {
                if *s != steps {
                    *prev_steps = std::mem::replace(s, steps);
                }
                idx
            } else {
                turn.items.push(TimelineItem::Plan {
                    id: item_id,
                    steps,
                    prev_steps: prev_from_turn.unwrap_or_default(),
                });
                turn.items.len() - 1
            };
            effects.content_changed = true;
            effects.persist_delta.mark_item(seq, idx);
        }
        DriverEvent::TurnDiffUpdated { turn_seq, diff } => {
            let turn = match turn_seq {
                Some(seq) => state.turns.iter_mut().find(|t| t.seq == seq),
                None => Some(ensure_active_turn(state).0),
            };
            // 指名的回合已经不在了（拍照期间被「回到此处」截掉）：丢弃，不能挂到别的回合上
            if let Some(turn) = turn {
                let seq = turn.seq;
                turn.turn_diff = Some(diff);
                effects.content_changed = true;
                effects.persist_delta.mark_turn(seq);
            }
        }
        DriverEvent::InteractionRequested(mut interaction) => {
            explicit_cause = Some(interaction.attention_cause());
            if let PendingInteraction::PlanApproval {
                ref mut restore_mode,
                ..
            } = interaction
                && restore_mode.is_none()
            {
                *restore_mode = state.pre_plan_mode.or(Some(PermissionMode::Manual));
            }
            if let PendingInteraction::ToolApproval {
                tool_use_id: Some(tid),
                ..
            } = &interaction
                && let Some(turn) = state.turns.last_mut()
            {
                let seq = turn.seq;
                if let Some((idx, TimelineItem::ToolCall { status, .. })) = find_item_mut(turn, tid)
                {
                    *status = ToolStatus::WaitingApproval;
                    effects.persist_delta.mark_item(seq, idx);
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
            effects.persist_delta.thread_meta = true;
            effects.persist_delta.flush_immediately = true;
        }
        DriverEvent::InteractionResolved {
            request_id,
            denied,
            summary_text,
            record,
        } => {
            let removed = state
                .pending_interactions
                .iter()
                .position(|p| p.request_id() == request_id)
                .map(|idx| state.pending_interactions.remove(idx));
            if let Some(PendingInteraction::ToolApproval {
                tool_use_id: Some(tid),
                ..
            }) = &removed
                && let Some(turn) = state.turns.last_mut()
            {
                let seq = turn.seq;
                if let Some((idx, TimelineItem::ToolCall { status, .. })) = find_item_mut(turn, tid)
                {
                    *status = if denied {
                        ToolStatus::Denied
                    } else {
                        ToolStatus::Running
                    };
                    effects.persist_delta.mark_item(seq, idx);
                }
            }
            // §5.4：审批答完后在时间线留一条轻量的决策记录（结构化 `record` 供 orca 记录行 /
            // 回执渲染；`text` 是旧版本兜底的那句英文）
            let fallback_text = summary_text.filter(|s| !s.trim().is_empty());
            if (fallback_text.is_some() || record.is_some())
                && let Some(turn) = state.turns.last_mut()
            {
                let seq = turn.seq;
                let id = format!("approval-log-{seq}-{}", turn.items.len());
                turn.items.push(TimelineItem::SystemNotice {
                    id,
                    level: if denied {
                        NoticeLevel::Warning
                    } else {
                        NoticeLevel::Info
                    },
                    text: fallback_text.unwrap_or_default(),
                    notice_kind: NoticeKind::ApprovalDecision,
                    details: None,
                    action: None,
                    record,
                });
                effects.persist_delta.mark_item(seq, turn.items.len() - 1);
            }
            effects.structural_changed = true;
            effects.content_changed = true;
            effects.persist_delta.thread_meta = true;
            effects.persist_delta.flush_immediately = true;
        }
        DriverEvent::ModeChanged(mode) => {
            if mode == PermissionMode::Plan && state.permission_mode != PermissionMode::Plan {
                state.pre_plan_mode = Some(state.permission_mode);
            } else if mode != PermissionMode::Plan {
                state.pre_plan_mode = None;
            }
            state.permission_mode = mode;
            effects.structural_changed = true;
            effects.content_changed = true;
            effects.persist_delta.thread_meta = true;
        }
        DriverEvent::PlanBaseModeChanged(mode) => {
            if state.permission_mode == PermissionMode::Plan && mode != PermissionMode::Plan {
                state.pre_plan_mode = Some(mode);
                effects.structural_changed = true;
                effects.content_changed = true;
                effects.persist_delta.thread_meta = true;
            }
        }
        DriverEvent::PermissionFallbackSettled { text } => {
            // 还是警告的都改（已经说明过的不动）
            for turn in &mut state.turns {
                let seq = turn.seq;
                for (idx, item) in turn.items.iter_mut().enumerate() {
                    if let TimelineItem::SystemNotice {
                        notice_kind: NoticeKind::PermissionFallback,
                        level,
                        text: notice_text,
                        ..
                    } = item
                        && *level == NoticeLevel::Warning
                    {
                        *level = NoticeLevel::Info;
                        *notice_text = text.clone();
                        effects.persist_delta.mark_item(seq, idx);
                        effects.content_changed = true;
                    }
                }
            }
        }
        DriverEvent::ModelChanged(model) => {
            if let Some(prev) = state.model.as_deref()
                && !models_effectively_equal(prev, &model)
            {
                state.usage.clear_context(true);
            }
            state.model = Some(model);
            sync_efforts_from_active_model(state);
            effects.structural_changed = true;
            effects.content_changed = true;
            effects.persist_delta.thread_meta = true;
        }
        DriverEvent::EffortChanged(effort) => {
            state.reasoning_effort = effort.filter(|s| !s.trim().is_empty());
            effects.structural_changed = true;
            effects.content_changed = true;
            effects.persist_delta.thread_meta = true;
        }
        DriverEvent::UsageUpdated {
            input_tokens,
            output_tokens,
            cache_read_tokens,
            turn_cost_usd,
            total_cost_usd,
            context_used_tokens,
            context_window_tokens,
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
            if let Some(v) = context_used_tokens.filter(|&n| n > 0) {
                state.usage.context_used_tokens = Some(v);
                state.usage.context_usage_kind = Some(ContextUsageKind::Estimate);
                state.usage.context_percentage = None;
                state.usage.context_categories.clear();
            }
            if let Some(win) = context_window_tokens.filter(|&n| n > 0) {
                if state.usage.context_window_tokens != Some(win) {
                    state.usage.context_percentage = None;
                }
                state.usage.context_window_tokens = Some(win);
            }
            if let Some(v) = total_cost_usd {
                state.usage.total_cost_usd = v;
            } else if let Some(v) = turn_cost_usd {
                state.usage.total_cost_usd += v;
            }
            if let Some(c) = turn_cost_usd
                && let Some(turn) = state.turns.last_mut()
            {
                turn.cost_usd = Some(c);
            }
            effects.content_changed = true;
            effects.persist_delta.thread_meta = true;
        }
        DriverEvent::ContextUsageUpdated(update) => {
            match update {
                ContextUsageUpdate::Report {
                    used_tokens,
                    window_tokens,
                    percentage,
                    categories,
                    auto_compact_at,
                } => {
                    if window_tokens > 0 {
                        state.usage.context_used_tokens = Some(used_tokens);
                        state.usage.context_window_tokens = Some(window_tokens);
                        state.usage.context_usage_kind = Some(ContextUsageKind::Report);
                        state.usage.context_percentage = percentage;
                        state.usage.context_categories = categories;
                        state.usage.context_auto_compact_at = auto_compact_at;
                    } else {
                        state.usage.clear_context(true);
                    }
                }
                ContextUsageUpdate::Estimate {
                    used_tokens,
                    window_tokens,
                } => {
                    if used_tokens > 0 {
                        state.usage.context_used_tokens = Some(used_tokens);
                        state.usage.context_usage_kind = Some(ContextUsageKind::Estimate);
                        state.usage.context_percentage = None;
                        state.usage.context_categories.clear();
                    }
                    if let Some(win) = window_tokens.filter(|&n| n > 0) {
                        state.usage.context_window_tokens = Some(win);
                    }
                }
                ContextUsageUpdate::WindowOnly { window_tokens } => {
                    if window_tokens > 0 {
                        if state.usage.context_window_tokens != Some(window_tokens) {
                            state.usage.context_percentage = None;
                        }
                        state.usage.context_window_tokens = Some(window_tokens);
                    }
                }
                ContextUsageUpdate::Percentage { percentage } => {
                    state.usage.context_used_tokens = None;
                    state.usage.context_window_tokens = None;
                    state.usage.context_usage_kind = Some(ContextUsageKind::Percentage);
                    state.usage.context_percentage = Some(percentage.max(0));
                    state.usage.context_categories.clear();
                    state.usage.context_auto_compact_at = None;
                }
                ContextUsageUpdate::Unknown { clear_window } => {
                    state.usage.clear_context(clear_window);
                }
            }
            effects.content_changed = true;
            effects.persist_delta.thread_meta = true;
        }
        DriverEvent::Notice { level, text } => {
            let (kind, action) = classify_notice_from_text(level, &text);
            let (turn, created) = notice_turn(state);
            let seq = turn.seq;
            if created {
                effects.persist_delta.mark_turn(seq);
            }
            let id = format!("notice-{}-{}", turn.seq, turn.items.len());
            turn.items.push(TimelineItem::SystemNotice {
                id,
                level,
                text,
                notice_kind: kind,
                details: None,
                action,
                record: None,
            });
            effects.persist_delta.mark_item(seq, turn.items.len() - 1);
            effects.content_changed = true;
        }
        DriverEvent::StructuredNotice {
            level,
            kind,
            text,
            details,
            action,
        } => {
            if kind == NoticeKind::ContextCleared {
                state.usage.clear_context(false);
                effects.persist_delta.thread_meta = true;
            }
            let (turn, created) = notice_turn(state);
            let seq = turn.seq;
            if created {
                effects.persist_delta.mark_turn(seq);
            }
            // 同一次压缩可能来两条收尾（Codex `contextCompaction` 条目完成 + `thread/compacted`）：
            // 紧挨着的第二条只补上大小，不再多画一条分隔行
            let previous_compaction = match turn.items.iter_mut().enumerate().last() {
                Some((
                    idx,
                    TimelineItem::SystemNotice {
                        notice_kind: NoticeKind::ContextCompacted,
                        details: prev_details,
                        ..
                    },
                )) if kind == NoticeKind::ContextCompacted => Some((idx, prev_details)),
                _ => None,
            };
            if let Some((idx, prev_details)) = previous_compaction {
                if prev_details.is_none() && details.is_some() {
                    *prev_details = details;
                    effects.persist_delta.mark_item(seq, idx);
                    effects.content_changed = true;
                }
            } else {
                let id = format!("notice-{}-{}", turn.seq, turn.items.len());
                turn.items.push(TimelineItem::SystemNotice {
                    id,
                    level,
                    text,
                    notice_kind: kind,
                    details,
                    action,
                    record: None,
                });
                effects.persist_delta.mark_item(seq, turn.items.len() - 1);
                effects.content_changed = true;
            }
        }
        DriverEvent::RateLimited {
            message,
            retry_attempt,
            max_attempts,
            details,
            retry_at_ms,
            server_busy,
        } => {
            let banner = match (retry_attempt, max_attempts) {
                (Some(cur), Some(max)) => format!("Rate limited · Retry {cur} of {max}"),
                (Some(cur), None) => format!("Rate limited · Retry {cur}"),
                _ => "Rate limited · retrying".to_string(),
            };
            state.rate_limit_banner = Some(banner.clone());
            let raw = message.trim();
            state.rate_limit_retry = Some(RateLimitRetry {
                attempt: retry_attempt,
                max_attempts,
                retry_at_ms,
                server_busy,
                raw_message: (!raw.is_empty()).then(|| truncate_chars(raw, RETRY_RAW_MESSAGE_MAX)),
            });
            let display_text = if message.trim().is_empty() {
                banner
            } else if let (Some(cur), Some(max)) = (retry_attempt, max_attempts) {
                format!("Retry {cur} of {max}. {message}")
            } else {
                message
            };
            let (turn, created) = ensure_active_turn(state);
            let seq = turn.seq;
            if created {
                effects.persist_delta.mark_turn(seq);
            }
            // 同回合若尾条已是 RateLimited 通知则就地更新重试计数，避免刷屏
            if let Some((
                idx,
                TimelineItem::SystemNotice {
                    text,
                    details: det,
                    notice_kind: NoticeKind::RateLimited,
                    ..
                },
            )) = turn.items.iter_mut().enumerate().last()
            {
                *text = display_text;
                if details.is_some() {
                    *det = details;
                }
                effects.persist_delta.mark_item(seq, idx);
            } else {
                let id = format!("ratelimit-{}-{}", turn.seq, turn.items.len());
                turn.items.push(TimelineItem::SystemNotice {
                    id,
                    level: NoticeLevel::Warning,
                    text: display_text,
                    notice_kind: NoticeKind::RateLimited,
                    details,
                    action: Some(NoticeAction::Retry),
                    record: None,
                });
                effects.persist_delta.mark_item(seq, turn.items.len() - 1);
            }
            effects.content_changed = true;
        }
        DriverEvent::Compacting { active } => {
            if state.compacting != active {
                state.compacting = active;
                effects.content_changed = true;
            }
        }
        DriverEvent::ThreadGoalUpdated { goal } => {
            // 同一个目标的检查记录（宿主快照里没有）留着
            let next = goal.map(|mut g| {
                if let Some(prev) = state
                    .thread_goal
                    .as_ref()
                    .filter(|p| p.objective == g.objective)
                {
                    g.checks = prev.checks;
                    g.last_check = prev.last_check.clone();
                    g.turn_checks = prev.turn_checks;
                }
                g
            });
            set_thread_goal(state, next, &mut effects);
        }
        DriverEvent::ClaudeGoalReported { objective, now_ms } => {
            let next = objective.map(|objective| match state.thread_goal.as_ref() {
                Some(cur)
                    if cur.status == ThreadGoalStatus::Active && cur.objective == objective =>
                {
                    cur.clone()
                }
                _ => ThreadGoal::new_active(objective, now_ms),
            });
            set_thread_goal(state, next, &mut effects);
        }
        DriverEvent::AsyncQuestionsAsked { item_id, questions } => {
            if !questions.is_empty() && !state.async_questions.iter().any(|s| s.item_id == item_id)
            {
                state
                    .async_questions
                    .push(super::async_questions::AsyncQuestionSet { item_id, questions });
                effects.structural_changed = true;
                effects.content_changed = true;
                effects.persist_delta.thread_meta = true;
            }
        }
        DriverEvent::AsyncQuestionsDismissed => {
            if !state.async_questions.is_empty() {
                state.async_questions.clear();
                effects.structural_changed = true;
                effects.content_changed = true;
                effects.persist_delta.thread_meta = true;
            }
        }
        DriverEvent::PromptSuggestion(suggestion) => {
            // 回合进行中到的（或发出消息之后才到的）已经过时
            if super::prompt_suggestion::suggestion_session_idle(state)
                && state.prompt_suggestion.as_ref() != Some(&suggestion)
            {
                state.prompt_suggestion = Some(suggestion);
                effects.content_changed = true;
            }
        }
        DriverEvent::PromptSuggestionCleared => {
            if state.prompt_suggestion.take().is_some() {
                effects.content_changed = true;
            }
        }
        DriverEvent::SubscriptionQuotaUpdated(quota) => {
            if !quota.is_empty() {
                let changed = match &mut state.subscription_quota {
                    Some(existing) => {
                        let before = existing.clone();
                        existing.merge_from(quota);
                        *existing != before
                    }
                    None => {
                        state.subscription_quota = Some(quota);
                        true
                    }
                };
                if changed {
                    effects.content_changed = true;
                }
            }
        }
        DriverEvent::StopHookFeedback { text } => {
            let reason = state
                .thread_goal
                .as_ref()
                .and_then(|g| parse_claude_goal_check(&text, &g.objective));
            match (reason, state.thread_goal.as_mut()) {
                (Some(reason), Some(goal)) => {
                    goal.checks = goal.checks.saturating_add(1);
                    goal.turn_checks = goal.turn_checks.saturating_add(1);
                    goal.last_check = Some(reason);
                    // 完成只是推断出来的：之后又来一次检查说明还没达成，重新打开
                    if goal.status == ThreadGoalStatus::Complete {
                        goal.status = ThreadGoalStatus::Active;
                    }
                    effects.structural_changed = true;
                    effects.content_changed = true;
                    effects.persist_delta.thread_meta = true;
                }
                _ => {
                    // 别的 Stop hook 反馈：一条普通事件行，原文进详情
                    let body = text
                        .strip_prefix("Stop hook feedback:")
                        .unwrap_or(&text)
                        .trim()
                        .to_string();
                    push_info_event(
                        state,
                        "Stop hook feedback".to_string(),
                        (!body.is_empty()).then_some(body),
                        &mut effects,
                    );
                }
            }
        }
        DriverEvent::TurnCompleted {
            outcome,
            error,
            cost_usd,
            now_ms,
        } => {
            state.updated_at_ms = now_ms;
            push_cancelled_interaction_records(state, Some(now_ms), &mut effects);
            clear_transient_activity(state);

            if let Some(turn) = state.turns.last_mut() {
                let seq = turn.seq;
                turn.completed_at_ms = Some(now_ms);
                if cost_usd.is_some() {
                    turn.cost_usd = cost_usd;
                }
                turn.status = match outcome {
                    TurnOutcome::Completed => TurnStatus::Completed,
                    TurnOutcome::Interrupted => TurnStatus::Interrupted,
                    TurnOutcome::Failed => TurnStatus::Failed,
                };
                for (idx, item) in turn.items.iter_mut().enumerate() {
                    match item {
                        TimelineItem::AssistantText { finished, .. }
                        | TimelineItem::Thinking { finished, .. } => {
                            *finished = true;
                            effects.persist_delta.mark_item(seq, idx);
                        }
                        // 后台子代理不随回合结算：它还在跑，回答与耗时随之后的任务通知到
                        TimelineItem::ToolCall { status, meta, .. }
                            if *status == ToolStatus::Running && meta.subagent.background => {}
                        TimelineItem::ToolCall { status, .. }
                            if matches!(
                                *status,
                                ToolStatus::Running | ToolStatus::WaitingApproval
                            ) =>
                        {
                            // 中断（Stop）收尾时还没跑完的调用记「中断」，不是「被拒」：
                            // 被拒只来自审批 / 驱动回报（orca：interrupted ≠ failed / declined）
                            *status = match outcome {
                                TurnOutcome::Completed => ToolStatus::Completed,
                                TurnOutcome::Interrupted => ToolStatus::Interrupted,
                                TurnOutcome::Failed => ToolStatus::Failed,
                            };
                            effects.persist_delta.mark_item(seq, idx);
                        }
                        _ => {}
                    }
                }
                // Codex 鉴权失效先报 `AuthExpired`（已推一张登录卡），随后的 `TurnCompleted`
                // 又带 `auth_required` 错误：同一回合已有登录卡就不再推第二张（B0 E2E）。
                let duplicate_auth_card = error.as_ref().is_some_and(|err| err.auth_required)
                    && turn.items.iter().any(|item| {
                        matches!(
                            item,
                            TimelineItem::SystemNotice {
                                notice_kind: NoticeKind::AuthRequired,
                                ..
                            }
                        )
                    });
                if let Some(err) = error.as_ref().filter(|_| !duplicate_auth_card) {
                    let (kind, action) = classify_error_notice(err);
                    let level = if err.auth_required {
                        NoticeLevel::AuthRequired
                    } else if kind == NoticeKind::QuotaExceeded {
                        // orca：额度用尽是提醒（warning），不是错误，更不是未登录
                        NoticeLevel::Warning
                    } else {
                        NoticeLevel::Error
                    };
                    let id = format!("err-{}-{}", turn.seq, turn.items.len());
                    turn.items.push(TimelineItem::SystemNotice {
                        id,
                        level,
                        text: err.message.clone(),
                        notice_kind: kind,
                        details: Some(format!("[{}] {}", err.code, err.message)),
                        action,
                        record: None,
                    });
                    effects.persist_delta.mark_item(seq, turn.items.len() - 1);
                }
                effects.persist_delta.mark_turn(seq);
            }
            settle_goal_on_turn_end(state, outcome, now_ms, &mut effects);

            if let Some(c) = cost_usd
                && c > state.usage.total_cost_usd
            {
                state.usage.total_cost_usd = c;
            }

            match outcome {
                TurnOutcome::Completed => {
                    state.status = AgentRunStatus::Idle;
                    state.last_error = None;
                    explicit_cause = Some("Stop");
                    state.settle_send_after_interrupt(false);
                    if !state.queue_paused && !state.queued_prompts.is_empty() {
                        effects.flush_queue = true;
                    }
                }
                TurnOutcome::Interrupted => {
                    state.status = AgentRunStatus::Idle;
                    explicit_cause = Some("Interrupt");
                    // 被打断的回合留下的异步提问不再等答（orca 打断状态行清掉待答提问）
                    state.async_questions.clear();
                    // 「打断并发送」：被打断后立刻发出那条（已挪到队首）
                    if state.settle_send_after_interrupt(true) {
                        effects.flush_queue = true;
                    }
                }
                TurnOutcome::Failed => {
                    state.settle_send_after_interrupt(false);
                    state.status = if error.as_ref().is_some_and(|e| e.auth_required) {
                        AgentRunStatus::Error
                    } else {
                        AgentRunStatus::Idle
                    };
                    if !state.queued_prompts.is_empty() {
                        state.queue_paused = true;
                    }
                    state.last_error = error;
                    explicit_cause = Some("StopFailure");
                }
            }

            effects.structural_changed = true;
            effects.content_changed = true;
            effects.persist_delta.thread_meta = true;
            effects.persist_delta.flush_immediately = true;
        }
        DriverEvent::AuthExpired { message } => {
            state.status = AgentRunStatus::Error;
            clear_transient_activity(state);
            state.last_error = Some(AgentErrorInfo {
                code: "unauthorized".to_string(),
                message: message.clone(),
                auth_required: true,
            });
            let (turn, created) = notice_turn(state);
            let seq = turn.seq;
            if created {
                effects.persist_delta.mark_turn(seq);
            }
            let id = format!("auth-{}-{}", turn.seq, turn.items.len());
            turn.items.push(TimelineItem::SystemNotice {
                id,
                level: NoticeLevel::AuthRequired,
                text: message,
                notice_kind: NoticeKind::AuthRequired,
                details: None,
                action: Some(NoticeAction::SignIn),
                record: None,
            });
            effects.persist_delta.mark_item(seq, turn.items.len() - 1);
            explicit_cause = Some("StopFailure");
            effects.structural_changed = true;
            effects.content_changed = true;
            effects.persist_delta.thread_meta = true;
            effects.persist_delta.flush_immediately = true;
        }
        DriverEvent::ProcessExited {
            graceful,
            exit_code,
            stderr_tail,
        } => {
            let had_pending_interactions = !state.pending_interactions.is_empty();
            let had_running_bg_tasks = state.background_tasks.iter().any(|t| t.state.is_running());
            let mut had_running_bg_subagent = false;
            push_cancelled_interaction_records(state, None, &mut effects);
            clear_transient_activity(state);
            super::background_tasks::stop_running_background_tasks(&mut state.background_tasks);
            // 进程没了，后台子代理也跟着没了：还挂着「运行中」的记「中断」（不管落在哪个回合）
            for turn in state.turns.iter_mut() {
                let seq = turn.seq;
                for (idx, item) in turn.items.iter_mut().enumerate() {
                    if let TimelineItem::ToolCall { status, meta, .. } = item
                        && *status == ToolStatus::Running
                        && meta.subagent.background
                    {
                        *status = ToolStatus::Interrupted;
                        had_running_bg_subagent = true;
                        effects.persist_delta.mark_item(seq, idx);
                    }
                }
            }
            let has_in_progress_turn = state
                .turns
                .last()
                .is_some_and(|t| t.status == TurnStatus::InProgress);
            let was_active = matches!(
                state.status,
                AgentRunStatus::Working | AgentRunStatus::Connecting | AgentRunStatus::Stopping
            ) || has_in_progress_turn
                || had_pending_interactions
                || had_running_bg_tasks
                || had_running_bg_subagent;

            if graceful {
                // 空闲回收或宿主主动关闭 stdin：静默回到 Detached，不丢内容也不报红
                if state.status != AgentRunStatus::Error {
                    state.status = AgentRunStatus::Detached;
                }
            } else if was_active {
                state.status = AgentRunStatus::Error;
                let raw_stderr = stderr_tail
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                let msg = match exit_code {
                    Some(c) => format!("{} 进程异常退出 (exit={c})", state.driver.label()),
                    None => format!("{} 进程意外终止", state.driver.label()),
                };
                state.last_error = Some(AgentErrorInfo {
                    code: "process_exited".to_string(),
                    message: msg.clone(),
                    auth_required: false,
                });
                if let Some(turn) = state.turns.last_mut() {
                    let seq = turn.seq;
                    if turn.status == TurnStatus::InProgress {
                        turn.status = TurnStatus::Failed;
                        effects.persist_delta.mark_turn(seq);
                    }
                    let id = format!("exit-{}-{}", turn.seq, turn.items.len());
                    turn.items.push(TimelineItem::SystemNotice {
                        id,
                        level: NoticeLevel::Error,
                        text: msg,
                        notice_kind: NoticeKind::ProcessExited,
                        details: raw_stderr,
                        action: Some(NoticeAction::Retry),
                        record: None,
                    });
                    effects.persist_delta.mark_item(seq, turn.items.len() - 1);
                }
                explicit_cause = Some("StopFailure");
            } else if state.status != AgentRunStatus::Error {
                // 空闲（Idle / Detached）会话所依附的共享或后台进程意外退出时，没有在途任务被打断：
                // 静默回落 Detached，下次发消息自动重连；既不在旧回合尾巴追加报错，也不触发 StopFailure 群响。
                // 已处于 Error 态（如 AuthExpired / ConnectFailed 刚报过错）时保留原错误且不重复响铃。
                state.status = AgentRunStatus::Detached;
            }
            effects.structural_changed = true;
            effects.content_changed = true;
            effects.persist_delta.thread_meta = true;
            effects.persist_delta.flush_immediately = true;
        }
    }

    effects.persist_dirty = !effects.persist_delta.is_empty();

    let new_status = state.status.to_pane_status();
    let new_attention = state.needs_attention();
    // 同 `reduce_events_batch`：GUI 会话非 Stop 的 `AiWorking -> AiIdle` 下降沿绝不以 `cause == None` 出去。
    let cause = if explicit_cause.is_none()
        && old_status == PaneStatus::AiWorking
        && new_status == PaneStatus::AiIdle
    {
        Some("Quiet")
    } else {
        explicit_cause
    };
    if new_status != old_status || new_attention != old_attention || cause.is_some() {
        effects.status_notice = Some(StatusChangeNotice {
            old_status,
            new_status,
            old_attention,
            new_attention,
            cause,
        });
    }

    effects
}

/// 按当前选中的模型（或其默认模型）同步 `available_efforts`（适用于 Codex / Claude 按模型声明推理强度的场景）。
/// 审批 / 提问记录里「请求正文」的短形式：命令、路径或描述。
fn pending_approval_detail(detail: &ApprovalDetail) -> Option<String> {
    let text = match detail {
        ApprovalDetail::Command { command, .. } => command.trim(),
        ApprovalDetail::FileChange { path, .. } => path.trim(),
        ApprovalDetail::Generic { description, .. } => description.trim(),
    };
    (!text.is_empty()).then(|| text.to_string())
}

/// 回合结束（Stop / ✕ / 进程退出）时还挂着的交互：留下一条「已取消」记录（orca
/// 「Request for … cancelled」/ 计划回执 Cancelled / 提问回执 Cancelled）。`text` 是旧版本兜底文本。
pub fn cancelled_interaction_record(
    interaction: &PendingInteraction,
    at_ms: Option<i64>,
) -> (String, InteractionRecord) {
    match interaction {
        PendingInteraction::ToolApproval {
            tool_name,
            detail,
            decision_reason,
            ..
        } => (
            format!("Request for {tool_name} cancelled"),
            InteractionRecord::Approval {
                tone: ApprovalRecordTone::Cancelled,
                tool: tool_name.clone(),
                detail: pending_approval_detail(detail),
                reason: decision_reason.clone().filter(|r| !r.trim().is_empty()),
                said: None,
                at_ms,
            },
        ),
        PendingInteraction::PlanApproval { plan_markdown, .. } => (
            "Plan review cancelled".to_string(),
            InteractionRecord::Plan {
                outcome: PlanRecordOutcome::Cancelled,
                plan: plan_markdown.clone(),
                said: None,
                at_ms,
            },
        ),
        PendingInteraction::UserQuestion { questions, .. } => (
            "Question cancelled".to_string(),
            InteractionRecord::Questions {
                answers: questions
                    .iter()
                    .map(|q| QuestionRecordAnswer {
                        question: q.question.clone(),
                        answer: String::new(),
                        secret: q.is_secret,
                    })
                    .collect(),
                cancelled: true,
                at_ms,
            },
        ),
    }
}

/// 把还挂着的交互转成「已取消」记录追加到末回合，并清空挂起表。
fn push_cancelled_interaction_records(
    state: &mut AgentThreadState,
    at_ms: Option<i64>,
    effects: &mut ReduceEffects,
) {
    let leftover = std::mem::take(&mut state.pending_interactions);
    if leftover.is_empty() {
        return;
    }
    let Some(turn) = state.turns.last_mut() else {
        return;
    };
    let seq = turn.seq;
    for interaction in &leftover {
        let (text, record) = cancelled_interaction_record(interaction, at_ms);
        turn.items.push(TimelineItem::SystemNotice {
            id: format!("cancelled-{}", interaction.request_id()),
            level: NoticeLevel::Info,
            notice_kind: NoticeKind::ApprovalDecision,
            text,
            details: None,
            action: None,
            record: Some(record),
        });
        effects.persist_delta.mark_item(seq, turn.items.len() - 1);
    }
    effects.content_changed = true;
}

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

fn ensure_active_turn(state: &mut AgentThreadState) -> (&mut AgentTurn, bool) {
    let mut created = false;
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
            cli_anchor: None,
        });
        created = true;
    }
    (state.turns.last_mut().expect("turns non-empty"), created)
}

/// 放一条通知（错误 / 提醒 / 事件行）的回合：有回合就挂在最后一个上；一个回合都还没有
/// （新建会话后台握手失败、握手时就报鉴权失效等）时另起一个**已收尾**的回合承载它。用户没发过
/// 消息、也没有谁在等这一回合，画成进行中就会挂着「运行中」与「正在发送给 …」一直转，重启后
/// 还会被当成中断回合补一条「继续」（B9 E2E；orca 的启动失败同样不算在跑）。
fn notice_turn(state: &mut AgentThreadState) -> (&mut AgentTurn, bool) {
    if !state.turns.is_empty() {
        return ensure_active_turn(state);
    }
    let at = state.updated_at_ms;
    state.turns.push(AgentTurn {
        id: "turn-1".to_string(),
        seq: 1,
        status: TurnStatus::Completed,
        started_at_ms: at,
        completed_at_ms: Some(at),
        items: Vec::new(),
        turn_diff: None,
        cost_usd: None,
        cli_anchor: None,
    });
    (state.turns.last_mut().expect("turns non-empty"), true)
}

/// 时间线里有没有用户发过的消息。
fn has_user_message(turns: &[AgentTurn]) -> bool {
    turns.iter().any(|t| {
        t.items
            .iter()
            .any(|it| matches!(it, TimelineItem::UserMessage { .. }))
    })
}

/// 往当前回合末尾加一条普通 Info 事件行（`NoticeKind::Generic`、无动作，时间线画成可展开详情的
/// 事件行）。
fn push_info_event(
    state: &mut AgentThreadState,
    text: String,
    details: Option<String>,
    effects: &mut ReduceEffects,
) {
    let (turn, created) = notice_turn(state);
    let seq = turn.seq;
    if created {
        effects.persist_delta.mark_turn(seq);
    }
    let id = format!("notice-{}-{}", turn.seq, turn.items.len());
    turn.items.push(TimelineItem::SystemNotice {
        id,
        level: NoticeLevel::Info,
        text,
        notice_kind: NoticeKind::Generic,
        details,
        action: None,
        record: None,
    });
    effects.persist_delta.mark_item(seq, turn.items.len() - 1);
    effects.content_changed = true;
}

/// 换掉 / 清掉会话目标。旧目标这一回合攒下的检查先收成一行汇总（换了目标就对不上了）。
fn set_thread_goal(
    state: &mut AgentThreadState,
    next: Option<ThreadGoal>,
    effects: &mut ReduceEffects,
) {
    if state.thread_goal == next {
        return;
    }
    let pending_summary = state.thread_goal.as_ref().and_then(|prev| {
        let replaced = next.as_ref().is_none_or(|n| n.objective != prev.objective);
        (replaced && prev.turn_checks > 0).then(|| (prev.turn_checks, prev.last_check.clone()))
    });
    if let Some((count, last)) = pending_summary {
        push_info_event(state, goal_check_summary_text(count), last, effects);
    }
    state.thread_goal = next;
    effects.structural_changed = true;
    effects.content_changed = true;
    effects.persist_delta.thread_meta = true;
}

/// 回合收尾时结算目标（orca `ClaudeThreadGoal.settle`）：
/// - Claude 的目标在跑、这一回合模型确实干了活（主线有正文 / 思考 / 工具调用）：累加用时；
///   干净完成（不是中断 / 失败）且没有后台子代理还在跑 = 目标的 Stop hook 放行了 → 完成；
/// - 这一回合攒下的目标检查收成时间线里的一行汇总。
fn settle_goal_on_turn_end(
    state: &mut AgentThreadState,
    outcome: TurnOutcome,
    now_ms: i64,
    effects: &mut ReduceEffects,
) {
    let Some(turn) = state.turns.last() else {
        return;
    };
    let turn_started = turn.started_at_ms;
    let worked = turn.items.iter().any(|item| {
        matches!(
            item,
            TimelineItem::AssistantText {
                parent_tool_use_id: None,
                ..
            } | TimelineItem::Thinking {
                parent_tool_use_id: None,
                ..
            } | TimelineItem::ToolCall {
                parent_tool_use_id: None,
                ..
            }
        )
    });
    let background_running = turn.items.iter().any(|item| {
        matches!(
            item,
            TimelineItem::ToolCall { status: ToolStatus::Running, meta, .. } if meta.subagent.background
        )
    });
    let driver = state.driver;
    let Some(goal) = state.thread_goal.as_mut() else {
        return;
    };
    let checks = std::mem::take(&mut goal.turn_checks);
    let last_check = goal.last_check.clone();
    if driver == AgentDriverKind::ClaudeStream && goal.status == ThreadGoalStatus::Active && worked
    {
        let since = goal.updated_at_ms.max(turn_started);
        goal.time_used_seconds += ((now_ms - since).max(0) / 1000) as u64;
        goal.updated_at_ms = now_ms;
        if outcome == TurnOutcome::Completed && !background_running {
            goal.status = ThreadGoalStatus::Complete;
        }
        effects.structural_changed = true;
        effects.persist_delta.thread_meta = true;
    }
    if checks > 0 {
        push_info_event(state, goal_check_summary_text(checks), last_check, effects);
    }
}

/// 发送失败（连接 / 握手没成，消息没到 CLI）的错误码，`TurnCompleted` 带它时推
/// `NoticeKind::SendFailed`。mt-service 的乐观回合失败路径用同一个常量。
pub const SEND_FAILED_CODE: &str = "send_failed";

/// 拉起 / 握手失败（[`DriverEvent::ConnectFailed`]）落进 `last_error` 的错误码。
pub const CONNECT_FAILED_CODE: &str = "connect_failed";

/// 活动行悬停提示里原始重试消息的上限（orca `MAX_RAW_MESSAGE_LENGTH`）。
const RETRY_RAW_MESSAGE_MAX: usize = 280;

fn truncate_chars(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_string(),
    }
}

/// 回合收尾 / 进程退出 / 重启修复时清掉活动行的瞬态：限流重试与压缩中。
fn clear_transient_activity(state: &mut AgentThreadState) {
    state.rate_limit_banner = None;
    state.rate_limit_retry = None;
    state.compacting = false;
}

/// 流式内容恢复（主线正文 / 思考 / 工具开始）：重试已经成功、压缩也已结束，活动行回到
/// 「Thinking / Working…」（orca 在 `message_start` / `content_block_*` / `tool_progress` 清重试态）。
fn note_stream_resumed(state: &mut AgentThreadState, effects: &mut ReduceEffects) {
    if state.rate_limit_banner.is_some() || state.rate_limit_retry.is_some() || state.compacting {
        clear_transient_activity(state);
        effects.content_changed = true;
    }
}

/// 思考增量。`parent` 是子代理归属（主线为 `None`），只在新建条目时记下。
fn apply_thinking_delta(
    state: &mut AgentThreadState,
    item_id: String,
    delta: String,
    parent: Option<String>,
    effects: &mut ReduceEffects,
) {
    let (turn, created) = ensure_active_turn(state);
    if let Some((_, TimelineItem::Thinking { text, .. })) = find_item_mut(turn, &item_id) {
        text.push_str(&delta);
    } else {
        turn.items.push(TimelineItem::Thinking {
            id: item_id,
            text: delta,
            estimated_tokens: None,
            duration_ms: None,
            finished: false,
            parent_tool_use_id: parent,
        });
    }
    if created {
        effects.persist_delta.mark_turn(turn.seq);
    }
    effects.content_changed = true;
}

/// 正文增量。`parent` 是子代理归属（主线为 `None`），只在新建条目时记下。
fn apply_text_delta(
    state: &mut AgentThreadState,
    item_id: String,
    delta: String,
    parent: Option<String>,
    effects: &mut ReduceEffects,
) {
    let (turn, created) = ensure_active_turn(state);
    if let Some((_, TimelineItem::AssistantText { markdown, .. })) = find_item_mut(turn, &item_id) {
        markdown.push_str(&delta);
    } else {
        turn.items.push(TimelineItem::AssistantText {
            id: item_id,
            markdown: delta,
            finished: false,
            parent_tool_use_id: parent,
        });
    }
    if created {
        effects.persist_delta.mark_turn(turn.seq);
    }
    effects.content_changed = true;
}

/// 整段正文（流式结束时的定稿或非流式的整条消息）。
fn apply_text_replaced(
    state: &mut AgentThreadState,
    item_id: String,
    markdown: String,
    finished: bool,
    parent: Option<String>,
    effects: &mut ReduceEffects,
) {
    let (turn, created) = ensure_active_turn(state);
    let seq = turn.seq;
    if created {
        effects.persist_delta.mark_turn(seq);
    }
    let touched_idx = if let Some((
        idx,
        TimelineItem::AssistantText {
            markdown: md,
            finished: fin,
            ..
        },
    )) = find_item_mut(turn, &item_id)
    {
        if !markdown.is_empty() {
            *md = markdown;
        }
        *fin = finished;
        Some(idx)
    } else if !markdown.is_empty() {
        turn.items.push(TimelineItem::AssistantText {
            id: item_id,
            markdown,
            finished,
            parent_tool_use_id: parent,
        });
        Some(turn.items.len() - 1)
    } else {
        None
    };
    effects.content_changed = true;
    if finished && let Some(idx) = touched_idx {
        effects.persist_delta.mark_item(seq, idx);
    }
}

fn find_item_mut<'a>(
    turn: &'a mut AgentTurn,
    item_id: &str,
) -> Option<(usize, &'a mut TimelineItem)> {
    turn.items
        .iter_mut()
        .enumerate()
        .rev()
        .find(|(_, it)| it.id() == item_id)
}

/// 记下驱动回报的 CLI 会话 id。换成了一个**不同**的 id，说明「回到此处」留下的续接意图
/// （fork 出新会话 / 开新上下文）已经兑现，清掉它。
///
/// 不在连接成功那一刻清：Claude 的 fork 要等第一条消息才产生新会话 id（`system/init`），
/// 在那之前关掉应用的话，下次启动必须重新 fork，而不是接回含被丢弃回合的旧会话。
/// 两个本机目录是不是同一个（Windows 上不分大小写、`\` 与 `/` 等价、尾随分隔符不算）。
fn same_dir(a: &std::path::Path, b: &std::path::Path) -> bool {
    use crate::workbench::paths::{PathSemantics, is_within};
    let sem = PathSemantics::for_document(false);
    is_within(a, b, sem) && is_within(b, a, sem)
}

fn adopt_cli_session_id(state: &mut AgentThreadState, sid: String) {
    if state.cli_session_id.as_deref() != Some(sid.as_str()) {
        state.pending_rewind = None;
    }
    state.cli_session_id = Some(sid);
}

/// 本地回合的 id 前缀：续接外部历史时由本机历史阅读器回放出的首屏占位回合（只有用户与助手正文）。
pub const PREVIEW_TURN_ID_PREFIX: &str = "hist-";

/// 驱动回推的历史（Codex `thread/resume` / `thread/fork`）要不要整段顶替本地回合。
///
/// 本地回合来自 `agent_sessions.db`，带完整的工具输出；驱动历史是有损的（Codex 官方说明不保存
/// 命令执行等条目）。所以只有本地确实缺东西时才顶替：
/// - 内存里还有没载入的更早历史（`has_older_turns`）时，内存回合数说明不了什么，一律不顶替——
///   否则整段替换会把库里没载入的那部分历史连同富信息一起删掉；
/// - 本地只有首屏占位回合时顶替（驱动历史至少不比占位更差）；
/// - 否则只在驱动历史严格更长时顶替（例如该会话在终端里接着跑过几轮）。
fn should_adopt_driver_history(
    state: &AgentThreadState,
    local_historical_len: usize,
    driver_len: usize,
) -> bool {
    if state.has_older_turns {
        return false;
    }
    let local_is_preview_only = local_historical_len > 0
        && state
            .turns
            .iter()
            .take(local_historical_len)
            .all(|t| t.id.starts_with(PREVIEW_TURN_ID_PREFIX));
    local_is_preview_only || local_historical_len < driver_len
}

fn first_user_title(turns: &[AgentTurn]) -> Option<String> {
    for turn in turns {
        for item in &turn.items {
            if let TimelineItem::UserMessage {
                text, attachments, ..
            } = item
                && let Some(t) = auto_title_of(text, attachments)
            {
                return Some(t);
            }
        }
    }
    None
}

/// 根据错误码与原文自动推导通知分类与一键动作（§5.5 / D6）。
pub fn classify_error_notice(err: &AgentErrorInfo) -> (NoticeKind, Option<NoticeAction>) {
    if err.auth_required || err.code.eq_ignore_ascii_case("unauthorized") {
        return (NoticeKind::AuthRequired, Some(NoticeAction::SignIn));
    }
    if err.code == SEND_FAILED_CODE {
        // 消息根本没到 CLI（连接 / 握手失败）：画在用户气泡下的投递失败行，动作在那一行上
        return (NoticeKind::SendFailed, None);
    }
    let combined = format!("{} {}", err.code, err.message).to_ascii_lowercase();
    if combined.contains("rate limit")
        || combined.contains("rate_limit")
        || combined.contains("too many requests")
        || combined.contains("429")
    {
        return (NoticeKind::RateLimited, Some(NoticeAction::Retry));
    }
    if is_usage_limit_text(&combined) {
        // 额度用尽不是未登录（orca `usageLimitReached`）：额度重置后接着干，动作是「继续」
        return (NoticeKind::QuotaExceeded, Some(NoticeAction::Continue));
    }
    if combined.contains("context")
        && (combined.contains("length")
            || combined.contains("window")
            || combined.contains("full")
            || combined.contains("too long")
            || combined.contains("exceed"))
    {
        return (NoticeKind::ContextFull, None);
    }
    if combined.contains("model")
        && (combined.contains("not found")
            || combined.contains("unavailable")
            || combined.contains("unsupported")
            || combined.contains("deprecated"))
    {
        return (NoticeKind::ModelUnavailable, Some(NoticeAction::UpdateCli));
    }
    if combined.contains("update") && combined.contains("cli") {
        return (NoticeKind::Generic, Some(NoticeAction::UpdateCli));
    }
    if combined.contains("compact") && combined.contains("fail") {
        return (NoticeKind::CompactFailed, Some(NoticeAction::Retry));
    }
    if combined.contains("resume") && (combined.contains("fail") || combined.contains("not found"))
    {
        return (NoticeKind::SessionNotRestored, None);
    }
    (NoticeKind::Generic, Some(NoticeAction::Retry))
}

/// 额度 / 用量上限类错误（已小写）：Codex `usageLimitExceeded`、各家 quota / billing / credit 字样。
fn is_usage_limit_text(lower: &str) -> bool {
    lower.contains("quota")
        || lower.contains("billing")
        || lower.contains("credit")
        || lower.contains("usage limit")
        || lower.contains("usage_limit")
        || lower.contains("usagelimit")
}

/// 通知条上实际挂的一键动作。修正旧版本落进库里的错配：额度用尽曾被挂上「重新登录」，
/// 按 orca 口径它的动作是「继续」（额度重置后接着干），与登录无关。
pub fn effective_notice_action(
    kind: NoticeKind,
    level: NoticeLevel,
    action: Option<NoticeAction>,
) -> Option<NoticeAction> {
    match (kind, action) {
        (NoticeKind::QuotaExceeded, Some(NoticeAction::SignIn)) => Some(NoticeAction::Continue),
        (_, Some(act)) => Some(act),
        (_, None) => (level == NoticeLevel::AuthRequired).then_some(NoticeAction::SignIn),
    }
}

fn classify_notice_from_text(level: NoticeLevel, text: &str) -> (NoticeKind, Option<NoticeAction>) {
    if level == NoticeLevel::AuthRequired {
        return (NoticeKind::AuthRequired, Some(NoticeAction::SignIn));
    }
    let err = AgentErrorInfo {
        code: String::new(),
        message: text.to_string(),
        auth_required: false,
    };
    let (kind, action) = classify_error_notice(&err);
    if kind == NoticeKind::Generic && level == NoticeLevel::Info {
        (NoticeKind::Generic, None)
    } else {
        (kind, action)
    }
}

/// P0-4：应用重启加载持久化会话时，收尾遗留的进行中回合与未完成工具。
///
/// - 把所有 `TurnStatus::InProgress` 转为 `TurnStatus::Interrupted`；
/// - 把其中的 `ToolStatus::Running | WaitingApproval` 转为 `ToolStatus::Interrupted`（回合被应用
///   退出截断，与 Stop 同口径，不算失败），未结束的 `Thinking` / `AssistantText` 标为 `finished = true`；
/// - 清空 `pending_interactions` 与 `rate_limit_banner`；
/// - 若确实存在被中断的回合，在末回合追加一条带 `NoticeAction::Continue` 的
///   `NoticeKind::InterruptedOnRestart` 通知。
///
/// 返回 `true` 表示状态发生了修复，调用方应写回数据库。
pub fn reconcile_interrupted_on_load(state: &mut AgentThreadState) -> bool {
    let mut fixed_any = false;
    let mut last_interrupted_turn_idx: Option<usize> = None;

    for (t_idx, turn) in state.turns.iter_mut().enumerate() {
        let mut turn_touched = false;
        if turn.status == TurnStatus::InProgress {
            turn.status = TurnStatus::Interrupted;
            turn_touched = true;
            last_interrupted_turn_idx = Some(t_idx);
        }
        for item in &mut turn.items {
            match item {
                TimelineItem::ToolCall { status, .. }
                    if matches!(*status, ToolStatus::Running | ToolStatus::WaitingApproval) =>
                {
                    *status = ToolStatus::Interrupted;
                    turn_touched = true;
                    last_interrupted_turn_idx = Some(t_idx);
                }
                TimelineItem::Thinking { finished, .. }
                | TimelineItem::AssistantText { finished, .. }
                    if !*finished =>
                {
                    *finished = true;
                    turn_touched = true;
                }
                _ => {}
            }
        }
        fixed_any |= turn_touched;
    }

    if !state.pending_interactions.is_empty() {
        state.pending_interactions.clear();
        fixed_any = true;
    }
    if state.rate_limit_banner.is_some() || state.rate_limit_retry.is_some() || state.compacting {
        clear_transient_activity(state);
        fixed_any = true;
    }
    if matches!(
        state.status,
        AgentRunStatus::Working | AgentRunStatus::Connecting | AgentRunStatus::Stopping
    ) {
        state.status = AgentRunStatus::Detached;
        fixed_any = true;
    }

    if let Some(t_idx) = last_interrupted_turn_idx
        && let Some(turn) = state.turns.get_mut(t_idx)
    {
        let already_has = turn.items.iter().any(|it| {
            matches!(
                it,
                TimelineItem::SystemNotice {
                    notice_kind: NoticeKind::InterruptedOnRestart,
                    ..
                }
            )
        });
        if !already_has {
            let id = format!("restart-int-{}-{}", turn.seq, turn.items.len());
            turn.items.push(TimelineItem::SystemNotice {
                id,
                level: NoticeLevel::Warning,
                text: "Previous run was interrupted before finishing.".into(),
                notice_kind: NoticeKind::InterruptedOnRestart,
                details: None,
                action: Some(NoticeAction::Continue),
                record: None,
            });
            fixed_any = true;
        }
    }

    fixed_any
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

    fn plain_turn(id: &str, seq: u64) -> AgentTurn {
        AgentTurn {
            id: id.into(),
            seq,
            status: TurnStatus::Completed,
            items: vec![TimelineItem::AssistantText {
                id: format!("a-{seq}"),
                markdown: format!("local rich turn {seq}"),
                finished: true,
                parent_tool_use_id: None,
            }],
            ..AgentTurn::default()
        }
    }

    fn history_loaded(turns: Vec<AgentTurn>) -> DriverEvent {
        DriverEvent::HistoryLoaded {
            cli_session_id: "thr-1".into(),
            turns,
        }
    }

    /// Plan 独立于权限档（orca interactionMode）：Plan 期间在权限选择器里改档只改退出后回到的
    /// 那一档，Plan 本身不动；不在 Plan 时这条事件不生效。
    #[test]
    fn plan_base_mode_changes_only_the_mode_restored_after_plan() {
        let mut st = new_state(AgentDriverKind::ClaudeStream);
        reduce_event(
            &mut st,
            DriverEvent::ModeChanged(PermissionMode::AcceptEdits),
        );
        reduce_event(&mut st, DriverEvent::ModeChanged(PermissionMode::Plan));
        assert_eq!(st.pre_plan_mode, Some(PermissionMode::AcceptEdits));
        let fx = reduce_event(
            &mut st,
            DriverEvent::PlanBaseModeChanged(PermissionMode::FullAccess),
        );
        assert!(fx.persist_delta.thread_meta);
        assert_eq!(st.permission_mode, PermissionMode::Plan);
        assert_eq!(st.pre_plan_mode, Some(PermissionMode::FullAccess));
        reduce_event(
            &mut st,
            DriverEvent::ModeChanged(PermissionMode::FullAccess),
        );
        assert_eq!(st.pre_plan_mode, None);
        reduce_event(
            &mut st,
            DriverEvent::PlanBaseModeChanged(PermissionMode::Manual),
        );
        assert_eq!(st.permission_mode, PermissionMode::FullAccess);
        assert_eq!(st.pre_plan_mode, None);
    }

    /// 回合后的快照拍完时，排队的下一回合已经开了：差异要挂回它自己的回合；那个回合若已被
    /// 截掉就丢弃。挂错的话「回到此处」会拿上一回合的快照去回滚这一回合。
    #[test]
    fn turn_diff_attaches_to_the_named_turn_not_the_latest() {
        let diff = |patch: &str| TurnDiffRef::UnifiedPatch {
            patch: patch.into(),
        };
        let mut st = new_state(AgentDriverKind::ClaudeStream);
        st.turns = vec![plain_turn("t1", 1), plain_turn("t2", 2)];
        let fx = reduce_event(
            &mut st,
            DriverEvent::TurnDiffUpdated {
                turn_seq: Some(1),
                diff: diff("one"),
            },
        );
        assert!(fx.content_changed);
        assert_eq!(st.turns[0].turn_diff, Some(diff("one")));
        assert_eq!(st.turns[1].turn_diff, None);

        let fx = reduce_event(
            &mut st,
            DriverEvent::TurnDiffUpdated {
                turn_seq: Some(9),
                diff: diff("gone"),
            },
        );
        assert!(!fx.content_changed);
        assert_eq!(st.turns.len(), 2);
        assert_eq!(st.turns[1].turn_diff, None);

        reduce_event(
            &mut st,
            DriverEvent::TurnDiffUpdated {
                turn_seq: None,
                diff: diff("current"),
            },
        );
        assert_eq!(st.turns[1].turn_diff, Some(diff("current")));
    }

    /// B5 E2E：连接中（新建 / 分叉会话后台握手）发的消息进了队，连上（`Initialized`）就冲刷；
    /// 暂停的队列、还有进行中回合时不冲。
    #[test]
    fn initialized_flushes_prompts_queued_while_connecting() {
        let submission = |text: &str| ComposerSubmission {
            text: text.into(),
            ..ComposerSubmission::default()
        };
        let initialized = || DriverEvent::Initialized {
            cli_session_id: Some("agy-1".into()),
            model: None,
            effort: None,
            permission_mode: None,
            models: Vec::new(),
            efforts: Vec::new(),
            commands: Vec::new(),
            skills: Vec::new(),
        };
        let mut st = new_state(AgentDriverKind::AgyAcp);
        reduce_event(&mut st, DriverEvent::Connecting);
        st.enqueue_prompt(submission("first"));
        let fx = reduce_event(&mut st, initialized());
        assert_eq!(st.status, AgentRunStatus::Idle);
        assert!(fx.flush_queue, "连上就发排队的那条");

        let mut paused = new_state(AgentDriverKind::AgyAcp);
        reduce_event(&mut paused, DriverEvent::Connecting);
        paused.enqueue_prompt(submission("restored"));
        paused.queue_paused = true;
        assert!(
            !reduce_event(&mut paused, initialized()).flush_queue,
            "暂停的队列不自动发"
        );

        let mut empty = new_state(AgentDriverKind::AgyAcp);
        reduce_event(&mut empty, DriverEvent::Connecting);
        assert!(!reduce_event(&mut empty, initialized()).flush_queue);
    }

    /// B9 E2E：新建会话后台握手失败。以前没有事件把「连接中」收回来，失败通知又另起了一个
    /// **进行中**的回合 —— 时间线挂着「运行中」+「正在发送给 Claude Code…」一直转，用户其实一条
    /// 消息都没发。现在：落到错误态、连接中排进队的消息停住；通知放进已收尾的回合；之后真发
    /// 消息另起回合，标题照样按首条消息起。
    #[test]
    fn connect_failure_settles_status_and_its_notice_does_not_open_a_running_turn() {
        let mut st = new_state(AgentDriverKind::ClaudeStream);
        reduce_event(&mut st, DriverEvent::Connecting);
        st.enqueue_prompt(ComposerSubmission {
            text: "连接中发的".into(),
            ..ComposerSubmission::default()
        });
        let fx = reduce_event(
            &mut st,
            DriverEvent::ConnectFailed {
                message: "claude control_request 超时".into(),
            },
        );
        assert_eq!(st.status, AgentRunStatus::Error, "不再挂着连接中");
        assert_eq!(
            st.last_error.as_ref().map(|e| e.code.as_str()),
            Some(CONNECT_FAILED_CODE)
        );
        assert!(st.queue_paused, "连接中排进队的消息停住，不悄悄发走");
        assert!(fx.persist_delta.thread_meta);
        assert!(st.turns.is_empty(), "只收状态，不往时间线里放东西");

        reduce_event(
            &mut st,
            DriverEvent::Notice {
                level: NoticeLevel::Error,
                text: "连接失败：启动 Claude Code 失败".into(),
            },
        );
        assert_eq!(st.turns.len(), 1);
        let holder = &st.turns[0];
        assert_ne!(
            holder.status,
            TurnStatus::InProgress,
            "没人发过消息，承载通知的回合不算在跑"
        );
        assert_eq!(holder.completed_at_ms, Some(holder.started_at_ms));
        assert!(matches!(
            holder.items.as_slice(),
            [TimelineItem::SystemNotice {
                action: Some(NoticeAction::Retry),
                ..
            }]
        ));

        // 真发消息：另起一个回合（不复用承载通知的那个），标题按首条消息起
        reduce_event(
            &mut st,
            DriverEvent::TurnStarted {
                turn_id: "optimistic-2".into(),
                user_submission: Some(ComposerSubmission {
                    text: "帮我看看这个仓库".into(),
                    ..ComposerSubmission::default()
                }),
                now_ms: 2000,
            },
        );
        assert_eq!(st.turns.len(), 2);
        assert_eq!(st.turns[1].status, TurnStatus::InProgress);
        assert_eq!(
            st.status,
            AgentRunStatus::Connecting,
            "错误态发消息照常热醒"
        );
        assert_eq!(st.title, "帮我看看这个仓库");

        // 已经连上 / 空闲时来的迟到失败不改状态
        let mut idle = new_state(AgentDriverKind::ClaudeStream);
        idle.status = AgentRunStatus::Idle;
        reduce_event(
            &mut idle,
            DriverEvent::ConnectFailed {
                message: "late".into(),
            },
        );
        assert_eq!(idle.status, AgentRunStatus::Idle);
        assert!(idle.last_error.is_none());
    }

    /// 握手时就报鉴权失效（还没有回合）：登录卡同样放进已收尾的回合，不画成在跑。
    #[test]
    fn auth_expired_before_any_turn_does_not_open_a_running_turn() {
        let mut st = new_state(AgentDriverKind::CodexAppServer);
        reduce_event(
            &mut st,
            DriverEvent::AuthExpired {
                message: "unauthorized".into(),
            },
        );
        assert_eq!(st.status, AgentRunStatus::Error);
        assert_eq!(st.turns.len(), 1);
        assert_ne!(st.turns[0].status, TurnStatus::InProgress);
    }

    /// B5 E2E：要完全访问被拒、出了警告之后改回别的档，警告就地改成说明（降为 Info，不带动作）；
    /// 没挂着警告时什么都不做，已经说明过的不再改。
    #[test]
    fn permission_fallback_warning_is_settled_in_place_when_another_mode_is_chosen() {
        let mut st = new_state(AgentDriverKind::ClaudeStream);
        let fx = reduce_event(
            &mut st,
            DriverEvent::PermissionFallbackSettled {
                text: "nothing".into(),
            },
        );
        assert!(!fx.content_changed, "没有警告时不动");
        reduce_event(
            &mut st,
            DriverEvent::StructuredNotice {
                level: NoticeLevel::Warning,
                kind: NoticeKind::PermissionFallback,
                text: "not started with Full access".into(),
                details: None,
                action: None,
            },
        );
        let fx = reduce_event(
            &mut st,
            DriverEvent::PermissionFallbackSettled {
                text: "back to Ask".into(),
            },
        );
        assert!(fx.content_changed);
        assert_eq!(fx.persist_delta.dirty_items.len(), 1);
        let notice = st.turns.last().unwrap().items.last().unwrap().clone();
        assert!(matches!(
            notice,
            TimelineItem::SystemNotice {
                level: NoticeLevel::Info,
                notice_kind: NoticeKind::PermissionFallback,
                action: None,
                ref text,
                ..
            } if text == "back to Ask"
        ));
        let fx = reduce_event(
            &mut st,
            DriverEvent::PermissionFallbackSettled {
                text: "again".into(),
            },
        );
        assert!(!fx.content_changed, "已经说明过的不再改");
        // 存库再读回来分类不丢
        let json = serde_json::to_string(&NoticeKind::PermissionFallback).unwrap();
        assert_eq!(
            serde_json::from_str::<NoticeKind>(&json).unwrap(),
            NoticeKind::PermissionFallback
        );
    }

    /// 本地库里还有没载入内存的更早历史时，驱动回推的（有损）历史一律不顶替本地回合，
    /// 也不能要求整段重写——那会把没载入的更早历史从库里删掉。
    #[test]
    fn driver_history_never_replaces_paged_local_turns() {
        let mut st = new_state(AgentDriverKind::CodexAppServer);
        st.turns = vec![plain_turn("t-40", 40), plain_turn("t-41", 41)];
        st.has_older_turns = true;
        let remote: Vec<_> = (1..=41).map(|s| plain_turn(&format!("t-{s}"), s)).collect();
        let fx = reduce_event(&mut st, history_loaded(remote));
        assert_eq!(st.turns.len(), 2);
        assert_eq!(st.turns[0].seq, 40);
        assert!(!fx.persist_delta.replace_all_turns);
        assert_eq!(st.cli_session_id.as_deref(), Some("thr-1"));
    }

    /// 全部在内存时：本地回合不比驱动少就保留本地（富信息），驱动历史严格更长才顶替。
    #[test]
    fn driver_history_replaces_only_when_strictly_longer_or_local_is_preview() {
        let mut st = new_state(AgentDriverKind::CodexAppServer);
        st.turns = vec![plain_turn("t-1", 1), plain_turn("t-2", 2)];
        let remote = vec![plain_turn("t-1", 1), plain_turn("t-2", 2)];
        let fx = reduce_event(&mut st, history_loaded(remote));
        assert!(!fx.persist_delta.replace_all_turns, "等长时保留本地富信息");
        assert_eq!(st.turns[0].items.len(), 1);

        let remote = (1..=3).map(|s| plain_turn(&format!("t-{s}"), s)).collect();
        let fx = reduce_event(&mut st, history_loaded(remote));
        assert!(fx.persist_delta.replace_all_turns);
        assert_eq!(st.turns.len(), 3);

        // 首屏占位回合（hist-*）总是让位给驱动历史
        let mut st = new_state(AgentDriverKind::CodexAppServer);
        st.turns = vec![plain_turn("hist-1", 1), plain_turn("hist-2", 2)];
        let remote = vec![plain_turn("t-1", 1), plain_turn("t-2", 2)];
        let fx = reduce_event(&mut st, history_loaded(remote));
        assert!(fx.persist_delta.replace_all_turns);
        assert_eq!(st.turns[1].id, "t-2");
    }

    #[test]
    fn turn_anchor_lands_on_last_turn_and_is_persisted() {
        let mut st = new_state(AgentDriverKind::ClaudeStream);
        st.turns = vec![plain_turn("optimistic-1", 1), plain_turn("optimistic-2", 2)];
        let fx = reduce_event(
            &mut st,
            DriverEvent::TurnAnchor {
                anchor: "uuid-2".into(),
            },
        );
        assert_eq!(st.turns[1].cli_anchor.as_deref(), Some("uuid-2"));
        assert_eq!(st.turns[0].cli_anchor, None);
        assert_eq!(fx.persist_delta.dirty_turns, vec![2]);
        // 同值重复不再标脏
        let fx = reduce_event(
            &mut st,
            DriverEvent::TurnAnchor {
                anchor: "uuid-2".into(),
            },
        );
        assert!(fx.persist_delta.dirty_turns.is_empty());
    }

    #[test]
    fn fork_anchor_per_driver() {
        let mut t = plain_turn("turn-abc", 3);
        assert_eq!(
            t.fork_anchor(AgentDriverKind::CodexAppServer),
            Some("turn-abc")
        );
        assert_eq!(t.fork_anchor(AgentDriverKind::ClaudeStream), None);
        t.cli_anchor = Some("uuid-3".into());
        assert_eq!(t.fork_anchor(AgentDriverKind::ClaudeStream), Some("uuid-3"));
        assert_eq!(t.fork_anchor(AgentDriverKind::AgyAcp), None);
        for placeholder in ["optimistic-3", "hist-3", ""] {
            t.id = placeholder.into();
            assert_eq!(t.fork_anchor(AgentDriverKind::CodexAppServer), None);
        }
    }

    /// 标题说的是问了什么：这次发送写进去的 `[Image #k]` 不进标题；只发了图时标题不动（R1#18）。
    #[test]
    fn auto_title_skips_this_sends_image_markers() {
        let start = |st: &mut AgentThreadState, text: &str| {
            reduce_event(
                st,
                DriverEvent::TurnStarted {
                    turn_id: "t1".into(),
                    user_submission: Some(ComposerSubmission {
                        text: text.into(),
                        attachments: vec![MessageAttachment::LocalImage {
                            path: "/a.png".into(),
                            name: "a.png".into(),
                        }],
                        steer: false,
                        reply_to: None,
                    }),
                    now_ms: 1000,
                },
            );
        };
        let mut st = new_state(AgentDriverKind::ClaudeStream);
        start(&mut st, "[Image #1] 看看这个报错");
        assert_eq!(st.title, "看看这个报错");

        let mut st = new_state(AgentDriverKind::ClaudeStream);
        let untitled = st.title.clone();
        start(&mut st, "[Image #1]");
        assert_eq!(st.title, untitled);
    }

    #[test]
    fn turn_lifecycle_emits_stop_and_flushes_queue() {
        let mut st = new_state(AgentDriverKind::ClaudeStream);
        st.enqueue_prompt(ComposerSubmission {
            text: "second prompt".into(),
            attachments: vec![],
            steer: false,
            reply_to: None,
        });

        let e1 = reduce_event(
            &mut st,
            DriverEvent::TurnStarted {
                turn_id: "t1".into(),
                user_submission: Some(ComposerSubmission {
                    text: "修复登录模块里面的 JWT 并发刷新竞态问题并且补充单元测试".into(),
                    attachments: vec![],
                    steer: false,
                    reply_to: None,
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
                started_at_ms: Some(1000),
                parent_tool_use_id: None,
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
                decision_reason: Some("Needs shell execution".into()),
                blocked_path: None,
                available_decisions: Vec::new(),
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
                summary_text: Some("Allowed PowerShell".into()),
                record: None,
            },
        );
        assert!(!st.needs_attention());
        assert_eq!(st.status_light(), crate::tree::StatusLight::AiWorking);
        assert!(st.turns[0].items.iter().any(|it| matches!(
            it,
            TimelineItem::SystemNotice {
                notice_kind: NoticeKind::ApprovalDecision,
                ..
            }
        )));
    }

    #[test]
    fn b3_stopping_with_pending_approval_leaves_cancelled_record_and_meta_merges() {
        let mut st = new_state(AgentDriverKind::ClaudeStream);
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
                name: "Read".into(),
                summary: "a.png".into(),
                input_json: "{}".into(),
                file_diff: None,
                started_at_ms: Some(1000),
                parent_tool_use_id: None,
            },
        );
        // 驱动补报看过的图片：并进 ToolCall.meta 且去重
        for _ in 0..2 {
            reduce_event(
                &mut st,
                DriverEvent::ToolMetaUpdated {
                    item_id: "tool-1".into(),
                    meta: ToolCallMeta {
                        output_images: vec!["C:/a.png".into()],
                        ..Default::default()
                    },
                },
            );
        }
        assert!(st.turns[0].items.iter().any(|it| matches!(
            it,
            TimelineItem::ToolCall { meta, .. } if meta.output_images == vec!["C:/a.png".to_string()]
        )));
        reduce_event(
            &mut st,
            DriverEvent::InteractionRequested(PendingInteraction::ToolApproval {
                request_id: "req-9".into(),
                tool_use_id: None,
                tool_name: "Bash".into(),
                title: "Allow Bash?".into(),
                detail: ApprovalDetail::Command {
                    command: "rm -rf target".into(),
                    cwd: None,
                    reason: None,
                },
                suggestions: vec![],
                decision_reason: None,
                blocked_path: None,
                available_decisions: Vec::new(),
            }),
        );
        reduce_event(
            &mut st,
            DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Interrupted,
                error: None,
                cost_usd: None,
                now_ms: 5000,
            },
        );
        assert!(st.pending_interactions.is_empty());
        let record = st.turns[0].items.iter().find_map(|it| match it {
            TimelineItem::SystemNotice {
                record: Some(r), ..
            } => Some(r.clone()),
            _ => None,
        });
        assert_eq!(
            record,
            Some(InteractionRecord::Approval {
                tone: ApprovalRecordTone::Cancelled,
                tool: "Bash".into(),
                detail: Some("rm -rf target".into()),
                reason: None,
                said: None,
                at_ms: Some(5000),
            })
        );
    }

    #[test]
    fn p0_4_reconcile_interrupted_on_load_marks_turns_and_tools_and_adds_continue_notice() {
        let mut st = new_state(AgentDriverKind::ClaudeStream);
        reduce_event(
            &mut st,
            DriverEvent::TurnStarted {
                turn_id: "t1".into(),
                user_submission: Some(ComposerSubmission {
                    text: "run build".into(),
                    attachments: vec![],
                    steer: false,
                    reply_to: None,
                }),
                now_ms: 1000,
            },
        );
        reduce_event(
            &mut st,
            DriverEvent::ToolStarted {
                item_id: "tool-1".into(),
                name: "Bash".into(),
                summary: "cargo build".into(),
                input_json: "{}".into(),
                file_diff: None,
                started_at_ms: Some(1100),
                parent_tool_use_id: None,
            },
        );
        assert!(reconcile_interrupted_on_load(&mut st));
        assert_eq!(st.status, AgentRunStatus::Detached);
        assert_eq!(st.turns[0].status, TurnStatus::Interrupted);
        assert!(matches!(
            &st.turns[0].items[1],
            TimelineItem::ToolCall {
                status: ToolStatus::Interrupted,
                ..
            }
        ));
        assert!(st.turns[0].items.iter().any(|it| matches!(
            it,
            TimelineItem::SystemNotice {
                notice_kind: NoticeKind::InterruptedOnRestart,
                action: Some(NoticeAction::Continue),
                ..
            }
        )));
        // 幂等性：再次调用不重复插通知
        assert!(!reconcile_interrupted_on_load(&mut st));
    }

    #[test]
    fn interrupted_turn_does_not_flush_queue_and_graceful_exit_stays_detached() {
        let mut st = new_state(AgentDriverKind::ClaudeStream);
        st.enqueue_prompt(ComposerSubmission {
            text: "queued".into(),
            attachments: vec![],
            steer: false,
            reply_to: None,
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

    fn start_turn(st: &mut AgentThreadState) {
        reduce_event(
            st,
            DriverEvent::TurnStarted {
                turn_id: "t1".into(),
                user_submission: None,
                now_ms: 1000,
            },
        );
    }

    fn start_tool(st: &mut AgentThreadState, id: &str) {
        reduce_event(
            st,
            DriverEvent::ToolStarted {
                item_id: id.into(),
                name: "Bash".into(),
                summary: "cargo build".into(),
                input_json: "{}".into(),
                file_diff: None,
                started_at_ms: Some(1000),
                parent_tool_use_id: None,
            },
        );
    }

    fn tool_status(st: &AgentThreadState, id: &str) -> ToolStatus {
        st.turns
            .iter()
            .flat_map(|t| &t.items)
            .find_map(|it| match it {
                TimelineItem::ToolCall {
                    id: tid, status, ..
                } if tid == id => Some(*status),
                _ => None,
            })
            .expect("tool item")
    }

    fn start_background_agent(st: &mut AgentThreadState, id: &str) {
        reduce_event(
            st,
            DriverEvent::ToolStarted {
                item_id: id.into(),
                name: "Agent".into(),
                summary: "Return function names".into(),
                input_json: "{}".into(),
                file_diff: None,
                started_at_ms: Some(1000),
                parent_tool_use_id: None,
            },
        );
        reduce_event(
            st,
            DriverEvent::ToolMetaUpdated {
                item_id: id.into(),
                meta: ToolCallMeta {
                    subagent: SubagentMeta {
                        background: true,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            },
        );
        // 发起即返回：驱动把「Async agent launched」当成仍在运行
        reduce_event(
            st,
            DriverEvent::ToolCompleted {
                item_id: id.into(),
                output_text: None,
                file_diff: None,
                status: ToolStatus::Running,
                exit_code: None,
                duration_ms: None,
            },
        );
    }

    /// 后台子代理：回合收尾不结算它；几个回合之后到的收尾（任务通知）照样并回原来那一行；
    /// 进程退出时还没收尾的记「中断」。
    #[test]
    fn background_subagent_outlives_its_turn_and_settles_on_notification() {
        let mut st = new_state(AgentDriverKind::ClaudeStream);
        start_turn(&mut st);
        start_background_agent(&mut st, "bg-1");
        start_tool(&mut st, "fg-1");
        reduce_event(
            &mut st,
            DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Completed,
                error: None,
                cost_usd: None,
                now_ms: 2000,
            },
        );
        assert_eq!(tool_status(&st, "bg-1"), ToolStatus::Running);
        assert_eq!(tool_status(&st, "fg-1"), ToolStatus::Completed);

        // 用户又发了一轮；后台子代理的收尾落在之后
        reduce_event(
            &mut st,
            DriverEvent::TurnStarted {
                turn_id: "t2".into(),
                user_submission: None,
                now_ms: 3000,
            },
        );
        reduce_event(
            &mut st,
            DriverEvent::ToolCompleted {
                item_id: "bg-1".into(),
                output_text: Some("add\nsub".into()),
                file_diff: None,
                status: ToolStatus::Completed,
                exit_code: None,
                duration_ms: Some(5447),
            },
        );
        let first_turn_bg = st.turns[0].items.iter().find_map(|it| match it {
            TimelineItem::ToolCall {
                id,
                output_text,
                duration_ms,
                status,
                ..
            } if id == "bg-1" => Some((output_text.clone(), *duration_ms, *status)),
            _ => None,
        });
        assert_eq!(
            first_turn_bg,
            Some(("add\nsub".to_string(), Some(5447), ToolStatus::Completed))
        );

        // 另一个后台子代理没等到通知，进程就退了
        start_background_agent(&mut st, "bg-2");
        reduce_event(
            &mut st,
            DriverEvent::ProcessExited {
                graceful: true,
                exit_code: Some(0),
                stderr_tail: None,
            },
        );
        assert_eq!(tool_status(&st, "bg-2"), ToolStatus::Interrupted);
        assert_eq!(tool_status(&st, "bg-1"), ToolStatus::Completed);
    }

    /// Stop 收尾：还在跑的调用记「中断」，已被拒的保持「被拒」，二者不混。
    #[test]
    fn stop_marks_running_tools_interrupted_and_keeps_denied_ones() {
        let mut st = new_state(AgentDriverKind::CodexAppServer);
        start_turn(&mut st);
        start_tool(&mut st, "denied");
        reduce_event(
            &mut st,
            DriverEvent::ToolCompleted {
                item_id: "denied".into(),
                output_text: None,
                file_diff: None,
                status: ToolStatus::Denied,
                exit_code: None,
                duration_ms: None,
            },
        );
        // 驱动随后回报的 cancelled / failed 是拒绝的后果，不改写「被拒」
        reduce_event(
            &mut st,
            DriverEvent::ToolCompleted {
                item_id: "denied".into(),
                output_text: Some("rejected".into()),
                file_diff: None,
                status: ToolStatus::Interrupted,
                exit_code: None,
                duration_ms: None,
            },
        );
        assert_eq!(tool_status(&st, "denied"), ToolStatus::Denied);
        start_tool(&mut st, "running");
        reduce_event(
            &mut st,
            DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Interrupted,
                error: None,
                cost_usd: None,
                now_ms: 2000,
            },
        );
        assert_eq!(tool_status(&st, "denied"), ToolStatus::Denied);
        assert_eq!(tool_status(&st, "running"), ToolStatus::Interrupted);

        // 失败收尾仍记失败
        let mut st = new_state(AgentDriverKind::CodexAppServer);
        start_turn(&mut st);
        start_tool(&mut st, "running");
        reduce_event(
            &mut st,
            DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Failed,
                error: None,
                cost_usd: None,
                now_ms: 2000,
            },
        );
        assert_eq!(tool_status(&st, "running"), ToolStatus::Failed);
    }

    /// 子代理的思考与正文带上 Task 归属；与主线交错时主回复只含主线正文。
    #[test]
    fn subagent_content_is_attributed_to_its_task_call() {
        let mut st = new_state(AgentDriverKind::ClaudeStream);
        start_turn(&mut st);
        reduce_event(
            &mut st,
            DriverEvent::TextDelta {
                item_id: "main-1".into(),
                delta: "Main ".into(),
            },
        );
        reduce_event(
            &mut st,
            DriverEvent::SubagentContent {
                parent_tool_use_id: "task-1".into(),
                event: Box::new(DriverEvent::TextDelta {
                    item_id: "sub-1".into(),
                    delta: "sub text".into(),
                }),
            },
        );
        reduce_event(
            &mut st,
            DriverEvent::SubagentContent {
                parent_tool_use_id: "task-1".into(),
                event: Box::new(DriverEvent::ThinkingDelta {
                    item_id: "sub-th".into(),
                    delta: "sub thinking".into(),
                }),
            },
        );
        reduce_event(
            &mut st,
            DriverEvent::TextDelta {
                item_id: "main-1".into(),
                delta: "reply".into(),
            },
        );
        reduce_event(
            &mut st,
            DriverEvent::SubagentContent {
                parent_tool_use_id: "task-1".into(),
                event: Box::new(DriverEvent::TextReplaced {
                    item_id: "sub-1".into(),
                    markdown: "sub text final".into(),
                    finished: true,
                }),
            },
        );
        let items = &st.turns[0].items;
        let main: Vec<&str> = items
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
        assert_eq!(main, vec!["Main reply"]);
        let sub: Vec<_> = items.iter().filter(|it| it.is_subagent_prose()).collect();
        assert_eq!(sub.len(), 2);
        assert!(sub.iter().all(|it| it.subagent_parent() == Some("task-1")));
        assert!(items.iter().any(|it| matches!(
            it,
            TimelineItem::AssistantText { markdown, finished: true, parent_tool_use_id: Some(_), .. }
                if markdown == "sub text final"
        )));
        let (_, final_idx) = crate::agent_session::split_turn_work_and_answer(items);
        assert!(matches!(
            &items[final_idx.unwrap()],
            TimelineItem::AssistantText { markdown, .. } if markdown == "Main reply"
        ));
    }

    /// 额度用尽不是未登录：分类为 QuotaExceeded + 继续，提醒级别；旧库里挂着 SignIn 的也纠正。
    #[test]
    fn quota_errors_are_not_sign_in() {
        for msg in [
            "You've hit your usage limit. Upgrade or try again later.",
            "insufficient_quota: You exceeded your current quota",
            "Your credit balance is too low",
        ] {
            let err = AgentErrorInfo {
                code: String::new(),
                message: msg.into(),
                auth_required: false,
            };
            assert_eq!(
                classify_error_notice(&err),
                (NoticeKind::QuotaExceeded, Some(NoticeAction::Continue)),
                "{msg}"
            );
        }

        let mut st = new_state(AgentDriverKind::CodexAppServer);
        start_turn(&mut st);
        reduce_event(
            &mut st,
            DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Failed,
                error: Some(AgentErrorInfo {
                    code: "usage_limit_reached".into(),
                    message: "usage limit reached".into(),
                    auth_required: false,
                }),
                cost_usd: None,
                now_ms: 2000,
            },
        );
        assert!(st.turns[0].items.iter().any(|it| matches!(
            it,
            TimelineItem::SystemNotice {
                level: NoticeLevel::Warning,
                notice_kind: NoticeKind::QuotaExceeded,
                action: Some(NoticeAction::Continue),
                ..
            }
        )));
        assert_ne!(st.status, AgentRunStatus::Error);

        assert_eq!(
            effective_notice_action(
                NoticeKind::QuotaExceeded,
                NoticeLevel::Error,
                Some(NoticeAction::SignIn)
            ),
            Some(NoticeAction::Continue)
        );
        assert_eq!(
            effective_notice_action(NoticeKind::AuthRequired, NoticeLevel::AuthRequired, None),
            Some(NoticeAction::SignIn)
        );
        assert_eq!(
            effective_notice_action(NoticeKind::Generic, NoticeLevel::Error, None),
            None
        );
    }

    #[test]
    fn tool_categories_classify_readonly_vs_edit() {
        assert!(classify_tool_category("Read").is_collapsible_readonly());
        assert!(classify_tool_category("Grep").is_collapsible_readonly());
        assert!(classify_tool_category("Glob").is_collapsible_readonly());
        // orca 把 Glob 归搜索（`native-chat-tool-icon.ts` CATEGORY_BY_ROW_WORD）
        assert_eq!(classify_tool_category("Glob"), ToolCategory::Search);
        assert_eq!(classify_tool_category("view_image"), ToolCategory::Read);
        assert_eq!(classify_tool_category("list_dir"), ToolCategory::ListFiles);
        assert_eq!(classify_tool_category("WebFetch"), ToolCategory::Web);
        assert_eq!(classify_tool_category("webSearch"), ToolCategory::Web);
        assert_eq!(classify_tool_category("TodoWrite"), ToolCategory::Todo);
        assert_eq!(classify_tool_category("TaskCreate"), ToolCategory::Todo);
        assert_eq!(classify_tool_category("TaskUpdate"), ToolCategory::Todo);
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
                        is_default: false,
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
                        is_default: false,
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
        assert_eq!(
            agy.display_model_label().as_deref(),
            Some("Gemini 4 Hydrogen")
        );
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

    /// 12-10 E2E：重启后还没唤醒的 Claude 会话（目录为空）模型名显示原始 ID。
    #[test]
    fn 目录为空时_claude_模型按家族显示友好名() {
        let mut st = new_state(AgentDriverKind::ClaudeStream);
        for (raw, shown) in [
            ("claude-haiku-5-5", "Haiku"),
            ("claude-opus-5-5[1m]", "Opus"),
            ("sonnet", "Sonnet"),
            ("claude-fable-5", "Fable"),
            ("claude-3-5-haiku-20241022", "claude-3-5-haiku-20241022"),
            ("gpt-5.6", "gpt-5.6"),
        ] {
            st.model = Some(raw.into());
            assert_eq!(st.display_model_label().as_deref(), Some(shown), "{raw}");
        }
    }

    #[test]
    fn coalesce_merges_adjacent_same_item_deltas_preserving_boundaries() {
        let coalesced = coalesce_driver_events(vec![
            DriverEvent::TextDelta {
                item_id: "m1".into(),
                delta: "Hel".into(),
            },
            DriverEvent::TextDelta {
                item_id: "m1".into(),
                delta: "lo".into(),
            },
            DriverEvent::TextDelta {
                item_id: "m2".into(),
                delta: "!".into(),
            },
            DriverEvent::ThinkingDelta {
                item_id: "th1".into(),
                delta: "a".into(),
            },
            DriverEvent::ThinkingDelta {
                item_id: "th1".into(),
                delta: "b".into(),
            },
            DriverEvent::ToolOutputDelta {
                item_id: "t1".into(),
                delta: "out1\n".into(),
            },
            DriverEvent::ToolOutputDelta {
                item_id: "t1".into(),
                delta: "out2\n".into(),
            },
        ]);
        assert_eq!(coalesced.len(), 4);
        assert_eq!(
            coalesced[0],
            DriverEvent::TextDelta {
                item_id: "m1".into(),
                delta: "Hello".into(),
            }
        );
        assert_eq!(
            coalesced[2],
            DriverEvent::ThinkingDelta {
                item_id: "th1".into(),
                delta: "ab".into(),
            }
        );
        assert_eq!(
            coalesced[3],
            DriverEvent::ToolOutputDelta {
                item_id: "t1".into(),
                delta: "out1\nout2\n".into(),
            }
        );
    }

    #[test]
    fn optimistic_cold_turn_transitions_connecting_to_working_on_initialized() {
        let mut st = new_state(AgentDriverKind::CodexAppServer);
        assert_eq!(st.status, AgentRunStatus::Detached);

        let e1 = reduce_event(
            &mut st,
            DriverEvent::TurnStarted {
                turn_id: "optimistic-1".into(),
                user_submission: Some(ComposerSubmission {
                    text: "hello".into(),
                    attachments: vec![],
                    steer: false,
                    reply_to: None,
                }),
                now_ms: 1000,
            },
        );
        assert_eq!(st.status, AgentRunStatus::Connecting);
        assert_eq!(st.turns.len(), 1);
        assert_eq!(e1.persist_delta.dirty_turns, vec![1]);
        assert_eq!(e1.persist_delta.dirty_items, vec![(1, 0)]);

        reduce_event(
            &mut st,
            DriverEvent::Initialized {
                cli_session_id: Some("thr-1".into()),
                model: None,
                effort: None,
                permission_mode: None,
                models: vec![],
                efforts: vec![],
                commands: vec![],
                skills: vec![],
            },
        );
        assert_eq!(
            st.status,
            AgentRunStatus::Working,
            "存在进行中乐观回合时 Initialized 应进入 Working 而非覆盖为 Idle"
        );
    }

    #[test]
    fn tool_event_marks_only_touched_item_dirty() {
        let mut st = new_state(AgentDriverKind::ClaudeStream);
        for seq in 1..=5u64 {
            st.turns.push(AgentTurn {
                id: format!("t-{seq}"),
                seq,
                status: TurnStatus::Completed,
                started_at_ms: 1000,
                completed_at_ms: Some(2000),
                items: vec![TimelineItem::UserMessage {
                    id: format!("u-{seq}"),
                    text: "hi".into(),
                    attachments: vec![],
                    reply_to: None,
                }],
                turn_diff: None,
                cost_usd: None,
                cli_anchor: None,
            });
        }
        reduce_event(
            &mut st,
            DriverEvent::TurnStarted {
                turn_id: "t-6".into(),
                user_submission: Some(ComposerSubmission {
                    text: "next".into(),
                    attachments: vec![],
                    steer: false,
                    reply_to: None,
                }),
                now_ms: 3000,
            },
        );
        let eff = reduce_event(
            &mut st,
            DriverEvent::ToolStarted {
                item_id: "tool-x".into(),
                name: "Read".into(),
                summary: "Cargo.toml".into(),
                input_json: "{}".into(),
                file_diff: None,
                started_at_ms: Some(3100),
                parent_tool_use_id: None,
            },
        );
        assert!(eff.persist_dirty);
        assert!(!eff.persist_delta.replace_all_turns);
        assert!(!eff.persist_delta.thread_meta);
        assert!(eff.persist_delta.dirty_turns.is_empty());
        assert_eq!(eff.persist_delta.dirty_items, vec![(6, 1)]);
    }

    fn notice_kinds(st: &AgentThreadState) -> Vec<NoticeKind> {
        st.turns
            .last()
            .unwrap()
            .items
            .iter()
            .filter_map(|item| match item {
                TimelineItem::SystemNotice { notice_kind, .. } => Some(*notice_kind),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn codex_鉴权失效后回合失败不再推第二张登录卡() {
        let mut st = new_state(AgentDriverKind::CodexAppServer);
        start_turn(&mut st);
        reduce_event(
            &mut st,
            DriverEvent::AuthExpired {
                message: "unauthorized".into(),
            },
        );
        reduce_event(
            &mut st,
            DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Failed,
                error: Some(AgentErrorInfo {
                    code: "unauthorized".into(),
                    message: "unauthorized".into(),
                    auth_required: true,
                }),
                cost_usd: None,
                now_ms: 2000,
            },
        );
        assert_eq!(notice_kinds(&st), vec![NoticeKind::AuthRequired]);
        assert_eq!(st.status, AgentRunStatus::Error);

        // 没先报 AuthExpired 的回合照常推一张
        let mut st = new_state(AgentDriverKind::CodexAppServer);
        start_turn(&mut st);
        reduce_event(
            &mut st,
            DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Failed,
                error: Some(AgentErrorInfo {
                    code: "unauthorized".into(),
                    message: "unauthorized".into(),
                    auth_required: true,
                }),
                cost_usd: None,
                now_ms: 2000,
            },
        );
        assert_eq!(notice_kinds(&st), vec![NoticeKind::AuthRequired]);
    }

    #[test]
    fn 限流重试记结构化状态且流式恢复或回合结束时清空() {
        let mut st = new_state(AgentDriverKind::ClaudeStream);
        start_turn(&mut st);
        reduce_event(
            &mut st,
            DriverEvent::RateLimited {
                message: "  529 Overloaded  ".into(),
                retry_attempt: Some(2),
                max_attempts: Some(10),
                details: None,
                retry_at_ms: Some(9_000),
                server_busy: true,
            },
        );
        assert_eq!(
            st.rate_limit_retry,
            Some(RateLimitRetry {
                attempt: Some(2),
                max_attempts: Some(10),
                retry_at_ms: Some(9_000),
                server_busy: true,
                raw_message: Some("529 Overloaded".into()),
            })
        );
        assert!(st.rate_limit_banner.is_some());
        // 正文恢复：重试成功，活动行回到 Working
        reduce_event(
            &mut st,
            DriverEvent::TextDelta {
                item_id: "a1".into(),
                delta: "hi".into(),
            },
        );
        assert_eq!(st.rate_limit_retry, None);
        assert_eq!(st.rate_limit_banner, None);

        reduce_event(
            &mut st,
            DriverEvent::RateLimited {
                message: "x".repeat(400),
                retry_attempt: None,
                max_attempts: None,
                details: None,
                retry_at_ms: None,
                server_busy: false,
            },
        );
        let raw = st
            .rate_limit_retry
            .as_ref()
            .unwrap()
            .raw_message
            .clone()
            .unwrap();
        assert_eq!(raw.chars().count(), RETRY_RAW_MESSAGE_MAX + 1);
        reduce_event(
            &mut st,
            DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Completed,
                error: None,
                cost_usd: None,
                now_ms: 3000,
            },
        );
        assert_eq!(st.rate_limit_retry, None);
    }

    #[test]
    fn 压缩中状态随事件开关且回合结束兜底清空() {
        let mut st = new_state(AgentDriverKind::ClaudeStream);
        start_turn(&mut st);
        let eff = reduce_event(&mut st, DriverEvent::Compacting { active: true });
        assert!(st.compacting);
        assert!(eff.content_changed);
        let eff = reduce_event(&mut st, DriverEvent::Compacting { active: true });
        assert!(!eff.content_changed, "重复的同值事件不触发重绘");
        reduce_event(&mut st, DriverEvent::Compacting { active: false });
        assert!(!st.compacting);

        reduce_event(&mut st, DriverEvent::Compacting { active: true });
        reduce_event(
            &mut st,
            DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Interrupted,
                error: None,
                cost_usd: None,
                now_ms: 3000,
            },
        );
        assert!(!st.compacting);

        // 重启修复也清掉压缩中
        st.compacting = true;
        assert!(reconcile_interrupted_on_load(&mut st));
        assert!(!st.compacting);
    }

    #[test]
    fn 同一次压缩的两条收尾只留一条分隔行() {
        let mut st = new_state(AgentDriverKind::CodexAppServer);
        start_turn(&mut st);
        let compacted = |details: Option<&str>| DriverEvent::StructuredNotice {
            level: NoticeLevel::Info,
            kind: NoticeKind::ContextCompacted,
            text: "Context compacted".into(),
            details: details.map(String::from),
            action: None,
        };
        reduce_event(&mut st, compacted(None));
        reduce_event(&mut st, compacted(Some(r#"{"preTokens":1000}"#)));
        assert_eq!(notice_kinds(&st), vec![NoticeKind::ContextCompacted]);
        let details = st.turns[0].items.iter().find_map(|item| match item {
            TimelineItem::SystemNotice { details, .. } => details.clone(),
            _ => None,
        });
        assert_eq!(details.as_deref(), Some(r#"{"preTokens":1000}"#));
        // 中间隔了别的内容就是新的一次压缩
        reduce_event(
            &mut st,
            DriverEvent::TextDelta {
                item_id: "a1".into(),
                delta: "x".into(),
            },
        );
        reduce_event(&mut st, compacted(None));
        assert_eq!(
            notice_kinds(&st),
            vec![NoticeKind::ContextCompacted, NoticeKind::ContextCompacted]
        );
    }

    #[test]
    fn 发送失败的回合推投递失败通知而不是通用错误卡() {
        let mut st = new_state(AgentDriverKind::ClaudeStream);
        start_turn(&mut st);
        reduce_event(
            &mut st,
            DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Failed,
                error: Some(AgentErrorInfo {
                    code: SEND_FAILED_CODE.into(),
                    message: "发送失败: connection refused".into(),
                    auth_required: false,
                }),
                cost_usd: None,
                now_ms: 2000,
            },
        );
        let notice = st.turns[0]
            .items
            .iter()
            .find_map(|item| match item {
                TimelineItem::SystemNotice {
                    notice_kind,
                    level,
                    action,
                    ..
                } => Some((*notice_kind, *level, *action)),
                _ => None,
            })
            .unwrap();
        assert_eq!(notice, (NoticeKind::SendFailed, NoticeLevel::Error, None));
    }

    #[test]
    fn 通知分类反序列化宽容未知值读成通用() {
        let kind: NoticeKind = serde_json::from_str("\"contextCompacted\"").unwrap();
        assert_eq!(kind, NoticeKind::ContextCompacted);
        let kind: NoticeKind = serde_json::from_str("\"sendFailed\"").unwrap();
        assert_eq!(kind, NoticeKind::SendFailed);
        let kind: NoticeKind = serde_json::from_str("\"somethingFromTheFuture\"").unwrap();
        assert_eq!(kind, NoticeKind::Generic);
        assert_eq!(
            serde_json::to_string(&NoticeKind::ContextCleared).unwrap(),
            "\"contextCleared\""
        );
        // 回复引用的跳转键可缺省，旧数据照读
        let quote: ReplyQuote =
            serde_json::from_str(r#"{"author":"assistant","excerpt":"x"}"#).unwrap();
        assert_eq!(quote.message_id, None);
        assert!(!serde_json::to_string(&quote).unwrap().contains("messageId"));
    }

    fn started(text: &str, now_ms: i64) -> DriverEvent {
        DriverEvent::TurnStarted {
            turn_id: format!("t-{now_ms}"),
            user_submission: Some(ComposerSubmission {
                text: text.into(),
                ..ComposerSubmission::default()
            }),
            now_ms,
        }
    }

    fn completed(outcome: TurnOutcome, now_ms: i64) -> DriverEvent {
        DriverEvent::TurnCompleted {
            outcome,
            error: None,
            cost_usd: None,
            now_ms,
        }
    }

    fn notices(st: &AgentThreadState) -> Vec<(String, Option<String>)> {
        st.turns
            .iter()
            .flat_map(|t| t.items.iter())
            .filter_map(|it| match it {
                TimelineItem::SystemNotice { text, details, .. } => {
                    Some((text.clone(), details.clone()))
                }
                _ => None,
            })
            .collect()
    }

    /// R5#7：Claude `/goal` 只有合成回复，完成靠推断；检查记次数、回合收尾汇成一行。
    #[test]
    fn claude_目标_设定_检查_推断完成与重新打开() {
        let mut st = new_state(AgentDriverKind::ClaudeStream);
        reduce_event(&mut st, started("/goal 全绿", 2_000));
        let fx = reduce_event(
            &mut st,
            DriverEvent::ClaudeGoalReported {
                objective: Some("全绿".into()),
                now_ms: 2_100,
            },
        );
        assert!(fx.persist_delta.thread_meta, "目标落盘");
        let goal = st.thread_goal.clone().unwrap();
        assert_eq!(goal.status, ThreadGoalStatus::Active);
        // 光秃秃的 /goal 回合：模型没干活，不结算
        reduce_event(&mut st, completed(TurnOutcome::Completed, 2_500));
        assert_eq!(
            st.thread_goal.as_ref().unwrap().status,
            ThreadGoalStatus::Active
        );

        // 模型干活的回合里来了两次检查
        reduce_event(&mut st, started("继续", 10_000));
        reduce_event(
            &mut st,
            DriverEvent::TextDelta {
                item_id: "a1".into(),
                delta: "在修".into(),
            },
        );
        for reason in ["lint 还红", "测试还差一个"] {
            reduce_event(
                &mut st,
                DriverEvent::StopHookFeedback {
                    text: format!("Stop hook feedback:\n[全绿]: {reason}"),
                },
            );
        }
        let goal = st.thread_goal.as_ref().unwrap();
        assert_eq!((goal.checks, goal.turn_checks), (2, 2));
        reduce_event(&mut st, completed(TurnOutcome::Completed, 25_000));
        let goal = st.thread_goal.as_ref().unwrap();
        assert_eq!(
            goal.status,
            ThreadGoalStatus::Complete,
            "干净收尾 = Stop hook 放行"
        );
        assert_eq!(goal.time_used_seconds, 15, "从回合开始算到收尾");
        assert_eq!(goal.turn_checks, 0);
        assert_eq!(
            notices(&st).last().cloned(),
            Some((
                "2 goal checks".to_string(),
                Some("测试还差一个".to_string())
            ))
        );
        // 之后又来一次本目标的检查：完成被推翻，重新打开
        reduce_event(
            &mut st,
            DriverEvent::StopHookFeedback {
                text: "Stop hook feedback:\n[全绿]: 还有一个失败".into(),
            },
        );
        assert_eq!(
            st.thread_goal.as_ref().unwrap().status,
            ThreadGoalStatus::Active
        );
        // 清掉：攒着的那次检查先汇总
        reduce_event(
            &mut st,
            DriverEvent::ClaudeGoalReported {
                objective: None,
                now_ms: 30_000,
            },
        );
        assert_eq!(st.thread_goal, None);
        assert_eq!(notices(&st).last().unwrap().0, "1 goal check");
    }

    #[test]
    fn 被打断或后台子代理还在跑时不算完成_别的_stop_hook_反馈照常显示() {
        let mut st = new_state(AgentDriverKind::ClaudeStream);
        st.thread_goal = Some(ThreadGoal::new_active("x", 1_000));
        reduce_event(&mut st, started("做", 2_000));
        reduce_event(
            &mut st,
            DriverEvent::TextDelta {
                item_id: "a1".into(),
                delta: "…".into(),
            },
        );
        reduce_event(&mut st, completed(TurnOutcome::Interrupted, 4_000));
        assert_eq!(
            st.thread_goal.as_ref().unwrap().status,
            ThreadGoalStatus::Active
        );
        assert_eq!(st.thread_goal.as_ref().unwrap().time_used_seconds, 2);

        reduce_event(
            &mut st,
            DriverEvent::StopHookFeedback {
                text: "Stop hook feedback:\n[lint]: 有警告".into(),
            },
        );
        assert_eq!(st.thread_goal.as_ref().unwrap().checks, 0);
        assert_eq!(
            notices(&st).last().cloned(),
            Some((
                "Stop hook feedback".to_string(),
                Some("[lint]: 有警告".to_string())
            ))
        );
    }

    /// R4#22：异步提问记下来（同一条消息只记一次），用户发消息 / 打断 / 跳过时收起。
    #[test]
    fn 异步提问_发消息打断跳过都收起() {
        use crate::agent_session::AsyncQuestion;
        let ask = |item: &str| DriverEvent::AsyncQuestionsAsked {
            item_id: item.into(),
            questions: vec![AsyncQuestion {
                title: "用哪个？".into(),
                options: vec!["A".into(), "B".into()],
            }],
        };
        let mut st = new_state(AgentDriverKind::CodexAppServer);
        reduce_event(&mut st, started("做", 1_000));
        let fx = reduce_event(&mut st, ask("m1"));
        assert!(fx.persist_delta.thread_meta && fx.structural_changed);
        reduce_event(&mut st, ask("m1"));
        assert_eq!(st.async_questions.len(), 1, "同一条消息重复报只记一次");
        reduce_event(&mut st, completed(TurnOutcome::Completed, 2_000));
        assert_eq!(st.async_questions.len(), 1, "回合照常收尾，提问还在");
        // agent 自己开的回合（没有用户消息）不算作答
        reduce_event(
            &mut st,
            DriverEvent::TurnStarted {
                turn_id: "t-auto".into(),
                user_submission: None,
                now_ms: 3_000,
            },
        );
        assert_eq!(st.async_questions.len(), 1);
        reduce_event(&mut st, completed(TurnOutcome::Completed, 3_500));
        reduce_event(&mut st, started("> 用哪个？\n\nA", 4_000));
        assert!(st.async_questions.is_empty(), "用户发了消息就算答过");

        reduce_event(&mut st, ask("m2"));
        reduce_event(&mut st, completed(TurnOutcome::Interrupted, 5_000));
        assert!(st.async_questions.is_empty(), "打断收起");

        reduce_event(&mut st, ask("m3"));
        let fx = reduce_event(&mut st, DriverEvent::AsyncQuestionsDismissed);
        assert!(
            st.async_questions.is_empty() && fx.persist_delta.thread_meta,
            "跳过收起并落盘"
        );
    }

    /// R1#42：回合结束后到的建议记下（不落库），回合进行中到的不算，新回合 / 关设置时作废。
    #[test]
    fn 提示建议_只收闲着时到的_新回合作废() {
        use crate::agent_session::PromptSuggestion;
        let guess = |text: &str| {
            DriverEvent::PromptSuggestion(PromptSuggestion {
                id: format!("u-{text}"),
                text: text.into(),
            })
        };
        let mut st = new_state(AgentDriverKind::ClaudeStream);
        reduce_event(&mut st, started("做", 1_000));
        reduce_event(&mut st, guess("太早"));
        assert!(st.prompt_suggestion.is_none(), "回合进行中到的不算");
        reduce_event(&mut st, completed(TurnOutcome::Completed, 2_000));
        let fx = reduce_event(&mut st, guess("跑一下测试"));
        assert_eq!(st.prompt_suggestion.as_ref().unwrap().text, "跑一下测试");
        assert!(
            fx.content_changed && !fx.persist_delta.thread_meta,
            "不落库"
        );
        reduce_event(&mut st, started("别的", 3_000));
        assert!(st.prompt_suggestion.is_none(), "新回合作废");
        reduce_event(&mut st, completed(TurnOutcome::Completed, 4_000));
        reduce_event(&mut st, guess("提交"));
        let fx = reduce_event(&mut st, DriverEvent::PromptSuggestionCleared);
        assert!(st.prompt_suggestion.is_none() && fx.content_changed);
    }

    #[test]
    fn codex_目标快照_同一目标保留检查记录() {
        let mut st = new_state(AgentDriverKind::CodexAppServer);
        let mut goal = ThreadGoal::new_active("ship", 1_000);
        goal.checks = 3;
        st.thread_goal = Some(goal);
        let mut paused = ThreadGoal::new_active("ship", 2_000);
        paused.status = ThreadGoalStatus::Paused;
        let fx = reduce_event(
            &mut st,
            DriverEvent::ThreadGoalUpdated { goal: Some(paused) },
        );
        assert!(fx.structural_changed && fx.persist_delta.thread_meta);
        let goal = st.thread_goal.as_ref().unwrap();
        assert_eq!((goal.status, goal.checks), (ThreadGoalStatus::Paused, 3));
        // Codex 的用时由它自己报，回合收尾不动
        reduce_event(&mut st, started("x", 3_000));
        reduce_event(&mut st, completed(TurnOutcome::Completed, 9_000));
        assert_eq!(
            st.thread_goal.as_ref().unwrap().status,
            ThreadGoalStatus::Paused
        );
        reduce_event(&mut st, DriverEvent::ThreadGoalUpdated { goal: None });
        assert_eq!(st.thread_goal, None);
        let fx = reduce_event(&mut st, DriverEvent::ThreadGoalUpdated { goal: None });
        assert!(!fx.structural_changed, "没变化不重绘");
    }

    #[test]
    fn agent换了工作目录_会话cwd跟着走并落库_同一目录不重绘() {
        let mut st = new_state(AgentDriverKind::ClaudeStream);
        st.cwd = std::path::PathBuf::from("/work/repo");
        st.worktree_branch = Some("main".into());
        let wt = std::path::PathBuf::from("/work/repo/.claude/worktrees/feat");
        let fx = reduce_event(
            &mut st,
            DriverEvent::WorkingDirectoryChanged { cwd: wt.clone() },
        );
        assert!(fx.structural_changed && fx.persist_delta.thread_meta);
        assert_eq!(st.cwd, wt);
        assert_eq!(st.worktree_branch, None, "分支按新目录重新探");
        // 尾随分隔符不同也算同一个目录
        let fx = reduce_event(
            &mut st,
            DriverEvent::WorkingDirectoryChanged {
                cwd: std::path::PathBuf::from("/work/repo/.claude/worktrees/feat/"),
            },
        );
        assert!(!fx.structural_changed);
        // 空路径不认
        let fx = reduce_event(
            &mut st,
            DriverEvent::WorkingDirectoryChanged {
                cwd: std::path::PathBuf::new(),
            },
        );
        assert!(!fx.structural_changed);
        assert_eq!(st.cwd, wt);
    }

    #[test]
    fn context_usage_state_machine_handles_estimate_report_clear_and_model_switch() {
        let mut st = new_state(AgentDriverKind::ClaudeStream);
        st.model = Some("claude-sonnet-4-5".into());

        // 1. 没有可信窗口时，Estimate 不靠模型名猜窗口，summary 返回 None
        reduce_event(
            &mut st,
            DriverEvent::ContextUsageUpdated(ContextUsageUpdate::Estimate {
                used_tokens: 30_000,
                window_tokens: None,
            }),
        );
        assert_eq!(st.usage.context_used_tokens, Some(30_000));
        assert_eq!(st.usage.context_window_tokens, None);
        assert!(st.usage.context_usage_summary().is_none());

        // 2. WindowOnly 到达后即可组合 Estimate 产出估算百分比
        reduce_event(
            &mut st,
            DriverEvent::ContextUsageUpdated(ContextUsageUpdate::WindowOnly {
                window_tokens: 200_000,
            }),
        );
        let est = st.usage.context_usage_summary().expect("estimate summary");
        assert_eq!(est.percentage, 15);
        assert!(est.estimated);
        assert!(!est.critical);

        // 3. Report 到达后升级为权威报告（含类别明细、未钳位百分比）
        reduce_event(
            &mut st,
            DriverEvent::ContextUsageUpdated(ContextUsageUpdate::Report {
                used_tokens: 210_000,
                window_tokens: 200_000,
                percentage: Some(105),
                categories: vec![super::super::context_usage::ContextUsageCategory {
                    name: "Messages".into(),
                    tokens: 180_000,
                    deferred: false,
                }],
                auto_compact_at: Some(167_000),
            }),
        );
        let rep = st.usage.context_usage_summary().expect("report summary");
        assert_eq!(rep.percentage, 105);
        assert!(!rep.estimated);
        assert!(rep.critical);
        assert_eq!(rep.counted_rows.len(), 1);

        // 4. ContextCleared 只清用量、保留窗口，环立刻隐藏
        reduce_event(
            &mut st,
            DriverEvent::StructuredNotice {
                level: NoticeLevel::Info,
                kind: NoticeKind::ContextCleared,
                text: "Context cleared".into(),
                details: None,
                action: None,
            },
        );
        assert!(st.usage.context_usage_summary().is_none());
        assert_eq!(st.usage.context_window_tokens, Some(200_000));

        // 5. 同模型 ModelChanged 不清窗口；切换为不同模型则连同窗口一并清空
        reduce_event(
            &mut st,
            DriverEvent::ModelChanged("claude-sonnet-4-5".into()),
        );
        assert_eq!(st.usage.context_window_tokens, Some(200_000));
        reduce_event(
            &mut st,
            DriverEvent::ModelChanged("claude-opus-4-6[1m]".into()),
        );
        assert_eq!(st.usage.context_window_tokens, None);
        assert!(st.usage.context_usage_summary().is_none());

        // 6. Claude 发 /clear 回合时立即清空已用上下文
        reduce_event(
            &mut st,
            DriverEvent::ContextUsageUpdated(ContextUsageUpdate::Report {
                used_tokens: 50_000,
                window_tokens: 1_000_000,
                percentage: Some(5),
                categories: vec![],
                auto_compact_at: None,
            }),
        );
        assert!(st.usage.context_usage_summary().is_some());
        reduce_event(&mut st, started("/clear", 5_000));
        assert!(st.usage.context_usage_summary().is_none());
        assert_eq!(st.usage.context_window_tokens, Some(1_000_000));
    }

    #[test]
    fn subscription_quota_更新仅改内存并支持稀疏合并() {
        use super::super::subscription_quota::{
            QuotaGroup, QuotaWindow, QuotaWindowStatus, SubscriptionQuota,
        };
        let mut st = new_state(AgentDriverKind::ClaudeStream);
        // 空快照不触发刷新
        let fx_empty = reduce_event(
            &mut st,
            DriverEvent::SubscriptionQuotaUpdated(SubscriptionQuota::default()),
        );
        assert!(!fx_empty.content_changed);
        assert!(st.subscription_quota.is_none());

        let first = SubscriptionQuota {
            plan_label: Some("Claude Max".into()),
            groups: vec![QuotaGroup {
                id: "default".into(),
                label: None,
                model_hints: vec![],
                windows: vec![
                    QuotaWindow {
                        id: "five_hour".into(),
                        label: "5h".into(),
                        used_percent: 42.0,
                        resets_at_secs: Some(1_700_000_000),
                        status: QuotaWindowStatus::Normal,
                        duration_mins: Some(300),
                    },
                    QuotaWindow {
                        id: "seven_day".into(),
                        label: "7d".into(),
                        used_percent: 18.0,
                        resets_at_secs: Some(1_700_500_000),
                        status: QuotaWindowStatus::Normal,
                        duration_mins: Some(10_080),
                    },
                ],
            }],
            updated_at_ms: 1000,
        };
        let fx1 = reduce_event(
            &mut st,
            DriverEvent::SubscriptionQuotaUpdated(first.clone()),
        );
        assert!(fx1.content_changed);
        assert!(!fx1.structural_changed);
        assert!(fx1.persist_delta.is_empty(), "订阅额度只活在内存里、不落库");
        assert_eq!(st.subscription_quota.as_ref(), Some(&first));

        // 相同快照再次到达不触发重绘
        let fx_dup = reduce_event(&mut st, DriverEvent::SubscriptionQuotaUpdated(first));
        assert!(!fx_dup.content_changed);

        // 稀疏更新只改 5h，保留 7d 与 plan_label
        let sparse = SubscriptionQuota {
            plan_label: None,
            groups: vec![QuotaGroup {
                id: "default".into(),
                label: None,
                model_hints: vec![],
                windows: vec![QuotaWindow {
                    id: "five_hour".into(),
                    label: "5h".into(),
                    used_percent: 84.0,
                    resets_at_secs: Some(1_700_000_000),
                    status: QuotaWindowStatus::Warning,
                    duration_mins: Some(300),
                }],
            }],
            updated_at_ms: 2000,
        };
        let fx2 = reduce_event(&mut st, DriverEvent::SubscriptionQuotaUpdated(sparse));
        assert!(fx2.content_changed);
        let q = st.subscription_quota.as_ref().unwrap();
        assert_eq!(q.plan_label.as_deref(), Some("Claude Max"));
        assert_eq!(q.groups[0].windows.len(), 2);
        assert_eq!(q.groups[0].windows[0].used_percent_rounded(), 84);
        assert_eq!(q.groups[0].windows[1].used_percent_rounded(), 18);
    }

    #[test]
    fn connecting_then_initialized_carries_non_completion_cause() {
        let mut st = new_state(AgentDriverKind::AgyAcp);
        let e1 = reduce_event(&mut st, DriverEvent::Connecting);
        assert_eq!(st.status, AgentRunStatus::Connecting);
        assert_eq!(e1.status_notice.unwrap().new_status, PaneStatus::AiWorking);

        let e2 = reduce_event(
            &mut st,
            DriverEvent::Initialized {
                cli_session_id: Some("cli-1".into()),
                model: None,
                effort: None,
                permission_mode: None,
                models: vec![],
                efforts: vec![],
                commands: vec![],
                skills: vec![],
            },
        );
        assert_eq!(st.status, AgentRunStatus::Idle);
        let notice = e2.status_notice.expect("handshake should notify status");
        assert_eq!(notice.old_status, PaneStatus::AiWorking);
        assert_eq!(notice.new_status, PaneStatus::AiIdle);
        assert_eq!(
            notice.cause,
            Some("Initialized"),
            "握手收尾必须带非 Stop 成因，避免被当成终端降级路径的完成下降沿"
        );

        // 同一批次里握手后紧跟着跑完一回合：最终成因仍必须是 `"Stop"`
        let mut batch_st = new_state(AgentDriverKind::ClaudeStream);
        let batch_fx = reduce_events_batch(
            &mut batch_st,
            vec![
                DriverEvent::Connecting,
                DriverEvent::Initialized {
                    cli_session_id: Some("cli-2".into()),
                    model: None,
                    effort: None,
                    permission_mode: None,
                    models: vec![],
                    efforts: vec![],
                    commands: vec![],
                    skills: vec![],
                },
                DriverEvent::TurnStarted {
                    turn_id: "t1".into(),
                    user_submission: None,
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
        assert_eq!(batch_fx.status_notice.unwrap().cause, Some("Stop"));
    }

    #[test]
    fn ungraceful_process_exit_on_idle_session_detaches_without_stop_failure() {
        let mut st = new_state(AgentDriverKind::AgyAcp);
        start_turn(&mut st);
        reduce_event(
            &mut st,
            DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Completed,
                error: None,
                cost_usd: None,
                now_ms: 2000,
            },
        );
        assert_eq!(st.status, AgentRunStatus::Idle);
        let items_before = st.turns[0].items.len();

        let fx = reduce_event(
            &mut st,
            DriverEvent::ProcessExited {
                graceful: false,
                exit_code: Some(1),
                stderr_tail: Some("shared daemon died".into()),
            },
        );
        assert_eq!(st.status, AgentRunStatus::Detached);
        assert!(st.last_error.is_none(), "空闲会话不标红");
        assert_eq!(
            st.turns[0].items.len(),
            items_before,
            "不在已完成的旧回合里塞报错"
        );
        let notice = fx.status_notice.expect("AiIdle -> Idle notice");
        assert_eq!(notice.old_status, PaneStatus::AiIdle);
        assert_eq!(notice.new_status, PaneStatus::Idle);
        assert_eq!(notice.cause, None, "空闲脱管不发 StopFailure");
    }

    #[test]
    fn ungraceful_process_exit_on_working_session_marks_error_and_stop_failure() {
        let mut st = new_state(AgentDriverKind::AgyAcp);
        start_turn(&mut st);
        assert_eq!(st.status, AgentRunStatus::Working);

        let fx = reduce_event(
            &mut st,
            DriverEvent::ProcessExited {
                graceful: false,
                exit_code: Some(137),
                stderr_tail: Some("oom".into()),
            },
        );
        assert_eq!(st.status, AgentRunStatus::Error);
        assert_eq!(st.turns[0].status, TurnStatus::Failed);
        assert!(st.last_error.is_some());
        assert!(st.turns[0].items.iter().any(|it| matches!(
            it,
            TimelineItem::SystemNotice {
                notice_kind: NoticeKind::ProcessExited,
                action: Some(NoticeAction::Retry),
                ..
            }
        )));
        let notice = fx.status_notice.expect("crash notice");
        assert_eq!(notice.new_status, PaneStatus::Error);
        assert_eq!(notice.cause, Some("StopFailure"));
    }

    #[test]
    fn ungraceful_process_exit_after_error_preserves_error_and_does_not_repeat_stop_failure() {
        let mut st = new_state(AgentDriverKind::ClaudeStream);
        let auth_fx = reduce_event(
            &mut st,
            DriverEvent::AuthExpired {
                message: "token expired".into(),
            },
        );
        assert_eq!(st.status, AgentRunStatus::Error);
        assert_eq!(auth_fx.status_notice.unwrap().cause, Some("StopFailure"));
        let items_after_auth = st.turns[0].items.len();

        let exit_fx = reduce_event(
            &mut st,
            DriverEvent::ProcessExited {
                graceful: false,
                exit_code: Some(1),
                stderr_tail: Some("unauthorized".into()),
            },
        );
        assert_eq!(st.status, AgentRunStatus::Error);
        assert!(
            st.last_error.as_ref().is_some_and(|e| e.auth_required),
            "不得覆盖 AuthExpired 原错误"
        );
        assert_eq!(
            st.turns[0].items.len(),
            items_after_auth,
            "不再追加重复的 ProcessExited 错误条"
        );
        assert!(
            exit_fx.status_notice.is_none(),
            "已报错的进程退出不再重复触发 StopFailure 响铃"
        );
    }
}
