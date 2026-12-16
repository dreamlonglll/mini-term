//! 无 GPUI 的移动端中转引擎、镜像快照、配对链接/二维码几何与启动器纯逻辑。
//!
//! 承载与 GUI 窗口无关的全部移动端中转核心逻辑：
//! - [`RelayEngine`]：封装 [`MobileRelayManager`]、[`HostMirror`]、`last_sent` 内容去重与
//!   `ai_pane_ids` 跨调用状态，通过 [`RelaySignal`] channel 将异步中转信号交回宿主；
//! - [`ordered_projects`] / [`build_snapshot`]：项目树深度优先序与 AI 会话可见性快照组装；
//! - [`relay_http_base`] / [`pair_url`] / [`pane_url`] / [`encode_qr`]：配对链接与二维码排版；
//! - [`launcher_draft_valid`] / [`command_warning`] / [`launcher_subtitle`] / [`upsert_launcher`]：
//!   启动器编辑纯逻辑。
//!
//! # ADR 0002 的边界
//!
//! 启动器的 `command` / `shell` **只在桌面端进程内流转**：发给移动端的 `MobileLauncher`
//! 只有 `id` + `name`（`mt-relay` 的 `send_snapshot` 已经落死），上层不得把命令原文外泄到
//! 日志或失败回执中。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use futures::channel::mpsc::{self, UnboundedReceiver, UnboundedSender};
use mt_app_core::agent_session::{AgentSessionId, InteractionReply, PendingInteraction};
use mt_app_core::ai::AiBridge;
use mt_app_core::tree::{PaneState, PaneStatus};
use mt_config::{AiLauncher, AppConfig, ProjectConfig};
use mt_relay::host::{
    AgentAttachment, ApprovalAction, CommandFailReason, HookSessionId, HostAgentMirror,
    HostStreamChunk, HostStreamCursor, HostStreamDigest, HostStreamNotReady, HostStreamRead,
    HostStreamSnapshot, HostTerminalScreen, MobileGuiDriver, MobileSkillItem, QuestionAnswerItem,
    RelayEvents, RelayHost, RelayProject, TerminalLine, TerminalSpan,
};
use mt_relay::{
    DesktopIdentity, MobileRelayManager, MobileRelayStatusPayload, RenamePanePayload,
    ResumeSessionPayload, StartGuiSessionPayload, StartSessionPayload, SyncPane, SyncProject,
    UploadFailReason, UploadLandError, UploadLanding, UploadReceivedPayload,
};
use mt_terminal::alacritty_terminal::grid::Dimensions as _;
use mt_terminal::alacritty_terminal::term::TermMode;
use mt_terminal::{MirrorRead, TerminalEmulator};
use parking_lot::Mutex;

use crate::agent_session::AgentSessionManager;
use crate::relay_agent;

/// 结构同步的去抖(原版 `mobileSessionSync.ts:101` 的 150ms)。
///
/// **两道闸一个都不能省**(坑 9):store 的变化频率远高于 zustand 的 `subscribe`
/// (终端状态、焦点、布局全在同一个 entity 上)。去掉去抖或内容去重,WebSocket
/// 上就会出现每秒几十条 `SessionsDelta`。
pub const SYNC_DEBOUNCE: Duration = Duration::from_millis(150);

/// 移动端终端视图主屏额外附带的最大回滚历史行数（旧快照路径用）。
pub const MOBILE_TERMINAL_HISTORY_LINES: usize = 120;

/// 移动端流式终端初始 Reset 快照附带的最大回滚历史行数（原生 App 流式路径用）。
pub const MOBILE_STREAM_HISTORY_LINES: usize = 3000;

// ─── 跨线程信号 ───────────────────────────────────────────────

/// tokio 线程送上来的东西。**唯一**的跨线程口。
pub enum RelaySignal {
    /// 连接状态变化(原 `mobile-relay-status`)。
    Status(MobileRelayStatusPayload),
    /// 中转签发的一次性配对码(原 `mobile-relay-pairing-code`)。
    PairingCode(String),
    /// 移动端改会话名(原 `mobile-rename-pane`)。标题已收敛过。
    RenamePane(RenamePanePayload),
    /// 移动端发起新 AI 会话(原 `mobile-start-session`),校验已通过。
    StartSession(StartSessionPayload),
    /// 移动端发起新 PC 原生 GUI AI 会话,校验已通过。
    StartGuiSession(StartGuiSessionPayload),
    /// 移动端恢复历史会话:校验与 cwd 反查已通过。
    ResumeSession(ResumeSessionPayload),
    /// 移动端指令的写穿请求(`RelayHost::write_pty` 的宿主落点)。
    WritePty { pty_id: u32, data: String },
    /// 移动端附件收齐(`RelayEvents::upload_received` 的宿主落点):按 pane 的
    /// 粘贴目标落到目标位置,做完调 `upload_landed` 回执。
    UploadReceived(UploadReceivedPayload),
}

// ─── RelayHost 用的镜像快照 ───────────────────────────────────

/// 宿主按节奏刷新、tokio 线程只读的那一份桌面状态切面。
///
/// `launchers` / `projects` 是低频数据,150ms 的陈旧度可以接受;
/// `live_ptys` 给 `write_pty` 做预检(见 [`HostImpl::write_pty`])。
#[derive(Default)]
pub struct HostMirror {
    pub launchers: Vec<mt_relay::AiLauncher>,
    pub projects: HashMap<String, RelayProject>,
    pub live_ptys: HashSet<u32>,
    /// 活 PTY 的终端模拟器句柄:`bracketed_paste` 拿它**现读** VT 模式位,
    /// 不吃快照的陈旧度(agent 启动那一刻才开 bracketed paste)
    pub emulators: HashMap<u32, Arc<TerminalEmulator>>,
    /// 活跃 AI pane 的 `session_id → pane_id`(仅 `{AiWorking, AiIdle}` 且有活 PTY):
    /// 历史会话列表标「运行中」用
    pub live_sessions: HashMap<String, String>,
    /// 活跃 AI pane 的 `pty_id → ai_session`(回落身份):无 hook 或 Codex resume
    /// 不重报 SessionStart 时,镜像定位仍能精确绑到目标会话文件
    pub pane_sessions: HashMap<u32, HookSessionId>,
}

/// 该 PTY 的终端此刻开没开 bracketed paste —— 与桌面端粘贴(`paste_to_bytes`)
/// 同一判据。镜像里还没有它(刚建的 pane 等下一轮刷新)按没开处理。
/// 句柄先取出再读模式位:不持着镜像锁去等终端锁(reader 线程推进 grid 时持它)。
pub fn bracketed_paste_of(mirror: &Mutex<HostMirror>, pty_id: u32) -> bool {
    let emulator = mirror.lock().emulators.get(&pty_id).cloned();
    emulator.is_some_and(|e| e.mode().contains(TermMode::BRACKETED_PASTE))
}

/// 该 PTY 的终端此刻是否开着应用光标键模式（DECCKM / `APP_CURSOR`）。
pub fn app_cursor_mode_of(mirror: &Mutex<HostMirror>, pty_id: u32) -> bool {
    let emulator = mirror.lock().emulators.get(&pty_id).cloned();
    emulator.is_some_and(|e| e.mode().contains(TermMode::APP_CURSOR))
}

/// 该 PTY 的终端此刻是否开着 win32-input-mode(Windows 本地 ConPTY 发过 `CSI ? 9001h`)——
/// 与桌面键盘(`mt-ui` `TerminalView` 按键编码)同一判据。SSH 接管期间模拟器会关掉它。
pub fn win32_input_mode_of(mirror: &Mutex<HostMirror>, pty_id: u32) -> bool {
    let emulator = mirror.lock().emulators.get(&pty_id).cloned();
    emulator.is_some_and(|e| e.win32_input_mode())
}

/// 移动端应急按键最终写进 PTY 的字节。
///
/// 开着 win32-input-mode 时,conhost 收到过按键记录后就不再冲掉写入末尾的不完整序列:
/// 裸 `ESC` 会挂到下一键(实测 Esc 后接 ↵ 到程序手里成了 `ESC CR`,即 Alt+Enter)。
/// 这类前缀与桌面键盘一样查 [`mt_terminal::held_prefix_record`] 换成按键记录;
/// 输入旁路认得记录(`mt-ai` tracker 把 Esc 记录还原成裸 Esc),打断 / 清行语义不变。
/// 其余键(完整的 CSI / SS3 序列与控制字符)原样放行。
pub fn terminal_key_payload(legacy: String, win32_input: bool) -> String {
    if !win32_input {
        return legacy;
    }
    match mt_terminal::held_prefix_record(legacy.as_bytes()) {
        Some(record) => String::from_utf8_lossy(record).into_owned(),
        None => legacy,
    }
}

/// 从项目的全部 pane 中提取活跃 AI 会话身份映射:
/// - `live_sessions`: `session_id → pane_id`(历史列表标「运行中」)
/// - `pane_sessions`: `pty_id → HookSessionId`(无 hook 或 Codex resume 时的镜像精确绑定回落)
///
/// 只收「`pty_id` 存在且状态在 `{AiWorking, AiIdle}`」的 pane:AI 退出落回 `Idle`
/// (身份仅为重启续接保留)或 PTY 死掉落 `Error` 时,必须立即撤出两张表。
pub fn collect_active_sessions<'a>(
    panes: impl IntoIterator<Item = &'a PaneState>,
    live_sessions: &mut HashMap<String, String>,
    pane_sessions: &mut HashMap<u32, HookSessionId>,
) {
    for pane in panes {
        if pane.is_agent() {
            if let Some(session) = pane.ai_session.as_ref() {
                live_sessions
                    .entry(session.session_id.clone())
                    .or_insert_with(|| pane.id.clone());
            }
            continue;
        }
        if let (Some(pty_id), Some(session)) = (pane.pty_id, pane.ai_session.as_ref())
            && matches!(pane.status, PaneStatus::AiWorking | PaneStatus::AiIdle)
        {
            live_sessions
                .entry(session.session_id.clone())
                .or_insert_with(|| pane.id.clone());
            pane_sessions.insert(
                pty_id,
                HookSessionId {
                    agent: session.agent.clone(),
                    session_id: session.session_id.clone(),
                },
            );
        }
    }
}

/// `mt_config::AiLauncher` → `mt_relay::AiLauncher`。
///
/// 两个**同形但不同 crate** 的类型(mt-relay 刻意不依赖 mt-config,`host.rs:29-32`),
/// 没有 `From` 可用,只能逐字段搬。
pub fn to_relay_launcher(l: &AiLauncher) -> mt_relay::AiLauncher {
    mt_relay::AiLauncher {
        id: l.id.clone(),
        name: l.name.clone(),
        shell: l.shell.clone(),
        command: l.command.clone(),
    }
}

/// `mt_config::ProjectConfig` → `mt_relay::RelayProject`(镜像里的项目切面)。
///
/// 只搬两个字段,但它们**共同决定移动端能不能在该项目发起新会话**
/// (`mt_relay::can_start_session`:远程项目与 WSL 根项目一律置灰)。
pub fn to_relay_project(p: &ProjectConfig) -> RelayProject {
    RelayProject {
        path: p.path.clone(),
        ssh_connection_id: p.ssh_connection_id.clone(),
    }
}

struct HostImpl {
    mirror: Arc<Mutex<HostMirror>>,
    ai: AiBridge,
    agent_manager: Option<Arc<AgentSessionManager>>,
    tx: UnboundedSender<RelaySignal>,
    /// 各 GUI 会话（键是 pane id）挂起卡片的镜像 seq 分配器，跨轮询持有才能让一张卡一个 seq。
    agent_pending_seqs: Mutex<HashMap<String, relay_agent::PendingSeqAllocator>>,
}

impl RelayHost for HostImpl {
    fn launchers(&self) -> Vec<mt_relay::AiLauncher> {
        self.mirror.lock().launchers.clone()
    }

    fn project(&self, project_id: &str) -> Option<RelayProject> {
        self.mirror.lock().projects.get(project_id).cloned()
    }

    /// **预检 + 乐观 Ok**(规格 §1.5.3 的路 A)。
    ///
    /// 先查活 PTY 镜像挡掉「pane 已经没了」这一档,再把请求投进 channel 后返回 `Ok` ——
    /// 回执语义从「已写入 PTY」弱化成「已排队写入」。
    fn write_pty(&self, pty_id: u32, data: String) -> Result<(), String> {
        if !self.mirror.lock().live_ptys.contains(&pty_id) {
            return Err(format!("pty {pty_id} is not live"));
        }
        self.tx
            .unbounded_send(RelaySignal::WritePty { pty_id, data })
            .map_err(|_| "relay pump closed".to_string())
    }

    /// 编码定稿见 [`terminal_key_payload`];模式位在这里(tokio 线程)读,与
    /// [`Self::app_cursor_mode`] 同一时机 —— 只碰镜像里的模拟器 `Arc`,不碰实体。
    fn write_terminal_key(&self, pty_id: u32, legacy: String) -> Result<(), String> {
        let data = terminal_key_payload(legacy, win32_input_mode_of(&self.mirror, pty_id));
        self.write_pty(pty_id, data)
    }

    /// 移动端指令据此决定正文包不包 `ESC[200~ … ESC[201~`。在 tokio 线程上调:
    /// 只碰镜像里的 `Arc` 句柄,不碰实体。
    fn bracketed_paste(&self, pty_id: u32) -> bool {
        bracketed_paste_of(&self.mirror, pty_id)
    }

    fn hook_session(&self, pty_id: u32) -> Option<HookSessionId> {
        self.ai.perception().hooks().session_of(pty_id)
    }

    /// **如实**返回输入检测到的 agent 名(坑 3)。
    fn ai_session_agent(&self, pty_id: u32) -> Option<String> {
        self.ai.perception().tracker().ai_session_agent(pty_id)
    }

    fn ai_session_started_at(&self, pty_id: u32) -> Option<SystemTime> {
        self.ai.perception().tracker().ai_session_started_at(pty_id)
    }

    fn pane_session(&self, pty_id: u32) -> Option<HookSessionId> {
        self.mirror.lock().pane_sessions.get(&pty_id).cloned()
    }

    fn live_session_pane(&self, session_id: &str) -> Option<String> {
        self.mirror.lock().live_sessions.get(session_id).cloned()
    }

    fn terminal_generation(&self, pty_id: u32) -> Option<u64> {
        let emulator = self.mirror.lock().emulators.get(&pty_id).cloned()?;
        Some(emulator.generation())
    }

    fn terminal_screen(&self, pty_id: u32) -> Option<HostTerminalScreen> {
        let emulator = self.mirror.lock().emulators.get(&pty_id).cloned()?;
        let snap = emulator.screen_snapshot(MOBILE_TERMINAL_HISTORY_LINES);
        Some(HostTerminalScreen {
            generation: snap.generation,
            cols: snap.cols,
            rows: snap.rows,
            cursor_row: snap.cursor_row,
            cursor_col: snap.cursor_col,
            cursor_visible: snap.cursor_visible,
            alt_screen: snap.alt_screen,
            lines: snap
                .lines
                .into_iter()
                .map(|line| TerminalLine {
                    wrapped: line.wrapped,
                    spans: line
                        .spans
                        .into_iter()
                        .map(|span| TerminalSpan {
                            text: span.text,
                            fg: span.fg,
                            bg: span.bg,
                            bold: span.bold,
                            dim: span.dim,
                            inverse: span.inverse,
                        })
                        .collect(),
                })
                .collect(),
        })
    }

    fn app_cursor_mode(&self, pty_id: u32) -> bool {
        app_cursor_mode_of(&self.mirror, pty_id)
    }

    fn win32_input_mode(&self, pty_id: u32) -> bool {
        win32_input_mode_of(&self.mirror, pty_id)
    }

    fn terminal_stream_acquire(&self, pty_id: u32) -> bool {
        let Some(emulator) = self.mirror.lock().emulators.get(&pty_id).cloned() else {
            return false;
        };
        emulator.mirror_acquire();
        true
    }

    fn terminal_stream_release(&self, pty_id: u32) {
        if let Some(emulator) = self.mirror.lock().emulators.get(&pty_id).cloned() {
            emulator.mirror_release();
        }
    }

    fn terminal_stream_cursor(&self, pty_id: u32) -> Option<HostStreamCursor> {
        let emulator = self.mirror.lock().emulators.get(&pty_id).cloned()?;
        let c = emulator.mirror_cursor();
        Some(HostStreamCursor {
            epoch: c.epoch,
            seq: c.seq,
        })
    }

    fn terminal_stream_snapshot(
        &self,
        pty_id: u32,
    ) -> Option<Result<HostStreamSnapshot, HostStreamNotReady>> {
        let emulator = self.mirror.lock().emulators.get(&pty_id).cloned()?;
        Some(
            emulator
                .mirror_snapshot(MOBILE_STREAM_HISTORY_LINES)
                .map(|snap| HostStreamSnapshot {
                    epoch: snap.epoch,
                    seq: snap.seq,
                    cols: snap.cols,
                    rows: snap.rows,
                    data: snap.data,
                })
                .map_err(|_| HostStreamNotReady),
        )
    }

    fn terminal_stream_read(
        &self,
        pty_id: u32,
        epoch: u64,
        from_seq: u64,
        max_bytes: usize,
    ) -> HostStreamRead {
        let Some(emulator) = self.mirror.lock().emulators.get(&pty_id).cloned() else {
            return HostStreamRead::NeedReset;
        };
        match emulator.mirror_read(epoch, from_seq, max_bytes) {
            MirrorRead::Data(chunk) => HostStreamRead::Data(HostStreamChunk {
                seq: chunk.seq,
                end_seq: chunk.end_seq,
                bytes: chunk.data,
                sync_release: chunk.sync_release,
            }),
            MirrorRead::UpToDate => HostStreamRead::UpToDate,
            MirrorRead::NeedReset => HostStreamRead::NeedReset,
        }
    }

    fn terminal_stream_digest(&self, pty_id: u32) -> Option<HostStreamDigest> {
        let emulator = self.mirror.lock().emulators.get(&pty_id).cloned()?;
        let d = emulator.mirror_digest()?;
        Some(HostStreamDigest {
            epoch: d.epoch,
            seq: d.seq,
            digest: d.digest,
        })
    }

    fn terminal_scroll(&self, pty_id: u32, lines: i32) -> Result<(), CommandFailReason> {
        let emulator = self
            .mirror
            .lock()
            .emulators
            .get(&pty_id)
            .cloned()
            .ok_or(CommandFailReason::PaneNotFound)?;
        let (mode, cols, rows) =
            emulator.with_term(|term| (*term.mode(), term.columns(), term.screen_lines()));
        let Some(bytes) = mt_terminal::mouse::encode_remote_scroll(mode, cols, rows, lines) else {
            return Ok(());
        };
        let text = String::from_utf8(bytes).map_err(|_| CommandFailReason::WriteFailed)?;
        self.write_pty(pty_id, text)
            .map_err(|_| CommandFailReason::WriteFailed)
    }

    fn gui_drivers(&self) -> Vec<MobileGuiDriver> {
        let Some(mgr) = self.agent_manager.as_ref() else {
            return Vec::new();
        };
        relay_agent::to_mobile_gui_drivers(&mgr.available_drivers())
    }

    fn agent_revision(&self, pane_id: &str) -> Option<u64> {
        let mgr = self.agent_manager.as_ref()?;
        let sid = AgentSessionId::from_tracker_id(pane_id)?;
        let rev = mgr.session_revision(&sid);
        (rev > 0).then_some(rev)
    }

    fn agent_mirror(&self, pane_id: &str) -> Option<HostAgentMirror> {
        let mgr = self.agent_manager.as_ref()?;
        let sid = AgentSessionId::from_tracker_id(pane_id)?;
        let Some(snap) = mgr.snapshot(&sid) else {
            // 会话已关：分配器跟着丢掉
            self.agent_pending_seqs.lock().remove(pane_id);
            return None;
        };
        let revision = mgr.session_revision(&sid);
        let has_older_in_db = snap.has_older_turns;
        let messages = {
            let mut seqs = self.agent_pending_seqs.lock();
            let alloc = seqs.entry(pane_id.to_string()).or_default();
            relay_agent::project_thread_to_mirror_with(&snap, alloc)
        };
        Some(HostAgentMirror {
            revision,
            messages,
            has_older_in_db,
        })
    }

    fn agent_load_older(&self, pane_id: &str) -> bool {
        let Some(mgr) = self.agent_manager.as_ref() else {
            return false;
        };
        let Some(sid) = AgentSessionId::from_tracker_id(pane_id) else {
            return false;
        };
        mgr.load_older_turns(&sid, 200)
            .map(|page| !page.turns.is_empty())
            .unwrap_or(false)
    }

    fn agent_send_command(
        &self,
        pane_id: &str,
        text: String,
        attachments: Vec<AgentAttachment>,
    ) -> Result<(), CommandFailReason> {
        let mgr = self
            .agent_manager
            .as_ref()
            .ok_or(CommandFailReason::NotSupported)?;
        let sid =
            AgentSessionId::from_tracker_id(pane_id).ok_or(CommandFailReason::PaneNotFound)?;
        let submission = relay_agent::build_agent_submission(text, attachments);
        if submission.is_blank() {
            return Err(CommandFailReason::WriteFailed);
        }
        match mgr.send_submission(&sid, submission) {
            crate::agent_session::SubmissionRoute::Dropped => Err(CommandFailReason::PaneNotFound),
            _ => Ok(()),
        }
    }

    fn agent_reply_approval(
        &self,
        pane_id: &str,
        request_id: String,
        action: ApprovalAction,
        reason: Option<String>,
        suggestion_payload: Option<String>,
    ) -> Result<tokio::sync::oneshot::Receiver<Result<(), CommandFailReason>>, CommandFailReason>
    {
        let mgr = self
            .agent_manager
            .as_ref()
            .cloned()
            .ok_or(CommandFailReason::NotSupported)?;
        let sid =
            AgentSessionId::from_tracker_id(pane_id).ok_or(CommandFailReason::PaneNotFound)?;
        let snap = mgr.snapshot(&sid).ok_or(CommandFailReason::PaneNotFound)?;
        let is_pending_approval = snap.pending_interactions.iter().any(|p| {
            matches!(
                p,
                PendingInteraction::ToolApproval { request_id: rid, .. }
                | PendingInteraction::PlanApproval { request_id: rid, .. }
                if rid == &request_id
            )
        });
        if !is_pending_approval {
            return Err(CommandFailReason::InteractionNotPending);
        }
        let decision =
            relay_agent::translate_approval_decision(action, reason, suggestion_payload)?;
        let reply = InteractionReply::Approval {
            request_id,
            decision,
        };
        let ack_rx = mgr.reply_interaction_with_ack(&sid, reply);
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let mapped = match ack_rx.await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(_)) | Err(_) => Err(CommandFailReason::WriteFailed),
            };
            let _ = tx.send(mapped);
        });
        Ok(rx)
    }

    fn agent_answer_questions(
        &self,
        pane_id: &str,
        request_id: String,
        answers: Vec<QuestionAnswerItem>,
    ) -> Result<tokio::sync::oneshot::Receiver<Result<(), CommandFailReason>>, CommandFailReason>
    {
        let mgr = self
            .agent_manager
            .as_ref()
            .cloned()
            .ok_or(CommandFailReason::NotSupported)?;
        let sid =
            AgentSessionId::from_tracker_id(pane_id).ok_or(CommandFailReason::PaneNotFound)?;
        let snap = mgr.snapshot(&sid).ok_or(CommandFailReason::PaneNotFound)?;
        let reply = relay_agent::build_question_reply(&snap, &request_id, &answers)?;
        let ack_rx = mgr.reply_interaction_with_ack(&sid, reply);
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let mapped = match ack_rx.await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(_)) | Err(_) => Err(CommandFailReason::WriteFailed),
            };
            let _ = tx.send(mapped);
        });
        Ok(rx)
    }

    fn agent_interrupt(&self, pane_id: &str) -> Result<(), CommandFailReason> {
        let mgr = self
            .agent_manager
            .as_ref()
            .ok_or(CommandFailReason::NotSupported)?;
        let sid =
            AgentSessionId::from_tracker_id(pane_id).ok_or(CommandFailReason::PaneNotFound)?;
        if !mgr.session_exists(&sid) {
            return Err(CommandFailReason::PaneNotFound);
        }
        mgr.interrupt(&sid);
        Ok(())
    }

    fn agent_project_skills(&self, pane_id: &str) -> Option<(String, Vec<MobileSkillItem>)> {
        let mgr = self.agent_manager.as_ref()?;
        let sid = AgentSessionId::from_tracker_id(pane_id)?;
        let snap = mgr.snapshot(&sid)?;
        relay_agent::agent_skills_payload(&snap)
    }
}

struct EventsImpl {
    tx: UnboundedSender<RelaySignal>,
}

impl RelayEvents for EventsImpl {
    fn status_changed(&self, status: MobileRelayStatusPayload) {
        let _ = self.tx.unbounded_send(RelaySignal::Status(status));
    }
    fn pairing_code(&self, code: String) {
        let _ = self.tx.unbounded_send(RelaySignal::PairingCode(code));
    }
    fn rename_pane(&self, payload: RenamePanePayload) {
        let _ = self.tx.unbounded_send(RelaySignal::RenamePane(payload));
    }
    fn start_session(&self, payload: StartSessionPayload) {
        let _ = self.tx.unbounded_send(RelaySignal::StartSession(payload));
    }
    fn start_gui_session(&self, payload: StartGuiSessionPayload) {
        let _ = self
            .tx
            .unbounded_send(RelaySignal::StartGuiSession(payload));
    }
    fn resume_session(&self, payload: ResumeSessionPayload) {
        let _ = self.tx.unbounded_send(RelaySignal::ResumeSession(payload));
    }
    /// 粘贴目标要读 store(宿主线程),落盘要移文件 / 跨网络上传:一律交宿主,稍后回执。
    /// 泵已关(应用退出中)当场报失败,不让这份附件卡在「落盘中」。
    fn upload_received(&self, payload: UploadReceivedPayload) -> UploadLanding {
        match self.tx.unbounded_send(RelaySignal::UploadReceived(payload)) {
            Ok(()) => UploadLanding::Deferred,
            Err(_) => UploadLanding::Failed(UploadLandError {
                reason: UploadFailReason::WriteFailed,
                detail: None,
            }),
        }
    }
}

/// 构造 [`MobileRelayManager`]:优先复用 [`mt_remote::shared_runtime_handle`] 的进程级
/// 共享 tokio 运行时,避免与远程 SSH / 托管 Git 各建一套线程池;共享运行时不可用时优雅
/// 回落到 `mt-relay` 自持运行时。
pub fn build_relay_manager(
    host: Arc<dyn RelayHost>,
    events: Arc<dyn RelayEvents>,
) -> Arc<MobileRelayManager> {
    match mt_remote::shared_runtime_handle() {
        Ok(handle) => Arc::new(MobileRelayManager::with_runtime(host, events, handle)),
        Err(err) => {
            tracing::warn!("[mobile-relay] 共享 tokio 运行时不可用,回落到自持运行时: {err}");
            Arc::new(MobileRelayManager::new(host, events))
        }
    }
}

/// 无 GPUI 的移动端中转引擎:持有 `MobileRelayManager`、跨线程 `HostMirror` 以及
/// 快照去重状态机(`last_sent` + `ai_pane_ids`),可供 GUI 壳或无头宿主直接驱动。
pub struct RelayEngine {
    manager: Arc<MobileRelayManager>,
    mirror: Arc<Mutex<HostMirror>>,
    /// 上一次发出去的快照(内容去重的第二道闸)。
    last_sent: Option<Vec<SnapProject>>,
    /// 「曾是 AI 会话」的 pane 集合,跨调用保留(坑 10)。
    ai_pane_ids: HashSet<String>,
}

impl RelayEngine {
    /// 构建引擎与跨线程信号接收端（不含 GUI 会话管理器，供纯终端单测用）。
    pub fn new(ai: AiBridge, upload_dir: PathBuf) -> (Self, UnboundedReceiver<RelaySignal>) {
        Self::with_agent_manager(ai, None, upload_dir)
    }

    /// 构建引擎并注入 [`AgentSessionManager`]，使 PC 原生 GUI 会话支持手机端实时对话与审批闭环。
    pub fn with_agent_manager(
        ai: AiBridge,
        agent_manager: Option<Arc<AgentSessionManager>>,
        upload_dir: PathBuf,
    ) -> (Self, UnboundedReceiver<RelaySignal>) {
        let (tx, rx) = mpsc::unbounded::<RelaySignal>();
        let mirror = Arc::new(Mutex::new(HostMirror::default()));
        let host: Arc<dyn RelayHost> = Arc::new(HostImpl {
            mirror: mirror.clone(),
            ai,
            agent_manager,
            tx: tx.clone(),
            agent_pending_seqs: Mutex::new(HashMap::new()),
        });
        let events: Arc<dyn RelayEvents> = Arc::new(EventsImpl { tx });
        let manager = build_relay_manager(host, events);
        manager.set_upload_dir(upload_dir);
        let engine = Self {
            manager,
            mirror,
            last_sent: None,
            ai_pane_ids: HashSet::new(),
        };
        (engine, rx)
    }

    pub fn manager(&self) -> Arc<MobileRelayManager> {
        self.manager.clone()
    }

    /// 整体替换 [`HostMirror`],供 tokio 线程只读。
    pub fn replace_mirror(&self, mirror: HostMirror) {
        *self.mirror.lock() = mirror;
    }

    /// 组装一次结构快照,内容去重后推给 `mt-relay`。返回本次是否实际推送。
    pub fn sync_snapshot(
        &mut self,
        ordered: &[ProjectFacet],
        panes: &HashMap<String, Vec<PaneFacet>>,
    ) -> bool {
        let snapshot = build_snapshot(ordered, panes, &mut self.ai_pane_ids);
        if self.last_sent.as_ref() == Some(&snapshot) {
            return false;
        }
        self.last_sent = Some(snapshot.clone());
        self.manager
            .update_sessions(snapshot.into_iter().map(SyncProject::from).collect());
        true
    }

    /// 应用连接端点与本机身份并重建连接。
    pub fn apply_connection(&self, url: &str, key: &str, desktop_id: String, desktop_name: &str) {
        let identity = DesktopIdentity {
            id: desktop_id,
            name: effective_desktop_name(desktop_name),
        };
        self.manager.apply(url, key, identity);
    }

    /// 通知中转重发启动器与可用 GUI 驱动名单。
    pub fn launchers_changed(&self) {
        self.manager.launchers_changed();
    }

    /// 唤醒正在订阅指定 GUI 会话的实时推送任务。
    pub fn kick_agent_mirror(&self, pane_id: &str) {
        self.manager.kick_agent_mirror(pane_id);
    }
}

// ─── 快照组装(纯数据,可测) ─────────────────────────────────

/// 项目在快照里需要的最小切面。
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectFacet {
    pub id: String,
    pub name: String,
    pub path: String,
    pub ssh_connection_id: Option<String>,
    /// 祖先分组名链(根→父),顶层项目为空。
    pub group_path: Vec<String>,
}

/// pane 在快照里需要的最小切面。
#[derive(Clone, Debug, PartialEq)]
pub struct PaneFacet {
    pub id: String,
    /// `customTitle ?? shellName`(`mobileSessionSync.ts:65`)。
    pub title: String,
    pub status: PaneStatus,
    pub pty_id: Option<u32>,
    /// 桌面端黄灯(`PaneState.attention`:提问待答/等待授权),透传给移动端
    pub attention: bool,
    /// 累计完成次数,原生移动端据此发「任务完成」通知
    pub done_seq: u64,
    /// 会话宿主种类: `Some("agent")` = PC 原生 GUI 会话;`None` = 终端会话
    pub session_kind: Option<String>,
    /// GUI 会话底层驱动键名(`"claude"` | `"codex"` | `"agy"`)
    pub driver: Option<String>,
}

/// 组装好的一条 pane。**自带 `PartialEq`**:内容去重直接比结构。
#[derive(Clone, Debug, PartialEq)]
pub struct SnapPane {
    pub pane_id: String,
    pub title: String,
    pub status: String,
    pub pty_id: Option<u32>,
    /// 进 `PartialEq` 才能让黄灯变化触发内容去重后的重发
    pub needs_attention: bool,
    /// 同上:完成计数变化也得打破去重
    pub done_seq: u64,
    pub session_kind: Option<String>,
    pub driver: Option<String>,
}

/// 组装好的一条项目。
#[derive(Clone, Debug, PartialEq)]
pub struct SnapProject {
    pub project_id: String,
    pub name: String,
    /// 项目根路径:后端镜像订阅据此定位会话记录文件,**不转发给移动端**。
    pub path: String,
    pub ssh_connection_id: Option<String>,
    pub group_path: Vec<String>,
    pub panes: Vec<SnapPane>,
}

impl From<SnapProject> for SyncProject {
    fn from(p: SnapProject) -> Self {
        SyncProject {
            project_id: p.project_id,
            name: p.name,
            path: p.path,
            ssh_connection_id: p.ssh_connection_id,
            group_path: p.group_path,
            panes: p
                .panes
                .into_iter()
                .map(|x| SyncPane {
                    pane_id: x.pane_id,
                    title: x.title,
                    status: x.status,
                    pty_id: x.pty_id,
                    needs_attention: x.needs_attention,
                    done_seq: x.done_seq,
                    session_kind: x.session_kind,
                    driver: x.driver,
                })
                .collect(),
        }
    }
}

/// 按**项目树的深度优先序**列出全部项目并带上祖先分组名链。
///
/// - 递归 `config.project_tree`,遇分组就把组名压进 `group_path` 继续下钻;
/// - 已见过的项目 id 跳过(去重);
/// - **不在树里的项目**(异常配置兜底)按 `config.projects` 顺序追加到顶层,
///   `group_path` 为空;
/// - **折叠态不下发** —— 折叠是桌面侧栏的视图状态,移动端要的是完整清单。
pub fn ordered_projects(config: &AppConfig) -> Vec<ProjectFacet> {
    fn walk(
        items: &[mt_config::ProjectTreeItem],
        group_path: &[String],
        config: &AppConfig,
        seen: &mut HashSet<String>,
        out: &mut Vec<ProjectFacet>,
    ) {
        for item in items {
            match item {
                mt_config::ProjectTreeItem::Group(group) => {
                    let mut next = group_path.to_vec();
                    next.push(group.name.clone());
                    walk(&group.children, &next, config, seen, out);
                }
                mt_config::ProjectTreeItem::ProjectId(id) => {
                    let Some(project) = config.projects.iter().find(|p| &p.id == id) else {
                        continue;
                    };
                    if !seen.insert(project.id.clone()) {
                        continue;
                    }
                    out.push(ProjectFacet {
                        id: project.id.clone(),
                        name: project.name.clone(),
                        path: project.path.clone(),
                        ssh_connection_id: project.ssh_connection_id.clone(),
                        group_path: group_path.to_vec(),
                    });
                }
            }
        }
    }

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    if let Some(tree) = config.project_tree.as_ref() {
        walk(tree, &[], config, &mut seen, &mut out);
    }
    for project in &config.projects {
        if seen.contains(&project.id) {
            continue;
        }
        out.push(ProjectFacet {
            id: project.id.clone(),
            name: project.name.clone(),
            path: project.path.clone(),
            ssh_connection_id: project.ssh_connection_id.clone(),
            group_path: Vec::new(),
        });
    }
    out
}

/// 组装一次结构快照。逐条照抄 `mobileSessionSync.ts:47-82` 的可见性规则:
///
/// - **项目上报全集**;裁剪只作用于 `panes`;
/// - **pane 只有 AI 会话中的进快照**:`ai-working` / `ai-idle`,外加
///   「**曾是 AI 会话且现处 error 态**」的 pane。裸 shell 一律不出现。
///
/// `ai_pane_ids` 是**跨调用状态**(坑 10),每轮重算后整体替换。
pub fn build_snapshot(
    projects: &[ProjectFacet],
    panes: &HashMap<String, Vec<PaneFacet>>,
    ai_pane_ids: &mut HashSet<String>,
) -> Vec<SnapProject> {
    let mut next_ai: HashSet<String> = HashSet::new();
    let mut out = Vec::with_capacity(projects.len());
    for project in projects {
        let mut snap_panes = Vec::new();
        for pane in panes.get(&project.id).map(Vec::as_slice).unwrap_or(&[]) {
            let is_agent_gui = pane.session_kind.as_deref() == Some("agent");
            let is_ai =
                is_agent_gui || matches!(pane.status, PaneStatus::AiWorking | PaneStatus::AiIdle);
            let is_ai_error = pane.status == PaneStatus::Error && ai_pane_ids.contains(&pane.id);
            if !is_ai && !is_ai_error {
                continue;
            }
            next_ai.insert(pane.id.clone());
            // PC 原生 GUI 会话冷态(Detached → PaneStatus::Idle)在线上统一映射为 "ai-idle",
            // 供手机端直接展示待机态并随时发消息唤醒
            let wire_status = if is_agent_gui && pane.status == PaneStatus::Idle {
                PaneStatus::AiIdle.as_str()
            } else {
                pane.status.as_str()
            };
            snap_panes.push(SnapPane {
                pane_id: pane.id.clone(),
                title: pane.title.clone(),
                status: wire_status.to_string(),
                pty_id: pane.pty_id,
                needs_attention: pane.attention,
                done_seq: pane.done_seq,
                session_kind: pane.session_kind.clone(),
                driver: pane.driver.clone(),
            });
        }
        out.push(SnapProject {
            project_id: project.id.clone(),
            name: project.name.clone(),
            path: project.path.clone(),
            ssh_connection_id: project.ssh_connection_id.clone(),
            group_path: project.group_path.clone(),
            panes: snap_panes,
        });
    }
    *ai_pane_ids = next_ai;
    out
}

// ─── 配对链接与二维码几何(纯函数,可测) ────────────────────

/// 中转地址(ws/wss)→ 移动端网页地址(http/https)。
pub fn relay_http_base(relay_url: &str) -> String {
    let trimmed = relay_url.trim().trim_end_matches('/');
    if let Some(rest) = trimmed.strip_prefix("wss://") {
        return format!("https://{rest}");
    }
    if let Some(rest) = trimmed.strip_prefix("ws://") {
        return format!("http://{rest}");
    }
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        return trimmed.to_string();
    }
    format!("https://{trimmed}")
}

/// 带上目标桌面端标识的移动端网页地址(无 `desktop_id` 时回落根地址)。
pub fn relay_desktop_url(relay_url: &str, desktop_id: &str) -> String {
    let base = relay_http_base(relay_url);
    let desktop_id = desktop_id.trim();
    if desktop_id.is_empty() {
        base
    } else {
        format!("{base}/?desktop={desktop_id}")
    }
}

/// 配对链接:携带 `?desktop=`(供过期配对链接书签精准回退到本机凭证)与 `#pair=`。
pub fn pair_url(relay_url: &str, desktop_id: &str, code: &str) -> String {
    let base = relay_http_base(relay_url);
    let desktop_id = desktop_id.trim();
    if desktop_id.is_empty() {
        format!("{base}/#pair={code}")
    } else {
        format!("{base}/?desktop={desktop_id}#pair={code}")
    }
}

/// 直达某个会话的深链(远程通知里附的那条):PWA 连上后切到对应桌面端,
/// 在快照里找到这个 pane 就直接进它的对话镜像,找不到(会话已结束)停在列表页。
pub fn pane_url(relay_url: &str, desktop_id: &str, pane_id: &str) -> String {
    let base = relay_http_base(relay_url);
    let desktop_id = desktop_id.trim();
    if desktop_id.is_empty() {
        format!("{base}/#pane={pane_id}")
    } else {
        format!("{base}/?desktop={desktop_id}#pane={pane_id}")
    }
}

/// 生效的桌面端展示名:优先使用用户自定义值,留空则回落系统主机名。
pub fn effective_desktop_name(configured: &str) -> Option<String> {
    let trimmed = configured.trim();
    if !trimmed.is_empty() {
        return Some(trimmed.to_string());
    }
    let fallback = mt_relay::default_desktop_name();
    (!fallback.is_empty()).then_some(fallback)
}

/// 二维码画布边长(原版 `QRCode.toDataURL(.., { width: 260 })`)。
pub const QR_CANVAS_PX: f32 = 260.0;
/// 静区宽度,单位是**模块**不是像素(原版 `margin: 1`)。
pub const QR_QUIET_MODULES: usize = 1;

/// 一张画好排版的二维码。
#[derive(Clone)]
pub struct QrMatrix {
    /// 模块数(不含静区),即 `QrCode::width()`。
    pub width: usize,
    /// `width * width` 的位矩阵,行优先;`true` = 深色模块。
    pub dark: Vec<bool>,
    /// 单个模块画多少像素(整数,免得逐模块累计出半像素缝)。
    pub module_px: f32,
    /// 实际绘制的边长 = `module_px * (width + 2 * 静区)`,≤ [`QR_CANVAS_PX`]。
    pub draw_px: f32,
}

/// 模块像素与实际绘制边长(向下取整再乘回去,至少 1px)。
pub fn qr_module_px(width: usize, canvas_px: f32, quiet: usize) -> (f32, f32) {
    let total = width + quiet * 2;
    if total == 0 {
        return (0.0, 0.0);
    }
    let module = (canvas_px / total as f32).floor().max(1.0);
    (module, module * total as f32)
}

/// 编码一段文本成二维码。纠错等级 **M**。
pub fn encode_qr(text: &str) -> Option<QrMatrix> {
    let code =
        qrcode::QrCode::with_error_correction_level(text.as_bytes(), qrcode::EcLevel::M).ok()?;
    let width = code.width();
    let dark = code
        .to_colors()
        .into_iter()
        .map(|c| c == qrcode::Color::Dark)
        .collect();
    let (module_px, draw_px) = qr_module_px(width, QR_CANVAS_PX, QR_QUIET_MODULES);
    Some(QrMatrix {
        width,
        dark,
        module_px,
        draw_px,
    })
}

// ─── 启动器编辑的纯逻辑(可测) ───────────────────────────────

/// 草稿能不能保存(原版 `disabled={!name.trim() || !command.trim()}`)。
pub fn launcher_draft_valid(name: &str, command: &str) -> bool {
    !name.trim().is_empty() && !command.trim().is_empty()
}

/// 要不要显示命令识别警告(`AiLauncherSection.tsx:42-61`)。
pub fn command_warning(command: &str) -> bool {
    let command = command.trim();
    if command.is_empty() {
        return false;
    }
    !mt_relay::check_launcher_command(command)
}

/// 列表行的副行文案:`"{shell} › {command}"`(U+203A)或裸命令。
pub fn launcher_subtitle(shell: Option<&str>, command: &str) -> String {
    match shell.filter(|s| !s.is_empty()) {
        Some(shell) => format!("{shell} \u{203a} {command}"),
        None => command.to_string(),
    }
}

/// 把一条草稿并进名单:`id` 非空 = 替换同 id 那条,否则追加到末尾。
pub fn upsert_launcher(
    list: &[AiLauncher],
    id: &str,
    name: &str,
    shell: Option<&str>,
    command: &str,
) -> Vec<AiLauncher> {
    let entry = AiLauncher {
        id: if id.is_empty() {
            mt_app_core::tree::gen_unique_id("launcher", |candidate| {
                list.iter().any(|l| l.id == candidate)
            })
        } else {
            id.to_string()
        },
        name: name.trim().to_string(),
        shell: shell
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        command: command.trim().to_string(),
    };
    if id.is_empty() {
        let mut next = list.to_vec();
        next.push(entry);
        return next;
    }
    list.iter()
        .map(|l| if l.id == id { entry.clone() } else { l.clone() })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_app_core::tree::AiSessionRef;
    use mt_config::{ProjectGroup, ProjectTreeItem};

    fn project(id: &str, name: &str) -> ProjectConfig {
        ProjectConfig::new(id, name, format!("D:/{name}"))
    }

    fn pane(id: &str, status: PaneStatus, pty: Option<u32>) -> PaneFacet {
        PaneFacet {
            id: id.to_string(),
            title: format!("t-{id}"),
            status,
            pty_id: pty,
            attention: false,
            done_seq: 0,
            session_kind: None,
            driver: None,
        }
    }

    #[test]
    fn 远程项目镜像照实带连接id且不可发起会话() {
        let mut remote = project("p1", "远程");
        remote.path = "/home/u/proj".into();
        remote.ssh_connection_id = Some("conn-1".into());
        let facet = to_relay_project(&remote);
        assert_eq!(facet.ssh_connection_id.as_deref(), Some("conn-1"));
        assert!(
            !mt_relay::can_start_session(&facet.path, facet.ssh_connection_id.as_deref()),
            "远程项目的镜像一定是空的,移动端不该能在上面发起会话"
        );

        let local = project("p2", "本地");
        let facet2 = to_relay_project(&local);
        assert!(facet2.ssh_connection_id.is_none());
        assert!(mt_relay::can_start_session(
            &facet2.path,
            facet2.ssh_connection_id.as_deref()
        ));
    }

    #[test]
    fn 移动端指令的粘贴包裹跟随终端模式位() {
        let emulator = Arc::new(TerminalEmulator::new(mt_terminal::TermSize::new(80, 24)));
        let mirror = Mutex::new(HostMirror::default());
        mirror.lock().emulators.insert(7, emulator.clone());
        assert!(!bracketed_paste_of(&mirror, 7));
        emulator.advance(b"\x1b[?2004h");
        assert!(bracketed_paste_of(&mirror, 7));
        emulator.advance(b"\x1b[?2004l");
        assert!(!bracketed_paste_of(&mirror, 7));
        assert!(!bracketed_paste_of(&mirror, 8));
    }

    #[test]
    fn 移动端附件收齐交主线程且泵关时当场失败() {
        let (tx, mut rx) = mpsc::unbounded::<RelaySignal>();
        let events = EventsImpl { tx };
        let payload = UploadReceivedPayload {
            upload_id: "u1".into(),
            pane_id: "pane-1".into(),
            pty_id: Some(7),
            local_path: std::path::PathBuf::from(r"C:\Temp\a.png"),
        };
        assert_eq!(
            events.upload_received(payload.clone()),
            UploadLanding::Deferred
        );
        assert!(matches!(
            rx.try_recv(),
            Ok(RelaySignal::UploadReceived(p)) if p == payload
        ));
        drop(rx);
        assert_eq!(
            events.upload_received(payload),
            UploadLanding::Failed(UploadLandError {
                reason: UploadFailReason::WriteFailed,
                detail: None,
            })
        );
    }

    #[test]
    fn 移动端终端方向键跟随应用光标模式位() {
        let emulator = Arc::new(TerminalEmulator::new(mt_terminal::TermSize::new(80, 24)));
        let mirror = Mutex::new(HostMirror::default());
        mirror.lock().emulators.insert(9, emulator.clone());
        assert!(!app_cursor_mode_of(&mirror, 9));
        emulator.advance(b"\x1b[?1h");
        assert!(app_cursor_mode_of(&mirror, 9));
        emulator.advance(b"\x1b[?1l");
        assert!(!app_cursor_mode_of(&mirror, 9));
        assert!(!app_cursor_mode_of(&mirror, 10));
    }

    #[test]
    fn 移动端应急_esc_在_win32_input_mode_下换成按键记录() {
        assert_eq!(
            terminal_key_payload("\x1b".into(), true),
            "\x1b[27;1;27;1;0;1_"
        );
        assert_eq!(terminal_key_payload("\x1b".into(), false), "\x1b");
        for legacy in [
            "\x03", "\t", "\x1b[Z", "\x1b[A", "\x1bOA", "\x1b[D", "\x1b[C", "\r", " ", "\x7f",
            "\x04", "\x15", "\x1b[H", "\x1bOF", "\x1b[5~", "\x1b[6~",
        ] {
            assert_eq!(
                terminal_key_payload(legacy.into(), true),
                legacy,
                "{legacy:?}"
            );
        }
    }

    #[test]
    fn 移动端应急按键的_win32_input_mode_跟随模拟器() {
        let emulator = Arc::new(TerminalEmulator::new(mt_terminal::TermSize::new(80, 24)));
        let mirror = Mutex::new(HostMirror::default());
        mirror.lock().emulators.insert(9, emulator.clone());
        assert!(!win32_input_mode_of(&mirror, 9));
        emulator.advance(b"\x1b[?9001h");
        assert_eq!(win32_input_mode_of(&mirror, 9), emulator.win32_input_mode());
        emulator.advance(b"\x1b[?9001l");
        assert!(!win32_input_mode_of(&mirror, 9));
        assert!(!win32_input_mode_of(&mirror, 10));
    }

    #[test]
    fn 中转地址转网页地址的四种前缀() {
        assert_eq!(
            relay_http_base("wss://r.example.com"),
            "https://r.example.com"
        );
        assert_eq!(
            relay_http_base("ws://r.example.com"),
            "http://r.example.com"
        );
        assert_eq!(
            relay_http_base("https://r.example.com"),
            "https://r.example.com"
        );
        assert_eq!(
            relay_http_base("http://r.example.com"),
            "http://r.example.com"
        );
        assert_eq!(relay_http_base("r.example.com"), "https://r.example.com");
    }

    #[test]
    fn 中转地址去掉尾部斜杠且忽略首尾空白() {
        assert_eq!(
            relay_http_base("  wss://r.example.com///  "),
            "https://r.example.com"
        );
        assert_eq!(
            pair_url("wss://r.example.com/", "", "AB12"),
            "https://r.example.com/#pair=AB12"
        );
        assert_eq!(
            pair_url("wss://r.example.com/", "desk-1", "AB12"),
            "https://r.example.com/?desktop=desk-1#pair=AB12"
        );
        assert_eq!(
            pane_url("ws://192.168.1.5:8080/", "", "pane-7"),
            "http://192.168.1.5:8080/#pane=pane-7"
        );
        assert_eq!(
            pane_url("ws://192.168.1.5:8080/", "desk-1", "pane-7"),
            "http://192.168.1.5:8080/?desktop=desk-1#pane=pane-7"
        );
        assert_eq!(
            relay_desktop_url("wss://r.example.com/", "desk-1"),
            "https://r.example.com/?desktop=desk-1"
        );
        assert_eq!(
            relay_desktop_url("wss://r.example.com/", ""),
            "https://r.example.com"
        );
    }

    #[test]
    fn 二维码模块像素向下取整且不超画布() {
        let (module, draw) = qr_module_px(21, 260.0, 1);
        assert_eq!(module, 11.0);
        assert_eq!(draw, 11.0 * 23.0);
        assert!(draw <= 260.0);
        assert_eq!(QR_QUIET_MODULES, 1);
    }

    #[test]
    fn 二维码模块至少一像素() {
        let (module, draw) = qr_module_px(177, 20.0, 1);
        assert_eq!(module, 1.0);
        assert_eq!(draw, 179.0);
    }

    #[test]
    fn 配对链接能编成二维码且位矩阵尺寸自洽() {
        let qr =
            encode_qr(&pair_url("wss://relay.example.com", "desk-1", "ABCD1234")).expect("能编码");
        assert_eq!(qr.dark.len(), qr.width * qr.width);
        assert!(qr.dark[0]);
        assert!(qr.module_px >= 1.0);
        assert!(qr.draw_px <= QR_CANVAS_PX);
    }

    #[test]
    fn 启动器草稿名称与命令都不能是空白() {
        assert!(launcher_draft_valid("Claude", "claude"));
        assert!(!launcher_draft_valid("  ", "claude"));
        assert!(!launcher_draft_valid("Claude", "   "));
        assert!(!launcher_draft_valid("", ""));
    }

    #[test]
    fn 命令识别警告的口径() {
        for ok in [
            "claude",
            "codex",
            "grok",
            "omp",
            "claude --dangerously-skip-permissions",
            "grok --resume",
            "omp --continue",
        ] {
            assert!(!command_warning(ok), "{ok} 应该被识别");
        }
        for bad in ["npm test", "claude -p 'hi'", "codex --version"] {
            assert!(command_warning(bad), "{bad} 应该出警告");
        }
        assert!(!command_warning(""));
        assert!(!command_warning("   "));
    }

    #[test]
    fn 启动器副行有_shell_时才带前缀() {
        assert_eq!(
            launcher_subtitle(Some("pwsh"), "claude"),
            "pwsh \u{203a} claude"
        );
        assert_eq!(launcher_subtitle(None, "claude"), "claude");
        assert_eq!(launcher_subtitle(Some(""), "claude"), "claude");
    }

    #[test]
    fn 保存草稿时空_shell_不写字段() {
        let next = upsert_launcher(&[], "", "  Claude  ", Some("   "), " claude ");
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].name, "Claude");
        assert_eq!(next[0].command, "claude");
        assert!(next[0].shell.is_none(), "空 shell 不该写成空串");
        assert!(!next[0].id.is_empty());
    }

    #[test]
    fn 编辑替换同_id_那条而新增追加末尾() {
        let list = vec![
            AiLauncher {
                id: "claude".into(),
                name: "Claude".into(),
                shell: None,
                command: "claude".into(),
            },
            AiLauncher {
                id: "codex".into(),
                name: "Codex".into(),
                shell: None,
                command: "codex".into(),
            },
        ];
        let edited = upsert_launcher(&list, "codex", "Codex 新", Some("pwsh"), "codex resume");
        assert_eq!(edited.len(), 2);
        assert_eq!(edited[0].id, "claude");
        assert_eq!(edited[1].id, "codex");
        assert_eq!(edited[1].name, "Codex 新");
        assert_eq!(edited[1].shell.as_deref(), Some("pwsh"));

        let added = upsert_launcher(&list, "", "Grok", None, "grok");
        assert_eq!(added.len(), 3);
        assert_eq!(added[2].name, "Grok");
        assert!(added[2].id != "claude" && added[2].id != "codex");
    }

    #[test]
    fn 项目按树的深度优先序展开并带分组名链() {
        let config = AppConfig {
            projects: vec![project("a", "A"), project("b", "B"), project("c", "C")],
            project_tree: Some(vec![
                ProjectTreeItem::ProjectId("c".into()),
                ProjectTreeItem::Group(ProjectGroup {
                    id: "g1".into(),
                    name: "工作".into(),
                    collapsed: true,
                    children: vec![
                        ProjectTreeItem::ProjectId("a".into()),
                        ProjectTreeItem::Group(ProjectGroup {
                            id: "g2".into(),
                            name: "子组".into(),
                            collapsed: false,
                            children: vec![ProjectTreeItem::ProjectId("b".into())],
                        }),
                    ],
                }),
            ]),
            ..Default::default()
        };

        let ordered = ordered_projects(&config);
        let ids: Vec<&str> = ordered.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["c", "a", "b"]);
        assert!(ordered[0].group_path.is_empty());
        assert_eq!(ordered[1].group_path, ["工作"]);
        assert_eq!(ordered[2].group_path, ["工作", "子组"]);
    }

    #[test]
    fn 不在树里的项目追加到顶层且不重复() {
        let config = AppConfig {
            projects: vec![project("a", "A"), project("b", "B")],
            project_tree: Some(vec![
                ProjectTreeItem::ProjectId("b".into()),
                ProjectTreeItem::ProjectId("b".into()),
                ProjectTreeItem::ProjectId("ghost".into()),
            ]),
            ..Default::default()
        };
        let ordered = ordered_projects(&config);
        let ids: Vec<&str> = ordered.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["b", "a"]);
        assert!(ordered[1].group_path.is_empty());
    }

    #[test]
    fn 没有项目树时退回存储序() {
        let config = AppConfig {
            projects: vec![project("a", "A"), project("b", "B")],
            project_tree: None,
            ..Default::default()
        };
        let ids: Vec<String> = ordered_projects(&config)
            .into_iter()
            .map(|p| p.id)
            .collect();
        assert_eq!(ids, ["a", "b"]);
    }

    #[test]
    fn 快照报项目全集但只报_ai_会话的_pane() {
        let projects = vec![
            ProjectFacet {
                id: "a".into(),
                name: "A".into(),
                path: "D:/A".into(),
                ssh_connection_id: None,
                group_path: vec!["组".into()],
            },
            ProjectFacet {
                id: "empty".into(),
                name: "Empty".into(),
                path: "D:/E".into(),
                ssh_connection_id: None,
                group_path: vec![],
            },
        ];
        let mut panes = HashMap::new();
        panes.insert(
            "a".to_string(),
            vec![
                pane("p1", PaneStatus::AiWorking, Some(7)),
                pane("p2", PaneStatus::AiIdle, None),
                pane("p3", PaneStatus::Idle, Some(8)),
                pane("p4", PaneStatus::Error, Some(9)),
            ],
        );

        let mut ai_pane_ids = HashSet::new();
        let snapshot = build_snapshot(&projects, &panes, &mut ai_pane_ids);
        assert_eq!(snapshot.len(), 2);
        assert_eq!(snapshot[1].panes.len(), 0);
        let ids: Vec<&str> = snapshot[0]
            .panes
            .iter()
            .map(|p| p.pane_id.as_str())
            .collect();
        assert_eq!(ids, ["p1", "p2"]);
        assert_eq!(snapshot[0].panes[0].status, "ai-working");
        assert_eq!(snapshot[0].panes[0].pty_id, Some(7));
        assert_eq!(snapshot[0].panes[1].pty_id, None);
        assert_eq!(snapshot[0].group_path, ["组"]);
        assert_eq!(
            ai_pane_ids,
            HashSet::from(["p1".to_string(), "p2".to_string()])
        );
    }

    #[test]
    fn attention_进快照且变化触发不相等() {
        let projects = vec![ProjectFacet {
            id: "a".into(),
            name: "A".into(),
            path: "D:/A".into(),
            ssh_connection_id: None,
            group_path: vec![],
        }];
        let calm = pane("p1", PaneStatus::AiWorking, Some(1));
        let hot = PaneFacet {
            attention: true,
            ..calm.clone()
        };

        let mut ids = HashSet::new();
        let mut panes = HashMap::new();
        panes.insert("a".to_string(), vec![calm]);
        let before = build_snapshot(&projects, &panes, &mut ids);
        assert!(!before[0].panes[0].needs_attention);

        panes.insert("a".to_string(), vec![hot]);
        let after = build_snapshot(&projects, &panes, &mut ids);
        assert!(after[0].panes[0].needs_attention);
        assert_ne!(before, after, "黄灯变化必须打破内容去重");
    }

    #[test]
    fn done_seq_进快照且变化触发不相等() {
        let projects = vec![ProjectFacet {
            id: "a".into(),
            name: "A".into(),
            path: "D:/A".into(),
            ssh_connection_id: None,
            group_path: vec![],
        }];
        let idle = pane("p1", PaneStatus::AiIdle, Some(1));
        let done = PaneFacet {
            done_seq: 4,
            ..idle.clone()
        };

        let mut ids = HashSet::new();
        let mut panes = HashMap::new();
        panes.insert("a".to_string(), vec![idle]);
        let before = build_snapshot(&projects, &panes, &mut ids);
        assert_eq!(before[0].panes[0].done_seq, 0);

        panes.insert("a".to_string(), vec![done]);
        let after = build_snapshot(&projects, &panes, &mut ids);
        assert_eq!(after[0].panes[0].done_seq, 4);
        assert_ne!(before, after, "完成计数变化必须打破内容去重");

        let sync: SyncProject = after[0].clone().into();
        assert_eq!(sync.panes[0].done_seq, 4);
    }

    #[test]
    fn 曾是_ai_会话的_pane_转_error_后仍在快照里() {
        let projects = vec![ProjectFacet {
            id: "a".into(),
            name: "A".into(),
            path: "D:/A".into(),
            ssh_connection_id: None,
            group_path: vec![],
        }];
        let mut ai_pane_ids = HashSet::new();

        let mut panes = HashMap::new();
        panes.insert(
            "a".to_string(),
            vec![pane("p1", PaneStatus::AiWorking, Some(1))],
        );
        let first = build_snapshot(&projects, &panes, &mut ai_pane_ids);
        assert_eq!(first[0].panes.len(), 1);

        panes.insert(
            "a".to_string(),
            vec![pane("p1", PaneStatus::Error, Some(1))],
        );
        let second = build_snapshot(&projects, &panes, &mut ai_pane_ids);
        assert_eq!(second[0].panes.len(), 1);
        assert_eq!(second[0].panes[0].status, "error");

        panes.insert("a".to_string(), Vec::new());
        let third = build_snapshot(&projects, &panes, &mut ai_pane_ids);
        assert!(third[0].panes.is_empty());
        assert!(ai_pane_ids.is_empty());
    }

    #[test]
    fn 相同输入组出相等快照() {
        let projects = vec![ProjectFacet {
            id: "a".into(),
            name: "A".into(),
            path: "D:/A".into(),
            ssh_connection_id: None,
            group_path: vec![],
        }];
        let mut panes = HashMap::new();
        panes.insert(
            "a".to_string(),
            vec![pane("p1", PaneStatus::AiIdle, Some(1))],
        );

        let mut ids_a = HashSet::new();
        let mut ids_b = HashSet::new();
        assert_eq!(
            build_snapshot(&projects, &panes, &mut ids_a),
            build_snapshot(&projects, &panes, &mut ids_b)
        );
        panes.insert(
            "a".to_string(),
            vec![pane("p1", PaneStatus::AiWorking, Some(1))],
        );
        assert_ne!(build_snapshot(&projects, &panes, &mut ids_a), {
            let mut ids = HashSet::new();
            let mut old = HashMap::new();
            old.insert(
                "a".to_string(),
                vec![pane("p1", PaneStatus::AiIdle, Some(1))],
            );
            build_snapshot(&projects, &old, &mut ids)
        });
    }

    #[test]
    fn 活跃会话身份映射只收活_pty_且处于_ai_状态的_pane() {
        let make = |id: &str, status: PaneStatus, pty: Option<u32>, sid: Option<&str>| {
            let mut p = PaneState::new("pwsh");
            p.id = id.into();
            p.status = status;
            p.pty_id = pty;
            p.ai_session = sid.map(|s| AiSessionRef {
                agent: Some("codex".into()),
                session_id: s.into(),
                cwd: None,
            });
            p
        };
        let list = [
            make("p-work", PaneStatus::AiWorking, Some(1), Some("s-work")),
            make("p-idle-ai", PaneStatus::AiIdle, Some(2), Some("s-idle-ai")),
            make("p-shell", PaneStatus::Idle, Some(3), Some("s-exited")),
            make("p-err", PaneStatus::Error, Some(4), Some("s-err")),
            make("p-cold", PaneStatus::AiIdle, None, Some("s-cold")),
        ];
        let mut live = HashMap::new();
        let mut by_pty = HashMap::new();
        collect_active_sessions(list.iter(), &mut live, &mut by_pty);

        assert_eq!(live.len(), 2);
        assert_eq!(live.get("s-work").map(String::as_str), Some("p-work"));
        assert_eq!(live.get("s-idle-ai").map(String::as_str), Some("p-idle-ai"));
        assert_eq!(by_pty.len(), 2);
        assert_eq!(
            by_pty.get(&1).map(|h| h.session_id.as_str()),
            Some("s-work")
        );
        assert_eq!(
            by_pty.get(&2).map(|h| h.session_id.as_str()),
            Some("s-idle-ai")
        );
    }

    #[test]
    fn 移动端中转复用_mt_remote_共享运行时构造成功() {
        struct NoopEvents;
        impl RelayEvents for NoopEvents {
            fn status_changed(&self, _: MobileRelayStatusPayload) {}
            fn pairing_code(&self, _: String) {}
            fn rename_pane(&self, _: RenamePanePayload) {}
            fn start_session(&self, _: StartSessionPayload) {}
            fn resume_session(&self, _: ResumeSessionPayload) {}
        }

        let manager = build_relay_manager(Arc::new(mt_relay::NoopRelayHost), Arc::new(NoopEvents));
        assert_eq!(manager.current_status().status, "disconnected");
    }

    #[test]
    fn gui_会话冷态与工作态都进快照且标明类型() {
        let projects = vec![ProjectFacet {
            id: "a".into(),
            name: "A".into(),
            path: "D:/A".into(),
            ssh_connection_id: None,
            group_path: vec![],
        }];
        let mut agent_idle = pane("agent-1", PaneStatus::Idle, None);
        agent_idle.session_kind = Some("agent".into());
        agent_idle.driver = Some("claude".into());

        let mut agent_working = pane("agent-2", PaneStatus::AiWorking, None);
        agent_working.session_kind = Some("agent".into());
        agent_working.driver = Some("codex".into());
        agent_working.attention = true;

        let mut panes = HashMap::new();
        panes.insert(
            "a".to_string(),
            vec![
                pane("shell-1", PaneStatus::Idle, Some(1)),
                agent_idle,
                agent_working,
            ],
        );
        let mut ai_ids = HashSet::new();
        let snap = build_snapshot(&projects, &panes, &mut ai_ids);
        assert_eq!(snap.len(), 1);
        assert_eq!(
            snap[0].panes.len(),
            2,
            "普通空闲 shell 不进快照，两个 GUI 会话都进"
        );
        assert_eq!(snap[0].panes[0].pane_id, "agent-1");
        assert_eq!(snap[0].panes[0].status, "ai-idle");
        assert_eq!(snap[0].panes[0].session_kind.as_deref(), Some("agent"));
        assert_eq!(snap[0].panes[0].driver.as_deref(), Some("claude"));
        assert_eq!(snap[0].panes[1].pane_id, "agent-2");
        assert_eq!(snap[0].panes[1].status, "ai-working");
        assert!(snap[0].panes[1].needs_attention);
        assert_eq!(snap[0].panes[1].driver.as_deref(), Some("codex"));
    }

    #[test]
    fn 活跃会话身份映射包含_gui_会话() {
        let mut agent_pane = PaneState::new_agent(
            mt_app_core::agent_session::AgentSessionId("agent-tab-1".into()),
            Some("claude"),
            "GUI Claude",
            None,
        );
        agent_pane.status = PaneStatus::Idle;
        agent_pane.ai_session = Some(AiSessionRef {
            agent: Some("claude".into()),
            session_id: "sid-agent-1".into(),
            cwd: None,
        });
        let mut live = HashMap::new();
        let mut by_pty = HashMap::new();
        collect_active_sessions(std::iter::once(&agent_pane), &mut live, &mut by_pty);
        assert_eq!(
            live.get("sid-agent-1").map(String::as_str),
            Some("agent:agent-tab-1")
        );
        assert!(by_pty.is_empty(), "GUI 会话没有 PTY");
    }

    #[test]
    fn host_impl_流式终端镜像与远程滚动接线() {
        let (tx, mut rx) = mpsc::unbounded();
        let mirror = Arc::new(Mutex::new(HostMirror::default()));
        let emu = Arc::new(TerminalEmulator::new(mt_terminal::TermSize::new(80, 24)));
        {
            let mut m = mirror.lock();
            m.live_ptys.insert(7);
            m.emulators.insert(7, emu.clone());
        }
        let (ai, _ai_rx) = AiBridge::new(false);
        let host = HostImpl {
            mirror,
            ai,
            agent_manager: None,
            tx,
            agent_pending_seqs: Mutex::new(HashMap::new()),
        };

        assert!(host.terminal_stream_acquire(7));
        assert!(!host.terminal_stream_acquire(999));

        emu.advance(b"hello world");
        let snap = host
            .terminal_stream_snapshot(7)
            .expect("pty exists")
            .expect("idle");
        assert_eq!((snap.cols, snap.rows), (80, 24));
        assert_eq!(host.terminal_stream_cursor(7).unwrap().seq, snap.seq);

        emu.advance(b"!");
        match host.terminal_stream_read(7, snap.epoch, snap.seq, 64) {
            HostStreamRead::Data(chunk) => {
                assert_eq!(chunk.bytes, b"!");
                assert!(!chunk.sync_release);
            }
            other => panic!("expected Data, got {other:?}"),
        }
        let digest = host.terminal_stream_digest(7).expect("digest");
        assert_eq!(digest.epoch, snap.epoch);
        assert_eq!(digest.digest, emu.screen_digest());

        // 主屏未开鼠标上报 → 忽略，不写 PTY
        assert_eq!(host.terminal_scroll(7, -2), Ok(()));
        assert!(rx.try_recv().is_err());

        // 进 alt screen → 编码成方向键写入 PTY
        emu.advance(b"\x1b[?1049h");
        assert_eq!(host.terminal_scroll(7, -2), Ok(()));
        match rx.try_recv().expect("signal") {
            RelaySignal::WritePty { pty_id, data } => {
                assert_eq!(pty_id, 7);
                assert_eq!(data, "\x1b[A\x1b[A");
            }
            _ => panic!("expected WritePty"),
        }

        host.terminal_stream_release(7);
    }
}
