//! 宿主斜杠命令（orca `structured-agent-session-slash-menu.ts` / `native-chat-orca-commands.ts`）：
//! 结构化会话里 `/model [名]`、`/effort [级]`、`/plan`、`/default` 由宿主执行，不当作文本发给 agent。
//!
//! 只认「整条草稿就是这一条命令」的写法（前后空白不计）；带别的正文时照常当文本发出。

use super::composer_controls::{effort_short_label, model_search_matches_fields};
use super::model::{EffortOption, ModelOption};

/// 宿主执行的斜杠命令。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostSlashCommand {
    /// `/model`：无参数打开模型弹层，带参数直接切换。
    Model(Option<String>),
    /// `/effort`：无参数打开模型弹层（effort 行在里面），带参数直接设置档位。
    Effort(Option<String>),
    /// `/plan`：进入 Plan 模式。
    Plan,
    /// `/default`：退出 Plan 模式，回到进入前的那档权限。
    Default,
    /// `/fork`：从最新一条可分叉的回复分叉出新会话（orca `nativeChatForkCommand`）。
    Fork,
    /// `/goal`（R5#7）：无参数进 Goal 模式；`/goal pause|resume|clear` 改当前目标，其余参数是
    /// 新目标。只有宿主管目标的 agent（Codex）把它当宿主命令，别的 agent 照常当文本发出
    /// （由调用方按 `goal_host_changes` 判断）。
    Goal(Option<String>),
}

impl HostSlashCommand {
    /// 菜单里 token 后面的参数提示。
    pub const fn argument_hint(&self) -> &'static str {
        match self {
            Self::Model(_) => "[model]",
            Self::Effort(_) => "[level]",
            Self::Plan | Self::Default | Self::Fork | Self::Goal(_) => "",
        }
    }
}

/// `/side 问题` 或 `/btw 问题`（整条草稿就是它；问题可以为空 = 只开侧聊）→ 问题。orca
/// `parseNativeChatSideChatDraft`。
pub fn parse_side_chat_command(text: &str) -> Option<String> {
    let rest = text.trim().strip_prefix('/')?;
    let (name, question) = match rest.find(char::is_whitespace) {
        Some(idx) => (&rest[..idx], rest[idx..].trim()),
        None => (rest, ""),
    };
    (name.eq_ignore_ascii_case("side") || name.eq_ignore_ascii_case("btw"))
        .then(|| question.to_string())
}

/// `/goal` 的参数 → 对目标的改动（orca `structuredAgentSessionGoalChange`）。
pub fn goal_change_from_argument(argument: &str) -> super::thread_goal::GoalChange {
    use super::thread_goal::{GoalChange, GoalStatusChange};
    match argument.trim().to_ascii_lowercase().as_str() {
        "pause" => GoalChange::Status(GoalStatusChange::Pause),
        "resume" => GoalChange::Status(GoalStatusChange::Resume),
        "clear" => GoalChange::Clear,
        _ => GoalChange::Set(argument.trim().to_string()),
    }
}

/// 解析整条草稿是否是一条宿主命令。命令名大小写不敏感；`/plan`、`/default` 带参数时不算
/// （交给 agent，免得吞掉用户真要发的 `/plan 先列步骤` 之类）。
pub fn parse_host_slash_command(text: &str) -> Option<HostSlashCommand> {
    let trimmed = text.trim();
    let rest = trimmed.strip_prefix('/')?;
    let (name, arg) = match rest.find(char::is_whitespace) {
        Some(idx) => (&rest[..idx], rest[idx..].trim()),
        None => (rest, ""),
    };
    let arg = (!arg.is_empty()).then(|| arg.to_string());
    match name.to_ascii_lowercase().as_str() {
        "model" => Some(HostSlashCommand::Model(arg)),
        "effort" => Some(HostSlashCommand::Effort(arg)),
        "plan" if arg.is_none() => Some(HostSlashCommand::Plan),
        "default" if arg.is_none() => Some(HostSlashCommand::Default),
        "fork" if arg.is_none() => Some(HostSlashCommand::Fork),
        "goal" => Some(HostSlashCommand::Goal(arg)),
        _ => None,
    }
}

/// `/model 名` 的解析结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelArgMatch {
    /// 唯一命中的模型 id。
    Found(String),
    /// 多个模型都匹配（列出显示名，给提示用）。
    Ambiguous(Vec<String>),
    NotFound,
}

/// 按 id / 显示名 / 别名解析 `/model` 的参数：先精确（大小写不敏感），再多词搜索唯一命中。
pub fn resolve_model_argument(models: &[ModelOption], arg: &str) -> ModelArgMatch {
    let needle = arg.trim();
    if needle.is_empty() {
        return ModelArgMatch::NotFound;
    }
    if let Some(m) = models.iter().find(|m| {
        m.id.eq_ignore_ascii_case(needle)
            || m.label.eq_ignore_ascii_case(needle)
            || m.resolved_id
                .as_deref()
                .is_some_and(|r| r.eq_ignore_ascii_case(needle))
    }) {
        return ModelArgMatch::Found(m.id.clone());
    }
    // 多词搜索同样认别名解析后的完整型号（`/model opus 5` → 目录 id `opus`）；不比对描述，
    // 免得描述里的常见词把 `/model` 的参数搅成多选
    let hits: Vec<&ModelOption> = models
        .iter()
        .filter(|m| {
            model_search_matches_fields(
                needle,
                &[&m.label, &m.id, m.resolved_id.as_deref().unwrap_or("")],
            )
        })
        .collect();
    match hits.as_slice() {
        [] => ModelArgMatch::NotFound,
        [only] => ModelArgMatch::Found(only.id.clone()),
        many => ModelArgMatch::Ambiguous(many.iter().map(|m| m.label.clone()).collect()),
    }
}

/// 按 id / 显示名 / 短名（`med` → `medium`）解析 `/effort` 的参数。
pub fn resolve_effort_argument(efforts: &[EffortOption], arg: &str) -> Option<String> {
    let needle = arg.trim();
    if needle.is_empty() {
        return None;
    }
    efforts
        .iter()
        .find(|e| {
            e.id.eq_ignore_ascii_case(needle)
                || e.label.eq_ignore_ascii_case(needle)
                || effort_short_label(&e.id).eq_ignore_ascii_case(needle)
        })
        .map(|e| e.id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(id: &str, label: &str) -> ModelOption {
        ModelOption {
            id: id.into(),
            label: label.into(),
            description: None,
            resolved_id: None,
            supported_efforts: Vec::new(),
            default_effort: None,
            is_default: false,
        }
    }

    fn effort(id: &str, label: &str) -> EffortOption {
        EffortOption {
            id: id.into(),
            label: label.into(),
            description: None,
        }
    }

    #[test]
    fn parses_only_whole_draft_host_commands() {
        assert_eq!(
            parse_host_slash_command("/model"),
            Some(HostSlashCommand::Model(None))
        );
        assert_eq!(
            parse_host_slash_command("  /Model  opus 5 \n"),
            Some(HostSlashCommand::Model(Some("opus 5".into())))
        );
        assert_eq!(
            parse_host_slash_command("/effort high"),
            Some(HostSlashCommand::Effort(Some("high".into())))
        );
        assert_eq!(
            parse_host_slash_command("/plan"),
            Some(HostSlashCommand::Plan)
        );
        assert_eq!(
            parse_host_slash_command("/default"),
            Some(HostSlashCommand::Default)
        );
        assert_eq!(
            parse_host_slash_command(" /Fork "),
            Some(HostSlashCommand::Fork)
        );
        assert_eq!(parse_host_slash_command("/fork 这里"), None);
        // 带正文的 /plan、/default 交给 agent；别的命令、普通文本都不是宿主命令
        assert_eq!(parse_host_slash_command("/plan 先列步骤"), None);
        assert_eq!(parse_host_slash_command("/compact"), None);
        assert_eq!(parse_host_slash_command("model"), None);
        assert_eq!(parse_host_slash_command("看看 /model"), None);
        assert_eq!(parse_host_slash_command("/models"), None);
        // `/goal`：无参数 = 进 Goal 模式，带参数 = 改目标（是否当宿主命令由调用方按 agent 判断）
        assert_eq!(
            parse_host_slash_command(" /goal "),
            Some(HostSlashCommand::Goal(None))
        );
        assert_eq!(
            parse_host_slash_command("/GOAL 修完 lint"),
            Some(HostSlashCommand::Goal(Some("修完 lint".into())))
        );
        assert_eq!(parse_host_slash_command("/goals"), None);
    }

    #[test]
    fn 侧聊命令_整条草稿才算() {
        assert_eq!(
            parse_side_chat_command("/btw 这个函数为什么慢？").as_deref(),
            Some("这个函数为什么慢？")
        );
        assert_eq!(
            parse_side_chat_command(" /SIDE\n多行\n问题 ").as_deref(),
            Some("多行\n问题")
        );
        assert_eq!(parse_side_chat_command("/side").as_deref(), Some(""));
        assert_eq!(parse_side_chat_command("/sidebar x"), None);
        assert_eq!(parse_side_chat_command("顺便 /btw x"), None);
        assert_eq!(
            parse_host_slash_command("/btw x"),
            None,
            "不是 parse_host_slash_command 管的"
        );
    }

    #[test]
    fn goal_参数_控制词与新目标() {
        use crate::agent_session::{GoalChange, GoalStatusChange};
        assert_eq!(
            goal_change_from_argument("Pause"),
            GoalChange::Status(GoalStatusChange::Pause)
        );
        assert_eq!(
            goal_change_from_argument("resume"),
            GoalChange::Status(GoalStatusChange::Resume)
        );
        assert_eq!(goal_change_from_argument(" clear "), GoalChange::Clear);
        assert_eq!(
            goal_change_from_argument("pause the build"),
            GoalChange::Set("pause the build".into())
        );
    }

    #[test]
    fn model_argument_prefers_exact_then_unique_search() {
        let models = vec![
            model("claude-opus-5-5", "Opus 5.5"),
            model("claude-sonnet-5-5", "Sonnet 5.5"),
            model("claude-haiku-4-5", "Haiku 4.5"),
        ];
        assert_eq!(
            resolve_model_argument(&models, "opus 5.5"),
            ModelArgMatch::Found("claude-opus-5-5".into())
        );
        assert_eq!(
            resolve_model_argument(&models, "CLAUDE-SONNET-5-5"),
            ModelArgMatch::Found("claude-sonnet-5-5".into())
        );
        assert_eq!(
            resolve_model_argument(&models, "haiku"),
            ModelArgMatch::Found("claude-haiku-4-5".into())
        );
        assert_eq!(
            resolve_model_argument(&models, "5.5"),
            ModelArgMatch::Ambiguous(vec!["Opus 5.5".into(), "Sonnet 5.5".into()])
        );
        assert_eq!(
            resolve_model_argument(&models, "gpt"),
            ModelArgMatch::NotFound
        );

        // 目录 id 是别名时，多词搜索认 resolved_id 里的完整型号
        let aliased = vec![ModelOption {
            id: "opus".into(),
            label: "Opus".into(),
            description: Some("Most capable".into()),
            resolved_id: Some("claude-opus-5-5".into()),
            ..ModelOption::default()
        }];
        assert_eq!(
            resolve_model_argument(&aliased, "opus 5"),
            ModelArgMatch::Found("opus".into())
        );
        assert_eq!(
            resolve_model_argument(&aliased, "capable"),
            ModelArgMatch::NotFound,
            "`/model` 不比对描述"
        );
    }

    #[test]
    fn effort_argument_accepts_id_label_and_short_name() {
        let efforts = vec![
            effort("low", "Low"),
            effort("medium", "Medium"),
            effort("xhigh", "Extra high"),
        ];
        assert_eq!(
            resolve_effort_argument(&efforts, "MEDIUM").as_deref(),
            Some("medium")
        );
        assert_eq!(
            resolve_effort_argument(&efforts, "med").as_deref(),
            Some("medium")
        );
        assert_eq!(
            resolve_effort_argument(&efforts, "extra high").as_deref(),
            Some("xhigh")
        );
        assert_eq!(resolve_effort_argument(&efforts, "max"), None);
    }
}
