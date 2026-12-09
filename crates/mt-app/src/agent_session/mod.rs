//! 非终端 GUI Agent Session 视图模块（与终端 tab 同级挂载在 `TerminalArea` 的 `SplitNode::Leaf` 内）。
//!
//! 组件树：
//! ```text
//! AgentSessionView
//!  ├─ Header (34px: Agent 标识 / 标题 / Worktree 分支 / 用量 / 在终端打开)
//!  ├─ Timeline (gpui::list(ListAlignment::Bottom) + 增量冻结 Markdown 块 + 聚合 WorkLog)
//!  ├─ TurnDiffPreview (可选展开条：展示本轮统一 diff + 一键回滚)
//!  ├─ PendingInteraction (粘性审批 / AskUserQuestion 卡片)
//!  └─ Composer (排队条 / @·/ 补全浮层 / 附件 chip / Textarea / 模型·模式·发送·停止)
//! ```

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement, IntoElement, KeyDownEvent, ListAlignment, ListState, MouseButton,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Subscription, Task,
    Window, actions, div, list, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputEvent, TextareaState};
use gpui_component::scroll::Scrollbar;
use mt_app_core::agent_session::{
    AgentRunStatus, AgentSessionId, AgentThreadState, BuiltinSlashCommand, ComposerSubmission,
    ComposerTriggerKind, InteractionReply, MessageAttachment, PermissionMode, SkillSourceKind,
    SlashMenuItem, detect_composer_trigger, extend_replacement_range_for_trailing_space,
    replace_text_range, resolve_skill_source_kind, search_skill_items, search_slash_menu_items,
    skills_for_slash_menu, slash_commands_for_slash_menu, slash_items_for_prompt_position,
};
use mt_service::agent_session::AgentSessionManager;
use mt_ui::icons::{AiVendor, BrandIcon, StatusDot, StatusKind};

use crate::clipboard::{self, ClipboardImage};
use crate::file_viewer::CodeCopyFeedback;
use crate::i18n::{t, tr};
use crate::notify::ToastKind;
use crate::prompt::Confirm;
use crate::store::{AppStore, StoreEvent};
use crate::toast;
use crate::tree::StatusLight;
use crate::ui;

mod composer;
mod icons;
mod interaction;
mod new_dialog;
mod timeline;

pub use composer::COMPOSER_CONTEXT;
pub(crate) use icons::ICON_SPARKLE;
pub use new_dialog::{open_new_session_dialog, open_new_session_dialog_at};

actions!(agent_session, [AgentComposerSend]);

/// 视图向 `AppStore` 上报的焦点事件（与 `PaneEvent::Focused` 同构，驱动多分屏焦点底线）。
pub enum AgentViewEvent {
    Focused,
}

impl EventEmitter<AgentViewEvent> for AgentSessionView {}

use icons::{
    CONTENT_MAX_W, ICON_BRANCH, ICON_CLOSE, ICON_TERMINAL, SurfaceTone, icon,
};
use timeline::{TimelineRow, project_rows, render_row, session_markdown_style};

/// 流式 delta 期间的渲染节流窗口（约 30Hz，避免每个 token 都触发整页重排）。
const STREAM_FLUSH_INTERVAL: Duration = Duration::from_millis(33);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CompletionKind {
    File,
    Command,
    Skill,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum CompletionAction {
    InsertFile(String),
    InsertText(String),
    OpenModelPicker,
}

#[derive(Clone, Debug)]
pub(super) struct CompletionItem {
    /// 可选弱化前缀（如 `/` 菜单里的 `/skill:` 或 `$` 菜单里的 `$`）。
    pub muted_prefix: Option<String>,
    pub label: String,
    pub description: String,
    /// 可选右侧来源徽章（如「项目」「个人」「系统」）。
    pub badge: Option<String>,
    pub action: CompletionAction,
}

#[derive(Clone, Debug)]
pub(super) struct CompletionPopup {
    pub kind: CompletionKind,
    pub trigger_start_byte: usize,
    pub trigger_end_byte: usize,
    pub trigger_key: String,
    pub items: Vec<CompletionItem>,
    pub selected: usize,
}

/// 单个 GUI Agent Session 页签视图实体。
pub struct AgentSessionView {
    id: AgentSessionId,
    store: Entity<AppStore>,
    manager: Arc<AgentSessionManager>,
    focus_handle: FocusHandle,
    composer_input: Entity<TextareaState>,
    attachments: Vec<MessageAttachment>,
    list_state: ListState,
    cached_rows: Rc<Vec<TimelineRow>>,
    expanded_items: HashSet<String>,
    question_drafts: HashMap<String, HashMap<String, String>>,
    completion: Option<CompletionPopup>,
    dismissed_trigger_key: Option<String>,
    project_files: Option<Vec<String>>,
    files_loading: bool,
    turn_diff_preview: Option<(u64, String)>,
    code_copy: Entity<CodeCopyFeedback>,
    throttle_task: Option<Task<()>>,
    pick_task: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl AgentSessionView {
    pub fn new(
        id: AgentSessionId,
        store: Entity<AppStore>,
        manager: Arc<AgentSessionManager>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let composer_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 10)
                .placeholder(t("agentSession", "composerPlaceholder"))
        });
        let code_copy = cx.new(|_| CodeCopyFeedback::default());

        let initial_rows = manager
            .snapshot(&id)
            .map(|st| project_rows(&st))
            .unwrap_or_default();
        let row_count = initial_rows.len();
        let list_state = ListState::new(row_count, ListAlignment::Bottom, px(400.0)).measure_all();

        let mut subs = Vec::new();
        subs.push(cx.subscribe_in(&store, window, |this, _, event: &StoreEvent, window, cx| {
            match event {
                StoreEvent::AgentSessionsChanged => {
                    this.refresh_rows_now(cx);
                    if this.completion.is_some() {
                        this.refresh_completion(window, cx);
                    }
                }
                StoreEvent::AgentSessionContentChanged => {
                    this.schedule_throttled_refresh(cx);
                    if this.completion.is_some() {
                        this.refresh_completion(window, cx);
                    }
                }
                StoreEvent::Config(_) => {
                    cx.notify();
                }
                _ => {}
            }
        }));
        subs.push(
            cx.subscribe_in(&composer_input, window, |this, _, event: &InputEvent, window, cx| {
                match event {
                    InputEvent::Change => {
                        this.refresh_completion(window, cx);
                        cx.notify();
                    }
                    InputEvent::Focus => {
                        cx.emit(AgentViewEvent::Focused);
                    }
                    _ => {}
                }
            }),
        );

        Self {
            id,
            store,
            manager,
            focus_handle,
            composer_input,
            attachments: Vec::new(),
            list_state,
            cached_rows: Rc::new(initial_rows),
            expanded_items: HashSet::new(),
            question_drafts: HashMap::new(),
            completion: None,
            dismissed_trigger_key: None,
            project_files: None,
            files_loading: false,
            turn_diff_preview: None,
            code_copy,
            throttle_task: None,
            pick_task: None,
            _subs: subs,
        }
    }

    /// 切到本页签时刷新行并把焦点交到 Composer（逻辑焦点与未看绿点已由 `AppStore::focus_pane` 统一收口）。
    pub fn on_activated(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_rows_now(cx);
        self.focus_composer(window, cx);
    }

    pub(crate) fn focus_composer(&self, window: &mut Window, cx: &mut App) {
        self.composer_input
            .read(cx)
            .focus_handle(cx)
            .focus(window, cx);
    }

    pub fn contains_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus_handle.contains_focused(window, cx)
            || self
                .composer_input
                .read(cx)
                .focus_handle(cx)
                .contains_focused(window, cx)
    }

    fn snapshot(&self, _cx: &App) -> Option<AgentThreadState> {
        self.manager.snapshot(&self.id)
    }

    fn schedule_throttled_refresh(&mut self, cx: &mut Context<Self>) {
        if self.throttle_task.is_some() {
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(STREAM_FLUSH_INTERVAL).await;
            let _ = this.update(cx, |this, cx| {
                this.throttle_task = None;
                this.refresh_rows_now(cx);
            });
        });
        self.throttle_task = Some(task);
    }

    fn refresh_rows_now(&mut self, cx: &mut Context<Self>) {
        self.throttle_task = None;
        let next = self
            .snapshot(cx)
            .map(|st| project_rows(&st))
            .unwrap_or_default();
        let old_len = self.cached_rows.len();
        let new_len = next.len();
        self.cached_rows = Rc::new(next);
        if new_len != old_len {
            // ListAlignment::Bottom 会在底部对齐时自动保持贴底，无需强制打断用户上翻阅读
            self.list_state.splice(0..old_len, new_len);
        } else if new_len > 0 {
            // 最后一行（如活跃 WorkLog / 流式尾段）高度可能变化，仅使末行失效重测
            let last = new_len - 1;
            self.list_state.splice(last..new_len, 1);
        }
        cx.notify();
    }

    pub(super) fn toggle_expanded(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.expanded_items.remove(key) {
            self.expanded_items.insert(key.to_string());
        }
        // 展开/收起会改变 Work Log 行高，重测列表项高度避免裁切或留白
        let len = self.cached_rows.len();
        if len > 0 {
            self.list_state.splice(0..len, len);
        }
        cx.notify();
    }

    pub(super) fn send_interaction_reply(
        &mut self,
        reply: InteractionReply,
        cx: &mut Context<Self>,
    ) {
        if let InteractionReply::QuestionAnswers { ref request_id, .. } = reply {
            self.question_drafts.remove(request_id);
        }
        let mgr = self.store.read(cx).agent_manager();
        mgr.reply_interaction(&self.id, reply);
        cx.notify();
    }

    pub(super) fn toggle_question_option(
        &mut self,
        request_id: &str,
        question_key: &str,
        option_label: &str,
        multi_select: bool,
        cx: &mut Context<Self>,
    ) {
        let entry = self
            .question_drafts
            .entry(request_id.to_string())
            .or_default();
        if multi_select {
            let mut parts: Vec<String> = entry
                .get(question_key)
                .map(|s| {
                    s.split(", ")
                        .filter(|p| !p.is_empty())
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();
            if let Some(pos) = parts.iter().position(|p| p == option_label) {
                parts.remove(pos);
            } else {
                parts.push(option_label.to_string());
            }
            entry.insert(question_key.to_string(), parts.join(", "));
        } else {
            entry.insert(question_key.to_string(), option_label.to_string());
        }
        cx.notify();
    }

    pub(super) fn submit_question_answers(&mut self, request_id: &str, cx: &mut Context<Self>) {
        let answers = self
            .question_drafts
            .remove(request_id)
            .unwrap_or_default();
        if answers.is_empty() {
            return;
        }
        self.send_interaction_reply(
            InteractionReply::QuestionAnswers {
                request_id: request_id.to_string(),
                answers,
            },
            cx,
        );
    }

    pub(super) fn submit_composer(
        &mut self,
        steer: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = self.composer_input.read(cx).value().trim().to_string();
        if text.is_empty() && self.attachments.is_empty() {
            return;
        }
        let attachments = std::mem::take(&mut self.attachments);
        self.completion = None;
        self.dismissed_trigger_key = None;
        self.composer_input.update(cx, |input, cx| {
            input.set_value(String::new(), window, cx);
        });

        let mgr = self.store.read(cx).agent_manager();
        mgr.send_submission(
            &self.id,
            ComposerSubmission {
                text,
                attachments,
                steer,
            },
        );
        self.refresh_rows_now(cx);
    }

    pub(super) fn interrupt(&mut self, cx: &mut Context<Self>) {
        let mgr = self.store.read(cx).agent_manager();
        mgr.interrupt(&self.id);
    }

    pub(super) fn select_model(&mut self, model: String, cx: &mut Context<Self>) {
        let mgr = self.store.read(cx).agent_manager();
        mgr.set_model(&self.id, model);
    }

    pub(super) fn select_effort(&mut self, effort: String, cx: &mut Context<Self>) {
        let mgr = self.store.read(cx).agent_manager();
        mgr.set_effort(&self.id, effort);
    }

    pub(super) fn select_permission_mode(&mut self, mode: PermissionMode, cx: &mut Context<Self>) {
        let mgr = self.store.read(cx).agent_manager();
        mgr.set_permission_mode(&self.id, mode);
    }

    pub(super) fn remove_queued(&mut self, index: usize, cx: &mut Context<Self>) {
        let mgr = self.store.read(cx).agent_manager();
        mgr.remove_queued_prompt(&self.id, index);
    }

    pub(super) fn remove_attachment(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.attachments.len() {
            self.attachments.remove(index);
            cx.notify();
        }
    }

    /// 捕获粘贴（`Ctrl/Cmd+V` 或输入框右键「粘贴」）：
    /// 1. 剪贴板里的复制文件（资源管理器 `Ctrl+C` 图片/文件 → `ExternalPaths`）；
    /// 2. 剪贴板位图/截图（Win+Shift+S / 微信 / QQ 的 `CF_DIB`/`CF_BITMAP` 及浏览器「复制图片」）；
    /// 3. 单行本地现有图片路径（如资源管理器「复制文件地址」或终端截图路径）。
    ///
    /// 返回 `true` 表示已作为附件消费，调用方应 `stop_propagation()` 阻止 `Textarea` 再插入文本；
    /// 普通文本粘贴返回 `false` 放行给 `Textarea`。
    pub(super) fn try_paste_clipboard_attachment(&mut self, cx: &mut Context<Self>) -> bool {
        let item = cx.read_from_clipboard();

        // 1. 资源管理器 / Finder 复制的文件（含图片与普通文件）
        if let Some(paths) = item.as_ref().and_then(|it| {
            it.entries().iter().find_map(|entry| match entry {
                gpui::ClipboardEntry::ExternalPaths(ext) if !ext.paths().is_empty() => {
                    Some(ext.paths().to_vec())
                }
                _ => None,
            })
        }) {
            self.attach_external_paths(&paths, cx);
            return true;
        }

        // 2. 系统截图 / 浏览器复制图片（Win32 CF_DIB/CF_BITMAP 优先，再退 gpui Image entry）
        match read_composer_clipboard_image(item.as_ref()) {
            ClipboardImage::Saved(path) => {
                let normalized = normalize_image_for_agent(&path);
                let name = normalized
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("image.png")
                    .to_string();
                self.push_image_attachment(normalized, name);
                cx.notify();
                return true;
            }
            ClipboardImage::Unreadable => {
                if let Some(st) = self.snapshot(cx) {
                    toast::push_message(
                        ToastKind::Error,
                        st.project_id,
                        st.title,
                        t("agentSession", "attachImage").to_string(),
                        cx,
                    );
                }
                return true;
            }
            ClipboardImage::None => {}
        }

        // 3. 单行本地已有图片文件路径（例如「复制文件地址」带引号的路径）
        if let Some(text) = item.as_ref().and_then(|it| it.text())
            && let Some(path) = parse_clipboard_image_file_path(&text)
        {
            self.attach_external_paths(&[path], cx);
            return true;
        }

        false
    }

    /// 打开系统原生文件选择器以附加本地图片（支持多选），选完后将焦点还给 Composer。
    pub(super) fn pick_image_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(t("agentSession", "attachImage").into()),
        });
        self.pick_task = Some(cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = prompt.await else {
                return;
            };
            if paths.is_empty() {
                return;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                this.attach_external_paths(&paths, cx);
                this.focus_composer(window, cx);
            });
        }));
    }

    fn push_image_attachment(&mut self, path: PathBuf, name: String) {
        let path_str = path.to_string_lossy().into_owned();
        if self.attachments.iter().any(|a| {
            matches!(a, MessageAttachment::LocalImage { path: p, .. } if p == &path_str)
        }) {
            return;
        }
        self.attachments.push(MessageAttachment::LocalImage {
            path: path_str,
            name,
        });
    }

    pub(crate) fn attach_external_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        let cwd = self.snapshot(cx).map(|s| s.cwd).unwrap_or_default();
        for p in paths {
            let orig_name = p
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            if is_image_extension(p) {
                let normalized = normalize_image_for_agent(p);
                let name = if orig_name.is_empty() {
                    normalized
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("image.png")
                        .to_string()
                } else {
                    orig_name
                };
                self.push_image_attachment(normalized, name);
            } else {
                let path_str = p.to_string_lossy().into_owned();
                if self.attachments.iter().any(|a| {
                    matches!(a, MessageAttachment::FileMention { path: existing, .. } if existing == &path_str)
                }) {
                    continue;
                }
                let display = p
                    .strip_prefix(&cwd)
                    .map(|r| r.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_else(|_| path_str.clone());
                self.attachments.push(MessageAttachment::FileMention {
                    path: path_str,
                    display,
                });
            }
        }
        cx.notify();
    }

    pub(super) fn handle_composer_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &event.keystroke;
        // 补全浮层打开时，支持 ↑ / ↓ / Tab / Enter / Esc 快速选择或关闭
        if let Some(popup) = self.completion.as_mut() {
            if ks.key.as_str() == "escape" {
                self.dismissed_trigger_key = Some(popup.trigger_key.clone());
                self.completion = None;
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if !popup.items.is_empty() {
                let len = popup.items.len();
                match ks.key.as_str() {
                    "up" => {
                        popup.selected = if popup.selected == 0 {
                            len - 1
                        } else {
                            popup.selected - 1
                        };
                        cx.stop_propagation();
                        cx.notify();
                    }
                    "down" => {
                        popup.selected = (popup.selected + 1) % len;
                        cx.stop_propagation();
                        cx.notify();
                    }
                    "tab" => {
                        let idx = popup.selected;
                        cx.stop_propagation();
                        self.apply_completion(idx, window, cx);
                    }
                    _ => {}
                }
            }
        }
    }

    /// 焦点停在时间线区域（不在 `Textarea` 内）按 Ctrl/Cmd+V 时，同样支持直接贴入剪贴板图片并聚焦输入框。
    fn handle_root_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &event.keystroke;
        let is_paste = ks.key.eq_ignore_ascii_case("v")
            && ((cfg!(target_os = "macos") && ks.modifiers.platform)
                || (!cfg!(target_os = "macos") && ks.modifiers.control))
            && !ks.modifiers.alt
            && !ks.modifiers.shift;
        if is_paste && self.try_paste_clipboard_attachment(cx) {
            self.focus_composer(window, cx);
            cx.stop_propagation();
        }
    }

    fn refresh_completion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (value, cursor, has_selection) = {
            let input = self.composer_input.read(cx);
            (
                input.value().to_string(),
                input.cursor(),
                !input.selected_range().is_empty(),
            )
        };
        if has_selection {
            self.completion = None;
            return;
        }

        let Some(trigger) = detect_composer_trigger(&value, cursor) else {
            self.dismissed_trigger_key = None;
            self.completion = None;
            return;
        };

        let trigger_key = trigger.cache_key();
        if self.dismissed_trigger_key.as_deref() == Some(trigger_key.as_str()) {
            self.completion = None;
            return;
        }

        let prev_selected = self
            .completion
            .as_ref()
            .filter(|p| p.trigger_key == trigger_key)
            .map(|p| p.selected)
            .unwrap_or(0);

        match trigger.kind {
            ComposerTriggerKind::File => {
                self.ensure_project_files_loaded(window, cx);
                let q = trigger.query.to_ascii_lowercase();
                let items: Vec<CompletionItem> = self
                    .project_files
                    .as_deref()
                    .unwrap_or(&[])
                    .iter()
                    .filter(|p| q.is_empty() || p.to_ascii_lowercase().contains(&q))
                    .take(16)
                    .map(|p| CompletionItem {
                        muted_prefix: None,
                        label: format!("@{p}"),
                        description: String::new(),
                        badge: None,
                        action: CompletionAction::InsertFile(p.clone()),
                    })
                    .collect();
                let selected = prev_selected.min(items.len().saturating_sub(1));
                self.completion = Some(CompletionPopup {
                    kind: CompletionKind::File,
                    trigger_start_byte: trigger.range_start,
                    trigger_end_byte: trigger.range_end,
                    trigger_key,
                    items,
                    selected,
                });
            }
            ComposerTriggerKind::SlashCommand => {
                let (commands, skills) = self
                    .snapshot(cx)
                    .map(|s| (s.available_commands, s.available_skills))
                    .unwrap_or_default();
                let mut all_items: Vec<SlashMenuItem> = Vec::new();
                all_items.push(SlashMenuItem::Builtin {
                    command: BuiltinSlashCommand::Model,
                    description: t("agentSession", "slashModelDesc").to_string(),
                });
                for cmd in slash_commands_for_slash_menu(&commands, &skills) {
                    all_items.push(SlashMenuItem::ProviderCommand(cmd));
                }
                for sk in skills_for_slash_menu(&skills, true) {
                    all_items.push(SlashMenuItem::Skill(sk));
                }

                let positioned =
                    slash_items_for_prompt_position(all_items, trigger.at_prompt_start());
                let matched = search_slash_menu_items(positioned, &trigger.query);
                let items: Vec<CompletionItem> = matched
                    .into_iter()
                    .take(24)
                    .map(|entry| match entry {
                        SlashMenuItem::Builtin {
                            command,
                            description,
                        } => CompletionItem {
                            muted_prefix: None,
                            label: format!("/{}", command.name()),
                            description,
                            badge: None,
                            action: match command {
                                BuiltinSlashCommand::Model => CompletionAction::OpenModelPicker,
                            },
                        },
                        SlashMenuItem::ProviderCommand(cmd) => CompletionItem {
                            muted_prefix: None,
                            label: format!("/{}", cmd.name),
                            description: cmd.description,
                            badge: None,
                            action: CompletionAction::InsertText(format!("/{} ", cmd.name)),
                        },
                        SlashMenuItem::Skill(sk) => {
                            let badge = skill_source_badge(resolve_skill_source_kind(&sk));
                            CompletionItem {
                                muted_prefix: Some("/skill:".into()),
                                label: sk.display_label().to_string(),
                                description: sk.summary_text().to_string(),
                                badge: Some(badge.to_string()),
                                action: CompletionAction::InsertText(format!("${} ", sk.name)),
                            }
                        }
                    })
                    .collect();
                let selected = prev_selected.min(items.len().saturating_sub(1));
                self.completion = Some(CompletionPopup {
                    kind: CompletionKind::Command,
                    trigger_start_byte: trigger.range_start,
                    trigger_end_byte: trigger.range_end,
                    trigger_key,
                    items,
                    selected,
                });
            }
            ComposerTriggerKind::Skill => {
                let skills = self
                    .snapshot(cx)
                    .map(|s| s.available_skills)
                    .unwrap_or_default();
                let matched = search_skill_items(&skills, &trigger.query);
                let items: Vec<CompletionItem> = matched
                    .into_iter()
                    .take(24)
                    .map(|sk| {
                        let badge = skill_source_badge(resolve_skill_source_kind(&sk));
                        CompletionItem {
                            muted_prefix: Some("$".into()),
                            label: sk.display_label().to_string(),
                            description: sk.summary_text().to_string(),
                            badge: Some(badge.to_string()),
                            action: CompletionAction::InsertText(format!("${} ", sk.name)),
                        }
                    })
                    .collect();
                let selected = prev_selected.min(items.len().saturating_sub(1));
                self.completion = Some(CompletionPopup {
                    kind: CompletionKind::Skill,
                    trigger_start_byte: trigger.range_start,
                    trigger_end_byte: trigger.range_end,
                    trigger_key,
                    items,
                    selected,
                });
            }
        }
    }

    pub(super) fn dismiss_completion(&mut self, cx: &mut Context<Self>) {
        if let Some(popup) = self.completion.take() {
            self.dismissed_trigger_key = Some(popup.trigger_key);
            cx.notify();
        }
    }

    pub(super) fn apply_completion(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(popup) = self.completion.as_ref() else {
            return;
        };
        let Some(item) = popup.items.get(index) else {
            return;
        };
        let start = popup.trigger_start_byte;
        let end = popup.trigger_end_byte;
        let action = item.action.clone();
        let cur = self.composer_input.read(cx).value().to_string();

        match action {
            CompletionAction::InsertFile(rel_path) => {
                let cwd = self.snapshot(cx).map(|s| s.cwd).unwrap_or_default();
                let abs = cwd.join(&rel_path);
                if !self.attachments.iter().any(|a| {
                    matches!(a, MessageAttachment::FileMention { display, .. } if display == &rel_path)
                }) {
                    self.attachments.push(MessageAttachment::FileMention {
                        path: abs.to_string_lossy().into_owned(),
                        display: rel_path.clone(),
                    });
                }
                let replacement = format!("@{rel_path} ");
                let replace_end =
                    extend_replacement_range_for_trailing_space(&cur, end, &replacement);
                let (next_text, next_cursor) =
                    replace_text_range(&cur, start, replace_end, &replacement);
                self.composer_input.update(cx, |input, cx| {
                    input.set_value(next_text, window, cx);
                    input.set_selected_range(next_cursor..next_cursor, cx);
                });
            }
            CompletionAction::InsertText(replacement) => {
                let replace_end =
                    extend_replacement_range_for_trailing_space(&cur, end, &replacement);
                let (next_text, next_cursor) =
                    replace_text_range(&cur, start, replace_end, &replacement);
                self.composer_input.update(cx, |input, cx| {
                    input.set_value(next_text, window, cx);
                    input.set_selected_range(next_cursor..next_cursor, cx);
                });
            }
            CompletionAction::OpenModelPicker => {
                let (next_text, next_cursor) = replace_text_range(&cur, start, end, "");
                self.composer_input.update(cx, |input, cx| {
                    input.set_value(next_text, window, cx);
                    input.set_selected_range(next_cursor..next_cursor, cx);
                });
                self.completion = None;
                self.dismissed_trigger_key = None;
                if let Some(st) = self.snapshot(cx) {
                    let current_id = st
                        .active_model_option()
                        .map(|m| m.id.clone())
                        .or_else(|| st.model.clone());
                    let bounds = window.bounds();
                    let pos = gpui::point(
                        bounds.size.width * 0.5 - px(120.0),
                        (bounds.size.height - px(140.0)).max(px(64.0)),
                    );
                    composer::open_model_menu(
                        self,
                        &st.available_models,
                        current_id.as_deref(),
                        pos,
                        window,
                        cx,
                    );
                }
                cx.notify();
                return;
            }
        }
        self.completion = None;
        self.dismissed_trigger_key = None;
        cx.notify();
    }

    fn ensure_project_files_loaded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.project_files.is_some() || self.files_loading {
            return;
        }
        let Some(cwd) = self.snapshot(cx).map(|s| s.cwd) else {
            return;
        };
        self.files_loading = true;
        let bg = cx.background_executor().spawn(async move { scan_project_files(&cwd, 2000) });
        let weak = cx.entity().downgrade();
        window
            .spawn(cx, async move |cx| {
                let files = bg.await;
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.project_files = Some(files);
                        this.files_loading = false;
                        this.refresh_completion(window, cx);
                        cx.notify();
                    });
                });
            })
            .detach();
    }

    pub(super) fn toggle_turn_diff_preview(&mut self, turn_seq: u64, cx: &mut Context<Self>) {
        if self
            .turn_diff_preview
            .as_ref()
            .is_some_and(|(seq, _)| *seq == turn_seq)
        {
            self.turn_diff_preview = None;
            cx.notify();
            return;
        }
        let mgr = self.store.read(cx).agent_manager();
        match mgr.turn_unified_diff(&self.id, turn_seq) {
            Ok(patch) if !patch.trim().is_empty() => {
                self.turn_diff_preview = Some((turn_seq, patch));
            }
            Ok(_) => {
                self.turn_diff_preview = Some((
                    turn_seq,
                    t("agentSession", "emptyTurnDiff").to_string(),
                ));
            }
            Err(err) => {
                self.turn_diff_preview = Some((
                    turn_seq,
                    tr!("agentSession", "diffReadFailed", err = format!("{err:#}")),
                ));
            }
        }
        cx.notify();
    }

    pub(super) fn confirm_rewind_turn(
        &mut self,
        turn_seq: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mgr = self.store.read(cx).agent_manager();
        let sid = self.id.clone();
        let (pid, pname) = self
            .snapshot(cx)
            .map(|s| (s.project_id, s.title))
            .unwrap_or_default();
        Confirm::new(
            t("agentSession", "rewindConfirmTitle"),
            tr!(
                "agentSession",
                "rewindConfirmMessage",
                seq = turn_seq.to_string()
            ),
        )
        .ok_text(t("agentSession", "rewindConfirmOk"))
        .danger()
        .open(
            move |_window, cx| match mgr.rewind_turn(&sid, turn_seq) {
                Ok(_) => {
                    toast::push_message(
                        ToastKind::Info,
                        pid.clone(),
                        pname.clone(),
                        t("agentSession", "rewindSuccess").to_string(),
                        cx,
                    );
                }
                Err(err) => {
                    toast::push_message(
                        ToastKind::Error,
                        pid.clone(),
                        pname.clone(),
                        tr!("agentSession", "rewindFailed", err = format!("{err:#}")),
                        cx,
                    );
                }
            },
            window,
            cx,
        );
    }

    pub(super) fn trigger_relogin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(st) = self.snapshot(cx) else {
            return;
        };
        match st.driver {
            mt_app_core::agent_session::AgentDriverKind::CodexAppServer => {
                let mgr = self.store.read(cx).agent_manager();
                mgr.trigger_codex_login(&self.id);
            }
            mt_app_core::agent_session::AgentDriverKind::AgyAcp => {
                self.open_terminal_with_cmd(&st, "agy acp --login", window, cx);
            }
            mt_app_core::agent_session::AgentDriverKind::ClaudeStream => {
                self.open_terminal_with_cmd(&st, "claude", window, cx);
            }
        }
    }

    fn open_terminal_with_cmd(
        &mut self,
        st: &AgentThreadState,
        cmd: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cwd_str = st.cwd.to_string_lossy().into_owned();
        let pid = st.project_id.clone();
        let anchor = Some(self.id.tracker_id());
        let line = format!("{cmd}\r");
        self.store.update(cx, |store, cx| {
            if let Some(pane_id) =
                store.new_terminal_with_cwd(&pid, None, anchor, Some(cwd_str), window, cx)
            {
                store.write_to_pane(&pid, &pane_id, &line, cx);
                store.focus_pane(&pid, &pane_id, window, cx);
            }
        });
    }

    fn open_cwd_in_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(st) = self.snapshot(cx) else {
            return;
        };
        let cwd_str = st.cwd.to_string_lossy().into_owned();
        let pid = st.project_id.clone();
        let anchor = Some(self.id.tracker_id());
        self.store.update(cx, |store, cx| {
            let _ = store.new_terminal_with_cwd(&pid, None, anchor, Some(cwd_str), window, cx);
        });
    }

    fn render_header(
        &self,
        state: &AgentThreadState,
        tone: SurfaceTone,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let light = state.status_light();
        let dot_kind = status_light_to_dot(light);
        let vendor = AiVendor::from_session_type(state.driver.key());
        let status_text = match state.status {
            AgentRunStatus::Detached => t("agentSession", "statusDetached"),
            AgentRunStatus::Connecting => t("agentSession", "statusConnecting"),
            AgentRunStatus::Idle => t("agentSession", "statusIdle"),
            AgentRunStatus::Working => t("agentSession", "statusWorking"),
            AgentRunStatus::Error => t("agentSession", "statusError"),
        };

        div()
            .flex_none()
            .h(px(36.0))
            .w_full()
            .px(px(16.0))
            .border_b_1()
            .border_color(tone.border_soft)
            .bg(tone.header_bg)
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(BrandIcon::new(vendor).size(px(14.0)).color(ui::text_primary()))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .text_size(ui::font_px(12.5))
                    .text_color(ui::text_primary())
                    .child(state.title.clone()),
            )
            .when_some(state.worktree_branch.as_ref(), |el, branch| {
                el.child(
                    div()
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded(px(6.0))
                        .bg(tone.pill_bg)
                        .border_1()
                        .border_color(tone.border_soft)
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .text_size(ui::font_px(11.0))
                        .text_color(ui::text_secondary())
                        .child(icon(ICON_BRANCH, 11.5, ui::accent()))
                        .child(ui::mono(div()).child(branch.clone())),
                )
            })
            .when(state.usage.total_cost_usd > 0.0, |el| {
                el.child(
                    ui::mono(div())
                        .text_size(ui::font_px(11.0))
                        .text_color(ui::text_muted())
                        .child(format!("${:.4}", state.usage.total_cost_usd)),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .text_size(ui::font_px(11.0))
                    .text_color(ui::text_muted())
                    .child(StatusDot::new(dot_kind).size(px(7.5)))
                    .child(status_text),
            )
            .child(
                div()
                    .id("agent-open-terminal-btn")
                    .px(px(7.0))
                    .py(px(3.0))
                    .rounded(px(6.0))
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(ui::font_px(11.0))
                    .text_color(ui::text_secondary())
                    .cursor_pointer()
                    .hover(move |s| s.bg(tone.hover_bg).text_color(ui::text_primary()))
                    .child(icon(ICON_TERMINAL, 12.0, ui::text_muted()))
                    .child(t("agentSession", "openInTerminal"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_cwd_in_terminal(window, cx);
                    })),
            )
    }

    fn render_turn_diff_sheet(
        &self,
        tone: SurfaceTone,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        let (seq, patch) = self.turn_diff_preview.as_ref()?;
        let seq_val = *seq;
        let lines: Vec<String> = patch.lines().take(120).map(String::from).collect();
        Some(
            div()
                .flex_none()
                .w_full()
                .flex()
                .justify_center()
                .px(px(24.0))
                .pt(px(4.0))
                .pb(px(4.0))
                .child(
                    div()
                        .w_full()
                        .max_w(px(CONTENT_MAX_W))
                        .max_h(px(230.0))
                        .rounded(px(10.0))
                        .overflow_hidden()
                        .border_1()
                        .border_color(tone.border_card)
                        .bg(tone.card_bg)
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .flex_none()
                                .px(px(12.0))
                                .py(px(6.0))
                                .border_b_1()
                                .border_color(tone.border_soft)
                                .flex()
                                .items_center()
                                .justify_between()
                                .text_size(ui::font_px(11.5))
                                .text_color(ui::text_secondary())
                                .child(format!("Turn #{seq_val} Diff"))
                                .child(
                                    div()
                                        .id("close-turn-diff-sheet")
                                        .p(px(2.0))
                                        .rounded(px(4.0))
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(tone.hover_bg))
                                        .child(icon(ICON_CLOSE, 12.0, ui::text_muted()))
                                        .on_click(cx.listener(|this, _, _window, cx| {
                                            this.turn_diff_preview = None;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .id("turn-diff-scroll")
                                .flex_1()
                                .overflow_y_scroll()
                                .px(px(10.0))
                                .py(px(6.0))
                                .flex()
                                .flex_col()
                                .children(lines.into_iter().map(|line| {
                                    let (bg, fg) = if line.starts_with('+')
                                        && !line.starts_with("+++")
                                    {
                                        (ui::diff_add_bg(), ui::diff_add_text())
                                    } else if line.starts_with('-') && !line.starts_with("---") {
                                        (ui::diff_del_bg(), ui::diff_del_text())
                                    } else if line.starts_with("@@") {
                                        (tone.pill_bg, ui::accent())
                                    } else {
                                        (gpui::transparent_black(), ui::text_secondary())
                                    };
                                    ui::mono(div())
                                        .w_full()
                                        .px(px(4.0))
                                        .bg(bg)
                                        .text_size(ui::font_px(11.0))
                                        .text_color(fg)
                                        .child(line)
                                })),
                        ),
                ),
        )
    }
}

impl Focusable for AgentSessionView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for AgentSessionView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let has_bg = self.store.read(cx).background_art().is_some();
        let tone = SurfaceTone::resolve(has_bg);

        let Some(state) = self.snapshot(cx) else {
            return div()
                .size_full()
                .bg(tone.canvas_bg)
                .flex()
                .items_center()
                .justify_center()
                .text_size(ui::font_px(13.0))
                .text_color(ui::text_muted())
                .child(t("agentSession", "sessionClosed"))
                .into_any_element();
        };

        let rows = Rc::clone(&self.cached_rows);
        let is_empty = rows.is_empty();
        let cwd = state.cwd.clone();
        let expanded = self.expanded_items.clone();
        let code_copy = self.code_copy.clone();
        let text_style = session_markdown_style(tone, cx);

        let timeline_area = if is_empty {
            let vendor = AiVendor::from_session_type(state.driver.key());
            div()
                .flex_1()
                .w_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(10.0))
                .child(
                    div()
                        .w(px(42.0))
                        .h(px(42.0))
                        .rounded(px(12.0))
                        .bg(tone.card_bg)
                        .border_1()
                        .border_color(tone.border_card)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(BrandIcon::new(vendor).size(px(22.0)).color(ui::text_primary())),
                )
                .child(
                    div()
                        .text_size(ui::font_px(15.0))
                        .text_color(ui::text_primary())
                        .child(state.driver.label()),
                )
                .child(
                    div()
                        .text_size(ui::font_px(12.0))
                        .text_color(ui::text_muted())
                        .child(t("agentSession", "emptyHint")),
                )
                .into_any_element()
        } else {
            let list_el = list(
                self.list_state.clone(),
                cx.processor(move |_this, ix, _window, cx| {
                    let Some(row) = rows.get(ix) else {
                        return div().into_any_element();
                    };
                    render_row(row, ix, &cwd, tone, &expanded, &code_copy, &text_style, cx)
                }),
            )
            .size_full();

            div()
                .relative()
                .flex_1()
                .min_h(px(0.0))
                .w_full()
                .child(list_el)
                .child(Scrollbar::vertical(&self.list_state))
                .into_any_element()
        };

        let pending_el = interaction::render_pending_interaction(
            &state.pending_interactions,
            &self.question_drafts,
            tone,
            cx,
        );
        let diff_sheet = self.render_turn_diff_sheet(tone, cx);
        let composer_el = composer::render_composer(self, &state, tone, cx);

        div()
            .id(SharedString::from(format!("agent-session-view-{}", self.id)))
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(tone.canvas_bg)
            .flex()
            .flex_col()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| {
                    cx.emit(AgentViewEvent::Focused);
                }),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.handle_root_key_down(event, window, cx);
            }))
            .on_action(cx.listener(|this, _: &AgentComposerSend, window, cx| {
                // 若补全浮层打开且存在候选则优先确认补全，否则发送消息
                if let Some(popup) = this.completion.as_ref()
                    && !popup.items.is_empty()
                {
                    let idx = popup.selected.min(popup.items.len() - 1);
                    this.apply_completion(idx, window, cx);
                    return;
                }
                this.submit_composer(false, window, cx);
            }))
            .child(self.render_header(&state, tone, cx))
            .child(timeline_area)
            .children(diff_sheet)
            .children(pending_el)
            .child(composer_el)
            .into_any_element()
    }
}

pub(crate) fn status_light_to_dot(light: StatusLight) -> StatusKind {
    match light {
        StatusLight::Error => StatusKind::Error,
        StatusLight::Attention => StatusKind::Attention,
        StatusLight::AiWorking => StatusKind::AiWorking,
        StatusLight::AiIdle => StatusKind::AiIdle,
        StatusLight::Idle => StatusKind::Idle,
    }
}

fn skill_source_badge(kind: SkillSourceKind) -> &'static str {
    match kind {
        SkillSourceKind::App => t("agentSession", "skillSourceApp"),
        SkillSourceKind::Repo => t("agentSession", "skillSourceRepo"),
        SkillSourceKind::Project => t("agentSession", "skillSourceProject"),
        SkillSourceKind::Personal => t("agentSession", "skillSourcePersonal"),
        SkillSourceKind::System => t("agentSession", "skillSourceSystem"),
        SkillSourceKind::Other => t("agentSession", "skillSourceOther"),
    }
}

/// 轻量后台遍历项目相对路径（供 `@文件` 补全使用，跳过 `.git`/`node_modules`/`target`）。
fn scan_project_files(root: &Path, limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if out.len() >= limit {
            break;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            if out.len() >= limit {
                break;
            }
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if matches!(
                name_str.as_ref(),
                ".git" | "node_modules" | "target" | "dist" | "build" | ".next" | ".turbo"
            ) {
                continue;
            }
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(rel) = path.strip_prefix(root) {
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    out.sort();
    out
}

/// 判定本地路径是否为支持附加的图片扩展名。
fn is_image_extension(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    matches!(
        ext.as_deref(),
        Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "tif" | "tiff" | "ico")
    )
}

/// 把非 PNG/JPEG/GIF/WebP 格式（如 `.bmp`/`.tiff`/`.ico`）转码为临时 PNG，
/// 确保 Claude API（仅接受四种 MIME）与 Codex 均能可靠读取。
fn normalize_image_for_agent(path: &Path) -> PathBuf {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    if matches!(ext.as_deref(), Some("png" | "jpg" | "jpeg" | "gif" | "webp")) {
        return path.to_path_buf();
    }
    let Ok(img) = image::open(path) else {
        return path.to_path_buf();
    };
    let mut png_bytes = Vec::new();
    if img
        .write_to(
            &mut std::io::Cursor::new(&mut png_bytes),
            image::ImageFormat::Png,
        )
        .is_err()
    {
        return path.to_path_buf();
    }
    clipboard::save_clipboard_image(&png_bytes, "png").unwrap_or_else(|_| path.to_path_buf())
}

/// 识别剪贴板里的单行本地图片文件路径（兼容 Windows 资源管理器「复制文件地址」带双引号的形态）。
fn parse_clipboard_image_file_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\n') || trimmed.contains('\r') {
        return None;
    }
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| trimmed.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
        .unwrap_or(trimmed);
    let path = PathBuf::from(unquoted);
    if is_image_extension(&path) && path.is_file() {
        Some(path)
    } else {
        None
    }
}

/// 读取剪贴板图片。生产态走 `clipboard::read_clipboard_image`（Windows 优先 Win32 `CF_DIB`/`CF_BITMAP`）；
/// 测试态只读 GPUI 模拟剪贴板快照，避免被测试机当前真实的系统剪贴板截图污染。
#[cfg(not(test))]
fn read_composer_clipboard_image(item: Option<&gpui::ClipboardItem>) -> ClipboardImage {
    clipboard::read_clipboard_image(item)
}

#[cfg(test)]
fn read_composer_clipboard_image(item: Option<&gpui::ClipboardItem>) -> ClipboardImage {
    let Some(image) = item.and_then(|it| {
        it.entries().iter().find_map(|entry| match entry {
            gpui::ClipboardEntry::Image(img) => Some(img),
            _ => None,
        })
    }) else {
        return ClipboardImage::None;
    };
    let ext = match image.format {
        gpui::ImageFormat::Png => "png",
        gpui::ImageFormat::Jpeg => "jpg",
        gpui::ImageFormat::Webp => "webp",
        gpui::ImageFormat::Gif => "gif",
        gpui::ImageFormat::Svg => "svg",
        gpui::ImageFormat::Bmp => "bmp",
        gpui::ImageFormat::Tiff => "tiff",
        gpui::ImageFormat::Ico => "ico",
        gpui::ImageFormat::Pnm => "pnm",
    };
    match clipboard::save_clipboard_image(&image.bytes, ext) {
        Ok(path) => ClipboardImage::Saved(path),
        Err(_) => ClipboardImage::Unreadable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 解析剪贴板单行图片路径兼容引号并排除多行与不存在文件() {
        let dir = std::env::temp_dir().join(format!(
            "mini-term-agent-img-path-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let png = dir.join("shot.PNG");
        std::fs::write(&png, b"fake").unwrap();
        let txt = dir.join("note.txt");
        std::fs::write(&txt, b"hello").unwrap();

        let quoted = format!("\"{}\"", png.display());
        assert_eq!(parse_clipboard_image_file_path(&quoted), Some(png.clone()));
        assert_eq!(
            parse_clipboard_image_file_path(&png.to_string_lossy()),
            Some(png.clone())
        );
        assert_eq!(parse_clipboard_image_file_path(&txt.to_string_lossy()), None);
        assert_eq!(
            parse_clipboard_image_file_path(&format!("{}\n{}", png.display(), png.display())),
            None
        );
        assert_eq!(
            parse_clipboard_image_file_path("C:\\not-exists-xyz-999.png"),
            None
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bmp图片附加时自动转码为png以便模型读取() {
        let dir = std::env::temp_dir().join(format!(
            "mini-term-agent-bmp-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let bmp_path = dir.join("sample.bmp");
        let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([255, 0, 0, 255]));
        img.save_with_format(&bmp_path, image::ImageFormat::Bmp)
            .unwrap();

        let normalized = normalize_image_for_agent(&bmp_path);
        assert_eq!(
            normalized.extension().and_then(|s| s.to_str()),
            Some("png"),
            "BMP 应转为 PNG"
        );
        let bytes = std::fs::read(&normalized).unwrap();
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));

        let _ = std::fs::remove_file(&normalized);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 回归测试：Composer 聚焦在 `Textarea` 内派发 `input::Paste` 时，
    /// 捕获阶段拦截器能接住剪贴板图片（ExternalPaths / Image）并挂进附件列表，
    /// 同时阻止文本插入；普通文本粘贴则照常放行进 `Textarea`。
    #[gpui::test]
    fn composer_paste_action拦截图片附件且放行纯文本(cx: &mut gpui::TestAppContext) {
        use gpui::{ClipboardEntry, ClipboardItem, ExternalPaths};
        use mt_app_core::agent_session::AgentDriverKind;
        use mt_service::agent_session::CreateSessionRequest;

        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);

        let root_dir = std::env::temp_dir().join(format!(
            "mini-term-agent-paste-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&root_dir);
        let img_path = root_dir.join("clip-check.png");
        let px_img = image::RgbaImage::from_pixel(2, 2, image::Rgba([0, 128, 255, 255]));
        px_img
            .save_with_format(&img_path, image::ImageFormat::Png)
            .unwrap();

        let root_str = root_dir.to_string_lossy().into_owned();
        let config = mt_config::AppConfig {
            projects: vec![mt_config::ProjectConfig::new("p1", "paste-proj", &root_str)],
            last_active_project_id: Some("p1".into()),
            ..Default::default()
        };
        let store = cx.new(|cx| AppStore::git_test_store(config, cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));

        let mgr = store.read_with(cx, |s, _| s.agent_manager());
        let created = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::ClaudeStream,
            cwd: root_dir.clone(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });

        let (view, visual_cx) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
        });
        visual_cx.update(|window, cx| {
            view.update(cx, |v, cx| v.on_activated(window, cx));
            let _ = window.draw(cx);
        });
        visual_cx.run_until_parked();

        // 1. 剪贴板写入 ExternalPaths 图片文件并派发 Paste action → 挂为 LocalImage，输入框仍空
        visual_cx.update(|window, cx| {
            cx.write_to_clipboard(ClipboardItem {
                entries: vec![ClipboardEntry::ExternalPaths(ExternalPaths(
                    vec![img_path.clone()].into(),
                ))],
            });
            window.dispatch_action(Box::new(gpui_component::input::Paste), cx);
        });
        visual_cx.run_until_parked();

        let (atts, text_after_img) = view.read_with(&*visual_cx, |v, cx| {
            (v.attachments.clone(), v.composer_input.read(cx).value().to_string())
        });
        assert_eq!(atts.len(), 1, "应通过 Paste 捕获附加图片文件");
        assert!(matches!(
            &atts[0],
            MessageAttachment::LocalImage { name, .. } if name == "clip-check.png"
        ));
        assert!(text_after_img.is_empty(), "拦截图片粘贴后不应向输入框插入文字");

        // 2. 剪贴板写入普通文本并派发 Paste action → 放行给 Textarea 正常粘贴
        visual_cx.update(|window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string("hello world".into()));
            window.dispatch_action(Box::new(gpui_component::input::Paste), cx);
        });
        visual_cx.run_until_parked();

        let (atts_after_text, text_after_text) = view.read_with(&*visual_cx, |v, cx| {
            (v.attachments.clone(), v.composer_input.read(cx).value().to_string())
        });
        assert_eq!(atts_after_text.len(), 1, "普通文本不应误加附件");
        assert_eq!(text_after_text, "hello world", "普通文本粘贴应放行进输入框");

        let _ = std::fs::remove_dir_all(&root_dir);
    }

    #[gpui::test]
    fn agy_session_view_renders_and_switches_model_and_effort(cx: &mut gpui::TestAppContext) {
        use mt_app_core::agent_session::AgentDriverKind;
        use mt_service::agent_session::CreateSessionRequest;

        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);

        let root_dir = std::env::temp_dir().join(format!(
            "mini-term-agy-view-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&root_dir);

        let root_str = root_dir.to_string_lossy().into_owned();
        let config = mt_config::AppConfig {
            projects: vec![mt_config::ProjectConfig::new("p1", "agy-proj", &root_str)],
            last_active_project_id: Some("p1".into()),
            ..Default::default()
        };
        let store = cx.new(|cx| AppStore::git_test_store(config, cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));

        let mgr = store.read_with(cx, |s, _| s.agent_manager());
        let created = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::AgyAcp,
            cwd: root_dir.clone(),
            worktree_branch: None,
            model: Some("gemini-4-hydrogen".into()),
            effort: Some("high".into()),
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });

        let (view, visual_cx) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
        });
        visual_cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.select_model("gemini-4-hydrogen".into(), cx);
                v.select_effort("xhigh".into(), cx);
            });
            let _ = window.draw(cx);
        });
        visual_cx.run_until_parked();

        let snap = mgr.snapshot(&created.id).unwrap();
        assert_eq!(snap.driver, AgentDriverKind::AgyAcp);
        assert_eq!(snap.model.as_deref(), Some("gemini-4-hydrogen"));
        assert_eq!(snap.reasoning_effort.as_deref(), Some("xhigh"));
        assert_eq!(snap.display_effort_label().as_deref(), Some("XHigh"));

        let _ = std::fs::remove_dir_all(&root_dir);
    }

    #[gpui::test]
    fn composer_slash_and_dollar_menus_surface_and_insert_skills(cx: &mut gpui::TestAppContext) {
        use mt_app_core::agent_session::AgentDriverKind;
        use mt_service::agent_session::CreateSessionRequest;

        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);

        let root_dir = std::env::temp_dir().join(format!(
            "mini-term-slash-skill-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(root_dir.join(".agents/skills/demo-release"));
        let _ = std::fs::create_dir_all(root_dir.join(".agents/skills/hidden-only"));
        std::fs::write(
            root_dir.join(".agents/skills/demo-release/SKILL.md"),
            "---\nname: demo-release\ndescription: Release workflow\n---\n",
        )
        .unwrap();
        std::fs::write(
            root_dir.join(".agents/skills/hidden-only/SKILL.md"),
            "---\nname: hidden-only\ndescription: Internal only\nuser-invocable: false\n---\n",
        )
        .unwrap();

        let root_str = root_dir.to_string_lossy().into_owned();
        let config = mt_config::AppConfig {
            projects: vec![mt_config::ProjectConfig::new("p1", "skill-proj", &root_str)],
            last_active_project_id: Some("p1".into()),
            ..Default::default()
        };
        let store = cx.new(|cx| AppStore::git_test_store(config, cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));

        let mgr = store.read_with(cx, |s, _| s.agent_manager());
        let created = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::AgyAcp,
            cwd: root_dir.clone(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });

        // 等待后台冷态扫描完成
        for _ in 0..40 {
            if mgr
                .snapshot(&created.id)
                .is_some_and(|s| s.available_skills.iter().any(|k| k.name == "demo-release"))
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }

        let (view, visual_cx) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
        });

        // 1. `/skill:rel` 命中 demo-release，过滤掉 user-invocable: false 的 hidden-only，带 `/skill:` 前缀
        visual_cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.composer_input.update(cx, |input, cx| {
                    input.set_value("/skill:rel", window, cx);
                    input.set_selected_range(10..10, cx);
                });
                v.refresh_completion(window, cx);
            });
            let _ = window.draw(cx);
        });
        let popup = view.read_with(&*visual_cx, |v, _| v.completion.clone()).unwrap();
        assert_eq!(popup.kind, CompletionKind::Command);
        assert!(popup.items.iter().any(|it| {
            it.muted_prefix.as_deref() == Some("/skill:") && it.label == "demo-release"
        }));
        assert!(!popup.items.iter().any(|it| it.label == "hidden-only"));

        // 2. 选中后替换为 `$demo-release `
        let target_idx = popup
            .items
            .iter()
            .position(|it| it.label == "demo-release")
            .unwrap();
        visual_cx.update(|window, cx| {
            view.update(cx, |v, cx| v.apply_completion(target_idx, window, cx));
        });
        let val = view.read_with(&*visual_cx, |v, cx| v.composer_input.read(cx).value().to_string());
        assert_eq!(val, "$demo-release ");

        // 3. 句中 `/` 同样能带出 skill 并精准替换中间区间；路径与金额不误弹
        visual_cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                let s = "先检查代码 /rel";
                v.composer_input.update(cx, |input, cx| {
                    input.set_value(s, window, cx);
                    input.set_selected_range(s.len()..s.len(), cx);
                });
                v.refresh_completion(window, cx);
            });
        });
        let mid_popup = view.read_with(&*visual_cx, |v, _| v.completion.clone()).unwrap();
        let mid_idx = mid_popup
            .items
            .iter()
            .position(|it| it.label == "demo-release")
            .unwrap();
        visual_cx.update(|window, cx| {
            view.update(cx, |v, cx| v.apply_completion(mid_idx, window, cx));
        });
        let mid_val = view.read_with(&*visual_cx, |v, cx| v.composer_input.read(cx).value().to_string());
        assert_eq!(mid_val, "先检查代码 $demo-release ");

        visual_cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.composer_input.update(cx, |input, cx| {
                    input.set_value("/src/main.rs", window, cx);
                    input.set_selected_range(4..4, cx);
                });
                v.refresh_completion(window, cx);
            });
        });
        assert!(view.read_with(&*visual_cx, |v, _| v.completion.is_none()));

        visual_cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.composer_input.update(cx, |input, cx| {
                    input.set_value("cost $9.99", window, cx);
                    input.set_selected_range(10..10, cx);
                });
                v.refresh_completion(window, cx);
            });
        });
        assert!(view.read_with(&*visual_cx, |v, _| v.completion.is_none()));

        let _ = std::fs::remove_dir_all(&root_dir);
    }

    #[gpui::test]
    fn 审批卡与提问卡渲染不触发重复_hover_panic(cx: &mut gpui::TestAppContext) {
        use mt_app_core::agent_session::{
            AgentDriverKind, ApprovalDetail, ApprovalSuggestion, InteractiveQuestion,
            InteractiveQuestionOption, PendingInteraction, PermissionMode,
        };
        use mt_service::agent_session::CreateSessionRequest;

        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);

        let config = mt_config::AppConfig::default();
        let store = cx.new(|cx| AppStore::git_test_store(config, cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));

        let mgr = store.read_with(cx, |s, _| s.agent_manager());
        let created = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::AgyAcp,
            cwd: std::env::temp_dir(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });

        let (view, visual_cx) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
        });

        let approval = vec![PendingInteraction::ToolApproval {
            request_id: "req-1".into(),
            tool_use_id: Some("tu-1".into()),
            tool_name: "run_command".into(),
            title: "echo ok".into(),
            detail: ApprovalDetail::Command {
                command: "echo ok".into(),
                cwd: Some("/tmp".into()),
                reason: Some("test".into()),
            },
            suggestions: vec![ApprovalSuggestion {
                label: "本会话允许".into(),
                payload_json: "{}".into(),
            }],
        }];
        let question = vec![PendingInteraction::UserQuestion {
            request_id: "q-1".into(),
            tool_use_id: None,
            questions: vec![InteractiveQuestion {
                key: "Create?".into(),
                header: "Confirm".into(),
                question: "Create?".into(),
                multi_select: false,
                options: vec![InteractiveQuestionOption {
                    label: "Yes".into(),
                    description: "Proceed".into(),
                }],
            }],
        }];

        visual_cx.update(|_window, cx| {
            view.update(cx, |v, cx| {
                let tone = icons::SurfaceTone::resolve(false);
                assert!(
                    interaction::render_pending_interaction(&approval, &v.question_drafts, tone, cx)
                        .is_some()
                );
                assert!(
                    interaction::render_pending_interaction(&question, &v.question_drafts, tone, cx)
                        .is_some()
                );
            });
        });
    }
}
