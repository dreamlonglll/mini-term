//! AI 感知:hook 上报、状态判定、会话记录读取。
//!
//! **这是 mini-term 真正的差异化所在,也是迁移中最不该动逻辑的一块。**
//! 整块与 Tauri 的耦合只有两处(读配置目录、emit 状态事件),其余是纯 Rust,
//! 已按**逐字搬运**的原则移入,没有顺手重构。
//!
//! # 已移入
//!
//! | 来源 | 行数 | 落位 |
//! |---|---|---|
//! | `src-tauri/src/hook_server.rs` | 1187 | [`hook_server`] |
//! | `src-tauri/src/hook_registry.rs` | 1111 | [`hook_registry`] |
//! | `src-tauri/src/process_monitor.rs` | 571 | [`monitor`] |
//! | `src-tauri/src/ai_sessions.rs` | 2348 | [`sessions`] |
//! | `src-tauri/src/pty.rs` 的 AI 命令识别 / 打断识别 | — | [`detect`] + [`tracker`] |
//! | `src-tauri/src/mobile_mirror.rs::agent_has_session_log` | — | [`sessions`] |
//! | mt-app 的 `ssh_registry.rs`(SSH 工具 skill 启停,2026-09 下沉) | 1131 | [`ssh_registry`] |
//!
//! `hook_registry` 与 `ssh_registry` 共动 `~/.claude/settings.json`,读改写统一走
//! crate 私有的 `claude_settings`(原子写 + 进程内串行)。
//! # 搬运时的红线(仍然生效)
//!
//! - **降级结论必须落盘**:用户打断([`hook_server::note_user_interrupt`])与停摆
//!   兜底(`monitor::stall_settle_target`,10s 双静默)得出的结论要写回 hook 状态,
//!   触发一次即收敛。v0.9.3 那版无记忆兜底会让假完成每 20~50s 重复播报 —— 这条
//!   铁律不能丢失。无 hook 的降级路径同理:完成只认「用户提交过的回合」的第一个
//!   下降沿([`SessionTracker::take_turn`] 那道回合闩),其余下降沿带 `Quiet`。
//! - **正等用户批准的 pane 豁免停摆兜底**(上次 cause 属 attention 类,如 Codex 的
//!   `PermissionRequest`),否则黄灯会被抹掉。
//! - **Grok 的两处结构性差异**见 [`hook_registry`] 的模块注释:
//!   ① Claude 兼容层导致同一事件来两趟,靠 `GROK_SESSION_ID` + 有无 argv 丢弃
//!   (只注册了 Claude 的用户必须放行);② 注册进 `~/.grok/hooks/` 的必须是
//!   **不含空格的裸文件名**。
//! - **Claude / Codex / pi / Grok / OMP 有移动镜像可解析的会话记录**
//!   ([`sessions::agent_has_session_log`])。opencode 必须在镜像绑定时跳过,
//!   否则会绑到同项目其它 agent 的最新会话文件。
//! - **oh-my-pi(omp) 与 pi 的 hook 不走 sidecar**:扩展点是进程内加载的 TS 模块,
//!   [`hook_registry`] 把自带的扩展整份写进 `~/.omp/agent/extensions/` /
//!   `~/.pi/agent/extensions/`,扩展在 CLI 进程内 `fetch` 本地 hook 服务器,事件名
//!   翻译成与 Claude 同名的 PascalCase。两家扩展 API 已分叉,模板各一份。
//! - **OpenCode 同样走进程内 TS 插件,只认 2.x**:写的是插件的 **TUI 部件**
//!   (`~/.config/opencode/plugins/miniterm/tui.ts`)而不是 server 部件 —— 2.x 默认所有
//!   终端共用一个后台服务,server 部件拿到的环境变量是第一个拉起服务的终端那份,分不清
//!   pane。只报当前看着的那个根会话;父会话撞上还在跑的子代理时完成延后(子代理总在
//!   后台跑)。opencode 仍没有可解析的会话记录,会话身份只来自 hook。
//! - **Antigravity CLI(agy)走 sidecar,但口径与别家不同**:只注册 `PreInvocation` /
//!   `Stop`(绝不注册 `PreToolUse` —— sidecar 对 agy 输出的 `{}` 在那上面等于拒绝工具);
//!   子代理事件(`lastUserInput` 为空)整条丢弃;退出不发任何 hook,由 monitor 的
//!   退出兜底(`monitor::exit_settle_due`,同样落盘)收成 idle。见 [`hook_registry`] 的
//!   agy 段与 `hook_server` 的 `route_agy_event`。
//! - **子代理的名册只认 Claude,而且不能只信 hook**([`subagents`]):被打断 / 停掉的子代理一个 hook
//!   都不发,轮询线程要看它自己的记录末尾才知道已经停了。
//! - **hook 接收端原样保留**:端口(23456 起,冲突递增 5 次)、路由(`POST /hook`)、
//!   payload 形状一个字都没改 —— 各家已注册在用户机器上的 hook 命令还得打得进来。
//! - **各家 CLI 的知识(识别口径、续接/fork 命令、会话怎么分桶、有无记录……)只住在
//!   [`agent`] 那张表里**,别处按 [`AgentKind`] 查表,不再写 agent 名字面量的 `match`。
//! - **会话记录的扫描入口按「会话来源」表遍历**(`sessions::sources`),用户停用了的
//!   agent 由 [`scan_scope`] 统一跳过;它只管扫描,状态 / hook / 镜像 / 续接不看它。
//!
//! # 与原实现的接口差异
//!
//! - `pty-status-change` 不再 `emit`,改成注入式 [`monitor::StatusSink`];
//!   `pty-ai-session` 走同一 trait 的 `session_identified`(默认 no-op)。
//!   **[`monitor::StatusEmitter`] 的去重表原样保留** —— 它防的是迟到 hook 事件推错
//!   状态后 monitor 的纠正被吞掉,与传输层无关。
//! - 输入检测那一路原本长在 `pty.rs` 里,现在由上层把 PTY 两个方向的字节旁路给
//!   [`AiPerception::observe_input`] / [`AiPerception::observe_output`]。
//!   本 crate 不依赖 mt-pty,也不依赖 gpui。
//! - 原先经 Tauri 解析的路径(`app_data_dir` 下的端口文件)改为显式参数传入。

pub mod agent;
mod claude_settings;
pub mod detect;
pub mod hook_registry;
pub mod hook_server;
pub mod monitor;
pub mod perception;
pub mod scan_scope;
pub mod sessions;
pub mod skills;
pub mod ssh_registry;
pub mod subagents;
pub mod submit;
pub mod tracker;
mod util;

pub use agent::{AgentKind, AgentSpec, CwdBucket};
pub use detect::{AI_COMMANDS, interactive_ai_command_name, is_interactive_ai_command};
pub use hook_server::{
    HookState, HookStatusInfo, OscBlockedKind, OscProgramState, OscStatus, is_attention_cause,
};
pub use monitor::{PaneCwd, SessionIdentity, StatusChange, StatusEmitter, StatusSink};
pub use perception::AiPerception;
pub use scan_scope::ScanScope;
pub use sessions::{AiSession, AiSessionMessage, LineageEdge, agent_has_session_log};
pub use subagents::{PaneSubagents, SubagentInfo, SubagentPhase};
pub use tracker::{SessionTracker, UserSubmit};
