//! 运行内 diff 行与回合改动汇总卡的纯展示逻辑。
//!
//! 对照 orca：`NativeChatDiffCard`（单行 diff 行）、`NativeChatTurnDiffRollup`（回合汇总卡）、
//! `NativeChatFileCard`（汇总卡里的文件行：文件名 + 目录 + `+a -r · 类型`）、
//! `DiffLineCounts`（0 的一侧不显示）、`native-chat-edit-file-diff`（编出来的行号不显示）。
//! 这里只放字符串 / 数字层面的规则，GPUI 渲染在 `mt-app::agent_session::diff_view`。

use super::model::DiffChangeKind;
use super::tools::{TurnDiffFileSummary, parse_unified_patch_files};

/// diff 展开体每行高度（px，orca `--text-chat-code * 1.625` ≈ 12 × 1.625）。
pub const DIFF_BODY_ROW_PX: f32 = 20.0;
/// diff 展开体最高高度（px，orca `max-h-72`）。
pub const DIFF_BODY_MAX_PX: f32 = 288.0;
/// diff 展开体上下内边距之和（px，orca `py-1`）。
pub const DIFF_BODY_PAD_Y_PX: f32 = 8.0;

/// diff 行上的动词（orca `nativeChatToolRowVerb` 的 added / deleted / renamed / edited 四档）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffRowVerb {
    Added,
    Deleted,
    Renamed,
    Edited,
}

impl DiffRowVerb {
    pub fn of(kind: DiffChangeKind) -> Self {
        match kind {
            DiffChangeKind::Added => Self::Added,
            DiffChangeKind::Deleted => Self::Deleted,
            DiffChangeKind::Renamed => Self::Renamed,
            DiffChangeKind::Modified => Self::Edited,
        }
    }
}

/// 路径的文件名（`/` 与 `\` 都认），orca `nativeChatEditFileBaseName`。
pub fn diff_file_base_name(path: &str) -> &str {
    let trimmed = path.trim_end_matches(['/', '\\']);
    match trimmed.rfind(['/', '\\']) {
        Some(idx) => &trimmed[idx + 1..],
        None => trimmed,
    }
}

/// 汇总卡文件行在文件名后显示的目录：在 `cwd` 里就相对 `cwd`，去掉文件名、保留末尾 `/`
/// （orca `shownPath.slice(0, -name.length)`）；分隔符统一成 `/`。
pub fn diff_file_dir_label(path: &str, cwd: &str) -> String {
    let p = path.replace('\\', "/");
    let c = cwd.replace('\\', "/");
    let c = c.trim_end_matches('/');
    let rel = match p.get(..c.len()) {
        Some(prefix)
            if !c.is_empty()
                && prefix.eq_ignore_ascii_case(c)
                && p[c.len()..].starts_with('/')
                && p.len() > c.len() + 1 =>
        {
            &p[c.len() + 1..]
        }
        _ => p.as_str(),
    };
    let name = diff_file_base_name(rel);
    rel[..rel.len() - name.len()].to_string()
}

/// 大写扩展名（`MD`、`RS`），没有扩展名时 `FILE`（orca `nativeChatFileType`）。
pub fn diff_file_type_label(path: &str) -> String {
    let name = diff_file_base_name(path);
    match name.rfind('.') {
        Some(dot) if dot > 0 && dot + 1 < name.len() => name[dot + 1..].to_uppercase(),
        _ => "FILE".to_string(),
    }
}

/// orca `DiffLineCounts`：0 的一侧不显示，两侧都是 0 时整个不显示（返回 `None`）。
pub fn diff_line_counts(added: usize, removed: usize) -> Option<(Option<usize>, Option<usize>)> {
    if added == 0 && removed == 0 {
        return None;
    }
    Some((
        (added > 0).then_some(added),
        (removed > 0).then_some(removed),
    ))
}

/// 补丁里的行号是不是真的。编辑工具（`old_string` / `new_string`）合成的补丁只有一个从 1（或 0）
/// 开始、没有上下文行、同时有删有增的 hunk —— 那是编出来的行号，不显示（orca「Render file edits
/// without invented line numbers」）。纯新增 / 纯删除从 1 数起本来就对，照常显示；git / Codex
/// 原生补丁带上下文行或多个 hunk，照常显示。
pub fn patch_has_real_line_numbers(patch: &str) -> bool {
    let mut hunks = 0usize;
    let mut starts_at_top = true;
    let mut has_context = false;
    let mut has_add = false;
    let mut has_del = false;
    let mut in_hunk = false;
    for line in patch.lines() {
        if let Some(rest) = line.strip_prefix("@@ ") {
            hunks += 1;
            in_hunk = true;
            let mut parts = rest.split_whitespace();
            let old = parts.next().unwrap_or("");
            let new = parts.next().unwrap_or("");
            let start = |s: &str| -> u64 {
                s.trim_start_matches(['-', '+'])
                    .split(',')
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0)
            };
            if start(old) > 1 || start(new) > 1 {
                starts_at_top = false;
            }
            continue;
        }
        if !in_hunk {
            continue;
        }
        if line.starts_with(' ') {
            has_context = true;
        } else if line.starts_with('+') {
            has_add = true;
        } else if line.starts_with('-') {
            has_del = true;
        }
    }
    if hunks == 0 {
        return false;
    }
    let invented = hunks == 1 && starts_at_top && !has_context && has_add && has_del;
    !invented
}

/// diff 体渲染行数：hunk 内的增 / 删 / 上下文行，加 hunk 之间的细分隔行（估高用，不算文件头）。
pub fn diff_body_row_count(patch: &str) -> usize {
    let mut rows = 0usize;
    let mut hunks = 0usize;
    let mut in_hunk = false;
    for line in patch.lines() {
        if line.starts_with("@@") {
            hunks += 1;
            in_hunk = true;
            continue;
        }
        if line.starts_with("diff --git ") {
            in_hunk = false;
            continue;
        }
        if in_hunk && (line.starts_with('+') || line.starts_with('-') || line.starts_with(' ')) {
            rows += 1;
        }
    }
    rows + hunks.saturating_sub(1)
}

/// diff 展开体高度（px）：每行 20px + 上下内边距，至少 2 行，最高 288px（orca `max-h-72`）。
pub fn diff_body_height_px(rows: usize) -> f32 {
    (rows.max(2) as f32 * DIFF_BODY_ROW_PX + DIFF_BODY_PAD_Y_PX).min(DIFF_BODY_MAX_PX)
}

/// 汇总卡里一个文件的逐次编辑（orca `TurnDiffFilePatches`：展开文件行后每次编辑一张 diff 卡）。
/// 合并补丁按 `diff --git` 拆开；Codex 原生补丁一个文件就一段。拆不出来就把整份当一次编辑。
pub fn turn_diff_file_edits(file: &TurnDiffFileSummary) -> Vec<TurnDiffFileSummary> {
    if file.patch.trim().is_empty() {
        return Vec::new();
    }
    let mut edits = parse_unified_patch_files(&file.patch);
    if edits.is_empty() {
        return vec![file.clone()];
    }
    for edit in &mut edits {
        // 每段的头里路径可能带 `a/` `b/` 或是绝对路径：显示与打开一律用文件本身的路径
        edit.file_path = file.file_path.clone();
        if edit.change_kind != DiffChangeKind::Renamed {
            edit.old_path = None;
        } else if edit.old_path.is_none() {
            edit.old_path = file.old_path.clone();
        }
        edit.truncated = file.truncated && edits_len_is_one(&file.patch);
    }
    edits
}

fn edits_len_is_one(patch: &str) -> bool {
    patch.matches("diff --git ").count() <= 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(path: &str, patch: &str) -> TurnDiffFileSummary {
        TurnDiffFileSummary {
            file_path: path.into(),
            old_path: None,
            change_kind: DiffChangeKind::Modified,
            added_lines: 0,
            removed_lines: 0,
            patch: patch.into(),
            truncated: false,
        }
    }

    #[test]
    fn 文件名与目录_认两种分隔符且相对cwd() {
        assert_eq!(diff_file_base_name("src/a/b.rs"), "b.rs");
        assert_eq!(diff_file_base_name(r"D:\repo\src\b.rs"), "b.rs");
        assert_eq!(diff_file_base_name("b.rs"), "b.rs");
        assert_eq!(
            diff_file_dir_label(r"D:\repo\src\ui\b.rs", r"D:\repo"),
            "src/ui/"
        );
        assert_eq!(diff_file_dir_label("d:/Repo/src/b.rs", r"D:\repo\"), "src/");
        assert_eq!(diff_file_dir_label("README.md", "/home/x"), "");
        // 不在 cwd 里：整条路径去掉文件名
        assert_eq!(diff_file_dir_label("/etc/hosts", "/home/x"), "/etc/");
        // 前缀相同但不是目录边界，不能当成在 cwd 里
        assert_eq!(diff_file_dir_label("/home/xy/a.rs", "/home/x"), "/home/xy/");
    }

    #[test]
    fn 文件类型_大写扩展名_无扩展名为file() {
        assert_eq!(diff_file_type_label("src/main.rs"), "RS");
        assert_eq!(diff_file_type_label("docs/README.md"), "MD");
        assert_eq!(diff_file_type_label("Makefile"), "FILE");
        assert_eq!(diff_file_type_label(".gitignore"), "FILE");
        assert_eq!(diff_file_type_label("a."), "FILE");
    }

    #[test]
    fn 行数统计_零侧不显示_全零不显示() {
        assert_eq!(diff_line_counts(0, 0), None);
        assert_eq!(diff_line_counts(3, 0), Some((Some(3), None)));
        assert_eq!(diff_line_counts(0, 2), Some((None, Some(2))));
        assert_eq!(diff_line_counts(1, 4), Some((Some(1), Some(4))));
    }

    #[test]
    fn 编出来的行号不显示_真补丁照常显示() {
        // Claude Edit 合成：单 hunk、从 1 开始、无上下文、有删有增
        let invented = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1,2 +1,1 @@\n-old\n-old2\n+new\n";
        assert!(!patch_has_real_line_numbers(invented));
        // 纯新增从 1 数起本来就对
        let added = "--- /dev/null\n+++ b/x\n@@ -0,0 +1,2 @@\n+a\n+b\n";
        assert!(patch_has_real_line_numbers(added));
        // git 补丁：带上下文、起始行号不在顶部
        let real = "--- a/x\n+++ b/x\n@@ -10,3 +10,3 @@\n ctx\n-old\n+new\n ctx\n";
        assert!(patch_has_real_line_numbers(real));
        // 从第 1 行改起但带上下文行：真行号
        let top = "--- a/x\n+++ b/x\n@@ -1,3 +1,3 @@\n-old\n+new\n ctx\n";
        assert!(patch_has_real_line_numbers(top));
        assert!(!patch_has_real_line_numbers("no hunk here"));
    }

    #[test]
    fn 展开体估高_不算文件头_加hunk分隔_封顶288() {
        let patch = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1,1 +1,1 @@\n-a\n+b\n@@ -9,1 +9,2 @@\n c\n+d\n";
        assert_eq!(diff_body_row_count(patch), 5);
        assert_eq!(diff_body_height_px(0), 2.0 * 20.0 + 8.0);
        assert_eq!(diff_body_height_px(5), 5.0 * 20.0 + 8.0);
        assert_eq!(diff_body_height_px(400), 288.0);
    }

    #[test]
    fn 汇总卡文件的逐次编辑_按diff_git拆开() {
        let merged = "diff --git a/src/a.rs b/src/a.rs\nnew file mode 100644\n--- /dev/null\n+++ b/src/a.rs\n@@ -0,0 +1,1 @@\n+one\n\
diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,1 +1,1 @@\n-one\n+two\n";
        let edits = turn_diff_file_edits(&summary(r"D:\r\src\a.rs", merged));
        assert_eq!(edits.len(), 2);
        assert_eq!(edits[0].change_kind, DiffChangeKind::Added);
        assert_eq!((edits[0].added_lines, edits[0].removed_lines), (1, 0));
        assert_eq!(edits[1].change_kind, DiffChangeKind::Modified);
        assert_eq!((edits[1].added_lines, edits[1].removed_lines), (1, 1));
        assert!(edits.iter().all(|e| e.file_path == r"D:\r\src\a.rs"));
        assert!(turn_diff_file_edits(&summary("x", "  ")).is_empty());
    }

    #[test]
    fn diff行动词_四档() {
        assert_eq!(DiffRowVerb::of(DiffChangeKind::Added), DiffRowVerb::Added);
        assert_eq!(
            DiffRowVerb::of(DiffChangeKind::Deleted),
            DiffRowVerb::Deleted
        );
        assert_eq!(
            DiffRowVerb::of(DiffChangeKind::Renamed),
            DiffRowVerb::Renamed
        );
        assert_eq!(
            DiffRowVerb::of(DiffChangeKind::Modified),
            DiffRowVerb::Edited
        );
    }
}
