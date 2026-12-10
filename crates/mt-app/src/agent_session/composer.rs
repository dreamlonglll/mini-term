//! 原生聊天底部浮空居中 Composer（§5.6 完整实现）：
//! - 外围透明保留背景图透出，居中按 `typo.max_width_px` 对齐；
//! - 排队卡（`N queued` 可折叠、暂停横幅 + Resume / Clear all、重排 / 编辑 / 立即发送 / 删除）；
//! - `@` / `/` / `$` 补全浮层（分组标题、Recent 置顶、目录项、加载中与错误态、鼠标坐标防抖）；
//! - 行内不可编辑原子 pill（`InlineToken`：文件 / 技能 / ≥32KB 长粘贴 / 图片）+ 点击打开/预览；
//! - 附件缩略图区（`gpui_component::attachment::Attachment` 56px 方形、`#n` 多图序号、丢图红框重选）；
//! - 合并「模型 · effort」弹窗（内嵌搜索框 + 自绘分档滑块：点击/拖动/键盘）；
//! - 权限模式弹窗（4 项含图标与描述、`Auto` 警告色、`Plan` 芯片、下一条生效 tooltip）；
//! - 响应式控件行（按实测面板宽度自动收缩文字或折入 `…` 菜单）；
//! - 16px 上下文环 + 32px 发送/停止合一圆钮（运行中空输入变红 Stop，350ms 防双击）。

use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, Axis, Context, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, ParentElement, SharedString, StatefulInteractiveElement,
    Styled, div, prelude::FluentBuilder as _, px,
};
use gpui_component::Sizable as _;
use gpui_component::attachment::{Attachment, AttachmentMedia, AttachmentStatus};
use gpui_component::input::{InlineTokenContext, Input, Paste, Textarea};
use mt_app_core::agent_session::{
    AgentDriverKind, AgentRunStatus, AgentThreadState, InlinePillKind, MessageAttachment,
    PermissionMode, decode_pill_token_id, effort_slider_key_target, is_pasted_image_path,
};
use mt_ui::tooltip::TooltipExt as _;

use crate::i18n::{t, tr};
use crate::ui;

use super::context_ring::{render_context_popover, render_context_ring_button};
use super::icons::{
    ICON_ALERT, ICON_ARROW_DOWN, ICON_ARROW_UP, ICON_CHECK, ICON_CHEVRON_DOWN, ICON_CHEVRON_RIGHT,
    ICON_CLIPBOARD, ICON_CLOSE, ICON_EDIT, ICON_FILE, ICON_FOLDER, ICON_IMAGE, ICON_MCP, ICON_MORE,
    ICON_PLAN, ICON_SHIELD, ICON_SPARKLE, ICON_STOP, icon,
};
use super::theme::{ChatTokens, ChatTypography};
use super::{AgentSessionView, CompletionGroup, CompletionKind, CompletionPopup};

pub const COMPOSER_CONTEXT: &str = "AgentSessionComposer";
/// Effort 分档滑块获得焦点时的键位上下文。
pub const EFFORT_SLIDER_CONTEXT: &str = "AgentEffortSlider";

/// 渲染底部居中浮空 Composer（排队卡 + 补全浮层 + 浮出弹窗 + 输入卡）。
///
/// `input_visible = false`：有待处理的审批 / 提问，交互卡顶替了输入框（orca `composerShown =
/// prompt === null`），只留排队列表；输入框实体与草稿原样留着，卡片离开后原样回来。
pub(super) fn render_composer(
    view: &AgentSessionView,
    state: &AgentThreadState,
    enter_to_queue: bool,
    input_visible: bool,
    tokens: ChatTokens,
    typo: ChatTypography,
    cx: &mut Context<AgentSessionView>,
) -> AnyElement {
    let apply_max_w = move |d: gpui::Div| -> gpui::Div {
        if let Some(w) = typo.max_width_px {
            d.max_w(px(w))
        } else {
            d
        }
    };
    let is_stopping = state.status == AgentRunStatus::Stopping;
    let is_working = matches!(
        state.status,
        AgentRunStatus::Working | AgentRunStatus::Stopping
    );
    let can_steer = state.capabilities.can_steer && !is_stopping;
    let has_text = !view.composer_input.read(cx).value().trim().is_empty()
        || !view.attachments.is_empty();
    let is_editing_queued = view.editing_queued.is_some();

    let model_label = state
        .display_model_label()
        .unwrap_or_else(|| t("agentSession", "defaultModel").to_string());
    let show_effort = state.capabilities.can_switch_effort && !state.available_efforts.is_empty();
    let effort_label = state.display_effort_label();
    let combined_model_label = match (show_effort, effort_label.as_deref()) {
        (true, Some(ef)) if !ef.is_empty() => format!("{model_label} · {ef}"),
        _ => model_label.clone(),
    };

    let current_mode = state.permission_mode;
    let mode_label = permission_mode_label(current_mode);
    let mode_tip: SharedString = if is_working
        && let Some(applied) = view.applied_turn_mode
        && applied != current_mode
    {
        tr!(
            "agentSession",
            "modeNextEffectiveTip",
            next = mode_label,
            current = permission_mode_label(applied)
        )
        .into()
    } else {
        t("agentSession", "modeTip").into()
    };

    // 响应式控件行档位（宽 >= 560 / 中 420..560 / 极窄 < 420）
    let compact_controls = view.panel_width_px < 560.0;
    let ultra_narrow = view.panel_width_px < 420.0;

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
    let completion_popup = view
        .completion
        .as_ref()
        .map(|popup| render_completion_popup(popup, tokens, typo, cx));
    // 编辑中的那条按 id 找当前位置（队首发走后下标会前移）；已不在队列里时不显示序号
    let editing_banner = view.editing_queued.as_ref().map(|(qid, _)| {
        let idx = state.queued_index(*qid);
        render_editing_queued_banner(idx, tokens, typo, cx)
    });

    // 浮层（模型·effort / 权限模式 / 更多控件 / 上下文环详情）挂在输入卡正上方
    let active_popover: Option<AnyElement> = if view.model_popover_open {
        Some(render_model_effort_popover(view, state, tokens, typo, cx))
    } else if view.mode_popover_open {
        Some(render_mode_popover(state, tokens, typo, cx))
    } else if view.more_controls_open {
        Some(render_more_controls_popover(
            state,
            current_mode,
            tokens,
            typo,
            cx,
        ))
    } else if view.context_popover_open {
        render_context_popover(state, tokens, typo, cx).map(|card| {
            div()
                .w_full()
                .flex()
                .justify_center()
                .px(px(24.0))
                .pb(px(6.0))
                .child(
                    apply_max_w(div().w_full())
                        .flex()
                        .justify_end()
                        .child(card),
                )
                .into_any_element()
        })
    } else {
        None
    };

    let attachments_bar = render_attachments_bar(view, tokens, typo, cx);
    let context_ring_el = (!ultra_narrow)
        .then(|| render_context_ring_button(state, tokens, cx))
        .flatten();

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

    // 32px 发送 / 停止合一圆钮判定（§5.6）
    let primary_is_stop = is_working && !has_text && !is_editing_queued;
    let primary_tip = if is_editing_queued {
        t("agentSession", "saveEdit")
    } else if primary_is_stop {
        if is_stopping {
            t("agentSession", "statusStopping")
        } else {
            t("agentSession", "stop")
        }
    } else if is_working {
        if !enter_to_queue && can_steer {
            t("agentSession", "steer")
        } else {
            t("agentSession", "queue")
        }
    } else {
        t("agentSession", "send")
    };

    // 运行中且有内容时，根据配置提供互补快捷按钮（排队↔插话）+ 旁置轻量停止钮
    let show_alt_send_chip = is_working && !is_editing_queued && has_text && can_steer;
    let alt_send_is_steer = enter_to_queue; // 默认 Enter 排队，则旁置「插话引导」；互换后旁置「排队」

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
                .px(px(24.0))
                .pt(px(6.0))
                .pb(px(14.0))
                // 捕获阶段优先拦截 `input::Paste`：外部文件 / 截图 / 单行图路径 / >=32KB 长文本转 pill
                .capture_action(cx.listener(|this, _: &Paste, window, cx| {
                    if this.try_paste_clipboard_attachment(window, cx) {
                        cx.stop_propagation();
                    }
                }))
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    this.handle_composer_key_down(event, window, cx);
                }))
                .child(
                    apply_max_w(div().w_full())
                        .p(px(6.0))
                        .rounded(px(12.0))
                        .bg(tokens.composer_bg)
                        .border_1()
                        .border_color(if is_editing_queued {
                            tokens.accent
                        } else {
                            tokens.composer_border
                        })
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .children(attachments_bar)
                        .child(div().px(px(6.0)).pt(px(4.0)).child(textarea_el))
                        .child(
                            div()
                                .px(px(4.0))
                                .pb(px(2.0))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(6.0))
                                // 左侧控件行
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .items_center()
                                        .gap(px(4.0))
                                        // Plan 模式显眼芯片（在控件行最左侧）
                                        .when(current_mode == PermissionMode::Plan, |el| {
                                            el.child(
                                                div()
                                                    .id("agent-plan-mode-chip")
                                                    .h(px(24.0))
                                                    .px(px(7.0))
                                                    .rounded(px(6.0))
                                                    .bg(tokens.accent_subtle)
                                                    .border_1()
                                                    .border_color(ui::with_alpha(
                                                        tokens.accent,
                                                        0.45,
                                                    ))
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(4.0))
                                                    .text_size(typo.xxs_size())
                                                    .text_color(tokens.accent)
                                                    .cursor_pointer()
                                                    .hover(|s| s.opacity(0.9))
                                                    .child(icon(ICON_PLAN, 11.5, tokens.accent))
                                                    .child(t("agentSession", "modePlan"))
                                                    .child(icon(ICON_CLOSE, 9.5, tokens.accent))
                                                    .on_click(cx.listener(
                                                        |this, _, _window, cx| {
                                                            this.select_permission_mode(
                                                                PermissionMode::Manual,
                                                                cx,
                                                            );
                                                        },
                                                    )),
                                            )
                                        })
                                        // 附加图片（极窄时收入 `…` 菜单）
                                        .when(!ultra_narrow, |el| {
                                            el.child(
                                                div()
                                                    .id("agent-attach-img")
                                                    .w(px(26.0))
                                                    .h(px(26.0))
                                                    .rounded(px(7.0))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .cursor_pointer()
                                                    .hover(move |s| s.bg(tokens.hover_bg))
                                                    .tip(t("agentSession", "attachImage"))
                                                    .child(icon(
                                                        ICON_IMAGE,
                                                        14.0,
                                                        tokens.text_muted,
                                                    ))
                                                    .on_click(cx.listener(
                                                        |this, _, window, cx| {
                                                            this.pick_image_files(window, cx);
                                                        },
                                                    )),
                                            )
                                        })
                                        // 合并「模型 · effort」选择器
                                        .child(
                                            div()
                                                .id("agent-model-effort-picker")
                                                .h(px(26.0))
                                                .px(px(8.0))
                                                .max_w(px(if ultra_narrow {
                                                    128.0
                                                } else if compact_controls {
                                                    156.0
                                                } else {
                                                    240.0
                                                }))
                                                .rounded(px(6.0))
                                                .when(view.model_popover_open, |el| {
                                                    el.bg(tokens.hover_bg)
                                                })
                                                .flex()
                                                .items_center()
                                                .gap(px(4.0))
                                                .text_size(typo.xs_size())
                                                .text_color(if view.model_popover_open {
                                                    tokens.text_strong
                                                } else {
                                                    tokens.text_muted
                                                })
                                                .cursor_pointer()
                                                .hover(move |s| {
                                                    s.bg(tokens.hover_bg)
                                                        .text_color(tokens.text_strong)
                                                })
                                                .tip(t("agentSession", "modelEffortTip"))
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .truncate()
                                                        .child(combined_model_label),
                                                )
                                                .child(icon(
                                                    ICON_CHEVRON_DOWN,
                                                    11.0,
                                                    tokens.text_muted,
                                                ))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(
                                                        |this, _: &MouseDownEvent, window, cx| {
                                                            cx.stop_propagation();
                                                            this.toggle_model_popover(window, cx);
                                                        },
                                                    ),
                                                ),
                                        )
                                        // 权限模式选择器（中窄隐藏文案仅留图标，极窄收入 `…` 菜单）
                                        .when(!ultra_narrow, |el| {
                                            let is_auto = current_mode == PermissionMode::Auto;
                                            let icon_color = if is_auto {
                                                tokens.warning
                                            } else if current_mode == PermissionMode::Plan {
                                                tokens.accent
                                            } else {
                                                tokens.text_muted
                                            };
                                            el.child(
                                                div()
                                                    .id("agent-mode-picker")
                                                    .h(px(26.0))
                                                    .px(px(if compact_controls { 6.0 } else { 8.0 }))
                                                    .rounded(px(6.0))
                                                    .when(view.mode_popover_open, |el| {
                                                        el.bg(tokens.hover_bg)
                                                    })
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(4.0))
                                                    .text_size(typo.xs_size())
                                                    .text_color(if is_auto {
                                                        tokens.warning
                                                    } else if view.mode_popover_open {
                                                        tokens.text_strong
                                                    } else {
                                                        tokens.text_muted
                                                    })
                                                    .cursor_pointer()
                                                    .hover(move |s| {
                                                        s.bg(tokens.hover_bg)
                                                            .text_color(tokens.text_strong)
                                                    })
                                                    .tip(mode_tip)
                                                    .child(icon(
                                                        permission_mode_icon(current_mode),
                                                        12.5,
                                                        icon_color,
                                                    ))
                                                    .when(!compact_controls, |el| {
                                                        el.child(mode_label)
                                                    })
                                                    .child(icon(
                                                        ICON_CHEVRON_DOWN,
                                                        10.5,
                                                        tokens.text_muted,
                                                    ))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(
                                                            |this,
                                                             _: &MouseDownEvent,
                                                             _window,
                                                             cx| {
                                                                cx.stop_propagation();
                                                                this.toggle_mode_popover(cx);
                                                            },
                                                        ),
                                                    ),
                                            )
                                        })
                                        // 极窄面板溢出 `…` 按钮
                                        .when(ultra_narrow, |el| {
                                            el.child(
                                                div()
                                                    .id("agent-more-controls-btn")
                                                    .w(px(26.0))
                                                    .h(px(26.0))
                                                    .rounded(px(6.0))
                                                    .when(view.more_controls_open, |el| {
                                                        el.bg(tokens.hover_bg)
                                                    })
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .cursor_pointer()
                                                    .hover(move |s| s.bg(tokens.hover_bg))
                                                    .tip(t("agentSession", "moreControlsTip"))
                                                    .child(icon(ICON_MORE, 13.0, tokens.text_muted))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(
                                                            |this,
                                                             _: &MouseDownEvent,
                                                             _window,
                                                             cx| {
                                                                cx.stop_propagation();
                                                                this.toggle_more_controls(cx);
                                                            },
                                                        ),
                                                    ),
                                            )
                                        }),
                                )
                                // 右侧：上下文环 + 互补发送快捷钮 + 32px 发送/停止合一圆钮
                                .child(
                                    div()
                                        .flex_none()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .children(context_ring_el)
                                        .when(show_alt_send_chip, |el| {
                                            let alt_label = if alt_send_is_steer {
                                                t("agentSession", "steer")
                                            } else {
                                                t("agentSession", "queue")
                                            };
                                            el.child(
                                                div()
                                                    .id("agent-alt-send-btn")
                                                    .h(px(26.0))
                                                    .px(px(9.0))
                                                    .rounded_full()
                                                    .bg(tokens.accent_subtle)
                                                    .border_1()
                                                    .border_color(ui::with_alpha(
                                                        tokens.accent,
                                                        0.45,
                                                    ))
                                                    .flex()
                                                    .items_center()
                                                    .text_size(typo.xxs_size())
                                                    .text_color(tokens.accent)
                                                    .cursor_pointer()
                                                    .hover(|s| s.opacity(0.9))
                                                    .child(alt_label)
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            this.submit_composer(
                                                                alt_send_is_steer,
                                                                window,
                                                                cx,
                                                            );
                                                        },
                                                    )),
                                            )
                                        })
                                        // 运行中且有内容时，旁置紧凑 Stop 图标防止紧急中止要先清空输入
                                        .when(is_working && !primary_is_stop, |el| {
                                            el.child(
                                                div()
                                                    .id("agent-stop-aux-btn")
                                                    .w(px(26.0))
                                                    .h(px(26.0))
                                                    .rounded_full()
                                                    .bg(if is_stopping {
                                                        tokens.pill_bg
                                                    } else {
                                                        ui::with_alpha(tokens.error, 0.14)
                                                    })
                                                    .border_1()
                                                    .border_color(if is_stopping {
                                                        tokens.border_soft
                                                    } else {
                                                        ui::with_alpha(tokens.error, 0.45)
                                                    })
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .tip(if is_stopping {
                                                        t("agentSession", "statusStopping")
                                                    } else {
                                                        t("agentSession", "stop")
                                                    })
                                                    .child(icon(
                                                        ICON_STOP,
                                                        10.0,
                                                        if is_stopping {
                                                            tokens.text_subtle
                                                        } else {
                                                            tokens.error
                                                        },
                                                    ))
                                                    .when(!is_stopping, |btn| {
                                                        btn.cursor_pointer()
                                                            .hover(|s| s.opacity(0.88))
                                                            .on_click(cx.listener(
                                                                |this, _, _window, cx| {
                                                                    this.request_stop_with_debounce(
                                                                        cx,
                                                                    );
                                                                },
                                                            ))
                                                    }),
                                            )
                                        })
                                        // 主 32px 发送 / 停止合一圆钮
                                        .child(if primary_is_stop {
                                            div()
                                                .id("agent-primary-stop-btn")
                                                .w(px(32.0))
                                                .h(px(32.0))
                                                .rounded_full()
                                                .bg(if is_stopping {
                                                    tokens.pill_bg
                                                } else {
                                                    tokens.error
                                                })
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .tip(primary_tip)
                                                .child(icon(
                                                    ICON_STOP,
                                                    12.0,
                                                    if is_stopping {
                                                        tokens.text_subtle
                                                    } else {
                                                        gpui::white()
                                                    },
                                                ))
                                                .when(!is_stopping, |btn| {
                                                    btn.cursor_pointer()
                                                        .hover(|s| s.opacity(0.9))
                                                        .on_click(cx.listener(
                                                            |this, _, _window, cx| {
                                                                this.request_stop_with_debounce(cx);
                                                            },
                                                        ))
                                                })
                                                .into_any_element()
                                        } else {
                                            div()
                                                .id("agent-send-btn")
                                                .w(px(32.0))
                                                .h(px(32.0))
                                                .rounded_full()
                                                .bg(if has_text {
                                                    tokens.accent
                                                } else {
                                                    tokens.pill_bg
                                                })
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .when(has_text, |el| {
                                                    el.cursor_pointer().hover(|s| s.opacity(0.9))
                                                })
                                                .tip(primary_tip)
                                                .child(icon(
                                                    if is_editing_queued {
                                                        ICON_CHECK
                                                    } else {
                                                        ICON_ARROW_UP
                                                    },
                                                    14.0,
                                                    if has_text {
                                                        tokens.primary_fg
                                                    } else {
                                                        tokens.text_muted
                                                    },
                                                ))
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.submit_composer_primary(window, cx);
                                                }))
                                                .into_any_element()
                                        }),
                                ),
                        ),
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

/// 合并「模型 · effort」自定义弹出卡（内嵌搜索框 + 模型列表 + 自绘 effort 分档滑块）。
fn render_model_effort_popover(
    view: &AgentSessionView,
    state: &AgentThreadState,
    tokens: ChatTokens,
    typo: ChatTypography,
    cx: &mut Context<AgentSessionView>,
) -> AnyElement {
    let query = view
        .model_search_input
        .read(cx)
        .value()
        .trim()
        .to_ascii_lowercase();
    let current_model_id = state
        .active_model_option()
        .map(|m| m.id.clone())
        .or_else(|| state.model.clone());
    let filtered_models: Vec<_> = state
        .available_models
        .iter()
        .filter(|m| {
            query.is_empty()
                || m.label.to_ascii_lowercase().contains(&query)
                || m.id.to_ascii_lowercase().contains(&query)
                || m.description
                    .as_deref()
                    .is_some_and(|d| d.to_ascii_lowercase().contains(&query))
        })
        .cloned()
        .collect();

    let is_working = matches!(
        state.status,
        AgentRunStatus::Working | AgentRunStatus::Stopping
    );
    let show_next_hint = is_working || state.driver == AgentDriverKind::CodexAppServer;

    let can_effort =
        state.capabilities.can_switch_effort && !state.available_efforts.is_empty();
    let efforts = state.available_efforts.clone();
    // 当前值落在哪一档；不是任何一档（未设置 / 别处改成了列表外的值）时为 `None`，
    // 键盘步进从「第 -1 档」算起（orca `restIndex = -1`），画面上仍高亮首档。
    let current_effort_pos = efforts.iter().position(|ef| {
        state
            .reasoning_effort
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case(&ef.id))
    });
    let current_effort_idx = current_effort_pos.unwrap_or(0);
    let current_effort_label = efforts
        .get(current_effort_idx)
        .map(|e| e.label.clone())
        .unwrap_or_else(|| t("agentSession", "defaultEffort").to_string());

    let mut wrapper = div().w_full().flex().justify_start();
    if let Some(w) = typo.max_width_px {
        wrapper = wrapper.max_w(px(w));
    }

    let efforts_for_key = efforts.clone();
    let effort_section = if can_effort {
        let total = efforts.len();
        let slider_focus = view.effort_slider_focus.clone();
        div()
            .id("agent-effort-slider-section")
            // 可聚焦：点一下即聚焦（见下方各档的 mouse_down），聚焦后键盘可用
            .track_focus(&view.effort_slider_focus)
            .key_context(EFFORT_SLIDER_CONTEXT)
            .pt(px(8.0))
            .border_t_1()
            .border_color(tokens.border_soft)
            .flex()
            .flex_col()
            .gap(px(6.0))
            .on_key_down(cx.listener(move |this, ev: &KeyDownEvent, _window, cx| {
                let ks = &ev.keystroke;
                if ks.modifiers.control || ks.modifiers.alt || ks.modifiers.platform {
                    return;
                }
                // 对齐 orca `NativeChatEffortSlider`：→↑PageUp 进一档、←↓PageDown 退一档、Home/End
                let Some(ni) = effort_slider_key_target(
                    ks.key.as_str(),
                    current_effort_pos,
                    efforts_for_key.len(),
                ) else {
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
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(typo.xxs_size())
                            .text_color(tokens.text_muted)
                            .child(t("agentSession", "defaultEffort")),
                    )
                    .child(
                        div()
                            .text_size(typo.xxs_size())
                            .text_color(tokens.text_strong)
                            .child(current_effort_label),
                    ),
            )
            // 自绘分档滑块（支持点击、按住左键左右滑动；聚焦后键盘 ←→↑↓/PageUp/PageDown/Home/End）
            .child(
                div()
                    .relative()
                    .w_full()
                    .py(px(4.0))
                    .flex()
                    .items_center()
                    // 底部贯穿轨道
                    .child(
                        div()
                            .absolute()
                            .left(px(8.0))
                            .right(px(8.0))
                            .h(px(3.0))
                            .rounded_full()
                            .bg(tokens.border_soft),
                    )
                    .children(efforts.iter().enumerate().map(|(eidx, ef)| {
                        let active = eidx == current_effort_idx;
                        let passed = eidx <= current_effort_idx;
                        let eid_click = ef.id.clone();
                        let eid_drag = ef.id.clone();
                        let lbl = ef.label.clone();
                        let focus_on_press = slider_focus.clone();
                        div()
                            .id(SharedString::from(format!("effort-step-{eidx}")))
                            .flex_1()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(4.0))
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    // orca 在 pointerdown 时 focus 滑块
                                    window.focus(&focus_on_press, cx);
                                    this.select_effort(eid_click.clone(), cx);
                                }),
                            )
                            .on_mouse_move(cx.listener(
                                move |this, ev: &MouseMoveEvent, _window, cx| {
                                    if ev.pressed_button == Some(MouseButton::Left) {
                                        this.select_effort(eid_drag.clone(), cx);
                                    }
                                },
                            ))
                            .child(
                                div()
                                    .w(px(if active { 12.0 } else { 8.0 }))
                                    .h(px(if active { 12.0 } else { 8.0 }))
                                    .rounded_full()
                                    .bg(if passed {
                                        tokens.accent
                                    } else {
                                        tokens.border_card
                                    })
                                    .border_1()
                                    .border_color(if active {
                                        gpui::white()
                                    } else {
                                        tokens.border_soft
                                    }),
                            )
                            .when(total <= 5, |el| {
                                el.child(
                                    div()
                                        .text_size(px(10.0))
                                        .text_color(if active {
                                            tokens.text_strong
                                        } else {
                                            tokens.text_subtle
                                        })
                                        .child(lbl),
                                )
                            })
                    })),
            )
            .when(show_next_hint, |el| {
                el.child(
                    div()
                        .text_size(px(10.5))
                        .text_color(tokens.text_subtle)
                        .child(t("agentSession", "effortAppliesNext")),
                )
            })
            .into_any_element()
    } else {
        div()
            .pt(px(6.0))
            .border_t_1()
            .border_color(tokens.border_soft)
            .text_size(typo.xxs_size())
            .text_color(tokens.text_subtle)
            .child(t("agentSession", "effortUnavailableHint"))
            .into_any_element()
    };

    div()
        .w_full()
        .flex()
        .justify_center()
        .px(px(24.0))
        .pb(px(6.0))
        .child(
            wrapper.child(
                div()
                    .id("agent-model-effort-popover")
                    .occlude()
                    .w(px(300.0))
                    .p(px(10.0))
                    .rounded(px(10.0))
                    .bg(tokens.card_bg)
                    .border_1()
                    .border_color(tokens.border_card)
                    .shadow_md()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    // 搜索框 + 关闭
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Input::new(&view.model_search_input).small()),
                            )
                            .child(
                                div()
                                    .id("close-model-popover")
                                    .p(px(3.0))
                                    .rounded(px(4.0))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(tokens.hover_bg))
                                    .child(icon(ICON_CLOSE, 11.0, tokens.text_muted))
                                    .on_click(cx.listener(|this, _, _window, cx| {
                                        this.model_popover_open = false;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .when(show_next_hint, |el| {
                        el.child(
                            div()
                                .text_size(px(10.5))
                                .text_color(tokens.text_subtle)
                                .child(t("agentSession", "modelAppliesNext")),
                        )
                    })
                    // 模型列表
                    .child(
                        div()
                            .id("agent-model-list-scroll")
                            .max_h(px(184.0))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .when(state.available_models.is_empty(), |el| {
                                el.child(
                                    div()
                                        .px(px(6.0))
                                        .py(px(8.0))
                                        .text_size(typo.xs_size())
                                        .text_color(tokens.text_muted)
                                        .child(t("agentSession", "noModelsYet")),
                                )
                            })
                            .when(
                                !state.available_models.is_empty() && filtered_models.is_empty(),
                                |el| {
                                    el.child(
                                        div()
                                            .px(px(6.0))
                                            .py(px(8.0))
                                            .text_size(typo.xs_size())
                                            .text_color(tokens.text_muted)
                                            .child(t("agentSession", "noMatchingModels")),
                                    )
                                },
                            )
                            .children(filtered_models.into_iter().enumerate().map(|(midx, m)| {
                                let selected = current_model_id
                                    .as_deref()
                                    .is_some_and(|c| c.eq_ignore_ascii_case(&m.id));
                                let mid = m.id.clone();
                                let desc = m.description.clone();
                                div()
                                    .id(SharedString::from(format!("model-opt-{midx}")))
                                    .px(px(8.0))
                                    .py(px(5.0))
                                    .rounded(px(6.0))
                                    .when(selected, |row| row.bg(tokens.accent_subtle))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(tokens.hover_bg))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(6.0))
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
                                                    .text_color(if selected {
                                                        tokens.accent
                                                    } else {
                                                        tokens.text_strong
                                                    })
                                                    .child(m.label),
                                            )
                                            .when_some(
                                                desc.filter(|d| !d.is_empty()),
                                                |col, desc_text| {
                                                    col.child(
                                                        div()
                                                            .truncate()
                                                            .text_size(px(10.5))
                                                            .text_color(tokens.text_subtle)
                                                            .child(desc_text),
                                                    )
                                                },
                                            ),
                                    )
                                    .when(selected, |row| {
                                        row.child(icon(ICON_CHECK, 12.0, tokens.accent))
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.select_model(mid.clone(), cx);
                                        this.model_popover_open = false;
                                        // 选完焦点回输入框（orca `native-chat-picker-focus-return`）
                                        this.focus_composer(window, cx);
                                        cx.notify();
                                    }))
                            })),
                    )
                    // Effort 滑块段
                    .child(effort_section),
            ),
        )
        .into_any_element()
}

/// 权限模式自定义弹出卡（四项带图标与说明，`Auto` 使用琥珀警告色）。
fn render_mode_popover(
    state: &AgentThreadState,
    tokens: ChatTokens,
    typo: ChatTypography,
    cx: &mut Context<AgentSessionView>,
) -> AnyElement {
    let current = state.permission_mode;
    let mut wrapper = div().w_full().flex().justify_start();
    if let Some(w) = typo.max_width_px {
        wrapper = wrapper.max_w(px(w));
    }

    div()
        .w_full()
        .flex()
        .justify_center()
        .px(px(24.0))
        .pb(px(6.0))
        .child(
            wrapper.child(
                div()
                    .id("agent-mode-popover")
                    .occlude()
                    .w(px(292.0))
                    .p(px(8.0))
                    .rounded(px(10.0))
                    .bg(tokens.card_bg)
                    .border_1()
                    .border_color(tokens.border_card)
                    .shadow_md()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        div()
                            .px(px(6.0))
                            .py(px(2.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(typo.xxs_size())
                                    .text_color(tokens.text_muted)
                                    .child(t("agentSession", "permissionMode")),
                            )
                            .child(
                                div()
                                    .id("close-mode-popover")
                                    .p(px(2.0))
                                    .rounded(px(4.0))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(tokens.hover_bg))
                                    .child(icon(ICON_CLOSE, 10.5, tokens.text_muted))
                                    .on_click(cx.listener(|this, _, _window, cx| {
                                        this.mode_popover_open = false;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .children(PermissionMode::all().iter().map(|&mode| {
                        let selected = mode == current;
                        let is_auto = mode == PermissionMode::Auto;
                        let accent_c = if is_auto {
                            tokens.warning
                        } else {
                            tokens.accent
                        };
                        div()
                            .id(SharedString::from(format!("mode-opt-{mode:?}")))
                            .px(px(8.0))
                            .py(px(6.0))
                            .rounded(px(7.0))
                            .when(selected, |row| {
                                row.bg(if is_auto {
                                    ui::with_alpha(tokens.warning, 0.14)
                                } else {
                                    tokens.accent_subtle
                                })
                            })
                            .cursor_pointer()
                            .hover(move |s| s.bg(tokens.hover_bg))
                            .flex()
                            .items_start()
                            .gap(px(8.0))
                            .child(div().pt(px(2.0)).child(icon(
                                permission_mode_icon(mode),
                                13.0,
                                if selected || is_auto {
                                    accent_c
                                } else {
                                    tokens.text_muted
                                },
                            )))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(1.5))
                                    .child(
                                        div()
                                            .text_size(typo.xs_size())
                                            .text_color(if is_auto {
                                                tokens.warning
                                            } else if selected {
                                                tokens.text_strong
                                            } else {
                                                tokens.text_body
                                            })
                                            .child(permission_mode_label(mode)),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .text_color(tokens.text_subtle)
                                            .child(permission_mode_desc(mode)),
                                    ),
                            )
                            .when(selected, |row| {
                                row.child(div().pt(px(2.0)).child(icon(
                                    ICON_CHECK,
                                    12.0,
                                    accent_c,
                                )))
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.select_permission_mode(mode, cx);
                                this.mode_popover_open = false;
                                // 选完焦点回输入框（orca `native-chat-picker-focus-return`）
                                this.focus_composer(window, cx);
                                cx.notify();
                            }))
                    })),
            ),
        )
        .into_any_element()
}

/// 极窄面板（`< 420px`）溢出 `…` 控件菜单（图片附件 + 权限模式 + 上下文环详情）。
fn render_more_controls_popover(
    state: &AgentThreadState,
    current_mode: PermissionMode,
    tokens: ChatTokens,
    typo: ChatTypography,
    cx: &mut Context<AgentSessionView>,
) -> AnyElement {
    let context_summary = render_context_popover(state, tokens, typo, cx);
    div()
        .w_full()
        .flex()
        .justify_center()
        .px(px(24.0))
        .pb(px(6.0))
        .child(
            div()
                .id("agent-more-controls-popover")
                .occlude()
                .w(px(260.0))
                .p(px(8.0))
                .rounded(px(10.0))
                .bg(tokens.card_bg)
                .border_1()
                .border_color(tokens.border_card)
                .shadow_md()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .child(
                    div()
                        .id("more-attach-img")
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .cursor_pointer()
                        .hover(move |s| s.bg(tokens.hover_bg))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .text_size(typo.xs_size())
                        .text_color(tokens.text_body)
                        .child(icon(ICON_IMAGE, 13.0, tokens.text_muted))
                        .child(t("agentSession", "attachImage"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.more_controls_open = false;
                            this.pick_image_files(window, cx);
                        })),
                )
                .child(
                    div()
                        .id("more-switch-mode")
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .cursor_pointer()
                        .hover(move |s| s.bg(tokens.hover_bg))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .text_size(typo.xs_size())
                        .text_color(tokens.text_body)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(icon(
                                    permission_mode_icon(current_mode),
                                    13.0,
                                    tokens.text_muted,
                                ))
                                .child(t("agentSession", "permissionMode")),
                        )
                        .child(
                            div()
                                .text_size(typo.xxs_size())
                                .text_color(tokens.text_muted)
                                .child(permission_mode_label(current_mode)),
                        )
                        .on_click(cx.listener(|this, _, _window, cx| {
                            this.more_controls_open = false;
                            this.mode_popover_open = true;
                            cx.notify();
                        })),
                )
                .children(context_summary),
        )
        .into_any_element()
}

pub(super) fn permission_mode_label(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Manual => t("agentSession", "modeManual"),
        PermissionMode::AcceptEdits => t("agentSession", "modeAcceptEdits"),
        PermissionMode::Plan => t("agentSession", "modePlan"),
        PermissionMode::Auto => t("agentSession", "modeAuto"),
    }
}

fn permission_mode_desc(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Manual => t("agentSession", "modeManualDesc"),
        PermissionMode::AcceptEdits => t("agentSession", "modeAcceptEditsDesc"),
        PermissionMode::Plan => t("agentSession", "modePlanDesc"),
        PermissionMode::Auto => t("agentSession", "modeAutoDesc"),
    }
}

fn permission_mode_icon(mode: PermissionMode) -> &'static [mt_ui::icons::Shape] {
    match mode {
        PermissionMode::Manual => ICON_SHIELD,
        PermissionMode::AcceptEdits => ICON_EDIT,
        PermissionMode::Plan => ICON_PLAN,
        PermissionMode::Auto => ICON_MCP,
    }
}
