//! 镜像流:给手机端提供「快照 + 增量字节流」(issue #116,设计见
//! `docs/plans/2026-12-13-mobile-terminal-stream.md` 第 3 节)。
//!
//! 手机端跑的是**同一份** [`TerminalEmulator`](解析器、列宽封装一字不差),所以只要
//! 两端从同一个状态出发、喂同样的字节,grid 就一样。这里负责的就是这两件事:
//!
//! ```text
//! PTY → advance(过滤 kitty / OSC 52 DCS) ─→ [term 锁 + 解析器锁] 记账 ─→ vte → grid
//!                                              │  seq += n、跟踪器、日志
//!            流任务:mirror_snapshot ─→ Reset(epoch, seq, 快照字节)
//!                    mirror_read    ─→ Data([seq, end_seq), 字节, sync_release)
//! ```
//!
//! # 序号 seq
//!
//! 接入点在 `Parser::advance`(`lib.rs`)里、持着 term 锁与解析器锁、喂 vte **之前**:记的是
//! 过滤之后真正喂给 vte 的字节。seq = 喂给 vte 的累计字节数 + 同步块被强制释放的次数
//! (每次释放占一个序号,见下)。不开日志时也照常推进,持锁读到的 seq 与 grid 严格对应。
//!
//! # 分批无关
//!
//! 两端分批方式不同(桌面端按 PTY 的读法,手机端按 Data),同样的字节必须得到同样的 grid。
//! vte 0.15 有两处做不到,`Parser::advance` 把每一批再切开喂:带着半截 UTF-8 时先单独喂凑满
//! 这个字符的那几个字节(见 `tracker` 模块注释「UTF-8 半截字符」);在同步块的 BSU / ESU 末尾
//! 与 2 MiB 溢出处切开(见 `sync_cut` 模块注释)。
//!
//! # 日志
//!
//! 只在有订阅者时记([`TerminalEmulator::mirror_acquire`] / [`mirror_release`] 引用计数),
//! 订阅者归零后再留 [`MIRROR_LOG_GRACE`](60s)供手机短暂断线后续传。容量
//! [`MIRROR_LOG_CAPACITY`],挤掉的部分再来读就要重发快照。日志里:
//!
//! - **剔除 OSC 52**(剪贴板,可能是密码):它不改 grid,剔掉两端 grid 照样一致。剔掉的字节
//!   占序号不占字节,所以 Data 带 `[seq, end_seq)` 区间,`end_seq - seq` 可能大于字节数;
//! - **记同步块的强制释放**:vte 的同步块(DEC 2026)到期不会自己解,是宿主定时器调
//!   [`TerminalEmulator::release_expired_sync`] 放的,时机取决于桌面端的钟。释放时在当前位置
//!   记一个标记(占一个序号、没有字节),读日志时数据在标记处切开、Data 带
//!   `sync_release: true`,手机端应用完这段字节后调 [`TerminalEmulator::force_release_sync`]
//!   ——两端在同一个字节位置释放,手机端**不**自己跑定时器。
//!
//! # 代号 epoch
//!
//! 「手机端当前状态还能不能靠增量字节追平」。绕过字节改 grid 的事都要换代:尺寸真变了、
//! 真改了回滚行数、SSH 接管两头、清回看 / 全部清除,以及「快照是在备用屏里取的(手机端没有
//! 主屏内容),之后切回了主屏」。流任务读日志时 epoch 对不上就得重发快照。取值是进程内全局
//! 计数,初值为随机数左移 32 位:换 PTY(新模拟器)或桌面端重启后不会撞上手机端缓存的旧值。
//!
//! 已排查过的其它可变入口不换代:选区、`scroll_display`(只动视口)、kitty 行锚(只动
//! 格子的前景色与超链接,不改字;手机端不显示图片)。
//!
//! # 快照
//!
//! [`TerminalEmulator::mirror_snapshot`]:在锁内把 grid 写成一串 VT 字节,喂给同尺寸的全新
//! 模拟器后两端一致(做法与限制见 `snapshot` 子模块注释)。只能在「干净」的位置上取,否则
//! 返回 [`NotReady`],调用方过一会儿(≤50ms)再试:
//!
//! 1. 没有同步块在攒 —— vte 的同步缓冲读不到;
//! 2. 跟踪器空闲 —— 不在转义序列 / 串中间、没有半截 UTF-8(见 `tracker` 子模块注释);
//! 3. 设计文档里的第三条「列宽封装没有跨批次的未完成拼簇」恒成立:列宽封装接簇看的是
//!    grid 里光标前那一格,没有跨批次的暂存(`Scratch::text` 只是复用的缓冲),快照照原样
//!    写出那一格,手机端接着拼的结果一样。
//!
//! # 用法
//!
//! 桌面端流任务:先 [`mirror_acquire`](TerminalEmulator::mirror_acquire),再
//! [`mirror_snapshot`](TerminalEmulator::mirror_snapshot) 发 Reset、记下 `(epoch, seq)`,之后按
//! [`mirror_read`](TerminalEmulator::mirror_read) 读增量(`NeedReset` 就重取快照),安静时发
//! [`mirror_digest`](TerminalEmulator::mirror_digest);退订时 `mirror_release`。
//!
//! 手机端:Reset → 按 `cols × rows` 新建模拟器、[`mirror_apply`](TerminalEmulator::mirror_apply)
//! 快照字节;Data → `mirror_apply(data)`,`sync_release` 为真再
//! [`force_release_sync`](TerminalEmulator::force_release_sync);Digest → epoch 与位置都对得上时
//! 拿本地 [`screen_digest`](TerminalEmulator::screen_digest) 比。手机端**不要**用 `advance`:
//! 那条路要再过一遍上游过滤器,见 `mirror_apply` 的注释。
//!
//! [`mirror_release`]: TerminalEmulator::mirror_release

mod digest;
mod log;
mod snapshot;
mod sync_cut;
mod tracker;

#[cfg(test)]
mod tests;

use std::hash::{BuildHasher, Hasher};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::TermMode;

use crate::{SyncRelease, TerminalEmulator};
use log::{Log, LogRead};
use sync_cut::SyncCut;
use tracker::{NoSink, Tracker};

pub use digest::screen_digest;

/// 镜像日志最多存多少字节。
pub const MIRROR_LOG_CAPACITY: usize = log::CAPACITY;

/// 订阅者归零后日志再留多久(供手机短暂断线后续传)。
pub const MIRROR_LOG_GRACE: Duration = Duration::from_secs(60);

/// 流里的一个位置:某一代的第几个序号。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MirrorCursor {
    pub epoch: u64,
    /// 日志读得到的末尾(下一段 Data 的起点)。
    pub seq: u64,
}

/// [`TerminalEmulator::mirror_snapshot`] 的结果:喂给 `cols × rows` 的全新模拟器后,
/// 状态等于桌面端在 `seq` 处的状态。之后的 Data 从 `seq` 接着读。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MirrorSnapshot {
    pub epoch: u64,
    pub seq: u64,
    pub cols: u16,
    pub rows: u16,
    pub data: Vec<u8>,
}

/// 此刻取不了快照,过一会儿再试。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotReady {
    /// 同步块(DEC 2026)还在攒:攒着的字节在 vte 手里,快照拿不到。
    SyncPending,
    /// 解析器停在转义序列 / 串中间,或带着半截 UTF-8。
    MidSequence,
}

/// 一段增量:`[seq, end_seq)` 这段流。剔除的 OSC 52 与释放标记占序号不占字节,
/// 所以 `end_seq - seq` 可能大于 `data.len()`,`data` 也可能是空的。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MirrorChunk {
    pub seq: u64,
    pub end_seq: u64,
    pub data: Vec<u8>,
    /// 应用完 `data` 之后释放同步块([`TerminalEmulator::force_release_sync`])。
    pub sync_release: bool,
}

/// [`TerminalEmulator::mirror_read`] 的结论。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MirrorRead {
    Data(MirrorChunk),
    /// 已经读到末尾,没有新东西。
    UpToDate,
    /// 这个位置追不上了:代号变了、日志已挤掉 / 丢弃了这一段、或者没开日志。重发快照。
    NeedReset,
}

/// 屏幕摘要连同它对应的流位置。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MirrorDigest {
    pub epoch: u64,
    pub seq: u64,
    /// 见 [`screen_digest`]。
    pub digest: u64,
}

/// 新的代号:进程内全局计数,初值是随机数左移 32 位,永不为 0。
fn next_epoch() -> u64 {
    static NEXT: OnceLock<AtomicU64> = OnceLock::new();
    NEXT.get_or_init(|| {
        let seed = std::collections::hash_map::RandomState::new()
            .build_hasher()
            .finish();
        AtomicU64::new(((seed & 0xFFFF_FFFF) << 32) | 1)
    })
    .fetch_add(1, Ordering::Relaxed)
}

/// 镜像流的状态,跟 vte 一起放在解析器锁里(锁序 term → 解析器,与 `advance` 一致)。
pub(crate) struct Stream {
    tracker: Tracker,
    /// 喂 vte 时在哪儿切段,见 `sync_cut`。
    cut: SyncCut,
    /// 已记账的序号:喂给 vte 的字节数 + 强制释放的次数,含跟踪器还扣着、没交给日志的。
    seq: u64,
    epoch: u64,
    log: Option<Log>,
    subscribers: usize,
    /// 订阅者归零后,日志留到这个时刻。
    grace_until: Option<Instant>,
    /// 有快照是在备用屏里取的:切回主屏时要换代(手机端没有主屏内容)。
    alt_watch: bool,
}

impl Stream {
    pub(crate) fn new() -> Self {
        Self {
            tracker: Tracker::default(),
            cut: SyncCut::default(),
            seq: 0,
            epoch: next_epoch(),
            log: None,
            subscribers: 0,
            grace_until: None,
            alt_watch: false,
        }
    }

    /// 带着半截 UTF-8 时还差几个字节,见 `tracker` 模块注释「UTF-8 半截字符」。
    pub(crate) fn utf8_need(&self) -> usize {
        self.tracker.utf8_need()
    }

    /// 这一次该喂 vte `bytes` 的前多少个字节,见 `sync_cut`。
    #[inline]
    pub(crate) fn next_cut(&mut self, bytes: &[u8], in_sync: bool, buffered: usize) -> usize {
        self.cut.next(bytes, in_sync, buffered)
    }

    /// 日志读得到的末尾:扣着的字节还没交给日志。
    fn readable_seq(&self) -> u64 {
        self.seq - self.tracker.pending()
    }

    /// 接入点:这一批字节马上要喂给 vte。按字节 O(n)、不开日志时不分配。
    pub(crate) fn observe(&mut self, bytes: &[u8]) {
        self.seq += bytes.len() as u64;
        if self.subscribers == 0 && self.log.is_some() {
            // 只在宽限期里才看一眼钟
            self.expire(Instant::now());
        }
        match &mut self.log {
            Some(log) => self.tracker.advance(bytes, log),
            None => self.tracker.advance(bytes, &mut NoSink),
        }
    }

    /// 同步块被强制释放了:记一个标记,占一个序号。
    pub(crate) fn forced_release(&mut self) {
        self.seq += 1;
        match &mut self.log {
            Some(log) => self.tracker.release(log),
            None => self.tracker.release(&mut NoSink),
        }
    }

    /// 解析器整个换了新的(SSH 接管两头):跟踪器与切段都回到初始状态。
    pub(crate) fn reset_parser(&mut self) {
        self.cut.reset();
        match &mut self.log {
            Some(log) => self.tracker.reset(log),
            None => self.tracker.reset(&mut NoSink),
        }
    }

    pub(crate) fn new_epoch(&mut self) {
        self.epoch = next_epoch();
        self.alt_watch = false;
    }

    /// 一批字节处理完(或同步块放完)之后:在备用屏里取过快照、这一批里离开过备用屏 → 换代。
    /// `left_alt_screen` 是批中间离开过(出去又进来,批尾看还在备用屏),`alt_screen` 是批尾
    /// 的状态 —— 两者任一说明离开过。
    #[inline]
    pub(crate) fn after_batch(&mut self, alt_screen: bool, left_alt_screen: bool) {
        if self.alt_watch && (left_alt_screen || !alt_screen) {
            self.new_epoch();
        }
    }

    fn acquire(&mut self, now: Instant) {
        self.expire(now);
        self.subscribers += 1;
        self.grace_until = None;
        if self.log.is_none() {
            self.log = Some(Log::new(self.readable_seq()));
        }
    }

    fn release(&mut self, now: Instant) {
        if self.subscribers == 0 {
            return;
        }
        self.subscribers -= 1;
        if self.subscribers == 0 {
            self.grace_until = Some(now + MIRROR_LOG_GRACE);
        }
    }

    /// 宽限期过了就丢日志。
    fn expire(&mut self, now: Instant) {
        if self.subscribers == 0 && self.grace_until.is_some_and(|until| now >= until) {
            self.log = None;
            self.grace_until = None;
        }
    }

    fn read(&self, epoch: u64, from_seq: u64, max_bytes: usize) -> MirrorRead {
        if epoch != self.epoch {
            return MirrorRead::NeedReset;
        }
        let Some(log) = &self.log else {
            return MirrorRead::NeedReset;
        };
        match log.read(from_seq, max_bytes) {
            LogRead::Data(chunk) => MirrorRead::Data(chunk),
            LogRead::UpToDate => MirrorRead::UpToDate,
            LogRead::Gap => MirrorRead::NeedReset,
        }
    }

    fn cursor(&self) -> MirrorCursor {
        MirrorCursor {
            epoch: self.epoch,
            seq: self.readable_seq(),
        }
    }
}

impl TerminalEmulator {
    /// 多一个订阅者:日志没开就从此刻开起(在宽限期里就接着用)。流任务在取第一份快照、
    /// 读第一段日志之前调。
    pub fn mirror_acquire(&self) {
        self.parser.lock().mirror.acquire(Instant::now());
    }

    /// 少一个订阅者。归零后日志再留 [`MIRROR_LOG_GRACE`] 才丢。多调不出错。
    pub fn mirror_release(&self) {
        self.parser.lock().mirror.release(Instant::now());
    }

    /// 当前代号与日志末尾。`seq` 比手里的位置大就是有新东西可读。
    pub fn mirror_cursor(&self) -> MirrorCursor {
        self.parser.lock().mirror.cursor()
    }

    /// 从 `from_seq` 起读至多 `max_bytes` 字节(至少读 1 个)。遇到释放标记就停在它后面并
    /// 带上 `sync_release`。只拿解析器这一把锁。
    pub fn mirror_read(&self, epoch: u64, from_seq: u64, max_bytes: usize) -> MirrorRead {
        self.parser.lock().mirror.read(epoch, from_seq, max_bytes)
    }

    /// 取一份快照:回看最后 `max_history_lines` 行 + 整屏(停在备用屏时只有备用屏),
    /// 连同光标、DECSC、滚动区域、模式位、模板、字符集。前提与限制见模块注释。
    ///
    /// 持着 term 锁写完整份快照(几千行也就几毫秒),期间 reader 线程等着 —— 分两次取会让
    /// seq 与内容对不上。
    pub fn mirror_snapshot(&self, max_history_lines: usize) -> Result<MirrorSnapshot, NotReady> {
        let term = self.term.lock();
        let mut parser = self.parser.lock();
        if parser.sync_deadline().is_some() {
            return Err(NotReady::SyncPending);
        }
        if !parser.mirror.tracker.is_idle() {
            return Err(NotReady::MidSequence);
        }
        let data = snapshot::encode(
            &snapshot::Source {
                term: &term,
                scroll_region: parser.cluster.scroll_region,
                active_charset: parser.cluster.active_charset,
                last_input: parser.cluster.last_input,
            },
            max_history_lines,
        );
        let stream = &mut parser.mirror;
        stream.alt_watch |= term.mode().contains(TermMode::ALT_SCREEN);
        let cursor = stream.cursor();
        Ok(MirrorSnapshot {
            epoch: cursor.epoch,
            seq: cursor.seq,
            cols: term.columns().min(usize::from(u16::MAX)) as u16,
            rows: term.screen_lines().min(usize::from(u16::MAX)) as u16,
            data,
        })
    }

    /// 屏幕摘要连同它对应的流位置(同一把锁里取,两者对得上)。
    ///
    /// 不要求解析器空闲:停在序列中间、同步块在攒、带着半截 UTF-8 时,这些字节在两端都还
    /// 没落进 grid,手机端应用到 `seq` 时看到的 grid 与这里一样。
    ///
    /// 跟踪器正扣着 OSC 52 的前缀(`ESC ]5` 这种,见 `tracker` 模块注释)时返回 `None`:
    /// 扣着的字节还没进日志,而桌面端可能已经在它们后面强制释放过一次同步块(标记也得等
    /// 前缀了结才进日志)—— 这时桌面端的 grid 跑在日志末尾前面,两边比不得。下一批字节
    /// 一到就了结,过一会儿再取。
    pub fn mirror_digest(&self) -> Option<MirrorDigest> {
        let term = self.term.lock();
        let parser = self.parser.lock();
        if parser.mirror.tracker.pending() > 0 {
            return None;
        }
        let cursor = parser.mirror.cursor();
        Some(MirrorDigest {
            epoch: cursor.epoch,
            seq: cursor.seq,
            digest: screen_digest(&term),
        })
    }

    /// 可视区文本 + 光标的摘要,见 [`screen_digest`]。手机端拿它与桌面端发来的比。
    pub fn screen_digest(&self) -> u64 {
        screen_digest(&self.term.lock())
    }

    /// 有同步块在攒就立刻放出来,不看到期没有。手机端收到带 `sync_release` 的 Data、应用完
    /// 之后调,与桌面端在同一个字节位置释放。
    pub fn force_release_sync(&self) -> SyncRelease {
        self.release_sync(None)
    }

    /// 手机端应用 Reset / Data 里的字节:直接进解析器,**不再过** kitty 预解析与 OSC 52
    /// 透传过滤器(也不做 OSC 7501 扫描)。
    ///
    /// 镜像日志记的是桌面端过滤**之后**的字节,再过一遍不只是多余:过滤器会把批尾的 `ESC`
    /// 扣到下一批(可能是 `ESC P` 的开头),而桌面端的 vte 早就见到了它 —— 手机端追平时就会
    /// 比桌面端慢半拍(比如半截 UTF-8 后面那个 `ESC` 该冒出来的 `�` 还没冒)。
    pub fn mirror_apply(&self, bytes: &[u8]) {
        if !bytes.is_empty() {
            self.advance_filtered(bytes);
        }
    }
}
