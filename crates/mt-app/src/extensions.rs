//! 按需扩展的 GPUI 壳层接线。
//!
//! 下载状态机、并发去重、冷却与流式校验引擎已下沉至 [`mt_service::extensions`]；
//! 这里原样再导出并只保留面向设置页与 Toast 的 UI 事件泵 [`ExtensionsHub`]。

use futures::StreamExt as _;
use gpui::{App, AppContext as _, Entity, Global};
use mt_extensions::{ComponentId, ComponentKind};

pub use mt_service::extensions::{
    ComponentRow, DEFAULT_DOWNLOAD_TEMPLATE, JobState, Origin, ServiceEvent, cached_available,
    component_name, describe, describe_extension_error, ensure, extensions, format_size,
    import_offline, is_valid_template, manifest_state, platform_label, refresh_statuses, remove,
    resolve_url, rows, set_download_template, task_vanished,
};

use crate::i18n::{t, tr};
use crate::settings::SettingsPage;
use crate::store::AppStore;

/// 扩展的用途说明。四个平台的 Git helper 在设置页合成一张卡片，说明不随平台变。
pub fn component_description(id: ComponentId) -> String {
    match id.kind() {
        ComponentKind::GitHelper => t("settings", "extensions.gitHelperDesc").to_string(),
        ComponentKind::SshTools => t("settings", "extensions.sshToolsDesc").to_string(),
        // 整包里的语言逐个列出来：不然从 C# 提示条装完，用户会以为只装了 C#
        ComponentKind::SyntaxPack => tr!(
            "settings",
            "extensions.syntaxPackDesc",
            count = crate::syntax_pack::language_count(),
            languages = crate::syntax_pack::language_list()
        ),
    }
}

/// 设置页观察的那个实体：后台状态一变就 `notify` 它；某个扩展刚装好（下载或离线导入，不论
/// 谁发起）时另发一条 [`ExtensionInstalled`]，要跟着重试的视图订阅它（Git 面板）。
pub struct ExtensionsHub;

/// 一个扩展刚装好。
#[derive(Clone, Copy, Debug)]
pub struct ExtensionInstalled(pub ComponentId);

impl ExtensionInstalled {
    /// 装好的是不是远程 Git helper（任一服务器平台）。
    pub fn is_git_helper(self) -> bool {
        self.0.kind() == ComponentKind::GitHelper
    }
}

impl gpui::EventEmitter<ExtensionInstalled> for ExtensionsHub {}

struct GlobalHub(Entity<ExtensionsHub>);
impl Global for GlobalHub {}

pub fn hub(cx: &App) -> Option<Entity<ExtensionsHub>> {
    cx.try_global::<GlobalHub>().map(|global| global.0.clone())
}

/// 启动接线：同步下载源、起事件泵、注入 mt-remote 的 helper 补齐器、后台跑一次 GC。
/// `AppStore` 装好之后调（要读配置里的下载源）。
pub fn init(cx: &mut App) {
    let template = AppStore::global(cx)
        .read(cx)
        .config()
        .extensions_download_url
        .clone();
    set_download_template(template);

    let hub = cx.new(|_| ExtensionsHub);
    cx.set_global(GlobalHub(hub.clone()));
    let mut receiver = mt_service::extensions::subscribe_events();
    cx.spawn(async move |cx| {
        while let Some(first) = receiver.next().await {
            let mut batch = vec![first];
            while let Ok(more) = receiver.try_recv() {
                batch.push(more);
            }
            cx.update(|cx| dispatch(batch, &hub, cx));
        }
    })
    .detach();

    // 托管 Git 部署缺 helper 时在 Git 执行器线程上调它（部署 deadline 之外）：
    // 阻塞到该平台的扩展装好或确定装不上。
    mt_service::extensions::install_helper_provisioner();

    // 清单读一次（OnceLock）+ 清理不属于当前清单的旧版本 + 状态缓存。stat / 删目录都是 IO，丢后台
    cx.background_executor()
        .spawn(async { mt_service::extensions::run_startup_gc() })
        .detach();
}

/// toast 的去重键：每个扩展一条，进度原地更新。
fn toast_key(id: ComponentId) -> String {
    format!("__extension__:{id}")
}

fn dispatch(batch: Vec<ServiceEvent>, hub: &Entity<ExtensionsHub>, cx: &mut App) {
    let mut changed = false;
    // 同一批里同一扩展的进度只推最后那条
    let mut progress: Vec<(ComponentId, u8)> = Vec::new();
    for event in batch {
        match event {
            ServiceEvent::Changed => changed = true,
            ServiceEvent::Installed(id) => {
                let installed = ExtensionInstalled(id);
                if id == ComponentId::SshTools {
                    // SSH 工具装好了：把现存 SKILL.md 改指到这份 CLI（启动校正那时它还不在、
                    // 跳过了；「关联 SSH」在 CLI 缺失时只存了范围的那种也靠这一次补上）
                    let store = AppStore::global(cx);
                    store.read(cx).reconcile_ssh_skills_in_background(cx);
                } else if installed.is_git_helper() {
                    // 远程项目缺 helper 时文件树的 git 标记取不到（失败按空表落），装好了当场
                    // 重取一遍；Git 面板自己订阅下面这条事件，停在失败上的会重新发现仓库
                    crate::git::watch::request_refresh(crate::git::watch::Subscriber::FileTree);
                }
                hub.update(cx, |_, cx| cx.emit(installed));
            }
            ServiceEvent::AutoProgress(id, percent) => {
                progress.retain(|(other, _)| *other != id);
                progress.push((id, percent));
            }
            ServiceEvent::AutoFinished(id, result) => {
                progress.retain(|(other, _)| *other != id);
                let name = component_name(id);
                match result {
                    Ok(()) => crate::toast::push_keyed(
                        &toast_key(id),
                        crate::notify::ToastKind::Info,
                        t("settings", "extensions.toastReadyTitle").to_string(),
                        tr!("settings", "extensions.toastReady", name = name),
                        SettingsPage::Extensions,
                        cx,
                    ),
                    Err(error) => crate::toast::push_keyed(
                        &toast_key(id),
                        crate::notify::ToastKind::Error,
                        t("settings", "extensions.toastFailedTitle").to_string(),
                        tr!(
                            "settings",
                            "extensions.toastFailed",
                            name = name,
                            reason = describe(&error)
                        ),
                        SettingsPage::Extensions,
                        cx,
                    ),
                }
            }
        }
    }
    for (id, percent) in progress {
        crate::toast::push_keyed(
            &toast_key(id),
            crate::notify::ToastKind::Info,
            t("settings", "extensions.toastDownloadingTitle").to_string(),
            tr!(
                "settings",
                "extensions.toastDownloading",
                name = component_name(id),
                percent = percent
            ),
            SettingsPage::Extensions,
            cx,
        );
    }
    if changed {
        hub.update(cx, |_, cx| cx.notify());
        // 语法包刚下载 / 导入好：不必重启，当场加载（按需扩展阶段 C）
        crate::syntax_pack::on_extensions_changed(cx);
    }
}
