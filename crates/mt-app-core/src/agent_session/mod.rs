//! 非终端 GUI Agent Session 的纯领域模型、事件归并状态机与流式 Markdown 切分。
//!
//! 本模块位于 `mt-app-core`：零 GPUI、零 tokio、零 `mt-remote` 依赖，
//! 供 `mt-service::agent_session`（无头运行时）与 `mt-app::agent_session`（GPUI 视图）共用。

pub mod composer_menu;
pub mod model;
pub mod reducer;
pub mod stream_md;

pub use composer_menu::*;
pub use model::*;
pub use reducer::{ReduceEffects, StatusChangeNotice, classify_tool_category, reduce_event};
pub use stream_md::{StreamingMarkdownSplit, split_streaming_markdown};
