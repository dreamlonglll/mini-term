//! 非侵入式回合 Git Checkpoint（纯内存 `git2::Index` + 隐式 `refs/miniterm/checkpoints/...`）。
//!
//! # 为什么绝不碰工作区主 `.git/index`
//!
//! AI Agent 运行期间随时可能自己调用 `git status` / `git add` / `git commit`。
//! 若宿主往主 index 写快照，极易触发 `.git/index.lock` 竞争或污染用户暂存区。
//! 这里先将 `HEAD` 树读入纯内存 `git2::Index::new()`，再仅把 `repo.statuses()` 报告的
//! 变更/新增/删除文件合入内存索引并 `write_tree_to(&repo)`：
//! - 零 `.git/index.lock` 竞争；
//! - 不影响用户可见的 `git status` / `git branch` / `git stash`；
//! - 仅对改动文件做 blob 写入，万文件级仓库通常在数十毫秒内完成。

use std::path::Path;

use anyhow::{Context, Result, anyhow};
use git2::{
    DiffFormat, DiffOptions, FileMode, Index, IndexEntry, IndexTime, Oid, Repository, Status,
    StatusOptions, build::CheckoutBuilder,
};

/// 单个文件跳过快照的体积上限（16 MiB），避免误把超大二进制构建产物塞进对象库。
const MAX_CHECKPOINT_BLOB_BYTES: u64 = 16 * 1024 * 1024;
/// 单次 dirty 条目数上限，超出自动放弃快照以保护响应速度。
const MAX_CHECKPOINT_DIRTY_FILES: usize = 2000;

/// 为当前工作区拍一份非侵入式树快照，并写入隐式引用 `ref_name`（返回 tree OID hex）。
pub fn create_checkpoint_snapshot(cwd: &Path, ref_name: &str) -> Result<String> {
    let repo = Repository::discover(cwd).context("当前目录不在 Git 仓库中")?;
    let workdir = repo
        .workdir()
        .ok_or_else(|| anyhow!("裸仓库不支持工作区 checkpoint"))?;

    let mut index = Index::new()?;
    if let Ok(head) = repo.head() {
        if let Ok(tree) = head.peel_to_tree() {
            index.read_tree(&tree)?;
        }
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

    for entry in statuses.iter() {
        let Some(rel_path) = entry.path() else {
            continue;
        };
        let st = entry.status();
        let full_path = workdir.join(rel_path);

        if st.contains(Status::WT_DELETED) || (!full_path.exists() && st.contains(Status::INDEX_DELETED))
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
        if meta.len() > MAX_CHECKPOINT_BLOB_BYTES {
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
    if ref_name.starts_with("refs/miniterm/checkpoints/") {
        let _ = repo.reference(ref_name, tree_oid, true, "mini-term turn checkpoint");
    }
    Ok(tree_oid.to_string())
}

/// 比较两棵 checkpoint 树对象并输出标准 unified diff 字符串。
pub fn diff_checkpoint_trees(cwd: &Path, before_tree_hex: &str, after_tree_hex: &str) -> Result<String> {
    let repo = Repository::discover(cwd)?;
    let before = repo.find_tree(Oid::from_str(before_tree_hex)?)?;
    let after = repo.find_tree(Oid::from_str(after_tree_hex)?)?;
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

/// 将工作区恢复到指定 checkpoint 树（同步删除 `after` 相对 `before` 新建的文件）。
pub fn restore_checkpoint_tree(
    cwd: &Path,
    before_tree_hex: &str,
    after_tree_hex: Option<&str>,
) -> Result<usize> {
    let repo = Repository::discover(cwd)?;
    let workdir = repo
        .workdir()
        .ok_or_else(|| anyhow!("裸仓库不支持恢复工作区"))?
        .to_path_buf();
    let before_tree = repo.find_tree(Oid::from_str(before_tree_hex)?)?;

    let mut restored = 0usize;
    if let Some(after_hex) = after_tree_hex {
        if let Ok(after_oid) = Oid::from_str(after_hex) {
            if let Ok(after_tree) = repo.find_tree(after_oid) {
                let diff = repo.diff_tree_to_tree(Some(&before_tree), Some(&after_tree), None)?;
                for delta in diff.deltas() {
                    if delta.status() == git2::Delta::Added {
                        if let Some(rel) = delta.new_file().path() {
                            let target = workdir.join(rel);
                            if target.is_file() {
                                let _ = std::fs::remove_file(&target);
                                restored += 1;
                            }
                        }
                    }
                }
            }
        }
    }

    let mut cb = CheckoutBuilder::new();
    cb.force().allow_conflicts(false);
    repo.checkout_tree(before_tree.as_object(), Some(&mut cb))?;
    Ok(restored.max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_diff_and_restore_without_touching_main_index() {
        let dir = std::env::temp_dir().join(format!(
            "mt-checkpoint-test-{}",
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
            let tree_id = idx.write_tree().unwrap();
            let tree = repo.find_tree(tree_id).unwrap();
            let sig = git2::Signature::now("test", "test@example.com").unwrap();
            repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
                .unwrap();
        }

        let before =
            create_checkpoint_snapshot(&dir, "refs/miniterm/checkpoints/s1/turn-1-before").unwrap();

        std::fs::write(&f1, "v2\n").unwrap();
        std::fs::write(dir.join("added.txt"), "new file\n").unwrap();

        let after =
            create_checkpoint_snapshot(&dir, "refs/miniterm/checkpoints/s1/turn-1-after").unwrap();
        let patch = diff_checkpoint_trees(&dir, &before, &after).unwrap();
        assert!(patch.contains("-v1"));
        assert!(patch.contains("+v2"));
        assert!(patch.contains("added.txt"));

        // 主 index 未被污染（added.txt 仍是未跟踪状态）
        let statuses = repo.statuses(None).unwrap();
        assert!(statuses.iter().any(|s| s.path() == Some("added.txt") && s.status().contains(Status::WT_NEW)));

        restore_checkpoint_tree(&dir, &before, Some(&after)).unwrap();
        assert_eq!(std::fs::read_to_string(&f1).unwrap().trim(), "v1");
        assert!(!dir.join("added.txt").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
