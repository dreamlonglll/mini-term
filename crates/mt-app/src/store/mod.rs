//! 全局状态。对应 `src/store.ts` 的那一份 zustand store。
//!
//! # 形状
//!
//! ```text
//! AppStore
//!  ├─ config: AppConfig            ← mt-config 加载/保存(带写盘令牌)
//!  ├─ active_project_id
//!  ├─ project_states: {projectId → ProjectState{ panels, active_panel_id, … }}
//!  ├─ terminals:      {ptyId → Entity<TerminalPane>}   ← 旧版的 terminalCache
//!  ├─ focused_pane_id                                   ← 旧版靠 DOM 焦点推,这里显式记
//!  └─ ai: AiBridge                                      ← hook / monitor / 输入输出旁路
//! ```
//!
//! store 本身是一个 gpui `Entity`,放在 `Global` 里给所有视图取用;视图通过
//! `cx.observe(&store)` 订阅变化 —— 等价于 zustand 的 `useAppStore(selector)`,
//! 只是粒度粗一档(整棵重画,终端内容不受影响:那一层在 `TerminalPane` 自己的
//! entity 上,不随 store 的 notify 重跑)。
//!
//! 「要做事」的观察者(同步托盘、推中转、校验文档页签、重拉面板数据……)不走
//! `observe`,改订阅类型化的 [`StoreEvent`](`cx.subscribe(&store, ..)`)按类过滤 ——
//! 见 [`events`] 模块注释里那张「数据 → 事件」表。
//!
//! # 文件布局(纯拆分,逻辑一行未改)
//!
//! ```text
//! store/
//!  ├─ mod.rs      结构体定义 / 字段 / 装配(`new`)/ 全局取用 / 只读访问
//!  ├─ projects.rs 目录技术栈探测、项目 CRUD、项目分组
//!  ├─ panes.rs    终端与分屏、pane 拖拽移动、双击最大化、PTY 起停
//!  ├─ ai.rs       AI 任务标记(⚑)、AI 事件、通知/待办、会话分支自记账
//!  ├─ prefs.rs    面板视图 / 用量 / 主题 / 各类配置 / 感知 / 语言 / 重命名 / 中转
//!  ├─ ssh.rs      SSH 连接表、远程项目、「关联 SSH」、断线重连
//!  ├─ layout.rs   项目级终端面板、三栏与抽屉、文件树展开、布局与配置落盘
//!  ├─ events.rs   类型化变更事件(`StoreEvent`)、改完即发的收口、各观察者的过滤判定
//!  ├─ subagents.rs 主会话派出去的子代理:worktree 行亮灯与只读页签
//!  ├─ reopen.rs   已关闭终端栈与「重新打开已关闭的终端」(纯逻辑与单测同住)
//!  └─ pure.rs     无 `self` 的纯函数与它们的类型,连同全部单测
//! ```
//!
//! `AppStore` 的字段一律私有,子模块靠「私有项对后代模块可见」直接读写 ——
//! 拆分没有放宽任何字段的可见性。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use futures::StreamExt as _;
use gpui::{App, Context, Entity, Global, Subscription, Task};
use mt_app_core::agent_session::AgentSessionId;
use mt_config::{AppConfig, ConfigStore, LoadedConfig, ProjectConfig};
use mt_project::project_kind::ProjectKind;
use mt_relay::MobileRelayStatusPayload;
use mt_service::agent_session::{AgentSessionManager, DriverBinaryConfig};
use mt_service::store::{apply_layout_db, open_layout_store};
use mt_service::terminal_session::TerminalSession;
use mt_ui::TerminalTheme;
use mt_ui::theme_bridge::BackgroundArt;

use crate::agent_session::AgentSessionView;
use crate::ai::AiBridge;
use crate::markers::AiMarker;
use crate::notify::DoneTracker;
use crate::pane::TerminalPane;
use crate::persist;
use crate::tree::SplitNode;

mod agent;
mod ai;
mod commands;
mod events;
mod layout;
mod panes;
mod prefs;
mod projects;
mod pure;
mod reopen;
mod ssh;
mod subagents;
mod worktree_link;

pub(crate) use mt_app_core::{config_writer, layout_writer};

use config_writer::ConfigWriter;
use layout_writer::LayoutWriter;

pub use agent::AgentTabSummary;
pub use events::{ConfigSection, StoreEvent};
pub use layout::{GIT_DETAIL_MAX_WIDTH, GIT_DETAIL_MIN_WIDTH, RIGHT_DRAWER_MIN_WIDTH};
pub use mt_service::store::{
    AlertOrigin, AlertSource, PendingAlert, ProjectState, ReadOnlyState, SshAssocOutcome,
    UsagePrefs,
};
pub use projects::worktree_dismiss_key;
pub use ssh::SshSaveError;

// 纯函数与它们的类型原本就住在 store.rs 顶层;拆进 `pure` 后原样再导出,
// `crate::store::Xxx` 这条对外路径一字不变(全仓其它文件零改动的前提)。
pub use pure::*;

struct GlobalStore(Entity<AppStore>);
impl Global for GlobalStore {}

pub struct AppStore {
    config: AppConfig,
    /// 写盘令牌(乐观并发);0 = 还没成功 load 过,此时一律不写盘。
    token: u64,
    /// 启动时哪一路持久化降级了(配置只读 / 布局不落盘)。启动后不再变。
    read_only: ReadOnlyState,
    config_store: Arc<ConfigStore>,
    /// 配置落盘的单写者后台线程。主线程只把**完整快照**入队(见
    /// [`crate::store::config_writer`]):那条链末端是 `synchronous=FULL` 的
    /// SQLite 事务加一次投影文件 fsync,慢盘上几百毫秒,不能留在 UI 线程上。
    config_writer: ConfigWriter,
    /// 写线程回报的写盘失败 → toast(去重后)。句柄一丢泵就停。
    _save_failure_pump: Task<()>,
    /// 界面布局的后台单写者(`layout.db`)。`None` = 库开不起来(盘满 / 权限),
    /// 此时布局**只在内存里活着**:界面照常用,退出即忘 —— 与配置加载失败时
    /// 「只读模式」同一条红线,绝不因为存不下就不让用。
    layout_writer: Option<LayoutWriter>,
    /// 窗口几何(退出时的大小/位置/最大化态)。config 里没有对应字段 ——
    /// 这是 GPUI 版新补的能力,只住在 `layout.db` 与这里。
    window_geometry: Option<mt_layout::WindowGeometry>,
    /// 终端区右缘「终端列表」竖条的显隐。与 [`Self::window_geometry`] 同类:
    /// config 里没有对应字段,只住在 `layout.db` 与这里。
    terminals_panel_visible: bool,
    /// 中栏下段「文件」块是否折叠(缺省 false = 展开)。同上,只住在 `layout.db` 与这里。
    file_tree_collapsed: bool,
    /// Git 抽屉左侧「提交详情」栏的宽度(`None` = 没拖过,用缺省)。同上,只住在
    /// `layout.db` 与这里。
    git_detail_width: Option<f64>,
    /// 攒着待写的项目 id 与「全局项脏了」标记。防抖窗口内拖十次分隔条只落一次盘,
    /// 且不同项目的改动互不覆盖。
    layout_dirty_projects: HashSet<String>,
    layout_globals_dirty: bool,
    /// 布局防抖的代号,与 [`Self::save_generation`] 同一套路。
    /// **单独一份**:布局与配置现在写去两个地方,共用代号会让其中一路饿死。
    layout_save_generation: u64,
    _layout_save_task: Option<Task<()>>,

    pub active_project_id: Option<String>,
    /// 项目的最近使用序(最近激活的在前)。项目切换器空查询时按它排,于是
    /// Ctrl+Shift+P 再回车就在最近两个项目之间来回切。**纯运行时,不落盘**:启动时只有
    /// 上次的活动项目,没用过的项目不进表,由切换器排在它们后面、保持侧栏顺序。
    project_mru: Vec<String>,
    project_states: HashMap<String, ProjectState>,
    /// ptyId → 后端无 GPUI 终端会话（权威生命周期，不随 GUI 窗口销毁而终止）。
    sessions: HashMap<u32, Arc<TerminalSession>>,
    /// 每个活会话对应的 App 级事件泵（消费 `SessionEvent` 回写 store，不依赖任何窗口）。
    session_pumps: HashMap<u32, Task<()>>,
    /// ptyId → 终端视图（可随窗口释放并在重建窗口时由 `sessions` 重新挂载）。
    terminals: HashMap<u32, Entity<TerminalPane>>,
    /// 每个终端的焦点句柄(弱引用,与 `terminals` 同增同删)。「键盘焦点在哪个终端里」靠它
    /// 判 —— 去 `read` 终端实体不行:关闭入口可能正跑在某个终端自己的 update 里(退出条上的
    /// 「关闭」),再读它就是 gpui 的二次租借 panic。弱引用:不替已关掉的终端续命焦点句柄。
    terminal_focus: HashMap<u32, gpui::WeakFocusHandle>,
    /// 每个终端视图的焦点事件订阅,与 `terminals` 同生命周期。
    pane_subs: HashMap<u32, Subscription>,
    /// 当前拿着键盘焦点的 pane(旧版靠 DOM `activeElement` 推,这里显式维护)。
    pub focused_pane_id: Option<String>,

    /// 移动端中转的连接状态(`src/store.ts:702` 的 `mobileRelayStatus`)。
    /// **纯运行时,不落盘** —— 与 [`Self::focused_pane_id`] 同类。
    mobile_relay_status: Option<MobileRelayStatusPayload>,

    /// AI 任务标记(`src/store.ts:666-671` 的 `markersByPty`)。
    /// **纯运行时,不落盘**;pane 一没,这一份跟着没(见 [`Self::dispose_terminal`])。
    markers_by_pty: HashMap<u32, Vec<AiMarker>>,
    /// 「这个 pane 上次跳到哪条标记」的游标(`useMarkerHotkeys.ts:19` 的 `lastJumpRef`)。
    ///
    /// 原版那份是模块级 ref、**从不清理**(pane 关了条目还在,微量泄漏 +
    /// 「pty id 复用后游标是旧的」的边界)。这里与标记表同生共死,顺手修掉。
    marker_cursor: HashMap<u32, String>,

    /// 会话分支的**自记账登记**(`src/store.ts:173` 的 `pendingForks`)。
    /// mini-term 自己发起的 fork 在新 pane 的 PTY 上登记「等新会话身份」,
    /// hook 上报新 id 时落成 child→parent 边写进 `config.session_lineage`。
    /// **纯运行时,不落盘**;见 [`AppStore::register_pending_fork`]。
    pending_forks: HashMap<u32, PendingFork>,

    /// ptyId → 这条终端里 AI 会话此刻所在目录(hook 上报,见 [`mt_ai::PaneCwd`])。
    /// pane 据此关联到同簇的 worktree 项目(见 `worktree_link` 模块)。**纯运行时,不落盘**:
    /// 重启续接时 PTY 本就在会话所在的桶目录里起,SessionStart 会再报一次。
    ai_cwds: HashMap<u32, String>,
    /// worktree 项目 id → 用户点到前面来的那个关联页签(纯运行时,见 `worktree_link::LinkedFront`)。
    linked_front: HashMap<String, worktree_link::LinkedFront>,
    /// worktree 项目 id → 关联页签所在那一组(宿主组)的叶子 id(纯运行时)。只有关联页签时合成的
    /// 那一组沿用它,新建第一个终端时也落进同一个 id —— 这一组从头到尾是同一个叶子,页签进出的
    /// 动画才接得上(见 `worktree_link::AppStore::display_layout`)。`display_layout` 是读路径
    /// (渲染时调),所以包一层 `RefCell`。
    linked_host_ids: std::cell::RefCell<HashMap<String, String>>,
    /// ptyId → 这条终端里的会话派出去的子代理(hook 上报,整份替换,见 `subagents` 模块)。
    /// **纯运行时,不落盘**。有序:几个终端都往同一个 worktree 派了子代理时,页签次序要稳定。
    subagents: BTreeMap<u32, Vec<mt_ai::SubagentInfo>>,
    /// 开着的子代理只读视图,末尾是最近看过的(视图实体与 GUI 会话同住 `agent_views`)。
    open_subagents: Vec<subagents::OpenSubagent>,

    next_pty_id: u32,
    ai: AiBridge,

    /// 当前生效的终端配色(主题装配的产物,见 [`crate::theme`])。
    /// 新建终端拿它,已存在的终端由 [`AppStore::apply_theme_from_config`] 热更新。
    terminal_theme: TerminalTheme,
    /// 当前主题的背景图氛围层参数。**渲染归 mt-ui,这里只是数据落点**。
    background_art: Option<BackgroundArt>,

    /// 展开的目录(按项目)。运行时态,落盘走 `ProjectConfig::expanded_dirs`。
    expanded_dirs: HashMap<String, HashSet<String>>,

    /// 目录技术栈探测缓存(`src/store.ts:708` 的 `dirKinds`)。
    /// key = 目录路径**原样**;`None` = 已探测但识别不出(**不再重探**)。
    /// 项目根与文件树里的子工程目录共用这一份。
    dir_kinds: HashMap<String, Option<ProjectKind>>,
    /// 在途探测(`useProjectKinds.ts` 那个模块级 `pending`)。
    /// **不是可订阅状态**,只为去重 —— 变化不 notify。
    dir_kinds_pending: HashSet<String>,

    /// 已退出的 PTY(`src/store.ts:660` 的 `exitedPtyIds`,`pty-exit` 登记)。
    /// 悬停缩略图据此画「已断开」遮罩;远程 pane 的重连覆盖层随 #28。
    /// **纯运行时,不落盘**;pane 一没跟着没(见 [`Self::dispose_terminal`])。
    exited_ptys: HashSet<u32>,

    /// 完成队列(未读集合 + 完成序号),对应旧版的 unreadDonePaneIds / aiDoneOrder。
    done: DoneTracker,
    /// 主窗口是否聚焦。聚焦时完成的任务用户正看着,不计入「未读完成」。
    window_focused: bool,

    /// 无 GPUI 的结构化 GUI Agent Session 服务运行时（Codex 池化 + Claude stream-json）。
    agent_manager: Arc<AgentSessionManager>,
    /// 最近一次打开 GUI 会话用的驱动（纯运行时，供 `Ctrl+Shift+N` 优先沿用）。
    last_gui_driver: Option<mt_app_core::agent_session::AgentDriverKind>,
    /// 已打开 GUI 会话的轻量摘要表（零分配服务于标题、状态同步与去重）。
    agent_summaries: HashMap<AgentSessionId, AgentTabSummary>,
    /// 已打开 GUI 会话的视图实体表（与 `terminals` 同级：拖放/分屏/最大化时不重建视图）。
    agent_views: HashMap<AgentSessionId, Entity<AgentSessionView>>,
    /// GUI 会话视图的焦点事件订阅，与 `agent_views` 同生命周期。
    agent_subs: HashMap<AgentSessionId, Subscription>,
    /// GUI 会话的 SSH 交互浮层（第一条记录到达时才建，见 `crate::ssh_activity`）。不挂在会话
    /// 视图上：后台项目里没显示过的会话也可能在跑 SSH 命令，视图还没建，记录不能丢。
    agent_ssh_activity: HashMap<AgentSessionId, Entity<crate::ssh_activity::SshActivityView>>,
    /// App 级事件泵：持续把 `AgentSessionManager` 事件送回 `AppStore` 与提醒中心。
    _agent_event_pump: Task<()>,
    /// 哪些 GUI 会话正显示着变了就重推提示建议的读者（[`Self::sync_prompt_suggestion_readers`]）。
    _agent_readers_sub: Subscription,

    /// 防抖保存的代号:只有最后一次排上的任务才真写盘。
    save_generation: u64,
    _save_task: Option<Task<()>>,
}

impl AppStore {
    /// 装配 store:接过配置 → 恢复各项目布局(不起 PTY,PTY 在首次显示时懒起)。
    ///
    /// `loaded` 是调用方对 `config_store` 做的那次
    /// [`ConfigStore::load_without_backup`](mt_config::ConfigStore::load_without_backup)
    /// 的结果(首帧前只读一遍配置,见 `main.rs`)。加载成功时这一代库备份交给配置
    /// 写线程当第一件活做,见 [`ConfigWriter::spawn`]。
    pub fn new(
        config_store: Arc<ConfigStore>,
        loaded: anyhow::Result<LoadedConfig>,
        ai: AiBridge,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::assemble(config_store, loaded, ai, open_layout_store, cx)
    }

    /// Keep initialization identical while allowing tests to exclude user persistence.
    fn assemble(
        config_store: Arc<ConfigStore>,
        loaded: anyhow::Result<LoadedConfig>,
        ai: AiBridge,
        open_layout: impl FnOnce(&AppConfig, bool) -> Result<Arc<mt_layout::LayoutStore>, String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let (mut config, token, config_error) = match loaded {
            Ok(loaded) => (loaded.config, loaded.token, None),
            Err(err) => {
                // 加载失败**绝不**伪装成空配置:令牌留 0,后续所有保存都会被自己挡下,
                // 免得一次读盘故障把用户的项目列表清空(旧版同一条红线)。
                // 详情留给首帧之后的提示框(`ReadOnlyState`),不能只进 stderr。
                tracing::error!("[store] 配置加载失败({err:#}),本次以只读模式运行");
                (AppConfig::default(), 0, Some(format!("{err:#}")))
            }
        };
        config.clear_invalid_remote_git_permissions();
        crate::git::backend::sync_remote_git_permissions(&config);
        // 会话记录的扫描范围要赶在任何扫描之前就位(历史面板、用量同步、中转的会话
        // 列表请求都在这之后才起);只读模式下 config 是默认值 = 全扫
        mt_ai::scan_scope::set_scan_scope(prefs::scan_scope_of(&config));

        // 布局库:开库 →(首次)从 config.json 灌一次 → 把库里的值覆盖回
        // `config` 的对应字段。**覆盖这一步是整个改造的支点** —— 各处 getter
        // 照旧读 `self.config.*`(它现在是内存缓存),只有落盘那一步改了道。
        // 配置加载失败(token=0)时不迁移、也不对账删行:那份 config 是空默认值,
        // 灌进去等于拿一份伪造的空布局把用户真实的布局盖掉(对账同理,见
        // `apply_layout_db`)。
        let (layout_store, layout_error) = match open_layout(&config, token != 0) {
            Ok(store) => (Some(store), None),
            Err(err) => (None, Some(err)),
        };
        let applied_layout = layout_store
            .as_ref()
            .map(|store| apply_layout_db(store, &mut config, token != 0))
            .unwrap_or_default();

        let mut project_states = HashMap::new();
        let mut expanded_dirs = HashMap::new();
        for project in &config.projects {
            let mut state = ProjectState::new();
            if let Some(saved) = &project.saved_layout {
                let (panels, active) = persist::restore_layout(saved, &config);
                state.panels = panels;
                state.active_panel_id = active;
            }
            project_states.insert(project.id.clone(), state);
            expanded_dirs.insert(
                project.id.clone(),
                project.expanded_dirs.iter().cloned().collect(),
            );
        }

        let active_project_id = config
            .last_active_project_id
            .clone()
            .filter(|id| project_states.contains_key(id))
            .or_else(|| config.projects.first().map(|p| p.id.clone()));

        // 配置落盘搬去后台线程之后,退出前必须有人把队列排干。挂在这里而不是
        // `main.rs`:`AppStore` 是配置写入的唯一入口,排干义务跟着它走才不会
        // 因为壳那边改动漏掉。
        //
        // 时序靠 gpui 的 `App::shutdown` 兜住 —— 它**先把所有退出观察者的函数体
        // 跑完**(`main.rs` 那个在函数体里补的最后一次 `save_config_now()` 于是
        // 已经入队),**再**统一 await 收上来的 future。所以本观察者虽然注册得更
        // 早,轮到它的 future 被 poll 时看到的已是最终队列。
        // 加载失败(令牌 0)时不备份:与原来 `load()` 失败就走不到备份那一步同口径
        let (config_writer, mut save_failures) =
            ConfigWriter::spawn(config_store.clone(), token != 0);
        let config_drain = config_writer.drain_handle();
        let layout_writer = layout_store.map(LayoutWriter::spawn);
        let layout_drain = layout_writer.as_ref().map(LayoutWriter::drain_handle);
        // 后台写盘失败 → 主线程推 toast(写线程里不碰 GPUI,经 channel 回来)。
        // 盘满 / 杀软锁库会让之后每一次保存都失败,同类 60s 内只提示一次。
        // ⚠️ toast 层画在弹窗遮罩之下:失败恰好发生在弹窗开着时这条会被挡住,
        // 等 60s 窗口过了、再有保存失败时才会重新冒出来。
        let save_failure_pump = cx.spawn(async move |_, cx| {
            let mut throttle = config_writer::FailureThrottle::default();
            while let Some(failure) = save_failures.next().await {
                if throttle.admit(failure.kind, Instant::now()) {
                    cx.update(|cx| crate::toast::push_config_save_failure(&failure.detail, cx));
                }
            }
        });
        // 显式走 `App::on_app_quit` 而不是 `Context::on_app_quit`:排干不需要
        // `&mut AppStore`,而后者会在退出那一刻回头 `update` 本实体 —— 平白多一
        // 条「实体还在不在」的依赖。
        App::on_app_quit(cx, move |_cx| {
            let config_drain = config_drain.clone();
            let layout_drain = layout_drain.clone();
            async move {
                config_drain.drain();
                if let Some(layout_drain) = layout_drain {
                    layout_drain.drain();
                }
            }
        })
        .detach();

        // 初始化无 GPUI 的 GUI Agent Session 管理器：测试/只读模式（token==0）走内存库，不碰磁盘。
        let agent_manager = if token == 0 {
            AgentSessionManager::open_in_memory_shared(DriverBinaryConfig::default())
        } else {
            let data_dir = crate::app_data_dir();
            AgentSessionManager::open(&data_dir, DriverBinaryConfig::default())
        };
        agent_manager.set_prompt_suggestions(config.resolved_chat_prompt_suggestions());

        let mut agent_event_rx = agent_manager.take_event_receiver();
        let agent_event_pump = cx.spawn(async move |this, cx| {
            let Some(rx) = agent_event_rx.as_mut() else {
                return;
            };
            while let Some(ev) = rx.recv().await {
                let alert = this
                    .update(cx, |store, cx| store.apply_agent_manager_event(ev, cx))
                    .ok()
                    .flatten();
                if let Some(alert) = alert {
                    cx.update(|cx| crate::notify::deliver_app_alert(alert, cx));
                }
            }
        });

        // 提示建议只给正显示着的会话生成：布局 / 活动项目 / 会话页签一变就重推读者
        let agent_readers_sub = cx.subscribe_self(|store: &mut Self, event: &StoreEvent, _cx| {
            if event.touches_agent_readers() {
                store.sync_prompt_suggestion_readers();
            }
        });

        let mut store = Self {
            config,
            token,
            read_only: ReadOnlyState {
                config_error,
                layout_error,
            },
            config_store,
            config_writer,
            _save_failure_pump: save_failure_pump,
            layout_writer,
            window_geometry: applied_layout.window_geometry,
            // 缺省展开:面板是发现型入口,收着的话没人知道它存在
            terminals_panel_visible: applied_layout.terminals_panel_visible.unwrap_or(true),
            // 缺省展开:保持默认同时露出项目与文件块
            file_tree_collapsed: applied_layout.file_tree_collapsed.unwrap_or(false),
            git_detail_width: applied_layout.git_detail_width,
            layout_dirty_projects: HashSet::new(),
            layout_globals_dirty: false,
            layout_save_generation: 0,
            _layout_save_task: None,
            project_mru: active_project_id.iter().cloned().collect(),
            active_project_id,
            project_states,
            sessions: HashMap::new(),
            session_pumps: HashMap::new(),
            terminals: HashMap::new(),
            terminal_focus: HashMap::new(),
            pane_subs: HashMap::new(),
            focused_pane_id: None,
            mobile_relay_status: None,
            markers_by_pty: HashMap::new(),
            marker_cursor: HashMap::new(),
            pending_forks: HashMap::new(),
            ai_cwds: HashMap::new(),
            linked_front: HashMap::new(),
            linked_host_ids: Default::default(),
            subagents: BTreeMap::new(),
            open_subagents: Vec::new(),
            next_pty_id: 1,
            ai,
            // 真正的配色在 `apply_theme_from_config` 里装配(要 `&mut App` 取系统
            // 外观 / 装 gpui-component 主题层),这里先给个能跑的初值
            terminal_theme: TerminalTheme::default(),
            background_art: None,
            expanded_dirs,
            dir_kinds: HashMap::new(),
            dir_kinds_pending: HashSet::new(),
            exited_ptys: HashSet::new(),
            done: DoneTracker::default(),
            window_focused: true,
            agent_manager,
            last_gui_driver: None,
            agent_summaries: HashMap::new(),
            agent_views: HashMap::new(),
            agent_subs: HashMap::new(),
            agent_ssh_activity: HashMap::new(),
            _agent_event_pump: agent_event_pump,
            _agent_readers_sub: agent_readers_sub,
            save_generation: 0,
            _save_task: None,
        };
        store.sync_agent_summaries();
        store.reconcile_agent_panes_on_startup();
        store.sync_prompt_suggestion_readers();
        store
    }

    /// Real UI model with inert AI and no user filesystem, network, or PTY startup.
    /// Token zero disables writes and backups; the isolated paths are never created.
    #[cfg(test)]
    pub(crate) fn git_test_store(config: AppConfig, cx: &mut Context<Self>) -> Self {
        static NEXT_FIXTURE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let sequence = NEXT_FIXTURE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let data_dir = std::env::temp_dir().join(format!(
            "mini-term-git-ui-test-{}-{sequence}",
            std::process::id(),
        ));
        let config_store = Arc::new(ConfigStore::at(data_dir.join("config.json")));
        let ai = AiBridge::for_git_test(data_dir);
        Self::assemble(
            config_store,
            Ok(LoadedConfig { config, token: 0 }),
            ai,
            |_, _| Err("Git UI test fixture disables layout persistence".into()),
            cx,
        )
    }

    #[cfg(test)]
    pub(crate) fn set_test_layout(
        &mut self,
        project_id: &str,
        layout: crate::tree::SplitNode,
        cx: &mut Context<Self>,
    ) {
        use self::events::StoreChanged as _;
        let panel = crate::tree::ProjectPanel::new(layout);
        let state = self
            .project_states
            .entry(project_id.to_string())
            .or_default();
        state.active_panel_id = Some(panel.id.clone());
        state.panels = vec![panel];
        cx.changed(StoreEvent::LayoutChanged);
    }

    // === 全局取用 ===

    pub fn set_global(store: Entity<AppStore>, cx: &mut App) {
        // 配置读出来了:把「启用动画」总开关同步进两道闸(启动时 `motion::install`
        // 还只按缺省「开」写过一遍)
        let animations = store.read(cx).config.terminal_animations.unwrap_or(true);
        crate::motion::sync_switch(animations, cx);
        cx.set_global(GlobalStore(store));
    }

    pub fn global(cx: &App) -> Entity<AppStore> {
        cx.global::<GlobalStore>().0.clone()
    }

    /// 同 [`Self::global`],还没装上(只在不建整个应用的视图单测里)时 `None`,不 panic。
    pub fn try_global(cx: &App) -> Option<Entity<AppStore>> {
        cx.try_global::<GlobalStore>().map(|store| store.0.clone())
    }

    // === 只读访问 ===

    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    /// 启动时持久化层降级了没有(配置只读 / 布局不落盘)与原因。
    pub fn read_only_state(&self) -> &ReadOnlyState {
        &self.read_only
    }

    pub fn projects(&self) -> &[ProjectConfig] {
        &self.config.projects
    }

    pub fn project(&self, id: &str) -> Option<&ProjectConfig> {
        self.config.projects.iter().find(|p| p.id == id)
    }

    pub fn project_state(&self, id: &str) -> Option<&ProjectState> {
        self.project_states.get(id)
    }

    pub fn active_project(&self) -> Option<&ProjectConfig> {
        self.active_project_id.as_deref().and_then(|id| self.project(id))
    }

    /// 项目的最近使用序,最近激活的在前(见字段注释)。只含本次运行里激活过的项目。
    pub fn recent_projects(&self) -> &[String] {
        &self.project_mru
    }

    pub fn active_layout(&self) -> Option<&SplitNode> {
        self.active_project_id
            .as_deref()
            .and_then(|id| self.project_states.get(id))
            .and_then(|s| s.active_layout())
    }

    /// 获取指定 ptyId 对应的无 GPUI 后端终端会话。
    pub fn session(&self, pty_id: u32) -> Option<Arc<TerminalSession>> {
        self.sessions.get(&pty_id).cloned()
    }

    pub fn terminal(&self, pty_id: u32) -> Option<&Entity<TerminalPane>> {
        self.terminals.get(&pty_id)
    }

    /// 某个 pane 的终端视图(pane 属于哪个项目都行)。
    pub fn terminal_of_pane(&self, pane_id: &str) -> Option<&Entity<TerminalPane>> {
        let pty_id = self
            .project_states
            .values()
            .find_map(|state| state.pane(pane_id))?
            .pty_id?;
        self.terminal(pty_id)
    }

    /// 进程退出时终止全部后端终端会话与 GUI Agent 会话，避免残留子进程或 SSH 连接。
    pub fn shutdown_all_sessions(&mut self) {
        self.session_pumps.clear();
        for (_, session) in self.sessions.drain() {
            session.shutdown();
        }
        self.agent_manager.shutdown_all();
    }

    /// 这个 PTY 已经退出了吗(`exitedPtyIds.has`)。
    pub fn is_pty_exited(&self, pty_id: u32) -> bool {
        self.exited_ptys.contains(&pty_id)
    }
}
