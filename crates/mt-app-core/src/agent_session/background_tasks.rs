//! 后台任务名册（R4#43，orca `NativeChatBackgroundTasksStatus` / worker dock）与子代理全屏
//! sheet（R4#42，orca `NativeChatSubagentSheet`）的纯逻辑。
//!
//! 名册：CLI 在后台跑着的命令 / 监视器 / 工作流（Claude 任务帧 `task_type` 非子代理类），连同
//! 还在跑的子代理，在输入框上方列成一张可展开的名册，逐行可停、可整体停。
//! sheet：子代理自己的那条时间线（`parent_tool_use_id == Task id` 的条目）、给它的任务（Prompt）
//! 与它的结局（Result / Failed / 一句说明）。

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::model::{AgentThreadState, TimelineItem, ToolCategory, ToolStatus};
use super::tools::{SubagentCallSummary, collect_subagent_summaries, subagent_reply_text};

/// 后台任务的种类（orca `classifyClaudeBackgroundTaskKind`，子代理另算）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BackgroundTaskKind {
    Command,
    Monitor,
    Workflow,
    #[default]
    Other,
}

impl BackgroundTaskKind {
    /// Claude 任务帧 `task_type` 的分类；子代理类（`local_agent` 等）返回 `None` —— 它们是时间线
    /// 里的 Task 调用，不进后台任务表。
    pub fn from_claude_task_type(task_type: &str) -> Option<Self> {
        match task_type {
            "local_agent" | "local_subagent" | "subagent" | "teammate" => None,
            "local_workflow" => Some(Self::Workflow),
            "local_bash" | "shell" | "background_shell" => Some(Self::Command),
            "monitor" => Some(Self::Monitor),
            _ => Some(Self::Other),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BackgroundTaskState {
    #[default]
    Running,
    Completed,
    Failed,
    Stopped,
}

impl BackgroundTaskState {
    /// Claude `task_notification.status` / `task_updated.patch.status`。
    pub fn from_claude_status(status: &str) -> Self {
        match status {
            "failed" | "error" => Self::Failed,
            "killed" | "stopped" | "cancelled" | "canceled" | "interrupted" => Self::Stopped,
            "completed" | "done" | "success" | "succeeded" => Self::Completed,
            _ => Self::Running,
        }
    }

    pub fn is_running(self) -> bool {
        self == Self::Running
    }
}

/// 一个后台任务（命令 / 监视器 / 工作流）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BackgroundTask {
    pub task_id: String,
    pub kind: BackgroundTaskKind,
    /// 任务说明（Claude `description`，后台 Bash 是命令的说明）。
    pub description: String,
    /// 发起它的工具调用（后台 Bash 的 tool_use id）。
    pub tool_use_id: Option<String>,
    pub state: BackgroundTaskState,
    pub started_at_ms: i64,
    pub ended_at_ms: Option<i64>,
    /// 结束时 CLI 给的一句话（`task_notification.summary`）。
    pub summary: Option<String>,
}

/// 把一次开始 / 状态变化并进任务表；返回表有没有变。已结束的任务不会被迟到的「运行中」拉回去。
pub fn upsert_background_task(tasks: &mut Vec<BackgroundTask>, update: BackgroundTask) -> bool {
    let Some(existing) = tasks.iter_mut().find(|t| t.task_id == update.task_id) else {
        tasks.push(update);
        return true;
    };
    let before = existing.clone();
    if !update.description.trim().is_empty() {
        existing.description = update.description;
    }
    if update.tool_use_id.is_some() {
        existing.tool_use_id = update.tool_use_id;
    }
    if existing.state.is_running() && !update.state.is_running() {
        existing.state = update.state;
        existing.ended_at_ms = update.ended_at_ms.or(existing.ended_at_ms);
    }
    if update.summary.is_some() {
        existing.summary = update.summary;
    }
    *existing != before
}

/// 进程退出：还在跑的后台任务跟着没了，记「已停止」。返回有没有改动。
pub fn stop_running_background_tasks(tasks: &mut [BackgroundTask]) -> bool {
    let mut changed = false;
    for task in tasks.iter_mut().filter(|t| t.state.is_running()) {
        task.state = BackgroundTaskState::Stopped;
        changed = true;
    }
    changed
}

/// 名册一行的种类：子代理在上面一组（Agents），其余是后台工作（Background）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RosterKind {
    Subagent,
    Command,
    Monitor,
    Workflow,
    Other,
}

impl From<BackgroundTaskKind> for RosterKind {
    fn from(kind: BackgroundTaskKind) -> Self {
        match kind {
            BackgroundTaskKind::Command => Self::Command,
            BackgroundTaskKind::Monitor => Self::Monitor,
            BackgroundTaskKind::Workflow => Self::Workflow,
            BackgroundTaskKind::Other => Self::Other,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RosterState {
    Running,
    /// 子代理在等用户批准（orca「Waiting on you」）。
    NeedsYou,
    Completed,
    Failed,
    Stopped,
}

impl From<BackgroundTaskState> for RosterState {
    fn from(state: BackgroundTaskState) -> Self {
        match state {
            BackgroundTaskState::Running => Self::Running,
            BackgroundTaskState::Completed => Self::Completed,
            BackgroundTaskState::Failed => Self::Failed,
            BackgroundTaskState::Stopped => Self::Stopped,
        }
    }
}

impl RosterState {
    pub fn is_live(self) -> bool {
        matches!(self, Self::Running | Self::NeedsYou)
    }
}

/// 名册里的一行。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RosterEntry {
    /// 子代理是 Task 调用 id，后台任务是 `task_id`。
    pub id: String,
    pub kind: RosterKind,
    pub title: String,
    /// 子代理角色（`Explore` 等）。
    pub role: Option<String>,
    pub state: RosterState,
    pub started_at_ms: Option<i64>,
    pub ended_at_ms: Option<i64>,
    /// 还在跑且知道 `task_id`：可以单独停。
    pub stop_task_id: Option<String>,
    /// 子代理：点开它的 sheet。
    pub subagent_id: Option<String>,
}

/// 名册的全部行：还在跑的子代理（任何已载入回合里的顶层 Task 调用）+ 后台任务表。
/// 分两组排：子代理在前；组内在跑的在前，再按开始时刻。
pub fn collect_roster(state: &AgentThreadState) -> Vec<RosterEntry> {
    let mut agents: Vec<RosterEntry> = Vec::new();
    for turn in &state.turns {
        for item in &turn.items {
            let TimelineItem::ToolCall {
                id,
                category: ToolCategory::Subagent,
                name,
                summary,
                status,
                started_at_ms,
                parent_tool_use_id: None,
                meta,
                ..
            } = item
            else {
                continue;
            };
            let state = match status {
                ToolStatus::Running => RosterState::Running,
                ToolStatus::WaitingApproval => RosterState::NeedsYou,
                _ => continue,
            };
            let title = if summary.trim().is_empty() {
                name.clone()
            } else {
                summary.trim().to_string()
            };
            agents.push(RosterEntry {
                id: id.clone(),
                kind: RosterKind::Subagent,
                title,
                role: meta.subagent.role.clone(),
                state,
                started_at_ms: *started_at_ms,
                ended_at_ms: None,
                stop_task_id: meta.subagent.task_id.clone(),
                subagent_id: Some(id.clone()),
            });
        }
    }
    let mut background: Vec<RosterEntry> = state
        .background_tasks
        .iter()
        .map(|task| RosterEntry {
            id: task.task_id.clone(),
            kind: task.kind.into(),
            title: task.description.trim().to_string(),
            role: None,
            state: task.state.into(),
            started_at_ms: Some(task.started_at_ms),
            ended_at_ms: task.ended_at_ms,
            stop_task_id: task.state.is_running().then(|| task.task_id.clone()),
            subagent_id: None,
        })
        .collect();
    let order = |e: &RosterEntry| (!e.state.is_live(), e.started_at_ms.unwrap_or(i64::MAX));
    agents.sort_by_key(order);
    background.sort_by_key(order);
    agents.extend(background);
    agents
}

/// 名册计数（orca `workerDockSummary`）：子代理与后台工作分开数，状态只报最要紧的一种。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RosterSummary {
    pub subagents: usize,
    pub commands: usize,
    pub running: usize,
    pub needs_you: usize,
    pub failed: usize,
}

pub fn roster_summary(entries: &[RosterEntry]) -> RosterSummary {
    let mut out = RosterSummary::default();
    for entry in entries {
        if entry.kind == RosterKind::Subagent {
            out.subagents += 1;
        } else {
            out.commands += 1;
        }
        match entry.state {
            RosterState::Running => out.running += 1,
            RosterState::NeedsYou => out.needs_you += 1,
            RosterState::Failed => out.failed += 1,
            RosterState::Completed | RosterState::Stopped => {}
        }
    }
    out
}

/// 「Stop all」要停的 `task_id`（在跑且可停的全部）。
pub fn roster_stop_all_ids(entries: &[RosterEntry]) -> Vec<String> {
    entries
        .iter()
        .filter(|e| e.state.is_live())
        .filter_map(|e| e.stop_task_id.clone())
        .collect()
}

// ---------------------------------------------------------------------------------------------
// 子代理 sheet（R4#42）
// ---------------------------------------------------------------------------------------------

/// sheet 的高度（orca `NativeChatSubagentSheetLayer`）：窗格的 80%，不低于 320；窗格本身不到
/// 400 时铺满。
pub fn subagent_sheet_height_px(pane_height: f32) -> f32 {
    if pane_height < 400.0 {
        return pane_height.max(0.0);
    }
    (pane_height * 0.8).max(320.0).min(pane_height)
}

/// sheet 滑入动画时长（orca 220ms ease-out）。
pub const SUBAGENT_SHEET_ENTER_MS: u64 = 220;
/// Prompt 折叠时显示的行数（orca `foldLines={3}`）。
pub const SUBAGENT_PROMPT_FOLD_LINES: usize = 3;

/// 主 agent 交给子代理的任务（Task / Agent 调用 input 的 `prompt`）。
pub fn subagent_prompt(input_json: &str) -> Option<String> {
    let v: Value = serde_json::from_str(input_json).ok()?;
    let prompt = v.get("prompt").and_then(Value::as_str)?.trim();
    (!prompt.is_empty()).then(|| prompt.to_string())
}

/// 子代理没有回答时那一句说明（orca `NativeChatSubagentAside`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubagentAside {
    /// 还没有任何步骤。
    NoSteps,
    /// 被停下了。
    Stopped,
    /// 结束了却没有回答。
    NoReply,
}

/// 子代理视图的结尾（orca `nativeChatSubagentEnding`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubagentEnding {
    /// 「Result」下面的回答。
    Reply(String),
    /// 「Failed」下面的错误。
    Error(String),
    Aside(SubagentAside),
}

fn collapse_words(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 子代理视图怎么收尾：只有完成的子代理有回答，其余说一句为什么没有。
///
/// - 完成：回答与它自己最后一段正文开头一致（时间线里已经看到了）就不再重复；没有回答说「No reply」。
/// - 失败：错误文本，没有就「No reply」。
/// - 被停：「Stopped」。
/// - 还在跑：一步都没有时说「No steps yet」，否则不收尾。
pub fn subagent_ending(
    status: ToolStatus,
    output_text: &str,
    last_own_prose: Option<&str>,
    has_rows: bool,
) -> Option<SubagentEnding> {
    match status {
        ToolStatus::Completed => {
            let Some(reply) = subagent_reply_text(output_text) else {
                return Some(SubagentEnding::Aside(SubagentAside::NoReply));
            };
            let said = last_own_prose.map(collapse_words).unwrap_or_default();
            if !said.is_empty() && said.starts_with(&collapse_words(&reply)) {
                return None;
            }
            Some(SubagentEnding::Reply(reply))
        }
        ToolStatus::Failed | ToolStatus::Denied => {
            let error = subagent_reply_text(output_text)
                .or_else(|| Some(output_text.trim().to_string()).filter(|s| !s.is_empty()));
            Some(match error {
                Some(text) => SubagentEnding::Error(text),
                None => SubagentEnding::Aside(SubagentAside::NoReply),
            })
        }
        ToolStatus::Interrupted => Some(SubagentEnding::Aside(SubagentAside::Stopped)),
        ToolStatus::Running | ToolStatus::WaitingApproval => {
            (!has_rows).then_some(SubagentEnding::Aside(SubagentAside::NoSteps))
        }
    }
}

/// 会话里所有已载入的顶层子代理（sheet 的切换器按这个顺序列）。
pub fn all_subagents(state: &AgentThreadState) -> Vec<SubagentCallSummary> {
    state
        .turns
        .iter()
        .flat_map(|turn| collect_subagent_summaries(&turn.items))
        .collect()
}

/// 一个子代理自己的条目（`parent_tool_use_id == sub_id`），摘掉归属后可以当一条主线回合投影；
/// 嵌套子代理（子代理里再派的 Task）的条目保留归属，挂在嵌套 Task 行下。
/// 返回 `(所在回合 seq, Task 调用本身, 自己的条目)`；找不到这个子代理返回 `None`。
pub fn subagent_own_items(
    state: &AgentThreadState,
    sub_id: &str,
) -> Option<(u64, TimelineItem, Vec<TimelineItem>)> {
    for turn in &state.turns {
        let Some(task) = turn.items.iter().find(|it| {
            matches!(it, TimelineItem::ToolCall { id, category: ToolCategory::Subagent, .. } if id == sub_id)
        }) else {
            continue;
        };
        let own: Vec<TimelineItem> = turn
            .items
            .iter()
            .filter(|it| it.subagent_parent() == Some(sub_id))
            .cloned()
            .map(|mut it| {
                detach_from_parent(&mut it);
                it
            })
            .collect();
        return Some((turn.seq, task.clone(), own));
    }
    None
}

fn detach_from_parent(item: &mut TimelineItem) {
    match item {
        TimelineItem::Thinking {
            parent_tool_use_id, ..
        }
        | TimelineItem::AssistantText {
            parent_tool_use_id, ..
        }
        | TimelineItem::ToolCall {
            parent_tool_use_id, ..
        } => *parent_tool_use_id = None,
        TimelineItem::UserMessage { .. }
        | TimelineItem::Plan { .. }
        | TimelineItem::SystemNotice { .. } => {}
    }
}

/// 子代理自己最后一段正文（判断回答是否已经在时间线里出现过）。
pub fn last_own_prose(own: &[TimelineItem]) -> Option<&str> {
    own.iter().rev().find_map(|it| match it {
        TimelineItem::AssistantText { markdown, .. } if !markdown.trim().is_empty() => {
            Some(markdown.as_str())
        }
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_session::model::{AgentDriverKind, AgentSessionId, AgentTurn, ToolCallMeta};
    use std::path::PathBuf;

    fn task(id: &str, state: BackgroundTaskState) -> BackgroundTask {
        BackgroundTask {
            task_id: id.into(),
            kind: BackgroundTaskKind::Command,
            description: format!("run {id}"),
            state,
            started_at_ms: 10,
            ..Default::default()
        }
    }

    #[test]
    fn 任务种类按_claude_task_type_分_子代理类不进任务表() {
        assert_eq!(
            BackgroundTaskKind::from_claude_task_type("local_agent"),
            None
        );
        assert_eq!(BackgroundTaskKind::from_claude_task_type("teammate"), None);
        assert_eq!(
            BackgroundTaskKind::from_claude_task_type("local_bash"),
            Some(BackgroundTaskKind::Command)
        );
        assert_eq!(
            BackgroundTaskKind::from_claude_task_type("monitor"),
            Some(BackgroundTaskKind::Monitor)
        );
        assert_eq!(
            BackgroundTaskKind::from_claude_task_type("local_workflow"),
            Some(BackgroundTaskKind::Workflow)
        );
        assert_eq!(
            BackgroundTaskKind::from_claude_task_type("weird"),
            Some(BackgroundTaskKind::Other)
        );
        assert_eq!(
            BackgroundTaskState::from_claude_status("killed"),
            BackgroundTaskState::Stopped
        );
        assert_eq!(
            BackgroundTaskState::from_claude_status("error"),
            BackgroundTaskState::Failed
        );
        assert_eq!(
            BackgroundTaskState::from_claude_status("completed"),
            BackgroundTaskState::Completed
        );
        assert_eq!(
            BackgroundTaskState::from_claude_status("running"),
            BackgroundTaskState::Running
        );
    }

    #[test]
    fn 任务表按_task_id_合并_结束后不被迟到的运行中拉回() {
        let mut tasks = Vec::new();
        assert!(upsert_background_task(
            &mut tasks,
            task("a", BackgroundTaskState::Running)
        ));
        // 只带状态的更新不抹掉已有说明
        let done = BackgroundTask {
            task_id: "a".into(),
            state: BackgroundTaskState::Completed,
            ended_at_ms: Some(99),
            summary: Some("ok".into()),
            ..Default::default()
        };
        assert!(upsert_background_task(&mut tasks, done));
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].description, "run a");
        assert_eq!(tasks[0].state, BackgroundTaskState::Completed);
        assert_eq!(tasks[0].ended_at_ms, Some(99));
        assert_eq!(tasks[0].summary.as_deref(), Some("ok"));
        // 迟到的运行中不改状态，也不算变化
        assert!(!upsert_background_task(
            &mut tasks,
            BackgroundTask {
                task_id: "a".into(),
                ..Default::default()
            }
        ));
        assert_eq!(tasks[0].state, BackgroundTaskState::Completed);
        // 进程退出：在跑的记已停止
        tasks.push(task("b", BackgroundTaskState::Running));
        assert!(stop_running_background_tasks(&mut tasks));
        assert_eq!(tasks[1].state, BackgroundTaskState::Stopped);
        assert!(!stop_running_background_tasks(&mut tasks));
    }

    fn sub_call(id: &str, status: ToolStatus, task_id: Option<&str>, started: i64) -> TimelineItem {
        TimelineItem::ToolCall {
            id: id.into(),
            category: ToolCategory::Subagent,
            name: "Task".into(),
            summary: format!("Explore {id}"),
            input_json: r#"{"prompt":"  look around  ","description":"d"}"#.into(),
            output_text: String::new(),
            file_diff: None,
            status,
            exit_code: None,
            duration_ms: None,
            started_at_ms: Some(started),
            parent_tool_use_id: None,
            meta: ToolCallMeta {
                subagent: crate::agent_session::model::SubagentMeta {
                    role: Some("Explore".into()),
                    task_id: task_id.map(String::from),
                    ..Default::default()
                },
                ..Default::default()
            },
        }
    }

    fn state_with(items: Vec<TimelineItem>) -> AgentThreadState {
        let mut st = AgentThreadState::new(
            AgentSessionId("t".into()),
            "p".into(),
            AgentDriverKind::ClaudeStream,
            PathBuf::from("/w"),
            None,
            0,
        );
        st.turns.push(AgentTurn {
            seq: 1,
            items,
            ..Default::default()
        });
        st
    }

    #[test]
    fn 名册_在跑的子代理在前_后台任务在后_计数与全部停止() {
        let mut st = state_with(vec![
            sub_call("done", ToolStatus::Completed, Some("t0"), 1),
            sub_call("late", ToolStatus::Running, Some("t2"), 30),
            sub_call("early", ToolStatus::WaitingApproval, None, 20),
        ]);
        st.background_tasks = vec![
            task("old", BackgroundTaskState::Failed),
            BackgroundTask {
                started_at_ms: 50,
                ..task("bash", BackgroundTaskState::Running)
            },
        ];
        let roster = collect_roster(&st);
        let ids: Vec<&str> = roster.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["early", "late", "bash", "old"],
            "已结束的子代理不进名册"
        );
        assert_eq!(roster[0].state, RosterState::NeedsYou);
        assert_eq!(roster[0].subagent_id.as_deref(), Some("early"));
        assert_eq!(roster[1].role.as_deref(), Some("Explore"));
        assert_eq!(roster[3].stop_task_id, None, "结束的后台任务不能停");
        let summary = roster_summary(&roster);
        assert_eq!(
            summary,
            RosterSummary {
                subagents: 2,
                commands: 2,
                running: 2,
                needs_you: 1,
                failed: 1
            }
        );
        assert_eq!(
            roster_stop_all_ids(&roster),
            vec!["t2".to_string(), "bash".to_string()]
        );
    }

    #[test]
    fn 归并_任务帧进表_新回合清掉已结束的_进程退出记已停止() {
        use crate::agent_session::model::DriverEvent;
        use crate::agent_session::reducer::reduce_event;
        let mut st = state_with(Vec::new());
        let fx = reduce_event(
            &mut st,
            DriverEvent::BackgroundTaskUpdated(task("a", BackgroundTaskState::Running)),
        );
        assert!(fx.content_changed);
        reduce_event(
            &mut st,
            DriverEvent::BackgroundTaskUpdated(task("b", BackgroundTaskState::Completed)),
        );
        assert_eq!(st.background_tasks.len(), 2);
        reduce_event(
            &mut st,
            DriverEvent::TurnStarted {
                turn_id: "t2".into(),
                user_submission: None,
                now_ms: 5,
            },
        );
        let ids: Vec<&str> = st
            .background_tasks
            .iter()
            .map(|t| t.task_id.as_str())
            .collect();
        assert_eq!(ids, vec!["a"], "已结束的到此为止，还在跑的留着");
        reduce_event(
            &mut st,
            DriverEvent::ProcessExited {
                graceful: true,
                exit_code: None,
                stderr_tail: None,
            },
        );
        assert_eq!(st.background_tasks[0].state, BackgroundTaskState::Stopped);
    }

    #[test]
    fn sheet_高度_八成_不低于320_小窗格铺满() {
        assert_eq!(subagent_sheet_height_px(300.0), 300.0);
        assert_eq!(subagent_sheet_height_px(399.0), 399.0);
        assert_eq!(subagent_sheet_height_px(400.0), 320.0);
        assert_eq!(subagent_sheet_height_px(1000.0), 800.0);
    }

    #[test]
    fn 子代理_prompt_与结尾() {
        assert_eq!(
            subagent_prompt(r#"{"prompt":"  find it  "}"#).as_deref(),
            Some("find it")
        );
        assert_eq!(subagent_prompt(r#"{"prompt":"   "}"#), None);
        assert_eq!(subagent_prompt("not json"), None);

        let framed = "[Subagent hand-back] done\n  Found  the\n  bug.\nagentId: x";
        assert_eq!(
            subagent_ending(ToolStatus::Completed, framed, None, true),
            Some(SubagentEnding::Reply("Found  the\nbug.".into()))
        );
        // 时间线里最后一段正文已经说过（空白归一后开头一致）：不重复
        assert_eq!(
            subagent_ending(
                ToolStatus::Completed,
                framed,
                Some("Found the bug. More."),
                true
            ),
            None
        );
        assert_eq!(
            subagent_ending(ToolStatus::Completed, "", None, true),
            Some(SubagentEnding::Aside(SubagentAside::NoReply))
        );
        assert_eq!(
            subagent_ending(ToolStatus::Failed, "boom", None, true),
            Some(SubagentEnding::Error("boom".into()))
        );
        assert_eq!(
            subagent_ending(ToolStatus::Interrupted, "", None, true),
            Some(SubagentEnding::Aside(SubagentAside::Stopped))
        );
        assert_eq!(
            subagent_ending(ToolStatus::Running, "", None, false),
            Some(SubagentEnding::Aside(SubagentAside::NoSteps))
        );
        assert_eq!(subagent_ending(ToolStatus::Running, "", None, true), None);
    }

    #[test]
    fn 子代理自己的条目_摘掉归属_嵌套的保留() {
        let child = |id: &str, parent: &str| TimelineItem::AssistantText {
            id: id.into(),
            markdown: format!("text {id}"),
            finished: true,
            parent_tool_use_id: Some(parent.into()),
        };
        let st = state_with(vec![
            sub_call("s1", ToolStatus::Running, None, 1),
            child("a", "s1"),
            child("b", "other"),
            child("c", "s1"),
        ]);
        let (seq, task, own) = subagent_own_items(&st, "s1").unwrap();
        assert_eq!(seq, 1);
        assert!(matches!(task, TimelineItem::ToolCall { ref id, .. } if id == "s1"));
        assert_eq!(own.len(), 2);
        assert!(own.iter().all(|it| it.subagent_parent().is_none()));
        assert_eq!(last_own_prose(&own), Some("text c"));
        assert!(subagent_own_items(&st, "nope").is_none());
        assert_eq!(all_subagents(&st).len(), 1);
    }
}
