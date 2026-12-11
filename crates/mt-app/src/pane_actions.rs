//! 关终端 / 关整组的**唯一入口**(带 AI 感知确认框),外加「分支会话到新分屏」。
//!
//! 对应 `src/utils/paneActions.ts` 的 `closePane` / `closeLeaf` / `forkPaneSession`。
//!
//! # 为什么必须收成一个入口
//!
//! 关一个终端有四条路:tab 上的 ×、tab 右键菜单的「关闭此终端」、
//! 分屏控制条的 ×、Ctrl+Shift+W。原版四条都过同一对函数,所以确认框的口径
//! 天然一致;GPUI 侧此前是各调各的 `AppStore::close_*`(**完全不确认**),
//! 正在跑的 AI 会话点一下就没了。
//!
//! # 盘点口径
//!
//! 「活着的 AI 会话」= pane 状态是 `ai-working` 或 `ai-idle`
//! (逐字照抄原版 `p.status === 'ai-working' || p.status === 'ai-idle'`)。
//! 注意**不看** `ai_session` 身份:退出后的 pane 仍留着会话身份备查(供续接),
//! 那不算「关掉会终止的东西」;反过来输入检测认出、还没拿到 hook 身份的 AI
//! 照样是 ai-working,必须算进去。
//!
//! 单个 tab 的文案里带 pane 名(`closeTabAiMessage`),整组的文案里带**个数**
//! (`closeGroupAiMessage`)—— 与原版一字不差;个数之外**再列一串名字**放在
//! 灰色补充行里(原版没有这一段,但「哪几个终端会被杀」是关整组时最想知道的)。
//!
//! # 确认偏好(issue #90)
//!
//! 用户可以选择关终端不再确认(确认框的「不再询问」/ 设置页开关,都写
//! `AppConfig::confirm_terminal_close`)。偏好只决定**弹不弹框**:判据与关闭动作都
//! 收在 [`close_after_prompt`] 一处,弹框与不弹框跑的是同一个关闭闭包,
//! 回收 PTY / 撤出 AI 轮询 / 布局落盘全在 `AppStore::close_*` 里,一步不少。
//! 上面的盘点口径([`is_ai_alive`])不受偏好影响,它还有别的消费方。
//!
//! 例外是 **AI 手上有事**([`is_ai_busy`]:正在工作或亮黄灯等你处理):这时关闭会打断
//! 它手上的事,偏好关着也要问一次,判据见 [`close_needs_prompt`]。这个框不出「不再询问」
//! —— 它本来就关不掉。
//!
//! 反方向的例外是 **PTY 已经死了**([`is_dead`]:退出 / 起不来):关掉它不会终止任何东西,
//! 偏好开着也直接关。关整组时组内**全部**已死才算 —— 混着一个活的就照常问。免确认之后
//! 连点闸要跟着管这一下,见 [`swallows_close_click`]。
//!
//! 关整组 / 关面板在入口处问一次、之后一次关完,不存在「问了一半」:
//! `AppStore::close_*` 这一层本来就不弹框。
//!
//! 关窗([`crate::title_bar::allow_close`])、移除项目、删 worktree 各有各的确认框,
//! **不归这个偏好管**:它们一次毁掉的东西更多,语义也不同。
//!
//! # 已关闭栈
//!
//! 这里的每个关闭动作在真正关之前都把要关的 pane 记进项目的已关闭栈
//! (`AppStore::remember_closed_panes`,「重新打开已关闭的终端」的数据源,见
//! `store::reopen`)。记在 `do_close` 里而不是入口处:确认框被取消就不该入栈,
//! 而且要按确认那一刻的最新布局记(组里这期间可能又多了 tab)。别处顺手关掉的终端
//! (删 worktree、移除项目)不经这里,也就不入栈。
//!
//! # 关掉之后的键盘焦点
//!
//! 关掉的正是拿着键盘焦点的终端时,同一个入口把焦点交给接手的终端
//! ([`hand_focus_after_close`];接手者由 `AppStore::close_pane` 定)。其余落空的情形 ——
//! 点 × / 中键时焦点在页签上、确认框把焦点还给已经关掉的终端、项目里一个终端都不剩 ——
//! 由 Workspace 的「焦点落空」兜底接住(`TerminalArea::restore_lost_focus`)。

use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Context, Entity, InteractiveElement, IntoElement, ParentElement, Pixels,
    Point, SharedString, StatefulInteractiveElement, Styled, Window, div, px,
};
use mt_app_core::agent_session::AgentDriverKind;
use mt_config::{AiLauncher, AppConfig, ShellConfig};
use mt_ui::icons::{AiVendor, BrandIcon, ShellIcon, ShellKind, VectorIcon};
use mt_ui::tooltip::TooltipExt as _;

use crate::i18n::{t, tr};
use crate::menu::{self, MenuEntry, MenuItem, MenuOptions};
use crate::prompt::Confirm;
use crate::session_branch::{BranchMenuSegment, branch_menu_segment};
use crate::store::{AppStore, resolve_fork_cwd};
use crate::tree::{PaneState, PaneStatus, SplitDirection, SplitNode, StatusLight};
use crate::ui;

/// 这个状态算「AI 会话还活着」吗。
pub fn is_ai_alive(status: PaneStatus) -> bool {
    matches!(status, PaneStatus::AiWorking | PaneStatus::AiIdle)
}

/// 这个 pane 的 AI 手上有事吗:正在工作,或亮黄灯等你处理(授权 / 表单 / 回合因 API
/// 错误结束)。跟状态灯走:Claude 等授权是 ai-idle + attention,只看 `PaneStatus` 会漏。
fn is_ai_busy(pane: &PaneState) -> bool {
    matches!(
        pane.light(),
        StatusLight::AiWorking | StatusLight::Attention
    )
}

/// 这个 pane 的 PTY 已经死了吗(退出 / 起不来,`status == error`)。error 是这条 PTY 的终态,
/// 只有重连换一条新的才离开,所以关掉它不会终止任何进程 —— 免确认的判据。
///
/// 看 `status` 而不是显示层:干净退出(灰灯)与异常退出(红灯)同样是死的。
fn is_dead(pane: &PaneState) -> bool {
    pane.status == PaneStatus::Error
}

/// 一组 pane 是不是**全部**已死。空组不算(没有东西可关,也就谈不上免确认)。
fn all_dead(panes: &[PaneState]) -> bool {
    !panes.is_empty() && panes.iter().all(is_dead)
}

/// 关这个 tab 会不会因为 PTY 已死而免确认 —— 连点闸据此决定要不要管这一下
/// (见 [`swallows_close_click`])。pane 不在了按「否」算。
pub fn pane_is_dead(store: &AppStore, project_id: &str, pane_id: &str) -> bool {
    store
        .project_state(project_id)
        .and_then(|s| s.pane(pane_id))
        .is_some_and(is_dead)
}

/// [`pane_is_dead`] 的整组版:叶子里全部 pane 都已死。
pub fn leaf_is_dead(store: &AppStore, project_id: &str, leaf_id: &str) -> bool {
    all_dead(&leaf_panes(store, project_id, leaf_id))
}

/// [`leaf_is_dead`] 的「手上只有 pane id」版(Ctrl+Shift+W 关的是焦点 pane 所在的整组)。
pub fn leaf_of_pane_is_dead(store: &AppStore, project_id: &str, pane_id: &str) -> bool {
    store
        .project_state(project_id)
        .and_then(|s| s.leaf_of_pane(pane_id))
        .is_some_and(|node| leaf_is_dead(store, project_id, node.id()))
}

// === 新建终端 / AI 会话菜单（方案 A：横向胶囊分组）===

/// `+` 胶囊分组菜单的宽度约束：兼顾「3 枚 GUI 胶囊单行排开」与窄分屏下不过宽。
const NEW_TERMINAL_MENU_MIN_W: f32 = 240.0;
const NEW_TERMINAL_MENU_MAX_W: f32 = 368.0;
/// 单枚胶囊上限宽：防止超长自定义启动器名撑爆整行。
const NEW_TERMINAL_CHIP_MAX_W: f32 = 168.0;

/// 这个项目能不能在「新建」菜单里出 AI 相关段（GUI 会话与 AI 启动器）。
///
/// 远程项目**一律不出**：
/// - AI 启动器：SSH 项目的 PTY 启动初期可能停在口令或 host key 确认交互上，
///   预写的命令会被当口令消费；
/// - GUI 会话：结构化驱动目前仅支持本地项目。
///
/// WSL 项目**不挡**：本地 PTY 直接起 `wsl.exe`，没有口令交互那一段。
pub fn project_allows_launchers(ssh_connection_id: Option<&str>) -> bool {
    ssh_connection_id.is_none()
}

/// `+` 菜单数据源：可用终端 + 可用 GUI 驱动 + 可用 AI 启动器。
///
/// 收成一处 —— 三处入口（页签栏 `+`、空态页、终端列表面板 `+`）共用同一份口径与远程守卫。
#[derive(Clone, Debug)]
pub struct NewTerminalMenuData {
    pub shells: Vec<ShellConfig>,
    pub gui_drivers: Vec<AgentDriverKind>,
    pub launchers: Vec<AiLauncher>,
    /// 本项目是否支持 AI 段（本地项目为 `true`，SSH 远程项目为 `false`）。
    pub allow_ai: bool,
}

impl NewTerminalMenuData {
    /// 这个菜单该不该弹出来（只有一个可选项时直接新建，免多点一次）。
    pub fn should_show_menu(&self) -> bool {
        should_show_new_terminal_menu(
            self.shells.len(),
            self.gui_drivers.len(),
            self.launchers.len(),
        )
    }
}

/// 取当前项目的 `+` 菜单数据，并在本地项目下顺手触发一次后台 GUI CLI 刷新（不阻塞 UI）。
pub fn new_terminal_menu_data(store: &AppStore, project_id: &str) -> NewTerminalMenuData {
    let shells = store.config().available_shells.clone();
    let allow_ai = store
        .project(project_id)
        .is_some_and(|p| project_allows_launchers(p.ssh_connection_id.as_deref()));
    let (gui_drivers, launchers) = if allow_ai {
        let drivers = store.available_gui_drivers();
        store.refresh_available_gui_drivers();
        (drivers, store.mobile_relay().launchers)
    } else {
        (Vec::new(), Vec::new())
    };
    NewTerminalMenuData {
        shells,
        gui_drivers,
        launchers,
        allow_ai,
    }
}

/// 「新建」菜单该不该弹出来。
///
/// 把可用终端、可用 GUI 驱动与可用启动器一并计入：三者总数 > 1 时弹选择菜单；
/// 仅剩唯一一条路（例如远程项目且只有 1 个 shell）时点一下直接开终端。
pub fn should_show_new_terminal_menu(
    shell_count: usize,
    gui_driver_count: usize,
    launcher_count: usize,
) -> bool {
    shell_count + gui_driver_count + launcher_count > 1
}

/// 菜单分区规划（纯结构，便于单测直接断言分组显隐与顺序）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NewTerminalMenuPlan {
    pub has_shells: bool,
    pub has_gui: bool,
    pub has_launchers: bool,
    /// 本地项目把启动器删光时，仍保留一条「管理启动器…」指路项。
    pub has_standalone_manage_launchers: bool,
}

pub(crate) fn plan_new_terminal_menu(data: &NewTerminalMenuData) -> NewTerminalMenuPlan {
    let has_shells = !data.shells.is_empty();
    let has_gui = data.allow_ai && !data.gui_drivers.is_empty();
    let has_launchers = data.allow_ai && !data.launchers.is_empty();
    let has_standalone_manage_launchers = data.allow_ai && data.launchers.is_empty();
    NewTerminalMenuPlan {
        has_shells,
        has_gui,
        has_launchers,
        has_standalone_manage_launchers,
    }
}

/// `+` 胶囊分组菜单的宽度选项。
pub fn new_terminal_menu_options() -> MenuOptions {
    MenuOptions {
        min_width: Some(px(NEW_TERMINAL_MENU_MIN_W)),
        max_width: Some(px(NEW_TERMINAL_MENU_MAX_W)),
        ..Default::default()
    }
}

fn shell_kind_for_config(shell: &ShellConfig) -> ShellKind {
    let by_name = ShellKind::from_shell_name(&shell.name);
    if by_name != ShellKind::Unknown {
        by_name
    } else {
        ShellKind::from_shell_name(&shell.command)
    }
}

/// 单枚可点胶囊芯片：图标 + 截断标题，点击后先收菜单归还焦点再执行动作。
fn entry_chip(
    id: impl Into<SharedString>,
    icon: AnyElement,
    label: String,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let id: SharedString = id.into();
    let selector = id.to_string();
    div()
        .id(id)
        .debug_selector(move || selector.clone())
        .px(px(8.5))
        .py(px(5.0))
        .rounded(px(6.0))
        .bg(ui::bg_surface())
        .border_1()
        .border_color(ui::border_subtle())
        .flex()
        .items_center()
        .gap(px(5.5))
        .max_w(px(NEW_TERMINAL_CHIP_MAX_W))
        .text_size(ui::font_px(12.0))
        .text_color(ui::text_secondary())
        .cursor_pointer()
        .hover(|s| {
            s.bg(ui::accent_subtle())
                .border_color(ui::accent())
                .text_color(ui::text_primary())
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            menu::close(window, cx);
            on_click(window, cx);
        })
        .child(div().flex_none().flex().items_center().child(icon))
        .child(div().min_w_0().truncate().child(label))
        .into_any_element()
}

/// 一块横向胶囊分组（标题行 + 可选右侧行内操作 + `flex-wrap` 胶囊行）。
fn chip_section(
    selector: &'static str,
    title: &'static str,
    header_action: Option<AnyElement>,
    chips: Vec<AnyElement>,
) -> AnyElement {
    div()
        .debug_selector(move || selector.to_string())
        .flex()
        .flex_col()
        .gap(px(6.0))
        .px(px(12.0))
        .py(px(5.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(ui::font_px(10.5))
                        .text_color(ui::text_muted())
                        .child(title),
                )
                .children(header_action),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .children(chips),
        )
        .into_any_element()
}

/// 「AI 启动器」标题右侧的紧凑「管理…」入口（不单独占一行）。
fn manage_launchers_header_action() -> AnyElement {
    div()
        .id("new-menu-manage-launchers")
        .debug_selector(|| "new-menu-manage-launchers".into())
        .flex_none()
        .flex()
        .items_center()
        .gap(px(3.5))
        .px(px(5.0))
        .py(px(1.5))
        .rounded(px(4.0))
        .text_size(ui::font_px(10.5))
        .text_color(ui::text_muted())
        .cursor_pointer()
        .hover(|s| {
            s.bg(ui::with_alpha(ui::accent(), 0.14))
                .text_color(ui::accent())
        })
        .tip(t("terminalArea", "manageLaunchers"))
        .on_click(|_, window, cx| {
            cx.stop_propagation();
            menu::close(window, cx);
            crate::mobile_panel::open(window, cx);
        })
        .child(VectorIcon::new(crate::activity_bar::SETTINGS, px(11.0)).ink(ui::text_muted()))
        .child(t("terminalArea", "manageShort"))
        .into_any_element()
}

/// 构造 `+` 胶囊分组菜单的条目：可用终端 + 可用 GUI 会话 + 可用 AI 启动器（+ 可选底部重开项）。
///
/// 三处入口（页签栏 `+`、空态页、终端列表面板 `+`）共用这一份；落点差异由三个回调表达。
pub fn new_terminal_menu_entries(
    data: NewTerminalMenuData,
    on_shell: impl Fn(ShellConfig, &mut Window, &mut App) + Clone + 'static,
    on_gui_driver: impl Fn(AgentDriverKind, &mut Window, &mut App) + Clone + 'static,
    on_launcher: impl Fn(AiLauncher, &mut Window, &mut App) + Clone + 'static,
    reopen_item: Option<MenuEntry>,
) -> Vec<MenuEntry> {
    let plan = plan_new_terminal_menu(&data);
    let mut entries: Vec<MenuEntry> = Vec::new();

    if plan.has_shells {
        let shells = data.shells;
        let on_shell = on_shell.clone();
        entries.push(MenuEntry::Custom(Rc::new(move |_window, _cx| {
            let chips = shells
                .iter()
                .enumerate()
                .map(|(idx, shell)| {
                    let shell_click = shell.clone();
                    let on_shell = on_shell.clone();
                    let icon = ShellIcon::new(shell_kind_for_config(shell))
                        .size(px(14.0))
                        .color(ui::text_secondary())
                        .contrast(ui::bg_surface())
                        .into_any_element();
                    entry_chip(
                        format!("new-menu-shell-{idx}"),
                        icon,
                        shell.name.clone(),
                        move |window, cx| on_shell(shell_click.clone(), window, cx),
                    )
                })
                .collect();
            chip_section(
                "new-menu-section-shells",
                t("terminalArea", "terminal"),
                None,
                chips,
            )
        })));
    }

    if plan.has_gui {
        if !entries.is_empty() {
            entries.push(menu::separator());
        }
        let drivers = data.gui_drivers;
        let on_gui_driver = on_gui_driver.clone();
        entries.push(MenuEntry::Custom(Rc::new(move |_window, _cx| {
            let chips = drivers
                .iter()
                .map(|&driver| {
                    let on_gui_driver = on_gui_driver.clone();
                    let icon = BrandIcon::new(Some(crate::agent_session::driver_vendor(driver)))
                        .size(px(14.0))
                        .color(ui::text_primary())
                        .into_any_element();
                    entry_chip(
                        format!("new-menu-gui-{}", driver.key()),
                        icon,
                        driver.label().to_string(),
                        move |window, cx| on_gui_driver(driver, window, cx),
                    )
                })
                .collect();
            chip_section(
                "new-menu-section-gui",
                t("terminalArea", "guiSessions"),
                None,
                chips,
            )
        })));
    }

    if plan.has_launchers {
        if !entries.is_empty() {
            entries.push(menu::separator());
        }
        let launchers = data.launchers;
        let on_launcher = on_launcher.clone();
        entries.push(MenuEntry::Custom(Rc::new(move |_window, _cx| {
            let chips = launchers
                .iter()
                .enumerate()
                .map(|(idx, launcher)| {
                    let launcher_click = launcher.clone();
                    let on_launcher = on_launcher.clone();
                    let vendor = AiVendor::infer(None, Some(&launcher.command));
                    let icon = BrandIcon::new(vendor)
                        .size(px(14.0))
                        .color(ui::text_secondary())
                        .into_any_element();
                    entry_chip(
                        format!("new-menu-launcher-{idx}"),
                        icon,
                        launcher.name.clone(),
                        move |window, cx| on_launcher(launcher_click.clone(), window, cx),
                    )
                })
                .collect();
            chip_section(
                "new-menu-section-launchers",
                t("terminalArea", "aiLaunchers"),
                Some(manage_launchers_header_action()),
                chips,
            )
        })));
    } else if plan.has_standalone_manage_launchers {
        if !entries.is_empty() {
            entries.push(menu::separator());
        }
        entries.push(
            MenuItem::new(t("terminalArea", "manageLaunchers"))
                .icon(|_, _| {
                    VectorIcon::new(crate::activity_bar::SETTINGS, px(13.0))
                        .ink(ui::text_muted())
                        .into_any_element()
                })
                .on_click(crate::mobile_panel::open)
                .into(),
        );
    }

    if let Some(reopen) = reopen_item {
        if !entries.is_empty() {
            entries.push(menu::separator());
        }
        entries.push(reopen);
    }

    entries
}

/// 弹出 `+` 胶囊分组菜单。
#[allow(clippy::too_many_arguments)]
pub fn show_new_terminal_menu(
    position: Point<Pixels>,
    data: NewTerminalMenuData,
    on_shell: impl Fn(ShellConfig, &mut Window, &mut App) + Clone + 'static,
    on_gui_driver: impl Fn(AgentDriverKind, &mut Window, &mut App) + Clone + 'static,
    on_launcher: impl Fn(AiLauncher, &mut Window, &mut App) + Clone + 'static,
    reopen_item: Option<MenuEntry>,
    window: &mut Window,
    cx: &mut App,
) {
    let entries =
        new_terminal_menu_entries(data, on_shell, on_gui_driver, on_launcher, reopen_item);
    menu::show_with(position, entries, new_terminal_menu_options(), window, cx);
}

/// 盘点一组 pane 里活着的 AI 会话,返回它们的显示名(顺序同 tab 顺序)。
///
/// 名字由 `label_of` 给 —— 调用方传 [`AppStore::pane_primary_label`](远程项目的 pane 叫
/// 连接名,与页签一致);这里不直接取 `PaneState::label()`,那条口径不认远程连接名。
pub fn ai_session_labels(
    panes: &[PaneState],
    label_of: impl Fn(&PaneState) -> String,
) -> Vec<String> {
    panes
        .iter()
        .filter(|p| is_ai_alive(p.status))
        .map(label_of)
        .collect()
}

/// 这个 pane 要计入**关窗**确认吗(`App.tsx:57-60` 的 `collectLiveAiPanes`)。
///
/// 比关 tab / 关整组多一条 `ptyId !== undefined`:布局是从 `config.json` 恢复的,
/// 落盘时带着 `ai-idle` 的 pane 在 PTY 起来之前**什么都不会被杀掉**,
/// 拿它去拦关窗纯属噪音。状态判据本身与关 tab 完全相同。
///
/// GUI Agent 会话的对话与回合完整持久化在 `agent_sessions.db` 中、重启自动冷恢复,
/// 空闲或冷态关窗不会损失进度,只有正在执行或等待用户审批/回答时([`is_ai_busy`])才计入。
pub fn counts_for_window_close(pane: &PaneState) -> bool {
    if pane.is_agent() {
        return is_ai_busy(pane);
    }
    pane.pty_id.is_some() && is_ai_alive(pane.status)
}

/// 关窗确认正文里的一行:`· {项目名} / {标签}`;项目名为空时退成 `· {标签}`
/// (`App.tsx:62-63` 一字不差)。标签是 pane 的身份段([`AppStore::pane_primary_label`])。
pub fn window_close_line(project_name: &str, label: &str) -> String {
    if project_name.is_empty() {
        format!("· {label}")
    } else {
        format!("· {project_name} / {label}")
    }
}

/// 关窗前跨**全部项目**盘点活着的 AI 会话,返回正文用的名字列表。
///
/// 与 TS 的一处偏差(与 `collect_ai_projects` 同源):那边遍历 `projectStates`
/// (插入序),Rust 侧那是 `HashMap`、遍历序不定,于是改按**配置里的项目次序**走
/// —— 既确定,又与项目列表的上下顺序一致。
pub fn collect_live_ai_panes(store: &AppStore) -> Vec<String> {
    let mut names = Vec::new();
    for project in store.projects() {
        let Some(state) = store.project_state(&project.id) else {
            continue;
        };
        for pane in state.all_panes() {
            if counts_for_window_close(pane) {
                let label = store.pane_primary_label(&project.id, pane);
                names.push(window_close_line(&project.name, &label));
            }
        }
    }
    names
}

/// 关一个叶子(整组)的确认文案,AI 名单按 [`AppStore::pane_primary_label`] 点名。
fn leaf_close_prompt(store: &AppStore, project_id: &str, leaf_id: &str) -> Option<ClosePrompt> {
    group_close_prompt(&leaf_panes(store, project_id, leaf_id), |p| {
        store.pane_primary_label(project_id, p)
    })
}

/// 取一个叶子里的全部 pane(拷贝一份,免得确认框开着的时候借用还挂在 store 上)。
fn leaf_panes(store: &AppStore, project_id: &str, leaf_id: &str) -> Vec<PaneState> {
    store
        .project_state(project_id)
        .and_then(|s| s.node(leaf_id))
        .map(|node| match node {
            SplitNode::Leaf { panes, .. } => panes.clone(),
            _ => Vec::new(),
        })
        .unwrap_or_default()
}

/// 用户的确认偏好开没开。连点 / 连发闸只看它:偏好开着时第二下落在遮罩上或被快捷键
/// 让路挡住,偏好关着才需要闸。要不要弹框看 [`close_needs_prompt`]。
pub fn should_confirm_close(config: &AppConfig) -> bool {
    config.confirm_terminal_close
}

/// 这次关闭要不要弹确认框。偏好开着总是问;选了不再询问后(issue #90)普通终端与
/// 闲着的 AI(ai-idle 且没亮黄灯)都直接关,只有 AI 手上有事([`is_ai_busy`])时还要问一次。
///
/// 要关的终端 PTY 全都已死(`dead`)时一律不问:没有进程会被终止,问了只是多点一下。
/// 死掉的 pane 不会是 AI 手上有事(error 不亮黄灯、不转圈),两条例外不打架。
fn close_needs_prompt(config: &AppConfig, ai_busy: bool, dead: bool) -> bool {
    !dead && (should_confirm_close(config) || ai_busy)
}

/// 两次关闭快捷键的间隔短于它,后一次当成按住不放的连发。取值要盖过系统的首次连发
/// 延迟(Windows 最长一档 1s),否则第一次连发能漏过去多关一组。
const CLOSE_HOTKEY_REPEAT_WINDOW: Duration = Duration::from_millis(1100);

/// 这次关闭快捷键该不该吞掉。
///
/// 确认框开着时全局快捷键一律让路,按住不放的连发天然被挡住;不弹框之后这道闸没了,
/// 而键盘焦点不在被关的终端上时(文件树、另一个页签……)绑定每次连发都还能命中,
/// 按久一点就把项目里的终端一组一组全关掉。action 拿不到 `is_held`,只能按间隔判;
/// `last` 每次连发都刷新,所以按多久都只算一次。
///
/// `target_dead`:这一下要关的那组终端全都已退出 —— 偏好开着时它们也免确认(见
/// [`close_needs_prompt`]),于是同一道闸要管:否则按住不放会把一串已退出的组连同
/// 它们的回滚一起关掉,直到撞上一个活的才被确认框拦住。
pub fn swallows_close_hotkey(
    config: &AppConfig,
    target_dead: bool,
    last: Option<Instant>,
    now: Instant,
) -> bool {
    swallows_repeat(config, target_dead, last, now, CLOSE_HOTKEY_REPEAT_WINDOW)
}

/// 两次点 × 的间隔短于它,后一次当成连点。要盖住手快的双击(150~300ms),
/// 又不能长到挨个关 tab 时觉得点不动。
const CLOSE_CLICK_REPEAT_WINDOW: Duration = Duration::from_millis(400);

/// 这次点 × 该不该吞掉。
///
/// 关掉一个 tab 后右边的页签立刻补位,下一个 × 正好滑到鼠标底下;关掉一组后旁边的组
/// 铺过来,它的 × 也可能落到同一处。连点的第二下就会把相邻终端连同里面的进程关掉。
/// 确认框开着时第二下落在遮罩上,没有这个问题;不弹框之后才要这道闸。
/// `last` 每次点击都刷新(吞掉的也算),所以连点多少下都只关一个。
///
/// `target_dead`:这一下点的终端(整组 × 则是组内全部)已经退出。已退出的终端偏好开着
/// 也免确认,连点的第二下要是落在补位过来的另一个已退出终端上,就会无声地把它连同回滚
/// 一起关掉 —— 那正是用户想回看的东西。所以这时偏好开着也照样吞;第二下落在**活的**
/// 终端上则放行,由确认框把关(与偏好开着时一贯的口径一致)。
pub fn swallows_close_click(
    config: &AppConfig,
    target_dead: bool,
    last: Option<Instant>,
    now: Instant,
) -> bool {
    swallows_repeat(config, target_dead, last, now, CLOSE_CLICK_REPEAT_WINDOW)
}

/// 闸只管「这一下会不弹框直接关」的情形:偏好关着,或目标已退出。
fn swallows_repeat(
    config: &AppConfig,
    target_dead: bool,
    last: Option<Instant>,
    now: Instant,
    window: Duration,
) -> bool {
    (!should_confirm_close(config) || target_dead)
        && last.is_some_and(|last| now.duration_since(last) < window)
}

/// 确认框的文案。不弹框时用不上,但算一份没有代价,不值得为此把入口写成两段。
#[derive(Debug, PartialEq, Eq)]
struct ClosePrompt {
    title: &'static str,
    message: String,
    /// 正文下面的灰色补充行(关整组时列出会被杀的 AI 终端)。
    detail: Vec<String>,
    /// 要关的终端里有 AI 手上有事,见 [`close_needs_prompt`]。
    ai_busy: bool,
    /// 要关的终端 PTY 全都已死(关整组时须组内全部),见 [`close_needs_prompt`]。
    dead: bool,
}

/// 关一个 tab 的文案:带 pane 名,有活着的 AI 时换成「关闭 AI 对话」那一档。
///
/// 名字由 `label_of` 给,口径同 [`ai_session_labels`]。
fn pane_close_prompt(pane: &PaneState, label_of: impl Fn(&PaneState) -> String) -> ClosePrompt {
    let label = label_of(pane);
    let (title, message) = if is_ai_alive(pane.status) {
        (
            t("paneGroup", "closeAiTitle"),
            tr!("paneGroup", "closeTabAiMessage", label = label),
        )
    } else {
        (
            t("paneGroup", "closeTerminalTitle"),
            tr!("paneGroup", "closeTabMessage", label = label),
        )
    };
    ClosePrompt {
        title,
        message,
        detail: Vec::new(),
        ai_busy: is_ai_busy(pane),
        dead: is_dead(pane),
    }
}

/// 关整组的文案;组是空的返回 `None`(什么都不用做)。
///
/// 名字列在灰色补充行里 —— 正文的口径(个数)与原版一字不差,
/// 「哪几个会被杀」是关整组时最想知道的,不改文案也能给出来。
fn group_close_prompt(
    panes: &[PaneState],
    label_of: impl Fn(&PaneState) -> String,
) -> Option<ClosePrompt> {
    if panes.is_empty() {
        return None;
    }
    let detail = ai_session_labels(panes, label_of);
    let (title, message) = if detail.is_empty() {
        (
            t("paneGroup", "closeTerminalTitle"),
            t("paneGroup", "closeGroupMessage").to_string(),
        )
    } else {
        (
            t("paneGroup", "closeAiTitle"),
            tr!("paneGroup", "closeGroupAiMessage", count = detail.len()),
        )
    };
    Some(ClosePrompt {
        title,
        message,
        detail,
        ai_busy: panes.iter().any(is_ai_busy),
        dead: all_dead(panes),
    })
}

/// 关同一组里的**几个** tab(「关闭其他 / 关闭右侧」)的文案;没有要关的返回 `None`。
///
/// 盘点、标题、补充行、两条免确认判据都与关整组同一份([`group_close_prompt`]),
/// 只有正文换掉:「该区域内所有终端」不对 —— 右键的那个留着。AI 那一档同时给出总数与
/// AI 个数,一眼看得出「关掉的大半是普通 shell」还是「几乎全是 AI」。
fn batch_close_prompt(
    panes: &[PaneState],
    label_of: impl Fn(&PaneState) -> String,
) -> Option<ClosePrompt> {
    let mut prompt = group_close_prompt(panes, label_of)?;
    prompt.message = if prompt.detail.is_empty() {
        tr!("paneGroup", "closeSomeMessage", count = panes.len())
    } else {
        tr!(
            "paneGroup",
            "closeSomeAiMessage",
            total = panes.len(),
            count = prompt.detail.len()
        )
    };
    Some(prompt)
}

/// 页签右键「关闭其他终端 / 关闭右侧终端」的范围。作用域都是右键那个 tab 所在的**组**。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabCloseScope {
    /// 同组里除它以外的全部。
    Others,
    /// 同组里排在它右边的全部。
    ToRight,
}

/// 一组 tab(按 tab 顺序)里,`anchor` 之外该关的那些。`anchor` 不在这组里就一个都不关。
fn scope_targets(panes: &[PaneState], anchor: &str, scope: TabCloseScope) -> Vec<PaneState> {
    let Some(at) = panes.iter().position(|p| p.id == anchor) else {
        return Vec::new();
    };
    match scope {
        TabCloseScope::Others => panes
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != at)
            .map(|(_, p)| p.clone())
            .collect(),
        TabCloseScope::ToRight => panes[at + 1..].to_vec(),
    }
}

/// `pane_id` 所在那一组里,这个范围要关哪些 tab(菜单项置灰与关闭动作共用这一份)。
pub fn tab_close_targets(
    store: &AppStore,
    project_id: &str,
    pane_id: &str,
    scope: TabCloseScope,
) -> Vec<PaneState> {
    match store
        .project_state(project_id)
        .and_then(|s| s.leaf_of_pane(pane_id))
    {
        Some(SplitNode::Leaf { panes, .. }) => scope_targets(panes, pane_id, scope),
        _ => Vec::new(),
    }
}

/// 「关闭其他终端 / 关闭右侧终端」:走与关整组同一道闸([`close_after_prompt`]),
/// 要问就**只问一次**,把要关的几个一起列出来;不逐个弹框。
///
/// 关的是**确认那一刻列出来的那几个**(按 id 从最新布局关):确认框开着的时候又新开了
/// tab 不会被捎带关掉,期间已经被别处关掉的 id 是空操作。右键的那个留着;原先激活的
/// tab 被关掉时,组内激活位按树的规则落到剩下的最后一个上(关右侧时就是它自己)。
pub fn close_tabs(
    store: Entity<AppStore>,
    project_id: String,
    pane_id: String,
    scope: TabCloseScope,
    window: &mut Window,
    cx: &mut App,
) {
    let targets = tab_close_targets(store.read(cx), &project_id, &pane_id, scope);
    let Some(prompt) = batch_close_prompt(&targets, |p| {
        store.read(cx).pane_primary_label(&project_id, p)
    }) else {
        return;
    };
    let ids: Vec<String> = targets.into_iter().map(|p| p.id).collect();
    close_after_prompt(
        store,
        prompt,
        move |store, cx| {
            store.remember_closed_panes(&project_id, &ids);
            for id in &ids {
                store.close_pane(&project_id, id, cx);
            }
        },
        window,
        cx,
    );
}

/// 关掉之后要不要把键盘焦点交给接手的终端或 GUI 会话:关之前焦点在某个 pane 里
/// (`focused_before`),而那个 pane 这一关就没了(`still_alive == false`)。
///
/// 焦点原本在别处(文件树、项目列表、另一个没被关的终端)一律不动 —— 关的是别的组,
/// 用户手上的事不该被打断。
fn focus_follows_close(focused_before: Option<&str>, still_alive: bool) -> bool {
    focused_before.is_some() && !still_alive
}

/// 关掉之后把键盘焦点交给接手的 pane(见 [`focus_follows_close`])。
///
/// 接手的是活动项目里逻辑焦点所在的 pane —— `AppStore::close_pane` 刚把逻辑焦点交到它
/// 手上(同组眼前那个 tab,整组没了就是相邻那一组)。从前这里什么都不做:被关的终端
/// 连同它的焦点句柄一起没了,键盘焦点落空,打字直接丢、Workspace 的快捷键全不响应,
/// 要拿鼠标点一下才回来。项目里一个终端都不剩时这里交不出去,由 Workspace 的「焦点落空」
/// 兜底接住(落到终端区的兜底焦点上,见 `TerminalArea::restore_lost_focus`)。
fn hand_focus_after_close(
    store: &Entity<AppStore>,
    focused_before: Option<&str>,
    window: &mut Window,
    cx: &mut App,
) {
    let alive = focused_before.is_some_and(|key| store.read(cx).is_pane_live_key_alive(key));
    if !focus_follows_close(focused_before, alive) {
        return;
    }
    let target = {
        let store = store.read(cx);
        store
            .active_project_id
            .clone()
            .and_then(|project_id| Some((store.active_pane_id(&project_id)?, project_id)))
    };
    if let Some((pane_id, project_id)) = target {
        store.update(cx, |store, cx| {
            store.focus_pane(&project_id, &pane_id, window, cx)
        });
    }
}

/// 关终端的**唯一闸**:按 [`close_needs_prompt`] 弹确认框或直接关,两条路跑同一个 `do_close`,
/// 关完同一处交接键盘焦点([`hand_focus_after_close`])。
///
/// 不弹框时也要 `window.defer`:调用方多半是 `cx.listener` 里(tab 的 ×、控制条、
/// Ctrl+Shift+W),`TerminalArea` / `Workspace` 正被 update 着。确认框那条路的
/// `do_close` 是在弹窗的 action 里跑的,没有这层租约;这里排到本轮 effect 之后,
/// 两条路才是真的同一种调用环境,不必去推敲 `AppStore::close_*` 会不会读回它们。
///
/// 「焦点在哪个 pane 里」**在入口处就记下**:弹了确认框之后焦点在框上,等到确认那一刻再看
/// 就分不清了。确认框取消不走 `do_close`,焦点由弹窗还回原处,这里一下都不碰。
fn close_after_prompt(
    store: Entity<AppStore>,
    prompt: ClosePrompt,
    do_close: impl Fn(&mut AppStore, &mut Context<AppStore>) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let focused_before = store.read(cx).focused_pane_live_key(window, cx);
    if !close_needs_prompt(store.read(cx).config(), prompt.ai_busy, prompt.dead) {
        window.defer(cx, move |window, cx| {
            store.update(cx, |store, cx| do_close(store, cx));
            hand_focus_after_close(&store, focused_before.as_deref(), window, cx);
        });
        return;
    }
    let mut confirm = Confirm::new(prompt.title, prompt.message).detail(prompt.detail);
    // AI 手上有事时偏好关着也会弹这个框,勾「不再询问」并不能让它不再出现
    if !prompt.ai_busy {
        let store_for_opt_out = store.clone();
        confirm = confirm.dont_ask_again(
            t("paneGroup", "closeDontAskAgain"),
            t("paneGroup", "closeDontAskHint"),
            move |cx| {
                store_for_opt_out.update(cx, |store, cx| {
                    store.patch_config(|c| c.confirm_terminal_close = false, cx);
                });
            },
        );
    }
    confirm.open(
        move |window, cx| {
            store.update(cx, |store, cx| do_close(store, cx));
            // 弹窗随后(关闭动画走完)会把焦点「还」给打开它之前的那个句柄 —— 正是刚关掉
            // 的终端,还不回去就是一次焦点落空,由 Workspace 的兜底再交回接手的终端。
            // 这里先交一次,确认之后立刻就能打字
            hand_focus_after_close(&store, focused_before.as_deref(), window, cx);
        },
        window,
        cx,
    );
}

/// 关闭一个终端 tab。偏好开着时**总是**先确认(与原版一致:没有 AI 也要问一句);
/// 偏好关着时只有 AI 手上有事才问。PTY 已经退出的不问(见 [`close_needs_prompt`])。
pub fn close_pane(
    store: Entity<AppStore>,
    project_id: String,
    pane_id: String,
    window: &mut Window,
    cx: &mut App,
) {
    let prompt = {
        let s = store.read(cx);
        s.project_state(&project_id)
            .and_then(|state| state.pane(&pane_id))
            .map(|pane| pane_close_prompt(pane, |p| s.pane_primary_label(&project_id, p)))
    };
    let Some(prompt) = prompt else {
        return;
    };
    close_after_prompt(
        store,
        prompt,
        move |store, cx| {
            // 按 id 从**最新**布局关(不是拿确认前那份快照)—— 确认框开着的这段
            // 时间里 pane 可能刚拿到 pty_id,用旧快照会漏掉回收(原版同一条注释)
            store.remember_closed_panes(&project_id, std::slice::from_ref(&pane_id));
            store.close_pane(&project_id, &pane_id, cx);
        },
        window,
        cx,
    );
}

/// 关闭某个 pane **所在的整组**(Ctrl+Shift+W / 右键「关闭整个区域」的落点)。
pub fn close_leaf_of_pane(
    store: Entity<AppStore>,
    project_id: String,
    pane_id: String,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(leaf_id) = store
        .read(cx)
        .project_state(&project_id)
        .and_then(|s| s.leaf_of_pane(&pane_id))
        .map(|node| node.id().to_string())
    else {
        return;
    };
    let Some(prompt) = leaf_close_prompt(store.read(cx), &project_id, &leaf_id) else {
        return;
    };
    close_after_prompt(
        store,
        prompt,
        move |store, cx| {
            // 确认之后**按 pane id 重新定位叶子**:这段时间里可能又分了一次屏,
            // 叶子 id 会变(insert_split 把原叶子换成 split 的一个子节点)
            let ids = store.leaf_pane_ids(&project_id, &pane_id);
            store.remember_closed_panes(&project_id, &ids);
            store.close_leaf_of_pane(&project_id, &pane_id, cx);
        },
        window,
        cx,
    );
}

/// 关闭一整个分屏格(它的全部 tab)—— 调用方手上已经有 leaf id 的那一路。
pub fn close_leaf(
    store: Entity<AppStore>,
    project_id: String,
    leaf_id: String,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(prompt) = leaf_close_prompt(store.read(cx), &project_id, &leaf_id) else {
        return;
    };
    close_after_prompt(
        store,
        prompt,
        move |store, cx| {
            let ids: Vec<String> = leaf_panes(store, &project_id, &leaf_id)
                .into_iter()
                .map(|p| p.id)
                .collect();
            store.remember_closed_panes(&project_id, &ids);
            store.close_leaf(&project_id, &leaf_id, cx);
        },
        window,
        cx,
    );
}

/// 关闭一整个项目级面板(它的全部 pane,含所有分屏格)。
/// 确认口径与关整组一致 —— 盘点面板里活着的 AI 会话。
pub fn close_panel(
    store: Entity<AppStore>,
    project_id: String,
    panel_id: String,
    window: &mut Window,
    cx: &mut App,
) {
    let panes: Vec<PaneState> = store
        .read(cx)
        .project_state(&project_id)
        .and_then(|s| s.panels.iter().find(|p| p.id == panel_id))
        .map(|p| p.layout.panes().into_iter().cloned().collect())
        .unwrap_or_default();
    let Some(prompt) = group_close_prompt(&panes, |p| {
        store.read(cx).pane_primary_label(&project_id, p)
    }) else {
        return;
    };
    close_after_prompt(
        store,
        prompt,
        move |store, cx| {
            let ids: Vec<String> = store
                .project_state(&project_id)
                .and_then(|s| s.panels.iter().find(|p| p.id == panel_id))
                .map(|p| p.layout.panes().into_iter().map(|x| x.id.clone()).collect())
                .unwrap_or_default();
            store.remember_closed_panes(&project_id, &ids);
            store.close_panel(&project_id, &panel_id, cx);
        },
        window,
        cx,
    );
}

/// 把 pane 里跑着的 AI 会话**分支到新分屏**(`paneActions.ts::forkPaneSession`)。
///
/// ```text
/// pane 的 ai_session ──→ 能力位查命令(claude --resume … --fork-session / codex fork …)
///                        └─ 拼不出(无身份 / grok / 坏 id)→ 什么都不做
/// 后台线程:resolve_fork_cwd(会话 cwd 预检 → claude 系反查 → None)
///     ↓ 回主线程
/// split_pane_with_cwd(横向) → register_pending_fork(新 ptyId) → 写 fork 命令
/// ```
///
/// 原 pane 的原会话继续跑;右侧分出来的新 pane 起一个新进程跑 fork 出来的会话。
/// PTY 内核缓冲 stdin,shell 就绪前写入不丢(与重启自动续接同一时序)。
/// **新进程 = 新权限上下文**:原会话里「本会话允许」的授权不迁移(CLI 官方行为)。
///
/// 登记必须在写命令**之前** —— hook 可能在命令刚回车就把新会话身份报上来,
/// 晚一步这条 child→parent 边就永远记不上了(Claude 的 CLI fork 不写磁盘指针,
/// 自记账是唯一来源)。
pub fn fork_pane_session(
    store: Entity<AppStore>,
    project_id: String,
    pane_id: String,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(session) = store
        .read(cx)
        .project_state(&project_id)
        .and_then(|s| s.pane(&pane_id))
        .filter(|p| !p.is_agent())
        .and_then(|p| p.ai_session.clone())
    else {
        return;
    };
    // 命令与归一化 agent 都由菜单那份判据产出 —— 菜单出得来的项,动作就跑得通
    let BranchMenuSegment::Fork { command, agent, .. } = branch_menu_segment(Some(&session), None)
    else {
        return;
    };
    let parent_session_id = session.session_id.clone();

    window
        .spawn(cx, async move |cx| {
            // 反查是**同步磁盘遍历**(`~/.claude/projects` 逐桶找文件),
            // 落在 GPUI 主线程上就是整个窗口卡住
            let cwd = cx
                .background_executor()
                .spawn(async move { resolve_fork_cwd(&session) })
                .await;
            let _ = cx.update(|window, cx| {
                store.update(cx, |store, cx| {
                    let Some(new_pane) = store.split_pane_with_cwd(
                        &project_id,
                        &pane_id,
                        SplitDirection::Horizontal,
                        cwd,
                        window,
                        cx,
                    ) else {
                        // 源 pane 在这期间被关掉了 —— 分不出屏,什么都不做
                        // (原版那条「带 cwd 失败就不带 cwd 重试」在这里是死路:
                        // GPUI 侧 spawn_pane 从不因目录失败而返回 None,
                        // 起不来的 PTY 会以错误文本留在 pane 里,见 `start_pty`)
                        return;
                    };
                    let pty_id = store
                        .project_state(&project_id)
                        .and_then(|s| s.pane(&new_pane))
                        .and_then(|p| p.pty_id);
                    if let Some(pty_id) = pty_id {
                        store.register_pending_fork(pty_id, &agent, &parent_session_id);
                    }
                    store.write_to_pane(&project_id, &new_pane, &format!("{command}\r"), cx);
                });
            });
        })
        .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 「只有一个可选项就别弹菜单」那道闸：可用终端、可用 GUI 与可用启动器一并计入。
    #[test]
    fn single_option_gate_counts_gui_and_launchers_too() {
        // 一个 shell、零 GUI、零启动器：只有一条路，直接开（也是单 shell 远程项目的情形）
        assert!(!should_show_new_terminal_menu(1, 0, 0));
        // 一个 shell、一个可用 GUI（哪怕删光了启动器）：必须弹
        assert!(should_show_new_terminal_menu(1, 1, 0));
        // 一个 shell、零 GUI、一条启动器：必须弹
        assert!(should_show_new_terminal_menu(1, 0, 1));
        // 预置两条启动器是缺省状态 —— 单 shell 本地用户实际落在这一档
        assert!(should_show_new_terminal_menu(1, 0, 2));
        // 多 shell 照旧弹
        assert!(should_show_new_terminal_menu(2, 0, 0));
        // 什么都没有（配置损坏）也不弹：调用方回落默认 shell
        assert!(!should_show_new_terminal_menu(0, 0, 0));
    }

    /// 远程项目不出 AI 相关段（GUI 会话与 AI 启动器）：WSL 不挡。
    #[test]
    fn launcher_section_hidden_for_remote_projects_only() {
        assert!(project_allows_launchers(None));
        assert!(!project_allows_launchers(Some("conn-1")));
    }

    fn fake_shell(name: &str, command: &str) -> ShellConfig {
        ShellConfig {
            name: name.into(),
            command: command.into(),
            args: None,
        }
    }

    fn fake_launcher(name: &str, command: &str) -> AiLauncher {
        AiLauncher {
            id: name.into(),
            name: name.into(),
            shell: None,
            command: command.into(),
        }
    }

    #[test]
    fn menu_plan_includes_three_sections_and_hides_empty_or_remote_ai() {
        // 本地项目三类齐全：终端 + GUI + 启动器（管理收进启动器标题栏，不单独占行）
        let full = NewTerminalMenuData {
            shells: vec![fake_shell("pwsh", "pwsh"), fake_shell("cmd", "cmd")],
            gui_drivers: vec![
                AgentDriverKind::ClaudeStream,
                AgentDriverKind::CodexAppServer,
            ],
            launchers: vec![fake_launcher("Claude", "claude")],
            allow_ai: true,
        };
        assert_eq!(
            plan_new_terminal_menu(&full),
            NewTerminalMenuPlan {
                has_shells: true,
                has_gui: true,
                has_launchers: true,
                has_standalone_manage_launchers: false,
            }
        );

        // 本地项目未检测到任何 GUI CLI：隐藏 GUI 段
        let no_gui = NewTerminalMenuData {
            gui_drivers: Vec::new(),
            ..full.clone()
        };
        assert_eq!(
            plan_new_terminal_menu(&no_gui),
            NewTerminalMenuPlan {
                has_shells: true,
                has_gui: false,
                has_launchers: true,
                has_standalone_manage_launchers: false,
            }
        );

        // 本地项目删光启动器：不出空启动器段，保留独立「管理启动器…」指路项
        let no_launchers = NewTerminalMenuData {
            launchers: Vec::new(),
            ..full.clone()
        };
        assert_eq!(
            plan_new_terminal_menu(&no_launchers),
            NewTerminalMenuPlan {
                has_shells: true,
                has_gui: true,
                has_launchers: false,
                has_standalone_manage_launchers: true,
            }
        );

        // SSH 远程项目：只留终端段，隐藏 GUI、启动器与管理启动器
        let remote = NewTerminalMenuData {
            allow_ai: false,
            ..full
        };
        assert_eq!(
            plan_new_terminal_menu(&remote),
            NewTerminalMenuPlan {
                has_shells: true,
                has_gui: false,
                has_launchers: false,
                has_standalone_manage_launchers: false,
            }
        );
    }

    #[test]
    fn menu_entries_separator_layout_matches_sections() {
        let data = NewTerminalMenuData {
            shells: vec![fake_shell("pwsh", "pwsh")],
            gui_drivers: vec![AgentDriverKind::ClaudeStream],
            launchers: vec![fake_launcher("Claude", "claude")],
            allow_ai: true,
        };
        let entries = new_terminal_menu_entries(
            data,
            |_, _, _| {},
            |_, _, _| {},
            |_, _, _| {},
            Some(menu::item("reopen", |_, _| {})),
        );
        // 3 个胶囊自定义段 + 1 条底部重开，中间恰有 3 条分隔线（总长 7）
        let kinds: Vec<&str> = entries
            .iter()
            .map(|e| match e {
                MenuEntry::Custom(_) => "custom",
                MenuEntry::Separator => "---",
                MenuEntry::Item(_) => "item",
                MenuEntry::Header(_) | MenuEntry::HeaderValue(_, _) => "header",
            })
            .collect();
        assert_eq!(
            kinds,
            vec!["custom", "---", "custom", "---", "custom", "---", "item"]
        );
    }

    #[test]
    fn shell_kind_falls_back_to_command_when_name_is_custom() {
        assert_eq!(
            shell_kind_for_config(&fake_shell("pwsh", "pwsh.exe")),
            ShellKind::Pwsh
        );
        assert_eq!(
            shell_kind_for_config(&fake_shell("我的终端", r"C:\Windows\System32\cmd.exe")),
            ShellKind::Cmd
        );
    }

    #[gpui::test]
    fn 方案a胶囊菜单渲染三段并支持单击直开gui驱动(
        cx: &mut gpui::TestAppContext,
    ) {
        use std::cell::RefCell;

        struct MenuHost {
            menu: Entity<menu::ContextMenu>,
        }
        impl gpui::Render for MenuHost {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                div().size_full().child(self.menu.clone())
            }
        }

        cx.update(gpui_component::init);
        cx.update(menu::init);
        mt_ui::motion::set_reduce_motion(true);
        let (_host, vcx) = cx.add_window_view(|_, cx| MenuHost {
            menu: menu::layer(cx),
        });

        let picked_driver: Rc<RefCell<Option<AgentDriverKind>>> = Rc::new(RefCell::new(None));
        let picked_for_cb = Rc::clone(&picked_driver);

        let data = NewTerminalMenuData {
            shells: vec![
                fake_shell("pwsh", "pwsh"),
                fake_shell("wsl", "wsl"),
                fake_shell("cmd", "cmd"),
            ],
            gui_drivers: AgentDriverKind::ALL.to_vec(),
            launchers: vec![
                fake_launcher("Claude", "claude"),
                fake_launcher("Codex", "codex"),
                fake_launcher("agy", "agy"),
            ],
            allow_ai: true,
        };

        vcx.update(|window, cx| {
            show_new_terminal_menu(
                gpui::point(px(40.0), px(40.0)),
                data,
                |_, _, _| {},
                move |driver, _, _| {
                    *picked_for_cb.borrow_mut() = Some(driver);
                },
                |_, _, _| {},
                Some(menu::item("重新打开 pwsh", |_, _| {})),
                window,
                cx,
            );
        });
        // 根面板进场动画（`MENU_IN` 160ms，浮层豁免减少动画）播完前命中区被裁在起始小框里
        std::thread::sleep(std::time::Duration::from_millis(250));
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();

        let shells_b = vcx
            .debug_bounds("new-menu-section-shells")
            .expect("终端段应渲染出来");
        let gui_b = vcx
            .debug_bounds("new-menu-section-gui")
            .expect("GUI 段应渲染出来");
        let launchers_b = vcx
            .debug_bounds("new-menu-section-launchers")
            .expect("启动器段应渲染出来");
        assert!(shells_b.bottom() <= gui_b.top(), "终端段应在 GUI 段上方");
        assert!(
            gui_b.bottom() <= launchers_b.top(),
            "GUI 段应在启动器段上方"
        );
        assert!(
            vcx.debug_bounds("new-menu-manage-launchers").is_some(),
            "管理启动器行内入口应在启动器标题右侧"
        );

        let codex_chip = vcx
            .debug_bounds("new-menu-gui-codex")
            .expect("Codex 胶囊应渲染出来");
        vcx.simulate_mouse_move(codex_chip.center(), None, gpui::Modifiers::none());
        vcx.simulate_click(codex_chip.center(), gpui::Modifiers::none());
        vcx.run_until_parked();

        assert_eq!(
            *picked_driver.borrow(),
            Some(AgentDriverKind::CodexAppServer),
            "单击 Codex 胶囊应直接触发对应 GUI 驱动"
        );
        assert!(
            !vcx.update(|_, cx| menu::is_open(cx)),
            "单击胶囊后菜单应自动关闭"
        );
    }

    fn pane(label: &str, status: PaneStatus) -> PaneState {
        let mut p = PaneState::new(label);
        p.status = status;
        p
    }

    /// 本地 pane 的点名口径(自定义名 > shell 名)。生产代码传的是
    /// `AppStore::pane_primary_label`,对本地项目与它逐字相同。
    fn shell(p: &PaneState) -> String {
        p.label().to_string()
    }

    fn opted_out_config() -> AppConfig {
        AppConfig {
            confirm_terminal_close: false,
            ..Default::default()
        }
    }

    /// 没选过的人照旧确认;选了不再询问后只有 AI 手上有事还要问。
    #[test]
    fn 不再询问后只有_ai_手上有事还要确认() {
        let confirming = AppConfig::default();
        assert!(close_needs_prompt(&confirming, false, false));
        assert!(close_needs_prompt(&confirming, true, false));

        let opted_out = opted_out_config();
        assert!(!close_needs_prompt(&opted_out, false, false));
        assert!(close_needs_prompt(&opted_out, true, false));
    }

    /// PTY 已退出 / 起不来的终端关掉不终止任何东西:偏好开着也直接关。
    /// 干净退出(灰灯)与异常退出(红灯)一样算死 —— 判据看状态,不看显示层。
    #[test]
    fn 已退出的终端关闭免确认() {
        let confirming = AppConfig::default();
        assert!(!close_needs_prompt(&confirming, false, true));

        let crashed = pane("pwsh", PaneStatus::Error);
        let prompt = pane_close_prompt(&crashed, shell);
        assert!(prompt.dead);
        assert!(!close_needs_prompt(
            &confirming,
            prompt.ai_busy,
            prompt.dead
        ));

        let mut clean = pane("pwsh", PaneStatus::Error);
        clean.clean_exit = true;
        assert!(pane_close_prompt(&clean, shell).dead, "灰灯也是死的");

        // 活着的照旧问
        let alive = pane_close_prompt(&pane("pwsh", PaneStatus::Idle), shell);
        assert!(!alive.dead);
        assert!(close_needs_prompt(&confirming, alive.ai_busy, alive.dead));
    }

    /// 关整组:组内**全部**已退出才免确认,混着一个活的就照常问。
    #[test]
    fn 整组全部已退出才免确认() {
        let all = group_close_prompt(
            &[
                pane("bash", PaneStatus::Error),
                pane("cmd", PaneStatus::Error),
            ],
            shell,
        )
        .unwrap();
        assert!(all.dead);
        assert!(!close_needs_prompt(
            &AppConfig::default(),
            all.ai_busy,
            all.dead
        ));

        let mixed = group_close_prompt(
            &[
                pane("bash", PaneStatus::Error),
                pane("pwsh", PaneStatus::Idle),
            ],
            shell,
        )
        .unwrap();
        assert!(!mixed.dead);
        assert!(close_needs_prompt(
            &AppConfig::default(),
            mixed.ai_busy,
            mixed.dead
        ));

        assert!(!all_dead(&[]), "空组不算全部已退出");
    }

    fn attention_pane(label: &str, status: PaneStatus) -> PaneState {
        let mut p = pane(label, status);
        p.attention = true;
        p
    }

    /// 正在工作或亮黄灯才算手上有事:Codex 等授权是 ai-working + attention,
    /// Claude 等授权是 ai-idle + attention。闲着的 ai-idle 偏好关着时照样直接关;
    /// 死掉的终端残留 attention 也不算,它不亮黄灯。
    #[test]
    fn 单个_tab_正在工作或亮黄灯才算手上有事() {
        for (status, attention, expect) in [
            (PaneStatus::AiWorking, false, true),
            (PaneStatus::AiWorking, true, true),
            (PaneStatus::AiIdle, true, true),
            (PaneStatus::AiIdle, false, false),
            (PaneStatus::Idle, false, false),
            (PaneStatus::Idle, true, false),
            (PaneStatus::Error, false, false),
            (PaneStatus::Error, true, false),
        ] {
            let mut p = pane("pi", status);
            p.attention = attention;
            assert_eq!(
                pane_close_prompt(&p, shell).ai_busy,
                expect,
                "{status:?} attention={attention}"
            );
        }
    }

    /// 关整组 / 关面板:组里只要有一个 AI 手上有事就算,否则它会被一并杀掉而没人问。
    #[test]
    fn 整组里有一个_ai_手上有事就算() {
        let working = group_close_prompt(
            &[
                pane("bash", PaneStatus::Idle),
                pane("pi", PaneStatus::AiWorking),
            ],
            shell,
        )
        .unwrap();
        assert!(working.ai_busy);

        let waiting = group_close_prompt(
            &[
                pane("bash", PaneStatus::Idle),
                attention_pane("claude", PaneStatus::AiIdle),
            ],
            shell,
        )
        .unwrap();
        assert!(waiting.ai_busy);

        let idle = group_close_prompt(
            &[
                pane("bash", PaneStatus::Idle),
                pane("codex", PaneStatus::AiIdle),
            ],
            shell,
        )
        .unwrap();
        assert!(!idle.ai_busy);
    }

    /// 单个 tab 的文案分档跟着 AI 判据走,偏好没有掺和进去。
    #[test]
    fn 单个_tab_的文案按_ai_分档() {
        let ai = pane_close_prompt(&pane("pwsh", PaneStatus::AiWorking), shell);
        assert_eq!(ai.title, t("paneGroup", "closeAiTitle"));
        assert!(ai.message.contains("pwsh"));
        assert!(ai.detail.is_empty());

        let plain = pane_close_prompt(&pane("pwsh", PaneStatus::Idle), shell);
        assert_eq!(plain.title, t("paneGroup", "closeTerminalTitle"));
        assert!(plain.message.contains("pwsh"));

        // 输入检测认出的 AI 同样是 ai-idle,不要求 hook 身份
        let idle_ai = pane_close_prompt(&pane("bash", PaneStatus::AiIdle), shell);
        assert_eq!(idle_ai.title, t("paneGroup", "closeAiTitle"));
    }

    /// 点名口径由调用方给(生产代码是 `AppStore::pane_primary_label`):远程项目的 pane 在
    /// 单个 tab 的确认框、整组 / 批量的 AI 名单、关窗清单里都叫连接名,与页签上写的一致,
    /// 不再是 shell 名「cmd」。
    #[test]
    fn 确认框按调用方给的身份段点名() {
        let connection = |_: &PaneState| "e2e-silent".to_string();

        let single = pane_close_prompt(&pane("cmd", PaneStatus::Idle), connection);
        assert!(single.message.contains("e2e-silent"), "{}", single.message);
        assert!(!single.message.contains("cmd"), "{}", single.message);

        let group = group_close_prompt(
            &[
                pane("cmd", PaneStatus::AiWorking),
                pane("cmd", PaneStatus::Idle),
            ],
            connection,
        )
        .unwrap();
        assert_eq!(group.detail, vec!["e2e-silent".to_string()]);

        let batch = batch_close_prompt(&[pane("cmd", PaneStatus::AiIdle)], connection).unwrap();
        assert_eq!(batch.detail, vec!["e2e-silent".to_string()]);

        let label = connection(&pane("cmd", PaneStatus::AiWorking));
        assert_eq!(window_close_line("remote", &label), "· remote / e2e-silent");
    }

    /// 整组汇总成一个确认框:AI 终端的个数进正文、名字进补充行;空组什么都不做。
    #[test]
    fn 整组汇总成一个确认框() {
        assert_eq!(group_close_prompt(&[], shell), None);

        let plain = group_close_prompt(&[pane("bash", PaneStatus::Idle)], shell).unwrap();
        assert_eq!(plain.title, t("paneGroup", "closeTerminalTitle"));
        assert!(plain.detail.is_empty());

        let mixed = group_close_prompt(
            &[
                pane("bash", PaneStatus::Idle),
                pane("pi", PaneStatus::AiWorking),
                pane("codex", PaneStatus::AiIdle),
            ],
            shell,
        )
        .unwrap();
        assert_eq!(mixed.title, t("paneGroup", "closeAiTitle"));
        assert!(mixed.message.contains('2'));
        assert_eq!(mixed.detail, vec!["pi".to_string(), "codex".to_string()]);
    }

    fn ids(panes: &[PaneState]) -> Vec<&str> {
        panes.iter().map(|p| p.id.as_str()).collect()
    }

    /// 关闭其他 = 组里除它以外全部;关闭右侧 = 排在它右边的全部。顺序保持 tab 顺序;
    /// 不在这组里、或已经是最右 / 唯一一个时没有可关的(菜单据此置灰)。
    #[test]
    fn 关闭其他与关闭右侧的范围() {
        let panes: Vec<PaneState> = ["a", "b", "c", "d"]
            .into_iter()
            .map(|name| pane(name, PaneStatus::Idle))
            .collect();
        let all = ids(&panes);
        let (a, b, d) = (all[0], all[1], all[3]);

        let others = scope_targets(&panes, b, TabCloseScope::Others);
        assert_eq!(ids(&others), [all[0], all[2], all[3]]);
        let right = scope_targets(&panes, b, TabCloseScope::ToRight);
        assert_eq!(ids(&right), [all[2], all[3]]);
        assert_eq!(
            ids(&scope_targets(&panes, a, TabCloseScope::ToRight)),
            [all[1], all[2], all[3]],
            "最左那个关右侧 = 其余全部"
        );

        assert!(
            scope_targets(&panes, d, TabCloseScope::ToRight).is_empty(),
            "最右的没有右侧"
        );
        assert!(
            scope_targets(&panes[..1], a, TabCloseScope::Others).is_empty(),
            "只剩它自己"
        );
        assert!(scope_targets(&panes, "不在这组", TabCloseScope::Others).is_empty());
    }

    /// 批量关闭只弹一个框:标题、AI 名单、两条免确认判据与关整组同一份,正文说的是「这几个」。
    #[test]
    fn 批量关闭汇总成一个确认框() {
        assert_eq!(batch_close_prompt(&[], shell), None);

        let plain = batch_close_prompt(
            &[
                pane("bash", PaneStatus::Idle),
                pane("cmd", PaneStatus::Idle),
            ],
            shell,
        )
        .unwrap();
        assert_eq!(plain.title, t("paneGroup", "closeTerminalTitle"));
        assert!(plain.message.contains('2'));
        assert_ne!(
            plain.message,
            t("paneGroup", "closeGroupMessage"),
            "右键那个留着,不是全部"
        );
        assert!(plain.detail.is_empty());

        let mixed = batch_close_prompt(
            &[
                pane("bash", PaneStatus::Idle),
                pane("pi", PaneStatus::AiWorking),
                pane("cmd", PaneStatus::Idle),
            ],
            shell,
        )
        .unwrap();
        assert_eq!(mixed.title, t("paneGroup", "closeAiTitle"));
        assert!(mixed.message.contains('3') && mixed.message.contains('1'));
        assert_eq!(mixed.detail, vec!["pi".to_string()]);
        assert!(mixed.ai_busy, "AI 正在干活:偏好关着也要问");

        let dead = batch_close_prompt(
            &[
                pane("bash", PaneStatus::Error),
                pane("cmd", PaneStatus::Error),
            ],
            shell,
        )
        .unwrap();
        assert!(dead.dead, "全部已退出:免确认");
        assert!(!close_needs_prompt(
            &AppConfig::default(),
            dead.ai_busy,
            dead.dead
        ));
    }

    /// 关掉的正是拿着键盘焦点的终端或 GUI 会话才交接;焦点在别处(文件树、没被关的终端)不动。
    #[test]
    fn 只有关掉拿着焦点的终端才交接键盘焦点() {
        assert!(
            focus_follows_close(Some("pty:3"), false),
            "焦点所在的终端被关了:交给接手的"
        );
        assert!(
            focus_follows_close(Some("agent:s1"), false),
            "焦点所在的 GUI 会话被关了:交给接手的"
        );
        assert!(
            !focus_follows_close(Some("pty:3"), true),
            "焦点所在的终端还在(关的是别的组 / 别的 tab):不动"
        );
        assert!(
            !focus_follows_close(None, false),
            "焦点原本不在终端里(文件树、项目列表):不抢"
        );
    }

    /// 按住 Ctrl+Shift+W 不放:首次连发隔 500ms~1s 才来、之后几十毫秒一次,一律吞掉;
    /// 松手隔够了能再关。确认框开着的人走不到这条(弹框本身就挡住了连发)。
    #[test]
    fn 按住关闭快捷键只算一次() {
        let config = opted_out_config();
        let start = Instant::now();
        assert!(
            !swallows_close_hotkey(&config, false, None, start),
            "第一次按下不吞"
        );
        for ms in [33, 500, 1000] {
            let now = start + Duration::from_millis(ms);
            assert!(
                swallows_close_hotkey(&config, false, Some(start), now),
                "{ms}ms"
            );
        }
        let later = start + CLOSE_HOTKEY_REPEAT_WINDOW;
        assert!(!swallows_close_hotkey(&config, false, Some(start), later));

        let confirming = AppConfig::default();
        let soon = start + Duration::from_millis(33);
        assert!(
            !swallows_close_hotkey(&confirming, false, Some(start), soon),
            "确认开着时不归这道闸管"
        );
        // 目标组全部已退出:偏好开着也免确认,于是按住不放同样只关一组
        assert!(swallows_close_hotkey(&confirming, true, Some(start), soon));
    }

    /// 连点 × 的第二下落在补位过来的相邻 tab 上,要吞掉;隔够了是在挨个关,照常放行。
    /// 确认开着时第二下落在遮罩上,不归这道闸管。
    #[test]
    fn 连点关闭按钮只算一次() {
        let config = opted_out_config();
        let start = Instant::now();
        assert!(
            !swallows_close_click(&config, false, None, start),
            "第一次点击不吞"
        );
        for ms in [150, 200, 399] {
            let now = start + Duration::from_millis(ms);
            assert!(
                swallows_close_click(&config, false, Some(start), now),
                "{ms}ms"
            );
        }
        let later = start + CLOSE_CLICK_REPEAT_WINDOW;
        assert!(!swallows_close_click(&config, false, Some(start), later));

        let confirming = AppConfig::default();
        let soon = start + Duration::from_millis(150);
        assert!(
            !swallows_close_click(&confirming, false, Some(start), soon),
            "确认开着时不归这道闸管"
        );
    }

    /// 已退出的终端偏好开着也免确认:连点的第二下落在补位过来的另一个已退出终端上要吞掉
    /// (否则它的回滚无声无息就没了);落在活的终端上放行,由确认框把关。
    #[test]
    fn 已退出终端免确认时连点同样只算一次() {
        let confirming = AppConfig::default();
        let start = Instant::now();
        let soon = start + Duration::from_millis(150);
        assert!(swallows_close_click(&confirming, true, Some(start), soon));
        assert!(
            !swallows_close_click(&confirming, true, None, start),
            "第一次点击不吞"
        );
        assert!(!swallows_close_click(
            &confirming,
            true,
            Some(start),
            start + CLOSE_CLICK_REPEAT_WINDOW
        ));
        // 偏好关着时本来就吞,目标死活不影响
        assert!(swallows_close_click(
            &opted_out_config(),
            true,
            Some(start),
            soon
        ));
    }

    /// 「活着的 AI」只认两个状态 —— idle 与 error 都不算。
    #[test]
    fn ai_存活判据只认两态() {
        assert!(is_ai_alive(PaneStatus::AiWorking));
        assert!(is_ai_alive(PaneStatus::AiIdle));
        assert!(!is_ai_alive(PaneStatus::Idle));
        // shell 退出(error)不该让关闭确认框变成「有 AI 在跑」
        assert!(!is_ai_alive(PaneStatus::Error));
    }

    /// 盘点取显示名、保持 tab 顺序、非 AI 的不进表。
    #[test]
    fn 盘点按_tab_顺序列出活着的会话() {
        let mut renamed = pane("pwsh", PaneStatus::AiWorking);
        renamed.custom_title = Some("codex 跑测试".into());
        let panes = vec![
            pane("bash", PaneStatus::Idle),
            renamed,
            pane("cmd", PaneStatus::Error),
            pane("pwsh", PaneStatus::AiIdle),
        ];
        assert_eq!(
            ai_session_labels(&panes, shell),
            vec!["codex 跑测试".to_string(), "pwsh".to_string()]
        );
    }

    /// 一个 AI 都没有时盘点为空 —— 调用方据此走「不带名字」的那套文案。
    #[test]
    fn 没有_ai_时盘点为空() {
        let panes = vec![pane("bash", PaneStatus::Idle), pane("cmd", PaneStatus::Error)];
        assert!(ai_session_labels(&panes, shell).is_empty());
    }

    /// 关窗口径**比关 tab 多一条 pty_id**:恢复出来还没起进程的 pane 关掉不损失
    /// 任何东西,拿它拦关窗是纯噪音。
    #[test]
    fn 关窗盘点要求_pty_已起() {
        let mut restored = pane("pwsh", PaneStatus::AiIdle);
        restored.pty_id = None;
        assert!(!counts_for_window_close(&restored), "没起过 PTY 的不算");

        let mut live = pane("pwsh", PaneStatus::AiIdle);
        live.pty_id = Some(7);
        assert!(counts_for_window_close(&live));

        // 关 tab 那条口径**不看** pty_id —— 两者有意不同,别互相同化
        assert!(is_ai_alive(restored.status));
    }

    /// GUI Agent 会话完整持久化可冷恢复:空闲 / 冷态 / 出错都不拦关窗,只有正在干活或
    /// 等用户审批/回答时才拦关窗。
    #[test]
    fn 关窗盘点对_gui_会话只拦进行中与待处理() {
        let make_agent = |status: PaneStatus, attention: bool| {
            let mut p = PaneState::new_agent(
                mt_app_core::agent_session::AgentSessionId("s1".into()),
                Some("claude"),
                "Claude Code",
                None,
            );
            p.status = status;
            p.attention = attention;
            p
        };
        assert!(!counts_for_window_close(&make_agent(
            PaneStatus::Idle,
            false
        )));
        assert!(!counts_for_window_close(&make_agent(
            PaneStatus::AiIdle,
            false
        )));
        assert!(!counts_for_window_close(&make_agent(
            PaneStatus::Error,
            false
        )));
        assert!(counts_for_window_close(&make_agent(
            PaneStatus::AiWorking,
            false
        )));
        assert!(counts_for_window_close(&make_agent(
            PaneStatus::AiIdle,
            true
        )));
        assert!(counts_for_window_close(&make_agent(
            PaneStatus::AiWorking,
            true
        )));
    }

    /// 状态判据与关 tab 完全一致:只有两个 AI 态算,idle / error 都不算。
    #[test]
    fn 关窗盘点的状态判据与关_tab_同() {
        for (status, expect) in [
            (PaneStatus::AiWorking, true),
            (PaneStatus::AiIdle, true),
            (PaneStatus::Idle, false),
            (PaneStatus::Error, false),
        ] {
            let mut p = pane("pwsh", status);
            p.pty_id = Some(1);
            assert_eq!(counts_for_window_close(&p), expect, "{status:?}");
        }
    }

    /// 正文一行的拼串:`· 项目名 / 标签`,项目名为空时退成 `· 标签`;
    /// 标签取 `customTitle || shellName`。
    #[test]
    fn 关窗清单每行的拼串() {
        let mut p = pane("pwsh", PaneStatus::AiWorking);
        p.pty_id = Some(1);
        assert_eq!(
            window_close_line("mini-term", p.label()),
            "· mini-term / pwsh"
        );
        assert_eq!(window_close_line("", p.label()), "· pwsh");

        p.custom_title = Some("codex 跑测试".into());
        assert_eq!(
            window_close_line("mini-term", p.label()),
            "· mini-term / codex 跑测试"
        );
    }
}
