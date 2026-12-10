//! 时间线导航的纯逻辑：消息导航 rail（R5#3）与会话内查找（R5#4）。
//!
//! - rail：orca `viewport/rail/`（`native-chat-message-rail-items.ts` 的刻度容量与抽样、
//!   `NativeChatMessageRail.tsx` 的键位、`native-chat-rail-filter.ts` 的筛选与行内标记、
//!   `native-chat-active-rail-item.ts` 的当前项）。
//! - 查找：orca `viewport/find/`（大小写不敏感 + Unicode 折叠，按出现次数计数，空白查询不搜）
//!   与 `shared/locale-lowercase-index.ts` 的折叠表（折叠后的偏移映射回原文）。

use std::ops::Range;

// ─────────────────────────────── 文字折叠 ───────────────────────────────

/// 折叠后的文字与「折叠后每个字节 → 原文字节区间」的映射（orca `LocaleLowercaseIndex`）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FoldedText {
    pub text: String,
    /// 折叠文字第 i 个字节来自原文的哪个字符（起点 / 终点字节）。全 ASCII 时为空（偏移一一对应）。
    starts: Vec<usize>,
    ends: Vec<usize>,
}

impl FoldedText {
    /// 折叠文字里 `range` 对应的原文区间。
    pub fn original_range(&self, range: Range<usize>) -> Range<usize> {
        if self.starts.is_empty() || range.is_empty() {
            return range;
        }
        let start = self.starts.get(range.start).copied().unwrap_or(range.start);
        let end = self.ends.get(range.end - 1).copied().unwrap_or(range.end);
        start..end
    }
}

/// 查找用的引号 / 希腊尾形 sigma 归一（orca `foldSearchVariants`）：弯引号、书名号按直引号算，
/// `ς` 按 `σ` 算。
fn fold_variant(c: char) -> char {
    match c {
        '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}' | '\u{2032}' | '\u{2035}'
        | '\u{2039}' | '\u{203a}' | '\u{ff07}' => '\'',
        '\u{201c}' | '\u{201d}' | '\u{201e}' | '\u{201f}' | '\u{2033}' | '\u{2036}'
        | '\u{00ab}' | '\u{00bb}' | '\u{ff02}' => '"',
        '\u{03c2}' => '\u{03c3}',
        other => other,
    }
}

/// 查找用折叠：引号归一 + Unicode 小写，记下每个折叠字节来自原文哪个字符。
pub fn fold_for_search(text: &str) -> FoldedText {
    if text.is_ascii() {
        return FoldedText {
            text: text.to_ascii_lowercase(),
            starts: Vec::new(),
            ends: Vec::new(),
        };
    }
    let mut out = String::with_capacity(text.len());
    let mut starts = Vec::with_capacity(text.len());
    let mut ends = Vec::with_capacity(text.len());
    for (at, c) in text.char_indices() {
        let end = at + c.len_utf8();
        for lower in fold_variant(c).to_lowercase() {
            // 小写后又可能出现 ς（如 Σ 在词尾的上下文规则不在 char 级别生效，这里只兜 ς 本身）
            let lower = fold_variant(lower);
            for _ in 0..lower.len_utf8() {
                starts.push(at);
                ends.push(end);
            }
            out.push(lower);
        }
    }
    FoldedText {
        text: out,
        starts,
        ends,
    }
}

/// 查询词的折叠（空白查询 = 不搜，orca `nativeChatFindQuery`：只判空白，不改查询本身的空格）。
pub fn fold_query(query: &str) -> Option<String> {
    if query.trim().is_empty() {
        return None;
    }
    Some(fold_for_search(query).text)
}

/// `haystack` 里所有不重叠的出现位置（原文字节区间，升序）。`needle` 是 [`fold_query`] 的结果。
pub fn find_occurrences(haystack: &str, needle: &str) -> Vec<Range<usize>> {
    if needle.is_empty() || haystack.is_empty() {
        return Vec::new();
    }
    let folded = fold_for_search(haystack);
    folded
        .text
        .match_indices(needle)
        .map(|(at, m)| folded.original_range(at..at + m.len()))
        .collect()
}

/// 有没有出现（不需要位置时用，省一份偏移表）。
pub fn contains_folded(haystack: &str, needle: &str) -> bool {
    !needle.is_empty() && fold_for_search(haystack).text.contains(needle)
}

// ─────────────────────────────── 查找 ───────────────────────────────

/// 查找状态文字（orca `NativeChatFindBar`）：「n/m」、「No results」、或什么都不写（查询为空）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindStatus {
    Empty,
    NoResults,
    /// 1 起的当前项序号与总数。
    Position {
        current: usize,
        total: usize,
    },
}

pub fn find_status(query: &str, total: usize, current: usize) -> FindStatus {
    if query.trim().is_empty() {
        return FindStatus::Empty;
    }
    if total == 0 {
        return FindStatus::NoResults;
    }
    FindStatus::Position {
        current: current.min(total - 1) + 1,
        total,
    }
}

/// 上 / 下一个命中（首尾相接，orca `step`）。
pub fn step_find_index(current: usize, total: usize, delta: isize) -> usize {
    if total == 0 {
        return 0;
    }
    (current as isize + delta).rem_euclid(total as isize) as usize
}

/// 命中列表重算后，当前项落在哪：原来那一处还在就留在原处（按「哪一行、第几个」认），否则
/// 落到原位置之后的第一处（orca `native-chat-find-kept-match`）；没有原位置时从 `first_at_or_after`
/// 那一行起的第一处（打开查找时从视口顶算起）。
pub fn keep_find_index<K: PartialEq>(
    matches: &[(usize, K)],
    previous: Option<&(usize, K)>,
    first_at_or_after: usize,
) -> usize {
    if matches.is_empty() {
        return 0;
    }
    if let Some(prev) = previous {
        if let Some(ix) = matches.iter().position(|m| m == prev) {
            return ix;
        }
        return matches
            .iter()
            .position(|(row, _)| *row >= prev.0)
            .unwrap_or(0);
    }
    matches
        .iter()
        .position(|(row, _)| *row >= first_at_or_after)
        .unwrap_or(0)
}

// ─────────────────────────────── rail ───────────────────────────────

/// rail 最多画多少根刻度；消息更多时抽样并改成悬停出列表。
pub const RAIL_MAX_TICKS: usize = 20;
const RAIL_MIN_TICKS: usize = 3;
/// 每根刻度的命中高度：2px 刻度上下各 4.5px。
pub const RAIL_TICK_PITCH_PX: f32 = 11.0;
/// rail 居中在列表区里，只占列表区高的 70%，上下给输入框和顶栏留地方。
const RAIL_MAX_HEIGHT_SHARE: f32 = 0.7;
/// rail 宽（`w-6`）与距右（`right-2.5`）。
pub const RAIL_WIDTH_PX: f32 = 24.0;
pub const RAIL_RIGHT_PX: f32 = 10.0;
/// 预览卡宽（`w-72`）、离 rail 的间距（`sideOffset=8`）、首行对齐刻度用的上移量（`p-4` + 半行）。
pub const RAIL_PREVIEW_WIDTH_PX: f32 = 288.0;
pub const RAIL_PREVIEW_GAP_PX: f32 = 8.0;
pub const RAIL_PREVIEW_FIRST_LINE_PX: f32 = 24.0;
/// 预览卡关闭延迟（`closeDelay=100`；打开无延迟）。
pub const RAIL_PREVIEW_CLOSE_MS: u64 = 100;
/// 长会话列表：悬停 200ms 打开、移开 150ms 关闭。
pub const RAIL_LIST_OPEN_MS: u64 = 200;
pub const RAIL_LIST_CLOSE_MS: u64 = 150;
/// 列表面板：宽 300、距右 44、行高 28、上下内边距 8、最高占列表区 60%。
pub const RAIL_PANEL_WIDTH_PX: f32 = 300.0;
pub const RAIL_PANEL_RIGHT_PX: f32 = 44.0;
pub const RAIL_LIST_ROW_PX: f32 = 28.0;
pub const RAIL_LIST_PAD_PX: f32 = 8.0;
pub const RAIL_PANEL_MAX_HEIGHT_SHARE: f32 = 0.6;
/// 筛选与预览只看每条消息的前 200 个字（orca `AGENT_SESSION_OUTLINE_PREVIEW_MAX_CHARS`）。
pub const RAIL_PREVIEW_MAX_CHARS: usize = 200;

/// 已加载窗口之前的一条用户消息（rail 全史大纲，orca `NativeChatRailOutlineEntry`）：由服务层
/// 从库里读出，与已加载的消息按 `message_id` 去重后排在前面。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RailOutlineEntry {
    /// 与时间线行的定位键一致：`{回合序号}-{条目 id}`。
    pub message_id: String,
    pub turn_seq: u64,
    /// 预览文字（空白已折叠）；只有图片时为空。
    pub text: String,
    pub has_images: bool,
    /// 回合开始时间（毫秒；未知为 0）。
    pub timestamp_ms: i64,
    /// 该回合最后一条主线回复的预览散文（[`assistant_reply_prose`]）。
    pub reply: String,
}

/// 列表区高能放下几根刻度：区高 70% 以内，夹在 3..=20。
pub fn rail_tick_capacity(list_height_px: f32) -> usize {
    let fit =
        (list_height_px.max(0.0) * RAIL_MAX_HEIGHT_SHARE / RAIL_TICK_PITCH_PX).floor() as usize;
    fit.clamp(RAIL_MIN_TICKS, RAIL_MAX_TICKS)
}

/// 抽样画哪几根刻度（下标升序）：均匀取 `max_ticks` 个，首尾与 `keep`（当前项、键盘焦点项、
/// 正在加载的项、预览项）必留；为了留下它们，挤掉离它最近的非必留内部点（不会挤掉首尾，免得
/// 抽样让人误以为对话从这里开始 / 结束）。
pub fn select_rail_ticks(count: usize, keep: &[Option<usize>], max_ticks: usize) -> Vec<usize> {
    if count <= max_ticks {
        return (0..count).collect();
    }
    let max_index = count - 1;
    let slots = max_ticks.max(2);
    let mut sampled: Vec<usize> = (0..slots)
        .map(|slot| ((slot * max_index) as f64 / (slots - 1) as f64).round() as usize)
        .collect();
    sampled.dedup();
    let mut kept: Vec<usize> = vec![0, max_index];
    for &k in keep.iter().flatten() {
        if k <= max_index && !kept.contains(&k) {
            kept.push(k);
        }
    }
    for &k in &kept {
        if sampled.contains(&k) {
            continue;
        }
        sampled.push(k);
        let evict = sampled
            .iter()
            .copied()
            .filter(|ix| !kept.contains(ix))
            .min_by_key(|ix| ix.abs_diff(k));
        if let Some(evict) = evict {
            sampled.retain(|ix| *ix != evict);
        }
    }
    sampled.sort_unstable();
    sampled.dedup();
    sampled
}

/// rail 上的键：↑↓ 逐条（在全部消息里走，不只是画出来的刻度）、Home / End 到首尾。
pub fn rail_key_step(key: &str, index: Option<usize>, count: usize) -> Option<usize> {
    if count == 0 {
        return None;
    }
    let last = count - 1;
    match key {
        "down" => Some(index.map_or(0, |i| (i + 1).min(last))),
        "up" => Some(index.map_or(last, |i| i.saturating_sub(1))),
        "home" => Some(0),
        "end" => Some(last),
        _ => None,
    }
}

/// 截到 `max_chars` 个字符（按字符边界，去尾空白）。
pub fn truncate_preview(text: &str, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        Some((at, _)) => text[..at].trim_end().to_string(),
        None => text.to_string(),
    }
}

/// 用户消息在 rail 上的文字：空白折成一个空格（orca `nativeChatUserMessagePreview`）。
pub fn rail_message_preview(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 助手回复的预览散文：跳过围栏代码、分隔线，去掉标题 / 引用 / 列表记号与 `**`、反引号，
/// 只留有字母或数字的行，接成一行截到 200 字（orca `assistantReplyProse`）。
pub fn assistant_reply_prose(markdown: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut length = 0usize;
    let mut fence: Option<&str> = None;
    for raw in markdown.lines() {
        let line = raw.trim();
        if let Some(open) = fence {
            if line.starts_with(open) {
                fence = None;
            }
            continue;
        }
        if line.starts_with("```") {
            fence = Some("```");
            continue;
        }
        if line.starts_with("~~~") {
            fence = Some("~~~");
            continue;
        }
        let plain = strip_line_marker(line).replace("**", "").replace('`', "");
        let plain = rail_message_preview(&plain);
        if !plain.chars().any(char::is_alphanumeric) {
            continue;
        }
        length += plain.chars().count() + 1;
        lines.push(plain);
        if length > RAIL_PREVIEW_MAX_CHARS {
            break;
        }
    }
    truncate_preview(&lines.join(" "), RAIL_PREVIEW_MAX_CHARS)
}

/// 去掉行首的 `#` / `>` 连串、`-*+` 列表记号或 `1.` / `1)` 序号（后面要跟空白）。
fn strip_line_marker(line: &str) -> &str {
    let after_marks = line.trim_start_matches(['#', '>']);
    if after_marks.len() < line.len() {
        if after_marks.starts_with(char::is_whitespace) {
            return after_marks.trim_start();
        }
        return line;
    }
    if let Some(rest) = line.strip_prefix(['-', '*', '+'])
        && rest.starts_with(char::is_whitespace)
    {
        return rest.trim_start();
    }
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    if digits > 0
        && let Some(rest) = line[digits..].strip_prefix(['.', ')'])
        && rest.starts_with(char::is_whitespace)
    {
        return rest.trim_start();
    }
    line
}

/// rail 列表筛选的一条结果：第几条消息，以及标签里要加粗的那一段（查询为空时没有）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RailFilterHit {
    pub index: usize,
    pub mark: Option<Range<usize>>,
}

/// 列表筛选（orca `filterNativeChatRailItems`）：只看每条的前 200 字，大小写不敏感；
/// 空查询列出全部、不标记。`labels` 是可搜的文字（只有图片的消息给空串，不参与匹配）。
pub fn filter_rail_items(labels: &[&str], query: &str) -> Vec<RailFilterHit> {
    let Some(needle) = fold_query(query.trim()) else {
        return (0..labels.len())
            .map(|index| RailFilterHit { index, mark: None })
            .collect();
    };
    labels
        .iter()
        .enumerate()
        .filter_map(|(index, label)| {
            let head = truncate_preview(label, RAIL_PREVIEW_MAX_CHARS);
            find_occurrences(&head, &needle)
                .into_iter()
                .next()
                .map(|mark| RailFilterHit {
                    index,
                    mark: Some(mark),
                })
        })
        .collect()
}

/// 列表行显示的文字：命中不在开头时从命中处起、前面补「…」，免得标记被行尾省略号吃掉
/// （orca `nativeChatRailRowDisplay`）。返回 (文字, 标记区间)。
pub fn rail_row_display(label: &str, mark: Option<Range<usize>>) -> (String, Option<Range<usize>>) {
    let Some(mark) = mark.filter(|m| m.end <= label.len() && m.start <= m.end) else {
        return (label.to_string(), None);
    };
    if mark.start == 0 {
        return (label.to_string(), Some(mark));
    }
    const ELLIPSIS: &str = "…";
    let text = format!("{ELLIPSIS}{}", &label[mark.start..]);
    let shift = ELLIPSIS.len();
    (text, Some(shift..shift + (mark.end - mark.start)))
}

/// 当前读到哪条消息（orca `findActiveNativeChatRailItem`）：在底部时是最后一行所属的那条，
/// 否则是视口顶那一行（或它之前最近的）用户消息；比第一条还靠上时算第一条。
/// `user_rows` 是已加载的用户消息所在行（升序），返回它们中的下标。
pub fn active_rail_item(
    user_rows: &[usize],
    top_row: usize,
    last_row: usize,
    at_bottom: bool,
) -> Option<usize> {
    if user_rows.is_empty() {
        return None;
    }
    let row = if at_bottom { last_row } else { top_row };
    Some(user_rows.iter().rposition(|r| *r <= row).unwrap_or(0))
}

/// rail 在列表区里的竖直位置（居中）：返回刻度栏顶边离列表区顶边的距离。
pub fn rail_top_px(list_height_px: f32, tick_count: usize) -> f32 {
    ((list_height_px - tick_count as f32 * RAIL_TICK_PITCH_PX) / 2.0).max(0.0)
}

/// 预览卡顶边：首行文字对齐所指刻度的中线，夹在列表区内。
pub fn rail_preview_top_px(
    list_height_px: f32,
    tick_count: usize,
    tick_index: usize,
    card_height_px: f32,
) -> f32 {
    let center =
        rail_top_px(list_height_px, tick_count) + (tick_index as f32 + 0.5) * RAIL_TICK_PITCH_PX;
    let top = center - RAIL_PREVIEW_FIRST_LINE_PX;
    top.min(list_height_px - card_height_px).max(0.0)
}

/// 列表面板高：全部行的高度（筛选时不缩，输入框不跳）加筛选栏，最高列表区的 60%。
pub fn rail_panel_height_px(list_height_px: f32, item_count: usize, filter_bar_px: f32) -> f32 {
    let natural = item_count as f32 * RAIL_LIST_ROW_PX + RAIL_LIST_PAD_PX * 2.0 + filter_bar_px;
    natural
        .min(list_height_px * RAIL_PANEL_MAX_HEIGHT_SHARE)
        .max(0.0)
}

/// 列表里高亮哪一行：用户移过的那行还在结果里就留着；否则空查询时落在当前读到的那条（不在
/// 结果里就最后一条），有查询时落在第一条（orca `NativeChatRailMessagePanel` 的 highlightIndex）。
pub fn rail_list_highlight(
    hits: &[RailFilterHit],
    chosen: Option<usize>,
    active: Option<usize>,
    query: &str,
) -> Option<usize> {
    if hits.is_empty() {
        return None;
    }
    if let Some(chosen) = chosen
        && let Some(pos) = hits.iter().position(|h| h.index == chosen)
    {
        return Some(pos);
    }
    if !query.trim().is_empty() {
        return Some(0);
    }
    Some(
        active
            .and_then(|a| hits.iter().position(|h| h.index == a))
            .unwrap_or(hits.len() - 1),
    )
}

/// 点过刻度后的「落地保持」（B6 遗留「rail 落点小偏移」，口径照 orca `settleFoldLanding`）：
/// 跳转后视口要几帧才停稳（上方的行头一回量高、被夹在底部），停稳前位置变了只算还在落地；连续
/// [`RAIL_LANDING_STABLE_FRAMES`] 帧不动、或离第一帧满 [`RAIL_LANDING_SETTLE_MS`]（orca 是最多 12 帧；gpui 闲着
/// 不出帧，所以按时间算）才算落地，之后视口一动就放手。保持期间当前项一直是点的那条——被夹在底部的跳转
/// 落不到视口顶，按滚动位置会亮成别的。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RailLandingHold {
    started_ms: Option<u64>,
    stable: u8,
    settled: bool,
    pos: Option<(usize, f32)>,
}

/// 连续几帧不动算停稳（orca `alignedFrames === 2`）。
pub const RAIL_LANDING_STABLE_FRAMES: u8 = 2;
/// 最多等多久（orca `MAX_FOLD_LANDING_FRAMES` = 12 帧，按 60fps 折算）。
pub const RAIL_LANDING_SETTLE_MS: u64 = 200;
/// 视口位置（行内偏移）差多少以内算没动。
const RAIL_LANDING_SLACK_PX: f32 = 2.0;

impl RailLandingHold {
    /// 每帧报一次视口顶位置（行下标、行内偏移）与当前时刻，返回这一帧还保不保持。
    pub fn observe(&mut self, pos: (usize, f32), now_ms: u64) -> bool {
        let same = self
            .pos
            .is_some_and(|(ix, off)| ix == pos.0 && (off - pos.1).abs() <= RAIL_LANDING_SLACK_PX);
        let started = *self.started_ms.get_or_insert(now_ms);
        // 过了等待期才来的这一帧按「已落地」判：闲着时视口不会自己挪，变了就是用户动过
        if !self.settled
            && self.pos.is_some()
            && now_ms.saturating_sub(started) >= RAIL_LANDING_SETTLE_MS
        {
            self.settled = true;
        }
        if self.settled {
            return same;
        }
        if same {
            self.stable += 1;
        } else {
            self.pos = Some(pos);
            self.stable = 0;
        }
        if self.stable >= RAIL_LANDING_STABLE_FRAMES {
            self.settled = true;
        }
        true
    }

    /// 已经停稳（测试与调试用）。
    pub fn is_settled(&self) -> bool {
        self.settled
    }
}

/// 子代理 sheet 正文跟不跟着新内容滚到底（B6 遗留「sheet 正文不自动跟随」）：子代理还在跑、且上一帧
/// 贴着底（离底不超过 [`SHEET_FOLLOW_SLACK_PX`]）才跟；用户往上翻过就不抢滚动。`scrolled_px` 是已经往下
/// 滚了多少，`max_scroll_px` 是上一帧量到的最大可滚距离。
pub fn sheet_follows_tail(working: bool, scrolled_px: f32, max_scroll_px: f32) -> bool {
    working && max_scroll_px - scrolled_px <= SHEET_FOLLOW_SLACK_PX
}

/// 判定「贴着底」的容差。
pub const SHEET_FOLLOW_SLACK_PX: f32 = 8.0;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rail_落地保持_停稳前位置变动不放手_停稳后一动就放手() {
        let mut hold = RailLandingHold::default();
        // 跳转后几帧还在挪（上方行量高、被夹到底）：都保持
        assert!(hold.observe((10, 0.0), 0));
        assert!(hold.observe((10, 37.0), 16));
        assert!(hold.observe((9, 120.0), 32));
        assert!(!hold.is_settled());
        // 连续两帧不动：停稳
        assert!(hold.observe((9, 121.0), 48));
        assert!(hold.observe((9, 120.5), 64));
        assert!(hold.is_settled());
        // 停稳后没动：继续保持；动了：放手
        assert!(hold.observe((9, 120.0), 80));
        assert!(!hold.observe((9, 60.0), 96));
    }

    #[test]
    fn rail_落地保持_一直在挪到时也算停稳_闲着后再来的帧按已落地判() {
        let mut hold = RailLandingHold::default();
        let mut t = 0;
        let mut off = 0.0;
        while t < RAIL_LANDING_SETTLE_MS {
            assert!(hold.observe((5, off), t), "{t}ms 还在落地");
            t += 16;
            off += 10.0;
        }
        // 到时这一帧：与上一帧比，动了就放手
        assert!(!hold.observe((5, off), t));

        // 跳转后只出了两帧就闲着（gpui 不再出帧），隔一阵用户滚了：放手；没滚：保持
        let mut idle = RailLandingHold::default();
        assert!(idle.observe((10, 0.0), 0));
        assert!(idle.observe((8, 30.0), 16));
        assert!(idle.observe((8, 30.0), 1_000), "闲着后视口没动：保持");
        assert!(!idle.observe((8, 90.0), 1_200), "之后用户滚了：放手");
        let mut moved = RailLandingHold::default();
        assert!(moved.observe((10, 0.0), 0));
        assert!(moved.observe((8, 30.0), 16));
        assert!(
            !moved.observe((7, 0.0), 2_000),
            "隔了很久再来的帧动了：放手"
        );
    }

    #[test]
    fn sheet_跑着且贴底才跟随() {
        assert!(sheet_follows_tail(true, 400.0, 400.0));
        assert!(sheet_follows_tail(true, 395.0, 400.0));
        assert!(sheet_follows_tail(true, 0.0, 0.0), "内容不满一屏");
        assert!(
            !sheet_follows_tail(true, 100.0, 400.0),
            "往上翻过：不抢滚动"
        );
        assert!(!sheet_follows_tail(false, 400.0, 400.0), "结束了：不跟");
    }

    #[test]
    fn 折叠大小写不敏感且映射回原文区间() {
        let text = "Hello WORLD, hello";
        let needle = fold_query("hello").unwrap();
        assert_eq!(find_occurrences(text, &needle), vec![0..5, 13..18]);
        // 非 ASCII：ß 小写不变、Σ → σ、中文原样；区间是原文字节
        let text = "前缀 ΣΟΦΙΑ 后缀";
        let needle = fold_query("σοφια").unwrap();
        let hits = find_occurrences(text, &needle);
        assert_eq!(hits.len(), 1);
        assert_eq!(&text[hits[0].clone()], "ΣΟΦΙΑ");
        // İ 小写成两个字符：命中后映射回原来那一个字符
        let text = "aİb";
        let needle = fold_query("i\u{307}").unwrap();
        let hits = find_occurrences(text, &needle);
        assert_eq!(&text[hits[0].clone()], "İ");
    }

    #[test]
    fn 弯引号与尾形_sigma_归一_空白查询不搜() {
        let needle = fold_query("don't").unwrap();
        assert_eq!(find_occurrences("Don\u{2019}t stop", &needle).len(), 1);
        let needle = fold_query("\u{201c}x\u{201d}").unwrap();
        assert_eq!(find_occurrences("say \"x\"", &needle).len(), 1);
        assert_eq!(
            find_occurrences("λόγος", &fold_query("λόγοσ").unwrap()).len(),
            1
        );
        assert!(fold_query("   ").is_none());
        // 查询本身的空格保留（不 trim）
        assert_eq!(fold_query(" a ").as_deref(), Some(" a "));
    }

    #[test]
    fn 按出现次数计数且不重叠() {
        let needle = fold_query("aa").unwrap();
        assert_eq!(find_occurrences("aaaa", &needle), vec![0..2, 2..4]);
        assert!(contains_folded("ABC", &fold_query("b").unwrap()));
        assert!(!contains_folded("ABC", ""));
    }

    #[test]
    fn 查找状态与步进首尾相接() {
        assert_eq!(find_status("", 3, 0), FindStatus::Empty);
        assert_eq!(find_status("x", 0, 0), FindStatus::NoResults);
        assert_eq!(
            find_status("x", 3, 1),
            FindStatus::Position {
                current: 2,
                total: 3
            }
        );
        assert_eq!(step_find_index(2, 3, 1), 0);
        assert_eq!(step_find_index(0, 3, -1), 2);
        assert_eq!(step_find_index(0, 0, 1), 0);
    }

    #[test]
    fn 重算命中后当前项留在原处或落到其后() {
        let matches = vec![(1, 0usize), (3, 0), (3, 1), (7, 0)];
        assert_eq!(keep_find_index(&matches, Some(&(3, 1)), 0), 2);
        // 原来那处没了：落到同一行或之后的第一处
        assert_eq!(keep_find_index(&matches, Some(&(3, 5)), 0), 1);
        assert_eq!(keep_find_index(&matches, Some(&(9, 0)), 0), 0);
        // 刚打开：从视口顶那一行算起
        assert_eq!(keep_find_index(&matches, None, 4), 3);
        assert_eq!(keep_find_index::<usize>(&[], None, 0), 0);
    }

    #[test]
    fn 刻度容量按高度夹在三到二十() {
        assert_eq!(rail_tick_capacity(0.0), 3);
        assert_eq!(rail_tick_capacity(100.0), 6); // 70 / 11 = 6.36
        assert_eq!(rail_tick_capacity(10_000.0), 20);
    }

    #[test]
    fn 抽样保留首尾与必留项_挤掉最近的内部点() {
        assert_eq!(select_rail_ticks(4, &[], 5), vec![0, 1, 2, 3]);
        let picked = select_rail_ticks(100, &[], 5);
        assert_eq!(picked, vec![0, 25, 50, 74, 99]);
        // 当前项 30 必留，挤掉离它最近的 25
        let picked = select_rail_ticks(100, &[Some(30), None], 5);
        assert_eq!(picked, vec![0, 30, 50, 74, 99]);
        // 必留项就在抽样里：不变
        assert_eq!(
            select_rail_ticks(100, &[Some(50)], 5),
            vec![0, 25, 50, 74, 99]
        );
        // 首尾不会被挤掉
        let picked = select_rail_ticks(100, &[Some(1), Some(98)], 3);
        assert!(picked.contains(&0) && picked.contains(&99));
        assert!(picked.contains(&1) && picked.contains(&98));
    }

    #[test]
    fn rail_键位在全部消息里走() {
        assert_eq!(rail_key_step("down", Some(2), 5), Some(3));
        assert_eq!(rail_key_step("down", Some(4), 5), Some(4));
        assert_eq!(rail_key_step("up", Some(0), 5), Some(0));
        assert_eq!(rail_key_step("up", None, 5), Some(4));
        assert_eq!(rail_key_step("home", Some(3), 5), Some(0));
        assert_eq!(rail_key_step("end", None, 5), Some(4));
        assert_eq!(rail_key_step("left", Some(1), 5), None);
        assert_eq!(rail_key_step("down", None, 0), None);
    }

    #[test]
    fn 回复预览跳过代码与记号() {
        let md =
            "# 标题\n\n```rust\nfn x() {}\n```\n- **第一点** 说明\n1. `code` 第二\n---\n> 引用";
        assert_eq!(assistant_reply_prose(md), "标题 第一点 说明 code 第二 引用");
        let long = "字".repeat(300);
        assert_eq!(assistant_reply_prose(&long).chars().count(), 200);
        assert_eq!(rail_message_preview("  a\n\n b\tc "), "a b c");
    }

    #[test]
    fn 列表筛选只看前二百字并给出标记() {
        let labels = ["Fix the build", "", "add tests for BUILD", &"x".repeat(250)];
        let hits = filter_rail_items(&labels, "build");
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].mark, Some(8..13));
        assert_eq!(hits[1].index, 2);
        // 只有图片的消息（空串）不参与匹配；超过 200 字的部分不搜
        let mut tail = "x".repeat(250);
        tail.push_str("needle");
        assert!(filter_rail_items(&[tail.as_str()], "needle").is_empty());
        // 空查询：全部列出、不标记
        assert_eq!(filter_rail_items(&labels, "  ").len(), 4);
    }

    #[test]
    fn 列表行命中不在开头时从命中处起补省略号() {
        assert_eq!(rail_row_display("abc", None), ("abc".into(), None));
        assert_eq!(
            rail_row_display("abc", Some(0..1)),
            ("abc".into(), Some(0..1))
        );
        let (text, mark) = rail_row_display("hello world", Some(6..11));
        assert_eq!(text, "…world");
        assert_eq!(&text[mark.unwrap()], "world");
    }

    #[test]
    fn 当前项按视口顶或底部() {
        let rows = [2, 10, 20];
        assert_eq!(active_rail_item(&rows, 0, 25, false), Some(0));
        assert_eq!(active_rail_item(&rows, 12, 25, false), Some(1));
        assert_eq!(active_rail_item(&rows, 12, 25, true), Some(2));
        assert_eq!(active_rail_item(&[], 0, 0, true), None);
    }

    #[test]
    fn 预览卡与面板的位置() {
        assert_eq!(rail_top_px(220.0, 10), 55.0);
        // 第 0 根刻度中线 60.5，卡顶上移 24
        assert_eq!(rail_preview_top_px(220.0, 10, 0, 80.0), 36.5);
        // 夹在列表区内
        assert_eq!(rail_preview_top_px(220.0, 10, 9, 200.0), 20.0);
        assert_eq!(
            rail_panel_height_px(1000.0, 3, 40.0),
            3.0 * 28.0 + 16.0 + 40.0
        );
        assert!((rail_panel_height_px(200.0, 30, 40.0) - 120.0).abs() < 0.01);
    }

    #[test]
    fn 列表高亮落点() {
        let hits: Vec<RailFilterHit> = [1, 3, 5]
            .iter()
            .map(|&index| RailFilterHit { index, mark: None })
            .collect();
        assert_eq!(rail_list_highlight(&hits, Some(3), Some(5), ""), Some(1));
        assert_eq!(rail_list_highlight(&hits, None, Some(5), ""), Some(2));
        assert_eq!(rail_list_highlight(&hits, None, Some(4), ""), Some(2));
        assert_eq!(rail_list_highlight(&hits, None, Some(1), "q"), Some(0));
        assert_eq!(rail_list_highlight(&[], None, None, ""), None);
    }
}
