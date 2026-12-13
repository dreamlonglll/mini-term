//! 面向 Flutter (`flutter_rust_bridge`) 的扁平化强类型 DTO。
//!
//! 将协议层 `mt-relay-protocol` 的数据结构映射为 Dart 友好类型（例如将 `u64`
//! 转为 `i64` 避免 Dart 侧引入 `BigInt`），并把渲染行与状态标志一并打包给 UI 消费。

use std::collections::HashMap;

use mt_relay_protocol::{
    ApprovalAction, AssistFailReason, CommandFailReason, HistoryFailReason, MirrorApproval,
    MirrorApprovalSuggestion, MirrorMessage, MirrorQuestionItem, MirrorQuestionOption,
    MobileGuiDriver, MobileHistorySession, MobileLauncher, MobilePane, MobileProject,
    MobileProjectFile, MobileRejectReason, MobileSkillItem, StartSessionFailReason, TerminalKey,
    TerminalLine, TerminalSpan, UploadFailReason,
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
    InteractionNotPending,
    NotSupported,
    AttachmentNotReady,
}

impl From<CommandFailReason> for UiCommandFailReason {
    fn from(v: CommandFailReason) -> Self {
        match v {
            CommandFailReason::DesktopOffline => Self::DesktopOffline,
            CommandFailReason::PaneNotFound => Self::PaneNotFound,
            CommandFailReason::WriteFailed => Self::WriteFailed,
            CommandFailReason::QuestionNotPending => Self::QuestionNotPending,
            CommandFailReason::InteractionNotPending => Self::InteractionNotPending,
            CommandFailReason::NotSupported => Self::NotSupported,
            CommandFailReason::AttachmentNotReady => Self::AttachmentNotReady,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiApprovalAction {
    AllowOnce,
    AllowForSession,
    AllowWithSuggestion,
    Deny,
    CancelTurn,
}

impl From<ApprovalAction> for UiApprovalAction {
    fn from(v: ApprovalAction) -> Self {
        match v {
            ApprovalAction::AllowOnce => Self::AllowOnce,
            ApprovalAction::AllowForSession => Self::AllowForSession,
            ApprovalAction::AllowWithSuggestion => Self::AllowWithSuggestion,
            ApprovalAction::Deny => Self::Deny,
            ApprovalAction::CancelTurn => Self::CancelTurn,
        }
    }
}

impl From<UiApprovalAction> for ApprovalAction {
    fn from(v: UiApprovalAction) -> Self {
        match v {
            UiApprovalAction::AllowOnce => Self::AllowOnce,
            UiApprovalAction::AllowForSession => Self::AllowForSession,
            UiApprovalAction::AllowWithSuggestion => Self::AllowWithSuggestion,
            UiApprovalAction::Deny => Self::Deny,
            UiApprovalAction::CancelTurn => Self::CancelTurn,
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
    /// `"agent"` = PC 原生 GUI 会话（不支持切换终端）；None = 终端会话。
    pub session_kind: Option<String>,
    /// GUI 会话驱动标识（`"claude"` / `"codex"` / `"agy"`）。
    pub driver: Option<String>,
}

impl From<&MobilePane> for UiPane {
    fn from(p: &MobilePane) -> Self {
        Self {
            pane_id: p.pane_id.clone(),
            title: p.title.clone(),
            status: p.status.clone(),
            needs_attention: p.needs_attention,
            session_kind: p.session_kind.clone(),
            driver: p.driver.clone(),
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
pub struct UiGuiDriver {
    pub id: String,
    pub name: String,
}

impl From<&MobileGuiDriver> for UiGuiDriver {
    fn from(d: &MobileGuiDriver) -> Self {
        Self {
            id: d.id.clone(),
            name: d.name.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiApprovalSuggestion {
    pub label: String,
    pub payload_json: String,
}

impl From<&MirrorApprovalSuggestion> for UiApprovalSuggestion {
    fn from(s: &MirrorApprovalSuggestion) -> Self {
        Self {
            label: s.label.clone(),
            payload_json: s.payload_json.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiMirrorApproval {
    pub request_id: String,
    /// `"tool"` | `"plan"`
    pub approval_kind: String,
    pub tool_name: String,
    pub title: String,
    pub detail: String,
    pub path: Option<String>,
    pub reason: Option<String>,
    pub suggestions: Vec<UiApprovalSuggestion>,
    pub available_decisions: Vec<UiApprovalAction>,
}

impl From<&MirrorApproval> for UiMirrorApproval {
    fn from(a: &MirrorApproval) -> Self {
        Self {
            request_id: a.request_id.clone(),
            approval_kind: a.approval_kind.clone(),
            tool_name: a.tool_name.clone(),
            title: a.title.clone(),
            detail: a.detail.clone(),
            path: a.path.clone(),
            reason: a.reason.clone(),
            suggestions: a.suggestions.iter().map(Into::into).collect(),
            available_decisions: a
                .available_decisions
                .iter()
                .filter_map(|s| match s.as_str() {
                    "allowOnce" => Some(UiApprovalAction::AllowOnce),
                    "allowForSession" => Some(UiApprovalAction::AllowForSession),
                    "allowWithSuggestion" => Some(UiApprovalAction::AllowWithSuggestion),
                    "deny" => Some(UiApprovalAction::Deny),
                    "cancelTurn" => Some(UiApprovalAction::CancelTurn),
                    _ => None,
                })
                .collect(),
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
    pub allow_other: bool,
    pub placeholder: Option<String>,
}

impl From<&MirrorQuestionItem> for UiQuestionItem {
    fn from(q: &MirrorQuestionItem) -> Self {
        Self {
            question: q.question.clone(),
            header: q.header.clone(),
            options: q.options.iter().map(Into::into).collect(),
            multi_select: q.multi_select,
            allow_other: q.allow_other,
            placeholder: q.placeholder.clone(),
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
    pub tool_status: Option<String>,
    pub approval: Option<UiMirrorApproval>,
    pub approval_outcome: Option<String>,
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
            tool_status: m.tool_status.clone(),
            approval: m.approval.as_ref().map(Into::into),
            approval_outcome: m.approval_outcome.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiMirrorRowKind {
    Message,
    Interrupt,
    Question,
    Approval,
    ApprovalResolved,
    Thinking,
    Plan,
    Notice,
    Tools,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiMirrorRow {
    pub key: i64,
    pub kind: UiMirrorRowKind,
    /// `Message` / `Interrupt` / `Question` / `Approval` / `ApprovalResolved` / `Thinking` / `Plan` / `Notice` 时非空。
    pub message: Option<UiMirrorMessage>,
    /// `Tools` 时非空。
    pub tools: Vec<UiMirrorMessage>,
    /// `Question` 时是否仍可作答。
    pub question_active: bool,
    /// `Question` 时已回流的作答标签列表；`question_answered` 为 true 且 `answered_labels` 为空表示「已处理」。
    pub question_answered: bool,
    pub answered_labels: Vec<String>,
    /// `Approval` 时是否仍可点击审批。
    pub approval_active: bool,
}

impl From<&BuiltMirrorRow> for UiMirrorRow {
    fn from(row: &BuiltMirrorRow) -> Self {
        let simple = |kind: UiMirrorRowKind, msg: &MirrorMessage| Self {
            key: row.key as i64,
            kind,
            message: Some(msg.into()),
            tools: Vec::new(),
            question_active: false,
            question_answered: false,
            answered_labels: Vec::new(),
            approval_active: false,
        };
        match &row.kind {
            MirrorRowKind::Message { msg } => simple(UiMirrorRowKind::Message, msg),
            MirrorRowKind::Interrupt { msg } => simple(UiMirrorRowKind::Interrupt, msg),
            MirrorRowKind::ApprovalResolved { msg } => {
                simple(UiMirrorRowKind::ApprovalResolved, msg)
            }
            MirrorRowKind::Thinking { msg } => simple(UiMirrorRowKind::Thinking, msg),
            MirrorRowKind::Plan { msg } => simple(UiMirrorRowKind::Plan, msg),
            MirrorRowKind::Notice { msg } => simple(UiMirrorRowKind::Notice, msg),
            MirrorRowKind::Approval { msg, active } => Self {
                approval_active: *active,
                ..simple(UiMirrorRowKind::Approval, msg)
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
                approval_active: false,
            },
            MirrorRowKind::Tools { tools } => Self {
                key: row.key as i64,
                kind: UiMirrorRowKind::Tools,
                message: None,
                tools: tools.iter().map(Into::into).collect(),
                question_active: false,
                question_answered: false,
                answered_labels: Vec::new(),
                approval_active: false,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiMirrorViewMode {
    Chat,
    Terminal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiTerminalKey {
    Escape,
    CtrlC,
    CtrlD,
    CtrlU,
    Tab,
    ShiftTab,
    Enter,
    Backspace,
    Space,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    KeyY,
    KeyN,
    KeyA,
    Digit1,
    Digit2,
    Digit3,
    Digit4,
}

impl From<UiTerminalKey> for TerminalKey {
    fn from(v: UiTerminalKey) -> Self {
        match v {
            UiTerminalKey::Escape => Self::Escape,
            UiTerminalKey::CtrlC => Self::CtrlC,
            UiTerminalKey::CtrlD => Self::CtrlD,
            UiTerminalKey::CtrlU => Self::CtrlU,
            UiTerminalKey::Tab => Self::Tab,
            UiTerminalKey::ShiftTab => Self::ShiftTab,
            UiTerminalKey::Enter => Self::Enter,
            UiTerminalKey::Backspace => Self::Backspace,
            UiTerminalKey::Space => Self::Space,
            UiTerminalKey::Up => Self::Up,
            UiTerminalKey::Down => Self::Down,
            UiTerminalKey::Left => Self::Left,
            UiTerminalKey::Right => Self::Right,
            UiTerminalKey::Home => Self::Home,
            UiTerminalKey::End => Self::End,
            UiTerminalKey::PageUp => Self::PageUp,
            UiTerminalKey::PageDown => Self::PageDown,
            UiTerminalKey::KeyY => Self::KeyY,
            UiTerminalKey::KeyN => Self::KeyN,
            UiTerminalKey::KeyA => Self::KeyA,
            UiTerminalKey::Digit1 => Self::Digit1,
            UiTerminalKey::Digit2 => Self::Digit2,
            UiTerminalKey::Digit3 => Self::Digit3,
            UiTerminalKey::Digit4 => Self::Digit4,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiTerminalSpan {
    pub text: String,
    pub fg: Option<String>,
    pub bg: Option<String>,
    pub bold: bool,
    pub dim: bool,
    pub inverse: bool,
}

impl From<&TerminalSpan> for UiTerminalSpan {
    fn from(s: &TerminalSpan) -> Self {
        Self {
            text: s.text.clone(),
            fg: s.fg.clone(),
            bg: s.bg.clone(),
            bold: s.bold,
            dim: s.dim,
            inverse: s.inverse,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiTerminalLine {
    pub spans: Vec<UiTerminalSpan>,
    pub wrapped: bool,
}

impl From<&TerminalLine> for UiTerminalLine {
    fn from(l: &TerminalLine) -> Self {
        Self {
            spans: l.spans.iter().map(Into::into).collect(),
            wrapped: l.wrapped,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiTerminalScreen {
    pub cols: u16,
    pub rows: u16,
    pub cursor_row: u16,
    pub cursor_col: u16,
    pub cursor_visible: bool,
    pub alt_screen: bool,
    pub lines: Vec<UiTerminalLine>,
}

/// 手机端流式终端本地模拟器的视口切片（同步按需读取，不含全量历史）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiTerminalViewport {
    pub cols: u16,
    pub rows: u16,
    /// 当前可用的回滚历史行数（最高 5000）。
    pub history_size: u32,
    /// 当前向上回看的偏移行数（0 = 在底部跟随最新输出）。
    pub display_offset: u32,
    pub alt_screen: bool,
    /// 光标在 `lines` 里的行下标；光标不可见或已滚出 `lines` 时为 None。
    pub cursor_row: Option<u32>,
    /// 光标列号（0 基）；与 `cursor_row` 同为 Some / None。
    pub cursor_col: Option<u16>,
    pub cursor_visible: bool,
    /// 本地视口单调代数（i64 避免 Dart 侧 BigInt）。
    pub generation: i64,
    pub lines: Vec<UiTerminalLine>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiHistoryFailReason {
    DesktopOffline,
    ProjectNotFound,
    NotSupported,
    SessionNotFound,
    UnsupportedAgent,
    ReadFailed,
    Timeout,
}

impl From<HistoryFailReason> for UiHistoryFailReason {
    fn from(v: HistoryFailReason) -> Self {
        match v {
            HistoryFailReason::DesktopOffline => Self::DesktopOffline,
            HistoryFailReason::ProjectNotFound => Self::ProjectNotFound,
            HistoryFailReason::NotSupported => Self::NotSupported,
            HistoryFailReason::SessionNotFound => Self::SessionNotFound,
            HistoryFailReason::UnsupportedAgent => Self::UnsupportedAgent,
            HistoryFailReason::ReadFailed => Self::ReadFailed,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiHistorySession {
    pub session_id: String,
    pub agent: String,
    pub agent_label: String,
    pub title: String,
    pub timestamp: String,
    pub can_resume: bool,
    pub live_pane_id: Option<String>,
}

impl From<&MobileHistorySession> for UiHistorySession {
    fn from(s: &MobileHistorySession) -> Self {
        Self {
            session_id: s.session_id.clone(),
            agent: s.agent.clone(),
            agent_label: s.agent_label.clone(),
            title: s.title.clone(),
            timestamp: s.timestamp.clone(),
            can_resume: s.can_resume,
            live_pane_id: s.live_pane_id.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiHistoryListState {
    pub project_id: String,
    pub project_name: String,
    pub loading: bool,
    pub sessions: Vec<UiHistorySession>,
    pub error: Option<UiHistoryFailReason>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiHistoryPreviewState {
    pub project_id: String,
    pub project_name: String,
    pub session: UiHistorySession,
    pub rows: Vec<UiMirrorRow>,
    /// 为 true 时 `rows` 被省略为空：与上一份送达 Flutter 的同一条历史会话的行完全相同，
    /// 接收方应沿用上一份的行（见 Dart `mergeElidedState`）。核心快照里恒为 false。
    pub rows_unchanged: bool,
    pub has_more: bool,
    pub loaded: bool,
    pub loading_older: bool,
    pub error: Option<UiHistoryFailReason>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiAssistFailReason {
    DesktopOffline,
    PaneNotFound,
    NotSupported,
    ReadFailed,
    /// 本地判定：请求发出 15s 内桌面端没有回应（协议里没有对应值，只由移动端核心产生）。
    Timeout,
}

impl From<AssistFailReason> for UiAssistFailReason {
    fn from(v: AssistFailReason) -> Self {
        match v {
            AssistFailReason::DesktopOffline => Self::DesktopOffline,
            AssistFailReason::PaneNotFound => Self::PaneNotFound,
            AssistFailReason::NotSupported => Self::NotSupported,
            AssistFailReason::ReadFailed => Self::ReadFailed,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiProjectFile {
    pub path: String,
}

impl From<&MobileProjectFile> for UiProjectFile {
    fn from(f: &MobileProjectFile) -> Self {
        Self {
            path: f.path.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiSkillItem {
    pub name: String,
    pub description: String,
    pub source: String,
}

impl From<&MobileSkillItem> for UiSkillItem {
    fn from(s: &MobileSkillItem) -> Self {
        Self {
            name: s.name.clone(),
            description: s.description.clone(),
            source: s.source.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiFilesAssistState {
    pub pane_id: String,
    pub query: String,
    pub loading: bool,
    pub files: Vec<UiProjectFile>,
    pub truncated: bool,
    pub error: Option<UiAssistFailReason>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiSkillsAssistState {
    pub pane_id: String,
    pub loading: bool,
    pub loaded: bool,
    pub prefix: String,
    pub skills: Vec<UiSkillItem>,
    pub error: Option<UiAssistFailReason>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UiAssistState {
    pub files: Option<UiFilesAssistState>,
    pub skills: Option<UiSkillsAssistState>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiAttachmentState {
    Queued,
    Uploading,
    Finalizing,
    Ready,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiAttachmentFailReason {
    DesktopOffline,
    PaneNotFound,
    UploadNotFound,
    InvalidChunk,
    WriteFailed,
    RemoteFailed,
    Timeout,
    Disconnected,
    ReadFailed,
    Expired,
}

impl From<UploadFailReason> for UiAttachmentFailReason {
    fn from(v: UploadFailReason) -> Self {
        match v {
            UploadFailReason::DesktopOffline => Self::DesktopOffline,
            UploadFailReason::PaneNotFound => Self::PaneNotFound,
            UploadFailReason::UploadNotFound => Self::UploadNotFound,
            UploadFailReason::InvalidChunk => Self::InvalidChunk,
            UploadFailReason::WriteFailed => Self::WriteFailed,
            UploadFailReason::RemoteFailed => Self::RemoteFailed,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiQuestionAnswerItem {
    pub option_indices: Vec<u32>,
    pub custom_text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiUploadFileInput {
    pub local_path: String,
    pub name: String,
    pub mime: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiAttachment {
    pub id: String,
    pub upload_id: String,
    pub name: String,
    pub mime: String,
    pub local_path: String,
    pub size: i64,
    pub sent_bytes: i64,
    pub is_image: bool,
    pub large: bool,
    pub state: UiAttachmentState,
    pub fail_reason: Option<UiAttachmentFailReason>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiMirrorState {
    pub pane_id: String,
    pub title: String,
    /// `"agent"` = PC 原生 GUI 会话（禁止切换终端）；None = 终端会话。
    pub session_kind: Option<String>,
    pub driver: Option<String>,
    pub rows: Vec<UiMirrorRow>,
    /// 为 true 时 `rows` 被省略为空：与上一份送达 Flutter 的同一 pane 的行完全相同，
    /// 接收方应沿用上一份的行（见 Dart `mergeElidedState`）。核心快照里恒为 false。
    pub rows_unchanged: bool,
    pub has_more: bool,
    pub loaded: bool,
    pub loading_older: bool,
    pub closed: bool,
    pub has_active_question: bool,
    pub has_active_approval: bool,
    pub pending_command_id: Option<String>,
    pub answered_progress: HashMap<i64, u32>,
    pub receipt: Option<UiCommandReceipt>,
    pub view_mode: UiMirrorViewMode,
    pub terminal_screen: Option<UiTerminalScreen>,
    pub terminal_loaded: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiStartMode {
    Start,
    Resume,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiStartSessionState {
    pub request_id: String,
    pub mode: UiStartMode,
    pub project_name: String,
    pub resume_session_id: Option<String>,
}

/// 系统通知的种类（判据见 `pane_alerts` 模块）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiPaneAlertKind {
    /// AI 任务完成（桌面端完成计数变大）
    Completion,
    /// AI 停下来等你处理（桌面端黄灯上升沿）
    Attention,
}

/// 一条待发的系统通知。Flutter 按 `seq` 去重，只处理比上次大的。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiPaneAlert {
    /// 本客户端实例内单调递增（从 1 起）
    pub seq: i64,
    pub kind: UiPaneAlertKind,
    pub desktop_key: String,
    pub desktop_name: Option<String>,
    pub project_name: String,
    pub pane_id: String,
    pub pane_title: String,
    /// 点通知打开该会话的深链（`miniterm://open?url=...#pane=...`），走与外部深链同一条路径：
    /// 已连着这台桌面就直接进镜像，否则切过去、等快照到了再进。
    pub open_link: String,
    /// 由重连后的全量快照补报（断线期间发生），而不是实时增量
    pub catch_up: bool,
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
    pub supports_question_batch: bool,
    pub supports_agent_sessions: bool,
    pub supports_terminal_stream: bool,
    pub projects: Vec<UiProject>,
    pub launchers: Vec<UiLauncher>,
    pub gui_drivers: Vec<UiGuiDriver>,
    pub mirror: Option<UiMirrorState>,
    pub starting: Option<UiStartSessionState>,
    pub start_error: Option<UiStartError>,
    pub history_list: Option<UiHistoryListState>,
    pub history_preview: Option<UiHistoryPreviewState>,
    pub assist: UiAssistState,
    pub attachments_by_pane: HashMap<String, Vec<UiAttachment>>,
    /// 最近的系统通知（按 `seq` 升序，最多 8 条）。
    /// 是一扇滑动窗口而不是队列：Flutter 记住处理过的最大 `seq`，每份状态只挑更大的。
    pub alerts: Vec<UiPaneAlert>,
}
