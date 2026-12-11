//! GUI AI 会话上下文窗口用量与百分比纯逻辑（对齐 stablyai/orca）。
//!
//! 核心口径：
//! - 「已用（`used`）」与「窗口上限（`window`）」拆成两个独立事实，分别演进；
//! - 区分四态：`Report`（CLI 权威报告，含可选分类明细）、`Estimate`（主线响应输入侧估算）、
//!   `Percentage`（provider 仅报百分比）、`Unknown`（压缩 / 清空 / 切模型 / 缺窗口时显式置空）；
//! - 宁缺毋猜：`Estimate` 缺少可信窗口或状态为 `Unknown` 时返回 `None`（隐藏环），不按模型名猜默认窗口；
//! - 百分比四舍五入且**不钳位**（超限时如实输出 `>100%`），只有进度弧 / 进度条填充比例钳位在 `[0.0, 1.0]`；
//! - 颜色仅两档：默认中性弱色，**`percentage >= 90` 变红**（无琥珀档）。

use serde::{Deserialize, Serialize};

use super::model::ThreadUsageSummary;

/// 超过此百分比时圆环与百分比标红（对齐 orca `CRITICAL_PERCENTAGE = 90`）。
pub const CONTEXT_CRITICAL_PERCENTAGE: i32 = 90;

/// 类别明细上限（对齐 orca `MAX_CONTEXT_CATEGORIES = 64`）。
pub const MAX_CONTEXT_CATEGORIES: usize = 64;

/// 类别名最大字符数（对齐 orca `MAX_CONTEXT_CATEGORY_NAME_CHARS = 80`）。
pub const MAX_CONTEXT_CATEGORY_NAME_CHARS: usize = 80;

/// 模型 ID 最大字符数（对齐 orca `MAX_CONTEXT_MODEL_ID_CHARS = 256`）。
pub const MAX_CONTEXT_MODEL_ID_CHARS: usize = 256;

/// 上下文窗口用量分类条目（对齐 orca `AgentSessionContextUsageCategory`）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextUsageCategory {
    /// provider 给出的分类显示名（如 `Messages`、`System prompt`）。
    pub name: String,
    /// 该类别占用的 token 数。
    pub tokens: u64,
    /// 按需加载项：在浮卡独立分区展示，不计入已用总量。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deferred: bool,
}

/// 当前上下文读数的来源形态（对齐 orca `AgentSessionContextUsed`）。
///
/// 带 `#[serde(other)] Unknown` 以保证前向兼容：旧客户端读到未知形态时视同未知、隐藏环，不反序列化失败。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ContextUsageKind {
    /// CLI 权威报告（如 Claude `get_context_usage`、Codex `thread/tokenUsage/updated`）。
    Report,
    /// 从最近一次主线响应输入侧估算（`input + cache_creation + cache_read`）。
    #[default]
    Estimate,
    /// provider 仅上报百分比（不提供 token 数）。
    Percentage,
    /// 显式置空或未知未来形态。
    #[serde(other)]
    Unknown,
}

/// 驱动层上报的结构化上下文窗口用量事件。
#[derive(Clone, Debug, PartialEq)]
pub enum ContextUsageUpdate {
    /// 权威报告：带已用总量、生效窗口上限、可选原始百分比、分类明细与自动压缩阈值。
    Report {
        used_tokens: u64,
        window_tokens: u64,
        /// CLI 直接报出的百分比（若生效窗口未被本地 `autoCompactWindow` 收窄则沿用）；`None` 则按 `used/window` 四舍五入。
        percentage: Option<i32>,
        categories: Vec<ContextUsageCategory>,
        auto_compact_at: Option<u64>,
    },
    /// 主线单次响应输入侧估算（不含 `output_tokens`）；`window_tokens` 可选、独立更新。
    Estimate {
        used_tokens: u64,
        window_tokens: Option<u64>,
    },
    /// 仅更新上下文窗口大小，不覆盖已有的 `used`（如 Claude `result.modelUsage` 或晚到报告）。
    WindowOnly { window_tokens: u64 },
    /// 仅上报百分比（无 token 数）。
    Percentage { percentage: i32 },
    /// 显式清空上下文用量（压缩、重置、切模型、缺窗口）；`clear_window = true` 时一并清空窗口。
    Unknown { clear_window: bool },
}

/// 浮卡单条分类展示行（对齐 orca `NativeChatContextUsageSummary['rows']`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextUsageRow {
    pub name: String,
    pub tokens: u64,
    /// 占总窗口百分比的 10 倍四舍五入值（如 `12.4%` → `124`、`5%` → `50`）。
    pub percentage_tenths: u32,
    pub deferred: bool,
}

impl ContextUsageRow {
    /// 格式化占总窗口百分比（如 `12.4%` / `5%` / `0%`），对齐 orca `Math.round((t / w) * 1000) / 10`。
    pub fn format_percentage(&self) -> String {
        let whole = self.percentage_tenths / 10;
        let frac = self.percentage_tenths % 10;
        if frac == 0 {
            format!("{whole}%")
        } else {
            format!("{whole}.{frac}%")
        }
    }
}

/// 渲染上下文环与详情浮卡所需的完整只读汇总（对齐 orca `NativeChatContextUsageSummary` + `contextUsageRingReadout`）。
#[derive(Clone, Debug, PartialEq)]
pub struct ContextUsageSummary {
    /// provider 仅报百分比时为 `None`。
    pub used_tokens: Option<u64>,
    /// provider 仅报百分比时为 `None`。
    pub window_tokens: Option<u64>,
    /// 四舍五入且**不钳位**的百分比（超限时可 > 100）。
    pub percentage: i32,
    /// 进度弧与进度条使用的钳位填充比例 `[0.0, 1.0]`。
    pub filled_ratio: f32,
    /// 是否达到临界红线（`>= 90`）。
    pub critical: bool,
    /// 是否来自最近一次响应估算（浮卡底部需展示估算提示）。
    pub estimated: bool,
    /// 计入已用总量的分类明细（已过滤 `tokens == 0`，按 `tokens` 降序）。
    pub counted_rows: Vec<ContextUsageRow>,
    /// 按需加载的分类明细（`deferred == true`，不计入已用总量，按 `tokens` 降序）。
    pub deferred_rows: Vec<ContextUsageRow>,
}

/// 计算四舍五入且不钳位的占用百分比（`window == 0` 返回 `0`）。
pub fn rounded_context_percentage(used_tokens: u64, window_tokens: u64) -> i32 {
    if window_tokens == 0 {
        return 0;
    }
    let pct = ((used_tokens as f64) / (window_tokens as f64) * 100.0).round();
    if !pct.is_finite() {
        return 0;
    }
    pct.clamp(0.0, i32::MAX as f64) as i32
}

fn row_percentage_tenths(tokens: u64, window_tokens: u64) -> u32 {
    if window_tokens == 0 {
        return 0;
    }
    let tenths = ((tokens as f64) / (window_tokens as f64) * 1000.0).round();
    if !tenths.is_finite() || tenths <= 0.0 {
        return 0;
    }
    tenths.min(u32::MAX as f64) as u32
}

/// 从 `ThreadUsageSummary` 汇总上下文环与浮卡数据；缺关键事实或被重置时返回 `None`（隐藏环）。
pub fn summarize_context_usage(usage: &ThreadUsageSummary) -> Option<ContextUsageSummary> {
    let kind = match usage.context_usage_kind {
        Some(k) => k,
        // 兼容升级前落盘的旧记录：已有 used + window 时视作 Estimate，无则隐藏。
        None => {
            if usage.context_used_tokens.is_some_and(|u| u > 0)
                && usage.context_window_tokens.is_some_and(|w| w > 0)
            {
                ContextUsageKind::Estimate
            } else {
                return None;
            }
        }
    };

    match kind {
        ContextUsageKind::Unknown => None,
        ContextUsageKind::Percentage => {
            let percentage = usage.context_percentage?.max(0);
            Some(ContextUsageSummary {
                used_tokens: None,
                window_tokens: None,
                percentage,
                filled_ratio: (percentage as f32 / 100.0).clamp(0.0, 1.0),
                critical: percentage >= CONTEXT_CRITICAL_PERCENTAGE,
                estimated: false,
                counted_rows: Vec::new(),
                deferred_rows: Vec::new(),
            })
        }
        ContextUsageKind::Report => {
            let used = usage.context_used_tokens?;
            let window = usage.context_window_tokens.filter(|&w| w > 0)?;
            let percentage = usage
                .context_percentage
                .unwrap_or_else(|| rounded_context_percentage(used, window))
                .max(0);
            let mut rows: Vec<ContextUsageRow> = usage
                .context_categories
                .iter()
                .filter(|c| c.tokens > 0 && !c.name.trim().is_empty())
                .map(|c| ContextUsageRow {
                    name: c.name.clone(),
                    tokens: c.tokens,
                    percentage_tenths: row_percentage_tenths(c.tokens, window),
                    deferred: c.deferred,
                })
                .collect();
            // 稳定按 tokens 降序排列（对齐 orca `right.tokens - left.tokens`）
            rows.sort_by_key(|row| std::cmp::Reverse(row.tokens));
            let mut counted_rows = Vec::new();
            let mut deferred_rows = Vec::new();
            for row in rows {
                if row.deferred {
                    deferred_rows.push(row);
                } else {
                    counted_rows.push(row);
                }
            }
            Some(ContextUsageSummary {
                used_tokens: Some(used),
                window_tokens: Some(window),
                percentage,
                filled_ratio: (percentage as f32 / 100.0).clamp(0.0, 1.0),
                critical: percentage >= CONTEXT_CRITICAL_PERCENTAGE,
                estimated: false,
                counted_rows,
                deferred_rows,
            })
        }
        ContextUsageKind::Estimate => {
            let used = usage.context_used_tokens.filter(|&u| u > 0)?;
            let window = usage.context_window_tokens.filter(|&w| w > 0)?;
            let percentage = rounded_context_percentage(used, window);
            Some(ContextUsageSummary {
                used_tokens: Some(used),
                window_tokens: Some(window),
                percentage,
                filled_ratio: (percentage as f32 / 100.0).clamp(0.0, 1.0),
                critical: percentage >= CONTEXT_CRITICAL_PERCENTAGE,
                estimated: true,
                counted_rows: Vec::new(),
                deferred_rows: Vec::new(),
            })
        }
    }
}

/// 上下文 token 数紧凑格式化（对齐 orca `formatContextTokenCount`）：
/// - `18_600` → `"18.6k"`，`200_000` → `"200k"`，`981_400` → `"981.4k"`；
/// - `999_960` → `"1M"`，`1_000_000` → `"1M"`，`1_250_000` → `"1.3M"`（大写 M，防误读成分钟，且避免 `1000k`）。
///
/// 使用 `f64::round`（half-away-from-zero）而非 `format!("{:.1}")` 的银行家舍入，保持与 JS 行为一致。
pub fn format_context_token_count(tokens: u64) -> String {
    let k_tenths = ((tokens as f64) / 100.0).round() as u64;
    if k_tenths >= 10_000 {
        let m_tenths = ((tokens as f64) / 100_000.0).round() as u64;
        return format_tenths(m_tenths, "M");
    }
    if tokens >= 1_000 {
        return format_tenths(k_tenths, "k");
    }
    tokens.to_string()
}

fn format_tenths(tenths: u64, suffix: &str) -> String {
    let whole = tenths / 10;
    let frac = tenths % 10;
    if frac == 0 {
        format!("{whole}{suffix}")
    } else {
        format!("{whole}.{frac}{suffix}")
    }
}

/// 比较两个模型 ID 是否等价（去首尾空白、ASCII 大小写不敏感）。
pub fn models_effectively_equal(left: &str, right: &str) -> bool {
    left.trim().eq_ignore_ascii_case(right.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_context_token_count_matches_orca() {
        assert_eq!(format_context_token_count(0), "0");
        assert_eq!(format_context_token_count(850), "850");
        assert_eq!(format_context_token_count(1_000), "1k");
        assert_eq!(format_context_token_count(18_600), "18.6k");
        assert_eq!(format_context_token_count(200_000), "200k");
        assert_eq!(format_context_token_count(981_400), "981.4k");
        // 四舍五入边界：999,960 显示 1M 而不是 1000k
        assert_eq!(format_context_token_count(999_960), "1M");
        assert_eq!(format_context_token_count(1_000_000), "1M");
        assert_eq!(format_context_token_count(1_250_000), "1.3M");
    }

    #[test]
    fn estimate_without_window_returns_none() {
        let usage = ThreadUsageSummary {
            context_used_tokens: Some(42_000),
            context_window_tokens: None,
            context_usage_kind: Some(ContextUsageKind::Estimate),
            ..Default::default()
        };
        assert!(summarize_context_usage(&usage).is_none());
    }

    #[test]
    fn unknown_kind_returns_none_even_with_stale_numbers() {
        let usage = ThreadUsageSummary {
            context_used_tokens: Some(42_000),
            context_window_tokens: Some(200_000),
            context_usage_kind: Some(ContextUsageKind::Unknown),
            ..Default::default()
        };
        assert!(summarize_context_usage(&usage).is_none());
    }

    #[test]
    fn report_preserves_unclamped_percentage_and_splits_categories() {
        let usage = ThreadUsageSummary {
            context_used_tokens: Some(210_000),
            context_window_tokens: Some(200_000),
            context_usage_kind: Some(ContextUsageKind::Report),
            context_percentage: Some(105),
            context_categories: vec![
                ContextUsageCategory {
                    name: "Empty".into(),
                    tokens: 0,
                    deferred: false,
                },
                ContextUsageCategory {
                    name: "System prompt".into(),
                    tokens: 12_400,
                    deferred: false,
                },
                ContextUsageCategory {
                    name: "Messages".into(),
                    tokens: 180_000,
                    deferred: false,
                },
                ContextUsageCategory {
                    name: "MCP tools".into(),
                    tokens: 15_200,
                    deferred: true,
                },
                ContextUsageCategory {
                    name: "Skills".into(),
                    tokens: 3_000,
                    deferred: true,
                },
            ],
            ..Default::default()
        };
        let summary = summarize_context_usage(&usage).expect("report summary");
        assert_eq!(summary.percentage, 105);
        assert!((summary.filled_ratio - 1.0).abs() < 1e-6);
        assert!(summary.critical);
        assert!(!summary.estimated);
        assert_eq!(summary.counted_rows.len(), 2);
        assert_eq!(summary.counted_rows[0].name, "Messages");
        assert_eq!(summary.counted_rows[0].format_percentage(), "90%");
        assert_eq!(summary.counted_rows[1].name, "System prompt");
        assert_eq!(summary.counted_rows[1].format_percentage(), "6.2%");
        assert_eq!(summary.deferred_rows.len(), 2);
        assert_eq!(summary.deferred_rows[0].name, "MCP tools");
        assert_eq!(summary.deferred_rows[1].name, "Skills");
    }

    #[test]
    fn critical_threshold_is_strictly_90_percent() {
        let at_89 = ThreadUsageSummary {
            context_used_tokens: Some(89_000),
            context_window_tokens: Some(100_000),
            context_usage_kind: Some(ContextUsageKind::Estimate),
            ..Default::default()
        };
        let s89 = summarize_context_usage(&at_89).unwrap();
        assert_eq!(s89.percentage, 89);
        assert!(!s89.critical);
        assert!(s89.estimated);

        let at_90 = ThreadUsageSummary {
            context_used_tokens: Some(90_000),
            context_window_tokens: Some(100_000),
            context_usage_kind: Some(ContextUsageKind::Estimate),
            ..Default::default()
        };
        let s90 = summarize_context_usage(&at_90).unwrap();
        assert_eq!(s90.percentage, 90);
        assert!(s90.critical);
    }

    #[test]
    fn legacy_persisted_usage_without_kind_remains_readable_as_estimate() {
        let legacy_json = r#"{"inputTokens":1000,"outputTokens":200,"cacheReadTokens":0,"totalCostUsd":0.01,"contextUsedTokens":50000,"contextWindowTokens":200000}"#;
        let usage: ThreadUsageSummary = serde_json::from_str(legacy_json).unwrap();
        let summary = summarize_context_usage(&usage).expect("legacy usage should summarize");
        assert_eq!(summary.percentage, 25);
        assert!(summary.estimated);
        assert!(!summary.critical);
    }

    #[test]
    fn future_unknown_kind_deserializes_to_unknown_and_hides_ring() {
        let future_json = r#"{"contextUsedTokens":50000,"contextWindowTokens":200000,"contextUsageKind":"futureMode"}"#;
        let usage: ThreadUsageSummary = serde_json::from_str(future_json).unwrap();
        assert_eq!(usage.context_usage_kind, Some(ContextUsageKind::Unknown));
        assert!(summarize_context_usage(&usage).is_none());
    }
}
