//! GUI Agent 会话在悬停缩略图（tab 预览卡 / 项目列表分屏拼图）里的纯逻辑投影。
//!
//! 职责：
//! - 从 [`AgentThreadState`] 提取面向微缩对话画布的结构化快照（零 GPUI 依赖）；
//! - 清洗 Markdown 语法噪声并按 CJK 宽字符列宽截断，保证中英文混排在微型卡片内可读且不乱行；
//! - 将当前回合的对话、工具步骤、任务清单、上文承接与高优先级状态（待审批 / 提问 / 报错 / 实时活动 / diff）
//!   整理为稳定、可单测的数据模型，并按画布像素尺寸给出响应式密度分级。

use super::async_questions::quoted_by_queued_answer;
use super::image_refs::{local_image_count, without_sent_image_prompt_markers};
use super::message_format::{RetryStatusParts, retry_status_parts};
use super::model::{
    AgentDriverKind, AgentRunStatus, AgentThreadState, AgentTurn, ApprovalDetail,
    PendingInteraction, PlanStep, PlanStepStatus, TimelineItem, ToolCategory, ToolStatus,
    TurnStatus,
};
use super::thread_goal::ThreadGoalStatus;
use super::tools::{
    RunCall, RunCategory, RunHeadline, ToolLineInput, ToolLineLabel, aggregate_turn_diffs,
    completed_plan_steps, run_category, run_shared_category, tool_full_command, tool_line_label,
    tool_run_headline,
};

/// 预览画布按像素尺寸分出的密度档位。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewDensity {
    /// Tab 单卡（380×232）或项目拼图大格（宽 ≥ 300 且 高 ≥ 180）：完整三段式画布。
    Full,
    /// 项目拼图 2/4 分屏等中等格（宽 ≥ 180 且 高 ≥ 115）：保留核心对话与底栏，省去冗余上文。
    Compact,
    /// 极端窄/矮分屏格：只显示高优先级状态或最新一条动作摘要。
    Micro,
}

impl PreviewDensity {
    pub fn for_area(width: f32, height: f32) -> Self {
        if width >= 300.0 && height >= 180.0 {
            Self::Full
        } else if width >= 180.0 && height >= 115.0 {
            Self::Compact
        } else {
            Self::Micro
        }
    }
}

/// 本回合代码改动统计摘要。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreviewDiffStats {
    pub files: usize,
    pub added: usize,
    pub removed: usize,
}

/// 权限审批预览分类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalPreviewKind {
    Command,
    FileChange,
    Generic,
}

/// 挂起交互（等待用户响应）的紧凑摘要。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PendingPreview {
    ToolApproval {
        kind: ApprovalPreviewKind,
        tool_name: String,
        target: Option<String>,
    },
    PlanApproval {
        excerpt: Option<String>,
    },
    UserQuestion {
        question: Option<String>,
        count: usize,
    },
}

/// 运行中实时活动摘要。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LiveActivityPreview {
    RunningTool {
        category: ToolCategory,
        label: ToolLineLabel,
    },
    Thinking,
    Connecting,
    Stopping,
    Working,
}

/// 预览卡底部高优先级状态条的数据源（按优先级单选）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewFooter {
    Pending(PendingPreview),
    AsyncQuestion {
        question: Option<String>,
        count: usize,
    },
    Error {
        message: String,
    },
    Compacting,
    RateLimit {
        parts: Option<RetryStatusParts>,
        fallback_banner: Option<String>,
    },
    Live(LiveActivityPreview),
    Idle,
}

impl PreviewFooter {
    /// 是否属于「需要立刻注意」的警告/交互/错误状态。
    pub fn is_attention(&self) -> bool {
        matches!(self, Self::Pending(_) | Self::AsyncQuestion { .. })
    }

    pub fn is_error(&self) -> bool {
        matches!(self, Self::Error { .. })
    }
}

/// 微缩对话画布里的一条展示项（按时间正序排列）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewEntry {
    /// 上一回合收尾回复的淡色承接（仅在本回合内容较少时补入，消除画布空洞感）。
    PreviousContext { text: String },
    /// 右对齐圆角用户气泡。
    UserBubble {
        text: Option<String>,
        attachment_count: usize,
        image_count: usize,
    },
    /// 折叠后的多条工具工作摘要行（如「已读取 3 个文件，已编辑 1 个文件」）。
    ToolRunSummary {
        headline: RunHeadline,
        shared_category: Option<RunCategory>,
        failed: usize,
        interrupted: usize,
        live: bool,
    },
    /// 单条具体工具调用行（复用主界面 `tool_line_label` 动词与目标规范）。
    ToolStep {
        category: ToolCategory,
        label: ToolLineLabel,
        status: ToolStatus,
        duration_ms: Option<u64>,
    },
    /// 任务清单进度条。
    PlanProgress {
        completed: usize,
        total: usize,
        active_label: Option<String>,
    },
    /// 思考中/思考片段（仅在本回合尚无工具与正文时出现）。
    ThinkingSnippet { text: Option<String>, live: bool },
    /// 左对齐助手正文摘要（已去除原始 Markdown 符号噪声）。
    AssistantProse { text: String, streaming: bool },
}

/// GUI Agent 会话悬停预览的完整结构化只读快照。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentPanePreviewSnapshot {
    pub driver: AgentDriverKind,
    pub model_label: Option<String>,
    pub status: AgentRunStatus,
    pub turn_count: usize,
    pub last_turn_status: Option<TurnStatus>,
    pub turn_elapsed_ms: Option<u64>,
    pub context_percent: Option<i32>,
    pub queued_count: usize,
    pub queue_paused: bool,
    pub turn_diff: Option<PreviewDiffStats>,
    pub has_active_goal: bool,
    pub entries: Vec<PreviewEntry>,
    pub footer: PreviewFooter,
}

impl AgentPanePreviewSnapshot {
    pub fn is_empty_chat(&self) -> bool {
        self.turn_count == 0 && self.entries.is_empty()
    }
}

/// 从 `AgentThreadState` 构建微缩对话画布快照。`now_ms` 为当前 UNIX 毫秒时间戳，
/// 用于实时计算进行中回合耗时与限流重试倒计时。
pub fn build_agent_pane_preview(state: &AgentThreadState, now_ms: i64) -> AgentPanePreviewSnapshot {
    let last_turn = state.turns.last();
    let last_turn_status = last_turn.map(|t| t.status);
    let turn_elapsed_ms = last_turn.and_then(|t| turn_elapsed(t, now_ms));
    let context_percent = state
        .usage
        .context_usage_summary()
        .map(|summary| summary.percentage);
    let turn_diff = last_turn
        .and_then(aggregate_turn_diffs)
        .filter(|agg| !agg.files.is_empty() || agg.total_added > 0 || agg.total_removed > 0)
        .map(|agg| PreviewDiffStats {
            files: agg.files.len(),
            added: agg.total_added,
            removed: agg.total_removed,
        });
    let has_active_goal = state.thread_goal.as_ref().is_some_and(|g| {
        matches!(
            g.status,
            ThreadGoalStatus::Active | ThreadGoalStatus::Blocked
        )
    });
    let model_label = state
        .display_model_label()
        .and_then(|m| clean_snippet(&m, 28));

    let entries = build_canvas_entries(&state.turns);
    let footer = build_footer(state, last_turn, now_ms);

    AgentPanePreviewSnapshot {
        driver: state.driver,
        model_label,
        status: state.status,
        turn_count: state.turns.len(),
        last_turn_status,
        turn_elapsed_ms,
        context_percent,
        queued_count: state.queued_prompts.len(),
        queue_paused: state.queue_paused,
        turn_diff,
        has_active_goal,
        entries,
        footer,
    }
}

fn turn_elapsed(turn: &AgentTurn, now_ms: i64) -> Option<u64> {
    if turn.started_at_ms <= 0 {
        return None;
    }
    match turn.status {
        TurnStatus::InProgress => Some(now_ms.saturating_sub(turn.started_at_ms).max(0) as u64),
        TurnStatus::Completed | TurnStatus::Interrupted | TurnStatus::Failed => turn
            .completed_at_ms
            .filter(|&end| end >= turn.started_at_ms)
            .map(|end| (end - turn.started_at_ms) as u64),
    }
}

fn build_footer(
    state: &AgentThreadState,
    last_turn: Option<&AgentTurn>,
    now_ms: i64,
) -> PreviewFooter {
    if let Some(pending) = state.pending_interactions.first() {
        return PreviewFooter::Pending(summarize_pending_interaction(pending));
    }

    if let Some(async_q) = active_async_question(state) {
        return async_q;
    }

    if let Some(err) = state.last_error.as_ref().filter(|_| {
        state.status == AgentRunStatus::Error
            || last_turn.is_some_and(|t| t.status == TurnStatus::Failed)
    }) && let Some(msg) = clean_snippet(&err.message, 68)
    {
        return PreviewFooter::Error { message: msg };
    }

    if state.compacting {
        return PreviewFooter::Compacting;
    }

    if state.rate_limit_retry.is_some() || state.rate_limit_banner.is_some() {
        let parts = state
            .rate_limit_retry
            .as_ref()
            .map(|r| retry_status_parts(r, now_ms));
        let fallback_banner = state
            .rate_limit_banner
            .as_deref()
            .and_then(|s| clean_snippet(s, 64));
        return PreviewFooter::RateLimit {
            parts,
            fallback_banner,
        };
    }

    match state.status {
        AgentRunStatus::Connecting => PreviewFooter::Live(LiveActivityPreview::Connecting),
        AgentRunStatus::Stopping => PreviewFooter::Live(LiveActivityPreview::Stopping),
        AgentRunStatus::Working => {
            if let Some(turn) = last_turn {
                if let Some((category, label)) = latest_running_main_tool(turn) {
                    return PreviewFooter::Live(LiveActivityPreview::RunningTool {
                        category,
                        label,
                    });
                }
                if is_live_thinking_latest(turn) {
                    return PreviewFooter::Live(LiveActivityPreview::Thinking);
                }
            }
            PreviewFooter::Live(LiveActivityPreview::Working)
        }
        AgentRunStatus::Error => {
            let msg = state
                .last_error
                .as_ref()
                .and_then(|e| clean_snippet(&e.message, 68))
                .unwrap_or_default();
            if msg.is_empty() {
                PreviewFooter::Idle
            } else {
                PreviewFooter::Error { message: msg }
            }
        }
        AgentRunStatus::Idle | AgentRunStatus::Detached => PreviewFooter::Idle,
    }
}

fn summarize_pending_interaction(pending: &PendingInteraction) -> PendingPreview {
    match pending {
        PendingInteraction::ToolApproval {
            tool_name,
            title,
            detail,
            ..
        } => match detail {
            ApprovalDetail::Command { command, .. } => PendingPreview::ToolApproval {
                kind: ApprovalPreviewKind::Command,
                tool_name: tool_name.clone(),
                target: clean_snippet(command, 56).or_else(|| clean_snippet(title, 56)),
            },
            ApprovalDetail::FileChange { path, .. } => PendingPreview::ToolApproval {
                kind: ApprovalPreviewKind::FileChange,
                tool_name: tool_name.clone(),
                target: clean_snippet(path, 56).or_else(|| clean_snippet(title, 56)),
            },
            ApprovalDetail::Generic { description, .. } => PendingPreview::ToolApproval {
                kind: ApprovalPreviewKind::Generic,
                tool_name: tool_name.clone(),
                target: clean_snippet(description, 56)
                    .or_else(|| clean_snippet(title, 56))
                    .or_else(|| clean_snippet(tool_name, 40)),
            },
        },
        PendingInteraction::PlanApproval { plan_markdown, .. } => PendingPreview::PlanApproval {
            excerpt: strip_markdown_for_preview(plan_markdown, 56),
        },
        PendingInteraction::UserQuestion { questions, .. } => {
            let first = questions.first().and_then(|q| {
                clean_snippet(&q.question, 56).or_else(|| clean_snippet(&q.header, 56))
            });
            PendingPreview::UserQuestion {
                question: first,
                count: questions.len(),
            }
        }
    }
}

fn active_async_question(state: &AgentThreadState) -> Option<PreviewFooter> {
    if state.async_questions.is_empty() {
        return None;
    }
    let queued_texts: Vec<&str> = state
        .queued_prompts
        .iter()
        .map(|q| q.text.as_str())
        .collect();
    for set in state.async_questions.iter().rev() {
        let unanswered: Vec<&str> = set
            .questions
            .iter()
            .map(|q| q.title.as_str())
            .filter(|title| !quoted_by_queued_answer(title, &queued_texts))
            .collect();
        if !unanswered.is_empty() {
            return Some(PreviewFooter::AsyncQuestion {
                question: clean_snippet(unanswered[0], 56),
                count: unanswered.len(),
            });
        }
    }
    None
}

fn latest_running_main_tool(turn: &AgentTurn) -> Option<(ToolCategory, ToolLineLabel)> {
    turn.items.iter().rev().find_map(|item| match item {
        TimelineItem::ToolCall {
            category,
            name,
            summary,
            input_json,
            output_text,
            file_diff,
            status,
            exit_code,
            parent_tool_use_id: None,
            ..
        } if matches!(status, ToolStatus::Running | ToolStatus::WaitingApproval) => {
            let label = tool_line_label(&ToolLineInput {
                category: *category,
                name,
                summary,
                input_json,
                status: *status,
                exit_code: *exit_code,
                has_output: !output_text.trim().is_empty(),
                diff_path: file_diff.as_ref().map(|d| d.file_path.as_str()),
            });
            Some((*category, label))
        }
        _ => None,
    })
}

fn is_live_thinking_latest(turn: &AgentTurn) -> bool {
    turn.items
        .iter()
        .rev()
        .find(|item| {
            item.subagent_parent().is_none()
                && !matches!(
                    item,
                    TimelineItem::UserMessage { .. } | TimelineItem::SystemNotice { .. }
                )
        })
        .is_some_and(|item| {
            matches!(
                item,
                TimelineItem::Thinking {
                    finished: false,
                    parent_tool_use_id: None,
                    ..
                }
            )
        })
}

fn build_canvas_entries(turns: &[AgentTurn]) -> Vec<PreviewEntry> {
    let Some(last_turn) = turns.last() else {
        return Vec::new();
    };

    let mut entries = Vec::new();
    let mut weight = 0usize;

    // 1. 本回合用户气泡
    let user_entry = extract_user_bubble(last_turn);
    if user_entry.is_some() {
        weight += 2;
    }

    // 2. 收集本回合主线工具、计划、正文与思考
    let mut main_tools: Vec<(usize, &TimelineItem)> = Vec::new();
    let mut latest_plan: Option<&[PlanStep]> = None;
    let mut last_prose: Option<(usize, &str, bool)> = None;
    let mut last_thinking: Option<(&str, bool)> = None;

    for (idx, item) in last_turn.items.iter().enumerate() {
        if item.subagent_parent().is_some() {
            continue;
        }
        match item {
            TimelineItem::ToolCall { .. } => main_tools.push((idx, item)),
            TimelineItem::Plan { steps, .. } if !steps.is_empty() => {
                latest_plan = Some(steps.as_slice());
            }
            TimelineItem::AssistantText {
                markdown, finished, ..
            } if !markdown.trim().is_empty() => {
                last_prose = Some((idx, markdown.as_str(), *finished));
            }
            TimelineItem::Thinking { text, finished, .. } => {
                last_thinking = Some((text.as_str(), *finished));
            }
            _ => {}
        }
    }

    let last_tool_idx = main_tools.last().map(|(idx, _)| *idx);
    let prose_is_final = match (last_prose, last_tool_idx) {
        (Some((prose_idx, _, _)), Some(tool_idx)) => {
            prose_idx > tool_idx || last_turn.status != TurnStatus::InProgress
        }
        (Some(_), None) => true,
        (None, _) => false,
    };

    let plan_entry = latest_plan.and_then(|steps| build_plan_progress(steps, prose_is_final));

    let mut body_entries = Vec::new();
    if prose_is_final {
        if !main_tools.is_empty()
            && let Some(summary) = build_tool_run_summary(&main_tools, false)
        {
            body_entries.push(summary);
            weight += 1;
        }
        if let Some(plan) = plan_entry {
            body_entries.push(plan);
            weight += 1;
        }
        if let Some((_, md, finished)) = last_prose {
            // 如果没有工具总结且无计划，给正文更宽裕的展示字数（约 3~4 行）
            let cols = if body_entries.is_empty() { 196 } else { 150 };
            if let Some(text) = strip_markdown_for_preview(md, cols) {
                body_entries.push(PreviewEntry::AssistantProse {
                    text,
                    streaming: !finished && last_turn.status == TurnStatus::InProgress,
                });
                weight += 3;
            }
        }
    } else {
        // 本回合仍在工作过程（或工具排在正文之后）
        if let Some(plan) = plan_entry {
            body_entries.push(plan);
            weight += 1;
        }
        if !main_tools.is_empty() {
            if main_tools.len() > 2 {
                let prefix = &main_tools[..main_tools.len() - 2];
                if let Some(summary) = build_tool_run_summary(prefix, false) {
                    body_entries.push(summary);
                    weight += 1;
                }
            }
            // 有计划进度行时最多再放 1~2 条工具，避免垂直超出预算
            let max_steps = if body_entries.len() >= 2 { 1 } else { 2 };
            let start = main_tools.len().saturating_sub(max_steps);
            for &(_, item) in &main_tools[start..] {
                if let Some(step) = build_tool_step(item) {
                    body_entries.push(step);
                    weight += 1;
                }
            }
        } else if let Some((md, finished)) = last_prose.map(|(_, m, f)| (m, f)) {
            if let Some(text) = strip_markdown_for_preview(md, 160) {
                body_entries.push(PreviewEntry::AssistantProse {
                    text,
                    streaming: !finished && last_turn.status == TurnStatus::InProgress,
                });
                weight += 3;
            }
        } else if let Some((thought, finished)) = last_thinking {
            let live = !finished && last_turn.status == TurnStatus::InProgress;
            let snippet = strip_markdown_for_preview(thought, 96);
            if live || snippet.is_some() {
                body_entries.push(PreviewEntry::ThinkingSnippet {
                    text: snippet,
                    live,
                });
                weight += 1;
            }
        }
    }

    // 3. 若本回合较短（例如刚发出指令、只起了 1 条工具），补入上一回合收尾正文作淡色上文承接
    if weight <= 3
        && turns.len() >= 2
        && let Some(prev_text) = find_previous_context(&turns[..turns.len() - 1])
    {
        entries.push(PreviewEntry::PreviousContext { text: prev_text });
    }

    if let Some(user) = user_entry {
        entries.push(user);
    }
    entries.extend(body_entries);
    entries
}

fn extract_user_bubble(turn: &AgentTurn) -> Option<PreviewEntry> {
    for item in &turn.items {
        if let TimelineItem::UserMessage {
            text, attachments, ..
        } = item
        {
            let image_count = local_image_count(attachments);
            let stripped = without_sent_image_prompt_markers(text, image_count);
            let cleaned = clean_snippet(&stripped, 96);
            if cleaned.is_some() || !attachments.is_empty() {
                return Some(PreviewEntry::UserBubble {
                    text: cleaned,
                    attachment_count: attachments.len(),
                    image_count,
                });
            }
        }
    }
    None
}

fn build_plan_progress(steps: &[PlanStep], prose_is_final: bool) -> Option<PreviewEntry> {
    if steps.is_empty() {
        return None;
    }
    let total = steps.len();
    let completed = completed_plan_steps(steps);
    // 已出最终答案且全部完成时不再占画布一行
    if prose_is_final && completed == total {
        return None;
    }
    let active_label = steps
        .iter()
        .find(|s| s.status == PlanStepStatus::InProgress)
        .or_else(|| steps.iter().find(|s| s.status == PlanStepStatus::Pending))
        .and_then(|s| clean_snippet(&s.label, 48));
    Some(PreviewEntry::PlanProgress {
        completed,
        total,
        active_label,
    })
}

fn build_tool_run_summary(tools: &[(usize, &TimelineItem)], live: bool) -> Option<PreviewEntry> {
    let mut owned: Vec<(RunCategory, Option<String>)> = Vec::with_capacity(tools.len());
    let mut failed = 0usize;
    let mut interrupted = 0usize;

    for &(_, item) in tools {
        let TimelineItem::ToolCall {
            category,
            name,
            summary,
            input_json,
            status,
            ..
        } = item
        else {
            continue;
        };
        let cat = run_category(*category, name);
        let cmd = (cat == RunCategory::Command)
            .then(|| tool_full_command(input_json, summary))
            .flatten();
        owned.push((cat, cmd));
        match status {
            ToolStatus::Failed | ToolStatus::Denied => failed += 1,
            ToolStatus::Interrupted => interrupted += 1,
            ToolStatus::Running | ToolStatus::WaitingApproval | ToolStatus::Completed => {}
        }
    }

    let calls: Vec<RunCall<'_>> = owned
        .iter()
        .map(|(cat, cmd)| RunCall {
            category: *cat,
            command: cmd.as_deref(),
        })
        .collect();
    let headline = tool_run_headline(&calls, live)?;
    let cats: Vec<RunCategory> = owned.iter().map(|(c, _)| *c).collect();
    let shared_category = run_shared_category(&cats);

    Some(PreviewEntry::ToolRunSummary {
        headline,
        shared_category,
        failed,
        interrupted,
        live,
    })
}

fn build_tool_step(item: &TimelineItem) -> Option<PreviewEntry> {
    let TimelineItem::ToolCall {
        category,
        name,
        summary,
        input_json,
        output_text,
        file_diff,
        status,
        exit_code,
        duration_ms,
        ..
    } = item
    else {
        return None;
    };
    let label = tool_line_label(&ToolLineInput {
        category: *category,
        name,
        summary,
        input_json,
        status: *status,
        exit_code: *exit_code,
        has_output: !output_text.trim().is_empty(),
        diff_path: file_diff.as_ref().map(|d| d.file_path.as_str()),
    });
    Some(PreviewEntry::ToolStep {
        category: *category,
        label,
        status: *status,
        duration_ms: *duration_ms,
    })
}

fn find_previous_context(earlier_turns: &[AgentTurn]) -> Option<String> {
    for turn in earlier_turns.iter().rev() {
        for item in turn.items.iter().rev() {
            if let TimelineItem::AssistantText {
                markdown,
                parent_tool_use_id: None,
                ..
            } = item
                && let Some(text) = strip_markdown_for_preview(markdown, 88)
            {
                return Some(text);
            }
        }
    }
    None
}

// ─── 文本清洗与宽字符感知截断 ──────────────────────────────────────

/// 字符大致视觉列宽：ASCII 算 1 列，其余 Unicode（中文 / 全角 / Emoji）算 2 列。
fn char_display_cols(ch: char) -> usize {
    if ch.is_ascii() { 1 } else { 2 }
}

/// 折叠连续空白并按视觉列宽上限截断；空串返回 `None`。
pub fn clean_snippet(raw: &str, max_cols: usize) -> Option<String> {
    if max_cols == 0 {
        return None;
    }
    let mut out = String::new();
    let mut cols = 0usize;
    let mut prev_space = true;
    let mut truncated = false;

    for ch in raw.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                if cols + 1 > max_cols {
                    truncated = true;
                    break;
                }
                out.push(' ');
                cols += 1;
                prev_space = true;
            }
            continue;
        }
        let w = char_display_cols(ch);
        if cols + w > max_cols {
            truncated = true;
            break;
        }
        out.push(ch);
        cols += w;
        prev_space = false;
    }

    let trimmed = out.trim_end();
    if trimmed.is_empty() {
        return None;
    }
    let mut result = trimmed.to_string();
    if truncated {
        result.push('…');
    }
    Some(result)
}

/// 清洗 Markdown 语法噪音（标题 `#`、粗体/删除线/反引号、链接 URL、代码围栏声明、水平线、表格分隔线），
/// 拼成紧凑流畅的多行预览纯文本，并按视觉列宽上限截断。
pub fn strip_markdown_for_preview(md: &str, max_cols: usize) -> Option<String> {
    if max_cols == 0 || md.trim().is_empty() {
        return None;
    }
    let mut segments: Vec<String> = Vec::new();
    let mut in_fence = false;
    let mut fence_char = '`';
    let mut fence_len = 0usize;

    for raw_line in md.lines() {
        let trimmed = raw_line.trim();
        if let Some((ch, len)) = fence_opener(trimmed) {
            if !in_fence {
                in_fence = true;
                fence_char = ch;
                fence_len = len;
                continue;
            } else if ch == fence_char && len >= fence_len {
                in_fence = false;
                continue;
            }
        }
        if trimmed.is_empty() {
            continue;
        }
        if in_fence {
            segments.push(trimmed.to_string());
            continue;
        }
        if is_thematic_break(trimmed) || is_table_separator(trimmed) {
            continue;
        }
        let line = strip_block_prefix(trimmed);
        let cleaned = strip_inline_markdown(line);
        let cleaned = cleaned.trim();
        if !cleaned.is_empty() {
            segments.push(cleaned.to_string());
        }
        // 尽早停止，避免对极长 Markdown 做无谓扫描
        if segments.len() >= 12 {
            break;
        }
    }

    if segments.is_empty() {
        return None;
    }
    let mut joined = String::new();
    for (i, seg) in segments.iter().enumerate() {
        if i > 0 {
            let ends_punct = joined.chars().last().is_some_and(|c| {
                matches!(
                    c,
                    '。' | '！' | '？' | '；' | '：' | '，' | '.' | '!' | '?' | ';' | ':' | ','
                )
            });
            joined.push_str(if ends_punct { " " } else { " · " });
        }
        joined.push_str(seg);
    }
    clean_snippet(&joined, max_cols)
}

fn fence_opener(trimmed: &str) -> Option<(char, usize)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    (count >= 3).then_some((first, count))
}

fn is_thematic_break(trimmed: &str) -> bool {
    let chars: Vec<char> = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    if chars.len() < 3 {
        return false;
    }
    let first = chars[0];
    matches!(first, '-' | '*' | '_') && chars.iter().all(|&c| c == first)
}

fn is_table_separator(trimmed: &str) -> bool {
    trimmed.contains('-')
        && trimmed
            .chars()
            .all(|c| matches!(c, '|' | '-' | ':' | ' ' | '\t'))
}

fn strip_block_prefix(mut line: &str) -> &str {
    loop {
        if let Some(rest) = line.strip_prefix('>') {
            line = rest.trim_start();
            continue;
        }
        break;
    }
    // 标题 `# ` ~ `###### `
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) {
        let rest = &line[hashes..];
        if rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t') {
            return rest.trim_start();
        }
    }
    // 任务复选框 `- [x] ` / `- [ ] `
    for prefix in ["- [x] ", "- [X] ", "- [ ] ", "* [x] ", "* [X] ", "* [ ] "] {
        if let Some(rest) = line.strip_prefix(prefix) {
            return rest.trim_start();
        }
    }
    // 无序列表 `- ` / `* ` / `+ `
    for prefix in ["- ", "* ", "+ "] {
        if let Some(rest) = line.strip_prefix(prefix) {
            return rest.trim_start();
        }
    }
    // 表格首尾竖线
    line.trim_matches('|').trim()
}

fn strip_inline_markdown(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let len = chars.len();
    let mut out = String::with_capacity(line.len());
    let mut i = 0usize;

    while i < len {
        // 图片 `![alt](url)` 或 链接 `[label](url)`
        let is_img = chars[i] == '!' && i + 1 < len && chars[i + 1] == '[';
        if is_img || chars[i] == '[' {
            let open_bracket = if is_img { i + 1 } else { i };
            if let Some((label, after)) = parse_md_link(&chars, open_bracket) {
                let label_trimmed = label.trim();
                if !label_trimmed.is_empty() {
                    if is_img {
                        out.push('[');
                        out.push_str(label_trimmed);
                        out.push(']');
                    } else {
                        out.push_str(label_trimmed);
                    }
                }
                i = after;
                continue;
            }
        }
        // 双字符强调/删除线标记 `**` / `__` / `~~`
        if i + 1 < len
            && ((chars[i] == '*' && chars[i + 1] == '*')
                || (chars[i] == '_' && chars[i + 1] == '_')
                || (chars[i] == '~' && chars[i + 1] == '~'))
        {
            i += 2;
            continue;
        }
        // 行内代码反引号
        if chars[i] == '`' {
            i += 1;
            continue;
        }
        // 表格内列分隔 `|` 转成空格
        if chars[i] == '|' {
            out.push(' ');
            i += 1;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn parse_md_link(chars: &[char], open_bracket: usize) -> Option<(String, usize)> {
    let mut i = open_bracket + 1;
    let mut label = String::new();
    while i < chars.len() && chars[i] != ']' {
        label.push(chars[i]);
        i += 1;
    }
    if i >= chars.len() || chars[i] != ']' {
        return None;
    }
    let open_paren = i + 1;
    if open_paren >= chars.len() || chars[open_paren] != '(' {
        return None;
    }
    let mut j = open_paren + 1;
    let mut depth = 1usize;
    while j < chars.len() && depth > 0 {
        match chars[j] {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        j += 1;
    }
    if depth != 0 {
        return None;
    }
    Some((label, j))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::agent_session::{
        AgentErrorInfo, AgentSessionId, AsyncQuestion, AsyncQuestionSet, ComposerSubmission,
        InlineFileDiff, InteractiveQuestion, MessageAttachment, QueuedPrompt, RateLimitRetry,
        ToolCallMeta, TurnDiffRef,
    };

    fn base_state() -> AgentThreadState {
        AgentThreadState::new(
            AgentSessionId("s1".to_string()),
            "p1".to_string(),
            AgentDriverKind::AgyAcp,
            PathBuf::from("D:/repo"),
            None,
            1_000,
        )
    }

    fn tool_call(
        id: &str,
        category: ToolCategory,
        name: &str,
        summary: &str,
        input_json: &str,
        status: ToolStatus,
    ) -> TimelineItem {
        TimelineItem::ToolCall {
            id: id.to_string(),
            category,
            name: name.to_string(),
            summary: summary.to_string(),
            input_json: input_json.to_string(),
            output_text: String::new(),
            file_diff: None,
            status,
            exit_code: None,
            duration_ms: Some(420),
            started_at_ms: None,
            parent_tool_use_id: None,
            meta: ToolCallMeta::default(),
        }
    }

    #[test]
    fn 密度按画布像素分级() {
        assert_eq!(PreviewDensity::for_area(380.0, 232.0), PreviewDensity::Full);
        assert_eq!(PreviewDensity::for_area(504.0, 340.0), PreviewDensity::Full);
        assert_eq!(
            PreviewDensity::for_area(250.0, 169.0),
            PreviewDensity::Compact
        );
        assert_eq!(
            PreviewDensity::for_area(160.0, 169.0),
            PreviewDensity::Micro
        );
        assert_eq!(PreviewDensity::for_area(250.0, 90.0), PreviewDensity::Micro);
    }

    #[test]
    fn markdown清洗去掉标题粗体链接和围栏() {
        let md = "## **修复结果**\n\n- 修正了 `pane_preview.rs` 顶部留白\n- 查看 [提交](file:///a/b)\n```rust\nlet x = 1;\n```\n---";
        let cleaned = strip_markdown_for_preview(md, 200).unwrap();
        assert!(!cleaned.contains("##"));
        assert!(!cleaned.contains("**"));
        assert!(!cleaned.contains('`'));
        assert!(!cleaned.contains("file:///a/b"));
        assert!(!cleaned.contains("---"));
        assert!(cleaned.contains("修复结果"));
        assert!(cleaned.contains("pane_preview.rs"));
        assert!(cleaned.contains("查看 提交"));
        assert!(cleaned.contains("let x = 1;"));
    }

    #[test]
    fn 宽字符截断按视觉列宽且不破坏中文边界() {
        // 每个汉字 2 列，5 个汉字 = 10 列
        assert_eq!(
            clean_snippet("一二三四五", 10).as_deref(),
            Some("一二三四五")
        );
        assert_eq!(
            clean_snippet("一二三四五六", 10).as_deref(),
            Some("一二三四五…")
        );
        assert_eq!(clean_snippet("   \n\t  ", 10), None);
    }

    #[test]
    fn 空会话产出空画布与空闲底栏() {
        let state = base_state();
        let snap = build_agent_pane_preview(&state, 5_000);
        assert!(snap.is_empty_chat());
        assert_eq!(snap.turn_count, 0);
        assert_eq!(snap.footer, PreviewFooter::Idle);
    }

    #[test]
    fn 进行中单工具回合补入上一回合收尾上文并带运行工具底栏() {
        let mut state = base_state();
        state.status = AgentRunStatus::Working;
        state.model = Some("claude-sonnet-4".to_string());
        state.turns.push(AgentTurn {
            id: "t1".into(),
            seq: 1,
            status: TurnStatus::Completed,
            started_at_ms: 1_000,
            completed_at_ms: Some(5_000),
            items: vec![
                TimelineItem::UserMessage {
                    id: "u1".into(),
                    text: "先优化动画".into(),
                    attachments: Vec::new(),
                    reply_to: None,
                },
                TimelineItem::AssistantText {
                    id: "a1".into(),
                    markdown: "**水波纹速度**已调整完成，可以验证。".into(),
                    finished: true,
                    parent_tool_use_id: None,
                },
            ],
            ..Default::default()
        });
        state.turns.push(AgentTurn {
            id: "t2".into(),
            seq: 2,
            status: TurnStatus::InProgress,
            started_at_ms: 10_000,
            items: vec![
                TimelineItem::UserMessage {
                    id: "u2".into(),
                    text: "这班效果不错 提交git，然后合入main".into(),
                    attachments: Vec::new(),
                    reply_to: None,
                },
                tool_call(
                    "tc1",
                    ToolCategory::Shell,
                    "run_command",
                    "git log -n 5 --oneline",
                    r#"{"command":"git -C D:/Git/mini-term log -n 5 --oneline"}"#,
                    ToolStatus::Running,
                ),
            ],
            ..Default::default()
        });

        let snap = build_agent_pane_preview(&state, 24_000);
        assert_eq!(snap.turn_count, 2);
        assert_eq!(snap.turn_elapsed_ms, Some(14_000));
        assert_eq!(snap.model_label.as_deref(), Some("Sonnet"));
        // 含上文承接 + 用户气泡 + 工具步骤
        assert_eq!(snap.entries.len(), 3);
        assert!(matches!(
            &snap.entries[0],
            PreviewEntry::PreviousContext { text } if text.contains("水波纹速度已调整完成")
        ));
        assert!(matches!(
            &snap.entries[1],
            PreviewEntry::UserBubble { text: Some(t), .. } if t.contains("提交git")
        ));
        assert!(matches!(
            &snap.entries[2],
            PreviewEntry::ToolStep {
                category: ToolCategory::Shell,
                status: ToolStatus::Running,
                ..
            }
        ));
        assert!(matches!(
            snap.footer,
            PreviewFooter::Live(LiveActivityPreview::RunningTool {
                category: ToolCategory::Shell,
                ..
            })
        ));
    }

    #[test]
    fn 挂起审批优先于运行中和报错() {
        let mut state = base_state();
        state.status = AgentRunStatus::Working;
        state.last_error = Some(AgentErrorInfo {
            code: "err".into(),
            message: "old err".into(),
            auth_required: false,
        });
        state
            .pending_interactions
            .push(PendingInteraction::ToolApproval {
                request_id: "r1".into(),
                tool_use_id: None,
                tool_name: "Bash".into(),
                title: "Run command".into(),
                detail: ApprovalDetail::Command {
                    command: "git push origin main".into(),
                    cwd: None,
                    reason: None,
                },
                suggestions: Vec::new(),
                decision_reason: None,
                blocked_path: None,
                available_decisions: Vec::new(),
            });

        let snap = build_agent_pane_preview(&state, 2_000);
        assert!(snap.footer.is_attention());
        assert!(matches!(
            snap.footer,
            PreviewFooter::Pending(PendingPreview::ToolApproval {
                kind: ApprovalPreviewKind::Command,
                target: Some(ref t),
                ..
            }) if t == "git push origin main"
        ));
    }

    #[test]
    fn 多个工具进行中自动折叠前置工具并保留最新两条() {
        let mut state = base_state();
        state.status = AgentRunStatus::Working;
        state.turns.push(AgentTurn {
            id: "t1".into(),
            seq: 1,
            status: TurnStatus::InProgress,
            started_at_ms: 1_000,
            items: vec![
                TimelineItem::UserMessage {
                    id: "u1".into(),
                    text: "帮我重构".into(),
                    attachments: Vec::new(),
                    reply_to: None,
                },
                tool_call(
                    "c1",
                    ToolCategory::Read,
                    "Read",
                    "a.rs",
                    "",
                    ToolStatus::Completed,
                ),
                tool_call(
                    "c2",
                    ToolCategory::Read,
                    "Read",
                    "b.rs",
                    "",
                    ToolStatus::Completed,
                ),
                tool_call(
                    "c3",
                    ToolCategory::Edit,
                    "Edit",
                    "c.rs",
                    "",
                    ToolStatus::Completed,
                ),
                tool_call(
                    "c4",
                    ToolCategory::Shell,
                    "Bash",
                    "cargo test",
                    "",
                    ToolStatus::Running,
                ),
            ],
            ..Default::default()
        });

        let snap = build_agent_pane_preview(&state, 3_000);
        // UserBubble + ToolRunSummary(前2个Read) + ToolStep(c3) + ToolStep(c4)
        assert_eq!(snap.entries.len(), 4);
        assert!(matches!(
            snap.entries[1],
            PreviewEntry::ToolRunSummary { .. }
        ));
        assert!(matches!(snap.entries[2], PreviewEntry::ToolStep { .. }));
        assert!(matches!(snap.entries[3], PreviewEntry::ToolStep { .. }));
    }

    #[test]
    fn 已完成回合折叠所有工具并展示最终回复和diff统计() {
        let mut state = base_state();
        state.status = AgentRunStatus::Idle;
        state.turns.push(AgentTurn {
            id: "t1".into(),
            seq: 1,
            status: TurnStatus::Completed,
            started_at_ms: 1_000,
            completed_at_ms: Some(9_000),
            items: vec![
                TimelineItem::UserMessage {
                    id: "u1".into(),
                    text: "修复预览".into(),
                    attachments: vec![MessageAttachment::LocalImage {
                        path: "shot.png".into(),
                        name: "shot.png".into(),
                    }],
                    reply_to: None,
                },
                TimelineItem::ToolCall {
                    id: "c1".into(),
                    category: ToolCategory::Edit,
                    name: "Edit".into(),
                    summary: "pane_preview.rs".into(),
                    input_json: String::new(),
                    output_text: String::new(),
                    file_diff: Some(InlineFileDiff {
                        file_path: "crates/mt-app/src/pane_preview.rs".into(),
                        old_path: None,
                        change_kind: crate::agent_session::DiffChangeKind::Modified,
                        added_lines: 42,
                        removed_lines: 10,
                        preview_patch: String::new(),
                        truncated: false,
                    }),
                    status: ToolStatus::Completed,
                    exit_code: None,
                    duration_ms: Some(120),
                    started_at_ms: None,
                    parent_tool_use_id: None,
                    meta: ToolCallMeta::default(),
                },
                TimelineItem::AssistantText {
                    id: "a1".into(),
                    markdown: "已完成微缩对话画布重构，单测全部通过。".into(),
                    finished: true,
                    parent_tool_use_id: None,
                },
            ],
            turn_diff: Some(TurnDiffRef::GitCheckpoint {
                before_ref: "a".into(),
                after_ref: Some("b".into()),
                before_tree: "t1".into(),
                after_tree: Some("t2".into()),
                skipped_large_files: Vec::new(),
                cwd: None,
            }),
            ..Default::default()
        });

        let snap = build_agent_pane_preview(&state, 12_000);
        assert_eq!(snap.turn_elapsed_ms, Some(8_000));
        assert_eq!(
            snap.turn_diff,
            Some(PreviewDiffStats {
                files: 1,
                added: 42,
                removed: 10,
            })
        );
        assert!(matches!(
            snap.entries[0],
            PreviewEntry::UserBubble {
                attachment_count: 1,
                image_count: 1,
                ..
            }
        ));
        assert!(matches!(
            snap.entries[1],
            PreviewEntry::ToolRunSummary { .. }
        ));
        assert!(matches!(
            &snap.entries[2],
            PreviewEntry::AssistantProse { text, streaming: false } if text.contains("微缩对话画布")
        ));
    }

    #[test]
    fn 异步提问和限流以及错误底栏按优先级生效() {
        let mut state = base_state();
        state.async_questions.push(AsyncQuestionSet {
            item_id: "m1".into(),
            questions: vec![AsyncQuestion {
                title: "要合并到 main 吗？".into(),
                options: vec!["是".into(), "否".into()],
            }],
        });
        let snap = build_agent_pane_preview(&state, 2_000);
        assert!(matches!(
            snap.footer,
            PreviewFooter::AsyncQuestion {
                question: Some(ref q),
                count: 1,
            } if q == "要合并到 main 吗？"
        ));

        // 排队消息已引用该题时，不再作为待答异步提问提示
        state.queued_prompts.push(QueuedPrompt {
            id: 1,
            submission: ComposerSubmission {
                text: "> 要合并到 main 吗？\n\n是".into(),
                attachments: Vec::new(),
                steer: false,
                reply_to: None,
            },
        });
        state.rate_limit_retry = Some(RateLimitRetry {
            attempt: Some(1),
            max_attempts: Some(3),
            retry_at_ms: Some(12_000),
            server_busy: false,
            raw_message: None,
        });
        let snap2 = build_agent_pane_preview(&state, 2_000);
        assert!(matches!(
            snap2.footer,
            PreviewFooter::RateLimit {
                parts: Some(RetryStatusParts {
                    remaining_secs: Some(10),
                    attempt: Some((1, 3)),
                    server_busy: false,
                }),
                ..
            }
        ));

        // 提问交互卡
        state
            .pending_interactions
            .push(PendingInteraction::UserQuestion {
                request_id: "q1".into(),
                tool_use_id: None,
                questions: vec![InteractiveQuestion {
                    key: "k1".into(),
                    header: "方案".into(),
                    question: "选方案 A 还是 B？".into(),
                    ..Default::default()
                }],
            });
        let snap3 = build_agent_pane_preview(&state, 2_000);
        assert!(matches!(
            snap3.footer,
            PreviewFooter::Pending(PendingPreview::UserQuestion {
                question: Some(ref q),
                count: 1,
            }) if q == "选方案 A 还是 B？"
        ));
    }

    #[test]
    fn 任务清单与思考态及子代理隔离正确工作() {
        let mut state = base_state();
        state.status = AgentRunStatus::Working;
        state.turns.push(AgentTurn {
            id: "t1".into(),
            seq: 1,
            status: TurnStatus::InProgress,
            started_at_ms: 1_000,
            items: vec![
                TimelineItem::UserMessage {
                    id: "u1".into(),
                    text: "分析并修复".into(),
                    attachments: Vec::new(),
                    reply_to: None,
                },
                TimelineItem::Thinking {
                    id: "th1".into(),
                    text: "先看看布局结构".into(),
                    estimated_tokens: None,
                    duration_ms: None,
                    finished: false,
                    parent_tool_use_id: None,
                },
                // 子代理正文不得混入主线
                TimelineItem::AssistantText {
                    id: "sub1".into(),
                    markdown: "子代理内部草稿".into(),
                    finished: true,
                    parent_tool_use_id: Some("task-1".into()),
                },
            ],
            ..Default::default()
        });

        let snap = build_agent_pane_preview(&state, 4_000);
        assert!(matches!(
            snap.footer,
            PreviewFooter::Live(LiveActivityPreview::Thinking)
        ));
        assert!(matches!(
            &snap.entries[1],
            PreviewEntry::ThinkingSnippet {
                text: Some(t),
                live: true
            } if t == "先看看布局结构"
        ));

        // 加入计划步骤后优先展示计划进度
        state.turns[0].items.push(TimelineItem::Plan {
            id: "p1".into(),
            steps: vec![
                PlanStep {
                    label: "盘点现状".into(),
                    status: PlanStepStatus::Completed,
                },
                PlanStep {
                    label: "重构微缩画布".into(),
                    status: PlanStepStatus::InProgress,
                },
                PlanStep {
                    label: "跑单测".into(),
                    status: PlanStepStatus::Pending,
                },
            ],
            prev_steps: Vec::new(),
        });
        let snap2 = build_agent_pane_preview(&state, 5_000);
        assert!(matches!(
            &snap2.entries[1],
            PreviewEntry::PlanProgress {
                completed: 1,
                total: 3,
                active_label: Some(lbl),
            } if lbl == "重构微缩画布"
        ));
    }
}
