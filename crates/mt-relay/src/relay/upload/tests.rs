//! 附件上传的单测:分块重组、坏块作废、取消 / 闲置 / 断线 / pane 消失的回收、
//! 指令带附件的写入顺序与整体校验、宿主延后回执、文件名清洗与回流改标。

use super::*;

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use mt_relay_protocol::{MirrorMessage, PROTOCOL_VERSION, RelayToDesktop};
use tokio_tungstenite::tungstenite::Message;

use crate::host::{AiLauncher, HookSessionId, NoopRelayHost, RelayEvents, RelayHost, RelayProject};
use crate::relay::{
    Attempt, DesktopIdentity, MobileRelayStatusPayload, RelabelScope, RenamePanePayload,
    StartSessionPayload, SyncPane, SyncProject, connect_once, handle_mobile_command,
};

// ── 测试宿主与夹具 ──

/// 记下每一次 PTY 写入;`bracketed` 模拟终端里的 agent 开没开 bracketed paste。
#[derive(Default)]
struct PtyHost {
    writes: Mutex<Vec<(u32, String)>>,
    bracketed: Mutex<bool>,
}

impl RelayHost for PtyHost {
    fn launchers(&self) -> Vec<AiLauncher> {
        Vec::new()
    }
    fn project(&self, _project_id: &str) -> Option<RelayProject> {
        None
    }
    fn write_pty(&self, pty_id: u32, data: String) -> Result<(), String> {
        self.writes.lock().push((pty_id, data));
        Ok(())
    }
    fn bracketed_paste(&self, _pty_id: u32) -> bool {
        *self.bracketed.lock()
    }
    fn hook_session(&self, _pty_id: u32) -> Option<HookSessionId> {
        None
    }
    fn ai_session_agent(&self, _pty_id: u32) -> Option<String> {
        None
    }
    fn ai_session_started_at(&self, _pty_id: u32) -> Option<SystemTime> {
        None
    }
}

/// 「附件收齐」交给测试手动回执的宿主(模拟 mt-app 回主线程 / SSH 上传)。
#[derive(Default)]
struct DeferEvents {
    received: Mutex<Vec<UploadReceivedPayload>>,
}

impl RelayEvents for DeferEvents {
    fn status_changed(&self, _status: MobileRelayStatusPayload) {}
    fn pairing_code(&self, _code: String) {}
    fn rename_pane(&self, _payload: RenamePanePayload) {}
    fn start_session(&self, _payload: StartSessionPayload) {}
    fn upload_received(&self, payload: UploadReceivedPayload) -> UploadLanding {
        self.received.lock().push(payload);
        UploadLanding::Deferred
    }
}

/// 每个用例一个独立落盘目录(并行跑的用例互不相扰)。
fn unique_dir() -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "mt-relay-upload-{}-{nanos}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ))
}

fn sync_project(panes: &[(&str, u32)]) -> SyncProject {
    SyncProject {
        project_id: "p1".into(),
        name: "demo".into(),
        path: r"D:\demo".into(),
        ssh_connection_id: None,
        group_path: vec![],
        panes: panes
            .iter()
            .map(|(pane_id, pty)| SyncPane {
                pane_id: (*pane_id).into(),
                title: "Claude".into(),
                status: "ai-idle".into(),
                pty_id: Some(*pty),
                needs_attention: false,
                done_seq: 0,
                session_kind: None,
                driver: None,
            })
            .collect(),
    }
}

type Ack = (String, bool, u32, Option<UploadFailReason>);

/// 接上真运行时的 manager:pane-1 → PTY 7、pane-2 → PTY 8 在活跃集合里,
/// 出站通道接到测试手里收确认与回执。
struct Fx {
    /// `Option` 只为在 drop 时先关运行时(接收任务手里的半截文件句柄随之关掉)再删目录
    rt: Option<tokio::runtime::Runtime>,
    manager: Arc<MobileRelayManager>,
    host: Arc<PtyHost>,
    outbound: mpsc::UnboundedReceiver<DesktopToRelay>,
    dir: PathBuf,
}

impl Fx {
    fn new() -> Self {
        Self::build(
            Arc::new(NoopRelayHost),
            Duration::from_secs(30),
            Duration::from_millis(1),
        )
    }

    fn build(events: Arc<dyn RelayEvents>, idle: Duration, submit_delay: Duration) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let host = Arc::new(PtyHost::default());
        let mut manager =
            MobileRelayManager::with_runtime(host.clone(), events, rt.handle().clone());
        manager.submit_delay = submit_delay;
        manager.uploads.idle_timeout = idle;
        let dir = unique_dir();
        manager.set_upload_dir(dir.clone());
        let (tx, outbound) = mpsc::unbounded_channel();
        *manager.outbound.lock() = Some(tx);
        let manager = Arc::new(manager);
        manager.update_sessions(vec![sync_project(&[("pane-1", 7), ("pane-2", 8)])]);
        let mut fx = Self {
            rt: Some(rt),
            manager,
            host,
            outbound,
            dir,
        };
        fx.drain();
        fx
    }

    fn rt(&self) -> &tokio::runtime::Runtime {
        self.rt.as_ref().expect("运行时只在 drop 时关")
    }

    /// 丢掉出站通道里已有的消息(结构增量之类)。
    fn drain(&mut self) {
        while self.outbound.try_recv().is_ok() {}
    }

    fn begin(&self, id: &str, pane: &str, name: &str, size: u64) {
        handle_upload_begin(&self.manager, id.into(), pane.into(), name.into(), size);
    }

    fn chunk(&self, id: &str, seq: u32, bytes: &[u8]) {
        let data = base64::engine::general_purpose::STANDARD.encode(bytes);
        self.chunk_raw(id, seq, &data);
    }

    fn chunk_raw(&self, id: &str, seq: u32, data: &str) {
        handle_upload_chunk(&self.manager, id.into(), seq, data.into());
    }

    fn cancel(&self, id: &str) {
        handle_upload_cancel(&self.manager, id.into());
    }

    fn command(&self, pane: &str, command_id: &str, text: &str, attachments: &[&str]) {
        handle_mobile_command(
            &self.manager,
            pane.into(),
            command_id.into(),
            text.into(),
            attachments.iter().map(|s| s.to_string()).collect(),
        );
    }

    /// 下一条出站消息(跳过结构增量;超时即失败)。
    fn next(&mut self) -> DesktopToRelay {
        let outbound = &mut self.outbound;
        let rt = self.rt.as_ref().expect("运行时只在 drop 时关");
        rt.block_on(async move {
            loop {
                let msg = tokio::time::timeout(Duration::from_secs(5), outbound.recv())
                    .await
                    .expect("等出站消息超时")
                    .expect("出站通道已关");
                if !matches!(msg, DesktopToRelay::SessionsDelta { .. }) {
                    return msg;
                }
            }
        })
    }

    /// 这段时间里没有任何出站消息。
    fn assert_quiet(&mut self, wait: Duration) {
        let outbound = &mut self.outbound;
        let rt = self.rt.as_ref().expect("运行时只在 drop 时关");
        let got = rt.block_on(async move { tokio::time::timeout(wait, outbound.recv()).await });
        assert!(got.is_err(), "不该再有出站消息: {got:?}");
    }

    fn ack(&mut self) -> Ack {
        match self.next() {
            DesktopToRelay::UploadAck {
                upload_id,
                ok,
                next_seq,
                reason,
            } => (upload_id, ok, next_seq, reason),
            other => panic!("期待 UploadAck,收到 {other:?}"),
        }
    }

    fn expect_ack(&mut self, id: &str, next_seq: u32) {
        assert_eq!(self.ack(), (id.to_string(), true, next_seq, None));
    }

    fn expect_reject(&mut self, id: &str, reason: UploadFailReason) {
        let (upload_id, ok, _, got) = self.ack();
        assert_eq!((upload_id.as_str(), ok, got), (id, false, Some(reason)));
    }

    /// (upload_id, ok, reason, detail)
    fn result(&mut self) -> (String, bool, Option<UploadFailReason>, Option<String>) {
        match self.next() {
            DesktopToRelay::UploadResult {
                upload_id,
                ok,
                reason,
                detail,
            } => (upload_id, ok, reason, detail),
            other => panic!("期待 UploadResult,收到 {other:?}"),
        }
    }

    fn receipt(&mut self) -> (String, bool, Option<CommandFailReason>) {
        match self.next() {
            DesktopToRelay::CommandReceipt {
                command_id,
                ok,
                reason,
                ..
            } => (command_id, ok, reason),
            other => panic!("期待 CommandReceipt,收到 {other:?}"),
        }
    }

    /// 整份传完:begin → 逐块(停等)→ 字节收齐 → UploadResult ok。返回本机定名文件路径。
    fn upload(&mut self, id: &str, pane: &str, name: &str, bytes: &[u8]) -> PathBuf {
        self.begin(id, pane, name, bytes.len() as u64);
        self.expect_ack(id, 0);
        for (seq, chunk) in bytes.chunks(UPLOAD_CHUNK_BYTES).enumerate() {
            let seq = seq as u32;
            self.chunk(id, seq, chunk);
            self.expect_ack(id, seq + 1);
        }
        assert_eq!(self.result(), (id.to_string(), true, None, None));
        self.ready_path(id).expect("应已就绪")
    }

    /// 就绪登记的本机文件(`None` = 未就绪,或本机不留)。
    fn ready_path(&self, id: &str) -> Option<PathBuf> {
        match self.manager.uploads.map.lock().get(id).map(|u| &u.stage) {
            Some(Stage::Ready { path, .. }) => path.clone(),
            _ => None,
        }
    }

    fn insert_text(&self, id: &str) -> String {
        match self.manager.uploads.map.lock().get(id).map(|u| &u.stage) {
            Some(Stage::Ready { insert_text, .. }) => insert_text.clone(),
            _ => panic!("{id} 未就绪"),
        }
    }

    fn used(&self, id: &str) -> bool {
        matches!(
            self.manager.uploads.map.lock().get(id).map(|u| &u.stage),
            Some(Stage::Ready { used: true, .. })
        )
    }

    fn registered(&self, id: &str) -> bool {
        self.manager.uploads.map.lock().contains_key(id)
    }

    /// 落盘目录里现有的文件名(排好序;目录还没建出来算空)。
    fn files(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.dir)
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    fn part_files(&self) -> Vec<String> {
        self.files()
            .into_iter()
            .filter(|n| n.ends_with(".part"))
            .collect()
    }

    fn writes(&self) -> Vec<String> {
        self.host
            .writes
            .lock()
            .iter()
            .map(|(_, data)| data.clone())
            .collect()
    }
}

impl Drop for Fx {
    fn drop(&mut self) {
        if let Some(rt) = self.rt.take() {
            rt.shutdown_timeout(Duration::from_secs(2));
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// 轮询到条件成立(异步删文件之类),3s 不成立即失败。
fn wait_until(what: &str, cond: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !cond() {
        assert!(Instant::now() < deadline, "等待超时: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8).collect()
}

// ── 分块接收 ──

/// 跨块的文件按序重组:确认序列 0、1、2,收齐后定名落盘(清洗过的原名、无半截文件),
/// 回 UploadResult;缺省宿主把本机路径加引号当插入文本。
#[test]
fn chunks_reassemble_into_named_file_and_report_ready() {
    let mut fx = Fx::new();
    let bytes = pattern(UPLOAD_CHUNK_BYTES + 37_856);
    let path = fx.upload("u1", "pane-1", "截图 1.png", &bytes);

    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    let files = fx.files();
    assert_eq!(files.len(), 1, "{files:?}");
    let name = &files[0];
    assert!(
        name.starts_with("mobile-") && name.ends_with("-截图 1.png"),
        "{name}"
    );
    assert!(path.starts_with(&fx.dir));
    assert_eq!(fx.insert_text("u1"), format!("\"{}\"", path.display()));
    assert!(!fx.used("u1"));
}

/// 空文件:确认 begin 之后直接落盘就绪,不等任何分块。
#[test]
fn empty_file_is_ready_right_after_begin() {
    let mut fx = Fx::new();
    let path = fx.upload("u0", "pane-1", "empty.txt", &[]);
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);
    assert!(fx.part_files().is_empty());
}

/// 乱序 / 坏 base64 / 单块超限 / 超声明大小:InvalidChunk,本次上传作废 ——
/// 回失败确认之前半截文件已删、登记已摘,后续分块一律 UploadNotFound。
#[test]
fn invalid_chunks_void_the_upload_and_delete_the_part_file() {
    let mut fx = Fx::new();

    // 乱序:第一块就报 seq 1
    fx.begin("seq", "pane-1", "a.bin", 10);
    fx.expect_ack("seq", 0);
    fx.chunk("seq", 1, b"hello");
    fx.expect_reject("seq", UploadFailReason::InvalidChunk);
    assert!(fx.files().is_empty(), "{:?}", fx.files());
    assert!(!fx.registered("seq"));
    fx.chunk("seq", 0, b"hello");
    fx.expect_reject("seq", UploadFailReason::UploadNotFound);

    // 重复上一块(seq 没前进)
    fx.begin("dup", "pane-1", "a.bin", 10);
    fx.expect_ack("dup", 0);
    fx.chunk("dup", 0, b"hello");
    fx.expect_ack("dup", 1);
    fx.chunk("dup", 0, b"hello");
    fx.expect_reject("dup", UploadFailReason::InvalidChunk);

    // base64 解不开
    fx.begin("b64", "pane-1", "a.bin", 10);
    fx.expect_ack("b64", 0);
    fx.chunk_raw("b64", 0, "@@not base64@@");
    fx.expect_reject("b64", UploadFailReason::InvalidChunk);

    // 单块超过 UPLOAD_CHUNK_BYTES(编码长度恰好卡在预检上限,要靠解码后的长度挡)
    fx.begin("big", "pane-1", "a.bin", (UPLOAD_CHUNK_BYTES * 2) as u64);
    fx.expect_ack("big", 0);
    fx.chunk("big", 0, &pattern(UPLOAD_CHUNK_BYTES + 1));
    fx.expect_reject("big", UploadFailReason::InvalidChunk);
    // 编码长度就已超限的块不解码直接拒
    fx.begin("huge", "pane-1", "a.bin", (UPLOAD_CHUNK_BYTES * 2) as u64);
    fx.expect_ack("huge", 0);
    fx.chunk("huge", 0, &pattern(UPLOAD_CHUNK_BYTES + 3));
    fx.expect_reject("huge", UploadFailReason::InvalidChunk);

    // 累计超过声明大小(第二块才超)
    fx.begin("over", "pane-1", "a.bin", 4);
    fx.expect_ack("over", 0);
    fx.chunk("over", 0, b"abc");
    fx.expect_ack("over", 1);
    fx.chunk("over", 1, b"de");
    fx.expect_reject("over", UploadFailReason::InvalidChunk);

    assert!(fx.files().is_empty(), "{:?}", fx.files());
    assert!(fx.manager.uploads.map.lock().is_empty());

    // 已收齐的上传又来一块 = 超出声明大小:作废,就绪的文件也删掉
    let path = fx.upload("done", "pane-1", "a.bin", b"abc");
    fx.chunk("done", 1, b"x");
    fx.expect_reject("done", UploadFailReason::InvalidChunk);
    assert!(!fx.registered("done"));
    wait_until("作废的就绪文件被删", || !path.exists());
}

/// 未知上传的分块回 UploadNotFound;不在活跃 AI 集合里的 pane 回 PaneNotFound,不建文件。
#[test]
fn unknown_upload_and_inactive_pane_are_rejected() {
    let mut fx = Fx::new();
    fx.chunk("ghost", 0, b"x");
    fx.expect_reject("ghost", UploadFailReason::UploadNotFound);
    fx.begin("u1", "bare-shell", "a.png", 3);
    fx.expect_reject("u1", UploadFailReason::PaneNotFound);
    assert!(!fx.registered("u1"));
    assert!(fx.files().is_empty());
}

/// 同一 id 再来一次 begin = 整份重传:旧的半截文件删掉,从 seq 0 重新收。
#[test]
fn begin_with_same_id_restarts_the_upload() {
    let mut fx = Fx::new();
    fx.begin("u1", "pane-1", "a.bin", 6);
    fx.expect_ack("u1", 0);
    fx.chunk("u1", 0, b"abc");
    fx.expect_ack("u1", 1);
    fx.begin("u1", "pane-1", "a.bin", 3);
    fx.expect_ack("u1", 0);
    fx.chunk("u1", 0, b"xyz");
    fx.expect_ack("u1", 1);
    assert_eq!(fx.result(), ("u1".to_string(), true, None, None));
    let path = fx.ready_path("u1").unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"xyz");
    wait_until("旧的半截文件被删", || fx.part_files().is_empty());
    assert_eq!(fx.files().len(), 1, "{:?}", fx.files());
}

// ── 回收 ──

/// 取消:未发出过的连文件删(接收中的半截文件也删);随指令发出过的只摘登记、文件留着。
#[test]
fn cancel_deletes_unsent_files_but_keeps_sent_ones() {
    let mut fx = Fx::new();

    let ready = fx.upload("ready", "pane-1", "a.png", b"png");
    fx.cancel("ready");
    assert!(!fx.registered("ready"));
    wait_until("未发出的就绪文件被删", || !ready.exists());

    fx.begin("recv", "pane-1", "b.png", 10);
    fx.expect_ack("recv", 0);
    fx.chunk("recv", 0, b"12345");
    fx.expect_ack("recv", 1);
    fx.cancel("recv");
    assert!(!fx.registered("recv"));
    wait_until("接收中的半截文件被删", || {
        fx.part_files().is_empty()
    });
    fx.chunk("recv", 1, b"67890");
    fx.expect_reject("recv", UploadFailReason::UploadNotFound);

    let sent = fx.upload("sent", "pane-1", "c.png", b"png");
    fx.command("pane-1", "c1", "看图", &["sent"]);
    assert_eq!(fx.receipt(), ("c1".to_string(), true, None));
    fx.cancel("sent");
    assert!(!fx.registered("sent"));
    std::thread::sleep(Duration::from_millis(200));
    assert!(sent.exists(), "发出过的附件 agent 可能还在读,不能删");
}

/// 接收中闲置超时:半截文件删掉、登记摘掉,不另行通知;之后的分块回 UploadNotFound。
#[test]
fn idle_upload_is_reclaimed() {
    let mut fx = Fx::build(
        Arc::new(NoopRelayHost),
        Duration::from_millis(150),
        Duration::from_millis(1),
    );
    fx.begin("u1", "pane-1", "a.bin", 10);
    fx.expect_ack("u1", 0);
    fx.chunk("u1", 0, b"12345");
    fx.expect_ack("u1", 1);
    wait_until("闲置的上传被回收", || {
        !fx.registered("u1") && fx.files().is_empty()
    });
    fx.assert_quiet(Duration::from_millis(50));
    fx.chunk("u1", 1, b"67890");
    fx.expect_reject("u1", UploadFailReason::UploadNotFound);
}

/// pane 离开活跃集合:它名下的登记全摘,未发出过的文件删、发出过的留着;别的 pane 不动。
#[test]
fn pane_leaving_active_set_drops_its_uploads() {
    let mut fx = Fx::new();
    let unsent = fx.upload("unsent", "pane-1", "a.png", b"a");
    let sent = fx.upload("sent", "pane-1", "b.png", b"b");
    let other = fx.upload("other", "pane-2", "c.png", b"c");
    fx.command("pane-1", "c1", "", &["sent"]);
    assert_eq!(fx.receipt(), ("c1".to_string(), true, None));
    fx.begin("recv", "pane-1", "d.png", 10);
    fx.expect_ack("recv", 0);

    fx.manager
        .update_sessions(vec![sync_project(&[("pane-2", 8)])]);
    assert!(!fx.registered("unsent") && !fx.registered("sent") && !fx.registered("recv"));
    assert!(fx.registered("other"));
    wait_until("未发出的文件与半截文件被删", || {
        !unsent.exists() && fx.part_files().is_empty()
    });
    assert!(sent.exists());
    assert!(other.exists());
}

/// 就绪登记 6 小时过期:摘登记、删未发出过的文件。
#[test]
fn ready_uploads_expire_after_ttl() {
    let mut fx = Fx::new();
    let path = fx.upload("u1", "pane-1", "a.png", b"a");
    let live = fx.manager.pane_paths.lock().clone();
    fx.manager.prune_uploads(&live, Instant::now());
    assert!(fx.registered("u1"), "没到期不动");
    fx.manager.prune_uploads(
        &live,
        Instant::now() + UPLOAD_READY_TTL + Duration::from_secs(1),
    );
    assert!(!fx.registered("u1"));
    wait_until("过期文件被删", || !path.exists());
}

/// 与中转断线:接收中的上传丢掉(半截文件删),就绪的留着。走真连接循环:中转替身经
/// WebSocket 发 UploadBegin / UploadChunk,桌面端回确认,然后中转关掉连接。
#[test]
fn disconnect_discards_inflight_but_keeps_ready_uploads() {
    let mut fx = Fx::new();
    let ready = fx.upload("ready", "pane-1", "a.png", b"png");

    let manager = fx.manager.clone();
    let outcome = fx.rt().block_on(async move {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            let _hello = ws.next().await;
            let send =
                |msg: RelayToDesktop| Message::Text(serde_json::to_string(&msg).unwrap().into());
            ws.send(send(RelayToDesktop::HelloAck {
                protocol_version: PROTOCOL_VERSION,
                supports_multi_desktop: false,
            }))
            .await
            .unwrap();
            ws.send(send(RelayToDesktop::UploadBegin {
                upload_id: "recv".into(),
                pane_id: "pane-1".into(),
                file_name: "b.bin".into(),
                mime: String::new(),
                size: 10,
            }))
            .await
            .unwrap();
            // 等桌面端的确认(跳过握手后推来的快照)
            let mut acked = 0;
            while acked < 2 {
                let Some(Ok(Message::Text(text))) = ws.next().await else {
                    panic!("桌面端提前断开");
                };
                if let Ok(DesktopToRelay::UploadAck { ok: true, .. }) =
                    serde_json::from_str::<DesktopToRelay>(&text)
                {
                    acked += 1;
                    if acked == 1 {
                        ws.send(send(RelayToDesktop::UploadChunk {
                            upload_id: "recv".into(),
                            seq: 0,
                            data: base64::engine::general_purpose::STANDARD.encode(b"12345"),
                        }))
                        .await
                        .unwrap();
                    }
                }
            }
            let _ = ws.close(None).await;
        });
        let (_cancel_tx, mut cancel_rx) = tokio::sync::watch::channel(false);
        let url = format!("ws://{addr}/ws/desktop");
        tokio::time::timeout(
            Duration::from_secs(5),
            connect_once(
                &manager,
                &url,
                "key",
                &DesktopIdentity::default(),
                &mut cancel_rx,
            ),
        )
        .await
        .expect("中转关闭后应返回")
    });
    assert!(matches!(outcome, Attempt::ConnectedThenLost));
    assert!(!fx.registered("recv"));
    assert!(fx.registered("ready"));
    wait_until("接收中的半截文件被删", || {
        fx.part_files().is_empty()
    });
    assert!(ready.exists());
}

// ── 指令带附件 ──

/// 附件按引用顺序逐个作为一次粘贴写入(插入文本 + 空格),各隔一拍,再写正文、回车;
/// 标记已发出,登记插入文本供改标。只有附件、正文为空也合法。
#[test]
fn attachments_are_pasted_one_by_one_before_text() {
    let mut fx = Fx::build(
        Arc::new(NoopRelayHost),
        Duration::from_secs(30),
        Duration::from_millis(20),
    );
    fx.upload("u1", "pane-1", "a.png", b"a");
    fx.upload("u2", "pane-1", "b.png", b"b");
    let (i1, i2) = (fx.insert_text("u1"), fx.insert_text("u2"));

    let started = Instant::now();
    fx.command("pane-1", "c1", "看看这两张图", &["u2", "u1"]);
    assert_eq!(fx.receipt(), ("c1".to_string(), true, None));
    assert!(
        started.elapsed() >= Duration::from_millis(60),
        "两个附件 + 正文各隔一拍:{:?}",
        started.elapsed()
    );
    assert_eq!(
        fx.writes(),
        [
            format!("{i2} "),
            format!("{i1} "),
            "看看这两张图".into(),
            "\r".into()
        ]
    );
    assert!(fx.host.writes.lock().iter().all(|(pty, _)| *pty == 7));
    assert!(fx.used("u1") && fx.used("u2"));
    {
        let registry = fx.manager.recent_mobile_cmds.lock();
        let cmd = &registry["pane-1"][0];
        assert_eq!(cmd.text, "看看这两张图");
        assert_eq!(cmd.attachments, [i2.clone(), i1.clone()]);
    }

    // 只有附件:正文为空,附件之后直接回车;发出过的附件可以再引用
    fx.host.writes.lock().clear();
    fx.command("pane-1", "c2", "", &["u1"]);
    assert_eq!(fx.receipt(), ("c2".to_string(), true, None));
    assert_eq!(fx.writes(), [format!("{i1} "), "\r".into()]);
}

/// 终端开着 bracketed paste:每个附件与正文各自包成一次粘贴,回车照旧单独写。
/// 附件的粘贴内容恰好是带引号的路径(与桌面粘贴剪贴板图片同形),分隔空格在结束标记之外。
#[test]
fn attachments_are_bracketed_when_paste_mode_is_on() {
    let mut fx = Fx::new();
    fx.upload("u1", "pane-1", "a.png", b"a");
    let i1 = fx.insert_text("u1");
    *fx.host.bracketed.lock() = true;
    fx.command("pane-1", "c1", "正文", &["u1"]);
    assert_eq!(fx.receipt(), ("c1".to_string(), true, None));
    assert_eq!(
        fx.writes(),
        [
            format!("\x1b[200~{i1}\x1b[201~ "),
            "\x1b[200~正文\x1b[201~".into(),
            "\r".into()
        ]
    );
}

/// 任一附件不可用(属于别的 pane / 还在接收 / 未知 id)→ 整条 AttachmentNotReady,
/// 一个字节都不写,也不把能用的那个标成已发出。
#[test]
fn commands_with_unusable_attachments_write_nothing() {
    let mut fx = Fx::new();
    let ok = fx.upload("ok", "pane-1", "a.png", b"a");
    fx.upload("elsewhere", "pane-2", "b.png", b"b");
    fx.begin("receiving", "pane-1", "c.png", 10);
    fx.expect_ack("receiving", 0);

    for (i, bad) in ["elsewhere", "receiving", "ghost"].iter().enumerate() {
        let cid = format!("c{i}");
        fx.command("pane-1", &cid, "正文", &["ok", bad]);
        assert_eq!(
            fx.receipt(),
            (cid, false, Some(CommandFailReason::AttachmentNotReady))
        );
    }
    assert!(fx.writes().is_empty(), "{:?}", fx.writes());
    assert!(!fx.used("ok"));
    assert!(fx.manager.recent_mobile_cmds.lock().is_empty());

    // 没被标成已发出:取消时文件照删
    fx.cancel("ok");
    wait_until("未发出的附件被删", || !ok.exists());
}

// ── 宿主延后回执 ──

/// 等宿主收到第 `n` 份「附件收齐」并取出它的暂存文件路径。
fn staged(events: &DeferEvents, n: usize) -> PathBuf {
    wait_until("宿主收到附件", || events.received.lock().len() > n);
    events.received.lock()[n].local_path.clone()
}

/// 走完一份延后落盘的上传,停在「落盘中」(宿主收到了、还没回执),返回暂存文件。
fn upload_until_landing(fx: &mut Fx, events: &DeferEvents, n: usize, id: &str) -> PathBuf {
    fx.begin(id, "pane-1", "a.txt", 3);
    fx.expect_ack(id, 0);
    fx.chunk(id, 0, b"abc");
    fx.expect_ack(id, 1);
    staged(events, n)
}

/// 宿主把暂存文件移走(模拟 mt-app 移进 `<项目根>/.mini-term/pasted/`)。
fn move_into_project(fx: &Fx, staging: &Path) -> PathBuf {
    let dir = fx.dir.join("project").join(".mini-term").join("pasted");
    std::fs::create_dir_all(&dir).unwrap();
    let dest = dir.join(staging.file_name().unwrap());
    std::fs::rename(staging, &dest).unwrap();
    dest
}

fn landed_at(path: &Path) -> UploadLanded {
    UploadLanded {
        insert_text: format!("\"{}\"", path.display()),
        local_path: Some(path.to_path_buf()),
    }
}

/// 宿主把附件移进项目再回执:登记的本机文件换成项目内那份,插入的也是它;
/// 未发出过就取消 / pane 离开时删的是项目内那份,暂存目录里不留东西。
#[test]
fn landed_file_replaces_staging_and_is_what_cleanup_deletes() {
    let events = Arc::new(DeferEvents::default());
    let mut fx = Fx::build(
        events.clone(),
        Duration::from_secs(30),
        Duration::from_millis(1),
    );

    let staging = upload_until_landing(&mut fx, &events, 0, "u1");
    let dest = move_into_project(&fx, &staging);
    fx.manager.upload_landed("u1", Ok(landed_at(&dest)));
    assert_eq!(fx.result(), ("u1".to_string(), true, None, None));
    assert_eq!(fx.ready_path("u1"), Some(dest.clone()));
    fx.command("pane-1", "c1", "", &["u1"]);
    assert_eq!(fx.receipt(), ("c1".to_string(), true, None));
    assert_eq!(
        fx.writes(),
        [format!("\"{}\" ", dest.display()), "\r".into()]
    );

    // 取消未发出过的:删项目内那份
    let staging = upload_until_landing(&mut fx, &events, 1, "u2");
    let dest2 = move_into_project(&fx, &staging);
    fx.manager.upload_landed("u2", Ok(landed_at(&dest2)));
    assert_eq!(fx.result(), ("u2".to_string(), true, None, None));
    fx.cancel("u2");
    wait_until("取消时删项目内的落地文件", || !dest2.exists());

    // pane 离开活跃集合:未发出过的落地文件删掉,发出过的(u1)留着
    let staging = upload_until_landing(&mut fx, &events, 2, "u3");
    let dest3 = move_into_project(&fx, &staging);
    fx.manager.upload_landed("u3", Ok(landed_at(&dest3)));
    assert_eq!(fx.result(), ("u3".to_string(), true, None, None));
    fx.manager
        .update_sessions(vec![sync_project(&[("pane-2", 8)])]);
    wait_until("pane 离开时删项目内的落地文件", || {
        !dest3.exists()
    });
    assert!(dest.exists(), "发出过的附件 agent 可能还在读,不能删");
    assert!(fx.part_files().is_empty());
    assert!(
        fx.files().iter().all(|n| n == "project"),
        "暂存目录里不该留文件: {:?}",
        fx.files()
    );
}

/// 落盘中被取消后宿主才回执(它已经把文件移进了项目):那份落地文件没人认领,删掉;
/// 不回任何消息。
#[test]
fn late_landing_after_cancel_deletes_the_landed_file() {
    let events = Arc::new(DeferEvents::default());
    let mut fx = Fx::build(
        events.clone(),
        Duration::from_secs(30),
        Duration::from_millis(1),
    );
    let staging = upload_until_landing(&mut fx, &events, 0, "u1");
    let dest = move_into_project(&fx, &staging);
    fx.cancel("u1");
    fx.manager.upload_landed("u1", Ok(landed_at(&dest)));
    wait_until("迟到回执的落地文件被删", || !dest.exists());
    fx.assert_quiet(Duration::from_millis(100));
    assert!(!fx.registered("u1"));
}

/// 宿主接手落盘(mt-app 回主线程 / SSH 上传):收齐后不立刻回 UploadResult,等宿主回执。
/// 失败带原因与错误原文、删暂存文件;SSH 成功(本机不留)的插入文本原样用于写入、
/// 暂存文件删掉;落盘期间被取消的,迟到的回执直接忽略。
#[test]
fn deferred_landing_waits_for_host_receipt() {
    let events = Arc::new(DeferEvents::default());
    let mut fx = Fx::build(
        events.clone(),
        Duration::from_secs(30),
        Duration::from_millis(1),
    );

    fx.begin("fail", "pane-1", "a.png", 3);
    fx.expect_ack("fail", 0);
    fx.chunk("fail", 0, b"abc");
    fx.expect_ack("fail", 1);
    wait_until("宿主收到第一份", || {
        events.received.lock().len() == 1
    });
    fx.assert_quiet(Duration::from_millis(100));
    let payload = events.received.lock()[0].clone();
    assert_eq!(
        (
            payload.upload_id.as_str(),
            payload.pane_id.as_str(),
            payload.pty_id
        ),
        ("fail", "pane-1", Some(7))
    );
    assert!(payload.local_path.starts_with(&fx.dir) && payload.local_path.exists());
    fx.manager.upload_landed(
        "fail",
        Err(UploadLandError {
            reason: UploadFailReason::RemoteFailed,
            detail: Some("  sftp: permission denied \n".into()),
        }),
    );
    assert_eq!(
        fx.result(),
        (
            "fail".to_string(),
            false,
            Some(UploadFailReason::RemoteFailed),
            Some("sftp: permission denied".into())
        )
    );
    assert!(!fx.registered("fail"));
    wait_until("落盘失败的本机文件被删", || {
        !payload.local_path.exists()
    });

    fx.begin("remote", "pane-1", "b.png", 1);
    fx.expect_ack("remote", 0);
    fx.chunk("remote", 0, b"b");
    fx.expect_ack("remote", 1);
    let staging = staged(&events, 1);
    let remote = r#""/home/u/proj/.mini-term/pasted/mobile-1-b.png""#;
    let ssh = |text: &str| UploadLanded {
        insert_text: text.into(),
        local_path: None,
    };
    fx.manager.upload_landed("remote", Ok(ssh(remote)));
    assert_eq!(fx.result(), ("remote".to_string(), true, None, None));
    assert_eq!(fx.ready_path("remote"), None, "SSH 项目本机不留文件");
    wait_until("传到远端后暂存文件被删", || !staging.exists());
    fx.command("pane-1", "c1", "", &["remote"]);
    assert_eq!(fx.receipt(), ("c1".to_string(), true, None));
    assert_eq!(fx.writes(), [format!("{remote} "), "\r".into()]);
    // 已就绪的再回执一次不改任何东西
    fx.manager
        .upload_landed("remote", Ok(ssh("\"/elsewhere\"")));
    assert_eq!(fx.insert_text("remote"), remote);

    // 插入文本为空:当落盘失败收拾
    let staging = upload_until_landing(&mut fx, &events, 2, "blank");
    fx.manager.upload_landed("blank", Ok(ssh("  ")));
    assert_eq!(
        fx.result(),
        (
            "blank".to_string(),
            false,
            Some(UploadFailReason::WriteFailed),
            None
        )
    );
    wait_until("空插入文本的暂存文件被删", || !staging.exists());

    let local = upload_until_landing(&mut fx, &events, 3, "gone");
    fx.cancel("gone");
    wait_until("落盘中被取消的暂存文件被删", || {
        !local.exists()
    });
    fx.manager.upload_landed("gone", Ok(ssh("\"x\"")));
    fx.assert_quiet(Duration::from_millis(100));
    assert!(!fx.registered("gone"));
}

/// 快照带上附件能力位(旧中转会丢掉它,手机看到 false 就不显示入口)。
#[test]
fn snapshot_advertises_attachment_support() {
    let mut fx = Fx::new();
    fx.manager.send_snapshot();
    assert!(matches!(
        fx.next(),
        DesktopToRelay::SessionsSnapshot {
            supports_attachments: true,
            ..
        }
    ));
}

// ── 纯函数 ──

#[test]
fn upload_names_are_sanitized() {
    let cases = [
        ("截图 1.png", "截图 1.png"),
        ("IMG_0001.HEIC", "IMG_0001.HEIC"),
        ("../../etc/passwd", "passwd"),
        (r"C:\Users\x\a.png", "a.png"),
        ("a..b...png", "a.b.png"),
        ("  .hidden.txt. ", "hidden.txt"),
        ("a<b>c:d\"e|f?g*h.png", "a_b_c_d_e_f_g_h.png"),
        ("$(rm -rf ~)`x`!.png", "_(rm -rf ~)_x__.png"),
        ("100%;&'[x].png", "100_____x_.png"),
        ("line\nbreak\t.png", "line break .png"),
        ("\u{202E}gnp.exe", "_gnp.exe"),
        ("", "file"),
        ("...", "file"),
        ("dir/", "file"),
    ];
    for (raw, want) in cases {
        assert_eq!(sanitize_upload_name(raw), want, "{raw:?}");
    }

    // 限长按字符计,保留扩展名
    let long = format!("{}.png", "长".repeat(100));
    let got = sanitize_upload_name(&long);
    assert_eq!(got.chars().count(), MAX_NAME_CHARS);
    assert!(got.ends_with("长.png"), "{got}");
    // 没有扩展名 / 后缀太长不像扩展名:整体截断
    assert_eq!(
        sanitize_upload_name(&"a".repeat(200)),
        "a".repeat(MAX_NAME_CHARS)
    );
    let odd = format!("{}.{}", "a".repeat(50), "b".repeat(50));
    assert_eq!(
        sanitize_upload_name(&odd),
        format!("{}.{}", "a".repeat(50), "b".repeat(29))
    );
    // 截断点落在点或空格上时不留尾巴
    let dotted = format!("{} . {}", "a".repeat(78), "b".repeat(30));
    assert_eq!(sanitize_upload_name(&dotted), "a".repeat(78));
}

#[test]
fn echo_key_strips_image_markers_and_attachment_paths() {
    let ins = r#""C:\T\mini-term-clipboard\mobile-1-a.png""#.to_string();
    let ins2 = r#""C:\T\mini-term-clipboard\mobile-1-a.png.txt""#.to_string();
    let both = [ins.clone(), ins2.clone()];
    let key = attachment_echo_key("看看这张图", &both);
    assert_eq!(key, "看看这张图");
    for echo in [
        "[Image #1]\n\n看看这张图".to_string(),
        "[Image #1][Image #2]看看这张图".to_string(),
        "[image #12] 看看这张图".to_string(),
        format!("{ins} {ins2} 看看这张图"),
        // agent 去掉了引号 / 路径一前一后
        format!(
            "{} 看看这张图 {}",
            ins2.trim_matches('"'),
            ins.trim_matches('"')
        ),
    ] {
        assert_eq!(attachment_echo_key(&echo, &both), key, "{echo:?}");
    }
    // 不是标记的方括号原样保留
    assert_eq!(
        attachment_echo_key("[Image #] x [Image #1", &[]),
        "[Image #] x [Image #1"
    );
    // 只有附件:两边都归一成空串
    assert_eq!(attachment_echo_key("", &both), "");
    assert_eq!(attachment_echo_key("[Image #1]\n[Image #2]", &both), "");
}

/// 带附件的移动端指令回流时,用户文本里混着 `[Image #N]` 或附件路径,照样认回「移动端」;
/// 只有附件、正文为空的也认得回;不相干的文本不认。
#[test]
fn relabel_recognizes_commands_with_attachments() {
    let manager = MobileRelayManager::new(Arc::new(NoopRelayHost), Arc::new(NoopRelayHost));
    let ins = r#""C:\T\mini-term-clipboard\mobile-1-a.png""#.to_string();
    let now = SystemTime::now();
    manager.record_mobile_cmd_with("pane-1", "看看这张图", std::slice::from_ref(&ins), now);
    manager.record_mobile_cmd_with("pane-1", "", std::slice::from_ref(&ins), now);
    manager.record_mobile_cmd_with("pane-1", "路径版", std::slice::from_ref(&ins), now);
    let desktop = |seq: u64, content: &str| MirrorMessage {
        seq,
        source: "desktop".into(),
        content: content.into(),
        ..Default::default()
    };
    let mut msgs = vec![
        desktop(0, "看看别的"),
        desktop(1, "[Image #1]\n\n看看这张图"),
        desktop(2, "[Image #1]"),
        desktop(3, &format!("{ins} 路径版")),
    ];
    manager.relabel_mobile_sources("pane-1", &mut msgs, RelabelScope::Appended);
    let sources: Vec<&str> = msgs.iter().map(|m| m.source.as_str()).collect();
    assert_eq!(sources, ["desktop", "mobile", "mobile", "mobile"]);
}
