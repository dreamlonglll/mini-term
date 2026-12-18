//! 上下文窗口用量圆环 + 详情浮卡（对齐 stablyai/orca `NativeChatContextUsageRing`）。
//!
//! - 触发钮 28×28px，内绘 16×16px 矢量圆环（`stroke = 2px`、从 12 点钟方向顺时针推进）；
//! - 颜色仅两档：默认中性弱色（`tokens.text_muted`），`percentage >= 90` 变红（`tokens.error`），
//!   底环使用当前色的 25% 不透明度；无琥珀档、无主题强调色；
//! - 交互：悬停 150ms 打开 / 移出 100ms 关闭，点击只打开不切换（且不抢输入框焦点），
//!   右键直接关闭，Esc 关闭并取消挂起的悬停打开；
//! - 详情浮卡 288px（`p = 16px`）：标题 + `{used}/{window} · {pct}%`（超限时如实显示 `>100%`，
//!   进度条/圆环钳位在 100%）+ 6px 进度条 + 按 token 降序的计入分类百分比行 + 独立按需加载分区
//!   （`deferred`）+ 估算来源提示。

use gpui::{
    AnyElement, App, Bounds, Context, Hsla, InteractiveElement, IntoElement, MouseButton,
    ParentElement, PathBuilder, Pixels, StatefulInteractiveElement, Styled, Window, canvas, div,
    point, prelude::FluentBuilder as _, px,
};
use mt_app_core::agent_session::{
    AgentThreadState, ContextUsageRow, ContextUsageSummary, format_context_token_count,
};

use crate::i18n::t;
use crate::ui;
use mt_ui::wave::WaveExt as _;

use super::AgentSessionView;
use super::theme::{ChatTokens, ChatTypography};

/// 按是否达到临界线（`>= 90%`）返回圆环与百分比文本颜色（临界红；常规色跟随主题包设置）。
pub(super) fn ring_color(critical: bool, tokens: ChatTokens) -> Hsla {
    if critical {
        tokens.error
    } else {
        tokens.ring_accent
    }
}

/// 进度条填充色：临界红，themed 模式取进度强调色，其余前景色。
pub(super) fn progress_bar_color(critical: bool, tokens: ChatTokens) -> Hsla {
    if critical {
        tokens.error
    } else if tokens.themed_accent {
        tokens.progress_fill
    } else {
        tokens.text_strong
    }
}

/// 渲染 28px 上下文环触发按钮（供放入 Composer 控件行右侧）；缺窗口或未知态时隐藏。
/// `probe` 是详情浮卡开合动画记按钮位置的探针（`popover_motion`），铺在按钮里。
pub(super) fn render_context_ring_button(
    state: &AgentThreadState,
    probe: impl IntoElement,
    tokens: ChatTokens,
    cx: &mut Context<AgentSessionView>,
) -> Option<AnyElement> {
    let summary = state.usage.context_usage_summary()?;
    let active_color = ring_color(summary.critical, tokens);
    let track_color = active_color.opacity(0.25);
    let has_usage = summary.filled_ratio > 0.0 || summary.used_tokens.is_some_and(|u| u > 0);
    let ratio = summary.filled_ratio;

    Some(
        div()
            .id("agent-context-ring-btn")
            .debug_selector(|| "agent-context-ring-btn".into())
            .relative()
            .size(px(28.0))
            .flex_none()
            .rounded(px(6.0))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(move |s| s.bg(tokens.hover_bg))
            .wave_rounded(px(6.0))
            .on_hover(cx.listener(|this, hovered: &bool, _window, cx| {
                this.on_context_ring_hover(*hovered, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _window, cx| {
                    // 点击只打开不切换（避免鼠标刚悬停 150ms 展开又被随手点关），且不抢输入框焦点
                    cx.stop_propagation();
                    this.open_context_popover(cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _window, cx| {
                    this.close_context_popover(cx);
                }),
            )
            .child(render_ring_canvas(
                ratio,
                has_usage,
                track_color,
                active_color,
            ))
            .child(probe)
            .into_any_element(),
    )
}

/// 16×16px 矢量进度圆环（底环 + 从 -90° 顺时针绘制的弧线，`stroke = 2px`）。
fn render_ring_canvas(
    ratio: f32,
    has_usage: bool,
    track_color: Hsla,
    active_color: Hsla,
) -> impl IntoElement {
    canvas(
        |_bounds: Bounds<Pixels>, _window: &mut Window, _cx: &mut App| (),
        move |bounds: Bounds<Pixels>, _state: (), window: &mut Window, _cx: &mut App| {
            let cx_f = bounds.origin.x.as_f32() + bounds.size.width.as_f32() * 0.5;
            let cy_f = bounds.origin.y.as_f32() + bounds.size.height.as_f32() * 0.5;
            let stroke_w = px(2.0);
            let r =
                (bounds.size.width.as_f32().min(bounds.size.height.as_f32()) * 0.5 - 1.0).max(2.0);

            // 底环：360° 完整圆周
            if let Some(track) = build_arc_path(cx_f, cy_f, r, 1.0, stroke_w) {
                window.paint_path(track, track_color);
            }
            // 进度弧：只要已有用量就给一点可见弧段
            let draw_ratio = if has_usage { ratio.max(0.03) } else { 0.0 };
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
) -> Option<gpui::Path> {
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

/// 渲染独立悬停/点击展开的上下文用量详情浮卡（288px，挂在 Composer 右上方）。
pub(super) fn render_context_popover(
    state: &AgentThreadState,
    tokens: ChatTokens,
    typo: ChatTypography,
    cx: &mut Context<AgentSessionView>,
) -> Option<AnyElement> {
    let summary = state.usage.context_usage_summary()?;

    Some(
        div()
            .id("agent-context-popover")
            .debug_selector(|| "agent-context-popover".into())
            .occlude()
            .w(px(288.0))
            .max_w_full()
            .p(px(16.0))
            // 圆角 10 / 底色 / 边框色 / 阴影由开合动画按插值矩形画（`popover_motion`），这里只留边框宽
            .border_1()
            .on_hover(cx.listener(|this, hovered: &bool, _window, cx| {
                this.on_context_popover_hover(*hovered, cx);
            }))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .child(render_context_summary_body(&summary, tokens, typo))
            .into_any_element(),
    )
}

/// 窄面板收进「…」更多控件弹层时的嵌入式上下文详情（无重复外框与阴影）。
pub(super) fn render_context_embedded(
    state: &AgentThreadState,
    tokens: ChatTokens,
    typo: ChatTypography,
) -> Option<AnyElement> {
    let summary = state.usage.context_usage_summary()?;
    Some(
        div()
            .id("agent-context-embedded")
            .w_full()
            .overflow_hidden()
            .mt(px(4.0))
            .pt(px(10.0))
            .px(px(10.0))
            .pb(px(8.0))
            .border_t_1()
            .border_color(tokens.border_soft)
            .child(render_context_summary_body(&summary, tokens, typo))
            .into_any_element(),
    )
}

/// 浮卡与窄面板「…」共用的正文：标题与读数、6px 进度条、分类明细、按需加载分区、估算提示。
fn render_context_summary_body(
    summary: &ContextUsageSummary,
    tokens: ChatTokens,
    typo: ChatTypography,
) -> gpui::Div {
    let pct_color = ring_color(summary.critical, tokens);
    let bar_color = progress_bar_color(summary.critical, tokens);
    let pct_label = format!("{}%", summary.percentage);

    let readout = match (summary.used_tokens, summary.window_tokens) {
        (Some(used), Some(window)) => ui::mono(div())
            .flex_none()
            .flex()
            .items_baseline()
            .gap(px(4.0))
            .text_size(typo.xs_size())
            .child(div().text_color(tokens.text_muted).child(format!(
                "{}/{}",
                format_context_token_count(used),
                format_context_token_count(window)
            )))
            .child(div().text_color(tokens.text_hint).child("·"))
            .child(div().text_color(pct_color).child(pct_label)),
        _ => ui::mono(div())
            .flex_none()
            .text_size(typo.xs_size())
            .text_color(pct_color)
            .child(pct_label),
    };

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(12.0))
        // 标题行 + 6px 进度条（窄面板收进「…」时允许标题与读数优雅折行，避免右缘裁切）
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_baseline()
                        .justify_between()
                        .gap_x(px(8.0))
                        .gap_y(px(2.0))
                        .child(
                            div()
                                .text_size(typo.xs_size())
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(tokens.text_strong)
                                .child(t("agentSession", "contextUsageTitle")),
                        )
                        .child(readout),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(6.0))
                        .rounded_full()
                        .bg(tokens.border_soft)
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(gpui::relative(summary.filled_ratio))
                                .rounded_full()
                                .bg(bar_color),
                        ),
                ),
        )
        // 计入总量的分类明细（按 tokens 降序，百分比保留 1 位小数）
        .when(!summary.counted_rows.is_empty(), |el| {
            el.child(div().flex().flex_col().gap(px(6.0)).children(
                summary.counted_rows.iter().map(|row| {
                    category_row(row, row.format_percentage(), tokens.text_body, tokens, typo)
                }),
            ))
        })
        // 按需加载（deferred）独立分区：展示紧凑 token 数，不计入已用总量
        .when(!summary.deferred_rows.is_empty(), |el| {
            el.child(
                div()
                    .pt(px(10.0))
                    .border_t_1()
                    .border_color(tokens.border_soft)
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(typo.xxs_size())
                            .text_color(tokens.text_subtle)
                            .child(t("agentSession", "contextDeferredNote")),
                    )
                    .children(summary.deferred_rows.iter().map(|row| {
                        category_row(
                            row,
                            format_context_token_count(row.tokens),
                            tokens.text_muted,
                            tokens,
                            typo,
                        )
                    })),
            )
        })
        // 估算来源说明
        .when(summary.estimated, |el| {
            el.child(
                div()
                    .text_size(typo.xxs_size())
                    .text_color(tokens.text_subtle)
                    .child(t("agentSession", "contextEstimatedNote")),
            )
        })
}

fn category_row(
    row: &ContextUsageRow,
    value: String,
    name_color: Hsla,
    tokens: ChatTokens,
    typo: ChatTypography,
) -> gpui::Div {
    div()
        .w_full()
        .flex()
        .items_baseline()
        .justify_between()
        .gap(px(12.0))
        .text_size(typo.xs_size())
        .child(
            div()
                .min_w_0()
                .flex_1()
                .truncate()
                .text_color(name_color)
                .child(row.name.clone()),
        )
        .child(
            ui::mono(div())
                .flex_none()
                .text_color(tokens.text_muted)
                .child(value),
        )
}
