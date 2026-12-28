//! 主会话派出去的子代理 ↔ worktree 项目:各在自己的 worktree 里干活时,对应的几行同时亮灯,
//! 点进去看到的就是那个子代理自己的记录。
//!
//! 与「关联」(`worktree_link`)同一套显示口径 —— 页签在渲染时合成,不进任何项目的布局树、不落盘,
//! 排在宿主组最前面,并进项目行的状态灯。区别是正文不是借来的视图:每个子代理一个**只读**的会话
//! 视图,内容边长边从它的记录文件里读([`SubagentTranscript`])。
//!
//! - 名册的权威在 `mt_ai::subagents`(hook + 看记录),每变一次整份推过来、整份替换;
//! - 只显示「另有一个 worktree」的子代理([`mt_ai::SubagentInfo::isolated`]):跟主会话同一个目录
//!   的,那一行里看到的就是主会话的终端,不必再来一个页签;
//! - 做完 / 被停之后灯灭、页签留着可看,主会话结束(或换会话)时一起撤掉。不挂「完成」标、不弹
//!   提醒:子代理做完由主会话接手,主会话自己做完时才提醒;
//! - 视图只留最近看过的几个([`VIEWS_KEPT`]),再点开时从记录重读。

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{AppContext as _, Context, Entity, Window};
use mt_ai::{PaneSubagents, SubagentInfo};
use mt_app_core::agent_session::AgentSessionId;
use mt_app_core::project_tree::worktree_project_containing;
use mt_app_core::subagent_tabs::{
    is_subagent_pane_id, parse_subagent_session_id, subagent_pane, subagent_session_id,
    subagent_title,
};
use mt_app_core::workbench::paths::{PathSemantics, is_within};
use mt_service::agent_session::{SubagentTranscript, TranscriptGoal};

use crate::agent_session::{AgentSessionView, AgentViewEvent};
use crate::i18n::t;

use super::events::StoreChanged as _;
use super::worktree_link::LinkedPane;
use super::{AppStore, StoreEvent, find_pane_of_pty};

/// 子代理视图最多留几个(连同它们各自读进内存的记录)。
const VIEWS_KEPT: usize = 8;

/// 开着的子代理视图,按最近看过的先后排(末尾最近)。
pub(super) struct OpenSubagent {
    id: AgentSessionId,
    transcript: Arc<SubagentTranscript>,
}

fn title_of(info: &SubagentInfo) -> String {
    subagent_title(info, t("agentSession", "subagentUnnamed"))
}

fn goal_of(info: &SubagentInfo) -> TranscriptGoal {
    TranscriptGoal {
        path: info.transcript.clone(),
        phase: info.phase,
    }
}

impl AppStore {
    /// hook 推来的一份名册:某个终端的会话此刻派出去的全部子代理。
    pub(super) fn apply_pane_subagents(&mut self, change: PaneSubagents, cx: &mut Context<Self>) {
        let PaneSubagents { pty_id, subagents } = change;
        let unchanged = self
            .subagents
            .get(&pty_id)
            .map_or(subagents.is_empty(), |prev| *prev == subagents);
        // 只收活 pane 的:迟到的名册不该给已关掉的终端留下摘不掉的页签
        if unchanged
            || (!subagents.is_empty() && find_pane_of_pty(&self.project_states, pty_id).is_none())
        {
            return;
        }
        let watching = self.active_linked_shown_pane().map(|p| p.id);
        let live_ids = |list: &[SubagentInfo]| -> Vec<String> {
            list.iter()
                .filter(|s| s.phase.is_live())
                .map(|s| s.agent_id.clone())
                .collect()
        };
        let running = live_ids(&subagents);
        let before = if subagents.is_empty() {
            self.subagents.remove(&pty_id)
        } else {
            self.subagents.insert(pty_id, subagents)
        };
        let was_running = live_ids(&before.unwrap_or_default());
        for agent_id in running.iter().filter(|id| !was_running.contains(id)) {
            self.front_started_subagent(pty_id, agent_id);
        }
        // 正看着的那一页钉住:新来的页签自己亮着灯,不把读到一半的换走
        if let (Some(active), Some(shown)) = (self.active_project_id.clone(), watching)
            && !self.linked_front.contains_key(&active)
            && self
                .linked_panes(&active)
                .iter()
                .any(|l| l.pane.id == shown)
        {
            self.put_linked_front(&active, &shown);
        }
        self.sync_open_subagents(pty_id);
        cx.changed(StoreEvent::SubagentsChanged);
    }

    /// PTY 收场(退出 / 关 pane / 重连换 PTY):它名下的子代理页签与视图一起撤掉。
    pub(super) fn forget_subagents(&mut self, pty_id: u32) {
        if self.subagents.remove(&pty_id).is_some() {
            self.sync_open_subagents(pty_id);
        }
    }

    /// 某个子代理刚开跑:它的 worktree 没在看时摆到前面,点进去直接就是它。
    ///
    /// 正看着那个 worktree 时不换;摆在前面的那个还在跑也不换 —— 子代理再派出去的子代理与它在
    /// 同一个目录里,不该把它挤到后面。
    fn front_started_subagent(&mut self, pty_id: u32, agent_id: &str) {
        let pane_id = subagent_session_id(pty_id, agent_id).tracker_id();
        let Some(project_id) = self.project_of_subagent(pty_id, agent_id) else {
            return;
        };
        if self.active_project_id.as_deref() == Some(project_id.as_str()) {
            return;
        }
        let front = self.host_front_pane_id(&project_id);
        let front_is_running = front.as_deref().is_some_and(|id| {
            id == pane_id
                || AgentSessionId::from_tracker_id(id)
                    .and_then(|sid| self.subagent_info(&sid).map(|s| s.phase.is_live()))
                    .unwrap_or(false)
        });
        if !front_is_running {
            self.put_linked_front(&project_id, &pane_id);
        }
    }

    fn project_of_subagent(&self, pty_id: u32, agent_id: &str) -> Option<String> {
        let (owner, _) = find_pane_of_pty(&self.project_states, pty_id)?;
        let info = self
            .subagents
            .get(&pty_id)?
            .iter()
            .find(|s| s.agent_id == agent_id && s.isolated)?;
        worktree_project_containing(&self.config.projects, &owner, &info.cwd)
    }

    /// 某个子代理页签对应的子代理(不是子代理页签 / 名册里已经没有它 = `None`)。
    pub fn subagent_info(&self, id: &AgentSessionId) -> Option<&SubagentInfo> {
        let (pty_id, agent_id) = parse_subagent_session_id(id)?;
        self.subagents
            .get(&pty_id)?
            .iter()
            .find(|s| s.agent_id == agent_id)
    }

    /// 在 `project_id` 里干活的子代理,合成页签(按派出它的终端、开跑先后排)。
    pub(super) fn subagent_panes_in(&self, project_id: &str) -> Vec<LinkedPane> {
        if self.subagents.is_empty() {
            return Vec::new();
        }
        let Some(project) = self
            .project(project_id)
            .filter(|p| p.ssh_connection_id.is_none())
        else {
            return Vec::new();
        };
        let base = std::path::Path::new(&project.path);
        let sem = PathSemantics::for_document(false);
        let mut out = Vec::new();
        for (&pty_id, list) in &self.subagents {
            // 每一行都要问一遍,先用便宜的判据筛:目录根本不在本项目里的不去算归属
            let mut here = list
                .iter()
                .filter(|s| s.isolated && is_within(std::path::Path::new(&s.cwd), base, sem))
                .peekable();
            if here.peek().is_none() {
                continue;
            }
            let Some((owner_project_id, owner_pane_id)) =
                find_pane_of_pty(&self.project_states, pty_id)
            else {
                continue;
            };
            if owner_project_id == project_id {
                continue;
            }
            out.extend(
                here.filter(|s| {
                    worktree_project_containing(&self.config.projects, &owner_project_id, &s.cwd)
                        .as_deref()
                        == Some(project_id)
                })
                .map(|s| LinkedPane {
                    owner_project_id: owner_project_id.clone(),
                    owner_pane_id: owner_pane_id.clone(),
                    pane: subagent_pane(pty_id, s, t("agentSession", "subagentUnnamed")),
                }),
            );
        }
        out
    }

    /// 有子代理正在里面干活的 worktree 项目(「隐藏非工作的项目」要留下它们)。
    pub(super) fn subagent_working_projects(&self) -> Vec<String> {
        self.subagents
            .iter()
            .flat_map(|(&pty_id, list)| {
                list.iter()
                    .filter(|s| s.phase.is_live())
                    .filter_map(move |s| self.project_of_subagent(pty_id, &s.agent_id))
            })
            .collect()
    }

    /// 懒建某个子代理的只读视图。视图数到顶时放掉最久没看的那个。
    pub(super) fn ensure_subagent_view(
        &mut self,
        id: &AgentSessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<AgentSessionView>> {
        let (pty_id, agent_id) = parse_subagent_session_id(id)?;
        let info = self.subagent_info(id)?.clone();
        let project_id = self
            .project_of_subagent(pty_id, agent_id)
            .or_else(|| find_pane_of_pty(&self.project_states, pty_id).map(|(pid, _)| pid))?;
        let transcript = SubagentTranscript::open(
            id.clone(),
            project_id,
            PathBuf::from(&info.cwd),
            title_of(&info),
            goal_of(&info),
        );
        let store = cx.entity();
        let manager = Arc::clone(&self.agent_manager);
        let view = {
            let transcript = Arc::clone(&transcript);
            let id = id.clone();
            cx.new(|cx| AgentSessionView::for_subagent(id, store, manager, transcript, window, cx))
        };
        let sid = id.clone();
        let sub = cx.subscribe(
            &view,
            move |store, _view, event: &AgentViewEvent, cx| match event {
                AgentViewEvent::Focused => store.note_agent_focused(&sid, cx),
            },
        );
        self.agent_subs.insert(id.clone(), sub);
        self.agent_views.insert(id.clone(), view.clone());
        self.open_subagents.push(OpenSubagent {
            id: id.clone(),
            transcript,
        });
        if self.open_subagents.len() > VIEWS_KEPT {
            let oldest = self.open_subagents.remove(0);
            self.agent_views.remove(&oldest.id);
            self.agent_subs.remove(&oldest.id);
        }
        Some(view)
    }

    /// 某个子代理页签正画在屏上、却还不是「最近看过」的那个(终端区据此才去 [`Self::touch_subagent_view`],
    /// 免得每帧都改一次 store)。
    pub fn subagent_view_is_stale(&self, id: &AgentSessionId) -> bool {
        self.open_subagents
            .last()
            .is_some_and(|last| &last.id != id)
            && self.open_subagents.iter().any(|open| &open.id == id)
    }

    pub fn touch_subagent_view(&mut self, id: &AgentSessionId) {
        if let Some(ix) = self.open_subagents.iter().position(|open| &open.id == id) {
            let open = self.open_subagents.remove(ix);
            self.open_subagents.push(open);
        }
    }

    /// 名册变了:开着的视图跟着换阶段 / 名字 / 记录位置,已经不在名册里的放掉。
    fn sync_open_subagents(&mut self, pty_id: u32) {
        let of_this_pty = |id: &AgentSessionId| {
            parse_subagent_session_id(id).is_some_and(|(owner, _)| owner == pty_id)
        };
        let mut gone = Vec::new();
        for open in self.open_subagents.iter().filter(|o| of_this_pty(&o.id)) {
            match self.subagent_info(&open.id) {
                Some(info) => open.transcript.update(goal_of(info), &title_of(info)),
                None => gone.push(open.id.clone()),
            }
        }
        self.open_subagents.retain(|open| !gone.contains(&open.id));
        for id in gone {
            self.agent_views.remove(&id);
            self.agent_subs.remove(&id);
        }
    }

    /// 键盘焦点给某个子代理页签(落在它的时间线上:翻页、查找都能用,没有输入框)。
    ///
    /// 不记进派出它的那个项目的「上次聚焦」—— 它不在那个项目的布局里,记了只会把真正上次聚焦的
    /// 终端冲掉。
    pub(super) fn focus_subagent_pane(
        &mut self,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = AgentSessionId::from_tracker_id(pane_id) else {
            return;
        };
        self.focused_pane_id = Some(pane_id.to_string());
        if let Some(view) = self.ensure_agent_view(&id, window, cx) {
            // 推迟到本轮更新之后,理由同 `focus_pane` 里 GUI 会话那一支
            window.defer(cx, move |window, cx| {
                view.update(cx, |view, cx| view.on_activated(window, cx));
            });
        }
        cx.changed(StoreEvent::FocusedPaneChanged);
    }

    /// 焦点进了某个子代理视图:逻辑焦点跟上,不动键盘焦点本身。
    pub(super) fn note_subagent_focused(&mut self, id: &AgentSessionId, cx: &mut Context<Self>) {
        let pane_id = id.tracker_id();
        if self.focused_pane_id.as_deref() == Some(pane_id.as_str())
            || !self.is_linked_into_active(&pane_id)
        {
            return;
        }
        self.focused_pane_id = Some(pane_id);
        cx.changed(StoreEvent::FocusedPaneChanged);
    }

    /// 跳到派出这个子代理的那个终端。
    pub fn reveal_subagent_owner(
        &mut self,
        id: &AgentSessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = parse_subagent_session_id(id)
            .and_then(|(pty_id, _)| find_pane_of_pty(&self.project_states, pty_id));
        if let Some((project_id, pane_id)) = owner {
            self.jump_to_pane(&project_id, &pane_id, window, cx);
        }
    }

    /// 用户在某个终端里键入了:它派出去的、正等批准的子代理算处理过了。
    pub(super) fn acknowledge_subagents(&self, pty_id: u32) {
        let waiting = self.subagents.get(&pty_id).is_some_and(|list| {
            list.iter()
                .any(|s| s.phase == mt_ai::SubagentPhase::NeedsYou)
        });
        if waiting {
            self.ai.perception().acknowledge_subagents(pty_id);
        }
    }

    /// 这个 pane id 是不是子代理页签的(不在任何项目的布局里,按 pane 操作的入口要单独对待)。
    pub fn is_subagent_pane(&self, pane_id: &str) -> bool {
        is_subagent_pane_id(pane_id)
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;
    use mt_ai::SubagentPhase::{self, *};
    use mt_config::{AppConfig, ProjectConfig};

    use super::*;
    use crate::tree::{PaneState, ProjectPanel, SplitNode, StatusLight};

    const PTY: u32 = 7;

    /// 主项目 p + 三个 worktree(a / b / c)。
    fn config() -> AppConfig {
        let mut cfg = AppConfig::default();
        cfg.projects
            .push(ProjectConfig::new("p", "repo", "/work/repo"));
        for id in ["a", "b", "c"] {
            let mut wt =
                ProjectConfig::new(id, id, format!("/work/repo/.claude/worktrees/agent-{id}"));
            wt.parent_project_id = Some("p".into());
            cfg.projects.push(wt);
        }
        cfg
    }

    fn sub(id: &str, dir: &str, phase: SubagentPhase) -> SubagentInfo {
        SubagentInfo {
            agent_id: id.into(),
            session_id: "s".into(),
            agent_type: Some("general-purpose".into()),
            description: Some(format!("任务 {id}")),
            cwd: format!("/work/repo/.claude/worktrees/agent-{dir}"),
            isolated: true,
            transcript: None,
            phase,
        }
    }

    fn pane_id(agent_id: &str) -> String {
        subagent_session_id(PTY, agent_id).tracker_id()
    }

    fn terminal(pty: u32) -> PaneState {
        let mut pane = PaneState::new("pwsh");
        pane.pty_id = Some(pty);
        pane
    }

    fn add_panel(s: &mut AppStore, project: &str, pane: PaneState) -> String {
        let id = pane.id.clone();
        let state = s.project_states.entry(project.into()).or_default();
        let panel = ProjectPanel::new(SplitNode::leaf(pane));
        state.active_panel_id = Some(panel.id.clone());
        state.panels.push(panel);
        id
    }

    /// p 里开着主会话的终端(PTY 7),worktree 都没开过终端。
    fn store(cx: &mut TestAppContext) -> Entity<AppStore> {
        let store = cx.new(|cx| AppStore::git_test_store(config(), cx));
        store.update(cx, |s, _| {
            for id in ["a", "b", "c"] {
                s.project_states.entry(id.into()).or_default();
            }
            add_panel(s, "p", terminal(PTY));
            s.active_project_id = Some("p".into());
        });
        store
    }

    fn roster(s: &mut AppStore, list: Vec<SubagentInfo>, cx: &mut Context<AppStore>) {
        s.apply_pane_subagents(
            PaneSubagents {
                pty_id: PTY,
                subagents: list,
            },
            cx,
        );
    }

    fn shown_in(s: &AppStore, project: &str) -> Option<String> {
        s.host_front_pane_id(project)
    }

    #[gpui::test]
    fn 几个子代理各在自己的worktree里时对应的行同时亮灯(
        cx: &mut TestAppContext,
    ) {
        store(cx).update(cx, |s, cx| {
            roster(
                s,
                vec![
                    sub("a1", "a", Running),
                    sub("b1", "b", NeedsYou),
                    sub("c1", "c", Done),
                ],
                cx,
            );
            assert_eq!(s.project_light_with_links("a"), StatusLight::AiWorking);
            assert_eq!(s.project_light_with_links("b"), StatusLight::Attention);
            assert_eq!(s.project_light_with_links("c"), StatusLight::Idle);
            assert_eq!(s.project_light_with_links("p"), StatusLight::Idle);
            // 标题栏胶囊给当前项目的那颗点同一口径
            use crate::store::AiProjectKind;
            assert_eq!(s.linked_ai_kind("a"), Some(AiProjectKind::Working));
            assert_eq!(s.linked_ai_kind("b"), Some(AiProjectKind::Attention));
            assert_eq!(s.linked_ai_kind("c"), None);
            assert_eq!(s.linked_ai_kind("p"), None);
            let mut working = s.subagent_working_projects();
            working.sort();
            assert_eq!(working, ["a", "b"]);
            assert!(s.working_project_ids().contains("a"));

            // 每一行里就是它自己那个子代理;做完的灯灭了,页签还在
            for (project, agent) in [("a", "a1"), ("b", "b1"), ("c", "c1")] {
                let linked = s.linked_panes(project);
                assert_eq!(linked.len(), 1, "{project}");
                assert_eq!(linked[0].pane.id, pane_id(agent));
                assert_eq!(linked[0].owner_project_id, "p");
                assert_eq!(shown_in(s, project), Some(pane_id(agent)));
                assert!(s.project_states[project].panels.is_empty(), "不进布局");
            }
            assert!(s.linked_panes("p").is_empty());

            // 主会话结束:整份撤掉
            roster(s, Vec::new(), cx);
            assert!(s.linked_panes("a").is_empty());
            assert!(s.display_layout("a").is_none());
            assert!(s.subagents.is_empty());
        });
    }

    #[gpui::test]
    fn 跟主会话同一个目录的子代理不单独成页签(cx: &mut TestAppContext) {
        store(cx).update(cx, |s, cx| {
            let mut shared = sub("a1", "a", Running);
            shared.isolated = false;
            roster(s, vec![shared], cx);
            assert!(s.linked_panes("a").is_empty());
            assert_eq!(s.project_light_with_links("a"), StatusLight::Idle);
        });
    }

    #[gpui::test]
    fn 新开跑的摆到前面但不打断正在看的(cx: &mut TestAppContext) {
        store(cx).update(cx, |s, cx| {
            // b 自己开着终端:子代理开跑时没在看它 → 点进去直接是子代理
            let own = add_panel(s, "b", terminal(8));
            roster(s, vec![sub("b1", "b", Running)], cx);
            assert_eq!(shown_in(s, "b"), Some(pane_id("b1")));
            // 用户点回自己的终端 → 让位,之后名册再变也不抢回来
            s.active_project_id = Some("b".into());
            s.drop_linked_front_for("b", &own);
            roster(s, vec![sub("b1", "b", NeedsYou)], cx);
            assert_eq!(shown_in(s, "b"), Some(own.clone()));

            // 正看着 b:做完之后又派来一个,不换;它自己有页签、亮着灯
            roster(s, vec![sub("b1", "b", Done), sub("b2", "b", Running)], cx);
            assert_eq!(shown_in(s, "b"), Some(own));
            assert_eq!(s.linked_panes("b").len(), 2);
            assert_eq!(s.project_light_with_links("b"), StatusLight::AiWorking);

            // 切走之后再来一个:前面摆的不是在跑的 → 换成它
            s.active_project_id = Some("p".into());
            roster(
                s,
                vec![
                    sub("b1", "b", Done),
                    sub("b2", "b", Done),
                    sub("b3", "b", Running),
                ],
                cx,
            );
            assert_eq!(shown_in(s, "b"), Some(pane_id("b3")));
            // 它自己又派了一个(同一个目录):不挤掉还在跑的
            roster(
                s,
                vec![sub("b3", "b", Running), sub("nested", "b", Running)],
                cx,
            );
            assert_eq!(shown_in(s, "b"), Some(pane_id("b3")));
        });
    }

    #[gpui::test]
    fn 正看着的那一页不被新来的换走(cx: &mut TestAppContext) {
        store(cx).update(cx, |s, cx| {
            // worktree a 里只有关联过来的主会话终端,用户正看着它
            s.apply_ai_cwd(
                mt_ai::PaneCwd {
                    pty_id: PTY,
                    cwd: Some("/work/repo/.claude/worktrees/agent-a".into()),
                },
                cx,
            );
            s.active_project_id = Some("a".into());
            let main = shown_in(s, "a").unwrap();
            roster(s, vec![sub("a1", "a", Running)], cx);
            assert_eq!(shown_in(s, "a"), Some(main));
            assert_eq!(s.linked_panes("a").len(), 2);

            // 空着的 worktree 正看着时来了子代理:直接显示它
            s.active_project_id = Some("c".into());
            assert!(s.display_layout("c").is_none());
            roster(
                s,
                vec![sub("a1", "a", Running), sub("c1", "c", Running)],
                cx,
            );
            assert_eq!(shown_in(s, "c"), Some(pane_id("c1")));
            assert_eq!(
                s.active_linked_shown_pane().map(|p| p.id),
                Some(pane_id("c1"))
            );
        });
    }

    #[gpui::test]
    fn 被子代理页签盖住的终端不算目标(cx: &mut TestAppContext) {
        store(cx).update(cx, |s, cx| {
            let own = add_panel(s, "b", terminal(8));
            s.active_project_id = Some("b".into());
            assert!(!s.is_covered_by_linked("b", &own));
            s.active_project_id = Some("p".into());
            roster(s, vec![sub("b1", "b", Running)], cx);
            s.active_project_id = Some("b".into());
            assert!(s.is_covered_by_linked("b", &own));
            assert!(s.is_linked_into_active(&pane_id("b1")));
            s.active_project_id = Some("p".into());
            assert!(!s.is_linked_into_active(&pane_id("b1")));
        });
    }

    #[gpui::test]
    fn 终端没了子代理页签跟着撤且迟到的名册不收(cx: &mut TestAppContext) {
        store(cx).update(cx, |s, cx| {
            roster(s, vec![sub("a1", "a", Running)], cx);
            s.forget_ai_cwd(PTY);
            assert!(s.subagents.is_empty());
            s.apply_pane_subagents(
                PaneSubagents {
                    pty_id: 42,
                    subagents: vec![sub("a1", "a", Running)],
                },
                cx,
            );
            assert!(s.subagents.is_empty());
        });
    }
}
