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
use mt_app_core::shell_link::{
    self, Feed, FeedAction, LinkPhase, PromptEvent, SessionEnd, ShellLink, ShellPort,
};
use mt_app_core::ssh_takeover::{self, Admission, BaseExit, FirstScreen, TakeoverState};
use mt_config::SshConnection;
use mt_i18n::{t, tr};
use mt_remote::{
    PromptReply, ShellEnd, ShellExit, ShellOpenError, ShellOpenErrorKind, ShellSession,
    TerminalPrompt,
};
use mt_terminal::alacritty_terminal::term::TermMode;
use mt_terminal::alacritty_terminal::vte::ansi::Handler as _;
use mt_terminal::{TakeoverSnapshot, TermSize, TerminalEmulator};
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
    Waiting {
        timer: Option<AbortOnDrop>,
    },
    Active {
        snapshot: Option<Box<TakeoverSnapshot>>,
    },
}

pub(super) enum DeferredExit {
    Pty(Option<u32>),
    Shell { notice: String, code: Option<u32> },
}

enum TakeoverEnd {
    Ended {
        notice: String,
        lost: Option<String>,
    },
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

    /// 按链路代数认「还在等首屏」的那一条接管。
    ///
    /// 等首屏的计时器与接管切换跑在后台线程上,与界面线程上的 Ctrl+C / 「断开 SSH」/
    /// 新一次「SSH 连接」并发:只看 `takeover.is_some()` 的话,旧计时器 / 旧切换会落到
    /// 作罢之后新建的那一条接管上。
    fn waiting_takeover(&self, id: u64) -> bool {
        self.takeover.as_ref().is_some_and(|takeover| {
            takeover.slot.id == id && matches!(takeover.stage, TakeoverStage::Waiting { .. })
        })
    }

    fn waiting_takeover_mut(&mut self, id: u64) -> Option<&mut Takeover> {
        self.takeover.as_mut().filter(|takeover| {
            takeover.slot.id == id && matches!(takeover.stage, TakeoverStage::Waiting { .. })
        })
    }

    /// 一次接管切换作罢时基底闸该回到的状态 —— 取**此刻**的真实状态,不是切换前记下的那个:
    /// 另一条接管已经接上 → 关着;本地 PTY 或还在跑的内置 SSH 基底 → 放行;内置 SSH 基底
    /// 已经结束 → 关着(那是它收场时自己关的闸,回滚不能把它重新打开)。
    fn base_gate_at_rest(&self) -> GateState {
        if matches!(
            self.takeover,
            Some(Takeover {
                stage: TakeoverStage::Active { .. },
                ..
            })
        ) {
            return GateState::Drop;
        }
        match &self.base {
            SessionBase::Pty(_) => GateState::Pass,
            SessionBase::Shell(slot) if !slot.closed && slot.link.phase() == LinkPhase::Running => {
                GateState::Pass
            }
            SessionBase::Shell(_) => GateState::Drop,
        }
    }
}

/// 接管切换成功后起建连要的料(切换在锁里做完,建连在锁外起)。
struct TakeoverLaunch {
    conn: SshConnection,
    request: mt_remote::ShellRequest,
    gate: Arc<OutputGate>,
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

    pub(super) fn apply_feed(
        self: &Arc<Self>,
        role: LinkRole,
        bytes: &[u8],
        feed: Feed<PromptReply>,
    ) {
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
        let (id, message) = {
            let mut inner = self.inner.lock();
            let Some(slot) = inner.slot_mut(role) else {
                return;
            };
            slot.task = None;
            drop(slot.link.end());
            slot.gate.set(GateState::Drop);
            (slot.id, cancelled_message(&slot.target))
        };
        match role {
            LinkRole::Base => self.fail_base_link(&message),
            LinkRole::Overlay => self.finish_takeover(id, TakeoverEnd::Cancelled(message)),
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
                self.finish_takeover(id, end);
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
                self.finish_takeover(id, TakeoverEnd::Ended { notice, lost });
            }
        }
    }

    /// 右键「SSH 连接」（内置客户端）：在基底上叠一条内置 SSH 会话。
    pub fn request_takeover(self: &Arc<Self>, conn: SshConnection) -> Result<(), Admission> {
        let id = {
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
            id
        };
        self.poll_first_screen(id);
        Ok(())
    }

    /// 等首屏:能接就接,不能就过一会儿再看(计时器回调也走这里)。`id` 是这条接管的链路代数,
    /// 只认它 —— 作罢之后新建的接管有自己的计时器。
    fn poll_first_screen(self: &Arc<Self>, id: u64) {
        let step = {
            let inner = self.inner.lock();
            if !inner.waiting_takeover(id) {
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
            FirstScreen::Ready => self.begin_takeover(id),
            FirstScreen::Abandon => {
                let mut inner = self.inner.lock();
                if inner.waiting_takeover(id) {
                    inner.release_waiting_timer();
                    inner.drop_takeover();
                }
            }
            FirstScreen::Wait(delay) => {
                let weak = Arc::downgrade(self);
                let timer = AbortOnDrop::new(runtime_handle().spawn(async move {
                    tokio::time::sleep(delay).await;
                    if let Some(session) = weak.upgrade() {
                        session.poll_first_screen(id);
                    }
                }));
                let mut inner = self.inner.lock();
                if let Some(Takeover {
                    stage: TakeoverStage::Waiting { timer: slot },
                    ..
                }) = inner.waiting_takeover_mut(id)
                {
                    // 旧的多半就是正在回调的这一个:放开句柄,不在运行中的任务里中止自己
                    if let Some(old) = slot.as_mut() {
                        old.release();
                    }
                    *slot = Some(timer);
                }
            }
        }
    }

    /// 接管开始:基底关闸 → 收掉基底留下的应答 / 标题 → 拍快照 → 换行 + 「正在连接」→ 起建连。
    ///
    /// 改造前这一整段在 GPUI 主线程上一口气跑完;现在它跑在等首屏计时器的后台线程上,
    /// 关闸与收应答又必须在会话锁外做(收应答要往基底回写,自己要加锁)。这期间界面线程上
    /// 可能按了 Ctrl+C / 点了「断开 SSH」(等首屏期间都是直接作罢这条接管),基底也可能恰好
    /// 退出,甚至已经开始了新的一次「SSH 连接」。所以分成两段:
    ///
    /// 1. [`Self::quiesce_base_for_takeover`](锁外):核对、关闸、收应答;
    /// 2. [`Self::switch_to_takeover`](一段锁里做完):**按链路代数重新核对**,对上了才拍快照、
    ///    切到「已接管」、上「正在连接」那一行;没对上就按此刻的真实状态还原基底闸,屏幕一个
    ///    字节都不动。
    ///
    /// 两段之间没有这次核对的话,接管作罢后基底闸停在丢弃、emulator 停在接管态、快照丢失,
    /// 这个终端从此不再显示输出。
    fn begin_takeover(self: &Arc<Self>, id: u64) {
        if !self.quiesce_base_for_takeover(id) {
            return;
        }
        let Some(launch) = self.switch_to_takeover(id) else {
            return;
        };
        let sink = self.output_sink(false);
        let task = spawn_link(
            Arc::downgrade(self),
            id,
            launch.conn,
            launch.request,
            sink.callback(launch.gate),
        );
        {
            let mut inner = self.inner.lock();
            // 建连是在锁外起的:那期间这条接管已经收场的话,任务随句柄丢弃而中止
            if let Some(takeover) = inner.takeover.as_mut()
                && takeover.slot.id == id
            {
                takeover.slot.task = Some(task);
            }
        }
        self.notify_redraw(RedrawKind::Immediate);
    }

    /// 接管切换的前半段(锁外):核对还在等首屏 → 收掉等首屏的计时器 → 基底关闸 → 收应答。
    ///
    /// 返回 `false` = 这条接管已经不在等首屏了,什么都没动。
    fn quiesce_base_for_takeover(self: &Arc<Self>, id: u64) -> bool {
        {
            let mut inner = self.inner.lock();
            if !inner.waiting_takeover(id) {
                return false;
            }
            inner.release_waiting_timer();
        }
        // 返回时没有在途的基底输出(它在闸锁里推进)。C 批的约定:先停转发,再 begin_takeover
        self.base_gate.set(GateState::Drop);
        // 此刻路由仍是「等首屏」:基底留下的应答照给基底,标题记下来
        self.drain_term_events();
        true
    }

    /// 接管切换的后半段,整段在会话锁里:按链路代数重新核对 → 拍快照、切到「已接管」、上
    /// 「正在连接」那一行。没对上(前半段之后被作罢 / 被换成了新的一条)就还原基底闸,返回 `None`。
    fn switch_to_takeover(&self, id: u64) -> Option<TakeoverLaunch> {
        let mut inner = self.inner.lock();
        let saved_title = inner.osc_title.clone();
        let at_rest = inner.base_gate_at_rest();
        let Some(takeover) = inner.waiting_takeover_mut(id) else {
            self.base_gate.set(at_rest);
            return None;
        };
        // 前半段关的闸可能被一次并发作罢的回滚重新打开过:在锁里再关一次
        self.base_gate.set(GateState::Drop);
        let snapshot = self.emulator.begin_takeover();
        // 本地 shell 那半行输入不该跟远端敲的拼在一起认 AI 命令
        self.ai.perception().pane_closed(self.pty_id);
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
        let notice = shell_link::connecting_notice(&takeover.slot.target);
        let launch = TakeoverLaunch {
            conn: takeover.conn.clone(),
            request: mt_remote::login_shell_request(rows, cols),
            gate: takeover.slot.gate.clone(),
        };
        // 光标还停在本地提示符后面:先换行(C 批的约定)。在锁里上屏 —— 出了锁这条接管就可能
        // 已经收场、屏幕已经还原,再写就写进了本地屏幕
        self.show(b"\r\n");
        self.show(notice.as_bytes());
        Some(launch)
    }

    /// 接管收场:关叠加层的闸 → 收掉远端留下的应答 / 标题 → 收场那一行进远端屏 → 本地提示符
    /// 接在远端内容后面(不清屏,见 `TerminalEmulator::end_takeover`)、还原模式位与标题
    /// → 基底开闸 → 「SSH 已连接」归还 → 补报挂起的基底退出 → 提示。`id` 是要收的那条接管的
    /// 链路代数。
    ///
    /// 取走接管与还原屏幕、开闸在**同一段锁里**做完:收场路径(远端退出 / 建连失败 / 取消 /
    /// 「断开 SSH」)分别跑在后台与界面线程上,出了锁再还原的话,中间那一下新开的「SSH 连接」
    /// 会把远端屏幕当快照拍走,基底闸也会在它接管期间被打开。
    fn finish_takeover(self: &Arc<Self>, id: u64, end: TakeoverEnd) {
        {
            let inner = self.inner.lock();
            let Some(takeover) = inner.takeover.as_ref().filter(|t| t.slot.id == id) else {
                return;
            };
            takeover.slot.gate.set(GateState::Drop);
        }
        // 叠加层此时已结束,路由把应答丢掉 —— 绝不能落到基底上
        self.drain_term_events();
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
        let mut takeover = {
            let mut inner = self.inner.lock();
            // 锁外那段时间里,另一条收场路径可能已经收过这一条(之后甚至开了新的一条)
            let Some(mut takeover) = inner.takeover.take_if(|t| t.slot.id == id) else {
                return;
            };
            let undocked = inner.undocked_size.take();
            if let TakeoverStage::Active { snapshot } = &mut takeover.stage
                && let Some(snapshot) = snapshot.take()
            {
                // 远端断在全屏程序里(vim / tmux):先退出备用屏,收场那一行才留得下来
                if self.emulator.mode().contains(TermMode::ALT_SCREEN) {
                    self.show(b"\x1b[?1049l");
                }
                // 收场那一行接在远端内容末尾,断开后留在屏上、本地提示符紧跟其后
                self.show_line(&line);
                // 旁边的 SSH 面板随会话一起收起:先回到没有面板的尺寸,本地屏幕原样还回去
                if let Some((rows, cols)) = undocked {
                    self.emulator
                        .resize(TermSize::new(cols as usize, rows as usize));
                }
                self.emulator.end_takeover(*snapshot);
                // 标题还原成接管前的:经 Term 设,之后 `set_options` 重发的也是它
                let saved = takeover.saved_title.take();
                self.emulator.with_term_mut(|term| term.set_title(saved));
                self.base_gate.set(GateState::Pass);
                // 远端会话里认出来的 AI 状态随会话一起作废,monitor 下一轮落回本地 shell 的样子
                self.ai.perception().pane_closed(self.pty_id);
            }
            takeover
        };
        // 还原时 Term 发出的标题 / 应答:路由已回到基底
        self.drain_term_events();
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
        let (id, notice) = {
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
            (takeover.slot.id, notice)
        };
        self.finish_takeover(id, TakeoverEnd::Disconnected(notice));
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
                let _ = self
                    .signal
                    .unbounded_send(SessionSignal::SshConnected(next));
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
    use crate::terminal_session::{SessionConfig, SessionStart};
    use mt_terminal::TerminalPalette;

    /// 基底停在「起 PTY 中」的会话。准入对它放行、等首屏对它一直是 Wait,所以接管会稳稳停在
    /// 等首屏 —— 不起进程、不联网,接管切换的两段之间想插什么就插什么。启动预案阻塞到
    /// `release` 被丢弃为止,随后以失败收场。
    struct Harness {
        session: Arc<TerminalSession>,
        _release: std::sync::mpsc::Sender<()>,
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            self.session.shutdown();
        }
    }

    fn starting_session(pty_id: u32) -> Harness {
        let (release, released) = std::sync::mpsc::channel::<()>();
        let (session, _events) = TerminalSession::start(SessionConfig {
            pty_id,
            start: SessionStart::Pty(Box::new(move || {
                let _ = released.recv();
                Err("test: launch released".into())
            })),
            user_env: Vec::new(),
            scrollback: 100,
            remote: false,
            palette: TerminalPalette::default(),
            osc52_write: false,
            osc52_read: false,
            ai: AiBridge::for_git_test(std::env::temp_dir()),
        });
        // 本地屏幕:一行提示符 + 开着 bracketed paste。接管开始会把模式位复位、收场再还原,
        // 拿它判断 emulator 有没有进过接管态
        session.show(b"\x1b[?2004hlocal $ ");
        Harness {
            session,
            _release: release,
        }
    }

    fn conn() -> SshConnection {
        SshConnection {
            id: "c1".into(),
            name: "test".into(),
            host: "127.0.0.1".into(),
            port: 22,
            user: "u".into(),
            password: None,
            identity_file: None,
            group: None,
            use_system_ssh: false,
            extra: serde_json::Map::new(),
        }
    }

    fn takeover_id(session: &TerminalSession) -> u64 {
        session
            .inner
            .lock()
            .takeover
            .as_ref()
            .map(|t| t.slot.id)
            .expect("应当有一条接管")
    }

    fn local_modes_intact(session: &TerminalSession) -> bool {
        session.emulator.mode().contains(TermMode::BRACKETED_PASTE)
    }

    /// 复现 begin_takeover 的竞态:等首屏判定可以接管、前半段已经关了基底闸,这时界面线程上
    /// 按了 Ctrl+C 作罢。后半段必须核对出接管已经不在、把基底闸还原,emulator 一个字节都不动
    /// —— 否则基底闸停在丢弃、emulator 停在接管态,这个终端从此不再显示输出。
    #[test]
    fn 两段切换之间被_ctrl_c_作罢时还原基底闸且不动屏幕() {
        let h = starting_session(9101);
        let s = &h.session;
        s.request_takeover(conn()).expect("起 PTY 中的基底允许接管");
        let id = takeover_id(s);

        assert!(s.quiesce_base_for_takeover(id));
        assert_eq!(s.base_gate.state(), GateState::Drop);
        let generation = s.emulator.generation();
        let screen = s.emulator.buffer_text();

        // 界面线程上的 Ctrl+C:等首屏期间直接作罢这条接管
        s.write(b"\x03");
        assert!(!s.in_ssh_takeover());

        assert!(s.switch_to_takeover(id).is_none());
        assert_eq!(
            s.base_gate.state(),
            GateState::Pass,
            "基底闸必须还原,否则终端从此没有输出"
        );
        assert!(local_modes_intact(s), "emulator 不该进过接管态");
        assert_eq!(s.emulator.generation(), generation, "屏幕不该被碰过");
        assert_eq!(s.emulator.buffer_text(), screen);
    }

    /// 同一个窗口里,作罢之后又开了新的一次「SSH 连接」:旧那次切换的后半段、旧计时器的回调
    /// 都只认自己的链路代数,不能把新接管提前切成「已接管」。
    #[test]
    fn 作罢后换成新接管时旧切换与旧计时器都不碰新接管() {
        let h = starting_session(9102);
        let s = &h.session;
        s.request_takeover(conn()).expect("准入");
        let old = takeover_id(s);
        assert!(s.quiesce_base_for_takeover(old));
        s.disconnect_takeover();
        s.request_takeover(conn()).expect("作罢之后可以再接");
        let new = takeover_id(s);
        assert_ne!(old, new);
        let generation = s.emulator.generation();

        assert!(s.switch_to_takeover(old).is_none());
        s.poll_first_screen(old);
        s.begin_takeover(old);

        assert!(s.inner.lock().waiting_takeover(new), "新接管原样停在等首屏");
        assert_eq!(s.base_gate.state(), GateState::Pass);
        assert!(local_modes_intact(s));
        assert_eq!(s.emulator.generation(), generation);
    }

    /// 正常路径:切换成功 → 快照在手、基底闸关着、「正在连接」上屏;收场只认自己的链路代数,
    /// 对上了才还原本地屏幕、模式位并开闸。
    #[test]
    fn 切换成功后只有对上代数的收场才还原屏幕并开闸() {
        let h = starting_session(9103);
        let s = &h.session;
        s.request_takeover(conn()).expect("准入");
        let id = takeover_id(s);

        assert!(s.quiesce_base_for_takeover(id));
        let launch = s.switch_to_takeover(id).expect("还在等首屏,切换应当成功");
        drop(launch); // 不起建连:这里只验切换本身
        assert_eq!(s.base_gate.state(), GateState::Drop);
        assert!(!local_modes_intact(s), "远端从基线模式位起步");
        assert!(s.emulator.buffer_text().contains("Connecting to"));
        assert!(matches!(
            s.inner.lock().takeover.as_ref().map(|t| &t.stage),
            Some(TakeoverStage::Active { snapshot: Some(_) })
        ));

        s.finish_takeover(id + 1000, TakeoverEnd::Disconnected("stale".into()));
        assert!(s.in_ssh_takeover(), "代数对不上的收场什么都不动");
        assert_eq!(s.base_gate.state(), GateState::Drop);

        s.finish_takeover(
            id,
            TakeoverEnd::Disconnected("Connection to h closed.".into()),
        );
        assert!(!s.in_ssh_takeover());
        assert_eq!(s.base_gate.state(), GateState::Pass);
        assert!(local_modes_intact(s), "收场还原本地模式位");
        // 断开不清屏:远端会话的内容留在屏上,本地提示符紧跟在收场那一行下面
        let visible = s.emulator.visible_lines();
        let closed = visible
            .iter()
            .position(|line| line == "Connection to h closed.")
            .unwrap_or_else(|| panic!("收场那一行应当留在屏上: {visible:?}"));
        assert!(
            visible[closed - 1].starts_with("Connecting to"),
            "{visible:?}"
        );
        assert!(visible[closed + 1].starts_with("local $"), "{visible:?}");
        // 视口让过之后,读光标行(认 AI 命令的行快照)仍读到提示符那一行
        assert!(
            s.current_line()
                .is_some_and(|line| line.starts_with("local $")),
            "{:?}",
            s.current_line()
        );
    }

    /// 远端断在全屏程序里(vim / tmux 开着就掉线):备用屏退掉,断开原因照样留在屏上,
    /// 本地提示符接在它下面。
    #[test]
    fn 断在全屏程序里时收场那一行也留在屏上() {
        let h = starting_session(9104);
        let s = &h.session;
        s.request_takeover(conn()).expect("准入");
        let id = takeover_id(s);
        assert!(s.quiesce_base_for_takeover(id));
        drop(s.switch_to_takeover(id).expect("还在等首屏"));
        s.show(b"root@h:~# vim\r\n\x1b[?1049h\x1b[2J\x1b[H~ VIM");

        s.finish_takeover(id, TakeoverEnd::Disconnected("Connection reset".into()));
        let visible = s.emulator.visible_lines();
        let at = |text: &str| visible.iter().position(|line| line.starts_with(text));
        let lost = at("Connection reset").unwrap_or_else(|| panic!("{visible:?}"));
        assert_eq!(visible[lost - 1], "root@h:~# vim", "{visible:?}");
        assert!(visible[lost + 1].starts_with("local $"), "{visible:?}");
        assert_eq!(at("~ VIM"), None, "{visible:?}");
    }

    /// 右侧开着文件面板:会话期间终端窄一截,本地 PTY 却一直按「面板收起后」的尺寸;收场时
    /// grid 先回到那个尺寸再还原 —— 本地屏幕没跟着窄过,长行不折、提示符还在原来那一行。
    #[test]
    fn 旁边开着文件面板时收场回到没有面板的尺寸() {
        let h = starting_session(9105);
        let s = &h.session;
        let full = s.emulator.term_size();
        let (rows, cols) = (full.screen_lines as u16, full.columns as u16);
        let long = "x".repeat(full.columns - 4);
        s.show(format!("\r\n{long}\r\nlocal $ ").as_bytes());
        s.request_takeover(conn()).expect("准入");
        let id = takeover_id(s);
        assert!(s.quiesce_base_for_takeover(id));
        drop(s.switch_to_takeover(id).expect("还在等首屏"));

        assert!(s.set_undocked_size(Some((rows, cols))));
        assert!(!s.set_undocked_size(Some((rows, cols))), "没变就不用再下");
        s.emulator
            .resize(TermSize::new(full.columns / 2, full.screen_lines));
        assert_eq!(s.inner.lock().base_size(rows, cols / 2), (rows, cols));

        s.finish_takeover(id, TakeoverEnd::Disconnected("closed".into()));
        assert_eq!(s.emulator.term_size(), full);
        let visible = s.emulator.visible_lines();
        assert!(visible.iter().any(|line| line == "closed"), "{visible:?}");
        assert!(
            s.current_line()
                .is_some_and(|line| line.starts_with("local $")),
            "{:?}",
            s.current_line()
        );
        assert!(
            s.emulator.buffer_text().lines().any(|line| line == long),
            "本地的长行不该被折断"
        );
        assert_eq!(
            s.inner.lock().base_size(rows, cols / 2),
            (rows, cols / 2),
            "会话收场之后基底照旧跟着终端走"
        );
    }

    /// 反复看到 `done` 成立为止;超时把屏幕一起报出来。
    #[cfg(windows)]
    fn wait_until(s: &TerminalSession, what: &str, done: impl Fn(&[String]) -> bool) {
        let deadline = Instant::now() + std::time::Duration::from_secs(20);
        loop {
            let visible = s.emulator.visible_lines();
            if done(&visible) {
                return;
            }
            assert!(Instant::now() < deadline, "等不到「{what}」: {visible:#?}");
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
    }

    /// 真 ConPTY + 真 PowerShell:会话期间文件面板把终端挤窄、又拖宽过一次,断开之后在本地敲命令,
    /// 回显与输出落在该在的行上。ConPTY 按绝对行号画,它的屏幕与 grid 只要各自重排过一次,这里就会
    /// 叠行 / 错行。
    ///
    /// 接管停在「正在连接」(对端只收不答),不碰 known_hosts。`MT_SMOKE_CONPTY_DIR` 指到含
    /// `portable-conpty` 的目录就用便携 ConPTY 跑。
    #[cfg(windows)]
    #[test]
    fn 文件面板开合之后本地提示符还在原来那一行() {
        if let Some(dir) = std::env::var_os("MT_SMOKE_CONPTY_DIR") {
            println!("{:?}", mt_pty::conpty::initialize(dir.as_ref()));
        }
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let (rows, cols) = (24u16, 110u16);
        let (session, _events) = TerminalSession::start(SessionConfig {
            pty_id: 9106,
            start: SessionStart::Pty(Box::new(move || {
                Ok(crate::terminal_session::PreparedLaunch {
                    spec: mt_pty::PtySpawn {
                        program: "powershell.exe".into(),
                        args: vec!["-NoLogo".into(), "-NoProfile".into()],
                        cwd: Some("C:\\".into()),
                        env: Vec::new(),
                        rows,
                        cols,
                    },
                    ssh_password: None,
                    resume_cwd: None,
                })
            })),
            user_env: Vec::new(),
            scrollback: 1000,
            remote: false,
            palette: TerminalPalette::default(),
            osc52_write: false,
            osc52_read: false,
            ai: AiBridge::for_git_test(std::env::temp_dir()),
        });
        let h = Harness {
            session,
            _release: std::sync::mpsc::channel().0,
        };
        let s = &h.session;
        let resize = |cols: u16| {
            s.emulator
                .resize(TermSize::new(cols as usize, rows as usize));
            s.apply_pty_resize(rows, cols);
        };
        resize(cols);
        let last = |lines: &[String]| {
            lines
                .iter()
                .rfind(|line| !line.is_empty())
                .cloned()
                .unwrap_or_default()
        };
        let at_prompt = |lines: &[String]| last(lines).trim_end() == "PS C:\\>";
        wait_until(s, "首个提示符", at_prompt);
        // 顶满一屏还有回看,其中有比窄终端宽的长行:拖窄再拖宽最容易出岔子的样子
        s.write(b"1..40 | % { \"$_ \" + 'x' * 90 }; 'local' + '-done'\r");
        wait_until(s, "本地输出", |lines| {
            at_prompt(lines) && lines.iter().any(|line| line == "local-done")
        });
        let before = s.emulator.buffer_text();

        let mut target = conn();
        target.port = silent.local_addr().unwrap().port();
        s.request_takeover(target).expect("准入");
        wait_until(s, "接管开始", |lines| {
            lines.iter().any(|line| line.starts_with("Connecting to"))
        });
        s.set_undocked_size(Some((rows, cols)));
        resize(60);
        s.show(b"remote one\r\nremote two\r\n");
        resize(75);
        std::thread::sleep(std::time::Duration::from_millis(300));
        s.disconnect_takeover();
        assert_eq!(s.emulator.term_size().columns, cols as usize);
        assert!(!s.set_undocked_size(None), "收场时已经撤掉了");
        // 拖动时排着的那次 resize 这时才到点:按终端此刻的尺寸下
        s.apply_pty_resize(rows, cols);
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(
            s.emulator
                .buffer_text()
                .contains(before.trim_end().rsplit_once('\n').unwrap().0),
            "本地屏幕原样还回来了"
        );

        s.write(b"'after' + '-ssh'\r");
        wait_until(s, "断开后的命令", |lines| {
            at_prompt(lines) && lines.iter().any(|line| line == "after-ssh")
        });
        let visible = s.emulator.visible_lines();
        let typed = visible
            .iter()
            .position(|line| line == "PS C:\\> 'after' + '-ssh'")
            .unwrap_or_else(|| panic!("敲的那一行被别的内容盖了: {visible:#?}"));
        assert!(
            visible[typed - 1].contains("cancelled"),
            "提示符紧跟在收场那一行下面: {visible:#?}"
        );
        assert_eq!(visible[typed + 1], "after-ssh", "{visible:#?}");
        assert_eq!(visible[typed + 2].trim_end(), "PS C:\\>", "{visible:#?}");
        assert!(
            s.current_line()
                .is_some_and(|line| line.trim_end() == "PS C:\\>"),
            "{:?}",
            s.current_line()
        );
    }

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
