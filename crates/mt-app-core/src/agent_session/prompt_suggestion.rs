//! 提示建议（R1#42，orca prompt suggestions）：回合结束后 agent 猜的「你下一句可能要说的话」，
//! 显示成空输入框的占位文字，Tab / → 接受（填进草稿，不发送）。
//!
//! - Claude：initialize 请求带 `promptSuggestions: true`，CLI 在 `result` 之后发一条
//!   `{"type":"prompt_suggestion","suggestion":…,"uuid":…}`（orca `withClaudePromptSuggestions`）；
//!   运行中改设置用 `set_prompt_suggestions_paused` 暂停 / 恢复；
//! - Codex：回合正常结束后发一次 `thread/sample`（orca `CodexComposerPredictions`），
//!   Codex 0.164 之前没有这个方法，被拒后这个进程不再问；
//! - Antigravity 没有对应能力。
//!
//! 建议只活在内存里（不落库）；新回合开始、发出消息时作废。

use serde_json::{Value, json};

use super::model::{AgentRunStatus, AgentThreadState, TurnStatus};

/// 一条建议（`id` = Claude 的 `uuid` / Codex 的 `responseId`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptSuggestion {
    pub id: String,
    pub text: String,
}

/// 建议是一句短话；更长的不当建议（orca `MAX_PROMPT_SUGGESTION_LENGTH`，按 UTF-16 计）。
pub const MAX_PROMPT_SUGGESTION_LEN: usize = 1000;

/// Codex 被要求「用户已经说完了」时回的占位词。
pub const CODEX_NO_PREDICTION: &str = "NO_PREDICTION";

/// Codex `thread/sample` 的提示词（orca `PREDICTION_PROMPT` 原文）。
pub const CODEX_PREDICTION_PROMPT: &str = "Do not call any tools and do not continue the task. \
Write the message the user is most likely to send you next, worded the way they write to \
you: a short, direct request of at most 20 words. Prefer a concrete next step that follows \
from your last reply. Reply with only that message, no quotes or preamble. \
Reply NO_PREDICTION only if the user has said they are done.";

fn is_json_payload(text: &str) -> bool {
    (text.starts_with('{') || text.starts_with('[')) && serde_json::from_str::<Value>(text).is_ok()
}

/// 建议正文（去首尾空白）；空的、太长的、JSON 载荷（如采样器的 `{"suggestion":null}`）都不算
/// （orca `readPromptSuggestionText`）。
pub fn read_prompt_suggestion_text(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty()
        || trimmed.encode_utf16().count() > MAX_PROMPT_SUGGESTION_LEN
        || is_json_payload(trimmed)
    {
        return None;
    }
    Some(trimmed.to_string())
}

/// Claude 的 `prompt_suggestion` 消息 → 建议。
pub fn parse_claude_prompt_suggestion(msg: &Value) -> Option<PromptSuggestion> {
    if msg.get("type").and_then(Value::as_str) != Some("prompt_suggestion") {
        return None;
    }
    let id = msg.get("uuid").and_then(Value::as_str)?;
    let text = read_prompt_suggestion_text(msg.get("suggestion").and_then(Value::as_str)?)?;
    Some(PromptSuggestion {
        id: id.to_string(),
        text,
    })
}

/// Codex `thread/sample` 的参数（orca `CodexComposerPredictions.sample`）。
pub fn codex_sample_params(thread_id: &str, turn_id: &str) -> Value {
    json!({
        "threadId": thread_id,
        "expectedTurnId": turn_id,
        "prompt": CODEX_PREDICTION_PROMPT,
        "effort": "low",
        "threadSource": "composer_predictions",
        "turnTrigger": "composer_predictions",
        "responsesapiClientMetadata": { "generation_trigger": "composer_prediction" },
    })
}

/// `thread/sample` 的回包 `{responseId, text}` → 建议；`NO_PREDICTION` 不算。
pub fn parse_codex_sample(result: &Value) -> Option<PromptSuggestion> {
    let id = result.get("responseId").and_then(Value::as_str)?;
    let text = read_prompt_suggestion_text(result.get("text").and_then(Value::as_str)?)?;
    (text != CODEX_NO_PREDICTION).then(|| PromptSuggestion {
        id: id.to_string(),
        text,
    })
}

/// Codex 不认识这个方法（旧版本）：`-32600` + 「unknown variant」（orca `isCodexMethodRefusal`）。
pub fn is_codex_method_refusal(error: &str) -> bool {
    error.contains("(-32600)") && error.contains("unknown variant")
}

/// 会话此刻是不是闲着（没有进行中的回合、没在连接 / 停止）：只有这时的建议才算数。
pub fn suggestion_session_idle(state: &AgentThreadState) -> bool {
    !matches!(
        state.status,
        AgentRunStatus::Working | AgentRunStatus::Connecting | AgentRunStatus::Stopping
    ) && !state
        .turns
        .last()
        .is_some_and(|t| t.status == TurnStatus::InProgress)
}

/// 输入框此刻的情形（决定建议显不显示）。
#[derive(Clone, Copy, Debug, Default)]
pub struct SuggestionGate {
    /// 设置里开着「提示建议」。
    pub enabled: bool,
    /// 草稿是空的（只有空输入框才显示占位）。
    pub draft_empty: bool,
    /// 草稿带附件 / 文件。
    pub has_attachments: bool,
    /// Goal 模式（占位让给目标说明）。
    pub goal_mode: bool,
    /// 正在原地编辑一条排队消息。
    pub editing_queued: bool,
    /// 补全菜单开着（Tab 归菜单）。
    pub completion_open: bool,
}

/// 现在该显示的建议（orca `nativeChatComposerSendState.promptSuggestion` + 输入框的
/// `placeholderSuggestion`）。
pub fn visible_prompt_suggestion(state: &AgentThreadState, gate: SuggestionGate) -> Option<&str> {
    if !gate.enabled
        || !gate.draft_empty
        || gate.has_attachments
        || gate.goal_mode
        || gate.editing_queued
        || gate.completion_open
        || !suggestion_session_idle(state)
    {
        return None;
    }
    state.prompt_suggestion.as_ref().map(|s| s.text.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_session::{AgentDriverKind, AgentSessionId, AgentTurn};

    fn state() -> AgentThreadState {
        let mut st = AgentThreadState::new(
            AgentSessionId("s".into()),
            "p".into(),
            AgentDriverKind::ClaudeStream,
            std::env::temp_dir(),
            None,
            0,
        );
        st.prompt_suggestion = Some(PromptSuggestion {
            id: "u1".into(),
            text: "Run the tests".into(),
        });
        st
    }

    #[test]
    fn 建议正文_空的_太长的_json_都不算() {
        assert_eq!(
            read_prompt_suggestion_text("  Run the tests \n").as_deref(),
            Some("Run the tests")
        );
        assert_eq!(read_prompt_suggestion_text("   "), None);
        assert_eq!(read_prompt_suggestion_text(r#"{"suggestion":null}"#), None);
        assert_eq!(read_prompt_suggestion_text("[1, 2]"), None);
        // 看着像 JSON、其实不是：照常算
        assert_eq!(
            read_prompt_suggestion_text("[WIP] 先修 lint").as_deref(),
            Some("[WIP] 先修 lint")
        );
        assert!(read_prompt_suggestion_text(&"字".repeat(1000)).is_some());
        assert_eq!(read_prompt_suggestion_text(&"字".repeat(1001)), None);
    }

    #[test]
    fn claude_与_codex_的建议() {
        let msg = json!({"type": "prompt_suggestion", "suggestion": "Commit it", "uuid": "u-9"});
        assert_eq!(
            parse_claude_prompt_suggestion(&msg),
            Some(PromptSuggestion {
                id: "u-9".into(),
                text: "Commit it".into()
            })
        );
        assert_eq!(
            parse_claude_prompt_suggestion(
                &json!({"type": "prompt_suggestion", "suggestion": "x"})
            ),
            None,
            "没有 uuid"
        );
        assert_eq!(
            parse_codex_sample(&json!({"responseId": "r1", "text": " Add a test "}))
                .map(|s| s.text),
            Some("Add a test".into())
        );
        assert_eq!(
            parse_codex_sample(&json!({"responseId": "r1", "text": "NO_PREDICTION"})),
            None
        );
        assert_eq!(parse_codex_sample(&json!({"text": "Add a test"})), None);
        let params = codex_sample_params("th", "turn-3");
        assert_eq!(params["expectedTurnId"], "turn-3");
        assert_eq!(params["effort"], "low");
        assert!(
            params["prompt"]
                .as_str()
                .unwrap()
                .contains(CODEX_NO_PREDICTION)
        );
        assert!(is_codex_method_refusal(
            "codex rpc error (-32600): unknown variant `thread/sample`, expected one of …"
        ));
        assert!(!is_codex_method_refusal(
            "codex rpc error (-32600): bad params"
        ));
    }

    #[test]
    fn 只在闲着的空输入框里显示() {
        let st = state();
        let open = SuggestionGate {
            enabled: true,
            draft_empty: true,
            ..SuggestionGate::default()
        };
        assert_eq!(visible_prompt_suggestion(&st, open), Some("Run the tests"));
        for gate in [
            SuggestionGate {
                enabled: false,
                ..open
            },
            SuggestionGate {
                draft_empty: false,
                ..open
            },
            SuggestionGate {
                has_attachments: true,
                ..open
            },
            SuggestionGate {
                goal_mode: true,
                ..open
            },
            SuggestionGate {
                editing_queued: true,
                ..open
            },
            SuggestionGate {
                completion_open: true,
                ..open
            },
        ] {
            assert_eq!(visible_prompt_suggestion(&st, gate), None, "{gate:?}");
        }
        let mut working = st.clone();
        working.status = AgentRunStatus::Working;
        assert_eq!(visible_prompt_suggestion(&working, open), None);
        let mut running = st.clone();
        running.turns.push(AgentTurn {
            id: "t".into(),
            seq: 1,
            status: TurnStatus::InProgress,
            started_at_ms: 0,
            completed_at_ms: None,
            items: Vec::new(),
            turn_diff: None,
            cost_usd: None,
            cli_anchor: None,
        });
        assert_eq!(visible_prompt_suggestion(&running, open), None);
    }
}
