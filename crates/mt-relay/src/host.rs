//! 桌面侧注入接口。
//!
//! 中转体系要读写桌面端的状态(项目表、AI 启动器名单、PTY、AI 会话身份),
//! 但本 crate **不依赖 mt-pty / mt-app / gpui** —— 这些依赖全部收敛到这里的两个
//! trait 上,由上层(Wave 2 的 mt-app)实现并在构造 [`MobileRelayManager`] 时注入。
//!
//! - [`RelayHost`]:入向查询(桌面端状态 → 中转)。原来靠 `tauri::State` 现取
//!   `PtyManager` / `HookState` / `read_config(app)` 的那些地方,现在走它。
//! - [`RelayEvents`]:出向动作(中转 → 桌面端)。对应原来四个 Tauri 事件:
//!   `mobile-relay-status` / `mobile-relay-pairing-code` /
//!   `mobile-rename-pane` / `mobile-start-session`。前两个是状态通知,后两个
//!   原本 emit 给前端由 TS 执行,现在直接是桌面侧的动作回调(建 pane / 改标题)。
//!
//! **两个 trait 的方法都可能在 tokio 工作线程上被调用**(连接循环与镜像轮询都在
//! 后台运行时里),实现方自己负责跳回 UI 线程。
//!
//! [`MobileRelayManager`]: crate::MobileRelayManager

use std::time::SystemTime;

use serde::{Deserialize, Serialize};

pub use mt_ai::hook_server::HookSessionId;
pub use mt_relay_protocol::{TerminalLine, TerminalSpan};

/// 桌面端当前终端屏幕的只读切面（供移动端终端视图按需推送）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostTerminalScreen {
    pub generation: u64,
    pub cols: u16,
    pub rows: u16,
    pub cursor_row: u16,
    pub cursor_col: u16,
    pub cursor_visible: bool,
    pub alt_screen: bool,
    pub lines: Vec<TerminalLine>,
}

use crate::relay::{
    MobileRelayStatusPayload, RenamePanePayload, ResumeSessionPayload, StartSessionPayload,
    UploadLanded, UploadLanding, UploadReceivedPayload,
};

/// 一条具名的"怎么起一个 AI 会话"。
///
/// 形状与 `mt_config::AiLauncher` 一致(serde 也对齐),但本 crate **不依赖
/// mt-config**:启动器名单由宿主注入,配置的读写归配置层。
/// ADR 0002 的边界在此:`command` / `shell` 只在桌面端进程内流转,
/// 发给移动端的只有 `id` + `name`。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiLauncher {
    pub id: String,
    /// 展示名(移动端弹层里看到的就是它)
    pub name: String,
    /// 引用 `available_shells` 里的条目名;None / 空 = 用 `default_shell`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    pub command: String,
}

/// 移动端发起会话时要校验的项目投影(桌面端项目表的最小切面)。
#[derive(Debug, Clone, PartialEq)]
pub struct RelayProject {
    pub path: String,
    /// SSH 远程项目引用的连接 id;本地项目为 None
    pub ssh_connection_id: Option<String>,
}

/// 中转体系向桌面端要东西的入口。
pub trait RelayHost: Send + Sync + 'static {
    /// 当前配置里的 AI 启动器名单(配置整块缺失时由实现方回落预置条目)。
    /// 每次需要时现取:它是低频数据,没必要在中转层再维护一份副本。
    fn launchers(&self) -> Vec<AiLauncher>;

    /// 按 id 取项目(移动端发起会话时校验目标存在且支持)。
    fn project(&self, project_id: &str) -> Option<RelayProject>;

    /// 把一段文本写穿到指定 PTY,语义必须等价"本人在桌面对该终端敲了这些字节"
    /// (输入跟踪 / AI marker / SSH autofill 解除一个都不能少)。
    fn write_pty(&self, pty_id: u32, data: String) -> Result<(), String>;

    /// 该 PTY 的终端此刻是否开着 bracketed paste(DECSET 2004,由终端里跑的程序开关)。
    /// 移动端指令据此决定正文要不要包 `ESC[200~ … ESC[201~` —— 与桌面端粘贴同一判据。
    /// 默认 false:不知道就按没开处理(正文裸写,提交回车靠间隔分开写,见 relay.rs)。
    fn bracketed_paste(&self, _pty_id: u32) -> bool {
        false
    }

    /// hook 上报过的会话身份(pty → agent + session_id);None = 未启用 hook 或尚未上报。
    /// 镜像绑定的第一层就靠它精确定位会话文件。
    fn hook_session(&self, pty_id: u32) -> Option<HookSessionId>;

    /// 输入检测识别到的 agent 名(无 hook 时判断"这个 agent 有没有会话记录")。
    fn ai_session_agent(&self, pty_id: u32) -> Option<String>;

    /// 本轮 AI 会话的启动时刻(启发式绑定的 mtime 下限);不在 AI 会话中返回 None。
    fn ai_session_started_at(&self, pty_id: u32) -> Option<SystemTime>;

    /// pane 已知的会话身份(回落):未开 hook 或 Codex resume 不重报 SessionStart 时,
    /// 从桌面端 `pane.ai_session` 补出精确身份,避免恢复的旧会话进入镜像时空白或串台。
    fn pane_session(&self, _pty_id: u32) -> Option<HookSessionId> {
        None
    }

    /// 按会话 id 查找正在桌面端某个活跃 AI pane 中运行该会话的 `pane_id`。
    /// 用于历史列表标出「运行中」,以及继续对话时直接复用现成 pane 不重复开 tab。
    fn live_session_pane(&self, _session_id: &str) -> Option<String> {
        None
    }

    /// 目标 PTY 的终端画面代数（每次 VT 输出变更递增）；无变化时跳过锁 grid。
    fn terminal_generation(&self, _pty_id: u32) -> Option<u64> {
        None
    }

    /// 提取目标 PTY 当前只读终端屏幕快照（含有限回滚历史）；绝不触发 resize。
    fn terminal_screen(&self, _pty_id: u32) -> Option<HostTerminalScreen> {
        None
    }

    /// 目标 PTY 此刻是否开着应用光标键模式（DECCKM / `APP_CURSOR`）。
    /// 移动端终端应急按键的方向键与 Home/End 据此决定编码序列。
    fn app_cursor_mode(&self, _pty_id: u32) -> bool {
        false
    }

    /// 写入一个移动端终端应急按键。`legacy` 是 [`crate::assist::encode_terminal_key`]
    /// 给出的**传统字节**;宿主可按该终端此刻的输入协议改写编码后再写穿,语义同
    /// [`Self::write_pty`]。
    ///
    /// 默认原样写入。Windows 本地 ConPTY 开着 win32-input-mode 时,conhost 会把裸 `ESC`
    /// 挂到下一键(Esc 丢失、下一键变成 Alt+键),桌面实现须换成与键盘同一张表的按键记录。
    fn write_terminal_key(&self, pty_id: u32, legacy: String) -> Result<(), String> {
        self.write_pty(pty_id, legacy)
    }
}

/// 中转体系推给桌面端的状态与动作。
pub trait RelayEvents: Send + Sync + 'static {
    /// 连接状态变化(原 `mobile-relay-status` 事件),设置页「移动端」区域展示。
    fn status_changed(&self, status: MobileRelayStatusPayload);

    /// 中转签发的一次性配对码(原 `mobile-relay-pairing-code` 事件),用于出二维码。
    fn pairing_code(&self, code: String);

    /// 移动端改会话名(原 `mobile-rename-pane` 事件)。标题已收敛过,
    /// 空串 = 清除自定义名、回落 shell 名。
    fn rename_pane(&self, payload: RenamePanePayload);

    /// 移动端发起新 AI 会话(原 `mobile-start-session` 事件)。校验已通过,
    /// 桌面侧负责建 pane 并写入启动命令,完成后调
    /// [`MobileRelayManager::start_session_result`] 回执。
    ///
    /// [`MobileRelayManager::start_session_result`]: crate::MobileRelayManager::start_session_result
    fn start_session(&self, payload: StartSessionPayload);

    /// 移动端基于历史会话继续对话:校验与 cwd 反查已通过,桌面侧若已有活 pane
    /// 直接复用回执,否则建后台 pane、写回会话身份并写入续接命令,完成后调
    /// [`MobileRelayManager::start_session_result`] 回执。
    fn resume_session(&self, _payload: ResumeSessionPayload) {}

    /// 移动端附件收齐(issue #111):字节已在**暂存目录**落成定名文件,交宿主落到最终
    /// 位置并给出**插入文本**(加好引号的路径),发送指令时这段文本作为一次粘贴写进终端。
    /// mt-app 的口径:本机 / WSL 项目把暂存文件移进 `<项目根>/.mini-term/pasted/`
    /// (本机原路径 / `/mnt/<盘>/…` / WSL 发行版里的 Linux 路径),SSH 项目传到远程粘贴
    /// 目录、插入远端路径。落地后的本机文件经 [`UploadLanded::local_path`] 交回,
    /// 取消 / 回收时删的是它。
    ///
    /// 可当场答复,也可返回 [`UploadLanding::Deferred`],做完(移动文件 / SSH 上传)再调
    /// [`MobileRelayManager::upload_landed`] 回执。文件 IO 与 SSH 上传**不能**在这个回调
    /// 所在的 tokio 线程上同步做:前者会卡住连接循环,后者 mt-remote 的阻塞 API 内部
    /// `block_on`,与本 crate 共用运行时时会嵌套 panic。
    ///
    /// 默认把暂存文件原地当最终位置、本机路径加引号当场就绪 —— 只适合测试与「尚未接线」
    /// 的占位宿主。
    ///
    /// [`MobileRelayManager::upload_landed`]: crate::MobileRelayManager::upload_landed
    fn upload_received(&self, payload: UploadReceivedPayload) -> UploadLanding {
        UploadLanding::Ready(UploadLanded {
            insert_text: format!("\"{}\"", payload.local_path.display()),
            local_path: Some(payload.local_path),
        })
    }
}

/// 什么都不做的宿主实现。
///
/// **只给测试和"尚未接线"的占位场景用**:它让 `launchers()` / `project()` 恒空,
/// 移动端会看到"项目不存在 / 启动器不存在",镜像绑定永远退不出空快照。
/// 生产路径必须注入真正的实现。
pub struct NoopRelayHost;

impl RelayHost for NoopRelayHost {
    fn launchers(&self) -> Vec<AiLauncher> {
        Vec::new()
    }
    fn project(&self, _project_id: &str) -> Option<RelayProject> {
        None
    }
    fn write_pty(&self, _pty_id: u32, _data: String) -> Result<(), String> {
        Err("relay host not wired".into())
    }
    fn hook_session(&self, _pty_id: u32) -> Option<HookSessionId> {
        None
    }
    fn ai_session_agent(&self, _pty_id: u32) -> Option<String> {
        None
    }
    fn ai_session_started_at(&self, _pty_id: u32) -> Option<SystemTime> {
        None
    }
}

impl RelayEvents for NoopRelayHost {
    fn status_changed(&self, _status: MobileRelayStatusPayload) {}
    fn pairing_code(&self, _code: String) {}
    fn rename_pane(&self, _payload: RenamePanePayload) {}
    fn start_session(&self, _payload: StartSessionPayload) {}
}
