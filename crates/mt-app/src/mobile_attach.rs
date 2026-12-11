//! 移动端附件(issue #111)的最终落点。
//!
//! mt-relay 把手机传来的字节收在**暂存目录**(系统临时目录,见 `clipboard::temp_dir`),
//! 收齐改名后经 `RelayEvents::upload_received` 交过来;这里按 pane 的粘贴目标落到
//! 该终端里的 agent 能读到、且不必额外授权的位置,给出插入文本(加英文双引号的路径):
//!
//! | 粘贴目标 | 落点 | 插入文本 |
//! |---|---|---|
//! | 本机项目 | 移进 `<项目根>/.mini-term/pasted/` | Windows 绝对路径 |
//! | 盘符项目、pane 跑 `wsl.exe` | 同上 | `/mnt/<盘>/…` |
//! | WSL 根项目(`\\wsl.localhost\<发行版>\…`)| 经 UNC 写进发行版里的项目 | 发行版里的 Linux 路径 |
//! | SSH 远程项目 | [`mt_remote::upload_paste`] 传到远程粘贴目录(`remote_paste_dir`)| 远端绝对路径 |
//!
//! # 为什么不留在临时目录
//!
//! 非图片附件(txt 等)落在 `%TEMP%` 时,Claude Code 默认权限下每个会话首次读都会弹
//! 「读项目外文件」授权(E2E 实测)。放进项目内,与 SSH 远程粘贴的默认目录
//! (`<项目>/.mini-term/pasted`)同一口径;目录里自带一份内容为 `*` 的 `.gitignore`,
//! 不会弄脏用户仓库的 `git status`。本机这一支固定用项目根下的这个目录,**不读**
//! `remote_paste_dir` —— 那个设置可能填的是远端绝对路径或 `~`,对本机没有意义。
//!
//! # 线程
//!
//! [`land_job`] 读 store,在主线程调;[`LandJob::run`] 是阻塞 IO(文件可能几十 MB)
//! 或跨网络上传,只在 gpui 的 background executor 上调(见 `RelayBridge::land_upload`)。
//! SSH 那支尤其不能放进 mt-relay 的 tokio 任务:mt-remote 的阻塞 API 内部 `block_on`,
//! 与 mt-relay 共用 `mt-async-io` 运行时,会嵌套 panic。

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use mt_relay::{UploadFailReason, UploadLandError, UploadLanded};

use crate::clipboard::{self, PasteTarget};
use crate::store::AppStore;

/// 项目内附件目录(相对项目根)的两段:`.mini-term/pasted`。
const PASTED_DIR: [&str; 2] = [".mini-term", "pasted"];

/// 撞名时加序号重试的上限(`<主干>-1.<扩展名>` … )。
const MAX_NAME_ATTEMPTS: u32 = 100;

/// 一次落盘要做的事:主线程按 store 定好,带进后台执行。
pub enum LandJob {
    /// 本机 / WSL 项目:暂存文件移进 `<项目根>/.mini-term/pasted/`
    Project {
        project_root: String,
        target: PasteTarget,
    },
    /// SSH 远程项目:传到远程粘贴目录,本机不留(连接配置较大,装箱免得撑大另一支)
    Remote {
        connection: Box<mt_config::SshConnection>,
        project_root: String,
        dest_dir: String,
    },
}

/// 按 pane 定位并规划这份附件的落点（兼容终端 PTY pane 与 PC 原生 GUI 会话 pane）。
pub fn land_job_for_pane(
    store: &AppStore,
    pane_id: &str,
    pty_id: Option<u32>,
) -> Result<LandJob, UploadLandError> {
    if let Some(pty_id) = pty_id {
        return land_job(store, pty_id);
    }
    let pane_gone = || UploadLandError {
        reason: UploadFailReason::PaneNotFound,
        detail: None,
    };
    let sid = mt_app_core::agent_session::AgentSessionId::from_tracker_id(pane_id)
        .ok_or_else(pane_gone)?;
    let (project_id, _) = store.find_agent_pane(&sid).ok_or_else(pane_gone)?;
    let project_root = store
        .project(&project_id)
        .map(|p| p.path.clone())
        .ok_or_else(pane_gone)?;
    Ok(LandJob::Project {
        project_root,
        target: PasteTarget::Local,
    })
}

/// 按 pane 所属项目与粘贴目标定下这份附件怎么落(读 store,主线程调)。
///
/// pane 已经不在了回 `PaneNotFound`;SSH 项目的连接被删(断链)回 `RemoteFailed`,
/// 与桌面远程粘贴同样无从上传。
pub fn land_job(store: &AppStore, pty_id: u32) -> Result<LandJob, UploadLandError> {
    let pane_gone = || UploadLandError {
        reason: UploadFailReason::PaneNotFound,
        detail: None,
    };
    let (project_id, _) = store.pane_of_pty(pty_id).ok_or_else(pane_gone)?;
    let project_root = store
        .project(&project_id)
        .map(|p| p.path.clone())
        .ok_or_else(pane_gone)?;
    match clipboard::resolve_paste_target(store, pty_id) {
        PasteTarget::Ssh => {
            let connection = store
                .remote_connection_of(&project_id)
                .ok_or(UploadLandError {
                    reason: UploadFailReason::RemoteFailed,
                    detail: None,
                })?;
            Ok(LandJob::Remote {
                connection: Box::new(connection),
                project_root,
                dest_dir: store.config().remote_paste_dir.clone(),
            })
        }
        target => Ok(LandJob::Project {
            project_root,
            target,
        }),
    }
}

impl LandJob {
    /// 执行落盘(**阻塞**,只在 background executor 上调)。`staging` 是 mt-relay 暂存目录里
    /// 的定名文件:移进项目后它就不在了;SSH 上传后本机不留(`local_path = None`,
    /// mt-relay 删暂存文件)。失败时落了一半的目标文件已收拾掉,暂存文件由 mt-relay 删。
    pub fn run(self, staging: &Path) -> Result<UploadLanded, UploadLandError> {
        match self {
            LandJob::Project {
                project_root,
                target,
            } => {
                let dest = land_in_project(staging, Path::new(&project_root)).map_err(|e| {
                    tracing::warn!("[mobile-relay] 移动端附件移进项目失败: {e}");
                    UploadLandError {
                        reason: UploadFailReason::WriteFailed,
                        detail: Some(e.to_string()),
                    }
                })?;
                Ok(UploadLanded {
                    insert_text: clipboard::quote_path(&project_insert_path(
                        &dest,
                        &project_root,
                        target,
                    )),
                    local_path: Some(dest),
                })
            }
            LandJob::Remote {
                connection,
                project_root,
                dest_dir,
            } => {
                let local = staging.to_string_lossy();
                match mt_remote::upload_paste(&connection, &project_root, &local, &dest_dir) {
                    Ok(remote_path) => Ok(UploadLanded {
                        insert_text: clipboard::quote_path(&remote_path),
                        local_path: None,
                    }),
                    Err(detail) => {
                        tracing::warn!("[mobile-relay] 移动端附件上传到远端失败: {detail}");
                        Err(UploadLandError {
                            reason: UploadFailReason::RemoteFailed,
                            detail: Some(detail),
                        })
                    }
                }
            }
        }
    }
}

/// 落进项目的文件在终端里该怎么写(不含引号)。
///
/// - 本机:Windows 绝对路径原样;
/// - WSL 根项目(项目根是 `\\wsl.localhost\<发行版>\…` / `\\wsl$\…` UNC):文件经 UNC 写进
///   发行版,终端里是 Linux —— 用项目根解析出的 Linux 路径拼 `/.mini-term/pasted/<名>`。
///   [`clipboard::map_pasted_path`] 对 UNC 原样返回,这一支不能交给它;
/// - 盘符项目、pane 跑 `wsl.exe`:`/mnt/<盘>/…`([`clipboard::map_pasted_path`])。
fn project_insert_path(dest: &Path, project_root: &str, target: PasteTarget) -> String {
    match target {
        PasteTarget::Wsl => match mt_core::parse_wsl_unc(project_root) {
            Some(wsl) => {
                let name = dest
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                format!(
                    "{}/{}/{name}",
                    wsl.unix_path.trim_end_matches('/'),
                    PASTED_DIR.join("/")
                )
            }
            None => clipboard::map_pasted_path(dest, PasteTarget::Wsl),
        },
        PasteTarget::Local | PasteTarget::Ssh => dest.to_string_lossy().into_owned(),
    }
}

/// 把暂存文件移进 `<项目根>/.mini-term/pasted/`,返回落地路径。
///
/// - 目录不存在就建;目录里没有 `.gitignore` 时写一份 `*`(`create_new`,已有的不动,
///   写不进去也不拖累落盘 —— 与 mt-remote 远程粘贴同一口径);
/// - **不覆盖已有文件**:先用 `create_new` 占住名字(撞名加序号),再搬进去;
/// - 同卷直接改名;跨卷(临时目录在 C:、项目在别的盘或 WSL 的 UNC)改名会失败,
///   退回流式复制后删源([`copy_then_remove`])。失败时删掉占位 / 半截的目标文件,
///   暂存文件留给调用方处置。
fn land_in_project(staging: &Path, project_root: &Path) -> io::Result<PathBuf> {
    let dir = PASTED_DIR
        .iter()
        .fold(project_root.to_path_buf(), |dir, seg| dir.join(seg));
    std::fs::create_dir_all(&dir)?;
    write_self_ignore(&dir);
    let name = staging.file_name().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "staging path has no file name")
    })?;
    let (dest, reserved) = reserve_name(&dir, Path::new(name))?;
    drop(reserved);
    if std::fs::rename(staging, &dest).is_ok() {
        return Ok(dest);
    }
    let moved = OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(&dest)
        .and_then(|file| copy_then_remove(staging, file));
    match moved {
        Ok(()) => Ok(dest),
        Err(e) => {
            let _ = std::fs::remove_file(&dest);
            Err(e)
        }
    }
}

/// 目录里还没有 `.gitignore` 时写一份 `*`,让整个目录(连同它自己)被 git 忽略。
fn write_self_ignore(dir: &Path) {
    if let Ok(mut file) = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dir.join(".gitignore"))
    {
        let _ = file.write_all(b"*\n");
    }
}

/// 在 `dir` 里用 `create_new` 占一个不撞名的文件名:先用原名,撞了就
/// `<主干>-1.<扩展名>`、`<主干>-2.<扩展名>` … 。返回路径与占位文件的句柄。
fn reserve_name(dir: &Path, name: &Path) -> io::Result<(PathBuf, File)> {
    let stem = name
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = name
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    for i in 0..MAX_NAME_ATTEMPTS {
        let dest = if i == 0 {
            dir.join(name)
        } else {
            dir.join(format!("{stem}-{i}{ext}"))
        };
        match OpenOptions::new().write(true).create_new(true).open(&dest) {
            Ok(file) => return Ok((dest, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no free name for mobile attachment",
    ))
}

/// 把 `src` 流式复制进已打开的目标文件,写完再删 `src`。删源失败不算失败
/// (文件已经在项目里了;残留的暂存文件由临时目录的 24h 清理收尾)。
fn copy_then_remove(src: &Path, mut dest: File) -> io::Result<()> {
    let mut source = File::open(src)?;
    io::copy(&mut source, &mut dest)?;
    dest.flush()?;
    drop(source);
    let _ = std::fs::remove_file(src);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 每个用例一个独立的临时根目录,用完删掉。
    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "mt-app-mobile-attach-{tag}-{}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        /// 在暂存子目录里放一个文件,模拟 mt-relay 收齐改名后的暂存文件。
        fn staged(&self, name: &str, content: &[u8]) -> PathBuf {
            let dir = self.0.join("staging");
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join(name);
            std::fs::write(&path, content).unwrap();
            path
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn 插入路径按粘贴目标换算() {
        // 本机:Windows 绝对路径原样
        let dest = Path::new(r"D:\proj\.mini-term\pasted\mobile-1-截图 1.png");
        assert_eq!(
            project_insert_path(dest, r"D:\proj", PasteTarget::Local),
            r"D:\proj\.mini-term\pasted\mobile-1-截图 1.png"
        );
        // 盘符项目、pane 跑 wsl.exe:/mnt/<盘>/…
        assert_eq!(
            project_insert_path(dest, r"D:\proj", PasteTarget::Wsl),
            "/mnt/d/proj/.mini-term/pasted/mobile-1-截图 1.png"
        );
        // WSL 根项目:发行版里的 Linux 路径(各种 UNC 写法)
        for (root, want) in [
            (
                r"\\wsl.localhost\Ubuntu\home\u\proj",
                "/home/u/proj/.mini-term/pasted/a.txt",
            ),
            (
                r"\\wsl$\Ubuntu\home\u\proj\",
                "/home/u/proj/.mini-term/pasted/a.txt",
            ),
            (
                r"\\?\UNC\wsl.localhost\Debian\srv\app",
                "/srv/app/.mini-term/pasted/a.txt",
            ),
            (r"\\wsl$\Ubuntu", "/.mini-term/pasted/a.txt"),
        ] {
            let dest = Path::new(root)
                .join(".mini-term")
                .join("pasted")
                .join("a.txt");
            assert_eq!(
                project_insert_path(&dest, root, PasteTarget::Wsl),
                want,
                "{root}"
            );
        }
    }

    /// 落盘:建目录、写一份 `.gitignore`、暂存文件被移走;再落一份时 `.gitignore` 不动。
    #[test]
    fn 移进项目_建目录且只写一次_gitignore() {
        let root = TempRoot::new("land");
        let project = root.0.join("proj");
        let staging = root.staged("mobile-1-a.txt", b"hello");
        let dest = land_in_project(&staging, &project).unwrap();
        let pasted = project.join(".mini-term").join("pasted");
        assert_eq!(dest, pasted.join("mobile-1-a.txt"));
        assert_eq!(std::fs::read(&dest).unwrap(), b"hello");
        assert!(!staging.exists(), "暂存文件应已移走");
        let ignore = pasted.join(".gitignore");
        assert_eq!(std::fs::read_to_string(&ignore).unwrap(), "*\n");

        std::fs::write(&ignore, "custom\n").unwrap();
        let staging = root.staged("mobile-2-b.txt", b"world");
        land_in_project(&staging, &project).unwrap();
        assert_eq!(std::fs::read_to_string(&ignore).unwrap(), "custom\n");
    }

    /// 撞名加序号,已有文件一字不动。
    #[test]
    fn 移进项目_撞名加序号不覆盖已有文件() {
        let root = TempRoot::new("clash");
        let project = root.0.join("proj");
        let pasted = project.join(".mini-term").join("pasted");
        std::fs::create_dir_all(&pasted).unwrap();
        std::fs::write(pasted.join("mobile-1-a.png"), b"old").unwrap();
        std::fs::write(pasted.join("mobile-1-a-1.png"), b"old1").unwrap();

        let staging = root.staged("mobile-1-a.png", b"new");
        let dest = land_in_project(&staging, &project).unwrap();
        assert_eq!(dest, pasted.join("mobile-1-a-2.png"));
        assert_eq!(std::fs::read(&dest).unwrap(), b"new");
        assert_eq!(
            std::fs::read(pasted.join("mobile-1-a.png")).unwrap(),
            b"old"
        );
        assert_eq!(
            std::fs::read(pasted.join("mobile-1-a-1.png")).unwrap(),
            b"old1"
        );
        assert!(!staging.exists());
    }

    /// 跨卷时走的那条:流式复制进占好的目标文件,写完删源。
    #[test]
    fn 跨目录复制后删源() {
        let root = TempRoot::new("copy");
        let content: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let src = root.staged("mobile-1-big.bin", &content);
        let other = root.0.join("elsewhere");
        std::fs::create_dir_all(&other).unwrap();
        let (dest, file) = reserve_name(&other, Path::new("mobile-1-big.bin")).unwrap();
        copy_then_remove(&src, file).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), content);
        assert!(!src.exists());
    }

    /// 项目根落不下(这里是一个普通文件)时报错,暂存文件原样留给 mt-relay 处置。
    #[test]
    fn 项目目录建不起来时报错且暂存文件还在() {
        let root = TempRoot::new("fail");
        let not_a_dir = root.0.join("file-not-dir");
        std::fs::write(&not_a_dir, b"x").unwrap();
        let staging = root.staged("mobile-1-a.txt", b"hello");
        assert!(land_in_project(&staging, &not_a_dir).is_err());
        assert!(staging.exists());
        let err = LandJob::Project {
            project_root: not_a_dir.to_string_lossy().into_owned(),
            target: PasteTarget::Local,
        }
        .run(&staging)
        .unwrap_err();
        assert_eq!(err.reason, UploadFailReason::WriteFailed);
        assert!(err.detail.is_some());
    }

    /// 本机项目落盘的回执:插入加引号的落地路径,登记的本机文件就是项目内那份。
    #[test]
    fn 本机项目落盘回执带落地路径() {
        let root = TempRoot::new("job");
        let project = root.0.join("proj");
        let staging = root.staged("mobile-1-a.txt", b"hello");
        let landed = LandJob::Project {
            project_root: project.to_string_lossy().into_owned(),
            target: PasteTarget::Local,
        }
        .run(&staging)
        .unwrap();
        let dest = project
            .join(".mini-term")
            .join("pasted")
            .join("mobile-1-a.txt");
        assert_eq!(landed.local_path.as_deref(), Some(dest.as_path()));
        assert_eq!(landed.insert_text, format!("\"{}\"", dest.display()));
        assert!(!staging.exists());
    }
}
