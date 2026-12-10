//! 原生聊天时间线扁平化投影与 orca 风格渲染。
//!
//! 视觉与结构规范（§4 / §5.2）：
//! - 居中内容列：默认 46rem（736px），外观设置支持 Wide（960px）与 Full；
//! - 列内间距：普通行间 16px，同一回合连续 agent 行收成 8px；
//! - 用户气泡：`Bubble` 右对齐、最大宽 80%、14/10 内边距；超 8 行或 600 字折叠到 176px + 底部渐隐；
//!   下方 20px 悬停 meta（复制 ✓ 1.5s / 回复 / 时间）；
//! - 助手正文：无气泡整宽散文；单 `~` 不当删除线；代码块 30px 头部（语言名 + 换行 + 复制）；
//!   每条完成回复下带 20px 操作行（最新常显，旧的悬停显示）；
//! - 回合状态条：`Working for Xs` → `Worked for Xs` / `Interrupted after Xs` / `Failed after Xs`（等宽数字）；
//!   回合结束后工作过程默认折叠在状态条下（点击 `›` 展开），最后一段正文作为答案始终显示；
//! - 活动行：使用 `ShimmerText` 渲染运行态提示。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, AnyElement, App, Entity, FontWeight, InteractiveElement,
    IntoElement, MouseButton, MouseDownEvent, ObjectFit, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, StyledImage as _, Window, div, img, linear_color_stop,
    linear_gradient, prelude::FluentBuilder as _, px, relative,
};
use gpui_component::ActiveTheme as _;
use gpui_component::bubble::{Bubble, BubbleContent, BubbleVariant};
use gpui_component::diff::DiffState;
use gpui_component::message::MessageAlignment;
use gpui_component::shimmer::ShimmerText;
use gpui_component::text::{TextView, TextViewStyle};
use mt_app_core::agent_session::{
    AgentRunStatus, AgentThreadState, InlineFileDiff, InteractionRecord, InteractiveQuestion,
    KeyedRow, McpIdentity, MessageAttachment, NoticeAction, NoticeKind, NoticeLevel,
    PendingInteraction, PlanStep, PlanStepStatus, ReplyQuote, RunCall, RunCategory,
    SubagentCallSummary, TOOL_OUTPUT_PREVIEW_CHARS, TimelineItem, ToolCategory, ToolLineInput,
    ToolLineLabel, ToolStatus, TurnDiffAggregate, TurnDiffRef, TurnStatus,
    USER_MESSAGE_COLLAPSED_HEIGHT_PX, WebSearchResult, aggregate_turn_diffs,
    collect_subagent_summaries, completed_plan_steps, decode_mt_file_link, diff_plan_steps,
    escape_single_tildes, extract_candidate_file_paths, format_run_duration_secs,
    format_tool_duration, format_turn_elapsed, is_ask_tool_name, linkify_verified_file_paths,
    run_category, run_shared_category, should_collapse_user_message, split_streaming_markdown,
    split_turn_work_and_answer, subagent_group_header, tool_line_label, tool_run_headline,
};
use mt_app_core::agent_session::chat_layout::TRANSCRIPT_COLUMN_PAD_PX;
use mt_ui::icons::{StatusDot, StatusKind};

use crate::file_viewer::sanitize_session_markdown;
use crate::i18n::{t, tr};
use crate::menu::{self, MenuEntry, MenuItem};
use crate::ui;

use super::{AgentSessionView, menu_icon, pane_menu_options};
use super::code_block::{CODE_HEADER_HEIGHT, SessionCodeFeedback, session_code_block_actions};
use super::diff_view::{render_edit_diff_row, render_turn_diff_summary_card};
use super::icons::{
    ICON_ALERT, ICON_BOT, ICON_BRAIN, ICON_CHECK, ICON_CHEVRON_DOWN, ICON_CHEVRON_RIGHT,
    ICON_CLOSE, ICON_COPY, ICON_DIFF, ICON_FILE, ICON_IMAGE, ICON_LIST_CHECKS, ICON_LOADER,
    ICON_PLAY, ICON_PLUG, ICON_QUOTE, ICON_REPLY, ICON_REWIND, ICON_TASK_ACTIVE, ICON_TASK_DONE,
    ICON_TASK_FAILED, ICON_TASK_PENDING, ICON_TASK_SKIPPED, icon, run_category_icon,
    tool_category_icon,
};
use super::interaction::{render_awaiting_input_row, render_interaction_record};
use super::theme::{ChatTokens, ChatTypography};
use super::tool_words::{
    plan_delta_text, run_call_counts_text, run_headline_text, subagent_group_headline,
    subagent_state_text, subagent_tokens_text, tool_row_verb_text,
};
use mt_ui::tooltip::TooltipExt as _;

/// 供 `MessageScroller` 变高虚拟化消费的扁平时间线行。
#[derive(Clone, Debug, PartialEq)]
pub(super) enum TimelineRow {
    /// 顶部历史分页加载条（§5.1：仅在有更早回合时出现，200ms 延迟展示加载中，支持失败重试与手动点击）。
    HistoryLoader {
        key: String,
        loading: bool,
        error: Option<String>,
    },
    /// 离开期间到达的新消息之前插入的「NEW」细分隔线（§5.1：一输入即消失）。
    NewDivider {
        key: String,
    },
    UserBubble {
        key: String,
        id: String,
        turn_seq: u64,
        can_rewind: bool,
        text: String,
        attachments: Vec<MessageAttachment>,
        reply_to: Option<ReplyQuote>,
        timestamp_ms: i64,
        compact_top: bool,
    },
    /// 回合状态条（已完成/中断/失败时折叠或展开该回合工作过程，附带本轮 diff / 回滚入口）。
    TurnStatusBar {
        key: String,
        seq: u64,
        status: TurnStatus,
        duration_ms: Option<u64>,
        cost_usd: Option<f64>,
        has_collapsible_work: bool,
        work_expanded: bool,
        work_step_count: usize,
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
    MarkdownBlock {
        key: String,
        content: SharedString,
        raw_markdown: String,
        copy_ix: usize,
        compact_top: bool,
    },
    StreamingTail {
        key: String,
        content: SharedString,
        in_code_fence: bool,
        compact_top: bool,
    },
    /// 每条已完成 `AssistantText` 下方的 20px 操作行（最新常显，历史悬停显示）。
    AssistantActions {
        key: String,
        message_id: String,
        copy_text: String,
        timestamp_ms: i64,
        is_latest: bool,
    },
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
    /// 运行中回合底部活动行（ShimmerText + 等宽实时耗时 `Working for 12s`）。
    ActivityLine {
        key: String,
        label: String,
        started_at_ms: i64,
        elapsed_secs: u64,
    },
}

impl KeyedRow for TimelineRow {
    fn row_key(&self) -> &str {
        match self {
            Self::HistoryLoader { key, .. }
            | Self::NewDivider { key }
            | Self::UserBubble { key, .. }
            | Self::TurnStatusBar { key, .. }
            | Self::WorkLog { key, .. }
            | Self::SubagentSummary { key, .. }
            | Self::AwaitingInput { key, .. }
            | Self::TurnDiffSummary { key, .. }
            | Self::MarkdownBlock { key, .. }
            | Self::StreamingTail { key, .. }
            | Self::AssistantActions { key, .. }
            | Self::SystemNotice { key, .. }
            | Self::ActivityLine { key, .. } => key,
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
                expand_key == key || subagents.iter().any(|s| expand_key == format!("sub:{}", s.id))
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
    /// `Some((loading_visible, error))` 时在时间线顶部挂载历史分页提示行。
    pub history_loader: Option<(bool, Option<String>)>,
    /// 若提供且匹配某行 key、且其后存在更新消息，则在其下一行前插入 `TimelineRow::NewDivider`。
    pub new_divider_after_key: Option<&'a str>,
    /// 已在后台批量验证存在的文件路径映射：`候选规范路径 -> 绝对路径`。
    pub verified_file_paths: &'a HashMap<String, String>,
}

/// 兼容无附加选项的投影薄包装（用于单测及初始投影）。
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
            history_loader: state.has_older_turns.then_some((false, None)),
            new_divider_after_key: None,
            verified_file_paths: &empty_verified,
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
    if let Some((loading, error)) = &opts.history_loader {
        rows.push(TimelineRow::HistoryLoader {
            key: "history-loader".into(),
            loading: *loading,
            error: error.clone(),
        });
    }
    let mut copy_ix = 0usize;
    let total_turns = state.turns.len();

    // 定位全会话最新一条已完成的非空 AssistantText，其操作行常显，其余悬停显示
    let latest_assistant_key: Option<(u64, String)> = state.turns.iter().rev().find_map(|turn| {
        turn.items.iter().rev().find_map(|item| match item {
            TimelineItem::AssistantText {
                id,
                markdown,
                finished: true,
                parent_tool_use_id: None,
            } if !markdown.trim().is_empty() => Some((turn.seq, id.clone())),
            _ => None,
        })
    });

    for (turn_idx, turn) in state.turns.iter().enumerate() {
        let is_last_turn = turn_idx + 1 == total_turns;
        let has_later_completed_turn = state.turns[turn_idx + 1..]
            .iter()
            .any(|t| t.status == TurnStatus::Completed);
        let turn_in_progress = turn.status == TurnStatus::InProgress;
        let items = &turn.items;
        let (has_collapsible_work, final_answer_idx) = split_turn_work_and_answer(items);
        let work_expanded = turn_in_progress || expanded_turns.contains(&turn.seq);

        let duration_ms = turn
            .completed_at_ms
            .and_then(|end| end.checked_sub(turn.started_at_ms))
            .filter(|&d| d > 0)
            .map(|d| d as u64);
        let has_diff = turn.turn_diff.is_some();
        let can_rewind = matches!(turn.turn_diff, Some(TurnDiffRef::GitCheckpoint { .. }));
        let work_step_count = items
            .iter()
            .filter(|it| {
                matches!(it, TimelineItem::Thinking { .. } | TimelineItem::ToolCall { .. })
                    && !it.is_subagent_prose()
            })
            .count();

        let mut seg_idx = 0usize;
        let mut emitted_agent_in_turn = false;
        let mut status_bar_emitted = false;
        // 最近一次被停下的回合（且重启续跑通知没有自带 Continue）：状态条给「▶ Continue」
        let can_continue = is_last_turn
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

        let push_status_bar = |rows: &mut Vec<TimelineRow>,
                               emitted_agent: &mut bool,
                               status_bar_emitted: &mut bool| {
            if *status_bar_emitted || turn_in_progress {
                return;
            }
            let show = has_collapsible_work
                || has_diff
                || turn.cost_usd.is_some()
                || matches!(turn.status, TurnStatus::Interrupted | TurnStatus::Failed);
            if !show {
                return;
            }
            rows.push(TimelineRow::TurnStatusBar {
                can_continue,
                key: format!("turn-status-{}", turn.seq),
                seq: turn.seq,
                status: turn.status,
                duration_ms,
                cost_usd: turn.cost_usd,
                has_collapsible_work,
                work_expanded,
                work_step_count,
                has_diff,
                can_rewind,
                compact_top: *emitted_agent,
            });
            *emitted_agent = true;
            *status_bar_emitted = true;
        };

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
                rows.push(TimelineRow::UserBubble {
                    key: format!("user-{}-{id}", turn.seq),
                    id: id.clone(),
                    turn_seq: turn.seq,
                    can_rewind,
                    text: text.clone(),
                    attachments: attachments.clone(),
                    reply_to: reply_to.clone(),
                    timestamp_ms: turn.started_at_ms,
                    compact_top: false,
                });
                first_non_user += 1;
            } else {
                break;
            }
        }

        // 2. 已完成回合且包含可折叠过程时，在最终答案前先展示可点击展开/收起的回合状态条
        if !turn_in_progress && has_collapsible_work {
            push_status_bar(&mut rows, &mut emitted_agent_in_turn, &mut status_bar_emitted);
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
                if let Some(row) = build_work_log_row(
                    turn.seq,
                    seg_idx,
                    is_active,
                    seg_items,
                    emitted_agent_in_turn,
                ) {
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
                    rows.push(TimelineRow::UserBubble {
                        key: format!("user-{}-{id}", turn.seq),
                        id: id.clone(),
                        turn_seq: turn.seq,
                        can_rewind,
                        text: text.clone(),
                        attachments: attachments.clone(),
                        reply_to: reply_to.clone(),
                        timestamp_ms: turn.started_at_ms,
                        compact_top: false,
                    });
                    emitted_agent_in_turn = false;
                }
                TimelineItem::AssistantText {
                    id,
                    markdown,
                    finished,
                    ..
                } => {
                    let split = split_streaming_markdown(markdown, *finished);
                    let mut pushed_any = false;
                    for (bidx, blk) in split.frozen.into_iter().enumerate() {
                        let safe_tilde = escape_single_tildes(&blk);
                        let sanitized = sanitize_session_markdown(&safe_tilde);
                        let linked =
                            linkify_verified_file_paths(&sanitized, opts.verified_file_paths);
                        rows.push(TimelineRow::MarkdownBlock {
                            key: format!(
                                "{}-{}-{}-{}-{}",
                                state.id.as_str(),
                                id,
                                bidx,
                                blk.len(),
                                linked.len()
                            ),
                            content: SharedString::from(linked),
                            raw_markdown: blk,
                            copy_ix,
                            compact_top: emitted_agent_in_turn || pushed_any,
                        });
                        copy_ix += 1;
                        pushed_any = true;
                    }
                    if !split.tail.is_empty() {
                        rows.push(TimelineRow::StreamingTail {
                            key: format!("tail-{}-{id}", turn.seq),
                            content: SharedString::from(split.tail),
                            in_code_fence: split.tail_in_code_fence,
                            compact_top: emitted_agent_in_turn || pushed_any,
                        });
                        pushed_any = true;
                    }
                    if pushed_any {
                        emitted_agent_in_turn = true;
                    }
                    // 每条已完成的非空助手正文下带独立 20px 操作行
                    if *finished && !markdown.trim().is_empty() {
                        let is_latest = latest_assistant_key
                            .as_ref()
                            .is_some_and(|(s, mid)| *s == turn.seq && mid == id);
                        rows.push(TimelineRow::AssistantActions {
                            key: format!("asst-act-{}-{id}", turn.seq),
                            message_id: format!("{}-{id}", turn.seq),
                            copy_text: markdown.clone(),
                            timestamp_ms: turn.completed_at_ms.unwrap_or(turn.started_at_ms),
                            is_latest,
                        });
                    }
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
                    let is_stale = has_later_completed_turn
                        && *notice_kind != NoticeKind::ApprovalDecision
                        && !matches!(level, NoticeLevel::Info);
                    rows.push(TimelineRow::SystemNotice {
                        key: format!("notice-{}-{id}", turn.seq),
                        id: id.clone(),
                        level: *level,
                        notice_kind: *notice_kind,
                        text: text.clone(),
                        details: details.clone(),
                        action: *action,
                        record: record.clone(),
                        is_stale,
                        compact_top: emitted_agent_in_turn,
                    });
                    emitted_agent_in_turn = true;
                }
                TimelineItem::Thinking { .. }
                | TimelineItem::ToolCall { .. }
                | TimelineItem::Plan { .. } => {}
            }
            i += 1;
        }

        // 4. 若无工作过程但有 diff/费用/非正常结束，在回合尾补一条状态条
        if !turn_in_progress && !status_bar_emitted {
            push_status_bar(&mut rows, &mut emitted_agent_in_turn, &mut status_bar_emitted);
        }

        // 4.5 回合尾多文件 diff 汇总卡（Codex 用原生 unified diff，其余由编辑类工具聚合）
        if !turn_in_progress && let Some(aggregate) = aggregate_turn_diffs(turn) {
            rows.push(TimelineRow::TurnDiffSummary {
                key: format!("turn-diff-summary-{}", turn.seq),
                seq: turn.seq,
                aggregate,
                compact_top: emitted_agent_in_turn,
            });
        }

        // 5. 运行中回合在末尾放一条 ShimmerText 活动行 + 等宽计时。末尾已有进行中的工具摘要行
        //    （自带脉冲点、「正在…」与最新调用）时，普通的「运行中 Xs」/「思考中」就是在重复
        //    「正在跑」，省掉；等审批 / 提问 / 停止中 / 限流 / 连接中说的是别的事，照常显示
        // 4.8 提问挂着时在时间线里占一行「Awaiting user input」（orca 时间线里的问答占位），
        //     它已经说了「在等你」，底部的「等待回答」活动行就不再重复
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

        if turn_in_progress && !awaiting_shown {
            let elapsed_ms = now_ms.saturating_sub(turn.started_at_ms).max(0) as u64;
            let elapsed_secs = elapsed_ms / 1000;
            let (label, distinct) = active_turn_activity_label(state, turn, elapsed_secs);
            if distinct || !active_work_log_shown {
                rows.push(TimelineRow::ActivityLine {
                    key: format!("activity-{}", turn.seq),
                    label,
                    started_at_ms: turn.started_at_ms,
                    elapsed_secs,
                });
            }
        }
    }

    // §5.1：离开期间到达的新消息之前插入 NEW 分隔线
    if let Some(after_key) = opts.new_divider_after_key
        && let Some(pos) = rows.iter().position(|r| r.row_key() == after_key)
    {
        let insert_at = pos + 1;
        let has_new_content_after = rows[insert_at..]
            .iter()
            .any(|r| !matches!(r, TimelineRow::ActivityLine { .. } | TimelineRow::AssistantActions { .. }));
        if has_new_content_after {
            rows.insert(
                insert_at,
                TimelineRow::NewDivider {
                    key: "new-divider".into(),
                },
            );
        }
    }

    rows
}

/// 会话内查找（Ctrl+F）：大小写不敏感匹配所有可搜索时间线行，返回行索引升序列表。
pub(super) fn find_matching_rows(rows: &[TimelineRow], query: &str) -> Vec<usize> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    rows.iter()
        .enumerate()
        .filter_map(|(ix, row)| {
            let matched = match row {
                TimelineRow::UserBubble { text, reply_to, .. } => {
                    text.to_ascii_lowercase().contains(&q)
                        || reply_to
                            .as_ref()
                            .is_some_and(|r| r.excerpt.to_ascii_lowercase().contains(&q))
                }
                TimelineRow::MarkdownBlock { raw_markdown, .. } => {
                    raw_markdown.to_ascii_lowercase().contains(&q)
                }
                TimelineRow::StreamingTail { content, .. } => {
                    content.to_ascii_lowercase().contains(&q)
                }
                TimelineRow::WorkLog {
                    summary_sentence,
                    entries,
                    ..
                } => {
                    summary_sentence.to_ascii_lowercase().contains(&q)
                        || entries.iter().any(|e| match e {
                            WorkLogEntry::Thinking { text, .. } => {
                                text.to_ascii_lowercase().contains(&q)
                            }
                            WorkLogEntry::Tool {
                                label,
                                output_text,
                                raw_name,
                                ..
                            } => {
                                raw_name.to_ascii_lowercase().contains(&q)
                                    || label.title.to_ascii_lowercase().contains(&q)
                                    || output_text.to_ascii_lowercase().contains(&q)
                            }
                            WorkLogEntry::EditDiff { diff, .. } => {
                                diff.file_path.to_ascii_lowercase().contains(&q)
                            }
                            WorkLogEntry::TaskList { steps, .. } => steps
                                .iter()
                                .any(|s| s.label.to_ascii_lowercase().contains(&q)),
                        })
                }
                TimelineRow::SystemNotice { text, details, .. } => {
                    text.to_ascii_lowercase().contains(&q)
                        || details
                            .as_deref()
                            .is_some_and(|d| d.to_ascii_lowercase().contains(&q))
                }
                _ => false,
            };
            matched.then_some(ix)
        })
        .collect()
}

/// 运行中回合活动行的文案；第二项为 `true` 表示它说的是「正在跑」之外的事
/// （停止中 / 等审批 / 等回答 / 限流 / 连接中），末尾有进行中的工具摘要时也要显示。
fn active_turn_activity_label(
    state: &AgentThreadState,
    turn: &mt_app_core::agent_session::AgentTurn,
    elapsed_secs: u64,
) -> (String, bool) {
    if state.status == AgentRunStatus::Stopping {
        return (t("agentSession", "statusStopping").to_string(), true);
    }
    if let Some(first) = state.pending_interactions.first() {
        let label = match first {
            PendingInteraction::ToolApproval { .. } | PendingInteraction::PlanApproval { .. } => {
                t("agentSession", "waitingApproval")
            }
            PendingInteraction::UserQuestion { .. } => t("agentSession", "waitingQuestion"),
        };
        return (label.to_string(), true);
    }
    if let Some(banner) = state.rate_limit_banner.as_deref()
        && !banner.trim().is_empty()
    {
        return (banner.to_string(), true);
    }
    if state.status == AgentRunStatus::Connecting {
        return (t("agentSession", "connectingSession").to_string(), true);
    }
    if matches!(
        turn.items.last(),
        Some(TimelineItem::Thinking { finished: false, .. })
    ) {
        return (t("agentSession", "thinkingRunning").to_string(), false);
    }
    let dur = format_turn_elapsed(elapsed_secs * 1000);
    (tr!("agentSession", "turnWorkingFor", duration = dur), false)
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
                let command = label
                    .is_command
                    .then(|| label.command_detail.clone().unwrap_or_else(|| label.title.clone()));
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
        top_left: Some(px(8.0).into()),
        top_right: Some(px(8.0).into()),
        bottom_right: Some(px(8.0).into()),
        bottom_left: Some(px(8.0).into()),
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
fn centered(typo: ChatTypography, child: impl IntoElement) -> gpui::Div {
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

fn row_top_gap(ix: usize, compact_top: bool) -> gpui::Pixels {
    if ix == 0 {
        px(0.0)
    } else if compact_top {
        px(8.0)
    } else {
        px(16.0)
    }
}

fn format_local_hhmm(ts_ms: i64) -> Option<String> {
    if ts_ms <= 0 {
        return None;
    }
    use chrono::TimeZone as _;
    let dt = chrono::Local.timestamp_millis_opt(ts_ms).single()?;
    Some(dt.format("%H:%M").to_string())
}

/// 渲染单行扁平时间线条目（适配 `MessageScroller` 回调签名）。
/// `search_match`：`Some(true)` = 当前查找命中项（橙 60%），`Some(false)` = 其他匹配项（黄 50%）。
#[allow(clippy::too_many_arguments)]
pub(super) fn render_row(
    row: &TimelineRow,
    ix: usize,
    cwd: &Path,
    tokens: ChatTokens,
    typo: ChatTypography,
    expanded: &HashSet<String>,
    copied_msg_id: Option<&str>,
    search_match: Option<bool>,
    code_feedback: &Entity<SessionCodeFeedback>,
    diff_cache: &HashMap<String, (Entity<DiffState>, usize)>,
    text_style: &TextViewStyle,
    wrapped_text_style: &TextViewStyle,
    view: Entity<AgentSessionView>,
    cx: &App,
) -> AnyElement {
    let rendered = match row {
        TimelineRow::HistoryLoader { loading, error, .. } => {
            let view_click = view.clone();
            return centered(
                typo,
                div()
                    .w_full()
                    .pb(px(12.0))
                    .flex()
                    .justify_center()
                    .child(if let Some(err) = error {
                        div()
                            .id("agent-history-loader-retry")
                            .px(px(12.0))
                            .py(px(5.0))
                            .rounded(px(8.0))
                            .bg(tokens.card_bg)
                            .border_1()
                            .border_color(ui::with_alpha(tokens.error, 0.45))
                            .cursor_pointer()
                            .hover(move |s| s.bg(tokens.hover_bg))
                            .text_size(typo.xxs_size())
                            .text_color(tokens.error)
                            .child(format!(
                                "{} ({}) · {}",
                                t("agentSession", "loadOlderFailed"),
                                err,
                                t("agentSession", "retryTurn")
                            ))
                            .on_click(move |_, _window, cx| {
                                view_click.update(cx, |this, cx| this.trigger_load_older_turns(cx));
                            })
                            .into_any_element()
                    } else if *loading {
                        div()
                            .px(px(12.0))
                            .py(px(4.0))
                            .text_size(typo.xxs_size())
                            .text_color(tokens.text_muted)
                            .child(ShimmerText::new(t("agentSession", "loadingOlderMessages")))
                            .into_any_element()
                    } else {
                        div()
                            .id("agent-history-loader-btn")
                            .px(px(12.0))
                            .py(px(4.0))
                            .rounded(px(8.0))
                            .bg(tokens.pill_bg)
                            .border_1()
                            .border_color(tokens.border_soft)
                            .cursor_pointer()
                            .hover(move |s| s.bg(tokens.hover_bg).text_color(tokens.text_strong))
                            .text_size(typo.xxs_size())
                            .text_color(tokens.text_muted)
                            .child(t("agentSession", "loadOlderMessages"))
                            .on_click(move |_, _window, cx| {
                                view_click.update(cx, |this, cx| this.trigger_load_older_turns(cx));
                            })
                            .into_any_element()
                    }),
            )
            .into_any_element();
        }

        TimelineRow::NewDivider { .. } => {
            return centered(
                typo,
                div()
                    .w_full()
                    .py(px(8.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(div().flex_1().h(px(1.0)).bg(ui::with_alpha(tokens.accent, 0.45)))
                    .child(
                        div()
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(tokens.accent_subtle)
                            .text_size(px(10.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(tokens.accent)
                            .child(t("agentSession", "newMessagesDivider")),
                    )
                    .child(div().flex_1().h(px(1.0)).bg(ui::with_alpha(tokens.accent, 0.45))),
            )
            .into_any_element();
        }

        TimelineRow::UserBubble {
            id,
            turn_seq,
            can_rewind,
            text,
            attachments,
            reply_to,
            timestamp_ms,
            compact_top,
            ..
        } => {
            let expand_key = format!("user-full:{id}");
            let collapsible = should_collapse_user_message(text);
            let is_expanded = !collapsible || expanded.contains(&expand_key);
            let copy_id = format!("user:{id}");
            let is_copied = copied_msg_id == Some(copy_id.as_str());
            let copy_text = text.clone();
            let reply_text = text.clone();
            let menu_text = text.clone();
            let seq_val = *turn_seq;
            let has_cp = *can_rewind;
            let group_name = SharedString::from(format!("user-row-grp-{id}-{ix}"));
            let time_str = format_local_hhmm(*timestamp_ms);

            let quote_header = reply_to.as_ref().and_then(|q| {
                let first_line: String = q
                    .excerpt
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("")
                    .trim()
                    .chars()
                    .take(96)
                    .collect();
                if first_line.is_empty() {
                    return None;
                }
                Some(
                    div()
                        .w_full()
                        .pl(px(8.0))
                        .pr(px(6.0))
                        .py(px(3.0))
                        .rounded_r(px(5.0))
                        .bg(tokens.pill_bg)
                        .border_l_2()
                        .border_color(tokens.accent)
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .text_size(typo.xxs_size())
                        .text_color(tokens.text_muted)
                        .child(icon(ICON_REPLY, 10.0, tokens.accent))
                        .child(div().flex_1().min_w_0().truncate().child(first_line)),
                )
            });

            let text_body = div()
                .relative()
                .w_full()
                .when(!is_expanded, |el| {
                    el.max_h(px(USER_MESSAGE_COLLAPSED_HEIGHT_PX))
                        .overflow_hidden()
                })
                .child(
                    div()
                        .text_size(typo.body_size())
                        .line_height(typo.body_line_height())
                        .text_color(tokens.text_body)
                        .child(text.clone()),
                )
                .when(!is_expanded, |el| {
                    el.child(
                        div()
                            .absolute()
                            .left_0()
                            .right_0()
                            .bottom_0()
                            .h(px(44.0))
                            .bg(linear_gradient(
                                180.0,
                                linear_color_stop(tokens.user_bubble_fade.opacity(0.0), 0.0),
                                linear_color_stop(tokens.user_bubble_fade, 1.0),
                            )),
                    )
                });

            let bubble = Bubble::new()
                .alignment(MessageAlignment::End)
                .with_variant(BubbleVariant::Outline)
                .content(
                    BubbleContent::new()
                        .px(px(14.0))
                        .py(px(10.0))
                        .rounded(px(12.0))
                        .bg(tokens.user_bubble_bg)
                        .border_1()
                        .border_color(tokens.user_bubble_border)
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .children(quote_header)
                        .when(!attachments.is_empty(), |el| {
                            el.child(render_user_attachments(attachments, tokens, typo))
                        })
                        .when(!text.is_empty(), |el| el.child(text_body))
                        .when(collapsible, |el| {
                            let toggle_k = expand_key.clone();
                            let view = view.clone();
                            el.child(
                                div()
                                    .id(SharedString::from(format!("user-toggle-{id}-{ix}")))
                                    .self_start()
                                    .pt(px(2.0))
                                    .text_size(typo.xxs_size())
                                    .text_color(tokens.link)
                                    .cursor_pointer()
                                    .hover(|s| s.underline())
                                    .child(if is_expanded {
                                        t("agentSession", "collapseMessage")
                                    } else {
                                        t("agentSession", "expandMessage")
                                    })
                                    .on_click(move |_, _window, cx| {
                                        view.update(cx, |this, cx| {
                                            this.toggle_expanded(&toggle_k, cx);
                                        });
                                    }),
                            )
                        }),
                );

            // 悬停 meta 槽位（固定 20px 预留于气泡下，不引起布局抖动）
            let meta_bar = div()
                .h(px(20.0))
                .pt(px(2.0))
                .flex()
                .items_center()
                .justify_end()
                .gap(px(6.0))
                .opacity(if is_copied { 1.0 } else { 0.0 })
                .group_hover(group_name.clone(), |s| s.opacity(1.0))
                .when(!copy_text.is_empty(), |el| {
                    let view_copy = view.clone();
                    let cid = copy_id.clone();
                    let ctext = copy_text.clone();
                    el.child(
                        meta_icon_btn(
                            format!("copy-user-{id}-{ix}"),
                            if is_copied { ICON_CHECK } else { ICON_COPY },
                            if is_copied {
                                t("agentSession", "copied")
                            } else {
                                t("agentSession", "copyMessage")
                            },
                            if is_copied {
                                tokens.success
                            } else {
                                tokens.text_muted
                            },
                            tokens,
                            typo,
                        )
                        .on_click(move |_, _window, cx| {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(ctext.clone()));
                            view_copy.update(cx, |this, cx| {
                                this.mark_message_copied(cid.clone(), cx);
                            });
                        }),
                    )
                })
                .when(!reply_text.is_empty(), |el| {
                    let view_reply = view.clone();
                    el.child(
                        meta_icon_btn(
                            format!("reply-user-{id}-{ix}"),
                            ICON_REPLY,
                            t("agentSession", "replyMessage"),
                            tokens.text_muted,
                            tokens,
                            typo,
                        )
                        .on_click(move |_, window, cx| {
                            view_reply.update(cx, |this, cx| {
                                this.start_reply_quote("user".into(), reply_text.clone(), window, cx);
                            });
                        }),
                    )
                })
                .child({
                    let view_rw = view.clone();
                    meta_icon_btn(
                        format!("rewind-user-{id}-{ix}"),
                        ICON_REWIND,
                        t("agentSession", "rewindToHere"),
                        tokens.text_muted,
                        tokens,
                        typo,
                    )
                    .on_click(move |_, _window, cx| {
                        view_rw.update(cx, |this, cx| {
                            this.open_rewind_here_dialog(seq_val, has_cp, cx);
                        });
                    })
                })
                .when_some(time_str, |el, ts| {
                    el.child(
                        ui::mono(div())
                            .text_size(typo.xxs_size())
                            .text_color(tokens.text_subtle)
                            .child(ts),
                    )
                });

            let view_menu = view.clone();
            let cwd_menu = cwd.to_path_buf();
            centered(
                typo,
                wrap_search_highlight(
                    div()
                        .id(SharedString::from(format!("user-row-{id}-{ix}")))
                        .group(group_name)
                        .w_full()
                        .pt(row_top_gap(ix, *compact_top))
                        .flex()
                        .flex_col()
                        .items_end()
                        .on_mouse_down(
                            MouseButton::Right,
                            move |ev: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                show_message_context_menu(
                                    ev.position,
                                    "user",
                                    &menu_text,
                                    &cwd_menu,
                                    Some((seq_val, has_cp)),
                                    view_menu.clone(),
                                    window,
                                    cx,
                                );
                            },
                        )
                        .child(bubble)
                        .child(meta_bar),
                    search_match,
                    tokens,
                ),
            )
            .into_any_element()
        }

        TimelineRow::TurnStatusBar {
            seq,
            status,
            duration_ms,
            cost_usd,
            has_collapsible_work,
            work_expanded,
            work_step_count,
            has_diff,
            can_rewind,
            can_continue,
            compact_top,
            ..
        } => {
            let seq_val = *seq;
            let dur = duration_ms
                .map(format_turn_elapsed)
                .unwrap_or_else(|| "0s".to_string());
            let (status_label, status_color) = match status {
                TurnStatus::Completed => (
                    tr!("agentSession", "turnWorkedFor", duration = dur),
                    tokens.text_muted,
                ),
                TurnStatus::Interrupted => (
                    tr!("agentSession", "turnInterruptedAfter", duration = dur),
                    tokens.warning,
                ),
                TurnStatus::Failed => (
                    tr!("agentSession", "turnFailedAfter", duration = dur),
                    tokens.error,
                ),
                TurnStatus::InProgress => (
                    tr!("agentSession", "turnWorkingFor", duration = dur),
                    ui::color_ai_working(),
                ),
            };

            let left_trigger = div()
                .id(SharedString::from(format!("turn-status-btn-{seq_val}-{ix}")))
                .px(px(6.0))
                .py(px(3.0))
                .rounded(px(6.0))
                .when(*has_collapsible_work, |el| {
                    let view = view.clone();
                    el.cursor_pointer()
                        .hover(move |s| s.bg(tokens.hover_bg))
                        .on_click(move |_, _window, cx| {
                            view.update(cx, |this, cx| this.toggle_turn_work(seq_val, cx));
                        })
                })
                .flex()
                .items_center()
                .gap(px(6.0))
                .when(*has_collapsible_work, |el| {
                    el.child(icon(
                        if *work_expanded {
                            ICON_CHEVRON_DOWN
                        } else {
                            ICON_CHEVRON_RIGHT
                        },
                        11.5,
                        tokens.text_muted,
                    ))
                })
                .child(
                    ui::mono(div())
                        .text_size(typo.xs_size())
                        .text_color(status_color)
                        .child(status_label),
                )
                .when(*work_step_count > 0, |el| {
                    el.child(
                        div()
                            .text_size(typo.xxs_size())
                            .text_color(tokens.text_subtle)
                            .child(format!(
                                "· {}",
                                tr!("agentSession", "workLogSteps", count = *work_step_count)
                            )),
                    )
                })
                .when_some(*cost_usd, |el, c| {
                    el.child(
                        ui::mono(div())
                            .text_size(typo.xxs_size())
                            .text_color(tokens.text_subtle)
                            .child(format!("· ${c:.4}")),
                    )
                });
            // orca `NativeChatInterruptedContinue`：被停下的回合带 xs「▶ Continue」，悬停解释
            let continue_btn = can_continue.then(|| {
                let view = view.clone();
                div()
                    .id(SharedString::from(format!("turn-continue-btn-{seq_val}-{ix}")))
                    .flex_none()
                    .h(px(24.0))
                    .px(px(8.0))
                    .rounded(px(6.0))
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .cursor_pointer()
                    .text_size(typo.xs_size())
                    .text_color(tokens.text_muted)
                    .hover(move |s| s.bg(tokens.hover_bg).text_color(tokens.text_body))
                    .tip(t("agentSession", "interruptedContinueTip"))
                    .child(icon(ICON_PLAY, 12.0, tokens.text_muted))
                    .child(t("agentSession", "interruptedContinue"))
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        view.update(cx, |this, cx| {
                            this.trigger_notice_action(NoticeAction::Continue, window, cx);
                        });
                    })
            });

            centered(
                typo,
                div()
                    .w_full()
                    .pt(row_top_gap(ix, *compact_top))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(left_trigger)
                            .children(continue_btn),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .when(*has_diff, |el| {
                                let view = view.clone();
                                el.child(
                                    footer_ghost_btn(
                                        format!("turn-diff-btn-{seq_val}-{ix}"),
                                        ICON_DIFF,
                                        t("agentSession", "viewTurnDiff"),
                                        tokens,
                                        typo,
                                    )
                                    .on_click(move |_, _window, cx| {
                                        view.update(cx, |this, cx| {
                                            this.toggle_turn_diff_preview(seq_val, cx);
                                        });
                                    }),
                                )
                            })
                            .when(*can_rewind, |el| {
                                let view = view.clone();
                                el.child(
                                    footer_ghost_btn(
                                        format!("turn-rewind-btn-{seq_val}-{ix}"),
                                        ICON_REWIND,
                                        t("agentSession", "rewindTurn"),
                                        tokens,
                                        typo,
                                    )
                                    .on_click(move |_, window, cx| {
                                        view.update(cx, |this, cx| {
                                            this.confirm_rewind_turn(seq_val, window, cx);
                                        });
                                    }),
                                )
                            }),
                    ),
            )
            .into_any_element()
        }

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
            view,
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
            text_style,
            view,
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
            if !crate::store::AppStore::global(cx).read(cx).chat_show_turn_diffs() =>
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

        TimelineRow::MarkdownBlock {
            key,
            content,
            raw_markdown,
            copy_ix,
            compact_top,
        } => {
            let wrap = code_feedback.read(cx).any_wrapped_in_scope(*copy_ix);
            let style = if wrap {
                wrapped_text_style.clone()
            } else {
                text_style.clone()
            };
            let menu_text = raw_markdown.clone();
            let view_menu = view.clone();
            let cwd_menu = cwd.to_path_buf();
            centered(
                typo,
                wrap_search_highlight(
                    div()
                        .w_full()
                        .pt(row_top_gap(ix, *compact_top))
                        .text_size(typo.body_size())
                        .line_height(typo.body_line_height())
                        .text_color(tokens.text_body)
                        .on_mouse_down(
                            MouseButton::Right,
                            move |ev: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                show_message_context_menu(
                                    ev.position,
                                    "assistant",
                                    &menu_text,
                                    &cwd_menu,
                                    None,
                                    view_menu.clone(),
                                    window,
                                    cx,
                                );
                            },
                        )
                        .child(
                            TextView::markdown(SharedString::from(key.clone()), content.clone())
                                .style(style)
                                .selectable(true)
                                .code_block_actions(session_code_block_actions(
                                    code_feedback,
                                    *copy_ix,
                                    tokens,
                                ))
                                .on_link_click(|href, _ev, window, cx| {
                                    if let Some(local_path) = decode_mt_file_link(href.as_ref()) {
                                        let store = crate::store::AppStore::global(cx);
                                        crate::workbench_area::open_active_file(
                                            store,
                                            PathBuf::from(local_path),
                                            None,
                                            window,
                                            cx,
                                        );
                                    } else if href.starts_with("http://")
                                        || href.starts_with("https://")
                                    {
                                        cx.open_url(href.as_ref());
                                    }
                                }),
                        ),
                    search_match,
                    tokens,
                ),
            )
            .into_any_element()
        }

        TimelineRow::StreamingTail {
            key,
            content,
            in_code_fence,
            compact_top,
        } => {
            // §5.2：仅流式尾段做 300ms 透明度淡入动画，已冻结块保持静态零抖动
            let anim_id = SharedString::from(format!("stream-tail-fade-{key}-{}", content.len() / 24));
            centered(
                typo,
                wrap_search_highlight(
                    div()
                        .w_full()
                        .pt(row_top_gap(ix, *compact_top))
                        .child(
                            div()
                                .w_full()
                                .when(*in_code_fence, |el| {
                                    ui::mono(el)
                                        .p(px(10.0))
                                        .rounded(px(8.0))
                                        .bg(tokens.code_bg)
                                        .border_1()
                                        .border_color(tokens.code_border)
                                        .text_size(typo.code_size())
                                        .line_height(relative(1.54))
                                })
                                .when(!*in_code_fence, |el| {
                                    el.text_size(typo.body_size())
                                        .line_height(typo.body_line_height())
                                })
                                .text_color(tokens.text_body)
                                .child(content.clone())
                                .with_animation(
                                    anim_id,
                                    Animation::new(Duration::from_millis(300)),
                                    |el, delta| el.opacity(0.45 + 0.55 * delta),
                                ),
                        ),
                    search_match,
                    tokens,
                ),
            )
            .into_any_element()
        }

        TimelineRow::AssistantActions {
            message_id,
            copy_text,
            timestamp_ms,
            is_latest,
            ..
        } => {
            let copy_id = format!("asst:{message_id}");
            let is_copied = copied_msg_id == Some(copy_id.as_str());
            let ctext = copy_text.clone();
            let rtext = copy_text.clone();
            let time_str = format_local_hhmm(*timestamp_ms);
            let group_name = SharedString::from(format!("asst-act-grp-{message_id}-{ix}"));
            let base_opacity = if *is_latest || is_copied { 0.88 } else { 0.32 };

            centered(
                typo,
                div()
                    .id(SharedString::from(format!("asst-act-row-{message_id}-{ix}")))
                    .group(group_name.clone())
                    .w_full()
                    .h(px(22.0))
                    .pt(px(2.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .opacity(base_opacity)
                    .group_hover(group_name, |s| s.opacity(1.0))
                    .child({
                        let view_copy = view.clone();
                        let cid = copy_id.clone();
                        meta_icon_btn(
                            format!("copy-asst-{message_id}-{ix}"),
                            if is_copied { ICON_CHECK } else { ICON_COPY },
                            if is_copied {
                                t("agentSession", "copied")
                            } else {
                                t("agentSession", "copyMessage")
                            },
                            if is_copied {
                                tokens.success
                            } else {
                                tokens.text_muted
                            },
                            tokens,
                            typo,
                        )
                        .on_click(move |_, _window, cx| {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(ctext.clone()));
                            view_copy.update(cx, |this, cx| {
                                this.mark_message_copied(cid.clone(), cx);
                            });
                        })
                    })
                    .child({
                        let view_reply = view.clone();
                        meta_icon_btn(
                            format!("reply-asst-{message_id}-{ix}"),
                            ICON_REPLY,
                            t("agentSession", "replyMessage"),
                            tokens.text_muted,
                            tokens,
                            typo,
                        )
                        .on_click(move |_, window, cx| {
                            view_reply.update(cx, |this, cx| {
                                this.start_reply_quote("assistant".into(), rtext.clone(), window, cx);
                            });
                        })
                    })
                    .when_some(time_str, |el, ts| {
                        el.child(
                            ui::mono(div())
                                .text_size(typo.xxs_size())
                                .text_color(tokens.text_subtle)
                                .child(ts),
                        )
                    }),
            )
            .into_any_element()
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
                    div()
                        .w_full()
                        .pt(row_top_gap(ix, *compact_top))
                        .child(render_interaction_record(
                            key,
                            record,
                            expanded,
                            tokens,
                            typo,
                            text_style,
                            view.clone(),
                        )),
                )
                .into_any_element();
            }
            // 旧版本留下的审批决策微行（无结构化记录）：一行紧凑文本
            if *notice_kind == NoticeKind::ApprovalDecision {
                let is_denied = text.starts_with("Denied") || text.starts_with("Cancelled") || text.starts_with("已拒绝") || text.starts_with("已取消");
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

            let (stripe, fg) = match level {
                NoticeLevel::Info => (tokens.border_card, tokens.text_muted),
                NoticeLevel::Warning => (tokens.warning, tokens.warning),
                NoticeLevel::Error => (tokens.error, tokens.error),
                NoticeLevel::AuthRequired => (tokens.attention, tokens.attention),
            };
            // 额度用尽不挂「重新登录」（旧库里存过这种错配，按 orca 口径纠正为「继续」）
            let effective_action = if *is_stale {
                None
            } else {
                mt_app_core::agent_session::effective_notice_action(*notice_kind, *level, *action)
            };
            let details_key = format!("notice-details:{id}");
            let details_open = expanded.contains(&details_key);
            let has_details = details.as_deref().is_some_and(|d| !d.trim().is_empty());

            centered(
                typo,
                div()
                    .w_full()
                    .pt(row_top_gap(ix, *compact_top))
                    .when(*is_stale, |el| el.opacity(0.55))
                    .child(
                        div()
                            .w_full()
                            .px(px(12.0))
                            .py(px(8.0))
                            .rounded(px(8.0))
                            .bg(tokens.card_bg)
                            .border_1()
                            .border_color(tokens.border_soft)
                            .border_l_2()
                            .border_color(stripe)
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(10.0))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .items_start()
                                            .gap(px(7.0))
                                            .text_size(typo.xs_size())
                                            .text_color(fg)
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .pt(px(2.0))
                                                    .child(icon(ICON_ALERT, 13.0, fg)),
                                            )
                                            .child(div().flex_1().min_w_0().child(text.clone())),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .when(has_details, |el| {
                                                let dkey = details_key.clone();
                                                let view_d = view.clone();
                                                el.child(
                                                    div()
                                                        .id(SharedString::from(format!(
                                                            "notice-det-btn-{id}-{ix}"
                                                        )))
                                                        .px(px(6.0))
                                                        .py(px(3.0))
                                                        .rounded(px(5.0))
                                                        .cursor_pointer()
                                                        .hover(move |s| s.bg(tokens.hover_bg))
                                                        .text_size(typo.xxs_size())
                                                        .text_color(tokens.text_muted)
                                                        .child(if details_open {
                                                            t("agentSession", "approvalHideDetails")
                                                        } else {
                                                            t("agentSession", "noticeDetails")
                                                        })
                                                        .on_click(move |_, _window, cx| {
                                                            view_d.update(cx, |this, cx| {
                                                                this.toggle_expanded(&dkey, cx);
                                                            });
                                                        }),
                                                )
                                            })
                                            .when_some(effective_action, |el, act| {
                                                let label = match act {
                                                    NoticeAction::SignIn => {
                                                        t("agentSession", "relogin")
                                                    }
                                                    NoticeAction::Retry => {
                                                        t("agentSession", "retryTurn")
                                                    }
                                                    NoticeAction::UpdateCli => {
                                                        t("agentSession", "updateCli")
                                                    }
                                                    NoticeAction::Continue => {
                                                        t("agentSession", "continueRun")
                                                    }
                                                };
                                                let view_a = view.clone();
                                                el.child(
                                                    div()
                                                        .id(SharedString::from(format!(
                                                            "notice-act-{id}-{ix}"
                                                        )))
                                                        .px(px(10.0))
                                                        .py(px(4.0))
                                                        .rounded(px(6.0))
                                                        .bg(tokens.accent)
                                                        .text_size(typo.xxs_size())
                                                        .text_color(tokens.primary_fg)
                                                        .cursor_pointer()
                                                        .hover(|s| s.opacity(0.9))
                                                        .child(label)
                                                        .on_click(move |_, window, cx| {
                                                            view_a.update(cx, |this, cx| {
                                                                this.trigger_notice_action(
                                                                    act, window, cx,
                                                                );
                                                            });
                                                        }),
                                                )
                                            }),
                                    ),
                            )
                            .when(details_open && has_details, |el| {
                                let raw = details.as_deref().unwrap_or_default();
                                el.child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "notice-det-box-{id}-{ix}"
                                        )))
                                        .max_h(px(200.0))
                                        .overflow_y_scroll()
                                        .p(px(8.0))
                                        .rounded(px(6.0))
                                        .bg(tokens.code_bg)
                                        .border_1()
                                        .border_color(tokens.code_border)
                                        .child(
                                            ui::mono(div())
                                                .text_size(typo.xxs_size())
                                                .line_height(relative(1.45))
                                                .text_color(tokens.text_muted)
                                                .child(truncate_display(raw, 4000)),
                                        ),
                                )
                            }),
                    ),
            )
            .into_any_element()
        }

        TimelineRow::ActivityLine {
            key,
            label,
            ..
        } => centered(
            typo,
            div()
                .w_full()
                .pt(row_top_gap(ix, true))
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(StatusDot::new(StatusKind::AiWorking).size(px(7.5)))
                .child(
                    ShimmerText::new(label.clone())
                        .id(SharedString::from(format!("shimmer-{key}")))
                        .text_size(typo.xs_size())
                        .text_color(tokens.text_muted),
                ),
        )
        .into_any_element(),
    };
    rendered
}

/// 为命中会话内查找的行包一层柔和的高亮底色与左指示边（§4.1：当前项橙 60%，其他黄 50%）。
fn wrap_search_highlight(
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
                .border_l_2()
                .border_color(color)
                .pl(px(6.0))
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
            let fence = if trimmed.starts_with("```") { "```" } else { "~~~" };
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

/// §5.2 时间线右键菜单（orca `NativeChatContextMenuTargetItems` + 面板段）：
/// Add to chat / 复制路径 / 复制代码 / 复制消息 / 回复 / 回到此处，分隔线后接面板级菜单项
/// （在聊天中查找 / 复制上下文 / 复制会话 ID / 关闭标签页，见 `AgentSessionView::pane_menu_entries`）。
#[allow(clippy::too_many_arguments)]
fn show_message_context_menu(
    pos: gpui::Point<gpui::Pixels>,
    author: &'static str,
    raw_text: &str,
    cwd: &Path,
    rewind_info: Option<(u64, bool)>,
    view: Entity<AgentSessionView>,
    window: &mut Window,
    cx: &mut App,
) {
    let mut entries: Vec<MenuEntry> = Vec::new();
    let trimmed = raw_text.trim().to_string();

    // 1. Add to chat（优先采纳剪贴板中用户刚复制的非空文本若包含于本消息，否则引用本消息摘录追加 `> `）
    if !trimmed.is_empty() {
        let clip_excerpt = cx
            .read_from_clipboard()
            .and_then(|it| it.text())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && s.len() <= 2000 && trimmed.contains(s.as_str()));
        let snippet = clip_excerpt.unwrap_or_else(|| {
            trimmed
                .lines()
                .take(4)
                .collect::<Vec<_>>()
                .join("\n")
        });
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
                .icon(|_, _| menu_icon(ICON_COPY))
                .on_click(move |_window, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy_path.clone()));
                }),
        ));
    }

    // 3. 复制代码（若消息内含围栏代码块）
    if let Some(code_body) = extract_first_fenced_code(raw_text) {
        entries.push(MenuEntry::Item(
            MenuItem::new(t("agentSession", "copyCode"))
                .icon(|_, _| menu_icon(ICON_COPY))
                .on_click(move |_window, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(code_body.clone()));
                }),
        ));
    }

    // 4. 复制消息
    if !trimmed.is_empty() {
        let copy_all = trimmed.clone();
        entries.push(MenuEntry::Item(
            MenuItem::new(t("agentSession", "copyMessage"))
                .icon(|_, _| menu_icon(ICON_COPY))
                .on_click(move |_window, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy_all.clone()));
                }),
        ));

        // 5. 回复（带结构化 ReplyQuote 写入回复条）
        let view_reply = view.clone();
        let reply_excerpt = trimmed.clone();
        entries.push(MenuEntry::Item(
            MenuItem::new(t("agentSession", "replyMessage"))
                .icon(|_, _| menu_icon(ICON_REPLY))
                .on_click(move |window, cx| {
                    view_reply.update(cx, |this, cx| {
                        this.start_reply_quote(author.into(), reply_excerpt.clone(), window, cx);
                    });
                }),
        ));
    }

    // 6. 回到此处（用户气泡专属，弹出 Rewind to here? 确认浮层）
    if let Some((turn_seq, has_checkpoint)) = rewind_info {
        let view_rw = view.clone();
        entries.push(MenuEntry::Item(
            MenuItem::new(t("agentSession", "rewindToHere"))
                .icon(|_, _| menu_icon(ICON_REWIND))
                .on_click(move |_window, cx| {
                    view_rw.update(cx, |this, cx| {
                        this.open_rewind_here_dialog(turn_seq, has_checkpoint, cx);
                    });
                }),
        ));
    }

    // 7. 面板段（查找 / 复制上下文 / 复制会话 ID / 关闭标签页）
    if !entries.is_empty() {
        entries.push(MenuEntry::Separator);
    }
    entries.extend(AgentSessionView::pane_menu_entries(&view, cx));

    menu::show_with(pos, entries, pane_menu_options(), window, cx);
}

fn render_user_attachments(
    attachments: &[MessageAttachment],
    tokens: ChatTokens,
    typo: ChatTypography,
) -> AnyElement {
    div()
        .flex()
        .flex_wrap()
        .gap(px(5.0))
        .children(attachments.iter().map(|att| match att {
            MessageAttachment::LocalImage { name, path } => {
                let label = if name.is_empty() { path } else { name };
                let path_buf = PathBuf::from(path);
                if path_buf.is_file() {
                    div()
                        .rounded(px(8.0))
                        .overflow_hidden()
                        .border_1()
                        .border_color(tokens.border_soft)
                        .bg(tokens.pill_bg)
                        .flex()
                        .flex_col()
                        .child(
                            img(path_buf)
                                .h(px(84.0))
                                .max_w(px(160.0))
                                .object_fit(ObjectFit::Cover),
                        )
                        .into_any_element()
                } else {
                    div()
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded(px(6.0))
                        .bg(tokens.pill_bg)
                        .border_1()
                        .border_color(tokens.border_soft)
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .text_size(typo.xxs_size())
                        .text_color(tokens.text_muted)
                        .child(icon(ICON_IMAGE, 12.0, tokens.text_muted))
                        .child(label.to_string())
                        .into_any_element()
                }
            }
            MessageAttachment::FileMention { display, path } => {
                let label = if display.is_empty() { path } else { display };
                div()
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded(px(6.0))
                    .bg(tokens.pill_bg)
                    .border_1()
                    .border_color(tokens.border_soft)
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .text_size(typo.xxs_size())
                    .text_color(tokens.text_muted)
                    .child(icon(ICON_FILE, 12.0, tokens.accent))
                    .child(format!("@{label}"))
                    .into_any_element()
            }
        }))
        .into_any_element()
}

fn meta_icon_btn(
    id: String,
    shapes: &'static [mt_ui::icons::Shape],
    label: &'static str,
    fg: gpui::Hsla,
    tokens: ChatTokens,
    typo: ChatTypography,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(SharedString::from(id))
        .px(px(5.0))
        .py(px(1.5))
        .rounded(px(5.0))
        .flex()
        .items_center()
        .gap(px(3.5))
        .text_size(typo.xxs_size())
        .text_color(fg)
        .cursor_pointer()
        .hover(move |s| s.bg(tokens.hover_bg).text_color(tokens.text_strong))
        .child(icon(shapes, 11.5, fg))
        .child(label)
}

/// 展开 / 收起的 `›`：展开时 150ms 转到朝下（orca `transition-transform rotate-90`），收起直接复位。
fn disclosure_chevron(anim_key: &str, open: bool, size: f32, color: gpui::Hsla) -> AnyElement {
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

/// orca `animate-pulse`：2s 一个周期，透明度在 1 与 0.5 之间起伏。
fn pulse<E: IntoElement + gpui::Styled + 'static>(el: E, anim_key: String) -> AnyElement {
    el.with_animation(
        SharedString::from(anim_key),
        Animation::new(Duration::from_millis(2000)).repeat(),
        |el, delta| {
            let wave = (delta * std::f32::consts::TAU).cos();
            el.opacity(0.75 + 0.25 * wave)
        },
    )
    .into_any_element()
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
    let color = if active { tokens.text_strong } else { base_color };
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
        .child(
            div()
                .flex_none()
                .pt(px(2.0))
                .child(icon(task_status_icon(status), 14.0, icon_color)),
        )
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
            col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .py(px(4.0))
                    .children(changes.iter().map(|change| {
                        render_task_row(
                            change.status,
                            plan_delta_text(change),
                            true,
                            faint,
                            tokens,
                        )
                    })),
            )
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
fn render_viewed_images(
    key: &str,
    paths: &[String],
    cwd: &Path,
    tokens: ChatTokens,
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
                .tip(raw.clone())
                .child(img(abs).w_full().h_full().object_fit(ObjectFit::Cover))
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
    view: Entity<AgentSessionView>,
) -> AnyElement {
    let faint = tokens.text_subtle;
    let members = |view: Entity<AgentSessionView>| {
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
                    view.clone(),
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
                .children(members(view)),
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
            sentence.flex_none().max_w(relative(0.72)).text_color(tokens.text_body),
            format!("run-pulse-{key}"),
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
                el.child(render_viewed_images(key, viewed_images, cwd, tokens))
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
                        .children(members(view.clone())),
                )
            }),
    )
    .into_any_element()
}

/// 子代理行（orca `NativeChatSubagentRun`）：单个是一条事件行（Bot 14 + 右下角运行中转圈 / 失败红 ✕
/// 徽标 + 名称），多个是汇总行「Kicked off 3 subagents · 2 working +1 failed · 12s · 34k tokens」，
/// 默认收起，展开逐个列出。打开子代理 sheet 属 B6，这里不放「Open」按钮。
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
    text_style: &TextViewStyle,
    view: Entity<AgentSessionView>,
) -> AnyElement {
    let faint = tokens.text_subtle;
    if let [single] = subagents {
        return centered(
            typo,
            div()
                .w_full()
                .pt(row_top_gap(ix, compact_top))
                .child(render_subagent_event_row(
                    single, now_ms, ix, tokens, typo, expanded, text_style, view,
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
    parts.push(subagent_state_text(verdict_state, verdict_count, header.total));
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
                    .text_size(typo.body_size())
                    .text_color(faint)
                    .child(subagent_icon_with_badge(
                        &format!("grp-{key}"),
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
                                text_style,
                                view.clone(),
                            )
                        })),
                )
            }),
    )
    .into_any_element()
}

/// Bot 14px + 右下角徽标：运行中转圈、失败红 ✕。
fn subagent_icon_with_badge(
    anim_key: &str,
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
                    .child(
                        icon(ICON_LOADER, 8.0, faint).with_animation(
                            SharedString::from(format!("sub-spin-{anim_key}")),
                            Animation::new(Duration::from_millis(1000)).repeat(),
                            |el, delta| el.rotation(delta),
                        ),
                    ),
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
    text_style: &TextViewStyle,
    view: Entity<AgentSessionView>,
) -> AnyElement {
    let faint = tokens.text_subtle;
    let sub_key = format!("sub:{}", sub.id);
    let is_open = expanded.contains(&sub_key);
    let toggle_key = sub_key.clone();
    let working = matches!(sub.status, ToolStatus::Running | ToolStatus::WaitingApproval);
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
                .text_size(typo.body_size())
                .child(subagent_icon_with_badge(&sub.id, working, failed, tokens))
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
                    .child(
                        TextView::markdown(
                            SharedString::from(format!("sub-result-{}", sub.id)),
                            SharedString::from(truncate_display(&sub.output_preview, 4000)),
                        )
                        .style(text_style.clone())
                        .selectable(true),
                    )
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
    view: Entity<AgentSessionView>,
) -> AnyElement {
    let entry_id = entry.id().to_string();
    let is_detail_open = expanded.contains(&entry_id);
    let faint = tokens.text_subtle;

    match entry {
        WorkLogEntry::Thinking {
            text,
            estimated_tokens,
            duration_ms,
            finished,
            ..
        } => {
            let toggle_id = entry_id.clone();
            let has_text = !text.trim().is_empty();
            let title_el: AnyElement = if !*finished {
                ShimmerText::new(t("agentSession", "thinkingRunning"))
                    .id(SharedString::from(format!("think-shimmer-{entry_id}-{row_ix}")))
                    .text_size(typo.body_size())
                    .text_color(faint)
                    .into_any_element()
            } else {
                let mut label = if let Some(ms) = duration_ms.filter(|&d| d > 0) {
                    let dur = format_turn_elapsed(ms);
                    tr!("agentSession", "thinkingFor", duration = dur)
                } else {
                    t("agentSession", "thinkingDone").to_string()
                };
                if let Some(tok) = estimated_tokens.filter(|&n| n > 0) {
                    label.push_str(&format!(" · ~{tok} tok"));
                }
                div().truncate().child(label).into_any_element()
            };

            div()
                .w_full()
                .flex()
                .flex_col()
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "wl-think-{entry_id}-{row_ix}-{entry_ix}"
                        )))
                        .w_full()
                        .min_h(px(26.0))
                        .rounded(px(6.0))
                        .when(has_text, |el| el.cursor_pointer())
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .text_size(typo.body_size())
                        .text_color(faint)
                        .hover(move |s| s.text_color(tokens.text_body))
                        .child(icon(ICON_BRAIN, 14.0, faint))
                        .child(div().flex_1().min_w_0().child(title_el))
                        .when(has_text, |el| {
                            el.child(disclosure_chevron(&entry_id, is_detail_open, 14.0, faint))
                                .on_click(move |_, _window, cx| {
                                    view.update(cx, |this, cx| {
                                        this.toggle_expanded(&toggle_id, cx);
                                    });
                                })
                        }),
                )
                .when(is_detail_open && has_text, |el| {
                    el.child(
                        div()
                            .ml(px(20.0))
                            .mb(px(4.0))
                            .text_size(typo.xs_size())
                            .line_height(relative(1.5))
                            .text_color(faint)
                            .child(truncate_display(text, 4000)),
                    )
                })
                .into_any_element()
        }

        WorkLogEntry::TaskList {
            id,
            steps,
            prev_steps,
        } => render_task_list_member(
            id, steps, prev_steps, row_ix, tokens, typo, expanded, view,
        ),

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
            let icon_color = if failed {
                tokens.error_icon
            } else {
                faint
            };
            let group = SharedString::from(format!("tool-line-{entry_id}-{row_ix}"));
            // 运行里的命令行只显示命令本身：运行头已经说了「跑过」，动词只留给读屏
            let command_alone = label.is_command && label.verb.is_some() && !label.target.is_empty();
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
                        .cursor_pointer()
                        .text_color(tokens.text_body)
                        .hover(move |s| s.underline().text_color(tokens.text_strong))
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
                        .when(has_detail, |el| el.cursor_pointer())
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
                                            .text_color(if code == 0 { faint } else { tokens.error })
                                            .child(tr!("agentSession", "toolExitCode", code = code)),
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
                                    &entry_id, web_results, row_ix, tokens, typo,
                                ))
                            })
                            .when_some(label.command_detail.clone(), |d, cmd| {
                                d.child(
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
                                )
                            })
                            .when(!output_text.trim().is_empty(), |d| {
                                let rendered_text = if output_truncated {
                                    truncate_display(output_text, TOOL_OUTPUT_PREVIEW_CHARS)
                                } else {
                                    output_text.clone()
                                };
                                d.child(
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
                                )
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
                .id(SharedString::from(format!("wl-web-{entry_id}-{row_ix}-{ridx}")))
                .px(px(6.0))
                .py(px(3.0))
                .rounded(px(6.0))
                .cursor_pointer()
                .hover(move |s| s.bg(tokens.hover_bg))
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

fn footer_ghost_btn(
    id: String,
    shapes: &'static [mt_ui::icons::Shape],
    label: &'static str,
    tokens: ChatTokens,
    typo: ChatTypography,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(SharedString::from(id))
        .px(px(6.0))
        .py(px(2.5))
        .rounded(px(5.0))
        .flex()
        .items_center()
        .gap(px(4.0))
        .text_size(typo.xxs_size())
        .text_color(tokens.text_muted)
        .cursor_pointer()
        .hover(move |s| s.bg(tokens.hover_bg).text_color(tokens.text_strong))
        .child(icon(shapes, 11.5, tokens.text_muted))
        .child(label)
}

fn resolve_file_in_cwd(cwd: &Path, raw: &str) -> std::path::PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    }
}

fn truncate_display(s: &str, max_chars: usize) -> String {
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

        // 1. 默认态（expanded_turns 空）：工作过程折叠在 TurnStatusBar 下，只露最终答案与操作行
        let collapsed = project_rows(&st, &HashSet::new(), 16_000);
        assert_eq!(collapsed.len(), 4);
        assert!(matches!(collapsed[0], TimelineRow::UserBubble { .. }));
        assert!(matches!(
            collapsed[1],
            TimelineRow::TurnStatusBar {
                has_collapsible_work: true,
                work_expanded: false,
                work_step_count: 4,
                ..
            }
        ));
        assert!(matches!(collapsed[2], TimelineRow::MarkdownBlock { .. }));
        assert!(matches!(
            collapsed[3],
            TimelineRow::AssistantActions {
                is_latest: true,
                ..
            }
        ));

        // 2. 展开该回合后：WorkLog 出现并生成自然摘要句、规整 MCP 名与相对路径
        let mut expanded_turns = HashSet::new();
        expanded_turns.insert(1);
        let expanded = project_rows(&st, &expanded_turns, 16_000);
        assert_eq!(expanded.len(), 5);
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
                    assert!(label.file_path.as_deref().is_some_and(|p| p.ends_with("design.md")));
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
            name: if id.starts_with("task") { "Task" } else { "Bash" }.into(),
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
                TimelineRow::MarkdownBlock { raw_markdown, .. } => Some(raw_markdown.as_str()),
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
        assert_eq!(sub_rows.len(), 1, "子代理只出一行，不在最终回复下再出一张卡");
        assert!(matches!(
            &rows[sub_rows[0]],
            TimelineRow::SubagentSummary { subagents, .. }
                if subagents[0].output_preview == "SUB final words"
        ));
        let main_ix = rows
            .iter()
            .position(|r| matches!(r, TimelineRow::MarkdownBlock { .. }))
            .unwrap();
        assert!(sub_rows[0] < main_ix, "子代理行排在所属运行的位置，在最终回复之前");
        // 最新一条助手消息的操作行属于主线正文
        assert!(rows.iter().any(|r| matches!(
            r,
            TimelineRow::AssistantActions { message_id, is_latest: true, .. } if message_id == "1-main"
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
        st.pending_interactions.push(PendingInteraction::UserQuestion {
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
        assert!(!rows.iter().any(|r| matches!(r, TimelineRow::ActivityLine { .. })));

        let mut st = b3_state(TurnStatus::Interrupted, vec![tool("a", ToolStatus::Interrupted, None)]);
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
        let has_activity =
            |rows: &[TimelineRow]| rows.iter().any(|r| matches!(r, TimelineRow::ActivityLine { .. }));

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
        assert!(
            rows.iter()
                .any(|r| matches!(r, TimelineRow::WorkLog { is_active: true, .. }))
        );
        assert!(!has_activity(&rows), "进行中的工具摘要下不应再有运行中活动行");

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
            rows.iter()
                .any(|r| matches!(r, TimelineRow::WorkLog { is_active: true, .. })),
            "工具还在跑，摘要应保持进行中"
        );
    }

    #[test]
    fn 聊天配色token支持亮暗与透明背景保底() {
        let dark = ChatTokens::resolve(false);
        let glass = ChatTokens::resolve(true);
        assert!(glass.user_bubble_bg.a >= 0.80);
        assert!(glass.composer_bg.a >= 0.80);
        assert!(dark.canvas_bg.a <= 0.10, "画布不能叠乘实心砖块遮住终端区底层");
    }
}
