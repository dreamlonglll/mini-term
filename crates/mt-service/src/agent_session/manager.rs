//! GUI Agent Session 编排管理器（无 GPUI，纯服务运行时）。
//!
//! 统筹会话状态表、Codex 共享池、Antigravity ACP 共享池、Claude 单会话进程、队列自动冲刷、
//! 非侵入 Git Checkpoint、`agent_sessions.db` 持久化以及向宿主（`AppStore` / 无头测试）发射增量更新事件。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, anyhow};
use mt_ai::AgentKind;
use mt_app_core::agent_session::{
    AgentDriverKind, AgentErrorInfo, AgentRunStatus, AgentSessionId, AgentThreadState,
    ApprovalDecision, ComposerDraft, ComposerSubmission, DriverEvent, InteractionReply,
    MessageAttachment, NoticeLevel, PendingInteraction, PermissionMode, ReplyQuote, SkillOption,
    StatusChangeNotice, TimelineItem, TurnDiffRef, TurnOutcome, TurnStatus,
    collect_edit_touched_paths, is_skill_reload_command, reconcile_interrupted_on_load,
    reduce_events_batch,
};
use parking_lot::RwLock;
use tokio::runtime::Handle;
use tokio::sync::{Mutex as AsyncMutex, mpsc};
use uuid::Uuid;

use super::agy::AgyAcpPool;
use super::claude::ClaudeSessionProcess;
use super::codex::CodexServerPool;
use super::store::{AgentPersistWriter, AgentSessionDb, ThreadWritePatch, TurnsPage, WriteStats};

/// 按用户消息「回到此处（Rewind）」的返回结果，供 UI 回填主输入框并展示提示。
#[derive(Clone, Debug, Default)]
pub struct RewindResult {
    pub restored_text: String,
    pub restored_attachments: Vec<MessageAttachment>,
    pub restored_reply_to: Option<ReplyQuote>,
    pub restored_files_count: usize,
}

/// 各驱动的可执行路径覆写（生产默认 `None` 自动探测；单测/高级配置可指定路径）。
#[derive(Clone, Debug, Default)]
pub struct DriverBinaryConfig {
    pub codex_path: Option<PathBuf>,
    pub claude_path: Option<PathBuf>,
    pub agy_path: Option<PathBuf>,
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
}

struct PendingCheckpoint {
    turn_seq: u64,
    before_ref: String,
    before_tree: String,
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
}

impl AgentSessionManager {
    /// 生产入口：打开 `{data_dir}/agent_sessions.db` 并复跑在共享 tokio 运行时上。
    pub fn open(data_dir: &Path, binaries: DriverBinaryConfig) -> Arc<Self> {
        let db = Arc::new(AgentSessionDb::open_or_fallback(data_dir));
        let runtime = crate::terminal_session::runtime_handle();
        Self::from_parts(db, binaries, runtime)
    }

    /// 测试/只读入口：使用内存 SQLite 库并复跑在共享 tokio 运行时上（调用方无需依赖 `tokio`）。
    pub fn open_in_memory_shared(binaries: DriverBinaryConfig) -> Arc<Self> {
        let db = Arc::new(AgentSessionDb::open_in_memory().expect("in-memory sqlite"));
        let runtime = crate::terminal_session::runtime_handle();
        Self::from_parts(db, binaries, runtime)
    }

    /// 无头测试入口：使用内存 SQLite 库与调用方提供的 tokio 运行时句柄。
    pub fn open_in_memory(binaries: DriverBinaryConfig, runtime: Handle) -> Result<Arc<Self>> {
        let db = Arc::new(AgentSessionDb::open_in_memory()?);
        Ok(Self::from_parts(db, binaries, runtime))
    }

    fn from_parts(
        db: Arc<AgentSessionDb>,
        binaries: DriverBinaryConfig,
        runtime: Handle,
    ) -> Arc<Self> {
        let persist = AgentPersistWriter::spawn(Arc::clone(&db));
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
        });
        mgr.restore_persisted_open_tabs();
        mgr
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
            let slot = Arc::new(SessionSlot::new(state, false, false, idx as i64));
            map.insert(id, slot);
        }
        drop(map);
        for patch in repaired_patches {
            self.persist.enqueue(patch, true);
        }
        for sid in ids {
            self.refresh_skills(&sid);
        }
        // P0-6：启动时后台扫一遍各工作区仓库中的孤儿 checkpoint 引用
        if !cwds.is_empty() {
            let live_ids = self.db.list_all_thread_ids().unwrap_or(live_id_set);
            self.runtime.spawn(async move {
                let _ = tokio::task::spawn_blocking(move || {
                    for cwd in cwds {
                        let _ = mt_project::git::cleanup_orphan_checkpoints(&cwd, &live_ids);
                    }
                })
                .await;
            });
        }
    }

    /// 在后台线程池刷新指定会话工作区的本地 Skills 清单（冷态也可即时提供 `/` 与 `$` 补全）。
    pub fn refresh_skills(self: &Arc<Self>, id: &AgentSessionId) {
        let Some(slot) = self.sessions.read().get(id).cloned() else {
            return;
        };
        let (driver, cwd) = {
            let st = slot.state.read();
            (st.driver, st.cwd.clone())
        };
        let kind = match driver {
            AgentDriverKind::ClaudeStream => AgentKind::Claude,
            AgentDriverKind::CodexAppServer => AgentKind::Codex,
            AgentDriverKind::AgyAcp => AgentKind::Agy,
        };
        let mgr = Arc::clone(self);
        let sid = id.clone();
        self.runtime.spawn(async move {
            let discovered: Vec<SkillOption> = tokio::task::spawn_blocking(move || {
                mt_ai::skills::discover_skills(&cwd, Some(kind))
                    .iter()
                    .map(SkillOption::from_discovered)
                    .collect()
            })
            .await
            .unwrap_or_default();

            // 仅在扫描非空，或当前非 Codex（Codex 可能已有 `skills/list` 拉回的列表）时覆盖
            let should_apply = if !discovered.is_empty() {
                true
            } else {
                driver != AgentDriverKind::CodexAppServer
            };
            if should_apply {
                mgr.apply_driver_event(&sid, DriverEvent::SkillsUpdated(discovered));
            }
        });
    }

    pub fn update_binaries(&self, binaries: DriverBinaryConfig) {
        self.codex_pool
            .set_binary_override(binaries.codex_path.clone());
        self.agy_pool.set_binary_override(binaries.agy_path.clone());
        *self.binaries.write() = binaries;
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

        let tab_order = self.next_tab_order(&req.project_id);
        self.persist.enqueue(
            ThreadWritePatch::meta_only(&state, true, tab_order),
            true,
        );

        let slot = Arc::new(SessionSlot::new(state.clone(), false, req.ephemeral, tab_order));
        self.sessions.write().insert(id.clone(), slot);
        self.emit_structural(&id, &req.project_id, None);
        self.refresh_skills(&id);

        if req.warm_connect {
            let mgr = Arc::clone(self);
            let sid = id.clone();
            self.runtime.spawn(async move {
                if let Err(err) = mgr.ensure_connected(&sid).await {
                    mgr.apply_driver_event(
                        &sid,
                        DriverEvent::Notice {
                            level: NoticeLevel::Error,
                            text: format!("连接失败: {err:#}"),
                        },
                    );
                }
            });
        }

        state
    }

    /// 从历史抽屉续接或 Fork 一条已有 CLI 会话（已打开且非 fork 时直接复用原页签）。
    pub fn resume_external_session(
        self: &Arc<Self>,
        req: ResumeSessionRequest,
    ) -> AgentThreadState {
        if !req.fork {
            if let Some((_, existing_id)) = self.find_open_by_cli_session_id(&req.cli_session_id) {
                if let Some(snap) = self.snapshot(&existing_id) {
                    return snap;
                }
            }
        }

        let now_ms = chrono::Utc::now().timestamp_millis();
        let tab_order = self.next_tab_order(&req.project_id);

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
        if state.turns.is_empty() {
            if let Some(turns) =
                load_local_preview_turns(req.driver, &req.cli_session_id, &req.cwd)
            {
                state.turns = turns;
            }
        }

        let id = state.id.clone();
        self.persist.enqueue(
            ThreadWritePatch::full_snapshot(&state, true, tab_order),
            true,
        );

        let slot = Arc::new(SessionSlot::new(state.clone(), req.fork, false, tab_order));
        self.sessions.write().insert(id.clone(), slot);
        self.emit_structural(&id, &req.project_id, None);
        self.refresh_skills(&id);

        // 后台热连以拉取完整模型/命令表（Codex 顺带通过 thread/resume 刷新历史）
        let mgr = Arc::clone(self);
        let sid = id.clone();
        self.runtime.spawn(async move {
            let _ = mgr.ensure_connected(&sid).await;
        });

        state
    }

    /// 发送用户消息（运行中支持 Steer 或入队 Queue；冷态立刻写入乐观气泡并并发握手与 checkpoint）。
    pub fn send_submission(self: &Arc<Self>, id: &AgentSessionId, submission: ComposerSubmission) {
        let Some(slot) = self.sessions.read().get(id).cloned() else {
            return;
        };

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

        if is_busy && !(is_working && submission.steer && can_steer) {
            slot.state.write().queued_prompts.push(submission);
            slot.bump_revision();
            self.emit_event(AgentManagerEvent {
                session_id: id.clone(),
                project_id,
                structural_changed: false,
                content_changed: true,
                status_notice: None,
            });
            return;
        }

        // 非 Steer 路径：在同步入口立刻推进乐观回合，首条消息气泡 0ms 现身（P0-3）
        let optimistic_seq = if !(is_working && submission.steer && can_steer) {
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
        if is_working && submission.steer && driver_kind == AgentDriverKind::CodexAppServer {
            let guard = slot.driver_handle.lock().await;
            if let ActiveDriverHandle::Codex { thread_id } = &*guard {
                if let Some(tid) = active_turn_id {
                    return self
                        .codex_pool
                        .steer_turn(&cwd, thread_id, &tid, &submission)
                        .await;
                }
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
            let cp_ref = format!(
                "refs/miniterm/checkpoints/{}/turn-{next_seq}-before",
                id.as_str()
            );
            let cp_ref_clone = cp_ref.clone();
            tokio::task::spawn_blocking(move || {
                mt_project::git::create_checkpoint_snapshot_detailed(&cp_cwd, &cp_ref_clone)
            })
            .await
            .ok()
            .and_then(Result::ok)
            .map(|snap| PendingCheckpoint {
                turn_seq: next_seq,
                before_ref: cp_ref,
                before_tree: snap.tree_oid,
                skipped_large_files: snap.skipped_large_files,
            })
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
            (st.model.clone(), st.reasoning_effort.clone(), st.permission_mode)
        };

        let send_res = {
            let guard = slot.driver_handle.lock().await;
            match &*guard {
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
                ActiveDriverHandle::None => Err(anyhow!("底层驱动未连接")),
            }
        };

        if let Err(err) = send_res {
            self.fail_optimistic_turn(id, &err);
            return Err(err);
        }
        Ok(())
    }

    fn fail_optimistic_turn(self: &Arc<Self>, id: &AgentSessionId, err: &anyhow::Error) {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.apply_driver_event(
            id,
            DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Failed,
                error: Some(AgentErrorInfo {
                    code: "send_failed".into(),
                    message: format!("发送失败: {err:#}"),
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
                            text: format!("回复审批失败: {msg}"),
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
        let _ = self.reply_interaction_with_ack(id, reply);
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
                let summary = format_approval_decision_summary(target_interaction.as_ref(), decision);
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
        match &*guard {
            ActiveDriverHandle::Codex { .. } => {
                self.codex_pool.reply_interaction(&cwd, &reply).await?;
            }
            ActiveDriverHandle::Claude(proc_arc) => {
                let _ = proc_arc.reply_interaction(&reply).await?;
            }
            ActiveDriverHandle::Agy { .. } => {
                self.agy_pool.reply_interaction(&cwd, &reply).await?;
            }
            ActiveDriverHandle::None => {
                return Err(anyhow!("会话未连接，无法回复交互"));
            }
        }
        drop(guard);

        self.apply_driver_event(
            id,
            DriverEvent::InteractionResolved {
                request_id: req_id,
                denied,
                summary_text,
            },
        );

        // §5.4：计划审批批准后自动恢复进入 Plan 之前的原权限模式
        if let Some(restore) = plan_restore_mode {
            self.set_permission_mode(id, restore);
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

    /// 重试最后一条用户消息（供通知条 `Retry` 一键动作调用）。
    pub fn retry_last_turn(self: &Arc<Self>, id: &AgentSessionId) {
        let Some(slot) = self.sessions.read().get(id).cloned() else {
            return;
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
        if let Some(sub) = last_user {
            self.send_submission(id, sub);
        }
    }

    /// 续上上次被中断的任务（供通知条 `Continue` 一键动作调用）。
    pub fn continue_interrupted_turn(self: &Arc<Self>, id: &AgentSessionId) {
        self.send_submission(
            id,
            ComposerSubmission {
                text: "Continue from where you left off.".into(),
                attachments: Vec::new(),
                steer: false,
                reply_to: None,
            },
        );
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
                if let Some(tid) = turn_id {
                    self.codex_pool.interrupt_turn(&cwd, thread_id, &tid).await?;
                }
            }
            ActiveDriverHandle::Claude(proc_arc) => {
                proc_arc.interrupt().await?;
            }
            ActiveDriverHandle::Agy { session_id } => {
                self.agy_pool.cancel_turn(&cwd, session_id).await?;
            }
            ActiveDriverHandle::None => {}
        }
        Ok(())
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
            match &*guard {
                ActiveDriverHandle::Claude(proc_arc) => {
                    if let Err(err) = proc_arc.set_permission_mode(mode).await {
                        mgr.apply_driver_event(
                            &sid,
                            DriverEvent::Notice {
                                level: NoticeLevel::Warning,
                                text: format!("切换权限模式失败: {err:#}"),
                            },
                        );
                    }
                }
                ActiveDriverHandle::Agy { session_id } => {
                    let acp_sid = session_id.clone();
                    drop(guard);
                    match mgr
                        .agy_pool
                        .set_config_option(&cwd, &acp_sid, "mode", mode.as_acp_mode())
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
                                    text: format!("切换权限模式失败: {err:#}"),
                                },
                            );
                        }
                    }
                }
                ActiveDriverHandle::Codex { .. } | ActiveDriverHandle::None => {}
            }
        });
    }

    /// 动态切换模型（Claude 走 `control_request: set_model`，Agy 走 `session/set_config_option`，Codex 下一回合起生效）。
    pub fn set_model(self: &Arc<Self>, id: &AgentSessionId, model: String) {
        self.apply_driver_event(id, DriverEvent::ModelChanged(model.clone()));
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
                                text: format!("切换模型失败: {err:#}"),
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
                                    text: format!("切换模型失败: {err:#}"),
                                },
                            );
                        }
                    }
                }
                ActiveDriverHandle::Codex { .. } | ActiveDriverHandle::None => {}
            }
        });
    }

    /// 动态切换推理强度（Agy 走 `thought_level`，Claude 走 `apply_flag_settings(effortLevel)`，Codex 下一回合 `turn/start.effort` 生效）。
    pub fn set_effort(self: &Arc<Self>, id: &AgentSessionId, effort: String) {
        self.apply_driver_event(id, DriverEvent::EffortChanged(Some(effort.clone())));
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
                                text: format!("切换推理强度失败: {err:#}"),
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
                                    text: format!("切换推理强度失败: {err:#}"),
                                },
                            );
                        }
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

    pub fn remove_queued_prompt(&self, id: &AgentSessionId, index: usize) {
        let Some(slot) = self.sessions.read().get(id).cloned() else {
            return;
        };
        let project_id = {
            let mut st = slot.state.write();
            if index < st.queued_prompts.len() {
                st.queued_prompts.remove(index);
            }
            if st.queued_prompts.is_empty() {
                st.queue_paused = false;
            }
            st.project_id.clone()
        };
        slot.bump_revision();
        self.emit_event(AgentManagerEvent {
            session_id: id.clone(),
            project_id,
            structural_changed: false,
            content_changed: true,
            status_notice: None,
        });
    }

    /// §5.6：就地编辑排队中的指定消息。
    pub fn edit_queued_prompt(
        &self,
        id: &AgentSessionId,
        index: usize,
        submission: ComposerSubmission,
    ) {
        let Some(slot) = self.sessions.read().get(id).cloned() else {
            return;
        };
        let project_id = {
            let mut st = slot.state.write();
            if let Some(target) = st.queued_prompts.get_mut(index) {
                *target = submission;
            }
            st.project_id.clone()
        };
        slot.bump_revision();
        self.emit_event(AgentManagerEvent {
            session_id: id.clone(),
            project_id,
            structural_changed: false,
            content_changed: true,
            status_notice: None,
        });
    }

    /// §5.6：重排排队列表顺序（拖拽手柄或手柄上 ↑ / ↓）。
    pub fn reorder_queued_prompt(&self, id: &AgentSessionId, from: usize, to: usize) {
        let Some(slot) = self.sessions.read().get(id).cloned() else {
            return;
        };
        let project_id = {
            let mut st = slot.state.write();
            let len = st.queued_prompts.len();
            if from < len && to < len && from != to {
                let item = st.queued_prompts.remove(from);
                st.queued_prompts.insert(to, item);
            }
            st.project_id.clone()
        };
        slot.bump_revision();
        self.emit_event(AgentManagerEvent {
            session_id: id.clone(),
            project_id,
            structural_changed: false,
            content_changed: true,
            status_notice: None,
        });
    }

    /// §5.6：清空该会话全部排队消息并解除暂停态。
    pub fn clear_queued_prompts(&self, id: &AgentSessionId) {
        let Some(slot) = self.sessions.read().get(id).cloned() else {
            return;
        };
        let project_id = {
            let mut st = slot.state.write();
            st.queued_prompts.clear();
            st.queue_paused = false;
            st.project_id.clone()
        };
        slot.bump_revision();
        self.emit_event(AgentManagerEvent {
            session_id: id.clone(),
            project_id,
            structural_changed: false,
            content_changed: true,
            status_notice: None,
        });
    }

    /// §5.6：立即发送排队中的指定消息（运行中且支持 Steer 时插话发送，空闲时直接发送，否则置顶队首）。
    pub fn send_queued_now(self: &Arc<Self>, id: &AgentSessionId, index: usize) {
        let Some(slot) = self.sessions.read().get(id).cloned() else {
            return;
        };
        let (to_send, project_id) = {
            let mut st = slot.state.write();
            if index >= st.queued_prompts.len() {
                return;
            }
            let is_working = st.status == AgentRunStatus::Working;
            let is_busy = matches!(
                st.status,
                AgentRunStatus::Working | AgentRunStatus::Connecting | AgentRunStatus::Stopping
            );
            let can_steer = st.capabilities.can_steer;
            st.queue_paused = false;

            if is_working && can_steer {
                let mut item = st.queued_prompts.remove(index);
                item.steer = true;
                (Some(item), st.project_id.clone())
            } else if !is_busy {
                let mut item = st.queued_prompts.remove(index);
                item.steer = false;
                (Some(item), st.project_id.clone())
            } else {
                // 不支持 steer 且正在运行：置顶到队首，待本回合结束最先发送
                let item = st.queued_prompts.remove(index);
                st.queued_prompts.insert(0, item);
                (None, st.project_id.clone())
            }
        };
        slot.bump_revision();
        self.emit_event(AgentManagerEvent {
            session_id: id.clone(),
            project_id,
            structural_changed: false,
            content_changed: true,
            status_notice: None,
        });
        if let Some(sub) = to_send {
            self.send_submission(id, sub);
        }
    }

    /// §5.6：恢复因回合失败而暂停的排队发送；若会话当前空闲则立刻弹出队首发出。
    pub fn resume_queue(self: &Arc<Self>, id: &AgentSessionId) {
        let Some(slot) = self.sessions.read().get(id).cloned() else {
            return;
        };
        let (next_item, project_id) = {
            let mut st = slot.state.write();
            st.queue_paused = false;
            let is_idle = matches!(
                st.status,
                AgentRunStatus::Idle | AgentRunStatus::Detached
            );
            let next = if is_idle && !st.queued_prompts.is_empty() {
                Some(st.queued_prompts.remove(0))
            } else {
                None
            };
            (next, st.project_id.clone())
        };
        slot.bump_revision();
        self.emit_event(AgentManagerEvent {
            session_id: id.clone(),
            project_id,
            structural_changed: false,
            content_changed: true,
            status_notice: None,
        });
        if let Some(mut sub) = next_item {
            sub.steer = false;
            self.send_submission(id, sub);
        }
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
            }) => mt_project::git::diff_checkpoint_trees(&st.cwd, before_tree, after),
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

    /// P0-6：校验同 Git 仓库工作区下是否存在其他活跃中的 GUI 会话（防止并发改文件时误回滚）。
    fn ensure_no_concurrent_active_session_in_same_repo(
        &self,
        target_id: &AgentSessionId,
        target_cwd: &Path,
    ) -> Result<()> {
        let target_root = mt_project::git::git_workdir_root(target_cwd)
            .unwrap_or_else(|| std::fs::canonicalize(target_cwd).unwrap_or_else(|_| target_cwd.to_path_buf()));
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
            let other_root = mt_project::git::git_workdir_root(&ost.cwd)
                .unwrap_or_else(|| std::fs::canonicalize(&ost.cwd).unwrap_or_else(|_| ost.cwd.clone()));
            if other_root == target_root {
                anyhow::bail!(
                    "同工作区存在正在运行的会话「{}」，为保护并发修改已拒绝文件回滚",
                    ost.title
                );
            }
        }
        Ok(())
    }

    /// 回滚工作区至某回合执行前的隐式 Checkpoint（P0-6 安全路径：保护暂存区、大文件与无关新增文件）。
    pub fn rewind_turn(&self, id: &AgentSessionId, turn_seq: u64) -> Result<usize> {
        let slot = self
            .sessions
            .read()
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow!("会话不存在"))?;
        let (cwd, before_tree, after_tree, touched, skipped) = {
            let st = slot.state.read();
            let turn = st
                .turns
                .iter()
                .find(|t| t.seq == turn_seq)
                .ok_or_else(|| anyhow!("回合不存在"))?;
            let Some(TurnDiffRef::GitCheckpoint {
                before_tree,
                after_tree,
                skipped_large_files,
                ..
            }) = &turn.turn_diff
            else {
                anyhow::bail!("该回合没有可回滚的 Git Checkpoint");
            };
            let touched = collect_edit_touched_paths(&st.turns, turn_seq);
            (
                st.cwd.clone(),
                before_tree.clone(),
                after_tree.clone(),
                touched,
                skipped_large_files.clone(),
            )
        };
        self.ensure_no_concurrent_active_session_in_same_repo(id, &cwd)?;
        mt_project::git::restore_checkpoint_safe(
            &cwd,
            &before_tree,
            after_tree.as_deref(),
            if touched.is_empty() {
                None
            } else {
                Some(touched.as_slice())
            },
            &skipped,
        )
    }

    /// §5.2「回到此处（Rewind）」：
    /// 1. 提取目标回合的用户消息原文与附件以便回填输入框；
    /// 2. 可选按 P0-6 安全策略回滚工作区文件（检查同目录并发会话、不改暂存区、不覆盖大文件、仅删编辑触及的新增文件）；
    /// 3. 截断目标回合及之后的全部对话，脱离旧底层进程（重开干净会话上下文）并立即落盘。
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

        let (cwd, restored_text, restored_attachments, restored_reply_to, checkpoint_opt, touched) = {
            let st = slot.state.read();
            if matches!(st.status, AgentRunStatus::Working | AgentRunStatus::Stopping) {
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
            let cp = match &turn.turn_diff {
                Some(TurnDiffRef::GitCheckpoint {
                    before_tree,
                    after_tree,
                    skipped_large_files,
                    ..
                }) => Some((
                    before_tree.clone(),
                    after_tree.clone(),
                    skipped_large_files.clone(),
                )),
                _ => None,
            };
            let touched = collect_edit_touched_paths(&st.turns, turn_seq);
            (st.cwd.clone(), text, attachments, reply_to, cp, touched)
        };

        let mut restored_files_count = 0usize;
        if restore_files {
            self.ensure_no_concurrent_active_session_in_same_repo(id, &cwd)?;
            let Some((before_tree, after_tree, skipped)) = checkpoint_opt else {
                anyhow::bail!("该回合没有可回滚的工作区 Checkpoint 快照");
            };
            restored_files_count = mt_project::git::restore_checkpoint_safe(
                &cwd,
                &before_tree,
                after_tree.as_deref(),
                if touched.is_empty() {
                    None
                } else {
                    Some(touched.as_slice())
                },
                &skipped,
            )?;
        }

        // 截断时间线、重置交互与队列，并把驱动会话设为 Detached 以便下次发送从截断点干净重连
        let (project_id, full_patch) = {
            let mut st = slot.state.write();
            st.turns.retain(|t| t.seq < turn_seq);
            st.pending_interactions.clear();
            st.queued_prompts.clear();
            st.queue_paused = false;
            st.rate_limit_banner = None;
            st.last_error = None;
            st.status = AgentRunStatus::Detached;
            // 截断后底层旧 CLI 会话仍保留被丢弃的上下文，清空 cli_session_id 使下轮干净开启新上下文
            st.cli_session_id = None;
            st.updated_at_ms = chrono::Utc::now().timestamp_millis();
            slot.bump_revision();
            let patch = (!slot.ephemeral)
                .then(|| ThreadWritePatch::full_snapshot(&st, true, slot.tab_order));
            (st.project_id.clone(), patch)
        };
        *slot.active_checkpoint.write() = None;

        // 脱离并关闭旧底层进程句柄
        if let Some(abort) = slot.pump_abort.lock().take() {
            abort.abort();
        }
        let slot_detach = Arc::clone(&slot);
        let codex_pool = Arc::clone(&self.codex_pool);
        let agy_pool = Arc::clone(&self.agy_pool);
        self.runtime.spawn(async move {
            let mut guard = slot_detach.driver_handle.lock().await;
            match std::mem::replace(&mut *guard, ActiveDriverHandle::None) {
                ActiveDriverHandle::Codex { thread_id } => {
                    codex_pool.detach_thread(&thread_id).await;
                }
                ActiveDriverHandle::Claude(proc_arc) => {
                    proc_arc.shutdown().await;
                }
                ActiveDriverHandle::Agy { session_id } => {
                    agy_pool.detach_session(&session_id).await;
                }
                ActiveDriverHandle::None => {}
            }
        });

        if let Some(patch) = full_patch {
            self.persist.enqueue(patch, true);
        }
        self.emit_structural(id, &project_id, None);

        Ok(RewindResult {
            restored_text,
            restored_attachments,
            restored_reply_to,
            restored_files_count,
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
                        .map(|u| format!("请在浏览器完成 Codex 登录：{u}"))
                        .unwrap_or_else(|| "已发起 Codex 登录流程，请在浏览器中完成授权。".into());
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
                            text: format!("发起 Codex 登录失败: {err:#}"),
                        },
                    );
                }
            }
        });
    }

    /// 关闭一个 GUI 会话页签（停止活动进程并标记 `is_open_tab = false`，历史快照保留）。
    pub fn close_tab(self: &Arc<Self>, id: &AgentSessionId) {
        let removed = self.sessions.write().remove(id);
        self.persist.set_tab_open(id.clone(), false);
        let Some(slot) = removed else {
            return;
        };
        let (project_id, cwd) = {
            let st = slot.state.read();
            (st.project_id.clone(), st.cwd.clone())
        };
        let is_ephemeral = slot.ephemeral;
        let sid_str = id.as_str().to_string();
        if let Some(abort) = slot.pump_abort.lock().take() {
            abort.abort();
        }
        let codex_pool = Arc::clone(&self.codex_pool);
        let agy_pool = Arc::clone(&self.agy_pool);
        self.runtime.spawn(async move {
            let mut guard = slot.driver_handle.lock().await;
            match std::mem::replace(&mut *guard, ActiveDriverHandle::None) {
                ActiveDriverHandle::Codex { thread_id } => {
                    codex_pool.detach_thread(&thread_id).await;
                }
                ActiveDriverHandle::Claude(proc_arc) => {
                    proc_arc.shutdown().await;
                }
                ActiveDriverHandle::Agy { session_id } => {
                    agy_pool.detach_session(&session_id).await;
                }
                ActiveDriverHandle::None => {}
            }
            drop(guard);
            if !is_ephemeral {
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = mt_project::git::cleanup_session_checkpoints(&cwd, &sid_str);
                })
                .await;
            }
        });
        self.emit_structural(id, &project_id, None);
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

    /// 应用退出时优雅关闭全部 Claude 子进程与共享 Codex / Agy 池，并刷盘待写补丁。
    pub fn shutdown_all(&self) {
        let slots: Vec<Arc<SessionSlot>> = self.sessions.write().drain().map(|(_, s)| s).collect();
        let codex_pool = Arc::clone(&self.codex_pool);
        let agy_pool = Arc::clone(&self.agy_pool);
        let _ = self.runtime.block_on(async move {
            for slot in slots {
                if let Some(abort) = slot.pump_abort.lock().take() {
                    abort.abort();
                }
                let mut guard = slot.driver_handle.lock().await;
                if let ActiveDriverHandle::Claude(proc_arc) =
                    std::mem::replace(&mut *guard, ActiveDriverHandle::None)
                {
                    proc_arc.shutdown().await;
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
        match &*handle_guard {
            ActiveDriverHandle::Claude(p) if p.is_alive() => return Ok(()),
            ActiveDriverHandle::Codex { .. } | ActiveDriverHandle::Agy { .. }
                if slot.state.read().status != AgentRunStatus::Detached =>
            {
                return Ok(());
            }
            _ => {}
        }

        let (driver, cwd, resume_id, model, effort, mode) = {
            let st = slot.state.read();
            (
                st.driver,
                st.cwd.clone(),
                st.cli_session_id.clone(),
                st.model.clone(),
                st.reasoning_effort.clone(),
                st.permission_mode,
            )
        };
        let fork = {
            let mut pf = slot.pending_fork.write();
            let v = *pf;
            *pf = false;
            v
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

        match driver {
            AgentDriverKind::CodexAppServer => {
                let res = self
                    .codex_pool
                    .attach_thread(
                        &cwd,
                        resume_id.as_deref(),
                        fork,
                        model.as_deref(),
                        mode,
                        slot.ephemeral,
                        drv_tx,
                    )
                    .await
                    .context("连接 Codex app-server 失败")?;

                *handle_guard = ActiveDriverHandle::Codex {
                    thread_id: res.thread_id.clone(),
                };
                drop(handle_guard);

                if !res.history_turns.is_empty() {
                    self.apply_driver_event(
                        id,
                        DriverEvent::HistoryLoaded {
                            cli_session_id: res.thread_id.clone(),
                            turns: res.history_turns,
                        },
                    );
                }
                self.apply_driver_event(
                    id,
                    DriverEvent::Initialized {
                        cli_session_id: Some(res.thread_id),
                        model: res.model,
                        effort: res.effort,
                        permission_mode: res.permission_mode,
                        models: res.models,
                        efforts: Vec::new(),
                        commands: res.commands,
                        skills: res.skills,
                    },
                );
            }
            AgentDriverKind::ClaudeStream => {
                let claude_bin = self.binaries.read().claude_path.clone();
                let res = ClaudeSessionProcess::spawn_and_initialize(
                    claude_bin.as_deref(),
                    &cwd,
                    resume_id.as_deref(),
                    fork,
                    model.as_deref(),
                    effort.as_deref(),
                    mode,
                    drv_tx,
                )
                .await
                .context("启动 Claude Code 失败")?;

                *handle_guard = ActiveDriverHandle::Claude(res.process);
                drop(handle_guard);

                self.apply_driver_event(
                    id,
                    DriverEvent::Initialized {
                        cli_session_id: resume_id,
                        model: None,
                        effort: None,
                        permission_mode: res.permission_mode,
                        models: res.models,
                        efforts: Vec::new(),
                        commands: res.commands,
                        skills: res.skills,
                    },
                );
            }
            AgentDriverKind::AgyAcp => {
                let res = self
                    .agy_pool
                    .attach_session(
                        &cwd,
                        resume_id.as_deref(),
                        fork,
                        model.as_deref(),
                        effort.as_deref(),
                        mode,
                        drv_tx,
                    )
                    .await
                    .context("连接 Antigravity (agy acp) 失败")?;

                *handle_guard = ActiveDriverHandle::Agy {
                    session_id: res.session_id.clone(),
                };
                drop(handle_guard);

                self.apply_driver_event(
                    id,
                    DriverEvent::Initialized {
                        cli_session_id: Some(res.session_id),
                        model: res.model,
                        effort: res.effort,
                        permission_mode: res.permission_mode,
                        models: res.models,
                        efforts: res.efforts,
                        commands: res.commands,
                        skills: res.skills,
                    },
                );
            }
        }

        Ok(())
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

        let (effects, project_id, persist_patch, flush_immediately, next_queued) = {
            let mut st = slot.state.write();
            let effects = reduce_events_batch(&mut st, events);
            let next_queued = if effects.flush_queue && !st.queue_paused && !st.queued_prompts.is_empty() {
                Some(st.queued_prompts.remove(0))
            } else {
                None
            };
            let persist_patch =
                ThreadWritePatch::from_delta(&st, &effects.persist_delta, true, slot.tab_order);
            let flush_immediately = effects.persist_delta.flush_immediately;
            (
                effects,
                st.project_id.clone(),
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
        if is_turn_completed {
            if let Some(cp) = slot.active_checkpoint.write().take() {
                let cwd = slot.state.read().cwd.clone();
                let mgr = Arc::clone(self);
                let sid = id.clone();
                self.runtime.spawn(async move {
                    let after_ref = format!(
                        "refs/miniterm/checkpoints/{}/turn-{}-after",
                        sid.as_str(),
                        cp.turn_seq
                    );
                    let after_ref_clone = after_ref.clone();
                    let cwd_clone = cwd.clone();
                    if let Ok(Ok(after_snap)) = tokio::task::spawn_blocking(move || {
                        mt_project::git::create_checkpoint_snapshot_detailed(&cwd_clone, &after_ref_clone)
                    })
                    .await
                    {
                        if after_snap.tree_oid != cp.before_tree {
                            let should_set = mgr
                                .sessions
                                .read()
                                .get(&sid)
                                .map(|s| {
                                    s.state
                                        .read()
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
                                        diff: TurnDiffRef::GitCheckpoint {
                                            before_ref: cp.before_ref,
                                            after_ref: Some(after_ref),
                                            before_tree: cp.before_tree,
                                            after_tree: Some(after_snap.tree_oid),
                                            skipped_large_files: skipped,
                                        },
                                    },
                                );
                            }
                        }
                    }
                });
            }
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

        if let Some(queued) = next_queued {
            self.send_submission(id, queued);
        }
    }

    fn apply_driver_event(self: &Arc<Self>, id: &AgentSessionId, event: DriverEvent) {
        self.apply_driver_events_batch(id, vec![event]);
    }

    fn next_tab_order(&self, project_id: &str) -> i64 {
        self.sessions
            .read()
            .values()
            .filter(|s| s.state.read().project_id == project_id)
            .map(|s| s.tab_order)
            .max()
            .map(|m| m + 1)
            .unwrap_or(0)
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
                });
            }
            if let Some(last) = turns.last_mut() {
                last.items
                    .push(mt_app_core::agent_session::TimelineItem::AssistantText {
                        id: format!("hist-a-{idx}"),
                        markdown: m.content,
                        finished: true,
                    });
            }
        }
    }
    Some(turns)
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
