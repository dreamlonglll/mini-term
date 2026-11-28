//! OpenCode(sst/opencode)会话记录。
//!
//! OpenCode 把会话存在 `~/.local/share/opencode/opencode.db`（session / message /
//! part 三张表，正文是 JSON blob），不落 JSONL。历史面板与正文直接读 SQLite；
//! 移动端实时镜像走插件导出的 `~/.miniterm/opencode/sessions/<id>.jsonl`
//! （行形态与 CodeBuddy 导出相同，共用解析器）。

use std::{
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

use rusqlite::{Connection, OpenFlags};

use super::{
    AiSession, AiSessionMessage, codebuddy_message_from_line, session_id_path_safe,
};

/// OpenCode 的 SQLite 库位置。
pub fn opencode_db_path() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".local").join("share").join("opencode").join("opencode.db"))
}

/// 插件导出的镜像 JSONL 目录。
fn export_dir() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".miniterm").join("opencode").join("sessions"))
}

fn read_only_db() -> Option<Connection> {
    let path = opencode_db_path()?;
    if !path.is_file() {
        return None;
    }
    Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()
}

fn normalize_path(p: &str) -> String {
    p.trim_end_matches(['/', '\\']).to_ascii_lowercase().replace('\\', "/")
}

/// 插件导出的会话文件（全局按 id，不按项目分桶）。
pub fn find_opencode_session_file(project_path: &str, session_id: &str) -> Option<PathBuf> {
    let _ = project_path;
    if !session_id_path_safe(session_id) {
        return None;
    }
    let path = export_dir()?.join(format!("{session_id}.jsonl"));
    path.is_file().then_some(path)
}

/// 无 hook 身份时的启发式绑定：导出目录里最新的会话文件。
pub fn newest_opencode_session_file(project_path: &str) -> Option<(PathBuf, SystemTime)> {
    let _ = project_path;
    let mut best: Option<(PathBuf, SystemTime)> = None;
    for entry in fs::read_dir(export_dir()?).ok()?.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let Ok(modified) = entry.metadata().and_then(|m| m.modified()) else {
            continue;
        };
        if best.as_ref().is_none_or(|(_, cur)| modified > *cur) {
            best = Some((path, modified));
        }
    }
    best
}

/// 按 id 从 SQLite 反查会话目录（续接前 cwd 校正）。
pub fn lookup_opencode_session_cwd(session_id: &str) -> Option<String> {
    if !session_id_path_safe(session_id) {
        return None;
    }
    let conn = read_only_db()?;
    conn.query_row(
        "SELECT directory FROM session WHERE id = ?1",
        [session_id],
        |row| row.get::<_, String>(0),
    )
    .ok()
    .filter(|cwd| !cwd.is_empty() && Path::new(cwd).is_dir())
}

/// 导出的 JSONL 行 → 镜像消息（与 CodeBuddy 导出同形）。
pub fn opencode_message_from_line(line: &str) -> Option<AiSessionMessage> {
    codebuddy_message_from_line(line)
}

/// 从 SQLite 读取会话正文（历史预览 / 全文读取）。
pub fn read_opencode_session_content(
    session_id: &str,
    project_path: &str,
) -> Result<Vec<AiSessionMessage>, String> {
    let _ = project_path;
    if !session_id_path_safe(session_id) {
        return Err("非法会话 id".to_string());
    }
    let conn = read_only_db().ok_or_else(|| "无法打开 OpenCode 数据库".to_string())?;
    let mut stmt = conn
        .prepare(
            "SELECT m.time_created, json_extract(m.data, '$.role') AS role, p.data
             FROM message m JOIN part p ON p.message_id = m.id
             WHERE m.session_id = ?1
               AND json_extract(p.data, '$.type') IN ('text', 'reasoning')
             ORDER BY m.time_created, p.time_created",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([session_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(|e| e.to_string())?;

    // 同一 message 可能有多条 part，按 (role, 时刻) 合并成一条正文。
    let mut out: Vec<AiSessionMessage> = Vec::new();
    let mut last_key: Option<(i64, String)> = None;
    for row in rows.flatten() {
        let (ts, role, part_json) = row;
        if role != "user" && role != "assistant" {
            continue;
        }
        let part: serde_json::Value = match serde_json::from_str(&part_json) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let text = part.get("text").and_then(|v| v.as_str()).unwrap_or("").trim();
        if text.is_empty() || text.starts_with('<') {
            continue;
        }
        let key = (ts, role.clone());
        if last_key.as_ref() == Some(&key) {
            if let Some(last) = out.last_mut() {
                last.content.push_str("\n\n");
                last.content.push_str(text);
            }
            continue;
        }
        out.push(AiSessionMessage {
            role,
            content: text.to_string(),
            timestamp: ts.to_string(),
        });
        last_key = Some(key);
    }
    Ok(out)
}

/// 项目下的 OpenCode 会话列表（桌面 AI 历史面板）。
pub fn get_opencode_sessions(project_path: &str) -> Vec<AiSession> {
    let Some(conn) = read_only_db() else {
        return Vec::new();
    };
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, title, directory, time_created, time_updated
         FROM session ORDER BY time_updated DESC",
    ) else {
        return Vec::new();
    };
    let target = normalize_path(project_path);
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, i64>(3)?,
            row.get::<_, i64>(4)?,
        ))
    }) else {
        return Vec::new();
    };
    let mut sessions = Vec::new();
    for row in rows.flatten() {
        let (id, title, directory, created, updated) = row;
        if let Some(dir) = directory.as_deref() {
            if !normalize_path(dir).starts_with(&target) {
                continue;
            }
        }
        sessions.push(AiSession {
            id,
            session_type: "opencode".to_string(),
            title: title.filter(|t| !t.is_empty()).unwrap_or_else(|| created.to_string()),
            timestamp: updated.to_string(),
            model: None,
            wsl_distro: None,
            ssh_connection_id: None,
        });
    }
    sessions
}
