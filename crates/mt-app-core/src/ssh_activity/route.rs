//! 共享 agent 进程(agy)上一次 SSH 调用该记到哪个 GUI 会话。
//!
//! Claude / pi 每会话一个进程、Codex 按线程注入,抄送地址本身就认得出会话
//! ([`super::wire::FeedOwner::Agent`])。agy 是全部会话共用一个 `agy acp` 进程,ACP 的
//! `session/new` 也不收环境变量,地址只能发给整个进程([`super::wire::FeedOwner::SharedAgent`]),
//! 一次调用归谁要靠「此刻谁在跑调它的工具」来判。判据依次收窄:
//!
//! 1. **在跑的工具里提到了 `mt-ssh-cli`**(运行中 / 等审批都算 —— 状态更新可能比抄送晚一拍):
//!    再看它是否带着这次调用的连接名、远端命令 / 路径,对得上的越多越优先;同分取开始得最晚的;
//! 2. 一个都没有(工具行还没到 / 驱动没报工具):取**有回合在跑**的会话,先看有没有在跑的工具、
//!    再看回合开始时间,取最近的;
//! 3. 连在跑的回合都没有:只有一个候选会话时归它,否则放弃(记录丢掉,不乱记)。
//!
//! 纯函数,宿主(`mt-service` 的会话管理器)把候选会话的快照喂进来。

use serde_json::Value;

use super::wire::{Op, StartInfo};
use crate::agent_session::{AgentTurn, TimelineItem, ToolStatus, TurnStatus};

/// CLI 可执行文件名里一定有的那一段(`mt-ssh-cli` / `mt-ssh-cli.exe`,绝对路径也带着它)。
const CLI_MARK: &str = "mt-ssh-cli";

/// 一个在跑的工具调用。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunningTool {
    /// 摘要 + 输入里的全部字符串(JSON 已解开,命令里的引号 / 反斜杠是原样的)。
    pub text: String,
    pub started_at_ms: Option<i64>,
}

/// 一个候选会话此刻的样子。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteCandidate<K> {
    pub key: K,
    /// 最后一个回合还在跑时它的开始时间;没有在跑的回合为 `None`。
    pub running_turn_started_at_ms: Option<i64>,
    pub running_tools: Vec<RunningTool>,
}

impl<K> RouteCandidate<K> {
    /// 从会话的最后一个回合取快照(只有它可能还在跑)。
    pub fn from_last_turn(key: K, last: Option<&AgentTurn>) -> Self {
        let running = last.filter(|turn| turn.status == TurnStatus::InProgress);
        let running_tools = running
            .map(|turn| {
                turn.items
                    .iter()
                    .filter_map(|item| match item {
                        TimelineItem::ToolCall {
                            summary,
                            input_json,
                            status: ToolStatus::Running | ToolStatus::WaitingApproval,
                            started_at_ms,
                            ..
                        } => Some(RunningTool {
                            text: tool_text(summary, input_json),
                            started_at_ms: *started_at_ms,
                        }),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            key,
            running_turn_started_at_ms: running.map(|turn| turn.started_at_ms),
            running_tools,
        }
    }
}

/// 摘要 + 输入 JSON 里的全部字符串叶子(解不开就用原文),换行拼起来。
fn tool_text(summary: &str, input_json: &str) -> String {
    let mut out = summary.to_string();
    match serde_json::from_str::<Value>(input_json) {
        Ok(value) => collect_strings(&value, &mut out),
        Err(_) => {
            out.push('\n');
            out.push_str(input_json);
        }
    }
    out
}

fn collect_strings(value: &Value, out: &mut String) {
    match value {
        Value::String(s) => {
            out.push('\n');
            out.push_str(s);
        }
        Value::Array(items) => items.iter().for_each(|v| collect_strings(v, out)),
        Value::Object(map) => map.values().for_each(|v| collect_strings(v, out)),
        _ => {}
    }
}

/// 这个工具像不像在跑这次调用:0 = 没提到 CLI(不算);提到 CLI 记 1,带着连接名 +1,
/// 带着远端命令 / 路径 +2。
fn tool_score(tool: &RunningTool, info: &StartInfo) -> u32 {
    if !tool.text.to_ascii_lowercase().contains(CLI_MARK) {
        return 0;
    }
    let mut score = 1;
    if !info.connection.is_empty() && tool.text.contains(info.connection.as_str()) {
        score += 1;
    }
    let detail = match info.op {
        Op::Exec => info.command.as_deref(),
        Op::Upload | Op::Download => info.remote_path.as_deref(),
    }
    .map(str::trim)
    .filter(|s| !s.is_empty());
    if detail.is_some_and(|d| tool.text.contains(d)) {
        score += 2;
    }
    score
}

/// 挑出这次调用该记到的会话。
pub fn pick_session<K: Clone>(candidates: &[RouteCandidate<K>], info: &StartInfo) -> Option<K> {
    // 1. 在跑的、提到 CLI 的工具:分高的优先,同分取开始得最晚的
    let best_tool = candidates
        .iter()
        .flat_map(|c| {
            c.running_tools
                .iter()
                .map(move |tool| (tool_score(tool, info), tool.started_at_ms, c))
        })
        .filter(|(score, _, _)| *score > 0)
        .max_by_key(|(score, started, _)| (*score, *started));
    if let Some((_, _, candidate)) = best_tool {
        return Some(candidate.key.clone());
    }
    // 2. 有回合在跑的:有在跑的工具的优先,再取最近开始的(工具开始时间,其次回合开始时间)
    let running = candidates
        .iter()
        .filter(|c| c.running_turn_started_at_ms.is_some())
        .max_by_key(|c| {
            let latest_tool = c.running_tools.iter().filter_map(|t| t.started_at_ms).max();
            (
                !c.running_tools.is_empty(),
                latest_tool,
                c.running_turn_started_at_ms,
            )
        });
    if let Some(candidate) = running {
        return Some(candidate.key.clone());
    }
    // 3. 没有在跑的回合:只有一个候选时归它
    match candidates {
        [only] => Some(only.key.clone()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exec(connection: &str, command: &str) -> StartInfo {
        StartInfo {
            op: Op::Exec,
            connection: connection.into(),
            command: Some(command.into()),
            cwd: None,
            timeout_secs: None,
            local_path: None,
            remote_path: None,
        }
    }

    fn tool(text: &str, started: i64) -> RunningTool {
        RunningTool {
            text: text.into(),
            started_at_ms: Some(started),
        }
    }

    fn candidate(
        key: &'static str,
        turn: Option<i64>,
        tools: Vec<RunningTool>,
    ) -> RouteCandidate<&'static str> {
        RouteCandidate {
            key,
            running_turn_started_at_ms: turn,
            running_tools: tools,
        }
    }

    #[test]
    fn 提到cli且对得上命令的会话优先() {
        let info = exec("prod", "ls -la");
        let cands = [
            candidate(
                "a",
                Some(1),
                vec![tool("C:\\x\\mt-ssh-cli.exe exec stage -- 'uptime'", 50)],
            ),
            candidate(
                "b",
                Some(2),
                vec![tool("C:\\x\\mt-ssh-cli.exe exec prod -- 'ls -la'", 10)],
            ),
            candidate("c", Some(3), vec![tool("cargo build", 99)]),
        ];
        assert_eq!(pick_session(&cands, &info), Some("b"));
    }

    #[test]
    fn 同分取开始得最晚的() {
        let info = exec("prod", "ls");
        let cands = [
            candidate("a", Some(1), vec![tool("MT-SSH-CLI exec prod -- 'ls'", 10)]),
            candidate("b", Some(1), vec![tool("mt-ssh-cli exec prod -- 'ls'", 20)]),
        ];
        assert_eq!(pick_session(&cands, &info), Some("b"));
    }

    #[test]
    fn 传输按远端路径对() {
        let info = StartInfo {
            op: Op::Download,
            connection: "prod".into(),
            command: None,
            cwd: None,
            timeout_secs: None,
            local_path: Some("D:\\tmp\\a.log".into()),
            remote_path: Some("//var/log/a.log".into()),
        };
        let cands = [
            candidate(
                "a",
                Some(1),
                vec![tool("mt-ssh-cli download prod //var/log/a.log ./a.log", 5)],
            ),
            candidate(
                "b",
                Some(1),
                vec![tool("mt-ssh-cli download prod //var/log/b.log ./b.log", 9)],
            ),
        ];
        assert_eq!(pick_session(&cands, &info), Some("a"));
    }

    #[test]
    fn 没有提到cli的工具时退到在跑的回合() {
        let info = exec("prod", "ls");
        let cands = [
            candidate("idle", None, vec![]),
            candidate("old", Some(100), vec![]),
            candidate("shell", Some(50), vec![tool("bash", 120)]),
            candidate("new", Some(200), vec![]),
        ];
        assert_eq!(
            pick_session(&cands, &info),
            Some("shell"),
            "有在跑工具的会话优先于只是回合在跑的"
        );
        let cands = [
            candidate("old", Some(100), vec![]),
            candidate("new", Some(200), vec![]),
        ];
        assert_eq!(pick_session(&cands, &info), Some("new"));
    }

    #[test]
    fn 没有在跑的回合时只有一个候选才归它() {
        let info = exec("prod", "ls");
        assert_eq!(
            pick_session(&[candidate("only", None, vec![])], &info),
            Some("only")
        );
        assert_eq!(
            pick_session(
                &[candidate("a", None, vec![]), candidate("b", None, vec![])],
                &info
            ),
            None
        );
        assert_eq!(pick_session::<&str>(&[], &info), None);
    }

    #[test]
    fn 从回合快照取候选() {
        let turn = AgentTurn {
            status: TurnStatus::InProgress,
            started_at_ms: 42,
            items: vec![
                TimelineItem::ToolCall {
                    id: "t1".into(),
                    category: Default::default(),
                    name: "run_command".into(),
                    summary: "运行命令".into(),
                    input_json: r#"{"CommandLine":"mt-ssh-cli exec prod -- 'echo \"hi\"'"}"#.into(),
                    output_text: String::new(),
                    file_diff: None,
                    status: ToolStatus::WaitingApproval,
                    exit_code: None,
                    duration_ms: None,
                    started_at_ms: Some(43),
                    parent_tool_use_id: None,
                    meta: Default::default(),
                },
                TimelineItem::ToolCall {
                    id: "t0".into(),
                    category: Default::default(),
                    name: "read".into(),
                    summary: String::new(),
                    input_json: "{}".into(),
                    output_text: String::new(),
                    file_diff: None,
                    status: ToolStatus::Completed,
                    exit_code: None,
                    duration_ms: None,
                    started_at_ms: Some(40),
                    parent_tool_use_id: None,
                    meta: Default::default(),
                },
            ],
            ..Default::default()
        };
        let c = RouteCandidate::from_last_turn("s", Some(&turn));
        assert_eq!(c.running_turn_started_at_ms, Some(42));
        assert_eq!(c.running_tools.len(), 1, "跑完的工具不算");
        assert!(
            c.running_tools[0].text.contains(r#"echo "hi""#),
            "JSON 转义解开,命令原样可比: {}",
            c.running_tools[0].text
        );
        assert_eq!(
            pick_session(std::slice::from_ref(&c), &exec("prod", r#"echo "hi""#)),
            Some("s")
        );

        let done = AgentTurn {
            status: TurnStatus::Completed,
            ..turn
        };
        let c = RouteCandidate::from_last_turn("s", Some(&done));
        assert_eq!(c.running_turn_started_at_ms, None);
        assert!(c.running_tools.is_empty());
        assert_eq!(
            RouteCandidate::from_last_turn("s", None).running_tools,
            vec![]
        );
    }
}
