//! GUI Agent Session 编排管理器（无 GPUI，纯服务运行时）。
//!
//! 统筹会话状态表、Codex 共享池、Antigravity ACP 共享池、Claude / pi 单会话进程、队列自动冲刷、
//! 非侵入 Git Checkpoint、`agent_sessions.db` 持久化以及向宿主（`AppStore` / 无头测试）发射增量更新事件。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};

use anyhow::{Context, Result, anyhow};
use mt_app_core::agent_session::{
    AgentDriverKind, AgentErrorInfo, AgentRunStatus, AgentSessionId, AgentThreadState,
    ApprovalDecision, ApprovalDetail, ApprovalRecordTone, ComposerDraft, ComposerSubmission,
    DriverEvent, DriverSessionPreset, ForkMode, ForkOrigin, HistoryFindEntry, InteractionRecord,
    InteractionReply, MessageAttachment, NewSessionDefaults, NoticeKind, NoticeLevel,
    PendingInteraction, PendingRewind, PermissionMode, PlanRecordOutcome, QuestionRecordAnswer,
    QueuedEditOutcome, RailOutlineEntry, ReplyQuote, StatusChangeNotice, SubscriptionQuota,
    ThreadGoalStatus, TimelineItem, TurnDiffRef, TurnOutcome, TurnStatus,
    build_fork_catch_up_prompt, collect_edit_touched_paths, compact_command_instructions,
    fork_mode, inherit_turns_for_fork, is_compact_command, is_skill_reload_command,
    reconcile_interrupted_on_load, reduce_events_batch, with_history_catch_up,
};
use mt_project::git::{CheckpointNamespace, CheckpointPhase};
use parking_lot::RwLock;
use tokio::runtime::Handle;
use tokio::sync::{Mutex as AsyncMutex, mpsc};
use uuid::Uuid;

use super::agy::AgyAcpPool;
use super::claude::ClaudeSessionProcess;
use super::codex::CodexServerPool;
use super::pi::{PiSessionProcess, PiSessionSource};
use super::store::{AgentPersistWriter, AgentSessionDb, ThreadWritePatch, TurnsPage, WriteStats};

mod async_questions;
mod goal;
mod prompt_suggestions;
mod skills_catalog;

pub use skills_catalog::{SKILL_SCAN_TIMEOUT, SkillScanner};

/// 按用户消息「回到此处（Rewind）」的返回结果，供 UI 回填主输入框并展示提示。
#[derive(Clone, Debug, Default)]
pub struct RewindResult {
    pub restored_text: String,
    pub restored_attachments: Vec<MessageAttachment>,
    pub restored_reply_to: Option<ReplyQuote>,
    pub restored_files_count: usize,
    /// 截断点之前还有回合，但驱动没法从截断点续接（Antigravity，或拿不到锚点），
    /// 下一条消息会开全新上下文：agent 不记得保留下来的那些回合。UI 需明确提示。
    pub context_reset: bool,
}

/// 「回到此处」时截断点之前的回合不在内存里（分页没载入）时，从库里补载的一页大小（视觉行预算）。
const REWIND_BACKFILL_ROWS: usize = 200;

/// 关页签时等待驱动中断当前回合的上限：超时也照常脱离 / 关闭，不卡住收尾任务。
const CLOSE_INTERRUPT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// 各驱动的可执行路径覆写（生产默认 `None` 自动探测；单测/高级配置可指定路径）。
#[derive(Clone, Debug, Default)]
pub struct DriverBinaryConfig {
    pub codex_path: Option<PathBuf>,
    pub claude_path: Option<PathBuf>,
    pub agy_path: Option<PathBuf>,
    pub pi_path: Option<PathBuf>,
}

/// 新建 GUI Session 的请求参数。
#[derive(Clone, Debug)]
pub struct CreateSessionRequest {
    pub project_id: String,
    pub driver: AgentDriverKind,
    pub cwd: PathBuf,
    pub worktree_branch: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission_mode: PermissionMode,
    /// 创建后是否立即后台握手（预拉取模型与 `/` 命令表）。
    pub warm_connect: bool,
    /// 测试用：传给 Codex `thread/start` 的 `ephemeral` 标记，避免污染真实历史。
    pub ephemeral: bool,
}

/// 从已有 CLI 历史续接或 Fork 的请求参数。
#[derive(Clone, Debug)]
pub struct ResumeSessionRequest {
    pub project_id: String,
    pub driver: AgentDriverKind,
    pub cli_session_id: String,
    pub cwd: PathBuf,
    pub title: Option<String>,
    pub fork: bool,
}

/// 一条用户消息的去向（[`AgentSessionManager::send_submission`] 的返回值）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubmissionRoute {
    /// 开了一个新回合（含冷启动）。
    Sent,
    /// 插进了正在跑的回合（Steer）。
    Steered,
    /// 会话正忙，进了排队。
    Queued,
    /// 会话不存在，什么都没做。
    Dropped,
}

impl SubmissionRoute {
    /// 自己发出去、马上会出现在时间线末尾的消息：视图应滚到最新并恢复跟随（orca 口径）。
    pub fn lands_in_timeline(self) -> bool {
        matches!(self, Self::Sent | Self::Steered)
    }
}

/// 开始编辑一条排队消息的结果。
#[derive(Clone, Debug)]
pub enum QueuedEditStart {
    /// 拿到编辑租约：这条在编辑期间不会被自动发出。附带它此刻的内容，保存时用来比较。
    Held(ComposerSubmission),
    /// 这条已经不在队列里（发走了 / 删掉了）。
    Gone,
}

/// 管理器发往宿主壳（`AppStore`）的事件流。
#[derive(Clone, Debug)]
pub struct AgentManagerEvent {
    pub session_id: AgentSessionId,
    pub project_id: String,
    pub structural_changed: bool,
    pub content_changed: bool,
    pub status_notice: Option<StatusChangeNotice>,
}

enum ActiveDriverHandle {
    None,
    Codex { thread_id: String },
    Claude(Arc<ClaudeSessionProcess>),
    Agy { session_id: String },
    Pi(Arc<PiSessionProcess>),
}

struct PendingCheckpoint {
    turn_seq: u64,
    before_ref: String,
    before_tree: String,
    skipped_large_files: Vec<String>,
    /// 拍 before 时会话所在目录：回合中途 agent 换了目录（`EnterWorktree`），after 也得拍在
    /// 同一棵工作树上，两张快照才可比。
    cwd: PathBuf,
}

/// 某回合的 diff / 回滚该在哪个目录做：checkpoint 记了拍照目录就用它（会话中途可能换过
/// worktree），否则用会话当前目录（旧数据）。
fn checkpoint_dir(
    turns: &[mt_app_core::agent_session::AgentTurn],
    turn_seq: u64,
    session_cwd: &Path,
) -> PathBuf {
    turns
        .iter()
        .find(|t| t.seq == turn_seq)
        .and_then(|t| t.turn_diff.as_ref())
        .and_then(TurnDiffRef::checkpoint_cwd)
        .unwrap_or_else(|| session_cwd.to_path_buf())
}

/// 回滚工作区文件所需的全部信息：只动 `entries` 里的文件，跳过 `skipped_large_files`。
struct RollbackPlan {
    entries: Vec<mt_project::git::RestoreEntry>,
    skipped_large_files: Vec<String>,
}

struct SessionSlot {
    state: RwLock<AgentThreadState>,
    /// 单调递增内容/结构版本号，供 UI 视图零拷贝判重跳过无关刷新（P0-1）。
    revision: AtomicU64,
    driver_handle: AsyncMutex<ActiveDriverHandle>,
    /// 本会话创建/恢复时是否要 fork（首次连接消费后清零）。
    pending_fork: RwLock<bool>,
    ephemeral: bool,
    tab_order: i64,
    /// 记录本回合开始前拍下的 checkpoint，回合结束时补 `after` 树。
    active_checkpoint: RwLock<Option<PendingCheckpoint>>,
    /// 取消旧事件泵任务的句柄（重连时替换）。
    pump_abort: parking_lot::Mutex<Option<tokio::task::AbortHandle>>,
    /// Claude：用户中途选了完全访问，但当时的进程不是以完全访问启动的、只退到了别的档 ——
    /// 下次拉起进程时以完全访问启动（orca `launchIntent.permissionMode`）。进程上报的实时档
    /// （`system/status`）会把会话的 `permission_mode` 改成退到的那档，所以意图单独记在这里；
    /// 之后再选别的档就作废，拉起进程时消费。只在内存里（重启应用后按落库的实时档启动）。
    full_access_on_launch: AtomicBool,
    /// 技能目录的扫描进度（R1#24，见 `skills_catalog`）。只在内存里。
    skill_scan: parking_lot::Mutex<mt_app_core::agent_session::SkillCatalogScan>,
    /// 工作目录代号：用户在输入框底部换了工作目录（[`AgentSessionManager::change_workspace`]）就 +1。
    /// 换目录时可能正有一次热连在半路（新建会话的后台握手）：它连上时代号已经变了，就把连上的
    /// 进程 / 线程丢掉，不装上、也不归约它的握手事件 —— 否则会话会挂着一个旧目录里的 CLI。
    workspace_epoch: AtomicU64,
}

impl SessionSlot {
    fn new(state: AgentThreadState, pending_fork: bool, ephemeral: bool, tab_order: i64) -> Self {
        Self {
            state: RwLock::new(state),
            revision: AtomicU64::new(1),
            driver_handle: AsyncMutex::new(ActiveDriverHandle::None),
            pending_fork: RwLock::new(pending_fork),
            ephemeral,
            tab_order,
            active_checkpoint: RwLock::new(None),
            pump_abort: parking_lot::Mutex::new(None),
            full_access_on_launch: AtomicBool::new(false),
            skill_scan: parking_lot::Mutex::default(),
            workspace_epoch: AtomicU64::new(0),
        }
    }

    fn bump_revision(&self) -> u64 {
        self.revision.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }
}

/// 进程级 GUI Agent Session 管理器。
pub struct AgentSessionManager {
    db: Arc<AgentSessionDb>,
    persist: AgentPersistWriter,
    codex_pool: Arc<CodexServerPool>,
    agy_pool: Arc<AgyAcpPool>,
    binaries: RwLock<DriverBinaryConfig>,
    sessions: RwLock<HashMap<AgentSessionId, Arc<SessionSlot>>>,
    /// §5.6：按会话缓存的输入框草稿（与 `agent_drafts` 表双写，切页零延迟读回）。
    drafts: RwLock<HashMap<AgentSessionId, ComposerDraft>>,
    events_tx: mpsc::UnboundedSender<AgentManagerEvent>,
    events_rx: parking_lot::Mutex<Option<mpsc::UnboundedReceiver<AgentManagerEvent>>>,
    runtime: Handle,
    /// 本实例的 checkpoint 引用命名空间（由数据目录派生）：同一仓库被装机版与 dev 隔离实例
    /// 同时使用时，孤儿清扫只碰自己的引用。
    checkpoint_ns: CheckpointNamespace,
    /// 下一个页签顺序号：进程内单调递增、全局唯一（[`Self::next_tab_order`]）。
    tab_order_seq: AtomicI64,
    /// 设置 →「提示建议」（R1#42，缺省开；宿主启动后按配置推进来）。
    prompt_suggestions: AtomicBool,
    /// 有人在看的会话（orca `suggestionReaders`）：只给这些会话生成提示建议。宿主按「显示在某个
    /// pane 里、且是该处的活动页签」推进来（[`Self::set_prompt_suggestion_readers`]）。
    prompt_suggestion_readers: RwLock<HashSet<AgentSessionId>>,
    /// Codex：没人看时正常结束的回合（orca `unreadTurnId`），读者回来时补问一次。
    codex_unread_suggestion_turns: parking_lot::Mutex<HashMap<AgentSessionId, String>>,
    /// 技能扫描的实现与时限（R1#24，测试可换成假扫描）。
    skill_scan_config: RwLock<skills_catalog::SkillScanConfig>,
    /// 本机探测到的可用 GUI 驱动缓存（`None` = 尚未探测）。
    available_drivers: Arc<RwLock<Option<Vec<AgentDriverKind>>>>,
    /// 后台正在探测可用驱动（防止连点 `+` 堆积阻塞任务）。
    drivers_probing: Arc<AtomicBool>,
    /// 是否启用真实本机 CLI 探测（生产 `open` 为 true，内存测试为 false 避免受宿主机 PATH 干扰）。
    auto_probe_drivers: bool,
    /// 各驱动最新一份账户级订阅额度（纯内存态，跨同驱动多页签共享与同步）。
    driver_quotas: RwLock<HashMap<AgentDriverKind, SubscriptionQuota>>,
    /// 各驱动最后一次的会话配置（模型 / 强度 / 权限档），新建会话时沿用（与
    /// `agent_driver_presets` 表双写，见 [`Self::new_session_defaults`]）。
    driver_presets: RwLock<HashMap<AgentDriverKind, DriverSessionPreset>>,
}

impl AgentSessionManager {
    /// 生产入口：打开 `{data_dir}/agent_sessions.db` 并复跑在共享 tokio 运行时上。
    pub fn open(data_dir: &Path, binaries: DriverBinaryConfig) -> Arc<Self> {
        let db = Arc::new(AgentSessionDb::open_or_fallback(data_dir));
        let runtime = crate::terminal_session::runtime_handle();
        let mgr = Self::from_parts(
            db,
            binaries,
            runtime,
            CheckpointNamespace::for_data_dir(data_dir),
            true,
        );
        mgr.refresh_available_drivers();
        mgr
    }

    /// 测试/只读入口：使用内存 SQLite 库并复跑在共享 tokio 运行时上（调用方无需依赖 `tokio`）。
    pub fn open_in_memory_shared(binaries: DriverBinaryConfig) -> Arc<Self> {
        let db = Arc::new(AgentSessionDb::open_in_memory().expect("in-memory sqlite"));
        let runtime = crate::terminal_session::runtime_handle();
        Self::from_parts(db, binaries, runtime, random_checkpoint_ns(), false)
    }

    /// 无头测试入口：使用内存 SQLite 库与调用方提供的 tokio 运行时句柄。
    pub fn open_in_memory(binaries: DriverBinaryConfig, runtime: Handle) -> Result<Arc<Self>> {
        let db = Arc::new(AgentSessionDb::open_in_memory()?);
        Ok(Self::from_parts(
            db,
            binaries,
            runtime,
            random_checkpoint_ns(),
            false,
        ))
    }

    fn from_parts(
        db: Arc<AgentSessionDb>,
        binaries: DriverBinaryConfig,
        runtime: Handle,
        checkpoint_ns: CheckpointNamespace,
        auto_probe_drivers: bool,
    ) -> Arc<Self> {
        let persist = AgentPersistWriter::spawn(Arc::clone(&db));
        let driver_presets = db.load_driver_presets().unwrap_or_else(|err| {
            tracing::warn!(error = %err, "读取各驱动最后一次的会话配置失败");
            HashMap::new()
        });
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let codex_pool = Arc::new(CodexServerPool::new(binaries.codex_path.clone()));
        let agy_pool = Arc::new(AgyAcpPool::new(binaries.agy_path.clone()));
        let mgr = Arc::new(Self {
            db,
            persist,
            codex_pool,
            agy_pool,
            binaries: RwLock::new(binaries),
            sessions: RwLock::new(HashMap::new()),
            drafts: RwLock::new(HashMap::new()),
            events_tx,
            events_rx: parking_lot::Mutex::new(Some(events_rx)),
            runtime,
            checkpoint_ns,
            tab_order_seq: AtomicI64::new(0),
            prompt_suggestions: AtomicBool::new(true),
            prompt_suggestion_readers: RwLock::new(HashSet::new()),
            codex_unread_suggestion_turns: parking_lot::Mutex::new(HashMap::new()),
            skill_scan_config: RwLock::default(),
            available_drivers: Arc::new(RwLock::new(None)),
            drivers_probing: Arc::new(AtomicBool::new(false)),
            auto_probe_drivers,
            driver_quotas: RwLock::new(HashMap::new()),
            driver_presets: RwLock::new(driver_presets),
        });
        mgr.restore_persisted_open_tabs();
        mgr
    }

    /// 本实例的 checkpoint 引用命名空间（供无头测试核对引用位置）。
    pub fn checkpoint_namespace(&self) -> &CheckpointNamespace {
        &self.checkpoint_ns
    }

    /// 阻塞等待所有排队中的 SQLite 持久化补丁落盘完成（供退出收尾与单测使用）。
    pub fn flush_persistence(&self) {
        self.persist.flush();
    }

    /// 读取持久化写盘统计（供测试验证增量写盘量与回合数无关）。
    pub fn db_write_stats(&self) -> WriteStats {
        self.db.write_stats()
    }

    /// 清零持久化写盘统计。
    pub fn reset_db_write_stats(&self) {
        self.db.reset_write_stats();
    }

    /// 零拷贝读取指定会话的版本号，供 UI 视图快速跳过无关会话的刷新事件（P0-1）。
    pub fn session_revision(&self, id: &AgentSessionId) -> u64 {
        self.sessions
            .read()
            .get(id)
            .map(|slot| slot.revision())
            .unwrap_or(0)
    }

    /// 取出唯一的事件接收端（由 `AppStore` 启动单条前台泵消费）。
    pub fn take_event_receiver(&self) -> Option<mpsc::UnboundedReceiver<AgentManagerEvent>> {
        self.events_rx.lock().take()
    }

    /// 启动时从 `agent_sessions.db` 惰性恢复全部未关闭页签（首屏 ~300 行分页加载，零子进程开销），
    /// 并后台清扫孤儿 Git checkpoint 引用（P0-6）。
    fn restore_persisted_open_tabs(self: &Arc<Self>) {
        let loaded = match self.db.load_all_open_tabs_paged(300) {
            Ok(v) => v,
            Err(err) => {
                tracing::warn!(error = %err, "读取已打开 GUI 会话页签失败");
                return;
            }
        };
        let mut ids = Vec::with_capacity(loaded.len());
        let mut live_id_set: HashSet<String> = HashSet::with_capacity(loaded.len());
        let mut cwds: Vec<PathBuf> = Vec::new();
        let mut repaired_patches = Vec::new();
        let mut orders = Vec::with_capacity(loaded.len());
        let mut map = self.sessions.write();
        for (idx, mut state) in loaded.into_iter().enumerate() {
            // P0-4：重启恢复时把遗留的 InProgress 回合转为 Interrupted、未完成工具标 Failed，
            // 并追加带 Continue 动作的「上次中断 · 继续」通知。
            if reconcile_interrupted_on_load(&mut state) {
                repaired_patches.push(ThreadWritePatch::full_snapshot(&state, true, idx as i64));
            }
            let id = state.id.clone();
            live_id_set.insert(id.as_str().to_string());
            if !cwds.contains(&state.cwd) {
                cwds.push(state.cwd.clone());
            }
            ids.push(id.clone());
            orders.push((id.clone(), idx as i64));
            let slot = Arc::new(SessionSlot::new(state, false, false, idx as i64));
            map.insert(id, slot);
        }
        drop(map);
        // 重新编的号回写库里、计数器接在后面：之后新开 / 分叉的页签不会和旧页签撞号
        self.tab_order_seq
            .store(orders.len() as i64, Ordering::Release);
        if let Err(err) = self.db.renumber_tab_orders(&orders) {
            tracing::warn!(error = %err, "回写 GUI 会话页签顺序失败");
        }
        for patch in repaired_patches {
            self.persist.enqueue(patch, true);
        }
        for sid in ids {
            self.refresh_skills(&sid);
        }
        // P0-6：启动时后台扫一遍各工作区仓库中本实例命名空间下的孤儿 checkpoint 引用
        if !cwds.is_empty() {
            let live_ids = self.db.list_all_thread_ids().unwrap_or(live_id_set);
            let ns = self.checkpoint_ns.clone();
            self.runtime.spawn(async move {
                let _ = tokio::task::spawn_blocking(move || {
                    for cwd in cwds {
                        let _ = mt_project::git::cleanup_orphan_checkpoints(&cwd, &ns, &live_ids);
                    }
                })
                .await;
            });
        }
    }

    pub fn update_binaries(&self, binaries: DriverBinaryConfig) {
        self.codex_pool
            .set_binary_override(binaries.codex_path.clone());
        self.agy_pool.set_binary_override(binaries.agy_path.clone());
        *self.binaries.write() = binaries;
        if self.auto_probe_drivers {
            self.refresh_available_drivers();
        }
    }

    /// 读取本机可用的 GUI 驱动列表（按展示序缓存）。
    ///
    /// 生产实例在启动时即异步探测；若极早被调用时尚未完成，同步补探一次避免首次点击读空。
    /// 内存测试实例默认不扫宿主机 PATH，除非测试通过 [`Self::set_available_drivers`] 注入。
    pub fn available_drivers(&self) -> Vec<AgentDriverKind> {
        if let Some(cached) = self.available_drivers.read().as_ref() {
            return cached.clone();
        }
        if !self.auto_probe_drivers {
            return Vec::new();
        }
        let bins = self.binaries.read().clone();
        let detected = super::transport::probe_available_drivers(&bins);
        *self.available_drivers.write() = Some(detected.clone());
        detected
    }

    /// 异步在后台刷新本机可用的 GUI 驱动缓存（已有在途探测时跳过，不阻塞调用线程）。
    pub fn refresh_available_drivers(&self) {
        if !self.auto_probe_drivers {
            return;
        }
        if self
            .drivers_probing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let bins = self.binaries.read().clone();
        let cache = Arc::clone(&self.available_drivers);
        let probing = Arc::clone(&self.drivers_probing);
        self.runtime.spawn(async move {
            let res = tokio::task::spawn_blocking(move || {
                super::transport::probe_available_drivers(&bins)
            })
            .await;
            if let Ok(detected) = res {
                *cache.write() = Some(detected);
            }
            probing.store(false, Ordering::Release);
        });
    }

    /// 直接写入可用驱动列表（供单测构造确定场景）。
    pub fn set_available_drivers(&self, drivers: Vec<AgentDriverKind>) {
        *self.available_drivers.write() = Some(drivers);
    }

    /// 读取单个会话的完整快照（供 GPUI 渲染）。
    pub fn snapshot(&self, id: &AgentSessionId) -> Option<AgentThreadState> {
        let slot = self.sessions.read().get(id).cloned()?;
        let guard = slot.state.read();
        Some(guard.clone())
    }

    /// 列出全部已打开会话快照（供全局状态灯、托盘与标题栏胶囊聚合）。
    pub fn all_snapshots(&self) -> Vec<AgentThreadState> {
        let slots: Vec<_> = self.sessions.read().values().cloned().collect();
        let mut out: Vec<_> = slots
            .into_iter()
            .map(|s| (s.tab_order, s.state.read().clone()))
            .collect();
        out.sort_by_key(|(ord, st)| (*ord, st.created_at_ms));
        out.into_iter().map(|(_, st)| st).collect()
    }

    /// 列出指定项目已打开的 GUI 会话（按页签顺序）。
    pub fn project_sessions(&self, project_id: &str) -> Vec<AgentThreadState> {
        self.all_snapshots()
            .into_iter()
            .filter(|s| s.project_id == project_id)
            .collect()
    }

    /// 按底层 CLI 会话 ID 查找当前是否已打开在某个 GUI 页签中（供 `SessionPanel` 活会话去重）。
    pub fn find_open_by_cli_session_id(
        &self,
        cli_session_id: &str,
    ) -> Option<(String, AgentSessionId)> {
        let slots: Vec<_> = self.sessions.read().values().cloned().collect();
        for slot in slots {
            let st = slot.state.read();
            if st.cli_session_id.as_deref() == Some(cli_session_id) {
                return Some((st.project_id.clone(), st.id.clone()));
            }
        }
        None
    }

    /// 新开 `driver` 会话的起步配置：这家驱动最后一次的模型 / 强度 / 权限档（没记过就是 CLI 默认
    /// 模型与强度 + 「代我审批」）。宿主据此填 [`CreateSessionRequest`]。
    pub fn new_session_defaults(&self, driver: AgentDriverKind) -> NewSessionDefaults {
        self.driver_presets
            .read()
            .get(&driver)
            .cloned()
            .unwrap_or_default()
            .new_session_defaults(driver)
    }

    /// 用户刚在 `id` 这个会话里切了模型 / 强度 / 权限档：把它此刻的整套配置记成这家驱动的预设。
    fn remember_driver_preset(&self, id: &AgentSessionId) {
        let Some(slot) = self.sessions.read().get(id).cloned() else {
            return;
        };
        let (driver, next) = {
            let st = slot.state.read();
            let prev = self
                .driver_presets
                .read()
                .get(&st.driver)
                .cloned()
                .unwrap_or_default();
            (st.driver, prev.updated_from(&st))
        };
        {
            let mut presets = self.driver_presets.write();
            if presets.get(&driver) == Some(&next) {
                return;
            }
            presets.insert(driver, next.clone());
        }
        self.persist
            .save_driver_preset(driver, next, chrono::Utc::now().timestamp_millis());
    }

    /// 新建一个 GUI 会话页签并落盘。
    pub fn create_session(self: &Arc<Self>, req: CreateSessionRequest) -> AgentThreadState {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let id = AgentSessionId(Uuid::new_v4().to_string());
        let mut state = AgentThreadState::new(
            id.clone(),
            req.project_id.clone(),
            req.driver,
            req.cwd,
            req.worktree_branch,
            now_ms,
        );
        state.model = req.model;
        state.reasoning_effort = req.effort;
        state.permission_mode = req.permission_mode;
        self.apply_cached_driver_quota(&mut state);

        let tab_order = self.next_tab_order();
        self.persist
            .enqueue(ThreadWritePatch::meta_only(&state, true, tab_order), true);

        let slot = Arc::new(SessionSlot::new(
            state.clone(),
            false,
            req.ephemeral,
            tab_order,
        ));
        self.sessions.write().insert(id.clone(), slot);
        self.emit_structural(&id, &req.project_id, None);
        self.refresh_skills(&id);

        if req.warm_connect {
            self.connect_in_background(&id);
        }

        state
    }

    /// 从历史抽屉续接或 Fork 一条已有 CLI 会话（已打开且非 fork 时直接复用原页签）。
    pub fn resume_external_session(
        self: &Arc<Self>,
        req: ResumeSessionRequest,
    ) -> AgentThreadState {
        if !req.fork
            && let Some((_, existing_id)) = self.find_open_by_cli_session_id(&req.cli_session_id)
            && let Some(snap) = self.snapshot(&existing_id)
        {
            return snap;
        }

        let now_ms = chrono::Utc::now().timestamp_millis();
        let tab_order = self.next_tab_order();

        // 非 fork 时尝试复用本库曾缓存的富时间线快照
        let mut state = if !req.fork {
            self.db
                .load_by_cli_session_id(req.driver, &req.cli_session_id)
                .ok()
                .flatten()
                .unwrap_or_else(|| {
                    AgentThreadState::new(
                        AgentSessionId(Uuid::new_v4().to_string()),
                        req.project_id.clone(),
                        req.driver,
                        req.cwd.clone(),
                        None,
                        now_ms,
                    )
                })
        } else {
            AgentThreadState::new(
                AgentSessionId(Uuid::new_v4().to_string()),
                req.project_id.clone(),
                req.driver,
                req.cwd.clone(),
                None,
                now_ms,
            )
        };

        state.project_id = req.project_id.clone();
        state.cwd = req.cwd.clone();
        state.cli_session_id = Some(req.cli_session_id.clone());
        if let Some(t) = req.title.filter(|s| !s.trim().is_empty()) {
            state.title = t;
            state.custom_title = true;
        }
        state.updated_at_ms = now_ms;

        // 若本地尚无缓存回合，尝试借用 mt-ai 的本机历史阅读器做首屏快速填充
        if state.turns.is_empty()
            && let Some(turns) = load_local_preview_turns(req.driver, &req.cli_session_id, &req.cwd)
        {
            state.turns = turns;
        }

        let id = state.id.clone();
        self.apply_cached_driver_quota(&mut state);
        self.persist.enqueue(
            ThreadWritePatch::full_snapshot(&state, true, tab_order),
            true,
        );

        let slot = Arc::new(SessionSlot::new(state.clone(), req.fork, false, tab_order));
        self.sessions.write().insert(id.clone(), slot);
        self.emit_structural(&id, &req.project_id, None);
        self.refresh_skills(&id);

        // 后台热连以拉取完整模型/命令表（Codex 顺带通过 thread/resume 刷新历史）
        self.connect_in_background(&id);

        state
    }

    /// 「Fork from this response」（R2#19 / R3#33，orca `use-native-chat-fork.ts` +
    /// `structured-agent-session-fork.ts`）：把源会话截到 `through_seq` 这个回合（含）复制成一个新会话，
    /// 源会话一点不动。
    ///
    /// - Claude / Codex 有驱动锚点时走 agent 自己的副本：新会话首次连接时 `--resume <源> --fork-session
    ///   --resume-session-at <锚点>` / `thread/fork` + `lastTurnId`（[`PendingRewind::Fork`] 带上源会话的
    ///   CLI id）；
    /// - Antigravity（以及拿不到锚点的回合）走 portable：开全新的 agent 会话，第一条消息把继承的历史
    ///   当上下文交过去（[`ForkOrigin::owes_history`]）。
    ///
    /// 继承回合的 checkpoint 引用复制一份挂到新会话名下；内存里没载入的更早历史在库里整段复制。
    /// 创建后立即在后台连接（native 分叉当场完成）。含同步 git / SQLite 操作，GUI 须放后台线程调。
    pub fn fork_session(
        self: &Arc<Self>,
        source: &AgentSessionId,
        through_seq: u64,
    ) -> Result<AgentThreadState> {
        let slot = self
            .sessions
            .read()
            .get(source)
            .cloned()
            .ok_or_else(|| anyhow!("会话不存在"))?;
        let fork_id = AgentSessionId(Uuid::new_v4().to_string());
        let now_ms = chrono::Utc::now().timestamp_millis();
        let (state, first_loaded_seq) = {
            let st = slot.state.read();
            let turn = st
                .turns
                .iter()
                .find(|t| t.seq == through_seq)
                .ok_or_else(|| anyhow!("目标回合不存在"))?;
            if turn.status == TurnStatus::InProgress {
                anyhow::bail!("这个回合还没结束，不能从这里分叉");
            }
            let mode = fork_mode(st.driver, turn, st.cli_session_id.as_deref());
            let mut state = AgentThreadState::new(
                fork_id.clone(),
                st.project_id.clone(),
                st.driver,
                st.cwd.clone(),
                st.worktree_branch.clone(),
                now_ms,
            );
            // 名字沿用源会话的（「Fork ·」标记由 `forked_from` 决定），不再按首条消息改名
            state.title = st.title.clone();
            state.custom_title = true;
            state.model = st.model.clone();
            state.reasoning_effort = st.reasoning_effort.clone();
            state.permission_mode = st.permission_mode;
            state.pre_plan_mode = st.pre_plan_mode;
            state.capabilities = st.capabilities.clone();
            state.available_models = st.available_models.clone();
            state.available_efforts = st.available_efforts.clone();
            state.available_commands = st.available_commands.clone();
            state.available_skills = st.available_skills.clone();
            state.turns =
                inherit_turns_for_fork(&st.turns, through_seq, st.id.as_str(), fork_id.as_str());
            state.has_older_turns = st.has_older_turns;
            let portable = match mode {
                ForkMode::Native {
                    cli_session_id,
                    anchor,
                } => {
                    state.pending_rewind = Some(PendingRewind::Fork {
                        anchor,
                        source_cli_session_id: Some(cli_session_id),
                    });
                    false
                }
                ForkMode::Portable => true,
            };
            state.forked_from = Some(ForkOrigin {
                source_id: st.id.as_str().to_string(),
                source_title: st.title.clone(),
                source_forked: st.forked_from.is_some(),
                through_seq,
                portable,
                owes_history: portable,
            });
            state.subscription_quota = st.subscription_quota.clone();
            (state, st.turns.first().map(|t| t.seq))
        };

        let project_id = state.project_id.clone();
        let tab_order = self.next_tab_order();
        if !slot.ephemeral {
            if let Err(err) = mt_project::git::copy_session_checkpoints(
                &state.cwd,
                &self.checkpoint_ns,
                source.as_str(),
                fork_id.as_str(),
                through_seq,
            ) {
                tracing::debug!(error = %err, "分叉会话复制 checkpoint 引用未成（不在 Git 仓库等）");
            }
            self.persist.enqueue(
                ThreadWritePatch::full_snapshot(&state, true, tab_order),
                true,
            );
            if state.has_older_turns
                && let Some(first) = first_loaded_seq
            {
                // 线程行先落盘（外键），再把库里更早的那段历史整段复制过去
                self.persist.flush();
                self.db.copy_turns_before(source, &fork_id, first)?;
            }
        }

        let new_slot = Arc::new(SessionSlot::new(
            state.clone(),
            false,
            slot.ephemeral,
            tab_order,
        ));
        self.sessions.write().insert(fork_id.clone(), new_slot);
        self.emit_structural(&fork_id, &project_id, None);
        self.refresh_skills(&fork_id);

        self.connect_in_background(&fork_id);
        Ok(state)
    }

    /// 库里有没有这个会话（含已关掉的页签）。
    pub fn session_exists(&self, id: &AgentSessionId) -> bool {
        self.sessions.read().contains_key(id) || self.db.thread_exists(id).unwrap_or(false)
    }

    /// 重新打开一个已关掉页签的会话（「Forked from」分隔线点源会话）：已开着直接返回快照，库里没有
    /// 返回 `None`。只读库里的首屏一页，不连接驱动。
    pub fn reopen_session(
        self: &Arc<Self>,
        id: &AgentSessionId,
    ) -> Result<Option<AgentThreadState>> {
        if let Some(snap) = self.snapshot(id) {
            return Ok(Some(snap));
        }
        let Some(mut state) = self.db.load_thread_paged(id, 300)? else {
            return Ok(None);
        };
        reconcile_interrupted_on_load(&mut state);
        self.apply_cached_driver_quota(&mut state);
        let project_id = state.project_id.clone();
        let tab_order = self.next_tab_order();
        self.persist
            .enqueue(ThreadWritePatch::meta_only(&state, true, tab_order), true);
        let slot = Arc::new(SessionSlot::new(state.clone(), false, false, tab_order));
        self.sessions.write().insert(id.clone(), slot);
        self.emit_structural(id, &project_id, None);
        self.refresh_skills(id);
        Ok(Some(state))
    }

    /// 发送用户消息（运行中支持 Steer 或入队 Queue；冷态立刻写入乐观气泡并并发握手与 checkpoint）。
    /// 返回这条消息的去向：视图据此决定要不要滚到最新（排队的不滚，orca 同口径）。
    pub fn send_submission(
        self: &Arc<Self>,
        id: &AgentSessionId,
        mut submission: ComposerSubmission,
    ) -> SubmissionRoute {
        let Some(slot) = self.sessions.read().get(id).cloned() else {
            return SubmissionRoute::Dropped;
        };
        // `/compact` 不插话：运行中一律排队，这一回合收尾后再压缩（orca 回合进行中不收
        // /compact；Codex 的 `turn/steer` 也不解释斜杠命令，插进去只是一句普通文本）
        if is_compact_command(&submission.text) {
            submission.steer = false;
        }

        let (is_busy, is_working, can_steer, project_id) = {
            let st = slot.state.read();
            (
                matches!(
                    st.status,
                    AgentRunStatus::Working | AgentRunStatus::Connecting | AgentRunStatus::Stopping
                ),
                st.status == AgentRunStatus::Working,
                st.capabilities.can_steer,
                st.project_id.clone(),
            )
        };

        let steering = is_working && submission.steer && can_steer;
        // 不支持回合中插话的 agent 要插话：先打断当前回合、等它收尾再发（orca `Interrupt & send`）
        let interrupt_and_send = is_busy && submission.steer && !can_steer;
        if is_busy && !steering {
            let (needs_interrupt, patch) = {
                let mut st = slot.state.write();
                let qid = st.enqueue_prompt(submission);
                let needs_interrupt = if interrupt_and_send {
                    st.mark_send_after_interrupt(qid).unwrap_or(false)
                } else {
                    false
                };
                let patch = (!slot.ephemeral)
                    .then(|| ThreadWritePatch::meta_only(&st, true, slot.tab_order));
                (needs_interrupt, patch)
            };
            if let Some(patch) = patch {
                self.persist.enqueue(patch, false);
            }
            slot.bump_revision();
            if needs_interrupt {
                self.interrupt(id);
            }
            self.emit_event(AgentManagerEvent {
                session_id: id.clone(),
                project_id,
                structural_changed: false,
                content_changed: true,
                status_notice: None,
            });
            return SubmissionRoute::Queued;
        }

        // 非 Steer 路径：在同步入口立刻推进乐观回合，首条消息气泡 0ms 现身（P0-3）
        let optimistic_seq = if !steering {
            self.start_optimistic_turn(id, &submission)
        } else {
            None
        };

        let mgr = Arc::clone(self);
        let sid = id.clone();
        self.runtime.spawn(async move {
            let _ = mgr
                .send_submission_inner(&sid, submission, optimistic_seq)
                .await;
        });
        if steering {
            SubmissionRoute::Steered
        } else {
            SubmissionRoute::Sent
        }
    }

    /// 供无头测试与内部任务直接 await 的发送入口。
    pub async fn send_submission_async(
        self: &Arc<Self>,
        id: &AgentSessionId,
        submission: ComposerSubmission,
    ) -> Result<()> {
        self.send_submission_inner(id, submission, None).await
    }

    fn start_optimistic_turn(
        self: &Arc<Self>,
        id: &AgentSessionId,
        submission: &ComposerSubmission,
    ) -> Option<u64> {
        let slot = self.sessions.read().get(id).cloned()?;
        let now_ms = chrono::Utc::now().timestamp_millis();
        let next_seq = slot
            .state
            .read()
            .turns
            .last()
            .map(|t| t.seq + 1)
            .unwrap_or(1);
        self.apply_driver_event(
            id,
            DriverEvent::TurnStarted {
                turn_id: format!("optimistic-{next_seq}"),
                user_submission: Some(submission.clone()),
                now_ms,
            },
        );
        Some(next_seq)
    }

    async fn send_submission_inner(
        self: &Arc<Self>,
        id: &AgentSessionId,
        submission: ComposerSubmission,
        already_optimistic_seq: Option<u64>,
    ) -> Result<()> {
        let slot = self
            .sessions
            .read()
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow!("会话不存在: {id}"))?;

        let (is_working, driver_kind, cwd, active_turn_id) = {
            let st = slot.state.read();
            (
                st.status == AgentRunStatus::Working,
                st.driver,
                st.cwd.clone(),
                st.turns.last().map(|t| t.id.clone()),
            )
        };

        // 正在运行的 Codex Steer 路径
        if is_working
            && submission.steer
            && driver_kind == AgentDriverKind::CodexAppServer
            && !is_compact_command(&submission.text)
        {
            let guard = slot.driver_handle.lock().await;
            if let ActiveDriverHandle::Codex { thread_id } = &*guard
                && let Some(tid) = active_turn_id
            {
                return self
                    .codex_pool
                    .steer_turn(&cwd, thread_id, &tid, &submission)
                    .await;
            }
        }
        // pi 插话：`prompt(streamingBehavior = "steer")`，不开新回合。回包可能要等扩展对话框答完，
        // 不持着句柄锁等
        if is_working && submission.steer && driver_kind == AgentDriverKind::PiRpc {
            let process = match &*slot.driver_handle.lock().await {
                ActiveDriverHandle::Pi(p) => Some(Arc::clone(p)),
                _ => None,
            };
            if let Some(process) = process {
                let skills = slot.state.read().available_skills.clone();
                return process.send_user_message(&submission, &skills, true).await;
            }
        }

        // P0-3：若未在同步入口预写，此处先立刻写入乐观回合（状态「连接中」或「执行中」），
        // 再并发执行底层协议握手与 Git checkpoint 扫描。
        let next_seq = match already_optimistic_seq {
            Some(seq) => seq,
            None => self
                .start_optimistic_turn(id, &submission)
                .ok_or_else(|| anyhow!("会话不存在: {id}"))?,
        };

        let cp_future = async {
            if slot.ephemeral {
                return None;
            }
            let cp_cwd = cwd.clone();
            let ns = self.checkpoint_ns.clone();
            let sid = id.as_str().to_string();
            let snap = tokio::task::spawn_blocking(move || {
                mt_project::git::create_checkpoint_snapshot(
                    &cp_cwd,
                    &ns,
                    &sid,
                    next_seq,
                    CheckpointPhase::Before,
                )
            })
            .await;
            match snap {
                Ok(Ok(snap)) => Some(PendingCheckpoint {
                    turn_seq: next_seq,
                    before_ref: snap.ref_name,
                    before_tree: snap.tree_oid,
                    skipped_large_files: snap.skipped_large_files,
                    cwd: cwd.clone(),
                }),
                // 不在 Git 仓库、变更过多等都会走到这里：本回合没有可回滚的 checkpoint，记一笔即可
                Ok(Err(err)) => {
                    tracing::debug!(session = %id, error = %err, "回合前 checkpoint 未拍成");
                    None
                }
                Err(err) => {
                    tracing::warn!(session = %id, error = %err, "回合前 checkpoint 任务异常结束");
                    None
                }
            }
        };

        let (connect_res, cp_opt) = tokio::join!(self.ensure_connected(id), cp_future);
        if let Some(cp) = cp_opt {
            *slot.active_checkpoint.write() = Some(cp);
        }
        if let Err(err) = connect_res {
            self.fail_optimistic_turn(id, &err);
            return Err(err);
        }

        let (model, effort, mode) = {
            let st = slot.state.read();
            (
                st.model.clone(),
                st.reasoning_effort.clone(),
                st.permission_mode,
            )
        };

        // portable 分叉欠着的历史：随第一条消息一起交给新的 agent 会话（气泡里仍只显示用户原文）
        let catch_up = self.owed_fork_history(&slot);
        let submission = match catch_up.as_deref() {
            Some(prompt) => ComposerSubmission {
                text: with_history_catch_up(prompt, &submission.text),
                ..submission
            },
            None => submission,
        };

        let send_res = {
            let guard = slot.driver_handle.lock().await;
            match &*guard {
                ActiveDriverHandle::Codex { thread_id } if is_compact_command(&submission.text) => {
                    // 乐观回合由随后的 `turn/started` 认领改名；说明协议不收，只压缩
                    if compact_command_instructions(&submission.text)
                        .is_some_and(|rest| !rest.is_empty())
                    {
                        tracing::info!(session = %id, "Codex 的 /compact 不收压缩说明，已忽略");
                    }
                    self.codex_pool.compact_thread(&cwd, thread_id).await
                }
                ActiveDriverHandle::Codex { thread_id } => {
                    let real_turn_id = self
                        .codex_pool
                        .start_turn(
                            &cwd,
                            thread_id,
                            &submission,
                            model.as_deref(),
                            effort.as_deref(),
                            mode,
                        )
                        .await;
                    match real_turn_id {
                        Ok(real_id) => {
                            if let Some(last) = slot.state.write().turns.last_mut()
                                && last.id.starts_with("optimistic-")
                            {
                                last.id = real_id;
                                slot.bump_revision();
                            }
                            if is_skill_reload_command(&submission.text) {
                                self.refresh_skills(id);
                            }
                            Ok(())
                        }
                        Err(err) => Err(err),
                    }
                }
                ActiveDriverHandle::Claude(proc_arc) => {
                    let skills = slot.state.read().available_skills.clone();
                    let res = proc_arc.send_user_message(&submission, &skills).await;
                    if res.is_ok() && is_skill_reload_command(&submission.text) {
                        self.refresh_skills(id);
                    }
                    res
                }
                ActiveDriverHandle::Agy { session_id } => {
                    let sid = session_id.clone();
                    drop(guard);
                    let res = self.agy_pool.start_turn(&cwd, &sid, &submission).await;
                    if res.is_ok() && is_skill_reload_command(&submission.text) {
                        self.refresh_skills(id);
                    }
                    res
                }
                // `prompt` 的回包在预检之后才到（扩展命令可能先弹对话框）：放开句柄锁再等，
                // 不然回复对话框要拿锁就死锁了
                ActiveDriverHandle::Pi(process) => {
                    let process = Arc::clone(process);
                    drop(guard);
                    let skills = slot.state.read().available_skills.clone();
                    let res = process.send_user_message(&submission, &skills, false).await;
                    if res.is_ok() && is_skill_reload_command(&submission.text) {
                        self.refresh_skills(id);
                    }
                    res
                }
                ActiveDriverHandle::None => Err(anyhow!("底层驱动未连接")),
            }
        };

        if let Err(err) = send_res {
            self.fail_optimistic_turn(id, &err);
            return Err(err);
        }
        if catch_up.is_some() {
            self.settle_fork_history(id, &slot);
        }
        Ok(())
    }

    /// portable 分叉还欠着历史时，拼出要随第一条消息交过去的上下文（orca `owedHistoryCatchUp`）。
    /// 内存里只载入了尾部时从库里补读继承的全部回合。
    fn owed_fork_history(&self, slot: &SessionSlot) -> Option<String> {
        let (id, through, has_older, loaded) = {
            let st = slot.state.read();
            let origin = st.forked_from.as_ref().filter(|f| f.owes_history)?;
            let loaded: Vec<_> = st
                .turns
                .iter()
                .filter(|t| t.seq <= origin.through_seq)
                .cloned()
                .collect();
            (
                st.id.clone(),
                origin.through_seq,
                st.has_older_turns,
                loaded,
            )
        };
        let turns = if has_older && !slot.ephemeral {
            self.db
                .load_turns_page(&id, Some(through.saturating_add(1)), usize::MAX)
                .map(|page| page.turns)
                .unwrap_or(loaded)
        } else {
            loaded
        };
        build_fork_catch_up_prompt(&turns)
    }

    /// 欠的历史已经交出去：清标记、落盘，并在时间线里说一声（orca「{agent} got the earlier
    /// conversation as context.」）。
    fn settle_fork_history(self: &Arc<Self>, id: &AgentSessionId, slot: &SessionSlot) {
        let (label, patch) = {
            let mut st = slot.state.write();
            let Some(origin) = st.forked_from.as_mut() else {
                return;
            };
            origin.owes_history = false;
            let patch =
                (!slot.ephemeral).then(|| ThreadWritePatch::meta_only(&st, true, slot.tab_order));
            (st.driver.label(), patch)
        };
        if let Some(patch) = patch {
            self.persist.enqueue(patch, true);
        }
        self.apply_driver_event(
            id,
            DriverEvent::Notice {
                level: NoticeLevel::Info,
                text: mt_i18n::tr!("agentSession", "noticeForkContextDelivered", agent = label),
            },
        );
    }

    fn fail_optimistic_turn(self: &Arc<Self>, id: &AgentSessionId, err: &anyhow::Error) {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.apply_driver_event(
            id,
            DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Failed,
                error: Some(AgentErrorInfo {
                    code: mt_app_core::agent_session::SEND_FAILED_CODE.into(),
                    message: mt_i18n::tr!(
                        "agentSession",
                        "noticeSendFailed",
                        err = format!("{err:#}")
                    ),
                    auth_required: false,
                }),
                cost_usd: None,
                now_ms,
            },
        );
    }

    /// 响应权限审批、计划审批或提问表单（带异步结果回执，供 UI 禁用防重入与失败退回草稿）。
    pub fn reply_interaction_with_ack(
        self: &Arc<Self>,
        id: &AgentSessionId,
        reply: InteractionReply,
    ) -> futures::channel::oneshot::Receiver<std::result::Result<(), String>> {
        let (tx, rx) = futures::channel::oneshot::channel();
        let mgr = Arc::clone(self);
        let sid = id.clone();
        self.runtime.spawn(async move {
            let res = mgr.reply_interaction_async(&sid, reply).await;
            let mapped = match res {
                Ok(()) => Ok(()),
                Err(err) => {
                    let msg = format!("{err:#}");
                    mgr.apply_driver_event(
                        &sid,
                        DriverEvent::Notice {
                            level: NoticeLevel::Error,
                            text: mt_i18n::tr!("agentSession", "noticeReplyFailed", err = msg),
                        },
                    );
                    Err(msg)
                }
            };
            let _ = tx.send(mapped);
        });
        rx
    }

    /// 响应权限审批或提问表单。
    pub fn reply_interaction(self: &Arc<Self>, id: &AgentSessionId, reply: InteractionReply) {
        // 回复已在 runtime 上 spawn 出去，这里不等回执：直接丢掉接收端
        drop(self.reply_interaction_with_ack(id, reply));
    }

    pub async fn reply_interaction_async(
        self: &Arc<Self>,
        id: &AgentSessionId,
        reply: InteractionReply,
    ) -> Result<()> {
        let slot = self
            .sessions
            .read()
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow!("会话不存在: {id}"))?;
        let (cwd, target_interaction) = {
            let st = slot.state.read();
            let req_id = match &reply {
                InteractionReply::Approval { request_id, .. }
                | InteractionReply::QuestionAnswers { request_id, .. } => request_id.as_str(),
            };
            let found = st
                .pending_interactions
                .iter()
                .find(|p| p.request_id() == req_id)
                .cloned();
            (st.cwd.clone(), found)
        };

        let (req_id, denied, plan_restore_mode, summary_text) = match &reply {
            InteractionReply::Approval {
                request_id,
                decision,
            } => {
                let is_denied = matches!(
                    decision,
                    ApprovalDecision::Deny { .. } | ApprovalDecision::CancelTurn
                );
                let restore = match (&target_interaction, decision) {
                    (
                        Some(PendingInteraction::PlanApproval { restore_mode, .. }),
                        ApprovalDecision::AllowOnce | ApprovalDecision::AllowForSession,
                    ) => Some(restore_mode.unwrap_or(PermissionMode::Manual)),
                    _ => None,
                };
                let summary =
                    format_approval_decision_summary(target_interaction.as_ref(), decision);
                (request_id.clone(), is_denied, restore, summary)
            }
            InteractionReply::QuestionAnswers {
                request_id,
                answers,
            } => {
                let summary = if answers.is_empty() {
                    None
                } else {
                    Some(format!("Answered {} question(s)", answers.len()))
                };
                (request_id.clone(), false, None, summary)
            }
        };

        let guard = slot.driver_handle.lock().await;
        // Codex 的 `decline` 与 agy 的 reject 选项都带不了话：理由在拒绝之后作为下一条用户消息发出
        let mut decline_follow_up = None;
        match &*guard {
            ActiveDriverHandle::Codex { .. } => {
                self.codex_pool.reply_interaction(&cwd, &reply).await?;
                decline_follow_up = decline_reason_follow_up(&reply);
            }
            ActiveDriverHandle::Claude(proc_arc) => {
                // Claude 的 deny 回包自己带话（`claude_deny_message`），不另发消息
                let _ = proc_arc.reply_interaction(&reply).await?;
            }
            ActiveDriverHandle::Agy { .. } => {
                self.agy_pool.reply_interaction(&cwd, &reply).await?;
                decline_follow_up = decline_reason_follow_up(&reply);
            }
            // pi 的确认框只回 confirmed: false，理由同样随后作为下一条消息发出
            ActiveDriverHandle::Pi(process) => {
                process.reply_interaction(&reply).await?;
                decline_follow_up = decline_reason_follow_up(&reply);
            }
            ActiveDriverHandle::None => {
                return Err(anyhow!("会话未连接，无法回复交互"));
            }
        }
        drop(guard);

        let record = build_interaction_record(
            target_interaction.as_ref(),
            &reply,
            chrono::Utc::now().timestamp_millis(),
        );
        self.apply_driver_event(
            id,
            DriverEvent::InteractionResolved {
                request_id: req_id,
                denied,
                summary_text,
                record,
            },
        );

        // §5.4：计划审批批准后自动恢复进入 Plan 之前的原权限模式
        if let Some(restore) = plan_restore_mode {
            self.set_permission_mode(id, restore);
        }

        // 理由按普通消息走：回合还在跑就排队，等它收尾后发出（orca 的 follow-up 默认排队）
        if let Some(follow_up) = decline_follow_up {
            self.send_submission(id, follow_up);
        }
        Ok(())
    }

    /// 中途打断当前正在执行的回合（立即切入 `Stopping` 锁定态，停止期间发消息自动进队列）。
    pub fn interrupt(self: &Arc<Self>, id: &AgentSessionId) {
        self.apply_driver_event(id, DriverEvent::Stopping);
        let mgr = Arc::clone(self);
        let sid = id.clone();
        self.runtime.spawn(async move {
            let _ = mgr.interrupt_async(&sid).await;
        });
    }

    /// 重试最后一条用户消息（供通知条 `Retry` 一键动作调用）；还没发过消息时重新连接。
    pub fn retry_last_turn(self: &Arc<Self>, id: &AgentSessionId) -> SubmissionRoute {
        let Some(slot) = self.sessions.read().get(id).cloned() else {
            return SubmissionRoute::Dropped;
        };
        let last_user = {
            let st = slot.state.read();
            st.turns.iter().rev().find_map(|turn| {
                turn.items.iter().find_map(|it| match it {
                    TimelineItem::UserMessage {
                        text,
                        attachments,
                        reply_to,
                        ..
                    } => Some(ComposerSubmission {
                        text: text.clone(),
                        attachments: attachments.clone(),
                        steer: false,
                        reply_to: reply_to.clone(),
                    }),
                    _ => None,
                })
            })
        };
        match last_user {
            Some(sub) => self.send_submission(id, sub),
            // 一条消息都还没发过（新建 / 分叉会话后台握手失败的那条通知）：「重试」就是重新连接
            None => {
                let busy = matches!(
                    slot.state.read().status,
                    AgentRunStatus::Working | AgentRunStatus::Connecting | AgentRunStatus::Stopping
                );
                if !busy {
                    self.connect_in_background(id);
                }
                SubmissionRoute::Dropped
            }
        }
    }

    /// 投递失败（连接 / 握手没成，消息没到 CLI）的末回合：从时间线拿掉，返回原消息，供
    /// 「重试」原样重发、或「编辑」放回输入框。只认最后一个回合、状态为失败且带
    /// `NoticeKind::SendFailed` 通知；会话正忙时不动（返回 `None`）。
    pub fn discard_unsent_turn(
        self: &Arc<Self>,
        id: &AgentSessionId,
        turn_seq: u64,
    ) -> Option<ComposerSubmission> {
        let slot = self.sessions.read().get(id).cloned()?;
        let (project_id, patch, submission) = {
            let mut st = slot.state.write();
            if matches!(
                st.status,
                AgentRunStatus::Working | AgentRunStatus::Connecting | AgentRunStatus::Stopping
            ) {
                return None;
            }
            let last = st.turns.last()?;
            let unsent = last.seq == turn_seq
                && last.status == TurnStatus::Failed
                && last.items.iter().any(|it| {
                    matches!(
                        it,
                        TimelineItem::SystemNotice {
                            notice_kind: NoticeKind::SendFailed,
                            ..
                        }
                    )
                });
            if !unsent {
                return None;
            }
            let submission = last.items.iter().find_map(|it| match it {
                TimelineItem::UserMessage {
                    text,
                    attachments,
                    reply_to,
                    ..
                } => Some(ComposerSubmission {
                    text: text.clone(),
                    attachments: attachments.clone(),
                    steer: false,
                    reply_to: reply_to.clone(),
                }),
                _ => None,
            })?;
            st.turns.pop();
            st.last_error = None;
            st.updated_at_ms = chrono::Utc::now().timestamp_millis();
            slot.bump_revision();
            let patch = (!slot.ephemeral)
                .then(|| ThreadWritePatch::truncate_from(&st, turn_seq, true, slot.tab_order));
            (st.project_id.clone(), patch, submission)
        };
        *slot.active_checkpoint.write() = None;
        if let Some(patch) = patch {
            self.persist.enqueue(patch, true);
        }
        self.emit_structural(id, &project_id, None);
        Some(submission)
    }

    /// 续上上次被中断的任务（供通知条 `Continue` 一键动作调用）。
    pub fn continue_interrupted_turn(self: &Arc<Self>, id: &AgentSessionId) -> SubmissionRoute {
        self.send_submission(
            id,
            ComposerSubmission {
                text: "Continue from where you left off.".into(),
                attachments: Vec::new(),
                steer: false,
                reply_to: None,
            },
        )
    }

    pub async fn interrupt_async(self: &Arc<Self>, id: &AgentSessionId) -> Result<()> {
        self.apply_driver_event(id, DriverEvent::Stopping);
        let slot = self
            .sessions
            .read()
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow!("会话不存在: {id}"))?;
        let (cwd, turn_id) = {
            let st = slot.state.read();
            (st.cwd.clone(), st.turns.last().map(|t| t.id.clone()))
        };
        let guard = slot.driver_handle.lock().await;
        match &*guard {
            ActiveDriverHandle::Codex { thread_id } => {
                // 在跑的目标先暂停，否则打断后 Codex 马上又开下一回合
                self.pause_codex_goal_for_stop(id, &cwd, thread_id).await;
                if let Some(tid) = turn_id {
                    self.codex_pool
                        .interrupt_turn(&cwd, thread_id, &tid)
                        .await?;
                }
            }
            ActiveDriverHandle::Claude(proc_arc) => {
                proc_arc.interrupt().await?;
            }
            ActiveDriverHandle::Agy { session_id } => {
                self.agy_pool.cancel_turn(&cwd, session_id).await?;
            }
            // `abort` 要等 pi 真停下来才回包：放开句柄锁再等（停止期间回复对话框也要拿锁）
            ActiveDriverHandle::Pi(process) => {
                let process = Arc::clone(process);
                drop(guard);
                process.interrupt().await?;
            }
            ActiveDriverHandle::None => {}
        }
        Ok(())
    }

    /// 停掉一个子代理 / 后台任务（R4#42 / R4#43：sheet 的 Stop、名册的逐行 Stop 与「Stop all」）。
    /// 只有 Claude 能单独停（`control_request: stop_task`）；结果随 CLI 之后的
    /// `task_notification` 回来，下发失败时落一条警告。
    pub fn stop_task(self: &Arc<Self>, id: &AgentSessionId, task_id: String) {
        let mgr = Arc::clone(self);
        let sid = id.clone();
        self.runtime.spawn(async move {
            let Some(slot) = mgr.sessions.read().get(&sid).cloned() else {
                return;
            };
            let guard = slot.driver_handle.lock().await;
            if let ActiveDriverHandle::Claude(proc_arc) = &*guard
                && let Err(err) = proc_arc.stop_task(&task_id).await
            {
                mgr.apply_driver_event(
                    &sid,
                    DriverEvent::Notice {
                        level: NoticeLevel::Warning,
                        text: mt_i18n::tr!(
                            "agentSession",
                            "noticeStopTaskFailed",
                            err = format!("{err:#}")
                        ),
                    },
                );
            }
        });
    }

    /// Plan 模式期间改权限档：只记下退出 Plan 后回到的那一档（不下发给 CLI —— CLI 此刻仍在
    /// Plan，退出 Plan 时 `set_permission_mode` 才把它带过去）。不在 Plan 时直接切档。
    ///
    /// 这是权限选择器的入口（用户选档），选完记成这家驱动的预设，新会话沿用；进出 Plan 走
    /// [`Self::set_permission_mode`]，不记。
    pub fn set_plan_base_mode(self: &Arc<Self>, id: &AgentSessionId, mode: PermissionMode) {
        let in_plan = self
            .snapshot(id)
            .is_some_and(|st| st.permission_mode == PermissionMode::Plan);
        if in_plan {
            self.apply_driver_event(id, DriverEvent::PlanBaseModeChanged(mode));
        } else {
            self.set_permission_mode(id, mode);
        }
        self.remember_driver_preset(id);
    }

    /// 动态切换权限模式（Claude / Agy 立即下发协议控制请求，Codex 下一回合起生效）。
    pub fn set_permission_mode(self: &Arc<Self>, id: &AgentSessionId, mode: PermissionMode) {
        self.apply_driver_event(id, DriverEvent::ModeChanged(mode));
        let mgr = Arc::clone(self);
        let sid = id.clone();
        self.runtime.spawn(async move {
            let Some(slot) = mgr.sessions.read().get(&sid).cloned() else {
                return;
            };
            let cwd = slot.state.read().cwd.clone();
            let guard = slot.driver_handle.lock().await;
            // 「下次以完全访问启动」的意图：选了别的档就作废（在句柄锁里改，与各次切换同序）；
            // 还挂着的「完全访问没切进去」警告文案也就不成立了，就地改成一句说明（B5 E2E）
            if mode != PermissionMode::FullAccess {
                slot.full_access_on_launch.store(false, Ordering::Release);
                mgr.apply_driver_event(
                    &sid,
                    DriverEvent::PermissionFallbackSettled {
                        text: mt_i18n::tr!(
                            "agentSession",
                            "modeFullAccessWithdrawn",
                            mode = claude_permission_mode_label(mode)
                        ),
                    },
                );
            }
            match &*guard {
                ActiveDriverHandle::Claude(proc_arc) => {
                    // 依次写、最后一个被接受的生效（`claude_permission_ladder`）；持着 driver
                    // 句柄锁，后来的切换排在这一串后面，不会被它的晚到结果盖掉
                    let mut applied = None;
                    let mut last_err = None;
                    for step in super::claude::claude_permission_ladder(
                        mode,
                        proc_arc.launched_full_access(),
                    ) {
                        match proc_arc.set_permission_mode(step).await {
                            Ok(()) => applied = Some(step),
                            Err(err) => last_err = Some(err),
                        }
                    }
                    let falls_back =
                        mode == PermissionMode::FullAccess && !proc_arc.launched_full_access();
                    if falls_back {
                        // 不论退到哪档，下次拉起进程都以完全访问启动
                        slot.full_access_on_launch.store(true, Ordering::Release);
                        // 界面照实显示进程眼下跑的档（不指望 CLI 一定回 `system/status`）；
                        // 一档都没切成时进程还在原来那档，回退到切换前的显示交给下一条状态上报
                        if let Some(step) = applied {
                            mgr.apply_driver_event(&sid, DriverEvent::ModeChanged(step));
                        }
                    }
                    // 完全访问没切进去、退到了别的档：说清楚眼下按哪档跑、何时生效（orca
                    // `claude-full-access-refusal-notice.ts`「not started with Full access」，普通警告行）；
                    // 切换失败同样只是一行警告。两者都不带「重试」：重试的是回合，与切档无关（B5 E2E）
                    let notice = match applied {
                        Some(step) if step == mode => None,
                        Some(step) if falls_back => Some((
                            NoticeKind::PermissionFallback,
                            mt_i18n::tr!(
                                "agentSession",
                                "modeFullAccessNotLaunched",
                                mode = claude_permission_mode_label(step)
                            ),
                        )),
                        _ => last_err.map(|err| {
                            (
                                NoticeKind::Generic,
                                mt_i18n::tr!(
                                    "agentSession",
                                    "noticeSetPermissionFailed",
                                    err = format!("{err:#}")
                                ),
                            )
                        }),
                    };
                    if let Some((kind, text)) = notice {
                        mgr.apply_driver_event(
                            &sid,
                            DriverEvent::StructuredNotice {
                                level: NoticeLevel::Warning,
                                kind,
                                text,
                                details: None,
                                action: None,
                            },
                        );
                    }
                }
                ActiveDriverHandle::Agy { session_id } => {
                    let acp_sid = session_id.clone();
                    drop(guard);
                    match mgr.agy_pool.set_permission_mode(&cwd, &acp_sid, mode).await {
                        Ok(cfg) => {
                            mgr.apply_driver_event(
                                &sid,
                                DriverEvent::ConfigOptionsUpdated {
                                    model: cfg.model,
                                    effort: cfg.effort,
                                    models: cfg.models,
                                    efforts: cfg.efforts,
                                    permission_mode: cfg.permission_mode,
                                },
                            );
                        }
                        Err(err) => {
                            mgr.apply_driver_event(
                                &sid,
                                DriverEvent::Notice {
                                    level: NoticeLevel::Warning,
                                    text: mt_i18n::tr!(
                                        "agentSession",
                                        "noticeSetPermissionFailed",
                                        err = format!("{err:#}")
                                    ),
                                },
                            );
                        }
                    }
                }
                ActiveDriverHandle::Codex { thread_id } => {
                    // 自己发的回合每次都带权限；这里管的是 Codex 自己开的回合（在跑的目标）。
                    // 持着句柄锁取**此刻**的档位：连着切几次时各任务拿到锁的先后不保证同序
                    let (mode, goal_running) = {
                        let st = slot.state.read();
                        let running = st
                            .thread_goal
                            .as_ref()
                            .is_some_and(|g| g.status == ThreadGoalStatus::Active);
                        (st.permission_mode, running)
                    };
                    if let Err(err) = mgr
                        .codex_pool
                        .sync_thread_permissions(&cwd, thread_id, mode)
                        .await
                    {
                        eprintln!("[agent-session] 更新 Codex 线程权限失败: {err:#}");
                        // 没有目标在跑时下一条消息自会带上新档；有的话它还按旧权限干活，得说一声
                        if goal_running {
                            mgr.apply_driver_event(
                                &sid,
                                DriverEvent::Notice {
                                    level: NoticeLevel::Warning,
                                    text: mt_i18n::tr!(
                                        "agentSession",
                                        "noticeSetPermissionFailed",
                                        err = format!("{err:#}")
                                    ),
                                },
                            );
                        }
                    }
                }
                // pi 没有权限档（只有完全访问），无事可做
                ActiveDriverHandle::Pi(_) | ActiveDriverHandle::None => {}
            }
        });
    }

    /// 动态切换模型（Claude 走 `control_request: set_model`，Agy 走 `session/set_config_option`，Codex 下一回合起生效）。
    /// 切完记成这家驱动的预设，新会话沿用。
    pub fn set_model(self: &Arc<Self>, id: &AgentSessionId, model: String) {
        self.apply_driver_event(id, DriverEvent::ModelChanged(model.clone()));
        self.remember_driver_preset(id);
        let mgr = Arc::clone(self);
        let sid = id.clone();
        self.runtime.spawn(async move {
            let Some(slot) = mgr.sessions.read().get(&sid).cloned() else {
                return;
            };
            let cwd = slot.state.read().cwd.clone();
            let guard = slot.driver_handle.lock().await;
            match &*guard {
                ActiveDriverHandle::Claude(proc_arc) => {
                    if let Err(err) = proc_arc.set_model(&model).await {
                        mgr.apply_driver_event(
                            &sid,
                            DriverEvent::Notice {
                                level: NoticeLevel::Warning,
                                text: mt_i18n::tr!(
                                    "agentSession",
                                    "noticeSetModelFailed",
                                    err = format!("{err:#}")
                                ),
                            },
                        );
                    }
                }
                ActiveDriverHandle::Agy { session_id } => {
                    let acp_sid = session_id.clone();
                    drop(guard);
                    match mgr
                        .agy_pool
                        .set_config_option(&cwd, &acp_sid, "model", &model)
                        .await
                    {
                        Ok(cfg) => {
                            mgr.apply_driver_event(
                                &sid,
                                DriverEvent::ConfigOptionsUpdated {
                                    model: cfg.model,
                                    effort: cfg.effort,
                                    models: cfg.models,
                                    efforts: cfg.efforts,
                                    permission_mode: cfg.permission_mode,
                                },
                            );
                        }
                        Err(err) => {
                            mgr.apply_driver_event(
                                &sid,
                                DriverEvent::Notice {
                                    level: NoticeLevel::Warning,
                                    text: mt_i18n::tr!(
                                        "agentSession",
                                        "noticeSetModelFailed",
                                        err = format!("{err:#}")
                                    ),
                                },
                            );
                        }
                    }
                }
                ActiveDriverHandle::Pi(process) => {
                    let process = Arc::clone(process);
                    drop(guard);
                    if let Err(err) = process.set_model(&model).await {
                        mgr.apply_driver_event(
                            &sid,
                            DriverEvent::Notice {
                                level: NoticeLevel::Warning,
                                text: mt_i18n::tr!(
                                    "agentSession",
                                    "noticeSetModelFailed",
                                    err = format!("{err:#}")
                                ),
                            },
                        );
                    }
                }
                ActiveDriverHandle::Codex { .. } | ActiveDriverHandle::None => {}
            }
        });
    }

    /// 动态切换推理强度（Agy 走 `thought_level`，Claude 走 `apply_flag_settings(effortLevel)`，Codex 下一回合 `turn/start.effort` 生效）。
    /// 切完记成这家驱动的预设，新会话沿用。
    pub fn set_effort(self: &Arc<Self>, id: &AgentSessionId, effort: String) {
        self.apply_driver_event(id, DriverEvent::EffortChanged(Some(effort.clone())));
        self.remember_driver_preset(id);
        let mgr = Arc::clone(self);
        let sid = id.clone();
        self.runtime.spawn(async move {
            let Some(slot) = mgr.sessions.read().get(&sid).cloned() else {
                return;
            };
            let cwd = slot.state.read().cwd.clone();
            let guard = slot.driver_handle.lock().await;
            match &*guard {
                ActiveDriverHandle::Claude(proc_arc) => {
                    if let Err(err) = proc_arc.set_effort(&effort).await {
                        mgr.apply_driver_event(
                            &sid,
                            DriverEvent::Notice {
                                level: NoticeLevel::Warning,
                                text: mt_i18n::tr!(
                                    "agentSession",
                                    "noticeSetEffortFailed",
                                    err = format!("{err:#}")
                                ),
                            },
                        );
                    }
                }
                ActiveDriverHandle::Agy { session_id } => {
                    let acp_sid = session_id.clone();
                    drop(guard);
                    match mgr
                        .agy_pool
                        .set_config_option(&cwd, &acp_sid, "thought_level", &effort)
                        .await
                    {
                        Ok(cfg) => {
                            mgr.apply_driver_event(
                                &sid,
                                DriverEvent::ConfigOptionsUpdated {
                                    model: cfg.model,
                                    effort: cfg.effort,
                                    models: cfg.models,
                                    efforts: cfg.efforts,
                                    permission_mode: cfg.permission_mode,
                                },
                            );
                        }
                        Err(err) => {
                            mgr.apply_driver_event(
                                &sid,
                                DriverEvent::Notice {
                                    level: NoticeLevel::Warning,
                                    text: mt_i18n::tr!(
                                        "agentSession",
                                        "noticeSetEffortFailed",
                                        err = format!("{err:#}")
                                    ),
                                },
                            );
                        }
                    }
                }
                ActiveDriverHandle::Pi(process) => {
                    let process = Arc::clone(process);
                    drop(guard);
                    if let Err(err) = process.set_effort(&effort).await {
                        mgr.apply_driver_event(
                            &sid,
                            DriverEvent::Notice {
                                level: NoticeLevel::Warning,
                                text: mt_i18n::tr!(
                                    "agentSession",
                                    "noticeSetEffortFailed",
                                    err = format!("{err:#}")
                                ),
                            },
                        );
                    }
                }
                ActiveDriverHandle::Codex { .. } | ActiveDriverHandle::None => {}
            }
        });
    }

    pub fn rename_session(&self, id: &AgentSessionId, title: String) {
        let Some(slot) = self.sessions.read().get(id).cloned() else {
            return;
        };
        let trimmed = title.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        let (project_id, patch) = {
            let mut st = slot.state.write();
            st.title = trimmed;
            st.custom_title = true;
            st.updated_at_ms = chrono::Utc::now().timestamp_millis();
            (
                st.project_id.clone(),
                ThreadWritePatch::meta_only(&st, true, slot.tab_order),
            )
        };
        slot.bump_revision();
        self.persist.enqueue(patch, false);
        self.emit_structural(id, &project_id, None);
    }

    /// 改一下排队区的状态并通知视图；闭包返回的消息（被放开的队首 / 立即发送的那条）随后发出。
    fn mutate_queue<R>(
        self: &Arc<Self>,
        id: &AgentSessionId,
        f: impl FnOnce(&mut AgentThreadState) -> (R, Option<ComposerSubmission>),
    ) -> Option<(R, SubmissionRoute)> {
        let slot = self.sessions.read().get(id).cloned()?;
        let (result, to_send, project_id, patch) = {
            let mut st = slot.state.write();
            let (result, to_send) = f(&mut st);
            // 排队消息随附加状态落盘（进程崩溃 / 重启不丢）
            let patch =
                (!slot.ephemeral).then(|| ThreadWritePatch::meta_only(&st, true, slot.tab_order));
            (result, to_send, st.project_id.clone(), patch)
        };
        if let Some(patch) = patch {
            self.persist.enqueue(patch, false);
        }
        slot.bump_revision();
        self.emit_event(AgentManagerEvent {
            session_id: id.clone(),
            project_id,
            structural_changed: false,
            content_changed: true,
            status_notice: None,
        });
        let route = match to_send {
            Some(sub) => self.send_submission(id, sub),
            None => SubmissionRoute::Dropped,
        };
        Some((result, route))
    }

    /// 按 id 删除一条排队消息。删的若正是挡住冲刷的那条（编辑中），会话空闲时补发队首。
    pub fn remove_queued_prompt(self: &Arc<Self>, id: &AgentSessionId, queue_id: u64) {
        self.mutate_queue(id, |st| {
            st.take_queued(queue_id);
            ((), st.drain_after_release())
        });
    }

    /// 开始编辑一条排队消息：拿编辑租约，编辑期间这条不会被自动发出（orca 的排队编辑口径）。
    pub fn begin_edit_queued_prompt(
        self: &Arc<Self>,
        id: &AgentSessionId,
        queue_id: u64,
    ) -> QueuedEditStart {
        self.mutate_queue(id, |st| {
            let start = match st.hold_queued_for_edit(queue_id) {
                Some(current) => QueuedEditStart::Held(current),
                None => QueuedEditStart::Gone,
            };
            (start, None)
        })
        .map_or(QueuedEditStart::Gone, |(start, _)| start)
    }

    /// 取消编辑：放开租约；编辑期间有一次冲刷被它挡下、且会话已空闲时，补发队首。
    pub fn cancel_edit_queued_prompt(self: &Arc<Self>, id: &AgentSessionId, queue_id: u64) {
        self.mutate_queue(id, |st| ((), st.release_queued_hold(queue_id)));
    }

    /// 保存编辑：比较后写入（编辑期间这条被发走 / 删掉 / 改过都不写，由视图把编辑内容退回输入框）。
    /// `expected` 是开始编辑时拿到的内容。
    pub fn save_edit_queued_prompt(
        self: &Arc<Self>,
        id: &AgentSessionId,
        queue_id: u64,
        expected: &ComposerSubmission,
        edited: ComposerSubmission,
    ) -> QueuedEditOutcome {
        self.mutate_queue(id, |st| st.save_queued_edit(queue_id, expected, edited))
            .map_or(QueuedEditOutcome::Gone, |(outcome, _)| outcome)
    }

    /// §5.6：重排排队列表顺序（手柄上 ↑ / ↓）：把这条（按 id）挪到 `to`（越界夹到两端）。
    pub fn reorder_queued_prompt(self: &Arc<Self>, id: &AgentSessionId, queue_id: u64, to: usize) {
        self.mutate_queue(id, |st| {
            if let Some(from) = st.queued_index(queue_id) {
                let to = to.min(st.queued_prompts.len() - 1);
                if from != to {
                    let item = st.queued_prompts.remove(from);
                    st.queued_prompts.insert(to, item);
                }
            }
            ((), None)
        });
    }

    /// §5.6：清空该会话全部排队消息并解除暂停态（编辑租约一并失效）。
    pub fn clear_queued_prompts(self: &Arc<Self>, id: &AgentSessionId) {
        self.mutate_queue(id, |st| {
            st.queued_prompts.clear();
            st.queue_paused = false;
            st.queue_edit_hold = None;
            st.queue_drain_blocked = false;
            ((), None)
        });
    }

    /// §5.6：立即发送排队中的指定消息（orca 排队卡的 Steer / Interrupt & send / Send）：
    /// 运行中且支持插话时插话发送；空闲时直接发送；运行中 / 停止中但不支持插话时「打断并发送」——
    /// 挪到队首、打断当前回合，收尾后立刻发它。连接中只置顶。
    /// 返回实际去向（`Dropped` = 这条已经不在 / 等打断后再发 / 只是被置顶）。
    pub fn send_queued_now(
        self: &Arc<Self>,
        id: &AgentSessionId,
        queue_id: u64,
    ) -> SubmissionRoute {
        let mut needs_interrupt = false;
        let route = self
            .mutate_queue(id, |st| {
                let Some(index) = st.queued_index(queue_id) else {
                    return ((), None);
                };
                let is_working = st.status == AgentRunStatus::Working;
                let is_stopping = st.status == AgentRunStatus::Stopping;
                let is_busy = matches!(
                    st.status,
                    AgentRunStatus::Working | AgentRunStatus::Connecting | AgentRunStatus::Stopping
                );
                // `/compact` 插不进正在跑的回合：「立即发送」退成打断并发送
                let can_steer = st.capabilities.can_steer
                    && !is_compact_command(&st.queued_prompts[index].submission.text);
                st.queue_paused = false;

                if is_working && can_steer {
                    let mut item = st.take_queued(queue_id).expect("index checked").submission;
                    item.steer = true;
                    ((), Some(item))
                } else if !is_busy {
                    let mut item = st.take_queued(queue_id).expect("index checked").submission;
                    item.steer = false;
                    ((), Some(item))
                } else if is_working || is_stopping {
                    needs_interrupt = st.mark_send_after_interrupt(queue_id).unwrap_or(false);
                    ((), None)
                } else {
                    // 连接中：置顶到队首，连上后的第一个回合结束时最先发送
                    let item = st.queued_prompts.remove(index);
                    st.queued_prompts.insert(0, item);
                    ((), None)
                }
            })
            .map_or(SubmissionRoute::Dropped, |(_, route)| route);
        if needs_interrupt {
            self.interrupt(id);
        }
        route
    }

    /// 「Send all」（orca 排队卡头）：会话空闲、没有待处理请求、没人在编辑、队里没有斜杠命令时，
    /// 把整个队列合成一条发出。发不了时什么都不动，返回 `Dropped`。
    pub fn send_all_queued(self: &Arc<Self>, id: &AgentSessionId) -> SubmissionRoute {
        self.mutate_queue(id, |st| ((), st.take_all_queued_merged()))
            .map_or(SubmissionRoute::Dropped, |(_, route)| route)
    }

    /// §5.6：恢复因回合失败而暂停的排队发送；若会话当前空闲则立刻弹出队首发出
    /// （队首正被编辑时不发，等编辑结束）。返回实际去向。
    pub fn resume_queue(self: &Arc<Self>, id: &AgentSessionId) -> SubmissionRoute {
        self.mutate_queue(id, |st| {
            st.queue_paused = false;
            let is_idle = matches!(st.status, AgentRunStatus::Idle | AgentRunStatus::Detached);
            let next = if is_idle { st.take_next_queued() } else { None };
            ((), next)
        })
        .map_or(SubmissionRoute::Dropped, |(_, route)| route)
    }

    /// §5.6：保存按会话输入框草稿（内存即时生效 + 写线程落 `agent_drafts`）。
    pub fn save_draft(&self, id: &AgentSessionId, draft: ComposerDraft) {
        if draft.is_empty() {
            self.clear_draft(id);
            return;
        }
        self.drafts.write().insert(id.clone(), draft.clone());
        self.persist.save_draft(id.clone(), draft);
    }

    /// §5.6：读取指定会话草稿（优先内存缓存，缺失时查 SQLite）。
    /// 这个会话的草稿最近一次没能落盘（R1#48，输入框显示「草稿未保存」图标；之后存成功即复位）。
    pub fn draft_unsaved(&self, id: &AgentSessionId) -> bool {
        self.persist.draft_unsaved(id)
    }

    pub fn load_draft(&self, id: &AgentSessionId) -> Option<ComposerDraft> {
        if let Some(cached) = self.drafts.read().get(id).cloned() {
            return (!cached.is_empty()).then_some(cached);
        }
        let loaded = self.db.load_draft(id).ok().flatten()?;
        self.drafts.write().insert(id.clone(), loaded.clone());
        Some(loaded)
    }

    /// §5.6：清除指定会话草稿。
    pub fn clear_draft(&self, id: &AgentSessionId) {
        self.drafts.write().remove(id);
        self.persist.delete_draft(id.clone());
    }

    /// 读取指定回合的 unified diff 文本（优先 Codex 原生补丁，否则比对隐式 Git Checkpoint）。
    pub fn turn_unified_diff(&self, id: &AgentSessionId, turn_seq: u64) -> Result<String> {
        let slot = self
            .sessions
            .read()
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow!("会话不存在"))?;
        let st = slot.state.read();
        let turn = st
            .turns
            .iter()
            .find(|t| t.seq == turn_seq)
            .ok_or_else(|| anyhow!("回合不存在"))?;
        match &turn.turn_diff {
            Some(TurnDiffRef::UnifiedPatch { patch }) => Ok(patch.clone()),
            Some(TurnDiffRef::GitCheckpoint {
                before_tree,
                after_tree: Some(after),
                ..
            }) => mt_project::git::diff_checkpoint_trees(
                &checkpoint_dir(&st.turns, turn_seq, &st.cwd),
                before_tree,
                after,
            ),
            _ => Ok(String::new()),
        }
    }

    /// §5.1：向上加载更早一页历史回合（默认每页约 200 行预算）并前置合并进会话状态。
    pub fn load_older_turns(&self, id: &AgentSessionId, row_budget: usize) -> Result<TurnsPage> {
        let slot = self
            .sessions
            .read()
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow!("会话不存在"))?;
        let earliest_seq = slot.state.read().turns.first().map(|t| t.seq);
        let page = self.db.load_turns_page(id, earliest_seq, row_budget)?;
        if !page.turns.is_empty() || slot.state.read().has_older_turns != page.has_more {
            let mut st = slot.state.write();
            if !page.turns.is_empty() {
                let existing_seqs: HashSet<u64> = st.turns.iter().map(|t| t.seq).collect();
                let mut merged: Vec<_> = page
                    .turns
                    .iter()
                    .filter(|t| !existing_seqs.contains(&t.seq))
                    .cloned()
                    .collect();
                merged.extend(std::mem::take(&mut st.turns));
                st.turns = merged;
            }
            st.has_older_turns = page.has_more;
            slot.bump_revision();
        }
        Ok(page)
    }

    /// 消息导航 rail 的全史大纲（R5#3）：已加载窗口之前各回合的用户消息（老的在前）。没有更早
    /// 历史时为空。读库，调用方放后台线程。
    pub fn rail_outline(&self, id: &AgentSessionId) -> Result<Vec<RailOutlineEntry>> {
        let slot = self
            .sessions
            .read()
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow!("会话不存在"))?;
        let (has_older, earliest) = {
            let st = slot.state.read();
            (st.has_older_turns, st.turns.first().map(|t| t.seq))
        };
        match (has_older, earliest) {
            (true, Some(before)) => self.db.user_message_outline(id, before),
            _ => Ok(Vec::new()),
        }
    }

    /// 只读的历史窗口（R5#30，orca `useStructuredAgentSessionHistoryWindow.open`）：以 `end_seq`（含）
    /// 结尾的一页回合，**不并进**会话状态，实时尾部照常在后面读。读库，调用方放后台线程。
    pub fn history_window(
        &self,
        id: &AgentSessionId,
        end_seq: u64,
        row_budget: usize,
    ) -> Result<TurnsPage> {
        self.db.load_history_window(id, end_seq, row_budget)
    }

    /// 历史窗口里往前翻一页（`before_seq` 之前，只读，不并进会话状态）。
    pub fn history_window_older(
        &self,
        id: &AgentSessionId,
        before_seq: u64,
        row_budget: usize,
    ) -> Result<TurnsPage> {
        self.db.load_turns_page(id, Some(before_seq), row_budget)
    }

    /// 整段历史查找（R5#30，orca `agentSession.find`）：库里各条已落定、查找能看到的消息各有几处
    /// 命中。`needle` 是 `fold_query` 的结果。读库，调用方放后台线程。
    pub fn find_history(&self, id: &AgentSessionId, needle: &str) -> Result<Vec<HistoryFindEntry>> {
        self.db.find_history(id, needle)
    }

    /// P0-6：校验同 Git 仓库工作区下是否存在其他活跃中的 GUI 会话（防止并发改文件时误回滚）。
    fn ensure_no_concurrent_active_session_in_same_repo(
        &self,
        target_id: &AgentSessionId,
        target_cwd: &Path,
    ) -> Result<()> {
        let target_root = mt_project::git::git_workdir_root(target_cwd).unwrap_or_else(|| {
            mt_core::path::canonicalize(target_cwd).unwrap_or_else(|_| target_cwd.to_path_buf())
        });
        let sessions = self.sessions.read();
        for (other_id, other_slot) in sessions.iter() {
            if other_id == target_id {
                continue;
            }
            let ost = other_slot.state.read();
            let active = matches!(
                ost.status,
                AgentRunStatus::Working | AgentRunStatus::Stopping | AgentRunStatus::Connecting
            ) || ost.needs_attention();
            if !active {
                continue;
            }
            let other_root = mt_project::git::git_workdir_root(&ost.cwd).unwrap_or_else(|| {
                mt_core::path::canonicalize(&ost.cwd).unwrap_or_else(|_| ost.cwd.clone())
            });
            if other_root == target_root {
                anyhow::bail!(
                    "{}",
                    mt_i18n::tr!("agentSession", "rewindBlockedByRunning", title = ost.title)
                );
            }
        }
        Ok(())
    }

    /// 回滚工作区至某回合执行前的隐式 Checkpoint（P0-6 安全路径：保护暂存区、大文件与范围外的文件）。
    pub fn rewind_turn(&self, id: &AgentSessionId, turn_seq: u64) -> Result<usize> {
        let slot = self
            .sessions
            .read()
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow!("会话不存在"))?;
        let (cwd, tail_turns) = {
            let st = slot.state.read();
            let tail = turns_from(&st.turns, turn_seq);
            (checkpoint_dir(&tail, turn_seq, &st.cwd), tail)
        };
        self.ensure_no_concurrent_active_session_in_same_repo(id, &cwd)?;
        let plan = rollback_plan(&cwd, &tail_turns, turn_seq)?;
        mt_project::git::restore_checkpoint_safe(&cwd, &plan.entries, &plan.skipped_large_files)
    }

    /// §5.2「回到此处（Rewind）」：
    /// 1. 提取目标回合的用户消息原文与附件以便回填输入框；
    /// 2. 可选按 P0-6 安全策略回滚工作区文件（检查同目录并发会话、不改暂存区、不覆盖大文件、
    ///    只动被丢弃各回合实际改过的路径）；
    /// 3. 截断目标回合及之后的全部对话（库里只删这一段，更早的历史不动），脱离旧底层进程，
    ///    并留下续接意图 [`PendingRewind`]：下次连接时从保留下来的最后一个回合 fork 出新的 CLI 会话，
    ///    agent 的上下文与界面上保留的对话一致；驱动做不到时开新上下文并经 `context_reset` 告知 UI。
    ///
    /// 含同步 git 操作，调用方（GUI）须放到后台线程执行。
    pub fn rewind_to_turn(
        self: &Arc<Self>,
        id: &AgentSessionId,
        turn_seq: u64,
        restore_files: bool,
    ) -> Result<RewindResult> {
        let slot = self
            .sessions
            .read()
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow!("会话不存在"))?;

        let (
            cwd,
            driver,
            restored_text,
            restored_attachments,
            restored_reply_to,
            tail_turns,
            kept_last,
            has_older,
        ) = {
            let st = slot.state.read();
            if matches!(
                st.status,
                AgentRunStatus::Working | AgentRunStatus::Stopping
            ) {
                anyhow::bail!("请先停止当前正在运行的回合再执行回退");
            }
            let turn = st
                .turns
                .iter()
                .find(|t| t.seq == turn_seq)
                .ok_or_else(|| anyhow!("目标回合不存在"))?;
            let (text, attachments, reply_to) = turn
                .items
                .iter()
                .find_map(|it| match it {
                    TimelineItem::UserMessage {
                        text,
                        attachments,
                        reply_to,
                        ..
                    } => Some((text.clone(), attachments.clone(), reply_to.clone())),
                    _ => None,
                })
                .unwrap_or_default();
            let kept_last = st.turns.iter().rev().find(|t| t.seq < turn_seq).cloned();
            (
                // 文件回滚在目标回合拍照的那棵工作树上做（会话中途可能进过 worktree）
                checkpoint_dir(&st.turns, turn_seq, &st.cwd),
                st.driver,
                text,
                attachments,
                reply_to,
                turns_from(&st.turns, turn_seq),
                kept_last,
                st.has_older_turns,
            )
        };

        // 截断点之前的回合一个都没载入内存（分页）时，从库里补载截断点前的一页：既要拿到续接锚点，
        // 也要让内存里留有回合——否则下一回合会从 seq 1 重新编号，覆盖库里的旧回合。
        let backfill = if kept_last.is_none() && has_older {
            Some(
                self.db
                    .load_turns_page(id, Some(turn_seq), REWIND_BACKFILL_ROWS)?,
            )
        } else {
            None
        };
        let kept_last =
            kept_last.or_else(|| backfill.as_ref().and_then(|p| p.turns.last().cloned()));

        let mut restored_files_count = 0usize;
        if restore_files {
            self.ensure_no_concurrent_active_session_in_same_repo(id, &cwd)?;
            let plan = rollback_plan(&cwd, &tail_turns, turn_seq)?;
            restored_files_count = mt_project::git::restore_checkpoint_safe(
                &cwd,
                &plan.entries,
                &plan.skipped_large_files,
            )?;
        }

        let pending = PendingRewind::after_truncation(driver, kept_last.as_ref());
        let context_reset = pending.loses_kept_context(kept_last.is_some());

        // 截断时间线、重置交互与队列，把驱动会话设为 Detached，下次发送按续接意图重新连接
        let (project_id, patch) = {
            let mut st = slot.state.write();
            st.turns.retain(|t| t.seq < turn_seq);
            if st.turns.is_empty()
                && let Some(page) = backfill
            {
                st.turns = page.turns;
                st.has_older_turns = page.has_more;
            }
            st.pending_interactions.clear();
            st.queued_prompts.clear();
            st.queue_paused = false;
            st.queue_edit_hold = None;
            st.queue_drain_blocked = false;
            st.rate_limit_banner = None;
            st.rate_limit_retry = None;
            st.compacting = false;
            st.usage.clear_context(false);
            st.last_error = None;
            st.status = AgentRunStatus::Detached;
            st.pending_rewind = Some(pending);
            st.updated_at_ms = chrono::Utc::now().timestamp_millis();
            slot.bump_revision();
            let patch = (!slot.ephemeral)
                .then(|| ThreadWritePatch::truncate_from(&st, turn_seq, true, slot.tab_order));
            (st.project_id.clone(), patch)
        };
        *slot.active_checkpoint.write() = None;

        self.spawn_detach_driver(Arc::clone(&slot), false);

        if let Some(patch) = patch {
            self.persist.enqueue(patch, true);
        }
        self.emit_structural(id, &project_id, None);

        Ok(RewindResult {
            restored_text,
            restored_attachments,
            restored_reply_to,
            restored_files_count,
            context_reset,
        })
    }

    /// 触发 Codex 重新登录流程（遇到 `unauthorized` 时由 UI 按钮调用）。
    pub fn trigger_codex_login(self: &Arc<Self>, id: &AgentSessionId) {
        let mgr = Arc::clone(self);
        let sid = id.clone();
        self.runtime.spawn(async move {
            let Some(slot) = mgr.sessions.read().get(&sid).cloned() else {
                return;
            };
            let cwd = slot.state.read().cwd.clone();
            match mgr.codex_pool.start_login(&cwd).await {
                Ok(val) => {
                    let url = val
                        .get("authUrl")
                        .or_else(|| val.get("url"))
                        .and_then(|v| v.as_str())
                        .map(|u| mt_i18n::tr!("agentSession", "noticeCodexLoginUrl", url = u))
                        .unwrap_or_else(|| {
                            mt_i18n::t("agentSession", "noticeCodexLoginStarted").to_string()
                        });
                    mgr.apply_driver_event(
                        &sid,
                        DriverEvent::Notice {
                            level: NoticeLevel::Info,
                            text: url,
                        },
                    );
                }
                Err(err) => {
                    mgr.apply_driver_event(
                        &sid,
                        DriverEvent::Notice {
                            level: NoticeLevel::Error,
                            text: mt_i18n::tr!(
                                "agentSession",
                                "noticeCodexLoginFailed",
                                err = format!("{err:#}")
                            ),
                        },
                    );
                }
            }
        });
    }

    /// 多个会话共用的 agent 进程（`key`，目前只有 agy，见 [`crate::ssh_activity::AGY_SHARED_KEY`]）
    /// 上的一次 SSH 调用该记到哪个 GUI 会话：候选是连着这个进程的全部会话，按它们最后一个回合
    /// 此刻在跑的工具判（口径见 `mt_app_core::ssh_activity::route`）。判不出来返回 `None`。
    pub fn route_shared_ssh_call(
        &self,
        key: &str,
        info: &crate::ssh_activity::wire::StartInfo,
    ) -> Option<AgentSessionId> {
        use crate::ssh_activity::route::{RouteCandidate, pick_session};
        if key != crate::ssh_activity::AGY_SHARED_KEY {
            return None;
        }
        let candidates: Vec<RouteCandidate<AgentSessionId>> = self
            .sessions
            .read()
            .values()
            .filter_map(|slot| {
                let st = slot.state.read();
                (st.driver == AgentDriverKind::AgyAcp && st.status != AgentRunStatus::Detached)
                    .then(|| RouteCandidate::from_last_turn(st.id.clone(), st.turns.last()))
            })
            .collect();
        pick_session(&candidates, info)
    }

    /// 关闭一个 GUI 会话页签（中止进行中的回合、停止活动进程并标记 `is_open_tab = false`，历史快照保留）。
    ///
    /// 回合还在跑（或卡在审批 / 提问上）时先让驱动中断它：Codex / Antigravity 是共享进程，
    /// 只退订不中断的话回合会在后台继续改文件；Claude 只关 stdin 也会先把当前回合跑完。
    pub fn close_tab(self: &Arc<Self>, id: &AgentSessionId) {
        let removed = self.sessions.write().remove(id);
        self.persist.set_tab_open(id.clone(), false);
        self.codex_unread_suggestion_turns.lock().remove(id);
        // SSH 交互抄送地址作废：之后还有 CLI 拿着它连上来一律断开（已在跑的那次不受影响）
        crate::ssh_activity::forget_agent(id.as_str());
        let Some(slot) = removed else {
            return;
        };
        let (project_id, cwd, busy) = {
            let st = slot.state.read();
            let busy = matches!(
                st.status,
                AgentRunStatus::Working | AgentRunStatus::Stopping | AgentRunStatus::Connecting
            ) || st.needs_attention();
            (st.project_id.clone(), st.cwd.clone(), busy)
        };
        let cleanup = (!slot.ephemeral).then(|| (cwd, id.as_str().to_string()));
        let detach = self.detach_driver(slot, busy);
        let ns = self.checkpoint_ns.clone();
        self.runtime.spawn(async move {
            detach.await;
            if let Some((cwd, sid)) = cleanup {
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = mt_project::git::cleanup_session_checkpoints(&cwd, &ns, &sid);
                })
                .await;
            }
        });
        self.emit_structural(id, &project_id, None);
    }

    /// 在后台脱离并关闭会话的底层驱动句柄。
    fn spawn_detach_driver(&self, slot: Arc<SessionSlot>, interrupt_first: bool) {
        let fut = self.detach_driver(slot, interrupt_first);
        self.runtime.spawn(fut);
    }

    /// 脱离并关闭会话的底层驱动句柄：Codex 退订线程、Antigravity 关闭会话、Claude 关闭进程。
    /// `interrupt_first`：先让驱动中断进行中的回合（最多等 [`CLOSE_INTERRUPT_TIMEOUT`]）。
    fn detach_driver(
        &self,
        slot: Arc<SessionSlot>,
        interrupt_first: bool,
    ) -> impl std::future::Future<Output = ()> + Send + 'static {
        if let Some(abort) = slot.pump_abort.lock().take() {
            abort.abort();
        }
        // 能当场拿到锁就当场摘下句柄：后台收尾任务晚于下一次 `ensure_connected` 执行时，
        // 既不能让新连接误用旧进程（跳过「回到此处」的 fork），也不能反过来把新装上的句柄关掉。
        let taken = slot
            .driver_handle
            .try_lock()
            .ok()
            .map(|mut guard| std::mem::replace(&mut *guard, ActiveDriverHandle::None));
        let codex_pool = Arc::clone(&self.codex_pool);
        let agy_pool = Arc::clone(&self.agy_pool);
        async move {
            let (cwd, turn_id) = {
                let st = slot.state.read();
                (st.cwd.clone(), st.turns.last().map(|t| t.id.clone()))
            };
            let handle = match taken {
                Some(handle) => handle,
                None => {
                    let mut guard = slot.driver_handle.lock().await;
                    std::mem::replace(&mut *guard, ActiveDriverHandle::None)
                }
            };
            if interrupt_first {
                let interrupted = tokio::time::timeout(CLOSE_INTERRUPT_TIMEOUT, async {
                    match &handle {
                        ActiveDriverHandle::Codex { thread_id } => {
                            match turn_id.as_deref().filter(|t| !t.starts_with("optimistic-")) {
                                Some(tid) => codex_pool.interrupt_turn(&cwd, thread_id, tid).await,
                                None => Ok(()),
                            }
                        }
                        ActiveDriverHandle::Claude(proc_arc) => proc_arc.interrupt().await,
                        ActiveDriverHandle::Agy { session_id } => {
                            agy_pool.cancel_turn(&cwd, session_id).await
                        }
                        ActiveDriverHandle::Pi(process) => process.interrupt().await,
                        ActiveDriverHandle::None => Ok(()),
                    }
                })
                .await;
                match interrupted {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => tracing::warn!(error = %err, "关闭页签时中断回合失败"),
                    Err(_) => tracing::warn!("关闭页签时中断回合超时"),
                }
            }
            match handle {
                ActiveDriverHandle::Codex { thread_id } => {
                    codex_pool.detach_thread(&thread_id).await;
                }
                ActiveDriverHandle::Claude(proc_arc) => {
                    proc_arc.shutdown().await;
                }
                ActiveDriverHandle::Agy { session_id } => {
                    agy_pool.detach_session(&session_id).await;
                }
                ActiveDriverHandle::Pi(process) => {
                    process.shutdown().await;
                }
                ActiveDriverHandle::None => {}
            }
        }
    }

    /// 项目被删除时一并回收其 GUI 会话与持久化行。
    pub fn remove_project_sessions(self: &Arc<Self>, project_id: &str) {
        let ids: Vec<AgentSessionId> = self
            .sessions
            .read()
            .values()
            .filter_map(|slot| {
                let st = slot.state.read();
                (st.project_id == project_id).then(|| st.id.clone())
            })
            .collect();
        for id in ids {
            self.close_tab(&id);
        }
        self.persist.delete_project(project_id.to_string());
    }

    /// 应用退出时优雅关闭全部 Claude / pi 子进程与共享 Codex / Agy 池，并刷盘待写补丁。
    pub fn shutdown_all(&self) {
        let slots: Vec<Arc<SessionSlot>> = self.sessions.write().drain().map(|(_, s)| s).collect();
        let codex_pool = Arc::clone(&self.codex_pool);
        let agy_pool = Arc::clone(&self.agy_pool);
        self.runtime.block_on(async move {
            for slot in slots {
                if let Some(abort) = slot.pump_abort.lock().take() {
                    abort.abort();
                }
                let mut guard = slot.driver_handle.lock().await;
                match std::mem::replace(&mut *guard, ActiveDriverHandle::None) {
                    ActiveDriverHandle::Claude(proc_arc) => proc_arc.shutdown().await,
                    ActiveDriverHandle::Pi(process) => process.shutdown().await,
                    _ => {}
                }
            }
            codex_pool.shutdown().await;
            agy_pool.shutdown().await;
        });
        self.persist.shutdown();
    }

    /// 确保目标会话底层驱动已连接就绪（冷态自动拉起并握手）。
    pub async fn ensure_connected(self: &Arc<Self>, id: &AgentSessionId) -> Result<()> {
        let slot = self
            .sessions
            .read()
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow!("会话不存在: {id}"))?;

        let mut handle_guard = slot.driver_handle.lock().await;
        // 连接途中用户换了工作目录（见 `change_workspace`）：连上的那个属于旧目录，丢掉
        let epoch = slot.workspace_epoch.load(Ordering::Acquire);
        match &*handle_guard {
            ActiveDriverHandle::Claude(p) if p.is_alive() => return Ok(()),
            ActiveDriverHandle::Pi(p) if p.is_alive() => return Ok(()),
            ActiveDriverHandle::Codex { .. } | ActiveDriverHandle::Agy { .. }
                if slot.state.read().status != AgentRunStatus::Detached =>
            {
                return Ok(());
            }
            _ => {}
        }

        let (driver, cwd, resume_id, model, effort, mode, pending_rewind) = {
            let st = slot.state.read();
            (
                st.driver,
                st.cwd.clone(),
                st.cli_session_id.clone(),
                st.model.clone(),
                st.reasoning_effort.clone(),
                st.permission_mode,
                st.pending_rewind.clone(),
            )
        };
        // 中途选了完全访问却没切进去（见 `SessionSlot::full_access_on_launch`）：这次以完全访问启动
        let mode = if slot.full_access_on_launch.swap(false, Ordering::AcqRel)
            && driver == AgentDriverKind::ClaudeStream
            && mode != PermissionMode::Plan
        {
            PermissionMode::FullAccess
        } else {
            mode
        };
        let pending_fork = {
            let mut pf = slot.pending_fork.write();
            let v = *pf;
            *pf = false;
            v
        };
        // 「Fork from this response」分叉出的会话第一次连接：从源会话的 CLI 会话复制
        let forking_from_source = matches!(
            &pending_rewind,
            Some(PendingRewind::Fork {
                source_cli_session_id: Some(_),
                ..
            })
        );
        // 「回到此处」留下的续接意图优先：fork 到截断点，或开全新上下文。
        // 意图在拿到新的 CLI 会话 id 时才清掉（见 reducer 的 `adopt_cli_session_id`）。
        let (resume_id, fork, fork_at) = match pending_rewind {
            None => (resume_id, pending_fork, None),
            Some(PendingRewind::Fresh) => (None, false, None),
            // 「Fork from this response」分叉出的会话自己还没有 CLI id，从源会话的 CLI 会话 fork
            Some(PendingRewind::Fork {
                anchor,
                source_cli_session_id,
            }) => match source_cli_session_id.or(resume_id) {
                Some(rid) => (Some(rid), true, Some(anchor)),
                None => (None, false, None),
            },
        };

        self.apply_driver_event(id, DriverEvent::Connecting);

        let (drv_tx, mut drv_rx) = mpsc::unbounded_channel::<DriverEvent>();

        // 启动单会话事件泵：先收第一条，再 try_recv 取尽积压批量合并归约（P0-5）
        let mgr = Arc::clone(self);
        let pump_sid = id.clone();
        let pump_handle = self.runtime.spawn(async move {
            while let Some(first) = drv_rx.recv().await {
                let mut batch = Vec::with_capacity(16);
                batch.push(first);
                while batch.len() < 512 {
                    match drv_rx.try_recv() {
                        Ok(ev) => batch.push(ev),
                        Err(_) => break,
                    }
                }
                mgr.apply_driver_events_batch(&pump_sid, batch);
            }
        });
        if let Some(old_abort) = slot.pump_abort.lock().replace(pump_handle.abort_handle()) {
            old_abort.abort();
        }

        // 本会话的 SSH 交互抄送地址（会话活着期间不变；agy 走进程级共享地址，见 `ssh_activity`）
        let ssh_feed = (driver != AgentDriverKind::AgyAcp)
            .then(|| crate::ssh_activity::agent_feed_value(id.as_str()))
            .flatten();
        let attached = self
            .attach_driver(
                driver,
                slot.ephemeral,
                &cwd,
                resume_id.as_deref(),
                fork,
                fork_at.as_deref(),
                model.as_deref(),
                effort.as_deref(),
                mode,
                ssh_feed.as_deref(),
                drv_tx.clone(),
            )
            .await;
        if slot.workspace_epoch.load(Ordering::Acquire) != epoch {
            // 旧目录里起的：不装上、握手事件也不归约（会话已在新目录待连）
            if let Ok((stale, _)) = attached {
                self.close_stale_handle(stale).await;
            }
            return Ok(());
        }
        let (handle, post_events, fallback_notice) = match attached {
            Ok((handle, events)) => (handle, events, None),
            // 从截断点 fork 失败（锚点已失效、CLI 不支持等）：退回全新上下文，并在时间线里说清楚
            Err(err) if fork_at.is_some() => {
                tracing::warn!(session = %id, error = %format!("{err:#}"), "从截断点续接失败，改开新上下文");
                let fresh = self
                    .attach_driver(
                        driver,
                        slot.ephemeral,
                        &cwd,
                        None,
                        false,
                        None,
                        model.as_deref(),
                        effort.as_deref(),
                        mode,
                        ssh_feed.as_deref(),
                        drv_tx.clone(),
                    )
                    .await;
                let (handle, events) = match fresh {
                    Ok(attached) => attached,
                    Err(err) => {
                        self.settle_connect_failure(id, &err);
                        return Err(err);
                    }
                };
                let notice = if forking_from_source {
                    // 分叉会话退回 portable：不再重试 native 分叉，第一条消息把继承的历史交过去
                    let patch = {
                        let mut st = slot.state.write();
                        st.pending_rewind = None;
                        if let Some(origin) = st.forked_from.as_mut() {
                            origin.portable = true;
                            origin.owes_history = true;
                        }
                        (!slot.ephemeral)
                            .then(|| ThreadWritePatch::meta_only(&st, true, slot.tab_order))
                    };
                    if let Some(patch) = patch {
                        self.persist.enqueue(patch, true);
                    }
                    mt_i18n::tr!(
                        "agentSession",
                        "noticeForkFallbackPortable",
                        agent = driver.label(),
                        err = format!("{err:#}")
                    )
                } else {
                    mt_i18n::tr!(
                        "agentSession",
                        "noticeRewindFallbackFresh",
                        agent = driver.label(),
                        err = format!("{err:#}")
                    )
                };
                (handle, events, Some(notice))
            }
            Err(err) => {
                self.settle_connect_failure(id, &err);
                return Err(err);
            }
        };
        drop(drv_tx);
        // 提示建议（R1#42，orca `readyClaudePromptSuggestionPause`）：initialize 已答复，按「要不要」
        // 同步一次暂停 —— 没人在看的会话在第一条消息（含移动端写穿、队列冲刷）之前就停住
        if let ActiveDriverHandle::Claude(process) = &handle {
            let process = Arc::clone(process);
            process
                .sync_prompt_suggestions_paused(|| self.prompt_suggestions_wanted(id))
                .await;
        }
        *handle_guard = handle;
        drop(handle_guard);

        for ev in post_events {
            self.apply_driver_event(id, ev);
        }
        if let Some(text) = fallback_notice {
            self.apply_driver_event(
                id,
                DriverEvent::Notice {
                    level: NoticeLevel::Warning,
                    text,
                },
            );
        }

        Ok(())
    }

    /// 关掉一个没装上的驱动句柄（连接途中工作目录换了，见 `ensure_connected`）。
    async fn close_stale_handle(&self, handle: ActiveDriverHandle) {
        match handle {
            ActiveDriverHandle::Codex { thread_id } => {
                self.codex_pool.detach_thread(&thread_id).await;
            }
            ActiveDriverHandle::Claude(process) => process.shutdown().await,
            ActiveDriverHandle::Agy { session_id } => {
                self.agy_pool.detach_session(&session_id).await;
            }
            ActiveDriverHandle::Pi(process) => process.shutdown().await,
            ActiveDriverHandle::None => {}
        }
    }

    /// 发首条消息前换工作目录（输入框底部的工作目录芯片选了项目块里的另一个 worktree）。
    ///
    /// 只在会话还没开始时允许（[`AgentThreadState::workspace_switchable`]）：CLI 会话按工作
    /// 目录记账（Claude 的 transcript 在 `~/.claude/projects/<编码目录>/`），开聊后再换，续接会
    /// 找不到原会话。新建时预热连上的驱动是在旧目录里起的：摘掉，原来连着就在新目录重新热连；
    /// 预热拿到的 CLI 会话 id（Codex 线程 / pi 会话）属于旧目录，一并作废。会话仍归原项目
    /// （`project_id` 不变）—— 页签不搬家，worktree 项目那边按目录「关联」显示它。
    pub fn change_workspace(
        self: &Arc<Self>,
        id: &AgentSessionId,
        cwd: PathBuf,
        worktree_branch: Option<String>,
    ) -> Result<()> {
        let slot = self
            .sessions
            .read()
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow!("会话不存在"))?;
        let (project_id, was_live, patch) = {
            let mut st = slot.state.write();
            if !st.workspace_switchable() {
                anyhow::bail!("{}", mt_i18n::t("agentSession", "workspaceLocked"));
            }
            if st.cwd == cwd && st.worktree_branch == worktree_branch {
                return Ok(());
            }
            let was_live = !matches!(st.status, AgentRunStatus::Detached | AgentRunStatus::Error);
            st.cwd = cwd;
            st.worktree_branch = worktree_branch;
            st.cli_session_id = None;
            st.status = AgentRunStatus::Detached;
            st.last_error = None;
            st.updated_at_ms = chrono::Utc::now().timestamp_millis();
            let patch =
                (!slot.ephemeral).then(|| ThreadWritePatch::meta_only(&st, true, slot.tab_order));
            (st.project_id.clone(), was_live, patch)
        };
        slot.workspace_epoch.fetch_add(1, Ordering::AcqRel);
        slot.bump_revision();
        if let Some(patch) = patch {
            self.persist.enqueue(patch, true);
        }
        let detach = self.detach_driver(Arc::clone(&slot), false);
        let mgr = Arc::clone(self);
        let sid = id.clone();
        self.runtime.spawn(async move {
            detach.await;
            if was_live && let Err(err) = mgr.ensure_connected(&sid).await {
                mgr.apply_driver_event(
                    &sid,
                    DriverEvent::Notice {
                        level: NoticeLevel::Error,
                        text: mt_i18n::tr!(
                            "agentSession",
                            "noticeConnectFailed",
                            err = format!("{err:#}")
                        ),
                    },
                );
            }
        });
        self.emit_structural(id, &project_id, None);
        self.refresh_skills(id);
        Ok(())
    }

    /// 拉起 / 握手失败：把会话从「连接中」收回来（错误态），不然它会一直转圈、连接中排进队的
    /// 消息也一直排着。怎么告诉用户由调用方决定。
    fn settle_connect_failure(self: &Arc<Self>, id: &AgentSessionId, err: &anyhow::Error) {
        self.apply_driver_event(
            id,
            DriverEvent::ConnectFailed {
                message: format!("{err:#}"),
            },
        );
    }

    /// 后台连接（新建 / 续接 / 分叉会话的热连，连接失败通知上的「重试」）：连不上就在时间线里
    /// 放一条带「重试」的「连接失败」通知（orca 启动失败提示「Chat could not be started.」+ Retry）。
    pub fn connect_in_background(self: &Arc<Self>, id: &AgentSessionId) {
        let mgr = Arc::clone(self);
        let sid = id.clone();
        self.runtime.spawn(async move {
            if let Err(err) = mgr.ensure_connected(&sid).await {
                mgr.apply_driver_event(
                    &sid,
                    DriverEvent::Notice {
                        level: NoticeLevel::Error,
                        text: mt_i18n::tr!(
                            "agentSession",
                            "noticeConnectFailed",
                            err = format!("{err:#}")
                        ),
                    },
                );
            }
        });
    }

    /// 按驱动种类连接底层会话，返回驱动句柄与连上后要归约的事件（历史回灌、`Initialized`）。
    ///
    /// `ssh_feed`：本会话的 SSH 交互抄送地址。Claude / pi 注入进程环境，Codex 按线程经 `config`
    /// 注入；agy 不用它（进程级共享地址在拉起 `agy acp` 时注入，见 `agy` 模块）。
    #[allow(clippy::too_many_arguments)]
    async fn attach_driver(
        &self,
        driver: AgentDriverKind,
        ephemeral: bool,
        cwd: &Path,
        resume_id: Option<&str>,
        fork: bool,
        fork_at: Option<&str>,
        model: Option<&str>,
        effort: Option<&str>,
        mode: PermissionMode,
        ssh_feed: Option<&str>,
        drv_tx: mpsc::UnboundedSender<DriverEvent>,
    ) -> Result<(ActiveDriverHandle, Vec<DriverEvent>)> {
        match driver {
            AgentDriverKind::CodexAppServer => {
                let res = self
                    .codex_pool
                    .attach_thread(
                        cwd, resume_id, fork, fork_at, model, mode, ephemeral, ssh_feed, drv_tx,
                    )
                    .await
                    .context("连接 Codex app-server 失败")?;
                let mut events = Vec::with_capacity(2);
                if !res.history_turns.is_empty() {
                    events.push(DriverEvent::HistoryLoaded {
                        cli_session_id: res.thread_id.clone(),
                        turns: res.history_turns,
                    });
                }
                // 新线程：`thread/start` 回报的是 config.toml 的默认强度，会话自己带了强度（新会话
                // 沿用的上次配置）时以会话的为准 —— Codex 的强度本来就是逐回合 `turn/start.effort` 下发的
                let effort = match resume_id {
                    None => codex_start_effort(effort, res.effort),
                    Some(_) => res.effort,
                };
                events.push(DriverEvent::Initialized {
                    cli_session_id: Some(res.thread_id.clone()),
                    model: res.model,
                    effort,
                    permission_mode: res.permission_mode,
                    models: res.models,
                    efforts: Vec::new(),
                    commands: res.commands,
                    skills: res.skills,
                });
                if let Some(quota) = res.quota {
                    events.push(DriverEvent::SubscriptionQuotaUpdated(quota));
                }
                Ok((
                    ActiveDriverHandle::Codex {
                        thread_id: res.thread_id,
                    },
                    events,
                ))
            }
            AgentDriverKind::ClaudeStream => {
                let claude_bin = self.binaries.read().claude_path.clone();
                let res = ClaudeSessionProcess::spawn_and_initialize(
                    claude_bin.as_deref(),
                    cwd,
                    resume_id,
                    fork,
                    fork_at,
                    model,
                    effort,
                    mode,
                    self.prompt_suggestions_enabled(),
                    ssh_feed,
                    drv_tx,
                )
                .await
                .context("启动 Claude Code 失败")?;
                // fork 出的新会话 id 要等第一条消息的 `system/init` 才回报：fork 时这里不报 id，
                // 免得把源会话的 id 当成自己的（「Fork from this response」的新会话会因此清掉续接
                // 意图，进程没发消息就退出时下次直接续上源会话）；不 fork 时沿用续接源的 id
                let events = vec![DriverEvent::Initialized {
                    cli_session_id: (!fork).then(|| resume_id.map(String::from)).flatten(),
                    model: None,
                    effort: None,
                    permission_mode: res.permission_mode,
                    models: res.models,
                    efforts: Vec::new(),
                    commands: res.commands,
                    skills: res.skills,
                }];
                Ok((ActiveDriverHandle::Claude(res.process), events))
            }
            AgentDriverKind::AgyAcp => {
                let res = self
                    .agy_pool
                    .attach_session(cwd, resume_id, fork, model, effort, mode, drv_tx)
                    .await
                    .context("连接 Antigravity (agy acp) 失败")?;
                let mut events = vec![DriverEvent::Initialized {
                    cli_session_id: Some(res.session_id.clone()),
                    model: res.model,
                    effort: res.effort,
                    permission_mode: res.permission_mode,
                    models: res.models,
                    efforts: res.efforts,
                    commands: res.commands,
                    skills: res.skills,
                }];
                if let Some(quota) = res.quota {
                    events.push(DriverEvent::SubscriptionQuotaUpdated(quota));
                }
                // `agy acp` 握手不带订阅额度，后台异步调一次 `agy usage --json`
                let agy_pool = Arc::clone(&self.agy_pool);
                let quota_cwd = cwd.to_path_buf();
                self.runtime.spawn(async move {
                    agy_pool.refresh_quota(&quota_cwd, 5_000).await;
                });
                Ok((
                    ActiveDriverHandle::Agy {
                        session_id: res.session_id,
                    },
                    events,
                ))
            }
            AgentDriverKind::PiRpc => {
                let pi_bin = self.binaries.read().pi_path.clone();
                // 续接 / 分叉按会话 id 在本项目的会话目录里找到会话文件（不传 `--session <id>`，
                // 见 `pi` 模块注释第 7 条）；找不到就开新上下文并在时间线里说一声
                let session_file = match resume_id.filter(|id| !id.trim().is_empty()) {
                    Some(rid) => {
                        let project = cwd.to_string_lossy().into_owned();
                        let rid = rid.to_string();
                        tokio::task::spawn_blocking(move || {
                            mt_ai::sessions::find_pi_session_file(&project, &rid)
                        })
                        .await
                        .ok()
                        .flatten()
                    }
                    None => None,
                };
                let missing =
                    resume_id.is_some_and(|id| !id.trim().is_empty()) && session_file.is_none();
                let source = match (&session_file, fork, ephemeral) {
                    (Some(file), true, _) => PiSessionSource::Fork(file),
                    (Some(file), false, _) => PiSessionSource::Resume(file),
                    (None, _, true) => PiSessionSource::Ephemeral,
                    (None, _, false) => PiSessionSource::Fresh,
                };
                let res = PiSessionProcess::spawn_and_initialize(
                    pi_bin.as_deref(),
                    cwd,
                    source,
                    model,
                    effort,
                    ssh_feed,
                    drv_tx,
                )
                .await
                .context("启动 pi 失败")?;
                let mut events = vec![DriverEvent::Initialized {
                    cli_session_id: res.session_id,
                    model: res.model,
                    effort: res.effort,
                    // pi 没有权限档：恒为完全访问
                    permission_mode: Some(PermissionMode::FullAccess),
                    models: res.models,
                    efforts: Vec::new(),
                    commands: res.commands,
                    skills: res.skills,
                }];
                if missing {
                    events.push(DriverEvent::Notice {
                        level: NoticeLevel::Warning,
                        text: mt_i18n::t("agentSession", "noticePiSessionMissing").to_string(),
                    });
                }
                Ok((ActiveDriverHandle::Pi(res.process), events))
            }
        }
    }

    /// 批量归约驱动事件（供单会话事件泵与测试使用）：一次写锁合并全部相邻 delta 并增量入队写盘。
    pub fn apply_driver_events_batch(
        self: &Arc<Self>,
        id: &AgentSessionId,
        events: Vec<DriverEvent>,
    ) {
        if events.is_empty() {
            return;
        }
        let Some(slot) = self.sessions.read().get(id).cloned() else {
            return;
        };

        let is_turn_completed = events
            .iter()
            .any(|ev| matches!(ev, DriverEvent::TurnCompleted { .. }));
        let is_process_exited = events
            .iter()
            .any(|ev| matches!(ev, DriverEvent::ProcessExited { .. }));
        let mut batch_quota: Option<SubscriptionQuota> = None;
        for ev in &events {
            if let DriverEvent::SubscriptionQuotaUpdated(q) = ev
                && !q.is_empty()
            {
                match batch_quota.as_mut() {
                    Some(acc) => acc.merge_from(q.clone()),
                    None => batch_quota = Some(q.clone()),
                }
            }
        }

        let (
            effects,
            project_id,
            driver_kind,
            session_cwd,
            persist_patch,
            flush_immediately,
            next_queued,
        ) = {
            let mut st = slot.state.write();
            let effects = reduce_events_batch(&mut st, events);
            // 队首正被编辑时不发、也不越过它（屏障），编辑结束再补发
            let next_queued = if effects.flush_queue {
                st.take_next_queued()
            } else {
                None
            };
            let persist_patch =
                ThreadWritePatch::from_delta(&st, &effects.persist_delta, true, slot.tab_order);
            let flush_immediately = effects.persist_delta.flush_immediately;
            (
                effects,
                st.project_id.clone(),
                st.driver,
                st.cwd.clone(),
                persist_patch,
                flush_immediately,
                next_queued,
            )
        };

        if effects.structural_changed || effects.content_changed || effects.status_notice.is_some()
        {
            slot.bump_revision();
        }

        // 回合结束时补拍 after Git checkpoint（若本回合未由 Codex 原生提供 diff）
        if is_turn_completed && let Some(cp) = slot.active_checkpoint.write().take() {
            // 与 before 拍在同一棵工作树上（回合中途 agent 可能进了 worktree）
            let cwd = cp.cwd.clone();
            let mgr = Arc::clone(self);
            let sid = id.clone();
            let ns = self.checkpoint_ns.clone();
            // 拍照期间会话可能被「回到此处」截断、又开出同一个序号的新回合：连开始时刻一起认
            let started_at = turn_started_at(&slot.state.read().turns, cp.turn_seq);
            self.runtime.spawn(async move {
                let sid_str = sid.as_str().to_string();
                let turn_seq = cp.turn_seq;
                let after = tokio::task::spawn_blocking(move || {
                    mt_project::git::create_checkpoint_snapshot(
                        &cwd,
                        &ns,
                        &sid_str,
                        turn_seq,
                        CheckpointPhase::After,
                    )
                })
                .await;
                let after_snap = match after {
                    Ok(Ok(snap)) => snap,
                    Ok(Err(err)) => {
                        tracing::warn!(session = %sid, error = %err, "回合后 checkpoint 未拍成，本回合不可回滚");
                        return;
                    }
                    Err(err) => {
                        tracing::warn!(session = %sid, error = %err, "回合后 checkpoint 任务异常结束");
                        return;
                    }
                };
                if after_snap.tree_oid == cp.before_tree {
                    return;
                }
                let should_set = mgr
                    .sessions
                    .read()
                    .get(&sid)
                    .map(|s| {
                        let st = s.state.read();
                        turn_started_at(&st.turns, cp.turn_seq) == started_at
                            && st
                                .turns
                                .iter()
                                .find(|t| t.seq == cp.turn_seq)
                                .is_some_and(|t| t.turn_diff.is_none())
                    })
                    .unwrap_or(false);
                if should_set {
                    let mut skipped = cp.skipped_large_files;
                    skipped.extend(after_snap.skipped_large_files);
                    skipped.sort();
                    skipped.dedup();
                    mgr.apply_driver_event(
                        &sid,
                        DriverEvent::TurnDiffUpdated {
                            turn_seq: Some(cp.turn_seq),
                            diff: TurnDiffRef::GitCheckpoint {
                                before_ref: cp.before_ref,
                                after_ref: Some(after_snap.ref_name),
                                before_tree: cp.before_tree,
                                after_tree: Some(after_snap.tree_oid),
                                skipped_large_files: skipped,
                                cwd: Some(cp.cwd.to_string_lossy().into_owned()),
                            },
                        },
                    );
                }
            });
        }

        if is_process_exited {
            let slot_clone = Arc::clone(&slot);
            self.runtime.spawn(async move {
                *slot_clone.driver_handle.lock().await = ActiveDriverHandle::None;
            });
        }

        if let Some(patch) = persist_patch {
            self.persist.enqueue(patch, flush_immediately);
        }

        if effects.structural_changed || effects.content_changed || effects.status_notice.is_some()
        {
            self.emit_event(AgentManagerEvent {
                session_id: id.clone(),
                project_id,
                structural_changed: effects.structural_changed,
                content_changed: effects.content_changed,
                status_notice: effects.status_notice,
            });
        }

        // 将最新账户级订阅额度同步到同驱动的其它已开页签（并缓存给后续新开页签）
        if let Some(quota) = batch_quota {
            self.record_and_propagate_driver_quota(driver_kind, id, quota);
        }

        // AGY 回合结束后后台刷新一次 `agy usage --json`（单飞 + 2s 节流）
        if is_turn_completed && driver_kind == AgentDriverKind::AgyAcp {
            let agy_pool = Arc::clone(&self.agy_pool);
            self.runtime.spawn(async move {
                agy_pool.refresh_quota(&session_cwd, 2_000).await;
            });
        }

        if let Some(queued) = next_queued {
            self.send_submission(id, queued);
        } else if is_turn_completed {
            self.sample_prompt_suggestion_after_turn(id);
        }
    }

    fn apply_cached_driver_quota(&self, state: &mut AgentThreadState) {
        if state.subscription_quota.is_none()
            && let Some(cached) = self.driver_quotas.read().get(&state.driver).cloned()
            && !cached.is_empty()
        {
            state.subscription_quota = Some(cached);
        }
    }

    fn record_and_propagate_driver_quota(
        &self,
        driver: AgentDriverKind,
        origin_id: &AgentSessionId,
        incoming: SubscriptionQuota,
    ) {
        let merged = {
            let mut map = self.driver_quotas.write();
            match map.get_mut(&driver) {
                Some(existing) => {
                    existing.merge_from(incoming);
                    existing.clone()
                }
                None => {
                    map.insert(driver, incoming.clone());
                    incoming
                }
            }
        };
        let peers: Vec<(AgentSessionId, Arc<SessionSlot>)> = self
            .sessions
            .read()
            .iter()
            .filter(|(sid, _)| *sid != origin_id)
            .map(|(sid, slot)| (sid.clone(), Arc::clone(slot)))
            .collect();
        for (peer_id, peer_slot) in peers {
            let update = {
                let mut st = peer_slot.state.write();
                if st.driver != driver {
                    None
                } else {
                    let changed = match &mut st.subscription_quota {
                        Some(existing) => {
                            let before = existing.clone();
                            existing.merge_from(merged.clone());
                            *existing != before
                        }
                        None => {
                            st.subscription_quota = Some(merged.clone());
                            true
                        }
                    };
                    changed.then(|| st.project_id.clone())
                }
            };
            if let Some(peer_project) = update {
                peer_slot.bump_revision();
                self.emit_event(AgentManagerEvent {
                    session_id: peer_id,
                    project_id: peer_project,
                    structural_changed: false,
                    content_changed: true,
                    status_notice: None,
                });
            }
        }
    }

    fn apply_driver_event(self: &Arc<Self>, id: &AgentSessionId, event: DriverEvent) {
        self.apply_driver_events_batch(id, vec![event]);
    }

    /// 分配一个页签顺序号：全局单调递增，原子取号。
    ///
    /// 以前按「本项目已开页签的最大号 + 1」现算：分叉在后台线程先取号、做完 git / 落库才插进会话表，
    /// 这期间新建的会话会取到同一个号；关掉最后一个页签后再开也会和库里那个关掉的撞号（B5 E2E：
    /// 分叉与另一会话同为 17）。顺序号只用来排同一项目里的页签，跨项目不连续无所谓。
    fn next_tab_order(&self) -> i64 {
        self.tab_order_seq.fetch_add(1, Ordering::AcqRel)
    }

    fn emit_structural(
        &self,
        id: &AgentSessionId,
        project_id: &str,
        status_notice: Option<StatusChangeNotice>,
    ) {
        self.emit_event(AgentManagerEvent {
            session_id: id.clone(),
            project_id: project_id.to_string(),
            structural_changed: true,
            content_changed: true,
            status_notice,
        });
    }

    fn emit_event(&self, ev: AgentManagerEvent) {
        let _ = self.events_tx.send(ev);
    }
}

/// 提示文案里的权限档名（与输入卡权限下拉同一组 i18n 键）。
fn claude_permission_mode_label(mode: PermissionMode) -> &'static str {
    let key = match mode {
        PermissionMode::Manual => "modeManual",
        PermissionMode::AcceptEdits => "modeAcceptEdits",
        PermissionMode::Plan => "modePlan",
        PermissionMode::Auto => "modeAuto",
        PermissionMode::FullAccess => "modeFullAccess",
    };
    mt_i18n::t("agentSession", key)
}

/// Codex 新线程握手后会话的推理强度：会话自己带了就用自己的，否则用 `thread/start` 回报的默认。
fn codex_start_effort(session: Option<&str>, reported: Option<String>) -> Option<String> {
    session
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or(reported)
}

/// 内存库 / 无头测试用的随机 checkpoint 命名空间（不与任何真实数据目录的命名空间相撞）。
fn random_checkpoint_ns() -> CheckpointNamespace {
    CheckpointNamespace::from_key(&format!("in-memory-{}", Uuid::new_v4()))
}

/// 克隆 `seq >= from_seq` 的回合（回滚只看这一段；克隆后释放会话读锁，再做 git 操作）。
fn turn_started_at(turns: &[mt_app_core::agent_session::AgentTurn], seq: u64) -> Option<i64> {
    turns.iter().find(|t| t.seq == seq).map(|t| t.started_at_ms)
}

fn turns_from(
    turns: &[mt_app_core::agent_session::AgentTurn],
    from_seq: u64,
) -> Vec<mt_app_core::agent_session::AgentTurn> {
    turns
        .iter()
        .filter(|t| t.seq >= from_seq)
        .cloned()
        .collect()
}

/// 「把工作区回滚到 `turn_seq` 执行前」的计划：把要撤销的各回合（快照、编辑工具碰过的路径）交给
/// [`mt_project::git::plan_restore`] 定范围，规则见它的注释。
fn rollback_plan(
    cwd: &Path,
    tail_turns: &[mt_app_core::agent_session::AgentTurn],
    turn_seq: u64,
) -> Result<RollbackPlan> {
    let target = tail_turns
        .iter()
        .find(|t| t.seq == turn_seq)
        .ok_or_else(|| anyhow!("回合不存在"))?;
    if !matches!(&target.turn_diff, Some(TurnDiffRef::GitCheckpoint { .. })) {
        anyhow::bail!("该回合没有可回滚的 Git Checkpoint");
    }
    let mut discarded = Vec::new();
    let mut skipped: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    // 没有快照的回合不知道在哪棵工作树上跑的，沿用前一个回合的
    let mut turn_cwd = cwd.to_path_buf();
    for turn in tail_turns.iter().filter(|t| t.seq >= turn_seq) {
        let (before_tree, after_tree) = match &turn.turn_diff {
            Some(
                diff @ TurnDiffRef::GitCheckpoint {
                    before_tree,
                    after_tree,
                    skipped_large_files,
                    ..
                },
            ) => {
                skipped.extend(skipped_large_files.iter().cloned());
                if let Some(dir) = diff.checkpoint_cwd() {
                    turn_cwd = dir;
                }
                (Some(before_tree.clone()), after_tree.clone())
            }
            _ => (None, None),
        };
        discarded.push(mt_project::git::DiscardedTurn {
            cwd: turn_cwd.clone(),
            before_tree,
            after_tree,
            touched: collect_edit_touched_paths(std::slice::from_ref(turn), turn.seq),
        });
    }
    Ok(RollbackPlan {
        entries: mt_project::git::plan_restore(cwd, &discarded)?,
        skipped_large_files: skipped.into_iter().collect(),
    })
}

/// 复用 `mt-ai` 现有本机历史正文读取器，为刚打开的历史续接页签提供首屏内容回放。
fn load_local_preview_turns(
    driver: AgentDriverKind,
    cli_session_id: &str,
    project_path: &Path,
) -> Option<Vec<mt_app_core::agent_session::AgentTurn>> {
    let msgs = mt_ai::sessions::get_ai_session_content(
        driver.key().to_string(),
        cli_session_id.to_string(),
        project_path.to_string_lossy().into_owned(),
        None,
    )
    .ok()?;
    if msgs.is_empty() {
        return None;
    }

    let mut turns: Vec<mt_app_core::agent_session::AgentTurn> = Vec::new();
    let mut seq = 0u64;
    for (idx, m) in msgs.into_iter().enumerate() {
        let ts = chrono::DateTime::parse_from_rfc3339(&m.timestamp)
            .map(|dt| dt.timestamp_millis())
            .unwrap_or(0);
        if m.role == "user" {
            seq += 1;
            turns.push(mt_app_core::agent_session::AgentTurn {
                id: format!("hist-{seq}"),
                seq,
                status: TurnStatus::Completed,
                started_at_ms: ts,
                completed_at_ms: Some(ts),
                items: vec![mt_app_core::agent_session::TimelineItem::UserMessage {
                    id: format!("hist-u-{idx}"),
                    text: m.content,
                    attachments: Vec::new(),
                    reply_to: None,
                }],
                turn_diff: None,
                cost_usd: None,
                cli_anchor: None,
            });
        } else {
            if turns.is_empty() {
                seq += 1;
                turns.push(mt_app_core::agent_session::AgentTurn {
                    id: format!("hist-{seq}"),
                    seq,
                    status: TurnStatus::Completed,
                    started_at_ms: ts,
                    completed_at_ms: Some(ts),
                    items: Vec::new(),
                    turn_diff: None,
                    cost_usd: None,
                    cli_anchor: None,
                });
            }
            if let Some(last) = turns.last_mut() {
                last.items
                    .push(mt_app_core::agent_session::TimelineItem::AssistantText {
                        id: format!("hist-a-{idx}"),
                        markdown: m.content,
                        finished: true,
                        parent_tool_use_id: None,
                    });
            }
        }
    }
    Some(turns)
}

/// 带理由的拒绝在协议层带不了话（Codex `decline` / agy reject）时，把理由包成下一条用户消息。
/// 没写理由（或只有空白）就不发。
fn decline_reason_follow_up(reply: &InteractionReply) -> Option<ComposerSubmission> {
    let InteractionReply::Approval {
        decision: ApprovalDecision::Deny {
            reason: Some(reason),
        },
        ..
    } = reply
    else {
        return None;
    };
    let text = reason.trim();
    (!text.is_empty()).then(|| ComposerSubmission {
        text: text.to_string(),
        ..ComposerSubmission::default()
    })
}

fn format_approval_decision_summary(
    interaction: Option<&PendingInteraction>,
    decision: &ApprovalDecision,
) -> Option<String> {
    let subject = match interaction {
        Some(PendingInteraction::PlanApproval { .. }) => "plan".to_string(),
        Some(PendingInteraction::ToolApproval {
            tool_name, title, ..
        }) => {
            if title.trim().is_empty() {
                tool_name.clone()
            } else {
                format!("{tool_name}: {title}")
            }
        }
        _ => return None,
    };
    let text = match decision {
        ApprovalDecision::AllowOnce => format!("Allowed {subject}"),
        ApprovalDecision::AllowForSession => format!("Allowed {subject} for this session"),
        ApprovalDecision::AllowWithSuggestion { .. } => format!("Allowed {subject} with rule"),
        ApprovalDecision::Deny { reason: Some(r) } if !r.trim().is_empty() => {
            format!("Denied {subject}: {}", r.trim())
        }
        ApprovalDecision::Deny { .. } => format!("Denied {subject}"),
        ApprovalDecision::CancelTurn => format!("Cancelled turn at {subject}"),
    };
    Some(text)
}

/// 交互答完后留在时间线上的结构化记录（orca `NativeChatApprovalRecord` /
/// `NativeChatResolutionReceipt`），句子由界面按 i18n 组。找不到这条交互就不留记录。
fn build_interaction_record(
    interaction: Option<&PendingInteraction>,
    reply: &InteractionReply,
    at_ms: i64,
) -> Option<InteractionRecord> {
    fn non_blank(s: Option<&str>) -> Option<String> {
        s.map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    }
    match (interaction?, reply) {
        (
            PendingInteraction::ToolApproval {
                tool_name,
                detail,
                decision_reason,
                ..
            },
            InteractionReply::Approval { decision, .. },
        ) => {
            let (tone, said) = match decision {
                ApprovalDecision::AllowOnce => (ApprovalRecordTone::Allowed, None),
                // 建议规则（Claude `setMode` / Codex execpolicy）同样是「以后都放行」
                ApprovalDecision::AllowForSession
                | ApprovalDecision::AllowWithSuggestion { .. } => {
                    (ApprovalRecordTone::AllowedForSession, None)
                }
                ApprovalDecision::Deny { reason } => {
                    (ApprovalRecordTone::Denied, non_blank(reason.as_deref()))
                }
                ApprovalDecision::CancelTurn => (ApprovalRecordTone::Cancelled, None),
            };
            let (detail_text, detail_reason) = match detail {
                ApprovalDetail::Command {
                    command, reason, ..
                } => (non_blank(Some(command)), reason.as_deref()),
                ApprovalDetail::FileChange { path, reason, .. } => {
                    (non_blank(Some(path)), reason.as_deref())
                }
                ApprovalDetail::Generic {
                    description,
                    input_json,
                } => (
                    non_blank(Some(description)).or_else(|| non_blank(Some(input_json))),
                    None,
                ),
            };
            Some(InteractionRecord::Approval {
                tone,
                tool: tool_name.clone(),
                detail: detail_text,
                reason: non_blank(decision_reason.as_deref()).or_else(|| non_blank(detail_reason)),
                said,
                at_ms: Some(at_ms),
            })
        }
        (
            PendingInteraction::PlanApproval { plan_markdown, .. },
            InteractionReply::Approval { decision, .. },
        ) => {
            let (outcome, said) = match decision {
                ApprovalDecision::AllowOnce
                | ApprovalDecision::AllowForSession
                | ApprovalDecision::AllowWithSuggestion { .. } => {
                    (PlanRecordOutcome::Approved, None)
                }
                ApprovalDecision::Deny { reason } => (
                    PlanRecordOutcome::KeepPlanning,
                    non_blank(reason.as_deref()),
                ),
                ApprovalDecision::CancelTurn => (PlanRecordOutcome::Cancelled, None),
            };
            Some(InteractionRecord::Plan {
                outcome,
                plan: plan_markdown.clone(),
                said,
                at_ms: Some(at_ms),
            })
        }
        (
            PendingInteraction::UserQuestion { questions, .. },
            InteractionReply::QuestionAnswers { answers, .. },
        ) => Some(InteractionRecord::Questions {
            answers: questions
                .iter()
                .map(|q| QuestionRecordAnswer {
                    question: q.question.clone(),
                    answer: answers
                        .get(&q.key)
                        .map(|a| a.trim().to_string())
                        .unwrap_or_default(),
                    secret: q.is_secret,
                })
                .collect(),
            cancelled: false,
            at_ms: Some(at_ms),
        }),
        _ => None,
    }
}

#[cfg(test)]
mod interaction_record_tests {
    use super::*;
    use mt_app_core::agent_session::{ApprovalSuggestion, InteractiveQuestion};

    fn bash_approval() -> PendingInteraction {
        PendingInteraction::ToolApproval {
            request_id: "r1".into(),
            tool_use_id: None,
            tool_name: "Bash".into(),
            title: "Run a command?".into(),
            detail: ApprovalDetail::Command {
                command: "cargo test".into(),
                cwd: None,
                reason: Some("needs network".into()),
            },
            suggestions: vec![ApprovalSuggestion {
                label: "always".into(),
                payload_json: "{}".into(),
            }],
            decision_reason: None,
            blocked_path: None,
            available_decisions: Vec::new(),
        }
    }

    fn approve(decision: ApprovalDecision) -> InteractionReply {
        InteractionReply::Approval {
            request_id: "r1".into(),
            decision,
        }
    }

    #[test]
    fn 审批记录按决定定基调_建议规则算本会话允许_理由回落到请求详情() {
        let p = bash_approval();
        let rec = |d| build_interaction_record(Some(&p), &approve(d), 42).unwrap();
        for (decision, tone) in [
            (ApprovalDecision::AllowOnce, ApprovalRecordTone::Allowed),
            (
                ApprovalDecision::AllowForSession,
                ApprovalRecordTone::AllowedForSession,
            ),
            (
                ApprovalDecision::AllowWithSuggestion {
                    payload_json: "{}".into(),
                },
                ApprovalRecordTone::AllowedForSession,
            ),
            (ApprovalDecision::CancelTurn, ApprovalRecordTone::Cancelled),
        ] {
            assert_eq!(
                rec(decision),
                InteractionRecord::Approval {
                    tone,
                    tool: "Bash".into(),
                    detail: Some("cargo test".into()),
                    reason: Some("needs network".into()),
                    said: None,
                    at_ms: Some(42),
                }
            );
        }
        // 空白理由不算用户说了话
        assert!(matches!(
            rec(ApprovalDecision::Deny {
                reason: Some("   ".into())
            }),
            InteractionRecord::Approval {
                tone: ApprovalRecordTone::Denied,
                said: None,
                ..
            }
        ));
    }

    #[test]
    fn 计划审批记录_批准_继续规划带话_取消() {
        let p = PendingInteraction::PlanApproval {
            request_id: "r1".into(),
            tool_use_id: None,
            plan_markdown: "1. a\n2. b".into(),
            restore_mode: None,
        };
        let rec = |d| build_interaction_record(Some(&p), &approve(d), 7).unwrap();
        assert!(matches!(
            rec(ApprovalDecision::AllowOnce),
            InteractionRecord::Plan { outcome: PlanRecordOutcome::Approved, plan, said: None, at_ms: Some(7) }
                if plan == "1. a\n2. b"
        ));
        assert!(matches!(
            rec(ApprovalDecision::Deny { reason: Some("split step 2".into()) }),
            InteractionRecord::Plan { outcome: PlanRecordOutcome::KeepPlanning, said: Some(s), .. }
                if s == "split step 2"
        ));
        assert!(matches!(
            rec(ApprovalDecision::CancelTurn),
            InteractionRecord::Plan {
                outcome: PlanRecordOutcome::Cancelled,
                ..
            }
        ));
    }

    #[test]
    fn 提问回执按题目顺序_跳过记空串_找不到交互不留记录() {
        let p = PendingInteraction::UserQuestion {
            request_id: "q".into(),
            tool_use_id: None,
            questions: vec![
                InteractiveQuestion {
                    key: "k2".into(),
                    question: "Second?".into(),
                    ..Default::default()
                },
                InteractiveQuestion {
                    key: "k1".into(),
                    question: "Secret?".into(),
                    is_secret: true,
                    ..Default::default()
                },
            ],
        };
        let mut answers = HashMap::new();
        answers.insert("k1".to_string(), " hunter2 ".to_string());
        let reply = InteractionReply::QuestionAnswers {
            request_id: "q".into(),
            answers,
        };
        assert_eq!(
            build_interaction_record(Some(&p), &reply, 1),
            Some(InteractionRecord::Questions {
                answers: vec![
                    QuestionRecordAnswer {
                        question: "Second?".into(),
                        answer: String::new(),
                        secret: false,
                    },
                    QuestionRecordAnswer {
                        question: "Secret?".into(),
                        answer: "hunter2".into(),
                        secret: true,
                    },
                ],
                cancelled: false,
                at_ms: Some(1),
            })
        );
        assert_eq!(build_interaction_record(None, &reply, 1), None);
        // 交互类型与回复对不上（审批收到了提问答案）也不留
        assert_eq!(
            build_interaction_record(Some(&bash_approval()), &reply, 1),
            None
        );
    }
}

#[cfg(test)]
mod tab_order_tests {
    use super::*;

    fn seed(
        db: &AgentSessionDb,
        project: &str,
        tab_order: i64,
        created_at_ms: i64,
    ) -> AgentSessionId {
        let id = AgentSessionId(Uuid::new_v4().to_string());
        let state = AgentThreadState::new(
            id.clone(),
            project.into(),
            AgentDriverKind::ClaudeStream,
            std::env::temp_dir(),
            None,
            created_at_ms,
        );
        db.save_thread(&state, true, tab_order).unwrap();
        id
    }

    fn create(mgr: &Arc<AgentSessionManager>, project: &str) -> AgentSessionId {
        mgr.create_session(CreateSessionRequest {
            project_id: project.into(),
            driver: AgentDriverKind::ClaudeStream,
            cwd: std::env::temp_dir(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: false,
        })
        .id
    }

    fn slot_order(mgr: &AgentSessionManager, id: &AgentSessionId) -> i64 {
        mgr.sessions.read().get(id).unwrap().tab_order
    }

    fn open(db: &Arc<AgentSessionDb>) -> Arc<AgentSessionManager> {
        AgentSessionManager::from_parts(
            Arc::clone(db),
            DriverBinaryConfig::default(),
            crate::terminal_session::runtime_handle(),
            random_checkpoint_ns(),
            false,
        )
    }

    /// B5 E2E #13：分叉与另一会话同为 17。库里旧页签的号是上上次启动留下的（重启只在内存里重编号），
    /// 新开的会话按「本项目已开最大号 + 1」现算，就和没再写过元信息的旧页签撞号，下次启动排序就乱了。
    #[test]
    fn 页签顺序号重启后回写库里_新开会话不与旧页签撞号且下次启动顺序不变() {
        let db = Arc::new(AgentSessionDb::open_in_memory().unwrap());
        // 上上次启动留下的号：b 项目两个页签是 17、18，a 项目一个是 0
        let a0 = seed(&db, "a", 0, 1);
        let b17 = seed(&db, "b", 17, 2);
        let b18 = seed(&db, "b", 18, 3);

        let mgr = open(&db);
        // 恢复时按 (项目, 旧号, 创建时间) 重编号并回写库里
        assert_eq!(slot_order(&mgr, &a0), 0);
        assert_eq!(slot_order(&mgr, &b17), 1);
        assert_eq!(slot_order(&mgr, &b18), 2);
        assert_eq!(db.tab_order_of(&b17).unwrap(), Some(1));
        assert_eq!(db.tab_order_of(&b18).unwrap(), Some(2));

        // 两个项目各新开一个：号全局唯一、接在恢复的后面
        let a_new = create(&mgr, "a");
        let b_new = create(&mgr, "b");
        mgr.flush_persistence();
        let mut all: Vec<i64> = [&a0, &b17, &b18, &a_new, &b_new]
            .iter()
            .map(|id| db.tab_order_of(id).unwrap().unwrap())
            .collect();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), 5, "库里的页签顺序号撞了：{all:?}");

        // 下次启动：每个项目的页签顺序与这次一致
        drop(mgr);
        let mgr = open(&db);
        let ids = |p: &str| -> Vec<AgentSessionId> {
            mgr.project_sessions(p).into_iter().map(|s| s.id).collect()
        };
        assert_eq!(ids("a"), vec![a0, a_new]);
        assert_eq!(ids("b"), vec![b17, b18, b_new]);
    }

    /// 取号是原子的：分叉在后台线程先取号、做完 git / 落库才插进会话表，期间别处取号不会撞。
    #[test]
    fn 并发取页签顺序号不重复() {
        let db = Arc::new(AgentSessionDb::open_in_memory().unwrap());
        let mgr = open(&db);
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let mgr = Arc::clone(&mgr);
                std::thread::spawn(move || {
                    (0..50).map(|_| mgr.next_tab_order()).collect::<Vec<_>>()
                })
            })
            .collect();
        let mut all: Vec<i64> = handles
            .into_iter()
            .flat_map(|h| h.join().unwrap())
            .collect();
        let n = all.len();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), n);
    }
}

#[cfg(test)]
mod driver_preset_tests {
    use super::*;

    fn open(db: &Arc<AgentSessionDb>) -> Arc<AgentSessionManager> {
        AgentSessionManager::from_parts(
            Arc::clone(db),
            DriverBinaryConfig::default(),
            crate::terminal_session::runtime_handle(),
            random_checkpoint_ns(),
            false,
        )
    }

    fn create(mgr: &Arc<AgentSessionManager>, driver: AgentDriverKind) -> AgentSessionId {
        let d = mgr.new_session_defaults(driver);
        mgr.create_session(CreateSessionRequest {
            project_id: "p".into(),
            driver,
            cwd: std::env::temp_dir(),
            worktree_branch: None,
            model: d.model,
            effort: d.effort,
            permission_mode: d.permission_mode,
            warm_connect: false,
            ephemeral: false,
        })
        .id
    }

    fn defaults(
        model: Option<&str>,
        effort: Option<&str>,
        permission_mode: PermissionMode,
    ) -> NewSessionDefaults {
        NewSessionDefaults {
            model: model.map(String::from),
            effort: effort.map(String::from),
            permission_mode,
        }
    }

    /// 用户的例子：上次 Claude Code 用的是 opus + xhigh + 代我审批，新开 Claude 会话就按这套起步；
    /// 别家驱动不受影响；重启（重新打开同一个库）后照样沿用。
    #[test]
    fn 新会话沿用这家驱动最后一次的模型强度与权限档_重启后仍在() {
        let db = Arc::new(AgentSessionDb::open_in_memory().unwrap());
        let mgr = open(&db);
        let fresh = defaults(None, None, PermissionMode::Auto);
        assert_eq!(
            mgr.new_session_defaults(AgentDriverKind::ClaudeStream),
            fresh
        );

        let s1 = create(&mgr, AgentDriverKind::ClaudeStream);
        mgr.set_plan_base_mode(&s1, PermissionMode::AcceptEdits);
        mgr.set_model(&s1, "opus".into());
        mgr.set_effort(&s1, "xhigh".into());
        mgr.set_plan_base_mode(&s1, PermissionMode::Auto);
        let want = defaults(Some("opus"), Some("xhigh"), PermissionMode::Auto);
        assert_eq!(
            mgr.new_session_defaults(AgentDriverKind::ClaudeStream),
            want
        );
        assert_eq!(
            mgr.new_session_defaults(AgentDriverKind::CodexAppServer),
            fresh,
            "别家驱动不受影响"
        );

        let s2 = create(&mgr, AgentDriverKind::ClaudeStream);
        let snap = mgr.snapshot(&s2).unwrap();
        assert_eq!(snap.model.as_deref(), Some("opus"));
        assert_eq!(snap.reasoning_effort.as_deref(), Some("xhigh"));
        assert_eq!(snap.permission_mode, PermissionMode::Auto);

        mgr.flush_persistence();
        drop(mgr);
        let mgr = open(&db);
        assert_eq!(
            mgr.new_session_defaults(AgentDriverKind::ClaudeStream),
            want
        );
    }

    /// 进出 Plan 不算选权限档；Plan 期间在权限下拉里改的档（退出后回到的那档）才记。
    #[test]
    fn 进出_plan_不改预设_plan_期间选的档记成预设() {
        let db = Arc::new(AgentSessionDb::open_in_memory().unwrap());
        let mgr = open(&db);
        let s = create(&mgr, AgentDriverKind::CodexAppServer);
        mgr.set_plan_base_mode(&s, PermissionMode::Manual);
        mgr.set_permission_mode(&s, PermissionMode::Plan);
        assert_eq!(
            mgr.new_session_defaults(AgentDriverKind::CodexAppServer)
                .permission_mode,
            PermissionMode::Manual
        );

        mgr.set_plan_base_mode(&s, PermissionMode::FullAccess);
        assert_eq!(
            mgr.snapshot(&s).unwrap().permission_mode,
            PermissionMode::Plan,
            "Plan 期间选档不退出 Plan"
        );
        assert_eq!(
            mgr.new_session_defaults(AgentDriverKind::CodexAppServer)
                .permission_mode,
            PermissionMode::FullAccess
        );
    }

    #[test]
    fn codex_新线程以会话自带的强度为准_没带才用回报的默认() {
        assert_eq!(
            codex_start_effort(Some("xhigh"), Some("medium".into())).as_deref(),
            Some("xhigh")
        );
        assert_eq!(
            codex_start_effort(None, Some("medium".into())).as_deref(),
            Some("medium")
        );
        assert_eq!(
            codex_start_effort(Some(" "), Some("medium".into())).as_deref(),
            Some("medium")
        );
        assert_eq!(codex_start_effort(None, None), None);
    }
}

#[cfg(test)]
mod connect_failure_tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// CLI 路径指向一个不存在的文件：拉起当场失败，不碰真 CLI。
    fn open_with_missing_cli() -> Arc<AgentSessionManager> {
        let db = Arc::new(AgentSessionDb::open_in_memory().unwrap());
        let missing = std::env::temp_dir().join("mt-b9-e2e-no-such-claude.exe");
        AgentSessionManager::from_parts(
            db,
            DriverBinaryConfig {
                claude_path: Some(missing),
                ..DriverBinaryConfig::default()
            },
            crate::terminal_session::runtime_handle(),
            random_checkpoint_ns(),
            false,
        )
    }

    fn wait_for(
        mgr: &Arc<AgentSessionManager>,
        id: &AgentSessionId,
        what: &str,
        cond: impl Fn(&AgentThreadState) -> bool,
    ) -> AgentThreadState {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let snap = mgr.snapshot(id).unwrap();
            if cond(&snap) {
                return snap;
            }
            assert!(
                Instant::now() < deadline,
                "等不到「{what}」：状态 {:?}，回合 {:?}",
                snap.status,
                snap.turns
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn notices(st: &AgentThreadState) -> Vec<(NoticeKind, String)> {
        st.turns
            .iter()
            .flat_map(|t| &t.items)
            .filter_map(|it| match it {
                TimelineItem::SystemNotice {
                    notice_kind, text, ..
                } => Some((*notice_kind, text.clone())),
                _ => None,
            })
            .collect()
    }

    fn running(st: &AgentThreadState) -> bool {
        matches!(
            st.status,
            AgentRunStatus::Working | AgentRunStatus::Connecting | AgentRunStatus::Stopping
        ) || st.turns.iter().any(|t| t.status == TurnStatus::InProgress)
    }

    /// B9 E2E：新建会话后台握手失败后，时间线一直挂着「运行中」+「正在发送给 Claude Code…」
    /// （用户一条消息都没发）。现在：落到错误态、失败通知不开进行中回合；通知上的「重试」重新连接；
    /// 真发消息再失败收成投递失败，不挂着。
    #[test]
    fn 新建会话后台握手失败_收成错误态_重试重新连接_发消息失败收成投递失败() {
        let mgr = open_with_missing_cli();
        let id = mgr
            .create_session(CreateSessionRequest {
                project_id: "p1".into(),
                driver: AgentDriverKind::ClaudeStream,
                cwd: std::env::temp_dir(),
                worktree_branch: None,
                model: None,
                effort: None,
                permission_mode: PermissionMode::Manual,
                warm_connect: true,
                ephemeral: true,
            })
            .id;

        let snap = wait_for(&mgr, &id, "连接失败通知", |s| !notices(s).is_empty());
        assert_eq!(snap.status, AgentRunStatus::Error, "不再挂着连接中");
        assert!(!running(&snap), "没有在跑的回合：{:?}", snap.turns);
        assert_eq!(notices(&snap).len(), 1);

        // 通知上的「重试」：没发过消息，就是重新连接；还连不上就再报一次
        assert_eq!(mgr.retry_last_turn(&id), SubmissionRoute::Dropped);
        let snap = wait_for(&mgr, &id, "第二条连接失败通知", |s| {
            notices(s).len() == 2
        });
        assert_eq!(snap.status, AgentRunStatus::Error);
        assert!(!running(&snap));

        // 真发一条：连不上收成投递失败（气泡下可重试 / 编辑），不挂着
        assert_eq!(
            mgr.send_submission(
                &id,
                ComposerSubmission {
                    text: "在吗".into(),
                    ..ComposerSubmission::default()
                }
            ),
            SubmissionRoute::Sent
        );
        let snap = wait_for(&mgr, &id, "投递失败", |s| {
            s.turns
                .last()
                .is_some_and(|t| t.status == TurnStatus::Failed)
        });
        assert!(!running(&snap), "状态 {:?}", snap.status);
        assert!(
            notices(&snap)
                .iter()
                .any(|(kind, _)| *kind == NoticeKind::SendFailed)
        );
        assert_eq!(snap.title, "在吗", "只挂着通知的回合不挡首条消息起标题");
    }
}

#[cfg(test)]
mod workspace_switch_tests {
    use super::*;

    fn manager() -> Arc<AgentSessionManager> {
        AgentSessionManager::from_parts(
            Arc::new(AgentSessionDb::open_in_memory().unwrap()),
            DriverBinaryConfig::default(),
            crate::terminal_session::runtime_handle(),
            random_checkpoint_ns(),
            false,
        )
    }

    fn create(mgr: &Arc<AgentSessionManager>, driver: AgentDriverKind) -> AgentSessionId {
        mgr.create_session(CreateSessionRequest {
            project_id: "p".into(),
            driver,
            cwd: PathBuf::from("/work/repo"),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: false,
        })
        .id
    }

    /// 发首条消息前换工作目录：cwd / 分支换过去、预热拿到的 CLI 会话 id 作废、仍归原项目、
    /// 换目录代号 +1（半路的热连据此丢弃）；开聊之后一律拒绝。
    #[test]
    fn 发首条消息前可换工作目录_开聊后拒绝() {
        let mgr = manager();
        let id = create(&mgr, AgentDriverKind::CodexAppServer);
        // Codex 预热连上就有线程 id：空会话照样能换，换完作废
        mgr.sessions.read()[&id].state.write().cli_session_id = Some("thread-old".into());
        let wt = PathBuf::from("/work/repo/.claude/worktrees/feat");
        mgr.change_workspace(&id, wt.clone(), Some("feat".into()))
            .unwrap();
        let snap = mgr.snapshot(&id).unwrap();
        assert_eq!(snap.cwd, wt);
        assert_eq!(snap.worktree_branch.as_deref(), Some("feat"));
        assert_eq!(snap.cli_session_id, None);
        assert_eq!(snap.project_id, "p", "会话仍归原项目，页签不搬家");
        assert_eq!(snap.status, AgentRunStatus::Detached);
        assert_eq!(
            mgr.sessions.read()[&id]
                .workspace_epoch
                .load(Ordering::Acquire),
            1
        );
        // 同一目录再选一次什么都不做
        mgr.change_workspace(&id, wt.clone(), Some("feat".into()))
            .unwrap();
        assert_eq!(
            mgr.sessions.read()[&id]
                .workspace_epoch
                .load(Ordering::Acquire),
            1
        );

        // 有过回合（发过消息）就不能再换
        mgr.apply_driver_events_batch(
            &id,
            vec![DriverEvent::TurnStarted {
                turn_id: "t1".into(),
                user_submission: None,
                now_ms: 1,
            }],
        );
        let err = mgr
            .change_workspace(&id, PathBuf::from("/work/repo"), None)
            .unwrap_err();
        assert!(!err.to_string().is_empty());
        assert_eq!(mgr.snapshot(&id).unwrap().cwd, wt);
    }

    /// Claude 只在发过第一条消息后才有 CLI 会话 id：有 id = 从历史续接来的，不能换目录。
    #[test]
    fn claude_续接来的会话不能换工作目录() {
        let mgr = manager();
        let id = create(&mgr, AgentDriverKind::ClaudeStream);
        mgr.sessions.read()[&id].state.write().cli_session_id = Some("sess-1".into());
        assert!(
            mgr.change_workspace(&id, PathBuf::from("/work/other"), None)
                .is_err()
        );
        assert_eq!(mgr.snapshot(&id).unwrap().cwd, PathBuf::from("/work/repo"));
    }
}
