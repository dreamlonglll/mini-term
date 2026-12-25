//! 终端 SSH 文件面板的服务(`mt_remote::TerminalFiles`)对着进程内假 sshd 跑:列目录、上传、同名
//! 冲突、下载、只读预览,全在终端 shell 那一条连接上。
//!
//! 只连 127.0.0.1 上本测试自己起的服务器;known_hosts 是测试自己的临时文件,绝不碰真实的 `~/.ssh`。
//! 文件系统在内存里,**每一个会改远端的请求都记账**(`Fs::changes`)—— 「预览不动远端」由它作证。

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll};
use std::time::Duration;

use mt_config::SshConnection;
use mt_remote::{
    FileConflictStrategy, RemoteFileKind, RemoteFileListing, RemotePreview, ShellSession,
    TerminalFiles, TransferControl,
};
use mt_ssh::russh;
use mt_ssh::{ShellConfig, ShellRequest, SshClientEnv};
use russh::keys::PrivateKey;
use russh::server::{self, Auth, Msg, Session};
use russh::{Channel, ChannelId, Pty};
use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, Status, StatusCode, Version,
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpListener;
use tokio::sync::{RwLock, watch};

const HOME: &str = "/home/u";
const MTIME: u32 = 1_700_000_000;

// ─── 内存文件系统 ─────────────────────────────────────────────

#[derive(Clone, PartialEq)]
enum Kind {
    Dir,
    File(Vec<u8>),
    Link(String),
}

struct Node {
    kind: Kind,
    mode: u32,
    mtime: u32,
}

impl Node {
    fn attrs(&self) -> FileAttributes {
        let (kind, size) = match &self.kind {
            Kind::Dir => (0o040_000, 0),
            Kind::File(data) => (0o100_000, data.len()),
            Kind::Link(target) => (0o120_000, target.len()),
        };
        let mut attrs = FileAttributes::empty();
        attrs.size = Some(size as u64);
        attrs.permissions = Some(kind | self.mode);
        attrs.mtime = Some(self.mtime);
        attrs.atime = Some(self.mtime);
        attrs
    }
}

#[derive(Default)]
struct Fs {
    nodes: BTreeMap<String, Node>,
    /// 改了远端的请求,一条一句。
    changes: Vec<String>,
}

fn parent_of(path: &str) -> String {
    match path.rsplit_once('/') {
        Some(("", _)) | None => "/".into(),
        Some((parent, _)) => parent.into(),
    }
}

fn join(dir: &str, name: &str) -> String {
    format!("{}/{name}", dir.trim_end_matches('/'))
}

impl Fs {
    fn put(&mut self, path: &str, kind: Kind, mode: u32) {
        if path != "/" && !self.nodes.contains_key(&parent_of(path)) {
            self.put(&parent_of(path), Kind::Dir, 0o755);
        }
        let node = Node {
            kind,
            mode,
            mtime: MTIME,
        };
        self.nodes.insert(path.into(), node);
    }

    /// 规范化 + 跟随软链(末段跟不跟由 `follow` 定)。中间目录要在,末段不在也给出路径。
    fn resolve(&self, path: &str, follow: bool) -> Result<String, StatusCode> {
        let mut pending: Vec<String> = path.split('/').rev().map(str::to_string).collect();
        let mut current = if path.starts_with('/') { "/" } else { HOME }.to_string();
        for _ in 0..64 {
            let Some(part) = pending.pop() else {
                return Ok(current);
            };
            match part.as_str() {
                "" | "." => continue,
                ".." => {
                    current = parent_of(&current);
                    continue;
                }
                _ => {}
            }
            let next = join(&current, &part);
            match self.nodes.get(&next).map(|node| &node.kind) {
                Some(Kind::Link(target)) if follow || !pending.is_empty() => {
                    if target.starts_with('/') {
                        current = "/".into();
                    }
                    pending.extend(target.split('/').rev().map(str::to_string));
                }
                Some(_) => current = next,
                None if pending.iter().all(|p| p.is_empty()) => return Ok(next),
                None => return Err(StatusCode::NoSuchFile),
            }
        }
        Err(StatusCode::Failure)
    }

    fn node(&self, path: &str, follow: bool) -> Result<&Node, StatusCode> {
        let path = self.resolve(path, follow)?;
        self.nodes.get(&path).ok_or(StatusCode::NoSuchFile)
    }

    fn text(&self, path: &str) -> String {
        match &self.node(path, true).expect(path).kind {
            Kind::File(data) => String::from_utf8(data.clone()).unwrap(),
            _ => panic!("{path} 不是文件"),
        }
    }
}

// ─── SFTP 子系统 ──────────────────────────────────────────────

struct Sftp {
    fs: Arc<Mutex<Fs>>,
    gate: Arc<RwLock<()>>,
    files: HashMap<String, String>,
    dirs: HashMap<String, Option<Vec<File>>>,
    next: usize,
}

impl Sftp {
    fn fs(&self) -> MutexGuard<'_, Fs> {
        self.fs.lock().unwrap()
    }

    fn handle(&mut self) -> String {
        self.next += 1;
        self.next.to_string()
    }

    fn path_of(&self, handle: &str) -> Result<String, StatusCode> {
        self.files.get(handle).cloned().ok_or(StatusCode::Failure)
    }

    /// 名字带 `big` 的文件,测试占着闸门时读写都卡在这里。
    async fn pass_gate(&self, path: &str) {
        if path.contains("big") {
            drop(self.gate.read().await);
        }
    }

    fn apply(&self, path: &str, attrs: &FileAttributes) -> Result<(), StatusCode> {
        let mut fs = self.fs();
        fs.changes.push(format!("setstat {path}"));
        let node = fs.nodes.get_mut(path).ok_or(StatusCode::NoSuchFile)?;
        if let Some(mode) = attrs.permissions {
            node.mode = mode & 0o7777;
        }
        if let Some(mtime) = attrs.mtime {
            node.mtime = mtime;
        }
        Ok(())
    }
}

fn ok(id: u32) -> Status {
    Status {
        id,
        status_code: StatusCode::Ok,
        error_message: "Ok".into(),
        language_tag: "en-US".into(),
    }
}

impl russh_sftp::server::Handler for Sftp {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    async fn init(
        &mut self,
        _version: u32,
        _extensions: HashMap<String, String>,
    ) -> Result<Version, Self::Error> {
        Ok(Version::new())
    }

    async fn open(
        &mut self,
        id: u32,
        filename: String,
        flags: OpenFlags,
        attrs: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        let path = {
            let mut fs = self.fs();
            let path = fs.resolve(&filename, true)?;
            if flags.contains(OpenFlags::WRITE) {
                fs.changes.push(format!("write {path}"));
            }
            match fs.nodes.get(&path).map(|node| &node.kind) {
                Some(Kind::File(_)) if flags.contains(OpenFlags::EXCLUDE) => {
                    return Err(StatusCode::Failure);
                }
                Some(Kind::File(_)) => {
                    if flags.contains(OpenFlags::TRUNCATE) {
                        fs.nodes.get_mut(&path).unwrap().kind = Kind::File(Vec::new());
                    }
                }
                Some(_) => return Err(StatusCode::Failure),
                None if flags.contains(OpenFlags::CREATE) => {
                    let mode = attrs.permissions.map_or(0o644, |mode| mode & 0o7777);
                    fs.put(&path, Kind::File(Vec::new()), mode);
                }
                None => return Err(StatusCode::NoSuchFile),
            }
            path
        };
        let handle = self.handle();
        self.files.insert(handle.clone(), path);
        Ok(Handle { id, handle })
    }

    async fn close(&mut self, id: u32, handle: String) -> Result<Status, Self::Error> {
        if self.files.remove(&handle).is_none() && self.dirs.remove(&handle).is_none() {
            return Err(StatusCode::Failure);
        }
        Ok(ok(id))
    }

    async fn read(
        &mut self,
        id: u32,
        handle: String,
        offset: u64,
        len: u32,
    ) -> Result<Data, Self::Error> {
        let path = self.path_of(&handle)?;
        self.pass_gate(&path).await;
        let fs = self.fs();
        let Kind::File(data) = &fs.nodes.get(&path).ok_or(StatusCode::NoSuchFile)?.kind else {
            return Err(StatusCode::Failure);
        };
        let from = (offset as usize).min(data.len());
        let to = (from + len as usize).min(data.len());
        if from == to {
            return Err(StatusCode::Eof);
        }
        let data = data[from..to].to_vec();
        Ok(Data { id, data })
    }

    async fn write(
        &mut self,
        id: u32,
        handle: String,
        offset: u64,
        data: Vec<u8>,
    ) -> Result<Status, Self::Error> {
        let path = self.path_of(&handle)?;
        self.pass_gate(&path).await;
        let mut fs = self.fs();
        let Some(Node {
            kind: Kind::File(content),
            ..
        }) = fs.nodes.get_mut(&path)
        else {
            return Err(StatusCode::Failure);
        };
        let end = offset as usize + data.len();
        content.resize(content.len().max(end), 0);
        content[offset as usize..end].copy_from_slice(&data);
        Ok(ok(id))
    }

    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        let attrs = self.fs().node(&path, false)?.attrs();
        Ok(Attrs { id, attrs })
    }

    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        let attrs = self.fs().node(&path, true)?.attrs();
        Ok(Attrs { id, attrs })
    }

    async fn fstat(&mut self, id: u32, handle: String) -> Result<Attrs, Self::Error> {
        let path = self.path_of(&handle)?;
        let attrs = self.fs().node(&path, false)?.attrs();
        Ok(Attrs { id, attrs })
    }

    async fn setstat(
        &mut self,
        id: u32,
        path: String,
        attrs: FileAttributes,
    ) -> Result<Status, Self::Error> {
        let path = self.fs().resolve(&path, true)?;
        self.apply(&path, &attrs)?;
        Ok(ok(id))
    }

    async fn fsetstat(
        &mut self,
        id: u32,
        handle: String,
        attrs: FileAttributes,
    ) -> Result<Status, Self::Error> {
        self.apply(&self.path_of(&handle)?, &attrs)?;
        Ok(ok(id))
    }

    async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, Self::Error> {
        let files = {
            let fs = self.fs();
            let dir = fs.resolve(&path, true)?;
            if fs.nodes.get(&dir).ok_or(StatusCode::NoSuchFile)?.kind != Kind::Dir {
                return Err(StatusCode::Failure);
            }
            fs.nodes
                .iter()
                .filter(|(path, _)| *path != "/" && parent_of(path) == dir)
                .map(|(path, node)| File::new(path.rsplit('/').next().unwrap(), node.attrs()))
                .collect()
        };
        let handle = self.handle();
        self.dirs.insert(handle.clone(), Some(files));
        Ok(Handle { id, handle })
    }

    async fn readdir(&mut self, id: u32, handle: String) -> Result<Name, Self::Error> {
        let dir = self.dirs.get_mut(&handle).ok_or(StatusCode::Failure)?;
        let files = dir.take().ok_or(StatusCode::Eof)?;
        Ok(Name { id, files })
    }

    async fn remove(&mut self, id: u32, filename: String) -> Result<Status, Self::Error> {
        let mut fs = self.fs();
        let path = fs.resolve(&filename, false)?;
        fs.changes.push(format!("remove {path}"));
        fs.nodes.remove(&path).ok_or(StatusCode::NoSuchFile)?;
        Ok(ok(id))
    }

    async fn mkdir(
        &mut self,
        id: u32,
        path: String,
        _attrs: FileAttributes,
    ) -> Result<Status, Self::Error> {
        let mut fs = self.fs();
        let path = fs.resolve(&path, true)?;
        if fs.nodes.contains_key(&path) {
            return Err(StatusCode::Failure);
        }
        fs.changes.push(format!("mkdir {path}"));
        fs.put(&path, Kind::Dir, 0o755);
        Ok(ok(id))
    }

    async fn realpath(&mut self, id: u32, path: String) -> Result<Name, Self::Error> {
        let path = self.fs().resolve(&path, true)?;
        Ok(Name {
            id,
            files: vec![File::dummy(path)],
        })
    }

    async fn rename(&mut self, id: u32, old: String, new: String) -> Result<Status, Self::Error> {
        let mut fs = self.fs();
        let (from, to) = (fs.resolve(&old, false)?, fs.resolve(&new, false)?);
        // 标准 SFTP rename 不覆盖已存在的目标
        if fs.nodes.contains_key(&to) {
            return Err(StatusCode::Failure);
        }
        fs.changes.push(format!("rename {from} -> {to}"));
        let inside = format!("{from}/");
        let moved: Vec<String> = fs
            .nodes
            .keys()
            .filter(|path| **path == from || path.starts_with(&inside))
            .cloned()
            .collect();
        if moved.is_empty() {
            return Err(StatusCode::NoSuchFile);
        }
        for path in moved {
            let node = fs.nodes.remove(&path).unwrap();
            fs.nodes
                .insert(format!("{to}{}", &path[from.len()..]), node);
        }
        Ok(ok(id))
    }
}

// ─── SSH 服务器 ───────────────────────────────────────────────

/// 服务器随时能自己关掉的 SFTP channel(终端照旧)。
struct Severable<S> {
    stream: S,
    severed: Pin<Box<dyn Future<Output = ()> + Send>>,
}

impl<S: AsyncRead + Unpin> AsyncRead for Severable<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        if self.severed.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Severable<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

struct Ssh {
    fs: Arc<Mutex<Fs>>,
    gate: Arc<RwLock<()>>,
    /// 每加一,此前开的 SFTP channel 全关掉。
    severed: watch::Receiver<usize>,
    channels: HashMap<ChannelId, Channel<Msg>>,
}

impl server::Handler for Ssh {
    type Error = russh::Error;

    async fn auth_password(&mut self, _user: &str, _password: &str) -> Result<Auth, Self::Error> {
        Ok(Auth::Accept)
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _term: &str,
        _cols: u32,
        _rows: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)
    }

    async fn subsystem_request(
        &mut self,
        id: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        assert_eq!(name, "sftp");
        let channel = self.channels.remove(&id).unwrap();
        session.channel_success(id)?;
        let sftp = Sftp {
            fs: self.fs.clone(),
            gate: self.gate.clone(),
            files: HashMap::new(),
            dirs: HashMap::new(),
            next: 0,
        };
        let mut severed = self.severed.clone();
        severed.mark_unchanged();
        let stream = Severable {
            stream: channel.into_stream(),
            severed: Box::pin(async move {
                if severed.changed().await.is_err() {
                    std::future::pending().await
                }
            }),
        };
        tokio::spawn(russh_sftp::server::run(stream, sftp));
        Ok(())
    }
}

/// 假服务器 + 一条开着 shell 的终端连接 + 本机临时目录。
struct Rig {
    fs: Arc<Mutex<Fs>>,
    gate: Arc<RwLock<()>>,
    severed: watch::Sender<usize>,
    connections: Arc<AtomicUsize>,
    shell: Option<ShellSession>,
    files: TerminalFiles,
    local: PathBuf,
}

impl Rig {
    async fn start(name: &str) -> Self {
        let fs = Arc::new(Mutex::new(Fs::default()));
        fs.lock().unwrap().put(HOME, Kind::Dir, 0o755);
        let connections = Arc::new(AtomicUsize::new(0));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let key = PrivateKey::from(russh::keys::ssh_key::private::Ed25519Keypair::from_seed(
            &[7; 32],
        ));
        let config = Arc::new(server::Config {
            keys: vec![key],
            ..Default::default()
        });
        let gate = Arc::new(RwLock::new(()));
        let (severed, severed_rx) = watch::channel(0);
        let (served, counted, gated) = (fs.clone(), connections.clone(), gate.clone());
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                counted.fetch_add(1, Ordering::SeqCst);
                let handler = Ssh {
                    fs: served.clone(),
                    gate: gated.clone(),
                    severed: severed_rx.clone(),
                    channels: HashMap::new(),
                };
                let config = config.clone();
                tokio::spawn(async move {
                    if let Ok(session) = server::run_stream(config, socket, handler).await {
                        let _ = session.await;
                    }
                });
            }
        });

        let local = std::env::temp_dir().join(format!(
            "mt-remote-terminal-files-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&local);
        std::fs::create_dir_all(&local).unwrap();
        let conn = SshConnection {
            id: "t".into(),
            name: "t".into(),
            host: "127.0.0.1".into(),
            port,
            user: "u".into(),
            password: Some("pw".into()),
            identity_file: None,
            group: None,
            use_system_ssh: false,
            extra: Default::default(),
        };
        let request = ShellRequest {
            term: "xterm-256color".into(),
            cols: 80,
            rows: 24,
            command: None,
            env: Vec::new(),
        };
        let (prompts, mut asked) = tokio::sync::mpsc::unbounded_channel();
        // 首见主机的提示:答「信任」
        tokio::spawn(async move {
            while let Some(prompt) = asked.recv().await {
                if let mt_ssh::ShellPrompt::ReadLine { reply, .. } = prompt {
                    let _ = reply.send(Some("yes".into()));
                }
            }
        });
        let env = SshClientEnv::isolated(local.join("known_hosts"));
        let shell_config = ShellConfig::default();
        let opening = mt_ssh::open_shell(
            &conn,
            &env,
            &shell_config,
            request,
            prompts,
            |_: &[u8]| {},
            |_| {},
        );
        let shell = tokio::time::timeout(Duration::from_secs(20), opening)
            .await
            .unwrap()
            .unwrap();
        let files = TerminalFiles::on_shell(conn, &shell);
        Self {
            fs,
            gate,
            severed,
            connections,
            shell: Some(shell),
            files,
            local,
        }
    }

    fn fs(&self) -> MutexGuard<'_, Fs> {
        self.fs.lock().unwrap()
    }

    async fn list(&self, base: &str, path: &str) -> RemoteFileListing {
        soon(self.files.list(base, path)).await.unwrap()
    }

    /// 本机下载目录(建好的)。
    fn out(&self) -> PathBuf {
        let out = self.local.join("out");
        std::fs::create_dir_all(&out).unwrap();
        out
    }
}

/// 等一个操作的结果,不许挂住。
async fn soon<T>(op: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), op)
        .await
        .expect("不许挂住")
}

/// 等到传到了 `file` 这个文件。
async fn reached(control: &TransferControl, file: &str) {
    soon(async {
        while control.file() != file {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.local);
    }
}

fn write(path: &Path, text: &str) -> PathBuf {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
    path.to_path_buf()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 列目录_目录在前_软链按目标算_全程只有终端那一条连接() {
    let rig = Rig::start("list").await;
    {
        let mut fs = rig.fs();
        fs.put(
            "/home/u/app10.log",
            Kind::File(b"0123456789".to_vec()),
            0o600,
        );
        fs.put("/home/u/app9.log", Kind::File(b"x".to_vec()), 0o644);
        fs.put("/home/u/.env", Kind::File(b"A=1".to_vec()), 0o600);
        fs.put("/home/u/www", Kind::Dir, 0o755);
        fs.put("/home/u/current", Kind::Link("www".into()), 0o777);
        fs.put("/home/u/last.log", Kind::Link("app10.log".into()), 0o777);
        fs.put("/home/u/broken", Kind::Link("/nowhere/x".into()), 0o777);
    }
    let home = rig.list("", "").await;
    assert_eq!(home.path, "/home/u");
    assert_eq!(home.parent.as_deref(), Some("/home"));
    let rows: Vec<_> = home
        .entries
        .iter()
        .map(|e| (e.name.as_str(), e.kind, e.is_symlink, e.size))
        .collect();
    use RemoteFileKind::{Directory, File, Other};
    assert_eq!(
        rows,
        [
            ("current", Directory, true, None),
            ("www", Directory, false, None),
            (".env", File, false, Some(3)),
            ("app9.log", File, false, Some(1)),
            ("app10.log", File, false, Some(10)),
            ("broken", Other, true, None),
            ("last.log", File, true, Some(10)),
        ]
    );
    assert_eq!(home.entries[2].mtime_secs, Some(u64::from(MTIME)));

    // 相对路径按当前目录;根没有上一级
    assert_eq!(rig.list("/home/u", "www/../www").await.path, "/home/u/www");
    let root = rig.list("/home", "/").await;
    assert_eq!((root.path.as_str(), root.parent), ("/", None));

    assert_eq!(rig.list("/", "~/www").await.path, "/home/u/www");

    let missing = soon(rig.files.list("/home/u", "nope")).await;
    assert!(missing.is_err());
    let file = soon(rig.files.list("/home/u", ".env")).await;
    assert!(file.is_err(), "文件不能当目录进");

    assert_eq!(rig.connections.load(Ordering::SeqCst), 1, "没有第二次登录");
    assert!(rig.fs().changes.is_empty(), "看目录不改任何东西");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 上传文件与文件夹_同名的按选择处理_覆盖保住权限() {
    let rig = Rig::start("upload").await;
    rig.fs()
        .put("/srv/run.sh", Kind::File(b"old".to_vec()), 0o750);
    let script = write(&rig.local.join("in/run.sh"), "new script");
    write(&rig.local.join("in/site/index.html"), "<p>hi</p>");
    write(&rig.local.join("in/site/css/a.css"), "p{}");
    let paths = vec![script, rig.local.join("in/site")];

    let conflicts = soon(rig.files.upload_conflicts("/srv", &paths)).await;
    assert_eq!(conflicts.unwrap(), ["run.sh"]);

    let control = TransferControl::default();
    let overwrite = FileConflictStrategy::Overwrite;
    let summary = soon(rig.files.upload("/srv", &paths, overwrite, &control)).await;
    let summary = summary.unwrap();
    assert_eq!((summary.failed, summary.skipped), (0, 0), "{summary:?}");
    assert_eq!(control.bytes(), summary.bytes);
    soon(async {
        while control.total().is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert_eq!(control.total(), Some(control.bytes()));
    {
        let fs = rig.fs();
        assert_eq!(fs.text("/srv/run.sh"), "new script");
        assert_eq!(fs.node("/srv/run.sh", true).unwrap().mode, 0o750);
        assert_eq!(fs.text("/srv/site/index.html"), "<p>hi</p>");
        assert_eq!(fs.text("/srv/site/css/a.css"), "p{}");
        let leftovers: Vec<_> = fs
            .nodes
            .keys()
            .filter(|path| parent_of(path) == "/srv")
            .collect();
        assert_eq!(leftovers, ["/srv/run.sh", "/srv/site"], "没留下临时文件");
    }

    let control = TransferControl::default();
    let skip = FileConflictStrategy::Skip;
    let summary = soon(rig.files.upload("/srv", &paths[..1], skip, &control)).await;
    let summary = summary.unwrap();
    assert_eq!((summary.completed, summary.skipped), (0, 1));
    assert_eq!(rig.connections.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 下载文件夹与软链_不动远端() {
    let rig = Rig::start("download").await;
    let big: Vec<u8> = (0..700_000u32).map(|i| i as u8).collect();
    {
        let mut fs = rig.fs();
        fs.put("/data/big.bin", Kind::File(big.clone()), 0o600);
        fs.put("/data/dir/a.txt", Kind::File(b"a".to_vec()), 0o644);
        fs.put("/data/latest", Kind::Link("big.bin".into()), 0o777);
    }
    let out = rig.out();
    let control = TransferControl::default();
    let download = rig.files.download(
        &["/data/dir".into(), "/data/latest".into()],
        &out,
        FileConflictStrategy::KeepBoth,
        &control,
    );
    let summary = soon(download).await.unwrap();
    assert_eq!(summary.failed, 0, "{summary:?}");
    assert_eq!(control.bytes(), summary.bytes);
    assert_eq!(std::fs::read(out.join("dir/a.txt")).unwrap(), b"a");
    // 直接选中的软链:内容是目标的,名字是链接自己的
    assert!(std::fs::read(out.join("latest")).unwrap() == big);
    assert!(rig.fs().changes.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 预览只读地取一份_远端一个字节都不写() {
    let rig = Rig::start("preview").await;
    let big = vec![b'x'; 600_000];
    {
        let mut fs = rig.fs();
        fs.put("/etc/app.conf", Kind::File(b"port=1".to_vec()), 0o400);
        fs.put("/etc/link.conf", Kind::Link("app.conf".into()), 0o777);
        fs.put("/etc/big.log", Kind::File(big.clone()), 0o640);
    }
    let local = rig.local.join("copy");
    let fetch = async |remote: &str, limit: u64| {
        let control = TransferControl::default();
        let fetched = soon(rig.files.fetch_preview(remote, &local, limit, &control)).await?;
        Ok::<_, String>((fetched, std::fs::read(&local).unwrap_or_default()))
    };
    // 软链跟到目标
    let (fetched, content) = fetch("/etc/link.conf", 1024).await.unwrap();
    assert_eq!(fetched, RemotePreview::Saved { bytes: 6 });
    assert_eq!(content, b"port=1");
    let (fetched, content) = fetch("/etc/big.log", 1024 * 1024).await.unwrap();
    assert_eq!(fetched, RemotePreview::Saved { bytes: 600_000 });
    assert!(content == big, "重取把上一份整个换掉");
    let (fetched, _) = fetch("/etc/big.log", 1024).await.unwrap();
    assert_eq!(
        fetched,
        RemotePreview::TooLarge {
            size: Some(600_000)
        }
    );
    assert!(fetch("/etc", 1024).await.is_err(), "目录没法预览");

    let fs = rig.fs();
    assert!(fs.changes.is_empty(), "{:?}", fs.changes);
    let node = fs.node("/etc/app.conf", true).unwrap();
    assert_eq!((node.mode, node.mtime), (0o400, MTIME));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 上传中途叫停_传完的留着_半截的清掉() {
    let rig = Rig::start("cancel-upload").await;
    rig.fs().put("/srv", Kind::Dir, 0o755);
    let big = "x".repeat(100_000);
    let paths = [("a.txt", "a"), ("big.bin", big.as_str()), ("z.txt", "z")]
        .map(|(name, text)| write(&rig.local.join("in").join(name), text));
    let held = rig.gate.clone().write_owned().await;
    let control = TransferControl::default();
    let keep_both = FileConflictStrategy::KeepBoth;
    let upload = rig.files.upload("/srv", &paths, keep_both, &control);
    let upload = tokio::spawn(upload);
    reached(&control, "big.bin").await;
    control.cancel();
    drop(held);
    let summary = soon(upload).await.unwrap().unwrap();
    assert_eq!((summary.completed, summary.failed), (1, 0), "{summary:?}");
    assert!(summary.warnings.is_empty(), "{summary:?}");
    let fs = rig.fs();
    let left: Vec<_> = fs
        .nodes
        .keys()
        .filter(|path| parent_of(path) == "/srv")
        .collect();
    assert_eq!(left, ["/srv/a.txt"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 下载文件夹中途叫停或断开_本机不留半截() {
    let mut rig = Rig::start("stop-download").await;
    {
        let mut fs = rig.fs();
        fs.put("/data/dir/a.txt", Kind::File(b"a".to_vec()), 0o644);
        fs.put("/data/dir/big.bin", Kind::File(vec![1; 200_000]), 0o644);
    }
    let out = rig.out();
    let _held = rig.gate.clone().write_owned().await;
    let start = |control: &TransferControl| {
        tokio::spawn(rig.files.download(
            &["/data/dir".into()],
            &out,
            FileConflictStrategy::KeepBoth,
            control,
        ))
    };

    // 服务器一直不应答也能当场停下
    let control = TransferControl::default();
    let download = start(&control);
    reached(&control, "big.bin").await;
    assert_eq!(names_in(&out).len(), 1, "还在暂存目录里");
    control.cancel();
    let summary = soon(download).await.unwrap().unwrap();
    assert_eq!((summary.completed, summary.failed), (0, 0), "{summary:?}");
    assert!(names_in(&out).is_empty());

    let control = TransferControl::default();
    let download = start(&control);
    reached(&control, "big.bin").await;
    drop(rig.shell.take());
    let error = soon(download).await.unwrap().unwrap_err();
    assert!(error.contains("已经断开"), "{error}");
    assert!(names_in(&out).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 浏览用的_channel_被服务器关了_换一条接着用() {
    let rig = Rig::start("severed").await;
    rig.list("", "").await;
    rig.severed.send_modify(|times| *times += 1);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(rig.list("", "").await.path, HOME);
    assert_eq!(rig.connections.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 终端会话结束后一律报错() {
    let mut rig = Rig::start("ended").await;
    rig.list("", "").await;
    drop(rig.shell.take());
    let listed = soon(rig.files.list("", "/")).await;
    assert!(listed.is_err(), "终端断了,文件服务不许另起一条连接接着用");
    assert_eq!(rig.connections.load(Ordering::SeqCst), 1);
}
