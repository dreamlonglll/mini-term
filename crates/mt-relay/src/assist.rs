//! 移动端输入辅助（`@` 文件引用补全、`/` 技能补全）与终端应急按键编码。
//!
//! # 安全边界
//!
//! - **只读且有界**：`@` 文件扫描不跟随符号链接、绝不读取文件内容、遍历上限 [`MAX_WALK_ENTRIES`]、
//!   返回相对项目根的 POSIX 路径至多 [`MAX_FILE_RESULTS`] 条；
//! - **只摘名称与简述**：`/` 技能扫描复用 [`mt_ai::skills`]，只读每个 `SKILL.md` / 命令 `.md`
//!   头部解析 `name`、`description` 与可见性标记（过滤 `user-invocable: false` 与被禁用的技能），
//!   绝不下发技能正文；
//! - **按键白名单**：移动端无法发任意未审控制序列，所有应急按键收敛在 [`TerminalKey`] 闭集内。

use std::path::Path;

use ignore::WalkBuilder;
use mt_ai::AgentKind;
use mt_ai::skills::{
    DiscoveredSkill, discover_skills_with_home, skill_prefix_for_agent,
};
use mt_relay_protocol::{AssistFailReason, MobileProjectFile, MobileSkillItem, TerminalKey};

/// 单次 `@` 扫描最多检查的文件数（防巨型仓库或未忽略的构建产物目录拖慢响应）。
const MAX_WALK_ENTRIES: usize = 4000;

/// 单次 `@` 补全最多返回的候选条数。
const MAX_FILE_RESULTS: usize = 30;

/// 移动端应急特殊按键 → 写入 PTY 的精确字节串。
///
/// 方向键与 Home/End 跟随目标终端当前的 `DECCKM`（[`app_cursor`]）模式，
/// 确保全屏 TUI（Claude Code / Codex / Vim 等）里光标移动始终生效。
pub fn encode_terminal_key(key: TerminalKey, app_cursor: bool) -> &'static str {
    match key {
        TerminalKey::Escape => "\x1b",
        TerminalKey::CtrlC => "\x03",
        TerminalKey::CtrlD => "\x04",
        TerminalKey::CtrlU => "\x15",
        TerminalKey::Tab => "\t",
        TerminalKey::ShiftTab => "\x1b[Z",
        TerminalKey::Enter => "\r",
        TerminalKey::Backspace => "\x7f",
        TerminalKey::Space => " ",
        TerminalKey::Up => {
            if app_cursor {
                "\x1bOA"
            } else {
                "\x1b[A"
            }
        }
        TerminalKey::Down => {
            if app_cursor {
                "\x1bOB"
            } else {
                "\x1b[B"
            }
        }
        TerminalKey::Right => {
            if app_cursor {
                "\x1bOC"
            } else {
                "\x1b[C"
            }
        }
        TerminalKey::Left => {
            if app_cursor {
                "\x1bOD"
            } else {
                "\x1b[D"
            }
        }
        TerminalKey::Home => {
            if app_cursor {
                "\x1bOH"
            } else {
                "\x1b[H"
            }
        }
        TerminalKey::End => {
            if app_cursor {
                "\x1bOF"
            } else {
                "\x1b[F"
            }
        }
        TerminalKey::PageUp => "\x1b[5~",
        TerminalKey::PageDown => "\x1b[6~",
        TerminalKey::KeyY => "y",
        TerminalKey::KeyN => "n",
        TerminalKey::KeyA => "a",
        TerminalKey::Digit1 => "1",
        TerminalKey::Digit2 => "2",
        TerminalKey::Digit3 => "3",
        TerminalKey::Digit4 => "4",
    }
}

/// 在本地项目根内按 `query` 检索相对文件路径（供 `@` 文件引用补全）。
///
/// 返回 `(匹配文件列表, 是否触发遍历上限截断)`。
pub fn search_project_files(
    project_root: &Path,
    query: &str,
) -> Result<(Vec<MobileProjectFile>, bool), AssistFailReason> {
    if !project_root.is_dir() {
        return Err(AssistFailReason::ReadFailed);
    }
    let query_norm = query.trim().replace('\\', "/").to_ascii_lowercase();
    let mut visited = 0usize;
    let mut truncated = false;
    let mut scored: Vec<(i32, String)> = Vec::new();

    let mut builder = WalkBuilder::new(project_root);
    builder
        .hidden(false)
        .follow_links(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .filter_entry(|entry| {
            let Some(name) = entry.file_name().to_str() else {
                return true;
            };
            if entry.depth() == 0 {
                return true;
            }
            if entry.file_type().is_some_and(|ft| ft.is_dir()) {
                return !matches!(
                    name,
                    ".git" | ".hg" | ".svn" | "node_modules" | "target" | ".next" | "dist"
                );
            }
            true
        });

    for entry in builder.build().flatten() {
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        visited += 1;
        if visited > MAX_WALK_ENTRIES {
            truncated = true;
            break;
        }
        let Ok(rel) = entry.path().strip_prefix(project_root) else {
            continue;
        };
        let rel_posix = to_posix_relative(rel);
        if rel_posix.is_empty() {
            continue;
        }
        if query_norm.is_empty() {
            scored.push((0, rel_posix));
        } else if let Some(score) = score_file_match(&rel_posix, &query_norm) {
            scored.push((score, rel_posix));
        }
    }

    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.truncate(MAX_FILE_RESULTS);
    let files = scored
        .into_iter()
        .map(|(_, path)| MobileProjectFile { path })
        .collect();
    Ok((files, truncated))
}

fn to_posix_relative(rel: &Path) -> String {
    rel.components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// 文件路径模糊打分（分值越高越靠前）：文件名精确前缀 > 文件名包含 > 路径前缀 > 路径包含 > 子序列。
fn score_file_match(path: &str, query_lower: &str) -> Option<i32> {
    let path_lower = path.to_ascii_lowercase();
    let file_name = path_lower.rsplit('/').next().unwrap_or(&path_lower);

    if !query_lower.contains('/') {
        if file_name == query_lower {
            return Some(1000);
        }
        if file_name.starts_with(query_lower) {
            return Some(850 - file_name.len().min(200) as i32);
        }
        if let Some(pos) = file_name.find(query_lower) {
            return Some(700 - pos.min(200) as i32);
        }
    }
    if path_lower.starts_with(query_lower) {
        return Some(600 - path_lower.len().min(200) as i32);
    }
    if let Some(pos) = path_lower.find(query_lower) {
        return Some(450 - pos.min(200) as i32);
    }
    // 顺序子序列兜底（如 `mv` 命中 `MirrorView.tsx`）
    let mut q_chars = query_lower.chars();
    let mut target = q_chars.next()?;
    let mut first_idx = None;
    for (idx, ch) in path_lower.chars().enumerate() {
        if ch == target {
            if first_idx.is_none() {
                first_idx = Some(idx as i32);
            }
            let matched_span = idx as i32 - first_idx.unwrap_or(0);
            match q_chars.next() {
                Some(next) => target = next,
                None => return Some(250 - matched_span.min(200)),
            }
        }
    }
    None
}

/// 扫描目标项目与当前 AI agent 可用的本地 Skills / Commands（复用 [`mt_ai::skills`]）。
///
/// 返回 `(草稿插入前缀, 去重排序后的技能列表)`；Codex 返回 `"$"`，其余返回 `"/"`。
/// 自动过滤 `user-invocable: false` 与被禁用的技能，与 PC 端保持完全一致。
pub fn scan_project_skills(
    project_root: &Path,
    agent: Option<&str>,
) -> (String, Vec<MobileSkillItem>) {
    let kind = agent.and_then(AgentKind::parse);
    let prefix = skill_prefix_for_agent(kind);
    let home = dirs::home_dir();
    let skills = scan_skills_with_home(project_root, home.as_deref(), kind);
    (prefix.to_string(), skills)
}

fn scan_skills_with_home(
    project_root: &Path,
    home: Option<&Path>,
    kind: Option<AgentKind>,
) -> Vec<MobileSkillItem> {
    discover_skills_with_home(project_root, home, kind)
        .into_iter()
        .filter(DiscoveredSkill::is_menu_visible)
        .map(|s| MobileSkillItem {
            name: s.name,
            description: s.description,
            source: s.scope.as_str().to_string(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_key_encoding_respects_app_cursor_mode() {
        assert_eq!(encode_terminal_key(TerminalKey::Escape, false), "\x1b");
        assert_eq!(encode_terminal_key(TerminalKey::CtrlC, false), "\x03");
        assert_eq!(encode_terminal_key(TerminalKey::ShiftTab, false), "\x1b[Z");
        assert_eq!(encode_terminal_key(TerminalKey::Up, false), "\x1b[A");
        assert_eq!(encode_terminal_key(TerminalKey::Up, true), "\x1bOA");
        assert_eq!(encode_terminal_key(TerminalKey::Down, true), "\x1bOB");
        assert_eq!(encode_terminal_key(TerminalKey::Home, false), "\x1b[H");
        assert_eq!(encode_terminal_key(TerminalKey::Home, true), "\x1bOH");
        assert_eq!(encode_terminal_key(TerminalKey::KeyY, false), "y");
        assert_eq!(encode_terminal_key(TerminalKey::KeyN, true), "n");
        assert_eq!(encode_terminal_key(TerminalKey::KeyA, false), "a");
        assert_eq!(encode_terminal_key(TerminalKey::Digit1, false), "1");
        assert_eq!(encode_terminal_key(TerminalKey::Digit2, false), "2");
        assert_eq!(encode_terminal_key(TerminalKey::Digit3, false), "3");
        assert_eq!(encode_terminal_key(TerminalKey::Digit4, true), "4");
    }

    #[test]
    fn search_project_files_filters_ignores_and_ranks_matches() {
        let dir = std::env::temp_dir().join(format!(
            "mt-relay-assist-files-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("node_modules/pkg")).unwrap();
        std::fs::write(dir.join("src/App.tsx"), "export {}").unwrap();
        std::fs::write(dir.join("src/MirrorView.tsx"), "export {}").unwrap();
        std::fs::write(dir.join("README.md"), "# hi").unwrap();
        std::fs::write(dir.join("node_modules/pkg/App.tsx"), "ignored").unwrap();

        let (files, truncated) = search_project_files(&dir, "app").unwrap();
        assert!(!truncated);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "src/App.tsx");

        let (all, _) = search_project_files(&dir, "").unwrap();
        let paths: Vec<&str> = all.iter().map(|f| f.path.as_str()).collect();
        assert!(paths.contains(&"README.md"));
        assert!(paths.contains(&"src/MirrorView.tsx"));
        assert!(!paths.iter().any(|p| p.contains("node_modules")));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_skills_extracts_frontmatter_and_prefers_project_over_user() {
        let base = std::env::temp_dir().join(format!(
            "mt-relay-assist-skills-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let proj = base.join("proj");
        let home = base.join("home");
        std::fs::create_dir_all(proj.join(".claude/skills/deploy")).unwrap();
        std::fs::create_dir_all(proj.join(".claude/skills/hidden")).unwrap();
        std::fs::create_dir_all(home.join(".claude/skills/deploy")).unwrap();
        std::fs::create_dir_all(home.join(".claude/commands")).unwrap();

        std::fs::write(
            proj.join(".claude/skills/deploy/SKILL.md"),
            "---\nname: deploy\ndescription: \"Project deploy flow\"\n---\nbody\n",
        )
        .unwrap();
        std::fs::write(
            proj.join(".claude/skills/hidden/SKILL.md"),
            "---\nname: hidden\ndescription: Agent only\nuser-invocable: false\n---\n",
        )
        .unwrap();
        std::fs::write(
            home.join(".claude/skills/deploy/SKILL.md"),
            "---\nname: deploy\ndescription: User deploy flow\n---\n",
        )
        .unwrap();
        std::fs::write(
            home.join(".claude/commands/review.md"),
            "# Quick PR review\nDetails...",
        )
        .unwrap();

        let list = scan_skills_with_home(&proj, Some(&home), Some(AgentKind::Claude));
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].name, "deploy");
        assert_eq!(list[0].source, "project");
        assert_eq!(list[0].description, "Project deploy flow");
        assert_eq!(list[1].name, "review");
        assert_eq!(list[1].source, "user");
        assert_eq!(list[1].description, "Quick PR review");

        let (prefix_codex, _) = scan_project_skills(&proj, Some("codex"));
        assert_eq!(prefix_codex, "$");
        let (prefix_claude, _) = scan_project_skills(&proj, Some("claude"));
        assert_eq!(prefix_claude, "/");

        let _ = std::fs::remove_dir_all(&base);
    }
}
