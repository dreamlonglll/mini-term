//! SSH 交互浮层：把 AI 经 mini-term-ssh skill（`mt-ssh-cli`）发给服务器的命令与输出显示在悬浮框里。
//!
//! 本地 TCP 监听与 nonce 生命周期已下沉至 [`mt_service::ssh_activity`]，本模块只保留
//! GPUI 事件泵与浮层视图 [`SshActivityView`]。

mod view;

use futures::StreamExt as _;
use gpui::App;
use mt_service::ssh_activity::wire::FeedEvent;

pub use mt_service::ssh_activity::{feed_env, forget_pty, model, wire};
pub use view::{ButtonState, SshActivityView};

use crate::store::AppStore;

/// 起监听 + 起 UI 线程上的事件泵。`main` 里在 `AppStore` 装好之后、任何 PTY 起来之前调一次。
pub fn start(cx: &mut App) {
    let Some(mut rx) = mt_service::ssh_activity::start() else {
        return;
    };
    // 后台线程 → UI 线程：每次醒来把排队的事件一次抽干，
    // 按 pane 分组交给各自的视图（同一 pane 的一批事件只 update 一次）。
    cx.spawn(async move |cx| {
        while let Some(first) = rx.next().await {
            let mut batch = vec![first];
            while let Ok(more) = rx.try_recv() {
                batch.push(more);
            }
            cx.update(|cx| dispatch(batch, cx));
        }
    })
    .detach();
}

fn dispatch(batch: Vec<FeedEvent>, cx: &mut App) {
    let groups = mt_service::ssh_activity::group_events_by_pty(batch);
    let store = AppStore::global(cx);
    for (pty_id, events) in groups {
        let view = store
            .read(cx)
            .terminal(pty_id)
            .map(|pane| pane.read(cx).ssh_activity().clone());
        // pane 已经关了：事件丢弃（nonce 注销前已在路上的那几帧）
        if let Some(view) = view {
            view.update(cx, |view, cx| view.apply(events, cx));
        }
    }
}
