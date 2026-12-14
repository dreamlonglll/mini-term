//! 输入框底部的分支芯片：和订阅额度同一行，放在 `5h` / `7d` 的左边。
//!
//! - `⎇ 分支`：仅在目录属于 Git 仓库且探到分支时展示。
//! - **发首条消息前**带下拉箭头，左键弹出会话所属项目的「Worktree 管理」弹窗
//!   （[`crate::git::worktree::open_for_session`]）：点一行就把会话的工作目录换过去
//!   （[`AgentSessionManager::change_workspace`]），也能新建 worktree 并在创建后切过去；会话仍归
//!   原项目，页签不搬家 —— worktree 项目那边按目录「关联」显示同一个会话（`store::worktree_link`）。
//! - 会话开始后（`workspace_switchable()` 为假）芯片只读：没有手型、悬停底色与下拉箭头，左键不响应。
//! - 右键菜单复制分支名 / 路径（任何时候都可用）。
//!
//! 分支名要读 git（阻塞），按目录在后台探一次缓存在 `aux.workspace_probe` 里。
//!
//! [`AgentSessionManager::change_workspace`]: mt_service::agent_session::AgentSessionManager::change_workspace

use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{
    AnyElement, App, Context, FontWeight, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, ParentElement, Pixels, Point, SharedString, Styled, Window, div,
    prelude::FluentBuilder as _, px,
};
use mt_app_core::agent_session::AgentThreadState;
use mt_ui::tooltip::TooltipExt as _;
use mt_ui::wave::WaveExt as _;

use crate::i18n::{t, tr};
use crate::menu::{self, MenuOptions};
use crate::notify::ToastKind;
use crate::toast;
use crate::ui;

use super::AgentSessionView;
use super::icons::{ICON_CHEVRON_DOWN, icon};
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

    /// 左键分支芯片：弹出会话所属项目的 Worktree 管理弹窗，切换 / 新建作用在会话工作目录上。
    /// 会话开始后（不能再切目录）芯片不可点，这里也不开。
    fn open_worktree_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.manager.snapshot(&self.id) else {
            return;
        };
        if !state.workspace_switchable() {
            return;
        }
        let context = crate::git::backend::project_context(self.store.read(cx), &state.project_id);
        let (mgr, sid) = (self.manager.clone(), self.id.clone());
        let (project_id, title) = (state.project_id.clone(), state.title.clone());
        let session = crate::git::worktree::SessionTarget {
            cwd: state.cwd.to_string_lossy().into_owned(),
            switch: Rc::new(move |target: String, cx: &mut App| {
                // 成功后管理器发结构事件,store 的会话摘要(关联显示、项目行灯都按它算)随之刷新
                match mgr.change_workspace(&sid, PathBuf::from(&target), None) {
                    Ok(()) => true,
                    Err(err) => {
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
                        false
                    }
                }
            }),
        };
        crate::git::worktree::open_for_session(
            context,
            Some(state.project_id.clone()),
            session,
            window,
            cx,
        );
    }

    /// 右键分支芯片：复制分支名 / 路径。
    fn show_workspace_copy_menu(
        &mut self,
        branch: String,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.manager.snapshot(&self.id) else {
            return;
        };
        let path = state.cwd.to_string_lossy().into_owned();
        let (view_for_branch, view_for_path) = (cx.entity().downgrade(), cx.entity().downgrade());
        let entries = vec![
            menu::item(
                t("agentSession", "workspaceCopyBranch"),
                move |_window, cx| {
                    let branch = branch.clone();
                    let _ = view_for_branch.update(cx, |this, cx| {
                        this.copy_with_toast(
                            branch,
                            t("agentSession", "workspaceBranchCopied"),
                            cx,
                        );
                    });
                },
            ),
            menu::item(
                t("agentSession", "workspaceCopyPath"),
                move |_window, cx| {
                    let path = path.clone();
                    let _ = view_for_path.update(cx, |this, cx| {
                        this.copy_with_toast(path, t("agentSession", "workspacePathCopied"), cx);
                    });
                },
            ),
        ];
        menu::show_with(
            position,
            entries,
            MenuOptions {
                anchor_bottom: true,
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
    // 会话开始后不能再切目录:芯片只读(无手型 / 悬停底色 / 下拉箭头,左键不响应),右键复制照旧
    let switchable = state.workspace_switchable();
    let tip: SharedString = if switchable {
        tr!("agentSession", "workspaceSwitchTip", path = path.as_str())
    } else {
        tr!("agentSession", "workspaceLockedTip", path = path.as_str())
    }
    .into();

    let xxs = typo.xxs_size();
    let natural_width_px = {
        // px(4)*2 + branch 图标(12) + gap(4) + 等宽分支名 (+ gap(4) + 下拉箭头(10))
        let mut w = 8.0
            + 12.0
            + 4.0
            + super::composer::measure_mono_text(window, &branch, xxs, FontWeight::NORMAL);
        if switchable {
            w += 4.0 + 10.0;
        }
        w.min(BRANCH_CHIP_MAX_W_PX)
    };

    let branch_for_menu = branch.clone();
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
        .text_color(tokens.text_subtle)
        .tip(tip)
        .child(icon(crate::git::ui::ICON_BRANCH, 12.0, tokens.text_hint))
        .child(ui::mono(div()).min_w(px(0.0)).truncate().child(branch))
        .when(switchable, |el| {
            el.cursor_pointer()
                .hover(move |s| s.bg(tokens.hover_bg))
                // 点击水波纹:与输入框其它可点芯片同口径(只读态不挂,免得像能点)
                .wave_rounded(px(5.0))
                // 箭头不缩:分支名太长时让名字截断,点开弹窗的提示始终看得见
                .child(
                    div()
                        .flex_none()
                        .child(icon(ICON_CHEVRON_DOWN, 10.0, tokens.text_hint)),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.open_worktree_modal(window, cx);
                    }),
                )
        })
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                this.show_workspace_copy_menu(branch_for_menu.clone(), event.position, window, cx);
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
