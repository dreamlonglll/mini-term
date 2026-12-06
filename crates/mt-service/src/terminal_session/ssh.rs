//! `TerminalSession` 的内置 SSH 链路与右键「SSH 连接」接管层（无 GPUI 依赖）。
//!
//! 链路驱动任务与等首屏轮询全部跑在共享 tokio 运行时上，与 GUI 窗口生命周期完全解耦。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Instant;

use futures::channel::{mpsc, oneshot};
use mt_app_core::ai::AiBridge;
use mt_app_core::output_gate::{GateState, OutputGate};
use mt_app_core::quick_ssh::{QuickSshOutcome, QuickSshTracker};
use mt_app_core::shell_link::{self, Feed, FeedAction, LinkPhase, PromptEvent, SessionEnd, ShellLink, ShellPort};
use mt_app_core::ssh_takeover::{self, Admission, BaseExit, FirstScreen, TakeoverState};
use mt_config::SshConnection;
use mt_i18n::{t, tr};
use mt_remote::{
    PromptReply, ShellEnd, ShellExit, ShellOpenError, ShellOpenErrorKind, ShellSession,
    TerminalPrompt,
};
use mt_terminal::alacritty_terminal::vte::ansi::Handler as _;
use mt_terminal::{TakeoverSnapshot, TerminalEmulator};
use parking_lot::Mutex;

use crate::notify::ToastKind;

use super::{
    AbortOnDrop, RedrawKind, SessionBase, SessionEvent, SessionInner, SessionSignal,
    TerminalSession, runtime_handle,
};

/// `mt-ssh` 的 `ShellSession` 在 `mt-app-core` 一侧的适配器。
pub(super) struct RemoteShell(pub(super) ShellSession);

impl ShellPort for RemoteShell {
    fn write(&self, bytes: &[u8]) -> Result<(), String> {
        self.0.write(bytes)
    }

    fn resize(&self, rows: u16, cols: u16) -> Result<bool, String> {
        self.0.resize(cols, rows)
    }
}

/// 一条内置 SSH 链路连同它的输出闸与后台任务（基底或接管层）。
pub(super) struct LinkSlot {
    pub(super) id: u64,
    pub(super) link: ShellLink<RemoteShell, PromptReply>,
    pub(super) gate: Arc<OutputGate>,
    pub(super) task: Option<AbortOnDrop>,
    pub(super) target: String,
    pub(super) host: String,
    pub(super) closed: bool,
}

impl LinkSlot {
    pub(super) fn new(
        id: u64,
        conn: &SshConnection,
        rows: u16,
        cols: u16,
        gate: Arc<OutputGate>,
    ) -> Self {
        Self {
            id,
            link: ShellLink::new(rows, cols),
            gate,
            task: None,
            target: mt_remote::terminal_target(conn),
            host: mt_remote::terminal_host(conn),
            closed: false,
        }
    }

    fn release_task(&mut self) {
        if let Some(task) = self.task.as_mut() {
            task.release();
        }
        self.task = None;
    }

    pub(super) fn close(&mut self) {
        self.task = None;
        drop(self.link.end());
        self.gate.set(GateState::Drop);
        self.closed = true;
    }
}

impl Drop for LinkSlot {
    fn drop(&mut self) {
        self.gate.set(GateState::Drop);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LinkRole {
    Base,
    Overlay,
}

pub(super) struct Takeover {
    pub(super) conn_name: String,
    pub(super) conn: SshConnection,
    pub(super) stage: TakeoverStage,
    pub(super) slot: LinkSlot,
    pub(super) saved_title: Option<String>,
    pub(super) base_exit: Option<DeferredExit>,
}

pub(super) enum TakeoverStage {
    Waiting { timer: Option<AbortOnDrop> },
    Active { snapshot: Option<Box<TakeoverSnapshot>> },
}

pub(super) enum DeferredExit {
    Pty(Option<u32>),
    Shell { notice: String, code: Option<u32> },
}

enum TakeoverEnd {
    Ended { notice: String, lost: Option<String> },
    Failed(String),
    Cancelled(String),
    Disconnected(String),
}

impl SessionInner {
    pub(super) fn takeover_state(&self) -> Option<TakeoverState> {
        self.takeover.as_ref().map(|takeover| match takeover.stage {
            TakeoverStage::Waiting { .. } => TakeoverState::Waiting,
            TakeoverStage::Active { .. } if takeover.slot.link.phase() == LinkPhase::Running => {
                TakeoverState::Running
            }
            TakeoverStage::Active { .. } => TakeoverState::Connecting,
        })
    }

    fn slot_mut(&mut self, role: LinkRole) -> Option<&mut LinkSlot> {
        match role {
            LinkRole::Base => match &mut self.base {
                SessionBase::Shell(slot) => Some(slot),
                SessionBase::Pty(_) => None,
            },
            LinkRole::Overlay => self.takeover.as_mut().map(|takeover| &mut takeover.slot),
        }
    }

    fn role_of(&self, id: u64) -> Option<LinkRole> {
        if let SessionBase::Shell(slot) = &self.base
            && slot.id == id
            && !slot.closed
        {
            return Some(LinkRole::Base);
        }
        self.takeover
            .as_ref()
            .filter(|takeover| {
                takeover.slot.id == id && matches!(takeover.stage, TakeoverStage::Active { .. })
            })
            .map(|_| LinkRole::Overlay)
    }

    fn take_link_id(&mut self) -> u64 {
        let id = self.next_link_id;
        self.next_link_id += 1;
        id
    }

    fn drop_takeover(&mut self) {
        if let Some(mut takeover) = self.takeover.take() {
            takeover.slot.close();
        }
    }

    fn release_waiting_timer(&mut self) {
        if let Some(Takeover {
            stage: TakeoverStage::Waiting { timer },
            ..
        }) = self.takeover.as_mut()
            && let Some(t) = timer.as_mut()
        {
            t.release();
        }
        if let Some(Takeover {
            stage: TakeoverStage::Waiting { timer },
            ..
        }) = self.takeover.as_mut()
        {
            *timer = None;
        }
    }
}

impl TerminalSession {
    pub(super) fn output_sink(&self, with_quick_ssh: bool) -> OutputSink {
        OutputSink {
            pty_id: self.pty_id,
            emulator: self.emulator.clone(),
            ai: self.ai.clone(),
            signal: self.signal_tx.clone(),
            quick_ssh: with_quick_ssh
                .then(|| (self.quick_ssh.clone(), self.quick_ssh_watching.clone())),
        }
    }

    pub(super) fn show(&self, bytes: &[u8]) {
        self.emulator.advance(bytes);
        let _ = self.signal_tx.unbounded_send(SessionSignal::Output);
    }

    pub(super) fn show_line(&self, text: &str) {
        let mid_line = self
            .emulator
            .with_term(|term| term.grid().cursor.point.column.0 > 0);
        if mid_line {
            self.show(b"\r\n");
        }
        self.show(text.as_bytes());
    }

    pub(super) fn write_overlay(self: &Arc<Self>, bytes: &[u8]) {
        let (waiting, feed) = {
            let mut inner = self.inner.lock();
            let Some(takeover) = inner.takeover.as_mut() else {
                return;
            };
            let waiting = matches!(takeover.stage, TakeoverStage::Waiting { .. });
            let feed = takeover.slot.link.feed(bytes);
            if waiting && feed.action == FeedAction::Cancel {
                inner.drop_takeover();
            }
            (waiting, feed)
        };
        if waiting {
            if feed.action == FeedAction::Cancel {
                self.emit(SessionEvent::TakeoverToast {
                    kind: ToastKind::Info,
                    message: t("terminal", "sshConnectCancelled").into(),
                });
                self.notify_redraw(RedrawKind::Immediate);
            }
            return;
        }
        self.apply_feed(LinkRole::Overlay, bytes, feed);
    }

    pub(super) fn apply_feed(self: &Arc<Self>, role: LinkRole, bytes: &[u8], feed: Feed<PromptReply>) {
        if !feed.show.is_empty() {
            self.show(&feed.show);
        }
        if let Some(answer) = feed.answer {
            let line = answer.line.map(|mut line| std::mem::take(&mut *line));
            answer.reply.answer(line);
        }
        match feed.action {
            FeedAction::Consumed | FeedAction::Dropped => {}
            FeedAction::Forward => {
                self.observe_user_write(bytes);
                self.write_link(role, bytes);
            }
            FeedAction::Cancel => self.cancel_link(role),
        }
    }

    fn write_link(&self, role: LinkRole, bytes: &[u8]) {
        let mut inner = self.inner.lock();
        if let Some(slot) = inner.slot_mut(role)
            && let Err(err) = slot.link.write(bytes)
        {
            tracing::warn!("[pane {}] 写 SSH 会话失败: {err}", self.pty_id);
        }
    }

    pub(super) fn report_base_exit(&self, exit: DeferredExit) -> bool {
        let mut inner = self.inner.lock();
        match ssh_takeover::route(inner.takeover_state()).base_exit {
            BaseExit::Report => {}
            BaseExit::CancelTakeover => inner.drop_takeover(),
            BaseExit::Defer => {
                if let Some(takeover) = inner.takeover.as_mut() {
                    takeover.base_exit.get_or_insert(exit);
                }
                return false;
            }
        }
        drop(inner);
        self.apply_base_exit(exit);
        true
    }

    fn apply_base_exit(&self, exit: DeferredExit) {
        let code = match exit {
            DeferredExit::Pty(code) => code,
            DeferredExit::Shell { notice, code } => {
                self.show_line(&notice);
                code
            }
        };
        self.emit_exit(code);
    }

    fn cancel_link(self: &Arc<Self>, role: LinkRole) {
        let message = {
            let mut inner = self.inner.lock();
            let Some(slot) = inner.slot_mut(role) else {
                return;
            };
            slot.task = None;
            drop(slot.link.end());
            slot.gate.set(GateState::Drop);
            cancelled_message(&slot.target)
        };
        match role {
            LinkRole::Base => self.fail_base_link(&message),
            LinkRole::Overlay => self.finish_takeover(TakeoverEnd::Cancelled(message)),
        }
    }

    fn fail_base_link(&self, message: &str) {
        self.show_line(&shell_link::error_notice(message));
        self.inner.lock().settle_spawn_waiters(false);
        self.emit_exit(None);
    }

    fn on_link_prompt(&self, id: u64, prompt: TerminalPrompt) {
        let show = {
            let mut inner = self.inner.lock();
            let Some(role) = inner.role_of(id) else {
                return;
            };
            let event = match prompt {
                TerminalPrompt::Notice(text) => PromptEvent::Notice(text),
                TerminalPrompt::ReadLine {
                    prompt,
                    echo,
                    reply,
                } => PromptEvent::ReadLine {
                    prompt,
                    echo,
                    reply,
                },
            };
            let Some(slot) = inner.slot_mut(role) else {
                return;
            };
            slot.link.prompt(event)
        };
        if !show.is_empty() {
            self.show(&show);
        }
    }

    fn on_link_opened(
        self: &Arc<Self>,
        id: u64,
        result: Result<ShellSession, ShellOpenError>,
    ) -> bool {
        let role = {
            let inner = self.inner.lock();
            inner.role_of(id)
        };
        let Some(role) = role else {
            return false;
        };
        let error = match result {
            Ok(session) => return self.link_opened(role, session),
            Err(error) => error,
        };
        tracing::warn!(
            "[pane {}] SSH 建连没成({:?}): {}",
            self.pty_id,
            error.kind,
            error.message
        );
        {
            let mut inner = self.inner.lock();
            if let Some(slot) = inner.slot_mut(role) {
                slot.release_task();
                drop(slot.link.end());
                slot.gate.set(GateState::Drop);
            }
        }
        match role {
            LinkRole::Base => self.fail_base_link(&error.message),
            LinkRole::Overlay => {
                let end = if user_cancelled(error.kind) {
                    TakeoverEnd::Cancelled(error.message)
                } else {
                    TakeoverEnd::Failed(error.message)
                };
                self.finish_takeover(end);
            }
        }
        false
    }

    fn link_opened(self: &Arc<Self>, role: LinkRole, session: ShellSession) -> bool {
        let (opened, overlay_name) = {
            let mut inner = self.inner.lock();
            let Some(slot) = inner.slot_mut(role) else {
                return false;
            };
            let opened = match slot.link.opened(RemoteShell(session)) {
                Ok(opened) => opened,
                Err(session) => {
                    drop(session);
                    return false;
                }
            };
            slot.gate.set(GateState::Pass);
            let overlay_name = match role {
                LinkRole::Base => {
                    inner.base_ready_at = Some(Instant::now());
                    inner.settle_spawn_waiters(true);
                    None
                }
                LinkRole::Overlay => inner.takeover.as_ref().map(|t| t.conn_name.clone()),
            };
            (opened, overlay_name)
        };

        match opened.resized {
            Some(Ok(true)) => self.ai.perception().note_resize(self.pty_id),
            Some(Err(err)) => tracing::warn!("[pane {}] SSH resize 失败: {err}", self.pty_id),
            Some(Ok(false)) | None => {}
        }
        if !opened.typeahead.is_empty() {
            self.observe_user_write(&opened.typeahead);
            self.write_link(role, &opened.typeahead);
        }
        if let Some(conn_name) = overlay_name {
            self.emit(SessionEvent::SshConnected(Some(conn_name)));
        }
        self.notify_redraw(RedrawKind::Immediate);
        true
    }

    fn on_link_exit(self: &Arc<Self>, id: u64, exit: ShellExit) {
        let (role, notice, code, end) = {
            let mut inner = self.inner.lock();
            let Some(role) = inner.role_of(id) else {
                return;
            };
            let Some(slot) = inner.slot_mut(role) else {
                return;
            };
            slot.release_task();
            drop(slot.link.end());
            slot.gate.set(GateState::Drop);
            let end = session_end(&exit);
            let notice = shell_link::end_notice(&slot.host, &end);
            let code = exit_code(&exit);
            (role, notice, code, end)
        };
        match role {
            LinkRole::Base => {
                self.report_base_exit(DeferredExit::Shell { notice, code });
            }
            LinkRole::Overlay => {
                let lost = match end {
                    SessionEnd::Lost(reason) => Some(reason),
                    SessionEnd::Closed => None,
                };
                self.finish_takeover(TakeoverEnd::Ended { notice, lost });
            }
        }
    }

    /// 右键「SSH 连接」（内置客户端）：在基底上叠一条内置 SSH 会话。
    pub fn request_takeover(self: &Arc<Self>, conn: SshConnection) -> Result<(), Admission> {
        {
            let mut inner = self.inner.lock();
            match ssh_takeover::admit(inner.base_state(), inner.takeover.is_some()) {
                Admission::Wait => {}
                refused => return Err(refused),
            }
            let size = self.emulator.term_size();
            let id = inner.take_link_id();
            let gate = Arc::new(OutputGate::new(GateState::Hold));
            let slot = LinkSlot::new(
                id,
                &conn,
                size.screen_lines as u16,
                size.columns as u16,
                gate,
            );
            let conn_name = if conn.name.trim().is_empty() {
                conn.host.clone()
            } else {
                conn.name.clone()
            };
            inner.takeover = Some(Takeover {
                conn_name,
                conn,
                stage: TakeoverStage::Waiting { timer: None },
                slot,
                saved_title: None,
                base_exit: None,
            });
        }
        self.poll_first_screen();
        Ok(())
    }

    fn poll_first_screen(self: &Arc<Self>) {
        let step = {
            let inner = self.inner.lock();
            if !matches!(
                inner.takeover,
                Some(Takeover {
                    stage: TakeoverStage::Waiting { .. },
                    ..
                })
            ) {
                return;
            }
            let prompt_drawn = self
                .emulator
                .with_term(|term| term.grid().cursor.point.column.0 > 0);
            ssh_takeover::first_screen_step(
                Instant::now(),
                inner.base_state(),
                inner.base_ready_at,
                inner.last_output_at,
                prompt_drawn,
            )
        };
        match step {
            FirstScreen::Ready => {
                self.inner.lock().release_waiting_timer();
                self.begin_takeover();
            }
            FirstScreen::Abandon => {
                let mut inner = self.inner.lock();
                inner.release_waiting_timer();
                inner.drop_takeover();
            }
            FirstScreen::Wait(delay) => {
                let weak = Arc::downgrade(self);
                let timer = AbortOnDrop::new(runtime_handle().spawn(async move {
                    tokio::time::sleep(delay).await;
                    if let Some(session) = weak.upgrade() {
                        session.poll_first_screen();
                    }
                }));
                let mut inner = self.inner.lock();
                if let Some(Takeover {
                    stage: TakeoverStage::Waiting { timer: slot },
                    ..
                }) = inner.takeover.as_mut()
                {
                    if let Some(old) = slot.as_mut() {
                        old.release();
                    }
                    *slot = Some(timer);
                }
            }
        }
    }

    fn begin_takeover(self: &Arc<Self>) {
        if self.inner.lock().takeover.is_none() {
            return;
        }
        self.base_gate.set(GateState::Drop);
        self.drain_term_events();
        let snapshot = self.emulator.begin_takeover();
        self.ai.perception().pane_closed(self.pty_id);
        let sink = self.output_sink(false);

        let (id, conn, request, gate, notice) = {
            let mut inner = self.inner.lock();
            let saved_title = inner.osc_title.clone();
            let Some(takeover) = inner.takeover.as_mut() else {
                return;
            };
            takeover.saved_title = saved_title;
            takeover.stage = TakeoverStage::Active {
                snapshot: Some(Box::new(snapshot)),
            };
            let size = self.emulator.term_size();
            let (rows, cols) = takeover
                .slot
                .link
                .request_size()
                .unwrap_or((size.screen_lines as u16, size.columns as u16));
            let request = mt_remote::login_shell_request(rows, cols);
            let notice = shell_link::connecting_notice(&takeover.slot.target);
            (
                takeover.slot.id,
                takeover.conn.clone(),
                request,
                takeover.slot.gate.clone(),
                notice,
            )
        };

        self.show(b"\r\n");
        self.show(notice.as_bytes());
        let task = spawn_link(Arc::downgrade(self), id, conn, request, sink.callback(gate));
        if let Some(takeover) = self.inner.lock().takeover.as_mut() {
            takeover.slot.task = Some(task);
        }
        self.notify_redraw(RedrawKind::Immediate);
    }

    fn finish_takeover(self: &Arc<Self>, end: TakeoverEnd) {
        {
            let inner = self.inner.lock();
            let Some(takeover) = inner.takeover.as_ref() else {
                return;
            };
            takeover.slot.gate.set(GateState::Drop);
        }
        self.drain_term_events();
        let Some(mut takeover) = self.inner.lock().takeover.take() else {
            return;
        };
        let snapshot = match &mut takeover.stage {
            TakeoverStage::Active { snapshot } => snapshot.take(),
            TakeoverStage::Waiting { .. } => None,
        };
        let (line, toast) = match end {
            TakeoverEnd::Ended { notice, lost } => (
                notice,
                lost.map(|reason| {
                    let message = tr!("terminal", "sshConnectionLost", detail = reason);
                    (ToastKind::Error, message)
                }),
            ),
            TakeoverEnd::Failed(message) => {
                let toast = tr!("terminal", "sshConnectFailed", detail = message.as_str());
                (
                    shell_link::error_notice(&message),
                    Some((ToastKind::Error, toast)),
                )
            }
            TakeoverEnd::Cancelled(message) => (
                shell_link::error_notice(&message),
                Some((
                    ToastKind::Info,
                    t("terminal", "sshConnectCancelled").to_string(),
                )),
            ),
            TakeoverEnd::Disconnected(notice) => (notice, None),
        };
        if let Some(snapshot) = snapshot {
            self.show_line(&line);
            self.emulator.end_takeover(*snapshot);
            let saved = takeover.saved_title.take();
            self.emulator.with_term_mut(|term| term.set_title(saved));
            self.drain_term_events();
            self.base_gate.set(GateState::Pass);
            self.ai.perception().pane_closed(self.pty_id);
        }
        let quick = self.quick_ssh.lock().connected_name().map(str::to_string);
        self.emit(SessionEvent::SshConnected(quick));
        let base_exit = takeover.base_exit.take();
        drop(takeover);
        if let Some(exit) = base_exit {
            self.apply_base_exit(exit);
        }
        if let Some((kind, message)) = toast {
            self.emit(SessionEvent::TakeoverToast { kind, message });
        }
        self.notify_redraw(RedrawKind::Immediate);
    }

    /// 右键「断开 SSH」。
    pub fn disconnect_takeover(self: &Arc<Self>) {
        let notice = {
            let mut inner = self.inner.lock();
            let Some(takeover) = inner.takeover.as_mut() else {
                return;
            };
            if matches!(takeover.stage, TakeoverStage::Waiting { .. }) {
                inner.drop_takeover();
                return;
            }
            let notice = if takeover.slot.link.phase() == LinkPhase::Running {
                shell_link::end_notice(&takeover.slot.host, &SessionEnd::Closed)
            } else {
                shell_link::error_notice(&cancelled_message(&takeover.slot.target))
            };
            takeover.slot.gate.set(GateState::Drop);
            drop(takeover.slot.link.end());
            takeover.slot.task = None;
            notice
        };
        self.finish_takeover(TakeoverEnd::Disconnected(notice));
    }

    /// 应用退出：关掉内置 SSH 会话（基底与接管层），不画、不报。
    pub fn close_ssh_sessions(&self) {
        let mut inner = self.inner.lock();
        if let Some(mut takeover) = inner.takeover.take() {
            takeover.slot.close();
        }
        if let SessionBase::Shell(slot) = &mut inner.base {
            slot.close();
        }
    }
}

fn user_cancelled(kind: ShellOpenErrorKind) -> bool {
    match kind {
        ShellOpenErrorKind::Cancelled => true,
        ShellOpenErrorKind::Config
        | ShellOpenErrorKind::HostKey
        | ShellOpenErrorKind::Auth
        | ShellOpenErrorKind::Network
        | ShellOpenErrorKind::Timeout
        | ShellOpenErrorKind::Channel => false,
    }
}

fn cancelled_message(target: &str) -> String {
    format!("ssh connection to {target} was cancelled")
}

fn session_end(exit: &ShellExit) -> SessionEnd {
    match &exit.reason {
        ShellEnd::Exited | ShellEnd::Closed => SessionEnd::Closed,
        ShellEnd::ConnectionLost(reason) => SessionEnd::Lost(reason.clone()),
    }
}

fn exit_code(exit: &ShellExit) -> Option<u32> {
    match exit.reason {
        ShellEnd::Exited => exit.code,
        ShellEnd::Closed | ShellEnd::ConnectionLost(_) => None,
    }
}

/// 输出回调配料（在本地 PTY reader 线程 / 内置 SSH 输出线程上运行）。
#[derive(Clone)]
pub(super) struct OutputSink {
    pub(super) pty_id: u32,
    pub(super) emulator: Arc<TerminalEmulator>,
    pub(super) ai: AiBridge,
    pub(super) signal: mpsc::UnboundedSender<SessionSignal>,
    pub(super) quick_ssh: Option<(Arc<Mutex<QuickSshTracker>>, Arc<AtomicBool>)>,
}

impl OutputSink {
    pub(super) fn callback(&self, gate: Arc<OutputGate>) -> impl FnMut(&[u8]) + Send + 'static {
        let sink = self.clone();
        move |bytes: &[u8]| {
            gate.run(|| sink.deliver(bytes));
        }
    }

    fn deliver(&self, bytes: &[u8]) {
        let pty_id = self.pty_id;
        self.emulator.advance(bytes);
        for status in self.emulator.drain_program_statuses() {
            self.ai
                .perception()
                .observe_osc_status(pty_id, map_osc_status(status));
        }
        self.ai.perception().observe_output(pty_id, bytes);
        mt_app_core::git::watch::observe_output(pty_id, bytes);
        if let Some((quick_ssh, watching)) = &self.quick_ssh
            && watching.load(Ordering::Relaxed)
        {
            let outcome = quick_ssh.lock().on_output(bytes, Instant::now());
            if let QuickSshOutcome::Changed(next) = outcome {
                if next.is_none() {
                    watching.store(false, Ordering::Relaxed);
                }
                let _ = self.signal.unbounded_send(SessionSignal::SshConnected(next));
            }
        }
        let _ = self.signal.unbounded_send(SessionSignal::Output);
    }
}

fn map_osc_status(status: mt_terminal::ProgramStatus) -> mt_ai::OscStatus {
    let state = match status.state {
        mt_terminal::ProgramState::Idle => mt_ai::OscProgramState::Idle,
        mt_terminal::ProgramState::Working => mt_ai::OscProgramState::Working,
        mt_terminal::ProgramState::Blocked => mt_ai::OscProgramState::Blocked,
        mt_terminal::ProgramState::Done => mt_ai::OscProgramState::Done,
        mt_terminal::ProgramState::Error => mt_ai::OscProgramState::Error,
        mt_terminal::ProgramState::Clear => mt_ai::OscProgramState::Clear,
    };
    let kind = status.kind.map(|k| match k {
        mt_terminal::BlockedKind::Permission => mt_ai::OscBlockedKind::Permission,
        mt_terminal::BlockedKind::Question => mt_ai::OscBlockedKind::Question,
        mt_terminal::BlockedKind::Auth => mt_ai::OscBlockedKind::Auth,
        mt_terminal::BlockedKind::Other => mt_ai::OscBlockedKind::Other,
    });
    mt_ai::OscStatus {
        state,
        kind,
        app: status.app,
        id: status.id,
        msg: status.msg,
    }
}

/// 起一条内置 SSH 链路的后台驱动任务（跑在共享 tokio 运行时上，严格按序：提示 → 建连结果 → 退出）。
pub(super) fn spawn_link<F>(
    weak: Weak<TerminalSession>,
    id: u64,
    conn: SshConnection,
    request: mt_remote::ShellRequest,
    on_output: F,
) -> AbortOnDrop
where
    F: FnMut(&[u8]) + Send + 'static,
{
    let (exit_tx, exit_rx) = oneshot::channel::<ShellExit>();
    let (mut prompts, opening) =
        mt_remote::open_terminal_shell(conn, request, on_output, move |exit| {
            let _ = exit_tx.send(exit);
        });
    let handle = runtime_handle().spawn(async move {
        while let Some(prompt) = prompts.recv().await {
            let Some(session) = weak.upgrade() else {
                return;
            };
            session.on_link_prompt(id, prompt);
        }
        let result = opening.await;
        let Some(session) = weak.upgrade() else {
            return;
        };
        let running = session.on_link_opened(id, result);
        if !running {
            return;
        }
        let Ok(exit) = exit_rx.await else {
            return;
        };
        if let Some(session) = weak.upgrade() {
            session.on_link_exit(id, exit);
        }
    });
    AbortOnDrop::new(handle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 内置_ssh_收场的退出码与说法() {
        let exit = |code, reason| ShellExit {
            code,
            signal: None,
            reason,
        };
        assert_eq!(exit_code(&exit(Some(0), ShellEnd::Exited)), Some(0));
        assert_eq!(exit_code(&exit(Some(3), ShellEnd::Exited)), Some(3));
        assert_eq!(exit_code(&exit(None, ShellEnd::Closed)), None);
        assert_eq!(
            exit_code(&exit(Some(0), ShellEnd::ConnectionLost("x".into()))),
            None
        );
        assert_eq!(
            session_end(&exit(Some(0), ShellEnd::Exited)),
            SessionEnd::Closed
        );
        assert_eq!(
            session_end(&exit(None, ShellEnd::Closed)),
            SessionEnd::Closed
        );
        assert_eq!(
            session_end(&exit(None, ShellEnd::ConnectionLost("Timeout".into()))),
            SessionEnd::Lost("Timeout".into())
        );
        assert_eq!(
            cancelled_message("u@h:22"),
            "ssh connection to u@h:22 was cancelled"
        );
    }
}
