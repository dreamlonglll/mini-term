//! 输入框里的「Image #N」行内 chip 与发送正文里的 `[Image #k]` 标记（R1#18 / R2#33）。
//!
//! 对照 orca：`shared/native-chat/attachments/native-chat-image-reference.ts`（chip 的插入 / 删除）、
//! `NativeChatImageReferencePill.tsx`（编号跟缩略图行走，不在行里写「Image removed」）与
//! `shared/native-chat/transcript/images/native-chat-sent-image-prompt-markers.ts`（标记的去除 /
//! 还原 / 改号，本文件是它的逐条移植）。
//!
//! - chip 是 `img:` 行内 token（[`InlinePillKind::Image`]），身份是**图片路径**：mini-term 的附件没有
//!   独立 id，缩略图行按路径去重。编号不靠 chip 自己记，而是它的图在缩略图行里的位置（第 k 张 =
//!   `Image #k`），删掉前面的图，后面的 chip 跟着变号；
//! - 发送时 chip 换成 `[Image #k]`（k = 这张图在这次发出的图片里的序号，驱动按附件顺序送图，
//!   与 Claude Code / Codex TUI 的写法一致）；图已经从行里移走的 chip 什么都不写；
//! - 用户气泡 / ↑↓ 取回 / 标题 / 大纲把「这次发送自己写进去」的标记去掉（图片已经画在文字上方）：
//!   序号超出这次图片张数的、行内代码与围栏代码块里的、`@"…"` / `@'…'` 文件引用里的原样保留；
//! - 消息退回输入框（回到此处 / 投递失败「编辑」/ 排队编辑退回）时把标记还原成 chip。

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ops::Range;

use super::composer_logic::{InlinePillKind, decode_pill_token_id, encode_pill_token_id};
use super::model::{DraftInlineToken, MessageAttachment};

const MARKER_PREFIX: &str = "[Image #";

// ─── 1. 缩略图行与编号 ───────────────────────────────────────────────

/// 第 `number` 张图的标记 `[Image #number]`：发送正文里的写法，也是 chip 在输入框里的原始文字。
pub fn image_prompt_marker(number: usize) -> String {
    format!("{MARKER_PREFIX}{number}]")
}

/// 缩略图行：附件里的图片路径，按附件顺序（文件引用不占号）。
pub fn image_row(attachments: &[MessageAttachment]) -> Vec<String> {
    attachments
        .iter()
        .filter_map(|a| match a {
            MessageAttachment::LocalImage { path, .. } => Some(path.clone()),
            MessageAttachment::FileMention { .. } => None,
        })
        .collect()
}

/// 一张图在缩略图行里的编号（从 1 数）；不在行里返回 `None`（chip 写「Image removed」）。
pub fn image_row_number(row: &[String], path: &str) -> Option<usize> {
    row.iter().position(|p| p == path).map(|i| i + 1)
}

/// 一条消息带了几张图（它的正文里只有 `1..=张数` 的标记是这次发送写进去的）。
pub fn local_image_count(attachments: &[MessageAttachment]) -> usize {
    attachments
        .iter()
        .filter(|a| matches!(a, MessageAttachment::LocalImage { .. }))
        .count()
}

/// 指向 `path` 的 chip 的 token id。文件名只作说明，里面的 `|` 换掉（id 用它分隔文件名与路径）。
pub fn image_chip_token_id(path: &str, name: &str) -> String {
    encode_pill_token_id(&InlinePillKind::Image {
        path: path.to_string(),
        name: name.replace('|', "_"),
    })
}

/// 这个 token 是不是图片 chip；是的话返回它指向的图片路径。
pub fn image_chip_path(token_id: &str) -> Option<String> {
    match decode_pill_token_id(token_id) {
        Some(InlinePillKind::Image { path, .. }) => Some(path),
        _ => None,
    }
}

/// 一个指向 `path`、编号 `number` 的 chip（起点 `start`）。
pub fn image_chip_token(
    start: usize,
    path: &str,
    name: &str,
    number: usize,
    label: String,
) -> DraftInlineToken {
    let text = image_prompt_marker(number);
    DraftInlineToken {
        start,
        end: start + text.len(),
        id: image_chip_token_id(path, name),
        text,
        label,
    }
}

// ─── 2. 插入 chip 时两侧的空格 ───────────────────────────────────────

/// 在光标处插 chip 时两侧要不要补空格（orca `imageReferenceInsertion`）：光标前有字且不以空白
/// 结尾补一个，光标后不以空白开头补一个（含光标在末尾）；几个 chip 之间各隔一个空格。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChipSpacing {
    pub leading: bool,
    pub trailing: bool,
}

pub fn image_chip_spacing(before: &str, after: &str) -> ChipSpacing {
    ChipSpacing {
        leading: before.chars().next_back().is_some_and(|c| !is_js_space(c)),
        trailing: !after.chars().next().is_some_and(is_js_space),
    }
}

/// 在文本中插入行内图片 chip 时所需的前导分隔（对齐 t3code `leadingBoundary`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChipLeadingBoundary {
    None,
    Space,
    /// 光标紧跟在 Markdown 闭合代码围栏（```` ``` ```` / `~~~`）后：同行插字会破坏闭合围栏、
    /// 把 chip 吞进代码块，因此前导必须换新行。
    Newline,
}

impl ChipLeadingBoundary {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Space => " ",
            Self::Newline => "\n",
        }
    }
}

/// 在已有文本的指定字节区间 `anchor` 处插入一批行内图片 chip 的精确编辑计划
/// （对齐 t3code `inlineContextReferenceReplacement` + `leadingBoundary`）：
/// - 若光标紧跟在闭合代码围栏后，前导补 `\n` 防止破坏代码块边界；
/// - 若 `anchor.end` 后紧跟单个 ASCII 空格，先将其纳入替换区间并在 chip 后补一个空格，
///   既避免双空格，又让光标停在尾随空格之后（继续打字不会与 chip 粘连）；
/// - 若 `anchor.end` 后紧跟换行/制表符等其他空白，保留空白且不在行尾添多余空格。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageChipInsertionPlan {
    pub replace_start: usize,
    pub replace_end: usize,
    pub leading: ChipLeadingBoundary,
    pub trailing_space: bool,
}

pub fn plan_image_chip_insertion(text: &str, anchor: Range<usize>) -> ImageChipInsertionPlan {
    let start = floor_char_boundary(text, anchor.start.min(text.len()));
    let end = floor_char_boundary(text, anchor.end.min(text.len())).max(start);

    let leading = if is_immediately_after_closing_fence(text, start) {
        ChipLeadingBoundary::Newline
    } else if text[..start]
        .chars()
        .next_back()
        .is_some_and(|c| !is_js_space(c))
    {
        ChipLeadingBoundary::Space
    } else {
        ChipLeadingBoundary::None
    };

    let after = &text[end..];
    let (replace_end, trailing_space) = if after.starts_with(' ') {
        (end + 1, true)
    } else if after.chars().next().is_some_and(is_js_space) {
        (end, false)
    } else {
        (end, true)
    };

    ImageChipInsertionPlan {
        replace_start: start,
        replace_end,
        leading,
        trailing_space,
    }
}

/// 在用户已移开光标或继续打字后，把用户的实时选区/光标映射过在 `edit_range` 处长度为 `new_len`
/// 的插入操作，保持用户正在编辑的位置与选区不被抢走。
pub fn map_selection_across_edit(
    selection: Range<usize>,
    edit_range: Range<usize>,
    new_len: usize,
) -> Range<usize> {
    let delta = new_len as isize - edit_range.len() as isize;
    let edit_new_end = edit_range.start + new_len;

    if selection.is_empty() {
        let pos = selection.start;
        let mapped = if pos <= edit_range.start {
            pos
        } else if pos >= edit_range.end {
            (pos as isize + delta) as usize
        } else {
            edit_new_end
        };
        return mapped..mapped;
    }

    // 整个非空选区严格在插入点左侧（含贴着插入点左边）：不动
    if selection.end <= edit_range.start {
        return selection;
    }
    // 整个非空选区严格在插入点右侧（含空替换且贴着插入点右边）：整体平移，不把新 chip 吞进选区
    if selection.start >= edit_range.end {
        return (selection.start as isize + delta) as usize
            ..(selection.end as isize + delta) as usize;
    }
    let start = if selection.start < edit_range.start {
        selection.start
    } else {
        edit_new_end
    };
    let end = if selection.end > edit_range.end {
        (selection.end as isize + delta) as usize
    } else {
        edit_new_end
    };
    start..end.max(start)
}

/// 向下对齐到 `text` 的合法 UTF-8 字符边界。
fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    index = index.min(text.len());
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// 判断字节偏移 `start` 是否紧跟在一条 Markdown 闭合代码围栏行之后（且该围栏确实闭合了前文已开的围栏）。
fn is_immediately_after_closing_fence(text: &str, start: usize) -> bool {
    let line_start = text[..start].rfind('\n').map_or(0, |p| p + 1);
    let line_before = &text[line_start..start];
    let stripped_before = strip_blockquote_prefix(line_before);
    let Some((close_ch, close_len)) = fence_close(stripped_before) else {
        return false;
    };

    // 同行光标之后若还有非空白字符，该行本来就不是有效闭合围栏
    let rest_of_line = text[start..].split('\n').next().unwrap_or("");
    if !rest_of_line
        .bytes()
        .all(|b| b == b' ' || b == b'\t' || b == b'\r')
    {
        return false;
    }

    // 扫描 `line_start` 之前的各行，确认当前正处于一个可被该行闭合的代码围栏中
    let mut active_fence: Option<(u8, usize)> = None;
    if line_start > 0 {
        for raw_line in text[..line_start - 1].split('\n') {
            let bare = strip_blockquote_prefix(raw_line.strip_suffix('\r').unwrap_or(raw_line));
            if let Some((ch, len)) = active_fence {
                if fence_close(bare).is_some_and(|(c, l)| c == ch && l >= len) {
                    active_fence = None;
                }
            } else if let Some(opener) = fence_open(bare) {
                active_fence = Some(opener);
            }
        }
    }
    active_fence.is_some_and(|(ch, len)| ch == close_ch && close_len >= len)
}

/// 剥离行首可选的引用块前缀（如 `> `、`  > `），与 t3code `FENCE_LINE = /^[ \t>]*(?:`{3,}|~{3,})/` 对齐。
fn strip_blockquote_prefix(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut saw_gt = false;
    while i < bytes.len() {
        match bytes[i] {
            b'>' => {
                saw_gt = true;
                i += 1;
            }
            b' ' | b'\t' if saw_gt => i += 1,
            b' ' | b'\t' => {
                // 没有 `>` 时保留行首缩进给 `fence_run` 判断（4 空格不算围栏）
                let mut probe = i;
                while probe < bytes.len() && (bytes[probe] == b' ' || bytes[probe] == b'\t') {
                    probe += 1;
                }
                if bytes.get(probe) == Some(&b'>') {
                    i = probe;
                } else {
                    break;
                }
            }
            _ => break,
        }
    }
    &line[i..]
}

// ─── 3. 删图 / 换图时改写输入框里的 chip ─────────────────────────────

/// 一次 chip 改写的结果：新文本、新 token，以及把旧偏移（光标 / 选区）映射到新文本的编辑表。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChipRewrite {
    pub text: String,
    pub tokens: Vec<DraftInlineToken>,
    /// 改动过的旧区间与它在新文本里的长度（删掉的为 0），按起点升序、互不重叠。
    edits: Vec<(Range<usize>, usize)>,
}

impl ChipRewrite {
    /// 旧文本里的偏移在新文本里的位置：落在删掉的区间里的退到区间起点，落在改写的 chip 里的
    /// 挪到新 chip 之后（chip 是原子的，光标本来就不会停在里面）。
    pub fn map_offset(&self, offset: usize) -> usize {
        let mut delta: isize = 0;
        for (range, new_len) in &self.edits {
            if offset >= range.end {
                delta += *new_len as isize - range.len() as isize;
                continue;
            }
            if offset > range.start {
                return (range.start as isize + delta) as usize + new_len;
            }
            break;
        }
        (offset as isize + delta) as usize
    }
}

/// 一个图片 chip 的去向。
enum ChipFate {
    Keep,
    /// 连同其后紧跟的一个空格一起删掉（编辑器就是这样删 chip 的，orca `withoutImageReference`）。
    Remove,
    /// 指向 `path`（文件名 `name`）、编号 `number`；与现状一样就不动。
    Point {
        path: String,
        name: String,
        number: usize,
    },
}

/// 缩略图行里删掉了一张图（行里已是删后的样子）：那张图要是不在行里了，它的每个 chip 连同其后
/// 一个空格一起删掉（orca `removeImageReferences`；删 chip 不删图，反过来删图连 chip 一起删）；
/// 其余还在行里的 chip 改写成当前编号。什么都不用改时返回 `None`。
pub fn remove_image_chips(
    text: &str,
    tokens: &[DraftInlineToken],
    removed_path: &str,
    row: &[String],
    label: impl Fn(usize) -> String,
) -> Option<ChipRewrite> {
    rewrite_image_chips(text, tokens, label, |path, name| {
        match image_row_number(row, path) {
            Some(number) => ChipFate::Point {
                path: path.to_string(),
                name: name.to_string(),
                number,
            },
            None if path == removed_path => ChipFate::Remove,
            None => ChipFate::Keep,
        }
    })
}

/// 缺图卡「重新附加」换了文件（同一位置、新路径）：指向旧路径的 chip 改指新路径，编号不变
/// （orca：接替缺图位置的那张图沿用它的 id，chip 跟着走）。什么都不用改时返回 `None`。
pub fn retarget_image_chips(
    text: &str,
    tokens: &[DraftInlineToken],
    from: &str,
    to: &str,
    to_name: &str,
    row: &[String],
    label: impl Fn(usize) -> String,
) -> Option<ChipRewrite> {
    rewrite_image_chips(text, tokens, label, |path, name| {
        let (path, name) = if path == from {
            (to, to_name)
        } else {
            (path, name)
        };
        match image_row_number(row, path) {
            Some(number) => ChipFate::Point {
                path: path.to_string(),
                name: name.to_string(),
                number,
            },
            None => ChipFate::Keep,
        }
    })
}

/// 合法、按起点排好、互不重叠的 token。
fn valid_sorted_tokens<'a>(
    text: &str,
    tokens: &'a [DraftInlineToken],
) -> Vec<&'a DraftInlineToken> {
    let mut sorted: Vec<&DraftInlineToken> = tokens
        .iter()
        .filter(|t| {
            t.start < t.end
                && t.end <= text.len()
                && text.is_char_boundary(t.start)
                && text.is_char_boundary(t.end)
        })
        .collect();
    sorted.sort_by_key(|t| t.start);
    let mut last_end = 0;
    sorted.retain(|t| {
        let keep = t.start >= last_end;
        if keep {
            last_end = t.end;
        }
        keep
    });
    sorted
}

fn rewrite_image_chips(
    text: &str,
    tokens: &[DraftInlineToken],
    label: impl Fn(usize) -> String,
    fate: impl Fn(&str, &str) -> ChipFate,
) -> Option<ChipRewrite> {
    let sorted = valid_sorted_tokens(text, tokens);
    let starts: HashSet<usize> = sorted.iter().map(|t| t.start).collect();
    let mut edits: Vec<(Range<usize>, Option<DraftInlineToken>)> = Vec::new();
    for tok in &sorted {
        let Some(InlinePillKind::Image { path, name }) = decode_pill_token_id(&tok.id) else {
            continue;
        };
        match fate(&path, &name) {
            ChipFate::Keep => {}
            ChipFate::Remove => {
                let mut end = tok.end;
                if text[end..].starts_with(' ') && !starts.contains(&end) {
                    end += 1;
                }
                edits.push((tok.start..end, None));
            }
            ChipFate::Point { path, name, number } => {
                let chip = image_chip_token(0, &path, &name, number, label(number));
                if tok.id == chip.id && tok.text == chip.text && tok.label == chip.label {
                    continue;
                }
                edits.push((tok.start..tok.end, Some(chip)));
            }
        }
    }
    if edits.is_empty() {
        return None;
    }

    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    let mut map_edits = Vec::with_capacity(edits.len());
    let mut replaced: HashMap<usize, DraftInlineToken> = HashMap::new();
    let mut removed: HashSet<usize> = HashSet::new();
    for (range, replacement) in edits {
        out.push_str(&text[last..range.start]);
        match replacement {
            Some(mut chip) => {
                chip.start = out.len();
                out.push_str(&chip.text);
                chip.end = out.len();
                map_edits.push((range.clone(), chip.text.len()));
                replaced.insert(range.start, chip);
            }
            None => {
                map_edits.push((range.clone(), 0));
                removed.insert(range.start);
            }
        }
        last = range.end;
    }
    out.push_str(&text[last..]);

    let mut rewrite = ChipRewrite {
        text: out,
        tokens: Vec::new(),
        edits: map_edits,
    };
    rewrite.tokens = sorted
        .iter()
        .filter(|t| !removed.contains(&t.start))
        .map(|t| match replaced.get(&t.start) {
            Some(chip) => chip.clone(),
            None => {
                let start = rewrite.map_offset(t.start);
                DraftInlineToken {
                    start,
                    end: start + (t.end - t.start),
                    ..(*t).clone()
                }
            }
        })
        .collect();
    Some(rewrite)
}

// ─── 4. 发送正文里的 `[Image #k]` 标记（orca `native-chat-sent-image-prompt-markers.ts`） ──

/// 去掉一条消息正文里「这次发送写进去」的标记（`1..=image_count`），标记占掉的首尾横向空白一并
/// 收掉（orca `stripSentImagePromptMarkers`）：↑↓ 取回与会话标题用它。
pub fn strip_sent_image_prompt_markers(text: &str, image_count: usize) -> String {
    let stripped = replace_sent_image_prompt_markers(text, |number, marker| {
        if number >= 1 && number <= image_count as u64 {
            String::new()
        } else {
            marker.to_string()
        }
    });
    without_stripped_marker_space(text, stripped)
}

/// 用户气泡 / 复制 / 大纲显示的正文：去掉这次发送的标记，标记独占的首尾行不留空行；只剩空白时
/// 返回空串（气泡只画图片，orca `withoutSentImagePromptMarkers`）。没有可去的标记时原样借出。
pub fn without_sent_image_prompt_markers(text: &str, image_count: usize) -> Cow<'_, str> {
    let stripped = strip_sent_image_prompt_markers(text, image_count);
    if stripped == text {
        return Cow::Borrowed(text);
    }
    let trimmed = trim_edge_blank_lines(&stripped);
    if trimmed.trim().is_empty() {
        Cow::Owned(String::new())
    } else {
        Cow::Owned(trimmed.to_string())
    }
}

/// 一条消息的标记改号：`positions[k-1]` 是它的第 k 张图在新图片序列里的序号（从 1 数）。几条排队
/// 消息合成一条发（Send all）时，后面那条的 `[Image #1]` 得改成它的图在合并后的位置
/// （orca `remapSentImagePromptMarkers`）。超出范围的原样保留。
pub fn renumber_sent_image_prompt_markers(text: &str, positions: &[usize]) -> String {
    replace_sent_image_prompt_markers(text, |number, marker| {
        usize::try_from(number)
            .ok()
            .and_then(|n| n.checked_sub(1))
            .and_then(|i| positions.get(i))
            .map_or_else(|| marker.to_string(), |&p| image_prompt_marker(p))
    })
}

/// 消息退回输入框时把它的标记还原成 chip（orca `promptMarkersToImageReferences`）：第 k 个标记
/// 指向这条消息的第 k 张图；chip 的文字写那张图此刻在输入框缩略图行里的编号（不在行里就用原号）。
/// 超出这条消息图片张数的标记原样留作文字。返回新文本与 chip token（按起点升序）。
pub fn prompt_markers_to_image_chips(
    text: &str,
    message_attachments: &[MessageAttachment],
    row: &[String],
    label: impl Fn(usize) -> String,
) -> (String, Vec<DraftInlineToken>) {
    let images: Vec<(&str, &str)> = message_attachments
        .iter()
        .filter_map(|a| match a {
            MessageAttachment::LocalImage { path, name } => Some((path.as_str(), name.as_str())),
            MessageAttachment::FileMention { .. } => None,
        })
        .collect();
    let mut out = String::with_capacity(text.len());
    let mut tokens = Vec::new();
    let mut last = 0;
    for (range, number) in sent_marker_spans(text) {
        let Some(&(path, name)) = usize::try_from(number)
            .ok()
            .and_then(|n| n.checked_sub(1))
            .and_then(|i| images.get(i))
        else {
            continue;
        };
        let shown = image_row_number(row, path).unwrap_or(number as usize);
        out.push_str(&text[last..range.start]);
        let chip = image_chip_token(out.len(), path, name, shown, label(shown));
        out.push_str(&chip.text);
        tokens.push(chip);
        last = range.end;
    }
    out.push_str(&text[last..]);
    (out, tokens)
}

/// 按 `replace(序号, 原标记)` 改写这次发送写进去的标记；没有时原样返回。
fn replace_sent_image_prompt_markers(
    text: &str,
    mut replace: impl FnMut(u64, &str) -> String,
) -> String {
    let spans = sent_marker_spans(text);
    if spans.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (range, number) in spans {
        out.push_str(&text[last..range.start]);
        out.push_str(&replace(number, &text[range.clone()]));
        last = range.end;
    }
    out.push_str(&text[last..]);
    out
}

/// 正文里可以当作「这次发送写进去」的标记（字节区间 + 序号）：围栏代码块里的不算；其余按段落
/// 逐块扫，行内代码（等长反引号配对，同一段落内）与 `@"…"` / `@'…'` 文件引用整段跳过
/// （orca `replaceSentImagePromptMarkers` + `replaceMarkersOutsideInlineCode`）。
fn sent_marker_spans(text: &str) -> Vec<(Range<usize>, u64)> {
    let mut spans = Vec::new();
    if !has_marker(text) {
        return spans;
    }
    let mut fence: Option<(u8, usize)> = None;
    let mut prose: Option<Range<usize>> = None;
    let mut offset = 0;
    for line in text.split('\n') {
        let line_range = offset..offset + line.len();
        offset = line_range.end + 1;
        let bare = line.strip_suffix('\r').unwrap_or(line);
        if let Some((ch, len)) = fence {
            if fence_close(bare).is_some_and(|(c, l)| c == ch && l >= len) {
                fence = None;
            }
            continue;
        }
        if let Some(opener) = fence_open(bare) {
            if let Some(chunk) = prose.take() {
                scan_prose(text, chunk, &mut spans);
            }
            fence = Some(opener);
            continue;
        }
        prose = Some(match prose {
            Some(chunk) => chunk.start..line_range.end,
            None => line_range,
        });
    }
    if let Some(chunk) = prose {
        scan_prose(text, chunk, &mut spans);
    }
    spans
}

/// 在 `s` 开头认一个 `[Image #<数字>]`：返回标记字节长度与序号（大得装不下的序号按 `u64::MAX`，
/// 永远超出范围）。
fn parse_marker(s: &str) -> Option<(usize, u64)> {
    let rest = s.strip_prefix(MARKER_PREFIX)?;
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 || rest.as_bytes().get(digits) != Some(&b']') {
        return None;
    }
    let number = rest[..digits].parse::<u64>().unwrap_or(u64::MAX);
    Some((MARKER_PREFIX.len() + digits + 1, number))
}

fn has_marker(text: &str) -> bool {
    let mut rest = text;
    while let Some(pos) = rest.find(MARKER_PREFIX) {
        if parse_marker(&rest[pos..]).is_some() {
            return true;
        }
        rest = &rest[pos + 1..];
    }
    false
}

/// 一行是不是围栏代码块的开头（`^ {0,3}(`{3,}(?=[^`]*$)|~{3,})`）：返回围栏字符与长度。
fn fence_open(line: &str) -> Option<(u8, usize)> {
    let (ch, run, rest) = fence_run(line)?;
    if ch == b'`' && rest.contains(&b'`') {
        return None;
    }
    Some((ch, run))
}

/// 一行是不是围栏代码块的结尾（`^ {0,3}(`{3,}|~{3,})[ \t]*$`）。
fn fence_close(line: &str) -> Option<(u8, usize)> {
    let (ch, run, rest) = fence_run(line)?;
    rest.iter()
        .all(|&c| c == b' ' || c == b'\t')
        .then_some((ch, run))
}

/// 至多 3 个空格缩进后的一串（≥3 个）反引号或波浪号：返回字符、长度与这串之后的剩余字节。
fn fence_run(line: &str) -> Option<(u8, usize, &[u8])> {
    let bytes = line.as_bytes();
    let indent = bytes.iter().take(3).take_while(|&&c| c == b' ').count();
    let rest = &bytes[indent..];
    let ch = *rest.first()?;
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let run = rest.iter().take_while(|&&c| c == ch).count();
    (run >= 3).then_some((ch, run, &rest[run..]))
}

/// 扫一段非围栏正文（`chunk` 是它在 `text` 里的区间），把标记的绝对区间记进 `spans`。
fn scan_prose(text: &str, chunk: Range<usize>, spans: &mut Vec<(Range<usize>, u64)>) {
    let base = chunk.start;
    let prose = &text[chunk];
    let mut runs = prose.contains('`').then(|| BacktickRuns::index(prose));
    let bytes = prose.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'`' => {
                let run_end = i + bytes[i..].iter().take_while(|&&c| c == b'`').count();
                i = runs
                    .as_mut()
                    .and_then(|r| r.find_closing(i, run_end - i))
                    .unwrap_or(run_end);
            }
            b'@' => match quoted_file_reference_len(&prose[i..]) {
                Some(len) => i += len,
                None => i += 1,
            },
            b'[' => match parse_marker(&prose[i..]) {
                Some((len, number)) => {
                    spans.push((base + i..base + i + len, number));
                    i += len;
                }
                None => i += 1,
            },
            _ => i += 1,
        }
    }
}

/// `s` 以 `@"…"`（`\"` 转义）或 `@'…'` 文件引用开头时返回它的字节长度（orca
/// `NATIVE_CHAT_QUOTED_FILE_REFERENCE`）。`@"` 后找不到未转义的收尾引号时，与正则回溯一致：
/// 拿最后一个 `\"` 的引号收尾；连 `\"` 都没有就不算引用。
fn quoted_file_reference_len(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    match bytes.get(1) {
        Some(b'"') => {
            let mut k = 2;
            let mut last_escaped_quote = None;
            while k < bytes.len() {
                if bytes[k] == b'\\' && bytes.get(k + 1) == Some(&b'"') {
                    last_escaped_quote = Some(k + 1);
                    k += 2;
                } else if bytes[k] == b'"' {
                    return Some(k + 1);
                } else {
                    k += 1;
                }
            }
            last_escaped_quote.map(|q| q + 1)
        }
        Some(b'\'') => s[2..].find('\'').map(|p| 2 + p + 1),
        _ => None,
    }
}

/// 一段正文里的全部反引号串（按长度分组，记段落号）：找与某串等长、在同一段落里的下一串
/// 作为行内代码的收尾（orca `indexBacktickRuns`）。游标只进不退，整段扫描保持线性。
struct BacktickRuns {
    /// 长度 → (各串起点与段落号，升序；游标)。
    by_len: HashMap<usize, (Vec<(usize, usize)>, usize)>,
    paragraph_of: HashMap<usize, usize>,
}

impl BacktickRuns {
    fn index(text: &str) -> Self {
        let bytes = text.as_bytes();
        let mut by_len: HashMap<usize, (Vec<(usize, usize)>, usize)> = HashMap::new();
        let mut paragraph_of = HashMap::new();
        let mut paragraph = 0;
        let mut prev_end = 0;
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] != b'`' {
                i += 1;
                continue;
            }
            let start = i;
            while i < bytes.len() && bytes[i] == b'`' {
                i += 1;
            }
            if prev_end > 0 && has_blank_line_break(&bytes[prev_end..start]) {
                paragraph += 1;
            }
            prev_end = i;
            paragraph_of.insert(start, paragraph);
            by_len
                .entry(i - start)
                .or_default()
                .0
                .push((start, paragraph));
        }
        Self {
            by_len,
            paragraph_of,
        }
    }

    /// 从 `open_start` 起长 `len` 的反引号串的收尾串之后的位置；同一段落里没有等长的下一串时 `None`。
    fn find_closing(&mut self, open_start: usize, len: usize) -> Option<usize> {
        let paragraph = *self.paragraph_of.get(&open_start)?;
        let (runs, cursor) = self.by_len.get_mut(&len)?;
        while *cursor < runs.len() && runs[*cursor].0 <= open_start {
            *cursor += 1;
        }
        let &(start, p) = runs.get(*cursor)?;
        (p == paragraph).then_some(start + len)
    }
}

/// 两串反引号之间隔着空行（`\r?\n[ \t]*\r?\n`）：分属不同段落，不能配成一对。
fn has_blank_line_break(gap: &[u8]) -> bool {
    gap.iter().enumerate().any(|(p, &c)| {
        if c != b'\n' {
            return false;
        }
        let mut q = p + 1;
        while q < gap.len() && (gap[q] == b' ' || gap[q] == b'\t') {
            q += 1;
        }
        if q < gap.len() && gap[q] == b'\r' {
            q += 1;
        }
        q < gap.len() && gap[q] == b'\n'
    })
}

/// 去掉了标记时，原文以标记开头 / 结尾（前后只隔横向空白）的，把留下的首 / 尾横向空白收掉
/// （orca `withoutStrippedMarkerSpace`）。
fn without_stripped_marker_space(text: &str, stripped: String) -> String {
    if stripped == text {
        return stripped;
    }
    let mut result = stripped.as_str();
    if parse_marker(text.trim_start_matches(is_hspace)).is_some() {
        result = result.trim_start_matches(is_hspace);
    }
    if ends_with_marker(text.trim_end_matches(is_hspace)) {
        result = result.trim_end_matches(is_hspace);
    }
    result.to_string()
}

fn ends_with_marker(text: &str) -> bool {
    let Some(body) = text.strip_suffix(']') else {
        return false;
    };
    let digits = body.bytes().rev().take_while(u8::is_ascii_digit).count();
    digits > 0 && body[..body.len() - digits].ends_with(MARKER_PREFIX)
}

/// 去掉开头的空白行与结尾的换行（含其后的空格 / 制表符）：
/// `^(?:[ \t]*\r?\n)+|(?:\r?\n[ \t]*)+$`。
fn trim_edge_blank_lines(text: &str) -> &str {
    let mut start = 0;
    loop {
        let rest = &text[start..];
        let after_ws = rest.trim_start_matches([' ', '\t']);
        let ws = rest.len() - after_ws.len();
        let newline = if after_ws.starts_with("\r\n") {
            2
        } else if after_ws.starts_with('\n') {
            1
        } else {
            0
        };
        if newline == 0 {
            break;
        }
        start += ws + newline;
    }
    let mut end = text.len();
    loop {
        let head = text[start..end].trim_end_matches([' ', '\t']);
        if !head.ends_with('\n') {
            break;
        }
        let mut cut = start + head.len() - 1;
        if text[start..cut].ends_with('\r') {
            cut -= 1;
        }
        end = cut;
    }
    &text[start..end]
}

/// JS 正则 `\s` 认的空白（orca 这几条正则都按它算）：Unicode `White_Space` 去掉 U+0085、加上 U+FEFF。
fn is_js_space(c: char) -> bool {
    c == '\u{feff}' || (c != '\u{85}' && c.is_whitespace())
}

/// `[^\S\r\n]`：换行以外的空白。
fn is_hspace(c: char) -> bool {
    c != '\r' && c != '\n' && is_js_space(c)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::agent_session::composer_logic::{
        extract_user_message_history, serialize_composer_submission,
    };
    use crate::agent_session::model::{AgentTurn, TimelineItem, TurnStatus};

    fn img(path: &str) -> MessageAttachment {
        MessageAttachment::LocalImage {
            path: path.into(),
            name: Path::new(path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .into(),
        }
    }

    fn label(n: usize) -> String {
        format!("Image #{n}")
    }

    /// 在 `text` 里第 `nth` 个 `marker` 处放一个指向 `path` 的 chip。
    fn chip_at(
        text: &str,
        marker: &str,
        nth: usize,
        path: &str,
        number: usize,
    ) -> DraftInlineToken {
        let start = text.match_indices(marker).nth(nth).unwrap().0;
        image_chip_token(start, path, "x.png", number, label(number))
    }

    fn texts_at(text: &str, tokens: &[DraftInlineToken]) -> Vec<String> {
        tokens
            .iter()
            .map(|t| text[t.start..t.end].to_string())
            .collect()
    }

    #[test]
    fn numbers_follow_the_thumbnail_row() {
        let atts = vec![
            img("/a.png"),
            MessageAttachment::FileMention {
                path: "/w/n.rs".into(),
                display: "n.rs".into(),
            },
            img("/b.png"),
        ];
        let row = image_row(&atts);
        assert_eq!(row, vec!["/a.png".to_string(), "/b.png".to_string()]);
        // 文件引用不占号
        assert_eq!(image_row_number(&row, "/a.png"), Some(1));
        assert_eq!(image_row_number(&row, "/b.png"), Some(2));
        assert_eq!(image_row_number(&row, "/gone.png"), None);
        assert_eq!(local_image_count(&atts), 2);
        assert_eq!(image_prompt_marker(12), "[Image #12]");

        // chip 的 id 认得回路径；文件名里的 `|` 不会把路径切坏
        let id = image_chip_token_id("/p|q/a.png", "a|b.png");
        assert_eq!(image_chip_path(&id).as_deref(), Some("/p|q/a.png"));
        assert_eq!(image_chip_path("file:src/a.rs"), None);
        let chip = image_chip_token(3, "/a.png", "a.png", 2, label(2));
        assert_eq!((chip.start, chip.end), (3, 3 + "[Image #2]".len()));
        assert_eq!(chip.text, "[Image #2]");
        assert_eq!(chip.label, "Image #2");
    }

    #[test]
    fn chips_are_spaced_from_words_on_either_side() {
        let s = |b: &str, a: &str| {
            let sp = image_chip_spacing(b, a);
            (sp.leading, sp.trailing)
        };
        // 空输入框：只在后面补一个
        assert_eq!(s("", ""), (false, true));
        assert_eq!(s("看", ""), (true, true));
        assert_eq!(s("看 ", ""), (false, true));
        assert_eq!(s("看\n", "x"), (false, true));
        assert_eq!(s("看", " 图"), (true, false));
        assert_eq!(s("看", "\n图"), (true, false));
        assert_eq!(s("看\u{3000}", "图"), (false, true));
    }

    #[test]
    fn removing_an_image_removes_its_chips_and_renumbers_the_rest() {
        // 「看 [a] 和 [b] 还有 [a]」：删掉 a 后 a 的两个 chip 连同其后空格一起去掉，b 变成 #1
        let text = "看 [Image #1] 和 [Image #2] 还有 [Image #1]";
        let tokens = vec![
            chip_at(text, "[Image #1]", 0, "/a.png", 1),
            chip_at(text, "[Image #2]", 0, "/b.png", 2),
            chip_at(text, "[Image #1]", 1, "/a.png", 1),
        ];
        let row = vec!["/b.png".to_string()];
        let rw = remove_image_chips(text, &tokens, "/a.png", &row, label).expect("有 chip 要删");
        assert_eq!(rw.text, "看 和 [Image #1] 还有 ");
        assert_eq!(rw.tokens.len(), 1);
        assert_eq!(texts_at(&rw.text, &rw.tokens), vec!["[Image #1]"]);
        assert_eq!(image_chip_path(&rw.tokens[0].id).as_deref(), Some("/b.png"));
        assert_eq!(rw.tokens[0].label, "Image #1");

        // 光标 / 选区跟着走：删掉区间里的退到起点，后面的整体前移
        let a1 = text.find("[Image #1]").unwrap();
        let after_a1 = a1 + "[Image #1]".len();
        assert_eq!(rw.map_offset(0), 0);
        assert_eq!(rw.map_offset(a1), a1);
        assert_eq!(rw.map_offset(after_a1), a1, "chip 后面的光标退到 chip 原位");
        assert_eq!(rw.map_offset(text.len()), rw.text.len());
        let he = text.find('和').unwrap();
        assert_eq!(&rw.text[rw.map_offset(he)..], "和 [Image #1] 还有 ");
    }

    #[test]
    fn removal_leaves_neighbouring_pills_alone() {
        // chip 紧挨着一个文件 pill（中间没有空格）：只删 chip，pill 原样平移
        let text = "[Image #1]@a.rs x";
        let file = DraftInlineToken {
            start: "[Image #1]".len(),
            end: "[Image #1]@a.rs".len(),
            id: "file:a.rs".into(),
            text: "@a.rs".into(),
            label: "@a.rs".into(),
        };
        let tokens = vec![chip_at(text, "[Image #1]", 0, "/a.png", 1), file];
        let rw = remove_image_chips(text, &tokens, "/a.png", &[], label).unwrap();
        assert_eq!(rw.text, "@a.rs x");
        assert_eq!(rw.tokens.len(), 1);
        assert_eq!(texts_at(&rw.text, &rw.tokens), vec!["@a.rs"]);
        assert_eq!(rw.tokens[0].id, "file:a.rs");
    }

    #[test]
    fn removal_without_anything_to_change_returns_none() {
        let text = "看 [Image #1] ";
        let tokens = vec![chip_at(text, "[Image #1]", 0, "/b.png", 1)];
        // 删的是没有 chip 的图，剩下的编号也没变
        let only_b = vec!["/b.png".to_string()];
        assert!(remove_image_chips(text, &tokens, "/a.png", &only_b, label).is_none());
        // 同一路径的图行里还有一张（老草稿里的重复项）：chip 不删
        let row = vec!["/b.png".to_string()];
        assert!(remove_image_chips(text, &tokens, "/b.png", &row, label).is_none());
        // 删了前面一张没 chip 的图：后面的 chip 只改号
        let text2 = "看 [Image #2]";
        let tokens2 = vec![chip_at(text2, "[Image #2]", 0, "/b.png", 2)];
        let rw = remove_image_chips(text2, &tokens2, "/a.png", &row, label).unwrap();
        assert_eq!(rw.text, "看 [Image #1]");
        assert_eq!(texts_at(&rw.text, &rw.tokens), vec!["[Image #1]"]);
        assert_eq!(rw.map_offset(text2.len()), rw.text.len());
    }

    #[test]
    fn deleting_a_chip_does_not_touch_the_image_row() {
        // 删 chip 是普通编辑：缩略图行不变，发送时这张图照常发、正文里没有它的标记
        let atts = vec![img("/a.png"), img("/b.png")];
        let text = "只引用第二张 [Image #2]";
        let tokens = vec![chip_at(text, "[Image #2]", 0, "/b.png", 2)];
        let (sent, out_atts) = serialize_composer_submission(text, &tokens, &atts, Path::new("/w"));
        assert_eq!(sent, "只引用第二张 [Image #2]");
        assert_eq!(out_atts, atts);
    }

    #[test]
    fn retargeting_a_missing_image_keeps_its_chips() {
        let text = "[Image #1] 看这里";
        let tokens = vec![chip_at(text, "[Image #1]", 0, "/old.png", 1)];
        let row = vec!["/new.png".to_string()];
        let rw = retarget_image_chips(
            text, &tokens, "/old.png", "/new.png", "new.png", &row, label,
        )
        .unwrap();
        assert_eq!(rw.text, text, "编号不变，文字不动");
        assert_eq!(
            image_chip_path(&rw.tokens[0].id).as_deref(),
            Some("/new.png")
        );
        assert_eq!(rw.map_offset(text.len()), text.len());
        // chip 是原子的：落在里面的偏移挪到 chip 之后
        assert_eq!(rw.map_offset(5), "[Image #1]".len());
        assert!(
            retarget_image_chips(
                text, &rw.tokens, "/old.png", "/new.png", "new.png", &row, label
            )
            .is_none()
        );
    }

    #[test]
    fn sending_turns_chips_into_markers_numbered_by_the_row() {
        let dir = Path::new("/w");
        let atts = vec![
            img("/a.png"),
            MessageAttachment::FileMention {
                path: "/w/n.rs".into(),
                display: "n.rs".into(),
            },
            img("/b.png"),
        ];
        // chip 自己记的号过时了（#5 / #1）：发出去按行里的位置编号
        let text = "先看 [Image #5] 再看 [Image #1] 和 [Image #9]";
        let tokens = vec![
            chip_at(text, "[Image #5]", 0, "/b.png", 5),
            chip_at(text, "[Image #1]", 0, "/a.png", 1),
            // 图已经移走了的 chip：什么都不写
            chip_at(text, "[Image #9]", 0, "/gone.png", 9),
        ];
        let (sent, out_atts) = serialize_composer_submission(text, &tokens, &atts, dir);
        assert_eq!(sent, "先看 [Image #2] 再看 [Image #1] 和");
        assert_eq!(out_atts, atts, "图片只来自缩略图行，chip 不另加附件");

        // 只有图没有字：正文就是标记本身
        let only = "[Image #1] ";
        let only_tokens = vec![chip_at(only, "[Image #1]", 0, "/a.png", 1)];
        let (sent, _) = serialize_composer_submission(only, &only_tokens, &atts[..1], dir);
        assert_eq!(sent, "[Image #1]");
    }

    #[test]
    fn recall_strips_only_this_sends_markers() {
        let turn = |seq: u64, text: &str, atts: Vec<MessageAttachment>| AgentTurn {
            id: format!("t{seq}"),
            seq,
            status: TurnStatus::Completed,
            started_at_ms: seq as i64,
            completed_at_ms: Some(seq as i64 + 1),
            items: vec![TimelineItem::UserMessage {
                id: format!("u{seq}"),
                text: text.into(),
                attachments: atts,
                reply_to: None,
            }],
            turn_diff: None,
            cost_usd: None,
            cli_anchor: None,
        };
        let turns = vec![
            // 只有一张图时 `[Image #2]` 不是这次发送写的，原样留着
            turn(1, "[Image #1] 看 [Image #2]", vec![img("/a.png")]),
            // 只发了图：取回时没有字，不进历史
            turn(2, "[Image #1]", vec![img("/b.png")]),
            // 没带图：手打的 `[Image #1]` 原样留着
            turn(3, "手写 [Image #1]", vec![]),
        ];
        assert_eq!(
            extract_user_message_history(&turns),
            vec!["手写 [Image #1]".to_string(), "看 [Image #2]".to_string()]
        );
    }

    #[test]
    fn strip_matches_orca_for_spacing_and_ranges() {
        assert_eq!(
            strip_sent_image_prompt_markers("[Image #1] 看看", 1),
            "看看"
        );
        assert_eq!(
            strip_sent_image_prompt_markers("看看 [Image #1]", 1),
            "看看"
        );
        assert_eq!(
            strip_sent_image_prompt_markers("  [Image #1]\t看看 [Image #2]  ", 2),
            "看看"
        );
        // 中间的标记只去标记本身，两边的空格留着
        assert_eq!(strip_sent_image_prompt_markers("a [Image #1] b", 1), "a  b");
        // 超出范围 / 0 号 / 大得离谱的号：原样保留
        assert_eq!(
            strip_sent_image_prompt_markers(
                "[Image #0] [Image #3] [Image #99999999999999999999]",
                2
            ),
            "[Image #0] [Image #3] [Image #99999999999999999999]"
        );
        // 前导零按数值认
        assert_eq!(strip_sent_image_prompt_markers("x [Image #01]", 1), "x");
        // 不是标记的样子
        assert_eq!(
            strip_sent_image_prompt_markers("[Image #] [Image #1a] [image #1]", 3),
            "[Image #] [Image #1a] [image #1]"
        );
        // 没有可去的
        assert_eq!(strip_sent_image_prompt_markers("plain", 3), "plain");
        assert_eq!(
            strip_sent_image_prompt_markers("[Image #1]", 0),
            "[Image #1]"
        );
    }

    #[test]
    fn markers_in_code_and_quoted_references_stay() {
        // orca 单测原样移植：行内代码保护、未配对的开头反引号、跨空行不配对
        assert_eq!(
            strip_sent_image_prompt_markers("see `[Image #1]` and [Image #1]", 1),
            "see `[Image #1]` and"
        );
        assert_eq!(
            strip_sent_image_prompt_markers("unmatched ` opener\n\n` [Image #1]", 1),
            "unmatched ` opener\n\n`"
        );
        assert_eq!(
            strip_sent_image_prompt_markers("see ``foo ` [Image #1] bar`` [Image #1]", 1),
            "see ``foo ` [Image #1] bar``"
        );
        // 围栏代码块里的不动，块外的照去
        let fenced = "看图 [Image #1]\n```\n[Image #1]\n```\n~~~~\n[Image #1]\n~~~\n[Image #1]";
        assert_eq!(
            strip_sent_image_prompt_markers(fenced, 1),
            "看图 \n```\n[Image #1]\n```\n~~~~\n[Image #1]\n~~~\n[Image #1]"
        );
        // 反引号围栏的开头行里不能再有反引号（那是行内代码）
        assert_eq!(
            strip_sent_image_prompt_markers("```a`b [Image #1]", 1),
            "```a`b"
        );
        // 缩进 4 格不是围栏
        assert_eq!(
            strip_sent_image_prompt_markers("    ```\n[Image #1] x", 1),
            "    ```\n x"
        );
        // `@"…"` / `@'…'` 文件引用里的不动
        assert_eq!(
            strip_sent_image_prompt_markers("@\"my [Image #1].png\" [Image #1]", 1),
            "@\"my [Image #1].png\""
        );
        assert_eq!(
            strip_sent_image_prompt_markers("@'a [Image #1]' b [Image #1]", 1),
            "@'a [Image #1]' b"
        );
        // 带转义引号；没有收尾引号时按正则回溯拿最后一个 `\"` 收尾
        assert_eq!(
            strip_sent_image_prompt_markers("@\"a\\\" [Image #1]\" [Image #1]", 1),
            "@\"a\\\" [Image #1]\""
        );
        assert_eq!(
            strip_sent_image_prompt_markers("@\"a\\\" [Image #1] tail [Image #1]", 1),
            "@\"a\\\"  tail"
        );
        // 没有收尾引号也没有 `\"`：不算引用
        assert_eq!(
            strip_sent_image_prompt_markers("@\"a [Image #1]", 1),
            "@\"a"
        );
    }

    #[test]
    fn backtick_scan_stays_linear_on_many_unmatched_runs() {
        let runs = (0..1500)
            .map(|i| "`".repeat(i % 20 + 1))
            .collect::<Vec<_>>()
            .join(" x ");
        let input = format!("{runs} [Image #1]");
        assert_eq!(strip_sent_image_prompt_markers(&input, 1), runs);
    }

    #[test]
    fn bubble_text_drops_markers_and_blank_edge_lines() {
        assert_eq!(
            without_sent_image_prompt_markers("[Image #1]\n看看", 1),
            "看看"
        );
        assert_eq!(
            without_sent_image_prompt_markers("看看\n[Image #1]", 1),
            "看看"
        );
        assert_eq!(
            without_sent_image_prompt_markers("[Image #1]\r\n  \n看看\n\n[Image #2]\n", 2),
            "看看"
        );
        // 只有标记：气泡里不画字
        assert_eq!(
            without_sent_image_prompt_markers("[Image #1] [Image #2]", 2),
            ""
        );
        // 没有要去的标记：原样借出，连首尾空行都不动
        assert!(matches!(
            without_sent_image_prompt_markers("\n看看\n", 1),
            Cow::Borrowed("\n看看\n")
        ));
        assert_eq!(
            without_sent_image_prompt_markers("[Image #3] x", 2),
            "[Image #3] x"
        );
    }

    #[test]
    fn edge_blank_lines_follow_the_orca_pattern() {
        assert_eq!(trim_edge_blank_lines("\n\n看"), "看");
        assert_eq!(trim_edge_blank_lines("  \n看"), "看");
        assert_eq!(trim_edge_blank_lines(" 看"), " 看");
        assert_eq!(trim_edge_blank_lines("看\n"), "看");
        assert_eq!(trim_edge_blank_lines("看\n\t\n  "), "看");
        assert_eq!(trim_edge_blank_lines("看 \r\n"), "看 ");
        assert_eq!(trim_edge_blank_lines("看  "), "看  ");
        assert_eq!(trim_edge_blank_lines("\n"), "");
        assert_eq!(trim_edge_blank_lines("a\nb"), "a\nb");
    }

    #[test]
    fn renumbering_maps_each_marker_to_its_new_position() {
        assert_eq!(
            renumber_sent_image_prompt_markers("[Image #1] 和 [Image #2] 和 [Image #3]", &[2, 4]),
            "[Image #2] 和 [Image #4] 和 [Image #3]"
        );
        assert_eq!(
            renumber_sent_image_prompt_markers("`[Image #1]` [Image #1]", &[3]),
            "`[Image #1]` [Image #3]"
        );
        assert_eq!(
            renumber_sent_image_prompt_markers("[Image #0]", &[3]),
            "[Image #0]"
        );
        assert_eq!(renumber_sent_image_prompt_markers("无标记", &[3]), "无标记");
    }

    #[test]
    fn returning_a_message_restores_its_markers_as_chips() {
        let atts = vec![img("/a.png"), img("/b.png")];
        // 退回后行里先有一张别的图：chip 文字写它们此刻在行里的编号
        let row = vec![
            "/z.png".to_string(),
            "/a.png".to_string(),
            "/b.png".to_string(),
        ];
        let text = "看 [Image #2] 和 [Image #1]，`[Image #1]` 与 [Image #3] 不动";
        let (out, tokens) = prompt_markers_to_image_chips(text, &atts, &row, label);
        assert_eq!(
            out,
            "看 [Image #3] 和 [Image #2]，`[Image #1]` 与 [Image #3] 不动"
        );
        assert_eq!(tokens.len(), 2);
        assert_eq!(texts_at(&out, &tokens), vec!["[Image #3]", "[Image #2]"]);
        assert_eq!(image_chip_path(&tokens[0].id).as_deref(), Some("/b.png"));
        assert_eq!(image_chip_path(&tokens[1].id).as_deref(), Some("/a.png"));
        assert_eq!(tokens[0].label, "Image #3");

        // 行就是这条消息自己的图：文字不变，只是变回 chip
        let own = image_row(&atts);
        let (same, chips) = prompt_markers_to_image_chips("[Image #1] 看", &atts, &own, label);
        assert_eq!(same, "[Image #1] 看");
        assert_eq!(texts_at(&same, &chips), vec!["[Image #1]"]);

        // 没带图：一个 chip 都不出
        let (plain, none) = prompt_markers_to_image_chips("[Image #1]", &[], &own, label);
        assert_eq!(plain, "[Image #1]");
        assert!(none.is_empty());
    }

    #[test]
    fn plans_inline_chip_insertion_boundaries_and_closing_fences() {
        // 空输入框
        let empty = plan_image_chip_insertion("", 0..0);
        assert_eq!(empty.leading, ChipLeadingBoundary::None);
        assert_eq!((empty.replace_start, empty.replace_end), (0, 0));
        assert!(empty.trailing_space);

        // 文本中间无空格
        let text = "看图：对比";
        let mid = "看图：".len();
        let plan = plan_image_chip_insertion(text, mid..mid);
        assert_eq!(plan.leading, ChipLeadingBoundary::Space);
        assert_eq!((plan.replace_start, plan.replace_end), (mid, mid));
        assert!(plan.trailing_space);

        // 光标后已有 ASCII 空格：吸收空格再补尾随空格，防双空格且光标落在空格之后
        let spaced = "看图： 对比";
        let plan_sp = plan_image_chip_insertion(spaced, mid..mid);
        assert_eq!(plan_sp.leading, ChipLeadingBoundary::Space);
        assert_eq!((plan_sp.replace_start, plan_sp.replace_end), (mid, mid + 1));
        assert!(plan_sp.trailing_space);

        // 替换中间选区（前后都有空格）
        let sel_text = "看 old 图";
        let sel_start = "看 ".len();
        let sel_end = "看 old".len();
        let plan_sel = plan_image_chip_insertion(sel_text, sel_start..sel_end);
        assert_eq!(plan_sel.leading, ChipLeadingBoundary::None);
        assert_eq!(
            (plan_sel.replace_start, plan_sel.replace_end),
            (sel_start, sel_end + 1)
        );
        assert!(plan_sel.trailing_space);

        // 换行前插图：不添多余行尾空格
        let multiline = "第一行\n第二行";
        let nl = "第一行".len();
        let plan_nl = plan_image_chip_insertion(multiline, nl..nl);
        assert_eq!(plan_nl.leading, ChipLeadingBoundary::Space);
        assert_eq!((plan_nl.replace_start, plan_nl.replace_end), (nl, nl));
        assert!(!plan_nl.trailing_space);

        // 闭合代码围栏后插图：前导换新行，防破坏围栏闭合
        let fenced = "```ts\nconst x = 1;\n```";
        let plan_fence = plan_image_chip_insertion(fenced, fenced.len()..fenced.len());
        assert_eq!(plan_fence.leading, ChipLeadingBoundary::Newline);
        assert!(plan_fence.trailing_space);

        // 单独一个开放围栏（尚未闭合）不算闭合围栏
        let open_fence = "```";
        let plan_open = plan_image_chip_insertion(open_fence, open_fence.len()..open_fence.len());
        assert_eq!(plan_open.leading, ChipLeadingBoundary::Space);

        // 引用块内的闭合围栏同样另起一行
        let quoted_fence = "> ~~~\n> x\n> ~~~";
        let plan_qf =
            plan_image_chip_insertion(quoted_fence, quoted_fence.len()..quoted_fence.len());
        assert_eq!(plan_qf.leading, ChipLeadingBoundary::Newline);
    }

    #[test]
    fn maps_live_selection_without_swallowing_inserted_chip() {
        // 用户在 `Before ` 后贴图并继续输入 `yaz`（光标 10..10），chip 插在 7..7 长 11
        assert_eq!(map_selection_across_edit(10..10, 7..7, 11), 21..21);
        // 用户选中了粘贴点右侧的 `Second`（6..12）：chip 插在 6..6 长 11，选区平移为 17..23
        assert_eq!(map_selection_across_edit(6..12, 6..6, 11), 17..23);
        // 用户选中了粘贴点左侧的 `First `（0..6）：选区保持 0..6
        assert_eq!(map_selection_across_edit(0..6, 6..6, 11), 0..6);
    }
}
