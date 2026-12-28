//! 终端与分屏相关的 `AppStore` 方法:新建/分屏/关闭/激活/焦点、pane 拖拽移动、
//! 双击最大化,以及 PTY 的起停与回收。
//!
//! 从 `store.rs` 原样搬来的几段(`// === 终端 ===` / `// === pane 拖拽移动 ===` /
//! `// === 双击最大化 ===`),段注释随代码走,逻辑一行未改。

use std::sync::Arc;

use futures::StreamExt as _;
use gpui::{App, AppContext, ClipboardItem, Context, Focusable, Window};
use mt_config::{AiLauncher, ProjectConfig, ShellConfig};
use mt_pty::PtySpawn;
use mt_service::terminal_session::{SessionConfig, SessionEvent, TerminalSession};
use mt_ui::{DwellConfig, TerminalStyle};

use crate::pane::{PaneEvent, PaneStart, PreparedLaunch, ResumeCwd, TerminalPane};
use crate::tree::{
    AiSessionRef, DropZone, PaneState, PaneStatus, ProjectPanel, SplitDirection, SplitNode,
};

use super::events::StoreChanged;
use super::pure::{
    apply_resolved_session_cwd, decide_resume_cwd, find_pane_of_pty, folded_by_maximize,
    merge_terminal_env, next_maximized, resolve_auto_resume_command, resolve_resume_cwd,
    resolve_scrollback, sanitize_osc_title, subtitle_enabled, terminal_style_from,
    visible_subtitle_changes,
};
use super::{AppStore, StoreEvent};

/// 启动恢复交给 [`AppStore::start_pty_with`] 的续接反查参数(在后台兑现)。
struct ResumeLookup {
    session: AiSessionRef,
    /// 反查所得的会话 cwd 要不要交回来写回:真要写续接命令时才写(与挪后台之前
    /// 同一口径 —— 会话 id 过不了白名单时只借它定启动目录,不写回)。
    write_back: bool,
}

impl AppStore {
    // === 终端 ===

    /// 新建一个终端 tab。
    ///
    /// - 项目还没有布局:建根叶子;
    /// - 已有布局:加进锚点 pane 所在叶子的 tab 栏并激活(锚点缺省 = 当前焦点 pane)。
    pub fn new_terminal(
        &mut self,
        project_id: &str,
        shell: Option<ShellConfig>,
        anchor_pane_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        self.new_terminal_with_cwd(project_id, shell, anchor_pane_id, None, window, cx)
    }

    /// 新建一个终端 tab 并按 AI 启动器把 agent 拉起来。
    ///
    /// 启动器是 `{名称, shell(可选), 命令}` 的具名条目(见 [`mt_config::AiLauncher`]),
    /// 桌面端与移动端**共用同一份配置**;这里是桌面端那条触发路径。
    ///
    /// 与移动端发起会话(`mobile_relay::MobileRelayBridge::try_start_session`)的区别
    /// 只在落点与善后:那边刻意用 `append_pane_background` 不抢焦点、要回执、要弹
    /// 审计 toast;桌面端是人自己点的,照常走 [`new_terminal`] 把焦点带过去,
    /// 不回执也不弹 toast。**改这里时记得看一眼那边**,两条路径共用启动器语义。
    ///
    /// [`new_terminal`]: Self::new_terminal
    pub fn new_terminal_from_launcher(
        &mut self,
        project_id: &str,
        launcher: &AiLauncher,
        anchor_pane_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        // 绑定的 shell 被删掉时退回默认 —— 总比不开好,用户在桌面看得到实情
        // (判据与移动端那条同一个 `resolve_shell`)
        let shell = self.resolve_shell(launcher.shell.as_deref())?;
        let pane_id = self.new_terminal(project_id, Some(shell), anchor_pane_id, window, cx)?;
        self.rename_pane(project_id, &pane_id, &launcher.name, cx);
        self.write_launcher_command(project_id, &pane_id, &launcher.command, cx);
        Some(pane_id)
    }

    /// 新建一个终端**面板**并按 AI 启动器把 agent 拉起来。
    /// 与 [`new_terminal_from_launcher`] 同,只是落点是新面板而非当前面板的 tab 栏。
    ///
    /// [`new_terminal_from_launcher`]: Self::new_terminal_from_launcher
    pub fn new_panel_from_launcher(
        &mut self,
        project_id: &str,
        launcher: &AiLauncher,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let shell = self.resolve_shell(launcher.shell.as_deref())?;
        let pane_id = self.new_panel(project_id, Some(shell), window, cx)?;
        self.rename_pane(project_id, &pane_id, &launcher.name, cx);
        self.write_launcher_command(project_id, &pane_id, &launcher.command, cx);
        Some(pane_id)
    }

    /// 把启动器命令连同回车写进 pane。
    ///
    /// ⚠️ 必须走 [`write_to_pane`] 而不是裸 PTY 写:AI 会话身份靠**输入检测**建立,
    /// 只有「往 shell 里敲进启动命令并回车」这条路能让 pane 进入 AI 会话状态。
    /// 把 AI CLI 当成 PTY 根程序 spawn(`shell -c "claude"`)会绕开检测,拿不到
    /// 状态徽章与对话镜像 —— 这是 ADR 0002 定下的纪律,别改。
    ///
    /// PTY 内核缓冲 stdin,shell 就绪前写入不丢(与移动端发起会话同一时序)。
    /// 写不进去时**保留 pane**:用户回头能看到它卡在哪。
    ///
    /// [`write_to_pane`]: Self::write_to_pane
    fn write_launcher_command(
        &mut self,
        project_id: &str,
        pane_id: &str,
        command: &str,
        cx: &mut Context<Self>,
    ) {
        self.write_to_pane(project_id, pane_id, &format!("{command}\r"), cx);
    }

    /// 新建终端并指定启动目录。
    ///
    /// 单独一个入口是因为 `claude --resume` 只认「启动目录」对应的会话桶 ——
    /// 子目录里起的会话在项目根恢复会报 `No conversation found`
    /// (对应 `src/utils/sessionJump.ts:90-99`)。除此之外与 [`new_terminal`] 同。
    ///
    /// [`new_terminal`]: Self::new_terminal
    pub fn new_terminal_with_cwd(
        &mut self,
        project_id: &str,
        shell: Option<ShellConfig>,
        anchor_pane_id: Option<String>,
        cwd: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let project = self.project(project_id)?.clone();
        let shell = shell.or_else(|| self.resolve_shell(None))?;
        let pane = self.spawn_pane(&project, &shell, cwd, cx)?;
        let pane_id = pane.id.clone();

        // 缺省锚点与快捷键取目标同一条回落链(`active_pane_id`)
        let anchor = anchor_pane_id.or_else(|| self.active_pane_id(project_id));
        // worktree 项目屏上只有关联页签时,第一个终端落进那一组(同一个叶子 id,见 `worktree_link`)
        let host_id = self.first_leaf_id_for(project_id);
        let state = self.project_states.get_mut(project_id)?;
        if state.panels.is_empty() {
            let panel = ProjectPanel::new(super::worktree_link::first_panel_leaf(host_id, pane));
            state.active_panel_id = Some(panel.id.clone());
            state.panels.push(panel);
        } else {
            // 锚点在哪个面板就落哪个面板(缺省的焦点 pane 就在活动面板上),
            // 锚点失效则回落活动面板
            let anchor = anchor.filter(|id| state.pane(id).is_some());
            let target = anchor
                .as_deref()
                .and_then(|id| state.panel_id_of_pane(id))
                .map(str::to_string)
                .or_else(|| state.active_panel().map(|p| p.id.clone()))?;
            let layout = &mut state.panel_mut(&target)?.layout;
            layout.append_pane(anchor.as_deref(), pane);
        }
        self.after_layout_change(project_id, cx);
        self.focus_pane(project_id, &pane_id, window, cx);
        Some(pane_id)
    }

    /// 在指定 pane 处分屏。分屏继承源 pane 的 cwd 覆盖。
    pub fn split_pane(
        &mut self,
        project_id: &str,
        pane_id: &str,
        direction: SplitDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        self.split_pane_with_cwd(project_id, pane_id, direction, None, window, cx)
    }

    /// 分屏并**显式指定**新 PTY 的启动目录。
    ///
    /// 单独一个入口是给「分支会话到新分屏」用的:fork 出的会话必须落在源会话
    /// 记录的目录(`splitPane(…, { cwd })` 的等价物),见 [`resolve_fork_cwd`]。
    /// `cwd = None` 时与 [`split_pane`] 完全相同 —— 继承源 pane 的 cwd 覆盖
    /// (worktree 终端分出来的屏理应还在 worktree 里)。
    ///
    /// [`split_pane`]: Self::split_pane
    pub fn split_pane_with_cwd(
        &mut self,
        project_id: &str,
        pane_id: &str,
        direction: SplitDirection,
        cwd: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let project = self.project(project_id)?.clone();
        let (shell, inherited_cwd) = self.inherited_launch(project_id, pane_id)?;
        let source_cwd = cwd.or(inherited_cwd);

        let pane = self.spawn_pane(&project, &shell, source_cwd, cx)?;
        let new_pane_id = pane.id.clone();
        let new_leaf = SplitNode::leaf(pane);

        let state = self.project_states.get_mut(project_id)?;
        // 在目标 pane 所在的面板里分屏;pane 没了(含整个面板没了)与树变换
        // 未命中同一档处置 —— 回收无处安放的新 PTY
        let inserted = state
            .layout_of_pane_mut(pane_id)
            .map(|layout| layout.insert_split(pane_id, direction, new_leaf))
            .unwrap_or(false);
        if !inserted {
            // 目标 pane 在起 PTY 期间被关掉了 —— 新 PTY 无处安放,显式回收,
            // 否则后端留一个谁也看不见、谁也杀不掉的孤儿子进程。
            let orphan: Vec<u32> = self
                .sessions
                .keys()
                .copied()
                .filter(|id| !self.pty_in_any_layout(*id))
                .collect();
            for id in orphan {
                self.dispose_terminal(id, cx);
            }
            return None;
        }
        // 最大化状态下分出来的新格落在**被隐藏的整树**里,看不见会让人以为分屏坏了
        // —— 先自动还原(原版 `paneActions.ts::splitPane` 尾部同一句)
        self.clear_maximized(project_id);
        self.after_layout_change(project_id, cx);
        self.focus_pane(project_id, &new_pane_id, window, cx);
        Some(new_pane_id)
    }

    /// 从源 pane 继承什么来起新终端:它的 shell(按名字回查,已被删掉就退回默认)与它的
    /// cwd 覆盖(worktree 终端分出来 / 复制出来的理应还在 worktree 里)。
    ///
    /// 分屏与「复制此终端」**共用这一处**,两个入口对「新终端像谁」不会有两套看法。
    /// 源 pane 已经不在了返回 `None`:没有可继承的东西,也就不该起 PTY。
    fn inherited_launch(
        &self,
        project_id: &str,
        pane_id: &str,
    ) -> Option<(ShellConfig, Option<String>)> {
        let source = self.project_states.get(project_id)?.pane(pane_id)?;
        let cwd = source.cwd.clone();
        let shell = self.resolve_shell(Some(&source.shell_name))?;
        Some((shell, cwd))
    }

    /// 「复制此终端」(页签右键):在源 pane 所在的那一组里新开一个页签,shell 与 cwd 的
    /// 继承口径与分屏相同([`Self::inherited_launch`]),落点则与 tab 栏的「+」相同
    /// ([`Self::new_terminal_with_cwd`],锚点是源 pane)。
    ///
    /// **只继承「同一个 shell、同一个目录」**:不带 AI 会话身份、不带自定义名、不往新终端
    /// 里写任何命令。远程项目照常走 `start_pty` 的 ssh 分支,与「+」开出来的远程终端同一条路。
    ///
    /// 新页签落在源 pane 那一组,而这一组可能此刻看不见(终端列表竖条里右键的别的面板、
    /// 铺满时缩在折叠条里的组),所以收尾走 [`Self::jump_to_pane`]:切面板、让那一组接管铺满、
    /// 激活 —— 开出来的终端一定在眼前。
    pub fn duplicate_pane(
        &mut self,
        project_id: &str,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let (shell, cwd) = self.inherited_launch(project_id, pane_id)?;
        let anchor = Some(pane_id.to_string());
        let new_pane =
            self.new_terminal_with_cwd(project_id, Some(shell), anchor, cwd, window, cx)?;
        self.jump_to_pane(project_id, &new_pane, window, cx);
        Some(new_pane)
    }

    // === pane 拖拽移动 / 合并 / 重排(v0.14.0)===

    /// 拖拽移动 pane:`Center` 并入目标组的 tab 栏,四边在目标组对应方向分屏。
    /// 对应 `paneActions.ts::movePane`。
    ///
    /// 树变换是纯函数([`SplitNode::move_pane_in_layout`]),返回 `None` = 拖回
    /// 原位,这里直接不写 —— 不写就不落盘、不 notify,一次无效拖拽零副作用。
    pub fn move_pane(
        &mut self,
        project_id: &str,
        pane_id: &str,
        target_pane_id: &str,
        zone: DropZone,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 拖拽只发生在看得见的那棵树上 —— 源与目标都在活动面板里
        let Some(next) = self
            .project_states
            .get(project_id)
            .and_then(|s| s.active_layout())
            .and_then(|l| l.move_pane_in_layout(pane_id, target_pane_id, zone))
        else {
            return;
        };
        if let Some(state) = self.project_states.get_mut(project_id)
            && let Some(layout) = state.active_layout_mut()
        {
            *layout = next;
        }
        // 与 split_pane 同一处置:最大化状态下四边分屏会落进隐藏的整树,先还原。
        // `move_pane_to_tab` **不需要** —— 最大化时 tab 栏只能同组重排,结果就在眼前。
        self.clear_maximized(project_id);
        self.after_layout_change(project_id, cx);
        self.focus_pane(project_id, pane_id, window, cx);
    }

    /// 拖到 tab 栏的精确落位:同组前后换位,跨组按插入位并入并激活。
    /// 对应 `paneActions.ts::movePaneToTab`。
    pub fn move_pane_to_tab(
        &mut self,
        project_id: &str,
        pane_id: &str,
        anchor_pane_id: &str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(next) = self
            .project_states
            .get(project_id)
            .and_then(|s| s.active_layout())
            .and_then(|l| l.move_pane_to_tab_index(pane_id, anchor_pane_id, index))
        else {
            return;
        };
        if let Some(state) = self.project_states.get_mut(project_id)
            && let Some(layout) = state.active_layout_mut()
        {
            *layout = next;
        }
        self.after_layout_change(project_id, cx);
        self.focus_pane(project_id, pane_id, window, cx);
    }

    // === 双击最大化(v0.14.0,纯运行时状态)===

    /// 当前被最大化的 pane。**只在布局真的分了屏时才作数** —— 单格布局下
    /// 「最大化」没有意义,原版 `TerminalArea.tsx` 也是拿 `layout.type === 'split'`
    /// 与门之后才去找那个叶子的。
    pub fn maximized_pane_id(&self, project_id: &str) -> Option<&str> {
        let state = self.project_states.get(project_id)?;
        let layout = state.active_layout()?;
        if !matches!(layout, SplitNode::Split { .. }) {
            return None;
        }
        state.maximized_pane_id.as_deref()
    }

    /// 双击 tab 栏空白处 / 点最大化钮的落点,对应 `PaneGroup.tsx::toggleMaximize`:
    /// **本组**已经是最大化的那一组就还原,否则把本组铺满(仅当真的分了屏)。
    ///
    /// 判据落在**叶子**上而不是 pane 上 —— 最大化之后在组内切了 tab,
    /// `maximized_pane_id` 还指着切换前那个 pane,但用户看到的仍是这一组铺满,
    /// 这时再双击一次理应还原(拿 pane id 直接比会变成「换成另一个 pane」)。
    pub fn toggle_maximized_leaf(
        &mut self,
        project_id: &str,
        anchor_pane_id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.project_states.get(project_id) else {
            return;
        };
        let Some(layout) = state.active_layout() else {
            return;
        };
        let anchor_leaf = layout.leaf_of_pane(anchor_pane_id).map(|l| l.id().to_string());
        let current_leaf = state
            .maximized_pane_id
            .as_deref()
            .and_then(|id| layout.leaf_of_pane(id))
            .map(|l| l.id().to_string());
        let is_split = matches!(layout, SplitNode::Split { .. });

        if anchor_leaf.is_some() && anchor_leaf == current_leaf {
            self.set_maximized(project_id, None, cx);
        } else if is_split {
            self.set_maximized(project_id, Some(anchor_pane_id), cx);
        }
    }

    /// 切换最大化的底层写入。逐字照抄 `store.ts::toggleMaximizedPane` 的三态口径
    /// ([`next_maximized`])。
    ///
    /// ⚠️ 原版在这里还挂了一段 `suppress-pane-enter`(最大化/还原会让 React 重挂
    /// `PaneGroup`,整树的淡入动画会重播成满屏闪动)。GPUI 侧**结构性不需要**:
    /// 进场动画的进度表按 `项目\u{1}叶子` 索引且不按帧回收,同一个叶子换个容器
    /// 渲染时拿到的还是那条早就跑完的进度(见 `terminal_area::wrap_pane_enter`)。
    fn set_maximized(&mut self, project_id: &str, pane_id: Option<&str>, cx: &mut Context<Self>) {
        let Some(state) = self.project_states.get_mut(project_id) else {
            return;
        };
        let next = next_maximized(state.maximized_pane_id.as_deref(), pane_id);
        if state.maximized_pane_id == next {
            return;
        }
        state.maximized_pane_id = next;
        cx.changed(StoreEvent::LayoutChanged);
    }

    /// 无条件还原(分屏 / 拖拽移动落地前调),不 notify —— 调用方随后都会走
    /// `after_layout_change`,那里统一 notify。
    fn clear_maximized(&mut self, project_id: &str) {
        if let Some(state) = self.project_states.get_mut(project_id) {
            state.maximized_pane_id = None;
        }
    }

    /// 关闭一个 pane:回收 PTY,再把它从所在面板的树里摘掉
    /// (面板随最后一个 pane 一起消失;面板全没了 = 项目回到空态)。
    ///
    /// 关掉的是逻辑焦点所在的 pane 时,逻辑焦点交给接手的那个
    /// ([`SplitNode::takeover_after_removal`]:同组眼前那个 tab,整组没了就是相邻那一组)。
    /// 这里只改**逻辑**焦点 —— 手上没有 `Window`;键盘焦点的交接在关闭入口
    /// (`pane_actions::close_after_prompt`)与 Workspace 的「焦点落空」兜底里做。
    pub fn close_pane(&mut self, project_id: &str, pane_id: &str, cx: &mut Context<Self>) {
        let (pty_id, agent_sid) = self
            .project_states
            .get(project_id)
            .and_then(|s| s.pane(pane_id))
            .map(|p| (p.pty_id, p.agent_session_id.clone()))
            .unwrap_or((None, None));
        // 接手的要在**摘之前**的树上算(摘完就不知道它原来挨着谁了)
        let takeover = self
            .project_states
            .get(project_id)
            .and_then(|s| s.layout_of_pane(pane_id))
            .and_then(|l| l.takeover_after_removal(pane_id));
        if let Some(pty_id) = pty_id {
            self.dispose_terminal(pty_id, cx);
        }
        if let Some(sid) = agent_sid {
            self.dispose_agent_session(&sid, cx);
        }
        let Some(state) = self.project_states.get_mut(project_id) else {
            return;
        };
        state.remove_pane(pane_id);
        // 接手的不在活动面板上(关掉的是活动面板的最后一个 pane,活动指针挪到了邻位面板;
        // 或者关的是后台面板里的)时,改由活动面板自己的回落链定
        let next = takeover
            .filter(|id| state.active_layout().is_some_and(|l| l.pane(id).is_some()))
            .or_else(|| {
                let remembered = state.last_focused_pane_id.as_deref();
                state.active_layout()?.target_pane(None, remembered)
            });
        if state.last_focused_pane_id.as_deref() == Some(pane_id) {
            state.last_focused_pane_id = next.clone();
        }
        if self.focused_pane_id.as_deref() == Some(pane_id) {
            self.focused_pane_id = next;
            // notify 由下面的 `after_layout_change` 统一收尾
            cx.emit(StoreEvent::FocusedPaneChanged);
        }
        // 关掉的可能是活动面板的最后一个 pane → 活动指针挪到了邻位面板,
        // 而那个面板可能是恢复出来、从没显示过的(pane 还没有 PTY)—— 补起来
        self.hydrate_project(project_id, cx);
        self.after_layout_change(project_id, cx);
    }

    /// 关掉某个 pane **所在的整组**(Ctrl+Shift+W 的落点)。
    pub fn close_leaf_of_pane(&mut self, project_id: &str, pane_id: &str, cx: &mut Context<Self>) {
        let leaf_id = self
            .project_states
            .get(project_id)
            .and_then(|s| s.leaf_of_pane(pane_id))
            .map(|node| node.id().to_string());
        if let Some(leaf_id) = leaf_id {
            self.close_leaf(project_id, &leaf_id, cx);
        }
    }

    /// 关闭一整个叶子(它的全部 tab)。
    pub fn close_leaf(&mut self, project_id: &str, leaf_id: &str, cx: &mut Context<Self>) {
        let pane_ids: Vec<String> = self
            .project_states
            .get(project_id)
            .and_then(|s| s.node(leaf_id))
            .map(|node| match node {
                SplitNode::Leaf { panes, .. } => panes.iter().map(|p| p.id.clone()).collect(),
                _ => Vec::new(),
            })
            .unwrap_or_default();
        for pane_id in pane_ids {
            self.close_pane(project_id, &pane_id, cx);
        }
    }

    /// 激活叶子里的某个 tab 并把焦点交给它。
    pub fn activate_pane(
        &mut self,
        project_id: &str,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 切走之前把上一个 pane 的 IME 预编辑串收掉,否则组合中失焦会在画面上
        // 留一串下划线残影(而且那次组合的候选框还挂在旧位置)。
        self.clear_preedit_of_focused(cx);
        // 目标 pane 可能在别的面板上(跳待办/会话跳转/未读完成都按 pane 定位)——
        // 先把那个面板切成活动的,否则「跳过去了但画面没变」
        let owner_panel = self
            .project_states
            .get(project_id)
            .and_then(|s| s.panel_id_of_pane(pane_id))
            .map(str::to_string);
        if let Some(panel_id) = owner_panel {
            self.set_active_panel(project_id, &panel_id, cx);
        }
        // worktree 项目里点回宿主组自己的页签:摆在前面的关联页签让位(见 `worktree_link`)。
        // 布局变化由下面那条 `LayoutChanged` 一并带出
        self.drop_linked_front_for(project_id, pane_id);
        if let Some(state) = self.project_states.get_mut(project_id)
            && let Some(layout) = state.layout_of_pane_mut(pane_id)
        {
            layout.activate_pane(pane_id);
            // 活动 tab 变了是布局变化;notify 由下面的 `focus_pane` 收尾
            cx.emit(StoreEvent::LayoutChanged);
        }
        self.focus_pane(project_id, pane_id, window, cx);
        self.save_project_layout_soon(project_id, cx);
    }

    /// 定位到一个已开的 pane:切项目 → 切面板 → 最大化时让它那一组接管铺满 → 激活。
    /// pane 已经不在了(调用方手上的候选是上一帧算的)就什么都不做,不会留下指向
    /// 空 pane 的焦点。
    ///
    /// 比 [`Self::activate_pane`] 多的那一步:别的组正铺满时,目标缩在折叠条里,只激活
    /// 的话焦点落在屏幕上看不见的那格。顺序与折叠条点击(`take_over_maximized`)相同:
    /// 先换铺满再激活。判据看的是活动面板的布局,所以面板要先切(换面板本身也会把
    /// 最大化收掉)。
    pub fn jump_to_pane(
        &mut self,
        project_id: &str,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel_id) = self
            .project_states
            .get(project_id)
            .and_then(|s| s.panel_id_of_pane(pane_id))
            .map(str::to_string)
        else {
            return;
        };
        self.set_active_project(project_id, cx);
        self.set_active_panel(project_id, &panel_id, cx);
        let folded = self
            .project_states
            .get(project_id)
            .and_then(|s| s.active_layout())
            .is_some_and(|layout| {
                folded_by_maximize(layout, self.maximized_pane_id(project_id), pane_id)
            });
        if folded {
            self.toggle_maximized_leaf(project_id, pane_id, cx);
        }
        self.activate_pane(project_id, pane_id, window, cx);
    }

    /// 叶内环形切 tab(Ctrl+Tab / Ctrl+Shift+Tab)。
    ///
    /// 组里只有这一个 tab 时改为**切到相邻分组**(布局树 DFS 序循环,见
    /// [`SplitNode::adjacent_leaf_pane`]):每组一个 tab 的分屏布局里,叶内循环永远原地
    /// 不动,按了没反应。落点走 [`Self::jump_to_pane`] —— 别的组正铺满时目标缩在折叠条里,
    /// 只激活的话焦点会落在看不见的那一格。只有一组时照旧什么也不做。
    pub fn cycle_pane(
        &mut self,
        project_id: &str,
        from_pane_id: &str,
        delta: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(layout) = self
            .project_states
            .get(project_id)
            .and_then(|s| s.layout_of_pane(from_pane_id))
        else {
            return;
        };
        if let Some(target) = layout.cycle_target(from_pane_id, delta) {
            self.activate_pane(project_id, &target, window, cx);
            return;
        }
        let single_tab = matches!(
            layout.leaf_of_pane(from_pane_id),
            Some(SplitNode::Leaf { panes, .. }) if panes.len() == 1
        );
        let neighbour = single_tab
            .then(|| layout.adjacent_leaf_pane(from_pane_id, delta))
            .flatten();
        if let Some(target) = neighbour {
            self.jump_to_pane(project_id, &target, window, cx);
        }
    }

    /// 把 pane 在自己那一组的 tab 栏里左移 / 右移一格(Ctrl+Shift+PageUp / PageDown)。
    /// 到头不循环;激活 tab 与焦点都不动,只是换位,随布局落盘。
    pub fn move_pane_within_leaf(
        &mut self,
        project_id: &str,
        pane_id: &str,
        delta: i32,
        cx: &mut Context<Self>,
    ) {
        let moved = self
            .project_states
            .get_mut(project_id)
            .and_then(|s| s.layout_of_pane_mut(pane_id))
            .is_some_and(|layout| layout.move_pane_by(pane_id, delta));
        if moved {
            self.after_layout_change(project_id, cx);
        }
    }

    /// 选中叶内第 `index` 个 tab(Ctrl+1..9,**1-based**)。越界不动。
    pub fn select_pane_by_index(
        &mut self,
        project_id: &str,
        from_pane_id: &str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = self
            .project_states
            .get(project_id)
            .and_then(|s| s.layout_of_pane(from_pane_id))
            .and_then(|l| l.pane_at_index(from_pane_id, index));
        if let Some(target) = target {
            self.activate_pane(project_id, &target, window, cx);
        }
    }

    /// 把当前焦点 pane 的 IME 预编辑串收掉(切 tab / 关 pane 之前)。
    fn clear_preedit_of_focused(&mut self, cx: &mut Context<Self>) {
        let Some(pane_id) = self.focused_pane_id.clone() else {
            return;
        };
        let pty_id = self
            .project_states
            .values()
            .find_map(|s| s.pane(&pane_id).and_then(|p| p.pty_id));
        if let Some(entity) = pty_id.and_then(|id| self.terminals.get(&id)).cloned() {
            entity.update(cx, |pane, cx| pane.clear_preedit(cx));
        }
    }

    /// 把键盘焦点交给某个 pane。
    pub fn focus_pane(
        &mut self,
        project_id: &str,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_subagent_pane(pane_id) {
            self.focus_subagent_pane(pane_id, window, cx);
            return;
        }
        self.focused_pane_id = Some(pane_id.to_string());
        if let Some(state) = self.project_states.get_mut(project_id) {
            state.last_focused_pane_id = Some(pane_id.to_string());
        }
        // 焦点给到它 = 用户看到它了:页签上「做完了还没看」的绿点就此熄灭。窗口不在
        // 前台时(启动时还原焦点等)人并没有在看,不算。绿点只有渲染在读,变化由下面
        // 这条 `FocusedPaneChanged` 带着重绘,不必另发账本事件
        if self.window_focused {
            self.done.mark_seen(pane_id);
        }
        let (pty_id, agent_sid) = self
            .project_states
            .get(project_id)
            .and_then(|s| s.pane(pane_id))
            .map(|p| (p.pty_id, p.agent_session_id.clone()))
            .unwrap_or((None, None));
        if let Some(sid) = agent_sid {
            if let Some(view) = self.ensure_agent_view(&sid, window, cx) {
                // 推迟到本轮更新之后：这里还在 AppStore 的 update 里，`on_activated` 刷新行时要
                // `store.read`，同步调用会双重借用 panic（审批卡连同带焦点的理由框一起被移除 →
                // 焦点兜底回到这个 pane → 正撞上会话刚变，12-10 E2E 复现）
                window.defer(cx, move |window, cx| {
                    view.update(cx, |view, cx| view.on_activated(window, cx));
                });
            }
        } else if let Some(entity) = pty_id.and_then(|id| self.terminals.get(&id)) {
            entity.update(cx, |pane, cx| pane.focus(window, cx));
        }
        cx.changed(StoreEvent::FocusedPaneChanged);
    }

    /// 键盘焦点进了某个终端(`PaneEvent::Focused`):逻辑焦点跟上,不再动键盘焦点本身。
    ///
    /// 绝大多数路径本来就走 [`Self::focus_pane`](已经记过,这里对上即返回);这里接住绕开它的
    /// 那几条 —— `TerminalView` 按下左键就自己抢焦点,而 pane 那一格「点一下记逻辑焦点」要等
    /// 松手凑成点击,拖选松手落在别的分屏上就凑不成。不跟上的话打字进了 A,快捷键与多分屏的
    /// 焦点组却还在上一组。只认活动项目里的终端(键盘焦点进得去的也只有画在屏上的这些)。
    /// 与 `focus_pane` 同口径:焦点给到谁,谁就算看过(页签上的绿点熄灭)。
    pub(super) fn note_terminal_focused(&mut self, pty_id: u32, cx: &mut Context<Self>) {
        let Some((project_id, pane_id)) = find_pane_of_pty(&self.project_states, pty_id) else {
            return;
        };
        // 关联进活动 worktree 项目的终端同样画在屏上(见 `worktree_link`)
        if self.active_project_id.as_deref() != Some(project_id.as_str())
            && !self.is_linked_into_active(&pane_id)
        {
            return;
        }
        let Some(state) = self.project_states.get_mut(&project_id) else {
            return;
        };
        if self.focused_pane_id.as_deref() == Some(pane_id.as_str())
            && state.last_focused_pane_id.as_deref() == Some(pane_id.as_str())
        {
            return;
        }
        state.last_focused_pane_id = Some(pane_id.clone());
        if self.window_focused {
            self.done.mark_seen(&pane_id);
        }
        self.focused_pane_id = Some(pane_id);
        cx.changed(StoreEvent::FocusedPaneChanged);
    }

    /// 当前项目里该操作哪个 pane —— 全部快捷键动作(Workspace 的 `target_pane`)与
    /// 键盘焦点落空后的去处共用这一份。回落链见 [`SplitNode::target_pane`]:逻辑焦点 →
    /// 这个项目上次聚焦的 → 活动面板第一个分组的激活页签。旧版 `resolveActivePane` 以 DOM
    /// 焦点为准、只有首尾两档;中间那档接住「切项目回来时焦点还指着别的项目」。
    pub fn active_pane_id(&self, project_id: &str) -> Option<String> {
        let state = self.project_states.get(project_id)?;
        state.active_layout()?.target_pane(
            self.focused_pane_id.as_deref(),
            state.last_focused_pane_id.as_deref(),
        )
    }

    /// 键盘焦点此刻在哪个终端里(终端视图本身或挂在它下面的元素)。不在任何终端里
    /// 返回 `None`。关闭入口在关之前拿它记一笔:关掉的是不是正拿着键盘焦点的那个
    /// (见 `pane_actions::close_after_prompt`)。
    ///
    /// 只看焦点句柄表,**不碰终端实体**:退出条上的「关闭」就跑在那个终端自己的 update 里。
    pub fn focused_terminal(&self, window: &Window, cx: &App) -> Option<u32> {
        self.terminal_focus
            .iter()
            .find(|(_, focus)| {
                focus
                    .upgrade()
                    .is_some_and(|focus| focus.contains_focused(window, cx))
            })
            .map(|(pty_id, _)| *pty_id)
    }

    /// 键盘焦点此刻是否落在某个活着的 pane（终端视图或 GUI Agent 会话视图）内；
    /// 返回其稳定键，供关闭入口判「关完后要不要把焦点交接给接手者」。
    pub fn focused_pane_live_key(&self, window: &Window, cx: &App) -> Option<String> {
        if let Some(pty_id) = self.focused_terminal(window, cx) {
            return Some(format!("pty:{pty_id}"));
        }
        self.focused_agent_session(window, cx)
            .map(|sid| sid.tracker_id())
    }

    /// 校验 [`Self::focused_pane_live_key`] 记下的键此刻是否还活着。
    pub fn is_pane_live_key_alive(&self, key: &str) -> bool {
        if let Some(raw) = key.strip_prefix("pty:") {
            return raw
                .parse::<u32>()
                .ok()
                .is_some_and(|pty_id| self.terminals.contains_key(&pty_id));
        }
        mt_app_core::agent_session::AgentSessionId::from_tracker_id(key)
            .is_some_and(|sid| self.agent_views.contains_key(&sid))
    }

    /// 应用退出:关掉全部终端里的内置 SSH 会话(远程项目 pane 的基底、右键「SSH 连接」的
    /// 接管层),不画、不报。关闭序列入队即返回,见 `TerminalSession::close_ssh_sessions`。
    pub fn close_ssh_sessions(&mut self, _cx: &mut Context<Self>) {
        for session in self.sessions.values() {
            session.close_ssh_sessions();
        }
    }

    /// 把一段文本当作用户键入写进某个 pane。
    ///
    /// 直接走无 GPUI 的 `TerminalSession::write`：即使当前无窗口/无视图也能正常写入并保留
    /// AI 输入旁路与接管路由。
    pub fn write_to_pane(
        &mut self,
        project_id: &str,
        pane_id: &str,
        text: &str,
        _cx: &mut Context<Self>,
    ) -> bool {
        let Some(session) = self.session_of_pane(project_id, pane_id) else {
            return false;
        };
        session.write(text.as_bytes());
        true
    }

    /// 把一段文本当作一条完整消息提交给某个 pane 里正在跑的 AI
    /// (`TerminalSession::submit_prompt`)。普通 shell 用 [`Self::write_to_pane`]。
    pub fn submit_to_pane(&self, project_id: &str, pane_id: &str, text: &str) -> bool {
        let Some(session) = self.session_of_pane(project_id, pane_id) else {
            return false;
        };
        session.submit_prompt(text);
        true
    }

    fn session_of_pane(&self, project_id: &str, pane_id: &str) -> Option<Arc<TerminalSession>> {
        let pty_id = self
            .project_states
            .get(project_id)
            .and_then(|s| s.pane(pane_id))
            .and_then(|p| p.pty_id)?;
        self.sessions.get(&pty_id).cloned()
    }

    /// 分屏分隔条拖动后的比例回写。
    pub fn set_split_sizes(
        &mut self,
        project_id: &str,
        node_id: &str,
        sizes: Vec<f64>,
        cx: &mut Context<Self>,
    ) {
        let changed = self
            .project_states
            .get_mut(project_id)
            .and_then(|s| s.node_mut(node_id))
            .map(|node| match node {
                SplitNode::Split {
                    sizes: current,
                    children,
                    ..
                } => {
                    if sizes.len() != children.len() || *current == sizes {
                        false
                    } else {
                        *current = sizes;
                        true
                    }
                }
                SplitNode::Leaf { .. } => false,
            })
            .unwrap_or(false);
        if changed {
            self.save_project_layout_soon(project_id, cx);
        }
    }

    /// 恢复出来的布局里,pane 还没有 PTY(重启后 PTY 当然不在了)。
    /// 项目第一次被显示时把它们补起来 —— 与旧版「PaneGroup 懒创建」同一时机。
    ///
    /// # AI 自动续接
    ///
    /// 逐条搬运 `src/components/PaneGroup.tsx` 的那个 effect 与
    /// `src/utils/aiResume.ts`:
    ///
    /// 1. **起 PTY 的目录**用会话记录的 cwd —— `claude --resume` 只认「启动目录」
    ///    对应的会话桶,起于子目录的会话在项目根恢复会报 `No conversation found`;
    ///    但 **pane 自己的 cwd 优先**(那是用户显式给这个 pane 定的目录,worktree
    ///    终端靠它),会话 cwd 只在 pane 没指定时兜底;
    /// 2. 存量记录没有 cwd 时向 `mt_ai` 反查 jsonl,查到随身份写回并持久化,
    ///    下次重启免查;codex 会话不按目录分桶,不反查。**反查是同步翻盘,与 spawn
    ///    一起在后台跑**(先反查、定 cwd、再 spawn),写回在回填之后
    ///    ([`Self::apply_resume_cwd`]);多个 pane 之间互不等待;
    /// 3. 写完 resume **只清 `resume_pending`、保留 `ai_session`** ——
    ///    codex resume 不会重新上报 SessionStart,身份清了第二次重启就断代;
    /// 4. 否决条件全在 [`resolve_auto_resume_command`]。
    pub fn hydrate_project(&mut self, project_id: &str, cx: &mut Context<Self>) {
        let Some(project) = self.project(project_id).cloned() else {
            return;
        };
        // SSH 远程项目的 PTY 是 ssh 启动器,启动初期可能停在口令交互上,预写的
        // 命令会被当口令消费;远端会话身份也不来自本机 hook(mt-ssh 尚未进
        // crates/,这里只把这条守卫先立住)。
        let remote = project.ssh_connection_id.is_some();
        // 缺省开启(`config.aiAutoResume`)
        let auto_resume = self.config.ai_auto_resume.unwrap_or(true);

        struct Pending {
            pane_id: String,
            shell_name: String,
            cwd: Option<String>,
            ai_session: Option<AiSessionRef>,
            resume_pending: bool,
        }
        // 只补**活动面板**:后台面板与后台项目同一档懒创建时机,
        // 切过去(`set_active_panel`)才起 PTY
        let pending: Vec<Pending> = self
            .project_states
            .get(project_id)
            .and_then(|s| s.active_layout())
            .map(|l| {
                l.panes()
                    .into_iter()
                    // GUI Agent 会话 tab 不起 PTY；status == error 的终端 pane 也不重开
                    .filter(|p| {
                        !p.is_agent() && p.pty_id.is_none() && p.status != PaneStatus::Error
                    })
                    .map(|p| Pending {
                        pane_id: p.id.clone(),
                        shell_name: p.shell_name.clone(),
                        cwd: p.cwd.clone(),
                        ai_session: p.ai_session.clone(),
                        resume_pending: p.resume_pending,
                    })
                    .collect()
            })
            .unwrap_or_default();
        if pending.is_empty() {
            return;
        }

        for item in pending {
            let Some(shell) = self.resolve_shell(Some(&item.shell_name)) else {
                // 一个 shell 都没有 —— 旧版把 pane 标成 error 而不是静默跳过
                if let Some(state) = self.project_states.get_mut(project_id)
                    && let Some(pane) = state.pane_mut(&item.pane_id)
                {
                    pane.status = PaneStatus::Error;
                    // notify 在循环后统一收尾
                    cx.emit(StoreEvent::PaneStatusChanged);
                }
                continue;
            };

            // 这一轮要不要续接(开关 + 标记 + 远程),决定了会不会去查会话 cwd
            let session = (auto_resume && item.resume_pending && !remote)
                .then(|| item.ai_session.clone())
                .flatten();
            let command = resolve_auto_resume_command(
                auto_resume,
                item.resume_pending,
                item.ai_session.as_ref(),
                remote,
            );
            // 会话 cwd 的反查是同步翻盘,与 spawn 进同一个后台任务:先定启动目录
            // (pane cwd 优先、会话 cwd 兜底)、再起 PTY(见 `decide_resume_cwd`)。
            // 反查所得只在真要续接时交回写回 —— 与挪后台之前同一口径。
            let resume = session.map(|session| ResumeLookup {
                session,
                write_back: command.is_some(),
            });

            // `pty_id` 在这里**同步**分好并落到 pane 上:hydrate 被重复触发(来回切
            // 项目 / 关 pane 后补起活动面板)时,上面 `pty_id.is_none()` 那道过滤照样
            // 挡得住,同一个 pane 不会被起两次
            let pty_id = self.start_pty_with(&project, &shell, item.cwd.as_deref(), resume, cx);
            if let Some(state) = self.project_states.get_mut(project_id)
                && let Some(pane) = state.pane_mut(&item.pane_id)
            {
                pane.pty_id = Some(pty_id);
            }

            let Some(command) = command else {
                continue;
            };

            // 先清标记再写命令(顺序同旧版):标记的语义是「这个 pane 还没续过」。
            // 反查所得 cwd 的写回依赖后台结果,挪到了回填之后
            // (`PaneEvent::ResumeCwd` → `apply_resume_cwd`)。
            if let Some(state) = self.project_states.get_mut(project_id)
                && let Some(pane) = state.pane_mut(&item.pane_id)
            {
                pane.resume_pending = false;
            }
            // PTY 还在后台起:命令进 pane 的写入队列,而且**排在队首**(pane 刚建出来,
            // 这之间没有任何别的写入能插进来),回填时第一个冲刷 —— 用户抢先敲的字
            // 只会落在它后面,拼不坏续接命令。PTY 内核缓冲 stdin,shell 就绪前写入
            // 不丢(与移动端发起会话同一时序)。
            // 走 `write_to_pane` 而不是裸 PTY 写:AI 输入检测那一路要看得见这条命令,
            // pane 才会正常进入 AI 会话状态(检测照旧当场跑,不等回填)。
            self.write_to_pane(project_id, &item.pane_id, &format!("{command}\r"), cx);
        }
        // PTY 绑定 + 续接标记都是布局数据(中转的活 PTY 镜像、pane 的 PTY 编号靠它)
        cx.changed(StoreEvent::LayoutChanged);
    }

    /// 起 PTY 并拼出 `PaneState`。
    // 拆分前是私有方法;调用点在 `store::layout`(挂后台 pane / 新建面板),升到 `pub(super)`。
    pub(super) fn spawn_pane(
        &mut self,
        project: &ProjectConfig,
        shell: &ShellConfig,
        cwd_override: Option<String>,
        cx: &mut Context<Self>,
    ) -> Option<PaneState> {
        let pty_id = self.start_pty(project, shell, cwd_override.as_deref(), cx);
        let mut pane = PaneState::new(shell.name.clone());
        pane.pty_id = Some(pty_id);
        pane.cwd = cwd_override;
        Some(pane)
    }

    /// 真正起一个 PTY + 终端视图,返回 pane 编号。
    ///
    /// **所有入口的汇合点**(新建 / 分屏 / 新面板 / 挂后台 pane / 启动恢复 / 重连 /
    /// fork):`pty_id`、环境变量、订阅都在这里同步定好;PTY 本身在后台起
    /// (见 `pane` 模块注释「PTY 在后台起」),这里不等。
    ///
    /// PTY 起不到(shell 路径没了 / 目录不存在)时不 panic 也不静默:视图里显示
    /// 错误文本,pane 照样存在,用户看得见是哪个 tab 出的问题。
    // 拆分前是私有方法;调用点在 `store::ssh::reset_pane_for_reconnect`,升到 `pub(super)`。
    pub(super) fn start_pty(
        &mut self,
        project: &ProjectConfig,
        shell: &ShellConfig,
        cwd_override: Option<&str>,
        cx: &mut Context<Self>,
    ) -> u32 {
        self.start_pty_with(project, shell, cwd_override, None, cx)
    }

    /// [`Self::start_pty`] 的全量版。`resume` 只有启动恢复的续接 pane 才给
    /// ([`Self::hydrate_project`]):此时 `cwd_override` 是 pane 自己的 cwd,启动目录
    /// 要等后台反查完会话 cwd 才定得下来。
    fn start_pty_with(
        &mut self,
        project: &ProjectConfig,
        shell: &ShellConfig,
        cwd_override: Option<&str>,
        resume: Option<ResumeLookup>,
        cx: &mut Context<Self>,
    ) -> u32 {
        let pty_id = self.next_pty_id;
        self.next_pty_id += 1;

        let pane_cwd = cwd_override.map(str::to_string);
        let cwd = pane_cwd.clone().unwrap_or_else(|| project.path.clone());
        let mut env = vec![
            // hook 子进程靠它关联回具体 pane(与装机版同一个变量名,不能改)
            ("MINITERM_PTY_ID".to_string(), pty_id.to_string()),
        ];
        // 告诉 pi 这里能发 Kitty 图形。默认关闭,口径见 `kitty_graphics` 模块注释
        let is_remote_project = project.ssh_connection_id.is_some();
        let is_wsl = crate::kitty_graphics::is_wsl_launch(&cwd, &shell.command);
        env.extend(crate::kitty_graphics::protocol_env(
            crate::kitty_graphics::active(),
            is_remote_project,
            is_wsl,
            std::env::var_os("PI_IMAGE_PROTOCOL").as_deref(),
        ));
        // Windows 回落系统 ConPTY 时兜底开启 agy 的 OSC 7501 上报（便携 ConPTY 与非 Windows
        // 靠标准 `ESC ] 7501 ; ? ST` 握手自动开启，不注入环境变量；见 `osc7501` 模块注释）
        env.extend(crate::osc7501::agy_env_fallback(is_remote_project, is_wsl));
        let hook_port = self.ai.hook_port();
        if hook_port > 0 {
            env.push(("MINITERM_HOOK_PORT".to_string(), hook_port.to_string()));
        }
        // SSH 交互浮层的抄送地址(`127.0.0.1:<port>/<nonce>`,每个 PTY 一个 nonce)。只给
        // 本地 pane:远程 SSH 项目的 pane 里 AI 跑在远端,够不着本机端口。监听没起来时不注入。
        // nonce 在 PTY 退出 / 起不来时由 `store::ai` 注销,关闭 / 重启换 PTY 时由
        // `TerminalSession::shutdown` 注销。
        if project.ssh_connection_id.is_none()
            && let Some(feed) = crate::ssh_activity::feed_env(pty_id)
        {
            env.push(feed);
        }

        // SSH 远程分支,按连接的「终端使用系统 OpenSSH」(`use_system_ssh`)二选一:
        // - **内置客户端**(默认):pane 的基底直接是 mt-ssh 的 shell 会话
        //   (`PaneStart::RemoteShell`),`exec` 远端命令 `cd '<path>' 2>/dev/null; exec $SHELL -l`;
        //   不找 ssh 客户端、不复制私钥临时副本、不走密码 autofill —— 主机密钥 / 密码 / OTP 在
        //   终端里问(见 `pane` 模块注释「后端」与 `mt_remote::open_terminal_shell`);
        // - **系统 OpenSSH**(回退,行为不变):直接 spawn `ssh` 作 PTY 子进程(不经本地 shell,
        //   对齐 WSL 启动器重写模式)。本地 cwd 用兜底目录 —— 远程目录由 ssh 的同一句远端命令
        //   进入,项目的 `path` 是远程 POSIX 路径,传给 portable-pty 只会让 ConPTY 静默退回
        //   `$USERPROFILE`。
        //
        // AI 状态感知在这两条路上都走输入/输出扫描的降级路径(输入检测作用于
        // 数据流,对远程天然可用);hook 精确状态不可用,PRD 已接受。
        //
        // 项目级与全局环境变量对远程 pane **不注入**(装机版同款:那些变量属于本地
        // 机器,注给本地 ssh 客户端毫无意义)。
        //
        // 定 spec 的活全部打包成「启动预案」交给 pane 在后台兑现:远程预检要在 PATH
        // 里找 ssh 客户端、复制私钥并收紧权限、解开已存密码;
        // 续接要翻 `~/.claude/projects` —— 都是同步 IO,不许上主线程。主线程上只做
        // 查配置这类纯内存的事(连接在不在)。
        let remote = project
            .ssh_connection_id
            .as_deref()
            .map(|conn_id| mt_remote::find_connection(&self.config.ssh_connections, conn_id));
        let (program, args) = (
            shell.command.clone(),
            shell.args.clone().unwrap_or_default(),
        );
        let start = match remote {
            None => {
                let project_path = project.path.clone();
                PaneStart::Pty(Box::new(move || {
                    let (start_cwd, resume_cwd) = match resume {
                        None => (cwd, None),
                        // 续接:先反查会话 cwd、定启动目录(pane cwd 优先、会话 cwd 兜底、
                        // 都没有落项目根),再 spawn
                        Some(ResumeLookup {
                            session,
                            write_back,
                        }) => {
                            let (start, found) =
                                decide_resume_cwd(pane_cwd, &session, resolve_resume_cwd);
                            let report = found.filter(|_| write_back).map(|cwd| ResumeCwd {
                                session_id: session.session_id,
                                cwd,
                            });
                            (start.unwrap_or(project_path), report)
                        }
                    };
                    Ok(PreparedLaunch {
                        spec: PtySpawn {
                            program,
                            args,
                            cwd: Some(start_cwd),
                            env,
                            rows: mt_pty::INITIAL_PTY_ROWS,
                            cols: mt_pty::INITIAL_PTY_COLS,
                        },
                        ssh_password: None,
                        resume_cwd,
                    })
                }))
            }
            // 内置客户端:建 pane 时当场开始建连(建连本身在 mt-remote 的共享运行时上)
            Some(Ok(conn)) if !conn.use_system_ssh => PaneStart::RemoteShell {
                conn: Box::new(conn),
                remote_path: cwd,
            },
            Some(Ok(conn)) => PaneStart::Pty(Box::new(move || {
                // 预检失败(本机缺 ssh 客户端 / 私钥不在):`?` 交回 Err,不 spawn,
                // pane 里直接显示这条错误
                let launch = mt_remote::prepare_remote_launch(&conn, &cwd)?;
                Ok(PreparedLaunch {
                    spec: PtySpawn {
                        program: launch.program,
                        args: launch.args,
                        cwd: Some(mt_pty::fallback_local_cwd()),
                        env,
                        rows: mt_pty::INITIAL_PTY_ROWS,
                        cols: mt_pty::INITIAL_PTY_COLS,
                    },
                    ssh_password: launch.password,
                    resume_cwd: None,
                })
            })),
            // 连接已被删(断链):同上,不 spawn,错误画在 pane 里
            Some(Err(err)) => PaneStart::Pty(Box::new(move || Err(err))),
        };
        let is_remote = project.ssh_connection_id.is_some();
        // 全局(设置 → 环境变量)+ 项目级环境变量走 user_env —— 它会被 `MINITERM_`
        // 前缀过滤挡一道,用户手改配置(现在是 config.db)也覆盖不掉内部协议变量。
        // 项目级同名优先,合并口径见 [`merge_terminal_env`]。
        // 远程 pane 两者都不注入(见上方分支注释)。
        let user_env: Vec<(String, String)> = if is_remote {
            Vec::new()
        } else {
            merge_terminal_env(&self.config.terminal_env_vars, &project.env_vars)
        };

        // 回滚行数在**建终端时**就要喂进 alacritty 的 `term::Config` ——
        // 它决定 grid 的历史容量,晚一步只能靠 `set_options` 补(见 `apply_scrollback`)
        let scrollback = resolve_scrollback(self.config.terminal_scrollback as f64) as usize;
        let ai = self.ai.clone();
        let palette = self.terminal_theme.to_palette();
        let (osc52_write, osc52_read) = (self.config.osc52_write, self.config.osc52_read);

        let (session, mut events) = TerminalSession::start(SessionConfig {
            pty_id,
            start,
            user_env,
            scrollback,
            remote: is_remote,
            palette,
            osc52_write,
            osc52_read,
            ai,
        });

        // App 级会话事件泵（不绑定任何 Window）：窗口销毁时仍继续处理退出、AI 标记、
        // OSC 标题、续接目录写回与右键 SSH 状态变化。
        let session_for_pump = session.clone();
        let pump = cx.spawn(async move |this, cx| {
            while let Some(event) = events.next().await {
                let ok = this.update(cx, |store, cx| {
                    store.apply_session_event(pty_id, &session_for_pump, event, cx);
                });
                if ok.is_err() {
                    return;
                }
            }
        });
        self.sessions.insert(pty_id, session.clone());
        self.session_pumps.insert(pty_id, pump);
        self.attach_terminal_view(pty_id, session, cx);
        pty_id
    }

    /// 为一个活着的 [`TerminalSession`] 挂载 GPUI 终端视图（`TerminalPane`）并登记焦点订阅。
    pub(super) fn attach_terminal_view(
        &mut self,
        pty_id: u32,
        session: Arc<TerminalSession>,
        cx: &mut Context<Self>,
    ) {
        let style = self.terminal_style();
        let theme = self.terminal_theme.clone();
        let dwell = self.selection_dwell();
        let entity = cx.new(|cx| TerminalPane::attach(session, style, theme, dwell, cx));
        let sub = cx.subscribe(
            &entity,
            move |store, _entity, event: &PaneEvent, cx| match event {
                PaneEvent::Focused => store.note_terminal_focused(pty_id, cx),
            },
        );
        let focus = entity.read(cx).focus_handle(cx).downgrade();
        self.pane_subs.insert(pty_id, sub);
        self.terminal_focus.insert(pty_id, focus);
        self.terminals.insert(pty_id, entity);
    }

    /// 处理无头 [`TerminalSession`] 推送上来的服务事件。
    fn apply_session_event(
        &mut self,
        pty_id: u32,
        session: &Arc<TerminalSession>,
        event: SessionEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            SessionEvent::Exited(code) => self.on_pty_exit(pty_id, code, cx),
            SessionEvent::SpawnFailed(_) => self.on_pty_spawn_failed(pty_id, cx),
            SessionEvent::WslOverride { distro, unix_path } => {
                crate::toast::push_wsl_override(&distro, &unix_path, cx);
            }
            SessionEvent::UserInput => self.clear_pane_attention_by_pty(pty_id, cx),
            SessionEvent::AiMarks(batch) => self.add_markers(pty_id, batch, cx),
            SessionEvent::Title(title) => self.set_pane_osc_title_by_pty(pty_id, title, cx),
            SessionEvent::ResumeCwd(found) => self.apply_resume_cwd(pty_id, &found, cx),
            SessionEvent::SshConnected(name) => {
                self.set_pane_ssh_connected_by_pty(pty_id, name, cx);
                if let Some(terminal) = self.terminals.get(&pty_id) {
                    terminal.update(cx, |pane, cx| pane.on_ssh_link_changed(cx));
                }
            }
            SessionEvent::TakeoverToast { kind, message } => {
                let (project_id, project_name) = self
                    .pane_of_pty(pty_id)
                    .and_then(|(pid, _)| self.project(&pid))
                    .map(|p| (p.id.clone(), p.name.clone()))
                    .unwrap_or_default();
                crate::toast::push_message(kind, project_id, project_name, message, cx);
            }
            SessionEvent::ClipboardStore(text) => {
                if self.config.osc52_write {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
            SessionEvent::ClipboardLoad { format } => {
                if self.config.osc52_read {
                    let text = cx.read_from_clipboard().and_then(|it| it.text());
                    let text = text.as_deref().unwrap_or("");
                    if mt_terminal::osc52::allow_clipboard_load(text) {
                        let payload = format(text);
                        session.write_raw(payload.as_bytes());
                    }
                }
            }
        }
    }

    /// 续接反查所得的会话 cwd 随身份写回并落盘,下次重启直达不再查。
    ///
    /// 挪后台之前这一步在 [`Self::hydrate_project`] 里当场做;反查进了后台,结果随
    /// PTY 回填一起回来(`PaneEvent::ResumeCwd`)。只认同一个会话、值没变不落盘,
    /// 见 [`apply_resolved_session_cwd`]。
    fn apply_resume_cwd(&mut self, pty_id: u32, found: &ResumeCwd, cx: &mut Context<Self>) {
        let Some((project_id, pane_id)) = find_pane_of_pty(&self.project_states, pty_id) else {
            return;
        };
        let changed = self
            .project_states
            .get_mut(&project_id)
            .and_then(|s| s.pane_mut(&pane_id))
            .and_then(|p| p.ai_session.as_mut())
            .is_some_and(|sess| apply_resolved_session_cwd(sess, &found.session_id, &found.cwd));
        if changed {
            self.save_project_layout_soon(&project_id, cx);
        }
    }

    // === 页签标题跟随 shell(OSC 0/2)===

    /// 记下 shell 报上来的窗口标题。`None` = `ResetTitle`(或标题收敛后为空)。
    ///
    /// 清洗在这里做一次就够(去控制字符 + trim + 按字素截到 48),
    /// 见 [`sanitize_osc_title`];**值没变就一个字都不动** —— Claude Code 这类
    /// CLI 的 spinner 每秒改好几次标题,pane 侧已经按 250ms 合并过一层,
    /// 这里再挡一层「合并后仍然相同」的,避免白白 `notify` 整窗重绘。
    ///
    /// **值变了但副段看不见的变化只存不报**:AI 在场时副段整个收起(Claude Code 的
    /// spinner 帧就落在这一档,AI 工作时每 pane 约 4Hz)、有自定义名、默认标题换默认
    /// 标题 —— 页签上一个像素都不动,却会叫醒订阅它的终端区与切换弹窗,而且这条唤醒
    /// 不走 `redraw` 节拍器,窗口在后台时照样一拍一帧。值照存:副段重新可见一定伴随
    /// 状态 / 会话 / 改名 / 配置的变化,那些事件带着重绘读到的就是这里存的最新值。
    /// 判据见 [`visible_subtitle_changes`]。
    ///
    /// 看得见的变化发的 `PaneTitleChanged` 是**静默事件**(只 emit 不 notify,见
    /// `StoreEvent::is_silent`):只有真画标题的视图在订阅里重画,其余读 store 的视图
    /// 不跟着重建。
    ///
    /// **不落盘**:`osc_title` 是运行时字段,`SavedPane` 里没有它。
    pub fn set_pane_osc_title(
        &mut self,
        project_id: &str,
        pane_id: &str,
        title: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let next = title.as_deref().and_then(sanitize_osc_title);
        let Some(state) = self.project_states.get_mut(project_id) else {
            return;
        };
        let Some(pane) = state.pane_mut(pane_id) else {
            return;
        };
        if pane.osc_title == next {
            return;
        }
        let enabled = subtitle_enabled(&self.config, pane);
        let visible = visible_subtitle_changes(pane, next.as_deref(), enabled);
        pane.osc_title = next;
        if visible {
            cx.changed(StoreEvent::PaneTitleChanged);
        }
    }

    /// [`Self::set_pane_osc_title`] 的 `pty_id` 入口 —— pane 只认得自己的 PTY 编号
    /// (与 `clear_pane_attention_by_pty` 同一条反查路)。
    pub fn set_pane_osc_title_by_pty(
        &mut self,
        pty_id: u32,
        title: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some((project_id, pane_id)) = find_pane_of_pty(&self.project_states, pty_id) else {
            return;
        };
        self.set_pane_osc_title(&project_id, &pane_id, title, cx);
    }

    /// 更新指定 pane 通过鼠标右键「SSH 连接」的已连接状态(`Some(连接名)` / `None`)。
    ///
    /// 与 AI 状态完全独立:只发 [`StoreEvent::PaneSshStatusChanged`],不碰托盘、
    /// 移动端中转与完成账本;PTY 已死(`PaneStatus::Error`)时一律只接受清除。
    pub fn set_pane_ssh_connected_by_pty(
        &mut self,
        pty_id: u32,
        connected: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some((project_id, pane_id)) = find_pane_of_pty(&self.project_states, pty_id) else {
            return;
        };
        let Some(pane) = self
            .project_states
            .get_mut(&project_id)
            .and_then(|s| s.pane_mut(&pane_id))
        else {
            return;
        };
        let next = if pane.status == PaneStatus::Error {
            None
        } else {
            connected
        };
        if pane.ssh_connected == next {
            return;
        }
        pane.ssh_connected = next;
        cx.changed(StoreEvent::PaneSshStatusChanged);
    }

    /// 拖选停留自动复制的参数(`config.selectionAutoCopySecs`)。
    ///
    /// **缺省 1 秒**,与前端 `config.selectionAutoCopySecs ?? 1` 一字不差;填 0
    /// 就是关掉停留语义(退回「松手即复制」)。设置页改了这一项之后走
    /// [`Self::apply_selection_dwell`] 给存量终端下发 —— 与 `apply_theme` 同形。
    // 拆分前是私有方法;调用点在 `store::prefs::set_selection_auto_copy_secs`,升到 `pub(super)`。
    pub(super) fn selection_dwell(&self) -> DwellConfig {
        DwellConfig::from_secs(self.config.selection_auto_copy_secs.unwrap_or(1.0) as f32)
    }

    // 拆分前是私有方法;调用点在 `store::prefs::apply_terminal_style`,升到 `pub(super)`。
    pub(super) fn terminal_style(&self) -> TerminalStyle {
        terminal_style_from(
            self.config.terminal_font_size,
            self.config.terminal_font_family.as_deref(),
            self.config.terminal_cjk_font_family.as_deref(),
            self.config.terminal_ligatures,
        )
    }

    /// 解析要用的 shell:指定名 → `defaultShell` → 列表首项。
    pub fn resolve_shell(&self, preferred: Option<&str>) -> Option<ShellConfig> {
        let shells = &self.config.available_shells;
        preferred
            .and_then(|name| shells.iter().find(|s| s.name == name))
            .or_else(|| shells.iter().find(|s| s.name == self.config.default_shell))
            .or_else(|| shells.first())
            .cloned()
    }
}
