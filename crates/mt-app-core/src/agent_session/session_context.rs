//! 「复制上下文」（Copy Context）的正文：把会话时间线压成一段给别的 agent 读的纯文本摘录。
//!
//! 逐段移植 orca @ 326470a4：
//! - `shared/native-chat/transcript/agent-session-handoff-context.ts`（[`build_handoff_context`]）：
//!   对话消息与工具证据分开记预算，再按时间线顺序还原；首条用户消息、最新一条用户消息与最新一条
//!   助手回复优先保留，工具证据从新到旧取到 8000 字为止；
//! - `shared/agent-session/conversation-context/agent-session-fork-context.ts`
//!   （[`build_bounded_session_transcript`]）：剥掉终端转义、压连续空行、去控制字符后按 36000 字
//!   从尾部截断（`agent-session-context-budget.ts::trimAgentSessionContext`）。
//!
//! 长度一律按 Unicode 标量（`char`）计，orca 按 UTF-16 码元计；预算是近似量，差别不影响取舍。
//! 推理块与子代理条目不进摘录（orca 跳过 reasoning 消息；子代理的正文不属于主对话）。

use super::model::{AgentTurn, MessageAttachment, TimelineItem, ToolStatus};

const MAX_CONTEXT_CHARS: usize = 36_000;
const MAX_TOOL_CHARS: i64 = 8_000;
const MAX_MESSAGE_CHARS: i64 = 8_000;
const MAX_TOOL_INPUT_CHARS: i64 = 1_000;
const MAX_TOOL_OUTPUT_CHARS: i64 = 2_000;
const MIN_ENTRY_CHARS: i64 = 256;
/// 原始文本先按 4 倍预算从尾部截一刀再清洗，免得超长回看被反复扫描。
const MAX_CAPTURE_SANITIZE_CHARS: usize = MAX_CONTEXT_CHARS * 4;
pub const HANDOFF_OMISSION_MARKER: &str =
    "[mini-term: some saved chat messages or tool details omitted from this excerpt]";
pub const HANDOFF_SHORTENING_MARKER: &str = "\n[mini-term: middle omitted]\n";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    User,
    Assistant,
}

impl Role {
    fn label(self) -> &'static str {
        match self {
            Role::User => "user",
            Role::Assistant => "assistant",
        }
    }
}

/// 一次工具调用：mini-term 的一行 `ToolCall` 同时带输入与输出，对应 orca 的一对 call / result 块。
struct ToolPair<'a> {
    name: &'a str,
    id: &'a str,
    state: &'static str,
    input: &'a str,
    /// `Some(is_error)`：有结果块。
    result: Option<(bool, &'a str)>,
}

/// 时间线上的一条「消息」（orca 的 `NativeChatMessage`）：对话正文或一次工具调用。
enum ChatMessage<'a> {
    Conversation { role: Role, blocks: Vec<String> },
    Tool(ToolPair<'a>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    message: usize,
    block: usize,
    text: String,
}

fn char_len(value: &str) -> usize {
    value.chars().count()
}

/// 按字符下标取 `[start, end)`，越界自动夹紧（同 JS `String.prototype.slice` 的正下标语义）。
fn slice_chars(value: &str, start: usize, end: usize) -> String {
    if start >= end {
        return String::new();
    }
    value.chars().skip(start).take(end - start).collect()
}

fn entry_chars(entries: &[Entry]) -> i64 {
    entries.iter().map(|e| char_len(&e.text) as i64 + 2).sum()
}

fn collect_messages(turns: &[AgentTurn]) -> Vec<ChatMessage<'_>> {
    let mut out = Vec::new();
    for item in turns.iter().flat_map(|t| t.items.iter()) {
        match item {
            TimelineItem::UserMessage {
                text, attachments, ..
            } => {
                let mut blocks = vec![text.clone()];
                for att in attachments {
                    if let MessageAttachment::LocalImage { path, name } = att {
                        let label = if path.is_empty() { name } else { path };
                        let label = if label.is_empty() {
                            "image omitted"
                        } else {
                            label
                        };
                        blocks.push(format!(
                            "[image] {}",
                            excerpt(label, (MAX_MESSAGE_CHARS / 2) as usize)
                        ));
                    }
                }
                out.push(ChatMessage::Conversation {
                    role: Role::User,
                    blocks,
                });
            }
            TimelineItem::AssistantText {
                markdown,
                parent_tool_use_id: None,
                ..
            } => out.push(ChatMessage::Conversation {
                role: Role::Assistant,
                blocks: vec![markdown.clone()],
            }),
            TimelineItem::ToolCall {
                id,
                name,
                input_json,
                output_text,
                status,
                parent_tool_use_id: None,
                ..
            } => {
                let state = match status {
                    ToolStatus::Running | ToolStatus::WaitingApproval => "running",
                    ToolStatus::Completed => "completed",
                    ToolStatus::Failed | ToolStatus::Denied => "failed",
                    ToolStatus::Interrupted => "interrupted",
                };
                let finished = matches!(
                    status,
                    ToolStatus::Completed | ToolStatus::Failed | ToolStatus::Denied
                );
                let result = (finished || !output_text.is_empty()).then_some((
                    matches!(status, ToolStatus::Failed | ToolStatus::Denied),
                    output_text.as_str(),
                ));
                out.push(ChatMessage::Tool(ToolPair {
                    name,
                    id,
                    state,
                    input: input_json,
                    result,
                }));
            }
            _ => {}
        }
    }
    out
}

/// 把会话时间线压成 Copy Context 摘录（`buildAgentSessionHandoffContext`）；没有可用内容时返回空串。
pub fn build_handoff_context(turns: &[AgentTurn]) -> String {
    let messages = collect_messages(turns);
    let (mut entries, tools_omitted) = select_tool_evidence(&messages);
    let mut remaining = MAX_CONTEXT_CHARS as i64
        - entry_chars(&entries)
        - char_len(HANDOFF_OMISSION_MARKER) as i64
        - 2;
    let mut omitted = false;
    for candidate in prioritize_conversation(&messages) {
        if remaining < MIN_ENTRY_CHARS {
            omitted = true;
            break;
        }
        let limit = MAX_MESSAGE_CHARS.min(remaining) - 2;
        let (selected, shortened) = excerpt_conversation(candidate, limit.max(0) as usize);
        remaining -= entry_chars(&selected);
        entries.extend(selected);
        omitted |= shortened;
    }
    entries.sort_by_key(|e| (e.message, e.block));
    if entries.is_empty() {
        return String::new();
    }
    let mut parts: Vec<&str> = Vec::with_capacity(entries.len() + 1);
    if omitted || tools_omitted {
        parts.push(HANDOFF_OMISSION_MARKER);
    }
    parts.extend(entries.iter().map(|e| e.text.as_str()));
    parts.join("\n\n")
}

/// 候选对话按优先级排序：首条 / 最新用户消息与最新助手回复排最前，其余从新到旧。
fn prioritize_conversation(messages: &[ChatMessage<'_>]) -> Vec<Vec<Entry>> {
    let mut candidates: Vec<(usize, Role, Vec<Entry>)> = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        let ChatMessage::Conversation { role, blocks } = message else {
            continue;
        };
        let mut entries: Vec<Entry> = blocks
            .iter()
            .enumerate()
            .filter(|(_, text)| !text.trim().is_empty())
            .map(|(block, text)| Entry {
                message: index,
                block,
                text: text.clone(),
            })
            .collect();
        let Some(first) = entries.first_mut() else {
            continue;
        };
        first.text = format!("[{}] {}", role.label(), first.text);
        candidates.push((index, *role, entries));
    }
    let first_user = candidates.iter().find(|c| c.1 == Role::User).map(|c| c.0);
    let latest_user = candidates
        .iter()
        .rev()
        .find(|c| c.1 == Role::User)
        .map(|c| c.0);
    let latest_assistant = candidates
        .iter()
        .rev()
        .find(|c| c.1 == Role::Assistant)
        .map(|c| c.0);
    let priority = |index: usize| -> u8 {
        if Some(index) == first_user
            || Some(index) == latest_user
            || Some(index) == latest_assistant
        {
            0
        } else {
            1
        }
    };
    candidates.sort_by(|a, b| priority(a.0).cmp(&priority(b.0)).then(b.0.cmp(&a.0)));
    candidates.into_iter().map(|c| c.2).collect()
}

/// 工具证据：从最新一条往回取，预算 8000 字，不足 256 字即停并记「有省略」。
fn select_tool_evidence(messages: &[ChatMessage<'_>]) -> (Vec<Entry>, bool) {
    let mut entries = Vec::new();
    let mut remaining = MAX_TOOL_CHARS;
    let mut omitted = false;
    for (index, message) in messages.iter().enumerate().rev() {
        let ChatMessage::Tool(pair) = message else {
            continue;
        };
        if remaining < MIN_ENTRY_CHARS {
            return (entries, true);
        }
        let (parts, shortened) = format_tool_pair(pair, index, remaining);
        omitted |= shortened;
        remaining -= entry_chars(&parts);
        entries.extend(parts);
    }
    (entries, omitted)
}

fn format_tool_pair(pair: &ToolPair<'_>, index: usize, max_chars: i64) -> (Vec<Entry>, bool) {
    let reference = |id: &str| {
        if id.is_empty() {
            String::new()
        } else {
            format!("call={} ", excerpt(id, 100))
        }
    };
    let name = excerpt(pair.name, 100);
    let mut parts = vec![Entry {
        message: index,
        block: 0,
        text: format!(
            "[tool {name} {} input preview] {}",
            pair.state,
            reference(pair.id)
        ),
    }];
    if let Some((is_error, _)) = pair.result {
        parts.push(Entry {
            message: index,
            block: 1,
            text: format!(
                "[tool result{}] {}",
                if is_error { " error" } else { "" },
                reference(pair.id)
            ),
        });
    }
    let mut remaining = max_chars - entry_chars(&parts);
    if remaining < 0 {
        return (Vec::new(), true);
    }
    let mut shortened = name != pair.name;
    let has_result = pair.result.is_some();
    for part in &mut parts {
        let (value, limit) = if part.block == 0 {
            let cap = if has_result { remaining / 2 } else { remaining };
            (pair.input, MAX_TOOL_INPUT_CHARS.min(cap))
        } else {
            let output = pair.result.map(|(_, out)| out).unwrap_or_default();
            (output, MAX_TOOL_OUTPUT_CHARS.min(remaining))
        };
        let preview = excerpt(value, limit.max(0) as usize);
        remaining -= char_len(&preview) as i64;
        shortened |= preview != value;
        part.text.push_str(&preview);
    }
    (parts, shortened)
}

/// 一条消息的各块拼起来超长时掐头留尾，块的位置保留（工具证据仍夹在前后正文之间）。
fn excerpt_conversation(entries: Vec<Entry>, max_chars: usize) -> (Vec<Entry>, bool) {
    let text = entries
        .iter()
        .map(|e| e.text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    let total = char_len(&text);
    if total <= max_chars {
        return (entries, false);
    }
    let (head_end, tail_start) = excerpt_bounds(total, max_chars.saturating_sub(2));
    let mut head = slice_entries(&entries, 0, head_end);
    let tail = slice_entries(&entries, tail_start, total);
    if let Some(last) = head.last_mut() {
        last.text.push_str(HANDOFF_SHORTENING_MARKER);
    }
    head.extend(tail);
    (head, true)
}

fn slice_entries(entries: &[Entry], start: usize, end: usize) -> Vec<Entry> {
    let mut offset = 0usize;
    let mut out = Vec::new();
    for entry in entries {
        let len = char_len(&entry.text);
        let text = slice_chars(
            &entry.text,
            start.saturating_sub(offset),
            end.saturating_sub(offset),
        );
        offset += len + 2;
        if !text.is_empty() {
            out.push(Entry {
                text,
                ..entry.clone()
            });
        }
    }
    out
}

/// 超长时保留首尾、中间换成省略标记（`excerpt`）。
fn excerpt(value: &str, max_chars: usize) -> String {
    let len = char_len(value);
    if len <= max_chars {
        return value.to_string();
    }
    if max_chars < char_len(HANDOFF_SHORTENING_MARKER) {
        return slice_chars(value, 0, max_chars);
    }
    let (head_end, tail_start) = excerpt_bounds(len, max_chars);
    format!(
        "{}{}{}",
        slice_chars(value, 0, head_end),
        HANDOFF_SHORTENING_MARKER,
        slice_chars(value, tail_start, len)
    )
}

fn excerpt_bounds(len: usize, max_chars: usize) -> (usize, usize) {
    let available = max_chars.saturating_sub(char_len(HANDOFF_SHORTENING_MARKER));
    let head_end = available.div_ceil(2).min(len);
    let tail_start = len.saturating_sub(available / 2);
    (head_end, tail_start)
}

/// 清洗终端文本：剥 OSC / CSI / 两字节转义，CRLF 归一、连续换行最多留 3 个，去不可见控制字符，
/// 首尾去空白（`cleanAgentSessionForkTranscript`）。
pub fn clean_session_transcript(value: &str) -> String {
    const ESC: char = '\u{1b}';
    let chars: Vec<char> = value.chars().collect();
    let mut out = String::with_capacity(value.len());
    let mut newline_run = 0usize;
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == ESC
            && let Some(end) = terminal_escape_end(&chars, index)
        {
            index = end + 1;
            continue;
        }
        if ch == '\r' || ch == '\n' {
            if ch == '\r' && chars.get(index + 1) == Some(&'\n') {
                index += 1;
            }
            if newline_run < 3 {
                out.push('\n');
            }
            newline_run += 1;
            index += 1;
            continue;
        }
        if !is_unsupported_control(ch) {
            out.push(ch);
            newline_run = 0;
        }
        index += 1;
    }
    out.trim().to_string()
}

fn terminal_escape_end(chars: &[char], esc: usize) -> Option<usize> {
    let next = chars.get(esc + 1).copied()?;
    let code = next as u32;
    if next == ']' {
        return Some(osc_end(chars, esc + 2).unwrap_or(esc + 1));
    }
    if next == '[' {
        return csi_end(chars, esc + 2);
    }
    if (64..=90).contains(&code) || (92..=95).contains(&code) || code == 99 {
        return Some(esc + 1);
    }
    if "()*+-./".contains(next) && esc + 2 < chars.len() {
        return Some(esc + 2);
    }
    None
}

fn osc_end(chars: &[char], from: usize) -> Option<usize> {
    let mut cursor = from;
    while cursor < chars.len() {
        match chars[cursor] {
            '\u{7}' => return Some(cursor),
            '\u{1b}' if chars.get(cursor + 1) == Some(&'\\') => return Some(cursor + 1),
            _ => {}
        }
        cursor += 1;
    }
    None
}

fn csi_end(chars: &[char], from: usize) -> Option<usize> {
    let mut cursor = from;
    while cursor < chars.len() && (48..=63).contains(&(chars[cursor] as u32)) {
        cursor += 1;
    }
    while cursor < chars.len() && (32..=47).contains(&(chars[cursor] as u32)) {
        cursor += 1;
    }
    (cursor < chars.len() && (64..=126).contains(&(chars[cursor] as u32))).then_some(cursor)
}

fn is_unsupported_control(ch: char) -> bool {
    let code = ch as u32;
    code <= 8 || code == 11 || code == 12 || (14..=31).contains(&code) || code == 127
}

/// 超过 36000 字时只留尾部，前面补一行省略说明（`trimAgentSessionContext`）。
pub fn trim_session_context(value: &str) -> String {
    let len = char_len(value);
    if len <= MAX_CONTEXT_CHARS {
        return value.to_string();
    }
    let omitted = len - MAX_CONTEXT_CHARS;
    let marker = format!("\n\n[Earlier terminal output omitted: {omitted} characters]\n\n");
    let keep = MAX_CONTEXT_CHARS.saturating_sub(char_len(&marker));
    format!("{marker}{}", slice_chars(value, len - keep, len))
}

/// 复制到剪贴板的最终文本（`buildBoundedSessionTranscript`）；清洗后为空返回 `None`。
pub fn build_bounded_session_transcript(captured: &str) -> Option<String> {
    let len = char_len(captured);
    let bounded = if len > MAX_CAPTURE_SANITIZE_CHARS {
        slice_chars(captured, len - MAX_CAPTURE_SANITIZE_CHARS, len)
    } else {
        captured.to_string()
    };
    let transcript = trim_session_context(&clean_session_transcript(&bounded));
    (!transcript.is_empty()).then_some(transcript)
}

/// Copy Context 一步到位：时间线 → 摘录 → 清洗截断。`None` = 没有可复制的聊天上下文。
pub fn session_context_for_copy(turns: &[AgentTurn]) -> Option<String> {
    build_bounded_session_transcript(&build_handoff_context(turns))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(id: &str, text: &str) -> TimelineItem {
        TimelineItem::UserMessage {
            id: id.into(),
            text: text.into(),
            attachments: Vec::new(),
            reply_to: None,
        }
    }

    fn assistant(id: &str, text: &str) -> TimelineItem {
        TimelineItem::AssistantText {
            id: id.into(),
            markdown: text.into(),
            finished: true,
            parent_tool_use_id: None,
        }
    }

    fn tool(id: &str, name: &str, input: &str, output: &str, status: ToolStatus) -> TimelineItem {
        TimelineItem::ToolCall {
            id: id.into(),
            category: Default::default(),
            name: name.into(),
            summary: String::new(),
            input_json: input.into(),
            output_text: output.into(),
            file_diff: None,
            status,
            exit_code: None,
            duration_ms: None,
            started_at_ms: None,
            parent_tool_use_id: None,
            meta: Default::default(),
        }
    }

    fn turn(items: Vec<TimelineItem>) -> AgentTurn {
        AgentTurn {
            items,
            ..Default::default()
        }
    }

    #[test]
    fn 按时间线顺序拼出对话与工具证据() {
        let turns = vec![turn(vec![
            user("u1", "看看 main.rs"),
            TimelineItem::Thinking {
                id: "t".into(),
                text: "内心独白".into(),
                estimated_tokens: None,
                duration_ms: None,
                finished: true,
                parent_tool_use_id: None,
            },
            tool(
                "c1",
                "Read",
                "{\"path\":\"main.rs\"}",
                "fn main() {}",
                ToolStatus::Completed,
            ),
            tool(
                "c2",
                "Bash",
                "{\"command\":\"false\"}",
                "boom",
                ToolStatus::Failed,
            ),
            assistant("a1", "读完了"),
            // 子代理正文不进摘录
            TimelineItem::AssistantText {
                id: "sub".into(),
                markdown: "子代理正文".into(),
                finished: true,
                parent_tool_use_id: Some("task".into()),
            },
        ])];
        let text = build_handoff_context(&turns);
        assert_eq!(
            text,
            "[user] 看看 main.rs\n\n\
             [tool Read completed input preview] call=c1 {\"path\":\"main.rs\"}\n\n\
             [tool result] call=c1 fn main() {}\n\n\
             [tool Bash failed input preview] call=c2 {\"command\":\"false\"}\n\n\
             [tool result error] call=c2 boom\n\n\
             [assistant] 读完了"
        );
        assert!(!text.contains("内心独白"));
        assert!(!text.contains("子代理正文"));
    }

    #[test]
    fn 运行中的工具没有结果块_图片附件记路径() {
        let turns = vec![turn(vec![
            TimelineItem::UserMessage {
                id: "u".into(),
                text: "看图".into(),
                attachments: vec![MessageAttachment::LocalImage {
                    path: "C:/shot.png".into(),
                    name: "shot.png".into(),
                }],
                reply_to: None,
            },
            tool("c1", "Bash", "{}", "", ToolStatus::Running),
        ])];
        assert_eq!(
            build_handoff_context(&turns),
            "[user] 看图\n\n[image] C:/shot.png\n\n[tool Bash running input preview] call=c1 {}"
        );
    }

    #[test]
    fn 空会话没有上下文() {
        assert_eq!(build_handoff_context(&[]), "");
        assert_eq!(session_context_for_copy(&[]), None);
        let blank = vec![turn(vec![user("u", "   "), assistant("a", "")])];
        assert_eq!(session_context_for_copy(&blank), None);
    }

    #[test]
    fn 超长时保留首条与最新一轮并标出省略() {
        let long = "x".repeat(9_000);
        let mut items = vec![user("first", "最初的需求")];
        for i in 0..10 {
            items.push(user(&format!("u{i}"), &format!("中间消息{i} {long}")));
            items.push(assistant(&format!("a{i}"), &format!("中间回复{i} {long}")));
        }
        items.push(user("last", "最后一问"));
        items.push(assistant("final", "最后的回答"));
        let text = build_handoff_context(&[turn(items)]);
        assert!(text.starts_with(HANDOFF_OMISSION_MARKER));
        assert!(text.contains("[user] 最初的需求"));
        assert!(text.contains("[user] 最后一问"));
        assert!(text.contains("[assistant] 最后的回答"));
        assert!(text.contains(HANDOFF_SHORTENING_MARKER));
        assert!(char_len(&text) <= MAX_CONTEXT_CHARS);
        // 顺序还原：首条在最前，最新一轮在最后
        let first = text.find("最初的需求").unwrap();
        let last = text.find("最后的回答").unwrap();
        assert!(first < last);
        assert!(text.ends_with("[assistant] 最后的回答"));
    }

    #[test]
    fn 工具证据从新到旧取到预算为止() {
        let output = "o".repeat(3_000);
        let mut items = vec![user("u", "跑一堆命令")];
        for i in 0..12 {
            items.push(tool(
                &format!("c{i}"),
                "Bash",
                "{}",
                &output,
                ToolStatus::Completed,
            ));
        }
        let text = build_handoff_context(&[turn(items)]);
        assert!(text.starts_with(HANDOFF_OMISSION_MARKER));
        assert!(text.contains("call=c11"));
        assert!(!text.contains("call=c0 "));
    }

    #[test]
    fn 截断片段保留首尾() {
        let value = format!("{}{}", "a".repeat(100), "b".repeat(100));
        let cut = excerpt(&value, 60);
        assert_eq!(char_len(&cut), 60);
        assert!(cut.starts_with('a') && cut.ends_with('b'));
        assert!(cut.contains(HANDOFF_SHORTENING_MARKER));
        assert_eq!(excerpt("abcdef", 3), "abc");
    }

    #[test]
    fn 清洗终端转义与控制字符() {
        let raw = "\u{1b}[31mred\u{1b}[0m\r\n\u{1b}]0;title\u{7}ok\u{1}\n\n\n\n\nend\u{1b}(B\t!";
        assert_eq!(clean_session_transcript(raw), "red\nok\n\n\nend\t!");
        assert_eq!(clean_session_transcript("  \n  "), "");
    }

    #[test]
    fn 超出预算从尾部截断并说明省略字数() {
        let value = format!("{}{}", "h".repeat(10), "t".repeat(MAX_CONTEXT_CHARS));
        let trimmed = trim_session_context(&value);
        assert_eq!(char_len(&trimmed), MAX_CONTEXT_CHARS);
        assert!(trimmed.starts_with("\n\n[Earlier terminal output omitted: 10 characters]\n\n"));
        assert!(trimmed.ends_with('t'));
        let bounded = build_bounded_session_transcript(&value).unwrap();
        // 截断在清洗之后做（orca 同序），省略说明前面的空行保留
        assert!(bounded.starts_with("\n\n[Earlier terminal output omitted: 10 characters]"));
    }
}
