//! 偏好与配置写入相关的 `AppStore` 方法:AI 历史面板视图、用量面板偏好、主题、
//! shell 列表、全局终端环境变量、通用配置补丁、终端渲染参数、终端重绘帧率、
//! 界面字号/字族、AI 感知取数口、快捷键覆盖表、界面语言、pane 重命名、移动端中转、远程通知。
//!
//! 从 `store.rs` 原样搬来的一串段落,段注释随代码走,逻辑一行未改。

use gpui::{App, Context, Entity, Window};
use mt_ai::{AgentKind, ScanScope};
use mt_config::{AiLauncher, AppConfig, MobileRelayConfig, ProjectEnvVar, RemoteNotifyConfig};
use mt_relay::MobileRelayStatusPayload;
use mt_ui::theme_bridge::BackgroundArt;

use crate::ai::AiBridge;
use crate::pane::TerminalPane;
use crate::shell_ops::ShellList;

use super::events::StoreChanged;
use super::pure::{
    TerminalZoom, find_pane_of_pty, rename_pane_in_states, resolve_scrollback,
    zoomed_terminal_font_size,
};
use super::{AppStore, ConfigSection, StoreEvent, UsagePrefs};

/// 配置 → 扫描范围。停用名单里认不出的名字(新版本写的)忽略,但原样留在配置里。
/// 启动时(`AppStore::assemble`)与设置变更时各推一次给 mt-ai。
pub(crate) fn scan_scope_of(config: &AppConfig) -> ScanScope {
    ScanScope::from_disabled_keys(config.session_scan_disabled.iter().map(String::as_str))
}

/// 停用名单的增删(纯函数):先摘掉这一家的全部写法(大小写 / 别名都按 agent 表认),
/// 停用时再补一条规范 key。认不出的条目原样保留、次序不动。
pub(crate) fn toggled_scan_disabled(
    list: &[String],
    kind: AgentKind,
    enabled: bool,
) -> Vec<String> {
    let mut next: Vec<String> = list
        .iter()
        .filter(|entry| AgentKind::parse(entry) != Some(kind))
        .cloned()
        .collect();
    if !enabled {
        next.push(kind.key().to_string());
    }
    next
}

impl AppStore {
    // === AI 历史面板视图偏好 ===

    /// 会话列表视图(`"flat"` | `"tree"`)。认不出/没设过 = 平铺
    /// (原版 `SessionList.tsx:242` 的 `?? 'flat'`)。
    pub fn session_list_view(&self) -> &str {
        match self.config.session_list_view.as_deref() {
            Some("tree") => "tree",
            _ => "flat",
        }
    }

    pub fn set_session_list_view(&mut self, view: &str, cx: &mut Context<Self>) {
        if self.session_list_view() == view {
            return;
        }
        self.config.session_list_view = Some(view.to_string());
        self.save_config_soon(cx);
        cx.changed(StoreEvent::Config(ConfigSection::View));
    }

    // === 原生 GUI 聊天界面外观与交互偏好 ===

    pub fn chat_font_size(&self) -> u32 {
        self.config.resolved_chat_font_size()
    }

    pub fn set_chat_font_size(&mut self, size: Option<u32>, cx: &mut Context<Self>) {
        let next = size.map(|v| v.clamp(12, 28));
        if self.config.chat_font_size == next {
            return;
        }
        self.config.chat_font_size = next;
        self.save_config_soon(cx);
        cx.changed(StoreEvent::Config(ConfigSection::Appearance));
    }

    pub fn chat_content_width(&self) -> &'static str {
        self.config.resolved_chat_content_width()
    }

    pub fn set_chat_content_width(&mut self, width: &str, cx: &mut Context<Self>) {
        let norm = match width {
            "wide" => "wide",
            "full" => "full",
            _ => "comfortable",
        };
        if self.chat_content_width() == norm && self.config.chat_content_width.is_some() {
            return;
        }
        self.config.chat_content_width = Some(norm.to_string());
        self.save_config_soon(cx);
        cx.changed(StoreEvent::Config(ConfigSection::Appearance));
    }

    pub fn chat_enter_to_queue(&self) -> bool {
        self.config.resolved_chat_enter_to_queue()
    }

    pub fn set_chat_enter_to_queue(&mut self, enter_to_queue: bool, cx: &mut Context<Self>) {
        if self.chat_enter_to_queue() == enter_to_queue && self.config.chat_enter_to_queue.is_some()
        {
            return;
        }
        self.config.chat_enter_to_queue = Some(enter_to_queue);
        self.save_config_soon(cx);
        cx.changed(StoreEvent::Config(ConfigSection::Settings));
    }

    pub fn chat_code_font_size(&self) -> u32 {
        self.config.resolved_chat_code_font_size()
    }

    pub fn chat_line_height(&self) -> f64 {
        self.config.resolved_chat_line_height()
    }

    pub fn chat_contrast(&self) -> u32 {
        self.config.resolved_chat_contrast()
    }

    /// 聊天字体（`None` = 跟随界面字体）。
    pub fn chat_font_family(&self) -> Option<&str> {
        self.config.chat_font_family.as_deref()
    }

    /// 聊天代码字号（`None` = 缺省 12）。
    pub fn set_chat_code_font_size(&mut self, size: Option<u32>, cx: &mut Context<Self>) {
        let next = size.map(|v| v.clamp(10, 24)).filter(|v| *v != 12);
        if self.config.chat_code_font_size == next {
            return;
        }
        self.config.chat_code_font_size = next;
        self.save_config_soon(cx);
        cx.changed(StoreEvent::Config(ConfigSection::Appearance));
    }

    /// 聊天正文行高系数（`None` = 缺省 1.5；两位小数后钳到 1.2–2.2）。
    pub fn set_chat_line_height(&mut self, value: Option<f64>, cx: &mut Context<Self>) {
        let next = value
            .filter(|v| v.is_finite())
            .map(|v| ((v * 100.0).round() / 100.0).clamp(1.2, 2.2))
            .filter(|v| (*v - 1.5).abs() > f64::EPSILON);
        if self.config.chat_line_height == next {
            return;
        }
        self.config.chat_line_height = next;
        self.save_config_soon(cx);
        cx.changed(StoreEvent::Config(ConfigSection::Appearance));
    }

    /// 聊天文字对比度（`None` = 缺省 100）。
    pub fn set_chat_contrast(&mut self, value: Option<u32>, cx: &mut Context<Self>) {
        let next = value.map(|v| v.clamp(50, 150)).filter(|v| *v != 100);
        if self.config.chat_contrast == next {
            return;
        }
        self.config.chat_contrast = next;
        self.save_config_soon(cx);
        cx.changed(StoreEvent::Config(ConfigSection::Appearance));
    }

    /// 聊天字体（空串 = 跟随界面字体，写 `None`）。
    pub fn set_chat_font_family(&mut self, family: Option<String>, cx: &mut Context<Self>) {
        let next = family
            .map(|f| f.trim().to_string())
            .filter(|f| !f.is_empty());
        if self.config.chat_font_family == next {
            return;
        }
        self.config.chat_font_family = next;
        self.save_config_soon(cx);
        cx.changed(StoreEvent::Config(ConfigSection::Appearance));
    }

    /// 「重置聊天外观」：字体、字号、代码字号、行高、对比度、宽度全回缺省
    /// （orca `resetNativeChatAppearanceSettings`；行为开关不在外观里，不动）。
    pub fn reset_chat_appearance(&mut self, cx: &mut Context<Self>) {
        let c = &mut self.config;
        if c.chat_font_family.is_none()
            && c.chat_font_size.is_none()
            && c.chat_code_font_size.is_none()
            && c.chat_line_height.is_none()
            && c.chat_contrast.is_none()
            && c.chat_content_width.is_none()
        {
            return;
        }
        c.chat_font_family = None;
        c.chat_font_size = None;
        c.chat_code_font_size = None;
        c.chat_line_height = None;
        c.chat_contrast = None;
        c.chat_content_width = None;
        self.save_config_soon(cx);
        cx.changed(StoreEvent::Config(ConfigSection::Appearance));
    }

    pub fn chat_scroll_to_latest_on_send(&self) -> bool {
        self.config.resolved_chat_scroll_to_latest_on_send()
    }

    pub fn set_chat_scroll_to_latest_on_send(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.config.chat_scroll_to_latest_on_send == Some(on) {
            return;
        }
        self.config.chat_scroll_to_latest_on_send = Some(on);
        self.save_config_soon(cx);
        cx.changed(StoreEvent::Config(ConfigSection::Settings));
    }

    pub fn chat_mark_new_messages(&self) -> bool {
        self.config.resolved_chat_mark_new_messages()
    }

    pub fn set_chat_mark_new_messages(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.config.chat_mark_new_messages == Some(on) {
            return;
        }
        self.config.chat_mark_new_messages = Some(on);
        self.save_config_soon(cx);
        cx.changed(StoreEvent::Config(ConfigSection::Settings));
    }

    /// 回合尾的改动文件汇总卡是否显示（orca `nativeChatTurnDiffSummary`）。
    pub fn chat_show_turn_diffs(&self) -> bool {
        self.config.resolved_chat_show_turn_diffs()
    }

    /// 汇总卡头「隐藏」与设置页开关共用：改配置 → 去抖落盘 → 发 `Config`（会话视图据此重测行高）。
    pub fn set_chat_show_turn_diffs(&mut self, show: bool, cx: &mut Context<Self>) {
        if self.chat_show_turn_diffs() == show && self.config.chat_show_turn_diffs.is_some() {
            return;
        }
        self.config.chat_show_turn_diffs = Some(show);
        self.save_config_soon(cx);
        cx.changed(StoreEvent::Config(ConfigSection::Appearance));
    }

    /// 回合结束后显示 agent 猜的下一句（R1#42，orca `nativeChatPromptSuggestions`，缺省开）。
    pub fn chat_prompt_suggestions(&self) -> bool {
        self.config.resolved_chat_prompt_suggestions()
    }

    /// 改「提示建议」：落盘，并即时推给会话管理器（已启动的 Claude 进程暂停 / 恢复生成，关掉时
    /// 作废各会话手上的建议）。
    pub fn set_chat_prompt_suggestions(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.chat_prompt_suggestions() == on && self.config.chat_prompt_suggestions.is_some() {
            return;
        }
        self.config.chat_prompt_suggestions = Some(on);
        self.agent_manager.set_prompt_suggestions(on);
        self.save_config_soon(cx);
        cx.changed(StoreEvent::Config(ConfigSection::Settings));
    }

    // === 会话记录扫描范围 ===

    /// 当前配置下的扫描范围(停用名单见 `AppConfig::session_scan_disabled`)。
    pub fn session_scan_scope(&self) -> ScanScope {
        scan_scope_of(&self.config)
    }

    /// 设置 →「会话记录」勾选 / 取消一家。改配置 → 推给 mt-ai(各扫描入口当场生效,
    /// 会话列表缓存随之作废)→ 去抖落盘 → 发 `Config(SessionScan)` 让历史 / 用量面板重扫。
    pub fn set_session_scan_enabled(
        &mut self,
        kind: AgentKind,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let next = toggled_scan_disabled(&self.config.session_scan_disabled, kind, enabled);
        if next == self.config.session_scan_disabled {
            return;
        }
        self.config.session_scan_disabled = next;
        mt_ai::scan_scope::set_scan_scope(self.session_scan_scope());
        self.save_config_soon(cx);
        cx.changed(StoreEvent::Config(ConfigSection::SessionScan));
    }

    // === 用量面板偏好 ===

    /// 用量面板偏好**一把写** —— 多个 setter 各自触发一次 500ms 去抖没有意义。
    pub fn set_usage_prefs(&mut self, prefs: UsagePrefs, cx: &mut Context<Self>) {
        self.config.usage_scope = Some(prefs.scope);
        self.config.usage_range = Some(prefs.range);
        self.config.usage_project = prefs.project;
        self.config.usage_auto_refresh = Some(prefs.auto_refresh);
        self.config.usage_custom_from = Some(prefs.custom_from);
        self.config.usage_custom_to = Some(prefs.custom_to);
        self.config.usage_log_columns = prefs.log_columns;
        self.save_config_soon(cx);
    }

    /// 用户对 pane 键入 = 已在处理待确认事项,清掉 attention 黄灯
    /// (旧版 `clearPaneAttentionByPty`)。
    ///
    /// codex 批准后直到 PostToolUse 没有任何 hook 事件,不清会误挂整个执行期。
    pub fn clear_pane_attention_by_pty(&mut self, pty_id: u32, cx: &mut Context<Self>) {
        let mut changed = false;
        for state in self.project_states.values_mut() {
            if let Some(pane) = state.pane_by_pty_mut(pty_id)
                && pane.attention
            {
                pane.attention = false;
                changed = true;
                break;
            }
        }
        if changed {
            cx.changed(StoreEvent::PaneStatusChanged);
        }
    }

    // === 主题 ===

    /// 按当前配置装配主题:gpui-component 主题层 + 壳配色 + 终端配色。
    ///
    /// **已存在的终端也热更新** —— 对应旧版
    /// `terminalCache.ts::updateAllTerminalThemes`,不然换主题只有新开的终端跟着变。
    ///
    /// 启动、切亮暗、切皮肤、开关 `terminalFollowTheme` 全走这一条路。
    pub fn apply_theme_from_config(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let applied = crate::theme::apply(&self.config, window, cx);
        if let Some(failed) = &applied.failed_pack {
            // 只清内存不落盘:主题目录可能只是这次读不到(盘没挂载、文件正被替换),
            // 落盘会把用户的选择永久抹掉,下次启动就找不回来了(旧版同一红线)。
            self.config.custom_theme_id = None;
            tracing::warn!("[store] 主题包 {failed} 本次不可用,已回落内置外观(配置未改盘)");
        }
        crate::ui::set_palette(applied.palette);
        self.background_art = applied.background;
        self.terminal_theme = applied.terminal.clone();

        let palette = applied.terminal.to_palette();
        for session in self.sessions.values() {
            session.set_palette(palette);
        }
        let entities: Vec<Entity<TerminalPane>> = self.terminals.values().cloned().collect();
        for entity in entities {
            let theme = applied.terminal.clone();
            entity.update(cx, |pane, cx| pane.set_theme(theme, cx));
        }
        cx.changed(StoreEvent::Config(ConfigSection::Appearance));
    }

    /// 当前主题的背景图参数(由 `Workspace` 根容器窗口级渲染)。
    pub fn background_art(&self) -> Option<&BackgroundArt> {
        self.background_art.as_ref()
    }

    /// 切内置亮/暗/跟随系统(`light` / `dark` / `auto`)。
    ///
    /// **切亮暗 = 退出外置皮肤** —— 皮肤的明暗由作者在 `theme.json` 里定死,
    /// 留着它这一步就没有效果(旧版 themePackManager 的同一条约定)。
    pub fn set_theme_mode(&mut self, mode: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.config.theme = mode.to_string();
        self.config.custom_theme_id = None;
        self.apply_theme_from_config(Some(window), cx);
        self.save_config_soon(cx);
    }

    /// 切外置主题包;`None` = 退出皮肤回内置外观。
    ///
    /// 装不上返回 `false` 且**不落盘**:内存里已经回落内置,配置里那条
    /// `customThemeId` 不该被这次失败改掉。
    pub fn set_theme_pack(
        &mut self,
        theme_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.config.custom_theme_id = theme_id.clone();
        self.apply_theme_from_config(Some(window), cx);
        if self.config.custom_theme_id != theme_id {
            return false;
        }
        self.save_config_soon(cx);
        true
    }

    /// 终端配色跟不跟随主题。关掉 = 终端固定内置暗色(旧版同一行为)。
    pub fn set_terminal_follow_theme(
        &mut self,
        follow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.config.terminal_follow_theme == follow {
            return;
        }
        self.config.terminal_follow_theme = follow;
        self.apply_theme_from_config(Some(window), cx);
        self.save_config_soon(cx);
    }

    // === 终端配置(shell 列表)===

    pub fn shell_list(&self) -> ShellList {
        ShellList {
            shells: self.config.available_shells.clone(),
            default_shell: self.config.default_shell.clone(),
        }
    }

    pub fn apply_shell_list(&mut self, list: ShellList, cx: &mut Context<Self>) {
        self.config.available_shells = list.shells;
        self.config.default_shell = list.default_shell;
        self.save_config_soon(cx);
        cx.changed(StoreEvent::Config(ConfigSection::Shells));
    }

    // === 全局终端环境变量 ===

    /// 设置 → 环境变量。与 [`Self::set_project_env_vars`] 同一口径:**立即落盘**,
    /// 入参已由设置页清洗过(校验的唯一实现在 `env_vars::compute_errors`),
    /// 只影响之后新建的终端。
    pub fn set_terminal_env_vars(&mut self, vars: Vec<ProjectEnvVar>, cx: &mut Context<Self>) {
        if self.config.terminal_env_vars == vars {
            return;
        }
        self.config.terminal_env_vars = vars;
        self.save_config_now();
        cx.changed(StoreEvent::Config(ConfigSection::Settings));
    }

    // === 通用配置补丁 ===

    /// 写一份配置补丁并落盘(对应原版 `SettingsModal.tsx:59-70` 的 `useConfigPatch`)。
    ///
    /// 设置页上百个开关全走这一条:改字段 → 500ms 防抖落盘 → 发
    /// `Config(Settings)` 事件并 notify(改了哪个字段这里看不出来,只能整段报)。
    /// 需要**额外副作用**的那几项(主题 / 字号 / 字族 / 回滚行数 / 停留时长)
    /// 各有自己的 setter,不要拿这个入口去改它们 —— 热更新会漏。
    pub fn patch_config(&mut self, edit: impl FnOnce(&mut AppConfig), cx: &mut Context<Self>) {
        let source_change = mt_remote::remote_git_source_change_guard();
        let pending_sources: Vec<_> = self
            .config
            .projects
            .iter()
            .filter(|project| self.remote_git_source_pending(project))
            .map(|project| project.id.clone())
            .collect();
        let granted: Vec<_> = self
            .config
            .projects
            .iter()
            .filter_map(|project| {
                project.remote_git_permission.as_ref()?;
                let connection = self.config.ssh_connections.iter().find(|connection| {
                    project.ssh_connection_id.as_deref() == Some(connection.id.as_str())
                });
                Some((
                    project.id.clone(),
                    project.path.clone(),
                    connection.map(mt_remote::connection_fingerprint),
                ))
            })
            .collect();
        if let Some(id) = super::projects::patch_preserving_remote_git_sources(
            &mut self.config,
            &pending_sources,
            edit,
        ) {
            self.notify_remote_git_source_blocked(&id, cx);
            return;
        }
        for (id, root, fingerprint) in granted {
            let project = self
                .config
                .projects
                .iter_mut()
                .find(|project| project.id == id);
            let unchanged = project.as_ref().is_some_and(|project| {
                project.path == root
                    && self
                        .config
                        .ssh_connections
                        .iter()
                        .find(|connection| {
                            project.ssh_connection_id.as_deref() == Some(connection.id.as_str())
                        })
                        .map(mt_remote::connection_fingerprint)
                        == fingerprint
            });
            if !unchanged {
                if let Some(project) = project {
                    project.remote_git_permission = None;
                }
                mt_remote::set_project_git_permission(&id, None, "", false);
            }
        }
        self.config.clear_invalid_remote_git_permissions();
        crate::git::backend::sync_remote_git_permissions(&self.config);
        drop(source_change);
        let (osc52_write, osc52_read) = (self.config.osc52_write, self.config.osc52_read);
        for session in self.sessions.values() {
            session.set_osc52_policy(osc52_write, osc52_read);
        }
        self.save_config_soon(cx);
        // 「启用动画」管全部动画:改了就同步两道闸(mt-ui 总开关 + gpui 那道),
        // 再刷一遍窗口 —— 闪烁类动画的挂 / 摘只发生在 render 里
        if crate::motion::sync_switch(self.config.terminal_animations.unwrap_or(true), cx) {
            cx.refresh_windows();
        }
        cx.changed(StoreEvent::Config(ConfigSection::Settings));
    }

    // === 终端渲染参数(四项热更新)===

    /// 终端字号。**热更新全部已开终端** —— 原版由 `TerminalInstance` 订阅 config
    /// 改 `term.options.fontSize`,这里走 `TerminalView::set_style`(cell 尺寸随之
    /// 变化,下一帧连带 resize grid 与 PTY)。
    pub fn set_terminal_font_size(&mut self, size: f64, cx: &mut Context<Self>) {
        let size = size.clamp(8.0, 32.0);
        if (self.config.terminal_font_size - size).abs() < f64::EPSILON {
            return;
        }
        self.config.terminal_font_size = size;
        self.apply_terminal_style(cx);
        self.save_config_soon(cx);
        cx.changed(StoreEvent::Config(ConfigSection::Terminal));
    }

    /// 终端字号快捷缩放(Ctrl+= / Ctrl+- / Ctrl+0 与 Ctrl+滚轮)。走上面同一个 setter:
    /// 全部终端即时生效 + 防抖落盘,设置页滑杆跟着动;到头了值不变,setter 自己短路。
    /// 步长与范围见 [`zoomed_terminal_font_size`]。
    pub fn zoom_terminal_font(&mut self, zoom: TerminalZoom, cx: &mut Context<Self>) {
        let next = zoomed_terminal_font_size(self.config.terminal_font_size, zoom);
        self.set_terminal_font_size(next, cx);
    }

    /// 终端字族。空串 = 回落默认(写 `None`,不落空串)。
    ///
    /// 用户自选字体也会**自动补 CJK 回退**,与原版 `resolveTerminalFontFamily`
    /// (terminalCache.ts:53-58)同语义 —— 见 [`terminal_style_from`]。
    pub fn set_terminal_font_family(&mut self, family: Option<String>, cx: &mut Context<Self>) {
        let next = family
            .map(|f| f.trim().to_string())
            .filter(|f| !f.is_empty());
        if self.config.terminal_font_family == next {
            return;
        }
        self.config.terminal_font_family = next;
        self.apply_terminal_style(cx);
        self.save_config_soon(cx);
        cx.changed(StoreEvent::Config(ConfigSection::Terminal));
    }

    /// 终端中文字体。空串 = 沿用默认回退(写 `None`,不落空串)。只动回退表,
    /// 主字体与列宽不变 —— 见 [`terminal_style_from`]。
    pub fn set_terminal_cjk_font_family(&mut self, family: Option<String>, cx: &mut Context<Self>) {
        let next = family
            .map(|f| f.trim().to_string())
            .filter(|f| !f.is_empty());
        if self.config.terminal_cjk_font_family == next {
            return;
        }
        self.config.terminal_cjk_font_family = next;
        self.apply_terminal_style(cx);
        self.save_config_soon(cx);
        cx.changed(StoreEvent::Config(ConfigSection::Terminal));
    }

    /// 连体字开关。**字族本身得带 `calt` 表**才看得见效果 —— 默认的
    /// Cascadia **Mono** 是去连字版,开了也没东西可连(设置页那行提示说的就是这个)。
    ///
    /// 存量终端连带下发,不然只对新开的终端生效。
    pub fn set_terminal_ligatures(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.config.terminal_ligatures == enabled {
            return;
        }
        self.config.terminal_ligatures = enabled;
        self.apply_terminal_style(cx);
        self.save_config_soon(cx);
        cx.changed(StoreEvent::Config(ConfigSection::Terminal));
    }

    /// 回滚行数。**热更新全部已开终端**:调小时 alacritty 的 `update_history`
    /// 当场裁掉多余历史并释放内存(原版 `updateAllTerminalScrollback` 同效果)。
    pub fn set_terminal_scrollback(&mut self, lines: u32, cx: &mut Context<Self>) {
        let lines = resolve_scrollback(lines as f64);
        if self.config.terminal_scrollback == lines {
            return;
        }
        self.config.terminal_scrollback = lines;
        // 改会话(含没挂视图的),再让挂着的视图重画 —— 视图那头不再改一遍值
        for session in self.sessions.values() {
            session.set_scrollback(lines as usize);
        }
        let entities: Vec<Entity<TerminalPane>> = self.terminals.values().cloned().collect();
        for entity in entities {
            entity.update(cx, |pane, cx| pane.on_scrollback_changed(cx));
        }
        self.save_config_soon(cx);
        cx.changed(StoreEvent::Config(ConfigSection::Terminal));
    }

    /// 拖选停留自动复制时长。`0` = 关掉停留语义(退回「松手即复制」)。
    ///
    /// 存量终端要连带下发 —— 不然改了只对新开的终端生效。
    pub fn set_selection_auto_copy_secs(&mut self, secs: f64, cx: &mut Context<Self>) {
        if self.config.selection_auto_copy_secs == Some(secs) {
            return;
        }
        self.config.selection_auto_copy_secs = Some(secs);
        let dwell = self.selection_dwell();
        let entities: Vec<Entity<TerminalPane>> = self.terminals.values().cloned().collect();
        for entity in entities {
            entity.update(cx, |pane, cx| pane.set_selection_dwell(dwell, cx));
        }
        self.save_config_soon(cx);
        cx.changed(StoreEvent::Config(ConfigSection::Terminal));
    }

    // === 终端重绘帧率 ===

    /// 前台帧率(已归一:`None` → 默认 30,越界钳回区间)。
    pub fn foreground_fps(&self) -> u32 {
        crate::redraw::resolve_foreground_fps(self.config.terminal_fps_foreground)
    }

    /// 后台帧率(窗口失焦但仍看得见时;已归一:`None` → 默认 5)。
    pub fn background_fps(&self) -> u32 {
        crate::redraw::resolve_background_fps(self.config.terminal_fps_background)
    }

    pub fn set_foreground_fps(&mut self, fps: u32, cx: &mut Context<Self>) {
        if self.config.terminal_fps_foreground == Some(fps) {
            return;
        }
        self.config.terminal_fps_foreground = Some(fps);
        self.frame_rates_changed(cx);
    }

    pub fn set_background_fps(&mut self, fps: u32, cx: &mut Context<Self>) {
        if self.config.terminal_fps_background == Some(fps) {
            return;
        }
        self.config.terminal_fps_background = Some(fps);
        self.frame_rates_changed(cx);
    }

    /// 两档帧率下发给重绘节拍器(当场生效)+ 落盘。启动时那一次下发在
    /// `main.rs`,赶在第一次 PTY 输出起泵之前。
    fn frame_rates_changed(&mut self, cx: &mut Context<Self>) {
        crate::redraw::set_frame_rates(self.foreground_fps(), self.background_fps(), cx);
        self.save_config_soon(cx);
        cx.changed(StoreEvent::Config(ConfigSection::Terminal));
    }

    /// 把当前的终端字号/字族下发给**全部**已开终端。
    fn apply_terminal_style(&mut self, cx: &mut Context<Self>) {
        let style = self.terminal_style();
        let entities: Vec<Entity<TerminalPane>> = self.terminals.values().cloned().collect();
        for entity in entities {
            let style = style.clone();
            entity.update(cx, |pane, cx| pane.set_style(style, cx));
        }
    }

    // === 界面字号 / 字族 ===

    /// 把 `uiFontSize` / `uiFontFamily` 装进 [`crate::ui`] 的快照。
    ///
    /// **启动时也要调**(在建任何视图之前),否则首帧按默认 13px 画出来再被刷一遍。
    /// 与 `apply_theme_from_config` 同形:改一次快照,下一帧所有视图跟着变。
    pub fn apply_ui_font(&self) {
        crate::ui::set_ui_font(
            self.config.ui_font_size,
            self.config.ui_font_family.as_deref(),
        );
    }

    /// 界面字号(滑块 10..20)。**即时全局**,等价于原版改 `html` 的 `font-size`。
    pub fn set_ui_font_size(&mut self, size: f64, cx: &mut Context<Self>) {
        if (self.config.ui_font_size - size).abs() < f64::EPSILON {
            return;
        }
        self.config.ui_font_size = size;
        self.apply_ui_font();
        // 字号散在几十个 `render` 里,没有哪个 Entity 能代表「全部文字」——
        // 与切语言同一处理:让所有窗口重画(设置页一辈子也拖不了几次滑块)
        cx.refresh_windows();
        self.save_config_soon(cx);
        cx.changed(StoreEvent::Config(ConfigSection::Appearance));
    }

    /// 界面字族。空串 = 回落平台默认(写 `None`,不落空串)。
    pub fn set_ui_font_family(&mut self, family: Option<String>, cx: &mut Context<Self>) {
        let next = family
            .map(|f| f.trim().to_string())
            .filter(|f| !f.is_empty());
        if self.config.ui_font_family == next {
            return;
        }
        self.config.ui_font_family = next;
        self.apply_ui_font();
        cx.refresh_windows();
        self.save_config_soon(cx);
        cx.changed(StoreEvent::Config(ConfigSection::Appearance));
    }

    // === AI 感知(hook 页要用)===

    /// AI 桥的一份克隆(hook 服务器开关 / 状态查询)。
    pub fn ai(&self) -> AiBridge {
        self.ai.clone()
    }

    /// 记下「注册 Hook 的一次性提示」已经给过(或用户本来就注册过,视为已知晓)。
    /// 只会从 false 变 true,判据与弹提示都在 `crate::hook_hint`。
    pub fn mark_hook_hint_shown(&mut self, cx: &mut Context<Self>) {
        if self.config.hook_hint_shown {
            return;
        }
        self.config.hook_hint_shown = true;
        self.save_config_soon(cx);
        cx.changed(StoreEvent::Config(ConfigSection::Settings));
    }

    // === 更新提示 ===

    /// 「忽略此版本」(`Some(版本号)`)/「不再忽略」(`None`)。边条更新按钮亮不亮的判据在
    /// `crate::update_check::should_announce`;Workspace 观察着 store,这里一变按钮即刻跟着变。
    pub fn set_ignored_update_version(&mut self, version: Option<String>, cx: &mut Context<Self>) {
        let next = version
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        if self.config.ignored_update_version == next {
            return;
        }
        self.config.ignored_update_version = next;
        self.save_config_soon(cx);
        cx.changed(StoreEvent::Config(ConfigSection::Settings));
    }

    /// 「接收预览版更新」开关(`Some(true)` / `Some(false)`)。Workspace 观察着 store,
    /// 配置一变即按新频道刷新后台提醒并隐藏不合频道的旧预览版提示。
    pub fn set_include_prerelease_updates(&mut self, include: bool, cx: &mut Context<Self>) {
        let next = Some(include);
        if self.config.include_prerelease_updates == next {
            return;
        }
        self.config.include_prerelease_updates = next;
        self.save_config_soon(cx);
        cx.changed(StoreEvent::Config(ConfigSection::Settings));
    }

    // === 按需扩展(设置 →「扩展」页)===

    /// 扩展下载地址模板:`None` / 空串 = 默认的 GitHub release 地址(不写进库)。合不合规由
    /// 设置页判过(`extensions::is_valid_template`),这里只归一。顺手同步给下载服务 ——
    /// 后台的部署补齐拿不到 store,读的是那边的副本。
    pub fn set_extensions_download_url(&mut self, url: Option<String>, cx: &mut Context<Self>) {
        let next = url
            .map(|url| url.trim().to_string())
            .filter(|url| !url.is_empty());
        if self.config.extensions_download_url == next {
            return;
        }
        self.config.extensions_download_url = next.clone();
        crate::extensions::set_download_template(next.clone());
        crate::updater::set_download_template(next);
        self.save_config_soon(cx);
        cx.changed(StoreEvent::Config(ConfigSection::Settings));
    }

    // === 快捷键(设置 →「快捷键」页)===

    /// 改一组快捷键:`Some(键位串)` = 改成它,`None` = 解绑;与默认键位相同的从覆盖表里删掉
    /// (只存与默认不同的项)。「替换」= 一次传两条(对方解绑 + 自己改),keymap 只追加一批。
    /// 认不认得、合不合法由设置页录制时判过,这里不重判(`write_override` 只认表里可改的 id)。
    pub fn set_hotkeys(&mut self, changes: &[(&str, Option<String>)], cx: &mut Context<Self>) {
        let platform = crate::hotkeys::Platform::current();
        let mut next = self.config.hotkey_overrides.clone();
        for (id, keystroke) in changes {
            crate::hotkeys::write_override(&mut next, id, keystroke.as_deref(), platform);
        }
        self.commit_hotkey_overrides(next, cx);
    }

    /// 恢复默认:`Some(id)` 只恢复那一条,`None` 恢复全部(只清本版本认得的条目,
    /// 新版本留下的原样保留,见 `hotkeys::reset_overrides`)。
    pub fn reset_hotkeys(&mut self, id: Option<&str>, cx: &mut Context<Self>) {
        let mut next = self.config.hotkey_overrides.clone();
        crate::hotkeys::reset_overrides(&mut next, id);
        self.commit_hotkey_overrides(next, cx);
    }

    /// 覆盖表换成 `next`:**先改 keymap 再落盘** —— 改键即时生效,不等 500ms 防抖
    /// (机制见 `hotkeys::apply_overrides`)。
    fn commit_hotkey_overrides(
        &mut self,
        next: std::collections::BTreeMap<String, String>,
        cx: &mut Context<Self>,
    ) {
        if next == self.config.hotkey_overrides {
            return;
        }
        self.config.hotkey_overrides = next;
        // 丢弃说明不再打:这里写进去的都过了设置页的校验,剩下的只会是启动时已经记过一次的
        // (新版本留下的认不出的 id 原样留在表里,每改一次键都喊一遍只是噪音)
        let _ = crate::hotkeys::apply_overrides(&self.config.hotkey_overrides, cx);
        self.save_config_soon(cx);
        cx.changed(StoreEvent::Config(ConfigSection::Settings));
    }

    // === 界面语言 ===

    /// 当前界面语言。取自配置,认不出(或没设过)时回落到**进程内实际生效**的那个
    /// —— 也就是启动时 `i18n::install` 按系统语言探测出来的结果,这样语言切换
    /// 段控件的高亮与眼前看到的文案始终一致。
    pub fn locale(&self) -> mt_i18n::Locale {
        self.config
            .locale
            .as_deref()
            .and_then(mt_i18n::Locale::from_code)
            .unwrap_or_else(mt_i18n::locale)
    }

    /// 切界面语言。对应 TS 侧 `useI18nStore.setLang`,只是落点从 localStorage
    /// 换成了 `config.locale`(GPUI 没有 localStorage,配置文件是唯一的持久层)。
    ///
    /// **一定要落盘**:探测出来的语言不写、用户选的语言必写 —— 否则下次启动又被
    /// 系统语言盖回去,选择等于没生效。
    pub fn set_locale(&mut self, locale: mt_i18n::Locale, cx: &mut Context<Self>) {
        let code = locale.code().to_string();
        if self.config.locale.as_deref() == Some(code.as_str()) && mt_i18n::locale() == locale {
            return;
        }
        self.config.locale = Some(code);
        // 进程内切换 + 全窗口重绘(观察者顺带把 gpui-component 的 rust-i18n 也改了)
        crate::i18n::switch(locale, cx);
        // GUI 会话的页签名是摘要里拼好的串(分叉会话带「分叉 · / Fork ·」前缀):按新语言重拼一次,
        // 否则要等这个会话下次有动静才跟上
        if self.sync_agent_summaries() {
            cx.emit(StoreEvent::PaneStatusChanged);
        }
        self.save_config_soon(cx);
        cx.changed(StoreEvent::Config(ConfigSection::Locale));
    }

    // === pane 重命名 ===

    /// 改 tab 标题。空字符串 = 恢复默认(shell 名)。
    ///
    /// **不落盘** —— `SavedPane` 里没有这个字段,装机版同样只在运行时保留
    /// (`serializeSplitNode` 只写 shellName/cwd/aiSession)。磁盘格式一字不改。
    pub fn rename_pane(
        &mut self,
        project_id: &str,
        pane_id: &str,
        title: &str,
        cx: &mut Context<Self>,
    ) {
        let title = title.trim();
        let mut agent_sid = None;
        if let Some(state) = self.project_states.get_mut(project_id)
            && let Some(pane) = state.pane_mut(pane_id)
        {
            pane.custom_title = if title.is_empty() {
                None
            } else {
                Some(title.to_string())
            };
            agent_sid = pane.agent_session_id.clone();
            cx.changed(StoreEvent::PaneRenamed);
        }
        if let Some(sid) = agent_sid
            && !title.is_empty()
        {
            self.agent_manager.rename_session(&sid, title.to_string());
            self.sync_agent_summaries();
        }
    }

    /// 移动端改会话名:按 `pane_id` **全局**定位 —— 移动端只认得 pane,
    /// 不知道它挂在哪个项目下(`src/store.ts:1163-1180`)。
    ///
    /// 空串 = 清除自定义名、回落 shell 名。**不落盘**:`SavedPane` 里没有
    /// `customTitle`,AI 会话本来也活不过重启。
    ///
    /// 与 [`Self::rename_pane`] 并存:那条是 F2 / 右键改名(知道项目、要 trim),
    /// 这条是移动端来的 —— 标题**已经在 mt-relay 里收敛过**
    /// (trim + 去控制字符 + 64 字符限长,`relay.rs:709-716`),
    /// 这里不再叠加任何收敛,否则两处限长会打架。
    pub fn rename_pane_by_id(&mut self, pane_id: &str, title: &str, cx: &mut Context<Self>) {
        if rename_pane_in_states(&mut self.project_states, pane_id, title) {
            if let Some(sid) = mt_app_core::agent_session::AgentSessionId::from_tracker_id(pane_id)
                && !title.is_empty()
            {
                self.agent_manager.rename_session(&sid, title.to_string());
                self.sync_agent_summaries();
            }
            cx.changed(StoreEvent::PaneRenamed);
        }
    }

    // === 移动端中转 ===

    /// `pty_id` → `(project_id, pane_id)` 反查。
    ///
    /// 移动端指令只带 PTY 编号,而 [`Self::write_to_pane`] 要「项目 + pane」。
    pub fn pane_of_pty(&self, pty_id: u32) -> Option<(String, String)> {
        find_pane_of_pty(&self.project_states, pty_id)
    }

    /// 这个 pane 的 PTY 起没起来 —— 定局后答复(`true` = 起来了)。
    ///
    /// `spawn_pane` 就算 PTY 起不来也照样返回 `PaneState`(视图里画一行红字),
    /// 而 [`Self::write_to_pane`] 在起失败后是静默丢弃的 —— 移动端发起会话的
    /// 回执要靠这一条把「终端根本没起来」与「命令已写入」分开。
    ///
    /// PTY 在后台起,建完 pane 那一刻还没有结论,所以这是个等待口(见
    /// [`TerminalPane::spawn_settled`]);终端实体不在 → 立刻答 `false`。
    /// 接收端拿到 `Canceled`(pane 在定局前没了)也按失败算。
    pub fn pane_spawn_settled(
        &self,
        pty_id: u32,
        _cx: &mut App,
    ) -> futures::channel::oneshot::Receiver<bool> {
        match self.sessions.get(&pty_id) {
            Some(session) => session.spawn_settled(),
            None => {
                let (tx, rx) = futures::channel::oneshot::channel();
                let _ = tx.send(false);
                rx
            }
        }
    }

    /// 中转连接状态(`RelayEvents::status_changed` 的落点)。
    pub fn mobile_relay_status(&self) -> Option<&MobileRelayStatusPayload> {
        self.mobile_relay_status.as_ref()
    }

    pub fn set_mobile_relay_status(
        &mut self,
        status: MobileRelayStatusPayload,
        cx: &mut Context<Self>,
    ) {
        if self.mobile_relay_status.as_ref() == Some(&status) {
            return;
        }
        self.mobile_relay_status = Some(status);
        cx.changed(StoreEvent::MobileRelayStatusChanged);
    }

    /// 移动端中转配置的**读**口径:整块缺失时回落 `Default`(含预置两条启动器),
    /// 与 `mt_config` 的迁移(`config.rs:666`)同口径。
    pub fn mobile_relay(&self) -> MobileRelayConfig {
        self.config.mobile_relay.clone().unwrap_or_default()
    }

    /// 移动端中转配置的**改**口径,对应原版 `withMobileRelayDefaults` 的
    /// `{ relayUrl:'', desktopKey:'', launchers:[], ...current, ...patch }`:
    /// 整块缺失时 `launchers` 取**空列表而不是预置两条** ——
    /// 凭空补预置会跟后端「用户删光是有意结果」的迁移规则打架
    /// (`src/utils/mobileRelayConfig.ts:8-10`)。
    ///
    /// 与 [`Self::mobile_relay`] 的差别只在「整块缺失」这一种情况下可见,
    /// 而 `load()` 的迁移保证了正常路径上这一块必然在场。
    fn mobile_relay_for_patch(&self) -> MobileRelayConfig {
        self.config
            .mobile_relay
            .clone()
            .unwrap_or_else(|| MobileRelayConfig {
                relay_url: String::new(),
                desktop_key: String::new(),
                desktop_id: String::new(),
                desktop_name: String::new(),
                launchers: Vec::new(),
            })
    }

    /// 确保本机已分配稳定的中转 `desktop_id`(32 位十六进制随机串)。
    /// 旧配置升级后首次启动或首次配置中转时自动补齐并立即落盘,此后重启不变。
    pub fn ensure_mobile_relay_desktop_id(&mut self, cx: &mut Context<Self>) -> String {
        let mut relay = self.mobile_relay_for_patch();
        let existing = relay.desktop_id.trim();
        if !existing.is_empty() {
            return existing.to_string();
        }
        let id = generate_desktop_id();
        relay.desktop_id = id.clone();
        self.config.mobile_relay = Some(relay);
        self.save_config_now();
        cx.changed(StoreEvent::Config(ConfigSection::MobileRelay));
        id
    }

    /// 写中转地址 + 桌面端密钥 + 设备展示名,**其余字段(启动器 / desktop_id)不动**。
    ///
    /// 立即落盘而不是 500ms 防抖(坑 8):原版是 `await saveConfigToDisk` 之后
    /// 才 `apply`,用户点完「保存并连接」立刻关掉应用,地址不该丢。
    ///
    /// **密钥在这里封存**(`key` 是面板交来的明文,见
    /// [`crate::secrets::stored_relay_key`]),与 SSH 密码的
    /// [`Self::upsert_ssh_connection`] 同一口径:封存失败就**不存密钥**(地址照存)
    /// 并把原因交给调用方就地提示 —— 宁可下次启动让用户再填一次,也不把明文写进库。
    pub fn set_mobile_relay_endpoint(
        &mut self,
        url: &str,
        key: &str,
        desktop_name: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let mut relay = self.mobile_relay_for_patch();
        relay.relay_url = url.to_string();
        relay.desktop_name = desktop_name.trim().to_string();
        if !url.trim().is_empty() && relay.desktop_id.trim().is_empty() {
            relay.desktop_id = generate_desktop_id();
        }
        let sealed = crate::secrets::stored_relay_key(key, &relay.desktop_key);
        relay.desktop_key = sealed.clone().unwrap_or_default();
        self.config.mobile_relay = Some(relay);
        self.save_config_now();
        cx.changed(StoreEvent::Config(ConfigSection::MobileRelay));
        sealed.map(|_| ())
    }

    /// 写启动器名单,**地址与密钥一个不动**。同样立即落盘。
    pub fn set_launchers(&mut self, launchers: Vec<AiLauncher>, cx: &mut Context<Self>) {
        let mut relay = self.mobile_relay_for_patch();
        relay.launchers = launchers;
        self.config.mobile_relay = Some(relay);
        self.save_config_now();
        cx.changed(StoreEvent::Config(ConfigSection::MobileRelay));
    }

    /// 手机端(PWA)链接:配了中转地址才有。`pane_id` 给了就带 `#pane=` 深链,
    /// 同时附带 `?desktop=` 指向本机,点开直接切到这台电脑并进该会话的对话镜像。
    ///
    /// 只看地址不看配对状态:手机还没配对时点开是「去桌面端扫码」那一屏,
    /// 本身就是正确的指引。
    pub fn mobile_pwa_link(&self, pane_id: Option<&str>) -> Option<String> {
        let relay = self.config.mobile_relay.as_ref()?;
        if relay.relay_url.trim().is_empty() {
            return None;
        }
        Some(match pane_id {
            Some(pane_id) => {
                crate::mobile_relay::pane_url(&relay.relay_url, &relay.desktop_id, pane_id)
            }
            None => crate::mobile_relay::relay_desktop_url(&relay.relay_url, &relay.desktop_id),
        })
    }

    // === 远程通知(issue #87)===

    /// 远程通知的非凭据字段(开关 / 渠道勾选 / 服务器地址 / chat id / 模板)。
    ///
    /// 立即落盘而不是 500ms 防抖:与中转配置同一条理由 —— 用户填完点「测试发送」
    /// 就关掉应用,配置不该丢。
    pub fn patch_remote_notify(
        &mut self,
        edit: impl FnOnce(&mut RemoteNotifyConfig),
        cx: &mut Context<Self>,
    ) {
        let before = self.config.remote_notify.clone();
        edit(&mut self.config.remote_notify);
        if self.config.remote_notify == before {
            return;
        }
        self.save_config_now();
        cx.changed(StoreEvent::Config(ConfigSection::Settings));
    }

    /// 写一处远程通知凭据(`plain` 是设置页交来的明文)。
    ///
    /// **在这里封存**,与 [`Self::set_mobile_relay_endpoint`] 同一口径:封存失败就
    /// **不存**(清成空串)并把原因交给调用方就地提示 —— 宁可让用户再填一次,也不把
    /// 明文写进库。没改(与旧信封解出来一致)就沿用旧信封,不白白改写库。
    pub fn set_remote_notify_secret(
        &mut self,
        secret: crate::remote_notify::PushSecret,
        plain: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let existing = secret.stored(&self.config.remote_notify).to_string();
        let sealed = crate::secrets::stored_secret(plain, &existing);
        let next = sealed.clone().unwrap_or_default();
        if next != existing {
            *secret.slot(&mut self.config.remote_notify) = next;
            self.save_config_now();
            cx.changed(StoreEvent::Config(ConfigSection::Settings));
        }
        sealed.map(|_| ())
    }
}

/// 生成本机在中转上的稳定唯一标识(32 位小写十六进制,128 bit 系统随机数)。
/// 与 `ssh_activity` 同一随机源(`ring::rand::SystemRandom`),不额外拉 uuid 依赖;
/// 系统随机源极罕见失败时退到纳秒时间戳 + 进程号,绝不 panic。
fn generate_desktop_id() -> String {
    use ring::rand::{SecureRandom, SystemRandom};
    use std::fmt::Write as _;

    let mut bytes = [0u8; 16];
    if SystemRandom::new().fill(&mut bytes).is_err() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let pid = u128::from(std::process::id());
        bytes = (nanos ^ (pid << 96)).to_le_bytes();
    }
    let mut out = String::with_capacity(32);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn 停用名单增删() {
        // 停用:补规范 key
        assert_eq!(
            toggled_scan_disabled(&[], AgentKind::Codex, false),
            keys(&["codex"])
        );
        // 重复停用不重复记
        assert_eq!(
            toggled_scan_disabled(&keys(&["codex"]), AgentKind::Codex, false),
            keys(&["codex"])
        );
        // 启用:这一家的各种写法都摘掉,认不出的条目原样留着、次序不动
        assert_eq!(
            toggled_scan_disabled(
                &keys(&["未来的某家", "CODEX", "grok", "codex"]),
                AgentKind::Codex,
                true
            ),
            keys(&["未来的某家", "grok"])
        );
        // 别名按 agent 表认
        assert_eq!(
            toggled_scan_disabled(&keys(&["antigravity"]), AgentKind::Agy, true),
            Vec::<String>::new()
        );
    }

    #[test]
    fn 配置到扫描范围() {
        let mut config = AppConfig::default();
        assert_eq!(scan_scope_of(&config), ScanScope::ALL);
        config.session_scan_disabled = keys(&["codex", "未来的某家"]);
        let scope = scan_scope_of(&config);
        assert!(!scope.scans(AgentKind::Codex));
        assert!(scope.scans(AgentKind::Claude));
        assert!(scope.scans(AgentKind::Agy));
    }
}
