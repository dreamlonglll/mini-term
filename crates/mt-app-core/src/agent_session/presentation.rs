//! 原生聊天界面的纯逻辑展示辅助（无 GPUI 依赖，供 `mt-app` 与单测共用）。
//!
//! 对标 orca native chat 视觉与交互规格：
//! - 宽度档位 Comfortable (46rem = 736px) / Wide (960px) / Full；
//! - 字号范围 12–28px（默认 13px，行高 20px）；
//! - 用户消息折叠判定（>8 行 或 >600 字符）；
//! - 回合过程与最终答案切分（回合结束后折叠工作过程、保留最后一段非空正文为答案）；
//! - 单个 `~` 防误判 GFM 删除线转义；
//! - 回合耗时与消息时间戳格式化。

use std::collections::{BTreeSet, HashMap, HashSet};

use super::model::{AgentTurn, TimelineItem, ToolCategory, ToolStatus};

pub const CHAT_FONT_SIZE_DEFAULT: u32 = 13;
pub const CHAT_FONT_SIZE_MIN: u32 = 12;
pub const CHAT_FONT_SIZE_MAX: u32 = 28;

/// 用户消息折叠阈值：超过 8 行或 600 个字符默认折叠到 176px。
pub const USER_MESSAGE_COLLAPSE_LINES: usize = 8;
pub const USER_MESSAGE_COLLAPSE_CHARS: usize = 600;
pub const USER_MESSAGE_COLLAPSED_HEIGHT_PX: f32 = 176.0;

/// 聊天内容列宽档位。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChatContentWidth {
    /// 46rem = 736px（orca 默认）。
    #[default]
    Comfortable,
    /// 960px。
    Wide,
    /// 铺满面板宽度（仅留左右内边距）。
    Full,
}

impl ChatContentWidth {
    pub fn from_config_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "wide" => Self::Wide,
            "full" => Self::Full,
            _ => Self::Comfortable,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Comfortable => "comfortable",
            Self::Wide => "wide",
            Self::Full => "full",
        }
    }

    pub fn max_width_px(self) -> Option<f32> {
        match self {
            Self::Comfortable => Some(736.0),
            Self::Wide => Some(960.0),
            Self::Full => None,
        }
    }
}

/// 判定一条用户消息是否需要默认折叠显示（超过 8 行或 600 个 Unicode 字符）。
pub fn should_collapse_user_message(text: &str) -> bool {
    if text.chars().count() > USER_MESSAGE_COLLAPSE_CHARS {
        return true;
    }
    text.lines().count() > USER_MESSAGE_COLLAPSE_LINES
}

/// 将回合持续毫秒数格式化为 orca 风格的等宽耗时字符串（orca `formatNativeChatDuration`：
/// `12s`、`1m 0s`、`1m 3s`、`1h 2m 0s` —— 秒位始终保留，计时跳动时宽度不抖）。
pub fn format_turn_elapsed(ms: u64) -> String {
    let total_secs = ms / 1000;
    if total_secs < 60 {
        return format!("{total_secs}s");
    }
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    if mins < 60 {
        format!("{mins}m {secs}s")
    } else {
        format!("{}h {}m {secs}s", mins / 60, mins % 60)
    }
}

/// 找出已完成回合中可归入「最终答案」的最后一段非空 `AssistantText` 下标，
/// 以及在此之前是否存在需要折叠的工作过程条目（思考 / 工具 / 中间正文 / 计划）。
///
/// 返回 `(has_collapsible_work, final_answer_idx)`：
/// - `final_answer_idx`: 若存在至少一条非空 `AssistantText`，指向最后一条的下标；
/// - `has_collapsible_work`: 在非用户消息条目中，除 `final_answer_idx` 和 `SystemNotice` 外，
///   是否还存在思考/工具/中间文本/计划等工作过程。
///
/// 子代理的正文（带 `parent_tool_use_id`）挂在它的 Task 工具行下，永远不当最终答案。
pub fn split_turn_work_and_answer(items: &[TimelineItem]) -> (bool, Option<usize>) {
    let final_answer_idx = items.iter().rposition(|it| {
        matches!(
            it,
            TimelineItem::AssistantText { markdown, parent_tool_use_id: None, .. }
                if !markdown.trim().is_empty()
        )
    });

    let has_collapsible_work = items.iter().enumerate().any(|(idx, it)| {
        if Some(idx) == final_answer_idx {
            return false;
        }
        matches!(
            it,
            TimelineItem::Thinking { .. }
                | TimelineItem::ToolCall { .. }
                | TimelineItem::AssistantText { .. }
                // 任务清单是运行成员（orca），回合收起时跟着工作过程一起收
                | TimelineItem::Plan { .. }
        )
    });

    (has_collapsible_work, final_answer_idx)
}

/// 在非代码块 / 非行内代码区域内，把单个孤立的 `~` 转义为 `\~`，
/// 防止 GFM 把 `~50ms` ~ `~100ms` 误渲染为删除线，同时完整保留 `~~strikethrough~~` 与代码块原文。
pub fn escape_single_tildes(md: &str) -> String {
    if !md.contains('~') {
        return md.to_string();
    }

    let mut out = String::with_capacity(md.len() + 8);
    let mut in_fence: Option<(char, usize)> = None;

    for (line_idx, line) in md.split('\n').enumerate() {
        if line_idx > 0 {
            out.push('\n');
        }
        let trimmed = line.trim_start();
        if let Some((fence_ch, fence_len)) = in_fence {
            out.push_str(line);
            let run = trimmed.chars().take_while(|&c| c == fence_ch).count();
            if run >= fence_len && trimmed[run * fence_ch.len_utf8()..].trim().is_empty() {
                in_fence = None;
            }
            continue;
        }
        // 检测围栏代码块起始（``` 或 ~~~）
        if let Some(first) = trimmed.chars().next().filter(|&c| c == '`' || c == '~') {
            let run = trimmed.chars().take_while(|&c| c == first).count();
            if run >= 3 {
                in_fence = Some((first, run));
                out.push_str(line);
                continue;
            }
        }

        escape_single_tildes_in_line(line, &mut out);
    }

    out
}

fn escape_single_tildes_in_line(line: &str, out: &mut String) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut inline_code_ticks: Option<usize> = None;

    while i < len {
        let b = bytes[i];
        // 反引号包裹的行内代码内原样透传
        if b == b'`' {
            let start = i;
            while i < len && bytes[i] == b'`' {
                i += 1;
            }
            let count = i - start;
            out.push_str(&line[start..i]);
            match inline_code_ticks {
                None => inline_code_ticks = Some(count),
                Some(open) if open == count => inline_code_ticks = None,
                Some(_) => {}
            }
            continue;
        }

        if inline_code_ticks.is_none() && b == b'\\' && i + 1 < len {
            // 已转义字符原样透传
            let next_len = line[i + 1..]
                .chars()
                .next()
                .map(char::len_utf8)
                .unwrap_or(1);
            out.push_str(&line[i..i + 1 + next_len]);
            i += 1 + next_len;
            continue;
        }

        if inline_code_ticks.is_none() && b == b'~' {
            let start = i;
            while i < len && bytes[i] == b'~' {
                i += 1;
            }
            let run = i - start;
            if run == 1 {
                out.push_str("\\~");
            } else {
                out.push_str(&line[start..i]);
            }
            continue;
        }

        let ch_len = line[i..].chars().next().map(char::len_utf8).unwrap_or(1);
        out.push_str(&line[i..i + ch_len]);
        i += ch_len;
    }
}

/// 从 Markdown 正文中提取可能的本地文件路径候选（忽略代码围栏、`http://`/`https://` URL 与已有链接 URL），
/// 自动剥离尾部的 `:行号[:列号]` 后缀并去重，供后台批量存在性校验（§5.2）。
pub fn extract_candidate_file_paths(markdown: &str) -> Vec<String> {
    let mut found: BTreeSet<String> = BTreeSet::new();
    let mut in_fence = false;
    for line in markdown.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        for span in path_token_spans(line) {
            if let Some(cand) = clean_path_candidate(&line[span]) {
                found.insert(cand);
            }
        }
    }
    found.into_iter().collect()
}

/// 路径候选在这里断开：空白、CJK 文字（汉字 / 假名 / 谚文）与全角标点。AI 的中文回复里路径常常
/// 直接贴着汉字或全角标点（「例如，lib.rs」「改了crates/x.rs里的」「（见 a.rs）」），只按空白
/// 分词会把整串当成一个候选、永远对不上真实文件。
fn breaks_path_token(c: char) -> bool {
    if c.is_whitespace() {
        return true;
    }
    matches!(
        c as u32,
        0x2E80..=0x2FDF // CJK 部首 / 康熙部首
            | 0x3000..=0x303F // CJK 符号与标点（、。「」【】〈〉……）
            | 0x3040..=0x30FF // 平假名 / 片假名
            | 0x3100..=0x31FF // 注音 / 谚文兼容字母 / 片假名扩展
            | 0x3200..=0x33FF // 带圈 / 兼容 CJK
            | 0x3400..=0x4DBF // 扩展 A
            | 0x4E00..=0x9FFF // 基本汉字
            | 0xAC00..=0xD7AF // 谚文音节
            | 0xF900..=0xFAFF // 兼容汉字
            | 0xFE30..=0xFE4F // CJK 兼容形式（竖排标点）
            | 0xFF00..=0xFFEF // 全角 / 半角形式（，：；（）！？）
            | 0x20000..=0x3FFFF // 扩展 B 及以后
    ) || matches!(c, '“' | '”' | '‘' | '’' | '…' | '—' | '·')
}

/// 一行里的路径候选片段（字节区间）。提取与替换共用这一个口径，保证提取出的候选替换时
/// 一定能在原文里找回来。
///
/// 行内代码 `` `…` ``（中间没有空白）整段算一个片段、里面的汉字不断开：代码记号里的路径本来
/// 就是完整的（`docs/计划.md`），按 CJK 断开反而切碎了它。
fn path_token_spans(line: &str) -> Vec<std::ops::Range<usize>> {
    let mut spans = Vec::new();
    let mut start: Option<usize> = None;
    let mut chars = line.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if c == '`'
            && let Some(close) = line[i + 1..].find('`')
            && close > 0
            && !line[i + 1..i + 1 + close].chars().any(char::is_whitespace)
        {
            // 跳过整个代码记号（含收尾的反引号），片段在它之后照常延续
            start.get_or_insert(i);
            let end = i + 1 + close + 1;
            while chars.peek().is_some_and(|(j, _)| *j < end) {
                chars.next();
            }
            continue;
        }
        if breaks_path_token(c) {
            if let Some(s) = start.take() {
                spans.push(s..i);
            }
        } else {
            start.get_or_insert(i);
        }
    }
    if let Some(s) = start {
        spans.push(s..line.len());
    }
    spans
}

fn clean_path_candidate(raw: &str) -> Option<String> {
    let s = raw.trim_matches(|c: char| {
        matches!(
            c,
            '`' | '"'
                | '\''
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '<'
                | '>'
                | ','
                | ';'
                | '。'
                | '，'
                | '、'
                | '：'
        )
    });
    if s.is_empty()
        || s.contains("://")
        || s.starts_with("mailto:")
        || s.starts_with('@')
        || s.starts_with('$')
        || s.starts_with('#')
    {
        return None;
    }
    let base = strip_line_col_suffix(s);
    if base.len() < 3 || base.len() > 260 {
        return None;
    }
    let has_sep = base.contains('/') || base.contains('\\');
    let has_ext = base.rsplit_once('.').is_some_and(|(stem, ext)| {
        !stem.is_empty()
            && !ext.is_empty()
            && ext.len() <= 8
            && ext.chars().all(|c| c.is_ascii_alphanumeric())
    });
    if !has_sep && !has_ext {
        return None;
    }
    if !has_sep
        && base
            .chars()
            .all(|c| c.is_ascii_digit() || c == '.' || c == 'v' || c == 'V')
    {
        return None;
    }
    if base
        .chars()
        .any(|c| matches!(c, '*' | '?' | '|' | '"' | '<' | '>'))
    {
        return None;
    }
    Some(base.replace('\\', "/"))
}

fn strip_line_col_suffix(s: &str) -> &str {
    let mut cur = s;
    for _ in 0..2 {
        if let Some((head, tail)) = cur.rsplit_once(':')
            && !tail.is_empty()
            && tail.chars().all(|c| c.is_ascii_digit())
            && head.len() > 2
        {
            cur = head;
        } else {
            break;
        }
    }
    cur.trim_end_matches('.')
}

/// 编码 `mt-file://` 内部链接（保留 ASCII 路径字符，其余字节按 `%XX` 转义）。
pub fn encode_mt_file_link(abs_path: &str) -> String {
    let mut out = String::from("mt-file://");
    for b in abs_path.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b':') {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

/// 解码 `mt-file://` 内部链接回本地文件路径。
pub fn decode_mt_file_link(href: &str) -> Option<String> {
    let rest = href.strip_prefix("mt-file://")?;
    // `#行:列` 片段不属于路径（路径里的 `#` 编码成了 `%23`）
    let rest = rest.split('#').next().unwrap_or(rest);
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(v) = u8::from_str_radix(hex, 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

/// 将 Markdown 正文中已验证存在的文件路径替换为 `[path](mt-file://...)` 可点击链接（§5.2）。
pub fn linkify_verified_file_paths(
    markdown: &str,
    verified_abs: &HashMap<String, String>,
) -> String {
    if verified_abs.is_empty() {
        return markdown.to_string();
    }
    let mut out = String::with_capacity(markdown.len() + 64);
    let mut in_fence = false;
    for line in markdown.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            out.push_str(line);
            continue;
        }
        if in_fence {
            out.push_str(line);
            continue;
        }
        out.push_str(&linkify_single_line(line, verified_abs));
    }
    out
}

fn linkify_single_line(line: &str, verified_abs: &HashMap<String, String>) -> String {
    let mut out = String::with_capacity(line.len() + 32);
    let mut cursor = 0usize;
    let mut in_link_bracket = false;
    let mut in_link_paren = false;
    // 片段之前出现过的反引号个数：奇数 = 片段落在一段带空白的行内代码里（`cargo test a.rs`），
    // 那里面改成链接语法只会原样显示成 `[a.rs](mt-file://…)`
    let mut ticks_before = 0usize;

    for span in path_token_spans(line) {
        let gap = &line[cursor..span.start];
        ticks_before += gap.matches('`').count();
        out.push_str(gap);
        cursor = span.end;
        let token = &line[span];
        let inside_code = ticks_before % 2 == 1;
        let token_ticks = token.matches('`').count();
        ticks_before += token_ticks;
        if inside_code || token_ticks % 2 == 1 {
            out.push_str(token);
            continue;
        }
        if token.contains("](") || token.starts_with("http://") || token.starts_with("https://") {
            // `[foo bar](x)` 的后半截：链接文字到此结束
            if token.contains("](") {
                in_link_bracket = false;
            }
            out.push_str(token);
            continue;
        }
        if token.contains('[') {
            in_link_bracket = true;
        }
        if in_link_bracket {
            if token.contains(']') {
                in_link_bracket = false;
            }
            out.push_str(token);
            continue;
        }
        if token.starts_with('(') && token.contains("mt-file://") {
            in_link_paren = true;
        }
        if in_link_paren {
            if token.contains(')') {
                in_link_paren = false;
            }
            out.push_str(token);
            continue;
        }

        let (leading, core, trailing) = split_token_wrappers(token);
        if let Some(cand) = clean_path_candidate(core)
            && let Some(abs) = verified_abs.get(&cand)
        {
            // `a.rs:12:3` 的行列号带进链接，打开时跳到那一行（R3#36）
            let (_, line, column) = super::message_links::split_line_col_suffix(
                core.trim_matches('`').trim_end_matches('.'),
            );
            let href = super::message_links::encode_mt_file_link_at(abs, line, column);
            out.push_str(leading);
            out.push('[');
            out.push_str(core);
            out.push_str("](");
            out.push_str(&href);
            out.push(')');
            out.push_str(trailing);
        } else {
            out.push_str(token);
        }
    }
    out.push_str(&line[cursor..]);
    out
}

fn split_token_wrappers(token: &str) -> (&str, &str, &str) {
    let is_wrap = |c: char| {
        matches!(
            c,
            '"' | '\''
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '<'
                | '>'
                | ','
                | ';'
                | '。'
                | '，'
                | '、'
                | '：'
        )
    };
    let mut start = 0;
    for (idx, ch) in token.char_indices() {
        if is_wrap(ch) {
            start = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    let mut end = token.len();
    for (idx, ch) in token.char_indices().rev() {
        if idx < start {
            break;
        }
        if is_wrap(ch) {
            end = idx;
        } else {
            break;
        }
    }
    (&token[..start], &token[start..end], &token[end..])
}

/// 收集 `seq >= from_seq` 所有回合里编辑类工具触及的文件路径（供 P0-6 Rewind 安全回滚范围收窄）。
/// 被拒绝、失败、还在等批准的编辑没有落到文件上，不算。
pub fn collect_edit_touched_paths(turns: &[AgentTurn], from_seq: u64) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for turn in turns.iter().filter(|t| t.seq >= from_seq) {
        for item in &turn.items {
            if let TimelineItem::ToolCall {
                category,
                summary,
                file_diff,
                status,
                ..
            } = item
            {
                if *category != ToolCategory::Edit && file_diff.is_none() {
                    continue;
                }
                if matches!(
                    status,
                    ToolStatus::Denied | ToolStatus::Failed | ToolStatus::WaitingApproval
                ) {
                    continue;
                }
                if let Some(diff) = file_diff {
                    if !diff.file_path.is_empty() && seen.insert(diff.file_path.clone()) {
                        out.push(diff.file_path.clone());
                    }
                    if let Some(old) = diff.old_path.as_ref()
                        && !old.is_empty()
                        && seen.insert(old.clone())
                    {
                        out.push(old.clone());
                    }
                } else {
                    let s = summary.trim();
                    if !s.is_empty() && seen.insert(s.to_string()) {
                        out.push(s.to_string());
                    }
                }
            }
        }
    }
    out
}

/// 粗略估算一个回合在时间线中投影出的视觉行数（供 §5.1 历史分页首屏 ~300 行 / 每页 ~200 行预算）。
pub fn estimate_turn_visual_rows(turn: &AgentTurn) -> usize {
    let mut count = 2usize;
    for item in &turn.items {
        match item {
            TimelineItem::UserMessage { .. } => count += 1,
            // 子代理正文挂在 Task 行下，不单独占行
            TimelineItem::AssistantText {
                parent_tool_use_id: Some(_),
                ..
            } => {}
            TimelineItem::AssistantText { markdown, .. } => {
                count += (markdown.len() / 400).clamp(1, 12) + 1;
            }
            TimelineItem::Thinking { .. } | TimelineItem::ToolCall { .. } => count += 1,
            TimelineItem::Plan { .. } | TimelineItem::SystemNotice { .. } => count += 1,
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_session::{InlineFileDiff, ToolStatus, TurnStatus};

    #[test]
    fn user_message_collapse_thresholds_match_orca() {
        assert!(!should_collapse_user_message("short"));
        let eight_lines = (0..8)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!should_collapse_user_message(&eight_lines));
        let nine_lines = (0..9)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(should_collapse_user_message(&nine_lines));

        let exact_600: String = "a".repeat(600);
        assert!(!should_collapse_user_message(&exact_600));
        let over_600: String = "字".repeat(601);
        assert!(should_collapse_user_message(&over_600));
    }

    #[test]
    fn turn_elapsed_formats_seconds_minutes_hours() {
        assert_eq!(format_turn_elapsed(0), "0s");
        assert_eq!(format_turn_elapsed(12_400), "12s");
        assert_eq!(format_turn_elapsed(60_000), "1m 0s");
        assert_eq!(format_turn_elapsed(63_000), "1m 3s");
        assert_eq!(format_turn_elapsed(3_720_000), "1h 2m 0s");
        assert_eq!(format_turn_elapsed(3_725_900), "1h 2m 5s");
    }

    #[test]
    fn single_tilde_escaped_while_strikethrough_and_code_preserved() {
        assert_eq!(
            escape_single_tildes("耗时 ~50ms 到 ~100ms，~~旧方案~~已废弃"),
            "耗时 \\~50ms 到 \\~100ms，~~旧方案~~已废弃"
        );
        assert_eq!(
            escape_single_tildes("path `~/foo` and ~bar"),
            "path `~/foo` and \\~bar"
        );
        let fenced = "```bash\ncd ~ && ls ~foo\n```\n约 ~3 秒";
        assert_eq!(
            escape_single_tildes(fenced),
            "```bash\ncd ~ && ls ~foo\n```\n约 \\~3 秒"
        );
    }

    #[test]
    fn split_turn_identifies_collapsible_work_and_final_answer() {
        let items = vec![
            TimelineItem::UserMessage {
                id: "u1".into(),
                text: "fix".into(),
                attachments: vec![],
                reply_to: None,
            },
            TimelineItem::ToolCall {
                id: "t1".into(),
                category: ToolCategory::Read,
                name: "Read".into(),
                summary: "a.rs".into(),
                input_json: String::new(),
                output_text: String::new(),
                file_diff: None,
                status: ToolStatus::Completed,
                exit_code: None,
                duration_ms: None,
                started_at_ms: None,
                parent_tool_use_id: None,
                meta: Default::default(),
            },
            TimelineItem::AssistantText {
                id: "a1".into(),
                markdown: "先看一下".into(),
                finished: true,
                parent_tool_use_id: None,
            },
            TimelineItem::AssistantText {
                id: "a2".into(),
                markdown: "已修复完成。".into(),
                finished: true,
                parent_tool_use_id: None,
            },
        ];
        assert_eq!(split_turn_work_and_answer(&items), (true, Some(3)));

        let simple_qa = vec![
            TimelineItem::UserMessage {
                id: "u1".into(),
                text: "hi".into(),
                attachments: vec![],
                reply_to: None,
            },
            TimelineItem::AssistantText {
                id: "a1".into(),
                markdown: "hello!".into(),
                finished: true,
                parent_tool_use_id: None,
            },
        ];
        assert_eq!(split_turn_work_and_answer(&simple_qa), (false, Some(1)));

        // 任务清单是运行成员：只有清单 + 回答的回合也要能收起 / 展开
        let mut with_plan = simple_qa.clone();
        with_plan.insert(
            1,
            TimelineItem::Plan {
                id: "p1".into(),
                steps: vec![],
                prev_steps: vec![],
            },
        );
        assert_eq!(split_turn_work_and_answer(&with_plan), (true, Some(2)));
    }

    /// 子代理的正文排在主回复之后也不能抢「最终答案」的位置，它算工作过程。
    #[test]
    fn subagent_prose_is_never_the_final_answer() {
        let items = vec![
            TimelineItem::AssistantText {
                id: "main".into(),
                markdown: "主代理的结论".into(),
                finished: true,
                parent_tool_use_id: None,
            },
            TimelineItem::AssistantText {
                id: "sub".into(),
                markdown: "子代理的中间输出".into(),
                finished: true,
                parent_tool_use_id: Some("task-1".into()),
            },
        ];
        assert_eq!(split_turn_work_and_answer(&items), (true, Some(0)));
        assert!(items[1].is_subagent_prose());
        assert_eq!(items[1].subagent_parent(), Some("task-1"));
        assert!(!items[0].is_subagent_prose());
    }

    #[test]
    fn file_path_extraction_and_linkification_respects_fences_and_verified_set() {
        let md = "请查看 `crates/mt-app/src/main.rs:42` 和 missing/no.rs 以及 https://example.com/a.rs\n```rust\n// crates/mt-app/src/main.rs\n```";
        let cands = extract_candidate_file_paths(md);
        assert!(cands.contains(&"crates/mt-app/src/main.rs".to_string()));
        assert!(cands.contains(&"missing/no.rs".to_string()));
        assert!(!cands.iter().any(|c| c.contains("example.com")));

        let mut verified = HashMap::new();
        verified.insert(
            "crates/mt-app/src/main.rs".to_string(),
            "D:/repo/crates/mt-app/src/main.rs".to_string(),
        );
        let linked = linkify_verified_file_paths(md, &verified);
        assert!(linked.contains(
            "[`crates/mt-app/src/main.rs:42`](mt-file://D:/repo/crates/mt-app/src/main.rs#42)"
        ));
        assert!(!linked.contains("missing/no.rs](mt-file://"));
        assert!(linked.contains("// crates/mt-app/src/main.rs\n```"));

        let decoded = decode_mt_file_link("mt-file://D:/repo/my%20file.rs");
        assert_eq!(decoded.as_deref(), Some("D:/repo/my file.rs"));
    }

    /// 12-10 E2E：紧贴汉字 / 全角标点的路径不变成链接。提取与替换按同一口径在 CJK 与全角标点处断开。
    #[test]
    fn 紧贴中文与全角标点的路径也能提取并变成链接() {
        let verified: HashMap<String, String> = [
            ("lib.rs", "D:/r/lib.rs"),
            ("a.rs", "D:/r/a.rs"),
            ("crates/x.rs", "D:/r/crates/x.rs"),
            ("docs/计划.md", "D:/r/docs/计划.md"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let link = |p: &str| encode_mt_file_link(&verified[p]);
        let cases: &[(&str, &str, String)] = &[
            (
                "例如，lib.rs",
                "lib.rs",
                format!("例如，[lib.rs]({})", link("lib.rs")),
            ),
            (
                "a.rs，并把",
                "a.rs",
                format!("[a.rs]({})，并把", link("a.rs")),
            ),
            (
                "改了crates/x.rs里的",
                "crates/x.rs",
                format!("改了[crates/x.rs]({})里的", link("crates/x.rs")),
            ),
            (
                "（见 a.rs）",
                "a.rs",
                format!("（见 [a.rs]({})）", link("a.rs")),
            ),
            ("`a.rs`。", "a.rs", format!("[`a.rs`]({})。", link("a.rs"))),
            // 代码记号里的路径整段算一个候选，里面的汉字不断开
            (
                "看`docs/计划.md`里的",
                "docs/计划.md",
                format!("看[`docs/计划.md`]({})里的", link("docs/计划.md")),
            ),
        ];
        for (md, cand, linked) in cases {
            let cands = extract_candidate_file_paths(md);
            assert!(
                cands.contains(&cand.to_string()),
                "{md}：候选 {cands:?} 里应有 {cand}"
            );
            assert_eq!(&linkify_verified_file_paths(md, &verified), linked, "{md}");
        }
        // 带空白的行内代码里不改链接语法（否则原样显示成 `[a.rs](mt-file://…)`）
        let md = "运行 `cargo test a.rs` 之后";
        assert_eq!(linkify_verified_file_paths(md, &verified), md);
        // 已有链接的文字与 URL 不动；`[foo bar](x)` 之后的路径照常识别
        let md = "[说明 文档](docs/a.md) 与 a.rs";
        assert_eq!(
            linkify_verified_file_paths(md, &verified),
            format!("[说明 文档](docs/a.md) 与 [a.rs]({})", link("a.rs"))
        );
        // 纯中文 / 版本号 / 网址不产生候选
        assert!(extract_candidate_file_paths("你好，世界。版本 1.2.3").is_empty());
        assert!(extract_candidate_file_paths("见 https://example.com/a.rs。").is_empty());
    }

    #[test]
    fn collect_edit_touched_paths_filters_by_seq_and_category() {
        let turns = vec![
            AgentTurn {
                id: "t1".into(),
                seq: 1,
                status: TurnStatus::Completed,
                started_at_ms: 0,
                completed_at_ms: Some(1),
                items: vec![TimelineItem::ToolCall {
                    id: "c1".into(),
                    category: ToolCategory::Edit,
                    name: "Edit".into(),
                    summary: "old.rs".into(),
                    input_json: String::new(),
                    output_text: String::new(),
                    file_diff: Some(InlineFileDiff {
                        file_path: "old.rs".into(),
                        ..Default::default()
                    }),
                    status: ToolStatus::Completed,
                    exit_code: None,
                    duration_ms: None,
                    started_at_ms: None,
                    parent_tool_use_id: None,
                    meta: Default::default(),
                }],
                turn_diff: None,
                cost_usd: None,
                cli_anchor: None,
            },
            AgentTurn {
                id: "t2".into(),
                seq: 2,
                status: TurnStatus::Completed,
                started_at_ms: 0,
                completed_at_ms: Some(1),
                items: vec![
                    TimelineItem::ToolCall {
                        id: "c2".into(),
                        category: ToolCategory::Read,
                        name: "Read".into(),
                        summary: "read_only.rs".into(),
                        input_json: String::new(),
                        output_text: String::new(),
                        file_diff: None,
                        status: ToolStatus::Completed,
                        exit_code: None,
                        duration_ms: None,
                        started_at_ms: None,
                        parent_tool_use_id: None,
                        meta: Default::default(),
                    },
                    TimelineItem::ToolCall {
                        id: "c3".into(),
                        category: ToolCategory::Edit,
                        name: "Write".into(),
                        summary: "new.rs".into(),
                        input_json: String::new(),
                        output_text: String::new(),
                        file_diff: Some(InlineFileDiff {
                            file_path: "new.rs".into(),
                            ..Default::default()
                        }),
                        status: ToolStatus::Completed,
                        exit_code: None,
                        duration_ms: None,
                        started_at_ms: None,
                        parent_tool_use_id: None,
                        meta: Default::default(),
                    },
                ],
                turn_diff: None,
                cost_usd: None,
                cli_anchor: None,
            },
        ];
        assert_eq!(collect_edit_touched_paths(&turns, 2), vec!["new.rs"]);

        // 没改成的编辑不算碰过这个文件
        for (status, touched) in [
            (ToolStatus::Denied, false),
            (ToolStatus::Failed, false),
            (ToolStatus::WaitingApproval, false),
            (ToolStatus::Interrupted, true),
        ] {
            let mut turns = turns.clone();
            for item in &mut turns[1].items {
                if let TimelineItem::ToolCall { status: s, .. } = item {
                    *s = status;
                }
            }
            assert_eq!(
                !collect_edit_touched_paths(&turns, 2).is_empty(),
                touched,
                "{status:?}"
            );
        }
    }
}
