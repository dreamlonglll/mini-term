//! 16px 上下文窗口用量圆环 + 悬停 150ms 延迟详情浮卡（§5.6 + D7）。
//!
//! - 圆环以 GPUI `canvas` 矢量路径自绘（底环 + 从 12 点钟方向顺时针推进的进度弧）；
//! - 颜色分级：`>= 90%` 红（`tokens.error`）、`>= 75%` 琥珀（`tokens.warning`）、其余主题强调色；
//! - 悬停 150ms 延迟打开浮卡（避免鼠标划过误闪），展示 `used / window`、百分比、进度条及
//!   input / output / cache_read / cost 分项。

use gpui::{
    AnyElement, App, Bounds, Context, Hsla, InteractiveElement, IntoElement, MouseButton,
    ParentElement, PathBuilder, Pixels, StatefulInteractiveElement, Styled, Window, canvas, div,
    point, prelude::FluentBuilder as _, px,
};
use mt_app_core::agent_session::{
    AgentThreadState, format_compact_tokens, infer_model_context_window,
};

use crate::i18n::{t, tr};
use crate::ui;

use super::AgentSessionView;
use super::theme::{ChatTokens, ChatTypography};

/// 解析当前会话可用于上下文环显示的 `(used_tokens, window_tokens, ratio)`。
pub(super) struct ContextRingMetrics {
    pub used: u64,
    pub window: u64,
    pub ratio: f32,
}

pub(super) fn resolve_context_metrics(state: &AgentThreadState) -> Option<ContextRingMetrics> {
    let usage = &state.usage;
    let window = usage
        .context_window_tokens
        .filter(|&w| w > 0)
        .or_else(|| infer_model_context_window(state.model.as_deref()))?;
    let used = usage
        .context_used_tokens
        .unwrap_or_else(|| usage.input_tokens.saturating_add(usage.cache_read_tokens));
    // 完全无用量记录时不强制渲染空环占位，或当已开始产生用量时显示
    if used == 0 && usage.output_tokens == 0 && usage.context_window_tokens.is_none() {
        return None;
    }
    let ratio = (used as f64 / window as f64).clamp(0.0, 1.0) as f32;
    Some(ContextRingMetrics { used, window, ratio })
}

/// 按占用比例返回语义色：`>= 90%` 红、`>= 75%` 琥珀、其余强调色。
pub(super) fn ring_color_for_ratio(ratio: f32, tokens: ChatTokens) -> Hsla {
    if ratio >= 0.90 {
        tokens.error
    } else if ratio >= 0.75 {
        tokens.warning
    } else {
        tokens.accent
    }
}

/// 渲染 16px 上下文环触发按钮（供放入 Composer 控件行右侧）。
pub(super) fn render_context_ring_button(
    state: &AgentThreadState,
    tokens: ChatTokens,
    cx: &mut Context<AgentSessionView>,
) -> Option<AnyElement> {
    let metrics = resolve_context_metrics(state)?;
    let ring_color = ring_color_for_ratio(metrics.ratio, tokens);
    let track_color = tokens.border_card;
    let ratio = metrics.ratio;

    Some(
        div()
            .id("agent-context-ring-btn")
            .w(px(26.0))
            .h(px(26.0))
            .rounded(px(7.0))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(move |s| s.bg(tokens.hover_bg))
            .on_hover(cx.listener(|this, hovered: &bool, _window, cx| {
                this.on_context_ring_hover(*hovered, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _window, cx| {
                    cx.stop_propagation();
                    this.toggle_context_popover(cx);
                }),
            )
            .child(render_ring_canvas(ratio, track_color, ring_color))
            .into_any_element(),
    )
}

/// 16×16px 矢量进度圆环（底环 + 从 -90° 顺时针绘制的弧线）。
fn render_ring_canvas(ratio: f32, track_color: Hsla, active_color: Hsla) -> impl IntoElement {
    canvas(
        |_bounds: Bounds<Pixels>, _window: &mut Window, _cx: &mut App| (),
        move |bounds: Bounds<Pixels>, _state: (), window: &mut Window, _cx: &mut App| {
            let cx_f = bounds.origin.x.as_f32() + bounds.size.width.as_f32() * 0.5;
            let cy_f = bounds.origin.y.as_f32() + bounds.size.height.as_f32() * 0.5;
            let r = (bounds.size.width.as_f32().min(bounds.size.height.as_f32()) * 0.5 - 2.0)
                .max(2.0);
            let stroke_w = px(2.0);

            // 底环：360° 完整圆周
            if let Some(track) = build_arc_path(cx_f, cy_f, r, 1.0, stroke_w) {
                window.paint_path(track, track_color);
            }
            // 进度弧：至少给一点可见弧段（只要 used > 0）
            let draw_ratio = if ratio > 0.0 {
                ratio.max(0.03)
            } else {
                0.0
            };
            if draw_ratio > 0.0
                && let Some(arc) = build_arc_path(cx_f, cy_f, r, draw_ratio, stroke_w)
            {
                window.paint_path(arc, active_color);
            }
        },
    )
    .w(px(16.0))
    .h(px(16.0))
}

fn build_arc_path(
    cx: f32,
    cy: f32,
    radius: f32,
    ratio: f32,
    stroke_width: Pixels,
) -> Option<gpui::Path<Pixels>> {
    let clamped = ratio.clamp(0.0, 1.0);
    if clamped <= 0.0 {
        return None;
    }
    let steps = ((clamped * 48.0).ceil() as usize).max(4);
    let start_angle = -std::f32::consts::FRAC_PI_2;
    let sweep = std::f32::consts::TAU * clamped;

    let mut builder = PathBuilder::stroke(stroke_width);
    for i in 0..=steps {
        let angle = start_angle + sweep * (i as f32 / steps as f32);
        let x = cx + radius * angle.cos();
        let y = cy + radius * angle.sin();
        let pt = point(px(x), px(y));
        if i == 0 {
            builder.move_to(pt);
        } else {
            builder.line_to(pt);
        }
    }
    builder.build().ok()
}

/// 渲染悬停/点击展开的上下文用量详情浮卡（挂在 Composer 卡片右上方的相对定位容器内）。
pub(super) fn render_context_popover(
    state: &AgentThreadState,
    tokens: ChatTokens,
    typo: ChatTypography,
    cx: &mut Context<AgentSessionView>,
) -> Option<AnyElement> {
    let metrics = resolve_context_metrics(state)?;
    let usage = &state.usage;
    let ring_color = ring_color_for_ratio(metrics.ratio, tokens);
    let pct = (metrics.ratio * 100.0).round() as u32;
    let used_label = format_compact_tokens(metrics.used);
    let win_label = format_compact_tokens(metrics.window);
    let bar_w_pct = metrics.ratio.clamp(0.0, 1.0);

    Some(
        div()
            .id("agent-context-popover")
            .occlude()
            .w(px(236.0))
            // 窄面板 / 收进「…」弹层时不超出所在的列
            .max_w_full()
            .p(px(10.0))
            .rounded(px(10.0))
            .bg(tokens.card_bg)
            .border_1()
            .border_color(tokens.border_card)
            .shadow_md()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .on_hover(cx.listener(|this, hovered: &bool, _window, cx| {
                this.on_context_popover_hover(*hovered, cx);
            }))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            // 标题 + 百分比
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(typo.xs_size())
                            .text_color(tokens.text_strong)
                            .child(t("agentSession", "contextUsageTitle")),
                    )
                    .child(
                        ui::mono(div())
                            .text_size(typo.xs_size())
                            .text_color(ring_color)
                            .child(format!("{pct}%")),
                    ),
            )
            // 进度条
            .child(
                div()
                    .w_full()
                    .h(px(4.0))
                    .rounded_full()
                    .bg(tokens.border_soft)
                    .overflow_hidden()
                    .child(
                        div()
                            .h_full()
                            .w(gpui::relative(bar_w_pct))
                            .rounded_full()
                            .bg(ring_color),
                    ),
            )
            // used / window
            .child(
                ui::mono(div())
                    .text_size(typo.xxs_size())
                    .text_color(tokens.text_muted)
                    .child(tr!(
                        "agentSession",
                        "contextUsedOf",
                        used = used_label,
                        window = win_label
                    )),
            )
            // 分项表
            .child(
                div()
                    .pt(px(4.0))
                    .border_t_1()
                    .border_color(tokens.border_soft)
                    .flex()
                    .flex_col()
                    .gap(px(3.5))
                    .child(metric_row(
                        t("agentSession", "contextInputLabel"),
                        format_compact_tokens(usage.input_tokens),
                        tokens,
                        typo,
                    ))
                    .child(metric_row(
                        t("agentSession", "contextOutputLabel"),
                        format_compact_tokens(usage.output_tokens),
                        tokens,
                        typo,
                    ))
                    .when(usage.cache_read_tokens > 0, |el| {
                        el.child(metric_row(
                            t("agentSession", "contextCacheLabel"),
                            format_compact_tokens(usage.cache_read_tokens),
                            tokens,
                            typo,
                        ))
                    })
                    .when(usage.total_cost_usd > 0.0, |el| {
                        el.child(metric_row(
                            t("agentSession", "contextCostLabel"),
                            format!("${:.4}", usage.total_cost_usd),
                            tokens,
                            typo,
                        ))
                    }),
            )
            .into_any_element(),
    )
}

fn metric_row(
    label: &str,
    value: String,
    tokens: ChatTokens,
    typo: ChatTypography,
) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .text_size(typo.xxs_size())
        .child(div().text_color(tokens.text_muted).child(label.to_string()))
        .child(ui::mono(div()).text_color(tokens.text_body).child(value))
}
