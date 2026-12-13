//! 异步提问卡（R4#22，orca `NativeChatStructuredAsyncQuestion`）：Codex 的
//! `request_user_input_async` 不挡输入框——卡片浮在输入框上方，点选项后「发送回答」发出
//! `> 问题\n\n答案`，直接在输入框里回复也算答了（归约器在用户消息送达时收起提问）；「跳过」只收起。
//!
//! 纯逻辑（解析、答复写法、排队引用时藏起）在 `mt_app_core::agent_session::async_questions`。

use gpui::{
    AnyElement, ClickEvent, Context, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder as _, px,
};
use mt_app_core::agent_session::{
    AgentRunStatus, AgentThreadState, AsyncQuestion, ComposerSubmission, FollowUpBehavior,
    format_async_answers, running_send_behavior, visible_async_questions,
};

use crate::i18n::{t, tr};
use crate::ui;
use mt_ui::wave::WaveExt as _;

use super::AgentSessionView;
use super::icons::{ICON_MESSAGE_QUESTION, icon};
use super::theme::{ChatTokens, ChatTypography};

/// 卡片上平铺的一道题：(所属消息 id, 题号, 题)。
fn shown_questions(state: &AgentThreadState) -> Vec<(String, usize, AsyncQuestion)> {
    let queued: Vec<&str> = state
        .queued_prompts
        .iter()
        .map(|q| q.text.as_str())
        .collect();
    visible_async_questions(&state.async_questions, &queued)
        .into_iter()
        .flat_map(|set| {
            set.questions
                .iter()
                .enumerate()
                .map(|(i, q)| (set.item_id.clone(), i, q.clone()))
        })
        .collect()
}

impl AgentSessionView {
    fn async_pick(&self, item_id: &str, question: usize) -> Option<usize> {
        self.aux
            .async_picks
            .get(&(item_id.to_string(), question))
            .copied()
    }

    /// 点一个选项：单选，再点一次取消。
    pub(super) fn toggle_async_pick(
        &mut self,
        item_id: String,
        question: usize,
        option: usize,
        cx: &mut Context<Self>,
    ) {
        let key = (item_id, question);
        if self.aux.async_picks.get(&key) == Some(&option) {
            self.aux.async_picks.remove(&key);
        } else {
            self.aux.async_picks.insert(key, option);
        }
        cx.notify();
    }

    /// 「发送回答」：拼成 `> 问题\n\n答案` 按普通消息发出（运行中按跟进方式插话或排队），然后收起卡片。
    pub(super) fn send_async_answers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.snapshot(cx) else {
            return;
        };
        let shown = shown_questions(&state);
        let questions: Vec<&AsyncQuestion> = shown.iter().map(|(_, _, q)| q).collect();
        let picks: Vec<Option<usize>> = shown
            .iter()
            .map(|(item, i, _)| self.async_pick(item, *i))
            .collect();
        let text = format_async_answers(&questions, &picks);
        if text.is_empty() {
            return;
        }
        let enter_to_queue = self.store.read(cx).chat_enter_to_queue();
        let steer = state.status == AgentRunStatus::Working
            && running_send_behavior(state.status, enter_to_queue, false)
                == FollowUpBehavior::Steer;
        let mgr = self.store.read(cx).agent_manager();
        let route = mgr.send_submission(
            &self.id,
            ComposerSubmission {
                text,
                steer,
                ..ComposerSubmission::default()
            },
        );
        mgr.dismiss_async_questions(&self.id);
        self.aux.async_picks.clear();
        self.refresh_rows_now(cx);
        self.follow_own_send(route, cx);
        self.focus_composer(window, cx);
    }

    pub(super) fn skip_async_questions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mgr = self.store.read(cx).agent_manager();
        mgr.dismiss_async_questions(&self.id);
        self.aux.async_picks.clear();
        self.refresh_rows_now(cx);
        self.focus_composer(window, cx);
    }

    /// 异步提问卡；没有待答提问（或都被排队里的答复引用了）时不出。
    pub(super) fn render_async_question_card(
        &self,
        state: &AgentThreadState,
        tokens: ChatTokens,
        typo: ChatTypography,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let shown = shown_questions(state);
        if shown.is_empty() {
            return None;
        }
        let gutter_x = super::composer::composer_gutter_x(self.panel_width_px);
        let any_picked = shown
            .iter()
            .any(|(item, i, _)| self.async_pick(item, *i).is_some());

        let header = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(icon(ICON_MESSAGE_QUESTION, 14.0, tokens.text_muted))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_color(tokens.text_strong)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(tr!(
                                "agentSession",
                                "asyncQuestionTitle",
                                agent = state.driver.label()
                            )),
                    )
                    .child(
                        div()
                            .text_size(typo.xxs_size())
                            .text_color(tokens.text_subtle)
                            .child(t("agentSession", "asyncQuestionHint")),
                    ),
            )
            .child(
                div()
                    .id("agent-async-question-skip")
                    .debug_selector(|| "agent-async-question-skip".into())
                    .flex_none()
                    .h(px(24.0))
                    .px(px(8.0))
                    .rounded(px(6.0))
                    .flex()
                    .items_center()
                    .text_color(tokens.text_muted)
                    .cursor_pointer()
                    .hover(move |s| s.bg(tokens.hover_bg).text_color(tokens.text_strong))
                    .wave_rounded(px(6.0))
                    .child(t("agentSession", "asyncQuestionSkip"))
                    .on_click(cx.listener(|this, ev: &ClickEvent, window, cx| {
                        if ev.click_count() > 1 {
                            return;
                        }
                        this.skip_async_questions(window, cx);
                    })),
            );

        let rows = shown
            .iter()
            .enumerate()
            .map(|(row_ix, (item_id, q_ix, question))| {
                let picked = self.async_pick(item_id, *q_ix);
                let options = question.options.iter().enumerate().map(|(opt_ix, label)| {
                    let selected = picked == Some(opt_ix);
                    let item = item_id.clone();
                    let q = *q_ix;
                    div()
                        .id(("agent-async-option", row_ix * 64 + opt_ix))
                        .debug_selector(move || format!("agent-async-option-{row_ix}-{opt_ix}"))
                        .min_h(px(24.0))
                        .min_w_0()
                        .max_w_full()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(6.0))
                        .border_1()
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .wave_rounded(px(6.0))
                        .when(selected, |el| {
                            el.border_color(tokens.accent)
                                .bg(ui::with_alpha(tokens.accent, 0.12))
                                .text_color(tokens.text_strong)
                        })
                        .when(!selected, |el| {
                            el.border_color(tokens.border_card)
                                .text_color(tokens.text_body)
                                .hover(move |s| s.bg(tokens.hover_bg))
                        })
                        .child(
                            div()
                                .min_w_0()
                                .max_w_full()
                                .whitespace_normal()
                                .child(label.clone()),
                        )
                        .on_click(cx.listener(move |this, ev: &ClickEvent, _window, cx| {
                            if ev.click_count() > 1 {
                                return;
                            }
                            this.toggle_async_pick(item.clone(), q, opt_ix, cx);
                        }))
                });
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .w_full()
                            .whitespace_normal()
                            .text_color(tokens.text_body)
                            .child(question.title.clone()),
                    )
                    .when(!question.options.is_empty(), |el| {
                        el.child(
                            div()
                                .w_full()
                                .flex()
                                .flex_wrap()
                                .gap(px(4.0))
                                .children(options),
                        )
                    })
            });

        let send_btn = div()
            .id("agent-async-question-send")
            .debug_selector(|| "agent-async-question-send".into())
            .flex_none()
            .h(px(24.0))
            .px(px(10.0))
            .rounded(px(6.0))
            .flex()
            .items_center()
            .when(any_picked, |el| {
                el.bg(tokens.accent)
                    .text_color(tokens.primary_fg)
                    .cursor_pointer()
                    .hover(move |s| s.bg(tokens.primary_hover))
                    .wave_tint(px(6.0), tokens.primary_fg)
                    .on_click(cx.listener(|this, ev: &ClickEvent, window, cx| {
                        if ev.click_count() > 1 {
                            return;
                        }
                        this.send_async_answers(window, cx);
                    }))
            })
            .when(!any_picked, |el| {
                el.bg(ui::with_alpha(tokens.text_strong, 0.12))
                    .text_color(tokens.text_muted)
            })
            .child(t("agentSession", "asyncQuestionSend"));

        let mut card = div()
            .id("agent-async-question-card")
            .debug_selector(|| "agent-async-question-card".into())
            .w_full()
            .p(px(10.0))
            .rounded(px(tokens.card_radius))
            .bg(tokens.composer_bg)
            .border_1()
            .border_color(tokens.border_card)
            .when(tokens.shadow_strength > 0.05, |el| el.shadow_xs())
            .text_size(typo.xs_size())
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(header)
            .child(
                div()
                    .id("agent-async-question-list")
                    .w_full()
                    .max_h(px(220.0))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .children(rows),
            )
            .child(div().flex().justify_end().child(send_btn));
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
