//! 「NEW」未读分隔线的落点（orca `viewport/new-rows/native-chat-new-rows-marker.ts`）。
//!
//! 读者离开（页签隐藏、窗口失去激活）时记下读到哪一行、以及助手当时还在写的那条回复有多长；
//! 回来时把 NEW 画在离开后新到的第一行之前。离开时还在写、回来时已经变长的那条回复也算
//! 「错过的」，NEW 画在它之前（orca `writing.before`）。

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
    /// 它前面最近的一条正文行（回来时它长了，NEW 就画在这行之后）。
    pub prev_key: Option<String>,
}

/// 读者离开时读到的位置（orca `NativeChatLeftAt`）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewRowsLeftAt {
    /// 离开时最后一条正文行；`None` = 那时一行正文都没有。
    pub tail_key: Option<String>,
    pub writing: Option<WritingRow>,
}

/// NEW 的锚点：画在这一行之后；`None` = 画在第一条正文行之前。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewRowsAnchor {
    pub after: Option<String>,
}

/// 记下离开时的位置。`writing_key` = 回合进行中时助手最后一条回复的行 key。
pub fn new_rows_left_at(rows: &[NewRowsRow<'_>], writing_key: Option<&str>) -> NewRowsLeftAt {
    let tail_key = rows.iter().rev().find(|r| r.counts).map(|r| r.key.to_string());
    let writing = writing_key.and_then(|key| {
        let ix = rows.iter().position(|r| r.counts && r.key == key)?;
        Some(WritingRow {
            key: key.to_string(),
            size: rows[ix].size,
            prev_key: rows[..ix].iter().rev().find(|r| r.counts).map(|r| r.key.to_string()),
        })
    });
    NewRowsLeftAt { tail_key, writing }
}

/// 回来时定 NEW 的锚点；离开后没有新到（或继续长）的正文行时返回 `None`。
pub fn new_rows_anchor(left: &NewRowsLeftAt, rows: &[NewRowsRow<'_>]) -> Option<NewRowsAnchor> {
    let grew = left.writing.as_ref().filter(|w| {
        rows.iter()
            .find(|r| r.key == w.key)
            .is_none_or(|r| r.size != w.size)
    });
    let anchor = NewRowsAnchor {
        after: match grew {
            Some(w) => w.prev_key.clone(),
            None => left.tail_key.clone(),
        },
    };
    new_rows_insert_index(&anchor, rows).map(|_| anchor)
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
    Some(if anchor.after.is_none() { first_new } else { from })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(key: &str, size: usize) -> NewRowsRow<'_> {
        NewRowsRow { key, counts: true, size }
    }

    fn chrome(key: &str) -> NewRowsRow<'_> {
        NewRowsRow { key, counts: false, size: 0 }
    }

    #[test]
    fn marks_the_first_row_that_arrived_while_away() {
        let before = [chrome("loader"), row("u1", 5), row("a1", 10)];
        let left = new_rows_left_at(&before, None);
        assert_eq!(left.tail_key.as_deref(), Some("a1"));
        // 没有新行：不画
        assert_eq!(new_rows_anchor(&left, &before), None);
        // 只多了活动行：不画
        let only_activity = [chrome("loader"), row("u1", 5), row("a1", 10), chrome("activity")];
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
            Some(WritingRow { key: "a1".into(), size: 10, prev_key: Some("u1".into()) })
        );
        // 没长：照旧画在它之后（这里没有新行，不画）
        assert_eq!(new_rows_anchor(&left, &before), None);
        // 长了：画在它之前
        let grown = [row("u1", 5), row("a1", 40)];
        let anchor = new_rows_anchor(&left, &grown).expect("回复变长算错过");
        assert_eq!(anchor.after.as_deref(), Some("u1"));
        assert_eq!(new_rows_insert_index(&anchor, &grown), Some(1));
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
        let anchor = NewRowsAnchor { after: Some("gone".into()) };
        assert_eq!(new_rows_insert_index(&anchor, &[row("u1", 5)]), None);
    }
}
