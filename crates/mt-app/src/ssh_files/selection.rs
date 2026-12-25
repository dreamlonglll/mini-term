//! 文件列表的选中态(纯逻辑,按行号记)。

use std::collections::BTreeSet;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Selection {
    picked: BTreeSet<usize>,
    /// 键盘停在哪一行。
    cursor: Option<usize>,
    /// Shift 连选的起点。
    anchor: Option<usize>,
}

impl Selection {
    pub fn contains(&self, row: usize) -> bool {
        self.picked.contains(&row)
    }

    pub fn len(&self) -> usize {
        self.picked.len()
    }

    pub fn is_empty(&self) -> bool {
        self.picked.is_empty()
    }

    pub fn cursor(&self) -> Option<usize> {
        self.cursor
    }

    /// 选中的行,从上到下。
    pub fn rows(&self) -> impl Iterator<Item = usize> + '_ {
        self.picked.iter().copied()
    }

    pub fn only(row: usize) -> Self {
        Self {
            picked: BTreeSet::from([row]),
            cursor: Some(row),
            anchor: Some(row),
        }
    }

    pub fn all(len: usize) -> Self {
        Self {
            picked: (0..len).collect(),
            cursor: len.checked_sub(1),
            anchor: (len > 0).then_some(0),
        }
    }

    /// 点了一行:`toggle` = 按着 Ctrl / ⌘(加减这一行),`extend` = 按着 Shift(从起点连选到这)。
    pub fn click(&mut self, row: usize, toggle: bool, extend: bool) {
        if extend {
            let anchor = self.anchor.unwrap_or(row);
            self.picked = (anchor.min(row)..=anchor.max(row)).collect();
            self.anchor = Some(anchor);
            self.cursor = Some(row);
        } else if toggle {
            if !self.picked.remove(&row) {
                self.picked.insert(row);
            }
            self.anchor = Some(row);
            self.cursor = Some(row);
        } else {
            *self = Self::only(row);
        }
    }

    /// ↑ / ↓ 走一行,到头停住。还没停在任何一行时,↓ 从第一行、↑ 从最后一行开始。
    pub fn step(&mut self, down: bool, extend: bool, len: usize) {
        let Some(last) = len.checked_sub(1) else {
            return;
        };
        let next = match (self.cursor, down) {
            (Some(row), true) => (row + 1).min(last),
            (Some(row), false) => row.saturating_sub(1),
            (None, true) => 0,
            (None, false) => last,
        };
        self.click(next, false, extend);
    }

    /// 列表换了一份:`map` 给出旧行在新列表里的行号(没了为 `None`)。
    pub fn remap(&self, map: impl Fn(usize) -> Option<usize>) -> Self {
        Self {
            picked: self.rows().filter_map(&map).collect(),
            cursor: self.cursor.and_then(&map),
            anchor: self.anchor.and_then(&map),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(selection: &Selection) -> Vec<usize> {
        selection.rows().collect()
    }

    #[test]
    fn 单击_加选_连选() {
        let mut s = Selection::default();
        s.click(3, false, false);
        assert_eq!(rows(&s), [3]);
        s.click(5, true, false);
        assert_eq!(rows(&s), [3, 5]);
        s.click(3, true, false);
        assert_eq!(rows(&s), [5]);
        // 连选从最后点的那一行(3)起,往上往下都行,起点不动
        s.click(1, false, true);
        assert_eq!(rows(&s), [1, 2, 3]);
        s.click(4, false, true);
        assert_eq!(rows(&s), [3, 4]);
        s.click(0, false, false);
        assert_eq!(rows(&s), [0]);
    }

    #[test]
    fn 上下键到头停住() {
        let mut s = Selection::default();
        s.step(true, false, 0);
        assert_eq!(s, Selection::default(), "空列表不动");
        s.step(true, false, 3);
        assert_eq!(s.cursor(), Some(0));
        s.step(false, false, 3);
        assert_eq!(s.cursor(), Some(0));
        s.step(true, true, 3);
        s.step(true, true, 3);
        s.step(true, true, 3);
        assert_eq!(rows(&s), [0, 1, 2]);
        let mut s = Selection::default();
        s.step(false, false, 3);
        assert_eq!(s.cursor(), Some(2));
    }

    #[test]
    fn 刷新后跟着文件走() {
        let mut s = Selection::only(1);
        s.click(3, false, true);
        // 第 2 行没了,后面的往上挪一格
        let next = s.remap(|row| match row {
            2 => None,
            row if row > 2 => Some(row - 1),
            row => Some(row),
        });
        assert_eq!(rows(&next), [1, 2]);
        assert_eq!(next.cursor(), Some(2));
        assert_eq!(rows(&Selection::all(3)), [0, 1, 2]);
        assert_eq!(Selection::all(0), Selection::default());
    }
}
