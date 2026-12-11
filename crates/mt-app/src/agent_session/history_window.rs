//! 只读历史窗口与「回到实时」（R5#30，orca `use-structured-agent-session-history-window.ts`、
//! `use-native-chat-transcript-navigation.ts` 的 `jumpToLatest` / `returnToLive`）。
//!
//! - 整史查找落到库里还没加载的旧消息时，开一个**只读**的历史窗口：以那个回合结尾的一页（约 200
//!   行）顶替实时尾部画出来，中间那段不加载；实时尾部在后面照常读（manager 的状态继续更新，只是
//!   不画）。窗口里往上滚照样一页页往前翻（也是只读，不并进会话状态）。
//! - 窗口开着时「回到最新」常显，点了回到实时并滚到底；自己发出消息（开着「发送时滚到最新」）、
//!   rail 点了窗口外的消息、查找落到实时尾部里的命中，也都先回到实时。
//! - 每开一次窗口是一代（`history_generation`）：被替换掉的那一代的页、加载状态不会落进新窗口。
//! - 窗口里的回合不给「回到此处」「Fork」「Continue」（这些动作只对实时状态里的回合有效）。

use std::rc::Rc;
use std::sync::Arc;

use gpui::Context;
use mt_app_core::agent_session::{
    AgentRunStatus, AgentThreadState, AgentTurn, MessageAttachment, TimelineItem,
    assistant_reply_prose, local_image_count, rail_message_preview,
    without_sent_image_prompt_markers,
};

use super::rail::RailItem;
use super::{AgentSessionView, OLDER_HISTORY_PAGE_ROWS};

/// 正在显示的只读历史窗口。
pub(super) struct HistoryWindowView {
    /// 窗口里的回合（升序，都是已结束的旧回合）。
    pub turns: Vec<AgentTurn>,
    /// 窗口之前库里还有更早的回合。
    pub has_older: bool,
    /// 实时尾部已加载的用户消息（窗口模式下 rail 照样列出它们，点了先回到实时再跳）。
    pub live_rail: Vec<RailItem>,
}

impl HistoryWindowView {
    /// 窗口画着的回合范围（含两端）。
    pub fn seq_range(&self) -> Option<(u64, u64)> {
        Some((self.turns.first()?.seq, self.turns.last()?.seq))
    }
}

/// 实时尾部里的用户消息，按 rail 的口径（没发出去的不算）。
fn live_rail_items(state: &AgentThreadState) -> Vec<RailItem> {
    let mut out = Vec::new();
    for turn in &state.turns {
        let failed = turn.items.iter().any(|it| {
            matches!(
                it,
                TimelineItem::SystemNotice {
                    notice_kind: mt_app_core::agent_session::NoticeKind::SendFailed,
                    ..
                }
            )
        });
        if failed {
            continue;
        }
        let reply = turn
            .items
            .iter()
            .rev()
            .find_map(|it| match it {
                TimelineItem::AssistantText {
                    markdown,
                    parent_tool_use_id: None,
                    ..
                } => {
                    let prose = assistant_reply_prose(markdown);
                    (!prose.is_empty()).then_some(prose)
                }
                _ => None,
            })
            .unwrap_or_default();
        for item in &turn.items {
            if let TimelineItem::UserMessage {
                id,
                text,
                attachments,
                ..
            } = item
            {
                // 大纲与气泡同一口径：不带这次发送写进去的 `[Image #k]`
                let words = without_sent_image_prompt_markers(text, local_image_count(attachments));
                out.push(RailItem {
                    message_id: format!("{}-{id}", turn.seq),
                    row_ix: None,
                    turn_seq: turn.seq,
                    text: rail_message_preview(&words),
                    has_images: attachments
                        .iter()
                        .any(|a| matches!(a, MessageAttachment::LocalImage { .. })),
                    timestamp_ms: turn.started_at_ms,
                    outline_reply: Some(reply.clone()),
                });
            }
        }
    }
    out
}

impl AgentSessionView {
    pub(super) fn history_window_shown(&self) -> bool {
        self.history_window.is_some()
    }

    /// 时间线该画的状态：窗口开着时是实时状态换上窗口的回合（状态当作空闲、没有挂起的交互，
    /// 窗口里不画活动行 / 等待输入行）；没开窗口返回 `None`（直接画实时状态）。
    pub(super) fn windowed_state(&self, live: &AgentThreadState) -> Option<AgentThreadState> {
        let window = self.history_window.as_ref()?;
        let mut st = live.clone();
        st.turns = window.turns.clone();
        st.has_older_turns = window.has_older;
        st.status = AgentRunStatus::Idle;
        st.pending_interactions.clear();
        Some(st)
    }

    /// 子代理 sheet 用的状态：窗口开着时窗口里的回合也要找得到（窗口里的子代理行同样能开 sheet）。
    pub(super) fn sheet_lookup_state(&self, live: &AgentThreadState) -> Option<AgentThreadState> {
        let window = self.history_window.as_ref()?;
        let mut st = live.clone();
        let mut turns = window.turns.clone();
        turns.extend(live.turns.iter().cloned());
        st.turns = turns;
        Some(st)
    }

    /// 窗口画着的回合范围（窗口没开时 `None`）。
    pub(super) fn history_window_range(&self) -> Option<(u64, u64)> {
        self.history_window
            .as_ref()
            .and_then(HistoryWindowView::seq_range)
    }

    /// 实时状态变了：窗口里的 rail 列表跟上；实时尾部已经把窗口覆盖住（不该发生）或会话被清空
    /// 时回到实时。
    pub(super) fn sync_history_window_with_live(
        &mut self,
        live: &AgentThreadState,
        cx: &mut Context<Self>,
    ) {
        let Some(window) = self.history_window.as_mut() else {
            return;
        };
        let overlapped = match (window.turns.last(), live.turns.first()) {
            (Some(last), Some(first)) => first.seq <= last.seq,
            _ => true,
        };
        if overlapped {
            self.return_to_live(cx);
            return;
        }
        window.live_rail = live_rail_items(live);
    }

    /// 开一个以 `end_seq`（含）结尾的只读历史窗口（后台读库）。读出来时这一代还没被替换才换上；
    /// 换上后重排时间线（查找的落点在重算命中时选中）。读不出来 / 一个回合都没有时作罢，
    /// `on_fail` 收尾（查找据此丢掉落点）。
    pub(super) fn open_history_window(
        &mut self,
        end_seq: u64,
        on_fail: fn(&mut Self, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) {
        self.history_generation += 1;
        let generation = self.history_generation;
        let mgr = Arc::clone(&self.manager);
        let sid = self.id.clone();
        let bg = cx
            .background_executor()
            .spawn(async move { mgr.history_window(&sid, end_seq, OLDER_HISTORY_PAGE_ROWS) });
        cx.spawn(async move |this, cx| {
            let res = bg.await;
            let _ = this.update(cx, |this, cx| {
                if this.history_generation != generation {
                    return;
                }
                match res {
                    Ok(page) if !page.turns.is_empty() => {
                        let live_rail = this
                            .snapshot(cx)
                            .map(|st| live_rail_items(&st))
                            .unwrap_or_default();
                        this.history_window = Some(HistoryWindowView {
                            turns: page.turns,
                            has_older: page.has_more,
                            live_rail,
                        });
                        this.reset_paging_flags();
                        this.replace_all_rows(cx);
                        if let Some(st) = this.snapshot(cx)
                            && let Some(windowed) = this.windowed_state(&st)
                        {
                            this.schedule_file_path_verification(&windowed, cx);
                        }
                    }
                    Ok(_) => on_fail(this, cx),
                    Err(err) => {
                        tracing::warn!(error = %format!("{err:#}"), "读取历史窗口失败");
                        on_fail(this, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 回到实时（orca `returnToLive`）：丢掉窗口、按实时状态重排时间线。滚动交给调用方。
    pub(super) fn return_to_live(&mut self, cx: &mut Context<Self>) {
        if self.history_window.take().is_none() {
            return;
        }
        self.history_generation += 1;
        self.reset_paging_flags();
        self.replace_all_rows(cx);
        cx.notify();
    }

    /// 「回到最新」：窗口开着先回到实时，再滚到底恢复跟随（orca `jumpToLatest`）。
    pub(super) fn jump_to_latest(&mut self, cx: &mut Context<Self>) {
        self.return_to_live(cx);
        self.scroller_state
            .update(cx, |sc, cx| sc.scroll_to_end(cx));
        cx.notify();
    }

    /// 窗口里往上翻一页（只读，不并进会话状态）。
    pub(super) fn trigger_load_older_window(&mut self, cx: &mut Context<Self>) {
        let Some(before) = self
            .history_window
            .as_ref()
            .and_then(|w| w.turns.first())
            .map(|t| t.seq)
        else {
            return;
        };
        if self.older_loading {
            return;
        }
        self.begin_older_loading(cx);
        let generation = self.history_generation;
        let mgr = Arc::clone(&self.manager);
        let sid = self.id.clone();
        let bg = cx
            .background_executor()
            .spawn(async move { mgr.history_window_older(&sid, before, OLDER_HISTORY_PAGE_ROWS) });
        cx.spawn(async move |this, cx| {
            let res = bg.await;
            let _ = this.update(cx, |this, cx| {
                if this.history_generation != generation {
                    return;
                }
                this.older_loading = false;
                this.older_spinner_visible = false;
                this.older_spinner_task = None;
                match res {
                    Ok(page) => {
                        this.older_load_error = None;
                        this.older_autoload_paused = page.turns.is_empty();
                        if let Some(window) = this.history_window.as_mut() {
                            let first = window.turns.first().map_or(u64::MAX, |t| t.seq);
                            let mut merged: Vec<AgentTurn> =
                                page.turns.into_iter().filter(|t| t.seq < first).collect();
                            merged.append(&mut window.turns);
                            window.turns = merged;
                            window.has_older = page.has_more;
                        }
                        if let Some(st) = this.snapshot(cx) {
                            this.apply_older_page(&st, cx);
                            if let Some(windowed) = this.windowed_state(&st) {
                                this.schedule_file_path_verification(&windowed, cx);
                            }
                        }
                    }
                    Err(err) => {
                        this.older_load_error = Some(err.to_string());
                        this.older_autoload_paused = true;
                        this.refresh_history_loader_row(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 切换窗口 / 实时时清掉上一边的分页状态（那边还在路上的页按代号作废）。
    fn reset_paging_flags(&mut self) {
        self.older_loading = false;
        self.older_spinner_visible = false;
        self.older_spinner_task = None;
        self.older_load_error = None;
        self.older_autoload_paused = false;
    }

    /// 整个换掉时间线的行（窗口 ↔ 实时，两边的行没有对应关系，不做增量）。
    pub(super) fn replace_all_rows(&mut self, cx: &mut Context<Self>) {
        let Some(st) = self.snapshot(cx) else {
            return;
        };
        let now_ms = chrono::Utc::now().timestamp_millis();
        let next = self.project_rows_for_state(&st, now_ms);
        let len = next.len();
        self.cached_rows = Rc::new(next);
        self.last_seen_revision = self.manager.session_revision(&self.id);
        self.scroller_state.update(cx, |sc, cx| sc.reset(len, cx));
        if self.find_bar_open {
            self.recompute_find_matches(false, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use gpui::AppContext as _;
    use mt_app_core::agent_session::{
        AgentDriverKind, AgentSessionId, ComposerSubmission, DriverEvent, PermissionMode,
        TurnOutcome,
    };
    use mt_service::agent_session::{AgentSessionManager, CreateSessionRequest};

    use super::super::AgentSessionView;
    use super::super::timeline::TimelineRow;
    use crate::store::AppStore;

    fn finished_turn(
        mgr: &Arc<AgentSessionManager>,
        id: &AgentSessionId,
        n: usize,
        user: &str,
        answer: &str,
    ) {
        mgr.apply_driver_events_batch(
            id,
            vec![
                DriverEvent::TurnStarted {
                    turn_id: format!("t{n}"),
                    user_submission: Some(ComposerSubmission {
                        text: user.into(),
                        attachments: vec![],
                        steer: false,
                        reply_to: None,
                    }),
                    now_ms: 1000 + n as i64,
                },
                DriverEvent::TextDelta {
                    item_id: format!("a{n}"),
                    delta: answer.into(),
                },
                DriverEvent::TurnCompleted {
                    outcome: TurnOutcome::Completed,
                    error: None,
                    cost_usd: None,
                    now_ms: 2000 + n as i64,
                },
            ],
        );
    }

    fn user_bubble_seqs(
        view: &gpui::Entity<AgentSessionView>,
        vcx: &gpui::VisualTestContext,
    ) -> Vec<u64> {
        view.read_with(vcx, |v, _| {
            v.cached_rows
                .iter()
                .filter_map(|r| match r {
                    TimelineRow::UserBubble { turn_seq, .. } => Some(*turn_seq),
                    _ => None,
                })
                .collect()
        })
    }

    /// R5#30：查找落到库里还没加载的旧消息 → 开以它结尾的只读历史窗口（实时尾部不动），窗口里选中
    /// 它；窗口开着时「回到最新」常显、窗口里的回合不给回到此处 / Fork；点「回到最新」回到实时尾部，
    /// 查找的当前项仍记得那一处（落回整史命中）。
    #[gpui::test]
    fn r5_30_查找落到未加载的旧消息时开只读历史窗口_回到最新回到实时(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);
        cx.update(crate::toast::init);
        cx.update(crate::menu::init);
        let store = cx.new(|cx| AppStore::git_test_store(mt_config::AppConfig::default(), cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));
        let mgr = store.read_with(cx, |s, _| s.agent_manager());
        let created = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::ClaudeStream,
            cwd: std::env::temp_dir(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: false,
        });
        let id = created.id.clone();
        finished_turn(&mgr, &id, 1, "远古的问题 needle", "远古的回答");
        for n in 2..=100 {
            finished_turn(&mgr, &id, n, &format!("问题 {n}"), &format!("回答 {n}"));
        }
        mgr.flush_persistence();
        // 关掉再打开：只分页读回最近一段，更早的留在库里
        mgr.close_tab(&id);
        mgr.flush_persistence();
        let reopened = mgr.reopen_session(&id).unwrap().unwrap();
        assert!(reopened.has_older_turns);
        let first_live = reopened.turns.first().unwrap().seq;
        assert!(first_live > 1);

        let (view, vcx) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(id.clone(), store.clone(), mgr.clone(), window, cx)
        });
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert_eq!(
            user_bubble_seqs(&view, vcx).first().copied(),
            Some(first_live)
        );

        vcx.update(|window, cx| view.update(cx, |v, cx| v.open_chat_find_bar(window, cx)));
        vcx.simulate_input("needle");
        // 画着的一处都没有：整史答案（100ms 后问库）到了直接落到那一处 → 开历史窗口
        for _ in 0..3 {
            vcx.background_executor
                .advance_clock(Duration::from_millis(200));
            vcx.run_until_parked();
        }
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert!(
            view.read_with(&*vcx, |v, _| v.history_window_shown()),
            "开了历史窗口"
        );
        assert_eq!(
            user_bubble_seqs(&view, vcx),
            vec![1],
            "窗口以命中的回合结尾"
        );
        assert_eq!(
            view.read_with(&*vcx, |v, _| (v.find.total(), v.find.current_drawn())),
            (1, Some(0))
        );
        // 窗口里的行只读：不给 Fork
        assert!(
            view.read_with(&*vcx, |v, _| v.cached_rows.iter().all(|r| !matches!(
                r,
                TimelineRow::AssistantMessage {
                    fork_seq: Some(_),
                    ..
                }
            )))
        );
        // 实时尾部没被并进旧回合
        assert_eq!(
            mgr.snapshot(&id).unwrap().turns.first().map(|t| t.seq),
            Some(first_live)
        );

        // 「回到最新」：回到实时尾部，当前项落回整史命中（之前那段的第 1 处）
        vcx.update(|_, cx| view.update(cx, |v, cx| v.jump_to_latest(cx)));
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert!(!view.read_with(&*vcx, |v, _| v.history_window_shown()));
        assert_eq!(
            user_bubble_seqs(&view, vcx).first().copied(),
            Some(first_live)
        );
        assert_eq!(
            view.read_with(&*vcx, |v, _| (
                v.find.before.total(),
                v.find.current,
                v.find.current_drawn()
            )),
            (1, 0, None)
        );

        // 再按 Enter（下一处，首尾相接还是它）：又开窗口落过去
        vcx.update(|_, cx| view.update(cx, |v, cx| v.step_find_match(1, cx)));
        for _ in 0..3 {
            vcx.background_executor
                .advance_clock(Duration::from_millis(200));
            vcx.run_until_parked();
        }
        assert!(view.read_with(&*vcx, |v, _| v.history_window_shown()));
        assert_eq!(
            view.read_with(&*vcx, |v, _| v.find.current_drawn()),
            Some(0)
        );
    }
}
