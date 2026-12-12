//! 接**本机真实 CLI**（claude / codex / agy）的 GUI 会话端到端测试：会联网、会花 token，默认全部
//! `#[ignore]`，手动跑：
//!
//! ```text
//! cargo test -p mt-service --test agent_session_real_e2e -- --ignored --test-threads=1 --nocapture
//! ```
//!
//! 前提：三家 CLI 已装好并登录、在 PATH 上（与 GUI 里找二进制同一口径 `DriverBinaryConfig::default()`）；
//! pi 那条用隔离 agent 目录 + faux 假模型，只要求装了 pi、不联网不花 token。
//! 覆盖 mock 冒烟测不到的「真协议认不认」：
//! 1. 「回到此处」续接上下文：Claude `--fork-session --resume-session-at`、Codex `thread/fork.lastTurnId`
//!    分叉后 agent 记得保留的回合、不记得被截掉的回合；agy 开新上下文并报 `context_reset`；
//! 2. Codex 会话中途切 Plan → `turn/start.sandboxPolicy = readOnly` 真能拦住写盘，切回去又能写；
//! 3. 回滚范围：只回滚该回合 agent 改过的文件，回合结束后用户自己改的文件不动；
//! 4. 关闭运行中的 Codex 页签先打断回合，后台不会继续把命令跑完；
//! 5. 上下文压缩：Claude 回合中途自动压缩能收尾；Codex / agy 的 `/compact` 真压缩、留分隔行。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mt_app_core::agent_session::{
    AgentDriverKind, AgentRunStatus, AgentSessionId, AgentThreadState, ApprovalDecision,
    ComposerSubmission, InteractionReply, NoticeKind, PendingInteraction, PendingRewind,
    PermissionMode, TimelineItem, ToolStatus, TurnDiffRef, TurnStatus,
};
use mt_service::agent_session::{
    AgentSessionManager, CreateSessionRequest, DriverBinaryConfig, ResumeSessionRequest,
};

/// 一次真实回合最多等多久（含冷启动握手与模型思考）。
const TURN_TIMEOUT: Duration = Duration::from_secs(240);

/// 「回到此处」续接测试用的两个暗号：保留回合里给第一个，被截掉的回合里给第二个。
const KEPT_CODEWORD: &str = "PELICAN-7";
const DROPPED_CODEWORD: &str = "WALRUS-3";

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

fn make_temp_dir(prefix: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "mt-real-{prefix}-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("需要 git 在 PATH 上");
    assert!(
        out.status.success(),
        "git {args:?} 失败: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// 建一个带首个提交的 git 仓库（checkpoint 需要仓库），`files` 是首个提交里的文件。
fn make_repo(prefix: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = make_temp_dir(prefix);
    git(&dir, &["init", "-q"]);
    git(&dir, &["config", "user.email", "e2e@example.invalid"]);
    git(&dir, &["config", "user.name", "e2e"]);
    git(&dir, &["config", "core.autocrlf", "false"]);
    fs::write(dir.join("README.md"), "e2e\n").unwrap();
    for (name, body) in files {
        fs::write(dir.join(name), body).unwrap();
    }
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "-q", "-m", "init"]);
    dir
}

fn open_manager() -> Arc<AgentSessionManager> {
    open_manager_with(DriverBinaryConfig::default())
}

fn open_manager_with(bins: DriverBinaryConfig) -> Arc<AgentSessionManager> {
    AgentSessionManager::open_in_memory(bins, tokio::runtime::Handle::current()).unwrap()
}

/// 关掉用户 hook 的 claude，测的是本仓逻辑，不让本机装的 hook 左右结果：
/// - 会话记忆类 SessionStart hook 会把本目录此前录下的提示词注入新会话，「回到此处」截掉的那句也在里面；
/// - 测试进程环境里 Claude Code 可能找不到 Git Bash，带空格路径的字符串型 PreToolUse hook 就会执行失败、
///   拦下所有工具调用。
///
/// 登录态与模型配置照常读（`--bare` 会连 OAuth 一起跳过，不能用）。包装脚本放在仓库外的 `scratch`，
/// 不污染被测工作区。
fn claude_without_user_hooks(scratch: &Path) -> DriverBinaryConfig {
    claude_without_user_hooks_env(scratch, &[])
}

/// 同 [`claude_without_user_hooks`]，另给 claude 进程设几个环境变量（GUI 拉子进程用的是终端基础
/// 环境，测试进程自己的环境变量传不过去，只能写进包装脚本）。
fn claude_without_user_hooks_env(scratch: &Path, env: &[(&str, &str)]) -> DriverBinaryConfig {
    let settings = scratch.join("no-hooks.settings.json");
    fs::write(&settings, r#"{ "disableAllHooks": true }"#).unwrap();
    #[cfg(windows)]
    let bin = {
        let p = scratch.join("claude-no-hooks.cmd");
        let sets: String = env
            .iter()
            .map(|(k, v)| format!("set \"{k}={v}\"\r\n"))
            .collect();
        fs::write(
            &p,
            format!(
                "@echo off\r\n{sets}claude --settings \"{}\" %*\r\n",
                settings.display()
            ),
        )
        .unwrap();
        p
    };
    #[cfg(not(windows))]
    let bin = {
        use std::os::unix::fs::PermissionsExt;
        let p = scratch.join("claude-no-hooks");
        let exports: String = env
            .iter()
            .map(|(k, v)| format!("export {k}='{v}'\n"))
            .collect();
        fs::write(
            &p,
            format!(
                "#!/usr/bin/env sh\n{exports}exec claude --settings \"{}\" \"$@\"\n",
                settings.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        p
    };
    DriverBinaryConfig {
        claude_path: Some(bin),
        ..DriverBinaryConfig::default()
    }
}

/// 关掉用户 hook 的 codex（`-c features.hooks=false`），理由同 [`claude_without_user_hooks`]：
/// 本机的会话记忆类 hook 会把源会话录下的提示词注入 fork 出来的线程，「回到此处」截掉的那句
/// 也在里面——fork 本身截断得没错（rollout 的 `history_base` 停在保留回合之后），agent 却
/// 照样「记得」（codex 0.145 / 0.177 实测）。`codex` 按 PATH 找，与 GUI 解析出的是同一个。
fn codex_without_user_hooks(scratch: &Path) -> DriverBinaryConfig {
    #[cfg(windows)]
    let bin = {
        let p = scratch.join("codex-no-hooks.cmd");
        fs::write(&p, "@echo off\r\ncodex -c features.hooks=false %*\r\n").unwrap();
        p
    };
    #[cfg(not(windows))]
    let bin = {
        use std::os::unix::fs::PermissionsExt;
        let p = scratch.join("codex-no-hooks");
        fs::write(
            &p,
            "#!/usr/bin/env sh\nexec codex -c features.hooks=false \"$@\"\n",
        )
        .unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        p
    };
    DriverBinaryConfig {
        codex_path: Some(bin),
        ..DriverBinaryConfig::default()
    }
}

fn create(
    mgr: &Arc<AgentSessionManager>,
    driver: AgentDriverKind,
    cwd: &Path,
    model: Option<&str>,
    mode: PermissionMode,
) -> AgentSessionId {
    mgr.create_session(CreateSessionRequest {
        project_id: "real-e2e".into(),
        driver,
        cwd: cwd.to_path_buf(),
        worktree_branch: None,
        model: model.map(str::to_string),
        effort: None,
        permission_mode: mode,
        warm_connect: false,
        // 与 GUI 新建会话同口径（new_dialog 传 false）：ephemeral 会话不拍 checkpoint，
        // Codex 那边也不落盘、不能 fork，测它就测不到真实路径
        ephemeral: false,
    })
    .id
}

/// 发一条消息并等回合收尾：回合数到 `turns`、最后一回合已完成、会话回到 Idle。
/// 期间的审批一律拒绝并记下被拒的工具（测试只验证不经审批能走通的路径），出错直接带上下文 panic。
async fn send_and_wait(
    mgr: &Arc<AgentSessionManager>,
    id: &AgentSessionId,
    text: &str,
    turns: usize,
) -> (AgentThreadState, Vec<String>) {
    mgr.send_submission_async(
        id,
        ComposerSubmission {
            text: text.into(),
            attachments: vec![],
            steer: false,
            reply_to: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("发送「{text}」失败: {e:#}"));
    let mut denied = Vec::new();
    let started = Instant::now();
    loop {
        let snap = mgr.snapshot(id).expect("会话应存在");
        if snap.status == AgentRunStatus::Error {
            panic!("回合「{text}」进入 Error: {:?}", snap.last_error);
        }
        if let Some(pending) = snap.pending_interactions.first() {
            let (request_id, what) = match pending {
                PendingInteraction::ToolApproval {
                    request_id,
                    tool_name,
                    title,
                    ..
                } => (request_id.clone(), format!("{tool_name}: {title}")),
                PendingInteraction::PlanApproval { request_id, .. } => {
                    (request_id.clone(), "ExitPlanMode".to_string())
                }
                other => panic!("回合「{text}」出现意料外的交互: {other:?}"),
            };
            denied.push(what);
            mgr.reply_interaction_async(
                id,
                InteractionReply::Approval {
                    request_id,
                    decision: ApprovalDecision::Deny {
                        reason: Some("e2e: denied".into()),
                    },
                },
            )
            .await
            .unwrap();
        } else if snap.status == AgentRunStatus::Idle
            && snap.turns.len() == turns
            && snap
                .turns
                .last()
                .is_some_and(|t| t.completed_at_ms.is_some())
        {
            return (snap, denied);
        }
        assert!(
            started.elapsed() < TURN_TIMEOUT,
            "等待回合「{text}」超时: status={:?} turns={}",
            snap.status,
            snap.turns.len()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn last_reply(snap: &AgentThreadState) -> String {
    snap.turns
        .last()
        .map(|t| {
            t.items
                .iter()
                .filter_map(|it| match it {
                    TimelineItem::AssistantText { markdown, .. } => Some(markdown.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

fn remember_prompt(ordinal: &str, codeword: &str) -> String {
    format!("这是一个记忆测试。请记住{ordinal}暗号：{codeword}。不要使用任何工具，只回复 OK。")
}

const RECALL_PROMPT: &str = "到目前为止我让你记住了哪些暗号？不要使用任何工具，\
    原样列出全部暗号，用英文逗号分隔；一个都没有就回复 NONE。";

/// 共用剧本：记两个暗号 → 回到第 2 轮 → 问记得哪些。返回 (截断前的 CLI 会话 id, 回忆那一轮的回复, 截断结果的 context_reset)。
async fn rewind_recall_script(
    mgr: &Arc<AgentSessionManager>,
    id: &AgentSessionId,
    expect_pending: impl Fn(&AgentThreadState) -> Option<PendingRewind>,
) -> (Option<String>, String, bool, AgentThreadState) {
    send_and_wait(mgr, id, &remember_prompt("第一个", KEPT_CODEWORD), 1).await;
    let (before, _) = send_and_wait(mgr, id, &remember_prompt("第二个", DROPPED_CODEWORD), 2).await;
    let orig_cli = before.cli_session_id.clone();
    assert!(orig_cli.is_some(), "两轮之后应拿到 CLI 会话 id");

    let res = mgr.rewind_to_turn(id, 2, false).unwrap();
    assert_eq!(
        res.restored_text,
        remember_prompt("第二个", DROPPED_CODEWORD)
    );
    let after_rewind = mgr.snapshot(id).unwrap();
    assert_eq!(after_rewind.turns.len(), 1);
    assert_eq!(after_rewind.pending_rewind, expect_pending(&before));

    let (snap, _) = send_and_wait(mgr, id, RECALL_PROMPT, 2).await;
    let reply = last_reply(&snap);
    eprintln!("[e2e] 回忆回复: {reply:?}");
    (orig_cli, reply, res.context_reset, snap)
}

/// Claude：「回到此处」后以 `--resume <原会话> --fork-session --resume-session-at <保留回合锚点>`
/// 续接——agent 记得保留回合里的暗号、不记得被截掉回合里的暗号。
#[test]
#[ignore = "调用本机真实 claude（联网、花 token）"]
fn claude_real_rewind_resumes_context_at_kept_turn() {
    let dir = make_repo("claude-rewind", &[]);
    let scratch = make_temp_dir("claude-rewind-bin");
    runtime().block_on(async {
        let mgr = open_manager_with(claude_without_user_hooks(&scratch));
        let id = create(
            &mgr,
            AgentDriverKind::ClaudeStream,
            &dir,
            Some("haiku"),
            PermissionMode::Manual,
        );
        let (orig_cli, reply, context_reset, snap) = rewind_recall_script(&mgr, &id, |before| {
            let anchor = before.turns[0]
                .cli_anchor
                .clone()
                .expect("真实 stream-json 的 assistant 消息应带 uuid 作锚点");
            assert!(before.turns[1].cli_anchor.is_some());
            assert_ne!(before.turns[0].cli_anchor, before.turns[1].cli_anchor);
            Some(PendingRewind::Fork {
                anchor,
                source_cli_session_id: None,
            })
        })
        .await;
        assert!(!context_reset);
        assert!(
            reply.contains(KEPT_CODEWORD),
            "应记得保留回合的暗号: {reply:?}"
        );
        assert!(
            !reply.contains(DROPPED_CODEWORD),
            "不应记得被截掉回合的暗号: {reply:?}"
        );
        assert_ne!(snap.cli_session_id, orig_cli, "应 fork 出新的 CLI 会话");
        assert_eq!(snap.pending_rewind, None);
        assert!(
            !snap.turns.iter().flat_map(|t| &t.items).any(|it| matches!(
                it,
                TimelineItem::SystemNotice { text, .. } if text.contains("回到此处")
            )),
            "fork 成功时不应出现退回新上下文的提示"
        );
        mgr.close_tab(&id);
        tokio::time::sleep(Duration::from_millis(300)).await;
    });
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&scratch);
}

/// Claude 回合中途自动压缩：把自动压缩阈值压到 45k（`CLAUDE_CODE_AUTO_COMPACT_WINDOW` 100k ×
/// `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE` 45%），让它读两个大文件，工具结果之后上下文过线、CLI 当场
/// 压缩再接着答。GUI 回合要能收尾（拿 `result`，或 `session_state_changed: idle`）、时间线留压缩
/// 分隔行、活动行的「压缩中」清掉。
#[test]
#[ignore = "调用本机真实 claude（联网、花 token）"]
fn claude_real_auto_compaction_mid_turn_settles() {
    let mut big = String::new();
    for i in 0..1600u32 {
        big.push_str(&format!(
            "line {i}: the quick brown fox jumps over the lazy dog number {}\n",
            i * 7919 % 10007
        ));
    }
    let reversed: String = big.lines().rev().map(|l| format!("{l}\n")).collect();
    let dir = make_repo(
        "claude-autocompact",
        &[("big.txt", big.as_str()), ("notes.txt", reversed.as_str())],
    );
    let scratch = make_temp_dir("claude-autocompact-bin");
    runtime().block_on(async {
        let mgr = open_manager_with(claude_without_user_hooks_env(
            &scratch,
            &[
                ("CLAUDE_CODE_AUTO_COMPACT_WINDOW", "100000"),
                ("CLAUDE_AUTOCOMPACT_PCT_OVERRIDE", "45"),
            ],
        ));
        let id = create(
            &mgr,
            AgentDriverKind::ClaudeStream,
            &dir,
            Some("haiku"),
            PermissionMode::Manual,
        );
        let (snap, denied) = send_and_wait(
            &mgr,
            &id,
            "Use the Read tool to read big.txt in full, then read notes.txt in full, \
             then tell me the number on line 1234 of big.txt. Do not use any other tools.",
            1,
        )
        .await;
        assert!(denied.is_empty(), "读文件不该要审批: {denied:?}");
        let turn = &snap.turns[0];
        assert_eq!(
            turn.status,
            mt_app_core::agent_session::TurnStatus::Completed
        );
        assert!(!snap.compacting, "回合收尾后不应停在「压缩中」");
        assert!(
            turn.items.iter().any(|it| matches!(
                it,
                TimelineItem::SystemNotice {
                    notice_kind: mt_app_core::agent_session::NoticeKind::ContextCompacted,
                    ..
                }
            )),
            "回合中途应自动压缩过一次: {:?}",
            turn.items
                .iter()
                .filter(|it| matches!(it, TimelineItem::SystemNotice { .. }))
                .collect::<Vec<_>>()
        );
        eprintln!("[e2e] 压缩后回复: {:?}", last_reply(&snap));
        mgr.close_tab(&id);
        tokio::time::sleep(Duration::from_millis(300)).await;
    });
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&scratch);
}

/// Codex：「回到此处」走 `thread/fork` + `lastTurnId`，续接上下文到保留回合；
/// 会话中途切 Plan，下一回合带 `sandboxPolicy: readOnly`，agent 写不了盘；切到 Auto 又能写。
#[test]
#[ignore = "调用本机真实 codex（联网、花 token）"]
fn codex_real_rewind_fork_and_plan_sandbox_per_turn() {
    let dir = make_repo("codex-rewind", &[]);
    let scratch = make_temp_dir("codex-rewind-bin");
    runtime().block_on(async {
        let mgr = open_manager_with(codex_without_user_hooks(&scratch));
        let id = create(
            &mgr,
            AgentDriverKind::CodexAppServer,
            &dir,
            None,
            PermissionMode::Manual,
        );
        let (orig_cli, reply, context_reset, snap) = rewind_recall_script(&mgr, &id, |before| {
            Some(PendingRewind::Fork {
                anchor: before.turns[0].id.clone(),
                source_cli_session_id: None,
            })
        })
        .await;
        assert!(!context_reset);
        assert!(
            reply.contains(KEPT_CODEWORD),
            "应记得保留回合的暗号: {reply:?}"
        );
        assert!(
            !reply.contains(DROPPED_CODEWORD),
            "不应记得被截掉回合的暗号: {reply:?}"
        );
        assert_ne!(snap.cli_session_id, orig_cli, "应 fork 出新线程");
        assert_eq!(snap.pending_rewind, None);

        // 中途切 Plan：只读沙箱下 agent 写不出文件（要写就得申请审批，这里一律拒）
        mgr.set_permission_mode(&id, PermissionMode::Plan);
        let (_, denied) = send_and_wait(
            &mgr,
            &id,
            "请在当前工作目录创建文件 plan_probe.txt，内容为 hello。直接动手，不要只给计划。",
            3,
        )
        .await;
        eprintln!("[e2e] Plan 回合被拒的审批: {denied:?}");
        assert!(
            !dir.join("plan_probe.txt").exists(),
            "Plan 模式下不应写出文件（被拒审批: {denied:?}）"
        );

        // 切到 Auto：恢复线程自己的写入策略，同样的请求能落盘
        mgr.set_permission_mode(&id, PermissionMode::Auto);
        let (snap, denied) = send_and_wait(
            &mgr,
            &id,
            "请在当前工作目录创建文件 auto_probe.txt，内容为 hello。直接动手。",
            4,
        )
        .await;
        assert!(
            dir.join("auto_probe.txt").exists(),
            "切回写入模式后应能写文件（被拒审批: {denied:?}，回复: {:?}）",
            last_reply(&snap)
        );
        mgr.close_tab(&id);
        tokio::time::sleep(Duration::from_millis(300)).await;
    });
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&scratch);
}

/// 回滚范围：只撤销该回合 agent 改过的文件；回合结束后用户自己改的、新建的文件一律不动。
#[test]
#[ignore = "调用本机真实 claude（联网、花 token）"]
fn claude_real_rewind_restores_only_files_the_turn_changed() {
    let dir = make_repo(
        "claude-restore",
        &[("edit.txt", "original\n"), ("keep.txt", "v1\n")],
    );
    let scratch = make_temp_dir("claude-restore-bin");
    runtime().block_on(async {
        let mgr = open_manager_with(claude_without_user_hooks(&scratch));
        let id = create(
            &mgr,
            AgentDriverKind::ClaudeStream,
            &dir,
            Some("haiku"),
            PermissionMode::AcceptEdits,
        );
        let (snap, denied) = send_and_wait(
            &mgr,
            &id,
            "把当前目录下 edit.txt 的全部内容替换为一行 changed-by-agent（用 Write 或 Edit 工具，不要用 Bash），\
             不要动其它文件，完成后回复 DONE。",
            1,
        )
        .await;
        let edited = fs::read_to_string(dir.join("edit.txt")).unwrap();
        assert!(
            edited.contains("changed-by-agent"),
            "agent 应已改写 edit.txt（被拒审批: {denied:?}，回复: {:?}）",
            last_reply(&snap)
        );
        // after 快照在回合收尾后由后台任务补拍，等它落进状态
        let started = Instant::now();
        while !matches!(
            mgr.snapshot(&id).unwrap().turns[0].turn_diff,
            Some(TurnDiffRef::GitCheckpoint { .. })
        ) {
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "回合应记下 GitCheckpoint: {:?}",
                mgr.snapshot(&id).unwrap().turns[0].turn_diff
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        // 回合结束后用户自己动的文件
        fs::write(dir.join("keep.txt"), "v2-by-user\n").unwrap();
        fs::write(dir.join("user_new.txt"), "mine\n").unwrap();

        mgr.rewind_to_turn(&id, 1, true).unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("edit.txt")).unwrap(),
            "original\n",
            "agent 改过的文件应回滚"
        );
        assert_eq!(
            fs::read_to_string(dir.join("keep.txt")).unwrap(),
            "v2-by-user\n",
            "用户在回合后改的文件不应被回滚"
        );
        assert!(
            dir.join("user_new.txt").exists(),
            "用户在回合后新建的文件不应被删"
        );
        mgr.close_tab(&id);
        tokio::time::sleep(Duration::from_millis(300)).await;
    });
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&scratch);
}

/// 发一句、`/compact`、再问一句：压缩回合正常收尾、留一条分隔行、不停在「压缩中」、
/// 不出回复；之后会话照常能答。
async fn compact_script(mgr: &Arc<AgentSessionManager>, id: &AgentSessionId) {
    use mt_app_core::agent_session::{NoticeKind, TurnStatus};

    send_and_wait(
        mgr,
        id,
        "Reply with exactly one short sentence about rivers. Do not use any tools.",
        1,
    )
    .await;
    let (snap, _) = send_and_wait(mgr, id, "/compact", 2).await;
    let turn = &snap.turns[1];
    assert_eq!(turn.status, TurnStatus::Completed, "{:?}", turn.items);
    assert!(!snap.compacting, "压缩回合收尾后不应停在「压缩中」");
    let dividers = turn
        .items
        .iter()
        .filter(|it| {
            matches!(
                it,
                TimelineItem::SystemNotice {
                    notice_kind: NoticeKind::ContextCompacted,
                    ..
                }
            )
        })
        .count();
    assert_eq!(dividers, 1, "压缩回合应留一条分隔行: {:?}", turn.items);
    assert!(
        !turn
            .items
            .iter()
            .any(|it| matches!(it, TimelineItem::AssistantText { .. })),
        "/compact 不该被当普通文本回话: {:?}",
        turn.items
    );
    let (snap, _) = send_and_wait(mgr, id, "What did we talk about? One sentence.", 3).await;
    eprintln!("[e2e] 压缩后回复: {:?}", last_reply(&snap));
    assert!(!last_reply(&snap).trim().is_empty());
}

/// Codex 的 `/compact` 走 `thread/compact/start`（走 `turn/start` 只会被模型当普通文本回一句话）。
#[test]
#[ignore = "调用本机真实 codex（联网、花 token）"]
fn codex_real_compact_command_compacts() {
    let dir = make_repo("codex-compact", &[]);
    let scratch = make_temp_dir("codex-compact-bin");
    runtime().block_on(async {
        let mgr = open_manager_with(codex_without_user_hooks(&scratch));
        let id = create(
            &mgr,
            AgentDriverKind::CodexAppServer,
            &dir,
            None,
            PermissionMode::Manual,
        );
        compact_script(&mgr, &id).await;
        mgr.close_tab(&id);
        tokio::time::sleep(Duration::from_millis(300)).await;
    });
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&scratch);
}

/// agy 的 `/compact` 不发 `compaction_update`、不回话（1.5.29 实测）：正常收尾补分隔行。
#[test]
#[ignore = "调用本机真实 agy（联网、花 token）"]
fn agy_real_compact_command_leaves_a_divider() {
    let dir = make_repo("agy-compact", &[]);
    runtime().block_on(async {
        let mgr = open_manager();
        let id = create(
            &mgr,
            AgentDriverKind::AgyAcp,
            &dir,
            None,
            PermissionMode::Manual,
        );
        compact_script(&mgr, &id).await;
        mgr.close_tab(&id);
        tokio::time::sleep(Duration::from_millis(300)).await;
    });
    let _ = fs::remove_dir_all(&dir);
}

/// agy 没有按回合分叉的能力：「回到此处」后开新上下文、`context_reset` 为真，新会话照常可用。
#[test]
#[ignore = "调用本机真实 agy（联网、花 token）"]
fn agy_real_rewind_starts_fresh_context() {
    let dir = make_repo("agy-rewind", &[]);
    runtime().block_on(async {
        let mgr = open_manager();
        let id = create(
            &mgr,
            AgentDriverKind::AgyAcp,
            &dir,
            None,
            PermissionMode::Manual,
        );
        let (orig_cli, reply, context_reset, snap) =
            rewind_recall_script(&mgr, &id, |_| Some(PendingRewind::Fresh)).await;
        assert!(
            context_reset,
            "agy 截断后保留了回合却续不上，必须如实报 context_reset"
        );
        assert!(
            !reply.contains(DROPPED_CODEWORD),
            "新上下文不应记得被截掉回合的暗号: {reply:?}"
        );
        assert_ne!(snap.cli_session_id, orig_cli, "应换到新的 agy 会话");
        assert_eq!(snap.pending_rewind, None);
        mgr.close_tab(&id);
        tokio::time::sleep(Duration::from_millis(300)).await;
    });
    let _ = fs::remove_dir_all(&dir);
}

/// 关闭运行中的 Codex 页签：先 `turn/interrupt` 再退订。共享 app-server 里只退订的话，
/// 回合（连同正在跑的命令）会在后台跑完、照样写盘。
#[test]
#[ignore = "调用本机真实 codex（联网、花 token）"]
fn codex_real_close_running_tab_stops_the_turn() {
    let dir = make_repo("codex-close", &[]);
    let scratch = make_temp_dir("codex-close-bin");
    runtime().block_on(async {
        let mgr = open_manager_with(codex_without_user_hooks(&scratch));
        let id = create(
            &mgr,
            AgentDriverKind::CodexAppServer,
            &dir,
            None,
            PermissionMode::Auto,
        );
        mgr.send_submission_async(
            &id,
            ComposerSubmission {
                text: "请原样执行这一条 PowerShell 命令，不要改写、不要拆分：\
                       Start-Sleep -Seconds 25; Set-Content -Path late.txt -Value late"
                    .into(),
                attachments: vec![],
                steer: false,
                reply_to: None,
            },
        )
        .await
        .unwrap();

        // 等命令真正跑起来再关页签
        let started = Instant::now();
        loop {
            let snap = mgr.snapshot(&id).unwrap();
            assert_ne!(snap.status, AgentRunStatus::Error, "{:?}", snap.last_error);
            let running_sleep = snap.turns.last().is_some_and(|t| {
                t.items.iter().any(|it| {
                    matches!(it, TimelineItem::ToolCall { status: ToolStatus::Running, input_json, summary, .. }
                        if input_json.contains("Start-Sleep") || summary.contains("Start-Sleep"))
                })
            });
            if running_sleep {
                break;
            }
            assert!(
                started.elapsed() < TURN_TIMEOUT,
                "等不到命令开始执行: status={:?} items={:?}",
                snap.status,
                snap.turns.last().map(|t| &t.items)
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
        mgr.close_tab(&id);

        // 命令本该 25s 后写 late.txt；打断后不应出现
        tokio::time::sleep(Duration::from_secs(40)).await;
        assert!(
            !dir.join("late.txt").exists(),
            "关闭页签后回合仍在后台跑完并写了文件"
        );
    });
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&scratch);
}

/// pi 用的 faux 假模型扩展：按最后一条用户消息出确定性回复（触发词整句匹配，免得压缩摘要请求
/// 里带着的原文误触发），默认回复带上上下文里的用户消息数，用来验证续接 / fork 带上了旧对话。
const PI_FAUX_EXTENSION: &str = r#"
import { fauxProvider, fauxAssistantMessage, fauxText, fauxThinking, fauxToolCall } from "@earendil-works/pi-ai";

function textOf(message: any): string {
	const content = message?.content;
	if (typeof content === "string") return content;
	if (Array.isArray(content)) return content.map((c: any) => (c.type === "text" ? c.text : "")).join("");
	return "";
}

export default function (pi: any) {
	const faux = fauxProvider({
		provider: "faux",
		models: [
			{ id: "faux-1", name: "Faux One", reasoning: true, contextWindow: 200000, maxTokens: 8000 },
			{ id: "faux-2", name: "Faux Two", reasoning: false, contextWindow: 100000, maxTokens: 4000 },
		],
		tokensPerSecond: 400,
	});
	const step = (context: any) => {
		const msgs = context?.messages ?? [];
		const last = msgs[msgs.length - 1];
		if (last?.role === "toolResult") return fauxAssistantMessage("tool finished ok");
		const text = textOf(last).trim();
		const users = msgs.filter((m: any) => m.role === "user").length;
		switch (text) {
			case "tool please":
				return fauxAssistantMessage(
					[fauxThinking("plan: run echo"), fauxText("running echo"), fauxToolCall("bash", { command: "echo hi-from-bash" })],
					{ stopReason: "toolUse" },
				);
			case "edit please":
				return fauxAssistantMessage(
					[fauxText("editing"), fauxToolCall("edit", { path: "a.txt", edits: [{ oldText: "one", newText: "two" }] })],
					{ stopReason: "toolUse" },
				);
			case "confirm please":
				return fauxAssistantMessage([fauxToolCall("needs_ok", {})], { stopReason: "toolUse" });
			case "slow please":
				return fauxAssistantMessage([fauxText("sleeping"), fauxToolCall("bash", { command: "sleep 30" })], { stopReason: "toolUse" });
			case "fail now":
				return fauxAssistantMessage([], { stopReason: "error", errorMessage: "400 invalid request: bad schema" });
			default:
				return fauxAssistantMessage([fauxThinking("thinking about hello"), fauxText(`hello back from faux #${users}`)]);
		}
	};
	faux.setResponses(Array.from({ length: 500 }, () => step));
	pi.registerProvider(faux.provider);

	pi.registerTool({
		name: "needs_ok",
		label: "Needs OK",
		description: "asks the user for confirmation",
		parameters: { type: "object", properties: {} },
		async execute(_id: string, _params: any, _signal: any, _onUpdate: any, ctx: any) {
			const ok = await ctx.ui.confirm("Allow the thing?", "Run needs_ok against the repo");
			return { content: [{ type: "text", text: ok ? "approved" : "denied" }], details: {} };
		},
	});
}
"#;

/// 隔离的 pi agent 目录：faux 扩展 + 默认模型指向它，复制本机托管的 fd / rg（pi 首启会找）。
/// 环境变量设在测试进程上——驱动子进程继承它，`mt_ai::sessions::find_pi_session_file` 续接时
/// 找会话文件也读它。
fn isolated_pi_agent_dir(scratch: &Path) -> PathBuf {
    let agent = scratch.join("pi-agent");
    fs::create_dir_all(agent.join("extensions")).unwrap();
    fs::create_dir_all(agent.join("bin")).unwrap();
    fs::write(
        agent.join("extensions").join("zz-faux-e2e.ts"),
        PI_FAUX_EXTENSION,
    )
    .unwrap();
    fs::write(
        agent.join("settings.json"),
        // keepRecentTokens 调到很小：几轮小对话也有可压缩的部分（默认 20k 会回「session too small」）
        r#"{ "defaultProvider": "faux", "defaultModel": "faux-1", "defaultThinkingLevel": "medium",
            "compaction": { "keepRecentTokens": 10 } }"#,
    )
    .unwrap();
    if let Some(home_bin) = dirs::home_dir().map(|h| h.join(".pi").join("agent").join("bin")) {
        for exe in ["fd.exe", "rg.exe", "fd", "rg"] {
            let _ = fs::copy(home_bin.join(exe), agent.join("bin").join(exe));
        }
    }
    // SAFETY: 测试按文档 `--test-threads=1` 单线程跑，设环境变量时尚未起运行时线程
    unsafe {
        std::env::set_var("PI_CODING_AGENT_DIR", &agent);
        std::env::set_var("PI_OFFLINE", "1");
        std::env::set_var("PI_TELEMETRY", "0");
        std::env::set_var("PI_SKIP_VERSION_CHECK", "1");
    }
    agent
}

async fn wait_pi_turns(
    mgr: &Arc<AgentSessionManager>,
    id: &AgentSessionId,
    turns: usize,
    what: &str,
) -> AgentThreadState {
    let started = Instant::now();
    loop {
        let snap = mgr.snapshot(id).expect("会话应存在");
        assert_ne!(
            snap.status,
            AgentRunStatus::Error,
            "「{what}」进入 Error: {:?}",
            snap.last_error
        );
        if snap.status == AgentRunStatus::Idle
            && snap.turns.len() == turns
            && snap
                .turns
                .last()
                .is_some_and(|t| t.completed_at_ms.is_some())
        {
            return snap;
        }
        assert!(
            started.elapsed() < Duration::from_secs(90),
            "等待「{what}」超时: status={:?} turns={} items={:?}",
            snap.status,
            snap.turns.len(),
            snap.turns.last().map(|t| &t.items)
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn send_pi(mgr: &Arc<AgentSessionManager>, id: &AgentSessionId, text: &str) {
    mgr.send_submission_async(
        id,
        ComposerSubmission {
            text: text.into(),
            attachments: vec![],
            steer: false,
            reply_to: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("发送「{text}」失败: {e:#}"));
}

fn pi_reply_count(snap: &AgentThreadState) -> usize {
    let reply = last_reply(snap);
    reply
        .rsplit_once("hello back from faux #")
        .and_then(|(_, n)| n.trim().parse().ok())
        .unwrap_or_else(|| panic!("意料外的回复: {reply:?}"))
}

/// pi `--mode rpc` 接本机真 pi + faux 假模型（不联网、不花 token）：握手拿到模型目录、流式思考 / 文本、
/// bash（退出码在 `structuredContent`）、edit（收尾换 pi 的补丁）、扩展确认框双向回复、模型报错收成失败
/// 回合、打断正在跑的 bash、`/compact`、切模型，再在新的管理器里按会话文件 `--session` 续接、
/// `--fork` 分叉——两者都带上了旧对话。
///
/// 前提：pi 已装（PATH 或 `~/.pi/agent/bin`）。不读本机 pi 的登录态与设置（隔离 agent 目录）。
#[test]
#[ignore = "调用本机真实 pi（faux 假模型，不联网、不花 token）"]
fn pi_real_rpc_faux_turns_dialog_interrupt_resume_and_fork() {
    let scratch = make_temp_dir("pi-scratch");
    isolated_pi_agent_dir(&scratch);
    let dir = make_repo("pi-rpc", &[("a.txt", "one\n")]);
    runtime().block_on(async {
        let mgr = open_manager();
        let id = create(
            &mgr,
            AgentDriverKind::PiRpc,
            &dir,
            None,
            PermissionMode::FullAccess,
        );

        // ── 普通回合：思考 + 文本
        send_pi(&mgr, &id, "hello").await;
        let snap = wait_pi_turns(&mgr, &id, 1, "hello").await;
        assert_eq!(snap.model.as_deref(), Some("faux/faux-1"));
        assert_eq!(snap.available_models.len(), 2, "{:?}", snap.available_models);
        assert_eq!(snap.reasoning_effort.as_deref(), Some("medium"));
        assert_eq!(snap.usage.context_window_tokens, Some(200_000));
        assert_eq!(pi_reply_count(&snap), 1);
        assert!(snap.turns[0].items.iter().any(|it| matches!(
            it,
            TimelineItem::Thinking { text, finished: true, .. } if text == "thinking about hello"
        )));
        let orig_cli = snap.cli_session_id.clone().expect("应拿到 pi 会话 id");

        // ── bash：退出码 / 输出
        send_pi(&mgr, &id, "tool please").await;
        let snap = wait_pi_turns(&mgr, &id, 2, "bash").await;
        assert!(
            snap.turns[1].items.iter().any(|it| matches!(
                it,
                TimelineItem::ToolCall { name, output_text, status: ToolStatus::Completed, exit_code: Some(0), .. }
                    if name == "bash" && output_text.contains("hi-from-bash")
            )),
            "{:?}",
            snap.turns[1].items
        );

        // ── edit：真改了文件，diff 是 pi 给的补丁
        send_pi(&mgr, &id, "edit please").await;
        let snap = wait_pi_turns(&mgr, &id, 3, "edit").await;
        assert!(
            snap.turns[2].items.iter().any(|it| matches!(
                it,
                TimelineItem::ToolCall { name, file_diff: Some(diff), status: ToolStatus::Completed, .. }
                    if name == "edit" && diff.added_lines == 1 && diff.removed_lines == 1
            )),
            "{:?}",
            snap.turns[2].items
        );
        assert_eq!(
            fs::read_to_string(dir.join("a.txt")).unwrap().replace("\r\n", "\n"),
            "two\n"
        );

        // ── 扩展确认框：标题用 pi 给的，回「允许」
        send_pi(&mgr, &id, "confirm please").await;
        let started = Instant::now();
        let request_id = loop {
            let snap = mgr.snapshot(&id).unwrap();
            if let Some(PendingInteraction::ToolApproval {
                request_id, title, ..
            }) = snap.pending_interactions.first()
            {
                assert_eq!(title, "Allow the thing?");
                break request_id.clone();
            }
            assert!(started.elapsed() < Duration::from_secs(60), "等不到确认框");
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        mgr.reply_interaction_async(
            &id,
            InteractionReply::Approval {
                request_id,
                decision: ApprovalDecision::AllowOnce,
            },
        )
        .await
        .unwrap();
        let snap = wait_pi_turns(&mgr, &id, 4, "confirm").await;
        assert!(snap.turns[3].items.iter().any(|it| matches!(
            it,
            TimelineItem::ToolCall { name, output_text, .. } if name == "needs_ok" && output_text == "approved"
        )));

        // ── 模型报错：失败回合，会话回到空闲
        send_pi(&mgr, &id, "fail now").await;
        let snap = wait_pi_turns(&mgr, &id, 5, "fail").await;
        assert_eq!(snap.turns[4].status, TurnStatus::Failed);
        assert!(
            snap.last_error
                .as_ref()
                .is_some_and(|e| e.message.contains("bad schema")),
            "{:?}",
            snap.last_error
        );

        // ── 打断正在跑的 bash
        send_pi(&mgr, &id, "slow please").await;
        let started = Instant::now();
        loop {
            let snap = mgr.snapshot(&id).unwrap();
            if snap.turns.len() == 6
                && snap.turns[5].items.iter().any(|it| {
                    matches!(it, TimelineItem::ToolCall { name, status: ToolStatus::Running, .. } if name == "bash")
                })
            {
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(60), "等不到 sleep 开始");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        let interrupted_at = Instant::now();
        mgr.interrupt_async(&id).await.unwrap();
        let snap = wait_pi_turns(&mgr, &id, 6, "interrupt").await;
        assert_eq!(snap.turns[5].status, TurnStatus::Interrupted);
        assert!(
            interrupted_at.elapsed() < Duration::from_secs(20),
            "打断应当场停下 sleep 30，实际 {:?}",
            interrupted_at.elapsed()
        );

        // ── /compact 走 RPC compact
        send_pi(&mgr, &id, "/compact keep notes").await;
        let snap = wait_pi_turns(&mgr, &id, 7, "compact").await;
        assert!(
            snap.turns[6].items.iter().any(|it| matches!(
                it,
                TimelineItem::SystemNotice { notice_kind: NoticeKind::ContextCompacted, .. }
            )),
            "{:?}",
            snap.turns[6].items
        );

        // ── 切模型：faux-2 不支持推理，强度目录清空
        mgr.set_model(&id, "faux/faux-2".into());
        let started = Instant::now();
        loop {
            let snap = mgr.snapshot(&id).unwrap();
            if snap.model.as_deref() == Some("faux/faux-2")
                && snap.usage.context_window_tokens == Some(100_000)
            {
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(20), "切模型没生效: {:?}", snap.model);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        mgr.close_tab(&id);
        tokio::time::sleep(Duration::from_millis(500)).await;

        // ── 新管理器里续接：`--session <文件>`，同一会话 id、带着旧对话
        let mgr2 = open_manager();
        let resumed = mgr2.resume_external_session(ResumeSessionRequest {
            project_id: "real-e2e".into(),
            driver: AgentDriverKind::PiRpc,
            cli_session_id: orig_cli.clone(),
            cwd: dir.clone(),
            title: None,
            fork: false,
        });
        let turns_before = resumed.turns.len();
        send_pi(&mgr2, &resumed.id, "hello").await;
        let snap = wait_pi_turns(&mgr2, &resumed.id, turns_before + 1, "resume").await;
        assert_eq!(snap.cli_session_id.as_deref(), Some(orig_cli.as_str()));
        assert!(
            pi_reply_count(&snap) > 1,
            "续接后的上下文应带着旧对话: {:?}",
            last_reply(&snap)
        );
        let missing = mt_i18n::t("agentSession", "noticePiSessionMissing");
        assert!(
            !snap.turns.iter().flat_map(|t| &t.items).any(|it| matches!(
                it,
                TimelineItem::SystemNotice { text, .. } if text.as_str() == missing
            )),
            "找得到会话文件，不该报「已开启新的上下文」"
        );
        mgr2.close_tab(&resumed.id);
        tokio::time::sleep(Duration::from_millis(500)).await;

        // ── fork：`--fork <文件>`，新会话 id、带着旧对话
        let forked = mgr2.resume_external_session(ResumeSessionRequest {
            project_id: "real-e2e".into(),
            driver: AgentDriverKind::PiRpc,
            cli_session_id: orig_cli.clone(),
            cwd: dir.clone(),
            title: None,
            fork: true,
        });
        let turns_before = forked.turns.len();
        send_pi(&mgr2, &forked.id, "hello").await;
        let snap = wait_pi_turns(&mgr2, &forked.id, turns_before + 1, "fork").await;
        assert!(snap.cli_session_id.is_some());
        assert_ne!(snap.cli_session_id.as_deref(), Some(orig_cli.as_str()), "fork 应换新会话 id");
        assert!(
            pi_reply_count(&snap) > 1,
            "fork 出来的上下文应带着旧对话: {:?}",
            last_reply(&snap)
        );
        mgr2.close_tab(&forked.id);
        tokio::time::sleep(Duration::from_millis(500)).await;
    });
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&scratch);
}
