//! 非终端 GUI Agent Session 视图模块（方案 A：`WorkbenchArea` 页签挂载）。
//!
//! 组件树：
//! ```text
//! AgentSessionView
//!  ├─ Header (36px: Agent 标识 / 标题 / Worktree 分支 / 用量 / 在终端打开)
//!  ├─ Timeline (gpui::list(ListAlignment::Bottom) + 增量冻结 Markdown 块 + 工具/思考/Plan 卡片)
//!  ├─ TurnDiffPreview (可选展开条：展示本轮统一 diff + 一键回滚)
//!  ├─ PendingInteraction (粘性审批 / AskUserQuestion 卡片)
//!  └─ Composer (排队条 / @·/ 补全浮层 / 附件 chip / Textarea / 模型·模式·发送·停止)
//! ```

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement, IntoElement,
    KeyDownEvent, ListAlignment, ListState, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Task, Window, actions, div, list,
    prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputEvent, TextareaState};
use gpui_component::scroll::Scrollbar;
use mt_app_core::agent_session::{
    AgentRunStatus, AgentSessionId, AgentThreadState, ComposerSubmission, InteractionReply,
    MessageAttachment, PermissionMode,
};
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
pub use new_dialog::open_new_session_dialog;

use icons::{
    CONTENT_MAX_W, ICON_BRANCH, ICON_CLOSE, ICON_TERMINAL, SurfaceTone, icon,
};
use timeline::{TimelineRow, project_rows, render_row, session_markdown_style};

actions!(agent_session, [AgentComposerSend]);

/// 流式 delta 期间的渲染节流窗口（约 30Hz，避免每个 token 都触发整页重排）。
const STREAM_FLUSH_INTERVAL: Duration = Duration::from_millis(33);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CompletionKind {
    File,
    Command,
}

#[derive(Clone, Debug)]
pub(super) struct CompletionItem {
    pub label: String,
    pub value: String,
    pub description: String,
}

#[derive(Clone, Debug)]
pub(super) struct CompletionPopup {
    pub kind: CompletionKind,
    pub trigger_start_byte: usize,
    pub items: Vec<CompletionItem>,
    pub selected: usize,
}

/// 单个 GUI Agent Session 页签视图实体。
pub struct AgentSessionView {
    id: AgentSessionId,
    store: Entity<AppStore>,
    focus_handle: FocusHandle,
    composer_input: Entity<TextareaState>,
    attachments: Vec<MessageAttachment>,
    list_state: ListState,
    cached_rows: Rc<Vec<TimelineRow>>,
    expanded_items: HashSet<String>,
    question_drafts: HashMap<String, HashMap<String, String>>,
    completion: Option<CompletionPopup>,
    project_files: Option<Vec<String>>,
    files_loading: bool,
    turn_diff_preview: Option<(u64, String)>,
    code_copy: Entity<CodeCopyFeedback>,
    throttle_task: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl AgentSessionView {
    pub fn new(
        id: AgentSessionId,
        store: Entity<AppStore>,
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

        let initial_rows = store
            .read(cx)
            .agent_manager()
            .snapshot(&id)
            .map(|st| project_rows(&st))
            .unwrap_or_default();
        let row_count = initial_rows.len();
        let list_state = ListState::new(row_count, ListAlignment::Bottom, px(400.0)).measure_all();

        let mut subs = Vec::new();
        subs.push(cx.subscribe(&store, |this, _, event: &StoreEvent, cx| {
            match event {
                StoreEvent::AgentSessionsChanged => {
                    this.refresh_rows_now(cx);
                }
                StoreEvent::AgentSessionContentChanged => {
                    this.schedule_throttled_refresh(cx);
                }
                StoreEvent::Config(_) => {
                    cx.notify();
                }
                _ => {}
            }
        }));
        subs.push(
            cx.subscribe_in(&composer_input, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.refresh_completion(window, cx);
                    cx.notify();
                }
            }),
        );

        Self {
            id,
            store,
            focus_handle,
            composer_input,
            attachments: Vec::new(),
            list_state,
            cached_rows: Rc::new(initial_rows),
            expanded_items: HashSet::new(),
            question_drafts: HashMap::new(),
            completion: None,
            project_files: None,
            files_loading: false,
            turn_diff_preview: None,
            code_copy,
            throttle_task: None,
            _subs: subs,
        }
    }

    /// 切到本页签时交焦点给 Composer 并通知 `AppStore` 清除未看绿点。
    pub fn on_activated(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_rows_now(cx);
        self.composer_input
            .read(cx)
            .focus_handle(cx)
            .focus(window, cx);
        let sid = self.id.clone();
        self.store.update(cx, |store, cx| {
            store.set_active_agent_tab(Some(sid), cx);
        });
    }

    pub fn contains_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus_handle.contains_focused(window, cx)
            || self
                .composer_input
                .read(cx)
                .focus_handle(cx)
                .contains_focused(window, cx)
    }

    fn snapshot(&self, cx: &App) -> Option<AgentThreadState> {
        self.store.read(cx).agent_manager().snapshot(&self.id)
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

    pub(super) fn try_paste_clipboard_image(&mut self, cx: &mut Context<Self>) -> bool {
        let item = cx.read_from_clipboard();
        match clipboard::read_clipboard_image(item.as_ref()) {
            ClipboardImage::Saved(path) => {
                let name = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("image.png")
                    .to_string();
                self.attachments.push(MessageAttachment::LocalImage {
                    path: path.to_string_lossy().into_owned(),
                    name,
                });
                cx.notify();
                true
            }
            _ => false,
        }
    }

    pub(super) fn attach_external_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        let cwd = self.snapshot(cx).map(|s| s.cwd).unwrap_or_default();
        for p in paths {
            let ext = p
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase());
            let name = p
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            if matches!(
                ext.as_deref(),
                Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp")
            ) {
                self.attachments.push(MessageAttachment::LocalImage {
                    path: p.to_string_lossy().into_owned(),
                    name,
                });
            } else {
                let display = p
                    .strip_prefix(&cwd)
                    .map(|r| r.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_else(|_| p.to_string_lossy().into_owned());
                self.attachments.push(MessageAttachment::FileMention {
                    path: p.to_string_lossy().into_owned(),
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
        // 补全浮层打开时，支持 ↑ / ↓ / Tab / Enter / Esc 快速选择
        if let Some(popup) = self.completion.as_mut() {
            if !popup.items.is_empty() {
                match ks.key.as_str() {
                    "up" => {
                        popup.selected = popup.selected.saturating_sub(1);
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    "down" => {
                        if popup.selected + 1 < popup.items.len() {
                            popup.selected += 1;
                        }
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    "escape" => {
                        self.completion = None;
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    "tab" => {
                        let kind = popup.kind;
                        let val = popup.items[popup.selected].value.clone();
                        cx.stop_propagation();
                        self.apply_completion(kind, &val, window, cx);
                        return;
                    }
                    _ => {}
                }
            }
        }

        // Ctrl/Cmd+V 优先尝试捕获剪贴板图片（Windows CF_DIB 截图同样支持）
        let is_paste = ks.key.eq_ignore_ascii_case("v")
            && ((cfg!(target_os = "macos") && ks.modifiers.platform)
                || (!cfg!(target_os = "macos") && ks.modifiers.control))
            && !ks.modifiers.alt
            && !ks.modifiers.shift;
        if is_paste && clipboard::clipboard_has_image(cx.read_from_clipboard().as_ref()) {
            if self.try_paste_clipboard_image(cx) {
                cx.stop_propagation();
            }
        }
    }

    fn refresh_completion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let value = self.composer_input.read(cx).value().to_string();
        // 只检查末尾正在输入的 token（以空白或行首起头的 `@xxx` 或 `/xxx`）
        let token_start = value
            .rfind(|c: char| c.is_whitespace())
            .map(|i| i + 1)
            .unwrap_or(0);
        let token = &value[token_start..];

        if let Some(query) = token.strip_prefix('@') {
            self.ensure_project_files_loaded(window, cx);
            let q = query.to_ascii_lowercase();
            let items: Vec<CompletionItem> = self
                .project_files
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .filter(|p| q.is_empty() || p.to_ascii_lowercase().contains(&q))
                .take(12)
                .map(|p| CompletionItem {
                    label: format!("@{p}"),
                    value: p.clone(),
                    description: String::new(),
                })
                .collect();
            self.completion = Some(CompletionPopup {
                kind: CompletionKind::File,
                trigger_start_byte: token_start,
                items,
                selected: 0,
            });
            return;
        }

        if token_start == 0 {
            if let Some(query) = token.strip_prefix('/') {
                let q = query.to_ascii_lowercase();
                let cmds = self
                    .snapshot(cx)
                    .map(|s| s.available_commands)
                    .unwrap_or_default();
                let items: Vec<CompletionItem> = cmds
                    .into_iter()
                    .filter(|c| q.is_empty() || c.name.to_ascii_lowercase().contains(&q))
                    .take(12)
                    .map(|c| CompletionItem {
                        label: format!("/{}", c.name),
                        value: format!("/{} ", c.name),
                        description: c.description,
                    })
                    .collect();
                self.completion = Some(CompletionPopup {
                    kind: CompletionKind::Command,
                    trigger_start_byte: 0,
                    items,
                    selected: 0,
                });
                return;
            }
        }

        self.completion = None;
    }

    pub(super) fn apply_completion(
        &mut self,
        kind: CompletionKind,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let start = self
            .completion
            .as_ref()
            .map(|p| p.trigger_start_byte)
            .unwrap_or(0);
        let cur = self.composer_input.read(cx).value().to_string();
        let prefix = cur.get(..start).unwrap_or("");

        match kind {
            CompletionKind::File => {
                let cwd = self.snapshot(cx).map(|s| s.cwd).unwrap_or_default();
                let abs = cwd.join(value);
                if !self.attachments.iter().any(|a| {
                    matches!(a, MessageAttachment::FileMention { display, .. } if display == value)
                }) {
                    self.attachments.push(MessageAttachment::FileMention {
                        path: abs.to_string_lossy().into_owned(),
                        display: value.to_string(),
                    });
                }
                let next_text = format!("{prefix}@{value} ");
                self.composer_input.update(cx, |input, cx| {
                    input.set_value(next_text, window, cx);
                });
            }
            CompletionKind::Command => {
                let next_text = format!("{prefix}{value}");
                self.composer_input.update(cx, |input, cx| {
                    input.set_value(next_text, window, cx);
                });
            }
        }
        self.completion = None;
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

    pub(super) fn trigger_relogin(&mut self, cx: &mut Context<Self>) {
        let mgr = self.store.read(cx).agent_manager();
        mgr.trigger_codex_login(&self.id);
    }

    fn open_cwd_in_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(st) = self.snapshot(cx) else {
            return;
        };
        let cwd_str = st.cwd.to_string_lossy().into_owned();
        let pid = st.project_id.clone();
        self.store.update(cx, |store, cx| {
            let anchor = store.active_pane_id(&pid);
            let _ = store.new_terminal_with_cwd(&pid, None, anchor, Some(cwd_str), window, cx);
        });
        crate::workbench_area::activate_terminal_page(window, cx);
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
            .child(BrandIcon::new(vendor).size(px(14.0)))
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
                        .child(BrandIcon::new(vendor).size(px(22.0))),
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
            .on_action(cx.listener(|this, _: &AgentComposerSend, window, cx| {
                // 若补全浮层打开则优先确认补全，否则发送消息
                if let Some(popup) = this.completion.as_ref()
                    && let Some(item) = popup.items.get(popup.selected)
                {
                    let kind = popup.kind;
                    let val = item.value.clone();
                    this.apply_completion(kind, &val, window, cx);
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
