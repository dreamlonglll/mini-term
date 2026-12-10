//! 整段历史查找与历史窗口（R5#30 / R5#4 的整史部分，orca `viewport/find/native-chat-host-find.ts`、
//! `main/native-chat/transcript-find/structured-agent-session-find.ts`、
//! `session/structured/read/use-structured-agent-session-history-window.ts`）。
//!
//! - 服务层在库里数**已结束回合**里查找能看到的正文（用户消息 + 回合的最终回复——回合收起时时间线
//!   只画这两样），每条一项 [`HistoryFindEntry`]；
//! - 视图把它切成「画着的回合之前 / 之后」两段（画着的那段用时间线自己的逐字命中），三段首尾相接
//!   成一条命中序列：`[之前][画着的][之后]`（[`FindSlot`]）；
//! - 落到没画着的命中：它所在回合在实时尾部里就回到实时，否则开一个只读的历史窗口（一页、以该回合
//!   结尾，orca `historyWindow.open(sequence)`），窗口画出来后按「同一条消息里的第几处」选中
//!   （[`landing_drawn_index`]）。

use super::model::{TimelineItem, TurnStatus};
use super::presentation::split_turn_work_and_answer;
use super::transcript_nav::find_occurrences;

/// 库里一条可搜消息在整段历史查找里的命中数（orca `NativeChatFindEntry`）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HistoryFindEntry {
    pub turn_seq: u64,
    /// 与时间线行的定位键一致：`{回合序号}-{条目 id}`。
    pub message_id: String,
    pub count: usize,
}

/// 整段历史里的一处命中：哪个回合、哪条消息、这条消息里的第几处。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryFindHit {
    pub turn_seq: u64,
    pub message_id: String,
    pub occurrence: usize,
}

/// 回合里查找能看到的正文（条目 id，文字）：用户消息与最终回复。回合收起时时间线只画这两样，
/// 落到别的正文上画不出来；还在进行的回合不搜（orca 只数已落定的消息）。
pub fn findable_texts(status: TurnStatus, items: &[TimelineItem]) -> Vec<(&str, &str)> {
    if status == TurnStatus::InProgress {
        return Vec::new();
    }
    let (_, final_answer) = split_turn_work_and_answer(items);
    items
        .iter()
        .enumerate()
        .filter_map(|(ix, item)| match item {
            TimelineItem::UserMessage { id, text, .. } if !text.is_empty() => {
                Some((id.as_str(), text.as_str()))
            }
            TimelineItem::AssistantText { id, markdown, .. } if Some(ix) == final_answer => {
                Some((id.as_str(), markdown.as_str()))
            }
            _ => None,
        })
        .collect()
}

/// 一个回合里各条可搜消息的命中数（没命中的不列）。`needle` 是 `fold_query` 的结果。
pub fn count_turn_matches(
    turn_seq: u64,
    status: TurnStatus,
    items: &[TimelineItem],
    needle: &str,
) -> Vec<HistoryFindEntry> {
    if needle.is_empty() {
        return Vec::new();
    }
    findable_texts(status, items)
        .into_iter()
        .filter_map(|(id, text)| {
            let count = find_occurrences(text, needle).len();
            (count > 0).then(|| HistoryFindEntry {
                turn_seq,
                message_id: format!("{turn_seq}-{id}"),
                count,
            })
        })
        .collect()
}

/// 一段（之前 / 之后）的命中：按回合顺序的条目 + 前缀和，按序号取第几处不用展开成逐处列表。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HistoryHits {
    entries: Vec<HistoryFindEntry>,
    starts: Vec<usize>,
    total: usize,
}

impl HistoryHits {
    pub fn new(entries: Vec<HistoryFindEntry>) -> Self {
        let mut starts = Vec::with_capacity(entries.len());
        let mut total = 0usize;
        for entry in &entries {
            starts.push(total);
            total += entry.count;
        }
        Self {
            entries,
            starts,
            total,
        }
    }

    pub fn total(&self) -> usize {
        self.total
    }

    pub fn is_empty(&self) -> bool {
        self.total == 0
    }

    /// 第 `index` 处命中（0 起）。
    pub fn hit(&self, index: usize) -> Option<HistoryFindHit> {
        if index >= self.total {
            return None;
        }
        let at = self.starts.partition_point(|start| *start <= index) - 1;
        let entry = &self.entries[at];
        Some(HistoryFindHit {
            turn_seq: entry.turn_seq,
            message_id: entry.message_id.clone(),
            occurrence: index - self.starts[at],
        })
    }

    /// 某条消息里第 `occurrence` 处在这段里的序号（超出这条消息的处数时取它的最后一处）。
    pub fn index_of(&self, message_id: &str, occurrence: usize) -> Option<usize> {
        let at = self
            .entries
            .iter()
            .position(|e| e.message_id == message_id)?;
        let entry = &self.entries[at];
        Some(self.starts[at] + occurrence.min(entry.count.saturating_sub(1)))
    }
}

/// 把整段历史的命中切成「画着的回合之前 / 之后」两段；画着的回合（`drawn` 含两端）里的不要，
/// 那部分由时间线自己的逐字命中负责。`drawn` 为空（什么都没画）时全部算「之前」。
pub fn split_history_hits(
    entries: &[HistoryFindEntry],
    drawn: Option<(u64, u64)>,
) -> (HistoryHits, HistoryHits) {
    let mut before = Vec::new();
    let mut after = Vec::new();
    for entry in entries {
        match drawn {
            Some((from, _)) if entry.turn_seq < from => before.push(entry.clone()),
            Some((_, to)) if entry.turn_seq > to => after.push(entry.clone()),
            Some(_) => {}
            None => before.push(entry.clone()),
        }
    }
    (HistoryHits::new(before), HistoryHits::new(after))
}

/// 合并序列里的一个位置落在哪段。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindSlot {
    Before(usize),
    Drawn(usize),
    After(usize),
}

/// 合并序列 `[之前][画着的][之后]` 的第 `index` 个位置。
pub fn find_slot(index: usize, before: usize, drawn: usize, after: usize) -> Option<FindSlot> {
    if index < before {
        Some(FindSlot::Before(index))
    } else if index < before + drawn {
        Some(FindSlot::Drawn(index - before))
    } else if index < before + drawn + after {
        Some(FindSlot::After(index - before - drawn))
    } else {
        None
    }
}

/// 落到一处整史命中后、它所在的那条消息画出来了：画着的命中里同一条消息的第 `occurrence` 处
/// （逐字命中按渲染后的文字数，可能比库里按原文数的少，那就落到这条消息的最后一处）。
/// `drawn_messages` 是各处画着的命中所在消息的 id（按命中顺序）。这条消息一处都没画着时为空。
pub fn landing_drawn_index<S: AsRef<str>>(
    drawn_messages: &[S],
    message_id: &str,
    occurrence: usize,
) -> Option<usize> {
    let mut last = None;
    let mut nth = 0usize;
    for (ix, id) in drawn_messages.iter().enumerate() {
        if id.as_ref() == message_id {
            if nth == occurrence {
                return Some(ix);
            }
            nth += 1;
            last = Some(ix);
        }
    }
    last
}

/// 查询刚变（或刚打开）且画着的一处都没有时，先落到哪一处整史命中（orca `firstOnly` + `anchor`）：
/// 画着的那段之后的第一处，没有就绕回最前面。返回合并序列里的位置。
pub fn first_history_landing(before: usize, drawn: usize, after: usize) -> Option<usize> {
    if drawn > 0 {
        return None;
    }
    if after > 0 {
        Some(before)
    } else if before > 0 {
        Some(0)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(id: &str, text: &str) -> TimelineItem {
        TimelineItem::UserMessage {
            id: id.into(),
            text: text.into(),
            attachments: Vec::new(),
            reply_to: None,
        }
    }

    fn reply(id: &str, text: &str, parent: Option<&str>) -> TimelineItem {
        TimelineItem::AssistantText {
            id: id.into(),
            markdown: text.into(),
            finished: true,
            parent_tool_use_id: parent.map(str::to_string),
        }
    }

    #[test]
    fn 只数用户消息与最终回复() {
        let items = vec![
            user("u1", "find the Apple"),
            reply("a0", "apple in the middle", None),
            reply("s1", "apple in subagent", Some("task")),
            reply("a1", "**Apple** and apple", None),
        ];
        let entries = count_turn_matches(7, TurnStatus::Completed, &items, "apple");
        assert_eq!(
            entries,
            vec![
                HistoryFindEntry {
                    turn_seq: 7,
                    message_id: "7-u1".into(),
                    count: 1,
                },
                HistoryFindEntry {
                    turn_seq: 7,
                    message_id: "7-a1".into(),
                    count: 2,
                },
            ],
            "中间正文与子代理正文收在工作过程里，不数"
        );
        assert!(count_turn_matches(7, TurnStatus::InProgress, &items, "apple").is_empty());
        assert!(count_turn_matches(7, TurnStatus::Completed, &items, "").is_empty());
    }

    #[test]
    fn 前缀和按序号取命中() {
        let hits = HistoryHits::new(vec![
            HistoryFindEntry {
                turn_seq: 1,
                message_id: "1-u".into(),
                count: 2,
            },
            HistoryFindEntry {
                turn_seq: 3,
                message_id: "3-a".into(),
                count: 1,
            },
        ]);
        assert_eq!(hits.total(), 3);
        assert_eq!(
            hits.hit(1),
            Some(HistoryFindHit {
                turn_seq: 1,
                message_id: "1-u".into(),
                occurrence: 1
            })
        );
        assert_eq!(hits.hit(2).unwrap().message_id, "3-a");
        assert_eq!(hits.hit(2).unwrap().occurrence, 0);
        assert_eq!(hits.hit(3), None);
        assert!(HistoryHits::default().is_empty());
        assert_eq!(hits.index_of("1-u", 1), Some(1));
        assert_eq!(hits.index_of("3-a", 0), Some(2));
        assert_eq!(hits.index_of("3-a", 5), Some(2), "超出取最后一处");
        assert_eq!(hits.index_of("9-x", 0), None);
    }

    #[test]
    fn 按画着的回合切成前后两段() {
        let entries: Vec<HistoryFindEntry> = [1u64, 4, 5, 9]
            .iter()
            .map(|seq| HistoryFindEntry {
                turn_seq: *seq,
                message_id: format!("{seq}-u"),
                count: 1,
            })
            .collect();
        let (before, after) = split_history_hits(&entries, Some((4, 5)));
        assert_eq!(before.total(), 1);
        assert_eq!(after.total(), 1);
        assert_eq!(after.hit(0).unwrap().turn_seq, 9);
        // 实时尾部：画着的一直到最新
        let (before, after) = split_history_hits(&entries, Some((5, u64::MAX)));
        assert_eq!((before.total(), after.total()), (2, 0));
        let (before, after) = split_history_hits(&entries, None);
        assert_eq!((before.total(), after.total()), (4, 0));
    }

    #[test]
    fn 合并序列的位置() {
        assert_eq!(find_slot(0, 2, 3, 1), Some(FindSlot::Before(0)));
        assert_eq!(find_slot(2, 2, 3, 1), Some(FindSlot::Drawn(0)));
        assert_eq!(find_slot(4, 2, 3, 1), Some(FindSlot::Drawn(2)));
        assert_eq!(find_slot(5, 2, 3, 1), Some(FindSlot::After(0)));
        assert_eq!(find_slot(6, 2, 3, 1), None);
        assert_eq!(find_slot(0, 0, 0, 0), None);
    }

    #[test]
    fn 落点按同一条消息的第几处() {
        let drawn = ["1-u", "2-a", "2-a", "2-a", "3-u"];
        assert_eq!(landing_drawn_index(&drawn, "2-a", 0), Some(1));
        assert_eq!(landing_drawn_index(&drawn, "2-a", 2), Some(3));
        assert_eq!(
            landing_drawn_index(&drawn, "2-a", 9),
            Some(3),
            "画出来的少，落到最后一处"
        );
        assert_eq!(landing_drawn_index(&drawn, "4-u", 0), None);
    }

    #[test]
    fn 画着的没有命中时先落到之后的第一处否则绕回最前() {
        assert_eq!(first_history_landing(3, 0, 2), Some(3));
        assert_eq!(first_history_landing(3, 0, 0), Some(0));
        assert_eq!(first_history_landing(0, 0, 0), None);
        assert_eq!(
            first_history_landing(3, 1, 2),
            None,
            "画着的有命中时照常从视口顶算"
        );
    }
}
