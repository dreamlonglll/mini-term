//! Claude Code 上下文窗口用量状态机（对齐 stablyai/orca `ClaudeContextFacts` + 本仓 `autoCompactWindow` 优先覆盖）。
//!
//! 职责：
//! 1. 回合中监听主线 `assistant` 帧 `message.usage` 产出 `Estimate`（忽略子代理和全 0 合成响应）；
//! 2. 回合 `result` 结算时用主线精确匹配的 `modelUsage` 推窗口（不无脑 `.max()`），并触发 `get_context_usage` 权威报告；
//! 3. `compact_boundary` 立即发 `Unknown` 并拉取新报告；`conversation_reset` / `clear` 发 `Unknown`；
//! 4. `set_model` 或运行中 `response.model` 突变时标为 `Stale` + `Unknown`，在拿到新窗口（或 `[1m]` hint）前暂扣 `Estimate`；
//! 5. CLI 版本 `>= 2.1.304` 且回合中首次有 `Estimate` 但未知窗口时，允许发起一次回合中 `get_context_usage`；
//! 6. 保留本仓 `claude_autocompact` 优先覆盖（封顶到模型原始窗口）；未覆盖时沿用 CLI 回报的 `percentage`，收窄分母时按生效窗口重算百分比。

use std::path::PathBuf;

use mt_app_core::agent_session::{
    ContextUsageCategory, ContextUsageUpdate, MAX_CONTEXT_CATEGORIES,
    MAX_CONTEXT_CATEGORY_NAME_CHARS, MAX_CONTEXT_MODEL_ID_CHARS, rounded_context_percentage,
};
use serde_json::Value;

use super::claude_autocompact::{normalize_model, resolve_autocompact_window};

/// 从该版本起，Claude CLI 的 `get_context_usage` 不再把用户输入 / 打断排到它后面（orca `CLAUDE_UNQUEUED_CONTEXT_CHECK_FIRST_VERSION`）。
const UNQUEUED_CONTEXT_CHECK_FIRST_VERSION: (u64, u64, u64) = (2, 1, 304);

/// 单次异步 `get_context_usage` 请求的回执凭证（用于防过期竞态）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ContextReportRequest {
    pub asked_at: u64,
    pub req_seq: u64,
}

/// 一次状态推进产出的上下文更新事件及可选的异步报告请求。
#[derive(Debug, Default)]
pub(crate) struct ContextTrackerOutput {
    pub updates: Vec<ContextUsageUpdate>,
    pub request_report: Option<ContextReportRequest>,
}

/// 解析自 Claude `control_request { subtype: "get_context_usage", detail: "summary" }` 的结构化报告。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ClaudeContextReport {
    pub model: String,
    pub used_tokens: u64,
    pub raw_window_tokens: u64,
    pub raw_percentage: Option<i32>,
    pub auto_compact_at: Option<u64>,
    pub categories: Vec<ContextUsageCategory>,
}

#[derive(Debug, Default, PartialEq, Eq)]
enum ServedModel {
    #[default]
    Unset,
    Known(String),
    Stale,
}

/// 主线模型的自动压缩窗口：按「进程 × 模型」解析一次，再用 CLI 上报的模型原始窗口封顶。
#[derive(Debug, Default)]
pub(crate) struct AutoCompactState {
    pub cwd: Option<PathBuf>,
    model: Option<String>,
    /// 用户显式设置的 `autoCompactWindow`（`None` = 未设置 / `auto` / 关了自动压缩）。
    window: Option<u64>,
    /// CLI 报出的模型原始窗口上限，用于对 `window` 封顶。
    pub model_window: Option<u64>,
}

impl AutoCompactState {
    pub fn observe_model(&mut self, raw: &str) {
        let Some(cwd) = self.cwd.as_deref() else {
            return;
        };
        let model = normalize_model(raw);
        // `<synthetic>` 是 CLI 自己合成的消息（API 报错 / 中断），不代表换了模型
        if model.is_empty() || model.starts_with('<') || self.model.as_deref() == Some(&model) {
            return;
        }
        self.window = resolve_autocompact_window(cwd, &model);
        self.model = Some(model);
        self.model_window = None;
    }

    /// 生效的用户自动压缩窗口（封顶到已观测到的模型原始窗口）；未设置则返回 `None`。
    pub fn effective(&self) -> Option<u64> {
        let window = self.window?;
        Some(self.model_window.map_or(window, |mw| window.min(mw)))
    }
}

/// Claude Code 进程级上下文状态跟踪器（对齐 orca `ClaudeContextFacts`）。
#[derive(Debug, Default)]
pub(crate) struct ClaudeContextTracker {
    /// 每次写入或暂扣新的 `used` 读数时递增，防止晚到的旧 `report` 覆写新估算。
    used_counts: u64,
    /// 每次发起 `get_context_usage` 递增；后发先至时丢弃旧答复。
    report_req_seq: u64,
    init_model: Option<String>,
    response_model: Option<String>,
    served_model: ServedModel,
    /// 收到权威 `report` 后置 `true`，不再让 `result.modelUsage` 反向覆盖窗口，直到下次 init / 换模型。
    window_reported: bool,
    /// 显式 `[1m]` 后缀或上次 `report` 给出的原始窗口提示。
    window_hint: Option<u64>,
    /// 当前已知的生效窗口（用于判断回合中是否仍缺窗口）。
    known_window_tokens: Option<u64>,
    /// 每个进程连接内最多在回合中主动请求一次无窗查窗。
    window_asked: bool,
    /// CLI 版本是否支持回合中不阻塞地调 `get_context_usage`（`>= 2.1.304`）。
    asks_mid_turn: bool,
    pub autocompact: AutoCompactState,
}

impl ClaudeContextTracker {
    pub fn with_cwd(cwd: Option<PathBuf>) -> Self {
        Self {
            autocompact: AutoCompactState {
                cwd,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    /// 启动参数显式指定模型时记录初始提示（不发 Unknown，不标记 Stale）。
    pub fn on_launch_model(&mut self, model: &str) {
        self.autocompact.observe_model(model);
        self.window_hint = claude_context_window_hint(model);
        self.known_window_tokens = self.autocompact.effective().or(self.window_hint);
    }

    /// 处理主线 `system/init` 帧。
    pub fn on_init(&mut self, model: Option<&str>, cli_version: Option<&str>) {
        if let Some(ver) = cli_version {
            self.asks_mid_turn = claude_checks_context_without_queueing(ver);
        }
        if let Some(m) = valid_model_id(model) {
            self.init_model = Some(m.clone());
            self.response_model = None;
            self.window_reported = false;
            self.autocompact.observe_model(&m);
            if let Some(hint) = claude_context_window_hint(&m) {
                self.window_hint = Some(hint);
            }
            self.known_window_tokens = self.autocompact.effective().or(self.window_hint);
        }
    }

    /// 用户通过 `set_model` 切换模型并被 CLI 确认后调用。
    pub fn on_model_switched(&mut self, new_model: &str) -> ContextTrackerOutput {
        let mut out = self.mark_model_changed(true);
        self.autocompact.observe_model(new_model);
        self.window_hint = claude_context_window_hint(new_model);
        self.known_window_tokens = self.autocompact.effective().or(self.window_hint);
        // 若已知新模型生效窗口（如设了 autoCompactWindow 或带 [1m]），补发 WindowOnly 便于首轮立即有窗
        if let Some(win) = self.known_window_tokens {
            out.updates
                .push(ContextUsageUpdate::WindowOnly { window_tokens: win });
        }
        out
    }

    /// 处理主线 `assistant` 帧中的 `message.usage` 与 `message.model`（调用方需先过滤 `parent_tool_use_id.is_none()`）。
    pub fn on_assistant_response(
        &mut self,
        response_model: Option<&str>,
        ctx_used: u64,
    ) -> ContextTrackerOutput {
        let mut out = ContextTrackerOutput::default();
        if ctx_used == 0 {
            return out;
        }
        let model = valid_model_id(response_model).filter(|m| !m.starts_with('<'));
        if let Some(m) = model.as_deref() {
            self.response_model = Some(m.to_string());
        }

        // 先检查是否发生模型切换（或在换模型后的 Stale 窗口期）
        let mut explicit_window: Option<u64> = None;
        match &self.served_model {
            ServedModel::Stale => {
                if let Some(m) = model.as_deref() {
                    self.autocompact.observe_model(m);
                }
                let hint = self.autocompact.effective().or(self.window_hint);
                let Some(win) = hint else {
                    // 换模型后拿到新窗口前暂扣 estimate，防拿新模型用量除以旧窗口
                    self.used_counts += 1;
                    return out;
                };
                explicit_window = Some(win);
                self.served_model = ServedModel::Unset;
            }
            ServedModel::Known(prev) => {
                if let Some(m) = model.as_deref()
                    && !same_served_model(prev, m)
                {
                    // 例如批准 Plan 时 CLI 在不发新 init 的情况下切换了模型
                    let mut switched = self.mark_model_changed(true);
                    self.autocompact.observe_model(m);
                    self.window_hint = claude_context_window_hint(m);
                    self.known_window_tokens = self.autocompact.effective().or(self.window_hint);
                    if let Some(win) = self.known_window_tokens {
                        switched
                            .updates
                            .push(ContextUsageUpdate::WindowOnly { window_tokens: win });
                    }
                    return switched;
                }
            }
            ServedModel::Unset => {}
        }

        if let Some(m) = model {
            self.autocompact.observe_model(&m);
            self.served_model = ServedModel::Known(m);
        }

        let effective_window = explicit_window
            .or_else(|| self.autocompact.effective())
            .or(self.window_hint);
        if let Some(win) = effective_window {
            self.known_window_tokens = Some(win);
        }

        self.used_counts += 1;
        out.updates.push(ContextUsageUpdate::Estimate {
            used_tokens: ctx_used,
            window_tokens: effective_window,
        });

        // CLI >= 2.1.304 且仍不知道窗口时，回合中主动查一次，不必等回合结束才能画环
        if self.known_window_tokens.is_none() && self.asks_mid_turn && !self.window_asked {
            self.window_asked = true;
            out.request_report = Some(self.next_report_request());
        }
        out
    }

    /// 处理主线 `result` 帧：按主线模型精确提取 `modelUsage` 窗口并拉取一次权威 `get_context_usage` 报告。
    pub fn on_result(&mut self, msg: &Value) -> ContextTrackerOutput {
        let mut out = ContextTrackerOutput::default();
        if !self.window_reported
            && let Some(raw_win) = claude_context_window_from_result(
                msg,
                self.init_model.as_deref(),
                self.response_model.as_deref(),
            )
        {
            self.autocompact.model_window = Some(raw_win);
            let effective = self.autocompact.effective().unwrap_or(raw_win);
            if self.served_model == ServedModel::Stale {
                self.served_model = ServedModel::Unset;
            }
            self.known_window_tokens = Some(effective);
            out.updates.push(ContextUsageUpdate::WindowOnly {
                window_tokens: effective,
            });
        }
        out.request_report = Some(self.next_report_request());
        out
    }

    /// 遇到 `system/compact_boundary` / `context_compacted`：清空旧用量并拉取压缩后的权威报告。
    pub fn on_compact_boundary(&mut self) -> ContextTrackerOutput {
        self.used_counts += 1;
        ContextTrackerOutput {
            updates: vec![ContextUsageUpdate::Unknown {
                clear_window: false,
            }],
            request_report: Some(self.next_report_request()),
        }
    }

    /// 遇到 `conversation_reset` / `system/clear|context_cleared|session_cleared`：清空旧用量（保留窗口）。
    pub fn on_conversation_reset(&mut self) -> ContextTrackerOutput {
        self.used_counts += 1;
        ContextTrackerOutput {
            updates: vec![ContextUsageUpdate::Unknown {
                clear_window: false,
            }],
            request_report: None,
        }
    }

    /// 收到异步 `get_context_usage` 响应时归约。
    pub fn on_report(
        &mut self,
        report: ClaudeContextReport,
        req: ContextReportRequest,
    ) -> Vec<ContextUsageUpdate> {
        // 后发先至：丢弃被新请求取代的旧答复
        if req.req_seq != self.report_req_seq {
            return Vec::new();
        }
        self.autocompact.observe_model(&report.model);
        self.autocompact.model_window = Some(report.raw_window_tokens);
        let effective_window = self
            .autocompact
            .effective()
            .unwrap_or(report.raw_window_tokens);

        if self.served_model == ServedModel::Stale {
            self.served_model = ServedModel::Unset;
        }
        self.window_reported = true;
        self.window_hint = Some(report.raw_window_tokens);
        self.known_window_tokens = Some(effective_window);

        // 发起报告请求后已有更新的用量读数 / 压缩 / 重置：只采纳窗口，不拿旧报告覆盖更新的 used
        if req.asked_at != self.used_counts {
            return vec![ContextUsageUpdate::WindowOnly {
                window_tokens: effective_window,
            }];
        }

        self.used_counts += 1;
        // 若用户设置的 autoCompactWindow 收窄了分母，按生效窗口重算百分比；否则信任 CLI 回报的 percentage
        let percentage = if effective_window != report.raw_window_tokens {
            Some(rounded_context_percentage(
                report.used_tokens,
                effective_window,
            ))
        } else {
            report.raw_percentage.or_else(|| {
                Some(rounded_context_percentage(
                    report.used_tokens,
                    effective_window,
                ))
            })
        };

        vec![ContextUsageUpdate::Report {
            used_tokens: report.used_tokens,
            window_tokens: effective_window,
            percentage,
            categories: report.categories,
            auto_compact_at: report.auto_compact_at,
        }]
    }

    fn mark_model_changed(&mut self, request_report: bool) -> ContextTrackerOutput {
        self.served_model = ServedModel::Stale;
        self.window_reported = false;
        self.window_hint = None;
        self.known_window_tokens = None;
        self.used_counts += 1;
        ContextTrackerOutput {
            updates: vec![ContextUsageUpdate::Unknown { clear_window: true }],
            request_report: request_report.then(|| self.next_report_request()),
        }
    }

    fn next_report_request(&mut self) -> ContextReportRequest {
        self.report_req_seq += 1;
        ContextReportRequest {
            asked_at: self.used_counts,
            req_seq: self.report_req_seq,
        }
    }
}

/// 仅对显式带 `[1m]` 后缀的模型给出 1M 窗口提示；裸模型名不猜（对齐 orca `claudeContextWindowHint`）。
pub(crate) fn claude_context_window_hint(model: &str) -> Option<u64> {
    let trimmed = model.trim();
    if trimmed.len() >= 4 && trimmed[trimmed.len() - 4..].eq_ignore_ascii_case("[1m]") {
        Some(1_000_000)
    } else {
        None
    }
}

/// 解析 `claude_code_version` 是否达到 `2.1.304`（不阻塞队列地执行 `get_context_usage`）。
pub(crate) fn claude_checks_context_without_queueing(version: &str) -> bool {
    parse_semver_triple(version).is_some_and(|v| v >= UNQUEUED_CONTEXT_CHECK_FIRST_VERSION)
}

fn parse_semver_triple(raw: &str) -> Option<(u64, u64, u64)> {
    // 兼容 "2.1.340" 或 "2.1.340 (Claude Code)" / "2.1.340-beta.1"
    let token = raw
        .split(|c: char| !c.is_ascii_digit() && c != '.')
        .find(|part| part.matches('.').count() >= 2)?;
    let mut parts = token.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    Some((major, minor, patch))
}

/// 提取模型基名（小写、去 `[1m]` 后缀、去厂商前缀与 8 位日期尾巴），用于对齐 `initModel` 与 `responseModel`。
fn base_model_id(raw: &str) -> String {
    let mut s = normalize_model(raw);
    if let Some((_, rest)) = s.rsplit_once('/') {
        s = rest.to_string();
    }
    if let Some(idx) = s.find('@') {
        s.truncate(idx);
    }
    // 去掉 `-v1:0` 等后缀
    if let Some(idx) = s.find(':') {
        s.truncate(idx);
    }
    // 去掉末尾 `-YYYYMMDD` 8 位日期
    if s.len() > 9 {
        let tail = &s[s.len() - 9..];
        if tail.starts_with('-') && tail[1..].bytes().all(|b| b.is_ascii_digit()) {
            s.truncate(s.len() - 9);
        }
    }
    s
}

fn same_served_model(left: &str, right: &str) -> bool {
    left.trim().eq_ignore_ascii_case(right.trim())
}

fn valid_model_id(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim();
    if s.is_empty() || s.chars().count() > MAX_CONTEXT_MODEL_ID_CHARS {
        None
    } else {
        Some(s.to_string())
    }
}

/// 当 `opusplan` 等模式导致 init 模型与实际响应模型家族不一致时，不让 init 模型覆盖响应模型（对齐 orca `claudeMatchingInitModel`）。
fn matching_init_model<'a>(
    init_model: Option<&'a str>,
    response_model: Option<&'a str>,
) -> Option<&'a str> {
    let init = init_model?;
    let Some(resp) = response_model else {
        return Some(init);
    };
    if base_model_id(init) != base_model_id(resp) {
        return None;
    }
    Some(init)
}

/// 从 `result.modelUsage` 选择主线模型的原始上下文窗口（对齐 orca `claudeContextWindowFromResult`）。
///
/// `modelUsage` 同时包含子代理与侧调用的模型，因此：
/// 1. 若有条目键名精确等于 `matching_init_model`（保留 `[1m]` 后缀），优先选它；
/// 2. 否则按 `base_model_id` 匹配 `response_model ?? matching_init_model`；
/// 3. 仍无匹配时回退取所有条目中的最大 `contextWindow`。
pub(crate) fn claude_context_window_from_result(
    msg: &Value,
    init_model: Option<&str>,
    response_model: Option<&str>,
) -> Option<u64> {
    let map = msg.get("modelUsage").and_then(Value::as_object)?;
    struct Entry<'a> {
        key: &'a str,
        window: u64,
        bases: Vec<String>,
    }
    let entries: Vec<Entry<'_>> = map
        .iter()
        .filter_map(|(key, val)| {
            if key.trim() != key.as_str()
                || key.is_empty()
                || key.chars().count() > MAX_CONTEXT_MODEL_ID_CHARS
            {
                return None;
            }
            let window = val
                .get("contextWindow")
                .or_else(|| val.get("context_window"))
                .and_then(Value::as_u64)
                .filter(|&w| w > 0)?;
            let mut bases = vec![base_model_id(key)];
            if let Some(canon) = valid_model_id(val.get("canonicalModel").and_then(Value::as_str)) {
                bases.push(base_model_id(&canon));
            }
            Some(Entry { key, window, bases })
        })
        .collect();
    if entries.is_empty() {
        return None;
    }

    let matched_init = matching_init_model(init_model, response_model);

    // 1. 精确匹配 initModel key（可区分同模型的 200k vs [1m]）
    if let Some(init) = matched_init {
        let exact_max = entries
            .iter()
            .filter(|e| e.key == init)
            .map(|e| e.window)
            .max();
        if exact_max.is_some() {
            return exact_max;
        }
    }

    // 2. 按基模型名匹配 responseModel ?? matchingInitModel
    if let Some(target_base) = response_model.or(matched_init).map(base_model_id) {
        let named_max = entries
            .iter()
            .filter(|e| e.bases.iter().any(|b| b == &target_base))
            .map(|e| e.window)
            .max();
        if named_max.is_some() {
            return named_max;
        }
    }

    // 3. 兜底取最大
    entries.iter().map(|e| e.window).max()
}

/// 解析 `control_request { subtype: "get_context_usage" }` 返回体（对齐 orca `claudeContextReportFromControl`）。
pub(crate) fn parse_claude_context_report(val: &Value) -> Option<ClaudeContextReport> {
    let obj = val.as_object()?;
    let model = valid_model_id(obj.get("model").and_then(Value::as_str))?;
    let used_tokens = nonneg_count(obj.get("totalTokens"))?;
    let raw_window_tokens =
        positive_count(obj.get("rawMaxTokens")).or_else(|| positive_count(obj.get("maxTokens")))?;

    let mut categories = Vec::new();
    if let Some(rows) = obj.get("categories").and_then(Value::as_array) {
        for entry in rows.iter().take(MAX_CONTEXT_CATEGORIES) {
            let Some(eobj) = entry.as_object() else {
                continue;
            };
            let Some(name) = normalize_category_name(eobj.get("name").and_then(Value::as_str))
            else {
                continue;
            };
            let Some(tokens) = nonneg_count(eobj.get("tokens")) else {
                continue;
            };
            let deferred = eobj.get("isDeferred").and_then(Value::as_bool) == Some(true);
            categories.push(ContextUsageCategory {
                name,
                tokens,
                deferred,
            });
        }
    }

    let auto_compact_at = if obj.get("isAutoCompactEnabled").and_then(Value::as_bool) == Some(true)
    {
        nonneg_count(obj.get("autoCompactThreshold"))
    } else {
        None
    };

    let raw_percentage = obj
        .get("percentage")
        .and_then(Value::as_f64)
        .filter(|p| p.is_finite() && *p >= 0.0)
        .map(|p| p.round().clamp(0.0, i32::MAX as f64) as i32);

    Some(ClaudeContextReport {
        model,
        used_tokens,
        raw_window_tokens,
        raw_percentage,
        auto_compact_at,
        categories,
    })
}

fn nonneg_count(val: Option<&Value>) -> Option<u64> {
    let v = val?;
    if let Some(u) = v.as_u64() {
        return Some(u);
    }
    let f = v.as_f64()?;
    if f.is_finite() && f >= 0.0 {
        Some(f.round() as u64)
    } else {
        None
    }
}

fn positive_count(val: Option<&Value>) -> Option<u64> {
    nonneg_count(val).filter(|&n| n > 0)
}

fn normalize_category_name(raw: Option<&str>) -> Option<String> {
    let collapsed = raw?.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() || collapsed.chars().count() > MAX_CONTEXT_CATEGORY_NAME_CHARS {
        None
    } else {
        Some(collapsed)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn hint_only_accepts_explicit_1m_suffix() {
        assert_eq!(
            claude_context_window_hint("claude-opus-4-6[1m]"),
            Some(1_000_000)
        );
        assert_eq!(claude_context_window_hint("sonnet[1M]"), Some(1_000_000));
        assert_eq!(claude_context_window_hint("claude-opus-4-6"), None);
        assert_eq!(claude_context_window_hint("claude-sonnet-4-5"), None);
    }

    #[test]
    fn mid_turn_version_gate_matches_orca() {
        assert!(!claude_checks_context_without_queueing("2.1.303"));
        assert!(claude_checks_context_without_queueing("2.1.304"));
        assert!(claude_checks_context_without_queueing(
            "2.1.340 (Claude Code)"
        ));
        assert!(!claude_checks_context_without_queueing("invalid"));
    }

    #[test]
    fn model_usage_picks_main_thread_window_instead_of_subagent_max() {
        let msg = json!({
            "modelUsage": {
                "claude-haiku-4-5[1m]": { "contextWindow": 1_000_000 },
                "claude-opus-4-6": { "contextWindow": 200_000 }
            }
        });
        assert_eq!(
            claude_context_window_from_result(
                &msg,
                Some("claude-opus-4-6"),
                Some("claude-opus-4-6-20260501")
            ),
            Some(200_000)
        );
    }

    #[test]
    fn model_usage_prefers_exact_init_key_for_1m_variant() {
        let msg = json!({
            "modelUsage": {
                "claude-sonnet-4-6": { "contextWindow": 200_000 },
                "claude-sonnet-4-6[1m]": { "contextWindow": 1_000_000 }
            }
        });
        assert_eq!(
            claude_context_window_from_result(
                &msg,
                Some("claude-sonnet-4-6[1m]"),
                Some("claude-sonnet-4-6")
            ),
            Some(1_000_000)
        );
    }

    #[test]
    fn model_usage_ignores_mismatched_init_under_opusplan() {
        let msg = json!({
            "modelUsage": {
                "claude-sonnet-4-6[1m]": { "contextWindow": 1_000_000 },
                "claude-opus-4-6": { "contextWindow": 200_000 }
            }
        });
        assert_eq!(
            claude_context_window_from_result(
                &msg,
                Some("claude-sonnet-4-6[1m]"),
                Some("claude-opus-4-6")
            ),
            Some(200_000)
        );
    }

    #[test]
    fn parse_report_prefers_raw_max_tokens_and_preserves_deferred_categories() {
        let val = json!({
            "model": "claude-opus-4-6",
            "totalTokens": 18600,
            "rawMaxTokens": 1000000,
            "maxTokens": 960000,
            "percentage": 2,
            "isAutoCompactEnabled": true,
            "autoCompactThreshold": 800000,
            "categories": [
                { "name": "System  prompt", "tokens": 6000 },
                { "name": "Messages", "tokens": 12600 },
                { "name": "MCP tools", "tokens": 15000, "isDeferred": true }
            ]
        });
        let report = parse_claude_context_report(&val).expect("valid report");
        assert_eq!(report.raw_window_tokens, 1_000_000);
        assert_eq!(report.used_tokens, 18_600);
        assert_eq!(report.raw_percentage, Some(2));
        assert_eq!(report.auto_compact_at, Some(800_000));
        assert_eq!(report.categories.len(), 3);
        assert_eq!(report.categories[0].name, "System prompt");
        assert!(report.categories[2].deferred);
    }

    #[test]
    fn stale_model_switch_holds_estimates_until_new_window_and_drops_stale_report_used() {
        let mut tracker = ClaudeContextTracker::with_cwd(None);
        tracker.on_init(Some("claude-sonnet-4-6"), Some("2.1.340"));

        // 首次有 estimate 但无窗口：CLI >= 2.1.304 触发一次回合中查窗
        let o1 = tracker.on_assistant_response(Some("claude-sonnet-4-6"), 25_000);
        assert!(matches!(
            o1.updates.as_slice(),
            [ContextUsageUpdate::Estimate {
                used_tokens: 25_000,
                window_tokens: None
            }]
        ));
        let req1 = o1.request_report.expect("should ask mid-turn");

        // 期间又来了更新的 estimate，used_counts 前进
        let o2 = tracker.on_assistant_response(Some("claude-sonnet-4-6"), 40_000);
        assert!(o2.request_report.is_none(), "同一进程最多一次回合中查窗");

        // req1 晚到：只保留 window，不覆写更新的 used=40_000
        let late = tracker.on_report(
            ClaudeContextReport {
                model: "claude-sonnet-4-6".into(),
                used_tokens: 25_000,
                raw_window_tokens: 200_000,
                raw_percentage: Some(13),
                auto_compact_at: None,
                categories: vec![],
            },
            req1,
        );
        assert_eq!(
            late,
            vec![ContextUsageUpdate::WindowOnly {
                window_tokens: 200_000
            }]
        );

        // 用户切换到一个裸模型：清窗口并标 Stale
        let sw = tracker.on_model_switched("claude-opus-4-6");
        assert!(matches!(
            sw.updates.as_slice(),
            [ContextUsageUpdate::Unknown { clear_window: true }]
        ));
        let req2 = sw.request_report.expect("switch should ask report");

        // 在新报告到来之前，暂扣新 estimate（防拿新用量除以旧窗口）
        let held = tracker.on_assistant_response(Some("claude-opus-4-6"), 45_000);
        assert!(held.updates.is_empty());

        // 报告到达，按 asked_at 不一致只落窗口，再解除 Stale
        let after_req2 = tracker.on_report(
            ClaudeContextReport {
                model: "claude-opus-4-6".into(),
                used_tokens: 45_000,
                raw_window_tokens: 1_000_000,
                raw_percentage: Some(5),
                auto_compact_at: None,
                categories: vec![],
            },
            req2,
        );
        assert_eq!(
            after_req2,
            vec![ContextUsageUpdate::WindowOnly {
                window_tokens: 1_000_000
            }]
        );
    }

    #[test]
    fn autocompact_narrowing_recomputes_percentage_while_keeping_categories() {
        let dir = std::env::temp_dir().join(format!(
            "mt-claude-ctx-ac-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join(".claude")).unwrap();
        std::fs::write(
            dir.join(".claude/settings.local.json"),
            r#"{"autoCompactWindow": 150000}"#,
        )
        .unwrap();

        let mut tracker = ClaudeContextTracker::with_cwd(Some(dir.clone()));
        tracker.on_init(Some("claude-opus-4-6"), Some("2.1.340"));
        let res = tracker.on_result(&json!({
            "modelUsage": { "claude-opus-4-6": { "contextWindow": 1_000_000 } }
        }));
        let req = res.request_report.expect("result asks report");
        let updates = tracker.on_report(
            ClaudeContextReport {
                model: "claude-opus-4-6".into(),
                used_tokens: 75_000,
                raw_window_tokens: 1_000_000,
                raw_percentage: Some(8),
                auto_compact_at: Some(150_000),
                categories: vec![ContextUsageCategory {
                    name: "Messages".into(),
                    tokens: 60_000,
                    deferred: false,
                }],
            },
            req,
        );
        assert_eq!(
            updates,
            vec![ContextUsageUpdate::Report {
                used_tokens: 75_000,
                window_tokens: 150_000,
                // 75k / 150k = 50%，而非 CLI 按 1M 算出的 8%
                percentage: Some(50),
                categories: vec![ContextUsageCategory {
                    name: "Messages".into(),
                    tokens: 60_000,
                    deferred: false,
                }],
                auto_compact_at: Some(150_000),
            }]
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
