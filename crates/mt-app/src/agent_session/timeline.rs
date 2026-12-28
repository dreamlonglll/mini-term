//! 原生聊天时间线扁平化投影与 orca 风格渲染。
//!
//! 视觉与结构规范（§4 / §5.2）：
//! - 居中内容列：默认 46rem（736px），外观设置支持 Wide（960px）与 Full；
//! - 列内间距：普通行间 16px，同一回合连续 agent 行收成 8px；
//! - 用户气泡：右对齐、最大宽 80%、14/10 内边距、Markdown 正文；超 8 行或 600 字折叠到 176px +
//!   底部渐隐；下方 22px 槽（2px 上缝 + 20px 按钮）里悬停出 meta（复制 ✓ 1.5s / 回复 / 时间 / 回到此处）；
//! - 助手正文：每条一行、整段 Markdown、流式逐词淡入；单 `~` 不当删除线；每回合一个操作行
//!   （最新常显，旧的悬停显示），见 [`super::message_rows`]；
//! - 回合状态条紧跟用户气泡：`Working for Xs` → `Worked for Xs` / `Interrupted after Xs` / `Failed after Xs`；
//!   回合结束后工作过程默认折叠（点击状态条展开，`›` 转 90°），最后一段正文作为答案始终显示；
//! - 活动行：16px 转圈 + Thinking / Working… / Stopping… / 限流倒计时 / 压缩中。

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, AnyElement, App, Entity, FontWeight, InteractiveElement,
    IntoElement, ParentElement, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder as _, px, relative,
};
use gpui_component::ActiveTheme as _;
use gpui_component::diff::DiffState;
use gpui_component::text::TextViewStyle;
use mt_app_core::agent_session::chat_layout::TRANSCRIPT_COLUMN_PAD_PX;
use mt_app_core::agent_session::{
    AgentRunStatus, AgentThreadState, CompactionSizes, InlineFileDiff, InteractionRecord,
    InteractiveQuestion, KeyedRow, McpIdentity, MessageAttachment, MessageSegment, NewRowsAnchor,
    NewRowsRow, NoticeAction, NoticeKind, NoticeLevel, PendingInteraction, PlanStep,
    PlanStepStatus, RateLimitRetry, ReplyQuote, RunCall, RunCategory, SubagentCallSummary,
    TOOL_OUTPUT_PREVIEW_CHARS, TimelineItem, ToolCategory, ToolLineInput, ToolLineLabel,
    ToolStatus, TurnDiffAggregate, TurnDiffRef, TurnStatus, WebSearchResult, aggregate_turn_diffs,
    classify_chat_image_src, clipboard_line_endings, collect_subagent_summaries,
    completed_plan_steps, diff_plan_steps, extract_candidate_file_paths, fork_context_floor,
    format_run_duration_secs, format_tool_duration, format_turn_elapsed, is_ask_tool_name,
    local_image_count, new_rows_insert_index, parse_compaction_sizes, retry_status_parts,
    run_category, run_shared_category, split_standalone_images, split_streaming_images,
    split_turn_work_and_answer, subagent_group_header, tool_line_label, tool_run_headline,
    turn_offers_fork, without_sent_image_prompt_markers,
};

use crate::i18n::{t, tr};
use crate::menu::{self, MenuEntry, MenuItem};
use crate::ui;
use mt_ui::wave::WaveExt as _;

use super::code_block::{CODE_HEADER_HEIGHT, SessionCodeFeedback};
use super::diff_view::{render_edit_diff_row, render_turn_diff_summary_card};
use super::icons::{
    ICON_ARROW_UP_RIGHT, ICON_BOT, ICON_CHECK, ICON_CHEVRON_RIGHT, ICON_CLOSE, ICON_COPY,
    ICON_FILE, ICON_GIT_FORK, ICON_LIST_CHECKS, ICON_LOADER, ICON_PLUG, ICON_QUOTE, ICON_REPLY,
    ICON_REWIND, ICON_TASK_ACTIVE, ICON_TASK_DONE, ICON_TASK_FAILED, ICON_TASK_PENDING,
    ICON_TASK_SKIPPED, icon, run_category_icon, tool_category_icon,
};
use super::interaction::{render_awaiting_input_row, render_interaction_record};
use super::md_memo::{PathLinks, session_markdown};
use super::message_rows::{
    CompactionState, MessageStyles, cached_text_view, compaction_sizes_text,
    finish_markdown_element, render_activity_line, render_assistant_message, render_compaction_row,
    render_divider_row, render_forked_from_row, render_info_event_notice, render_notice_row,
    render_reasoning_entry, render_turn_status_bar, render_user_bubble,
};
use super::pulse::{breathe, pulse_curve, spin_icon};
use super::theme::{ChatTokens, ChatTypography};
use super::tool_words::{
    plan_delta_text, run_call_counts_text, run_headline_text, subagent_group_headline,
    subagent_state_text, subagent_tokens_text, tool_row_verb_text,
};
use super::{AgentSessionView, menu_icon, pane_menu_options};
use mt_ui::tooltip::TooltipExt as _;

/// 助手正文按独占一行的图片切开后的一段（见 `mt_app_core::agent_session::split_standalone_images`）。
#[derive(Clone, Debug, PartialEq)]
pub(super) enum RowSegment {
    /// 清洗 + 路径链接后的 Markdown。
    Markdown(SharedString),
    Images(Vec<super::chat_images::RowImage>),
    /// ```mermaid 围栏（R3#40）：`fence` 是含围栏的源码（画好之前 / 画不出来时显示它）。
    Mermaid {
        code: std::sync::Arc<str>,
        fence: SharedString,
    },
}

/// 顶部历史加载条的固定高度（orca 的哨兵 40px）。
const HISTORY_LOADER_HEIGHT_PX: f32 = 32.0;

/// 顶部历史加载条的状态（orca `NativeChatHistoryLoader`）。
#[derive(Clone, Debug, PartialEq)]
pub(super) enum HistoryLoaderPhase {
    /// 自动加载开着、没在加载：只占位，什么都不画（orca 的哨兵本身不可见）。
    Idle,
    /// 自动加载已停（上次失败或上次没拿到新行）：显示「Load earlier messages」按钮。
    Manual,
    /// 加载超过 200ms：淡色「Loading earlier messages…」。
    Loading,
    /// 加载失败：红字「Couldn't load earlier messages.」+「Retry」；参数是错误详情（悬停提示）。
    Failed(String),
}

/// 供 `MessageScroller` 变高虚拟化消费的扁平时间线行。
#[derive(Clone, Debug, PartialEq)]
pub(super) enum TimelineRow {
    /// 顶部历史分页加载条（R5#21：仅在有更早回合时出现；固定高度，换状态不顶动下面的正文）。
    HistoryLoader {
        key: String,
        phase: HistoryLoaderPhase,
    },
    /// 离开期间到达的新消息之前插入的「NEW」细分隔线（§5.1：一输入即消失）。
    NewDivider { key: String, compact_top: bool },
    /// 分叉会话继承的历史之后那条「Forked from」分隔线（orca `NativeChatForkedFromRow`，R3#34）。
    ForkedFrom {
        key: String,
        source_id: String,
        source_title: String,
        /// 源会话自己也是 fork（名字带「Fork ·」）。
        source_forked: bool,
        /// 源会话已不在库里：只写「Forked from another chat」，不可点。
        source_missing: bool,
        compact_top: bool,
    },
    UserBubble {
        key: String,
        id: String,
        /// 回复跳转的定位键 `{回合序号}-{条目 id}`（与 `ReplyQuote::message_id` 对得上）。
        message_id: String,
        turn_seq: u64,
        can_rewind: bool,
        text: String,
        /// 气泡 Markdown（单 `~` 转义 + 不可信内容清洗后的正文，投影时算好，渲染不再解析）。
        content: SharedString,
        attachments: Vec<MessageAttachment>,
        reply_to: Option<ReplyQuote>,
        timestamp_ms: i64,
        /// 消息没发出去（连接 / 握手失败）：气泡下画投递失败行，值是错误原文。
        send_failed: Option<String>,
        compact_top: bool,
    },
    /// 回合状态条（orca `NativeChatWorkingStatus`）：紧跟在用户气泡后，运行中实时计时，
    /// 结束后点它折叠 / 展开该回合工作过程。
    TurnStatusBar {
        key: String,
        seq: u64,
        status: TurnStatus,
        /// 已结束回合的总耗时（不知道时为 `None`）。
        duration_ms: Option<u64>,
        /// 进行中回合的实时耗时（每秒随投影刷新）。
        live_elapsed_ms: Option<u64>,
        has_collapsible_work: bool,
        work_expanded: bool,
        has_diff: bool,
        can_rewind: bool,
        /// 最近一次被用户停下的回合：状态条带「▶ Continue」（orca `NativeChatInterruptedContinue`）。
        can_continue: bool,
        compact_top: bool,
    },
    /// 一段工具运行（orca `NativeChatToolRun`）：折叠头 + 成员（推理、任务清单、编辑 diff、工具行）。
    WorkLog {
        key: String,
        is_active: bool,
        entries: Vec<WorkLogEntry>,
        /// 运行头句子（结束后只有一条命令时就是命令本身）；无调用时为空。
        summary_sentence: String,
        /// 运行头图标类别（同类用该类，混合用 `Tool`）；无调用时 `None`。
        header_category: Option<RunCategory>,
        /// 「1 failed, 2 interrupted」（弱色，不标红）。
        counts_text: Option<String>,
        /// 结束且全部成功：头部 12px 弱色 ✓。
        succeeded: bool,
        latest_call_preview: Option<String>,
        /// agent 在这段里看过的图片（折叠头下直接显示）。
        viewed_images: Vec<String>,
        /// 段里只有思考没有调用时不挂运行头。
        show_header: bool,
        compact_top: bool,
    },
    /// 子代理事件行 / 多子代理汇总行（orca `NativeChatSubagentRun`），排在所属运行之后。
    SubagentSummary {
        key: String,
        subagents: Vec<SubagentCallSummary>,
        /// 投影时刻：运行中的组耗时据此每秒跳动。
        now_ms: i64,
        compact_top: bool,
    },
    /// 「Awaiting user input」行（orca `NativeChatAwaitingInputRow`），答完后由提问回执接替。
    AwaitingInput {
        key: String,
        questions: Vec<InteractiveQuestion>,
        compact_top: bool,
    },
    /// 回合尾多文件 diff 汇总卡（Codex 用原生 unified diff，其余从编辑工具聚合）。
    TurnDiffSummary {
        key: String,
        seq: u64,
        aggregate: TurnDiffAggregate,
        compact_top: bool,
    },
    /// 一条助手正文（orca `NativeChatAssistantMessageRow`）：整段 Markdown 一行、key 稳定
    /// （`md-{回合序号}-{条目 id}`），流式时同一行原地增长、逐词淡入。
    AssistantMessage {
        key: String,
        /// `{回合序号}-{条目 id}`：复制反馈 / 回复引用 / 代码块作用域都按它认。
        message_id: String,
        turn_seq: u64,
        /// 渲染用正文（单 `~` 转义 + 清洗；结束后再把已验证存在的文件路径变成链接）。
        content: SharedString,
        raw_markdown: String,
        finished: bool,
        /// 回合的操作行挂在这一条下面（每回合只有最后一段正文有，进行中的回合没有）。
        actions: Option<AssistantActions>,
        /// 这条回复所在回合可以「Fork from this response」（操作行的 Fork 钮 / 右键菜单），值是回合 seq。
        fork_seq: Option<u64>,
        /// 定稿正文里有独占一行的图片时按图片切开的几段（R3#20）；没有时 `None`，照旧整段画 `content`。
        segments: Option<Vec<RowSegment>>,
        compact_top: bool,
    },
    /// 上下文压缩分隔行（orca `NativeChatCompactionRow`）：压缩完成 / 压缩失败。
    CompactionDivider {
        key: String,
        failed: bool,
        sizes: CompactionSizes,
        /// 失败时的完整原因（悬停提示）。
        detail: Option<String>,
        compact_top: bool,
    },
    /// 「Context cleared」整宽分隔线（orca `NativeChatDividerRow`）。
    ContextCleared { key: String, compact_top: bool },
    SystemNotice {
        key: String,
        id: String,
        level: NoticeLevel,
        notice_kind: NoticeKind,
        text: String,
        details: Option<String>,
        action: Option<NoticeAction>,
        /// 交互卡答完留下的结构化记录（审批记录行 / 计划回执 / 提问回执）。
        record: Option<InteractionRecord>,
        is_stale: bool,
        compact_top: bool,
    },
    /// 运行中回合底部活动行（orca `NativeChatTurnActivityLine`）：16px 转圈 + 文案；
    /// 压缩中画成运行中的压缩分隔行。
    ActivityLine {
        key: String,
        label: String,
        /// 限流重试的原始消息（悬停提示）。
        tooltip: Option<String>,
        compacting: bool,
    },
}

/// 回合操作行的数据（orca `NativeChatAgentControls`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AssistantActions {
    /// 回合结束时刻（操作行末尾的时间戳）。
    pub timestamp_ms: Option<i64>,
    /// 全会话最新一条回复：操作行常显；其余悬停才显。
    pub is_latest: bool,
}

impl KeyedRow for TimelineRow {
    fn row_key(&self) -> &str {
        match self {
            Self::HistoryLoader { key, .. }
            | Self::NewDivider { key, .. }
            | Self::ForkedFrom { key, .. }
            | Self::UserBubble { key, .. }
            | Self::TurnStatusBar { key, .. }
            | Self::WorkLog { key, .. }
            | Self::SubagentSummary { key, .. }
            | Self::AwaitingInput { key, .. }
            | Self::TurnDiffSummary { key, .. }
            | Self::AssistantMessage { key, .. }
            | Self::CompactionDivider { key, .. }
            | Self::ContextCleared { key, .. }
            | Self::SystemNotice { key, .. }
            | Self::ActivityLine { key, .. } => key,
        }
    }
}

impl TimelineRow {
    /// 这一行的「紧贴上一行」标记（8px 而不是 16px 的行间距）；没有这个标记的行返回 `None`。
    fn compact_top_mut(&mut self) -> Option<&mut bool> {
        match self {
            Self::UserBubble { compact_top, .. }
            | Self::TurnStatusBar { compact_top, .. }
            | Self::WorkLog { compact_top, .. }
            | Self::SubagentSummary { compact_top, .. }
            | Self::AwaitingInput { compact_top, .. }
            | Self::TurnDiffSummary { compact_top, .. }
            | Self::AssistantMessage { compact_top, .. }
            | Self::CompactionDivider { compact_top, .. }
            | Self::ContextCleared { compact_top, .. }
            | Self::SystemNotice { compact_top, .. }
            | Self::NewDivider { compact_top, .. }
            | Self::ForkedFrom { compact_top, .. } => Some(compact_top),
            Self::HistoryLoader { .. } | Self::ActivityLine { .. } => None,
        }
    }

    /// 回复跳转用：这一行承载的消息定位键（用户气泡 / 助手正文）。
    pub(super) fn message_id(&self) -> Option<&str> {
        match self {
            Self::UserBubble { message_id, .. } | Self::AssistantMessage { message_id, .. } => {
                Some(message_id)
            }
            _ => None,
        }
    }
}

impl TimelineRow {
    /// 判断一次折叠/展开 key 的切换是否影响本行高度，供精准 `remeasure_items` 使用。
    pub(super) fn matches_expand_key(&self, expand_key: &str) -> bool {
        match self {
            Self::WorkLog { key, entries, .. } => {
                expand_key == key
                    || entries.iter().any(|e| {
                        let id = e.id();
                        expand_key == id
                            || expand_key == format!("output-full:{id}")
                            || expand_key == format!("tasks-full:{id}")
                    })
            }
            Self::AwaitingInput { key, .. } => {
                expand_key == key || expand_key.starts_with(&format!("awaiting:{key}"))
            }
            Self::SubagentSummary { key, subagents, .. } => {
                expand_key == key
                    || subagents
                        .iter()
                        .any(|s| expand_key == format!("sub:{}", s.id))
            }
            Self::TurnDiffSummary { key, seq, .. } => {
                expand_key == key
                    || expand_key == format!("turn-diff-all:{seq}")
                    || expand_key.starts_with(&format!("turn-diff-file:{seq}:"))
            }
            Self::UserBubble { id, key, .. } => {
                expand_key == id || expand_key == key || expand_key == format!("user-full:{id}")
            }
            Self::SystemNotice { id, key, .. } => {
                expand_key == id
                    || expand_key == key
                    || expand_key == format!("notice-details:{id}")
                    || expand_key == format!("event:{key}")
                    || expand_key == format!("event-more:{key}")
                    || expand_key.starts_with(&format!("record:{key}"))
            }
            _ => expand_key == self.row_key(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum WorkLogEntry {
    Thinking {
        id: String,
        text: String,
        /// 定稿后把已核实存在的文件路径改写成链接的版本（R3#36：推理正文同样识别）；没有可改的为 `None`。
        linked: Option<String>,
        estimated_tokens: Option<u64>,
        duration_ms: Option<u64>,
        finished: bool,
    },
    Tool {
        id: String,
        category: ToolCategory,
        raw_name: String,
        label: ToolLineLabel,
        output_text: String,
        status: ToolStatus,
        exit_code: Option<i32>,
        duration_ms: Option<u64>,
        web_results: Vec<WebSearchResult>,
    },
    /// 编辑调用 = 一行 diff（orca `NativeChatDiffCard`）。
    EditDiff {
        id: String,
        diff: InlineFileDiff,
        status: ToolStatus,
    },
    /// 任务清单（TodoWrite / update_plan）：相对上一版只列变化。
    TaskList {
        id: String,
        steps: Vec<PlanStep>,
        prev_steps: Vec<PlanStep>,
    },
}

impl WorkLogEntry {
    fn id(&self) -> &str {
        match self {
            Self::Thinking { id, .. }
            | Self::Tool { id, .. }
            | Self::EditDiff { id, .. }
            | Self::TaskList { id, .. } => id,
        }
    }
}

/// 投影附加选项（§5.1 历史分页、NEW 分隔线、§5.2 已验证存在的文件路径表）。
pub(super) struct ProjectOptions<'a> {
    /// `Some(phase)` 时在时间线顶部挂载历史分页提示行。
    pub history_loader: Option<HistoryLoaderPhase>,
    /// 读者回来时定下的 NEW 锚点（R5#8）：锚点之后有正文行时插入 `TimelineRow::NewDivider`。
    pub new_divider: Option<&'a NewRowsAnchor>,
    /// 已在后台批量验证存在的文件路径映射：`候选规范路径 -> 绝对路径`。
    pub verified_file_paths: &'a HashMap<String, String>,
    /// 分叉会话的源会话此刻的情况：`(当前名字，开着时取实时标题；库里已没有它)`。
    pub fork_source: Option<(&'a str, bool)>,
    /// 画的是只读历史窗口（R5#30）：不给「回到此处」「Fork」「Continue」（只对实时状态里的回合有效）。
    pub read_only_window: bool,
}

/// 兼容无附加选项的投影薄包装（用于单测及初始投影）。
#[cfg(test)]
pub(super) fn project_rows(
    state: &AgentThreadState,
    expanded_turns: &HashSet<u64>,
    now_ms: i64,
) -> Vec<TimelineRow> {
    let empty_verified = HashMap::new();
    project_rows_with_options(
        state,
        expanded_turns,
        now_ms,
        &ProjectOptions {
            history_loader: state.has_older_turns.then_some(HistoryLoaderPhase::Idle),
            new_divider: None,
            verified_file_paths: &empty_verified,
            fork_source: None,
            read_only_window: false,
        },
    )
}

/// 将 `AgentThreadState` 投影为 orca 风格的扁平时间线行列表（完整支持 M5 分页、NEW 分隔线与存在文件路径链接）。
pub(super) fn project_rows_with_options(
    state: &AgentThreadState,
    expanded_turns: &HashSet<u64>,
    now_ms: i64,
    opts: &ProjectOptions<'_>,
) -> Vec<TimelineRow> {
    let mut rows = Vec::new();
    if let Some(phase) = &opts.history_loader {
        rows.push(TimelineRow::HistoryLoader {
            key: "history-loader".into(),
            phase: phase.clone(),
        });
    }
    let total_turns = state.turns.len();
    // 「Fork from this response」：最近一次清空上下文之前的回复不给分叉（orca contextFloorSequence）
    let fork_floor = fork_context_floor(state);
    // 分叉会话：继承历史之后画「Forked from」分隔线；继承的回合一个都没载入（分页）时画在最前
    let forked_from_row = state.forked_from.as_ref().map(|origin| {
        let (title, missing) = opts
            .fork_source
            .map(|(title, missing)| (title.to_string(), missing))
            .unwrap_or_else(|| (origin.source_title.clone(), false));
        TimelineRow::ForkedFrom {
            key: "forked-from".into(),
            source_id: origin.source_id.clone(),
            source_title: title,
            source_forked: origin.source_forked,
            source_missing: missing,
            compact_top: true,
        }
    });
    let fork_through = state.forked_from.as_ref().map(|o| o.through_seq);
    // 正文清洗与路径链接按原文记住结果（见 `md_memo`）：旧回合不必每次重新解析
    let links = PathLinks::new(opts.verified_file_paths);
    if let (Some(row), Some(through)) = (forked_from_row.as_ref(), fork_through)
        && state.turns.first().is_none_or(|t| t.seq > through)
    {
        rows.push(row.clone());
    }

    // 每回合一个操作行（orca `NativeChatAgentControls`）：挂在回合最后一段主线正文下，
    // 回合进行中不出；全会话最新的那条常显，其余悬停才显。
    let holders: Vec<Option<String>> = state.turns.iter().map(actions_holder_id).collect();
    let latest_holder: Option<(u64, &str)> = state
        .turns
        .iter()
        .zip(&holders)
        .rev()
        .find_map(|(turn, holder)| holder.as_deref().map(|id| (turn.seq, id)));

    for (turn_idx, turn) in state.turns.iter().enumerate() {
        let is_last_turn = turn_idx + 1 == total_turns;
        let has_later_completed_turn = state.turns[turn_idx + 1..]
            .iter()
            .any(|t| t.status == TurnStatus::Completed);
        let turn_in_progress = turn.status == TurnStatus::InProgress;
        let fork_seq =
            (!opts.read_only_window && turn_offers_fork(turn, fork_floor)).then_some(turn.seq);
        let items = &turn.items;
        let (has_collapsible_work, final_answer_idx) = split_turn_work_and_answer(items);
        let work_expanded = turn_in_progress || expanded_turns.contains(&turn.seq);

        let duration_ms = turn
            .completed_at_ms
            .and_then(|end| end.checked_sub(turn.started_at_ms))
            .filter(|&d| d > 0)
            .map(|d| d as u64);
        let has_diff = turn.turn_diff.is_some();
        let can_rewind = !opts.read_only_window
            && matches!(turn.turn_diff, Some(TurnDiffRef::GitCheckpoint { .. }));
        let holder_id = holders[turn_idx].as_deref();
        // 没发出去的回合：投递失败画在气泡下，不再单独出一张错误卡
        let send_failed: Option<String> = items.iter().find_map(|it| match it {
            TimelineItem::SystemNotice {
                notice_kind: NoticeKind::SendFailed,
                text,
                ..
            } => Some(text.clone()),
            _ => None,
        });

        let mut seg_idx = 0usize;
        let mut emitted_agent_in_turn = false;
        // 最近一次被停下的回合（且重启续跑通知没有自带 Continue）：状态条给「▶ Continue」
        let can_continue = is_last_turn
            && !opts.read_only_window
            && turn.status == TurnStatus::Interrupted
            && !matches!(
                state.status,
                AgentRunStatus::Working | AgentRunStatus::Connecting | AgentRunStatus::Stopping
            )
            && !items.iter().any(|it| {
                matches!(
                    it,
                    TimelineItem::SystemNotice {
                        action: Some(NoticeAction::Continue),
                        ..
                    }
                )
            });

        // 1. 先输出本回合的用户消息（永远可见）
        let mut first_non_user = 0usize;
        while first_non_user < items.len() {
            if let TimelineItem::UserMessage {
                id,
                text,
                attachments,
                reply_to,
            } = &items[first_non_user]
            {
                rows.push(user_bubble_row(
                    turn,
                    id,
                    text,
                    attachments,
                    reply_to.as_ref(),
                    can_rewind,
                    send_failed.clone(),
                ));
                first_non_user += 1;
            } else {
                break;
            }
        }

        // 2. 回合状态条紧跟在用户气泡后（orca：零步骤回合也一样；没有气泡的回合放在最前）。
        //    结束后不知道耗时、也没东西可折叠的回合不出（orca：settled 且无计时不画）
        let show_status_bar = send_failed.is_none()
            && (turn_in_progress || duration_ms.is_some() || has_collapsible_work || can_continue);
        if show_status_bar {
            rows.push(TimelineRow::TurnStatusBar {
                key: format!("turn-status-{}", turn.seq),
                seq: turn.seq,
                status: turn.status,
                duration_ms: if turn_in_progress { None } else { duration_ms },
                live_elapsed_ms: turn_in_progress
                    .then(|| now_ms.saturating_sub(turn.started_at_ms).max(0) as u64),
                has_collapsible_work,
                work_expanded,
                has_diff,
                can_rewind,
                can_continue,
                compact_top: false,
            });
            emitted_agent_in_turn = true;
        }

        // 3. 遍历本回合非用户条目
        let mut active_work_log_shown = false;
        let mut i = first_non_user;
        while i < items.len() {
            let is_final_answer = Some(i) == final_answer_idx;
            let is_notice = matches!(&items[i], TimelineItem::SystemNotice { .. });

            // 已完成回合未展开工作过程时，跳过思考 / 工具 / 任务清单 / 中间文本，仅展示最终答案与通知
            if !work_expanded && !is_final_answer && !is_notice {
                i += 1;
                continue;
            }

            if is_work_log_item(&items[i]) {
                let start = i;
                while i < items.len() && is_work_log_item(&items[i]) {
                    i += 1;
                }
                let seg_items = &items[start..i];
                // 段落之后只剩通知（审批记录这类会接在工具后面）就还算回合末尾；段里还有工具在跑
                // 也算进行中 —— 只看「是不是最后一条」会把还在跑的命令画成已完成
                let at_tail = items[i..]
                    .iter()
                    .all(|it| matches!(it, TimelineItem::SystemNotice { .. }));
                let seg_running = seg_items.iter().any(|it| {
                    matches!(
                        it,
                        TimelineItem::ToolCall {
                            status: ToolStatus::Running | ToolStatus::WaitingApproval,
                            ..
                        }
                    )
                });
                let is_active = is_last_turn && turn_in_progress && (at_tail || seg_running);
                if let Some(mut row) = build_work_log_row(
                    turn.seq,
                    seg_idx,
                    is_active,
                    seg_items,
                    emitted_agent_in_turn,
                ) {
                    link_finished_reasoning(&mut row, &links);
                    rows.push(row);
                    emitted_agent_in_turn = true;
                    // 只有停在末尾的进行中摘要才顶替底部活动行；后面已经在出正文时活动行照常
                    active_work_log_shown |= is_active && at_tail;
                    seg_idx += 1;
                }
                // 子代理不进运行成员，在所属运行之后单独成行（不再挂到回合末尾，免得与最终回复下重复）
                let seg_sub_ids: Vec<&str> = seg_items
                    .iter()
                    .filter_map(|it| match it {
                        TimelineItem::ToolCall {
                            id,
                            category: ToolCategory::Subagent,
                            parent_tool_use_id: None,
                            ..
                        } => Some(id.as_str()),
                        _ => None,
                    })
                    .collect();
                if !seg_sub_ids.is_empty() {
                    let subagents: Vec<SubagentCallSummary> = collect_subagent_summaries(items)
                        .into_iter()
                        .filter(|s| seg_sub_ids.contains(&s.id.as_str()))
                        .collect();
                    if !subagents.is_empty() {
                        rows.push(TimelineRow::SubagentSummary {
                            key: format!("subagents-{}-{start}", turn.seq),
                            subagents,
                            now_ms,
                            compact_top: emitted_agent_in_turn,
                        });
                        emitted_agent_in_turn = true;
                    }
                }
                continue;
            }

            match &items[i] {
                TimelineItem::UserMessage {
                    id,
                    text,
                    attachments,
                    reply_to,
                } => {
                    rows.push(user_bubble_row(
                        turn,
                        id,
                        text,
                        attachments,
                        reply_to.as_ref(),
                        can_rewind,
                        None,
                    ));
                    emitted_agent_in_turn = false;
                }
                TimelineItem::AssistantText {
                    id,
                    markdown,
                    finished,
                    ..
                } if !markdown.trim().is_empty() => {
                    // 整段一行：跨段的引用式链接定义、松散列表不再被拆块切断（R3#47 / #14）
                    let sanitized = session_markdown(markdown, *finished);
                    // 文件路径链接只在定稿后加：流式期间改写前文会让淡入退化成整段直出
                    let content = if *finished {
                        links.linkify(&sanitized).unwrap_or(sanitized)
                    } else {
                        sanitized
                    };
                    let actions = (holder_id == Some(id.as_str())).then(|| AssistantActions {
                        timestamp_ms: turn.completed_at_ms,
                        is_latest: latest_holder == Some((turn.seq, id.as_str())),
                    });
                    // 独占一行的图片与 mermaid：定稿后整段切；流式中只切已经收尾的行（R3#20，
                    // 前面各段下标不变，正在长的那段一直是同一个 TextView，淡入不被打断）
                    let segments = if *finished {
                        split_standalone_images(markdown)
                    } else {
                        split_streaming_images(markdown)
                    }
                    .map(|segs| row_segments(segs, &state.cwd, &links, *finished));
                    rows.push(TimelineRow::AssistantMessage {
                        key: format!("md-{}-{id}", turn.seq),
                        message_id: format!("{}-{id}", turn.seq),
                        turn_seq: turn.seq,
                        content,
                        raw_markdown: markdown.clone(),
                        finished: *finished,
                        actions,
                        fork_seq,
                        segments,
                        compact_top: emitted_agent_in_turn,
                    });
                    emitted_agent_in_turn = true;
                }
                TimelineItem::SystemNotice {
                    id,
                    level,
                    notice_kind,
                    text,
                    details,
                    action,
                    record,
                } => {
                    let key = format!("notice-{}-{id}", turn.seq);
                    match notice_kind {
                        // 投递失败已画在气泡下
                        NoticeKind::SendFailed => {}
                        // 回合还在跑时限流 / 重试由活动行说（orca：重试是瞬时活动态，不出卡片）；
                        // 回合结束后这条记录才作为历史留在原位
                        NoticeKind::RateLimited if turn_in_progress => {}
                        NoticeKind::ContextCompacted => {
                            rows.push(TimelineRow::CompactionDivider {
                                key,
                                failed: false,
                                sizes: parse_compaction_sizes(details.as_deref()),
                                detail: None,
                                compact_top: emitted_agent_in_turn,
                            });
                            emitted_agent_in_turn = true;
                        }
                        NoticeKind::CompactFailed => {
                            rows.push(TimelineRow::CompactionDivider {
                                key,
                                failed: true,
                                sizes: CompactionSizes::default(),
                                detail: Some(text.clone()),
                                compact_top: emitted_agent_in_turn,
                            });
                            emitted_agent_in_turn = true;
                        }
                        NoticeKind::ContextCleared => {
                            rows.push(TimelineRow::ContextCleared {
                                key,
                                compact_top: emitted_agent_in_turn,
                            });
                            emitted_agent_in_turn = true;
                        }
                        _ => {
                            let is_stale = has_later_completed_turn
                                && *notice_kind != NoticeKind::ApprovalDecision
                                && !matches!(level, NoticeLevel::Info);
                            rows.push(TimelineRow::SystemNotice {
                                key,
                                id: id.clone(),
                                level: *level,
                                notice_kind: *notice_kind,
                                // 重启收尾提示由 core 归约器落一句固定英文，界面按当前语言重写
                                text: if *notice_kind == NoticeKind::InterruptedOnRestart {
                                    t("agentSession", "noticeInterruptedOnRestart").to_string()
                                } else {
                                    text.clone()
                                },
                                details: details.clone(),
                                action: *action,
                                record: record.clone(),
                                is_stale,
                                compact_top: emitted_agent_in_turn,
                            });
                            emitted_agent_in_turn = true;
                        }
                    }
                }
                TimelineItem::AssistantText { .. }
                | TimelineItem::Thinking { .. }
                | TimelineItem::ToolCall { .. }
                | TimelineItem::Plan { .. } => {}
            }
            i += 1;
        }

        // 4. 回合尾多文件 diff 汇总卡（Codex 用原生 unified diff，其余由编辑类工具聚合）
        if !turn_in_progress && let Some(aggregate) = aggregate_turn_diffs(turn) {
            rows.push(TimelineRow::TurnDiffSummary {
                key: format!("turn-diff-summary-{}", turn.seq),
                seq: turn.seq,
                aggregate,
                compact_top: emitted_agent_in_turn,
            });
        }

        // 5. 提问挂着时在时间线里占一行「Awaiting user input」（orca 时间线里的问答占位），
        //    它已经说了「在等你」，底部的「等待回答」活动行就不再重复
        let mut awaiting_shown = false;
        if turn_in_progress
            && is_last_turn
            && let Some(PendingInteraction::UserQuestion {
                request_id,
                questions,
                ..
            }) = state.pending_interactions.first()
        {
            rows.push(TimelineRow::AwaitingInput {
                key: format!("awaiting-{request_id}"),
                questions: questions.clone(),
                compact_top: emitted_agent_in_turn,
            });
            awaiting_shown = true;
        }

        // 6. 运行中回合在末尾放一条活动行。末尾已有进行中的工具摘要行（自带脉冲点、「正在…」与
        //    最新调用）时，普通的「Thinking / Working…」就是在重复「正在跑」，省掉；等审批 / 停止中 /
        //    限流 / 压缩 / 连接中说的是别的事，照常显示
        if turn_in_progress && !awaiting_shown {
            let activity = active_turn_activity(state, turn, now_ms);
            if activity.distinct || !active_work_log_shown {
                rows.push(TimelineRow::ActivityLine {
                    key: format!("activity-{}", turn.seq),
                    label: activity.label,
                    tooltip: activity.tooltip,
                    compacting: activity.compacting,
                });
            }
        }

        if fork_through == Some(turn.seq)
            && let Some(row) = forked_from_row.as_ref()
        {
            rows.push(row.clone());
        }
    }

    // R5#8：离开期间新到（或继续长）的第一行之前插入 NEW 分隔线
    if let Some(anchor) = opts.new_divider
        && let Some(insert_at) = new_rows_insert_index(anchor, &new_rows_view(&rows))
    {
        rows.insert(
            insert_at,
            TimelineRow::NewDivider {
                key: "new-divider".into(),
                compact_top: true,
            },
        );
    }

    make_room_for_hover_controls(&mut rows);
    rows
}

/// 带底部悬停操作行的行（用户气泡、旧回复）的操作条绝对定位在正文 / 气泡下方 22px 槽
/// （2px 上缝与 20px 按钮）里，本行外层自带 8px 底部留白；紧跟着的那一行要是贴着上一行（8px），
/// 合计只有 16px，操作行一出来就会压到它（预览版 E2E：盖住紧跟着的系统提示行）。这里把紧跟其后的
/// 行退回整档间距（16px，合计 24px），操作行上下各有 2px 呼吸缝，既不穿上方底边也不压下一行。
fn make_room_for_hover_controls(rows: &mut [TimelineRow]) {
    for ix in 1..rows.len() {
        let hover_controls_above = matches!(
            &rows[ix - 1],
            TimelineRow::AssistantMessage {
                actions: Some(AssistantActions {
                    is_latest: false,
                    ..
                }),
                ..
            } | TimelineRow::UserBubble {
                send_failed: None,
                ..
            }
        );
        if hover_controls_above && let Some(compact) = rows[ix].compact_top_mut() {
            *compact = false;
        }
    }
}

/// 子代理 sheet 里那条时间线的回合序号偏移：行 key（`worklog-{seq}-…`）与主时间线错开，
/// 展开 / 折叠状态互不串。
const SUBAGENT_SHEET_SEQ_BASE: u64 = 1 << 40;

/// 子代理 sheet 的正文（R4#42，orca `NativeChatSubagentTranscripts`）。
pub(super) struct SubagentSheetData {
    /// Task 调用本身：状态、输出、开始时刻、角色 / 模型 / tokens。
    pub summary: SubagentCallSummary,
    pub prompt: Option<String>,
    /// 子代理自己的那条时间线（摘掉归属后当一条主线回合投影，去掉回合状态条 / 活动行 /
    /// diff 汇总 / 回复操作行这些主对话才有的东西）。
    pub rows: Vec<TimelineRow>,
    pub ending: Option<mt_app_core::agent_session::SubagentEnding>,
}

/// 投影一个子代理的 sheet 正文；找不到这个子代理（被分页卸掉 / 回退删了）返回 `None`。
pub(super) fn project_subagent_rows(
    state: &AgentThreadState,
    sub_id: &str,
    now_ms: i64,
    verified: &HashMap<String, String>,
) -> Option<SubagentSheetData> {
    use mt_app_core::agent_session::{
        AgentTurn, last_own_prose, subagent_ending, subagent_own_items, subagent_prompt,
    };
    let (seq, task, own) = subagent_own_items(state, sub_id)?;
    let TimelineItem::ToolCall {
        input_json,
        output_text,
        status,
        started_at_ms,
        ..
    } = &task
    else {
        return None;
    };
    let summary = collect_subagent_summaries(std::slice::from_ref(&task))
        .into_iter()
        .next()?;
    let ending = subagent_ending(*status, output_text, last_own_prose(&own), !own.is_empty());
    let running = matches!(status, ToolStatus::Running | ToolStatus::WaitingApproval);
    let sheet_seq = SUBAGENT_SHEET_SEQ_BASE + seq;
    let mut sub_state = AgentThreadState::new(
        state.id.clone(),
        state.project_id.clone(),
        state.driver,
        state.cwd.clone(),
        None,
        0,
    );
    sub_state.turns.push(AgentTurn {
        id: format!("subagent-{sub_id}"),
        seq: sheet_seq,
        status: if running {
            TurnStatus::InProgress
        } else {
            TurnStatus::Completed
        },
        started_at_ms: started_at_ms.unwrap_or(now_ms),
        items: own,
        ..Default::default()
    });
    let expanded_turns: HashSet<u64> = [sheet_seq].into_iter().collect();
    let rows = project_rows_with_options(
        &sub_state,
        &expanded_turns,
        now_ms,
        &ProjectOptions {
            history_loader: None,
            new_divider: None,
            verified_file_paths: verified,
            fork_source: None,
            read_only_window: false,
        },
    )
    .into_iter()
    .filter(|row| {
        !matches!(
            row,
            TimelineRow::TurnStatusBar { .. }
                | TimelineRow::ActivityLine { .. }
                | TimelineRow::TurnDiffSummary { .. }
                | TimelineRow::AwaitingInput { .. }
        )
    })
    .map(|mut row| {
        if let TimelineRow::AssistantMessage {
            actions, fork_seq, ..
        } = &mut row
        {
            *actions = None;
            *fork_seq = None;
        }
        row
    })
    .collect();
    Some(SubagentSheetData {
        summary,
        prompt: subagent_prompt(input_json),
        rows,
        ending,
    })
}

/// 切开的正文 → 渲染段：文字照旧清洗（图片退 alt、HTML 惰化），定稿后再加路径链接（流式期间
/// 改写前文会让淡入退化成整段直出），图片按来源分类。定稿的段清洗 / 链接结果走备忘（`md_memo`）。
fn row_segments(
    segments: Vec<MessageSegment>,
    cwd: &Path,
    links: &PathLinks<'_>,
    finished: bool,
) -> Vec<RowSegment> {
    segments
        .into_iter()
        .map(|seg| match seg {
            MessageSegment::Text(text) => {
                let sanitized = session_markdown(&text, finished);
                RowSegment::Markdown(if finished {
                    links.linkify(&sanitized).unwrap_or(sanitized)
                } else {
                    sanitized
                })
            }
            MessageSegment::Mermaid { code, fence } => RowSegment::Mermaid {
                code: std::sync::Arc::from(code),
                fence: SharedString::from(fence),
            },
            MessageSegment::Images(images) => RowSegment::Images(
                images
                    .into_iter()
                    .map(|image| super::chat_images::RowImage {
                        src: classify_chat_image_src(&image.src, cwd),
                        alt: image.alt,
                        href: image.href,
                    })
                    .collect(),
            ),
        })
        .collect()
}

/// 定稿的推理正文里已核实存在的文件路径改写成链接（存进 `linked`，查找仍按原文）。
fn link_finished_reasoning(row: &mut TimelineRow, links: &PathLinks<'_>) {
    let TimelineRow::WorkLog { entries, .. } = row else {
        return;
    };
    for entry in entries {
        if let WorkLogEntry::Thinking {
            text,
            linked,
            finished: true,
            ..
        } = entry
            && let Some(out) = links.linkify(text)
            && out.as_ref() != text.as_str()
        {
            *linked = Some(out.to_string());
        }
    }
}

/// 时间线行在 NEW 判定里的样子（orca 只给有日志位置的正文行标：活动行、加载条、各种分隔线不算）。
pub(super) fn new_rows_view(rows: &[TimelineRow]) -> Vec<NewRowsRow<'_>> {
    rows.iter()
        .map(|r| NewRowsRow {
            key: r.row_key(),
            counts: !matches!(
                r,
                TimelineRow::ActivityLine { .. }
                    | TimelineRow::NewDivider { .. }
                    | TimelineRow::HistoryLoader { .. }
                    | TimelineRow::ForkedFrom { .. }
            ),
            size: match r {
                TimelineRow::AssistantMessage { raw_markdown, .. } => raw_markdown.len(),
                TimelineRow::WorkLog { entries, .. } => entries.len(),
                _ => 0,
            },
        })
        .collect()
}

/// 回合进行中时助手正在写的那一行（最后一条回复或运行段，orca `nativeChatLeftAt` 的 writer）。
pub(super) fn writing_row_key<'a>(
    state: &AgentThreadState,
    rows: &'a [TimelineRow],
) -> Option<&'a str> {
    if state
        .turns
        .last()
        .is_none_or(|t| t.status != TurnStatus::InProgress)
    {
        return None;
    }
    rows.iter()
        .rev()
        .find(|r| {
            matches!(
                r,
                TimelineRow::AssistantMessage { .. } | TimelineRow::WorkLog { .. }
            )
        })
        .map(|r| r.row_key())
}

/// 运行中回合活动行的内容（orca `NativeChatTurnActivityLine` 的优先级：停止中 → 限流重试 →
/// 压缩中 → 等审批 / 等回答 → 连接中 → 思考 → 工作中）。
struct TurnActivity {
    label: String,
    /// 限流重试的原始消息（悬停提示）。
    tooltip: Option<String>,
    compacting: bool,
    /// 说的是「正在跑」之外的事：末尾有进行中的工具摘要时也照常显示。
    distinct: bool,
}

impl TurnActivity {
    fn plain(label: impl Into<String>, distinct: bool) -> Self {
        Self {
            label: label.into(),
            tooltip: None,
            compacting: false,
            distinct,
        }
    }
}

/// 限流活动行文案（orca `formatNativeChatRetryLabel` 的 8 种变体）：
/// `Rate limited · retrying in 12s (2/10)`，倒计时走完只剩「retrying」，服务端繁忙换成「Server busy」。
pub(super) fn retry_activity_label(retry: &RateLimitRetry, now_ms: i64) -> String {
    let parts = retry_status_parts(retry, now_ms);
    let kind = if parts.server_busy {
        t("agentSession", "retryKindServerBusy")
    } else {
        t("agentSession", "retryKindRateLimited")
    };
    match (parts.remaining_secs, parts.attempt) {
        (Some(secs), Some((attempt, max))) => tr!(
            "agentSession",
            "retryInCount",
            kind = kind,
            duration = format_turn_elapsed(secs * 1000),
            attempt = attempt,
            max = max
        ),
        (Some(secs), None) => tr!(
            "agentSession",
            "retryIn",
            kind = kind,
            duration = format_turn_elapsed(secs * 1000)
        ),
        (None, Some((attempt, max))) => tr!(
            "agentSession",
            "retryingCount",
            kind = kind,
            attempt = attempt,
            max = max
        ),
        (None, None) => tr!("agentSession", "retrying", kind = kind),
    }
}

fn active_turn_activity(
    state: &AgentThreadState,
    turn: &mt_app_core::agent_session::AgentTurn,
    now_ms: i64,
) -> TurnActivity {
    if state.status == AgentRunStatus::Stopping {
        return TurnActivity::plain(t("agentSession", "statusStopping"), true);
    }
    if let Some(retry) = &state.rate_limit_retry {
        return TurnActivity {
            label: retry_activity_label(retry, now_ms),
            tooltip: retry.raw_message.clone(),
            compacting: false,
            distinct: true,
        };
    }
    if let Some(banner) = state.rate_limit_banner.as_deref()
        && !banner.trim().is_empty()
    {
        return TurnActivity::plain(banner, true);
    }
    if state.compacting {
        return TurnActivity {
            label: t("agentSession", "compactingContext").to_string(),
            tooltip: None,
            compacting: true,
            distinct: true,
        };
    }
    if let Some(first) = state.pending_interactions.first() {
        let label = match first {
            PendingInteraction::ToolApproval { .. } | PendingInteraction::PlanApproval { .. } => {
                t("agentSession", "waitingApproval")
            }
            PendingInteraction::UserQuestion { .. } => t("agentSession", "waitingQuestion"),
        };
        return TurnActivity::plain(label, true);
    }
    if state.status == AgentRunStatus::Connecting {
        let agent = state.driver.label();
        return TurnActivity::plain(tr!("agentSession", "sendingToAgent", agent = agent), true);
    }
    if matches!(
        turn.items.last(),
        Some(TimelineItem::Thinking {
            finished: false,
            ..
        })
    ) {
        return TurnActivity::plain(t("agentSession", "thinkingRunning"), false);
    }
    TurnActivity::plain(t("agentSession", "statusWorking"), false)
}

/// 用户气泡行（投影时把 Markdown 清洗好，渲染时不再解析）。这次发送写进去的 `[Image #k]` 不画
/// （图片已经在文字上方），复制 / 回复 / 大纲也不带（orca `withoutSentImagePromptMarkers`）。
fn user_bubble_row(
    turn: &mt_app_core::agent_session::AgentTurn,
    id: &str,
    text: &str,
    attachments: &[MessageAttachment],
    reply_to: Option<&ReplyQuote>,
    can_rewind: bool,
    send_failed: Option<String>,
) -> TimelineRow {
    let text = without_sent_image_prompt_markers(text, local_image_count(attachments));
    TimelineRow::UserBubble {
        key: format!("user-{}-{id}", turn.seq),
        id: id.to_string(),
        message_id: format!("{}-{id}", turn.seq),
        turn_seq: turn.seq,
        can_rewind,
        text: text.to_string(),
        content: session_markdown(&text, true),
        attachments: attachments.to_vec(),
        reply_to: reply_to.cloned(),
        timestamp_ms: turn.started_at_ms,
        send_failed,
        compact_top: false,
    }
}

/// 回合操作行挂在哪条正文下：回合结束后最后一段非空主线正文（orca：每回合一个，进行中不出）。
fn actions_holder_id(turn: &mt_app_core::agent_session::AgentTurn) -> Option<String> {
    if turn.status == TurnStatus::InProgress {
        return None;
    }
    turn.items.iter().rev().find_map(|item| match item {
        TimelineItem::AssistantText {
            id,
            markdown,
            parent_tool_use_id: None,
            ..
        } if !markdown.trim().is_empty() => Some(id.clone()),
        _ => None,
    })
}

/// 归入工作过程段的条目（任务清单是运行成员，orca `NativeChatToolRunMembers`）。子代理的正文 / 思考也算（被段吸收、不单独成行，挂在 Task 汇总下），
/// 这样它们与主线交错到达时既不混进主回复，也不把一段工作过程拆成两段。
fn is_work_log_item(item: &TimelineItem) -> bool {
    matches!(
        item,
        TimelineItem::Thinking { .. } | TimelineItem::ToolCall { .. } | TimelineItem::Plan { .. }
    ) || item.is_subagent_prose()
}

fn build_work_log_row(
    turn_seq: u64,
    seg_idx: usize,
    is_active: bool,
    items: &[TimelineItem],
    compact_top: bool,
) -> Option<TimelineRow> {
    // TodoWrite / update_plan 已经化成任务清单条目时，同名工具调用不再另起一行
    let has_plan = items
        .iter()
        .any(|it| matches!(it, TimelineItem::Plan { .. }));
    let mut entries = Vec::with_capacity(items.len());
    let mut calls: Vec<(RunCategory, Option<String>)> = Vec::new();
    let mut failed_count = 0usize;
    let mut interrupted_count = 0usize;
    let mut all_completed = true;
    let mut latest_running: Option<String> = None;
    let mut latest_any: Option<String> = None;
    let mut viewed_images: Vec<String> = Vec::new();

    for it in items {
        match it {
            TimelineItem::Thinking {
                id,
                text,
                estimated_tokens,
                duration_ms,
                finished,
                parent_tool_use_id: None,
            } => entries.push(WorkLogEntry::Thinking {
                id: id.clone(),
                text: text.clone(),
                linked: None,
                estimated_tokens: *estimated_tokens,
                duration_ms: *duration_ms,
                finished: *finished,
            }),
            TimelineItem::Plan {
                id,
                steps,
                prev_steps,
            } => {
                calls.push((RunCategory::Plan, None));
                entries.push(WorkLogEntry::TaskList {
                    id: format!("{turn_seq}-{id}"),
                    steps: steps.clone(),
                    prev_steps: prev_steps.clone(),
                });
            }
            TimelineItem::ToolCall {
                id,
                category,
                name,
                summary,
                input_json,
                output_text,
                file_diff,
                status,
                exit_code,
                duration_ms,
                parent_tool_use_id,
                meta,
                ..
            } => {
                // 子代理内部工具收在子代理行下；子代理本身单独成行；提问由「Awaiting user input」/回执占位
                if parent_tool_use_id.is_some()
                    || *category == ToolCategory::Subagent
                    || is_ask_tool_name(name)
                    || (*category == ToolCategory::Todo && has_plan)
                {
                    continue;
                }
                // orca `NativeChatToolRunCallCounts`：失败与被拒都算 failed，被 Stop 截断的单算 interrupted
                match status {
                    ToolStatus::Failed | ToolStatus::Denied => failed_count += 1,
                    ToolStatus::Interrupted => interrupted_count += 1,
                    _ => {}
                }
                if *status != ToolStatus::Completed {
                    all_completed = false;
                }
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
                let command = label.is_command.then(|| {
                    label
                        .command_detail
                        .clone()
                        .unwrap_or_else(|| label.title.clone())
                });
                calls.push((run_category(*category, name), command));
                for path in &meta.output_images {
                    if !viewed_images.contains(path) {
                        viewed_images.push(path.clone());
                    }
                }
                // orca `describeLatestToolCall`：命令只说命令，其它「工具名 目标」
                let preview = if label.is_command || label.target.is_empty() {
                    if label.target.is_empty() {
                        name.clone()
                    } else {
                        label.target.clone()
                    }
                } else {
                    format!("{name} {}", label.target)
                };
                if matches!(status, ToolStatus::Running | ToolStatus::WaitingApproval) {
                    latest_running = Some(preview.clone());
                }
                latest_any = Some(preview);
                match file_diff {
                    Some(diff) => entries.push(WorkLogEntry::EditDiff {
                        id: id.clone(),
                        diff: diff.clone(),
                        status: *status,
                    }),
                    None => entries.push(WorkLogEntry::Tool {
                        id: id.clone(),
                        category: *category,
                        raw_name: name.clone(),
                        label,
                        output_text: output_text.clone(),
                        status: *status,
                        exit_code: *exit_code,
                        duration_ms: *duration_ms,
                        web_results: meta.web_results.clone(),
                    }),
                }
            }
            _ => {}
        }
    }

    if entries.is_empty() {
        return None;
    }

    let run_calls: Vec<RunCall<'_>> = calls
        .iter()
        .map(|(category, command)| RunCall {
            category: *category,
            command: command.as_deref(),
        })
        .collect();
    let headline = tool_run_headline(&run_calls, is_active);
    let categories: Vec<RunCategory> = calls.iter().map(|(c, _)| *c).collect();
    Some(TimelineRow::WorkLog {
        key: format!("worklog-{turn_seq}-{seg_idx}"),
        is_active,
        entries,
        summary_sentence: headline
            .as_ref()
            .map(|h| run_headline_text(h, is_active))
            .unwrap_or_default(),
        header_category: (!categories.is_empty())
            .then(|| run_shared_category(&categories).unwrap_or(RunCategory::Tool)),
        counts_text: run_call_counts_text(failed_count, interrupted_count),
        succeeded: !is_active && failed_count == 0 && interrupted_count == 0 && all_completed,
        latest_call_preview: if is_active {
            latest_running.or(latest_any)
        } else {
            None
        },
        viewed_images,
        show_header: headline.is_some(),
        compact_top,
    })
}

/// 会话正文 Markdown 排版样式（orca 阶梯：h1/h2/h3 = 1.29/1.14/1.07em 加粗 600、
/// 表格 0.93em、行内代码底色、代码块 30px 头部预留与可选换行）。
pub(super) fn session_markdown_style(
    tokens: ChatTokens,
    typo: ChatTypography,
    wrap_code: bool,
    cx: &mut App,
) -> TextViewStyle {
    let mut code_block = gpui::StyleRefinement::default();
    {
        let text = &mut code_block.text;
        text.font_size = Some(typo.code_size().into());
        text.line_height = Some(relative(1.54));
        if wrap_code {
            text.white_space = Some(gpui::WhiteSpace::Normal);
        }
    }
    code_block.background = Some(tokens.code_bg.into());
    code_block.border_widths = gpui::EdgesRefinement {
        top: Some(px(1.0).into()),
        right: Some(px(1.0).into()),
        bottom: Some(px(1.0).into()),
        left: Some(px(1.0).into()),
    };
    code_block.border_color = Some(tokens.code_border);
    code_block.corner_radii = gpui::CornersRefinement {
        top_left: Some(px(tokens.code_radius).into()),
        top_right: Some(px(tokens.code_radius).into()),
        bottom_right: Some(px(tokens.code_radius).into()),
        bottom_left: Some(px(tokens.code_radius).into()),
    };
    code_block.padding.top = Some(px(CODE_HEADER_HEIGHT).into());

    TextViewStyle {
        highlight_theme: cx.theme().highlight_theme.clone(),
        is_dark: tokens.is_dark,
        heading_base_font_size: typo.body_size(),
        paragraph_gap: gpui::rems(0.65),
        code_block,
        inline_code: gpui::HighlightStyle {
            color: Some(tokens.text_strong),
            background_color: Some(tokens.inline_code_bg),
            ..Default::default()
        },
        ..Default::default()
    }
    .heading_font_size(|level, base| match level {
        1 => base * 1.29,
        2 => base * 1.14,
        3 => base * 1.07,
        _ => base,
    })
}

/// 居中阅读列包装：外层左右留白 `typo.inset_x_px`（orca `nativeChatTranscriptOuterClass`：rail
/// 显示时 `px-9`，否则 `px-3 sm:px-4`），内容列按 `typo.max_width_px` 限宽（736 / 960 / Full）
/// 并自带 5px 内边距（`px-[5px]`）。
pub(super) fn centered(typo: ChatTypography, child: impl IntoElement) -> gpui::Div {
    let mut inner = div().w_full().min_w_0().px(px(TRANSCRIPT_COLUMN_PAD_PX));
    if let Some(max_w) = typo.max_width_px {
        inner = inner.max_w(px(max_w));
    }
    div()
        .w_full()
        .flex()
        .justify_center()
        .px(px(typo.inset_x_px))
        .child(inner.child(child))
}

/// 行间距骑在无交互的外层包装上（不进任何 hitbox）：上一行绝对定位在它下方 16px 槽里的
/// 操作行 / 悬停 meta 才不会被这一行盖住。
pub(super) fn row_top_gap(ix: usize, compact_top: bool) -> gpui::Pixels {
    if ix == 0 {
        px(0.0)
    } else if compact_top {
        px(8.0)
    } else {
        px(16.0)
    }
}

/// 渲染一行要用到的视图级上下文（一帧一份）。
pub(super) struct RowEnv<'a> {
    /// 视图级 Markdown `TextViewState` 缓存（主时间线开启，子代理 sheet 传 `None` 走独立渲染）。
    pub markdown_cache: Option<&'a super::markdown_cache::MarkdownCacheHandle>,
    /// 主内容列可用宽度（px），供首次异步解析期的保守占位高度估算使用。
    pub markdown_content_width_px: f32,
    pub cwd: &'a Path,
    pub tokens: ChatTokens,
    pub typo: ChatTypography,
    pub expanded: &'a HashSet<String>,
    pub copied_msg_id: Option<&'a str>,
    pub code_feedback: &'a Entity<SessionCodeFeedback>,
    pub diff_cache: &'a HashMap<String, (Entity<DiffState>, usize)>,
    /// 组件版 Markdown 样式：交互卡、提问回执、子代理结果等 B3 行仍用它。
    pub text_style: &'a TextViewStyle,
    /// 消息正文的 gpui-base 样式（链接色 / 选区色 / 行内代码描边等，见 `message_rows`）。
    pub md: &'a MessageStyles,
    /// 回复跳转的落点行（描 1.5s 的环）。
    pub landing_key: Option<&'a str>,
    /// 会话正忙（运行中 / 连接中 / 停止中）：「回到此处」不可用。
    pub chat_busy: bool,
    /// 正在分叉的回合（Fork 钮转圈，其余 Fork 钮暂时不可点）。
    pub fork_pending: Option<u64>,
    /// 只读页签（子代理的记录）：不给「回复」「回到此处」。
    pub read_only: bool,
    /// 消息里链接点击的上下文（相对路径基准、toast 归属）。
    pub link_ctx: &'a std::sync::Arc<super::message_rows::MessageLinkCtx>,
}

/// 渲染单行扁平时间线条目（适配 `MessageScroller` 回调签名）。
/// `search_match`：`Some(true)` = 当前查找命中项（橙 60%），`Some(false)` = 其他匹配项（黄 50%）。
pub(super) fn render_row(
    row: &TimelineRow,
    ix: usize,
    search_match: Option<bool>,
    env: &RowEnv<'_>,
    view: Entity<AgentSessionView>,
    cx: &mut App,
) -> AnyElement {
    let RowEnv {
        cwd,
        tokens,
        typo,
        expanded,
        copied_msg_id,
        diff_cache,
        text_style,
        ..
    } = *env;
    let rendered = match row {
        TimelineRow::HistoryLoader { phase, .. } => {
            // 固定高度：换状态（空白 → 加载中 → 失败）不顶动下面的正文（orca 的哨兵在流外）
            let view_click = view.clone();
            let body = match phase {
                HistoryLoaderPhase::Idle => div().into_any_element(),
                HistoryLoaderPhase::Loading => div()
                    .text_size(typo.xxs_size())
                    .text_color(ui::with_alpha(tokens.text_muted, 0.7))
                    .child(t("agentSession", "loadingOlderMessages"))
                    .into_any_element(),
                HistoryLoaderPhase::Failed(err) => div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("agent-history-loader-error")
                            .text_size(typo.xxs_size())
                            .text_color(tokens.error)
                            .tip(truncate_display(err, 600))
                            .child(t("agentSession", "loadOlderFailed")),
                    )
                    .child(
                        div()
                            .id("agent-history-loader-retry")
                            .h(px(22.0))
                            .px(px(8.0))
                            .flex()
                            .items_center()
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(tokens.border_soft)
                            .cursor_pointer()
                            .hover(move |s| s.bg(tokens.hover_bg).text_color(tokens.text_strong))
                            .wave_rounded(px(6.0))
                            .text_size(typo.xxs_size())
                            .text_color(tokens.text_muted)
                            .child(t("agentSession", "retryTurn"))
                            .on_click(move |_, _window, cx| {
                                view_click.update(cx, |this, cx| this.trigger_load_older_turns(cx));
                            }),
                    )
                    .into_any_element(),
                HistoryLoaderPhase::Manual => div()
                    .id("agent-history-loader-btn")
                    .h(px(22.0))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .hover(move |s| s.bg(tokens.hover_bg).text_color(tokens.text_strong))
                    .wave_rounded(px(6.0))
                    .text_size(typo.xxs_size())
                    .text_color(tokens.text_muted)
                    .child(t("agentSession", "loadOlderMessages"))
                    .on_click(move |_, _window, cx| {
                        view_click.update(cx, |this, cx| this.trigger_load_older_turns(cx));
                    })
                    .into_any_element(),
            };
            return centered(
                typo,
                div()
                    .w_full()
                    .h(px(HISTORY_LOADER_HEIGHT_PX))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(body),
            )
            .into_any_element();
        }

        TimelineRow::ForkedFrom {
            source_id,
            source_title,
            source_forked,
            source_missing,
            compact_top,
            ..
        } => {
            return render_forked_from_row(
                source_id,
                source_title,
                *source_forked,
                *source_missing,
                *compact_top,
                env,
                view,
            );
        }

        TimelineRow::NewDivider { compact_top, .. } => {
            // orca `NativeChatNewRowsMarker`：左侧「NEW」11px 半粗大写、右侧一条 50% 细线，
            // chat-unread 色，300ms 淡入；不接点击
            return centered(
                typo,
                div()
                    .w_full()
                    .pt(if *compact_top { px(8.0) } else { px(16.0) })
                    .pb(px(8.0))
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(tokens.unread)
                            .child(t("agentSession", "newMessagesDivider").to_uppercase()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .h(px(1.0))
                            .bg(ui::with_alpha(tokens.unread, 0.5)),
                    )
                    .with_animation(
                        "agent-new-rows-marker",
                        Animation::new(Duration::from_millis(300))
                            .with_easing(gpui::ease_out_quint()),
                        |el, delta| el.opacity(delta),
                    ),
            )
            .into_any_element();
        }

        TimelineRow::UserBubble {
            key,
            id,
            message_id,
            turn_seq,
            can_rewind,
            text,
            content,
            attachments,
            reply_to,
            timestamp_ms,
            send_failed,
            compact_top,
        } => render_user_bubble(
            key,
            id,
            message_id,
            *turn_seq,
            *can_rewind,
            text,
            content,
            attachments,
            reply_to.as_ref(),
            *timestamp_ms,
            send_failed.as_deref(),
            *compact_top,
            ix,
            search_match,
            env,
            view,
            cx,
        ),

        TimelineRow::TurnStatusBar {
            seq,
            status,
            duration_ms,
            live_elapsed_ms,
            has_collapsible_work,
            work_expanded,
            has_diff,
            can_rewind,
            can_continue,
            compact_top,
            ..
        } => render_turn_status_bar(
            *seq,
            *status,
            *duration_ms,
            *live_elapsed_ms,
            *has_collapsible_work,
            *work_expanded,
            *has_diff,
            *can_rewind,
            *can_continue,
            *compact_top,
            ix,
            env,
            view,
        ),

        TimelineRow::WorkLog {
            key,
            is_active,
            entries,
            summary_sentence,
            header_category,
            counts_text,
            succeeded,
            latest_call_preview,
            viewed_images,
            show_header,
            compact_top,
        } => render_work_log(
            key,
            *is_active,
            entries,
            summary_sentence,
            *header_category,
            counts_text.as_deref(),
            *succeeded,
            latest_call_preview.as_deref(),
            viewed_images,
            *show_header,
            ix,
            *compact_top,
            cwd,
            tokens,
            typo,
            expanded,
            copied_msg_id,
            diff_cache,
            env.markdown_cache,
            env.markdown_content_width_px,
            env.link_ctx,
            view,
            cx,
        ),

        TimelineRow::SubagentSummary {
            key,
            subagents,
            now_ms,
            compact_top,
        } => render_subagent_summary_row(
            key,
            subagents,
            *now_ms,
            ix,
            *compact_top,
            tokens,
            typo,
            expanded,
            &env.md.body,
            env.markdown_cache,
            env.markdown_content_width_px,
            view,
            cx,
        ),

        TimelineRow::AwaitingInput {
            key,
            questions,
            compact_top,
        } => centered(
            typo,
            div()
                .w_full()
                .pt(row_top_gap(ix, *compact_top))
                .child(render_awaiting_input_row(
                    key, questions, expanded, tokens, typo, text_style, view,
                )),
        )
        .into_any_element(),

        // 设置里关了回合改动汇总（卡头「隐藏」写的同一个键）：这一行不占高度
        TimelineRow::TurnDiffSummary { .. }
            if !crate::store::AppStore::global(cx)
                .read(cx)
                .chat_show_turn_diffs() =>
        {
            return div().into_any_element();
        }

        TimelineRow::TurnDiffSummary {
            seq,
            aggregate,
            compact_top,
            ..
        } => centered(
            typo,
            div()
                .w_full()
                .pt(row_top_gap(ix, *compact_top))
                .child(render_turn_diff_summary_card(
                    *seq,
                    aggregate,
                    cwd,
                    expanded,
                    copied_msg_id,
                    diff_cache,
                    tokens,
                    typo,
                    view,
                )),
        )
        .into_any_element(),

        TimelineRow::AssistantMessage {
            key,
            message_id,
            content,
            raw_markdown,
            actions,
            fork_seq,
            segments,
            compact_top,
            ..
        } => render_assistant_message(
            key,
            message_id,
            content,
            segments.as_deref(),
            raw_markdown,
            actions.as_ref(),
            *fork_seq,
            *compact_top,
            ix,
            search_match,
            env,
            view,
            cx,
        ),

        TimelineRow::CompactionDivider {
            key,
            failed,
            sizes,
            detail,
            compact_top,
        } => {
            let (label, state) = if *failed {
                (
                    t("agentSession", "compactionFailed"),
                    CompactionState::Failed,
                )
            } else {
                (
                    t("agentSession", "contextCompacted"),
                    CompactionState::Compacted,
                )
            };
            render_compaction_row(
                key,
                label,
                compaction_sizes_text(*sizes),
                state,
                detail.as_deref(),
                *compact_top,
                ix,
                env,
            )
        }

        TimelineRow::ContextCleared { compact_top, .. } => {
            render_divider_row(t("agentSession", "contextCleared"), *compact_top, ix, env)
        }

        TimelineRow::SystemNotice {
            id,
            level,
            notice_kind,
            text,
            details,
            action,
            record,
            is_stale,
            compact_top,
            key,
        } => {
            // 交互卡答完的结构化记录：审批记录行 / 计划回执 / 提问回执（orca 句式，渲染在 interaction.rs）
            if let Some(record) = record {
                return centered(
                    typo,
                    div().w_full().pt(row_top_gap(ix, *compact_top)).child(
                        render_interaction_record(
                            key,
                            record,
                            expanded,
                            tokens,
                            typo,
                            text_style,
                            view.clone(),
                        ),
                    ),
                )
                .into_any_element();
            }
            // 旧版本留下的审批决策微行（无结构化记录）：一行紧凑文本
            if *notice_kind == NoticeKind::ApprovalDecision {
                let is_denied = text.starts_with("Denied")
                    || text.starts_with("Cancelled")
                    || text.starts_with("已拒绝")
                    || text.starts_with("已取消");
                let icon_shape = if is_denied { ICON_CLOSE } else { ICON_CHECK };
                let icon_color = if is_denied {
                    tokens.text_muted
                } else {
                    tokens.success
                };
                return centered(
                    typo,
                    div()
                        .w_full()
                        .pt(row_top_gap(ix, *compact_top))
                        .px(px(6.0))
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .text_size(typo.xxs_size())
                        .text_color(tokens.text_subtle)
                        .child(icon(icon_shape, 11.5, icon_color))
                        .child(div().flex_1().min_w_0().truncate().child(text.clone())),
                )
                .into_any_element();
            }

            // 普通 Info 通知（CLI 的状态提示、登录链接等）走通用事件行（orca `NativeChatEventRow`）
            if *level == NoticeLevel::Info
                && *notice_kind == NoticeKind::Generic
                && action.is_none()
            {
                return render_info_event_notice(
                    key,
                    text,
                    details.as_deref(),
                    *compact_top,
                    ix,
                    env,
                    view,
                );
            }
            render_notice_row(
                id,
                *level,
                *notice_kind,
                text,
                details.as_deref(),
                *action,
                *is_stale,
                *compact_top,
                ix,
                env,
                view,
            )
        }

        TimelineRow::ActivityLine {
            key,
            label,
            tooltip,
            compacting,
        } => render_activity_line(key, label, tooltip.as_deref(), *compacting, ix, env),
    };
    // 非 Markdown 行（工具行、通知）命中查找：整行淡底（Markdown 正文按文字区间高亮）
    match (search_match, row) {
        (Some(_), TimelineRow::WorkLog { .. } | TimelineRow::SystemNotice { .. }) => {
            wrap_search_highlight(rendered, search_match, tokens).into_any_element()
        }
        _ => rendered,
    }
}

/// 非 Markdown 行（工具行、通知）命中会话内查找时整行铺一层淡底（当前项橙、其他黄）。只改底色，
/// 不加边框 / 内边距，行高不变、虚拟列表不用重测。Markdown 正文按文字区间高亮，不走这里。
pub(super) fn wrap_search_highlight(
    child: impl IntoElement,
    search_match: Option<bool>,
    tokens: ChatTokens,
) -> gpui::Div {
    match search_match {
        Some(is_current) => {
            let color = if is_current {
                tokens.search_current_bg
            } else {
                tokens.search_match_bg
            };
            div()
                .w_full()
                .rounded(px(8.0))
                .bg(ui::with_alpha(color, if is_current { 0.24 } else { 0.16 }))
                .child(child)
        }
        None => div().w_full().child(child),
    }
}

/// 从 Markdown 文本中提取第一个围栏代码块正文（供右键「复制代码」使用）。
fn extract_first_fenced_code(markdown: &str) -> Option<String> {
    let mut lines = markdown.lines();
    while let Some(line) = lines.next() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            let fence = if trimmed.starts_with("```") {
                "```"
            } else {
                "~~~"
            };
            let mut body = Vec::new();
            for inner in lines.by_ref() {
                if inner.trim_start().starts_with(fence) {
                    break;
                }
                body.push(inner);
            }
            let joined = body.join("\n");
            if !joined.trim().is_empty() {
                return Some(joined);
            }
        }
    }
    None
}

/// 右键菜单针对的那条消息。
pub(super) struct MessageMenuTarget {
    pub author: &'static str,
    pub raw_text: String,
    /// 回复跳转的定位键（`{回合序号}-{条目 id}`）。
    pub message_id: Option<String>,
    /// 用户气泡：`(回合序号, 该回合有没有文件 checkpoint)`，给「回到此处」用。
    pub rewind: Option<(u64, bool)>,
    /// 会话正忙：「回到此处」置灰并在下面说明原因（orca `Available when chat is idle`）。
    pub chat_busy: bool,
    /// 助手回复所在回合可以分叉：菜单给「Fork from this response」。
    pub fork_seq: Option<u64>,
}

/// §5.2 时间线右键菜单（orca `NativeChatContextMenuTargetItems` + 面板段）：
/// Add to chat / 复制路径 / 复制代码 / 复制消息 / 回复 / 回到此处，分隔线后接面板级菜单项
/// （在聊天中查找 / 复制上下文 / 复制会话 ID / 关闭标签页，见 `AgentSessionView::pane_menu_entries`）。
pub(super) fn show_message_context_menu(
    pos: gpui::Point<gpui::Pixels>,
    target: &MessageMenuTarget,
    cwd: &Path,
    view: Entity<AgentSessionView>,
    window: &mut Window,
    cx: &mut App,
) {
    let mut entries: Vec<MenuEntry> = Vec::new();
    let raw_text = target.raw_text.as_str();
    let trimmed = raw_text.trim().to_string();
    // 只读页签没有输入框可放：Add to chat / 回复 / 回到此处都不列
    let read_only = view.read(cx).read_only();

    // 1. Add to chat（优先采纳剪贴板中用户刚复制的非空文本若包含于本消息，否则引用本消息摘录追加 `> `）
    if !trimmed.is_empty() && !read_only {
        let clip_excerpt = cx
            .read_from_clipboard()
            .and_then(|it| it.text())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && s.len() <= 2000 && trimmed.contains(s.as_str()));
        let snippet =
            clip_excerpt.unwrap_or_else(|| trimmed.lines().take(4).collect::<Vec<_>>().join("\n"));
        let view_add = view.clone();
        entries.push(MenuEntry::Item(
            MenuItem::new(t("agentSession", "addToChat"))
                .icon(|_, _| menu_icon(ICON_QUOTE))
                .on_click(move |window, cx| {
                    view_add.update(cx, |this, cx| {
                        this.append_quote_to_composer(&snippet, window, cx);
                    });
                }),
        ));
    }

    // 2. 复制路径 / 链接（若本消息中存在文件路径候选）
    if let Some(first_path) = extract_candidate_file_paths(raw_text).into_iter().next() {
        let p = Path::new(&first_path);
        let copy_path = if p.is_absolute() {
            first_path
        } else {
            cwd.join(p).to_string_lossy().into_owned()
        };
        entries.push(MenuEntry::Item(
            MenuItem::new(t("agentSession", "copyLinkPath"))
                .icon(|_, _| menu_icon(ICON_FILE))
                .on_click(move |_window, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy_path.clone()));
                }),
        ));
    }

    // 3. 复制代码（若消息内含围栏代码块；Windows 上按 CRLF 写剪贴板）
    if let Some(code_body) = extract_first_fenced_code(raw_text) {
        entries.push(MenuEntry::Item(
            MenuItem::new(t("agentSession", "copyCode"))
                .icon(|_, _| menu_icon(ICON_COPY))
                .on_click(move |_window, cx| {
                    let text = clipboard_line_endings(&code_body, cfg!(windows)).into_owned();
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                }),
        ));
    }

    // 4. 复制消息
    if !trimmed.is_empty() {
        let copy_all = trimmed.clone();
        entries.push(MenuEntry::Item(
            MenuItem::new(t("agentSession", "copyMessageFull"))
                .icon(|_, _| menu_icon(ICON_COPY))
                .on_click(move |_window, cx| {
                    let text = clipboard_line_endings(&copy_all, cfg!(windows)).into_owned();
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                }),
        ));
    }

    // 5. 回复（带结构化 ReplyQuote 写入回复条，记下原消息位置供跳回）
    if !trimmed.is_empty() && !read_only {
        let view_reply = view.clone();
        let reply_text = trimmed.clone();
        let author = target.author;
        let reply_mid = target.message_id.clone();
        entries.push(MenuEntry::Item(
            MenuItem::new(t("agentSession", "replyMessage"))
                .icon(|_, _| menu_icon(ICON_REPLY))
                .on_click(move |window, cx| {
                    view_reply.update(cx, |this, cx| {
                        this.start_reply_quote(
                            author.into(),
                            reply_text.clone(),
                            reply_mid.clone(),
                            window,
                            cx,
                        );
                    });
                }),
        ));
    }

    // 6. 回到此处（用户气泡专属，弹出 Rewind to here? 确认框；会话忙时置灰并说明）
    if let Some((turn_seq, has_checkpoint)) = target.rewind.filter(|_| !read_only) {
        let view_rw = view.clone();
        let mut item = MenuItem::new(t("agentSession", "rewindToHere"))
            .icon(|_, _| menu_icon(ICON_REWIND))
            .on_click(move |_window, cx| {
                view_rw.update(cx, |this, cx| {
                    this.open_rewind_here_dialog(turn_seq, has_checkpoint, cx);
                });
            });
        if target.chat_busy {
            item = item
                .disabled(true)
                .detail(t("agentSession", "rewindAvailableWhenIdle"));
        }
        entries.push(MenuEntry::Item(item));
    }

    // 7. Fork from this response（助手回复所在回合可分叉时；正在分叉别的回合时置灰）
    if let Some(turn_seq) = target.fork_seq {
        let view_fork = view.clone();
        let pending = view.read(cx).fork_pending();
        let mut item = MenuItem::new(t("agentSession", "forkAction"))
            .icon(|_, _| menu_icon(ICON_GIT_FORK))
            .on_click(move |window, cx| {
                view_fork.update(cx, |this, cx| this.fork_from_turn(turn_seq, window, cx));
            });
        if pending.is_some() {
            item = item.disabled(true).detail(t("agentSession", "forkPending"));
        }
        entries.push(MenuEntry::Item(item));
    }

    // 8. 面板段（查找 / 复制上下文 / 复制会话 ID / 关闭标签页）
    if !entries.is_empty() {
        entries.push(MenuEntry::Separator);
    }
    entries.extend(AgentSessionView::pane_menu_entries(&view, cx));

    menu::show_with(pos, entries, pane_menu_options(), window, cx);
}

/// 展开 / 收起的 `›`：展开时 150ms 转到朝下（orca `transition-transform rotate-90`），收起直接复位。
pub(super) fn disclosure_chevron(
    anim_key: &str,
    open: bool,
    size: f32,
    color: gpui::Hsla,
) -> AnyElement {
    if !open {
        return icon(ICON_CHEVRON_RIGHT, size, color).into_any_element();
    }
    icon(ICON_CHEVRON_RIGHT, size, color)
        .with_animation(
            SharedString::from(format!("chev-{anim_key}")),
            Animation::new(Duration::from_millis(150)),
            |el, delta| el.rotation(0.25 * delta),
        )
        .into_any_element()
}

/// orca `animate-pulse`：2s 一个周期，透明度在 1 与 0.5 之间起伏（低频泵驱动，见 `super::pulse`）。
fn pulse<E: IntoElement + gpui::Styled + 'static>(el: E) -> AnyElement {
    breathe(el, Duration::from_millis(2000), pulse_curve).into_any_element()
}

fn task_status_icon(status: PlanStepStatus) -> &'static [mt_ui::icons::Shape] {
    match status {
        PlanStepStatus::Completed => ICON_TASK_DONE,
        PlanStepStatus::InProgress => ICON_TASK_ACTIVE,
        PlanStepStatus::Cancelled => ICON_TASK_SKIPPED,
        PlanStepStatus::Failed => ICON_TASK_FAILED,
        PlanStepStatus::Pending => ICON_TASK_PENDING,
    }
}

/// orca `TaskRow`：14px 状态图标（失败红，其余随文字色）+ 文本；进行中加粗强色；
/// 列全表时完成 / 跳过的划掉（变化行不划）。时间线任务清单与输入框上方 dock 共用。
pub(super) fn render_task_row(
    status: PlanStepStatus,
    text: String,
    is_change: bool,
    base_color: gpui::Hsla,
    tokens: ChatTokens,
) -> AnyElement {
    let active = status == PlanStepStatus::InProgress;
    let color = if active {
        tokens.text_strong
    } else {
        base_color
    };
    let icon_color = if status == PlanStepStatus::Failed {
        tokens.error
    } else {
        color
    };
    let strike = !is_change
        && matches!(
            status,
            PlanStepStatus::Completed | PlanStepStatus::Cancelled
        );
    div()
        .w_full()
        .flex()
        .items_start()
        .gap(px(6.0))
        .text_color(color)
        .when(active, |d| d.font_weight(FontWeight::MEDIUM))
        .child(div().flex_none().pt(px(2.0)).child(icon(
            task_status_icon(status),
            14.0,
            icon_color,
        )))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .when(strike, |d| d.line_through())
                .child(text),
        )
        .into_any_element()
}

/// 任务清单全表（orca `Checklist`）。
fn render_task_checklist(
    steps: &[PlanStep],
    base_color: gpui::Hsla,
    tokens: ChatTokens,
    typo: ChatTypography,
) -> AnyElement {
    if steps.is_empty() {
        return div()
            .text_size(typo.xs_size())
            .child(t("agentSession", "taskListEmpty"))
            .into_any_element();
    }
    div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .py(px(4.0))
        .children(
            steps
                .iter()
                .map(|s| render_task_row(s.status, s.label.clone(), false, base_color, tokens)),
        )
        .into_any_element()
}

/// 运行里的任务清单行（orca `NativeChatTaskList` inline）：无卡片，ListChecks 16 +「Tasks」+「3/5」；
/// 有上一版时只列变化（无变化「Tasks unchanged」）并带可折叠的「Full task list ›」，首版直接列全表。
#[allow(clippy::too_many_arguments)]
fn render_task_list_member(
    id: &str,
    steps: &[PlanStep],
    prev_steps: &[PlanStep],
    row_ix: usize,
    tokens: ChatTokens,
    typo: ChatTypography,
    expanded: &HashSet<String>,
    view: Entity<AgentSessionView>,
) -> AnyElement {
    let faint = tokens.text_subtle;
    let completed = completed_plan_steps(steps);
    let header = div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .text_size(typo.xs_size())
        .text_color(faint)
        .child(icon(ICON_LIST_CHECKS, 16.0, faint))
        .child(
            div()
                .font_weight(FontWeight::MEDIUM)
                .child(t("agentSession", "taskListTitle")),
        )
        .child(
            div()
                .id(SharedString::from(format!("task-progress-{id}-{row_ix}")))
                .tip(tr!(
                    "agentSession",
                    "taskListProgress",
                    completed = completed,
                    total = steps.len()
                ))
                .child(format!("{completed}/{}", steps.len())),
        );
    let mut col = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .py(px(4.0))
        .text_size(typo.body_size())
        .text_color(faint)
        .child(header);
    if prev_steps.is_empty() {
        col = col.child(render_task_checklist(steps, faint, tokens, typo));
    } else {
        let changes = diff_plan_steps(prev_steps, steps);
        col = if changes.is_empty() {
            col.child(
                div()
                    .text_size(typo.xs_size())
                    .child(t("agentSession", "taskListUnchanged")),
            )
        } else {
            col.child(div().flex().flex_col().gap(px(4.0)).py(px(4.0)).children(
                changes.iter().map(|change| {
                    render_task_row(change.status, plan_delta_text(change), true, faint, tokens)
                }),
            ))
        };
        let full_key = format!("tasks-full:{id}");
        let open = expanded.contains(&full_key);
        let toggle_key = full_key.clone();
        col = col
            .child(
                div()
                    .id(SharedString::from(format!("task-full-btn-{id}-{row_ix}")))
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .cursor_pointer()
                    .text_size(typo.xs_size())
                    .text_color(faint)
                    .hover(move |s| s.text_color(tokens.text_body))
                    .wave_rounded(px(4.0))
                    .child(t("agentSession", "taskListShowAll"))
                    .child(disclosure_chevron(&full_key, open, 14.0, faint))
                    .on_click(move |_, _window, cx| {
                        view.update(cx, |this, cx| this.toggle_expanded(&toggle_key, cx));
                    }),
            )
            .when(open, |c| {
                c.child(render_task_checklist(steps, faint, tokens, typo))
            });
    }
    col.into_any_element()
}

/// 运行头下直接显示 agent 看过的图片（orca `nativeChatToolRunViewedImages`）：缩略图点开原文件。
/// 缩略图只解 96×72 那么大（[`super::chat_images::ChatImageTile`]）——E2E 会话动辄上百张截图，
/// 按原图解会整张常驻。
fn render_viewed_images(
    key: &str,
    paths: &[String],
    cwd: &Path,
    tokens: ChatTokens,
    view: &Entity<AgentSessionView>,
) -> AnyElement {
    div()
        .mt(px(4.0))
        .flex()
        .flex_wrap()
        .gap(px(6.0))
        .children(paths.iter().enumerate().map(|(pidx, raw)| {
            let abs = resolve_file_in_cwd(cwd, raw);
            let open_path = abs.clone();
            div()
                .id(SharedString::from(format!("run-img-{key}-{pidx}")))
                .w(px(96.0))
                .h(px(72.0))
                .rounded(px(8.0))
                .overflow_hidden()
                .border_1()
                .border_color(tokens.code_border)
                .bg(tokens.code_bg)
                .cursor_pointer()
                .wave_rounded(px(8.0))
                .tip(raw.clone())
                .child(super::chat_images::ChatImageTile::new(
                    view.clone(),
                    &abs,
                    gpui::size(px(96.0), px(72.0)),
                ))
                .on_click(move |_, window, cx| {
                    let store = crate::store::AppStore::global(cx);
                    crate::workbench_area::open_active_file(
                        store,
                        open_path.clone(),
                        None,
                        window,
                        cx,
                    );
                })
        }))
        .into_any_element()
}

/// 工具运行（orca `NativeChatToolRun`）：
/// - 头部 ≥24px、正文字号、`leading-relaxed`；结束后左侧 14px 类别图标（同类用该类，混合用扳手），
///   句子弱色、悬停变正文色；运行中句子正文色 + pulse、最宽 72%，右侧 xs 弱色显示最新调用；
/// - 「· 1 failed, 2 interrupted」xs 弱色不标红；全部成功时 12px 弱色 ✓；**没有 chevron**；
/// - 看过的图片在折叠头下直接出缩略图；展开为左侧 1px 竖线（ml 7 / pl 13）的成员列表，不设步数上限。
#[allow(clippy::too_many_arguments)]
fn render_work_log(
    key: &str,
    is_active: bool,
    entries: &[WorkLogEntry],
    summary_sentence: &str,
    header_category: Option<RunCategory>,
    counts_text: Option<&str>,
    succeeded: bool,
    latest_call_preview: Option<&str>,
    viewed_images: &[String],
    show_header: bool,
    ix: usize,
    compact_top: bool,
    cwd: &Path,
    tokens: ChatTokens,
    typo: ChatTypography,
    expanded: &HashSet<String>,
    copied_msg_id: Option<&str>,
    diff_cache: &HashMap<String, (Entity<DiffState>, usize)>,
    markdown_cache: Option<&super::markdown_cache::MarkdownCacheHandle>,
    markdown_content_width_px: f32,
    link_ctx: &std::sync::Arc<super::message_rows::MessageLinkCtx>,
    view: Entity<AgentSessionView>,
    cx: &mut App,
) -> AnyElement {
    let faint = tokens.text_subtle;
    let members = |view: Entity<AgentSessionView>, cx: &mut App| {
        entries
            .iter()
            .enumerate()
            .map(|(eidx, entry)| {
                render_work_log_entry(
                    entry,
                    ix,
                    eidx,
                    cwd,
                    tokens,
                    typo,
                    expanded,
                    copied_msg_id,
                    diff_cache,
                    markdown_cache,
                    markdown_content_width_px,
                    link_ctx,
                    view.clone(),
                    cx,
                )
            })
            .collect::<Vec<_>>()
    };

    // 只有思考、没有调用的段：不挂运行头，推理行直接列出
    if !show_header {
        return centered(
            typo,
            div()
                .w_full()
                .pt(row_top_gap(ix, compact_top))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .children(members(view, cx)),
        )
        .into_any_element();
    }

    let is_open = expanded.contains(key);
    let toggle_key = key.to_string();
    let group = SharedString::from(format!("run-hdr-{key}"));

    // group_hover 改字色要带 id：gpui-fast 在排版（取字色）时还没推入组 hitbox，
    // 只能读子元素自己元素状态里的 `hover_state.group`，没 id 就没有元素状态，悬停变色永远不生效
    let sentence = div()
        .id(SharedString::from(format!("run-hdr-sent-{key}-{ix}")))
        .min_w_0()
        .line_clamp(2)
        .text_size(typo.body_size())
        .line_height(relative(1.625))
        .child(summary_sentence.to_string());
    let sentence_el: AnyElement = if is_active {
        pulse(
            sentence
                .flex_none()
                .max_w(relative(0.72))
                .text_color(tokens.text_body),
        )
    } else {
        sentence
            .text_color(faint)
            .group_hover(group.clone(), move |s| s.text_color(tokens.text_body))
            .into_any_element()
    };

    let header = div()
        .id(SharedString::from(format!("wl-hdr-{key}-{ix}")))
        .group(group.clone())
        .w_full()
        .min_h(px(24.0))
        .py(px(2.0))
        .rounded(px(6.0))
        .cursor_pointer()
        .wave_rounded(px(6.0))
        .flex()
        .items_start()
        .gap(px(6.0))
        .when(!is_active, |el| {
            el.when_some(header_category, |el, cat| {
                el.child(
                    div()
                        .flex_none()
                        .h(px(typo.body_px * 1.625))
                        .flex()
                        .items_center()
                        .child(icon(run_category_icon(cat), 14.0, faint)),
                )
            })
        })
        .child(sentence_el)
        .when_some(counts_text, |el, counts| {
            el.child(
                div()
                    .id(SharedString::from(format!("run-hdr-cnt-{key}-{ix}")))
                    .flex_none()
                    .h(px(typo.body_px * 1.625))
                    .flex()
                    .items_center()
                    .text_size(typo.xs_size())
                    .text_color(faint)
                    .group_hover(group.clone(), move |s| s.text_color(tokens.text_body))
                    .child(format!(" · {counts}")),
            )
        })
        .when(!is_active && succeeded, |el| {
            el.child(
                div()
                    .flex_none()
                    .h(px(typo.body_px * 1.625))
                    .flex()
                    .items_center()
                    .child(icon(ICON_CHECK, 12.0, faint)),
            )
        })
        .when_some(latest_call_preview.filter(|_| is_active), |el, preview| {
            el.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h(px(typo.body_px * 1.625))
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(typo.xs_size())
                            .text_color(faint)
                            .child(preview.to_string()),
                    ),
            )
        })
        .on_click({
            let view = view.clone();
            move |_, _window, cx| {
                view.update(cx, |this, cx| this.toggle_expanded(&toggle_key, cx));
            }
        });

    centered(
        typo,
        div()
            .w_full()
            .pt(row_top_gap(ix, compact_top))
            .flex()
            .flex_col()
            .child(header)
            .when(!viewed_images.is_empty(), |el| {
                el.child(render_viewed_images(key, viewed_images, cwd, tokens, &view))
            })
            .when(is_open, |el| {
                el.child(
                    div()
                        .mt(px(2.0))
                        .ml(px(7.0))
                        .pl(px(13.0))
                        .border_l_1()
                        .border_color(tokens.code_border)
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .children(members(view.clone(), cx)),
                )
            }),
    )
    .into_any_element()
}

/// 子代理行（orca `NativeChatSubagentRun`）：单个是一条事件行（Bot 14 + 右下角运行中转圈 / 失败红 ✕
/// 徽标 + 名称），多个是汇总行「Kicked off 3 subagents · 2 working +1 failed · 12s · 34k tokens」，
/// 默认收起，展开逐个列出。每个子代理行带 ↗，打开它的全屏 sheet（B6，见 `super::subagent_sheet`）。
#[allow(clippy::too_many_arguments)]
fn render_subagent_summary_row(
    key: &str,
    subagents: &[SubagentCallSummary],
    now_ms: i64,
    ix: usize,
    compact_top: bool,
    tokens: ChatTokens,
    typo: ChatTypography,
    expanded: &HashSet<String>,
    md_style: &gpui_base::TextViewStyle,
    markdown_cache: Option<&super::markdown_cache::MarkdownCacheHandle>,
    markdown_content_width_px: f32,
    view: Entity<AgentSessionView>,
    cx: &mut App,
) -> AnyElement {
    let faint = tokens.text_subtle;
    if let [single] = subagents {
        return centered(
            typo,
            div()
                .w_full()
                .pt(row_top_gap(ix, compact_top))
                .child(render_subagent_event_row(
                    single,
                    now_ms,
                    ix,
                    tokens,
                    typo,
                    expanded,
                    md_style,
                    markdown_cache,
                    markdown_content_width_px,
                    view,
                    cx,
                )),
        )
        .into_any_element();
    }

    let header = subagent_group_header(subagents);
    let is_open = expanded.contains(key);
    let toggle_key = key.to_string();
    let group = SharedString::from(format!("sub-grp-{key}"));
    let (verdict_state, verdict_count) = header.verdict();
    let mut parts: Vec<String> = vec![subagent_group_headline(&header)];
    parts.push(subagent_state_text(
        verdict_state,
        verdict_count,
        header.total,
    ));
    let alert = header
        .alert()
        .map(|(state, count)| format!("+{}", subagent_state_text(state, count, header.total)));
    let tail: Vec<String> = header
        .elapsed_ms(now_ms)
        .map(|ms| format_run_duration_secs(ms / 1000))
        .into_iter()
        .chain(header.tokens.map(subagent_tokens_text))
        .collect();

    centered(
        typo,
        div()
            .w_full()
            .pt(row_top_gap(ix, compact_top))
            .flex()
            .flex_col()
            .child(
                div()
                    .id(SharedString::from(format!("sub-grp-hdr-{key}-{ix}")))
                    .group(group.clone())
                    .w_full()
                    .min_h(px(26.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .wave_rounded(px(6.0))
                    .text_size(typo.body_size())
                    .text_color(faint)
                    .child(subagent_icon_with_badge(
                        header.is_working(),
                        header.failed > 0 && !header.is_working(),
                        tokens,
                    ))
                    .child(
                        div()
                            .id(SharedString::from(format!("sub-grp-txt-{key}-{ix}")))
                            .min_w_0()
                            .truncate()
                            .group_hover(group.clone(), move |s| s.text_color(tokens.text_body))
                            .child(parts.join(" · ")),
                    )
                    .when_some(alert, |el, alert| {
                        el.child(div().flex_none().text_color(tokens.error).child(alert))
                    })
                    .when(!tail.is_empty(), |el| {
                        el.child(
                            div()
                                .flex_none()
                                .text_size(typo.xs_size())
                                .child(format!("· {}", tail.join(" · "))),
                        )
                    })
                    .child(div().flex_1())
                    .child(disclosure_chevron(key, is_open, 14.0, faint))
                    .on_click({
                        let view = view.clone();
                        move |_, _window, cx| {
                            view.update(cx, |this, cx| this.toggle_expanded(&toggle_key, cx));
                        }
                    }),
            )
            .when(is_open, |el| {
                el.child(
                    div()
                        .mt(px(2.0))
                        .ml(px(7.0))
                        .pl(px(13.0))
                        .border_l_1()
                        .border_color(tokens.code_border)
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .children(subagents.iter().map(|sub| {
                            render_subagent_event_row(
                                sub,
                                now_ms,
                                ix,
                                tokens,
                                typo,
                                expanded,
                                md_style,
                                markdown_cache,
                                markdown_content_width_px,
                                view.clone(),
                                cx,
                            )
                        })),
                )
            }),
    )
    .into_any_element()
}

/// Bot 14px + 右下角徽标：运行中转圈、失败红 ✕。
pub(super) fn subagent_icon_with_badge(
    working: bool,
    failed: bool,
    tokens: ChatTokens,
) -> AnyElement {
    let faint = tokens.text_subtle;
    div()
        .relative()
        .flex_none()
        .size(px(14.0))
        .child(icon(ICON_BOT, 14.0, faint))
        .when(working, |el| {
            el.child(
                div()
                    .absolute()
                    .right(px(-3.0))
                    .bottom(px(-3.0))
                    .size(px(8.0))
                    .rounded_full()
                    .bg(tokens.card_bg)
                    .child(spin_icon(
                        ICON_LOADER,
                        8.0,
                        faint,
                        Duration::from_millis(1000),
                    )),
            )
        })
        .when(failed, |el| {
            el.child(
                div()
                    .absolute()
                    .right(px(-3.0))
                    .bottom(px(-3.0))
                    .size(px(8.0))
                    .rounded_full()
                    .bg(tokens.card_bg)
                    .child(icon(ICON_CLOSE, 8.0, tokens.error)),
            )
        })
        .into_any_element()
}

/// 单个子代理事件行：展开后运行中显示当前动作，结束后显示结果（Markdown）+「角色 · 模型 · 12k tokens」。
#[allow(clippy::too_many_arguments)]
fn render_subagent_event_row(
    sub: &SubagentCallSummary,
    now_ms: i64,
    ix: usize,
    tokens: ChatTokens,
    typo: ChatTypography,
    expanded: &HashSet<String>,
    md_style: &gpui_base::TextViewStyle,
    markdown_cache: Option<&super::markdown_cache::MarkdownCacheHandle>,
    markdown_content_width_px: f32,
    view: Entity<AgentSessionView>,
    cx: &mut App,
) -> AnyElement {
    let faint = tokens.text_subtle;
    let sub_key = format!("sub:{}", sub.id);
    let is_open = expanded.contains(&sub_key);
    let toggle_key = sub_key.clone();
    let working = matches!(
        sub.status,
        ToolStatus::Running | ToolStatus::WaitingApproval
    );
    let failed = sub.status == ToolStatus::Failed;
    let name = if sub.label.trim().is_empty() {
        t("agentSession", "subagentUnnamed").to_string()
    } else {
        sub.label.clone()
    };
    let elapsed_ms = if working {
        sub.started_at_ms
            .map(|s| now_ms.saturating_sub(s).max(0) as u64)
    } else {
        sub.duration_ms.or(sub.meta.total_duration_ms)
    };
    let meta_line: Vec<String> = sub
        .meta
        .role
        .clone()
        .into_iter()
        .chain(sub.meta.model.clone())
        .chain(sub.meta.total_tokens.map(subagent_tokens_text))
        .collect();
    let group = SharedString::from(format!("sub-row-{}", sub.id));
    let open_button = subagent_open_button(&sub.id, &name, ix, tokens, view.clone());

    div()
        .w_full()
        .flex()
        .flex_col()
        .child(
            div()
                .id(SharedString::from(format!("sub-row-{}-{ix}", sub.id)))
                .group(group.clone())
                .w_full()
                .min_h(px(26.0))
                .flex()
                .items_center()
                .gap(px(6.0))
                .rounded(px(6.0))
                .cursor_pointer()
                .wave_rounded(px(6.0))
                .text_size(typo.body_size())
                .child(subagent_icon_with_badge(working, failed, tokens))
                .child(
                    div()
                        .id(SharedString::from(format!("sub-row-name-{}-{ix}", sub.id)))
                        .min_w_0()
                        .truncate()
                        .text_color(tokens.text_body)
                        .group_hover(group.clone(), move |s| s.text_color(tokens.text_strong))
                        .child(name),
                )
                .child(div().flex_1())
                .when_some(elapsed_ms.filter(|&ms| ms > 0), |el, ms| {
                    el.child(
                        div()
                            .flex_none()
                            .text_size(typo.xs_size())
                            .text_color(faint)
                            .child(format_tool_duration(ms)),
                    )
                })
                // orca `NativeChatEventOpenButton`：↗ 打开子代理自己的 sheet
                .child(open_button)
                .child(disclosure_chevron(&sub_key, is_open, 14.0, faint))
                .on_click(move |_, _window, cx| {
                    view.update(cx, |this, cx| this.toggle_expanded(&toggle_key, cx));
                }),
        )
        .when(is_open, |el| {
            let body: AnyElement = if working {
                div()
                    .text_size(typo.xs_size())
                    .text_color(faint)
                    .child(
                        sub.last_child_action
                            .clone()
                            .unwrap_or_else(|| t("agentSession", "subagentNoSteps").to_string()),
                    )
                    .into_any_element()
            } else if sub.output_preview.trim().is_empty() {
                div()
                    .text_size(typo.xs_size())
                    .text_color(faint)
                    .child(t("agentSession", "subagentNoReply"))
                    .into_any_element()
            } else {
                div()
                    .text_size(typo.body_size())
                    .text_color(tokens.text_body)
                    .child({
                        let truncated =
                            SharedString::from(truncate_display(&sub.output_preview, 4000));
                        let (tv, min_h) = cached_text_view(
                            SharedString::from(format!("sub-result-{}", sub.id)),
                            &truncated,
                            markdown_cache,
                            (markdown_content_width_px - 20.0).max(200.0),
                            typo,
                            cx,
                        );
                        let tv = tv.style(md_style.clone()).selectable(true);
                        finish_markdown_element(tv, min_h)
                    })
                    .into_any_element()
            };
            el.child(
                div()
                    .ml(px(20.0))
                    .mt(px(2.0))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(body)
                    .when(!meta_line.is_empty(), |d| {
                        d.child(
                            div()
                                .text_size(typo.xs_size())
                                .text_color(faint)
                                .child(meta_line.join(" · ")),
                        )
                    }),
            )
        })
        .into_any_element()
}

/// 子代理行的 ↗ 按钮（orca `NativeChatEventOpenButton`，提示「Open 名称」）：打开它的 sheet，
/// 不连带展开 / 收起这一行。
fn subagent_open_button(
    sub_id: &str,
    name: &str,
    ix: usize,
    tokens: ChatTokens,
    view: Entity<AgentSessionView>,
) -> AnyElement {
    let id = sub_id.to_string();
    div()
        .id(SharedString::from(format!("sub-open-{sub_id}-{ix}")))
        .flex_none()
        .size(px(20.0))
        .rounded(px(4.0))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |s| s.bg(tokens.hover_bg))
        .wave_rounded(px(4.0))
        .tip(tr!("agentSession", "subagentOpen", name = name).to_string())
        .child(icon(ICON_ARROW_UP_RIGHT, 12.0, tokens.text_subtle))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            view.update(cx, |this, cx| this.open_subagent_sheet(&id, window, cx));
        })
        .into_any_element()
}

/// 工具行的名字部分：MCP 显示「Server / tool」（server 加粗、「/」弱色），其它显示原名。
fn tool_name_element(raw_name: &str, mcp: Option<&McpIdentity>, tokens: ChatTokens) -> AnyElement {
    match mcp {
        Some(identity) => div()
            .min_w_0()
            .truncate()
            .flex()
            .items_center()
            .gap(px(4.0))
            .child(
                div()
                    .flex_none()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(identity.server.clone()),
            )
            .child(div().flex_none().text_color(tokens.text_subtle).child("/"))
            .child(div().min_w_0().truncate().child(identity.tool.clone()))
            .into_any_element(),
        None => div()
            .min_w_0()
            .truncate()
            .child(raw_name.to_string())
            .into_any_element(),
    }
}

/// 运行成员（orca `NativeChatToolRunMembers`）：推理行、任务清单行、编辑 diff 行、工具行。
#[allow(clippy::too_many_arguments)]
fn render_work_log_entry(
    entry: &WorkLogEntry,
    row_ix: usize,
    entry_ix: usize,
    cwd: &Path,
    tokens: ChatTokens,
    typo: ChatTypography,
    expanded: &HashSet<String>,
    copied_msg_id: Option<&str>,
    diff_cache: &HashMap<String, (Entity<DiffState>, usize)>,
    markdown_cache: Option<&super::markdown_cache::MarkdownCacheHandle>,
    markdown_content_width_px: f32,
    link_ctx: &std::sync::Arc<super::message_rows::MessageLinkCtx>,
    view: Entity<AgentSessionView>,
    cx: &mut App,
) -> AnyElement {
    let entry_id = entry.id().to_string();
    let is_detail_open = expanded.contains(&entry_id);
    let faint = tokens.text_subtle;

    match entry {
        // orca `NativeChatReasoningRow`：不显示 token 估算，`›` 悬停 / 展开时才出，正文是弱色 Markdown
        WorkLogEntry::Thinking {
            text,
            linked,
            duration_ms,
            finished,
            ..
        } => render_reasoning_entry(
            &entry_id,
            linked.as_deref().unwrap_or(text),
            *duration_ms,
            *finished,
            row_ix,
            entry_ix,
            tokens,
            typo,
            is_detail_open,
            markdown_cache,
            markdown_content_width_px,
            link_ctx,
            view,
            cx,
        ),

        WorkLogEntry::TaskList {
            id,
            steps,
            prev_steps,
        } => render_task_list_member(id, steps, prev_steps, row_ix, tokens, typo, expanded, view),

        WorkLogEntry::EditDiff { id, diff, .. } => {
            let cached = diff_cache.get(&format!("tool-diff:{id}")).cloned();
            render_edit_diff_row(
                id,
                diff,
                cwd,
                is_detail_open,
                copied_msg_id,
                cached,
                tokens,
                typo,
                view,
            )
        }

        WorkLogEntry::Tool {
            category,
            raw_name,
            label,
            output_text,
            status,
            exit_code,
            duration_ms,
            web_results,
            ..
        } => {
            let toggle_id = entry_id.clone();
            let failed = *status == ToolStatus::Failed;
            let has_detail = !output_text.trim().is_empty()
                || label.command_detail.is_some()
                || !web_results.is_empty();
            let icon_shape = if label.mcp.is_some() {
                ICON_PLUG
            } else {
                tool_category_icon(*category)
            };
            let icon_color = if failed { tokens.error_icon } else { faint };
            let group = SharedString::from(format!("tool-line-{entry_id}-{row_ix}"));
            // 运行里的命令行只显示命令本身：运行头已经说了「跑过」，动词只留给读屏
            let command_alone =
                label.is_command && label.verb.is_some() && !label.target.is_empty();
            let output_full_key = format!("output-full:{entry_id}");
            let show_full_output = expanded.contains(&output_full_key);
            let output_truncated =
                output_text.chars().count() > TOOL_OUTPUT_PREVIEW_CHARS && !show_full_output;

            let verb_el: Option<AnyElement> = if command_alone {
                None
            } else {
                let el: AnyElement = match label.verb {
                    Some(verb) => div()
                        .flex_none()
                        .child(tool_row_verb_text(verb))
                        .into_any_element(),
                    None => tool_name_element(raw_name, label.mcp.as_ref(), tokens),
                };
                Some(
                    div()
                        .id(SharedString::from(format!(
                            "wl-verb-{entry_id}-{row_ix}-{entry_ix}"
                        )))
                        .min_w_0()
                        .flex_none()
                        .text_color(faint)
                        .group_hover(group.clone(), move |s| s.text_color(tokens.text_body))
                        .child(el)
                        .into_any_element(),
                )
            };

            let target_el: Option<AnyElement> = if label.target.is_empty() {
                None
            } else if let Some(raw_path) = label.file_path.clone() {
                let abs = resolve_file_in_cwd(cwd, &raw_path);
                Some(
                    div()
                        .id(SharedString::from(format!(
                            "wl-target-{entry_id}-{row_ix}-{entry_ix}"
                        )))
                        .min_w_0()
                        .truncate()
                        .rounded(px(3.0))
                        .cursor_pointer()
                        .text_color(tokens.text_body)
                        .hover(move |s| s.underline().text_color(tokens.text_strong))
                        .wave_rounded(px(3.0))
                        .tip(label.title.clone())
                        .child(label.target.clone())
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            let store = crate::store::AppStore::global(cx);
                            crate::workbench_area::open_active_file(
                                store,
                                abs.clone(),
                                None,
                                window,
                                cx,
                            );
                        })
                        .into_any_element(),
                )
            } else {
                Some(
                    div()
                        .id(SharedString::from(format!(
                            "wl-tgt-{entry_id}-{row_ix}-{entry_ix}"
                        )))
                        .min_w_0()
                        .truncate()
                        .text_color(tokens.text_body)
                        .group_hover(group.clone(), move |s| s.text_color(tokens.text_strong))
                        .tip(label.title.clone())
                        .child(label.target.clone())
                        .into_any_element(),
                )
            };

            div()
                .w_full()
                .flex()
                .flex_col()
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "wl-tool-{entry_id}-{row_ix}-{entry_ix}"
                        )))
                        .group(group.clone())
                        .w_full()
                        .min_h(px(26.0))
                        .rounded(px(6.0))
                        .when(has_detail, |el| el.cursor_pointer().wave_rounded(px(6.0)))
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .text_size(typo.body_size())
                        .child(div().flex_none().child(icon(icon_shape, 14.0, icon_color)))
                        .children(verb_el)
                        .children(target_el)
                        .child(
                            div()
                                .ml_auto()
                                .pl(px(8.0))
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .text_size(typo.xs_size())
                                .when_some(*exit_code, |el, code| {
                                    el.child(
                                        ui::mono(div())
                                            .text_color(if code == 0 {
                                                faint
                                            } else {
                                                tokens.error
                                            })
                                            .child(tr!(
                                                "agentSession",
                                                "toolExitCode",
                                                code = code
                                            )),
                                    )
                                })
                                .when_some(*duration_ms, |el, ms| {
                                    el.child(
                                        ui::mono(div())
                                            .text_color(faint)
                                            .child(format_tool_duration(ms)),
                                    )
                                })
                                .when(has_detail, |el| {
                                    el.child(disclosure_chevron(
                                        &entry_id,
                                        is_detail_open,
                                        14.0,
                                        faint,
                                    ))
                                }),
                        )
                        .when(has_detail, |el| {
                            let view = view.clone();
                            el.on_click(move |_, _window, cx| {
                                view.update(cx, |this, cx| {
                                    this.toggle_expanded(&toggle_id, cx);
                                });
                            })
                        }),
                )
                .when(is_detail_open && has_detail, |el| {
                    let full_key_click = output_full_key.clone();
                    let view_full = view.clone();
                    el.child(
                        div()
                            .ml(px(20.0))
                            .mt(px(2.0))
                            .mb(px(4.0))
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .when(!web_results.is_empty(), |d| {
                                d.child(render_web_results(
                                    &entry_id,
                                    web_results,
                                    row_ix,
                                    tokens,
                                    typo,
                                ))
                            })
                            // 内滚框：滚轮先滚框、到边界再交给时间线（`chained_scroll`）
                            .when_some(label.command_detail.clone(), |d, cmd| {
                                d.child(super::chained_scroll::chained_scroll(
                                    SharedString::from(format!(
                                        "wl-cmd-chain-{entry_id}-{row_ix}-{entry_ix}"
                                    )),
                                    div()
                                        .id(SharedString::from(format!(
                                            "wl-cmd-{entry_id}-{row_ix}-{entry_ix}"
                                        )))
                                        .max_h(px(256.0))
                                        .overflow_y_scroll()
                                        .rounded(px(8.0))
                                        .bg(tokens.code_bg)
                                        .border_1()
                                        .border_color(tokens.code_border)
                                        .p(px(8.0))
                                        .child(
                                            ui::mono(div())
                                                .text_size(typo.code_size())
                                                .line_height(relative(1.5))
                                                .text_color(tokens.text_strong)
                                                .child(cmd),
                                        ),
                                ))
                            })
                            .when(!output_text.trim().is_empty(), |d| {
                                let rendered_text = if output_truncated {
                                    truncate_display(output_text, TOOL_OUTPUT_PREVIEW_CHARS)
                                } else {
                                    output_text.clone()
                                };
                                d.child(super::chained_scroll::chained_scroll(
                                    SharedString::from(format!(
                                        "wl-out-chain-{entry_id}-{row_ix}-{entry_ix}"
                                    )),
                                    div()
                                        .id(SharedString::from(format!(
                                            "wl-out-scroll-{entry_id}-{row_ix}-{entry_ix}"
                                        )))
                                        .w_full()
                                        .max_h(px(256.0))
                                        .overflow_y_scroll()
                                        .rounded(px(8.0))
                                        .bg(tokens.code_bg)
                                        .border_1()
                                        .border_color(tokens.code_border)
                                        .p(px(8.0))
                                        .child(
                                            ui::mono(div())
                                                .text_size(typo.code_size())
                                                .line_height(relative(1.5))
                                                .text_color(if failed {
                                                    tokens.error
                                                } else {
                                                    tokens.text_muted
                                                })
                                                .child(rendered_text),
                                        ),
                                ))
                                .when(output_truncated, |d| {
                                    d.child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "wl-out-full-{entry_id}-{row_ix}-{entry_ix}"
                                            )))
                                            .flex_none()
                                            .h(px(24.0))
                                            .px(px(8.0))
                                            .flex()
                                            .items_center()
                                            .rounded(px(6.0))
                                            .cursor_pointer()
                                            .text_size(typo.xs_size())
                                            .text_color(faint)
                                            .hover(move |s| {
                                                s.bg(tokens.hover_bg).text_color(tokens.text_body)
                                            })
                                            .wave_rounded(px(6.0))
                                            .child(t("agentSession", "showFullOutput"))
                                            .on_click(move |_, _window, cx| {
                                                view_full.update(cx, |this, cx| {
                                                    this.toggle_expanded(&full_key_click, cx);
                                                });
                                            }),
                                    )
                                })
                            }),
                    )
                })
                .into_any_element()
        }
    }
}

/// 网页搜索结果链接（orca `NativeChatToolAnnotations` 搜索结果框）：标题 + 弱色 URL，最多 5 条。
fn render_web_results(
    entry_id: &str,
    results: &[WebSearchResult],
    row_ix: usize,
    tokens: ChatTokens,
    typo: ChatTypography,
) -> AnyElement {
    div()
        .w_full()
        .rounded(px(8.0))
        .border_1()
        .border_color(tokens.code_border)
        .p(px(4.0))
        .flex()
        .flex_col()
        .children(results.iter().take(5).enumerate().map(|(ridx, hit)| {
            let url = hit.url.clone();
            div()
                .id(SharedString::from(format!(
                    "wl-web-{entry_id}-{row_ix}-{ridx}"
                )))
                .px(px(6.0))
                .py(px(3.0))
                .rounded(px(6.0))
                .cursor_pointer()
                .hover(move |s| s.bg(tokens.hover_bg))
                .wave_rounded(px(6.0))
                .flex()
                .flex_col()
                .child(
                    div()
                        .truncate()
                        .text_size(typo.xs_size())
                        .text_color(tokens.text_body)
                        .child(if hit.title.trim().is_empty() {
                            hit.url.clone()
                        } else {
                            hit.title.clone()
                        }),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(typo.xxs_size())
                        .text_color(tokens.text_muted)
                        .child(hit.url.clone()),
                )
                .on_click(move |_, _window, cx| cx.open_url(&url))
        }))
        .into_any_element()
}

fn resolve_file_in_cwd(cwd: &Path, raw: &str) -> std::path::PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    }
}

pub(super) fn truncate_display(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let head: String = s.chars().take(max_chars).collect();
        format!("{head}\n…")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_app_core::agent_session::{AgentDriverKind, AgentSessionId, AgentTurn};
    use std::path::PathBuf;

    #[test]
    fn 已完成回合默认折叠工作过程并在展开后露出工作日志() {
        let cwd = PathBuf::from(r"D:\Git\mini-term");
        let mut st = AgentThreadState::new(
            AgentSessionId("s1".into()),
            "p1".into(),
            AgentDriverKind::ClaudeStream,
            cwd.clone(),
            None,
            1000,
        );
        st.turns.push(AgentTurn {
            id: "t1".into(),
            seq: 1,
            status: TurnStatus::Completed,
            started_at_ms: 1000,
            completed_at_ms: Some(15_000),
            items: vec![
                TimelineItem::UserMessage {
                    id: "u1".into(),
                    text: "分析一下".into(),
                    attachments: vec![],
                    reply_to: None,
                },
                TimelineItem::Thinking {
                    id: "th1".into(),
                    text: "先查一下".into(),
                    estimated_tokens: Some(120),
                    duration_ms: Some(2500),
                    finished: true,
                    parent_tool_use_id: None,
                },
                TimelineItem::ToolCall {
                    id: "tc1".into(),
                    category: ToolCategory::Shell,
                    name: "Bash".into(),
                    summary: "git status --short".into(),
                    input_json: String::new(),
                    output_text: String::new(),
                    file_diff: None,
                    status: ToolStatus::Completed,
                    exit_code: Some(0),
                    duration_ms: Some(150),
                    started_at_ms: Some(2000),
                    parent_tool_use_id: None,
                    meta: Default::default(),
                },
                TimelineItem::ToolCall {
                    id: "tc2".into(),
                    category: ToolCategory::Mcp,
                    name: "mcp__ai-memory__memory_query".into(),
                    summary: "agent session".into(),
                    input_json: String::new(),
                    output_text: String::new(),
                    file_diff: None,
                    status: ToolStatus::Completed,
                    exit_code: None,
                    duration_ms: Some(80),
                    started_at_ms: Some(2200),
                    parent_tool_use_id: None,
                    meta: Default::default(),
                },
                TimelineItem::ToolCall {
                    id: "tc3".into(),
                    category: ToolCategory::Read,
                    name: "Read".into(),
                    summary: r"D:\Git\mini-term\docs\plans\design.md".into(),
                    input_json: String::new(),
                    output_text: String::new(),
                    file_diff: None,
                    status: ToolStatus::Completed,
                    exit_code: None,
                    duration_ms: Some(30),
                    started_at_ms: Some(2300),
                    parent_tool_use_id: None,
                    meta: Default::default(),
                },
                TimelineItem::AssistantText {
                    id: "a1".into(),
                    markdown: "分析完成。".into(),
                    finished: true,
                    parent_tool_use_id: None,
                },
            ],
            turn_diff: None,
            cost_usd: Some(0.12),
            cli_anchor: None,
        });

        // 1. 默认态（expanded_turns 空）：工作过程折叠在紧跟气泡的 TurnStatusBar 下，只露最终答案；
        //    操作行并进答案那一行（不再单独成行）
        let collapsed = project_rows(&st, &HashSet::new(), 16_000);
        assert_eq!(collapsed.len(), 3);
        assert!(matches!(collapsed[0], TimelineRow::UserBubble { .. }));
        assert!(matches!(
            collapsed[1],
            TimelineRow::TurnStatusBar {
                has_collapsible_work: true,
                work_expanded: false,
                ..
            }
        ));
        assert!(matches!(
            &collapsed[2],
            TimelineRow::AssistantMessage {
                finished: true,
                actions: Some(AssistantActions {
                    is_latest: true,
                    ..
                }),
                ..
            }
        ));

        // 2. 展开该回合后：WorkLog 出现并生成自然摘要句、规整 MCP 名与相对路径
        let mut expanded_turns = HashSet::new();
        expanded_turns.insert(1);
        let expanded = project_rows(&st, &expanded_turns, 16_000);
        assert_eq!(expanded.len(), 4);
        match &expanded[2] {
            TimelineRow::WorkLog {
                is_active,
                entries,
                summary_sentence,
                ..
            } => {
                assert!(!is_active);
                assert_eq!(entries.len(), 4);
                assert!(!summary_sentence.is_empty());
                // orca：MCP 不加动词，显示「Server / tool」
                if let WorkLogEntry::Tool { label, .. } = &entries[2] {
                    assert_eq!(label.verb, None);
                    let mcp = label.mcp.as_ref().expect("mcp identity");
                    assert_eq!(mcp.server, "Ai memory");
                    assert_eq!(mcp.tool, "memory query");
                } else {
                    panic!("expected mcp tool");
                }
                // 读取目标是文件名，悬停 / 点击用完整路径
                if let WorkLogEntry::Tool { label, .. } = &entries[3] {
                    assert_eq!(label.target, "design.md");
                    assert!(
                        label
                            .file_path
                            .as_deref()
                            .is_some_and(|p| p.ends_with("design.md"))
                    );
                } else {
                    panic!("expected read tool");
                }
            }
            other => panic!("expected WorkLog, got {other:?}"),
        }
    }

    fn tool(id: &str, status: ToolStatus, parent: Option<&str>) -> TimelineItem {
        TimelineItem::ToolCall {
            id: id.into(),
            category: if id.starts_with("task") {
                ToolCategory::Subagent
            } else {
                ToolCategory::Shell
            },
            name: if id.starts_with("task") {
                "Task"
            } else {
                "Bash"
            }
            .into(),
            summary: format!("run {id}"),
            input_json: String::new(),
            output_text: String::new(),
            file_diff: None,
            status,
            exit_code: None,
            duration_ms: None,
            started_at_ms: None,
            parent_tool_use_id: parent.map(String::from),
            meta: Default::default(),
        }
    }

    fn text(id: &str, md: &str, parent: Option<&str>) -> TimelineItem {
        TimelineItem::AssistantText {
            id: id.into(),
            markdown: md.into(),
            finished: true,
            parent_tool_use_id: parent.map(String::from),
        }
    }

    /// 子代理的正文与主线交错：主回复只渲染主线正文，子代理的不单独成行、也不把工作过程段拆开，
    /// 而是挂在 Task 汇总的预览上。
    #[test]
    fn subagent_prose_is_not_rendered_as_part_of_the_main_reply() {
        let mut st = AgentThreadState::new(
            AgentSessionId("s1".into()),
            "p1".into(),
            AgentDriverKind::ClaudeStream,
            PathBuf::from(r"D:\Git\mini-term"),
            None,
            1000,
        );
        st.turns.push(AgentTurn {
            id: "t1".into(),
            seq: 1,
            status: TurnStatus::Completed,
            started_at_ms: 1000,
            completed_at_ms: Some(9000),
            items: vec![
                tool("task-1", ToolStatus::Running, None),
                text("sub-a", "SUB looking around", Some("task-1")),
                tool("child-1", ToolStatus::Completed, Some("task-1")),
                TimelineItem::Thinking {
                    id: "sub-th".into(),
                    text: "SUB thinking".into(),
                    estimated_tokens: None,
                    duration_ms: None,
                    finished: true,
                    parent_tool_use_id: Some("task-1".into()),
                },
                text("main", "Main reply.", None),
                text("sub-b", "SUB final words", Some("task-1")),
            ],
            turn_diff: None,
            cost_usd: None,
            cli_anchor: None,
        });
        let mut expanded = HashSet::new();
        expanded.insert(1);
        let rows = project_rows(&st, &expanded, 16_000);
        let markdown: Vec<&str> = rows
            .iter()
            .filter_map(|r| match r {
                TimelineRow::AssistantMessage { raw_markdown, .. } => Some(raw_markdown.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(markdown, vec!["Main reply."]);
        // 子代理本身不进运行成员（它的内部工具 / 思考也不），这一段只剩子代理行
        let work_logs = rows
            .iter()
            .filter(|r| matches!(r, TimelineRow::WorkLog { .. }))
            .count();
        assert_eq!(work_logs, 0);
        let sub_rows: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| matches!(r, TimelineRow::SubagentSummary { .. }).then_some(i))
            .collect();
        assert_eq!(
            sub_rows.len(),
            1,
            "子代理只出一行，不在最终回复下再出一张卡"
        );
        assert!(matches!(
            &rows[sub_rows[0]],
            TimelineRow::SubagentSummary { subagents, .. }
                if subagents[0].output_preview == "SUB final words"
        ));
        let main_ix = rows
            .iter()
            .position(|r| matches!(r, TimelineRow::AssistantMessage { .. }))
            .unwrap();
        assert!(
            sub_rows[0] < main_ix,
            "子代理行排在所属运行的位置，在最终回复之前"
        );
        // 最新一条助手消息的操作行属于主线正文
        assert!(rows.iter().any(|r| matches!(
            r,
            TimelineRow::AssistantMessage {
                message_id,
                actions: Some(AssistantActions { is_latest: true, .. }),
                ..
            } if message_id == "1-main"
        )));
    }

    /// orca `NativeChatToolRunCallCounts`：失败与被拒算 failed，被 Stop 截断的单算 interrupted。
    #[test]
    fn work_log_counts_denied_as_failed_and_stop_as_interrupted() {
        let items = vec![
            tool("a", ToolStatus::Failed, None),
            tool("b", ToolStatus::Denied, None),
            tool("c", ToolStatus::Interrupted, None),
            tool("d", ToolStatus::Completed, None),
        ];
        let row = build_work_log_row(1, 0, false, &items, false).expect("work log");
        let TimelineRow::WorkLog {
            counts_text,
            succeeded,
            header_category,
            ..
        } = row
        else {
            panic!("expected WorkLog");
        };
        assert_eq!(
            counts_text,
            run_call_counts_text(2, 1),
            "两次失败（含被拒）+ 一次中断"
        );
        assert!(!succeeded);
        assert_eq!(header_category, Some(RunCategory::Command));
    }

    fn b3_state(status: TurnStatus, items: Vec<TimelineItem>) -> AgentThreadState {
        let mut st = AgentThreadState::new(
            AgentSessionId("s1".into()),
            "p1".into(),
            AgentDriverKind::ClaudeStream,
            PathBuf::from("/repo"),
            None,
            1000,
        );
        st.turns.push(AgentTurn {
            id: "t1".into(),
            seq: 1,
            status,
            started_at_ms: 1000,
            completed_at_ms: (status != TurnStatus::InProgress).then_some(9000),
            items,
            turn_diff: None,
            cost_usd: None,
            cli_anchor: None,
        });
        st
    }

    /// Fork（R3#33 / R3#34）：已结束回合的回复带 `fork_seq`，进行中的不带；分叉会话在继承的最后一个
    /// 回合之后画「Forked from」分隔线，继承回合一个都没载入时画在最前。
    /// R3#20：定稿回复里独占一行的图片拎成图片段（相对路径按 cwd 解析，网址进闸），
    /// 流式中不切；没有独占一行图片的回复不切。
    #[test]
    fn standalone_images_split_finished_replies_into_segments() {
        use super::super::chat_images::RowImage;
        use mt_app_core::agent_session::ChatImageSrc;
        let reply = |id: &str, md: &str, finished: bool| TimelineItem::AssistantText {
            id: id.into(),
            markdown: md.into(),
            finished,
            parent_tool_use_id: None,
        };
        let mut st = b3_state(
            TurnStatus::Completed,
            vec![reply(
                "a1",
                "看图：\n\n![shot](out/a.png)\n![](https://x.dev/b.png)\n\n完。",
                true,
            )],
        );
        st.cwd = PathBuf::from("/proj");
        let rows = project_rows(&st, &HashSet::new(), 10_000);
        let segs: Vec<Option<Vec<RowSegment>>> = rows
            .iter()
            .filter_map(|r| match r {
                TimelineRow::AssistantMessage { segments, .. } => Some(segments.clone()),
                _ => None,
            })
            .collect();
        let first = segs[0].as_ref().expect("第一条有独占一行的图片");
        assert_eq!(first.len(), 3);
        assert!(matches!(&first[0], RowSegment::Markdown(t) if t.contains("看图")));
        assert_eq!(
            first[1],
            RowSegment::Images(vec![
                RowImage {
                    alt: "shot".into(),
                    src: ChatImageSrc::Local(PathBuf::from("/proj/out/a.png")),
                    href: None,
                },
                RowImage {
                    alt: String::new(),
                    src: ChatImageSrc::RemoteHttps {
                        url: "https://x.dev/b.png".into(),
                        host: "x.dev".into(),
                    },
                    href: None,
                },
            ])
        );
        // 行内夹在文字里的图片不切
        let st = b3_state(
            TurnStatus::Completed,
            vec![reply("a2", "行内 ![x](a.png) 不切", true)],
        );
        let rows = project_rows(&st, &HashSet::new(), 10_000);
        assert!(rows.iter().all(|r| !matches!(
            r,
            TimelineRow::AssistantMessage {
                segments: Some(_),
                ..
            }
        )));

        // 流式中：图片那一行还在写（没换行）不切
        let st = b3_state(
            TurnStatus::InProgress,
            vec![reply("a1", "![shot](a.png)", false)],
        );
        let rows = project_rows(&st, &HashSet::new(), 10_000);
        assert!(rows.iter().all(|r| !matches!(
            r,
            TimelineRow::AssistantMessage {
                segments: Some(_),
                ..
            }
        )));
        // 流式中：那一行写完了就拎出来，后面正在写的半行是最后一段文字（不加路径链接）
        let mut st = b3_state(
            TurnStatus::InProgress,
            vec![reply("a1", "看图：\n\n![shot](out/a.png)\n继续写", false)],
        );
        st.cwd = PathBuf::from("/proj");
        let rows = project_rows(&st, &HashSet::new(), 10_000);
        let segs = rows
            .iter()
            .find_map(|r| match r {
                TimelineRow::AssistantMessage {
                    segments: Some(s), ..
                } => Some(s.clone()),
                _ => None,
            })
            .expect("流式中已收尾的图片行切开");
        assert_eq!(segs.len(), 3);
        assert!(matches!(&segs[1], RowSegment::Images(imgs) if imgs.len() == 1));
        assert!(matches!(&segs[2], RowSegment::Markdown(t) if t.as_ref() == "继续写"));
    }

    #[test]
    fn fork_offer_and_forked_from_divider_follow_the_inherited_boundary() {
        use mt_app_core::agent_session::ForkOrigin;
        let reply = |id: &str| TimelineItem::AssistantText {
            id: id.into(),
            markdown: "done".into(),
            finished: true,
            parent_tool_use_id: None,
        };
        let mut st = b3_state(TurnStatus::Completed, vec![reply("a1")]);
        st.turns.push(AgentTurn {
            id: "t2".into(),
            seq: 2,
            status: TurnStatus::InProgress,
            started_at_ms: 9000,
            items: vec![reply("a2")],
            ..AgentTurn::default()
        });
        st.forked_from = Some(ForkOrigin {
            source_id: "src".into(),
            source_title: "源".into(),
            through_seq: 1,
            ..ForkOrigin::default()
        });
        let rows = project_rows(&st, &HashSet::new(), 10_000);
        let forks: Vec<(String, Option<u64>)> = rows
            .iter()
            .filter_map(|r| match r {
                TimelineRow::AssistantMessage { key, fork_seq, .. } => {
                    Some((key.clone(), *fork_seq))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            forks,
            vec![
                ("md-1-a1".to_string(), Some(1)),
                ("md-2-a2".to_string(), None)
            ]
        );
        let divider = rows
            .iter()
            .position(|r| matches!(r, TimelineRow::ForkedFrom { .. }))
            .expect("有分隔线");
        let first_of_turn2 = rows
            .iter()
            .position(|r| r.row_key().contains("-2"))
            .expect("第 2 回合的行");
        assert!(divider < first_of_turn2, "分隔线在继承的第 1 回合之后");

        // 继承回合都没载入（分页）：分隔线在最前（历史加载条之后）
        st.forked_from.as_mut().unwrap().through_seq = 0;
        let rows = project_rows(&st, &HashSet::new(), 10_000);
        assert!(matches!(rows.first(), Some(TimelineRow::ForkedFrom { .. })));
    }

    /// orca 运行规则：结束后只有一条命令时标题就是命令；提问工具不进运行；TodoWrite 化成任务清单成员；
    /// 看过的图片挂在运行上；不再有 6 步上限。
    #[test]
    fn b3_work_log_members_follow_orca_run_rules() {
        let mut cmd = tool("a", ToolStatus::Completed, None);
        if let TimelineItem::ToolCall { input_json, .. } = &mut cmd {
            *input_json = r#"{"command":"cargo test -p mt-app"}"#.into();
        }
        let mut ask = tool("ask", ToolStatus::Completed, None);
        if let TimelineItem::ToolCall { name, category, .. } = &mut ask {
            *name = "AskUserQuestion".into();
            *category = ToolCategory::Other;
        }
        let row = build_work_log_row(1, 0, false, &[cmd.clone(), ask], false).unwrap();
        let TimelineRow::WorkLog {
            summary_sentence,
            entries,
            succeeded,
            ..
        } = row
        else {
            panic!("expected WorkLog");
        };
        assert_eq!(summary_sentence, "cargo test -p mt-app");
        assert_eq!(entries.len(), 1, "AskUserQuestion 由等待输入行 / 回执占位");
        assert!(succeeded);

        let mut read = tool("img", ToolStatus::Completed, None);
        if let TimelineItem::ToolCall {
            name,
            category,
            meta,
            ..
        } = &mut read
        {
            *name = "Read".into();
            *category = ToolCategory::Read;
            meta.output_images = vec!["/repo/shot.png".into()];
        }
        let mut todo = tool("todo", ToolStatus::Completed, None);
        if let TimelineItem::ToolCall { name, category, .. } = &mut todo {
            *name = "TodoWrite".into();
            *category = ToolCategory::Todo;
        }
        let plan = TimelineItem::Plan {
            id: "plan".into(),
            steps: vec![PlanStep {
                label: "Ship".into(),
                status: PlanStepStatus::InProgress,
            }],
            prev_steps: vec![],
        };
        let mut items = vec![read, todo, plan];
        for n in 0..8 {
            items.push(tool(&format!("c{n}"), ToolStatus::Completed, None));
        }
        let row = build_work_log_row(1, 1, false, &items, false).unwrap();
        let TimelineRow::WorkLog {
            entries,
            viewed_images,
            header_category,
            ..
        } = row
        else {
            panic!("expected WorkLog");
        };
        // 1 读 + 1 任务清单 + 8 命令，TodoWrite 本身不另起一行
        assert_eq!(entries.len(), 10);
        assert!(matches!(entries[1], WorkLogEntry::TaskList { .. }));
        assert_eq!(viewed_images, vec!["/repo/shot.png".to_string()]);
        assert_eq!(header_category, Some(RunCategory::Tool), "混合运行用扳手");
    }

    /// 提问挂着时时间线出「Awaiting user input」行、不再重复「等待回答」活动行；
    /// 用户停下的最后一回合状态条带「Continue」。
    #[test]
    fn b3_awaiting_input_row_and_continue_on_interrupted_turn() {
        let mut st = b3_state(TurnStatus::InProgress, vec![]);
        st.status = AgentRunStatus::Working;
        st.pending_interactions
            .push(PendingInteraction::UserQuestion {
                request_id: "q1".into(),
                tool_use_id: None,
                questions: vec![InteractiveQuestion {
                    question: "Which DB?".into(),
                    ..Default::default()
                }],
            });
        let rows = project_rows(&st, &HashSet::new(), 5000);
        assert!(rows.iter().any(|r| matches!(
            r,
            TimelineRow::AwaitingInput { key, questions, .. }
                if key == "awaiting-q1" && questions[0].question == "Which DB?"
        )));
        assert!(
            !rows
                .iter()
                .any(|r| matches!(r, TimelineRow::ActivityLine { .. }))
        );

        let mut st = b3_state(
            TurnStatus::Interrupted,
            vec![tool("a", ToolStatus::Interrupted, None)],
        );
        st.status = AgentRunStatus::Idle;
        let rows = project_rows(&st, &HashSet::new(), 10_000);
        assert!(rows.iter().any(|r| matches!(
            r,
            TimelineRow::TurnStatusBar {
                can_continue: true,
                ..
            }
        )));
    }

    #[test]
    fn 末尾有进行中的工具摘要时不再重复运行中活动行() {
        let cwd = PathBuf::from(r"D:\Git\mini-term");
        let mut st = AgentThreadState::new(
            AgentSessionId("s1".into()),
            "p1".into(),
            AgentDriverKind::ClaudeStream,
            cwd,
            None,
            1000,
        );
        let user = TimelineItem::UserMessage {
            id: "u1".into(),
            text: "测试gui".into(),
            attachments: vec![],
            reply_to: None,
        };
        st.turns.push(AgentTurn {
            id: "t1".into(),
            seq: 1,
            status: TurnStatus::InProgress,
            started_at_ms: 1000,
            completed_at_ms: None,
            items: vec![user.clone()],
            turn_diff: None,
            cost_usd: None,
            cli_anchor: None,
        });
        let has_activity = |rows: &[TimelineRow]| {
            rows.iter()
                .any(|r| matches!(r, TimelineRow::ActivityLine { .. }))
        };

        // 1. 刚开跑、还没任何过程：活动行是唯一的「正在跑」提示
        assert!(has_activity(&project_rows(&st, &HashSet::new(), 19_000)));

        // 2. 末尾是进行中的工具摘要：它自带脉冲点与最新调用，不再追加「运行中 18s」
        st.turns[0].items.push(TimelineItem::ToolCall {
            id: "tc1".into(),
            category: ToolCategory::Mcp,
            name: "mcp__ai-memory__memory_read_page".into(),
            summary: "page".into(),
            input_json: String::new(),
            output_text: String::new(),
            file_diff: None,
            status: ToolStatus::Running,
            exit_code: None,
            duration_ms: None,
            started_at_ms: Some(2000),
            parent_tool_use_id: None,
            meta: Default::default(),
        });
        let rows = project_rows(&st, &HashSet::new(), 19_000);
        assert!(rows.iter().any(|r| matches!(
            r,
            TimelineRow::WorkLog {
                is_active: true,
                ..
            }
        )));
        assert!(
            !has_activity(&rows),
            "进行中的工具摘要下不应再有运行中活动行"
        );

        // 3. 停止中说的是别的事：即便末尾是工具摘要也照常显示
        st.status = AgentRunStatus::Stopping;
        assert!(has_activity(&project_rows(&st, &HashSet::new(), 19_000)));
        st.status = AgentRunStatus::Working;

        // 4. 工具后面开始输出正文：末尾不再是工具摘要，活动行回来
        st.turns[0].items.push(TimelineItem::AssistantText {
            id: "a1".into(),
            markdown: "查到了".into(),
            finished: false,
            parent_tool_use_id: None,
        });
        assert!(has_activity(&project_rows(&st, &HashSet::new(), 19_000)));

        // 5. 工具获批后在跑、审批记录接在它后面：摘要仍是进行中，不能先画成 ✓ 已完成（12-10 E2E）
        st.turns[0].items = vec![
            user,
            TimelineItem::ToolCall {
                id: "tc-ping".into(),
                category: ToolCategory::Shell,
                name: "Bash".into(),
                summary: "ping -n 60 127.0.0.1".into(),
                input_json: String::new(),
                output_text: String::new(),
                file_diff: None,
                status: ToolStatus::Running,
                exit_code: None,
                duration_ms: None,
                started_at_ms: Some(2000),
                parent_tool_use_id: None,
                meta: Default::default(),
            },
            TimelineItem::SystemNotice {
                id: "approved-tc-ping".into(),
                level: mt_app_core::agent_session::NoticeLevel::Info,
                text: "Allowed Bash".into(),
                notice_kind: Default::default(),
                details: None,
                action: None,
                record: None,
            },
        ];
        let rows = project_rows(&st, &HashSet::new(), 19_000);
        assert!(
            rows.iter().any(|r| matches!(
                r,
                TimelineRow::WorkLog {
                    is_active: true,
                    ..
                }
            )),
            "工具还在跑，摘要应保持进行中"
        );
    }

    fn b2_user(id: &str, text: &str) -> TimelineItem {
        TimelineItem::UserMessage {
            id: id.into(),
            text: text.into(),
            attachments: vec![],
            reply_to: None,
        }
    }

    fn b2_notice(id: &str, kind: NoticeKind, text: &str, details: Option<&str>) -> TimelineItem {
        TimelineItem::SystemNotice {
            id: id.into(),
            level: NoticeLevel::Info,
            text: text.into(),
            notice_kind: kind,
            details: details.map(String::from),
            action: None,
            record: None,
        }
    }

    /// B2 #4：状态条紧跟用户气泡，零步骤的进行中回合也有（之后才是活动行）。
    #[test]
    fn b2_status_bar_follows_user_bubble_even_without_steps() {
        let mut st = b3_state(TurnStatus::InProgress, vec![b2_user("u1", "你好")]);
        st.status = AgentRunStatus::Working;
        let rows = project_rows(&st, &HashSet::new(), 4000);
        assert_eq!(rows.len(), 3, "{rows:?}");
        assert!(matches!(rows[0], TimelineRow::UserBubble { .. }));
        assert!(matches!(
            rows[1],
            TimelineRow::TurnStatusBar {
                status: TurnStatus::InProgress,
                has_collapsible_work: false,
                live_elapsed_ms: Some(3000),
                ..
            }
        ));
        assert!(matches!(
            &rows[2],
            TimelineRow::ActivityLine {
                compacting: false,
                tooltip: None,
                ..
            }
        ));
    }

    /// B2 #1 / #2：每条正文一行（键稳定，流式期间不加文件链接）；每回合只有最后一段主线正文挂操作行，
    /// 全会话最新那个常显；进行中的回合不出操作行。
    #[test]
    fn b2_one_row_per_message_and_one_action_row_per_turn() {
        let mut st = b3_state(
            TurnStatus::Completed,
            vec![
                b2_user("u1", "q1"),
                text("a1", "first part", None),
                tool("tc1", ToolStatus::Completed, None),
                text("a2", "second part", None),
            ],
        );
        st.turns.push(AgentTurn {
            id: "t2".into(),
            seq: 2,
            status: TurnStatus::InProgress,
            started_at_ms: 10_000,
            completed_at_ms: None,
            items: vec![
                b2_user("u2", "q2"),
                TimelineItem::AssistantText {
                    id: "a3".into(),
                    markdown: "streaming ~half".into(),
                    finished: false,
                    parent_tool_use_id: None,
                },
            ],
            turn_diff: None,
            cost_usd: None,
            cli_anchor: None,
        });
        st.status = AgentRunStatus::Working;
        let mut expanded = HashSet::new();
        expanded.insert(1);
        let rows = project_rows(&st, &expanded, 12_000);
        let messages: Vec<(&str, Option<bool>, bool)> = rows
            .iter()
            .filter_map(|r| match r {
                TimelineRow::AssistantMessage {
                    key,
                    actions,
                    finished,
                    ..
                } => Some((
                    key.as_str(),
                    actions.as_ref().map(|a| a.is_latest),
                    *finished,
                )),
                _ => None,
            })
            .collect();
        assert_eq!(
            messages,
            vec![
                ("md-1-a1", None, true),
                ("md-1-a2", Some(true), true),
                ("md-2-a3", None, false),
            ],
            "旧回合最后一段挂操作行；进行中回合没有；最新的就是回合 1 那个"
        );
        // 流式正文单 `~` 也转义，内容不随定稿与否换键
        let streaming = rows
            .iter()
            .find_map(|r| match r {
                TimelineRow::AssistantMessage { key, content, .. } if key == "md-2-a3" => {
                    Some(content.to_string())
                }
                _ => None,
            })
            .unwrap();
        assert!(streaming.contains("\\~half"), "{streaming}");
    }

    /// B2 #14：整段正文不再按块拆行 —— 跨段的引用式链接定义、松散列表、围栏代码块都留在同一行里
    /// （拆开后 `[docs][1]` 找不到定义、松散列表被切成两张表）。
    #[test]
    fn b2_long_markdown_stays_in_one_row() {
        let md = "See [docs][1].\n\n- one\n\n- two\n\n```rust\nfn main() {}\n```\n\n[1]: https://example.com\n";
        for finished in [false, true] {
            let mut st = b3_state(
                if finished {
                    TurnStatus::Completed
                } else {
                    TurnStatus::InProgress
                },
                vec![
                    b2_user("u1", "q"),
                    TimelineItem::AssistantText {
                        id: "a1".into(),
                        markdown: md.into(),
                        finished,
                        parent_tool_use_id: None,
                    },
                ],
            );
            st.status = if finished {
                AgentRunStatus::Idle
            } else {
                AgentRunStatus::Working
            };
            let rows = project_rows(&st, &HashSet::new(), 12_000);
            let bodies: Vec<String> = rows
                .iter()
                .filter_map(|r| match r {
                    TimelineRow::AssistantMessage { content, .. } => Some(content.to_string()),
                    _ => None,
                })
                .collect();
            assert_eq!(bodies.len(), 1, "finished={finished}: {rows:?}");
            assert!(bodies[0].contains("[1]: https://example.com"));
            assert!(bodies[0].contains("- two"));
        }
    }

    /// B2 #9：压缩完成 / 失败 / 清空上下文画成分隔行，压缩前后 token 数从详情里解析。
    #[test]
    fn b2_compaction_and_clear_notices_become_divider_rows() {
        let st = b3_state(
            TurnStatus::Completed,
            vec![
                b2_user("u1", "q"),
                b2_notice(
                    "c1",
                    NoticeKind::ContextCompacted,
                    "Context compacted",
                    Some(r#"{"preTokens":152000,"postTokens":9800}"#),
                ),
                b2_notice("c2", NoticeKind::CompactFailed, "boom", None),
                b2_notice("c3", NoticeKind::ContextCleared, "cleared", None),
                text("a1", "done", None),
            ],
        );
        let rows = project_rows(&st, &HashSet::new(), 12_000);
        let dividers: Vec<&TimelineRow> = rows
            .iter()
            .filter(|r| {
                matches!(
                    r,
                    TimelineRow::CompactionDivider { .. } | TimelineRow::ContextCleared { .. }
                )
            })
            .collect();
        assert_eq!(dividers.len(), 3, "{rows:?}");
        assert!(matches!(
            dividers[0],
            TimelineRow::CompactionDivider {
                failed: false,
                sizes: CompactionSizes {
                    before: Some(152_000),
                    after: Some(9_800)
                },
                ..
            }
        ));
        assert!(matches!(
            dividers[1],
            TimelineRow::CompactionDivider { failed: true, detail: Some(d), .. } if d == "boom"
        ));
        assert!(matches!(dividers[2], TimelineRow::ContextCleared { .. }));
        assert!(
            !rows
                .iter()
                .any(|r| matches!(r, TimelineRow::SystemNotice { .. })),
            "这三类不再出通知卡"
        );
    }

    /// B2 #10：没发出去的回合把错误挂在气泡上，不出状态条、不出错误卡。
    #[test]
    fn b2_send_failure_attaches_to_user_bubble() {
        let mut st = b3_state(
            TurnStatus::Failed,
            vec![
                b2_user("u1", "hello"),
                TimelineItem::SystemNotice {
                    id: "err".into(),
                    level: NoticeLevel::Error,
                    text: "pipe closed".into(),
                    notice_kind: NoticeKind::SendFailed,
                    details: None,
                    action: None,
                    record: None,
                },
            ],
        );
        st.turns[0].completed_at_ms = None;
        let rows = project_rows(&st, &HashSet::new(), 12_000);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(matches!(
            &rows[0],
            TimelineRow::UserBubble { send_failed: Some(e), message_id, .. }
                if e == "pipe closed" && message_id == "1-u1"
        ));
    }

    /// B2 #4：活动行优先级 —— 限流重试（原文进悬停提示，回合内的限流通知卡收起）> 压缩中 > 思考 / 工作中。
    #[test]
    fn b2_activity_line_shows_retry_then_compacting() {
        let mut st = b3_state(
            TurnStatus::InProgress,
            vec![
                b2_user("u1", "q"),
                TimelineItem::SystemNotice {
                    id: "rl".into(),
                    level: NoticeLevel::Warning,
                    text: "Retry 2 of 10. overloaded".into(),
                    notice_kind: NoticeKind::RateLimited,
                    details: None,
                    action: Some(NoticeAction::Retry),
                    record: None,
                },
            ],
        );
        st.status = AgentRunStatus::Working;
        st.compacting = true;
        let retry = RateLimitRetry {
            attempt: Some(2),
            max_attempts: Some(10),
            retry_at_ms: Some(17_000),
            server_busy: true,
            raw_message: Some("529 overloaded".into()),
        };
        st.rate_limit_retry = Some(retry.clone());
        let rows = project_rows(&st, &HashSet::new(), 5_000);
        let expected = retry_activity_label(&retry, 5_000);
        assert!(expected.contains("2/10"), "{expected}");
        assert!(matches!(
            rows.last(),
            Some(TimelineRow::ActivityLine { label, tooltip: Some(t), compacting: false, .. })
                if *label == expected && t == "529 overloaded"
        ));
        assert!(
            !rows
                .iter()
                .any(|r| matches!(r, TimelineRow::SystemNotice { .. })),
            "回合进行中的限流由活动行说，不再出卡"
        );

        // 重试结束（流恢复）后压缩中接管活动行
        st.rate_limit_retry = None;
        let rows = project_rows(&st, &HashSet::new(), 5_000);
        assert!(matches!(
            rows.last(),
            Some(TimelineRow::ActivityLine {
                compacting: true,
                ..
            })
        ));
    }

    #[test]
    fn 聊天配色token支持亮暗与透明背景保底() {
        let dark = ChatTokens::resolve(false);
        let glass = ChatTokens::resolve(true);
        assert!(glass.user_bubble_bg.a >= 0.80);
        assert!(glass.composer_bg.a >= 0.80);
        assert!(
            dark.canvas_bg.a <= 0.10,
            "画布不能叠乘实心砖块遮住终端区底层"
        );
    }

    /// 流式时投影每 33ms 跑一遍：旧回合定稿的正文不能每次重新清洗（一次完整 GFM 解析），
    /// 只有正在长的那条每次现算（它也不进备忘）。
    #[test]
    fn 重复投影不重新清洗定稿正文() {
        use super::super::md_memo;
        let mut st = AgentThreadState::new(
            AgentSessionId("memo".into()),
            "p1".into(),
            AgentDriverKind::ClaudeStream,
            PathBuf::from(r"D:\Git\mini-term"),
            None,
            1000,
        );
        let user = |id: &str, text: &str| TimelineItem::UserMessage {
            id: id.into(),
            text: text.into(),
            attachments: vec![],
            reply_to: None,
        };
        let reply = |id: &str, text: &str, finished: bool| TimelineItem::AssistantText {
            id: id.into(),
            markdown: text.into(),
            finished,
            parent_tool_use_id: None,
        };
        st.turns.push(AgentTurn {
            id: "t1".into(),
            seq: 1,
            status: TurnStatus::Completed,
            started_at_ms: 1000,
            completed_at_ms: Some(2000),
            items: vec![
                user("u1", "备忘测试：第一问 <kbd>x</kbd>"),
                reply("a1", "备忘测试：**第一答** ![图](a.png)", true),
            ],
            ..Default::default()
        });
        st.turns.push(AgentTurn {
            id: "t2".into(),
            seq: 2,
            status: TurnStatus::InProgress,
            started_at_ms: 3000,
            items: vec![
                user("u2", "备忘测试：第二问"),
                reply("a2", "备忘测试：还在长的第二答 **", false),
            ],
            ..Default::default()
        });

        let before = md_memo::computed_count();
        let first = project_rows(&st, &HashSet::new(), 4000);
        assert_eq!(
            md_memo::computed_count() - before,
            3,
            "首次投影：两条用户消息 + 一条定稿回复各算一次，流式那条不进备忘"
        );

        let before = md_memo::computed_count();
        let second = project_rows(&st, &HashSet::new(), 4000);
        assert_eq!(md_memo::computed_count(), before, "第二次投影全部命中");
        assert_eq!(first, second, "命中备忘的结果与重算的一样");

        // 第二答定稿：只多算这一条
        if let TimelineItem::AssistantText { finished, .. } = &mut st.turns[1].items[1] {
            *finished = true;
        }
        st.turns[1].status = TurnStatus::Completed;
        st.turns[1].completed_at_ms = Some(5000);
        let before = md_memo::computed_count();
        let _ = project_rows(&st, &HashSet::new(), 6000);
        assert_eq!(md_memo::computed_count() - before, 1);
    }
}
