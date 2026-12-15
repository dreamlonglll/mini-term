//! 移动端中转客户端单 Actor 运行时。
//!
//! 所有状态变更、WebSocket 收发、退避重连与超时收敛全部串行落在一条 tokio 任务里，
//! 避免多线程锁竞争和事件乱序；每次状态变动后构造不可变 `UiState` 推送给订阅者。

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use mt_relay_protocol::{
    AssistFailReason, HistoryFailReason, MirrorMessage, MobileGuiDriver, MobileLauncher,
    MobilePane, MobileProject, MobileRejectReason, MobileToRelay, QuestionAnswerItem,
    RelayToMobile, StartSessionFailReason, PROTOCOL_VERSION,
};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use uuid::Uuid;

use crate::api::types::{
    UiApprovalAction, UiAssistFailReason, UiAssistState, UiFilesAssistState, UiHistoryFailReason,
    UiHistoryListState, UiHistoryPreviewState, UiHistorySession, UiMirrorState, UiMirrorViewMode,
    UiPaneAlert, UiPaneAlertKind, UiPhase, UiProjectFile, UiQuestionAnswerItem, UiRejectReason,
    UiSavedDesktop, UiSkillItem, UiSkillsAssistState, UiStartError, UiStartMode,
    UiStartSessionState, UiState, UiTerminalKey, UiTerminalScreen, UiTerminalViewport,
    UiUploadFileInput,
};
use crate::command_slot::{
    CommandReceiptStatus, CommandReceiptView, CommandSlot, CommandUnknownCause,
};
use crate::mirror_merge::{
    append_mirror_messages, merge_mirror_snapshot, prepend_older_mirror_messages,
    upsert_mirror_messages,
};
use crate::mirror_rows::{build_mirror_rows, has_active_approval, has_active_question};
use crate::pairing::{desktop_storage_key, pane_open_link, parse_pairing_link, DEFAULT_DESKTOP_ID};
use crate::pane_alerts::{DetectedAlert, PaneAlertKind, PaneAlertTracker};
use crate::terminal_stream::{
    StreamAction, TerminalStreamStore, ACK_TIME_THRESHOLD, TICK_COALESCE_INTERVAL,
};
use crate::upload::{read_chunk_base64, UploadEffect, UploadManager, UPLOAD_ACK_TIMEOUT_SECS};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const COMMAND_RECEIPT_TIMEOUT: Duration = Duration::from_secs(15);
const START_SESSION_TIMEOUT: Duration = Duration::from_secs(15);
const HISTORY_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const ASSIST_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const STALE_AFTER_HIDDEN_MS: i64 = 30_000;

/// 握手完成后的读空闲看门狗默认时长。
///
/// 中转每 30s 向移动端发一次 WS Ping、90s 读空闲即断开；75s 内收不到**任何**帧
/// （Text / Ping / Pong / Binary 都算存活证据）说明至少连丢了两次 Ping，按半开连接
/// 处理，主动断开并走退避重连，避免 `stream.next()` 永久挂起、界面一直停在 Connected。
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(75);

/// 读空闲看门狗判定断线时写进 `UiState::last_error` 的固定文案（供 UI 精确匹配本地化）。
pub const IDLE_TIMEOUT_ERROR: &str = "Relay heartbeat timed out";

/// `UiState::alerts` 滑动窗口的长度：一次快照补报最多也就几条，Flutter 每份状态都会处理，
/// 窗口只是给「同一份状态里一次来好几条」留余量。
pub const RECENT_ALERTS_CAP: usize = 8;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn backoff_duration(attempt: u32) -> Duration {
    let shift = attempt.saturating_sub(1).min(5);
    let ms = (1000u64 << shift).min(30_000);
    Duration::from_millis(ms)
}

fn ensure_crypto_provider() {
    static INSTALLED: OnceLock<()> = OnceLock::new();
    INSTALLED.get_or_init(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

fn shared_runtime() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        ensure_crypto_provider();
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("mt-mobile-core")
            .build()
            .expect("failed to build tokio runtime for mt_mobile_core")
    })
}

/// 外部状态订阅回调：生产走 FRB `StreamSink<UiState>`，测试走 mpsc channel。
pub type StateListener = Box<dyn Fn(UiState) + Send + Sync + 'static>;

#[derive(Debug, Clone)]
struct ConnectRequest {
    relay_ws_url: String,
    relay_display_url: String,
    pairing_code: Option<String>,
    credential: Option<String>,
    target_desktop_id: Option<String>,
    stale_code: bool,
}

/// 连着不支持 `AnswerQuestionBatch` 的旧中转 / 旧桌面时，纯单选整组表单按序逐题降级队列。
#[derive(Debug, Clone)]
struct LegacyAnswerBatch {
    seq: u64,
    question_id: String,
    remaining: VecDeque<(u32, u32)>,
}

#[derive(Debug, Clone)]
struct InternalMirror {
    pane_id: String,
    title: String,
    session_kind: Option<String>,
    driver: Option<String>,
    messages: Vec<MirrorMessage>,
    has_more: bool,
    loaded: bool,
    loading_older: bool,
    closed: bool,
    slot: CommandSlot,
    view_mode: UiMirrorViewMode,
    terminal_screen: Option<UiTerminalScreen>,
    terminal_loaded: bool,
    pending_terminal_key_ids: HashSet<String>,
    pending_interrupt_ids: HashSet<String>,
    pending_legacy_batch: Option<LegacyAnswerBatch>,
}

#[derive(Debug, Clone)]
struct InternalStart {
    request_id: String,
    mode: UiStartMode,
    project_name: String,
    pane_id: Option<String>,
    resume_session_id: Option<String>,
}

#[derive(Debug, Clone)]
struct InternalHistoryList {
    project_id: String,
    project_name: String,
    request_id: Option<String>,
    loading: bool,
    sessions: Vec<UiHistorySession>,
    error: Option<UiHistoryFailReason>,
}

#[derive(Debug, Clone)]
struct InternalHistoryPreview {
    project_id: String,
    project_name: String,
    session: UiHistorySession,
    request_id: Option<String>,
    messages: Vec<MirrorMessage>,
    has_more: bool,
    loaded: bool,
    loading_older: bool,
    error: Option<UiHistoryFailReason>,
}

#[derive(Debug, Clone)]
struct InternalFilesAssist {
    pane_id: String,
    query: String,
    request_id: Option<String>,
    loading: bool,
    files: Vec<UiProjectFile>,
    truncated: bool,
    error: Option<UiAssistFailReason>,
}

#[derive(Debug, Clone)]
struct InternalSkillsAssist {
    pane_id: String,
    request_id: Option<String>,
    loading: bool,
    loaded: bool,
    prefix: String,
    skills: Vec<UiSkillItem>,
    error: Option<UiAssistFailReason>,
}

enum ActorCmd {
    Subscribe(StateListener),
    Bootstrap {
        saved_desktops: Vec<UiSavedDesktop>,
        active_desktop_key: Option<String>,
    },
    PairWithLink {
        raw_link: String,
        reply: tokio::sync::oneshot::Sender<Result<(), String>>,
    },
    SwitchDesktop {
        desktop_key: String,
    },
    RemoveDesktop {
        desktop_key: String,
    },
    RetryNow,
    RefreshSessions,
    OnAppResumed {
        background_ms: i64,
    },
    OpenMirror {
        pane_id: String,
        title: String,
    },
    CloseMirror,
    LoadOlderMirror,
    SendCommand {
        text: String,
        attachments: Vec<String>,
        reply: tokio::sync::oneshot::Sender<Option<String>>,
    },
    AnswerQuestion {
        seq: u64,
        question_id: String,
        question_index: u32,
        option_index: u32,
        reply: tokio::sync::oneshot::Sender<bool>,
    },
    AnswerQuestionBatch {
        seq: u64,
        question_id: String,
        answers: Vec<UiQuestionAnswerItem>,
        reply: tokio::sync::oneshot::Sender<bool>,
    },
    ReplyApproval {
        request_id: String,
        action: UiApprovalAction,
        reason: Option<String>,
        suggestion_payload: Option<String>,
        reply: tokio::sync::oneshot::Sender<bool>,
    },
    InterruptSession {
        reply: tokio::sync::oneshot::Sender<bool>,
    },
    ClearCommandReceipt,
    SetMirrorViewMode {
        mode: UiMirrorViewMode,
    },
    SendTerminalKey {
        key: UiTerminalKey,
        reply: tokio::sync::oneshot::Sender<bool>,
    },
    SendTerminalScroll {
        lines: i32,
        reply: tokio::sync::oneshot::Sender<bool>,
    },
    RenamePane {
        pane_id: String,
        title: String,
        reply: tokio::sync::oneshot::Sender<bool>,
    },
    StartAiSession {
        project_id: String,
        project_name: String,
        launcher_id: String,
        reply: tokio::sync::oneshot::Sender<bool>,
    },
    StartGuiSession {
        project_id: String,
        project_name: String,
        driver: String,
        reply: tokio::sync::oneshot::Sender<bool>,
    },
    ResumeAiSession {
        project_id: String,
        project_name: String,
        session: UiHistorySession,
        reply: tokio::sync::oneshot::Sender<bool>,
    },
    ClearStartError,
    OpenProjectHistory {
        project_id: String,
        project_name: String,
    },
    RefreshProjectHistory,
    CloseProjectHistory,
    OpenHistoryPreview {
        project_id: String,
        project_name: String,
        session: UiHistorySession,
    },
    LoadOlderHistoryPreview,
    CloseHistoryPreview,
    RequestProjectFiles {
        pane_id: String,
        query: String,
    },
    RequestProjectSkills {
        pane_id: String,
        force: bool,
    },
    AddAttachments {
        pane_id: String,
        files: Vec<UiUploadFileInput>,
    },
    RemoveAttachment {
        pane_id: String,
        id: String,
    },
    RetryAttachment {
        pane_id: String,
        id: String,
    },
    // ── 内部事件 ──
    WsEstablished {
        conn_id: u64,
        outbound: mpsc::UnboundedSender<MobileToRelay>,
    },
    WsMessage {
        conn_id: u64,
        msg: RelayToMobile,
    },
    WsClosed {
        conn_id: u64,
        error: Option<String>,
    },
    ReconnectDue {
        generation: u64,
    },
    CommandTimeout {
        command_id: String,
    },
    StartTimeout {
        request_id: String,
    },
    HistoryListTimeout {
        request_id: String,
    },
    HistoryPreviewTimeout {
        request_id: String,
    },
    FilesAssistTimeout {
        request_id: String,
    },
    SkillsAssistTimeout {
        request_id: String,
    },
    UploadChunkRead {
        token: u64,
        upload_id: String,
        seq: u32,
        result: Result<String, String>,
    },
    UploadTimeout {
        token: u64,
    },
    TerminalStreamAckDue {
        pane_id: String,
    },
    Shutdown,
}

struct ActiveConn {
    conn_id: u64,
    outbound: Option<mpsc::UnboundedSender<MobileToRelay>>,
    task: tokio::task::JoinHandle<()>,
    auth: ConnectRequest,
    handshake_done: bool,
}

struct ActorState {
    cmd_tx: mpsc::UnboundedSender<ActorCmd>,
    listener: Option<StateListener>,

    phase: UiPhase,
    reject_reason: Option<UiRejectReason>,
    last_error: Option<String>,

    saved_desktops: Vec<UiSavedDesktop>,
    saved_desktops_rev: i64,

    current_desktop_key: Option<String>,
    current_desktop_id: Option<String>,
    current_desktop_name: Option<String>,
    current_relay_ws_url: Option<String>,
    current_relay_display: Option<String>,
    active_credential: Option<String>,
    established_desktop_key: Option<String>,
    relay_supports_multi_desktop: bool,

    desktop_online: Option<bool>,
    supports_history: bool,
    supports_terminal_view: bool,
    supports_input_assist: bool,
    supports_attachments: bool,
    supports_question_batch: bool,
    supports_agent_sessions: bool,
    supports_terminal_stream: bool,
    projects: Vec<MobileProject>,
    launchers: Vec<MobileLauncher>,
    gui_drivers: Vec<MobileGuiDriver>,

    mirror: Option<InternalMirror>,
    terminal_stream: Arc<TerminalStreamStore>,
    starting: Option<InternalStart>,
    start_error: Option<UiStartError>,
    pending_pane_id: Option<String>,

    history_list: Option<InternalHistoryList>,
    history_preview: Option<InternalHistoryPreview>,
    files_assist: Option<InternalFilesAssist>,
    skills_assist: Option<InternalSkillsAssist>,
    uploads: UploadManager,

    /// 系统通知判据的记账（每台桌面一份，换桌面时重置）
    pane_alerts: PaneAlertTracker,
    /// 最近的系统通知（滑动窗口，见 [`RECENT_ALERTS_CAP`]）
    recent_alerts: Vec<UiPaneAlert>,
    alert_seq: i64,

    stopped: bool,
    reconnect_attempt: u32,
    reconnect_gen: u64,
    next_conn_id: u64,
    conn: Option<ActiveConn>,
    /// 每条连接握手完成后的读空闲看门狗时长（生产恒为 [`DEFAULT_IDLE_TIMEOUT`]）。
    idle_timeout: Duration,
}

impl ActorState {
    fn new(
        cmd_tx: mpsc::UnboundedSender<ActorCmd>,
        idle_timeout: Duration,
        terminal_stream: Arc<TerminalStreamStore>,
    ) -> Self {
        Self {
            cmd_tx,
            listener: None,
            phase: UiPhase::Idle,
            reject_reason: None,
            last_error: None,
            saved_desktops: Vec::new(),
            saved_desktops_rev: 0,
            current_desktop_key: None,
            current_desktop_id: None,
            current_desktop_name: None,
            current_relay_ws_url: None,
            current_relay_display: None,
            active_credential: None,
            established_desktop_key: None,
            relay_supports_multi_desktop: false,
            desktop_online: None,
            supports_history: false,
            supports_terminal_view: false,
            supports_input_assist: false,
            supports_attachments: false,
            supports_question_batch: false,
            supports_agent_sessions: false,
            supports_terminal_stream: false,
            projects: Vec::new(),
            launchers: Vec::new(),
            gui_drivers: Vec::new(),
            mirror: None,
            terminal_stream,
            starting: None,
            start_error: None,
            pending_pane_id: None,
            history_list: None,
            history_preview: None,
            files_assist: None,
            skills_assist: None,
            uploads: UploadManager::default(),
            pane_alerts: PaneAlertTracker::default(),
            recent_alerts: Vec::new(),
            alert_seq: 0,
            stopped: false,
            reconnect_attempt: 0,
            reconnect_gen: 0,
            next_conn_id: 0,
            conn: None,
            idle_timeout,
        }
    }

    fn sort_saved_desktops(&mut self) {
        self.saved_desktops.sort_by(|a, b| {
            b.updated_at_ms
                .cmp(&a.updated_at_ms)
                .then_with(|| a.key.cmp(&b.key))
        });
    }

    fn bump_saved_rev(&mut self) {
        self.saved_desktops_rev += 1;
    }

    fn find_saved(&self, key: &str) -> Option<&UiSavedDesktop> {
        self.saved_desktops.iter().find(|d| d.key == key)
    }

    fn upsert_saved_desktop(
        &mut self,
        relay_ws_url: String,
        relay_display_url: String,
        desktop_id: String,
        desktop_name: Option<String>,
        credential: String,
        authoritative_name: bool,
    ) -> UiSavedDesktop {
        let key = desktop_storage_key(&relay_ws_url, &desktop_id);
        let cleaned_name = desktop_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let prev_name = self.find_saved(&key).and_then(|d| d.desktop_name.clone());
        let resolved_name = if authoritative_name {
            cleaned_name
        } else {
            cleaned_name.or(prev_name)
        };

        let entry = UiSavedDesktop {
            key: key.clone(),
            relay_ws_url,
            relay_display_url,
            desktop_id,
            desktop_name: resolved_name,
            credential,
            updated_at_ms: now_ms(),
        };

        if let Some(slot) = self.saved_desktops.iter_mut().find(|d| d.key == key) {
            *slot = entry.clone();
        } else {
            self.saved_desktops.push(entry.clone());
        }
        self.sort_saved_desktops();
        self.bump_saved_rev();
        entry
    }

    fn update_saved_name(&mut self, key: &str, name: Option<String>) {
        let cleaned = name.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        if let Some(slot) = self.saved_desktops.iter_mut().find(|d| d.key == key) {
            if slot.desktop_name != cleaned {
                slot.desktop_name = cleaned;
                self.bump_saved_rev();
            }
        }
    }

    fn remove_saved_desktop_entry(&mut self, key: &str) -> bool {
        let before = self.saved_desktops.len();
        self.saved_desktops.retain(|d| d.key != key);
        if self.saved_desktops.len() != before {
            self.bump_saved_rev();
            true
        } else {
            false
        }
    }

    fn find_pane(&self, pane_id: &str) -> Option<&MobilePane> {
        for p in &self.projects {
            if let Some(pane) = p.panes.iter().find(|pane| pane.pane_id == pane_id) {
                return Some(pane);
            }
        }
        None
    }

    fn send_ws(&self, msg: MobileToRelay) -> bool {
        if let Some(conn) = &self.conn {
            if let Some(tx) = &conn.outbound {
                return tx.send(msg).is_ok();
            }
        }
        false
    }

    fn clear_desktop_session_state(&mut self) {
        // 深链目标 pane 只对发起它的那台桌面有效：换桌面 / 被拒 / 被吊销 / 移除时一并丢弃，
        // 需要保留的路径（配对、换凭证回落重连同一台桌面）在调用之后重新挂上。
        self.pending_pane_id = None;
        self.established_desktop_key = None;
        self.desktop_online = None;
        self.supports_history = false;
        self.supports_terminal_view = false;
        self.supports_input_assist = false;
        self.supports_attachments = false;
        self.supports_question_batch = false;
        self.supports_agent_sessions = false;
        self.supports_terminal_stream = false;
        self.projects.clear();
        self.launchers.clear();
        self.gui_drivers.clear();
        self.mirror = None;
        self.terminal_stream.clear();
        self.starting = None;
        self.start_error = None;
        self.history_list = None;
        self.history_preview = None;
        self.files_assist = None;
        self.skills_assist = None;
        self.uploads.fail_for_desktop_switch();
        // 通知记账跟着桌面走：换桌面后下一份快照重新建基线（已发出的通知窗口留着，Flutter 按 seq 去重）
        self.pane_alerts.reset();
    }

    /// 把一次快照 / 增量合并后的项目列表喂给通知判据，新告警进滑动窗口。
    fn observe_pane_alerts(&mut self, from_snapshot: bool) {
        let detected = self.pane_alerts.observe(&self.projects, from_snapshot);
        if detected.is_empty() {
            return;
        }
        let (Some(desktop_key), Some(relay_ws_url)) = (
            self.current_desktop_key.clone(),
            self.current_relay_ws_url.clone(),
        ) else {
            return;
        };
        let desktop_id = self
            .current_desktop_id
            .clone()
            .unwrap_or_else(|| DEFAULT_DESKTOP_ID.to_string());
        for DetectedAlert {
            kind,
            project_name,
            pane_id,
            pane_title,
            catch_up,
        } in detected
        {
            self.alert_seq += 1;
            self.recent_alerts.push(UiPaneAlert {
                seq: self.alert_seq,
                kind: match kind {
                    PaneAlertKind::Completion => UiPaneAlertKind::Completion,
                    PaneAlertKind::Attention => UiPaneAlertKind::Attention,
                },
                desktop_key: desktop_key.clone(),
                desktop_name: self.current_desktop_name.clone(),
                project_name,
                open_link: pane_open_link(&relay_ws_url, &desktop_id, &pane_id),
                pane_id,
                pane_title,
                catch_up,
            });
        }
        let overflow = self.recent_alerts.len().saturating_sub(RECENT_ALERTS_CAP);
        if overflow > 0 {
            self.recent_alerts.drain(..overflow);
        }
    }

    fn upload_link_ready(&self) -> bool {
        self.phase == UiPhase::Connected
            && self.desktop_online != Some(false)
            && self.supports_attachments
    }

    fn apply_upload_effects(&self, effects: Vec<UploadEffect>) {
        for effect in effects {
            match effect {
                UploadEffect::SendBegin {
                    upload_id,
                    pane_id,
                    file_name,
                    mime,
                    size,
                } => {
                    self.send_ws(MobileToRelay::UploadBegin {
                        upload_id,
                        pane_id,
                        file_name,
                        mime,
                        size,
                    });
                }
                UploadEffect::ReadAndSendChunk {
                    token,
                    upload_id,
                    local_path,
                    seq,
                    offset,
                    length,
                } => {
                    let cmd_tx = self.cmd_tx.clone();
                    tokio::spawn(async move {
                        let result =
                            read_chunk_base64(Path::new(&local_path), offset, length).await;
                        let _ = cmd_tx.send(ActorCmd::UploadChunkRead {
                            token,
                            upload_id,
                            seq,
                            result,
                        });
                    });
                }
                UploadEffect::SendCancel { upload_id } => {
                    self.send_ws(MobileToRelay::UploadCancel { upload_id });
                }
                UploadEffect::ArmTimeout { token, secs } => {
                    let cmd_tx = self.cmd_tx.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_secs(secs)).await;
                        let _ = cmd_tx.send(ActorCmd::UploadTimeout { token });
                    });
                }
            }
        }
    }

    fn arm_history_list_timeout(&self, request_id: String) {
        let cmd_tx = self.cmd_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(HISTORY_REQUEST_TIMEOUT).await;
            let _ = cmd_tx.send(ActorCmd::HistoryListTimeout { request_id });
        });
    }

    fn arm_history_preview_timeout(&self, request_id: String) {
        let cmd_tx = self.cmd_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(HISTORY_REQUEST_TIMEOUT).await;
            let _ = cmd_tx.send(ActorCmd::HistoryPreviewTimeout { request_id });
        });
    }

    fn arm_files_assist_timeout(&self, request_id: String) {
        let cmd_tx = self.cmd_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(ASSIST_REQUEST_TIMEOUT).await;
            let _ = cmd_tx.send(ActorCmd::FilesAssistTimeout { request_id });
        });
    }

    fn arm_skills_assist_timeout(&self, request_id: String) {
        let cmd_tx = self.cmd_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(ASSIST_REQUEST_TIMEOUT).await;
            let _ = cmd_tx.send(ActorCmd::SkillsAssistTimeout { request_id });
        });
    }

    fn reset_assist_state(&mut self) {
        self.files_assist = None;
        self.skills_assist = None;
    }

    fn fail_pending_assist_offline(&mut self) {
        if let Some(files) = &mut self.files_assist {
            if files.loading {
                files.request_id = None;
                files.loading = false;
                files.error = Some(UiAssistFailReason::DesktopOffline);
            }
        }
        if let Some(skills) = &mut self.skills_assist {
            if skills.loading {
                skills.request_id = None;
                skills.loading = false;
                skills.error = Some(UiAssistFailReason::DesktopOffline);
            }
        }
    }

    fn fail_pending_offline(&mut self) {
        if let Some(list) = &mut self.history_list {
            if list.loading {
                list.request_id = None;
                list.loading = false;
                list.error = Some(UiHistoryFailReason::DesktopOffline);
            }
        }
        if let Some(preview) = &mut self.history_preview {
            if preview.request_id.is_some() {
                preview.request_id = None;
                preview.loading_older = false;
                preview.error = Some(UiHistoryFailReason::DesktopOffline);
            }
        }
        self.fail_pending_assist_offline();
    }

    fn resync_pending_history(&self) {
        if !self.supports_history {
            return;
        }
        if let Some(list) = &self.history_list {
            if list.loading {
                if let Some(request_id) = list.request_id.clone() {
                    self.send_ws(MobileToRelay::RequestSessionHistory {
                        request_id,
                        project_id: list.project_id.clone(),
                    });
                }
            }
        }
        if let Some(preview) = &self.history_preview {
            if let Some(request_id) = preview.request_id.clone() {
                let before_seq = if preview.loading_older {
                    preview.messages.first().map(|m| m.seq)
                } else {
                    None
                };
                self.send_ws(MobileToRelay::RequestSessionContent {
                    request_id,
                    project_id: preview.project_id.clone(),
                    agent: preview.session.agent.clone(),
                    session_id: preview.session.session_id.clone(),
                    before_seq,
                });
            }
        }
    }

    fn teardown_connection(&mut self, mark_link_lost: bool) {
        self.reconnect_gen = self.reconnect_gen.wrapping_add(1);
        if let Some(conn) = self.conn.take() {
            conn.task.abort();
            if mark_link_lost {
                if let Some(mirror) = &mut self.mirror {
                    mirror.slot.expire(CommandUnknownCause::Disconnected, None);
                    mirror.pending_terminal_key_ids.clear();
                    mirror.pending_interrupt_ids.clear();
                    mirror.pending_legacy_batch = None;
                }
                self.fail_pending_assist_offline();
                self.uploads.on_link_lost();
            }
        }
    }

    fn emit(&self) {
        let Some(listener) = &self.listener else {
            return;
        };
        listener(self.snapshot());
    }

    fn snapshot(&self) -> UiState {
        let mirror = self.mirror.as_ref().map(|m| {
            let built = build_mirror_rows(&m.messages);
            let active_q = has_active_question(&built);
            let active_approval = has_active_approval(&built);
            let rows = built.iter().map(Into::into).collect();
            let answered_progress = m
                .slot
                .answered_progress
                .iter()
                .map(|(k, v)| (*k as i64, *v))
                .collect();
            UiMirrorState {
                pane_id: m.pane_id.clone(),
                title: m.title.clone(),
                session_kind: m.session_kind.clone(),
                driver: m.driver.clone(),
                rows,
                // 核心快照恒带完整行；只有 FRB 出口（`api::subscribe_state`）会省略未变的行
                rows_unchanged: false,
                has_more: m.has_more,
                loaded: m.loaded,
                loading_older: m.loading_older,
                closed: m.closed,
                has_active_question: active_q,
                has_active_approval: active_approval,
                pending_command_id: m.slot.pending_command_id.clone(),
                answered_progress,
                receipt: m.slot.receipt.as_ref().map(Into::into),
                view_mode: m.view_mode,
                terminal_screen: m.terminal_screen.clone(),
                terminal_loaded: m.terminal_loaded,
            }
        });

        let history_list = self.history_list.as_ref().map(|h| UiHistoryListState {
            project_id: h.project_id.clone(),
            project_name: h.project_name.clone(),
            loading: h.loading,
            sessions: h.sessions.clone(),
            error: h.error,
        });

        let history_preview = self.history_preview.as_ref().map(|p| {
            let built = build_mirror_rows(&p.messages);
            let rows = built.iter().map(Into::into).collect();
            UiHistoryPreviewState {
                project_id: p.project_id.clone(),
                project_name: p.project_name.clone(),
                session: p.session.clone(),
                rows,
                rows_unchanged: false,
                has_more: p.has_more,
                loaded: p.loaded,
                loading_older: p.loading_older,
                error: p.error,
            }
        });

        let assist = UiAssistState {
            files: self.files_assist.as_ref().map(|f| UiFilesAssistState {
                pane_id: f.pane_id.clone(),
                query: f.query.clone(),
                loading: f.loading,
                files: f.files.clone(),
                truncated: f.truncated,
                error: f.error,
            }),
            skills: self.skills_assist.as_ref().map(|s| UiSkillsAssistState {
                pane_id: s.pane_id.clone(),
                loading: s.loading,
                loaded: s.loaded,
                prefix: s.prefix.clone(),
                skills: s.skills.clone(),
                error: s.error,
            }),
        };

        UiState {
            phase: self.phase,
            reject_reason: self.reject_reason,
            last_error: self.last_error.clone(),
            current_desktop_key: self.current_desktop_key.clone(),
            current_desktop_id: self.current_desktop_id.clone(),
            current_desktop_name: self.current_desktop_name.clone(),
            current_relay_display: self.current_relay_display.clone(),
            established_desktop_key: self.established_desktop_key.clone(),
            saved_desktops: self.saved_desktops.clone(),
            saved_desktops_rev: self.saved_desktops_rev,
            desktop_online: self.desktop_online,
            supports_history: self.supports_history,
            supports_terminal_view: self.supports_terminal_view,
            supports_input_assist: self.supports_input_assist,
            supports_attachments: self.supports_attachments,
            supports_question_batch: self.supports_question_batch,
            supports_agent_sessions: self.supports_agent_sessions,
            supports_terminal_stream: self.supports_terminal_stream,
            projects: self.projects.iter().map(Into::into).collect(),
            launchers: self.launchers.iter().map(Into::into).collect(),
            gui_drivers: self.gui_drivers.iter().map(Into::into).collect(),
            mirror,
            starting: self.starting.as_ref().map(|s| UiStartSessionState {
                request_id: s.request_id.clone(),
                mode: s.mode,
                project_name: s.project_name.clone(),
                resume_session_id: s.resume_session_id.clone(),
            }),
            start_error: self.start_error,
            history_list,
            history_preview,
            assist,
            attachments_by_pane: self.uploads.snapshot(),
            alerts: self.recent_alerts.clone(),
        }
    }

    fn start_connect(&mut self, auth: ConnectRequest) {
        self.teardown_connection(true);
        self.stopped = false;
        self.reject_reason = None;
        self.last_error = None;

        self.current_relay_ws_url = Some(auth.relay_ws_url.clone());
        self.current_relay_display = Some(auth.relay_display_url.clone());

        if let Some(ref did) = auth.target_desktop_id {
            let key = desktop_storage_key(&auth.relay_ws_url, did);
            let saved_name = self.find_saved(&key).and_then(|d| d.desktop_name.clone());
            self.current_desktop_key = Some(key);
            self.current_desktop_id = Some(did.clone());
            if saved_name.is_some() {
                self.current_desktop_name = saved_name;
            }
        }
        if let Some(ref cred) = auth.credential {
            self.active_credential = Some(cred.clone());
        }

        self.phase = if auth.pairing_code.is_some() {
            UiPhase::Pairing
        } else if self.reconnect_attempt > 0 {
            UiPhase::Reconnecting
        } else {
            UiPhase::Connecting
        };

        self.next_conn_id += 1;
        let conn_id = self.next_conn_id;
        let cmd_tx = self.cmd_tx.clone();
        let auth_for_task = auth.clone();
        let idle_timeout = self.idle_timeout;

        let task = tokio::spawn(async move {
            run_ws_connection(conn_id, auth_for_task, cmd_tx, idle_timeout).await;
        });

        self.conn = Some(ActiveConn {
            conn_id,
            outbound: None,
            task,
            auth,
            handshake_done: false,
        });
        self.emit();
    }

    fn fallback_credential_for_stale_code(
        &self,
        relay_ws_url: &str,
        target_desktop_id: Option<&str>,
    ) -> Option<UiSavedDesktop> {
        if let Some(did) = target_desktop_id {
            let key = desktop_storage_key(relay_ws_url, did);
            return self.find_saved(&key).cloned();
        }
        let same_relay: Vec<&UiSavedDesktop> = self
            .saved_desktops
            .iter()
            .filter(|d| d.relay_ws_url == relay_ws_url)
            .collect();
        if same_relay.len() == 1 {
            return Some(same_relay[0].clone());
        }
        None
    }

    fn schedule_reconnect(&mut self) {
        if self.stopped {
            return;
        }
        let Some(relay_ws_url) = self.current_relay_ws_url.clone() else {
            self.phase = UiPhase::Idle;
            self.emit();
            return;
        };
        // 没有可用凭证就无从重连，回落 Idle；真正取凭证在 `ReconnectDue` → `reconnect_current` 里。
        if self.current_reconnect_credential(&relay_ws_url).is_none() {
            self.phase = UiPhase::Idle;
            self.emit();
            return;
        }
        self.reconnect_attempt = self.reconnect_attempt.saturating_add(1);
        self.phase = UiPhase::Reconnecting;
        self.reconnect_gen = self.reconnect_gen.wrapping_add(1);
        let generation = self.reconnect_gen;
        let delay = backoff_duration(self.reconnect_attempt);
        let cmd_tx = self.cmd_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let _ = cmd_tx.send(ActorCmd::ReconnectDue { generation });
        });
        self.emit();
    }

    fn current_reconnect_credential(&self, relay_ws_url: &str) -> Option<(Option<String>, String)> {
        if let Some(ref key) = self.current_desktop_key {
            if let Some(saved) = self.find_saved(key) {
                return Some((Some(saved.desktop_id.clone()), saved.credential.clone()));
            }
        }
        if let Some(ref did) = self.current_desktop_id {
            let key = desktop_storage_key(relay_ws_url, did);
            if let Some(saved) = self.find_saved(&key) {
                return Some((Some(saved.desktop_id.clone()), saved.credential.clone()));
            }
        }
        self.active_credential
            .clone()
            .map(|c| (self.current_desktop_id.clone(), c))
    }

    fn handle_ws_message(&mut self, conn_id: u64, msg: RelayToMobile) {
        let Some(active_conn) = self.conn.as_mut() else {
            return;
        };
        if active_conn.conn_id != conn_id {
            return;
        }
        let conn_auth = active_conn.auth.clone();

        match msg {
            RelayToMobile::HelloAck {
                credential,
                desktop_id,
                desktop_name,
                ..
            } => {
                active_conn.handshake_done = true;
                self.reconnect_attempt = 0;
                self.last_error = None;
                self.reject_reason = None;

                let authoritative_name = desktop_id.is_some();
                self.relay_supports_multi_desktop = authoritative_name;

                let resolved_desktop_id = desktop_id
                    .or_else(|| conn_auth.target_desktop_id.clone())
                    .unwrap_or_else(|| DEFAULT_DESKTOP_ID.to_string());
                let resolved_credential = credential
                    .or_else(|| conn_auth.credential.clone())
                    .or_else(|| self.active_credential.clone());

                let desktop_key =
                    desktop_storage_key(&conn_auth.relay_ws_url, &resolved_desktop_id);

                let saved_entry = resolved_credential.as_ref().map(|cred| {
                    self.upsert_saved_desktop(
                        conn_auth.relay_ws_url.clone(),
                        conn_auth.relay_display_url.clone(),
                        resolved_desktop_id.clone(),
                        desktop_name.clone(),
                        cred.clone(),
                        authoritative_name,
                    )
                });

                if self
                    .established_desktop_key
                    .as_deref()
                    .is_some_and(|prev| prev != desktop_key)
                {
                    self.clear_desktop_session_state();
                }

                if let Some(mirror) = &mut self.mirror {
                    mirror.slot.reset_for_new_link();
                    mirror.pending_terminal_key_ids.clear();
                    mirror.pending_interrupt_ids.clear();
                    mirror.pending_legacy_batch = None;
                }

                self.current_desktop_key = Some(desktop_key.clone());
                self.current_desktop_id = Some(resolved_desktop_id);
                self.current_relay_ws_url = Some(conn_auth.relay_ws_url);
                self.current_relay_display = Some(conn_auth.relay_display_url);
                self.active_credential = resolved_credential;
                self.current_desktop_name = if authoritative_name {
                    desktop_name
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                } else {
                    desktop_name
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .or_else(|| saved_entry.and_then(|s| s.desktop_name))
                };
                self.established_desktop_key = Some(desktop_key);
                self.phase = UiPhase::Connected;
                self.emit();
            }

            RelayToMobile::HelloReject { reason } => {
                // 深链目标只在「换已存凭证回落重连同一台桌面」时保留，其它被拒路径一律丢弃。
                let pending_pane_id = self.pending_pane_id.take();
                self.stopped = true;
                self.teardown_connection(false);
                self.clear_desktop_session_state();

                if reason == MobileRejectReason::InvalidCredential {
                    let target_id = conn_auth
                        .target_desktop_id
                        .clone()
                        .or_else(|| self.current_desktop_id.clone());
                    if let Some(did) = target_id {
                        let key = desktop_storage_key(&conn_auth.relay_ws_url, &did);
                        self.remove_saved_desktop_entry(&key);
                    }
                    self.active_credential = None;
                }

                if reason == MobileRejectReason::InvalidPairingCode {
                    if let Some(fallback) = self.fallback_credential_for_stale_code(
                        &conn_auth.relay_ws_url,
                        conn_auth.target_desktop_id.as_deref(),
                    ) {
                        self.pending_pane_id = pending_pane_id;
                        self.start_connect(ConnectRequest {
                            relay_ws_url: fallback.relay_ws_url,
                            relay_display_url: fallback.relay_display_url,
                            pairing_code: None,
                            credential: Some(fallback.credential),
                            target_desktop_id: Some(fallback.desktop_id),
                            stale_code: true,
                        });
                        return;
                    }
                }

                let mapped =
                    if conn_auth.stale_code && reason == MobileRejectReason::InvalidCredential {
                        UiRejectReason::InvalidPairingCode
                    } else {
                        reason.into()
                    };
                self.phase = UiPhase::Rejected;
                self.reject_reason = Some(mapped);
                self.emit();
            }

            RelayToMobile::Revoked => {
                self.stopped = true;
                self.teardown_connection(false);
                self.active_credential = None;
                if let Some(key) = self.current_desktop_key.clone() {
                    self.remove_saved_desktop_entry(&key);
                }
                self.clear_desktop_session_state();
                self.phase = UiPhase::Revoked;
                self.emit();
            }

            RelayToMobile::Presence {
                desktop_online,
                desktop_name,
            } => {
                self.desktop_online = Some(desktop_online);
                if (desktop_name.is_some() || self.relay_supports_multi_desktop)
                    && self.current_desktop_key.is_some()
                {
                    let next_name = desktop_name
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                    self.current_desktop_name = next_name.clone();
                    if let Some(key) = self.current_desktop_key.clone() {
                        self.update_saved_name(&key, next_name);
                    }
                }
                if !desktop_online {
                    if self.starting.is_some() {
                        self.starting = None;
                        self.start_error = Some(UiStartError::DesktopOffline);
                    }
                    if let Some(mirror) = &mut self.mirror {
                        mirror
                            .slot
                            .expire(CommandUnknownCause::DesktopOffline, None);
                        mirror.pending_legacy_batch = None;
                    }
                    self.fail_pending_offline();
                    self.uploads.on_desktop_offline();
                }
                self.emit();
            }

            RelayToMobile::SessionsSnapshot {
                projects,
                launchers,
                gui_drivers,
                supports_history,
                supports_terminal_view,
                supports_input_assist,
                supports_attachments,
                supports_question_batch,
                supports_agent_sessions,
                supports_terminal_stream,
            } => {
                self.projects = projects;
                self.launchers = launchers;
                self.gui_drivers = gui_drivers;
                self.supports_history = supports_history;
                self.supports_terminal_view = supports_terminal_view;
                self.supports_input_assist = supports_input_assist;
                self.supports_attachments = supports_attachments;
                self.supports_question_batch = supports_question_batch;
                self.supports_agent_sessions = supports_agent_sessions;
                self.supports_terminal_stream = supports_terminal_stream;
                if !self.supports_terminal_stream {
                    self.terminal_stream.clear();
                }
                self.observe_pane_alerts(true);

                // 同步当前打开镜像的会话形态；若是 PC GUI 会话或重连到了旧桌面，强制回退到对话视图。
                if let Some(pane_id) = self.mirror.as_ref().map(|m| m.pane_id.clone()) {
                    let matched = self.find_pane(&pane_id).cloned();
                    if let Some(mirror) = &mut self.mirror {
                        if let Some(p) = matched {
                            mirror.session_kind = p.session_kind;
                            mirror.driver = p.driver;
                        }
                        if (!self.supports_terminal_view
                            || mirror.session_kind.as_deref() == Some("agent"))
                            && mirror.view_mode == UiMirrorViewMode::Terminal
                        {
                            mirror.view_mode = UiMirrorViewMode::Chat;
                            mirror.terminal_screen = None;
                            mirror.terminal_loaded = false;
                            self.terminal_stream.clear();
                        }
                    }
                }

                // 重连恢复后桌面端的订阅已清空，重订阅当前打开的未关闭镜像（及终端视图）。
                if let Some(mirror) = &self.mirror {
                    if !mirror.closed {
                        self.send_ws(MobileToRelay::SubscribePane {
                            pane_id: mirror.pane_id.clone(),
                        });
                        if mirror.view_mode == UiMirrorViewMode::Terminal
                            && self.supports_terminal_view
                            && mirror.session_kind.as_deref() != Some("agent")
                        {
                            if self.supports_terminal_stream {
                                let resume =
                                    self.terminal_stream.resume_cursor_for(&mirror.pane_id);
                                self.send_ws(MobileToRelay::SubscribeTerminalStream {
                                    pane_id: mirror.pane_id.clone(),
                                    resume,
                                });
                            } else {
                                self.send_ws(MobileToRelay::SubscribeTerminal {
                                    pane_id: mirror.pane_id.clone(),
                                });
                            }
                        }
                    }
                }

                // 若在途的历史请求因重连丢包，自动补发一次；并恢复附件队列与清理陈旧上传。
                self.resync_pending_history();
                let upload_effects = self.uploads.resume_after_snapshot(self.upload_link_ready());
                self.apply_upload_effects(upload_effects);

                self.on_projects_changed();

                if let Some(target_pane) = self.pending_pane_id.take() {
                    if let Some(pane) = self.find_pane(&target_pane).cloned() {
                        self.open_mirror_internal(pane.pane_id, pane.title);
                    }
                }

                self.emit();
            }

            RelayToMobile::SessionsDelta {
                upserts,
                removed_project_ids,
            } => {
                let removed: HashSet<String> = removed_project_ids.into_iter().collect();
                let mut upsert_map: HashMap<String, MobileProject> = upserts
                    .into_iter()
                    .map(|p| (p.project_id.clone(), p))
                    .collect();

                let mut next = Vec::with_capacity(self.projects.len() + upsert_map.len());
                for p in std::mem::take(&mut self.projects) {
                    if removed.contains(&p.project_id) {
                        continue;
                    }
                    if let Some(updated) = upsert_map.remove(&p.project_id) {
                        next.push(updated);
                    } else {
                        next.push(p);
                    }
                }
                next.extend(upsert_map.into_values());
                self.projects = next;
                self.observe_pane_alerts(false);
                self.on_projects_changed();
                self.emit();
            }

            RelayToMobile::MirrorSnapshot {
                pane_id,
                messages,
                has_more,
            } => {
                if let Some(mirror) = &mut self.mirror {
                    if mirror.pane_id == pane_id {
                        let merged = merge_mirror_snapshot(
                            &mirror.messages,
                            mirror.has_more,
                            messages,
                            has_more,
                        );
                        mirror.messages = merged.messages;
                        mirror.has_more = merged.has_more;
                        mirror.loaded = true;
                        mirror.loading_older = false;
                        self.emit();
                    }
                }
            }

            RelayToMobile::MirrorAppend { pane_id, messages } => {
                if let Some(mirror) = &mut self.mirror {
                    if mirror.pane_id == pane_id
                        && append_mirror_messages(&mut mirror.messages, messages)
                    {
                        self.emit();
                    }
                }
            }

            RelayToMobile::MirrorUpsert { pane_id, messages } => {
                if let Some(mirror) = &mut self.mirror {
                    if mirror.pane_id == pane_id
                        && upsert_mirror_messages(&mut mirror.messages, messages)
                    {
                        self.emit();
                    }
                }
            }

            RelayToMobile::MirrorHistory {
                pane_id,
                messages,
                has_more,
            } => {
                if let Some(mirror) = &mut self.mirror {
                    if mirror.pane_id == pane_id {
                        prepend_older_mirror_messages(&mut mirror.messages, messages);
                        mirror.has_more = has_more;
                        mirror.loading_older = false;
                        self.emit();
                    }
                }
            }

            RelayToMobile::PaneClosed { pane_id } => {
                if let Some(mirror) = &mut self.mirror {
                    if mirror.pane_id == pane_id {
                        mirror.closed = true;
                        mirror.pending_legacy_batch = None;
                        self.emit();
                    }
                }
            }

            RelayToMobile::CommandReceipt {
                pane_id,
                command_id,
                ok,
                reason,
            } => {
                // 在镜像路由之前处理附件清理：即使镜像页已关也照样收拾本次带出的附件。
                let upload_changed = self.uploads.handle_command_receipt(&command_id, ok, reason);
                let mut mirror_changed = false;
                let mut next_legacy: Option<(String, u64, String, u32, u32)> = None;
                if let Some(mirror) = &mut self.mirror {
                    if mirror.pane_id == pane_id {
                        if mirror.pending_terminal_key_ids.remove(&command_id)
                            || mirror.pending_interrupt_ids.remove(&command_id)
                        {
                            if !ok {
                                mirror.slot.receipt = Some(CommandReceiptView {
                                    command_id,
                                    status: CommandReceiptStatus::Failed { reason },
                                });
                                mirror_changed = true;
                            }
                        } else if mirror.slot.settle(&command_id, ok, reason) {
                            mirror_changed = true;
                            if !ok {
                                mirror.pending_legacy_batch = None;
                            } else if let Some(batch) = mirror.pending_legacy_batch.as_mut() {
                                if let Some((qi, oi)) = batch.remaining.pop_front() {
                                    let seq = batch.seq;
                                    let qid = batch.question_id.clone();
                                    if batch.remaining.is_empty() {
                                        mirror.pending_legacy_batch = None;
                                    }
                                    let next_cmd = Uuid::new_v4().to_string();
                                    mirror.slot.begin_answer(next_cmd.clone(), seq, 1);
                                    next_legacy = Some((next_cmd, seq, qid, qi, oi));
                                } else {
                                    mirror.pending_legacy_batch = None;
                                }
                            }
                        }
                    }
                }
                if let Some((next_cmd, seq, qid, qi, oi)) = next_legacy {
                    self.send_ws(MobileToRelay::AnswerQuestion {
                        pane_id,
                        command_id: next_cmd.clone(),
                        seq,
                        question_id: qid,
                        question_index: qi,
                        option_index: oi,
                    });
                    self.arm_command_timeout(next_cmd);
                }
                if upload_changed || mirror_changed {
                    self.emit();
                }
            }

            RelayToMobile::StartSessionReceipt {
                request_id,
                ok,
                pane_id,
                reason,
            } => {
                let matches = self
                    .starting
                    .as_ref()
                    .is_some_and(|s| s.request_id == request_id);
                if !matches {
                    return;
                }
                if !ok {
                    self.starting = None;
                    self.start_error =
                        Some(reason.unwrap_or(StartSessionFailReason::SpawnFailed).into());
                    self.emit();
                    return;
                }
                if let Some(starting) = &mut self.starting {
                    starting.pane_id = pane_id;
                }
                self.on_projects_changed();
                self.emit();
            }

            RelayToMobile::TerminalScreen {
                pane_id,
                cols,
                rows,
                cursor_row,
                cursor_col,
                cursor_visible,
                alt_screen,
                lines,
            } => {
                if let Some(mirror) = &mut self.mirror {
                    if mirror.pane_id == pane_id {
                        mirror.terminal_loaded = true;
                        mirror.terminal_screen = Some(UiTerminalScreen {
                            cols,
                            rows,
                            cursor_row,
                            cursor_col,
                            cursor_visible,
                            alt_screen,
                            lines: lines.iter().map(Into::into).collect(),
                        });
                        self.emit();
                    }
                }
            }

            RelayToMobile::TerminalStreamReset {
                pane_id,
                epoch,
                seq,
                cols,
                rows,
                data,
            } => {
                let matches = self.mirror.as_ref().is_some_and(|m| {
                    m.pane_id == pane_id && m.view_mode == UiMirrorViewMode::Terminal
                });
                if matches {
                    let action = self
                        .terminal_stream
                        .apply_reset(pane_id, epoch, seq, cols, rows, &data);
                    let newly_loaded = self.mirror.as_mut().is_some_and(|m| {
                        if !m.terminal_loaded {
                            m.terminal_loaded = true;
                            true
                        } else {
                            false
                        }
                    });
                    if newly_loaded {
                        self.emit();
                    }
                    self.apply_stream_action(action);
                }
            }

            RelayToMobile::TerminalStreamData {
                pane_id,
                epoch,
                seq,
                end_seq,
                data,
                sync_release,
            } => {
                let matches = self.mirror.as_ref().is_some_and(|m| {
                    m.pane_id == pane_id && m.view_mode == UiMirrorViewMode::Terminal
                });
                if matches {
                    let action = self.terminal_stream.apply_data(
                        &pane_id,
                        epoch,
                        seq,
                        end_seq,
                        &data,
                        sync_release,
                    );
                    self.apply_stream_action(action);
                }
            }

            RelayToMobile::TerminalStreamDigest {
                pane_id,
                epoch,
                seq,
                digest,
            } => {
                let matches = self.mirror.as_ref().is_some_and(|m| {
                    m.pane_id == pane_id && m.view_mode == UiMirrorViewMode::Terminal
                });
                if matches {
                    let action = self
                        .terminal_stream
                        .apply_digest(&pane_id, epoch, seq, &digest);
                    self.apply_stream_action(action);
                }
            }

            RelayToMobile::SessionHistory {
                request_id,
                project_id: _,
                ok,
                sessions,
                reason,
            } => {
                if let Some(list) = &mut self.history_list {
                    if list.request_id.as_deref() == Some(request_id.as_str()) {
                        list.request_id = None;
                        list.loading = false;
                        if ok {
                            list.sessions = sessions.iter().map(Into::into).collect();
                            list.error = None;
                        } else {
                            list.error =
                                Some(reason.unwrap_or(HistoryFailReason::ReadFailed).into());
                        }
                        self.emit();
                    }
                }
            }

            RelayToMobile::SessionContent {
                request_id,
                project_id: _,
                session_id: _,
                ok,
                messages,
                has_more,
                reason,
            } => {
                if let Some(preview) = &mut self.history_preview {
                    if preview.request_id.as_deref() == Some(request_id.as_str()) {
                        preview.request_id = None;
                        if ok {
                            if preview.loading_older {
                                prepend_older_mirror_messages(&mut preview.messages, messages);
                            } else {
                                preview.messages = messages;
                            }
                            preview.has_more = has_more;
                            preview.loaded = true;
                            preview.loading_older = false;
                            preview.error = None;
                        } else {
                            preview.loading_older = false;
                            preview.error =
                                Some(reason.unwrap_or(HistoryFailReason::ReadFailed).into());
                        }
                        self.emit();
                    }
                }
            }

            RelayToMobile::ProjectFiles {
                request_id,
                pane_id,
                ok,
                files,
                truncated,
                reason,
            } => {
                if let Some(cur) = &mut self.files_assist {
                    if cur.request_id.as_deref() == Some(request_id.as_str())
                        && cur.pane_id == pane_id
                    {
                        cur.request_id = None;
                        cur.loading = false;
                        if ok {
                            cur.files = files.iter().map(Into::into).collect();
                            cur.truncated = truncated;
                            cur.error = None;
                        } else {
                            cur.files.clear();
                            cur.truncated = false;
                            cur.error = Some(reason.unwrap_or(AssistFailReason::ReadFailed).into());
                        }
                        self.emit();
                    }
                }
            }

            RelayToMobile::ProjectSkills {
                request_id,
                pane_id,
                ok,
                prefix,
                skills,
                reason,
            } => {
                if let Some(cur) = &mut self.skills_assist {
                    if cur.request_id.as_deref() == Some(request_id.as_str())
                        && cur.pane_id == pane_id
                    {
                        cur.request_id = None;
                        cur.loading = false;
                        cur.loaded = ok;
                        cur.prefix = if prefix.is_empty() {
                            "/".into()
                        } else {
                            prefix
                        };
                        if ok {
                            cur.skills = skills.iter().map(Into::into).collect();
                            cur.error = None;
                        } else {
                            cur.skills.clear();
                            cur.error = Some(reason.unwrap_or(AssistFailReason::ReadFailed).into());
                        }
                        self.emit();
                    }
                }
            }

            RelayToMobile::UploadAck {
                upload_id,
                ok,
                next_seq,
                reason,
            } => {
                let link_ready = self.upload_link_ready();
                let (changed, effects) = self
                    .uploads
                    .handle_ack(&upload_id, ok, next_seq, reason, link_ready);
                self.apply_upload_effects(effects);
                if changed {
                    self.emit();
                }
            }

            RelayToMobile::UploadResult {
                upload_id,
                ok,
                reason,
                detail,
            } => {
                let link_ready = self.upload_link_ready();
                let (changed, effects) = self
                    .uploads
                    .handle_result(&upload_id, ok, reason, detail, link_ready);
                self.apply_upload_effects(effects);
                if changed {
                    self.emit();
                }
            }
        }
    }

    fn on_projects_changed(&mut self) {
        // 同步镜像页标题与会话形态
        if let Some(pane_id) = self.mirror.as_ref().map(|m| m.pane_id.clone()) {
            if let Some(pane) = self.find_pane(&pane_id).cloned() {
                if let Some(mirror) = &mut self.mirror {
                    if mirror.title != pane.title {
                        mirror.title = pane.title;
                    }
                    mirror.session_kind = pane.session_kind;
                    mirror.driver = pane.driver;
                    if mirror.session_kind.as_deref() == Some("agent")
                        && mirror.view_mode == UiMirrorViewMode::Terminal
                    {
                        mirror.view_mode = UiMirrorViewMode::Chat;
                        mirror.terminal_screen = None;
                        mirror.terminal_loaded = false;
                        self.terminal_stream.clear();
                    }
                }
            }
        }

        // 若正在等待新发起或恢复的会话起来，一旦出现在活跃列表就自动进入它的镜像页
        if let Some(target_pane_id) = self.starting.as_ref().and_then(|s| s.pane_id.clone()) {
            if let Some(pane) = self.find_pane(&target_pane_id).cloned() {
                let resumed_id = self
                    .starting
                    .as_ref()
                    .and_then(|s| s.resume_session_id.clone());
                self.starting = None;
                self.start_error = None;
                self.history_preview = None;
                if let (Some(rid), Some(list)) = (resumed_id, &mut self.history_list) {
                    for s in &mut list.sessions {
                        if s.session_id == rid {
                            s.live_pane_id = Some(pane.pane_id.clone());
                        }
                    }
                }
                self.open_mirror_internal(pane.pane_id, pane.title);
            }
        }
    }

    fn open_mirror_internal(&mut self, pane_id: String, title: String) {
        if let Some(prev) = &self.mirror {
            if prev.pane_id == pane_id && !prev.closed {
                return;
            }
            if prev.view_mode == UiMirrorViewMode::Terminal && self.supports_terminal_view {
                self.send_ws(MobileToRelay::UnsubscribeTerminal {
                    pane_id: prev.pane_id.clone(),
                });
            }
            self.send_ws(MobileToRelay::UnsubscribePane {
                pane_id: prev.pane_id.clone(),
            });
        }
        self.terminal_stream.clear();
        self.reset_assist_state();
        let pane_meta = self.find_pane(&pane_id).cloned();
        self.mirror = Some(InternalMirror {
            pane_id: pane_id.clone(),
            title,
            session_kind: pane_meta.as_ref().and_then(|p| p.session_kind.clone()),
            driver: pane_meta.as_ref().and_then(|p| p.driver.clone()),
            messages: Vec::new(),
            has_more: false,
            loaded: false,
            loading_older: false,
            closed: false,
            slot: CommandSlot::default(),
            view_mode: UiMirrorViewMode::Chat,
            terminal_screen: None,
            terminal_loaded: false,
            pending_terminal_key_ids: HashSet::new(),
            pending_interrupt_ids: HashSet::new(),
            pending_legacy_batch: None,
        });
        if self.phase == UiPhase::Connected {
            self.send_ws(MobileToRelay::SubscribePane { pane_id });
        }
    }

    fn mirror_ready(&self) -> bool {
        self.phase == UiPhase::Connected
            && self.desktop_online != Some(false)
            && self.mirror.as_ref().is_some_and(|m| !m.closed)
    }

    fn arm_command_timeout(&self, command_id: String) {
        let cmd_tx = self.cmd_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(COMMAND_RECEIPT_TIMEOUT).await;
            let _ = cmd_tx.send(ActorCmd::CommandTimeout { command_id });
        });
    }

    fn apply_stream_action(&self, action: StreamAction) {
        match action {
            StreamAction::None => {}
            StreamAction::SendAck {
                pane_id,
                epoch,
                seq,
            } => {
                self.send_ws(MobileToRelay::TerminalStreamAck {
                    pane_id,
                    epoch,
                    seq,
                });
            }
            StreamAction::ScheduleAck { pane_id } => {
                let cmd_tx = self.cmd_tx.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(ACK_TIME_THRESHOLD).await;
                    let _ = cmd_tx.send(ActorCmd::TerminalStreamAckDue { pane_id });
                });
            }
            StreamAction::Resubscribe { pane_id, resume } => {
                if self.phase == UiPhase::Connected {
                    self.send_ws(MobileToRelay::SubscribeTerminalStream { pane_id, resume });
                }
            }
        }
    }

    fn arm_start_timeout(&self, request_id: String) {
        let cmd_tx = self.cmd_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(START_SESSION_TIMEOUT).await;
            let _ = cmd_tx.send(ActorCmd::StartTimeout { request_id });
        });
    }

    fn reconnect_current(&mut self, reset_backoff: bool) {
        let Some(relay_ws_url) = self.current_relay_ws_url.clone() else {
            return;
        };
        let Some(relay_display_url) = self.current_relay_display.clone() else {
            return;
        };
        let Some((target_desktop_id, credential)) =
            self.current_reconnect_credential(&relay_ws_url)
        else {
            return;
        };
        if reset_backoff {
            self.reconnect_attempt = 0;
        }
        self.start_connect(ConnectRequest {
            relay_ws_url,
            relay_display_url,
            pairing_code: None,
            credential: Some(credential),
            target_desktop_id,
            stale_code: false,
        });
    }

    fn handle_cmd(&mut self, cmd: ActorCmd) -> bool {
        match cmd {
            ActorCmd::Subscribe(listener) => {
                self.listener = Some(listener);
                self.emit();
            }

            ActorCmd::Bootstrap {
                saved_desktops,
                active_desktop_key,
            } => {
                // 重新灌入设备列表即重选目标桌面，之前挂起的深链目标不再适用
                self.pending_pane_id = None;
                self.saved_desktops = saved_desktops;
                self.sort_saved_desktops();

                let target = active_desktop_key
                    .as_deref()
                    .and_then(|k| self.find_saved(k))
                    .or_else(|| self.saved_desktops.first())
                    .cloned();

                if let Some(desktop) = target {
                    self.reconnect_attempt = 0;
                    self.current_desktop_key = Some(desktop.key.clone());
                    self.current_desktop_id = Some(desktop.desktop_id.clone());
                    self.current_desktop_name = desktop.desktop_name.clone();
                    self.start_connect(ConnectRequest {
                        relay_ws_url: desktop.relay_ws_url,
                        relay_display_url: desktop.relay_display_url,
                        pairing_code: None,
                        credential: Some(desktop.credential),
                        target_desktop_id: Some(desktop.desktop_id),
                        stale_code: false,
                    });
                } else {
                    self.phase = UiPhase::Idle;
                    self.emit();
                }
            }

            ActorCmd::PairWithLink { raw_link, reply } => match parse_pairing_link(&raw_link) {
                Err(err) => {
                    // 与「无可连接桌面」分支同一口径：最新一次深链解析失败时不保留旧目标
                    self.pending_pane_id = None;
                    let _ = reply.send(Err(err));
                }
                Ok(parsed) => {
                    // 深链目标 pane 只挂在「确实会去连接 / 已连接」的那台桌面上：每个分支各自决定，
                    // 报错分支必须清掉，否则会被之后任意一台桌面的快照误用。
                    let link_pane_id = parsed.pane_id.clone();

                    if let Some(code) = parsed.pairing_code {
                        self.reconnect_attempt = 0;
                        self.clear_desktop_session_state();
                        self.pending_pane_id = link_pane_id;
                        self.current_desktop_key = parsed
                            .desktop_id
                            .as_deref()
                            .map(|did| desktop_storage_key(&parsed.relay_ws_url, did));
                        self.current_desktop_id = parsed.desktop_id.clone();
                        self.current_desktop_name = None;
                        self.active_credential = None;
                        self.start_connect(ConnectRequest {
                            relay_ws_url: parsed.relay_ws_url,
                            relay_display_url: parsed.relay_display_url,
                            pairing_code: Some(code),
                            credential: None,
                            target_desktop_id: parsed.desktop_id,
                            stale_code: false,
                        });
                        let _ = reply.send(Ok(()));
                    } else if let Some(saved) = self.fallback_credential_for_stale_code(
                        &parsed.relay_ws_url,
                        parsed.desktop_id.as_deref(),
                    ) {
                        // 纯深链或无配对码链接：若本机已有对应桌面端凭证则直接切过去。
                        let switching = self.current_desktop_key.as_deref() != Some(&saved.key);
                        if !switching && self.phase == UiPhase::Connected {
                            if let Some(target_pane) = link_pane_id.as_deref() {
                                if let Some(pane) = self.find_pane(target_pane).cloned() {
                                    self.pending_pane_id = None;
                                    self.open_mirror_internal(pane.pane_id, pane.title);
                                    self.emit();
                                    let _ = reply.send(Ok(()));
                                    return true;
                                }
                            } else {
                                self.pending_pane_id = None;
                                let _ = reply.send(Ok(()));
                                return true;
                            }
                        }
                        if switching {
                            self.clear_desktop_session_state();
                        }
                        self.pending_pane_id = link_pane_id;
                        self.reconnect_attempt = 0;
                        self.current_desktop_key = Some(saved.key.clone());
                        self.current_desktop_id = Some(saved.desktop_id.clone());
                        self.current_desktop_name = saved.desktop_name.clone();
                        self.start_connect(ConnectRequest {
                            relay_ws_url: saved.relay_ws_url,
                            relay_display_url: saved.relay_display_url,
                            pairing_code: None,
                            credential: Some(saved.credential),
                            target_desktop_id: Some(saved.desktop_id),
                            stale_code: false,
                        });
                        let _ = reply.send(Ok(()));
                    } else {
                        // 不会连接任何桌面：深链目标不得残留到当前（或之后）桌面的快照里
                        self.pending_pane_id = None;
                        let _ = reply.send(Err(
                            "Pairing link missing #pair= code and no saved desktop matches this relay"
                                .into(),
                        ));
                    }
                }
            },

            ActorCmd::SwitchDesktop { desktop_key } => {
                if self.current_desktop_key.as_deref() == Some(&desktop_key)
                    && self.phase == UiPhase::Connected
                {
                    return true;
                }
                let Some(desktop) = self.find_saved(&desktop_key).cloned() else {
                    return true;
                };
                self.reconnect_attempt = 0;
                self.clear_desktop_session_state();
                self.current_desktop_key = Some(desktop.key.clone());
                self.current_desktop_id = Some(desktop.desktop_id.clone());
                self.current_desktop_name = desktop.desktop_name.clone();
                self.bump_saved_rev();
                self.start_connect(ConnectRequest {
                    relay_ws_url: desktop.relay_ws_url,
                    relay_display_url: desktop.relay_display_url,
                    pairing_code: None,
                    credential: Some(desktop.credential),
                    target_desktop_id: Some(desktop.desktop_id),
                    stale_code: false,
                });
            }

            ActorCmd::RemoveDesktop { desktop_key } => {
                let was_current = self.current_desktop_key.as_deref() == Some(&desktop_key);
                if !self.remove_saved_desktop_entry(&desktop_key) {
                    return true;
                }
                if !was_current {
                    self.emit();
                    return true;
                }
                self.teardown_connection(false);
                self.clear_desktop_session_state();
                self.active_credential = None;

                if let Some(next) = self.saved_desktops.first().cloned() {
                    self.reconnect_attempt = 0;
                    self.current_desktop_key = Some(next.key.clone());
                    self.current_desktop_id = Some(next.desktop_id.clone());
                    self.current_desktop_name = next.desktop_name.clone();
                    self.start_connect(ConnectRequest {
                        relay_ws_url: next.relay_ws_url,
                        relay_display_url: next.relay_display_url,
                        pairing_code: None,
                        credential: Some(next.credential),
                        target_desktop_id: Some(next.desktop_id),
                        stale_code: false,
                    });
                } else {
                    self.stopped = true;
                    self.current_desktop_key = None;
                    self.current_desktop_id = None;
                    self.current_desktop_name = None;
                    self.current_relay_ws_url = None;
                    self.current_relay_display = None;
                    self.phase = UiPhase::Idle;
                    self.emit();
                }
            }

            ActorCmd::RetryNow => {
                if self.stopped {
                    return true;
                }
                self.reconnect_current(true);
            }

            ActorCmd::RefreshSessions => {
                if self.stopped || self.phase == UiPhase::Pairing {
                    return true;
                }
                // 已连接且有在途 / 排队上传时不拆连接：强制重连会让上传从头重传、
                // 待回执指令落成「结果未知」（与 `OnAppResumed` 同一道保护）。
                if self.phase == UiPhase::Connected && self.uploads.has_in_flight() {
                    return true;
                }
                self.reconnect_current(true);
            }

            ActorCmd::OnAppResumed { background_ms } => {
                if self.stopped || self.phase == UiPhase::Idle || self.phase == UiPhase::Pairing {
                    return true;
                }
                if self.phase == UiPhase::Reconnecting
                    || (background_ms >= STALE_AFTER_HIDDEN_MS && !self.uploads.has_in_flight())
                {
                    self.reconnect_current(true);
                }
            }

            ActorCmd::OpenMirror { pane_id, title } => {
                self.open_mirror_internal(pane_id, title);
                self.emit();
            }

            ActorCmd::CloseMirror => {
                if let Some(prev) = self.mirror.take() {
                    self.terminal_stream.clear();
                    if self.phase == UiPhase::Connected {
                        if prev.view_mode == UiMirrorViewMode::Terminal
                            && self.supports_terminal_view
                        {
                            self.send_ws(MobileToRelay::UnsubscribeTerminal {
                                pane_id: prev.pane_id.clone(),
                            });
                        }
                        self.send_ws(MobileToRelay::UnsubscribePane {
                            pane_id: prev.pane_id,
                        });
                    }
                    self.reset_assist_state();
                    self.emit();
                }
            }

            ActorCmd::LoadOlderMirror => {
                let req = self.mirror.as_mut().and_then(|m| {
                    if !m.has_more || m.loading_older || m.messages.is_empty() {
                        return None;
                    }
                    if self.phase != UiPhase::Connected || self.desktop_online == Some(false) {
                        return None;
                    }
                    let before_seq = m.messages.first()?.seq;
                    m.loading_older = true;
                    Some((m.pane_id.clone(), before_seq))
                });
                if let Some((pane_id, before_seq)) = req {
                    self.send_ws(MobileToRelay::RequestMirrorHistory {
                        pane_id,
                        before_seq,
                    });
                    self.emit();
                }
            }

            ActorCmd::SendCommand {
                text,
                attachments,
                reply,
            } => {
                let trimmed = text.trim().to_string();
                if (trimmed.is_empty() && attachments.is_empty()) || !self.mirror_ready() {
                    let _ = reply.send(None);
                    return true;
                }
                let pane_id = self.mirror.as_ref().unwrap().pane_id.clone();
                if !attachments.is_empty()
                    && (!self.supports_attachments
                        || !self.uploads.are_all_ready(&pane_id, &attachments))
                {
                    let _ = reply.send(None);
                    return true;
                }
                let slot_busy = self
                    .mirror
                    .as_ref()
                    .is_some_and(|m| m.slot.pending_command_id.is_some());
                if slot_busy {
                    let _ = reply.send(None);
                    return true;
                }
                let command_id = Uuid::new_v4().to_string();
                self.mirror
                    .as_mut()
                    .unwrap()
                    .slot
                    .begin(command_id.clone(), None);
                self.uploads.note_command_send(
                    command_id.clone(),
                    pane_id.clone(),
                    attachments.clone(),
                );
                self.send_ws(MobileToRelay::MobileCommand {
                    pane_id,
                    command_id: command_id.clone(),
                    text: trimmed,
                    attachments,
                });
                self.arm_command_timeout(command_id.clone());
                self.emit();
                let _ = reply.send(Some(command_id));
            }

            ActorCmd::AnswerQuestion {
                seq,
                question_id,
                question_index,
                option_index,
                reply,
            } => {
                if question_id.is_empty() || !self.mirror_ready() {
                    let _ = reply.send(false);
                    return true;
                }
                let slot_busy = self
                    .mirror
                    .as_ref()
                    .is_some_and(|m| m.slot.pending_command_id.is_some());
                if slot_busy {
                    let _ = reply.send(false);
                    return true;
                }
                let pane_id = self.mirror.as_ref().unwrap().pane_id.clone();
                let command_id = Uuid::new_v4().to_string();
                self.mirror
                    .as_mut()
                    .unwrap()
                    .slot
                    .begin(command_id.clone(), Some(seq));
                self.send_ws(MobileToRelay::AnswerQuestion {
                    pane_id,
                    command_id: command_id.clone(),
                    seq,
                    question_id,
                    question_index,
                    option_index,
                });
                self.arm_command_timeout(command_id);
                self.emit();
                let _ = reply.send(true);
            }

            ActorCmd::AnswerQuestionBatch {
                seq,
                question_id,
                answers,
                reply,
            } => {
                if question_id.is_empty() || answers.is_empty() || !self.mirror_ready() {
                    let _ = reply.send(false);
                    return true;
                }
                let slot_busy = self
                    .mirror
                    .as_ref()
                    .is_some_and(|m| m.slot.pending_command_id.is_some());
                if slot_busy {
                    let _ = reply.send(false);
                    return true;
                }
                let pane_id = self.mirror.as_ref().unwrap().pane_id.clone();

                if self.supports_question_batch {
                    let wire_answers: Vec<QuestionAnswerItem> = answers
                        .into_iter()
                        .map(|a| QuestionAnswerItem {
                            option_indices: a.option_indices,
                            custom_text: a
                                .custom_text
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty()),
                        })
                        .collect();
                    let count = wire_answers.len() as u32;
                    let command_id = Uuid::new_v4().to_string();
                    let mirror = self.mirror.as_mut().unwrap();
                    mirror.pending_legacy_batch = None;
                    mirror.slot.begin_answer(command_id.clone(), seq, count);
                    self.send_ws(MobileToRelay::AnswerQuestionBatch {
                        pane_id,
                        command_id: command_id.clone(),
                        seq,
                        question_id,
                        answers: wire_answers,
                    });
                    self.arm_command_timeout(command_id);
                    self.emit();
                    let _ = reply.send(true);
                } else {
                    // 旧中转 / 旧桌面降级：仅接受纯单选且无自定义文本，按序逐题发 AnswerQuestion
                    let mut steps: VecDeque<(u32, u32)> = VecDeque::with_capacity(answers.len());
                    for (qi, ans) in answers.iter().enumerate() {
                        let has_custom = ans
                            .custom_text
                            .as_deref()
                            .is_some_and(|s| !s.trim().is_empty());
                        if ans.option_indices.len() != 1 || has_custom {
                            let _ = reply.send(false);
                            return true;
                        }
                        steps.push_back((qi as u32, ans.option_indices[0]));
                    }
                    let Some((first_qi, first_oi)) = steps.pop_front() else {
                        let _ = reply.send(false);
                        return true;
                    };
                    let command_id = Uuid::new_v4().to_string();
                    let mirror = self.mirror.as_mut().unwrap();
                    mirror.slot.begin_answer(command_id.clone(), seq, 1);
                    mirror.pending_legacy_batch = (!steps.is_empty()).then(|| LegacyAnswerBatch {
                        seq,
                        question_id: question_id.clone(),
                        remaining: steps,
                    });
                    self.send_ws(MobileToRelay::AnswerQuestion {
                        pane_id,
                        command_id: command_id.clone(),
                        seq,
                        question_id,
                        question_index: first_qi,
                        option_index: first_oi,
                    });
                    self.arm_command_timeout(command_id);
                    self.emit();
                    let _ = reply.send(true);
                }
            }

            ActorCmd::ReplyApproval {
                request_id,
                action,
                reason,
                suggestion_payload,
                reply,
            } => {
                if !self.mirror_ready()
                    || request_id.trim().is_empty()
                    || self
                        .mirror
                        .as_ref()
                        .is_none_or(|m| m.slot.pending_command_id.is_some())
                {
                    let _ = reply.send(false);
                    return true;
                }
                let command_id = Uuid::new_v4().to_string();
                let pane_id = {
                    let mirror = self.mirror.as_mut().unwrap();
                    mirror.slot.begin(command_id.clone(), None);
                    mirror.pane_id.clone()
                };
                let cleaned_reason = reason.and_then(|r| {
                    let t = r.trim();
                    (!t.is_empty()).then(|| t.to_string())
                });
                let ok = self.send_ws(MobileToRelay::ReplyApproval {
                    pane_id,
                    command_id: command_id.clone(),
                    request_id,
                    action: action.into(),
                    reason: cleaned_reason,
                    suggestion_payload,
                });
                if ok {
                    self.arm_command_timeout(command_id);
                } else if let Some(mirror) = &mut self.mirror {
                    mirror.slot.expire(CommandUnknownCause::Disconnected, None);
                }
                self.emit();
                let _ = reply.send(ok);
            }

            ActorCmd::InterruptSession { reply } => {
                if !self.mirror_ready()
                    || self
                        .mirror
                        .as_ref()
                        .is_none_or(|m| m.session_kind.as_deref() != Some("agent"))
                {
                    let _ = reply.send(false);
                    return true;
                }
                let command_id = Uuid::new_v4().to_string();
                let pane_id = {
                    let mirror = self.mirror.as_mut().unwrap();
                    if mirror.pending_interrupt_ids.len() > 64 {
                        mirror.pending_interrupt_ids.clear();
                    }
                    mirror.pending_interrupt_ids.insert(command_id.clone());
                    mirror.pane_id.clone()
                };
                let ok = self.send_ws(MobileToRelay::InterruptSession {
                    pane_id,
                    command_id,
                });
                let _ = reply.send(ok);
            }

            ActorCmd::ClearCommandReceipt => {
                if let Some(mirror) = &mut self.mirror {
                    if mirror.slot.receipt.take().is_some() {
                        self.emit();
                    }
                }
            }

            ActorCmd::SetMirrorViewMode { mode } => {
                let Some(mirror) = &mut self.mirror else {
                    return true;
                };
                if mode == UiMirrorViewMode::Terminal
                    && (!self.supports_terminal_view
                        || mirror.session_kind.as_deref() == Some("agent"))
                {
                    return true;
                }
                if mirror.view_mode == mode {
                    return true;
                }
                let pane_id = mirror.pane_id.clone();
                let closed = mirror.closed;
                mirror.view_mode = mode;
                if mode == UiMirrorViewMode::Terminal {
                    if self.supports_terminal_stream {
                        mirror.terminal_loaded = self.terminal_stream.is_loaded_for(&pane_id);
                        if !closed && self.phase == UiPhase::Connected {
                            let resume = self.terminal_stream.resume_cursor_for(&pane_id);
                            self.send_ws(MobileToRelay::SubscribeTerminalStream {
                                pane_id,
                                resume,
                            });
                        }
                    } else {
                        mirror.terminal_loaded = mirror.terminal_screen.is_some();
                        if !closed && self.phase == UiPhase::Connected {
                            self.send_ws(MobileToRelay::SubscribeTerminal { pane_id });
                        }
                    }
                } else {
                    self.terminal_stream.clear();
                    if self.supports_terminal_stream {
                        mirror.terminal_loaded = false;
                    }
                    if self.phase == UiPhase::Connected {
                        self.send_ws(MobileToRelay::UnsubscribeTerminal { pane_id });
                    }
                }
                self.emit();
            }

            ActorCmd::SendTerminalKey { key, reply } => {
                if !self.mirror_ready()
                    || self
                        .mirror
                        .as_ref()
                        .is_some_and(|m| m.session_kind.as_deref() == Some("agent"))
                {
                    let _ = reply.send(false);
                    return true;
                }
                let command_id = Uuid::new_v4().to_string();
                let pane_id = {
                    let mirror = self.mirror.as_mut().unwrap();
                    if mirror.pending_terminal_key_ids.len() > 64 {
                        mirror.pending_terminal_key_ids.clear();
                    }
                    mirror.pending_terminal_key_ids.insert(command_id.clone());
                    mirror.pane_id.clone()
                };
                let ok = self.send_ws(MobileToRelay::SendTerminalKey {
                    pane_id,
                    command_id,
                    key: key.into(),
                });
                let _ = reply.send(ok);
            }

            ActorCmd::SendTerminalScroll { lines, reply } => {
                if lines == 0
                    || !self.mirror_ready()
                    || self
                        .mirror
                        .as_ref()
                        .is_some_and(|m| m.session_kind.as_deref() == Some("agent"))
                {
                    let _ = reply.send(false);
                    return true;
                }
                let command_id = Uuid::new_v4().to_string();
                let pane_id = {
                    let mirror = self.mirror.as_mut().unwrap();
                    if mirror.pending_terminal_key_ids.len() > 64 {
                        mirror.pending_terminal_key_ids.clear();
                    }
                    mirror.pending_terminal_key_ids.insert(command_id.clone());
                    mirror.pane_id.clone()
                };
                let ok = self.send_ws(MobileToRelay::TerminalScroll {
                    pane_id,
                    command_id,
                    lines,
                });
                let _ = reply.send(ok);
            }

            ActorCmd::RenamePane {
                pane_id,
                title,
                reply,
            } => {
                if self.phase != UiPhase::Connected || self.desktop_online == Some(false) {
                    let _ = reply.send(false);
                    return true;
                }
                let ok = self.send_ws(MobileToRelay::RenamePane {
                    pane_id,
                    title: title.trim().to_string(),
                });
                let _ = reply.send(ok);
            }

            ActorCmd::StartAiSession {
                project_id,
                project_name,
                launcher_id,
                reply,
            } => {
                if self.starting.is_some()
                    || self.phase != UiPhase::Connected
                    || self.desktop_online == Some(false)
                {
                    let _ = reply.send(false);
                    return true;
                }
                let request_id = Uuid::new_v4().to_string();
                self.starting = Some(InternalStart {
                    request_id: request_id.clone(),
                    mode: UiStartMode::Start,
                    project_name,
                    pane_id: None,
                    resume_session_id: None,
                });
                self.start_error = None;
                self.send_ws(MobileToRelay::StartAiSession {
                    request_id: request_id.clone(),
                    project_id,
                    launcher_id,
                });
                self.arm_start_timeout(request_id);
                self.emit();
                let _ = reply.send(true);
            }

            ActorCmd::StartGuiSession {
                project_id,
                project_name,
                driver,
                reply,
            } => {
                if self.starting.is_some()
                    || self.phase != UiPhase::Connected
                    || self.desktop_online == Some(false)
                {
                    let _ = reply.send(false);
                    return true;
                }
                let request_id = Uuid::new_v4().to_string();
                self.starting = Some(InternalStart {
                    request_id: request_id.clone(),
                    mode: UiStartMode::Start,
                    project_name,
                    pane_id: None,
                    resume_session_id: None,
                });
                self.start_error = None;
                self.send_ws(MobileToRelay::StartGuiSession {
                    request_id: request_id.clone(),
                    project_id,
                    driver,
                });
                self.arm_start_timeout(request_id);
                self.emit();
                let _ = reply.send(true);
            }

            ActorCmd::ResumeAiSession {
                project_id,
                project_name,
                session,
                reply,
            } => {
                if let Some(live_id) = session.live_pane_id.as_deref() {
                    if let Some(live) = self.find_pane(live_id).cloned() {
                        self.history_preview = None;
                        self.open_mirror_internal(live.pane_id, live.title);
                        self.emit();
                        let _ = reply.send(true);
                        return true;
                    }
                }
                if !session.can_resume
                    || self.starting.is_some()
                    || self.phase != UiPhase::Connected
                    || self.desktop_online == Some(false)
                {
                    let _ = reply.send(false);
                    return true;
                }
                let request_id = Uuid::new_v4().to_string();
                self.starting = Some(InternalStart {
                    request_id: request_id.clone(),
                    mode: UiStartMode::Resume,
                    project_name,
                    pane_id: None,
                    resume_session_id: Some(session.session_id.clone()),
                });
                self.start_error = None;
                self.send_ws(MobileToRelay::ResumeAiSession {
                    request_id: request_id.clone(),
                    project_id,
                    agent: session.agent,
                    session_id: session.session_id,
                });
                self.arm_start_timeout(request_id);
                self.emit();
                let _ = reply.send(true);
            }

            ActorCmd::ClearStartError => {
                if self.start_error.take().is_some() {
                    self.emit();
                }
            }

            ActorCmd::OpenProjectHistory {
                project_id,
                project_name,
            } => {
                self.history_preview = None;
                if self.phase != UiPhase::Connected || self.desktop_online == Some(false) {
                    self.history_list = Some(InternalHistoryList {
                        project_id,
                        project_name,
                        request_id: None,
                        loading: false,
                        sessions: Vec::new(),
                        error: Some(UiHistoryFailReason::DesktopOffline),
                    });
                    self.emit();
                    return true;
                }
                let request_id = Uuid::new_v4().to_string();
                self.history_list = Some(InternalHistoryList {
                    project_id: project_id.clone(),
                    project_name,
                    request_id: Some(request_id.clone()),
                    loading: true,
                    sessions: Vec::new(),
                    error: None,
                });
                self.send_ws(MobileToRelay::RequestSessionHistory {
                    request_id: request_id.clone(),
                    project_id,
                });
                self.arm_history_list_timeout(request_id);
                self.emit();
            }

            ActorCmd::RefreshProjectHistory => {
                let Some(project_id) = self.history_list.as_ref().map(|h| h.project_id.clone())
                else {
                    return true;
                };
                if self.phase != UiPhase::Connected || self.desktop_online == Some(false) {
                    if let Some(list) = &mut self.history_list {
                        list.request_id = None;
                        list.loading = false;
                        list.error = Some(UiHistoryFailReason::DesktopOffline);
                    }
                    self.emit();
                    return true;
                }
                let request_id = Uuid::new_v4().to_string();
                if let Some(list) = &mut self.history_list {
                    list.request_id = Some(request_id.clone());
                    list.loading = true;
                    list.error = None;
                }
                self.send_ws(MobileToRelay::RequestSessionHistory {
                    request_id: request_id.clone(),
                    project_id,
                });
                self.arm_history_list_timeout(request_id);
                self.emit();
            }

            ActorCmd::CloseProjectHistory => {
                if self.history_list.take().is_some() || self.history_preview.take().is_some() {
                    self.emit();
                }
            }

            ActorCmd::OpenHistoryPreview {
                project_id,
                project_name,
                session,
            } => {
                if self.phase != UiPhase::Connected || self.desktop_online == Some(false) {
                    self.history_preview = Some(InternalHistoryPreview {
                        project_id,
                        project_name,
                        session,
                        request_id: None,
                        messages: Vec::new(),
                        has_more: false,
                        loaded: false,
                        loading_older: false,
                        error: Some(UiHistoryFailReason::DesktopOffline),
                    });
                    self.emit();
                    return true;
                }
                let request_id = Uuid::new_v4().to_string();
                let agent = session.agent.clone();
                let session_id = session.session_id.clone();
                self.history_preview = Some(InternalHistoryPreview {
                    project_id: project_id.clone(),
                    project_name,
                    session,
                    request_id: Some(request_id.clone()),
                    messages: Vec::new(),
                    has_more: false,
                    loaded: false,
                    loading_older: false,
                    error: None,
                });
                self.send_ws(MobileToRelay::RequestSessionContent {
                    request_id: request_id.clone(),
                    project_id,
                    agent,
                    session_id,
                    before_seq: None,
                });
                self.arm_history_preview_timeout(request_id);
                self.emit();
            }

            ActorCmd::LoadOlderHistoryPreview => {
                if self.phase != UiPhase::Connected || self.desktop_online == Some(false) {
                    return true;
                }
                let req = self.history_preview.as_mut().and_then(|p| {
                    if !p.has_more || p.request_id.is_some() || p.messages.is_empty() {
                        return None;
                    }
                    let before_seq = p.messages.first()?.seq;
                    let request_id = Uuid::new_v4().to_string();
                    p.request_id = Some(request_id.clone());
                    p.loading_older = true;
                    p.error = None;
                    Some((
                        request_id,
                        p.project_id.clone(),
                        p.session.agent.clone(),
                        p.session.session_id.clone(),
                        before_seq,
                    ))
                });
                if let Some((request_id, project_id, agent, session_id, before_seq)) = req {
                    self.send_ws(MobileToRelay::RequestSessionContent {
                        request_id: request_id.clone(),
                        project_id,
                        agent,
                        session_id,
                        before_seq: Some(before_seq),
                    });
                    self.arm_history_preview_timeout(request_id);
                    self.emit();
                }
            }

            ActorCmd::CloseHistoryPreview => {
                if self.history_preview.take().is_some() {
                    self.emit();
                }
            }

            ActorCmd::RequestProjectFiles { pane_id, query } => {
                if !self.supports_input_assist {
                    return true;
                }
                if self.phase != UiPhase::Connected || self.desktop_online == Some(false) {
                    self.files_assist = Some(InternalFilesAssist {
                        pane_id,
                        query,
                        request_id: None,
                        loading: false,
                        files: Vec::new(),
                        truncated: false,
                        error: Some(UiAssistFailReason::DesktopOffline),
                    });
                    self.emit();
                    return true;
                }
                let (prev_files, prev_truncated) = self
                    .files_assist
                    .as_ref()
                    .filter(|f| f.pane_id == pane_id)
                    .map(|f| (f.files.clone(), f.truncated))
                    .unwrap_or_default();
                let request_id = Uuid::new_v4().to_string();
                self.files_assist = Some(InternalFilesAssist {
                    pane_id: pane_id.clone(),
                    query: query.clone(),
                    request_id: Some(request_id.clone()),
                    loading: true,
                    files: prev_files,
                    truncated: prev_truncated,
                    error: None,
                });
                self.send_ws(MobileToRelay::RequestProjectFiles {
                    request_id: request_id.clone(),
                    pane_id,
                    query,
                });
                self.arm_files_assist_timeout(request_id);
                self.emit();
            }

            ActorCmd::RequestProjectSkills { pane_id, force } => {
                if !self.supports_input_assist {
                    return true;
                }
                if !force
                    && self
                        .skills_assist
                        .as_ref()
                        .is_some_and(|s| s.pane_id == pane_id && (s.loaded || s.loading))
                {
                    return true;
                }
                if self.phase != UiPhase::Connected || self.desktop_online == Some(false) {
                    self.skills_assist = Some(InternalSkillsAssist {
                        pane_id,
                        request_id: None,
                        loading: false,
                        loaded: false,
                        prefix: "/".into(),
                        skills: Vec::new(),
                        error: Some(UiAssistFailReason::DesktopOffline),
                    });
                    self.emit();
                    return true;
                }
                let (prev_prefix, prev_skills) = self
                    .skills_assist
                    .as_ref()
                    .filter(|s| s.pane_id == pane_id)
                    .map(|s| (s.prefix.clone(), s.skills.clone()))
                    .unwrap_or_else(|| ("/".into(), Vec::new()));
                let request_id = Uuid::new_v4().to_string();
                self.skills_assist = Some(InternalSkillsAssist {
                    pane_id: pane_id.clone(),
                    request_id: Some(request_id.clone()),
                    loading: true,
                    loaded: false,
                    prefix: prev_prefix,
                    skills: prev_skills,
                    error: None,
                });
                self.send_ws(MobileToRelay::RequestProjectSkills {
                    request_id: request_id.clone(),
                    pane_id,
                });
                self.arm_skills_assist_timeout(request_id);
                self.emit();
            }

            ActorCmd::AddAttachments { pane_id, files } => {
                let link_ready = self.upload_link_ready();
                let effects = self.uploads.add_files(pane_id, files, link_ready);
                self.apply_upload_effects(effects);
                self.emit();
            }

            ActorCmd::RemoveAttachment { pane_id, id } => {
                let link_ready = self.upload_link_ready();
                let (changed, effects) = self.uploads.remove(&pane_id, &id, link_ready);
                self.apply_upload_effects(effects);
                if changed {
                    self.emit();
                }
            }

            ActorCmd::RetryAttachment { pane_id, id } => {
                let link_ready = self.upload_link_ready();
                let (changed, effects) = self.uploads.retry(&pane_id, &id, link_ready);
                self.apply_upload_effects(effects);
                if changed {
                    self.emit();
                }
            }

            ActorCmd::WsEstablished { conn_id, outbound } => {
                if let Some(conn) = &mut self.conn {
                    if conn.conn_id == conn_id {
                        conn.outbound = Some(outbound);
                    }
                }
            }

            ActorCmd::WsMessage { conn_id, msg } => {
                self.handle_ws_message(conn_id, msg);
            }

            ActorCmd::WsClosed { conn_id, error } => {
                let is_current = self.conn.as_ref().is_some_and(|c| c.conn_id == conn_id);
                if !is_current {
                    return true;
                }
                let was_pairing_without_ack = self
                    .conn
                    .as_ref()
                    .is_some_and(|c| !c.handshake_done && c.auth.pairing_code.is_some());
                self.conn = None;
                if let Some(mirror) = &mut self.mirror {
                    mirror.slot.expire(CommandUnknownCause::Disconnected, None);
                    mirror.pending_terminal_key_ids.clear();
                    mirror.pending_interrupt_ids.clear();
                    mirror.pending_legacy_batch = None;
                }
                self.fail_pending_assist_offline();
                self.uploads.on_link_lost();
                if let Some(err) = error {
                    self.last_error = Some(err);
                }
                if was_pairing_without_ack {
                    // 首次扫码连不上中转（例如地址错、局域网不通）：回落到可重试的错误提示而不死循环。
                    // 这次配对不会再连，随链接带来的深链目标一并作废。
                    self.stopped = true;
                    self.pending_pane_id = None;
                    self.phase = UiPhase::Idle;
                    self.emit();
                    return true;
                }
                self.schedule_reconnect();
            }

            ActorCmd::ReconnectDue { generation } => {
                if generation != self.reconnect_gen || self.stopped {
                    return true;
                }
                self.reconnect_current(false);
            }

            ActorCmd::CommandTimeout { command_id } => {
                if let Some(mirror) = &mut self.mirror {
                    if mirror
                        .slot
                        .expire(CommandUnknownCause::Timeout, Some(&command_id))
                    {
                        mirror.pending_legacy_batch = None;
                        self.emit();
                    }
                }
            }

            ActorCmd::StartTimeout { request_id } => {
                if self
                    .starting
                    .as_ref()
                    .is_some_and(|s| s.request_id == request_id)
                {
                    self.starting = None;
                    self.start_error = Some(UiStartError::Timeout);
                    self.emit();
                }
            }

            ActorCmd::HistoryListTimeout { request_id } => {
                if let Some(list) = &mut self.history_list {
                    if list.request_id.as_deref() == Some(request_id.as_str()) {
                        list.request_id = None;
                        list.loading = false;
                        list.error = Some(UiHistoryFailReason::Timeout);
                        self.emit();
                    }
                }
            }

            ActorCmd::HistoryPreviewTimeout { request_id } => {
                if let Some(preview) = &mut self.history_preview {
                    if preview.request_id.as_deref() == Some(request_id.as_str()) {
                        preview.request_id = None;
                        preview.loading_older = false;
                        preview.error = Some(UiHistoryFailReason::Timeout);
                        self.emit();
                    }
                }
            }

            // 补全请求超时：只认仍在途的那一条（被新请求取代或已回应的旧计时器按 request_id 对不上而忽略）；
            // 与断线收敛同一口径，保留上一份结果、只摘掉 loading 并标错误。
            ActorCmd::FilesAssistTimeout { request_id } => {
                if let Some(files) = &mut self.files_assist {
                    if files.request_id.as_deref() == Some(request_id.as_str()) {
                        files.request_id = None;
                        files.loading = false;
                        files.error = Some(UiAssistFailReason::Timeout);
                        self.emit();
                    }
                }
            }

            ActorCmd::SkillsAssistTimeout { request_id } => {
                if let Some(skills) = &mut self.skills_assist {
                    if skills.request_id.as_deref() == Some(request_id.as_str()) {
                        skills.request_id = None;
                        skills.loading = false;
                        skills.error = Some(UiAssistFailReason::Timeout);
                        self.emit();
                    }
                }
            }

            ActorCmd::UploadChunkRead {
                token,
                upload_id,
                seq,
                result,
            } => {
                if self.uploads.active_token() != Some(token) {
                    return true;
                }
                match result {
                    Ok(data) => {
                        self.send_ws(MobileToRelay::UploadChunk {
                            upload_id,
                            seq,
                            data,
                        });
                        self.apply_upload_effects(vec![UploadEffect::ArmTimeout {
                            token,
                            secs: UPLOAD_ACK_TIMEOUT_SECS,
                        }]);
                    }
                    Err(err) => {
                        let link_ready = self.upload_link_ready();
                        let (changed, effects) = self
                            .uploads
                            .handle_chunk_read_failed(token, err, link_ready);
                        self.apply_upload_effects(effects);
                        if changed {
                            self.emit();
                        }
                    }
                }
            }

            ActorCmd::UploadTimeout { token } => {
                let link_ready = self.upload_link_ready();
                let (changed, effects) = self.uploads.handle_timeout(token, link_ready);
                self.apply_upload_effects(effects);
                if changed {
                    self.emit();
                }
            }

            ActorCmd::TerminalStreamAckDue { pane_id } => {
                if self.phase == UiPhase::Connected {
                    if let Some((epoch, seq)) = self.terminal_stream.flush_scheduled_ack(&pane_id) {
                        self.send_ws(MobileToRelay::TerminalStreamAck {
                            pane_id,
                            epoch,
                            seq,
                        });
                    }
                }
            }

            ActorCmd::Shutdown => {
                self.stopped = true;
                self.terminal_stream.clear();
                self.teardown_connection(false);
                return false;
            }
        }
        true
    }
}

async fn run_ws_connection(
    conn_id: u64,
    auth: ConnectRequest,
    cmd_tx: mpsc::UnboundedSender<ActorCmd>,
    idle_timeout: Duration,
) {
    let connect_res = tokio::time::timeout(
        HANDSHAKE_TIMEOUT,
        tokio_tungstenite::connect_async(&auth.relay_ws_url),
    )
    .await;

    let ws_stream = match connect_res {
        Ok(Ok((stream, _))) => stream,
        Ok(Err(e)) => {
            let _ = cmd_tx.send(ActorCmd::WsClosed {
                conn_id,
                error: Some(format!("Connection failed: {e}")),
            });
            return;
        }
        Err(_) => {
            let _ = cmd_tx.send(ActorCmd::WsClosed {
                conn_id,
                error: Some("Connection timed out".into()),
            });
            return;
        }
    };

    let (mut sink, mut stream) = ws_stream.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<MobileToRelay>();
    let (pong_tx, mut pong_rx) = mpsc::unbounded_channel::<Vec<u8>>();

    let hello = MobileToRelay::Hello {
        protocol_version: PROTOCOL_VERSION,
        pairing_code: auth.pairing_code.clone(),
        credential: auth.credential.clone(),
    };
    let hello_json = match serde_json::to_string(&hello) {
        Ok(s) => s,
        Err(e) => {
            let _ = cmd_tx.send(ActorCmd::WsClosed {
                conn_id,
                error: Some(format!("Serialize hello failed: {e}")),
            });
            return;
        }
    };

    if let Err(e) = sink.send(WsMessage::Text(hello_json.into())).await {
        let _ = cmd_tx.send(ActorCmd::WsClosed {
            conn_id,
            error: Some(format!("Send hello failed: {e}")),
        });
        return;
    }

    let _ = cmd_tx.send(ActorCmd::WsEstablished {
        conn_id,
        outbound: out_tx,
    });

    // 写协程：顺序转发应用层消息与 Ping 对应的 Pong。
    let writer = tokio::spawn(async move {
        loop {
            tokio::select! {
                Some(payload) = pong_rx.recv() => {
                    if sink.send(WsMessage::Pong(payload.into())).await.is_err() {
                        break;
                    }
                }
                Some(msg) = out_rx.recv() => {
                    let Ok(json) = serde_json::to_string(&msg) else {
                        continue;
                    };
                    if sink.send(WsMessage::Text(json.into())).await.is_err() {
                        break;
                    }
                }
                else => break,
            }
        }
    });

    // 握手限时：在 HANDSHAKE_TIMEOUT 内必须收到首条文本协议消息（HelloAck / HelloReject）。
    let mut handshake_received = false;
    let handshake_deadline = tokio::time::sleep(HANDSHAKE_TIMEOUT);
    tokio::pin!(handshake_deadline);

    // 读空闲看门狗：握手完成后才生效，每收到一帧（任何类型）就顺延；超时即按断线处理，
    // 交给 Actor 走 `WsClosed` → 退避重连（半开连接下 `stream.next()` 会永久挂起）。
    let idle_deadline = tokio::time::sleep(idle_timeout);
    tokio::pin!(idle_deadline);

    let close_error = loop {
        tokio::select! {
            // 先看握手限时、再读帧、最后才看空闲看门狗：进程被挂起后恢复时，
            // 若 socket 里已有缓冲的帧，先消费它们（顺延看门狗）再判空闲，避免误判断线。
            biased;
            _ = &mut handshake_deadline, if !handshake_received => {
                break Some("Handshake timed out".into());
            }
            next = stream.next() => {
                if matches!(next, Some(Ok(_))) {
                    idle_deadline
                        .as_mut()
                        .reset(tokio::time::Instant::now() + idle_timeout);
                }
                match next {
                    Some(Ok(WsMessage::Text(text))) => {
                        if let Ok(parsed) = serde_json::from_str::<RelayToMobile>(&text) {
                            handshake_received = true;
                            if cmd_tx.send(ActorCmd::WsMessage { conn_id, msg: parsed }).is_err() {
                                break None;
                            }
                        }
                    }
                    Some(Ok(WsMessage::Ping(payload))) => {
                        let _ = pong_tx.send(payload.to_vec());
                    }
                    Some(Ok(WsMessage::Pong(_))) => {}
                    Some(Ok(WsMessage::Binary(_))) => {}
                    Some(Ok(WsMessage::Frame(_))) => {}
                    Some(Ok(WsMessage::Close(_))) => {
                        break None;
                    }
                    Some(Err(e)) => {
                        break Some(format!("WebSocket error: {e}"));
                    }
                    None => {
                        break None;
                    }
                }
            }
            _ = &mut idle_deadline, if handshake_received => {
                break Some(IDLE_TIMEOUT_ERROR.into());
            }
        }
    };

    writer.abort();
    let _ = cmd_tx.send(ActorCmd::WsClosed {
        conn_id,
        error: close_error,
    });
}

/// 轻量终端刷新回调：返回 `false` 表示下游已关闭，推送协程自动退出。
pub type TerminalTickListener = Box<dyn Fn(i64) -> bool + Send + Sync + 'static>;

/// 进程内客户端句柄（供 FRB 与集成测试共同使用）。
pub struct MobileClientCore {
    cmd_tx: mpsc::UnboundedSender<ActorCmd>,
    terminal_stream: Arc<TerminalStreamStore>,
    tick_cancel: Mutex<Option<tokio::sync::watch::Sender<bool>>>,
}

impl MobileClientCore {
    pub fn new() -> Self {
        Self::with_idle_timeout(DEFAULT_IDLE_TIMEOUT)
    }

    /// 以自定义读空闲看门狗时长构造（仅供集成测试把 75s 缩短到毫秒级；生产一律走 [`Self::new`]）。
    #[doc(hidden)]
    pub fn with_idle_timeout(idle_timeout: Duration) -> Self {
        let rt = shared_runtime();
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
        let actor_tx = cmd_tx.clone();
        let terminal_stream = Arc::new(TerminalStreamStore::new());
        let actor_stream = Arc::clone(&terminal_stream);
        rt.spawn(async move {
            let mut state = ActorState::new(actor_tx, idle_timeout, actor_stream);
            while let Some(cmd) = cmd_rx.recv().await {
                if !state.handle_cmd(cmd) {
                    break;
                }
            }
        });
        Self {
            cmd_tx,
            terminal_stream,
            tick_cancel: Mutex::new(None),
        }
    }

    /// 订阅流式终端本地模拟器的轻量刷新信号（≤ 30Hz 合并推送，新订阅自动停掉旧订阅）。
    pub fn subscribe_terminal_ticks(&self, listener: TerminalTickListener) {
        let (cancel_tx, mut cancel_rx) = tokio::sync::watch::channel(false);
        {
            let mut guard = self.tick_cancel.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(prev) = guard.replace(cancel_tx) {
                let _ = prev.send(true);
            }
        }
        let store = Arc::clone(&self.terminal_stream);
        shared_runtime().spawn(async move {
            let mut last_sent = store.current_tick();
            let mut last_emit = tokio::time::Instant::now() - TICK_COALESCE_INTERVAL;
            if !listener(last_sent as i64) {
                return;
            }
            loop {
                let next = tokio::select! {
                    n = store.wait_tick_change(last_sent) => n,
                    _ = cancel_rx.changed() => return,
                };
                // 前沿立推 + 30Hz 节流：距上次推送不足 33ms 时补齐剩余间隔再合并推最新代数
                let elapsed = last_emit.elapsed();
                if elapsed < TICK_COALESCE_INTERVAL {
                    tokio::select! {
                        _ = tokio::time::sleep(TICK_COALESCE_INTERVAL - elapsed) => {}
                        _ = cancel_rx.changed() => return,
                    }
                }
                let latest = store.current_tick().max(next);
                if latest != last_sent {
                    last_sent = latest;
                    last_emit = tokio::time::Instant::now();
                    if !listener(latest as i64) {
                        return;
                    }
                }
            }
        });
    }

    pub fn terminal_viewport(&self, max_rows: u32) -> Option<UiTerminalViewport> {
        self.terminal_stream.viewport(max_rows)
    }

    pub fn terminal_scroll(&self, lines: i32) {
        self.terminal_stream.scroll(lines);
    }

    pub fn terminal_scroll_to_bottom(&self) {
        self.terminal_stream.scroll_to_bottom();
    }

    pub fn terminal_text(&self, reflow: bool) -> String {
        self.terminal_stream.text(reflow)
    }

    pub async fn send_terminal_scroll(&self, lines: i32) -> bool {
        let (tx, rx) = tokio::sync::oneshot::channel();
        if self
            .cmd_tx
            .send(ActorCmd::SendTerminalScroll { lines, reply: tx })
            .is_err()
        {
            return false;
        }
        rx.await.unwrap_or(false)
    }

    pub fn set_listener(&self, listener: StateListener) {
        let _ = self.cmd_tx.send(ActorCmd::Subscribe(listener));
    }

    pub fn bootstrap(
        &self,
        saved_desktops: Vec<UiSavedDesktop>,
        active_desktop_key: Option<String>,
    ) {
        let _ = self.cmd_tx.send(ActorCmd::Bootstrap {
            saved_desktops,
            active_desktop_key,
        });
    }

    pub async fn pair_with_link(&self, raw_link: String) -> Result<(), String> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.cmd_tx
            .send(ActorCmd::PairWithLink {
                raw_link,
                reply: tx,
            })
            .map_err(|_| "Client stopped".to_string())?;
        rx.await.map_err(|_| "Client stopped".to_string())?
    }

    pub fn switch_desktop(&self, desktop_key: String) {
        let _ = self.cmd_tx.send(ActorCmd::SwitchDesktop { desktop_key });
    }

    pub fn remove_desktop(&self, desktop_key: String) {
        let _ = self.cmd_tx.send(ActorCmd::RemoveDesktop { desktop_key });
    }

    pub fn retry_now(&self) {
        let _ = self.cmd_tx.send(ActorCmd::RetryNow);
    }

    pub fn refresh_sessions(&self) {
        let _ = self.cmd_tx.send(ActorCmd::RefreshSessions);
    }

    pub fn on_app_resumed(&self, background_ms: i64) {
        let _ = self.cmd_tx.send(ActorCmd::OnAppResumed { background_ms });
    }

    pub fn open_mirror(&self, pane_id: String, title: String) {
        let _ = self.cmd_tx.send(ActorCmd::OpenMirror { pane_id, title });
    }

    pub fn close_mirror(&self) {
        let _ = self.cmd_tx.send(ActorCmd::CloseMirror);
    }

    pub fn load_older_mirror(&self) {
        let _ = self.cmd_tx.send(ActorCmd::LoadOlderMirror);
    }

    pub async fn send_command(&self, text: String, attachments: Vec<String>) -> Option<String> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        if self
            .cmd_tx
            .send(ActorCmd::SendCommand {
                text,
                attachments,
                reply: tx,
            })
            .is_err()
        {
            return None;
        }
        rx.await.ok().flatten()
    }

    pub async fn answer_question(
        &self,
        seq: i64,
        question_id: String,
        question_index: u32,
        option_index: u32,
    ) -> bool {
        if seq < 0 {
            return false;
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        if self
            .cmd_tx
            .send(ActorCmd::AnswerQuestion {
                seq: seq as u64,
                question_id,
                question_index,
                option_index,
                reply: tx,
            })
            .is_err()
        {
            return false;
        }
        rx.await.unwrap_or(false)
    }

    pub async fn answer_question_batch(
        &self,
        seq: i64,
        question_id: String,
        answers: Vec<UiQuestionAnswerItem>,
    ) -> bool {
        if seq < 0 || answers.is_empty() {
            return false;
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        if self
            .cmd_tx
            .send(ActorCmd::AnswerQuestionBatch {
                seq: seq as u64,
                question_id,
                answers,
                reply: tx,
            })
            .is_err()
        {
            return false;
        }
        rx.await.unwrap_or(false)
    }

    pub async fn reply_approval(
        &self,
        request_id: String,
        action: UiApprovalAction,
        reason: Option<String>,
        suggestion_payload: Option<String>,
    ) -> bool {
        let (tx, rx) = tokio::sync::oneshot::channel();
        if self
            .cmd_tx
            .send(ActorCmd::ReplyApproval {
                request_id,
                action,
                reason,
                suggestion_payload,
                reply: tx,
            })
            .is_err()
        {
            return false;
        }
        rx.await.unwrap_or(false)
    }

    pub async fn interrupt_session(&self) -> bool {
        let (tx, rx) = tokio::sync::oneshot::channel();
        if self
            .cmd_tx
            .send(ActorCmd::InterruptSession { reply: tx })
            .is_err()
        {
            return false;
        }
        rx.await.unwrap_or(false)
    }

    pub fn clear_command_receipt(&self) {
        let _ = self.cmd_tx.send(ActorCmd::ClearCommandReceipt);
    }

    pub fn set_mirror_view_mode(&self, mode: UiMirrorViewMode) {
        let _ = self.cmd_tx.send(ActorCmd::SetMirrorViewMode { mode });
    }

    pub async fn send_terminal_key(&self, key: UiTerminalKey) -> bool {
        let (tx, rx) = tokio::sync::oneshot::channel();
        if self
            .cmd_tx
            .send(ActorCmd::SendTerminalKey { key, reply: tx })
            .is_err()
        {
            return false;
        }
        rx.await.unwrap_or(false)
    }

    pub async fn rename_pane(&self, pane_id: String, title: String) -> bool {
        let (tx, rx) = tokio::sync::oneshot::channel();
        if self
            .cmd_tx
            .send(ActorCmd::RenamePane {
                pane_id,
                title,
                reply: tx,
            })
            .is_err()
        {
            return false;
        }
        rx.await.unwrap_or(false)
    }

    pub async fn start_ai_session(
        &self,
        project_id: String,
        project_name: String,
        launcher_id: String,
    ) -> bool {
        let (tx, rx) = tokio::sync::oneshot::channel();
        if self
            .cmd_tx
            .send(ActorCmd::StartAiSession {
                project_id,
                project_name,
                launcher_id,
                reply: tx,
            })
            .is_err()
        {
            return false;
        }
        rx.await.unwrap_or(false)
    }

    pub async fn start_gui_session(
        &self,
        project_id: String,
        project_name: String,
        driver: String,
    ) -> bool {
        let (tx, rx) = tokio::sync::oneshot::channel();
        if self
            .cmd_tx
            .send(ActorCmd::StartGuiSession {
                project_id,
                project_name,
                driver,
                reply: tx,
            })
            .is_err()
        {
            return false;
        }
        rx.await.unwrap_or(false)
    }

    pub async fn resume_ai_session(
        &self,
        project_id: String,
        project_name: String,
        session: UiHistorySession,
    ) -> bool {
        let (tx, rx) = tokio::sync::oneshot::channel();
        if self
            .cmd_tx
            .send(ActorCmd::ResumeAiSession {
                project_id,
                project_name,
                session,
                reply: tx,
            })
            .is_err()
        {
            return false;
        }
        rx.await.unwrap_or(false)
    }

    pub fn clear_start_error(&self) {
        let _ = self.cmd_tx.send(ActorCmd::ClearStartError);
    }

    pub fn open_project_history(&self, project_id: String, project_name: String) {
        let _ = self.cmd_tx.send(ActorCmd::OpenProjectHistory {
            project_id,
            project_name,
        });
    }

    pub fn refresh_project_history(&self) {
        let _ = self.cmd_tx.send(ActorCmd::RefreshProjectHistory);
    }

    pub fn close_project_history(&self) {
        let _ = self.cmd_tx.send(ActorCmd::CloseProjectHistory);
    }

    pub fn open_history_preview(
        &self,
        project_id: String,
        project_name: String,
        session: UiHistorySession,
    ) {
        let _ = self.cmd_tx.send(ActorCmd::OpenHistoryPreview {
            project_id,
            project_name,
            session,
        });
    }

    pub fn load_older_history_preview(&self) {
        let _ = self.cmd_tx.send(ActorCmd::LoadOlderHistoryPreview);
    }

    pub fn close_history_preview(&self) {
        let _ = self.cmd_tx.send(ActorCmd::CloseHistoryPreview);
    }

    pub fn request_project_files(&self, pane_id: String, query: String) {
        let _ = self
            .cmd_tx
            .send(ActorCmd::RequestProjectFiles { pane_id, query });
    }

    pub fn request_project_skills(&self, pane_id: String, force: bool) {
        let _ = self
            .cmd_tx
            .send(ActorCmd::RequestProjectSkills { pane_id, force });
    }

    pub fn add_attachments(&self, pane_id: String, files: Vec<UiUploadFileInput>) {
        let _ = self
            .cmd_tx
            .send(ActorCmd::AddAttachments { pane_id, files });
    }

    pub fn remove_attachment(&self, pane_id: String, id: String) {
        let _ = self.cmd_tx.send(ActorCmd::RemoveAttachment { pane_id, id });
    }

    pub fn retry_attachment(&self, pane_id: String, id: String) {
        let _ = self.cmd_tx.send(ActorCmd::RetryAttachment { pane_id, id });
    }
}

impl Default for MobileClientCore {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for MobileClientCore {
    fn drop(&mut self) {
        if let Some(cancel) = self
            .tick_cancel
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = cancel.send(true);
        }
        let _ = self.cmd_tx.send(ActorCmd::Shutdown);
    }
}

/// Actor 状态机单测：直接驱动 `ActorState`，不起真实 WebSocket。
///
/// 测试体内不 `.await`，单线程测试运行时里 `tokio::spawn` 出来的连接 / 计时任务永远不会被调度，
/// 结束时随运行时一起丢弃；需要的「超时到点」由测试直接投递对应的 `ActorCmd`。
#[cfg(test)]
mod tests {
    use mt_relay_protocol::{MobileProjectFile, MobileSkillItem};

    use super::*;

    /// 不可达的本机端口：即便连接任务被调度也只会立刻失败，不碰外网 / DNS。
    const RELAY: &str = "ws://127.0.0.1:9/ws/mobile";

    fn saved(desktop_id: &str) -> UiSavedDesktop {
        UiSavedDesktop {
            key: desktop_storage_key(RELAY, desktop_id),
            relay_ws_url: RELAY.into(),
            relay_display_url: "127.0.0.1:9".into(),
            desktop_id: desktop_id.into(),
            desktop_name: None,
            credential: format!("cred-{desktop_id}"),
            updated_at_ms: 1,
        }
    }

    fn conn_id(state: &ActorState) -> u64 {
        state.conn.as_ref().expect("active conn").conn_id
    }

    /// 以「已与 `desktop_id` 握手完成、桌面端在线」的状态起一个 Actor；出站消息落进返回的接收端。
    fn connected_actor(
        desktop_id: &str,
        others: &[&str],
    ) -> (ActorState, mpsc::UnboundedReceiver<MobileToRelay>) {
        let (cmd_tx, _cmd_rx) = mpsc::unbounded_channel();
        let mut state = ActorState::new(
            cmd_tx,
            DEFAULT_IDLE_TIMEOUT,
            Arc::new(TerminalStreamStore::new()),
        );
        let desktop = saved(desktop_id);
        state.saved_desktops = std::iter::once(desktop.clone())
            .chain(others.iter().map(|id| saved(id)))
            .collect();
        state.current_relay_ws_url = Some(desktop.relay_ws_url.clone());
        state.current_relay_display = Some(desktop.relay_display_url.clone());
        state.current_desktop_key = Some(desktop.key.clone());
        state.current_desktop_id = Some(desktop.desktop_id.clone());

        let (out_tx, out_rx) = mpsc::unbounded_channel();
        state.next_conn_id += 1;
        state.conn = Some(ActiveConn {
            conn_id: state.next_conn_id,
            outbound: Some(out_tx),
            task: tokio::spawn(async {}),
            auth: ConnectRequest {
                relay_ws_url: desktop.relay_ws_url.clone(),
                relay_display_url: desktop.relay_display_url.clone(),
                pairing_code: None,
                credential: Some(desktop.credential.clone()),
                target_desktop_id: Some(desktop.desktop_id.clone()),
                stale_code: false,
            },
            handshake_done: false,
        });
        ack(&mut state, desktop_id);
        (state, out_rx)
    }

    /// 给当前连接投递 HelloAck + 在线 Presence。
    fn ack(state: &mut ActorState, desktop_id: &str) {
        let id = conn_id(state);
        state.handle_ws_message(
            id,
            RelayToMobile::HelloAck {
                protocol_version: PROTOCOL_VERSION,
                credential: None,
                desktop_id: Some(desktop_id.into()),
                desktop_name: None,
            },
        );
        state.handle_ws_message(
            id,
            RelayToMobile::Presence {
                desktop_online: true,
                desktop_name: None,
            },
        );
        assert_eq!(state.phase, UiPhase::Connected);
    }

    fn snapshot_with_pane(pane_id: &str) -> RelayToMobile {
        RelayToMobile::SessionsSnapshot {
            projects: vec![MobileProject {
                project_id: "proj".into(),
                name: "mini-term".into(),
                panes: vec![MobilePane {
                    pane_id: pane_id.into(),
                    title: "Claude".into(),
                    status: "ai-idle".into(),
                    needs_attention: false,
                    done_seq: 0,
                    session_kind: None,
                    driver: None,
                }],
                can_start_session: true,
                group_path: Vec::new(),
            }],
            launchers: Vec::new(),
            gui_drivers: Vec::new(),
            supports_history: true,
            supports_terminal_view: true,
            supports_input_assist: true,
            supports_attachments: true,
            supports_question_batch: true,
            supports_agent_sessions: true,
            supports_terminal_stream: true,
        }
    }

    fn alert_project(pane_id: &str, attention: bool, done_seq: u64) -> MobileProject {
        MobileProject {
            project_id: "proj".into(),
            name: "mini-term".into(),
            panes: vec![MobilePane {
                pane_id: pane_id.into(),
                title: "Claude".into(),
                status: "ai-idle".into(),
                needs_attention: attention,
                done_seq,
                session_kind: None,
                driver: None,
            }],
            can_start_session: true,
            group_path: Vec::new(),
        }
    }

    // ── 系统通知 ──

    #[tokio::test]
    async fn 完成计数与黄灯边沿进入通知窗口_深链可直达该_pane() {
        let (mut state, _out) = connected_actor("desk-a", &["desk-b"]);
        let id = conn_id(&state);

        // 首个快照只建基线
        state.handle_ws_message(id, snapshot_with_pane("pane-1"));
        assert!(state.snapshot().alerts.is_empty());

        // 增量：完成计数 0 → 1
        state.handle_ws_message(
            id,
            RelayToMobile::SessionsDelta {
                upserts: vec![alert_project("pane-1", false, 1)],
                removed_project_ids: vec![],
            },
        );
        let alerts = state.snapshot().alerts;
        assert_eq!(alerts.len(), 1);
        let a = &alerts[0];
        assert_eq!(a.seq, 1);
        assert_eq!(a.kind, UiPaneAlertKind::Completion);
        assert_eq!(a.desktop_key, saved("desk-a").key);
        assert_eq!(a.project_name, "mini-term");
        assert_eq!(a.pane_title, "Claude");
        assert!(!a.catch_up);
        let link = parse_pairing_link(&a.open_link).unwrap();
        assert_eq!(link.relay_ws_url, RELAY);
        assert_eq!(link.desktop_id.as_deref(), Some("desk-a"));
        assert_eq!(link.pane_id.as_deref(), Some("pane-1"));
        assert_eq!(link.pairing_code, None);

        // 点通知（同一台桌面、已连接、pane 在列表里）：直接打开镜像
        pair_with_link(&mut state, &a.open_link.clone()).unwrap();
        assert_eq!(
            state.mirror.as_ref().map(|m| m.pane_id.as_str()),
            Some("pane-1")
        );

        // 黄灯上升沿
        state.handle_ws_message(
            id,
            RelayToMobile::SessionsDelta {
                upserts: vec![alert_project("pane-1", true, 1)],
                removed_project_ids: vec![],
            },
        );
        let alerts = state.snapshot().alerts;
        assert_eq!(alerts.len(), 2);
        assert_eq!(alerts[1].seq, 2);
        assert_eq!(alerts[1].kind, UiPaneAlertKind::Attention);

        // 换桌面：记账重置，新桌面首个快照（即便亮着灯）只建基线
        state.handle_cmd(ActorCmd::SwitchDesktop {
            desktop_key: saved("desk-b").key,
        });
        ack(&mut state, "desk-b");
        state.handle_ws_message(
            conn_id(&state),
            RelayToMobile::SessionsSnapshot {
                projects: vec![alert_project("pane-9", true, 7)],
                launchers: Vec::new(),
                gui_drivers: Vec::new(),
                supports_history: true,
                supports_terminal_view: true,
                supports_input_assist: true,
                supports_attachments: true,
                supports_question_batch: true,
                supports_agent_sessions: true,
                supports_terminal_stream: true,
            },
        );
        assert_eq!(state.snapshot().alerts.last().map(|a| a.seq), Some(2));
    }

    /// GUI AI 会话的 pane id 是 `agent:<uuid>`（带冒号）：点它的通知同样要直达该会话，
    /// 连接还在（直接打开）与连接已断（重连后等快照打开）两条路都要通。
    #[tokio::test]
    async fn gui_会话的通知深链可直达该会话() {
        const PANE: &str = "agent:0b9f6c1e-5d2a-4c7e-9a51-3f0e8d7c6b5a";
        let gui_snapshot = |done_seq: u64| {
            let mut msg = snapshot_with_pane(PANE);
            if let RelayToMobile::SessionsSnapshot { projects, .. } = &mut msg {
                let pane = &mut projects[0].panes[0];
                pane.session_kind = Some("agent".into());
                pane.driver = Some("claude".into());
                pane.done_seq = done_seq;
            }
            msg
        };
        let assert_gui_mirror_open = |state: &ActorState| {
            let mirror = state.mirror.as_ref().expect("应打开 GUI 会话的镜像");
            assert_eq!(mirror.pane_id, PANE);
            assert_eq!(mirror.session_kind.as_deref(), Some("agent"));
        };

        // 1) App 仍连着：直接打开
        let (mut state, _out) = connected_actor("desk-a", &[]);
        state.handle_ws_message(conn_id(&state), gui_snapshot(0));
        state.handle_ws_message(conn_id(&state), gui_snapshot(1));
        let link = state.snapshot().alerts[0].open_link.clone();
        pair_with_link(&mut state, &link).unwrap();
        assert_gui_mirror_open(&state);

        // 2) 列表里还没有它（刚启动 / 刚重连）：挂起目标，等快照到了再打开
        let (mut state, _out) = connected_actor("desk-a", &[]);
        pair_with_link(&mut state, &link).unwrap();
        assert_eq!(state.pending_pane_id.as_deref(), Some(PANE));
        ack(&mut state, "desk-a");
        state.handle_ws_message(conn_id(&state), gui_snapshot(1));
        assert_gui_mirror_open(&state);
    }

    #[tokio::test]
    async fn 通知窗口有上限且_seq_单调() {
        let (mut state, _out) = connected_actor("desk-a", &[]);
        let id = conn_id(&state);
        state.handle_ws_message(id, snapshot_with_pane("pane-1"));
        for n in 1..=(RECENT_ALERTS_CAP as u64 + 3) {
            state.handle_ws_message(
                id,
                RelayToMobile::SessionsDelta {
                    upserts: vec![alert_project("pane-1", false, n)],
                    removed_project_ids: vec![],
                },
            );
        }
        let alerts = state.snapshot().alerts;
        assert_eq!(alerts.len(), RECENT_ALERTS_CAP);
        let seqs: Vec<i64> = alerts.iter().map(|a| a.seq).collect();
        let expected: Vec<i64> = (4..=(RECENT_ALERTS_CAP as i64 + 3)).collect();
        assert_eq!(seqs, expected);
    }

    fn pair_with_link(state: &mut ActorState, raw_link: &str) -> Result<(), String> {
        let (reply, mut rx) = tokio::sync::oneshot::channel();
        state.handle_cmd(ActorCmd::PairWithLink {
            raw_link: raw_link.into(),
            reply,
        });
        rx.try_recv().expect("PairWithLink replies synchronously")
    }

    fn drain(out_rx: &mut mpsc::UnboundedReceiver<MobileToRelay>) -> Vec<MobileToRelay> {
        std::iter::from_fn(|| out_rx.try_recv().ok()).collect()
    }

    // ── 深链目标 pane 不残留 ──

    #[tokio::test]
    async fn 无法连接的深链不得把目标_pane_带进当前桌面的快照() {
        let (mut state, _out) = connected_actor("desk-a", &[]);
        let id = conn_id(&state);

        // 另一个中转、本机没有对应桌面 → 报错，且不能留下深链目标
        let res = pair_with_link(
            &mut state,
            "https://elsewhere.test/?desktop=desk-z#pane=pane-1",
        );
        assert!(res.is_err());
        assert!(state.pending_pane_id.is_none());
        assert_eq!(conn_id(&state), id, "报错分支不动当前连接");

        // 当前桌面随后推来的快照里恰好有同 id 的 pane：不能被误开
        state.handle_ws_message(id, snapshot_with_pane("pane-1"));
        assert!(state.mirror.is_none());
    }

    #[tokio::test]
    async fn 切换桌面后不再打开前一台桌面的深链目标() {
        let (mut state, _out) = connected_actor("desk-a", &["desk-b"]);
        state.handle_ws_message(conn_id(&state), snapshot_with_pane("pane-known"));

        // 同一台桌面、目标 pane 还没出现在列表里 → 挂起目标并重连当前桌面等新快照
        pair_with_link(
            &mut state,
            "http://127.0.0.1:9/?desktop=desk-a#pane=pane-late",
        )
        .unwrap();
        assert_eq!(state.pending_pane_id.as_deref(), Some("pane-late"));

        // 用户转而切到另一台桌面：目标作废，desk-b 的快照里有同 id 的 pane 也不打开
        state.handle_cmd(ActorCmd::SwitchDesktop {
            desktop_key: saved("desk-b").key,
        });
        assert!(state.pending_pane_id.is_none());
        ack(&mut state, "desk-b");
        state.handle_ws_message(conn_id(&state), snapshot_with_pane("pane-late"));
        assert!(state.mirror.is_none());
    }

    #[tokio::test]
    async fn 握手被拒时丢弃深链目标_换凭证回落同一桌面时保留() {
        // 1) 凭证失效被拒：不会再连，目标作废
        let (mut state, _out) = connected_actor("desk-a", &[]);
        pair_with_link(&mut state, "http://127.0.0.1:9/?desktop=desk-a#pane=pane-x").unwrap();
        assert_eq!(state.pending_pane_id.as_deref(), Some("pane-x"));
        state.handle_ws_message(
            conn_id(&state),
            RelayToMobile::HelloReject {
                reason: MobileRejectReason::InvalidCredential,
            },
        );
        assert_eq!(state.phase, UiPhase::Rejected);
        assert!(state.pending_pane_id.is_none());

        // 2) 配对码过期 → 用本机已存凭证回落重连同一台桌面：目标保留并在其快照里打开
        let (mut state, _out) = connected_actor("desk-a", &[]);
        pair_with_link(
            &mut state,
            "http://127.0.0.1:9/?desktop=desk-a#pair=stale-code&pane=pane-y",
        )
        .unwrap();
        assert_eq!(state.pending_pane_id.as_deref(), Some("pane-y"));
        state.handle_ws_message(
            conn_id(&state),
            RelayToMobile::HelloReject {
                reason: MobileRejectReason::InvalidPairingCode,
            },
        );
        assert_eq!(state.pending_pane_id.as_deref(), Some("pane-y"));
        assert!(state.conn.as_ref().is_some_and(|c| c.auth.stale_code));
        ack(&mut state, "desk-a");
        state.handle_ws_message(conn_id(&state), snapshot_with_pane("pane-y"));
        assert_eq!(
            state.mirror.as_ref().map(|m| m.pane_id.as_str()),
            Some("pane-y")
        );
        assert!(state.pending_pane_id.is_none());
    }

    #[tokio::test]
    async fn 移除当前桌面时丢弃深链目标() {
        let (mut state, _out) = connected_actor("desk-a", &["desk-b"]);
        pair_with_link(&mut state, "http://127.0.0.1:9/?desktop=desk-a#pane=pane-x").unwrap();
        state.handle_cmd(ActorCmd::RemoveDesktop {
            desktop_key: saved("desk-a").key,
        });
        assert!(state.pending_pane_id.is_none());
        ack(&mut state, "desk-b");
        state.handle_ws_message(conn_id(&state), snapshot_with_pane("pane-x"));
        assert!(state.mirror.is_none());
    }

    // ── 补全请求超时 ──

    #[tokio::test]
    async fn 文件补全超时收敛为错误态_旧请求与迟到应答不误伤() {
        let (mut state, mut out) = connected_actor("desk-a", &[]);
        let id = conn_id(&state);
        state.handle_ws_message(id, snapshot_with_pane("pane-1"));

        let request_files = |state: &mut ActorState, query: &str| {
            state.handle_cmd(ActorCmd::RequestProjectFiles {
                pane_id: "pane-1".into(),
                query: query.into(),
            });
            state
                .files_assist
                .as_ref()
                .unwrap()
                .request_id
                .clone()
                .unwrap()
        };
        let first = request_files(&mut state, "sr");
        let second = request_files(&mut state, "src");
        assert_eq!(
            drain(&mut out)
                .iter()
                .filter(|m| matches!(m, MobileToRelay::RequestProjectFiles { .. }))
                .count(),
            2
        );

        // 被新请求取代的旧计时器到点、旧请求的迟到应答：都不能动当前在途请求
        state.handle_cmd(ActorCmd::FilesAssistTimeout {
            request_id: first.clone(),
        });
        state.handle_ws_message(
            id,
            RelayToMobile::ProjectFiles {
                request_id: first,
                pane_id: "pane-1".into(),
                ok: true,
                files: vec![MobileProjectFile {
                    path: "stale.rs".into(),
                }],
                truncated: false,
                reason: None,
            },
        );
        let files = state.files_assist.as_ref().unwrap();
        assert!(files.loading);
        assert_eq!(files.request_id.as_deref(), Some(second.as_str()));
        assert!(files.error.is_none() && files.files.is_empty());

        // 当前请求到点：收敛成 Timeout
        state.handle_cmd(ActorCmd::FilesAssistTimeout {
            request_id: second.clone(),
        });
        let files = state.files_assist.as_ref().unwrap();
        assert!(!files.loading && files.request_id.is_none());
        assert_eq!(files.error, Some(UiAssistFailReason::Timeout));
        assert_eq!(
            state.snapshot().assist.files.unwrap().error,
            Some(UiAssistFailReason::Timeout)
        );

        // 超时之后才到的应答不得覆盖错误态
        state.handle_ws_message(
            id,
            RelayToMobile::ProjectFiles {
                request_id: second.clone(),
                pane_id: "pane-1".into(),
                ok: true,
                files: vec![MobileProjectFile {
                    path: "late.rs".into(),
                }],
                truncated: false,
                reason: None,
            },
        );
        let files = state.files_assist.as_ref().unwrap();
        assert_eq!(files.error, Some(UiAssistFailReason::Timeout));
        assert!(files.files.is_empty());

        // 已回应的请求，其计时器再到点也不改状态
        let third = request_files(&mut state, "src/m");
        state.handle_ws_message(
            id,
            RelayToMobile::ProjectFiles {
                request_id: third.clone(),
                pane_id: "pane-1".into(),
                ok: true,
                files: vec![MobileProjectFile {
                    path: "src/main.rs".into(),
                }],
                truncated: false,
                reason: None,
            },
        );
        state.handle_cmd(ActorCmd::FilesAssistTimeout { request_id: third });
        let files = state.files_assist.as_ref().unwrap();
        assert!(files.error.is_none());
        assert_eq!(files.files.len(), 1);
    }

    #[tokio::test]
    async fn 技能补全超时收敛后可以重新请求() {
        let (mut state, mut out) = connected_actor("desk-a", &[]);
        let id = conn_id(&state);
        state.handle_ws_message(id, snapshot_with_pane("pane-1"));

        state.handle_cmd(ActorCmd::RequestProjectSkills {
            pane_id: "pane-1".into(),
            force: false,
        });
        let first = state
            .skills_assist
            .as_ref()
            .unwrap()
            .request_id
            .clone()
            .unwrap();
        state.handle_cmd(ActorCmd::SkillsAssistTimeout {
            request_id: first.clone(),
        });
        let skills = state.skills_assist.as_ref().unwrap();
        assert!(!skills.loading && !skills.loaded && skills.request_id.is_none());
        assert_eq!(skills.error, Some(UiAssistFailReason::Timeout));

        // 超时不算「已加载」：非强制请求也必须重新发出，而不是被同 pane 缓存挡住
        drain(&mut out);
        state.handle_cmd(ActorCmd::RequestProjectSkills {
            pane_id: "pane-1".into(),
            force: false,
        });
        let resent = drain(&mut out);
        assert!(matches!(
            resent.as_slice(),
            [MobileToRelay::RequestProjectSkills { pane_id, .. }] if pane_id == "pane-1"
        ));
        let second = state
            .skills_assist
            .as_ref()
            .unwrap()
            .request_id
            .clone()
            .unwrap();
        assert_ne!(first, second);

        // 旧请求的迟到应答被忽略，新请求的应答正常落地
        state.handle_ws_message(
            id,
            RelayToMobile::ProjectSkills {
                request_id: first,
                pane_id: "pane-1".into(),
                ok: true,
                prefix: "/".into(),
                skills: Vec::new(),
                reason: None,
            },
        );
        assert!(state.skills_assist.as_ref().unwrap().loading);
        state.handle_ws_message(
            id,
            RelayToMobile::ProjectSkills {
                request_id: second,
                pane_id: "pane-1".into(),
                ok: true,
                prefix: "/".into(),
                skills: vec![MobileSkillItem {
                    name: "review".into(),
                    description: String::new(),
                    source: "project".into(),
                }],
                reason: None,
            },
        );
        let skills = state.skills_assist.as_ref().unwrap();
        assert!(skills.loaded && skills.error.is_none() && skills.skills.len() == 1);
    }

    // ── 下拉刷新与在途上传 ──

    #[tokio::test]
    async fn 已连接且有在途上传时下拉刷新不拆连接_其它情形照常重连() {
        let (mut state, _out) = connected_actor("desk-a", &[]);
        let id = conn_id(&state);
        state.handle_ws_message(id, snapshot_with_pane("pane-1"));

        // 没有上传：下拉刷新照旧强制重连
        state.handle_cmd(ActorCmd::RefreshSessions);
        assert_ne!(conn_id(&state), id);
        ack(&mut state, "desk-a");
        let id = conn_id(&state);
        state.handle_ws_message(id, snapshot_with_pane("pane-1"));

        let tmp = std::env::temp_dir().join(format!(
            "mt_refresh_upload_{}_{}.txt",
            std::process::id(),
            Uuid::new_v4()
        ));
        std::fs::write(&tmp, b"refresh must not restart me").unwrap();
        state.handle_cmd(ActorCmd::AddAttachments {
            pane_id: "pane-1".into(),
            files: vec![UiUploadFileInput {
                local_path: tmp.to_string_lossy().into_owned(),
                name: "note.txt".into(),
                mime: "text/plain".into(),
            }],
        });
        assert!(state.uploads.has_in_flight());

        // 已连接 + 在途上传：no-op，连接与阶段都不变
        state.handle_cmd(ActorCmd::RefreshSessions);
        assert_eq!(conn_id(&state), id);
        assert_eq!(state.phase, UiPhase::Connected);

        // 非 Connected（例如正处在重连退避里）：行为不变，照常立即重连
        state.phase = UiPhase::Reconnecting;
        state.handle_cmd(ActorCmd::RefreshSessions);
        assert_ne!(conn_id(&state), id);

        let _ = std::fs::remove_file(&tmp);
    }

    #[tokio::test]
    async fn answer_question_batch_uses_batch_protocol_when_supported() {
        let (mut state, mut out) = connected_actor("desk-a", &[]);
        let id = conn_id(&state);
        state.handle_ws_message(id, snapshot_with_pane("pane-1"));
        state.handle_cmd(ActorCmd::OpenMirror {
            pane_id: "pane-1".into(),
            title: "agy".into(),
        });
        let _ = drain(&mut out);

        let (reply, rx) = tokio::sync::oneshot::channel();
        state.handle_cmd(ActorCmd::AnswerQuestionBatch {
            seq: 5,
            question_id: "agy:5:0".into(),
            answers: vec![
                UiQuestionAnswerItem {
                    option_indices: vec![1],
                    custom_text: None,
                },
                UiQuestionAnswerItem {
                    option_indices: vec![0, 2],
                    custom_text: None,
                },
            ],
            reply,
        });
        assert!(rx.await.unwrap());

        let sent = drain(&mut out);
        let cmd_id = match &sent[0] {
            MobileToRelay::AnswerQuestionBatch {
                pane_id,
                command_id,
                seq,
                question_id,
                answers,
            } => {
                assert_eq!(pane_id, "pane-1");
                assert_eq!(*seq, 5);
                assert_eq!(question_id, "agy:5:0");
                assert_eq!(answers.len(), 2);
                assert_eq!(answers[1].option_indices, vec![0, 2]);
                command_id.clone()
            }
            other => panic!("expected AnswerQuestionBatch, got {other:?}"),
        };

        state.handle_ws_message(
            id,
            RelayToMobile::CommandReceipt {
                pane_id: "pane-1".into(),
                command_id: cmd_id,
                ok: true,
                reason: None,
            },
        );
        assert_eq!(
            state
                .mirror
                .as_ref()
                .unwrap()
                .slot
                .answered_progress
                .get(&5),
            Some(&2)
        );
    }

    #[tokio::test]
    async fn answer_question_batch_falls_back_to_sequential_legacy_answers() {
        let (mut state, mut out) = connected_actor("desk-a", &[]);
        let id = conn_id(&state);
        let mut snap = snapshot_with_pane("pane-1");
        if let RelayToMobile::SessionsSnapshot {
            supports_question_batch,
            ..
        } = &mut snap
        {
            *supports_question_batch = false;
        }
        state.handle_ws_message(id, snap);
        state.handle_cmd(ActorCmd::OpenMirror {
            pane_id: "pane-1".into(),
            title: "claude".into(),
        });
        let _ = drain(&mut out);

        // 旧端不支持多选：直接拒绝
        let (bad_reply, bad_rx) = tokio::sync::oneshot::channel();
        state.handle_cmd(ActorCmd::AnswerQuestionBatch {
            seq: 3,
            question_id: "q-1".into(),
            answers: vec![UiQuestionAnswerItem {
                option_indices: vec![0, 1],
                custom_text: None,
            }],
            reply: bad_reply,
        });
        assert!(!bad_rx.await.unwrap());

        // 纯单选两题：按序发第 0 题，回执 ok 后自动发第 1 题
        let (ok_reply, ok_rx) = tokio::sync::oneshot::channel();
        state.handle_cmd(ActorCmd::AnswerQuestionBatch {
            seq: 3,
            question_id: "q-1".into(),
            answers: vec![
                UiQuestionAnswerItem {
                    option_indices: vec![1],
                    custom_text: None,
                },
                UiQuestionAnswerItem {
                    option_indices: vec![0],
                    custom_text: None,
                },
            ],
            reply: ok_reply,
        });
        assert!(ok_rx.await.unwrap());

        let sent1 = drain(&mut out);
        let cmd1 = match &sent1[0] {
            MobileToRelay::AnswerQuestion {
                command_id,
                question_index,
                option_index,
                ..
            } => {
                assert_eq!((*question_index, *option_index), (0, 1));
                command_id.clone()
            }
            other => panic!("expected legacy AnswerQuestion 0, got {other:?}"),
        };

        state.handle_ws_message(
            id,
            RelayToMobile::CommandReceipt {
                pane_id: "pane-1".into(),
                command_id: cmd1,
                ok: true,
                reason: None,
            },
        );
        let sent2 = drain(&mut out);
        let cmd2 = match &sent2[0] {
            MobileToRelay::AnswerQuestion {
                command_id,
                question_index,
                option_index,
                ..
            } => {
                assert_eq!((*question_index, *option_index), (1, 0));
                command_id.clone()
            }
            other => panic!("expected legacy AnswerQuestion 1, got {other:?}"),
        };

        state.handle_ws_message(
            id,
            RelayToMobile::CommandReceipt {
                pane_id: "pane-1".into(),
                command_id: cmd2,
                ok: true,
                reason: None,
            },
        );
        assert_eq!(
            state
                .mirror
                .as_ref()
                .unwrap()
                .slot
                .answered_progress
                .get(&3),
            Some(&2)
        );
    }

    #[tokio::test]
    async fn agent_session_blocks_terminal_supports_upsert_approval_interrupt_and_start() {
        let (mut state, mut out) = connected_actor("desk-a", &[]);
        let id = conn_id(&state);
        state.handle_ws_message(
            id,
            RelayToMobile::SessionsSnapshot {
                projects: vec![MobileProject {
                    project_id: "proj".into(),
                    name: "mini-term".into(),
                    panes: vec![MobilePane {
                        pane_id: "agent:s1".into(),
                        title: "GUI Claude".into(),
                        status: "ai-working".into(),
                        needs_attention: true,
                        done_seq: 0,
                        session_kind: Some("agent".into()),
                        driver: Some("claude".into()),
                    }],
                    can_start_session: true,
                    group_path: Vec::new(),
                }],
                launchers: Vec::new(),
                gui_drivers: vec![MobileGuiDriver {
                    id: "claude".into(),
                    name: "Claude Code".into(),
                }],
                supports_history: true,
                supports_terminal_view: true,
                supports_input_assist: true,
                supports_attachments: true,
                supports_question_batch: true,
                supports_agent_sessions: true,
                supports_terminal_stream: true,
            },
        );
        assert_eq!(state.snapshot().gui_drivers.len(), 1);
        assert!(state.snapshot().supports_agent_sessions);

        // 打开 GUI 会话镜像：不允许切到终端视图，不允许发终端按键
        state.handle_cmd(ActorCmd::OpenMirror {
            pane_id: "agent:s1".into(),
            title: "GUI Claude".into(),
        });
        let _ = drain(&mut out);
        state.handle_cmd(ActorCmd::SetMirrorViewMode {
            mode: UiMirrorViewMode::Terminal,
        });
        assert_eq!(
            state.snapshot().mirror.unwrap().view_mode,
            UiMirrorViewMode::Chat
        );
        assert!(drain(&mut out).is_empty(), "GUI 会话不发 SubscribeTerminal");

        let (key_tx, key_rx) = tokio::sync::oneshot::channel();
        state.handle_cmd(ActorCmd::SendTerminalKey {
            key: UiTerminalKey::Enter,
            reply: key_tx,
        });
        assert!(!key_rx.await.unwrap());

        // MirrorUpsert 原地更新流式内容
        state.handle_ws_message(
            id,
            RelayToMobile::MirrorSnapshot {
                pane_id: "agent:s1".into(),
                messages: vec![MirrorMessage {
                    seq: 10_000,
                    source: "assistant".into(),
                    content: "hel".into(),
                    ..Default::default()
                }],
                has_more: false,
            },
        );
        state.handle_ws_message(
            id,
            RelayToMobile::MirrorUpsert {
                pane_id: "agent:s1".into(),
                messages: vec![MirrorMessage {
                    seq: 10_000,
                    source: "assistant".into(),
                    content: "hello".into(),
                    ..Default::default()
                }],
            },
        );
        assert_eq!(
            state.snapshot().mirror.unwrap().rows[0]
                .message
                .as_ref()
                .unwrap()
                .content,
            "hello"
        );

        // ReplyApproval / InterruptSession / StartGuiSession
        let (app_tx, app_rx) = tokio::sync::oneshot::channel();
        state.handle_cmd(ActorCmd::ReplyApproval {
            request_id: "req-1".into(),
            action: UiApprovalAction::AllowOnce,
            reason: None,
            suggestion_payload: None,
            reply: app_tx,
        });
        assert!(app_rx.await.unwrap());
        let sent = drain(&mut out);
        assert!(matches!(
            sent[0],
            MobileToRelay::ReplyApproval {
                ref request_id,
                ..
            } if request_id == "req-1"
        ));

        let (int_tx, int_rx) = tokio::sync::oneshot::channel();
        state.handle_cmd(ActorCmd::InterruptSession { reply: int_tx });
        assert!(int_rx.await.unwrap());
        assert!(matches!(
            drain(&mut out)[0],
            MobileToRelay::InterruptSession { .. }
        ));

        let (gui_tx, gui_rx) = tokio::sync::oneshot::channel();
        state.handle_cmd(ActorCmd::StartGuiSession {
            project_id: "proj".into(),
            project_name: "mini-term".into(),
            driver: "claude".into(),
            reply: gui_tx,
        });
        assert!(gui_rx.await.unwrap());
        assert!(matches!(
            drain(&mut out)[0],
            MobileToRelay::StartGuiSession { ref driver, .. } if driver == "claude"
        ));
    }
}
