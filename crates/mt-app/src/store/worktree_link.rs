//! pane ↔ worktree 项目的「关联」。
//!
//! 一个终端 / GUI 会话 pane **只归属一个项目的布局**(属主,通常是主项目)。它里面的 AI 会话
//! 此刻所在目录落进同一 worktree 簇里的另一个项目 W 时(Claude `EnterWorktree`、GUI 会话在
//! 输入框底部选了 worktree、从会话侧栏在 worktree 里续接……),W 也要能看到它:
//!
//! - 属主照旧显示(pane 从不离开属主布局 —— 主项目始终能看到本项目的全部终端 / GUI 会话);
//! - 选中 W 时,关联 pane 以「关联」页签显示在 W 里,画的是**同一个视图实体**
//!   (`terminals` / `agent_views` 两张表本就与项目无关),不另起 PTY / 会话。W 自己没开终端时
//!   整块就是这几个关联页签;W 有自己的布局时,关联页签排在它**第一个分组**(宿主组)的最前面,
//!   W 自己的页签(含新建的)跟在后面 —— 只是显示时拼进去,W 的树里一个字都不多;
//! - W 的项目行状态灯并上关联 pane 的灯(见 [`AppStore::linked_light`])。
//!
//! **为什么不把 pane 复制进 W 的布局**:按 pane id / pty 跨项目遍历的地方有二十来处(状态
//! 更新命中第一个就 break、关闭 / 删项目按布局里的 pty 销毁、布局落盘把每个 pane 写成一条
//! `SavedPane`、恢复时给它新起一条 PTY……),副本会让它们重复计数、误杀、多起进程。关联只存
//! 「pane 此刻在哪个目录」,W 那边的显示是渲染时合成的,一个字都不落盘。
//!
//! 主会话派出去的子代理各在自己的 worktree 里干活时,页签也拼在同一处、灯也并进同一行,只是正文
//! 不是借来的视图,见 `subagents` 模块。
//!
//! 目录从哪来:GUI pane 取会话状态里的 `cwd`(随会话落盘);终端 pane 取 hook 上报的 AI 会话
//! 当前目录([`mt_ai::PaneCwd`],纯运行时 —— 重启续接时 PTY 本就在会话所在的桶目录里起,
//! SessionStart 会再报一次)。目录 → 项目的映射是纯函数
//! [`mt_app_core::project_tree::worktree_project_containing`](最长匹配,不认属主自身)。

use std::borrow::Cow;

use gpui::Context;
use mt_app_core::project_tree::worktree_project_containing;

use crate::tree::{PaneState, SplitNode, StatusLight, gen_id};

use super::events::StoreChanged as _;
use super::{AppStore, StoreEvent};

/// 项目第一个面板的根叶子。`host_id` 是 [`AppStore::first_leaf_id_for`] 给的:屏上此刻只有
/// 关联页签那一组时沿用它的 id,新建的页签就是在同一组里追加、而不是换了一组。
pub(super) fn first_panel_leaf(host_id: Option<String>, pane: PaneState) -> SplitNode {
    match host_id {
        Some(id) => SplitNode::Leaf {
            id,
            active_pane_id: pane.id.clone(),
            panes: vec![pane],
        },
        None => SplitNode::leaf(pane),
    }
}

/// 用户点到前面来的那个关联页签。
///
/// `own_active` 记点它那一刻宿主组里 W 自己的活动页签(W 还没有布局 = `None`):之后宿主组
/// 自己的活动页签变了(新建的终端落在这组、关掉了那个页签……),关联页签就不再摆在前面。
/// 用户点回 W 自己的页签由 [`AppStore::activate_pane`] 显式撤掉(点的若正是原来那个,
/// 活动页签没变,光靠比对撤不掉)。
#[derive(Clone, Debug)]
pub(super) struct LinkedFront {
    pane_id: String,
    own_active: Option<String>,
}

/// 布局的宿主组:关联页签拼进去的那一组(树内顺序的第一个叶子,左上角那组)。
fn host_leaf(layout: &SplitNode) -> Option<&SplitNode> {
    layout.leaves().into_iter().next()
}

/// 显示在某个 worktree 项目里、却不归它的一个页签。两种来源:
///
/// - 关联:别的项目(属主)的 pane,克隆;身份 / 视图仍在属主那边;
/// - 子代理:属主那边的会话派到这个 worktree 里干活的,页签是合成的(见 `subagents` 模块)。
#[derive(Clone, Debug)]
pub struct LinkedPane {
    pub owner_project_id: String,
    /// 属主布局里对应的那个 pane(`↗` 跳过去):关联页签就是它自己,子代理页签是派出它的终端。
    pub owner_pane_id: String,
    pub pane: PaneState,
}

impl AppStore {
    /// pane 里的 AI 会话此刻所在目录:GUI 会话取会话 cwd,终端取 hook 上报的目录。
    pub fn pane_current_dir(&self, pane: &PaneState) -> Option<&str> {
        match pane.agent_session_id.as_ref() {
            Some(sid) => self.agent_summaries.get(sid).map(|s| s.cwd.as_str()),
            None => self.ai_cwds.get(&pane.pty_id?).map(String::as_str),
        }
    }

    /// 属主 `owner` 布局里的这个 pane 此刻关联到哪个 worktree 项目(没有 = `None`)。
    pub fn pane_link_target(&self, owner: &str, pane: &PaneState) -> Option<String> {
        let cwd = self.pane_current_dir(pane)?;
        worktree_project_containing(&self.config.projects, owner, cwd)
    }

    /// 属主 `owner` 树里的 `pane_id` 此刻关联到哪个 worktree 项目(pane 不在 / 没关联 = `None`)。
    pub(super) fn link_target_of(&self, owner: &str, pane_id: &str) -> Option<String> {
        let pane = self.project_states.get(owner)?.pane(pane_id)?;
        self.pane_link_target(owner, pane)
    }

    /// 完成提醒要的两样:「完成」标挂在哪个项目、用户此刻算不算正看着它。
    ///
    /// pane 关联进了某个 worktree 项目时,完成标**只挂在那个 worktree 行上**(AI 是在那里干的活,
    /// 属主行再挂一枚就是同一件事报两遍);属主或那个 worktree 是活动项目都算正看着 —— 两边
    /// 都把这个 pane 显示着。没关联时就是属主自己。
    pub(super) fn attention_target(&self, owner: &str, pane_id: &str) -> (String, bool) {
        let link = self.link_target_of(owner, pane_id);
        let active = self.active_project_id.as_deref();
        let watching = active == Some(owner) || (link.is_some() && active == link.as_deref());
        (link.unwrap_or_else(|| owner.to_string()), watching)
    }

    /// 显示在 `project_id` 里、不归它的全部页签:先是在里面干活的子代理(按开跑先后),再是关联进来
    /// 的 pane(属主按项目表顺序、pane 按面板 × 树内顺序)。子代理排前面:主会话进进出出时它们的
    /// 位置不动。
    pub fn linked_panes(&self, project_id: &str) -> Vec<LinkedPane> {
        let mut out = self.subagent_panes_in(project_id);
        // 绝大多数时候一个关联都没有:先看有没有「可能关联出去」的 pane,免得每帧逐 pane 算映射
        if self.ai_cwds.is_empty() && self.agent_summaries.is_empty() {
            return out;
        }
        for owner in &self.config.projects {
            if owner.id == project_id {
                continue;
            }
            let Some(state) = self.project_states.get(&owner.id) else {
                continue;
            };
            for pane in state.all_panes() {
                if self.pane_link_target(&owner.id, pane).as_deref() == Some(project_id) {
                    out.push(LinkedPane {
                        owner_project_id: owner.id.clone(),
                        owner_pane_id: pane.id.clone(),
                        pane: pane.clone(),
                    });
                }
            }
        }
        out
    }

    /// 关联进 `project_id` 的 pane 里最高的一档状态灯(项目行 / 切换器并灯用)。
    pub fn linked_light(&self, project_id: &str) -> StatusLight {
        self.linked_panes(project_id)
            .iter()
            .map(|l| l.pane.light())
            .max()
            .unwrap_or_default()
    }

    /// 项目自己的面板聚合灯并上关联进来的 pane(项目行 / 切换器统一走这个)。
    pub fn project_light_with_links(&self, project_id: &str) -> StatusLight {
        let own = self
            .project_states
            .get(project_id)
            .map(|s| s.highest_light())
            .unwrap_or_default();
        own.max(self.linked_light(project_id))
    }

    /// 终端区实际要画的布局:项目自己的活动布局,有关联 pane 时把它们以页签拼进来。
    ///
    /// - 没有关联:原样借出活动布局(零拷贝);
    /// - 只有关联(worktree 项目自己没开过终端,最常见):整块就是一组关联页签;
    /// - 两边都有:关联页签排在宿主组(第一个分组)最前面,W 自己的页签跟在后面。宿主组显示
    ///   哪一页:用户点过关联页签且宿主组自己的活动页签此后没变 → 那个关联页签;否则照旧。
    ///
    /// 两种摆法之间来回(新建第一个终端 / 关掉最后一个)时,这一组的叶子 id 不变:合成的那一组
    /// 沿用上次宿主组的 id(没有过就现起一个记下),新建第一个终端也落进这个 id(见
    /// [`Self::first_leaf_id_for`])。终端区的页签补间 / 切页签推移都按叶子 id 记状态,id 一换
    /// 就只剩生硬的整组替换。
    pub fn display_layout(&self, project_id: &str) -> Option<Cow<'_, SplitNode>> {
        let own = self
            .project_states
            .get(project_id)
            .and_then(|s| s.active_layout());
        let linked = self.linked_panes(project_id);
        if linked.is_empty() {
            return own.map(Cow::Borrowed);
        }
        let panes: Vec<PaneState> = linked.into_iter().map(|l| l.pane).collect();
        let front = self
            .linked_front
            .get(project_id)
            .filter(|f| panes.iter().any(|p| p.id == f.pane_id));
        let Some(own) = own else {
            let active = front.map_or_else(|| panes[0].id.clone(), |f| f.pane_id.clone());
            let id = self
                .linked_host_ids
                .borrow_mut()
                .entry(project_id.to_string())
                .or_insert_with(|| gen_id("leaf"))
                .clone();
            return Some(Cow::Owned(SplitNode::Leaf {
                id,
                panes,
                active_pane_id: active,
            }));
        };
        let mut tree = own.clone();
        let host_id = host_leaf(own).map(|leaf| leaf.id().to_string());
        if let Some(id) = host_id.as_deref() {
            let mut memo = self.linked_host_ids.borrow_mut();
            if memo.get(project_id).map(String::as_str) != Some(id) {
                memo.insert(project_id.to_string(), id.to_string());
            }
        }
        if let Some(SplitNode::Leaf {
            panes: host_panes,
            active_pane_id,
            ..
        }) = host_id.and_then(|id| tree.node_mut(&id))
        {
            if let Some(front) =
                front.filter(|f| f.own_active.as_deref() == Some(active_pane_id.as_str()))
            {
                *active_pane_id = front.pane_id.clone();
            }
            host_panes.splice(0..0, panes);
        }
        Some(Cow::Owned(tree))
    }

    /// 活动项目的 [`Self::display_layout`]。
    pub fn active_display_layout(&self) -> Option<Cow<'_, SplitNode>> {
        self.display_layout(self.active_project_id.as_deref()?)
    }

    /// 项目建第一个面板时根叶子该用的 id:屏上此刻是只有关联页签的那一组 → 沿用它的 id
    /// (新建的页签追加在同一组里),否则 `None`(照常现起)。调用方在 `panels.is_empty()`
    /// 的分支里用,配 [`first_panel_leaf`]。
    pub(super) fn first_leaf_id_for(&self, project_id: &str) -> Option<String> {
        let id = self.linked_host_ids.borrow().get(project_id).cloned()?;
        (!self.linked_panes(project_id).is_empty()).then_some(id)
    }

    /// 点了某个关联页签:把它摆到前面(只有关联页签时是那一组的活动页,有宿主组时是宿主组的)。
    pub fn set_linked_front(&mut self, project_id: &str, pane_id: &str, cx: &mut Context<Self>) {
        if self.put_linked_front(project_id, pane_id) {
            cx.changed(StoreEvent::LayoutChanged);
        }
    }

    /// [`Self::set_linked_front`] 去掉通知的那一半(子代理开跑时由调用方统一发事件)。返回变了没有。
    pub(super) fn put_linked_front(&mut self, project_id: &str, pane_id: &str) -> bool {
        let own_active = self
            .project_states
            .get(project_id)
            .and_then(|s| s.active_layout())
            .and_then(host_leaf)
            .and_then(|leaf| match leaf {
                SplitNode::Leaf { active_pane_id, .. } => Some(active_pane_id.clone()),
                SplitNode::Split { .. } => None,
            });
        let front = LinkedFront {
            pane_id: pane_id.to_string(),
            own_active,
        };
        if self
            .linked_front
            .get(project_id)
            .is_some_and(|f| f.pane_id == front.pane_id && f.own_active == front.own_active)
        {
            return false;
        }
        self.linked_front.insert(project_id.to_string(), front);
        true
    }

    /// 项目的宿主组此刻显示哪一页(没有布局也没有关联页签 = `None`)。
    pub(super) fn host_front_pane_id(&self, project_id: &str) -> Option<String> {
        let layout = self.display_layout(project_id)?;
        match host_leaf(&layout)? {
            SplitNode::Leaf { active_pane_id, .. } => Some(active_pane_id.clone()),
            SplitNode::Split { .. } => None,
        }
    }

    /// 本项目的这个 pane 是不是正被宿主组里的关联 / 子代理页签盖住、不在屏上。按 pane 的快捷键
    /// (关闭 / 分屏 / 最大化……)不许落到它头上。
    pub fn is_covered_by_linked(&self, project_id: &str, pane_id: &str) -> bool {
        self.host_shows_linked(project_id)
            && self
                .project_states
                .get(project_id)
                .and_then(|s| s.active_layout())
                .and_then(host_leaf)
                .is_some_and(|leaf| leaf.pane(pane_id).is_some())
    }

    /// 活动项目里此刻该拿键盘的那个**看得见的** pane,连同它的属主项目。通常就是
    /// [`Self::active_pane_id`];那一页正被关联 / 子代理页签盖住、或本项目自己一个 pane 都没有时,
    /// 换成屏上摆着的那个页签 —— 不然键盘进了看不见的终端,打的字全落在那里。
    pub fn active_visible_pane(&self) -> Option<(String, PaneState)> {
        let active = self.active_project_id.as_deref()?;
        let own = self
            .active_pane_id(active)
            .filter(|id| !self.is_covered_by_linked(active, id));
        if let Some(own) = own {
            let pane = self.project_states.get(active)?.pane(&own)?.clone();
            return Some((active.to_string(), pane));
        }
        let shown = self.active_linked_shown_pane()?;
        self.linked_panes(active)
            .into_iter()
            .find(|l| l.pane.id == shown.id)
            .map(|l| (l.owner_project_id, l.pane))
    }

    /// 用户切到了 W 自己的某个页签:它若在宿主组里,关联页签就不再摆在前面。
    /// 不发事件:调用方(切页签)本来就会发布局变化。
    pub(super) fn drop_linked_front_for(&mut self, project_id: &str, pane_id: &str) {
        if !self.linked_front.contains_key(project_id) {
            return;
        }
        let in_host = self
            .project_states
            .get(project_id)
            .and_then(|s| s.active_layout())
            .and_then(host_leaf)
            .is_some_and(|leaf| leaf.pane(pane_id).is_some());
        if in_host {
            self.linked_front.remove(project_id);
        }
    }

    /// 某 pane 在哪个项目的布局里(跨全部项目;关联组里的 pane 用它找回属主)。
    pub fn owner_of_pane(&self, pane_id: &str) -> Option<String> {
        self.project_states
            .iter()
            .find(|(_, state)| state.pane(pane_id).is_some())
            .map(|(pid, _)| pid.clone())
    }

    /// 活动项目里此刻摆在前面显示着的关联 pane(没有 = `None`):只有关联页签时是那一组的
    /// 活动页,有宿主组时是被点到前面来的那个。宿主组被别的组最大化盖住时不算显示着。
    pub fn active_linked_shown_pane(&self) -> Option<PaneState> {
        let active = self.active_project_id.as_deref()?;
        let layout = self.display_layout(active)?;
        let host = match self.maximized_pane_id(active) {
            Some(max) => layout.leaf_of_pane(max),
            None => host_leaf(&layout),
        }?;
        let SplitNode::Leaf {
            panes,
            active_pane_id,
            ..
        } = host
        else {
            return None;
        };
        let shown = panes
            .iter()
            .find(|p| &p.id == active_pane_id)
            .or_else(|| panes.first())?;
        let own = self
            .project_states
            .get(active)
            .is_some_and(|s| s.pane(&shown.id).is_some());
        (!own).then(|| shown.clone())
    }

    /// 项目 `project_id` 的宿主组此刻是不是正摆着一个关联页签(W 自己那页被盖住、不在屏上)。
    pub fn host_shows_linked(&self, project_id: &str) -> bool {
        let Some(front) = self.linked_front.get(project_id) else {
            return false;
        };
        let host_active = self
            .project_states
            .get(project_id)
            .and_then(|s| s.active_layout())
            .and_then(host_leaf)
            .and_then(|leaf| match leaf {
                SplitNode::Leaf { active_pane_id, .. } => Some(active_pane_id.as_str()),
                SplitNode::Split { .. } => None,
            });
        host_active.is_some()
            && front.own_active.as_deref() == host_active
            && self
                .linked_panes(project_id)
                .iter()
                .any(|l| l.pane.id == front.pane_id)
    }

    /// `leaf_id` 是不是项目 `project_id` 活动布局的宿主组(关联页签拼在这一组里)。
    pub fn is_host_leaf(&self, project_id: &str, leaf_id: &str) -> bool {
        self.project_states
            .get(project_id)
            .and_then(|s| s.active_layout())
            .and_then(host_leaf)
            .is_some_and(|leaf| leaf.id() == leaf_id)
    }

    /// 这个 pane 是不是正以「关联」身份显示在活动项目里(它的属主不是活动项目)。
    pub fn is_linked_into_active(&self, pane_id: &str) -> bool {
        let Some(active) = self.active_project_id.as_deref() else {
            return false;
        };
        if self.is_subagent_pane(pane_id) {
            return self
                .subagent_panes_in(active)
                .iter()
                .any(|l| l.pane.id == pane_id);
        }
        let Some(owner) = self.owner_of_pane(pane_id) else {
            return false;
        };
        owner != active
            && self
                .project_states
                .get(&owner)
                .and_then(|s| s.pane(pane_id))
                .and_then(|pane| self.pane_link_target(&owner, pane))
                .as_deref()
                == Some(active)
    }

    /// hook 上报的 AI 会话当前目录变了(见 [`mt_ai::PaneCwd`])。
    pub(super) fn apply_ai_cwd(&mut self, change: mt_ai::PaneCwd, cx: &mut Context<Self>) {
        let changed = match change.cwd {
            Some(cwd) => {
                // 只收活 pane 的:迟到事件不该给已关掉的终端留一条永远摘不掉的记录
                let live = self
                    .project_states
                    .values()
                    .any(|s| s.layouts().any(|l| l.pane_by_pty(change.pty_id).is_some()));
                if !live {
                    return;
                }
                self.ai_cwds.insert(change.pty_id, cwd.clone()) != Some(cwd)
            }
            None => self.ai_cwds.remove(&change.pty_id).is_some(),
        };
        if changed {
            // 关联只影响「哪个项目也显示它」:与会话身份同一类读者(终端区 / 项目行 / 切换器 /
            // 会话抽屉 / 移动端结构同步),不另开事件种类
            cx.changed(StoreEvent::PaneSessionChanged);
        }
    }

    /// PTY 收场(退出 / 关 pane / 重连换 PTY):它的「当前目录」与派出去的子代理随之作废。
    pub(super) fn forget_ai_cwd(&mut self, pty_id: u32) {
        self.ai_cwds.remove(&pty_id);
        self.forget_subagents(pty_id);
    }
}

#[cfg(test)]
mod tests {
    use gpui::{AppContext as _, TestAppContext};
    use mt_config::{AppConfig, ProjectConfig};

    use super::*;
    use crate::tree::{PaneStatus, ProjectPanel};

    fn config() -> AppConfig {
        let mut cfg = AppConfig::default();
        cfg.projects
            .push(ProjectConfig::new("p", "repo", "/work/repo"));
        let mut wt = ProjectConfig::new("w", "feat", "/work/repo/.claude/worktrees/feat");
        wt.parent_project_id = Some("p".into());
        cfg.projects.push(wt);
        cfg
    }

    fn terminal(pty: u32) -> PaneState {
        let mut pane = PaneState::new("pwsh");
        pane.pty_id = Some(pty);
        pane
    }

    #[gpui::test]
    fn 终端里的会话进了worktree_两边都看得到同一个pane且只有属主持有(
        cx: &mut TestAppContext,
    ) {
        let store = cx.new(|cx| AppStore::git_test_store(config(), cx));
        store.update(cx, |s, cx| {
            let mut pane = terminal(7);
            pane.status = PaneStatus::AiWorking;
            let pane_id = pane.id.clone();
            s.project_states.entry("p".into()).or_default();
            s.project_states.entry("w".into()).or_default();
            let state = s.project_states.get_mut("p").unwrap();
            let panel = ProjectPanel::new(SplitNode::leaf(pane));
            state.active_panel_id = Some(panel.id.clone());
            state.panels.push(panel);

            // 还在项目根:不关联
            s.apply_ai_cwd(
                mt_ai::PaneCwd {
                    pty_id: 7,
                    cwd: Some("/work/repo".into()),
                },
                cx,
            );
            assert!(s.linked_panes("w").is_empty());
            assert!(s.display_layout("w").is_none());
            assert_eq!(s.linked_light("w"), StatusLight::Idle);

            // EnterWorktree:W 显示关联组,项目行并上 ai-working 灯;主项目照旧
            s.apply_ai_cwd(
                mt_ai::PaneCwd {
                    pty_id: 7,
                    cwd: Some("/work/repo/.claude/worktrees/feat/src".into()),
                },
                cx,
            );
            let linked = s.linked_panes("w");
            assert_eq!(linked.len(), 1);
            assert_eq!(linked[0].owner_project_id, "p");
            assert_eq!(linked[0].pane.id, pane_id);
            assert!(s.linked_panes("p").is_empty(), "属主自己不算关联");
            assert_eq!(s.project_light_with_links("w"), StatusLight::AiWorking);
            let linked_only_id = match s.display_layout("w").as_deref() {
                Some(SplitNode::Leaf { id, panes, .. }) => {
                    assert_eq!(panes[0].pty_id, Some(7));
                    id.clone()
                }
                other => panic!("W 没有自己的布局时整块就是关联组: {other:?}"),
            };
            assert!(
                matches!(s.display_layout("w").as_deref(), Some(n) if n.id() == linked_only_id),
                "只有关联页签的那一组每次都是同一个叶子 id"
            );
            assert!(s.live_node_ids().contains(&linked_only_id));
            assert!(
                s.project_states["w"].panels.is_empty(),
                "关联不落进 W 的布局"
            );
            assert_eq!(s.owner_of_pane(&pane_id).as_deref(), Some("p"));

            // 完成标只挂在 worktree 行上;属主或 worktree 是活动项目都算正看着
            s.active_project_id = None;
            assert_eq!(s.attention_target("p", &pane_id), ("w".to_string(), false));
            s.active_project_id = Some("w".into());
            assert_eq!(s.attention_target("p", &pane_id), ("w".to_string(), true));
            s.active_project_id = Some("p".into());
            assert_eq!(s.attention_target("p", &pane_id), ("w".to_string(), true));
            s.active_project_id = None;

            // W 新建第一个终端:落进同一个叶子 id(页签进出的动画接得上),关联页签排在最前面、
            // W 自己的页签跟在后面;宿主组照旧显示 W 自己的活动页签,W 的树里一个字都不多
            let own = terminal(8);
            let own_id = own.id.clone();
            let host_id = s.first_leaf_id_for("w");
            assert_eq!(host_id.as_deref(), Some(linked_only_id.as_str()));
            let wstate = s.project_states.get_mut("w").unwrap();
            let panel = ProjectPanel::new(first_panel_leaf(host_id, own));
            let own_leaf_id = panel.layout.id().to_string();
            assert_eq!(own_leaf_id, linked_only_id);
            wstate.active_panel_id = Some(panel.id.clone());
            wstate.panels.push(panel);
            match s.display_layout("w").as_deref() {
                Some(SplitNode::Leaf {
                    id,
                    panes,
                    active_pane_id,
                }) => {
                    assert_eq!(id, &own_leaf_id, "合并进 W 自己的那一组,不另起合成组");
                    let order: Vec<&str> = panes.iter().map(|p| p.id.as_str()).collect();
                    assert_eq!(order, [pane_id.as_str(), own_id.as_str()]);
                    assert_eq!(active_pane_id, &own_id);
                }
                other => panic!("应合并成一组: {other:?}"),
            }
            assert_eq!(s.project_states["w"].all_panes().len(), 1);
            assert!(s.active_linked_shown_pane().is_none());

            // 点关联页签:宿主组临时显示它;W 自己的活动页签被盖住
            s.set_linked_front("w", &pane_id, cx);
            assert!(matches!(
                s.display_layout("w").as_deref(),
                Some(SplitNode::Leaf { active_pane_id, .. }) if active_pane_id == &pane_id
            ));
            assert!(s.host_shows_linked("w"));
            assert!(s.is_host_leaf("w", &own_leaf_id));

            // W 在这一组里新建了终端(活动页签变了):关联页签让位,新建的跟在最后
            let added = terminal(9);
            let added_id = added.id.clone();
            s.project_states
                .get_mut("w")
                .unwrap()
                .active_layout_mut()
                .unwrap()
                .append_pane(Some(&own_id), added);
            match s.display_layout("w").as_deref() {
                Some(SplitNode::Leaf {
                    panes,
                    active_pane_id,
                    ..
                }) => {
                    let order: Vec<&str> = panes.iter().map(|p| p.id.as_str()).collect();
                    assert_eq!(
                        order,
                        [pane_id.as_str(), own_id.as_str(), added_id.as_str()]
                    );
                    assert_eq!(active_pane_id, &added_id);
                }
                other => panic!("应合并成一组: {other:?}"),
            }
            assert!(!s.host_shows_linked("w"));

            // 再点关联页签、然后点回 W 自己原本那页(活动页签没变):显式让位
            s.set_linked_front("w", &pane_id, cx);
            assert!(s.host_shows_linked("w"));
            s.drop_linked_front_for("w", &added_id);
            assert!(!s.host_shows_linked("w"));

            // W 关光了自己的终端:又只剩关联页签,仍是刚才那一组的叶子 id(关闭的动画接得上)
            let wstate = s.project_states.get_mut("w").unwrap();
            let saved = std::mem::take(&mut wstate.panels);
            let saved_active = wstate.active_panel_id.take();
            assert!(matches!(
                s.display_layout("w").as_deref(),
                Some(SplitNode::Leaf { id, panes, .. }) if id == &own_leaf_id && panes.len() == 1
            ));
            let wstate = s.project_states.get_mut("w").unwrap();
            wstate.panels = saved;
            wstate.active_panel_id = saved_active;

            // 会话结束:关联撤掉
            s.apply_ai_cwd(
                mt_ai::PaneCwd {
                    pty_id: 7,
                    cwd: None,
                },
                cx,
            );
            assert!(s.linked_panes("w").is_empty());
            assert!(
                matches!(s.display_layout("w"), Some(Cow::Borrowed(_))),
                "没有关联时原样借出 W 自己的布局"
            );
            // 没关联了:完成标回到属主自己
            assert_eq!(s.attention_target("p", &pane_id), ("p".to_string(), false));
        });
    }

    #[gpui::test]
    fn 没有活pane的迟到目录事件不留记录(cx: &mut TestAppContext) {
        let store = cx.new(|cx| AppStore::git_test_store(config(), cx));
        store.update(cx, |s, cx| {
            s.apply_ai_cwd(
                mt_ai::PaneCwd {
                    pty_id: 42,
                    cwd: Some("/work/repo/.claude/worktrees/feat".into()),
                },
                cx,
            );
            assert!(s.ai_cwds.is_empty());
        });
    }
}
