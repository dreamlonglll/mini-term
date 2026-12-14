//! SSH 交互抄送服务（无 GPUI 依赖）：在 `127.0.0.1:0` 上监听 `mt-ssh-cli` 的 NDJSON 流，
//! 维护 nonce 表（每个本地 PTY / GUI 会话 / 共享 agent 进程一个 128-bit nonce），并将验证通过的
//! [`FeedEvent`] 通过无界通道推送给上层消费方。
//!
//! 视图层只需接收 [`start`] 返回的接收端，按事件的 [`FeedOwner`] 分发到对应浮层；
//! 监听生命周期与 nonce 表与任何 GUI 窗口无关。
//!
//! GUI 会话的地址怎么交到 agent 手里（见 `agent_session::manager::attach_driver`）：
//! Claude / pi 每会话一个进程，拉起时注入 [`agent_feed_value`]；Codex 共享一个 app-server，
//! 按线程经 `thread/start|resume|fork` 的 `config` 覆盖 `shell_environment_policy.set`；
//! agy 共享一个 `agy acp` 进程且协议不收环境变量，拉起时注入 [`shared_agent_feed_value`]，
//! 事件归哪个会话由宿主按 [`route`] 判。

use std::sync::{Arc, OnceLock};

use futures::channel::mpsc;
pub use mt_app_core::ssh_activity::{model, route, wire};
use wire::{FEED_ENV, FeedEvent, FeedOwner, FeedServer};

/// 进程级唯一的监听。没起来（绑定失败）时保持空，各 `*_env` / `*_value` 一律返回 `None`。
static FEED: OnceLock<FeedServer> = OnceLock::new();

/// 共享 agy 进程的归属键。
pub const AGY_SHARED_KEY: &str = "agy";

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

/// 抄送变量名（给拉起 agent 的驱动用）。
pub fn feed_env_name() -> &'static str {
    FEED_ENV
}

/// 给一个即将起来的本地 PTY 登记 nonce，返回要注入的 `(变量名, 值)`。监听没起来时 `None`。
pub fn feed_env(pty_id: u32) -> Option<(String, String)> {
    let value = FEED.get()?.register(FeedOwner::Pty(pty_id))?;
    Some((FEED_ENV.to_string(), value))
}

/// 注销一个 PTY 的 nonce（退出 / 关闭 / 重启换 PTY）。之后用它连上来的一律断开。
pub fn forget_pty(pty_id: u32) {
    if let Some(feed) = FEED.get() {
        feed.forget(&FeedOwner::Pty(pty_id));
    }
}

/// 一个 GUI 会话的抄送地址（变量值）。登记过就沿用：agent 进程重连 / Codex 线程重新挂上时
/// 值不变。监听没起来时 `None`（不注入）。
pub fn agent_feed_value(session_id: &str) -> Option<String> {
    FEED.get()?.ensure(FeedOwner::Agent(Arc::from(session_id)))
}

/// 多个 GUI 会话共用的 agent 进程（键见 [`AGY_SHARED_KEY`]）的抄送地址，登记过就沿用。
pub fn shared_agent_feed_value(key: &str) -> Option<String> {
    FEED.get()?.ensure(FeedOwner::SharedAgent(Arc::from(key)))
}

/// 注销一个 GUI 会话的 nonce（关闭页签）。
pub fn forget_agent(session_id: &str) {
    if let Some(feed) = FEED.get() {
        feed.forget(&FeedOwner::Agent(Arc::from(session_id)));
    }
}

/// 把一批事件按归属分组并保序，便于上层对同一浮层合并刷新。
pub fn group_events_by_owner(batch: Vec<FeedEvent>) -> Vec<(FeedOwner, Vec<FeedEvent>)> {
    let mut groups: Vec<(FeedOwner, Vec<FeedEvent>)> = Vec::new();
    for event in batch {
        match groups.iter_mut().find(|(owner, _)| owner == event.owner()) {
            Some((_, events)) => events.push(event),
            None => groups.push((event.owner().clone(), vec![event])),
        }
    }
    groups
}
