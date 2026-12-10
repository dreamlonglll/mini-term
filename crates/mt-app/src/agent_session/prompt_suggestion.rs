//! 提示建议（R1#42，orca `NativeChatComposerField` 的 `placeholderSuggestion` +
//! `native-chat-prompt-suggestion-accept.ts` + `NativeChatPromptSuggestionBadge`）：会话闲着、输入框空着
//! 时把 agent 猜的下一句当占位显示，Tab / → 接受（像打字一样填进草稿，不发送），也可以点右上角的
//! Tab 键帽。纯判断在 `mt_app_core::agent_session::prompt_suggestion`。
//!
//! 与 orca 的差异：orca 的 Tab 键帽紧跟在占位文字末尾（隐形占位文字撑位）；GPUI 的文本没有行内
//! 元素，这里把键帽放在编辑区右上角，编辑区右侧让出键帽的宽度，占位文字不会压到它下面。

use gpui::{
    AnyElement, ClickEvent, Context, EntityInputHandler as _, InteractiveElement, IntoElement,
    ParentElement, StatefulInteractiveElement, Styled, Window, div, px,
};
use mt_app_core::agent_session::{AgentThreadState, SuggestionGate, visible_prompt_suggestion};
use mt_ui::tooltip::TooltipExt as _;

use crate::i18n::t;

use super::AgentSessionView;
use super::theme::{ChatTokens, ChatTypography};

/// 键帽在编辑区里占的宽度（编辑区右侧据此让位）。
pub(super) const SUGGESTION_BADGE_RESERVE_PX: f32 = 40.0;

impl AgentSessionView {
    /// 现在该显示的建议（只有空输入框、会话闲着、没有补全菜单 / Goal 模式 / 排队编辑时）。
    pub(super) fn visible_prompt_suggestion(
        &self,
        state: &AgentThreadState,
        cx: &gpui::App,
    ) -> Option<String> {
        let gate = SuggestionGate {
            enabled: self.store.read(cx).chat_prompt_suggestions(),
            draft_empty: self.composer_input.read(cx).value().is_empty(),
            has_attachments: !self.attachments.is_empty(),
            goal_mode: self.aux.goal_mode,
            editing_queued: self.editing_queued.is_some(),
            completion_open: self.completion.is_some(),
        };
        visible_prompt_suggestion(state, gate).map(str::to_string)
    }

    /// 接受当前显示的建议：填进空草稿（像打字一样，不发送）。输入法组字中、没有建议时返回 `false`，
    /// 按键照常。
    pub(super) fn try_accept_prompt_suggestion(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(state) = self.snapshot(cx) else {
            return false;
        };
        let Some(text) = self.visible_prompt_suggestion(&state, cx) else {
            return false;
        };
        let composing = self
            .composer_input
            .update(cx, |inp, cx| inp.marked_text_range(window, cx))
            .is_some();
        if composing {
            return false;
        }
        self.focus_composer(window, cx);
        self.composer_input.update(cx, |inp, cx| {
            inp.set_selected_range(0..0, cx);
            inp.replace(text, window, cx);
        });
        self.schedule_draft_save(cx);
        cx.notify();
        true
    }
}

/// 编辑区右上角的 Tab 键帽（点它 = 按 Tab）。
pub(super) fn render_prompt_suggestion_badge(
    tokens: ChatTokens,
    typo: ChatTypography,
    cx: &mut Context<AgentSessionView>,
) -> AnyElement {
    div()
        .id("agent-prompt-suggestion-accept")
        .debug_selector(|| "agent-prompt-suggestion-accept".into())
        .absolute()
        .top(px(4.0))
        .right(px(8.0))
        .h(px(18.0))
        .px(px(5.0))
        .rounded(px(4.0))
        .border_1()
        .border_color(tokens.composer_border)
        .flex()
        .items_center()
        .text_size(typo.xs_size())
        .text_color(tokens.text_subtle)
        .opacity(0.8)
        .cursor_pointer()
        .hover(|s| s.opacity(1.0))
        .tip(t("agentSession", "promptSuggestionAccept"))
        .child("Tab")
        .on_click(cx.listener(|this, ev: &ClickEvent, window, cx| {
            if ev.click_count() > 1 {
                return;
            }
            this.try_accept_prompt_suggestion(window, cx);
        }))
        .into_any_element()
}
