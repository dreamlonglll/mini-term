//! 镜像日志:按 seq 区间存「喂给 vte 的字节」,供流任务按 `(from_seq, max_bytes)` 读。
//!
//! # 为什么不是单纯的字节环
//!
//! seq 与字节不是一一对应的:剔除 OSC 52 留下的空洞占 seq 不占字节,同步块的强制释放
//! 占一个 seq、没有字节。所以日志是一串首尾相接的**段**,每段要么是字节(seq 与字节
//! 一一对应,可以从中间切开读)、要么是空洞、要么是一次释放。字节本身放在一个总量封顶
//! [`CAPACITY`] 的环里,装不下就从最老的一端挤掉,挤掉的部分再来读就是缺口(要重发快照)。
//!
//! 读到释放段就停在它后面并带上标记:手机端要在**同一个字节位置**调释放,不自己跑定时器。
//!
//! 段在流式输出里几乎总是只有一个(相邻的字节段合并),只有 OSC 52 与强制释放才切出新段;
//! 段数另有上限 [`MAX_SEGMENTS`],防病态输出把元数据撑大。

use std::collections::VecDeque;

use super::MirrorChunk;

/// 日志里最多存多少字节(设计文档 `MIRROR_LOG_CAPACITY`)。
pub(crate) const CAPACITY: usize = 4 * 1024 * 1024;

/// 段数上限。正常输出远到不了,满了照样从最老的一端挤。
const MAX_SEGMENTS: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Bytes,
    Gap,
    Release,
}

#[derive(Clone, Copy, Debug)]
struct Segment {
    /// 本段第一个序号。
    seq: u64,
    /// 本段占的序号数。
    len: u64,
    kind: Kind,
    /// 字节段第一个字节的绝对偏移(从日志建起算,只增不减)。
    offset: u64,
}

impl Segment {
    fn end(&self) -> u64 {
        self.seq + self.len
    }
}

/// 读一段日志的结论。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LogRead {
    Data(MirrorChunk),
    UpToDate,
    /// `from_seq` 已被挤出日志、早于日志建起,或者越过了末尾。
    Gap,
}

#[derive(Debug)]
pub(crate) struct Log {
    ring: VecDeque<u8>,
    /// `ring[0]` 的绝对偏移。
    ring_offset: u64,
    segments: VecDeque<Segment>,
    /// 最老的可读序号。
    start: u64,
    /// 下一个要写的序号。
    end: u64,
}

impl Log {
    /// 从 `seq` 起记。
    pub(crate) fn new(seq: u64) -> Self {
        Self {
            ring: VecDeque::new(),
            ring_offset: 0,
            segments: VecDeque::new(),
            start: seq,
            end: seq,
        }
    }

    #[cfg(test)]
    pub(crate) fn end(&self) -> u64 {
        self.end
    }

    #[cfg(test)]
    pub(crate) fn start(&self) -> u64 {
        self.start
    }

    fn push(&mut self, kind: Kind, len: u64) {
        let mergeable = kind != Kind::Release;
        match self.segments.back_mut() {
            Some(last) if mergeable && last.kind == kind => last.len += len,
            _ => self.segments.push_back(Segment {
                seq: self.end,
                len,
                kind,
                offset: self.ring_offset + self.ring.len() as u64,
            }),
        }
        self.end += len;
    }

    /// 挤掉最老的部分,直到字节总量与段数都回到上限以内。
    fn trim(&mut self) {
        while self.ring.len() > CAPACITY || self.segments.len() > MAX_SEGMENTS {
            let over_bytes = self.ring.len().saturating_sub(CAPACITY) as u64;
            let Some(front) = self.segments.front_mut() else {
                break;
            };
            if front.kind == Kind::Bytes && over_bytes > 0 && over_bytes < front.len {
                // 只挤掉这一段的开头
                self.ring.drain(..over_bytes as usize);
                self.ring_offset += over_bytes;
                front.seq += over_bytes;
                front.len -= over_bytes;
                front.offset += over_bytes;
            } else {
                if front.kind == Kind::Bytes {
                    self.ring.drain(..front.len as usize);
                    self.ring_offset += front.len;
                }
                self.segments.pop_front();
            }
            self.start = self.segments.front().map_or(self.end, |s| s.seq);
        }
    }

    /// 从 `from` 起读,字节至多 `max_bytes`(至少 1)。遇到释放就停在它后面。
    pub(crate) fn read(&self, from: u64, max_bytes: usize) -> LogRead {
        if from < self.start || from > self.end {
            return LogRead::Gap;
        }
        if from == self.end {
            return LogRead::UpToDate;
        }
        let max_bytes = max_bytes.max(1);
        let mut index = self.segments.partition_point(|s| s.end() <= from);
        let mut pos = from;
        let mut data = Vec::new();
        let mut sync_release = false;
        while let Some(segment) = self.segments.get(index) {
            let skip = pos - segment.seq;
            match segment.kind {
                Kind::Bytes => {
                    let room = (max_bytes - data.len()) as u64;
                    if room == 0 {
                        break;
                    }
                    let take = (segment.len - skip).min(room);
                    let at = (segment.offset + skip - self.ring_offset) as usize;
                    copy_out(&self.ring, at, take as usize, &mut data);
                    pos += take;
                    if pos < segment.end() {
                        break;
                    }
                }
                Kind::Gap => pos = segment.end(),
                Kind::Release => {
                    pos = segment.end();
                    sync_release = true;
                    break;
                }
            }
            index += 1;
        }
        LogRead::Data(MirrorChunk {
            seq: from,
            end_seq: pos,
            data,
            sync_release,
        })
    }
}

impl super::tracker::Sink for Log {
    fn bytes(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        self.push(Kind::Bytes, data.len() as u64);
        self.ring.extend(data);
        self.trim();
    }

    fn gap(&mut self, len: u64) {
        if len == 0 {
            return;
        }
        self.push(Kind::Gap, len);
        self.trim();
    }

    fn release(&mut self) {
        self.push(Kind::Release, 1);
        self.trim();
    }
}

/// 从环里拷出 `[at, at + len)`。环可能绕了一圈,分两截拷。
fn copy_out(ring: &VecDeque<u8>, at: usize, len: usize, out: &mut Vec<u8>) {
    let (head, tail) = ring.as_slices();
    let end = at + len;
    if end <= head.len() {
        out.extend_from_slice(&head[at..end]);
    } else if at >= head.len() {
        out.extend_from_slice(&tail[at - head.len()..end - head.len()]);
    } else {
        out.extend_from_slice(&head[at..]);
        out.extend_from_slice(&tail[..end - head.len()]);
    }
}

#[cfg(test)]
mod tests {
    use super::super::tracker::Sink;
    use super::*;

    fn data(read: LogRead) -> MirrorChunk {
        match read {
            LogRead::Data(chunk) => chunk,
            other => panic!("期望读到数据,实际 {other:?}"),
        }
    }

    #[test]
    fn 字节段按序号读且可以从中间切开() {
        let mut log = Log::new(100);
        log.bytes(b"hello");
        log.bytes(b" world");
        let chunk = data(log.read(100, 64));
        assert_eq!((chunk.seq, chunk.end_seq), (100, 111));
        assert_eq!(chunk.data, b"hello world");
        let chunk = data(log.read(103, 4));
        assert_eq!((chunk.seq, chunk.end_seq), (103, 107));
        assert_eq!(chunk.data, b"lo w");
        assert_eq!(log.read(111, 64), LogRead::UpToDate);
        assert_eq!(log.read(99, 64), LogRead::Gap, "早于日志建起");
        assert_eq!(log.read(112, 64), LogRead::Gap, "越过末尾");
    }

    #[test]
    fn 空洞推进序号不出字节() {
        let mut log = Log::new(0);
        log.bytes(b"ab");
        log.gap(5);
        log.bytes(b"cd");
        let chunk = data(log.read(0, 64));
        assert_eq!((chunk.end_seq, chunk.data.as_slice()), (9, &b"abcd"[..]));
        // 从空洞中间起读:剩下的空洞照样算进区间
        let chunk = data(log.read(4, 64));
        assert_eq!((chunk.seq, chunk.end_seq), (4, 9));
        assert_eq!(chunk.data, b"cd");
        // 只剩空洞的一段:没有字节,区间照样推进
        let mut log = Log::new(0);
        log.gap(3);
        let chunk = data(log.read(0, 64));
        assert_eq!((chunk.end_seq, chunk.data.len()), (3, 0));
    }

    #[test]
    fn 释放标记把读切开() {
        let mut log = Log::new(10);
        log.bytes(b"abc");
        log.release();
        log.bytes(b"def");
        let first = data(log.read(10, 64));
        assert_eq!((first.end_seq, first.data.as_slice()), (14, &b"abc"[..]));
        assert!(first.sync_release);
        let second = data(log.read(first.end_seq, 64));
        assert_eq!((second.seq, second.end_seq), (14, 17));
        assert_eq!(second.data, b"def");
        assert!(!second.sync_release);
        // 释放紧跟在读满的字节后面也一并带上(它不占字节)
        let full = data(log.read(10, 3));
        assert_eq!((full.end_seq, full.sync_release), (14, true));
        // 从释放本身起读:单独一条空数据带标记
        let mut log = Log::new(0);
        log.release();
        let only = data(log.read(0, 64));
        assert_eq!(
            (only.end_seq, only.data.len(), only.sync_release),
            (1, 0, true)
        );
    }

    #[test]
    fn 超过容量后最老的部分变成缺口() {
        let mut log = Log::new(0);
        let block = vec![b'x'; 1024 * 1024];
        for _ in 0..5 {
            log.bytes(&block);
        }
        let total = 5 * block.len() as u64;
        assert_eq!(log.end(), total);
        assert_eq!(log.start(), total - CAPACITY as u64);
        assert_eq!(log.read(0, 64), LogRead::Gap);
        assert_eq!(log.read(log.start() - 1, 64), LogRead::Gap);
        let chunk = data(log.read(log.start(), 16));
        assert_eq!(chunk.data, vec![b'x'; 16]);
        let tail = data(log.read(total - 3, 64));
        assert_eq!(tail.data, b"xxx");
    }

    #[test]
    fn 挤掉的段连同前面的空洞一起走() {
        let mut log = Log::new(0);
        log.gap(7);
        log.bytes(&vec![b'a'; CAPACITY]);
        assert_eq!(log.start(), 0, "刚好装满,不挤");
        log.bytes(b"b");
        assert_eq!(log.start(), 8, "空洞先走,再挤掉一个字节");
        let chunk = data(log.read(CAPACITY as u64 + 6, 64));
        assert_eq!(chunk.data, b"ab");
    }

    #[test]
    fn 环绕回头之后照样拷对() {
        let mut log = Log::new(0);
        let mut expected = Vec::new();
        for round in 0..20u8 {
            let piece = vec![round; 700 * 1024];
            log.bytes(&piece);
            expected.extend_from_slice(&piece);
        }
        let start = log.start();
        let mut pos = start;
        let mut got = Vec::new();
        while let LogRead::Data(chunk) = log.read(pos, 333_333) {
            got.extend_from_slice(&chunk.data);
            pos = chunk.end_seq;
        }
        assert_eq!(got.as_slice(), &expected[start as usize..]);
    }
}
