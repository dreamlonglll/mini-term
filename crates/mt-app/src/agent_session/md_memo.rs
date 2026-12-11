//! 行投影里 Markdown 文本变换的备忘：清洗（`escape_single_tildes` → `sanitize_session_markdown`）
//! 与路径链接（`linkify_verified_file_paths`）。
//!
//! 行投影在流式输出时每 33ms 跑一遍、回合运行中每秒还跑一遍，每次都把载入的整段会话重投一遍。
//! 清洗是一次完整的 GFM 解析（`markdown::to_mdast`，最多 4 轮），旧回合的正文每次都一模一样，
//! 重解析纯属浪费：100 条约 1.3KB 的回复，一次全量投影光解析就要 ~28ms（release 实测），流式时
//! 吃掉主线程大半个核，会话越长越卡。两个变换都是输入的纯函数，按原文记住结果即可。
//!
//! - 线程内一份（投影只在主线程跑；单测各线程各一份）。键是「变换 + 原文」的 64 位哈希，命中后
//!   再逐字节比对原文：哈希撞了只当未命中重算，结果永远与直接调用一致；
//! - 两代淘汰：查到当代直接用，查到上一代提回当代，都没有就算一次放进当代；当代累计超过
//!   [`GENERATION_BYTES`] 整代降为上一代（原上一代丢弃）。常用的条目下一次投影就被提回来，
//!   改写 / 删掉的旧文本两代后自然淘汰 —— 内存有上界，不用逐条记时间；
//! - 只记定稿的文本（调用方传 `stable`）：流式中的那条每 33ms 都不一样，记了也是一次性垃圾；
//! - 路径链接的结果还取决于「已核实存在的路径表」：键里带这张表的指纹（[`PathLinks`]，每次投影
//!   算一次），表一变旧结果自然对不上号。

use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use gpui::SharedString;
use mt_app_core::agent_session::{escape_single_tildes, linkify_verified_file_paths};

use crate::file_viewer::sanitize_session_markdown;

/// 当代累计到这么多字节（原文 + 结果）就整代降级。热数据是「载入的会话里定稿的正文」，
/// 几百 KB 量级；这个上限只是给改写 / 关掉的会话留下的旧条目封顶。
const GENERATION_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Op {
    Sanitize,
    /// 路径链接，带路径表指纹。
    Linkify(u64),
}

struct Entry {
    op: Op,
    source: Box<str>,
    out: SharedString,
}

impl Entry {
    fn bytes(&self) -> usize {
        self.source.len() + self.out.len()
    }
}

struct Memo {
    current: HashMap<u64, Entry>,
    previous: HashMap<u64, Entry>,
    current_bytes: usize,
    generation_bytes: usize,
    /// 实际算了几次（测试看命中用）。
    #[cfg(test)]
    computed: usize,
}

impl Memo {
    fn new(generation_bytes: usize) -> Self {
        Self {
            current: HashMap::new(),
            previous: HashMap::new(),
            current_bytes: 0,
            generation_bytes,
            #[cfg(test)]
            computed: 0,
        }
    }

    fn lookup(&mut self, key: u64, op: Op, source: &str) -> Option<SharedString> {
        if let Some(entry) = self.current.get(&key)
            && entry.op == op
            && &*entry.source == source
        {
            return Some(entry.out.clone());
        }
        // 上一代里有：提回当代（撞了哈希的那条顺手丢掉，它本来就要被淘汰）
        let entry = self.previous.remove(&key)?;
        if entry.op != op || &*entry.source != source {
            return None;
        }
        let out = entry.out.clone();
        self.insert(key, entry);
        Some(out)
    }

    fn insert(&mut self, key: u64, entry: Entry) {
        let bytes = entry.bytes();
        if self.current_bytes + bytes > self.generation_bytes && !self.current.is_empty() {
            self.previous = std::mem::take(&mut self.current);
            self.current_bytes = 0;
        }
        self.current_bytes += bytes;
        if let Some(old) = self.current.insert(key, entry) {
            self.current_bytes -= old.bytes();
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.current.len() + self.previous.len()
    }
}

thread_local! {
    static MEMO: RefCell<Memo> = RefCell::new(Memo::new(GENERATION_BYTES));
}

fn memo_key(op: Op, source: &str) -> u64 {
    let mut h = DefaultHasher::new();
    op.hash(&mut h);
    source.hash(&mut h);
    h.finish()
}

/// 查不到就算一次记下。`compute` 在借用之外跑（它不会回头查备忘，但不给重入留口子）。
fn memoized(op: Op, source: &str, compute: impl FnOnce(&str) -> String) -> SharedString {
    let key = memo_key(op, source);
    if let Some(hit) = MEMO.with(|memo| memo.borrow_mut().lookup(key, op, source)) {
        return hit;
    }
    let out = SharedString::from(compute(source));
    MEMO.with(|memo| {
        let mut memo = memo.borrow_mut();
        #[cfg(test)]
        {
            memo.computed += 1;
        }
        memo.insert(
            key,
            Entry {
                op,
                source: source.into(),
                out: out.clone(),
            },
        );
    });
    out
}

fn sanitize(source: &str) -> String {
    sanitize_session_markdown(&escape_single_tildes(source))
}

/// 会话正文的清洗（单波浪线转义 + 去掉图片 / 惰化原始 HTML，见 `sanitize_session_markdown`）。
/// `stable` = 定稿、之后不会再变的文本，才记住结果。
pub(super) fn session_markdown(source: &str, stable: bool) -> SharedString {
    if stable {
        memoized(Op::Sanitize, source, sanitize)
    } else {
        SharedString::from(sanitize(source))
    }
}

/// 一次投影用的「已核实存在的路径表」连同它的指纹（投影开头算一次，各条正文共用）。
pub(super) struct PathLinks<'a> {
    verified: &'a HashMap<String, String>,
    fingerprint: u64,
}

impl<'a> PathLinks<'a> {
    pub fn new(verified: &'a HashMap<String, String>) -> Self {
        Self {
            verified,
            fingerprint: map_fingerprint(verified),
        }
    }

    /// 把定稿正文里已核实的路径改写成链接（结果按原文 + 路径表记住）。表是空的返回 `None`：
    /// 什么都不会改，调用方直接用原文，省一次复制。
    pub fn linkify(&self, text: &str) -> Option<SharedString> {
        if self.verified.is_empty() {
            return None;
        }
        Some(memoized(Op::Linkify(self.fingerprint), text, |text| {
            linkify_verified_file_paths(text, self.verified)
        }))
    }
}

/// 路径表的指纹：每一对 `(候选, 绝对路径)` 哈希后求和（与遍历顺序无关），再混进条数。
fn map_fingerprint(map: &HashMap<String, String>) -> u64 {
    map.iter().fold(map.len() as u64, |acc, pair| {
        let mut h = DefaultHasher::new();
        pair.hash(&mut h);
        acc.wrapping_add(h.finish())
    })
}

/// 本线程实际算过几次（测试看命中用）。
#[cfg(test)]
pub(super) fn computed_count() -> usize {
    MEMO.with(|memo| memo.borrow().computed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(op: Op, source: &str, out: &str) -> Entry {
        Entry {
            op,
            source: source.into(),
            out: SharedString::from(out.to_string()),
        }
    }

    #[test]
    fn 结果与直接调用一致() {
        let samples = [
            "plain **bold** ~tilde~ text",
            "图片 ![alt](https://example.com/a.png) 与 <kbd>Ctrl</kbd>",
            "```rust\nlet a = 1;\n```\n\n- a\n- b",
            "",
        ];
        for s in samples {
            assert_eq!(session_markdown(s, true).as_ref(), sanitize(s));
            // 第二次走备忘，结果不变
            assert_eq!(session_markdown(s, true).as_ref(), sanitize(s));
            assert_eq!(session_markdown(s, false).as_ref(), sanitize(s));
        }
    }

    #[test]
    fn 定稿文本只算一次_流式文本不进备忘() {
        let text = "定稿只算一次：**a** b c";
        let before = computed_count();
        let first = session_markdown(text, true);
        let second = session_markdown(text, true);
        assert_eq!(first, second);
        assert_eq!(computed_count() - before, 1);

        let streaming = "还在长的正文 **x";
        let before = computed_count();
        let _ = session_markdown(streaming, false);
        let _ = session_markdown(streaming, false);
        assert_eq!(computed_count(), before, "流式文本不该进备忘");
    }

    #[test]
    fn 路径链接认路径表() {
        let text = "改了 src/lib.rs 与 README.md";
        let empty = HashMap::new();
        assert!(PathLinks::new(&empty).linkify(text).is_none());

        let mut one = HashMap::new();
        one.insert("src/lib.rs".to_string(), "D:/p/src/lib.rs".to_string());
        let linked = PathLinks::new(&one).linkify(text).unwrap();
        assert_eq!(linked.as_ref(), linkify_verified_file_paths(text, &one));
        assert_ne!(linked.as_ref(), text, "核实过的路径要变成链接");

        // 表变了（多核实了一条）：不能拿旧结果
        let mut two = one.clone();
        two.insert("README.md".to_string(), "D:/p/README.md".to_string());
        let linked_two = PathLinks::new(&two).linkify(text).unwrap();
        assert_eq!(linked_two.as_ref(), linkify_verified_file_paths(text, &two));
        assert_ne!(linked, linked_two);
    }

    #[test]
    fn 路径表指纹与插入顺序无关() {
        let mut a = HashMap::new();
        let mut b = HashMap::new();
        for i in 0..20 {
            a.insert(format!("k{i}"), format!("v{i}"));
        }
        for i in (0..20).rev() {
            b.insert(format!("k{i}"), format!("v{i}"));
        }
        assert_eq!(map_fingerprint(&a), map_fingerprint(&b));
        b.insert("k0".to_string(), "changed".to_string());
        assert_ne!(map_fingerprint(&a), map_fingerprint(&b));
    }

    #[test]
    fn 哈希撞了当未命中() {
        let mut memo = Memo::new(1024);
        memo.insert(7, entry(Op::Sanitize, "aaa", "AAA"));
        assert_eq!(memo.lookup(7, Op::Sanitize, "aaa").as_deref(), Some("AAA"));
        assert!(
            memo.lookup(7, Op::Sanitize, "bbb").is_none(),
            "原文不同不能命中"
        );
        assert!(
            memo.lookup(7, Op::Linkify(1), "aaa").is_none(),
            "变换不同不能命中"
        );
    }

    #[test]
    fn 两代淘汰_常用条目留下_旧条目两代后丢掉() {
        // 每条 2 + 2 = 4 字节，一代最多 8 字节 = 两条
        let mut memo = Memo::new(8);
        memo.insert(1, entry(Op::Sanitize, "h1", "H1"));
        memo.insert(2, entry(Op::Sanitize, "s2", "S2"));
        // 第三条放不下：当代整代降级
        memo.insert(3, entry(Op::Sanitize, "x3", "X3"));
        assert_eq!(memo.len(), 3);
        // 常用的 h1 被查到：提回当代
        assert!(memo.lookup(1, Op::Sanitize, "h1").is_some());
        // 再放一条：当代（x3、h1）满了降级，原上一代里没被查过的 s2 丢掉
        memo.insert(4, entry(Op::Sanitize, "y4", "Y4"));
        assert!(
            memo.lookup(2, Op::Sanitize, "s2").is_none(),
            "两代没用过的该淘汰"
        );
        assert!(memo.lookup(1, Op::Sanitize, "h1").is_some(), "常用的留着");
        assert!(memo.len() <= 4);
    }
}
