//! 工具行 / 运行摘要 / 任务清单 / 子代理组的本地化组句（orca `native-chat-tool-run-sentence.ts`、
//! `native-chat-tool-line-label.ts`、`native-chat-task-list.ts`、`native-chat-subagent-group-header.ts`
//! 的文案表）。结构化判定在 `mt_app_core::agent_session::tools`，这里只负责把它们说成话。

use mt_app_core::agent_session::{
    PlanDeltaEntry, PlanDeltaKind, RunCategory, RunClause, RunHeadline, SubagentGroupHeader,
    SubagentGroupState, ToolRowVerb, format_compact_tokens, join_run_clauses,
};

use crate::i18n::{t, tr};

fn is_zh() -> bool {
    matches!(mt_i18n::locale(), mt_i18n::Locale::Zh)
}

/// 运行摘要的一个分句（「Read 3 files」/「Reading 1 file」）。
pub(super) fn run_clause_text(clause: RunClause, live: bool) -> String {
    let (one, many) = match (clause.category, live) {
        (RunCategory::Read, false) => ("runReadOne", "runReadMany"),
        (RunCategory::Read, true) => ("runLiveReadOne", "runLiveReadMany"),
        (RunCategory::Search, false) => ("runSearchOne", "runSearchMany"),
        (RunCategory::Search, true) => ("runLiveSearchOne", "runLiveSearchMany"),
        (RunCategory::ListFiles, false) => ("runListFilesOne", "runListFilesMany"),
        (RunCategory::ListFiles, true) => ("runLiveListFilesOne", "runLiveListFilesMany"),
        (RunCategory::Command, false) => ("runCommandOne", "runCommandMany"),
        (RunCategory::Command, true) => ("runLiveCommandOne", "runLiveCommandMany"),
        (RunCategory::FileChange, false) => ("runFileChangeOne", "runFileChangeMany"),
        (RunCategory::FileChange, true) => ("runLiveFileChangeOne", "runLiveFileChangeMany"),
        (RunCategory::WebSearch, false) => ("runWebSearchOne", "runWebSearchMany"),
        (RunCategory::WebSearch, true) => ("runLiveWebSearchOne", "runLiveWebSearchMany"),
        (RunCategory::Integration, false) => ("runIntegrationOne", "runIntegrationMany"),
        (RunCategory::Integration, true) => ("runLiveIntegrationOne", "runLiveIntegrationMany"),
        (RunCategory::Agent, false) => ("runAgentOne", "runAgentMany"),
        (RunCategory::Agent, true) => ("runLiveAgentOne", "runLiveAgentMany"),
        (RunCategory::Plan, false) => ("runPlanOne", "runPlanMany"),
        (RunCategory::Plan, true) => ("runLivePlanOne", "runLivePlanMany"),
        (RunCategory::Tool, false) => ("runToolOne", "runToolMany"),
        (RunCategory::Tool, true) => ("runLiveToolOne", "runLiveToolMany"),
    };
    if clause.count == 1 {
        t("agentSession", one).to_string()
    } else {
        tr!("agentSession", many, count = clause.count)
    }
}

/// 运行头标题（单条命令即命令本身，否则按语言组句）。
pub(super) fn run_headline_text(headline: &RunHeadline, live: bool) -> String {
    match headline {
        RunHeadline::Command(cmd) => cmd.clone(),
        RunHeadline::Clauses(clauses) => {
            let words: Vec<String> = clauses.iter().map(|c| run_clause_text(*c, live)).collect();
            join_run_clauses(
                &words,
                !is_zh(),
                |first, second| tr!("agentSession", "runPair", first = first, second = second),
                |first, last| tr!("agentSession", "runList", first = first, last = last),
                t("agentSession", "runListSeparator"),
            )
        }
    }
}

/// 运行头右侧「· 1 failed, 2 interrupted」（不含前导点）。
pub(super) fn run_call_counts_text(failed: usize, interrupted: usize) -> Option<String> {
    let mut parts = Vec::new();
    if failed > 0 {
        parts.push(tr!("agentSession", "runFailedCount", count = failed));
    }
    if interrupted > 0 {
        parts.push(tr!(
            "agentSession",
            "runInterruptedCount",
            count = interrupted
        ));
    }
    (!parts.is_empty()).then(|| parts.join(if is_zh() { "，" } else { ", " }))
}

pub(super) fn tool_row_verb_text(verb: ToolRowVerb) -> &'static str {
    let key = match verb {
        ToolRowVerb::Running => "toolVerbRunning",
        ToolRowVerb::Ran => "toolVerbRan",
        ToolRowVerb::Reading => "toolVerbReading",
        ToolRowVerb::Read => "toolVerbRead",
        ToolRowVerb::TriedRead => "toolVerbTriedRead",
        ToolRowVerb::Editing => "toolVerbEditing",
        ToolRowVerb::Edited => "toolVerbEdited",
        ToolRowVerb::TriedEdit => "toolVerbTriedEdit",
        ToolRowVerb::Subagent => "toolVerbSubagent",
        ToolRowVerb::Searching => "toolVerbSearching",
        ToolRowVerb::Searched => "toolVerbSearched",
        ToolRowVerb::TriedSearch => "toolVerbTriedSearch",
        ToolRowVerb::Listing => "toolVerbListing",
        ToolRowVerb::Listed => "toolVerbListed",
        ToolRowVerb::TriedList => "toolVerbTriedList",
        ToolRowVerb::Fetching => "toolVerbFetching",
        ToolRowVerb::Fetched => "toolVerbFetched",
        ToolRowVerb::TriedFetch => "toolVerbTriedFetch",
        ToolRowVerb::SearchingWeb => "toolVerbSearchingWeb",
        ToolRowVerb::SearchedWeb => "toolVerbSearchedWeb",
        ToolRowVerb::TriedSearchWeb => "toolVerbTriedSearchWeb",
        ToolRowVerb::UpdatingPlan => "toolVerbUpdatingPlan",
        ToolRowVerb::UpdatedPlan => "toolVerbUpdatedPlan",
        ToolRowVerb::Task => "toolVerbTask",
        ToolRowVerb::Scheduling => "toolVerbScheduling",
        ToolRowVerb::Scheduled => "toolVerbScheduled",
    };
    t("agentSession", key)
}

/// 任务清单的一条变化（「Started X」「Marked pending: X」）。
pub(super) fn plan_delta_text(entry: &PlanDeltaEntry) -> String {
    let task = entry.label.as_str();
    match entry.kind {
        PlanDeltaKind::Added => tr!("agentSession", "taskChangeAdded", task = task),
        PlanDeltaKind::Removed => tr!("agentSession", "taskChangeRemoved", task = task),
        PlanDeltaKind::Started => tr!("agentSession", "taskChangeStarted", task = task),
        PlanDeltaKind::Completed => tr!("agentSession", "taskChangeFinished", task = task),
        PlanDeltaKind::Skipped => tr!("agentSession", "taskChangeSkipped", task = task),
        PlanDeltaKind::Failed => tr!("agentSession", "taskChangeFailed", task = task),
        PlanDeltaKind::Pending => tr!("agentSession", "taskChangeReset", task = task),
    }
}

/// 子代理组标题「Kicked off 3 subagents」/「Ran 3 subagents」。
pub(super) fn subagent_group_headline(header: &SubagentGroupHeader) -> String {
    match (header.is_working(), header.total) {
        (true, 1) => t("agentSession", "subagentGroupStartedOne").to_string(),
        (true, n) => tr!("agentSession", "subagentGroupStartedMany", count = n),
        (false, 1) => t("agentSession", "subagentGroupRanOne").to_string(),
        (false, n) => tr!("agentSession", "subagentGroupRanMany", count = n),
    }
}

/// 状态词：单个子代理不带数字；多个时带（completed 恒不带，表示整组完成）。
pub(super) fn subagent_state_text(state: SubagentGroupState, count: usize, total: usize) -> String {
    if state == SubagentGroupState::Completed {
        return t("agentSession", "subagentStateCompleted").to_string();
    }
    if total <= 1 {
        return t(
            "agentSession",
            match state {
                SubagentGroupState::Working => "subagentStateWorking",
                SubagentGroupState::Failed => "subagentStateFailed",
                _ => "subagentStateStopped",
            },
        )
        .to_string();
    }
    match state {
        SubagentGroupState::Working => {
            tr!("agentSession", "subagentStateWorkingCount", count = count)
        }
        SubagentGroupState::Failed => {
            tr!("agentSession", "subagentStateFailedCount", count = count)
        }
        _ => tr!("agentSession", "subagentStateStoppedCount", count = count),
    }
}

/// 「12k tokens」。
pub(super) fn subagent_tokens_text(tokens: u64) -> String {
    tr!(
        "agentSession",
        "subagentTokens",
        amount = format_compact_tokens(tokens)
    )
}
