//! 工具调用、diff 聚合、任务清单增量与子代理汇总纯逻辑（M2，无 GPUI 依赖）。

use std::collections::HashMap;

use super::model::{
    AgentTurn, DiffChangeKind, PlanStep, PlanStepStatus, TimelineItem, ToolCategory, ToolStatus,
    TurnDiffRef,
};

/// 单个工具调用的输出超过此字符数时默认截断并展示「显示完整输出」。
pub const TOOL_OUTPUT_PREVIEW_CHARS: usize = 4000;

/// 回合 diff 汇总卡默认展开展示的最大文件数，超出折叠为「显示其余 N 个」。
pub const TURN_DIFF_VISIBLE_FILE_LIMIT: usize = 20;

/// 格式化工具耗时（<1s 展示毫秒，≥1s 展示秒/分）。
pub fn format_tool_duration(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else if ms < 10_000 {
        format!("{:.1}s", (ms as f64) / 1000.0)
    } else {
        let secs = ms / 1000;
        if secs < 60 {
            format!("{secs}s")
        } else {
            let mins = secs / 60;
            let rem = secs % 60;
            if rem == 0 {
                format!("{mins}m")
            } else {
                format!("{mins}m {rem}s")
            }
        }
    }
}

/// 单个工具行的动词三态（进行中 / 已完成 / 失败尝试），中英文严格对齐 orca 语义。
pub fn tool_action_verb(
    category: ToolCategory,
    raw_name: &str,
    status: ToolStatus,
    is_zh: bool,
) -> String {
    if let Some(rest) = raw_name.strip_prefix("mcp__") {
        let pretty = rest.replace("__", " / ");
        return match status {
            ToolStatus::Running | ToolStatus::WaitingApproval => {
                if is_zh {
                    format!("调用 {pretty}")
                } else {
                    format!("Calling {pretty}")
                }
            }
            ToolStatus::Failed | ToolStatus::Denied | ToolStatus::Interrupted => {
                if is_zh {
                    format!("尝试调用 {pretty}")
                } else {
                    format!("Tried {pretty}")
                }
            }
            ToolStatus::Completed => pretty,
        };
    }

    let is_write = raw_name.eq_ignore_ascii_case("write")
        || raw_name.eq_ignore_ascii_case("write_file");
    let running = matches!(status, ToolStatus::Running | ToolStatus::WaitingApproval);
    // 被 Stop 截断的调用与失败 / 被拒同用「尝试…」：动作没有完成（orca 的 interrupted 持久化为
    // failed + endedAs，行内动词同 failed）。
    let failed = matches!(
        status,
        ToolStatus::Failed | ToolStatus::Denied | ToolStatus::Interrupted
    );

    if is_zh {
        match category {
            ToolCategory::Read => {
                if running {
                    "正在读取"
                } else if failed {
                    "尝试读取"
                } else {
                    "已读取"
                }
            }
            ToolCategory::Search => {
                if running {
                    "正在搜索"
                } else if failed {
                    "尝试搜索"
                } else {
                    "已搜索"
                }
            }
            ToolCategory::ListFiles => {
                if running {
                    "正在列目录"
                } else if failed {
                    "尝试列目录"
                } else {
                    "已列目录"
                }
            }
            ToolCategory::Edit => {
                if is_write {
                    if running {
                        "正在写入"
                    } else if failed {
                        "尝试写入"
                    } else {
                        "已写入"
                    }
                } else if running {
                    "正在编辑"
                } else if failed {
                    "尝试编辑"
                } else {
                    "已编辑"
                }
            }
            ToolCategory::Shell => {
                if running {
                    "正在执行"
                } else if failed {
                    "尝试执行"
                } else {
                    "已执行"
                }
            }
            ToolCategory::Web => {
                if running {
                    "正在访问网页"
                } else if failed {
                    "尝试访问网页"
                } else {
                    "已访问网页"
                }
            }
            ToolCategory::Mcp => {
                if running {
                    "正在调用 MCP"
                } else if failed {
                    "尝试调用 MCP"
                } else {
                    "已调用 MCP"
                }
            }
            ToolCategory::Subagent => {
                if running {
                    "子代理运行中"
                } else if failed {
                    "子代理失败"
                } else {
                    "子代理已完成"
                }
            }
            ToolCategory::Todo => {
                if running {
                    "正在更新任务"
                } else if failed {
                    "尝试更新任务"
                } else {
                    "已更新任务"
                }
            }
            ToolCategory::Other => {
                if running {
                    "正在调用"
                } else if failed {
                    "尝试调用"
                } else {
                    raw_name
                }
            }
        }
        .to_string()
    } else {
        match category {
            ToolCategory::Read => {
                if running {
                    "Reading"
                } else if failed {
                    "Tried to read"
                } else {
                    "Read"
                }
            }
            ToolCategory::Search => {
                if running {
                    "Searching"
                } else if failed {
                    "Tried to search"
                } else {
                    "Searched"
                }
            }
            ToolCategory::ListFiles => {
                if running {
                    "Listing"
                } else if failed {
                    "Tried to list"
                } else {
                    "Listed"
                }
            }
            ToolCategory::Edit => {
                if is_write {
                    if running {
                        "Writing"
                    } else if failed {
                        "Tried to write"
                    } else {
                        "Wrote"
                    }
                } else if running {
                    "Editing"
                } else if failed {
                    "Tried to edit"
                } else {
                    "Edited"
                }
            }
            ToolCategory::Shell => {
                if running {
                    "Running"
                } else if failed {
                    "Tried to run"
                } else {
                    "Ran"
                }
            }
            ToolCategory::Web => {
                if running {
                    "Fetching"
                } else if failed {
                    "Tried to fetch"
                } else {
                    "Fetched"
                }
            }
            ToolCategory::Mcp => {
                if running {
                    "Calling"
                } else if failed {
                    "Tried"
                } else {
                    "Called"
                }
            }
            ToolCategory::Subagent => {
                if running {
                    "Running subagent"
                } else if failed {
                    "Subagent failed"
                } else {
                    "Subagent"
                }
            }
            ToolCategory::Todo => {
                if running {
                    "Updating tasks"
                } else if failed {
                    "Tried to update tasks"
                } else {
                    "Updated tasks"
                }
            }
            ToolCategory::Other => {
                if running {
                    "Running"
                } else if failed {
                    "Tried"
                } else {
                    raw_name
                }
            }
        }
        .to_string()
    }
}

/// 按类别首次出现顺序把一连串工具调用合成为一句自然摘要（orca §5.3）。
///
/// - 英文示例：`"Read 3 files, searched 2 times, and ran a command"`
/// - 中文示例：`"读取了 3 个文件、搜索了 2 次并执行了 1 条命令"`
pub fn format_tool_run_summary(
    categories: &[ToolCategory],
    thinking_count: usize,
    is_active: bool,
    is_zh: bool,
) -> String {
    let mut order: Vec<ToolCategory> = Vec::new();
    let mut counts: HashMap<ToolCategory, usize> = HashMap::new();
    for &cat in categories {
        let c = counts.entry(cat).or_insert(0);
        if *c == 0 {
            order.push(cat);
        }
        *c += 1;
    }

    let mut phrases: Vec<String> = Vec::new();
    for (idx, cat) in order.into_iter().enumerate() {
        let count = counts[&cat];
        let is_first = idx == 0;
        let phrase = format_category_phrase(cat, count, is_active, is_zh, is_first);
        phrases.push(phrase);
    }

    if phrases.is_empty() && thinking_count > 0 {
        return if is_zh {
            if is_active {
                "正在思考".to_string()
            } else {
                "已完成思考".to_string()
            }
        } else if is_active {
            "Thinking".to_string()
        } else {
            "Thought".to_string()
        };
    }

    if phrases.is_empty() {
        return if is_zh {
            if is_active {
                "正在执行".to_string()
            } else {
                "已执行".to_string()
            }
        } else if is_active {
            "Working".to_string()
        } else {
            "Worked".to_string()
        };
    }

    if is_zh {
        let joined = match phrases.len() {
            1 => phrases.remove(0),
            2 => format!("{}并{}", phrases[0], phrases[1]),
            _ => {
                let last = phrases.pop().unwrap();
                format!("{}并{}", phrases.join("、"), last)
            }
        };
        if is_active {
            format!("正在{joined}")
        } else {
            joined
        }
    } else {
        match phrases.len() {
            1 => phrases.remove(0),
            2 => format!("{} and {}", phrases[0], phrases[1]),
            _ => {
                let last = phrases.pop().unwrap();
                format!("{}, and {}", phrases.join(", "), last)
            }
        }
    }
}

fn format_category_phrase(
    cat: ToolCategory,
    count: usize,
    is_active: bool,
    is_zh: bool,
    capitalize_en: bool,
) -> String {
    if is_zh {
        return match cat {
            ToolCategory::Read => {
                if is_active {
                    format!("读取 {count} 个文件")
                } else {
                    format!("读取了 {count} 个文件")
                }
            }
            ToolCategory::Search => {
                if is_active {
                    format!("搜索 {count} 次")
                } else {
                    format!("搜索了 {count} 次")
                }
            }
            ToolCategory::ListFiles => {
                if is_active {
                    format!("列出 {count} 个目录")
                } else {
                    format!("列出了 {count} 个目录")
                }
            }
            ToolCategory::Edit => {
                if is_active {
                    format!("编辑 {count} 个文件")
                } else {
                    format!("编辑了 {count} 个文件")
                }
            }
            ToolCategory::Shell => {
                if is_active {
                    format!("执行 {count} 条命令")
                } else {
                    format!("执行了 {count} 条命令")
                }
            }
            ToolCategory::Web => {
                if is_active {
                    format!("访问 {count} 个网页")
                } else {
                    format!("访问了 {count} 个网页")
                }
            }
            ToolCategory::Mcp => {
                if is_active {
                    format!("调用 {count} 个 MCP 工具")
                } else {
                    format!("调用了 {count} 个 MCP 工具")
                }
            }
            ToolCategory::Subagent => {
                if is_active {
                    format!("运行 {count} 个子代理")
                } else {
                    format!("运行了 {count} 个子代理")
                }
            }
            ToolCategory::Todo => {
                if is_active {
                    "更新任务清单".to_string()
                } else {
                    "更新了任务清单".to_string()
                }
            }
            ToolCategory::Other => {
                if is_active {
                    format!("调用 {count} 个工具")
                } else {
                    format!("调用了 {count} 个工具")
                }
            }
        };
    }

    let raw = match (cat, is_active) {
        (ToolCategory::Read, true) => {
            if count == 1 {
                "reading a file".to_string()
            } else {
                format!("reading {count} files")
            }
        }
        (ToolCategory::Read, false) => {
            if count == 1 {
                "read a file".to_string()
            } else {
                format!("read {count} files")
            }
        }
        (ToolCategory::Search, true) => {
            if count == 1 {
                "searching".to_string()
            } else {
                format!("searching {count} times")
            }
        }
        (ToolCategory::Search, false) => {
            if count == 1 {
                "searched once".to_string()
            } else {
                format!("searched {count} times")
            }
        }
        (ToolCategory::ListFiles, true) => {
            if count == 1 {
                "listing files".to_string()
            } else {
                format!("listing {count} folders")
            }
        }
        (ToolCategory::ListFiles, false) => {
            if count == 1 {
                "listed files".to_string()
            } else {
                format!("listed {count} folders")
            }
        }
        (ToolCategory::Edit, true) => {
            if count == 1 {
                "editing a file".to_string()
            } else {
                format!("editing {count} files")
            }
        }
        (ToolCategory::Edit, false) => {
            if count == 1 {
                "edited a file".to_string()
            } else {
                format!("edited {count} files")
            }
        }
        (ToolCategory::Shell, true) => {
            if count == 1 {
                "running a command".to_string()
            } else {
                format!("running {count} commands")
            }
        }
        (ToolCategory::Shell, false) => {
            if count == 1 {
                "ran a command".to_string()
            } else {
                format!("ran {count} commands")
            }
        }
        (ToolCategory::Web, true) => {
            if count == 1 {
                "fetching a page".to_string()
            } else {
                format!("fetching {count} pages")
            }
        }
        (ToolCategory::Web, false) => {
            if count == 1 {
                "fetched a page".to_string()
            } else {
                format!("fetched {count} pages")
            }
        }
        (ToolCategory::Mcp, true) => {
            if count == 1 {
                "calling an MCP tool".to_string()
            } else {
                format!("calling {count} MCP tools")
            }
        }
        (ToolCategory::Mcp, false) => {
            if count == 1 {
                "called an MCP tool".to_string()
            } else {
                format!("called {count} MCP tools")
            }
        }
        (ToolCategory::Subagent, true) => {
            if count == 1 {
                "running a subagent".to_string()
            } else {
                format!("running {count} subagents")
            }
        }
        (ToolCategory::Subagent, false) => {
            if count == 1 {
                "ran a subagent".to_string()
            } else {
                format!("ran {count} subagents")
            }
        }
        (ToolCategory::Todo, true) => "updating tasks".to_string(),
        (ToolCategory::Todo, false) => "updated tasks".to_string(),
        (ToolCategory::Other, true) => {
            if count == 1 {
                "calling a tool".to_string()
            } else {
                format!("calling {count} tools")
            }
        }
        (ToolCategory::Other, false) => {
            if count == 1 {
                "called a tool".to_string()
            } else {
                format!("called {count} tools")
            }
        }
    };

    if capitalize_en {
        let mut chars = raw.chars();
        match chars.next() {
            Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
            None => raw,
        }
    } else {
        raw
    }
}

/// 摘要末尾的失败/中断后缀计数（如 `" · 1 failed, 2 interrupted"`）。
pub fn format_tool_run_failure_suffix(
    failed_count: usize,
    interrupted_count: usize,
    is_zh: bool,
) -> Option<String> {
    let mut parts = Vec::new();
    if failed_count > 0 {
        if is_zh {
            parts.push(format!("{failed_count} 项失败"));
        } else {
            parts.push(format!("{failed_count} failed"));
        }
    }
    if interrupted_count > 0 {
        if is_zh {
            parts.push(format!("{interrupted_count} 项中断"));
        } else {
            parts.push(format!("{interrupted_count} interrupted"));
        }
    }
    if parts.is_empty() {
        None
    } else if is_zh {
        Some(format!(" · {}", parts.join("，")))
    } else {
        Some(format!(" · {}", parts.join(", ")))
    }
}

/// 任务清单相对上一版的增量变更类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanDeltaKind {
    Added,
    Started,
    Completed,
    Cancelled,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanDeltaEntry {
    pub kind: PlanDeltaKind,
    pub label: String,
}

/// 计算任务清单新旧版本间的增量行（Added / Started / Completed / Cancelled / Failed）。
pub fn diff_plan_steps(prev: &[PlanStep], next: &[PlanStep]) -> Vec<PlanDeltaEntry> {
    let mut prev_map: HashMap<&str, PlanStepStatus> = HashMap::with_capacity(prev.len());
    for step in prev {
        prev_map.insert(step.label.as_str(), step.status);
    }
    let mut out = Vec::new();
    for step in next {
        match prev_map.get(step.label.as_str()) {
            None => {
                let kind = match step.status {
                    PlanStepStatus::InProgress => PlanDeltaKind::Started,
                    PlanStepStatus::Completed => PlanDeltaKind::Completed,
                    PlanStepStatus::Cancelled => PlanDeltaKind::Cancelled,
                    PlanStepStatus::Failed => PlanDeltaKind::Failed,
                    PlanStepStatus::Pending => PlanDeltaKind::Added,
                };
                out.push(PlanDeltaEntry {
                    kind,
                    label: step.label.clone(),
                });
            }
            Some(&old_status) if old_status != step.status => {
                let kind = match step.status {
                    PlanStepStatus::InProgress => PlanDeltaKind::Started,
                    PlanStepStatus::Completed => PlanDeltaKind::Completed,
                    PlanStepStatus::Cancelled => PlanDeltaKind::Cancelled,
                    PlanStepStatus::Failed => PlanDeltaKind::Failed,
                    PlanStepStatus::Pending => PlanDeltaKind::Added,
                };
                out.push(PlanDeltaEntry {
                    kind,
                    label: step.label.clone(),
                });
            }
            _ => {}
        }
    }
    out
}

/// 构造规范的 unified diff 文本以便 `gpui_component::diff::DiffFile::parse_with` 精确渲染。
pub fn build_unified_file_patch(
    path: &str,
    old_path: Option<&str>,
    change_kind: DiffChangeKind,
    old_text: &str,
    new_text: &str,
    max_lines_per_side: usize,
) -> (String, usize, usize, bool) {
    let old_lines: Vec<&str> = if old_text.is_empty() {
        Vec::new()
    } else {
        old_text.lines().collect()
    };
    let new_lines: Vec<&str> = if new_text.is_empty() {
        Vec::new()
    } else {
        new_text.lines().collect()
    };
    let removed = old_lines.len();
    let added = new_lines.len();
    let truncated = removed > max_lines_per_side || added > max_lines_per_side;

    let display_old = old_path.unwrap_or(path);
    let mut patch = String::new();
    patch.push_str(&format!("diff --git a/{display_old} b/{path}\n"));
    match change_kind {
        DiffChangeKind::Added => {
            patch.push_str("new file mode 100644\n");
            patch.push_str("--- /dev/null\n");
            patch.push_str(&format!("+++ b/{path}\n"));
        }
        DiffChangeKind::Deleted => {
            patch.push_str("deleted file mode 100644\n");
            patch.push_str(&format!("--- a/{display_old}\n"));
            patch.push_str("+++ /dev/null\n");
        }
        DiffChangeKind::Renamed => {
            patch.push_str(&format!("rename from {display_old}\n"));
            patch.push_str(&format!("rename to {path}\n"));
            patch.push_str(&format!("--- a/{display_old}\n"));
            patch.push_str(&format!("+++ b/{path}\n"));
        }
        DiffChangeKind::Modified => {
            patch.push_str(&format!("--- a/{display_old}\n"));
            patch.push_str(&format!("+++ b/{path}\n"));
        }
    }

    let kept_old = removed.min(max_lines_per_side);
    let kept_new = added.min(max_lines_per_side);
    let old_start = if kept_old == 0 { 0 } else { 1 };
    let new_start = if kept_new == 0 { 0 } else { 1 };
    patch.push_str(&format!(
        "@@ -{old_start},{kept_old} +{new_start},{kept_new} @@\n"
    ));
    for line in old_lines.iter().take(kept_old) {
        patch.push('-');
        patch.push_str(line);
        patch.push('\n');
    }
    for line in new_lines.iter().take(kept_new) {
        patch.push('+');
        patch.push_str(line);
        patch.push('\n');
    }
    (patch, added, removed, truncated)
}

/// 将不带 `diff --git` / `@@` 头的原始 `+/-` 补丁片段规范为完整 unified diff，方便 `DiffFile::parse_with` 直接解析。
pub fn normalize_patch_for_diff_viewer(
    file_path: &str,
    old_path: Option<&str>,
    change_kind: DiffChangeKind,
    raw_patch: &str,
) -> String {
    let trimmed = raw_patch.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.contains("\n@@ ") || trimmed.starts_with("diff --git ") || trimmed.starts_with("--- ")
    {
        return raw_patch.to_string();
    }

    let mut old_count = 0usize;
    let mut new_count = 0usize;
    let mut body = String::new();
    for line in raw_patch.lines() {
        if line.starts_with('+') {
            new_count += 1;
            body.push_str(line);
            body.push('\n');
        } else if line.starts_with('-') {
            old_count += 1;
            body.push_str(line);
            body.push('\n');
        } else if line.starts_with(' ') {
            old_count += 1;
            new_count += 1;
            body.push_str(line);
            body.push('\n');
        } else {
            // 忽略截断提示等非 diff 行
        }
    }
    if body.is_empty() {
        return String::new();
    }
    let from = old_path.unwrap_or(file_path);
    let mut out = String::new();
    out.push_str(&format!("diff --git a/{from} b/{file_path}\n"));
    match change_kind {
        DiffChangeKind::Added => {
            out.push_str("--- /dev/null\n");
            out.push_str(&format!("+++ b/{file_path}\n"));
        }
        DiffChangeKind::Deleted => {
            out.push_str(&format!("--- a/{from}\n"));
            out.push_str("+++ /dev/null\n");
        }
        DiffChangeKind::Renamed | DiffChangeKind::Modified => {
            out.push_str(&format!("--- a/{from}\n"));
            out.push_str(&format!("+++ b/{file_path}\n"));
        }
    }
    let old_start = if old_count == 0 { 0 } else { 1 };
    let new_start = if new_count == 0 { 0 } else { 1 };
    out.push_str(&format!(
        "@@ -{old_start},{old_count} +{new_start},{new_count} @@\n"
    ));
    out.push_str(&body);
    out
}

/// 回合 diff 汇总中的单文件条目。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnDiffFileSummary {
    pub file_path: String,
    pub old_path: Option<String>,
    pub change_kind: DiffChangeKind,
    pub added_lines: usize,
    pub removed_lines: usize,
    pub patch: String,
    pub truncated: bool,
}

/// 回合级 diff 汇总（§5.3：Codex 用原生 `UnifiedPatch`，其余由编辑类工具聚合）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnDiffAggregate {
    pub files: Vec<TurnDiffFileSummary>,
    pub total_added: usize,
    pub total_removed: usize,
    pub is_partial: bool,
}

/// 按回合聚合所有文件变更：
/// 1. 若存在 Codex 原生 `TurnDiffRef::UnifiedPatch`，直接拆分为逐文件汇总；
/// 2. 否则从本回合内所有带 `file_diff` 的编辑类工具按文件路径合并，不借用前后工作区快照求差。
pub fn aggregate_turn_diffs(turn: &AgentTurn) -> Option<TurnDiffAggregate> {
    if let Some(TurnDiffRef::UnifiedPatch { patch }) = &turn.turn_diff {
        let parsed = parse_unified_patch_files(patch);
        if !parsed.is_empty() {
            let total_added = parsed.iter().map(|f| f.added_lines).sum();
            let total_removed = parsed.iter().map(|f| f.removed_lines).sum();
            let is_partial = parsed.iter().any(|f| f.truncated);
            return Some(TurnDiffAggregate {
                files: parsed,
                total_added,
                total_removed,
                is_partial,
            });
        }
    }

    let mut order: Vec<String> = Vec::new();
    let mut by_path: HashMap<String, TurnDiffFileSummary> = HashMap::new();
    let mut had_shell_calls = false;
    let mut had_edit_without_diff = false;

    for item in &turn.items {
        if let TimelineItem::ToolCall {
            category,
            file_diff,
            status,
            ..
        } = item
        {
            if matches!(status, ToolStatus::Denied) {
                continue;
            }
            if *category == ToolCategory::Shell {
                had_shell_calls = true;
            }
            if let Some(diff) = file_diff {
                let normalized = normalize_patch_for_diff_viewer(
                    &diff.file_path,
                    diff.old_path.as_deref(),
                    diff.change_kind,
                    &diff.preview_patch,
                );
                if let Some(existing) = by_path.get_mut(&diff.file_path) {
                    existing.added_lines += diff.added_lines;
                    existing.removed_lines += diff.removed_lines;
                    existing.truncated |= diff.truncated;
                    if !normalized.is_empty() {
                        if !existing.patch.is_empty() && !existing.patch.ends_with('\n') {
                            existing.patch.push('\n');
                        }
                        existing.patch.push_str(&normalized);
                    }
                    if diff.change_kind == DiffChangeKind::Deleted {
                        existing.change_kind = DiffChangeKind::Deleted;
                    }
                } else {
                    order.push(diff.file_path.clone());
                    by_path.insert(
                        diff.file_path.clone(),
                        TurnDiffFileSummary {
                            file_path: diff.file_path.clone(),
                            old_path: diff.old_path.clone(),
                            change_kind: diff.change_kind,
                            added_lines: diff.added_lines,
                            removed_lines: diff.removed_lines,
                            patch: normalized,
                            truncated: diff.truncated,
                        },
                    );
                }
            } else if *category == ToolCategory::Edit {
                had_edit_without_diff = true;
            }
        }
    }

    if order.is_empty() {
        return None;
    }

    let files: Vec<TurnDiffFileSummary> = order
        .into_iter()
        .filter_map(|p| by_path.remove(&p))
        .collect();
    let total_added = files.iter().map(|f| f.added_lines).sum();
    let total_removed = files.iter().map(|f| f.removed_lines).sum();
    let is_partial = had_edit_without_diff
        || files.iter().any(|f| f.truncated)
        || (had_shell_calls && turn.turn_diff.is_none());

    Some(TurnDiffAggregate {
        files,
        total_added,
        total_removed,
        is_partial,
    })
}

/// 将多文件 unified patch 拆成逐文件摘要，供回合汇总卡展示。
pub fn parse_unified_patch_files(patch: &str) -> Vec<TurnDiffFileSummary> {
    let mut chunks: Vec<String> = Vec::new();
    let mut current = String::new();
    for line in patch.lines() {
        if line.starts_with("diff --git ") && !current.is_empty() {
            chunks.push(std::mem::take(&mut current));
        }
        current.push_str(line);
        current.push('\n');
    }
    if !current.trim().is_empty() {
        chunks.push(current);
    }

    let mut out = Vec::new();
    for chunk in chunks {
        let mut old_path: Option<String> = None;
        let mut new_path: Option<String> = None;
        let mut is_new_file = false;
        let mut is_deleted_file = false;
        let mut is_renamed = false;
        let mut added = 0usize;
        let mut removed = 0usize;

        for line in chunk.lines() {
            if let Some(rest) = line.strip_prefix("rename from ") {
                old_path = Some(rest.trim().to_string());
                is_renamed = true;
            } else if let Some(rest) = line.strip_prefix("rename to ") {
                new_path = Some(rest.trim().to_string());
                is_renamed = true;
            } else if line.starts_with("new file mode") {
                is_new_file = true;
            } else if line.starts_with("deleted file mode") {
                is_deleted_file = true;
            } else if let Some(rest) = line.strip_prefix("--- ") {
                let p = rest.trim();
                if p == "/dev/null" {
                    is_new_file = true;
                } else if old_path.is_none() {
                    old_path = Some(p.strip_prefix("a/").unwrap_or(p).to_string());
                }
            } else if let Some(rest) = line.strip_prefix("+++ ") {
                let p = rest.trim();
                if p == "/dev/null" {
                    is_deleted_file = true;
                } else {
                    new_path = Some(p.strip_prefix("b/").unwrap_or(p).to_string());
                }
            } else if line.starts_with('+') && !line.starts_with("+++") {
                added += 1;
            } else if line.starts_with('-') && !line.starts_with("---") {
                removed += 1;
            }
        }

        let file_path = new_path
            .or_else(|| old_path.clone())
            .unwrap_or_else(|| "file".to_string());
        let change_kind = if is_renamed {
            DiffChangeKind::Renamed
        } else if is_new_file {
            DiffChangeKind::Added
        } else if is_deleted_file {
            DiffChangeKind::Deleted
        } else {
            DiffChangeKind::Modified
        };
        let keep_old = if change_kind == DiffChangeKind::Renamed {
            old_path
        } else {
            None
        };
        out.push(TurnDiffFileSummary {
            file_path,
            old_path: keep_old,
            change_kind,
            added_lines: added,
            removed_lines: removed,
            patch: chunk,
            truncated: false,
        });
    }
    out
}

/// 单个子代理及其归属子调用的汇总状态（D4 / §5.3）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubagentCallSummary {
    pub id: String,
    pub label: String,
    pub status: ToolStatus,
    pub duration_ms: Option<u64>,
    pub child_tool_count: usize,
    pub last_child_action: Option<String>,
    pub output_preview: String,
}

/// 从一个回合的条目中聚合每个顶层子代理（`ToolCategory::Subagent`）及归属其下的子工具（`parent_tool_use_id == Some(sub_id)`）。
///
/// 子代理自己的正文（带归属的 `AssistantText`）不进主回复，挂在这里：Task 还没有输出时，
/// `output_preview` 显示子代理最近一段正文。
pub fn collect_subagent_summaries(items: &[TimelineItem]) -> Vec<SubagentCallSummary> {
    let mut children_by_parent: HashMap<&str, Vec<&TimelineItem>> = HashMap::new();
    let mut latest_prose_by_parent: HashMap<&str, &str> = HashMap::new();
    for item in items {
        match item {
            TimelineItem::ToolCall {
                parent_tool_use_id: Some(parent),
                ..
            } => {
                children_by_parent
                    .entry(parent.as_str())
                    .or_default()
                    .push(item);
            }
            TimelineItem::AssistantText {
                markdown,
                parent_tool_use_id: Some(parent),
                ..
            } if !markdown.trim().is_empty() => {
                latest_prose_by_parent.insert(parent.as_str(), markdown.as_str());
            }
            _ => {}
        }
    }

    let mut out = Vec::new();
    for item in items {
        if let TimelineItem::ToolCall {
            id,
            category: ToolCategory::Subagent,
            name,
            summary,
            output_text,
            status,
            duration_ms,
            parent_tool_use_id: None,
            ..
        } = item
        {
            let kids = children_by_parent
                .get(id.as_str())
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let last_child_action = kids.last().and_then(|k| match k {
                TimelineItem::ToolCall {
                    name: kn,
                    summary: ks,
                    ..
                } => {
                    let s = ks.trim();
                    if s.is_empty() {
                        Some(kn.clone())
                    } else {
                        Some(format!("{kn}: {s}"))
                    }
                }
                _ => None,
            });
            let label = if summary.trim().is_empty() {
                name.clone()
            } else {
                summary.trim().to_string()
            };
            let output_preview = if output_text.trim().is_empty() {
                latest_prose_by_parent
                    .get(id.as_str())
                    .map(|s| s.trim().to_string())
                    .unwrap_or_default()
            } else {
                output_text.clone()
            };
            out.push(SubagentCallSummary {
                id: id.clone(),
                label,
                status: *status,
                duration_ms: *duration_ms,
                child_tool_count: kids.len(),
                last_child_action,
                output_preview,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_session::model::{InlineFileDiff, TurnStatus};

    #[test]
    fn tool_run_summary_preserves_first_seen_order_en_and_zh() {
        let cats = vec![
            ToolCategory::Read,
            ToolCategory::Search,
            ToolCategory::Read,
            ToolCategory::Read,
            ToolCategory::Search,
            ToolCategory::Shell,
        ];
        assert_eq!(
            format_tool_run_summary(&cats, 0, false, false),
            "Read 3 files, searched 2 times, and ran a command"
        );
        assert_eq!(
            format_tool_run_summary(&cats, 0, true, false),
            "Reading 3 files, searching 2 times, and running a command"
        );
        assert_eq!(
            format_tool_run_summary(&cats, 0, false, true),
            "读取了 3 个文件、搜索了 2 次并执行了 1 条命令"
        );
        assert_eq!(
            format_tool_run_summary(&cats, 0, true, true),
            "正在读取 3 个文件、搜索 2 次并执行 1 条命令"
        );
    }

    #[test]
    fn tool_run_failure_suffix_formats_failed_and_interrupted() {
        assert_eq!(format_tool_run_failure_suffix(0, 0, false), None);
        assert_eq!(
            format_tool_run_failure_suffix(1, 2, false).as_deref(),
            Some(" · 1 failed, 2 interrupted")
        );
        assert_eq!(
            format_tool_run_failure_suffix(1, 2, true).as_deref(),
            Some(" · 1 项失败，2 项中断")
        );
    }

    #[test]
    fn plan_diff_detects_added_started_and_completed_entries() {
        let prev = vec![
            PlanStep {
                label: "Read schema".into(),
                status: PlanStepStatus::InProgress,
            },
            PlanStep {
                label: "Write tests".into(),
                status: PlanStepStatus::Pending,
            },
        ];
        let next = vec![
            PlanStep {
                label: "Read schema".into(),
                status: PlanStepStatus::Completed,
            },
            PlanStep {
                label: "Write tests".into(),
                status: PlanStepStatus::InProgress,
            },
            PlanStep {
                label: "Update docs".into(),
                status: PlanStepStatus::Pending,
            },
        ];
        let delta = diff_plan_steps(&prev, &next);
        assert_eq!(
            delta,
            vec![
                PlanDeltaEntry {
                    kind: PlanDeltaKind::Completed,
                    label: "Read schema".into(),
                },
                PlanDeltaEntry {
                    kind: PlanDeltaKind::Started,
                    label: "Write tests".into(),
                },
                PlanDeltaEntry {
                    kind: PlanDeltaKind::Added,
                    label: "Update docs".into(),
                },
            ]
        );
    }

    #[test]
    fn aggregate_turn_diffs_merges_edits_without_snapshot_leakage() {
        let turn = AgentTurn {
            id: "t1".into(),
            seq: 1,
            status: TurnStatus::Completed,
            started_at_ms: 0,
            completed_at_ms: Some(1000),
            items: vec![
                TimelineItem::ToolCall {
                    id: "e1".into(),
                    category: ToolCategory::Edit,
                    name: "Edit".into(),
                    summary: "src/a.rs".into(),
                    input_json: String::new(),
                    output_text: String::new(),
                    file_diff: Some(InlineFileDiff {
                        file_path: "src/a.rs".into(),
                        old_path: None,
                        change_kind: DiffChangeKind::Modified,
                        added_lines: 3,
                        removed_lines: 1,
                        preview_patch: "-old\n+new1\n+new2\n+new3\n".into(),
                        truncated: false,
                    }),
                    status: ToolStatus::Completed,
                    exit_code: None,
                    duration_ms: Some(120),
                    started_at_ms: None,
                    parent_tool_use_id: None,
                },
                TimelineItem::ToolCall {
                    id: "e2".into(),
                    category: ToolCategory::Edit,
                    name: "Edit".into(),
                    summary: "src/a.rs".into(),
                    input_json: String::new(),
                    output_text: String::new(),
                    file_diff: Some(InlineFileDiff {
                        file_path: "src/a.rs".into(),
                        old_path: None,
                        change_kind: DiffChangeKind::Modified,
                        added_lines: 2,
                        removed_lines: 0,
                        preview_patch: "+extra1\n+extra2\n".into(),
                        truncated: false,
                    }),
                    status: ToolStatus::Completed,
                    exit_code: None,
                    duration_ms: Some(80),
                    started_at_ms: None,
                    parent_tool_use_id: None,
                },
                TimelineItem::ToolCall {
                    id: "e3".into(),
                    category: ToolCategory::Edit,
                    name: "Write".into(),
                    summary: "src/b.rs".into(),
                    input_json: String::new(),
                    output_text: String::new(),
                    file_diff: Some(InlineFileDiff {
                        file_path: "src/b.rs".into(),
                        old_path: None,
                        change_kind: DiffChangeKind::Added,
                        added_lines: 10,
                        removed_lines: 0,
                        preview_patch: "+fn b() {}\n".into(),
                        truncated: false,
                    }),
                    status: ToolStatus::Completed,
                    exit_code: None,
                    duration_ms: Some(50),
                    started_at_ms: None,
                    parent_tool_use_id: None,
                },
            ],
            turn_diff: None,
            cost_usd: None,
            cli_anchor: None,
        };

        let agg = aggregate_turn_diffs(&turn).expect("aggregated turn diff");
        assert_eq!(agg.files.len(), 2);
        assert_eq!(agg.total_added, 15);
        assert_eq!(agg.total_removed, 1);
        assert!(!agg.is_partial);
        assert_eq!(agg.files[0].file_path, "src/a.rs");
        assert_eq!(agg.files[0].added_lines, 5);
        assert!(agg.files[0].patch.contains("@@ "));
    }

    #[test]
    fn collect_subagent_summaries_groups_child_tool_calls_by_parent_id() {
        let items = vec![
            TimelineItem::ToolCall {
                id: "sub-1".into(),
                category: ToolCategory::Subagent,
                name: "Task".into(),
                summary: "Explore auth module".into(),
                input_json: String::new(),
                output_text: "Found 3 entrypoints".into(),
                file_diff: None,
                status: ToolStatus::Completed,
                exit_code: None,
                duration_ms: Some(4200),
                started_at_ms: None,
                parent_tool_use_id: None,
            },
            TimelineItem::ToolCall {
                id: "child-1".into(),
                category: ToolCategory::Read,
                name: "Read".into(),
                summary: "src/auth.rs".into(),
                input_json: String::new(),
                output_text: String::new(),
                file_diff: None,
                status: ToolStatus::Completed,
                exit_code: None,
                duration_ms: Some(20),
                started_at_ms: None,
                parent_tool_use_id: Some("sub-1".into()),
            },
        ];
        let subs = collect_subagent_summaries(&items);
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0].label, "Explore auth module");
        assert_eq!(subs[0].child_tool_count, 1);
        assert_eq!(subs[0].last_child_action.as_deref(), Some("Read: src/auth.rs"));
    }

    /// 子代理的正文挂在它的 Task 下：Task 还没输出时预览显示子代理最近一段正文。
    #[test]
    fn subagent_prose_attaches_to_its_task_call() {
        let task = |output: &str| TimelineItem::ToolCall {
            id: "sub-1".into(),
            category: ToolCategory::Subagent,
            name: "Task".into(),
            summary: "Explore".into(),
            input_json: String::new(),
            output_text: output.into(),
            file_diff: None,
            status: ToolStatus::Running,
            exit_code: None,
            duration_ms: None,
            started_at_ms: None,
            parent_tool_use_id: None,
        };
        let prose = |id: &str, text: &str| TimelineItem::AssistantText {
            id: id.into(),
            markdown: text.into(),
            finished: true,
            parent_tool_use_id: Some("sub-1".into()),
        };
        let items = vec![task(""), prose("p1", "looking"), prose("p2", " found it ")];
        assert_eq!(collect_subagent_summaries(&items)[0].output_preview, "found it");
        let items = vec![task("final report"), prose("p1", "looking")];
        assert_eq!(collect_subagent_summaries(&items)[0].output_preview, "final report");
    }
}
