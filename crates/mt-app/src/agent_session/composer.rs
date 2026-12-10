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
//! - 权限下拉（288px、左对齐、↑↓ / 首字母 / Enter，描述放 tooltip）。

use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, Axis, ClickEvent, Context, Focusable as _, InteractiveElement, IntoElement, KeyDownEvent,
    ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, TextRun, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::Sizable as _;
use gpui_component::attachment::{Attachment, AttachmentMedia, AttachmentStatus};
use gpui_component::input::{Enter, InlineTokenContext, Input, MoveDown, MoveUp, Paste, Textarea};
use mt_app_core::agent_session::{
    AgentDriverKind, AgentRunStatus, AgentThreadState, AlternateSendHint, ComposerSendInput,
    ComposerSendState, InlinePillKind, MessageAttachment, ModelPillLabel, PermissionMode,
    PrimaryButton, SteerPreview, ToolbarControl, ToolbarFit, ToolbarMetrics, alternate_send_hint,
    composer_send_state, decode_pill_token_id, effort_short_label, effort_slider_key_target,
    fit_composer_toolbar, is_pasted_image_path, model_pill_label, steer_chord_preview,
    steer_preview_interrupts,
};
use mt_ui::tooltip::TooltipExt as _;

use crate::i18n::{t, tr};
use crate::ui;

use super::context_ring::{render_context_popover, render_context_ring_button};
use super::icons::{
    ICON_ALERT, ICON_ARROW_DOWN, ICON_ARROW_UP, ICON_CHECK, ICON_CHEVRON_DOWN, ICON_CHEVRON_RIGHT,
    ICON_CIRCLE_STOP, ICON_CLIPBOARD, ICON_CLOSE, ICON_CORNER_DOWN_RIGHT, ICON_EDIT,
    ICON_ELLIPSIS, ICON_FILE, ICON_FILE_PEN_LINE, ICON_FOLDER, ICON_HAND, ICON_IMAGE,
    ICON_LIST_END, ICON_PENCIL_RULER, ICON_PLUS, ICON_SHIELD_ALERT, ICON_SHIELD_CHECK,
    ICON_SLIDERS, ICON_SPARKLE, ICON_STOP, ICON_X, icon,
};
use super::theme::{ChatTokens, ChatTypography};
use super::{AgentSessionView, CompletionGroup, CompletionKind, CompletionPopup};

pub const COMPOSER_CONTEXT: &str = "AgentSessionComposer";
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
/// 上下文环按钮。
const CONTEXT_RING_PX: f32 = 26.0;
/// 模型 pill 最大宽（`max-w-64`）。
const MODEL_PILL_MAX_PX: f32 = 256.0;
/// 输入卡的边框 + `p-1.5` 内边距（控件行可用宽度要扣掉）。
const CARD_CHROME_PX: f32 = 2.0 + 12.0;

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

/// 按当前字号量一段文字的宽（控件行分档用；字体取窗口文字样式，与实际渲染同族）。
fn measure_text(window: &Window, text: &str, size: gpui::Pixels) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let run = TextRun {
        len: text.len(),
        font: window.text_style().font(),
        color: gpui::black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let shaped = window
        .text_system()
        .shape_line(SharedString::from(text.to_string()), size, &[run], None);
    shaped.width / px(1.0)
}

/// 权限选择器显示的那一档：Plan 期间显示退出后回到的那一档（orca Plan 独立于权限）。
pub(super) fn shown_permission_mode(state: &AgentThreadState) -> PermissionMode {
    if state.permission_mode == PermissionMode::Plan {
        state.pre_plan_mode.unwrap_or(PermissionMode::Manual)
    } else {
        state.permission_mode
    }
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
        return div()
            .flex_none()
            .w_full()
            .flex()
            .flex_col()
            .children(queued_bar)
            .into_any_element();
    }
    let is_editing_queued = view.editing_queued.is_some();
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
    let preview = if is_editing_queued {
        None
    } else {
        steer_chord_preview(
            view.steer_chord_held && composer_focused,
            view.completion.is_some(),
            send_state,
            has_draft,
            state.status == AgentRunStatus::Working && !state.queued_prompts.is_empty(),
        )
        .filter(|p| {
            *p == SteerPreview::SteerQueued
                || !matches!(send_state.primary, PrimaryButton::Send { disabled: true })
        })
    };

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
    let context_ring_el = render_context_ring_button(state, tokens, cx);
    let mut left = vec![
        ToolbarControl {
            id: "attach",
            priority: Some(6),
            width: ATTACH_BUTTON_PX,
            compact_width: ATTACH_BUTTON_PX,
        },
        ToolbarControl {
            id: "permissions",
            priority: Some(5),
            width: PERMISSION_BUTTON_PX,
            compact_width: PERMISSION_BUTTON_PX,
        },
    ];
    if in_plan {
        left.push(ToolbarControl {
            id: "plan",
            priority: Some(4),
            width: plan_w,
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
    // 菜单开着时成员不变（orca：`…` 弹层打开期间不重新分档），弹层挂着的那个控件也不收
    let fit = if view.more_controls_open {
        view.last_toolbar_fit.borrow().clone()
    } else {
        let keep_open = view.mode_popover_open.then_some("permissions");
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
        .map(|popup| render_completion_popup(popup, tokens, typo, cx));
    // 编辑中的那条按 id 找当前位置（队首发走后下标会前移）；已不在队列里时不显示序号
    let editing_banner = view.editing_queued.as_ref().map(|(qid, _)| {
        let idx = state.queued_index(*qid);
        render_editing_queued_banner(idx, tokens, typo, cx)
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
    let active_popover: Option<AnyElement> = if view.model_popover_open {
        Some(anchor_popover(
            render_model_effort_popover(view, state, tokens, typo, cx),
            PopoverAlign::End(card_inset),
            gutter_x,
            typo,
        ))
    } else if view.mode_popover_open {
        Some(anchor_popover(
            render_mode_popover(view, state, tokens, typo, cx),
            PopoverAlign::Start(if fit.hides("permissions") {
                card_inset
            } else {
                permission_inset
            }),
            gutter_x,
            typo,
        ))
    } else if view.more_controls_open {
        Some(anchor_popover(
            render_more_controls_popover(state, &fit, tokens, typo, cx),
            PopoverAlign::Start(card_inset),
            gutter_x,
            typo,
        ))
    } else if view.context_popover_open {
        render_context_popover(state, tokens, typo, cx)
            .map(|card| anchor_popover(card, PopoverAlign::End(card_inset), gutter_x, typo))
    } else {
        None
    };

    let attachments_bar = render_attachments_bar(view, tokens, typo, cx);

    // Textarea 挂载原子 InlineToken 渲染与点击回调
    let view_weak_click = cx.entity().downgrade();
    let textarea_el = Textarea::new(&view.composer_input)
        .appearance(false)
        .token(move |ctx: &InlineTokenContext, _window, _cx| {
            render_inline_pill(ctx, tokens, typo)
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
        .when(!fit.hides("permissions"), |el| {
            el.child(render_permission_button(view, state, tokens, cx))
        })
        .when(in_plan && !fit.hides("plan"), |el| {
            el.child(render_plan_chip(fit.compact, tokens, typo, cx))
        })
        .when(!fit.hidden.is_empty(), |el| {
            el.child(
                div()
                    .id("agent-more-controls-btn")
                    .size(px(COMPACT_CONTROL_PX))
                    .flex_none()
                    .rounded(px(6.0))
                    .when(view.more_controls_open, |el| el.bg(tokens.hover_bg))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(move |s| s.bg(tokens.hover_bg))
                    .tip(t("agentSession", "moreControlsTip"))
                    .child(icon(ICON_ELLIPSIS, 14.0, tokens.text_muted))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                            cx.stop_propagation();
                            this.toggle_more_controls(cx);
                        }),
                    ),
            )
        });
    let primary = if is_editing_queued {
        render_save_edit_button(has_draft, tokens, cx)
    } else {
        render_primary_button(send_state, preview, blocked_reason, tokens, cx)
    };
    let right_group = div()
        .flex_1()
        .min_w_0()
        .flex()
        .items_center()
        .justify_end()
        .gap(px(6.0))
        .child(render_model_pill(view, &pill, fit.compact, tokens, typo, cx))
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
        .pb(px(16.0))
        // 捕获阶段优先拦截 `input::Paste`：外部文件 / 截图 / 单行图路径 / >=32KB 长文本转 pill
        .capture_action(cx.listener(|this, _: &Paste, window, cx| {
            if this.try_paste_clipboard_attachment(window, cx) {
                cx.stop_propagation();
            }
        }))
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
            this.handle_composer_key_down(event, window, cx);
        }))
        // 单独按住 Ctrl/Cmd ≥150ms：主圆钮改形（松键、按别的键、失焦时还原）
        .on_modifiers_changed(cx.listener(|this, event: &ModifiersChangedEvent, _window, cx| {
            this.on_composer_modifiers_changed(event, cx);
        }))
        .child(
            apply_max_w(div().w_full())
                .id("agent-composer-card")
                .p(px(6.0))
                .rounded(px(14.0))
                .bg(tokens.composer_bg)
                .border_1()
                .border_color(if is_editing_queued {
                    tokens.accent
                } else {
                    tokens.composer_border
                })
                .shadow_xs()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .children(attachments_bar)
                .child(
                    div()
                        .px(px(8.0))
                        .py(px(4.0))
                        .min_h(px(48.0))
                        .text_color(tokens.text_strong)
                        .child(textarea_el),
                )
                .child(toolbar),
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
                .children(editing_banner)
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
            SteerPreview::SteerQueued => {
                (ICON_CORNER_DOWN_RIGHT, t("agentSession", "previewSteerQueued"))
            }
        };
        return round("agent-steer-preview-btn")
            .debug_selector(|| "agent-steer-preview-btn".into())
            .bg(tokens.accent)
            .cursor_pointer()
            .hover(move |s| s.bg(tokens.primary_hover))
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
                (None, Some(AlternateSendHint::InterruptAndSend)) => {
                    tr!("agentSession", "alternateInterruptHint", shortcut = shortcut).into()
                }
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

/// 在主输入框里编辑排队消息时的「保存」圆钮。
fn render_save_edit_button(
    has_draft: bool,
    tokens: ChatTokens,
    cx: &mut Context<AgentSessionView>,
) -> AnyElement {
    div()
        .id("agent-send-btn")
        .size(px(PRIMARY_BUTTON_PX))
        .flex_none()
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(if has_draft {
            tokens.accent
        } else {
            ui::with_alpha(tokens.text_strong, 0.12)
        })
        .tip(t("agentSession", "saveEdit"))
        .child(icon(
            ICON_CHECK,
            15.0,
            if has_draft {
                tokens.primary_fg
            } else {
                tokens.text_muted
            },
        ))
        .when(has_draft, |el| el.cursor_pointer().hover(|s| s.opacity(0.9)))
        .on_click(cx.listener(|this, ev: &ClickEvent, window, cx| {
            if ev.click_count() > 1 {
                return;
            }
            this.submit_composer_primary(window, cx);
        }))
        .into_any_element()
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
        .size(px(PERMISSION_BUTTON_PX))
        .flex_none()
        .rounded(px(6.0))
        .when(view.mode_popover_open, |el| el.bg(tokens.hover_bg))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |s| s.bg(tokens.hover_bg))
        .tip(tip)
        .child(icon(permission_mode_icon(shown), 14.0, icon_color))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                this.toggle_mode_popover(window, cx);
            }),
        )
        .into_any_element()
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
        .tip(t("agentSession", "exitPlanMode"))
        .child(
            div()
                .flex()
                .group_hover("agent-plan-chip", |s| s.hidden())
                .child(icon(ICON_PENCIL_RULER, 12.0, tokens.text_body)),
        )
        .child(
            div()
                .hidden()
                .group_hover("agent-plan-chip", |s| s.flex())
                .child(icon(ICON_X, 12.0, tokens.text_body)),
        )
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
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                this.toggle_model_popover(window, cx);
            }),
        )
        .into_any_element()
}

/// 渲染行内原子 pill（文件 / 技能 / ≥32KB 长粘贴 / 图片），选中时叠加强调描边。
fn render_inline_pill(
    ctx: &InlineTokenContext,
    tokens: ChatTokens,
    typo: ChatTypography,
) -> AnyElement {
    let selected = ctx.is_selected();
    let decoded = decode_pill_token_id(ctx.token().id().as_ref());
    let (icon_shapes, tint) = match decoded {
        Some(InlinePillKind::File { .. }) => (ICON_FILE, tokens.accent),
        Some(InlinePillKind::Skill { .. }) => (ICON_SPARKLE, tokens.accent),
        Some(InlinePillKind::PastedText { .. }) => (ICON_CLIPBOARD, tokens.warning),
        Some(InlinePillKind::Image { .. }) => (ICON_IMAGE, tokens.accent),
        None => (ICON_FILE, tokens.text_muted),
    };
    let bg = if selected {
        ui::with_alpha(tokens.accent, 0.24)
    } else {
        tokens.pill_bg
    };
    let border = if selected {
        tokens.accent
    } else {
        tokens.border_soft
    };

    div()
        .id("agent-inline-pill")
        .flex()
        .items_center()
        .gap(px(4.0))
        .px(px(5.0))
        .h(ctx.line_height())
        .max_w(ctx.available_width())
        .rounded(px(5.0))
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_size(typo.xs_size())
        .text_color(tokens.text_strong)
        .cursor_pointer()
        .child(icon(icon_shapes, 11.0, tint))
        .child(
            div()
                .min_w_0()
                .truncate()
                .child(ctx.token().label().clone()),
        )
        .into_any_element()
}

/// 渲染输入框上方附件区：
/// - 图片附件使用 `gpui_component::attachment::Attachment`（56px 方形、`×` 移除、多图左下 `#n` 徽标、
///   丢失文件 `Failed` 红框 + 重选重试、点击放大预览）；
/// - 非图片文件引用渲染轻量胶囊。
fn render_attachments_bar(
    view: &AgentSessionView,
    tokens: ChatTokens,
    typo: ChatTypography,
    cx: &mut Context<AgentSessionView>,
) -> Option<gpui::Div> {
    if view.attachments.is_empty() {
        return None;
    }
    let image_count = view
        .attachments
        .iter()
        .filter(|a| matches!(a, MessageAttachment::LocalImage { .. }))
        .count();
    let mut image_ordinal = 0usize;

    Some(
        div()
            .w_full()
            .px(px(4.0))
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
                        let label = if name.is_empty() {
                            Path::new(path)
                                .file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or(path)
                                .to_string()
                        } else {
                            name.clone()
                        };
                        let path_buf = PathBuf::from(path);
                        let exists = path_buf.is_file();
                        // 丢了的粘贴图没法「重新附加」，只给移除（orca `NativeChatUnavailableImageChip`）
                        let pasted = is_pasted_image_path(path);
                        let weak_rm = cx.entity().downgrade();
                        let weak_click = cx.entity().downgrade();
                        let weak_retry = cx.entity().downgrade();

                        let mut media = AttachmentMedia::new();
                        if exists {
                            media = media.src(path_buf.clone());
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
                            .on_remove(move |_, _window, cx| {
                                let _ = weak_rm.update(cx, |this, cx| {
                                    this.remove_attachment(aidx, cx);
                                });
                            });

                        if exists {
                            let preview_path = path_buf.clone();
                            let preview_name = label.clone();
                            card = card.on_click(move |_, _window, cx| {
                                let _ = weak_click.update(cx, |this, cx| {
                                    this.open_image_preview(
                                        preview_path.clone(),
                                        preview_name.clone(),
                                        cx,
                                    );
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
                            .relative()
                            .flex_none()
                            .child(card)
                            .when(image_count > 1, |el| {
                                el.child(
                                    div()
                                        .absolute()
                                        .left(px(4.0))
                                        .bottom(px(4.0))
                                        .px(px(4.0))
                                        .py(px(1.0))
                                        .rounded(px(4.0))
                                        .bg(ui::with_alpha(gpui::black(), 0.68))
                                        .text_size(px(9.5))
                                        .text_color(gpui::white())
                                        .child(format!("#{ord}")),
                                )
                            })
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
                                    .child(icon(ICON_CLOSE, 10.5, tokens.text_muted))
                                    .on_click(cx.listener(move |this, _, _window, cx| {
                                        this.remove_attachment(aidx, cx);
                                    })),
                            )
                            .into_any_element()
                    }
                }
            })),
    )
}

/// 渲染输入框上方可折叠排队卡（`N queued` + 暂停横幅 + 重排/编辑/立即发送/清空）。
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
    // dock 放不下时先折起排队列表（orca dock-fit 首档）；正在原地编辑的那条不折
    let collapsed =
        view.queued_collapsed || (view.queue_folded_by_fit && editing_id.is_none());

    let mut card = div()
        .w_full()
        .rounded(px(10.0))
        .overflow_hidden()
        .bg(tokens.card_bg)
        .border_1()
        .border_color(if paused {
            ui::with_alpha(tokens.warning, 0.55)
        } else {
            tokens.border_card
        })
        .flex()
        .flex_col();
    if let Some(w) = typo.max_width_px {
        card = card.max_w(px(w));
    }

    Some(
        div()
            .w_full()
            .flex()
            .justify_center()
            .px(px(24.0))
            .pb(px(6.0))
            .child(
                card
                    // 卡头：折叠切换 + `N queued` + 暂停态提示/恢复 + 清空
                    .child(
                        div()
                            .px(px(10.0))
                            .py(px(5.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("agent-queue-toggle")
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .cursor_pointer()
                                    .text_size(typo.xs_size())
                                    .text_color(tokens.text_strong)
                                    .child(icon(
                                        if collapsed {
                                            ICON_CHEVRON_RIGHT
                                        } else {
                                            ICON_CHEVRON_DOWN
                                        },
                                        11.0,
                                        tokens.text_muted,
                                    ))
                                    .child(tr!("agentSession", "queuedCount", count = count))
                                    .on_click(cx.listener(|this, _, _window, cx| {
                                        this.toggle_queued_collapsed(cx);
                                    })),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .when(paused, |el| {
                                        el.child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(4.0))
                                                .text_size(typo.xxs_size())
                                                .text_color(tokens.warning)
                                                .child(icon(ICON_ALERT, 11.0, tokens.warning))
                                                .child(t("agentSession", "queuePausedHint")),
                                        )
                                        .child(
                                            div()
                                                .id("agent-queue-resume")
                                                .px(px(7.0))
                                                .py(px(2.0))
                                                .rounded(px(5.0))
                                                .bg(tokens.accent_subtle)
                                                .text_size(typo.xxs_size())
                                                .text_color(tokens.accent)
                                                .cursor_pointer()
                                                .hover(|s| s.opacity(0.9))
                                                .child(t("agentSession", "queueResume"))
                                                .on_click(cx.listener(|this, _, _window, cx| {
                                                    this.resume_queue(cx);
                                                })),
                                        )
                                    })
                                    .child(
                                        div()
                                            .id("agent-queue-clear-all")
                                            .px(px(6.0))
                                            .py(px(2.0))
                                            .rounded(px(5.0))
                                            .text_size(typo.xxs_size())
                                            .text_color(tokens.text_muted)
                                            .cursor_pointer()
                                            .hover(move |s| {
                                                s.bg(tokens.hover_bg)
                                                    .text_color(tokens.text_strong)
                                            })
                                            .child(t("agentSession", "queueClearAll"))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.clear_queued_all(window, cx);
                                            })),
                                    ),
                            ),
                    )
                    // 展开列表
                    .when(!collapsed, |el| {
                        el.child(
                            div()
                                .border_t_1()
                                .border_color(tokens.border_soft)
                                .px(px(6.0))
                                .py(px(4.0))
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .children(state.queued_prompts.iter().enumerate().map(
                                    |(qidx, sub)| {
                                        // 操作一律按稳定 id 定位：渲染到点击之间队首可能已发走、下标前移
                                        let qid = sub.id;
                                        let preview: String = sub
                                            .text
                                            .lines()
                                            .find(|l| !l.trim().is_empty())
                                            .unwrap_or("")
                                            .trim()
                                            .chars()
                                            .take(90)
                                            .collect();
                                        let is_editing = editing_id == Some(qid);
                                        let can_up = qidx > 0;
                                        let can_down = qidx + 1 < count;
                                        div()
                                            .px(px(6.0))
                                            .py(px(4.0))
                                            .rounded(px(6.0))
                                            .when(is_editing, |row| {
                                                row.bg(tokens.accent_subtle)
                                                    .border_1()
                                                    .border_color(ui::with_alpha(
                                                        tokens.accent,
                                                        0.45,
                                                    ))
                                            })
                                            .flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .text_size(typo.xs_size())
                                            .child(
                                                ui::mono(div())
                                                    .flex_none()
                                                    .text_size(typo.xxs_size())
                                                    .text_color(tokens.text_subtle)
                                                    .child(format!("#{}", qidx + 1)),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_color(tokens.text_body)
                                                    .child(preview),
                                            )
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(2.0))
                                                    .when(can_up, |row| {
                                                        row.child(queue_icon_btn(
                                                            format!("q-up-{qid}"),
                                                            ICON_ARROW_UP,
                                                            t("agentSession", "queueMoveUp"),
                                                            tokens,
                                                            cx.listener(
                                                                move |this, _, _window, cx| {
                                                                    this.move_queued(qid, -1, cx);
                                                                },
                                                            ),
                                                        ))
                                                    })
                                                    .when(can_down, |row| {
                                                        row.child(queue_icon_btn(
                                                            format!("q-down-{qid}"),
                                                            ICON_ARROW_DOWN,
                                                            t("agentSession", "queueMoveDown"),
                                                            tokens,
                                                            cx.listener(
                                                                move |this, _, _window, cx| {
                                                                    this.move_queued(qid, 1, cx);
                                                                },
                                                            ),
                                                        ))
                                                    })
                                                    .child(queue_icon_btn(
                                                        format!("q-edit-{qid}"),
                                                        ICON_EDIT,
                                                        t("agentSession", "queueEdit"),
                                                        tokens,
                                                        cx.listener(move |this, _, window, cx| {
                                                            this.begin_edit_queued(
                                                                qid, window, cx,
                                                            );
                                                        }),
                                                    ))
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!(
                                                                "q-send-{qid}"
                                                            )))
                                                            .px(px(6.0))
                                                            .py(px(2.0))
                                                            .rounded(px(4.0))
                                                            .cursor_pointer()
                                                            .text_size(typo.xxs_size())
                                                            .text_color(tokens.accent)
                                                            .hover(move |s| s.bg(tokens.hover_bg))
                                                            .child(t(
                                                                "agentSession",
                                                                "queueSendNow",
                                                            ))
                                                            .on_click(cx.listener(
                                                                move |this, _, window, cx| {
                                                                    this.send_queued_now(
                                                                        qid, window, cx,
                                                                    );
                                                                },
                                                            )),
                                                    )
                                                    .child(queue_icon_btn(
                                                        format!("rm-queue-{qid}"),
                                                        ICON_CLOSE,
                                                        t("agentSession", "cancelEdit"),
                                                        tokens,
                                                        cx.listener(move |this, _, window, cx| {
                                                            this.remove_queued(qid, window, cx);
                                                        }),
                                                    )),
                                            )
                                    },
                                )),
                        )
                    }),
            ),
    )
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
        .w(px(20.0))
        .h(px(20.0))
        .rounded(px(4.0))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |s| s.bg(tokens.hover_bg))
        .tip(tip_text)
        .child(icon(shapes, 11.0, tokens.text_muted))
        .on_click(on_click)
}

/// 渲染「正在编辑排队消息 #N · 保存修改 / 取消」横幅。
fn render_editing_queued_banner(
    idx: Option<usize>,
    tokens: ChatTokens,
    typo: ChatTypography,
    cx: &mut Context<AgentSessionView>,
) -> gpui::Div {
    let mut inner = div()
        .w_full()
        .px(px(10.0))
        .py(px(5.0))
        .rounded(px(8.0))
        .bg(tokens.accent_subtle)
        .border_1()
        .border_color(ui::with_alpha(tokens.accent, 0.45))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0));
    if let Some(w) = typo.max_width_px {
        inner = inner.max_w(px(w));
    }
    div()
        .w_full()
        .flex()
        .justify_center()
        .px(px(24.0))
        .pb(px(4.0))
        .child(
            inner
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .text_size(typo.xs_size())
                        .text_color(tokens.accent)
                        .child(icon(ICON_EDIT, 11.5, tokens.accent))
                        .child(match idx {
                            Some(i) => format!(
                                "{} #{}",
                                t("agentSession", "editingQueuedBanner"),
                                i + 1
                            ),
                            None => t("agentSession", "editingQueuedBanner").to_string(),
                        }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .id("agent-save-edit-queued")
                                .px(px(8.0))
                                .py(px(2.0))
                                .rounded(px(5.0))
                                .bg(tokens.accent)
                                .text_size(typo.xxs_size())
                                .text_color(tokens.primary_fg)
                                .cursor_pointer()
                                .hover(|s| s.opacity(0.9))
                                .child(t("agentSession", "saveEdit"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.save_edit_queued(window, cx);
                                })),
                        )
                        .child(
                            div()
                                .id("agent-cancel-edit-queued")
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded(px(5.0))
                                .text_size(typo.xxs_size())
                                .text_color(tokens.text_muted)
                                .cursor_pointer()
                                .hover(move |s| {
                                    s.bg(tokens.hover_bg).text_color(tokens.text_strong)
                                })
                                .child(t("agentSession", "cancelEdit"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.cancel_edit_queued(window, cx);
                                })),
                        ),
                ),
        )
}

/// 渲染 `@` / `/` / `$` 补全菜单（带分组标题、加载中/失败态、目录图标、文件名在前路径在后、鼠标移动防抖）。
fn render_completion_popup(
    popup: &CompletionPopup,
    tokens: ChatTokens,
    typo: ChatTypography,
    cx: &mut Context<AgentSessionView>,
) -> AnyElement {
    let header = match popup.kind {
        CompletionKind::File => t("agentSession", "mentionFiles"),
        CompletionKind::Command => t("agentSession", "commandsAndSkills"),
        CompletionKind::Skill => t("agentSession", "skillMenuTitle"),
    };
    let empty_text = match popup.kind {
        CompletionKind::File => t("agentSession", "noMatchingFile"),
        CompletionKind::Command => t("agentSession", "noMatchingCommand"),
        CompletionKind::Skill => t("agentSession", "noMatchingSkill"),
    };
    let mut box_div = div().id("agent-completion-scroll").w_full();
    if let Some(w) = typo.max_width_px {
        box_div = box_div.max_w(px(w));
    }

    let mut rows: Vec<AnyElement> = Vec::new();
    let mut last_group: Option<CompletionGroup> = None;
    for (idx, item) in popup.items.iter().enumerate() {
        if let Some(group) = item.group
            && last_group != Some(group)
        {
            last_group = Some(group);
            let group_label = match group {
                CompletionGroup::Commands => t("agentSession", "completionGroupCommands"),
                CompletionGroup::Skills => t("agentSession", "completionGroupSkills"),
                CompletionGroup::Recent => t("agentSession", "completionGroupRecent"),
                CompletionGroup::Files => t("agentSession", "completionGroupFiles"),
            };
            rows.push(
                div()
                    .px(px(8.0))
                    .pt(px(if idx == 0 { 2.0 } else { 6.0 }))
                    .pb(px(2.0))
                    .text_size(px(10.0))
                    .text_color(tokens.text_subtle)
                    .child(group_label.to_uppercase())
                    .into_any_element(),
            );
        }

        let selected = idx == popup.selected;
        let muted_prefix = item.muted_prefix.clone();
        let label = item.label.clone();
        let desc = item.description.clone();
        let has_desc = !desc.is_empty();
        let badge = item.badge.clone();
        let leading_icon = match popup.kind {
            CompletionKind::File => Some(if item.is_dir { ICON_FOLDER } else { ICON_FILE }),
            _ => None,
        };

        rows.push(
            div()
                .id(SharedString::from(format!("comp-item-{idx}")))
                .px(px(8.0))
                .py(px(5.0))
                .rounded(px(6.0))
                .cursor_pointer()
                .flex()
                .items_center()
                .gap(px(7.0))
                .when(selected, |el| el.bg(tokens.accent_subtle))
                .hover(move |s| s.bg(tokens.hover_bg))
                .text_size(typo.xs_size())
                .when_some(leading_icon, |el, shapes| {
                    el.child(icon(
                        shapes,
                        12.0,
                        if selected {
                            tokens.accent
                        } else {
                            tokens.text_muted
                        },
                    ))
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_none()
                        .max_w(px(260.0))
                        .truncate()
                        .children(muted_prefix.map(|p| {
                            div().text_color(tokens.text_muted).child(p)
                        }))
                        .child(
                            div()
                                .text_color(if selected {
                                    tokens.accent
                                } else {
                                    tokens.text_strong
                                })
                                .child(label),
                        ),
                )
                .when(has_desc, |el| {
                    el.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(typo.xxs_size())
                            .text_color(tokens.text_muted)
                            .child(desc),
                    )
                })
                .when(!has_desc, |el| el.child(div().flex_1()))
                .children(badge.map(|b| {
                    div()
                        .flex_none()
                        .px(px(6.0))
                        .py(px(1.0))
                        .rounded(px(5.0))
                        .bg(tokens.pill_bg)
                        .border_1()
                        .border_color(tokens.border_soft)
                        .text_size(px(10.0))
                        .text_color(tokens.text_muted)
                        .child(b)
                }))
                .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _window, cx| {
                    this.on_completion_item_mouse_move(idx, ev.position, cx);
                }))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.apply_completion(idx, window, cx);
                }))
                .into_any_element(),
        );
    }

    div()
        .w_full()
        .flex()
        .justify_center()
        .px(px(24.0))
        .pb(px(6.0))
        .child(
            box_div
                .occlude()
                .max_h(px(250.0))
                .overflow_y_scroll()
                .rounded(px(10.0))
                .bg(tokens.card_bg)
                .border_1()
                .border_color(tokens.border_card)
                .shadow_md()
                .p(px(5.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .px(px(8.0))
                        .py(px(3.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(typo.xxs_size())
                                .text_color(tokens.text_muted)
                                .child(header),
                        )
                        .child(
                            div()
                                .id("agent-completion-dismiss")
                                .p(px(2.0))
                                .rounded(px(4.0))
                                .cursor_pointer()
                                .hover(move |s| s.bg(tokens.hover_bg))
                                .child(icon(ICON_CLOSE, 10.5, tokens.text_muted))
                                .on_click(cx.listener(|this, _, _window, cx| {
                                    this.dismiss_completion(cx);
                                })),
                        ),
                )
                .when(popup.loading && popup.items.is_empty(), |el| {
                    el.child(
                        div()
                            .px(px(10.0))
                            .py(px(8.0))
                            .text_size(typo.xs_size())
                            .text_color(tokens.text_muted)
                            .child(t("agentSession", "loadingFiles")),
                    )
                })
                .when_some(popup.error.as_ref(), |el, err| {
                    el.child(
                        div()
                            .px(px(10.0))
                            .py(px(8.0))
                            .text_size(typo.xs_size())
                            .text_color(tokens.error)
                            .child(tr!("agentSession", "filesLoadFailed", err = err.clone())),
                    )
                })
                .when(
                    !popup.loading && popup.error.is_none() && popup.items.is_empty(),
                    |el| {
                        el.child(
                            div()
                                .px(px(10.0))
                                .py(px(8.0))
                                .text_size(typo.xs_size())
                                .text_color(tokens.text_muted)
                                .child(empty_text),
                        )
                    },
                )
                .children(rows),
        )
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
    let models = view.filtered_models(state, cx);
    let highlight = view.model_highlight.min(models.len().saturating_sub(1));
    let current_model_id = state
        .active_model_option()
        .map(|m| m.id.clone())
        .or_else(|| state.model.clone());
    let max_w = (view.panel_width_px - 2.0 * composer_gutter_x(view.panel_width_px)).max(200.0);

    let list: AnyElement = if state.available_models.is_empty() || models.is_empty() {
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
            .children(models.into_iter().enumerate().map(|(midx, m)| {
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
                    .child(
                        div()
                            .size(px(14.0))
                            .flex_none()
                            .when(selected, |d| d.child(icon(ICON_CHECK, 14.0, tokens.text_muted))),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.choose_model(mid.clone(), window, cx);
                    }))
            }))
            .into_any_element()
    };

    div()
        .id("agent-model-effort-popover")
        .occlude()
        .w(px(384.0_f32.min(max_w)))
        .p(px(4.0))
        .rounded(px(8.0))
        .bg(tokens.popover_bg)
        .border_1()
        .border_color(tokens.border_card)
        .shadow_md()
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
                .child(Input::new(&view.model_search_input).small().appearance(false)),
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
                div()
                    .flex_1()
                    .h(px(28.0))
                    .flex()
                    .items_center()
                    .child(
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
        .track_focus(&view.mode_menu_focus)
        .occlude()
        .w(px(288.0))
        .p(px(4.0))
        .rounded(px(8.0))
        .bg(tokens.popover_bg)
        .border_1()
        .border_color(tokens.border_card)
        .shadow_md()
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
            let fg = if full { tokens.warning } else { tokens.text_body };
            let desc = permission_mode_desc(mode, driver);
            div()
                .id(SharedString::from(format!("mode-opt-{mode:?}")))
                .min_h(px(30.0))
                .px(px(8.0))
                .py(px(if inline_desc { 4.0 } else { 0.0 }))
                .rounded(px(6.0))
                .when(i == highlight, |row| row.bg(tokens.hover_bg))
                .cursor_pointer()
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
                    if full { tokens.warning } else { tokens.text_muted },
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
                .child(
                    div()
                        .size(px(14.0))
                        .flex_none()
                        .when(selected, |d| d.child(icon(ICON_CHECK, 14.0, tokens.text_muted))),
                )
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
            .flex()
            .items_center()
            .gap(px(8.0))
            .text_size(typo.xs_size())
            .text_color(tokens.text_body)
    };
    let shown = shown_permission_mode(state);
    let context_summary = fit
        .hides("context")
        .then(|| render_context_popover(state, tokens, typo, cx))
        .flatten();
    div()
        .id("agent-more-controls-popover")
        .occlude()
        .w(px(288.0))
        .p(px(4.0))
        .rounded(px(8.0))
        .bg(tokens.popover_bg)
        .border_1()
        .border_color(tokens.border_card)
        .shadow_md()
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
        .children(context_summary)
        .into_any_element()
}

pub(super) fn permission_mode_label(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Manual => t("agentSession", "modeManual"),
        PermissionMode::AcceptEdits => t("agentSession", "modeAcceptEdits"),
        PermissionMode::Plan => t("agentSession", "modePlan"),
        PermissionMode::Auto => t("agentSession", "modeAuto"),
        PermissionMode::FullAccess => t("agentSession", "modeFullAccess"),
    }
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
