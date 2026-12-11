//! 排队消息的纯逻辑：按稳定 id 定位、编辑租约与回合收尾的自动冲刷。
//!
//! 对照 orca（`main/native-chat/agent-session-journal/queued-messages/queued-message-pause.ts`
//! 的 `nextSendableQueuedCard` 与 `queued-message-edit-leases.ts`）：
//! - 编辑中的那条**不会被自动发出**：冲刷按顺序走到它时停住（屏障），既不发它、也不越过它发后面的；
//! - 编辑结束（保存 / 取消）放开租约，若此前有一次冲刷被它挡下，就补发队首；
//! - 保存是「比较后写入」：编辑期间这条被发走 / 删掉了，或内容被别处改过，都不写，交给调用方
//!   把编辑内容退回输入框（「…Your edit is in the chat box.」）。

use super::image_refs::{local_image_count, renumber_sent_image_prompt_markers};
use super::model::{
    AgentRunStatus, AgentThreadState, ComposerSubmission, MessageAttachment, QueuedPrompt,
};

/// 保存排队消息编辑的结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueuedEditOutcome {
    /// 已按 id 写回原位（顺序与 id 不变）。
    Saved,
    /// 编辑成了空内容，这条已从队列里移除。
    Removed,
    /// 编辑期间这条被别处改过：没写，编辑内容应退回输入框。
    Changed,
    /// 编辑期间这条已经发走或被删掉：没写，编辑内容应退回输入框。
    Gone,
}

/// 「Send all」发不了的原因（orca `QueuedMessages` 卡头 Send all 的禁用说明）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendAllBlock {
    /// 「Wait for the agent to finish before sending the queue.」
    AgentBusy,
    /// 「Answer the pending request before sending the queue.」
    PendingRequest,
    /// 「Finish editing the queued message before sending the queue.」
    Editing,
    /// 「Queued slash commands must be sent on their own.」
    SlashCommand,
}

impl AgentThreadState {
    /// 「Send all」此刻能不能用（队列不足两条时卡头不显示按钮，由调用方判）。
    pub fn send_all_block(&self) -> Option<SendAllBlock> {
        if matches!(
            self.status,
            AgentRunStatus::Working | AgentRunStatus::Stopping | AgentRunStatus::Connecting
        ) {
            return Some(SendAllBlock::AgentBusy);
        }
        if !self.pending_interactions.is_empty() {
            return Some(SendAllBlock::PendingRequest);
        }
        if self.queue_edit_hold.is_some() {
            return Some(SendAllBlock::Editing);
        }
        if self
            .queued_prompts
            .iter()
            .any(|q| q.text.trim_start().starts_with('/'))
        {
            return Some(SendAllBlock::SlashCommand);
        }
        None
    }

    /// 「Send all」：把整个队列按顺序合成一条取出（正文空行隔开、附件按序去重、回复引用取第一条
    /// 带引用的），队列清空、暂停解除。每条正文里的 `[Image #k]` 改成它的图在合并后的序号
    /// （orca `remapSentImagePromptMarkers`）。发不了或不足两条时什么都不动、返回 `None`。
    pub fn take_all_queued_merged(&mut self) -> Option<ComposerSubmission> {
        if self.queued_prompts.len() < 2 || self.send_all_block().is_some() {
            return None;
        }
        let items = std::mem::take(&mut self.queued_prompts);
        self.queue_paused = false;
        self.queue_drain_blocked = false;
        let mut merged = ComposerSubmission::default();
        let mut texts: Vec<String> = Vec::new();
        for item in items {
            let sub = item.submission;
            let mut positions: Vec<usize> = Vec::new();
            for att in sub.attachments {
                let at = match merged.attachments.iter().position(|a| a == &att) {
                    Some(at) => at,
                    None => {
                        merged.attachments.push(att);
                        merged.attachments.len() - 1
                    }
                };
                if matches!(merged.attachments[at], MessageAttachment::LocalImage { .. }) {
                    positions.push(local_image_count(&merged.attachments[..=at]));
                }
            }
            let text = renumber_sent_image_prompt_markers(sub.text.trim(), &positions);
            if !text.is_empty() {
                texts.push(text);
            }
            if merged.reply_to.is_none() {
                merged.reply_to = sub.reply_to;
            }
        }
        merged.text = texts.join("\n\n");
        Some(merged)
    }

    /// 入队一条消息，返回它的稳定 id。
    pub fn enqueue_prompt(&mut self, submission: ComposerSubmission) -> u64 {
        let id = self.next_queue_id;
        self.next_queue_id = self.next_queue_id.wrapping_add(1);
        self.queued_prompts.push(QueuedPrompt { id, submission });
        id
    }

    /// 按 id 找排队消息的当前下标。
    pub fn queued_index(&self, id: u64) -> Option<usize> {
        self.queued_prompts.iter().position(|q| q.id == id)
    }

    /// 按 id 取出（移除）一条排队消息；被编辑租约持有的那条一并放开租约。
    pub fn take_queued(&mut self, id: u64) -> Option<QueuedPrompt> {
        let idx = self.queued_index(id)?;
        if self.queue_edit_hold == Some(id) {
            self.queue_edit_hold = None;
        }
        let item = self.queued_prompts.remove(idx);
        if self.queued_prompts.is_empty() {
            self.queue_paused = false;
            self.queue_drain_blocked = false;
        }
        Some(item)
    }

    /// 回合收尾时自动冲刷队首：暂停中、队列空、或队首正被编辑（屏障）时返回 `None`。
    /// 被编辑租约挡下时记一笔，租约放开时由 [`Self::release_queued_hold`] 补发。
    pub fn take_next_queued(&mut self) -> Option<ComposerSubmission> {
        if self.queue_paused {
            return None;
        }
        let head = self.queued_prompts.first()?;
        if self.queue_edit_hold == Some(head.id) {
            self.queue_drain_blocked = true;
            return None;
        }
        self.queue_drain_blocked = false;
        let mut item = self.queued_prompts.remove(0);
        item.submission.steer = false;
        Some(item.submission)
    }

    /// 开始编辑一条排队消息：拿编辑租约。这条已经不在队列里时返回 `None`（已发走 / 已删除），
    /// 否则返回它此刻的内容，供保存时比较。
    pub fn hold_queued_for_edit(&mut self, id: u64) -> Option<ComposerSubmission> {
        let idx = self.queued_index(id)?;
        self.queue_edit_hold = Some(id);
        Some(self.queued_prompts[idx].submission.clone())
    }

    /// 放开编辑租约（取消编辑）。返回放开后该补发的队首：此前有一次冲刷被这条挡下、
    /// 且会话已空闲时才有。
    pub fn release_queued_hold(&mut self, id: u64) -> Option<ComposerSubmission> {
        if self.queue_edit_hold != Some(id) {
            return None;
        }
        self.queue_edit_hold = None;
        self.drain_after_release()
    }

    /// 保存编辑：比较后写入并放开租约。`expected` 是开始编辑时这条的内容。
    /// 第二项是放开租约后该补发的队首（同 [`Self::release_queued_hold`]）。
    pub fn save_queued_edit(
        &mut self,
        id: u64,
        expected: &ComposerSubmission,
        mut edited: ComposerSubmission,
    ) -> (QueuedEditOutcome, Option<ComposerSubmission>) {
        if self.queue_edit_hold == Some(id) {
            self.queue_edit_hold = None;
        }
        let outcome = match self.queued_index(id) {
            None => QueuedEditOutcome::Gone,
            Some(idx) if !self.queued_prompts[idx].submission.same_content(expected) => {
                QueuedEditOutcome::Changed
            }
            Some(_) if edited.is_blank() => {
                self.take_queued(id);
                QueuedEditOutcome::Removed
            }
            Some(idx) => {
                edited.steer = false;
                self.queued_prompts[idx].submission = edited;
                QueuedEditOutcome::Saved
            }
        };
        (outcome, self.drain_after_release())
    }

    /// 「打断并发送」（orca `Interrupt & send`）：把这条挪到队首、记下「回合一被打断就发它」，
    /// 并解除暂停（用户明确要立刻发这条）。返回是否还要发打断请求（已在停止中就不用再发）；
    /// 这条不在队列里时什么都不做、返回 `None`。
    pub fn mark_send_after_interrupt(&mut self, id: u64) -> Option<bool> {
        let idx = self.queued_index(id)?;
        let item = self.queued_prompts.remove(idx);
        self.queued_prompts.insert(0, item);
        self.queue_paused = false;
        self.send_after_interrupt = Some(id);
        Some(self.status == AgentRunStatus::Working)
    }

    /// 回合收尾：被打断且有一条「打断并发送」在等，就把它挪到队首、返回 `true`（调用方冲刷
    /// 队首）；无论哪种收尾，标记都清掉（正常完成本来就会冲刷队首；失败暂停时留在队里等用户处理）。
    pub fn settle_send_after_interrupt(&mut self, interrupted: bool) -> bool {
        let Some(id) = self.send_after_interrupt.take() else {
            return false;
        };
        if !interrupted {
            return false;
        }
        let Some(idx) = self.queued_index(id) else {
            return false;
        };
        let item = self.queued_prompts.remove(idx);
        self.queued_prompts.insert(0, item);
        self.queue_paused = false;
        true
    }

    /// 此前有一次冲刷被编辑租约挡下、而现在挡路的那条已经不在（删除 / 立即发送）或租约已放开、
    /// 且会话空闲时，取出该补发的队首；否则 `None`。
    pub fn drain_after_release(&mut self) -> Option<ComposerSubmission> {
        if !std::mem::take(&mut self.queue_drain_blocked) {
            return None;
        }
        if !matches!(self.status, AgentRunStatus::Idle) {
            return None;
        }
        self.take_next_queued()
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::agent_session::{AgentDriverKind, AgentSessionId};

    fn state() -> AgentThreadState {
        let mut st = AgentThreadState::new(
            AgentSessionId("s".into()),
            "p".into(),
            AgentDriverKind::CodexAppServer,
            PathBuf::from("."),
            None,
            0,
        );
        st.status = AgentRunStatus::Working;
        st
    }

    fn sub(text: &str) -> ComposerSubmission {
        ComposerSubmission {
            text: text.into(),
            ..Default::default()
        }
    }

    /// Send all（R2#20）：运行中 / 有待处理请求 / 编辑中 / 含斜杠命令时发不了；能发时整队合成一条，
    /// 正文空行隔开，队列清空。
    #[test]
    fn send_all_merges_the_whole_queue_only_when_idle() {
        let mut st = state();
        st.enqueue_prompt(sub("A"));
        let b = st.enqueue_prompt(sub("B"));
        assert_eq!(st.send_all_block(), Some(SendAllBlock::AgentBusy));
        assert!(st.take_all_queued_merged().is_none());
        st.status = AgentRunStatus::Idle;
        st.hold_queued_for_edit(b);
        assert_eq!(st.send_all_block(), Some(SendAllBlock::Editing));
        st.release_queued_hold(b);
        let c = st.enqueue_prompt(sub("/compact"));
        assert_eq!(st.send_all_block(), Some(SendAllBlock::SlashCommand));
        st.take_queued(c);
        assert_eq!(st.send_all_block(), None);
        let merged = st.take_all_queued_merged().expect("idle queue merges");
        assert_eq!(merged.text, "A\n\nB");
        assert!(st.queued_prompts.is_empty());
        // 只剩一条时不合并
        st.enqueue_prompt(sub("solo"));
        assert!(st.take_all_queued_merged().is_none());
    }

    /// Send all 合并带图的排队消息：后面那条的 `[Image #k]` 改成它的图在合并后的序号，
    /// 两条都带的同一张图只发一次、两边的标记都指向它（R1#18）。
    #[test]
    fn send_all_renumbers_each_messages_image_markers() {
        let img = |p: &str| MessageAttachment::LocalImage {
            path: p.into(),
            name: String::new(),
        };
        let file = MessageAttachment::FileMention {
            path: "/w/a.rs".into(),
            display: "a.rs".into(),
        };
        let mut st = state();
        st.enqueue_prompt(ComposerSubmission {
            text: "[Image #1] 第一张".into(),
            attachments: vec![file.clone(), img("/a.png")],
            ..Default::default()
        });
        st.enqueue_prompt(ComposerSubmission {
            text: "[Image #1] 和 [Image #2] 对比，`[Image #1]` 原样".into(),
            attachments: vec![img("/b.png"), img("/a.png")],
            ..Default::default()
        });
        st.status = AgentRunStatus::Idle;
        let merged = st.take_all_queued_merged().expect("idle queue merges");
        assert_eq!(
            merged.text,
            "[Image #1] 第一张\n\n[Image #2] 和 [Image #1] 对比，`[Image #1]` 原样"
        );
        assert_eq!(merged.attachments, vec![file, img("/a.png"), img("/b.png")]);
    }

    #[test]
    fn ids_are_stable_while_the_head_is_flushed() {
        let mut st = state();
        let a = st.enqueue_prompt(sub("A"));
        let b = st.enqueue_prompt(sub("B"));
        assert_ne!(a, b);
        assert_eq!(st.queued_index(b), Some(1));
        assert_eq!(st.take_next_queued().map(|s| s.text), Some("A".into()));
        // 队首发走后下标前移，但 id 还指着同一条
        assert_eq!(st.queued_index(b), Some(0));
        assert_eq!(st.queued_index(a), None);
    }

    #[test]
    fn the_message_being_edited_is_a_barrier_for_the_automatic_flush() {
        let mut st = state();
        let a = st.enqueue_prompt(sub("A"));
        st.enqueue_prompt(sub("B"));
        let before = st.hold_queued_for_edit(a).expect("A 还在队列里");
        assert_eq!(before.text, "A");
        // 回合收尾：队首正被编辑，不发它，也不越过它发 B
        assert!(st.take_next_queued().is_none());
        assert_eq!(st.queued_prompts.len(), 2);
        assert!(st.queue_drain_blocked);

        // 保存后放开租约；会话已空闲，补发的是改过的那条
        st.status = AgentRunStatus::Idle;
        let (outcome, next) = st.save_queued_edit(a, &before, sub("A2"));
        assert_eq!(outcome, QueuedEditOutcome::Saved);
        assert_eq!(next.map(|s| s.text), Some("A2".into()));
        assert_eq!(st.queued_prompts.len(), 1);
        assert_eq!(st.queued_prompts[0].text, "B");
        assert!(st.queue_edit_hold.is_none());
    }

    #[test]
    fn messages_ahead_of_the_edited_one_still_flush() {
        let mut st = state();
        st.enqueue_prompt(sub("A"));
        let b = st.enqueue_prompt(sub("B"));
        st.hold_queued_for_edit(b);
        assert_eq!(st.take_next_queued().map(|s| s.text), Some("A".into()));
        assert!(!st.queue_drain_blocked);
        // 轮到 B 时停住
        assert!(st.take_next_queued().is_none());
    }

    #[test]
    fn cancelling_an_edit_releases_a_blocked_flush_only_when_idle() {
        let mut st = state();
        let a = st.enqueue_prompt(sub("A"));
        st.hold_queued_for_edit(a);
        assert!(st.take_next_queued().is_none());
        // 还在跑（例如用户又立即发送了别的）：不补发，下次回合收尾自然会冲刷
        assert!(st.release_queued_hold(a).is_none());
        assert!(!st.queue_drain_blocked);

        let mut st = state();
        let a = st.enqueue_prompt(sub("A"));
        st.hold_queued_for_edit(a);
        assert!(st.take_next_queued().is_none());
        st.status = AgentRunStatus::Idle;
        assert_eq!(st.release_queued_hold(a).map(|s| s.text), Some("A".into()));
    }

    #[test]
    fn releasing_without_a_blocked_flush_sends_nothing() {
        // 例如 Stop 之后编辑：Stop 本来就不冲刷队列，放开租约也不该替用户发出去
        let mut st = state();
        let a = st.enqueue_prompt(sub("A"));
        st.status = AgentRunStatus::Idle;
        st.hold_queued_for_edit(a);
        assert!(st.release_queued_hold(a).is_none());
        assert_eq!(st.queued_prompts.len(), 1);
    }

    #[test]
    fn saving_a_message_that_left_the_queue_is_refused() {
        let mut st = state();
        let a = st.enqueue_prompt(sub("A"));
        let before = st.hold_queued_for_edit(a).unwrap();
        // 编辑期间被「立即发送」/ 删除
        assert!(st.take_queued(a).is_some());
        assert!(st.queue_edit_hold.is_none());
        let (outcome, next) = st.save_queued_edit(a, &before, sub("A2"));
        assert_eq!(outcome, QueuedEditOutcome::Gone);
        assert!(next.is_none());
        assert!(st.queued_prompts.is_empty());
    }

    #[test]
    fn saving_over_a_changed_message_is_refused() {
        let mut st = state();
        let a = st.enqueue_prompt(sub("A"));
        let before = st.hold_queued_for_edit(a).unwrap();
        st.queued_prompts[0].submission.text = "changed elsewhere".into();
        let (outcome, _) = st.save_queued_edit(a, &before, sub("A2"));
        assert_eq!(outcome, QueuedEditOutcome::Changed);
        assert_eq!(st.queued_prompts[0].text, "changed elsewhere");
    }

    #[test]
    fn saving_keeps_the_reply_quote_and_an_empty_edit_removes_the_message() {
        let mut st = state();
        let quote = crate::agent_session::ReplyQuote {
            author: "assistant".into(),
            excerpt: "quoted".into(),
            message_id: Some("3-a1".into()),
        };
        let a = st.enqueue_prompt(ComposerSubmission {
            text: "A".into(),
            reply_to: Some(quote.clone()),
            ..Default::default()
        });
        let before = st.hold_queued_for_edit(a).unwrap();
        let edited = ComposerSubmission {
            text: "A2".into(),
            reply_to: before.reply_to.clone(),
            ..Default::default()
        };
        assert_eq!(
            st.save_queued_edit(a, &before, edited).0,
            QueuedEditOutcome::Saved
        );
        assert_eq!(st.queued_prompts[0].reply_to.as_ref(), Some(&quote));

        let before = st.hold_queued_for_edit(a).unwrap();
        assert_eq!(
            st.save_queued_edit(a, &before, sub("   ")).0,
            QueuedEditOutcome::Removed
        );
        assert!(st.queued_prompts.is_empty());
    }

    #[test]
    fn interrupt_and_send_moves_the_message_to_the_head_and_flushes_after_the_stop() {
        let mut st = state();
        st.enqueue_prompt(sub("A"));
        let b = st.enqueue_prompt(sub("B"));
        st.queue_paused = true;
        // 运行中：要发打断请求；挪到队首并解除暂停
        assert_eq!(st.mark_send_after_interrupt(b), Some(true));
        assert_eq!(st.queued_prompts[0].id, b);
        assert!(!st.queue_paused);
        // 停止中再点：不用再发打断
        st.status = AgentRunStatus::Stopping;
        assert_eq!(st.mark_send_after_interrupt(b), Some(false));
        // 回合被打断：冲刷队首（就是它），标记清掉
        st.queued_prompts.swap(0, 1);
        assert!(st.settle_send_after_interrupt(true));
        assert_eq!(st.queued_prompts[0].id, b);
        assert!(st.send_after_interrupt.is_none());
        // 正常完成 / 不在队里：不额外冲刷
        st.send_after_interrupt = Some(b);
        assert!(!st.settle_send_after_interrupt(false));
        st.send_after_interrupt = Some(999);
        assert!(!st.settle_send_after_interrupt(true));
        assert_eq!(st.mark_send_after_interrupt(999), None);
    }

    #[test]
    fn paused_queue_does_not_flush() {
        let mut st = state();
        st.enqueue_prompt(sub("A"));
        st.queue_paused = true;
        assert!(st.take_next_queued().is_none());
        assert!(!st.queue_drain_blocked);
    }
}
