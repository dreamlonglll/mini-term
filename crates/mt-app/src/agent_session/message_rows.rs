//! B2 消息与正文行（对齐 orca native chat 的 `NativeChatAssistantMessageRow` /
//! `NativeChatUserMessageRow` / `NativeChatWorkingStatus` / `NativeChatTurnActivityLine` /
//! `NativeChatCompactionRow` / `NativeChatDividerRow` / `NativeChatNoticeRow` / `NativeChatEventRow` /
//! `NativeChatFileCard`）。
//!
//! - 助手正文：每条 `AssistantText` 一行、稳定 key，`gpui_base::TextView` 直接渲染整段 Markdown
//!   （流式时 300ms 逐词淡入、相邻词错开 10ms、EaseOut；结束后才把已验证的文件路径变成链接）；
//! - 每回合一个操作行（复制 ✓1.5s / 回复 / 把这条消息滚到顶部 / 时间戳），挂在回合最后一段正文
//!   下面、回合进行中不出；最新回复常显，旧回复的悬停才显（绝对定位在正文下方 22px 槽内）；
//! - 用户气泡：Markdown 正文、引用条只显示首行（点了跳回原消息）、悬停 meta（复制 / 回复 /
//!   时间 / 回到此处）、发送失败行；已发附件画成文件卡 / 图片缩略图；
//! - 回合状态条紧跟在用户气泡后（零步骤回合也一样），`›` 在文字后、展开转 90°；
//! - 活动行：16px 转圈 + 正文色文案（Thinking / Working… / Stopping… / 限流倒计时 / 压缩中）；
//! - 压缩 / 清空分隔行、通知行、通用事件行。

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash as _, Hasher as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::TimeZone as _;
use gpui::{
    AnyElement, App, ClipboardItem, Entity, Hsla, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, ParentElement, SharedString, StatefulInteractiveElement, StyleRefinement,
    Styled, Window, div, linear_color_stop, linear_gradient, prelude::FluentBuilder as _, px,
    relative, rems,
};
use mt_app_core::agent_session::{
    AGENT_PASTE_FILE_PREFIX, AGENT_PASTE_FOLDER, CompactionSizes, MessageAttachment,
    MessageTimeLabel, NoticeAction, NoticeKind, NoticeLevel, ReplyQuote, TurnStatus,
    USER_MESSAGE_COLLAPSED_HEIGHT_PX, classify_message_time, clipboard_line_endings,
    estimate_pending_markdown_height, format_message_time_full, format_token_count_short,
    format_turn_elapsed, month_short_en, reply_quote_first_line, should_collapse_user_message,
};
use mt_ui::tooltip::TooltipExt as _;

use crate::i18n::{t, tr};
use crate::ui;
use mt_ui::wave::WaveExt as _;

use super::AgentSessionView;
use super::code_block::session_code_block_actions;
use super::icons::{
    ICON_BRAIN, ICON_CHECK, ICON_CIRCLE_ALERT, ICON_COPY, ICON_DIFF, ICON_FILE, ICON_FILE_TEXT,
    ICON_GIT_FORK, ICON_IMAGE, ICON_INFO, ICON_LOADER, ICON_MINIMIZE, ICON_PENCIL, ICON_PLAY,
    ICON_REPLY, ICON_REWIND, ICON_ROTATE_CCW, ICON_SCROLL_TOP, ICON_TRIANGLE_ALERT, icon,
};
use super::pulse::{shimmer_label, spin_icon};
use super::theme::{ChatTokens, ChatTypography};
use super::timeline::{
    AssistantActions, MessageMenuTarget, RowEnv, RowSegment, centered, disclosure_chevron,
    row_top_gap, show_message_context_menu, truncate_display, wrap_search_highlight,
};

/// 流式正文逐词淡入时长（orca `STREAM_FADE_MS = 300`）。
const STREAM_FADE: Duration = Duration::from_millis(300);
/// 相邻词错开（orca `STREAM_FADE_STAGGER_MS = 10`）。
const STREAM_FADE_STAGGER: Duration = Duration::from_millis(10);
/// 代码块上内边距：gpui-base 把操作条固定画在右上角（`top_2` = 8px）且按钮 24px 高，
/// 正文要从 34px 起才不被压住（orca 是 30px 头部 + 2px，见报告里的 GPUI 限制）。
pub(super) const CODE_BLOCK_TOP_PAD: f32 = 34.0;
/// 操作行按钮（20×20px 紧凑方钮，内放 14px 图标与 5px 圆角；与最新回复 20px 操作槽等高，
/// 悬停槽内从气泡底边下推 2px 起画，避免按钮底色与水波纹向上穿入气泡 / 卡片底边框）。
const CONTROL_BUTTON_PX: f32 = 20.0;
const CONTROL_BUTTON_RADIUS_PX: f32 = 5.0;
const CONTROL_ICON_PX: f32 = 14.0;
/// 按钮里 14px 图标相对按钮边缘的留白，用于把最边缘的图标（以及 `px(3)` 的时间戳）视觉对齐消息边界。
const CONTROL_EDGE_ALIGN_PX: f32 = (CONTROL_BUTTON_PX - CONTROL_ICON_PX) * 0.5;
/// 悬停操作行里按钮与上方气泡 / 卡片底边的呼吸缝（放在外层槽的 `pt` 上，槽本身紧贴 `top(100%)`
/// 无缝桥接悬停 hitbox，鼠标从消息移向按钮不留死区）。
const HOVER_CONTROLS_TOP_GAP_PX: f32 = 2.0;
/// 悬停操作行外层槽高（2px 上缝 + 20px 按钮 = 22px）。
const HOVER_CONTROLS_SLOT_PX: f32 = HOVER_CONTROLS_TOP_GAP_PX + CONTROL_BUTTON_PX;
/// 带悬停操作行的行外层额外底部留白：与下一行整档 `row_top_gap`（16px）合计 24px，
/// 20px 按钮落在 `[2px, 22px]`，上下各有 2px 呼吸缝，既不穿上方底边也不压下一行。
const HOVER_CONTROLS_EXTRA_BOTTOM_PX: f32 = 8.0;

/// 消息正文的 gpui-base Markdown 样式（一帧算一次，按行挑）。
#[derive(Clone)]
pub(super) struct MessageStyles {
    /// 助手正文（正文色）。
    pub body: gpui_base::TextViewStyle,
    /// 助手正文，代码块自动换行。
    pub body_wrapped: gpui_base::TextViewStyle,
    /// 用户气泡（强调色）。
    pub user: gpui_base::TextViewStyle,
}

impl MessageStyles {
    pub fn new(tokens: ChatTokens, typo: ChatTypography) -> Self {
        Self {
            body: message_markdown_style(tokens, typo, tokens.text_body, false),
            body_wrapped: message_markdown_style(tokens, typo, tokens.text_body, true),
            user: message_markdown_style(tokens, typo, tokens.user_bubble_text, false),
        }
    }
}

fn all_corners(radius: f32) -> gpui::CornersRefinement<gpui::AbsoluteLength> {
    gpui::CornersRefinement {
        top_left: Some(px(radius).into()),
        top_right: Some(px(radius).into()),
        bottom_right: Some(px(radius).into()),
        bottom_left: Some(px(radius).into()),
    }
}

/// orca `native-chat-markdown.css` 的元素样式：链接 / 选区色、行内代码 1px 边框 + 圆角、段距 10px、
/// 表格 0.93em 且单元格最小 72px、代码块 8px 圆角描边。代码高亮走全局 `TextViewDefaults`
/// （与组件主题同一套高亮配色）。
pub(super) fn message_markdown_style(
    tokens: ChatTokens,
    typo: ChatTypography,
    foreground: Hsla,
    wrap_code: bool,
) -> gpui_base::TextViewStyle {
    let mut code_block = StyleRefinement::default();
    code_block.text.font_size = Some(typo.code_size().into());
    code_block.text.line_height = Some(relative(1.54));
    if wrap_code {
        code_block.text.white_space = Some(gpui::WhiteSpace::Normal);
    }
    code_block.background = Some(tokens.code_bg.into());
    code_block.border_widths = gpui::EdgesRefinement {
        top: Some(px(1.0).into()),
        right: Some(px(1.0).into()),
        bottom: Some(px(1.0).into()),
        left: Some(px(1.0).into()),
    };
    code_block.border_color = Some(tokens.code_border);
    code_block.corner_radii = all_corners(tokens.code_radius);
    code_block.padding.top = Some(px(CODE_BLOCK_TOP_PAD).into());
    code_block.padding.left = Some(px(14.0).into());
    code_block.padding.right = Some(px(14.0).into());
    code_block.padding.bottom = Some(px(12.0).into());

    let mut table = StyleRefinement {
        corner_radii: all_corners(tokens.control_radius),
        ..Default::default()
    };
    table.text.font_size = Some(px(typo.body_px * 0.93).into());
    let table_head = StyleRefinement::default()
        .bg(tokens.muted_bg)
        .text_color(tokens.text_strong);
    let table_cell = StyleRefinement::default().min_w(px(72.0));

    // 行内代码：orca `rounded-[5px] border px-[0.3em] py-[0.1em]`，字号
    // `var(--chat-inline-code-ratio)` = 代码字号 / 正文字号 em，即在正文里就是「代码文字大小」
    // 那一档（设置页说明写的就是它管行内代码；12-10 E2E：此前跟着正文字号走）
    let mut inline_code = StyleRefinement::default()
        .bg(tokens.inline_code_bg)
        .border_1()
        .border_color(tokens.inline_code_border)
        .px(px(4.0))
        .py(px(1.0));
    inline_code.corner_radii = all_corners((tokens.control_radius - 1.0).max(0.0));
    inline_code.text.font_size = Some(typo.code_size().into());

    let body = typo.body_size();
    gpui_base::TextViewStyle::default()
        .with_foreground(foreground)
        .with_muted_foreground(tokens.text_muted)
        .with_link(tokens.link)
        .with_selection(tokens.selection_bg)
        .with_code_background(tokens.code_bg)
        .with_border(tokens.border_soft)
        .with_paragraph_gap(rems(0.625))
        .with_heading(move |level| {
            let scale = match level {
                1 => 1.29,
                2 => 1.14,
                3 => 1.07,
                _ => 1.0,
            };
            StyleRefinement::default().text_size(body * scale)
        })
        .with_code_block(code_block)
        .with_table(table)
        .with_table_head(table_head)
        .with_table_cell(table_cell)
        .with_table_row_hover(tokens.row_hover_bg)
        .with_inline_code(gpui::HighlightStyle {
            color: Some(tokens.text_strong),
            background_color: Some(tokens.inline_code_bg),
            ..Default::default()
        })
        .with_inline_code_style(inline_code)
        .with_dark(tokens.is_dark)
}

/// 流式正文的淡入策略：新到的字 300ms 从透明到实色，逐词错开 10ms，EaseOut。
/// `TextViewState` 比的是渲染后的文字，追加只淡入新词，整段替换（定稿 linkify）直接显示。
pub(super) fn stream_motion() -> gpui_base::TextViewMotion {
    gpui_base::TextViewMotion::default()
        .with_stream_fade(STREAM_FADE)
        .with_stream_fade_stagger(STREAM_FADE_STAGGER)
        .with_stream_fade_easing(gpui_base::Easing::EaseOut)
}

/// 正文里的链接：`mt-file:` 打开工作区文件，http(s) 走系统浏览器，其余不动。
/// 会话消息里链接点击要用的上下文（相对路径的基准、失败 toast 挂在哪个项目下）。
/// `TextView::on_link_click` 要求 `Send + Sync`，所以只放纯数据。
#[derive(Clone, Debug, Default)]
pub(super) struct MessageLinkCtx {
    pub cwd: PathBuf,
    pub project_id: String,
    pub title: String,
}

/// 消息里的链接被点（R3#36 / #37）：不带修饰键的单击弹动作菜单（打开 / 默认程序 / 定位 /
/// 复制路径），带修饰键直接打开、Shift 走默认程序；解析不了 / 不存在时 toast。见 `link_menu`。
pub(super) fn open_message_link(
    href: &SharedString,
    ev: &gpui::ClickEvent,
    ctx: &MessageLinkCtx,
    window: &mut Window,
    cx: &mut App,
) {
    super::link_menu::handle_message_link_click(href, ev, ctx, window, cx);
}

/// 一条消息的代码块交互作用域（换行开关按消息记，键用消息 id 的哈希，行号变了也不串）。
pub(super) fn code_scope(message_id: &str) -> usize {
    let mut hasher = DefaultHasher::new();
    message_id.hash(&mut hasher);
    hasher.finish() as usize
}

fn month_label(month: u32) -> String {
    match mt_i18n::locale() {
        mt_i18n::Locale::Zh => month.to_string(),
        _ => month_short_en(month).to_string(),
    }
}

/// 消息时间戳：(行内短文案, 悬停完整时间)。今天只显时间、昨天、今年带月日、往年带年份
/// （orca `native-chat-message-time.ts`）。
pub(super) fn message_time_text(ts_ms: i64) -> Option<(String, String)> {
    if ts_ms <= 0 {
        return None;
    }
    let local = chrono::Local
        .timestamp_millis_opt(ts_ms)
        .single()?
        .naive_local();
    let now = chrono::Local::now().naive_local();
    let short = match classify_message_time(local, now) {
        MessageTimeLabel::Today { time } => time,
        MessageTimeLabel::Yesterday { time } => {
            tr!("agentSession", "messageTimeYesterday", time = time)
        }
        MessageTimeLabel::ThisYear { month, day, time } => tr!(
            "agentSession",
            "messageTimeDate",
            month = month_label(month),
            day = day,
            time = time
        ),
        MessageTimeLabel::Earlier {
            year,
            month,
            day,
            time,
        } => tr!(
            "agentSession",
            "messageTimeDateYear",
            year = year,
            month = month_label(month),
            day = day,
            time = time
        ),
    };
    Some((short, format_message_time_full(local)))
}

/// orca `NativeChatMessageTimestamp`：xs 弱色、不换行，悬停给完整时间。
fn message_timestamp(
    id: String,
    ts_ms: i64,
    tokens: ChatTokens,
    typo: ChatTypography,
) -> Option<AnyElement> {
    let (short, full) = message_time_text(ts_ms)?;
    Some(
        div()
            .id(SharedString::from(id))
            .flex_none()
            .px(px(3.0))
            .whitespace_nowrap()
            .text_size(typo.xs_size())
            .text_color(tokens.text_subtle)
            .tip(full)
            .child(short)
            .into_any_element(),
    )
}

/// 操作行 / 用户 meta 的方形图标钮（20×20px、5px 圆角、14px 图标，弱色，悬停 accent 底）。
fn control_btn(
    id: String,
    shapes: &'static [mt_ui::icons::Shape],
    tip: impl Into<SharedString>,
    fg: Hsla,
    tokens: ChatTokens,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(SharedString::from(id))
        .flex_none()
        .size(px(CONTROL_BUTTON_PX))
        .rounded(px(CONTROL_BUTTON_RADIUS_PX))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |s| s.bg(tokens.hover_bg))
        .wave_rounded(px(CONTROL_BUTTON_RADIUS_PX))
        .tip(tip)
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            gpui_component::GlobalState::suppress_text_selection(cx)
        })
        .child(icon(shapes, CONTROL_ICON_PX, fg))
}

fn copy_to_clipboard(text: &str, cx: &mut App) {
    let text = clipboard_line_endings(text, cfg!(windows)).into_owned();
    cx.write_to_clipboard(ClipboardItem::new_string(text));
}

/// 跳转落点：被引用的消息跳过去后描 1.5s 的环（orca `NATIVE_CHAT_ROW_LANDING_RING`：
/// `-inset-1 rounded-md ring-2 ring-ring`）。环是挂在行（`group` 那一层）里的绝对定位覆盖层，
/// 不改行高（虚拟列表量过的高度不用重测）。
///
/// `controls_below`：这一行的操作行悬停才出、落在下方 22px 的槽里（旧回复、用户消息）。
/// 操作行露出来时（悬停所在行，或复制后常显 `controls_shown`）环的下边跟着下移、把它圈进来，
/// 不从按钮中间横穿（orca `hover:after:-bottom-4`；12-10 E2E：环的下边压在操作行上）。这里的
/// 操作槽是 2px 上缝 + 20px 按钮（占 2–22px），下移到 24px 留 2px 余量完整圈住按钮与水波纹。
fn landing_ring(
    landing: bool,
    group: &SharedString,
    controls_below: bool,
    controls_shown: bool,
    tokens: ChatTokens,
) -> Option<AnyElement> {
    const INSET: f32 = -4.0;
    const AROUND_CONTROLS: f32 = -(HOVER_CONTROLS_SLOT_PX + 2.0);
    landing.then(|| {
        div()
            .absolute()
            .top(px(INSET))
            .left(px(INSET))
            .right(px(INSET))
            .bottom(px(if controls_below && controls_shown {
                AROUND_CONTROLS
            } else {
                INSET
            }))
            .when(controls_below, |el| {
                el.group_hover(group.clone(), |s| s.bottom(px(AROUND_CONTROLS)))
            })
            .rounded(px(6.0))
            .border_2()
            .border_color(tokens.ring)
            .into_any_element()
    })
}

/// 从视图级 Markdown 缓存取托管 `TextView`；若尚在首次异步解析中，返回保守占位高度，
/// 防止首帧 `TextView` 坍缩成 0px 导致列表倒推闪现顶部内容。
pub(super) fn cached_text_view(
    id: SharedString,
    text: &SharedString,
    cache: Option<&super::markdown_cache::MarkdownCacheHandle>,
    content_width_px: f32,
    typo: ChatTypography,
    cx: &mut App,
) -> (gpui_base::TextView, Option<f32>) {
    match cache {
        Some(cache) => {
            let (state, pending) = cache.ensure(&id, text, cx);
            let min_h = pending.then(|| {
                estimate_pending_markdown_height(
                    text.as_str(),
                    content_width_px,
                    typo.body_size().as_f32(),
                    typo.body_line_height().as_f32(),
                )
            });
            (gpui_base::TextView::new(&state), min_h)
        }
        None => (gpui_base::TextView::markdown(id, text.clone()), None),
    }
}

/// 如有首次异步解析占位高度，用匿名 `div` 套一层 `min_h`（不带 `ElementId`，不影响子树路径）。
pub(super) fn finish_markdown_element(tv: gpui_base::TextView, min_h: Option<f32>) -> AnyElement {
    match min_h {
        Some(h) if h > 0.0 => div().w_full().min_h(px(h)).child(tv).into_any_element(),
        _ => tv.into_any_element(),
    }
}

// ─────────────────────────────── 助手正文 ───────────────────────────────

/// 一条助手正文（orca `NativeChatAssistantMessageRow`）：整段 Markdown + 可选的回合操作行。
#[allow(clippy::too_many_arguments)]
pub(super) fn render_assistant_message(
    key: &str,
    message_id: &str,
    content: &SharedString,
    segments: Option<&[RowSegment]>,
    raw_markdown: &str,
    actions: Option<&AssistantActions>,
    fork_seq: Option<u64>,
    compact_top: bool,
    ix: usize,
    search_match: Option<bool>,
    env: &RowEnv<'_>,
    view: Entity<AgentSessionView>,
    cx: &mut App,
) -> AnyElement {
    let tokens = env.tokens;
    let typo = env.typo;
    let scope = code_scope(message_id);
    let wrap = env.code_feedback.read(cx).any_wrapped_in_scope(scope);
    let style = if wrap {
        env.md.body_wrapped.clone()
    } else {
        env.md.body.clone()
    };
    let group = SharedString::from(format!("asst-msg-{message_id}"));
    let markdown = |id: SharedString, text: &SharedString, cx: &mut App| -> AnyElement {
        let (tv, min_h) = cached_text_view(
            id,
            text,
            env.markdown_cache,
            env.markdown_content_width_px,
            typo,
            cx,
        );
        let tv = tv
            .style(style.clone())
            // 数学公式（R3#41）：`$…$` / `$$…$$`
            .markdown_extensions(super::math::MATH_EXTENSIONS.clone())
            .selectable(true)
            .motion(stream_motion())
            .code_block_actions(session_code_block_actions(
                env.code_feedback,
                scope,
                tokens,
                Some(group.clone()),
            ))
            .on_link_click({
                let link_ctx = env.link_ctx.clone();
                move |href, ev, window, cx| open_message_link(href, ev, &link_ctx, window, cx)
            });
        finish_markdown_element(tv, min_h)
    };
    // 有独占一行的图片：文字段与图片组交替（R3#20），否则整段一个 TextView
    let body = match segments {
        Some(segments) => div()
            .w_full()
            .flex()
            .flex_col()
            .children(segments.iter().enumerate().map(|(i, seg)| match seg {
                RowSegment::Markdown(text) => {
                    markdown(SharedString::from(format!("{key}-seg{i}")), text, cx)
                }
                RowSegment::Images(images) => super::chat_images::render_image_group(
                    &format!("{key}-seg{i}"),
                    images,
                    tokens,
                    typo,
                    view.clone(),
                ),
                RowSegment::Mermaid { code, fence } => super::chat_images::render_mermaid(
                    &format!("{key}-seg{i}"),
                    code,
                    markdown(SharedString::from(format!("{key}-seg{i}-src")), fence, cx),
                    tokens,
                    typo,
                    view.clone(),
                ),
            }))
            .into_any_element(),
        None => markdown(SharedString::from(key.to_string()), content, cx),
    };

    let menu_target = MessageMenuTarget {
        author: "assistant",
        raw_text: raw_markdown.to_string(),
        message_id: Some(message_id.to_string()),
        rewind: None,
        chat_busy: env.chat_busy,
        fork_seq,
    };
    let view_menu = view.clone();
    let cwd_menu = env.cwd.to_path_buf();
    let controls = actions.map(|actions| {
        render_agent_controls(
            key,
            message_id,
            raw_markdown,
            actions,
            fork_seq,
            &group,
            ix,
            env,
            view,
        )
    });
    // 旧回复的操作行悬停才出、在正文下方的空隙里；最新回复的操作行在流里，环本来就圈着它
    let has_hover_controls = actions.is_some_and(|a| !a.is_latest);
    let ring = landing_ring(
        env.landing_key == Some(key),
        &group,
        has_hover_controls,
        env.copied_msg_id == Some(format!("asst:{message_id}").as_str()),
        tokens,
    );
    let message = div()
        .id(SharedString::from(format!("asst-msg-{message_id}-{ix}")))
        .when(has_hover_controls, |el| {
            el.debug_selector(|| "asst-hover-host".into())
        })
        .group(group)
        .relative()
        .w_full()
        .when_some(tokens.assistant_surface_bg, |el, bg| {
            el.px(px(14.0))
                .py(px(10.0))
                .rounded(px(tokens.card_radius))
                .bg(bg)
                .when_some(tokens.assistant_surface_border, |el, border| {
                    el.border_1().border_color(border)
                })
        })
        .text_size(typo.body_size())
        .line_height(typo.body_line_height())
        .text_color(tokens.text_body)
        .on_mouse_down(
            MouseButton::Right,
            move |ev: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                show_message_context_menu(
                    ev.position,
                    &menu_target,
                    &cwd_menu,
                    view_menu.clone(),
                    window,
                    cx,
                );
            },
        )
        .child(body)
        .children(controls)
        .children(ring);

    centered(
        typo,
        div()
            .w_full()
            .pt(row_top_gap(ix, compact_top))
            .when(has_hover_controls, |el| {
                el.pb(px(HOVER_CONTROLS_EXTRA_BOTTOM_PX))
            })
            .child(wrap_search_highlight(message, search_match, tokens)),
    )
    .into_any_element()
}

/// 每回合一个的操作行（orca `NativeChatAgentControls`）：复制 · 回复 · Fork · 滚到顶部 · 时间戳。
/// 最新回复常显（20px、左移 3px、间距 4px）；旧回复的绝对定位在正文下方 22px 槽（2px 上缝 + 20px 按钮），悬停才显。
#[allow(clippy::too_many_arguments)]
fn render_agent_controls(
    row_key: &str,
    message_id: &str,
    raw_markdown: &str,
    actions: &AssistantActions,
    fork_seq: Option<u64>,
    group: &SharedString,
    ix: usize,
    env: &RowEnv<'_>,
    view: Entity<AgentSessionView>,
) -> AnyElement {
    let tokens = env.tokens;
    let typo = env.typo;
    let faint = tokens.text_subtle;
    let copy_id = format!("asst:{message_id}");
    let is_copied = env.copied_msg_id == Some(copy_id.as_str());
    let copy_text = raw_markdown.to_string();
    let reply_text = raw_markdown.to_string();
    let reply_mid = message_id.to_string();
    let scroll_key = row_key.to_string();

    let buttons = div()
        .flex()
        .items_center()
        .gap(px(4.0))
        .child({
            let view = view.clone();
            control_btn(
                format!("asst-copy-{message_id}-{ix}"),
                if is_copied { ICON_CHECK } else { ICON_COPY },
                if is_copied {
                    t("agentSession", "copied")
                } else {
                    t("agentSession", "copyMessage")
                },
                if is_copied { tokens.success } else { faint },
                tokens,
            )
            .when(!actions.is_latest, |el| {
                el.debug_selector(|| "asst-hover-copy-btn".into())
            })
            .on_click(move |_, _window, cx| {
                copy_to_clipboard(&copy_text, cx);
                view.update(cx, |this, cx| this.mark_message_copied(copy_id.clone(), cx));
            })
        })
        .children((!env.read_only).then(|| {
            let view = view.clone();
            control_btn(
                format!("asst-reply-{message_id}-{ix}"),
                ICON_REPLY,
                t("agentSession", "replyMessage"),
                faint,
                tokens,
            )
            .on_click(move |_, window, cx| {
                view.update(cx, |this, cx| {
                    this.start_reply_quote(
                        "assistant".into(),
                        reply_text.clone(),
                        Some(reply_mid.clone()),
                        window,
                        cx,
                    );
                });
            })
        }))
        .children(fork_seq.map(|seq| {
            render_fork_action(
                format!("asst-fork-{message_id}-{ix}"),
                seq,
                env,
                view.clone(),
            )
        }))
        .child({
            let view = view.clone();
            control_btn(
                format!("asst-top-{message_id}-{ix}"),
                ICON_SCROLL_TOP,
                t("agentSession", "scrollMessageToTop"),
                faint,
                tokens,
            )
            .on_click(move |_, _window, cx| {
                view.update(cx, |this, cx| this.scroll_row_to_top(&scroll_key, cx));
            })
        })
        .children(actions.timestamp_ms.and_then(|ts| {
            message_timestamp(format!("asst-time-{message_id}-{ix}"), ts, tokens, typo)
        }));

    if actions.is_latest {
        div()
            .h(px(CONTROL_BUTTON_PX))
            .mt(px(6.0))
            .ml(px(-CONTROL_EDGE_ALIGN_PX))
            .flex()
            .items_center()
            .child(buttons)
            .into_any_element()
    } else {
        div()
            .id(SharedString::from(format!("asst-ctl-{message_id}-{ix}")))
            .debug_selector(|| "asst-hover-controls".into())
            .absolute()
            .left(px(-CONTROL_EDGE_ALIGN_PX))
            .right_0()
            .top(relative(1.0))
            .pt(px(HOVER_CONTROLS_TOP_GAP_PX))
            .h(px(HOVER_CONTROLS_SLOT_PX))
            .flex()
            .items_center()
            .opacity(if is_copied { 1.0 } else { 0.0 })
            .group_hover(group.clone(), |s| s.opacity(1.0))
            .hover(|s| s.opacity(1.0))
            .child(buttons)
            .into_any_element()
    }
}

/// 操作行里的 Fork 钮（orca `NativeChatForkAction`）：24px GitFork；这一条正在分叉时换成转圈，
/// 别的回合正在分叉时置灰（tooltip「Forking this chat…」）。
fn render_fork_action(
    id: String,
    turn_seq: u64,
    env: &RowEnv<'_>,
    view: Entity<AgentSessionView>,
) -> AnyElement {
    let tokens = env.tokens;
    let pending = env.fork_pending;
    let tip = if pending.is_some() {
        t("agentSession", "forkPending")
    } else {
        t("agentSession", "forkTooltip")
    };
    if pending == Some(turn_seq) {
        return div()
            .id(SharedString::from(id))
            .flex_none()
            .size(px(CONTROL_BUTTON_PX))
            .flex()
            .items_center()
            .justify_center()
            .tip(tip)
            .child(spin_icon(
                ICON_LOADER,
                CONTROL_ICON_PX,
                tokens.text_subtle,
                Duration::from_millis(900),
            ))
            .into_any_element();
    }
    let btn = control_btn(id, ICON_GIT_FORK, tip, tokens.text_subtle, tokens);
    if pending.is_some() {
        return btn.opacity(0.5).cursor_default().into_any_element();
    }
    btn.on_click(move |_, window, cx| {
        view.update(cx, |this, cx| this.fork_from_turn(turn_seq, window, cx));
    })
    .into_any_element()
}

/// 分叉会话继承历史之后的分隔线（orca `NativeChatForkedFromRow`）：两侧细线，中间是胶囊
/// 「⑂ Forked from **源会话名** ›」，点了打开源会话；源会话已不在时只写「Forked from another chat」。
pub(super) fn render_forked_from_row(
    source_id: &str,
    source_title: &str,
    source_forked: bool,
    source_missing: bool,
    compact_top: bool,
    env: &RowEnv<'_>,
    view: Entity<AgentSessionView>,
) -> AnyElement {
    let tokens = env.tokens;
    let typo = env.typo;
    let rule = || {
        div()
            .flex_1()
            .min_w(px(24.0))
            .h(px(1.0))
            .bg(tokens.border_soft)
    };
    let middle = if source_missing {
        div()
            .text_size(typo.xs_size())
            .text_color(tokens.text_subtle)
            .child(t("agentSession", "forkedFromUnknown"))
            .into_any_element()
    } else {
        let name = if source_forked {
            tr!("agentSession", "forkMarkedName", name = source_title)
        } else {
            source_title.to_string()
        };
        let sid = source_id.to_string();
        div()
            .id("agent-forked-from")
            .min_w_0()
            .max_w(relative(0.8))
            .flex()
            .items_center()
            .gap(px(6.0))
            .px(px(10.0))
            .py(px(4.0))
            .rounded_full()
            .border_1()
            .border_color(tokens.border_soft)
            .bg(tokens.chip_bg)
            .hover(move |s| s.bg(tokens.chip_hover_bg))
            .cursor_pointer()
            .wave_full()
            .text_size(typo.xs_size())
            .text_color(tokens.text_subtle)
            .child(icon(ICON_GIT_FORK, 14.0, tokens.text_subtle))
            .child(div().flex_none().child(t("agentSession", "forkedFrom")))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(tokens.text_body)
                    .child(name),
            )
            .child(div().flex_none().child("›"))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                gpui_component::GlobalState::suppress_text_selection(cx)
            })
            .on_click(move |_, window, cx| {
                view.update(cx, |this, cx| this.open_fork_source(&sid, window, cx));
            })
            .into_any_element()
    };
    super::timeline::centered(
        typo,
        div()
            .w_full()
            .pt(if compact_top { px(8.0) } else { px(16.0) })
            .pb(px(8.0))
            .flex()
            .items_center()
            .gap(px(12.0))
            .child(rule())
            .child(middle)
            .child(rule()),
    )
    .into_any_element()
}

// ─────────────────────────────── 用户气泡 ───────────────────────────────

/// 用户消息（orca `NativeChatUserMessageRow`）：右对齐气泡、Markdown 正文、引用条、附件、
/// 悬停 meta（复制 · 回复 · 时间 · 回到此处）、投递失败行。
#[allow(clippy::too_many_arguments)]
pub(super) fn render_user_bubble(
    key: &str,
    id: &str,
    message_id: &str,
    turn_seq: u64,
    can_rewind: bool,
    text: &str,
    content: &SharedString,
    attachments: &[MessageAttachment],
    reply_to: Option<&ReplyQuote>,
    timestamp_ms: i64,
    send_failed: Option<&str>,
    compact_top: bool,
    ix: usize,
    search_match: Option<bool>,
    env: &RowEnv<'_>,
    view: Entity<AgentSessionView>,
    cx: &mut App,
) -> AnyElement {
    let tokens = env.tokens;
    let typo = env.typo;
    let faint = tokens.text_subtle;
    let expand_key = format!("user-full:{id}");
    let collapsible = should_collapse_user_message(text);
    let is_expanded = !collapsible || env.expanded.contains(&expand_key);
    let copy_id = format!("user:{id}");
    let is_copied = env.copied_msg_id == Some(copy_id.as_str());
    let group = SharedString::from(format!("user-row-{id}"));
    // 发送中 / 运行中不给「回到此处」（orca：sending 时隐藏，忙时禁用）
    let show_rewind = !env.chat_busy && !env.read_only && send_failed.is_none();

    let quote_chip = reply_to.and_then(|q| {
        let first = reply_quote_first_line(&q.excerpt)?.to_string();
        let jump = q.message_id.clone();
        let full = q.excerpt.clone();
        let view = view.clone();
        Some(
            div()
                .id(SharedString::from(format!("user-quote-{id}-{ix}")))
                .max_w_full()
                .flex()
                .items_center()
                .gap(px(5.0))
                .text_size(typo.xs_size())
                .text_color(tokens.text_muted)
                .when(jump.is_some(), |el| {
                    el.px(px(4.0))
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .hover(move |s| s.text_color(tokens.text_strong))
                        .wave_rounded(px(4.0))
                })
                .tip(truncate_display(&full, 600))
                .child(icon(ICON_REPLY, 12.0, faint))
                .child(div().min_w_0().truncate().child(first))
                .when_some(jump, |el, mid| {
                    el.on_click(move |_, _window, cx| {
                        cx.stop_propagation();
                        view.update(cx, |this, cx| this.jump_to_message(&mid, cx));
                    })
                }),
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
                .text_color(tokens.user_bubble_text)
                .child({
                    let md_id = SharedString::from(format!("user-md-{key}"));
                    let (tv, min_h) = cached_text_view(
                        md_id,
                        content,
                        env.markdown_cache,
                        (env.markdown_content_width_px * 0.8).max(200.0),
                        typo,
                        cx,
                    );
                    let tv = tv
                        .style(env.md.user.clone())
                        .selectable(true)
                        .on_link_click({
                            let link_ctx = env.link_ctx.clone();
                            move |href, ev, window, cx| {
                                open_message_link(href, ev, &link_ctx, window, cx)
                            }
                        });
                    finish_markdown_element(tv, min_h)
                }),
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

    let toggle = collapsible.then(|| {
        let toggle_k = expand_key.clone();
        let view = view.clone();
        div()
            .id(SharedString::from(format!("user-toggle-{id}-{ix}")))
            .self_end()
            .text_size(typo.xs_size())
            .text_color(tokens.text_muted)
            .px(px(4.0))
            .rounded(px(4.0))
            .cursor_pointer()
            .hover(move |s| s.text_color(tokens.text_strong))
            .wave_rounded(px(4.0))
            .child(if is_expanded {
                t("agentSession", "collapseMessage")
            } else {
                t("agentSession", "expandMessage")
            })
            .on_click(move |_, _window, cx| {
                view.update(cx, |this, cx| this.toggle_expanded(&toggle_k, cx));
            })
    });

    let user_style = tokens.user_style;
    let is_bubble = matches!(user_style, mt_ui::theme_bridge::ChatUserStyle::Bubble);
    let is_stripe = matches!(user_style, mt_ui::theme_bridge::ChatUserStyle::Stripe);
    let bubble = div()
        .debug_selector(|| "user-bubble-box".into())
        .relative()
        .when(is_bubble, |el| el.max_w(relative(0.8)))
        .when(!is_bubble, |el| el.w_full())
        .min_w_0()
        .when(is_stripe, |el| {
            el.overflow_hidden().pl(px(16.0)).pr(px(14.0)).py(px(10.0))
        })
        .when(!is_stripe, |el| el.px(px(14.0)).py(px(10.0)))
        .rounded(px(tokens.bubble_radius))
        .bg(tokens.user_bubble_bg)
        .border_1()
        .border_color(tokens.user_bubble_border)
        .flex()
        .flex_col()
        .gap(px(6.0))
        .when(is_stripe, |el| {
            el.child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(px(3.0))
                    .bg(tokens.user_stripe_accent),
            )
        })
        .children(quote_chip)
        .when(!attachments.is_empty(), |el| {
            el.child(render_sent_attachments(
                id,
                attachments,
                ix,
                env,
                view.clone(),
            ))
        })
        .when(!text.is_empty(), |el| el.child(text_body))
        .children(toggle);

    // 悬停 meta：绝对定位在气泡下方的 22px 槽（2px 上缝 + 20px 按钮，不占气泡本体高度），
    // 外层顶边无缝贴合气泡底边以桥接悬停 hitbox，按钮底色与水波纹从底边下方 2px 起画不穿模
    let meta = {
        let copy_text = text.to_string();
        let reply_text = text.to_string();
        let reply_mid = message_id.to_string();
        let view_copy = view.clone();
        let view_reply = view.clone();
        let view_rw = view.clone();
        div()
            .id(SharedString::from(format!("user-meta-{id}-{ix}")))
            .debug_selector(|| "user-hover-meta".into())
            .absolute()
            .right(px(-CONTROL_EDGE_ALIGN_PX))
            .top(relative(1.0))
            .pt(px(HOVER_CONTROLS_TOP_GAP_PX))
            .h(px(HOVER_CONTROLS_SLOT_PX))
            .flex()
            .items_center()
            .justify_end()
            .gap(px(2.0))
            .opacity(if is_copied { 1.0 } else { 0.0 })
            .group_hover(group.clone(), |s| s.opacity(1.0))
            .hover(|s| s.opacity(1.0))
            .when(!text.is_empty(), |el| {
                el.child(
                    control_btn(
                        format!("user-copy-{id}-{ix}"),
                        if is_copied { ICON_CHECK } else { ICON_COPY },
                        if is_copied {
                            t("agentSession", "copied")
                        } else {
                            t("agentSession", "copyMessage")
                        },
                        if is_copied { tokens.success } else { faint },
                        tokens,
                    )
                    .debug_selector(|| "user-hover-copy-btn".into())
                    .on_click(move |_, _window, cx| {
                        copy_to_clipboard(&copy_text, cx);
                        view_copy
                            .update(cx, |this, cx| this.mark_message_copied(copy_id.clone(), cx));
                    }),
                )
                .children((!env.read_only).then(|| {
                    control_btn(
                        format!("user-reply-{id}-{ix}"),
                        ICON_REPLY,
                        t("agentSession", "replyMessage"),
                        faint,
                        tokens,
                    )
                    .on_click(move |_, window, cx| {
                        view_reply.update(cx, |this, cx| {
                            this.start_reply_quote(
                                "user".into(),
                                reply_text.clone(),
                                Some(reply_mid.clone()),
                                window,
                                cx,
                            );
                        });
                    })
                }))
            })
            .children(message_timestamp(
                format!("user-time-{id}-{ix}"),
                timestamp_ms,
                tokens,
                typo,
            ))
            .when(show_rewind, |el| {
                el.child(
                    control_btn(
                        format!("user-rewind-{id}-{ix}"),
                        ICON_REWIND,
                        t("agentSession", "rewindToHere"),
                        faint,
                        tokens,
                    )
                    .on_click(move |_, _window, cx| {
                        view_rw.update(cx, |this, cx| {
                            this.open_rewind_here_dialog(turn_seq, can_rewind, cx);
                        });
                    }),
                )
            })
    };

    let failed_line =
        send_failed.map(|err| render_send_failed_line(id, turn_seq, err, ix, env, view.clone()));

    let menu_target = MessageMenuTarget {
        author: "user",
        raw_text: text.to_string(),
        message_id: Some(message_id.to_string()),
        rewind: (send_failed.is_none()).then_some((turn_seq, can_rewind)),
        chat_busy: env.chat_busy,
        fork_seq: None,
    };
    let view_menu = view.clone();
    let cwd_menu = env.cwd.to_path_buf();
    let ring = landing_ring(
        env.landing_key == Some(key),
        &group,
        send_failed.is_none(),
        is_copied,
        tokens,
    );
    let row = div()
        .id(SharedString::from(format!("user-row-{id}-{ix}")))
        .group(group)
        .relative()
        .w_full()
        .flex()
        .flex_col()
        .when(is_bubble, |el| el.items_end())
        .when(!is_bubble, |el| el.items_stretch())
        .on_mouse_down(
            MouseButton::Right,
            move |ev: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                show_message_context_menu(
                    ev.position,
                    &menu_target,
                    &cwd_menu,
                    view_menu.clone(),
                    window,
                    cx,
                );
            },
        )
        .child(bubble)
        .children(failed_line)
        .when(send_failed.is_none(), |el| el.child(meta))
        .children(ring);

    centered(
        typo,
        div()
            .w_full()
            .pt(row_top_gap(ix, compact_top))
            .when(send_failed.is_none(), |el| {
                el.pb(px(HOVER_CONTROLS_EXTRA_BOTTOM_PX))
            })
            .child(wrap_search_highlight(row, search_match, tokens)),
    )
    .into_any_element()
}

/// 投递失败行（orca 发送状态行）：气泡下方右对齐，红色「Message not sent」（悬停看原因）
/// + 重试 + 编辑。
fn render_send_failed_line(
    id: &str,
    turn_seq: u64,
    err: &str,
    ix: usize,
    env: &RowEnv<'_>,
    view: Entity<AgentSessionView>,
) -> AnyElement {
    let tokens = env.tokens;
    let typo = env.typo;
    let link_btn = |key: &str, shapes: &'static [mt_ui::icons::Shape], label: &'static str| {
        div()
            .id(SharedString::from(format!("send-failed-{key}-{id}-{ix}")))
            .flex()
            .items_center()
            .gap(px(4.0))
            .px(px(4.0))
            .rounded(px(4.0))
            .cursor_pointer()
            .text_color(tokens.text_muted)
            .hover(move |s| s.bg(tokens.hover_bg).text_color(tokens.text_strong))
            .wave_rounded(px(4.0))
            .child(icon(shapes, 12.0, tokens.text_muted))
            .child(label)
    };
    let view_retry = view.clone();
    let view_edit = view;
    div()
        .mt(px(4.0))
        .flex()
        .items_center()
        .gap(px(6.0))
        .text_size(typo.xs_size())
        .child(
            div()
                .id(SharedString::from(format!("send-failed-label-{id}-{ix}")))
                .flex()
                .items_center()
                .gap(px(4.0))
                .text_color(tokens.error)
                .tip(truncate_display(err, 600))
                .child(icon(ICON_CIRCLE_ALERT, 12.0, tokens.error))
                .child(t("agentSession", "messageNotSent")),
        )
        .child(
            link_btn("retry", ICON_ROTATE_CCW, t("agentSession", "retryTurn")).on_click(
                move |_, window, cx| {
                    view_retry.update(cx, |this, cx| this.retry_unsent_turn(turn_seq, window, cx));
                },
            ),
        )
        .child(
            link_btn("edit", ICON_PENCIL, t("agentSession", "queueEdit")).on_click(
                move |_, window, cx| {
                    view_edit.update(cx, |this, cx| this.edit_unsent_turn(turn_seq, window, cx));
                },
            ),
        )
        .into_any_element()
}

/// 已发送的附件（orca `NativeChatFileCard` card 变体 + 图片缩略图）。
fn render_sent_attachments(
    id: &str,
    attachments: &[MessageAttachment],
    ix: usize,
    env: &RowEnv<'_>,
    view: Entity<AgentSessionView>,
) -> AnyElement {
    let tokens = env.tokens;
    let typo = env.typo;
    let cwd = env.cwd.to_path_buf();
    // 这条消息里还在的图片：点哪张都进同一个画廊（R3#22 / #23）
    let gallery: Vec<(PathBuf, String)> = attachments
        .iter()
        .filter_map(|att| match att {
            MessageAttachment::LocalImage { name, path } if Path::new(path).is_file() => Some((
                PathBuf::from(path),
                if name.is_empty() {
                    path.clone()
                } else {
                    name.clone()
                },
            )),
            _ => None,
        })
        .collect();
    div()
        .flex()
        .flex_wrap()
        .justify_end()
        .gap(px(6.0))
        .children(attachments.iter().enumerate().map(|(aix, att)| match att {
            MessageAttachment::LocalImage { name, path } => {
                let label = if name.is_empty() {
                    path.clone()
                } else {
                    name.clone()
                };
                let path_buf = PathBuf::from(path);
                if path_buf.is_file() {
                    let view = view.clone();
                    let gallery = gallery.clone();
                    let index = gallery
                        .iter()
                        .position(|(p, _)| *p == path_buf)
                        .unwrap_or(0);
                    // orca `NativeChatImageTile`：80px 方形 cover、6px 圆角、悬停描边提亮
                    div()
                        .id(SharedString::from(format!("user-img-{id}-{aix}-{ix}")))
                        .size(px(80.0))
                        .rounded(px(6.0))
                        .overflow_hidden()
                        .border_1()
                        .border_color(tokens.code_border)
                        .hover(move |s| s.border_color(tokens.text_subtle))
                        .cursor_pointer()
                        .wave_rounded(px(6.0))
                        .tip(label)
                        // 只解 80×80 那么大（`ChatImageTile`），不按原图整张常驻
                        .child(super::chat_images::ChatImageTile::new(
                            view.clone(),
                            &path_buf,
                            gpui::size(px(80.0), px(80.0)),
                        ))
                        .on_click(move |_, window, cx| {
                            let gallery = gallery.clone();
                            view.update(cx, |this, cx| {
                                this.open_image_preview(gallery, index, window, cx);
                            });
                        })
                        .into_any_element()
                } else {
                    file_card(
                        format!("user-img-missing-{id}-{aix}-{ix}"),
                        ICON_IMAGE,
                        label,
                        "IMAGE".to_string(),
                        None,
                        tokens,
                        typo,
                    )
                }
            }
            MessageAttachment::FileMention { display, path } => {
                let label = if display.is_empty() {
                    path.clone()
                } else {
                    display.clone()
                };
                let pasted = is_pasted_text_path(path);
                let name = if pasted {
                    t("agentSession", "pastedTextName").to_string()
                } else {
                    Path::new(&label)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| label.clone())
                };
                let meta = if pasted {
                    "TXT".to_string()
                } else {
                    Path::new(path)
                        .extension()
                        .map(|e| e.to_string_lossy().to_ascii_uppercase())
                        .filter(|e| !e.is_empty())
                        .unwrap_or_else(|| "FILE".to_string())
                };
                let view = view.clone();
                let target = path.clone();
                let cwd = cwd.clone();
                let on_open: FileCardOpen = Box::new(move |window, cx| {
                    let target = target.clone();
                    let cwd = cwd.clone();
                    view.update(cx, |this, cx| {
                        this.open_sent_file_attachment(&target, &cwd, pasted, window, cx);
                    });
                });
                file_card(
                    format!("user-file-{id}-{aix}-{ix}"),
                    if pasted { ICON_FILE_TEXT } else { ICON_FILE },
                    name,
                    meta,
                    Some(on_open),
                    tokens,
                    typo,
                )
            }
        }))
        .into_any_element()
}

/// 粘贴落盘的长文本（`agent-session-pastes/mt-paste-*.txt`）。
fn is_pasted_text_path(path: &str) -> bool {
    let p = Path::new(path);
    let in_folder = p
        .parent()
        .and_then(|d| d.file_name())
        .is_some_and(|d| d == AGENT_PASTE_FOLDER);
    let named = p
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with(AGENT_PASTE_FILE_PREFIX) && n.ends_with(".txt"));
    in_folder && named
}

/// 文件卡的点击回调。
type FileCardOpen = Box<dyn Fn(&mut Window, &mut App)>;

/// orca `NativeChatFileCard`（card）：最宽 18rem，32px 图标块 + 名字 + 大写扩展名，悬停 accent 底。
fn file_card(
    id: String,
    shapes: &'static [mt_ui::icons::Shape],
    name: String,
    meta: String,
    on_open: Option<FileCardOpen>,
    tokens: ChatTokens,
    typo: ChatTypography,
) -> AnyElement {
    let clickable = on_open.is_some();
    div()
        .id(SharedString::from(id))
        .max_w(px(288.0))
        .min_w_0()
        .flex()
        .items_center()
        .gap(px(10.0))
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(tokens.code_border)
        .text_size(typo.xs_size())
        .text_color(tokens.text_subtle)
        .when(clickable, |el| {
            el.cursor_pointer()
                .hover(move |s| s.bg(tokens.hover_bg))
                .wave_rounded(px(8.0))
        })
        .child(
            div()
                .flex_none()
                .size(px(32.0))
                .rounded(px(6.0))
                .bg(tokens.code_bg)
                .flex()
                .items_center()
                .justify_center()
                .child(icon(shapes, 16.0, tokens.text_muted)),
        )
        .child(
            div()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(typo.ui_size())
                        .text_color(tokens.text_body)
                        .child(name),
                )
                .child(div().min_w_0().truncate().child(meta)),
        )
        .when_some(on_open, |el, open| {
            el.on_click(move |_, window, cx| {
                cx.stop_propagation();
                open(window, cx);
            })
        })
        .into_any_element()
}

// ─────────────────────────────── 回合状态条 ───────────────────────────────

/// 回合状态条（orca `NativeChatWorkingStatus`）：紧跟在用户气泡后。运行中「Working for 12s」，
/// 结束后「Worked for / Interrupted after / Failed after」，可折叠时文字后跟 14px `›`、展开转 90°。
/// 本轮 diff / 文件回滚两个入口保留，悬停状态条才显（orca 状态条上没有，见报告）。
#[allow(clippy::too_many_arguments)]
pub(super) fn render_turn_status_bar(
    seq: u64,
    status: TurnStatus,
    duration_ms: Option<u64>,
    live_elapsed_ms: Option<u64>,
    has_collapsible_work: bool,
    work_expanded: bool,
    has_diff: bool,
    can_rewind: bool,
    can_continue: bool,
    compact_top: bool,
    ix: usize,
    env: &RowEnv<'_>,
    view: Entity<AgentSessionView>,
) -> AnyElement {
    let tokens = env.tokens;
    let typo = env.typo;
    let faint = tokens.text_subtle;
    let in_progress = status == TurnStatus::InProgress;
    let label = match (status, live_elapsed_ms.or(duration_ms)) {
        (TurnStatus::InProgress, ms) => tr!(
            "agentSession",
            "turnWorkingFor",
            duration = format_turn_elapsed(ms.unwrap_or(0))
        ),
        (TurnStatus::Completed, Some(ms)) => {
            tr!(
                "agentSession",
                "turnWorkedFor",
                duration = format_turn_elapsed(ms)
            )
        }
        (TurnStatus::Interrupted, Some(ms)) => {
            tr!(
                "agentSession",
                "turnInterruptedAfter",
                duration = format_turn_elapsed(ms)
            )
        }
        (TurnStatus::Failed, Some(ms)) => {
            tr!(
                "agentSession",
                "turnFailedAfter",
                duration = format_turn_elapsed(ms)
            )
        }
        (TurnStatus::Completed, None) => t("agentSession", "workLogWorked").to_string(),
        (TurnStatus::Interrupted, None) => t("agentSession", "turnInterrupted").to_string(),
        (TurnStatus::Failed, None) => t("agentSession", "turnFailed").to_string(),
    };
    let foldable = !in_progress && has_collapsible_work;
    let group = SharedString::from(format!("turn-status-{seq}"));
    let chev_key = format!("turn-status-{seq}");

    let trigger = div()
        .id(SharedString::from(format!("turn-status-btn-{seq}-{ix}")))
        .min_h(px(24.0))
        .flex()
        .items_center()
        .gap(px(4.0))
        .text_size(typo.ui_size())
        .text_color(faint)
        .child(label)
        .when(foldable, |el| {
            let view = view.clone();
            el.px(px(4.0))
                .rounded(px(4.0))
                .cursor_pointer()
                .hover(move |s| s.text_color(tokens.text_strong))
                .wave_rounded(px(4.0))
                .child(disclosure_chevron(
                    &chev_key,
                    work_expanded,
                    CONTROL_ICON_PX,
                    faint,
                ))
                .on_click(move |_, _window, cx| {
                    view.update(cx, |this, cx| this.toggle_turn_work(seq, cx));
                })
        });

    // orca `NativeChatInterruptedContinue`：被停下的回合带 xs「▶ Continue」，悬停解释
    let continue_btn = can_continue.then(|| {
        let view = view.clone();
        div()
            .id(SharedString::from(format!("turn-continue-btn-{seq}-{ix}")))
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
            .wave_rounded(px(6.0))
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

    let extra = (!in_progress && (has_diff || can_rewind)).then(|| {
        div()
            .flex()
            .items_center()
            .gap(px(2.0))
            .opacity(0.0)
            .group_hover(group.clone(), |s| s.opacity(1.0))
            .when(has_diff, |el| {
                let view = view.clone();
                el.child(
                    control_btn(
                        format!("turn-diff-btn-{seq}-{ix}"),
                        ICON_DIFF,
                        t("agentSession", "viewTurnDiff"),
                        faint,
                        tokens,
                    )
                    .on_click(move |_, _window, cx| {
                        view.update(cx, |this, cx| this.toggle_turn_diff_preview(seq, cx));
                    }),
                )
            })
            .when(can_rewind, |el| {
                let view = view.clone();
                el.child(
                    control_btn(
                        format!("turn-rewind-btn-{seq}-{ix}"),
                        ICON_REWIND,
                        t("agentSession", "rewindTurnFilesTip"),
                        faint,
                        tokens,
                    )
                    .on_click(move |_, window, cx| {
                        view.update(cx, |this, cx| this.confirm_rewind_turn(seq, window, cx));
                    }),
                )
            })
    });

    centered(
        typo,
        div().w_full().pt(row_top_gap(ix, compact_top)).child(
            div()
                .id(SharedString::from(format!("turn-status-row-{seq}-{ix}")))
                .debug_selector(|| "turn-status-row".into())
                .group(group)
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .child(trigger)
                        .children(continue_btn),
                )
                .children(extra),
        ),
    )
    .into_any_element()
}

// ─────────────────────────────── 活动行 ───────────────────────────────

/// 16px 转圈（orca `LoadingSpinner`，1s 一圈）。
fn spinner(size: f32, color: Hsla) -> AnyElement {
    spin_icon(ICON_LOADER, size, color, Duration::from_millis(1000)).into_any_element()
}

/// 运行中回合底部的活动行（orca `NativeChatTurnActivityLine`）：16px 转圈 + 正文色文案；
/// 限流时原始重试消息作悬停提示；压缩中画成「运行中」的压缩分隔行。
pub(super) fn render_activity_line(
    key: &str,
    label: &str,
    tooltip: Option<&str>,
    compacting: bool,
    ix: usize,
    env: &RowEnv<'_>,
) -> AnyElement {
    let tokens = env.tokens;
    let typo = env.typo;
    if compacting {
        return render_compaction_row(
            key,
            label,
            None,
            CompactionState::Running,
            None,
            true,
            ix,
            env,
        );
    }
    let text = div()
        .id(SharedString::from(format!("activity-label-{key}")))
        .min_w_0()
        .truncate()
        .text_color(tokens.text_body)
        .child(label.to_string())
        .when_some(tooltip.filter(|t| !t.trim().is_empty()), |el, tip| {
            el.tip(tip.to_string())
        });
    centered(
        typo,
        div().w_full().pt(row_top_gap(ix, true)).child(
            div()
                .w_full()
                .min_h(px(24.0))
                .flex()
                .items_center()
                .gap(px(6.0))
                .text_size(typo.ui_size())
                .line_height(relative(1.6))
                .child(spinner(16.0, tokens.text_subtle))
                .child(text),
        ),
    )
    .into_any_element()
}

// ─────────────────────────── 压缩 / 清空分隔行 ───────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CompactionState {
    Running,
    Compacted,
    Failed,
}

/// 压缩分隔行的大小文案（orca「152k → 9.8k tokens」/「from 152k tokens」/「now 9.8k tokens」）。
pub(super) fn compaction_sizes_text(sizes: CompactionSizes) -> Option<String> {
    match (sizes.before, sizes.after) {
        (Some(before), Some(after)) => Some(tr!(
            "agentSession",
            "compactionSizes",
            before = format_token_count_short(before),
            after = format_token_count_short(after)
        )),
        (Some(before), None) => Some(tr!(
            "agentSession",
            "compactionFrom",
            before = format_token_count_short(before)
        )),
        (None, Some(after)) => Some(tr!(
            "agentSession",
            "compactionNow",
            after = format_token_count_short(after)
        )),
        (None, None) => None,
    }
}

/// orca `NativeChatCompactionRow`：居中文字夹在两段 28px 渐隐短线之间，12px 图标，xs 弱色；
/// 运行中文字走 shimmer，失败转红、悬停看完整原因。
#[allow(clippy::too_many_arguments)]
pub(super) fn render_compaction_row(
    key: &str,
    label: &str,
    sizes: Option<String>,
    state: CompactionState,
    detail: Option<&str>,
    compact_top: bool,
    ix: usize,
    env: &RowEnv<'_>,
) -> AnyElement {
    let tokens = env.tokens;
    let typo = env.typo;
    let failed = state == CompactionState::Failed;
    let fg = if failed {
        tokens.error
    } else {
        tokens.text_subtle
    };
    let rule_color = if failed {
        ui::with_alpha(tokens.error, 0.4)
    } else {
        ui::with_alpha(tokens.text_strong, if tokens.is_dark { 0.15 } else { 0.25 })
    };
    let rule = |to_right: bool| {
        div().flex_none().w(px(28.0)).h(px(1.0)).bg(linear_gradient(
            if to_right { 90.0 } else { 270.0 },
            linear_color_stop(rule_color.opacity(0.0), 0.0),
            linear_color_stop(rule_color, 1.0),
        ))
    };
    let text = format!(
        "{label}{}",
        sizes
            .as_deref()
            .map(|s| format!(" · {s}"))
            .unwrap_or_default()
    );
    let label_el: AnyElement = if state == CompactionState::Running {
        shimmer_label(text)
            .text_size(typo.xs_size())
            .text_color(fg)
            .into_any_element()
    } else {
        div().min_w_0().truncate().child(text).into_any_element()
    };
    centered(
        typo,
        div().w_full().pt(row_top_gap(ix, compact_top)).child(
            div()
                .id(SharedString::from(format!("compaction-{key}-{ix}")))
                .w_full()
                .py(px(4.0))
                .flex()
                .items_center()
                .justify_center()
                .gap(px(10.0))
                .text_size(typo.xs_size())
                .text_color(fg)
                .when_some(detail.filter(|d| !d.trim().is_empty()), |el, d| {
                    el.tip(truncate_display(d, 600))
                })
                .child(rule(true))
                .child(
                    div()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(icon(
                            if failed {
                                ICON_CIRCLE_ALERT
                            } else {
                                ICON_MINIMIZE
                            },
                            12.0,
                            fg,
                        ))
                        .child(label_el),
                )
                .child(rule(false)),
        ),
    )
    .into_any_element()
}

/// orca `NativeChatDividerRow`：「Context cleared」夹在两条整宽细线之间。
pub(super) fn render_divider_row(
    label: &str,
    compact_top: bool,
    ix: usize,
    env: &RowEnv<'_>,
) -> AnyElement {
    let tokens = env.tokens;
    let typo = env.typo;
    centered(
        typo,
        div().w_full().pt(row_top_gap(ix, compact_top)).child(
            div()
                .w_full()
                .py(px(8.0))
                .flex()
                .items_center()
                .gap(px(12.0))
                .text_size(typo.xs_size())
                .text_color(tokens.text_subtle)
                .child(div().flex_1().h(px(1.0)).bg(tokens.border_soft))
                .child(div().flex_none().child(label.to_string()))
                .child(div().flex_1().h(px(1.0)).bg(tokens.border_soft)),
        ),
    )
    .into_any_element()
}

// ─────────────────────────────── 通知行 ───────────────────────────────

/// orca `NativeChatNoticeRow`：警告 / 错误画成带 12px 内边距的浅底描边框（16px 图标、
/// 警告色 / 错误色正文），过时的（后面有回合成功了）去掉框、退成弱色；「Details」披露
/// 等宽小字 + `›`，展开后是最高 256px 的代码底滚动框。动作按钮（重新登录 / 重试 / 更新 CLI /
/// 继续）挂在右侧。
#[allow(clippy::too_many_arguments)]
pub(super) fn render_notice_row(
    id: &str,
    level: NoticeLevel,
    kind: NoticeKind,
    text: &str,
    details: Option<&str>,
    action: Option<NoticeAction>,
    is_stale: bool,
    compact_top: bool,
    ix: usize,
    env: &RowEnv<'_>,
    view: Entity<AgentSessionView>,
) -> AnyElement {
    let tokens = env.tokens;
    let typo = env.typo;
    let (shapes, tone) = match level {
        NoticeLevel::Warning => (ICON_TRIANGLE_ALERT, tokens.chat_warning),
        NoticeLevel::Error => (ICON_CIRCLE_ALERT, tokens.error),
        NoticeLevel::AuthRequired => (ICON_CIRCLE_ALERT, tokens.attention),
        NoticeLevel::Info => (ICON_INFO, tokens.text_subtle),
    };
    let (tone, boxed) = if is_stale {
        (tokens.text_subtle, false)
    } else {
        (tone, level != NoticeLevel::Info)
    };
    let effective_action = if is_stale {
        None
    } else {
        mt_app_core::agent_session::effective_notice_action(kind, level, action)
    };
    let details_key = format!("notice-details:{id}");
    let details_open = env.expanded.contains(&details_key);
    let has_details = details.is_some_and(|d| !d.trim().is_empty());

    let action_btn = effective_action.map(|act| {
        let label = match act {
            NoticeAction::SignIn => t("agentSession", "relogin"),
            NoticeAction::Retry => t("agentSession", "retryTurn"),
            NoticeAction::UpdateCli => t("agentSession", "updateCli"),
            NoticeAction::Continue => t("agentSession", "continueRun"),
        };
        let view = view.clone();
        div()
            .id(SharedString::from(format!("notice-act-{id}-{ix}")))
            .flex_none()
            .h(px(24.0))
            .px(px(10.0))
            .rounded(px(6.0))
            .flex()
            .items_center()
            .border_1()
            .border_color(tokens.border_soft)
            .bg(tokens.card_bg)
            .text_size(typo.xs_size())
            .text_color(tokens.text_strong)
            .cursor_pointer()
            .hover(move |s| s.bg(tokens.hover_bg))
            .wave_rounded(px(6.0))
            .child(label)
            .on_click(move |_, window, cx| {
                view.update(cx, |this, cx| this.trigger_notice_action(act, window, cx));
            })
    });

    let disclosure = has_details.then(|| {
        let dkey = details_key.clone();
        let view = view.clone();
        div()
            .id(SharedString::from(format!("notice-det-btn-{id}-{ix}")))
            .self_start()
            .flex()
            .items_center()
            .gap(px(4.0))
            .px(px(8.0))
            .py(px(4.0))
            .rounded(px(6.0))
            .cursor_pointer()
            .hover(move |s| s.bg(tokens.hover_bg))
            .wave_rounded(px(6.0))
            .child(
                ui::mono(div())
                    .text_size(typo.xs_size())
                    .text_color(tokens.text_subtle)
                    .child(t("agentSession", "noticeDetails")),
            )
            .child(disclosure_chevron(
                &details_key,
                details_open,
                CONTROL_ICON_PX,
                tokens.text_subtle,
            ))
            .on_click(move |_, _window, cx| {
                view.update(cx, |this, cx| this.toggle_expanded(&dkey, cx));
            })
    });

    let details_box = (details_open && has_details).then(|| {
        super::chained_scroll::chained_scroll(
            SharedString::from(format!("notice-det-chain-{id}-{ix}")),
            div()
                .id(SharedString::from(format!("notice-det-box-{id}-{ix}")))
                .mt(px(4.0))
                .max_h(px(256.0))
                .overflow_y_scroll()
                .p(px(8.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(tokens.code_border)
                .bg(tokens.code_bg)
                .child(
                    ui::mono(div())
                        .text_size(typo.xs_size())
                        .line_height(relative(1.45))
                        .text_color(tokens.code_fg)
                        .child(truncate_display(details.unwrap_or_default(), 8000)),
                ),
        )
    });

    let head = div()
        .w_full()
        .flex()
        .items_start()
        .gap(px(8.0))
        .child(
            div()
                .flex_none()
                .pt(px(2.0))
                .child(icon(shapes, 16.0, tone)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_color(tone)
                .child(text.to_string()),
        )
        .children(action_btn);

    centered(
        typo,
        div().w_full().pt(row_top_gap(ix, compact_top)).child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .text_size(typo.ui_size())
                .text_color(tokens.text_body)
                .when(boxed, |el| {
                    el.p(px(12.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(tokens.border_soft)
                        .bg(ui::with_alpha(tokens.muted_bg, 0.2))
                })
                .child(head)
                .children(disclosure)
                .children(details_box),
        ),
    )
    .into_any_element()
}

// ─────────────────────────────── 通用事件行 ───────────────────────────────

/// orca `NativeChatEventRow` 的通用骨架：14px 图标 + 一行截断文字（悬停看全文）；有详情时
/// 行尾悬停出 `›`，展开后详情在 20px 缩进的浅底块里，最高 86px、超出可「Show more / Show less」。
/// orca 图标右下角的运行中 / 失败徽标没有接：目前走这条骨架的只有 Info 级 CLI 通知，
/// 没有「进行中 / 失败」的数据源（工具、子代理行各有自己的状态画法）。
#[allow(clippy::too_many_arguments)]
pub(super) fn render_event_row(
    key: &str,
    shapes: &'static [mt_ui::icons::Shape],
    text: &str,
    details: Option<&str>,
    timestamp_ms: Option<i64>,
    ix: usize,
    env: &RowEnv<'_>,
    view: Entity<AgentSessionView>,
) -> AnyElement {
    let tokens = env.tokens;
    let typo = env.typo;
    let faint = tokens.text_subtle;
    let open_key = format!("event:{key}");
    let more_key = format!("event-more:{key}");
    let is_open = env.expanded.contains(&open_key);
    let show_all = env.expanded.contains(&more_key);
    let details = details.map(str::trim).filter(|d| !d.is_empty());
    let group = SharedString::from(format!("event-row-{key}"));

    let icon_el = div()
        .flex_none()
        .size(px(14.0))
        .child(icon(shapes, 14.0, faint));

    let controls = (details.is_some() || timestamp_ms.is_some()).then(|| {
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(4.0))
            .opacity(if is_open { 1.0 } else { 0.0 })
            .group_hover(group.clone(), |s| s.opacity(1.0))
            .children(timestamp_ms.and_then(|ts| {
                message_timestamp(format!("event-time-{key}-{ix}"), ts, tokens, typo)
            }))
            .when(details.is_some(), |el| {
                el.child(disclosure_chevron(
                    &open_key,
                    is_open,
                    CONTROL_ICON_PX,
                    faint,
                ))
            })
    });

    let header = div()
        .id(SharedString::from(format!("event-row-{key}-{ix}")))
        .debug_selector(|| "agent-event-row".into())
        .group(group)
        .w_full()
        .min_h(px(24.0))
        .flex()
        .items_center()
        .gap(px(6.0))
        .text_size(typo.ui_size())
        .text_color(faint)
        .child(icon_el)
        .child(div().flex_1().min_w_0().truncate().child(text.to_string()))
        .children(controls)
        .when(details.is_some(), |el| {
            let view = view.clone();
            let toggle = open_key.clone();
            el.rounded(px(6.0))
                .cursor_pointer()
                .hover(move |s| s.text_color(tokens.text_body))
                .wave_rounded(px(6.0))
                .on_click(move |_, _window, cx| {
                    view.update(cx, |this, cx| this.toggle_expanded(&toggle, cx));
                })
        })
        .when(details.is_none(), |el| el.tip(text.to_string()));

    let body = (is_open && details.is_some()).then(|| {
        let raw = details.unwrap_or_default();
        let long = raw.lines().count() > 4 || raw.chars().count() > 320;
        let view = view.clone();
        let toggle_more = more_key.clone();
        div()
            .mt(px(2.0))
            .mb(px(4.0))
            .ml(px(20.0))
            .px(px(8.0))
            .pt(px(6.0))
            .pb(px(8.0))
            .rounded(px(10.0))
            .bg(ui::with_alpha(
                tokens.text_strong,
                if tokens.is_dark { 0.045 } else { 0.035 },
            ))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .relative()
                    .when(long && !show_all, |el| el.max_h(px(86.0)).overflow_hidden())
                    .text_size(typo.ui_size())
                    .line_height(px(20.0))
                    .text_color(tokens.text_muted)
                    .child(truncate_display(raw, 8000))
                    .when(long && !show_all, |el| {
                        el.child(
                            div()
                                .absolute()
                                .left_0()
                                .right_0()
                                .bottom_0()
                                .h(px(44.0))
                                .bg(linear_gradient(
                                    180.0,
                                    linear_color_stop(tokens.canvas_solid.opacity(0.0), 0.0),
                                    linear_color_stop(tokens.canvas_solid, 1.0),
                                )),
                        )
                    }),
            )
            .when(long, |el| {
                el.child(
                    div()
                        .id(SharedString::from(format!("event-more-{key}-{ix}")))
                        .self_start()
                        .text_size(typo.xs_size())
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(tokens.text_muted)
                        .px(px(4.0))
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .hover(move |s| s.text_color(tokens.text_strong))
                        .wave_rounded(px(4.0))
                        .child(if show_all {
                            t("agentSession", "promptRecordShowLess")
                        } else {
                            t("agentSession", "promptRecordShowMore")
                        })
                        .on_click(move |_, _window, cx| {
                            view.update(cx, |this, cx| this.toggle_expanded(&toggle_more, cx));
                        }),
                )
            })
    });

    div()
        .w_full()
        .flex()
        .flex_col()
        .child(header)
        .children(body)
        .into_any_element()
}

/// 普通（Info 级、无专门画法）的 CLI 通知走通用事件行。
#[allow(clippy::too_many_arguments)]
pub(super) fn render_info_event_notice(
    key: &str,
    text: &str,
    details: Option<&str>,
    compact_top: bool,
    ix: usize,
    env: &RowEnv<'_>,
    view: Entity<AgentSessionView>,
) -> AnyElement {
    centered(
        env.typo,
        div()
            .w_full()
            .pt(row_top_gap(ix, compact_top))
            .child(render_event_row(
                key, ICON_INFO, text, details, None, ix, env, view,
            )),
    )
    .into_any_element()
}

/// 推理块（orca `NativeChatReasoningRow`）：🧠 14px + 「Reasoning」（进行中 shimmer）/「Thought」/
/// 「Thought for 12s」，悬停或展开时才出 `›`；展开后是弱色 Markdown，最高 320px 可滚、左缩进 22px。
#[allow(clippy::too_many_arguments)]
pub(super) fn render_reasoning_entry(
    entry_id: &str,
    text: &str,
    duration_ms: Option<u64>,
    finished: bool,
    row_ix: usize,
    entry_ix: usize,
    tokens: ChatTokens,
    typo: ChatTypography,
    is_open: bool,
    markdown_cache: Option<&super::markdown_cache::MarkdownCacheHandle>,
    markdown_content_width_px: f32,
    link_ctx: &std::sync::Arc<MessageLinkCtx>,
    view: Entity<AgentSessionView>,
    cx: &mut App,
) -> AnyElement {
    let faint = tokens.text_subtle;
    let has_text = !text.trim().is_empty();
    let group = SharedString::from(format!("reasoning-{entry_id}"));
    let title: AnyElement = if !finished {
        shimmer_label(t("agentSession", "reasoningLive"))
            .text_size(typo.ui_size())
            .text_color(faint)
            .into_any_element()
    } else {
        // orca `nativeChatReasoningHeadline`：量到了时长就「Thought for Xs」（不足 1s 记 1s），
        // 没量到（历史回放 / 子代理整块到达）才是「Thought」
        let label = match duration_ms {
            Some(ms) => tr!(
                "agentSession",
                "thinkingFor",
                duration = format_turn_elapsed(ms.max(1000))
            ),
            None => t("agentSession", "thinkingDone").to_string(),
        };
        div().truncate().child(label).into_any_element()
    };
    let toggle_id = entry_id.to_string();
    let header = div()
        .id(SharedString::from(format!(
            "wl-think-{entry_id}-{row_ix}-{entry_ix}"
        )))
        .group(group.clone())
        .w_full()
        .min_h(px(24.0))
        .flex()
        .items_center()
        .gap(px(6.0))
        .text_size(typo.ui_size())
        .text_color(faint)
        .child(icon(ICON_BRAIN, 14.0, faint))
        .child(div().min_w_0().child(title))
        .when(has_text, |el| {
            let view = view.clone();
            el.rounded(px(6.0))
                .cursor_pointer()
                .hover(move |s| s.text_color(tokens.text_body))
                .wave_rounded(px(6.0))
                .child(
                    div()
                        .flex_none()
                        .opacity(if is_open { 1.0 } else { 0.0 })
                        .group_hover(group.clone(), |s| s.opacity(1.0))
                        .child(disclosure_chevron(
                            entry_id,
                            is_open,
                            CONTROL_ICON_PX,
                            faint,
                        )),
                )
                .on_click(move |_, _window, cx| {
                    view.update(cx, |this, cx| this.toggle_expanded(&toggle_id, cx));
                })
        });
    // 框内滚轮先滚框、到边界再交给时间线（`chained_scroll`）
    let body = (is_open && has_text).then(|| {
        super::chained_scroll::chained_scroll(
            SharedString::from(format!("wl-think-chain-{entry_id}-{row_ix}")),
            div()
                .id(SharedString::from(format!(
                    "wl-think-body-{entry_id}-{row_ix}"
                )))
                .mt(px(4.0))
                .max_h(px(320.0))
                .overflow_y_scroll()
                .pl(px(22.0))
                .text_size(typo.body_size())
                .line_height(typo.body_line_height())
                .text_color(faint)
                .child({
                    let truncated = SharedString::from(truncate_display(text, 20_000));
                    let (tv, min_h) = cached_text_view(
                        SharedString::from(format!("think-md-{entry_id}")),
                        &truncated,
                        markdown_cache,
                        (markdown_content_width_px - 22.0).max(200.0),
                        typo,
                        cx,
                    );
                    let tv = tv
                        .style(message_markdown_style(tokens, typo, faint, true))
                        .selectable(true)
                        .motion(stream_motion())
                        .on_link_click({
                            let link_ctx = link_ctx.clone();
                            move |href, ev, window, cx| {
                                open_message_link(href, ev, &link_ctx, window, cx)
                            }
                        });
                    finish_markdown_element(tv, min_h)
                }),
        )
    });
    div()
        .w_full()
        .flex()
        .flex_col()
        .child(header)
        .children(body)
        .into_any_element()
}
