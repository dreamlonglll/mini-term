//! 提示建议（R1#42，orca `NativeChatComposerField` 的 `placeholderSuggestion` +
//! `native-chat-prompt-suggestion-accept.ts` + `NativeChatPromptSuggestionBadge`）：会话闲着、输入框空着
//! 时把 agent 猜的下一句当占位显示，Tab / → 接受（像打字一样填进草稿，不发送）。纯判断在
//! `mt_app_core::agent_session::prompt_suggestion`。
//!
//! 与 orca 的差异：orca 在占位文字末尾跟一个 Tab 键帽；这里不画键帽（用户拍板去掉），只认键盘接受。

use gpui::{Context, EntityInputHandler as _, Window};
use mt_app_core::agent_session::{AgentThreadState, SuggestionGate, visible_prompt_suggestion};

use super::AgentSessionView;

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
