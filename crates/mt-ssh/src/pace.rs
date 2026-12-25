//! 终端那条连接上收发文件时的在途窗口:按排队时延伸缩,给终端让路。
//!
//! 文件与终端挤在同一条 TCP 连接上,先排进去的先走。固定 1 MiB 在途时,512 KB/s 的链路上一个
//! 按键要等前面的 1 MiB 传完,回显慢 1～2 秒(实测);窗口定小了,高延迟的快链路又喂不饱。所以
//! 按「请求发出 → 应答回来」的耗时来调(思路同 TCP Vegas / LEDBAT):
//!
//! - 耗时减去近来的最小值 ≈ 在队伍里等了多久。上限 [`QUEUE_LIMIT`] 取 LEDBAT 的目标值;
//! - 起步时回来多少就多放多少(一个往返翻一番),头一次排起队就减半、改成每轮加一块;
//! - 之后按轮判:一整窗的请求里**连最快的那个**都等过了上限,才是真有一支队伍,减半。单个请求
//!   慢一下(无线网抖动)不算;
//! - 最小值只看最近两段 [`FLOOR_SPAN`]:换了网络、路变远以后,旧的低值不会一直把正常耗时误判成
//!   排队。底值涨上去之后重新按起步的快档加;
//! - 一块的大小是窗口的四分之一:链路很慢时按键也只等在几小块后面,快了再用大块省往返。
//!
//! 队伍封得住:底值会被自己排的队抬高,但每次减半都让它看到一半长的队,所以至多抬到
//! [`QUEUE_LIMIT`],队伍大致不超过它的两三倍(单测里有模拟)。

use std::time::{Duration, Instant};

/// 每个请求的数据量在这两头之间。上限是任何服务器都收得下的 32 KiB(SFTP 草案的下限)。
const MIN_CHUNK: f64 = 4.0 * 1024.0;
pub(crate) const MAX_CHUNK: u32 = 32 * 1024;
/// 与会话池那条固定窗口同样封顶。
const MAX_WINDOW: f64 = 1024.0 * 1024.0;
const START_WINDOW: f64 = 32.0 * 1024.0;
/// 排队超过这么久就算挤到终端了。
const QUEUE_LIMIT: Duration = Duration::from_millis(100);
const FLOOR_SPAN: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub(crate) struct Pace {
    /// 在途字节数的上限。
    window: f64,
    /// 起步(或底值涨了之后重新探)的快档。
    probing: bool,
    /// 上一段与这一段各自的最小耗时。
    previous_floor: Option<Duration>,
    current_floor: Option<Duration>,
    span_started: Instant,
    /// 这一轮从什么时候算起:更早发出的请求量到的还是减窗之前的队伍。
    round_started: Instant,
    round_fastest: Duration,
    round_bytes: f64,
}

impl Pace {
    pub fn new(now: Instant) -> Self {
        Self {
            window: START_WINDOW,
            probing: true,
            previous_floor: None,
            current_floor: None,
            span_started: now,
            round_started: now,
            round_fastest: Duration::MAX,
            round_bytes: 0.0,
        }
    }

    /// 已有 `in_flight` 字节在途时,还能不能再发一个、发多大。什么都没在途时总能发一个。
    pub fn admit(&self, in_flight: u64) -> Option<u32> {
        let chunk = self.chunk();
        (in_flight == 0 || in_flight as f64 + chunk <= self.window).then_some(chunk as u32)
    }

    fn chunk(&self) -> f64 {
        let quarter = self.window / 4.0;
        ((quarter / MIN_CHUNK).floor() * MIN_CHUNK).clamp(MIN_CHUNK, f64::from(MAX_CHUNK))
    }

    /// 一个在 `issued` 发出、收发 `bytes` 字节的请求在 `now` 有了应答。
    pub fn answered(&mut self, issued: Instant, now: Instant, bytes: usize) {
        let took = now.saturating_duration_since(issued);
        self.note_floor(took, now);
        if issued < self.round_started {
            return;
        }
        let limit = self.floor().unwrap_or(took) + QUEUE_LIMIT;
        self.round_fastest = self.round_fastest.min(took);
        self.round_bytes += bytes as f64;
        if self.probing {
            if took > limit {
                self.probing = false;
                self.shrink(now);
            } else {
                self.window = (self.window + bytes as f64).min(MAX_WINDOW);
            }
        } else if self.round_bytes >= self.window {
            if self.round_fastest > limit {
                self.shrink(now);
            } else {
                self.window = (self.window + self.chunk()).min(MAX_WINDOW);
                self.start_round(now);
            }
        }
    }

    fn shrink(&mut self, now: Instant) {
        self.window = (self.window / 2.0).max(MIN_CHUNK);
        self.start_round(now);
    }

    fn start_round(&mut self, now: Instant) {
        self.round_started = now;
        self.round_fastest = Duration::MAX;
        self.round_bytes = 0.0;
    }

    fn floor(&self) -> Option<Duration> {
        self.previous_floor
            .into_iter()
            .chain(self.current_floor)
            .min()
    }

    fn note_floor(&mut self, took: Duration, now: Instant) {
        if now.saturating_duration_since(self.span_started) < FLOOR_SPAN {
            self.current_floor = Some(self.current_floor.map_or(took, |floor| floor.min(took)));
            return;
        }
        let before = self.floor();
        self.previous_floor = self.current_floor.replace(took);
        self.span_started = now;
        let risen = before
            .zip(self.floor())
            .is_some_and(|(before, floor)| floor > before + QUEUE_LIMIT);
        self.probing |= risen;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// 一条瓶颈链路:请求排成一队按带宽发,发完再走一个往返。
    struct Link {
        bytes_per_sec: f64,
        round_trip: Duration,
    }

    /// 虚拟时间里传 `total` 这么久。返回 `(吞吐, 过了 settled 之后队伍最长多久)`;`link` 按经过的
    /// 时间给出此刻的链路。
    fn simulate(
        total: Duration,
        settled: Duration,
        link: impl Fn(Duration) -> Link,
    ) -> (f64, Duration) {
        let start = Instant::now();
        let mut now = start;
        let mut pace = Pace::new(now);
        let mut busy_until = now;
        let mut in_flight: VecDeque<(Instant, Instant, u32)> = VecDeque::new();
        let (mut sent, mut longest) = (0.0, Duration::ZERO);
        while now - start < total {
            let Link {
                bytes_per_sec,
                round_trip,
            } = link(now - start);
            while let Some(chunk) =
                pace.admit(in_flight.iter().map(|(.., chunk)| u64::from(*chunk)).sum())
            {
                busy_until =
                    busy_until.max(now) + Duration::from_secs_f64(f64::from(chunk) / bytes_per_sec);
                in_flight.push_back((now, busy_until + round_trip, chunk));
            }
            if now - start >= settled {
                longest = longest.max(busy_until - now);
            }
            let (issued, done, chunk) = in_flight.pop_front().unwrap();
            now = now.max(done);
            if now - start >= settled {
                sent += f64::from(chunk);
            }
            pace.answered(issued, now, chunk as usize);
        }
        (sent / (total - settled).as_secs_f64(), longest)
    }

    #[test]
    fn 从慢到快_队伍都短_带宽都用满() {
        // (带宽 KB/s, 往返 ms, 队伍至多多久 ms)
        for (rate, round_trip, limit) in [
            (32, 100, 450),
            (64, 100, 300),
            (128, 50, 300),
            (512, 30, 300),
            (512, 200, 300),
            (1_500, 80, 300),
            (4_000, 10, 300),
            (10_000, 100, 300),
            (20_000, 40, 300),
        ] {
            let bytes_per_sec = f64::from(rate) * 1e3;
            let (throughput, longest) =
                simulate(Duration::from_secs(60), Duration::from_secs(5), |_| Link {
                    bytes_per_sec,
                    round_trip: Duration::from_millis(round_trip),
                });
            assert!(
                longest <= Duration::from_millis(limit),
                "{rate} KB/s、往返 {round_trip} ms:排了 {longest:?}"
            );
            assert!(
                throughput >= 0.9 * bytes_per_sec,
                "{rate} KB/s、往返 {round_trip} ms:只跑出 {throughput:.0} B/s"
            );
        }
    }

    #[test]
    fn 路变远之后不会一直缩着() {
        let (throughput, _) = simulate(Duration::from_secs(60), Duration::from_secs(25), |at| {
            let far = at >= Duration::from_secs(10);
            Link {
                bytes_per_sec: 10e6,
                round_trip: Duration::from_millis(if far { 400 } else { 50 }),
            }
        });
        // 1 MiB 封顶、往返 400 ms,最多约 2.6 MB/s
        assert!(throughput >= 2.0e6, "只跑出 {throughput:.0} B/s");
    }

    #[test]
    fn 偶尔慢一下不减窗() {
        let mut now = Instant::now();
        let mut pace = Pace::new(now);
        // 每七个请求里有一个慢 300 ms
        for i in 0..4000u32 {
            let took = if i % 7 == 6 { 350 } else { 50 };
            now += Duration::from_millis(5);
            let issued = now - Duration::from_millis(took);
            pace.answered(issued, now, MAX_CHUNK as usize);
        }
        assert_eq!(pace.window, MAX_WINDOW);
    }
}
