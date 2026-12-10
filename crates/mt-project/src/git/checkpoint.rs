//! 非侵入式回合 Git Checkpoint（纯内存 `git2::Index` + 指向 commit 的隐式
//! `refs/miniterm/checkpoints/<命名空间>/<会话>/turn-<seq>-{before,after}`）。
//!
//! # P0-6 安全不变量
//! 1. **永不改写用户暂存区**：拍快照走纯内存 `git2::Index::new()`，回滚强制 `CheckoutBuilder::update_index(false)`；
//! 2. **保护大文件（>16 MiB）**：拍照时记录跳过的大文件列表且不把旧版大文件留在快照树中，回滚时显式排除，避免把工作区大文件覆盖回 HEAD；
//! 3. **回滚范围收窄**：回滚只动调用方给出的路径集合（mt-service 逐回合确定：有编辑类工具记录的回合取其
//!    触及路径，没有的回合取其前后快照差异，见 [`changed_paths_between`]），集合之外的文件——用户回合中途
//!    或之后的手改、新建——一律不碰；不存在「不给范围就按整个工作区差异回滚」的兜底；
//! 4. **Ref 指向 commit 并治理生命周期**：引用指向孤立 commit（满足 Git GC 可达性），每会话上限 30 回合，
//!    关闭/删除会话时清理，启动时清理孤儿引用。写 ref 失败即整次快照失败，不留「快照在、ref 不在」的半成品。
//!
//! # 命名空间
//! 同一个仓库可能同时被多个 mini-term 实例使用（装机版 + `MT_APP_DATA_DIR` 隔离的 dev 实例），
//! 它们的会话库互不相识。所以 ref 多一层**实例命名空间**（由数据目录派生，见
//! [`CheckpointNamespace::for_data_dir`]），孤儿清扫只扫本实例自己的命名空间，不会删掉别的实例的引用。
//! 早期未发布版本写下的无命名空间旧 ref（`refs/miniterm/checkpoints/<会话 uuid>/…`）不认领也不清扫：
//! 它们可能属于任何一个实例，且每会话最多 30 个。

use std::collections::{BTreeMap, BTreeSet, HashSet};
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

/// 一个 mini-term 实例独占的 checkpoint 引用命名空间（16 位小写 hex）。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CheckpointNamespace(String);

impl CheckpointNamespace {
    /// 由实例数据目录派生：同一数据目录每次启动得到同一个命名空间（会话库重建后仍能认领并清扫
    /// 自己的孤儿引用），不同数据目录（装机版 / dev 隔离实例）互不相同。
    ///
    /// 哈希用 FNV-1a 64：实现钉死在这里，不随 Rust 版本变化（`DefaultHasher` 的算法不保证稳定）。
    pub fn for_data_dir(data_dir: &Path) -> Self {
        let resolved =
            mt_core::path::canonicalize(data_dir).unwrap_or_else(|_| data_dir.to_path_buf());
        let mut key = resolved.to_string_lossy().replace('\\', "/");
        while key.len() > 1 && key.ends_with('/') {
            key.pop();
        }
        if cfg!(windows) {
            key = key.to_lowercase();
        }
        Self::from_key(&key)
    }

    /// 由任意字符串派生（内存库 / 测试传随机串）。
    pub fn from_key(key: &str) -> Self {
        const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
        const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
        let mut hash = FNV_OFFSET;
        for byte in key.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(FNV_PRIME);
        }
        Self(format!("{hash:016x}"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn root_prefix(&self) -> String {
        format!("{CHECKPOINT_REF_PREFIX}{}/", self.0)
    }

    fn session_prefix(&self, session_id: &str) -> String {
        format!("{CHECKPOINT_REF_PREFIX}{}/{session_id}/", self.0)
    }

    /// 某会话某回合的 checkpoint 引用名。
    pub fn turn_ref(&self, session_id: &str, turn_seq: u64, phase: CheckpointPhase) -> String {
        let phase = match phase {
            CheckpointPhase::Before => "before",
            CheckpointPhase::After => "after",
        };
        format!("{}turn-{turn_seq}-{phase}", self.session_prefix(session_id))
    }
}

/// checkpoint 拍在回合的哪一端。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckpointPhase {
    Before,
    After,
}

/// 一次非侵入式快照的完整元数据。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointSnapshot {
    /// 挂住该快照的引用名。
    pub ref_name: String,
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
    Some(mt_core::path::canonicalize(wd).unwrap_or_else(|_| wd.to_path_buf()))
}

/// 为当前工作区拍一份非侵入式快照，挂到 `namespace` 下该会话该回合的引用上，
/// 并按每会话上限裁剪最旧的引用。
pub fn create_checkpoint_snapshot(
    cwd: &Path,
    namespace: &CheckpointNamespace,
    session_id: &str,
    turn_seq: u64,
    phase: CheckpointPhase,
) -> Result<CheckpointSnapshot> {
    create_checkpoint_snapshot_with_limit(
        cwd,
        namespace,
        session_id,
        turn_seq,
        phase,
        MAX_CHECKPOINT_BLOB_BYTES,
    )
}

fn create_checkpoint_snapshot_with_limit(
    cwd: &Path,
    namespace: &CheckpointNamespace,
    session_id: &str,
    turn_seq: u64,
    phase: CheckpointPhase,
    max_blob_bytes: u64,
) -> Result<CheckpointSnapshot> {
    if session_id.is_empty() || session_id.contains('/') {
        anyhow::bail!("非法的 checkpoint 会话 id: {session_id:?}");
    }
    let ref_name = namespace.turn_ref(session_id, turn_seq, phase);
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

    // ref 写不上就整次失败：没有 ref 挂着的孤立 commit 会被 git gc 回收，
    // 之后按 OID 做 diff / 回滚时才发现对象没了，比当场失败更糟。
    repo.reference(&ref_name, commit_oid, true, "mini-term turn checkpoint")
        .with_context(|| format!("写入 checkpoint 引用 {ref_name} 失败"))?;
    if let Err(err) = prune_session_checkpoints_in_repo(
        &repo,
        &namespace.session_prefix(session_id),
        MAX_CHECKPOINTS_PER_SESSION,
    ) {
        tracing::warn!(error = %err, "裁剪超额 checkpoint 引用失败");
    }

    skipped_large_files.sort();
    skipped_large_files.dedup();

    Ok(CheckpointSnapshot {
        ref_name,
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

/// 列出两棵 checkpoint 树之间增 / 删 / 改 / 改名涉及的全部相对路径（改名的新旧路径都算），
/// 供回滚时确定「这几个回合里到底动过哪些文件」。
pub fn changed_paths_between(cwd: &Path, before_hex: &str, after_hex: &str) -> Result<Vec<String>> {
    let repo = Repository::discover(cwd)?;
    let before = resolve_oid_to_tree(&repo, before_hex)?;
    let after = resolve_oid_to_tree(&repo, after_hex)?;
    let diff = repo.diff_tree_to_tree(Some(&before), Some(&after), None)?;
    let mut out = BTreeSet::new();
    for delta in diff.deltas() {
        for file in [delta.old_file(), delta.new_file()] {
            if let Some(p) = file.path() {
                let rel = normalize_rel_path(&p.to_string_lossy());
                if !rel.is_empty() {
                    out.insert(rel);
                }
            }
        }
    }
    Ok(out.into_iter().collect())
}

/// P0-6 安全回滚：把 `paths` 里的文件恢复成 `before_tree` 中的样子。
/// - `update_index(false)`：绝不改写用户 `.git/index` 暂存区；
/// - `skipped_large_files`：跳过的大文件绝不被覆盖或删除；
/// - `paths`：回滚范围，`before_tree` 里有的检出恢复、没有的（被回滚回合新建的）删除；
///   范围之外的文件一律不碰。`paths` 为空就什么也不做。
pub fn restore_checkpoint_safe(
    cwd: &Path,
    before_tree_hex: &str,
    paths: &[String],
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
    let mut paths_to_checkout: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for raw in paths {
        let rel = normalize_path_against_workdir(raw, &workdir);
        if rel.is_empty() || !seen.insert(rel.clone()) || skip_set.contains(&rel) {
            continue;
        }
        if before_tree.get_path(Path::new(&rel)).is_ok() {
            paths_to_checkout.push(rel);
        } else {
            // before_tree 里没有 → 是被回滚的回合新建的文件，删掉
            let target = workdir.join(&rel);
            if target.is_file() && std::fs::remove_file(&target).is_ok() {
                restored += 1;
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

fn prune_session_checkpoints_in_repo(
    repo: &Repository,
    session_prefix: &str,
    max_turns: usize,
) -> Result<usize> {
    let mut by_turn: BTreeMap<u64, Vec<String>> = BTreeMap::new();
    for r in repo
        .references_glob(&format!("{session_prefix}*"))?
        .flatten()
    {
        let Some(name) = r.name().map(String::from) else {
            continue;
        };
        let seq = parse_turn_seq_from_ref(&name, session_prefix).unwrap_or(0);
        by_turn.entry(seq).or_default().push(name);
    }
    if by_turn.len() <= max_turns {
        return Ok(0);
    }
    let excess = by_turn.len() - max_turns;
    let names: Vec<String> = by_turn
        .into_iter()
        .take(excess)
        .flat_map(|(_, refs)| refs)
        .collect();
    Ok(delete_refs(repo, names))
}

/// 删除本实例命名空间下单个会话的全部 checkpoint 引用（关闭/删除会话时调用）。
pub fn cleanup_session_checkpoints(
    cwd: &Path,
    namespace: &CheckpointNamespace,
    session_id: &str,
) -> Result<usize> {
    let repo = Repository::discover(cwd)?;
    let pattern = format!("{}*", namespace.session_prefix(session_id));
    let names: Vec<String> = repo
        .references_glob(&pattern)?
        .flatten()
        .filter_map(|r| r.name().map(String::from))
        .collect();
    Ok(delete_refs(&repo, names))
}

/// 分叉会话时把源会话 `turn <= max_turn_seq` 的 checkpoint 引用复制一份挂到分叉会话名下
/// （指向同一批对象）：源会话关掉时清的是它自己的引用，分叉会话继承的回合仍能看 diff / 回滚。
/// 返回复制的引用数。
pub fn copy_session_checkpoints(
    cwd: &Path,
    namespace: &CheckpointNamespace,
    source_session_id: &str,
    fork_session_id: &str,
    max_turn_seq: u64,
) -> Result<usize> {
    if fork_session_id.is_empty() || fork_session_id.contains('/') {
        anyhow::bail!("非法的 checkpoint 会话 id: {fork_session_id:?}");
    }
    let repo = Repository::discover(cwd)?;
    let src_prefix = namespace.session_prefix(source_session_id);
    let dst_prefix = namespace.session_prefix(fork_session_id);
    let mut targets: Vec<(String, Oid)> = Vec::new();
    for r in repo.references_glob(&format!("{src_prefix}*"))?.flatten() {
        let (Some(name), Some(oid)) = (r.name(), r.target()) else {
            continue;
        };
        if parse_turn_seq_from_ref(name, &src_prefix).is_some_and(|seq| seq <= max_turn_seq)
            && let Some(tail) = name.strip_prefix(src_prefix.as_str())
        {
            targets.push((format!("{dst_prefix}{tail}"), oid));
        }
    }
    let mut copied = 0usize;
    for (name, oid) in targets {
        if repo
            .reference(&name, oid, true, "mini-term fork checkpoint")
            .is_ok()
        {
            copied += 1;
        }
    }
    Ok(copied)
}

/// 清理本实例命名空间下所有不属于 `live_session_ids` 的孤儿 checkpoint 引用（启动恢复后调用）。
/// 别的实例的命名空间、无命名空间的旧 ref 一概不碰。
pub fn cleanup_orphan_checkpoints(
    cwd: &Path,
    namespace: &CheckpointNamespace,
    live_session_ids: &HashSet<String>,
) -> Result<usize> {
    let repo = Repository::discover(cwd)?;
    let root = namespace.root_prefix();
    let mut orphans = Vec::new();
    for r in repo.references_glob(&format!("{root}*"))?.flatten() {
        let Some(name) = r.name() else {
            continue;
        };
        let Some(rest) = name.strip_prefix(root.as_str()) else {
            continue;
        };
        let sid = rest.split('/').next().unwrap_or("");
        if !sid.is_empty() && !live_session_ids.contains(sid) {
            orphans.push(name.to_string());
        }
    }
    Ok(delete_refs(&repo, orphans))
}

fn delete_refs(repo: &Repository, names: Vec<String>) -> usize {
    let mut removed = 0usize;
    for name in names {
        if let Ok(mut reference) = repo.find_reference(&name)
            && reference.delete().is_ok()
        {
            removed += 1;
        }
    }
    removed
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
        if let (Ok(cp), Ok(cw)) = (
            mt_core::path::canonicalize(p),
            mt_core::path::canonicalize(workdir),
        ) && let Ok(rel) = cp.strip_prefix(&cw)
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

    fn ns() -> CheckpointNamespace {
        CheckpointNamespace::from_key("test-instance")
    }

    fn snap(dir: &Path, sid: &str, seq: u64, phase: CheckpointPhase) -> CheckpointSnapshot {
        create_checkpoint_snapshot(dir, &ns(), sid, seq, phase).unwrap()
    }

    #[test]
    fn fork_copies_checkpoint_refs_through_the_target_turn() {
        let (dir, repo) = init_test_repo("fork-copy");
        let s1 = snap(&dir, "src", 1, CheckpointPhase::Before);
        snap(&dir, "src", 1, CheckpointPhase::After);
        snap(&dir, "src", 2, CheckpointPhase::Before);
        let copied = copy_session_checkpoints(&dir, &ns(), "src", "fork", 1).unwrap();
        assert_eq!(copied, 2);
        let forked = repo
            .find_reference(&ns().turn_ref("fork", 1, CheckpointPhase::Before))
            .unwrap();
        assert_eq!(forked.target().unwrap().to_string(), s1.commit_oid);
        assert!(
            repo.find_reference(&ns().turn_ref("fork", 2, CheckpointPhase::Before))
                .is_err()
        );
        // 源会话关掉清自己的引用，分叉会话的那份还在
        cleanup_session_checkpoints(&dir, &ns(), "src").unwrap();
        assert!(
            repo.find_reference(&ns().turn_ref("fork", 1, CheckpointPhase::After))
                .is_ok()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshot_diff_and_restore_without_touching_main_index() {
        let (dir, repo) = init_test_repo("basic");
        let f1 = dir.join("hello.txt");

        let before = snap(&dir, "s1", 1, CheckpointPhase::Before);
        // P0-6：ref 挂在本实例命名空间下，指向 commit 对象而非裸 tree
        assert_eq!(
            before.ref_name,
            format!(
                "refs/miniterm/checkpoints/{}/s1/turn-1-before",
                ns().as_str()
            )
        );
        let r = repo.find_reference(&before.ref_name).unwrap();
        assert_eq!(r.target(), Some(Oid::from_str(&before.commit_oid).unwrap()));
        assert!(repo.find_commit(r.target().unwrap()).is_ok());

        std::fs::write(&f1, "v2\n").unwrap();
        std::fs::write(dir.join("added.txt"), "new file\n").unwrap();

        let after = snap(&dir, "s1", 1, CheckpointPhase::After);
        let patch = diff_checkpoint_trees(&dir, &before.tree_oid, &after.tree_oid).unwrap();
        assert!(patch.contains("-v1"));
        assert!(patch.contains("+v2"));
        assert!(patch.contains("added.txt"));
        assert_eq!(
            changed_paths_between(&dir, &before.tree_oid, &after.tree_oid).unwrap(),
            vec!["added.txt".to_string(), "hello.txt".to_string()]
        );

        // 主 index 未被污染（added.txt 仍是未跟踪状态）
        let statuses = repo.statuses(None).unwrap();
        assert!(
            statuses
                .iter()
                .any(|s| s.path() == Some("added.txt") && s.status().contains(Status::WT_NEW))
        );

        let paths = changed_paths_between(&dir, &before.tree_oid, &after.tree_oid).unwrap();
        restore_checkpoint_safe(&dir, &before.tree_oid, &paths, &[]).unwrap();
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
            &ns(),
            "s-safe",
            1,
            CheckpointPhase::Before,
            1024,
        )
        .unwrap();
        assert_eq!(before.skipped_large_files, vec!["big.bin".to_string()]);

        // 回合中：AI 改了 hello.txt、新建了 ai_created.txt；与此同时用户自己新建了 user_note.txt
        std::fs::write(dir.join("hello.txt"), "ai-modified\n").unwrap();
        std::fs::write(dir.join("ai_created.txt"), "by ai\n").unwrap();
        std::fs::write(dir.join("user_note.txt"), "by user\n").unwrap();

        // 执行 P0-6 安全回滚：只把 AI 触及的 hello.txt 与 ai_created.txt 传进回滚范围
        let touched = vec!["hello.txt".to_string(), "ai_created.txt".to_string()];
        restore_checkpoint_safe(
            &dir,
            &before.tree_oid,
            &touched,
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
                .any(|s| s.path() == Some("staged.txt")
                    && s.status().contains(Status::INDEX_MODIFIED)),
            "暂存区里的 INDEX_MODIFIED 必须原样保留"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 回合里只有 Bash 之类的非编辑工具改了文件（编辑类触及路径为空）：回滚范围取前后快照差异，
    /// 用户在回合结束之后才手改的文件、手建的文件都不能被还原 / 删除。
    #[test]
    fn restore_scope_from_turn_diff_spares_files_changed_after_the_turn() {
        let (dir, repo) = init_test_repo("scope-after-turn");
        std::fs::write(dir.join("notes.md"), "base notes\n").unwrap();
        {
            let mut idx = repo.index().unwrap();
            idx.add_path(Path::new("notes.md")).unwrap();
            idx.write().unwrap();
            let tree_id = idx.write_tree().unwrap();
            let tree = repo.find_tree(tree_id).unwrap();
            let sig = Signature::now("test", "test@example.com").unwrap();
            let parent = repo.head().unwrap().peel_to_commit().unwrap();
            repo.commit(Some("HEAD"), &sig, &sig, "notes", &tree, &[&parent])
                .unwrap();
        }

        let before = snap(&dir, "s-bash", 1, CheckpointPhase::Before);
        // 回合里：AI 用 Bash 改了 hello.txt、生成了 gen.txt
        std::fs::write(dir.join("hello.txt"), "bash-modified\n").unwrap();
        std::fs::write(dir.join("gen.txt"), "generated\n").unwrap();
        let after = snap(&dir, "s-bash", 1, CheckpointPhase::After);
        // 回合结束后：用户手改 notes.md、手建 later.txt
        std::fs::write(dir.join("notes.md"), "user edited later\n").unwrap();
        std::fs::write(dir.join("later.txt"), "user file\n").unwrap();

        let paths = changed_paths_between(&dir, &before.tree_oid, &after.tree_oid).unwrap();
        let restored = restore_checkpoint_safe(&dir, &before.tree_oid, &paths, &[]).unwrap();
        assert_eq!(restored, 2);
        assert_eq!(
            std::fs::read_to_string(dir.join("hello.txt"))
                .unwrap()
                .trim(),
            "v1"
        );
        assert!(!dir.join("gen.txt").exists());
        assert_eq!(
            std::fs::read_to_string(dir.join("notes.md")).unwrap(),
            "user edited later\n"
        );
        assert!(dir.join("later.txt").exists());

        // 空范围什么也不做
        assert_eq!(
            restore_checkpoint_safe(&dir, &before.tree_oid, &[], &[]).unwrap(),
            0
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn p0_6_ref_pruning_session_cleanup_and_orphan_sweep() {
        let (dir, repo) = init_test_repo("p0-6-gc");
        let sess_a_prefix = format!("refs/miniterm/checkpoints/{}/sess-a/", ns().as_str());

        // 连续创建 35 个回合快照，应自动裁剪到每会话上限 30 个回合
        for seq in 1..=35u64 {
            snap(&dir, "sess-a", seq, CheckpointPhase::Before);
        }
        let remaining_a: Vec<_> = repo
            .references_glob(&format!("{sess_a_prefix}*"))
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(remaining_a.len(), MAX_CHECKPOINTS_PER_SESSION);
        assert!(
            repo.find_reference(&format!("{sess_a_prefix}turn-1-before"))
                .is_err(),
            "最旧的 turn-1 应已被裁剪"
        );
        assert!(
            repo.find_reference(&format!("{sess_a_prefix}turn-35-before"))
                .is_ok()
        );

        // 本实例命名空间下的孤儿会话 sess-orphan
        let orphan = snap(&dir, "sess-orphan", 1, CheckpointPhase::Before);

        let live: HashSet<String> = ["sess-a".to_string()].into_iter().collect();
        let swept = cleanup_orphan_checkpoints(&dir, &ns(), &live).unwrap();
        assert_eq!(swept, 1);
        assert!(repo.find_reference(&orphan.ref_name).is_err());

        // 关闭会话时清理 sess-a 全部引用
        let cleaned = cleanup_session_checkpoints(&dir, &ns(), "sess-a").unwrap();
        assert_eq!(cleaned, MAX_CHECKPOINTS_PER_SESSION);
        assert_eq!(
            repo.references_glob(&format!("{sess_a_prefix}*"))
                .unwrap()
                .count(),
            0
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 装机版与 dev 隔离实例共用一个仓库：各自的孤儿清扫只碰自己的命名空间，
    /// 也不碰早期无命名空间的旧 ref。
    #[test]
    fn orphan_sweep_never_touches_other_instances_or_legacy_refs() {
        let (dir, repo) = init_test_repo("ns-isolation");
        let installed = CheckpointNamespace::from_key("installed");
        let dev = CheckpointNamespace::from_key("dev");
        assert_ne!(installed, dev);

        let theirs =
            create_checkpoint_snapshot(&dir, &dev, "dev-sess", 1, CheckpointPhase::Before).unwrap();
        let commit = Oid::from_str(&theirs.commit_oid).unwrap();
        let legacy = "refs/miniterm/checkpoints/legacy-sess/turn-1-before";
        repo.reference(legacy, commit, true, "legacy").unwrap();

        // 装机版启动：它的库里不认识 dev-sess，也不认识 legacy-sess
        let swept = cleanup_orphan_checkpoints(&dir, &installed, &HashSet::new()).unwrap();
        assert_eq!(swept, 0);
        assert!(repo.find_reference(&theirs.ref_name).is_ok());
        assert!(repo.find_reference(legacy).is_ok());

        // dev 实例自己清扫时才会删掉它的孤儿
        assert_eq!(
            cleanup_orphan_checkpoints(&dir, &dev, &HashSet::new()).unwrap(),
            1
        );
        assert!(repo.find_reference(legacy).is_ok());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn namespace_is_stable_per_data_dir_and_distinct_across_dirs() {
        let a = std::env::temp_dir().join("mt-ns-a");
        let b = std::env::temp_dir().join("mt-ns-b");
        assert_eq!(
            CheckpointNamespace::for_data_dir(&a),
            CheckpointNamespace::for_data_dir(&a)
        );
        assert_ne!(
            CheckpointNamespace::for_data_dir(&a),
            CheckpointNamespace::for_data_dir(&b)
        );
        // FNV-1a 64 的实现钉死：空串是标准偏移基
        assert_eq!(
            CheckpointNamespace::from_key("").as_str(),
            "cbf29ce484222325"
        );
        assert_eq!(CheckpointNamespace::from_key("x").as_str().len(), 16);
    }

    #[test]
    fn snapshot_rejects_session_ids_that_would_escape_the_namespace() {
        let (dir, _repo) = init_test_repo("bad-sid");
        assert!(create_checkpoint_snapshot(&dir, &ns(), "", 1, CheckpointPhase::Before).is_err());
        assert!(
            create_checkpoint_snapshot(&dir, &ns(), "a/b", 1, CheckpointPhase::Before).is_err()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
