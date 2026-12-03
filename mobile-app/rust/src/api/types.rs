//! 面向 Flutter (`flutter_rust_bridge`) 的扁平化强类型 DTO。
//!
//! 将协议层 `mt-relay-protocol` 的数据结构映射为 Dart 友好类型（例如将 `u64`
//! 转为 `i64` 避免 Dart 侧引入 `BigInt`），并把渲染行与状态标志一并打包给 UI 消费。

use std::collections::HashMap;

use mt_relay_protocol::{
    CommandFailReason, MirrorMessage, MirrorQuestionItem, MirrorQuestionOption, MobileLauncher,
    MobilePane, MobileProject, MobileRejectReason, StartSessionFailReason,
};

use crate::command_slot::{CommandReceiptStatus, CommandReceiptView, CommandUnknownCause};
use crate::mirror_rows::{BuiltMirrorRow, MirrorRowKind};
use crate::pairing::ParsedPairingLink;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiPhase {
    Idle,
    Pairing,
    Connecting,
    Connected,
    Reconnecting,
    Revoked,
    Rejected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiRejectReason {
    VersionMismatch,
    InvalidPairingCode,
    InvalidCredential,
    MissingAuth,
}

impl From<MobileRejectReason> for UiRejectReason {
    fn from(v: MobileRejectReason) -> Self {
        match v {
            MobileRejectReason::VersionMismatch => Self::VersionMismatch,
            MobileRejectReason::InvalidPairingCode => Self::InvalidPairingCode,
            MobileRejectReason::InvalidCredential => Self::InvalidCredential,
            MobileRejectReason::MissingAuth => Self::MissingAuth,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiCommandFailReason {
    DesktopOffline,
    PaneNotFound,
    WriteFailed,
    QuestionNotPending,
    AttachmentNotReady,
}

impl From<CommandFailReason> for UiCommandFailReason {
    fn from(v: CommandFailReason) -> Self {
        match v {
            CommandFailReason::DesktopOffline => Self::DesktopOffline,
            CommandFailReason::PaneNotFound => Self::PaneNotFound,
            CommandFailReason::WriteFailed => Self::WriteFailed,
            CommandFailReason::QuestionNotPending => Self::QuestionNotPending,
            CommandFailReason::AttachmentNotReady => Self::AttachmentNotReady,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiCommandUnknownCause {
    Timeout,
    Disconnected,
    DesktopOffline,
}

impl From<CommandUnknownCause> for UiCommandUnknownCause {
    fn from(v: CommandUnknownCause) -> Self {
        match v {
            CommandUnknownCause::Timeout => Self::Timeout,
            CommandUnknownCause::Disconnected => Self::Disconnected,
            CommandUnknownCause::DesktopOffline => Self::DesktopOffline,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiReceiptKind {
    Ok,
    Failed,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiCommandReceipt {
    pub command_id: String,
    pub kind: UiReceiptKind,
    pub fail_reason: Option<UiCommandFailReason>,
    pub unknown_cause: Option<UiCommandUnknownCause>,
}

impl From<&CommandReceiptView> for UiCommandReceipt {
    fn from(v: &CommandReceiptView) -> Self {
        match &v.status {
            CommandReceiptStatus::Ok => Self {
                command_id: v.command_id.clone(),
                kind: UiReceiptKind::Ok,
                fail_reason: None,
                unknown_cause: None,
            },
            CommandReceiptStatus::Failed { reason } => Self {
                command_id: v.command_id.clone(),
                kind: UiReceiptKind::Failed,
                fail_reason: reason.map(Into::into),
                unknown_cause: None,
            },
            CommandReceiptStatus::Unknown { cause } => Self {
                command_id: v.command_id.clone(),
                kind: UiReceiptKind::Unknown,
                fail_reason: None,
                unknown_cause: Some((*cause).into()),
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiStartError {
    DesktopOffline,
    ProjectNotFound,
    LauncherNotFound,
    NotSupported,
    SpawnFailed,
    SessionNotFound,
    ResumeUnsupported,
    Timeout,
}

impl From<StartSessionFailReason> for UiStartError {
    fn from(v: StartSessionFailReason) -> Self {
        match v {
            StartSessionFailReason::DesktopOffline => Self::DesktopOffline,
            StartSessionFailReason::ProjectNotFound => Self::ProjectNotFound,
            StartSessionFailReason::LauncherNotFound => Self::LauncherNotFound,
            StartSessionFailReason::NotSupported => Self::NotSupported,
            StartSessionFailReason::SpawnFailed => Self::SpawnFailed,
            StartSessionFailReason::SessionNotFound => Self::SessionNotFound,
            StartSessionFailReason::ResumeUnsupported => Self::ResumeUnsupported,
        }
    }
}

/// 持久化在本机安全存储中的已配对桌面端记录（支持多中转服务器并存）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct UiSavedDesktop {
    /// 复合主键：`"{relay_ws_url}::{desktop_id}"`
    pub key: String,
    pub relay_ws_url: String,
    pub relay_display_url: String,
    pub desktop_id: String,
    pub desktop_name: Option<String>,
    pub credential: String,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiParsedLink {
    pub relay_ws_url: String,
    pub relay_display_url: String,
    pub pairing_code: Option<String>,
    pub desktop_id: Option<String>,
    pub pane_id: Option<String>,
}

impl From<ParsedPairingLink> for UiParsedLink {
    fn from(v: ParsedPairingLink) -> Self {
        Self {
            relay_ws_url: v.relay_ws_url,
            relay_display_url: v.relay_display_url,
            pairing_code: v.pairing_code,
            desktop_id: v.desktop_id,
            pane_id: v.pane_id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiPane {
    pub pane_id: String,
    pub title: String,
    /// `"ai-working"` | `"ai-idle"` | `"error"`
    pub status: String,
    pub needs_attention: bool,
}

impl From<&MobilePane> for UiPane {
    fn from(p: &MobilePane) -> Self {
        Self {
            pane_id: p.pane_id.clone(),
            title: p.title.clone(),
            status: p.status.clone(),
            needs_attention: p.needs_attention,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiProject {
    pub project_id: String,
    pub name: String,
    pub panes: Vec<UiPane>,
    pub can_start_session: bool,
    pub group_path: Vec<String>,
}

impl From<&MobileProject> for UiProject {
    fn from(p: &MobileProject) -> Self {
        Self {
            project_id: p.project_id.clone(),
            name: p.name.clone(),
            panes: p.panes.iter().map(Into::into).collect(),
            can_start_session: p.can_start_session,
            group_path: p.group_path.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiLauncher {
    pub id: String,
    pub name: String,
}

impl From<&MobileLauncher> for UiLauncher {
    fn from(l: &MobileLauncher) -> Self {
        Self {
            id: l.id.clone(),
            name: l.name.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiQuestionOption {
    pub label: String,
    pub description: String,
}

impl From<&MirrorQuestionOption> for UiQuestionOption {
    fn from(o: &MirrorQuestionOption) -> Self {
        Self {
            label: o.label.clone(),
            description: o.description.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiQuestionItem {
    pub question: String,
    pub header: String,
    pub options: Vec<UiQuestionOption>,
    pub multi_select: bool,
}

impl From<&MirrorQuestionItem> for UiQuestionItem {
    fn from(q: &MirrorQuestionItem) -> Self {
        Self {
            question: q.question.clone(),
            header: q.header.clone(),
            options: q.options.iter().map(Into::into).collect(),
            multi_select: q.multi_select,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiMirrorMessage {
    pub seq: i64,
    pub source: String,
    pub content: String,
    pub timestamp: String,
    pub kind: Option<String>,
    pub questions: Vec<UiQuestionItem>,
    pub question_id: Option<String>,
    pub ref_seq: Option<i64>,
    pub labels: Vec<String>,
    pub tool_name: Option<String>,
    pub tool_target: Option<String>,
}

impl From<&MirrorMessage> for UiMirrorMessage {
    fn from(m: &MirrorMessage) -> Self {
        Self {
            seq: m.seq as i64,
            source: m.source.clone(),
            content: m.content.clone(),
            timestamp: m.timestamp.clone(),
            kind: m.kind.clone(),
            questions: m.questions.iter().map(Into::into).collect(),
            question_id: m.question_id.clone(),
            ref_seq: m.ref_seq.map(|v| v as i64),
            labels: m.labels.clone(),
            tool_name: m.tool_name.clone(),
            tool_target: m.tool_target.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiMirrorRowKind {
    Message,
    Interrupt,
    Question,
    Tools,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiMirrorRow {
    pub key: i64,
    pub kind: UiMirrorRowKind,
    /// `Message` / `Interrupt` / `Question` 时非空。
    pub message: Option<UiMirrorMessage>,
    /// `Tools` 时非空。
    pub tools: Vec<UiMirrorMessage>,
    /// `Question` 时是否仍可作答。
    pub question_active: bool,
    /// `Question` 时已回流的作答标签列表；`question_answered` 为 true 且 `answered_labels` 为空表示「已处理」。
    pub question_answered: bool,
    pub answered_labels: Vec<String>,
}

impl From<&BuiltMirrorRow> for UiMirrorRow {
    fn from(row: &BuiltMirrorRow) -> Self {
        match &row.kind {
            MirrorRowKind::Message { msg } => Self {
                key: row.key as i64,
                kind: UiMirrorRowKind::Message,
                message: Some(msg.into()),
                tools: Vec::new(),
                question_active: false,
                question_answered: false,
                answered_labels: Vec::new(),
            },
            MirrorRowKind::Interrupt { msg } => Self {
                key: row.key as i64,
                kind: UiMirrorRowKind::Interrupt,
                message: Some(msg.into()),
                tools: Vec::new(),
                question_active: false,
                question_answered: false,
                answered_labels: Vec::new(),
            },
            MirrorRowKind::Question {
                msg,
                active,
                marker,
            } => Self {
                key: row.key as i64,
                kind: UiMirrorRowKind::Question,
                message: Some(msg.into()),
                tools: Vec::new(),
                question_active: *active,
                question_answered: marker.is_some(),
                answered_labels: marker
                    .as_ref()
                    .map(|m| m.labels.clone())
                    .unwrap_or_default(),
            },
            MirrorRowKind::Tools { tools } => Self {
                key: row.key as i64,
                kind: UiMirrorRowKind::Tools,
                message: None,
                tools: tools.iter().map(Into::into).collect(),
                question_active: false,
                question_answered: false,
                answered_labels: Vec::new(),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiMirrorState {
    pub pane_id: String,
    pub title: String,
    pub rows: Vec<UiMirrorRow>,
    pub has_more: bool,
    pub loaded: bool,
    pub loading_older: bool,
    pub closed: bool,
    pub has_active_question: bool,
    pub pending_command_id: Option<String>,
    pub answered_progress: HashMap<i64, u32>,
    pub receipt: Option<UiCommandReceipt>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiStartSessionState {
    pub request_id: String,
    pub project_name: String,
}

/// Rust Core 每次状态变动推送给 Flutter UI 的完整不可变快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiState {
    pub phase: UiPhase,
    pub reject_reason: Option<UiRejectReason>,
    pub last_error: Option<String>,
    pub current_desktop_key: Option<String>,
    pub current_desktop_id: Option<String>,
    pub current_desktop_name: Option<String>,
    pub current_relay_display: Option<String>,
    pub established_desktop_key: Option<String>,
    pub saved_desktops: Vec<UiSavedDesktop>,
    /// 每当 `saved_desktops` 或 `current_desktop_key` 变更时递增，驱动 Flutter 落盘安全存储。
    pub saved_desktops_rev: i64,
    pub desktop_online: Option<bool>,
    pub supports_history: bool,
    pub supports_terminal_view: bool,
    pub supports_input_assist: bool,
    pub supports_attachments: bool,
    pub projects: Vec<UiProject>,
    pub launchers: Vec<UiLauncher>,
    pub mirror: Option<UiMirrorState>,
    pub starting: Option<UiStartSessionState>,
    pub start_error: Option<UiStartError>,
}
