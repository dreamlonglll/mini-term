//! 手机端流式终端本地模拟器与视口状态（issue #116，设计见 `docs/plans/2026-12-13-mobile-terminal-stream.md` §6）。
//!
//! 直接复用桌面端的 [`mt_terminal::TerminalEmulator`]：
//! - 仅给当前打开的镜像 pane 持有一个模拟器（回滚上限 [`PHONE_SCROLLBACK`]，不开 kitty、不开 win32-input）；
//! - 切 pane、退出终端视图、关镜像、切桌面时立即释放内存；网络抖动重连期间保留，以便重连带 `resume` 无缝续传；
//! - 模拟器产生的任何事件（`PtyWrite` / 剪贴板 / 标题等）一律丢弃，绝不向任何地方回写字节；
//! - 放在 Actor 之外的共享 [`Arc<TerminalStreamStore>`] 中，供 Flutter 通过 `#[frb(sync)]` 同步读视口与驱动本地滚动；
//! - 视觉变更经独立轻量 tick 通道合并到 ≤ 30Hz，避免每次 `TerminalStreamData` 推送整份 `UiState`。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use mt_relay_protocol::TerminalStreamCursor;
use mt_terminal::alacritty_terminal::grid::{Dimensions as _, Scroll};
use mt_terminal::alacritty_terminal::index::{Column, Line};
use mt_terminal::alacritty_terminal::term::cell::Flags;
use mt_terminal::alacritty_terminal::term::TermMode;
use mt_terminal::screen::{row_spans, row_wraps};
use mt_terminal::{TermSize, TerminalEmulator};
use tokio::sync::Notify;

use crate::api::types::{UiTerminalLine, UiTerminalSpan, UiTerminalViewport};

/// 手机端单会话本地回滚上限（行）。
pub const PHONE_SCROLLBACK: usize = 5000;

/// 累计未确认原始字节达到此值立即回发 `TerminalStreamAck`。
pub const ACK_BYTES_THRESHOLD: usize = 64 * 1024;

/// 未达字节阈值时，有未确认数据的最长延迟 Ack 等待时长。
pub const ACK_TIME_THRESHOLD: Duration = Duration::from_millis(200);

/// 摘要不符触发强制重同步的最小冷却时间，防止异常流引发 Resubscribe 风暴。
pub const DIGEST_RESYNC_COOLDOWN: Duration = Duration::from_secs(5);

/// 推给 Flutter 的轻量终端刷新 tick 最小间隔（≈ 30Hz）。
pub const TICK_COALESCE_INTERVAL: Duration = Duration::from_millis(33);

/// 应用一条流式终端消息后，要求 Actor 执行的协议副作用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamAction {
    None,
    /// 立刻发送 `TerminalStreamAck`（累计达到 [`ACK_BYTES_THRESHOLD`]）。
    SendAck {
        pane_id: String,
        epoch: u64,
        seq: u64,
    },
    /// 排期在 [`ACK_TIME_THRESHOLD`] 后检查并发送延迟 `TerminalStreamAck`。
    ScheduleAck { pane_id: String },
    /// 缺口 / 重叠 / 摘要不符 / 解码异常 → 重新发送 `SubscribeTerminalStream`。
    Resubscribe {
        pane_id: String,
        resume: Option<TerminalStreamCursor>,
    },
}

struct ActiveStream {
    pane_id: String,
    emu: TerminalEmulator,
    epoch: u64,
    cursor: u64,
    /// 自上次 Ack 起累计的未确认字节数（空字节同步释放帧也计 ≥1，保证必被延迟确认）。
    unacked_bytes: usize,
    /// 是否有尚未到期的延迟 Ack 定时器在途。
    ack_scheduled: bool,
    /// 上一次发出 Ack 对应的 `(epoch, seq)`。
    last_acked: Option<(u64, u64)>,
    /// 上一次因摘要不符触发重同步的时刻。
    last_digest_resync: Option<Instant>,
}

/// 跨 Actor 与 `#[frb(sync)]` 共享的流式终端存储。
pub struct TerminalStreamStore {
    inner: Mutex<Option<ActiveStream>>,
    /// 单调递增的本地视觉代数（Reset / Data / Scroll / Clear 均递增）。
    tick_gen: AtomicU64,
    /// 唤醒 30Hz 合并推送协程。
    tick_notify: Notify,
}

impl Default for TerminalStreamStore {
    fn default() -> Self {
        Self::new()
    }
}

impl TerminalStreamStore {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(None),
            tick_gen: AtomicU64::new(0),
            tick_notify: Notify::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<ActiveStream>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn bump_tick(&self) -> u64 {
        let next = self.tick_gen.fetch_add(1, Ordering::AcqRel) + 1;
        self.tick_notify.notify_waiters();
        next
    }

    pub fn current_tick(&self) -> u64 {
        self.tick_gen.load(Ordering::Acquire)
    }

    pub async fn wait_tick_change(&self, last_sent: u64) -> u64 {
        loop {
            let notified = self.tick_notify.notified();
            let cur = self.current_tick();
            if cur != last_sent {
                return cur;
            }
            notified.await;
        }
    }

    /// 当前是否已为 `pane_id` 收到过 Reset 并建好本地模拟器。
    pub fn is_loaded_for(&self, pane_id: &str) -> bool {
        self.lock()
            .as_ref()
            .is_some_and(|s| s.pane_id == pane_id)
    }

    /// 断线重连或重新订阅时取回当前 pane 的续传游标。
    pub fn resume_cursor_for(&self, pane_id: &str) -> Option<TerminalStreamCursor> {
        let guard = self.lock();
        let active = guard.as_ref()?;
        if active.pane_id != pane_id {
            return None;
        }
        Some(TerminalStreamCursor {
            epoch: active.epoch,
            seq: active.cursor,
        })
    }

    /// 释放本地模拟器（切 pane、切回对话视图、关镜像、切桌面、旧桌面降级时调用）。
    pub fn clear(&self) {
        let had = self.lock().take().is_some();
        if had {
            self.bump_tick();
        }
    }

    /// 应用 `TerminalStreamReset`：新建 `cols×rows` 模拟器、回放快照字节、视口回底、丢弃事件。
    pub fn apply_reset(
        &self,
        pane_id: String,
        epoch: u64,
        seq: u64,
        cols: u16,
        rows: u16,
        data_b64: &str,
    ) -> StreamAction {
        let Ok(bytes) = BASE64_STANDARD.decode(data_b64) else {
            return StreamAction::Resubscribe {
                pane_id,
                resume: None,
            };
        };

        let size = TermSize::new(cols.max(1) as usize, rows.max(1) as usize);
        let emu = TerminalEmulator::with_scrollback(size, PHONE_SCROLLBACK);
        emu.mirror_apply(&bytes);
        // 手机端绝不向任何地方回写事件（PtyWrite / 剪贴板 / 标题等一律丢弃）
        let _ = emu.events().drain();
        emu.with_term_mut(|term| {
            term.scroll_display(Scroll::Bottom);
        });

        {
            let mut guard = self.lock();
            let prev_resync = guard
                .as_ref()
                .filter(|s| s.pane_id == pane_id)
                .and_then(|s| s.last_digest_resync);
            *guard = Some(ActiveStream {
                pane_id,
                emu,
                epoch,
                cursor: seq,
                unacked_bytes: 0,
                ack_scheduled: false,
                last_acked: Some((epoch, seq)),
                last_digest_resync: prev_resync,
            });
        }
        self.bump_tick();
        StreamAction::None
    }

    /// 应用 `TerminalStreamData`：校验代号与连续性，喂模拟器、按需释放同步块、丢弃事件并决策 Ack。
    pub fn apply_data(
        &self,
        pane_id: &str,
        epoch: u64,
        seq: u64,
        end_seq: u64,
        data_b64: &str,
        sync_release: bool,
    ) -> StreamAction {
        let mut guard = self.lock();
        let Some(active) = guard.as_mut() else {
            return StreamAction::None;
        };
        if active.pane_id != pane_id {
            return StreamAction::None;
        }
        if epoch != active.epoch {
            return StreamAction::None;
        }
        if end_seq <= active.cursor {
            // 重复帧，静默丢弃
            return StreamAction::None;
        }
        if seq != active.cursor {
            // 缺口（seq > cursor）或部分重叠（seq < cursor < end_seq；因 OSC 52 剔除无法按字节切片）
            return StreamAction::Resubscribe {
                pane_id: pane_id.to_string(),
                resume: Some(TerminalStreamCursor {
                    epoch: active.epoch,
                    seq: active.cursor,
                }),
            };
        }

        let Ok(bytes) = BASE64_STANDARD.decode(data_b64) else {
            return StreamAction::Resubscribe {
                pane_id: pane_id.to_string(),
                resume: None,
            };
        };

        active.emu.mirror_apply(&bytes);
        if sync_release {
            let _ = active.emu.force_release_sync();
        }
        let _ = active.emu.events().drain();
        active.cursor = end_seq;
        // 即使 bytes 为空（纯 sync_release 释放帧或全被剔除的 OSC 52 区间），也记至少 1，
        // 确保延迟 Ack 会把这条 in-flight 槽位还给桌面端。
        active.unacked_bytes = active.unacked_bytes.saturating_add(bytes.len().max(1));

        let action = if active.unacked_bytes >= ACK_BYTES_THRESHOLD {
            active.unacked_bytes = 0;
            active.ack_scheduled = false;
            active.last_acked = Some((epoch, end_seq));
            StreamAction::SendAck {
                pane_id: pane_id.to_string(),
                epoch,
                seq: end_seq,
            }
        } else if !active.ack_scheduled {
            active.ack_scheduled = true;
            StreamAction::ScheduleAck {
                pane_id: pane_id.to_string(),
            }
        } else {
            StreamAction::None
        };

        drop(guard);
        self.bump_tick();
        action
    }

    /// 200ms 延迟 Ack 到期时调用：若仍有未确认数据，返回 `(epoch, seq)` 供 Actor 发送 `TerminalStreamAck`。
    pub fn flush_scheduled_ack(&self, pane_id: &str) -> Option<(u64, u64)> {
        let mut guard = self.lock();
        let active = guard.as_mut()?;
        if active.pane_id != pane_id {
            return None;
        }
        active.ack_scheduled = false;
        if active.unacked_bytes == 0 && active.last_acked == Some((active.epoch, active.cursor)) {
            return None;
        }
        active.unacked_bytes = 0;
        let pair = (active.epoch, active.cursor);
        active.last_acked = Some(pair);
        Some(pair)
    }

    /// 应用 `TerminalStreamDigest`：仅在 `(epoch, seq)` 严格对齐时比对本地 `screen_digest`，
    /// 不一致则强制无 resume 重订阅（5s 内至多一次）。
    pub fn apply_digest(
        &self,
        pane_id: &str,
        epoch: u64,
        seq: u64,
        remote_digest: &str,
    ) -> StreamAction {
        self.apply_digest_at(pane_id, epoch, seq, remote_digest, Instant::now())
    }

    fn apply_digest_at(
        &self,
        pane_id: &str,
        epoch: u64,
        seq: u64,
        remote_digest: &str,
        now: Instant,
    ) -> StreamAction {
        let mut guard = self.lock();
        let Some(active) = guard.as_mut() else {
            return StreamAction::None;
        };
        if active.pane_id != pane_id || active.epoch != epoch || active.cursor != seq {
            return StreamAction::None;
        }
        let local = format!("{:016x}", active.emu.screen_digest());
        if local == remote_digest {
            return StreamAction::None;
        }
        if active
            .last_digest_resync
            .is_some_and(|prev| now.duration_since(prev) < DIGEST_RESYNC_COOLDOWN)
        {
            return StreamAction::None;
        }
        active.last_digest_resync = Some(now);
        eprintln!(
            "[mobile-terminal-stream] digest mismatch on {pane_id} at ({epoch}, {seq}): local={local}, remote={remote_digest}; requesting fresh reset"
        );
        StreamAction::Resubscribe {
            pane_id: pane_id.to_string(),
            resume: None,
        }
    }

    /// 同步读取当前终端视口切片：以当前视口底行为准往上取至多 `max_rows` 行。
    ///
    /// - 备用屏（全屏 TUI）保留完整 `0..rows`（含底栏）；
    /// - 主屏先找到屏幕底部最后一个含可见内容/背景或光标所在行，避免刚打开终端时大片空行把内容顶出屏幕，
    ///   再按 `display_offset` 向上平移，保证从 `display_offset = 0` 往上滑 1 行时连续无跳变。
    pub fn viewport(&self, max_rows: u32) -> Option<UiTerminalViewport> {
        let generation = self.current_tick() as i64;
        let guard = self.lock();
        let active = guard.as_ref()?;
        let limit = max_rows.clamp(1, 512) as i32;

        Some(active.emu.with_term(|term| {
            let grid = term.grid();
            let columns = term.columns();
            let screen_lines = term.screen_lines();
            let history_size = term.history_size();
            let display_offset = grid.display_offset();
            let alt_screen = term.mode().contains(TermMode::ALT_SCREEN);
            let cursor_visible = term.mode().contains(TermMode::SHOW_CURSOR);
            let cursor_point = grid.cursor.point;
            let palette = term.colors();

            let topmost = term.topmost_line().0; // -(history_size as i32)
            let last_screen_line = (screen_lines as i32).saturating_sub(1);

            let bottom_anchor = if alt_screen || screen_lines == 0 {
                last_screen_line
            } else {
                let mut last_non_empty: Option<i32> = None;
                for row_idx in (0..screen_lines as i32).rev() {
                    let row = &grid[Line(row_idx)];
                    let has_visible = (0..columns).any(|col| {
                        let cell = &row[Column(col)];
                        if cell
                            .flags
                            .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                        {
                            return false;
                        }
                        let has_bg = cell.bg
                            != mt_terminal::alacritty_terminal::vte::ansi::Color::Named(
                                mt_terminal::alacritty_terminal::vte::ansi::NamedColor::Background,
                            )
                            || cell.flags.contains(Flags::INVERSE);
                        let has_text =
                            cell.c != ' ' || cell.zerowidth().is_some_and(|zw| !zw.is_empty());
                        has_text || has_bg
                    });
                    if has_visible {
                        last_non_empty = Some(row_idx);
                        break;
                    }
                }
                let cursor_line = cursor_point.line.0.clamp(0, last_screen_line);
                last_non_empty.map_or(cursor_line, |last| last.max(cursor_line))
            };

            let bottom_line = (bottom_anchor - display_offset as i32).max(topmost);
            let top_line = (bottom_line - limit + 1).max(topmost);

            let mut lines = Vec::with_capacity((bottom_line - top_line + 1).max(0) as usize);
            for line_idx in top_line..=bottom_line {
                let row = &grid[Line(line_idx)];
                let spans: Vec<UiTerminalSpan> = row_spans(row, columns, palette)
                    .into_iter()
                    .map(|s| UiTerminalSpan {
                        text: s.text,
                        fg: s.fg,
                        bg: s.bg,
                        bold: s.bold,
                        dim: s.dim,
                        inverse: s.inverse,
                    })
                    .collect();
                let wrapped = if line_idx > topmost {
                    row_wraps(&grid[Line(line_idx - 1)], columns)
                } else {
                    false
                };
                lines.push(UiTerminalLine { spans, wrapped });
            }

            let (cursor_row, cursor_col) = if cursor_visible
                && cursor_point.line.0 >= top_line
                && cursor_point.line.0 <= bottom_line
            {
                (
                    Some((cursor_point.line.0 - top_line) as u32),
                    Some(cursor_point.column.0.min(usize::from(u16::MAX)) as u16),
                )
            } else {
                (None, None)
            };

            UiTerminalViewport {
                cols: columns.min(usize::from(u16::MAX)) as u16,
                rows: screen_lines.min(usize::from(u16::MAX)) as u16,
                history_size: history_size.min(u32::MAX as usize) as u32,
                display_offset: display_offset.min(u32::MAX as usize) as u32,
                alt_screen,
                cursor_row,
                cursor_col,
                cursor_visible,
                generation,
                lines,
            }
        }))
    }

    /// 本地纵向滚动回看缓冲（`lines > 0` 向上翻历史，`lines < 0` 向下回新输出）。
    pub fn scroll(&self, lines: i32) {
        if lines == 0 {
            return;
        }
        let changed = {
            let guard = self.lock();
            let Some(active) = guard.as_ref() else {
                return;
            };
            active.emu.with_term_mut(|term| {
                if term.mode().contains(TermMode::ALT_SCREEN) {
                    return false;
                }
                let before = term.grid().display_offset();
                term.scroll_display(Scroll::Delta(lines));
                term.grid().display_offset() != before
            })
        };
        if changed {
            self.bump_tick();
        }
    }

    /// 一键回到底部（`display_offset = 0`）。
    pub fn scroll_to_bottom(&self) {
        let changed = {
            let guard = self.lock();
            let Some(active) = guard.as_ref() else {
                return;
            };
            active.emu.with_term_mut(|term| {
                let before = term.grid().display_offset();
                term.scroll_display(Scroll::Bottom);
                term.grid().display_offset() != before
            })
        };
        if changed {
            self.bump_tick();
        }
    }

    /// 提取整个缓冲（回滚 + 当前屏）的纯文本供复制面板使用。
    /// `reflow = true` 合并软换行逻辑行；`reflow = false` 保留物理换行。
    pub fn text(&self, reflow: bool) -> String {
        let guard = self.lock();
        let Some(active) = guard.as_ref() else {
            return String::new();
        };
        if reflow {
            return active.emu.buffer_text();
        }
        active.emu.with_term(|term| {
            let grid = term.grid();
            let columns = term.columns();
            let mut lines: Vec<String> = Vec::with_capacity(term.total_lines());
            for line_idx in term.topmost_line().0..=term.bottommost_line().0 {
                let row = &grid[Line(line_idx)];
                let mut text = String::with_capacity(columns);
                for col in 0..columns {
                    let cell = &row[Column(col)];
                    if cell
                        .flags
                        .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                    {
                        continue;
                    }
                    text.push(cell.c);
                    if let Some(zw) = cell.zerowidth() {
                        text.extend(zw.iter());
                    }
                }
                let trimmed = text.trim_end().len();
                text.truncate(trimmed);
                lines.push(text);
            }
            while lines.last().is_some_and(|l| l.is_empty()) {
                lines.pop();
            }
            if lines.is_empty() {
                return String::new();
            }
            let mut out = lines.join("\n");
            out.push('\n');
            out
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b64(bytes: &[u8]) -> String {
        BASE64_STANDARD.encode(bytes)
    }

    fn line_text(line: &UiTerminalLine) -> String {
        line.spans.iter().map(|s| s.text.as_str()).collect()
    }

    #[test]
    fn reset_与_data_正常应用_丢弃重复与旧代号_检测缺口与重叠() {
        let store = TerminalStreamStore::new();

        // Reset 建立初始状态
        assert_eq!(
            store.apply_reset("p1".into(), 10, 100, 20, 5, &b64(b"hello")),
            StreamAction::None
        );
        assert!(store.is_loaded_for("p1"));
        assert_eq!(
            store.resume_cursor_for("p1"),
            Some(TerminalStreamCursor {
                epoch: 10,
                seq: 100
            })
        );

        // 错误 epoch → 丢弃
        assert_eq!(
            store.apply_data("p1", 9, 100, 105, &b64(b"world"), false),
            StreamAction::None
        );

        // 重复帧（end_seq <= cursor）→ 丢弃
        assert_eq!(
            store.apply_data("p1", 10, 95, 100, &b64(b"hello"), false),
            StreamAction::None
        );

        // 正常连续帧 → 应用并安排延迟 Ack
        assert_eq!(
            store.apply_data("p1", 10, 100, 106, &b64(b" world"), false),
            StreamAction::ScheduleAck {
                pane_id: "p1".into()
            }
        );
        let vp = store.viewport(10).expect("viewport");
        assert_eq!(line_text(&vp.lines[0]), "hello world");

        // 再次增量在延迟 Ack 尚未刷新前不重复排期
        assert_eq!(
            store.apply_data("p1", 10, 106, 107, &b64(b"!"), false),
            StreamAction::None
        );
        assert_eq!(store.flush_scheduled_ack("p1"), Some((10, 107)));
        assert_eq!(store.flush_scheduled_ack("p1"), None);

        // 缺口（seq > cursor）→ 带当前 cursor 重订阅
        assert_eq!(
            store.apply_data("p1", 10, 110, 115, &b64(b"12345"), false),
            StreamAction::Resubscribe {
                pane_id: "p1".into(),
                resume: Some(TerminalStreamCursor {
                    epoch: 10,
                    seq: 107
                }),
            }
        );

        // 部分重叠（seq < cursor < end_seq）→ 当缺口处理
        assert_eq!(
            store.apply_data("p1", 10, 105, 112, &b64(b"1234567"), false),
            StreamAction::Resubscribe {
                pane_id: "p1".into(),
                resume: Some(TerminalStreamCursor {
                    epoch: 10,
                    seq: 107
                }),
            }
        );
    }

    #[test]
    fn 累计达_64kib_立刻_ack_且_sync_release_强制放出同步块() {
        let store = TerminalStreamStore::new();
        store.apply_reset("p1".into(), 1, 0, 20, 4, &b64(b""));

        // 开启未闭合同步块 + 写入内容：未释放前屏幕上看不到
        let block = b"\x1b[?2026hinside";
        let end1 = block.len() as u64;
        assert!(matches!(
            store.apply_data("p1", 1, 0, end1, &b64(block), false),
            StreamAction::ScheduleAck { .. }
        ));
        let vp_before = store.viewport(4).unwrap();
        assert!(vp_before.lines.iter().all(|l| line_text(l).is_empty()));

        // 收到空字节 + sync_release = true → 同步块放出，且记入未确认等待 Ack
        assert_eq!(
            store.apply_data("p1", 1, end1, end1 + 1, &b64(b""), true),
            StreamAction::None
        );
        let vp_after = store.viewport(4).unwrap();
        assert_eq!(line_text(&vp_after.lines[0]), "inside");
        assert_eq!(store.flush_scheduled_ack("p1"), Some((1, end1 + 1)));

        // 大块达到 64 KiB → 立刻 SendAck
        let big = vec![b'a'; ACK_BYTES_THRESHOLD];
        let start = end1 + 1;
        let end = start + big.len() as u64;
        assert_eq!(
            store.apply_data("p1", 1, start, end, &b64(&big), false),
            StreamAction::SendAck {
                pane_id: "p1".into(),
                epoch: 1,
                seq: end,
            }
        );
    }

    #[test]
    fn 摘要一致放行_不一致触发无_resume_重订阅且_5s_节流() {
        let store = TerminalStreamStore::new();
        let desktop = TerminalEmulator::with_scrollback(TermSize::new(20, 4), PHONE_SCROLLBACK);
        desktop.advance(b"line1\r\nline2");
        let snap = desktop.mirror_snapshot(100).unwrap();
        let digest_hex = format!("{:016x}", desktop.screen_digest());

        store.apply_reset(
            "p1".into(),
            snap.epoch,
            snap.seq,
            snap.cols,
            snap.rows,
            &b64(&snap.data),
        );

        let t0 = Instant::now();
        // 一致 → None
        assert_eq!(
            store.apply_digest_at("p1", snap.epoch, snap.seq, &digest_hex, t0),
            StreamAction::None
        );
        // 位置未对齐 → 忽略
        assert_eq!(
            store.apply_digest_at("p1", snap.epoch, snap.seq + 1, "0000000000000000", t0),
            StreamAction::None
        );
        // 不一致 → 无 resume 重订阅
        assert_eq!(
            store.apply_digest_at("p1", snap.epoch, snap.seq, "0000000000000000", t0),
            StreamAction::Resubscribe {
                pane_id: "p1".into(),
                resume: None,
            }
        );
        // 5s 内再次不一致 → 节流忽略
        assert_eq!(
            store.apply_digest_at(
                "p1",
                snap.epoch,
                snap.seq,
                "0000000000000000",
                t0 + Duration::from_secs(2)
            ),
            StreamAction::None
        );
        // 超过 5s → 允许再次重订阅
        assert_eq!(
            store.apply_digest_at(
                "p1",
                snap.epoch,
                snap.seq,
                "0000000000000000",
                t0 + DIGEST_RESYNC_COOLDOWN
            ),
            StreamAction::Resubscribe {
                pane_id: "p1".into(),
                resume: None,
            }
        );
    }

    #[test]
    fn 视口滚动回看_新输出不顶走回看位置_以及全文提取() {
        let store = TerminalStreamStore::new();
        // 10 列 × 4 行，写入 20 行产生 16 行回滚
        let mut init = String::new();
        for i in 1..=20 {
            if i > 1 {
                init.push_str("\r\n");
            }
            init.push_str(&format!("L{i:02}"));
        }
        store.apply_reset("p1".into(), 1, 100, 10, 4, &b64(init.as_bytes()));

        let vp0 = store.viewport(4).unwrap();
        assert_eq!(vp0.display_offset, 0);
        assert!(vp0.history_size >= 16);
        assert_eq!(
            vp0.lines.iter().map(line_text).collect::<Vec<_>>(),
            vec!["L17", "L18", "L19", "L20"]
        );

        // 向上滚 5 行
        store.scroll(5);
        let vp_up = store.viewport(4).unwrap();
        assert_eq!(vp_up.display_offset, 5);
        let pinned = vp_up.lines.iter().map(line_text).collect::<Vec<_>>();
        assert_eq!(pinned, vec!["L12", "L13", "L14", "L15"]);

        // 新输出到来时，alacritty 自动维持回看内容不动
        store.apply_data("p1", 1, 100, 110, &b64(b"\r\nL21\r\nL22"), false);
        let vp_still = store.viewport(4).unwrap();
        assert_eq!(vp_still.display_offset, 7);
        assert_eq!(
            vp_still.lines.iter().map(line_text).collect::<Vec<_>>(),
            pinned
        );

        // 回到底部看到最新行
        store.scroll_to_bottom();
        let vp_bottom = store.viewport(4).unwrap();
        assert_eq!(vp_bottom.display_offset, 0);
        assert_eq!(
            vp_bottom.lines.iter().map(line_text).collect::<Vec<_>>(),
            vec!["L19", "L20", "L21", "L22"]
        );

        // 全文复制包含全部历史
        let full = store.text(true);
        assert!(full.contains("L01\n") && full.contains("L22\n"));
        assert_eq!(store.text(false), full);
    }

    #[test]
    fn 软换行在_reflow_与非_reflow_文本提取中行为正确() {
        let store = TerminalStreamStore::new();
        // 5 列宽写入 8 字符产生 1 条软换行
        store.apply_reset("p1".into(), 1, 8, 5, 4, &b64(b"abcdefgh"));

        let vp = store.viewport(4).unwrap();
        assert_eq!(vp.lines.len(), 2);
        assert!(!vp.lines[0].wrapped);
        assert!(vp.lines[1].wrapped);

        assert_eq!(store.text(true), "abcdefgh\n");
        assert_eq!(store.text(false), "abcde\nfgh\n");
    }
}
