//! 应用核心状态的类型化变更事件与细粒度观察者过滤谓词（无 GPUI 依赖）。
//!
//! 将事件枚举与各观察者的「读什么数据就订什么事件」过滤表集中维护在 `mt-service`，
//! 既供桌面 GPUI 视图与非渲染观察者订阅，也供无头宿主/测试直接断言事件分类。

/// store 的一次变化「属于哪一类」。
///
/// **不带载荷**（不带项目 / pane id）：现有的非渲染观察者与核心渲染视图按大类过滤即可，
/// 避免 OSC 标题 4Hz 热路径每次多克隆两个 `String`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoreEvent {
    /// 活动项目换了（切项目 / 删掉了活动项目后回落）。
    ActiveProjectChanged,
    /// `config.projects` 增删或字段变了。删项目时它的 pane 与完成记录一并消失。
    ProjectsChanged,
    /// 项目树（分组 / 次序 / 折叠）变了。
    ProjectTreeChanged,
    /// 某项目的终端面板 / 分屏结构变了：pane 增删、PTY 起停与回收、活动面板或 tab、
    /// 最大化、面板名、补 PTY 时清续接标记。
    LayoutChanged,
    /// 键盘焦点 pane 换了。
    FocusedPaneChanged,
    /// 某 pane 的 AI 状态 / attention 黄灯 / 检测到的 agent 变了（含 PTY 退出落 error）。
    PaneStatusChanged,
    /// 某 pane 通过右键「SSH 连接」的已连接状态变了（与 AI 状态完全正交）。
    PaneSshStatusChanged,
    /// 某 pane 的 AI 会话身份写入了（hook 上报 / 续接 / 跳转；手动写入时连带清续接标记）。
    PaneSessionChanged,
    /// 某个会话派出去的子代理变了：开跑 / 等批准 / 结束 / 名字补上。只影响 worktree 行的灯、顶栏
    /// 胶囊那颗点（当前项目就是那个 worktree 时）与合成页签，不动任何 pane 自己的状态，所以托盘、
    /// 移动端都不必跟。
    SubagentsChanged,
    /// 某 pane 的 OSC 窗口标题变了 —— **热路径**、**静默事件**（见 [`Self::is_silent`]）。
    PaneTitleChanged,
    /// 某 pane 的自定义名变了（F2 / 右键 / 移动端改名）。
    PaneRenamed,
    /// 某 pane 的 AI 任务标记（⚑）变了。
    MarkersChanged,
    /// 完成账本被手动清空（`clear_unread_done`）。
    DoneChanged,
    /// 主窗口聚焦状态变了。聚焦时连带把「未读完成」清空。
    WindowFocusChanged,
    /// 目录技术栈探测缓存写入 / 失效。
    DirKindsChanged,
    /// 文件树的目录展开态变了。
    ExpandedDirsChanged,
    /// 中转连接状态变了。
    MobileRelayStatusChanged,
    /// GUI Agent 会话页签增删、状态/黄灯/标题变化。
    AgentSessionsChanged,
    /// 某 GUI Agent 会话内容增量更新 —— **热路径**、**静默事件**（仅唤醒对应会话视图）。
    AgentSessionContentChanged,
    /// 配置的某一段变了。
    Config(ConfigSection),
}

/// [`StoreEvent::Config`] 的分段。按「谁会因此要做事」切，而不是按字段表逐个列。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigSection {
    /// 主题（亮暗 / 皮肤 / 终端跟随主题）与界面字号、字族。
    Appearance,
    /// 终端渲染参数：字号 / 字族 / 连体字 / 回滚行数 / 拖选停留时长。
    Terminal,
    /// 界面语言。
    Locale,
    /// shell 列表与默认 shell。
    Shells,
    /// SSH 连接表与分组。
    SshConnections,
    /// 中转地址 / 桌面密钥 / AI 启动器。
    MobileRelay,
    /// 命令库。
    CommandLibrary,
    /// 界面视图偏好：会话列表视图、Git 更改视图、中栏显隐、终端列表竖条显隐。
    View,
    /// 通用配置补丁（`patch_config`，设置页那一大片开关；托盘开关与上限也在这里）。
    Settings,
    /// 会话记录的扫描范围（设置 →「会话记录」里停用 / 启用某家 AI CLI）。
    SessionScan,
}

impl StoreEvent {
    /// **静默事件**：壳层只 emit、不全局 notify，避免热路径叫醒无关视图。
    pub fn is_silent(self) -> bool {
        matches!(
            self,
            Self::PaneTitleChanged | Self::AgentSessionContentChanged
        )
    }

    /// 活动项目（id，或它的路径 / 远程与否）可能变了。
    pub fn touches_active_project(self) -> bool {
        matches!(self, Self::ActiveProjectChanged | Self::ProjectsChanged)
    }

    /// 托盘快照读的数据可能变了。
    pub fn touches_tray(self) -> bool {
        matches!(
            self,
            Self::PaneStatusChanged
                | Self::AgentSessionsChanged
                | Self::LayoutChanged
                | Self::ProjectsChanged
                | Self::DoneChanged
                | Self::WindowFocusChanged
                | Self::Config(ConfigSection::Settings | ConfigSection::Locale)
        )
    }

    /// 移动端结构同步读的数据可能变了。
    pub fn touches_relay_sync(self) -> bool {
        matches!(
            self,
            Self::ProjectsChanged
                | Self::ProjectTreeChanged
                | Self::LayoutChanged
                | Self::PaneStatusChanged
                | Self::PaneSessionChanged
                | Self::PaneRenamed
                | Self::AgentSessionsChanged
                | Self::Config(ConfigSection::MobileRelay)
        )
    }

    /// 哪些 GUI 会话正显示着（活动项目 / 活动面板 / 各格活动页签 / 最大化 / 会话页签增删）可能变了：
    /// 宿主据此重推提示建议的读者（R1#42，只给有人在看的会话生成）。
    pub fn touches_agent_readers(self) -> bool {
        matches!(
            self,
            Self::ActiveProjectChanged
                | Self::ProjectsChanged
                | Self::LayoutChanged
                | Self::AgentSessionsChanged
        )
    }

    /// 文档页签的来源身份可能失效了。
    pub fn touches_document_sources(self) -> bool {
        matches!(
            self,
            Self::ProjectsChanged | Self::Config(ConfigSection::SshConnections)
        )
    }

    /// 项目列表的后台探测要不要重新过一遍闸。
    pub fn touches_project_probes(self) -> bool {
        matches!(
            self,
            Self::ProjectsChanged | Self::DirKindsChanged | Self::WindowFocusChanged
        )
    }

    /// 「添加远程项目」弹窗选中的连接要不要重定。
    pub fn touches_ssh_connections(self) -> bool {
        matches!(self, Self::Config(ConfigSection::SshConnections))
    }

    /// 主窗口根视图（`Workspace`）渲染依赖的状态是否可能变了。
    pub fn touches_workspace(self) -> bool {
        matches!(
            self,
            Self::ActiveProjectChanged
                | Self::ProjectsChanged
                | Self::LayoutChanged
                | Self::PaneStatusChanged
                | Self::AgentSessionsChanged
                | Self::DoneChanged
                | Self::WindowFocusChanged
                | Self::Config(
                    ConfigSection::Appearance
                        | ConfigSection::Locale
                        | ConfigSection::View
                        | ConfigSection::Settings
                )
        )
    }

    /// 右栏工作区外壳（`WorkbenchArea`）渲染依赖的状态是否可能变了。
    pub fn touches_workbench_area(self) -> bool {
        matches!(
            self,
            Self::ActiveProjectChanged
                | Self::ProjectsChanged
                | Self::Config(
                    ConfigSection::Appearance
                        | ConfigSection::Locale
                        | ConfigSection::SshConnections
                        | ConfigSection::Settings
                )
        )
    }

    /// 终端分屏区（`TerminalArea`）渲染依赖的状态是否可能变了。
    pub fn touches_terminal_area(self) -> bool {
        matches!(
            self,
            Self::ActiveProjectChanged
                | Self::ProjectsChanged
                | Self::LayoutChanged
                | Self::FocusedPaneChanged
                | Self::PaneStatusChanged
                | Self::AgentSessionsChanged
                | Self::PaneSshStatusChanged
                | Self::PaneSessionChanged
                | Self::SubagentsChanged
                | Self::PaneTitleChanged
                | Self::PaneRenamed
                | Self::MarkersChanged
                | Self::DoneChanged
                | Self::WindowFocusChanged
                | Self::Config(
                    ConfigSection::Appearance
                        | ConfigSection::Terminal
                        | ConfigSection::Locale
                        | ConfigSection::Shells
                        | ConfigSection::SshConnections
                        | ConfigSection::CommandLibrary
                        | ConfigSection::Settings
                )
        )
    }

    /// 终端面板列表竖条（`TerminalsPanel`）渲染依赖的状态是否可能变了。
    pub fn touches_terminals_panel(self) -> bool {
        matches!(
            self,
            Self::ActiveProjectChanged
                | Self::ProjectsChanged
                | Self::LayoutChanged
                | Self::PaneStatusChanged
                | Self::AgentSessionsChanged
                | Self::PaneSessionChanged
                | Self::Config(
                    ConfigSection::Appearance | ConfigSection::Locale | ConfigSection::Settings
                )
        )
    }

    /// 顶栏（`TitleBar`）渲染依赖的状态是否可能变了。
    pub fn touches_title_bar(self) -> bool {
        matches!(
            self,
            Self::ActiveProjectChanged
                | Self::ProjectsChanged
                | Self::LayoutChanged
                | Self::PaneStatusChanged
                | Self::AgentSessionsChanged
                | Self::PaneSshStatusChanged
                // 这两个决定当前项目里有没有关联 / 子代理的页签，胶囊那颗点要并上它们
                | Self::PaneSessionChanged
                | Self::SubagentsChanged
                | Self::DoneChanged
                | Self::WindowFocusChanged
                | Self::Config(ConfigSection::Appearance | ConfigSection::Locale)
        )
    }

    /// 中栏上段项目列表（`ProjectList`）渲染与 `done_tags_stale` 跟踪依赖的状态是否可能变了。
    pub fn touches_project_list(self) -> bool {
        matches!(
            self,
            Self::ActiveProjectChanged
                | Self::ProjectsChanged
                | Self::ProjectTreeChanged
                | Self::LayoutChanged
                | Self::PaneStatusChanged
                | Self::AgentSessionsChanged
                | Self::PaneSshStatusChanged
                | Self::PaneSessionChanged
                | Self::SubagentsChanged
                | Self::PaneRenamed
                | Self::DoneChanged
                | Self::DirKindsChanged
                | Self::Config(
                    ConfigSection::Appearance
                        | ConfigSection::Terminal
                        | ConfigSection::Locale
                        | ConfigSection::SshConnections
                        | ConfigSection::View
                        | ConfigSection::Settings
                )
        )
    }

    /// 中栏下段文件树（`FileTree`）渲染与 `sync_project` 依赖的状态是否可能变了。
    pub fn touches_file_tree(self) -> bool {
        matches!(
            self,
            Self::ActiveProjectChanged
                | Self::ProjectsChanged
                | Self::DirKindsChanged
                | Self::ExpandedDirsChanged
                | Self::Config(
                    ConfigSection::Appearance
                        | ConfigSection::Locale
                        | ConfigSection::SshConnections
                        | ConfigSection::View
                        | ConfigSection::Settings
                )
        )
    }

    /// 会话记录的扫描范围变了（设置里停用 / 启用了某家）。
    pub fn touches_session_scan(self) -> bool {
        matches!(self, Self::Config(ConfigSection::SessionScan))
    }

    /// 右侧会话抽屉（`SessionPanel`）渲染依赖的状态是否可能变了。
    pub fn touches_session_panel(self) -> bool {
        matches!(
            self,
            Self::ActiveProjectChanged
                | Self::ProjectsChanged
                | Self::LayoutChanged
                | Self::PaneStatusChanged
                | Self::PaneSessionChanged
                | Self::AgentSessionsChanged
                | Self::Config(
                    ConfigSection::Appearance
                        | ConfigSection::Locale
                        | ConfigSection::SshConnections
                        | ConfigSection::View
                )
        )
    }

    /// 右侧 Git 抽屉（`GitPanel`）渲染依赖的状态是否可能变了。
    pub fn touches_git_panel(self) -> bool {
        matches!(
            self,
            Self::ActiveProjectChanged
                | Self::ProjectsChanged
                | Self::Config(
                    ConfigSection::Appearance
                        | ConfigSection::Locale
                        | ConfigSection::SshConnections
                        | ConfigSection::View
                        | ConfigSection::Settings
                )
        )
    }

    /// 快速项目/终端切换弹窗（`ProjectSwitcher`）渲染依赖的状态是否可能变了。
    pub fn touches_project_switcher(self) -> bool {
        matches!(
            self,
            Self::ActiveProjectChanged
                | Self::ProjectsChanged
                | Self::ProjectTreeChanged
                | Self::LayoutChanged
                | Self::FocusedPaneChanged
                | Self::PaneStatusChanged
                | Self::AgentSessionsChanged
                | Self::PaneSessionChanged
                | Self::SubagentsChanged
                | Self::PaneTitleChanged
                | Self::PaneRenamed
                | Self::Config(
                    ConfigSection::Appearance
                        | ConfigSection::Locale
                        | ConfigSection::SshConnections
                        | ConfigSection::Settings
                )
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_events() -> Vec<StoreEvent> {
        let sections = [
            ConfigSection::Appearance,
            ConfigSection::Terminal,
            ConfigSection::Locale,
            ConfigSection::Shells,
            ConfigSection::SshConnections,
            ConfigSection::MobileRelay,
            ConfigSection::CommandLibrary,
            ConfigSection::View,
            ConfigSection::Settings,
            ConfigSection::SessionScan,
        ];
        for s in sections {
            match s {
                ConfigSection::Appearance
                | ConfigSection::Terminal
                | ConfigSection::Locale
                | ConfigSection::Shells
                | ConfigSection::SshConnections
                | ConfigSection::MobileRelay
                | ConfigSection::CommandLibrary
                | ConfigSection::View
                | ConfigSection::Settings
                | ConfigSection::SessionScan => {}
            }
        }
        let mut out = vec![
            StoreEvent::ActiveProjectChanged,
            StoreEvent::ProjectsChanged,
            StoreEvent::ProjectTreeChanged,
            StoreEvent::LayoutChanged,
            StoreEvent::FocusedPaneChanged,
            StoreEvent::PaneStatusChanged,
            StoreEvent::PaneSshStatusChanged,
            StoreEvent::PaneSessionChanged,
            StoreEvent::SubagentsChanged,
            StoreEvent::PaneTitleChanged,
            StoreEvent::PaneRenamed,
            StoreEvent::MarkersChanged,
            StoreEvent::DoneChanged,
            StoreEvent::WindowFocusChanged,
            StoreEvent::DirKindsChanged,
            StoreEvent::ExpandedDirsChanged,
            StoreEvent::MobileRelayStatusChanged,
            StoreEvent::AgentSessionsChanged,
            StoreEvent::AgentSessionContentChanged,
        ];
        for e in &out {
            match e {
                StoreEvent::ActiveProjectChanged
                | StoreEvent::ProjectsChanged
                | StoreEvent::ProjectTreeChanged
                | StoreEvent::LayoutChanged
                | StoreEvent::FocusedPaneChanged
                | StoreEvent::PaneStatusChanged
                | StoreEvent::PaneSshStatusChanged
                | StoreEvent::PaneSessionChanged
                | StoreEvent::SubagentsChanged
                | StoreEvent::PaneTitleChanged
                | StoreEvent::PaneRenamed
                | StoreEvent::MarkersChanged
                | StoreEvent::DoneChanged
                | StoreEvent::WindowFocusChanged
                | StoreEvent::DirKindsChanged
                | StoreEvent::ExpandedDirsChanged
                | StoreEvent::MobileRelayStatusChanged
                | StoreEvent::AgentSessionsChanged
                | StoreEvent::AgentSessionContentChanged
                | StoreEvent::Config(_) => {}
            }
        }
        out.extend(sections.map(StoreEvent::Config));
        out
    }

    fn accepted(pred: impl Fn(StoreEvent) -> bool) -> Vec<StoreEvent> {
        all_events().into_iter().filter(|e| pred(*e)).collect()
    }

    #[test]
    fn 标题等纯渲染数据不唤醒任何非渲染观察者() {
        let render_only = [
            StoreEvent::PaneSshStatusChanged,
            StoreEvent::PaneTitleChanged,
            StoreEvent::FocusedPaneChanged,
            StoreEvent::MarkersChanged,
            StoreEvent::ExpandedDirsChanged,
            StoreEvent::MobileRelayStatusChanged,
            StoreEvent::Config(ConfigSection::Appearance),
            StoreEvent::Config(ConfigSection::Terminal),
            StoreEvent::Config(ConfigSection::Shells),
            StoreEvent::Config(ConfigSection::CommandLibrary),
            StoreEvent::Config(ConfigSection::View),
        ];
        for e in render_only {
            assert!(!e.touches_active_project(), "{e:?}");
            assert!(!e.touches_tray(), "{e:?}");
            assert!(!e.touches_relay_sync(), "{e:?}");
            assert!(!e.touches_document_sources(), "{e:?}");
            assert!(!e.touches_project_probes(), "{e:?}");
            assert!(!e.touches_ssh_connections(), "{e:?}");
        }
    }

    #[test]
    fn 托盘只认状态结构账本聚焦与托盘开关语言() {
        assert_eq!(
            accepted(StoreEvent::touches_tray),
            vec![
                StoreEvent::ProjectsChanged,
                StoreEvent::LayoutChanged,
                StoreEvent::PaneStatusChanged,
                StoreEvent::DoneChanged,
                StoreEvent::WindowFocusChanged,
                StoreEvent::AgentSessionsChanged,
                StoreEvent::Config(ConfigSection::Locale),
                StoreEvent::Config(ConfigSection::Settings),
            ]
        );
    }

    #[test]
    fn 中转认改名不认osc标题() {
        assert_eq!(
            accepted(StoreEvent::touches_relay_sync),
            vec![
                StoreEvent::ProjectsChanged,
                StoreEvent::ProjectTreeChanged,
                StoreEvent::LayoutChanged,
                StoreEvent::PaneStatusChanged,
                StoreEvent::PaneSessionChanged,
                StoreEvent::PaneRenamed,
                StoreEvent::AgentSessionsChanged,
                StoreEvent::Config(ConfigSection::MobileRelay),
            ]
        );
        assert!(!StoreEvent::PaneTitleChanged.touches_relay_sync());
    }

    #[test]
    fn 提示建议读者认活动项目布局与会话页签() {
        assert_eq!(
            accepted(StoreEvent::touches_agent_readers),
            vec![
                StoreEvent::ActiveProjectChanged,
                StoreEvent::ProjectsChanged,
                StoreEvent::LayoutChanged,
                StoreEvent::AgentSessionsChanged,
            ]
        );
        assert!(
            !StoreEvent::AgentSessionContentChanged.touches_agent_readers(),
            "热路径不重算"
        );
        assert!(!StoreEvent::PaneTitleChanged.touches_agent_readers());
    }

    #[test]
    fn 文档校验只认项目与ssh连接() {
        assert_eq!(
            accepted(StoreEvent::touches_document_sources),
            vec![
                StoreEvent::ProjectsChanged,
                StoreEvent::Config(ConfigSection::SshConnections),
            ]
        );
    }

    #[test]
    fn 活动项目比对只认切项目与项目表变化() {
        assert_eq!(
            accepted(StoreEvent::touches_active_project),
            vec![
                StoreEvent::ActiveProjectChanged,
                StoreEvent::ProjectsChanged
            ]
        );
        assert!(!StoreEvent::ProjectTreeChanged.touches_active_project());
    }

    #[test]
    fn 项目探测认项目表技术栈缓存与窗口聚焦() {
        assert_eq!(
            accepted(StoreEvent::touches_project_probes),
            vec![
                StoreEvent::ProjectsChanged,
                StoreEvent::WindowFocusChanged,
                StoreEvent::DirKindsChanged,
            ]
        );
    }

    #[test]
    fn 添加远程项目只认ssh连接表() {
        assert_eq!(
            accepted(StoreEvent::touches_ssh_connections),
            vec![StoreEvent::Config(ConfigSection::SshConnections)]
        );
    }

    #[test]
    fn 重扫会话只认扫描范围() {
        assert_eq!(
            accepted(StoreEvent::touches_session_scan),
            vec![StoreEvent::Config(ConfigSection::SessionScan)]
        );
        let e = StoreEvent::Config(ConfigSection::SessionScan);
        assert!(!e.touches_active_project());
        assert!(!e.touches_tray());
        assert!(!e.touches_relay_sync());
        assert!(!e.touches_workspace());
    }

    #[test]
    fn osc标题变化不唤醒无关核心视图() {
        let title = StoreEvent::PaneTitleChanged;
        assert!(title.touches_terminal_area());
        assert!(title.touches_project_switcher());
        assert!(!title.touches_workspace());
        assert!(!title.touches_workbench_area());
        assert!(!title.touches_terminals_panel());
        assert!(!title.touches_title_bar());
        assert!(!title.touches_project_list());
        assert!(!title.touches_file_tree());
        assert!(!title.touches_session_panel());
        assert!(!title.touches_git_panel());
    }

    #[test]
    fn 子代理变化只唤醒画灯与页签的视图() {
        let e = StoreEvent::SubagentsChanged;
        assert!(e.touches_terminal_area());
        assert!(e.touches_project_list());
        assert!(e.touches_project_switcher());
        assert!(e.touches_title_bar());
        assert!(!e.touches_tray());
        assert!(!e.touches_relay_sync());
        assert!(!e.touches_workspace());
        assert!(!e.touches_session_panel());
        assert!(!e.touches_file_tree());
        assert!(!e.touches_git_panel());
    }

    #[test]
    fn 展开目录变化只唤醒文件树() {
        let expanded = StoreEvent::ExpandedDirsChanged;
        assert!(expanded.touches_file_tree());
        assert!(!expanded.touches_workspace());
        assert!(!expanded.touches_workbench_area());
        assert!(!expanded.touches_terminal_area());
        assert!(!expanded.touches_terminals_panel());
        assert!(!expanded.touches_title_bar());
        assert!(!expanded.touches_project_list());
        assert!(!expanded.touches_session_panel());
        assert!(!expanded.touches_git_panel());
        assert!(!expanded.touches_project_switcher());
    }

    #[test]
    fn 核心视图谓词过滤高频无关事件() {
        for e in [
            StoreEvent::LayoutChanged,
            StoreEvent::FocusedPaneChanged,
            StoreEvent::PaneStatusChanged,
            StoreEvent::PaneSshStatusChanged,
            StoreEvent::PaneSessionChanged,
            StoreEvent::PaneTitleChanged,
            StoreEvent::PaneRenamed,
            StoreEvent::MarkersChanged,
            StoreEvent::DoneChanged,
            StoreEvent::WindowFocusChanged,
            StoreEvent::ProjectTreeChanged,
            StoreEvent::MobileRelayStatusChanged,
        ] {
            assert!(!e.touches_file_tree(), "FileTree 不应响应 {e:?}");
            assert!(!e.touches_git_panel(), "GitPanel 不应响应 {e:?}");
            assert!(!e.touches_workbench_area(), "WorkbenchArea 不应响应 {e:?}");
        }

        for e in [
            StoreEvent::FocusedPaneChanged,
            StoreEvent::MarkersChanged,
            StoreEvent::MobileRelayStatusChanged,
        ] {
            assert!(!e.touches_terminals_panel(), "{e:?}");
            assert!(!e.touches_title_bar(), "{e:?}");
            assert!(!e.touches_project_list(), "{e:?}");
            assert!(!e.touches_session_panel(), "{e:?}");
            assert!(!e.touches_workspace(), "{e:?}");
        }

        assert!(StoreEvent::PaneSshStatusChanged.touches_terminal_area());
        assert!(StoreEvent::PaneSshStatusChanged.touches_project_list());
        assert!(StoreEvent::PaneSshStatusChanged.touches_title_bar());
        assert!(!StoreEvent::PaneSshStatusChanged.touches_workspace());
        assert!(!StoreEvent::PaneSshStatusChanged.touches_terminals_panel());
        assert!(!StoreEvent::PaneSshStatusChanged.touches_project_switcher());
        assert!(!StoreEvent::PaneSshStatusChanged.touches_session_panel());
        assert!(!StoreEvent::PaneSshStatusChanged.touches_file_tree());
        assert!(!StoreEvent::PaneSshStatusChanged.touches_git_panel());
        assert!(!StoreEvent::PaneSshStatusChanged.touches_workbench_area());
        assert!(StoreEvent::Config(ConfigSection::View).touches_workspace());
        assert!(StoreEvent::Config(ConfigSection::View).touches_project_list());
        assert!(StoreEvent::Config(ConfigSection::View).touches_file_tree());
        assert!(StoreEvent::Config(ConfigSection::View).touches_session_panel());
        assert!(StoreEvent::Config(ConfigSection::View).touches_git_panel());
        assert!(StoreEvent::DirKindsChanged.touches_project_list());
        assert!(StoreEvent::DirKindsChanged.touches_file_tree());
        assert!(StoreEvent::PaneStatusChanged.touches_session_panel());
        assert!(StoreEvent::PaneSessionChanged.touches_session_panel());
        assert!(StoreEvent::MarkersChanged.touches_terminal_area());
        assert!(StoreEvent::FocusedPaneChanged.touches_terminal_area());
        assert!(StoreEvent::AgentSessionsChanged.touches_terminal_area());
        assert!(StoreEvent::AgentSessionsChanged.touches_terminals_panel());
        assert!(StoreEvent::AgentSessionsChanged.touches_title_bar());
        assert!(StoreEvent::AgentSessionsChanged.touches_project_list());
        assert!(StoreEvent::AgentSessionsChanged.touches_session_panel());
        assert!(StoreEvent::AgentSessionsChanged.touches_project_switcher());
        assert!(!StoreEvent::AgentSessionsChanged.touches_workbench_area());
        assert!(!StoreEvent::AgentSessionsChanged.touches_file_tree());
        assert!(!StoreEvent::AgentSessionsChanged.touches_git_panel());
        assert!(StoreEvent::DoneChanged.touches_title_bar());
        assert!(StoreEvent::DoneChanged.touches_project_list());
        assert!(StoreEvent::DoneChanged.touches_workspace());
    }

    #[test]
    fn 静默事件的渲染读者都自己notify() {
        assert_eq!(
            accepted(StoreEvent::is_silent),
            vec![
                StoreEvent::PaneTitleChanged,
                StoreEvent::AgentSessionContentChanged,
            ]
        );
        for e in accepted(StoreEvent::is_silent) {
            assert!(!e.touches_workspace(), "{e:?} 会叫醒根视图,静默白做");
        }
        let title = StoreEvent::PaneTitleChanged;
        assert!(title.touches_terminal_area());
        assert!(title.touches_project_switcher());
    }
}
