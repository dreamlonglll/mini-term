//! mini-term 进程内无 GPUI 服务运行时。
//!
//! 承载与 GUI 窗口无关的全部应用服务：HTTP 共享客户端、模型价格表拉取、
//! 凭据封存、版本检查、远程推送、AI 通知状态机、SSH 子进程探测与活动抄送、
//! 终端会话运行时（[`terminal_session`]）、核心状态模型与纯逻辑（[`store`]）、
//! 以及移动端中转服务引擎（[`relay`]）。
//!
//! **依赖红线**：绝不依赖 `gpui` / `gpui-component` / `mt-ui`（由 `tests/layers.test.cjs` 守门）。

pub mod agent_session;
pub mod extensions;
pub mod http;
pub mod notify;
pub mod pricing;
pub mod relay;
pub mod relay_agent;
pub mod remote_notify;
pub mod secrets;
pub mod ssh_activity;
pub mod ssh_process;
pub mod store;
pub mod terminal_session;
pub mod update_check;
