//! 输入框下方的订阅额度状态条（Claude 5h / 7d / 7d Fable、Codex 5h / 7d / 30d、AGY 5h / 7d）。
//!
//! 仅在驱动已回报有效订阅额度时渲染；无数据时返回 `None` 不占任何布局高度。
//! 视觉保持克制：小号等宽百分比 + 4px 细进度条 + 重置时间，悬停展示完整明细；
//! 不加底框（背景图开着也一样），直接平铺在输入框下方。
//!
//! 与左侧分支芯片共享同一行底栏，**始终保持单行不换行**：
//! - 同周期的模型专属子桶（如 `7d Fable`）合并进对应主窗口（`7d`）内紧凑展示
//!   （`7d ━━━━ 已用 65% · Fable 5% · 21:00`），悬停 tooltip 仍逐行展示全部完整明细；
//! - 按实测文本宽度与真实剩余宽度逐档收紧（完整 `已用 XX% · HH:MM` → 紧凑 `XX% · HH:MM` →
//!   省略重置时间 → 纯文字 → 极窄时保留核心窗口并附 `+N` 尾标），避免长窗口列表或长分支名
//!   把底栏撑成两行。

use chrono::{DateTime, Local};
use gpui::{
    AnyElement, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement, SharedString,
    Styled, Window, div, prelude::FluentBuilder as _, px, relative,
};
use mt_app_core::agent_session::{
    AgentThreadState, QuotaGroup, QuotaResetCountdown, QuotaTone, QuotaWindow, QuotaWindowStatus,
    SubscriptionQuota, compute_reset_countdown, format_quota_reset_clock,
};
use mt_ui::tooltip::TooltipExt as _;

use crate::i18n::{t, tr};
use crate::ui;

use super::composer::{measure_mono_text, measure_text};
use super::theme::{ChatTokens, ChatTypography};

/// 底栏（`agent-composer-footer`）左右外留白。
pub(super) const FOOTER_PAD_X_PX: f32 = 6.0;
/// 底栏左侧工作目录芯片与右侧订阅额度条之间的水平间距。
pub(super) const FOOTER_GAP_PX: f32 = 10.0;
/// 订阅额度条右侧补齐到输入卡内边距的留白（`6 + 4 = 10px`）。
const QUOTA_RIGHT_PAD_PX: f32 = 4.0;
/// 窗口列表与多分组标签之间的水平间距。
const QUOTA_GROUP_GAP_PX: f32 = 12.0;
/// 亚像素与缩放取整安全缓冲，防止实测宽度贴边时被裁剪。
const QUOTA_SLACK_PX: f32 = 4.0;
/// 允许长工作目录芯片让渡空间时，为工作目录芯片保底的最大比例与像素区间。
const WORKSPACE_FLOOR_RATIO: f32 = 0.36;
const WORKSPACE_FLOOR_MIN_PX: f32 = 110.0;
const WORKSPACE_FLOOR_MAX_PX: f32 = 240.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QuotaBarDensity {
    /// 全量：窗口名 + 40px 进度条 +「已用 XX%」+ 重置时间。
    Full,
    /// 紧凑百分比：省略重复的「已用 / used」，保留进度条与重置时间。
    CompactPct,
    /// 省去行内重置时间（悬停 tooltip 仍展示完整重置与倒计时），保留进度条与百分比。
    NoReset,
    /// 窄分屏：省略进度条，只留窗口名 + 着色百分比。
    TextOnly,
}

impl QuotaBarDensity {
    const fn verbose_used(self) -> bool {
        matches!(self, Self::Full)
    }

    const fn show_reset(self) -> bool {
        matches!(self, Self::Full | Self::CompactPct)
    }

    const fn bar_width_px(self) -> f32 {
        match self {
            Self::Full => 40.0,
            Self::CompactPct => 36.0,
            Self::NoReset => 32.0,
            Self::TextOnly => 0.0,
        }
    }

    const fn item_gap_px(self) -> f32 {
        match self {
            Self::Full => 5.0,
            Self::CompactPct | Self::NoReset => 4.0,
            Self::TextOnly => 3.0,
        }
    }

    const fn window_gap_px(self) -> f32 {
        match self {
            Self::Full => 14.0,
            Self::CompactPct | Self::NoReset => 10.0,
            Self::TextOnly => 8.0,
        }
    }
}

/// 合并同周期子模型桶后的单段展示窗口（例如 `7d` 吸收 `7d Fable` / `7d Sonnet`）。
struct DisplayQuotaWindow<'a> {
    primary: &'a QuotaWindow,
    subs: Vec<(&'a str, &'a QuotaWindow)>,
}

/// 将同周期的模型专属子桶（标签形如 `"{parent} {suffix}"`，如 `"7d Fable"`）归并到对应的
/// 主周期窗口（如 `"7d"`）里同行展示；若列表中尚无对应主窗口，则保持独立展示不丢数据。
fn group_display_windows(windows: &[QuotaWindow]) -> Vec<DisplayQuotaWindow<'_>> {
    let mut primary_pos: Vec<(usize, &QuotaWindow)> = Vec::new();
    let mut out: Vec<DisplayQuotaWindow<'_>> = Vec::new();
    // 第一遍先收集可作为父窗口的基础窗口（不含空格的短标签，如 `5h` / `7d` / `30d`）
    // 同时记住它们在原始列表中的索引，避免后端乱序推送导致漏并。
    let mut attached = vec![false; windows.len()];
    let mut parent_indices: Vec<(usize, usize)> = Vec::new(); // (src_idx, out_idx)

    for (idx, win) in windows.iter().enumerate() {
        if !win.label.contains(' ') {
            let out_idx = out.len();
            out.push(DisplayQuotaWindow {
                primary: win,
                subs: Vec::new(),
            });
            primary_pos.push((out_idx, win));
            parent_indices.push((idx, out_idx));
            attached[idx] = true;
        }
    }

    // 第二遍把 `"7d Fable"` 之类子窗口挂到对应父窗口；找不到父窗口的按原序保留为独立窗口。
    let mut orphans: Vec<(usize, &QuotaWindow)> = Vec::new();
    for (idx, win) in windows.iter().enumerate() {
        if attached[idx] {
            continue;
        }
        if let Some((prefix, suffix)) = win.label.split_once(' ')
            && let suffix = suffix.trim()
            && !suffix.is_empty()
            && let Some(&(out_idx, _)) = primary_pos.iter().find(|(_, p)| {
                p.label == prefix
                    && match (p.duration_mins, win.duration_mins) {
                        (Some(a), Some(b)) => a == b,
                        _ => true,
                    }
            })
        {
            out[out_idx].subs.push((suffix, win));
            attached[idx] = true;
        } else {
            orphans.push((idx, win));
        }
    }

    if orphans.is_empty() {
        return out;
    }

    // 存在未能归并的独立带空格窗口时，按原始出现顺序合回列表
    let mut keyed: Vec<(usize, DisplayQuotaWindow<'_>)> = parent_indices
        .into_iter()
        .zip(out)
        .map(|((src_idx, _), item)| (src_idx, item))
        .collect();
    for (src_idx, win) in orphans {
        keyed.push((
            src_idx,
            DisplayQuotaWindow {
                primary: win,
                subs: Vec::new(),
            },
        ));
    }
    keyed.sort_by_key(|(src_idx, _)| *src_idx);
    keyed.into_iter().map(|(_, item)| item).collect()
}

const SUB_ITEM_GAP_PX: f32 = 3.0;

#[derive(Clone, Copy, Debug, PartialEq)]
struct QuotaWindowMetrics {
    label_w: f32,
    used_full_w: f32,
    used_compact_w: f32,
    subs_width_px: f32,
    sub_count: usize,
    reset_w: Option<f32>,
}

impl QuotaWindowMetrics {
    fn width(self, density: QuotaBarDensity, show_subs: bool) -> f32 {
        let gap = density.item_gap_px();
        let bar = density.bar_width_px();
        let used = if density.verbose_used() {
            self.used_full_w
        } else {
            self.used_compact_w
        };
        let mut w = self.label_w + gap + used;
        if bar > 0.0 {
            w += gap + bar;
        }
        if show_subs && self.sub_count > 0 {
            w += gap * (self.sub_count as f32) + self.subs_width_px;
        }
        if density.show_reset()
            && let Some(rw) = self.reset_w
        {
            w += gap + rw;
        }
        w
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct QuotaBarLayout {
    density: QuotaBarDensity,
    show_subs: bool,
    show_group_tag: bool,
    visible_windows: usize,
    show_overflow_badge: bool,
}

fn measure_quota_layout_width(
    windows: &[QuotaWindowMetrics],
    visible: usize,
    density: QuotaBarDensity,
    show_subs: bool,
    group_tag_w: Option<f32>,
    overflow_badge_w: Option<f32>,
) -> f32 {
    let count = visible.min(windows.len());
    if count == 0 {
        return 0.0;
    }
    let window_gap = density.window_gap_px();
    let mut total: f32 = windows[..count]
        .iter()
        .map(|m| m.width(density, show_subs))
        .sum();
    total += window_gap * (count.saturating_sub(1) as f32);
    if let Some(badge_w) = overflow_badge_w {
        total += window_gap + badge_w;
    }
    if let Some(tag_w) = group_tag_w {
        total += QUOTA_GROUP_GAP_PX + tag_w;
    }
    total + QUOTA_SLACK_PX
}

/// 按输入卡宽度、左侧分支芯片自然宽与各窗口实测宽，选出单行不换行的最舒展档位。
///
/// 策略：
/// 1. 优先保证分支芯片完整不截断：在其真实剩余空间内能放下 `Full`（含 / 不含分组标签）
///    或 `CompactPct`（保留进度条、子模型桶与重置时间）就直接采用；
/// 2. 放不下（超长分支名或窄分屏）时，把分支芯片保底收敛到 `ws_floor`，在剩余预算内
///    依次尝试 `CompactPct` → `NoReset` → `TextOnly`（含子桶 → 省子桶）→ 裁剪尾窗并附 `+N`
///    尾标；绝不为了保留「已用」两字或分组标签去截断分支芯片，且多出的空间自动归还给分支芯片。
fn choose_quota_bar_layout(
    windows: &[QuotaWindowMetrics],
    group_tag_w: Option<f32>,
    overflow_badge_w: f32,
    card_width_px: f32,
    workspace_natural_w: Option<f32>,
) -> QuotaBarLayout {
    let total = windows.len();
    debug_assert!(total > 0);
    let footer_inner_w = (card_width_px - FOOTER_PAD_X_PX * 2.0).max(0.0);

    let try_full_tiers = |budget: f32| -> Option<QuotaBarLayout> {
        if let Some(tag_w) = group_tag_w
            && measure_quota_layout_width(
                windows,
                total,
                QuotaBarDensity::Full,
                true,
                Some(tag_w),
                None,
            ) <= budget
        {
            return Some(QuotaBarLayout {
                density: QuotaBarDensity::Full,
                show_subs: true,
                show_group_tag: true,
                visible_windows: total,
                show_overflow_badge: false,
            });
        }
        if measure_quota_layout_width(windows, total, QuotaBarDensity::Full, true, None, None)
            <= budget
        {
            return Some(QuotaBarLayout {
                density: QuotaBarDensity::Full,
                show_subs: true,
                show_group_tag: false,
                visible_windows: total,
                show_overflow_badge: false,
            });
        }
        if measure_quota_layout_width(
            windows,
            total,
            QuotaBarDensity::CompactPct,
            true,
            None,
            None,
        ) <= budget
        {
            return Some(QuotaBarLayout {
                density: QuotaBarDensity::CompactPct,
                show_subs: true,
                show_group_tag: false,
                visible_windows: total,
                show_overflow_badge: false,
            });
        }
        None
    };

    let try_compact_tiers = |budget: f32| -> QuotaBarLayout {
        for (density, show_subs) in [
            (QuotaBarDensity::CompactPct, true),
            (QuotaBarDensity::NoReset, true),
            (QuotaBarDensity::TextOnly, true),
            (QuotaBarDensity::TextOnly, false),
        ] {
            if measure_quota_layout_width(windows, total, density, show_subs, None, None) <= budget
            {
                return QuotaBarLayout {
                    density,
                    show_subs,
                    show_group_tag: false,
                    visible_windows: total,
                    show_overflow_badge: false,
                };
            }
        }
        // 极窄视口：按短周期优先保留前 k 个主窗口并附 `+N` 尾标
        if total > 1 {
            for visible in (1..total).rev() {
                if measure_quota_layout_width(
                    windows,
                    visible,
                    QuotaBarDensity::TextOnly,
                    false,
                    None,
                    Some(overflow_badge_w),
                ) <= budget
                {
                    return QuotaBarLayout {
                        density: QuotaBarDensity::TextOnly,
                        show_subs: false,
                        show_group_tag: false,
                        visible_windows: visible,
                        show_overflow_badge: true,
                    };
                }
            }
        }
        QuotaBarLayout {
            density: QuotaBarDensity::TextOnly,
            show_subs: false,
            show_group_tag: false,
            visible_windows: 1,
            show_overflow_badge: false,
        }
    };

    match workspace_natural_w {
        None => {
            let budget = (footer_inner_w - QUOTA_RIGHT_PAD_PX).max(0.0);
            try_full_tiers(budget).unwrap_or_else(|| try_compact_tiers(budget))
        }
        Some(ws_w) => {
            // 1. 不截断工作目录芯片时能完整展示进度条 + 重置时间则直接命中
            let unclipped_budget =
                (footer_inner_w - ws_w - FOOTER_GAP_PX - QUOTA_RIGHT_PAD_PX).max(0.0);
            if let Some(layout) = try_full_tiers(unclipped_budget) {
                return layout;
            }
            // 2. 允许超长工作目录/分支适度截断，同时保底可读宽度
            let ws_cap = (footer_inner_w * WORKSPACE_FLOOR_RATIO)
                .clamp(WORKSPACE_FLOOR_MIN_PX, WORKSPACE_FLOOR_MAX_PX);
            let ws_floor = ws_w.min(ws_cap);
            let shared_budget =
                (footer_inner_w - ws_floor - FOOTER_GAP_PX - QUOTA_RIGHT_PAD_PX).max(0.0);
            try_compact_tiers(shared_budget)
        }
    }
}

fn tone_colors(tone: QuotaTone, tokens: ChatTokens) -> (Hsla, Hsla) {
    match tone {
        QuotaTone::Critical => (tokens.error, tokens.error),
        QuotaTone::Warning => (tokens.warning, tokens.warning),
        QuotaTone::Normal => (tokens.progress_fill, tokens.text_muted),
    }
}

fn format_countdown_localized(cd: QuotaResetCountdown) -> String {
    if cd.days > 0 && cd.hours > 0 {
        tr!(
            "agentSession",
            "quotaDurationDaysHours",
            days = cd.days,
            hours = cd.hours
        )
    } else if cd.days > 0 {
        tr!("agentSession", "quotaDurationDays", days = cd.days)
    } else if cd.hours > 0 && cd.minutes > 0 {
        tr!(
            "agentSession",
            "quotaDurationHoursMins",
            hours = cd.hours,
            mins = cd.minutes
        )
    } else if cd.hours > 0 {
        tr!("agentSession", "quotaDurationHours", hours = cd.hours)
    } else {
        tr!(
            "agentSession",
            "quotaDurationMins",
            mins = cd.minutes.max(1)
        )
    }
}

fn format_window_tooltip_line(win: &QuotaWindow, now: DateTime<Local>) -> String {
    let mut line = tr!(
        "agentSession",
        "quotaTooltipRow",
        window = win.label.as_str(),
        used = win.used_percent_rounded(),
        remaining = win.remaining_percent_rounded()
    );
    if let Some(ts) = win.resets_at_secs
        && let Some(clock) = format_quota_reset_clock(ts, now)
    {
        let reset_part = match compute_reset_countdown(ts, now.timestamp()) {
            Some(cd) => tr!(
                "agentSession",
                "quotaResetsIn",
                time = clock,
                countdown = format_countdown_localized(cd)
            ),
            None => tr!("agentSession", "quotaResetsAt", time = clock),
        };
        line.push_str(" · ");
        line.push_str(&reset_part);
    }
    if win.status == QuotaWindowStatus::Exhausted {
        line.push_str(" · ");
        line.push_str(t("agentSession", "quotaLimitReached"));
    }
    line
}

pub(super) fn build_quota_tooltip(
    quota: &SubscriptionQuota,
    active_group: &QuotaGroup,
    now: DateTime<Local>,
) -> String {
    let mut lines = Vec::new();
    let heading = quota
        .plan_label
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| t("agentSession", "quotaBarTitle"));
    lines.push(heading.to_string());

    let multi_group = quota
        .groups
        .iter()
        .filter(|g| !g.windows.is_empty())
        .count()
        > 1;
    // 当前模型命中的分组排在最前，其余分组紧随其后，便于悬停一眼扫全
    let mut ordered_groups: Vec<&QuotaGroup> = Vec::with_capacity(quota.groups.len());
    ordered_groups.push(active_group);
    for g in &quota.groups {
        if g.id != active_group.id && !g.windows.is_empty() {
            ordered_groups.push(g);
        }
    }

    for grp in ordered_groups {
        if multi_group && let Some(label) = grp.label.as_deref().filter(|s| !s.trim().is_empty()) {
            lines.push(format!("[{label}]"));
        }
        for win in &grp.windows {
            lines.push(format_window_tooltip_line(win, now));
        }
    }
    lines.join("\n")
}

/// 渲染输入框正下方的紧凑订阅额度条；无有效额度数据时返回 `None`。
pub(super) fn render_subscription_quota_bar(
    state: &AgentThreadState,
    card_width_px: f32,
    workspace_natural_w: Option<f32>,
    tokens: ChatTokens,
    typo: ChatTypography,
    window: &Window,
) -> Option<AnyElement> {
    let quota = state.subscription_quota.as_ref()?;
    let active_label = state.display_model_label();
    let group = quota.select_group(state.model.as_deref(), active_label.as_deref())?;
    if group.windows.is_empty() {
        return None;
    }

    let now = Local::now();
    let xxs = typo.xxs_size();
    let multi_group = quota
        .groups
        .iter()
        .filter(|g| !g.windows.is_empty())
        .count()
        > 1;
    let group_tag_text = multi_group
        .then(|| {
            group
                .label
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .flatten();
    let group_tag_w = group_tag_text
        .as_deref()
        .map(|label| measure_text(window, label, xxs));

    struct PreparedSubWindow {
        short_label: String,
        pct_text: String,
        pct_color: Hsla,
    }

    struct PreparedWindow {
        label: String,
        bar_color: Hsla,
        pct_color: Hsla,
        fill_ratio: f32,
        used_full: String,
        used_compact: String,
        subs: Vec<PreparedSubWindow>,
        reset_text: Option<String>,
        metrics: QuotaWindowMetrics,
    }

    let dot_w = measure_mono_text(window, "·", xxs, FontWeight::NORMAL);
    let grouped = group_display_windows(&group.windows);
    let prepared: Vec<PreparedWindow> = grouped
        .into_iter()
        .map(|entry| {
            let win = entry.primary;
            let (bar_color, pct_color) = tone_colors(win.tone(), tokens);
            let fill_ratio = if win.used_percent > 0.0 {
                win.used_ratio().max(0.04)
            } else {
                0.0
            };
            let pct = win.used_percent_rounded();
            let used_full = tr!("agentSession", "quotaUsedCompact", pct = pct);
            let used_compact = format!("{pct}%");
            let reset_text = win
                .resets_at_secs
                .and_then(|ts| format_quota_reset_clock(ts, now))
                .map(|clock| format!("· {clock}"));

            let mut subs_width_px = 0.0;
            let subs: Vec<PreparedSubWindow> = entry
                .subs
                .into_iter()
                .map(|(short_label, sub_win)| {
                    let (_, sub_pct_color) = tone_colors(sub_win.tone(), tokens);
                    let pct_text = format!("{}%", sub_win.used_percent_rounded());
                    subs_width_px += dot_w
                        + SUB_ITEM_GAP_PX
                        + measure_mono_text(window, short_label, xxs, FontWeight::NORMAL)
                        + SUB_ITEM_GAP_PX
                        + measure_mono_text(window, &pct_text, xxs, FontWeight::NORMAL);
                    PreparedSubWindow {
                        short_label: short_label.to_string(),
                        pct_text,
                        pct_color: sub_pct_color,
                    }
                })
                .collect();

            let metrics = QuotaWindowMetrics {
                label_w: measure_mono_text(window, &win.label, xxs, FontWeight::MEDIUM),
                used_full_w: measure_mono_text(window, &used_full, xxs, FontWeight::NORMAL),
                used_compact_w: measure_mono_text(window, &used_compact, xxs, FontWeight::NORMAL),
                subs_width_px,
                sub_count: subs.len(),
                reset_w: reset_text
                    .as_deref()
                    .map(|text| measure_mono_text(window, text, xxs, FontWeight::NORMAL)),
            };
            PreparedWindow {
                label: win.label.clone(),
                bar_color,
                pct_color,
                fill_ratio,
                used_full,
                used_compact,
                subs,
                reset_text,
                metrics,
            }
        })
        .collect();

    let metrics: Vec<QuotaWindowMetrics> = prepared.iter().map(|p| p.metrics).collect();
    let max_hidden_label = format!("+{}", prepared.len().saturating_sub(1).max(1));
    let overflow_badge_w = measure_mono_text(window, &max_hidden_label, xxs, FontWeight::NORMAL);
    let layout = choose_quota_bar_layout(
        &metrics,
        group_tag_w,
        overflow_badge_w,
        card_width_px,
        workspace_natural_w,
    );

    let tooltip: SharedString = build_quota_tooltip(quota, group, now).into();
    let track_bg = ui::with_alpha(tokens.text_strong, 0.11);
    let bar_w = layout.density.bar_width_px();
    let item_gap = layout.density.item_gap_px();
    let window_gap = layout.density.window_gap_px();
    let hidden_count = prepared.len().saturating_sub(layout.visible_windows);

    let items = prepared
        .into_iter()
        .take(layout.visible_windows)
        .enumerate()
        .map(|(idx, win)| {
            let used_text = if layout.density.verbose_used() {
                win.used_full
            } else {
                win.used_compact
            };
            let reset_text = layout
                .density
                .show_reset()
                .then_some(win.reset_text)
                .flatten();
            let sub_els = layout.show_subs.then(|| {
                win.subs
                    .into_iter()
                    .enumerate()
                    .map(move |(sub_idx, sub)| {
                        div()
                            .debug_selector(move || format!("agent-quota-sub-{idx}-{sub_idx}"))
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(SUB_ITEM_GAP_PX))
                            .child(
                                ui::mono(div())
                                    .whitespace_nowrap()
                                    .text_color(tokens.text_hint)
                                    .child("·"),
                            )
                            .child(
                                ui::mono(div())
                                    .whitespace_nowrap()
                                    .text_color(tokens.text_subtle)
                                    .child(sub.short_label),
                            )
                            .child(
                                ui::mono(div())
                                    .whitespace_nowrap()
                                    .text_color(sub.pct_color)
                                    .child(sub.pct_text),
                            )
                    })
                    .collect::<Vec<_>>()
            });

            div()
                .debug_selector(move || format!("agent-quota-window-{idx}"))
                .flex_none()
                .flex()
                .items_center()
                .gap(px(item_gap))
                .child(
                    ui::mono(div())
                        .whitespace_nowrap()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(tokens.text_subtle)
                        .child(win.label),
                )
                .when(bar_w > 0.0, |el| {
                    el.child(
                        div()
                            .flex_none()
                            .w(px(bar_w))
                            .h(px(4.0))
                            .rounded_full()
                            .bg(track_bg)
                            .overflow_hidden()
                            .when(win.fill_ratio > 0.0, |bar| {
                                bar.child(
                                    div()
                                        .h_full()
                                        .w(relative(win.fill_ratio))
                                        .rounded_full()
                                        .bg(win.bar_color),
                                )
                            }),
                    )
                })
                .child(
                    ui::mono(div())
                        .whitespace_nowrap()
                        .text_color(win.pct_color)
                        .child(used_text),
                )
                .when_some(sub_els, |el, subs| el.children(subs))
                .when_some(reset_text, |el, text| {
                    el.child(
                        ui::mono(div())
                            .whitespace_nowrap()
                            .text_color(tokens.text_hint)
                            .child(text),
                    )
                })
        });

    let overflow_badge = (layout.show_overflow_badge && hidden_count > 0).then(|| {
        ui::mono(div())
            .debug_selector(|| "agent-quota-overflow".into())
            .flex_none()
            .whitespace_nowrap()
            .text_color(tokens.text_hint)
            .child(format!("+{hidden_count}"))
    });
    let shown_group_tag = layout.show_group_tag.then_some(group_tag_text).flatten();

    let inner = div()
        .id("agent-subscription-quota-bar")
        .debug_selector(|| "agent-subscription-quota-bar".into())
        .when(workspace_natural_w.is_none(), |el| {
            el.flex_1().min_w(px(0.0)).w_full().justify_between()
        })
        .when(workspace_natural_w.is_some(), |el| {
            el.flex_none().max_w_full()
        })
        .flex()
        .items_center()
        .gap_x(px(QUOTA_GROUP_GAP_PX))
        .overflow_hidden()
        .text_size(xxs)
        // 不加底框：背景图开 / 关都直接平铺在输入框下方。外面那一行（`composer` 的 footer）已留
        // 6px 水平留白、左边还有工作目录芯片，这里只补右侧到卡片内边距对齐的 4px
        .pr(px(QUOTA_RIGHT_PAD_PX))
        .tip(tooltip)
        .child(
            div()
                .flex()
                .items_center()
                .gap_x(px(window_gap))
                .children(items)
                .children(overflow_badge),
        )
        .when_some(shown_group_tag, |el, label| {
            el.child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .text_color(tokens.text_hint)
                    .child(label),
            )
        });

    Some(inner.into_any_element())
}

#[cfg(test)]
mod tests {
    use gpui::{AppContext as _, TestAppContext};
    use mt_app_core::agent_session::{
        AgentDriverKind, ApprovalDetail, DriverEvent, PendingInteraction, PermissionMode,
        QuotaGroup, QuotaWindow, QuotaWindowStatus, SubscriptionQuota, parse_agy_model_hints,
    };
    use mt_service::agent_session::CreateSessionRequest;

    use super::*;
    use crate::agent_session::AgentSessionView;
    use crate::store::AppStore;

    fn sample_claude_quota() -> SubscriptionQuota {
        SubscriptionQuota {
            plan_label: Some("Claude Max".into()),
            groups: vec![QuotaGroup {
                id: "default".into(),
                label: None,
                model_hints: vec![],
                windows: vec![
                    QuotaWindow {
                        id: "five_hour".into(),
                        label: "5h".into(),
                        used_percent: 84.0,
                        resets_at_secs: Some(chrono::Utc::now().timestamp() + 3600),
                        status: QuotaWindowStatus::Warning,
                        duration_mins: Some(300),
                    },
                    QuotaWindow {
                        id: "seven_day".into(),
                        label: "7d".into(),
                        used_percent: 23.0,
                        resets_at_secs: Some(chrono::Utc::now().timestamp() + 86400 * 2),
                        status: QuotaWindowStatus::Normal,
                        duration_mins: Some(10_080),
                    },
                ],
            }],
            updated_at_ms: 1000,
        }
    }

    #[gpui::test]
    fn 订阅额度条仅在有数据时显示在输入框正下方_交互卡顶替输入框时一并隐藏(
        cx: &mut TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);
        cx.update(crate::toast::init);
        cx.update(crate::menu::init);
        let store = cx.new(|cx| AppStore::git_test_store(mt_config::AppConfig::default(), cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));
        let mgr = store.read_with(cx, |s, _| s.agent_manager());
        let cwd = std::env::temp_dir();
        let created = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::ClaudeStream,
            cwd: cwd.clone(),
            worktree_branch: None,
            model: Some("opus".into()),
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });
        let (view, vcx) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
        });
        vcx.update(|_, cx| {
            view.update(cx, |v, _| {
                v.aux.workspace_probe = Some((
                    cwd.clone(),
                    Some(super::super::workspace_chip::WorkspaceProbe {
                        branch: Some("main".into()),
                    }),
                ));
            });
        });

        let draw = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|window, cx| {
                view.update(cx, |_, cx| cx.notify());
                let _ = window.draw(cx);
            });
        };

        // 1. 尚无订阅额度时不渲染额度条；分支芯片照样在输入卡下面，不画目录芯片
        draw(vcx);
        assert!(vcx.debug_bounds("agent-composer-card").is_some());
        assert!(vcx.debug_bounds("agent-subscription-quota-bar").is_none());
        assert!(vcx.debug_bounds("agent-workspace-chip").is_none());
        let branch = vcx
            .debug_bounds("agent-workspace-branch")
            .expect("没有额度时分支芯片也要显示");
        assert!(branch.top() >= vcx.debug_bounds("agent-composer-card").unwrap().bottom());

        // 2. 收到订阅额度后显示在输入框卡片的正下方
        mgr.apply_driver_events_batch(
            &created.id,
            vec![DriverEvent::SubscriptionQuotaUpdated(sample_claude_quota())],
        );
        draw(vcx);
        let card_bounds = vcx
            .debug_bounds("agent-composer-card")
            .expect("输入框卡片应存在");
        let bar_bounds = vcx
            .debug_bounds("agent-subscription-quota-bar")
            .expect("收到额度后应展示额度条");
        assert!(
            bar_bounds.top() >= card_bounds.bottom(),
            "额度条应在输入框下方：card_bottom={:?} bar_top={:?}",
            card_bounds.bottom(),
            bar_bounds.top()
        );
        assert!(vcx.debug_bounds("agent-quota-window-0").is_some());
        assert!(vcx.debug_bounds("agent-quota-window-1").is_some());
        // 分支芯片与额度同一行、在 `5h` 的左边
        let branch = vcx.debug_bounds("agent-workspace-branch").unwrap();
        let five_h = vcx.debug_bounds("agent-quota-window-0").unwrap();
        assert!(
            branch.right() <= five_h.left(),
            "分支芯片应在 5h 左边：branch={branch:?} 5h={five_h:?}"
        );
        assert!(
            branch.top() < five_h.bottom() && five_h.top() < branch.bottom(),
            "分支芯片与额度同一行：branch={branch:?} 5h={five_h:?}"
        );

        // 3. 出现待处理审批卡顶替输入框时，额度条随输入框一起隐藏
        mgr.apply_driver_events_batch(
            &created.id,
            vec![DriverEvent::InteractionRequested(
                PendingInteraction::ToolApproval {
                    request_id: "req-1".into(),
                    tool_use_id: Some("tu-1".into()),
                    tool_name: "Bash".into(),
                    title: "Allow Bash?".into(),
                    detail: ApprovalDetail::Command {
                        command: "echo hi".into(),
                        cwd: None,
                        reason: None,
                    },
                    suggestions: vec![],
                    decision_reason: None,
                    blocked_path: None,
                    available_decisions: vec![],
                },
            )],
        );
        draw(vcx);
        assert!(vcx.debug_bounds("agent-composer-card").is_none());
        assert!(vcx.debug_bounds("agent-subscription-quota-bar").is_none());
        assert!(vcx.debug_bounds("agent-workspace-branch").is_none());
    }

    #[test]
    fn group_display_windows_合并同周期子模型桶且保留无父窗口项() {
        let mk = |id: &str, label: &str, pct: f32, mins: Option<i64>| QuotaWindow {
            id: id.into(),
            label: label.into(),
            used_percent: pct,
            resets_at_secs: None,
            status: QuotaWindowStatus::Normal,
            duration_mins: mins,
        };

        // 1. 7d Fable / 7d Sonnet 并入 7d
        let wins = vec![
            mk("five_hour", "5h", 87.0, Some(300)),
            mk("seven_day", "7d", 65.0, Some(10_080)),
            mk("seven_day_overage_included", "7d Fable", 5.0, Some(10_080)),
            mk("seven_day_sonnet", "7d Sonnet", 12.0, Some(10_080)),
        ];
        let grouped = group_display_windows(&wins);
        assert_eq!(grouped.len(), 2);
        assert_eq!(grouped[0].primary.label, "5h");
        assert!(grouped[0].subs.is_empty());
        assert_eq!(grouped[1].primary.label, "7d");
        assert_eq!(
            grouped[1]
                .subs
                .iter()
                .map(|(s, w)| (*s, w.used_percent_rounded()))
                .collect::<Vec<_>>(),
            vec![("Fable", 5), ("Sonnet", 12)]
        );

        // 2. 子桶在父窗口之前也能正确归并
        let reversed = vec![
            mk("seven_day_overage_included", "7d Fable", 5.0, Some(10_080)),
            mk("seven_day", "7d", 65.0, Some(10_080)),
        ];
        let grouped = group_display_windows(&reversed);
        assert_eq!(grouped.len(), 1);
        assert_eq!(grouped[0].primary.label, "7d");
        assert_eq!(grouped[0].subs.len(), 1);
        assert_eq!(grouped[0].subs[0].0, "Fable");

        // 3. 稀疏推送只有 7d Fable、尚无 7d 时，保持独立展示不丢数据
        let orphan_only = vec![
            mk("five_hour", "5h", 40.0, Some(300)),
            mk("seven_day_overage_included", "7d Fable", 5.0, Some(10_080)),
        ];
        let grouped = group_display_windows(&orphan_only);
        assert_eq!(grouped.len(), 2);
        assert_eq!(grouped[1].primary.label, "7d Fable");
        assert!(grouped[1].subs.is_empty());
    }

    #[test]
    fn tooltip_多分组时当前模型组排首位并附完整重置信息() {
        let now = Local::now();
        let quota = SubscriptionQuota {
            plan_label: Some("Google AI Ultra".into()),
            groups: vec![
                QuotaGroup {
                    id: "gemini-models".into(),
                    label: Some("Gemini Models".into()),
                    model_hints: parse_agy_model_hints("Models within this group: Gemini 4 Neon"),
                    windows: vec![QuotaWindow {
                        id: "gemini-5h".into(),
                        label: "5h".into(),
                        used_percent: 15.0,
                        resets_at_secs: Some(now.timestamp() + 7200),
                        status: QuotaWindowStatus::Normal,
                        duration_mins: Some(300),
                    }],
                },
                QuotaGroup {
                    id: "claude-and-gpt-models".into(),
                    label: Some("Claude and GPT models".into()),
                    model_hints: parse_agy_model_hints("Models within this group: Claude Opus 5.5"),
                    windows: vec![QuotaWindow {
                        id: "3p-5h".into(),
                        label: "5h".into(),
                        used_percent: 5.0,
                        resets_at_secs: None,
                        status: QuotaWindowStatus::Normal,
                        duration_mins: Some(300),
                    }],
                },
            ],
            updated_at_ms: 1000,
        };
        let active = quota
            .select_group(Some("claude-opus-5-5"), Some("Claude Opus 5.5"))
            .unwrap();
        let tip = build_quota_tooltip(&quota, active, now);
        assert!(tip.starts_with("Google AI Ultra\n[Claude and GPT models]\n"));
        assert!(tip.contains("[Gemini Models]"));
        assert!(tip.contains("15%"));
        assert!(tip.contains("85%"));
    }

    #[test]
    fn choose_quota_bar_layout_按真实剩余宽度逐档收紧永不换行() {
        let w_5h = QuotaWindowMetrics {
            label_w: 14.0,
            used_full_w: 50.0,
            used_compact_w: 21.0,
            subs_width_px: 0.0,
            sub_count: 0,
            reset_w: Some(48.0),
        };
        let w_7d_with_fable = QuotaWindowMetrics {
            label_w: 14.0,
            used_full_w: 50.0,
            used_compact_w: 21.0,
            subs_width_px: 64.0,
            sub_count: 1,
            reset_w: Some(48.0),
        };
        let w_30d = QuotaWindowMetrics {
            label_w: 21.0,
            used_full_w: 50.0,
            used_compact_w: 21.0,
            subs_width_px: 0.0,
            sub_count: 0,
            reset_w: Some(48.0),
        };
        let merged_two = [w_5h, w_7d_with_fable];
        let three = [w_5h, w_7d_with_fable, w_30d];

        // 1. 736px 默认宽 + 52px 分支芯片 + 合并后的 5h & 7d(Fable)：直接全量 Full + 展示子桶
        let lay = choose_quota_bar_layout(&merged_two, None, 16.0, 736.0, Some(52.0));
        assert_eq!(lay.density, QuotaBarDensity::Full);
        assert!(lay.show_subs);
        assert_eq!(lay.visible_windows, 2);

        // 2. 480px 窄分屏 + 52px 分支芯片 + 5h & 7d(Fable)：自动进 CompactPct，仍保留条、子桶与时间
        let lay = choose_quota_bar_layout(&merged_two, None, 16.0, 480.0, Some(52.0));
        assert_eq!(lay.density, QuotaBarDensity::CompactPct);
        assert!(lay.show_subs);
        assert_eq!(lay.visible_windows, 2);

        // 3. 380px 更窄分屏 + 52px 分支芯片 + 5h & 7d(Fable)：去掉行内重置时间，仍留条与 Fable 子桶
        let lay = choose_quota_bar_layout(&merged_two, None, 16.0, 380.0, Some(52.0));
        assert_eq!(lay.density, QuotaBarDensity::NoReset);
        assert!(lay.show_subs);
        assert_eq!(lay.visible_windows, 2);

        // 4. 270px 极窄分屏 + 52px 分支芯片 + 5h & 7d(Fable)：退到纯文字，先留子桶再省子桶
        let lay = choose_quota_bar_layout(&merged_two, None, 16.0, 270.0, Some(52.0));
        assert_eq!(lay.density, QuotaBarDensity::TextOnly);
        assert!(lay.show_subs);
        let lay = choose_quota_bar_layout(&merged_two, None, 16.0, 210.0, Some(52.0));
        assert_eq!(lay.density, QuotaBarDensity::TextOnly);
        assert!(!lay.show_subs);
        assert_eq!(lay.visible_windows, 2);

        // 5. 超窄 240px + 3 独立主窗口：裁剪尾窗并附 +N 尾标
        let lay = choose_quota_bar_layout(&three, None, 16.0, 240.0, Some(120.0));
        assert_eq!(lay.density, QuotaBarDensity::TextOnly);
        assert!(lay.visible_windows < 3);
        assert!(lay.show_overflow_badge);

        // 6. 736px + 3 主窗口（5h + 7d(Fable) + 30d，CompactPct 约 492px）：
        //    分支 210px 时剩余 500px 命中 CompactPct（不截断分支）；
        //    分支 240px（已达保底上限）时剩余 470px < 492px，自动降到 NoReset 不溢出
        let lay = choose_quota_bar_layout(&three, None, 16.0, 736.0, Some(210.0));
        assert_eq!(lay.density, QuotaBarDensity::CompactPct);
        assert_eq!(lay.visible_windows, 3);
        let lay = choose_quota_bar_layout(&three, None, 16.0, 736.0, Some(240.0));
        assert_eq!(lay.density, QuotaBarDensity::NoReset);
        assert_eq!(lay.visible_windows, 3);

        // 7. 多分组（AGY）：宽时带 group_tag，略窄时先隐藏 group_tag 保留 Full
        let lay = choose_quota_bar_layout(&merged_two, Some(120.0), 16.0, 736.0, Some(52.0));
        assert_eq!(lay.density, QuotaBarDensity::Full);
        assert!(lay.show_group_tag);
        let lay = choose_quota_bar_layout(&merged_two, Some(120.0), 16.0, 560.0, Some(52.0));
        assert_eq!(lay.density, QuotaBarDensity::Full);
        assert!(!lay.show_group_tag);
    }

    #[gpui::test]
    fn 合并7d子桶与分支芯片在默认宽与窄分屏下都保持单行不换行(
        cx: &mut TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);
        cx.update(crate::toast::init);
        cx.update(crate::menu::init);
        let store = cx.new(|cx| AppStore::git_test_store(mt_config::AppConfig::default(), cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));
        let mgr = store.read_with(cx, |s, _| s.agent_manager());
        let cwd = std::env::temp_dir().join("mini-term");
        let created = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::ClaudeStream,
            cwd: cwd.clone(),
            worktree_branch: None,
            model: Some("opus".into()),
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });
        let (view, vcx) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
        });

        // 注入 main 分支与 5h / 7d / 7d Fable 三桶额度
        let now = chrono::Utc::now().timestamp();
        mgr.apply_driver_events_batch(
            &created.id,
            vec![DriverEvent::SubscriptionQuotaUpdated(SubscriptionQuota {
                plan_label: Some("Claude Max".into()),
                groups: vec![QuotaGroup {
                    id: "default".into(),
                    label: None,
                    model_hints: vec![],
                    windows: vec![
                        QuotaWindow {
                            id: "five_hour".into(),
                            label: "5h".into(),
                            used_percent: 87.0,
                            resets_at_secs: Some(now + 3600),
                            status: QuotaWindowStatus::Warning,
                            duration_mins: Some(300),
                        },
                        QuotaWindow {
                            id: "seven_day".into(),
                            label: "7d".into(),
                            used_percent: 65.0,
                            resets_at_secs: Some(now + 7200),
                            status: QuotaWindowStatus::Normal,
                            duration_mins: Some(10_080),
                        },
                        QuotaWindow {
                            id: "seven_day_overage_included".into(),
                            label: "7d Fable".into(),
                            used_percent: 5.0,
                            resets_at_secs: Some(now + 7140),
                            status: QuotaWindowStatus::Normal,
                            duration_mins: Some(10_080),
                        },
                    ],
                }],
                updated_at_ms: 2000,
            })],
        );
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.aux.workspace_probe = Some((
                    cwd.clone(),
                    Some(super::super::workspace_chip::WorkspaceProbe {
                        branch: Some("main".into()),
                    }),
                ));
                cx.notify();
            });
            let _ = window.draw(cx);
        });

        // 1. 默认 Comfortable 736px 宽：无目录芯片，仅分支芯片 + 5h + 合并了 Fable 的 7d，全部单行
        let card = vcx.debug_bounds("agent-composer-card").unwrap();
        let footer = vcx.debug_bounds("agent-composer-footer").unwrap();
        assert!(
            vcx.debug_bounds("agent-workspace-chip").is_none(),
            "不再显示目录与主检出芯片"
        );
        let branch = vcx.debug_bounds("agent-workspace-branch").unwrap();
        let bar = vcx.debug_bounds("agent-subscription-quota-bar").unwrap();
        let w0 = vcx.debug_bounds("agent-quota-window-0").unwrap();
        let w1 = vcx.debug_bounds("agent-quota-window-1").unwrap();
        let fable_sub = vcx
            .debug_bounds("agent-quota-sub-1-0")
            .expect("7d Fable 应并入 7d 内部渲染");
        assert!(
            vcx.debug_bounds("agent-quota-window-2").is_none(),
            "7d Fable 不再独立拆出第三个窗口"
        );

        let same_row = |a: gpui::Bounds<gpui::Pixels>, b: gpui::Bounds<gpui::Pixels>| {
            a.top() < b.bottom() && b.top() < a.bottom()
        };
        assert!(
            same_row(branch, w0),
            "分支与 5h 同行：branch={branch:?} w0={w0:?}"
        );
        assert!(same_row(w0, w1), "5h 与 7d 同行：w0={w0:?} w1={w1:?}");
        assert!(
            same_row(w1, fable_sub),
            "Fable 子项与 7d 同行：w1={w1:?} sub={fable_sub:?}"
        );
        assert!(
            fable_sub.left() >= w1.left() && fable_sub.right() <= w1.right() + px(1.0),
            "Fable 子项应落在 7d 窗口内：w1={w1:?} sub={fable_sub:?}"
        );
        assert!(
            branch.right() <= w0.left(),
            "分支在 5h 左侧：branch={branch:?} w0={w0:?}"
        );
        assert!(
            w0.right() <= w1.left(),
            "5h 在 7d 左侧：w0={w0:?} w1={w1:?}"
        );
        assert!(
            bar.right() <= card.right() + px(1.0),
            "额度条不溢出输入卡右缘：bar={bar:?} card={card:?}"
        );
        assert!(
            footer.size.height <= px(32.0),
            "底栏保持单行高度：footer={footer:?}"
        );

        // 2. 窄分屏（440px）：同样保持单行、不撑高底栏、不溢出右缘
        vcx.update(|window, cx| {
            window.resize(gpui::size(px(440.0), px(720.0)));
            view.update(cx, |v, cx| {
                v.panel_width_px = 440.0;
                cx.notify();
            });
            let _ = window.draw(cx);
        });
        let card_narrow = vcx.debug_bounds("agent-composer-card").unwrap();
        let footer_narrow = vcx.debug_bounds("agent-composer-footer").unwrap();
        let branch_narrow = vcx.debug_bounds("agent-workspace-branch").unwrap();
        let bar_narrow = vcx.debug_bounds("agent-subscription-quota-bar").unwrap();
        let w0_narrow = vcx.debug_bounds("agent-quota-window-0").unwrap();
        let w1_narrow = vcx.debug_bounds("agent-quota-window-1").unwrap();
        assert!(same_row(branch_narrow, w0_narrow), "窄屏分支与 5h 同行");
        assert!(same_row(w0_narrow, w1_narrow), "窄屏 5h 与 7d 同行");
        assert!(
            bar_narrow.right() <= card_narrow.right() + px(1.0),
            "窄屏额度条不溢出输入卡右缘：bar={bar_narrow:?} card={card_narrow:?}"
        );
        assert!(
            footer_narrow.size.height <= px(32.0),
            "窄屏底栏保持单行高度：footer={footer_narrow:?}"
        );
    }
}
