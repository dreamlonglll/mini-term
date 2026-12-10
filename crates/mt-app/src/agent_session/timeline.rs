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
    AgentRunStatus, AgentThreadState, InlineFileDiff, KeyedRow, MessageAttachment, NoticeAction,
    NoticeKind, NoticeLevel, PendingInteraction, PlanDeltaKind, PlanStep, PlanStepStatus,
    ReplyQuote, SubagentCallSummary, TOOL_OUTPUT_PREVIEW_CHARS, TimelineItem, ToolCategory,
    ToolStatus, TurnDiffAggregate, TurnDiffRef, TurnStatus, USER_MESSAGE_COLLAPSED_HEIGHT_PX,
    aggregate_turn_diffs, collect_subagent_summaries, decode_mt_file_link, diff_plan_steps,
    escape_single_tildes, extract_candidate_file_paths, format_tool_duration,
    format_tool_run_failure_suffix, format_tool_run_summary, format_turn_elapsed,
    linkify_verified_file_paths, should_collapse_user_message, split_streaming_markdown,
    split_turn_work_and_answer, tool_action_verb,
};
use mt_app_core::agent_session::chat_layout::TRANSCRIPT_COLUMN_PAD_PX;
use mt_ui::icons::{StatusDot, StatusKind};

use crate::file_viewer::sanitize_session_markdown;
use crate::i18n::{t, tr};
use crate::menu::{self, MenuEntry, MenuItem};
use crate::ui;

use super::{AgentSessionView, menu_icon, pane_menu_options};
use super::code_block::{CODE_HEADER_HEIGHT, SessionCodeFeedback, session_code_block_actions};
use super::diff_view::{render_inline_diff_card, render_turn_diff_summary_card};
use super::icons::{
    ICON_ALERT, ICON_BOT, ICON_BRAIN, ICON_CHECK, ICON_CHEVRON_DOWN, ICON_CHEVRON_RIGHT,
    ICON_CLOSE, ICON_COPY, ICON_DIFF, ICON_FILE, ICON_IMAGE, ICON_PLAN, ICON_QUOTE, ICON_REPLY,
    ICON_REWIND, ICON_STOP, icon, tool_category_icon,
};
use super::theme::{ChatTokens, ChatTypography};

/// 活跃回合 Work Log 默认最多直接展示的最近步骤数，防刷屏。
const MAX_VISIBLE_WORK_LOG: usize = 6;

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
        compact_top: bool,
    },
    WorkLog {
        key: String,
        is_active: bool,
        entries: Vec<WorkLogEntry>,
        summary_sentence: String,
        failure_suffix: Option<String>,
        latest_call_preview: Option<String>,
        edited_diffs: Vec<EditedFileSummary>,
        compact_top: bool,
    },
    /// 子代理行内状态 / 多子代理汇总行（D4 / §5.3）。
    SubagentSummary {
        key: String,
        subagents: Vec<SubagentCallSummary>,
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
    PlanCard {
        key: String,
        id: String,
        steps: Vec<PlanStep>,
        prev_steps: Vec<PlanStep>,
        compact_top: bool,
    },
    SystemNotice {
        key: String,
        id: String,
        level: NoticeLevel,
        notice_kind: NoticeKind,
        text: String,
        details: Option<String>,
        action: Option<NoticeAction>,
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
            | Self::TurnDiffSummary { key, .. }
            | Self::MarkdownBlock { key, .. }
            | Self::StreamingTail { key, .. }
            | Self::AssistantActions { key, .. }
            | Self::PlanCard { key, .. }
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
                    || expand_key.strip_suffix(":all") == Some(key.as_str())
                    || entries.iter().any(|e| {
                        let id = e.id();
                        expand_key == id || expand_key == format!("output-full:{id}")
                    })
            }
            Self::SubagentSummary { key, subagents, .. } => {
                expand_key == key || subagents.iter().any(|s| expand_key == format!("sub:{}", s.id))
            }
            Self::TurnDiffSummary { key, seq, .. } => {
                expand_key == key
                    || expand_key == format!("turn-diff-all:{seq}")
                    || expand_key.starts_with(&format!("turn-diff-file:{seq}:"))
            }
            Self::PlanCard { key, id, .. } => {
                expand_key == key || expand_key == format!("plan-full:{id}")
            }
            Self::UserBubble { id, key, .. } => {
                expand_key == id || expand_key == key || expand_key == format!("user-full:{id}")
            }
            Self::SystemNotice { id, key, .. } => {
                expand_key == id
                    || expand_key == key
                    || expand_key == format!("notice-details:{id}")
            }
            _ => expand_key == self.row_key(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct EditedFileSummary {
    pub entry_id: String,
    pub display_path: String,
    pub raw_path: String,
    pub added_lines: usize,
    pub removed_lines: usize,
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
        verb: String,
        target: String,
        is_mono_target: bool,
        clickable_path: Option<String>,
        input_json: String,
        output_text: String,
        file_diff: Option<InlineFileDiff>,
        status: ToolStatus,
        exit_code: Option<i32>,
        duration_ms: Option<u64>,
    },
}

impl WorkLogEntry {
    fn id(&self) -> &str {
        match self {
            Self::Thinking { id, .. } | Self::Tool { id, .. } => id,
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
    let cwd = &state.cwd;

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
            let is_notice_or_plan =
                matches!(&items[i], TimelineItem::SystemNotice { .. } | TimelineItem::Plan { .. });

            // 已完成回合未展开工作过程时，跳过思考/工具/中间文本，仅展示最终答案与通知/计划
            if !work_expanded && !is_final_answer && !is_notice_or_plan {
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
                let is_zh = matches!(mt_i18n::locale(), mt_i18n::Locale::Zh);
                if let Some(row) = build_work_log_row(
                    turn.seq,
                    seg_idx,
                    is_active,
                    seg_items,
                    cwd,
                    emitted_agent_in_turn,
                    is_zh,
                ) {
                    rows.push(row);
                    emitted_agent_in_turn = true;
                    // 只有停在末尾的进行中摘要才顶替底部活动行；后面已经在出正文时活动行照常
                    active_work_log_shown |= is_active && at_tail;
                    seg_idx += 1;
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
                TimelineItem::Plan {
                    id,
                    steps,
                    prev_steps,
                } => {
                    rows.push(TimelineRow::PlanCard {
                        key: format!("plan-{}-{id}", turn.seq),
                        id: format!("{}-{id}", turn.seq),
                        steps: steps.clone(),
                        prev_steps: prev_steps.clone(),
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
                        is_stale,
                        compact_top: emitted_agent_in_turn,
                    });
                    emitted_agent_in_turn = true;
                }
                TimelineItem::Thinking { .. } | TimelineItem::ToolCall { .. } => {}
            }
            i += 1;
        }

        // 3.5 子代理行内状态 / 多子代理汇总行（工作过程可见或正在运行时展示）
        if work_expanded || turn_in_progress {
            let subagents = collect_subagent_summaries(items);
            if !subagents.is_empty() {
                rows.push(TimelineRow::SubagentSummary {
                    key: format!("subagents-{}", turn.seq),
                    subagents,
                    compact_top: emitted_agent_in_turn,
                });
                emitted_agent_in_turn = true;
            }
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
        if turn_in_progress {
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
                                target,
                                output_text,
                                raw_name,
                                ..
                            } => {
                                raw_name.to_ascii_lowercase().contains(&q)
                                    || target.to_ascii_lowercase().contains(&q)
                                    || output_text.to_ascii_lowercase().contains(&q)
                            }
                        })
                }
                TimelineRow::PlanCard { steps, .. } => steps
                    .iter()
                    .any(|s| s.label.to_ascii_lowercase().contains(&q)),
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

/// 归入工作过程段的条目。子代理的正文 / 思考也算（被段吸收、不单独成行，挂在 Task 汇总下），
/// 这样它们与主线交错到达时既不混进主回复，也不把一段工作过程拆成两段。
fn is_work_log_item(item: &TimelineItem) -> bool {
    matches!(
        item,
        TimelineItem::Thinking { .. } | TimelineItem::ToolCall { .. }
    ) || item.is_subagent_prose()
}

fn build_work_log_row(
    turn_seq: u64,
    seg_idx: usize,
    is_active: bool,
    items: &[TimelineItem],
    cwd: &Path,
    compact_top: bool,
    is_zh: bool,
) -> Option<TimelineRow> {
    let mut entries = Vec::with_capacity(items.len());
    let mut edited_diffs = Vec::new();
    let mut categories: Vec<ToolCategory> = Vec::new();
    let mut thinking_count = 0usize;
    let mut failed_count = 0usize;
    let mut interrupted_count = 0usize;
    let mut latest_call_preview: Option<String> = None;

    for it in items {
        match it {
            TimelineItem::Thinking {
                id,
                text,
                estimated_tokens,
                duration_ms,
                finished,
                parent_tool_use_id,
            } => {
                // 子代理的思考同其内部工具：收敛在子代理汇总下，不进主线工作过程
                if parent_tool_use_id.is_some() {
                    continue;
                }
                thinking_count += 1;
                entries.push(WorkLogEntry::Thinking {
                    id: id.clone(),
                    text: text.clone(),
                    estimated_tokens: *estimated_tokens,
                    duration_ms: *duration_ms,
                    finished: *finished,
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
                ..
            } => {
                // D4：归属子代理的内部工具收敛在子代理汇总卡中，不与顶层工具重复刷屏
                if parent_tool_use_id.is_some() {
                    continue;
                }
                // TodoWrite 已有专属结构化 PlanCard / Dock，不重复占据工具列表
                if *category == ToolCategory::Todo {
                    continue;
                }
                categories.push(*category);
                // orca `NativeChatToolRunCallCounts`：失败与被拒都算 failed，被 Stop 截断的单算 interrupted
                match status {
                    ToolStatus::Failed | ToolStatus::Denied => failed_count += 1,
                    ToolStatus::Interrupted => interrupted_count += 1,
                    _ => {}
                }
                let (verb, target, is_mono_target, clickable_path) =
                    format_tool_action(*category, name, summary, *status, file_diff.as_ref(), cwd, is_zh);
                let preview = if target.is_empty() {
                    verb.clone()
                } else {
                    format!("{verb} {target}")
                };
                latest_call_preview = Some(preview);

                if let Some(diff) = file_diff {
                    edited_diffs.push(EditedFileSummary {
                        entry_id: id.clone(),
                        display_path: shorten_path_for_cwd(&diff.file_path, cwd),
                        raw_path: diff.file_path.clone(),
                        added_lines: diff.added_lines,
                        removed_lines: diff.removed_lines,
                    });
                }
                entries.push(WorkLogEntry::Tool {
                    id: id.clone(),
                    category: *category,
                    raw_name: name.clone(),
                    verb,
                    target,
                    is_mono_target,
                    clickable_path,
                    input_json: input_json.clone(),
                    output_text: output_text.clone(),
                    file_diff: file_diff.clone(),
                    status: *status,
                    exit_code: *exit_code,
                    duration_ms: *duration_ms,
                });
            }
            _ => {}
        }
    }

    if entries.is_empty() {
        return None;
    }

    let summary_sentence =
        format_tool_run_summary(&categories, thinking_count, is_active, is_zh);
    let failure_suffix =
        format_tool_run_failure_suffix(failed_count, interrupted_count, is_zh);

    Some(TimelineRow::WorkLog {
        key: format!("worklog-{turn_seq}-{seg_idx}"),
        is_active,
        entries,
        summary_sentence,
        failure_suffix,
        latest_call_preview,
        edited_diffs,
        compact_top,
    })
}

/// 将原始工具名、状态与摘要规整为三态动词 + 目标 + 可点击文件路径（§5.3）。
fn format_tool_action(
    category: ToolCategory,
    name: &str,
    summary: &str,
    status: ToolStatus,
    file_diff: Option<&InlineFileDiff>,
    cwd: &Path,
    is_zh: bool,
) -> (String, String, bool, Option<String>) {
    let clean_summary = summary.trim();
    let verb = tool_action_verb(category, name, status, is_zh);
    if name.starts_with("mcp__") {
        return (verb, clean_summary.to_string(), false, None);
    }
    match category {
        ToolCategory::Shell => (verb, clean_summary.to_string(), true, None),
        ToolCategory::Read => {
            let clickable = (!clean_summary.is_empty()).then(|| clean_summary.to_string());
            (verb, shorten_path_for_cwd(clean_summary, cwd), true, clickable)
        }
        ToolCategory::ListFiles => {
            let target = shorten_path_for_cwd(clean_summary, cwd);
            (verb, target, true, None)
        }
        ToolCategory::Edit => {
            let raw_path = file_diff
                .map(|d| d.file_path.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(clean_summary);
            let clickable = (!raw_path.is_empty()).then(|| raw_path.to_string());
            (verb, shorten_path_for_cwd(raw_path, cwd), true, clickable)
        }
        ToolCategory::Web => (verb, clean_summary.to_string(), true, None),
        ToolCategory::Search
        | ToolCategory::Subagent
        | ToolCategory::Mcp
        | ToolCategory::Todo
        | ToolCategory::Other => (verb, clean_summary.to_string(), false, None),
    }
}

/// 剥掉项目根前缀，把 `D:\Git\mini-term\crates\foo.rs` 精简为 `crates/foo.rs`。
fn shorten_path_for_cwd(raw: &str, cwd: &Path) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let p = Path::new(raw);
    if let Ok(rel) = p.strip_prefix(cwd) {
        return rel.to_string_lossy().replace('\\', "/");
    }
    let raw_norm = raw.replace('\\', "/");
    let cwd_norm = cwd.to_string_lossy().replace('\\', "/");
    let cwd_prefix = if cwd_norm.ends_with('/') {
        cwd_norm
    } else {
        format!("{cwd_norm}/")
    };
    if cfg!(windows) {
        if raw_norm
            .to_ascii_lowercase()
            .starts_with(&cwd_prefix.to_ascii_lowercase())
        {
            return raw_norm[cwd_prefix.len()..].to_string();
        }
    } else if let Some(rest) = raw_norm.strip_prefix(&cwd_prefix) {
        return rest.to_string();
    }
    raw_norm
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

            centered(
                typo,
                div()
                    .w_full()
                    .pt(row_top_gap(ix, *compact_top))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(left_trigger)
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
            failure_suffix,
            latest_call_preview,
            edited_diffs,
            compact_top,
        } => render_work_log(
            key,
            *is_active,
            entries,
            summary_sentence,
            failure_suffix.as_deref(),
            latest_call_preview.as_deref(),
            edited_diffs,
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
            compact_top,
        } => render_subagent_summary_row(
            key,
            subagents,
            ix,
            *compact_top,
            tokens,
            typo,
            expanded,
            view,
        ),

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

        TimelineRow::PlanCard {
            id,
            steps,
            prev_steps,
            compact_top,
            ..
        } => {
            let done_count = steps
                .iter()
                .filter(|s| s.status == PlanStepStatus::Completed)
                .count();
            let full_key = format!("plan-full:{id}");
            let show_full = expanded.contains(&full_key);
            let deltas = diff_plan_steps(prev_steps, steps);
            let show_delta_view = !show_full && !prev_steps.is_empty() && !deltas.is_empty();

            centered(
                typo,
                div()
                    .w_full()
                    .pt(row_top_gap(ix, *compact_top))
                    .child(
                        div()
                            .w_full()
                            .px(px(12.0))
                            .py(px(9.0))
                            .rounded(px(10.0))
                            .bg(tokens.card_bg)
                            .border_1()
                            .border_color(tokens.border_card)
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .text_size(typo.xs_size())
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(tokens.text_strong)
                                            .child(icon(ICON_PLAN, 13.0, tokens.accent))
                                            .child(tr!(
                                                "agentSession",
                                                "tasksProgress",
                                                done = done_count,
                                                total = steps.len()
                                            )),
                                    )
                                    .child({
                                        let key_toggle = full_key.clone();
                                        let view_toggle = view.clone();
                                        div()
                                            .id(SharedString::from(format!("plan-toggle-{id}-{ix}")))
                                            .px(px(6.0))
                                            .py(px(2.0))
                                            .rounded(px(5.0))
                                            .cursor_pointer()
                                            .hover(move |s| {
                                                s.bg(tokens.hover_bg)
                                                    .text_color(tokens.text_strong)
                                            })
                                            .text_size(typo.xxs_size())
                                            .text_color(tokens.link)
                                            .child(if show_full {
                                                t("agentSession", "hideTaskList")
                                            } else {
                                                t("agentSession", "fullTaskList")
                                            })
                                            .on_click(move |_, _window, cx| {
                                                view_toggle.update(cx, |this, cx| {
                                                    this.toggle_expanded(&key_toggle, cx);
                                                });
                                            })
                                    }),
                            )
                            .when(show_delta_view, |el| {
                                el.children(deltas.iter().map(|entry| {
                                    let (tag, color) = match entry.kind {
                                        PlanDeltaKind::Added => {
                                            (t("agentSession", "taskAdded"), tokens.accent)
                                        }
                                        PlanDeltaKind::Started => {
                                            (t("agentSession", "taskStarted"), ui::color_ai_working())
                                        }
                                        PlanDeltaKind::Completed => {
                                            (t("agentSession", "taskCompleted"), tokens.success)
                                        }
                                        PlanDeltaKind::Cancelled => {
                                            (t("agentSession", "taskCancelled"), tokens.text_subtle)
                                        }
                                        PlanDeltaKind::Failed => {
                                            (t("agentSession", "taskFailed"), tokens.error)
                                        }
                                    };
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .text_size(typo.xs_size())
                                        .child(
                                            div()
                                                .flex_none()
                                                .px(px(5.0))
                                                .py(px(1.0))
                                                .rounded(px(4.0))
                                                .bg(tokens.pill_bg)
                                                .text_size(typo.xxs_size())
                                                .text_color(color)
                                                .child(tag),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .text_color(tokens.text_body)
                                                .when(entry.kind == PlanDeltaKind::Completed, |d| {
                                                    d.line_through().text_color(tokens.text_muted)
                                                })
                                                .child(entry.label.clone()),
                                        )
                                }))
                            })
                            .when(!show_delta_view, |el| {
                                el.children(steps.iter().map(|step| {
                                    render_plan_step_row(step, tokens, typo)
                                }))
                            }),
                    ),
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
            is_stale,
            compact_top,
            ..
        } => {
            // 审批决策微行：审批结束后留下一行紧凑记录，视觉低调不喧宾夺主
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

/// 渲染任务清单单行（五种状态图标：Pending 空心圆 / InProgress 加粗脉冲点 / Completed 绿勾删除线 /
/// Cancelled 灰叉删除线 / Failed 红叉），供时间线 `PlanCard` 与输入框上方可折叠 Dock 共用。
pub(super) fn render_plan_step_row(
    step: &PlanStep,
    tokens: ChatTokens,
    typo: ChatTypography,
) -> AnyElement {
    let (mark_el, color, strike, bold) = match step.status {
        PlanStepStatus::Completed => (
            icon(ICON_CHECK, 12.0, tokens.success).into_any_element(),
            tokens.text_muted,
            true,
            false,
        ),
        PlanStepStatus::InProgress => (
            StatusDot::new(StatusKind::AiWorking)
                .size(px(8.0))
                .into_any_element(),
            tokens.text_strong,
            false,
            true,
        ),
        PlanStepStatus::Cancelled => (
            icon(ICON_CLOSE, 11.0, tokens.text_subtle).into_any_element(),
            tokens.text_subtle,
            true,
            false,
        ),
        PlanStepStatus::Failed => (
            icon(ICON_CLOSE, 11.5, tokens.error).into_any_element(),
            tokens.error,
            false,
            false,
        ),
        PlanStepStatus::Pending => (
            div()
                .w(px(6.5))
                .h(px(6.5))
                .mx(px(2.5))
                .rounded_full()
                .border_1()
                .border_color(tokens.text_muted)
                .into_any_element(),
            tokens.text_muted,
            false,
            false,
        ),
    };
    div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .text_size(typo.xs_size())
        .text_color(color)
        .when(bold, |d| d.font_weight(FontWeight::SEMIBOLD))
        .child(mark_el)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .when(strike, |d| d.line_through())
                .child(step.label.clone()),
        )
        .into_any_element()
}

/// 渲染连续工具运行摘要行（§5.3：默认折叠，运行中带 pulse 动画与末尾最新调用，结束后带 ✓ 与失败/中断计数）。
#[allow(clippy::too_many_arguments)]
fn render_work_log(
    key: &str,
    is_active: bool,
    entries: &[WorkLogEntry],
    summary_sentence: &str,
    failure_suffix: Option<&str>,
    latest_call_preview: Option<&str>,
    edited_diffs: &[EditedFileSummary],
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
    // §5.3：连续调用运行摘要默认折叠，点击展开为带左竖线的缩进列表
    let is_open = expanded.contains(key);
    let show_all_key = format!("{key}:all");
    let show_all = expanded.contains(&show_all_key);

    let total_steps = entries.len();
    let toggle_key = key.to_string();
    let hidden_count = if is_open && !show_all && total_steps > MAX_VISIBLE_WORK_LOG {
        total_steps - MAX_VISIBLE_WORK_LOG
    } else {
        0
    };
    let visible_entries = if is_open {
        &entries[hidden_count..]
    } else {
        &[]
    };
    let has_failures = failure_suffix.is_some();

    let leading_indicator: AnyElement = if is_active {
        div()
            .flex_none()
            .child(StatusDot::new(StatusKind::AiWorking).size(px(7.5)))
            .with_animation(
                SharedString::from(format!("wl-pulse-{key}")),
                Animation::new(Duration::from_millis(1200)).repeat(),
                |el, delta| {
                    let wave = (delta * std::f32::consts::PI).sin();
                    el.opacity(0.35 + 0.65 * wave)
                },
            )
            .into_any_element()
    } else if has_failures {
        icon(ICON_ALERT, 12.5, tokens.warning).into_any_element()
    } else {
        icon(ICON_CHECK, 12.5, tokens.success).into_any_element()
    };

    centered(
        typo,
        div()
            .w_full()
            .pt(row_top_gap(ix, compact_top))
            .flex()
            .flex_col()
            .gap(px(3.0))
            .child(
                div()
                    .id(SharedString::from(format!("wl-hdr-{key}-{ix}")))
                    .px(px(6.0))
                    .py(px(3.5))
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .hover(move |s| s.bg(tokens.hover_bg))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(typo.xs_size())
                    .text_color(if is_active {
                        tokens.text_body
                    } else {
                        tokens.text_muted
                    })
                    .child(leading_indicator)
                    .child(
                        div()
                            .flex_none()
                            .text_color(if is_active {
                                tokens.text_strong
                            } else {
                                tokens.text_body
                            })
                            .child(summary_sentence.to_string()),
                    )
                    .when_some(failure_suffix, |el, suffix| {
                        el.child(
                            div()
                                .flex_none()
                                .text_color(tokens.error)
                                .child(suffix.to_string()),
                        )
                    })
                    .when(is_active, |el| {
                        el.when_some(latest_call_preview, |el, preview| {
                            el.child(
                                ui::mono(div())
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(typo.xxs_size())
                                    .text_color(tokens.text_subtle)
                                    .child(format!("· {preview}")),
                            )
                        })
                    })
                    .when(!is_active || latest_call_preview.is_none(), |el| {
                        el.child(div().flex_1())
                    })
                    .child(icon(
                        if is_open {
                            ICON_CHEVRON_DOWN
                        } else {
                            ICON_CHEVRON_RIGHT
                        },
                        12.0,
                        tokens.text_muted,
                    ))
                    .on_click({
                        let view = view.clone();
                        move |_, _window, cx| {
                            view.update(cx, |this, cx| this.toggle_expanded(&toggle_key, cx));
                        }
                    }),
            )
            .when(!is_open && !edited_diffs.is_empty(), |el| {
                el.child(
                    div()
                        .ml(px(12.0))
                        .pl(px(10.0))
                        .border_l_1()
                        .border_color(tokens.border_soft)
                        .flex()
                        .flex_wrap()
                        .gap(px(6.0))
                        .children(edited_diffs.iter().enumerate().map(|(didx, d)| {
                            let target_cwd = cwd.to_path_buf();
                            let raw = d.raw_path.clone();
                            div()
                                .id(SharedString::from(format!(
                                    "wl-edit-chip-{}-{didx}",
                                    d.entry_id
                                )))
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded(px(5.0))
                                .bg(tokens.pill_bg)
                                .border_1()
                                .border_color(tokens.border_soft)
                                .cursor_pointer()
                                .hover(move |s| s.bg(tokens.hover_bg))
                                .flex()
                                .items_center()
                                .gap(px(5.0))
                                .text_size(typo.xxs_size())
                                .child(icon(ICON_FILE, 11.0, tokens.accent))
                                .child(
                                    ui::mono(div())
                                        .text_color(tokens.text_body)
                                        .child(d.display_path.clone()),
                                )
                                .child(
                                    ui::mono(div())
                                        .text_color(ui::diff_add_text())
                                        .child(format!("+{}", d.added_lines)),
                                )
                                .child(
                                    ui::mono(div())
                                        .text_color(ui::diff_del_text())
                                        .child(format!("−{}", d.removed_lines)),
                                )
                                .on_click(move |_, window, cx| {
                                    let abs = resolve_file_in_cwd(&target_cwd, &raw);
                                    let store = crate::store::AppStore::global(cx);
                                    crate::workbench_area::open_active_file(
                                        store, abs, None, window, cx,
                                    );
                                })
                        })),
                )
            })
            .when(is_open, |el| {
                let show_all_toggle = show_all_key.clone();
                el.child(
                    div()
                        .ml(px(10.0))
                        .pl(px(12.0))
                        .py(px(2.0))
                        .border_l_1()
                        .border_color(tokens.border_soft)
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .when(hidden_count > 0, |col| {
                            let key_btn = show_all_toggle.clone();
                            let view = view.clone();
                            col.child(
                                div()
                                    .id(SharedString::from(format!("wl-more-{key}-{ix}")))
                                    .px(px(6.0))
                                    .py(px(2.5))
                                    .rounded(px(5.0))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(tokens.hover_bg))
                                    .text_size(typo.xxs_size())
                                    .text_color(tokens.text_muted)
                                    .child(tr!(
                                        "agentSession",
                                        "workLogShowEarlier",
                                        count = hidden_count
                                    ))
                                    .on_click(move |_, _window, cx| {
                                        view.update(cx, |this, cx| {
                                            this.toggle_expanded(&key_btn, cx);
                                        });
                                    }),
                            )
                        })
                        .when(show_all && total_steps > MAX_VISIBLE_WORK_LOG, |col| {
                            let key_btn = show_all_toggle;
                            let view = view.clone();
                            col.child(
                                div()
                                    .id(SharedString::from(format!("wl-less-{key}-{ix}")))
                                    .px(px(6.0))
                                    .py(px(2.5))
                                    .rounded(px(5.0))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(tokens.hover_bg))
                                    .text_size(typo.xxs_size())
                                    .text_color(tokens.text_muted)
                                    .child(t("agentSession", "workLogCollapseEarlier"))
                                    .on_click(move |_, _window, cx| {
                                        view.update(cx, |this, cx| {
                                            this.toggle_expanded(&key_btn, cx);
                                        });
                                    }),
                            )
                        })
                        .children(visible_entries.iter().enumerate().map(|(eidx, entry)| {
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
                        })),
                )
            }),
    )
    .into_any_element()
}

/// 渲染子代理行内状态 / 多子代理汇总行（D4 / §5.3）。
#[allow(clippy::too_many_arguments)]
fn render_subagent_summary_row(
    key: &str,
    subagents: &[SubagentCallSummary],
    ix: usize,
    compact_top: bool,
    tokens: ChatTokens,
    typo: ChatTypography,
    expanded: &HashSet<String>,
    view: Entity<AgentSessionView>,
) -> AnyElement {
    let is_open = expanded.contains(key);
    let working = subagents
        .iter()
        .filter(|s| matches!(s.status, ToolStatus::Running | ToolStatus::WaitingApproval))
        .count();
    let failed = subagents
        .iter()
        .filter(|s| matches!(s.status, ToolStatus::Failed | ToolStatus::Denied))
        .count();
    let total_dur_ms: u64 = subagents.iter().filter_map(|s| s.duration_ms).sum();

    let title = if subagents.len() == 1 {
        subagents[0].label.clone()
    } else {
        let mut parts = vec![tr!("agentSession", "subagentCount", count = subagents.len())];
        if working > 0 {
            parts.push(tr!("agentSession", "subagentWorking", count = working));
        }
        if failed > 0 {
            parts.push(tr!("agentSession", "subagentFailed", count = failed));
        }
        parts.join(" · ")
    };

    let status_icon: AnyElement = if working > 0 {
        div()
            .child(StatusDot::new(StatusKind::AiWorking).size(px(7.5)))
            .with_animation(
                SharedString::from(format!("sub-pulse-{key}")),
                Animation::new(Duration::from_millis(1200)).repeat(),
                |el, delta| {
                    let wave = (delta * std::f32::consts::PI).sin();
                    el.opacity(0.35 + 0.65 * wave)
                },
            )
            .into_any_element()
    } else if failed > 0 {
        icon(ICON_CLOSE, 12.0, tokens.error).into_any_element()
    } else {
        icon(ICON_CHECK, 12.0, tokens.success).into_any_element()
    };

    let toggle_key = key.to_string();
    centered(
        typo,
        div()
            .w_full()
            .pt(row_top_gap(ix, compact_top))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .id(SharedString::from(format!("sub-hdr-{key}-{ix}")))
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(8.0))
                    .bg(tokens.card_bg)
                    .border_1()
                    .border_color(tokens.border_soft)
                    .cursor_pointer()
                    .hover(move |s| s.bg(tokens.hover_bg))
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .text_size(typo.xs_size())
                    .child(icon(ICON_BOT, 14.0, tokens.accent))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(tokens.text_strong)
                            .child(title),
                    )
                    .when(subagents.len() == 1, |el| {
                        el.when_some(subagents[0].last_child_action.as_ref(), |el, act| {
                            el.child(
                                ui::mono(div())
                                    .max_w(px(220.0))
                                    .truncate()
                                    .text_size(typo.xxs_size())
                                    .text_color(tokens.text_subtle)
                                    .child(act.clone()),
                            )
                        })
                    })
                    .when(total_dur_ms > 0, |el| {
                        el.child(
                            ui::mono(div())
                                .flex_none()
                                .text_size(typo.xxs_size())
                                .text_color(tokens.text_subtle)
                                .child(format_tool_duration(total_dur_ms)),
                        )
                    })
                    .child(status_icon)
                    .child(icon(
                        if is_open {
                            ICON_CHEVRON_DOWN
                        } else {
                            ICON_CHEVRON_RIGHT
                        },
                        11.5,
                        tokens.text_muted,
                    ))
                    .on_click(move |_, _window, cx| {
                        view.update(cx, |this, cx| this.toggle_expanded(&toggle_key, cx));
                    }),
            )
            .when(is_open, |el| {
                el.child(
                    div()
                        .ml(px(12.0))
                        .pl(px(10.0))
                        .border_l_1()
                        .border_color(tokens.border_soft)
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .children(subagents.iter().map(|sub| {
                            let badge = render_tool_status_badge(sub.status, tokens);
                            div()
                                .w_full()
                                .p(px(8.0))
                                .rounded(px(7.0))
                                .bg(tokens.code_bg)
                                .border_1()
                                .border_color(tokens.code_border)
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .text_size(typo.xs_size())
                                        .child(icon(ICON_BOT, 13.0, tokens.accent))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_color(tokens.text_strong)
                                                .child(sub.label.clone()),
                                        )
                                        .when(sub.child_tool_count > 0, |d| {
                                            d.child(
                                                ui::mono(div())
                                                    .text_size(typo.xxs_size())
                                                    .text_color(tokens.text_subtle)
                                                    .child(tr!(
                                                        "agentSession",
                                                        "workLogSteps",
                                                        count = sub.child_tool_count
                                                    )),
                                            )
                                        })
                                        .when_some(sub.duration_ms, |d, ms| {
                                            d.child(
                                                ui::mono(div())
                                                    .text_size(typo.xxs_size())
                                                    .text_color(tokens.text_subtle)
                                                    .child(format_tool_duration(ms)),
                                            )
                                        })
                                        .child(badge),
                                )
                                .when_some(sub.last_child_action.as_ref(), |d, act| {
                                    d.child(
                                        ui::mono(div())
                                            .text_size(typo.xxs_size())
                                            .text_color(tokens.text_muted)
                                            .child(act.clone()),
                                    )
                                })
                                .when(!sub.output_preview.trim().is_empty(), |d| {
                                    d.child(
                                        div()
                                            .text_size(typo.xxs_size())
                                            .line_height(relative(1.45))
                                            .text_color(tokens.text_muted)
                                            .child(truncate_display(&sub.output_preview, 600)),
                                    )
                                })
                        })),
                )
            }),
    )
    .into_any_element()
}

/// 单条 Work Log 微行（推理块 + 14px 图标/三态动词/可点目标/红字 exit 码/耗时/可滚输出/Diff 卡）。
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

    match entry {
        WorkLogEntry::Thinking {
            text,
            estimated_tokens,
            duration_ms,
            finished,
            ..
        } => {
            let toggle_id = entry_id.clone();
            let title_el: AnyElement = if !*finished {
                ShimmerText::new(t("agentSession", "thinkingRunning"))
                    .id(SharedString::from(format!("think-shimmer-{entry_id}-{row_ix}")))
                    .text_size(typo.xs_size())
                    .text_color(tokens.text_muted)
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
                div().flex_1().truncate().child(label).into_any_element()
            };

            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "wl-think-{entry_id}-{row_ix}-{entry_ix}"
                        )))
                        .px(px(6.0))
                        .py(px(3.0))
                        .rounded(px(5.0))
                        .cursor_pointer()
                        .hover(move |s| s.bg(tokens.hover_bg))
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .text_size(typo.xs_size())
                        .text_color(tokens.text_muted)
                        .child(icon(ICON_BRAIN, 13.0, tokens.text_muted))
                        .child(div().flex_1().min_w_0().child(title_el))
                        .child(icon(
                            if is_detail_open {
                                ICON_CHEVRON_DOWN
                            } else {
                                ICON_CHEVRON_RIGHT
                            },
                            11.0,
                            tokens.text_muted,
                        ))
                        .on_click(move |_, _window, cx| {
                            view.update(cx, |this, cx| this.toggle_expanded(&toggle_id, cx));
                        }),
                )
                .when(is_detail_open && !text.trim().is_empty(), |el| {
                    el.child(
                        div()
                            .ml(px(18.0))
                            .p(px(10.0))
                            .rounded(px(8.0))
                            .bg(tokens.code_bg)
                            .border_1()
                            .border_color(tokens.code_border)
                            .text_size(typo.xs_size())
                            .line_height(relative(1.5))
                            .text_color(tokens.text_muted)
                            .child(truncate_display(text, 4000)),
                    )
                })
                .into_any_element()
        }

        WorkLogEntry::Tool {
            category,
            verb,
            target,
            is_mono_target,
            clickable_path,
            input_json,
            output_text,
            file_diff,
            status,
            exit_code,
            duration_ms,
            ..
        } => {
            let toggle_id = entry_id.clone();
            let has_detail =
                !input_json.is_empty() || !output_text.is_empty() || file_diff.is_some();
            let icon_color = match status {
                ToolStatus::Running => ui::color_ai_working(),
                ToolStatus::WaitingApproval => tokens.attention,
                ToolStatus::Failed => tokens.error,
                ToolStatus::Completed | ToolStatus::Denied | ToolStatus::Interrupted => {
                    tokens.text_muted
                }
            };
            let non_zero_exit = exit_code.filter(|&c| c != 0);
            let full_cmd = if *category == ToolCategory::Shell {
                extract_shell_command_from_input(input_json).or_else(|| {
                    (!target.is_empty()).then(|| target.clone())
                })
            } else {
                None
            };
            let output_full_key = format!("output-full:{entry_id}");
            let show_full_output = expanded.contains(&output_full_key);
            let output_char_len = output_text.chars().count();
            let output_truncated = output_char_len > TOOL_OUTPUT_PREVIEW_CHARS && !show_full_output;

            let target_el: Option<AnyElement> = if target.is_empty() {
                None
            } else if let Some(raw_path) = clickable_path.clone() {
                let abs = resolve_file_in_cwd(cwd, &raw_path);
                let label_div = div()
                    .truncate()
                    .text_size(typo.xxs_size())
                    .text_color(tokens.text_muted)
                    .child(target.clone());
                Some(
                    div()
                        .id(SharedString::from(format!(
                            "wl-target-{entry_id}-{row_ix}-{entry_ix}"
                        )))
                        .flex_1()
                        .min_w(px(0.0))
                        .cursor_pointer()
                        .hover(move |s| s.underline().text_color(tokens.text_strong))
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
                        .child(if *is_mono_target {
                            ui::mono(label_div)
                        } else {
                            label_div
                        })
                        .into_any_element(),
                )
            } else {
                let t_el = div()
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .text_size(typo.xxs_size())
                    .text_color(tokens.text_muted)
                    .child(target.clone());
                Some(
                    if *is_mono_target {
                        ui::mono(t_el)
                    } else {
                        t_el
                    }
                    .into_any_element(),
                )
            };

            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "wl-tool-{entry_id}-{row_ix}-{entry_ix}"
                        )))
                        .w_full()
                        .px(px(6.0))
                        .py(px(3.0))
                        .rounded(px(5.0))
                        .when(has_detail, |el| {
                            el.cursor_pointer().hover(move |s| s.bg(tokens.hover_bg))
                        })
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .text_size(typo.xs_size())
                        .child(icon(tool_category_icon(*category), 14.0, icon_color))
                        .child(
                            div()
                                .flex_none()
                                .text_color(if *status == ToolStatus::Failed {
                                    tokens.error
                                } else {
                                    tokens.text_body
                                })
                                .child(verb.clone()),
                        )
                        .children(target_el)
                        .when(target.is_empty(), |el| el.child(div().flex_1()))
                        .when_some(file_diff.as_ref(), |el, diff| {
                            el.child(
                                ui::mono(div())
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .text_size(typo.xxs_size())
                                    .child(
                                        div()
                                            .text_color(ui::diff_add_text())
                                            .child(format!("+{}", diff.added_lines)),
                                    )
                                    .child(
                                        div()
                                            .text_color(ui::diff_del_text())
                                            .child(format!("−{}", diff.removed_lines)),
                                    ),
                            )
                        })
                        .when_some(non_zero_exit, |el, code| {
                            el.child(
                                ui::mono(div())
                                    .flex_none()
                                    .px(px(4.5))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .bg(ui::diff_del_bg())
                                    .text_size(typo.xxs_size())
                                    .text_color(tokens.error)
                                    .child(tr!("agentSession", "exitCode", code = code)),
                            )
                        })
                        .when_some(duration_ms.filter(|&d| d > 0), |el, ms| {
                            el.child(
                                ui::mono(div())
                                    .flex_none()
                                    .text_size(typo.xxs_size())
                                    .text_color(tokens.text_subtle)
                                    .child(format_tool_duration(ms)),
                            )
                        })
                        .child(render_tool_status_badge(*status, tokens))
                        .when(has_detail, |el| {
                            el.child(icon(
                                if is_detail_open {
                                    ICON_CHEVRON_DOWN
                                } else {
                                    ICON_CHEVRON_RIGHT
                                },
                                11.0,
                                tokens.text_muted,
                            ))
                        })
                        .when(has_detail, |el| {
                            let view = view.clone();
                            el.on_click(move |_, _window, cx| {
                                view.update(cx, |this, cx| {
                                    this.toggle_expanded(&toggle_id, cx);
                                });
                            })
                        }),
                )
                .when(is_detail_open, |el| {
                    let cache_key = format!("tool-diff:{entry_id}");
                    let cached_diff = diff_cache.get(&cache_key).cloned();
                    let full_key_click = output_full_key.clone();
                    let view_full = view.clone();
                    el.child(
                        div()
                            .ml(px(18.0))
                            .flex()
                            .flex_col()
                            .gap(px(5.0))
                            .when_some(file_diff.as_ref(), |d, diff| {
                                d.child(render_inline_diff_card(
                                    &cache_key,
                                    diff,
                                    cwd,
                                    copied_msg_id,
                                    cached_diff,
                                    tokens,
                                    typo,
                                    view.clone(),
                                ))
                            })
                            .when_some(full_cmd, |d, cmd| {
                                d.child(
                                    ui::mono(div())
                                        .w_full()
                                        .px(px(10.0))
                                        .py(px(7.0))
                                        .rounded(px(7.0))
                                        .bg(tokens.code_header_bg)
                                        .border_1()
                                        .border_color(tokens.code_border)
                                        .text_size(typo.code_size())
                                        .line_height(relative(1.45))
                                        .text_color(tokens.text_strong)
                                        .child(format!("$ {cmd}")),
                                )
                            })
                            .when(
                                !input_json.is_empty()
                                    && file_diff.is_none()
                                    && *category != ToolCategory::Shell,
                                |d| {
                                    d.child(
                                        ui::mono(div())
                                            .p(px(8.0))
                                            .rounded(px(7.0))
                                            .bg(tokens.code_bg)
                                            .border_1()
                                            .border_color(tokens.code_border)
                                            .text_size(typo.xxs_size())
                                            .line_height(relative(1.45))
                                            .text_color(tokens.text_muted)
                                            .child(truncate_display(input_json, 2000)),
                                    )
                                },
                            )
                            .when(!output_text.is_empty(), |d| {
                                let rendered_text = if output_truncated {
                                    truncate_display(output_text, TOOL_OUTPUT_PREVIEW_CHARS)
                                } else {
                                    output_text.clone()
                                };
                                d.child(
                                    div()
                                        .w_full()
                                        .rounded(px(7.0))
                                        .bg(tokens.code_bg)
                                        .border_1()
                                        .border_color(tokens.code_border)
                                        .overflow_hidden()
                                        .flex()
                                        .flex_col()
                                        .child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "wl-out-scroll-{entry_id}-{row_ix}-{entry_ix}"
                                                )))
                                                .max_h(px(256.0))
                                                .overflow_y_scroll()
                                                .p(px(8.0))
                                                .child(
                                                    ui::mono(div())
                                                        .text_size(typo.xxs_size())
                                                        .line_height(relative(1.45))
                                                        .text_color(tokens.text_muted)
                                                        .child(rendered_text),
                                                ),
                                        )
                                        .when(output_truncated, |box_el| {
                                            box_el.child(
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "wl-out-full-{entry_id}-{row_ix}-{entry_ix}"
                                                    )))
                                                    .px(px(8.0))
                                                    .py(px(5.0))
                                                    .border_t_1()
                                                    .border_color(tokens.code_border)
                                                    .cursor_pointer()
                                                    .hover(move |s| s.bg(tokens.hover_bg))
                                                    .text_size(typo.xxs_size())
                                                    .text_color(tokens.link)
                                                    .child(t("agentSession", "showFullOutput"))
                                                    .on_click(move |_, _window, cx| {
                                                        view_full.update(cx, |this, cx| {
                                                            this.toggle_expanded(
                                                                &full_key_click,
                                                                cx,
                                                            );
                                                        });
                                                    }),
                                            )
                                        }),
                                )
                            }),
                    )
                })
                .into_any_element()
        }
    }
}

fn extract_shell_command_from_input(input_json: &str) -> Option<String> {
    let val = serde_json::from_str::<serde_json::Value>(input_json).ok()?;
    for key in ["command", "CommandLine", "cmd"] {
        if let Some(s) = val.get(key).and_then(serde_json::Value::as_str)
            && !s.trim().is_empty()
        {
            return Some(s.trim().to_string());
        }
    }
    None
}

fn render_tool_status_badge(status: ToolStatus, tokens: ChatTokens) -> AnyElement {
    match status {
        ToolStatus::Running => StatusDot::new(StatusKind::AiWorking)
            .size(px(7.0))
            .into_any_element(),
        ToolStatus::WaitingApproval => icon(ICON_ALERT, 11.5, tokens.attention).into_any_element(),
        ToolStatus::Failed => icon(ICON_CLOSE, 11.5, tokens.error).into_any_element(),
        ToolStatus::Denied => icon(ICON_CLOSE, 11.0, tokens.text_muted).into_any_element(),
        // 被 Stop 截断：不是失败，灰色停止标记
        ToolStatus::Interrupted => icon(ICON_STOP, 9.0, tokens.text_muted).into_any_element(),
        ToolStatus::Completed => div().into_any_element(),
    }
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
                if let WorkLogEntry::Tool { verb, .. } = &entries[2] {
                    assert_eq!(verb, "ai-memory / memory_query");
                } else {
                    panic!("expected mcp tool");
                }
                if let WorkLogEntry::Tool { target, .. } = &entries[3] {
                    assert_eq!(target, "docs/plans/design.md");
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
        let work_logs = rows
            .iter()
            .filter(|r| matches!(r, TimelineRow::WorkLog { .. }))
            .count();
        assert_eq!(work_logs, 1, "子代理正文被工作过程段吸收，不把它拆成两段");
        assert!(rows.iter().any(|r| matches!(
            r,
            TimelineRow::SubagentSummary { subagents, .. }
                if subagents[0].output_preview == "SUB final words"
        )));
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
        let row = build_work_log_row(1, 0, false, &items, Path::new("/repo"), false, false)
            .expect("work log");
        let TimelineRow::WorkLog { failure_suffix, .. } = row else {
            panic!("expected WorkLog");
        };
        assert_eq!(
            failure_suffix,
            format_tool_run_failure_suffix(2, 1, false),
            "两次失败（含被拒）+ 一次中断"
        );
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
            },
            TimelineItem::SystemNotice {
                id: "approved-tc-ping".into(),
                level: mt_app_core::agent_session::NoticeLevel::Info,
                text: "Allowed Bash".into(),
                notice_kind: Default::default(),
                details: None,
                action: None,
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
