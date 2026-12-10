//! 非终端 GUI Agent Session 的纯领域模型、事件归并状态机与流式 Markdown 切分。
//!
//! 本模块位于 `mt-app-core`：零 GPUI、零 tokio、零 `mt-remote` 依赖，
//! 供 `mt-service::agent_session`（无头运行时）与 `mt-app::agent_session`（GPUI 视图）共用。

pub mod background_tasks;
pub mod chat_layout;
pub mod composer_controls;
pub mod composer_glow;
pub mod composer_logic;
pub mod composer_menu;
pub mod composer_notices;
pub mod diff_rows;
pub mod fork;
pub mod history_find;
pub mod host_commands;
pub mod link_actions;
pub mod message_format;
pub mod message_images;
pub mod message_links;
pub mod model;
pub mod model_catalog;
pub mod new_rows;
pub mod presentation;
mod prompts;
pub mod queue;
pub mod reducer;
pub mod row_diff;
pub mod session_context;
pub mod thread_extras;
pub mod tools;
pub mod transcript_nav;

pub use background_tasks::*;
pub use chat_layout::*;
pub use composer_controls::*;
pub use composer_glow::*;
pub use composer_logic::*;
pub use composer_menu::*;
pub use composer_notices::*;
pub use diff_rows::*;
pub use fork::*;
pub use history_find::*;
pub use host_commands::*;
pub use link_actions::*;
pub use message_format::*;
pub use message_images::*;
pub use message_links::*;
pub use model::*;
pub use model_catalog::*;
pub use new_rows::*;
pub use presentation::*;
pub use prompts::*;
pub use queue::{QueuedEditOutcome, SendAllBlock};
pub use reducer::{
    PersistDelta, ReduceEffects, SEND_FAILED_CODE, StatusChangeNotice, classify_error_notice,
    classify_tool_category, coalesce_driver_events, effective_notice_action,
    reconcile_interrupted_on_load, reduce_event, reduce_events_batch,
};
pub use row_diff::{KeyedRow, RowDiff, diff_keyed_rows};
pub use session_context::{build_handoff_context, session_context_for_copy};
pub use thread_extras::{apply_thread_extras, encode_thread_extras};
pub use tools::*;
pub use transcript_nav::*;
