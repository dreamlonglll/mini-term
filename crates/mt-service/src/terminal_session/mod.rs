//! 无 GPUI 依赖的终端会话运行时：PTY + 内置 SSH 链路 + 接管层 + VT 状态机 + AI 旁路。
//!
//! 这是原 `mt-app::pane` 的后端半场。将它从 GPUI `Entity` 中剥离之后：
//!
//! 1. **生命周期脱离视图**：会话由 `Arc<TerminalSession>` 持有，释放前端 `TerminalPane` 视图
//!    不会杀死底层 PTY / SSH 进程，之后可无损重新附着（`tests/headless_service_smoke.rs` 钉着）。
//!    ⚠️ mt-app 本身仍是「关窗 = 关应用」，不做关窗驻留：会话在 `on_app_quit` 里由
//!    `AppStore::shutdown_all_sessions` 统一回收，单个 pane 关闭 / 重启时由 `shutdown()` 回收；
//! 2. **全部后台驱动跑在共享 tokio 运行时上**（`mt_remote::shared_runtime_handle()`）：
//!    PTY spawn、16ms 信号合并唤醒循环、内置 SSH 链路、接管等首屏、子进程树探测、
//!    AI 标记定锚、OSC 标题限流、同步块超时释放均不再依赖 GPUI 主线程与 `cx.spawn`；
//! 3. **零 IPC 性能保留**：`emulator()` 直接暴露进程内 `Arc<TerminalEmulator>` 供 `mt-ui`
//!    渲染，维持零序列化、零拷贝的直喂架构；
//! 4. **纯无头可测**：不初始化 GPUI 即可在单测里起真实 PTY、驱动状态机、验证所有服务语义。
//!
//! # 后端：基底 + 可选的 SSH 接管层
//!
//! 会话的**基底**（`SessionBase`，由 [`SessionStart`] 决定）二选一：
//!
//! - **本地 PTY**：本地 shell，或系统 OpenSSH 回退的远程项目 pane（连接勾了「终端使用系统
//!   OpenSSH」：PTY 里直接跑 ssh.exe，密码走 `SshAutofill`）。PTY 在后台起，起好前的写入 /
//!   resize / 退出通知怎么攒、回填时按什么顺序交出去，全在 [`mt_app_core::pty_slot`]；
//! - **内置 SSH**（远程项目 pane 的默认形态）：mt-ssh 的 `ShellSession` 直接开 pty + `exec` 远端
//!   登录命令，远端字节直接进 emulator，不经 ssh.exe、不经 ConPTY。生命周期（连接中 → 在跑 →
//!   结束）在 [`mt_app_core::shell_link`]。
//!
//! 右键「SSH 连接」（连接没勾系统 OpenSSH）= **接管**（子模块 `ssh` 的 `Takeover`）：在基底上叠
//! 一条内置 SSH 会话。基底不杀、它的输出关闸丢弃（不进 emulator / AI 感知 / git 观察），终端交给
//! 叠加会话；叠加会话收场后本地提示符回到原来的行、接在远端内容下面（不清屏，见
//! `TerminalEmulator::begin_takeover` / `end_takeover`），再开闸。不给基底发任何字节。三种基底都能被接管。写入 /
//! 应答 / resize / 基底退出按接管阶段路由，路由表在 [`mt_app_core::ssh_takeover`]。
//!
//! ```text
//! 本地 PTY reader 线程 ─→ 基底闸 ─┬─(放行)→ emulator + AI 输出旁路 + git 观察 + quick_ssh
//! 内置 SSH 输出线程   ─→ 链路闸 ─┘  (接管期间基底闸丢弃;链路闸在建连提示画完前暂扣)
//! 用户写入 ─→ 路由 ─┬→ 基底(PtySlot 排队 / 内置 SSH 链路)
//!                  └→ 叠加层(连接中:行编辑 / 预输入 / Ctrl+C 取消;在跑:旁路后写会话)
//! ```
//!
//! 每条内置 SSH 链路一条后台驱动任务（子模块 `ssh` 的 `spawn_link`，跑在共享 tokio 运行时），
//! **严格按序**处理：建连提示（读到提示流结束）→ 建连结果 → 远端退出。远端输出在链路闸后暂扣，
//! 处理完建连结果才放行 —— 所以主机密钥提问、`Permanently added`、banner 这些一定先于 motd
//! 画出来。建连期间要用户答的（主机密钥 / 密码 / OTP / 私钥口令）在终端里读一行，按键**只**喂
//! 行编辑器，不进 AI 输入旁路、不发 `UserInput`、不进移动端；口径见 [`mt_app_core::shell_link`]
//! 模块注释。链路回调、接管的开始 / 收场这些 SSH 胶水在子模块 `ssh`，本文件只留路由的入口
//! （写入 / 应答 / resize / 退出）。

mod ssh;

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use futures::channel::{mpsc, oneshot};
use mt_ai::{AgentKind, submit};
use mt_app_core::ai::AiBridge;
use mt_app_core::markers::{self, MarkerBatch, MarkerSubmit};
use mt_app_core::output_gate::{GateState, OutputGate};
use mt_app_core::pty_slot::{PtyPhase, PtySlot};
use mt_app_core::quick_ssh::{QuickSshOutcome, QuickSshTracker, SshProcessProbe};
use mt_app_core::shell_link::{self, LinkPhase};
use mt_app_core::ssh_takeover::{self, BaseState, Sink, TakeoverState};
use mt_config::SshConnection;
use mt_pty::{PtySession, PtySpawn};
use mt_terminal::alacritty_terminal::event::Event as TermEvent;
use mt_terminal::alacritty_terminal::grid::Dimensions as _;
use mt_terminal::alacritty_terminal::term::TermMode;
use mt_terminal::{SyncRelease, TermSize, TerminalEmulator, TerminalPalette};
use parking_lot::Mutex;

use crate::notify::ToastKind;
use ssh::{DeferredExit, LinkRole, LinkSlot, Takeover, spawn_link};

/// OSC 52 权限位掩码：bit 0 = 允许写入剪贴板，bit 1 = 允许读取剪贴板。
const OSC52_WRITE_BIT: u8 = 0b01;
const OSC52_READ_BIT: u8 = 0b10;

/// 按下 Enter 到给 AI 任务标记定锚之间的等待窗口。
const MARK_SETTLE_DELAY: Duration = Duration::from_millis(200);

/// 唤醒循环合并 PTY 读信号的窗口（管 `drain_term_events` 应答节奏，恒 16ms）。
const DRAIN_PERIOD: Duration = Duration::from_millis(16);

/// OSC 0/2 标题推给上层的最小间隔（固定窗口节流）。
const OSC_TITLE_PERIOD: Duration = Duration::from_millis(250);

/// grid 尺寸停稳多久才把 resize 下发给 PTY（无头去抖窗口）。
pub const PTY_RESIZE_SETTLE: Duration = Duration::from_millis(120);

/// 「清除缓冲」发出 Ctrl+L 之后，多久之内的输出算 shell 那次清屏重画。
const CLEAR_REDRAW_WINDOW: Duration = Duration::from_millis(800);

/// RAII 任务句柄：丢弃时自动取消底层 tokio 任务（等价于 GPUI `Task` 的 drop 即取消）。
pub(super) struct AbortOnDrop(Option<tokio::task::JoinHandle<()>>);

impl AbortOnDrop {
    pub(super) fn new(handle: tokio::task::JoinHandle<()>) -> Self {
        Self(Some(handle))
    }

    /// 放开句柄（不再在 drop 时 abort），用于任务自身回调收尾时脱离。
    pub(super) fn release(&mut self) {
        self.0.take();
    }

    pub(super) fn abort(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.abort();
    }
}

/// 获取进程级共享 tokio 运行时句柄；极端情况下创建共享运行时失败时回落到局部兜底运行时。
pub(crate) fn runtime_handle() -> tokio::runtime::Handle {
    if let Ok(handle) = mt_remote::shared_runtime_handle() {
        return handle;
    }
    static FALLBACK: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    FALLBACK
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("mt-session-fallback")
                .enable_all()
                .build()
                .expect("fallback tokio runtime")
        })
        .handle()
        .clone()
}

/// 续接反查所得的会话启动目录，连同它属于哪个会话。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResumeCwd {
    pub session_id: String,
    pub cwd: String,
}

/// 终端会话发给核心服务层（`AppService` / `AppStore`）的事件。
pub enum SessionEvent {
    /// 子进程退出（退出码取不到为 `None`）。
    Exited(Option<u32>),
    /// PTY 没能起来（预检失败 / spawn 失败）。
    SpawnFailed(String),
    /// 本地 Windows shell 被自动重写为 WSL 启动时的一次性告知。
    WslOverride { distro: String, unix_path: String },
    /// 用户往这个会话键入了东西 —— 用于清掉 attention 黄灯。
    UserInput,
    /// 用户往 AI 会话提交了一行 → 打一批任务标记（⚑），锚点已定好。
    AiMarks(MarkerBatch),
    /// shell 通过 OSC 0/2 设置的窗口标题（已按 `OSC_TITLE_PERIOD` 节流）。
    Title(Option<String>),
    /// 启动恢复时后台反查到的会话 cwd，交还给 store 写回。
    ResumeCwd(ResumeCwd),
    /// 鼠标右键「SSH 连接」的已连接状态变化。
    SshConnected(Option<String>),
    /// 右键接管产生的结果提示（断线 / 失败 / 取消）。
    TakeoverToast { kind: ToastKind, message: String },
    /// OSC 52 请求写入系统剪贴板（由附着的桌面宿主决定执行）。
    ClipboardStore(String),
    /// OSC 52 请求读取系统剪贴板（由附着的桌面宿主读后调 `respond` 并回写 `write_raw`）。
    ClipboardLoad {
        format: Box<dyn FnOnce(&str) -> String + Send>,
    },
}

/// 终端会话发给附着渲染视图的重绘信号。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RedrawKind {
    /// 常规新输出（走全局重绘节拍器，回看时可点亮「回到底部」未读点）。
    Output,
    /// 同步块释放后的新帧（走全局重绘节拍器，不算新回看未读输出）。
    SyncReleased,
    /// 会话状态变更（退出 / 起失败 / 建连状态变化 / 接管切屏 / 清缓冲），应立即重绘视图与外壳。
    Immediate,
}

/// 终端当前的死亡/退出状态快照（供 UI 渲染退出条、起失败页、Enter 重启门控）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeadState {
    pub exited: bool,
    pub exit_code: Option<u32>,
    pub spawn_error: Option<String>,
    pub dead_since: Option<Instant>,
}

/// 起会话的「启动预案」：在后台线程上兑现成真正要 spawn 的参数。
pub type SessionLaunch = Box<dyn FnOnce() -> Result<PreparedLaunch, String> + Send>;

/// [`SessionLaunch`] 兑现后的产物。
pub struct PreparedLaunch {
    pub spec: PtySpawn,
    /// SSH 登录密码（系统 OpenSSH 回退的远程项目）。spawn 成功后在同一后台线程立刻注册 autofill。
    pub ssh_password: Option<String>,
    /// 续接反查所得的会话 cwd（只有启动恢复的续接 pane 才有）。
    pub resume_cwd: Option<ResumeCwd>,
}

/// 会话基底怎么起。
pub enum SessionStart {
    /// 本地 PTY（本地 shell / 系统 OpenSSH 回退的远程项目 pane），在后台兑现启动预案。
    Pty(SessionLaunch),
    /// 内置 SSH 的远程项目 pane：建会话时当场在共享 tokio 运行时开始建连。
    RemoteShell {
        conn: Box<SshConnection>,
        remote_path: String,
    },
}

/// 构造 [`TerminalSession`] 所需的配置参数（纯数据，无任何 GUI 类型）。
pub struct SessionConfig {
    pub pty_id: u32,
    pub start: SessionStart,
    pub user_env: Vec<(String, String)>,
    pub scrollback: usize,
    pub remote: bool,
    pub palette: TerminalPalette,
    pub osc52_write: bool,
    pub osc52_read: bool,
    pub ai: AiBridge,
}

/// 「清除缓冲」的执行计划。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClearBufferPlan {
    /// 程序已经退出：本地连屏带回看清掉。
    LocalAll,
    /// 只清回看，一个字节都不发。
    ScrollbackOnly,
    /// 清回看 + 给 shell 发 Ctrl+L，让它自己清屏、重画提示符。
    ShellRedraw,
}

/// 计算本次「清除缓冲」走哪一档。
pub fn clear_buffer_plan(
    dead: bool,
    ai_alive: bool,
    alt_screen: bool,
    remote: bool,
    shell_supports_ctrl_l: bool,
) -> ClearBufferPlan {
    if dead {
        return ClearBufferPlan::LocalAll;
    }
    if ai_alive || alt_screen {
        return ClearBufferPlan::ScrollbackOnly;
    }
    if remote || shell_supports_ctrl_l {
        ClearBufferPlan::ShellRedraw
    } else {
        ClearBufferPlan::ScrollbackOnly
    }
}

/// reader / watcher 线程 → 唤醒循环的信号。
pub(super) enum SessionSignal {
    Output,
    Exit(Option<u32>),
    SshConnected(Option<String>),
}

/// 会话基底后端。
enum SessionBase {
    Pty(PtySlot<PtySession>),
    Shell(LinkSlot),
}

struct SpawnOutcome {
    session: anyhow::Result<PtySession>,
    resume_cwd: Option<ResumeCwd>,
}

fn spawn_in_background<F>(
    launch: SessionLaunch,
    options: mt_pty::PtyOptions,
    on_output: F,
) -> SpawnOutcome
where
    F: FnMut(&[u8]) + Send + 'static,
{
    let prepared = match launch() {
        Ok(prepared) => prepared,
        Err(err) => {
            return SpawnOutcome {
                session: Err(anyhow::anyhow!(err)),
                resume_cwd: None,
            };
        }
    };
    let session = PtySession::spawn_with_options(prepared.spec, options, on_output);
    if let (Ok(session), Some(password)) = (session.as_ref(), prepared.ssh_password) {
        session.arm_ssh_autofill(password, true);
    }
    SpawnOutcome {
        session,
        resume_cwd: prepared.resume_cwd,
    }
}

struct SessionInner {
    pub(super) base: SessionBase,
    pub(super) takeover: Option<Takeover>,
    pub(super) spawn_task: Option<AbortOnDrop>,
    pub(super) spawn_waiters: Vec<oneshot::Sender<bool>>,
    pub(super) palette: TerminalPalette,
    pub(super) exited: bool,
    pub(super) exit_code: Option<u32>,
    pub(super) dead_since: Option<Instant>,
    pub(super) spawn_error: Option<String>,
    pub(super) scrollback_purge_until: Option<Instant>,
    pub(super) pending_marks: Vec<MarkerSubmit>,
    pub(super) marks_timer: Option<AbortOnDrop>,
    pub(super) pending_osc_title: Option<Option<String>>,
    pub(super) osc_title_timer: Option<AbortOnDrop>,
    pub(super) pending_pty_size: Option<(u16, u16)>,
    pub(super) undocked_size: Option<(u16, u16)>,
    pub(super) pty_resize_timer: Option<AbortOnDrop>,
    pub(super) sync_release_armed: bool,
    pub(super) sync_release_timer: Option<AbortOnDrop>,
    pub(super) wake_task: Option<AbortOnDrop>,
    pub(super) child_pid: Option<u32>,
    pub(super) quick_ssh_poll: Option<AbortOnDrop>,
    pub(super) next_link_id: u64,
    pub(super) base_ready_at: Option<Instant>,
    pub(super) last_output_at: Option<Instant>,
    pub(super) osc_title: Option<String>,
    pub(super) shutdown_done: bool,
}

/// 进程内无 GPUI 的终端会话对象。
///
/// 由 `Arc<TerminalSession>` 共享：核心服务持有它的权威引用以维持生命周期，
/// GUI 视图仅持有引用并订阅重绘信号，关窗释放视图不会终止底层 PTY / SSH 会话。
pub struct TerminalSession {
    pty_id: u32,
    remote: bool,
    emulator: Arc<TerminalEmulator>,
    base_gate: Arc<OutputGate>,
    ai: AiBridge,
    quick_ssh: Arc<Mutex<QuickSshTracker>>,
    quick_ssh_watching: Arc<AtomicBool>,
    osc52_policy: AtomicU8,
    signal_tx: mpsc::UnboundedSender<SessionSignal>,
    events_tx: mpsc::UnboundedSender<SessionEvent>,
    redraw_subs: Mutex<Vec<mpsc::UnboundedSender<RedrawKind>>>,
    inner: Mutex<SessionInner>,
}

impl TerminalSession {
    /// 启动一个终端会话并返回 `(Arc<TerminalSession>, 事件流接收端)`。
    ///
    /// 立即返回；本地 PTY 的启动预案与 spawn 在后台阻塞线程池执行，内置 SSH 在共享
    /// tokio 运行时当场开始建连。
    pub fn start(config: SessionConfig) -> (Arc<Self>, mpsc::UnboundedReceiver<SessionEvent>) {
        let SessionConfig {
            pty_id,
            start,
            user_env,
            scrollback,
            remote,
            palette,
            osc52_write,
            osc52_read,
            ai,
        } = config;

        let emulator = TerminalEmulator::with_scrollback(
            TermSize::new(
                mt_pty::INITIAL_PTY_COLS as usize,
                mt_pty::INITIAL_PTY_ROWS as usize,
            ),
            scrollback,
        );
        let emulator =
            Arc::new(emulator.with_kitty_graphics(mt_app_core::kitty_graphics::active()));

        let (signal_tx, signal_rx) = mpsc::unbounded::<SessionSignal>();
        let (events_tx, events_rx) = mpsc::unbounded::<SessionEvent>();
        let quick_ssh = Arc::new(Mutex::new(QuickSshTracker::new()));
        let quick_ssh_watching = Arc::new(AtomicBool::new(false));
        let osc52_bits = (if osc52_write { OSC52_WRITE_BIT } else { 0 })
            | (if osc52_read { OSC52_READ_BIT } else { 0 });

        let (base_gate, initial_base, next_link_id, pending_start) = match start {
            SessionStart::Pty(launch) => {
                let gate = Arc::new(OutputGate::new(GateState::Pass));
                (
                    gate,
                    SessionBase::Pty(PtySlot::starting()),
                    0,
                    PendingStart::Pty { launch, user_env },
                )
            }
            SessionStart::RemoteShell { conn, remote_path } => {
                drop(user_env);
                let gate = Arc::new(OutputGate::new(GateState::Hold));
                let (rows, cols) = (mt_pty::INITIAL_PTY_ROWS, mt_pty::INITIAL_PTY_COLS);
                let mut slot = LinkSlot::new(0, &conn, rows, cols, gate.clone());
                let (req_rows, req_cols) = slot.link.request_size().unwrap_or((rows, cols));
                let request = mt_remote::remote_shell_request(&remote_path, req_rows, req_cols);
                emulator.advance(shell_link::connecting_notice(&slot.target).as_bytes());
                (
                    gate,
                    SessionBase::Shell(slot),
                    1,
                    PendingStart::RemoteShell {
                        link_id: 0,
                        conn,
                        request,
                    },
                )
            }
        };

        let session = Arc::new(Self {
            pty_id,
            remote,
            emulator,
            base_gate,
            ai: ai.clone(),
            quick_ssh,
            quick_ssh_watching,
            osc52_policy: AtomicU8::new(osc52_bits),
            signal_tx,
            events_tx,
            redraw_subs: Mutex::new(Vec::new()),
            inner: Mutex::new(SessionInner {
                base: initial_base,
                takeover: None,
                spawn_task: None,
                spawn_waiters: Vec::new(),
                palette,
                exited: false,
                exit_code: None,
                dead_since: None,
                spawn_error: None,
                scrollback_purge_until: None,
                pending_marks: Vec::new(),
                marks_timer: None,
                pending_osc_title: None,
                osc_title_timer: None,
                pending_pty_size: None,
                undocked_size: None,
                pty_resize_timer: None,
                sync_release_armed: false,
                sync_release_timer: None,
                wake_task: None,
                child_pid: None,
                quick_ssh_poll: None,
                next_link_id,
                base_ready_at: None,
                last_output_at: None,
                osc_title: None,
                shutdown_done: false,
            }),
        });

        ai.add_pane(pty_id);

        let rt = runtime_handle();

        // 启动唤醒循环（16ms 合并读信号、处理终端事件应答、推送重绘信号）
        {
            let weak = Arc::downgrade(&session);
            let wake_handle = rt.spawn(run_wake_loop(weak, signal_rx));
            session.inner.lock().wake_task = Some(AbortOnDrop::new(wake_handle));
        }

        // 启动基底（后台 PTY spawn 或内置 SSH 建连）
        let sink = session.output_sink(true);
        match pending_start {
            PendingStart::Pty { launch, user_env } => {
                let exit_tx = session.signal_tx.clone();
                let options = mt_pty::PtyOptions::default()
                    .with_user_env(user_env)
                    .on_exit(move |code| {
                        let _ = exit_tx.unbounded_send(SessionSignal::Exit(code));
                    });
                let on_output = sink.callback(session.base_gate.clone());
                let weak = Arc::downgrade(&session);
                let rt_for_blocking = rt.clone();
                let handle = rt.spawn(async move {
                    let outcome = rt_for_blocking
                        .spawn_blocking(move || spawn_in_background(launch, options, on_output))
                        .await;
                    let outcome = match outcome {
                        Ok(outcome) => outcome,
                        Err(err) => SpawnOutcome {
                            session: Err(anyhow::anyhow!("spawn task panicked: {err}")),
                            resume_cwd: None,
                        },
                    };
                    if let Some(session) = weak.upgrade() {
                        session.finish_spawn(outcome);
                    }
                });
                session.inner.lock().spawn_task = Some(AbortOnDrop::new(handle));
            }
            PendingStart::RemoteShell {
                link_id,
                conn,
                request,
            } => {
                let on_output = sink.callback(session.base_gate.clone());
                let task = spawn_link(Arc::downgrade(&session), link_id, *conn, request, on_output);
                let mut inner = session.inner.lock();
                if let SessionBase::Shell(slot) = &mut inner.base {
                    slot.task = Some(task);
                }
            }
        }

        (session, events_rx)
    }

    pub fn pty_id(&self) -> u32 {
        self.pty_id
    }

    pub fn is_remote(&self) -> bool {
        self.remote
    }

    pub fn emulator(&self) -> Arc<TerminalEmulator> {
        self.emulator.clone()
    }

    /// 订阅渲染重绘信号。GUI 视图附着时调用；视图销毁时自动退订，不影响会话存活。
    pub fn subscribe_redraw(&self) -> mpsc::UnboundedReceiver<RedrawKind> {
        let (tx, rx) = mpsc::unbounded();
        self.redraw_subs.lock().push(tx);
        rx
    }

    pub(super) fn notify_redraw(&self, kind: RedrawKind) {
        let mut subs = self.redraw_subs.lock();
        subs.retain(|tx| tx.unbounded_send(kind).is_ok());
    }

    pub(super) fn emit(&self, event: SessionEvent) {
        let _ = self.events_tx.unbounded_send(event);
    }

    /// 更新 OSC 52 读写策略（配置变更时由宿主同步）。
    pub fn set_osc52_policy(&self, allow_write: bool, allow_read: bool) {
        let bits = (if allow_write { OSC52_WRITE_BIT } else { 0 })
            | (if allow_read { OSC52_READ_BIT } else { 0 });
        self.osc52_policy.store(bits, Ordering::Relaxed);
    }

    /// 更新主题调色板（用于 OSC 4/10/11/12 调色板查询应答）。
    pub fn set_palette(&self, palette: TerminalPalette) {
        self.inner.lock().palette = palette;
    }

    /// 调整回滚缓冲行数。
    pub fn set_scrollback(&self, lines: usize) {
        self.emulator.set_scrollback(lines);
        self.notify_redraw(RedrawKind::Immediate);
    }

    /// 退出 / 启动失败的当前快照。
    pub fn dead_state(&self) -> DeadState {
        let inner = self.inner.lock();
        DeadState {
            exited: inner.exited,
            exit_code: inner.exit_code,
            spawn_error: inner.spawn_error.clone(),
            dead_since: inner.dead_since,
        }
    }

    pub fn in_alt_screen(&self) -> bool {
        self.emulator.mode().contains(TermMode::ALT_SCREEN)
    }

    pub fn in_ssh_takeover(&self) -> bool {
        self.inner.lock().takeover.is_some()
    }

    /// 右键「SSH 连接」（内置客户端）正连着的那条会话的代号；没有、还没连上为 `None`。
    /// 每次连接都是新的一个，界面据此认出「换了一条连接」。
    pub fn takeover_link(&self) -> Option<u64> {
        let inner = self.inner.lock();
        (inner.takeover_state() == Some(TakeoverState::Running))
            .then(|| inner.takeover.as_ref().map(|takeover| takeover.slot.id))
            .flatten()
    }

    /// 那条会话上的文件服务：走终端已经登录好的同一条连接，不再登录一次。
    pub fn takeover_files(&self) -> Option<mt_remote::TerminalFiles> {
        let inner = self.inner.lock();
        let takeover = inner.takeover.as_ref()?;
        let shell = takeover.slot.link.session()?;
        Some(mt_remote::TerminalFiles::on_shell(
            takeover.conn.clone(),
            &shell.0,
        ))
    }

    /// 系统 OpenSSH 那条路（右键连接敲进本地 shell 的 `ssh`）此刻连着的连接名。
    pub fn quick_ssh_connected(&self) -> Option<String> {
        self.quick_ssh.lock().connected_name().map(str::to_string)
    }

    /// 终端旁边摆着只属于 SSH 会话的面板时，告诉会话「面板收起后」终端有多大；没有面板给
    /// `None`。返回值变了没有。
    ///
    /// 面板随会话出现、随会话消失，而本地 shell 只在会话之外才看得见 —— 它的屏幕不该跟着
    /// 窄一次又宽一次（ConPTY 与 grid 各按各的规则重排，来回一趟本地提示符就画到错的行上）。
    /// 所以会话期间本地 PTY 一直按这个尺寸，收场时先把 grid 调回来再还原本地屏幕。
    pub fn set_undocked_size(&self, size: Option<(u16, u16)>) -> bool {
        let mut inner = self.inner.lock();
        let changed = inner.undocked_size != size;
        inner.undocked_size = size;
        changed
    }

    pub fn base_connecting(&self) -> bool {
        matches!(
            &self.inner.lock().base,
            SessionBase::Shell(slot) if slot.link.phase() == LinkPhase::Connecting
        )
    }

    /// PTY / 内置 SSH 起没起来，定局后答复（`true` = 起来了）。
    pub fn spawn_settled(&self) -> oneshot::Receiver<bool> {
        let (tx, rx) = oneshot::channel();
        let mut inner = self.inner.lock();
        if inner.base_starting() {
            inner.spawn_waiters.push(tx);
        } else {
            let alive = match &inner.base {
                SessionBase::Pty(slot) => slot.phase() == PtyPhase::Running,
                SessionBase::Shell(slot) => slot.link.phase() == LinkPhase::Running,
            };
            let _ = tx.send(alive);
        }
        rx
    }

    /// 终端还在启动阶段时直接记录尺寸（供 GUI 拖拽门控前判断是否需要排去抖定时器）。
    /// 返回 `true` 表示基底与接管层均未就绪、已记录完，无需再排去抖定时器。
    pub fn record_starting_resize(&self, rows: u16, cols: u16) -> bool {
        let mut inner = self.inner.lock();
        let base_running = inner.base_ready();
        if !base_running {
            inner.resize_base(self.pty_id, rows, cols);
        }
        let overlay_running = match inner.takeover.as_mut() {
            Some(takeover) if takeover.slot.link.phase() == LinkPhase::Running => true,
            Some(takeover) => {
                let _ = takeover.slot.link.resize(rows, cols);
                false
            }
            None => false,
        };
        if !base_running && !overlay_running {
            inner.pending_pty_size = None;
            inner.pty_resize_timer = None;
            true
        } else {
            false
        }
    }

    /// 立即把尺寸下发给底层 PTY 与接管会话（并通知 AI 感知开重绘冷却）。
    pub fn apply_pty_resize(&self, rows: u16, cols: u16) {
        let resized = {
            let mut inner = self.inner.lock();
            let (base_rows, base_cols) = inner.base_size(rows, cols);
            let mut resized = !inner.exited && inner.resize_base(self.pty_id, base_rows, base_cols);
            if let Some(takeover) = inner.takeover.as_mut() {
                match takeover.slot.link.resize(rows, cols) {
                    Ok(true) => resized = true,
                    Ok(false) => {}
                    Err(err) => tracing::warn!("[pane {}] SSH resize 失败: {err}", self.pty_id),
                }
            }
            resized
        };
        if resized {
            self.ai.perception().note_resize(self.pty_id);
        }
    }

    /// 无头 120ms 尾沿去抖 resize（不感知 GUI 拖拽时直接用）。
    pub fn schedule_pty_resize(self: &Arc<Self>, rows: u16, cols: u16) {
        if self.record_starting_resize(rows, cols) {
            return;
        }
        let weak = Arc::downgrade(self);
        let handle = runtime_handle().spawn(async move {
            tokio::time::sleep(PTY_RESIZE_SETTLE).await;
            if let Some(session) = weak.upgrade() {
                let size = session.inner.lock().pending_pty_size.take();
                if let Some((rows, cols)) = size {
                    session.apply_pty_resize(rows, cols);
                }
            }
        });
        let mut inner = self.inner.lock();
        inner.pending_pty_size = Some((rows, cols));
        inner.pty_resize_timer = Some(AbortOnDrop::new(handle));
    }

    /// 往终端写字节（键盘 / 粘贴 / 移动端指令 / 启动器命令的唯一写入入口）。
    pub fn write(self: &Arc<Self>, bytes: &[u8]) {
        let route = {
            let inner = self.inner.lock();
            ssh_takeover::route(inner.takeover_state()).input
        };
        match route {
            Sink::Overlay => self.write_overlay(bytes),
            Sink::Base | Sink::Discard => self.write_base(bytes),
        }
    }

    /// 把 `text` 当作一条完整消息提交给正在跑的 AI CLI：正文先写，回车隔一拍单独写。
    /// 步骤与原因见 [`mt_ai::submit`]；普通 shell 不走这里，`命令\r` 一次 [`Self::write`] 即可。
    pub fn submit_prompt(self: &Arc<Self>, text: &str) {
        let bracketed = self.emulator.mode().contains(TermMode::BRACKETED_PASTE);
        self.write(submit::prompt_body(text, bracketed).as_bytes());
        let weak = Arc::downgrade(self);
        runtime_handle().spawn(async move {
            tokio::time::sleep(submit::SUBMIT_DELAY).await;
            let Some(session) = weak.upgrade() else {
                return;
            };
            if let Some(key) = session.submit_prelude() {
                session.write(key.as_bytes());
            }
            session.write(b"\r");
        });
    }

    /// 提交回车之前要先补的按键，见 [`submit::paste_burst_breaker`]。
    /// agent 以 hook 上报的为准，没有再看输入检测。
    fn submit_prelude(&self) -> Option<&'static str> {
        let ai = self.ai.perception();
        let agent = ai
            .hooks()
            .session_of(self.pty_id)
            .and_then(|s| s.agent)
            .or_else(|| ai.tracker().ai_session_agent(self.pty_id));
        submit::paste_burst_breaker(
            agent.as_deref().and_then(AgentKind::parse),
            self.emulator.win32_input_mode(),
            self.emulator.mode().contains(TermMode::APP_CURSOR),
        )
    }

    fn write_base(self: &Arc<Self>, bytes: &[u8]) {
        let shell_feed = {
            let mut inner = self.inner.lock();
            if let SessionBase::Shell(slot) = &mut inner.base {
                Some(slot.link.feed(bytes))
            } else {
                None
            }
        };
        if let Some(feed) = shell_feed {
            self.apply_feed(LinkRole::Base, bytes, feed);
            return;
        }
        self.observe_user_write(bytes);
        let mut inner = self.inner.lock();
        if let SessionBase::Pty(slot) = &mut inner.base
            && let Err(err) = slot.write(bytes)
        {
            tracing::error!("[pane {}] 写 PTY 失败: {err:#}", self.pty_id);
        }
    }

    /// 终端右键「SSH 连接」（系统 OpenSSH 回退）：写入 `ssh …\r` 并紧随注册密码自动填充。
    pub fn write_ssh_command(self: &Arc<Self>, line: &[u8], password: Option<String>) {
        let Some(password) = password else {
            self.write(line);
            return;
        };
        let can_autofill = {
            let inner = self.inner.lock();
            matches!(inner.base, SessionBase::Pty(_)) && inner.takeover.is_none()
        };
        if !can_autofill {
            drop(password);
            self.write(line);
            return;
        }
        self.observe_user_write(line);
        let mut inner = self.inner.lock();
        if let SessionBase::Pty(slot) = &mut inner.base
            && let Err(err) = slot.write_then_arm_ssh_autofill(line, password)
        {
            tracing::error!("[pane {}] 写 PTY 失败: {err:#}", self.pty_id);
        }
    }

    /// 右键「清除缓冲」。
    pub fn clear_buffer(self: &Arc<Self>, ai_alive: bool, shell_supports_ctrl_l: bool) {
        let (dead, remote, receiver_ready) = {
            let inner = self.inner.lock();
            let (remote, receiver_ready) = match inner.takeover_state() {
                None => (
                    self.remote,
                    !matches!(&inner.base, SessionBase::Shell(slot) if slot.link.phase() == LinkPhase::Connecting),
                ),
                Some(TakeoverState::Waiting) => (self.remote, false),
                Some(TakeoverState::Connecting) => (true, false),
                Some(TakeoverState::Running) => (true, true),
            };
            (inner.dead_since.is_some(), remote, receiver_ready)
        };
        let plan = clear_buffer_plan(
            dead,
            ai_alive || !receiver_ready,
            self.in_alt_screen(),
            remote,
            shell_supports_ctrl_l,
        );
        match plan {
            ClearBufferPlan::LocalAll => self.emulator.clear_all(),
            ClearBufferPlan::ScrollbackOnly => self.emulator.clear_scrollback(),
            ClearBufferPlan::ShellRedraw => {
                self.emulator.clear_scrollback();
                self.inner.lock().scrollback_purge_until =
                    Some(Instant::now() + CLEAR_REDRAW_WINDOW);
                self.write(b"\x0c");
            }
        }
        self.notify_redraw(RedrawKind::Immediate);
    }

    /// 启动右键「SSH 连接」（系统 OpenSSH 回退）的已连接状态追踪与后台子进程树轻轮询。
    pub fn arm_quick_ssh(self: &Arc<Self>, conn_name: String, command: &str) {
        let pty_running = self.inner.lock().base_ready();
        let outcome = self
            .quick_ssh
            .lock()
            .arm(conn_name, command, pty_running, Instant::now());
        self.quick_ssh_watching.store(true, Ordering::Relaxed);
        if let QuickSshOutcome::Changed(next) = outcome {
            self.emit_quick_ssh(next);
        }
        let weak = Arc::downgrade(self);
        let rt = runtime_handle();
        let rt_blocking = rt.clone();
        let handle = rt.spawn(async move {
            loop {
                let Some(session) = weak.upgrade() else {
                    return;
                };
                let interval = session.quick_ssh.lock().poll_interval();
                let Some(interval) = interval else {
                    return;
                };
                tokio::time::sleep(interval).await;

                let Some(session) = weak.upgrade() else {
                    return;
                };
                let active = session.quick_ssh.lock().is_active();
                if !active {
                    return;
                }
                let (child_pid, starting) = {
                    let inner = session.inner.lock();
                    (inner.child_pid, inner.base_starting())
                };
                if starting && child_pid.is_none() {
                    continue;
                }
                let probe = match child_pid {
                    Some(pid) => rt_blocking
                        .spawn_blocking(move || crate::ssh_process::probe_ssh_descendant(pid))
                        .await
                        .unwrap_or(SshProcessProbe::Unavailable),
                    None => SshProcessProbe::Unavailable,
                };
                let (outcome, active) = {
                    let mut guard = session.quick_ssh.lock();
                    let outcome = guard.on_process_probe(probe, Instant::now());
                    let active = guard.is_active();
                    (outcome, active)
                };
                session.quick_ssh_watching.store(active, Ordering::Relaxed);
                if let QuickSshOutcome::Changed(next) = outcome {
                    session.emit_quick_ssh(next);
                }
                if !active {
                    return;
                }
            }
        });
        self.inner.lock().quick_ssh_poll = Some(AbortOnDrop::new(handle));
    }

    pub(super) fn disarm_quick_ssh(&self) {
        self.quick_ssh_watching.store(false, Ordering::Relaxed);
        self.inner.lock().quick_ssh_poll = None;
        let outcome = self.quick_ssh.lock().reset();
        if let QuickSshOutcome::Changed(next) = outcome {
            self.emit_quick_ssh(next);
        }
    }

    pub(super) fn emit_quick_ssh(&self, next: Option<String>) {
        if self.inner.lock().takeover.is_none() {
            self.emit(SessionEvent::SshConnected(next));
        }
    }

    /// 供 AI 任务标记模块查询主屏行状态。
    pub fn can_probe_lines(&self) -> bool {
        !self.emulator.mode().contains(TermMode::ALT_SCREEN)
    }

    pub fn line_text(&self, row: i32) -> Option<String> {
        self.emulator.line_text(row)
    }

    pub fn scan_bounds(&self) -> (i32, i32) {
        self.emulator.with_term(|term| {
            let viewport = term.screen_lines() as i32;
            ((term.history_size() as i32 + viewport) - 1, viewport)
        })
    }

    pub fn line_fingerprint(&self, anchor: i32) -> Option<u64> {
        self.emulator
            .line_text(anchor)
            .map(|text| markers::fingerprint_line(&text))
    }

    pub fn scrollback_state(&self) -> (i32, i32) {
        if self.emulator.mode().contains(TermMode::ALT_SCREEN) {
            return (0, 0);
        }
        let history = self.emulator.with_term(|term| term.history_size() as i32);
        (history, self.emulator.scrollback() as i32)
    }

    /// 不经 AI 输入旁路的写入（终端应答 / OSC 52 读回复 / 内部序列）。
    pub fn write_raw(&self, bytes: &[u8]) {
        let mut inner = self.inner.lock();
        let route = ssh_takeover::route(inner.takeover_state()).reply;
        let result = match route {
            Sink::Base => match &mut inner.base {
                SessionBase::Pty(slot) => slot.write_reply(bytes).map_err(|err| format!("{err:#}")),
                SessionBase::Shell(slot) => slot.link.write(bytes),
            },
            Sink::Overlay => match inner.takeover.as_ref() {
                Some(takeover) => takeover.slot.link.write(bytes),
                None => Ok(()),
            },
            Sink::Discard => Ok(()),
        };
        if let Err(err) = result {
            tracing::error!("[pane {}] 写 PTY 失败: {err}", self.pty_id);
        }
    }

    /// 显式关闭并回收会话（杀子进程、断 SSH、取消全部定时器和后台任务、清 AI 与抄送痕迹）。
    ///
    /// 幂等：多次调用安全。
    pub fn shutdown(&self) {
        let pty_to_kill = {
            let mut inner = self.inner.lock();
            if inner.shutdown_done {
                return;
            }
            inner.shutdown_done = true;
            if let Some(mut takeover) = inner.takeover.take() {
                takeover.slot.close();
            }
            let pty = match &mut inner.base {
                SessionBase::Pty(slot) => slot.close(),
                SessionBase::Shell(slot) => {
                    slot.close();
                    None
                }
            };
            inner.settle_spawn_waiters(false);
            inner.spawn_task = None;
            inner.wake_task = None;
            inner.marks_timer = None;
            inner.osc_title_timer = None;
            inner.pty_resize_timer = None;
            inner.sync_release_timer = None;
            inner.quick_ssh_poll = None;
            inner.pending_marks.clear();
            inner.pending_osc_title = None;
            inner.pending_pty_size = None;
            inner.sync_release_armed = false;
            pty
        };
        if let Some(mut pty) = pty_to_kill
            && let Err(err) = pty.kill()
        {
            tracing::warn!("[pane {}] kill 失败: {err:#}", self.pty_id);
        }
        self.quick_ssh_watching.store(false, Ordering::Relaxed);
        self.quick_ssh.lock().reset();
        self.ai.remove_pane(self.pty_id);
        crate::ssh_activity::forget_pty(self.pty_id);
    }

    // ─── 内部驱动逻辑 ──────────────────────────────────────────

    fn finish_spawn(self: &Arc<Self>, outcome: SpawnOutcome) {
        let SpawnOutcome {
            session,
            resume_cwd,
        } = outcome;

        let mut wsl_override = None;
        let mut spawn_failed = None;
        let mut deferred_exit = None;

        {
            let mut inner = self.inner.lock();
            // 任务即将结束，先释放句柄避免无谓 abort
            if let Some(task) = inner.spawn_task.as_mut() {
                task.release();
            }
            inner.spawn_task = None;
            let SessionBase::Pty(slot) = &mut inner.base else {
                return;
            };
            match session {
                Ok(pty) => {
                    let wsl = pty.wsl_override().cloned();
                    let child_pid = pty.process_id();
                    let filled = match slot.backfill(pty) {
                        Ok(filled) => filled,
                        Err(pty) => {
                            drop(inner);
                            drop(pty);
                            return;
                        }
                    };
                    inner.child_pid = child_pid;
                    inner.base_ready_at = Some(Instant::now());
                    if self.quick_ssh_watching.load(Ordering::Relaxed) {
                        self.quick_ssh.lock().on_pty_ready(Instant::now());
                    }
                    match filled.resized {
                        Some(Ok(true)) => self.ai.perception().note_resize(self.pty_id),
                        Some(Err(err)) => {
                            tracing::warn!("[pane {}] resize 失败: {err:#}", self.pty_id)
                        }
                        Some(Ok(false)) | None => {}
                    }
                    for err in &filled.write_errors {
                        tracing::error!("[pane {}] 写 PTY 失败: {err:#}", self.pty_id);
                    }
                    wsl_override = wsl;
                    inner.settle_spawn_waiters(true);
                    deferred_exit = filled.exit;
                }
                Err(err) => {
                    let msg = format!("{err:#}");
                    tracing::error!("[pane {}] PTY 启动失败: {msg}", self.pty_id);
                    if !slot.fail() {
                        return;
                    }
                    inner.spawn_error = Some(msg.clone());
                    inner.dead_since = Some(Instant::now());
                    inner.settle_spawn_waiters(false);
                    if let Some(mut takeover) = inner.takeover.take() {
                        takeover.slot.close();
                    }
                    spawn_failed = Some(msg);
                }
            }
        }

        if let Some(wsl) = wsl_override {
            self.emit(SessionEvent::WslOverride {
                distro: wsl.distro,
                unix_path: wsl.unix_path,
            });
        }
        if let Some(msg) = spawn_failed {
            self.disarm_quick_ssh();
            self.emit(SessionEvent::SpawnFailed(msg));
        }
        if let Some(found) = resume_cwd {
            self.emit(SessionEvent::ResumeCwd(found));
        }
        if let Some(code) = deferred_exit {
            self.report_base_exit(DeferredExit::Pty(code));
        }
        self.notify_redraw(RedrawKind::Immediate);
    }

    pub(super) fn emit_exit(&self, code: Option<u32>) {
        {
            let mut inner = self.inner.lock();
            inner.exited = true;
            inner.exit_code = code;
            inner.dead_since = Some(Instant::now());
        }
        self.disarm_quick_ssh();
        self.emit(SessionEvent::Exited(code));
        self.notify_redraw(RedrawKind::Immediate);
    }

    pub(super) fn observe_user_write(self: &Arc<Self>, bytes: &[u8]) {
        if self.inner.lock().takeover.is_none() && self.quick_ssh_watching.load(Ordering::Relaxed) {
            self.quick_ssh.lock().on_user_input(bytes, Instant::now());
        }
        let snapshot = if self.ai.perception().wants_line_snapshot(bytes) {
            self.current_line()
        } else {
            None
        };
        self.ai.perception().observe_input_with_line_snapshot(
            self.pty_id,
            bytes,
            snapshot.as_deref(),
        );
        self.emit(SessionEvent::UserInput);
        if let Some(submits) = self.take_submits() {
            self.arm_marks(submits);
        }
    }

    fn take_submits(&self) -> Option<Vec<MarkerSubmit>> {
        if self.emulator.mode().contains(TermMode::ALT_SCREEN) {
            return None;
        }
        let submits: Vec<MarkerSubmit> = self
            .ai
            .perception()
            .drain_submits(self.pty_id)
            .into_iter()
            .map(|s| MarkerSubmit {
                line: s.line,
                ts: s.ts,
                confirmed: !s.from_snapshot,
            })
            .collect();
        (!submits.is_empty()).then_some(submits)
    }

    fn arm_marks(self: &Arc<Self>, submits: Vec<MarkerSubmit>) {
        self.settle_marks();
        let weak = Arc::downgrade(self);
        let handle = runtime_handle().spawn(async move {
            tokio::time::sleep(MARK_SETTLE_DELAY).await;
            if let Some(session) = weak.upgrade() {
                session.settle_marks();
            }
        });
        let mut inner = self.inner.lock();
        inner.pending_marks = submits;
        self.emulator.arm_cursor_floor();
        inner.marks_timer = Some(AbortOnDrop::new(handle));
    }

    fn settle_marks(&self) {
        let submits = {
            let mut inner = self.inner.lock();
            if let Some(timer) = inner.marks_timer.as_mut() {
                timer.release();
            }
            inner.marks_timer = None;
            std::mem::take(&mut inner.pending_marks)
        };
        let floor = self.emulator.take_cursor_floor();
        if submits.is_empty() {
            return;
        }
        if self.emulator.mode().contains(TermMode::ALT_SCREEN) {
            return;
        }
        let Some(floor) = floor else {
            return;
        };
        let history = self.emulator.with_term(|term| term.history_size() as i32);
        let text = self.emulator.line_text(floor);
        let anchor = {
            let heads: Vec<&str> = submits
                .iter()
                .filter(|s| s.confirmed)
                .map(|s| s.line.as_str())
                .collect();
            if heads.is_empty() {
                markers::MarkerAnchor::Pending { from: floor }
            } else {
                markers::settle_anchor(floor, text.as_deref(), &heads)
            }
        };
        self.emit(SessionEvent::AiMarks(MarkerBatch {
            submits,
            anchor,
            history,
            max_scrollback: self.emulator.scrollback() as i32,
        }));
    }

    fn current_line(&self) -> Option<String> {
        self.emulator.cursor_line_text()
    }

    fn note_osc_title(self: &Arc<Self>, title: Option<String>) {
        if title.is_some()
            && self.inner.lock().takeover.is_none()
            && self.quick_ssh_watching.load(Ordering::Relaxed)
        {
            self.quick_ssh.lock().on_osc_title(Instant::now());
        }
        let should_arm = {
            let mut inner = self.inner.lock();
            inner.osc_title.clone_from(&title);
            let armed = inner.pending_osc_title.is_some();
            inner.pending_osc_title = Some(title);
            !armed
        };
        if !should_arm {
            return;
        }
        let weak = Arc::downgrade(self);
        let handle = runtime_handle().spawn(async move {
            tokio::time::sleep(OSC_TITLE_PERIOD).await;
            let Some(session) = weak.upgrade() else {
                return;
            };
            let title = {
                let mut inner = session.inner.lock();
                if let Some(timer) = inner.osc_title_timer.as_mut() {
                    timer.release();
                }
                inner.osc_title_timer = None;
                inner.pending_osc_title.take()
            };
            if let Some(title) = title {
                session.emit(SessionEvent::Title(title));
            }
        });
        self.inner.lock().osc_title_timer = Some(AbortOnDrop::new(handle));
    }

    pub(super) fn drain_term_events(self: &Arc<Self>) {
        let osc52 = self.osc52_policy.load(Ordering::Relaxed);
        let allow_write = (osc52 & OSC52_WRITE_BIT) != 0;
        let allow_read = (osc52 & OSC52_READ_BIT) != 0;
        for event in self.emulator.events().drain() {
            match event {
                TermEvent::PtyWrite(text) => self.write_raw(text.as_bytes()),
                TermEvent::ClipboardStore(_, text) => {
                    if allow_write && mt_terminal::osc52::allow_clipboard_store(&text) {
                        self.emit(SessionEvent::ClipboardStore(text));
                    }
                }
                TermEvent::ClipboardLoad(_, format) => {
                    if allow_read {
                        self.emit(SessionEvent::ClipboardLoad {
                            format: Box::new(move |text| format(text)),
                        });
                    }
                }
                TermEvent::ColorRequest(index, format) => {
                    let palette = self.inner.lock().palette;
                    let rgb = mt_terminal::emulator_color_rgb(&self.emulator, &palette, index);
                    self.write_raw(format(rgb).as_bytes());
                }
                TermEvent::TextAreaSizeRequest(format) => {
                    let size = self.emulator.term_size();
                    let (cell_width, cell_height) = self
                        .emulator
                        .kitty()
                        .map_or((1, 1), |kitty| kitty.reported_cell_pixels());
                    let payload = format(mt_terminal::alacritty_terminal::event::WindowSize {
                        num_lines: size.screen_lines as u16,
                        num_cols: size.columns as u16,
                        cell_width,
                        cell_height,
                    });
                    self.write_raw(payload.as_bytes());
                }
                TermEvent::Title(title) => self.note_osc_title(Some(title)),
                TermEvent::ResetTitle => self.note_osc_title(None),
                _ => {}
            }
        }
    }

    fn arm_sync_release(self: &Arc<Self>) {
        let Some(mut deadline) = self.emulator.sync_deadline() else {
            return;
        };
        {
            let mut inner = self.inner.lock();
            if inner.sync_release_armed {
                return;
            }
            inner.sync_release_armed = true;
        }
        let weak = Arc::downgrade(self);
        let handle = runtime_handle().spawn(async move {
            loop {
                tokio::time::sleep(deadline.saturating_duration_since(Instant::now())).await;
                let Some(session) = weak.upgrade() else {
                    return;
                };
                let outcome = session.emulator.release_expired_sync();
                if !matches!(outcome, SyncRelease::Pending(_)) {
                    let mut inner = session.inner.lock();
                    inner.sync_release_armed = false;
                    if let Some(timer) = inner.sync_release_timer.as_mut() {
                        timer.release();
                    }
                    inner.sync_release_timer = None;
                }
                match outcome {
                    SyncRelease::Pending(next) => deadline = next,
                    SyncRelease::Released => {
                        session.drain_term_events();
                        session.notify_redraw(RedrawKind::SyncReleased);
                        return;
                    }
                    SyncRelease::Idle => return,
                }
            }
        });
        self.inner.lock().sync_release_timer = Some(AbortOnDrop::new(handle));
    }

    fn purge_cleared_scrollback(&self) {
        let active = {
            let mut inner = self.inner.lock();
            match inner.scrollback_purge_until {
                Some(until) if Instant::now() <= until => true,
                Some(_) => {
                    inner.scrollback_purge_until = None;
                    false
                }
                None => false,
            }
        };
        if active {
            self.emulator.clear_scrollback();
        }
    }
}

impl SessionInner {
    pub(super) fn base_ready(&self) -> bool {
        match &self.base {
            SessionBase::Pty(slot) => slot.phase() == PtyPhase::Running,
            SessionBase::Shell(slot) => slot.link.phase() == LinkPhase::Running,
        }
    }

    pub(super) fn base_starting(&self) -> bool {
        match &self.base {
            SessionBase::Pty(slot) => slot.phase() == PtyPhase::Starting,
            SessionBase::Shell(slot) => slot.link.phase() == LinkPhase::Connecting,
        }
    }

    pub(super) fn base_state(&self) -> BaseState {
        match &self.base {
            SessionBase::Pty(slot) => match slot.phase() {
                PtyPhase::Starting => BaseState::Starting,
                PtyPhase::Running if !self.exited => BaseState::Running,
                _ => BaseState::Dead,
            },
            SessionBase::Shell(slot) => match slot.link.phase() {
                LinkPhase::Connecting => BaseState::Connecting,
                LinkPhase::Running if !self.exited => BaseState::Running,
                _ => BaseState::Dead,
            },
        }
    }

    /// 终端现在是 `rows` × `cols` 时，基底该是多大：接管期间旁边摆着面板的话，按面板收起后的
    /// 尺寸（见 [`TerminalSession::set_undocked_size`]），其余时候就是终端的尺寸。
    pub(super) fn base_size(&self, rows: u16, cols: u16) -> (u16, u16) {
        match (&self.takeover, self.undocked_size) {
            (Some(_), Some(undocked)) => undocked,
            _ => (rows, cols),
        }
    }

    pub(super) fn resize_base(&mut self, pty_id: u32, rows: u16, cols: u16) -> bool {
        let result = match &mut self.base {
            SessionBase::Pty(slot) => slot.resize(rows, cols).map_err(|err| format!("{err:#}")),
            SessionBase::Shell(slot) => slot.link.resize(rows, cols),
        };
        match result {
            Ok(resized) => resized,
            Err(err) => {
                tracing::warn!("[pane {pty_id}] resize 失败: {err}");
                false
            }
        }
    }

    pub(super) fn settle_spawn_waiters(&mut self, alive: bool) {
        for tx in self.spawn_waiters.drain(..) {
            let _ = tx.send(alive);
        }
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}

enum PendingStart {
    Pty {
        launch: SessionLaunch,
        user_env: Vec<(String, String)>,
    },
    RemoteShell {
        link_id: u64,
        conn: Box<SshConnection>,
        request: mt_remote::ShellRequest,
    },
}

async fn run_wake_loop(
    weak: Weak<TerminalSession>,
    mut rx: mpsc::UnboundedReceiver<SessionSignal>,
) {
    while let Some(signal) = rx.next().await {
        let mut exit: Option<Option<u32>> = None;
        let mut output = false;
        let mut ssh_connected: Option<Option<String>> = None;
        match signal {
            SessionSignal::Output => output = true,
            SessionSignal::Exit(code) => exit = Some(code),
            SessionSignal::SshConnected(next) => ssh_connected = Some(next),
        }
        while let Ok(extra) = rx.try_recv() {
            match extra {
                SessionSignal::Output => output = true,
                SessionSignal::Exit(code) => exit = Some(code),
                SessionSignal::SshConnected(next) => ssh_connected = Some(next),
            }
        }
        let Some(session) = weak.upgrade() else {
            return;
        };
        session.drain_term_events();
        session.arm_sync_release();
        if output {
            session.inner.lock().last_output_at = Some(Instant::now());
            session.purge_cleared_scrollback();
        }
        if let Some(next) = ssh_connected {
            session.emit_quick_ssh(next);
        }
        let exit_code = {
            let mut inner = session.inner.lock();
            match (&mut inner.base, exit) {
                (SessionBase::Pty(slot), Some(code)) => slot.note_exit(code),
                _ => None,
            }
        };
        let exited =
            exit_code.is_some_and(|code| session.report_base_exit(DeferredExit::Pty(code)));
        if !exited && output {
            session.notify_redraw(RedrawKind::Output);
        }
        tokio::time::sleep(DRAIN_PERIOD).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 清除缓冲计划按死亡_ai_全屏_shell_分三档() {
        assert_eq!(
            clear_buffer_plan(true, false, false, false, true),
            ClearBufferPlan::LocalAll
        );
        assert_eq!(
            clear_buffer_plan(false, true, false, false, true),
            ClearBufferPlan::ScrollbackOnly
        );
        assert_eq!(
            clear_buffer_plan(false, false, true, false, true),
            ClearBufferPlan::ScrollbackOnly
        );
        assert_eq!(
            clear_buffer_plan(false, false, false, false, false),
            ClearBufferPlan::ScrollbackOnly
        );
        assert_eq!(
            clear_buffer_plan(false, false, false, false, true),
            ClearBufferPlan::ShellRedraw
        );
        assert_eq!(
            clear_buffer_plan(false, false, false, true, false),
            ClearBufferPlan::ShellRedraw
        );
    }

    /// 提交一条消息 = 正文一次、回车隔一拍另一次;经 ConPTY 的 Codex 中间多一个 End。
    /// 多行正文只提交一次,AI 旁路看到的是整条原文。
    #[test]
    fn 提交给_ai_的消息正文与回车分开写() {
        for (agent, win32_input, writes_after_body) in
            [("claude", true, 1), ("codex", true, 2), ("codex", false, 1)]
        {
            let (ai, _ai_rx) = AiBridge::new(false);
            let (session, mut events) = TerminalSession::start(SessionConfig {
                pty_id: 9002,
                // 不起进程:写入照常过 AI 旁路并发 `UserInput`,数它就知道写了几次
                start: SessionStart::Pty(Box::new(|| Err("测试不起进程".into()))),
                user_env: Vec::new(),
                scrollback: 1000,
                remote: false,
                palette: TerminalPalette::default(),
                osc52_write: false,
                osc52_read: false,
                ai: ai.clone(),
            });
            ai.perception().tracker().mark_ai_session(9002, agent);
            session.emulator().advance(b"\x1b[?2004h");
            if win32_input {
                session.emulator().advance(b"\x1b[?9001h");
            }
            // 非 Windows 不跟踪 win32-input-mode,Codex 也就不补 End
            let expected = if session.emulator().win32_input_mode() {
                writes_after_body
            } else {
                1
            };

            let count = |events: &mut mpsc::UnboundedReceiver<SessionEvent>| {
                let (mut inputs, mut lines) = (0, Vec::new());
                while let Ok(event) = events.try_recv() {
                    match event {
                        SessionEvent::UserInput => inputs += 1,
                        SessionEvent::AiMarks(batch) => {
                            lines.extend(batch.submits.into_iter().map(|s| s.line));
                        }
                        _ => {}
                    }
                }
                (inputs, lines)
            };
            session.submit_prompt("第一行\n第二行");
            assert_eq!(count(&mut events), (1, vec![]), "{agent}: 正文不带回车");
            std::thread::sleep(submit::SUBMIT_DELAY + Duration::from_millis(400));
            let (inputs, lines) = count(&mut events);
            assert_eq!(inputs, expected, "{agent} win32={win32_input}");
            assert_eq!(lines.len(), 1, "{agent}: 只提交一次");
            assert!(
                lines[0].contains("第一行") && lines[0].contains("第二行"),
                "{lines:?}"
            );
            session.shutdown();
        }
    }

    #[test]
    fn 无头终端会话可独立起真实pty并收发输出与退出() {
        let (ai, _ai_rx) = AiBridge::new(false);
        #[cfg(windows)]
        let spec = PtySpawn {
            program: "cmd.exe".into(),
            args: vec!["/C".into(), "echo HEADLESS_OK".into()],
            cwd: None,
            env: Vec::new(),
            rows: 24,
            cols: 80,
        };
        #[cfg(not(windows))]
        let spec = PtySpawn {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "echo HEADLESS_OK".into()],
            cwd: None,
            env: Vec::new(),
            rows: 24,
            cols: 80,
        };
        let (session, mut events) = TerminalSession::start(SessionConfig {
            pty_id: 9001,
            start: SessionStart::Pty(Box::new(move || {
                Ok(PreparedLaunch {
                    spec,
                    ssh_password: None,
                    resume_cwd: None,
                })
            })),
            user_env: Vec::new(),
            scrollback: 1000,
            remote: false,
            palette: TerminalPalette::default(),
            osc52_write: true,
            osc52_read: false,
            ai,
        });

        let rt = runtime_handle();
        let exited = rt.block_on(async {
            let spawned = tokio::time::timeout(Duration::from_secs(10), session.spawn_settled())
                .await
                .expect("spawn_settled timeout")
                .expect("spawn_settled channel");
            assert!(spawned, "真实 PTY 应当成功启动");

            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let remain = deadline.saturating_duration_since(Instant::now());
                assert!(!remain.is_zero(), "等待 PTY 退出超时");
                if let Ok(Some(SessionEvent::Exited(code))) =
                    tokio::time::timeout(remain, events.next()).await
                {
                    break code;
                }
            }
        });
        assert_eq!(exited, Some(0));
        let text = session.emulator().buffer_text();
        assert!(
            text.contains("HEADLESS_OK"),
            "终端缓冲应包含子进程输出, 实际: {text:?}"
        );
        assert!(session.dead_state().exited);
        session.shutdown();
    }

    #[test]
    fn 启动预案失败时发送spawn_failed并唤醒等待者() {
        let (ai, _ai_rx) = AiBridge::new(false);
        let (session, mut events) = TerminalSession::start(SessionConfig {
            pty_id: 9002,
            start: SessionStart::Pty(Box::new(|| Err("mock preflight boom".into()))),
            user_env: Vec::new(),
            scrollback: 500,
            remote: false,
            palette: TerminalPalette::default(),
            osc52_write: true,
            osc52_read: false,
            ai,
        });
        let rt = runtime_handle();
        rt.block_on(async {
            let alive = tokio::time::timeout(Duration::from_secs(5), session.spawn_settled())
                .await
                .expect("timeout")
                .expect("channel");
            assert!(!alive);
            let mut saw_fail = false;
            for _ in 0..4 {
                if let Ok(Some(SessionEvent::SpawnFailed(msg))) =
                    tokio::time::timeout(Duration::from_secs(2), events.next()).await
                {
                    assert!(msg.contains("mock preflight boom"), "{msg}");
                    saw_fail = true;
                    break;
                }
            }
            assert!(saw_fail, "应收到 SpawnFailed 事件");
        });
        assert!(
            session
                .dead_state()
                .spawn_error
                .as_deref()
                .is_some_and(|e| e.contains("mock preflight boom"))
        );
        session.shutdown();
    }
}
