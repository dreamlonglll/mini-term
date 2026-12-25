//! 终端里那条 SSH 连接的文件面板用的服务:列目录、上传、下载、只读取一份来预览。
//!
//! # 走哪条连接
//!
//! - **内置 SSH**([`TerminalFiles::on_shell`]):直接在终端 shell 那条已认证的连接上另开 SFTP
//!   channel([`mt_ssh::ShellSftp`])。密码 / OTP 是用户在终端里现敲的、没存进配置时会话池登不上去;
//!   走同一条连接也不必多登录一次,看到的权限就是终端里那个用户的。终端收场,在途的操作随连接一起
//!   断,之后一律报错;
//! - **系统 OpenSSH 回退**([`TerminalFiles::on_pool`]):那条连接在 ssh.exe 手里,够不着,只能按
//!   连接配置走会话池另登录一次。
//!
//! # 与远程项目那一套(`dirs.rs` / `files.rs`)的差别
//!
//! 没有「项目根」:用户在终端里能走到哪,这里就能看到哪,权限由服务器管。所以列目录不套
//! `.gitignore` 与固定黑名单、点开头的照列;软链照跟(`/etc/nginx/sites-enabled/*` 这类目录里
//! 全是软链)。
//!
//! # 预览不改远端
//!
//! [`TerminalFiles::fetch_preview`] 只发 stat 与**只读打开**:内容、权限、属主、修改时间都不动。
//! 唯一管不到的是访问时间 —— 读文件时更不更新 atime 由服务器的挂载选项(`relatime` / `noatime`)
//! 决定,与在终端里 `cat` 一下相同;事后用 `setstat` 改回去反而会动 ctime,所以不做。
//!
//! # 网络卡住的时候
//!
//! 全部入口都是异步的,活跑在共享运行时上,界面线程只等结果:
//!
//! - 列目录 / 预览的 future 丢掉就是取消,不占着谁;上传 / 下载不随它走(窗口关了也传完),要停用
//!   [`TransferControl::cancel`];
//! - 单个请求等 [`REQUEST_TIMEOUT`],卡一阵又好了就接着走完;连接真断了由终端自己的 keepalive 判,
//!   一断在途的当场报错;
//! - 收发给终端让路,见 [`mt_ssh::SftpChannel`]。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mt_config::SshConnection;
use mt_project::fs::natural_cmp;
use mt_ssh::{
    SftpChannel, SftpHandle, SftpListedEntry, SftpNodeKind, SftpTransferError, ShellSession,
    ShellSftp, TRANSFER_CANCELLED, TransferMonitor,
};

use super::delete::valid_sftp_child_name;
use super::transfer::{
    collect_upload_conflicts, download_items, prepare_download_root, upload_items,
};
use super::{
    FileConflictStrategy, FileOperationSummary, join_posix, lock, open_sftp_with_session,
    parent_posix, run_on_shared_runtime, shared_runtime_handle, split_posix_leaf, state,
};

/// 等服务器应答一个请求的上限。
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
/// 等了这么久才被放弃的操作,它用的那条 channel 不再复用:多半卡在服务器上了。
const STUCK_AFTER: Duration = Duration::from_secs(5);
const ENDED: &str = "SSH 会话已经断开";

/// 一个条目点开之后是什么。软链按它指向的算。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteFileKind {
    Directory,
    File,
    /// 设备、管道、套接字,以及悬空 / 没权限跟随的软链:只列出来,不能打开也不能下载。
    Other,
}

/// 目录里的一项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteFileEntry {
    pub name: String,
    /// POSIX 绝对路径。
    pub path: String,
    pub kind: RemoteFileKind,
    pub is_symlink: bool,
    /// 字节数(软链是目标的);目录与服务器没报的为 `None`。
    pub size: Option<u64>,
    /// 修改时间(UNIX 秒;软链是目标的)。
    pub mtime_secs: Option<u64>,
}

/// 一次列目录的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteFileListing {
    /// 规范化后的绝对路径。
    pub path: String,
    /// 上一级;根目录为 `None`。
    pub parent: Option<String>,
    /// 目录在前,各自按自然序。
    pub entries: Vec<RemoteFileEntry>,
}

/// 取预览的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemotePreview {
    /// 已写进给定的本机文件。
    Saved { bytes: u64 },
    /// 超过上限,没有取。`size` 是服务器报的大小。
    TooLarge { size: Option<u64> },
}

/// 一批收发的进度与开关:界面拿它看走到哪了,也能随时叫停。克隆共享同一份。
#[derive(Clone, Default)]
pub struct TransferControl {
    monitor: TransferMonitor,
    batch: Arc<Mutex<Batch>>,
}

#[derive(Default)]
struct Batch {
    total: Option<u64>,
    file: String,
}

impl TransferControl {
    /// 已经走掉的字节数。
    pub fn bytes(&self) -> u64 {
        self.monitor.bytes()
    }

    /// 一共多少字节;还不知道(正在数本机文件夹、下载的是远端文件夹)为 `None`。
    pub fn total(&self) -> Option<u64> {
        lock(&self.batch).total
    }

    /// 正在收发的文件名;还没开始为空。
    pub fn file(&self) -> String {
        lock(&self.batch).file.clone()
    }

    /// 叫停。已经传完的留着,传了一半的清掉;清理要等服务器应答,所以操作自己过一会儿才返回。
    pub fn cancel(&self) {
        self.monitor.cancel();
    }

    pub fn is_cancelled(&self) -> bool {
        self.monitor.is_cancelled()
    }

    pub fn set_total(&self, total: Option<u64>) {
        lock(&self.batch).total = total;
    }
}

/// 一批收发里逐个文件走的那条路。
pub(super) struct FileCarrier {
    channel: SftpChannel,
    control: TransferControl,
}

impl FileCarrier {
    pub(super) fn is_cancelled(&self) -> bool {
        self.control.is_cancelled()
    }

    fn begin(&self, remote: &str) -> Result<(), SftpTransferError> {
        if self.is_cancelled() {
            return Err(SftpTransferError::Sftp(TRANSFER_CANCELLED.into()));
        }
        let name = remote.rsplit('/').next().unwrap_or(remote);
        lock(&self.control.batch).file = name.to_string();
        Ok(())
    }

    pub(super) async fn upload(&self, local: &str, remote: &str) -> Result<u64, SftpTransferError> {
        self.begin(remote)?;
        let monitor = &self.control.monitor;
        self.channel.upload(local, remote, monitor).await
    }

    pub(super) async fn download(
        &self,
        remote: &str,
        local: &str,
    ) -> Result<u64, SftpTransferError> {
        self.begin(remote)?;
        let monitor = &self.control.monitor;
        let received = self
            .channel
            .download(remote, local, u64::MAX, monitor)
            .await?;
        Ok(received.unwrap_or_default())
    }
}

enum Route {
    Shell(ShellSftp),
    Pool,
}

struct Inner {
    conn: SshConnection,
    route: Route,
    /// 列目录 / 预览一直用着的 channel,省掉每次点一下都重新开 + 握手的几趟往返。
    browsing: Mutex<Option<SftpChannel>>,
}

/// 一条终端 SSH 连接上的文件服务,克隆共享同一份。
#[derive(Clone)]
pub struct TerminalFiles(Arc<Inner>);

impl TerminalFiles {
    /// 走终端里那条内置 SSH 会话自己的连接。
    pub fn on_shell(conn: SshConnection, shell: &ShellSession) -> Self {
        Self::new(conn, Route::Shell(shell.sftp()))
    }

    /// 走会话池(系统 OpenSSH 回退:终端那条连接在 ssh.exe 手里)。
    pub fn on_pool(conn: SshConnection) -> Self {
        Self::new(conn, Route::Pool)
    }

    fn new(conn: SshConnection, route: Route) -> Self {
        Self(Arc::new(Inner {
            conn,
            route,
            browsing: Mutex::new(None),
        }))
    }

    pub fn connection(&self) -> &SshConnection {
        &self.0.conn
    }

    /// 列一个目录。`path` 为空 / `~` / `~/…` 按登录用户的 home 展开,相对路径按 `base` 解析。
    pub fn list(
        &self,
        base: &str,
        path: &str,
    ) -> impl Future<Output = Result<RemoteFileListing, String>> + Send + use<> {
        let path = requested_path(base, path);
        self.browse(move |sftp| {
            let path = path.clone();
            async move {
                let (path, entries) = sftp.list_dir(&path).await?;
                Ok(listing(path, entries))
            }
        })
    }

    /// 上传前扫一遍 `target_dir` 里的同名条目。
    pub fn upload_conflicts(
        &self,
        target_dir: &str,
        local_paths: &[PathBuf],
    ) -> impl Future<Output = Result<Vec<String>, String>> + Send + use<> {
        let (target_dir, local_paths) = (target_dir.to_string(), local_paths.to_vec());
        self.browse(move |sftp| {
            let (target_dir, local_paths) = (target_dir.clone(), local_paths.clone());
            async move {
                let (_, entries) = sftp.list_dir(&target_dir).await?;
                let existing = entries.into_iter().map(|entry| entry.name).collect();
                Ok(collect_upload_conflicts(&existing, &local_paths))
            }
        })
    }

    /// 把一个远端文件**只读地**取一份到本机 `local`(已存在就替换),供预览。远端文件的内容、
    /// 权限、属主、修改时间都不动,见模块注释。
    pub fn fetch_preview(
        &self,
        remote_path: &str,
        local: &Path,
        max_bytes: u64,
        control: &TransferControl,
    ) -> impl Future<Output = Result<RemotePreview, String>> + Send + use<> {
        let (remote, local) = (remote_path.to_string(), local.to_path_buf());
        let monitor = control.monitor.clone();
        self.browse(move |sftp| {
            let (remote, local, monitor) = (remote.clone(), local.clone(), monitor.clone());
            async move {
                let (kind, size) = sftp.stat(&remote).await?;
                if kind != SftpNodeKind::File {
                    let message = format!("远程路径不是普通文件: {remote}");
                    return Err(SftpTransferError::Sftp(message));
                }
                if size.is_some_and(|size| size > max_bytes) {
                    return Ok(RemotePreview::TooLarge { size });
                }
                let local = local.to_str().ok_or_else(|| {
                    let message = format!("本地路径不是有效 UTF-8: {}", local.display());
                    SftpTransferError::Sftp(message)
                })?;
                let fetched = sftp.download(&remote, local, max_bytes, &monitor).await?;
                Ok(match fetched {
                    Some(bytes) => RemotePreview::Saved { bytes },
                    // 报的大小不作数(`/proc` 下的文件报 0),读着读着超了
                    None => RemotePreview::TooLarge { size: None },
                })
            }
        })
    }

    /// 上传一批本机文件 / 文件夹到 `target_dir`。覆盖已有文件时保留它的权限、属主与软链
    /// (见 [`mt_ssh::run_sftp_upload_on_session`])。
    pub fn upload(
        &self,
        target_dir: &str,
        local_paths: &[PathBuf],
        strategy: FileConflictStrategy,
        control: &TransferControl,
    ) -> impl Future<Output = Result<FileOperationSummary, String>> + Send + use<> {
        let (this, control) = (self.clone(), control.clone());
        let (target_dir, local_paths) = (target_dir.to_string(), local_paths.to_vec());
        run_transfer(async move {
            // 跳过同名的那些要传多少事先说不准,就不给总数
            if strategy != FileConflictStrategy::Skip {
                let (paths, control) = (local_paths.clone(), control.clone());
                tokio::task::spawn_blocking(move || {
                    let total = local_bytes(paths, &control);
                    control.set_total(total);
                });
            }
            let upload = async {
                let (sftp, carrier) = this.open_transfer(&control).await?;
                let carrier = Some(&carrier);
                upload_items(&sftp, carrier, "/", &target_dir, &local_paths, strategy).await
            };
            this.until_ended(upload).await.unwrap_or_else(|| {
                Err(format!(
                    "{ENDED},没有传完;服务器上可能留下了以点开头、名字里带「.mt-」的临时文件"
                ))
            })
        })
    }

    /// 下载一批条目到本机目录。直接选中的软链按它指向的下载、名字用链接自己的;目录里面的
    /// 软链照旧跳过(跟进去可能绕圈)。
    pub fn download(
        &self,
        remote_paths: &[String],
        download_dir: &Path,
        strategy: FileConflictStrategy,
        control: &TransferControl,
    ) -> impl Future<Output = Result<FileOperationSummary, String>> + Send + use<> {
        let (this, control) = (self.clone(), control.clone());
        let (remote_paths, download_dir) = (remote_paths.to_vec(), download_dir.to_path_buf());
        run_transfer(async move {
            let download_root = prepare_download_root(&download_dir)?;
            let download = async {
                let (sftp, carrier) = this.open_transfer(&control).await?;
                let mut items = Vec::with_capacity(remote_paths.len());
                for path in &remote_paths {
                    let (_, name) = split_posix_leaf(path)?;
                    let kind = sftp.node_kind(path).await.map_err(unavailable)?;
                    let source = if kind == SftpNodeKind::Symlink {
                        sftp.canonicalize(path).await.map_err(unavailable)?
                    } else {
                        path.clone()
                    };
                    items.push((source, name.to_string()));
                }
                download_items(&sftp, Some(&carrier), items, &download_root, strategy).await
            };
            this.until_ended(download)
                .await
                .unwrap_or_else(|| Err(format!("{ENDED},没有传完")))
        })
    }

    /// 在共享运行时上跑一段**只读、可重做**的操作,返回的 future 丢掉即取消。
    fn browse<F, Fut, T>(
        &self,
        op: F,
    ) -> impl Future<Output = Result<T, String>> + Send + use<F, Fut, T>
    where
        F: Fn(SftpChannel) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T, SftpTransferError>> + Send,
        T: Send + 'static,
    {
        let this = self.clone();
        async move {
            run_on_shared_runtime(async move {
                let browsed = this.until_ended(this.browse_reusing(&op)).await;
                browsed.unwrap_or_else(|| Err(ENDED.into()))
            })
            .await?
        }
    }

    async fn browse_reusing<F, Fut, T>(&self, op: &F) -> Result<T, String>
    where
        F: Fn(SftpChannel) -> Fut,
        Fut: Future<Output = Result<T, SftpTransferError>>,
    {
        let reused = lock(&self.0.browsing).clone();
        if let Some(channel) = reused {
            match self.attempt(op(channel)).await {
                // 一直用着的那条自己先没了(服务器关的):换一条重来
                Err(error) if error.is_transport() => {}
                result => return result.map_err(unavailable),
            }
        }
        let channel = self.open_channel().await?;
        *lock(&self.0.browsing) = Some(channel.clone());
        self.attempt(op(channel)).await.map_err(unavailable)
    }

    /// 没等到服务器答复的(超时、channel 没了,或等了很久被放弃),不再复用它用的那条 channel。
    async fn attempt<T>(
        &self,
        op: impl Future<Output = Result<T, SftpTransferError>>,
    ) -> Result<T, SftpTransferError> {
        struct Attempt<'a> {
            slot: &'a Mutex<Option<SftpChannel>>,
            answered: bool,
            since: Instant,
        }
        impl Drop for Attempt<'_> {
            fn drop(&mut self) {
                if !self.answered && self.since.elapsed() >= STUCK_AFTER {
                    *lock(self.slot) = None;
                }
            }
        }
        let mut attempt = Attempt {
            slot: &self.0.browsing,
            answered: false,
            since: Instant::now(),
        };
        let result = op.await;
        attempt.answered = true;
        if matches!(&result, Err(e) if e.is_transport() || e.is_timeout()) {
            *lock(&self.0.browsing) = None;
        }
        result
    }

    async fn open_channel(&self) -> Result<SftpChannel, String> {
        let opened = match &self.0.route {
            Route::Shell(shell) => SftpChannel::open_on_shell(shell, REQUEST_TIMEOUT).await,
            Route::Pool => {
                let (session, _) = open_sftp_with_session(state(), &self.0.conn).await?;
                SftpChannel::open_on_session(session, REQUEST_TIMEOUT).await
            }
        };
        opened.map_err(unavailable)
    }

    /// 传输另开自己的 channel,不与浏览的挤在一起:一条管目录,一条收发文件内容。
    async fn open_transfer(
        &self,
        control: &TransferControl,
    ) -> Result<(SftpHandle, FileCarrier), String> {
        let (sftp, channel) = match &self.0.route {
            Route::Shell(shell) => tokio::try_join!(
                SftpHandle::open_on_shell(shell, REQUEST_TIMEOUT),
                SftpChannel::open_on_shell(shell, REQUEST_TIMEOUT)
            )
            .map_err(unavailable)?,
            Route::Pool => {
                let (session, sftp) = open_sftp_with_session(state(), &self.0.conn).await?;
                let channel = SftpChannel::open_on_session(session, REQUEST_TIMEOUT).await;
                (sftp, channel.map_err(unavailable)?)
            }
        };
        let control = control.clone();
        Ok((sftp, FileCarrier { channel, control }))
    }

    /// 终端先收场就作罢,返回 `None`:在途的请求自己要等到超时才知道连接没了。
    async fn until_ended<T>(&self, op: impl Future<Output = T>) -> Option<T> {
        let Route::Shell(shell) = &self.0.route else {
            return Some(op.await);
        };
        tokio::select! {
            biased;
            result = op => Some(result),
            () = shell.ended() => None,
        }
    }
}

/// 上传 / 下载里夹着本机的阻塞读写,放阻塞线程上跑,不占共享运行时那两个工作线程;等它的人没了也
/// 跑完。
async fn run_transfer(
    transfer: impl Future<Output = Result<FileOperationSummary, String>> + Send + 'static,
) -> Result<FileOperationSummary, String> {
    let runtime = shared_runtime_handle()?;
    let worker = runtime.clone();
    runtime
        .spawn_blocking(move || worker.block_on(transfer))
        .await
        .map_err(|error| format!("传输任务异常退出: {error}"))?
}

/// 本机这批文件一共多少字节(软链不传,不算)。中途叫停为 `None`。
fn local_bytes(mut pending: Vec<PathBuf>, control: &TransferControl) -> Option<u64> {
    let mut total = 0;
    while let Some(path) = pending.pop() {
        if control.is_cancelled() {
            return None;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_file() {
            total += meta.len();
        } else if meta.is_dir()
            && let Ok(children) = std::fs::read_dir(&path)
        {
            pending.extend(children.flatten().map(|child| child.path()));
        }
    }
    Some(total)
}

fn unavailable(error: SftpTransferError) -> String {
    if error.is_timeout() {
        format!("服务器 {} 秒没有响应", REQUEST_TIMEOUT.as_secs())
    } else {
        format!("远程路径不可访问: {}", error.message())
    }
}

/// 用户敲的路径 → 交给服务器的路径。SFTP 的初始目录就是登录用户的 home,`~` 写成相对它的即可,
/// 不必先问一趟 home 在哪。
fn requested_path(base: &str, path: &str) -> String {
    let path = path.trim();
    if path.is_empty() || path == "~" {
        ".".into()
    } else if let Some(rest) = path.strip_prefix("~/") {
        format!("./{}", rest.trim_start_matches('/'))
    } else if path.starts_with('/') || base.is_empty() {
        path.into()
    } else {
        join_posix(base, path)
    }
}

fn listing(path: String, entries: Vec<SftpListedEntry>) -> RemoteFileListing {
    let mut entries: Vec<RemoteFileEntry> = entries
        .into_iter()
        .filter(|entry| valid_sftp_child_name(&entry.name))
        .map(|entry| {
            let kind = match entry.kind {
                SftpNodeKind::Directory => RemoteFileKind::Directory,
                SftpNodeKind::File => RemoteFileKind::File,
                SftpNodeKind::Symlink | SftpNodeKind::Other => RemoteFileKind::Other,
            };
            RemoteFileEntry {
                path: join_posix(&path, &entry.name),
                kind,
                is_symlink: entry.is_symlink,
                size: entry.size.filter(|_| kind == RemoteFileKind::File),
                mtime_secs: entry.mtime_secs,
                name: entry.name,
            }
        })
        .collect();
    entries.sort_by(|a, b| {
        let dir = |e: &RemoteFileEntry| e.kind == RemoteFileKind::Directory;
        dir(b)
            .cmp(&dir(a))
            .then_with(|| natural_cmp(&a.name, &b.name))
    });
    RemoteFileListing {
        parent: (path != "/").then(|| parent_posix(&path)).flatten(),
        path,
        entries,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 敲的路径按_home_与当前目录展开() {
        for (path, expected) in [
            ("", "."),
            (" ~ ", "."),
            ("~/logs", "./logs"),
            ("~//logs", "./logs"),
            ("/var/log", "/var/log"),
            ("nginx", "/etc/nginx"),
            ("../var", "/etc/../var"),
            ("~x", "/etc/~x"),
        ] {
            assert_eq!(requested_path("/etc", path), expected, "{path:?}");
        }
        assert_eq!(requested_path("/", "etc"), "/etc");
        // 还没列出过目录:相对 home
        assert_eq!(requested_path("", "logs"), "logs");
    }
}
