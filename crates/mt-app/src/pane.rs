//! 终端 pane 的 GPUI 视图外壳：渲染、键盘/IME、查找条、回看浮钮、退出条、右键菜单。
//!
//! 全部非 GPUI 后端运行时（PTY / 内置 SSH / 接管层 / 输出闸 / VT 状态机 / AI 旁路 /
//! 应答与定时驱动）已下沉至 [`mt_service::terminal_session::TerminalSession`]：
//!
//! - 本视图仅持有 `Arc<TerminalSession>` 并订阅重绘信号（`subscribe_redraw`），由
//!   `AppStore::attach_terminal_view` 在会话建好时用 [`TerminalPane::attach`] 建出；
//! - 视图销毁**不终止**底层 `TerminalSession`（仅清理查找条与覆盖物登记）。会话只在两处收场：
//!   显式关闭终端 / 删项目 / 重启换 PTY 时由 `AppStore::dispose_terminal` 调 `session.shutdown()`，
//!   应用退出时由 `AppStore::shutdown_all_sessions` 统一回收。mt-app 是「关窗 = 关应用」，
//!   不做关窗驻留（见 `main.rs` 的 `on_window_closed` 段）。

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use gpui::{
    AnyElement, App, AppContext, Bounds, ClipboardItem, Context, Div, Entity, EventEmitter,
    FocusHandle, Focusable, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, ParentElement, Pixels, Point, Render, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Subscription, Task, Window, div, prelude::FluentBuilder,
    px,
};
use gpui_component::ActiveTheme as _;
use mt_app_core::ssh_takeover::Admission;
use mt_config::{ShellConfig, SshConnection};
use mt_service::terminal_session::{PTY_RESIZE_SETTLE, RedrawKind, TerminalSession};
pub use mt_service::terminal_session::{PreparedLaunch, ResumeCwd, SessionStart as PaneStart};
use mt_terminal::alacritty_terminal::grid::{Dimensions, Scroll};
use mt_terminal::alacritty_terminal::term::TermMode;
use mt_terminal::{TermSize, TerminalEmulator};
use mt_ui::icons::ShellKind;
use mt_ui::terminal::{FileLinkKind, MouseMods, TerminalLink, prefers_local_handling};
use mt_ui::tooltip::TooltipExt as _;
use mt_ui::{
    CopiedTip, DwellConfig, FlashLine, PasteAction, SearchBarEvent, TerminalSearch,
    TerminalSearchBar, TerminalStyle, TerminalTheme, TerminalView,
};

use crate::clipboard::{self, ClipboardImage, PasteTarget, RemotePaste};
use crate::i18n::{t, tr};
use crate::menu::{self, MenuItem};
use crate::notify::ToastKind;
use crate::overlay;
use crate::popover_reveal::{Chrome, RevealState, ShadowMode, reveal_frame};
use crate::redraw;
use crate::ssh_activity::SshActivityView;
use crate::ssh_files::{DragFilesDivider, FilesDock};
use crate::store::{AppStore, TerminalZoom};
use crate::toast;
use mt_ui::wave::WaveExt as _;

gpui::actions!(
    mini_term,
    [
        /// 终端字号放大一档(Ctrl+=)。绑在 `Terminal` context 上(见 `hotkeys.rs`),
        /// 只在终端有焦点时命中;落点见 [`zoom_terminal_font`]。
        TerminalZoomIn,
        /// 终端字号缩小一档(Ctrl+-)。
        TerminalZoomOut,
        /// 终端字号恢复默认(Ctrl+0)。
        TerminalZoomReset,
    ]
);

/// 视图层发给 store 的纯 GUI 事件（全部后端会话事件已直接走 `TerminalSession` 的 `SessionEvent`）。
pub enum PaneEvent {
    /// 键盘焦点进了这个终端视图。
    Focused,
}

impl EventEmitter<PaneEvent> for TerminalPane {}

/// 标记跳转后整行闪烁的底色与时长。
const FLASH_COLOR: u32 = 0xf5_c5_18_54;
const FLASH_DURATION: Duration = Duration::from_millis(300);

/// 退出 / 起不来之后多久之内的 Enter 不算「重新启动」。
const RESTART_ENTER_GRACE: Duration = Duration::from_millis(500);

/// 终端网格四周的内衬。
const TERMINAL_PAD: f32 = 8.0;

/// 「回到底部」浮钮离终端本体右缘 / 下缘的距离。
const SCROLL_BUTTON_RIGHT: f32 = 24.0;
const SCROLL_BUTTON_BOTTOM: f32 = 16.0;

thread_local! {
    /// 退出条「关闭」上一次被点的时刻，连点闸用。
    static LAST_EXIT_BAR_CLOSE: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// 这次写入是不是「Enter 重新启动」：PTY 已死、过了 [`RESTART_ENTER_GRACE`]、写的正好是一个回车。
fn enter_restarts(bytes: &[u8], dead_since: Option<Instant>, now: Instant) -> bool {
    bytes == b"\r"
        && dead_since.is_some_and(|at| now.saturating_duration_since(at) >= RESTART_ENTER_GRACE)
}

/// 退出码的显示形态。Windows 的 NTSTATUS 崩溃码附带十六进制。
fn format_exit_code(code: u32) -> String {
    if code > 0xFFFF {
        format!("{code} (0x{code:08X})")
    } else {
        code.to_string()
    }
}

/// 退出条上的提示：退出码 0 / 取不到是「shell 已退出」，非 0 带上退出码。
fn exit_message(code: Option<u32>) -> String {
    match code {
        Some(code) if code != 0 => {
            tr!(
                "paneGroup",
                "shellExitedCode",
                code = format_exit_code(code)
            )
        }
        _ => t("paneGroup", "shellExited").to_string(),
    }
}

/// 终端字号缩放（Ctrl+= / Ctrl+- / Ctrl+0 与 Ctrl+滚轮的共同落点）。
fn zoom_terminal_font(zoom: TerminalZoom, cx: &mut App) {
    AppStore::global(cx).update(cx, |store, cx| store.zoom_terminal_font(zoom, cx));
}

/// 单个终端的 GPUI 视图外壳。
pub struct TerminalPane {
    session: Arc<TerminalSession>,
    focus: FocusHandle,
    view: Entity<TerminalView>,
    style: TerminalStyle,
    theme: TerminalTheme,
    restart_requested: bool,
    scrolled_back: bool,
    unseen_output: bool,
    copied_tip: Option<Point<Pixels>>,
    _tip_timer: Option<Task<()>>,
    search: Rc<RefCell<TerminalSearch>>,
    search_bar: Option<Entity<TerminalSearchBar>>,
    search_exit: Option<Entity<TerminalSearchBar>>,
    search_reveal: RevealState,
    _search_sub: Option<Subscription>,
    _view_sub: Subscription,
    _focus_in_sub: Option<Subscription>,
    _flash_timer: Option<Task<()>>,
    pending_pty_size: Option<(u16, u16)>,
    _pty_resize_timer: Option<Task<()>>,
    dirty_while_hidden: bool,
    _redraw_pump: Task<()>,
    ssh_activity: Entity<SshActivityView>,
    /// 右侧的 SSH 文件面板。
    files: FilesDock,
}

impl TerminalPane {
    /// 将一个活着的 [`TerminalSession`] 挂载成 GPUI 视图。
    ///
    /// 可在窗口重建时重复调用：不会重启 PTY，不会丢失终端内容与 AI 会话。
    pub fn attach(
        session: Arc<TerminalSession>,
        style: TerminalStyle,
        theme: TerminalTheme,
        dwell: DwellConfig,
        cx: &mut Context<Self>,
    ) -> Self {
        let pty_id = session.pty_id();
        let emulator = session.emulator();
        // 同步主题 RGB 调色板给无头会话，用于 OSC 4/10/11/12 应答
        session.set_palette(theme.to_palette());

        let mut redraw_rx = session.subscribe_redraw();
        let redraw_pump = cx.spawn(async move |this, cx| {
            while let Some(first) = redraw_rx.next().await {
                let mut immediate = first == RedrawKind::Immediate;
                let mut has_output = first == RedrawKind::Output;
                while let Ok(more) = redraw_rx.try_recv() {
                    match more {
                        RedrawKind::Immediate => immediate = true,
                        RedrawKind::Output => has_output = true,
                        RedrawKind::SyncReleased => {}
                    }
                }
                if immediate {
                    let ok = this.update(cx, |pane: &mut TerminalPane, cx| {
                        if has_output {
                            pane.note_output();
                        }
                        pane.notify_view(cx);
                        cx.notify();
                    });
                    if ok.is_err() {
                        return;
                    }
                } else {
                    if has_output {
                        let ok = this.update(cx, |pane: &mut TerminalPane, _| pane.note_output());
                        if ok.is_err() {
                            return;
                        }
                    }
                    cx.update(|cx| request_redraw_if_visible(this.clone(), pty_id, cx));
                }
            }
        });

        let focus = cx.focus_handle();
        let search = Rc::new(RefCell::new(TerminalSearch::new()));
        search.borrow_mut().set_enabled(false);

        let view = {
            let this = cx.weak_entity();
            let this_for_input = this.clone();
            let this_for_tip = this.clone();
            let tip_duration = dwell.tip_duration;
            cx.new(|vcx| {
                TerminalView::new(
                    ("terminal", pty_id),
                    emulator.clone(),
                    focus.clone(),
                    style.clone(),
                    theme.clone(),
                    vcx,
                )
                .search(search.clone())
                .on_grid_resize(move |size: TermSize, _window, cx| {
                    let _ = this.update(cx, |pane: &mut TerminalPane, cx| {
                        pane.schedule_pty_resize(size.screen_lines as u16, size.columns as u16, cx);
                    });
                })
                .on_input(move |bytes, window, cx| {
                    let bytes = bytes.to_vec();
                    let _ = this_for_input.update(cx, |pane: &mut TerminalPane, cx| {
                        let dead = pane.session.dead_state();
                        if !pane.session.is_remote()
                            && enter_restarts(&bytes, dead.dead_since, Instant::now())
                        {
                            pane.request_restart(window, cx);
                            return;
                        }
                        pane.session.write(&bytes);
                    });
                })
                .on_zoom(|step, _window, cx| {
                    let zoom = if step > 0 {
                        TerminalZoom::In
                    } else {
                        TerminalZoom::Out
                    };
                    zoom_terminal_font(zoom, cx);
                })
                .on_paste(move |_window, cx| resolve_paste(pty_id, cx))
                .smart_copy_paste(|cx: &gpui::App| {
                    AppStore::global(cx).read(cx).config().smart_copy_paste
                })
                .file_links(
                    move |cand, cx| crate::terminal_links::resolve(pty_id, cand, cx),
                    crate::terminal_links::open,
                    crate::terminal_links::open_url,
                )
                .link_hover_hint(|kind| SharedString::from(link_hover_hint_label(kind)))
                .selection_dwell(dwell)
                .on_selection_copied(move |_text, origin, _window, cx| {
                    let _ = this_for_tip.update(cx, |pane: &mut TerminalPane, cx| {
                        pane.copied_tip = Some(origin);
                        cx.notify();
                        pane._tip_timer = Some(cx.spawn(async move |pane, cx| {
                            cx.background_executor().timer(tip_duration).await;
                            let _ = pane.update(cx, |pane: &mut TerminalPane, cx| {
                                pane.copied_tip = None;
                                cx.notify();
                            });
                        }));
                    });
                })
            })
        };

        let view_sub = cx.observe(&view, |this: &mut Self, _, cx| {
            let scrolled = this.session.emulator().scrolled_lines() > 0;
            if scrolled != this.scrolled_back {
                cx.notify();
            }
        });

        let ssh_activity = {
            let focus = focus.clone();
            let mono_font = style.font_family.clone();
            cx.new(|_| SshActivityView::new(pty_id.to_string(), Some(focus), mono_font))
        };

        Self {
            session,
            focus,
            view,
            style,
            theme,
            restart_requested: false,
            scrolled_back: false,
            unseen_output: false,
            copied_tip: None,
            _tip_timer: None,
            search,
            search_bar: None,
            search_exit: None,
            search_reveal: RevealState::new(),
            _search_sub: None,
            _view_sub: view_sub,
            _focus_in_sub: None,
            _flash_timer: None,
            pending_pty_size: None,
            _pty_resize_timer: None,
            dirty_while_hidden: false,
            _redraw_pump: redraw_pump,
            ssh_activity,
            files: FilesDock::default(),
        }
    }

    pub fn ssh_activity(&self) -> &Entity<SshActivityView> {
        &self.ssh_activity
    }

    pub fn clear_ssh_activity(&mut self, cx: &mut Context<Self>) {
        self.ssh_activity.update(cx, |view, cx| view.clear(cx));
    }

    /// 拖拽感知的 120ms PTY resize 尾沿去抖。
    fn schedule_pty_resize(&mut self, rows: u16, cols: u16, cx: &mut Context<Self>) {
        if self.session.record_starting_resize(rows, cols) {
            self.pending_pty_size = None;
            self._pty_resize_timer = None;
            return;
        }
        self.pending_pty_size = Some((rows, cols));
        self._pty_resize_timer = Some(cx.spawn(async move |pane, cx| {
            loop {
                cx.background_executor().timer(PTY_RESIZE_SETTLE).await;
                let settled = pane.update(cx, |pane: &mut TerminalPane, cx| {
                    if cx.has_active_drag() {
                        return false;
                    }
                    if pane.pending_pty_size.take().is_some() {
                        // 按终端此刻的尺寸下:等的这一会儿里 SSH 会话可能收场了,grid 已经
                        // 回到没有文件面板时的宽度(见 `TerminalSession::set_undocked_size`)
                        let size = pane.session.emulator().term_size();
                        pane.session
                            .apply_pty_resize(size.screen_lines as u16, size.columns as u16);
                    }
                    true
                });
                if settled.unwrap_or(true) {
                    return;
                }
            }
        }));
    }

    fn notify_view(&self, cx: &mut App) {
        cx.notify(self.view.entity_id());
    }

    fn note_output(&mut self) {
        if self.scrolled_back {
            self.unseen_output = true;
        }
    }

    fn clear_buffer(&mut self, cx: &mut Context<Self>) {
        let pty_id = self.session.pty_id();
        let (ai_alive, shell) = {
            let store = AppStore::global(cx).read(cx);
            let pane = store
                .pane_of_pty(pty_id)
                .and_then(|(pid, pane_id)| store.project_state(&pid)?.pane(&pane_id).cloned());
            let ai_alive = pane
                .as_ref()
                .is_some_and(|p| crate::pane_actions::is_ai_alive(p.status));
            let shell = pane.map_or(ShellKind::Unknown, |p| {
                shell_kind_of(&store.config().available_shells, &p.shell_name)
            });
            (ai_alive, shell)
        };
        self.session
            .clear_buffer(ai_alive, shell_supports_ctrl_l(shell));
        self.unseen_output = false;
        self.notify_view(cx);
        cx.notify();
    }

    fn sync_scrollback_state(&mut self) -> (bool, bool) {
        self.scrolled_back = self.session.emulator().scrolled_lines() > 0;
        if !self.scrolled_back {
            self.unseen_output = false;
        }
        (self.scrolled_back, self.unseen_output)
    }

    pub(crate) fn notify_redraw(&mut self, cx: &mut Context<Self>) {
        self.dirty_while_hidden = false;
        self.notify_view(cx);
        let scrolled = self.session.emulator().scrolled_lines() > 0;
        if scrolled != self.scrolled_back || (scrolled && self.unseen_output) {
            cx.notify();
        }
    }

    pub(crate) fn mark_dirty_while_hidden(&mut self) {
        self.dirty_while_hidden = true;
    }

    pub(crate) fn is_dirty_while_hidden(&self) -> bool {
        self.dirty_while_hidden
    }

    pub(crate) fn flush_hidden_redraw(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.dirty_while_hidden) {
            self.notify_view(cx);
            cx.notify();
        }
    }

    fn scroll_to_bottom(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.session.emulator().scroll(Scroll::Bottom);
        self.unseen_output = false;
        window.focus(&self.focus, cx);
        self.notify_view(cx);
        cx.notify();
    }

    fn request_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.restart_requested || self.session.dead_state().dead_since.is_none() {
            return;
        }
        self.restart_requested = true;
        let pty_id = self.session.pty_id();
        window.defer(cx, move |window, cx| {
            let store = AppStore::global(cx);
            let Some((project_id, pane_id)) = store.read(cx).pane_of_pty(pty_id) else {
                return;
            };
            store.update(cx, |store, cx| {
                if store
                    .reset_pane_for_reconnect(&project_id, &pane_id, cx)
                    .is_some()
                {
                    store.focus_pane(&project_id, &pane_id, window, cx);
                }
            });
        });
    }

    fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = Instant::now();
        let last = LAST_EXIT_BAR_CLOSE.with(|at| at.replace(Some(now)));
        let store = AppStore::global(cx);
        if crate::pane_actions::swallows_close_click(store.read(cx).config(), true, last, now) {
            return;
        }
        let Some((project_id, pane_id)) = store.read(cx).pane_of_pty(self.session.pty_id()) else {
            return;
        };
        crate::pane_actions::close_pane(store, project_id, pane_id, window, cx);
    }

    pub fn emulator(&self) -> Arc<TerminalEmulator> {
        self.session.emulator()
    }

    pub fn theme(&self) -> &TerminalTheme {
        &self.theme
    }

    pub fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(bar) = self.search_bar.clone() {
            bar.update(cx, |bar, cx| bar.open(window, cx));
            return;
        }
        let pty_id = self.session.pty_id();
        if !overlay::push(overlay::terminal_search(pty_id)) {
            return;
        }
        let bar = match self.search_exit.take() {
            Some(bar) => bar,
            None => {
                let search = self.search.clone();
                let emulator = self.session.emulator();
                let this = cx.weak_entity();
                cx.new(|cx| {
                    let labels = crate::i18n::terminal_search_labels;
                    TerminalSearchBar::new(search, emulator, labels, window, cx)
                        .framed(false)
                        .on_close(move |window, cx| {
                            let _ = this.update(cx, |pane: &mut TerminalPane, cx| {
                                pane.dismiss_search(window, cx);
                            });
                        })
                })
            }
        };
        bar.update(cx, |bar, cx| bar.open(window, cx));
        self._search_sub = Some(cx.subscribe(
            &bar,
            |this: &mut Self, _, _event: &SearchBarEvent, cx| {
                this.view.update(cx, |_, cx| cx.notify());
                let scrolled = this.session.emulator().scrolled_lines() > 0;
                if scrolled != this.scrolled_back {
                    cx.notify();
                }
            },
        ));
        self.search_bar = Some(bar);
        self.search_reveal.show(cx);
        self.notify_view(cx);
        cx.notify();
    }

    pub fn note_search_anchor(&mut self, bounds: Bounds<Pixels>) -> bool {
        self.search_reveal.note_anchor(bounds)
    }

    fn dismiss_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bar) = self.search_bar.take() else {
            return;
        };
        overlay::pop(overlay::terminal_search(self.session.pty_id()));
        self.search_exit = Some(bar);
        self.search_reveal.hide(cx);
        window.focus(&self.focus, cx);
        self.notify_view(cx);
        cx.notify();
    }

    pub fn scroll_to_marker(&mut self, anchor: i32, cx: &mut Context<Self>) -> bool {
        let emulator = self.session.emulator();
        if emulator.mode().contains(TermMode::ALT_SCREEN) {
            return false;
        }
        let line = emulator.with_term_mut(|term| {
            let history = term.history_size() as i32;
            let line = crate::markers::marker_line(anchor, history);
            let offset = term.grid().display_offset() as i32;
            let delta = scroll_delta_to_top(line, offset, history);
            if delta != 0 {
                emulator.scroll_in(term, Scroll::Delta(delta));
            }
            line
        });
        self.flash_line(line, cx);
        self.notify_view(cx);
        cx.notify();
        true
    }

    fn flash_line(&mut self, line: i32, cx: &mut Context<Self>) {
        let flash = FlashLine {
            line,
            color: gpui::rgba(FLASH_COLOR).into(),
        };
        self.view
            .update(cx, |view, cx| view.set_flash(Some(flash), cx));
        self._flash_timer = Some(cx.spawn(async move |pane, cx| {
            cx.background_executor().timer(FLASH_DURATION).await;
            let _ = pane.update(cx, |pane: &mut TerminalPane, cx| {
                pane.view.update(cx, |view, cx| view.set_flash(None, cx));
            });
        }));
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.focus, cx);
    }

    fn has_selection(&self) -> bool {
        self.session
            .emulator()
            .with_term(|term| term.selection_to_string())
            .is_some_and(|text| !text.is_empty())
    }

    pub fn set_theme(&mut self, theme: TerminalTheme, cx: &mut Context<Self>) {
        if self.theme == theme {
            return;
        }
        self.theme = theme.clone();
        self.session.set_palette(theme.to_palette());
        self.view.update(cx, |view, cx| view.set_theme(theme, cx));
        cx.notify();
    }

    pub fn set_style(&mut self, style: TerminalStyle, cx: &mut Context<Self>) {
        if self.style == style {
            return;
        }
        self.style = style.clone();
        let mono_font = style.font_family.clone();
        self.view.update(cx, |view, cx| view.set_style(style, cx));
        self.ssh_activity
            .update(cx, |view, cx| view.set_mono_font(mono_font, cx));
        cx.notify();
    }

    pub fn set_selection_dwell(&mut self, dwell: DwellConfig, cx: &mut Context<Self>) {
        self.view
            .update(cx, |view, cx| view.set_selection_dwell(dwell, cx));
    }

    /// 回滚行数变了之后重画。新值已由 store 下发给全部会话(`TerminalSession::set_scrollback`,
    /// 没挂视图的会话也要改),这里只管视图:调小时历史当场被裁,滚动条与回看位置要跟着变。
    pub fn on_scrollback_changed(&mut self, cx: &mut Context<Self>) {
        self.notify_view(cx);
        cx.notify();
    }

    pub fn clear_preedit(&mut self, cx: &mut Context<Self>) {
        self.view.update(cx, |view, cx| view.clear_preedit(cx));
    }

    /// 清理纯 GUI 状态（查找条与覆盖物登记）。**不关闭底层 `TerminalSession`**。
    pub fn close_search_state(&mut self) {
        self.search.borrow_mut().clear();
        if self.search_bar.take().is_some() {
            overlay::pop(overlay::terminal_search(self.session.pty_id()));
        }
        self.search_exit = None;
        self.search_reveal.hide_now();
    }
}

impl Drop for TerminalPane {
    fn drop(&mut self) {
        // 视图释放只清 UI 覆盖物登记，绝不强杀底层 `TerminalSession`：
        // 真正的会话回收由 `AppStore::dispose_terminal` / `TerminalSession::drop` 负责。
        self.close_search_state();
    }
}

impl Focusable for TerminalPane {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// 给 pane 所在项目推一条 toast（项目取不到就挂空项目）。
pub(crate) fn toast_for_pty(pty_id: u32, kind: ToastKind, message: String, cx: &mut App) {
    let (project_id, project_name) = {
        let store = AppStore::global(cx).read(cx);
        let project = store
            .pane_of_pty(pty_id)
            .and_then(|(project_id, _)| store.project(&project_id));
        (
            project.map(|p| p.id.clone()).unwrap_or_default(),
            project.map(|p| p.name.clone()).unwrap_or_default(),
        )
    };
    toast::push_message(kind, project_id, project_name, message, cx);
}

struct PasteContext {
    enabled: bool,
    line_threshold: u32,
    char_threshold: u32,
    target: PasteTarget,
    project_id: String,
    project_name: String,
    remote: Option<(mt_config::SshConnection, String)>,
    remote_paste_dir: String,
    agent_takes_image: bool,
}

fn paste_context(pty_id: u32, cx: &gpui::App) -> PasteContext {
    let store = AppStore::global(cx);
    let s = store.read(cx);
    let cfg = s.config();
    let owner = s.pane_of_pty(pty_id);
    let project_name = owner
        .as_ref()
        .and_then(|(pid, _)| s.project(pid))
        .map(|p| p.name.clone())
        .or_else(|| {
            owner.as_ref().and_then(|(pid, pane_id)| {
                s.project_state(pid)
                    .and_then(|st| st.pane(pane_id))
                    .map(|p| p.label().to_string())
            })
        })
        .unwrap_or_else(|| format!("pane {pty_id}"));
    let remote = owner.as_ref().and_then(|(pid, _)| {
        let project = s.project(pid)?;
        let conn = s.remote_connection_of(pid)?;
        Some((conn, project.path.clone()))
    });
    let target = clipboard::resolve_paste_target(s, pty_id);
    let pane = owner
        .as_ref()
        .and_then(|(pid, pane_id)| s.project_state(pid)?.pane(pane_id));
    let agent_takes_image = pane
        .is_some_and(|p| clipboard::agent_takes_clipboard_image(p.status, p.ai_agent(), target));
    let enabled = clipboard::long_paste_wanted(
        cfg.long_paste_to_file,
        cfg.long_paste_ai_only,
        pane.map(|p| p.status),
    );
    PasteContext {
        enabled,
        line_threshold: cfg.long_paste_line_threshold,
        char_threshold: cfg.long_paste_char_threshold,
        target,
        project_id: owner.map(|(pid, _)| pid).unwrap_or_default(),
        project_name,
        remote,
        remote_paste_dir: cfg.remote_paste_dir.clone(),
        agent_takes_image,
    }
}

fn resolve_paste(pty_id: u32, cx: &mut gpui::App) -> PasteAction {
    let ctx = paste_context(pty_id, cx);
    let item = cx.read_from_clipboard();

    if ctx.agent_takes_image && clipboard::clipboard_has_image(item.as_ref()) {
        return PasteAction::Raw(clipboard::ALT_V.to_string());
    }

    match clipboard::read_clipboard_image(item.as_ref()) {
        ClipboardImage::Saved(path) => return paste_image(pty_id, path, ctx, cx),
        ClipboardImage::Unreadable => return PasteAction::Raw(clipboard::ALT_V.to_string()),
        ClipboardImage::None => {}
    }

    let Some(text) = item.and_then(|it| it.text()) else {
        return PasteAction::None;
    };
    if text.is_empty() {
        return PasteAction::None;
    }

    let PasteContext {
        enabled,
        line_threshold,
        char_threshold,
        target,
        project_id,
        project_name,
        remote,
        remote_paste_dir,
        agent_takes_image: _,
    } = ctx;

    if enabled
        && target == PasteTarget::Ssh
        && clipboard::is_long_text(&text, line_threshold, char_threshold)
        && let Some((conn, project_path)) = remote
    {
        clipboard::spawn_remote_paste(
            pty_id,
            RemotePaste::Text(text),
            conn,
            project_path,
            project_id,
            project_name,
            remote_paste_dir,
            cx,
        );
        return PasteAction::None;
    }

    if enabled
        && target != PasteTarget::Ssh
        && clipboard::is_long_text(&text, line_threshold, char_threshold)
    {
        match clipboard::save_clipboard_text(&text) {
            Ok(path) => {
                let mapped = clipboard::map_pasted_path(&path, target);
                return PasteAction::Raw(clipboard::quote_path(&mapped));
            }
            Err(detail) => {
                tracing::warn!("[pane {pty_id}] 粘贴内容转存失败: {detail}");
                toast::push_message(
                    ToastKind::PasteError,
                    project_id,
                    project_name,
                    tr!("terminal", "pasteUploadFailed", detail = detail),
                    cx,
                );
            }
        }
    }
    PasteAction::Text(text)
}

fn paste_image(
    pty_id: u32,
    local: std::path::PathBuf,
    ctx: PasteContext,
    cx: &mut gpui::App,
) -> PasteAction {
    if ctx.target == PasteTarget::Ssh {
        let Some((conn, project_path)) = ctx.remote else {
            tracing::warn!("[pane {pty_id}] 远程连接不在场,剪贴板图片未粘贴");
            toast::push_message(
                ToastKind::PasteError,
                ctx.project_id,
                ctx.project_name,
                tr!("terminal", "pasteImageNoRemote").to_string(),
                cx,
            );
            return PasteAction::None;
        };
        clipboard::spawn_remote_paste(
            pty_id,
            RemotePaste::File(local),
            conn,
            project_path,
            ctx.project_id,
            ctx.project_name,
            ctx.remote_paste_dir,
            cx,
        );
        return PasteAction::None;
    }

    let mapped = clipboard::map_pasted_path(&local, ctx.target);
    PasteAction::Raw(clipboard::quote_path(&mapped))
}

fn branch_entries_for_pty(pty_id: u32, cx: &mut gpui::App) -> Vec<menu::MenuEntry> {
    let store = AppStore::global(cx);
    let Some((project_id, pane_id)) = store.read(cx).pane_of_pty(pty_id) else {
        return Vec::new();
    };
    let (segment, project_path) = {
        let s = store.read(cx);
        let segment = s
            .project_state(&project_id)
            .and_then(|st| st.pane(&pane_id))
            .map(|p| {
                crate::session_branch::branch_menu_segment(
                    p.ai_session.as_ref(),
                    p.detected_agent.as_deref(),
                )
            })
            .unwrap_or(crate::session_branch::BranchMenuSegment::None);
        let path = s
            .project(&project_id)
            .map(|p| p.path.clone())
            .unwrap_or_default();
        (segment, path)
    };
    crate::branch_family::branch_menu_entries(&store, &project_id, &pane_id, project_path, &segment)
}

fn link_hover_hint_label(kind: FileLinkKind) -> String {
    let modifier = if cfg!(target_os = "macos") {
        "⌘"
    } else {
        "Ctrl"
    };
    match kind {
        FileLinkKind::Open => tr!("terminal", "linkHoverHint", modifier = modifier),
        FileLinkKind::Reveal => tr!("terminal", "linkHoverHintReveal", modifier = modifier),
    }
}

fn link_menu_entries(link: TerminalLink) -> Vec<menu::MenuEntry> {
    match link {
        TerminalLink::Url(url) => {
            let copied = url.clone();
            vec![
                menu::item(t("terminal", "openLink"), move |_window, cx| {
                    crate::terminal_links::open_url(&url, cx)
                }),
                menu::item(t("terminal", "copyLink"), move |_window, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()))
                }),
            ]
        }
        TerminalLink::File(file) => {
            let path = file.path.to_string_lossy().into_owned();
            // 打开所在位置的那种可能是文件夹:「复制路径」不说「文件」
            let (open_label, copy_label) = match file.kind {
                FileLinkKind::Open => ("openFileLink", "copyFilePath"),
                FileLinkKind::Reveal => ("revealFileLink", "copyPath"),
            };
            vec![
                menu::item(t("terminal", open_label), move |window, cx| {
                    crate::terminal_links::open(&file, window, cx)
                }),
                menu::item(t("terminal", copy_label), move |_window, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(path.clone()))
                }),
            ]
        }
    }
}

fn shell_supports_ctrl_l(shell: ShellKind) -> bool {
    matches!(
        shell,
        ShellKind::Pwsh
            | ShellKind::WindowsPowerShell
            | ShellKind::Bash
            | ShellKind::Zsh
            | ShellKind::Fish
            | ShellKind::Nu
            | ShellKind::Wsl
    )
}

#[cfg(test)]
fn clear_buffer_plan(
    dead: bool,
    ai_alive: bool,
    alt_screen: bool,
    remote: bool,
    shell: ShellKind,
) -> mt_service::terminal_session::ClearBufferPlan {
    mt_service::terminal_session::clear_buffer_plan(
        dead,
        ai_alive,
        alt_screen,
        remote,
        shell_supports_ctrl_l(shell),
    )
}

fn shell_kind_of(shells: &[ShellConfig], shell_name: &str) -> ShellKind {
    let by_command = shells
        .iter()
        .find(|s| s.name == shell_name)
        .map_or(ShellKind::Unknown, |s| {
            ShellKind::from_shell_name(&s.command)
        });
    if by_command == ShellKind::Unknown {
        ShellKind::from_shell_name(shell_name)
    } else {
        by_command
    }
}

fn buffer_file_name(now: chrono::NaiveDateTime) -> String {
    format!("mini-term-{}.txt", now.format("%Y%m%d-%H%M%S"))
}

fn save_buffer_to_file(
    pty_id: u32,
    emulator: Arc<TerminalEmulator>,
    window: &mut Window,
    cx: &mut App,
) {
    let text = emulator.buffer_text();
    let (project_id, project_name, directory) = {
        let store = AppStore::global(cx).read(cx);
        let project = store
            .pane_of_pty(pty_id)
            .and_then(|(pid, _)| store.project(&pid));
        let directory = project
            .filter(|p| p.ssh_connection_id.is_none())
            .map(|p| p.path.clone())
            .unwrap_or_default();
        (
            project.map(|p| p.id.clone()).unwrap_or_default(),
            project.map(|p| p.name.clone()).unwrap_or_default(),
            directory,
        )
    };
    let name = buffer_file_name(chrono::Local::now().naive_local());
    let prompt = cx.prompt_for_new_path(Path::new(&directory), Some(&name));
    window
        .spawn(cx, async move |cx| {
            let path = match prompt.await {
                Ok(Ok(Some(path))) => path,
                Ok(Ok(None)) | Err(_) => return,
                Ok(Err(err)) => {
                    let detail = format!("{err:#}");
                    let _ = cx.update(|_window, cx| {
                        toast_save_failure(project_id, project_name, &detail, cx)
                    });
                    return;
                }
            };
            let written = cx
                .background_executor()
                .spawn(async move { std::fs::write(&path, text) })
                .await;
            if let Err(err) = written {
                let detail = err.to_string();
                let _ = cx.update(|_window, cx| {
                    toast_save_failure(project_id, project_name, &detail, cx)
                });
            }
        })
        .detach();
}

fn toast_save_failure(project_id: String, project_name: String, detail: &str, cx: &mut App) {
    toast::push_message(
        ToastKind::Error,
        project_id,
        project_name,
        tr!("terminal", "saveBufferFailed", detail = detail),
        cx,
    );
}

fn build_ssh_command(conn: &SshConnection, identity_path: Option<&str>) -> String {
    let mut parts = vec!["ssh".to_string()];
    if conn.port != 0 && conn.port != 22 {
        parts.push("-p".into());
        parts.push(conn.port.to_string());
    }
    if let Some(identity) = identity_path.map(str::trim).filter(|p| !p.is_empty()) {
        parts.push("-i".into());
        parts.push(format!("\"{}\"", identity.replace('\\', "/")));
    }
    parts.push(format!("{}@{}", conn.user, conn.host));
    parts.join(" ")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SshConnectTarget {
    Current,
    NewTerminal,
    Refuse,
}

pub(crate) fn ssh_connect_target(
    force_new: bool,
    ai_alive: bool,
    alt_screen: bool,
    remote: bool,
) -> SshConnectTarget {
    if !(force_new || ai_alive || alt_screen) {
        SshConnectTarget::Current
    } else if remote {
        SshConnectTarget::Refuse
    } else {
        SshConnectTarget::NewTerminal
    }
}

pub(crate) fn connect_ssh_from_menu(
    pty_id: u32,
    conn: SshConnection,
    force_new: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let store = AppStore::global(cx);
    let (owner, ai_alive, remote, project_name) = {
        let s = store.read(cx);
        let owner = s.pane_of_pty(pty_id);
        let ai_alive = owner
            .as_ref()
            .and_then(|(pid, pane_id)| s.project_state(pid)?.pane(pane_id))
            .is_some_and(|p| crate::pane_actions::is_ai_alive(p.status));
        let project = owner.as_ref().and_then(|(pid, _)| s.project(pid));
        let remote = project.is_some_and(|p| p.ssh_connection_id.is_some());
        let name = project.map(|p| p.name.clone()).unwrap_or_default();
        (owner, ai_alive, remote, name)
    };
    let Some((project_id, pane_id)) = owner else {
        connect_ssh(pty_id, conn, window, cx);
        return;
    };
    let alt_screen = store
        .read(cx)
        .session(pty_id)
        .is_some_and(|s| s.in_alt_screen());
    match ssh_connect_target(force_new, ai_alive, alt_screen, remote) {
        SshConnectTarget::Current => connect_ssh(pty_id, conn, window, cx),
        SshConnectTarget::NewTerminal => {
            let new_pty = store.update(cx, |store, cx| {
                let new_pane = store.new_terminal(&project_id, None, Some(pane_id), window, cx)?;
                store.project_state(&project_id)?.pane(&new_pane)?.pty_id
            });
            if let Some(new_pty) = new_pty {
                connect_ssh(new_pty, conn, window, cx);
            }
        }
        SshConnectTarget::Refuse => toast::push_message(
            ToastKind::Info,
            project_id,
            project_name,
            t("terminal", "sshNewTerminalRemote").to_string(),
            cx,
        ),
    }
}

pub(crate) fn paste_text_from_menu(pty_id: u32, text: String, window: &mut Window, cx: &mut App) {
    if text.is_empty() {
        return;
    }
    let target = AppStore::global(cx).read(cx).terminal(pty_id).map(|pane| {
        let pane = pane.read(cx);
        (pane.view.clone(), pane.focus.clone())
    });
    let Some((view, focus)) = target else {
        return;
    };
    view.update(cx, |view, cx| view.paste_text(&text, window, cx));
    window.focus(&focus, cx);
}

pub(crate) fn connect_ssh(pty_id: u32, conn: SshConnection, window: &mut Window, cx: &mut App) {
    let store = AppStore::global(cx);
    let Some(session) = store.read(cx).session(pty_id) else {
        return;
    };
    let terminal = store.read(cx).terminal(pty_id).cloned();
    if session.in_ssh_takeover() {
        toast_for_pty(
            pty_id,
            ToastKind::Info,
            t("terminal", "sshAlreadyConnected").to_string(),
            cx,
        );
        return;
    }
    if !conn.use_system_ssh {
        let admitted = session.request_takeover(conn);
        let refused = match admitted {
            Ok(()) => {
                if let Some(terminal) = terminal {
                    terminal.update(cx, |pane, cx| pane.focus(window, cx));
                }
                return;
            }
            Err(Admission::AlreadyConnected) => t("terminal", "sshAlreadyConnected"),
            Err(_) => t("terminal", "sshTakeoverUnavailable"),
        };
        toast_for_pty(pty_id, ToastKind::Info, refused.to_string(), cx);
        return;
    }
    if session.base_connecting() {
        toast_for_pty(
            pty_id,
            ToastKind::Info,
            t("terminal", "sshTakeoverUnavailable").to_string(),
            cx,
        );
        return;
    }
    let password = match conn.password.as_deref().filter(|p| !p.is_empty()) {
        Some(stored) => match crate::secrets::reveal_password(stored) {
            Ok(password) => Some(password),
            Err(err) => {
                crate::secrets::toast_password_error(err, cx);
                None
            }
        },
        None => None,
    };
    let identity = conn
        .identity_file
        .clone()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty());
    window
        .spawn(cx, async move |cx| {
            let identity = match identity {
                Some(path) => {
                    let source = path.clone();
                    let prepared = cx
                        .background_executor()
                        .spawn(async move { mt_pty::prepare_ssh_key(&source) })
                        .await;
                    match prepared {
                        Ok(temp) => Some(temp),
                        Err(err) => {
                            tracing::warn!("[ssh] 准备私钥临时副本失败,回退原始路径: {err}");
                            Some(path)
                        }
                    }
                }
                None => None,
            };
            let command = build_ssh_command(&conn, identity.as_deref());
            let conn_name = if conn.name.trim().is_empty() {
                conn.host.clone()
            } else {
                conn.name.clone()
            };
            let line = format!("{command}\r");
            session.arm_quick_ssh(conn_name, &command);
            session.write_ssh_command(line.as_bytes(), password);
            if let Some(terminal) = terminal {
                let _ = cx.update(|window, cx| {
                    terminal.update(cx, |pane, cx| {
                        pane.files.note_system_ssh(conn);
                        pane.focus(window, cx);
                    });
                });
            }
        })
        .detach();
}

fn allows_local_menu(mode: TermMode, shift: bool, alt: bool, control: bool) -> bool {
    prefers_local_handling(mode, MouseMods::new(shift, alt, control))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SshMenuPlan {
    connect: bool,
    select: bool,
    disconnect: bool,
}

impl SshMenuPlan {
    fn is_empty(self) -> bool {
        !self.connect && !self.select && !self.disconnect
    }
}

fn ssh_menu_plan(ai_alive: bool, remote: bool, in_ssh_takeover: bool) -> SshMenuPlan {
    SshMenuPlan {
        connect: !ai_alive,
        select: ai_alive && !remote,
        disconnect: in_ssh_takeover,
    }
}

fn scroll_delta_to_top(line: i32, display_offset: i32, history: i32) -> i32 {
    (-line).clamp(0, history.max(0)) - display_offset
}

impl TerminalPane {
    fn render_spawn_error(&mut self, err: String, cx: &mut Context<Self>) -> Div {
        let root = div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(12.0))
            .child(
                div()
                    .text_size(crate::ui::font_px(13.0))
                    .text_color(crate::ui::color_error())
                    .child(format!("{}:{err}", t("paneGroup", "startFailed"))),
            );
        if self.session.is_remote() {
            return root;
        }
        root.track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let keystroke = &event.keystroke;
                if keystroke.key == "enter"
                    && !keystroke.modifiers.modified()
                    && enter_restarts(b"\r", this.session.dead_state().dead_since, Instant::now())
                {
                    this.request_restart(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .child(
                        div()
                            .text_size(crate::ui::font_px(12.0))
                            .text_color(crate::ui::text_muted())
                            .child(t("paneGroup", "restartHint")),
                    )
                    .child(self.render_dead_actions(cx)),
            )
    }

    fn render_exit_bar(&mut self, exit_code: Option<u32>, cx: &mut Context<Self>) -> Div {
        let color = if exit_code == Some(0) {
            crate::ui::text_secondary()
        } else {
            crate::ui::color_error()
        };
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(12.0))
            .px(px(12.0))
            .py(px(6.0))
            .border_t_1()
            .border_color(crate::ui::border_subtle())
            .text_size(crate::ui::font_px(12.0))
            .child(div().text_color(color).child(exit_message(exit_code)))
            .child(
                div()
                    .text_color(crate::ui::text_muted())
                    .child(t("paneGroup", "restartHint")),
            )
            .child(div().flex_1())
            .child(self.render_dead_actions(cx))
    }

    fn render_dead_actions(&mut self, cx: &mut Context<Self>) -> Div {
        let id = self.session.pty_id();
        div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(
                crate::ui::ghost_button(
                    SharedString::from(format!("pane-restart-{id}")),
                    t("paneGroup", "restart"),
                )
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.request_restart(window, cx);
                })),
            )
            .child(
                crate::ui::ghost_button(
                    SharedString::from(format!("pane-close-{id}")),
                    t("paneGroup", "close"),
                )
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.request_close(window, cx);
                })),
            )
    }

    fn render_scroll_bottom_button(
        &mut self,
        unseen: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        div()
            .id(SharedString::from(format!(
                "scroll-bottom-{}",
                self.session.pty_id()
            )))
            .absolute()
            .right(px(SCROLL_BUTTON_RIGHT))
            .bottom(px(SCROLL_BUTTON_BOTTOM))
            .w(px(28.0))
            .h(px(28.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .border_1()
            .border_color(crate::ui::border_default())
            .bg(crate::ui::bg_elevated())
            .text_size(crate::ui::font_px(14.0))
            .text_color(crate::ui::text_secondary())
            .cursor_pointer()
            .occlude()
            .hover(|el| {
                el.border_color(crate::ui::accent())
                    .text_color(crate::ui::accent())
            })
            .wave_full()
            .tip(tr!(
                "terminal",
                "scrollToBottom",
                shortcut = crate::hotkeys::hotkey_tip("scrollBottom")
            ))
            .on_click(cx.listener(|this, _event, window, cx| this.scroll_to_bottom(window, cx)))
            .child("↓")
            .when(unseen, |el| {
                el.child(
                    div()
                        .absolute()
                        .top(px(-1.0))
                        .right(px(-1.0))
                        .w(px(8.0))
                        .h(px(8.0))
                        .rounded_full()
                        .bg(crate::ui::accent()),
                )
            })
    }

    fn context_menu_entries(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> Vec<menu::MenuEntry> {
        let pty_id = self.session.pty_id();
        let emulator = self.session.emulator();
        let has_selection = self.has_selection();
        let has_content = emulator.has_buffer_content();
        let link = self.view.read(cx).link_at(position, cx);
        let this = cx.weak_entity();
        let mut entries = Vec::new();

        if let Some(link) = link {
            entries.extend(link_menu_entries(link));
            entries.push(menu::separator());
        }

        let view_copy = self.view.clone();
        let view_paste = self.view.clone();
        let view_select = self.view.clone();
        let focus_paste = self.focus.clone();
        let focus_select = self.focus.clone();
        entries.extend([
            MenuItem::new(t("terminal", "copy"))
                .disabled(!has_selection)
                .on_click(move |_window, cx| {
                    view_copy.update(cx, |view, cx| {
                        view.copy_selection(cx);
                    });
                })
                .into(),
            menu::item(t("terminal", "paste"), move |window, cx| {
                view_paste.update(cx, |view, cx| view.request_paste(window, cx));
                window.focus(&focus_paste, cx);
            }),
            MenuItem::new(t("terminal", "selectAll"))
                .disabled(!has_content)
                .on_click(move |window, cx| {
                    view_select.update(cx, |view, cx| view.select_all(cx));
                    window.focus(&focus_select, cx);
                })
                .into(),
            menu::separator(),
        ]);

        let this_find = this.clone();
        entries.push(
            MenuItem::new(t("terminal", "find"))
                .shortcut(crate::hotkeys::hotkey_label("terminalSearch"))
                .on_click(move |window, cx| {
                    let _ = this_find.update(cx, |pane, cx| pane.open_search(window, cx));
                })
                .into(),
        );
        entries.push(menu::separator());

        let this_clear = this.clone();
        entries.extend([
            menu::item(t("terminal", "clearBuffer"), move |_window, cx| {
                let _ = this_clear.update(cx, |pane, cx| pane.clear_buffer(cx));
            }),
            MenuItem::new(t("terminal", "saveBuffer"))
                .disabled(!has_content)
                .on_click(move |window, cx| {
                    save_buffer_to_file(pty_id, emulator.clone(), window, cx);
                })
                .into(),
        ]);

        entries.extend(branch_entries_for_pty(pty_id, cx));
        let store = AppStore::global(cx);
        let (project_id, ai_alive, remote) = {
            let s = store.read(cx);
            let owner = s.pane_of_pty(pty_id);
            let ai_alive = owner
                .as_ref()
                .and_then(|(pid, pane_id)| s.project_state(pid)?.pane(pane_id))
                .is_some_and(|p| crate::pane_actions::is_ai_alive(p.status));
            let remote = self.session.is_remote()
                || owner
                    .as_ref()
                    .and_then(|(pid, _)| s.project(pid))
                    .is_some_and(crate::ssh_conn::is_remote_project);
            (owner.map(|(pid, _)| pid), ai_alive, remote)
        };
        let ssh_menu = ssh_menu_plan(
            ai_alive,
            remote || project_id.is_none(),
            self.session.in_ssh_takeover(),
        );
        if !ssh_menu.is_empty() || self.files.menu_state(&self.session).is_some() {
            entries.push(menu::separator());
            if ssh_menu.connect {
                entries.push(crate::ssh_quick_connect::menu_entry(store.clone(), pty_id));
            }
            if ssh_menu.select
                && let Some(project_id) = project_id
            {
                entries.push(crate::ssh_quick_connect::select_menu_entry(
                    store.clone(),
                    pty_id,
                    project_id,
                ));
            }
            if let Some(open) = self.files.menu_state(&self.session) {
                let label = if open { "hide" } else { "show" };
                entries.push(menu::item(t("sshFiles", label), move |window, cx| {
                    let _ = this.update(cx, |pane, cx| pane.set_files_open(!open, window, cx));
                }));
            }
            if ssh_menu.disconnect {
                let session = self.session.clone();
                let focus_disconnect = self.focus.clone();
                entries.push(menu::item(
                    t("terminal", "sshDisconnect"),
                    move |window, cx| {
                        session.disconnect_takeover();
                        window.focus(&focus_disconnect, cx);
                    },
                ));
            }
        }
        entries
    }

    fn render_search_bar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let bar = self
            .search_bar
            .clone()
            .or_else(|| self.search_exit.clone())?;
        let Some(state) = self.search_reveal.frame(window) else {
            if self.search_bar.is_some() {
                return Some(bar.into_any_element());
            }
            self.search_exit = None;
            return None;
        };
        let theme = cx.theme();
        let chrome = Chrome {
            bg: theme.popover,
            hover_bg: None,
            border_color: theme.border,
            border_width: px(1.0),
            radius: gpui::rems(0.375).into(),
            shadow: ShadowMode::Always,
            occlude: true,
        };
        Some(reveal_frame(bar, state, Some(chrome)).into_any_element())
    }
}

impl TerminalPane {
    #[cfg(test)]
    pub(crate) fn files_dock(&mut self) -> &mut FilesDock {
        &mut self.files
    }

    /// 指针(窗口坐标)在不在右侧的 SSH 文件面板上。
    pub(crate) fn over_files_panel(&self, position: Point<Pixels>, cx: &App) -> bool {
        self.files.contains(position, cx)
    }

    /// SSH 连上 / 断开了:文件面板跟着出现 / 收起,重画时对账(见 [`FilesDock::sync`])。
    pub(crate) fn on_ssh_link_changed(&mut self, cx: &mut Context<Self>) {
        self.files.note_change();
        cx.notify();
    }

    /// 打开 / 收起文件面板;收起后键盘回终端。
    pub(crate) fn set_files_open(
        &mut self,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.files.set_open(open, &self.session);
        if !open {
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    /// 文件面板这会儿开不开着,以及这一帧要画的(往外滑的几帧里不算开着,照样要画)。没开着就顺手把
    /// 「面板收起后的尺寸」撤掉。
    fn render_files(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (bool, Option<AnyElement>) {
        let had_focus = self.files.has_focus(window, cx);
        let open = self.files.sync(&self.session, window, cx);
        if !open {
            self.session.set_undocked_size(None);
            if had_focus {
                // 连接断了、面板跟着没了:键盘别落空
                let focus = self.focus.clone();
                window.defer(cx, move |window, cx| window.focus(&focus, cx));
            }
        }
        (open, self.files.render(self.session.pty_id(), window))
    }

    /// 文件面板开着时,量一遍整个终端区(终端 + 面板),把「面板收起后」终端有几行几列告诉会话
    /// (为什么见 [`TerminalSession::set_undocked_size`])。
    fn note_dock_bounds(
        &mut self,
        bounds: Bounds<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if mt_ui::terminal::is_grid_resize_frozen() {
            return;
        }
        let pad = px(2.0 * TERMINAL_PAD);
        let area = gpui::size(bounds.size.width - pad, bounds.size.height - pad);
        let full = mt_ui::terminal::grid_size_for_area(&self.style, area, window);
        let undocked = (full.screen_lines as u16, full.columns as u16);
        if self.session.set_undocked_size(Some(undocked)) {
            let now = self.session.emulator().term_size();
            self.schedule_pty_resize(now.screen_lines as u16, now.columns as u16, cx);
        }
    }
}

fn files_dock_probe(pane: gpui::WeakEntity<TerminalPane>) -> impl IntoElement {
    gpui::canvas(
        move |bounds, window, cx| {
            let _ = pane.update(cx, |pane, cx| pane.note_dock_bounds(bounds, window, cx));
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

fn ssh_activity_probe(view: Entity<SshActivityView>) -> impl IntoElement {
    gpui::canvas(
        move |bounds, window, cx| {
            if view.update(cx, |view, _| view.note_pane_bounds(bounds)) {
                let target = view.clone();
                window.on_next_frame(move |_, cx| target.update(cx, |_, cx| cx.notify()));
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full()
}

fn request_redraw_if_visible(pane: gpui::WeakEntity<TerminalPane>, pty_id: u32, cx: &mut App) {
    if crate::workbench_area::is_pty_visible(pty_id, cx) {
        redraw::request(pane, cx);
    } else {
        let _ = pane.update(cx, |pane, _| pane.mark_dirty_while_hidden());
    }
}

impl Render for TerminalPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self._focus_in_sub.is_none() {
            self._focus_in_sub =
                Some(cx.on_focus_in(&self.focus, window, |_, _, cx| cx.emit(PaneEvent::Focused)));
        }
        if std::mem::take(&mut self.dirty_while_hidden) {
            let view = self.view.clone();
            window.on_next_frame(move |_, cx| {
                view.update(cx, |_, cx| cx.notify());
            });
        }
        let dead = self.session.dead_state();
        if let Some(err) = dead.spawn_error {
            return self.render_spawn_error(err, cx).into_any_element();
        }

        let (scrolled_back, unseen) = self.sync_scrollback_state();
        let scroll_button = scrolled_back.then(|| self.render_scroll_bottom_button(unseen, cx));
        let remote = self.session.is_remote();
        let exit_bar = (dead.exited && !remote).then(|| self.render_exit_bar(dead.exit_code, cx));
        let ssh_has_records = self.ssh_activity.read(cx).has_records();
        let search_bar = self.render_search_bar(window, cx);
        let (files_open, files) = self.render_files(window, cx);

        let terminal = div()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .relative()
            .flex()
            .flex_col()
            .on_action(|_: &TerminalZoomIn, _window, cx| zoom_terminal_font(TerminalZoom::In, cx))
            .on_action(|_: &TerminalZoomOut, _window, cx| zoom_terminal_font(TerminalZoom::Out, cx))
            .on_action(|_: &TerminalZoomReset, _window, cx| {
                zoom_terminal_font(TerminalZoom::Reset, cx)
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    let mods = event.modifiers;
                    if !allows_local_menu(
                        this.session.emulator().mode(),
                        mods.shift,
                        mods.alt,
                        mods.control,
                    ) {
                        return;
                    }
                    cx.stop_propagation();
                    let entries = this.context_menu_entries(event.position, cx);
                    menu::show(event.position, entries, window, cx);
                }),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .relative()
                    .child(
                        div()
                            .size_full()
                            .p(px(TERMINAL_PAD))
                            .child(self.view.clone()),
                    )
                    .children(scroll_button),
            )
            .children(exit_bar)
            .child(
                div()
                    .absolute()
                    .top(px(6.0))
                    .right(px(14.0))
                    .flex()
                    .flex_col()
                    .items_end()
                    .gap(px(6.0))
                    .children(search_bar)
                    .child(self.ssh_activity.clone()),
            )
            .when(ssh_has_records, |el| {
                el.child(ssh_activity_probe(self.ssh_activity.clone()))
            })
            .when_some(self.copied_tip, |el, origin| {
                el.child(
                    div().absolute().left(origin.x).top(origin.y).child(
                        CopiedTip::new(crate::i18n::t("terminal", "copied"))
                            .colors(crate::ui::bg_overlay(), crate::ui::text_primary()),
                    ),
                )
            })
            .when(dead.exited && remote, |el| {
                el.child(
                    div()
                        .absolute()
                        .bottom_2()
                        .right_3()
                        .text_size(crate::ui::font_px(12.0))
                        .text_color(crate::ui::color_error())
                        .child(crate::i18n::t("paneGroup", "shellExited")),
                )
            });
        div()
            .size_full()
            .relative()
            .flex()
            .child(terminal)
            .children(files)
            .when(files_open, |el| {
                let pty_id = self.session.pty_id();
                el.child(files_dock_probe(cx.weak_entity()))
                    .on_drag_move(cx.listener(
                        move |_, event: &gpui::DragMoveEvent<DragFilesDivider>, _, cx| {
                            // 每个终端都会收到,只认自己那条
                            if event.drag(cx).0 != pty_id {
                                return;
                            }
                            let bounds = event.bounds;
                            if crate::ssh_files::drag_divider(
                                bounds.left().into(),
                                bounds.size.width.into(),
                                event.event.position.x.into(),
                            ) {
                                cx.notify();
                            }
                        },
                    ))
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_service::terminal_session::ClearBufferPlan;

    fn conn(name: &str, group: Option<&str>) -> SshConnection {
        SshConnection {
            id: format!("id-{name}"),
            name: name.to_string(),
            host: "h".into(),
            port: 22,
            user: "u".into(),
            password: None,
            identity_file: None,
            group: group.map(str::to_string),
            use_system_ssh: false,
            extra: Default::default(),
        }
    }

    #[test]
    fn ssh命令行拼装() {
        let mut c = conn("x", None);
        assert_eq!(build_ssh_command(&c, None), "ssh u@h");
        c.port = 2222;
        assert_eq!(build_ssh_command(&c, None), "ssh -p 2222 u@h");
        c.port = 0;
        assert_eq!(build_ssh_command(&c, None), "ssh u@h");
        c.port = 22;
        assert_eq!(
            build_ssh_command(&c, Some(r"C:\keys\id_rsa")),
            "ssh -i \"C:/keys/id_rsa\" u@h",
            "双引号里的反斜杠会被 bash/Nushell 当转义符"
        );
        assert_eq!(build_ssh_command(&c, Some("   ")), "ssh u@h");
    }

    #[test]
    fn ssh_连接只在终端空着时敲进当前终端() {
        use SshConnectTarget as T;
        assert_eq!(ssh_connect_target(false, false, false, false), T::Current);
        assert_eq!(
            ssh_connect_target(false, true, false, false),
            T::NewTerminal
        );
        assert_eq!(
            ssh_connect_target(false, false, true, false),
            T::NewTerminal
        );
        assert_eq!(
            ssh_connect_target(true, false, false, false),
            T::NewTerminal
        );
        assert_eq!(ssh_connect_target(true, true, true, false), T::NewTerminal);
    }

    #[test]
    fn 远程项目要换新终端时不连() {
        use SshConnectTarget as T;
        assert_eq!(ssh_connect_target(false, false, false, true), T::Current);
        for (force, ai, alt) in [
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            assert_eq!(
                ssh_connect_target(force, ai, alt, true),
                T::Refuse,
                "force={force} ai={ai} alt={alt}"
            );
        }
    }

    #[test]
    fn 终端进入_ai_后右键切换为选择_ssh_连接() {
        let normal = ssh_menu_plan(false, false, false);
        assert_eq!(
            normal,
            SshMenuPlan {
                connect: true,
                select: false,
                disconnect: false,
            }
        );
        assert!(!normal.is_empty());

        let takeover = ssh_menu_plan(false, false, true);
        assert_eq!(
            takeover,
            SshMenuPlan {
                connect: true,
                select: false,
                disconnect: true,
            }
        );

        let local_in_ai = ssh_menu_plan(true, false, false);
        assert_eq!(
            local_in_ai,
            SshMenuPlan {
                connect: false,
                select: true,
                disconnect: false,
            }
        );

        let local_takeover_in_ai = ssh_menu_plan(true, false, true);
        assert_eq!(
            local_takeover_in_ai,
            SshMenuPlan {
                connect: false,
                select: true,
                disconnect: true,
            }
        );

        let remote_normal = ssh_menu_plan(false, true, false);
        assert_eq!(
            remote_normal,
            SshMenuPlan {
                connect: true,
                select: false,
                disconnect: false,
            }
        );

        let remote_in_ai = ssh_menu_plan(true, true, false);
        assert!(remote_in_ai.is_empty());

        let remote_takeover_in_ai = ssh_menu_plan(true, true, true);
        assert_eq!(
            remote_takeover_in_ai,
            SshMenuPlan {
                connect: false,
                select: false,
                disconnect: true,
            }
        );
    }

    #[test]
    fn 未上报时右键弹本地菜单() {
        let mode = TermMode::empty();
        assert!(allows_local_menu(mode, false, false, false));
        assert!(allows_local_menu(mode, true, false, false));
    }

    #[test]
    fn 上报模式下只有_shift_能弹() {
        for mode in [
            TermMode::MOUSE_REPORT_CLICK,
            TermMode::MOUSE_DRAG,
            TermMode::MOUSE_MOTION,
        ] {
            assert!(!allows_local_menu(mode, false, false, false), "{mode:?}");
            assert!(allows_local_menu(mode, true, false, false), "{mode:?}");
            assert!(!allows_local_menu(mode, false, true, false), "{mode:?}");
            assert!(!allows_local_menu(mode, false, false, true), "{mode:?}");
        }
    }

    #[test]
    fn 标记跳转把目标行滚到视口顶部() {
        assert_eq!(scroll_delta_to_top(-100, 0, 500), 100);
        assert_eq!(scroll_delta_to_top(-100, 100, 500), 0);
        assert_eq!(scroll_delta_to_top(-100, 300, 500), -200);
    }

    #[test]
    fn 屏幕内的标记也照样滚() {
        assert_eq!(scroll_delta_to_top(5, 0, 500), 0);
        assert_eq!(scroll_delta_to_top(5, 42, 500), -42);
    }

    #[test]
    fn 退出后的回车过了宽限期才算重启() {
        let dead = Instant::now();
        assert!(!enter_restarts(b"\r", None, dead));
        assert!(!enter_restarts(b"\r", Some(dead), dead));
        assert!(!enter_restarts(
            b"\r",
            Some(dead),
            dead + Duration::from_millis(499)
        ));
        assert!(enter_restarts(
            b"\r",
            Some(dead),
            dead + RESTART_ENTER_GRACE
        ));
        assert!(enter_restarts(
            b"\r",
            Some(dead),
            dead + Duration::from_secs(30)
        ));
        let later = dead + Duration::from_secs(1);
        assert!(!enter_restarts(b"a", Some(dead), later));
        assert!(!enter_restarts(b"ls\r", Some(dead), later));
        assert!(!enter_restarts(b"\x1b[13;28;13;1;16;1_", Some(dead), later));
        assert!(!enter_restarts(b"\r", Some(later), dead));
    }

    #[test]
    fn 退出码的显示形态() {
        assert_eq!(format_exit_code(1), "1");
        assert_eq!(format_exit_code(130), "130");
        assert_eq!(format_exit_code(0xC000_013A), "3221225786 (0xC000013A)");
        assert!(exit_message(Some(2)).contains('2'));
        assert_eq!(exit_message(Some(0)), t("paneGroup", "shellExited"));
        assert_eq!(exit_message(None), t("paneGroup", "shellExited"));
    }

    #[test]
    fn 清除缓冲按场合分三档() {
        use ClearBufferPlan as P;
        assert_eq!(
            clear_buffer_plan(true, true, false, false, ShellKind::Pwsh),
            P::LocalAll
        );
        assert_eq!(
            clear_buffer_plan(false, true, false, false, ShellKind::Pwsh),
            P::ScrollbackOnly
        );
        assert_eq!(
            clear_buffer_plan(false, false, true, true, ShellKind::Bash),
            P::ScrollbackOnly
        );
        for shell in [
            ShellKind::Pwsh,
            ShellKind::WindowsPowerShell,
            ShellKind::Bash,
            ShellKind::Zsh,
            ShellKind::Fish,
            ShellKind::Nu,
            ShellKind::Wsl,
        ] {
            assert_eq!(
                clear_buffer_plan(false, false, false, false, shell),
                P::ShellRedraw,
                "{shell:?}"
            );
        }
        for shell in [ShellKind::Cmd, ShellKind::Unknown] {
            assert_eq!(
                clear_buffer_plan(false, false, false, false, shell),
                P::ScrollbackOnly,
                "{shell:?}"
            );
        }
        assert_eq!(
            clear_buffer_plan(false, false, false, true, ShellKind::Cmd),
            P::ShellRedraw
        );
    }

    #[test]
    fn shell_按可执行文件认_认不出再看名字() {
        let shell = |name: &str, command: &str| ShellConfig {
            name: name.into(),
            command: command.into(),
            args: None,
        };
        let shells = [
            shell("我的终端", r"C:\Windows\System32\cmd.exe"),
            shell("PS7", r"C:\Program Files\PowerShell\7\pwsh.exe"),
            shell("bash", "/opt/custom/sh-wrapper"),
        ];
        assert_eq!(shell_kind_of(&shells, "我的终端"), ShellKind::Cmd);
        assert_eq!(shell_kind_of(&shells, "PS7"), ShellKind::Pwsh);
        assert_eq!(shell_kind_of(&shells, "bash"), ShellKind::Bash);
        assert_eq!(shell_kind_of(&shells, "zsh"), ShellKind::Zsh);
        assert_eq!(shell_kind_of(&[], "神秘 shell"), ShellKind::Unknown);
    }

    #[test]
    fn 保存缓冲的建议文件名() {
        let at = chrono::NaiveDate::from_ymd_opt(2026, 11, 8)
            .unwrap()
            .and_hms_opt(9, 5, 3)
            .unwrap();
        assert_eq!(buffer_file_name(at), "mini-term-20261108-090503.txt");
    }

    #[test]
    fn 悬停提示文案带上平台的修饰键() {
        let modifier = if cfg!(target_os = "macos") {
            "⌘"
        } else {
            "Ctrl"
        };
        let open = link_hover_hint_label(FileLinkKind::Open);
        let reveal = link_hover_hint_label(FileLinkKind::Reveal);
        for label in [&open, &reveal] {
            assert!(label.starts_with(modifier), "{label}");
            assert!(!label.contains('{'), "占位符要替换掉: {label}");
        }
        assert_ne!(open, reveal, "打开所在位置的提示要说清楚");
    }

    #[test]
    fn 目标偏移钳在历史长度内() {
        assert_eq!(scroll_delta_to_top(-900, 0, 100), 100);
        assert_eq!(scroll_delta_to_top(-900, 0, 0), 0);
        assert_eq!(scroll_delta_to_top(-900, 0, -3), 0);
    }
}
