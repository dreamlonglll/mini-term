//! 订阅额度快照模型与纯逻辑（无 GPUI / 无运行时依赖）。
//!
//! 统一三家驱动回报的订阅窗口额度：
//! - Claude Code：`rate_limit_event`（`unifiedWindows.{five_hour, seven_day}`）与 `get_usage` 控制请求；
//! - Codex：`account/rateLimits/updated` 账户推送与 `account/rateLimits/read`；
//! - Antigravity（`agy`）：`agy usage --json`（按模型家族分 `Gemini Models` 与 `Claude and GPT models`）。
//!
//! 全部统一折算为「已用百分比 `[0.0, 100.0]`」（与输入框右上角上下文环同向），并支持稀疏更新合并、
//! 多分组按当前模型匹配以及重置时间 / 倒计时格式化。只活在内存里，不落盘，避免跨天重启展示过期额度。

use chrono::{DateTime, Local, TimeZone as _};
use serde::{Deserialize, Serialize};

/// 单个额度窗口的服务端状态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum QuotaWindowStatus {
    #[default]
    Normal,
    Warning,
    Exhausted,
}

/// 渲染用语义等级（与上下文环及 Claude 官方 meter 阈值 `75% / 90%` 同口径）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuotaTone {
    Normal,
    Warning,
    Critical,
}

/// 单个订阅额度窗口（例如 `5h` / `7d` / `30d`）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaWindow {
    /// 稳定窗口键（如 `"five_hour"` / `"seven_day"` / `"primary"` / `"secondary"` / `"gemini-5h"`）。
    pub id: String,
    /// 短显示标签（如 `"5h"` / `"7d"` / `"30d"`）。
    pub label: String,
    /// 已用百分比 `[0.0, 100.0]`。
    pub used_percent: f32,
    /// 重置时刻（Unix 秒）；未知或无需重置时为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at_secs: Option<i64>,
    /// 服务端显式上报的状态。
    #[serde(default)]
    pub status: QuotaWindowStatus,
    /// 窗口长度（分钟），用于将短窗口排在长窗口之前（如 5h 在 7d 前）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_mins: Option<i64>,
}

impl QuotaWindow {
    /// 四舍五入后的已用整数百分比 `[0, 100]`。
    pub fn used_percent_rounded(&self) -> u32 {
        self.used_percent.clamp(0.0, 100.0).round() as u32
    }

    /// 剩余整数百分比 `[0, 100]`（与 [`Self::used_percent_rounded`] 互补为 100）。
    pub fn remaining_percent_rounded(&self) -> u32 {
        100u32.saturating_sub(self.used_percent_rounded())
    }

    /// 已用比例 `[0.0, 1.0]`，供进度条宽度使用。
    pub fn used_ratio(&self) -> f32 {
        (self.used_percent / 100.0).clamp(0.0, 1.0)
    }

    /// 界面语义等级：已耗尽或 `>= 90%` 为 Critical，接近上限或 `>= 75%` 为 Warning，其余 Normal。
    pub fn tone(&self) -> QuotaTone {
        if self.status == QuotaWindowStatus::Exhausted || self.used_percent >= 90.0 {
            QuotaTone::Critical
        } else if self.status == QuotaWindowStatus::Warning || self.used_percent >= 75.0 {
            QuotaTone::Warning
        } else {
            QuotaTone::Normal
        }
    }

    fn sort_key(&self) -> (i64, &str) {
        (self.duration_mins.unwrap_or(i64::MAX), self.id.as_str())
    }
}

/// 一组共享同一套时间窗口的额度桶（单组时界面省略组名；AGY 按模型家族分两组）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaGroup {
    /// 稳定分组 ID（如 `"default"` / `"codex"` / `"gemini-models"` / `"claude-and-gpt-models"`）。
    pub id: String,
    /// 可选展示名（如 `"Gemini Models"` / `"Claude and GPT models"`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// 该分组涵盖的模型名提示，用于按当前会话模型自动选组。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_hints: Vec<String>,
    /// 该分组下的窗口列表（短周期在前）。
    #[serde(default)]
    pub windows: Vec<QuotaWindow>,
}

impl QuotaGroup {
    pub fn sort_windows(&mut self) {
        self.windows.sort_by(|a, b| a.sort_key().cmp(&b.sort_key()));
    }

    fn merge_from(&mut self, incoming: QuotaGroup) {
        if incoming.label.is_some() {
            self.label = incoming.label;
        }
        if !incoming.model_hints.is_empty() {
            self.model_hints = incoming.model_hints;
        }
        for win in incoming.windows {
            if let Some(existing) = self.windows.iter_mut().find(|w| w.id == win.id) {
                *existing = win;
            } else {
                self.windows.push(win);
            }
        }
        self.sort_windows();
    }
}

/// 当前会话所属订阅账户的额度快照。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionQuota {
    /// 可选订阅档位（如 `"Claude Max"` / `"Plus"` / `"Google AI Ultra"`），仅用于 tooltip。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_label: Option<String>,
    /// 额度分组列表。
    #[serde(default)]
    pub groups: Vec<QuotaGroup>,
    /// 最近一次收到快照的时间（Unix 毫秒）。
    #[serde(default)]
    pub updated_at_ms: i64,
}

impl SubscriptionQuota {
    /// 没有任何可展示窗口时为 `true`。
    pub fn is_empty(&self) -> bool {
        !self.groups.iter().any(|g| !g.windows.is_empty())
    }

    /// 合并一条稀疏或全量更新：保留先前已知但本次未携带的字段与窗口，覆盖本次新报的窗口。
    pub fn merge_from(&mut self, incoming: SubscriptionQuota) {
        if incoming.plan_label.is_some() {
            self.plan_label = incoming.plan_label;
        }
        if incoming.updated_at_ms > self.updated_at_ms {
            self.updated_at_ms = incoming.updated_at_ms;
        }
        for group in incoming.groups {
            if group.windows.is_empty() {
                continue;
            }
            if let Some(existing) = self.groups.iter_mut().find(|g| g.id == group.id) {
                existing.merge_from(group);
            } else {
                let mut g = group;
                g.sort_windows();
                self.groups.push(g);
            }
        }
    }

    /// 选出与当前会话模型最匹配的额度分组（单组直接返回该组；多组按模型名/提示词匹配）。
    pub fn select_group(
        &self,
        active_model_id: Option<&str>,
        active_model_label: Option<&str>,
    ) -> Option<&QuotaGroup> {
        let non_empty: Vec<&QuotaGroup> = self
            .groups
            .iter()
            .filter(|g| !g.windows.is_empty())
            .collect();
        if non_empty.is_empty() {
            return None;
        }
        if non_empty.len() == 1 {
            return Some(non_empty[0]);
        }

        let candidates: Vec<String> = [active_model_label, active_model_id]
            .into_iter()
            .flatten()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();

        // 1. 精确 / 子串命中 model_hints（如 AGY 的 "Claude Opus 5.5" / "Gemini 4 Neon"）
        if !candidates.is_empty() {
            for group in &non_empty {
                if group.model_hints.iter().any(|hint| {
                    let h = hint.trim().to_ascii_lowercase();
                    !h.is_empty()
                        && candidates
                            .iter()
                            .any(|c| c == &h || c.contains(&h) || h.contains(c.as_str()))
                }) {
                    return Some(group);
                }
            }
            // 2. 命中分组名或 ID（如 Codex model-specific bucket / AGY 家族关键词）
            let is_third_party = candidates.iter().any(|c| {
                c.contains("claude")
                    || c.contains("fable")
                    || c.contains("opus")
                    || c.contains("sonnet")
                    || c.contains("haiku")
                    || c.contains("gpt")
            });
            let is_gemini = candidates
                .iter()
                .any(|c| c.contains("gemini") || c.contains("orchestrator"));
            if is_third_party
                && let Some(g) = non_empty.iter().find(|g| {
                    let id = g.id.to_ascii_lowercase();
                    let label = g.label.as_deref().unwrap_or("").to_ascii_lowercase();
                    id.contains("3p") || label.contains("claude") || label.contains("gpt")
                })
            {
                return Some(g);
            }
            if is_gemini
                && let Some(g) = non_empty.iter().find(|g| {
                    let id = g.id.to_ascii_lowercase();
                    let label = g.label.as_deref().unwrap_or("").to_ascii_lowercase();
                    id.contains("gemini") || label.contains("gemini")
                })
            {
                return Some(g);
            }
            for group in &non_empty {
                let id_l = group.id.to_ascii_lowercase();
                let label_l = group.label.as_deref().unwrap_or("").to_ascii_lowercase();
                if id_l != "codex"
                    && id_l != "default"
                    && candidates.iter().any(|c| {
                        (!label_l.is_empty() && (c.contains(&label_l) || label_l.contains(c)))
                            || c.contains(&id_l)
                    })
                {
                    return Some(group);
                }
            }
        }

        // 3. 兜底：优先主桶 `"codex"` / `"default"`，否则第一组
        non_empty
            .iter()
            .copied()
            .find(|g| g.id == "codex" || g.id == "default")
            .or_else(|| non_empty.first().copied())
    }
}

/// 窗口分钟数 → 简洁短标签（300 → `"5h"`，10080 → `"7d"`，43200 → `"30d"`）。
pub fn format_window_duration_mins(mins: i64) -> String {
    if mins <= 0 {
        return String::new();
    }
    if mins % 1440 == 0 {
        format!("{}d", mins / 1440)
    } else if mins % 60 == 0 {
        format!("{}h", mins / 60)
    } else {
        format!("{mins}m")
    }
}

/// Claude `rateLimitType` / `unifiedWindows` 键名 → 简洁短标签。
///
/// Claude Max 的 Fable 模型独立 7 天桶在底层统一限流协议里叫 `seven_day_overage_included`
///（部分接口或未来版本也可能是 `seven_day_fable`），统一映射为 `"7d Fable"`。
pub fn claude_window_short_label(key: &str) -> String {
    match key {
        "five_hour" => "5h".to_string(),
        "seven_day" => "7d".to_string(),
        "seven_day_sonnet" => "7d Sonnet".to_string(),
        "seven_day_opus" => "7d Opus".to_string(),
        "seven_day_fable" | "seven_day_overage_included" => "7d Fable".to_string(),
        "seven_day_cowork" => "7d Cowork".to_string(),
        "seven_day_oauth_apps" => "7d OAuth".to_string(),
        other => {
            if let Some(rest) = other.strip_prefix("seven_day_") {
                let suffix = title_case_snake_words(rest);
                if suffix.is_empty() {
                    "7d".to_string()
                } else {
                    format!("7d {suffix}")
                }
            } else if let Some(rest) = other.strip_prefix("five_hour_") {
                let suffix = title_case_snake_words(rest);
                if suffix.is_empty() {
                    "5h".to_string()
                } else {
                    format!("5h {suffix}")
                }
            } else {
                other.replace('_', " ")
            }
        }
    }
}

/// Claude 窗口短标签：固定窗口键始终沿用紧凑短名；其余窗口（如 `seven_day_overage_included`
/// 或 `get_usage` 的 `model_scoped` 行）若服务端带回模型 `display_name` 则优先用它拼出简洁标签
///（例如 `"Fable"` / `"Weekly Fable limit"` → `"7d Fable"`），缺省再回退 [`claude_window_short_label`]。
pub fn claude_window_label_with_display_name(key: &str, display_name: Option<&str>) -> String {
    if matches!(
        key,
        "five_hour"
            | "seven_day"
            | "seven_day_sonnet"
            | "seven_day_opus"
            | "seven_day_cowork"
            | "seven_day_oauth_apps"
    ) {
        return claude_window_short_label(key);
    }
    if let Some(raw) = display_name.map(str::trim).filter(|s| !s.is_empty()) {
        let cleaned = clean_claude_display_name(raw);
        if !cleaned.is_empty() {
            let lower = cleaned.to_ascii_lowercase();
            if key.starts_with("seven_day") && !lower.starts_with("7d") {
                return format!("7d {cleaned}");
            }
            if key.starts_with("five_hour") && !lower.starts_with("5h") {
                return format!("5h {cleaned}");
            }
            return cleaned.to_string();
        }
    }
    claude_window_short_label(key)
}

fn title_case_snake_words(raw: &str) -> String {
    raw.split('_')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect::<String>(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn clean_claude_display_name(s: &str) -> &str {
    let mut cur = s.trim();
    if let Some((head, last)) = cur.rsplit_once(char::is_whitespace)
        && last.eq_ignore_ascii_case("limit")
        && !head.trim_end().is_empty()
    {
        cur = head.trim_end();
    }
    if let Some((first, tail)) = cur.split_once(char::is_whitespace)
        && first.eq_ignore_ascii_case("weekly")
        && !tail.trim_start().is_empty()
    {
        cur = tail.trim_start();
    }
    cur
}

/// Claude 窗口键名 → 用于排序的参考分钟数。
pub fn claude_window_duration_mins(key: &str) -> Option<i64> {
    match key {
        "five_hour" => Some(5 * 60),
        "seven_day" => Some(7 * 24 * 60),
        "seven_day_sonnet" => Some(7 * 24 * 60 + 1),
        "seven_day_opus" => Some(7 * 24 * 60 + 2),
        "seven_day_fable" | "seven_day_overage_included" => Some(7 * 24 * 60 + 3),
        "seven_day_cowork" => Some(7 * 24 * 60 + 4),
        "seven_day_oauth_apps" => Some(7 * 24 * 60 + 5),
        other if other.starts_with("five_hour_") => Some(5 * 60 + 1),
        other if other.starts_with("seven_day_") => Some(7 * 24 * 60 + 10),
        _ => None,
    }
}

/// 从 AGY 分组说明（例如 `"Models within this group: Gemini 4 Neon, Gemini 4 Carbon"`）
/// 中拆出模型名列表，供按当前模型自动选组。
pub fn parse_agy_model_hints(description: &str) -> Vec<String> {
    let trimmed = description.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let body = trimmed
        .split_once(':')
        .map(|(_, rest)| rest)
        .unwrap_or(trimmed);
    body.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// 距离额度重置的剩余时长拆解（已向上取整到分钟，避免 `0m`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuotaResetCountdown {
    pub days: u64,
    pub hours: u64,
    pub minutes: u64,
}

/// 计算距离 `resets_at_secs` 的倒计时；已到点或早于当前时间返回 `None`。
pub fn compute_reset_countdown(resets_at_secs: i64, now_secs: i64) -> Option<QuotaResetCountdown> {
    let remaining = resets_at_secs - now_secs;
    if remaining <= 0 {
        return None;
    }
    let total_mins = (remaining as u64).div_ceil(60);
    let days = total_mins / (24 * 60);
    let rem_after_days = total_mins % (24 * 60);
    let hours = rem_after_days / 60;
    let minutes = rem_after_days % 60;
    Some(QuotaResetCountdown {
        days,
        hours,
        minutes,
    })
}

/// 重置时刻 → 紧凑本地时钟（当天 `HH:MM`，跨天 `MM-DD HH:MM`）；已过时返回 `None`。
pub fn format_quota_reset_clock(resets_at_secs: i64, now: DateTime<Local>) -> Option<String> {
    if resets_at_secs <= now.timestamp() {
        return None;
    }
    let at = Local.timestamp_opt(resets_at_secs, 0).single()?;
    let fmt = if at.date_naive() == now.date_naive() {
        "%H:%M"
    } else {
        "%m-%d %H:%M"
    };
    Some(at.format(fmt).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn win(id: &str, label: &str, used: f32, mins: Option<i64>) -> QuotaWindow {
        QuotaWindow {
            id: id.into(),
            label: label.into(),
            used_percent: used,
            resets_at_secs: None,
            status: QuotaWindowStatus::Normal,
            duration_mins: mins,
        }
    }

    #[test]
    fn 窗口分钟格式化与色调阈值() {
        assert_eq!(format_window_duration_mins(300), "5h");
        assert_eq!(format_window_duration_mins(10080), "7d");
        assert_eq!(format_window_duration_mins(43200), "30d");
        assert_eq!(format_window_duration_mins(90), "90m");
        assert_eq!(format_window_duration_mins(0), "");

        assert_eq!(win("a", "5h", 40.0, Some(300)).tone(), QuotaTone::Normal);
        assert_eq!(win("a", "5h", 75.0, Some(300)).tone(), QuotaTone::Warning);
        assert_eq!(win("a", "5h", 90.0, Some(300)).tone(), QuotaTone::Critical);
        let mut exhausted = win("a", "5h", 50.0, Some(300));
        exhausted.status = QuotaWindowStatus::Exhausted;
        assert_eq!(exhausted.tone(), QuotaTone::Critical);
    }

    #[test]
    fn 稀疏合并保留旧窗口并按周期排序() {
        let mut base = SubscriptionQuota {
            plan_label: Some("Plus".into()),
            groups: vec![QuotaGroup {
                id: "codex".into(),
                label: None,
                model_hints: vec![],
                windows: vec![
                    win("secondary", "7d", 20.0, Some(10080)),
                    win("primary", "5h", 10.0, Some(300)),
                ],
            }],
            updated_at_ms: 100,
        };
        let sparse = SubscriptionQuota {
            plan_label: None,
            groups: vec![QuotaGroup {
                id: "codex".into(),
                label: None,
                model_hints: vec![],
                windows: vec![win("primary", "5h", 45.0, Some(300))],
            }],
            updated_at_ms: 200,
        };
        base.merge_from(sparse);
        assert_eq!(base.plan_label.as_deref(), Some("Plus"));
        assert_eq!(base.updated_at_ms, 200);
        let wins = &base.groups[0].windows;
        assert_eq!(wins.len(), 2);
        assert_eq!(wins[0].id, "primary");
        assert_eq!(wins[0].used_percent_rounded(), 45);
        assert_eq!(wins[1].id, "secondary");
        assert_eq!(wins[1].used_percent_rounded(), 20);
    }

    #[test]
    fn agy多分组按当前模型匹配() {
        let quota = SubscriptionQuota {
            plan_label: Some("Google AI Ultra".into()),
            groups: vec![
                QuotaGroup {
                    id: "gemini-models".into(),
                    label: Some("Gemini Models".into()),
                    model_hints: parse_agy_model_hints(
                        "Models within this group: Gemini 4 Neon, Gemini 4 Carbon, Orchestrator (Neon)",
                    ),
                    windows: vec![
                        win("gemini-5h", "5h", 15.0, Some(300)),
                        win("gemini-weekly", "7d", 44.0, Some(10080)),
                    ],
                },
                QuotaGroup {
                    id: "claude-and-gpt-models".into(),
                    label: Some("Claude and GPT models".into()),
                    model_hints: parse_agy_model_hints(
                        "Models within this group: Claude Opus 5.5, Claude Sonnet 5.5",
                    ),
                    windows: vec![
                        win("3p-5h", "5h", 0.0, Some(300)),
                        win("3p-weekly", "7d", 0.0, Some(10080)),
                    ],
                },
            ],
            updated_at_ms: 1000,
        };

        let g_gemini = quota
            .select_group(Some("gemini-4-neon"), Some("Gemini 4 Neon"))
            .unwrap();
        assert_eq!(g_gemini.id, "gemini-models");

        let g_claude = quota
            .select_group(Some("claude-opus-5-5"), Some("Claude Opus 5.5"))
            .unwrap();
        assert_eq!(g_claude.id, "claude-and-gpt-models");

        // 仅传 raw model id（尚未拿到展示名）也能按家族回退命中
        let g_claude_id = quota.select_group(Some("claude-sonnet-5-5"), None).unwrap();
        assert_eq!(g_claude_id.id, "claude-and-gpt-models");

        // 未知模型回落第一组
        let g_default = quota.select_group(None, None).unwrap();
        assert_eq!(g_default.id, "gemini-models");
    }

    #[test]
    fn 重置倒计时与时钟格式化() {
        assert_eq!(compute_reset_countdown(1000, 1000), None);
        assert_eq!(compute_reset_countdown(999, 1000), None);
        assert_eq!(
            compute_reset_countdown(1030, 1000),
            Some(QuotaResetCountdown {
                days: 0,
                hours: 0,
                minutes: 1,
            })
        );
        assert_eq!(
            compute_reset_countdown(1000 + 2 * 3600 + 39 * 60, 1000),
            Some(QuotaResetCountdown {
                days: 0,
                hours: 2,
                minutes: 39,
            })
        );
        assert_eq!(
            compute_reset_countdown(1000 + 86400 + 21 * 3600, 1000),
            Some(QuotaResetCountdown {
                days: 1,
                hours: 21,
                minutes: 0,
            })
        );

        let now = Local.with_ymd_and_hms(2026, 12, 11, 14, 0, 0).unwrap();
        let same_day = Local.with_ymd_and_hms(2026, 12, 11, 16, 39, 0).unwrap();
        let next_day = Local.with_ymd_and_hms(2026, 12, 13, 11, 38, 0).unwrap();
        assert_eq!(
            format_quota_reset_clock(same_day.timestamp(), now),
            Some("16:39".to_string())
        );
        assert_eq!(
            format_quota_reset_clock(next_day.timestamp(), now),
            Some("12-13 11:38".to_string())
        );
        assert_eq!(format_quota_reset_clock(now.timestamp() - 10, now), None);
    }

    #[test]
    fn claude_fable_与未知窗口短标签和排序() {
        assert_eq!(claude_window_short_label("five_hour"), "5h");
        assert_eq!(claude_window_short_label("seven_day"), "7d");
        assert_eq!(
            claude_window_short_label("seven_day_overage_included"),
            "7d Fable"
        );
        assert_eq!(claude_window_short_label("seven_day_fable"), "7d Fable");
        assert_eq!(claude_window_short_label("seven_day_haiku"), "7d Haiku");
        assert_eq!(claude_window_short_label("five_hour_fable"), "5h Fable");

        // 固定窗口键不受冗长 display_name 干扰；Fable/扩展窗口优先采用服务端 display_name
        assert_eq!(
            claude_window_label_with_display_name("five_hour", Some("Current session")),
            "5h"
        );
        assert_eq!(
            claude_window_label_with_display_name("seven_day", Some("All models")),
            "7d"
        );
        assert_eq!(
            claude_window_label_with_display_name("seven_day_overage_included", None),
            "7d Fable"
        );
        assert_eq!(
            claude_window_label_with_display_name("seven_day_overage_included", Some("Fable")),
            "7d Fable"
        );
        assert_eq!(
            claude_window_label_with_display_name(
                "seven_day_overage_included",
                Some("Weekly Fable limit"),
            ),
            "7d Fable"
        );
        assert_eq!(
            claude_window_label_with_display_name(
                "seven_day_overage_included",
                Some("Fable 5 limit"),
            ),
            "7d Fable 5"
        );
        assert_eq!(
            claude_window_label_with_display_name("seven_day_custom", Some("7d Custom")),
            "7d Custom"
        );
        // 非 ASCII 展示名切片安全
        assert_eq!(
            claude_window_label_with_display_name("seven_day_custom", Some("测试额度")),
            "7d 测试额度"
        );

        assert!(
            claude_window_duration_mins("five_hour") < claude_window_duration_mins("seven_day")
        );
        assert!(
            claude_window_duration_mins("seven_day")
                < claude_window_duration_mins("seven_day_overage_included")
        );
        assert!(
            claude_window_duration_mins("seven_day_opus")
                < claude_window_duration_mins("seven_day_overage_included")
        );
        assert!(
            claude_window_duration_mins("seven_day_overage_included")
                < claude_window_duration_mins("seven_day_cowork")
        );
    }
}
