//! 时间线投影行的最小变化区间计算（无 GPUI 依赖）。
//!
//! 配合 `gpui_component::message_scroller::MessageScrollerState` 的
//! `splice` / `remeasure_items`，避免每次增量刷新都整表重测，同时保证
//! 中间行（如工具卡状态变化、展开详情）也能精准触发重测而不被裁切。

use std::ops::Range;

/// 将旧投影行与新投影行比对后得出的最小更新操作。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowDiff {
    /// 行数与每行内容完全一致，无需触碰虚拟列表。
    Unchanged,
    /// 行数不变且对应位置的稳定键相同，仅 `range` 内的行内容有变化，只需重测高度。
    Remeasure(Range<usize>),
    /// 增删行或行身份发生变化，需要将旧切片 `old_range` 替换为 `new_count` 行。
    Splice {
        old_range: Range<usize>,
        new_count: usize,
    },
}

/// 具备稳定行标识（key）的投影行，供最小区间比对区分「同行更新」与「结构变更」。
pub trait KeyedRow: PartialEq {
    fn row_key(&self) -> &str;
}

/// 计算从 `old` 到 `new` 的最小变化区间。
///
/// 算法：先求最长相等前缀与最长相等后缀（严格内容相等 `PartialEq`）；
/// - 若完全一致则返回 `Unchanged`；
/// - 若中间段长度相等且每个位置的 `row_key()` 一一相同，则返回 `Remeasure(start..end)`
///   以保留滚动锚点；
/// - 否则返回 `Splice { old_range, new_count }`。
pub fn diff_keyed_rows<T: KeyedRow>(old: &[T], new: &[T]) -> RowDiff {
    let old_len = old.len();
    let new_len = new.len();

    let mut prefix = 0usize;
    let min_len = old_len.min(new_len);
    while prefix < min_len && old[prefix] == new[prefix] {
        prefix += 1;
    }

    if prefix == old_len && prefix == new_len {
        return RowDiff::Unchanged;
    }

    let mut suffix = 0usize;
    let max_suffix = (old_len - prefix).min(new_len - prefix);
    while suffix < max_suffix && old[old_len - 1 - suffix] == new[new_len - 1 - suffix] {
        suffix += 1;
    }

    let old_end = old_len - suffix;
    let new_end = new_len - suffix;
    let old_span = old_end - prefix;
    let new_span = new_end - prefix;

    if old_span == new_span
        && (prefix..old_end).all(|i| old[i].row_key() == new[i].row_key())
    {
        RowDiff::Remeasure(prefix..old_end)
    } else {
        RowDiff::Splice {
            old_range: prefix..old_end,
            new_count: new_span,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct Row(&'static str, &'static str);

    impl KeyedRow for Row {
        fn row_key(&self) -> &str {
            self.0
        }
    }

    #[test]
    fn unchanged_returns_noop() {
        let a = vec![Row("u1", "hi"), Row("a1", "ok")];
        assert_eq!(diff_keyed_rows(&a, &a), RowDiff::Unchanged);
    }

    #[test]
    fn tail_streaming_updates_only_last_row() {
        let old = vec![Row("u1", "hi"), Row("t1", "hel")];
        let new = vec![Row("u1", "hi"), Row("t1", "hello")];
        assert_eq!(diff_keyed_rows(&old, &new), RowDiff::Remeasure(1..2));
    }

    #[test]
    fn middle_tool_status_change_remeasures_exact_middle_row() {
        let old = vec![
            Row("u1", "run"),
            Row("w1", "running"),
            Row("a1", "stream"),
            Row("f1", "footer"),
        ];
        let new = vec![
            Row("u1", "run"),
            Row("w1", "completed"),
            Row("a1", "stream"),
            Row("f1", "footer"),
        ];
        assert_eq!(diff_keyed_rows(&old, &new), RowDiff::Remeasure(1..2));
    }

    #[test]
    fn append_new_rows_produces_tail_splice() {
        let old = vec![Row("u1", "hi")];
        let new = vec![Row("u1", "hi"), Row("a1", "yo"), Row("f1", "done")];
        assert_eq!(
            diff_keyed_rows(&old, &new),
            RowDiff::Splice {
                old_range: 1..1,
                new_count: 2,
            }
        );
    }

    #[test]
    fn prepend_history_produces_head_splice() {
        let old = vec![Row("u2", "later"), Row("a2", "reply")];
        let new = vec![
            Row("u1", "earlier"),
            Row("a1", "old"),
            Row("u2", "later"),
            Row("a2", "reply"),
        ];
        assert_eq!(
            diff_keyed_rows(&old, &new),
            RowDiff::Splice {
                old_range: 0..0,
                new_count: 2,
            }
        );
    }

    #[test]
    fn key_replacement_with_same_len_uses_splice() {
        let old = vec![Row("u1", "hi"), Row("tail", "abc")];
        let new = vec![Row("u1", "hi"), Row("block-0", "abc")];
        assert_eq!(
            diff_keyed_rows(&old, &new),
            RowDiff::Splice {
                old_range: 1..2,
                new_count: 1,
            }
        );
    }

    #[test]
    fn clear_all_rows_splices_full_range() {
        let old = vec![Row("u1", "hi"), Row("a1", "ok")];
        let new: Vec<Row> = vec![];
        assert_eq!(
            diff_keyed_rows(&old, &new),
            RowDiff::Splice {
                old_range: 0..2,
                new_count: 0,
            }
        );
    }
}
