//! VT 边界跟踪器:判断「vte 此刻是否空闲」,顺带从镜像日志里剔除 OSC 52。
//!
//! # 为什么要自己跟
//!
//! vte 0.15 的 `Parser` 不提供「是否停在 ground」的查询,而快照只能在空闲点上取:
//! 半截的 `ESC [ 3` 后面接的 `1m` 在桌面端是 SGR 31 的尾巴,在一台从快照起步的新
//! 模拟器上却是两个可见字符。所以这里照 vte 的状态转移表(`vte-0.15.0/src/lib.rs`
//! 的 `advance_*` 系列)逐字节跟一份影子状态,只记状态、不派发动作。
//!
//! 口径与 vte 逐条对齐(改之前对照它的源码,守门用例是 `tests` 里逐字节探针对照):
//!
//! - CAN / SUB 在任何非 ground 状态回 ground;ESC 在任何状态进 escape(串状态里也是:
//!   OSC 被它收尾,DCS 被它 unhook,`ESC \` 的 `\` 是 escape 状态下的普通收尾符);
//! - OSC 只认 BEL / CAN / SUB / ESC 收尾,**C1 的 ST(0x9C)不算**;DCS 透传认 0x9C;
//!   SOS / PM / APC 只认 CAN / SUB / ESC(BEL 也收不了尾);
//! - escape 状态下的 C0 控制符照常执行、状态不变;ESC ESC 停在 escape;
//! - ground 里 vte 把 8 位字节按 UTF-8 解码,C1(0x80..=0x9F)只是执行、不开序列。
//!
//! # UTF-8 半截字符
//!
//! ground 里一批字节以不完整的 UTF-8 结尾时,vte 把这几个字节存进 `partial_utf8`,下一批
//! 开头再接上。这也是「不空闲」:快照之后补来的续字节在新模拟器上会变成 `�`。判定口径与
//! Rust 的 `str::from_utf8` 相同(`error_len() == None` 那种「输入提前结束」),只看末尾
//! 至多 4 个字节就够([`utf8_partial`])。
//!
//! 顺带还要绕开 vte 自己的一个分批相关缺陷:带着半截字符进下一批时,`advance_partial_utf8`
//! 一次拷进至多 3 个新字节,若拼出来是「完整字符 + ASCII + 又一个不完整 / 非法字节」,它只
//! 打印第一个字符,却按 `valid_up_to` 把中间那个 ASCII 一起吞掉(例:`é` 切在首字节后,
//! 下一批是 `\xA9 \xC3\xA9`,空格就丢了)。结果随分批方式而变,手机端按 Data 重新分批后
//! 就与桌面端分叉。所以 [`Tracker::utf8_need`] 报出还差几个字节,解析器把下一批**先切下
//! 这几个字节单独喂**,缓冲里永远只有一个字符,缺陷那条分支走不到。
//!
//! # 顺带剔除 OSC 52
//!
//! OSC 52 是剪贴板写入,不改 grid,原样转发会把程序复制的内容(可能是密码)送到手机上。
//! 认的是 vte 的口径:OSC 原文(去掉它忽略的 C0)以 `52;` 开头。判定之前不知道是不是,
//! `]` 起的这几个字节先扣在 [`Tracker`] 里(定长数组,不分配),认出来以后:
//!
//! - **开头的 `ESC` 照常进日志,`]52;` 换成一个 `\`**:那个 `ESC` 可能正在收尾前一条 OSC /
//!   DCS(vte 见 ESC 就收尾),整条删掉的话前一条串在手机端就一直开着,把后面的输出全吞了。
//!   `ESC \` 是一条什么都不做的 ST,效果与「ESC 收尾前一条 + 一条不改 grid 的 OSC」相同;
//! - 正文全部剔除;收尾的 BEL 属于这条 OSC,一并剔除;CAN / SUB / ESC 各有自己的效果
//!   (ESC 还是下一条序列的开头),留在日志里。
//!
//! 剔除的字节在日志里记成没有字节的「空洞」,seq 照常推进(见 [`super::log`])。
//! 扣着的字节上限 [`HELD_CAP`]:`]5` 后面塞一长串 C0 再 `2;` 这种病态写法超过上限就按
//! 普通 OSC 放行,不为它无限扣字节。

use memchr::{memchr, memchr3};

const ESC: u8 = 0x1B;
const BEL: u8 = 0x07;
const CAN: u8 = 0x18;
const SUB: u8 = 0x1A;
/// C1 的 ST。只有 DCS 透传认它。
const ST_C1: u8 = 0x9C;

/// OSC 原文开头要认的前缀。
const OSC52_PREFIX: &[u8] = b"52;";

/// 判定 OSC 52 之前最多扣多少字节(含开头的 `]`)。
const HELD_CAP: usize = 16;

/// 跟踪器把一批字节分成「留下」「剔除」两类交给它,日志据此落盘。
pub(crate) trait Sink {
    /// 这几个字节原样进日志,每个字节占一个序号。
    fn bytes(&mut self, data: &[u8]);
    /// 这么多个序号没有对应的字节(剔除的 OSC 52)。
    fn gap(&mut self, len: u64);
    /// 同步块在这里被强制释放,占一个序号。
    fn release(&mut self);
}

/// 不开日志时的出口:什么都不做,单态化后整段消失。
pub(crate) struct NoSink;

impl Sink for NoSink {
    #[inline]
    fn bytes(&mut self, _: &[u8]) {}
    #[inline]
    fn gap(&mut self, _: u64) {}
    #[inline]
    fn release(&mut self) {}
}

/// vte `Parser` 的 14 个状态,一一对应。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum State {
    #[default]
    Ground,
    Escape,
    EscapeIntermediate,
    CsiEntry,
    CsiParam,
    CsiIntermediate,
    CsiIgnore,
    DcsEntry,
    DcsParam,
    DcsIntermediate,
    DcsIgnore,
    DcsPassthrough,
    OscString,
    SosPmApcString,
}

/// OSC 串内部:还在认前缀 / 普通 OSC / 正在剔除的 OSC 52。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Osc {
    #[default]
    Plain,
    /// 已认出前缀的几个字节。
    Matching(u8),
    Suppress,
}

#[derive(Debug, Default)]
pub(crate) struct Tracker {
    state: State,
    osc: Osc,
    /// 判定 OSC 52 期间扣下的字节,`held[0]` 恒为 `]`。
    held: [u8; HELD_CAP],
    held_len: u8,
    /// 扣着字节的时候同步块被强制释放了:释放发生在第几个扣下的字节之后。
    ///
    /// 释放要求 vte 处在同步块里,而扣着字节时 vte 已经(或将要)停在 OSC 串里 —— 再进
    /// 同步块得先见到 BSU 的 ESC,那个 ESC 会先把扣着的字节了结。所以至多一次。
    held_release: Option<u8>,
    /// ground 里不完整的 UTF-8 尾巴,至多 3 字节。
    carry: [u8; 3],
    carry_len: u8,
}

impl Tracker {
    /// vte 是否停在 ground、且没有半截 UTF-8 —— 快照前提之一。
    pub(crate) fn is_idle(&self) -> bool {
        self.state == State::Ground && self.carry_len == 0
    }

    /// 带着半截 UTF-8 时还差几个字节凑满这个字符;没带着为 0。解析器据此先切一小片喂
    /// (见模块注释「UTF-8 半截字符」)。
    pub(crate) fn utf8_need(&self) -> usize {
        if self.state != State::Ground || self.carry_len == 0 {
            return 0;
        }
        utf8_len(self.carry[0]) - self.carry_len as usize
    }

    /// 已经计进 seq、还没交给日志的序号个数(扣着的字节 + 扣着期间的那次释放)。
    pub(crate) fn pending(&self) -> u64 {
        u64::from(self.held_len) + u64::from(self.held_release.is_some())
    }

    #[cfg(test)]
    pub(crate) fn state(&self) -> State {
        self.state
    }

    /// 推进一批字节。按字节 O(n)、不分配:ground 与各种串的正文用 memchr 跳着走,
    /// 只有转义序列的头几个字节逐字节过状态表。
    pub(crate) fn advance<S: Sink>(&mut self, bytes: &[u8], sink: &mut S) {
        let len = bytes.len();
        let mut i = 0;
        // `bytes[keep..i]` 是还没交给 sink 的「留下」区段
        let mut keep = 0;
        while i < len {
            match self.state {
                State::Ground => match memchr(ESC, &bytes[i..]) {
                    None => {
                        self.carry_utf8(&bytes[i..]);
                        i = len;
                    }
                    Some(at) => {
                        // ESC 截断半截字符:vte 在这里补一个 `�` 就不再记着它
                        self.carry_len = 0;
                        self.state = State::Escape;
                        i += at + 1;
                    }
                },
                State::OscString => match self.osc {
                    Osc::Plain => match find_osc_end(&bytes[i..]) {
                        None => i = len,
                        Some(at) => {
                            i += at;
                            self.state = after_string(bytes[i]);
                            i += 1;
                        }
                    },
                    Osc::Suppress => {
                        flush(sink, bytes, keep, i);
                        match find_osc_end(&bytes[i..]) {
                            None => {
                                sink.gap((len - i) as u64);
                                i = len;
                                keep = len;
                            }
                            Some(at) => {
                                let end = i + at;
                                let terminator = bytes[end];
                                // BEL 属于这条 OSC;CAN / SUB / ESC 有自己的效果,留着
                                let dropped = if terminator == BEL { at + 1 } else { at };
                                sink.gap(dropped as u64);
                                keep = i + dropped;
                                self.state = after_string(terminator);
                                self.osc = Osc::Plain;
                                i = end + 1;
                            }
                        }
                    }
                    Osc::Matching(matched) => {
                        let b = bytes[i];
                        let expect = OSC52_PREFIX[matched as usize];
                        if is_osc_end(b) {
                            self.resolve_plain(sink);
                            self.osc = Osc::Plain;
                            self.state = after_string(b);
                            keep = i;
                            i += 1;
                        } else if (b == expect || is_osc_ignored(b))
                            && (self.held_len as usize) < HELD_CAP
                        {
                            self.held[self.held_len as usize] = b;
                            self.held_len += 1;
                            i += 1;
                            keep = i;
                            if b == expect {
                                if matched as usize + 1 == OSC52_PREFIX.len() {
                                    self.resolve_osc52(sink);
                                    self.osc = Osc::Suppress;
                                } else {
                                    self.osc = Osc::Matching(matched + 1);
                                }
                            }
                        } else {
                            // 不是 OSC 52(或扣满了):扣着的原样放行,当前字节留给普通 OSC 处理
                            self.resolve_plain(sink);
                            self.osc = Osc::Plain;
                            keep = i;
                        }
                    }
                },
                State::DcsPassthrough => match find_dcs_end(&bytes[i..]) {
                    None => i = len,
                    Some(at) => {
                        i += at;
                        self.state = after_string(bytes[i]);
                        i += 1;
                    }
                },
                State::DcsIgnore | State::SosPmApcString => {
                    match memchr3(ESC, CAN, SUB, &bytes[i..]) {
                        None => i = len,
                        Some(at) => {
                            i += at;
                            self.state = after_string(bytes[i]);
                            i += 1;
                        }
                    }
                }
                state => {
                    let b = bytes[i];
                    if state == State::Escape && b == b']' {
                        // OSC 开头:`]` 起先扣着,认出是不是 52 再说
                        flush(sink, bytes, keep, i);
                        self.held[0] = b;
                        self.held_len = 1;
                        self.osc = Osc::Matching(0);
                        self.state = State::OscString;
                        i += 1;
                        keep = i;
                    } else {
                        self.state = step(state, b);
                        i += 1;
                    }
                }
            }
        }
        flush(sink, bytes, keep, len);
    }

    /// 同步块在当前位置被强制释放。扣着字节时记下位置,等它们了结时按序补上。
    pub(crate) fn release<S: Sink>(&mut self, sink: &mut S) {
        if self.held_len == 0 {
            sink.release();
            return;
        }
        if self.held_release.is_some() {
            // 按上面的论证走不到这里;真走到了,宁可按普通 OSC 放行也不能把顺序记错
            self.resolve_plain(sink);
            self.osc = Osc::Plain;
            sink.release();
            return;
        }
        self.held_release = Some(self.held_len);
    }

    /// vte 换了个新解析器(SSH 接管两头):扣着的字节记成空洞(随后会换代,内容无所谓,
    /// 只要序号对得上),状态回到初始。
    pub(crate) fn reset<S: Sink>(&mut self, sink: &mut S) {
        if self.held_len > 0 {
            let held = u64::from(self.held_len);
            match self.held_release.take() {
                Some(at) => {
                    let at = u64::from(at);
                    sink.gap(at);
                    sink.release();
                    sink.gap(held - at);
                }
                None => sink.gap(held),
            }
        }
        *self = Self::default();
    }

    /// 扣着的字节不是 OSC 52:原样交出去(期间那次释放插回原位)。
    fn resolve_plain<S: Sink>(&mut self, sink: &mut S) {
        let held = &self.held[..self.held_len as usize];
        match self.held_release.take() {
            Some(at) => {
                let at = at as usize;
                sink.bytes(&held[..at]);
                sink.release();
                sink.bytes(&held[at..]);
            }
            None => sink.bytes(held),
        }
        self.held_len = 0;
    }

    /// 认出了 OSC 52:`]` 的位置换成 `\`(与前面的 ESC 拼成一条 ST),其余记成空洞。
    fn resolve_osc52<S: Sink>(&mut self, sink: &mut S) {
        let held = u64::from(self.held_len);
        sink.bytes(b"\\");
        match self.held_release.take() {
            Some(at) => {
                let at = u64::from(at);
                sink.gap(at - 1);
                sink.release();
                sink.gap(held - at);
            }
            None => sink.gap(held - 1),
        }
        self.held_len = 0;
    }

    /// ground 里一段不含 ESC 的字节:更新末尾的半截 UTF-8。只看「上次带下来的 + 这段」
    /// 的末尾至多 4 个字节。
    fn carry_utf8(&mut self, run: &[u8]) {
        let mut window = [0u8; 4];
        let carried = self.carry_len as usize;
        let n = if run.len() >= window.len() {
            window.copy_from_slice(&run[run.len() - 4..]);
            4
        } else {
            let from_carry = carried.min(4 - run.len());
            window[..from_carry].copy_from_slice(&self.carry[carried - from_carry..carried]);
            window[from_carry..from_carry + run.len()].copy_from_slice(run);
            from_carry + run.len()
        };
        let partial = utf8_partial(&window[..n]);
        self.carry[..partial].copy_from_slice(&window[n - partial..n]);
        self.carry_len = partial as u8;
    }
}

#[inline]
fn flush<S: Sink>(sink: &mut S, bytes: &[u8], from: usize, to: usize) {
    if from < to {
        sink.bytes(&bytes[from..to]);
    }
}

/// 串状态被这个字节收尾之后去哪:ESC 是下一条序列的开头,其余回 ground。
#[inline]
fn after_string(terminator: u8) -> State {
    if terminator == ESC {
        State::Escape
    } else {
        State::Ground
    }
}

/// OSC 的收尾字节(vte `advance_osc_string`)。
#[inline]
fn is_osc_end(b: u8) -> bool {
    matches!(b, BEL | CAN | SUB | ESC)
}

/// OSC 里被 vte 直接忽略、不进原文的 C0。
#[inline]
fn is_osc_ignored(b: u8) -> bool {
    matches!(b, 0x00..=0x06 | 0x08..=0x17 | 0x19 | 0x1C..=0x1F)
}

fn find_osc_end(bytes: &[u8]) -> Option<usize> {
    let hit = memchr3(BEL, CAN, ESC, bytes);
    let limit = hit.unwrap_or(bytes.len());
    match memchr(SUB, &bytes[..limit]) {
        Some(sub) => Some(sub),
        None => hit,
    }
}

fn find_dcs_end(bytes: &[u8]) -> Option<usize> {
    let hit = memchr3(CAN, SUB, ESC, bytes);
    let limit = hit.unwrap_or(bytes.len());
    match memchr(ST_C1, &bytes[..limit]) {
        Some(st) => Some(st),
        None => hit,
    }
}

/// 非 ground、非串正文状态的单字节转移,逐条照抄 vte 0.15 的 `advance_*`。
fn step(state: State, b: u8) -> State {
    use State::*;
    // 「anywhere」:这几个字节在下面每个状态里都一样(vte 里写在各自的 `_ => anywhere`)
    match b {
        CAN | SUB => return Ground,
        ESC => return Escape,
        _ => {}
    }
    match state {
        Escape => match b {
            0x20..=0x2F => EscapeIntermediate,
            b'P' => DcsEntry,
            b'X' | b'^' | b'_' => SosPmApcString,
            b'[' => CsiEntry,
            b']' => OscString,
            0x30..=0x7E => Ground,
            // C0 照常执行;DEL 与 8 位字节忽略
            _ => Escape,
        },
        EscapeIntermediate => match b {
            0x30..=0x7E => Ground,
            _ => EscapeIntermediate,
        },
        CsiEntry => match b {
            0x20..=0x2F => CsiIntermediate,
            0x30..=0x3F => CsiParam,
            0x40..=0x7E => Ground,
            _ => CsiEntry,
        },
        CsiParam => match b {
            0x20..=0x2F => CsiIntermediate,
            0x3C..=0x3F => CsiIgnore,
            0x40..=0x7E => Ground,
            _ => CsiParam,
        },
        CsiIntermediate => match b {
            0x30..=0x3F => CsiIgnore,
            0x40..=0x7E => Ground,
            _ => CsiIntermediate,
        },
        CsiIgnore => match b {
            0x40..=0x7E => Ground,
            _ => CsiIgnore,
        },
        DcsEntry => match b {
            0x20..=0x2F => DcsIntermediate,
            0x30..=0x3F => DcsParam,
            0x40..=0x7E => DcsPassthrough,
            _ => DcsEntry,
        },
        DcsParam => match b {
            0x20..=0x2F => DcsIntermediate,
            0x3C..=0x3F => DcsIgnore,
            0x40..=0x7E => DcsPassthrough,
            _ => DcsParam,
        },
        DcsIntermediate => match b {
            0x30..=0x3F => DcsIgnore,
            0x40..=0x7E => DcsPassthrough,
            _ => DcsIntermediate,
        },
        // 剩下的状态由 `advance` 自己处理,走不到这里
        Ground | DcsIgnore | DcsPassthrough | OscString | SosPmApcString => state,
    }
}

/// UTF-8 首字节对应的字符总字节数。只对合法首字节调用。
fn utf8_len(lead: u8) -> usize {
    match lead {
        0xF0..=0xF4 => 4,
        0xE0..=0xEF => 3,
        _ => 2,
    }
}

fn is_continuation(b: u8) -> bool {
    (0x80..=0xBF).contains(&b)
}

/// `tail` 末尾是不是一个「合法但没写完」的 UTF-8 字符,是的话返回它已有的字节数
/// (1..=3),否则 0。口径同 `str::from_utf8` 的 `error_len() == None`:第二个字节按首字节
/// 收窄范围(E0 / ED / F0 / F4),之后的都是 80..=BF。
fn utf8_partial(tail: &[u8]) -> usize {
    let n = tail.len();
    let mut continuations = 0;
    while continuations < n && continuations < 3 && is_continuation(tail[n - 1 - continuations]) {
        continuations += 1;
    }
    if continuations == n {
        return 0;
    }
    let lead = tail[n - 1 - continuations];
    let total = match lead {
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => return 0,
    };
    if continuations + 1 >= total {
        return 0;
    }
    if continuations >= 1 {
        let second = tail[n - continuations];
        let ok = match lead {
            0xE0 => (0xA0..=0xBF).contains(&second),
            0xED => (0x80..=0x9F).contains(&second),
            0xF0 => (0x90..=0xBF).contains(&second),
            0xF4 => (0x80..=0x8F).contains(&second),
            _ => true,
        };
        if !ok {
            return 0;
        }
    }
    continuations + 1
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::vte::{Params, Parser, Perform};

    /// 把 sink 收到的东西摊平:`Bytes` 连续的合并。
    #[derive(Debug, Default, PartialEq, Eq)]
    struct Collect {
        out: Vec<Piece>,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Piece {
        Bytes(Vec<u8>),
        Gap(u64),
        Release,
    }

    impl Sink for Collect {
        fn bytes(&mut self, data: &[u8]) {
            if data.is_empty() {
                return;
            }
            if let Some(Piece::Bytes(last)) = self.out.last_mut() {
                last.extend_from_slice(data);
            } else {
                self.out.push(Piece::Bytes(data.to_vec()));
            }
        }
        fn gap(&mut self, len: u64) {
            if len == 0 {
                return;
            }
            if let Some(Piece::Gap(last)) = self.out.last_mut() {
                *last += len;
            } else {
                self.out.push(Piece::Gap(len));
            }
        }
        fn release(&mut self) {
            self.out.push(Piece::Release);
        }
    }

    impl Collect {
        fn kept(&self) -> Vec<u8> {
            self.out
                .iter()
                .flat_map(|piece| match piece {
                    Piece::Bytes(b) => b.clone(),
                    _ => Vec::new(),
                })
                .collect()
        }
        /// 交出去的序号总数:字节 + 空洞 + 释放。
        fn seq_len(&self) -> u64 {
            self.out
                .iter()
                .map(|piece| match piece {
                    Piece::Bytes(b) => b.len() as u64,
                    Piece::Gap(n) => *n,
                    Piece::Release => 1,
                })
                .sum()
        }
    }

    // ───────────────────────── 与 vte 逐字节对照 ─────────────────────────

    /// 记下 vte 派发的动作,用来探测它的状态。
    #[derive(Default)]
    struct Probe {
        actions: Vec<Action>,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Action {
        Print(char),
        Execute(u8),
        Csi(Vec<Vec<u16>>, Vec<u8>, bool, char),
        Esc(Vec<u8>, bool, u8),
        Osc(Vec<Vec<u8>>, bool),
        Hook(Vec<Vec<u16>>, Vec<u8>, bool, char),
        Put(u8),
        Unhook,
    }

    impl Perform for Probe {
        fn print(&mut self, c: char) {
            self.actions.push(Action::Print(c));
        }
        fn execute(&mut self, byte: u8) {
            self.actions.push(Action::Execute(byte));
        }
        fn hook(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char) {
            let params = params.iter().map(<[u16]>::to_vec).collect();
            self.actions
                .push(Action::Hook(params, intermediates.to_vec(), ignore, action));
        }
        fn put(&mut self, byte: u8) {
            self.actions.push(Action::Put(byte));
        }
        fn unhook(&mut self) {
            self.actions.push(Action::Unhook);
        }
        fn osc_dispatch(&mut self, params: &[&[u8]], bell_terminated: bool) {
            let params = params.iter().map(|p| p.to_vec()).collect();
            self.actions.push(Action::Osc(params, bell_terminated));
        }
        fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, c: char) {
            let params = params.iter().map(<[u16]>::to_vec).collect();
            self.actions
                .push(Action::Csi(params, intermediates.to_vec(), ignore, c));
        }
        fn esc_dispatch(&mut self, intermediates: &[u8], ignore: bool, byte: u8) {
            self.actions
                .push(Action::Esc(intermediates.to_vec(), ignore, byte));
        }
    }

    /// vte 吃完 `prefix` 之后是不是空闲:再喂一个 `Z`,空闲时它只打印这一个字符。
    /// escape 里它是 esc_dispatch,CSI 里是 csi_dispatch / 被忽略,串里是正文,
    /// 带着半截 UTF-8 时先冒一个 `�`。
    fn vte_idle(prefix: &[u8]) -> bool {
        let mut parser = Parser::new();
        let mut probe = Probe::default();
        parser.advance(&mut probe, prefix);
        probe.actions.clear();
        parser.advance(&mut probe, b"Z");
        probe.actions == [Action::Print('Z')]
    }

    /// 确定性的伪随机(xorshift),不为测试引随机数依赖。
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
        fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
            &items[(self.next() % items.len() as u64) as usize]
        }
    }

    /// 偏向转义序列关键字节的随机流。
    fn fuzz_stream(seed: u64, len: usize) -> Vec<u8> {
        const TOKENS: &[&[u8]] = &[
            b"\x1b",
            b"[",
            b"]",
            b"P",
            b"X",
            b"^",
            b"_",
            b"\\",
            b"\x07",
            b"\x18",
            b"\x1a",
            b"\x9c",
            b";",
            b"?",
            b"5",
            b"2",
            b"52;",
            b"0",
            b"8",
            b"1",
            b"m",
            b"h",
            b"l",
            b"H",
            b"$",
            b" ",
            b"(",
            b"!",
            b"/",
            b"a",
            b"z",
            b"\x7f",
            b"\x00",
            b"\x01",
            b"\r",
            b"\n",
            b"\x1b]52;c;aGk=\x07",
            b"\x1b]0;title\x07",
            b"\x1b[?2026h",
            b"\x1bP1$r",
            b"\xc3",
            b"\xa9",
            b"\xe4",
            b"\xb8",
            b"\xad",
            b"\xf0",
            b"\x9f",
            b"\x98",
            b"\x80",
            b"\xed",
            b"\xe0",
            b"\xf4",
            b"\x90",
            b"\xc0",
            b"\xff",
            b"\x1b]5",
            b"\x1b]52",
        ];
        let mut rng = Rng(seed);
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            out.extend_from_slice(rng.pick(TOKENS));
        }
        out
    }

    /// **守门**:每个前缀之后,跟踪器的「空闲」结论必须与真 vte 一致。跟踪器把序列中间
    /// 误判成空闲,快照就会在半截序列上取,手机端从那里接着解析就错位。
    #[test]
    fn 每个前缀的空闲判定与_vte_一致() {
        for seed in 1..=12u64 {
            let stream = fuzz_stream(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15), 700);
            let mut tracker = Tracker::default();
            for (i, byte) in stream.iter().enumerate() {
                tracker.advance(std::slice::from_ref(byte), &mut NoSink);
                assert_eq!(
                    tracker.is_idle(),
                    vte_idle(&stream[..=i]),
                    "seed {seed} 在第 {i} 字节后分歧,前缀尾部 {:?},跟踪器状态 {:?}",
                    String::from_utf8_lossy(&stream[i.saturating_sub(12)..=i]),
                    tracker.state()
                );
            }
        }
    }

    /// 分批方式不影响结论:整批、逐字节、随机切开推进,每个切点的状态都一样。
    #[test]
    fn 分批方式不影响状态() {
        let stream = fuzz_stream(0xDEAD_BEEF, 4000);
        let mut whole = Tracker::default();
        let mut whole_sink = Collect::default();
        whole.advance(&stream, &mut whole_sink);

        let mut rng = Rng(77);
        let mut chunked = Tracker::default();
        let mut chunked_sink = Collect::default();
        let mut i = 0;
        while i < stream.len() {
            let n = (1 + rng.next() % 9) as usize;
            let end = (i + n).min(stream.len());
            chunked.advance(&stream[i..end], &mut chunked_sink);
            i = end;
        }
        assert_eq!(whole.is_idle(), chunked.is_idle());
        assert_eq!(whole.state, chunked.state);
        assert_eq!(whole_sink, chunked_sink, "日志内容不随分批变化");
        assert_eq!(
            whole_sink.seq_len() + whole.pending(),
            stream.len() as u64,
            "每个字节都记了账"
        );
    }

    /// vte 的动作流里,去掉 OSC 52 的派发与 ST(`ESC \`)这种空动作后剩下的部分。
    fn effective_actions(bytes: &[u8]) -> Vec<Action> {
        let mut parser = Parser::new();
        let mut probe = Probe::default();
        // 逐字节喂:与分批无关的口径(避开 vte 半截 UTF-8 那个缺陷)
        for byte in bytes {
            parser.advance(&mut probe, std::slice::from_ref(byte));
        }
        probe
            .actions
            .into_iter()
            .filter(|action| match action {
                Action::Osc(params, _) => params.first().is_none_or(|p| p.as_slice() != b"52"),
                Action::Esc(intermediates, _, b'\\') => !intermediates.is_empty(),
                _ => true,
            })
            .collect()
    }

    /// **守门**:剔除 OSC 52 之后的日志喂给 vte,除了剪贴板与空的 ST 之外,动作流与原始
    /// 字节完全一样 —— 包括「OSC 52 的 ESC 顺手收尾前一条 OSC / DCS」这种。
    #[test]
    fn 剔除_osc52_不改变其余动作() {
        for seed in 1..=40u64 {
            let stream = fuzz_stream(seed.wrapping_mul(0x2545_F491_4F6C_DD1D), 1500);
            let mut tracker = Tracker::default();
            let mut sink = Collect::default();
            let mut rng = Rng(seed);
            let mut i = 0;
            while i < stream.len() {
                let n = (1 + rng.next() % 13) as usize;
                let end = (i + n).min(stream.len());
                tracker.advance(&stream[i..end], &mut sink);
                i = end;
            }
            // 末尾停在 OSC 52 判定中途的,补一个 BEL 收掉,两边一起收
            let mut original = stream.clone();
            let mut tail = Collect::default();
            if tracker.pending() > 0 {
                original.push(BEL);
                tracker.advance(&[BEL], &mut tail);
            }
            let mut logged = sink.kept();
            logged.extend(tail.kept());
            assert_eq!(
                effective_actions(&logged),
                effective_actions(&original),
                "seed {seed}"
            );
        }
    }

    #[test]
    fn osc52_各种收尾都剔干净() {
        for (input, kept) in [
            (&b"a\x1b]52;c;aGk=\x07b"[..], &b"a\x1b\\b"[..]),
            (b"a\x1b]52;c;aGk=\x1b\\b", b"a\x1b\\\x1b\\b"),
            (b"a\x1b]52;c;aGk=\x18b", b"a\x1b\\\x18b"),
            (b"a\x1b]52;c;aGk=\x1ab", b"a\x1b\\\x1ab"),
            (b"a\x1b]52;c;aGk=\x1b[1mb", b"a\x1b\\\x1b[1mb"),
            // vte 忽略 OSC 里的 C0:`5\x01 2;` 仍是 52
            (b"a\x1b]5\x012;c;x\x07b", b"a\x1b\\b"),
            // 不是 52 的原样放行
            (b"a\x1b]53;x\x07b", b"a\x1b]53;x\x07b"),
            (b"a\x1b]5\x07b", b"a\x1b]5\x07b"),
            (b"a\x1b]052;c;x\x07b", b"a\x1b]052;c;x\x07b"),
            (b"\x1b]0;title\x1b]52;c;x\x07", b"\x1b]0;title\x1b\\"),
        ] {
            let mut tracker = Tracker::default();
            let mut sink = Collect::default();
            tracker.advance(input, &mut sink);
            assert_eq!(sink.kept(), kept, "{:?}", String::from_utf8_lossy(input));
            assert_eq!(sink.seq_len(), input.len() as u64, "序号一个不少");
            assert!(tracker.is_idle() || input.ends_with(b"title"));
        }
    }

    /// 跨批次:`]5` 扣着、下一批认出 52;中途的强制释放插回原位。
    #[test]
    fn osc52_跨批次与扣着时的释放() {
        let mut tracker = Tracker::default();
        let mut sink = Collect::default();
        tracker.advance(b"ab\x1b]5", &mut sink);
        assert_eq!(sink.kept(), b"ab\x1b", "`]5` 扣着");
        assert_eq!(tracker.pending(), 2);
        tracker.release(&mut sink);
        assert_eq!(tracker.pending(), 3);
        tracker.advance(b"2;c;", &mut sink);
        tracker.advance(b"aGk=\x07cd", &mut sink);
        assert_eq!(tracker.pending(), 0);
        // `]` → `\`;`5` 是空洞;释放插在 `5` 之后;`2;c;aGk=` 与 BEL 都是空洞
        assert_eq!(
            sink.out,
            vec![
                Piece::Bytes(b"ab\x1b\\".to_vec()),
                Piece::Gap(1),
                Piece::Release,
                Piece::Gap(9),
                Piece::Bytes(b"cd".to_vec()),
            ]
        );
        assert_eq!(sink.seq_len(), 5 + 1 + 4 + 7, "字节与释放一个不少");
    }

    #[test]
    fn utf8_半截判定() {
        assert_eq!(utf8_partial(b"a"), 0);
        assert_eq!(utf8_partial(b"\xc3"), 1);
        assert_eq!(utf8_partial(b"\xc3\xa9"), 0);
        assert_eq!(utf8_partial(b"\xe4\xb8"), 2);
        assert_eq!(utf8_partial(b"\xe0\x9f"), 0, "E0 的第二字节至少 A0");
        assert_eq!(utf8_partial(b"\xed\xa0"), 0, "代理区");
        assert_eq!(utf8_partial(b"\xf0\x9f\x98"), 3);
        assert_eq!(utf8_partial(b"\xf0\x9f\x98\x80"), 0);
        assert_eq!(utf8_partial(b"\xf4\x90"), 0, "超出 U+10FFFF");
        assert_eq!(utf8_partial(b"\x80\x80\x80"), 0);
        assert_eq!(utf8_partial(b"\xc0"), 0, "过长编码的首字节");
        assert_eq!(utf8_partial(b"\xc3\xa9\xa9"), 0);
    }

    #[test]
    fn 半截字符跨批次接续与还差几个字节() {
        let mut tracker = Tracker::default();
        tracker.advance(b"x\xf0", &mut NoSink);
        assert!(!tracker.is_idle());
        assert_eq!(tracker.utf8_need(), 3);
        tracker.advance(b"\x9f", &mut NoSink);
        assert_eq!(tracker.utf8_need(), 2);
        tracker.advance(b"\x98\x80", &mut NoSink);
        assert!(tracker.is_idle());
        assert_eq!(tracker.utf8_need(), 0);
        // ESC 截断半截字符
        tracker.advance(b"\xe4", &mut NoSink);
        tracker.advance(b"\x1b", &mut NoSink);
        assert_eq!(tracker.utf8_need(), 0);
        assert_eq!(tracker.state, State::Escape);
    }
}
