//! 「重新打开已关闭的终端」的 `AppStore` 壳层方法。
//!
//! 已关闭栈结构与重开落点纯逻辑已下沉至 [`mt_service::store::reopen`]；
//! 这里原样再导出并保留与 GPUI `Window` / `AppStore` 交互的方法。

use std::path::Path;

use gpui::{Context, Window};

pub use mt_service::store::reopen::{
    ClosedPane, ReopenSlot, insert_into_leaf, push_closed, reopen_resumes, reopen_slot,
    reopened_pane,
};

use crate::tree::{ProjectPanel, SplitNode};

use super::AppStore;

impl AppStore {
    /// 关闭之前把这几个 pane 记进项目的已关闭栈。`pane_ids` 按 tab 顺序给；
    /// 已经不在布局里的 id 跳过。
    pub fn remember_closed_panes(&mut self, project_id: &str, pane_ids: &[String]) {
        let Some(state) = self.project_states.get(project_id) else {
            return;
        };
        let batch: Vec<ClosedPane> = pane_ids
            .iter()
            .filter_map(|id| {
                let SplitNode::Leaf {
                    id: leaf_id, panes, ..
                } = state.leaf_of_pane(id)?
                else {
                    return None;
                };
                let index = panes.iter().position(|p| &p.id == id)?;
                let pane = &panes[index];
                // GUI Agent 会话不进终端重开栈（可从历史会话面板随时续接）
                if pane.is_agent() {
                    return None;
                }
                Some(ClosedPane {
                    label: self.pane_title_parts(project_id, pane).0,
                    shell_name: pane.shell_name.clone(),
                    cwd: pane.cwd.clone(),
                    custom_title: pane.custom_title.clone(),
                    ai_session: pane.ai_session.clone(),
                    leaf_id: leaf_id.clone(),
                    index,
                })
            })
            .collect();
        if batch.is_empty() {
            return;
        }
        if let Some(state) = self.project_states.get_mut(project_id) {
            push_closed(&mut state.closed_panes, batch);
        }
    }

    /// 某个 pane 所在那一组的全部 pane id（tab 顺序）。关整组入栈前用。
    pub fn leaf_pane_ids(&self, project_id: &str, pane_id: &str) -> Vec<String> {
        match self
            .project_states
            .get(project_id)
            .and_then(|s| s.leaf_of_pane(pane_id))
        {
            Some(SplitNode::Leaf { panes, .. }) => panes.iter().map(|p| p.id.clone()).collect(),
            _ => Vec::new(),
        }
    }

    /// 下一个会被重开的终端的显示名（栈顶）；栈空返回 `None`（入口据此置灰）。
    pub fn next_closed_label(&self, project_id: &str) -> Option<String> {
        self.project_states
            .get(project_id)
            .and_then(|s| s.closed_panes.last())
            .map(|entry| entry.label.clone())
    }

    /// 重开栈顶那一个（Ctrl+Shift+Z / 菜单）。栈空返回 `false`。
    pub fn reopen_closed_pane(
        &mut self,
        project_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(remote) = self
            .project(project_id)
            .map(|p| p.ssh_connection_id.is_some())
        else {
            return false;
        };
        let Some(entry) = self
            .project_states
            .get_mut(project_id)
            .and_then(|s| s.closed_panes.pop())
        else {
            return false;
        };
        match entry.cwd.clone() {
            Some(cwd) if !remote => {
                let project_id = project_id.to_string();
                cx.spawn_in(window, async move |this, cx| {
                    let exists = cx
                        .background_executor()
                        .spawn(async move { Path::new(&cwd).is_dir() })
                        .await;
                    let _ = this.update_in(cx, |store, window, cx| {
                        store.place_reopened(&project_id, entry, exists, window, cx);
                    });
                })
                .detach();
            }
            _ => self.place_reopened(project_id, entry, true, window, cx),
        }
        true
    }

    /// 把弹出来的那一项落进树里并起 PTY。
    fn place_reopened(
        &mut self,
        project_id: &str,
        mut entry: ClosedPane,
        cwd_ok: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(remote) = self
            .project(project_id)
            .map(|p| p.ssh_connection_id.is_some())
        else {
            return;
        };
        if !cwd_ok {
            entry.cwd = None;
        }
        let auto_resume = self.config.ai_auto_resume.unwrap_or(true);
        let pane = reopened_pane(&entry, reopen_resumes(&entry, auto_resume, remote));
        let pane_id = pane.id.clone();
        let focused = self.active_pane_id(project_id);
        // worktree 项目屏上只有关联页签时,重开的这个落进那一组(同一个叶子 id,见 `worktree_link`)
        let host_id = self.first_leaf_id_for(project_id);
        let Some(state) = self.project_states.get_mut(project_id) else {
            return;
        };
        let slot = reopen_slot(
            &state.panels,
            state.active_panel_id.as_deref(),
            focused.as_deref(),
            &entry,
        );
        let placed = match slot {
            ReopenSlot::Leaf { leaf_id, index } => state
                .node_mut(&leaf_id)
                .is_some_and(|leaf| insert_into_leaf(leaf, pane, index)),
            ReopenSlot::NewPanel => {
                let host_id = host_id.filter(|_| state.panels.is_empty());
                let panel =
                    ProjectPanel::new(super::worktree_link::first_panel_leaf(host_id, pane));
                state.active_panel_id = Some(panel.id.clone());
                state.panels.push(panel);
                true
            }
        };
        if !placed {
            return;
        }
        let panel_id = self
            .project_states
            .get(project_id)
            .and_then(|s| s.panel_id_of_pane(&pane_id))
            .map(str::to_string);
        if let Some(panel_id) = panel_id {
            self.set_active_panel(project_id, &panel_id, cx);
        }
        self.hydrate_project(project_id, cx);
        self.after_layout_change(project_id, cx);
        self.jump_to_pane(project_id, &pane_id, window, cx);
    }
}
