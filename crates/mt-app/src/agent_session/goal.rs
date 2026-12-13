//! 会话目标（R5#7 / R1#45，orca `NativeChatThreadGoalBanner` / goal mode）：
//! - 目标横幅：输入框上方一条，粗体状态 + 目标 + 用时、检查次数、清除 / 暂停或恢复 / 展开；
//! - Goal 模式：`/goal` 菜单项（或 Codex 上光秃秃的 `/goal`）进入，输入框占位改说法、控件行出
//!   「目标」芯片；发送 = 设定目标（Codex 走宿主协议，Claude / Antigravity 发 `/goal 目标`）。
//!
//! 纯逻辑（状态文案、可给的切换、用时、草稿 → 目标）在 `mt_app_core::agent_session::thread_goal`。

use gpui::{
    AnyElement, ClickEvent, Context, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder as _, px,
};
use mt_app_core::agent_session::{
    AgentRunStatus, AgentThreadState, ComposerDraft, ComposerNoticeKind, ComposerSubmission,
    GoalChange, GoalStatusChange, GoalStatusLabel, TurnStatus, format_goal_elapsed,
    goal_change_from_argument, goal_check_display, goal_elapsed_seconds, goal_host_changes,
    goal_mode_supported, goal_objective_from_draft, goal_offered_status_change, goal_status_label,
    serialize_composer_submission,
};
use mt_ui::tooltip::TooltipExt as _;

use crate::i18n::{t, tr};
use crate::ui;
use mt_ui::wave::WaveExt as _;

use super::AgentSessionView;
use super::icons::{
    ICON_CHEVRON_DOWN, ICON_CHEVRON_UP, ICON_GOAL, ICON_PAUSE, ICON_PLAY, ICON_TRASH, ICON_X, icon,
};
use super::theme::{ChatTokens, ChatTypography};

/// 这个会话能不能进 Goal 模式：宿主管目标（Codex），或 agent 自带 `/goal`（orca
/// `structuredAgentSessionPickEntersGoalMode`：只认 agent 的内置命令，同名的自定义命令不算）。
pub(super) fn goal_mode_available(state: &AgentThreadState) -> bool {
    goal_mode_supported(state.driver)
        && (goal_host_changes(state.driver)
            || state
                .available_commands
                .iter()
                .any(|c| c.builtin && c.name.eq_ignore_ascii_case("goal")))
}

impl AgentSessionView {
    /// `/goal …` 在这个会话里是不是宿主命令（只有 Codex 是；别的 agent 照常把它发给自己的 `/goal`）。
    pub(super) fn goal_is_host_command(&self, cx: &gpui::App) -> bool {
        self.snapshot(cx)
            .is_some_and(|st| goal_host_changes(st.driver))
    }

    /// Goal 模式下输入框的占位文案。
    pub(super) fn placeholder_override(&self, _state: &AgentThreadState) -> Option<String> {
        self.aux
            .goal_mode
            .then(|| t("agentSession", "goalPlaceholder").to_string())
    }

    pub(super) fn enter_goal_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.aux.goal_mode = true;
        self.focus_composer(window, cx);
        cx.notify();
    }

    pub(super) fn exit_goal_mode(&mut self, cx: &mut Context<Self>) {
        if self.aux.goal_mode {
            self.aux.goal_mode = false;
            cx.notify();
        }
    }

    /// `/goal [参数]` 宿主命令：无参数进 Goal 模式；带参数（只在 Codex 上走到这里）改目标。
    pub(super) fn run_goal_command(
        &mut self,
        arg: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match arg {
            None => {
                self.enter_goal_mode(window, cx);
                true
            }
            Some(arg) => {
                self.change_goal(goal_change_from_argument(&arg), cx);
                true
            }
        }
    }

    /// Goal 模式下发送：草稿 → 目标（orca `setGoal`）。宿主管目标时等回执成功再清草稿、退出
    /// Goal 模式（失败草稿留着、原因进提示条）；agent 自己的 `/goal` 发成一条消息。
    pub(super) fn submit_goal(
        &mut self,
        draft: ComposerDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.snapshot(cx) else {
            return;
        };
        if !draft.attachments.is_empty() || !self.attachments.is_empty() {
            self.push_composer_notice(
                ComposerNoticeKind::CommandError,
                t("agentSession", "goalAttachmentsUnsupported").to_string(),
                cx,
            );
            return;
        }
        // 草稿里的文件 / 技能 pill 序列化成文本，与普通发送同一套
        let (body_text, _) =
            serialize_composer_submission(&draft.text, &draft.tokens, &[], &state.cwd);
        let objective = goal_objective_from_draft(&body_text);
        if objective.is_empty() {
            return;
        }
        let mgr = self.store.read(cx).agent_manager();
        if !goal_host_changes(state.driver) {
            self.clear_composer_after_goal(window, cx);
            let route = mgr.send_submission(
                &self.id,
                ComposerSubmission {
                    text: format!("/goal {objective}"),
                    ..ComposerSubmission::default()
                },
            );
            self.refresh_rows_now(cx);
            self.follow_own_send(route, cx);
            return;
        }
        let submitted = draft.text.clone();
        self.aux.goal_pending = true;
        let rx = mgr.change_thread_goal(&self.id, GoalChange::Set(objective));
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let outcome = rx.await.unwrap_or_else(|_| Err(String::new()));
            let _ = this.update_in(cx, |this, window, cx| {
                this.aux.goal_pending = false;
                match outcome {
                    Ok(()) => {
                        // 只清没动过的草稿（等回执期间用户接着写的不丢）
                        if this.composer_input.read(cx).value() == submitted.as_str() {
                            this.clear_composer_after_goal(window, cx);
                        } else {
                            this.aux.goal_mode = false;
                        }
                        this.composer_notices
                            .clear_kind(ComposerNoticeKind::CommandError);
                    }
                    Err(msg) => {
                        let msg = if msg.is_empty() {
                            t("agentSession", "goalChangeFailed").to_string()
                        } else {
                            msg
                        };
                        this.push_composer_notice(ComposerNoticeKind::CommandError, msg, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn clear_composer_after_goal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.aux.goal_mode = false;
        self.completion = None;
        self.dismissed_trigger_key = None;
        self.draft_save_task = None;
        self.composer_input.update(cx, |input, cx| {
            input.set_value(String::new(), window, cx);
        });
        self.sync_composer_text_after_set_value(true, cx);
        self.store.read(cx).agent_manager().clear_draft(&self.id);
        self.composer_notices.on_draft_cleared();
        cx.notify();
    }

    /// 横幅按钮 / `/goal pause|resume|clear`：改目标，失败原因进输入框上方提示条。
    pub(super) fn change_goal(&mut self, change: GoalChange, cx: &mut Context<Self>) {
        if self.aux.goal_pending {
            return;
        }
        let mgr = self.store.read(cx).agent_manager();
        self.aux.goal_pending = true;
        let rx = mgr.change_thread_goal(&self.id, change);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = rx.await.unwrap_or_else(|_| Err(String::new()));
            let _ = this.update(cx, |this, cx| {
                this.aux.goal_pending = false;
                match outcome {
                    Ok(()) => {
                        this.composer_notices
                            .clear_kind(ComposerNoticeKind::CommandError);
                        this.refresh_rows_now(cx);
                    }
                    Err(msg) => {
                        let msg = if msg.is_empty() {
                            t("agentSession", "goalChangeFailed").to_string()
                        } else {
                            msg
                        };
                        this.push_composer_notice(ComposerNoticeKind::CommandError, msg, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 目标横幅（orca `NativeChatThreadGoalBanner`）。没有目标、目标已完成时不出。
    pub(super) fn render_goal_banner(
        &self,
        state: &AgentThreadState,
        tokens: ChatTokens,
        typo: ChatTypography,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let goal = state.thread_goal.as_ref()?;
        let running_turn = state
            .turns
            .last()
            .filter(|t| t.status == TurnStatus::InProgress)
            .map(|t| t.started_at_ms);
        let label = match goal_status_label(goal.status, running_turn.is_some())? {
            GoalStatusLabel::Pursuing => t("agentSession", "goalPursuing"),
            GoalStatusLabel::Set => t("agentSession", "goalSet"),
            GoalStatusLabel::Paused => t("agentSession", "goalPaused"),
            GoalStatusLabel::Blocked => t("agentSession", "goalBlocked"),
            GoalStatusLabel::Limited => t("agentSession", "goalLimited"),
        };
        let host = goal_host_changes(state.driver);
        let status_change = goal_offered_status_change(goal.status, host, false);
        // agent 自己的 `/goal` 改动是一条要开新回合的消息：回合在跑时先不让点（orca `sendUnavailable`）
        let busy = matches!(
            state.status,
            AgentRunStatus::Working | AgentRunStatus::Stopping
        );
        let agent_command_unavailable = !host && busy;
        let pending = self.aux.goal_pending;
        let now_ms = chrono::Utc::now().timestamp_millis();
        let elapsed = format_goal_elapsed(goal_elapsed_seconds(goal, now_ms, running_turn));
        let expanded = self.aux.goal_expanded;
        let gutter_x = super::composer::composer_gutter_x(self.panel_width_px);

        let action = |id: &'static str,
                      tip: &'static str,
                      shape: &'static [mt_ui::icons::Shape],
                      disabled: bool| {
            div()
                .id(id)
                .debug_selector(move || id.into())
                .size(px(24.0))
                .flex_none()
                .rounded(px(6.0))
                .flex()
                .items_center()
                .justify_center()
                .tip(tip)
                .child(icon(shape, 13.0, tokens.text_muted))
                .when(disabled, |el| el.opacity(0.5))
                .when(!disabled, |el| {
                    el.cursor_pointer()
                        .hover(move |s| s.bg(tokens.hover_bg))
                        .wave_rounded(px(6.0))
                })
        };
        let clear_btn = action(
            "agent-goal-clear",
            t("agentSession", "goalClear"),
            ICON_TRASH,
            pending || agent_command_unavailable,
        )
        .when(!(pending || agent_command_unavailable), |el| {
            el.on_click(cx.listener(|this, ev: &ClickEvent, _window, cx| {
                if ev.click_count() > 1 {
                    return;
                }
                this.change_goal(GoalChange::Clear, cx);
            }))
        });
        let status_btn = status_change.map(|change| {
            let (id, tip, shape) = match change {
                GoalStatusChange::Pause => (
                    "agent-goal-pause",
                    t("agentSession", "goalPause"),
                    ICON_PAUSE,
                ),
                GoalStatusChange::Resume => (
                    "agent-goal-resume",
                    t("agentSession", "goalResume"),
                    ICON_PLAY,
                ),
            };
            let disabled =
                pending || (change == GoalStatusChange::Resume && agent_command_unavailable);
            action(id, tip, shape, disabled).when(!disabled, |el| {
                el.on_click(cx.listener(move |this, ev: &ClickEvent, _window, cx| {
                    if ev.click_count() > 1 {
                        return;
                    }
                    this.change_goal(GoalChange::Status(change), cx);
                }))
            })
        });
        let expand_btn = action(
            "agent-goal-expand",
            if expanded {
                t("agentSession", "goalCollapse")
            } else {
                t("agentSession", "goalExpand")
            },
            if expanded {
                ICON_CHEVRON_UP
            } else {
                ICON_CHEVRON_DOWN
            },
            false,
        )
        .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
            this.aux.goal_expanded = !this.aux.goal_expanded;
            cx.notify();
        }));
        let checks: Option<SharedString> = (goal.checks > 0).then(|| {
            if goal.checks == 1 {
                t("agentSession", "goalChecksOne").into()
            } else {
                tr!("agentSession", "goalChecksMany", count = goal.checks).into()
            }
        });

        let objective = div()
            .min_w_0()
            .flex_1()
            .py(px(2.0))
            .flex()
            .flex_wrap()
            .gap_x(px(4.0))
            .when(!expanded, |el| el.flex_nowrap().overflow_hidden())
            .child(
                div()
                    .flex_none()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(tokens.text_strong)
                    .child(label),
            )
            .child(
                div()
                    .min_w_0()
                    .when(!expanded, |el| el.truncate())
                    .child(goal.objective.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .child(format!("• {elapsed}")),
            );
        let row = div()
            .flex()
            .items_start()
            .gap(px(8.0))
            .py(px(4.0))
            .pr(px(4.0))
            .pl(px(12.0))
            .child(
                div()
                    .pt(px(4.0))
                    .flex_none()
                    .child(icon(ICON_GOAL, 14.0, tokens.text_muted)),
            )
            .child(objective)
            .children(checks.map(|c| div().flex_none().py(px(2.0)).whitespace_nowrap().child(c)))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .child(clear_btn)
                    .children(status_btn)
                    .child(expand_btn),
            );
        let last_check = expanded
            .then_some(goal.last_check.as_deref())
            .flatten()
            .map(|reason| {
                div()
                    .id("agent-goal-last-check")
                    .max_h(px(160.0))
                    .overflow_y_scroll()
                    .px(px(12.0))
                    .pt(px(4.0))
                    .pb(px(8.0))
                    .text_color(tokens.text_body)
                    .child(
                        div()
                            .mb(px(4.0))
                            .text_size(typo.xxs_size())
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(tokens.text_muted)
                            .child(t("agentSession", "goalLastCheck")),
                    )
                    .child(goal_check_display(reason).to_string())
            });
        let mut card = div()
            .id("agent-goal-banner")
            .debug_selector(|| "agent-goal-banner".into())
            .w_full()
            .rounded(px(tokens.card_radius))
            .bg(ui::with_alpha(tokens.muted_bg, tokens.muted_bg.a * 0.5))
            .border_1()
            .border_color(tokens.border_card)
            .when(tokens.shadow_strength > 0.05, |el| el.shadow_xs())
            .text_size(typo.xs_size())
            .text_color(tokens.text_muted)
            .flex()
            .flex_col()
            .child(row)
            .children(last_check);
        if let Some(w) = typo.max_width_px {
            card = card.max_w(px(w));
        }
        Some(
            div()
                .flex_none()
                .w_full()
                .flex()
                .justify_center()
                .px(px(gutter_x))
                .pt(px(8.0))
                .child(card)
                .into_any_element(),
        )
    }
}

/// 控件行里的「目标」芯片（orca `NativeChatComposerGoalChip`：同 Plan 芯片，悬停换成 ×，点击只
/// 退出 Goal 模式——不是清除目标）。
pub(super) fn render_goal_chip(
    compact: bool,
    tokens: ChatTokens,
    typo: ChatTypography,
    cx: &mut Context<AgentSessionView>,
) -> AnyElement {
    div()
        .id("agent-goal-mode-chip")
        .debug_selector(|| "agent-goal-mode-chip".into())
        .group("agent-goal-chip")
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
        .tip(t("agentSession", "goalExitMode"))
        .child(super::composer::hover_swap_icons(
            "agent-goal-chip",
            12.0,
            icon(ICON_GOAL, 12.0, tokens.text_body),
            icon(ICON_X, 12.0, tokens.text_body),
        ))
        .when(!compact, |el| el.child(t("agentSession", "goalChip")))
        .on_click(cx.listener(|this, ev: &ClickEvent, window, cx| {
            if ev.click_count() > 1 {
                return;
            }
            this.exit_goal_mode(cx);
            this.more_controls_open = false;
            this.focus_composer(window, cx);
        }))
        .into_any_element()
}
