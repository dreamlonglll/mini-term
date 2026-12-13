//! GUI Agent Session 持久化存储（`{active_data_dir}/agent_sessions.db`，rusqlite WAL）
//! 与专用后台合并写线程（[`AgentPersistWriter`]）。
//!
//! 严格独立于 `config.db` 与 `layout.db`：
//! - Schema v5 采用条目级 `agent_items` 表 + 回合元数据表 `agent_turns`，单次工具事件
//!   只 upsert 受影响的条目，写盘量 O(1)，与会话总回合数无关（P0-2）；
//! - 专用 OS 写线程按会话 300ms 合并增量补丁，回合结束 / 审批 / 进程退出 / 应用退出时
//!   立即刷盘，不在 tokio 工作线程上同步写 SQLite；
//! - 损坏时自动挪为 `.corrupt` 并重建空库；打不开磁盘则退回内存库，不阻断主界面。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use mt_app_core::agent_session::{
    AgentDriverKind, AgentRunStatus, AgentSessionId, AgentThreadState, AgentTurn, ComposerDraft,
    DriverSessionPreset, ForkOrigin, HistoryFindEntry, MessageAttachment, PendingRewind,
    PermissionMode, PersistDelta, RailOutlineEntry, ThreadUsageSummary, TimelineItem, ToolStatus,
    TurnDiffRef, TurnStatus, apply_thread_extras, assistant_reply_prose, count_turn_matches,
    encode_thread_extras, estimate_turn_visual_rows, rail_message_preview,
};
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};

const DB_FILE_NAME: &str = "agent_sessions.db";
const SCHEMA_VERSION: i64 = 8;
const COALESCE_WINDOW: Duration = Duration::from_millis(300);

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS agent_threads (
    id               TEXT PRIMARY KEY,
    project_id       TEXT NOT NULL,
    driver           TEXT NOT NULL,
    cwd              TEXT NOT NULL,
    worktree_branch  TEXT,
    cli_session_id   TEXT,
    title            TEXT NOT NULL,
    custom_title     INTEGER NOT NULL DEFAULT 0,
    model            TEXT,
    reasoning_effort TEXT,
    permission_mode  TEXT NOT NULL DEFAULT 'manual',
    is_open_tab      INTEGER NOT NULL DEFAULT 1,
    tab_order        INTEGER NOT NULL DEFAULT 0,
    usage_json       TEXT,
    pending_rewind   TEXT,
    extras_json      TEXT,
    fork_json        TEXT,
    created_at_ms    INTEGER NOT NULL,
    updated_at_ms    INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_agent_threads_project
    ON agent_threads(project_id, is_open_tab, tab_order);

CREATE INDEX IF NOT EXISTS idx_agent_threads_cli
    ON agent_threads(driver, cli_session_id);

CREATE TABLE IF NOT EXISTS agent_turns (
    thread_id       TEXT NOT NULL REFERENCES agent_threads(id) ON DELETE CASCADE,
    seq             INTEGER NOT NULL,
    turn_id         TEXT NOT NULL,
    status          TEXT NOT NULL,
    started_at_ms   INTEGER NOT NULL,
    completed_at_ms INTEGER,
    items_json      TEXT NOT NULL DEFAULT '[]',
    turn_diff_json  TEXT,
    cost_usd        REAL,
    cli_anchor      TEXT,
    PRIMARY KEY (thread_id, seq)
);

CREATE TABLE IF NOT EXISTS agent_items (
    thread_id  TEXT NOT NULL REFERENCES agent_threads(id) ON DELETE CASCADE,
    turn_seq   INTEGER NOT NULL,
    item_idx   INTEGER NOT NULL,
    item_id    TEXT NOT NULL,
    item_json  TEXT NOT NULL,
    PRIMARY KEY (thread_id, turn_seq, item_idx)
);

CREATE INDEX IF NOT EXISTS idx_agent_items_thread_turn
    ON agent_items(thread_id, turn_seq, item_idx);

CREATE TABLE IF NOT EXISTS agent_drafts (
    thread_id     TEXT PRIMARY KEY REFERENCES agent_threads(id) ON DELETE CASCADE,
    draft_json    TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

-- v8：每家驱动最后一次的会话配置，新建会话时沿用（`DriverSessionPreset`）
CREATE TABLE IF NOT EXISTS agent_driver_presets (
    driver           TEXT PRIMARY KEY,
    model            TEXT,
    reasoning_effort TEXT,
    permission_mode  TEXT,
    updated_at_ms    INTEGER NOT NULL
);
";

/// 按回合逆序分页加载结果（§5.1：首屏 ~300 行 / 每页 ~200 行）。
#[derive(Clone, Debug)]
pub struct TurnsPage {
    /// 升序排列的本页回合列表。
    pub turns: Vec<AgentTurn>,
    /// 数据库中在 `earliest_seq` 之前是否仍有更早回合。
    pub has_more: bool,
    /// 本页最早一条回合的 `seq`。
    pub earliest_seq: Option<u64>,
    /// 该会话数据库中的总回合数。
    pub total_turns: usize,
}

/// 持久化写盘计数统计（供单测验证增量写盘量与回合总数无关）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WriteStats {
    pub transactions: u64,
    pub thread_writes: u64,
    pub turn_writes: u64,
    pub item_writes: u64,
}

#[derive(Default)]
struct AtomicWriteStats {
    transactions: AtomicU64,
    thread_writes: AtomicU64,
    turn_writes: AtomicU64,
    item_writes: AtomicU64,
}

impl AtomicWriteStats {
    fn snapshot(&self) -> WriteStats {
        WriteStats {
            transactions: self.transactions.load(Ordering::Relaxed),
            thread_writes: self.thread_writes.load(Ordering::Relaxed),
            turn_writes: self.turn_writes.load(Ordering::Relaxed),
            item_writes: self.item_writes.load(Ordering::Relaxed),
        }
    }

    fn reset(&self) {
        self.transactions.store(0, Ordering::Relaxed);
        self.thread_writes.store(0, Ordering::Relaxed);
        self.turn_writes.store(0, Ordering::Relaxed);
        self.item_writes.store(0, Ordering::Relaxed);
    }
}

/// 线程元数据行的轻量快照（不含 `turns`）。
#[derive(Clone, Debug)]
pub struct ThreadMetaRow {
    pub id: AgentSessionId,
    pub project_id: String,
    pub driver: AgentDriverKind,
    pub cwd: PathBuf,
    pub worktree_branch: Option<String>,
    pub cli_session_id: Option<String>,
    pub title: String,
    pub custom_title: bool,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub permission_mode: PermissionMode,
    pub is_open_tab: bool,
    pub tab_order: i64,
    pub usage: ThreadUsageSummary,
    pub pending_rewind: Option<PendingRewind>,
    /// 附加状态（模型目录、Plan 前模式、排队消息，见 `mt_app_core::agent_session::thread_extras`）。
    pub extras_json: Option<String>,
    /// 分叉来源（`ForkOrigin` 的 JSON，schema v7）。旧版本不认识这一列，读写都不碰它。
    pub fork_json: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl ThreadMetaRow {
    pub fn from_state(state: &AgentThreadState, is_open_tab: bool, tab_order: i64) -> Self {
        Self {
            id: state.id.clone(),
            project_id: state.project_id.clone(),
            driver: state.driver,
            cwd: state.cwd.clone(),
            worktree_branch: state.worktree_branch.clone(),
            cli_session_id: state.cli_session_id.clone(),
            title: state.title.clone(),
            custom_title: state.custom_title,
            model: state.model.clone(),
            reasoning_effort: state.reasoning_effort.clone(),
            permission_mode: state.permission_mode,
            is_open_tab,
            tab_order,
            usage: state.usage.clone(),
            pending_rewind: state.pending_rewind.clone(),
            extras_json: encode_thread_extras(state),
            fork_json: state
                .forked_from
                .as_ref()
                .and_then(|f| serde_json::to_string(f).ok()),
            created_at_ms: state.created_at_ms,
            updated_at_ms: state.updated_at_ms,
        }
    }
}

/// 单个回合元数据补丁（不含条目列表）。
#[derive(Clone, Debug)]
pub struct TurnMetaRow {
    pub seq: u64,
    pub turn_id: String,
    pub status: TurnStatus,
    pub started_at_ms: i64,
    pub completed_at_ms: Option<i64>,
    pub turn_diff: Option<TurnDiffRef>,
    pub cost_usd: Option<f64>,
    pub cli_anchor: Option<String>,
}

impl TurnMetaRow {
    pub fn from_turn(turn: &AgentTurn) -> Self {
        Self {
            seq: turn.seq,
            turn_id: turn.id.clone(),
            status: turn.status,
            started_at_ms: turn.started_at_ms,
            completed_at_ms: turn.completed_at_ms,
            turn_diff: turn.turn_diff.clone(),
            cost_usd: turn.cost_usd,
            cli_anchor: turn.cli_anchor.clone(),
        }
    }
}

/// 「从 `from_seq` 起整段替换」：删掉库里该会话 `seq >= from_seq` 的全部回合与条目，再写入 `turns`。
///
/// ⚠️ 内存里的 [`AgentThreadState::turns`] 可能只是分页载入的尾部（`has_older_turns`），
/// 所以整段替换绝不能从 0 开始删——那会把没载入的更早历史永久删掉。起点一律经
/// [`TurnsReplace::loaded_tail`] / [`TurnsReplace::truncate_from`] 算出。
#[derive(Clone, Debug)]
pub struct TurnsReplace {
    pub from_seq: u64,
    pub turns: Vec<AgentTurn>,
}

impl TurnsReplace {
    /// 用内存里已载入的回合替换库里对应的那一段：全部在内存时从头替换，
    /// 否则只从已载入的最早一个回合起替换。
    pub fn loaded_tail(state: &AgentThreadState) -> Self {
        let from_seq = if state.has_older_turns {
            // 有更早历史却一个回合都没载入：没有可替换的段，什么也不删
            state.turns.first().map_or(u64::MAX, |t| t.seq)
        } else {
            0
        };
        Self {
            from_seq,
            turns: state.turns.clone(),
        }
    }

    /// 截断：删掉 `seq >= from_seq` 的回合，不写入任何回合。
    pub fn truncate_from(from_seq: u64) -> Self {
        Self {
            from_seq,
            turns: Vec::new(),
        }
    }

    fn sql_from_seq(&self) -> i64 {
        i64::try_from(self.from_seq).unwrap_or(i64::MAX)
    }
}

/// 单个会话的增量持久化补丁，可在 300ms 窗口内与后续补丁原地合并。
#[derive(Clone, Debug)]
pub struct ThreadWritePatch {
    pub thread_id: AgentSessionId,
    pub thread_meta: Option<ThreadMetaRow>,
    pub replace_turns: Option<TurnsReplace>,
    pub turns: BTreeMap<u64, TurnMetaRow>,
    pub items: BTreeMap<(u64, usize), TimelineItem>,
}

impl ThreadWritePatch {
    /// 根据 reducer 产出的 [`PersistDelta`] 从当前状态抽取最小增量补丁。
    pub fn from_delta(
        state: &AgentThreadState,
        delta: &PersistDelta,
        is_open_tab: bool,
        tab_order: i64,
    ) -> Option<Self> {
        if delta.is_empty() {
            return None;
        }
        let thread_meta = delta
            .thread_meta
            .then(|| ThreadMetaRow::from_state(state, is_open_tab, tab_order));

        if delta.replace_all_turns {
            return Some(Self {
                thread_id: state.id.clone(),
                thread_meta,
                replace_turns: Some(TurnsReplace::loaded_tail(state)),
                turns: BTreeMap::new(),
                items: BTreeMap::new(),
            });
        }

        let mut turns = BTreeMap::new();
        for &seq in &delta.dirty_turns {
            if let Some(turn) = state.turns.iter().rev().find(|t| t.seq == seq) {
                turns.insert(seq, TurnMetaRow::from_turn(turn));
            }
        }

        let mut items = BTreeMap::new();
        for &(seq, idx) in &delta.dirty_items {
            if let Some(turn) = state.turns.iter().rev().find(|t| t.seq == seq)
                && let Some(item) = turn.items.get(idx)
            {
                items.insert((seq, idx), item.clone());
            }
        }

        if thread_meta.is_none() && turns.is_empty() && items.is_empty() {
            return None;
        }

        Some(Self {
            thread_id: state.id.clone(),
            thread_meta,
            replace_turns: None,
            turns,
            items,
        })
    }

    /// 线程元数据 + 内存里已载入的全部回合（分页载入时只覆盖已载入的那一段，见 [`TurnsReplace`]）。
    pub fn full_snapshot(state: &AgentThreadState, is_open_tab: bool, tab_order: i64) -> Self {
        Self {
            thread_id: state.id.clone(),
            thread_meta: Some(ThreadMetaRow::from_state(state, is_open_tab, tab_order)),
            replace_turns: Some(TurnsReplace::loaded_tail(state)),
            turns: BTreeMap::new(),
            items: BTreeMap::new(),
        }
    }

    /// 线程元数据 + 删掉 `seq >= from_seq` 的回合（「回到此处」截断）。更早的回合不动。
    pub fn truncate_from(
        state: &AgentThreadState,
        from_seq: u64,
        is_open_tab: bool,
        tab_order: i64,
    ) -> Self {
        Self {
            thread_id: state.id.clone(),
            thread_meta: Some(ThreadMetaRow::from_state(state, is_open_tab, tab_order)),
            replace_turns: Some(TurnsReplace::truncate_from(from_seq)),
            turns: BTreeMap::new(),
            items: BTreeMap::new(),
        }
    }

    pub fn meta_only(state: &AgentThreadState, is_open_tab: bool, tab_order: i64) -> Self {
        Self {
            thread_id: state.id.clone(),
            thread_meta: Some(ThreadMetaRow::from_state(state, is_open_tab, tab_order)),
            replace_turns: None,
            turns: BTreeMap::new(),
            items: BTreeMap::new(),
        }
    }

    pub fn merge_from(&mut self, other: Self) {
        if let Some(meta) = other.thread_meta {
            self.thread_meta = Some(meta);
        }
        if let Some(newer) = other.replace_turns {
            // 新的整段替换只覆盖 `seq >= newer.from_seq`：更早那部分里，旧替换写入的回合与
            // 之后排进来的增量仍然有效，不能一并丢掉。
            let cut = newer.from_seq;
            self.turns.retain(|seq, _| *seq < cut);
            self.items.retain(|(seq, _), _| *seq < cut);
            self.replace_turns = Some(match self.replace_turns.take() {
                Some(older) => {
                    let mut turns: Vec<AgentTurn> =
                        older.turns.into_iter().filter(|t| t.seq < cut).collect();
                    turns.extend(newer.turns);
                    TurnsReplace {
                        from_seq: older.from_seq.min(cut),
                        turns,
                    }
                }
                None => newer,
            });
        } else {
            for (seq, turn) in other.turns {
                self.turns.insert(seq, turn);
            }
            for (key, item) in other.items {
                self.items.insert(key, item);
            }
        }
    }
}

/// `agent_sessions.db` 的线程安全句柄。
pub struct AgentSessionDb {
    conn: Mutex<Connection>,
    stats: AtomicWriteStats,
}

impl AgentSessionDb {
    /// 打开 `{data_dir}/agent_sessions.db`；若损坏则归档为 `.corrupt` 后重建；
    /// 磁盘完全不可写时兜底退回内存库。
    pub fn open_or_fallback(data_dir: &Path) -> Self {
        let path = data_dir.join(DB_FILE_NAME);
        match Self::open_path(&path) {
            Ok(db) => db,
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "打开 agent_sessions.db 失败，尝试挪走损坏文件后重建"
                );
                let corrupt = path.with_extension("db.corrupt");
                let _ = fs::rename(&path, &corrupt);
                let _ = fs::remove_file(path.with_extension("db-wal"));
                let _ = fs::remove_file(path.with_extension("db-shm"));
                Self::open_path(&path).unwrap_or_else(|err2| {
                    tracing::error!(
                        error = %err2,
                        "重建 agent_sessions.db 仍失败，本次 GUI 会话状态仅保留在内存"
                    );
                    Self::open_in_memory().expect("in-memory sqlite")
                })
            }
        }
    }

    pub fn open_path(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let conn =
            Connection::open(path).with_context(|| format!("open sqlite {}", path.display()))?;
        init_connection(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            stats: AtomicWriteStats::default(),
        })
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        init_connection(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            stats: AtomicWriteStats::default(),
        })
    }

    pub fn write_stats(&self) -> WriteStats {
        self.stats.snapshot()
    }

    pub fn reset_write_stats(&self) {
        self.stats.reset();
    }

    /// 在单个事务内应用一组已合并的增量补丁。
    pub fn apply_patches(&self, patches: &[ThreadWritePatch]) -> Result<()> {
        if patches.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;

        let mut thread_writes = 0u64;
        let mut turn_writes = 0u64;
        let mut item_writes = 0u64;

        for patch in patches {
            let tid = patch.thread_id.as_str();
            if let Some(meta) = &patch.thread_meta {
                upsert_thread_meta_tx(&tx, meta)?;
                thread_writes += 1;
            }
            if let Some(replace) = &patch.replace_turns {
                let from = replace.sql_from_seq();
                tx.execute(
                    "DELETE FROM agent_items WHERE thread_id = ?1 AND turn_seq >= ?2",
                    params![tid, from],
                )?;
                tx.execute(
                    "DELETE FROM agent_turns WHERE thread_id = ?1 AND seq >= ?2",
                    params![tid, from],
                )?;
                for turn in &replace.turns {
                    upsert_turn_meta_tx(&tx, tid, &TurnMetaRow::from_turn(turn))?;
                    turn_writes += 1;
                    for (idx, item) in turn.items.iter().enumerate() {
                        upsert_item_tx(&tx, tid, turn.seq, idx, item)?;
                        item_writes += 1;
                    }
                }
            }
            for turn in patch.turns.values() {
                upsert_turn_meta_tx(&tx, tid, turn)?;
                turn_writes += 1;
            }
            for ((seq, idx), item) in &patch.items {
                upsert_item_tx(&tx, tid, *seq, *idx, item)?;
                item_writes += 1;
            }
        }

        tx.commit()?;
        self.stats.transactions.fetch_add(1, Ordering::Relaxed);
        self.stats
            .thread_writes
            .fetch_add(thread_writes, Ordering::Relaxed);
        self.stats
            .turn_writes
            .fetch_add(turn_writes, Ordering::Relaxed);
        self.stats
            .item_writes
            .fetch_add(item_writes, Ordering::Relaxed);
        Ok(())
    }

    /// 保存或更新会话线程本体及其全部回合快照（兼容旧入口，内部走 `agent_items`）。
    pub fn save_thread(
        &self,
        state: &AgentThreadState,
        is_open_tab: bool,
        tab_order: i64,
    ) -> Result<()> {
        let patch = ThreadWritePatch::full_snapshot(state, is_open_tab, tab_order);
        self.apply_patches(&[patch])
    }

    /// 标记页签开关状态（关闭页签时不删历史快照，方便后续再次续接）。
    pub fn set_tab_open(&self, id: &AgentSessionId, is_open_tab: bool) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "UPDATE agent_threads SET is_open_tab = ?2 WHERE id = ?1",
            params![id.as_str(), i64::from(is_open_tab)],
        )?;
        Ok(())
    }

    /// 按项目移除全部会话（项目被删除时清理）。
    pub fn delete_project_threads(&self, project_id: &str) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "DELETE FROM agent_threads WHERE project_id = ?1",
            params![project_id],
        )?;
        Ok(())
    }

    /// 加载全部处于「上次未关闭页签」状态的会话（全量回合，保留兼容入口）。
    pub fn load_all_open_tabs(&self) -> Result<Vec<AgentThreadState>> {
        self.load_all_open_tabs_inner(None)
    }

    /// §5.1：按首屏视觉行数预算（如 300 行）分页加载全部未关闭页签，超长历史按需向上翻页加载。
    pub fn load_all_open_tabs_paged(
        &self,
        initial_row_budget: usize,
    ) -> Result<Vec<AgentThreadState>> {
        self.load_all_open_tabs_inner(Some(initial_row_budget))
    }

    fn load_all_open_tabs_inner(
        &self,
        initial_row_budget: Option<usize>,
    ) -> Result<Vec<AgentThreadState>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, project_id, driver, cwd, worktree_branch, cli_session_id,
                    title, custom_title, model, reasoning_effort, permission_mode, usage_json,
                    created_at_ms, updated_at_ms, pending_rewind, extras_json, fork_json
             FROM agent_threads
             WHERE is_open_tab = 1
             ORDER BY project_id ASC, tab_order ASC, created_at_ms ASC",
        )?;
        let rows = stmt.query_map([], map_thread_row)?;
        let mut out = Vec::new();
        for row in rows {
            let mut state = row?;
            if let Some(budget) = initial_row_budget {
                let page = load_turns_page_conn(&conn, &state.id, None, budget)?;
                state.turns = page.turns;
                state.has_older_turns = page.has_more;
            } else {
                state.turns = load_turns(&conn, &state.id)?;
                state.has_older_turns = false;
            }
            out.push(state);
        }
        Ok(out)
    }

    /// 按回合逆序分页加载 `before_seq` 之前的回合（§5.1），直到估算行数达到 `row_budget` 或到达起点。
    pub fn load_turns_page(
        &self,
        thread_id: &AgentSessionId,
        before_seq: Option<u64>,
        row_budget: usize,
    ) -> Result<TurnsPage> {
        let conn = self.conn.lock();
        load_turns_page_conn(&conn, thread_id, before_seq, row_budget)
    }

    /// 已加载窗口之前（`seq < before_seq`）各回合的用户消息大纲（rail 覆盖整个会话，R5#3）：
    /// 每条带该回合最后一条主线回复的预览。只解码用户消息与助手正文两类条目。
    pub fn user_message_outline(
        &self,
        thread_id: &AgentSessionId,
        before_seq: u64,
    ) -> Result<Vec<RailOutlineEntry>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT i.turn_seq, t.started_at_ms, i.item_json
             FROM agent_items i
             JOIN agent_turns t ON t.thread_id = i.thread_id AND t.seq = i.turn_seq
             WHERE i.thread_id = ?1 AND i.turn_seq < ?2
               AND (i.item_json LIKE '%\"kind\":\"userMessage\"%'
                    OR i.item_json LIKE '%\"kind\":\"assistantText\"%')
             ORDER BY i.turn_seq ASC, i.item_idx ASC",
        )?;
        let rows = stmt
            .query_map(params![thread_id.as_str(), before_seq as i64], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut out: Vec<RailOutlineEntry> = Vec::new();
        // 本回合的用户消息在 out 里的起点：回复预览填给它们
        let mut turn_start = 0usize;
        let mut current_seq: Option<u64> = None;
        for (seq, started_at, raw) in rows {
            let seq = seq.max(0) as u64;
            if current_seq != Some(seq) {
                current_seq = Some(seq);
                turn_start = out.len();
            }
            match decode_item_json(&raw) {
                Some(TimelineItem::UserMessage {
                    id,
                    text,
                    attachments,
                    ..
                }) => out.push(RailOutlineEntry {
                    message_id: format!("{seq}-{id}"),
                    turn_seq: seq,
                    text: rail_message_preview(&text),
                    has_images: attachments
                        .iter()
                        .any(|a| matches!(a, MessageAttachment::LocalImage { .. })),
                    timestamp_ms: started_at,
                    reply: String::new(),
                }),
                Some(TimelineItem::AssistantText {
                    markdown,
                    parent_tool_use_id: None,
                    ..
                }) => {
                    let prose = assistant_reply_prose(&markdown);
                    if !prose.is_empty() {
                        for entry in &mut out[turn_start..] {
                            entry.reply = prose.clone();
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(out)
    }

    /// 整段历史查找（R5#30，orca `agentSession.find`）：库里各个已结束回合里查找能看到的正文
    /// （用户消息与最终回复）各有几处命中，按回合 / 条目顺序。`needle` 是 `fold_query` 的结果。
    /// 只解码用户消息与助手正文两类条目（最终回复只看助手正文就判得出来）。
    pub fn find_history(
        &self,
        thread_id: &AgentSessionId,
        needle: &str,
    ) -> Result<Vec<HistoryFindEntry>> {
        if needle.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT t.seq, t.status, i.item_json
             FROM agent_turns t
             JOIN agent_items i ON i.thread_id = t.thread_id AND i.turn_seq = t.seq
             WHERE t.thread_id = ?1
               AND (i.item_json LIKE '%\"kind\":\"userMessage\"%'
                    OR i.item_json LIKE '%\"kind\":\"assistantText\"%')
             ORDER BY t.seq ASC, i.item_idx ASC",
        )?;
        let rows = stmt
            .query_map(params![thread_id.as_str()], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut out = Vec::new();
        let mut current: Option<(u64, TurnStatus)> = None;
        let mut items: Vec<TimelineItem> = Vec::new();
        let mut flush = |turn: Option<(u64, TurnStatus)>, items: &mut Vec<TimelineItem>| {
            if let Some((seq, status)) = turn {
                out.extend(count_turn_matches(seq, status, items, needle));
            }
            items.clear();
        };
        for (seq, status, raw) in rows {
            let seq = seq.max(0) as u64;
            if current.map(|(s, _)| s) != Some(seq) {
                flush(current, &mut items);
                current = Some((seq, serde_json::from_str(&status).unwrap_or_default()));
            }
            if let Some(item) = decode_item_json(&raw) {
                items.push(item);
            }
        }
        flush(current, &mut items);
        Ok(out)
    }

    /// 只读的历史窗口（R5#30，orca `historyWindow.open(sequence)`）：以 `end_seq`（含）结尾的一页
    /// 回合，不并进会话状态；实时尾部照常在后面读。
    pub fn load_history_window(
        &self,
        thread_id: &AgentSessionId,
        end_seq: u64,
        row_budget: usize,
    ) -> Result<TurnsPage> {
        let conn = self.conn.lock();
        load_turns_page_conn(
            &conn,
            thread_id,
            Some(end_seq.saturating_add(1)),
            row_budget,
        )
    }

    /// 库里有没有这个会话（含已关掉的页签）：「Forked from」分隔线判断源会话还能不能打开。
    pub fn thread_exists(&self, id: &AgentSessionId) -> Result<bool> {
        let conn = self.conn.lock();
        Ok(conn
            .query_row(
                "SELECT 1 FROM agent_threads WHERE id = ?1",
                params![id.as_str()],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// 回写页签顺序：启动恢复时按 `(project_id, tab_order, created_at_ms)` 重新编过号，库里还是旧号，
    /// 不回写的话新开 / 分叉的会话会和某个没再写过元信息的旧页签撞号（B5 E2E：分叉与另一会话同为 17），
    /// 下次启动按撞号排序就乱了。值没变的行不写。
    pub fn renumber_tab_orders(&self, orders: &[(AgentSessionId, i64)]) -> Result<()> {
        if orders.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "UPDATE agent_threads SET tab_order = ?2 WHERE id = ?1 AND tab_order <> ?2",
            )?;
            for (id, order) in orders {
                stmt.execute(params![id.as_str(), order])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// 测试用：库里某会话的页签顺序。
    #[cfg(test)]
    pub fn tab_order_of(&self, id: &AgentSessionId) -> Result<Option<i64>> {
        let conn = self.conn.lock();
        Ok(conn
            .query_row(
                "SELECT tab_order FROM agent_threads WHERE id = ?1",
                params![id.as_str()],
                |r| r.get::<_, i64>(0),
            )
            .optional()?)
    }

    /// 按 id 读出一个会话（不论页签开没开），回合按首屏视觉行预算分页：重新打开已关掉的源会话用。
    pub fn load_thread_paged(
        &self,
        id: &AgentSessionId,
        initial_row_budget: usize,
    ) -> Result<Option<AgentThreadState>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, project_id, driver, cwd, worktree_branch, cli_session_id,
                    title, custom_title, model, reasoning_effort, permission_mode, usage_json,
                    created_at_ms, updated_at_ms, pending_rewind, extras_json, fork_json
             FROM agent_threads
             WHERE id = ?1",
        )?;
        let Some(mut state) = stmt
            .query_row(params![id.as_str()], map_thread_row)
            .optional()?
        else {
            return Ok(None);
        };
        let page = load_turns_page_conn(&conn, &state.id, None, initial_row_budget)?;
        state.turns = page.turns;
        state.has_older_turns = page.has_more;
        Ok(Some(state))
    }

    /// 分叉：把源会话里 `seq < before_seq` 的回合与条目整段复制到分叉会话名下（内存里只载入了
    /// 尾部那一段，更早的历史只在库里）。checkpoint 引用名里的源会话 id 换成分叉会话的。
    /// 分叉会话的线程行必须已经落盘（外键）。返回复制的回合数。
    pub fn copy_turns_before(
        &self,
        source: &AgentSessionId,
        fork: &AgentSessionId,
        before_seq: u64,
    ) -> Result<usize> {
        let before = i64::try_from(before_seq).unwrap_or(i64::MAX);
        let src = source.as_str();
        let dst = fork.as_str();
        let needle = format!("/{src}/");
        let replacement = format!("/{dst}/");
        let conn = self.conn.lock();
        let tx = conn.unchecked_transaction()?;
        let turns = tx.execute(
            "INSERT OR IGNORE INTO agent_turns (
                thread_id, seq, turn_id, status, started_at_ms, completed_at_ms, items_json,
                turn_diff_json, cost_usd, cli_anchor
             )
             SELECT ?2, seq, turn_id, status, started_at_ms, completed_at_ms, items_json,
                    replace(turn_diff_json, ?4, ?5), cost_usd, cli_anchor
             FROM agent_turns WHERE thread_id = ?1 AND seq < ?3",
            params![src, dst, before, needle, replacement],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO agent_items (thread_id, turn_seq, item_idx, item_id, item_json)
             SELECT ?2, turn_seq, item_idx, item_id, item_json
             FROM agent_items WHERE thread_id = ?1 AND turn_seq < ?3",
            params![src, dst, before],
        )?;
        tx.commit()?;
        Ok(turns)
    }

    /// 列出数据库中所有现存会话 ID（供孤儿清理参考）。
    pub fn list_all_thread_ids(&self) -> Result<HashSet<String>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare("SELECT id FROM agent_threads")?;
        let mut set = HashSet::new();
        for id in stmt.query_map([], |r| r.get::<_, String>(0))?.flatten() {
            set.insert(id);
        }
        Ok(set)
    }

    /// 按底层 CLI 会话 ID 查找已存记录（供「在 GUI 中续接历史」复用既有快照）。
    pub fn load_by_cli_session_id(
        &self,
        driver: AgentDriverKind,
        cli_session_id: &str,
    ) -> Result<Option<AgentThreadState>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, project_id, driver, cwd, worktree_branch, cli_session_id,
                    title, custom_title, model, reasoning_effort, permission_mode, usage_json,
                    created_at_ms, updated_at_ms, pending_rewind, extras_json, fork_json
             FROM agent_threads
             WHERE driver = ?1 AND cli_session_id = ?2
             ORDER BY updated_at_ms DESC
             LIMIT 1",
        )?;
        let opt = stmt
            .query_row(params![driver.key(), cli_session_id], map_thread_row)
            .optional()?;
        match opt {
            Some(mut state) => {
                state.turns = load_turns(&conn, &state.id)?;
                Ok(Some(state))
            }
            None => Ok(None),
        }
    }

    /// 保存或更新会话草稿；若草稿为空则自动清理记录（§5.6）。
    pub fn save_draft(&self, id: &AgentSessionId, draft: &ComposerDraft) -> Result<()> {
        if draft.is_empty() {
            return self.delete_draft(id);
        }
        let json = serde_json::to_string(draft)?;
        let conn = self.conn.lock();
        // 仅在目标会话行存在时写入（避免外键报错）
        let exists: bool = conn
            .query_row(
                "SELECT 1 FROM agent_threads WHERE id = ?1",
                params![id.as_str()],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if !exists {
            return Ok(());
        }
        conn.execute(
            "INSERT INTO agent_drafts (thread_id, draft_json, updated_at_ms)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(thread_id) DO UPDATE SET
                draft_json = excluded.draft_json,
                updated_at_ms = excluded.updated_at_ms",
            params![id.as_str(), json, draft.updated_at_ms],
        )?;
        Ok(())
    }

    /// 读取指定会话持久化的草稿。
    pub fn load_draft(&self, id: &AgentSessionId) -> Result<Option<ComposerDraft>> {
        let conn = self.conn.lock();
        let raw: Option<String> = conn
            .query_row(
                "SELECT draft_json FROM agent_drafts WHERE thread_id = ?1",
                params![id.as_str()],
                |r| r.get(0),
            )
            .optional()?;
        Ok(raw
            .as_deref()
            .and_then(|s| serde_json::from_str::<ComposerDraft>(s).ok())
            .filter(|d| !d.is_empty()))
    }

    /// 清除指定会话草稿。
    pub fn delete_draft(&self, id: &AgentSessionId) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "DELETE FROM agent_drafts WHERE thread_id = ?1",
            params![id.as_str()],
        )?;
        Ok(())
    }

    /// 记下某家驱动最后一次的会话配置（整行覆盖）。
    pub fn save_driver_preset(
        &self,
        driver: AgentDriverKind,
        preset: &DriverSessionPreset,
        updated_at_ms: i64,
    ) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO agent_driver_presets
                (driver, model, reasoning_effort, permission_mode, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(driver) DO UPDATE SET
                model = excluded.model,
                reasoning_effort = excluded.reasoning_effort,
                permission_mode = excluded.permission_mode,
                updated_at_ms = excluded.updated_at_ms",
            params![
                driver.key(),
                preset.model,
                preset.effort,
                preset.permission_mode.map(permission_mode_to_db),
                updated_at_ms
            ],
        )?;
        Ok(())
    }

    /// 读出各家驱动最后一次的会话配置。认不出的驱动行跳过；权限档按 [`permission_mode_from_db`]
    /// 宽容解析（更新版本写下的未知档按最保守的请求审批读）。
    pub fn load_driver_presets(&self) -> Result<HashMap<AgentDriverKind, DriverSessionPreset>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT driver, model, reasoning_effort, permission_mode FROM agent_driver_presets",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?;
        let mut out = HashMap::new();
        for row in rows {
            let (driver, model, effort, mode) = row?;
            let Some(driver) = AgentDriverKind::from_agent_key(&driver) else {
                continue;
            };
            out.insert(
                driver,
                DriverSessionPreset {
                    model,
                    effort,
                    permission_mode: mode.as_deref().map(permission_mode_from_db),
                },
            );
        }
        Ok(out)
    }
}

enum PersistCmd {
    Patch {
        patch: Box<ThreadWritePatch>,
        immediate: bool,
    },
    SetTabOpen {
        id: AgentSessionId,
        is_open_tab: bool,
    },
    DeleteProject {
        project_id: String,
    },
    SaveDraft {
        id: AgentSessionId,
        draft: ComposerDraft,
    },
    DeleteDraft {
        id: AgentSessionId,
    },
    SaveDriverPreset {
        driver: AgentDriverKind,
        preset: DriverSessionPreset,
        updated_at_ms: i64,
    },
    Flush(mpsc::Sender<()>),
    Shutdown(mpsc::Sender<()>),
}

/// 专用后台单写者：按会话 300ms 合并增量补丁，边界事件 / 退出时立即刷盘。
pub struct AgentPersistWriter {
    tx: mpsc::Sender<PersistCmd>,
    join: Mutex<Option<JoinHandle<()>>>,
    /// 最近一次草稿落盘失败、还没成功补上的会话（R1#48：输入框控件行的「草稿未保存」图标）。
    draft_failures: Arc<Mutex<HashSet<AgentSessionId>>>,
}

impl AgentPersistWriter {
    pub fn spawn(db: Arc<AgentSessionDb>) -> Self {
        Self::spawn_with_window(db, COALESCE_WINDOW)
    }

    pub fn spawn_with_window(db: Arc<AgentSessionDb>, window: Duration) -> Self {
        let (tx, rx) = mpsc::channel::<PersistCmd>();
        let draft_failures: Arc<Mutex<HashSet<AgentSessionId>>> = Arc::default();
        let failures = Arc::clone(&draft_failures);
        let handle = thread::Builder::new()
            .name("mt-agent-db-writer".into())
            .spawn(move || run_writer_loop(db, rx, window, failures))
            .expect("spawn agent db writer thread");
        Self {
            tx,
            join: Mutex::new(Some(handle)),
            draft_failures,
        }
    }

    /// 这个会话的草稿最近一次没存进去（之后成功存过、或删掉了草稿就复位）。
    pub fn draft_unsaved(&self, id: &AgentSessionId) -> bool {
        self.draft_failures.lock().contains(id)
    }

    pub fn enqueue(&self, patch: ThreadWritePatch, immediate: bool) {
        let _ = self.tx.send(PersistCmd::Patch {
            patch: Box::new(patch),
            immediate,
        });
    }

    pub fn set_tab_open(&self, id: AgentSessionId, is_open_tab: bool) {
        let _ = self.tx.send(PersistCmd::SetTabOpen { id, is_open_tab });
    }

    pub fn delete_project(&self, project_id: String) {
        let _ = self.tx.send(PersistCmd::DeleteProject { project_id });
    }

    pub fn save_draft(&self, id: AgentSessionId, draft: ComposerDraft) {
        let _ = self.tx.send(PersistCmd::SaveDraft { id, draft });
    }

    pub fn delete_draft(&self, id: AgentSessionId) {
        let _ = self.tx.send(PersistCmd::DeleteDraft { id });
    }

    pub fn save_driver_preset(
        &self,
        driver: AgentDriverKind,
        preset: DriverSessionPreset,
        updated_at_ms: i64,
    ) {
        let _ = self.tx.send(PersistCmd::SaveDriverPreset {
            driver,
            preset,
            updated_at_ms,
        });
    }

    /// 阻塞等待所有此前入队的补丁刷入 SQLite（供退出收尾与单测使用）。
    pub fn flush(&self) {
        let (ack_tx, ack_rx) = mpsc::channel();
        if self.tx.send(PersistCmd::Flush(ack_tx)).is_ok() {
            let _ = ack_rx.recv();
        }
    }

    /// 刷完所有待写补丁并优雅停止写线程。
    pub fn shutdown(&self) {
        let (ack_tx, ack_rx) = mpsc::channel();
        if self.tx.send(PersistCmd::Shutdown(ack_tx)).is_ok() {
            let _ = ack_rx.recv();
        }
        if let Some(handle) = self.join.lock().take() {
            let _ = handle.join();
        }
    }
}

impl Drop for AgentPersistWriter {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_writer_loop(
    db: Arc<AgentSessionDb>,
    rx: mpsc::Receiver<PersistCmd>,
    window: Duration,
    draft_failures: Arc<Mutex<HashSet<AgentSessionId>>>,
) {
    let mut pending: HashMap<AgentSessionId, ThreadWritePatch> = HashMap::new();
    let mut deadline: Option<Instant> = None;

    let flush_pending = |pending: &mut HashMap<AgentSessionId, ThreadWritePatch>,
                         deadline: &mut Option<Instant>| {
        *deadline = None;
        if pending.is_empty() {
            return;
        }
        let batch: Vec<ThreadWritePatch> = pending.drain().map(|(_, p)| p).collect();
        if let Err(err) = db.apply_patches(&batch) {
            tracing::warn!(error = %err, count = batch.len(), "批量落盘 agent_sessions.db 失败");
        }
    };

    loop {
        let cmd = match deadline {
            Some(dl) => {
                let now = Instant::now();
                if now >= dl {
                    flush_pending(&mut pending, &mut deadline);
                    continue;
                }
                match rx.recv_timeout(dl.saturating_duration_since(now)) {
                    Ok(c) => c,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        flush_pending(&mut pending, &mut deadline);
                        continue;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        flush_pending(&mut pending, &mut deadline);
                        break;
                    }
                }
            }
            None => match rx.recv() {
                Ok(c) => c,
                Err(_) => {
                    flush_pending(&mut pending, &mut deadline);
                    break;
                }
            },
        };

        match cmd {
            PersistCmd::Patch { patch, immediate } => {
                let sid = patch.thread_id.clone();
                if let Some(existing) = pending.get_mut(&sid) {
                    existing.merge_from(*patch);
                } else {
                    pending.insert(sid, *patch);
                }
                if immediate {
                    flush_pending(&mut pending, &mut deadline);
                } else if deadline.is_none() {
                    deadline = Some(Instant::now() + window);
                }
            }
            PersistCmd::SetTabOpen { id, is_open_tab } => {
                flush_pending(&mut pending, &mut deadline);
                if let Err(err) = db.set_tab_open(&id, is_open_tab) {
                    tracing::warn!(error = %err, "更新 agent_threads.is_open_tab 失败");
                }
            }
            PersistCmd::DeleteProject { project_id } => {
                flush_pending(&mut pending, &mut deadline);
                if let Err(err) = db.delete_project_threads(&project_id) {
                    tracing::warn!(error = %err, "删除项目 agent_threads 失败");
                }
            }
            PersistCmd::SaveDraft { id, draft } => {
                flush_pending(&mut pending, &mut deadline);
                match db.save_draft(&id, &draft) {
                    Ok(()) => {
                        draft_failures.lock().remove(&id);
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "保存 agent_drafts 失败");
                        draft_failures.lock().insert(id);
                    }
                }
            }
            PersistCmd::DeleteDraft { id } => {
                flush_pending(&mut pending, &mut deadline);
                if let Err(err) = db.delete_draft(&id) {
                    tracing::warn!(error = %err, "删除 agent_drafts 失败");
                }
                // 草稿清空了：没有「没存进去的内容」可提示
                draft_failures.lock().remove(&id);
            }
            PersistCmd::SaveDriverPreset {
                driver,
                preset,
                updated_at_ms,
            } => {
                // 与会话补丁无关，不必先刷 pending
                if let Err(err) = db.save_driver_preset(driver, &preset, updated_at_ms) {
                    tracing::warn!(error = %err, "保存 agent_driver_presets 失败");
                }
            }
            PersistCmd::Flush(ack) => {
                flush_pending(&mut pending, &mut deadline);
                let _ = ack.send(());
            }
            PersistCmd::Shutdown(ack) => {
                flush_pending(&mut pending, &mut deadline);
                let _ = ack.send(());
                break;
            }
        }
    }
}

fn upsert_thread_meta_tx(tx: &rusqlite::Transaction<'_>, meta: &ThreadMetaRow) -> Result<()> {
    let usage_json = serde_json::to_string(&meta.usage).unwrap_or_default();
    let mode_str = permission_mode_to_db(meta.permission_mode);
    let pending_rewind_json = meta
        .pending_rewind
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    tx.execute(
        "INSERT INTO agent_threads (
            id, project_id, driver, cwd, worktree_branch, cli_session_id,
            title, custom_title, model, reasoning_effort, permission_mode, is_open_tab, tab_order,
            usage_json, created_at_ms, updated_at_ms, pending_rewind, extras_json, fork_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
         ON CONFLICT(id) DO UPDATE SET
            cwd = excluded.cwd,
            worktree_branch = excluded.worktree_branch,
            cli_session_id = COALESCE(excluded.cli_session_id, agent_threads.cli_session_id),
            title = excluded.title,
            custom_title = excluded.custom_title,
            model = excluded.model,
            reasoning_effort = excluded.reasoning_effort,
            permission_mode = excluded.permission_mode,
            is_open_tab = excluded.is_open_tab,
            tab_order = excluded.tab_order,
            usage_json = excluded.usage_json,
            updated_at_ms = excluded.updated_at_ms,
            pending_rewind = excluded.pending_rewind,
            extras_json = excluded.extras_json,
            fork_json = excluded.fork_json",
        params![
            meta.id.as_str(),
            meta.project_id,
            meta.driver.key(),
            meta.cwd.to_string_lossy().as_ref(),
            meta.worktree_branch,
            meta.cli_session_id,
            meta.title,
            i64::from(meta.custom_title),
            meta.model,
            meta.reasoning_effort,
            mode_str,
            i64::from(meta.is_open_tab),
            meta.tab_order,
            usage_json,
            meta.created_at_ms,
            meta.updated_at_ms,
            pending_rewind_json,
            meta.extras_json,
            meta.fork_json,
        ],
    )?;
    Ok(())
}

fn upsert_turn_meta_tx(
    tx: &rusqlite::Transaction<'_>,
    thread_id: &str,
    turn: &TurnMetaRow,
) -> Result<()> {
    let turn_diff_json = turn
        .turn_diff
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let status_str = serde_json::to_string(&turn.status)?;
    tx.execute(
        "INSERT INTO agent_turns (
            thread_id, seq, turn_id, status, started_at_ms, completed_at_ms,
            items_json, turn_diff_json, cost_usd, cli_anchor
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, '[]', ?7, ?8, ?9)
         ON CONFLICT(thread_id, seq) DO UPDATE SET
            turn_id = excluded.turn_id,
            status = excluded.status,
            completed_at_ms = excluded.completed_at_ms,
            turn_diff_json = excluded.turn_diff_json,
            cost_usd = excluded.cost_usd,
            cli_anchor = excluded.cli_anchor",
        params![
            thread_id,
            turn.seq as i64,
            turn.turn_id,
            status_str,
            turn.started_at_ms,
            turn.completed_at_ms,
            turn_diff_json,
            turn.cost_usd,
            turn.cli_anchor,
        ],
    )?;
    Ok(())
}

fn upsert_item_tx(
    tx: &rusqlite::Transaction<'_>,
    thread_id: &str,
    turn_seq: u64,
    item_idx: usize,
    item: &TimelineItem,
) -> Result<()> {
    let item_json = encode_item_json(item)?;
    tx.execute(
        "INSERT INTO agent_items (thread_id, turn_seq, item_idx, item_id, item_json)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(thread_id, turn_seq, item_idx) DO UPDATE SET
            item_id = excluded.item_id,
            item_json = excluded.item_json",
        params![
            thread_id,
            turn_seq as i64,
            item_idx as i64,
            item.id(),
            item_json,
        ],
    )?;
    Ok(())
}

/// 落盘时「中断」的工具调用写成 `status: "failed"` + `endedAs: "interrupted"`（orca 同一招）：
/// 旧版本的 `ToolStatus` 不认识 `interrupted`，严格反序列化会把整条丢掉；写成 `failed` 它照常读出
/// （显示为失败），未知字段 `endedAs` 被忽略。本版本读回时再还原成「中断」。
const ENDED_AS_INTERRUPTED: &str = "interrupted";

fn encode_item_json(item: &TimelineItem) -> Result<String> {
    let mut value = serde_json::to_value(item)?;
    if let TimelineItem::ToolCall {
        status: ToolStatus::Interrupted,
        ..
    } = item
        && let Some(obj) = value.as_object_mut()
    {
        obj.insert(
            "status".into(),
            serde_json::Value::String(ToolStatus::Failed.wire_name().into()),
        );
        obj.insert(
            "endedAs".into(),
            serde_json::Value::String(ENDED_AS_INTERRUPTED.into()),
        );
    }
    Ok(serde_json::to_string(&value)?)
}

fn decode_item_json(raw: &str) -> Option<TimelineItem> {
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    let interrupted = value.get("kind").and_then(serde_json::Value::as_str) == Some("toolCall")
        && value.get("endedAs").and_then(serde_json::Value::as_str) == Some(ENDED_AS_INTERRUPTED);
    let mut item: TimelineItem = serde_json::from_value(value).ok()?;
    if interrupted
        && let TimelineItem::ToolCall { status, .. } = &mut item
        && *status == ToolStatus::Failed
    {
        *status = ToolStatus::Interrupted;
    }
    Some(item)
}

fn init_connection(conn: &Connection) -> Result<()> {
    conn.busy_timeout(Duration::from_secs(5))?;
    let _ = conn.pragma_update(None, "journal_mode", "WAL");
    let _ = conn.pragma_update(None, "synchronous", "NORMAL");
    let _ = conn.pragma_update(None, "foreign_keys", "ON");
    conn.execute_batch(SCHEMA)?;
    // 存量库平滑补列：v1 缺 agent_threads.reasoning_effort；v4 及以前缺 agent_turns.cli_anchor
    // 与 agent_threads.pending_rewind
    ensure_column(conn, "agent_threads", "reasoning_effort", "TEXT")?;
    ensure_column(conn, "agent_turns", "cli_anchor", "TEXT")?;
    ensure_column(conn, "agent_threads", "pending_rewind", "TEXT")?;
    // v6（B4）：模型目录 / Plan 前模式 / 排队消息的附加状态
    ensure_column(conn, "agent_threads", "extras_json", "TEXT")?;
    // v7（B5）：「Fork from this response」分叉来源
    ensure_column(conn, "agent_threads", "fork_json", "TEXT")?;
    migrate_legacy_turn_items(conn)?;
    // 只往上抬版本号：更新的版本写过的库被旧版本打开时不把版本号改回去
    conn.execute(
        "INSERT INTO meta(key, value) VALUES ('schema_version', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value
         WHERE CAST(meta.value AS INTEGER) < CAST(excluded.value AS INTEGER)",
        params![SCHEMA_VERSION.to_string()],
    )?;
    Ok(())
}

fn ensure_column(conn: &Connection, table: &str, column: &str, decl: &str) -> Result<()> {
    let exists = {
        let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
        let cols: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(1))?
            .filter_map(Result::ok)
            .collect();
        cols.iter().any(|c| c == column)
    };
    if !exists {
        conn.execute(
            &format!("ALTER TABLE {table} ADD COLUMN {column} {decl}"),
            [],
        )?;
    }
    Ok(())
}

/// 平滑迁移 schema v1/v2 的 `agent_turns.items_json` 到条目表 `agent_items`。
fn migrate_legacy_turn_items(conn: &Connection) -> Result<()> {
    let legacy_rows: Vec<(String, i64, String)> = {
        let mut stmt = conn.prepare(
            "SELECT thread_id, seq, items_json
             FROM agent_turns
             WHERE items_json IS NOT NULL AND items_json != '' AND items_json != '[]'",
        )?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .filter_map(Result::ok)
            .collect()
    };
    if legacy_rows.is_empty() {
        return Ok(());
    }
    let tx = conn.unchecked_transaction()?;
    for (thread_id, seq, items_raw) in legacy_rows {
        let items: Vec<TimelineItem> = serde_json::from_str(&items_raw).unwrap_or_default();
        for (idx, item) in items.iter().enumerate() {
            upsert_item_tx(&tx, &thread_id, seq as u64, idx, item)?;
        }
        tx.execute(
            "UPDATE agent_turns SET items_json = '[]' WHERE thread_id = ?1 AND seq = ?2",
            params![thread_id, seq],
        )?;
    }
    tx.commit()?;
    Ok(())
}

fn map_thread_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<AgentThreadState> {
    let id = AgentSessionId(row.get::<_, String>(0)?);
    let project_id: String = row.get(1)?;
    let driver_str: String = row.get(2)?;
    let driver =
        AgentDriverKind::from_agent_key(&driver_str).unwrap_or(AgentDriverKind::ClaudeStream);
    let cwd = PathBuf::from(row.get::<_, String>(3)?);
    let worktree_branch: Option<String> = row.get(4)?;
    let cli_session_id: Option<String> = row.get(5)?;
    let title: String = row.get(6)?;
    let custom_title = row.get::<_, i64>(7)? != 0;
    let model: Option<String> = row.get(8)?;
    let reasoning_effort: Option<String> = row.get(9)?;
    let mode_str: String = row.get(10)?;
    let usage_json: Option<String> = row.get(11)?;
    let created_at_ms: i64 = row.get(12)?;
    let updated_at_ms: i64 = row.get(13)?;
    let pending_rewind_raw: Option<String> = row.get(14)?;
    let pending_rewind = pending_rewind_raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<PendingRewind>(s).ok());
    let extras_raw: Option<String> = row.get(15)?;
    let forked_from = row
        .get::<_, Option<String>>(16)?
        .as_deref()
        .and_then(|s| serde_json::from_str::<ForkOrigin>(s).ok());

    let usage = usage_json
        .as_deref()
        .and_then(|s| serde_json::from_str::<ThreadUsageSummary>(s).ok())
        .unwrap_or_default();

    let mut state = AgentThreadState {
        id,
        project_id,
        driver,
        cwd,
        worktree_branch,
        cli_session_id,
        title,
        custom_title,
        model,
        reasoning_effort,
        permission_mode: permission_mode_from_db(&mode_str),
        pre_plan_mode: None,
        status: AgentRunStatus::Detached,
        rate_limit_banner: None,
        rate_limit_retry: None,
        compacting: false,
        capabilities: driver.default_capabilities(),
        available_models: Vec::new(),
        available_efforts: Vec::new(),
        available_commands: Vec::new(),
        available_skills: Vec::new(),
        has_older_turns: false,
        turns: Vec::new(),
        pending_interactions: Vec::new(),
        queued_prompts: Vec::new(),
        queue_paused: false,
        queue_edit_hold: None,
        queue_drain_blocked: false,
        background_tasks: Vec::new(),
        send_after_interrupt: None,
        next_queue_id: 0,
        usage,
        last_error: None,
        pending_rewind,
        forked_from,
        thread_goal: None,
        async_questions: Vec::new(),
        prompt_suggestion: None,
        subscription_quota: None,
        created_at_ms,
        updated_at_ms,
    };
    apply_thread_extras(&mut state, extras_raw.as_deref());
    Ok(state)
}

fn load_turns(conn: &Connection, id: &AgentSessionId) -> Result<Vec<AgentTurn>> {
    let mut items_by_seq: HashMap<u64, Vec<TimelineItem>> = HashMap::new();
    {
        let mut item_stmt = conn.prepare(
            "SELECT turn_seq, item_json
             FROM agent_items
             WHERE thread_id = ?1
             ORDER BY turn_seq ASC, item_idx ASC",
        )?;
        let item_rows = item_stmt.query_map(params![id.as_str()], |row| {
            Ok((row.get::<_, i64>(0)? as u64, row.get::<_, String>(1)?))
        })?;
        for r in item_rows {
            let (seq, raw) = r?;
            if let Some(item) = decode_item_json(&raw) {
                items_by_seq.entry(seq).or_default().push(item);
            }
        }
    }

    let mut stmt = conn.prepare(&format!(
        "SELECT {TURN_COLUMNS} FROM agent_turns WHERE thread_id = ?1 ORDER BY seq ASC"
    ))?;
    let rows = stmt.query_map(params![id.as_str()], map_turn_row)?;
    let mut turns = Vec::new();
    for r in rows {
        let mut turn = r?;
        if let Some(list) = items_by_seq.remove(&turn.seq)
            && !list.is_empty()
        {
            turn.items = list;
        }
        turns.push(turn);
    }
    Ok(turns)
}

/// `agent_turns` 的读取列，与 [`map_turn_row`] 的下标一一对应。
const TURN_COLUMNS: &str = "seq, turn_id, status, started_at_ms, completed_at_ms,
    items_json, turn_diff_json, cost_usd, cli_anchor";

/// 读一行 `agent_turns`。条目先取 schema v1/v2 遗留的 `items_json`，调用方再用 `agent_items`
/// 表里的条目覆盖（非空时）。
fn map_turn_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<AgentTurn> {
    let items_raw: String = row.get(5)?;
    let diff_raw: Option<String> = row.get(6)?;
    let status_raw: String = row.get(2)?;
    Ok(AgentTurn {
        seq: row.get::<_, i64>(0)? as u64,
        id: row.get(1)?,
        status: serde_json::from_str(&status_raw).unwrap_or_default(),
        started_at_ms: row.get(3)?,
        completed_at_ms: row.get(4)?,
        items: serde_json::from_str(&items_raw).unwrap_or_default(),
        turn_diff: diff_raw
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok()),
        cost_usd: row.get(7)?,
        cli_anchor: row.get(8)?,
    })
}

/// 按回合逆序分页读取 `before_seq` 之前的回合，直到累计预估行数达到 `row_budget`（至少 1 个回合）。
fn load_turns_page_conn(
    conn: &Connection,
    id: &AgentSessionId,
    before_seq: Option<u64>,
    row_budget: usize,
) -> Result<TurnsPage> {
    let tid = id.as_str();
    let total_turns: usize = conn
        .query_row(
            "SELECT COUNT(*) FROM agent_turns WHERE thread_id = ?1",
            params![tid],
            |r| r.get::<_, i64>(0),
        )?
        .max(0) as usize;

    let mut stmt = if before_seq.is_some() {
        conn.prepare(&format!(
            "SELECT {TURN_COLUMNS} FROM agent_turns
             WHERE thread_id = ?1 AND seq < ?2
             ORDER BY seq DESC"
        ))?
    } else {
        conn.prepare(&format!(
            "SELECT {TURN_COLUMNS} FROM agent_turns
             WHERE thread_id = ?1
             ORDER BY seq DESC"
        ))?
    };

    let turn_rows: Vec<AgentTurn> = if let Some(bseq) = before_seq {
        stmt.query_map(params![tid, bseq as i64], map_turn_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        stmt.query_map(params![tid], map_turn_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };

    if turn_rows.is_empty() {
        return Ok(TurnsPage {
            turns: Vec::new(),
            has_more: false,
            earliest_seq: None,
            total_turns,
        });
    }

    let mut item_stmt = conn.prepare(
        "SELECT item_json
         FROM agent_items
         WHERE thread_id = ?1 AND turn_seq = ?2
         ORDER BY item_idx ASC",
    )?;

    let budget = row_budget.max(1);
    let mut picked: Vec<AgentTurn> = Vec::new();
    let mut est_rows = 0usize;
    let mut has_more = false;

    let total_rows = turn_rows.len();
    for (idx, mut turn) in turn_rows.into_iter().enumerate() {
        if !picked.is_empty() && est_rows >= budget {
            has_more = true;
            break;
        }
        let items: Vec<TimelineItem> = item_stmt
            .query_map(params![tid, turn.seq as i64], |r| r.get::<_, String>(0))?
            .filter_map(Result::ok)
            .filter_map(|raw| decode_item_json(&raw))
            .collect();
        if !items.is_empty() {
            turn.items = items;
        }
        est_rows += estimate_turn_visual_rows(&turn);
        picked.push(turn);
        if idx + 1 == total_rows {
            has_more = false;
        }
    }

    picked.reverse();
    let earliest_seq = picked.first().map(|t| t.seq);
    Ok(TurnsPage {
        turns: picked,
        has_more,
        earliest_seq,
        total_turns,
    })
}

/// ⚠️ 旧版本只认 manual / acceptEdits / plan / auto，读到不认识的值按 manual（收紧）读出，
/// 所以新增的 `fullAccess` 对旧版本是安全的。
fn permission_mode_to_db(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Manual => "manual",
        PermissionMode::AcceptEdits => "acceptEdits",
        PermissionMode::Plan => "plan",
        PermissionMode::Auto => "auto",
        PermissionMode::FullAccess => "fullAccess",
    }
}

fn permission_mode_from_db(raw: &str) -> PermissionMode {
    match raw {
        "acceptEdits" => PermissionMode::AcceptEdits,
        "plan" => PermissionMode::Plan,
        "auto" => PermissionMode::Auto,
        "fullAccess" => PermissionMode::FullAccess,
        _ => PermissionMode::Manual,
    }
}

#[cfg(test)]
mod tests {
    use mt_app_core::agent_session::{
        DriverEvent, TimelineItem, ToolCategory, ToolStatus, TurnStatus, reduce_event,
    };

    use super::*;

    #[test]
    fn save_and_restore_open_tabs_roundtrip() {
        let db = AgentSessionDb::open_in_memory().unwrap();
        let mut st = AgentThreadState::new(
            AgentSessionId("sess-a".into()),
            "proj-1".into(),
            AgentDriverKind::CodexAppServer,
            PathBuf::from("/workspace/demo"),
            Some("wt/feat-a".into()),
            1000,
        );
        st.cli_session_id = Some("codex-thread-99".into());
        st.title = "重构鉴权".into();
        st.model = Some("gpt-5.6-sol".into());
        st.reasoning_effort = Some("high".into());
        st.turns.push(AgentTurn {
            id: "turn-1".into(),
            seq: 1,
            status: TurnStatus::Completed,
            started_at_ms: 1000,
            completed_at_ms: 2000.into(),
            items: vec![
                TimelineItem::UserMessage {
                    id: "u1".into(),
                    text: "修一下".into(),
                    attachments: vec![],
                    reply_to: None,
                },
                TimelineItem::AssistantText {
                    id: "a1".into(),
                    markdown: "已修复".into(),
                    finished: true,
                    parent_tool_use_id: None,
                },
            ],
            turn_diff: None,
            cost_usd: Some(0.03),
            cli_anchor: None,
        });

        db.save_thread(&st, true, 0).unwrap();
        let loaded = db.load_all_open_tabs().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, st.id);
        assert_eq!(loaded[0].cli_session_id.as_deref(), Some("codex-thread-99"));
        assert_eq!(loaded[0].model.as_deref(), Some("gpt-5.6-sol"));
        assert_eq!(loaded[0].reasoning_effort.as_deref(), Some("high"));
        assert_eq!(loaded[0].worktree_branch.as_deref(), Some("wt/feat-a"));
        assert_eq!(loaded[0].turns.len(), 1);
        assert_eq!(loaded[0].turns[0].items.len(), 2);
        assert_eq!(loaded[0].status, AgentRunStatus::Detached);

        db.set_tab_open(&st.id, false).unwrap();
        assert!(db.load_all_open_tabs().unwrap().is_empty());

        let by_cli = db
            .load_by_cli_session_id(AgentDriverKind::CodexAppServer, "codex-thread-99")
            .unwrap()
            .expect("persisted thread still queryable by cli id");
        assert_eq!(by_cli.turns.len(), 1);
    }

    /// B4：排队消息、模型 / effort 目录、Plan 退出后回到的档、完全访问档随库往返（`extras_json`）；
    /// 恢复出来的队列先暂停，不会一开会话就自动发出去。
    #[test]
    fn queue_catalogs_and_plan_base_survive_a_db_roundtrip() {
        use mt_app_core::agent_session::{ComposerSubmission, EffortOption, ModelOption};
        let db = AgentSessionDb::open_in_memory().unwrap();
        let mut st = AgentThreadState::new(
            AgentSessionId("sess-q".into()),
            "proj-1".into(),
            AgentDriverKind::ClaudeStream,
            PathBuf::from("/workspace/demo"),
            None,
            1000,
        );
        st.model = Some("claude-sonnet-5-5".into());
        st.available_models = vec![ModelOption {
            id: "claude-sonnet-5-5".into(),
            label: "Sonnet 5.5".into(),
            ..ModelOption::default()
        }];
        st.available_efforts = vec![EffortOption {
            id: "high".into(),
            label: "High".into(),
            description: None,
        }];
        st.permission_mode = PermissionMode::Plan;
        st.pre_plan_mode = Some(PermissionMode::FullAccess);
        st.enqueue_prompt(ComposerSubmission {
            text: "排队 A".into(),
            ..ComposerSubmission::default()
        });
        st.enqueue_prompt(ComposerSubmission {
            text: "排队 B".into(),
            ..ComposerSubmission::default()
        });
        db.save_thread(&st, true, 0).unwrap();

        let loaded = db.load_all_open_tabs().unwrap().remove(0);
        assert_eq!(loaded.display_model_label().as_deref(), Some("Sonnet 5.5"));
        assert_eq!(loaded.available_efforts.len(), 1);
        assert_eq!(loaded.permission_mode, PermissionMode::Plan);
        assert_eq!(loaded.pre_plan_mode, Some(PermissionMode::FullAccess));
        let texts: Vec<&str> = loaded
            .queued_prompts
            .iter()
            .map(|q| q.text.as_str())
            .collect();
        assert_eq!(texts, vec!["排队 A", "排队 B"]);
        assert!(loaded.queue_paused, "恢复出来的队列先暂停");
        assert_eq!(
            permission_mode_from_db("fullAccess"),
            PermissionMode::FullAccess
        );
        assert_eq!(
            permission_mode_from_db("someFutureMode"),
            PermissionMode::Manual,
            "更新版本写下的未知档按最保守的请求审批读"
        );
    }

    /// v8：每家驱动最后一次的会话配置随库往返、整行覆盖；认不出的驱动行跳过、未知权限档按请求审批读。
    #[test]
    fn driver_presets_roundtrip_and_tolerate_unknown_rows() {
        let db = AgentSessionDb::open_in_memory().unwrap();
        assert!(db.load_driver_presets().unwrap().is_empty());

        let claude = DriverSessionPreset {
            model: Some("opus".into()),
            effort: Some("xhigh".into()),
            permission_mode: Some(PermissionMode::Auto),
        };
        db.save_driver_preset(AgentDriverKind::ClaudeStream, &claude, 1)
            .unwrap();
        db.save_driver_preset(
            AgentDriverKind::CodexAppServer,
            &DriverSessionPreset::default(),
            1,
        )
        .unwrap();
        let loaded = db.load_driver_presets().unwrap();
        assert_eq!(loaded.get(&AgentDriverKind::ClaudeStream), Some(&claude));
        assert_eq!(
            loaded.get(&AgentDriverKind::CodexAppServer),
            Some(&DriverSessionPreset::default())
        );

        let claude2 = DriverSessionPreset {
            model: Some("sonnet".into()),
            effort: None,
            permission_mode: Some(PermissionMode::FullAccess),
        };
        db.save_driver_preset(AgentDriverKind::ClaudeStream, &claude2, 2)
            .unwrap();
        {
            let conn = db.conn.lock();
            conn.execute(
                "INSERT INTO agent_driver_presets (driver, model, permission_mode, updated_at_ms)
                 VALUES ('someFutureAgent', 'x', 'auto', 3)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO agent_driver_presets (driver, permission_mode, updated_at_ms)
                 VALUES ('agy', 'someFutureMode', 3)",
                [],
            )
            .unwrap();
        }
        let loaded = db.load_driver_presets().unwrap();
        assert_eq!(loaded.len(), 3, "认不出的驱动行跳过");
        assert_eq!(loaded.get(&AgentDriverKind::ClaudeStream), Some(&claude2));
        assert_eq!(
            loaded[&AgentDriverKind::AgyAcp].permission_mode,
            Some(PermissionMode::Manual)
        );
    }

    /// B5：分叉来源随库往返（`fork_json`，schema v7）；库里更早的回合按段复制到分叉会话名下，
    /// checkpoint 引用名里的会话 id 一并换掉；按 id 读回已关掉的会话。
    #[test]
    fn fork_origin_roundtrip_and_copy_older_turns() {
        use mt_app_core::agent_session::{AgentTurn, ForkOrigin};
        let db = AgentSessionDb::open_in_memory().unwrap();
        let mut src = AgentThreadState::new(
            AgentSessionId("src".into()),
            "proj-1".into(),
            AgentDriverKind::ClaudeStream,
            PathBuf::from("/workspace/demo"),
            None,
            1000,
        );
        src.turns = (1..=3)
            .map(|seq| AgentTurn {
                id: format!("t{seq}"),
                seq,
                status: TurnStatus::Completed,
                turn_diff: Some(TurnDiffRef::GitCheckpoint {
                    before_ref: format!("refs/miniterm/checkpoints/ns/src/turn-{seq}-before"),
                    after_ref: None,
                    before_tree: "a".into(),
                    after_tree: None,
                    skipped_large_files: Vec::new(),
                    cwd: None,
                }),
                items: vec![TimelineItem::UserMessage {
                    id: format!("u{seq}"),
                    text: format!("q{seq}"),
                    attachments: Vec::new(),
                    reply_to: None,
                }],
                ..AgentTurn::default()
            })
            .collect();
        db.save_thread(&src, false, 0).unwrap();

        let mut fork = AgentThreadState::new(
            AgentSessionId("fork".into()),
            "proj-1".into(),
            AgentDriverKind::ClaudeStream,
            PathBuf::from("/workspace/demo"),
            None,
            2000,
        );
        fork.forked_from = Some(ForkOrigin {
            source_id: "src".into(),
            source_title: "源会话".into(),
            through_seq: 2,
            portable: true,
            owes_history: true,
            ..ForkOrigin::default()
        });
        fork.turns = vec![src.turns[1].clone()];
        fork.has_older_turns = true;
        db.save_thread(&fork, true, 1).unwrap();
        assert_eq!(db.copy_turns_before(&src.id, &fork.id, 2).unwrap(), 1);

        let loaded = db.load_all_open_tabs().unwrap().remove(0);
        assert_eq!(loaded.forked_from, fork.forked_from);
        let seqs: Vec<u64> = loaded.turns.iter().map(|t| t.seq).collect();
        assert_eq!(seqs, vec![1, 2]);
        match &loaded.turns[0].turn_diff {
            Some(TurnDiffRef::GitCheckpoint { before_ref, .. }) => {
                assert_eq!(
                    before_ref,
                    "refs/miniterm/checkpoints/ns/fork/turn-1-before"
                );
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(db.thread_exists(&src.id).unwrap());
        assert!(!db.thread_exists(&AgentSessionId("nope".into())).unwrap());
        let reopened = db.load_thread_paged(&src.id, 300).unwrap().unwrap();
        assert_eq!(reopened.turns.len(), 3);
        assert_eq!(reopened.forked_from, None);
    }

    #[test]
    fn user_message_outline_lists_older_prompts_with_reply_previews() {
        let db = AgentSessionDb::open_in_memory().unwrap();
        let mut st = AgentThreadState::new(
            AgentSessionId("rail".into()),
            "proj-1".into(),
            AgentDriverKind::ClaudeStream,
            PathBuf::from("/workspace/demo"),
            None,
            1000,
        );
        st.turns = (1..=3)
            .map(|seq| AgentTurn {
                id: format!("t{seq}"),
                seq,
                status: TurnStatus::Completed,
                started_at_ms: 1000 + seq as i64,
                items: vec![
                    TimelineItem::UserMessage {
                        id: format!("u{seq}"),
                        text: format!("问题\n  {seq}"),
                        attachments: if seq == 2 {
                            vec![MessageAttachment::LocalImage {
                                path: "a.png".into(),
                                name: "a.png".into(),
                            }]
                        } else {
                            Vec::new()
                        },
                        reply_to: None,
                    },
                    // 子代理正文不算主线回复
                    TimelineItem::AssistantText {
                        id: format!("s{seq}"),
                        markdown: "子代理".into(),
                        finished: true,
                        parent_tool_use_id: Some("task".into()),
                    },
                    TimelineItem::AssistantText {
                        id: format!("a{seq}"),
                        markdown: format!("**答复** {seq}"),
                        finished: true,
                        parent_tool_use_id: None,
                    },
                ],
                ..AgentTurn::default()
            })
            .collect();
        db.save_thread(&st, true, 0).unwrap();
        let outline = db.user_message_outline(&st.id, 3).unwrap();
        assert_eq!(outline.len(), 2, "只要已加载窗口（seq 3 起）之前的回合");
        assert_eq!(outline[0].message_id, "1-u1");
        assert_eq!(outline[0].text, "问题 1");
        assert_eq!(outline[0].reply, "答复 1");
        assert_eq!(outline[0].timestamp_ms, 1001);
        assert!(!outline[0].has_images);
        assert!(outline[1].has_images);
        assert!(db.user_message_outline(&st.id, 1).unwrap().is_empty());

        // R5#30：整段历史查找只数用户消息与最终回复（子代理正文不数）
        let found = db.find_history(&st.id, "答复").unwrap();
        let ids: Vec<&str> = found.iter().map(|e| e.message_id.as_str()).collect();
        assert_eq!(ids, vec!["1-a1", "2-a2", "3-a3"]);
        assert!(found.iter().all(|e| e.count == 1));
        assert!(db.find_history(&st.id, "子代理").unwrap().is_empty());
        assert!(db.find_history(&st.id, "").unwrap().is_empty());
        // 历史窗口：以 seq 2（含）结尾的一页，不碰更新的回合
        let window = db.load_history_window(&st.id, 2, 300).unwrap();
        let seqs: Vec<u64> = window.turns.iter().map(|t| t.seq).collect();
        assert_eq!(seqs, vec![1, 2]);
        assert!(!window.has_more);
        assert_eq!(window.turns[1].items.len(), 3);
        let tight = db.load_history_window(&st.id, 3, 1).unwrap();
        assert_eq!(
            tight.turns.iter().map(|t| t.seq).collect::<Vec<_>>(),
            vec![3]
        );
        assert!(tight.has_more);
    }

    fn tool_call(id: &str, status: ToolStatus) -> TimelineItem {
        TimelineItem::ToolCall {
            id: id.into(),
            category: ToolCategory::Shell,
            name: "Bash".into(),
            summary: "cargo build".into(),
            input_json: String::new(),
            output_text: String::new(),
            file_diff: None,
            status,
            exit_code: None,
            duration_ms: None,
            started_at_ms: None,
            parent_tool_use_id: None,
            meta: Default::default(),
        }
    }

    /// 「中断」落盘成 failed + endedAs，旧版本读得出（显示为失败）、本版本还原成中断；
    /// 更新的版本写下的未知状态按失败读出，不把整条丢掉。子代理正文的归属随条目往返。
    #[test]
    fn interrupted_tool_status_is_forward_compatible_on_disk() {
        let raw = encode_item_json(&tool_call("t1", ToolStatus::Interrupted)).unwrap();
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["status"], "failed", "旧版本只认识 failed");
        assert_eq!(v["endedAs"], "interrupted");
        assert_eq!(
            decode_item_json(&raw),
            Some(tool_call("t1", ToolStatus::Interrupted))
        );

        // 其它状态原样往返，不带 endedAs
        for status in [
            ToolStatus::Failed,
            ToolStatus::Denied,
            ToolStatus::Completed,
        ] {
            let raw = encode_item_json(&tool_call("t2", status)).unwrap();
            assert!(!raw.contains("endedAs"));
            assert_eq!(decode_item_json(&raw), Some(tool_call("t2", status)));
        }

        // 更新版本的未知状态：读成失败
        let mut v: serde_json::Value = serde_json::from_str(
            &encode_item_json(&tool_call("t3", ToolStatus::Completed)).unwrap(),
        )
        .unwrap();
        v["status"] = "pausedForReview".into();
        assert_eq!(
            decode_item_json(&v.to_string()),
            Some(tool_call("t3", ToolStatus::Failed))
        );

        let sub = TimelineItem::AssistantText {
            id: "s1".into(),
            markdown: "sub".into(),
            finished: true,
            parent_tool_use_id: Some("task-1".into()),
        };
        assert_eq!(
            decode_item_json(&encode_item_json(&sub).unwrap()),
            Some(sub)
        );
        // 旧库里没有归属字段的正文照常读出，算主线
        let main_raw = r#"{"kind":"assistantText","id":"a","markdown":"hi","finished":true}"#;
        assert!(matches!(
            decode_item_json(main_raw),
            Some(TimelineItem::AssistantText {
                parent_tool_use_id: None,
                ..
            })
        ));
    }

    /// 经数据库整条往返：中断状态读回仍是中断。
    #[test]
    fn interrupted_tool_survives_a_db_roundtrip() {
        let db = AgentSessionDb::open_in_memory().unwrap();
        let mut st = AgentThreadState::new(
            AgentSessionId("sess-int".into()),
            "proj-1".into(),
            AgentDriverKind::ClaudeStream,
            PathBuf::from("/repo"),
            None,
            1000,
        );
        st.turns.push(AgentTurn {
            id: "turn-1".into(),
            seq: 1,
            status: TurnStatus::Interrupted,
            started_at_ms: 1000,
            completed_at_ms: Some(2000),
            items: vec![
                tool_call("t-int", ToolStatus::Interrupted),
                tool_call("t-den", ToolStatus::Denied),
            ],
            turn_diff: None,
            cost_usd: None,
            cli_anchor: None,
        });
        db.save_thread(&st, true, 0).unwrap();
        let loaded = db.load_all_open_tabs().unwrap();
        assert_eq!(
            loaded[0].turns[0].items,
            vec![
                tool_call("t-int", ToolStatus::Interrupted),
                tool_call("t-den", ToolStatus::Denied),
            ]
        );
    }

    #[test]
    fn incremental_tool_write_on_500_turn_session_is_o1() {
        let db = Arc::new(AgentSessionDb::open_in_memory().unwrap());
        let writer =
            AgentPersistWriter::spawn_with_window(Arc::clone(&db), Duration::from_millis(20));

        let mut st = AgentThreadState::new(
            AgentSessionId("sess-500".into()),
            "proj-1".into(),
            AgentDriverKind::ClaudeStream,
            PathBuf::from("/repo"),
            None,
            1000,
        );
        for seq in 1..=500u64 {
            st.turns.push(AgentTurn {
                id: format!("t-{seq}"),
                seq,
                status: TurnStatus::Completed,
                started_at_ms: 1000,
                completed_at_ms: Some(2000),
                items: vec![
                    TimelineItem::UserMessage {
                        id: format!("u-{seq}"),
                        text: format!("prompt {seq}"),
                        attachments: vec![],
                        reply_to: None,
                    },
                    TimelineItem::AssistantText {
                        id: format!("a-{seq}"),
                        markdown: format!("answer {seq}"),
                        finished: true,
                        parent_tool_use_id: None,
                    },
                ],
                turn_diff: None,
                cost_usd: None,
                cli_anchor: None,
            });
        }
        db.save_thread(&st, true, 0).unwrap();

        // 开第 501 回合后清零写盘计数，再连续发出工具开始与完成事件
        let eff_start = reduce_event(
            &mut st,
            DriverEvent::TurnStarted {
                turn_id: "t-501".into(),
                user_submission: None,
                now_ms: 5000,
            },
        );
        if let Some(p) = ThreadWritePatch::from_delta(&st, &eff_start.persist_delta, true, 0) {
            writer.enqueue(p, true);
        }
        writer.flush();
        db.reset_write_stats();

        // 连续两次针对同一工具的更新，在合并窗口内应合并为单条 item 写入
        let e1 = reduce_event(
            &mut st,
            DriverEvent::ToolStarted {
                item_id: "tool-501".into(),
                name: "Read".into(),
                summary: "src/main.rs".into(),
                input_json: "{}".into(),
                file_diff: None,
                started_at_ms: Some(5000),
                parent_tool_use_id: None,
            },
        );
        if let Some(p) = ThreadWritePatch::from_delta(&st, &e1.persist_delta, true, 0) {
            writer.enqueue(p, false);
        }
        let e2 = reduce_event(
            &mut st,
            DriverEvent::ToolCompleted {
                item_id: "tool-501".into(),
                output_text: Some("ok".into()),
                file_diff: None,
                status: ToolStatus::Completed,
                exit_code: Some(0),
                duration_ms: Some(15),
            },
        );
        if let Some(p) = ThreadWritePatch::from_delta(&st, &e2.persist_delta, true, 0) {
            writer.enqueue(p, false);
        }
        writer.flush();

        let stats = db.write_stats();
        assert_eq!(stats.thread_writes, 0, "工具事件不应重写 agent_threads");
        assert_eq!(stats.turn_writes, 0, "工具事件不应重写 500 个历史回合");
        assert_eq!(
            stats.item_writes, 1,
            "同一工具的两次更新在窗口内合并为 1 条 item 写盘"
        );

        let loaded = db.load_all_open_tabs().unwrap();
        assert_eq!(loaded[0].turns.len(), 501);
        assert_eq!(loaded[0].turns[500].items.len(), 1);
        assert!(matches!(
            &loaded[0].turns[500].items[0],
            TimelineItem::ToolCall {
                category: ToolCategory::Read,
                status: ToolStatus::Completed,
                ..
            }
        ));
    }

    #[test]
    fn legacy_v2_items_json_migrates_seamlessly_to_agent_items() {
        let dir = std::env::temp_dir().join(format!(
            "mt-agent-v2-migrate-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("agent_sessions.db");

        // 构造一个模拟 schema v2 存量库（无 agent_items 表，条目存在 agent_turns.items_json）
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 INSERT INTO meta VALUES ('schema_version', '2');
                 CREATE TABLE agent_threads (
                     id TEXT PRIMARY KEY, project_id TEXT NOT NULL, driver TEXT NOT NULL,
                     cwd TEXT NOT NULL, worktree_branch TEXT, cli_session_id TEXT,
                     title TEXT NOT NULL, custom_title INTEGER NOT NULL DEFAULT 0,
                     model TEXT, reasoning_effort TEXT, permission_mode TEXT NOT NULL DEFAULT 'manual',
                     is_open_tab INTEGER NOT NULL DEFAULT 1, tab_order INTEGER NOT NULL DEFAULT 0,
                     usage_json TEXT, created_at_ms INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL
                 );
                 CREATE TABLE agent_turns (
                     thread_id TEXT NOT NULL, seq INTEGER NOT NULL, turn_id TEXT NOT NULL,
                     status TEXT NOT NULL, started_at_ms INTEGER NOT NULL, completed_at_ms INTEGER,
                     items_json TEXT NOT NULL, turn_diff_json TEXT, cost_usd REAL,
                     PRIMARY KEY (thread_id, seq)
                 );",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO agent_threads VALUES ('s-old','p1','claude','/repo',NULL,NULL,'旧会话',0,NULL,NULL,'manual',1,0,'{}',10,20)",
                [],
            )
            .unwrap();
            let items = serde_json::to_string(&vec![TimelineItem::UserMessage {
                id: "u1".into(),
                text: "legacy hello".into(),
                attachments: vec![],
                reply_to: None,
            }])
            .unwrap();
            conn.execute(
                "INSERT INTO agent_turns VALUES ('s-old', 1, 't1', '\"completed\"', 10, 20, ?1, NULL, NULL)",
                params![items],
            )
            .unwrap();
        }

        let db = AgentSessionDb::open_path(&db_path).unwrap();
        let loaded = db.load_all_open_tabs().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].turns.len(), 1);
        assert!(matches!(
            &loaded[0].turns[0].items[0],
            TimelineItem::UserMessage { text, .. } if text == "legacy hello"
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_turns_page_paginates_newest_first_without_gaps() {
        let db = AgentSessionDb::open_in_memory().unwrap();
        let mut st = AgentThreadState::new(
            AgentSessionId("sess-page".into()),
            "proj-1".into(),
            AgentDriverKind::ClaudeStream,
            PathBuf::from("/repo"),
            None,
            1000,
        );
        for seq in 1..=120u64 {
            st.turns.push(AgentTurn {
                id: format!("t-{seq}"),
                seq,
                status: TurnStatus::Completed,
                started_at_ms: seq as i64 * 1000,
                completed_at_ms: Some(seq as i64 * 1000 + 500),
                items: vec![
                    TimelineItem::UserMessage {
                        id: format!("u-{seq}"),
                        text: format!("q {seq}"),
                        attachments: vec![],
                        reply_to: None,
                    },
                    TimelineItem::AssistantText {
                        id: format!("a-{seq}"),
                        markdown: format!("a {seq}"),
                        finished: true,
                        parent_tool_use_id: None,
                    },
                ],
                turn_diff: None,
                cost_usd: None,
                cli_anchor: None,
            });
        }
        db.save_thread(&st, true, 0).unwrap();

        // 首屏按 300 行预算加载最新回合
        let page1 = db.load_turns_page(&st.id, None, 300).unwrap();
        assert_eq!(page1.total_turns, 120);
        assert!(page1.has_more);
        assert_eq!(page1.turns.last().unwrap().seq, 120);
        let mut collected: Vec<u64> = page1.turns.iter().map(|t| t.seq).collect();

        // 连续向前翻页（每页 200 行预算）直到全部加载完，顺序严格升序且零重复零遗漏
        let mut cursor = page1.earliest_seq;
        let mut has_more = page1.has_more;
        while has_more {
            let p = db.load_turns_page(&st.id, cursor, 200).unwrap();
            let mut next_seqs: Vec<u64> = p.turns.iter().map(|t| t.seq).collect();
            next_seqs.extend(collected);
            collected = next_seqs;
            cursor = p.earliest_seq;
            has_more = p.has_more;
        }
        let expected: Vec<u64> = (1..=120).collect();
        assert_eq!(collected, expected);
    }
    /// R1#48：草稿落盘失败记在写线程上（`draft_unsaved`），之后存成功或删掉草稿就复位。
    #[test]
    fn draft_save_failure_is_reported_until_a_later_save_succeeds() {
        let db = Arc::new(AgentSessionDb::open_in_memory().unwrap());
        let writer = AgentPersistWriter::spawn(Arc::clone(&db));
        let id = AgentSessionId("draft-fail".into());
        let st = AgentThreadState::new(
            id.clone(),
            "proj-1".into(),
            AgentDriverKind::ClaudeStream,
            PathBuf::from("/repo"),
            None,
            1000,
        );
        db.save_thread(&st, true, 0).unwrap();
        let draft = ComposerDraft {
            text: "还没发的话".into(),
            ..Default::default()
        };
        writer.save_draft(id.clone(), draft.clone());
        writer.flush();
        assert!(!writer.draft_unsaved(&id));

        db.conn
            .lock()
            .execute_batch("ALTER TABLE agent_drafts RENAME TO agent_drafts_gone")
            .unwrap();
        writer.save_draft(id.clone(), draft.clone());
        writer.flush();
        assert!(writer.draft_unsaved(&id), "写不进去：报未保存");

        db.conn
            .lock()
            .execute_batch("ALTER TABLE agent_drafts_gone RENAME TO agent_drafts")
            .unwrap();
        writer.save_draft(id.clone(), draft);
        writer.flush();
        assert!(!writer.draft_unsaved(&id), "之后存成功：复位");

        db.conn
            .lock()
            .execute_batch("ALTER TABLE agent_drafts RENAME TO agent_drafts_gone")
            .unwrap();
        writer.save_draft(
            id.clone(),
            ComposerDraft {
                text: "x".into(),
                ..Default::default()
            },
        );
        writer.flush();
        assert!(writer.draft_unsaved(&id));
        writer.delete_draft(id.clone());
        writer.flush();
        assert!(!writer.draft_unsaved(&id), "草稿清空：不再提示");
    }
}
