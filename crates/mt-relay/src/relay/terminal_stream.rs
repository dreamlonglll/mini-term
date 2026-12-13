//! 移动端流式终端推送任务（issue #116，设计见 `docs/plans/2026-12-13-mobile-terminal-stream.md` §4）。
//!
//! 与旧整屏快照任务（[`super::terminal_screen_task`]）并列：
//! - 订阅时经 [`AcquireGuard`] 对宿主 PTY 做引用计数 `acquire` / `release`（退出 / 取消 / 切换 PTY 时 RAII 释放）；
//! - 支持携带 `resume` 游标续传：epoch 一致且日志可读则直接发增量 `TerminalStreamData`，否则拍快照发 `TerminalStreamReset`；
//! - 合批（50ms / 64 KiB）+ 滑动窗口流控（512 KiB / 32 条在途消息），防止撑爆中转 256 帧出站队列；
//! - 日志 Gap 或 epoch 变更（连续 resize 静默 200ms、等在途排空至多 2s）后重发 `TerminalStreamReset`；
//! - 安静期（≥ 500ms 无新字节且在途清空）发一次 `TerminalStreamDigest` 供手机端检测分叉；
//! - 处理 `TerminalScroll` 转发到宿主并回 `CommandReceipt`。

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use mt_relay_protocol::{CommandFailReason, DesktopToRelay, TerminalStreamCursor};
use tokio::sync::{Notify, mpsc, watch};

use super::MobileRelayManager;
use crate::host::{HostStreamRead, RelayHost};

/// 有新字节时的合批间隔。
pub(super) const STREAM_BATCH_INTERVAL: Duration = Duration::from_millis(50);

/// 单条 `TerminalStreamData` 允许携带的原始字节上限（base64 后约 85 KiB，远低于中转帧预算）。
pub(super) const STREAM_MAX_CHUNK: usize = 64 * 1024;

/// 未确认原始字节窗口上限（超过则停发等 `TerminalStreamAck`）。
pub(super) const STREAM_WINDOW: usize = 512 * 1024;

/// 未确认 `TerminalStreamData` 消息条数上限（中转出站队列 256 帧，留足控制消息余量）。
pub(super) const STREAM_MAX_INFLIGHT_MSGS: usize = 32;

/// 快照返回 `NotReady` 时的重试间隔。
pub(super) const SNAPSHOT_RETRY_INTERVAL: Duration = Duration::from_millis(50);

/// epoch 连续变化（例如拖动分隔条连续 resize）最后一次变化后的静默等待期。
pub(super) const EPOCH_SETTLE_DELAY: Duration = Duration::from_millis(200);

/// 准备发 Reset 时等待旧 epoch 在途消息确认完的最长时限。
pub(super) const RESET_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

/// 安静期多长后发一次 `TerminalStreamDigest`。
pub(super) const DIGEST_QUIET_INTERVAL: Duration = Duration::from_millis(500);

/// 流任务各定时参数（生产恒用 [`StreamTiming::DEFAULT`]，单测可缩短以免空等）。
#[derive(Debug, Clone, Copy)]
pub(super) struct StreamTiming {
    pub batch_interval: Duration,
    pub snapshot_retry: Duration,
    pub epoch_settle: Duration,
    pub reset_drain_timeout: Duration,
    pub digest_quiet: Duration,
    pub max_chunk: usize,
    pub window_bytes: usize,
    pub max_inflight_msgs: usize,
}

impl StreamTiming {
    pub const DEFAULT: Self = Self {
        batch_interval: STREAM_BATCH_INTERVAL,
        snapshot_retry: SNAPSHOT_RETRY_INTERVAL,
        epoch_settle: EPOCH_SETTLE_DELAY,
        reset_drain_timeout: RESET_DRAIN_TIMEOUT,
        digest_quiet: DIGEST_QUIET_INTERVAL,
        max_chunk: STREAM_MAX_CHUNK,
        window_bytes: STREAM_WINDOW,
        max_inflight_msgs: STREAM_MAX_INFLIGHT_MSGS,
    };
}

/// 一条流式终端订阅的控制句柄。
pub(super) struct TerminalStreamSub {
    pub cancel_tx: watch::Sender<bool>,
    pub kick: Arc<Notify>,
    pub ack_tx: mpsc::UnboundedSender<(u64, u64)>,
}

/// 宿主镜像日志引用计数的 RAII 守卫：任务退出、被取消、或 pane 更换 PTY 时自动配对 release。
struct AcquireGuard {
    host: Arc<dyn RelayHost>,
    pty_id: Option<u32>,
}

impl AcquireGuard {
    fn new(host: Arc<dyn RelayHost>) -> Self {
        Self { host, pty_id: None }
    }

    /// 切换到 `next_pty`；若 PTY 发生变化返回 `true`。
    fn sync(&mut self, next_pty: Option<u32>) -> bool {
        if self.pty_id == next_pty {
            return false;
        }
        if let Some(old) = self.pty_id.take() {
            self.host.terminal_stream_release(old);
        }
        if let Some(pty) = next_pty
            && self.host.terminal_stream_acquire(pty)
        {
            self.pty_id = Some(pty);
        }
        true
    }

    fn pty_id(&self) -> Option<u32> {
        self.pty_id
    }
}

impl Drop for AcquireGuard {
    fn drop(&mut self) {
        if let Some(old) = self.pty_id.take() {
            self.host.terminal_stream_release(old);
        }
    }
}

struct InflightChunk {
    end_seq: u64,
    raw_bytes: usize,
}

/// 滑动窗口跟踪：记录单个 epoch 尚未收到 `TerminalStreamAck` 的 `TerminalStreamData` 帧。
#[derive(Default)]
struct InflightWindow {
    epoch: u64,
    chunks: VecDeque<InflightChunk>,
    bytes: usize,
}

impl InflightWindow {
    fn reset(&mut self, epoch: u64) {
        self.epoch = epoch;
        self.chunks.clear();
        self.bytes = 0;
    }

    fn push(&mut self, epoch: u64, end_seq: u64, raw_bytes: usize) {
        if self.epoch != epoch {
            self.reset(epoch);
        }
        self.chunks.push_back(InflightChunk { end_seq, raw_bytes });
        self.bytes += raw_bytes;
    }

    fn ack(&mut self, epoch: u64, seq: u64) -> bool {
        if self.epoch != epoch {
            return false;
        }
        let mut released = false;
        while let Some(front) = self.chunks.front() {
            if front.end_seq <= seq {
                let c = self.chunks.pop_front().unwrap();
                self.bytes = self.bytes.saturating_sub(c.raw_bytes);
                released = true;
            } else {
                break;
            }
        }
        released
    }

    fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }

    fn has_room(&self, timing: &StreamTiming) -> bool {
        self.bytes < timing.window_bytes && self.chunks.len() < timing.max_inflight_msgs
    }
}

enum Phase {
    /// 等待拍快照并发送 `TerminalStreamReset`。
    NeedReset {
        /// epoch 连续变化时的静默截止时刻；首次订阅或纯 Gap 时为 `None`（不延迟）。
        settle_until: Option<Instant>,
        /// 等待旧 epoch 在途消息排空的最晚时刻；无在途时为 `None`。
        drain_deadline: Option<Instant>,
        /// 最近一次观察到的 `cursor.epoch`，用于检测连续 resize 刷新 `settle_until`。
        observed_epoch: Option<u64>,
    },
    /// 正常增量流式发送。
    Streaming {
        epoch: u64,
        next_seq: u64,
        /// 最近一次发出 Reset 或 Data 的时刻（用于安静期计算）。
        last_activity: Instant,
        /// 上一次发出的摘要对应的 `(epoch, seq)`，防止安静期重复发送。
        last_digest_sent: Option<(u64, u64)>,
    },
}

fn drain_acks(ack_rx: &mut mpsc::UnboundedReceiver<(u64, u64)>, inflight: &mut InflightWindow) {
    while let Ok((epoch, seq)) = ack_rx.try_recv() {
        inflight.ack(epoch, seq);
    }
}

/// 单个 pane 的流式终端推送主循环。
pub(super) async fn terminal_stream_task(
    manager: Arc<MobileRelayManager>,
    pane_id: String,
    resume: Option<TerminalStreamCursor>,
    kick: Arc<Notify>,
    mut ack_rx: mpsc::UnboundedReceiver<(u64, u64)>,
    mut cancel_rx: watch::Receiver<bool>,
) {
    let timing = manager.stream_timing;
    let mut guard = AcquireGuard::new(Arc::clone(&manager.host));
    let mut inflight = InflightWindow::default();

    // 首次绑定 PTY 与 resume 判定
    let initial_pty = manager.pane_ptys.lock().get(&pane_id).copied();
    guard.sync(initial_pty);
    let mut phase = match (guard.pty_id(), resume) {
        (Some(pty_id), Some(cursor)) => match manager.host.terminal_stream_cursor(pty_id) {
            Some(cur) if cur.epoch == cursor.epoch && cursor.seq <= cur.seq => {
                inflight.reset(cursor.epoch);
                Phase::Streaming {
                    epoch: cursor.epoch,
                    next_seq: cursor.seq,
                    last_activity: Instant::now(),
                    last_digest_sent: None,
                }
            }
            cur => Phase::NeedReset {
                settle_until: None,
                drain_deadline: None,
                observed_epoch: cur.map(|c| c.epoch),
            },
        },
        (Some(pty_id), None) => Phase::NeedReset {
            settle_until: None,
            drain_deadline: None,
            observed_epoch: manager.host.terminal_stream_cursor(pty_id).map(|c| c.epoch),
        },
        (None, _) => Phase::NeedReset {
            settle_until: None,
            drain_deadline: None,
            observed_epoch: None,
        },
    };

    loop {
        if *cancel_rx.borrow() {
            return;
        }
        drain_acks(&mut ack_rx, &mut inflight);

        // 检查 pane 是否切换了 PTY（如重连换新终端）
        let current_pty = manager.pane_ptys.lock().get(&pane_id).copied();
        if guard.sync(current_pty) {
            inflight.reset(0);
            let observed = guard
                .pty_id()
                .and_then(|pty| manager.host.terminal_stream_cursor(pty))
                .map(|c| c.epoch);
            phase = Phase::NeedReset {
                settle_until: None,
                drain_deadline: None,
                observed_epoch: observed,
            };
        }

        let Some(pty_id) = guard.pty_id() else {
            // 当前尚无可用 PTY，等一下再查
            tokio::select! {
                _ = tokio::time::sleep(timing.batch_interval) => {}
                _ = kick.notified() => {}
                _ = cancel_rx.changed() => return,
            }
            continue;
        };

        let now = Instant::now();
        let wait_duration = match &mut phase {
            Phase::NeedReset {
                settle_until,
                drain_deadline,
                observed_epoch,
            } => {
                if let Some(cur) = manager.host.terminal_stream_cursor(pty_id)
                    && *observed_epoch != Some(cur.epoch)
                {
                    let had_observed = observed_epoch.is_some();
                    *observed_epoch = Some(cur.epoch);
                    // 等待期间又发生了新的 epoch 变动（连环 resize）：刷新 200ms 静默期
                    if had_observed || settle_until.is_some() {
                        *settle_until = Some(now + timing.epoch_settle);
                    }
                }

                let settled = settle_until.is_none_or(|t| now >= t);
                let drained = inflight.is_empty() || drain_deadline.is_none_or(|t| now >= t);
                if settled && drained {
                    match manager.host.terminal_stream_snapshot(pty_id) {
                        Some(Ok(snap)) => {
                            inflight.reset(snap.epoch);
                            let data = BASE64_STANDARD.encode(&snap.data);
                            let _ = manager.send(DesktopToRelay::TerminalStreamReset {
                                pane_id: pane_id.clone(),
                                epoch: snap.epoch,
                                seq: snap.seq,
                                cols: snap.cols,
                                rows: snap.rows,
                                data,
                            });
                            phase = Phase::Streaming {
                                epoch: snap.epoch,
                                next_seq: snap.seq,
                                last_activity: Instant::now(),
                                last_digest_sent: None,
                            };
                            timing.batch_interval
                        }
                        Some(Err(_not_ready)) => timing.snapshot_retry,
                        None => timing.batch_interval,
                    }
                } else {
                    let mut wait = timing.batch_interval;
                    if let Some(t) = *settle_until {
                        wait = wait.min(t.saturating_duration_since(now));
                    }
                    if !inflight.is_empty()
                        && let Some(t) = *drain_deadline
                    {
                        wait = wait.min(t.saturating_duration_since(now));
                    }
                    wait.max(Duration::from_millis(1))
                }
            }

            Phase::Streaming {
                epoch,
                next_seq,
                last_activity,
                last_digest_sent,
            } => {
                let cur = manager.host.terminal_stream_cursor(pty_id);
                if let Some(cur) = cur
                    && cur.epoch != *epoch
                {
                    let drain_deadline =
                        (!inflight.is_empty()).then_some(now + timing.reset_drain_timeout);
                    phase = Phase::NeedReset {
                        settle_until: Some(now + timing.epoch_settle),
                        drain_deadline,
                        observed_epoch: Some(cur.epoch),
                    };
                    continue;
                }

                let mut transition_reset: Option<Phase> = None;
                let mut sent_any = false;

                while inflight.has_room(&timing) {
                    match manager.host.terminal_stream_read(
                        pty_id,
                        *epoch,
                        *next_seq,
                        timing.max_chunk,
                    ) {
                        HostStreamRead::Data(chunk) => {
                            let raw_len = chunk.bytes.len();
                            let sync_release = chunk.sync_release;
                            let end_seq = chunk.end_seq;
                            let data = BASE64_STANDARD.encode(&chunk.bytes);
                            let _ = manager.send(DesktopToRelay::TerminalStreamData {
                                pane_id: pane_id.clone(),
                                epoch: *epoch,
                                seq: chunk.seq,
                                end_seq,
                                data,
                                sync_release,
                            });
                            inflight.push(*epoch, end_seq, raw_len);
                            *next_seq = end_seq;
                            *last_activity = Instant::now();
                            sent_any = true;
                            // 还有满块或同步释放切口则继续把当前窗口内积压的块发出去，
                            // 否则退出等下一拍 50ms 合批
                            if raw_len < timing.max_chunk && !sync_release {
                                break;
                            }
                        }
                        HostStreamRead::UpToDate => break,
                        HostStreamRead::NeedReset => {
                            let latest = manager.host.terminal_stream_cursor(pty_id);
                            let epoch_changed = latest.is_some_and(|c| c.epoch != *epoch);
                            let drain_deadline =
                                (!inflight.is_empty()).then_some(now + timing.reset_drain_timeout);
                            transition_reset = Some(Phase::NeedReset {
                                settle_until: epoch_changed.then_some(now + timing.epoch_settle),
                                drain_deadline,
                                observed_epoch: latest.map(|c| c.epoch),
                            });
                            break;
                        }
                    }
                }

                if let Some(next_phase) = transition_reset {
                    phase = next_phase;
                    // 若无需静默也无在途待排空（如 resume 游标已过期被挤出日志），立刻拍快照
                    continue;
                }

                // 安静期检查：本轮无新数据、在途已全部确认、超过 digest_quiet 且该位置尚未发过摘要
                if !sent_any
                    && inflight.is_empty()
                    && *last_digest_sent != Some((*epoch, *next_seq))
                    && now.duration_since(*last_activity) >= timing.digest_quiet
                    && let Some(d) = manager.host.terminal_stream_digest(pty_id)
                    && d.epoch == *epoch
                    && d.seq == *next_seq
                {
                    let _ = manager.send(DesktopToRelay::TerminalStreamDigest {
                        pane_id: pane_id.clone(),
                        epoch: d.epoch,
                        seq: d.seq,
                        digest: format!("{:016x}", d.digest),
                    });
                    *last_digest_sent = Some((d.epoch, d.seq));
                }

                timing.batch_interval
            }
        };

        tokio::select! {
            _ = tokio::time::sleep(wait_duration) => {}
            _ = kick.notified() => {}
            ack = ack_rx.recv() => {
                if let Some((epoch, seq)) = ack {
                    inflight.ack(epoch, seq);
                }
            }
            _ = cancel_rx.changed() => return,
        }
    }
}

/// 处理移动端在 alt screen 下的滑动转发：校验非 GUI 会话且存在活 PTY，
/// 交宿主按权威模式位编码写入 PTY，回发 `CommandReceipt` 并立即唤醒流任务。
pub(super) fn handle_terminal_scroll(
    manager: &Arc<MobileRelayManager>,
    pane_id: String,
    command_id: String,
    lines: i32,
) {
    if manager.pane_is_agent.lock().contains(&pane_id) {
        manager.send_command_receipt(pane_id, command_id, Err(CommandFailReason::NotSupported));
        return;
    }
    let result = match manager.pane_ptys.lock().get(&pane_id).copied() {
        Some(pty_id) => manager.host.terminal_scroll(pty_id, lines),
        None => Err(CommandFailReason::PaneNotFound),
    };
    if result.is_ok() {
        manager.kick_terminal(&pane_id);
    }
    manager.send_command_receipt(pane_id, command_id, result);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{
        AiLauncher, HookSessionId, HostStreamChunk, HostStreamCursor, HostStreamDigest,
        HostStreamNotReady, HostStreamSnapshot, RelayEvents, RelayProject,
    };
    use crate::relay::{
        MobileRelayStatusPayload, RenamePanePayload, StartSessionPayload, SyncPane, SyncProject,
    };
    use parking_lot::Mutex;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::SystemTime;

    struct DummyEvents;
    impl RelayEvents for DummyEvents {
        fn status_changed(&self, _: MobileRelayStatusPayload) {}
        fn pairing_code(&self, _: String) {}
        fn rename_pane(&self, _: RenamePanePayload) {}
        fn start_session(&self, _: StartSessionPayload) {}
    }

    struct FakeStreamPty {
        epoch: u64,
        /// 日志起点与字节（简化：每个字节占 1 序号）
        base_seq: u64,
        bytes: Vec<u8>,
        /// 若设置了，在读到该位置时附加 `sync_release: true`
        sync_release_at: Option<u64>,
        not_ready_remaining: usize,
        snapshot_data: Vec<u8>,
        cols: u16,
        rows: u16,
        digest: Option<u64>,
        acquired: usize,
        acquire_calls: usize,
        release_calls: usize,
        scrolls: Vec<i32>,
    }

    impl FakeStreamPty {
        fn new(epoch: u64) -> Self {
            Self {
                epoch,
                base_seq: 0,
                bytes: Vec::new(),
                sync_release_at: None,
                not_ready_remaining: 0,
                snapshot_data: b"SNAP".to_vec(),
                cols: 80,
                rows: 24,
                digest: Some(0x0123_4567_89ab_cdef),
                acquired: 0,
                acquire_calls: 0,
                release_calls: 0,
                scrolls: Vec::new(),
            }
        }

        fn end_seq(&self) -> u64 {
            self.base_seq + self.bytes.len() as u64
        }

        fn push(&mut self, data: &[u8]) {
            self.bytes.extend_from_slice(data);
        }
    }

    struct FakeHost {
        ptys: Mutex<HashMap<u32, FakeStreamPty>>,
        snapshot_calls: AtomicUsize,
    }

    impl FakeHost {
        fn new(pty_id: u32, pty: FakeStreamPty) -> Self {
            let mut map = HashMap::new();
            map.insert(pty_id, pty);
            Self {
                ptys: Mutex::new(map),
                snapshot_calls: AtomicUsize::new(0),
            }
        }
    }

    impl RelayHost for FakeHost {
        fn launchers(&self) -> Vec<AiLauncher> {
            vec![]
        }
        fn project(&self, _: &str) -> Option<RelayProject> {
            None
        }
        fn write_pty(&self, _: u32, _: String) -> Result<(), String> {
            Ok(())
        }
        fn hook_session(&self, _: u32) -> Option<HookSessionId> {
            None
        }
        fn ai_session_agent(&self, _: u32) -> Option<String> {
            None
        }
        fn ai_session_started_at(&self, _: u32) -> Option<SystemTime> {
            None
        }

        fn terminal_stream_acquire(&self, pty_id: u32) -> bool {
            let mut map = self.ptys.lock();
            let Some(pty) = map.get_mut(&pty_id) else {
                return false;
            };
            pty.acquired += 1;
            pty.acquire_calls += 1;
            true
        }

        fn terminal_stream_release(&self, pty_id: u32) {
            if let Some(pty) = self.ptys.lock().get_mut(&pty_id) {
                pty.acquired = pty.acquired.saturating_sub(1);
                pty.release_calls += 1;
            }
        }

        fn terminal_stream_cursor(&self, pty_id: u32) -> Option<HostStreamCursor> {
            let map = self.ptys.lock();
            let pty = map.get(&pty_id)?;
            Some(HostStreamCursor {
                epoch: pty.epoch,
                seq: pty.end_seq(),
            })
        }

        fn terminal_stream_snapshot(
            &self,
            pty_id: u32,
        ) -> Option<Result<HostStreamSnapshot, HostStreamNotReady>> {
            self.snapshot_calls.fetch_add(1, Ordering::Relaxed);
            let mut map = self.ptys.lock();
            let pty = map.get_mut(&pty_id)?;
            if pty.not_ready_remaining > 0 {
                pty.not_ready_remaining -= 1;
                return Some(Err(HostStreamNotReady));
            }
            Some(Ok(HostStreamSnapshot {
                epoch: pty.epoch,
                seq: pty.end_seq(),
                cols: pty.cols,
                rows: pty.rows,
                data: pty.snapshot_data.clone(),
            }))
        }

        fn terminal_stream_read(
            &self,
            pty_id: u32,
            epoch: u64,
            from_seq: u64,
            max_bytes: usize,
        ) -> HostStreamRead {
            let map = self.ptys.lock();
            let Some(pty) = map.get(&pty_id) else {
                return HostStreamRead::NeedReset;
            };
            if pty.epoch != epoch {
                return HostStreamRead::NeedReset;
            }
            if from_seq < pty.base_seq || from_seq > pty.end_seq() {
                return HostStreamRead::NeedReset;
            }
            if from_seq == pty.end_seq() {
                return HostStreamRead::UpToDate;
            }
            let offset = (from_seq - pty.base_seq) as usize;
            let mut take = (pty.bytes.len() - offset).min(max_bytes);
            let mut sync_release = false;
            if let Some(sr) = pty.sync_release_at
                && sr > from_seq
                && sr <= from_seq + take as u64
            {
                take = (sr - from_seq) as usize;
                sync_release = true;
            }
            let end_seq = from_seq + take as u64;
            HostStreamRead::Data(HostStreamChunk {
                seq: from_seq,
                end_seq,
                bytes: pty.bytes[offset..offset + take].to_vec(),
                sync_release,
            })
        }

        fn terminal_stream_digest(&self, pty_id: u32) -> Option<HostStreamDigest> {
            let map = self.ptys.lock();
            let pty = map.get(&pty_id)?;
            let digest = pty.digest?;
            Some(HostStreamDigest {
                epoch: pty.epoch,
                seq: pty.end_seq(),
                digest,
            })
        }

        fn terminal_scroll(&self, pty_id: u32, lines: i32) -> Result<(), CommandFailReason> {
            let mut map = self.ptys.lock();
            let pty = map
                .get_mut(&pty_id)
                .ok_or(CommandFailReason::PaneNotFound)?;
            pty.scrolls.push(lines);
            Ok(())
        }
    }

    fn fast_timing() -> StreamTiming {
        StreamTiming {
            batch_interval: Duration::from_millis(10),
            snapshot_retry: Duration::from_millis(10),
            epoch_settle: Duration::from_millis(60),
            reset_drain_timeout: Duration::from_millis(120),
            digest_quiet: Duration::from_millis(50),
            max_chunk: 8,
            window_bytes: 16,
            max_inflight_msgs: 2,
        }
    }

    async fn setup(
        host: Arc<FakeHost>,
        timing: StreamTiming,
    ) -> (
        Arc<MobileRelayManager>,
        mpsc::UnboundedReceiver<DesktopToRelay>,
    ) {
        let mut mgr = MobileRelayManager::with_runtime(
            host,
            Arc::new(DummyEvents),
            tokio::runtime::Handle::current(),
        );
        mgr.stream_timing = timing;
        let mgr = Arc::new(mgr);
        let (tx, rx) = mpsc::unbounded_channel();
        *mgr.outbound.lock() = Some(tx);
        mgr.update_sessions(vec![SyncProject {
            project_id: "proj-1".into(),
            name: "Demo".into(),
            path: "/tmp/demo".into(),
            ssh_connection_id: None,
            group_path: vec![],
            panes: vec![SyncPane {
                pane_id: "pane-1".into(),
                title: "claude".into(),
                status: "ai-idle".into(),
                pty_id: Some(10),
                needs_attention: false,
                done_seq: 0,
                session_kind: None,
                driver: None,
            }],
        }]);
        (mgr, rx)
    }

    async fn recv_msg(rx: &mut mpsc::UnboundedReceiver<DesktopToRelay>) -> DesktopToRelay {
        loop {
            let msg = tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .expect("timed out waiting for outbound message")
                .expect("channel closed");
            // 跳过结构同步增量
            if matches!(msg, DesktopToRelay::SessionsDelta { .. }) {
                continue;
            }
            return msg;
        }
    }

    #[tokio::test]
    async fn 首次订阅_发快照_增量_安静期摘要与退订释放() {
        let mut pty = FakeStreamPty::new(42);
        pty.push(b"init");
        let host = Arc::new(FakeHost::new(10, pty));
        let (mgr, mut rx) = setup(host.clone(), fast_timing()).await;

        mgr.subscribe_terminal_stream("pane-1".into(), None);

        // 1. 收到 Reset
        match recv_msg(&mut rx).await {
            DesktopToRelay::TerminalStreamReset {
                pane_id,
                epoch,
                seq,
                cols,
                rows,
                data,
            } => {
                assert_eq!(pane_id, "pane-1");
                assert_eq!((epoch, seq, cols, rows), (42, 4, 80, 24));
                assert_eq!(BASE64_STANDARD.decode(data).unwrap(), b"SNAP");
            }
            other => panic!("expected Reset, got {other:?}"),
        }

        // 2. 推新字节 → 收到 Data
        host.ptys.lock().get_mut(&10).unwrap().push(b"hello");
        mgr.kick_terminal("pane-1");
        match recv_msg(&mut rx).await {
            DesktopToRelay::TerminalStreamData {
                epoch,
                seq,
                end_seq,
                data,
                sync_release,
                ..
            } => {
                assert_eq!((epoch, seq, end_seq, sync_release), (42, 4, 9, false));
                assert_eq!(BASE64_STANDARD.decode(data).unwrap(), b"hello");
            }
            other => panic!("expected Data, got {other:?}"),
        }

        // 3. Ack 后进入安静期 → 发一次 Digest，之后不再重复发
        mgr.handle_terminal_stream_ack("pane-1", 42, 9);
        match recv_msg(&mut rx).await {
            DesktopToRelay::TerminalStreamDigest {
                epoch, seq, digest, ..
            } => {
                assert_eq!((epoch, seq), (42, 9));
                assert_eq!(digest, "0123456789abcdef");
            }
            other => panic!("expected Digest, got {other:?}"),
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(90), rx.recv())
                .await
                .is_err(),
            "安静期内不应对同一位置重复发摘要"
        );

        // 4. 退订 → acquire 与 release 严格配对归零
        mgr.unsubscribe_terminal("pane-1");
        tokio::time::sleep(Duration::from_millis(30)).await;
        let pty = host.ptys.lock();
        let p = pty.get(&10).unwrap();
        assert_eq!(p.acquired, 0);
        assert_eq!(p.acquire_calls, 1);
        assert_eq!(p.release_calls, 1);
    }

    #[tokio::test]
    async fn resume_命中日志直接续传_过期回落_reset() {
        let mut pty = FakeStreamPty::new(7);
        pty.base_seq = 100;
        pty.push(b"abcdef");
        let host = Arc::new(FakeHost::new(10, pty));
        let (mgr, mut rx) = setup(host.clone(), fast_timing()).await;

        // 1. resume 在日志范围内 → 直接发 Data，不拍快照
        mgr.subscribe_terminal_stream(
            "pane-1".into(),
            Some(TerminalStreamCursor { epoch: 7, seq: 102 }),
        );
        match recv_msg(&mut rx).await {
            DesktopToRelay::TerminalStreamData {
                epoch,
                seq,
                end_seq,
                data,
                ..
            } => {
                assert_eq!((epoch, seq, end_seq), (7, 102, 106));
                assert_eq!(BASE64_STANDARD.decode(data).unwrap(), b"cdef");
            }
            other => panic!("expected Data on valid resume, got {other:?}"),
        }
        assert_eq!(host.snapshot_calls.load(Ordering::Relaxed), 0);

        // 2. resume 已被日志挤出(seq < base_seq) → 立刻发 Reset
        mgr.subscribe_terminal_stream(
            "pane-1".into(),
            Some(TerminalStreamCursor { epoch: 7, seq: 50 }),
        );
        match recv_msg(&mut rx).await {
            DesktopToRelay::TerminalStreamReset { epoch, seq, .. } => {
                assert_eq!((epoch, seq), (7, 106));
            }
            other => panic!("expected Reset on expired resume, got {other:?}"),
        }
        assert_eq!(host.snapshot_calls.load(Ordering::Relaxed), 1);

        mgr.unsubscribe_terminal("pane-1");
    }

    #[tokio::test]
    async fn 流控窗口满暂停_收到_ack_后恢复续发() {
        let pty = FakeStreamPty::new(9);
        let host = Arc::new(FakeHost::new(10, pty));
        let (mgr, mut rx) = setup(host.clone(), fast_timing()).await; // max_chunk=8, window_bytes=16, max_inflight=2

        mgr.subscribe_terminal_stream("pane-1".into(), None);
        assert!(matches!(
            recv_msg(&mut rx).await,
            DesktopToRelay::TerminalStreamReset { .. }
        ));

        // 灌入 24 字节 = 3 块(每块 8B)，窗口上限 16B / 2 条 → 先发 2 块，第 3 块必须暂停
        host.ptys.lock().get_mut(&10).unwrap().push(&[b'x'; 24]);
        mgr.kick_terminal("pane-1");

        let d1 = recv_msg(&mut rx).await;
        let d2 = recv_msg(&mut rx).await;
        assert!(matches!(
            d1,
            DesktopToRelay::TerminalStreamData {
                seq: 0,
                end_seq: 8,
                ..
            }
        ));
        assert!(matches!(
            d2,
            DesktopToRelay::TerminalStreamData {
                seq: 8,
                end_seq: 16,
                ..
            }
        ));
        assert!(
            tokio::time::timeout(Duration::from_millis(60), rx.recv())
                .await
                .is_err(),
            "窗口满时不得发第 3 块"
        );

        // 确认第 1 块后，第 3 块立即恢复发出
        mgr.handle_terminal_stream_ack("pane-1", 9, 8);
        let d3 = recv_msg(&mut rx).await;
        assert!(matches!(
            d3,
            DesktopToRelay::TerminalStreamData {
                seq: 16,
                end_seq: 24,
                ..
            }
        ));

        mgr.unsubscribe_terminal("pane-1");
    }

    #[tokio::test]
    async fn not_ready_重试与连续_epoch_变化静默后只发一次_reset() {
        let mut pty = FakeStreamPty::new(1);
        pty.not_ready_remaining = 2; // 前两次拍照返回 NotReady，第 3 次成功
        let host = Arc::new(FakeHost::new(10, pty));
        let (mgr, mut rx) = setup(host.clone(), fast_timing()).await;

        mgr.subscribe_terminal_stream("pane-1".into(), None);
        match recv_msg(&mut rx).await {
            DesktopToRelay::TerminalStreamReset { epoch, .. } => assert_eq!(epoch, 1),
            other => panic!("expected Reset after NotReady retries, got {other:?}"),
        }
        assert_eq!(host.snapshot_calls.load(Ordering::Relaxed), 3);

        // 连续 resize（epoch 1 → 2 → 3 → 4，间隔 20ms < settle 60ms）：静默后只对最终 epoch 4 发一次 Reset
        for next_epoch in 2..=4 {
            host.ptys.lock().get_mut(&10).unwrap().epoch = next_epoch;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        match recv_msg(&mut rx).await {
            DesktopToRelay::TerminalStreamReset { epoch, .. } => assert_eq!(epoch, 4),
            other => panic!("expected single Reset for settled epoch 4, got {other:?}"),
        }
        assert_eq!(host.snapshot_calls.load(Ordering::Relaxed), 4);

        mgr.unsubscribe_terminal("pane-1");
    }

    #[tokio::test]
    async fn pty_切换时释放旧日志并给新_pty_发_reset() {
        let host = Arc::new(FakeHost::new(10, FakeStreamPty::new(1)));
        host.ptys.lock().insert(20, FakeStreamPty::new(200));
        let (mgr, mut rx) = setup(host.clone(), fast_timing()).await;

        mgr.subscribe_terminal_stream("pane-1".into(), None);
        assert!(matches!(
            recv_msg(&mut rx).await,
            DesktopToRelay::TerminalStreamReset { epoch: 1, .. }
        ));

        // 模拟 pane 重连换 PTY 10 -> 20
        mgr.update_sessions(vec![SyncProject {
            project_id: "proj-1".into(),
            name: "Demo".into(),
            path: "/tmp/demo".into(),
            ssh_connection_id: None,
            group_path: vec![],
            panes: vec![SyncPane {
                pane_id: "pane-1".into(),
                title: "claude".into(),
                status: "ai-idle".into(),
                pty_id: Some(20),
                needs_attention: false,
                done_seq: 0,
                session_kind: None,
                driver: None,
            }],
        }]);
        mgr.kick_terminal("pane-1");

        assert!(matches!(
            recv_msg(&mut rx).await,
            DesktopToRelay::TerminalStreamReset { epoch: 200, .. }
        ));
        {
            let map = host.ptys.lock();
            assert_eq!(map.get(&10).unwrap().acquired, 0, "旧 PTY 必须已 release");
            assert_eq!(map.get(&20).unwrap().acquired, 1, "新 PTY 必须已 acquire");
        }
        mgr.unsubscribe_terminal("pane-1");
    }

    #[tokio::test]
    async fn terminal_scroll_路由与_gui_会话拒收() {
        let host = Arc::new(FakeHost::new(10, FakeStreamPty::new(1)));
        let (mgr, mut rx) = setup(host.clone(), fast_timing()).await;

        // 正常终端 pane：写入宿主并回 ok
        handle_terminal_scroll(&mgr, "pane-1".into(), "c-1".into(), -3);
        assert_eq!(
            recv_msg(&mut rx).await,
            DesktopToRelay::CommandReceipt {
                pane_id: "pane-1".into(),
                command_id: "c-1".into(),
                ok: true,
                reason: None,
            }
        );
        assert_eq!(host.ptys.lock().get(&10).unwrap().scrolls, vec![-3]);

        // 不存在的 pane → PaneNotFound
        handle_terminal_scroll(&mgr, "missing".into(), "c-2".into(), 2);
        assert_eq!(
            recv_msg(&mut rx).await,
            DesktopToRelay::CommandReceipt {
                pane_id: "missing".into(),
                command_id: "c-2".into(),
                ok: false,
                reason: Some(CommandFailReason::PaneNotFound),
            }
        );

        // GUI 会话 pane → NotSupported
        mgr.pane_is_agent.lock().insert("agent-1".into());
        handle_terminal_scroll(&mgr, "agent-1".into(), "c-3".into(), -1);
        assert_eq!(
            recv_msg(&mut rx).await,
            DesktopToRelay::CommandReceipt {
                pane_id: "agent-1".into(),
                command_id: "c-3".into(),
                ok: false,
                reason: Some(CommandFailReason::NotSupported),
            }
        );
    }
}
