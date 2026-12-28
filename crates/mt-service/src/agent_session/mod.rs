//! 无 GPUI 的 GUI Agent Session 服务运行时（Codex `app-server` + Claude `stream-json` + Antigravity
//! `agy acp` + pi `pi --mode rpc`）。
//!
//! 对外统一由 [`AgentSessionManager`] 编排生命周期、持久化（`agent_sessions.db`）、
//! 队列/转向、非侵入 Git Checkpoint 与双向权限审批/提问应答。

pub mod agy;
pub mod claude;
mod claude_autocompact;
mod claude_context;
pub mod codex;
pub mod manager;
pub mod pi;
pub mod store;
pub mod subagent_transcript;
pub mod transport;

pub use manager::{
    AgentManagerEvent, AgentSessionManager, CreateSessionRequest, DriverBinaryConfig,
    QueuedEditStart, ResumeSessionRequest, RewindResult, SKILL_SCAN_TIMEOUT, SkillScanner,
    SubmissionRoute,
};
pub use store::{AgentSessionDb, TurnsPage, WriteStats};
pub use subagent_transcript::{SubagentTranscript, TranscriptGoal, TranscriptWatch};
pub use transport::{probe_available_drivers, probe_available_drivers_in};
