//! GUI Agent Session 直开入口（点击驱动胶囊或按快捷键直接新开页签，不再经新建弹窗）。
//!
//! 新会话沿用这家驱动最后一次的模型 / 推理强度 / 权限档（用户在任一同驱动会话里最后切到的那套，
//! 见 `AgentSessionManager::new_session_defaults`）；没切过时模型与强度交给 CLI 默认、权限档取
//! [`mt_app_core::agent_session::DEFAULT_NEW_SESSION_PERMISSION_MODE`]（「代我审批」）。
//! 工作目录直接取项目根，进页签后底部工具栏随时可切权限 / 模型 / 推理强度 / Plan。

use std::path::PathBuf;

use gpui::{App, Window};
use mt_app_core::agent_session::AgentDriverKind;
use mt_service::agent_session::CreateSessionRequest;
use mt_ui::icons::AiVendor;

use crate::i18n::t;
use crate::notify::ToastKind;
use crate::store::AppStore;
use crate::toast;

/// GUI 驱动对应的品牌图标枚举。
pub fn driver_vendor(driver: AgentDriverKind) -> AiVendor {
    match driver {
        AgentDriverKind::ClaudeStream => AiVendor::Claude,
        AgentDriverKind::CodexAppServer => AiVendor::OpenAi,
        AgentDriverKind::AgyAcp => AiVendor::Agy,
        AgentDriverKind::PiRpc => AiVendor::Pi,
    }
}

/// 按指定驱动直接新开一个 GUI Agent 会话页签或面板。
///
/// 远程 SSH 项目暂不支持，弹提示返回 `false`。
pub fn open_gui_session(
    project_id: Option<String>,
    driver: AgentDriverKind,
    anchor_pane_id: Option<String>,
    new_panel: bool,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    open_gui_session_with(
        project_id,
        driver,
        anchor_pane_id,
        new_panel,
        true,
        window,
        cx,
    )
}

/// [`open_gui_session`] 的本体。`warm_connect = false` 只给单测用：热连会真去拉起本机的
/// CLI 进程（装了 codex 的开发机上就是一个真的 `codex app-server`）。
fn open_gui_session_with(
    project_id: Option<String>,
    driver: AgentDriverKind,
    anchor_pane_id: Option<String>,
    new_panel: bool,
    warm_connect: bool,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let store = AppStore::global(cx);
    let project = {
        let s = store.read(cx);
        let pid = project_id.or_else(|| s.active_project_id.clone());
        pid.and_then(|id| s.project(&id).cloned())
    };
    let Some(project) = project else {
        return false;
    };

    if store.read(cx).is_remote_project(&project.id) {
        toast::push_message(
            ToastKind::Info,
            project.id.clone(),
            project.name.clone(),
            t("agentSession", "remoteNotSupportedYet").to_string(),
            cx,
        );
        return false;
    }

    let project_id = project.id.clone();
    let cwd = PathBuf::from(&project.path);
    let mgr = store.read(cx).agent_manager();
    let defaults = mgr.new_session_defaults(driver);
    let created = mgr.create_session(CreateSessionRequest {
        project_id: project_id.clone(),
        driver,
        cwd,
        worktree_branch: None,
        model: defaults.model,
        effort: defaults.effort,
        permission_mode: defaults.permission_mode,
        warm_connect,
        ephemeral: false,
    });
    store.update(cx, |store, cx| {
        store.note_gui_driver_used(driver);
        if new_panel {
            store.open_agent_panel(&project_id, created.id, window, cx);
        } else {
            store.open_agent_pane(&project_id, created.id, anchor_pane_id, window, cx);
        }
    });
    crate::workbench_area::activate_terminal_page(window, cx);
    true
}

/// 用当前首选的可用 GUI 驱动直接新开会话（供 `Ctrl+Shift+N` 快捷键使用）。
///
/// 优先沿用最近打开过的可用驱动，否则取本机探测到的第一个可用驱动；
/// 远程项目或本机未检测到任何可用 CLI 时弹提示。
pub fn open_default_gui_session(
    project_id: Option<String>,
    anchor_pane_id: Option<String>,
    new_panel: bool,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let store = AppStore::global(cx);
    let (project, is_remote, driver) = {
        let s = store.read(cx);
        let pid = project_id.or_else(|| s.active_project_id.clone());
        let project = pid.and_then(|id| s.project(&id).cloned());
        let is_remote = project.as_ref().is_some_and(|p| s.is_remote_project(&p.id));
        let driver = (!is_remote).then(|| s.preferred_gui_driver()).flatten();
        if !is_remote {
            s.refresh_available_gui_drivers();
        }
        (project, is_remote, driver)
    };
    let Some(project) = project else {
        return false;
    };
    if is_remote {
        toast::push_message(
            ToastKind::Info,
            project.id.clone(),
            project.name.clone(),
            t("agentSession", "remoteNotSupportedYet").to_string(),
            cx,
        );
        return false;
    }
    let Some(driver) = driver else {
        toast::push_message(
            ToastKind::Info,
            project.id.clone(),
            project.name.clone(),
            t("agentSession", "noAvailableGuiDriver").to_string(),
            cx,
        );
        return false;
    };
    open_gui_session(
        Some(project.id),
        driver,
        anchor_pane_id,
        new_panel,
        window,
        cx,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_app_core::agent_session::{
        DEFAULT_NEW_SESSION_PERMISSION_MODE, PermissionMode, default_permission_mode,
    };

    #[test]
    fn new_gui_session_defaults_to_auto_approval_and_is_supported_by_all_drivers() {
        assert_eq!(DEFAULT_NEW_SESSION_PERMISSION_MODE, PermissionMode::Auto);
        for driver in AgentDriverKind::ALL {
            // pi 没有权限选择器（只有完全访问一档），其余驱动都支持默认档 Auto
            let expected = if driver.has_permission_picker() {
                DEFAULT_NEW_SESSION_PERMISSION_MODE
            } else {
                PermissionMode::FullAccess
            };
            assert_eq!(default_permission_mode(driver), expected, "{driver:?}");
            assert!(
                PermissionMode::modes_for(driver).contains(&default_permission_mode(driver)),
                "{driver:?} 必须支持自己的默认权限档"
            );
        }
    }

    #[gpui::test]
    fn open_gui_session_defaults_to_auto_and_inherits_last_driver_and_preset(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{AppContext as _, Context, IntoElement, Render, div};
        use mt_config::{AppConfig, ProjectConfig};

        struct EmptyView;
        impl Render for EmptyView {
            fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                div()
            }
        }

        // 会话管理器的后台活（技能扫描等）在 tokio 线程上完成后经事件泵唤醒前台任务；
        // 不放开，TestScheduler 会判「不确定」，测试结束后才到的唤醒还会让整个单测进程 abort
        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);
        cx.update(crate::toast::init);

        let mut cfg = AppConfig::default();
        cfg.projects.push(ProjectConfig::new(
            "local-1",
            "demo",
            std::env::temp_dir().to_string_lossy().into_owned(),
        ));
        let mut remote = ProjectConfig::new("remote-1", "remote", "/srv/app");
        remote.ssh_connection_id = Some("ssh-1".into());
        cfg.projects.push(remote);
        let store = cx.new(|cx| AppStore::git_test_store(cfg, cx));
        store.update(cx, |s, _| {
            s.agent_manager().set_available_drivers(vec![
                AgentDriverKind::ClaudeStream,
                AgentDriverKind::CodexAppServer,
            ]);
        });
        cx.update(|cx| AppStore::set_global(store.clone(), cx));
        let (_view, vcx) = cx.add_window_view(|_, _| EmptyView);

        // 本地项目直开 Codex：默认代我审批、无 worktree、并记住最近使用的驱动。
        // 不热连（见 open_gui_session_with），免得单测真去拉起本机的 codex
        let opened = vcx.update(|window, cx| {
            open_gui_session_with(
                Some("local-1".into()),
                AgentDriverKind::CodexAppServer,
                None,
                false,
                false,
                window,
                cx,
            )
        });
        assert!(opened);

        let (snaps, preferred) = vcx.update(|_, cx| {
            let s = store.read(cx);
            (s.agent_manager().all_snapshots(), s.preferred_gui_driver())
        });
        assert_eq!(snaps.len(), 1);
        assert_eq!(snaps[0].driver, AgentDriverKind::CodexAppServer);
        assert_eq!(snaps[0].permission_mode, PermissionMode::Auto);
        assert_eq!(snaps[0].worktree_branch, None);
        assert_eq!(preferred, Some(AgentDriverKind::CodexAppServer));

        // 在这个会话里切了模型 / 强度 / 权限档：再开 Codex 沿用这一套，开 Claude 不受影响
        let first = snaps[0].id.clone();
        vcx.update(|_, cx| {
            let mgr = store.read(cx).agent_manager();
            mgr.set_model(&first, "gpt-5.5".into());
            mgr.set_effort(&first, "xhigh".into());
            mgr.set_plan_base_mode(&first, PermissionMode::FullAccess);
        });
        for driver in [
            AgentDriverKind::CodexAppServer,
            AgentDriverKind::ClaudeStream,
        ] {
            let opened = vcx.update(|window, cx| {
                open_gui_session_with(
                    Some("local-1".into()),
                    driver,
                    None,
                    false,
                    false,
                    window,
                    cx,
                )
            });
            assert!(opened);
        }
        let snaps = vcx.update(|_, cx| store.read(cx).agent_manager().all_snapshots());
        assert_eq!(snaps.len(), 3);
        assert_eq!(snaps[1].driver, AgentDriverKind::CodexAppServer);
        assert_eq!(snaps[1].model.as_deref(), Some("gpt-5.5"));
        assert_eq!(snaps[1].reasoning_effort.as_deref(), Some("xhigh"));
        assert_eq!(snaps[1].permission_mode, PermissionMode::FullAccess);
        assert_eq!(snaps[2].driver, AgentDriverKind::ClaudeStream);
        assert_eq!(snaps[2].model, None);
        assert_eq!(snaps[2].reasoning_effort, None);
        assert_eq!(snaps[2].permission_mode, PermissionMode::Auto);

        // 远程 SSH 项目被拒且不创建会话
        let opened_remote = vcx.update(|window, cx| {
            open_gui_session(
                Some("remote-1".into()),
                AgentDriverKind::ClaudeStream,
                None,
                false,
                window,
                cx,
            )
        });
        assert!(!opened_remote);
        assert_eq!(
            vcx.update(|_, cx| store.read(cx).agent_manager().all_snapshots().len()),
            3
        );
    }
}
