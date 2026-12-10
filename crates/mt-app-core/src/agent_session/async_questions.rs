//! 异步提问（R4#22，orca `codex-async-question-input.ts` / `native-chat-ask.ts`）。
//!
//! Codex 的 `request_user_input_async`：一条 `agentMessage` 带 `delivery: "async"` 与
//! `questions: [{title, options?: string[]}]`，消息正文照常显示问题，回合不等用户、照常收尾。
//! 用户的下一条消息就是答复：卡片里点选项发出 `> 问题\n\n答案`（多题之间空一行，Codex 客户端
//! 同一写法），直接在输入框里写也算答了；「跳过」只是收起卡片。
//!
//! 什么时候不再显示（orca `createPendingAskScanner`）：用户发出（送达）一条消息、回合被打断、
//! 用户点了跳过；排队里的消息已经引用了某题（`> 问题` 开头）时这一组先藏起来。

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 一道异步提问。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AsyncQuestion {
    pub title: String,
    #[serde(default)]
    pub options: Vec<String>,
}

/// 同一条 agent 消息带来的一组异步提问。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AsyncQuestionSet {
    /// 带问题的那条 `agentMessage` 的 id（同一条消息重复报只记一次）。
    pub item_id: String,
    pub questions: Vec<AsyncQuestion>,
}

/// 从 Codex 的 `agentMessage` 条目读异步提问；不是异步投递或没有有效问题时 `None`。
pub fn parse_codex_async_questions(item: &Value) -> Option<Vec<AsyncQuestion>> {
    if item.get("type").and_then(Value::as_str) != Some("agentMessage")
        || item.get("delivery").and_then(Value::as_str) != Some("async")
    {
        return None;
    }
    let questions: Vec<AsyncQuestion> = item
        .get("questions")?
        .as_array()?
        .iter()
        .filter_map(|raw| {
            let title = raw.get("title")?.as_str()?.trim();
            if title.is_empty() {
                return None;
            }
            let options = raw
                .get("options")
                .and_then(Value::as_array)
                .map(|opts| {
                    opts.iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();
            Some(AsyncQuestion {
                title: title.to_string(),
                options,
            })
        })
        .collect();
    (!questions.is_empty()).then_some(questions)
}

/// 答复里每道题开头的引用（orca `askAnswerQuote`：问题里的换行压成空格）。
pub fn async_answer_quote(title: &str) -> String {
    let flat: Vec<&str> = title
        .split(['\r', '\n'])
        .filter(|s| !s.is_empty())
        .collect();
    format!("> {}\n\n", flat.join(" "))
}

/// 排队里的某条消息已经在答这道题（以引用开头，或中间有一段以它开头）。
pub fn quoted_by_queued_answer(title: &str, queued_texts: &[&str]) -> bool {
    let quote = async_answer_quote(title);
    let inner = format!("\n\n{quote}");
    queued_texts
        .iter()
        .any(|text| text.starts_with(&quote) || text.contains(&inner))
}

/// 卡片上要显示的提问组：排队里已经有答复引用了其中某题的整组藏起来。
pub fn visible_async_questions<'a>(
    sets: &'a [AsyncQuestionSet],
    queued_texts: &[&str],
) -> Vec<&'a AsyncQuestionSet> {
    sets.iter()
        .filter(|set| {
            !set.questions
                .iter()
                .any(|q| quoted_by_queued_answer(&q.title, queued_texts))
        })
        .collect()
}

/// 把选中的选项拼成答复（orca `formatAskAnswer` 的 `replyAsMessage` 分支）：只写答了的题，
/// 每题 `> 问题\n\n答案`，题与题之间空一行。一题都没答时返回空串。
pub fn format_async_answers(questions: &[&AsyncQuestion], selections: &[Option<usize>]) -> String {
    questions
        .iter()
        .enumerate()
        .filter_map(|(i, q)| {
            let picked = selections.get(i).copied().flatten()?;
            let label = q.options.get(picked)?;
            Some(format!("{}{label}", async_answer_quote(&q.title)))
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn 只认异步投递且带有效问题的消息() {
        let item = json!({
            "type": "agentMessage", "id": "m1", "text": "两个问题", "delivery": "async",
            "questions": [
                { "title": "用哪个数据库？", "options": ["SQLite", " Postgres ", ""] },
                { "title": "  " },
                { "title": "还有别的要求吗？" }
            ]
        });
        let qs = parse_codex_async_questions(&item).unwrap();
        assert_eq!(qs.len(), 2, "空标题的题丢掉");
        assert_eq!(qs[0].options, ["SQLite", "Postgres"]);
        assert!(qs[1].options.is_empty());
        assert!(
            parse_codex_async_questions(
                &json!({ "type": "agentMessage", "questions": [{ "title": "x" }] })
            )
            .is_none()
        );
        assert!(
            parse_codex_async_questions(
                &json!({ "type": "agentMessage", "delivery": "async", "questions": [] })
            )
            .is_none()
        );
    }

    #[test]
    fn 答复写法与排队引用() {
        let a = AsyncQuestion {
            title: "用哪个\n数据库？".into(),
            options: vec!["SQLite".into(), "Postgres".into()],
        };
        let b = AsyncQuestion {
            title: "部署到哪？".into(),
            options: vec!["本机".into()],
        };
        assert_eq!(async_answer_quote(&a.title), "> 用哪个 数据库？\n\n");
        assert_eq!(
            format_async_answers(&[&a, &b], &[Some(1), Some(0)]),
            "> 用哪个 数据库？\n\nPostgres\n\n> 部署到哪？\n\n本机"
        );
        assert_eq!(
            format_async_answers(&[&a, &b], &[None, Some(0)]),
            "> 部署到哪？\n\n本机"
        );
        assert_eq!(format_async_answers(&[&a], &[None]), "");

        let sets = vec![
            AsyncQuestionSet {
                item_id: "m1".into(),
                questions: vec![a.clone()],
            },
            AsyncQuestionSet {
                item_id: "m2".into(),
                questions: vec![b.clone()],
            },
        ];
        let queued = ["前言\n\n> 部署到哪？\n\n本机"];
        let shown = visible_async_questions(&sets, &queued);
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].item_id, "m1");
        assert_eq!(visible_async_questions(&sets, &[]).len(), 2);
    }
}
