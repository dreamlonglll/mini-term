//! Codex 会话目标的协议调用（R5#7，orca `codex-structured-thread-goal.ts` /
//! `codex-structured-goal-stop.ts`）。
//!
//! - 设定：`thread/goal/set {objective, status: active}`；替换已有目标先 `thread/goal/clear`
//!   （重置目标身份与用量）。设定一个在跑的目标会让 Codex 自己开回合干活，不需要 `turn/start`。
//! - 暂停 / 恢复：`thread/goal/set {status}`；清除：`thread/goal/clear`（回包 `cleared: false`
//!   说明本来就没有目标）。
//! - Stop：先把在跑的目标暂停，否则打断当前回合后 Codex 马上又开下一回合。
//!
//! 与 orca 的差异：orca 在开始干活的改动前先把输入框选的模型 / effort 装到线程上
//! （`appliedSettings.install`）；这里只装权限档（`CodexServerPool::sync_thread_permissions`，
//! 由 manager 在设定 / 恢复目标前调），模型与强度沿用上一回合 `turn/start` 带过去的设置。

use std::path::Path;

use anyhow::{Result, anyhow};
use mt_app_core::agent_session::{
    GoalChange, GoalStatusChange, ThreadGoal, parse_codex_thread_goal,
};
use serde_json::{Value, json};

use super::CodexServerPool;

/// 一次目标改动要发的请求序列（orca `codexThreadGoalRequests`）。
pub(crate) fn codex_thread_goal_requests(
    thread_id: &str,
    change: &GoalChange,
    replaces_goal: bool,
) -> Vec<(&'static str, Value)> {
    let clear = (
        "thread/goal/clear",
        json!({ "threadId": thread_id, "origin": "user" }),
    );
    match change {
        GoalChange::Clear => vec![clear],
        GoalChange::Status(status) => vec![(
            "thread/goal/set",
            json!({
                "threadId": thread_id,
                "origin": "user",
                "status": match status {
                    GoalStatusChange::Resume => "active",
                    GoalStatusChange::Pause => "paused",
                },
            }),
        )],
        GoalChange::Set(objective) => {
            let mut requests = Vec::with_capacity(2);
            if replaces_goal {
                requests.push(clear);
            }
            requests.push((
                "thread/goal/set",
                json!({
                    "threadId": thread_id,
                    "origin": "user",
                    "objective": objective,
                    "status": "active",
                }),
            ));
            requests
        }
    }
}

/// 改动成功后的目标快照：`Some(Some(goal))` = 回包带了目标，`Some(None)` = 清掉了，
/// `None` = 回包没说（等 `thread/goal/updated` 通知）。
pub type GoalSnapshot = Option<Option<ThreadGoal>>;

impl CodexServerPool {
    /// 改会话目标。失败时返回给用户看的原因（Codex 说「goals feature is disabled」等原样带上）。
    pub async fn change_thread_goal(
        &self,
        cwd: &Path,
        thread_id: &str,
        change: &GoalChange,
        replaces_goal: bool,
    ) -> Result<GoalSnapshot> {
        let proc_arc = self.ensure_process(cwd).await?;
        let mut cleared = false;
        let mut snapshot: GoalSnapshot = None;
        for (method, params) in codex_thread_goal_requests(thread_id, change, replaces_goal) {
            match proc_arc.request(method, params).await {
                Ok(res) => {
                    if method == "thread/goal/clear" {
                        // 单独的清除会说本来有没有目标；Codex 在没有目标时别的什么也不说
                        if matches!(change, GoalChange::Clear)
                            && res.get("cleared").and_then(Value::as_bool) == Some(false)
                        {
                            return Err(anyhow!(mt_i18n::t("agentSession", "goalNoGoal")));
                        }
                        cleared = true;
                        snapshot = Some(None);
                    } else if let Some(goal) = res.get("goal").and_then(parse_codex_thread_goal) {
                        snapshot = Some(Some(goal));
                    }
                }
                Err(err) if cleared => {
                    return Err(anyhow!(
                        "{}: {err:#}",
                        mt_i18n::t("agentSession", "goalReplaceFailed")
                    ));
                }
                Err(err) => return Err(err),
            }
        }
        Ok(snapshot)
    }

    /// Stop 之前把在跑的目标暂停（读不到目标 / 没开目标功能时什么也不做）。返回是否暂停了。
    pub async fn pause_active_goal(
        &self,
        cwd: &Path,
        thread_id: &str,
    ) -> Result<Option<ThreadGoal>> {
        let proc_arc = self.ensure_process(cwd).await?;
        let read = proc_arc
            .request("thread/goal/get", json!({ "threadId": thread_id }))
            .await?;
        let active = read
            .get("goal")
            .and_then(|g| g.get("status"))
            .and_then(Value::as_str)
            == Some("active");
        if !active {
            return Ok(None);
        }
        let res = proc_arc
            .request(
                "thread/goal/set",
                json!({ "threadId": thread_id, "status": "paused", "origin": "user" }),
            )
            .await?;
        Ok(res.get("goal").and_then(parse_codex_thread_goal))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_app_core::agent_session::{DriverEvent, ThreadGoalStatus};

    #[test]
    fn 目标通知转成目标快照() {
        let started = parking_lot::Mutex::new(std::collections::HashMap::new());
        let (tid, events) = super::super::parse_notification(
            "thread/goal/updated",
            &json!({
                "threadId": "thr",
                "goal": { "threadId": "thr", "objective": "全绿", "status": "budgetLimited",
                          "tokenBudget": 1000, "tokensUsed": 1000, "timeUsedSeconds": 9,
                          "createdAt": 1, "updatedAt": 2 }
            }),
            &started,
        )
        .unwrap();
        assert_eq!(tid, "thr");
        let DriverEvent::ThreadGoalUpdated { goal: Some(goal) } = &events[0] else {
            panic!("{events:?}");
        };
        assert_eq!(goal.status, ThreadGoalStatus::BudgetLimited);
        assert_eq!(goal.token_budget, Some(1000));
        let (_, events) = super::super::parse_notification(
            "thread/goal/cleared",
            &json!({ "threadId": "thr" }),
            &started,
        )
        .unwrap();
        assert_eq!(events, vec![DriverEvent::ThreadGoalUpdated { goal: None }]);
        // 更新的 Codex 报了不认识的状态：整条忽略，不当成清掉
        assert!(
            super::super::parse_notification(
                "thread/goal/updated",
                &json!({ "threadId": "thr", "goal": { "objective": "x", "status": "someday" } }),
                &started,
            )
            .is_none()
        );
    }

    #[test]
    fn 目标改动的请求序列() {
        let methods = |change: GoalChange, replaces: bool| -> Vec<(&'static str, Value)> {
            codex_thread_goal_requests("thr", &change, replaces)
        };
        let set = methods(GoalChange::Set("全绿".into()), false);
        assert_eq!(set.len(), 1);
        assert_eq!(set[0].0, "thread/goal/set");
        assert_eq!(set[0].1["objective"], "全绿");
        assert_eq!(set[0].1["status"], "active");
        assert_eq!(set[0].1["origin"], "user");
        // 替换已有目标：先清再设，重置目标身份与用量
        let replace = methods(GoalChange::Set("新的".into()), true);
        assert_eq!(
            replace.iter().map(|(m, _)| *m).collect::<Vec<_>>(),
            ["thread/goal/clear", "thread/goal/set"]
        );
        let pause = methods(GoalChange::Status(GoalStatusChange::Pause), true);
        assert_eq!(pause.len(), 1, "状态切换不清目标");
        assert_eq!(pause[0].1["status"], "paused");
        assert!(pause[0].1.get("objective").is_none());
        let resume = methods(GoalChange::Status(GoalStatusChange::Resume), false);
        assert_eq!(resume[0].1["status"], "active");
        let clear = methods(GoalChange::Clear, false);
        assert_eq!(clear[0].0, "thread/goal/clear");
        assert_eq!(clear[0].1["threadId"], "thr");
    }
}
