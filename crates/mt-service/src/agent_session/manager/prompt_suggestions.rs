//! 提示建议的开关、读者与 Codex 采样（R1#42，见 `mt_app_core::agent_session::prompt_suggestion`）。
//!
//! - 开关是进程级一份（设置 →「提示建议」，缺省开）；关掉时清掉各会话手上的建议。
//! - **只给有人在看的会话生成**（orca `suggestionReaders` / `promptSuggestionInterestChanged`）：
//!   宿主把「显示在某个 pane 里、且是该处的活动页签」的会话推进来
//!   （[`AgentSessionManager::set_prompt_suggestion_readers`]）。要不要生成 = 开关开着 && 有读者。
//!   后台会话不白花额度（尤其 Codex，每次采样都是一次模型调用）。
//! - Claude：进程启动时按开关在 initialize 里开建议（开着就一直开，变成读者时不必重启进程）；
//!   initialize 答复后立刻按「要不要」同步一次暂停（orca `readyClaudePromptSuggestionPause`，见
//!   `ensure_connected`），之后读者进出 / 开关变化时发 `set_prompt_suggestions_paused`
//!   （只在和上次告诉它的不一样时发）。
//! - Codex：回合正常结束时有读者才问 `thread/sample`；没读者先记下这个回合（orca `unreadTurnId`），
//!   读者回来时会话还闲着、最后一个回合还是它才补问。回包到时会话还闲着、最后一个回合还是这个
//!   回合才收（发了新消息、开了新回合的建议已过时）；读者在这期间走开了照收（orca：留着最新一条，
//!   读者回来时还在）。

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use mt_app_core::agent_session::{
    AgentDriverKind, AgentSessionId, AgentThreadState, DriverEvent, TurnStatus,
    suggestion_session_idle,
};

use super::{ActiveDriverHandle, AgentSessionManager, SessionSlot};

/// Codex 会话此刻可以拿来要建议的回合：会话闲着，最后一个回合正常结束（不是乐观占位）。
fn codex_suggestion_turn(st: &AgentThreadState) -> Option<String> {
    if st.driver != AgentDriverKind::CodexAppServer || !suggestion_session_idle(st) {
        return None;
    }
    st.turns
        .last()
        .filter(|turn| turn.status == TurnStatus::Completed && !turn.id.starts_with("optimistic-"))
        .map(|turn| turn.id.clone())
}

impl AgentSessionManager {
    /// 设置里的「提示建议」开关。
    pub fn prompt_suggestions_enabled(&self) -> bool {
        self.prompt_suggestions.load(Ordering::SeqCst)
    }

    /// 这个会话现在要不要提示建议：开关开着、且有人在看。
    pub fn prompt_suggestions_wanted(&self, id: &AgentSessionId) -> bool {
        self.prompt_suggestions_enabled() && self.prompt_suggestion_readers.read().contains(id)
    }

    /// 这个会话是不是有人在看（宿主上一次推进来的读者集合里有它）。
    pub fn is_prompt_suggestion_reader(&self, id: &AgentSessionId) -> bool {
        self.prompt_suggestion_readers.read().contains(id)
    }

    /// 改「提示建议」开关：已启动的 Claude 进程按「要不要」即时暂停 / 恢复，关掉时作废各会话的建议。
    pub fn set_prompt_suggestions(self: &Arc<Self>, enabled: bool) {
        if self.prompt_suggestions.swap(enabled, Ordering::SeqCst) == enabled {
            return;
        }
        let ids: Vec<_> = self.sessions.read().keys().cloned().collect();
        for id in ids {
            if !enabled {
                self.apply_driver_event(&id, DriverEvent::PromptSuggestionCleared);
            }
            self.sync_claude_prompt_suggestion_pause(&id);
        }
    }

    /// 宿主推进来「现在有人在看」的会话全集（R1#42）：离开的 Claude 会话暂停生成、回来的恢复；
    /// 回来的 Codex 会话补问没人看时结束的那个回合。集合没变什么都不做。
    pub fn set_prompt_suggestion_readers(
        self: &Arc<Self>,
        readers: impl IntoIterator<Item = AgentSessionId>,
    ) {
        let next: HashSet<AgentSessionId> = readers.into_iter().collect();
        let (joined, left) = {
            let mut current = self.prompt_suggestion_readers.write();
            if *current == next {
                return;
            }
            let joined: Vec<_> = next.difference(&current).cloned().collect();
            let left: Vec<_> = current.difference(&next).cloned().collect();
            *current = next;
            (joined, left)
        };
        for id in left.iter().chain(&joined) {
            self.sync_claude_prompt_suggestion_pause(id);
        }
        for id in &joined {
            self.sample_unread_codex_turn(id);
        }
    }

    /// Claude 会话：把进程的暂停态对齐到「要不要」（进程没起来就不管，起来时 `ensure_connected` 会对齐）。
    fn sync_claude_prompt_suggestion_pause(self: &Arc<Self>, id: &AgentSessionId) {
        let Some(slot) = self.sessions.read().get(id).cloned() else {
            return;
        };
        if slot.state.read().driver != AgentDriverKind::ClaudeStream {
            return;
        }
        let mgr = Arc::clone(self);
        let sid = id.clone();
        self.runtime.spawn(async move {
            let process = match &*slot.driver_handle.lock().await {
                ActiveDriverHandle::Claude(p) => Some(Arc::clone(p)),
                _ => None,
            };
            if let Some(process) = process {
                process
                    .sync_prompt_suggestions_paused(|| mgr.prompt_suggestions_wanted(&sid))
                    .await;
            }
        });
    }

    /// 回合收尾后的钩子（`apply_driver_events_batch` 里调）：Codex 正常结束的回合，有人在看就去要
    /// 一条建议，没人看先记下（读者回来再补问，见 [`Self::set_prompt_suggestion_readers`]）。
    pub(super) fn sample_prompt_suggestion_after_turn(self: &Arc<Self>, id: &AgentSessionId) {
        if !self.prompt_suggestions_enabled() {
            return;
        }
        let Some(slot) = self.sessions.read().get(id).cloned() else {
            return;
        };
        let Some(turn_id) = codex_suggestion_turn(&slot.state.read()) else {
            return;
        };
        if !self.is_prompt_suggestion_reader(id) {
            self.codex_unread_suggestion_turns
                .lock()
                .insert(id.clone(), turn_id);
            return;
        }
        self.codex_unread_suggestion_turns.lock().remove(id);
        self.spawn_codex_prompt_suggestion_sample(slot, id.clone(), turn_id);
    }

    /// 读者回到 Codex 会话：没人看时结束的那个回合还是最后一个回合、会话还闲着，就补问一次。
    fn sample_unread_codex_turn(self: &Arc<Self>, id: &AgentSessionId) {
        let Some(turn_id) = self.codex_unread_suggestion_turns.lock().remove(id) else {
            return;
        };
        if !self.prompt_suggestions_wanted(id) {
            return;
        }
        let Some(slot) = self.sessions.read().get(id).cloned() else {
            return;
        };
        if codex_suggestion_turn(&slot.state.read()).as_deref() != Some(turn_id.as_str()) {
            return;
        }
        self.spawn_codex_prompt_suggestion_sample(slot, id.clone(), turn_id);
    }

    fn spawn_codex_prompt_suggestion_sample(
        self: &Arc<Self>,
        slot: Arc<SessionSlot>,
        sid: AgentSessionId,
        turn_id: String,
    ) {
        let mgr = Arc::clone(self);
        self.runtime.spawn(async move {
            let thread_id = match &*slot.driver_handle.lock().await {
                ActiveDriverHandle::Codex { thread_id } => thread_id.clone(),
                _ => return,
            };
            let suggestion = match mgr
                .codex_pool
                .sample_prompt_suggestion(&thread_id, &turn_id)
                .await
            {
                Ok(Some(s)) => s,
                Ok(None) => return,
                Err(err) => {
                    tracing::debug!(session = %sid, error = %format!("{err:#}"), "Codex 提示建议采样未成");
                    return;
                }
            };
            let still_current = {
                let st = slot.state.read();
                mgr.prompt_suggestions_enabled()
                    && suggestion_session_idle(&st)
                    && st.queued_prompts.is_empty()
                    && st.turns.last().is_some_and(|t| t.id == turn_id)
            };
            if still_current {
                mgr.apply_driver_event(&sid, DriverEvent::PromptSuggestion(suggestion));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_app_core::agent_session::{ComposerSubmission, PermissionMode, TurnOutcome};

    use crate::agent_session::{CreateSessionRequest, DriverBinaryConfig};

    fn codex_session(mgr: &Arc<AgentSessionManager>) -> AgentSessionId {
        mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::CodexAppServer,
            cwd: std::env::temp_dir(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        })
        .id
    }

    fn finish_turn(mgr: &Arc<AgentSessionManager>, id: &AgentSessionId, turn_id: &str) {
        mgr.apply_driver_events_batch(
            id,
            vec![
                DriverEvent::TurnStarted {
                    turn_id: turn_id.into(),
                    user_submission: Some(ComposerSubmission {
                        text: "hi".into(),
                        attachments: vec![],
                        steer: false,
                        reply_to: None,
                    }),
                    now_ms: 1000,
                },
                DriverEvent::TurnCompleted {
                    outcome: TurnOutcome::Completed,
                    error: None,
                    cost_usd: None,
                    now_ms: 2000,
                },
            ],
        );
    }

    fn unread(mgr: &AgentSessionManager, id: &AgentSessionId) -> Option<String> {
        mgr.codex_unread_suggestion_turns.lock().get(id).cloned()
    }

    /// 要不要建议 = 开关 && 有人在看；读者集合整份替换。
    #[test]
    fn 要不要建议看开关与读者() {
        let mgr = AgentSessionManager::open_in_memory_shared(DriverBinaryConfig::default());
        let a = codex_session(&mgr);
        let b = codex_session(&mgr);
        assert!(!mgr.prompt_suggestions_wanted(&a), "没人看：不要");
        mgr.set_prompt_suggestion_readers([a.clone()]);
        assert!(mgr.prompt_suggestions_wanted(&a));
        assert!(!mgr.prompt_suggestions_wanted(&b));
        mgr.set_prompt_suggestion_readers([b.clone()]);
        assert!(!mgr.is_prompt_suggestion_reader(&a) && mgr.is_prompt_suggestion_reader(&b));
        mgr.set_prompt_suggestions(false);
        assert!(!mgr.prompt_suggestions_wanted(&b), "关了开关：谁都不要");
    }

    /// Codex：没人看时结束的回合先记下不问；读者回来时取走去补问；开着的回合 / 关页签 / 关开关不留账。
    #[test]
    fn codex_没人看时结束的回合记下_读者回来再问() {
        let mgr = AgentSessionManager::open_in_memory_shared(DriverBinaryConfig::default());
        let a = codex_session(&mgr);

        finish_turn(&mgr, &a, "turn-1");
        assert_eq!(
            unread(&mgr, &a).as_deref(),
            Some("turn-1"),
            "没人看：记下、不问"
        );

        mgr.set_prompt_suggestion_readers([a.clone()]);
        assert_eq!(unread(&mgr, &a), None, "读者回来：取走去补问");

        // 有人看着时结束的回合直接问，不记
        finish_turn(&mgr, &a, "turn-2");
        assert_eq!(unread(&mgr, &a), None);

        // 走开后又结束一个回合 → 记下；关页签清掉
        mgr.set_prompt_suggestion_readers([]);
        finish_turn(&mgr, &a, "turn-3");
        assert_eq!(unread(&mgr, &a).as_deref(), Some("turn-3"));
        mgr.close_tab(&a);
        assert_eq!(unread(&mgr, &a), None, "关页签清掉记账");

        let b = codex_session(&mgr);
        mgr.set_prompt_suggestions(false);
        finish_turn(&mgr, &b, "turn-4");
        assert_eq!(unread(&mgr, &b), None, "开关关着：不记");
    }
}
