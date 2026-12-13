//! 侧聊 `/side 问题` / `/btw 问题`（R1#46，orca `useNativeChatSideChatCommand` +
//! `useNativeChatSideChat`）：从最新一条已结束的回复分叉出新会话（复用 B5 的分叉），开在本会话
//! 右侧新分出的一格里，问题发到分叉里；本会话不动。草稿等问题发出去才清。
//!
//! - 只带文字：草稿里有附件 / 文件 pill 时拒绝并提示；
//! - 还没有可分叉的回复：「Available after the first reply.」；回复正在跑、之前也没有已结束的：
//!   「Available when this reply finishes.」；已经在分叉中：「Forking this chat…」；
//! - 菜单里选中 `/side`、`/btw` 只补全成 `/side `，发送才执行。

use std::sync::Arc;

use gpui::{Context, Window};
use mt_app_core::agent_session::{
    AgentRunStatus, ComposerDraft, ComposerNoticeKind, ComposerSubmission, ForkCommandTarget,
    fork_command_target,
};

use crate::i18n::{t, tr};
use crate::notify::ToastKind;

use super::AgentSessionView;

impl AgentSessionView {
    /// 发送一条侧聊命令。`question` 为空时只开侧聊、不发问题。
    pub(super) fn run_side_chat(
        &mut self,
        question: String,
        draft: ComposerDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !draft.tokens.is_empty() || !draft.attachments.is_empty() || !self.attachments.is_empty()
        {
            self.push_composer_notice(
                ComposerNoticeKind::CommandError,
                t("agentSession", "sideChatTextOnly").to_string(),
                cx,
            );
            return;
        }
        if self.fork_pending.is_some() {
            self.push_composer_notice(
                ComposerNoticeKind::CommandError,
                t("agentSession", "forkPending").to_string(),
                cx,
            );
            return;
        }
        let Some(state) = self.snapshot(cx) else {
            return;
        };
        let working = matches!(
            state.status,
            AgentRunStatus::Working | AgentRunStatus::Connecting | AgentRunStatus::Stopping
        );
        let through = match fork_command_target(&state, working) {
            ForkCommandTarget::Through(seq) => seq,
            ForkCommandTarget::Busy => {
                self.push_composer_notice(
                    ComposerNoticeKind::CommandError,
                    t("agentSession", "sideChatReplyRunning").to_string(),
                    cx,
                );
                return;
            }
            ForkCommandTarget::Nothing => {
                self.push_composer_notice(
                    ComposerNoticeKind::CommandError,
                    t("agentSession", "sideChatNoReply").to_string(),
                    cx,
                );
                return;
            }
        };
        self.fork_pending = Some(through);
        self.composer_notices
            .clear_kind(ComposerNoticeKind::CommandError);
        cx.notify();
        let submitted = self.composer_input.read(cx).value().to_string();
        let agent = state.driver.label();
        let mgr = Arc::clone(&self.manager);
        let sid = self.id.clone();
        let bg = cx
            .background_executor()
            .spawn(async move { mgr.fork_session(&sid, through) });
        cx.spawn_in(window, async move |this, cx| {
            let outcome = bg.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.fork_pending = None;
                match outcome {
                    Ok(forked) => {
                        let anchor = this.id.tracker_id();
                        this.store.update(cx, |store, cx| {
                            store.open_agent_pane_beside(
                                &forked.project_id,
                                forked.id.clone(),
                                &anchor,
                                window,
                                cx,
                            );
                        });
                        crate::workbench_area::activate_terminal_page(window, cx);
                        if !question.is_empty() {
                            this.manager.send_submission(
                                &forked.id,
                                ComposerSubmission {
                                    text: question,
                                    ..ComposerSubmission::default()
                                },
                            );
                        }
                        // 问题发出去了：草稿没动过就清掉（等分叉期间接着写的不丢）
                        if this.composer_input.read(cx).value() == submitted.as_str() {
                            this.completion = None;
                            this.dismissed_trigger_key = None;
                            this.draft_save_task = None;
                            this.composer_input.update(cx, |input, cx| {
                                input.set_value(String::new(), window, cx);
                            });
                            this.sync_composer_text_after_set_value(true, cx);
                            this.manager.clear_draft(&this.id);
                            this.composer_notices.on_draft_cleared();
                        }
                    }
                    Err(err) => {
                        tracing::warn!(error = %format!("{err:#}"), "侧聊分叉失败");
                        this.toast(
                            ToastKind::Error,
                            tr!("agentSession", "forkFailed", agent = agent),
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}
