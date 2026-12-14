//! SSH 交互浮层：把 AI 经 mini-term-ssh skill（`mt-ssh-cli`）发给服务器的命令与输出显示在悬浮框里。
//!
//! 本地 TCP 监听与 nonce 生命周期已下沉至 [`mt_service::ssh_activity`]，本模块只保留
//! GPUI 事件泵与浮层视图 [`SshActivityView`]。
//!
//! 事件按归属（[`wire::FeedOwner`]）分发：本地终端 → 该 pane 自己的浮层；GUI 会话 → `AppStore`
//! 按会话保管的浮层（第一条记录到达时才建）；共享 agent 进程（agy）→ `start` 时由会话管理器按
//! 在跑的工具判定归哪个会话（`AgentSessionManager::route_shared_ssh_call`），同一次调用的后续
//! 事件按连接编号跟着走。

mod view;

use std::collections::HashMap;

use futures::StreamExt as _;
use gpui::{App, Entity};
use mt_app_core::agent_session::AgentSessionId;
use mt_service::ssh_activity::wire::{FeedEvent, FeedOwner};

pub use mt_service::ssh_activity::{feed_env, forget_pty, model, wire};
pub use view::{ButtonState, SshActivityView};

use crate::store::AppStore;

/// 起监听 + 起 UI 线程上的事件泵。`main` 里在 `AppStore` 装好之后、任何 PTY 起来之前调一次。
pub fn start(cx: &mut App) {
    let Some(mut rx) = mt_service::ssh_activity::start() else {
        return;
    };
    // 后台线程 → UI 线程：每次醒来把排队的事件一次抽干，
    // 按浮层分组交给各自的视图（同一浮层的一批事件只 update 一次）。
    cx.spawn(async move |cx| {
        // 共享 agent 进程上的调用：`start` 时判定的会话（连接编号 → 会话），收尾时摘掉
        let mut shared_calls: HashMap<u64, AgentSessionId> = HashMap::new();
        while let Some(first) = rx.next().await {
            let mut batch = vec![first];
            while let Ok(more) = rx.try_recv() {
                batch.push(more);
            }
            cx.update(|cx| dispatch(batch, &mut shared_calls, cx));
        }
    })
    .detach();
}

fn dispatch(batch: Vec<FeedEvent>, shared_calls: &mut HashMap<u64, AgentSessionId>, cx: &mut App) {
    let groups = mt_service::ssh_activity::group_events_by_owner(batch);
    let store = AppStore::global(cx);
    for (owner, events) in groups {
        match owner {
            FeedOwner::Pty(pty_id) => {
                let view = store
                    .read(cx)
                    .terminal(pty_id)
                    .map(|pane| pane.read(cx).ssh_activity().clone());
                // pane 已经关了：事件丢弃（nonce 注销前已在路上的那几帧）
                if let Some(view) = view {
                    view.update(cx, |view, cx| view.apply(events, cx));
                }
            }
            FeedOwner::Agent(sid) => {
                apply_to_agent(&store, AgentSessionId(sid.to_string()), events, cx);
            }
            FeedOwner::SharedAgent(key) => {
                let manager = store.read(cx).agent_manager();
                let routed = route_shared(events, shared_calls, |info| {
                    manager.route_shared_ssh_call(&key, info)
                });
                for (sid, events) in routed {
                    apply_to_agent(&store, sid, events, cx);
                }
            }
        }
    }
}

/// 共享进程上的一批事件逐条定归属，再按会话合并（保序）。`start` 判不出会话的那次调用，
/// 后续事件一并丢弃。
fn route_shared<K: Clone + PartialEq>(
    events: Vec<FeedEvent>,
    shared_calls: &mut HashMap<u64, K>,
    mut route: impl FnMut(&wire::StartInfo) -> Option<K>,
) -> Vec<(K, Vec<FeedEvent>)> {
    let mut routed: Vec<(K, Vec<FeedEvent>)> = Vec::new();
    for event in events {
        let target = match &event {
            FeedEvent::Start { call, info, .. } => {
                let target = route(info);
                if let Some(key) = &target {
                    shared_calls.insert(*call, key.clone());
                }
                target
            }
            FeedEvent::Output { call, .. } => shared_calls.get(call).cloned(),
            FeedEvent::End { call, .. } | FeedEvent::Interrupted { call, .. } => {
                shared_calls.remove(call)
            }
        };
        let Some(key) = target else {
            continue;
        };
        match routed.iter_mut().find(|(k, _)| *k == key) {
            Some((_, list)) => list.push(event),
            None => routed.push((key, vec![event])),
        }
    }
    routed
}

/// 交给会话的浮层（没有就建；会话已经关了则丢弃）。
fn apply_to_agent(
    store: &Entity<AppStore>,
    sid: AgentSessionId,
    events: Vec<FeedEvent>,
    cx: &mut App,
) {
    let view = store.update(cx, |store, cx| store.ensure_agent_ssh_activity(&sid, cx));
    if let Some(view) = view {
        view.update(cx, |view, cx| view.apply(events, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use wire::{EndInfo, Op, StartInfo, Stream};

    fn owner() -> FeedOwner {
        FeedOwner::SharedAgent(Arc::from("agy"))
    }

    fn start(call: u64, command: &str) -> FeedEvent {
        FeedEvent::Start {
            owner: owner(),
            call,
            info: StartInfo {
                op: Op::Exec,
                connection: "prod".into(),
                command: Some(command.into()),
                cwd: None,
                timeout_secs: None,
                local_path: None,
                remote_path: None,
            },
        }
    }

    fn out(call: u64) -> FeedEvent {
        FeedEvent::Output {
            owner: owner(),
            call,
            stream: Stream::Stdout,
            data: b"x".to_vec(),
        }
    }

    fn end(call: u64) -> FeedEvent {
        FeedEvent::End {
            owner: owner(),
            call,
            end: EndInfo::default(),
            dropped: false,
        }
    }

    /// 共享进程的调用：`start` 时定下的会话，后续输出 / 收尾跟着它走，收尾后摘掉；
    /// 判不出会话的那次调用整条丢弃；跨批次也认得。
    #[test]
    fn 共享进程的事件按start时的判定归会话() {
        let mut calls = HashMap::new();
        let route = |info: &StartInfo| match info.command.as_deref() {
            Some("ls") => Some("a"),
            Some("df") => Some("b"),
            _ => None,
        };
        let first = route_shared(
            vec![
                start(1, "ls"),
                start(2, "df"),
                out(1),
                start(3, "??"),
                out(3),
                out(2),
            ],
            &mut calls,
            route,
        );
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].0, "a");
        assert_eq!(
            first[0].1.iter().map(FeedEvent::call).collect::<Vec<_>>(),
            [1, 1]
        );
        assert_eq!(first[1].0, "b");
        assert_eq!(
            first[1].1.iter().map(FeedEvent::call).collect::<Vec<_>>(),
            [2, 2]
        );
        assert_eq!(calls.len(), 2, "判不出的那次不记");

        // 下一批：1 收尾、2 还在输出、3 的收尾照样丢
        let second = route_shared(vec![end(1), out(2), end(3)], &mut calls, route);
        assert_eq!(
            second
                .iter()
                .map(|(k, evs)| (*k, evs.len()))
                .collect::<Vec<_>>(),
            [("a", 1), ("b", 1)]
        );
        assert_eq!(calls.len(), 1, "收尾之后摘掉");
        assert!(calls.contains_key(&2));
    }
}
