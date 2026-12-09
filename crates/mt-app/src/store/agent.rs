//! GUI Agent Session 在 `AppStore` 层的状态聚合、事件消费与提醒中心接线。

use std::collections::HashMap;
use std::sync::Arc;

use gpui::Context;
use mt_app_core::agent_session::{
    AgentDriverKind, AgentRunStatus, AgentSessionId, AgentThreadState,
};
use mt_service::agent_session::{AgentManagerEvent, AgentSessionManager};

use crate::notify::{PaneRef, StatusTransition};
use crate::tree::{PaneStatus, StatusLight};

use super::events::StoreChanged;
use super::{AppStore, PendingAlert, StoreEvent};

/// `AppStore` 缓存的单个 GUI 会话轻量摘要（供标题栏胶囊、项目树灯、托盘与去重零分配查询）。
#[derive(Clone, Debug)]
pub struct AgentTabSummary {
    pub id: AgentSessionId,
    pub tracker_id: String,
    pub project_id: String,
    pub driver: AgentDriverKind,
    pub title: String,
    pub cli_session_id: Option<String>,
    pub run_status: AgentRunStatus,
    pub pane_status: PaneStatus,
    pub attention: bool,
    pub light: StatusLight,
}

impl AgentTabSummary {
    pub fn from_state(st: &AgentThreadState) -> Self {
        Self {
            id: st.id.clone(),
            tracker_id: st.id.tracker_id(),
            project_id: st.project_id.clone(),
            driver: st.driver,
            title: st.title.clone(),
            cli_session_id: st.cli_session_id.clone(),
            run_status: st.status,
            pane_status: st.status.to_pane_status(),
            attention: st.needs_attention(),
            light: st.status_light(),
        }
    }
}

impl AppStore {
    pub fn agent_manager(&self) -> Arc<AgentSessionManager> {
        Arc::clone(&self.agent_manager)
    }

    pub fn agent_summary(&self, id: &AgentSessionId) -> Option<&AgentTabSummary> {
        self.agent_summaries.get(id)
    }

    pub fn project_agent_sessions(&self, project_id: &str) -> Vec<AgentThreadState> {
        self.agent_manager.project_sessions(project_id)
    }

    /// 按底层 CLI session id 查找是否正开在某个 GUI 页签里（供 `SessionPanel` 活会话去重）。
    pub fn find_live_agent_session(
        &self,
        cli_session_id: &str,
    ) -> Option<(String, AgentSessionId, StatusLight)> {
        self.agent_summaries.values().find_map(|s| {
            (s.cli_session_id.as_deref() == Some(cli_session_id))
                .then(|| (s.project_id.clone(), s.id.clone(), s.light))
        })
    }

    /// GUI 会话页签上是否有「已完成未看」绿点。
    pub fn is_agent_unseen_done(&self, id: &AgentSessionId) -> bool {
        self.done.is_unseen(&id.tracker_id())
    }

    /// 告知 store 当前窗口是否正停在某个 GUI Session 页签上（同步清除未看绿点）。
    pub fn set_active_agent_tab(
        &mut self,
        id: Option<AgentSessionId>,
        cx: &mut Context<Self>,
    ) {
        if self.active_agent_tab_id == id {
            return;
        }
        self.active_agent_tab_id = id.clone();
        if let Some(sid) = id {
            let tid = sid.tracker_id();
            if self.done.is_unseen(&tid) {
                self.done.mark_seen(&tid);
                cx.changed(StoreEvent::DoneChanged);
            }
        }
    }

    /// 供 `store::ai::pane_refs` 追加所有活跃 GUI 会话的 `PaneRef`。
    pub(super) fn append_agent_pane_refs<'a>(
        &'a self,
        only_project: Option<&str>,
        out: &mut Vec<PaneRef<'a>>,
    ) {
        for s in self.agent_summaries.values() {
            if only_project.is_some_and(|only| only != s.project_id.as_str()) {
                continue;
            }
            // Detached 的冷态页签未进入活跃 AI 状态，不推入 AI 项目聚合（但仍保留在页签条）
            if s.run_status == AgentRunStatus::Detached && !s.attention {
                continue;
            }
            out.push(PaneRef {
                project_id: s.project_id.as_str(),
                pane_id: s.tracker_id.as_str(),
                status: s.pane_status,
                attention: s.attention,
            });
        }
    }

    /// 重新同步全部 GUI 会话轻量摘要与各 `ProjectState::agent_lights`。
    pub(crate) fn sync_agent_summaries(&mut self) {
        let all = self.agent_manager.all_snapshots();
        let mut next_map: HashMap<AgentSessionId, AgentTabSummary> =
            HashMap::with_capacity(all.len());
        let mut lights_by_proj: HashMap<String, Vec<StatusLight>> = HashMap::new();

        for st in &all {
            let summary = AgentTabSummary::from_state(st);
            if summary.light != StatusLight::Idle {
                lights_by_proj
                    .entry(summary.project_id.clone())
                    .or_default()
                    .push(summary.light);
            }
            next_map.insert(summary.id.clone(), summary);
        }

        self.agent_summaries = next_map;
        for (pid, pstate) in self.project_states.iter_mut() {
            pstate.agent_lights = lights_by_proj.remove(pid).unwrap_or_default();
        }
    }

    /// 消费一条来自 `AgentSessionManager` 的事件：更新摘要、推进 `DoneTracker`、发射事件并返回提醒。
    pub(super) fn apply_agent_manager_event(
        &mut self,
        ev: AgentManagerEvent,
        cx: &mut Context<Self>,
    ) -> Option<PendingAlert> {
        if ev.structural_changed || ev.status_notice.is_some() {
            self.sync_agent_summaries();
        }

        let mut alert_out: Option<PendingAlert> = None;

        if let Some(notice) = ev.status_notice {
            let tracker_id = ev.session_id.tracker_id();
            let pane_focused = self.active_agent_tab_id.as_ref() == Some(&ev.session_id);
            let project_active = self.active_project_id.as_deref() == Some(ev.project_id.as_str());
            let plan = self.done.apply(
                &StatusTransition {
                    pane_id: &tracker_id,
                    old_status: notice.old_status,
                    new_status: notice.new_status,
                    old_attention: notice.old_attention,
                    cause: notice.cause,
                    window_focused: self.window_focused,
                    pane_focused,
                    project_active,
                },
                &self.notify_prefs(),
            );
            if plan.mark_needs_attention {
                if let Some(pstate) = self.project_states.get_mut(&ev.project_id) {
                    pstate.needs_attention = true;
                }
            }
            if !plan.is_empty() {
                let project_name = self
                    .project(&ev.project_id)
                    .map(|p| p.name.clone())
                    .unwrap_or_else(|| ev.project_id.clone());
                let (agent_label, tab_title) = self
                    .agent_summaries
                    .get(&ev.session_id)
                    .map(|s| (Some(s.driver.label().to_string()), s.title.clone()))
                    .unwrap_or_else(|| (None, String::new()));
                let remote = plan.remote.map(|kind| crate::remote_notify::RemoteAlert {
                    config: self.config.remote_notify.clone(),
                    message: crate::remote_notify::compose(
                        kind,
                        notice.cause,
                        &project_name,
                        agent_label.as_deref(),
                        &tab_title,
                        None,
                    ),
                });
                alert_out = Some(PendingAlert {
                    plan,
                    project_name,
                    project_id: ev.project_id.clone(),
                    sound_path: self.config.ai_completion_sound_path.clone(),
                    remote,
                });
            }
        }

        if ev.structural_changed {
            cx.changed(StoreEvent::AgentSessionsChanged);
        } else if ev.content_changed {
            // 静默事件：只唤醒订阅它的 AgentSessionView，不触发全窗口重排
            cx.changed(StoreEvent::AgentSessionContentChanged);
        }

        alert_out
    }
}
