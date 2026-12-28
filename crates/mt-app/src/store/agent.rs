//! GUI Agent Session 在 `AppStore` 层的 pane 挂载、视图保活、状态同步与提醒中心接线。
//!
//! GUI 会话与终端 tab 同级居住在 `SplitNode::Leaf` 中（`PaneState::agent_session_id = Some(id)`，
//! `PaneState::id = id.tracker_id()`），从而天然共享拖拽排序、四边分屏、最大化、多面板、
//! 状态灯、项目切换器与 `DoneTracker`。视图实体 `Entity<AgentSessionView>` 保活在
//! `AppStore::agent_views`（与 `AppStore::terminals` 同构），移动/分屏/切换绝不重建视图。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui::{App, AppContext as _, Context, Entity, Window};
use mt_app_core::agent_session::{AgentDriverKind, AgentSessionId, AgentThreadState};
use mt_app_core::subagent_tabs::parse_subagent_session_id;
use mt_service::agent_session::{AgentManagerEvent, AgentSessionManager};

use crate::agent_session::{AgentSessionView, AgentViewEvent};
use crate::notify::StatusTransition;
use crate::ssh_activity::SshActivityView;
use crate::tree::{AiSessionRef, PaneState, PaneStatus, ProjectPanel, SplitNode, StatusLight};

use super::events::StoreChanged;
use super::{AlertOrigin, AlertSource, AppStore, PendingAlert, StoreEvent};

/// `AppStore` 缓存的单个 GUI 会话轻量摘要（供页签标题、状态同步与 `SessionPanel` 去重查询）。
#[derive(Clone, Debug)]
pub struct AgentTabSummary {
    pub id: AgentSessionId,
    pub project_id: String,
    pub driver: AgentDriverKind,
    pub title: String,
    pub cli_session_id: Option<String>,
    pub cwd: String,
    pub pane_status: PaneStatus,
    pub attention: bool,
    pub light: StatusLight,
}

impl AgentTabSummary {
    pub fn from_state(st: &AgentThreadState) -> Self {
        Self {
            id: st.id.clone(),
            project_id: st.project_id.clone(),
            driver: st.driver,
            // 分叉出来的会话名字前带「Fork ·」（orca `forkMarkedNameText`）
            title: if st.forked_from.is_some() {
                crate::i18n::tr!("agentSession", "forkMarkedName", name = st.title.as_str())
            } else {
                st.title.clone()
            },
            cli_session_id: st.cli_session_id.clone(),
            cwd: st.cwd.to_string_lossy().into_owned(),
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

    /// 读取本机可用的 GUI Agent 驱动列表（缓存，按展示顺序）。
    pub fn available_gui_drivers(&self) -> Vec<AgentDriverKind> {
        self.agent_manager.available_drivers()
    }

    /// 在后台静默刷新可用 GUI Agent 驱动缓存（不阻塞 UI 线程）。
    pub fn refresh_available_gui_drivers(&self) {
        self.agent_manager.refresh_available_drivers();
    }

    /// 选择快捷键直开 GUI 会话时优先使用的驱动：沿用最近打开过的可用驱动，否则取第一个可用项。
    pub fn preferred_gui_driver(&self) -> Option<AgentDriverKind> {
        let available = self.available_gui_drivers();
        if let Some(last) = self.last_gui_driver
            && available.contains(&last)
        {
            return Some(last);
        }
        available.into_iter().next()
    }

    /// 记下用户最近打开的 GUI 驱动，供后续快捷键沿用。
    pub fn note_gui_driver_used(&mut self, driver: AgentDriverKind) {
        self.last_gui_driver = Some(driver);
    }

    pub fn agent_view(&self, id: &AgentSessionId) -> Option<&Entity<AgentSessionView>> {
        self.agent_views.get(id)
    }

    /// 某个 GUI 会话的 SSH 交互浮层；还没有过记录时 `None`（标题栏不画按钮、聊天区不挂浮层）。
    pub fn agent_ssh_activity(&self, id: &AgentSessionId) -> Option<&Entity<SshActivityView>> {
        self.agent_ssh_activity.get(id)
    }

    /// 第一条记录到达时给会话建浮层。会话已经不在了返回 `None`（事件丢弃）。
    pub fn ensure_agent_ssh_activity(
        &mut self,
        id: &AgentSessionId,
        cx: &mut Context<Self>,
    ) -> Option<Entity<SshActivityView>> {
        if let Some(existing) = self.agent_ssh_activity.get(id) {
            return Some(existing.clone());
        }
        if !self.agent_summaries.contains_key(id) && self.agent_manager.snapshot(id).is_none() {
            return None;
        }
        let mono_font = self.terminal_style().font_family;
        // 视图已经建过就把输入框当焦点归宿；还没建的等 `ensure_agent_view` 补上
        let focus = self
            .agent_views
            .get(id)
            .map(|view| view.read(cx).composer_focus_handle(cx));
        let key = format!("agent-{id}");
        let view = cx.new(|_| SshActivityView::new(key, focus, mono_font));
        self.agent_ssh_activity.insert(id.clone(), view.clone());
        // 新建的浮层还没挂进树里，它自己的 notify 传不到标题栏：让会话视图重画（沿视图路径连同
        // 标题栏所在的终端区一起），浮层随之挂上、按钮随之出现
        if let Some(agent_view) = self.agent_views.get(id) {
            agent_view.update(cx, |agent_view, cx| agent_view.mount_ssh_activity(cx));
        }
        Some(view)
    }

    /// 按底层 CLI session id 查找是否正开在某个 GUI 会话 tab 里（供 `SessionPanel` 活会话去重）。
    pub fn find_live_agent_session(
        &self,
        cli_session_id: &str,
    ) -> Option<(String, AgentSessionId, StatusLight)> {
        self.agent_summaries.values().find_map(|s| {
            (s.cli_session_id.as_deref() == Some(cli_session_id))
                .then(|| (s.project_id.clone(), s.id.clone(), s.light))
        })
    }

    /// 按 `AgentSessionId` 反查所在项目与 pane id（全局唯一）。
    pub fn find_agent_pane(&self, id: &AgentSessionId) -> Option<(String, String)> {
        let pane_id = id.tracker_id();
        self.project_states.iter().find_map(|(pid, state)| {
            state
                .pane(&pane_id)
                .is_some()
                .then(|| (pid.clone(), pane_id.clone()))
        })
    }

    /// 指定 GUI Agent Session 是否正显示在当前窗口某个可见叶子中（P0-1 隐藏视图跳过刷新）。
    ///
    /// 若会话尚未挂载进 `project_states`（例如独立视图单测），视作可见以免阻断测试。
    pub fn is_agent_pane_visible(&self, id: &AgentSessionId) -> bool {
        // 子代理页签不在任何布局里,只可能摆在活动 worktree 项目的宿主组前面(见 `subagents` 模块)
        if parse_subagent_session_id(id).is_some() {
            return self
                .active_linked_shown_pane()
                .is_some_and(|p| p.agent_session_id.as_ref() == Some(id));
        }
        let Some((project_id, pane_id)) = self.find_agent_pane(id) else {
            return true;
        };
        if self.active_project_id.as_deref() != Some(project_id.as_str()) {
            // 会话进了活动的 worktree 项目、正显示在它的「关联」页签组里(见 `worktree_link`)
            return self
                .active_linked_shown_pane()
                .is_some_and(|p| p.id == pane_id);
        }
        let Some(state) = self.project_states.get(&project_id) else {
            return false;
        };
        let Some(panel) = state.active_panel() else {
            return false;
        };
        // worktree 项目的宿主组正摆着关联页签时,这一组自己的活动页被盖住、不在屏上
        let host_hidden = self.host_shows_linked(&project_id);
        let leaf_shows_pane = |node: &SplitNode| -> bool {
            if host_hidden && self.is_host_leaf(&project_id, node.id()) {
                return false;
            }
            let SplitNode::Leaf {
                panes,
                active_pane_id,
                ..
            } = node
            else {
                return false;
            };
            panes
                .iter()
                .find(|p| &p.id == active_pane_id)
                .or_else(|| panes.first())
                .is_some_and(|p| p.id == pane_id)
        };
        if let Some(max_pane_id) = state.maximized_pane_id.as_deref() {
            panel
                .layout
                .leaves()
                .into_iter()
                .find(|leaf| {
                    matches!(
                        leaf,
                        SplitNode::Leaf { panes, .. } if panes.iter().any(|p| p.id == max_pane_id)
                    )
                })
                .is_some_and(leaf_shows_pane)
        } else {
            panel.layout.leaves().into_iter().any(leaf_shows_pane)
        }
    }

    /// 正显示在界面上的 GUI 会话：活动项目的活动面板里，每一格的活动页签（最大化时只看那一格）。
    /// 与 [`Self::is_agent_pane_visible`] 同一口径，只是没挂进 pane 的会话不算。
    pub fn visible_agent_sessions(&self) -> Vec<AgentSessionId> {
        let mut out = self.visible_own_agent_sessions();
        // worktree 项目的「关联」页签组里正显示着的那个(见 `worktree_link`)
        // (子代理页签不是会话,管理器那边没有它)
        if let Some(sid) = self
            .active_linked_shown_pane()
            .and_then(|p| p.agent_session_id)
            .filter(|sid| parse_subagent_session_id(sid).is_none())
            && !out.contains(&sid)
        {
            out.push(sid);
        }
        out
    }

    fn visible_own_agent_sessions(&self) -> Vec<AgentSessionId> {
        let Some(project_id) = self.active_project_id.as_deref() else {
            return Vec::new();
        };
        let Some(state) = self.project_states.get(project_id) else {
            return Vec::new();
        };
        let Some(panel) = state.active_panel() else {
            return Vec::new();
        };
        // 宿主组正摆着关联页签:这一组自己的活动页不在屏上(关联那个由调用方另算)
        let host_hidden = self.host_shows_linked(project_id);
        let shown = |leaf: &SplitNode| -> Option<AgentSessionId> {
            if host_hidden && self.is_host_leaf(project_id, leaf.id()) {
                return None;
            }
            let SplitNode::Leaf {
                panes,
                active_pane_id,
                ..
            } = leaf
            else {
                return None;
            };
            panes
                .iter()
                .find(|p| &p.id == active_pane_id)
                .or_else(|| panes.first())
                .and_then(|p| p.agent_session_id.clone())
        };
        let leaves = panel.layout.leaves();
        match state.maximized_pane_id.as_deref() {
            Some(max_pane_id) => leaves
                .into_iter()
                .find(|leaf| {
                    matches!(
                        leaf,
                        SplitNode::Leaf { panes, .. } if panes.iter().any(|p| p.id == max_pane_id)
                    )
                })
                .and_then(shown)
                .into_iter()
                .collect(),
            None => leaves.into_iter().filter_map(shown).collect(),
        }
    }

    /// 把正显示着的会话推给管理器当提示建议的「读者」（R1#42，orca `suggestionReaders`）：只给有人
    /// 在看的会话生成，后台会话的 Claude 暂停、Codex 不采样。集合没变时管理器什么都不做。
    pub(super) fn sync_prompt_suggestion_readers(&self) {
        self.agent_manager
            .set_prompt_suggestion_readers(self.visible_agent_sessions());
    }

    /// 懒创建并缓存 `Entity<AgentSessionView>`，订阅焦点事件并登记弱焦点句柄。
    pub fn ensure_agent_view(
        &mut self,
        id: &AgentSessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<AgentSessionView>> {
        if let Some(existing) = self.agent_views.get(id) {
            return Some(existing.clone());
        }
        if parse_subagent_session_id(id).is_some() {
            return self.ensure_subagent_view(id, window, cx);
        }
        if !self.agent_summaries.contains_key(id) && self.agent_manager.snapshot(id).is_none() {
            return None;
        }
        let store_entity = cx.entity();
        let manager = Arc::clone(&self.agent_manager);
        let sid = id.clone();
        let view =
            cx.new(|cx| AgentSessionView::new(sid.clone(), store_entity, manager, window, cx));
        let sid_sub = id.clone();
        let sub = cx.subscribe(
            &view,
            move |store, _view, event: &AgentViewEvent, cx| match event {
                AgentViewEvent::Focused => store.note_agent_focused(&sid_sub, cx),
            },
        );
        self.agent_subs.insert(id.clone(), sub);
        self.agent_views.insert(id.clone(), view.clone());
        // 视图建好之前就有过 SSH 交互记录（后台会话）：按钮点完的焦点归宿补成输入框
        if let Some(ssh) = self.agent_ssh_activity.get(id).cloned() {
            let focus = view.read(cx).composer_focus_handle(cx);
            ssh.update(cx, |ssh, _| ssh.set_return_focus(focus));
        }
        Some(view)
    }

    /// 键盘焦点此刻是否落在某个 GUI Agent Session 视图（含其 Composer 输入框）内。
    pub fn agent_view_contains_focus(&self, window: &Window, cx: &App) -> bool {
        self.focused_agent_session(window, cx).is_some()
    }

    /// 键盘焦点此刻落在哪个 GUI Agent Session 视图内。
    pub fn focused_agent_session(&self, window: &Window, cx: &App) -> Option<AgentSessionId> {
        self.agent_views
            .iter()
            .find(|(_, view)| view.read(cx).contains_focus(window, cx))
            .map(|(id, _)| id.clone())
    }

    /// 焦点进入某个 GUI Agent Session 视图：同步逻辑焦点与未看绿点，不抢动键盘焦点本身。
    pub fn note_agent_focused(&mut self, id: &AgentSessionId, cx: &mut Context<Self>) {
        if parse_subagent_session_id(id).is_some() {
            self.note_subagent_focused(id, cx);
            return;
        }
        let Some((project_id, pane_id)) = self.find_agent_pane(id) else {
            return;
        };
        // 关联进活动 worktree 项目的会话同样画在屏上、能拿键盘焦点(见 `worktree_link`)
        if self.active_project_id.as_deref() != Some(project_id.as_str())
            && !self.is_linked_into_active(&pane_id)
        {
            return;
        }
        let Some(state) = self.project_states.get_mut(&project_id) else {
            return;
        };
        if self.focused_pane_id.as_deref() == Some(pane_id.as_str())
            && state.last_focused_pane_id.as_deref() == Some(pane_id.as_str())
        {
            if self.window_focused && self.done.is_unseen(&pane_id) {
                self.done.mark_seen(&pane_id);
                cx.changed(StoreEvent::DoneChanged);
            }
            return;
        }
        state.last_focused_pane_id = Some(pane_id.clone());
        if self.window_focused {
            self.done.mark_seen(&pane_id);
        }
        self.focused_pane_id = Some(pane_id);
        cx.changed(StoreEvent::FocusedPaneChanged);
    }

    /// 把一个已创建的 GUI Agent Session 挂载为终端 tab 同级 pane 并激活聚焦。
    ///
    /// 若该会话已经挂载在某个项目的布局中，直接跳转过去而不重复建 tab。
    pub fn open_agent_pane(
        &mut self,
        project_id: &str,
        id: AgentSessionId,
        anchor_pane_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        self.sync_agent_summaries();
        if let Some((owner_pid, existing_pane_id)) = self.find_agent_pane(&id) {
            self.ensure_agent_view(&id, window, cx);
            self.jump_to_pane(&owner_pid, &existing_pane_id, window, cx);
            return Some(existing_pane_id);
        }

        let pane = self.build_agent_pane(&id)?;
        let pane_id = pane.id.clone();

        if self.active_project_id.as_deref() != Some(project_id) {
            self.set_active_project(project_id, cx);
        }
        let anchor = anchor_pane_id.or_else(|| self.active_pane_id(project_id));
        // worktree 项目屏上只有关联页签时,第一个会话落进那一组(同一个叶子 id,见 `worktree_link`)
        let host_id = self.first_leaf_id_for(project_id);
        let state = self.project_states.get_mut(project_id)?;
        if state.panels.is_empty() {
            let panel = ProjectPanel::new(super::worktree_link::first_panel_leaf(host_id, pane));
            state.active_panel_id = Some(panel.id.clone());
            state.panels.push(panel);
        } else {
            let anchor = anchor.filter(|aid| state.pane(aid).is_some());
            let target = anchor
                .as_deref()
                .and_then(|aid| state.panel_id_of_pane(aid))
                .map(str::to_string)
                .or_else(|| state.active_panel().map(|p| p.id.clone()))?;
            let layout = &mut state.panel_mut(&target)?.layout;
            layout.append_pane(anchor.as_deref(), pane);
        }
        self.ensure_agent_view(&id, window, cx);
        self.after_layout_change(project_id, cx);
        self.jump_to_pane(project_id, &pane_id, window, cx);
        Some(pane_id)
    }

    /// 把 GUI Agent Session 开在锚点 pane 右侧新分出的一格里并聚焦（`/side` 侧聊开在源会话旁边，
    /// orca `beginNativeChatSideChatPlacement` 把侧聊挪到源旁边一列）。锚点已经不在布局里时退回
    /// [`Self::open_agent_pane`]（作为页签开在当前面板）。
    pub fn open_agent_pane_beside(
        &mut self,
        project_id: &str,
        id: AgentSessionId,
        anchor_pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        self.sync_agent_summaries();
        if let Some((owner_pid, existing_pane_id)) = self.find_agent_pane(&id) {
            self.ensure_agent_view(&id, window, cx);
            self.jump_to_pane(&owner_pid, &existing_pane_id, window, cx);
            return Some(existing_pane_id);
        }
        let pane = self.build_agent_pane(&id)?;
        let pane_id = pane.id.clone();
        if self.active_project_id.as_deref() != Some(project_id) {
            self.set_active_project(project_id, cx);
        }
        let inserted = self
            .project_states
            .get_mut(project_id)
            .and_then(|state| {
                let inserted = state.layout_of_pane_mut(anchor_pane_id)?.insert_split(
                    anchor_pane_id,
                    crate::tree::SplitDirection::Horizontal,
                    SplitNode::leaf(pane),
                );
                // 最大化时新分出的格子在被隐藏的整树里，看不见：先还原
                if inserted {
                    state.maximized_pane_id = None;
                }
                Some(inserted)
            })
            .unwrap_or(false);
        if !inserted {
            return self.open_agent_pane(
                project_id,
                id,
                Some(anchor_pane_id.to_string()),
                window,
                cx,
            );
        }
        self.ensure_agent_view(&id, window, cx);
        self.after_layout_change(project_id, cx);
        self.jump_to_pane(project_id, &pane_id, window, cx);
        Some(pane_id)
    }

    /// 新建一个项目级面板并以 GUI Agent Session 起步（供右侧 `TerminalsPanel` 的 `+` 菜单使用）。
    pub fn open_agent_panel(
        &mut self,
        project_id: &str,
        id: AgentSessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        self.sync_agent_summaries();
        if let Some((owner_pid, existing_pane_id)) = self.find_agent_pane(&id) {
            self.ensure_agent_view(&id, window, cx);
            self.jump_to_pane(&owner_pid, &existing_pane_id, window, cx);
            return Some(existing_pane_id);
        }

        let pane = self.build_agent_pane(&id)?;
        let pane_id = pane.id.clone();

        if self.active_project_id.as_deref() != Some(project_id) {
            self.set_active_project(project_id, cx);
        }
        let state = self.project_states.get_mut(project_id)?;
        let panel = ProjectPanel::new(SplitNode::leaf(pane));
        state.active_panel_id = Some(panel.id.clone());
        state.panels.push(panel);
        state.maximized_pane_id = None;
        self.ensure_agent_view(&id, window, cx);
        self.after_layout_change(project_id, cx);
        self.focus_pane(project_id, &pane_id, window, cx);
        Some(pane_id)
    }

    /// 移动端发起新 PC 原生 GUI 会话时挂后台 pane：与桌面新开一样沿用这家驱动最后一次的
    /// 模型 / 强度 / 权限档（没切过就是「代我审批」）并后台预热握手，
    /// 不切项目、不激活、不抢桌面焦点（与 `append_pane_background` 同一口径）。
    pub fn append_agent_pane_background(
        &mut self,
        project_id: &str,
        driver: AgentDriverKind,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let project = self.project(project_id)?.clone();
        let defaults = self.agent_manager.new_session_defaults(driver);
        let req = mt_service::agent_session::CreateSessionRequest {
            project_id: project.id.clone(),
            driver,
            cwd: std::path::PathBuf::from(&project.path),
            worktree_branch: None,
            model: defaults.model,
            effort: defaults.effort,
            permission_mode: defaults.permission_mode,
            warm_connect: true,
            ephemeral: false,
        };
        let created = self.agent_manager.create_session(req);
        self.sync_agent_summaries();
        let pane = self.build_agent_pane(&created.id)?;
        let pane_id = pane.id.clone();
        // worktree 项目屏上只有关联页签时,第一个会话落进那一组(同一个叶子 id,见 `worktree_link`)
        let host_id = self.first_leaf_id_for(project_id);

        let state = self.project_states.get_mut(project_id)?;
        if state.panels.is_empty() {
            let panel = ProjectPanel::new(super::worktree_link::first_panel_leaf(host_id, pane));
            state.active_panel_id = Some(panel.id.clone());
            state.panels.push(panel);
        } else {
            let layout = state.active_layout_mut()?;
            let leaf_id = layout.first_leaf_id();
            let prev_active = leaf_id
                .as_deref()
                .and_then(|id| layout.node(id))
                .and_then(|node| match node {
                    SplitNode::Leaf { active_pane_id, .. } => Some(active_pane_id.clone()),
                    SplitNode::Split { .. } => None,
                });
            if !layout.append_pane(None, pane) {
                return None;
            }
            if let (Some(leaf_id), Some(prev)) = (leaf_id, prev_active)
                && let Some(SplitNode::Leaf { active_pane_id, .. }) = layout.node_mut(&leaf_id)
            {
                *active_pane_id = prev;
            }
        }
        self.after_layout_change(project_id, cx);
        cx.changed(StoreEvent::AgentSessionsChanged);
        Some(pane_id)
    }

    fn build_agent_pane(&self, id: &AgentSessionId) -> Option<PaneState> {
        let snap = self.agent_manager.snapshot(id)?;
        let mut pane = PaneState::new_agent(
            snap.id.clone(),
            Some(snap.driver.key()),
            snap.title.clone(),
            Some(snap.cwd.to_string_lossy().into_owned()),
        );
        Self::apply_summary_to_pane(&mut pane, &AgentTabSummary::from_state(&snap));
        Some(pane)
    }

    fn apply_summary_to_pane(pane: &mut PaneState, summary: &AgentTabSummary) -> bool {
        let mut changed = false;
        if pane.status != summary.pane_status {
            pane.status = summary.pane_status;
            changed = true;
        }
        if pane.attention != summary.attention {
            pane.attention = summary.attention;
            changed = true;
        }
        let driver_key = Some(summary.driver.key().to_string());
        if pane.detected_agent != driver_key {
            pane.detected_agent = driver_key;
            changed = true;
        }
        if pane.shell_name != summary.title {
            pane.shell_name = summary.title.clone();
            changed = true;
        }
        if let Some(cli_id) = summary.cli_session_id.as_ref() {
            let next_ref = AiSessionRef {
                agent: Some(summary.driver.key().to_string()),
                session_id: cli_id.clone(),
                cwd: Some(summary.cwd.clone()),
            };
            if pane.ai_session.as_ref() != Some(&next_ref) {
                pane.ai_session = Some(next_ref);
                changed = true;
            }
        }
        changed
    }

    /// 回收单个 GUI Agent Session：停掉底层子进程、从持久化打开表摘除并释放视图实体。
    pub(super) fn dispose_agent_session(&mut self, id: &AgentSessionId, cx: &mut Context<Self>) {
        self.agent_views.remove(id);
        self.agent_subs.remove(id);
        // SSH 交互记录随页签一起清掉（抄送地址由 `close_tab` 注销）
        self.agent_ssh_activity.remove(id);
        self.agent_summaries.remove(id);
        self.done.forget(&id.tracker_id());
        self.agent_manager.close_tab(id);
        cx.emit(StoreEvent::AgentSessionsChanged);
    }

    /// 清理某个项目下全部 GUI Agent 视图与底层进程（移除项目 / 释放 worktree 时调用）。
    pub(super) fn dispose_project_agent_sessions(&mut self, project_id: &str) {
        let sids: Vec<AgentSessionId> = self
            .agent_summaries
            .values()
            .filter(|s| s.project_id == project_id)
            .map(|s| s.id.clone())
            .collect();
        for sid in &sids {
            self.agent_views.remove(sid);
            self.agent_subs.remove(sid);
            self.agent_ssh_activity.remove(sid);
            self.done.forget(&sid.tracker_id());
        }
        self.agent_manager.remove_project_sessions(project_id);
        self.sync_agent_summaries();
    }

    /// 启动时把 `layout.db` 恢复出的 agent pane 与 `agent_sessions.db` 对账：
    /// 1. 布局里有、但 `agent_sessions.db` 已不存在的孤儿 agent pane 自动摘除；
    /// 2. `agent_sessions.db` 里已打开、但旧布局里尚未挂载的会话自动补挂到项目首个叶子末尾（冷态，不抢焦点）。
    pub(super) fn reconcile_agent_panes_on_startup(&mut self) {
        let valid_ids: HashSet<AgentSessionId> = self.agent_summaries.keys().cloned().collect();
        let mut mounted_ids: HashSet<AgentSessionId> = HashSet::new();

        for state in self.project_states.values_mut() {
            let mut orphans = Vec::new();
            for pane in state.all_panes() {
                if let Some(sid) = pane.agent_session_id.as_ref() {
                    if valid_ids.contains(sid) {
                        mounted_ids.insert(sid.clone());
                    } else {
                        orphans.push(pane.id.clone());
                    }
                }
            }
            for pane_id in orphans {
                state.remove_pane(&pane_id);
            }
        }

        // 将 `agent_sessions.db` 中未挂载的持久打开会话（如从旧版页签升级上来）补挂进对应项目
        let mut unmounted: Vec<AgentTabSummary> = self
            .agent_summaries
            .values()
            .filter(|s| !mounted_ids.contains(&s.id))
            .cloned()
            .collect();
        unmounted.sort_by(|a, b| a.id.0.cmp(&b.id.0));

        for summary in unmounted {
            let Some(state) = self.project_states.get_mut(&summary.project_id) else {
                continue;
            };
            let mut pane = PaneState::new_agent(
                summary.id.clone(),
                Some(summary.driver.key()),
                summary.title.clone(),
                Some(summary.cwd.clone()),
            );
            Self::apply_summary_to_pane(&mut pane, &summary);

            if state.panels.is_empty() {
                let panel = ProjectPanel::new(SplitNode::leaf(pane));
                state.active_panel_id = Some(panel.id.clone());
                state.panels.push(panel);
            } else if let Some(layout) = state.active_layout_mut() {
                let leaf_id = layout.first_leaf_id();
                let prev_active =
                    leaf_id
                        .as_deref()
                        .and_then(|id| layout.node(id))
                        .and_then(|node| match node {
                            SplitNode::Leaf { active_pane_id, .. } => Some(active_pane_id.clone()),
                            SplitNode::Split { .. } => None,
                        });
                layout.append_pane(None, pane);
                if let (Some(leaf_id), Some(prev)) = (leaf_id, prev_active)
                    && let Some(SplitNode::Leaf { active_pane_id, .. }) = layout.node_mut(&leaf_id)
                {
                    *active_pane_id = prev;
                }
            }
        }
    }

    /// 重新同步全部 GUI 会话轻量摘要，并把状态/黄灯/标题/CLI 会话身份写回对应的 `PaneState`。
    pub(crate) fn sync_agent_summaries(&mut self) -> bool {
        let all = self.agent_manager.all_snapshots();
        let mut next_map: HashMap<AgentSessionId, AgentTabSummary> =
            HashMap::with_capacity(all.len());

        for st in &all {
            let summary = AgentTabSummary::from_state(st);
            next_map.insert(summary.id.clone(), summary);
        }

        let mut pane_updated = false;
        for state in self.project_states.values_mut() {
            for layout in state.layouts_mut() {
                let pane_ids: Vec<(String, AgentSessionId)> = layout
                    .panes()
                    .into_iter()
                    .filter_map(|p| {
                        p.agent_session_id
                            .as_ref()
                            .map(|sid| (p.id.clone(), sid.clone()))
                    })
                    .collect();
                for (pid, sid) in pane_ids {
                    if let Some(summary) = next_map.get(&sid)
                        && let Some(pane) = layout.pane_mut(&pid)
                    {
                        pane_updated |= Self::apply_summary_to_pane(pane, summary);
                    }
                }
            }
        }

        self.agent_summaries = next_map;
        pane_updated
    }

    /// 测试用：把某个会话摘要里的页签名换成一个旧串（模拟按上一种语言拼好的「Fork · …」）。
    #[cfg(test)]
    pub(crate) fn set_agent_summary_title_for_test(&mut self, id: &AgentSessionId, title: &str) {
        if let Some(summary) = self.agent_summaries.get_mut(id) {
            summary.title = title.to_string();
        }
    }

    /// 消费一条来自 `AgentSessionManager` 的事件：更新摘要与 pane 状态、推进 `DoneTracker` 并返回提醒。
    pub(super) fn apply_agent_manager_event(
        &mut self,
        ev: AgentManagerEvent,
        cx: &mut Context<Self>,
    ) -> Option<PendingAlert> {
        let pane_changed = if ev.structural_changed || ev.status_notice.is_some() {
            self.sync_agent_summaries()
        } else {
            false
        };

        let mut alert_out: Option<PendingAlert> = None;

        if let Some(notice) = ev.status_notice {
            let tracker_id = ev.session_id.tracker_id();
            let pane_focused = self.focused_pane_id.as_deref() == Some(tracker_id.as_str());
            // 会话关联进了 worktree 项目时,完成标挂在 worktree 行上、两边哪个是活动项目都算
            // 正看着(见 `worktree_link::attention_target`)
            let (attention_project, project_active) =
                self.attention_target(&ev.project_id, &tracker_id);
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
            if plan.mark_needs_attention
                && let Some(pstate) = self.project_states.get_mut(&attention_project)
            {
                pstate.needs_attention = true;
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
                        self.mobile_pwa_link(Some(&tracker_id)),
                    ),
                });
                alert_out = Some(PendingAlert {
                    plan,
                    project_name,
                    project_id: ev.project_id.clone(),
                    sound_path: self.config.ai_completion_sound_path.clone(),
                    remote,
                    origin: AlertOrigin {
                        source: AlertSource::AgentSession,
                        pane_id: tracker_id,
                        agent: agent_label,
                        old_status: notice.old_status,
                        new_status: notice.new_status,
                        old_attention: notice.old_attention,
                        cause: notice.cause.map(str::to_string),
                    },
                });
            }
        }

        if ev.structural_changed || ev.content_changed {
            crate::mobile_relay::kick_agent_mirror(&ev.session_id.tracker_id(), cx);
        }
        if pane_changed {
            cx.emit(StoreEvent::PaneStatusChanged);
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
