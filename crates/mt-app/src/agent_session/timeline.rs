//! 时间线扁平化投影与 T3 Code 风格极简渲染。
//!
//! 设计原则：
//! - **居中阅读列（`max-w: 780px`）**：宽屏两侧完全留白透出主题包背景图，窄屏自适应。
//! - **无框极简 Work Log**：将连续的思考与工具调用（Read/Search/Bash/Edit/MCP/Agent）
//!   聚合为单一可折叠工作日志流——历史回合默认收起为一行柔和摘要，活跃回合最多展示最近 6 条
//!   无框微行（`MAX_VISIBLE_WORK_LOG = 6`），点击任意条再就地展开半透明输出/Diff。
//! - **右对齐紧凑用户气泡 + 无框左对齐 AI Markdown 正文 + 极简回合脚注**：
//!   取消丑陋的全宽 `Turn #1` 分割线与满屏灰砖块。
//! - **100% 单色矢量图标**：零 Windows 彩色 Emoji。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, App, Context, Entity, InteractiveElement, IntoElement, ObjectFit, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, StyledImage as _, div, img,
    prelude::FluentBuilder as _, px, relative,
};
use gpui_component::ActiveTheme as _;
use gpui_component::text::{TextView, TextViewStyle};
use mt_app_core::agent_session::{
    AgentThreadState, InlineFileDiff, MessageAttachment, NoticeLevel, PlanStep, PlanStepStatus,
    TimelineItem, ToolCategory, ToolStatus, TurnDiffRef, TurnStatus, split_streaming_markdown,
};
use mt_ui::icons::{StatusDot, StatusKind};

use crate::file_viewer::{
    CodeCopyFeedback, code_copy_actions, reserve_code_actions_space, sanitize_session_markdown,
};
use crate::i18n::{t, tr};
use crate::ui;

use super::AgentSessionView;
use super::icons::{
    CONTENT_MAX_W, ICON_ALERT, ICON_CHECK, ICON_CHEVRON_DOWN, ICON_CHEVRON_RIGHT, ICON_CLOSE,
    ICON_COPY, ICON_DIFF, ICON_FILE, ICON_IMAGE, ICON_PLAN, ICON_REWIND, ICON_SPARKLE, SurfaceTone,
    icon, tool_category_icon,
};

/// 活跃回合 Work Log 默认最多直接展示的最近步骤数（对标 T3 Code，防刷屏）。
const MAX_VISIBLE_WORK_LOG: usize = 6;

/// 供 `gpui::list` 变高虚拟化消费的扁平时间线行。
#[derive(Clone, Debug)]
pub(super) enum TimelineRow {
    UserBubble {
        id: String,
        text: String,
        attachments: Vec<MessageAttachment>,
    },
    WorkLog {
        key: String,
        is_active: bool,
        entries: Vec<WorkLogEntry>,
        summary_detail: String,
        edited_diffs: Vec<EditedFileSummary>,
    },
    MarkdownBlock {
        key: String,
        content: SharedString,
        copy_ix: usize,
    },
    StreamingTail {
        content: SharedString,
        in_code_fence: bool,
    },
    PlanCard {
        steps: Vec<PlanStep>,
    },
    SystemNotice {
        id: String,
        level: NoticeLevel,
        text: String,
    },
    TurnFooter {
        seq: u64,
        status: TurnStatus,
        duration_ms: Option<u64>,
        cost_usd: Option<f64>,
        has_diff: bool,
        can_rewind: bool,
        assistant_copy_text: Option<String>,
    },
}

#[derive(Clone, Debug)]
pub(super) struct EditedFileSummary {
    pub entry_id: String,
    pub display_path: String,
    pub raw_path: String,
    pub added_lines: usize,
    pub removed_lines: usize,
}

#[derive(Clone, Debug)]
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
        verb: String,
        target: String,
        is_mono_target: bool,
        input_json: String,
        output_text: String,
        file_diff: Option<InlineFileDiff>,
        status: ToolStatus,
    },
}

impl WorkLogEntry {
    fn id(&self) -> &str {
        match self {
            Self::Thinking { id, .. } | Self::Tool { id, .. } => id,
        }
    }
}

/// 将 `AgentThreadState` 投影为 T3 Code 风格的扁平行列表。
pub(super) fn project_rows(state: &AgentThreadState) -> Vec<TimelineRow> {
    let mut rows = Vec::new();
    let mut copy_ix = 0usize;
    let total_turns = state.turns.len();
    let cwd = &state.cwd;

    for (turn_idx, turn) in state.turns.iter().enumerate() {
        let is_last_turn = turn_idx + 1 == total_turns;
        let turn_in_progress = turn.status == TurnStatus::InProgress;
        let items = &turn.items;
        let mut i = 0usize;
        let mut seg_idx = 0usize;
        let mut assistant_texts: Vec<&str> = Vec::new();

        while i < items.len() {
            if is_work_log_item(&items[i]) {
                let start = i;
                while i < items.len() && is_work_log_item(&items[i]) {
                    i += 1;
                }
                let seg_items = &items[start..i];
                let is_active = is_last_turn && turn_in_progress && i == items.len();
                let row = build_work_log_row(turn.seq, seg_idx, is_active, seg_items, cwd);
                rows.push(row);
                seg_idx += 1;
                continue;
            }

            match &items[i] {
                TimelineItem::UserMessage {
                    id,
                    text,
                    attachments,
                } => {
                    rows.push(TimelineRow::UserBubble {
                        id: id.clone(),
                        text: text.clone(),
                        attachments: attachments.clone(),
                    });
                }
                TimelineItem::AssistantText {
                    id,
                    markdown,
                    finished,
                } => {
                    if !markdown.trim().is_empty() {
                        assistant_texts.push(markdown.as_str());
                    }
                    let split = split_streaming_markdown(markdown, *finished);
                    for (bidx, blk) in split.frozen.into_iter().enumerate() {
                        let sanitized = sanitize_session_markdown(&blk);
                        rows.push(TimelineRow::MarkdownBlock {
                            key: format!("{}-{}-{}-{}", state.id.as_str(), id, bidx, blk.len()),
                            content: SharedString::from(sanitized),
                            copy_ix,
                        });
                        copy_ix += 1;
                    }
                    if !split.tail.is_empty() {
                        rows.push(TimelineRow::StreamingTail {
                            content: SharedString::from(split.tail),
                            in_code_fence: split.tail_in_code_fence,
                        });
                    }
                }
                TimelineItem::Plan { steps, .. } => {
                    rows.push(TimelineRow::PlanCard {
                        steps: steps.clone(),
                    });
                }
                TimelineItem::SystemNotice { id, level, text } => {
                    rows.push(TimelineRow::SystemNotice {
                        id: id.clone(),
                        level: *level,
                        text: text.clone(),
                    });
                }
                TimelineItem::Thinking { .. } | TimelineItem::ToolCall { .. } => {}
            }
            i += 1;
        }

        let duration_ms = turn
            .completed_at_ms
            .and_then(|end| end.checked_sub(turn.started_at_ms))
            .filter(|&d| d > 0)
            .map(|d| d as u64);
        let has_diff = turn.turn_diff.is_some();
        let can_rewind = matches!(turn.turn_diff, Some(TurnDiffRef::GitCheckpoint { .. }));
        let assistant_copy_text = (!assistant_texts.is_empty()).then(|| assistant_texts.join("\n\n"));

        // 仅当回合已有非用户回复内容、有差异/花费、或非正常结束/运行中时展示极简脚注
        let show_footer = turn_in_progress
            || has_diff
            || turn.cost_usd.is_some()
            || assistant_copy_text.is_some()
            || matches!(turn.status, TurnStatus::Interrupted | TurnStatus::Failed);
        if show_footer {
            rows.push(TimelineRow::TurnFooter {
                seq: turn.seq,
                status: turn.status,
                duration_ms,
                cost_usd: turn.cost_usd,
                has_diff,
                can_rewind,
                assistant_copy_text,
            });
        }
    }

    rows
}

fn is_work_log_item(item: &TimelineItem) -> bool {
    matches!(
        item,
        TimelineItem::Thinking { .. } | TimelineItem::ToolCall { .. }
    )
}

fn build_work_log_row(
    turn_seq: u64,
    seg_idx: usize,
    is_active: bool,
    items: &[TimelineItem],
    cwd: &Path,
) -> TimelineRow {
    let mut entries = Vec::with_capacity(items.len());
    let mut edited_diffs = Vec::new();
    let mut cmd_count = 0usize;
    let mut read_count = 0usize;
    let mut search_count = 0usize;
    let mut edit_count = 0usize;
    let mut agent_count = 0usize;
    let mut mcp_count = 0usize;
    let mut other_count = 0usize;

    for it in items {
        match it {
            TimelineItem::Thinking {
                id,
                text,
                estimated_tokens,
                duration_ms,
                finished,
            } => {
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
            } => {
                match category {
                    ToolCategory::Shell => cmd_count += 1,
                    ToolCategory::Read => read_count += 1,
                    ToolCategory::Search => search_count += 1,
                    ToolCategory::Edit => edit_count += 1,
                    ToolCategory::Subagent => agent_count += 1,
                    ToolCategory::Mcp => mcp_count += 1,
                    ToolCategory::Other => other_count += 1,
                }
                let (verb, target, is_mono_target) =
                    format_tool_action(*category, name, summary, cwd);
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
                    verb,
                    target,
                    is_mono_target,
                    input_json: input_json.clone(),
                    output_text: output_text.clone(),
                    file_diff: file_diff.clone(),
                    status: *status,
                });
            }
            _ => {}
        }
    }

    let mut parts: Vec<String> = Vec::new();
    if edit_count > 0 {
        parts.push(format!("{edit_count} edit"));
    }
    if cmd_count > 0 {
        parts.push(format!("{cmd_count} cmd"));
    }
    if agent_count > 0 {
        parts.push(format!("{agent_count} agent"));
    }
    if read_count > 0 {
        parts.push(format!("{read_count} read"));
    }
    if search_count > 0 {
        parts.push(format!("{search_count} search"));
    }
    if mcp_count > 0 {
        parts.push(format!("{mcp_count} mcp"));
    }
    if other_count > 0 && parts.is_empty() {
        parts.push(format!("{other_count} tool"));
    }

    TimelineRow::WorkLog {
        key: format!("worklog-{turn_seq}-{seg_idx}"),
        is_active,
        entries,
        summary_detail: parts.join(" · "),
        edited_diffs,
    }
}

/// 将原始工具名与摘要规整为 T3 Code 风格的清爽人类可读动作行。
fn format_tool_action(
    category: ToolCategory,
    name: &str,
    summary: &str,
    cwd: &Path,
) -> (String, String, bool) {
    let clean_summary = summary.trim();
    if let Some(rest) = name.strip_prefix("mcp__") {
        let pretty = rest.replace("__", " / ");
        return (pretty, clean_summary.to_string(), false);
    }
    match category {
        ToolCategory::Shell => ("Ran".to_string(), clean_summary.to_string(), true),
        ToolCategory::Read => (
            "Read".to_string(),
            shorten_path_for_cwd(clean_summary, cwd),
            true,
        ),
        ToolCategory::Edit => {
            let verb = if name.eq_ignore_ascii_case("write") {
                "Wrote"
            } else {
                "Edited"
            };
            (
                verb.to_string(),
                shorten_path_for_cwd(clean_summary, cwd),
                true,
            )
        }
        ToolCategory::Search => ("Searched".to_string(), clean_summary.to_string(), false),
        ToolCategory::Subagent => ("Agent".to_string(), clean_summary.to_string(), false),
        ToolCategory::Mcp => (name.to_string(), clean_summary.to_string(), false),
        ToolCategory::Other => (name.to_string(), clean_summary.to_string(), false),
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
    // 兼容 Windows 大小写与斜杠差异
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

/// 会话正文 Markdown 排版样式（透明背景 + 半透明玻璃代码块，对标 T3 Code 舒适行距）。
pub(super) fn session_markdown_style(tone: SurfaceTone, cx: &mut App) -> TextViewStyle {
    let mut code_block = gpui::StyleRefinement::default();
    {
        let text = &mut code_block.text;
        text.font_size = Some(ui::font_px(12.2).into());
        text.line_height = Some(relative(1.52));
    }
    code_block.background = Some(tone.code_bg.into());
    let code_block = reserve_code_actions_space(code_block);
    TextViewStyle {
        highlight_theme: cx.theme().highlight_theme.clone(),
        is_dark: cx.theme().mode.is_dark(),
        heading_base_font_size: ui::font_px(13.5),
        paragraph_gap: gpui::rems(0.62),
        code_block,
        inline_code: gpui::HighlightStyle {
            color: Some(ui::accent()),
            background_color: Some(tone.pill_bg),
            ..Default::default()
        },
        ..Default::default()
    }
    .heading_font_size(|level, base| match level {
        1 => base * 1.32,
        2 => base * 1.18,
        3 => base * 1.08,
        _ => base,
    })
}

/// 居中阅读列包装：外层完全透明，内层限制最大宽 `CONTENT_MAX_W`。
fn centered(child: impl IntoElement) -> gpui::Div {
    div()
        .w_full()
        .flex()
        .justify_center()
        .px(px(24.0))
        .child(div().w_full().max_w(px(CONTENT_MAX_W)).child(child))
}

/// 渲染单行扁平时间线条目。
#[allow(clippy::too_many_arguments)]
pub(super) fn render_row(
    row: &TimelineRow,
    ix: usize,
    cwd: &Path,
    tone: SurfaceTone,
    expanded: &HashSet<String>,
    code_copy: &Entity<CodeCopyFeedback>,
    text_style: &TextViewStyle,
    cx: &mut Context<AgentSessionView>,
) -> AnyElement {
    match row {
        TimelineRow::UserBubble {
            id,
            text,
            attachments,
        } => {
            let copy_text = text.clone();
            let bubble = div()
                .max_w(px(620.0))
                .px(px(14.0))
                .py(px(10.0))
                .rounded(px(14.0))
                .bg(tone.user_bubble_bg)
                .border_1()
                .border_color(tone.border_card)
                .flex()
                .flex_col()
                .gap(px(6.0))
                .when(!attachments.is_empty(), |el| {
                    el.child(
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
                                            .border_color(tone.border_soft)
                                            .bg(tone.pill_bg)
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
                                            .bg(tone.pill_bg)
                                            .border_1()
                                            .border_color(tone.border_soft)
                                            .flex()
                                            .items_center()
                                            .gap(px(5.0))
                                            .text_size(ui::font_px(11.0))
                                            .text_color(ui::text_secondary())
                                            .child(icon(ICON_IMAGE, 12.0, ui::text_muted()))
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
                                        .bg(tone.pill_bg)
                                        .border_1()
                                        .border_color(tone.border_soft)
                                        .flex()
                                        .items_center()
                                        .gap(px(5.0))
                                        .text_size(ui::font_px(11.0))
                                        .text_color(ui::text_secondary())
                                        .child(icon(ICON_FILE, 12.0, ui::accent()))
                                        .child(format!("@{label}"))
                                        .into_any_element()
                                }
                            })),
                    )
                })
                .when(!text.is_empty(), |el| {
                    el.child(
                        div()
                            .text_size(ui::font_px(13.5))
                            .line_height(relative(1.55))
                            .text_color(ui::text_primary())
                            .child(text.clone()),
                    )
                });

            centered(
                div()
                    .w_full()
                    .pt(px(16.0))
                    .pb(px(10.0))
                    .flex()
                    .justify_end()
                    .items_end()
                    .gap(px(6.0))
                    .when(!copy_text.is_empty(), |el| {
                        el.child(
                            div()
                                .id(SharedString::from(format!("copy-user-{id}-{ix}")))
                                .p(px(4.0))
                                .rounded(px(5.0))
                                .opacity(0.45)
                                .cursor_pointer()
                                .hover(move |s| s.opacity(1.0).bg(tone.hover_bg))
                                .child(icon(ICON_COPY, 12.0, ui::text_muted()))
                                .on_click(move |_, _window, cx| {
                                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                        copy_text.clone(),
                                    ));
                                }),
                        )
                    })
                    .child(bubble),
            )
            .into_any_element()
        }

        TimelineRow::WorkLog {
            key,
            is_active,
            entries,
            summary_detail,
            edited_diffs,
        } => render_work_log(
            key,
            *is_active,
            entries,
            summary_detail,
            edited_diffs,
            ix,
            cwd,
            tone,
            expanded,
            cx,
        ),

        TimelineRow::MarkdownBlock {
            key,
            content,
            copy_ix,
        } => centered(
            div()
                .w_full()
                .py(px(4.0))
                .text_size(ui::font_px(13.5))
                .line_height(relative(1.62))
                .text_color(ui::text_primary())
                .child(
                    TextView::markdown(SharedString::from(key.clone()), content.clone())
                        .style(text_style.clone())
                        .selectable(true)
                        .code_block_actions(code_copy_actions(code_copy, *copy_ix)),
                ),
        )
        .into_any_element(),

        TimelineRow::StreamingTail {
            content,
            in_code_fence,
        } => centered(
            div()
                .w_full()
                .py(px(4.0))
                .child(
                    div()
                        .w_full()
                        .when(*in_code_fence, |el| {
                            ui::mono(el)
                                .p(px(10.0))
                                .rounded(px(8.0))
                                .bg(tone.code_bg)
                                .border_1()
                                .border_color(tone.border_soft)
                                .text_size(ui::font_px(12.2))
                                .line_height(relative(1.52))
                        })
                        .when(!*in_code_fence, |el| {
                            el.text_size(ui::font_px(13.5))
                                .line_height(relative(1.62))
                        })
                        .text_color(ui::text_primary())
                        .child(content.clone()),
                ),
        )
        .into_any_element(),

        TimelineRow::PlanCard { steps } => {
            let done_count = steps
                .iter()
                .filter(|s| s.status == PlanStepStatus::Completed)
                .count();
            centered(
                div()
                    .w_full()
                    .my(px(6.0))
                    .p(px(12.0))
                    .rounded(px(10.0))
                    .bg(tone.card_bg)
                    .border_1()
                    .border_color(tone.border_card)
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .text_size(ui::font_px(12.0))
                                    .text_color(ui::text_primary())
                                    .child(icon(ICON_PLAN, 13.0, ui::accent()))
                                    .child(t("agentSession", "planTitle")),
                            )
                            .child(
                                div()
                                    .text_size(ui::font_px(11.0))
                                    .text_color(ui::text_muted())
                                    .child(format!("{done_count}/{}", steps.len())),
                            ),
                    )
                    .children(steps.iter().map(|step| {
                        let (mark_el, color) = match step.status {
                            PlanStepStatus::Completed => (
                                icon(ICON_CHECK, 12.0, ui::color_success()).into_any_element(),
                                ui::text_secondary(),
                            ),
                            PlanStepStatus::InProgress => (
                                StatusDot::new(StatusKind::AiWorking)
                                    .size(px(8.0))
                                    .into_any_element(),
                                ui::text_primary(),
                            ),
                            PlanStepStatus::Pending => (
                                div()
                                    .w(px(6.0))
                                    .h(px(6.0))
                                    .mx(px(3.0))
                                    .rounded_full()
                                    .border_1()
                                    .border_color(ui::text_muted())
                                    .into_any_element(),
                                ui::text_muted(),
                            ),
                        };
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .text_size(ui::font_px(12.5))
                            .text_color(color)
                            .child(mark_el)
                            .child(div().flex_1().child(step.label.clone()))
                    })),
            )
            .into_any_element()
        }

        TimelineRow::SystemNotice { id, level, text } => {
            let (stripe, fg, needs_relogin) = match level {
                NoticeLevel::Info => (ui::border_strong(), ui::text_secondary(), false),
                NoticeLevel::Warning => (ui::color_warning(), ui::color_warning(), false),
                NoticeLevel::Error => (ui::color_error(), ui::color_error(), false),
                NoticeLevel::AuthRequired => (ui::color_attention(), ui::color_attention(), true),
            };
            centered(
                div()
                    .w_full()
                    .my(px(4.0))
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .bg(tone.card_bg)
                    .border_l_2()
                    .border_color(stripe)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .items_center()
                            .gap(px(7.0))
                            .text_size(ui::font_px(12.0))
                            .text_color(fg)
                            .child(icon(ICON_ALERT, 13.0, fg))
                            .child(text.clone()),
                    )
                    .when(needs_relogin, |el| {
                        el.child(
                            div()
                                .id(SharedString::from(format!("relogin-{id}-{ix}")))
                                .px(px(10.0))
                                .py(px(4.0))
                                .rounded(px(6.0))
                                .bg(ui::accent())
                                .text_size(ui::font_px(11.5))
                                .text_color(gpui::white())
                                .cursor_pointer()
                                .hover(|s| s.opacity(0.9))
                                .child(t("agentSession", "relogin"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.trigger_relogin(window, cx);
                                })),
                        )
                    }),
            )
            .into_any_element()
        }

        TimelineRow::TurnFooter {
            seq,
            status,
            duration_ms,
            cost_usd,
            has_diff,
            can_rewind,
            assistant_copy_text,
        } => {
            let seq_val = *seq;
            let status_badge = match status {
                TurnStatus::InProgress => Some((
                    t("agentSession", "turnRunning"),
                    ui::color_ai_working(),
                    true,
                )),
                TurnStatus::Interrupted => Some((
                    t("agentSession", "turnInterrupted"),
                    ui::text_muted(),
                    false,
                )),
                TurnStatus::Failed => {
                    Some((t("agentSession", "turnFailed"), ui::color_error(), false))
                }
                TurnStatus::Completed => None,
            };
            let dur_str = duration_ms.map(format_duration);

            centered(
                div()
                    .w_full()
                    .pt(px(4.0))
                    .pb(px(14.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .text_size(ui::font_px(11.0))
                            .text_color(ui::text_muted())
                            .when_some(status_badge, |el, (label, color, pulse)| {
                                el.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(5.0))
                                        .text_color(color)
                                        .when(pulse, |d| {
                                            d.child(
                                                StatusDot::new(StatusKind::AiWorking)
                                                    .size(px(7.0)),
                                            )
                                        })
                                        .child(label),
                                )
                            })
                            .when_some(dur_str, |el, d| el.child(d))
                            .when_some(*cost_usd, |el, c| {
                                el.child(format!("${c:.4}"))
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .when_some(assistant_copy_text.clone(), |el, copy_str| {
                                el.child(
                                    footer_ghost_btn(
                                        format!("copy-turn-{seq_val}-{ix}"),
                                        ICON_COPY,
                                        t("agentSession", "copyMessage"),
                                        tone,
                                    )
                                    .on_click(move |_, _window, cx| {
                                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                            copy_str.clone(),
                                        ));
                                    }),
                                )
                            })
                            .when(*has_diff, |el| {
                                el.child(
                                    footer_ghost_btn(
                                        format!("turn-diff-btn-{seq_val}-{ix}"),
                                        ICON_DIFF,
                                        t("agentSession", "viewTurnDiff"),
                                        tone,
                                    )
                                    .on_click(cx.listener(move |this, _, _window, cx| {
                                        this.toggle_turn_diff_preview(seq_val, cx);
                                    })),
                                )
                            })
                            .when(*can_rewind, |el| {
                                el.child(
                                    footer_ghost_btn(
                                        format!("turn-rewind-btn-{seq_val}-{ix}"),
                                        ICON_REWIND,
                                        t("agentSession", "rewindTurn"),
                                        tone,
                                    )
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.confirm_rewind_turn(seq_val, window, cx);
                                    })),
                                )
                            }),
                    ),
            )
            .into_any_element()
        }
    }
}

/// 渲染 T3 Code 风格的极简无框 Work Log 区块。
#[allow(clippy::too_many_arguments)]
fn render_work_log(
    key: &str,
    is_active: bool,
    entries: &[WorkLogEntry],
    summary_detail: &str,
    edited_diffs: &[EditedFileSummary],
    ix: usize,
    cwd: &Path,
    tone: SurfaceTone,
    expanded: &HashSet<String>,
    cx: &mut Context<AgentSessionView>,
) -> AnyElement {
    // 活跃回合默认展开；历史回合默认折叠（点击切换 `expanded`）
    let user_toggled = expanded.contains(key);
    let is_open = if is_active { !user_toggled } else { user_toggled };
    let show_all_key = format!("{key}:all");
    let show_all = expanded.contains(&show_all_key);

    let total_steps = entries.len();
    let header_verb = if is_active {
        t("agentSession", "workLogWorking")
    } else {
        t("agentSession", "workLogWorked")
    };
    let steps_text = tr!("agentSession", "workLogSteps", count = total_steps);
    let header_title = if summary_detail.is_empty() {
        format!("{header_verb} · {steps_text}")
    } else {
        format!("{header_verb} · {steps_text} ({summary_detail})")
    };

    let toggle_key = key.to_string();

    // 决定当前可见的子步骤切片（活跃或展开后若超过上限，优先展示末尾最近 6 条 + 顶部「展开更早」按钮）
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

    centered(
        div()
            .w_full()
            .py(px(3.0))
            .flex()
            .flex_col()
            .gap(px(3.0))
            // 1. 极简无框摘要触发行（无卡片底色、无外框，悬停柔和提亮）
            .child(
                div()
                    .id(SharedString::from(format!("wl-hdr-{key}-{ix}")))
                    .px(px(6.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .hover(move |s| s.bg(tone.hover_bg))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(ui::font_px(12.0))
                    .text_color(if is_active {
                        ui::text_secondary()
                    } else {
                        ui::text_muted()
                    })
                    .child(if is_active {
                        StatusDot::new(StatusKind::AiWorking)
                            .size(px(8.0))
                            .into_any_element()
                    } else {
                        icon(
                            if is_open {
                                ICON_CHEVRON_DOWN
                            } else {
                                ICON_CHEVRON_RIGHT
                            },
                            12.0,
                            ui::text_muted(),
                        )
                        .into_any_element()
                    })
                    .child(div().flex_1().truncate().child(header_title))
                    .when(is_active, |el| {
                        el.child(icon(
                            if is_open {
                                ICON_CHEVRON_DOWN
                            } else {
                                ICON_CHEVRON_RIGHT
                            },
                            12.0,
                            ui::text_muted(),
                        ))
                    })
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        this.toggle_expanded(&toggle_key, cx);
                    })),
            )
            // 2. 折叠态下，如果本段有文件改动，仍保留极简的改动文件芯片行，一眼掌握变更
            .when(!is_open && !edited_diffs.is_empty(), |el| {
                el.child(
                    div()
                        .ml(px(12.0))
                        .pl(px(10.0))
                        .border_l_1()
                        .border_color(tone.border_soft)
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
                                .bg(tone.pill_bg)
                                .border_1()
                                .border_color(tone.border_soft)
                                .cursor_pointer()
                                .hover(move |s| s.bg(tone.hover_bg))
                                .flex()
                                .items_center()
                                .gap(px(5.0))
                                .text_size(ui::font_px(11.0))
                                .child(icon(ICON_FILE, 11.0, ui::accent()))
                                .child(
                                    ui::mono(div())
                                        .text_color(ui::text_secondary())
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
                                        .child(format!("-{}", d.removed_lines)),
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
            // 3. 展开态：极简无框左竖线活动流（绝无 25 个灰砖块！）
            .when(is_open, |el| {
                let show_all_toggle = show_all_key.clone();
                el.child(
                    div()
                        .ml(px(10.0))
                        .pl(px(12.0))
                        .py(px(2.0))
                        .border_l_1()
                        .border_color(tone.border_soft)
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .when(hidden_count > 0, |col| {
                            let key_btn = show_all_toggle.clone();
                            col.child(
                                div()
                                    .id(SharedString::from(format!("wl-more-{key}-{ix}")))
                                    .px(px(6.0))
                                    .py(px(2.5))
                                    .rounded(px(5.0))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(tone.hover_bg))
                                    .text_size(ui::font_px(11.0))
                                    .text_color(ui::text_muted())
                                    .child(tr!(
                                        "agentSession",
                                        "workLogShowEarlier",
                                        count = hidden_count
                                    ))
                                    .on_click(cx.listener(move |this, _, _window, cx| {
                                        this.toggle_expanded(&key_btn, cx);
                                    })),
                            )
                        })
                        .when(show_all && total_steps > MAX_VISIBLE_WORK_LOG, |col| {
                            let key_btn = show_all_toggle;
                            col.child(
                                div()
                                    .id(SharedString::from(format!("wl-less-{key}-{ix}")))
                                    .px(px(6.0))
                                    .py(px(2.5))
                                    .rounded(px(5.0))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(tone.hover_bg))
                                    .text_size(ui::font_px(11.0))
                                    .text_color(ui::text_muted())
                                    .child(t("agentSession", "workLogCollapseEarlier"))
                                    .on_click(cx.listener(move |this, _, _window, cx| {
                                        this.toggle_expanded(&key_btn, cx);
                                    })),
                            )
                        })
                        .children(visible_entries.iter().enumerate().map(|(eidx, entry)| {
                            render_work_log_entry(entry, ix, eidx, cwd, tone, expanded, cx)
                        })),
                )
            }),
    )
    .into_any_element()
}

/// 单条 Work Log 微行（无框透明，点击才展开半透明详情）。
fn render_work_log_entry(
    entry: &WorkLogEntry,
    row_ix: usize,
    entry_ix: usize,
    cwd: &Path,
    tone: SurfaceTone,
    expanded: &HashSet<String>,
    cx: &mut Context<AgentSessionView>,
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
            let mut label = if *finished {
                t("agentSession", "workLogThinking").to_string()
            } else {
                t("agentSession", "thinkingRunning").to_string()
            };
            if let Some(ms) = duration_ms.filter(|&d| d > 0) {
                label.push_str(&format!(" · {}", format_duration(ms)));
            } else if let Some(tok) = estimated_tokens.filter(|&n| n > 0) {
                label.push_str(&format!(" · ~{tok} tok"));
            }
            let toggle_id = entry_id.clone();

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
                        .hover(move |s| s.bg(tone.hover_bg))
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .text_size(ui::font_px(11.5))
                        .text_color(ui::text_muted())
                        .child(icon(ICON_SPARKLE, 12.0, ui::text_muted()))
                        .child(div().flex_1().truncate().child(label))
                        .child(icon(
                            if is_detail_open {
                                ICON_CHEVRON_DOWN
                            } else {
                                ICON_CHEVRON_RIGHT
                            },
                            11.0,
                            ui::text_muted(),
                        ))
                        .on_click(cx.listener(move |this, _, _window, cx| {
                            this.toggle_expanded(&toggle_id, cx);
                        })),
                )
                .when(is_detail_open && !text.trim().is_empty(), |el| {
                    el.child(
                        div()
                            .ml(px(18.0))
                            .p(px(10.0))
                            .rounded(px(8.0))
                            .bg(tone.code_bg)
                            .border_1()
                            .border_color(tone.border_soft)
                            .text_size(ui::font_px(11.5))
                            .line_height(relative(1.5))
                            .text_color(ui::text_secondary())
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
            input_json,
            output_text,
            file_diff,
            status,
            ..
        } => {
            let toggle_id = entry_id.clone();
            let has_detail = !input_json.is_empty() || !output_text.is_empty() || file_diff.is_some();
            let icon_color = match status {
                ToolStatus::Running => ui::color_ai_working(),
                ToolStatus::WaitingApproval => ui::color_attention(),
                ToolStatus::Failed => ui::color_error(),
                ToolStatus::Completed | ToolStatus::Denied => ui::text_muted(),
            };
            let cwd_owned = cwd.to_path_buf();
            let open_file_path = file_diff.as_ref().map(|d| d.file_path.clone());

            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .child(
                            div()
                                .id(SharedString::from(format!(
                                    "wl-tool-{entry_id}-{row_ix}-{entry_ix}"
                                )))
                                .flex_1()
                                .min_w(px(0.0))
                                .px(px(6.0))
                                .py(px(3.0))
                                .rounded(px(5.0))
                                .when(has_detail, |el| {
                                    el.cursor_pointer().hover(move |s| s.bg(tone.hover_bg))
                                })
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .text_size(ui::font_px(12.0))
                                .child(icon(tool_category_icon(*category), 12.0, icon_color))
                                .child(
                                    div()
                                        .flex_none()
                                        .text_color(if *status == ToolStatus::Failed {
                                            ui::color_error()
                                        } else {
                                            ui::text_secondary()
                                        })
                                        .child(verb.clone()),
                                )
                                .when(!target.is_empty(), |el| {
                                    let t_el = div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .text_size(ui::font_px(11.5))
                                        .text_color(ui::text_muted())
                                        .child(target.clone());
                                    el.child(if *is_mono_target {
                                        ui::mono(t_el)
                                    } else {
                                        t_el
                                    })
                                })
                                .when_some(file_diff.as_ref(), |el, diff| {
                                    el.child(
                                        ui::mono(div())
                                            .flex_none()
                                            .flex()
                                            .items_center()
                                            .gap(px(4.0))
                                            .text_size(ui::font_px(11.0))
                                            .child(
                                                div()
                                                    .text_color(ui::diff_add_text())
                                                    .child(format!("+{}", diff.added_lines)),
                                            )
                                            .child(
                                                div()
                                                    .text_color(ui::diff_del_text())
                                                    .child(format!("-{}", diff.removed_lines)),
                                            ),
                                    )
                                })
                                .child(render_tool_status_badge(*status))
                                .when(has_detail, |el| {
                                    el.on_click(cx.listener(move |this, _, _window, cx| {
                                        this.toggle_expanded(&toggle_id, cx);
                                    }))
                                }),
                        )
                        .when_some(open_file_path, |el, fpath| {
                            el.child(
                                div()
                                    .id(SharedString::from(format!(
                                        "wl-open-{entry_id}-{row_ix}-{entry_ix}"
                                    )))
                                    .flex_none()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(4.0))
                                    .text_size(ui::font_px(11.0))
                                    .text_color(ui::accent())
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(tone.hover_bg))
                                    .child(t("agentSession", "openFile"))
                                    .on_click(move |_, window, cx| {
                                        let abs = resolve_file_in_cwd(&cwd_owned, &fpath);
                                        let store = crate::store::AppStore::global(cx);
                                        crate::workbench_area::open_active_file(
                                            store, abs, None, window, cx,
                                        );
                                    }),
                            )
                        }),
                )
                .when(is_detail_open, |el| {
                    el.child(
                        div()
                            .ml(px(18.0))
                            .flex()
                            .flex_col()
                            .gap(px(5.0))
                            .when_some(file_diff.as_ref(), |d, diff| {
                                d.child(render_inline_diff_preview(diff, tone))
                            })
                            .when(!input_json.is_empty() && file_diff.is_none(), |d| {
                                d.child(
                                    ui::mono(div())
                                        .p(px(8.0))
                                        .rounded(px(7.0))
                                        .bg(tone.code_bg)
                                        .border_1()
                                        .border_color(tone.border_soft)
                                        .text_size(ui::font_px(11.0))
                                        .line_height(relative(1.45))
                                        .text_color(ui::text_secondary())
                                        .child(truncate_display(input_json, 2000)),
                                )
                            })
                            .when(!output_text.is_empty(), |d| {
                                d.child(
                                    ui::mono(div())
                                        .p(px(8.0))
                                        .rounded(px(7.0))
                                        .bg(tone.code_bg)
                                        .border_1()
                                        .border_color(tone.border_soft)
                                        .text_size(ui::font_px(11.0))
                                        .line_height(relative(1.45))
                                        .text_color(ui::text_secondary())
                                        .child(truncate_display(output_text, 4000)),
                                )
                            }),
                    )
                })
                .into_any_element()
        }
    }
}

fn render_tool_status_badge(status: ToolStatus) -> AnyElement {
    match status {
        ToolStatus::Running => StatusDot::new(StatusKind::AiWorking)
            .size(px(7.0))
            .into_any_element(),
        ToolStatus::WaitingApproval => icon(ICON_ALERT, 11.5, ui::color_attention()).into_any_element(),
        ToolStatus::Failed => icon(ICON_CLOSE, 11.5, ui::color_error()).into_any_element(),
        ToolStatus::Denied => icon(ICON_CLOSE, 11.0, ui::text_muted()).into_any_element(),
        ToolStatus::Completed => div().into_any_element(),
    }
}

fn footer_ghost_btn(
    id: String,
    shapes: &'static [mt_ui::icons::Shape],
    label: &'static str,
    tone: SurfaceTone,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(SharedString::from(id))
        .px(px(6.0))
        .py(px(2.5))
        .rounded(px(5.0))
        .flex()
        .items_center()
        .gap(px(4.0))
        .text_size(ui::font_px(11.0))
        .text_color(ui::text_muted())
        .cursor_pointer()
        .hover(move |s| s.bg(tone.hover_bg).text_color(ui::text_primary()))
        .child(icon(shapes, 11.5, ui::text_muted()))
        .child(label)
}

fn render_inline_diff_preview(diff: &InlineFileDiff, tone: SurfaceTone) -> AnyElement {
    let lines: Vec<&str> = diff.preview_patch.lines().take(24).collect();
    div()
        .w_full()
        .rounded(px(7.0))
        .bg(tone.code_bg)
        .border_1()
        .border_color(tone.border_soft)
        .overflow_hidden()
        .flex()
        .flex_col()
        .children(lines.into_iter().map(|line| {
            let (bg, fg) = if line.starts_with('+') && !line.starts_with("+++") {
                (ui::diff_add_bg(), ui::diff_add_text())
            } else if line.starts_with('-') && !line.starts_with("---") {
                (ui::diff_del_bg(), ui::diff_del_text())
            } else {
                (gpui::transparent_black(), ui::text_muted())
            };
            ui::mono(div())
                .w_full()
                .px(px(8.0))
                .py(px(1.5))
                .bg(bg)
                .text_size(ui::font_px(11.0))
                .text_color(fg)
                .child(line.to_string())
        }))
        .into_any_element()
}

fn format_duration(ms: u64) -> String {
    if ms < 1000 {
        return format!("{ms}ms");
    }
    let secs = ms / 1000;
    if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}m {}s", secs / 60, secs % 60)
    }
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
    fn 混合工具与思考合并为单一工作日志并规整动作路径() {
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
                },
                TimelineItem::Thinking {
                    id: "th1".into(),
                    text: "先查一下".into(),
                    estimated_tokens: Some(120),
                    duration_ms: None,
                    finished: true,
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
                },
                TimelineItem::AssistantText {
                    id: "a1".into(),
                    markdown: "分析完成。".into(),
                    finished: true,
                },
            ],
            turn_diff: None,
            cost_usd: Some(0.12),
        });

        let rows = project_rows(&st);
        // UserBubble + 单一合并 WorkLog + MarkdownBlock + TurnFooter
        assert_eq!(rows.len(), 4);
        assert!(matches!(rows[0], TimelineRow::UserBubble { .. }));
        match &rows[1] {
            TimelineRow::WorkLog {
                is_active,
                entries,
                summary_detail,
                ..
            } => {
                assert!(!is_active, "已完成回合的 WorkLog 默认非活跃（折叠态）");
                assert_eq!(entries.len(), 4);
                assert!(summary_detail.contains("1 cmd"));
                assert!(summary_detail.contains("1 mcp"));
                assert!(summary_detail.contains("1 read"));
                // 检查 MCP 名字清洗与相对路径剥离
                if let WorkLogEntry::Tool { verb, .. } = &entries[2] {
                    assert_eq!(verb, "ai-memory / memory_query");
                } else {
                    panic!("expected mcp tool");
                }
                if let WorkLogEntry::Tool { verb, target, .. } = &entries[3] {
                    assert_eq!(verb, "Read");
                    assert_eq!(target, "docs/plans/design.md");
                } else {
                    panic!("expected read tool");
                }
            }
            other => panic!("expected WorkLog, got {other:?}"),
        }
        assert!(matches!(rows[2], TimelineRow::MarkdownBlock { .. }));
        assert!(matches!(
            rows[3],
            TimelineRow::TurnFooter {
                duration_ms: Some(14_000),
                ..
            }
        ));
    }

    #[test]
    fn 透底材质主画布透明承接终端区单层背景() {
        let with_bg = SurfaceTone::resolve(true);
        assert_eq!(with_bg.canvas_bg.a, 0.0, "主画布不重复叠 bg_terminal，直接透出 TerminalArea 单层背景");
        assert_eq!(with_bg.header_bg.a, 0.0);
        assert!(with_bg.composer_bg.a < 0.5);
        assert!(with_bg.user_bubble_bg.a < 0.4);

        let solid = SurfaceTone::resolve(false);
        assert_eq!(solid.canvas_bg.a, 0.0);
    }
}
