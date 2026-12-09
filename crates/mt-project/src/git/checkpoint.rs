//! 非侵入式回合 Git Checkpoint（纯内存 `git2::Index` + 指向 commit 的隐式 `refs/miniterm/checkpoints/...`）。
//!
//! # P0-6 安全不变量
//! 1. **永不改写用户暂存区**：拍快照走纯内存 `git2::Index::new()`，回滚强制 `CheckoutBuilder::update_index(false)`；
//! 2. **保护大文件（>16 MiB）**：拍照时记录跳过的大文件列表且不把旧版大文件留在快照树中，回滚时显式排除，避免把工作区大文件覆盖回 HEAD；
//! 3. **删除范围收窄**：回滚仅删除既在 `before_tree` 中不存在、又命中本回合（及之后被回滚回合）编辑类工具触及路径列表的文件，绝不误删用户同期新建的无关文件；
//! 4. **Ref 指向 commit 并治理生命周期**：引用指向孤立 commit（满足 Git GC 可达性），每会话上限 30 回合，关闭/删除会话时清理，启动时清理孤儿引用。

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use git2::{
    DiffFormat, DiffOptions, FileMode, Index, IndexEntry, IndexTime, Oid, Repository, Signature,
    Status, StatusOptions, Tree, build::CheckoutBuilder,
};

/// 单个文件跳过快照的体积上限（16 MiB），避免误把超大二进制构建产物塞进对象库。
pub const MAX_CHECKPOINT_BLOB_BYTES: u64 = 16 * 1024 * 1024;
/// 单次 dirty 条目数上限，超出自动放弃快照以保护响应速度。
const MAX_CHECKPOINT_DIRTY_FILES: usize = 2000;
/// 单个会话最多保留的 checkpoint 回合数（超出后按 seq 裁剪最旧引用）。
pub const MAX_CHECKPOINTS_PER_SESSION: usize = 30;

const CHECKPOINT_REF_PREFIX: &str = "refs/miniterm/checkpoints/";

/// 一次非侵入式快照的完整元数据。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointSnapshot {
    /// 快照树 OID（hex）。
    pub tree_oid: String,
    /// 指向该树的孤立 commit OID（hex），用于隐式 ref 挂载。
    pub commit_oid: String,
    /// 因体积超出阈值而跳过的相对路径列表（正斜杠规范化），回滚时须排除保护。
    pub skipped_large_files: Vec<String>,
}

/// 返回 `cwd` 所在 Git 仓库的规范化工作区根目录（用于并发会话同仓库冲突检测）。
pub fn git_workdir_root(cwd: &Path) -> Option<PathBuf> {
    let repo = Repository::discover(cwd).ok()?;
    let wd = repo.workdir()?;
    Some(std::fs::canonicalize(wd).unwrap_or_else(|_| wd.to_path_buf()))
}

/// 兼容薄包装：拍快照并返回 tree OID hex。
pub fn create_checkpoint_snapshot(cwd: &Path, ref_name: &str) -> Result<String> {
    Ok(create_checkpoint_snapshot_detailed(cwd, ref_name)?.tree_oid)
}

/// 为当前工作区拍一份非侵入式快照（ref 指向 commit），并返回跳过的大文件列表。
pub fn create_checkpoint_snapshot_detailed(
    cwd: &Path,
    ref_name: &str,
) -> Result<CheckpointSnapshot> {
    create_checkpoint_snapshot_with_limit(cwd, ref_name, MAX_CHECKPOINT_BLOB_BYTES)
}

fn create_checkpoint_snapshot_with_limit(
    cwd: &Path,
    ref_name: &str,
    max_blob_bytes: u64,
) -> Result<CheckpointSnapshot> {
    let repo = Repository::discover(cwd).context("当前目录不在 Git 仓库中")?;
    let workdir = repo
        .workdir()
        .ok_or_else(|| anyhow!("裸仓库不支持工作区 checkpoint"))?;

    let mut index = Index::new()?;
    if let Ok(head) = repo.head()
        && let Ok(tree) = head.peel_to_tree()
    {
        index.read_tree(&tree)?;
    }

    let mut status_opts = StatusOptions::new();
    status_opts
        .include_untracked(true)
        .recurse_untracked_dirs(true)
        .include_ignored(false);

    let statuses = repo.statuses(Some(&mut status_opts))?;
    if statuses.len() > MAX_CHECKPOINT_DIRTY_FILES {
        anyhow::bail!(
            "工作区变更文件数 ({}) 超出 checkpoint 阈值 ({MAX_CHECKPOINT_DIRTY_FILES})",
            statuses.len()
        );
    }

    let mut skipped_large_files: Vec<String> = Vec::new();

    for entry in statuses.iter() {
        let Some(rel_path) = entry.path() else {
            continue;
        };
        let norm_rel = normalize_rel_path(rel_path);
        let st = entry.status();
        let full_path = workdir.join(rel_path);

        if st.contains(Status::WT_DELETED)
            || (!full_path.exists() && st.contains(Status::INDEX_DELETED))
        {
            let _ = index.remove_path(Path::new(rel_path));
            continue;
        }

        if !full_path.is_file() {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&full_path) else {
            continue;
        };
        if meta.len() > max_blob_bytes {
            // 显式记录跳过的大文件并从快照索引中剔除旧版，避免回滚时用 HEAD 覆盖工作区大文件
            skipped_large_files.push(norm_rel);
            let _ = index.remove_path(Path::new(rel_path));
            continue;
        }
        let Ok(bytes) = std::fs::read(&full_path) else {
            continue;
        };
        let blob_oid = repo.blob(&bytes)?;

        let mode = {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if meta.permissions().mode() & 0o111 != 0 {
                    u32::from(FileMode::BlobExecutable)
                } else {
                    u32::from(FileMode::Blob)
                }
            }
            #[cfg(not(unix))]
            {
                u32::from(FileMode::Blob)
            }
        };

        let idx_entry = IndexEntry {
            ctime: IndexTime::new(0, 0),
            mtime: IndexTime::new(0, 0),
            dev: 0,
            ino: 0,
            mode,
            uid: 0,
            gid: 0,
            file_size: bytes.len() as u32,
            id: blob_oid,
            flags: 0,
            flags_extended: 0,
            path: rel_path.as_bytes().to_vec(),
        };
        index.add(&idx_entry)?;
    }

    let tree_oid = index.write_tree_to(&repo)?;
    let tree = repo.find_tree(tree_oid)?;
    let sig = Signature::now("mini-term", "checkpoint@mini-term.local")?;
    // 使用 update_ref = None 写入孤立 commit 对象，再把隐式 ref 指到该 commit（满足 Git GC）
    let commit_oid = repo.commit(None, &sig, &sig, "mini-term turn checkpoint", &tree, &[])?;

    if let Some(rest) = ref_name.strip_prefix(CHECKPOINT_REF_PREFIX) {
        let _ = repo.reference(ref_name, commit_oid, true, "mini-term turn checkpoint");
        if let Some((session_id, _)) = rest.split_once('/')
            && !session_id.is_empty()
        {
            let _ = prune_session_checkpoints_in_repo(&repo, session_id, MAX_CHECKPOINTS_PER_SESSION);
        }
    }

    skipped_large_files.sort();
    skipped_large_files.dedup();

    Ok(CheckpointSnapshot {
        tree_oid: tree_oid.to_string(),
        commit_oid: commit_oid.to_string(),
        skipped_large_files,
    })
}

/// 比较两棵 checkpoint 树（兼容传入 tree OID 或 commit OID）并输出标准 unified diff 字符串。
pub fn diff_checkpoint_trees(cwd: &Path, before_hex: &str, after_hex: &str) -> Result<String> {
    let repo = Repository::discover(cwd)?;
    let before = resolve_oid_to_tree(&repo, before_hex)?;
    let after = resolve_oid_to_tree(&repo, after_hex)?;
    let mut opts = DiffOptions::new();
    opts.context_lines(3);
    let diff = repo.diff_tree_to_tree(Some(&before), Some(&after), Some(&mut opts))?;

    let mut out = String::new();
    diff.print(DiffFormat::Patch, |_delta, _hunk, line| {
        if matches!(line.origin(), '+' | '-' | ' ') {
            out.push(line.origin());
        }
        if let Ok(s) = std::str::from_utf8(line.content()) {
            out.push_str(s);
        }
        true
    })?;
    Ok(out)
}

/// P0-6 安全回滚：
/// - `update_index(false)`：绝不改写用户 `.git/index` 暂存区；
/// - `skipped_large_files`：跳过的大文件绝不被覆盖或删除；
/// - `touched_paths`：新增文件的删除范围严格限制在编辑类工具实际触及的路径集合内（当 `touched_paths` 非空时）；
///   仅当传 `None`（旧兼容调用）时才退回按 `before..after` diff 删除新增文件。
pub fn restore_checkpoint_safe(
    cwd: &Path,
    before_tree_hex: &str,
    after_tree_hex: Option<&str>,
    touched_paths: Option<&[String]>,
    skipped_large_files: &[String],
) -> Result<usize> {
    let repo = Repository::discover(cwd)?;
    let workdir = repo
        .workdir()
        .ok_or_else(|| anyhow!("裸仓库不支持恢复工作区"))?
        .to_path_buf();
    let before_tree = resolve_oid_to_tree(&repo, before_tree_hex)?;

    let skip_set: HashSet<String> = skipped_large_files
        .iter()
        .map(|p| normalize_path_against_workdir(p, &workdir))
        .collect();

    let mut restored = 0usize;

    // 1. 删除本回合编辑类工具新建的文件（严格限定在 touched_paths ∩ !in_before_tree ∩ !skip_set）
    match touched_paths {
        Some(paths) => {
            let mut seen = HashSet::new();
            for raw in paths {
                let rel = normalize_path_against_workdir(raw, &workdir);
                if rel.is_empty() || !seen.insert(rel.clone()) || skip_set.contains(&rel) {
                    continue;
                }
                // 仅当 before_tree 中不存在该路径时，它才是本回合新建文件，需要删除
                if before_tree.get_path(Path::new(&rel)).is_err() {
                    let target = workdir.join(&rel);
                    if target.is_file() && std::fs::remove_file(&target).is_ok() {
                        restored += 1;
                    }
                }
            }
        }
        None => {
            if let Some(after_hex) = after_tree_hex
                && let Ok(after_tree) = resolve_oid_to_tree(&repo, after_hex)
                && let Ok(diff) = repo.diff_tree_to_tree(Some(&before_tree), Some(&after_tree), None)
            {
                for delta in diff.deltas() {
                    if delta.status() == git2::Delta::Added
                        && let Some(rel_p) = delta.new_file().path()
                    {
                        let rel = normalize_rel_path(&rel_p.to_string_lossy());
                        if skip_set.contains(&rel) {
                            continue;
                        }
                        let target = workdir.join(rel_p);
                        if target.is_file() && std::fs::remove_file(&target).is_ok() {
                            restored += 1;
                        }
                    }
                }
            }
        }
    }

    // 2. 找出工作区相对 before_tree 存在差异（修改/删除）且不在 skip_set 中的路径
    //    若传入 touched_paths，也仅恢复 touched_paths 中在 before_tree 存在的文件，
    //    避免把用户并行手改的无关文件一起覆盖掉！
    let mut paths_to_checkout: Vec<String> = Vec::new();
    match touched_paths {
        Some(paths) => {
            let mut seen = HashSet::new();
            for raw in paths {
                let rel = normalize_path_against_workdir(raw, &workdir);
                if rel.is_empty() || !seen.insert(rel.clone()) || skip_set.contains(&rel) {
                    continue;
                }
                if before_tree.get_path(Path::new(&rel)).is_ok() {
                    paths_to_checkout.push(rel);
                }
            }
        }
        None => {
            let mut diff_opts = DiffOptions::new();
            diff_opts.include_untracked(false);
            let diff = repo.diff_tree_to_workdir(Some(&before_tree), Some(&mut diff_opts))?;
            for delta in diff.deltas() {
                if let Some(rel_p) = delta.old_file().path() {
                    let rel = normalize_rel_path(&rel_p.to_string_lossy());
                    if !rel.is_empty() && !skip_set.contains(&rel) {
                        paths_to_checkout.push(rel);
                    }
                }
            }
        }
    }

    if !paths_to_checkout.is_empty() {
        let mut cb = CheckoutBuilder::new();
        cb.force().allow_conflicts(false).update_index(false);
        for rel in &paths_to_checkout {
            cb.path(rel);
        }
        repo.checkout_tree(before_tree.as_object(), Some(&mut cb))?;
        restored += paths_to_checkout.len();
    }

    Ok(restored)
}

/// 兼容旧入口：内部走 `restore_checkpoint_safe`（已启用 `update_index(false)`）。
pub fn restore_checkpoint_tree(
    cwd: &Path,
    before_tree_hex: &str,
    after_tree_hex: Option<&str>,
) -> Result<usize> {
    restore_checkpoint_safe(cwd, before_tree_hex, after_tree_hex, None, &[])
}

/// 裁剪单会话超额的 checkpoint 引用，仅保留最新 `max_turns` 个回合。
pub fn prune_session_checkpoints(cwd: &Path, session_id: &str, max_turns: usize) -> Result<usize> {
    let repo = Repository::discover(cwd)?;
    prune_session_checkpoints_in_repo(&repo, session_id, max_turns)
}

fn prune_session_checkpoints_in_repo(
    repo: &Repository,
    session_id: &str,
    max_turns: usize,
) -> Result<usize> {
    let prefix = format!("{CHECKPOINT_REF_PREFIX}{session_id}/");
    let mut by_turn: BTreeMap<u64, Vec<String>> = BTreeMap::new();
    for r in repo.references_glob(&format!("{prefix}*"))?.flatten() {
        let Some(name) = r.name().map(String::from) else {
            continue;
        };
        let seq = parse_turn_seq_from_ref(&name, &prefix).unwrap_or(0);
        by_turn.entry(seq).or_default().push(name);
    }
    if by_turn.len() <= max_turns {
        return Ok(0);
    }
    let excess = by_turn.len() - max_turns;
    let mut removed = 0usize;
    for (_, refs) in by_turn.into_iter().take(excess) {
        for name in refs {
            if let Ok(mut reference) = repo.find_reference(&name)
                && reference.delete().is_ok()
            {
                removed += 1;
            }
        }
    }
    Ok(removed)
}

/// 删除单个会话的全部 `refs/miniterm/checkpoints/{session_id}/*` 引用（关闭/删除会话时调用）。
pub fn cleanup_session_checkpoints(cwd: &Path, session_id: &str) -> Result<usize> {
    let repo = Repository::discover(cwd)?;
    let pattern = format!("{CHECKPOINT_REF_PREFIX}{session_id}/*");
    let mut names = Vec::new();
    for r in repo.references_glob(&pattern)?.flatten() {
        if let Some(n) = r.name() {
            names.push(n.to_string());
        }
    }
    let mut removed = 0usize;
    for name in names {
        if let Ok(mut reference) = repo.find_reference(&name)
            && reference.delete().is_ok()
        {
            removed += 1;
        }
    }
    Ok(removed)
}

/// 扫描并清理仓库中所有不属于 `live_session_ids` 的孤儿 checkpoint 引用（启动恢复后调用）。
pub fn cleanup_orphan_checkpoints(
    cwd: &Path,
    live_session_ids: &HashSet<String>,
) -> Result<usize> {
    let repo = Repository::discover(cwd)?;
    let pattern = format!("{CHECKPOINT_REF_PREFIX}*");
    let mut orphans = Vec::new();
    for r in repo.references_glob(&pattern)?.flatten() {
        let Some(name) = r.name() else {
            continue;
        };
        let Some(rest) = name.strip_prefix(CHECKPOINT_REF_PREFIX) else {
            continue;
        };
        let sid = rest.split('/').next().unwrap_or("");
        if !sid.is_empty() && !live_session_ids.contains(sid) {
            orphans.push(name.to_string());
        }
    }
    let mut removed = 0usize;
    for name in orphans {
        if let Ok(mut reference) = repo.find_reference(&name)
            && reference.delete().is_ok()
        {
            removed += 1;
        }
    }
    Ok(removed)
}

fn resolve_oid_to_tree<'r>(repo: &'r Repository, hex: &str) -> Result<Tree<'r>> {
    let oid = Oid::from_str(hex)?;
    let obj = repo.find_object(oid, None)?;
    obj.peel_to_tree().context("无法解析 checkpoint 树对象")
}

fn parse_turn_seq_from_ref(ref_name: &str, prefix: &str) -> Option<u64> {
    let tail = ref_name.strip_prefix(prefix)?;
    let rest = tail.strip_prefix("turn-")?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

fn normalize_rel_path(raw: &str) -> String {
    raw.trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_string()
}

fn normalize_path_against_workdir(raw: &str, workdir: &Path) -> String {
    let p = Path::new(raw.trim());
    if p.is_absolute() {
        if let Ok(rel) = p.strip_prefix(workdir) {
            return normalize_rel_path(&rel.to_string_lossy());
        }
        if let (Ok(cp), Ok(cw)) = (std::fs::canonicalize(p), std::fs::canonicalize(workdir))
            && let Ok(rel) = cp.strip_prefix(&cw)
        {
            return normalize_rel_path(&rel.to_string_lossy());
        }
        // Windows 大小写不敏感前缀剥离兜底
        let raw_norm = raw.replace('\\', "/");
        let wd_norm = workdir.to_string_lossy().replace('\\', "/");
        let wd_prefix = if wd_norm.ends_with('/') {
            wd_norm
        } else {
            format!("{wd_norm}/")
        };
        if cfg!(windows)
            && raw_norm
                .to_ascii_lowercase()
                .starts_with(&wd_prefix.to_ascii_lowercase())
        {
            return normalize_rel_path(&raw_norm[wd_prefix.len()..]);
        }
        return String::new();
    }
    normalize_rel_path(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init_test_repo(tag: &str) -> (PathBuf, Repository) {
        let dir = std::env::temp_dir().join(format!(
            "mt-checkpoint-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let repo = Repository::init(&dir).unwrap();
        let f1 = dir.join("hello.txt");
        std::fs::write(&f1, "v1\n").unwrap();
        {
            let mut idx = repo.index().unwrap();
            idx.add_path(Path::new("hello.txt")).unwrap();
            idx.write().unwrap();
            let tree_id = idx.write_tree().unwrap();
            let tree = repo.find_tree(tree_id).unwrap();
            let sig = Signature::now("test", "test@example.com").unwrap();
            repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
                .unwrap();
        }
        (dir, repo)
    }

    #[test]
    fn snapshot_diff_and_restore_without_touching_main_index() {
        let (dir, repo) = init_test_repo("basic");
        let f1 = dir.join("hello.txt");

        let before = create_checkpoint_snapshot_detailed(
            &dir,
            "refs/miniterm/checkpoints/s1/turn-1-before",
        )
        .unwrap();
        // P0-6：ref 指向 commit 对象，而非裸 tree
        let r = repo
            .find_reference("refs/miniterm/checkpoints/s1/turn-1-before")
            .unwrap();
        assert_eq!(r.target(), Some(Oid::from_str(&before.commit_oid).unwrap()));
        assert!(repo.find_commit(r.target().unwrap()).is_ok());

        std::fs::write(&f1, "v2\n").unwrap();
        std::fs::write(dir.join("added.txt"), "new file\n").unwrap();

        let after = create_checkpoint_snapshot_detailed(
            &dir,
            "refs/miniterm/checkpoints/s1/turn-1-after",
        )
        .unwrap();
        let patch = diff_checkpoint_trees(&dir, &before.tree_oid, &after.tree_oid).unwrap();
        assert!(patch.contains("-v1"));
        assert!(patch.contains("+v2"));
        assert!(patch.contains("added.txt"));

        // 主 index 未被污染（added.txt 仍是未跟踪状态）
        let statuses = repo.statuses(None).unwrap();
        assert!(
            statuses
                .iter()
                .any(|s| s.path() == Some("added.txt") && s.status().contains(Status::WT_NEW))
        );

        restore_checkpoint_tree(&dir, &before.tree_oid, Some(&after.tree_oid)).unwrap();
        assert_eq!(std::fs::read_to_string(&f1).unwrap().trim(), "v1");
        assert!(!dir.join("added.txt").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn p0_6_safe_restore_preserves_staged_index_large_files_and_untracked_user_files() {
        let (dir, repo) = init_test_repo("p0-6-safety");

        // 预置一个被跟踪的大文件（本测使用 1 KiB 作为小阈值），用户先修改它但未提交
        let big = dir.join("big.bin");
        std::fs::write(&big, vec![b'A'; 128]).unwrap();
        let staged_file = dir.join("staged.txt");
        std::fs::write(&staged_file, "base\n").unwrap();
        {
            let mut idx = repo.index().unwrap();
            idx.add_path(Path::new("big.bin")).unwrap();
            idx.add_path(Path::new("staged.txt")).unwrap();
            idx.write().unwrap();
            let tree_id = idx.write_tree().unwrap();
            let tree = repo.find_tree(tree_id).unwrap();
            let sig = Signature::now("test", "test@example.com").unwrap();
            let parent = repo.head().unwrap().peel_to_commit().unwrap();
            repo.commit(Some("HEAD"), &sig, &sig, "add files", &tree, &[&parent])
                .unwrap();
        }

        // 用户暂存了 staged.txt 的修改，并且把 big.bin 改成超出阈值的新内容
        std::fs::write(&staged_file, "user-staged-content\n").unwrap();
        {
            let mut idx = repo.index().unwrap();
            idx.add_path(Path::new("staged.txt")).unwrap();
            idx.write().unwrap();
        }
        let big_new_bytes = vec![b'Z'; 2048];
        std::fs::write(&big, &big_new_bytes).unwrap();

        // 拍 before 快照（阈值设 1024 字节，big.bin 应被记录到 skipped_large_files）
        let before = create_checkpoint_snapshot_with_limit(
            &dir,
            "refs/miniterm/checkpoints/s-safe/turn-1-before",
            1024,
        )
        .unwrap();
        assert_eq!(before.skipped_large_files, vec!["big.bin".to_string()]);

        // 回合中：AI 改了 hello.txt、新建了 ai_created.txt；与此同时用户自己新建了 user_note.txt
        std::fs::write(dir.join("hello.txt"), "ai-modified\n").unwrap();
        std::fs::write(dir.join("ai_created.txt"), "by ai\n").unwrap();
        std::fs::write(dir.join("user_note.txt"), "by user\n").unwrap();

        let after = create_checkpoint_snapshot_with_limit(
            &dir,
            "refs/miniterm/checkpoints/s-safe/turn-1-after",
            1024,
        )
        .unwrap();

        // 执行 P0-6 安全回滚：只把 AI 触及的 hello.txt 与 ai_created.txt 传进 touched_paths
        let touched = vec!["hello.txt".to_string(), "ai_created.txt".to_string()];
        restore_checkpoint_safe(
            &dir,
            &before.tree_oid,
            Some(&after.tree_oid),
            Some(&touched),
            &before.skipped_large_files,
        )
        .unwrap();

        // 1. AI 改的文件恢复、AI 新建的文件删除
        assert_eq!(
            std::fs::read_to_string(dir.join("hello.txt"))
                .unwrap()
                .trim(),
            "v1"
        );
        assert!(!dir.join("ai_created.txt").exists());
        // 2. 用户新建的无关文件完好无损
        assert_eq!(
            std::fs::read_to_string(dir.join("user_note.txt")).unwrap(),
            "by user\n"
        );
        // 3. 超过阈值跳过的大文件未被覆盖回 HEAD
        assert_eq!(std::fs::read(&big).unwrap(), big_new_bytes);
        // 4. 用户暂存区（staged.txt）未被 update_index 破坏
        let statuses = repo.statuses(None).unwrap();
        assert!(
            statuses
                .iter()
                .any(|s| s.path() == Some("staged.txt") && s.status().contains(Status::INDEX_MODIFIED)),
            "暂存区里的 INDEX_MODIFIED 必须原样保留"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn p0_6_ref_pruning_session_cleanup_and_orphan_sweep() {
        let (dir, repo) = init_test_repo("p0-6-gc");

        // 连续创建 35 个回合快照，应自动裁剪到每会话上限 30 个回合
        for seq in 1..=35u64 {
            let ref_name = format!("refs/miniterm/checkpoints/sess-a/turn-{seq}-before");
            create_checkpoint_snapshot_detailed(&dir, &ref_name).unwrap();
        }
        let remaining_a: Vec<_> = repo
            .references_glob("refs/miniterm/checkpoints/sess-a/*")
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(remaining_a.len(), MAX_CHECKPOINTS_PER_SESSION);
        assert!(
            repo.find_reference("refs/miniterm/checkpoints/sess-a/turn-1-before")
                .is_err(),
            "最旧的 turn-1 应已被裁剪"
        );
        assert!(
            repo.find_reference("refs/miniterm/checkpoints/sess-a/turn-35-before")
                .is_ok()
        );

        // 另一个孤儿会话 sess-orphan
        create_checkpoint_snapshot_detailed(
            &dir,
            "refs/miniterm/checkpoints/sess-orphan/turn-1-before",
        )
        .unwrap();

        let live: HashSet<String> = ["sess-a".to_string()].into_iter().collect();
        let swept = cleanup_orphan_checkpoints(&dir, &live).unwrap();
        assert_eq!(swept, 1);
        assert!(
            repo.find_reference("refs/miniterm/checkpoints/sess-orphan/turn-1-before")
                .is_err()
        );

        // 关闭会话时清理 sess-a 全部引用
        let cleaned = cleanup_session_checkpoints(&dir, "sess-a").unwrap();
        assert_eq!(cleaned, MAX_CHECKPOINTS_PER_SESSION);
        assert_eq!(
            repo.references_glob("refs/miniterm/checkpoints/sess-a/*")
                .unwrap()
                .count(),
            0
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
