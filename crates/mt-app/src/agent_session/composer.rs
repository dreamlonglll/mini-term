//! 原生聊天底部浮空居中 Composer（B4 对齐 orca `NativeChatComposer`）：
//! - 外围透明保留背景图透出，居中按 `typo.max_width_px` 对齐；外围留白上 8 下 16、左右 12（≥640px 16）；
//! - 输入卡：恒定 1px 边框、`p-1.5`、圆角 14px、`shadow-xs`；编辑区 `px-2 py-1`、最小 48px、8 行后滚动；
//! - 控件行：左组 [+ 附件][权限（只有图标）][Plan 芯片]，右组 [模型 · 选项 pill][上下文环][主圆钮]，
//!   按实测宽度先进 compact、再按优先级收进「…」（`fit_composer_toolbar`）；
//! - 32px 主圆钮：空闲 Send、运行中空输入 Stop、单独按住 Ctrl/Cmd ≥150ms 改形
//!   Queue / Steer / Steer queued / Interrupt & send（`composer_controls`）；
//! - 排队卡（`N queued` 可折叠、暂停横幅 + Resume / Clear all、重排 / 编辑 / 立即发送 / 删除）；
//! - `@` / `/` / `$` 补全浮层；行内不可编辑原子 pill（`InlineToken`）；附件缩略图区；
//! - 模型弹层（384px、右对齐、多词搜索、↑↓ / Enter、选完不关）+ effort 轨道滑块；
//! - 权限下拉（288px、左对齐、↑↓ / 首字母 / Enter，描述放 tooltip）；
//! - 模型 / 权限 / 「…」/ 上下文环四个弹层从各自的触发钮长出来、关闭时反向收回（`popover_motion`）。

use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{
    AnyElement, Axis, ClickEvent, Context, Focusable as _, InteractiveElement, IntoElement,
    KeyDownEvent, ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    ParentElement, Pixels, SharedString, StatefulInteractiveElement, Styled, TextRun, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::Sizable as _;
use gpui_component::attachment::{Attachment, AttachmentMedia, AttachmentStatus};
use gpui_component::input::{
    Enter, Escape, IndentInline, InlineTokenContext, Input, MoveDown, MoveRight, MoveUp,
    OutdentInline, Paste, Textarea,
};
use mt_app_core::agent_session::{
    AgentDriverKind, AgentRunStatus, AgentThreadState, AlternateSendHint, ComposerNoticeKind,
    ComposerSendInput, ComposerSendState, InlinePillKind, MarkdownKey, MessageAttachment,
    ModelPickerRow, ModelPillLabel, PermissionMode, PrimaryButton, SendAllBlock, SteerPreview,
    ToolbarControl, ToolbarFit, ToolbarMetrics, alternate_send_hint, composer_send_state,
    decode_pill_token_id, effort_short_label, effort_slider_key_target, fit_composer_toolbar,
    image_row, image_row_number, is_pasted_image_path, model_pill_label, steer_chord_preview,
    steer_preview_interrupts,
};
use mt_ui::tooltip::TooltipExt as _;

use crate::i18n::{t, tr};
use crate::ui;
use mt_ui::wave::WaveExt as _;

use super::chat_image_cache::{ChatImageFit, ChatImageKey};
use super::context_ring::{
    render_context_embedded, render_context_popover, render_context_ring_button,
};
use super::icons::{
    ICON_ARROW_UP, ICON_ARROW_UP_RIGHT, ICON_CHECK, ICON_CHEVRON_DOWN, ICON_CHEVRON_UP,
    ICON_CIRCLE_ALERT, ICON_CIRCLE_STOP, ICON_CLIPBOARD, ICON_CLOSE, ICON_CORNER_DOWN_RIGHT,
    ICON_ELLIPSIS, ICON_EYE_OFF, ICON_FILE, ICON_FILE_PEN_LINE, ICON_FILE_X, ICON_GRIP_VERTICAL,
    ICON_HAND, ICON_IMAGE, ICON_IMAGE_OFF, ICON_LIST_END, ICON_PACKAGE, ICON_PAPER_PLANE,
    ICON_PAPERCLIP, ICON_PENCIL, ICON_PENCIL_RULER, ICON_PLAY, ICON_PLUS, ICON_REPLY,
    ICON_SHIELD_ALERT, ICON_SHIELD_CHECK, ICON_SLIDERS, ICON_STOP, ICON_TRASH, ICON_X, icon,
};
use super::image_chips::image_chip_face;
use super::popover_motion::ComposerPopover;
use super::theme::{ChatTokens, ChatTypography};
use super::{AgentSessionView, CompletionGroup, CompletionKind, CompletionPopup, ComposerNavKey};

pub const COMPOSER_CONTEXT: &str = "AgentSessionComposer";
/// 排队卡里原地编辑那一行的键位上下文（Enter 保存、Esc 取消）。
pub const QUEUED_EDIT_CONTEXT: &str = "AgentQueuedEdit";
/// Effort 分档滑块获得焦点时的键位上下文。
pub const EFFORT_SLIDER_CONTEXT: &str = "AgentEffortSlider";

/// 主圆钮直径（orca `icon-round` size-8）。
const PRIMARY_BUTTON_PX: f32 = 32.0;
/// 附件按钮（ghost size-8）。
const ATTACH_BUTTON_PX: f32 = 32.0;
/// 只有图标的权限按钮（size-7）。
const PERMISSION_BUTTON_PX: f32 = 28.0;
/// 「…」更多控件按钮、compact 档的模型 pill / Plan 芯片（h-6 的方形）。
const COMPACT_CONTROL_PX: f32 = 24.0;
/// 上下文环按钮（orca `size-7` = 28px）。
const CONTEXT_RING_PX: f32 = 28.0;
/// 模型 pill 最大宽（`max-w-64`）。
const MODEL_PILL_MAX_PX: f32 = 256.0;
/// 输入卡的边框 + `p-1.5` 内边距（控件行可用宽度要扣掉）。
const CARD_CHROME_PX: f32 = 2.0 + 12.0;
/// 编辑区左右内边距。
const EDITOR_PAD_X_PX: f32 = 8.0;

/// 编辑区正文的左缘距输入卡内沿多远：编辑区内边距 + 多行 `Textarea` 自带的左内边距
/// （`set_editor_paddings` 取 `Size::input_px()`，主输入框没设尺寸，是默认档）。
/// 附件栏按它缩进，缩略图左缘与正文（含行内图片 pill）对齐。
fn editor_text_inset() -> Pixels {
    px(EDITOR_PAD_X_PX) + gpui_component::Size::default().input_px()
}

/// 输入卡外围左右留白（orca composer gutter：`px-3`，视口 ≥640px 时 `px-4`）。
pub(super) fn composer_gutter_x(panel_width_px: f32) -> f32 {
    if panel_width_px >= 640.0 { 16.0 } else { 12.0 }
}

/// 发送快捷键的显示名（orca `getScreenSubmitShortcutLabel`）。
fn submit_shortcut_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "⌘Enter"
    } else {
        "Ctrl+Enter"
    }
}

/// 按当前字号量一段文字的宽（控件行与底栏分档用；字体取窗口文字样式，与实际渲染同族）。
pub(super) fn measure_text(window: &Window, text: &str, size: gpui::Pixels) -> f32 {
    measure_text_with_font(window, text, size, window.text_style().font())
}

/// 按等宽字族（[`ui::mono`]）量一段文字的宽（订阅额度与分支芯片实测用）。
pub(super) fn measure_mono_text(
    window: &Window,
    text: &str,
    size: gpui::Pixels,
    weight: gpui::FontWeight,
) -> f32 {
    let mut font = ui::mono_font(&window.text_style().font());
    font.weight = weight;
    measure_text_with_font(window, text, size, font)
}

fn measure_text_with_font(
    window: &Window,
    text: &str,
    size: gpui::Pixels,
    font: gpui::Font,
) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let run = TextRun {
        len: text.len(),
        font,
        color: gpui::black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let shaped =
        window
            .text_system()
            .shape_line(SharedString::from(text.to_string()), size, &[run], None);
    (shaped.width / px(1.0)).ceil()
}

/// 权限选择器显示的那一档：Plan 期间显示退出后回到的那一档（orca Plan 独立于权限）。
pub(super) fn shown_permission_mode(state: &AgentThreadState) -> PermissionMode {
    if state.permission_mode == PermissionMode::Plan {
        state.pre_plan_mode.unwrap_or(PermissionMode::Manual)
    } else {
        state.permission_mode
    }
}

/// 「草稿未保存」图标占的宽（16px 图标，orca `size-4`）。
const DRAFT_UNSAVED_PX: f32 = 16.0;

/// 草稿没存进去时控件行上那枚 16px 警告色 CircleAlert，悬停说明会一直重试（R1#48 / R2#25，
/// orca「This draft couldn't be saved yet. Orca keeps trying.」）。
fn render_draft_unsaved_icon(tokens: ChatTokens) -> AnyElement {
    div()
        .id("agent-draft-unsaved")
        .debug_selector(|| "agent-draft-unsaved".into())
        .flex_none()
        .size(px(DRAFT_UNSAVED_PX))
        .flex()
        .items_center()
        .justify_center()
        .tip(t("agentSession", "draftUnsaved"))
        .child(icon(ICON_CIRCLE_ALERT, DRAFT_UNSAVED_PX, tokens.warning))
        .into_any_element()
}

/// 输入卡闪一次（R1#51）这一帧的阴影：1px ring + 16px 光晕（正文色 35%），强度按
/// `composer_glow_strength` 淡出；播着就要下一帧。
fn composer_glow_shadow(
    view: &AgentSessionView,
    tokens: ChatTokens,
    window: &mut Window,
) -> Option<Vec<gpui::BoxShadow>> {
    let started = view.composer_glow_at?;
    let elapsed = started.elapsed().as_millis() as u64;
    let strength = mt_app_core::agent_session::composer_glow_strength(
        elapsed,
        mt_ui::motion::reduce_motion(),
    )?;
    window.request_animation_frame();
    let mut ring = tokens.ring;
    ring.a *= strength;
    let mut halo = tokens.composer_glow;
    let glow_scale = tokens.shadow_strength.clamp(0.65, 1.5);
    halo.a *= 0.35 * strength * glow_scale;
    Some(vec![
        gpui::BoxShadow {
            color: ring,
            offset: gpui::point(px(0.0), px(0.0)),
            blur_radius: px(0.0),
            spread_radius: px(1.0),
            inset: false,
        },
        gpui::BoxShadow {
            color: halo,
            offset: gpui::point(px(0.0), px(0.0)),
            blur_radius: px(16.0),
            spread_radius: px(0.0),
            inset: false,
        },
    ])
}

/// 渲染底部居中浮空 Composer（排队卡 + 补全浮层 + 浮出弹窗 + 输入卡）。
///
/// `input_visible = false`：有待处理的审批 / 提问，交互卡顶替了输入框（orca `composerShown =
/// prompt === null`），只留排队列表；输入框实体与草稿原样留着，卡片离开后原样回来。
#[allow(clippy::too_many_arguments)]
pub(super) fn render_composer(
    view: &AgentSessionView,
    state: &AgentThreadState,
    enter_to_queue: bool,
    input_visible: bool,
    tokens: ChatTokens,
    typo: ChatTypography,
    window: &mut Window,
    cx: &mut Context<AgentSessionView>,
) -> AnyElement {
    let apply_max_w = move |d: gpui::Div| -> gpui::Div {
        if let Some(w) = typo.max_width_px {
            d.max_w(px(w))
        } else {
            d
        }
    };
    let queued_bar = render_queued_card(view, state, tokens, typo, cx);
    if !input_visible {
        view.popover_motion.dismiss();
        return div()
            .flex_none()
            .w_full()
            .flex()
            .flex_col()
            .children(queued_bar)
            .into_any_element();
    }
    let has_draft = view.composer_has_draft(cx);
    let blocked_reason = view.send_blocked_reason();
    let send_state = composer_send_state(ComposerSendInput {
        status: state.status,
        can_steer: state.capabilities.can_steer,
        has_draft,
        blocked: blocked_reason.is_some(),
        enter_to_queue,
    });
    let composer_focused = view
        .composer_input
        .read(cx)
        .focus_handle(cx)
        .is_focused(window);
    // 按住 Ctrl/Cmd ≥150ms 的改形；Send 禁用时只有「立即发出队首」可改（orca 同口径）
    let preview = steer_chord_preview(
        view.steer_chord_held && composer_focused,
        view.completion.is_some(),
        send_state,
        has_draft,
        state.status == AgentRunStatus::Working && !state.queued_prompts.is_empty(),
    )
    .filter(|p| {
        *p == SteerPreview::SteerQueued
            || !matches!(send_state.primary, PrimaryButton::Send { disabled: true })
    });

    // ── 控件行分档（按上一帧量到的面板宽度与当前字号实测控件宽）──
    let gutter_x = composer_gutter_x(view.panel_width_px);
    let card_w = {
        let w = (view.panel_width_px - gutter_x * 2.0).max(0.0);
        typo.max_width_px.map_or(w, |m| w.min(m))
    };
    let toolbar_available = (card_w - CARD_CHROME_PX).max(0.0);
    let pill = model_pill_label(state, t("agentSession", "defaultModel"));
    let xs = typo.xs_size();
    let model_w = {
        let mut w = 8.0 + measure_text(window, &pill.model, xs) + 4.0 + 12.0 + 8.0;
        if !pill.options.is_empty() {
            w += 4.0 + measure_text(window, &pill.options, xs);
        }
        w.min(MODEL_PILL_MAX_PX)
    };
    let in_plan = state.permission_mode == PermissionMode::Plan;
    let plan_w = 8.0 + 12.0 + 4.0 + measure_text(window, t("agentSession", "modePlan"), xs) + 8.0;
    let context_ring_el = render_context_ring_button(
        state,
        view.popover_motion.probe(ComposerPopover::Context),
        tokens,
        cx,
    );
    let mut left = vec![ToolbarControl {
        id: "attach",
        priority: Some(6),
        width: ATTACH_BUTTON_PX,
        compact_width: ATTACH_BUTTON_PX,
    }];
    // 只有一档权限的 agent（pi 恒为完全访问，orca 同口径）不出权限按钮
    let has_permissions = state.driver.has_permission_picker();
    if has_permissions {
        left.push(ToolbarControl {
            id: "permissions",
            priority: Some(5),
            width: PERMISSION_BUTTON_PX,
            compact_width: PERMISSION_BUTTON_PX,
        });
    }
    if in_plan {
        left.push(ToolbarControl {
            id: "plan",
            priority: Some(4),
            width: plan_w,
            compact_width: COMPACT_CONTROL_PX,
        });
    }
    // Goal 模式芯片（R5#7，orca 与 Plan 芯片同优先级）
    let in_goal = view.aux.goal_mode;
    if in_goal {
        left.push(ToolbarControl {
            id: "goal",
            priority: Some(4),
            width: 8.0 + 12.0 + 4.0 + measure_text(window, t("agentSession", "goalChip"), xs) + 8.0,
            compact_width: COMPACT_CONTROL_PX,
        });
    }
    let mut right = vec![ToolbarControl {
        id: "model",
        priority: None,
        width: model_w,
        compact_width: COMPACT_CONTROL_PX,
    }];
    if context_ring_el.is_some() {
        right.push(ToolbarControl {
            id: "context",
            priority: Some(0),
            width: CONTEXT_RING_PX,
            compact_width: CONTEXT_RING_PX,
        });
    }
    // R1#48：草稿没存进去（orca 控件行收缩优先级 1 的那枚图标）
    let draft_unsaved = view.manager.draft_unsaved(&view.id);
    if draft_unsaved {
        right.push(ToolbarControl {
            id: "draft-unsaved",
            priority: Some(1),
            width: DRAFT_UNSAVED_PX,
            compact_width: DRAFT_UNSAVED_PX,
        });
    }
    // 菜单开着时成员不变（orca：`…` 弹层打开期间不重新分档），弹层挂着的那个控件也不收
    let fit = if view.more_controls_open {
        view.last_toolbar_fit.borrow().clone()
    } else {
        let keep_open = (view.mode_popover_open && has_permissions).then_some("permissions");
        fit_composer_toolbar(
            &left,
            &right,
            ToolbarMetrics {
                available: toolbar_available,
                primary_width: PRIMARY_BUTTON_PX,
                more_width: COMPACT_CONTROL_PX,
                left_gap: 2.0,
                right_gap: 6.0,
                group_gap: 8.0,
            },
            keep_open,
        )
    };
    *view.last_toolbar_fit.borrow_mut() = fit.clone();

    let completion_popup = view
        .completion
        .as_ref()
        .map(|popup| render_completion_popup(view, popup, gutter_x, tokens, typo, cx));
    let notices = render_composer_notices(view, tokens, typo, cx);
    let held_send_banner = render_held_send_banner(view, tokens, typo, cx);
    let reply_strip = render_reply_strip(view, state, tokens, typo, cx);
    // 输入卡下面那一行：左边分支芯片（首条消息前可切 worktree），右边订阅额度（`5h` / `7d` …），始终单行
    // 面板矮到 dock 开始收输入框时让出分支芯片（时间线与输入框优先）
    let dock_tight =
        view.dock_fit.level() >= mt_app_core::agent_session::chat_layout::DockFitLevel::Composer;
    let workspace_chip = (!dock_tight)
        .then(|| {
            super::workspace_chip::render_workspace_chip(view, state, tokens, typo, window, cx)
        })
        .flatten();
    let quota_bar = super::quota_bar::render_subscription_quota_bar(
        state,
        card_w,
        workspace_chip.as_ref().map(|c| c.natural_width_px),
        tokens,
        typo,
        window,
    );
    let has_quota_bar = quota_bar.is_some() || workspace_chip.is_some();
    let footer_row = has_quota_bar.then(|| {
        div()
            .id("agent-composer-footer")
            .debug_selector(|| "agent-composer-footer".into())
            .w_full()
            .pt(px(6.0))
            .px(px(super::quota_bar::FOOTER_PAD_X_PX))
            .flex()
            .items_center()
            .gap_x(px(super::quota_bar::FOOTER_GAP_PX))
            .children(workspace_chip.map(|c| c.element))
            .children(quota_bar)
            .into_any_element()
    });

    // 浮层（模型·effort / 权限 / 更多控件 / 上下文环详情）挂在输入卡正上方：
    // 模型弹层右对齐（pill 文字会变，只有右边缘稳定）；权限与「…」左对齐到各自按钮
    let card_inset = CARD_CHROME_PX / 2.0;
    let permission_inset = card_inset
        + if fit.hides("attach") {
            0.0
        } else {
            ATTACH_BUTTON_PX + 2.0
        };
    // 开关仍是四个布尔位（同一时刻至多一个为真）；开合动画按它们推进，关掉的那张反向播完才卸下
    let has_context_ring = context_ring_el.is_some();
    let wanted_popover = if view.model_popover_open {
        Some(ComposerPopover::Model)
    } else if view.mode_popover_open && has_permissions {
        Some(ComposerPopover::Mode)
    } else if view.more_controls_open {
        Some(ComposerPopover::More)
    } else if view.context_popover_open && has_context_ring {
        Some(ComposerPopover::Context)
    } else {
        None
    };
    let popover_frame = view.popover_motion.frame(wanted_popover, window);
    // 打开那一帧读的是上一帧的触发钮位置，读完再清掉这一帧不画的那几颗
    view.popover_motion.forget_triggers(|kind| match kind {
        ComposerPopover::Model => true,
        ComposerPopover::Mode => has_permissions && !fit.hides("permissions"),
        ComposerPopover::More => !fit.hidden.is_empty(),
        ComposerPopover::Context => has_context_ring && !fit.hides("context"),
    });
    let active_popover: Option<AnyElement> = popover_frame.and_then(|frame| {
        let (card, align) = match frame.kind {
            ComposerPopover::Model => (
                render_model_effort_popover(view, state, tokens, typo, cx),
                PopoverAlign::End(card_inset),
            ),
            ComposerPopover::Mode => (
                render_mode_popover(view, state, tokens, typo, cx),
                PopoverAlign::Start(if fit.hides("permissions") {
                    card_inset
                } else {
                    permission_inset
                }),
            ),
            // 退场途中控件行重新分档、已没有收起来的控件：空卡不必再收一遍
            ComposerPopover::More if !frame.interactive && fit.hidden.is_empty() => return None,
            ComposerPopover::More => (
                render_more_controls_popover(state, &fit, tokens, typo, cx),
                PopoverAlign::Start(card_inset),
            ),
            ComposerPopover::Context => (
                render_context_popover(state, tokens, typo, cx)?,
                PopoverAlign::End(card_inset),
            ),
        };
        Some(anchor_popover(
            frame.wrap(card, tokens),
            align,
            gutter_x,
            typo,
        ))
    });

    let attachments_bar = render_attachments_bar(view, tokens, typo, window, cx);

    // Textarea 挂载原子 InlineToken 渲染与点击回调；图片 chip 的编号跟此刻的缩略图行走
    let view_weak_click = cx.entity().downgrade();
    let image_row: Rc<[String]> = image_row(&view.attachments).into();
    let textarea_el = Textarea::new(&view.composer_input)
        .appearance(false)
        .token(move |ctx: &InlineTokenContext, _window, _cx| {
            render_inline_pill(ctx, tokens, typo, &image_row)
        })
        .on_token_click(move |ev, window, cx| {
            let _ = view_weak_click.update(cx, |this, cx| {
                this.on_inline_token_clicked(ev, window, cx);
            });
        });

    // ── 控件行 ──
    let left_group = div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(2.0))
        .when(!fit.hides("attach"), |el| {
            el.child(render_attach_button(tokens, cx))
        })
        .when(has_permissions && !fit.hides("permissions"), |el| {
            el.child(render_permission_button(view, state, tokens, cx))
        })
        .when(in_plan && !fit.hides("plan"), |el| {
            el.child(render_plan_chip(fit.compact, tokens, typo, cx))
        })
        .when(in_goal && !fit.hides("goal"), |el| {
            el.child(super::goal::render_goal_chip(fit.compact, tokens, typo, cx))
        })
        .when(!fit.hidden.is_empty(), |el| {
            el.child(
                div()
                    .id("agent-more-controls-btn")
                    .relative()
                    .size(px(COMPACT_CONTROL_PX))
                    .flex_none()
                    .rounded(px(6.0))
                    .when(view.more_controls_open, |el| el.bg(tokens.hover_bg))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(move |s| s.bg(tokens.hover_bg))
                    .wave_rounded(px(6.0))
                    .tip(t("agentSession", "moreControlsTip"))
                    .child(icon(ICON_ELLIPSIS, 14.0, tokens.text_muted))
                    .child(view.popover_motion.probe(ComposerPopover::More))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                            cx.stop_propagation();
                            this.toggle_more_controls(cx);
                        }),
                    ),
            )
        });
    let primary = render_primary_button(send_state, preview, blocked_reason, tokens, cx);
    let right_group = div()
        .flex_1()
        .min_w_0()
        .flex()
        .items_center()
        .justify_end()
        .gap(px(6.0))
        .when(draft_unsaved && !fit.hides("draft-unsaved"), |el| {
            el.child(render_draft_unsaved_icon(tokens))
        })
        .child(render_model_pill(
            view,
            &pill,
            fit.compact,
            tokens,
            typo,
            cx,
        ))
        .when(!fit.hides("context"), |el| el.children(context_ring_el))
        .child(primary);
    let toolbar = div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .when(fit.wraps, |el| el.flex_wrap())
        .text_color(tokens.text_subtle)
        .child(left_group)
        .child(right_group);

    // 补全浮层 / 各弹窗浮在输入卡（连同编辑排队横幅）正上方，绝对定位、不占布局高度：
    // 放进文档流会把 Composer 撑高、压矮时间线，整页随之往上跳一截。各卡片自身 `occlude()`，
    // 盖在时间线上时滚轮 / 悬停 / 点击不漏到下面的消息行；卡片两侧的透明区照常穿透。
    let popover_layer = (completion_popup.is_some() || active_popover.is_some()).then(|| {
        div()
            .absolute()
            .left_0()
            .right_0()
            .bottom_full()
            .flex()
            .flex_col()
            .children(completion_popup)
            .children(active_popover)
    });

    let input_region = div()
        .key_context(COMPOSER_CONTEXT)
        .w_full()
        .flex()
        .justify_center()
        .px(px(gutter_x))
        .pt(px(8.0))
        .pb(px(if has_quota_bar { 10.0 } else { 16.0 }))
        // 捕获阶段优先拦截 `input::Paste`：外部文件 / 截图 / 路径 / >=32KB 长文本转 pill；
        // 仅主输入框有焦点时生效，避免拦截排队编辑框或弹层搜索框的粘贴。
        .capture_action(cx.listener(|this, _: &Paste, window, cx| {
            if !this
                .composer_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            {
                return;
            }
            if this.try_paste_clipboard_attachment(window, cx) {
                cx.stop_propagation();
            }
        }))
        // ↑ / ↓ / Tab 在 Textarea 里绑着 `MoveUp` / `MoveDown` / `IndentInline`，动作处理完按键就不再
        // 冒泡，下面的 `on_key_down` 收不到 —— 补全菜单与历史浏览要在捕获阶段先截（同模型弹层）。
        // 只认主输入框有焦点：排队编辑框、弹层里的搜索框也在这棵子树下，它们的方向键归它们自己
        .capture_action(cx.listener(|this, _: &MoveUp, window, cx| {
            composer_nav_action(this, ComposerNavKey::Up, window, cx);
        }))
        .capture_action(cx.listener(|this, _: &MoveDown, window, cx| {
            composer_nav_action(this, ComposerNavKey::Down, window, cx);
        }))
        .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
            // 空输入框里显示着提示建议（R1#42）：Tab 接受它
            if composer_accept_suggestion(this, window, cx) {
                cx.stop_propagation();
                return;
            }
            composer_nav_action(this, ComposerNavKey::Tab, window, cx);
        }))
        // Markdown 行键（R1#41）：Shift+Enter 续写列表 / 代码块换行，Shift+Tab 反缩进，
        // 草稿末尾闭合围栏上 → 跳出代码块（这几个键同样被 Textarea 绑成动作，捕获阶段先截）
        .capture_action(cx.listener(|this, action: &Enter, window, cx| {
            if action.shift
                && !action.secondary
                && composer_markdown_action(this, MarkdownKey::Enter, true, window, cx)
            {
                cx.stop_propagation();
            }
        }))
        .capture_action(cx.listener(|this, _: &OutdentInline, window, cx| {
            if composer_markdown_action(this, MarkdownKey::Tab, true, window, cx) {
                cx.stop_propagation();
            }
        }))
        .capture_action(cx.listener(|this, _: &MoveRight, window, cx| {
            if composer_accept_suggestion(this, window, cx)
                || composer_markdown_action(this, MarkdownKey::ArrowRight, false, window, cx)
            {
                cx.stop_propagation();
            }
        }))
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
            this.handle_composer_key_down(event, window, cx);
        }))
        // 单独按住 Ctrl/Cmd ≥150ms：主圆钮改形（松键、按别的键、失焦时还原）
        .on_modifiers_changed(
            cx.listener(|this, event: &ModifiersChangedEvent, _window, cx| {
                this.on_composer_modifiers_changed(event, cx);
            }),
        )
        .child(
            apply_max_w(div().w_full())
                .flex()
                .flex_col()
                .children(notices)
                .children(held_send_banner)
                .child(
                    div()
                        .w_full()
                        .id("agent-composer-card")
                        .debug_selector(|| "agent-composer-card".into())
                        .p(px(6.0))
                        .rounded(px(tokens.composer_radius))
                        .bg(tokens.composer_bg)
                        .border_1()
                        .border_color(if composer_focused {
                            tokens.composer_focus_border
                        } else {
                            tokens.composer_border
                        })
                        .when(tokens.shadow_strength > 0.05, |el| el.shadow_xs())
                        .when_some(composer_glow_shadow(view, tokens, window), |el, shadow| {
                            el.shadow(shadow)
                        })
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .children(reply_strip)
                        .children(attachments_bar)
                        // 编辑区最小 48px（`min-h-12`），点到单行下面的空白也聚焦输入框
                        .child(
                            div()
                                .px(px(EDITOR_PAD_X_PX))
                                .py(px(4.0))
                                .min_h(px(48.0))
                                .text_color(tokens.text_strong)
                                .cursor_text()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                                        this.focus_composer(window, cx);
                                    }),
                                )
                                .child(textarea_el),
                        )
                        .child(toolbar),
                )
                .children(footer_row),
        );

    div()
        .flex_none()
        .w_full()
        .flex()
        .flex_col()
        .children(queued_bar)
        .child(
            div()
                .relative()
                .w_full()
                .flex()
                .flex_col()
                .child(input_region)
                .children(popover_layer),
        )
        .into_any_element()
}

/// 浮层在输入列里的对齐方式（参数是距输入卡外沿的内缩）。
#[derive(Clone, Copy)]
enum PopoverAlign {
    Start(f32),
    End(f32),
}

/// 把一张浮层卡片摆到输入卡正上方（与输入卡同一列、同一外围留白，间距 4px）。
fn anchor_popover(
    card: AnyElement,
    align: PopoverAlign,
    gutter_x: f32,
    typo: ChatTypography,
) -> AnyElement {
    let mut column = div().w_full().flex();
    column = match align {
        PopoverAlign::Start(inset) => column.justify_start().pl(px(inset)),
        PopoverAlign::End(inset) => column.justify_end().pr(px(inset)),
    };
    if let Some(w) = typo.max_width_px {
        column = column.max_w(px(w));
    }
    div()
        .w_full()
        .flex()
        .justify_center()
        .px(px(gutter_x))
        .pb(px(4.0))
        .child(column.child(card))
        .into_any_element()
}

/// 32px 主圆钮（orca `NativeChatComposerPrimaryButton`）：Send / Stop / 按住 Ctrl 的改形。
/// 连击只认第一下（`click_count > 1` 丢弃，orca `event.detail > 1`）。
fn render_primary_button(
    send_state: ComposerSendState,
    preview: Option<SteerPreview>,
    blocked_reason: Option<&'static str>,
    tokens: ChatTokens,
    cx: &mut Context<AgentSessionView>,
) -> AnyElement {
    let round = |id: &'static str| {
        div()
            .id(id)
            .size(px(PRIMARY_BUTTON_PX))
            .flex_none()
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
    };
    if let Some(preview) = preview {
        let interrupts = steer_preview_interrupts(preview, send_state);
        let (shape, label) = match preview {
            SteerPreview::Queue => (ICON_LIST_END, t("agentSession", "queue")),
            _ if interrupts => (ICON_CIRCLE_STOP, t("agentSession", "interruptAndSend")),
            SteerPreview::Steer => (ICON_CORNER_DOWN_RIGHT, t("agentSession", "steer")),
            SteerPreview::SteerQueued => (
                ICON_CORNER_DOWN_RIGHT,
                t("agentSession", "previewSteerQueued"),
            ),
        };
        return round("agent-steer-preview-btn")
            .debug_selector(|| "agent-steer-preview-btn".into())
            .bg(tokens.accent)
            .cursor_pointer()
            .hover(move |s| s.bg(tokens.primary_hover))
            .wave_tint(px(9999.0), tokens.primary_fg)
            .tip(label)
            .child(icon(shape, 16.0, tokens.primary_fg))
            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                if ev.click_count() > 1 {
                    return;
                }
                this.perform_steer_preview(preview, window, cx);
            }))
            .into_any_element();
    }
    match send_state.primary {
        PrimaryButton::Stop { stopping } => round("agent-primary-stop-btn")
            .bg(tokens.muted_bg)
            .tip(if stopping {
                t("agentSession", "statusStopping")
            } else {
                t("agentSession", "stopAgent")
            })
            .child(icon(ICON_STOP, 14.0, tokens.text_strong))
            .when(stopping, |btn| btn.opacity(0.5))
            .when(!stopping, |btn| {
                btn.cursor_pointer()
                    .hover(move |s| s.bg(tokens.hover_bg))
                    .wave_full()
                    .on_click(cx.listener(|this, ev: &ClickEvent, _window, cx| {
                        if ev.click_count() > 1 {
                            return;
                        }
                        this.request_stop_with_debounce(cx);
                    }))
            })
            .into_any_element(),
        PrimaryButton::Send { disabled } => {
            let shortcut = submit_shortcut_label();
            let tip: SharedString = match (blocked_reason, alternate_send_hint(send_state)) {
                (Some(reason), _) => reason.into(),
                (None, Some(AlternateSendHint::Steer)) => {
                    tr!("agentSession", "alternateSteerHint", shortcut = shortcut).into()
                }
                (None, Some(AlternateSendHint::Queue)) => {
                    tr!("agentSession", "alternateQueueHint", shortcut = shortcut).into()
                }
                (None, Some(AlternateSendHint::InterruptAndSend)) => tr!(
                    "agentSession",
                    "alternateInterruptHint",
                    shortcut = shortcut
                )
                .into(),
                (None, None) => t("agentSession", "send").into(),
            };
            round("agent-send-btn")
                .bg(if disabled {
                    ui::with_alpha(tokens.text_strong, 0.12)
                } else {
                    tokens.accent
                })
                .tip(tip)
                .child(icon(
                    ICON_ARROW_UP,
                    16.0,
                    if disabled {
                        tokens.text_muted
                    } else {
                        tokens.primary_fg
                    },
                ))
                .when(!disabled, |btn| {
                    btn.cursor_pointer()
                        .hover(move |s| s.bg(tokens.primary_hover))
                        .wave_tint(px(9999.0), tokens.primary_fg)
                })
                .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                    if disabled || ev.click_count() > 1 {
                        return;
                    }
                    this.submit_composer_primary(window, cx);
                }))
                .into_any_element()
        }
    }
}

/// `+` 附件按钮（orca `NativeChatAttachButton`：32px ghost、「Attach file」，任意文件）。
fn render_attach_button(tokens: ChatTokens, cx: &mut Context<AgentSessionView>) -> AnyElement {
    div()
        .id("agent-attach-img")
        .size(px(ATTACH_BUTTON_PX))
        .flex_none()
        .rounded(px(8.0))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |s| s.bg(tokens.hover_bg))
        .wave_rounded(px(8.0))
        .tip(t("agentSession", "attachFile"))
        .child(icon(ICON_PLUS, 16.0, tokens.text_muted))
        .on_click(cx.listener(|this, _, window, cx| {
            this.pick_attachment_files(window, cx);
        }))
        .into_any_element()
}

/// 只有图标的 28px 权限按钮（orca `NativeChatComposerPermissionPicker` 的触发钮）。
fn render_permission_button(
    view: &AgentSessionView,
    state: &AgentThreadState,
    tokens: ChatTokens,
    cx: &mut Context<AgentSessionView>,
) -> AnyElement {
    let shown = shown_permission_mode(state);
    let is_working = matches!(
        state.status,
        AgentRunStatus::Working | AgentRunStatus::Stopping
    );
    let tip: SharedString = match view.applied_turn_mode {
        Some(applied) if is_working && applied != state.permission_mode => tr!(
            "agentSession",
            "modeNextEffectiveTip",
            next = permission_mode_label(state.permission_mode),
            current = permission_mode_label(applied)
        )
        .into(),
        _ => permission_mode_label(shown).into(),
    };
    let icon_color = if shown == PermissionMode::FullAccess {
        tokens.warning
    } else {
        tokens.text_muted
    };
    div()
        .id("agent-mode-picker")
        .relative()
        .size(px(PERMISSION_BUTTON_PX))
        .flex_none()
        .rounded(px(6.0))
        .when(view.mode_popover_open, |el| el.bg(tokens.hover_bg))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |s| s.bg(tokens.hover_bg))
        .wave_rounded(px(6.0))
        .tip(tip)
        .child(icon(permission_mode_icon(shown), 14.0, icon_color))
        .child(view.popover_motion.probe(ComposerPopover::Mode))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                this.toggle_mode_popover(window, cx);
            }),
        )
        .into_any_element()
}

/// 输入卡捕获阶段截下的 `MoveUp` / `MoveDown` / `IndentInline`：主输入框有焦点、补全菜单或
/// 历史浏览用掉了这个键时停止传播（输入框就不再移光标 / 插缩进），否则原样放行。
fn composer_nav_action(
    this: &mut AgentSessionView,
    key: ComposerNavKey,
    window: &mut Window,
    cx: &mut Context<AgentSessionView>,
) {
    if !this
        .composer_input
        .read(cx)
        .focus_handle(cx)
        .is_focused(window)
    {
        return;
    }
    // 动作不经 `on_key_down`：「按了别的键就还原 Ctrl 改形」在这里补上
    this.cancel_steer_chord(cx);
    if this.handle_composer_nav_key(key, true, window, cx) {
        cx.stop_propagation();
    }
}

/// 输入卡捕获阶段截下的 Tab / →：主输入框有焦点、空着且显示着提示建议时接受建议（R1#42）。
fn composer_accept_suggestion(
    this: &mut AgentSessionView,
    window: &mut Window,
    cx: &mut Context<AgentSessionView>,
) -> bool {
    if !this
        .composer_input
        .read(cx)
        .focus_handle(cx)
        .is_focused(window)
    {
        return false;
    }
    if this.try_accept_prompt_suggestion(window, cx) {
        this.cancel_steer_chord(cx);
        return true;
    }
    false
}

/// 输入卡捕获阶段截下的 Markdown 行键动作：只认主输入框有焦点（排队编辑框、弹层搜索框也在这棵
/// 子树下）；命中就返回 `true`，调用方停止传播。
fn composer_markdown_action(
    this: &mut AgentSessionView,
    key: MarkdownKey,
    shift: bool,
    window: &mut Window,
    cx: &mut Context<AgentSessionView>,
) -> bool {
    if !this
        .composer_input
        .read(cx)
        .focus_handle(cx)
        .is_focused(window)
    {
        return false;
    }
    this.cancel_steer_chord(cx);
    this.try_markdown_key(key, shift, window, cx)
}

/// 两枚同尺寸图标叠放，组悬停时从 `rest` 换成 `hovered`（orca `group-hover:hidden` /
/// `hidden group-hover:block`）。
///
/// 只切 visibility，**不能在 `group_hover` 里切 display**：gpui 在 prepaint 阶段还拿不到组的
/// hitbox（组 hitbox 在 paint 时才登记），按「没悬停」把 `display: none` 的子树整枝跳过 prepaint；
/// paint 时组已悬停、改按 flex 去画这棵没 prepaint 过的子树，gpui-fast 直接 abort
/// 「must call prepaint before paint」（B4 E2E P0）。visibility / opacity 只在 paint 时生效，
/// 子树每帧都照常 prepaint。`e2e_fix_tests` 里有扫源码的守门测试。
pub(super) fn hover_swap_icons(
    group: impl Into<SharedString>,
    size: f32,
    rest: impl IntoElement,
    hovered: impl IntoElement,
) -> gpui::Div {
    let group = group.into();
    div()
        .relative()
        .flex_none()
        .size(px(size))
        .child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .group_hover(group.clone(), |s| s.invisible())
                .child(rest),
        )
        .child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .invisible()
                .group_hover(group, |s| s.visible())
                .child(hovered),
        )
}

/// Plan 芯片（orca `NativeChatComposerPlanChip`：secondary xs、PencilRuler 悬停换成 X、
/// 「Exit plan mode」；点击只退出 Plan，权限档保持原值）。
fn render_plan_chip(
    compact: bool,
    tokens: ChatTokens,
    typo: ChatTypography,
    cx: &mut Context<AgentSessionView>,
) -> AnyElement {
    div()
        .id("agent-plan-mode-chip")
        .debug_selector(|| "agent-plan-mode-chip".into())
        .group("agent-plan-chip")
        .h(px(24.0))
        .flex_none()
        .px(px(if compact { 6.0 } else { 8.0 }))
        .rounded(px(6.0))
        .bg(tokens.muted_bg)
        .flex()
        .items_center()
        .gap(px(4.0))
        .text_size(typo.xs_size())
        .text_color(tokens.text_body)
        .cursor_pointer()
        .hover(move |s| s.bg(tokens.hover_bg))
        .wave_full()
        .tip(t("agentSession", "exitPlanMode"))
        .child(hover_swap_icons(
            "agent-plan-chip",
            12.0,
            icon(ICON_PENCIL_RULER, 12.0, tokens.text_body),
            icon(ICON_X, 12.0, tokens.text_body),
        ))
        .when(!compact, |el| el.child(t("agentSession", "modePlan")))
        .on_click(cx.listener(|this, ev: &ClickEvent, window, cx| {
            if ev.click_count() > 1 {
                return;
            }
            this.exit_plan_mode(cx);
            this.more_controls_open = false;
            this.focus_composer(window, cx);
            cx.notify();
        }))
        .into_any_element()
}

/// 模型 · 选项 pill（orca `NativeChatSessionOptionPickerTrigger`：ghost xs、最大 256px，
/// 模型名正文色 + 选项值淡色 + 12px chevron；compact 档换成 SlidersHorizontal 图标）。
#[allow(clippy::too_many_arguments)]
fn render_model_pill(
    view: &AgentSessionView,
    pill: &ModelPillLabel,
    compact: bool,
    tokens: ChatTokens,
    typo: ChatTypography,
    cx: &mut Context<AgentSessionView>,
) -> AnyElement {
    let tip: SharedString = if pill.options.is_empty() {
        pill.model.clone().into()
    } else {
        format!("{} · {}", pill.model, pill.options).into()
    };
    div()
        .id("agent-model-effort-picker")
        .relative()
        .h(px(24.0))
        .min_w_0()
        .max_w(px(MODEL_PILL_MAX_PX))
        .px(px(if compact { 5.0 } else { 8.0 }))
        .rounded(px(6.0))
        .when(view.model_popover_open, |el| el.bg(tokens.hover_bg))
        .flex()
        .items_center()
        .gap(px(4.0))
        .text_size(typo.xs_size())
        .cursor_pointer()
        .hover(move |s| s.bg(tokens.hover_bg))
        .wave_rounded(px(6.0))
        .tip(tip)
        .when(compact, |el| {
            el.child(icon(ICON_SLIDERS, 14.0, tokens.text_muted))
        })
        .when(!compact, |el| {
            el.child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(tokens.text_body)
                    .child(pill.model.clone()),
            )
            .when(!pill.options.is_empty(), |el| {
                el.child(
                    div()
                        .flex_none()
                        .text_color(tokens.text_subtle)
                        .child(pill.options.clone()),
                )
            })
            .child(icon(ICON_CHEVRON_DOWN, 12.0, tokens.text_subtle))
        })
        .child(view.popover_motion.probe(ComposerPopover::Model))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                this.toggle_model_popover(window, cx);
            }),
        )
        .into_any_element()
}

/// 行内原子 pill（orca `promptPill` Badge）：全圆角、边框、secondary 底、左右 6px、xs medium、muted 色、
/// 12px 图标；选中 ring-1。文件只写文件名（彩色文件类型图标、悬停完整路径）；技能写名字 + Package 图标；
/// 长粘贴写「Pasted text」，落盘文件丢了写「Paste not saved」（FileX、虚线、70% 透明）；图片 chip 写
/// 「Image #N」（N 是它的图在缩略图行 `image_row` 里的位置，悬停显示图片名、文件存在时可点击打开大图预览，
/// 对齐 t3code `ImageContextChip`），图不在行里了写「Image removed」（ImageOff，不可点）。
fn render_inline_pill(
    ctx: &InlineTokenContext,
    tokens: ChatTokens,
    typo: ChatTypography,
    image_row: &[String],
) -> AnyElement {
    let selected = ctx.is_selected();
    let decoded = decode_pill_token_id(ctx.token().id().as_ref());
    let mut clickable = true;
    let mut unavailable = false;
    let mut tip: Option<SharedString> = None;
    let (icon_el, text): (AnyElement, SharedString) = match &decoded {
        Some(InlinePillKind::File { rel_path }) => {
            let trimmed = rel_path.trim_end_matches(['/', '\\']);
            let is_dir = trimmed.len() != rel_path.len();
            let name = Path::new(trimmed)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(trimmed)
                .to_string();
            tip = Some(rel_path.clone().into());
            let el = if is_dir {
                mt_ui::icons::FileIcon::folder(false)
                    .size(px(12.0))
                    .into_any_element()
            } else {
                mt_ui::icons::FileIcon::new(&name, false, false)
                    .size(px(12.0))
                    .into_any_element()
            };
            (el, name.into())
        }
        Some(InlinePillKind::Skill { name }) => (
            icon(ICON_PACKAGE, 12.0, tokens.text_muted).into_any_element(),
            name.clone().into(),
        ),
        Some(InlinePillKind::PastedText { path, .. }) => {
            if Path::new(path).is_file() {
                (
                    icon(ICON_CLIPBOARD, 12.0, tokens.text_muted).into_any_element(),
                    t("agentSession", "pastedTextPill").into(),
                )
            } else {
                unavailable = true;
                tip = Some(t("agentSession", "pasteNotSavedTip").into());
                (
                    icon(ICON_FILE_X, 12.0, tokens.text_muted).into_any_element(),
                    t("agentSession", "pasteNotSaved").into(),
                )
            }
        }
        Some(InlinePillKind::Image { path, name }) => {
            let in_row = image_row_number(image_row, path).is_some();
            let exists = in_row && Path::new(path).is_file();
            clickable = exists;
            if in_row {
                let display = if is_pasted_image_path(path) {
                    t("agentSession", "pastedImageName").to_string()
                } else if !name.is_empty() {
                    name.clone()
                } else {
                    Path::new(path)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or(path)
                        .to_string()
                };
                tip = Some(display.into());
            }
            let (shape, text) = image_chip_face(path, image_row);
            (
                icon(shape, 12.0, tokens.text_muted).into_any_element(),
                text,
            )
        }
        None => (
            icon(ICON_FILE, 12.0, tokens.text_muted).into_any_element(),
            ctx.token().label().clone(),
        ),
    };

    div()
        .id("agent-inline-pill")
        .flex()
        .items_center()
        .gap(px(4.0))
        .px(px(6.0))
        .h(ctx.line_height())
        .max_w(ctx.available_width())
        .rounded_full()
        .bg(tokens.pill_bg)
        .border_1()
        .border_color(if selected {
            tokens.ring
        } else {
            tokens.border_soft
        })
        .when(unavailable, |el| el.border_dashed().opacity(0.7))
        .text_size(typo.xs_size())
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(tokens.text_muted)
        .when(clickable, |el| el.cursor_pointer())
        .when_some(tip, |el, tip| el.tip(tip))
        .child(div().flex_none().child(icon_el))
        .child(div().min_w_0().truncate().child(text))
        .into_any_element()
}

/// 渲染输入框上方附件区：
/// - 图片附件使用 `gpui_component::attachment::Attachment`（56px 方形、`×` 移除、多图左下 `#n` 徽标、
///   丢失文件 `Failed` 红框 + 重选重试、点击放大预览）；
/// - 非图片文件引用渲染轻量胶囊。
///
/// 图片只解 56px 方块那么大的一份（`chat_image_cache::ChatImageAsset`，随视图释放）：别给
/// `AttachmentMedia::src` 传路径——那会走 gpui 的 `img(path)`，粘进来的截图按原图整张解码、
/// 常驻到进程退出。
fn render_attachments_bar(
    view: &AgentSessionView,
    tokens: ChatTokens,
    typo: ChatTypography,
    window: &mut Window,
    cx: &mut Context<AgentSessionView>,
) -> Option<gpui::Div> {
    if view.attachments.is_empty() && !view.has_visible_preparing_images() {
        return None;
    }
    let mut image_ordinal = 0usize;
    let preparing_slots: Vec<_> = view
        .preparing_images
        .iter()
        .filter(|slot| !slot.hidden_duplicate)
        .cloned()
        .collect();

    Some(
        div()
            .w_full()
            .px(editor_text_inset())
            .pt(px(2.0))
            .pb(px(4.0))
            .flex()
            .flex_wrap()
            .items_end()
            .gap(px(8.0))
            .children(view.attachments.iter().enumerate().map(|(aidx, att)| {
                match att {
                    MessageAttachment::LocalImage { name, path } => {
                        image_ordinal += 1;
                        let ord = image_ordinal;
                        let path_buf = PathBuf::from(path);
                        let exists = path_buf.is_file();
                        // 丢了的粘贴图没法「重新附加」，只给移除（orca `NativeChatUnavailableImageChip`）
                        let pasted = is_pasted_image_path(path);
                        // 粘贴的图片名写「Pasted image」，不露 `clip-<ms>.png`（orca R2#16）
                        let label = if pasted {
                            t("agentSession", "pastedImageName").to_string()
                        } else if name.is_empty() {
                            Path::new(path)
                                .file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or(path)
                                .to_string()
                        } else {
                            name.clone()
                        };
                        let weak_rm = cx.entity().downgrade();
                        let weak_click = cx.entity().downgrade();
                        let weak_retry = cx.entity().downgrade();

                        let mut media = AttachmentMedia::new();
                        if exists {
                            // 竖排无正文的附件卡是 3.5rem 的方块（gpui-component `Size::Medium`
                            // 的 `height`），图铺满它
                            let side = window.rem_size() * 3.5;
                            let key = ChatImageKey::new(
                                gpui::Resource::Path(std::sync::Arc::from(path_buf.as_path())),
                                gpui::size(side, side),
                                ChatImageFit::Cover,
                                window.scale_factor(),
                            );
                            if let Some(Ok(thumb)) = view.chat_images.use_image(&key, window, cx) {
                                media = media.src(gpui::ImageSource::Render(thumb.image));
                            }
                        }
                        let mut card = Attachment::new()
                            .id(SharedString::from(format!("agent-img-att-{aidx}")))
                            .axis(Axis::Vertical)
                            .with_size(gpui_component::Size::Medium)
                            .status(if exists {
                                AttachmentStatus::Complete
                            } else {
                                AttachmentStatus::Failed
                            })
                            .media(media)
                            .tooltip(if exists {
                                SharedString::from(label.clone())
                            } else if pasted {
                                SharedString::from(t("agentSession", "pastedImageNotBroughtBack"))
                            } else {
                                SharedString::from(tr!(
                                    "agentSession",
                                    "imageNotBroughtBack",
                                    name = label.as_str()
                                ))
                            })
                            .on_remove(move |_, window, cx| {
                                // × 浮在卡片右上角、与整卡点击层是兄弟：gpui 的命中不互相遮挡，
                                // 圆心落在卡片内时两个都收到点击。× 画在上层、先收到，就地截住，
                                // 不然删图的同时还会打开查看器（B9 E2E；orca 的 × 与缩略图按钮是
                                // 兄弟节点，点击本来就不会传到缩略图上）
                                cx.stop_propagation();
                                let _ = weak_rm.update(cx, |this, cx| {
                                    this.remove_attachment(aidx, window, cx);
                                });
                            });

                        if exists {
                            let preview_path = path_buf.clone();
                            let preview_name = label.clone();
                            card = card.on_click(move |_, window, cx| {
                                let _ = weak_click.update(cx, |this, cx| {
                                    let (gallery, index) =
                                        this.composer_image_gallery(&preview_path);
                                    let (gallery, index) = if gallery.is_empty() {
                                        (vec![(preview_path.clone(), preview_name.clone())], 0)
                                    } else {
                                        (gallery, index)
                                    };
                                    this.open_image_preview(gallery, index, window, cx);
                                });
                            });
                        } else if !pasted {
                            card = card.on_retry(move |_, window, cx| {
                                let _ = weak_retry.update(cx, |this, cx| {
                                    this.replace_missing_image(aidx, window, cx);
                                });
                            });
                        }

                        div()
                            .debug_selector(move || format!("agent-img-att-{aidx}"))
                            .relative()
                            .flex_none()
                            .child(card)
                            // 每张图都编号（只有 1 张也写 `#1`，与发送时的 `[Image #k]` 对应）：
                            // 左下距边 2px、全圆角胶囊、background/85 底、3xs、正文色
                            .child(
                                div()
                                    .absolute()
                                    .left(px(2.0))
                                    .bottom(px(2.0))
                                    .px(px(4.0))
                                    .rounded_full()
                                    .bg(ui::with_alpha(tokens.canvas_solid, 0.85))
                                    .text_size(typo.xxs_size() * 0.85)
                                    .text_color(tokens.text_body)
                                    .child(format!("#{ord}")),
                            )
                            .into_any_element()
                    }
                    MessageAttachment::FileMention { display, path } => {
                        let n = if display.is_empty() { path } else { display };
                        div()
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .bg(tokens.pill_bg)
                            .border_1()
                            .border_color(tokens.border_soft)
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .text_size(typo.xxs_size())
                            .text_color(tokens.text_body)
                            .child(icon(ICON_FILE, 11.5, tokens.accent))
                            .child(format!("@{n}"))
                            .child(
                                div()
                                    .id(SharedString::from(format!("rm-att-{aidx}")))
                                    .p(px(2.0))
                                    .rounded(px(4.0))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(tokens.hover_bg))
                                    .wave_rounded(px(4.0))
                                    .child(icon(ICON_CLOSE, 10.5, tokens.text_muted))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.remove_attachment(aidx, window, cx);
                                    })),
                            )
                            .into_any_element()
                    }
                }
            }))
            .children(preparing_slots.into_iter().map(|slot| {
                let slot_id = slot.id;
                let slot_name = slot.name;
                let side = window.rem_size() * 3.5;
                div()
                    .id(SharedString::from(format!("agent-img-prep-{slot_id}")))
                    .debug_selector(move || format!("agent-img-prep-{slot_id}"))
                    .relative()
                    .flex_none()
                    .size(side)
                    .rounded(px(8.0))
                    .overflow_hidden()
                    .bg(tokens.muted_bg)
                    .border_1()
                    .border_color(tokens.border_soft)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(super::pulse::breathe(
                        div().flex().items_center().justify_center().child(icon(
                            super::icons::ICON_IMAGE,
                            18.0,
                            tokens.text_muted,
                        )),
                        std::time::Duration::from_secs(2),
                        super::pulse::pulse_curve,
                    ))
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .right_0()
                            .bottom_0()
                            .px(px(3.0))
                            .py(px(1.0))
                            .bg(ui::with_alpha(tokens.canvas_solid, 0.85))
                            .text_size(typo.xxs_size() * 0.85)
                            .text_color(tokens.text_body)
                            .truncate()
                            .text_center()
                            .child(t("agentSession", "imagePreparing")),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "agent-img-prep-cancel-{slot_id}"
                            )))
                            .absolute()
                            .top(px(2.0))
                            .right(px(2.0))
                            .size(px(16.0))
                            .rounded_full()
                            .bg(ui::with_alpha(tokens.canvas_solid, 0.88))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(tokens.hover_bg))
                            .tip(tr!(
                                "agentSession",
                                "cancelPreparingImage",
                                name = slot_name.as_str()
                            ))
                            .child(icon(ICON_X, 10.0, tokens.text_muted))
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                cx.stop_propagation();
                                this.cancel_preparing_image(slot_id, cx);
                            })),
                    )
                    .into_any_element()
            })),
    )
}

/// 排队卡拖拽重排的载荷（只在同一会话的排队卡里有效）。
#[derive(Clone)]
pub(crate) struct QueuedDrag {
    session: SharedString,
    queue_id: u64,
    from_index: usize,
}

impl QueuedDrag {
    pub(super) fn is_for(&self, id: &mt_app_core::agent_session::AgentSessionId) -> bool {
        self.session.as_ref() == id.0.as_str()
    }

    pub(super) fn queue_id(&self) -> u64 {
        self.queue_id
    }

    #[cfg(test)]
    pub(super) fn for_test(
        id: &mt_app_core::agent_session::AgentSessionId,
        queue_id: u64,
        from_index: usize,
    ) -> Self {
        Self {
            session: id.0.clone().into(),
            queue_id,
            from_index,
        }
    }
}

/// 排队卡（orca `NativeChatQueuedMessages`）：卡头 32px（展开写 Queued / Paused，折叠写 N queued），
/// 暂停时 Clear all + Resume，≥2 条时 Send all；每行 ListEnd 图标（悬停换拖拽把手）+ 单行正文 +
/// 悬停才出的编辑 / 删除 + 常驻「立即发送」三态钮；编辑在卡片那一行里原地进行。行数上限与
/// dock 放不下时自动折起见 `queue_room`（R2#21）。
fn render_queued_card(
    view: &AgentSessionView,
    state: &AgentThreadState,
    tokens: ChatTokens,
    typo: ChatTypography,
    cx: &mut Context<AgentSessionView>,
) -> Option<gpui::Div> {
    if state.queued_prompts.is_empty() {
        return None;
    }
    let count = state.queued_prompts.len();
    let paused = state.queue_paused;
    let editing_id = view.editing_queued.as_ref().map(|(qid, _)| *qid);
    // 用户折起，或 dock 放不下时被折起（手动展开过 / 正在编辑 / 焦点在列表里的不折）
    let room = view.queue_room.frame;
    let collapsed = !room.list_shown;
    let gutter_x = composer_gutter_x(view.panel_width_px);
    let shown_rows = room.rows.shown.min(count);
    let send_all_block = (count >= 2 && !paused).then(|| state.send_all_block());
    let session: SharedString = state.id.0.clone().into();

    let status_text: SharedString = match (collapsed, paused) {
        (false, false) => t("agentSession", "queueStatusQueued").into(),
        (false, true) => t("agentSession", "queueStatusPaused").into(),
        (true, false) => tr!("agentSession", "queuedCount", count = count).into(),
        (true, true) => tr!("agentSession", "queuePausedCount", count = count).into(),
    };

    // 窄面板：右侧按钮组不缩、文字不换行，挤的是左边的状态文字（截断），
    // 免得「继续执行 / 清空队列」被裁成半截（B4 E2E）
    let header = div()
        .h(px(32.0))
        .pl(px(6.0))
        .pr(px(4.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .id("agent-queue-toggle")
                .debug_selector(|| "agent-queue-toggle".into())
                .h(px(24.0))
                .min_w_0()
                .px(px(4.0))
                .rounded(px(6.0))
                .flex()
                .items_center()
                .gap(px(6.0))
                .cursor_pointer()
                .hover(move |s| s.bg(tokens.hover_bg))
                .wave_rounded(px(6.0))
                .text_color(tokens.text_muted)
                .child(icon(
                    if collapsed {
                        ICON_CHEVRON_UP
                    } else {
                        ICON_CHEVRON_DOWN
                    },
                    12.0,
                    tokens.text_muted,
                ))
                .child(div().min_w_0().truncate().child(status_text))
                .on_click(cx.listener(|this, _, _window, cx| {
                    this.toggle_queued_collapsed(cx);
                })),
        )
        .child(
            div()
                .debug_selector(|| "agent-queue-header-actions".into())
                .flex_none()
                .flex()
                .items_center()
                .gap(px(4.0))
                .whitespace_nowrap()
                .when(paused, |el| {
                    el.child(
                        div()
                            .id("agent-queue-clear-all")
                            .debug_selector(|| "agent-queue-clear-all".into())
                            .flex_none()
                            .h(px(24.0))
                            .px(px(8.0))
                            .rounded(px(6.0))
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .text_color(tokens.text_muted)
                            .cursor_pointer()
                            .hover(move |s| s.bg(tokens.hover_bg).text_color(tokens.text_strong))
                            .wave_rounded(px(6.0))
                            .when(editing_id.is_some(), |el| el.opacity(0.5))
                            .child(icon(ICON_TRASH, 12.0, tokens.text_muted))
                            .child(t("agentSession", "queueClearAll"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.clear_queued_all(window, cx);
                            })),
                    )
                    .child(
                        div()
                            .id("agent-queue-resume")
                            .debug_selector(|| "agent-queue-resume".into())
                            .flex_none()
                            .h(px(24.0))
                            .px(px(8.0))
                            .rounded(px(6.0))
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .bg(tokens.accent)
                            .text_color(tokens.primary_fg)
                            .cursor_pointer()
                            .hover(move |s| s.bg(tokens.primary_hover))
                            .wave_tint(px(6.0), tokens.primary_fg)
                            .child(icon(ICON_PLAY, 11.0, tokens.primary_fg))
                            .child(t("agentSession", "queueResume"))
                            .on_click(cx.listener(|this, _, _window, cx| {
                                this.resume_queue(cx);
                            })),
                    )
                })
                .when_some(send_all_block, |el, block| {
                    let enabled = block.is_none();
                    el.child(
                        div()
                            .id("agent-queue-send-all")
                            .flex_none()
                            .h(px(24.0))
                            .px(px(8.0))
                            .rounded(px(6.0))
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .text_color(tokens.text_muted)
                            .when(enabled, |el| {
                                el.cursor_pointer()
                                    .hover(move |s| {
                                        s.bg(tokens.hover_bg).text_color(tokens.text_strong)
                                    })
                                    .wave_rounded(px(6.0))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.send_all_queued(window, cx);
                                    }))
                            })
                            .when(!enabled, |el| el.opacity(0.5))
                            .child(icon(ICON_PAPER_PLANE, 12.0, tokens.text_muted))
                            .child(t("agentSession", "queueSendAll")),
                    )
                }),
        );
    let send_all_reason = send_all_block.flatten().map(|block| {
        let key = match block {
            SendAllBlock::AgentBusy => "queueSendAllBusy",
            SendAllBlock::PendingRequest => "queueSendAllPending",
            SendAllBlock::Editing => "queueSendAllEditing",
            SendAllBlock::SlashCommand => "queueSendAllSlash",
        };
        div()
            .px(px(10.0))
            .pb(px(4.0))
            .text_size(typo.xxs_size())
            .text_color(tokens.text_subtle)
            .child(t("agentSession", key))
    });

    let head_highlight = view.steer_chord_held
        && state.status == AgentRunStatus::Working
        && !view.composer_has_draft(cx);
    let rows = state
        .queued_prompts
        .iter()
        .enumerate()
        .take(shown_rows)
        .map(|(qidx, sub)| {
            if editing_id == Some(sub.id) {
                render_queued_edit_row(view, sub, tokens, typo, cx)
            } else {
                render_queued_row(
                    state,
                    sub,
                    qidx,
                    session.clone(),
                    qidx == 0 && head_highlight,
                    view.hovered_queued_row == Some(sub.id),
                    tokens,
                    typo,
                    cx,
                )
            }
        })
        .collect::<Vec<_>>();
    // 「+N more / Show less」：只在封顶（有提问卡 / 面板矮）且有超出时出，编辑时不出
    let show_all = view.queue_room.room.show_all();
    let more_toggle = room.rows.offers_more.then(|| {
        div()
            .id("agent-queue-more")
            .debug_selector(|| "agent-queue-more".into())
            .mx(px(4.0))
            .mb(px(4.0))
            .h(px(22.0))
            .px(px(6.0))
            .rounded(px(6.0))
            .flex()
            .items_center()
            .text_size(typo.xxs_size())
            .text_color(tokens.text_muted)
            .cursor_pointer()
            .hover(move |s| s.bg(tokens.hover_bg))
            .wave_rounded(px(6.0))
            .child(if show_all {
                SharedString::from(t("agentSession", "queueShowLess"))
            } else {
                SharedString::from(tr!(
                    "agentSession",
                    "queueMoreRows",
                    count = room.rows.hidden
                ))
            })
            .on_click(cx.listener(|this, _, _window, cx| {
                this.queue_room.room.toggle_show_all();
                cx.notify();
            }))
    });

    let mut card = div()
        .w_full()
        .rounded(px(tokens.card_radius))
        .bg(ui::with_alpha(tokens.muted_bg, tokens.muted_bg.a * 0.5))
        .border_1()
        .border_color(tokens.border_card)
        .when(tokens.shadow_strength > 0.05, |el| el.shadow_xs())
        .text_size(typo.xs_size())
        .flex()
        .flex_col()
        .child(header)
        .children(send_all_reason);
    if !collapsed {
        // 列表与「+N more」包在一个焦点句柄里：点进来焦点就在列表里，dock 不再把它折起
        card = card.child(
            div()
                .track_focus(&view.queue_room.list_focus)
                .flex()
                .flex_col()
                .child(
                    div()
                        .id("agent-queue-list")
                        .debug_selector(|| "agent-queue-list".into())
                        .track_scroll(&view.queue_room.list_scroll)
                        .max_h(px(
                            mt_app_core::agent_session::queue_room::queue_list_max_px(
                                editing_id.is_some(),
                            ),
                        ))
                        .overflow_y_scroll()
                        .px(px(4.0))
                        .pb(px(4.0))
                        .flex()
                        .flex_col()
                        .children(rows),
                )
                .children(more_toggle),
        );
    }
    if let Some(w) = typo.max_width_px {
        card = card.max_w(px(w));
    }
    Some(
        div()
            .w_full()
            .flex()
            .justify_center()
            .px(px(gutter_x))
            .pt(px(8.0))
            .child(card),
    )
}

/// 排队卡的一行（非编辑态）。
#[allow(clippy::too_many_arguments)]
fn render_queued_row(
    state: &AgentThreadState,
    sub: &mt_app_core::agent_session::QueuedPrompt,
    qidx: usize,
    session: SharedString,
    highlighted: bool,
    hovered: bool,
    tokens: ChatTokens,
    typo: ChatTypography,
    cx: &mut Context<AgentSessionView>,
) -> AnyElement {
    // 操作一律按稳定 id 定位：渲染到点击之间队首可能已发走、下标前移
    let qid = sub.id;
    let group: SharedString = format!("agent-queued-row-{qid}").into();
    let full_text: SharedString = sub.text.trim().to_string().into();
    let preview: String = sub
        .text
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim()
        .to_string();
    let images = sub
        .attachments
        .iter()
        .filter(|a| matches!(a, MessageAttachment::LocalImage { .. }))
        .count();
    let working = state.status == AgentRunStatus::Working;
    let busy = matches!(
        state.status,
        AgentRunStatus::Working | AgentRunStatus::Stopping
    );
    let (send_icon, send_tip) = if working && state.capabilities.can_steer {
        (ICON_CORNER_DOWN_RIGHT, t("agentSession", "queueSteerTip"))
    } else if busy {
        (ICON_CIRCLE_STOP, t("agentSession", "queueInterruptTip"))
    } else {
        (ICON_PAPER_PLANE, t("agentSession", "queueSendTip"))
    };
    let send_tip: SharedString = if qidx == 0 && busy {
        format!("{send_tip}  ·  Ctrl+Shift+Enter").into()
    } else {
        send_tip.into()
    };
    let drag_label: SharedString = preview.chars().take(40).collect::<String>().into();
    let payload = QueuedDrag {
        session,
        queue_id: qid,
        from_index: qidx,
    };
    let row_session = payload.session.clone();
    div()
        .id(SharedString::from(format!("agent-queued-row-{qid}")))
        .debug_selector(move || format!("agent-queued-row-{qidx}"))
        .group(group.clone())
        .h(px(32.0))
        .flex_none()
        .pl(px(4.0))
        .pr(px(4.0))
        .rounded(px(6.0))
        .border_t_2()
        .border_b_2()
        .border_color(gpui::transparent_black())
        .when(highlighted, |row| row.bg(tokens.hover_bg))
        .hover(move |s| s.bg(tokens.hover_bg))
        .on_hover(cx.listener(move |this, h: &bool, _window, cx| {
            let next = if *h {
                Some(qid)
            } else if this.hovered_queued_row == Some(qid) {
                None
            } else {
                return;
            };
            if this.hovered_queued_row != next {
                this.hovered_queued_row = next;
                cx.notify();
            }
        }))
        .flex()
        .items_center()
        .gap(px(6.0))
        // 拖到这一行上：往下拖画在下沿、往上拖画在上沿（落点 = 这一行的位置）
        .drag_over::<QueuedDrag>(move |style, drag, _window, _cx| {
            if drag.session != row_session || drag.queue_id == qid {
                return style;
            }
            if drag.from_index < qidx {
                style.border_b_2().border_color(tokens.accent)
            } else {
                style.border_t_2().border_color(tokens.accent)
            }
        })
        .on_drop(cx.listener(move |this, drag: &QueuedDrag, _window, cx| {
            this.drop_queued(drag, qidx, cx);
        }))
        // 左侧 ListEnd，悬停换成拖拽把手
        .child(
            div()
                .id(SharedString::from(format!("q-grip-{qid}")))
                .w(px(20.0))
                .h(px(28.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .cursor_grab()
                .tip(t("agentSession", "queueReorderTip"))
                .on_drag(payload, move |_drag, _offset, _window, cx| {
                    crate::dnd::preview(
                        drag_label.clone(),
                        crate::dnd::PreviewIcon::File {
                            name: "message.txt".into(),
                            is_dir: false,
                        },
                        cx,
                    )
                })
                .child(hover_swap_icons(
                    group.clone(),
                    14.0,
                    icon(ICON_LIST_END, 14.0, tokens.text_muted),
                    icon(ICON_GRIP_VERTICAL, 14.0, tokens.text_muted),
                )),
        )
        .child(
            div()
                .id(SharedString::from(format!("q-text-{qid}")))
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(typo.body_size())
                .text_color(tokens.text_body)
                .tip(full_text)
                .child(preview),
        )
        .when(images > 0, |row| {
            row.child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(3.0))
                    .text_color(tokens.text_muted)
                    .child(icon(ICON_IMAGE, 12.0, tokens.text_muted))
                    .child(images.to_string()),
            )
        })
        // 编辑 / 删除：行悬停才出现、平时不占地方（orca 不给它们留位）。按 `on_hover` 记下的
        // 行按条件渲染，不在 `group_hover` 里切 display（见 `hover_swap_icons`）
        .when(hovered, |row| {
            row.child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .child(queue_icon_btn(
                        format!("q-edit-{qid}"),
                        ICON_PENCIL,
                        t("agentSession", "queueEdit"),
                        tokens,
                        cx.listener(move |this, _, window, cx| {
                            this.begin_edit_queued(qid, window, cx);
                        }),
                    ))
                    .child(queue_icon_btn(
                        format!("rm-queue-{qid}"),
                        ICON_TRASH,
                        t("agentSession", "queueDelete"),
                        tokens,
                        cx.listener(move |this, _, window, cx| {
                            this.remove_queued(qid, window, cx);
                        }),
                    )),
            )
        })
        // 「立即发送」三态：Steer / Interrupt & send / Send
        .child(
            queue_icon_btn(
                format!("q-send-{qid}"),
                send_icon,
                "",
                tokens,
                cx.listener(move |this, ev: &ClickEvent, window, cx| {
                    if ev.click_count() > 1 {
                        return;
                    }
                    this.send_queued_now(qid, window, cx);
                }),
            )
            .tip(send_tip),
        )
        .into_any_element()
}

/// 正在原地编辑的那一行（orca `NativeChatQueuedMessageComposer`）：Pencil +「Editing message」，
/// 嵌套输入框，右下 Cancel（ghost）+ Save；不能保存时右对齐一行写原因。
fn render_queued_edit_row(
    view: &AgentSessionView,
    sub: &mt_app_core::agent_session::QueuedPrompt,
    tokens: ChatTokens,
    typo: ChatTypography,
    cx: &mut Context<AgentSessionView>,
) -> AnyElement {
    let images = sub
        .attachments
        .iter()
        .filter(|a| matches!(a, MessageAttachment::LocalImage { .. }))
        .count();
    let can_save = !view.queue_edit_input.read(cx).value().trim().is_empty();
    div()
        .id("agent-queued-edit-row")
        .key_context(QUEUED_EDIT_CONTEXT)
        .my(px(2.0))
        .p(px(6.0))
        .rounded(px(tokens.card_radius))
        .bg(tokens.composer_bg)
        .border_1()
        .border_color(tokens.composer_border)
        .flex()
        .flex_col()
        .gap(px(4.0))
        .capture_action(cx.listener(|this, _: &Escape, window, cx| {
            this.cancel_edit_queued(window, cx);
            cx.stop_propagation();
        }))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .text_size(typo.xxs_size())
                .text_color(tokens.text_muted)
                .child(icon(ICON_PENCIL, 12.0, tokens.text_muted))
                .child(t("agentSession", "queueEditing"))
                .when(images > 0, |el| {
                    el.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(3.0))
                            .child(icon(ICON_IMAGE, 11.0, tokens.text_muted))
                            .child(images.to_string()),
                    )
                }),
        )
        .child(
            div()
                .px(px(4.0))
                .min_h(px(28.0))
                .text_size(typo.body_size())
                .text_color(tokens.text_strong)
                .child(Textarea::new(&view.queue_edit_input).appearance(false)),
        )
        .when_some(view.queue_edit_error, |el, reason| {
            el.child(
                div()
                    .w_full()
                    .flex()
                    .justify_end()
                    .text_size(typo.xxs_size())
                    .text_color(tokens.text_muted)
                    .child(reason),
            )
        })
        .child(
            div()
                .flex()
                .items_center()
                .justify_end()
                .gap(px(6.0))
                .child(
                    div()
                        .id("agent-cancel-edit-queued")
                        .h(px(24.0))
                        .px(px(8.0))
                        .rounded(px(6.0))
                        .flex()
                        .items_center()
                        .text_size(typo.xs_size())
                        .text_color(tokens.text_muted)
                        .cursor_pointer()
                        .hover(move |s| s.bg(tokens.hover_bg).text_color(tokens.text_strong))
                        .wave_rounded(px(6.0))
                        .child(t("agentSession", "cancelEdit"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.cancel_edit_queued(window, cx);
                        })),
                )
                .child(
                    div()
                        .id("agent-save-edit-queued")
                        .h(px(24.0))
                        .px(px(10.0))
                        .rounded(px(6.0))
                        .flex()
                        .items_center()
                        .text_size(typo.xs_size())
                        .bg(if can_save {
                            tokens.accent
                        } else {
                            ui::with_alpha(tokens.text_strong, 0.12)
                        })
                        .text_color(if can_save {
                            tokens.primary_fg
                        } else {
                            tokens.text_muted
                        })
                        .when(can_save, |el| {
                            el.cursor_pointer()
                                .hover(move |s| s.bg(tokens.primary_hover))
                                .wave_tint(px(6.0), tokens.primary_fg)
                        })
                        .child(t("agentSession", "saveEdit"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if can_save {
                                this.save_edit_queued(window, cx);
                            }
                        })),
                ),
        )
        .into_any_element()
}

fn queue_icon_btn(
    id: String,
    shapes: &'static [mt_ui::icons::Shape],
    tip_text: &'static str,
    tokens: ChatTokens,
    on_click: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(SharedString::from(id))
        .size(px(24.0))
        .flex_none()
        .rounded(px(6.0))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |s| s.bg(tokens.hover_bg))
        .wave_rounded(px(6.0))
        .when(!tip_text.is_empty(), |el| el.tip(tip_text))
        .child(icon(shapes, 13.0, tokens.text_muted))
        .on_click(on_click)
}

/// `@` / `/` / `$` 补全菜单（orca `NativeChatPickerParts` + `NativeChatAutocompleteMenus`）：
/// 输入卡正上方、与输入列同宽、间距 4px；最高 288px、圆角 10、边框、popover 底、`p-1`；没有标题行
/// 和关闭钮。只有 `/` 菜单里命令与技能同时在场才画 Commands / Skills 分组标题；命令行两行
/// （mono token + 参数提示 / 描述），技能行带 Package 图标与来源；`@` 文件行 32px、文件类型图标。
fn render_completion_popup(
    view: &AgentSessionView,
    popup: &CompletionPopup,
    gutter_x: f32,
    tokens: ChatTokens,
    typo: ChatTypography,
    cx: &mut Context<AgentSessionView>,
) -> AnyElement {
    let mono = crate::pane_preview::preview_style(view.store.read(cx)).font_family;
    let show_headers = super::completion_shows_group_headers(popup);

    let status_row = |text: SharedString, color: gpui::Hsla| {
        div()
            .px(px(8.0))
            .py(px(6.0))
            .text_size(typo.xs_size())
            .text_color(color)
            .child(text)
            .into_any_element()
    };

    let mut rows: Vec<AnyElement> = Vec::new();
    // `/` 与 `$` 菜单的加载状态与空文案排在条目之后（`skills_menu`，R1#24）
    if popup.items.is_empty() && popup.kind == CompletionKind::File {
        if popup.loading {
            rows.push(status_row(
                t("agentSession", "loadingFiles").into(),
                tokens.text_muted,
            ));
        } else if let Some(err) = popup.error.as_ref() {
            rows.push(status_row(
                tr!("agentSession", "filesLoadFailed", err = err.clone()).into(),
                tokens.error,
            ));
        } else {
            rows.push(status_row(
                t("agentSession", "noMatchingFile").into(),
                tokens.text_muted,
            ));
        }
    }
    let mut last_group: Option<CompletionGroup> = None;
    for (idx, item) in popup.items.iter().enumerate() {
        if show_headers
            && let Some(group) = item.group
            && last_group != Some(group)
        {
            last_group = Some(group);
            let label = match group {
                CompletionGroup::Commands => t("agentSession", "completionGroupCommands"),
                _ => t("agentSession", "completionGroupSkills"),
            };
            rows.push(super::skills_menu::completion_group_heading(
                label, tokens, typo,
            ));
        }
        let selected = idx == popup.selected;
        let row = div()
            .id(SharedString::from(format!("comp-item-{idx}")))
            .w_full()
            .rounded(px(6.0))
            .cursor_pointer()
            .wave_rounded(px(6.0))
            .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _window, cx| {
                this.on_completion_item_mouse_move(idx, ev.position, cx);
            }))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.apply_completion(idx, window, cx);
            }));
        let row = match popup.kind {
            CompletionKind::File => {
                // 32px：文件类型图标 + 文件名 + 灰色目录；悬停提示完整路径；选中底 fg/10
                let icon_el = if item.is_dir {
                    mt_ui::icons::FileIcon::folder(false)
                        .size(px(14.0))
                        .into_any_element()
                } else {
                    mt_ui::icons::FileIcon::new(&item.label, false, false)
                        .size(px(14.0))
                        .into_any_element()
                };
                row.h(px(32.0))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .when(selected, |el| el.bg(tokens.quiet_hover_bg))
                    .when_some(item.title.clone(), |el, title| el.tip(title))
                    .text_size(typo.xs_size())
                    .child(div().flex_none().child(icon_el))
                    .child(
                        div()
                            .flex_none()
                            .max_w(px(260.0))
                            .truncate()
                            .text_color(tokens.text_strong)
                            .child(item.label.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(tokens.text_subtle)
                            .child(item.description.clone()),
                    )
            }
            _ => {
                let is_skill = item.group == Some(CompletionGroup::Skills);
                let token: SharedString = match &item.muted_prefix {
                    Some(prefix) if prefix == "$" => format!("${}", item.label).into(),
                    _ if is_skill => item.label.clone().into(),
                    _ => item.label.clone().into(),
                };
                // 第一行：[Package] token（mono 12 medium）+ 参数提示（mono 2xs muted）+ 右侧来源
                let line1 = div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .min_w_0()
                    .when(is_skill, |el| {
                        el.child(icon(ICON_PACKAGE, 12.0, tokens.text_muted))
                    })
                    .child(
                        div()
                            .flex_none()
                            .max_w(px(320.0))
                            .truncate()
                            .font_family(mono.clone())
                            .text_size(px(12.0))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(tokens.text_strong)
                            .child(token),
                    )
                    .when(!item.argument_hint.is_empty(), |el| {
                        el.child(
                            div()
                                .flex_none()
                                .max_w(px(200.0))
                                .truncate()
                                .font_family(mono.clone())
                                .text_size(typo.xxs_size())
                                .text_color(tokens.text_muted)
                                .child(item.argument_hint.clone()),
                        )
                    })
                    .child(div().flex_1())
                    .when_some(item.badge.clone(), |el, badge| {
                        el.child(
                            div()
                                .flex_none()
                                .text_size(typo.xxs_size())
                                .text_color(tokens.text_subtle)
                                .child(badge),
                        )
                    });
                row.px(px(8.0))
                    .py(px(6.0))
                    .border_1()
                    .border_color(if selected {
                        tokens.border_card
                    } else {
                        gpui::transparent_black()
                    })
                    .when(selected, |el| el.bg(tokens.hover_bg))
                    .when_some(item.title.clone(), |el, title| el.tip(title))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(line1)
                    .when(!item.description.is_empty(), |el| {
                        el.child(
                            div()
                                .truncate()
                                .text_size(typo.xs_size())
                                .text_color(tokens.text_muted)
                                .child(item.description.clone()),
                        )
                    })
            }
        };
        rows.push(row.into_any_element());
    }
    rows.extend(super::skills_menu::render_skill_menu_rows(
        popup,
        show_headers,
        tokens,
        typo,
        cx,
    ));

    let mut column = div().w_full();
    if let Some(w) = typo.max_width_px {
        column = column.max_w(px(w));
    }
    div()
        .w_full()
        .flex()
        .justify_center()
        .px(px(gutter_x))
        .pb(px(4.0))
        .child(
            column.child(
                div()
                    .id("agent-completion-scroll")
                    .debug_selector(|| "agent-completion-menu".into())
                    .occlude()
                    .w_full()
                    .max_h(px(288.0))
                    .overflow_y_scroll()
                    .track_scroll(&view.completion_scroll)
                    .rounded(px(tokens.popover_radius))
                    .bg(tokens.popover_bg)
                    .border_1()
                    .border_color(tokens.border_card)
                    .when(tokens.shadow_strength > 0.05, |el| el.shadow_md())
                    .p(px(4.0))
                    .flex()
                    .flex_col()
                    .children(rows),
            ),
        )
        .into_any_element()
}

/// 输入卡上方的提示条（orca `NativeChatComposerNotices`）：`mb-1.5`、圆角 8、边框、卡片底、xs，
/// 行间分隔线；错误排最前、边框用 destructive；每行一个类型图标与 24px ×（关闭后焦点回输入框）。
fn render_composer_notices(
    view: &AgentSessionView,
    tokens: ChatTokens,
    typo: ChatTypography,
    cx: &mut Context<AgentSessionView>,
) -> Option<AnyElement> {
    if view.composer_notices.is_empty() {
        return None;
    }
    let ordered = view.composer_notices.ordered();
    let has_error = ordered.iter().any(|n| n.kind.is_error());
    let mut list = div()
        .id("agent-composer-notices")
        .debug_selector(|| "agent-composer-notices".into())
        .w_full()
        .mb(px(6.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(if has_error {
            tokens.error.opacity(0.5)
        } else {
            tokens.border_card
        })
        .bg(tokens.card_bg)
        .flex()
        .flex_col()
        .text_size(typo.xs_size());
    for (i, notice) in ordered.iter().enumerate() {
        let (shapes, color) = match notice.kind {
            ComposerNoticeKind::PasteFailed => (ICON_IMAGE_OFF, tokens.error),
            ComposerNoticeKind::CommandError => (ICON_CIRCLE_ALERT, tokens.error),
            ComposerNoticeKind::Attachment => (ICON_PAPERCLIP, tokens.text_muted),
            ComposerNoticeKind::HiddenCharacters => (ICON_EYE_OFF, tokens.warning),
        };
        let id = notice.id;
        list = list.child(
            div()
                .w_full()
                .px(px(8.0))
                .py(px(4.0))
                .when(i > 0, |el| el.border_t_1().border_color(tokens.border_soft))
                .flex()
                .items_start()
                .gap(px(8.0))
                .child(
                    div()
                        .pt(px(3.0))
                        .flex_none()
                        .child(icon(shapes, 13.0, color)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .py(px(2.0))
                        .text_color(tokens.text_body)
                        .child(notice.text.clone())
                        .when_some(notice.detail.clone(), |el, detail| {
                            el.child(
                                div()
                                    .id(SharedString::from(format!("notice-detail-{id}")))
                                    .mt(px(4.0))
                                    .max_h(px(112.0))
                                    .overflow_y_scroll()
                                    .rounded(px(6.0))
                                    .bg(tokens.code_bg)
                                    .px(px(6.0))
                                    .py(px(4.0))
                                    .text_size(typo.xxs_size())
                                    .text_color(tokens.code_fg)
                                    .child(detail),
                            )
                        }),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("notice-dismiss-{id}")))
                        .size(px(24.0))
                        .flex_none()
                        .rounded(px(6.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(move |s| s.bg(tokens.hover_bg))
                        .wave_rounded(px(6.0))
                        .tip(t("agentSession", "dismissNotice"))
                        .child(icon(ICON_X, 12.0, tokens.text_muted))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.dismiss_composer_notice(id, window, cx);
                        })),
                ),
        );
    }
    Some(list.into_any_element())
}

/// 等待后台图片准备完成后自动发送的轻量提示横幅（对标 t3code `ComposerHeldSendBanner`）。
fn render_held_send_banner(
    view: &AgentSessionView,
    tokens: ChatTokens,
    typo: ChatTypography,
    cx: &mut Context<AgentSessionView>,
) -> Option<AnyElement> {
    view.held_send?;
    let count = view.preparing_images.len();
    let title: SharedString = if count <= 1 {
        t("agentSession", "heldSendPreparingOne").into()
    } else {
        tr!("agentSession", "heldSendPreparingMany", count = count).into()
    };
    Some(
        div()
            .id("agent-held-send-banner")
            .debug_selector(|| "agent-held-send-banner".into())
            .w_full()
            .mb(px(6.0))
            .px(px(8.0))
            .py(px(5.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(tokens.accent.opacity(0.4))
            .bg(tokens.card_bg)
            .flex()
            .items_center()
            .gap(px(8.0))
            .text_size(typo.xs_size())
            .child(super::pulse::spin_icon(
                super::icons::ICON_LOADER,
                13.0,
                tokens.accent,
                std::time::Duration::from_millis(900),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(div().text_color(tokens.text_body).child(title))
                    .child(
                        div()
                            .text_color(tokens.text_subtle)
                            .truncate()
                            .child(t("agentSession", "heldSendCancelHint")),
                    ),
            )
            .child(
                div()
                    .id("agent-held-send-cancel")
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .cursor_pointer()
                    .text_color(tokens.text_muted)
                    .hover(move |s| s.bg(tokens.hover_bg).text_color(tokens.text_body))
                    .wave_rounded(px(5.0))
                    .child(t("prompt", "cancel"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.cancel_held_send(cx);
                        this.focus_composer(window, cx);
                    })),
            )
            .into_any_element(),
    )
}

/// 输入卡内顶部的回复条（orca `NativeChatReplyStrip`）：rounded-lg、`bg-muted/70`、xs；
/// Reply 图标 +「Replying to **your message** / **Claude**」；片段可点跳回原消息（ArrowUpRight），
/// 原消息不在时斜体「Message unavailable」；24px ×（「Cancel reply」）点完焦点回输入框。
fn render_reply_strip(
    view: &AgentSessionView,
    state: &AgentThreadState,
    tokens: ChatTokens,
    typo: ChatTypography,
    cx: &mut Context<AgentSessionView>,
) -> Option<AnyElement> {
    let quote = view.reply_quote.as_ref()?;
    let target = if quote.author == "user" {
        t("agentSession", "replyTargetYou").to_string()
    } else {
        match state.driver {
            AgentDriverKind::ClaudeStream => "Claude".to_string(),
            other => other.label().to_string(),
        }
    };
    let preview: String = quote
        .excerpt
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim()
        .chars()
        .take(140)
        .collect();
    let available = view.reply_target_available(state);
    let message_id = quote.message_id.clone();
    let snippet: AnyElement = if available {
        let mid = message_id.clone().unwrap_or_default();
        div()
            .id("reply-strip-jump")
            .flex()
            .items_center()
            .gap(px(4.0))
            .min_w_0()
            .cursor_pointer()
            .rounded(px(4.0))
            .hover(move |s| s.bg(tokens.hover_bg))
            .wave_rounded(px(4.0))
            .tip(t("agentSession", "replyJumpTip"))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(tokens.text_muted)
                    .child(preview),
            )
            .child(icon(ICON_ARROW_UP_RIGHT, 11.0, tokens.text_subtle))
            .on_click(cx.listener(move |this, _, _window, cx| {
                this.jump_to_message(&mid, cx);
            }))
            .into_any_element()
    } else {
        div()
            .italic()
            .text_color(tokens.text_subtle)
            .child(t("agentSession", "replyMessageUnavailable"))
            .into_any_element()
    };
    Some(
        div()
            .debug_selector(|| "agent-reply-strip".into())
            .w_full()
            .rounded(px(10.0))
            .bg(tokens.muted_bg.opacity(0.7))
            .pl(px(8.0))
            .pr(px(2.0))
            .py(px(2.0))
            .flex()
            .items_center()
            .gap(px(6.0))
            .text_size(typo.xs_size())
            .child(icon(ICON_REPLY, 12.0, tokens.text_muted))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(div().flex_none().text_color(tokens.text_body).child(tr!(
                        "agentSession",
                        "replyingTo",
                        target = target
                    )))
                    .child(snippet),
            )
            .child(
                div()
                    .id("clear-reply-quote-btn")
                    .size(px(24.0))
                    .flex_none()
                    .rounded(px(6.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(move |s| s.bg(tokens.hover_bg))
                    .wave_rounded(px(6.0))
                    .tip(t("agentSession", "cancelReply"))
                    .child(icon(ICON_X, 12.0, tokens.text_muted))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.cancel_reply_quote(window, cx);
                    })),
            )
            .into_any_element(),
    )
}

/// 「More models (N)」/「Fewer models」切换行（orca `AgentPickerLegacyModelsToggle`：与模型行同高同
/// 高亮，右侧 14px chevron，展开时朝下）。点它或高亮时 Enter 切换，弹层不关（R1#9）。
fn render_legacy_models_toggle(
    midx: usize,
    highlight: usize,
    total: usize,
    expanded: bool,
    tokens: ChatTokens,
    typo: ChatTypography,
    cx: &mut Context<AgentSessionView>,
) -> AnyElement {
    let label = if expanded {
        t("agentSession", "fewerModels").to_string()
    } else {
        tr!("agentSession", "moreModelsWithCount", total = total)
    };
    div()
        .id("model-legacy-toggle")
        .h(px(28.0))
        .flex_none()
        .px(px(8.0))
        .rounded(px(6.0))
        .when(midx == highlight, |row| row.bg(tokens.hover_bg))
        .cursor_pointer()
        .wave_rounded(px(6.0))
        .flex()
        .items_center()
        .gap(px(8.0))
        .on_mouse_move(cx.listener(move |this, _: &MouseMoveEvent, _window, cx| {
            if this.model_highlight != midx {
                this.model_highlight = midx;
                cx.notify();
            }
        }))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(typo.xs_size())
                .text_color(tokens.text_body)
                .child(label),
        )
        .child(super::timeline::disclosure_chevron(
            "model-legacy",
            expanded,
            14.0,
            tokens.text_muted,
        ))
        .on_click(cx.listener(move |this, _, _window, cx| {
            this.toggle_legacy_models(expanded, cx);
        }))
        .into_any_element()
}

/// 模型 · effort 弹层（orca `NativeChatSessionOptionPickers`：384px、向上右对齐、搜索框自动获焦、
/// 多词搜索、↑↓ / Enter 选择、选完不关、行内只放名称与右侧固定的 ✓ 位；底部一行 effort 轨道）。
fn render_model_effort_popover(
    view: &AgentSessionView,
    state: &AgentThreadState,
    tokens: ChatTokens,
    typo: ChatTypography,
    cx: &mut Context<AgentSessionView>,
) -> AnyElement {
    let rows = view.model_rows(state, cx);
    let highlight = view.model_highlight.min(rows.len().saturating_sub(1));
    let current_model_id = state
        .active_model_option()
        .map(|m| m.id.clone())
        .or_else(|| state.model.clone());

    let list: AnyElement = if state.available_models.is_empty() || rows.is_empty() {
        div()
            .px(px(8.0))
            .py(px(10.0))
            .text_size(typo.xs_size())
            .text_color(tokens.text_muted)
            .child(if state.available_models.is_empty() {
                t("agentSession", "noModelsYet")
            } else {
                t("agentSession", "noMatchingModels")
            })
            .into_any_element()
    } else {
        div()
            .id("agent-model-list-scroll")
            .track_scroll(&view.model_list_scroll)
            .max_h(px(233.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .children(rows.into_iter().enumerate().map(|(midx, row)| {
                let m = match row {
                    ModelPickerRow::Model(m) => m,
                    ModelPickerRow::LegacyToggle { total, expanded } => {
                        return render_legacy_models_toggle(
                            midx, highlight, total, expanded, tokens, typo, cx,
                        );
                    }
                };
                let selected = current_model_id
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case(&m.id));
                let mid = m.id.clone();
                div()
                    .id(SharedString::from(format!("model-opt-{midx}")))
                    .h(px(28.0))
                    .flex_none()
                    .px(px(8.0))
                    .rounded(px(6.0))
                    .when(midx == highlight, |row| row.bg(tokens.hover_bg))
                    .cursor_pointer()
                    .wave_rounded(px(6.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .on_mouse_move(cx.listener(move |this, _: &MouseMoveEvent, _window, cx| {
                        if this.model_highlight != midx {
                            this.model_highlight = midx;
                            cx.notify();
                        }
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(typo.xs_size())
                            .text_color(tokens.text_body)
                            .child(m.label),
                    )
                    .child(div().size(px(14.0)).flex_none().when(selected, |d| {
                        d.child(icon(ICON_CHECK, 14.0, tokens.text_muted))
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.choose_model(mid.clone(), window, cx);
                    }))
                    .into_any_element()
            }))
            .into_any_element()
    };

    div()
        .id("agent-model-effort-popover")
        .debug_selector(|| "agent-model-effort-popover".into())
        .occlude()
        .w(px(384.0))
        // 窄面板夹到输入列可用宽度内（同权限 / 「…」弹层）。以前给了 200px 下限，约 200px 宽的面板里
        // 右对齐的弹层左侧伸出面板被裁掉（B5 E2E）
        .max_w_full()
        .p(px(4.0))
        // 圆角 / 底色 / 边框色 / 阴影由开合动画按插值矩形画（`popover_motion`），这里只留边框宽
        .border_1()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        // 搜索框里的 ↑ / ↓ / Enter 归列表（单行输入框自己吞了这几个 action，捕获阶段先拿）
        .capture_action(cx.listener(|this, _: &MoveUp, window, cx| {
            if this.model_search_focused(window, cx) {
                this.move_model_highlight(-1, cx);
                cx.stop_propagation();
            }
        }))
        .capture_action(cx.listener(|this, _: &MoveDown, window, cx| {
            if this.model_search_focused(window, cx) {
                this.move_model_highlight(1, cx);
                cx.stop_propagation();
            }
        }))
        .capture_action(cx.listener(|this, _: &Enter, window, cx| {
            if this.model_search_focused(window, cx) {
                this.confirm_model_highlight(window, cx);
                cx.stop_propagation();
            }
        }))
        .child(
            div()
                .pb(px(4.0))
                .border_b_1()
                .border_color(tokens.border_soft)
                .child(
                    Input::new(&view.model_search_input)
                        .small()
                        .appearance(false),
                ),
        )
        .child(list)
        .child(render_effort_row(view, state, tokens, typo, cx))
        .into_any_element()
}

/// 一个按比例分剩余宽的占位块（flex-grow = `grow`、basis 0）。
fn grow_div(grow: f32) -> gpui::Div {
    let mut d = div().flex_basis(px(0.0));
    d.style().flex_grow = Some(grow.max(0.0));
    d
}

/// effort 轨道（orca `NativeChatEffortSlider`）：左侧固定宽的级别名，右侧 h-7 轨道——16px 圆角条
/// `primary/20` 底、`primary` 填充到拇指、4px 档位点、22px 白色拇指；点击 / 拖动 / 聚焦后键盘
/// ←→↑↓ / PgUp / PgDn / Home / End 换档；值未知时不画拇指；没有档位时显示禁用轨道。
fn render_effort_row(
    view: &AgentSessionView,
    state: &AgentThreadState,
    tokens: ChatTokens,
    typo: ChatTypography,
    cx: &mut Context<AgentSessionView>,
) -> AnyElement {
    let efforts = state.available_efforts.clone();
    let can_effort = state.capabilities.can_switch_effort && !efforts.is_empty();
    let current_pos = efforts.iter().position(|ef| {
        state
            .reasoning_effort
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case(&ef.id))
    });
    let label: SharedString = match state.reasoning_effort.as_deref().map(str::trim) {
        _ if !can_effort => "—".into(),
        Some(cur) if !cur.is_empty() => effort_short_label(cur).into(),
        _ => t("agentSession", "effortDefault").into(),
    };
    let label_col = div()
        .w(px(52.0))
        .flex_none()
        .text_size(typo.xs_size())
        .text_color(if can_effort {
            tokens.text_body
        } else {
            tokens.text_subtle
        })
        .child(label);
    let row = div()
        .pt(px(4.0))
        .px(px(8.0))
        .border_t_1()
        .border_color(tokens.border_soft)
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(label_col);
    if !can_effort {
        return row
            .child(
                div().flex_1().h(px(28.0)).flex().items_center().child(
                    div()
                        .w_full()
                        .h(px(16.0))
                        .rounded_full()
                        .bg(ui::with_alpha(tokens.text_strong, 0.08))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(typo.xxs_size())
                        .text_color(tokens.text_subtle)
                        .child(t("agentSession", "effortUnavailableHint")),
                ),
            )
            .into_any_element();
    }

    let n = efforts.len();
    let frac = match current_pos {
        Some(pos) if n > 1 => pos as f32 / (n - 1) as f32,
        Some(_) => 1.0,
        None => 0.0,
    };
    let known = current_pos.is_some();
    let efforts_for_key = efforts.clone();
    let bar = div()
        .absolute()
        .left_0()
        .right_0()
        .top(px(6.0))
        .h(px(16.0))
        .rounded_full()
        .overflow_hidden()
        .bg(ui::with_alpha(tokens.accent, 0.2))
        .when(known, |bar| {
            bar.child(
                div()
                    .size_full()
                    .flex()
                    .child(div().w(px(11.0)).flex_none().h_full().bg(tokens.accent))
                    .child(grow_div(frac).h_full().bg(tokens.accent))
                    .child(grow_div(1.0 - frac).h_full())
                    .child(div().w(px(11.0)).flex_none().h_full()),
            )
        });
    let ticks = div()
        .absolute()
        .left_0()
        .right_0()
        .top(px(12.0))
        .h(px(4.0))
        .px(px(9.0))
        .flex()
        .justify_between()
        .children((0..n).map(|i| {
            let passed = known && current_pos.is_some_and(|p| i <= p);
            div().size(px(4.0)).rounded_full().bg(if passed {
                ui::with_alpha(tokens.primary_fg, 0.7)
            } else {
                ui::with_alpha(tokens.accent, 0.55)
            })
        }));
    let thumb = known.then(|| {
        div()
            .absolute()
            .left_0()
            .right_0()
            .top(px(3.0))
            .h(px(22.0))
            .flex()
            .child(grow_div(frac))
            .child(
                div()
                    .size(px(22.0))
                    .flex_none()
                    .rounded_full()
                    .bg(gpui::white())
                    .border_1()
                    .border_color(ui::with_alpha(tokens.accent, 0.6))
                    .shadow_sm(),
            )
            .child(grow_div(1.0 - frac))
    });
    let hit_cells = div()
        .absolute()
        .left_0()
        .right_0()
        .top_0()
        .bottom_0()
        .flex()
        .children(efforts.iter().enumerate().map(|(eidx, ef)| {
            let eid_click = ef.id.clone();
            let eid_drag = ef.id.clone();
            let focus_on_press = view.effort_slider_focus.clone();
            div()
                .id(SharedString::from(format!("effort-step-{eidx}")))
                .flex_1()
                .h_full()
                .cursor_pointer()
                .wave_rounded(px(4.0))
                .tip(ef.label.clone())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        // orca 在 pointerdown 时 focus 滑块
                        window.focus(&focus_on_press, cx);
                        this.select_effort(eid_click.clone(), cx);
                    }),
                )
                .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _window, cx| {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        this.select_effort(eid_drag.clone(), cx);
                    }
                }))
        }));
    row.child(
        div()
            .id("agent-effort-slider-section")
            .track_focus(&view.effort_slider_focus)
            .key_context(EFFORT_SLIDER_CONTEXT)
            .relative()
            .flex_1()
            .h(px(28.0))
            .on_key_down(cx.listener(move |this, ev: &KeyDownEvent, _window, cx| {
                let ks = &ev.keystroke;
                if ks.modifiers.control || ks.modifiers.alt || ks.modifiers.platform {
                    return;
                }
                // 对齐 orca `NativeChatEffortSlider`：→↑PageUp 进一档、←↓PageDown 退一档、Home/End
                let Some(ni) =
                    effort_slider_key_target(ks.key.as_str(), current_pos, efforts_for_key.len())
                else {
                    // 认得的键但已在端点：照样吞掉，别让方向键滚动外层
                    if matches!(
                        ks.key.as_str(),
                        "left" | "right" | "up" | "down" | "home" | "end" | "pageup" | "pagedown"
                    ) {
                        cx.stop_propagation();
                    }
                    return;
                };
                this.select_effort(efforts_for_key[ni].id.clone(), cx);
                cx.stop_propagation();
            }))
            .child(bar)
            .child(ticks)
            .children(thumb)
            .child(hit_cells),
    )
    .into_any_element()
}

/// 权限下拉（orca `NativeChatComposerPermissionPicker` 的 DropdownMenu：288px、向上左对齐、
/// 「图标 + 名称」单选，描述放 tooltip，窄面板改为行内；↑↓ / 首字母 / Enter / Esc）。
fn render_mode_popover(
    view: &AgentSessionView,
    state: &AgentThreadState,
    tokens: ChatTokens,
    typo: ChatTypography,
    cx: &mut Context<AgentSessionView>,
) -> AnyElement {
    let modes = PermissionMode::modes_for(state.driver);
    let shown = shown_permission_mode(state);
    let highlight = view.mode_highlight.min(modes.len().saturating_sub(1));
    let inline_desc = view.panel_width_px < 480.0;
    let driver = state.driver;
    div()
        .id("agent-mode-popover")
        .debug_selector(|| "agent-mode-popover".into())
        .track_focus(&view.mode_menu_focus)
        .occlude()
        .w(px(288.0))
        // 窄面板夹到输入列可用宽度内（同「…」弹层）
        .max_w_full()
        .p(px(4.0))
        // 圆角 / 底色 / 边框色 / 阴影由开合动画按插值矩形画（`popover_motion`），这里只留边框宽
        .border_1()
        .flex()
        .flex_col()
        .gap(px(1.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
            this.mode_menu_key_down(ev, window, cx);
        }))
        .children(modes.iter().enumerate().map(|(i, &mode)| {
            let selected = mode == shown;
            let full = mode == PermissionMode::FullAccess;
            let fg = if full {
                tokens.warning
            } else {
                tokens.text_body
            };
            let desc = permission_mode_desc(mode, driver);
            div()
                .id(SharedString::from(format!("mode-opt-{mode:?}")))
                .min_h(px(30.0))
                .px(px(8.0))
                .py(px(if inline_desc { 4.0 } else { 0.0 }))
                .rounded(px(6.0))
                .when(i == highlight, |row| row.bg(tokens.hover_bg))
                .cursor_pointer()
                .wave_rounded(px(6.0))
                .flex()
                .items_center()
                .gap(px(8.0))
                .on_mouse_move(cx.listener(move |this, _: &MouseMoveEvent, _window, cx| {
                    if this.mode_highlight != i {
                        this.mode_highlight = i;
                        cx.notify();
                    }
                }))
                .when(!inline_desc, |row| row.tip(desc))
                .child(icon(
                    permission_mode_icon(mode),
                    14.0,
                    if full {
                        tokens.warning
                    } else {
                        tokens.text_muted
                    },
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .truncate()
                                .text_size(typo.xs_size())
                                .text_color(fg)
                                .child(permission_mode_label(mode)),
                        )
                        .when(inline_desc, |col| {
                            col.child(
                                div()
                                    .text_size(typo.xxs_size())
                                    .text_color(tokens.text_subtle)
                                    .child(desc),
                            )
                        }),
                )
                .child(div().size(px(14.0)).flex_none().when(selected, |d| {
                    d.child(icon(ICON_CHECK, 14.0, tokens.text_muted))
                }))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.choose_permission_mode(mode, window, cx);
                }))
        }))
        .into_any_element()
}

/// 「…」更多控件弹层（orca `NativeChatComposerToolbar` 的 overflow：w-72、向上左对齐），
/// 只列这一帧被收起来的控件。
fn render_more_controls_popover(
    state: &AgentThreadState,
    fit: &ToolbarFit,
    tokens: ChatTokens,
    typo: ChatTypography,
    cx: &mut Context<AgentSessionView>,
) -> AnyElement {
    let row = |id: &'static str| {
        div()
            .id(id)
            .h(px(30.0))
            .px(px(8.0))
            .rounded(px(6.0))
            .cursor_pointer()
            .hover(move |s| s.bg(tokens.hover_bg))
            .wave_rounded(px(6.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .text_size(typo.xs_size())
            .text_color(tokens.text_body)
    };
    let shown = shown_permission_mode(state);
    let context_summary = fit
        .hides("context")
        .then(|| render_context_embedded(state, tokens, typo))
        .flatten();
    div()
        .id("agent-more-controls-popover")
        .debug_selector(|| "agent-more-controls-popover".into())
        .occlude()
        .w(px(288.0))
        // 窄面板夹到输入列可用宽度内（orca 靠 Radix 的碰撞检测挪位；这里锚在输入卡上方，
        // 至少别比面板还宽、被右侧裁掉）
        .max_w_full()
        .p(px(4.0))
        // 圆角 / 底色 / 边框色 / 阴影由开合动画按插值矩形画（`popover_motion`），这里只留边框宽
        .border_1()
        .flex()
        .flex_col()
        .gap(px(1.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .when(fit.hides("attach"), |el| {
            el.child(
                row("more-attach-file")
                    .child(icon(ICON_PLUS, 14.0, tokens.text_muted))
                    .child(t("agentSession", "attachFile"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.more_controls_open = false;
                        this.pick_attachment_files(window, cx);
                    })),
            )
        })
        .when(fit.hides("permissions"), |el| {
            el.child(
                row("more-switch-mode")
                    .child(icon(
                        permission_mode_icon(shown),
                        14.0,
                        if shown == PermissionMode::FullAccess {
                            tokens.warning
                        } else {
                            tokens.text_muted
                        },
                    ))
                    .child(div().flex_1().child(t("agentSession", "permissionMode")))
                    .child(
                        div()
                            .text_color(tokens.text_muted)
                            .child(permission_mode_label(shown)),
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.more_controls_open = false;
                        this.toggle_mode_popover(window, cx);
                    })),
            )
        })
        .when(fit.hides("plan"), |el| {
            el.child(
                row("more-exit-plan")
                    .child(icon(ICON_PENCIL_RULER, 14.0, tokens.text_muted))
                    .child(div().flex_1().child(t("agentSession", "modePlan")))
                    .child(icon(ICON_X, 12.0, tokens.text_muted))
                    .tip(t("agentSession", "exitPlanMode"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.more_controls_open = false;
                        this.exit_plan_mode(cx);
                        this.focus_composer(window, cx);
                        cx.notify();
                    })),
            )
        })
        .when(fit.hides("goal"), |el| {
            el.child(
                row("more-exit-goal")
                    .child(icon(super::icons::ICON_GOAL, 14.0, tokens.text_muted))
                    .child(div().flex_1().child(t("agentSession", "goalChip")))
                    .child(icon(ICON_X, 12.0, tokens.text_muted))
                    .tip(t("agentSession", "goalExitMode"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.more_controls_open = false;
                        this.exit_goal_mode(cx);
                        this.focus_composer(window, cx);
                        cx.notify();
                    })),
            )
        })
        // 收进「…」的「草稿未保存」：一行说明，不可点（R1#48）
        .when(fit.hides("draft-unsaved"), |el| {
            el.child(
                div()
                    .id("more-draft-unsaved")
                    .min_h(px(30.0))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .text_size(typo.xs_size())
                    .text_color(tokens.text_muted)
                    .child(icon(ICON_CIRCLE_ALERT, 14.0, tokens.warning))
                    .child(div().flex_1().child(t("agentSession", "draftUnsaved"))),
            )
        })
        .children(context_summary)
        .into_any_element()
}

pub(super) fn permission_mode_label(mode: PermissionMode) -> &'static str {
    permission_mode_label_in(mt_i18n::locale(), mode)
}

/// 指定语言的档名（权限下拉首字母跳转另认英文档名）。
pub(super) fn permission_mode_label_in(
    locale: mt_i18n::Locale,
    mode: PermissionMode,
) -> &'static str {
    let key = match mode {
        PermissionMode::Manual => "modeManual",
        PermissionMode::AcceptEdits => "modeAcceptEdits",
        PermissionMode::Plan => "modePlan",
        PermissionMode::Auto => "modeAuto",
        PermissionMode::FullAccess => "modeFullAccess",
    };
    mt_i18n::t_in(locale, "agentSession", key)
}

/// 每档的说明按 agent 区分（orca `nativeChatPermissionModeDescription`）。Codex 的「代我审批」
/// 沿用 `approval=never` + 工作区沙箱（orca 用的是 `approvalsReviewer=auto_review`），说明照实写。
pub(super) fn permission_mode_desc(mode: PermissionMode, driver: AgentDriverKind) -> &'static str {
    match mode {
        PermissionMode::Manual if driver == AgentDriverKind::ClaudeStream => {
            t("agentSession", "modeManualDesc")
        }
        PermissionMode::Manual => t("agentSession", "modeManualDescShared"),
        PermissionMode::AcceptEdits if driver == AgentDriverKind::AgyAcp => {
            t("agentSession", "modeAcceptEditsDescAgy")
        }
        PermissionMode::AcceptEdits => t("agentSession", "modeAcceptEditsDesc"),
        PermissionMode::Plan => t("agentSession", "modePlanDesc"),
        PermissionMode::Auto if driver == AgentDriverKind::CodexAppServer => {
            t("agentSession", "modeAutoDescCodex")
        }
        PermissionMode::Auto => t("agentSession", "modeAutoDesc"),
        PermissionMode::FullAccess if driver == AgentDriverKind::CodexAppServer => {
            t("agentSession", "modeFullAccessDescCodex")
        }
        PermissionMode::FullAccess => t("agentSession", "modeFullAccessDesc"),
    }
}

/// 各档图标（orca：Hand / FilePenLine / ShieldCheck / ShieldAlert；Plan 用 PencilRuler）。
pub(super) fn permission_mode_icon(mode: PermissionMode) -> &'static [mt_ui::icons::Shape] {
    match mode {
        PermissionMode::Manual => ICON_HAND,
        PermissionMode::AcceptEdits => ICON_FILE_PEN_LINE,
        PermissionMode::Plan => ICON_PENCIL_RULER,
        PermissionMode::Auto => ICON_SHIELD_CHECK,
        PermissionMode::FullAccess => ICON_SHIELD_ALERT,
    }
}
