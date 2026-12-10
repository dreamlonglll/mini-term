//! 会话线程的「附加状态」落盘（`agent_threads.extras_json`，B4 起）。
//!
//! 放的是重启后也要留着、但没有独立列的东西：
//! - 模型 / effort 目录（重启后模型 pill 先显示友好名与 effort，不用等发一条消息重新握手）；
//! - 进入 Plan 前的权限模式（Plan 与权限是两个维度，退出 Plan 回到它）；
//! - 排队消息与暂停态（进程崩溃 / 重启不丢排队里的消息，含拒绝理由跟进）。
//!
//! 前向兼容：整段是一个 JSON 对象，**逐字段宽容解析**——某个字段读不懂（例如更新的版本写了
//! 旧版本不认识的权限模式）只丢那一个字段，其余照常还原；不认识的字段原样忽略。旧版本根本不读
//! 这一列（`SELECT` 列名是写死的），`ON CONFLICT DO UPDATE` 也不碰它。

use serde::Serialize;
use serde_json::{Map, Value};

use super::async_questions::AsyncQuestionSet;
use super::model::{AgentThreadState, EffortOption, ModelOption, PermissionMode, QueuedPrompt};
use super::thread_goal::ThreadGoal;

/// 把线程的附加状态编码成 JSON；全是缺省值时返回 `None`（列里存 NULL）。
pub fn encode_thread_extras(state: &AgentThreadState) -> Option<String> {
    let mut obj = Map::new();
    let mut put = |key: &str, value: Value| {
        obj.insert(key.to_string(), value);
    };
    if let Some(mode) = state.pre_plan_mode {
        put("prePlanMode", to_value(&mode));
    }
    if !state.available_models.is_empty() {
        put("models", to_value(&state.available_models));
    }
    if !state.available_efforts.is_empty() {
        put("efforts", to_value(&state.available_efforts));
    }
    if !state.queued_prompts.is_empty() {
        put("queued", to_value(&state.queued_prompts));
        if state.queue_paused {
            put("queuePaused", Value::Bool(true));
        }
    }
    if let Some(goal) = &state.thread_goal {
        put("threadGoal", to_value(goal));
    }
    if !state.async_questions.is_empty() {
        put("asyncQuestions", to_value(&state.async_questions));
    }
    (!obj.is_empty()).then(|| Value::Object(obj).to_string())
}

fn to_value<T: Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

/// 把 [`encode_thread_extras`] 写的 JSON 还原到刚从库里读出的线程上。读不懂的字段跳过。
///
/// 还原出来的排队消息一律置为「暂停」：重启后没有在跑的回合，不该替用户自动发出去，
/// 由用户点 Resume / 立即发送。排队 id 从最大的已用 id 之后继续数。
pub fn apply_thread_extras(state: &mut AgentThreadState, raw: Option<&str>) {
    let Some(Value::Object(obj)) = raw.and_then(|s| serde_json::from_str::<Value>(s).ok()) else {
        return;
    };
    let field = |key: &str| obj.get(key).cloned();
    if let Some(mode) =
        field("prePlanMode").and_then(|v| serde_json::from_value::<PermissionMode>(v).ok())
    {
        // 只在当前确实处于 Plan 时才有意义（退出 Plan 时会清掉）
        if state.permission_mode == PermissionMode::Plan && mode != PermissionMode::Plan {
            state.pre_plan_mode = Some(mode);
        }
    }
    if state.available_models.is_empty()
        && let Some(models) = field("models").and_then(lenient_list::<ModelOption>)
    {
        state.available_models = models;
    }
    if state.available_efforts.is_empty()
        && let Some(efforts) = field("efforts").and_then(lenient_list::<EffortOption>)
    {
        state.available_efforts = efforts;
    }
    if let Some(queued) = field("queued").and_then(lenient_list::<QueuedPrompt>)
        && !queued.is_empty()
    {
        let next = queued
            .iter()
            .map(|q| q.id)
            .max()
            .map_or(0, |m| m.wrapping_add(1));
        state.next_queue_id = state.next_queue_id.max(next);
        state.queued_prompts = queued;
        state.queue_paused = true;
    }
    // 目标状态读不懂（更新的版本写了新状态）就当没有目标，宿主重连后 Codex 会再报
    if let Some(goal) =
        field("threadGoal").and_then(|v| serde_json::from_value::<ThreadGoal>(v).ok())
    {
        state.thread_goal = Some(goal);
    }
    if let Some(sets) = field("asyncQuestions").and_then(lenient_list::<AsyncQuestionSet>) {
        state.async_questions = sets;
    }
}

/// 数组里逐项解析，读不懂的那一项丢掉（不连累其它项）。
fn lenient_list<T: serde::de::DeserializeOwned>(value: Value) -> Option<Vec<T>> {
    let Value::Array(items) = value else {
        return None;
    };
    Some(
        items
            .into_iter()
            .filter_map(|item| serde_json::from_value(item).ok())
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::agent_session::{AgentDriverKind, AgentSessionId, ComposerSubmission};

    fn state() -> AgentThreadState {
        AgentThreadState::new(
            AgentSessionId("s".into()),
            "p".into(),
            AgentDriverKind::ClaudeStream,
            PathBuf::from("."),
            None,
            0,
        )
    }

    #[test]
    fn 缺省值不写任何东西() {
        assert_eq!(encode_thread_extras(&state()), None);
    }

    #[test]
    fn 模型目录_plan前模式与排队消息往返() {
        let mut st = state();
        st.permission_mode = PermissionMode::Plan;
        st.pre_plan_mode = Some(PermissionMode::AcceptEdits);
        st.available_models = vec![ModelOption {
            id: "claude-sonnet-5-5".into(),
            label: "Sonnet 5.5".into(),
            ..Default::default()
        }];
        st.available_efforts = vec![EffortOption {
            id: "high".into(),
            label: "High".into(),
            description: None,
        }];
        st.enqueue_prompt(ComposerSubmission {
            text: "排队 A".into(),
            ..Default::default()
        });
        st.enqueue_prompt(ComposerSubmission {
            text: "排队 B".into(),
            ..Default::default()
        });
        let raw = encode_thread_extras(&st).expect("有附加状态");

        let mut restored = state();
        restored.permission_mode = PermissionMode::Plan;
        apply_thread_extras(&mut restored, Some(&raw));
        assert_eq!(restored.pre_plan_mode, Some(PermissionMode::AcceptEdits));
        assert_eq!(restored.available_models.len(), 1);
        assert_eq!(restored.available_models[0].label, "Sonnet 5.5");
        assert_eq!(restored.available_efforts[0].id, "high");
        let texts: Vec<&str> = restored
            .queued_prompts
            .iter()
            .map(|q| q.text.as_str())
            .collect();
        assert_eq!(texts, vec!["排队 A", "排队 B"]);
        assert!(
            restored.queue_paused,
            "重启后的排队一律先暂停，由用户决定何时发"
        );
        assert_eq!(restored.next_queue_id, 2, "id 从已用的最大值之后继续");
    }

    #[test]
    fn 读不懂的字段只丢自己() {
        let raw = r#"{
            "prePlanMode": "someFutureMode",
            "models": [{"id": "m1", "label": "M1"}, 42],
            "queued": "not-an-array",
            "unknownFutureField": {"x": 1}
        }"#;
        let mut st = state();
        st.permission_mode = PermissionMode::Plan;
        apply_thread_extras(&mut st, Some(raw));
        assert_eq!(st.pre_plan_mode, None);
        assert_eq!(st.available_models.len(), 1, "坏掉的那一项丢掉，其余照常");
        assert!(st.queued_prompts.is_empty());
        // 整段读不懂：什么都不动
        apply_thread_extras(&mut st, Some("not json"));
        apply_thread_extras(&mut st, None);
    }

    #[test]
    fn 会话目标往返_读不懂的状态当没有() {
        let mut st = state();
        let mut goal = ThreadGoal::new_active("让 CI 全绿", 5);
        goal.checks = 2;
        goal.last_check = Some("还差 lint".into());
        st.thread_goal = Some(goal.clone());
        let raw = encode_thread_extras(&st).unwrap();
        let mut restored = state();
        apply_thread_extras(&mut restored, Some(&raw));
        assert_eq!(restored.thread_goal, Some(goal));

        let mut future = state();
        apply_thread_extras(
            &mut future,
            Some(r#"{"threadGoal":{"objective":"x","status":"someFutureStatus"}}"#),
        );
        assert_eq!(future.thread_goal, None);
    }

    #[test]
    fn 异步提问往返() {
        use crate::agent_session::AsyncQuestion;
        let mut st = state();
        st.async_questions = vec![AsyncQuestionSet {
            item_id: "m1".into(),
            questions: vec![AsyncQuestion {
                title: "用哪个？".into(),
                options: vec!["A".into()],
            }],
        }];
        let raw = encode_thread_extras(&st).unwrap();
        let mut restored = state();
        apply_thread_extras(&mut restored, Some(&raw));
        assert_eq!(restored.async_questions, st.async_questions);
    }

    #[test]
    fn 不在plan时不还原plan前模式() {
        let mut st = state();
        st.permission_mode = PermissionMode::Plan;
        st.pre_plan_mode = Some(PermissionMode::Auto);
        let raw = encode_thread_extras(&st).unwrap();
        let mut restored = state();
        apply_thread_extras(&mut restored, Some(&raw));
        assert_eq!(restored.pre_plan_mode, None);
    }
}
