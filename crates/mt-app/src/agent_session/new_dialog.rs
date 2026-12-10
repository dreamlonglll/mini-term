//! 新建 GUI Agent Session 弹窗（选择 Claude Code / Codex / Antigravity、权限模式与可选独立 Git Worktree）。

use std::path::PathBuf;

use gpui::{
    App, AppContext as _, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{Input, InputState, Textarea, TextareaState};
use mt_app_core::agent_session::{AgentDriverKind, ComposerSubmission, PermissionMode};
use mt_service::agent_session::CreateSessionRequest;
use mt_ui::icons::{AiVendor, BrandIcon};

use crate::git::worktree::sanitize_branch_for_dir;
use crate::i18n::{t, tr};
use crate::notify::ToastKind;
use crate::prompt::{DIALOG_W, confirm_footer, dialog_title, open_guarded};
use crate::store::AppStore;
use crate::toast;
use crate::ui;

use super::composer::permission_mode_label;

const DIALOG_KIND: &str = "new-agent-session";

struct NewAgentSessionForm {
    project_id: String,
    project_name: String,
    project_path: PathBuf,
    driver: AgentDriverKind,
    mode: PermissionMode,
    use_worktree: bool,
    branch_input: Entity<InputState>,
    /// 首条消息（orca 新建会话面板里嵌的 launch prompt 输入框：1 行起、最多 6 行），可留空。
    prompt_input: Entity<TextareaState>,
    error: Option<String>,
    busy: bool,
}

impl NewAgentSessionForm {
    /// 换 agent 时，新 agent 没有的权限档（如 agy 没有完全访问）回落到「请求审批」。
    fn set_driver(&mut self, driver: AgentDriverKind) {
        self.driver = driver;
        if self.mode != PermissionMode::Plan
            && !PermissionMode::modes_for(driver).contains(&self.mode)
        {
            self.mode = PermissionMode::Manual;
        }
    }
}

impl Render for NewAgentSessionForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .text_size(ui::font_px(12.5))
            // 目标项目提示
            .child(
                div()
                    .text_size(ui::font_px(11.5))
                    .text_color(ui::text_muted())
                    .child(format!(
                        "{}: {}",
                        t("agentSession", "targetProject"),
                        self.project_name
                    )),
            )
            // 选择 AI 引擎
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_color(ui::text_secondary())
                            .child(t("agentSession", "selectDriver")),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(8.0))
                            .child(driver_pill(
                                "drv-claude",
                                AiVendor::Claude,
                                "Claude Code",
                                self.driver == AgentDriverKind::ClaudeStream,
                                cx.listener(|this, _, _window, cx| {
                                    this.set_driver(AgentDriverKind::ClaudeStream);
                                    cx.notify();
                                }),
                            ))
                            .child(driver_pill(
                                "drv-codex",
                                AiVendor::OpenAi,
                                "Codex",
                                self.driver == AgentDriverKind::CodexAppServer,
                                cx.listener(|this, _, _window, cx| {
                                    this.set_driver(AgentDriverKind::CodexAppServer);
                                    cx.notify();
                                }),
                            ))
                            .child(driver_pill(
                                "drv-agy",
                                AiVendor::Agy,
                                "Antigravity (agy)",
                                self.driver == AgentDriverKind::AgyAcp,
                                cx.listener(|this, _, _window, cx| {
                                    this.set_driver(AgentDriverKind::AgyAcp);
                                    cx.notify();
                                }),
                            )),
                    ),
            )
            // 选择权限模式
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_color(ui::text_secondary())
                            .child(t("agentSession", "permissionMode")),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(6.0))
                            // 权限档按 agent 区分（orca 每家可选的档不同）；Plan 独立于权限，另列一项
                            .children(
                                PermissionMode::modes_for(self.driver)
                                    .iter()
                                    .chain(std::iter::once(&PermissionMode::Plan))
                                    .map(|&mode| {
                                choice_pill(
                                    SharedString::from(format!("pm-{mode:?}")),
                                    permission_mode_label(mode),
                                    self.mode == mode,
                                    cx.listener(move |this, _, _window, cx| {
                                        this.mode = mode;
                                        cx.notify();
                                    }),
                                )
                                    }),
                            ),
                    ),
            )
            // 可选独立 Git Worktree 隔离
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .id("agent-wt-toggle")
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .cursor_pointer()
                            .text_color(ui::text_primary())
                            .child(if self.use_worktree { "☑" } else { "☐" })
                            .child(t("agentSession", "useWorktree"))
                            .on_click(cx.listener(|this, _, _window, cx| {
                                this.use_worktree = !this.use_worktree;
                                this.error = None;
                                cx.notify();
                            })),
                    )
                    .when(self.use_worktree, |el| {
                        el.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .text_size(ui::font_px(11.0))
                                        .text_color(ui::text_muted())
                                        .child(t("agentSession", "worktreeBranchHint")),
                                )
                                .child(Input::new(&self.branch_input)),
                        )
                    }),
            )
            // 首条消息（可选）：创建后立即作为第一条消息发出
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_color(ui::text_secondary())
                            .child(t("agentSession", "newSessionFirstMessage")),
                    )
                    .child(
                        div()
                            .px(px(8.0))
                            .py(px(4.0))
                            .rounded(px(8.0))
                            .border_1()
                            .border_color(ui::border_subtle())
                            .bg(ui::bg_surface())
                            .child(Textarea::new(&self.prompt_input).appearance(false)),
                    ),
            )
            .when_some(self.error.as_ref(), |el, err| {
                el.child(
                    div()
                        .text_size(ui::font_px(11.5))
                        .text_color(ui::color_error())
                        .child(err.clone()),
                )
            })
    }
}

fn driver_pill(
    id: impl Into<SharedString>,
    vendor: AiVendor,
    label: &'static str,
    selected: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id.into())
        .px(px(10.0))
        .py(px(6.0))
        .rounded(px(7.0))
        .bg(if selected {
            ui::accent_subtle()
        } else {
            ui::bg_surface()
        })
        .border_1()
        .border_color(if selected {
            ui::accent()
        } else {
            ui::border_subtle()
        })
        .flex()
        .items_center()
        .gap(px(6.0))
        .text_size(ui::font_px(12.0))
        .text_color(if selected {
            ui::accent()
        } else {
            ui::text_secondary()
        })
        .cursor_pointer()
        .hover(|s| s.border_color(ui::accent()))
        .child(BrandIcon::new(Some(vendor)).size(px(14.0)).color(if selected {
            ui::accent()
        } else {
            ui::text_primary()
        }))
        .child(label)
        .on_click(on_click)
}

fn choice_pill(
    id: impl Into<SharedString>,
    label: &str,
    active: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id.into())
        .px(px(10.0))
        .py(px(5.0))
        .rounded(px(5.0))
        .border_1()
        .cursor_pointer()
        .when(active, |el| {
            el.bg(ui::accent_subtle())
                .border_color(ui::accent())
                .text_color(ui::accent())
        })
        .when(!active, |el| {
            el.bg(ui::bg_surface())
                .border_color(ui::border_subtle())
                .text_color(ui::text_secondary())
                .hover(|s| s.border_color(ui::border_strong()))
        })
        .text_size(ui::font_px(12.0))
        .child(label.to_string())
        .on_click(on_click)
}

/// 打开「新建 GUI AI 会话」弹窗；对不支持的 SSH 远程项目弹提示不打开。
pub fn open_new_session_dialog(
    project_id: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    open_new_session_dialog_at(project_id, None, false, window, cx);
}

/// 打开「新建 GUI AI 会话」弹窗，可指定锚点 pane（落在指定分屏叶子的 tab 栏）或新建项目级面板。
pub fn open_new_session_dialog_at(
    project_id: Option<String>,
    anchor_pane_id: Option<String>,
    new_panel: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let store = AppStore::global(cx);
    let project = {
        let s = store.read(cx);
        let pid = project_id.or_else(|| s.active_project_id.clone());
        pid.and_then(|id| s.project(&id).cloned())
    };
    let Some(project) = project else {
        return;
    };

    if store.read(cx).is_remote_project(&project.id) {
        toast::push_message(
            ToastKind::Info,
            project.id.clone(),
            project.name.clone(),
            t("agentSession", "remoteNotSupportedYet").to_string(),
            cx,
        );
        return;
    }

    let project_id = project.id.clone();
    let project_name = project.name.clone();
    let project_path = PathBuf::from(&project.path);

    let default_branch = format!(
        "agent/{}",
        chrono::Local::now().format("%m%d-%H%M")
    );
    let branch_input = cx.new(|cx| {
        let mut st = InputState::new(window, cx);
        st.set_value(default_branch, window, cx);
        st
    });

    let prompt_input = cx.new(|cx| {
        TextareaState::new(window, cx)
            .auto_grow(1, 6)
            .placeholder(t("agentSession", "composerPlaceholder"))
    });
    let form = cx.new(|_| NewAgentSessionForm {
        project_id,
        project_name,
        project_path,
        driver: AgentDriverKind::ClaudeStream,
        mode: PermissionMode::Manual,
        use_worktree: false,
        branch_input,
        prompt_input,
        error: None,
        busy: false,
    });

    let form_ok = form.clone();
    open_guarded(
        DIALOG_KIND,
        window,
        cx,
        move |dialog, _window, _cx| {
            let form_render = form.clone();
            let form_confirm = form_ok.clone();
            let anchor_ok = anchor_pane_id.clone();
            dialog
                .w(px(DIALOG_W + 40.0))
                .title(dialog_title(DIALOG_KIND, t("agentSession", "newSessionTitle")))
                .child(form_render)
                .footer(confirm_footer(
                    t("agentSession", "createButton"),
                    Some(t("prompt", "cancel")),
                ))
                .on_ok(move |_, window, cx| {
                    let (pid, pname, ppath, driver, mode, use_wt, branch_raw, busy, first) = {
                        let f = form_confirm.read(cx);
                        let first = f.prompt_input.read(cx).value().trim().to_string();
                        (
                            f.project_id.clone(),
                            f.project_name.clone(),
                            f.project_path.clone(),
                            f.driver,
                            f.mode,
                            f.use_worktree,
                            f.branch_input.read(cx).value().trim().to_string(),
                            f.busy,
                            (!first.is_empty()).then_some(first),
                        )
                    };
                    if busy {
                        return false;
                    }

                    if !use_wt {
                        launch_gui_session(
                            pid,
                            driver,
                            ppath,
                            None,
                            mode,
                            first,
                            anchor_ok.clone(),
                            new_panel,
                            window,
                            cx,
                        );
                        return true;
                    }

                    if branch_raw.is_empty() {
                        form_confirm.update(cx, |f, cx| {
                            f.error = Some(t("agentSession", "branchRequired").to_string());
                            cx.notify();
                        });
                        return false;
                    }

                    form_confirm.update(cx, |f, cx| {
                        f.busy = true;
                        f.error = None;
                        cx.notify();
                    });

                    let dir_slug = sanitize_branch_for_dir(&branch_raw);
                    let parent = ppath.parent().unwrap_or(&ppath);
                    let base_name = ppath
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("repo");
                    let wt_path = parent.join(format!("{base_name}-{dir_slug}"));
                    let wt_path_str = wt_path.to_string_lossy().into_owned();
                    let branch_for_bg = branch_raw.clone();

                    let bg = cx.background_executor().spawn(async move {
                        mt_project::git::add_worktree(
                            &ppath,
                            &wt_path_str,
                            &branch_for_bg,
                            true,
                            None,
                        )
                    });
                    let anchor_bg = anchor_ok.clone();
                    window
                        .spawn(cx, async move |cx| {
                            let res = bg.await;
                            let _ = cx.update(|window, cx| match res {
                                Ok(_) => {
                                    launch_gui_session(
                                        pid,
                                        driver,
                                        wt_path,
                                        Some(branch_raw),
                                        mode,
                                        first,
                                        anchor_bg,
                                        new_panel,
                                        window,
                                        cx,
                                    );
                                }
                                Err(err) => {
                                    toast::push_message(
                                        ToastKind::Error,
                                        pid,
                                        pname,
                                        tr!(
                                            "agentSession",
                                            "worktreeCreateFailed",
                                            err = format!("{err:#}")
                                        ),
                                        cx,
                                    );
                                }
                            });
                        })
                        .detach();
                    true
                })
        },
    );
}

#[allow(clippy::too_many_arguments)]
fn launch_gui_session(
    project_id: String,
    driver: AgentDriverKind,
    cwd: PathBuf,
    worktree_branch: Option<String>,
    permission_mode: PermissionMode,
    first_message: Option<String>,
    anchor_pane_id: Option<String>,
    new_panel: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let store = AppStore::global(cx);
    let mgr = store.read(cx).agent_manager();
    let created = mgr.create_session(CreateSessionRequest {
        project_id: project_id.clone(),
        driver,
        cwd,
        worktree_branch,
        model: None,
        effort: None,
        permission_mode,
        warm_connect: true,
        ephemeral: false,
    });
    let session_id = created.id.clone();
    store.update(cx, |store, cx| {
        if new_panel {
            store.open_agent_panel(&project_id, created.id, window, cx);
        } else {
            store.open_agent_pane(&project_id, created.id, anchor_pane_id, window, cx);
        }
    });
    crate::workbench_area::activate_terminal_page(window, cx);
    // 首条消息：页签开好后立刻发出（还没连上时管理器先排队、连上后发）
    if let Some(text) = first_message {
        mgr.send_submission(
            &session_id,
            ComposerSubmission {
                text,
                ..ComposerSubmission::default()
            },
        );
    }
}
