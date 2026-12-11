//! 对话镜像消息列表的合并规则（与 PWA `mirrorMerge.ts` 保持严格同口径）。
//!
//! 重连后同一会话会重订阅一次，桌面端回发的 `MirrorSnapshot` 是最近一页尾段；
//! 若新旧时间线存在可校验的重叠区间，保留用户此前上拉加载的更早历史，否则整体替换。

use std::collections::BTreeMap;

use mt_relay_protocol::MirrorMessage;

#[derive(Debug, Clone, PartialEq)]
pub struct SnapshotMergeResult {
    pub messages: Vec<MirrorMessage>,
    pub has_more: bool,
    pub merged: bool,
}

/// 按 seq 严格升序去重（同 seq 留最后一条）。
fn normalize(messages: Vec<MirrorMessage>) -> Vec<MirrorMessage> {
    let is_strictly_sorted = messages.windows(2).all(|w| w[0].seq < w[1].seq);
    if is_strictly_sorted {
        return messages;
    }
    let mut by_seq = BTreeMap::new();
    for m in messages {
        by_seq.insert(m.seq, m);
    }
    by_seq.into_values().collect()
}

/// 判定两条同 seq 消息是否属于同一条记录（刻意不比较 `source`，重订阅时桌面端会修正来源）。
fn same_message(a: &MirrorMessage, b: &MirrorMessage) -> bool {
    a.seq == b.seq
        && a.content == b.content
        && a.timestamp == b.timestamp
        && a.kind.as_deref().unwrap_or("") == b.kind.as_deref().unwrap_or("")
        && a.question_id.as_deref().unwrap_or("") == b.question_id.as_deref().unwrap_or("")
        && a.ref_seq == b.ref_seq
        && a.tool_name.as_deref().unwrap_or("") == b.tool_name.as_deref().unwrap_or("")
        && a.tool_target.as_deref().unwrap_or("") == b.tool_target.as_deref().unwrap_or("")
        && a.tool_status.as_deref().unwrap_or("") == b.tool_status.as_deref().unwrap_or("")
        && a.approval
            .as_ref()
            .map(|x| x.request_id.as_str())
            .unwrap_or("")
            == b.approval
                .as_ref()
                .map(|x| x.request_id.as_str())
                .unwrap_or("")
        && a.approval_outcome.as_deref().unwrap_or("")
            == b.approval_outcome.as_deref().unwrap_or("")
}

pub fn merge_mirror_snapshot(
    prev_messages: &[MirrorMessage],
    prev_has_more: bool,
    snapshot_messages: Vec<MirrorMessage>,
    snapshot_has_more: bool,
) -> SnapshotMergeResult {
    let snap = normalize(snapshot_messages);
    if prev_messages.is_empty() || snap.is_empty() {
        return SnapshotMergeResult {
            messages: snap,
            has_more: snapshot_has_more,
            merged: false,
        };
    }

    let prev = normalize(prev_messages.to_vec());
    let snap_min = snap.first().unwrap().seq;
    let snap_max = snap.last().unwrap().seq;
    let prev_max = prev.last().unwrap().seq;

    if prev_max > snap_max || prev_max < snap_min {
        return SnapshotMergeResult {
            messages: snap,
            has_more: snapshot_has_more,
            merged: false,
        };
    }

    let snap_by_seq: BTreeMap<u64, &MirrorMessage> = snap.iter().map(|m| (m.seq, m)).collect();
    let mut older = Vec::new();
    for m in &prev {
        if m.seq < snap_min {
            older.push(m.clone());
            continue;
        }
        match snap_by_seq.get(&m.seq) {
            Some(counterpart) if same_message(m, counterpart) => {}
            _ => {
                return SnapshotMergeResult {
                    messages: snap,
                    has_more: snapshot_has_more,
                    merged: false,
                };
            }
        }
    }

    if older.is_empty() {
        return SnapshotMergeResult {
            messages: snap,
            has_more: snapshot_has_more,
            merged: false,
        };
    }

    older.extend(snap);
    SnapshotMergeResult {
        messages: older,
        has_more: prev_has_more,
        merged: true,
    }
}

/// 实时追加：只接收 seq 严格大于已有最大 seq 的消息。返回是否有新增。
pub fn append_mirror_messages(
    existing: &mut Vec<MirrorMessage>,
    incoming: Vec<MirrorMessage>,
) -> bool {
    let last = existing.last().map(|m| m.seq);
    let fresh: Vec<MirrorMessage> = normalize(incoming)
        .into_iter()
        .filter(|m| last.is_none_or(|l| m.seq > l))
        .collect();
    if fresh.is_empty() {
        return false;
    }
    existing.extend(fresh);
    true
}

/// 原地更新或按 seq 升序插入（PC 原生 GUI 会话的流式输出与工具状态更新）。
/// 返回是否实际发生了变更。
pub fn upsert_mirror_messages(
    existing: &mut Vec<MirrorMessage>,
    incoming: Vec<MirrorMessage>,
) -> bool {
    let norm = normalize(incoming);
    if norm.is_empty() {
        return false;
    }
    if existing.is_empty() {
        *existing = norm;
        return true;
    }
    let mut by_seq: BTreeMap<u64, MirrorMessage> = norm.into_iter().map(|m| (m.seq, m)).collect();
    let mut changed = false;
    for slot in existing.iter_mut() {
        if let Some(next) = by_seq.remove(&slot.seq) {
            if *slot != next {
                *slot = next;
                changed = true;
            }
        }
    }
    if by_seq.is_empty() {
        return changed;
    }
    let remaining: Vec<MirrorMessage> = by_seq.into_values().collect();
    if existing
        .last()
        .is_none_or(|last| remaining[0].seq > last.seq)
    {
        existing.extend(remaining);
        return true;
    }
    let mut merged = Vec::with_capacity(existing.len() + remaining.len());
    let mut i = 0;
    let mut j = 0;
    while i < existing.len() && j < remaining.len() {
        if existing[i].seq < remaining[j].seq {
            merged.push(existing[i].clone());
            i += 1;
        } else {
            merged.push(remaining[j].clone());
            j += 1;
        }
    }
    merged.extend(existing[i..].iter().cloned());
    merged.extend(remaining[j..].iter().cloned());
    *existing = merged;
    true
}

/// 分页加载更早消息：只接收 seq 严格小于当前首条 seq 的消息，拼在头部。
pub fn prepend_older_mirror_messages(
    existing: &mut Vec<MirrorMessage>,
    older: Vec<MirrorMessage>,
) -> bool {
    let first = existing.first().map(|m| m.seq);
    let mut fresh: Vec<MirrorMessage> = normalize(older)
        .into_iter()
        .filter(|m| first.is_none_or(|f| m.seq < f))
        .collect();
    if fresh.is_empty() {
        return false;
    }
    fresh.append(existing);
    *existing = fresh;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(seq: u64, source: &str, content: &str) -> MirrorMessage {
        MirrorMessage {
            seq,
            source: source.into(),
            content: content.into(),
            timestamp: format!("2026-01-01T00:00:{seq:02}Z"),
            ..Default::default()
        }
    }

    #[test]
    fn preserves_older_pages_when_overlap_matches_even_if_source_reclassified() {
        let prev = vec![
            msg(0, "desktop", "a"),
            msg(1, "assistant", "b"),
            msg(2, "desktop", "c"),
        ];
        let snap = vec![msg(2, "mobile", "c"), msg(3, "assistant", "d")];
        let merged = merge_mirror_snapshot(&prev, true, snap, true);
        assert!(merged.merged);
        assert!(merged.has_more);
        let seqs: Vec<u64> = merged.messages.iter().map(|m| m.seq).collect();
        assert_eq!(seqs, vec![0, 1, 2, 3]);
        assert_eq!(merged.messages[2].source, "mobile");
    }

    #[test]
    fn replaces_whole_list_when_rebound_content_differs() {
        let prev = vec![msg(0, "desktop", "old-0"), msg(1, "assistant", "old-1")];
        let snap = vec![msg(0, "desktop", "new-0"), msg(1, "assistant", "new-1")];
        let merged = merge_mirror_snapshot(&prev, true, snap, false);
        assert!(!merged.merged);
        assert!(!merged.has_more);
        assert_eq!(merged.messages[0].content, "new-0");
    }

    #[test]
    fn append_and_prepend_ignore_duplicates() {
        let mut msgs = vec![msg(2, "desktop", "c"), msg(3, "assistant", "d")];
        assert!(append_mirror_messages(
            &mut msgs,
            vec![msg(3, "assistant", "d"), msg(4, "desktop", "e")]
        ));
        assert!(!append_mirror_messages(
            &mut msgs,
            vec![msg(4, "desktop", "e")]
        ));
        assert!(prepend_older_mirror_messages(
            &mut msgs,
            vec![
                msg(0, "desktop", "a"),
                msg(1, "assistant", "b"),
                msg(2, "desktop", "c")
            ]
        ));
        let seqs: Vec<u64> = msgs.iter().map(|m| m.seq).collect();
        assert_eq!(seqs, vec![0, 1, 2, 3, 4]);
    }

    #[test]
    fn upsert_updates_in_place_and_inserts_sorted() {
        let mut msgs = vec![
            msg(10_000, "assistant", "hel"),
            msg(10_002, "assistant", "end"),
        ];
        assert!(!upsert_mirror_messages(
            &mut msgs,
            vec![msg(10_000, "assistant", "hel")]
        ));
        assert!(upsert_mirror_messages(
            &mut msgs,
            vec![
                msg(10_000, "assistant", "hello"),
                msg(10_001, "assistant", "mid"),
                msg(10_003, "assistant", "tail"),
            ]
        ));
        let seqs: Vec<u64> = msgs.iter().map(|m| m.seq).collect();
        assert_eq!(seqs, vec![10_000, 10_001, 10_002, 10_003]);
        assert_eq!(msgs[0].content, "hello");
    }
}
