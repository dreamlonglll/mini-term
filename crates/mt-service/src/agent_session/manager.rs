//! GUI Agent Session 编排管理器（无 GPUI，纯服务运行时）。
//!
//! 统筹会话状态表、Codex 共享池、Antigravity ACP 共享池、Claude 单会话进程、队列自动冲刷、
//! 非侵入 Git Checkpoint、`agent_sessions.db` 持久化以及向宿主（`AppStore` / 无头测试）发射增量更新事件。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow};
use mt_ai::AgentKind;
use mt_app_core::agent_session::{
    AgentDriverKind, AgentRunStatus, AgentSessionId, AgentThreadState, ComposerSubmission,
    DriverEvent, InteractionReply, NoticeLevel, PermissionMode, SkillOption, StatusChangeNotice,
    TurnDiffRef, TurnStatus, is_skill_reload_command, reduce_event,
};
use parking_lot::RwLock;
use tokio::runtime::Handle;
use tokio::sync::{Mutex as AsyncMutex, mpsc};
use uuid::Uuid;

use super::agy::AgyAcpPool;
use super::claude::ClaudeSessionProcess;
use super::codex::CodexServerPool;
use super::store::AgentSessionDb;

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
}

struct SessionSlot {
    state: RwLock<AgentThreadState>,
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

/// 进程级 GUI Agent Session 管理器。
pub struct AgentSessionManager {
    db: Arc<AgentSessionDb>,
    codex_pool: Arc<CodexServerPool>,
    agy_pool: Arc<AgyAcpPool>,
    binaries: RwLock<DriverBinaryConfig>,
    sessions: RwLock<HashMap<AgentSessionId, Arc<SessionSlot>>>,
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
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let codex_pool = Arc::new(CodexServerPool::new(binaries.codex_path.clone()));
        let agy_pool = Arc::new(AgyAcpPool::new(binaries.agy_path.clone()));
        let mgr = Arc::new(Self {
            db,
            codex_pool,
            agy_pool,
            binaries: RwLock::new(binaries),
            sessions: RwLock::new(HashMap::new()),
            events_tx,
            events_rx: parking_lot::Mutex::new(Some(events_rx)),
            runtime,
        });
        mgr.restore_persisted_open_tabs();
        mgr
    }

    /// 取出唯一的事件接收端（由 `AppStore` 启动单条前台泵消费）。
    pub fn take_event_receiver(&self) -> Option<mpsc::UnboundedReceiver<AgentManagerEvent>> {
        self.events_rx.lock().take()
    }

    /// 启动时从 `agent_sessions.db` 惰性恢复全部未关闭页签（零子进程开销）。
    fn restore_persisted_open_tabs(self: &Arc<Self>) {
        let loaded = match self.db.load_all_open_tabs() {
            Ok(v) => v,
            Err(err) => {
                tracing::warn!(error = %err, "读取已打开 GUI 会话页签失败");
                return;
            }
        };
        let mut ids = Vec::with_capacity(loaded.len());
        let mut map = self.sessions.write();
        for (idx, state) in loaded.into_iter().enumerate() {
            let id = state.id.clone();
            ids.push(id.clone());
            let slot = Arc::new(SessionSlot {
                state: RwLock::new(state),
                driver_handle: AsyncMutex::new(ActiveDriverHandle::None),
                pending_fork: RwLock::new(false),
                ephemeral: false,
                tab_order: idx as i64,
                active_checkpoint: RwLock::new(None),
                pump_abort: parking_lot::Mutex::new(None),
            });
            map.insert(id, slot);
        }
        drop(map);
        for sid in ids {
            self.refresh_skills(&sid);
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
        let _ = self.db.save_thread(&state, true, tab_order);

        let slot = Arc::new(SessionSlot {
            state: RwLock::new(state.clone()),
            driver_handle: AsyncMutex::new(ActiveDriverHandle::None),
            pending_fork: RwLock::new(false),
            ephemeral: req.ephemeral,
            tab_order,
            active_checkpoint: RwLock::new(None),
            pump_abort: parking_lot::Mutex::new(None),
        });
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
        let _ = self.db.save_thread(&state, true, tab_order);

        let slot = Arc::new(SessionSlot {
            state: RwLock::new(state.clone()),
            driver_handle: AsyncMutex::new(ActiveDriverHandle::None),
            pending_fork: RwLock::new(req.fork),
            ephemeral: false,
            tab_order,
            active_checkpoint: RwLock::new(None),
            pump_abort: parking_lot::Mutex::new(None),
        });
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

    /// 发送用户消息（运行中支持 Steer 或入队 Queue；冷态自动重连/续接）。
    pub fn send_submission(self: &Arc<Self>, id: &AgentSessionId, submission: ComposerSubmission) {
        let Some(slot) = self.sessions.read().get(id).cloned() else {
            return;
        };

        let (is_working, can_steer, project_id) = {
            let st = slot.state.read();
            (
                st.status == AgentRunStatus::Working,
                st.capabilities.can_steer,
                st.project_id.clone(),
            )
        };

        if is_working && (!submission.steer || !can_steer) {
            slot.state.write().queued_prompts.push(submission);
            self.emit_event(AgentManagerEvent {
                session_id: id.clone(),
                project_id,
                structural_changed: false,
                content_changed: true,
                status_notice: None,
            });
            return;
        }

        let mgr = Arc::clone(self);
        let sid = id.clone();
        self.runtime.spawn(async move {
            if let Err(err) = mgr.send_submission_async(&sid, submission).await {
                let now_ms = chrono::Utc::now().timestamp_millis();
                mgr.apply_driver_event(
                    &sid,
                    DriverEvent::TurnCompleted {
                        outcome: mt_app_core::agent_session::TurnOutcome::Failed,
                        error: Some(mt_app_core::agent_session::AgentErrorInfo {
                            code: "send_failed".into(),
                            message: format!("发送失败: {err:#}"),
                            auth_required: false,
                        }),
                        cost_usd: None,
                        now_ms,
                    },
                );
            }
        });
    }

    /// 供无头测试与内部任务直接 await 的发送入口。
    pub async fn send_submission_async(
        self: &Arc<Self>,
        id: &AgentSessionId,
        submission: ComposerSubmission,
    ) -> Result<()> {
        let slot = self
            .sessions
            .read()
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow!("会话不存在: {id}"))?;

        let (is_working, driver_kind, cwd, model, effort, mode, active_turn_id) = {
            let st = slot.state.read();
            (
                st.status == AgentRunStatus::Working,
                st.driver,
                st.cwd.clone(),
                st.model.clone(),
                st.reasoning_effort.clone(),
                st.permission_mode,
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

        // 先确保底层协议已握手就绪
        self.ensure_connected(id).await?;

        let now_ms = chrono::Utc::now().timestamp_millis();
        let next_seq = slot.state.read().turns.last().map(|t| t.seq + 1).unwrap_or(1);

        // 后台拍非侵入 Git before checkpoint（失败静默跳过，不阻断对话）
        if !slot.ephemeral {
            let cp_cwd = cwd.clone();
            let cp_ref = format!("refs/miniterm/checkpoints/{}/turn-{next_seq}-before", id.as_str());
            let cp_ref_clone = cp_ref.clone();
            if let Ok(Ok(tree_oid)) = tokio::task::spawn_blocking(move || {
                mt_project::git::create_checkpoint_snapshot(&cp_cwd, &cp_ref_clone)
            })
            .await
            {
                *slot.active_checkpoint.write() = Some(PendingCheckpoint {
                    turn_seq: next_seq,
                    before_ref: cp_ref,
                    before_tree: tree_oid,
                });
            }
        }

        // 乐观写入用户气泡与 Working 态，让界面零延迟反馈
        self.apply_driver_event(
            id,
            DriverEvent::TurnStarted {
                turn_id: format!("optimistic-{next_seq}"),
                user_submission: Some(submission.clone()),
                now_ms,
            },
        );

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
                    .await?;
                if let Some(last) = slot.state.write().turns.last_mut() {
                    if last.id.starts_with("optimistic-") {
                        last.id = real_turn_id;
                    }
                }
                if is_skill_reload_command(&submission.text) {
                    self.refresh_skills(id);
                }
                Ok(())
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
    }

    /// 响应权限审批或提问表单。
    pub fn reply_interaction(self: &Arc<Self>, id: &AgentSessionId, reply: InteractionReply) {
        let mgr = Arc::clone(self);
        let sid = id.clone();
        self.runtime.spawn(async move {
            if let Err(err) = mgr.reply_interaction_async(&sid, reply).await {
                mgr.apply_driver_event(
                    &sid,
                    DriverEvent::Notice {
                        level: NoticeLevel::Error,
                        text: format!("回复审批失败: {err:#}"),
                    },
                );
            }
        });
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
        let cwd = slot.state.read().cwd.clone();

        let (req_id, denied) = match &reply {
            InteractionReply::Approval {
                request_id,
                decision,
            } => (
                request_id.clone(),
                matches!(
                    decision,
                    mt_app_core::agent_session::ApprovalDecision::Deny { .. }
                        | mt_app_core::agent_session::ApprovalDecision::CancelTurn
                ),
            ),
            InteractionReply::QuestionAnswers { request_id, .. } => (request_id.clone(), false),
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
            },
        );
        Ok(())
    }

    /// 中途打断当前正在执行的回合。
    pub fn interrupt(self: &Arc<Self>, id: &AgentSessionId) {
        let mgr = Arc::clone(self);
        let sid = id.clone();
        self.runtime.spawn(async move {
            let _ = mgr.interrupt_async(&sid).await;
        });
    }

    pub async fn interrupt_async(self: &Arc<Self>, id: &AgentSessionId) -> Result<()> {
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
        let (project_id, snapshot) = {
            let mut st = slot.state.write();
            st.title = trimmed;
            st.custom_title = true;
            st.updated_at_ms = chrono::Utc::now().timestamp_millis();
            (st.project_id.clone(), st.clone())
        };
        let _ = self.db.save_thread(&snapshot, true, slot.tab_order);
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
            st.project_id.clone()
        };
        self.emit_event(AgentManagerEvent {
            session_id: id.clone(),
            project_id,
            structural_changed: false,
            content_changed: true,
            status_notice: None,
        });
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

    /// 回滚工作区至某回合执行前的隐式 Checkpoint。
    pub fn rewind_turn(&self, id: &AgentSessionId, turn_seq: u64) -> Result<usize> {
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
        let Some(TurnDiffRef::GitCheckpoint {
            before_tree,
            after_tree,
            ..
        }) = &turn.turn_diff
        else {
            anyhow::bail!("该回合没有可回滚的 Git Checkpoint");
        };
        mt_project::git::restore_checkpoint_tree(&st.cwd, before_tree, after_tree.as_deref())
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
        let _ = self.db.set_tab_open(id, false);
        let Some(slot) = removed else {
            return;
        };
        let project_id = slot.state.read().project_id.clone();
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
        let _ = self.db.delete_project_threads(project_id);
    }

    /// 应用退出时优雅关闭全部 Claude 子进程与共享 Codex / Agy 池。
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

        // 启动单会话事件泵：持续把驱动事件送进 reducer
        let mgr = Arc::clone(self);
        let pump_sid = id.clone();
        let pump_handle = self.runtime.spawn(async move {
            while let Some(ev) = drv_rx.recv().await {
                mgr.apply_driver_event(&pump_sid, ev);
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

    fn apply_driver_event(self: &Arc<Self>, id: &AgentSessionId, event: DriverEvent) {
        let Some(slot) = self.sessions.read().get(id).cloned() else {
            return;
        };

        let is_turn_completed = matches!(event, DriverEvent::TurnCompleted { .. });
        let is_process_exited = matches!(event, DriverEvent::ProcessExited { .. });

        let (effects, project_id, persist_snap, next_queued) = {
            let mut st = slot.state.write();
            let effects = reduce_event(&mut st, event);
            let next_queued = if effects.flush_queue && !st.queued_prompts.is_empty() {
                Some(st.queued_prompts.remove(0))
            } else {
                None
            };
            let persist_snap = effects.persist_dirty.then(|| st.clone());
            (effects, st.project_id.clone(), persist_snap, next_queued)
        };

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
                    if let Ok(Ok(after_tree)) = tokio::task::spawn_blocking(move || {
                        mt_project::git::create_checkpoint_snapshot(&cwd_clone, &after_ref_clone)
                    })
                    .await
                    {
                        if after_tree != cp.before_tree {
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
                                mgr.apply_driver_event(
                                    &sid,
                                    DriverEvent::TurnDiffUpdated {
                                        diff: TurnDiffRef::GitCheckpoint {
                                            before_ref: cp.before_ref,
                                            after_ref: Some(after_ref),
                                            before_tree: cp.before_tree,
                                            after_tree: Some(after_tree),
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

        if let Some(snap) = persist_snap {
            let _ = self.db.save_thread(&snap, true, slot.tab_order);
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
