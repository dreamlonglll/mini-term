//! 源码编辑器的缩进参考线,VS Code 口径。画在 [`super::git_gutter`] 的标记层里。
//!
//! # 为什么自己画
//!
//! 组件自带的参考线(gpui-base `input/editor/indent.rs` 的 `layout_indent_guides`)
//! 与 VS Code 有三处不同,用户嫌乱:
//!
//! 1. 步长取编辑器的 `tab_size`,没设时是 2 —— 四空格缩进的文件每两列一条,半级上也有线;
//! 2. 空行一律沿用上一行的层级,块结束后的空行还挂着块里的线;
//! 3. 没有「光标所在块」的高亮。
//!
//! 组件不许 fork(见 `git_gutter` 模块注释),于是 `EditorState::indent_guides(false)`
//! 关掉自带的,在标记层的 paint 里读编辑器这一帧的排版自己画 —— 取几何的口径、
//! 为什么必须在 paint 里取,都与 Git 标记同一套([`EditorGeometry`])。
//!
//! # 口径(逐条移植 VS Code)
//!
//! - **缩进单位**:打开文件时猜一次([`guess_indent_unit`],`guessIndentation` 的
//!   简化版)。Tab 缩进的文件读入时已按 [`TAB_WIDTH`] 展成空格,单位就是它。
//! - **每行层数**([`line_levels`]):非空行 = ⌈缩进列数 ÷ 单位⌉;空白行看上下最近的
//!   非空行(`_getIndentLevelForWhitespaceLine`):上浅下深 → 属于上面开的新块;上深下浅
//!   → 属于上面那块的尾巴(Python / YAML 这类靠缩进分块的语言归下面那层);一样深 → 同层。
//! - **画在哪**:第 i 条线(从 1 数)贴在第 `(i-1)·单位` 列的左缘。闭括号行比块体浅一级,
//!   自然不画块体那条线。
//! - **当前块**([`active_guide`],`getActiveIndentGuide` 的移植):光标所在块那条线
//!   加亮;光标在块首行(下一行深一级)亮它开的子块,在块尾行(上一行深一级)亮刚结束的块。
//!   扫描只扩到可见范围为止(同 VS Code);光标离视口太远([`ACTIVE_SPAN_MAX`])时不亮。

use std::ops::Range;

use gpui::{Bounds, ContentMask, Pixels, Window, fill, point, px, size};
use gpui_component::input::{EditorState, RopeExt as _};

use super::git_gutter::{EditorGeometry, RowSpan};
use crate::tab_expansion::TAB_WIDTH;
use crate::ui;

/// 猜不出来时的缩进单位(VS Code 的默认 `tabSize`)。
const DEFAULT_UNIT: usize = 4;
/// 猜缩进单位最多看多少行(同 VS Code)。
const GUESS_LINES: usize = 10_000;
/// 空白行往上 / 往下找最近非空行的最远距离;找不到按文件边缘算(层数 0)。
const BLANK_SCAN: usize = 1_000;
/// 光标到视口另一端超过这么多行就不算「当前块」(每帧都要从光标扫到视口)。
const ACTIVE_SPAN_MAX: usize = 2_000;
/// 参考线宽度(逻辑像素)。
const GUIDE_WIDTH: f32 = 1.0;

/// 一份文档的缩进口径:打开文件时定一次。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct IndentStyle {
    /// 一级缩进多少列
    pub unit: usize,
    /// 靠缩进分块的语言(块后的空白行归外层,VS Code `foldingRules.offSide`)
    pub off_side: bool,
}

impl Default for IndentStyle {
    fn default() -> Self {
        Self {
            unit: DEFAULT_UNIT,
            off_side: false,
        }
    }
}

impl IndentStyle {
    /// `text` 是编辑器投影(行尾已归一、Tab 已展开);`language` 是 [`super::language_for`]
    /// 的结果。
    pub(super) fn detect(text: &str, tab_indented: bool, language: &str) -> Self {
        Self {
            unit: if tab_indented {
                TAB_WIDTH
            } else {
                guess_indent_unit(text.lines())
            },
            off_side: matches!(language, "python" | "yaml"),
        }
    }
}

/// 一行的缩进列数;整行空白(含空行)返回 `None`。只认空格与 Tab(同 VS Code
/// `_computeIndentLevel`),Tab 按 [`TAB_WIDTH`] 的制表位算。
pub(super) fn indent_columns(chars: impl IntoIterator<Item = char>) -> Option<usize> {
    let mut col = 0;
    for c in chars {
        match c {
            ' ' => col += 1,
            '\t' => col += TAB_WIDTH - col % TAB_WIDTH,
            '\r' | '\n' => return None,
            _ => return Some(col),
        }
    }
    None
}

/// 猜缩进单位(VS Code `guessIndentation` 的简化版):相邻两个非空行的缩进差按 2~8
/// 计票(差 1 多半是对齐,如 JSDoc 的 ` *`,不计),候选按 2/4/6/8/3/5/7 的顺序取票最多
/// 的;4 胜出但 2 的票数不少于 4 的一半时改判 2(两格缩进的文件一次退两级就是差 4)。
/// 一票都没有时取 [`DEFAULT_UNIT`]。
pub(super) fn guess_indent_unit<'a>(lines: impl IntoIterator<Item = &'a str>) -> usize {
    let mut votes = [0usize; 9];
    let mut prev: Option<usize> = None;
    for line in lines.into_iter().take(GUESS_LINES) {
        let Some(indent) = indent_columns(line.chars()) else {
            continue;
        };
        if let Some(prev) = prev {
            let diff = indent.abs_diff(prev);
            if (2..=8).contains(&diff) {
                votes[diff] += 1;
            }
        }
        prev = Some(indent);
    }
    let mut unit = DEFAULT_UNIT;
    let mut best = 0;
    for candidate in [2, 4, 6, 8, 3, 5, 7] {
        if votes[candidate] > best {
            best = votes[candidate];
            unit = candidate;
        }
    }
    if unit == 4 && votes[4] > 0 && votes[2] > 0 && votes[2] * 2 >= votes[4] {
        unit = 2;
    }
    unit
}

/// 一段连续行的参考线层数(第 `first` 行起)。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Levels {
    first: usize,
    levels: Vec<usize>,
}

impl Levels {
    /// 不在这一段里的行返回 `None`(按「没有这一行」处理)。
    pub(super) fn get(&self, line: usize) -> Option<usize> {
        line.checked_sub(self.first)
            .and_then(|ix| self.levels.get(ix).copied())
    }
}

/// 算 `span` 里每一行的层数。`indent_of` 给出某行的缩进列数(整行空白为 `None`),
/// 空白行的上下邻居可能在 `span` 外,最远找 [`BLANK_SCAN`] 行。
pub(super) fn line_levels(
    span: Range<usize>,
    line_count: usize,
    style: IndentStyle,
    indent_of: impl Fn(usize) -> Option<usize>,
) -> Levels {
    let unit = style.unit.max(1);
    let span = span.start.min(line_count)..span.end.min(line_count);
    let mut above = (span.start.saturating_sub(BLANK_SCAN)..span.start)
        .rev()
        .find_map(&indent_of);
    // 向下最近的非空行:(结果对哪一行之前的空白行都成立, 它的缩进)。一串空白行共用
    // 一次查找,长空白段不会每行重扫一遍
    let mut below: Option<(usize, Option<usize>)> = None;
    let mut levels = Vec::with_capacity(span.len());
    for line in span.clone() {
        if let Some(indent) = indent_of(line) {
            above = Some(indent);
            levels.push(indent.div_ceil(unit));
            continue;
        }
        if below.is_none_or(|(bound, _)| bound <= line) {
            let end = line.saturating_add(1 + BLANK_SCAN).min(line_count);
            below = Some(
                match (line + 1..end).find_map(|l| indent_of(l).map(|indent| (l, indent))) {
                    Some((l, indent)) => (l, Some(indent)),
                    None => (end, None),
                },
            );
        }
        let below = below.and_then(|(_, indent)| indent);
        levels.push(blank_level(above, below, unit, style.off_side));
    }
    Levels {
        first: span.start,
        levels,
    }
}

/// 空白行的层数(VS Code `_getIndentLevelForWhitespaceLine`)。上下任一边找不到非空行
/// (文件头尾)时为 0。
fn blank_level(above: Option<usize>, below: Option<usize>, unit: usize, off_side: bool) -> usize {
    let (Some(above), Some(below)) = (above, below) else {
        return 0;
    };
    if above < below {
        // 上面那行开了新块,空行在块里
        1 + above / unit
    } else if above == below || off_side {
        // 同层;或缩进语言里块已经结束,空行归下面那层
        below.div_ceil(unit)
    } else {
        // 上面那块的尾巴(闭括号还在下面)
        1 + below / unit
    }
}

/// 加亮的那条线:第 `start..=end` 行的第 `level` 条(从 1 数)。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ActiveGuide {
    pub start: usize,
    pub end: usize,
    pub level: usize,
}

/// 光标所在块(VS Code `getActiveIndentGuide` 的移植)。`min..=max` 是可见行:离光标
/// 一行以外的扩展止于可见范围。光标在顶层(层数 0)且不在块首 / 块尾时没有。
pub(super) fn active_guide(
    levels: &Levels,
    cursor: usize,
    min: usize,
    max: usize,
    line_count: usize,
) -> Option<ActiveGuide> {
    let level = |line: usize| (line < line_count).then(|| levels.get(line)).flatten();
    let initial = level(cursor)?;
    let (mut go_up, mut go_down) = (true, true);
    let (mut start, mut end, mut indent) = (cursor, cursor, initial);
    let mut distance = 1;
    if level(cursor + 1) == Some(initial + 1) {
        // 块首行:亮它开的子块,只往下长
        go_up = false;
        (start, end, indent) = (cursor + 1, cursor + 1, initial + 1);
        distance = 2;
    } else if cursor.checked_sub(1).and_then(level) == Some(initial + 1) {
        // 块尾行:亮刚结束的那块,只往上长
        go_down = false;
        (start, end, indent) = (cursor - 1, cursor - 1, initial + 1);
        distance = 2;
    } else if initial == 0 {
        return None;
    }
    while go_up || go_down {
        let up = cursor.checked_sub(distance);
        let down = cursor + distance;
        if distance > 1 {
            if up.is_none_or(|up| up < min) {
                go_up = false;
            }
            if down >= line_count || down > max {
                go_down = false;
            }
        }
        if go_up {
            match up {
                Some(up) if level(up).is_some_and(|l| l >= indent) => start = up,
                _ => go_up = false,
            }
        }
        if go_down {
            if level(down).is_some_and(|l| l >= indent) {
                end = down;
            } else {
                go_down = false;
            }
        }
        distance += 1;
    }
    Some(ActiveGuide {
        start,
        end,
        level: indent,
    })
}

/// 画出来的一段参考线(窗口坐标)。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct GuideSegment {
    /// 第几条线(从 0 数),画在第 `index·单位` 列
    pub index: usize,
    pub top: Pixels,
    pub bottom: Pixels,
    pub active: bool,
}

/// 可见行 × 层数 → 要画的线段。同一条线在首尾相接的行上并成一段(软换行续行本来就在
/// 行矩形里);加亮与否变了就断开。
pub(super) fn guide_segments(
    rows: &[RowSpan],
    levels: &Levels,
    active: Option<ActiveGuide>,
) -> Vec<GuideSegment> {
    let mut open: Vec<Option<GuideSegment>> = Vec::new();
    let mut out = Vec::new();
    for row in rows {
        let count = levels.get(row.line).unwrap_or(0);
        let lit = active
            .filter(|a| a.start <= row.line && row.line <= a.end)
            .map(|a| a.level);
        if open.len() < count {
            open.resize(count, None);
        }
        for (index, slot) in open.iter_mut().enumerate() {
            let seg = (index < count).then_some(GuideSegment {
                index,
                top: row.top,
                bottom: row.bottom,
                active: lit == Some(index + 1),
            });
            let merged = match (slot.as_mut(), seg) {
                (Some(cur), Some(seg))
                    if cur.active == seg.active && seg.top <= cur.bottom + px(0.5) =>
                {
                    cur.bottom = seg.bottom;
                    true
                }
                _ => false,
            };
            if !merged {
                out.extend(slot.take());
                *slot = seg;
            }
        }
    }
    out.extend(open.into_iter().flatten());
    out
}

/// 在标记层的 paint 里画参考线(调用方已裁到标记层范围内;这里再裁到正文区,
/// 横向滚出去的线不压到行号上)。
pub(super) fn paint_indent_guides(
    state: &EditorState,
    geom: &EditorGeometry,
    style: IndentStyle,
    window: &mut Window,
) {
    let (Some(first), Some(last)) = (geom.rows.first(), geom.rows.last()) else {
        return;
    };
    let Some(space) = space_width(state, geom) else {
        return;
    };
    let rope = state.text();
    let line_count = rope.lines_len();
    let indent_of = |line: usize| indent_columns(rope.slice_line(line).chars());
    let (min, max) = (first.line, last.line);
    let cursor = state.cursor_position().line as usize;
    // 当前块要从光标扫到视口:光标在视口外时把它那一段一起算上,太远就不亮
    let lo = min.min(cursor).saturating_sub(1);
    let hi = (max.max(cursor) + 2).min(line_count);
    let near = hi.saturating_sub(lo) <= ACTIVE_SPAN_MAX;
    let span = if near {
        lo..hi
    } else {
        min.saturating_sub(1)..(max + 2).min(line_count)
    };
    let levels = line_levels(span, line_count, style, indent_of);
    let active = near
        .then(|| active_guide(&levels, cursor, min, max, line_count))
        .flatten();
    let segments = guide_segments(&geom.rows, &levels, active);
    if segments.is_empty() {
        return;
    }
    let clip = Bounds::from_corners(
        point(geom.text_left, geom.input.origin.y),
        geom.input.bottom_right(),
    );
    let (normal, lit) = (ui::border_strong(), ui::text_muted());
    window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
        for seg in &segments {
            let x = geom.line_left + space * (seg.index * style.unit) as f32;
            window.paint_quad(fill(
                Bounds::new(
                    point(x, seg.top),
                    size(px(GUIDE_WIDTH), seg.bottom - seg.top),
                ),
                if seg.active { lit } else { normal },
            ));
        }
    });
}

/// 一个空格的宽度:量可见行里第一段行首空格(用户可以把编辑器字族换成非等宽字,
/// 所以量空格本身,不拿别的字符代替)。可见行都没有行首空格时 `None` —— 那这一屏
/// 本来也几乎没有线可画。
fn space_width(state: &EditorState, geom: &EditorGeometry) -> Option<Pixels> {
    let rope = state.text();
    geom.rows.iter().find_map(|row| {
        let spaces = rope
            .slice_line(row.line)
            .chars()
            .take_while(|c| *c == ' ')
            .count();
        if spaces == 0 {
            return None;
        }
        let start = rope.line_start_offset(row.line);
        let bounds = state.range_to_bounds(&(start..start + spaces))?;
        let width = bounds.size.width / spaces as f32;
        (width > px(0.)).then_some(width)
    })
}

#[cfg(test)]
#[path = "indent_guides_tests.rs"]
mod tests;
