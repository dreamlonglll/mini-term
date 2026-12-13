//! AI CLI 会话记录读取与谱系扫描（原 `src-tauri/src/ai_sessions.rs`）。
//!
//! Claude / Codex / Grok / pi / OMP / agy 支持本地历史列表与正文；pi 和 OMP 共用定位、
//! 消息解析与桌面历史读取；agy 的存储层在 `agy.rs`、列表 / 正文 / 镜像定位在
//! `agy_history.rs`。opencode 只有状态与移动端指令，镜像必须跳过启发式
//! 绑定，否则会把同项目其它 agent 的最新记录贴到该 pane。
//!
//! 原本的 `#[tauri::command]` 全部去掉,函数签名不变;跨模块共享的
//! `pub(crate)` 项一律放宽成 `pub` —— 原来的消费者(remote_ssh / usage_stats /
//! mobile_mirror)迁移后各自成 crate,只能从这里 `pub` 出去。

mod agy;
mod agy_history;
mod codex;
mod delete;
mod grok;
mod lineage;
mod omp;
mod pi_history;
mod sources;
mod tool_activity;
mod tool_path;

pub use agy::{
    AGY_INDEX_SNAPSHOT_MAX_BYTES, AgyConversation, AgyStep, AgyStepKind, AgyToolCall,
    agy_app_data_dir, agy_config_dir, agy_looks_like_question_answer,
    agy_question_answer_from_step, agy_question_from_line, agy_question_from_step,
    agy_summaries_db_path_in, agy_tool_result_text, agy_transcript_path_in, agy_user_request_text,
    file_uri_to_path, find_agy_transcript, normalize_db_time, parse_agy_step, parse_workspace_uris,
    read_agy_conversations, read_agy_conversations_from, read_agy_conversations_from_snapshot,
    read_agy_conversations_via_snapshot, read_agy_transcript,
};
pub use agy_history::{
    agy_dialogue_step_from_line, agy_first_user_text_from_str, agy_message_from_step,
    agy_session_title_from_head, newest_agy_transcript,
};
pub use codex::{
    CodexSessionMeta, codex_message_from_line, codex_meta_from_line,
    codex_question_answer_from_line, codex_question_from_line, codex_user_title_from_line,
    collect_codex_session_paths, load_codex_thread_names,
};
pub use delete::{
    SessionDeleteError, SessionDeletePlan, SessionDeleteTarget, execute_session_delete,
    plan_session_delete, session_delete_supported, written_recently_at,
};
pub use grok::{
    GrokUpdateParser, decode_grok_cwd_dir, find_grok_cwd_dirs, find_grok_session_dir,
    grok_question_answer_from_line, grok_question_from_line, grok_updates_path,
};
pub use lineage::{
    BookkeptLineageEdge, LineageEdge, branch_title_from_texts, claude_branch_title_from_lines,
    claude_fork_edge_from_lines, codex_fork_edge_from_meta_line, latest_model_from_lines,
    scan_session_lineage,
};
pub use omp::{
    OmpSessionMeta, collect_pi_session_paths, collect_pi_session_paths_in, find_omp_session_file,
    find_pi_session_file, newest_omp_session_file, newest_pi_session_file, omp_message_from_line,
    omp_question_answer_from_line, omp_question_from_line, omp_session_meta_from_line,
};
pub use tool_activity::{
    AiToolCall, TOOL_TARGET_MAX_CHARS, agy_tool_calls_from_line, agy_tool_calls_from_step,
    claude_tool_calls_from_line, codex_tool_calls_from_line, grok_tool_calls_from_line,
    omp_tool_calls_from_line, pi_tool_calls_from_line, summarize_tool_target,
};
pub use tool_path::ToolPathScope;

use agy_history::{read_agy_session_content, read_wsl_agy_session_content};
use codex::{read_codex_session_content, read_wsl_codex_session_content};
use grok::read_grok_session_content;
use lineage::latest_model_from_file_tail;
use omp::PiFlavor;
use pi_history::read_pi_family_session_content;

use crate::agent::AgentKind;
use crate::scan_scope::ScanScope;
use mt_core::path_key::{posix_ci_eq_key, strip_verbatim_prefix, windows_eq_key};
use serde::Serialize;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::atomic::{self, AtomicU64};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

const MAX_CLAUDE_SESSION_FILES_TO_SCAN: usize = 300;
const MAX_CODEX_SESSION_FILES_TO_SCAN: usize = 500;
// WSL 侧经 \\wsl$ 走 9P 协议,逐文件读慢(毫秒级往返),上限下调。
const MAX_WSL_CLAUDE_SESSION_FILES_TO_SCAN: usize = 100;
const MAX_WSL_CODEX_SESSION_FILES_TO_SCAN: usize = 200;
pub const MAX_SESSIONS_PER_SOURCE: usize = 80;
pub const MAX_TOTAL_SESSIONS: usize = 120;
const SESSION_CACHE_TTL: Duration = Duration::from_secs(2);
// WSL 扫描代价高(9P + 可能触发 VM 冷启动),TTL 放宽;手动刷新走 force 绕过。
const WSL_SESSION_CACHE_TTL: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub struct CachedSessions {
    pub loaded_at: Instant,
    pub sessions: Vec<AiSession>,
}

static SESSION_CACHE: OnceLock<Mutex<HashMap<String, CachedSessions>>> = OnceLock::new();

/// 会话列表缓存(Windows / WSL / SSH 远程三来源共用同一 map,key 前缀区分)。
/// 锁契约:即取即放,**绝不跨慢 IO 持锁**(见 spec/backend/wsl-unc-session-scanning.md)。
pub fn session_cache() -> &'static Mutex<HashMap<String, CachedSessions>> {
    SESSION_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

static SESSION_CACHE_EPOCH: AtomicU64 = AtomicU64::new(0);

/// 缓存代号。扫描开工前取一次,写回前比对:对不上说明扫描期间缓存被作废过
/// ([`invalidate_session_cache`]),这份结果可能含已删的会话,不许写回。
pub fn session_cache_epoch() -> u64 {
    SESSION_CACHE_EPOCH.load(atomic::Ordering::SeqCst)
}

/// 作废全部来源的列表缓存(会话被删之后)。TTL 只有几秒,整张清掉没有代价,也省得
/// 为一个会话去推算它落在哪几把 key 下。
pub fn invalidate_session_cache() {
    SESSION_CACHE_EPOCH.fetch_add(1, atomic::Ordering::SeqCst);
    session_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiSession {
    pub id: String,
    pub session_type: String, // "claude" | "codex" | "grok" | "pi" | "omp" | "agy"
    pub title: String,
    pub timestamp: String, // ISO 8601
    /// 会话最新使用的模型（Claude: 尾窗反扫 assistant 行 message.model;
    /// Codex: turn_context 的 payload.model; Grok: summary.json 的
    /// current_model_id; agy: transcript 尾窗里最近一步 PLANNER_RESPONSE.model）。
    /// 前端按模型名推厂商图标——CLI ≠ 模型厂商
    /// （claude CLI 挂 GLM/DeepSeek 中转是常见用法）。None = 识别不出,回落 CLI 图标。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// 会话来源:Some = 该 WSL 发行版内的会话,None = Windows 宿主会话。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wsl_distro: Option<String>,
    /// 会话来源:Some = 该 SSH 连接指向的远程机器上的会话(SSH 远程项目),
    /// None = 本机来源。与 `wsl_distro` 同为 CONTEXT.md「会话来源」标识,互斥。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh_connection_id: Option<String>,
    /// 这条会话是按哪个本机项目路径列出来的(查询路径)。本 crate 的列表函数一律留
    /// `None`;会话面板把项目自己与它的 git worktree 子项目分路查询、合并成一张表时逐条
    /// 填上,预览 / 删除 / 续接据此回到会话真正所在的目录 —— 起在 worktree 里的会话
    /// 按项目根既读不到正文(各家按 cwd 分桶),也续接不了。
    /// `None` = 调用方自己知道路径(按调用方的项目路径处理)。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_path: Option<String>,
}

/// 获取用户 home 目录
fn home_dir() -> Option<PathBuf> {
    dirs::home_dir()
}

/// 该 agent 是否有对话镜像能解析的本机会话记录（Claude / Codex / pi / Grok / OMP）。
///
/// 输入检测能认出的 agent 比这宽（opencode 也在 `detect::AI_COMMANDS` 里）。
/// 未支持的 agent 必须跳过启发式绑定，否则会把同项目里别家的最新会话贴到该 pane。
///
/// 识别走 [`AgentKind::parse`](hook 上报的 `claude-code` 与输入检测的 `claude`
/// 都认得),能力位查 [`crate::agent::AgentSpec::session_log`]。
///
/// (原本长在 `mobile_mirror.rs` 里;记录形态的判定属于本 crate,镜像迁到
/// mt-relay 后从这里引。)
pub fn agent_has_session_log(agent: &str) -> bool {
    AgentKind::parse(agent).is_some_and(|k| k.spec().session_log)
}

/// 从 Claude 会话 jsonl 文本中提取首个非空 `cwd` 字段。
/// 前部行可能是无 cwd 的 summary/meta,逐行找到即止;非 JSON 行忽略。
fn extract_session_cwd(jsonl: &str) -> Option<String> {
    for line in jsonl.lines() {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
            if let Some(cwd) = v.get("cwd").and_then(|c| c.as_str()) {
                if !cwd.is_empty() {
                    return Some(cwd.to_string());
                }
            }
        }
    }
    None
}

/// 按 session id 在 `~/.claude/projects` 各桶中反查 Claude 会话的启动 cwd。
///
/// `claude --resume` 只在当前目录对应的桶里找会话,起于子目录的会话必须回到
/// 原目录才能恢复;桶目录名是有损编码(所有非字母数字都变 `-`),不做反解码,
/// 直接按 `<id>.jsonl` 文件名精确命中后读记录内的真实 cwd。
/// 供续接链路对无 cwd 的存量 pane 记录做兜底反查,查到由前端写回持久化。
/// session id 白名单:字母数字与 `-` `_`(Claude UUID / Codex rollout id /
/// Grok UUIDv7 均落在其中)。id 来自前端 invoke 参数或持久化数据,不可信,
/// 拼进文件路径前必须过这道,挡 `../` 一类穿越。
pub fn session_id_path_safe(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

pub fn lookup_ai_session_cwd(session_id: String) -> Option<String> {
    // 与前端 resume 命令的校验同口径,顺带防路径拼接注入
    if !session_id_path_safe(&session_id) {
        return None;
    }
    lookup_claude_session_cwd_in(&claude_projects_dir()?, &session_id)
}

/// [`lookup_ai_session_cwd`] 的可测形态(`projects_dir` = `~/.claude/projects`)。
///
/// 返回的是**文件所在桶对应的那个 cwd**:`claude --resume` 只认当前目录的桶。普通会话就是
/// 首个 cwd;会话中途进了 git worktree 的,文件已被搬进 worktree 路径的桶,记录前半段的
/// cwd 还是项目根、后半段才是 worktree 路径 —— 取首个就会在项目根续接、报
/// `No conversation found`。
fn lookup_claude_session_cwd_in(projects_dir: &Path, session_id: &str) -> Option<String> {
    let target = format!("{session_id}.jsonl");
    for entry in fs::read_dir(projects_dir).ok()?.flatten() {
        let candidate = entry.path().join(&target);
        if !candidate.is_file() {
            continue;
        }
        let bucket = entry.file_name().to_string_lossy().into_owned();
        let Ok(file) = fs::File::open(&candidate) else {
            continue;
        };
        let lines = BufReader::new(file).lines().map_while(Result::ok);
        if let Some(cwd) = session_cwd_for_bucket(lines, &bucket) {
            // 目录可能已经不在了（worktree 被移除、项目搬家）。返回它只会让
            // 续接时的 create_pty 直接失败、pane 变 error —— 不如当作查不到，
            // 让前端回落 pane 自己的 cwd。
            if Path::new(&cwd).is_dir() {
                return Some(cwd);
            }
        }
    }
    None
}

/// 记录里第一个「编码后就是所在桶名(含大小写 / 尾部 `-` 变体)」的 cwd;一个都对不上
/// 回落首个 cwd(与改动前的口径一致)。
///
/// 普通会话第一条带 cwd 的记录就命中、立即返回;只有搬过桶的会话才往后读到搬家点
/// (只解析含 `"cwd"` 的行)。调用方只在续接 / fork 前、后台线程上调。
fn session_cwd_for_bucket(lines: impl IntoIterator<Item = String>, bucket: &str) -> Option<String> {
    let mut first: Option<String> = None;
    for line in lines {
        if !line.contains("\"cwd\"") {
            continue;
        }
        let Some(cwd) = extract_session_cwd(&line) else {
            continue;
        };
        if is_encoded_variant(bucket, &encode_project_path(&cwd)) {
            return Some(cwd);
        }
        first.get_or_insert(cwd);
    }
    first
}

/// cwd 比较用的路径语义。Claude/Codex 的会话文件里记录的是运行时 cwd,
/// Windows 宿主与 WSL 发行版内的 cwd 语义不同,匹配时必须用对应的 normalize。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PathStyle {
    /// Windows 语义:[`windows_eq_key`](分隔符不分 `\` `/`、不区分大小写、去尾随分隔符)
    Windows,
    /// Unix 语义:[`posix_ci_eq_key`](保留 `/`、`\` 不当分隔符、lowercase、去尾部 `/`)。
    /// 不能复用 Windows 版(POSIX 文件名里的 `\` 会被它当成分隔符)。
    /// lowercase 是因为 drvfs(/mnt/*)默认大小写不敏感,同一目录可能以不同大小写出现。
    Unix,
}

impl PathStyle {
    fn normalize(self, path: &str) -> String {
        match self {
            PathStyle::Windows => windows_eq_key(path),
            PathStyle::Unix => posix_ci_eq_key(path),
        }
    }
}

/// 将项目路径编码为 Claude 项目目录名。
/// Claude Code 会把 cwd 中**所有非字母数字字符**(含 `:` `\` `/` `.` 空格及中文等)
/// 统一替换为 `-`,而非仅替换路径分隔符。
/// 例如 `D:\Git\bhyt-一体机` → `D--Git-bhyt----`;
/// 对 unix cwd 同样成立:`/mnt/d/git/foo` → `-mnt-d-git-foo`。
/// pub:SSH 远程项目的会话扫描(`mt-remote` 的 `sessions.rs`)复用同一编码。
pub fn encode_project_path(project_path: &str) -> String {
    project_path
        .trim_end_matches(['/', '\\'])
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// 目录名是否为编码名的「变体」:大小写不同(drvfs 大小写不敏感,WSL 内
/// `cd /mnt/d/GIT/foo` 也能进同一目录)或仅多出尾部 `-`(带尾部斜杠的同一项目)。
/// 编码有损,变体命中后仍需读 jsonl 内真实 cwd 精确校验,防止吃进兄弟项目。
pub fn is_encoded_variant(dir_name: &str, encoded: &str) -> bool {
    // encoded 只含 ASCII 字母数字与 `-`,lowercase 后 byte 长度不变,切片安全
    let dn = dir_name.to_lowercase();
    let en = encoded.to_lowercase();
    dn.starts_with(&en) && dn[en.len()..].chars().all(|c| c == '-')
}

/// 在指定 `.claude/projects` 目录下查找项目对应的所有 Claude 项目目录
/// (含尾部斜杠 / 大小写差异导致的变体)
fn find_claude_project_dirs_in(
    projects_dir: &Path,
    project_path: &str,
    style: PathStyle,
) -> Vec<PathBuf> {
    let encoded = encode_project_path(project_path);
    let normalized_project = style.normalize(project_path);

    let entries = match fs::read_dir(projects_dir) {
        Ok(e) => e,
        Err(_) => return vec![],
    };

    let mut dirs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let dir_name = match path.file_name().and_then(|n| n.to_str()) {
            Some(n) => n,
            None => continue,
        };
        if dir_name == encoded {
            // 名称完全一致:直接采用
            dirs.push(path);
        } else if is_encoded_variant(dir_name, &encoded) {
            // 变体:可能是「同一项目的尾部斜杠/大小写变体」,也可能是「前缀相同的不同项目」
            // (如 `D:\Git\bhyt` 会前缀匹配到 `D:\Git\bhyt-一体机` 的目录 `D--Git-bhyt----`),
            // 读取会话文件内的真实 cwd 做精确校验,避免把兄弟项目的会话也吃进来。
            if dir_matches_project(&path, &normalized_project, style) {
                dirs.push(path);
            }
        }
    }

    dirs
}

/// 本机 `~/.claude/projects`(不检查是否存在)。
pub fn claude_projects_dir() -> Option<PathBuf> {
    Some(home_dir()?.join(".claude").join("projects"))
}

/// 按 `<session_id>.jsonl` 精确文件名在 `projects_dir` 下的**全部**桶里找 Claude 会话文件。
///
/// 用途:按 hook 会话 id 定位、项目桶却找不到的兜底。Claude Code 在会话中途 EnterWorktree 后
/// 会把 transcript 整份搬进 worktree 路径对应的桶(如 `D--Git-x--claude-worktrees-y`),
/// 旧桶不留文件 —— 那个桶名不是项目编码名的变体,[`find_claude_project_dirs`] 认不出。
///
/// 只 stat、不读文件内容(调用方在定位不到时会按秒轮询);id 先过路径白名单,
/// 且应来自该 pane 自己的 hook,不会串到别的会话。
pub fn find_claude_session_file_any_bucket_in(
    projects_dir: &Path,
    session_id: &str,
) -> Option<PathBuf> {
    if !session_id_path_safe(session_id) {
        return None;
    }
    let target = format!("{session_id}.jsonl");
    fs::read_dir(projects_dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path().join(&target))
        .find(|candidate| candidate.is_file())
}

/// Claude Code 把 git worktree 建在 `<项目根>/.claude/worktrees/<名>` 下,对应的桶名是
/// 「项目编码名 + `--claude-worktrees-` + 名」。
const CLAUDE_WORKTREE_BUCKET_INFIX: &str = "--claude-worktrees-";

/// 项目的 Claude worktree 桶(`<编码项目路径>--claude-worktrees-*`,大小写不敏感)。
///
/// 会话中途 `EnterWorktree` 后,Claude Code 把 transcript 整份搬进 worktree 路径对应的桶
/// (记录里多出 `type=relocated` / `worktree-state` 行,原桶不留文件);这些桶不是
/// [`find_claude_project_dirs_in`] 认的编码名变体。**桶里可能还有直接起在 worktree 里的
/// 会话**,调用方按用途自己决定收不收(会话列表只收「起于项目根」的,见
/// [`claude_session_started_in`])。只按目录名匹配、不读文件。
pub(crate) fn find_claude_worktree_dirs_in(
    projects_dir: &Path,
    project_path: &str,
) -> Vec<PathBuf> {
    let prefix = format!(
        "{}{CLAUDE_WORKTREE_BUCKET_INFIX}",
        encode_project_path(project_path)
    )
    .to_lowercase();
    let Ok(entries) = fs::read_dir(projects_dir) else {
        return vec![];
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_dir()
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(str::to_lowercase)
                    .is_some_and(|name| name.len() > prefix.len() && name.starts_with(&prefix))
        })
        .collect()
}

/// Windows 宿主视角的 [`find_claude_worktree_dirs_in`]。
pub fn find_claude_worktree_dirs(project_path: &str) -> Vec<PathBuf> {
    claude_projects_dir()
        .map(|dir| find_claude_worktree_dirs_in(&dir, project_path))
        .unwrap_or_default()
}

/// 会话是否起于 `normalized_project`(记录里首个 cwd,读前 50 行)。
/// 用于从 worktree 桶里挑出「起于项目根、后来被搬进 worktree 桶」的会话。
fn claude_session_started_in(path: &Path, normalized_project: &str, style: PathStyle) -> bool {
    let Ok(file) = fs::File::open(path) else {
        return false;
    };
    let head: Vec<String> = BufReader::new(file)
        .lines()
        .map_while(Result::ok)
        .take(50)
        .collect();
    extract_session_cwd(&head.join("\n"))
        .is_some_and(|cwd| style.normalize(&cwd) == normalized_project)
}

/// 会话文件是否就在 `cwd` 对应的桶里 —— `claude --resume` 只认这个桶。
/// 会话中途进过 git worktree 时,hook 记下的启动目录已不是它所在的桶。
pub fn claude_session_in_cwd_bucket(cwd: &str, session_id: &str) -> bool {
    if !session_id_path_safe(session_id) {
        return false;
    }
    claude_projects_dir().is_some_and(|dir| {
        dir.join(encode_project_path(cwd))
            .join(format!("{session_id}.jsonl"))
            .is_file()
    })
}

/// Windows 宿主视角:查找项目路径对应的所有 Claude 项目目录
pub fn find_claude_project_dirs(project_path: &str) -> Vec<PathBuf> {
    let home = match home_dir() {
        Some(h) => h,
        None => return vec![],
    };
    let projects_dir = home.join(".claude").join("projects");
    if !projects_dir.exists() {
        return vec![];
    }
    find_claude_project_dirs_in(&projects_dir, project_path, PathStyle::Windows)
}

/// 读取 Claude 项目目录下任一 jsonl 的 `cwd` 字段,确认其是否就是目标项目。
/// 用于消除目录名编码有损导致的前缀误匹配。
fn dir_matches_project(dir: &Path, normalized_project: &str, style: PathStyle) -> bool {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return false,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let file = match fs::File::open(&path) {
            Ok(f) => f,
            Err(_) => continue,
        };
        let reader = BufReader::new(file);
        for line in reader.lines().take(5) {
            let line = match line {
                Ok(l) => l,
                Err(_) => continue,
            };
            if let Ok(obj) = serde_json::from_str::<serde_json::Value>(&line) {
                if let Some(cwd) = obj.get("cwd").and_then(|v| v.as_str()) {
                    return style.normalize(cwd) == normalized_project;
                }
            }
        }
    }
    false
}

// 路径比较键(原 `normalize_path` / `normalize_unix_path`)已收进
// `mt_core::path_key`:Windows 语义用 `windows_eq_key`,WSL 内 / SSH 远程 cwd 用
// `posix_ci_eq_key`。

// ─── WSL 路径推导 ──────────────────────────────────────────────

/// Windows 盘符路径 → WSL 默认 automount 挂载路径(`D:\Git\foo` → `/mnt/d/Git/foo`)。
/// 只支持默认 `/mnt` 挂载根,不解析 /etc/wsl.conf 自定义 root。
/// 盘符转小写(WSL 挂载点为小写),其余路径段保留原大小写
/// (drvfs 大小写不敏感,匹配阶段统一 lowercase 比较)。
/// 非盘符路径(UNC / 相对路径)返回 None。
fn windows_path_to_wsl_mnt(path: &str) -> Option<String> {
    // 剥盘符 verbatim 前缀 `\\?\C:\...`;`\\?\UNC\...` 剥成 `\\...` 后首字节非盘符,自然落 None
    let s = strip_verbatim_prefix(path);
    let s = s.as_ref();
    let bytes = s.as_bytes();
    if bytes.len() < 2 || bytes[1] != b':' || !bytes[0].is_ascii_alphabetic() {
        return None;
    }
    let drive = (bytes[0] as char).to_ascii_lowercase();
    let rest = s[2..].replace('\\', "/");
    let rest = rest.trim_matches('/');
    if rest.is_empty() {
        Some(format!("/mnt/{}", drive))
    } else {
        Some(format!("/mnt/{}/{}", drive, rest))
    }
}

/// 推导 WSL 会话来源:(distro, unix cwd)。
/// - 项目根是 WSL UNC(WSL 根项目):从路径解析,忽略入参 distro;
/// - 项目根是 Windows 盘符路径(WSL 关联项目):必须给 distro,按 /mnt 规则映射;
/// - 其他情况(无 distro / 非盘符路径)返回 None。
fn derive_wsl_target(project_path: &str, distro: Option<String>) -> Option<(String, String)> {
    if let Some(wsl) = crate::util::parse_wsl_unc(project_path) {
        return Some((wsl.distro, wsl.unix_path));
    }
    let distro = distro.filter(|d| !d.is_empty())?;
    let unix_cwd = windows_path_to_wsl_mnt(project_path)?;
    Some((distro, unix_cwd))
}

/// 枚举发行版内可能装有 claude/codex/agy 的 home:`\home\*` + `\root`,
/// 凡含 `.claude`、`.codex` 或 `.gemini/antigravity-cli` 目录的都纳入(多用户 distro 场景;
/// 防串项目由 cwd / workspace_uris 精确校验兜底)。发行版未安装 / VM 启动失败等一切 IO 失败
/// 静默返回空。
/// 注意:读 `\\wsl$\<distro>\` 时若 VM 未运行,Windows 会自动启动它(可能数秒)。
fn wsl_candidate_homes(distro: &str) -> Vec<PathBuf> {
    let root = PathBuf::from(format!(r"\\wsl$\{}", distro));
    let mut homes: Vec<PathBuf> = Vec::new();

    if let Ok(entries) = fs::read_dir(root.join("home")) {
        for entry in entries.flatten() {
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                homes.push(entry.path());
            }
        }
    }
    homes.push(root.join("root"));

    homes.retain(|h| {
        h.join(".claude").is_dir()
            || h.join(".codex").is_dir()
            || h.join(".gemini").join("antigravity-cli").is_dir()
    });
    homes
}

// ─── Claude Sessions ───────────────────────────────────────────

/// 扫描指定 home 下的 Claude 会话。`wsl_distro` 为来源标识,一并写进结果。
fn get_claude_sessions_in(
    home: &Path,
    project_path: &str,
    style: PathStyle,
    max_files: usize,
    wsl_distro: Option<&str>,
) -> Vec<AiSession> {
    let projects_dir = home.join(".claude").join("projects");
    if !projects_dir.exists() {
        return vec![];
    }
    let project_dirs = find_claude_project_dirs_in(&projects_dir, project_path, style);
    let worktree_dirs = find_claude_worktree_dirs_in(&projects_dir, project_path);
    if project_dirs.is_empty() && worktree_dirs.is_empty() {
        return vec![];
    }

    let mut paths: Vec<PathBuf> = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();
    collect_claude_jsonl(&project_dirs, &mut seen_ids, &mut paths);

    // 会话中途进了 git worktree:transcript 被整份搬进 worktree 路径的桶。只收「起于本项目
    // 根」的(首个 cwd 等于项目);直接起在 worktree 里的会话与起于子目录的会话同口径,不列。
    // 先按 mtime 截断再读头,worktree 桶里文件再多也只读这么多个。
    if !worktree_dirs.is_empty() {
        let mut moved = Vec::new();
        collect_claude_jsonl(&worktree_dirs, &mut seen_ids, &mut moved);
        sort_newest_session_paths(&mut moved, max_files);
        let normalized_project = style.normalize(project_path);
        paths.extend(
            moved
                .into_iter()
                .filter(|p| claude_session_started_in(p, &normalized_project, style)),
        );
    }

    sort_newest_session_paths(&mut paths, max_files);

    let mut sessions = Vec::new();
    for path in paths {
        if sessions.len() >= MAX_SESSIONS_PER_SOURCE {
            break;
        }

        let id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();

        let (title, timestamp) = read_claude_session_info(&path);

        sessions.push(AiSession {
            id,
            session_type: "claude".to_string(),
            title,
            timestamp,
            model: latest_model_from_file_tail(&path),
            wsl_distro: wsl_distro.map(String::from),
            ssh_connection_id: None,
            project_path: None,
        });
    }

    sessions
}

/// 把 `dirs` 下的 `*.jsonl` 按会话 id(文件名)去重收进 `out`。
fn collect_claude_jsonl(
    dirs: &[PathBuf],
    seen_ids: &mut std::collections::HashSet<String>,
    out: &mut Vec<PathBuf>,
) {
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let id = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            if seen_ids.insert(id) {
                out.push(path);
            }
        }
    }
}

/// Windows 宿主视角的 Claude 会话扫描
fn get_claude_sessions(project_path: &str) -> Vec<AiSession> {
    let home = match home_dir() {
        Some(h) => h,
        None => return vec![],
    };
    get_claude_sessions_in(
        &home,
        project_path,
        PathStyle::Windows,
        MAX_CLAUDE_SESSION_FILES_TO_SCAN,
        None,
    )
}

/// 读取 Claude JSONL,提取第一条 user message 的内容和时间戳
fn read_claude_session_info(path: &Path) -> (String, String) {
    let file = match fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return ("Untitled".into(), String::new()),
    };

    let reader = BufReader::new(file);
    let lines: Vec<String> = reader.lines().take(50).filter_map(Result::ok).collect();
    claude_session_info_from_lines(lines.iter().map(String::as_str))
}

/// 从会话文件的前若干行提取 (title, timestamp)。行级纯函数,本地(BufReader)
/// 与远程(SFTP 读头部字节后按行切)两条路径共用。
pub fn claude_session_info_from_lines<'a>(
    lines: impl IntoIterator<Item = &'a str>,
) -> (String, String) {
    for line in lines {
        let obj: serde_json::Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => continue,
        };

        if obj.get("type").and_then(|t| t.as_str()) != Some("user") {
            continue;
        }

        let content_val = obj.pointer("/message/content");

        let content = if let Some(s) = content_val.and_then(|c| c.as_str()) {
            s.to_string()
        } else if let Some(arr) = content_val.and_then(|c| c.as_array()) {
            // 多模态消息:取第一个 text block
            arr.iter()
                .filter_map(|item| {
                    if item.get("type").and_then(|t| t.as_str()) == Some("text") {
                        item.get("text").and_then(|t| t.as_str()).map(String::from)
                    } else {
                        None
                    }
                })
                .next()
                .unwrap_or_else(|| "Untitled".into())
        } else {
            "Untitled".into()
        };

        // 跳过系统注入消息(如 /clear 等本地命令产生的 <local-command-caveat> 等)
        let trimmed = content.trim_start();
        if trimmed.starts_with('<') {
            continue;
        }

        // 截断到 100 字符
        let title: String = content.chars().take(100).collect();

        let timestamp = obj
            .get("timestamp")
            .and_then(|t| t.as_str())
            .unwrap_or("")
            .to_string();

        return (title, timestamp);
    }

    ("Untitled".into(), String::new())
}

/// 按 mtime 降序排列会话文件路径并截到 limit。
/// decorate-sort-undecorate:每个 path 只 stat 一次,而不是在比较器里 stat
/// (比较器每次 2 次 syscall × O(n log n) 次,数百个 Codex rollout 文件时是可观的 IO)。
/// 取不到 mtime(扫描后刚被删/无权限)的一律沉到末尾,彼此之间按路径降序 ——
/// Codex/Claude 的文件名带时间戳前缀,路径序近似时间序。旧比较器对这类路径
/// 给的是不满足传递性的序,顺带一并修正。
pub fn sort_newest_session_paths(paths: &mut Vec<PathBuf>, limit: usize) {
    let mut decorated: Vec<(Option<SystemTime>, PathBuf)> = std::mem::take(paths)
        .into_iter()
        .map(|p| (p.metadata().and_then(|m| m.modified()).ok(), p))
        .collect();

    decorated.sort_by(|(ta, pa), (tb, pb)| match (ta, tb) {
        (Some(ta), Some(tb)) => tb.cmp(ta),
        // 有 mtime 的一律排在无 mtime 的前面,两边都没有则退回路径降序
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => pb.cmp(pa),
    });

    decorated.truncate(limit);
    paths.extend(decorated.into_iter().map(|(_, p)| p));
}

// ─── Session Content ──────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiSessionMessage {
    pub role: String,
    pub content: String,
    pub timestamp: String,
}

fn extract_text_content(content_val: Option<&serde_json::Value>) -> String {
    match content_val {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Array(arr)) => {
            let texts: Vec<String> = arr
                .iter()
                .filter_map(|item| {
                    let t = item.get("type").and_then(|t| t.as_str())?;
                    match t {
                        "text" | "output_text" | "input_text" => {
                            item.get("text").and_then(|t| t.as_str()).map(String::from)
                        }
                        _ => None,
                    }
                })
                .collect();
            texts.join("\n\n")
        }
        _ => String::new(),
    }
}

/// Claude 行级的「非对话正文」标记:带任一标记(值为 true)的行,type 是 user /
/// assistant 也不算对话。
/// - `isMeta`:Claude Code 代用户注入的内容 —— skill 正文("Base directory for this
///   skill…")、斜杠命令展开后的提示词、`<local-command-caveat>`、图片来源说明、
///   子代理 / 定时任务的来信等
/// - `isSidechain`:旧版 Claude Code 把子代理对话写在主会话文件里
/// - `isCompactSummary` / `isVisibleInTranscriptOnly`:/compact 之后的续接摘要,
///   TUI 只在 transcript 视图里显示
const CLAUDE_NON_DIALOGUE_FLAGS: [&str; 4] = [
    "isMeta",
    "isSidechain",
    "isCompactSummary",
    "isVisibleInTranscriptOnly",
];

/// user 文本以这些标签开头 = 整条是注入,不是用户键入:本地斜杠命令的输出 /
/// 提示(`/model`、`/clear` 之类)、后台任务的完成通知、`!` 命令的输出。
const CLAUDE_INJECTED_USER_TAGS: [&str; 6] = [
    "<local-command-stdout>",
    "<local-command-stderr>",
    "<local-command-caveat>",
    "<task-notification>",
    "<bash-stdout>",
    "<bash-stderr>",
];

const SYSTEM_REMINDER_OPEN: &str = "<system-reminder>";
const SYSTEM_REMINDER_CLOSE: &str = "</system-reminder>";

fn is_claude_non_dialogue_line(obj: &serde_json::Value) -> bool {
    CLAUDE_NON_DIALOGUE_FLAGS
        .iter()
        .any(|flag| obj.get(*flag).and_then(|v| v.as_bool()) == Some(true))
}

/// 剥掉成对的 `<system-reminder>…</system-reminder>` 块,剥过就顺手去首尾空白。
/// 缺闭合标签的原样保留 —— 宁可多显示一段,不吞用户正文。
fn strip_system_reminders(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains(SYSTEM_REMINDER_OPEN) {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(SYSTEM_REMINDER_OPEN) {
        let after_open = &rest[start + SYSTEM_REMINDER_OPEN.len()..];
        let Some(end) = after_open.find(SYSTEM_REMINDER_CLOSE) else {
            break;
        };
        out.push_str(&rest[..start]);
        rest = &after_open[end + SYSTEM_REMINDER_CLOSE.len()..];
    }
    out.push_str(rest);
    std::borrow::Cow::Owned(out.trim().to_string())
}

/// `<tag>…</tag>` 之间的内容(首个匹配)。
fn tag_inner<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = text.find(&open)? + open.len();
    let len = text[start..].find(&close)?;
    Some(&text[start..start + len])
}

/// 斜杠命令行(`<command-name>/x</command-name>` 伴 `<command-message>` /
/// `<command-args>`,三者先后顺序随版本变)还原成用户键入的 `/x args`。
fn claude_slash_command_text(text: &str) -> Option<String> {
    let name = tag_inner(text, "command-name")?.trim();
    if name.is_empty() {
        return None;
    }
    let mut out = if name.starts_with('/') {
        name.to_string()
    } else {
        format!("/{name}")
    };
    if let Some(args) = tag_inner(text, "command-args")
        .map(str::trim)
        .filter(|a| !a.is_empty())
    {
        out.push(' ');
        out.push_str(args);
    }
    Some(out)
}

/// Claude user 行的可显示正文。None = 整条都是注入(或剥完为空)。
///
/// 剥 `<system-reminder>` 块;本地命令输出 / 后台任务通知一类注入整条丢弃;
/// 斜杠命令与 `!` 命令还原成用户键入的样子(`/x args`、`!cmd`)——移动端发来的
/// 同文指令据此才对得上来源改标。`[Request interrupted by user…]` 打断标记保持
/// 原文(移动端渲染成灰色提示)。
fn claude_user_text(content: Option<&serde_json::Value>) -> Option<String> {
    let blocks: Vec<&str> = match content {
        Some(serde_json::Value::String(s)) => vec![s.as_str()],
        Some(serde_json::Value::Array(arr)) => arr
            .iter()
            .filter(|item| {
                matches!(
                    item.get("type").and_then(|t| t.as_str()),
                    Some("text" | "output_text" | "input_text")
                )
            })
            .filter_map(|item| item.get("text").and_then(|t| t.as_str()))
            .collect(),
        _ => return None,
    };
    // 逐块剥:整块都是 system-reminder 的 text 块剥完为空,直接丢
    let kept: Vec<std::borrow::Cow<'_, str>> = blocks
        .into_iter()
        .map(strip_system_reminders)
        .filter(|b| !b.trim().is_empty())
        .collect();
    if kept.is_empty() {
        return None;
    }
    let text = kept.join("\n\n");
    let head = text.trim_start();
    if CLAUDE_INJECTED_USER_TAGS
        .iter()
        .any(|tag| head.starts_with(tag))
    {
        return None;
    }
    if (head.starts_with("<command-name>") || head.starts_with("<command-message>"))
        && let Some(command) = claude_slash_command_text(head)
    {
        return Some(command);
    }
    if head.starts_with("<bash-input>")
        && let Some(cmd) = tag_inner(head, "bash-input")
            .map(str::trim)
            .filter(|c| !c.is_empty())
    {
        return Some(format!("!{cmd}"));
    }
    Some(text)
}

/// Claude system 行里用户键入的本地斜杠命令,还原成 `/x args`。其余 system 行 → None。
///
/// 新版 Claude Code 对「立即执行」的本地命令(如 `/usage`、`/context`)把**命令行**
/// 也记成 `type:"system", subtype:"local_command"`,`content` 是与 user 行同一套的
/// `<command-name>` / `<command-message>` / `<command-args>` 标签;另一些本地命令
/// (如 `/clear`)的命令行仍是 user 行。两种情况下命令输出都另起一条同 subtype 的
/// system 行,`content` 以 `<local-command-stdout>`(出错时 `<local-command-stderr>`)
/// 开头,另带结构化的 `commandRun` 字段。
///
/// 只认**以命令标签开头**的命令行:输出行、以及同 subtype 下的其他提示文本
/// (会话恢复 / 更新提示之类)都不是用户键入,一律不出。
fn claude_local_command_text(obj: &serde_json::Value) -> Option<String> {
    if obj.get("subtype").and_then(|s| s.as_str()) != Some("local_command") {
        return None;
    }
    let head = obj.get("content")?.as_str()?.trim_start();
    if !(head.starts_with("<command-name>") || head.starts_with("<command-message>")) {
        return None;
    }
    claude_slash_command_text(head)
}

/// 解析 Claude JSONL 的一行为消息。非 user/assistant(本地命令的 system 行除外)/
/// 空内容 / 非 JSON → None。
/// 行级纯函数,本地与远程(SFTP)两条正文读取路径、移动端对话镜像共用。
///
/// 只留对话正文:带 `CLAUDE_NON_DIALOGUE_FLAGS` 标记的行整行跳过(两种角色都是),
/// user 行再经 `claude_user_text` 滤掉系统注入。镜像依赖这一口径判断「用户动过」:
/// 能解析出的 user 消息才清挂起提问,回合中途注入的 skill 正文等不算。
///
/// 例外一条 system 行:立即执行的本地斜杠命令(见 [`claude_local_command_text`])
/// 是用户亲手键入的,按 user 消息给出 `/x args`,与 user 行里的斜杠命令同一形态
/// —— 三处读者(镜像 / 本地面板 / SFTP 面板)都该显示它,移动端发的同文指令也据此
/// 对得上来源改标;它同样清镜像的挂起提问(用户确实动过)。
pub fn claude_message_from_line(line: &str) -> Option<AiSessionMessage> {
    let obj: serde_json::Value = serde_json::from_str(line).ok()?;
    if is_claude_non_dialogue_line(&obj) {
        return None;
    }

    let (role, content) = match obj.get("type").and_then(|t| t.as_str()) {
        Some("user") => ("user", claude_user_text(obj.pointer("/message/content"))?),
        Some("assistant") => (
            "assistant",
            extract_text_content(obj.pointer("/message/content")),
        ),
        Some("system") => ("user", claude_local_command_text(&obj)?),
        _ => return None,
    };
    if content.is_empty() {
        return None;
    }

    let timestamp = obj
        .get("timestamp")
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .to_string();

    Some(AiSessionMessage {
        role: role.to_string(),
        content,
        timestamp,
    })
}

// ─── Agent 提问(Claude AskUserQuestion)────────────────────────
//
// 提问在会话记录里是 assistant 行的 `tool_use` 块(name=AskUserQuestion),
// 题目与选项在 input.questions;作答是后续 user 行的 `tool_result` 块,
// 选中项的结构化映射在该行顶层 `toolUseResult.answers`(question → label)。
// 这组解析供 mt-relay 对话镜像把提问下发到移动端;桌面 AI 历史面板不用它。

/// agent 提问的一个选项。
#[derive(Debug, Clone, PartialEq)]
pub struct AiQuestionOption {
    pub label: String,
    pub description: String,
}

/// agent 提问的一道题(一次 AskUserQuestion 调用可含多题,TUI 逐题推进)。
#[derive(Debug, Clone, PartialEq)]
pub struct AiQuestionItem {
    pub question: String,
    pub header: String,
    /// 题目标识:Codex 的 request_user_input 每题带 `id`(作答回执可能按它对账),
    /// Claude 的 AskUserQuestion 没有,留空
    pub id: String,
    pub options: Vec<AiQuestionOption>,
    pub multi_select: bool,
    /// TUI 初始高亮项。OMP 的 ask 支持 recommended；其余 agent 从首项开始。
    pub recommended_index: Option<usize>,
}

/// 从 assistant 行解析出的一次 agent 提问。
#[derive(Debug, Clone, PartialEq)]
pub struct AiQuestion {
    /// tool_use id:与后续 user 行的 tool_result 对账作答
    pub tool_use_id: String,
    pub items: Vec<AiQuestionItem>,
    pub timestamp: String,
}

/// 从 user 行解析出的工具结果归属:哪些 tool_use 已有回执,以及
/// AskUserQuestion 作答的 (题文 → 选中 label) 映射。
///
/// 行内不含工具名,单看本行分不出是不是提问的作答——由调用方拿挂起的
/// 提问 id 对账;`answers` 只在该行确为 AskUserQuestion 回执时非空
/// (旧版记录缺 `toolUseResult.answers` 时也为空,此时只能确认"已作答")。
#[derive(Debug, Clone, PartialEq)]
pub struct AiQuestionAnswer {
    pub tool_use_ids: Vec<String>,
    /// 题目(题文或题目 id)→ 选中 label 列表。Claude 的 toolUseResult.answers
    /// 值是单个字符串;Codex 的 output 值是 `{"answers":[label,…]}` 数组
    pub answers: HashMap<String, Vec<String>>,
    /// 任一 tool_result 块带 `is_error: true`——Esc 打断/工具报错的回执,
    /// 不是用户作出的选择,调用方据此区分「已作答」与「已打断」
    pub is_error: bool,
    pub timestamp: String,
}

fn line_timestamp(obj: &serde_json::Value) -> String {
    obj.get("timestamp")
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .to_string()
}

/// 把作答映射里的一个值归一化为 label 列表,吃三种形态:
/// 字符串(Claude)、字符串数组、`{"answers":[…]}` 对象(Codex)。空列表 → None。
pub(super) fn answer_labels(value: &serde_json::Value) -> Option<Vec<String>> {
    let labels: Vec<String> = match value {
        serde_json::Value::String(s) => vec![s.clone()],
        serde_json::Value::Array(arr) => arr
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect(),
        serde_json::Value::Object(_) => value
            .get("answers")
            .and_then(|a| a.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    if labels.is_empty() {
        None
    } else {
        Some(labels)
    }
}

/// 解析 Claude JSONL 的一行为 agent 提问。非 assistant 行 / 无 AskUserQuestion
/// tool_use 块 / 题目或选项为空 → None。与 `claude_message_from_line` 互补:
/// 同一行可能同时产出说明文字(text 块)与提问(tool_use 块),两者各自独立解析。
pub fn claude_question_from_line(line: &str) -> Option<AiQuestion> {
    let obj: serde_json::Value = serde_json::from_str(line).ok()?;
    if obj.get("type").and_then(|t| t.as_str()) != Some("assistant") {
        return None;
    }
    let content = obj.pointer("/message/content")?.as_array()?;
    let tool_use = content.iter().find(|item| {
        item.get("type").and_then(|t| t.as_str()) == Some("tool_use")
            && item.get("name").and_then(|n| n.as_str()) == Some("AskUserQuestion")
    })?;
    let tool_use_id = tool_use.get("id").and_then(|i| i.as_str())?.to_string();
    let items: Vec<AiQuestionItem> = tool_use
        .pointer("/input/questions")?
        .as_array()?
        .iter()
        .filter_map(|q| {
            let question = q.get("question").and_then(|v| v.as_str())?.to_string();
            let options: Vec<AiQuestionOption> = q
                .get("options")?
                .as_array()?
                .iter()
                .filter_map(|o| {
                    Some(AiQuestionOption {
                        label: o.get("label").and_then(|v| v.as_str())?.to_string(),
                        description: o
                            .get("description")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .to_string(),
                    })
                })
                .collect();
            if options.is_empty() {
                return None;
            }
            Some(AiQuestionItem {
                question,
                header: q
                    .get("header")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                id: String::new(),
                options,
                multi_select: q
                    .get("multiSelect")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                recommended_index: None,
            })
        })
        .collect();
    if items.is_empty() {
        return None;
    }
    Some(AiQuestion {
        tool_use_id,
        items,
        timestamp: line_timestamp(&obj),
    })
}

/// 解析 Claude JSONL 的一行为工具回执归属(user 行的 tool_result)。
/// 无 tool_result 块 → None。
pub fn claude_question_answer_from_line(line: &str) -> Option<AiQuestionAnswer> {
    let obj: serde_json::Value = serde_json::from_str(line).ok()?;
    if obj.get("type").and_then(|t| t.as_str()) != Some("user") {
        return None;
    }
    let content = obj.pointer("/message/content")?.as_array()?;
    let results: Vec<&serde_json::Value> = content
        .iter()
        .filter(|item| item.get("type").and_then(|t| t.as_str()) == Some("tool_result"))
        .collect();
    let tool_use_ids: Vec<String> = results
        .iter()
        .filter_map(|item| item.get("tool_use_id").and_then(|i| i.as_str()))
        .map(String::from)
        .collect();
    if tool_use_ids.is_empty() {
        return None;
    }
    let is_error = results
        .iter()
        .any(|item| item.get("is_error").and_then(|v| v.as_bool()) == Some(true));
    let mut answers = HashMap::new();
    if let Some(map) = obj
        .pointer("/toolUseResult/answers")
        .and_then(|v| v.as_object())
    {
        for (question, label) in map {
            if let Some(labels) = answer_labels(label) {
                answers.insert(question.clone(), labels);
            }
        }
    }
    Some(AiQuestionAnswer {
        tool_use_ids,
        answers,
        is_error,
        timestamp: line_timestamp(&obj),
    })
}

/// 从单个 Claude JSONL 会话文件读取全部消息
fn read_claude_messages_from_file(path: &Path) -> Result<Vec<AiSessionMessage>, String> {
    let file = fs::File::open(path).map_err(|e| format!("无法打开文件: {}", e))?;
    let reader = BufReader::new(file);
    let mut messages = Vec::new();
    // 显式循环而非 map_while(Result::ok):坏行(如非 UTF-8)只跳过该行,
    // 不中断迭代 —— map_while 会在首个 Err 处截断其后全部消息。
    for line in reader.lines() {
        let Ok(line) = line else { continue };
        if let Some(m) = claude_message_from_line(&line) {
            messages.push(m);
        }
    }
    Ok(messages)
}

fn read_claude_session_content(
    session_id: &str,
    project_path: &str,
) -> Result<Vec<AiSessionMessage>, String> {
    let projects_dir = claude_projects_dir().ok_or_else(|| "会话文件不存在".to_string())?;
    read_claude_session_content_in(&projects_dir, session_id, project_path)
}

/// [`read_claude_session_content`] 的可测形态(`projects_dir` = `~/.claude/projects`)。
///
/// 只在 `project_path` 自己的桶(含编码名变体)与它的 Claude worktree 桶里找 —— 与
/// [`get_claude_sessions_in`] 列出会话时看的是同一批桶,所以**列表用哪个路径查出来的,
/// 读正文就得传哪个路径**:git worktree 子项目里起的会话在 worktree 路径的桶里,按主项目
/// 根是找不到的(会话面板合并 worktree 会话时据此带上 [`AiSession::project_path`])。
fn read_claude_session_content_in(
    projects_dir: &Path,
    session_id: &str,
    project_path: &str,
) -> Result<Vec<AiSessionMessage>, String> {
    let mut dirs = if projects_dir.exists() {
        find_claude_project_dirs_in(projects_dir, project_path, PathStyle::Windows)
    } else {
        Vec::new()
    };
    // 列表里收了被搬进 worktree 桶的会话(见 `get_claude_sessions_in`),读正文同样要找得到
    dirs.extend(find_claude_worktree_dirs_in(projects_dir, project_path));
    let filename = format!("{}.jsonl", session_id);

    let path = dirs
        .iter()
        .map(|dir| dir.join(&filename))
        .find(|p| p.exists())
        .ok_or_else(|| "会话文件不存在".to_string())?;

    read_claude_messages_from_file(&path)
}

/// 读取 WSL 发行版内的 Claude 会话正文:逐 candidate home 定位项目目录下的 `<id>.jsonl`
fn read_wsl_claude_session_content(
    distro: &str,
    unix_cwd: &str,
    session_id: &str,
) -> Result<Vec<AiSessionMessage>, String> {
    let filename = format!("{}.jsonl", session_id);
    for home in wsl_candidate_homes(distro) {
        let projects_dir = home.join(".claude").join("projects");
        let dirs = find_claude_project_dirs_in(&projects_dir, unix_cwd, PathStyle::Unix)
            .into_iter()
            .chain(find_claude_worktree_dirs_in(&projects_dir, unix_cwd));
        for dir in dirs {
            let path = dir.join(&filename);
            if path.exists() {
                return read_claude_messages_from_file(&path);
            }
        }
    }
    Err("会话文件不存在".to_string())
}

/// 读取会话正文。`wsl_distro` 有值时从对应发行版的 UNC 位置读取(WSL 会话)。
/// 标注 async:WSL 冷启动 + 9P 读取可能秒级,不能阻塞主线程。
pub fn get_ai_session_content(
    session_type: String,
    session_id: String,
    project_path: String,
    wsl_distro: Option<String>,
) -> Result<Vec<AiSessionMessage>, String> {
    // id 会拼进各家会话文件路径(本机/WSL 的 `<id>.jsonl`),统一在分发口挡穿越
    if !session_id_path_safe(&session_id) {
        return Err("非法会话 id".to_string());
    }
    let kind = AgentKind::parse(&session_type);
    if let Some(distro) = wsl_distro.filter(|d| !d.is_empty()) {
        // WSL 根项目的 distro 以路径解析为准(与 get_wsl_ai_sessions 口径一致)
        let (distro, unix_cwd) = derive_wsl_target(&project_path, Some(distro))
            .ok_or_else(|| "无法推导 WSL 项目路径".to_string())?;
        return match kind {
            Some(AgentKind::Claude) => {
                read_wsl_claude_session_content(&distro, &unix_cwd, &session_id)
            }
            Some(AgentKind::Codex) => read_wsl_codex_session_content(&distro, &session_id),
            Some(AgentKind::Agy) => read_wsl_agy_session_content(&distro, &session_id),
            _ => Err(format!("不支持的会话类型: {}", session_type)),
        };
    }

    match kind {
        Some(AgentKind::Claude) => read_claude_session_content(&session_id, &project_path),
        Some(AgentKind::Codex) => read_codex_session_content(&session_id, &project_path),
        Some(AgentKind::Grok) => read_grok_session_content(&session_id, &project_path),
        Some(AgentKind::Pi) => {
            read_pi_family_session_content(PiFlavor::Pi, &session_id, &project_path)
        }
        Some(AgentKind::Omp) => {
            read_pi_family_session_content(PiFlavor::Omp, &session_id, &project_path)
        }
        // 会话 id 全局唯一(transcript 在 `brain/<id>/` 下),不按项目定位
        Some(AgentKind::Agy) => read_agy_session_content(&session_id),
        _ => Err(format!("不支持的会话类型: {}", session_type)),
    }
}

// ─── Tauri Commands ────────────────────────────────────────────

pub fn get_ai_sessions(project_path: String) -> Result<Vec<AiSession>, String> {
    let cache_key = if cfg!(windows) {
        windows_eq_key(&project_path)
    } else {
        mt_core::path_key::posix_trim_trailing(&project_path).to_owned()
    };

    {
        let cache = session_cache()
            .lock()
            .map_err(|_| "session cache lock poisoned".to_string())?;
        if let Some(cached) = cache.get(&cache_key) {
            if cached.loaded_at.elapsed() < SESSION_CACHE_TTL {
                return Ok(cached.sessions.clone());
            }
        }
        // 扫描期间不持锁:三家会话目录全量扫盘可能秒级,别把 WSL 侧
        // get_wsl_ai_sessions 与其它项目的查询一起卡住(与下方 WSL 侧同一口径)
    }

    let epoch = session_cache_epoch();
    // 各家来源按表遍历,用户停用了扫描的整个跳过(`sources` / `crate::scan_scope`)。
    // 范围变了会作废缓存并推进代号,所以缓存里的结果总是按当前范围扫出来的
    let mut sessions = sources::list_local(&project_path, ScanScope::current());

    // 按时间戳降序(最新在前)
    sessions.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));
    if sessions.len() > MAX_TOTAL_SESSIONS {
        sessions.truncate(MAX_TOTAL_SESSIONS);
    }

    // 重新取锁写回:两次锁窗口之间可能有并发扫描先写入,与 WSL 侧一致地后来者覆盖
    // (两份结果扫的是同一批文件,取更新的那份没有正确性差别)
    let mut cache = session_cache()
        .lock()
        .map_err(|_| "session cache lock poisoned".to_string())?;
    if session_cache_epoch() == epoch {
        cache.insert(
            cache_key,
            CachedSessions {
                loaded_at: Instant::now(),
                sessions: sessions.clone(),
            },
        );
    }

    Ok(sessions)
}

/// 获取项目在 WSL 发行版内的 claude/codex/agy 会话。
/// - WSL 根项目(UNC 路径):distro 从路径推导,忽略入参;
/// - WSL 关联项目(Windows 路径):按入参 distro + /mnt 映射;
/// - 无法推导来源 / 一切 IO 失败:静默返回空列表。
///
/// `force` 绕过缓存,供手动刷新使用。
/// 标注 async:9P 扫描 + 可能的 VM 冷启动是秒级操作,不能阻塞主线程。
pub fn get_wsl_ai_sessions(
    project_path: String,
    distro: Option<String>,
    force: Option<bool>,
) -> Result<Vec<AiSession>, String> {
    let (distro, unix_cwd) = match derive_wsl_target(&project_path, distro) {
        Some(t) => t,
        None => return Ok(vec![]),
    };

    let cache_key = format!(
        "wsl|{}|{}",
        distro.to_lowercase(),
        posix_ci_eq_key(&unix_cwd)
    );

    if !force.unwrap_or(false) {
        let cache = session_cache()
            .lock()
            .map_err(|_| "session cache lock poisoned".to_string())?;
        if let Some(cached) = cache.get(&cache_key) {
            if cached.loaded_at.elapsed() < WSL_SESSION_CACHE_TTL {
                return Ok(cached.sessions.clone());
            }
        }
        // 扫描期间不持锁:9P IO 可能秒级,别把 Windows 侧 get_ai_sessions 一起卡住
    }

    let epoch = session_cache_epoch();
    let scope = ScanScope::current();
    let mut sessions = Vec::new();
    // 范围内一家都不剩(全停了 / 剩下的几家没有 WSL 来源)就连候选 home 都不枚举 ——
    // 列 `\\wsl$\<distro>\home` 本身就可能把整台 VM 冷启动起来
    if sources::wsl_in_scope(scope) {
        for home in wsl_candidate_homes(&distro) {
            sessions.extend(sources::list_wsl(&home, &unix_cwd, &distro, scope));
        }
    }

    sessions.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));
    if sessions.len() > MAX_TOTAL_SESSIONS {
        sessions.truncate(MAX_TOTAL_SESSIONS);
    }

    let mut cache = session_cache()
        .lock()
        .map_err(|_| "session cache lock poisoned".to_string())?;
    if session_cache_epoch() == epoch {
        cache.insert(
            cache_key,
            CachedSessions {
                loaded_at: Instant::now(),
                sessions: sessions.clone(),
            },
        );
    }

    Ok(sessions)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- 可解析会话记录的白名单 ----

    /// Claude/Codex/pi/Grok/OMP/agy 有可解析的记录；其余 agent 必须落在白名单外，
    /// 否则镜像会退启发式绑到同项目别家的会话文件（串台）。
    #[test]
    fn supported_agents_have_session_logs() {
        for agent in [
            "claude",
            "claude-code",
            "codex",
            "Codex",
            "grok",
            "Grok",
            "omp",
            "OMP",
            "pi",
            "PI",
            "agy",
            "AGY",
            "antigravity",
        ] {
            assert!(agent_has_session_log(agent), "{agent} 应有会话记录");
        }
        for agent in ["opencode", "", "gemini", "pip"] {
            assert!(
                !agent_has_session_log(agent),
                "{agent} 不应被认为有会话记录"
            );
        }
    }

    // ---- agent 提问(AskUserQuestion)解析 ----

    /// 形状取自真实会话记录:assistant 行同时带 text 块与 AskUserQuestion tool_use。
    fn ask_user_question_line() -> String {
        r#"{"type":"assistant","timestamp":"2026-09-01T03:30:00.000Z","message":{"role":"assistant","content":[{"type":"text","text":"先确认一下方案。"},{"type":"tool_use","id":"toolu_test01","name":"AskUserQuestion","input":{"questions":[{"question":"要支持点选作答吗?","header":"作答方式","options":[{"label":"支持","description":"卡片带按钮"},{"label":"只展示","description":""}],"multiSelect":false}]}}]}}"#.to_string()
    }

    #[test]
    fn claude_question_from_line_parses_items_and_options() {
        let q = claude_question_from_line(&ask_user_question_line()).expect("应解析出提问");
        assert_eq!(q.tool_use_id, "toolu_test01");
        assert_eq!(q.timestamp, "2026-09-01T03:30:00.000Z");
        assert_eq!(q.items.len(), 1);
        let item = &q.items[0];
        assert_eq!(item.question, "要支持点选作答吗?");
        assert_eq!(item.header, "作答方式");
        assert!(!item.multi_select);
        assert_eq!(item.options.len(), 2);
        assert_eq!(item.options[0].label, "支持");
        assert_eq!(item.options[0].description, "卡片带按钮");
        assert_eq!(item.options[1].description, "");
    }

    /// user 行 / 无 tool_use 的 assistant 行 / 别的工具调用都不是提问。
    #[test]
    fn claude_question_from_line_rejects_non_question_lines() {
        for line in [
            r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"hi"}]}}"#,
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"回答"}]}}"#,
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]}}"#,
            "not json",
        ] {
            assert!(
                claude_question_from_line(line).is_none(),
                "{line} 不该产出提问"
            );
        }
        // 选项为空的题目整体作废:没有可选项就没有卡片可点
        let empty_options = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t2","name":"AskUserQuestion","input":{"questions":[{"question":"q","header":"h","options":[]}]}}]}}"#;
        assert!(claude_question_from_line(empty_options).is_none());
    }

    /// 作答行:tool_result 归属 id + 顶层 toolUseResult.answers 的结构化映射。
    #[test]
    fn claude_question_answer_from_line_extracts_ids_and_answers() {
        let line = r#"{"type":"user","timestamp":"2026-09-01T03:31:00.000Z","message":{"role":"user","content":[{"type":"tool_result","content":"answered","tool_use_id":"toolu_test01"}]},"toolUseResult":{"answers":{"要支持点选作答吗?":"支持"}}}"#;
        let a = claude_question_answer_from_line(line).expect("应解析出作答");
        assert_eq!(a.tool_use_ids, vec!["toolu_test01".to_string()]);
        assert_eq!(
            a.answers.get("要支持点选作答吗?"),
            Some(&vec!["支持".to_string()])
        );
        assert_eq!(a.timestamp, "2026-09-01T03:31:00.000Z");
    }

    /// 旧版记录缺 toolUseResult.answers:仍能确认"已作答",映射为空。
    #[test]
    fn claude_question_answer_without_answers_map_still_reports_ids() {
        let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"ok","tool_use_id":"toolu_x"}]}}"#;
        let a = claude_question_answer_from_line(line).expect("应解析出作答");
        assert_eq!(a.tool_use_ids, vec!["toolu_x".to_string()]);
        assert!(a.answers.is_empty());
        // 纯文本 user 行没有 tool_result → None
        let plain = r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"继续"}]}}"#;
        assert!(claude_question_answer_from_line(plain).is_none());
    }

    // ---- 按 id 跨桶定位 Claude 会话(会话中途进了 git worktree) ----

    #[test]
    fn claude_session_file_found_in_any_bucket_by_exact_id() {
        let projects = std::env::temp_dir().join(format!(
            "mini-term-any-bucket-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let project_bucket = projects.join("D--proj");
        let worktree_bucket = projects.join("D--proj--claude-worktrees-x");
        fs::create_dir_all(&project_bucket).unwrap();
        fs::create_dir_all(&worktree_bucket).unwrap();
        // 项目桶里只有别的会话;目标会话被搬进了 worktree 桶
        fs::write(project_bucket.join("other.jsonl"), b"{}\n").unwrap();
        fs::write(worktree_bucket.join("sid-42.jsonl"), b"{}\n").unwrap();
        // 同名目录不算(只认文件)
        fs::create_dir_all(project_bucket.join("sid-dir.jsonl")).unwrap();

        assert_eq!(
            find_claude_session_file_any_bucket_in(&projects, "sid-42"),
            Some(worktree_bucket.join("sid-42.jsonl"))
        );
        assert!(find_claude_session_file_any_bucket_in(&projects, "sid-missing").is_none());
        assert!(find_claude_session_file_any_bucket_in(&projects, "sid-dir").is_none());
        // 非法 id(路径穿越 / 空串)一律 None
        assert!(find_claude_session_file_any_bucket_in(&projects, "../D--proj/other").is_none());
        assert!(find_claude_session_file_any_bucket_in(&projects, "").is_none());
        // projects 目录不存在
        assert!(find_claude_session_file_any_bucket_in(&projects.join("nope"), "sid-42").is_none());

        fs::remove_dir_all(&projects).ok();
    }

    /// 一个临时 home:真实存在的项目目录与它的 worktree 目录(反查 cwd 有 `is_dir` 预检),
    /// 以及按它们的**真实路径**编码出来的 Claude 桶。
    struct WorktreeFixture {
        home: PathBuf,
        projects: PathBuf,
        project: String,
        worktree: String,
        project_bucket: PathBuf,
        worktree_bucket: PathBuf,
    }

    impl WorktreeFixture {
        fn new(tag: &str) -> Self {
            let home = std::env::temp_dir().join(format!(
                "mini-term-wt-{tag}-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let project_dir = home.join("proj");
            let worktree_dir = project_dir.join(".claude").join("worktrees").join("wt");
            fs::create_dir_all(&worktree_dir).unwrap();
            let project = project_dir.to_string_lossy().into_owned();
            let worktree = worktree_dir.to_string_lossy().into_owned();
            let projects = home.join(".claude").join("projects");
            let project_bucket = projects.join(encode_project_path(&project));
            let worktree_bucket = projects.join(encode_project_path(&worktree));
            fs::create_dir_all(&project_bucket).unwrap();
            fs::create_dir_all(&worktree_bucket).unwrap();
            Self {
                home,
                projects,
                project,
                worktree,
                project_bucket,
                worktree_bucket,
            }
        }

        /// 一条 Claude 会话:先在 `start_cwd` 说一句话;`moved_to` 有值时模拟中途
        /// EnterWorktree(relocated 行 + 之后的记录 cwd 换成 worktree 路径)。
        fn session(&self, bucket: &Path, id: &str, start_cwd: &str, moved_to: Option<&str>) {
            let q = |s: &str| serde_json::to_string(s).unwrap();
            let mut lines = vec![
                format!(r#"{{"type":"permission-mode","sessionId":{}}}"#, q(id)),
                format!(
                    r#"{{"type":"user","cwd":{},"sessionId":{},"timestamp":"2026-12-03T13:00:00Z","message":{{"role":"user","content":"hello {id}"}}}}"#,
                    q(start_cwd),
                    q(id)
                ),
            ];
            if let Some(wt) = moved_to {
                lines.push(format!(
                    r#"{{"type":"relocated","sessionId":{},"relocatedCwd":{}}}"#,
                    q(id),
                    q(wt)
                ));
                lines.push(format!(
                    r#"{{"type":"user","cwd":{},"sessionId":{},"message":{{"role":"user","content":"later"}}}}"#,
                    q(wt),
                    q(id)
                ));
            }
            fs::write(bucket.join(format!("{id}.jsonl")), lines.join("\n") + "\n").unwrap();
        }
    }

    impl Drop for WorktreeFixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.home).ok();
        }
    }

    #[test]
    fn worktree_桶按编码名前缀认_不误认兄弟项目() {
        let fx = WorktreeFixture::new("dirs");
        // 兄弟项目(编码名前缀相同但不是 worktree)与项目桶本身都不算
        let sibling = fx
            .projects
            .join(format!("{}-other", encode_project_path(&fx.project)));
        fs::create_dir_all(&sibling).unwrap();
        // 大小写不同的 worktree 桶也认(Windows 盘符 / 目录大小写)
        let upper = fx.projects.join(
            format!(
                "{}--claude-worktrees-Second",
                encode_project_path(&fx.project)
            )
            .to_uppercase(),
        );
        fs::create_dir_all(&upper).unwrap();

        let mut dirs = find_claude_worktree_dirs_in(&fx.projects, &fx.project);
        dirs.sort();
        let mut expected = vec![fx.worktree_bucket.clone(), upper];
        expected.sort();
        assert_eq!(dirs, expected);
        assert!(find_claude_worktree_dirs_in(&fx.projects.join("nope"), &fx.project).is_empty());
    }

    #[test]
    fn 会话列表收录中途搬进_worktree_桶的会话() {
        let fx = WorktreeFixture::new("list");
        fx.session(&fx.project_bucket, "stay", &fx.project, None);
        fx.session(
            &fx.worktree_bucket,
            "moved",
            &fx.project,
            Some(&fx.worktree),
        );
        // 直接起在 worktree 里的会话:与起于子目录的会话同口径,不进项目列表
        fx.session(&fx.worktree_bucket, "native", &fx.worktree, None);

        let mut ids: Vec<String> =
            get_claude_sessions_in(&fx.home, &fx.project, PathStyle::Windows, 50, None)
                .into_iter()
                .map(|s| s.id)
                .collect();
        ids.sort();
        assert_eq!(ids, vec!["moved".to_string(), "stay".to_string()]);

        // 项目桶整个不存在(所有会话都被搬走了)时照样列得出来
        fs::remove_dir_all(&fx.project_bucket).unwrap();
        let ids: Vec<String> =
            get_claude_sessions_in(&fx.home, &fx.project, PathStyle::Windows, 50, None)
                .into_iter()
                .map(|s| s.id)
                .collect();
        assert_eq!(ids, vec!["moved".to_string()]);
    }

    /// 会话面板把 worktree 子项目的会话并进主项目时,按 worktree 路径查:直接起在 worktree
    /// 里的与中途搬进来的都在,正文按**同一个查询路径**读得到。
    ///
    /// 不在 `.claude/worktrees` 下的 git worktree(如 `<项目>/.worktrees/<名>`、兄弟目录)
    /// 的桶名不是项目桶的变体、也不是 Claude worktree 桶,按主项目根既列不出也读不到 ——
    /// 所以合并后的每一行都要带上自己的查询路径。
    #[test]
    fn worktree_路径列得出也读得到自己桶里的会话() {
        let fx = WorktreeFixture::new("wt-path");
        fx.session(&fx.project_bucket, "stay", &fx.project, None);
        fx.session(
            &fx.worktree_bucket,
            "moved",
            &fx.project,
            Some(&fx.worktree),
        );
        fx.session(&fx.worktree_bucket, "native", &fx.worktree, None);

        let mut ids: Vec<String> =
            get_claude_sessions_in(&fx.home, &fx.worktree, PathStyle::Windows, 50, None)
                .into_iter()
                .map(|s| s.id)
                .collect();
        ids.sort();
        assert_eq!(ids, vec!["moved".to_string(), "native".to_string()]);
        for id in ["moved", "native"] {
            let messages = read_claude_session_content_in(&fx.projects, id, &fx.worktree)
                .unwrap_or_else(|e| panic!("{id}: {e}"));
            assert!(
                messages.iter().any(|m| m.content == format!("hello {id}")),
                "{id}: {messages:?}"
            );
        }
        assert!(read_claude_session_content_in(&fx.projects, "stay", &fx.worktree).is_err());

        // mini-term 常见的 `<项目>/.worktrees/<名>`:只有按它自己的路径才找得到
        let other = Path::new(&fx.project).join(".worktrees").join("feat");
        fs::create_dir_all(&other).unwrap();
        let other = other.to_string_lossy().into_owned();
        let other_bucket = fx.projects.join(encode_project_path(&other));
        fs::create_dir_all(&other_bucket).unwrap();
        fx.session(&other_bucket, "feat", &other, None);

        let listed = |path: &str| -> Vec<String> {
            get_claude_sessions_in(&fx.home, path, PathStyle::Windows, 50, None)
                .into_iter()
                .map(|s| s.id)
                .collect()
        };
        assert!(!listed(&fx.project).contains(&"feat".to_string()));
        assert_eq!(listed(&other), vec!["feat".to_string()]);
        assert!(read_claude_session_content_in(&fx.projects, "feat", &other).is_ok());
        assert!(read_claude_session_content_in(&fx.projects, "feat", &fx.project).is_err());

        // projects 目录不存在 = 找不到,不 panic
        assert!(
            read_claude_session_content_in(&fx.projects.join("nope"), "stay", &fx.project).is_err()
        );
    }

    #[test]
    fn 续接反查返回会话文件所在桶对应的目录() {
        let fx = WorktreeFixture::new("lookup");
        fx.session(&fx.project_bucket, "stay", &fx.project, None);
        fx.session(
            &fx.worktree_bucket,
            "moved",
            &fx.project,
            Some(&fx.worktree),
        );

        assert_eq!(
            lookup_claude_session_cwd_in(&fx.projects, "stay").as_deref(),
            Some(fx.project.as_str())
        );
        // 搬进 worktree 桶的会话:首个 cwd 是项目根,但 `--resume` 得在 worktree 目录里跑
        assert_eq!(
            lookup_claude_session_cwd_in(&fx.projects, "moved").as_deref(),
            Some(fx.worktree.as_str())
        );
        assert!(lookup_claude_session_cwd_in(&fx.projects, "absent").is_none());
    }

    #[test]
    fn 桶名对不上任何_cwd_时回落首个_cwd() {
        let lines = [
            r#"{"type":"summary"}"#,
            r#"{"cwd":"D:\\a","type":"user"}"#,
            r#"{"cwd":"D:\\b","type":"user"}"#,
        ]
        .map(String::from);
        assert_eq!(
            session_cwd_for_bucket(lines.clone(), "D--b").as_deref(),
            Some("D:\\b")
        );
        // 大小写 / 尾部 `-` 变体同样算对上
        assert_eq!(
            session_cwd_for_bucket(lines.clone(), "d--B--").as_deref(),
            Some("D:\\b")
        );
        assert_eq!(
            session_cwd_for_bucket(lines.clone(), "D--zzz").as_deref(),
            Some("D:\\a")
        );
        assert_eq!(session_cwd_for_bucket([String::new()], "D--a"), None);
    }

    // ---- 会话文件排序 ----

    /// decorate-sort 后的结果必须与 mtime 降序一致(每个 path 只 stat 一次)。
    #[test]
    fn sort_newest_session_paths_orders_by_mtime_desc() {
        let dir = std::env::temp_dir().join(format!(
            "mini-term-sort-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();

        // 文件名故意与时间序相反(z 最老、a 最新),证明排的是 mtime 不是路径
        let names = ["z.jsonl", "m.jsonl", "a.jsonl"];
        let mut created = Vec::new();
        for name in names {
            let p = dir.join(name);
            fs::write(&p, b"{}\n").unwrap();
            // 文件系统 mtime 分辨率有限,逐个拉开间隔
            std::thread::sleep(Duration::from_millis(20));
            created.push(p);
        }

        let mut paths = created.clone();
        sort_newest_session_paths(&mut paths, 10);
        let expect: Vec<PathBuf> = created.iter().rev().cloned().collect();
        assert_eq!(paths, expect, "应按 mtime 降序(最新在前)");

        // limit 生效:只留最新的两个
        let mut paths = created.clone();
        sort_newest_session_paths(&mut paths, 2);
        assert_eq!(paths, expect[..2].to_vec());

        // 取不到 mtime 的排在有 mtime 的后面,且不丢元素
        let ghost = dir.join("nonexistent.jsonl");
        let mut paths = vec![ghost.clone(), created[0].clone()];
        sort_newest_session_paths(&mut paths, 10);
        assert_eq!(paths, vec![created[0].clone(), ghost]);

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn sort_newest_session_paths_handles_empty_and_zero_limit() {
        let mut empty: Vec<PathBuf> = Vec::new();
        sort_newest_session_paths(&mut empty, 5);
        assert!(empty.is_empty());

        let mut one = vec![PathBuf::from("/nonexistent/x.jsonl")];
        sort_newest_session_paths(&mut one, 0);
        assert!(one.is_empty(), "limit=0 应清空");
    }

    // ---- session id 白名单 ----

    #[test]
    fn session_id_path_safe_rejects_traversal_and_metachars() {
        assert!(session_id_path_safe("0198c2f4-7e4a-7b3c-9d2e-1f0a2b3c4d5e"));
        assert!(session_id_path_safe("abc_123"));
        assert!(!session_id_path_safe(""));
        assert!(!session_id_path_safe("../../etc/passwd"));
        assert!(!session_id_path_safe("a/b"));
        assert!(!session_id_path_safe("a b"));
    }

    #[test]
    fn get_ai_session_content_rejects_bad_id_before_fs() {
        // 分发口即拒绝,不落到任何文件系统访问
        let r = get_ai_session_content(
            "claude".into(),
            "../../etc/passwd".into(),
            "/tmp".into(),
            None,
        );
        assert!(r.is_err());
    }

    /// agy 找不到的 id(本机与不存在的 WSL 发行版)返回明确错误而不 panic;
    /// 不支持 WSL 来源的 agent(如 grok)仍报不支持。
    #[test]
    fn agy_content_missing_and_unsupported_wsl_sources_are_errors() {
        let wsl_missing = get_ai_session_content(
            "agy".into(),
            "7e54f704-1278-4123-8ad4-11e8f6922c82".into(),
            r"\\wsl$\mt-test-no-such-distro\home\u\p".into(),
            Some("mt-test-no-such-distro".into()),
        );
        assert!(wsl_missing.unwrap_err().contains("未找到 agy 会话文件"));
        let grok_wsl = get_ai_session_content(
            "grok".into(),
            "7e54f704-1278-4123-8ad4-11e8f6922c82".into(),
            r"\\wsl$\Ubuntu\home\u\p".into(),
            Some("Ubuntu".into()),
        );
        assert!(grok_wsl.unwrap_err().contains("不支持"));
        let missing = get_ai_session_content(
            "agy".into(),
            "mt-test-no-such-agy-conversation".into(),
            r"D:\nowhere".into(),
            None,
        );
        assert!(missing.is_err());
    }

    #[test]
    fn extract_session_cwd_skips_lines_without_cwd() {
        // 会话 jsonl 前部可能是无 cwd 的 summary/meta 行,取首个带 cwd 的记录
        let jsonl = "{\"type\":\"summary\",\"summary\":\"t\"}\n{\"cwd\":\"/Users/dida/proj/sub\",\"type\":\"user\"}\n{\"cwd\":\"/other\",\"type\":\"user\"}";
        assert_eq!(
            extract_session_cwd(jsonl).as_deref(),
            Some("/Users/dida/proj/sub")
        );
    }

    #[test]
    fn extract_session_cwd_none_when_absent_or_malformed() {
        assert_eq!(
            extract_session_cwd("{\"type\":\"summary\"}\nnot json"),
            None
        );
        assert_eq!(extract_session_cwd(""), None);
        // 空串 cwd 不算有效
        assert_eq!(extract_session_cwd("{\"cwd\":\"\"}"), None);
    }

    #[test]
    fn sort_newest_session_paths_keeps_recent_files_first() {
        let mut paths = vec![
            PathBuf::from(
                r"C:\Users\test\.codex\sessions\2025\10\28\rollout-2025-10-28T10-47-08-old.jsonl",
            ),
            PathBuf::from(
                r"C:\Users\test\.codex\sessions\2026\04\24\rollout-2026-04-24T19-00-00-newest.jsonl",
            ),
            PathBuf::from(
                r"C:\Users\test\.codex\sessions\2026\01\02\rollout-2026-01-02T09-00-00-middle.jsonl",
            ),
        ];

        sort_newest_session_paths(&mut paths, 2);

        assert_eq!(paths.len(), 2);
        assert!(paths[0].to_string_lossy().contains("newest"));
        assert!(paths[1].to_string_lossy().contains("middle"));
    }

    #[test]
    fn windows_path_to_wsl_mnt_maps_drive_and_separators() {
        assert_eq!(
            windows_path_to_wsl_mnt(r"D:\Git\foo").as_deref(),
            Some("/mnt/d/Git/foo")
        );
        // 盘符转小写,其余路径段保留原大小写
        assert_eq!(
            windows_path_to_wsl_mnt(r"C:\Users\Dev\My Proj").as_deref(),
            Some("/mnt/c/Users/Dev/My Proj")
        );
        // 尾部斜杠去掉
        assert_eq!(
            windows_path_to_wsl_mnt(r"D:\Git\foo\").as_deref(),
            Some("/mnt/d/Git/foo")
        );
        // 正斜杠形式也能处理
        assert_eq!(
            windows_path_to_wsl_mnt("d:/git/foo").as_deref(),
            Some("/mnt/d/git/foo")
        );
        // 盘符根
        assert_eq!(windows_path_to_wsl_mnt(r"C:\").as_deref(), Some("/mnt/c"));
        // verbatim 盘符前缀
        assert_eq!(
            windows_path_to_wsl_mnt(r"\\?\D:\Git\foo").as_deref(),
            Some("/mnt/d/Git/foo")
        );
    }

    #[test]
    fn windows_path_to_wsl_mnt_rejects_non_drive_paths() {
        assert!(windows_path_to_wsl_mnt(r"\\server\share").is_none());
        assert!(windows_path_to_wsl_mnt(r"\\wsl$\Ubuntu\home").is_none());
        assert!(windows_path_to_wsl_mnt(r"\\?\UNC\wsl$\Ubuntu\home").is_none());
        assert!(windows_path_to_wsl_mnt("/home/user/proj").is_none());
        assert!(windows_path_to_wsl_mnt("relative\\path").is_none());
        assert!(windows_path_to_wsl_mnt("").is_none());
    }

    #[test]
    fn derive_wsl_target_prefers_unc_and_ignores_distro_param() {
        // WSL 根项目:distro 从路径推导,入参被忽略
        let (distro, cwd) =
            derive_wsl_target(r"\\wsl$\Ubuntu-22.04\home\u\proj", Some("Debian".into())).unwrap();
        assert_eq!(distro, "Ubuntu-22.04");
        assert_eq!(cwd, "/home/u/proj");

        // wsl.localhost 形式同样支持
        let (distro, cwd) = derive_wsl_target(r"\\wsl.localhost\Ubuntu\home\u", None).unwrap();
        assert_eq!(distro, "Ubuntu");
        assert_eq!(cwd, "/home/u");
    }

    #[test]
    fn derive_wsl_target_maps_windows_path_with_distro() {
        let (distro, cwd) = derive_wsl_target(r"D:\Git\foo", Some("Ubuntu".into())).unwrap();
        assert_eq!(distro, "Ubuntu");
        assert_eq!(cwd, "/mnt/d/Git/foo");
    }

    #[test]
    fn derive_wsl_target_none_without_distro_or_unmappable_path() {
        // Windows 路径但没给 distro
        assert!(derive_wsl_target(r"D:\Git\foo", None).is_none());
        // 空 distro 等同未给
        assert!(derive_wsl_target(r"D:\Git\foo", Some("".into())).is_none());
        // 非 WSL 的 UNC 路径映射不了 /mnt
        assert!(derive_wsl_target(r"\\server\share\proj", Some("Ubuntu".into())).is_none());
    }

    #[test]
    fn encode_project_path_works_for_unix_cwd() {
        assert_eq!(encode_project_path("/mnt/d/git/foo"), "-mnt-d-git-foo");
        assert_eq!(encode_project_path("/home/u/proj"), "-home-u-proj");
        // 尾部斜杠先去掉再编码
        assert_eq!(encode_project_path("/home/u/proj/"), "-home-u-proj");
    }

    #[test]
    fn is_encoded_variant_matches_case_and_trailing_dashes() {
        // 大小写变体(drvfs 大小写不敏感)
        assert!(is_encoded_variant("-mnt-d-Git-foo", "-mnt-d-git-foo"));
        // 尾部斜杠变体(多出的尾部 `-`)
        assert!(is_encoded_variant("-home-u-proj-", "-home-u-proj"));
        // 前缀相同的不同项目也会命中变体判定 → 由 dir_matches_project 的 cwd 校验兜底排除
        assert!(is_encoded_variant("D--Git-bhyt----", "D--Git-bhyt"));
        // 非变体:后缀含非 `-` 字符
        assert!(!is_encoded_variant("-home-u-proj2", "-home-u-proj"));
        assert!(!is_encoded_variant("-home-u-pro", "-home-u-proj"));
    }

    #[test]
    fn ai_session_serializes_ssh_connection_id_only_when_present() {
        let mut s = AiSession {
            id: "s1".into(),
            session_type: "claude".into(),
            title: "t".into(),
            timestamp: "2026-07-05T00:00:00Z".into(),
            model: None,
            wsl_distro: None,
            ssh_connection_id: None,
            project_path: None,
        };
        let json = serde_json::to_string(&s).unwrap();
        assert!(!json.contains("sshConnectionId"), "None 不应序列化: {json}");
        assert!(!json.contains("wslDistro"));
        // 查询路径是新加的字段:缺省不出现在序列化结果里,旧的消费方看到的形状一字不变
        assert!(!json.contains("projectPath"), "{json}");

        s.ssh_connection_id = Some("conn-1".into());
        let json = serde_json::to_string(&s).unwrap();
        assert!(
            json.contains("\"sshConnectionId\":\"conn-1\""),
            "camelCase 对齐: {json}"
        );
        s.project_path = Some("D:\\Git\\wt".into());
        let json = serde_json::to_string(&s).unwrap();
        assert!(
            json.contains("\"projectPath\":\"D:\\\\Git\\\\wt\""),
            "{json}"
        );
    }

    #[test]
    fn claude_session_info_from_lines_finds_first_user_message() {
        let lines = [
            r#"{"type":"summary","summary":"x"}"#,
            r#"{"type":"user","message":{"content":"<local-command-caveat>skip me"},"timestamp":"2026-01-01T00:00:00Z"}"#,
            r#"{"type":"user","message":{"content":"fix the bug"},"timestamp":"2026-01-02T00:00:00Z"}"#,
        ];
        let (title, ts) = claude_session_info_from_lines(lines);
        assert_eq!(title, "fix the bug");
        assert_eq!(ts, "2026-01-02T00:00:00Z");
    }

    #[test]
    fn claude_session_info_from_lines_empty_returns_untitled() {
        let (title, ts) = claude_session_info_from_lines([]);
        assert_eq!(title, "Untitled");
        assert!(ts.is_empty());
    }

    #[test]
    fn claude_message_from_line_parses_roles_and_skips_noise() {
        let user = r#"{"type":"user","message":{"content":"hello"},"timestamp":"t1"}"#;
        let m = claude_message_from_line(user).unwrap();
        assert_eq!(m.role, "user");
        assert_eq!(m.content, "hello");
        assert_eq!(m.timestamp, "t1");

        let assistant = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"hi"}]},"timestamp":"t2"}"#;
        let m = claude_message_from_line(assistant).unwrap();
        assert_eq!(m.role, "assistant");
        assert_eq!(m.content, "hi");

        // 非消息行 / 空内容 / 非 JSON → None
        assert!(claude_message_from_line(r#"{"type":"system"}"#).is_none());
        assert!(claude_message_from_line(r#"{"type":"user","message":{"content":""}}"#).is_none());
        assert!(claude_message_from_line("not json").is_none());
    }

    // ---- Claude 系统注入过滤(形状取自真机记录,正文为合成)----

    /// user 行:字符串 content,外加顶层字段。
    fn claude_user_str(extra: &str, text: &str) -> String {
        format!(
            r#"{{"type":"user",{extra}"message":{{"role":"user","content":{}}},"timestamp":"t"}}"#,
            serde_json::to_string(text).unwrap()
        )
    }

    /// user 行:数组 content,每段一个 text 块。
    fn claude_user_blocks(blocks: &[&str]) -> String {
        let content: Vec<serde_json::Value> = blocks
            .iter()
            .map(|t| serde_json::json!({"type": "text", "text": t}))
            .collect();
        serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": content},
            "timestamp": "t",
        })
        .to_string()
    }

    fn claude_user_content(line: &str) -> Option<String> {
        claude_message_from_line(line).map(|m| m.content)
    }

    /// isMeta 行(skill 正文 / caveat / 斜杠命令展开的提示词)不是用户键入。
    #[test]
    fn claude_message_skips_is_meta_lines() {
        let skill = r##"{"type":"user","isMeta":true,"message":{"role":"user","content":[{"type":"text","text":"Base directory for this skill: C:\\skills\\demo\n\n# Demo"}]},"timestamp":"t"}"##;
        assert_eq!(claude_user_content(skill), None);
        let caveat = claude_user_str(
            r#""isMeta":true,"#,
            "<local-command-caveat>Caveat: generated by local commands</local-command-caveat>",
        );
        assert_eq!(claude_user_content(&caveat), None);
        // isMeta=false 照常
        let plain = claude_user_str(r#""isMeta":false,"#, "真实输入");
        assert_eq!(claude_user_content(&plain).as_deref(), Some("真实输入"));
    }

    /// 旧版写在主文件里的子代理对话:两种角色都跳过。
    #[test]
    fn claude_message_skips_sidechain_lines() {
        let user = claude_user_str(r#""isSidechain":true,"#, "subagent prompt");
        assert_eq!(claude_user_content(&user), None);
        let assistant = r#"{"type":"assistant","isSidechain":true,"message":{"content":[{"type":"text","text":"subagent reply"}]},"timestamp":"t"}"#;
        assert!(claude_message_from_line(assistant).is_none());
        let main = r#"{"type":"assistant","isSidechain":false,"message":{"content":[{"type":"text","text":"reply"}]},"timestamp":"t"}"#;
        assert_eq!(claude_user_content(main).as_deref(), Some("reply"));
    }

    /// /compact 的续接摘要只在 transcript 视图显示,两个标记任一即跳过。
    #[test]
    fn claude_message_skips_compact_summary_lines() {
        let both = claude_user_str(
            r#""isCompactSummary":true,"isVisibleInTranscriptOnly":true,"#,
            "This session is being continued from a previous conversation…",
        );
        assert_eq!(claude_user_content(&both), None);
        let summary_only = claude_user_str(r#""isCompactSummary":true,"#, "summary");
        assert_eq!(claude_user_content(&summary_only), None);
        let transcript_only = claude_user_str(r#""isVisibleInTranscriptOnly":true,"#, "x");
        assert_eq!(claude_user_content(&transcript_only), None);
    }

    /// 斜杠命令还原成键入形态;三个标签的先后顺序随版本变,两种都认。
    #[test]
    fn claude_message_rewrites_slash_commands() {
        let no_args = claude_user_str(
            "",
            "<command-name>/model</command-name>\n            <command-message>model</command-message>\n            <command-args></command-args>",
        );
        assert_eq!(claude_user_content(&no_args).as_deref(), Some("/model"));
        let with_args = claude_user_str(
            "",
            "<command-message>review</command-message>\n<command-name>/review</command-name>\n<command-args>  fix the bug </command-args>",
        );
        assert_eq!(
            claude_user_content(&with_args).as_deref(),
            Some("/review fix the bug")
        );
        // 缺 command-args、名字缺斜杠也收敛成 `/x`
        let bare = claude_user_str("", "<command-name>compact</command-name>");
        assert_eq!(claude_user_content(&bare).as_deref(), Some("/compact"));
    }

    /// 本地命令输出 / 提示、后台任务通知、`!` 命令输出:整条丢弃。
    #[test]
    fn claude_message_drops_local_command_and_notification_output() {
        for text in [
            "<local-command-stdout>Set model to opus</local-command-stdout>",
            "<local-command-stderr>error: unknown</local-command-stderr>",
            "<local-command-caveat>Caveat: …</local-command-caveat>",
            "<task-notification>\n<task-id>b1</task-id>\n<status>completed</status>\n</task-notification>\n<system-reminder>r</system-reminder>",
            "<bash-stdout>file.txt</bash-stdout><bash-stderr></bash-stderr>",
        ] {
            assert_eq!(
                claude_user_content(&claude_user_str("", text)),
                None,
                "{text}"
            );
        }
    }

    /// system 行(形状取自 2.1.292 真机记录,正文为合成):`subtype` + 字符串
    /// `content`,外加 `level` / `isMeta` 与可选的 `commandRun`。
    fn claude_system_line(
        subtype: &str,
        content: &str,
        command_run: Option<(&str, &str)>,
    ) -> String {
        let mut obj = serde_json::json!({
            "parentUuid": "p1",
            "isSidechain": false,
            "type": "system",
            "subtype": subtype,
            "content": content,
            "level": "info",
            "timestamp": "2026-10-10T08:00:00.000Z",
            "uuid": "u1",
            "isMeta": false,
            "version": "2.1.292",
        });
        if let Some((command, args)) = command_run {
            obj["commandRun"] = serde_json::json!({"command": command, "args": args});
        }
        obj.to_string()
    }

    /// 立即执行的本地命令(`/usage` 等)的命令行记成 system local_command:
    /// 按 user 消息还原成键入形态,内容与移动端登记的原文逐字相等(改标对得上)。
    #[test]
    fn claude_message_parses_system_local_command_line() {
        let line = claude_system_line(
            "local_command",
            "<command-name>/usage</command-name>\n            <command-message>usage</command-message>\n            <command-args></command-args>",
            None,
        );
        let m = claude_message_from_line(&line).expect("命令行应解析成消息");
        assert_eq!(m.role, "user");
        assert_eq!(m.content, "/usage");
        assert_eq!(m.timestamp, "2026-10-10T08:00:00.000Z");
    }

    /// 带参数的本地命令:参数去首尾空白后拼在命令名后。
    #[test]
    fn claude_message_parses_system_local_command_with_args() {
        let line = claude_system_line(
            "local_command",
            "<command-name>/context</command-name>\n            <command-message>context</command-message>\n            <command-args>  all files </command-args>",
            None,
        );
        assert_eq!(
            claude_user_content(&line).as_deref(),
            Some("/context all files")
        );
    }

    /// 本地命令的输出行(stdout / stderr,带 commandRun)不是用户键入:整条丢弃。
    #[test]
    fn claude_message_drops_system_local_command_output() {
        for content in [
            "<local-command-stdout>Total cost: $0.00</local-command-stdout>",
            "<local-command-stderr>Unknown option</local-command-stderr>",
        ] {
            let line = claude_system_line("local_command", content, Some(("usage", "")));
            assert!(claude_message_from_line(&line).is_none(), "{content}");
        }
    }

    /// 其余 system 行照旧不出:别的 subtype,以及 local_command 下不以命令标签
    /// 开头的提示文本;带非对话标记的命令行也不出。
    #[test]
    fn claude_message_skips_other_system_lines() {
        for (subtype, content) in [
            ("turn_duration", ""),
            ("stop_hook_summary", ""),
            ("informational", "<command-name>/x</command-name>"),
            ("compact_boundary", "Conversation compacted"),
            ("local_command", "Session resumed"),
        ] {
            let line = claude_system_line(subtype, content, None);
            assert!(claude_message_from_line(&line).is_none(), "{subtype}");
        }
        let meta = r#"{"type":"system","subtype":"local_command","isMeta":true,"content":"<command-name>/usage</command-name>","timestamp":"t"}"#;
        assert!(claude_message_from_line(meta).is_none());
    }

    /// `!` 命令的输入是用户键入的:还原成 `!cmd`。
    #[test]
    fn claude_message_rewrites_bash_input() {
        let line = claude_user_str("", "<bash-input>git status</bash-input>");
        assert_eq!(claude_user_content(&line).as_deref(), Some("!git status"));
    }

    /// system-reminder:字符串里的块剥掉;数组里整块是提醒的 text 块丢弃;
    /// 剥完为空 → None。
    #[test]
    fn claude_message_strips_system_reminders() {
        let inline = claude_user_str(
            "",
            "修一下登录\n<system-reminder>\nThe user opened file x.\n</system-reminder>",
        );
        assert_eq!(claude_user_content(&inline).as_deref(), Some("修一下登录"));
        let blocks = claude_user_blocks(&[
            "<system-reminder>context</system-reminder>",
            "真实输入",
            "<system-reminder>more</system-reminder>",
        ]);
        assert_eq!(claude_user_content(&blocks).as_deref(), Some("真实输入"));
        let only = claude_user_blocks(&["<system-reminder>a</system-reminder>"]);
        assert_eq!(claude_user_content(&only), None);
        let only_str = claude_user_str("", " <system-reminder>a</system-reminder>\n");
        assert_eq!(claude_user_content(&only_str), None);
        // 缺闭合标签:原样保留,不吞正文
        let unclosed = claude_user_str("", "看看 <system-reminder> 这个词");
        assert_eq!(
            claude_user_content(&unclosed).as_deref(),
            Some("看看 <system-reminder> 这个词")
        );
    }

    /// 打断标记保持原文(移动端渲染成灰色提示);普通多块消息照旧以空行拼接。
    #[test]
    fn claude_message_keeps_interrupt_marker_and_plain_blocks() {
        let interrupted = claude_user_blocks(&["[Request interrupted by user for tool use]"]);
        assert_eq!(
            claude_user_content(&interrupted).as_deref(),
            Some("[Request interrupted by user for tool use]")
        );
        let multi = claude_user_blocks(&["[Image #1]", "看看这张图"]);
        assert_eq!(
            claude_user_content(&multi).as_deref(),
            Some("[Image #1]\n\n看看这张图")
        );
        // 只有 tool_result 的 user 行没有正文
        let tool_only = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"ok","tool_use_id":"t1"}]},"timestamp":"t"}"#;
        assert!(claude_message_from_line(tool_only).is_none());
    }

    /// 两种语义各认各的等价:Windows 不分 `\` `/`,Unix 只认 `/`(`\` 是文件名字符)。
    #[test]
    fn path_style_normalize_uses_matching_semantics() {
        assert_eq!(
            PathStyle::Windows.normalize("D:/Git/Foo/"),
            PathStyle::Windows.normalize(r"d:\git\foo")
        );
        assert_eq!(
            PathStyle::Unix.normalize("/mnt/d/Git/Foo/"),
            "/mnt/d/git/foo"
        );
        assert_ne!(
            PathStyle::Unix.normalize(r"/mnt/d/a\b"),
            PathStyle::Unix.normalize("/mnt/d/a/b")
        );
    }
}
