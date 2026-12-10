//! Composer 完整纯逻辑（§5.6 + D7）：
//! - 发送语义判定（Enter / Shift+Enter / Ctrl+Enter / Ctrl+Shift+Enter × 运行态 × `enter_to_queue` 配置）；
//! - ↑ / ↓ 历史消息取回（从时间线用户消息推导，连续去重，改动即退出）；
//! - 行内 pill（`@文件` / `$技能` / `≥32KB 长粘贴` / `图片引用`）的 token id 编解码与提交序列化；
//! - 文件补全排序（结合最近打开 + 目录项 `/` + 前 20 + 文件名/目录拆分）；
//! - 上下文窗口推断（协议未回报时的模型级兜底）与紧凑 token 格式化。

use std::collections::{BTreeSet, HashSet};
use std::path::Path;

use super::model::{AgentTurn, DraftInlineToken, MessageAttachment, TimelineItem};

/// 粘贴文本超过该字节阈值（32 KiB）时转为临时文件 + 「Pasted text」行内 pill（§5.6）。
pub const LARGE_PASTE_THRESHOLD_BYTES: usize = 32 * 1024;

// ─── 1. 发送语义判定（拍板 A2） ──────────────────────────────────────

/// Composer 在按下 Enter 相关快捷键时应执行的语义动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComposerSendAction {
    /// 空闲态直接发送。
    SendNow,
    /// 运行态加入排队列表，待本回合结束后自动发出。
    Queue,
    /// 运行态立即插话（Steer）。
    Steer,
    /// Ctrl+Shift+Enter：把排队列表队首以插话方式立即发出。
    SteerQueuedHead,
    /// Shift+Enter：插入换行符。
    InsertNewline,
}

/// 根据当前运行态、驱动是否支持插话、是否有输入/排队、`chat_enter_to_queue` 配置以及修饰键，
/// 决定一次 Enter 按键对应的发送语义（拍板 A2：默认运行中 Enter 排队、Ctrl+Enter 插话，可互换）。
#[allow(clippy::too_many_arguments)]
pub fn resolve_composer_enter_action(
    is_running: bool,
    can_steer: bool,
    has_input: bool,
    has_queued: bool,
    enter_to_queue: bool,
    shift: bool,
    ctrl_or_cmd: bool,
) -> Option<ComposerSendAction> {
    if ctrl_or_cmd && shift {
        return (is_running && has_queued && can_steer)
            .then_some(ComposerSendAction::SteerQueuedHead);
    }
    if shift && !ctrl_or_cmd {
        return Some(ComposerSendAction::InsertNewline);
    }
    if !has_input {
        return None;
    }
    if !is_running {
        return Some(ComposerSendAction::SendNow);
    }
    // 运行中：按配置分配 Enter 与 Ctrl/Cmd+Enter
    let wants_steer = if enter_to_queue {
        ctrl_or_cmd
    } else {
        !ctrl_or_cmd
    };
    if wants_steer && can_steer {
        Some(ComposerSendAction::Steer)
    } else {
        Some(ComposerSendAction::Queue)
    }
}

// ─── 2. ↑ / ↓ 历史取回（从时间线推导，连续去重） ─────────────────────

/// 去掉历史文本里的 `[Image #k]` 图片占位（取回的是文字，图片不跟着回来，orca `sent-prompt-history`）。
fn strip_image_placeholders(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find("[Image #") {
        let after = &rest[pos + "[Image #".len()..];
        let digits = after.chars().take_while(|c| c.is_ascii_digit()).count();
        if digits > 0 && after[digits..].starts_with(']') {
            out.push_str(&rest[..pos]);
            rest = &after[digits + 1..];
        } else {
            out.push_str(&rest[..pos + 1]);
            rest = &rest[pos + 1..];
        }
    }
    out.push_str(rest);
    out
}

/// 从时间线回合中按「最近 → 最早」提取用户发过的非空消息文本，连续重复压缩为一条（§5.6）；
/// 去掉 `[Image #k]` 占位。
pub fn extract_user_message_history(turns: &[AgentTurn]) -> Vec<String> {
    let mut history: Vec<String> = Vec::new();
    for turn in turns.iter().rev() {
        for item in turn.items.iter().rev() {
            if let TimelineItem::UserMessage { text, .. } = item {
                let cleaned = strip_image_placeholders(text);
                let trimmed = cleaned.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if history.last().is_some_and(|prev| prev == trimmed) {
                    continue;
                }
                history.push(trimmed.to_string());
            }
        }
    }
    history
}

/// Composer 历史回溯游标状态机（一改动即退出）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ComposerHistoryCursor {
    /// `None` 表示未在历史浏览模式；`Some(i)` 表示当前展示 `history[i]`（0 = 最近一条）。
    index: Option<usize>,
    /// 进入历史浏览前保留的原始草稿，向下退回底部时还原。
    saved_draft: String,
}

impl ComposerHistoryCursor {
    pub fn is_active(&self) -> bool {
        self.index.is_some()
    }

    /// 用户手动编辑文本后立即退出历史浏览模式。
    pub fn exit_on_edit(&mut self) {
        self.index = None;
        self.saved_draft.clear();
    }

    /// 按 ↑ 回溯更早一条历史（orca R1#32 / R2#26）：只能从空输入开始；光标不在首行时把按键
    /// 交还给光标移动（多行消息里能正常上移）；到最旧一条后也交还（返回 `None`）。
    pub fn navigate_up(
        &mut self,
        turns: &[AgentTurn],
        current_text: &str,
        cursor_on_first_line: bool,
    ) -> Option<String> {
        if !cursor_on_first_line || (!self.is_active() && !current_text.trim().is_empty()) {
            return None;
        }
        let history = extract_user_message_history(turns);
        if history.is_empty() {
            return None;
        }
        let next_idx = match self.index {
            None => {
                self.saved_draft = current_text.to_string();
                0
            }
            Some(i) if i + 1 >= history.len() => return None,
            Some(i) => i + 1,
        };
        self.index = Some(next_idx);
        Some(history[next_idx].clone())
    }

    /// 按 ↓ 朝更新的消息前进；光标不在末行时交还按键；退到 0 之后还原进入前的草稿（从空输入
    /// 开始，所以就是清空）并退出浏览态。
    pub fn navigate_down(
        &mut self,
        turns: &[AgentTurn],
        cursor_on_last_line: bool,
    ) -> Option<String> {
        if !cursor_on_last_line {
            return None;
        }
        let cur = self.index?;
        if cur == 0 {
            self.index = None;
            return Some(std::mem::take(&mut self.saved_draft));
        }
        let history = extract_user_message_history(turns);
        let next_idx = (cur - 1).min(history.len().saturating_sub(1));
        self.index = Some(next_idx);
        history.get(next_idx).cloned()
    }
}

// ─── 3. 行内 Pill（InlineToken）编解码与提交序列化 ──────────────────

/// 行内不可编辑原子徽标语义类型。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InlinePillKind {
    File {
        rel_path: String,
    },
    Skill {
        name: String,
    },
    PastedText {
        path: String,
        byte_len: usize,
        line_count: usize,
    },
    Image {
        path: String,
        name: String,
    },
}

const PILL_PREFIX_FILE: &str = "file:";
const PILL_PREFIX_SKILL: &str = "skill:";
const PILL_PREFIX_PASTE: &str = "paste:";
const PILL_PREFIX_IMAGE: &str = "img:";

/// 将 `InlinePillKind` 编码为 `InlineToken::id` 字符串。
pub fn encode_pill_token_id(kind: &InlinePillKind) -> String {
    match kind {
        InlinePillKind::File { rel_path } => format!("{PILL_PREFIX_FILE}{rel_path}"),
        InlinePillKind::Skill { name } => format!("{PILL_PREFIX_SKILL}{name}"),
        InlinePillKind::PastedText {
            path,
            byte_len,
            line_count,
        } => format!("{PILL_PREFIX_PASTE}{byte_len}|{line_count}|{path}"),
        InlinePillKind::Image { path, name } => format!("{PILL_PREFIX_IMAGE}{name}|{path}"),
    }
}

/// 解析 `InlineToken::id` 为结构化的 `InlinePillKind`。
pub fn decode_pill_token_id(id: &str) -> Option<InlinePillKind> {
    if let Some(rel) = id.strip_prefix(PILL_PREFIX_FILE)
        && !rel.is_empty()
    {
        return Some(InlinePillKind::File {
            rel_path: rel.to_string(),
        });
    }
    if let Some(name) = id.strip_prefix(PILL_PREFIX_SKILL)
        && !name.is_empty()
    {
        return Some(InlinePillKind::Skill {
            name: name.to_string(),
        });
    }
    if let Some(rest) = id.strip_prefix(PILL_PREFIX_PASTE) {
        let mut parts = rest.splitn(3, '|');
        let byte_len = parts.next()?.parse::<usize>().ok()?;
        let line_count = parts.next()?.parse::<usize>().ok()?;
        let path = parts.next()?;
        if !path.is_empty() {
            return Some(InlinePillKind::PastedText {
                path: path.to_string(),
                byte_len,
                line_count,
            });
        }
    }
    if let Some(rest) = id.strip_prefix(PILL_PREFIX_IMAGE) {
        let mut parts = rest.splitn(2, '|');
        let name = parts.next()?;
        let path = parts.next()?;
        if !path.is_empty() {
            return Some(InlinePillKind::Image {
                path: path.to_string(),
                name: name.to_string(),
            });
        }
    }
    None
}

/// 将输入区文本、行内 `DraftInlineToken` 列表和显式附件表序列化为发送给驱动的最终 `(text, attachments)`：
/// - `file:` token 保留 `@rel_path` 文本并补齐去重后的 `MessageAttachment::FileMention`；
/// - `skill:` token 规整为 `$name`（兼容 Claude/Codex/Agy 统一派发链路）；
/// - `paste:` token 将落盘的临时长文本内容展开回正文中（若读盘失败则回落为 `@path` 文件引用）；
/// - `img:` token 补齐去重后的 `MessageAttachment::LocalImage`。
pub fn serialize_composer_submission(
    raw_text: &str,
    tokens: &[DraftInlineToken],
    explicit_attachments: &[MessageAttachment],
    cwd: &Path,
) -> (String, Vec<MessageAttachment>) {
    let mut attachments = explicit_attachments.to_vec();
    let mut seen_files: HashSet<String> = attachments
        .iter()
        .filter_map(|a| match a {
            MessageAttachment::FileMention { path, .. } => Some(path.clone()),
            _ => None,
        })
        .collect();
    let mut seen_images: HashSet<String> = attachments
        .iter()
        .filter_map(|a| match a {
            MessageAttachment::LocalImage { path, .. } => Some(path.clone()),
            _ => None,
        })
        .collect();

    // 按起始字节升序遍历合法 token 区间并重建发送文本
    let mut sorted_tokens: Vec<&DraftInlineToken> = tokens
        .iter()
        .filter(|t| {
            t.start <= t.end
                && t.end <= raw_text.len()
                && raw_text.is_char_boundary(t.start)
                && raw_text.is_char_boundary(t.end)
        })
        .collect();
    sorted_tokens.sort_by_key(|t| t.start);

    let mut out = String::with_capacity(raw_text.len());
    let mut cursor = 0usize;

    for tok in sorted_tokens {
        if tok.start < cursor {
            continue;
        }
        out.push_str(&raw_text[cursor..tok.start]);
        match decode_pill_token_id(&tok.id) {
            Some(InlinePillKind::File { rel_path }) => {
                let p = Path::new(&rel_path);
                let abs = if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    cwd.join(p)
                };
                let abs_str = abs.to_string_lossy().into_owned();
                if seen_files.insert(abs_str.clone()) {
                    attachments.push(MessageAttachment::FileMention {
                        path: abs_str,
                        display: rel_path.clone(),
                    });
                }
                out.push('@');
                out.push_str(&rel_path);
            }
            Some(InlinePillKind::Skill { name }) => {
                out.push('$');
                out.push_str(&name);
            }
            Some(InlinePillKind::PastedText { path, .. }) => {
                // 长粘贴作为文件附件交给 agent（只给路径），正文不展开（orca R2#3）：
                // 用户气泡里不会再出现几十 KB 的整段文本，agent 按需自己去读
                if seen_files.insert(path.clone()) {
                    attachments.push(MessageAttachment::FileMention {
                        path: path.clone(),
                        display: tok.label.clone(),
                    });
                }
                out.push('@');
                out.push_str(&path);
            }
            Some(InlinePillKind::Image { path, name }) => {
                if seen_images.insert(path.clone()) {
                    attachments.push(MessageAttachment::LocalImage {
                        path,
                        name: name.clone(),
                    });
                }
                // 图片已经通过结构化附件通道发送，文本中仅保留简短占位或省略
                out.push_str(&tok.text);
            }
            None => {
                out.push_str(&raw_text[tok.start..tok.end]);
            }
        }
        cursor = tok.end;
    }
    if cursor < raw_text.len() {
        out.push_str(&raw_text[cursor..]);
    }

    (out.trim().to_string(), attachments)
}

// ─── 4. `@` 文件与目录补全排序（结合最近使用，前 20，文件名在前） ────

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileCompletionEntry {
    /// 相对路径（目录以 `/` 结尾）。
    pub rel_path: String,
    /// 文件名或末级目录名（主标题展示）。
    pub basename: String,
    /// 所在父目录路径（弱化副标题展示，空串表示位于根目录）。
    pub parent_dir: String,
    pub is_dir: bool,
    pub is_recent: bool,
}

/// 拆分相对路径为 `(basename, parent_dir)`，供补全菜单“文件名在前、路径在后”展示。
pub fn split_completion_display_path(rel_path: &str) -> (String, String) {
    let trimmed = rel_path.trim_end_matches('/');
    let suffix = if rel_path.ends_with('/') { "/" } else { "" };
    match trimmed.rsplit_once('/') {
        Some((dir, base)) => (format!("{base}{suffix}"), dir.to_string()),
        None => (format!("{trimmed}{suffix}"), String::new()),
    }
}

/// 对项目文件与推导出的目录项做模糊匹配并结合最近打开记录排序（§5.6：Recent 在前，最多取 `limit` 条）。
pub fn rank_file_completions(
    files: &[String],
    recent_files: &[String],
    query: &str,
    limit: usize,
) -> Vec<FileCompletionEntry> {
    let q = query.trim().to_ascii_lowercase();
    let recent_set: HashSet<&str> = recent_files.iter().map(String::as_str).collect();

    // 从文件列表推导出唯一父目录集合（以 `/` 结尾）
    let mut dir_set: BTreeSet<String> = BTreeSet::new();
    for f in files {
        let mut cur = f.as_str();
        while let Some((dir, _)) = cur.rsplit_once('/') {
            if dir.is_empty() {
                break;
            }
            let with_slash = format!("{dir}/");
            if !dir_set.insert(with_slash) {
                break;
            }
            cur = dir;
        }
    }

    let mut scored: Vec<(bool, i64, FileCompletionEntry)> = Vec::new();

    // 辅助评分：越低越靠前
    let score_path = |path: &str, basename: &str| -> Option<i64> {
        if q.is_empty() {
            return Some(0);
        }
        let base_l = basename.to_ascii_lowercase();
        let path_l = path.to_ascii_lowercase();
        if base_l == q {
            Some(0)
        } else if base_l.starts_with(&q) {
            Some(10 + base_l.len().saturating_sub(q.len()) as i64)
        } else if base_l.contains(&q) {
            Some(40 + base_l.find(&q).unwrap_or(0) as i64)
        } else if path_l.contains(&q) {
            Some(80 + path_l.find(&q).unwrap_or(0) as i64)
        } else {
            // 简单子序列匹配
            let mut qi = q.chars();
            let mut cur = qi.next()?;
            let mut gaps = 0i64;
            for ch in path_l.chars() {
                if ch == cur {
                    match qi.next() {
                        Some(n) => cur = n,
                        None => return Some(160 + gaps),
                    }
                } else {
                    gaps += 1;
                }
            }
            None
        }
    };

    for f in files {
        let (basename, parent_dir) = split_completion_display_path(f);
        if let Some(sc) = score_path(f, &basename) {
            let is_recent = recent_set.contains(f.as_str());
            scored.push((
                is_recent,
                sc,
                FileCompletionEntry {
                    rel_path: f.clone(),
                    basename,
                    parent_dir,
                    is_dir: false,
                    is_recent,
                },
            ));
        }
    }

    for d in dir_set {
        let (basename, parent_dir) = split_completion_display_path(&d);
        if let Some(sc) = score_path(&d, &basename) {
            // 目录在无查询时仅靠后出现；带查询匹配到目录名时正常参与排序
            let penalty = if q.is_empty() { 25 } else { 5 };
            scored.push((
                false,
                sc + penalty,
                FileCompletionEntry {
                    rel_path: d,
                    basename,
                    parent_dir,
                    is_dir: true,
                    is_recent: false,
                },
            ));
        }
    }

    // Recent 排前，其次按匹配分升序，再按路径字典序稳定排
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.rel_path.cmp(&b.2.rel_path))
    });

    scored.into_iter().take(limit).map(|(_, _, e)| e).collect()
}

// ─── 5. D7 上下文窗口推断与紧凑 token 格式化 ─────────────────────────

/// 当底层协议暂未显式上报 `contextWindow` 时，按模型名称给出合理的默认上下文上限（tokens）。
/// 协议上报的数值永远优先。
pub fn infer_model_context_window(model: Option<&str>) -> Option<u64> {
    let raw = model?.trim().to_ascii_lowercase();
    if raw.is_empty() {
        return None;
    }
    if raw.contains("[1m]") || raw.contains("1m") {
        return Some(1_000_000);
    }
    if raw.contains("gemini") {
        return Some(1_000_000);
    }
    if raw.contains("claude")
        || raw.contains("opus")
        || raw.contains("sonnet")
        || raw.contains("haiku")
    {
        return Some(200_000);
    }
    if raw.contains("gpt-5") || raw.contains("codex") {
        return Some(272_000);
    }
    if raw.contains("o3") || raw.contains("o4") || raw.contains("o1") || raw.contains("gpt-4.1") {
        return Some(200_000);
    }
    if raw.contains("gpt-4") {
        return Some(128_000);
    }
    None
}

/// 紧凑格式化 token 数（如 `850` / `42.5k` / `1.0M`），用于上下文环详情卡。
pub fn format_compact_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 10_000 {
        format!("{:.0}k", tokens as f64 / 1_000.0)
    } else if tokens >= 1_000 {
        format!("{:.1}k", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

/// 「Add to chat」要接到草稿末尾的那段文字（orca `appendQuoteToDraft`）：选区**整段**按 `> 行` 引用，
/// 空行写成 `>`；与已有内容之间空一行；末尾 `\n\n` 方便接着写。选区全是空白时返回空串。
pub fn quote_block_for_composer(current: &str, snippet: &str) -> String {
    let body = snippet.trim_matches(|c: char| c == '\n' || c == '\r');
    if body.trim().is_empty() {
        return String::new();
    }
    let quoted = body
        .lines()
        .map(|l| {
            let l = l.trim_end();
            if l.is_empty() {
                ">".to_string()
            } else {
                format!("> {l}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let sep = if current.trim().is_empty() || current.ends_with("\n\n") {
        ""
    } else if current.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    format!("{sep}{quoted}\n\n")
}

/// 把一段草稿（文本 + 行内 token）接到另一段后面：两段都非空时用一个空行隔开，后一段的 token
/// 字节区间整体平移。排队消息的编辑没能写回时，用它把编辑内容并回输入框而不丢用户原草稿。
pub fn append_draft_text(
    base_text: &str,
    base_tokens: &[DraftInlineToken],
    extra_text: &str,
    extra_tokens: &[DraftInlineToken],
) -> (String, Vec<DraftInlineToken>) {
    if extra_text.trim().is_empty() {
        return (base_text.to_string(), base_tokens.to_vec());
    }
    if base_text.trim().is_empty() {
        return (extra_text.to_string(), extra_tokens.to_vec());
    }
    let mut text = base_text.trim_end().to_string();
    text.push_str("\n\n");
    let offset = text.len();
    text.push_str(extra_text);
    let mut tokens: Vec<DraftInlineToken> = base_tokens
        .iter()
        .filter(|t| t.end <= offset - 2)
        .cloned()
        .collect();
    tokens.extend(extra_tokens.iter().map(|t| DraftInlineToken {
        start: t.start + offset,
        end: t.end + offset,
        ..t.clone()
    }));
    (text, tokens)
}

/// Effort 滑块的键盘步进，对齐 orca `NativeChatEffortSlider.tsx` 的 `KEY_STEPS` 与 Home / End：
/// →↑PageUp 进一档、←↓PageDown 退一档（两端夹住），Home / End 到首 / 末档。
///
/// `key` 是 gpui 的按键名（`right` / `pageup` …）；`current` 为 `None` 表示当前值不是任何一档
/// （未知或在别处改过），此时步进从「第 -1 档」算起、夹到首档（同 orca 的 `restIndex = -1`）。
/// 返回要切到的档位；不认识的键、没有档位，或目标就是当前档时返回 `None`。
pub fn effort_slider_key_target(key: &str, current: Option<usize>, count: usize) -> Option<usize> {
    if count == 0 {
        return None;
    }
    let max = (count - 1) as i64;
    let rest = current.map_or(-1, |c| c.min(count - 1) as i64);
    let step = match key {
        "right" | "up" | "pageup" => Some(1),
        "left" | "down" | "pagedown" => Some(-1),
        _ => None,
    };
    let next: i64 = match (step, key) {
        (Some(s), _) => (rest + s).clamp(0, max),
        (None, "home") => 0,
        (None, "end") => max,
        _ => return None,
    };
    let next = next as usize;
    (current != Some(next)).then_some(next)
}

/// 粘贴落盘文件（剪贴板截图、转码后的图片、长粘贴文本）的保留目录名，放在数据目录下。
/// 对齐 orca 的 `NATIVE_CHAT_PASTE_FOLDER`（`userData/native-chat-pastes`）：不过期、不自动清理
/// —— 已发出的消息与存下的草稿都可能还引用着它们（orca `native-chat-paste-files.ts` 文件头）。
pub const AGENT_PASTE_FOLDER: &str = "agent-session-pastes";

/// 粘贴落盘文件的文件名前缀（orca 是 `orca-paste-`）。
pub const AGENT_PASTE_FILE_PREFIX: &str = "mt-paste-";

/// 这个图片附件是不是「粘贴来的」，而不是用户磁盘上的某个原文件。丢了的粘贴图没法「重新附加」，
/// 只给移除（orca `isNativeChatPastedImagePath` + `NativeChatUnavailableImageChip`）。
///
/// 认两种：保留目录里的 `mt-paste-*`，以及旧版落在系统临时目录 `mini-term-clipboard/clip-*`
/// 的截图（被 24h 清理掉的正是这一批，旧目录不迁移）。
pub fn is_pasted_image_path(path: &str) -> bool {
    let p = Path::new(path);
    let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let name = name.to_ascii_lowercase();
    if name.starts_with(AGENT_PASTE_FILE_PREFIX) {
        return true;
    }
    let parent = p
        .parent()
        .and_then(|d| d.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("");
    parent.eq_ignore_ascii_case("mini-term-clipboard") && name.starts_with("clip-")
}

/// 草稿里文件已经不在的图片附件有几张。非零时挡住发送（orca `nativeChatImagesHoldSend` /
/// `nativeChatAttachImagesAgainReason`：1 张与多张各一句提示）。`exists` 由调用方注入，单测不碰磁盘。
pub fn count_missing_images(
    attachments: &[MessageAttachment],
    exists: impl Fn(&str) -> bool,
) -> usize {
    attachments
        .iter()
        .filter(|a| matches!(a, MessageAttachment::LocalImage { path, .. } if !exists(path)))
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_session::model::TurnStatus;

    #[test]
    fn append_draft_text_keeps_both_drafts_and_shifts_tokens() {
        let tok = |start: usize, end: usize, id: &str| DraftInlineToken {
            start,
            end,
            id: id.into(),
            text: String::new(),
            label: String::new(),
        };
        // 原草稿「看 @a.rs  」（尾部空白被收掉），编辑内容「改 @b.rs」
        let base = "看 @a.rs  ";
        let extra = "改 @b.rs";
        let (text, tokens) = append_draft_text(base, &[tok(4, 9, "a")], extra, &[tok(4, 9, "b")]);
        assert_eq!(text, "看 @a.rs\n\n改 @b.rs");
        assert_eq!(tokens.len(), 2);
        assert_eq!(&text[tokens[0].start..tokens[0].end], "@a.rs");
        assert_eq!(&text[tokens[1].start..tokens[1].end], "@b.rs");
        assert_eq!(tokens[1].id, "b");

        // 任一边为空时原样返回另一边
        assert_eq!(append_draft_text("", &[], extra, &[]).0, extra);
        assert_eq!(append_draft_text(base, &[], "  ", &[]).0, base);
    }

    #[test]
    fn effort_slider_keys_follow_orca_steps() {
        // 进退一档，两端夹住
        assert_eq!(effort_slider_key_target("right", Some(1), 4), Some(2));
        assert_eq!(effort_slider_key_target("up", Some(1), 4), Some(2));
        assert_eq!(effort_slider_key_target("pageup", Some(1), 4), Some(2));
        assert_eq!(effort_slider_key_target("left", Some(1), 4), Some(0));
        assert_eq!(effort_slider_key_target("down", Some(1), 4), Some(0));
        assert_eq!(effort_slider_key_target("pagedown", Some(1), 4), Some(0));
        assert_eq!(effort_slider_key_target("right", Some(3), 4), None);
        assert_eq!(effort_slider_key_target("left", Some(0), 4), None);
        // Home / End
        assert_eq!(effort_slider_key_target("home", Some(2), 4), Some(0));
        assert_eq!(effort_slider_key_target("end", Some(0), 4), Some(3));
        assert_eq!(effort_slider_key_target("end", Some(3), 4), None);
        // 当前值不是任何一档：步进都落到首档
        assert_eq!(effort_slider_key_target("right", None, 4), Some(0));
        assert_eq!(effort_slider_key_target("left", None, 4), Some(0));
        assert_eq!(effort_slider_key_target("end", None, 4), Some(3));
        // 不认识的键、没有档位
        assert_eq!(effort_slider_key_target("tab", Some(1), 4), None);
        assert_eq!(effort_slider_key_target("right", None, 0), None);
    }

    #[test]
    fn pasted_image_paths_are_told_apart_from_user_files() {
        assert!(is_pasted_image_path(
            "/data/agent-session-pastes/mt-paste-1700000000000-42-1.png"
        ));
        assert!(is_pasted_image_path("/x/MT-PASTE-1.PNG"));
        // 旧版落在系统临时目录的剪贴板截图
        assert!(is_pasted_image_path(
            "/tmp/mini-term-clipboard/clip-1700000000000.png"
        ));
        // 用户磁盘上的原文件：能重新附加
        assert!(!is_pasted_image_path("/home/u/Pictures/clip-art.png"));
        assert!(!is_pasted_image_path("/home/u/shot.png"));
        assert!(!is_pasted_image_path(""));
    }

    #[test]
    fn missing_images_are_counted_for_the_send_block() {
        let img = |p: &str| MessageAttachment::LocalImage {
            path: p.into(),
            name: String::new(),
        };
        let atts = vec![
            img("/ok.png"),
            img("/gone-1.png"),
            MessageAttachment::FileMention {
                display: "a.rs".into(),
                path: "/gone-file.rs".into(),
            },
            img("/gone-2.png"),
        ];
        let exists = |p: &str| p == "/ok.png";
        assert_eq!(count_missing_images(&atts, exists), 2);
        assert_eq!(count_missing_images(&atts[..1], exists), 0);
        assert_eq!(count_missing_images(&[], exists), 0);
    }

    #[test]
    fn 发送语义覆盖空闲与运行态和配置互换() {
        // Shift+Enter 永远换行
        assert_eq!(
            resolve_composer_enter_action(false, true, true, false, true, true, false),
            Some(ComposerSendAction::InsertNewline)
        );
        assert_eq!(
            resolve_composer_enter_action(true, true, true, false, true, true, false),
            Some(ComposerSendAction::InsertNewline)
        );
        // 空闲态 Enter 发送，空输入不触发
        assert_eq!(
            resolve_composer_enter_action(false, true, true, false, true, false, false),
            Some(ComposerSendAction::SendNow)
        );
        assert_eq!(
            resolve_composer_enter_action(false, true, false, false, true, false, false),
            None
        );
        // 运行中默认（enter_to_queue = true）：Enter 排队，Ctrl+Enter 插话
        assert_eq!(
            resolve_composer_enter_action(true, true, true, false, true, false, false),
            Some(ComposerSendAction::Queue)
        );
        assert_eq!(
            resolve_composer_enter_action(true, true, true, false, true, false, true),
            Some(ComposerSendAction::Steer)
        );
        // 不支持 steer 的驱动退回排队
        assert_eq!(
            resolve_composer_enter_action(true, false, true, false, true, false, true),
            Some(ComposerSendAction::Queue)
        );
        // 配置互换（enter_to_queue = false）：Enter 插话，Ctrl+Enter 排队
        assert_eq!(
            resolve_composer_enter_action(true, true, true, false, false, false, false),
            Some(ComposerSendAction::Steer)
        );
        assert_eq!(
            resolve_composer_enter_action(true, true, true, false, false, false, true),
            Some(ComposerSendAction::Queue)
        );
        // Ctrl+Shift+Enter 把队首插话发出
        assert_eq!(
            resolve_composer_enter_action(true, true, false, true, true, true, true),
            Some(ComposerSendAction::SteerQueuedHead)
        );
        assert_eq!(
            resolve_composer_enter_action(true, true, false, false, true, true, true),
            None
        );
    }

    #[test]
    fn 历史取回连续去重并支持上下回溯与退出() {
        let mk_turn = |seq, text: &str| AgentTurn {
            id: format!("t{seq}"),
            seq,
            status: TurnStatus::Completed,
            started_at_ms: seq as i64 * 1000,
            completed_at_ms: Some(seq as i64 * 1000 + 500),
            items: vec![TimelineItem::UserMessage {
                id: format!("u{seq}"),
                text: text.to_string(),
                attachments: vec![],
                reply_to: None,
            }],
            turn_diff: None,
            cost_usd: None,
            cli_anchor: None,
        };
        let turns = vec![
            mk_turn(1, "first"),
            mk_turn(2, "second"),
            mk_turn(3, "second"),
            mk_turn(4, "third"),
        ];
        assert_eq!(
            extract_user_message_history(&turns),
            vec!["third", "second", "first"]
        );

        let mut cursor = ComposerHistoryCursor::default();
        // 非空文本不进入历史模式
        assert_eq!(cursor.navigate_up(&turns, "draft", true), None);
        // 空输入 + 首行 → 取最近一条
        assert_eq!(
            cursor.navigate_up(&turns, "", true).as_deref(),
            Some("third")
        );
        assert_eq!(
            cursor.navigate_up(&turns, "third", true).as_deref(),
            Some("second")
        );
        // 光标不在首行 / 末行：按键交还给光标移动，不换条目
        assert_eq!(cursor.navigate_up(&turns, "second", false), None);
        assert_eq!(cursor.navigate_down(&turns, false), None);
        assert_eq!(
            cursor.navigate_up(&turns, "second", true).as_deref(),
            Some("first")
        );
        // 到最旧一条后交还按键
        assert_eq!(cursor.navigate_up(&turns, "first", true), None);
        assert!(cursor.is_active());
        assert_eq!(
            cursor.navigate_down(&turns, true).as_deref(),
            Some("second")
        );
        assert_eq!(cursor.navigate_down(&turns, true).as_deref(), Some("third"));
        assert_eq!(cursor.navigate_down(&turns, true).as_deref(), Some(""));
        assert!(!cursor.is_active());
    }

    #[test]
    fn history_strips_image_placeholders() {
        assert_eq!(
            strip_image_placeholders("看 [Image #1] 和 [Image #12]"),
            "看  和 "
        );
        assert_eq!(
            strip_image_placeholders("[Image #x] [Image #"),
            "[Image #x] [Image #"
        );
    }

    #[test]
    fn inline_token编解码与提交序列化正确展开文件技能与长粘贴() {
        let dir = std::env::temp_dir().join(format!("mini-term-pill-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let pasted_file = dir.join("pasted.txt");
        std::fs::write(&pasted_file, "line1\nline2").unwrap();

        let f_id = encode_pill_token_id(&InlinePillKind::File {
            rel_path: "src/main.rs".into(),
        });
        let s_id = encode_pill_token_id(&InlinePillKind::Skill {
            name: "review".into(),
        });
        let p_id = encode_pill_token_id(&InlinePillKind::PastedText {
            path: pasted_file.to_string_lossy().into_owned(),
            byte_len: 11,
            line_count: 2,
        });
        assert_eq!(
            decode_pill_token_id(&f_id),
            Some(InlinePillKind::File {
                rel_path: "src/main.rs".into()
            })
        );
        assert_eq!(
            decode_pill_token_id(&s_id),
            Some(InlinePillKind::Skill {
                name: "review".into()
            })
        );

        let raw = "看 @src/main.rs 用 $review 附 [Pasted text]";
        let f_start = raw.find("@src/main.rs").unwrap();
        let s_start = raw.find("$review").unwrap();
        let p_start = raw.find("[Pasted text]").unwrap();
        let tokens = vec![
            DraftInlineToken {
                start: f_start,
                end: f_start + "@src/main.rs".len(),
                id: f_id,
                text: "@src/main.rs".into(),
                label: "@src/main.rs".into(),
            },
            DraftInlineToken {
                start: s_start,
                end: s_start + "$review".len(),
                id: s_id,
                text: "$review".into(),
                label: "$review".into(),
            },
            DraftInlineToken {
                start: p_start,
                end: p_start + "[Pasted text]".len(),
                id: p_id,
                text: "[Pasted text]".into(),
                label: "Pasted text".into(),
            },
        ];

        let (text, atts) = serialize_composer_submission(raw, &tokens, &[], &dir);
        assert!(text.contains("@src/main.rs"));
        assert!(text.contains("$review"));
        // 长粘贴只给路径、正文不展开（orca R2#3）
        let pasted_path = pasted_file.to_string_lossy().into_owned();
        assert!(!text.contains("line1\nline2"));
        assert!(text.contains(&format!("@{pasted_path}")));
        assert_eq!(atts.len(), 2);
        assert!(matches!(
            &atts[0],
            MessageAttachment::FileMention { display, .. } if display == "src/main.rs"
        ));
        assert!(matches!(
            &atts[1],
            MessageAttachment::FileMention { path, .. } if path == &pasted_path
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 文件补全结合最近使用与目录项并拆分文件名与路径() {
        let files = vec![
            "crates/mt-app/src/main.rs".to_string(),
            "crates/mt-app/src/agent_session/composer.rs".to_string(),
            "README.md".to_string(),
        ];
        let recent = vec!["crates/mt-app/src/agent_session/composer.rs".to_string()];
        let ranked = rank_file_completions(&files, &recent, "", 20);
        assert_eq!(
            ranked[0].rel_path,
            "crates/mt-app/src/agent_session/composer.rs"
        );
        assert!(ranked[0].is_recent);
        assert_eq!(ranked[0].basename, "composer.rs");
        assert_eq!(ranked[0].parent_dir, "crates/mt-app/src/agent_session");
        assert!(
            ranked
                .iter()
                .any(|e| e.is_dir && e.rel_path == "crates/mt-app/")
        );
    }

    #[test]
    fn add_to_chat_quotes_the_whole_selection() {
        let sel = "第一行\n\n第三行\n第四行\n五\n六\n七";
        let block = quote_block_for_composer("", sel);
        assert_eq!(
            block,
            "> 第一行\n>\n> 第三行\n> 第四行\n> 五\n> 六\n> 七\n\n"
        );
        assert_eq!(quote_block_for_composer("已有", "x"), "\n\n> x\n\n");
        assert_eq!(quote_block_for_composer("已有\n", "x"), "\n> x\n\n");
        assert_eq!(quote_block_for_composer("已有\n\n", "x"), "> x\n\n");
        assert_eq!(quote_block_for_composer("已有", " \n "), "");
    }
}
