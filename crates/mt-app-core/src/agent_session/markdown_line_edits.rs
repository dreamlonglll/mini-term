//! 输入框的 Markdown 行键（R1#41，移植 orca `native-chat-markdown-line-edits.ts` /
//! `native-chat-markdown-lines.ts` / `native-chat-markdown-list-items.ts`）。
//!
//! 只改纯文本（发给 agent 的就是用户看到的这段文字），不做任何富文本：
//! - 围栏代码块里 Enter 换行并保留本行缩进，**不发送**；未闭合的块末尾连着两个空行再按 Enter，
//!   自动补上闭合围栏并跳到块下面；
//! - Shift+Enter 在列表项里续写下一项（有序列表顺带重排后续编号），空项则结束这一层列表；
//! - Tab / Shift+Tab 缩进 / 反缩进代码块里选中的行，或把光标所在的列表项嵌进上一项 / 提出一层；
//! - 光标停在草稿末尾的闭合围栏上时 ↓ / → 跳到块下面（补一个换行）。
//!
//! 偏移量一律是 UTF-8 字节偏移（gpui 输入框的 `cursor()` / `selected_range()` 口径）；
//! Markdown 的结构字符都是 ASCII，按字节切不会切进多字节字符。

use std::collections::HashSet;

/// 对原文的一处替换；同一次编辑里的替换互不重叠。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarkdownTextChange {
    pub from: usize,
    pub to: usize,
    pub text: String,
}

/// 一次行键编辑：按 `from` 升序排好的替换，加上编辑后的选区。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarkdownTextEdit {
    pub changes: Vec<MarkdownTextChange>,
    /// 编辑后文本里的选区（`start == end` 是光标）。
    pub selection: (usize, usize),
}

/// 参与行键的按键。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkdownKey {
    Enter,
    Tab,
    ArrowDown,
    ArrowRight,
}

const INDENT: &str = "  ";

fn change(from: usize, to: usize, text: impl Into<String>) -> MarkdownTextChange {
    MarkdownTextChange {
        from,
        to,
        text: text.into(),
    }
}

// ─── 行与列 ───────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Line {
    start: usize,
    end: usize,
}

impl Line {
    fn text<'a>(&self, text: &'a str) -> &'a str {
        &text[self.start..self.end]
    }
}

fn line_at(text: &str, offset: usize) -> Line {
    let offset = offset.min(text.len());
    let start = text[..offset].rfind('\n').map_or(0, |i| i + 1);
    let end = text[offset..].find('\n').map_or(text.len(), |i| offset + i);
    Line { start, end }
}

fn leading_space(text: &str) -> &str {
    let n = text
        .bytes()
        .take_while(|b| *b == b' ' || *b == b'\t')
        .count();
    &text[..n]
}

/// 制表位每 4 列一个（Markdown 的算法）；从第 `from` 列起算，返回占了几列。
fn columns(space: &str, from: usize) -> usize {
    let mut column = from;
    for ch in space.chars() {
        column = if ch == '\t' {
            column + 4 - column % 4
        } else {
            column + 1
        };
    }
    column - from
}

/// 原文里的 `offset` 经过这些（已排序的）替换后落到哪；落在被替换的区间里就去替换文本的末尾。
fn map_offset(changes: &[MarkdownTextChange], offset: usize) -> usize {
    let mut shift: isize = 0;
    for c in changes {
        if c.from > offset {
            break;
        }
        if c.to > offset {
            return (c.from as isize + shift) as usize + c.text.len();
        }
        shift += c.text.len() as isize - (c.to - c.from) as isize;
    }
    (offset as isize + shift) as usize
}

fn is_blank(text: &str) -> bool {
    text.trim().is_empty()
}

// ─── 围栏 ─────────────────────────────────────────────────

/// 围栏符（三个以上的 `` ` `` 或 `~`）与它起始的列。
#[derive(Clone, Debug, PartialEq, Eq)]
struct Fence {
    marker: String,
    column: usize,
}

/// 列表标记（`-` `*` `+` 或 `1.` `1)`）在 `at` 处、后面跟着至少一个空白：返回标记后空白结束的位置。
fn list_marker_end(line: &str, at: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut j = at;
    match bytes.get(j)? {
        b'-' | b'*' | b'+' => j += 1,
        b'0'..=b'9' => {
            let digits = bytes[j..].iter().take_while(|b| b.is_ascii_digit()).count();
            if digits > 9 {
                return None;
            }
            j += digits;
            if !matches!(bytes.get(j), Some(b'.') | Some(b')')) {
                return None;
            }
            j += 1;
        }
        _ => return None,
    }
    let spaces = bytes[j..]
        .iter()
        .take_while(|b| **b == b' ' || **b == b'\t')
        .count();
    (spaces > 0).then_some(j + spaces)
}

/// 从 `at` 起一段同一字符的围栏符（三个以上的 `` ` `` 或 `~`）的长度。
fn fence_run(line: &str, at: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    let ch = *bytes.get(at)?;
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let run = bytes[at..].iter().take_while(|b| **b == ch).count();
    (run >= 3).then_some(run)
}

/// 开围栏：在行首，或在一行列表项的正文开头。
fn opening_fence(line: &str) -> Option<Fence> {
    let lead = leading_space(line).len();
    let try_at = |at: usize| -> Option<Fence> {
        let run = fence_run(line, at)?;
        let marker = &line[at..at + run];
        // 反引号围栏的信息串里不能再有反引号：同一行的 ```x``` 是行内代码
        if marker.starts_with('`') && line[at + run..].contains('`') {
            return None;
        }
        Some(Fence {
            marker: marker.to_string(),
            column: columns(&line[..at], 0),
        })
    };
    if let Some(after_marker) = list_marker_end(line, lead)
        && let Some(f) = try_at(after_marker)
    {
        return Some(f);
    }
    try_at(lead)
}

/// 比开围栏多缩进三列以上的围栏行算代码，不算闭合。
fn closes_fence(line: &str, open: &Fence) -> bool {
    let lead = leading_space(line);
    let Some(run) = fence_run(line, lead.len()) else {
        return false;
    };
    let rest = &line[lead.len() + run..];
    rest.bytes().all(|b| b == b' ' || b == b'\t')
        && line.as_bytes()[lead.len()] == open.marker.as_bytes()[0]
        && run >= open.marker.len()
        && columns(lead, 0) <= open.column + 3
}

// ─── 列表项 ───────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ordered {
    number: u64,
    digits: usize,
    delimiter: u8,
}

/// 一个列表项的标记与正文起点。
#[derive(Clone, Debug, PartialEq, Eq)]
struct ListItem {
    indent: String,
    width: usize,
    bullet: Option<u8>,
    ordered: Option<Ordered>,
    task: bool,
    /// 正文（标记、间距、复选框之后）开始的字节位置。
    content_start: usize,
    /// 嵌套项的标记该挪到的列。
    content_column: usize,
}

/// `* * *`、`- - -` 是分隔线，不是列表项。
fn is_thematic_break(line: &str) -> bool {
    let spaces = line.bytes().take_while(|b| *b == b' ').count();
    if spaces > 3 {
        return false;
    }
    let rest = &line.as_bytes()[spaces..];
    let Some(&c) = rest.first() else {
        return false;
    };
    if !matches!(c, b'-' | b'*' | b'_') {
        return false;
    }
    rest[1..]
        .iter()
        .all(|b| *b == c || *b == b' ' || *b == b'\t')
        && rest[1..].iter().filter(|b| **b == c).count() >= 2
}

fn is_atx_heading(line: &str) -> bool {
    let spaces = line.bytes().take_while(|b| *b == b' ').count();
    if spaces > 3 {
        return false;
    }
    let rest = &line.as_bytes()[spaces..];
    let hashes = rest.iter().take_while(|b| **b == b'#').count();
    (1..=6).contains(&hashes) && matches!(rest.get(hashes), None | Some(b' ') | Some(b'\t'))
}

fn parse_list_item(line: &str) -> Option<ListItem> {
    if is_thematic_break(line) {
        return None;
    }
    let indent = leading_space(line);
    let bytes = line.as_bytes();
    let at = indent.len();
    let head_end = list_marker_end(line, at)?;
    let (bullet, ordered, marker_len) = match bytes[at] {
        b @ (b'-' | b'*' | b'+') => (Some(b), None, 1),
        _ => {
            let digits = bytes[at..]
                .iter()
                .take_while(|b| b.is_ascii_digit())
                .count();
            let number = line[at..at + digits].parse::<u64>().ok()?;
            let delimiter = bytes[at + digits];
            (
                None,
                Some(Ordered {
                    number,
                    digits,
                    delimiter,
                }),
                digits + 1,
            )
        }
    };
    let space = &line[at + marker_len..head_end];
    // `[ ]` / `[x]` 复选框（后面跟空白或行尾）
    let after = &line[head_end..];
    let task_len = {
        let b = after.as_bytes();
        if b.len() >= 3 && b[0] == b'[' && matches!(b[1], b' ' | b'x' | b'X') && b[2] == b']' {
            let ws = b[3..]
                .iter()
                .take_while(|c| **c == b' ' || **c == b'\t')
                .count();
            (ws > 0 || b.len() == 3).then_some(3 + ws)
        } else {
            None
        }
    };
    let width = columns(indent, 0);
    let marker_end = width + marker_len;
    let padding = columns(space, marker_end);
    Some(ListItem {
        indent: indent.to_string(),
        width,
        bullet,
        ordered,
        task: task_len.is_some(),
        content_start: head_end + task_len.unwrap_or(0),
        // 间距超过四列就是缩进代码，正文算在标记后一列
        content_column: marker_end
            + if (1..=4).contains(&padding) {
                padding
            } else {
                1
            },
    })
}

// ─── 按行扫描围栏代码块 ───────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
struct FencedBlock {
    fence: Fence,
    open: Line,
    /// 容纳这个块的列表项正文起始列；不在列表里为 0。
    container: usize,
}

#[derive(Clone, Debug)]
struct FencedLine {
    line: Line,
    block: Option<FencedBlock>,
    closes: bool,
}

/// 从 `from` 起逐行给出它打开 / 延续 / 闭合的围栏代码块。列表项里打开的块随列表项结束：
/// 遇到第一行缩进不到项正文的非空行就算结束。
struct FencedLines<'a> {
    text: &'a str,
    start: usize,
    /// 此刻打开着的列表项（宽度、正文列），最里层在最后。
    items: Vec<(usize, usize)>,
    block: Option<FencedBlock>,
    /// 上一行是不是段落正文（只有部分列表项能打断段落）。
    paragraph: bool,
}

fn fenced_lines(text: &str, from: usize) -> FencedLines<'_> {
    FencedLines {
        text,
        start: from,
        items: Vec::new(),
        block: None,
        paragraph: false,
    }
}

impl Iterator for FencedLines<'_> {
    type Item = FencedLine;

    fn next(&mut self) -> Option<FencedLine> {
        if self.start > self.text.len() {
            return None;
        }
        let line = line_at(self.text, self.start);
        self.start = line.end + 1;
        let ltext = line.text(self.text);
        let blank = is_blank(ltext);
        let indent = columns(leading_space(ltext), 0);
        if let Some(b) = &self.block
            && !blank
            && indent < b.container
        {
            self.block = None;
        }
        if let Some(block) = self.block.clone() {
            let closes = closes_fence(ltext, &block.fence);
            if closes {
                self.block = None;
            }
            self.paragraph = false;
            return Some(FencedLine {
                line,
                block: Some(block),
                closes,
            });
        }
        let listed = if blank { None } else { parse_list_item(ltext) };
        // 新列表要打断段落，只能是非空项、有序时从 1 开始
        let item = match listed {
            Some(l)
                if self.paragraph
                    && !self.items.iter().any(|(w, _)| *w == l.width)
                    && (l.ordered.is_some_and(|o| o.number != 1)
                        || is_blank(&ltext[l.content_start..])) =>
            {
                None
            }
            other => other,
        };
        let floor = item.as_ref().map_or(indent, |i| i.width);
        while !blank && self.items.last().is_some_and(|(_, col)| *col > floor) {
            self.items.pop();
        }
        if let Some(i) = &item {
            self.items.push((i.width, i.content_column));
        }
        let fence = opening_fence(ltext);
        let has_fence = fence.is_some();
        self.block = fence.map(|fence| FencedBlock {
            fence,
            open: line,
            container: self.items.last().map_or(0, |(_, col)| *col),
        });
        self.paragraph = !blank
            && item.is_none()
            && !has_fence
            && !is_thematic_break(ltext)
            && !is_atx_heading(ltext);
        Some(FencedLine {
            line,
            block: self.block.clone(),
            closes: false,
        })
    }
}

/// 围栏代码块里（含闭合行）每一行的起点。
fn fenced_line_starts(text: &str) -> HashSet<usize> {
    fenced_lines(text, 0)
        .filter(|fl| {
            fl.block
                .as_ref()
                .is_some_and(|b| b.open.start != fl.line.start)
        })
        .map(|fl| fl.line.start)
        .collect()
}

/// 从头读起，`offset` 所在行属于哪个围栏代码块；闭合行上返回 `None`。
fn code_block_at(text: &str, offset: usize) -> Option<FencedBlock> {
    let target = line_at(text, offset).start;
    fenced_lines(text, 0)
        .find(|fl| fl.line.start == target)
        .and_then(|fl| if fl.closes { None } else { fl.block })
}

// ─── 代码块里的 Enter / Tab ────────────────────────────────

/// 换行并保留本行缩进；未闭合块末尾连着两个空行时补上闭合围栏。
fn code_line_break(
    text: &str,
    start: usize,
    end: usize,
    block: &FencedBlock,
) -> Vec<MarkdownTextChange> {
    let line = line_at(text, start);
    let above = (line.start > block.open.start).then(|| line_at(text, line.start - 1));
    // 列表项里的代码对齐到围栏的列（项标记之后）
    let fence_indent = " ".repeat(block.fence.column);
    if start == end
        && let Some(above) = above
        && above.start > block.open.start
        && is_blank(above.text(text))
        && is_blank(&text[line.start..])
    {
        let close = format!("\n{fence_indent}{}\n", block.fence.marker);
        return vec![change(above.start - 1, text.len(), close)];
    }
    let indent = if line.start == block.open.start {
        fence_indent
    } else {
        leading_space(&text[line.start..start]).to_string()
    };
    vec![change(start, end, format!("\n{indent}"))]
}

/// 够到第 `column` 列的那段前导空白长度（不够长就是全部）。
fn container_prefix(line: &str, column: usize) -> usize {
    let space = leading_space(line);
    let mut length = 0;
    while length < space.len() && columns(&space[..length], 0) < column {
        length += 1;
    }
    length
}

fn indent_code(
    text: &str,
    start: usize,
    end: usize,
    block: &FencedBlock,
    outdent: bool,
) -> Option<Vec<MarkdownTextChange>> {
    // 选区结束在某行行首时不动那一行（同代码编辑器）
    let stop = if end > start && line_at(text, end).start == end {
        end - 1
    } else {
        end
    };
    let first = line_at(text, start);
    let last = if stop == start {
        Some(block.clone())
    } else {
        code_block_at(text, stop)
    };
    if first.start == block.open.start || last.map(|b| b.open.start) != Some(block.open.start) {
        return None;
    }
    if start == end && !outdent {
        return Some(vec![change(start, start, INDENT)]);
    }
    let mut changes = Vec::new();
    let mut line = first;
    loop {
        let ltext = line.text(text);
        // 反缩进保留把这一行留在块里的列表项缩进
        let kept = if outdent {
            container_prefix(ltext, block.container)
        } else {
            0
        };
        let cut = if outdent {
            let rest = &ltext.as_bytes()[kept..];
            if rest.first() == Some(&b' ') {
                if rest.get(1) == Some(&b' ') { 2 } else { 1 }
            } else if rest.first() == Some(&b'\t') {
                1
            } else {
                0
            }
        } else {
            0
        };
        if cut > 0 || (!outdent && !ltext.is_empty()) {
            let from = line.start + kept;
            changes.push(change(from, from + cut, if outdent { "" } else { INDENT }));
        }
        if line.end >= stop {
            return Some(changes);
        }
        line = line_at(text, line.end + 1);
    }
}

/// 草稿末尾的闭合围栏上按 ↓ / →：跳到块下面（闭合行本身还画在代码框里）。
fn exit_trailing_code_block(
    text: &str,
    start: usize,
    end: usize,
    key: MarkdownKey,
    shift: bool,
) -> Option<MarkdownTextEdit> {
    if shift || start != end {
        return None;
    }
    let line = line_at(text, start);
    if line.end != text.len() || (key == MarkdownKey::ArrowRight && start != line.end) {
        return None;
    }
    let entry = fenced_lines(text, 0).find(|e| e.line.start == line.start)?;
    entry.closes.then(|| MarkdownTextEdit {
        changes: vec![change(text.len(), text.len(), "\n")],
        selection: (text.len() + 1, text.len() + 1),
    })
}

// ─── 列表项 ───────────────────────────────────────────────

fn pad_number(number: u64, digits: usize) -> String {
    format!("{number:0digits$}")
}

fn next_marker(item: &ListItem) -> String {
    let marker = match item.ordered {
        Some(o) => format!(
            "{}{}",
            pad_number(o.number + 1, o.digits),
            o.delimiter as char
        ),
        None => (item.bullet.unwrap_or(b'-') as char).to_string(),
    };
    format!(
        "{}{marker} {}",
        item.indent,
        if item.task { "[ ] " } else { "" }
    )
}

/// 某行上方的列表项，由近及远。空行与缩进的续写正文属于列表；顶格的非列表行结束列表。
fn items_above(text: &str, line: Line) -> Vec<ListItem> {
    let code = fenced_line_starts(&text[..line.start]);
    let mut out = Vec::new();
    let mut start = line.start;
    while start > 0 {
        let above = line_at(text, start - 1);
        start = above.start;
        let atext = above.text(text);
        // 代码示例里的数字是正文，不是列表项
        let item = if code.contains(&above.start) {
            None
        } else {
            parse_list_item(atext)
        };
        if let Some(item) = item {
            out.push(item);
        } else if !is_blank(atext)
            && !atext.starts_with([' ', '\t'])
            && !code.contains(&above.start)
        {
            break;
        }
    }
    out
}

fn parent_item(text: &str, line: Line, width: usize) -> Option<ListItem> {
    if width == 0 {
        return None;
    }
    items_above(text, line)
        .into_iter()
        .find(|a| a.width < width)
}

/// `line` 之后、挂在 `width` 列标记下的行，直到第一行缩进不超过 `width` 的非空行。空行跳过；
/// 围栏代码的正文算「比什么都深」（`usize::MAX`），开围栏的项在项还在时拥有下面的代码。
fn lines_under(text: &str, line: Line, width: isize) -> Vec<(Line, usize)> {
    let mut out = Vec::new();
    for fl in fenced_lines(text, line.start) {
        let below = fl.line;
        if below.start == line.start {
            continue;
        }
        if fl
            .block
            .as_ref()
            .is_some_and(|b| b.open.start != below.start)
        {
            out.push((below, usize::MAX));
            continue;
        }
        let btext = below.text(text);
        if is_blank(btext) {
            continue;
        }
        let indent = columns(leading_space(btext), 0);
        if indent as isize <= width {
            break;
        }
        out.push((below, indent));
    }
    out
}

/// 从 `next` 起给 `item` 所在列表里 `line` 之后的有序项重新编号，直到列表结束。
fn renumber_following(
    text: &str,
    line: Line,
    item: Option<&ListItem>,
    next: Option<u64>,
) -> Vec<MarkdownTextChange> {
    let Some(item) = item else {
        return Vec::new();
    };
    let Some(ordered) = item.ordered else {
        return Vec::new();
    };
    let mut next = next.unwrap_or(ordered.number + 2);
    let mut changes = Vec::new();
    for (below, indent) in lines_under(text, line, item.width as isize - 1) {
        if indent > item.width {
            continue;
        }
        let Some(sibling) = parse_list_item(below.text(text)) else {
            break;
        };
        let Some(sib) = sibling.ordered.filter(|o| o.delimiter == ordered.delimiter) else {
            break;
        };
        let from = below.start + sibling.indent.len();
        let number = pad_number(next, sib.digits);
        next += 1;
        if number != text[from..from + sib.digits] {
            let delta = number.len() as isize - sib.digits as isize;
            changes.push(change(from, from + sib.digits, number));
            // 9 变 10 时项正文挪一列，挂在它下面的跟着挪
            changes.extend(shift_children(text, below, sibling.width, delta));
        }
    }
    changes
}

/// 把挂在 `width` 列项下面的行平移 `delta` 列，跟着项一起动。
fn shift_children(text: &str, line: Line, width: usize, delta: isize) -> Vec<MarkdownTextChange> {
    if delta == 0 {
        return Vec::new();
    }
    lines_under(text, line, width as isize)
        .into_iter()
        // 嵌套代码里的空行没有缩进可挪
        .filter(|(below, _)| below.start != below.end)
        .map(|(below, _)| {
            let space = leading_space(below.text(text));
            // 一律换成空格，免得一个制表符吞掉或藏起这一步
            let kept = (columns(space, 0) as isize + delta).max(0) as usize;
            change(below.start, below.start + space.len(), " ".repeat(kept))
        })
        .collect()
}

/// 列表项上的 Shift+Enter：下一项的标记；空项结束这一层列表。
fn list_line_break(text: &str, caret: usize) -> Option<Vec<MarkdownTextChange>> {
    let line = line_at(text, caret);
    let ltext = line.text(text);
    let item = parse_list_item(ltext)?;
    // 光标在标记里或标记前：普通换行
    if caret < line.start + item.content_start {
        return None;
    }
    if !is_blank(&ltext[item.content_start..]) {
        let mut changes = vec![change(caret, caret, format!("\n{}", next_marker(&item)))];
        changes.extend(renumber_following(text, line, Some(&item), None));
        return Some(changes);
    }
    // 空项变成上一层列表的下一项，或者一个空行
    let parent = parent_item(text, line, item.width);
    let mut changes = vec![change(
        line.start,
        line.end,
        parent.as_ref().map(next_marker).unwrap_or_default(),
    )];
    changes.extend(renumber_following(text, line, parent.as_ref(), None));
    Some(changes)
}

struct Move {
    indent: String,
    number: String,
    renumbered: Vec<MarkdownTextChange>,
}

/// Tab 把光标所在项嵌到上一项下面；Shift+Tab 提出一层。
fn indent_list_item(text: &str, caret: usize, outdent: bool) -> Option<Vec<MarkdownTextChange>> {
    let line = line_at(text, caret);
    let item = parse_list_item(line.text(text))?;
    let mv = if outdent {
        outdent_item(text, line, &item)?
    } else {
        indent_item(text, line, &item)?
    };
    let digits = item.ordered.map_or(0, |o| o.digits);
    // 空编号保留项自己的标记
    let replaced = item.indent.len() + if mv.number.is_empty() { 0 } else { digits };
    let number_delta = if mv.number.is_empty() {
        0
    } else {
        mv.number.len() as isize - digits as isize
    };
    let mut changes = vec![change(
        line.start,
        line.start + replaced,
        format!("{}{}", mv.indent, mv.number),
    )];
    // 嵌套的行跟着项正文走，编号变宽变窄也会挪它
    changes.extend(shift_children(
        text,
        line,
        item.width,
        columns(&mv.indent, 0) as isize - item.width as isize + number_delta,
    ));
    changes.extend(mv.renumbered);
    Some(changes)
}

fn indent_item(text: &str, line: Line, item: &ListItem) -> Option<Move> {
    let mut child: Option<ListItem> = None;
    for above in items_above(text, line) {
        if above.width < item.width {
            break;
        }
        if above.width > item.width {
            child = match child {
                Some(c) if c.width <= above.width => Some(c),
                _ => Some(above),
            };
            continue;
        }
        // 嵌到上面的同级项下，它已有子列表就并进去
        let continues = matches!(
            (child.as_ref().and_then(|c| c.ordered), item.ordered),
            (Some(c), Some(i)) if c.delimiter == i.delimiter
        );
        let indent = match &child {
            Some(c) => c.indent.clone(),
            None => format!(
                "{}{}",
                above.indent,
                " ".repeat(above.content_column.saturating_sub(above.width))
            ),
        };
        let number = match item.ordered {
            Some(_) if continues => (child.as_ref()?.ordered?.number + 1).to_string(),
            Some(_) => "1".to_string(),
            None => String::new(),
        };
        return Some(Move {
            indent,
            number,
            renumbered: renumber_following(text, line, Some(item), item.ordered.map(|o| o.number)),
        });
    }
    // 第一项上面没有可嵌的
    None
}

fn outdent_item(text: &str, line: Line, item: &ListItem) -> Option<Move> {
    if item.indent.is_empty() {
        return None;
    }
    let parent = parent_item(text, line, item.width);
    let continues = matches!(
        (parent.as_ref().and_then(|p| p.ordered), item.ordered),
        (Some(p), Some(i)) if p.delimiter == i.delimiter
    );
    let indent = match &parent {
        Some(p) => p.indent.clone(),
        None => {
            let s = &item.indent;
            if let Some(rest) = s.strip_prefix('\t') {
                rest.to_string()
            } else {
                let n = s.bytes().take_while(|b| *b == b' ').count().min(2);
                s[n..].to_string()
            }
        }
    };
    let number = if continues {
        (parent.as_ref()?.ordered?.number + 1).to_string()
    } else {
        String::new()
    };
    let mut renumbered =
        renumber_following(text, line, parent.as_ref().filter(|_| continues), None);
    // 留下的同级项变成一个子列表，要从 1 开始才能打断段落
    renumbered.extend(renumber_following(text, line, Some(item), Some(1)));
    Some(Move {
        indent,
        number,
        renumbered,
    })
}

// ─── 入口 ─────────────────────────────────────────────────

/// 围栏代码块里 Enter 换行而不发送（Shift+Enter 同样，手机的回车）；Shift+Enter 还续写列表。
/// Tab / Shift+Tab 缩进代码块里选中的行，或嵌套光标所在的列表项。草稿末尾闭合围栏上的
/// ↓ / → 跳到块下面。返回 `None` 时按键照常（发送、普通换行、移光标）。
///
/// `start` / `end` 是选区的字节偏移（`start <= end`）。
pub fn markdown_key_edit(
    text: &str,
    start: usize,
    end: usize,
    key: MarkdownKey,
    shift: bool,
) -> Option<MarkdownTextEdit> {
    let (start, end) = (start.min(text.len()), end.min(text.len()));
    if !text.is_char_boundary(start) || !text.is_char_boundary(end) || start > end {
        return None;
    }
    if matches!(key, MarkdownKey::ArrowDown | MarkdownKey::ArrowRight) {
        return exit_trailing_code_block(text, start, end, key, shift);
    }
    let mut changes = if let Some(block) = code_block_at(text, start) {
        if key == MarkdownKey::Tab {
            indent_code(text, start, end, &block, shift)
        } else {
            Some(code_line_break(text, start, end, &block))
        }
    } else if start == end && (key == MarkdownKey::Tab || shift) {
        if key == MarkdownKey::Tab {
            indent_list_item(text, start, shift)
        } else {
            list_line_break(text, start)
        }
    } else {
        None
    }?;
    if changes.is_empty() {
        return None;
    }
    changes.sort_by_key(|c| c.from);
    let selection = (map_offset(&changes, start), map_offset(&changes, end));
    Some(MarkdownTextEdit { changes, selection })
}

/// 把编辑的（已排序）替换应用到它针对的那段文本上。
pub fn apply_markdown_text_edit(text: &str, edit: &MarkdownTextEdit) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    let mut copied = 0;
    for c in &edit.changes {
        out.push_str(&text[copied..c.from]);
        out.push_str(&c.text);
        copied = c.to;
    }
    out.push_str(&text[copied..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `«` `»` 标选区，`|` 标光标；结果同样标注，不改就是 `None`（与 orca 测试同一写法）。
    fn key(name: MarkdownKey, shift: bool, marked: &str) -> Option<String> {
        let (start, end) = if let Some(caret) = marked.find('|') {
            (caret, caret)
        } else {
            let s = marked.find('«').unwrap();
            // `»` 前面还有一个 `«`（2 字节）
            (s, marked.find('»').unwrap() - '«'.len_utf8())
        };
        let text: String = marked
            .chars()
            .filter(|c| !matches!(c, '|' | '«' | '»'))
            .collect();
        let edit = markdown_key_edit(&text, start, end, name, shift)?;
        let next = apply_markdown_text_edit(&text, &edit);
        let (from, to) = edit.selection;
        let (open, close) = if from == to { ("|", "") } else { ("«", "»") };
        Some(format!(
            "{}{open}{}{close}{}",
            &next[..from],
            &next[from..to],
            &next[to..]
        ))
    }
    fn enter(m: &str) -> Option<String> {
        key(MarkdownKey::Enter, false, m)
    }
    fn line_break(m: &str) -> Option<String> {
        key(MarkdownKey::Enter, true, m)
    }
    fn tab(m: &str) -> Option<String> {
        key(MarkdownKey::Tab, false, m)
    }
    fn shift_tab(m: &str) -> Option<String> {
        key(MarkdownKey::Tab, true, m)
    }
    fn arrow_down(m: &str) -> Option<String> {
        key(MarkdownKey::ArrowDown, false, m)
    }
    fn arrow_right(m: &str) -> Option<String> {
        key(MarkdownKey::ArrowRight, false, m)
    }
    fn s(v: &str) -> Option<String> {
        Some(v.to_string())
    }

    #[test]
    fn 代码块里_enter_换行并保留缩进() {
        assert_eq!(enter("\n```ts|"), s("\n```ts\n|"));
        assert_eq!(
            enter("```\n  return 1|\n```"),
            s("```\n  return 1\n  |\n```")
        );
        assert_eq!(enter("~~~~\na\n```|"), s("~~~~\na\n```\n|"));
        // 闭合围栏已经结束了块，从它上面 Enter 就是发送
        assert_eq!(enter("```\na\n```|"), None);
        assert_eq!(enter("```\na\n```\nsend me|"), None);
        assert_eq!(enter("run ```ls``` now|"), None);
        assert_eq!(enter("- item|"), None);
        assert_eq!(enter("- ```js|"), s("- ```js\n  |"));
        assert_eq!(enter("- ```js\n  x|"), s("- ```js\n  x\n  |"));
        // 顶格的围栏结束了列表项连同它的块，然后自己开一个新块
        assert_eq!(
            enter("- ```js\n  x\n```\nmore code|"),
            s("- ```js\n  x\n```\nmore code\n|")
        );
        assert_eq!(enter("- ```js\n  x\nsend me|"), None);
        // 分隔线不是列表项；从 2 编号的列表打断不了段落
        assert_eq!(enter("* * *\n  ```js\ncode|"), s("* * *\n  ```js\ncode\n|"));
        assert_eq!(
            enter("intro\n2. text\n   ```js\ncode|"),
            s("intro\n2. text\n   ```js\ncode\n|")
        );
        assert_eq!(enter("intro\n\n2. text\n   ```js\nsend me|"), None);
        assert_eq!(enter("1. a\n   more\n2. ```js\n   x\nsend me|"), None);
        // 缩进四列的围栏行是代码，块还开着
        assert_eq!(enter("```\nx\n    ```|"), s("```\nx\n    ```\n    |"));
    }

    #[test]
    fn 未闭合块末尾两个空行_补上闭合围栏() {
        assert_eq!(enter("```py\nx = 1\n\n|"), s("```py\nx = 1\n```\n|"));
        assert_eq!(enter("  ````\nx\n\n  |"), s("  ````\nx\n  ````\n|"));
        assert_eq!(enter("```\nx\n\n|\n```"), s("```\nx\n\n\n|\n```"));
    }

    #[test]
    fn 续写列表_重排编号_空项结束() {
        assert_eq!(line_break("- [x] done|"), s("- [x] done\n- [ ] |"));
        assert_eq!(line_break("09) a|"), s("09) a\n10) |"));
        assert_eq!(
            line_break("1. a|\n2. b\n\n3. c"),
            s("1. a\n2. |\n3. b\n\n4. c")
        );
        assert_eq!(
            line_break("8. h|\n9. i\n   - sub"),
            s("8. h\n9. |\n10. i\n    - sub")
        );
        assert_eq!(
            line_break("8. h|\n9. ```\n   x\n   ```\n10. tail"),
            s("8. h\n9. |\n10. ```\n    x\n    ```\n11. tail")
        );
        assert_eq!(
            line_break("8. h|\n9. ```\n   x\n10. tail"),
            s("8. h\n9. |\n10. ```\n    x\n11. tail")
        );
        assert_eq!(
            line_break("8. h|\n9. ```\n   x\n\noutside"),
            s("8. h\n9. |\n10. ```\n    x\n\noutside")
        );
        assert_eq!(
            line_break("1. a|\n2. b\n   ```\n   3. code\n   ```\n3. c"),
            s("1. a\n2. |\n3. b\n   ```\n   3. code\n   ```\n4. c")
        );
        assert_eq!(
            line_break("1. a|\n  ~~~\n2. text\n  ~~~"),
            s("1. a\n2. |\n  ~~~\n2. text\n  ~~~")
        );
        assert_eq!(line_break("- one\n- |"), s("- one\n|"));
        assert_eq!(
            line_break("1. a\n   - b\n   - |\n2. c"),
            s("1. a\n   - b\n2. |\n3. c")
        );
        assert_eq!(
            line_break("1. p\n   - a\n\n   - |"),
            s("1. p\n   - a\n\n2. |")
        );
        assert_eq!(line_break("-|"), None);
        assert_eq!(line_break("|- one"), None);
    }

    #[test]
    fn tab_与_shift_tab_嵌套与提出列表项() {
        assert_eq!(tab("- a\n- b|\n  - c\n- d"), s("- a\n  - b|\n    - c\n- d"));
        assert_eq!(
            tab("- a\n- b|\n  body\n\n  more\n- c"),
            s("- a\n  - b|\n    body\n\n    more\n- c")
        );
        assert_eq!(tab("1. a\n2. b|\n3. c"), s("1. a\n   1. b|\n2. c"));
        assert_eq!(tab("- a\n  - b\n- c|"), s("- a\n  - b\n  - c|"));
        assert_eq!(shift_tab("- a\n  - b|\n    - c"), s("- a\n- b|\n  - c"));
        assert_eq!(shift_tab("- a\n  - b|\n\t- c"), s("- a\n- b|\n  - c"));
        assert_eq!(tab("- a\n- b|\n\t- c"), s("- a\n  - b|\n      - c"));
        assert_eq!(
            shift_tab("1. p\n   1. a|\n   2. b"),
            s("1. p\n2. a|\n   1. b")
        );
        assert_eq!(shift_tab("1. a\n   1. b|\n2. c"), s("1. a\n2. b|\n3. c"));
        assert_eq!(tab("- first|"), None);
        assert_eq!(
            tab("1. a\n   ```\n   8. example\n   ```\n2. b|"),
            s("1. a\n   ```\n   8. example\n   ```\n   1. b|")
        );
        assert_eq!(
            shift_tab("9. p\n   1. c|\n      ```\n      x\n      ```"),
            s("9. p\n10. c|\n    ```\n    x\n    ```")
        );
        assert_eq!(shift_tab("- a|"), None);
    }

    #[test]
    fn 末尾闭合围栏上_下与右跳出代码块() {
        assert_eq!(arrow_down("```ts\nhello\n```|"), s("```ts\nhello\n```\n|"));
        assert_eq!(arrow_down("```ts\nhello\n|```"), s("```ts\nhello\n```\n|"));
        assert_eq!(arrow_right("```ts\nhello\n```|"), s("```ts\nhello\n```\n|"));
        assert_eq!(arrow_right("```ts\nhello\n|```"), None);
        assert_eq!(arrow_down("~~~\nhi\n~~~  |"), s("~~~\nhi\n~~~  \n|"));
        assert_eq!(arrow_down("- ```\n  x\n  ```|"), s("- ```\n  x\n  ```\n|"));
        assert_eq!(arrow_down("```\n```|"), s("```\n```\n|"));
        assert_eq!(
            key(MarkdownKey::ArrowDown, true, "```ts\nhello\n```|"),
            None
        );
        assert_eq!(arrow_down("```ts\nhello\n```\nafter|"), None);
        assert_eq!(arrow_down("```ts\nhello\n```|\nafter"), None);
        assert_eq!(arrow_down("```ts\nhello|"), None);
        assert_eq!(arrow_down("```|"), None);
    }

    #[test]
    fn 缩进选区覆盖的代码行() {
        assert_eq!(tab("```\na|\n```"), s("```\na  |\n```"));
        assert_eq!(tab("```\n«a\nb»\n```"), s("```\n  «a\n  b»\n```"));
        assert_eq!(shift_tab("```\n  «a\n\tb»\n```"), s("```\n«a\nb»\n```"));
        assert_eq!(tab("```\n«a\nb\n»```"), s("```\n  «a\n  b\n»```"));
        assert_eq!(shift_tab("```\nflat|\n```"), None);
        // 列表项里的代码保留项的缩进，否则会掉出块
        assert_eq!(shift_tab("- ```js\n  code|"), None);
        assert_eq!(shift_tab("- ```js\n    code|"), s("- ```js\n  code|"));
        assert_eq!(tab("«```\na»"), None);
    }

    #[test]
    fn 中文正文与非字符边界都安全() {
        assert_eq!(enter("```\n  中文|"), s("```\n  中文\n  |"));
        assert_eq!(line_break("- 第一项|"), s("- 第一项\n- |"));
        // 不在字符边界的偏移直接不处理
        let text = "```\n中";
        assert_eq!(
            markdown_key_edit(text, 5, 5, MarkdownKey::Enter, false),
            None
        );
    }
}
