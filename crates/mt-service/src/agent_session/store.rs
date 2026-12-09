//! GUI Agent Session 持久化存储（`{active_data_dir}/agent_sessions.db`，rusqlite WAL）。
//!
//! 严格独立于 `config.db` 与 `layout.db`：
//! - 线程元数据与回合快照按离散节点增量 upsert（绝不每 token 落盘）；
//! - 启动恢复页签时直接从本库读快照，无需拉起任何 CLI 子进程；
//! - 损坏时自动挪为 `.corrupt` 并重建空库；打不开磁盘则退回内存库，不阻断主界面。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use mt_app_core::agent_session::{
    AgentDriverKind, AgentRunStatus, AgentSessionId, AgentThreadState, AgentTurn, PermissionMode,
    ThreadUsageSummary,
};
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};

const DB_FILE_NAME: &str = "agent_sessions.db";
const SCHEMA_VERSION: i64 = 2;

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
    items_json      TEXT NOT NULL,
    turn_diff_json  TEXT,
    cost_usd        REAL,
    PRIMARY KEY (thread_id, seq)
);
";

/// `agent_sessions.db` 的线程安全句柄。
pub struct AgentSessionDb {
    conn: Mutex<Connection>,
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
        let conn = Connection::open(path)
            .with_context(|| format!("open sqlite {}", path.display()))?;
        init_connection(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        init_connection(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// 保存或更新会话线程本体及其全部回合快照。
    pub fn save_thread(&self, state: &AgentThreadState, is_open_tab: bool, tab_order: i64) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;

        let usage_json = serde_json::to_string(&state.usage).unwrap_or_default();
        let mode_str = permission_mode_to_db(state.permission_mode);

        tx.execute(
            "INSERT INTO agent_threads (
                id, project_id, driver, cwd, worktree_branch, cli_session_id,
                title, custom_title, model, reasoning_effort, permission_mode, is_open_tab, tab_order,
                usage_json, created_at_ms, updated_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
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
                updated_at_ms = excluded.updated_at_ms",
            params![
                state.id.as_str(),
                state.project_id,
                state.driver.key(),
                state.cwd.to_string_lossy().as_ref(),
                state.worktree_branch,
                state.cli_session_id,
                state.title,
                i64::from(state.custom_title),
                state.model,
                state.reasoning_effort,
                mode_str,
                i64::from(is_open_tab),
                tab_order,
                usage_json,
                state.created_at_ms,
                state.updated_at_ms,
            ],
        )?;

        for turn in &state.turns {
            let items_json = serde_json::to_string(&turn.items)?;
            let turn_diff_json = turn
                .turn_diff
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?;
            let status_str = serde_json::to_string(&turn.status)?;
            tx.execute(
                "INSERT INTO agent_turns (
                    thread_id, seq, turn_id, status, started_at_ms, completed_at_ms,
                    items_json, turn_diff_json, cost_usd
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(thread_id, seq) DO UPDATE SET
                    turn_id = excluded.turn_id,
                    status = excluded.status,
                    completed_at_ms = excluded.completed_at_ms,
                    items_json = excluded.items_json,
                    turn_diff_json = excluded.turn_diff_json,
                    cost_usd = excluded.cost_usd",
                params![
                    state.id.as_str(),
                    turn.seq as i64,
                    turn.id,
                    status_str,
                    turn.started_at_ms,
                    turn.completed_at_ms,
                    items_json,
                    turn_diff_json,
                    turn.cost_usd,
                ],
            )?;
        }

        tx.commit()?;
        Ok(())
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

    /// 加载全部处于「上次未关闭页签」状态的会话（冷态 `Detached`，用于重启恢复）。
    pub fn load_all_open_tabs(&self) -> Result<Vec<AgentThreadState>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, project_id, driver, cwd, worktree_branch, cli_session_id,
                    title, custom_title, model, reasoning_effort, permission_mode, usage_json,
                    created_at_ms, updated_at_ms
             FROM agent_threads
             WHERE is_open_tab = 1
             ORDER BY project_id ASC, tab_order ASC, created_at_ms ASC",
        )?;
        let rows = stmt.query_map([], map_thread_row)?;
        let mut out = Vec::new();
        for row in rows {
            let mut state = row?;
            state.turns = load_turns(&conn, &state.id)?;
            out.push(state);
        }
        Ok(out)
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
                    created_at_ms, updated_at_ms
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
}

fn init_connection(conn: &Connection) -> Result<()> {
    conn.busy_timeout(Duration::from_secs(5))?;
    let _ = conn.pragma_update(None, "journal_mode", "WAL");
    let _ = conn.pragma_update(None, "synchronous", "NORMAL");
    let _ = conn.pragma_update(None, "foreign_keys", "ON");
    conn.execute_batch(SCHEMA)?;
    // 兼容 schema v1 存量库：若缺少 reasoning_effort 列则平滑补列
    let has_effort_col = {
        let mut stmt = conn.prepare("PRAGMA table_info(agent_threads)")?;
        let cols: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(1))?
            .filter_map(Result::ok)
            .collect();
        cols.iter().any(|c| c == "reasoning_effort")
    };
    if !has_effort_col {
        conn.execute("ALTER TABLE agent_threads ADD COLUMN reasoning_effort TEXT", [])?;
    }
    conn.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES ('schema_version', ?1)",
        params![SCHEMA_VERSION.to_string()],
    )?;
    Ok(())
}

fn map_thread_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<AgentThreadState> {
    let id = AgentSessionId(row.get::<_, String>(0)?);
    let project_id: String = row.get(1)?;
    let driver_str: String = row.get(2)?;
    let driver = AgentDriverKind::from_agent_key(&driver_str).unwrap_or(AgentDriverKind::ClaudeStream);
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

    let usage = usage_json
        .as_deref()
        .and_then(|s| serde_json::from_str::<ThreadUsageSummary>(s).ok())
        .unwrap_or_default();

    Ok(AgentThreadState {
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
        status: AgentRunStatus::Detached,
        capabilities: driver.default_capabilities(),
        available_models: Vec::new(),
        available_efforts: Vec::new(),
        available_commands: Vec::new(),
        available_skills: Vec::new(),
        turns: Vec::new(),
        pending_interactions: Vec::new(),
        queued_prompts: Vec::new(),
        usage,
        last_error: None,
        created_at_ms,
        updated_at_ms,
    })
}

fn load_turns(conn: &Connection, id: &AgentSessionId) -> Result<Vec<AgentTurn>> {
    let mut stmt = conn.prepare(
        "SELECT seq, turn_id, status, started_at_ms, completed_at_ms,
                items_json, turn_diff_json, cost_usd
         FROM agent_turns
         WHERE thread_id = ?1
         ORDER BY seq ASC",
    )?;
    let rows = stmt.query_map(params![id.as_str()], |row| {
        let seq = row.get::<_, i64>(0)? as u64;
        let turn_id: String = row.get(1)?;
        let status_raw: String = row.get(2)?;
        let started_at_ms: i64 = row.get(3)?;
        let completed_at_ms: Option<i64> = row.get(4)?;
        let items_raw: String = row.get(5)?;
        let diff_raw: Option<String> = row.get(6)?;
        let cost_usd: Option<f64> = row.get(7)?;
        Ok((
            seq,
            turn_id,
            status_raw,
            started_at_ms,
            completed_at_ms,
            items_raw,
            diff_raw,
            cost_usd,
        ))
    })?;
    let mut turns = Vec::new();
    for r in rows {
        let (seq, turn_id, status_raw, started_at_ms, completed_at_ms, items_raw, diff_raw, cost_usd) = r?;
        let items = serde_json::from_str(&items_raw).unwrap_or_default();
        let turn_diff = diff_raw.as_deref().and_then(|s| serde_json::from_str(s).ok());
        let status = serde_json::from_str(&status_raw).unwrap_or_default();
        turns.push(AgentTurn {
            id: turn_id,
            seq,
            status,
            started_at_ms,
            completed_at_ms,
            items,
            turn_diff,
            cost_usd,
        });
    }
    Ok(turns)
}

fn permission_mode_to_db(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Manual => "manual",
        PermissionMode::AcceptEdits => "acceptEdits",
        PermissionMode::Plan => "plan",
        PermissionMode::Auto => "auto",
    }
}

fn permission_mode_from_db(raw: &str) -> PermissionMode {
    match raw {
        "acceptEdits" => PermissionMode::AcceptEdits,
        "plan" => PermissionMode::Plan,
        "auto" => PermissionMode::Auto,
        _ => PermissionMode::Manual,
    }
}

#[cfg(test)]
mod tests {
    use mt_app_core::agent_session::{TimelineItem, TurnStatus};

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
                },
                TimelineItem::AssistantText {
                    id: "a1".into(),
                    markdown: "已修复".into(),
                    finished: true,
                },
            ],
            turn_diff: None,
            cost_usd: Some(0.03),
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
}
