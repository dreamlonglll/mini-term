//! 提示建议的开关与 Codex 采样（R1#42，见 `mt_app_core::agent_session::prompt_suggestion`）。
//!
//! - 开关是进程级一份（设置 →「提示建议」，缺省开）：Claude 进程启动时按它在 initialize 里开建议，
//!   运行中改了就给已启动的 Claude 进程发暂停 / 恢复；关掉时清掉各会话手上的建议；
//! - Codex：回合正常结束后在后台问一次 `thread/sample`，回包到时会话还闲着、最后一个回合还是
//!   这个回合才收（发了新消息、开了新回合的建议已过时）。
//!
//! 与 orca 的差异：orca 只给「有读者在看」的会话生成（切走的会话暂停）；这里的 GUI 会话开着就有
//! 视图，按全局开关一刀切。

use std::sync::Arc;
use std::sync::atomic::Ordering;

use mt_app_core::agent_session::{
    AgentDriverKind, AgentSessionId, DriverEvent, TurnStatus, suggestion_session_idle,
};

use super::{ActiveDriverHandle, AgentSessionManager};

impl AgentSessionManager {
    /// 设置里的「提示建议」开关。
    pub fn prompt_suggestions_enabled(&self) -> bool {
        self.prompt_suggestions.load(Ordering::SeqCst)
    }

    /// 改「提示建议」开关：已启动的 Claude 进程即时暂停 / 恢复，关掉时作废各会话的建议。
    pub fn set_prompt_suggestions(self: &Arc<Self>, enabled: bool) {
        if self.prompt_suggestions.swap(enabled, Ordering::SeqCst) == enabled {
            return;
        }
        let slots: Vec<_> = self
            .sessions
            .read()
            .iter()
            .map(|(id, slot)| (id.clone(), Arc::clone(slot)))
            .collect();
        for (id, slot) in slots {
            if !enabled {
                self.apply_driver_event(&id, DriverEvent::PromptSuggestionCleared);
            }
            if slot.state.read().driver != AgentDriverKind::ClaudeStream {
                continue;
            }
            self.runtime.spawn(async move {
                let process = match &*slot.driver_handle.lock().await {
                    ActiveDriverHandle::Claude(p) => Some(Arc::clone(p)),
                    _ => None,
                };
                if let Some(process) = process {
                    process.set_prompt_suggestions_paused(!enabled).await;
                }
            });
        }
    }

    /// 回合收尾后的钩子（`apply_driver_events_batch` 里调）：Codex 正常结束的回合去要一条建议。
    pub(super) fn sample_prompt_suggestion_after_turn(self: &Arc<Self>, id: &AgentSessionId) {
        if !self.prompt_suggestions_enabled() {
            return;
        }
        let Some(slot) = self.sessions.read().get(id).cloned() else {
            return;
        };
        let turn_id = {
            let st = slot.state.read();
            if st.driver != AgentDriverKind::CodexAppServer || !suggestion_session_idle(&st) {
                return;
            }
            match st.turns.last() {
                Some(turn)
                    if turn.status == TurnStatus::Completed
                        && !turn.id.starts_with("optimistic-") =>
                {
                    turn.id.clone()
                }
                _ => return,
            }
        };
        let mgr = Arc::clone(self);
        let sid = id.clone();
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
