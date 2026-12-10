//! 会话目标（Goal，R5#7 / R1#45，对齐 orca `agent-session-thread-goal.ts` 一族）。
//!
//! 两家 CLI 的口径不同：
//! - **Codex**（宿主管目标）：app-server 的 `thread/goal/updated` / `thread/goal/cleared` 通知报目标
//!   快照，宿主用 `thread/goal/set` / `thread/goal/clear` 设定、暂停、恢复、清除；目标在跑时
//!   Codex 自己一回合接一回合地推进。
//! - **Claude Code**（agent 自己的 `/goal`）：stream-json 里只有 CLI 合成的回复（`model:
//!   "<synthetic>"` 的「Goal set: …」「Goal active: … (N turns)」「Goal cleared…」「No goal set…」），
//!   完成要推断：一个干净结束、模型确实干了活的回合 = 目标的 Stop hook 放行了。目标检查（Stop hook
//!   反馈「Stop hook feedback:\n[目标]: 理由」）记成检查次数与最近一次检查。清除靠发 `/goal clear`，
//!   没有暂停。
//! - **Antigravity**：ACP 没有目标事件，只有输入框的 Goal 模式（发 `/goal 目标`），不出横幅。

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::model::AgentDriverKind;

/// 目标状态（Codex `ThreadGoalStatus`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ThreadGoalStatus {
    Active,
    Paused,
    Blocked,
    UsageLimited,
    BudgetLimited,
    Complete,
}

impl ThreadGoalStatus {
    pub fn from_wire(raw: &str) -> Option<Self> {
        Some(match raw {
            "active" => Self::Active,
            "paused" => Self::Paused,
            "blocked" => Self::Blocked,
            "usageLimited" => Self::UsageLimited,
            "budgetLimited" => Self::BudgetLimited,
            "complete" => Self::Complete,
            _ => return None,
        })
    }
}

/// 一个会话目标（时间戳是毫秒；计数以 `updated_at_ms` 为准，运行中的回合另算）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadGoal {
    pub objective: String,
    pub status: ThreadGoalStatus,
    #[serde(default)]
    pub token_budget: Option<u64>,
    #[serde(default)]
    pub tokens_used: u64,
    #[serde(default)]
    pub time_used_seconds: u64,
    #[serde(default)]
    pub created_at_ms: i64,
    #[serde(default)]
    pub updated_at_ms: i64,
    /// 目标检查次数（Claude 的 Stop hook 反馈；只给横幅用，不是 CLI 的数据）。
    #[serde(default, skip_serializing_if = "is_zero")]
    pub checks: u32,
    /// 最近一次检查的理由（横幅展开后的「Last goal check」）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_check: Option<String>,
    /// 本回合攒下的检查次数：回合收尾 / 目标换掉时收成时间线里的一行汇总（orca
    /// `NativeChatGoalRows`），然后清零。不落盘。
    #[serde(skip)]
    pub turn_checks: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl ThreadGoal {
    /// 新设的目标（Claude 的合成回复没有计数，从零起）。
    pub fn new_active(objective: impl Into<String>, now_ms: i64) -> Self {
        Self {
            objective: objective.into(),
            status: ThreadGoalStatus::Active,
            token_budget: None,
            tokens_used: 0,
            time_used_seconds: 0,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            checks: 0,
            last_check: None,
            turn_checks: 0,
        }
    }

    /// 还在进行中的目标（读者要一直看得到它）。
    pub fn is_open(&self) -> bool {
        self.status != ThreadGoalStatus::Complete
    }
}

/// 横幅上的粗体状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoalStatusLabel {
    /// 「Pursuing goal」：目标在跑且有回合在跑。
    Pursuing,
    /// 「Goal set」：目标在跑、回合之间。
    Set,
    Paused,
    Blocked,
    /// 「Goal limited」：额度或 token 预算用尽。
    Limited,
}

/// 横幅的状态文案；完成的目标不出横幅（`None`）。
pub fn goal_status_label(status: ThreadGoalStatus, working: bool) -> Option<GoalStatusLabel> {
    Some(match status {
        ThreadGoalStatus::Active if working => GoalStatusLabel::Pursuing,
        ThreadGoalStatus::Active => GoalStatusLabel::Set,
        ThreadGoalStatus::Paused => GoalStatusLabel::Paused,
        ThreadGoalStatus::Blocked => GoalStatusLabel::Blocked,
        ThreadGoalStatus::UsageLimited | ThreadGoalStatus::BudgetLimited => {
            GoalStatusLabel::Limited
        }
        ThreadGoalStatus::Complete => return None,
    })
}

/// 横幅提供的状态切换。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoalStatusChange {
    /// 恢复（▶ Resume goal）。
    Resume,
    /// 暂停（⏸ Pause goal）。
    Pause,
}

/// 暂停 / 卡住 / 额度受限的能恢复；完成或 token 预算用完的只能清除或换一个。
pub fn goal_status_change(status: ThreadGoalStatus) -> Option<GoalStatusChange> {
    match status {
        ThreadGoalStatus::Active => Some(GoalStatusChange::Pause),
        ThreadGoalStatus::Paused | ThreadGoalStatus::Blocked | ThreadGoalStatus::UsageLimited => {
            Some(GoalStatusChange::Resume)
        }
        ThreadGoalStatus::BudgetLimited | ThreadGoalStatus::Complete => None,
    }
}

/// 横幅实际给出的切换：agent 自己管的目标（Claude `/goal`）只在 agent 的 `/goal` 能恢复时给恢复。
pub fn goal_offered_status_change(
    status: ThreadGoalStatus,
    host_changes: bool,
    agent_resumes: bool,
) -> Option<GoalStatusChange> {
    let change = goal_status_change(status)?;
    (host_changes || (agent_resumes && change == GoalStatusChange::Resume)).then_some(change)
}

/// 宿主能直接改目标（设定 / 暂停 / 恢复 / 清除走协议）的驱动：只有 Codex。
pub fn goal_host_changes(driver: AgentDriverKind) -> bool {
    driver == AgentDriverKind::CodexAppServer
}

/// 输入框能进 Goal 模式的驱动：Codex（宿主设定）、Claude 与 Antigravity（发 agent 自己的 `/goal`）。
pub fn goal_mode_supported(driver: AgentDriverKind) -> bool {
    matches!(
        driver,
        AgentDriverKind::CodexAppServer | AgentDriverKind::ClaudeStream | AgentDriverKind::AgyAcp
    )
}

/// 对目标的一次改动。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoalChange {
    /// 设定（或替换成）一个新目标。
    Set(String),
    Status(GoalStatusChange),
    Clear,
}

/// agent 自己管的目标要改，发给 agent 的那条消息；agent 的 `/goal` 没有这种命令时为 `None`。
pub fn agent_owned_goal_command(change: &GoalChange, agent_resumes: bool) -> Option<String> {
    match change {
        GoalChange::Clear => Some("/goal clear".to_string()),
        GoalChange::Status(GoalStatusChange::Resume) if agent_resumes => {
            Some("/goal resume".to_string())
        }
        GoalChange::Set(objective) => Some(format!("/goal {objective}")),
        GoalChange::Status(_) => None,
    }
}

/// 只在回合在跑、目标在跑时累加：从 `updated_at` 与回合开始中较晚的那一刻算起。
pub fn goal_elapsed_seconds(
    goal: &ThreadGoal,
    now_ms: i64,
    running_turn_started_ms: Option<i64>,
) -> u64 {
    let reported = goal.time_used_seconds;
    let Some(turn_start) = running_turn_started_ms else {
        return reported;
    };
    if goal.status != ThreadGoalStatus::Active {
        return reported;
    }
    let since = goal.updated_at_ms.max(turn_start);
    reported + ((now_ms - since).max(0) / 1000) as u64
}

/// 「12s」「1m 3s」「2h 5m」。
pub fn format_goal_elapsed(total_seconds: u64) -> String {
    let hours = total_seconds / 3600;
    let minutes = (total_seconds % 3600) / 60;
    if hours > 0 {
        format!("{hours}h {minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m {}s", total_seconds % 60)
    } else {
        format!("{total_seconds}s")
    }
}

/// Goal 模式下的草稿 → 目标：可选的 `/goal` 前缀去掉，不当作目标正文。
pub fn goal_objective_from_draft(text: &str) -> String {
    let trimmed = text.trim();
    match strip_goal_prefix(trimmed) {
        Some(rest) => rest.trim().to_string(),
        None => trimmed.to_string(),
    }
}

/// 整条草稿就是一个光秃秃的 `/goal`（大小写不敏感）。
pub fn is_bare_goal_command(text: &str) -> bool {
    strip_goal_prefix(text.trim()).is_some_and(|rest| rest.trim().is_empty())
}

/// `/goal` 后面跟空白或结尾时返回剩下的部分。
fn strip_goal_prefix(text: &str) -> Option<&str> {
    let head = text.get(..5)?;
    if !head.eq_ignore_ascii_case("/goal") {
        return None;
    }
    let rest = &text[5..];
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then_some(rest)
}

/// Claude 合成回复里的目标报告。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClaudeGoalReport {
    Set(String),
    Cleared,
}

/// 读 Claude `/goal` 的合成回复（「Goal set: X」「Goal active: X (N turns)」「Goal cleared…」
/// 「No goal set…」）；别的合成回复（报错、中断）返回 `None`。
pub fn parse_claude_goal_report(text: &str) -> Option<ClaudeGoalReport> {
    let text = text.trim();
    if let Some(objective) = text.strip_prefix("Goal set: ") {
        let objective = objective.trim();
        return (!objective.is_empty()).then(|| ClaudeGoalReport::Set(objective.to_string()));
    }
    // 含「Goal cleared after an unrecoverable error (…)」这种不请自来的回复
    if text.starts_with("Goal cleared") || text.starts_with("No goal set") {
        return Some(ClaudeGoalReport::Cleared);
    }
    let rest = text.strip_prefix("Goal active: ")?;
    // `X (not yet evaluated)` / `X (1 turn)` / `X (12 turns)`
    let open = rest.rfind(" (")?;
    let tail = rest[open + 2..].strip_suffix(')')?;
    let counted = tail == "not yet evaluated"
        || tail
            .strip_suffix(" turns")
            .or_else(|| tail.strip_suffix(" turn"))
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    let objective = rest[..open].trim();
    (counted && !objective.is_empty()).then(|| ClaudeGoalReport::Set(objective.to_string()))
}

/// Claude 截断过长目标时的写法（orca 照 CLI：500 个 UTF-16 码元 + `… [+N chars]`）。
fn shortened_objective_label(objective: &str) -> Option<String> {
    const LIMIT: usize = 500;
    let mut units = 0usize;
    let mut cut = objective.len();
    for (idx, ch) in objective.char_indices() {
        if units + ch.len_utf16() > LIMIT {
            cut = idx;
            break;
        }
        units += ch.len_utf16();
    }
    if cut >= objective.len() {
        return None;
    }
    let remaining: usize = objective[cut..].chars().map(char::len_utf16).sum();
    Some(format!("{}… [+{remaining} chars]", &objective[..cut]))
}

/// 目标自己的 Stop hook 检查（「Stop hook feedback:\n[目标]: 理由」）：返回理由；不是本目标的
/// 检查（别的 hook、多条 hook 拼在一起）返回 `None`。
pub fn parse_claude_goal_check(text: &str, objective: &str) -> Option<String> {
    let mut labels = vec![objective.to_string()];
    labels.extend(shortened_objective_label(objective));
    let reason = labels.iter().find_map(|label| {
        let prefix = format!("Stop hook feedback:\n[{label}]: ");
        text.strip_prefix(prefix.as_str())
    })?;
    let reason = reason.trim();
    // 再出现一段「\n[…]: 」说明是好几个 hook 的反馈拼在一起，不算本目标的检查
    let multiple = reason
        .split('\n')
        .skip(1)
        .any(|line| line.starts_with('[') && line.find("]: ").is_some_and(|i| i > 1));
    (!multiple).then(|| reason.to_string())
}

/// 把检查理由去掉「Stop hook feedback: 」前缀（旧格式的单行写法）。
pub fn goal_check_display(reason: &str) -> &str {
    reason
        .strip_prefix("Stop hook feedback: ")
        .unwrap_or(reason)
}

/// Codex `thread/goal/updated` 的 `goal` 对象（`createdAt` / `updatedAt` 是秒）。
pub fn parse_codex_thread_goal(goal: &Value) -> Option<ThreadGoal> {
    let objective = goal.get("objective")?.as_str()?.trim().to_string();
    let status = ThreadGoalStatus::from_wire(goal.get("status")?.as_str()?)?;
    let num = |key: &str| goal.get(key).and_then(Value::as_u64);
    let secs_to_ms = |key: &str| {
        goal.get(key)
            .and_then(Value::as_i64)
            .map_or(0, |s| s.saturating_mul(1000))
    };
    Some(ThreadGoal {
        objective,
        status,
        token_budget: num("tokenBudget"),
        tokens_used: num("tokensUsed").unwrap_or(0),
        time_used_seconds: num("timeUsedSeconds").unwrap_or(0),
        created_at_ms: secs_to_ms("createdAt"),
        updated_at_ms: secs_to_ms("updatedAt"),
        checks: 0,
        last_check: None,
        turn_checks: 0,
    })
}

/// 时间线里的检查汇总行（orca `goal-check-summary`：「N goal checks」+ 最近一次理由）。
pub fn goal_check_summary_text(count: u32) -> String {
    if count == 1 {
        "1 goal check".to_string()
    } else {
        format!("{count} goal checks")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn 状态文案_运行中是_pursuing_完成不出横幅() {
        use GoalStatusLabel::*;
        assert_eq!(
            goal_status_label(ThreadGoalStatus::Active, true),
            Some(Pursuing)
        );
        assert_eq!(
            goal_status_label(ThreadGoalStatus::Active, false),
            Some(Set)
        );
        assert_eq!(
            goal_status_label(ThreadGoalStatus::Paused, true),
            Some(Paused)
        );
        assert_eq!(
            goal_status_label(ThreadGoalStatus::Blocked, false),
            Some(Blocked)
        );
        assert_eq!(
            goal_status_label(ThreadGoalStatus::UsageLimited, false),
            Some(Limited)
        );
        assert_eq!(
            goal_status_label(ThreadGoalStatus::BudgetLimited, false),
            Some(Limited)
        );
        assert_eq!(goal_status_label(ThreadGoalStatus::Complete, true), None);
    }

    #[test]
    fn 状态切换_宿主管的才能暂停() {
        use GoalStatusChange::*;
        assert_eq!(
            goal_offered_status_change(ThreadGoalStatus::Active, true, false),
            Some(Pause)
        );
        assert_eq!(
            goal_offered_status_change(ThreadGoalStatus::Paused, true, false),
            Some(Resume)
        );
        assert_eq!(
            goal_offered_status_change(ThreadGoalStatus::BudgetLimited, true, false),
            None
        );
        // agent 自己的 /goal：没有暂停；能恢复的 agent 才给恢复
        assert_eq!(
            goal_offered_status_change(ThreadGoalStatus::Active, false, true),
            None
        );
        assert_eq!(
            goal_offered_status_change(ThreadGoalStatus::Paused, false, true),
            Some(Resume)
        );
        assert_eq!(
            goal_offered_status_change(ThreadGoalStatus::Paused, false, false),
            None
        );
    }

    #[test]
    fn 用时只在回合在跑时累加() {
        let mut goal = ThreadGoal::new_active("x", 10_000);
        goal.time_used_seconds = 5;
        assert_eq!(goal_elapsed_seconds(&goal, 70_000, None), 5, "没有回合在跑");
        // 回合 20s 开始，现在 70s：从较晚的回合开始算 50s
        assert_eq!(goal_elapsed_seconds(&goal, 70_000, Some(20_000)), 55);
        // 回合早于 updated_at：从 updated_at 算
        assert_eq!(goal_elapsed_seconds(&goal, 70_000, Some(1_000)), 65);
        goal.status = ThreadGoalStatus::Paused;
        assert_eq!(
            goal_elapsed_seconds(&goal, 70_000, Some(20_000)),
            5,
            "暂停的不累加"
        );
        assert_eq!(format_goal_elapsed(12), "12s");
        assert_eq!(format_goal_elapsed(63), "1m 3s");
        assert_eq!(format_goal_elapsed(7_500), "2h 5m");
    }

    #[test]
    fn goal_模式的草稿去掉_goal_前缀() {
        assert_eq!(goal_objective_from_draft("  让测试全绿  "), "让测试全绿");
        assert_eq!(
            goal_objective_from_draft("/goal 修完所有 lint"),
            "修完所有 lint"
        );
        assert_eq!(
            goal_objective_from_draft("/GOAL\n第一行\n第二行"),
            "第一行\n第二行"
        );
        assert_eq!(
            goal_objective_from_draft("/goalkeeper 不是命令"),
            "/goalkeeper 不是命令"
        );
        assert!(is_bare_goal_command(" /goal "));
        assert!(is_bare_goal_command("/Goal"));
        assert!(!is_bare_goal_command("/goal x"));
        assert!(!is_bare_goal_command("/goals"));
    }

    #[test]
    fn agent_自己管的目标改动走命令() {
        assert_eq!(
            agent_owned_goal_command(&GoalChange::Clear, false).as_deref(),
            Some("/goal clear")
        );
        assert_eq!(
            agent_owned_goal_command(&GoalChange::Set("全绿".into()), false).as_deref(),
            Some("/goal 全绿")
        );
        assert_eq!(
            agent_owned_goal_command(&GoalChange::Status(GoalStatusChange::Resume), false),
            None
        );
        assert_eq!(
            agent_owned_goal_command(&GoalChange::Status(GoalStatusChange::Resume), true)
                .as_deref(),
            Some("/goal resume")
        );
        assert_eq!(
            agent_owned_goal_command(&GoalChange::Status(GoalStatusChange::Pause), true),
            None
        );
    }

    #[test]
    fn 读_claude_的合成目标回复() {
        assert_eq!(
            parse_claude_goal_report("Goal set: 让 CI 全绿"),
            Some(ClaudeGoalReport::Set("让 CI 全绿".into()))
        );
        assert_eq!(
            parse_claude_goal_report("Goal active: ship it (not yet evaluated)"),
            Some(ClaudeGoalReport::Set("ship it".into()))
        );
        assert_eq!(
            parse_claude_goal_report("Goal active: a (b) c (3 turns)"),
            Some(ClaudeGoalReport::Set("a (b) c".into()))
        );
        assert_eq!(
            parse_claude_goal_report("Goal active: x (1 turn)"),
            Some(ClaudeGoalReport::Set("x".into()))
        );
        assert_eq!(parse_claude_goal_report("Goal active: x (soon)"), None);
        assert_eq!(
            parse_claude_goal_report("Goal cleared: x"),
            Some(ClaudeGoalReport::Cleared)
        );
        assert_eq!(
            parse_claude_goal_report("Goal cleared after an unrecoverable error (Goal paused)"),
            Some(ClaudeGoalReport::Cleared)
        );
        assert_eq!(
            parse_claude_goal_report("No goal set. Usage: `/goal <condition>`"),
            Some(ClaudeGoalReport::Cleared)
        );
        assert_eq!(parse_claude_goal_report("Goal set: "), None);
        assert_eq!(parse_claude_goal_report("API Error: 500"), None);
    }

    #[test]
    fn 读目标的_stop_hook_检查() {
        assert_eq!(
            parse_claude_goal_check(
                "Stop hook feedback:\n[ship it]: tests still fail",
                "ship it"
            ),
            Some("tests still fail".into())
        );
        assert_eq!(
            parse_claude_goal_check("Stop hook feedback:\n[other]: nope", "ship it"),
            None,
            "别的目标 / 别的 hook"
        );
        assert_eq!(
            parse_claude_goal_check("Stop hook feedback:\n[ship it]: a\n[lint]: b", "ship it"),
            None,
            "好几个 hook 拼在一起"
        );
        // 过长的目标按 CLI 的截断写法认
        let long: String = "目".repeat(600);
        let label = format!("{}… [+100 chars]", "目".repeat(500));
        assert_eq!(
            parse_claude_goal_check(&format!("Stop hook feedback:\n[{label}]: 还差"), &long),
            Some("还差".into())
        );
    }

    #[test]
    fn 读_codex_目标通知() {
        let goal = parse_codex_thread_goal(&json!({
            "threadId": "t", "objective": "Inspect samples", "status": "paused",
            "tokenBudget": null, "tokensUsed": 12, "timeUsedSeconds": 30,
            "createdAt": 1792823727, "updatedAt": 1792823728
        }))
        .unwrap();
        assert_eq!(goal.objective, "Inspect samples");
        assert_eq!(goal.status, ThreadGoalStatus::Paused);
        assert_eq!(goal.token_budget, None);
        assert_eq!(goal.tokens_used, 12);
        assert_eq!(goal.time_used_seconds, 30);
        assert_eq!(goal.updated_at_ms, 1_792_823_728_000);
        assert!(parse_codex_thread_goal(&json!({ "objective": "x", "status": "weird" })).is_none());
    }

    #[test]
    fn 目标序列化往返_不认识的状态读不出() {
        let mut goal = ThreadGoal::new_active("x", 1);
        goal.checks = 2;
        goal.last_check = Some("还差一步".into());
        let raw = serde_json::to_string(&goal).unwrap();
        assert_eq!(serde_json::from_str::<ThreadGoal>(&raw).unwrap(), goal);
        assert!(
            serde_json::from_str::<ThreadGoal>(r#"{"objective":"x","status":"future"}"#).is_err()
        );
    }
}
