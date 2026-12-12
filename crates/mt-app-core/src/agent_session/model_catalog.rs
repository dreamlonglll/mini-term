//! 模型弹层里的旧模型折叠与隐藏（R1#9，orca `shared/agent-session/options/model-catalog/
//! legacy-agent-models.ts` + `NativeChatModelCombobox.tsx` + `use-legacy-models-expanded.ts`）。
//!
//! 判定只看 CLI 报上来的模型列表本身（id、别名解析到的型号、是不是默认），驱动不用另给标记：
//! - Codex：同一族里被更新版本取代的（`gpt-6-sol` 被 `gpt-6.1-sol` 取代），或比列表里最新主版本
//!   旧一代的，算「旧模型」，折进「More models (N)」；
//! - Claude：别名解析到的正是同族最新型号（`opus` → `claude-opus-5-5`，且后者自己也在列表里）的
//!   别名行「隐藏」（只在搜索时、或它正是当前模型时列出）；别的被覆盖的别名只折叠；
//! - 默认那一行、认不出的 id 一律不动；agy 不分类。
//!
//! 搜索时不折叠、隐藏的也列出（orca：搜索是为了找到它们）。

use std::collections::HashSet;

use super::composer_controls::model_option_search_matches;
use super::model::{AgentDriverKind, ModelOption};

/// 一份模型列表的分类。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelClasses {
    /// 折进「More models (N)」的。
    pub legacy: HashSet<String>,
    /// 只在搜索时（或它是当前模型时）列出的。
    pub hidden: HashSet<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModelClass {
    Legacy,
    Hidden,
}

type Classifier<'a> = Box<dyn Fn(&ModelOption) -> Option<ModelClass> + 'a>;

/// `^([a-z]+)-(\d+(?:\.\d+)*)(?:-([a-z][a-z0-9-]*))?$` → (前缀, 版本, 族)。
fn versioned_model_id(id: &str) -> Option<(String, Vec<u64>, String)> {
    let (prefix, rest) = id.split_once('-')?;
    if prefix.is_empty() || !prefix.chars().all(|c| c.is_ascii_lowercase()) {
        return None;
    }
    let (version, family) = match rest.split_once('-') {
        Some((v, f)) => (v, f),
        None => (rest, ""),
    };
    if version.is_empty() || version.starts_with('.') || version.ends_with('.') {
        return None;
    }
    let parts: Option<Vec<u64>> = version
        .split('.')
        .map(|p| {
            (!p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
                .then(|| p.parse().ok())
                .flatten()
        })
        .collect();
    let parts = parts?;
    if !family.is_empty() {
        let mut chars = family.chars();
        let first_ok = chars.next().is_some_and(|c| c.is_ascii_lowercase());
        if !first_ok
            || !family
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            return None;
        }
    }
    Some((prefix.to_string(), parts, family.to_string()))
}

fn compare_versions(left: &[u64], right: &[u64]) -> std::cmp::Ordering {
    for i in 0..left.len().max(right.len()) {
        let ord = left
            .get(i)
            .copied()
            .unwrap_or(0)
            .cmp(&right.get(i).copied().unwrap_or(0));
        if ord != std::cmp::Ordering::Equal {
            return ord;
        }
    }
    std::cmp::Ordering::Equal
}

/// Codex：被同族更新版本取代、或主版本比列表里最新的旧。
fn codex_classes(models: &[ModelOption]) -> impl Fn(&ModelOption) -> Option<ModelClass> {
    use std::collections::HashMap;
    let mut parsed: HashMap<String, (String, Vec<u64>, String)> = HashMap::new();
    let mut newest_in_family: HashMap<(String, String), Vec<u64>> = HashMap::new();
    let mut newest_major: HashMap<String, u64> = HashMap::new();
    for m in models {
        let Some(own) = versioned_model_id(&m.id) else {
            continue;
        };
        let key = (own.0.clone(), own.2.clone());
        let newer = newest_in_family
            .get(&key)
            .is_none_or(|newest| compare_versions(&own.1, newest).is_gt());
        if newer {
            newest_in_family.insert(key, own.1.clone());
        }
        let major = own.1.first().copied().unwrap_or(0);
        let entry = newest_major.entry(own.0.clone()).or_insert(0);
        *entry = (*entry).max(major);
        parsed.insert(m.id.clone(), own);
    }
    move |m: &ModelOption| {
        let (prefix, version, family) = parsed.get(&m.id)?;
        let superseded = newest_in_family
            .get(&(prefix.clone(), family.clone()))
            .is_some_and(|newest| compare_versions(newest, version).is_gt());
        let old_major =
            newest_major.get(prefix).copied().unwrap_or(0) > version.first().copied().unwrap_or(0);
        (superseded || old_major).then_some(ModelClass::Legacy)
    }
}

/// `^([a-z]+)(\[1m\])?$` → 族名（带 `[1m]` 后缀）。
fn claude_alias_family(id: &str) -> Option<String> {
    let (base, suffix) = match id.strip_suffix("[1m]") {
        Some(base) => (base, "[1m]"),
        None => (id, ""),
    };
    (!base.is_empty() && base.chars().all(|c| c.is_ascii_lowercase()))
        .then(|| format!("{base}{suffix}"))
}

/// `^claude-([a-z]+)-\d[\d-]*(\[1m\])?$` → 族名（带 `[1m]` 后缀）。
fn claude_versioned_family(id: &str) -> Option<String> {
    let rest = id.strip_prefix("claude-")?;
    let (rest, suffix) = match rest.strip_suffix("[1m]") {
        Some(r) => (r, "[1m]"),
        None => (rest, ""),
    };
    let (family, version) = rest.split_once('-')?;
    if family.is_empty() || !family.chars().all(|c| c.is_ascii_lowercase()) {
        return None;
    }
    let mut chars = version.chars();
    if !chars.next().is_some_and(|c| c.is_ascii_digit())
        || !chars.all(|c| c.is_ascii_digit() || c == '-')
    {
        return None;
    }
    Some(format!("{family}{suffix}"))
}

/// Claude：别名解析到的型号自己也在列表里（`resolvedModel == id` 的那行）才算有证据；
/// 解析到同族型号的短别名隐藏，别的被覆盖的别名折叠。
fn claude_classes(models: &[ModelOption]) -> impl Fn(&ModelOption) -> Option<ModelClass> {
    let mut self_resolved: HashSet<String> = HashSet::new();
    let mut versioned_families: HashSet<String> = HashSet::new();
    for m in models {
        if m.resolved_id.as_deref() == Some(m.id.as_str()) {
            self_resolved.insert(m.id.clone());
        }
        if let Some(family) = claude_versioned_family(&m.id) {
            versioned_families.insert(family);
        }
    }
    move |m: &ModelOption| {
        let family = claude_alias_family(&m.id);
        match m.resolved_id.as_deref() {
            Some(resolved) if resolved != m.id => {
                if !self_resolved.contains(resolved) {
                    return None;
                }
                Some(
                    if family.is_some() && claude_versioned_family(resolved) == family {
                        ModelClass::Hidden
                    } else {
                        ModelClass::Legacy
                    },
                )
            }
            _ => family
                .is_some_and(|f| versioned_families.contains(&f))
                .then_some(ModelClass::Legacy),
        }
    }
}

/// 默认那一行（Codex `isDefault`、Claude 的 `default`）从不折叠 / 隐藏。
fn is_default_model(driver: AgentDriverKind, m: &ModelOption) -> bool {
    m.is_default || (driver == AgentDriverKind::ClaudeStream && m.id == "default")
}

/// orca `classifyAgentModels`。
pub fn classify_agent_models(driver: AgentDriverKind, models: &[ModelOption]) -> ModelClasses {
    let mut classes = ModelClasses::default();
    let classify: Classifier<'_> = match driver {
        AgentDriverKind::CodexAppServer => Box::new(codex_classes(models)),
        AgentDriverKind::ClaudeStream => Box::new(claude_classes(models)),
        AgentDriverKind::AgyAcp | AgentDriverKind::PiRpc => return classes,
    };
    for m in models {
        if is_default_model(driver, m) {
            continue;
        }
        match classify(m) {
            Some(ModelClass::Legacy) => {
                classes.legacy.insert(m.id.clone());
            }
            Some(ModelClass::Hidden) => {
                classes.hidden.insert(m.id.clone());
            }
            None => {}
        }
    }
    classes
}

/// 模型弹层里的一行。
#[derive(Clone, Debug, PartialEq)]
pub enum ModelPickerRow {
    Model(ModelOption),
    /// 「More models (N)」/「Fewer models」切换行（orca `AgentPickerLegacyModelsToggle`）。
    LegacyToggle {
        total: usize,
        expanded: bool,
    },
}

/// 搜索词有没有真在筛（只有分隔符的查询不算，orca：只敲 `/` `-` 是在浏览，不该露出隐藏的）。
pub fn model_query_is_searching(query: &str) -> bool {
    query
        .chars()
        .any(|c| !(c.is_whitespace() || matches!(c, '-' | '_' | '/' | '.' | ':')))
}

/// 旧模型那一截展开没有：用户点过就按用户的；没点过时当前模型是旧模型就展开（orca
/// `useLegacyModelsExpanded`）。
pub fn legacy_models_expanded(user_choice: Option<bool>, current_is_legacy: bool) -> bool {
    if current_is_legacy {
        return true;
    }
    user_choice.unwrap_or(false)
}

/// 弹层要列的行：命中搜索的、不隐藏的（当前模型照列），旧模型折到最后、展开时接在切换行前。
pub fn model_picker_rows(
    driver: AgentDriverKind,
    models: &[ModelOption],
    query: &str,
    current: Option<&str>,
    legacy_user_choice: Option<bool>,
) -> Vec<ModelPickerRow> {
    let classes = classify_agent_models(driver, models);
    let searching = model_query_is_searching(query);
    let is_current = |m: &ModelOption| current.is_some_and(|c| c.eq_ignore_ascii_case(&m.id));
    let listed: Vec<&ModelOption> = models
        .iter()
        .filter(|m| model_option_search_matches(query, m))
        .filter(|m| searching || !classes.hidden.contains(&m.id) || is_current(m))
        .collect();
    let folded = |m: &ModelOption| !searching && classes.legacy.contains(&m.id);
    let current_is_legacy = models
        .iter()
        .any(|m| is_current(m) && classes.legacy.contains(&m.id));
    let expanded = legacy_models_expanded(legacy_user_choice, current_is_legacy);
    let mut rows: Vec<ModelPickerRow> = listed
        .iter()
        .filter(|m| !folded(m))
        .map(|m| ModelPickerRow::Model((*m).clone()))
        .collect();
    let legacy: Vec<&ModelOption> = listed.iter().copied().filter(|m| folded(m)).collect();
    if !legacy.is_empty() {
        if expanded {
            rows.extend(legacy.iter().map(|m| ModelPickerRow::Model((*m).clone())));
        }
        rows.push(ModelPickerRow::LegacyToggle {
            total: legacy.len(),
            expanded,
        });
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(id: &str) -> ModelOption {
        ModelOption {
            id: id.into(),
            label: id.into(),
            ..Default::default()
        }
    }

    fn resolved(id: &str, to: &str) -> ModelOption {
        ModelOption {
            resolved_id: Some(to.into()),
            ..model(id)
        }
    }

    fn ids(rows: &[ModelPickerRow]) -> Vec<String> {
        rows.iter()
            .map(|r| match r {
                ModelPickerRow::Model(m) => m.id.clone(),
                ModelPickerRow::LegacyToggle { total, expanded } => {
                    format!("<toggle {total} {expanded}>")
                }
            })
            .collect()
    }

    #[test]
    fn codex_同族被取代与旧主版本算旧模型_默认行不动() {
        let models = vec![
            model("gpt-6.1-sol"),
            model("gpt-6-sol"),
            model("gpt-6.1"),
            model("gpt-5.4"),
            ModelOption {
                is_default: true,
                ..model("gpt-5.5")
            },
            model("o3"),
        ];
        let classes = classify_agent_models(AgentDriverKind::CodexAppServer, &models);
        let mut legacy: Vec<_> = classes.legacy.iter().cloned().collect();
        legacy.sort();
        assert_eq!(legacy, vec!["gpt-5.4".to_string(), "gpt-6-sol".to_string()]);
        assert!(classes.hidden.is_empty());
    }

    #[test]
    fn claude_同族短别名隐藏_别的覆盖只折叠() {
        let models = vec![
            model("default"),
            resolved("opus", "claude-opus-5-5"),
            resolved("claude-opus-5-5", "claude-opus-5-5"),
            resolved("opusplan", "claude-opus-5-5"),
            model("sonnet"),
            model("claude-sonnet-5-0"),
            // 解析到的型号不在列表里：没有证据，不动
            resolved("haiku", "claude-haiku-5-0"),
        ];
        let classes = classify_agent_models(AgentDriverKind::ClaudeStream, &models);
        assert_eq!(classes.hidden, HashSet::from(["opus".to_string()]));
        assert_eq!(
            classes.legacy,
            HashSet::from(["opusplan".to_string(), "sonnet".to_string()])
        );
        assert!(
            classify_agent_models(AgentDriverKind::AgyAcp, &models)
                .legacy
                .is_empty()
        );
    }

    #[test]
    fn 弹层行_旧模型折到最后_搜索时全列_当前模型照列() {
        let models = vec![
            model("default"),
            resolved("opus", "claude-opus-5-5"),
            resolved("claude-opus-5-5", "claude-opus-5-5"),
            model("sonnet"),
            model("claude-sonnet-5-0"),
        ];
        let d = AgentDriverKind::ClaudeStream;
        // 不搜：隐藏的不列，旧模型折起来
        assert_eq!(
            ids(&model_picker_rows(d, &models, "", None, None)),
            vec![
                "default",
                "claude-opus-5-5",
                "claude-sonnet-5-0",
                "<toggle 1 false>"
            ]
        );
        // 展开
        assert_eq!(
            ids(&model_picker_rows(d, &models, "", None, Some(true))),
            vec![
                "default",
                "claude-opus-5-5",
                "claude-sonnet-5-0",
                "sonnet",
                "<toggle 1 true>"
            ]
        );
        // 当前模型是旧模型：自动展开；当前模型是隐藏的：照列
        assert_eq!(
            ids(&model_picker_rows(d, &models, "", Some("sonnet"), None)),
            vec![
                "default",
                "claude-opus-5-5",
                "claude-sonnet-5-0",
                "sonnet",
                "<toggle 1 true>"
            ]
        );
        assert_eq!(
            ids(&model_picker_rows(d, &models, "", Some("opus"), None)),
            vec![
                "default",
                "opus",
                "claude-opus-5-5",
                "claude-sonnet-5-0",
                "<toggle 1 false>"
            ]
        );
        // 搜索：隐藏的也出、不折叠
        assert_eq!(
            ids(&model_picker_rows(d, &models, "opus", None, None)),
            vec!["opus", "claude-opus-5-5"]
        );
        // 只有分隔符不算在搜
        assert!(!model_query_is_searching(" -/ "));
        assert_eq!(
            ids(&model_picker_rows(d, &models, "-", None, None))
                .last()
                .cloned(),
            Some("<toggle 1 false>".to_string())
        );
    }

    #[test]
    fn 版本号解析() {
        assert_eq!(
            versioned_model_id("gpt-6.1-sol"),
            Some(("gpt".into(), vec![6, 1], "sol".into()))
        );
        assert_eq!(
            versioned_model_id("gpt-5"),
            Some(("gpt".into(), vec![5], String::new()))
        );
        assert_eq!(versioned_model_id("o3"), None);
        assert_eq!(versioned_model_id("gpt-x"), None);
        assert_eq!(
            claude_versioned_family("claude-opus-5-5[1m]"),
            Some("opus[1m]".into())
        );
        assert_eq!(claude_alias_family("opus[1m]"), Some("opus[1m]".into()));
        assert_eq!(claude_alias_family("opusplan"), Some("opusplan".into()));
        assert_eq!(claude_alias_family("claude-x"), None);
    }
}
