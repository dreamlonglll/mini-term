//! Claude Code 自动压缩窗口（auto-compact window）解析：GUI 会话上下文环的分母。
//!
//! 口径照官方文档 model-config「Set the auto-compact window」与 settings-reference `modelSettings`：
//! - 环境变量 `CLAUDE_CODE_AUTO_COMPACT_WINDOW` 压过一切设置（GUI 会话不传 `--autocompact`）。纯数字
//!   即 token 数，可带 `k` / `M` 后缀；不足 100k 按 100k 下限；读不懂的值 CLI 忽略，这里也忽略。
//!   设置文件 `env` 块里的同名变量会被 CLI 套进自己的进程环境，所以压过宿主进程环境。
//! - 设置文件按 local（`<cwd>/.claude/settings.local.json`）> project（`<cwd>/.claude/settings.json`）
//!   \> user（`$CLAUDE_CONFIG_DIR/settings.json`，缺省 `~/.claude/settings.json`）逐个看，第一个对该
//!   模型给出值的文件说了算；同一文件里 `modelSettings.<模型>.autoCompactWindow` 压过顶层
//!   `autoCompactWindow`。`modelSettings` 的键是规范模型名（`claude-opus-5-5`），会话报上来的
//!   `[1m]` / 日期后缀 / 厂商前缀形式都要对得上。
//! - `"auto"`（或哪儿都没设）= Anthropic 按模型调的窗口，这里不猜，交回 CLI 上报的 `contextWindow`。
//! - 关了自动压缩（`autoCompactEnabled: false` 或 `DISABLE_COMPACT`）就没有压缩窗口可言，同样交回。
//! - 最终值封顶到模型自身的上下文窗口（CLI 也这么做），封顶在驱动拿到 `modelUsage` 时做。
//!
//! 没覆盖 managed settings（MDM / 服务端下发）与 `--settings`：GUI 会话不传后者，前者读不全。
//! CLI 只在会话启动时读 `modelSettings`，所以驱动按「进程 × 模型」解析一次，不监听文件变化。

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use super::transport::env_lookup;

const ENV_WINDOW: &str = "CLAUDE_CODE_AUTO_COMPACT_WINDOW";
const ENV_DISABLE_COMPACT: &str = "DISABLE_COMPACT";
const MIN_WINDOW: u64 = 100_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowSetting {
    Auto,
    Tokens(u64),
}

/// 按 Claude 子进程实际拿到的环境与 `cwd` 下的设置文件解析 `model` 的自动压缩窗口；
/// `None` = 交回模型自身窗口。环境取终端基础环境（transport 拉起子进程时用的同一份），
/// 不读宿主进程启动时继承的那份，口径才与子进程一致。
pub fn resolve_autocompact_window(cwd: &Path, model: &str) -> Option<u64> {
    let env = mt_pty::terminal_base_env();
    let lookup = |key: &str| env_lookup(&env, key).map(String::from);
    let files: Vec<Value> = settings_paths(cwd, lookup("CLAUDE_CONFIG_DIR"))
        .iter()
        .filter_map(|p| read_json(p))
        .collect();
    resolve_with(&lookup, &files, model)
}

/// 小写、去掉 `[1m]` 一类方括号后缀，用作模型身份比较。
pub(crate) fn normalize_model(raw: &str) -> String {
    let s = raw.trim().to_ascii_lowercase();
    match s.find('[') {
        Some(i) => s[..i].trim_end().to_string(),
        None => s,
    }
}

/// 优先级从高到低：local、project、user。
fn settings_paths(cwd: &Path, claude_config_dir: Option<String>) -> Vec<PathBuf> {
    let user_dir = claude_config_dir
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".claude")));
    let project_dir = cwd.join(".claude");
    let mut paths = vec![
        project_dir.join("settings.local.json"),
        project_dir.join("settings.json"),
    ];
    // cwd 就是主目录时 project 与 user 是同一个文件，只读一次
    if let Some(user) = user_dir.map(|d| d.join("settings.json"))
        && !paths.contains(&user)
    {
        paths.push(user);
    }
    paths
}

fn read_json(path: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

/// `files` 按优先级从高到低排列。
fn resolve_with(env: &dyn Fn(&str) -> Option<String>, files: &[Value], model: &str) -> Option<u64> {
    let lookup = |key: &str| settings_env(files, key).or_else(|| env(key));
    if lookup(ENV_DISABLE_COMPACT).is_some_and(|v| is_truthy(&v)) {
        return None;
    }
    let auto_compact_enabled = files
        .iter()
        .find_map(|f| f.get("autoCompactEnabled").and_then(Value::as_bool));
    if auto_compact_enabled == Some(false) {
        return None;
    }
    if let Some(n) = lookup(ENV_WINDOW).and_then(|raw| parse_env_window(&raw)) {
        return Some(n);
    }
    match files.iter().find_map(|f| file_window(f, model))? {
        WindowSetting::Auto => None,
        WindowSetting::Tokens(n) => Some(n),
    }
}

fn settings_env(files: &[Value], key: &str) -> Option<String> {
    files.iter().find_map(|f| match f.get("env")?.get(key)? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    })
}

fn is_truthy(v: &str) -> bool {
    let v = v.trim().to_ascii_lowercase();
    !v.is_empty() && !matches!(v.as_str(), "0" | "false" | "no" | "off")
}

/// CLI 对环境变量的读法：纯数字就是 token 数（`200` 是 200 token，不是 200k），可带 `k` / `M`；
/// 不足下限抬到 100k。
fn parse_env_window(raw: &str) -> Option<u64> {
    parse_token_count(raw).map(|n| n.max(MIN_WINDOW))
}

fn parse_token_count(raw: &str) -> Option<u64> {
    let s = raw.trim();
    let (digits, mul) = match s.char_indices().last()? {
        (i, 'k' | 'K') => (&s[..i], 1_000.0),
        (i, 'm' | 'M') => (&s[..i], 1_000_000.0),
        _ => (s, 1.0),
    };
    let n: f64 = digits.trim().parse().ok()?;
    if !n.is_finite() || n <= 0.0 {
        return None;
    }
    Some((n * mul).round() as u64)
}

/// 设置文件里的值：≥ 100k 的 token 数或 `"auto"`；别的形状 CLI 的 schema 拒收、跳过该条。
fn parse_setting(v: &Value) -> Option<WindowSetting> {
    match v {
        Value::String(s) if s.trim().eq_ignore_ascii_case("auto") => Some(WindowSetting::Auto),
        Value::Number(n) => n
            .as_u64()
            .filter(|&t| t >= MIN_WINDOW)
            .map(WindowSetting::Tokens),
        _ => None,
    }
}

/// 一个设置文件对该模型的结论；`None` = 这个文件没提，看下一个。
fn file_window(settings: &Value, model: &str) -> Option<WindowSetting> {
    settings
        .get("modelSettings")
        .and_then(Value::as_object)
        .and_then(|map| model_entry(map, model))
        .and_then(|entry| entry.get("autoCompactWindow"))
        .and_then(parse_setting)
        .or_else(|| settings.get("autoCompactWindow").and_then(parse_setting))
}

/// 精确命中优先，否则取能对上的最长键。
fn model_entry<'a>(map: &'a Map<String, Value>, model: &str) -> Option<&'a Value> {
    let model = normalize_model(model);
    if model.is_empty() {
        return None;
    }
    map.iter()
        .filter_map(|(key, entry)| {
            let key = normalize_model(key);
            model_matches(&model, &key).then(|| (key == model, key.len(), entry))
        })
        .max_by_key(|(exact, len, _)| (*exact, *len))
        .map(|(_, _, entry)| entry)
}

/// `key` 是规范名（`claude-opus-5-5`）；`model` 可带厂商前缀（`us.anthropic.` / `anthropic/`）、
/// 日期后缀（`-20250929` / `@20250929`）或厂商版本尾巴（`-v1:0`）。要挡住 `claude-opus-5` 误配
/// `claude-opus-5-5`：键后面只能是结尾、`@`、`:`、`-v<数字>` 或 8 位日期。
fn model_matches(model: &str, key: &str) -> bool {
    if key.is_empty() {
        return false;
    }
    model.match_indices(key).any(|(start, _)| {
        let boundary = start == 0 || model[..start].ends_with(['.', '/', ':']);
        boundary && tail_ok(&model[start + key.len()..])
    })
}

fn tail_ok(tail: &str) -> bool {
    if tail.is_empty() || tail.starts_with('@') || tail.starts_with(':') {
        return true;
    }
    let Some(rest) = tail.strip_prefix('-') else {
        return false;
    };
    if let Some(ver) = rest.strip_prefix('v') {
        return ver.starts_with(|c: char| c.is_ascii_digit());
    }
    let date_len = rest.chars().take_while(char::is_ascii_digit).count();
    date_len == 8 && tail_ok(&rest[8..])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn no_env(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn per_model_window_beats_top_level_in_same_file() {
        let user = json!({
            "autoCompactWindow": 300000,
            "modelSettings": { "claude-opus-5-5": { "effortLevel": "xhigh", "autoCompactWindow": 500000 } }
        });
        assert_eq!(
            resolve_with(&no_env, std::slice::from_ref(&user), "claude-opus-5-5"),
            Some(500_000)
        );
        // 没有专属条目的模型落到顶层
        assert_eq!(
            resolve_with(&no_env, &[user], "claude-sonnet-5-5"),
            Some(300_000)
        );
    }

    #[test]
    fn model_key_matches_1m_date_and_provider_forms() {
        let user =
            json!({ "modelSettings": { "claude-opus-5-5": { "autoCompactWindow": 500000 } } });
        for model in [
            "claude-opus-5-5",
            "claude-opus-5-5[1m]",
            "Claude-Opus-5-5",
            "claude-opus-5-5-20261101",
            "claude-opus-5-5@20261101",
            "us.anthropic.claude-opus-5-5-v1:0",
            "anthropic/claude-opus-5-5",
        ] {
            assert_eq!(
                resolve_with(&no_env, std::slice::from_ref(&user), model),
                Some(500_000),
                "{model}"
            );
        }
        for model in [
            "claude-opus-5",
            "claude-opus-5-5-1",
            "opus",
            "<synthetic>",
            "",
        ] {
            assert_eq!(
                resolve_with(&no_env, std::slice::from_ref(&user), model),
                None,
                "{model}"
            );
        }
    }

    #[test]
    fn shorter_key_does_not_capture_longer_model_name() {
        let user = json!({ "modelSettings": {
            "claude-opus-5": { "autoCompactWindow": 200000 },
            "claude-opus-5-5": { "autoCompactWindow": 600000 }
        } });
        assert_eq!(
            resolve_with(&no_env, std::slice::from_ref(&user), "claude-opus-5-5"),
            Some(600_000)
        );
        assert_eq!(
            resolve_with(&no_env, &[user], "claude-opus-5"),
            Some(200_000)
        );
    }

    #[test]
    fn first_file_that_mentions_the_model_decides() {
        let local = json!({ "theme": "dark" });
        let project = json!({ "autoCompactWindow": 250000 });
        let user =
            json!({ "modelSettings": { "claude-opus-5-5": { "autoCompactWindow": 500000 } } });
        // project 的顶层值压过 user 的模型专属值：跨文件按文件优先级，不按键的具体程度
        assert_eq!(
            resolve_with(&no_env, &[local, project, user], "claude-opus-5-5"),
            Some(250_000)
        );
    }

    #[test]
    fn auto_or_unset_hands_back_to_model_window() {
        let local = json!({ "autoCompactWindow": "auto" });
        let user =
            json!({ "modelSettings": { "claude-opus-5-5": { "autoCompactWindow": 500000 } } });
        assert_eq!(
            resolve_with(&no_env, &[local, user], "claude-opus-5-5"),
            None
        );
        assert_eq!(resolve_with(&no_env, &[json!({})], "claude-opus-5-5"), None);
        assert_eq!(resolve_with(&no_env, &[], "claude-opus-5-5"), None);
    }

    #[test]
    fn invalid_setting_values_are_skipped() {
        let local = json!({ "autoCompactWindow": 50000 });
        let project = json!({ "autoCompactWindow": "500k" });
        let user = json!({ "autoCompactWindow": 400000 });
        assert_eq!(
            resolve_with(&no_env, &[local, project, user], "claude-opus-5-5"),
            Some(400_000)
        );
    }

    #[test]
    fn env_window_beats_settings_and_follows_cli_parsing() {
        let user =
            json!({ "modelSettings": { "claude-opus-5-5": { "autoCompactWindow": 500000 } } });
        let env_with =
            |val: &'static str| move |k: &str| (k == ENV_WINDOW).then(|| val.to_string());
        let files = [user];
        assert_eq!(
            resolve_with(&env_with("200000"), &files, "claude-opus-5-5"),
            Some(200_000)
        );
        assert_eq!(
            resolve_with(&env_with("300k"), &files, "claude-opus-5-5"),
            Some(300_000)
        );
        assert_eq!(
            resolve_with(&env_with("1M"), &files, "claude-opus-5-5"),
            Some(1_000_000)
        );
        // 不带后缀的小数字按 token 数读，抬到 100k 下限
        assert_eq!(
            resolve_with(&env_with("200"), &files, "claude-opus-5-5"),
            Some(100_000)
        );
        // 读不懂就忽略，回落到设置文件
        assert_eq!(
            resolve_with(&env_with("huge"), &files, "claude-opus-5-5"),
            Some(500_000)
        );
    }

    #[test]
    fn settings_env_block_beats_process_env() {
        let user = json!({ "env": { "CLAUDE_CODE_AUTO_COMPACT_WINDOW": "250000" } });
        let env = |k: &str| (k == ENV_WINDOW).then(|| "700000".to_string());
        assert_eq!(
            resolve_with(&env, &[user], "claude-opus-5-5"),
            Some(250_000)
        );
    }

    #[test]
    fn disabled_auto_compaction_has_no_window() {
        let user = json!({
            "autoCompactEnabled": false,
            "modelSettings": { "claude-opus-5-5": { "autoCompactWindow": 500000 } }
        });
        assert_eq!(resolve_with(&no_env, &[user], "claude-opus-5-5"), None);

        let user = json!({ "autoCompactWindow": 500000 });
        let env = |k: &str| (k == ENV_DISABLE_COMPACT).then(|| "1".to_string());
        assert_eq!(
            resolve_with(&env, std::slice::from_ref(&user), "claude-opus-5-5"),
            None
        );
        let env_off = |k: &str| (k == ENV_DISABLE_COMPACT).then(|| "0".to_string());
        assert_eq!(
            resolve_with(&env_off, &[user], "claude-opus-5-5"),
            Some(500_000)
        );
    }

    #[test]
    fn local_true_overrides_user_disabled() {
        let local = json!({ "autoCompactEnabled": true });
        let user = json!({ "autoCompactEnabled": false, "autoCompactWindow": 500000 });
        assert_eq!(
            resolve_with(&no_env, &[local, user], "claude-opus-5-5"),
            Some(500_000)
        );
    }

    #[test]
    fn normalize_model_strips_bracket_suffix_and_case() {
        assert_eq!(normalize_model(" Claude-Opus-5-5[1m] "), "claude-opus-5-5");
        assert_eq!(normalize_model("claude-sonnet-5-5"), "claude-sonnet-5-5");
    }
}
