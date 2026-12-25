//! 远端文件的只读预览:取一份到本机,交给现成的文件页只读打开。
//!
//! 远端那边只有 stat 与只读打开(见 `mt_remote::TerminalFiles::fetch_preview`),本机这一份按
//! 「项目外的文件」打开(`DocumentSource::Local::external`),没有任何写回远端的路。文本 / Markdown /
//! 图片 / PDF / Office 因此与本地文件同一套画法。内容仍是服务器给的,口径照远程文档:HTML 只看源码,
//! Markdown 先清洗、图片点了才加载(`DocumentSource::is_untrusted`)。每个文件各住一个目录,文档里
//! 写的相对路径碰不到别的预览。
//!
//! 副本放在扩展目录的同级 `remote-previews/<本次运行>/<哈希>/<文件名>`(dev 隔离实例跟着
//! `MT_APP_DATA_DIR` 走),不放系统临时目录:里面可能是服务器上的敏感文件,Unix 的 `/tmp` 别人也
//! 看得见。退出时删掉;上次没来得及删的(崩溃 / 强杀)下次启动时清。

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash as _, Hasher as _};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use gpui::App;
use mt_remote::{RemotePreview, TerminalFiles, TransferControl};

/// 图片 / PDF / Office 的上限(文本按文件页自己的上限,见 [`size_limit`])。
const MEDIA_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// 本机副本 → 它在远端的位置(`user@host:/path`)。
static ORIGINS: LazyLock<Mutex<HashMap<PathBuf, String>>> = LazyLock::new(Default::default);

/// 取预览的结果。
pub(super) enum Fetched {
    /// 本机副本的路径。
    Ready(PathBuf),
    /// 超过上限,没有取。
    TooLarge(Option<u64>),
}

/// `path` 是某个远端文件的本机预览副本时,它在远端的位置。文件页与页签拿它代替那条本机路径。
pub fn origin(path: &Path) -> Option<String> {
    ORIGINS.lock().unwrap().get(path).cloned()
}

/// 这个文件预览最大多大。
pub(super) fn size_limit(name: &str, cx: &App) -> u64 {
    if crate::file_viewer::is_media_file(name) {
        MEDIA_MAX_BYTES
    } else {
        crate::file_viewer::view_size_limit(name, cx)
    }
}

/// 把 `remote` 取到本机(夹着几步本机的阻塞读写,丢后台)。取过的重取一遍,内容以服务器此刻的为准。
pub(super) async fn fetch(
    files: TerminalFiles,
    remote: String,
    limit: u64,
    control: TransferControl,
) -> Result<Fetched, String> {
    let target = mt_remote::terminal_target(files.connection());
    let origin = format!("{target}:{remote}");
    let dir = run_dir()
        .ok_or("本机数据目录不可用")?
        .join(hash_name(&origin));
    create_private_dir(&dir).map_err(|e| format!("创建预览目录失败: {e}"))?;
    let name = remote.rsplit('/').next().unwrap_or(&remote);
    let local = dir.join(local_file_name(name));
    set_read_only(&local, false);
    let fetched = files
        .fetch_preview(&remote, &local, limit, &control)
        .await?;
    match fetched {
        RemotePreview::TooLarge { size } => Ok(Fetched::TooLarge(size)),
        RemotePreview::Saved { .. } => {
            // 用默认程序打开这份副本时,对方也看得出它是只读的:改了也回不到服务器
            set_read_only(&local, true);
            let path = mt_core::path::canonicalize(&local).unwrap_or(local);
            ORIGINS.lock().unwrap().insert(path.clone(), origin);
            Ok(Fetched::Ready(path))
        }
    }
}

/// 退出时删掉本次运行取回的副本。
pub fn clear() {
    if let Some(dir) = run_dir() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// 启动时清掉以前没删成的副本(阻塞,丢后台)。
pub fn cleanup_stale() {
    if let (Some(root), Some(current)) = (root_dir(), run_dir()) {
        remove_other_children(&root, &current);
    }
}

fn root_dir() -> Option<PathBuf> {
    let extensions = crate::extensions::extensions().root()?;
    Some(extensions.parent()?.join("remote-previews"))
}

fn run_dir() -> Option<PathBuf> {
    Some(root_dir()?.join(std::process::id().to_string()))
}

fn remove_other_children(root: &Path, keep: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path != keep {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

fn hash_name(origin: &str) -> String {
    let mut hasher = DefaultHasher::new();
    origin.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// 文件还不在时什么也不做。
fn set_read_only(path: &Path, read_only: bool) {
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    let mut permissions = meta.permissions();
    #[cfg(unix)]
    std::os::unix::fs::PermissionsExt::set_mode(
        &mut permissions,
        if read_only { 0o400 } else { 0o600 },
    );
    #[cfg(not(unix))]
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(read_only);
    let _ = std::fs::set_permissions(path, permissions);
}

/// 远端文件名 → 本机存得下的文件名。扩展名原样留着(文件页按它挑画法);Windows 不许的字符换成
/// `_`,设备名(`con`、`nul.txt`)前面垫一个 `_`。
fn local_file_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim_end_matches([' ', '.']);
    let stem = trimmed.split('.').next().unwrap_or("").trim_end();
    let numbered = |prefix: &str| {
        stem.len() == 4
            && stem.is_char_boundary(3)
            && stem[..3].eq_ignore_ascii_case(prefix)
            && stem[3..].chars().all(|c| ('1'..='9').contains(&c))
    };
    let reserved = ["con", "prn", "aux", "nul"]
        .iter()
        .any(|device| stem.eq_ignore_ascii_case(device))
        || numbered("com")
        || numbered("lpt");
    if trimmed.is_empty() || reserved {
        format!("_{trimmed}")
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 远端文件名换成本机存得下的() {
        assert_eq!(local_file_name("app.conf"), "app.conf");
        assert_eq!(local_file_name(".bashrc"), ".bashrc");
        assert_eq!(local_file_name("日志 1.log"), "日志 1.log");
        assert_eq!(local_file_name("a:b?c*.md"), "a_b_c_.md");
        assert_eq!(local_file_name("back\\slash"), "back_slash");
        assert_eq!(local_file_name("trailing. "), "trailing");
        assert_eq!(local_file_name("NUL.txt"), "_NUL.txt");
        assert_eq!(local_file_name("com1"), "_com1");
        assert_eq!(local_file_name("com0"), "com0");
        assert_eq!(local_file_name("console.log"), "console.log");
        assert_eq!(local_file_name("..."), "_");
    }

    #[test]
    fn 预览副本按不可信的远程内容对待() {
        let source = |path: &str| crate::file_viewer::DocumentSource::Local {
            project_id: "p".into(),
            project_root: "/previews/a".into(),
            path: path.into(),
            external: true,
        };
        ORIGINS.lock().unwrap().insert(
            "/previews/a/index.html".into(),
            "u@h:22:/srv/index.html".into(),
        );
        assert!(source("/previews/a/index.html").is_untrusted());
        assert!(!source("/previews/a/other.html").is_untrusted());
    }

    #[test]
    fn 只读副本能重写也能连目录删掉() {
        let root =
            std::env::temp_dir().join(format!("mt-remote-preview-test-{}", std::process::id()));
        let (current, stale) = (root.join("current"), root.join("stale/abc"));
        for dir in [&current, &stale] {
            create_private_dir(dir).unwrap();
            let file = dir.join("a.txt");
            std::fs::write(&file, "one").unwrap();
            set_read_only(&file, true);
            assert!(std::fs::write(&file, "two").is_err(), "只读的写不进去");
        }
        let file = current.join("a.txt");
        set_read_only(&file, false);
        std::fs::write(&file, "two").unwrap();
        set_read_only(&file, true);

        remove_other_children(&root, &current);
        assert!(!root.join("stale").exists(), "以前留下的连只读文件一起删");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "two");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
