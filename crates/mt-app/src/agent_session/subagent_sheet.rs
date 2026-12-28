//! 子代理全屏 sheet（R4#42，orca `NativeChatSubagentSheetLayer` / `NativeChatSubagentSheet` /
//! `NativeChatSubagentSheetHeader`）：从子代理行的 ↗ 或名册里打开，盖在聊天上。
//!
//! - 版面：窗格内从底部滑上来（220ms），高为窗格的 80%（不低于 320，窗格不到 400 时铺满），
//!   顶部圆角 14；背后 35% 黑色遮罩，点遮罩 / ✕ / Esc 关闭，焦点还给打开前的地方；
//! - 头部：状态徽标 + 名称（多个子代理时点名称出切换器）+ 角色、副行「状态 · 耗时 · 模型 ·
//!   tokens」、Stop（Claude 知道 `task_id` 且还在跑时）、✕；主 agent 在等你时多一条横幅；
//! - 正文：Prompt（折叠到 3 行）→ 子代理自己的时间线（与主时间线同一套行渲染）→ 结尾
//!   （Result / Failed / 一句说明）。
//!
//! sheet 盖着聊天时不开会话内查找（查找搜的是主时间线）。

use std::collections::HashSet;
use std::time::Duration;

use gpui::{
    AnyElement, App, Context, FocusHandle, InteractiveElement, IntoElement, MouseButton,
    ParentElement, ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::text::TextView;
use mt_app_core::agent_session::{
    AgentThreadState, SUBAGENT_PROMPT_FOLD_LINES, SUBAGENT_SHEET_ENTER_MS, SubagentAside,
    SubagentCallSummary, SubagentEnding, ToolStatus, all_subagents, format_tool_duration,
    subagent_sheet_height_px,
};
use mt_ui::tooltip::TooltipExt as _;

use crate::i18n::t;
use crate::ui;
use mt_ui::wave::WaveExt as _;

use super::AgentSessionView;
use super::icons::{ICON_CHEVRON_DOWN, ICON_CLOSE, ICON_STOP, icon};
use super::timeline::{
    RowEnv, project_subagent_rows, render_row, subagent_icon_with_badge, truncate_display,
};
use super::tool_words::subagent_tokens_text;

/// sheet 的视图状态（打开的是哪个子代理、切换器 / Prompt 折叠、焦点与滚动）。
pub(super) struct SubagentSheetState {
    /// 打开着的子代理（Task 调用 id）。
    pub open: Option<String>,
    pub switcher_open: bool,
    pub prompt_expanded: bool,
    pub focus: FocusHandle,
    pub scroll: ScrollHandle,
    /// 点过 Stop、还没等到结果的 `task_id`（按钮显示「Stopping…」、不可再点）。
    pub stopping: HashSet<String>,
    return_focus: Option<FocusHandle>,
}

impl SubagentSheetState {
    pub fn new(cx: &mut App) -> Self {
        Self {
            open: None,
            switcher_open: false,
            prompt_expanded: false,
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            stopping: HashSet::new(),
            return_focus: None,
        }
    }

    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }
}

fn is_working(status: ToolStatus) -> bool {
    matches!(status, ToolStatus::Running | ToolStatus::WaitingApproval)
}

/// 副行里的状态词（orca `stateHeading`）。
fn state_word(status: ToolStatus) -> &'static str {
    match status {
        ToolStatus::Running => t("agentSession", "rosterStateRunning"),
        ToolStatus::WaitingApproval => t("agentSession", "subagentSheetNeedsYou"),
        ToolStatus::Completed => t("agentSession", "rosterStateDone"),
        ToolStatus::Failed | ToolStatus::Denied => t("agentSession", "rosterStateFailed"),
        ToolStatus::Interrupted => t("agentSession", "rosterStateStopped"),
    }
}

fn display_name(sub: &SubagentCallSummary) -> String {
    if sub.label.trim().is_empty() {
        t("agentSession", "subagentUnnamed").to_string()
    } else {
        sub.label.clone()
    }
}

/// Prompt 是否长到要折叠（超过折叠行数，或一行很长会折成多行）。
fn prompt_foldable(prompt: &str) -> bool {
    prompt.lines().count() > SUBAGENT_PROMPT_FOLD_LINES || prompt.chars().count() > 240
}

impl AgentSessionView {
    /// 打开（或切换到）某个子代理的 sheet。
    pub(super) fn open_subagent_sheet(
        &mut self,
        sub_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.find_bar_open {
            self.close_chat_find_bar(window, cx);
        }
        self.close_all_popovers();
        // 还在跑的子代理打开在它正在做的地方（orca：打开到它在做什么 / 它的结果）
        let running = self
            .snapshot(cx)
            .and_then(|st| all_subagents(&st).into_iter().find(|s| s.id == sub_id))
            .is_some_and(|s| is_working(s.status));
        let sheet = &mut self.subagent_sheet;
        if sheet.open.is_none() {
            sheet.return_focus = window.focused(cx);
        }
        sheet.open = Some(sub_id.to_string());
        sheet.switcher_open = false;
        sheet.prompt_expanded = false;
        sheet.scroll = ScrollHandle::new();
        if running {
            sheet.scroll.scroll_to_bottom();
        }
        sheet.focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn close_subagent_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sheet = &mut self.subagent_sheet;
        if sheet.open.take().is_none() {
            return;
        }
        sheet.switcher_open = false;
        match sheet.return_focus.take() {
            Some(handle) => handle.focus(window, cx),
            None => self.focus_composer(window, cx),
        }
        cx.notify();
    }

    /// 停掉一个子代理 / 后台任务（sheet 的 Stop、名册的逐行 Stop 与「Stop all」共用）。
    pub(super) fn stop_background_task(&mut self, task_id: String, cx: &mut Context<Self>) {
        if !self.subagent_sheet.stopping.insert(task_id.clone()) {
            return;
        }
        self.manager.stop_task(&self.id, task_id);
        cx.notify();
    }

    /// sheet 打开时的 Esc：先收切换器，再关 sheet。返回是否消费了这次按键。
    pub(super) fn subagent_sheet_escape(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.subagent_sheet.is_open() {
            return false;
        }
        if self.subagent_sheet.switcher_open {
            self.subagent_sheet.switcher_open = false;
            cx.notify();
        } else {
            self.close_subagent_sheet(window, cx);
        }
        true
    }

    /// 已经结束的任务不再算「停止中」（结果到了，按钮回到原样或消失）。
    pub(super) fn prune_stopping(&mut self, state: &AgentThreadState) {
        if self.subagent_sheet.stopping.is_empty() {
            return;
        }
        let live: HashSet<String> = mt_app_core::agent_session::collect_roster(state)
            .into_iter()
            .filter(|e| e.state.is_live())
            .filter_map(|e| e.stop_task_id)
            .collect();
        self.subagent_sheet.stopping.retain(|id| live.contains(id));
    }

    /// sheet 层（遮罩 + 面板）；没打开或子代理已不在（分页卸掉 / 回退删了）时 `None`。
    /// `shown` 是滑入进度（0 → 1）。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_subagent_sheet(
        &mut self,
        state: &AgentThreadState,
        env: &RowEnv<'_>,
        shown: f32,
        pane_height: f32,
        now_ms: i64,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let sub_id = self.subagent_sheet.open.clone()?;
        let Some(data) = project_subagent_rows(state, &sub_id, now_ms, &self.verified_file_paths)
        else {
            self.subagent_sheet.open = None;
            return None;
        };
        let tokens = env.tokens;
        let typo = env.typo;
        let height = subagent_sheet_height_px(pane_height);
        let offset = height * (1.0 - shown.clamp(0.0, 1.0));
        let view = cx.entity();
        let sub = &data.summary;
        let working = is_working(sub.status);
        let failed = matches!(sub.status, ToolStatus::Failed | ToolStatus::Denied);
        let everyone = all_subagents(state);
        let can_switch = everyone.len() > 1;
        let name = display_name(sub);

        // ── 头部 ──
        let elapsed_ms = if working {
            sub.started_at_ms
                .map(|s| now_ms.saturating_sub(s).max(0) as u64)
        } else {
            sub.duration_ms.or(sub.meta.total_duration_ms)
        };
        let subline: Vec<String> = std::iter::once(state_word(sub.status).to_string())
            .chain(elapsed_ms.filter(|&ms| ms > 0).map(format_tool_duration))
            .chain(sub.meta.model.clone())
            .chain(sub.meta.total_tokens.map(subagent_tokens_text))
            .collect();
        let stop_task = (working && !self.read_only())
            .then(|| sub.meta.task_id.clone())
            .flatten();
        let stopping = stop_task
            .as_ref()
            .is_some_and(|id| self.subagent_sheet.stopping.contains(id));
        let title_button = div()
            .id("subagent-sheet-title")
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(4.0))
            .px(px(4.0))
            .py(px(2.0))
            .rounded(px(6.0))
            .text_size(typo.body_size())
            .text_color(tokens.text_strong)
            .child(div().min_w_0().truncate().child(name.clone()))
            .when(can_switch, |el| {
                el.cursor_pointer()
                    .hover(move |s| s.bg(tokens.hover_bg))
                    .wave_rounded(px(6.0))
                    .tip(t("agentSession", "subagentSheetSwitch"))
                    .child(icon(ICON_CHEVRON_DOWN, 12.0, tokens.text_subtle))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.subagent_sheet.switcher_open = !this.subagent_sheet.switcher_open;
                        cx.notify();
                    }))
            });
        let role_chip = sub.meta.role.clone().map(|role| {
            div()
                .flex_none()
                .px(px(6.0))
                .py(px(1.0))
                .rounded(px(6.0))
                .bg(tokens.chip_bg)
                .text_size(typo.xs_size())
                .text_color(tokens.text_muted)
                .child(role)
        });
        let stop_button = stop_task.map(|task_id| {
            div()
                .id("subagent-sheet-stop")
                .flex_none()
                .flex()
                .items_center()
                .gap(px(4.0))
                .px(px(8.0))
                .h(px(24.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(tokens.border_card)
                .text_size(typo.xs_size())
                .text_color(if stopping {
                    tokens.text_subtle
                } else {
                    tokens.text_body
                })
                .child(icon(ICON_STOP, 10.0, tokens.text_subtle))
                .child(if stopping {
                    t("agentSession", "subagentSheetStopping")
                } else {
                    t("agentSession", "subagentSheetStop")
                })
                .when(!stopping, |el| {
                    el.cursor_pointer()
                        .hover(move |s| s.bg(tokens.hover_bg))
                        .wave_rounded(px(6.0))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.stop_background_task(task_id.clone(), cx);
                        }))
                })
        });
        let close_button = div()
            .id("subagent-sheet-close")
            .flex_none()
            .size(px(24.0))
            .rounded(px(6.0))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(move |s| s.bg(tokens.hover_bg))
            .wave_rounded(px(6.0))
            .tip(t("agentSession", "subagentSheetClose"))
            .child(icon(ICON_CLOSE, 14.0, tokens.text_muted))
            .on_click(cx.listener(|this, _, window, cx| this.close_subagent_sheet(window, cx)));
        let main_needs_you = !state.pending_interactions.is_empty();
        let header = div()
            .flex_none()
            .w_full()
            .px(px(16.0))
            .pt(px(12.0))
            .pb(px(8.0))
            .border_b_1()
            .border_color(tokens.border_soft)
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(subagent_icon_with_badge(working, failed, tokens))
                    .child(title_button)
                    .children(role_chip)
                    .child(div().flex_1())
                    .children(stop_button)
                    .child(close_button),
            )
            .child(
                div()
                    .pl(px(22.0))
                    .text_size(typo.xs_size())
                    .text_color(tokens.text_subtle)
                    .child(subline.join(" · ")),
            )
            .when(main_needs_you, |el| {
                el.child(
                    div()
                        .mt(px(6.0))
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .bg(ui::with_alpha(tokens.attention, 0.12))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .text_size(typo.xs_size())
                        .text_color(tokens.text_body)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(t("agentSession", "subagentSheetMainNeedsYou")),
                        )
                        .child(
                            div()
                                .id("subagent-sheet-back-to-chat")
                                .flex_none()
                                .px(px(8.0))
                                .py(px(2.0))
                                .rounded(px(6.0))
                                .cursor_pointer()
                                .text_color(tokens.link)
                                .hover(move |s| s.bg(tokens.hover_bg))
                                .wave_rounded(px(6.0))
                                .child(t("agentSession", "subagentSheetBackToChat"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.close_subagent_sheet(window, cx);
                                })),
                        ),
                )
            });

        // ── 正文：Prompt → 自己的时间线 → 结尾 ──
        let prompt_section = data.prompt.clone().map(|prompt| {
            let foldable = prompt_foldable(&prompt);
            let expanded = self.subagent_sheet.prompt_expanded;
            let fold_h = typo.body_size() * 1.6 * SUBAGENT_PROMPT_FOLD_LINES as f32;
            div()
                .w_full()
                .px(px(14.0))
                .py(px(10.0))
                .rounded(px(tokens.bubble_radius))
                .border_1()
                .border_color(tokens.user_bubble_border)
                .bg(tokens.user_bubble_bg)
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .text_size(typo.xs_size())
                        .text_color(tokens.text_muted)
                        .child(t("agentSession", "subagentSheetPrompt")),
                )
                .child(
                    div()
                        .w_full()
                        .text_size(typo.body_size())
                        .text_color(tokens.text_strong)
                        .when(foldable && !expanded, |el| {
                            el.max_h(fold_h).overflow_hidden()
                        })
                        .child(
                            TextView::markdown(
                                SharedString::from(format!("subagent-prompt-{sub_id}")),
                                SharedString::from(truncate_display(&prompt, 20_000)),
                            )
                            .style(env.text_style.clone())
                            .selectable(true),
                        ),
                )
                .when(foldable, |el| {
                    el.child(
                        div()
                            .id("subagent-sheet-prompt-fold")
                            .text_size(typo.xs_size())
                            .text_color(tokens.link)
                            .px(px(4.0))
                            .rounded(px(4.0))
                            .cursor_pointer()
                            .wave_rounded(px(4.0))
                            .child(if expanded {
                                t("agentSession", "collapseMessage")
                            } else {
                                t("agentSession", "expandMessage")
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.subagent_sheet.prompt_expanded =
                                    !this.subagent_sheet.prompt_expanded;
                                cx.notify();
                            })),
                    )
                })
        });
        let rows: Vec<AnyElement> = data
            .rows
            .iter()
            .enumerate()
            .map(|(ix, row)| render_row(row, ix, None, env, view.clone(), &mut *cx))
            .collect();
        let ending = data.ending.clone().map(|ending| match ending {
            SubagentEnding::Reply(text) | SubagentEnding::Error(text) => {
                let is_error = matches!(data.ending, Some(SubagentEnding::Error(_)));
                div()
                    .w_full()
                    .mt(px(12.0))
                    .pl(px(10.0))
                    .py(px(2.0))
                    .border_l_2()
                    .border_color(tokens.composer_border)
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(typo.xs_size())
                            .text_color(if is_error {
                                tokens.error
                            } else {
                                tokens.text_subtle
                            })
                            .child(if is_error {
                                t("agentSession", "subagentSheetFailedHeading")
                            } else {
                                t("agentSession", "subagentSheetResult")
                            }),
                    )
                    .child(
                        div()
                            .text_size(typo.body_size())
                            .text_color(tokens.text_body)
                            .child(
                                TextView::markdown(
                                    SharedString::from(format!("subagent-ending-{sub_id}")),
                                    SharedString::from(truncate_display(&text, 20_000)),
                                )
                                .style(env.text_style.clone())
                                .selectable(true),
                            ),
                    )
                    .into_any_element()
            }
            SubagentEnding::Aside(aside) => div()
                .w_full()
                .mt(px(12.0))
                .text_size(typo.xs_size())
                .text_color(tokens.text_subtle)
                .child(match aside {
                    SubagentAside::NoSteps => t("agentSession", "subagentNoSteps"),
                    SubagentAside::Stopped => t("agentSession", "subagentSheetStoppedAside"),
                    SubagentAside::NoReply => t("agentSession", "subagentNoReply"),
                })
                .into_any_element(),
        });
        // 还在跑、上一帧贴着底：新内容进来跟着滚到底；往上翻过就不抢（B6 遗留风险）
        {
            let scroll = &self.subagent_sheet.scroll;
            let scrolled = -f32::from(scroll.offset().y);
            let max = f32::from(scroll.max_offset().y);
            if mt_app_core::agent_session::sheet_follows_tail(working, scrolled, max) {
                scroll.scroll_to_bottom();
            }
        }
        let body = div()
            .id("subagent-sheet-body")
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.subagent_sheet.scroll)
            .child(
                div()
                    .w_full()
                    .pt(px(12.0))
                    .pb(px(24.0))
                    .flex()
                    .flex_col()
                    .children(prompt_section.map(|el| {
                        super::timeline::centered(typo, el.mb(px(8.0))).into_any_element()
                    }))
                    .children(rows)
                    .children(
                        ending.map(|el| super::timeline::centered(typo, el).into_any_element()),
                    ),
            );

        // ── 切换器（orca 头部下拉：会话里所有子代理，带状态徽标）──
        let switcher = (self.subagent_sheet.switcher_open && can_switch).then(|| {
            div()
                .id("subagent-sheet-switcher")
                .absolute()
                .top(px(44.0))
                .left(px(40.0))
                .w(px(320.0))
                .max_h(px(280.0))
                .overflow_y_scroll()
                .occlude()
                .p(px(4.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(tokens.border_card)
                .bg(tokens.popover_bg)
                .shadow_lg()
                .flex()
                .flex_col()
                .children(everyone.iter().map(|other| {
                    let id = other.id.clone();
                    let current = other.id == sub_id;
                    div()
                        .id(SharedString::from(format!("subagent-switch-{}", other.id)))
                        .w_full()
                        .h(px(28.0))
                        .px(px(8.0))
                        .rounded(px(6.0))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .cursor_pointer()
                        .when(current, |el| el.bg(tokens.hover_bg))
                        .hover(move |s| s.bg(tokens.hover_bg))
                        .wave_rounded(px(6.0))
                        .text_size(typo.xs_size())
                        .child(subagent_icon_with_badge(
                            is_working(other.status),
                            matches!(other.status, ToolStatus::Failed | ToolStatus::Denied),
                            tokens,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(tokens.text_body)
                                .child(display_name(other)),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_color(tokens.text_subtle)
                                .child(state_word(other.status)),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_subagent_sheet(&id, window, cx);
                        }))
                }))
        });

        let panel = div()
            .id("subagent-sheet-panel")
            .absolute()
            .left_0()
            .right_0()
            .bottom(px(-offset))
            .h(px(height))
            .track_focus(&self.subagent_sheet.focus)
            .rounded_t(px(14.0))
            .border_t_1()
            .border_color(tokens.border_card)
            .bg(tokens.sheet_bg)
            .shadow_lg()
            .flex()
            .flex_col()
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(header)
            .child(body)
            .children(switcher);

        Some(
            div()
                .id("subagent-sheet-layer")
                .absolute()
                .inset_0()
                .occlude()
                .child(
                    div()
                        .id("subagent-sheet-scrim")
                        .absolute()
                        .inset_0()
                        .bg(ui::with_alpha(gpui::black(), 0.35 * shown.clamp(0.0, 1.0)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                cx.stop_propagation();
                                this.close_subagent_sheet(window, cx);
                            }),
                        ),
                )
                .child(panel)
                .into_any_element(),
        )
    }
}

/// 滑入动画的过渡策略（orca 220ms ease-out）。
pub(super) fn sheet_transition() -> gpui_base::motion::Transition {
    gpui_base::motion::Transition::new(Duration::from_millis(SUBAGENT_SHEET_ENTER_MS))
}
