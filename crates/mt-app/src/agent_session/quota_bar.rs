//! 输入框下方的订阅额度状态条（Claude 5h / 7d、Codex 5h / 7d / 30d、AGY 5h / 7d）。
//!
//! 仅在驱动已回报有效订阅额度时渲染；无数据时返回 `None` 不占任何布局高度。
//! 视觉保持克制：小号等宽百分比 + 4px 细进度条 + 宽屏附带紧凑重置时间，悬停展示完整明细；
//! 不加底框（背景图开着也一样），直接平铺在输入框下方。

use chrono::{DateTime, Local};
use gpui::{
    AnyElement, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement, SharedString,
    Styled, div, prelude::FluentBuilder as _, px, relative,
};
use mt_app_core::agent_session::{
    AgentThreadState, QuotaGroup, QuotaResetCountdown, QuotaTone, QuotaWindow, QuotaWindowStatus,
    SubscriptionQuota, compute_reset_countdown, format_quota_reset_clock,
};
use mt_ui::tooltip::TooltipExt as _;

use crate::i18n::{t, tr};
use crate::ui;

use super::theme::{ChatTokens, ChatTypography};

/// 宽于此值时在条内顺带展示重置时钟（窄分屏只留窗口名 + 进度条 + 百分比，悬停仍看全）。
const SHOW_INLINE_RESET_MIN_WIDTH_PX: f32 = 420.0;
/// 多分组（如 AGY）宽于此值时在右侧显示当前命中的分组名。
const SHOW_GROUP_TAG_MIN_WIDTH_PX: f32 = 520.0;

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
    tokens: ChatTokens,
    typo: ChatTypography,
) -> Option<AnyElement> {
    let quota = state.subscription_quota.as_ref()?;
    let active_label = state.display_model_label();
    let group = quota.select_group(state.model.as_deref(), active_label.as_deref())?;
    if group.windows.is_empty() {
        return None;
    }

    let now = Local::now();
    let show_reset = card_width_px >= SHOW_INLINE_RESET_MIN_WIDTH_PX;
    let multi_group = quota
        .groups
        .iter()
        .filter(|g| !g.windows.is_empty())
        .count()
        > 1;
    let group_tag = (multi_group && card_width_px >= SHOW_GROUP_TAG_MIN_WIDTH_PX)
        .then(|| {
            group
                .label
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .flatten();
    let tooltip: SharedString = build_quota_tooltip(quota, group, now).into();
    let track_bg = ui::with_alpha(tokens.text_strong, 0.11);

    let items = group.windows.iter().enumerate().map(|(idx, win)| {
        let (bar_color, pct_color) = tone_colors(win.tone(), tokens);
        let fill_ratio = if win.used_percent > 0.0 {
            win.used_ratio().max(0.04)
        } else {
            0.0
        };
        let used_text = tr!(
            "agentSession",
            "quotaUsedCompact",
            pct = win.used_percent_rounded()
        );
        let reset_clock = show_reset
            .then(|| {
                win.resets_at_secs
                    .and_then(|ts| format_quota_reset_clock(ts, now))
            })
            .flatten();

        div()
            .debug_selector(move || format!("agent-quota-window-{idx}"))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(5.0))
            .child(
                ui::mono(div())
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(tokens.text_subtle)
                    .child(win.label.clone()),
            )
            .child(
                div()
                    .w(px(40.0))
                    .h(px(4.0))
                    .rounded_full()
                    .bg(track_bg)
                    .overflow_hidden()
                    .when(fill_ratio > 0.0, |bar| {
                        bar.child(
                            div()
                                .h_full()
                                .w(relative(fill_ratio))
                                .rounded_full()
                                .bg(bar_color),
                        )
                    }),
            )
            .child(ui::mono(div()).text_color(pct_color).child(used_text))
            .when_some(reset_clock, |el, clock| {
                el.child(
                    ui::mono(div())
                        .text_color(tokens.text_hint)
                        .child(format!("· {clock}")),
                )
            })
    });

    let inner = div()
        .id("agent-subscription-quota-bar")
        .debug_selector(|| "agent-subscription-quota-bar".into())
        .w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_x(px(12.0))
        .gap_y(px(3.0))
        .text_size(typo.xxs_size())
        // 不加底框：背景图开 / 关都直接平铺在输入框下方。外面那一行（`composer` 的 footer）已留
        // 6px 水平留白、左边还有工作目录芯片，这里只补右侧到卡片内边距对齐的 4px
        .pr(px(4.0))
        .tip(tooltip)
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_x(px(14.0))
                .gap_y(px(3.0))
                .children(items),
        )
        .when_some(group_tag, |el, label| {
            el.child(div().flex_none().text_color(tokens.text_hint).child(label))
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
        let created = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::ClaudeStream,
            cwd: std::env::temp_dir(),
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

        let draw = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|window, cx| {
                view.update(cx, |_, cx| cx.notify());
                let _ = window.draw(cx);
            });
        };

        // 1. 尚无订阅额度时不渲染额度条；工作目录芯片照样在输入卡下面
        draw(vcx);
        assert!(vcx.debug_bounds("agent-composer-card").is_some());
        assert!(vcx.debug_bounds("agent-subscription-quota-bar").is_none());
        let chip = vcx
            .debug_bounds("agent-workspace-chip")
            .expect("没有额度时工作目录芯片也要显示");
        assert!(chip.top() >= vcx.debug_bounds("agent-composer-card").unwrap().bottom());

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
        // 工作目录芯片与额度同一行、在 `5h` 的左边
        let chip = vcx.debug_bounds("agent-workspace-chip").unwrap();
        let five_h = vcx.debug_bounds("agent-quota-window-0").unwrap();
        assert!(
            chip.right() <= five_h.left(),
            "芯片应在 5h 左边：chip={chip:?} 5h={five_h:?}"
        );
        assert!(
            chip.top() < five_h.bottom() && five_h.top() < chip.bottom(),
            "芯片与额度同一行：chip={chip:?} 5h={five_h:?}"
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
        assert!(vcx.debug_bounds("agent-workspace-chip").is_none());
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
}
