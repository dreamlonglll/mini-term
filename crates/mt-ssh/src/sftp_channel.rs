//! 一条开好就一直用着的 SFTP channel([`SftpChannel`]):终端右侧文件面板的列目录、预览与成批
//! 收发。
//!
//! 与 [`SftpHandle`](crate::SftpHandle) 的差别都冲着「链路又慢又不稳」来:
//!
//! - **往返少**:规范化路径与打开目录同时发,目录几批一起读,软链一起跟随,关句柄不等应答 ——
//!   列一个目录两三趟,不是每步等一趟;
//! - **给终端让路**:在途数据量按排队时延伸缩(见 [`crate::pace`]),传大文件时同一条连接上敲键
//!   照样跟手;
//! - **看得见、停得下**:每次收发挂一个 [`TransferMonitor`]。
//!
//! 每一步都能随时丢弃 future:远端句柄在后台关,没传完的临时文件在后台删。

use std::sync::Arc;
use std::time::Duration;

use futures::stream::{self, FuturesOrdered, StreamExt};
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::RawSftpSession;
use russh_sftp::protocol::{File, FileAttributes, FileType, OpenFlags, StatusCode};

use crate::pool::{CachedSession, DetachedSftpLease, SftpTransferError};
use crate::sftp::SftpNodeKind;
use crate::sftp_transfer::{
    download_open_file, is_status, sftp_error, upload_on, TransferMonitor, TransferSftp,
};
use crate::shell::ShellSftp;

/// 同时在途的读目录请求数(OpenSSH 一次最多给 100 项)。
const READDIRS_IN_FLIGHT: usize = 4;
/// 同时在途的跟随软链的 stat 请求数(`/etc/alternatives` 这类目录里全是软链)。请求很小,多发
/// 几个不碍事。
const LINK_STATS_IN_FLIGHT: usize = 64;

/// 目录里的一项,软链已经跟到底。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SftpListedEntry {
    pub name: String,
    pub is_symlink: bool,
    /// 软链是它指向的类型;跟不过去的(悬空、没权限)为 [`SftpNodeKind::Symlink`]。
    pub kind: SftpNodeKind,
    /// 字节数。服务器没报为 `None`。
    pub size: Option<u64>,
    /// 修改时间(UNIX 秒)。
    pub mtime_secs: Option<u64>,
}

#[derive(Clone)]
pub struct SftpChannel {
    sftp: TransferSftp,
    /// 会话池里的连接要占着 lease,不然会被当成闲着的回收;终端 shell 那条的寿命归终端管。
    _lease: Option<Arc<(Arc<CachedSession>, DetachedSftpLease)>>,
}

impl SftpChannel {
    /// 在终端 shell 自己那条连接上开(见 [`crate::shell::ShellSession::sftp`]),不再认证。失败都算
    /// transport 级。
    pub async fn open_on_shell(
        shell: &ShellSftp,
        request_timeout: Duration,
    ) -> Result<Self, SftpTransferError> {
        let stream = shell.open_sftp_stream(request_timeout).await?;
        Ok(Self {
            sftp: TransferSftp::paced(stream, request_timeout).await?,
            _lease: None,
        })
    }

    /// 在会话池的一条会话上开,用到丢掉为止都不会被回收。失败都算 transport 级。
    pub async fn open_on_session(
        session: Arc<CachedSession>,
        request_timeout: Duration,
    ) -> Result<Self, SftpTransferError> {
        let lease = session.detached_sftp_lease();
        let stream = session.open_sftp_stream().await?;
        Ok(Self {
            sftp: TransferSftp::paced(stream, request_timeout).await?,
            _lease: Some(Arc::new((session, lease))),
        })
    }

    /// 列一个目录,返回它规范化后的绝对路径与条目(服务器给的次序,不含 `.` / `..`)。相对路径
    /// 按服务器的初始目录(登录用户的 home)解析,`.` 就是 home。
    pub async fn list_dir(
        &self,
        path: &str,
    ) -> Result<(String, Vec<SftpListedEntry>), SftpTransferError> {
        let raw = &self.sftp.raw;
        let (canonical, opened) = futures::join!(self.canonicalize(path), raw.opendir(path));
        let dir = match opened {
            Ok(opened) => RemoteHandle::new(raw, opened.handle),
            // 多半是拿文件当目录进:说清楚,别只报一个「失败」
            Err(error) => {
                return Err(match self.stat(path).await {
                    Ok((kind, _)) if kind != SftpNodeKind::Directory => {
                        sftp_error(format!("'{path}' is not a directory"))
                    }
                    _ => request_error("opendir", path, &error),
                });
            }
        };
        let canonical = canonical?;
        let files = read_whole_dir(raw, &dir.handle)
            .await
            .map_err(|e| request_error("readdir", &canonical, &e))?;
        let base = canonical.trim_end_matches('/');
        let entries = stream::iter(files)
            .filter(|file| {
                let listed = file.filename != "." && file.filename != "..";
                async move { listed }
            })
            .map(|file| async move {
                let is_symlink = node_kind(&file.attrs) == SftpNodeKind::Symlink;
                let target = if is_symlink {
                    let target = raw.stat(format!("{base}/{}", file.filename)).await;
                    target.ok().map(|target| target.attrs)
                } else {
                    None
                };
                let attrs = target.unwrap_or(file.attrs);
                SftpListedEntry {
                    is_symlink,
                    kind: node_kind(&attrs),
                    size: attrs.size,
                    mtime_secs: attrs.mtime.map(u64::from),
                    name: file.filename,
                }
            })
            .buffered(LINK_STATS_IN_FLIGHT)
            .collect()
            .await;
        Ok((canonical, entries))
    }

    async fn canonicalize(&self, path: &str) -> Result<String, SftpTransferError> {
        let names = self.sftp.raw.realpath(path).await;
        names
            .map_err(|e| request_error("realpath", path, &e))?
            .files
            .into_iter()
            .next()
            .map(|file| file.filename)
            .ok_or_else(|| sftp_error(format!("sftp realpath '{path}' returned no path")))
    }

    /// 跟随软链,返回类型与服务器报的大小。
    pub async fn stat(&self, path: &str) -> Result<(SftpNodeKind, Option<u64>), SftpTransferError> {
        let stat = self.sftp.raw.stat(path).await;
        let attrs = stat.map_err(|e| request_error("stat", path, &e))?.attrs;
        Ok((node_kind(&attrs), attrs.size))
    }

    /// 本机文件 → 远端,口径同 [`run_sftp_upload_on_session`](crate::run_sftp_upload_on_session):
    /// 覆盖时保住目标的权限 / 属主 / 软链,写完才替换。返回写入的字节数。
    pub async fn upload(
        &self,
        local_path: &str,
        remote_path: &str,
        monitor: &TransferMonitor,
    ) -> Result<u64, SftpTransferError> {
        let sftp = self.sftp.watched_by(monitor);
        upload_on(&sftp, local_path, remote_path, self.clone()).await
    }

    /// 只读地打开远端文件取回本机,写完才替换 `local_path`。内容超过 `max_bytes` 就作罢,返回
    /// `None`。⚠️ 管道、设备之类打开就会把这条 channel 卡住,先用 [`Self::stat`] 看清是普通文件。
    pub async fn download(
        &self,
        remote_path: &str,
        local_path: &str,
        max_bytes: u64,
        monitor: &TransferMonitor,
    ) -> Result<Option<u64>, SftpTransferError> {
        let raw = &self.sftp.raw;
        let opened = raw
            .open(remote_path, OpenFlags::READ, FileAttributes::empty())
            .await
            .map_err(|e| request_error("open", remote_path, &e))?;
        let file = RemoteHandle::new(raw, opened.handle);
        let sftp = self.sftp.watched_by(monitor);
        download_open_file(
            &sftp,
            &file.handle,
            remote_path,
            local_path,
            None,
            max_bytes,
        )
        .await
    }
}

/// 把目录读到底。
async fn read_whole_dir(raw: &RawSftpSession, handle: &str) -> Result<Vec<File>, SftpError> {
    let mut files = Vec::new();
    let mut batches: FuturesOrdered<_> = (0..READDIRS_IN_FLIGHT)
        .map(|_| raw.readdir(handle))
        .collect();
    let mut finished = false;
    while let Some(batch) = batches.next().await {
        match batch {
            Ok(batch) if !batch.files.is_empty() => files.extend(batch.files),
            // 有的服务器用空的一批表示读完了
            Ok(_) => finished = true,
            Err(error) if is_status(&error, StatusCode::Eof) => finished = true,
            Err(error) => return Err(error),
        }
        // 读完了也把已经发出去的收回来:有的服务器并发处理,后到的那批里可能还有东西
        if !finished {
            batches.push_back(raw.readdir(handle));
        }
    }
    Ok(files)
}

/// 开着的远端文件 / 目录句柄,丢掉时在后台关。
struct RemoteHandle {
    raw: Arc<RawSftpSession>,
    handle: String,
}

impl RemoteHandle {
    fn new(raw: &Arc<RawSftpSession>, handle: String) -> Self {
        Self {
            raw: Arc::clone(raw),
            handle,
        }
    }
}

impl Drop for RemoteHandle {
    fn drop(&mut self) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (raw, handle) = (Arc::clone(&self.raw), std::mem::take(&mut self.handle));
        runtime.spawn(async move {
            let _ = raw.close(handle).await;
        });
    }
}

fn node_kind(attrs: &FileAttributes) -> SftpNodeKind {
    match attrs.file_type() {
        FileType::Dir => SftpNodeKind::Directory,
        FileType::File => SftpNodeKind::File,
        FileType::Symlink => SftpNodeKind::Symlink,
        FileType::Other => SftpNodeKind::Other,
    }
}

/// 分清「服务器说不行」「等不到应答」「channel 没了」:只有最后一种值得换一条重来。
fn request_error(what: &str, path: &str, error: &SftpError) -> SftpTransferError {
    let message = format!("sftp {what} '{path}' failed: {error}");
    match error {
        SftpError::Status(_) | SftpError::Limited(_) => SftpTransferError::Sftp(message),
        SftpError::Timeout => SftpTransferError::TimedOut(message),
        _ => SftpTransferError::Transport(message),
    }
}
