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
//!  ├─ reopen.rs   已关闭终端栈与「重新打开已关闭的终端」(纯逻辑与单测同住)
//!  └─ pure.rs     无 `self` 的纯函数与它们的类型,连同全部单测
//! ```
//!
//! `AppStore` 的字段一律私有,子模块靠「私有项对后代模块可见」直接读写 ——
//! 拆分没有放宽任何字段的可见性。

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use futures::StreamExt as _;
use gpui::{App, Context, Entity, Global, Subscription, Task};
use mt_config::{AppConfig, ConfigStore, LoadedConfig, ProjectConfig};
use mt_project::project_kind::ProjectKind;
use mt_relay::MobileRelayStatusPayload;
use mt_ui::theme_bridge::BackgroundArt;
use mt_ui::TerminalTheme;

use crate::ai::AiBridge;
use crate::markers::AiMarker;
use crate::notify::{AlertPlan, DoneTracker};
use crate::pane::TerminalPane;
use crate::persist;
use crate::tree::{PaneState, ProjectPanel, SplitNode, StatusLight};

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

pub(crate) use mt_app_core::{config_writer, layout_writer};

use config_writer::ConfigWriter;
use layout_writer::LayoutWriter;

pub use events::{ConfigSection, StoreEvent};
pub use layout::{GIT_DETAIL_MAX_WIDTH, GIT_DETAIL_MIN_WIDTH, RIGHT_DRAWER_MIN_WIDTH};
pub use projects::worktree_dismiss_key;
pub use ssh::SshSaveError;

// 纯函数与它们的类型原本就住在 store.rs 顶层;拆进 `pure` 后原样再导出,
// `crate::store::Xxx` 这条对外路径一字不变(全仓其它文件零改动的前提)。
pub use pure::*;

/// 单个项目的运行时状态(对应 `types.ts` 的 `ProjectState`)。
pub struct ProjectState {
    /// 项目级终端面板列表(空 = 还没有终端,渲染空态)。每个面板自带一整棵
    /// 分屏树,终端区只渲染活动面板那棵;其余面板的 PTY 照常在后台跑。
    pub panels: Vec<ProjectPanel>,
    /// 活动面板 id。列表非空时恒有效([`Self::active_panel`] 兜底取第一个)。
    pub active_panel_id: Option<String>,
    // 项目级聚合状态**不再缓存**:读的时候由 [`Self::highest_light`] 现算
    // (全部面板、error > attention > ai-working > ai-idle > idle)。原先那个 `status`
    // 字段有五处写入、三处读取,漏一处写就是「项目行的灯不跟着变」—— 补 PTY 时把
    // 起不来的 pane 标成 error 那条路就漏了。现算的代价是遍历该项目的 pane,
    // 最热的读点(根视图每帧的 `global_ai_light`)也只是几十次比较。
    /// 非激活项目里有 AI 任务完成 —— 项目行上的提示点。
    pub needs_attention: bool,
    /// 双击最大化的 pane:终端区只渲染它所在的那个叶子。
    ///
    /// **纯运行时,不落盘**(`types.ts::ProjectState.maximizedPaneId` 同样不进
    /// `savedLayout`,`persist.rs` 里一个字都不该出现它)。语义是「哪个 pane 被
    /// 铺满了」而不是「哪个叶子」—— 同组内切 tab 仍然保持最大化,与原版一致。
    /// 只对活动面板有意义,切面板时清掉。
    pub maximized_pane_id: Option<String>,
    /// 「重新打开已关闭的终端」的已关闭栈(栈顶在末尾,上限见 [`reopen::CLOSED_PANES_LIMIT`])。
    ///
    /// **纯运行时,不落盘**。挂在项目状态上而不是另开一张表:移除项目时整项
    /// `project_states.remove` 掉,栈跟着没,不必另记一处清理。
    pub closed_panes: Vec<reopen::ClosedPane>,
    /// 这个项目上次聚焦的 pane。`AppStore::focused_pane_id` 是全局的一份,切到别的项目
    /// 再切回来时它指着别处 —— 「当前该操作哪个 pane」靠这一档接住(见
    /// [`SplitNode::target_pane`])。**纯运行时,不落盘**。
    pub last_focused_pane_id: Option<String>,
}

impl ProjectState {
    fn new() -> Self {
        Self {
            panels: Vec::new(),
            active_panel_id: None,
            needs_attention: false,
            maximized_pane_id: None,
            closed_panes: Vec::new(),
            last_focused_pane_id: None,
        }
    }

    // ── 面板访问 ──────────────────────────────────────────────
    //
    // 调用侧的两类语义在这里分流:围绕**看得见的那棵树**的操作
    // (渲染/切 tab/分屏/最大化)走 `active_*`;按 id / pty 找 pane 的操作
    // (状态回报/改名/移动端写入/关闭)跨全部面板 —— pane id 与 pty id
    // 全局唯一,漏了后台面板就是「后台 AI 的状态灯永远不亮」这类静默 bug。

    /// 活动面板。`active_panel_id` 失配/缺失时兜底取第一个 —— 恢复期/关面板的
    /// 中间态不该让整个终端区渲染成空白。
    pub fn active_panel(&self) -> Option<&ProjectPanel> {
        self.active_panel_id
            .as_deref()
            .and_then(|id| self.panels.iter().find(|p| p.id == id))
            .or_else(|| self.panels.first())
    }

    pub fn active_layout(&self) -> Option<&SplitNode> {
        self.active_panel().map(|p| &p.layout)
    }

    pub fn active_layout_mut(&mut self) -> Option<&mut SplitNode> {
        let id = self.active_panel()?.id.clone();
        self.panels
            .iter_mut()
            .find(|p| p.id == id)
            .map(|p| &mut p.layout)
    }

    /// 活动面板在列表里的下标(落盘的 `activeTabIndex`)。
    pub fn active_panel_index(&self) -> usize {
        self.active_panel()
            .and_then(|active| self.panels.iter().position(|p| p.id == active.id))
            .unwrap_or(0)
    }

    pub fn panel_mut(&mut self, panel_id: &str) -> Option<&mut ProjectPanel> {
        self.panels.iter_mut().find(|p| p.id == panel_id)
    }

    /// 全部面板的树,面板序。
    pub fn layouts(&self) -> impl Iterator<Item = &SplitNode> {
        self.panels.iter().map(|p| &p.layout)
    }

    pub fn layouts_mut(&mut self) -> impl Iterator<Item = &mut SplitNode> {
        self.panels.iter_mut().map(|p| &mut p.layout)
    }

    /// 持有该 pane 的面板 id(跨全部面板)。
    pub fn panel_id_of_pane(&self, pane_id: &str) -> Option<&str> {
        self.panels
            .iter()
            .find(|p| p.layout.pane(pane_id).is_some())
            .map(|p| p.id.as_str())
    }

    pub fn layout_of_pane(&self, pane_id: &str) -> Option<&SplitNode> {
        self.layouts().find(|l| l.pane(pane_id).is_some())
    }

    pub fn layout_of_pane_mut(&mut self, pane_id: &str) -> Option<&mut SplitNode> {
        self.panels
            .iter_mut()
            .map(|p| &mut p.layout)
            .find(|l| l.pane(pane_id).is_some())
    }

    /// 按 pane id 找(跨全部面板)。
    pub fn pane(&self, pane_id: &str) -> Option<&PaneState> {
        self.layouts().find_map(|l| l.pane(pane_id))
    }

    pub fn pane_mut(&mut self, pane_id: &str) -> Option<&mut PaneState> {
        self.panels
            .iter_mut()
            .find_map(|p| p.layout.pane_mut(pane_id))
    }

    pub fn pane_by_pty_mut(&mut self, pty_id: u32) -> Option<&mut PaneState> {
        self.panels
            .iter_mut()
            .find_map(|p| p.layout.pane_by_pty_mut(pty_id))
    }

    /// 全部面板的全部 pane,面板序 × 树内 DFS 序。
    pub fn all_panes(&self) -> Vec<&PaneState> {
        self.layouts().flat_map(|l| l.panes()).collect()
    }

    pub fn pty_ids(&self) -> Vec<u32> {
        self.layouts().flat_map(|l| l.pty_ids()).collect()
    }

    /// 跨全部面板的聚合显示档位(含第五档 attention,见 [`StatusLight`])。
    pub fn highest_light(&self) -> StatusLight {
        self.layouts()
            .map(SplitNode::highest_light)
            .max()
            .unwrap_or_default()
    }

    /// [`Self::highest_light`] 的逐 pane 映射版(见 [`SplitNode::highest_light_by`])。
    pub fn highest_light_by(&self, map: fn(StatusLight) -> StatusLight) -> StatusLight {
        self.layouts()
            .map(|l| l.highest_light_by(map))
            .max()
            .unwrap_or_default()
    }

    /// 跨全部面板查找是否存在右键「SSH 连接」已连上的活 pane,返回 `(pane_id, 连接名)`。
    pub fn ssh_connected_pane(&self) -> Option<(&str, &str)> {
        self.layouts().find_map(SplitNode::ssh_connected_pane)
    }

    /// 跨全部面板查找是否存在右键「SSH 连接」已连上的活 pane(用于项目列表次级状态灯)。
    pub fn ssh_connected(&self) -> Option<&str> {
        self.ssh_connected_pane().map(|(_, name)| name)
    }

    /// 按节点 id 找叶子/split(跨全部面板;节点 id 全局唯一)。
    pub fn node(&self, node_id: &str) -> Option<&SplitNode> {
        self.layouts().find_map(|l| l.node(node_id))
    }

    pub fn node_mut(&mut self, node_id: &str) -> Option<&mut SplitNode> {
        self.panels
            .iter_mut()
            .find_map(|p| p.layout.node_mut(node_id))
    }

    /// 持有该 pane 的叶子(跨全部面板)。
    pub fn leaf_of_pane(&self, pane_id: &str) -> Option<&SplitNode> {
        self.layouts().find_map(|l| l.leaf_of_pane(pane_id))
    }

    /// 把 pane 从它所在的面板里摘掉;面板随最后一个 pane 一起消失,
    /// 活动指针挪到邻位(原下标处的右邻,没有则末位)。
    pub fn remove_pane(&mut self, pane_id: &str) {
        let Some(idx) = self
            .panels
            .iter()
            .position(|p| p.layout.pane(pane_id).is_some())
        else {
            return;
        };
        let ProjectPanel {
            id,
            custom_title,
            layout,
        } = self.panels.remove(idx);
        match layout.remove_pane(pane_id) {
            Some(layout) => self.panels.insert(
                idx,
                ProjectPanel {
                    id,
                    custom_title,
                    layout,
                },
            ),
            None => {
                if self.active_panel_id.as_deref() == Some(id.as_str()) {
                    self.active_panel_id = self
                        .panels
                        .get(idx)
                        .or_else(|| self.panels.last())
                        .map(|p| p.id.clone());
                }
            }
        }
    }
}

struct GlobalStore(Entity<AppStore>);
impl Global for GlobalStore {}

/// 用量面板的六个偏好(对应旧版那六个 localStorage 键)。
///
/// 一把传是为了只触发一次 500ms 去抖写盘 —— 连点分段控件不该连写六次。
/// 取值合法性由面板侧的白名单/正则保证,store 只负责搬运。
pub struct UsagePrefs {
    pub scope: String,
    pub range: String,
    /// 项目**原始路径**;`None` = 整机。
    pub project: Option<String>,
    pub auto_refresh: u32,
    pub custom_from: String,
    pub custom_to: String,
    /// 「请求日志」可见列 key 列表;`None` = 沿用默认列集。
    pub log_columns: Option<Vec<String>>,
}

/// 一次「关联 SSH」保存的结果(`SshAssocModal.tsx::handleSave` 收尾那一段
/// 要的全部素材)。由 [`AppStore::apply_ssh_assoc`] 返回。
pub struct SshAssocOutcome {
    /// 保存后该项目是否处于「已启用 SSH 工具」状态。
    pub enabled: bool,
    /// 保存**之前**是否已启用 —— 三条提示文案(启用/更新/停用)靠它分档。
    pub was_enabled: bool,
    /// 有效配置没变(幂等 reconcile / 存量迁移):落盘即可,**不弹提示**。
    pub silent: bool,
    /// 本次范围里的连接数与连接总数 —— 提示文案里的 `scopeAll` / `scopeSubset`。
    /// `scope_len` 数的是此刻实际可见的(单勾 ∪ 整组关联分组里的成员)。
    pub scope_len: usize,
    pub total_len: usize,
    /// 整组关联的分组数。非零时提示文案补一句「组内后续新增的连接也自动可用」。
    pub group_count: usize,
    /// 启用时的项目能力令牌(已由 [`AppStore::set_project_ssh_assoc`] 落盘,
    /// 这里带回只为调用方需要时展示/排查)。
    pub project_token: Option<String>,
    /// 本实例的数据目录不是 sidecar 读的那个(dev 实例):注册器的一切文件改动都跳过了,
    /// 关联只存进本实例配置(见 `mt_ai::ssh_registry::projection_reaches_sidecar`)。
    /// 为 true 时提示框补一句说明,且不走静默。
    pub registry_skipped: bool,
    /// 更新范围(之前已启用)时本机没有 mt-ssh-cli、`ssh-tools` 扩展又没下载成:范围照存
    /// (安全边界永远以用户最新的选择为准),SKILL.md 一个没动;这里是本地化的失败原因,
    /// 提示框据此补一句、且不走静默。首次启用遇到同样的情况是整步失败(`Err`),不会到这里。
    pub cli_missing: Option<String>,
    /// 注册器返回的中文提示(与装机版一字不差,不走 mt-i18n)。
    /// ⚠️ **当前没有读者**,与原版一致:`EnableSshToolsResult` 也带 `message`,
    /// 而 `SshAssocModal.tsx` 只取 `projectToken` —— 提示文案是弹窗自己按
    /// 启用/更新/停用三档拼的,注册器那句只进日志面。字段留着是为了不丢
    /// 服务层的返回信息(要排查「注册器到底做了什么」时它是唯一线索)。
    #[allow(dead_code)]
    pub message: String,
}

/// 一次 AI 事件算出来的提醒动作 + 播报所需的上下文。
///
/// 提示音与任务栏闪烁要碰 `Window`(拿 HWND),而 AI 事件是从后台 channel 泵进来的
/// —— store 只算「该做什么」,真正执行留给持有 window 的 [`crate::Workspace`]。
pub struct PendingAlert {
    pub plan: AlertPlan,
    pub project_id: String,
    pub project_name: String,
    /// 自定义提示音路径(`config.aiCompletionSoundPath`)。
    pub sound_path: Option<String>,
    /// 要推的远程通知(`plan.remote` 有值时由 store 拼好:配置快照 + 文案 + 手机端链接)。
    pub remote: Option<crate::remote_notify::RemoteAlert>,
}

/// 启动时持久化层的降级:本次运行哪些改动存不下来,以及原因。
///
/// 两种降级都**不拦着用**(本仓红线:存不下也照常让用),但必须让用户知道 ——
/// 此前只在 stderr 留一行,用户照常改了一整天,重启后全没了,事前毫无征兆。
/// 首帧之后由 `main.rs` 据此弹一次提示框(见 [`Self::dialog_message`])。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReadOnlyState {
    /// 配置加载失败:令牌留 0,之后每一次配置保存都被自己挡下(见
    /// [`AppStore::save_config_now`])。值是错误详情。
    pub config_error: Option<String>,
    /// 布局库打不开 / 迁移失败:布局只在内存里活着,退出即忘。值是错误详情。
    pub layout_error: Option<String>,
}

impl ReadOnlyState {
    /// 有没有哪一路存不下来。
    pub fn is_degraded(&self) -> bool {
        self.config_error.is_some() || self.layout_error.is_some()
    }

    /// 启动提示框的正文;没有降级返回 `None`。两路都坏时两段依次排开。
    pub fn dialog_message(&self) -> Option<String> {
        if !self.is_degraded() {
            return None;
        }
        let mut parts = Vec::new();
        if let Some(detail) = &self.config_error {
            parts.push(crate::i18n::tr!("app", "configLoadFailed", detail = detail));
        }
        if let Some(detail) = &self.layout_error {
            parts.push(crate::i18n::tr!("app", "layoutLoadFailed", detail = detail));
        }
        Some(parts.join("\n\n"))
    }
}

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
    /// ptyId → 终端视图。pane 只在树里存 id,视图挂这里(旧版 terminalCache)。
    terminals: HashMap<u32, Entity<TerminalPane>>,
    /// 每个终端的焦点句柄(弱引用,与 `terminals` 同增同删)。「键盘焦点在哪个终端里」靠它
    /// 判 —— 去 `read` 终端实体不行:关闭入口可能正跑在某个终端自己的 update 里(退出条上的
    /// 「关闭」),再读它就是 gpui 的二次租借 panic。弱引用:不替已关掉的终端续命焦点句柄。
    terminal_focus: HashMap<u32, gpui::WeakFocusHandle>,
    /// 每个 pane 的退出订阅,与 terminals 同生命周期。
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

    /// 防抖保存的代号:只有最后一次排上的任务才真写盘。
    save_generation: u64,
    _save_task: Option<Task<()>>,
}

/// 开布局库,顺带跑一次「从 config.json 迁入」。
///
/// 返回 `Err(错误详情)` 的三种情形都按同一档降级处理:**布局本次不落盘**,界面
/// 照常用,详情进 [`ReadOnlyState::layout_error`] 由启动提示框告知用户。
/// 其中迁移失败也返回 `Err` 是刻意的 —— 让本次继续走内存里那份、下次启动重试,
/// 比拿一份半截数据把用户的布局盖掉强。
fn open_layout_store(
    config: &AppConfig,
    may_migrate: bool,
) -> Result<Arc<mt_layout::LayoutStore>, String> {
    let dir = match mt_config::active_data_dir() {
        Ok(dir) => dir,
        Err(err) => {
            tracing::warn!("[layout] 定位数据目录失败({err:#}),本次布局不落盘");
            return Err(format!("{err:#}"));
        }
    };
    let store = match mt_layout::LayoutStore::open_at(&dir) {
        Ok(store) => store,
        Err(err) => {
            tracing::error!("[layout] 布局库打不开({err:#}),本次布局不落盘");
            return Err(format!("{err:#}"));
        }
    };
    if may_migrate && store.needs_config_migration() {
        let fallback = layout_migration_fallback(config, &dir);
        let source = fallback.as_ref().unwrap_or(config);
        match store.migrate_from_config(source) {
            Ok(n) => tracing::info!(
                "[layout] 已迁入 {n} 个项目的布局 → {}",
                store.path().display()
            ),
            Err(err) => {
                tracing::error!("[layout] 布局迁移失败({err:#}),本次布局不落盘");
                return Err(format!("{err:#}"));
            }
        }
    }
    Ok(Arc::new(store))
}

/// 布局迁移的**兜底数据源**:`{dir}/config.json.pre-sqlite`(配置搬进 config.db
/// 时留下的完整旧配置存档)。
///
/// 为什么需要它:配置迁移一完成,`config.json` 就被覆盖成只剩 SSH 的投影,而
/// `savedLayout` 此后只活在「内存里这一份 AppConfig」上。要是布局迁移偏偏在那一次
/// 失败(盘满 / 库被占用),下次启动的 config 是从 config.db 读的、`savedLayout`
/// 全是 `None` —— 重试也只会迁出一片空白,旧布局**永久丢失**。
///
/// 只在「传进来的 config 一个布局都没有」时才回退去读存档:正常首启走内存那份
/// (更新、且不必读盘);第二次以后 `needs_config_migration()` 已是 false,根本
/// 到不了这里。
fn layout_migration_fallback(config: &AppConfig, dir: &Path) -> Option<AppConfig> {
    if config.projects.iter().any(|p| p.saved_layout.is_some()) {
        return None;
    }
    let archive = dir.join("config.json.pre-sqlite");
    let archived = mt_config::read_config_from(&archive).ok().flatten()?;
    if !archived.projects.iter().any(|p| p.saved_layout.is_some()) {
        return None;
    }
    tracing::info!(
        "[layout] 内存里的配置已无 savedLayout,改从存档迁移: {}",
        archive.display()
    );
    Some(archived)
}

/// 把库里的布局覆盖进 `config` 的对应字段(内存缓存),并清掉已删项目的残行。
///
/// 库里**没有**的全局项保持 config 里的值不动:`None` 的语义是「这个键没存过」,
/// 不是「用户把它设成了默认值」。项目级则相反 —— 逐个赋值(含赋 `None`),
/// 库才是唯一真相:用户把某项目的终端关光了,config.json 里的残留不该复活。
///
/// 返回窗口几何、终端列表竖条显隐与提交详情栏宽度(config 里没有它们的位置 —— 都是
/// GPUI 版新加的能力,只住在 `layout.db` 与 `AppStore` 的字段上,由调用方单独接住)。
///
/// `config_loaded = false`(配置加载失败、手上是空默认值)时**不对账**:拿一份
/// 没有项目的配置去 `retain_projects`,会把布局库里全部项目行当无主行删光 ——
/// 等下次配置恢复,项目回来了、分屏树全没了。只读模式下布局库只读不删。
fn apply_layout_db(
    store: &mt_layout::LayoutStore,
    config: &mut AppConfig,
    config_loaded: bool,
) -> (Option<mt_layout::WindowGeometry>, Option<bool>, Option<f64>) {
    let globals = store.load_globals();
    if globals.layout_sizes.is_some() {
        config.layout_sizes = globals.layout_sizes;
    }
    if globals.middle_column_sizes.is_some() {
        config.middle_column_sizes = globals.middle_column_sizes;
    }
    if let Some(visible) = globals.middle_column_visible {
        config.middle_column_visible = visible;
    }
    if globals.right_drawer_width.is_some() {
        config.right_drawer_width = globals.right_drawer_width;
    }

    let mut layouts = store.load_project_layouts();
    for project in config.projects.iter_mut() {
        project.saved_layout = layouts.remove(&project.id);
    }
    // 对一次账:删项目那条路径漏调也不会攒出无主行(项目 id 不复用)。
    if config_loaded {
        let live: HashSet<String> = config.projects.iter().map(|p| p.id.clone()).collect();
        if let Err(err) = store.retain_projects(&live) {
            tracing::warn!("[layout] 清理无主项目行失败: {err:#}");
        }
    }

    // 明显不可用的几何(尺寸为 0、NaN、小得放不下内容)当没存过 —— 让开窗
    // 那一步回落默认居中窗口,而不是开出一条缝。
    (
        globals.window.filter(|geo| geo.is_sane()),
        globals.terminals_panel_visible,
        globals.git_detail_width.filter(|w| w.is_finite()),
    )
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
        let (window_geometry, terminals_panel_visible, git_detail_width) = layout_store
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

        Self {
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
            window_geometry,
            // 缺省展开:面板是发现型入口,收着的话没人知道它存在
            terminals_panel_visible: terminals_panel_visible.unwrap_or(true),
            git_detail_width,
            layout_dirty_projects: HashSet::new(),
            layout_globals_dirty: false,
            layout_save_generation: 0,
            _layout_save_task: None,
            project_mru: active_project_id.iter().cloned().collect(),
            active_project_id,
            project_states,
            terminals: HashMap::new(),
            terminal_focus: HashMap::new(),
            pane_subs: HashMap::new(),
            focused_pane_id: None,
            mobile_relay_status: None,
            markers_by_pty: HashMap::new(),
            marker_cursor: HashMap::new(),
            pending_forks: HashMap::new(),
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
            save_generation: 0,
            _save_task: None,
        }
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

    pub fn terminal(&self, pty_id: u32) -> Option<&Entity<TerminalPane>> {
        self.terminals.get(&pty_id)
    }

    /// 这个 PTY 已经退出了吗(`exitedPtyIds.has`)。
    pub fn is_pty_exited(&self, pty_id: u32) -> bool {
        self.exited_ptys.contains(&pty_id)
    }
}
