//! 无 GPUI 的核心应用状态模型、事件分类、持久化对账与纯领域逻辑。
//!
//! 承载从 `mt-app::store` 下沉的全部非窗口数据结构与纯函数：
//! - [`ProjectState`]：单个项目的面板/分屏树运行时状态与跨面板检索；
//! - [`StoreEvent`] / [`ConfigSection`]：类型化变更事件与细粒度过滤谓词；
//! - [`ClosedPane`] / [`ReopenSlot`]：已关闭终端栈与重开落点算法；
//! - [`UsagePrefs`] / [`SshAssocOutcome`] / [`PendingAlert`] / [`ReadOnlyState`]；
//! - [`open_layout_store`] / [`layout_migration_fallback`] / [`apply_layout_db`]；
//! - [`pure`]：AI 项目聚合、状态灯、自动续接、分支自记账、OSC 标题收敛等纯函数。

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use mt_app_core::tree::{PaneState, PaneStatus, ProjectPanel, SplitNode, StatusLight};
use mt_config::AppConfig;
use mt_i18n::tr;

use crate::notify::AlertPlan;
use crate::remote_notify::RemoteAlert;

pub mod events;
pub mod pure;
pub mod reopen;

pub use events::{ConfigSection, StoreEvent};
pub use pure::*;
pub use reopen::{
    CLOSED_PANES_LIMIT, ClosedPane, ReopenSlot, insert_into_leaf, push_closed, reopen_resumes,
    reopen_slot, reopened_pane,
};

/// 单个项目的运行时状态（对应 `types.ts` 的 `ProjectState`）。
#[derive(Default)]
pub struct ProjectState {
    /// 项目级终端面板列表（空 = 还没有终端，渲染空态）。
    pub panels: Vec<ProjectPanel>,
    /// 活动面板 id。列表非空时恒有效（[`Self::active_panel`] 兜底取第一个）。
    pub active_panel_id: Option<String>,
    /// 非激活项目里有 AI 任务完成 —— 项目行上的提示点。
    pub needs_attention: bool,
    /// 双击最大化的 pane：终端区只渲染它所在的那个叶子（纯运行时，不落盘）。
    pub maximized_pane_id: Option<String>,
    /// 「重新打开已关闭的终端」的已关闭栈（栈顶在末尾，上限见 [`CLOSED_PANES_LIMIT`]）。
    pub closed_panes: Vec<ClosedPane>,
    /// 这个项目上次聚焦的 pane（纯运行时，不落盘）。
    pub last_focused_pane_id: Option<String>,
}

impl ProjectState {
    pub fn new() -> Self {
        Self::default()
    }

    /// 活动面板。`active_panel_id` 失配/缺失时兜底取第一个。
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

    /// 活动面板在列表里的下标（落盘的 `activeTabIndex`）。
    pub fn active_panel_index(&self) -> usize {
        self.active_panel()
            .and_then(|active| self.panels.iter().position(|p| p.id == active.id))
            .unwrap_or(0)
    }

    pub fn panel_mut(&mut self, panel_id: &str) -> Option<&mut ProjectPanel> {
        self.panels.iter_mut().find(|p| p.id == panel_id)
    }

    /// 全部面板的树，面板序。
    pub fn layouts(&self) -> impl Iterator<Item = &SplitNode> {
        self.panels.iter().map(|p| &p.layout)
    }

    pub fn layouts_mut(&mut self) -> impl Iterator<Item = &mut SplitNode> {
        self.panels.iter_mut().map(|p| &mut p.layout)
    }

    /// 持有该 pane 的面板 id（跨全部面板）。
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

    /// 按 pane id 找（跨全部面板）。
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

    /// 全部面板的全部 pane，面板序 × 树内 DFS 序。
    pub fn all_panes(&self) -> Vec<&PaneState> {
        self.layouts().flat_map(|l| l.panes()).collect()
    }

    pub fn pty_ids(&self) -> Vec<u32> {
        self.layouts().flat_map(|l| l.pty_ids()).collect()
    }

    /// 跨全部面板的聚合显示档位（含第五档 attention；GUI 会话 pane 已在布局树中）。
    pub fn highest_light(&self) -> StatusLight {
        self.layouts()
            .map(SplitNode::highest_light)
            .max()
            .unwrap_or_default()
    }

    /// [`Self::highest_light`] 的逐 pane 映射版。
    pub fn highest_light_by(&self, map: fn(StatusLight) -> StatusLight) -> StatusLight {
        self.layouts()
            .map(|l| l.highest_light_by(map))
            .max()
            .unwrap_or_default()
    }

    /// 跨全部面板查找是否存在右键「SSH 连接」已连上的活 pane，返回 `(pane_id, 连接名)`。
    pub fn ssh_connected_pane(&self) -> Option<(&str, &str)> {
        self.layouts().find_map(SplitNode::ssh_connected_pane)
    }

    /// 跨全部面板查找是否存在右键「SSH 连接」已连上的活 pane（用于项目列表次级状态灯）。
    pub fn ssh_connected(&self) -> Option<&str> {
        self.ssh_connected_pane().map(|(_, name)| name)
    }

    /// 按节点 id 找叶子/split（跨全部面板；节点 id 全局唯一）。
    pub fn node(&self, node_id: &str) -> Option<&SplitNode> {
        self.layouts().find_map(|l| l.node(node_id))
    }

    pub fn node_mut(&mut self, node_id: &str) -> Option<&mut SplitNode> {
        self.panels
            .iter_mut()
            .find_map(|p| p.layout.node_mut(node_id))
    }

    /// 持有该 pane 的叶子（跨全部面板）。
    pub fn leaf_of_pane(&self, pane_id: &str) -> Option<&SplitNode> {
        self.layouts().find_map(|l| l.leaf_of_pane(pane_id))
    }

    /// 把 pane 从它所在的面板里摘掉；面板随最后一个 pane 一起消失，
    /// 活动指针挪到邻位（原下标处的右邻，没有则末位）。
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

/// 用量面板的六个偏好。
pub struct UsagePrefs {
    pub scope: String,
    pub range: String,
    /// 项目**原始路径**；`None` = 整机。
    pub project: Option<String>,
    pub auto_refresh: u32,
    pub custom_from: String,
    pub custom_to: String,
    /// 「请求日志」可见列 key 列表；`None` = 沿用默认列集。
    pub log_columns: Option<Vec<String>>,
}

/// 一次「关联 SSH」保存的结果。
pub struct SshAssocOutcome {
    pub enabled: bool,
    pub was_enabled: bool,
    pub silent: bool,
    pub scope_len: usize,
    pub total_len: usize,
    pub group_count: usize,
    pub project_token: Option<String>,
    pub registry_skipped: bool,
    pub cli_missing: Option<String>,
    #[allow(dead_code)]
    pub message: String,
}

/// 一次 AI 事件算出来的提醒动作 + 播报所需的上下文。
pub struct PendingAlert {
    pub plan: AlertPlan,
    pub project_id: String,
    pub project_name: String,
    /// 自定义提示音路径（`config.aiCompletionSoundPath`）。
    pub sound_path: Option<String>,
    /// 要推的远程通知（`plan.remote` 有值时由 store 拼好：配置快照 + 文案 + 手机端链接）。
    pub remote: Option<RemoteAlert>,
    /// 这次提醒的来历，响铃时落进日志（见 [`AlertOrigin`]）。
    pub origin: AlertOrigin,
}

/// 提醒来自哪条路。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlertSource {
    /// 终端 pane：hook / OSC 7501 / 输入检测降级路径上报的状态变化。
    Terminal { pty_id: u32 },
    /// 原生 GUI AI 会话（`AgentSessionManager` 的状态通知）。
    AgentSession,
}

/// 一次提醒是哪个 pane、因为哪次状态变化触发的。
///
/// 只用于日志：响铃时由 mt-app 的 `deliver_app_alert` 记一行 `[alert]`。几声提示音挨得太近时，
/// 用户会听成「莫名其妙的一连串」，靠这一行对上每声的来源。它不参与任何判定。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlertOrigin {
    pub source: AlertSource,
    /// 完成账本里的 pane 键：终端 pane id，或 GUI 会话的 `agent:<uuid>`。
    pub pane_id: String,
    /// 哪家 AI：终端取 hook 上报的、退到 pane 上认出的；GUI 取驱动名。
    pub agent: Option<String>,
    pub old_status: PaneStatus,
    pub new_status: PaneStatus,
    /// 变化前黄灯亮没亮（待确认只在它没亮时才响）。
    pub old_attention: bool,
    /// 成因（hook 事件名等）。终端降级路径与 GUI 会话不带成因的迁移为 `None`。
    pub cause: Option<String>,
}

impl AlertOrigin {
    /// 响的是哪一种。成因属于待确认类就是「待确认」，否则是「完成」：与
    /// `DoneTracker::apply` 的两个分支同一判据（完成只认无成因或 `Stop`，两类不相交）。
    pub fn kind_label(&self) -> &'static str {
        if self
            .cause
            .as_deref()
            .is_some_and(mt_ai::is_attention_cause)
        {
            "待确认"
        } else {
            "完成"
        }
    }
}

impl std::fmt::Display for AlertOrigin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "kind={} ", self.kind_label())?;
        match self.source {
            AlertSource::Terminal { pty_id } => write!(f, "source=terminal pty_id={pty_id} ")?,
            AlertSource::AgentSession => f.write_str("source=gui ")?,
        }
        write!(
            f,
            "pane={} agent={} status={}->{} attention_before={} cause={}",
            self.pane_id,
            self.agent.as_deref().unwrap_or("-"),
            self.old_status.as_str(),
            self.new_status.as_str(),
            self.old_attention,
            self.cause.as_deref().unwrap_or("-"),
        )
    }
}

/// 启动时持久化层的降级：本次运行哪些改动存不下来，以及原因。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReadOnlyState {
    pub config_error: Option<String>,
    pub layout_error: Option<String>,
}

impl ReadOnlyState {
    /// 有没有哪一路存不下来。
    pub fn is_degraded(&self) -> bool {
        self.config_error.is_some() || self.layout_error.is_some()
    }

    /// 启动提示框的正文；没有降级返回 `None`。两路都坏时两段依次排开。
    pub fn dialog_message(&self) -> Option<String> {
        if !self.is_degraded() {
            return None;
        }
        let mut parts = Vec::new();
        if let Some(detail) = &self.config_error {
            parts.push(tr!("app", "configLoadFailed", detail = detail));
        }
        if let Some(detail) = &self.layout_error {
            parts.push(tr!("app", "layoutLoadFailed", detail = detail));
        }
        Some(parts.join("\n\n"))
    }
}

/// 开布局库，顺带跑一次「从 config.json 迁入」。
pub fn open_layout_store(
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

/// 布局迁移的兜底数据源：`{dir}/config.json.pre-sqlite`。
pub fn layout_migration_fallback(config: &AppConfig, dir: &Path) -> Option<AppConfig> {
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

/// `layout.db` 独有（`AppConfig` 里无镜像字段）的全局布局项。
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct AppliedLayoutGlobals {
    pub window_geometry: Option<mt_layout::WindowGeometry>,
    pub terminals_panel_visible: Option<bool>,
    pub file_tree_collapsed: Option<bool>,
    pub git_detail_width: Option<f64>,
}

/// 把库里的布局覆盖进 `config` 的对应字段（内存缓存），并清掉已删项目的残行。
pub fn apply_layout_db(
    store: &mt_layout::LayoutStore,
    config: &mut AppConfig,
    config_loaded: bool,
) -> AppliedLayoutGlobals {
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
    if config_loaded {
        let live: HashSet<String> = config.projects.iter().map(|p| p.id.clone()).collect();
        if let Err(err) = store.retain_projects(&live) {
            tracing::warn!("[layout] 清理无主项目行失败: {err:#}");
        }
    }

    AppliedLayoutGlobals {
        window_geometry: globals.window.filter(|geo| geo.is_sane()),
        terminals_panel_visible: globals.terminals_panel_visible,
        file_tree_collapsed: globals.file_tree_collapsed,
        git_detail_width: globals.git_detail_width.filter(|w| w.is_finite()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin(source: AlertSource, cause: Option<&str>) -> AlertOrigin {
        AlertOrigin {
            source,
            pane_id: "pane-1".into(),
            agent: Some("claude-code".into()),
            old_status: PaneStatus::AiWorking,
            new_status: PaneStatus::AiIdle,
            old_attention: false,
            cause: cause.map(str::to_string),
        }
    }

    /// 响铃日志一行写全来源、迁移与成因：排查连串提示音全靠 grep 这几个字段。
    #[test]
    fn 响铃来历按字段拼成一行() {
        let terminal = origin(AlertSource::Terminal { pty_id: 5 }, Some("Stop"));
        assert_eq!(
            terminal.to_string(),
            "kind=完成 source=terminal pty_id=5 pane=pane-1 agent=claude-code \
             status=ai-working->ai-idle attention_before=false cause=Stop"
        );

        // GUI 会话、不带成因、拿不到 agent：缺的字段写 `-`，不留空
        let mut gui = origin(AlertSource::AgentSession, None);
        gui.pane_id = "agent:abc".into();
        gui.agent = None;
        assert_eq!(
            gui.to_string(),
            "kind=完成 source=gui pane=agent:abc agent=- \
             status=ai-working->ai-idle attention_before=false cause=-"
        );
    }

    /// 「待确认」与「完成」放同一个声音，日志里得分得清：判据与 DoneTracker 的两个分支一致。
    #[test]
    fn 响铃种类按成因区分完成与待确认() {
        for cause in ["PermissionRequest", "Elicitation", "StopFailure"] {
            let o = origin(AlertSource::Terminal { pty_id: 1 }, Some(cause));
            assert_eq!(o.kind_label(), "待确认", "{cause}");
        }
        for cause in [None, Some("Stop")] {
            let o = origin(AlertSource::AgentSession, cause);
            assert_eq!(o.kind_label(), "完成", "{cause:?}");
        }
    }

    #[test]
    fn 只读状态的提示正文按降级路数拼() {
        let healthy = ReadOnlyState::default();
        assert!(!healthy.is_degraded());
        assert!(healthy.dialog_message().is_none(), "没降级不该弹框");

        let config_only = ReadOnlyState {
            config_error: Some("cfg-detail".into()),
            layout_error: None,
        };
        assert!(config_only.is_degraded());
        let msg = config_only.dialog_message().unwrap();
        assert!(msg.contains("cfg-detail"), "{msg}");

        let layout_only = ReadOnlyState {
            config_error: None,
            layout_error: Some("layout-detail".into()),
        };
        let msg = layout_only.dialog_message().unwrap();
        assert!(
            msg.contains("layout-detail") && !msg.contains("cfg-detail"),
            "{msg}"
        );

        let both = ReadOnlyState {
            config_error: Some("cfg-detail".into()),
            layout_error: Some("layout-detail".into()),
        };
        let msg = both.dialog_message().unwrap();
        let (cfg_at, layout_at) = (msg.find("cfg-detail"), msg.find("layout-detail"));
        assert!(cfg_at.is_some() && layout_at.is_some(), "{msg}");
        assert!(cfg_at < layout_at, "配置那段在前: {msg}");
    }

    #[test]
    fn 配置加载失败时不清布局库的项目行() {
        use mt_config::{SavedPane, SavedProjectLayout, SavedSplitNode, SavedTab};

        let dir = std::env::temp_dir().join(format!(
            "mt-service-layout-readonly-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let layouts = mt_layout::LayoutStore::open_at(&dir).unwrap();
        let saved = SavedProjectLayout {
            tabs: vec![SavedTab {
                custom_title: None,
                split_layout: SavedSplitNode::Leaf {
                    active_pane_index: None,
                    pane: None,
                    panes: vec![SavedPane {
                        shell_name: "cmd".into(),
                        cwd: None,
                        ai_session: None,
                        agent_session_id: None,
                    }],
                },
            }],
            active_tab_index: 0,
        };
        layouts.save_project_layout("p-real", &saved, 0).unwrap();

        let mut read_only = mt_config::AppConfig::default();
        assert!(read_only.projects.is_empty());
        apply_layout_db(&layouts, &mut read_only, false);
        assert!(
            layouts.load_project_layouts().contains_key("p-real"),
            "只读模式下不能删用户的布局"
        );

        let mut loaded = mt_config::AppConfig::default();
        apply_layout_db(&layouts, &mut loaded, true);
        assert!(
            !layouts.load_project_layouts().contains_key("p-real"),
            "正常加载时不在项目表里的行照旧当无主行清掉"
        );

        drop(layouts);
        std::fs::remove_dir_all(&dir).ok();
    }
}
