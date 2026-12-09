//! 跨端共享的本地 Agent Skills / Commands 发现与 Frontmatter 解析。
//!
//! 被两条链路共用（保持 PC 端 GUI AI 会话与手机端 `/` 补全 100% 同口径）：
//! - `mt-service::agent_session`：为 Claude / Codex / Antigravity GUI 会话提供技能清单、
//!   `user-invocable: false` 过滤与 `disable-model-invocation: true` 派发元信息；
//! - `mt-relay::assist`：响应手机端 `RequestProjectSkills`，只下发名称、简述与来源。
//!
//! # 安全边界
//!
//! - **只读且有界**：每个 `SKILL.md` / 命令 `.md` 最多读前 [`MAX_SKILL_HEADER_BYTES`] 字节
//!   解析 YAML frontmatter 与首段描述，绝不读取/外传完整技能正文；
//! - **目录上限**：每个技能目录最多扫描 [`MAX_SKILLS_PER_DIR`] 项，并对目录做
//!   `canonicalize` 去重，防止软链接重复扫描。

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::AgentKind;

/// 单个技能文件最多读取的头部字节数（覆盖 YAML frontmatter 与首段描述）。
const MAX_SKILL_HEADER_BYTES: usize = 4096;

/// 每个技能目录最多扫描的条目数。
const MAX_SKILLS_PER_DIR: usize = 200;

/// 技能描述字符数上限。
const MAX_DESC_CHARS: usize = 120;

/// 技能来源作用域。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SkillScope {
    Project,
    User,
    System,
}

impl SkillScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::User => "user",
            Self::System => "system",
        }
    }

    const fn sort_rank(self) -> u8 {
        match self {
            Self::Project => 0,
            Self::User => 1,
            Self::System => 2,
        }
    }
}

/// 一条从本地磁盘发现的可用 Skill / Command 元信息。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredSkill {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub description: String,
    pub path: PathBuf,
    pub scope: SkillScope,
    /// 是否启用（如受 Claude `settings.json` 的 `skillOverrides: off` 控制）。
    pub enabled: bool,
    /// 是否允许用户在 `/` 与 `$` 菜单中主动调用（对应 frontmatter `user-invocable: false`）。
    pub user_invocable: bool,
    /// 是否禁止模型自主调用（对应 frontmatter `disable-model-invocation: true` 或
    /// Claude `skillOverrides: user-invocable-only`）。用户仍可在菜单中主动触发；
    /// 在 Claude 多 skill 派发时，非末尾项需附带原始 `SKILL.md` 路径提示。
    pub user_invocation_only: bool,
}

impl DiscoveredSkill {
    /// 与 t3code `isProviderSkillUserInvocable` 同口径：启用且未被标记为 `user-invocable: false`。
    pub fn is_menu_visible(&self) -> bool {
        self.enabled && self.user_invocable
    }
}

/// 终端写穿场景下各 Agent 调用 skill 时使用的前缀（Codex TUI 认 `$`，其余认 `/`）。
pub const fn skill_prefix_for_agent(kind: Option<AgentKind>) -> &'static str {
    match kind {
        Some(AgentKind::Codex) => "$",
        _ => "/",
    }
}

/// 扫描目标项目与当前 AI agent 的本地 Skills / Commands（返回全量发现项，含被禁用/隐藏项）。
pub fn discover_skills(project_root: &Path, kind: Option<AgentKind>) -> Vec<DiscoveredSkill> {
    let home = dirs::home_dir();
    discover_skills_with_home(project_root, home.as_deref(), kind)
}

/// 扫描并过滤出可在 `/` 和 `$` 菜单中向用户展示的 Skills（剔除禁用及 `user-invocable: false`）。
pub fn discover_user_invocable_skills(
    project_root: &Path,
    kind: Option<AgentKind>,
) -> Vec<DiscoveredSkill> {
    discover_skills(project_root, kind)
        .into_iter()
        .filter(DiscoveredSkill::is_menu_visible)
        .collect()
}

/// 可注入用户主目录的扫描入口（供单元测试隔离真实 `$HOME`）。
pub fn discover_skills_with_home(
    project_root: &Path,
    home: Option<&Path>,
    kind: Option<AgentKind>,
) -> Vec<DiscoveredSkill> {
    discover_skills_with_env(
        project_root,
        home,
        kind,
        std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).as_deref(),
        std::env::var_os("CODEX_HOME").map(PathBuf::from).as_deref(),
    )
}

#[derive(Clone, Copy)]
enum SkillDirLayout {
    /// `<dir>/<skill-name>/SKILL.md`（大小写不敏感匹配 `skill.md`）
    SkillDirs,
    /// `<dir>/<command-name>.md`（Claude Code 自定义命令）
    MarkdownCommands,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ClaudeSkillOverride {
    enabled: bool,
    user_invocation_only: bool,
}

fn discover_skills_with_env(
    project_root: &Path,
    home: Option<&Path>,
    kind: Option<AgentKind>,
    claude_config_dir_env: Option<&Path>,
    codex_home_env: Option<&Path>,
) -> Vec<DiscoveredSkill> {
    let mut sources: Vec<(PathBuf, SkillDirLayout, SkillScope)> = Vec::new();
    let claude_config_dir = claude_config_dir_env
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .or_else(|| home.map(|h| h.join(".claude")));

    match kind {
        Some(AgentKind::Codex) => {
            sources.push((
                project_root.join(".agents").join("skills"),
                SkillDirLayout::SkillDirs,
                SkillScope::Project,
            ));
            sources.push((
                project_root.join(".codex").join("skills"),
                SkillDirLayout::SkillDirs,
                SkillScope::Project,
            ));
            if let Some(codex_home) = codex_home_env.filter(|p| !p.as_os_str().is_empty()) {
                sources.push((
                    codex_home.join("skills"),
                    SkillDirLayout::SkillDirs,
                    SkillScope::User,
                ));
            }
            if let Some(h) = home {
                sources.push((
                    h.join(".codex").join("skills"),
                    SkillDirLayout::SkillDirs,
                    SkillScope::User,
                ));
                sources.push((
                    h.join(".agents").join("skills"),
                    SkillDirLayout::SkillDirs,
                    SkillScope::User,
                ));
            }
        }
        Some(AgentKind::Agy) => {
            // 对齐 t3code `AntigravitySkills.ts`：项目级 `.gemini/skills` / `.agents/skills` /
            // `.agent/skills` + 兼容 `.claude/skills`；用户级 `~/.gemini/config/skills` /
            // `~/.gemini/antigravity-cli/skills` / `~/.agents/skills`；系统级 `builtin/skills`。
            sources.push((
                project_root.join(".gemini").join("skills"),
                SkillDirLayout::SkillDirs,
                SkillScope::Project,
            ));
            sources.push((
                project_root.join(".agents").join("skills"),
                SkillDirLayout::SkillDirs,
                SkillScope::Project,
            ));
            sources.push((
                project_root.join(".agent").join("skills"),
                SkillDirLayout::SkillDirs,
                SkillScope::Project,
            ));
            sources.push((
                project_root.join(".claude").join("skills"),
                SkillDirLayout::SkillDirs,
                SkillScope::Project,
            ));
            if let Some(h) = home {
                let gemini = h.join(".gemini");
                let agy_root = gemini.join("antigravity-cli");
                sources.push((
                    gemini.join("config").join("skills"),
                    SkillDirLayout::SkillDirs,
                    SkillScope::User,
                ));
                sources.push((
                    agy_root.join("skills"),
                    SkillDirLayout::SkillDirs,
                    SkillScope::User,
                ));
                sources.push((
                    h.join(".agents").join("skills"),
                    SkillDirLayout::SkillDirs,
                    SkillScope::User,
                ));
                sources.push((
                    agy_root.join("builtin").join("skills"),
                    SkillDirLayout::SkillDirs,
                    SkillScope::System,
                ));
            }
        }
        Some(AgentKind::Pi) | Some(AgentKind::Omp) => {
            sources.push((
                project_root.join(".pi").join("skills"),
                SkillDirLayout::SkillDirs,
                SkillScope::Project,
            ));
            sources.push((
                project_root.join(".omp").join("skills"),
                SkillDirLayout::SkillDirs,
                SkillScope::Project,
            ));
            sources.push((
                project_root.join(".agents").join("skills"),
                SkillDirLayout::SkillDirs,
                SkillScope::Project,
            ));
            if let Some(h) = home {
                sources.push((
                    h.join(".pi").join("agent").join("skills"),
                    SkillDirLayout::SkillDirs,
                    SkillScope::User,
                ));
                sources.push((
                    h.join(".omp").join("agent").join("skills"),
                    SkillDirLayout::SkillDirs,
                    SkillScope::User,
                ));
                sources.push((
                    h.join(".agents").join("skills"),
                    SkillDirLayout::SkillDirs,
                    SkillScope::User,
                ));
            }
        }
        _ => {
            // Claude Code 及未明确识别的 agent：项目与用户级 skills / commands
            sources.push((
                project_root.join(".claude").join("skills"),
                SkillDirLayout::SkillDirs,
                SkillScope::Project,
            ));
            sources.push((
                project_root.join(".claude").join("commands"),
                SkillDirLayout::MarkdownCommands,
                SkillScope::Project,
            ));
            sources.push((
                project_root.join(".agents").join("skills"),
                SkillDirLayout::SkillDirs,
                SkillScope::Project,
            ));
            if let Some(cfg) = claude_config_dir.as_deref() {
                sources.push((
                    cfg.join("skills"),
                    SkillDirLayout::SkillDirs,
                    SkillScope::User,
                ));
                sources.push((
                    cfg.join("commands"),
                    SkillDirLayout::MarkdownCommands,
                    SkillScope::User,
                ));
            }
            if let Some(h) = home {
                sources.push((
                    h.join(".agents").join("skills"),
                    SkillDirLayout::SkillDirs,
                    SkillScope::User,
                ));
            }
        }
    }

    // 项目级先扫、用户级次之、系统级垫底；同名去重时先扫到的高优先级生效。
    let mut seen_dirs: HashSet<PathBuf> = HashSet::new();
    let mut by_name: HashMap<String, DiscoveredSkill> = HashMap::new();

    for (dir, layout, scope) in sources {
        if !dir.is_dir() {
            continue;
        }
        let key = mt_core::path::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        if !seen_dirs.insert(key) {
            continue;
        }
        collect_skills_from_dir(&dir, layout, scope, &mut by_name);
    }

    // Claude（含默认缺省）叠加 settings.json / settings.local.json 的 skillOverrides
    if matches!(kind, None | Some(AgentKind::Claude)) {
        let overrides = read_claude_skill_overrides(claude_config_dir.as_deref(), project_root);
        for skill in by_name.values_mut() {
            if let Some(ov) = overrides.get(&skill.name.to_ascii_lowercase()) {
                skill.enabled = ov.enabled;
                if ov.user_invocation_only {
                    skill.user_invocation_only = true;
                }
            }
        }
    }

    let mut list: Vec<DiscoveredSkill> = by_name.into_values().collect();
    list.sort_by(|a, b| {
        a.scope
            .sort_rank()
            .cmp(&b.scope.sort_rank())
            .then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
    });
    list
}

fn collect_skills_from_dir(
    dir: &Path,
    layout: SkillDirLayout,
    scope: SkillScope,
    out: &mut HashMap<String, DiscoveredSkill>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<(PathBuf, String)> = Vec::new();
    for entry in entries.flatten().take(MAX_SKILLS_PER_DIR) {
        paths.push((
            entry.path(),
            entry.file_name().to_string_lossy().into_owned(),
        ));
    }
    // 确定性顺序，避免不同文件系统遍历顺序导致重名覆盖漂移
    paths.sort_by(|a, b| a.1.cmp(&b.1));

    for (path, file_name) in paths {
        match layout {
            SkillDirLayout::SkillDirs => {
                if !path.is_dir() {
                    continue;
                }
                let Some(skill_md) = find_skill_md_file(&path) else {
                    continue;
                };
                if let Some(item) = parse_skill_file(&skill_md, &file_name, scope) {
                    out.entry(item.name.to_ascii_lowercase()).or_insert(item);
                }
            }
            SkillDirLayout::MarkdownCommands => {
                if !path.is_file() {
                    continue;
                }
                let ext_ok = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("md"));
                if !ext_ok {
                    continue;
                }
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if let Some(item) = parse_skill_file(&path, stem, scope) {
                    out.entry(item.name.to_ascii_lowercase()).or_insert(item);
                }
            }
        }
    }
}

/// 大小写不敏感查找目录内的 `SKILL.md` / `skill.md`（优先精确 `SKILL.md`）。
fn find_skill_md_file(dir: &Path) -> Option<PathBuf> {
    let direct = dir.join("SKILL.md");
    if direct.is_file() {
        return Some(direct);
    }
    let rd = std::fs::read_dir(dir).ok()?;
    for entry in rd.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.eq_ignore_ascii_case("skill.md") {
            let p = entry.path();
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

#[derive(Default)]
struct ParsedFrontmatter {
    name: Option<String>,
    display_name: Option<String>,
    description: Option<String>,
    user_invocable: Option<bool>,
    disable_model_invocation: Option<bool>,
}

fn parse_skill_file(
    path: &Path,
    fallback_name: &str,
    scope: SkillScope,
) -> Option<DiscoveredSkill> {
    let header = read_prefix_utf8(path, MAX_SKILL_HEADER_BYTES)?;
    let (fm, body) = parse_frontmatter(&header);
    let raw_name = fm.name.unwrap_or_else(|| fallback_name.to_string());
    let name = sanitize_skill_name(&raw_name)?;
    let display_name = fm
        .display_name
        .map(|s| truncate_single_line(&s, 64))
        .filter(|s| !s.is_empty() && s != &name);
    let desc_raw = fm
        .description
        .or_else(|| first_non_empty_line(body))
        .unwrap_or_default();
    let description = truncate_single_line(&desc_raw, MAX_DESC_CHARS);
    Some(DiscoveredSkill {
        name,
        display_name,
        description,
        path: path.to_path_buf(),
        scope,
        enabled: true,
        user_invocable: fm.user_invocable.unwrap_or(true),
        user_invocation_only: fm.disable_model_invocation.unwrap_or(false),
    })
}

fn read_prefix_utf8(path: &Path, limit: usize) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut buf = Vec::with_capacity(limit.min(1024));
    file.take(limit as u64).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// 轻量 YAML frontmatter 解析：支持单行 scalar、引号 scalar、多行块标量（`|`/`>`）与
/// YAML 1.1 布尔值（`true`/`false`/`yes`/`no`/`on`/`off`/`y`/`n`/`1`/`0`）。
fn parse_frontmatter(text: &str) -> (ParsedFrontmatter, &str) {
    let trimmed = text.trim_start_matches('\u{feff}');
    let Some(rest) = trimmed
        .strip_prefix("---\r\n")
        .or_else(|| trimmed.strip_prefix("---\n"))
    else {
        return (ParsedFrontmatter::default(), trimmed);
    };

    let mut fm = ParsedFrontmatter::default();
    let mut body = "";
    let mut offset = 0usize;
    let mut active_block_key: Option<String> = None;
    let mut active_block_buf = String::new();

    let flush_block = |fm: &mut ParsedFrontmatter, key: &mut Option<String>, buf: &mut String| {
        if let Some(k) = key.take() {
            let val = buf.trim().to_string();
            buf.clear();
            if !val.is_empty() {
                apply_frontmatter_kv(fm, &k, &val);
            }
        }
    };

    for line in rest.split_inclusive('\n') {
        offset += line.len();
        let line_no_nl = line.trim_end_matches(['\r', '\n']);
        let clean = line_no_nl.trim();
        if clean == "---" || clean == "..." {
            flush_block(&mut fm, &mut active_block_key, &mut active_block_buf);
            body = &rest[offset..];
            break;
        }

        // 正在收集 `|` / `>` 多行块标量：以空白缩进起头或空行继续归入
        if active_block_key.is_some() {
            let is_indented = line_no_nl.starts_with(' ') || line_no_nl.starts_with('\t');
            if is_indented || clean.is_empty() {
                if !clean.is_empty() {
                    if !active_block_buf.is_empty() {
                        active_block_buf.push(' ');
                    }
                    active_block_buf.push_str(clean);
                }
                continue;
            }
            flush_block(&mut fm, &mut active_block_key, &mut active_block_buf);
        }

        if clean.is_empty() || clean.starts_with('#') {
            continue;
        }
        // 只把顶层键（无前导缩进）作为 frontmatter 字段
        if line_no_nl.starts_with(' ') || line_no_nl.starts_with('\t') {
            continue;
        }

        if let Some((k, raw_v)) = line_no_nl.split_once(':') {
            let key = k.trim();
            let v_trimmed = raw_v.trim();
            if matches!(
                v_trimmed,
                "|" | ">" | "|-" | ">-" | "|+" | ">+"
            ) {
                active_block_key = Some(key.to_ascii_lowercase());
                active_block_buf.clear();
                continue;
            }
            let val = unquote_yaml_scalar(strip_inline_yaml_comment(v_trimmed));
            if !val.is_empty() {
                apply_frontmatter_kv(&mut fm, key, val);
            }
        }
    }
    flush_block(&mut fm, &mut active_block_key, &mut active_block_buf);

    (fm, body)
}

fn apply_frontmatter_kv(fm: &mut ParsedFrontmatter, key: &str, val: &str) {
    if key.eq_ignore_ascii_case("name") && fm.name.is_none() {
        fm.name = Some(val.to_string());
    } else if (key.eq_ignore_ascii_case("display-name")
        || key.eq_ignore_ascii_case("displayName"))
        && fm.display_name.is_none()
    {
        fm.display_name = Some(val.to_string());
    } else if (key.eq_ignore_ascii_case("description")
        || key.eq_ignore_ascii_case("short-description"))
        && fm.description.is_none()
    {
        fm.description = Some(val.to_string());
    } else if (key.eq_ignore_ascii_case("user-invocable")
        || key.eq_ignore_ascii_case("userInvocable"))
        && fm.user_invocable.is_none()
    {
        fm.user_invocable = parse_yaml_bool(val);
    } else if (key.eq_ignore_ascii_case("disable-model-invocation")
        || key.eq_ignore_ascii_case("disableModelInvocation"))
        && fm.disable_model_invocation.is_none()
    {
        fm.disable_model_invocation = parse_yaml_bool(val);
    }
}

/// 解析 YAML 1.1 布尔标量（对齐 t3code `ClaudeSkills.ts::parseFrontmatterBoolean`）。
fn parse_yaml_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "y" | "1" => Some(true),
        "false" | "no" | "off" | "n" | "0" => Some(false),
        _ => None,
    }
}

fn strip_inline_yaml_comment(raw: &str) -> &str {
    if raw.starts_with('"') || raw.starts_with('\'') {
        return raw;
    }
    if let Some(pos) = raw.find(" #") {
        raw[..pos].trim_end()
    } else if let Some(pos) = raw.find("\t#") {
        raw[..pos].trim_end()
    } else {
        raw
    }
}

fn unquote_yaml_scalar(raw: &str) -> &str {
    if raw.len() >= 2
        && ((raw.starts_with('"') && raw.ends_with('"'))
            || (raw.starts_with('\'') && raw.ends_with('\'')))
    {
        &raw[1..raw.len() - 1]
    } else {
        raw
    }
}

fn first_non_empty_line(body: &str) -> Option<String> {
    body.lines()
        .map(|l| l.trim().trim_start_matches('#').trim())
        .find(|l| !l.is_empty())
        .map(str::to_string)
}

fn sanitize_skill_name(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .trim()
        .trim_start_matches(['/', '$'])
        .chars()
        .filter(|c| !c.is_control() && !c.is_whitespace())
        .take(64)
        .collect();
    (!cleaned.is_empty()).then_some(cleaned)
}

fn truncate_single_line(raw: &str, max_chars: usize) -> String {
    let compact: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut out = String::new();
    for (i, ch) in compact.chars().enumerate() {
        if i >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

/// 读取 Claude `settings.json` / `settings.local.json` 中的 `skillOverrides`（按低到高优先级叠加）。
fn read_claude_skill_overrides(
    claude_config_dir: Option<&Path>,
    project_root: &Path,
) -> HashMap<String, ClaudeSkillOverride> {
    let mut paths: Vec<PathBuf> = Vec::new();
    if let Some(cfg) = claude_config_dir {
        paths.push(cfg.join("settings.json"));
    }
    paths.push(project_root.join(".claude").join("settings.json"));
    paths.push(project_root.join(".claude").join("settings.local.json"));

    let mut merged: HashMap<String, ClaudeSkillOverride> = HashMap::new();
    for path in paths {
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        let Some(obj) = val.get("skillOverrides").and_then(serde_json::Value::as_object) else {
            continue;
        };
        // 对齐 Claude CLI / t3code：整张 map 全合法才应用，防止单条非法配置产生半生效状态
        let mut parsed_file: Vec<(String, ClaudeSkillOverride)> = Vec::with_capacity(obj.len());
        let mut all_valid = true;
        for (name, v) in obj {
            let Some(mode) = v.as_str() else {
                all_valid = false;
                break;
            };
            let ov = match mode {
                "off" => ClaudeSkillOverride {
                    enabled: false,
                    user_invocation_only: false,
                },
                "user-invocable-only" => ClaudeSkillOverride {
                    enabled: true,
                    user_invocation_only: true,
                },
                "on" | "name-only" => ClaudeSkillOverride {
                    enabled: true,
                    user_invocation_only: false,
                },
                _ => {
                    all_valid = false;
                    break;
                }
            };
            parsed_file.push((name.trim().to_ascii_lowercase(), ov));
        }
        if all_valid {
            for (k, v) in parsed_file {
                merged.insert(k, v);
            }
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "mt-ai-skills-{tag}-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn parses_frontmatter_flags_and_multiline_description() {
        let content = "---\nname: deploy-prod\ndescription: >-\n  Safe production\n  deployment workflow\nuser-invocable: no\ndisable-model-invocation: yes\n---\n# Heading\n";
        let (fm, _) = parse_frontmatter(content);
        assert_eq!(fm.name.as_deref(), Some("deploy-prod"));
        assert_eq!(
            fm.description.as_deref(),
            Some("Safe production deployment workflow")
        );
        assert_eq!(fm.user_invocable, Some(false));
        assert_eq!(fm.disable_model_invocation, Some(true));
    }

    #[test]
    fn claude_discovery_respects_user_invocable_and_skill_overrides() {
        let base = temp_dir("claude-overrides");
        let proj = base.join("proj");
        let home = base.join("home");
        std::fs::create_dir_all(proj.join(".claude/skills/deploy")).unwrap();
        std::fs::create_dir_all(proj.join(".claude/skills/internal-helper")).unwrap();
        std::fs::create_dir_all(proj.join(".claude/skills/muted")).unwrap();
        std::fs::create_dir_all(home.join(".claude/skills/deploy")).unwrap();

        std::fs::write(
            proj.join(".claude/skills/deploy/SKILL.md"),
            "---\nname: deploy\ndescription: Project deploy\ndisable-model-invocation: true\n---\n",
        )
        .unwrap();
        std::fs::write(
            home.join(".claude/skills/deploy/SKILL.md"),
            "---\nname: deploy\ndescription: User deploy\n---\n",
        )
        .unwrap();
        std::fs::write(
            proj.join(".claude/skills/internal-helper/SKILL.md"),
            "---\nname: internal-helper\ndescription: Model only\nuser-invocable: false\n---\n",
        )
        .unwrap();
        std::fs::write(
            proj.join(".claude/skills/muted/SKILL.md"),
            "---\nname: muted\ndescription: Turned off in settings\n---\n",
        )
        .unwrap();
        std::fs::write(
            proj.join(".claude/settings.local.json"),
            r#"{"skillOverrides":{"muted":"off"}}"#,
        )
        .unwrap();

        let all = discover_skills_with_env(&proj, Some(&home), Some(AgentKind::Claude), None, None);
        assert_eq!(all.len(), 3);

        let visible: Vec<_> = all
            .into_iter()
            .filter(DiscoveredSkill::is_menu_visible)
            .collect();
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].name, "deploy");
        assert_eq!(visible[0].scope, SkillScope::Project);
        assert_eq!(visible[0].description, "Project deploy");
        assert!(visible[0].user_invocation_only);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn agy_discovery_scans_gemini_agent_and_builtin_system_scopes() {
        let base = temp_dir("agy-scopes");
        let proj = base.join("proj");
        let home = base.join("home");
        std::fs::create_dir_all(proj.join(".gemini/skills/gem-skill")).unwrap();
        std::fs::create_dir_all(proj.join(".agent/skills/agent-skill")).unwrap();
        std::fs::create_dir_all(home.join(".gemini/config/skills/cfg-skill")).unwrap();
        std::fs::create_dir_all(home.join(".gemini/antigravity-cli/builtin/skills/guide")).unwrap();

        std::fs::write(
            proj.join(".gemini/skills/gem-skill/skill.md"),
            "---\nname: gem-skill\ndescription: Gemini workspace skill\n---\n",
        )
        .unwrap();
        std::fs::write(
            proj.join(".agent/skills/agent-skill/SKILL.md"),
            "---\nname: agent-skill\ndescription: Agent dir skill\n---\n",
        )
        .unwrap();
        std::fs::write(
            home.join(".gemini/config/skills/cfg-skill/SKILL.md"),
            "---\nname: cfg-skill\ndescription: User config skill\n---\n",
        )
        .unwrap();
        std::fs::write(
            home.join(".gemini/antigravity-cli/builtin/skills/guide/SKILL.md"),
            "---\nname: guide\ndescription: Builtin guide\n---\n",
        )
        .unwrap();

        let skills = discover_skills_with_env(&proj, Some(&home), Some(AgentKind::Agy), None, None);
        assert_eq!(skills.len(), 4);
        assert_eq!(skills[0].name, "agent-skill");
        assert_eq!(skills[0].scope, SkillScope::Project);
        assert_eq!(skills[1].name, "gem-skill");
        assert_eq!(skills[1].scope, SkillScope::Project);
        assert_eq!(skills[2].name, "cfg-skill");
        assert_eq!(skills[2].scope, SkillScope::User);
        assert_eq!(skills[3].name, "guide");
        assert_eq!(skills[3].scope, SkillScope::System);

        let _ = std::fs::remove_dir_all(&base);
    }
}
