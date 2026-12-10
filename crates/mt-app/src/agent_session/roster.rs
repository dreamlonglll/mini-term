//! 后台任务名册（R4#43，orca `NativeChatBackgroundTasksStatus` / `WorkerDockRoster` 的精简版）：
//! 输入框上方一张可展开的卡，头部说「2 个子代理 · 1 个命令 · 1 个运行中」，展开后分两组
//! （子代理 / 后台任务）逐行列出：徽标 + 名称 + 种类 / 角色 + 状态 + 耗时 + Stop，子代理行点开
//! 它的 sheet；能停的不止一个时底部有「全部停止」。没有任何行时整张卡不出。

use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder as _, px,
};
use mt_app_core::agent_session::{
    AgentThreadState, RosterEntry, RosterKind, RosterState, RosterSummary, collect_roster,
    format_tool_duration, roster_stop_all_ids, roster_summary,
};

use mt_ui::tooltip::TooltipExt as _;

use crate::i18n::{t, tr};

use super::AgentSessionView;
use super::icons::{
    ICON_BOT, ICON_CHEVRON_RIGHT, ICON_EYE, ICON_LIST_CHECKS, ICON_STOP, ICON_TERMINAL, icon,
};
use super::theme::{ChatTokens, ChatTypography};
use super::timeline::subagent_icon_with_badge;

/// 头部计数（orca `workerDockCountText` + 状态）：子代理与命令分开数；只有命令时说「后台命令」，
/// 状态按 失败 > 等你 > 运行中 只报一种。
pub(super) fn roster_headline(summary: &RosterSummary) -> String {
    let mut parts: Vec<String> = Vec::new();
    if summary.subagents > 0 {
        parts.push(if summary.subagents == 1 {
            t("agentSession", "rosterSubagentOne").to_string()
        } else {
            tr!(
                "agentSession",
                "rosterSubagentMany",
                count = summary.subagents
            )
        });
    }
    if summary.commands > 0 {
        let only_commands = summary.subagents == 0;
        parts.push(match (summary.commands, only_commands) {
            (1, true) => t("agentSession", "rosterBackgroundCommandOne").to_string(),
            (n, true) => tr!("agentSession", "rosterBackgroundCommandMany", count = n),
            (1, false) => t("agentSession", "rosterCommandOne").to_string(),
            (n, false) => tr!("agentSession", "rosterCommandMany", count = n),
        });
    }
    let status = if summary.failed > 0 {
        Some(tr!(
            "agentSession",
            "rosterFailedCount",
            count = summary.failed
        ))
    } else if summary.needs_you > 0 {
        Some(tr!(
            "agentSession",
            "rosterNeedsYouCount",
            count = summary.needs_you
        ))
    } else if summary.running > 0 {
        Some(tr!(
            "agentSession",
            "rosterRunningCount",
            count = summary.running
        ))
    } else {
        None
    };
    parts.extend(status);
    parts.join(" · ")
}

fn kind_label(kind: RosterKind) -> &'static str {
    match kind {
        RosterKind::Subagent => t("agentSession", "subagentUnnamed"),
        RosterKind::Command => t("agentSession", "rosterKindCommand"),
        RosterKind::Monitor => t("agentSession", "rosterKindMonitor"),
        RosterKind::Workflow => t("agentSession", "rosterKindWorkflow"),
        RosterKind::Other => t("agentSession", "rosterKindTask"),
    }
}

fn state_label(state: RosterState) -> &'static str {
    match state {
        RosterState::Running => t("agentSession", "rosterStateRunning"),
        RosterState::NeedsYou => t("agentSession", "subagentSheetNeedsYou"),
        RosterState::Completed => t("agentSession", "rosterStateDone"),
        RosterState::Failed => t("agentSession", "rosterStateFailed"),
        RosterState::Stopped => t("agentSession", "rosterStateStopped"),
    }
}

impl AgentSessionView {
    /// 名册卡（没有任何行时 `None`）。
    pub(super) fn render_background_roster(
        &self,
        state: &AgentThreadState,
        now_ms: i64,
        tokens: ChatTokens,
        typo: ChatTypography,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        let entries = collect_roster(state);
        if entries.is_empty() {
            return None;
        }
        let summary = roster_summary(&entries);
        let open = self.roster_open;
        let faint = tokens.text_subtle;
        let stop_all = roster_stop_all_ids(&entries)
            .into_iter()
            .filter(|id| !self.subagent_sheet.stopping.contains(id))
            .collect::<Vec<_>>();
        let head_icon = if summary.subagents > 0 {
            ICON_BOT
        } else {
            ICON_TERMINAL
        };

        let mut card = div()
            .w_full()
            .rounded(px(6.0))
            .overflow_hidden()
            .bg(tokens.task_dock_bg)
            .border_1()
            .border_color(tokens.border_card)
            .flex()
            .flex_col();
        if let Some(max_w) = typo.max_width_px {
            card = card.max_w(px(max_w));
        }
        let header = div()
            .id("agent-roster-header")
            .w_full()
            .px(px(12.0))
            .py(px(8.0))
            .rounded(px(6.0))
            .cursor_pointer()
            .hover(move |s| s.bg(tokens.hover_bg).text_color(tokens.text_body))
            .flex()
            .items_center()
            .gap(px(6.0))
            .text_size(typo.xs_size())
            .text_color(faint)
            .on_click(cx.listener(|this, _, _window, cx| {
                this.roster_open = !this.roster_open;
                cx.notify();
            }))
            .child(icon(head_icon, 16.0, faint))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(roster_headline(&summary)),
            )
            .child(icon(ICON_CHEVRON_RIGHT, 14.0, faint).rotation(if open { 0.25 } else { 0.0 }));

        let body = open.then(|| {
            let (agents, background): (Vec<&RosterEntry>, Vec<&RosterEntry>) =
                entries.iter().partition(|e| e.kind == RosterKind::Subagent);
            let agents_group = self.render_roster_group(
                t("agentSession", "rosterGroupAgents"),
                &agents,
                now_ms,
                tokens,
                typo,
                cx,
            );
            let background_group = self.render_roster_group(
                t("agentSession", "rosterGroupBackground"),
                &background,
                now_ms,
                tokens,
                typo,
                cx,
            );
            div()
                .w_full()
                .pb(px(6.0))
                .border_t_1()
                .border_color(tokens.border_soft)
                .flex()
                .flex_col()
                .children(agents_group)
                .children(background_group)
                .when(stop_all.len() > 1, |el| {
                    el.child(
                        div()
                            .w_full()
                            .px(px(12.0))
                            .pt(px(6.0))
                            .flex()
                            .justify_end()
                            .child(
                                div()
                                    .id("agent-roster-stop-all")
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .px(px(8.0))
                                    .h(px(22.0))
                                    .rounded(px(6.0))
                                    .border_1()
                                    .border_color(tokens.border_card)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(tokens.hover_bg))
                                    .text_size(typo.xs_size())
                                    .text_color(tokens.text_body)
                                    .child(icon(ICON_STOP, 10.0, faint))
                                    .child(t("agentSession", "rosterStopAll"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        for id in stop_all.clone() {
                                            this.stop_background_task(id, cx);
                                        }
                                    })),
                            ),
                    )
                })
        });

        Some(
            div()
                .flex_none()
                .w_full()
                .flex()
                .justify_center()
                .px(px(24.0))
                .pb(px(5.0))
                .child(card.child(header).children(body)),
        )
    }

    fn render_roster_group(
        &self,
        title: &'static str,
        rows: &[&RosterEntry],
        now_ms: i64,
        tokens: ChatTokens,
        typo: ChatTypography,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        if rows.is_empty() {
            return None;
        }
        let rendered: Vec<AnyElement> = rows
            .iter()
            .map(|entry| self.render_roster_row(entry, now_ms, tokens, typo, cx))
            .collect();
        Some(
            div()
                .w_full()
                .flex()
                .flex_col()
                .child(
                    div()
                        .px(px(12.0))
                        .pt(px(6.0))
                        .pb(px(2.0))
                        .text_size(typo.xs_size())
                        .text_color(tokens.text_hint)
                        .child(title),
                )
                .children(rendered),
        )
    }

    fn render_roster_row(
        &self,
        entry: &RosterEntry,
        now_ms: i64,
        tokens: ChatTokens,
        typo: ChatTypography,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let faint = tokens.text_subtle;
        let live = entry.state.is_live();
        let elapsed = match (entry.started_at_ms, entry.ended_at_ms) {
            (Some(start), Some(end)) => Some(end.saturating_sub(start)),
            (Some(start), None) if live => Some(now_ms.saturating_sub(start)),
            _ => None,
        }
        .filter(|&ms| ms > 0)
        .map(|ms| format_tool_duration(ms as u64));
        let glyph: AnyElement = match entry.kind {
            RosterKind::Subagent => subagent_icon_with_badge(
                &format!("roster-{}", entry.id),
                live,
                entry.state == RosterState::Failed,
                tokens,
            ),
            RosterKind::Command => icon(ICON_TERMINAL, 14.0, faint).into_any_element(),
            RosterKind::Monitor => icon(ICON_EYE, 14.0, faint).into_any_element(),
            RosterKind::Workflow | RosterKind::Other => {
                icon(ICON_LIST_CHECKS, 14.0, faint).into_any_element()
            }
        };
        let title = if entry.title.is_empty() {
            kind_label(entry.kind).to_string()
        } else {
            entry.title.clone()
        };
        let kind_text = entry
            .role
            .clone()
            .unwrap_or_else(|| kind_label(entry.kind).to_string());
        let stopping = entry
            .stop_task_id
            .as_ref()
            .is_some_and(|id| self.subagent_sheet.stopping.contains(id));
        let stop = entry.stop_task_id.clone().filter(|_| live).map(|task_id| {
            div()
                .id(SharedString::from(format!(
                    "agent-roster-stop-{}",
                    entry.id
                )))
                .flex_none()
                .px(px(6.0))
                .h(px(20.0))
                .rounded(px(4.0))
                .flex()
                .items_center()
                .text_size(typo.xs_size())
                .text_color(if stopping { faint } else { tokens.text_body })
                .child(if stopping {
                    t("agentSession", "subagentSheetStopping")
                } else {
                    t("agentSession", "rosterStop")
                })
                .when(!stopping, |el| {
                    el.cursor_pointer()
                        .hover(move |s| s.bg(tokens.hover_bg))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.stop_background_task(task_id.clone(), cx);
                        }))
                })
        });
        let state_color = match entry.state {
            RosterState::Failed => tokens.error,
            RosterState::NeedsYou => tokens.attention,
            _ => faint,
        };
        div()
            .id(SharedString::from(format!("agent-roster-row-{}", entry.id)))
            .w_full()
            .h(px(28.0))
            .px(px(12.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .text_size(typo.xs_size())
            .when_some(entry.subagent_id.clone(), |el, sub_id| {
                el.cursor_pointer()
                    .hover(move |s| s.bg(tokens.hover_bg))
                    .tip(tr!("agentSession", "subagentOpen", name = title.clone()).to_string())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_subagent_sheet(&sub_id, window, cx);
                    }))
            })
            .child(glyph)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(tokens.text_body)
                    .child(title.clone()),
            )
            .child(div().flex_none().text_color(faint).child(kind_text))
            .child(
                div()
                    .flex_none()
                    .text_color(state_color)
                    .child(state_label(entry.state)),
            )
            .children(elapsed.map(|e| div().flex_none().text_color(faint).child(e)))
            .children(stop)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 名册头部计数_只有命令说后台命令_状态只报最要紧的一种() {
        let s = |subagents, commands, running, needs_you, failed| RosterSummary {
            subagents,
            commands,
            running,
            needs_you,
            failed,
        };
        let w = |key: &'static str| t("agentSession", key).to_string();
        assert_eq!(
            roster_headline(&s(0, 1, 1, 0, 0)),
            format!(
                "{} · {}",
                w("rosterBackgroundCommandOne"),
                tr!("agentSession", "rosterRunningCount", count = 1)
            )
        );
        assert_eq!(
            roster_headline(&s(2, 1, 3, 0, 0)),
            format!(
                "{} · {} · {}",
                tr!("agentSession", "rosterSubagentMany", count = 2),
                w("rosterCommandOne"),
                tr!("agentSession", "rosterRunningCount", count = 3)
            )
        );
        assert_eq!(
            roster_headline(&s(1, 2, 2, 1, 1)),
            format!(
                "{} · {} · {}",
                w("rosterSubagentOne"),
                tr!("agentSession", "rosterCommandMany", count = 2),
                tr!("agentSession", "rosterFailedCount", count = 1)
            ),
            "失败压过等你与运行中"
        );
        assert_eq!(
            roster_headline(&s(1, 0, 0, 1, 0)),
            format!(
                "{} · {}",
                w("rosterSubagentOne"),
                tr!("agentSession", "rosterNeedsYouCount", count = 1)
            )
        );
        assert_eq!(
            roster_headline(&s(0, 3, 0, 0, 0)),
            tr!("agentSession", "rosterBackgroundCommandMany", count = 3)
        );
    }
}
