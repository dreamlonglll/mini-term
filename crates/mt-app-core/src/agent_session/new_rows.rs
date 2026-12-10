//! 「NEW」未读分隔线的落点（orca `viewport/new-rows/native-chat-new-rows-marker.ts`）。
//!
//! 读者离开（页签隐藏、窗口失去激活）时记下当时画着的正文行、以及助手当时还在写的那条回复有多长；
//! 回来时把 NEW 画在离开后新到的第一行之前。离开时还在写、回来时已经变长的那条回复也算
//! 「错过的」，NEW 画在它之前（orca `writing.before`）。
//!
//! orca 按日志位置比（`position`：「离开时最新那行可能回来时已经折叠没了」）；这里没有日志位置，
//! 记的是离开时画着的整批行 key：回来时**还在**的、读过的行里最靠后的那一条之后才算新的。
//! 只记「最后一行」不行 —— 回合跑着时工作过程行（思考 / 工具 / 工具之间的过程话）是展开的，
//! 回合一结束就折进状态条，离开时的最后一行回来时多半已经不在了（B5 E2E：NEW 完全不出现）。

use std::collections::HashSet;

/// 一行在判定里要用到的东西（GPUI 侧时间线行的投影）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NewRowsRow<'a> {
    pub key: &'a str,
    /// 算不算「正文」：活动行、历史加载条、NEW 自己都不算（orca 只给有日志位置的行标）。
    pub counts: bool,
    /// 这一行内容的大小（正文字节数），用来判断离开期间它有没有继续长。
    pub size: usize,
}

/// 离开时还在写的那条回复。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WritingRow {
    pub key: String,
    pub size: usize,
}

/// 读者离开时读到的位置（orca `NativeChatLeftAt`）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewRowsLeftAt {
    /// 离开时画着的正文行。
    pub seen: HashSet<String>,
    pub writing: Option<WritingRow>,
}

/// NEW 的锚点：画在这一行之后；`None` = 画在第一条正文行之前。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewRowsAnchor {
    pub after: Option<String>,
}

/// 记下离开时的位置。`writing_key` = 回合进行中时助手最后一条回复的行 key。
pub fn new_rows_left_at(rows: &[NewRowsRow<'_>], writing_key: Option<&str>) -> NewRowsLeftAt {
    let seen = rows
        .iter()
        .filter(|r| r.counts)
        .map(|r| r.key.to_string())
        .collect();
    let writing = writing_key.and_then(|key| {
        let row = rows.iter().find(|r| r.counts && r.key == key)?;
        Some(WritingRow {
            key: key.to_string(),
            size: row.size,
        })
    });
    NewRowsLeftAt { seen, writing }
}

/// 回来时定 NEW 的锚点；离开后没有新到（或继续长）的正文行时返回 `None`。
///
/// 回来时还在、离开时就画着、且不是「变长了的那条在写的回复」的行算读过；最后一条读过的行之后的
/// 第一条正文行就是错过的第一行，NEW 锚在它前面最近的一条正文行之后。
pub fn new_rows_anchor(left: &NewRowsLeftAt, rows: &[NewRowsRow<'_>]) -> Option<NewRowsAnchor> {
    let grew = |r: &NewRowsRow<'_>| {
        left.writing
            .as_ref()
            .is_some_and(|w| w.key == r.key && w.size != r.size)
    };
    let read = |r: &NewRowsRow<'_>| r.counts && left.seen.contains(r.key) && !grew(r);
    let from = rows.iter().rposition(read).map_or(0, |i| i + 1);
    let first_new = from + rows[from..].iter().position(|r| r.counts)?;
    let after = rows[..first_new]
        .iter()
        .rev()
        .find(|r| r.counts)
        .map(|r| r.key.to_string());
    Some(NewRowsAnchor { after })
}

/// NEW 该插在哪个下标（插在该下标那行之前）；锚点那行没了、或它后面没有正文行时返回 `None`。
pub fn new_rows_insert_index(anchor: &NewRowsAnchor, rows: &[NewRowsRow<'_>]) -> Option<usize> {
    let from = match &anchor.after {
        Some(key) => rows.iter().position(|r| r.key == key)? + 1,
        None => 0,
    };
    let first_new = from + rows[from..].iter().position(|r| r.counts)?;
    // 锚在最前时插在第一条正文行之前（越过加载条、分叉分隔线这些非正文行）；
    // 锚在某行之后时紧贴那行（中间的活动行也算新到的那一段）
    Some(if anchor.after.is_none() {
        first_new
    } else {
        from
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(key: &str, size: usize) -> NewRowsRow<'_> {
        NewRowsRow {
            key,
            counts: true,
            size,
        }
    }

    fn chrome(key: &str) -> NewRowsRow<'_> {
        NewRowsRow {
            key,
            counts: false,
            size: 0,
        }
    }

    #[test]
    fn marks_the_first_row_that_arrived_while_away() {
        let before = [chrome("loader"), row("u1", 5), row("a1", 10)];
        let left = new_rows_left_at(&before, None);
        assert_eq!(left.seen.len(), 2);
        // 没有新行：不画
        assert_eq!(new_rows_anchor(&left, &before), None);
        // 只多了活动行：不画
        let only_activity = [
            chrome("loader"),
            row("u1", 5),
            row("a1", 10),
            chrome("activity"),
        ];
        assert_eq!(new_rows_anchor(&left, &only_activity), None);
        let after = [row("u1", 5), row("a1", 10), row("u2", 3), row("a2", 7)];
        let anchor = new_rows_anchor(&left, &after).expect("有新行");
        assert_eq!(anchor.after.as_deref(), Some("a1"));
        assert_eq!(new_rows_insert_index(&anchor, &after), Some(2));
    }

    #[test]
    fn a_reply_that_kept_growing_counts_as_missed() {
        let before = [row("u1", 5), row("a1", 10)];
        let left = new_rows_left_at(&before, Some("a1"));
        assert_eq!(
            left.writing,
            Some(WritingRow {
                key: "a1".into(),
                size: 10
            })
        );
        // 没长：照旧画在它之后（这里没有新行，不画）
        assert_eq!(new_rows_anchor(&left, &before), None);
        // 长了：画在它之前
        let grown = [row("u1", 5), row("a1", 40)];
        let anchor = new_rows_anchor(&left, &grown).expect("回复变长算错过");
        assert_eq!(anchor.after.as_deref(), Some("u1"));
        assert_eq!(new_rows_insert_index(&anchor, &grown), Some(1));
    }

    /// B5 E2E：离开时回合在跑，最后几行是展开着的工作过程（思考 / 过程话 / 工具）；回来时回合结束、
    /// 它们折进了状态条。以前锚在「离开时最后一行」上，那行没了就整个不画。
    #[test]
    fn rows_folded_away_while_gone_still_mark_what_arrived() {
        let before = [
            row("u1", 5),
            row("status-1", 0),
            row("work-1-0", 1),
            row("md-1-step", 8),
            row("work-1-1", 1),
        ];
        let left = new_rows_left_at(&before, Some("work-1-1"));
        let back = [row("u1", 5), row("status-1", 0), row("md-1-final", 30)];
        let anchor = new_rows_anchor(&left, &back).expect("最终回复是离开后到的");
        assert_eq!(anchor.after.as_deref(), Some("status-1"));
        assert_eq!(new_rows_insert_index(&anchor, &back), Some(2));
        // 读过的行一条都不在了：从头标
        let all_gone = [chrome("loader"), row("x", 1)];
        let anchor = new_rows_anchor(&left, &all_gone).expect("全是新的");
        assert_eq!(anchor.after, None);
        assert_eq!(new_rows_insert_index(&anchor, &all_gone), Some(1));
    }

    #[test]
    fn leaving_with_no_rows_marks_from_the_first_body_row() {
        let left = new_rows_left_at(&[chrome("loader")], None);
        assert_eq!(left, NewRowsLeftAt::default());
        let after = [chrome("loader"), chrome("forked-from"), row("u1", 5)];
        let anchor = new_rows_anchor(&left, &after).expect("全是新行");
        assert_eq!(anchor.after, None);
        assert_eq!(new_rows_insert_index(&anchor, &after), Some(2));
    }

    #[test]
    fn anchor_row_gone_leaves_no_marker() {
        let anchor = NewRowsAnchor {
            after: Some("gone".into()),
        };
        assert_eq!(new_rows_insert_index(&anchor, &[row("u1", 5)]), None);
    }
}
