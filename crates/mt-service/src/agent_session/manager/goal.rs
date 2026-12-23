//! 会话目标的改动入口（R5#7 / R1#45）。
//!
//! - Codex（宿主管目标）：走 `thread/goal/*` 协议，冷态先连上（新会话设目标 = 直接开始干活）；
//! - Claude / Antigravity（目标归 agent 自己的 `/goal`）：改动 = 发一条 `/goal …` 消息，与输入框
//!   发送同一条路（运行中进排队）。没有对应命令的改动（Claude 没有暂停）报不支持。

use std::sync::Arc;

use anyhow::{Result, anyhow};
use futures::channel::oneshot;
use mt_app_core::agent_session::{
    AgentSessionId, ComposerSubmission, DriverEvent, GoalChange, GoalStatusChange,
    ThreadGoalStatus, agent_owned_goal_command, goal_host_changes,
};

use super::{ActiveDriverHandle, AgentSessionManager, SubmissionRoute};

impl AgentSessionManager {
    /// 改会话目标，结果经回执交回（失败时是给用户看的原因）。
    pub fn change_thread_goal(
        self: &Arc<Self>,
        id: &AgentSessionId,
        change: GoalChange,
    ) -> oneshot::Receiver<std::result::Result<(), String>> {
        let (tx, rx) = oneshot::channel();
        let Some(driver) = self.snapshot(id).map(|st| st.driver) else {
            let _ = tx.send(Err(format!("会话不存在: {id}")));
            return rx;
        };
        if !goal_host_changes(driver) {
            let res = match agent_owned_goal_command(&change, false) {
                Some(text) => {
                    let route = self.send_submission(
                        id,
                        ComposerSubmission {
                            text,
                            ..ComposerSubmission::default()
                        },
                    );
                    if route == SubmissionRoute::Dropped {
                        Err(mt_i18n::t("agentSession", "goalChangeFailed").to_string())
                    } else {
                        Ok(())
                    }
                }
                None => Err(mt_i18n::t("agentSession", "goalChangeUnsupported").to_string()),
            };
            let _ = tx.send(res);
            return rx;
        }
        let mgr = Arc::clone(self);
        let sid = id.clone();
        self.runtime.spawn(async move {
            let res = mgr
                .change_codex_goal(&sid, change)
                .await
                .map_err(|err| format!("{err:#}"));
            let _ = tx.send(res);
        });
        rx
    }

    async fn change_codex_goal(
        self: &Arc<Self>,
        id: &AgentSessionId,
        change: GoalChange,
    ) -> Result<()> {
        self.ensure_connected(id).await?;
        let slot = self
            .sessions
            .read()
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow!("会话不存在: {id}"))?;
        let (cwd, replaces_goal) = {
            let st = slot.state.read();
            (
                st.cwd.clone(),
                matches!(change, GoalChange::Set(_)) && st.thread_goal.is_some(),
            )
        };
        let guard = slot.driver_handle.lock().await;
        let ActiveDriverHandle::Codex { thread_id } = &*guard else {
            return Err(anyhow!("会话未连接"));
        };
        // 目标一开跑，回合就由 Codex 自己开、沿用线程上的权限：先把用户此刻选的档装上去，
        // 装不上就不开（否则可能按早先的「完全访问」跑）。持着句柄锁做，与切档同序
        if matches!(
            change,
            GoalChange::Set(_) | GoalChange::Status(GoalStatusChange::Resume)
        ) {
            let mode = slot.state.read().permission_mode;
            self.codex_pool
                .sync_thread_permissions(&cwd, thread_id, mode)
                .await
                .map_err(|err| {
                    anyhow!(mt_i18n::tr!(
                        "agentSession",
                        "noticeSetPermissionFailed",
                        err = format!("{err:#}")
                    ))
                })?;
        }
        let thread_id = thread_id.clone();
        drop(guard);
        let snapshot = self
            .codex_pool
            .change_thread_goal(&cwd, &thread_id, &change, replaces_goal)
            .await?;
        if let Some(goal) = snapshot {
            self.apply_driver_event(id, DriverEvent::ThreadGoalUpdated { goal });
        }
        Ok(())
    }

    /// Stop 之前把 Codex 在跑的目标暂停（orca `stopCodexGoal`）：不暂停的话打断当前回合后
    /// Codex 马上又开下一回合。尽力而为，失败只记日志、照常打断。
    pub(super) async fn pause_codex_goal_for_stop(
        self: &Arc<Self>,
        id: &AgentSessionId,
        cwd: &std::path::Path,
        thread_id: &str,
    ) {
        let active = self.snapshot(id).is_some_and(|st| {
            st.thread_goal
                .as_ref()
                .is_some_and(|g| g.status == ThreadGoalStatus::Active)
        });
        if !active {
            return;
        }
        match self.codex_pool.pause_active_goal(cwd, thread_id).await {
            Ok(Some(goal)) => {
                self.apply_driver_event(id, DriverEvent::ThreadGoalUpdated { goal: Some(goal) });
            }
            Ok(None) => {}
            Err(err) => eprintln!("[agent-session] Stop 前暂停目标失败: {err:#}"),
        }
    }
}
