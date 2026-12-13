//! 按同步块的边界把一批字节切成几段喂 vte,让 vte 的结果与分批方式无关。
//!
//! 桌面端按 PTY 的读法分批、手机端按 Data 分批,同样的字节两端必须得到同样的屏幕。vte 0.15
//! 的同步块(DEC 2026)处理却与「一次 `advance` 带了哪些字节」有关:
//!
//! - 同步块里每次新来的字节,它**倒着**找完整的 BSU / ESU(`advance_sync_csi`):先看到的
//!   (位置靠后的)BSU 记下位置,再往前看到 ESU 就只放到那个 BSU 为止,BSU 连同后面的字节
//!   留在缓冲里接着攒。于是「ESU 与紧跟着的 BSU 在不在同一次调用里」决定了放出来的那段在
//!   哪儿截住:截口前面要是半截 UTF-8,一种分法里当场被 BSU 的 ESC 了结成 `�`,另一种分法里
//!   要等下一个同步块放完才了结,两端此刻的屏幕不一样(随机流用例抓到过);
//! - 攒满 2 MiB 溢出时,它先放出缓冲,再把**这一次调用剩下的字节**照常解析:溢出落在哪次
//!   调用、哪个字节上,取决于这一次带了多少字节。
//!
//! 逐字节喂没有这些问题(每次至多看到一个刚凑齐的 BSU / ESU,溢出总落在同一个字节上),而
//! 逐字节喂与分批方式无关。这里切出来的段与逐字节喂结果一样:每段至多含一个完整的 BSU / ESU、
//! 且正好结束在它末尾;同步块里的一段不跨过溢出的那个字节。认的是原样的字节样式,与 vte 一致
//! (它也只认 `ESC [ ? 2026 h/l` 原样,在 OSC 串里也认)。样式可以跨批次,所以记着上一批末尾
//! 已经对上了几个字节。
//!
//! 剩下一处:溢出的那个字节正好落在多字节字符中间时,溢出之后那次调用开头带着半截字符,
//! 撞上 vte 的半截 UTF-8 缺陷(见 `tracker` 模块注释),两端仍可能差一个字。要同步块攒够
//! 2 MiB 才会遇到,靠摘要发现、重拿快照。

/// vte 的同步缓冲上限(`vte::ansi::SYNC_BUFFER_SIZE`,私有常量,升级 vte 时对照):攒着的
/// 字节数加上这一次带来的达到 `SYNC_BUFFER_SIZE - 1` 就溢出。
const SYNC_BUFFER_SIZE: usize = 0x20_0000;

/// BSU / ESU 共同的前 7 个字节,第 8 个是 `h` / `l`。
const PREFIX: &[u8; 7] = b"\x1b[?2026";

/// 切段的状态:上一批末尾已经对上的 [`PREFIX`] 字节数。
#[derive(Default)]
pub(crate) struct SyncCut {
    matched: u8,
}

impl SyncCut {
    /// 这一次该喂 `bytes` 的前多少个字节(至少 1 个)。`in_sync`:vte 此刻在同步块里;
    /// `buffered`:同步缓冲里已经攒了多少字节。只在返回的这一段上推进状态。
    pub(crate) fn next(&mut self, bytes: &[u8], in_sync: bool, buffered: usize) -> usize {
        let mut limit = bytes.len();
        if in_sync {
            // 逐字节喂时,攒到 `SYNC_BUFFER_SIZE - 2` 个字节之后再来的那一个字节溢出。
            // 已经攒到了就照常喂:溢出之后剩下的字节都照常解析,与逐字节一样
            let room = (SYNC_BUFFER_SIZE - 2).saturating_sub(buffered);
            if room > 0 {
                limit = limit.min(room);
            }
        }
        let mut at = 0;
        while at < limit {
            if self.matched == 0 {
                match memchr::memchr(0x1b, &bytes[at..limit]) {
                    Some(offset) => at += offset,
                    None => return limit,
                }
            }
            let byte = bytes[at];
            at += 1;
            let matched = usize::from(self.matched);
            if matched == PREFIX.len() && (byte == b'h' || byte == b'l') {
                self.matched = 0;
                return at;
            }
            self.matched = if matched < PREFIX.len() && byte == PREFIX[matched] {
                self.matched + 1
            } else {
                u8::from(byte == 0x1b)
            };
        }
        limit
    }

    /// 换了新的解析器(SSH 接管两头):前面对上的半截样式作废。
    pub(crate) fn reset(&mut self) {
        self.matched = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 按 `SyncCut` 把 `bytes` 切成段(不在同步块里)。
    fn cuts(cut: &mut SyncCut, bytes: &[u8]) -> Vec<usize> {
        let mut out = Vec::new();
        let mut rest = bytes;
        while !rest.is_empty() {
            let n = cut.next(rest, false, 0);
            assert!(n > 0);
            out.push(n);
            rest = &rest[n..];
        }
        out
    }

    #[test]
    fn 每段结束在_bsu_esu_末尾() {
        let mut cut = SyncCut::default();
        let bytes = b"ab\x1b[?2026hcd\x1b[?2026l\x1b[?2026hx\x1b[?2025l\x1b[31m";
        assert_eq!(cuts(&mut cut, bytes), vec![10, 10, 8, 14]);
        // 只认原样:多了参数、换了模式号的都不算
        assert_eq!(cuts(&mut cut, b"\x1b[?2026;1h\x1b[?20266l"), vec![19]);
        // ESC 打断之后重新开始对
        assert_eq!(cuts(&mut cut, b"\x1b[?20\x1b[?2026l!"), vec![13, 1]);
    }

    #[test]
    fn 样式跨批次也认() {
        let bytes = b"xx\x1b[?2026lyy\x1b[?2026hzz";
        assert_eq!(cuts(&mut SyncCut::default(), bytes), vec![10, 10, 2]);
        // 任意切成两批:除了批次边界本身,段的结束位置与整批一样
        for split in 0..=bytes.len() {
            let mut cut = SyncCut::default();
            let mut ends = Vec::new();
            let mut base = 0;
            for part in [&bytes[..split], &bytes[split..]] {
                let mut end = base;
                for n in cuts(&mut cut, part) {
                    end += n;
                    ends.push(end);
                }
                base += part.len();
            }
            let mut expected = vec![10, 20, 22];
            if split > 0 && !expected.contains(&split) {
                expected.push(split);
                expected.sort_unstable();
            }
            assert_eq!(ends, expected, "切在 {split}");
        }
    }

    #[test]
    fn 同步块里不跨过溢出的那个字节() {
        let mut cut = SyncCut::default();
        let full = SYNC_BUFFER_SIZE - 2;
        assert_eq!(cut.next(b"abcdef", true, full - 4), 4);
        assert_eq!(cut.next(b"ef", true, full), 2, "已经攒满:照常喂");
        assert_eq!(cut.next(b"abcdef", false, full - 4), 6, "不在同步块里不管");
    }
}
