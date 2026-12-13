//! pane ↔ worktree 项目的「关联」。
//!
//! 一个终端 / GUI 会话 pane **只归属一个项目的布局**(属主,通常是主项目)。它里面的 AI 会话
//! 此刻所在目录落进同一 worktree 簇里的另一个项目 W 时(Claude `EnterWorktree`、GUI 会话在
//! 输入框底部选了 worktree、从会话侧栏在 worktree 里续接……),W 也要能看到它:
//!
//! - 属主照旧显示(pane 从不离开属主布局 —— 主项目始终能看到本项目的全部终端 / GUI 会话);
//! - 选中 W 时,终端区在 W 自己的布局旁边拼一个「关联」页签组,画的是**同一个视图实体**
//!   (`terminals` / `agent_views` 两张表本就与项目无关),不另起 PTY / 会话;
//! - W 的项目行状态灯并上关联 pane 的灯(见 [`AppStore::linked_light`])。
//!
//! **为什么不把 pane 复制进 W 的布局**:按 pane id / pty 跨项目遍历的地方有二十来处(状态
//! 更新命中第一个就 break、关闭 / 删项目按布局里的 pty 销毁、布局落盘把每个 pane 写成一条
//! `SavedPane`、恢复时给它新起一条 PTY……),副本会让它们重复计数、误杀、多起进程。关联只存
//! 「pane 此刻在哪个目录」,W 那边的显示是渲染时合成的,一个字都不落盘。
//!
//! 目录从哪来:GUI pane 取会话状态里的 `cwd`(随会话落盘);终端 pane 取 hook 上报的 AI 会话
//! 当前目录([`mt_ai::PaneCwd`],纯运行时 —— 重启续接时 PTY 本就在会话所在的桶目录里起,
//! SessionStart 会再报一次)。目录 → 项目的映射是纯函数
//! [`mt_app_core::project_tree::worktree_project_containing`](最长匹配,不认属主自身)。

use std::borrow::Cow;

use gpui::Context;
use mt_app_core::project_tree::worktree_project_containing;

use crate::tree::{PaneState, SplitDirection, SplitNode, StatusLight};

use super::events::StoreChanged as _;
use super::{AppStore, StoreEvent};

/// 合成「关联」页签组叶子的 id 前缀(后接 worktree 项目 id)。不会与 `gen_id` 撞车。
const LINKED_LEAF_PREFIX: &str = "wtlink-leaf:";
/// 「自己的布局 | 关联页签组」那道合成分隔的 id 前缀。
const LINKED_SPLIT_PREFIX: &str = "wtlink-split:";

/// 这是不是合成的「关联」页签组叶子(终端区据此换成只读的关联组渲染)。
pub fn is_linked_leaf_id(id: &str) -> bool {
    id.starts_with(LINKED_LEAF_PREFIX)
}

/// 关联进某个 worktree 项目的一个 pane(克隆;身份 / 视图仍在属主那边)。
#[derive(Clone, Debug)]
pub struct LinkedPane {
    pub owner_project_id: String,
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

    /// 关联进 `project_id` 的全部 pane(属主按项目表顺序、pane 按面板 × 树内顺序)。
    pub fn linked_panes(&self, project_id: &str) -> Vec<LinkedPane> {
        // 绝大多数时候一个关联都没有:先看有没有「可能关联出去」的 pane,免得每帧逐 pane 算映射
        if self.ai_cwds.is_empty() && self.agent_summaries.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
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

    /// 终端区实际要画的布局:项目自己的活动布局,有关联 pane 时再拼上「关联」页签组。
    ///
    /// - 没有关联:原样借出活动布局(零拷贝);
    /// - 只有关联(worktree 项目自己没开过终端,最常见):整块就是关联组;
    /// - 两边都有:左右分屏,右边是关联组,比例是运行时记的(见 `linked_split_sizes`)。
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
        let active = self
            .linked_active
            .get(project_id)
            .filter(|id| panes.iter().any(|p| &p.id == *id))
            .cloned()
            .unwrap_or_else(|| panes[0].id.clone());
        let leaf = SplitNode::Leaf {
            id: format!("{LINKED_LEAF_PREFIX}{project_id}"),
            panes,
            active_pane_id: active,
        };
        Some(Cow::Owned(match own {
            None => leaf,
            Some(own) => SplitNode::Split {
                id: format!("{LINKED_SPLIT_PREFIX}{project_id}"),
                direction: SplitDirection::Horizontal,
                children: vec![own.clone(), leaf],
                sizes: self
                    .linked_split_sizes
                    .get(project_id)
                    .filter(|s| s.len() == 2)
                    .cloned()
                    .unwrap_or_else(|| vec![50.0, 50.0]),
            },
        }))
    }

    /// 活动项目的 [`Self::display_layout`]。
    pub fn active_display_layout(&self) -> Option<Cow<'_, SplitNode>> {
        self.display_layout(self.active_project_id.as_deref()?)
    }

    /// 合成节点(关联组叶子 / 合成分隔)的 id:终端区按节点回收视图状态时要留着它们。
    pub fn linked_node_ids(&self, project_id: &str) -> Vec<String> {
        vec![
            format!("{LINKED_LEAF_PREFIX}{project_id}"),
            format!("{LINKED_SPLIT_PREFIX}{project_id}"),
        ]
    }

    /// 关联页签组里点了某个页签。
    pub fn set_linked_active(&mut self, project_id: &str, pane_id: &str, cx: &mut Context<Self>) {
        if self.linked_active.get(project_id).map(String::as_str) == Some(pane_id) {
            return;
        }
        self.linked_active
            .insert(project_id.to_string(), pane_id.to_string());
        cx.changed(StoreEvent::LayoutChanged);
    }

    /// 拖了合成分隔:比例只记在内存里(它不属于任何一棵落盘的树)。返回 `true` = 是合成分隔。
    pub(super) fn set_linked_split_sizes(
        &mut self,
        node_id: &str,
        sizes: &[f64],
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(project_id) = node_id.strip_prefix(LINKED_SPLIT_PREFIX) else {
            return false;
        };
        if sizes.len() == 2
            && self.linked_split_sizes.get(project_id).map(Vec::as_slice) != Some(sizes)
        {
            self.linked_split_sizes
                .insert(project_id.to_string(), sizes.to_vec());
            cx.changed(StoreEvent::LayoutChanged);
        }
        true
    }

    /// 某 pane 在哪个项目的布局里(跨全部项目;关联组里的 pane 用它找回属主)。
    pub fn owner_of_pane(&self, pane_id: &str) -> Option<String> {
        self.project_states
            .iter()
            .find(|(_, state)| state.pane(pane_id).is_some())
            .map(|(pid, _)| pid.clone())
    }

    /// 活动项目的「关联」页签组里此刻显示着的那个 pane(没有关联组 = `None`)。
    pub fn active_linked_shown_pane(&self) -> Option<PaneState> {
        let active = self.active_project_id.as_deref()?;
        let mut linked = self.linked_panes(active);
        if linked.is_empty() {
            return None;
        }
        let idx = self
            .linked_active
            .get(active)
            .and_then(|id| linked.iter().position(|l| &l.pane.id == id))
            .unwrap_or(0);
        Some(linked.swap_remove(idx).pane)
    }

    /// 这个 pane 是不是正以「关联」身份显示在活动项目里(它的属主不是活动项目)。
    pub fn is_linked_into_active(&self, pane_id: &str) -> bool {
        let Some(active) = self.active_project_id.as_deref() else {
            return false;
        };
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

    /// PTY 收场(退出 / 关 pane / 重连换 PTY):它的「当前目录」随之作废。
    pub(super) fn forget_ai_cwd(&mut self, pty_id: u32) {
        self.ai_cwds.remove(&pty_id);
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
            match s.display_layout("w").as_deref() {
                Some(SplitNode::Leaf { id, panes, .. }) => {
                    assert!(is_linked_leaf_id(id));
                    assert_eq!(panes[0].pty_id, Some(7));
                }
                other => panic!("W 没有自己的布局时整块就是关联组: {other:?}"),
            }
            assert!(
                s.project_states["w"].panels.is_empty(),
                "关联不落进 W 的布局"
            );
            assert_eq!(s.owner_of_pane(&pane_id).as_deref(), Some("p"));

            // W 自己也有终端:左右拼起来,左边是 W 自己的
            let own = terminal(8);
            let own_id = own.id.clone();
            let wstate = s.project_states.get_mut("w").unwrap();
            let panel = ProjectPanel::new(SplitNode::leaf(own));
            wstate.active_panel_id = Some(panel.id.clone());
            wstate.panels.push(panel);
            match s.display_layout("w").as_deref() {
                Some(SplitNode::Split { children, .. }) => {
                    assert!(children[0].pane(&own_id).is_some());
                    assert!(is_linked_leaf_id(children[1].id()));
                }
                other => panic!("应拼成左右分屏: {other:?}"),
            }

            // 会话结束:关联撤掉
            s.apply_ai_cwd(
                mt_ai::PaneCwd {
                    pty_id: 7,
                    cwd: None,
                },
                cx,
            );
            assert!(s.linked_panes("w").is_empty());
            assert!(matches!(
                s.display_layout("w").as_deref(),
                Some(SplitNode::Leaf { id, .. }) if !is_linked_leaf_id(id)
            ));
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
