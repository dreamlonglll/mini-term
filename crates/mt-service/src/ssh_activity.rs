//! SSH 交互抄送服务（无 GPUI 依赖）：在 `127.0.0.1:0` 上监听 `mt-ssh-cli` 的 NDJSON 流，
//! 维护每 PTY 的 128-bit nonce，并将验证通过的 [`FeedEvent`] 通过无界通道推送给上层消费方。
//!
//! 视图层只需接收 [`start`] 返回的接收端，把事件分发到对应终端视图；
//! 监听生命周期与 nonce 表与任何 GUI 窗口无关。

use std::sync::OnceLock;

use futures::channel::mpsc;
pub use mt_app_core::ssh_activity::{model, wire};
use wire::{FEED_ENV, FeedEvent, FeedServer};

/// 进程级唯一的监听。没起来（绑定失败）时保持空，[`feed_env`] 一律返回 `None`。
static FEED: OnceLock<FeedServer> = OnceLock::new();

/// 启动本地抄送监听，并返回事件接收端。
///
/// 幂等：如果已经启动过或绑定失败返回 `None`（失败只记日志，功能整体静默关闭）。
pub fn start() -> Option<mpsc::UnboundedReceiver<FeedEvent>> {
    if FEED.get().is_some() {
        return None;
    }
    let (tx, rx) = mpsc::unbounded::<FeedEvent>();
    let server = match FeedServer::bind(move |event| {
        let _ = tx.unbounded_send(event);
    }) {
        Ok(server) => server,
        Err(err) => {
            tracing::warn!(
                "[ssh-activity] 监听 127.0.0.1 失败,SSH 交互浮层不可用: {:?}",
                err.kind()
            );
            return None;
        }
    };
    if FEED.set(server).is_err() {
        return None;
    }
    Some(rx)
}

/// 给一个即将起来的本地 PTY 登记 nonce，返回要注入的 `(变量名, 值)`。监听没起来时 `None`。
pub fn feed_env(pty_id: u32) -> Option<(String, String)> {
    let value = FEED.get()?.register(pty_id)?;
    Some((FEED_ENV.to_string(), value))
}

/// 注销一个 PTY 的 nonce（退出 / 关闭 / 重启换 PTY）。之后用它连上来的一律断开。
pub fn forget_pty(pty_id: u32) {
    if let Some(feed) = FEED.get() {
        feed.forget(pty_id);
    }
}

/// 把一批事件按 `pty_id` 分组并保序，便于上层对同一 pane 合并刷新。
pub fn group_events_by_pty(batch: Vec<FeedEvent>) -> Vec<(u32, Vec<FeedEvent>)> {
    let mut groups: Vec<(u32, Vec<FeedEvent>)> = Vec::new();
    for event in batch {
        let pty_id = event.pty_id();
        match groups.iter_mut().find(|(id, _)| *id == pty_id) {
            Some((_, events)) => events.push(event),
            None => groups.push((pty_id, vec![event])),
        }
    }
    groups
}
