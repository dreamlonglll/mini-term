//! 输入框底部的分支芯片：和订阅额度同一行，放在 `5h` / `7d` 的左边。
//!
//! - `⎇ 分支`：仅在目录属于 Git 仓库且探到分支时展示。
//! - **发首条消息前**（且项目块里同一 worktree 簇有多个项目时）带下拉箭头，点击弹出同一
//!   worktree 簇的全部项目（主项目 + worktree 子项目），选一个就把会话的工作目录换过去
//!   （[`AgentSessionManager::change_workspace`]）；会话仍归原项目，页签不搬家 —— worktree
//!   项目那边按目录「关联」显示同一个会话（`store::worktree_link`）。
//! - 开聊后（或无可切换的 worktree 时）只读，点击复制分支名。
//!
//! 分支名要读 git（阻塞），按目录在后台探一次缓存在 `aux.workspace_probe` 里。
//!
//! [`AgentSessionManager::change_workspace`]: mt_service::agent_session::AgentSessionManager::change_workspace

use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, Pixels, Point, SharedString, Styled, Window, div, prelude::FluentBuilder as _,
    px,
};
use mt_app_core::agent_session::AgentThreadState;
use mt_app_core::project_tree::{cluster_project_at, local_worktree_cluster};
use mt_ui::tooltip::TooltipExt as _;

use crate::i18n::{t, tr};
use crate::menu::{self, MenuEntry, MenuItem, MenuOptions};
use crate::notify::ToastKind;
use crate::toast;
use crate::ui;

use super::AgentSessionView;
use super::icons::{ICON_CHECK, ICON_CHEVRON_DOWN, ICON_FOLDER, icon};
use super::theme::{ChatTokens, ChatTypography};

/// 后台探到的仓库分支信息。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WorkspaceProbe {
    /// HEAD 所在分支（detached 时是 `(1a2b3c4)` 这种短 hash，空仓库 / 非仓库为 `None`）。
    pub branch: Option<String>,
}

/// 读 git 判断当前分支（阻塞，只在后台调）。
fn probe_workspace(cwd: &Path) -> WorkspaceProbe {
    // WSL / 网络路径:git2 探测慢且意义不大(与项目列表 ⎇ 徽章同口径)
    if cwd.to_string_lossy().starts_with(r"\\") {
        return WorkspaceProbe { branch: None };
    }
    if let Some(Some(branch)) = mt_project::git::get_worktree_branches(&[cwd.to_path_buf()])
        .into_iter()
        .next()
    {
        return WorkspaceProbe {
            branch: Some(branch),
        };
    }
    match mt_project::git::current_head_label(cwd) {
        Ok(branch) => WorkspaceProbe { branch },
        Err(_) => WorkspaceProbe { branch: None },
    }
}

/// 项目块里同一 worktree 簇的一个候选目录。
#[derive(Clone, Debug)]
struct WorkspaceOption {
    name: String,
    path: String,
    current: bool,
}

impl AgentSessionView {
    /// 会话目录变了（或还没探过）：后台探一次分支 / 检出类型，探完重画。
    pub(super) fn sync_workspace_probe(&mut self, cwd: &Path, cx: &mut Context<Self>) {
        if cwd.as_os_str().is_empty()
            || self
                .aux
                .workspace_probe
                .as_ref()
                .is_some_and(|(probed, _)| probed == cwd)
        {
            return;
        }
        let cwd = cwd.to_path_buf();
        self.aux.workspace_probe = Some((cwd.clone(), None));
        let probe_dir = cwd.clone();
        cx.spawn(async move |this, cx| {
            let probe = cx
                .background_executor()
                .spawn(async move { probe_workspace(&probe_dir) })
                .await;
            let _ = this.update(cx, |this, cx| {
                // 探的途中目录又换了:这份作废,新目录那次自己会回来
                if let Some((probed, slot)) = this.aux.workspace_probe.as_mut()
                    && *probed == cwd
                {
                    *slot = Some(probe);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// 项目块里与会话同一 worktree 簇的候选目录（主项目在前）。
    fn workspace_options(&self, state: &AgentThreadState, cx: &gpui::App) -> Vec<WorkspaceOption> {
        let store = self.store.read(cx);
        let cwd = state.cwd.to_string_lossy();
        let at = cluster_project_at(store.projects(), &state.project_id, &cwd);
        local_worktree_cluster(store.projects(), &state.project_id)
            .into_iter()
            .filter_map(|id| store.project(&id))
            .map(|p| WorkspaceOption {
                name: p.name.clone(),
                path: p.path.clone(),
                current: at.as_deref() == Some(p.id.as_str()),
            })
            .collect()
    }

    /// 点了分支芯片：首条消息前且有可切换 worktree 就弹切换菜单，其余情况复制分支名。
    fn on_workspace_branch_pressed(
        &mut self,
        branch: String,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.manager.snapshot(&self.id) else {
            return;
        };
        let options = self.workspace_options(&state, cx);
        if !state.workspace_switchable() || options.len() < 2 {
            self.copy_with_toast(branch, t("agentSession", "workspaceBranchCopied"), cx);
            return;
        }
        let mut entries: Vec<MenuEntry> = vec![MenuEntry::Header(
            t("agentSession", "workspacePickerHeader").into(),
        )];
        for opt in options {
            let (mgr, sid) = (self.manager.clone(), self.id.clone());
            let (project_id, title) = (state.project_id.clone(), state.title.clone());
            let target = opt.path.clone();
            let current = opt.current;
            let item = MenuItem::new(opt.name)
                .detail(opt.path)
                .icon(move |_window, _cx| {
                    let color = if current {
                        ui::accent()
                    } else {
                        ui::text_muted()
                    };
                    icon(if current { ICON_CHECK } else { ICON_FOLDER }, 13.0, color)
                        .into_any_element()
                })
                .on_click(move |_window, cx| {
                    if current {
                        return;
                    }
                    // 成功后管理器发结构事件,store 的会话摘要(关联显示、项目行灯都按它算)随之刷新
                    if let Err(err) = mgr.change_workspace(&sid, PathBuf::from(&target), None) {
                        toast::push_message(
                            ToastKind::Error,
                            project_id.clone(),
                            title.clone(),
                            tr!(
                                "agentSession",
                                "workspaceSwitchFailed",
                                err = format!("{err:#}")
                            ),
                            cx,
                        );
                    }
                });
            entries.push(item.into());
        }
        entries.push(menu::separator());
        let path = state.cwd.to_string_lossy().into_owned();
        let view = cx.entity().downgrade();
        entries.push(menu::item(
            t("agentSession", "workspaceCopyPath"),
            move |_window, cx| {
                let path = path.clone();
                let _ = view.update(cx, |this, cx| {
                    this.copy_with_toast(path, t("agentSession", "workspacePathCopied"), cx);
                });
            },
        ));
        menu::show_with(
            position,
            entries,
            MenuOptions {
                anchor_bottom: true,
                min_width: Some(px(240.0)),
                max_width: Some(px(420.0)),
                ..MenuOptions::default()
            },
            window,
            cx,
        );
    }

    fn copy_with_toast(&self, text: String, done: &str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        if let Some(state) = self.manager.snapshot(&self.id) {
            toast::push_message(
                ToastKind::Info,
                state.project_id,
                state.title,
                done.to_string(),
                cx,
            );
        }
    }
}

const BRANCH_CHIP_MAX_W_PX: f32 = 240.0;

/// 已构建的分支芯片及其实测自然宽度（供同行的订阅额度条按真实剩余空间分档）。
pub(super) struct RenderedWorkspaceChip {
    pub element: AnyElement,
    pub natural_width_px: f32,
}

/// 输入框底部那一行最左边的分支芯片（仅在目录处于 Git 仓库且探到分支时展示）。
pub(super) fn render_workspace_chip(
    view: &AgentSessionView,
    state: &AgentThreadState,
    tokens: ChatTokens,
    typo: ChatTypography,
    window: &Window,
    cx: &mut Context<AgentSessionView>,
) -> Option<RenderedWorkspaceChip> {
    if state.cwd.as_os_str().is_empty() {
        return None;
    }
    let branch = view
        .aux
        .workspace_probe
        .as_ref()
        .filter(|(probed, _)| *probed == state.cwd)
        .and_then(|(_, probe)| probe.as_ref())
        .and_then(|probe| probe.branch.clone())?;

    let path = state.cwd.to_string_lossy().into_owned();
    let switchable = state.workspace_switchable() && view.workspace_options(state, cx).len() > 1;
    let tip: SharedString = if switchable {
        tr!("agentSession", "workspaceSwitchTip", path = path.as_str())
    } else {
        tr!(
            "agentSession",
            "workspaceBranchTip",
            branch = branch.as_str()
        )
    }
    .into();

    let xxs = typo.xxs_size();
    let natural_width_px = {
        // px(4)*2 + branch 图标(12) + gap(4) + 等宽分支名 (+ 可选下拉箭头)
        let mut w = 8.0
            + 12.0
            + 4.0
            + super::composer::measure_mono_text(window, &branch, xxs, FontWeight::NORMAL);
        if switchable {
            w += 4.0 + 10.0;
        }
        w.min(BRANCH_CHIP_MAX_W_PX)
    };

    let branch_for_click = branch.clone();
    let branch_chip = div()
        .id("agent-workspace-branch")
        .debug_selector(|| "agent-workspace-branch".into())
        .flex()
        .items_center()
        .gap(px(4.0))
        .min_w(px(0.0))
        .max_w(px(BRANCH_CHIP_MAX_W_PX))
        .flex_shrink(1.0)
        .overflow_hidden()
        .h(px(20.0))
        .px(px(4.0))
        .rounded(px(5.0))
        .cursor_pointer()
        .text_color(tokens.text_subtle)
        .hover(move |s| s.bg(tokens.hover_bg))
        .tip(tip)
        .child(icon(crate::git::ui::ICON_BRANCH, 12.0, tokens.text_hint))
        .child(ui::mono(div()).min_w(px(0.0)).truncate().child(branch))
        .when(switchable, |el| {
            el.child(icon(ICON_CHEVRON_DOWN, 10.0, tokens.text_hint))
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                this.on_workspace_branch_pressed(
                    branch_for_click.clone(),
                    event.position,
                    window,
                    cx,
                );
            }),
        );

    let element = div()
        .id("agent-workspace-row")
        .flex_1()
        .flex()
        .items_center()
        .min_w(px(0.0))
        .overflow_hidden()
        .text_size(xxs)
        .child(branch_chip)
        .into_any_element();

    Some(RenderedWorkspaceChip {
        element,
        natural_width_px,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 不在仓库里的目录与网络路径不返回分支() {
        let dir =
            std::env::temp_dir().join(format!("mt-workspace-chip-probe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let probe = probe_workspace(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        // 临时目录不在任何仓库里(Repository::open 不往上找)
        assert_eq!(probe.branch, None);
        assert_eq!(
            probe_workspace(Path::new(r"\\wsl$\Ubuntu\home\me")).branch,
            None,
            "网络路径不探"
        );
    }
}
