//! 输入卡上方的提示条（orca `NativeChatComposerNotices` / `native-chat-composer-notice.ts`）与
//! 粘贴文本的隐藏字符清理（orca `SH/text/prompt-hidden-characters.ts`）。
//!
//! 提示条是一组行：错误排最前，同一类只留最新一条；用户点 × 关闭，「隐藏字符」一类另在草稿
//! 清空时自动消失。

/// 提示条的类型（决定图标、排序与何时自动消失）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ComposerNoticeKind {
    /// 粘贴失败（剪贴板图片读不出、写文件失败等）。
    PasteFailed,
    /// 附件相关（超限、读不到等）。
    Attachment,
    /// 粘贴的文本里去掉了隐藏字符。
    HiddenCharacters,
    /// 宿主命令 / 发送被拒（如 `/model` 找不到模型）。
    CommandError,
}

impl ComposerNoticeKind {
    /// 错误类排在最前、边框用 destructive 色。
    pub const fn is_error(self) -> bool {
        matches!(self, Self::PasteFailed | Self::CommandError)
    }

    /// 草稿清空时一起消失的类型（orca：隐藏字符提示「直到用户关闭或草稿清空」）。
    pub const fn clears_with_draft(self) -> bool {
        matches!(self, Self::HiddenCharacters)
    }
}

/// 一条提示。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposerNotice {
    pub id: u64,
    pub kind: ComposerNoticeKind,
    pub text: String,
    /// 外部错误原文（放进可复制的 mono 块）。
    pub detail: Option<String>,
}

/// 提示条状态。
#[derive(Clone, Debug, Default)]
pub struct ComposerNotices {
    items: Vec<ComposerNotice>,
    next_id: u64,
}

impl ComposerNotices {
    /// 推一条提示：同类旧提示被替换；返回新提示的 id。
    pub fn push(&mut self, kind: ComposerNoticeKind, text: String, detail: Option<String>) -> u64 {
        self.items.retain(|n| n.kind != kind);
        self.next_id += 1;
        let id = self.next_id;
        self.items.push(ComposerNotice {
            id,
            kind,
            text,
            detail,
        });
        id
    }

    /// 关掉一条；返回是否真的关掉了。
    pub fn dismiss(&mut self, id: u64) -> bool {
        let before = self.items.len();
        self.items.retain(|n| n.id != id);
        before != self.items.len()
    }

    /// 去掉某一类提示；返回是否有变化。发送 / 宿主命令成功时清 [`ComposerNoticeKind::CommandError`]：
    /// orca 每次发送或宿主命令有了结果都 `onError(error)`，成功时 `error` 为 null，旧错误随之消失
    /// （`NC/composer/submit/use-native-chat-structured-composer-send.ts` 的 `.then`）。
    pub fn clear_kind(&mut self, kind: ComposerNoticeKind) -> bool {
        let before = self.items.len();
        self.items.retain(|n| n.kind != kind);
        before != self.items.len()
    }

    /// 草稿清空（发送或用户删光）时去掉跟着草稿走的提示；返回是否有变化。
    pub fn on_draft_cleared(&mut self) -> bool {
        let before = self.items.len();
        self.items.retain(|n| !n.kind.clears_with_draft());
        before != self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// 显示顺序：错误在前，同档按出现先后。
    pub fn ordered(&self) -> Vec<&ComposerNotice> {
        let mut out: Vec<&ComposerNotice> = self.items.iter().collect();
        out.sort_by_key(|n| (!n.kind.is_error(), n.id));
        out
    }
}

// ─── 附件数量与大小（orca R2#27） ─────────────────────────────────

/// 一次最多附多少个文件（「Attach 256 or fewer files at a time.」）。
pub const MAX_ATTACHMENTS_PER_INTAKE: usize = 256;
/// 单个附件上限 50MB。
pub const MAX_ATTACHMENT_BYTES: u64 = 50 * 1024 * 1024;

/// 一个待附加的文件：`size == None` 表示读不到（不存在 / 没权限）。目录不看大小。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IntakeCandidate {
    pub name: String,
    pub size: Option<u64>,
    pub is_dir: bool,
}

/// 附加计划：收下哪些（下标）、以及要在提示条里说的问题。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IntakePlan {
    pub accepted: Vec<usize>,
    /// 超过一次上限：整批都不收。
    pub too_many: bool,
    pub unreadable: usize,
    pub too_large: Vec<String>,
}

/// 按数量 / 可读性 / 大小筛一批拖入、粘贴或选取的文件。
pub fn plan_attachment_intake(candidates: &[IntakeCandidate]) -> IntakePlan {
    if candidates.len() > MAX_ATTACHMENTS_PER_INTAKE {
        return IntakePlan {
            too_many: true,
            ..IntakePlan::default()
        };
    }
    let mut plan = IntakePlan::default();
    for (i, c) in candidates.iter().enumerate() {
        match c.size {
            None => plan.unreadable += 1,
            Some(size) if !c.is_dir && size > MAX_ATTACHMENT_BYTES => {
                plan.too_large.push(c.name.clone());
            }
            Some(_) => plan.accepted.push(i),
        }
    }
    plan
}

// ─── 隐藏字符 ───────────────────────────────────────────────────

/// 被去掉的隐藏字符种类。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HiddenCharKind {
    /// 零宽字符（ZWSP / ZWNJ / 非表情里的 ZWJ / WJ / BOM / 不可见运算符等）。
    ZeroWidth,
    /// 双向文字控制符（LRM / RLM / ALM / LRE…PDF / LRI…PDI）。
    Bidi,
    /// Unicode Tag 字符（U+E0000–E007F，可藏一整段 ASCII 指令）。
    Tag,
}

/// 清理结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HiddenCharsStripped {
    pub text: String,
    pub removed: usize,
    /// 去掉了哪些种类（有序、去重）。
    pub kinds: Vec<HiddenCharKind>,
}

fn is_emoji_like(ch: char) -> bool {
    let c = ch as u32;
    (0x1F000..=0x1FAFF).contains(&c)
        || (0x2600..=0x27BF).contains(&c)
        || (0x2300..=0x23FF).contains(&c)
        || (0x2B00..=0x2BFF).contains(&c)
        || c == 0xFE0F
        || (0x1F3FB..=0x1F3FF).contains(&c)
}

fn classify_hidden(ch: char) -> Option<HiddenCharKind> {
    match ch as u32 {
        0x200B | 0x200C | 0x200D | 0x2060 | 0x2061..=0x2064 | 0xFEFF | 0x180E | 0x00AD => {
            Some(HiddenCharKind::ZeroWidth)
        }
        0x200E | 0x200F | 0x061C | 0x202A..=0x202E | 0x2066..=0x2069 => Some(HiddenCharKind::Bidi),
        0xE0000..=0xE007F => Some(HiddenCharKind::Tag),
        _ => None,
    }
}

/// 去掉文本里看不见、却可能夹带指令的字符。表情序列要用的字符保留：两个表情之间的 ZWJ
/// （👨‍👩‍👧）、旗帜 🏴 后面的 Tag 序列（苏格兰旗等）。
pub fn strip_hidden_characters(text: &str) -> HiddenCharsStripped {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut removed = 0usize;
    let mut kinds: Vec<HiddenCharKind> = Vec::new();
    // 在 🏴 之后的 Tag 序列里（直到 U+E007F 收尾）
    let mut in_flag_tags = false;
    for (i, &ch) in chars.iter().enumerate() {
        let kind = classify_hidden(ch);
        let keep = match kind {
            None => {
                in_flag_tags = false;
                true
            }
            Some(HiddenCharKind::ZeroWidth) if ch == '\u{200D}' => {
                let prev = i.checked_sub(1).map(|p| chars[p]);
                let next = chars.get(i + 1).copied();
                prev.is_some_and(is_emoji_like) && next.is_some_and(is_emoji_like)
            }
            Some(HiddenCharKind::Tag) => {
                let prev = i.checked_sub(1).map(|p| chars[p]);
                if prev == Some('\u{1F3F4}') {
                    in_flag_tags = true;
                }
                let keep = in_flag_tags;
                if ch == '\u{E007F}' {
                    in_flag_tags = false;
                }
                keep
            }
            Some(_) => false,
        };
        if keep {
            out.push(ch);
        } else if let Some(kind) = kind {
            removed += 1;
            if !kinds.contains(&kind) {
                kinds.push(kind);
            }
        }
    }
    kinds.sort();
    HiddenCharsStripped {
        text: out,
        removed,
        kinds,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_replace_same_kind_and_put_errors_first() {
        let mut n = ComposerNotices::default();
        let hidden = n.push(ComposerNoticeKind::HiddenCharacters, "h".into(), None);
        let err1 = n.push(ComposerNoticeKind::CommandError, "e1".into(), None);
        let err2 = n.push(
            ComposerNoticeKind::CommandError,
            "e2".into(),
            Some("raw".into()),
        );
        let order: Vec<&str> = n.ordered().iter().map(|x| x.text.as_str()).collect();
        assert_eq!(order, ["e2", "h"], "同类替换、错误在前");
        assert!(!n.dismiss(err1), "被替换掉的旧 id 关不掉");
        assert!(n.on_draft_cleared(), "草稿清空带走隐藏字符提示");
        assert!(!n.dismiss(hidden));
        assert!(n.dismiss(err2));
        assert!(n.is_empty());
        assert!(!n.on_draft_cleared());
    }

    #[test]
    fn clear_kind_only_drops_that_kind() {
        let mut n = ComposerNotices::default();
        n.push(ComposerNoticeKind::CommandError, "e".into(), None);
        n.push(ComposerNoticeKind::Attachment, "a".into(), None);
        assert!(n.clear_kind(ComposerNoticeKind::CommandError));
        assert!(
            !n.clear_kind(ComposerNoticeKind::CommandError),
            "再清一次没变化"
        );
        let left: Vec<&str> = n.ordered().iter().map(|x| x.text.as_str()).collect();
        assert_eq!(left, ["a"]);
    }

    #[test]
    fn attachment_intake_caps_count_size_and_readability() {
        let ok = |name: &str, size: u64| IntakeCandidate {
            name: name.into(),
            size: Some(size),
            is_dir: false,
        };
        let plan = plan_attachment_intake(&[
            ok("a.txt", 10),
            IntakeCandidate {
                name: "gone.txt".into(),
                size: None,
                is_dir: false,
            },
            ok("big.iso", MAX_ATTACHMENT_BYTES + 1),
            IntakeCandidate {
                name: "src".into(),
                size: Some(u64::MAX),
                is_dir: true,
            },
        ]);
        assert_eq!(plan.accepted, [0, 3], "目录不看大小");
        assert_eq!(plan.unreadable, 1);
        assert_eq!(plan.too_large, ["big.iso"]);
        assert!(!plan.too_many);

        let many: Vec<IntakeCandidate> = (0..=MAX_ATTACHMENTS_PER_INTAKE)
            .map(|i| ok(&format!("f{i}"), 1))
            .collect();
        let plan = plan_attachment_intake(&many);
        assert!(plan.too_many);
        assert!(plan.accepted.is_empty(), "超过上限整批不收");
    }

    #[test]
    fn strips_zero_width_bidi_and_tag_characters() {
        let s = "do\u{200B}nt\u{202E}evil\u{2066} ok\u{E0041}\u{E0042}\u{FEFF}";
        let r = strip_hidden_characters(s);
        assert_eq!(r.text, "dontevil ok");
        assert_eq!(r.removed, 6);
        assert_eq!(
            r.kinds,
            [
                HiddenCharKind::ZeroWidth,
                HiddenCharKind::Bidi,
                HiddenCharKind::Tag
            ]
        );
        // 干净文本原样
        let clean = strip_hidden_characters("普通 text\n第二行");
        assert_eq!(clean.text, "普通 text\n第二行");
        assert_eq!(clean.removed, 0);
        assert!(clean.kinds.is_empty());
    }

    #[test]
    fn keeps_emoji_sequences_intact() {
        let family = "👨\u{200D}👩\u{200D}👧";
        assert_eq!(strip_hidden_characters(family).removed, 0);
        let scotland = "\u{1F3F4}\u{E0067}\u{E0062}\u{E0073}\u{E0063}\u{E0074}\u{E007F}";
        assert_eq!(strip_hidden_characters(scotland).text, scotland);
        // 文字之间的 ZWJ 去掉；旗帜序列结束后的 Tag 仍算隐藏
        let mixed = format!("a\u{200D}b{scotland}\u{E0041}");
        let r = strip_hidden_characters(&mixed);
        assert_eq!(r.text, format!("ab{scotland}"));
        assert_eq!(r.removed, 2);
    }
}
