//! 移动端指令与点选作答共用的单槽安全状态机（对齐 PWA `commandSlot.ts`）。
//!
//! 核心红线：断线 / 超时 / 桌面离线一律落成 `Unknown`（「结果未知」），绝不自动重发，
//! 避免 AI 重复执行同一条有副作用的指令。

use std::collections::HashMap;

use mt_relay_protocol::CommandFailReason;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandUnknownCause {
    Timeout,
    Disconnected,
    DesktopOffline,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CommandReceiptStatus {
    Ok,
    Failed { reason: Option<CommandFailReason> },
    Unknown { cause: CommandUnknownCause },
}

#[derive(Debug, Clone, PartialEq)]
pub struct CommandReceiptView {
    pub command_id: String,
    pub status: CommandReceiptStatus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingAnswer {
    pub command_id: String,
    pub seq: u64,
    pub count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsettledCommand {
    pub command_id: String,
    pub answer_seq: Option<u64>,
    pub answer_count: u32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CommandSlot {
    pub pending_command_id: Option<String>,
    pub pending_answer: Option<PendingAnswer>,
    pub unsettled: Option<UnsettledCommand>,
    pub answered_progress: HashMap<u64, u32>,
    pub receipt: Option<CommandReceiptView>,
}

impl CommandSlot {
    pub fn begin(&mut self, command_id: String, answer_seq: Option<u64>) {
        self.begin_with_count(command_id, answer_seq, 1);
    }

    pub fn begin_answer(&mut self, command_id: String, seq: u64, count: u32) {
        self.begin_with_count(command_id, Some(seq), count.max(1));
    }

    fn begin_with_count(&mut self, command_id: String, answer_seq: Option<u64>, count: u32) {
        self.pending_answer = answer_seq.map(|seq| PendingAnswer {
            command_id: command_id.clone(),
            seq,
            count,
        });
        self.pending_command_id = Some(command_id);
        self.unsettled = None;
        self.receipt = None;
    }

    pub fn settle(
        &mut self,
        command_id: &str,
        ok: bool,
        reason: Option<CommandFailReason>,
    ) -> bool {
        let view = CommandReceiptView {
            command_id: command_id.to_string(),
            status: if ok {
                CommandReceiptStatus::Ok
            } else {
                CommandReceiptStatus::Failed { reason }
            },
        };

        if self.pending_command_id.as_deref() == Some(command_id) {
            let answer = self
                .pending_answer
                .as_ref()
                .filter(|a| a.command_id == command_id)
                .map(|a| (a.seq, a.count));
            self.pending_command_id = None;
            self.pending_answer = None;
            self.unsettled = None;
            if ok {
                if let Some((seq, count)) = answer {
                    *self.answered_progress.entry(seq).or_insert(0) += count;
                }
            }
            self.receipt = Some(view);
            return true;
        }

        if let Some(unsettled) = self.unsettled.as_ref() {
            if unsettled.command_id == command_id {
                let answer_seq = unsettled.answer_seq;
                let answer_count = unsettled.answer_count;
                self.unsettled = None;
                if ok {
                    if let Some(seq) = answer_seq {
                        *self.answered_progress.entry(seq).or_insert(0) += answer_count;
                    }
                }
                self.receipt = Some(view);
                return true;
            }
        }

        false
    }

    pub fn expire(&mut self, cause: CommandUnknownCause, only_command_id: Option<&str>) -> bool {
        let Some(id) = self.pending_command_id.clone() else {
            return false;
        };
        if let Some(expected) = only_command_id {
            if expected != id {
                return false;
            }
        }
        let answer = self
            .pending_answer
            .as_ref()
            .filter(|a| a.command_id == id)
            .map(|a| (a.seq, a.count));
        self.pending_command_id = None;
        self.pending_answer = None;
        self.unsettled = Some(UnsettledCommand {
            command_id: id.clone(),
            answer_seq: answer.map(|(seq, _)| seq),
            answer_count: answer.map(|(_, c)| c).unwrap_or(1),
        });
        self.receipt = Some(CommandReceiptView {
            command_id: id,
            status: CommandReceiptStatus::Unknown { cause },
        });
        true
    }

    pub fn reset_for_new_link(&mut self) -> bool {
        let mut changed = self.expire(CommandUnknownCause::Disconnected, None);
        if self.unsettled.take().is_some() {
            changed = true;
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_receipt_upgrades_unknown_and_advances_answer_progress() {
        let mut slot = CommandSlot::default();
        slot.begin("c1".into(), Some(42));
        assert!(slot.expire(CommandUnknownCause::Timeout, Some("c1")));
        assert_eq!(
            slot.receipt.as_ref().unwrap().status,
            CommandReceiptStatus::Unknown {
                cause: CommandUnknownCause::Timeout
            }
        );
        assert!(slot.settle("c1", true, None));
        assert_eq!(
            slot.receipt.as_ref().unwrap().status,
            CommandReceiptStatus::Ok
        );
        assert_eq!(slot.answered_progress.get(&42), Some(&1));
    }

    #[test]
    fn new_link_drops_unsettled_claim() {
        let mut slot = CommandSlot::default();
        slot.begin("c2".into(), None);
        assert!(slot.reset_for_new_link());
        assert!(!slot.settle("c2", true, None));
    }
}
