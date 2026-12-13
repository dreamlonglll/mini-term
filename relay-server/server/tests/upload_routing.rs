//! Seam 1:移动端附件上传的路由测试(issue #111)。
//!
//! 覆盖:
//! - `uploadBegin` / `uploadChunk` / `uploadCancel` 上行原样转发,字段不丢;
//! - `uploadAck` / `uploadResult` 下行原样转发(`nextSeq` / `reason` / `detail` 不丢),
//!   不依赖镜像订阅;移动端不在线时丢弃、不影响桌面端连接;
//! - 桌面端离线:begin 与 chunk 立即收到 `uploadAck { ok: false, reason: desktopOffline }`,
//!   cancel 不回任何东西;
//! - `mobileCommand.attachments` 透传、`sessionsSnapshot.supportsAttachments` 透传;
//! - 多桌面房间隔离:A 房间的上传不会到 B 桌面,B 的确认不会到 A 手机。

use futures_util::{SinkExt, StreamExt};
use mt_relay_protocol::{
    CommandFailReason, DesktopToRelay, MobileToRelay, RelayToDesktop, RelayToMobile,
    UploadFailReason, PROTOCOL_VERSION,
};
use mt_relay_server::{app, RelayState};
use std::future::IntoFuture;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type WsClient = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// 中转与桌面端约定的共享密钥(v2 起桌面端握手必须携带)。
const DESKTOP_KEY: &str = "upload-routing-key";

async fn spawn_relay() -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(
        axum::serve(
            listener,
            app(RelayState::new().with_desktop_key(Some(DESKTOP_KEY.into()))),
        )
        .into_future(),
    );
    addr
}

async fn connect(addr: SocketAddr, path: &str) -> WsClient {
    let (ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}{path}"))
        .await
        .expect("ws connect failed");
    ws
}

async fn send_json<T: serde::Serialize>(ws: &mut WsClient, msg: &T) {
    ws.send(Message::Text(serde_json::to_string(msg).unwrap().into()))
        .await
        .unwrap();
}

async fn recv_json<T: serde::de::DeserializeOwned>(ws: &mut WsClient) -> Option<T> {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .expect("timed out waiting for message")?;
        match frame {
            Ok(Message::Text(text)) => {
                return Some(serde_json::from_str(&text).expect("invalid message"))
            }
            Ok(Message::Close(_)) | Err(_) => return None,
            Ok(_) => continue,
        }
    }
}

/// 桌面端握手(`desktop_id` 为 None 时归入缺省房间),消费 ack 与配对状态两帧。
async fn desktop_connect(addr: SocketAddr, desktop_id: Option<&str>) -> WsClient {
    let mut ws = connect(addr, "/ws/desktop").await;
    send_json(
        &mut ws,
        &DesktopToRelay::Hello {
            protocol_version: PROTOCOL_VERSION,
            desktop_key: DESKTOP_KEY.into(),
            desktop_id: desktop_id.map(str::to_string),
            desktop_name: None,
        },
    )
    .await;
    assert!(matches!(
        recv_json::<RelayToDesktop>(&mut ws).await,
        Some(RelayToDesktop::HelloAck { .. })
    ));
    assert!(matches!(
        recv_json::<RelayToDesktop>(&mut ws).await,
        Some(RelayToDesktop::PairingUpdate { .. })
    ));
    ws
}

/// 为该桌面端配对一部手机;两头的握手副产帧(presence / 配对状态 / 快照请求)全部消费掉。
async fn pair_mobile(addr: SocketAddr, desktop: &mut WsClient) -> WsClient {
    send_json(desktop, &DesktopToRelay::RequestPairingCode).await;
    let code = match recv_json::<RelayToDesktop>(desktop).await {
        Some(RelayToDesktop::PairingCode { code }) => code,
        other => panic!("expected pairingCode, got {other:?}"),
    };
    let mut mobile = connect(addr, "/ws/mobile").await;
    send_json(
        &mut mobile,
        &MobileToRelay::Hello {
            protocol_version: PROTOCOL_VERSION,
            pairing_code: Some(code),
            credential: None,
        },
    )
    .await;
    assert!(matches!(
        recv_json::<RelayToMobile>(&mut mobile).await,
        Some(RelayToMobile::HelloAck { .. })
    ));
    assert!(matches!(
        recv_json::<RelayToMobile>(&mut mobile).await,
        Some(RelayToMobile::Presence { .. })
    ));
    assert_eq!(
        recv_json::<RelayToDesktop>(desktop).await,
        Some(RelayToDesktop::PairingUpdate { paired: true })
    );
    assert_eq!(
        recv_json::<RelayToDesktop>(desktop).await,
        Some(RelayToDesktop::SessionsSnapshotRequest)
    );
    mobile
}

async fn paired_pair(addr: SocketAddr) -> (WsClient, WsClient) {
    let mut desktop = desktop_connect(addr, None).await;
    let mobile = pair_mobile(addr, &mut desktop).await;
    (desktop, mobile)
}

/// 桌面端下线,并消费移动端收到的离线 presence。
async fn take_desktop_offline(mut desktop: WsClient, mobile: &mut WsClient) {
    desktop.close(None).await.unwrap();
    drop(desktop);
    assert_eq!(
        recv_json::<RelayToMobile>(mobile).await,
        Some(RelayToMobile::Presence {
            desktop_online: false,
            desktop_name: None,
        })
    );
}

fn begin(upload_id: &str, pane_id: &str) -> MobileToRelay {
    MobileToRelay::UploadBegin {
        upload_id: upload_id.into(),
        pane_id: pane_id.into(),
        file_name: "截图 2026-12-02.png".into(),
        mime: "image/png".into(),
        size: 300_000,
    }
}

fn offline_ack(upload_id: &str) -> RelayToMobile {
    RelayToMobile::UploadAck {
        upload_id: upload_id.into(),
        ok: false,
        next_seq: 0,
        reason: Some(UploadFailReason::DesktopOffline),
    }
}

#[tokio::test]
async fn upload_frames_are_forwarded_to_desktop_with_all_fields() {
    let addr = spawn_relay().await;
    let (mut desktop, mut mobile) = paired_pair(addr).await;

    send_json(&mut mobile, &begin("up-1", "pane-1")).await;
    assert_eq!(
        recv_json::<RelayToDesktop>(&mut desktop).await,
        Some(RelayToDesktop::UploadBegin {
            upload_id: "up-1".into(),
            pane_id: "pane-1".into(),
            file_name: "截图 2026-12-02.png".into(),
            mime: "image/png".into(),
            size: 300_000,
        })
    );

    send_json(
        &mut mobile,
        &MobileToRelay::UploadChunk {
            upload_id: "up-1".into(),
            seq: 3,
            data: "aGVsbG8gd29ybGQ=".into(),
        },
    )
    .await;
    assert_eq!(
        recv_json::<RelayToDesktop>(&mut desktop).await,
        Some(RelayToDesktop::UploadChunk {
            upload_id: "up-1".into(),
            seq: 3,
            data: "aGVsbG8gd29ybGQ=".into(),
        })
    );

    send_json(
        &mut mobile,
        &MobileToRelay::UploadCancel {
            upload_id: "up-1".into(),
        },
    )
    .await;
    assert_eq!(
        recv_json::<RelayToDesktop>(&mut desktop).await,
        Some(RelayToDesktop::UploadCancel {
            upload_id: "up-1".into(),
        })
    );

    // 空文件:mime 缺省、size = 0 同样原样转发(由桌面端确认后直接落盘)
    send_json(
        &mut mobile,
        &MobileToRelay::UploadBegin {
            upload_id: "up-empty".into(),
            pane_id: "pane-1".into(),
            file_name: "empty.txt".into(),
            mime: String::new(),
            size: 0,
        },
    )
    .await;
    assert_eq!(
        recv_json::<RelayToDesktop>(&mut desktop).await,
        Some(RelayToDesktop::UploadBegin {
            upload_id: "up-empty".into(),
            pane_id: "pane-1".into(),
            file_name: "empty.txt".into(),
            mime: String::new(),
            size: 0,
        })
    );
}

/// 下行确认与结果以 upload_id 关联,不要求移动端订阅过该 pane 的镜像。
#[tokio::test]
async fn upload_ack_and_result_are_forwarded_to_mobile_with_all_fields() {
    let addr = spawn_relay().await;
    let (mut desktop, mut mobile) = paired_pair(addr).await;

    let acks = [
        (true, 0, None),
        (true, 7, None),
        (false, 0, Some(UploadFailReason::InvalidChunk)),
        (false, 0, Some(UploadFailReason::PaneNotFound)),
    ];
    for (ok, next_seq, reason) in acks {
        send_json(
            &mut desktop,
            &DesktopToRelay::UploadAck {
                upload_id: "up-1".into(),
                ok,
                next_seq,
                reason,
            },
        )
        .await;
        assert_eq!(
            recv_json::<RelayToMobile>(&mut mobile).await,
            Some(RelayToMobile::UploadAck {
                upload_id: "up-1".into(),
                ok,
                next_seq,
                reason,
            })
        );
    }

    let results = [
        (true, None, None),
        (
            false,
            Some(UploadFailReason::RemoteFailed),
            Some("sftp: permission denied".to_string()),
        ),
        (false, Some(UploadFailReason::WriteFailed), None),
    ];
    for (ok, reason, detail) in results {
        send_json(
            &mut desktop,
            &DesktopToRelay::UploadResult {
                upload_id: "up-1".into(),
                ok,
                reason,
                detail: detail.clone(),
            },
        )
        .await;
        assert_eq!(
            recv_json::<RelayToMobile>(&mut mobile).await,
            Some(RelayToMobile::UploadResult {
                upload_id: "up-1".into(),
                ok,
                reason,
                detail,
            })
        );
    }
}

#[tokio::test]
async fn upload_replies_without_mobile_are_dropped() {
    let addr = spawn_relay().await;
    let mut desktop = desktop_connect(addr, None).await;

    // 无移动端在线:确认与结果被丢弃,桌面端连接不受影响
    send_json(
        &mut desktop,
        &DesktopToRelay::UploadAck {
            upload_id: "up-1".into(),
            ok: true,
            next_seq: 1,
            reason: None,
        },
    )
    .await;
    send_json(
        &mut desktop,
        &DesktopToRelay::UploadResult {
            upload_id: "up-1".into(),
            ok: true,
            reason: None,
            detail: None,
        },
    )
    .await;
    send_json(&mut desktop, &DesktopToRelay::RequestPairingCode).await;
    assert!(matches!(
        recv_json::<RelayToDesktop>(&mut desktop).await,
        Some(RelayToDesktop::PairingCode { .. })
    ));
}

#[tokio::test]
async fn desktop_offline_rejects_begin_and_chunk_and_drops_cancel() {
    let addr = spawn_relay().await;
    let (desktop, mut mobile) = paired_pair(addr).await;
    take_desktop_offline(desktop, &mut mobile).await;

    // 开始与分块:路由层立即回失败确认,移动端不必等无进展超时
    send_json(&mut mobile, &begin("up-1", "pane-1")).await;
    assert_eq!(
        recv_json::<RelayToMobile>(&mut mobile).await,
        Some(offline_ack("up-1"))
    );
    send_json(
        &mut mobile,
        &MobileToRelay::UploadChunk {
            upload_id: "up-1".into(),
            seq: 4,
            data: "aGVsbG8=".into(),
        },
    )
    .await;
    assert_eq!(
        recv_json::<RelayToMobile>(&mut mobile).await,
        Some(offline_ack("up-1"))
    );

    // 取消没有回执通道:离线直接丢弃。紧随其后的 begin 的确认是下一帧,
    // 证明 cancel 没有引出任何回复
    send_json(
        &mut mobile,
        &MobileToRelay::UploadCancel {
            upload_id: "up-1".into(),
        },
    )
    .await;
    send_json(&mut mobile, &begin("up-2", "pane-1")).await;
    assert_eq!(
        recv_json::<RelayToMobile>(&mut mobile).await,
        Some(offline_ack("up-2"))
    );
}

#[tokio::test]
async fn mobile_command_attachments_are_passed_through() {
    let addr = spawn_relay().await;
    let (mut desktop, mut mobile) = paired_pair(addr).await;

    // 只有附件、正文为空的指令照常转发,附件按显示顺序原样到达
    send_json(
        &mut mobile,
        &MobileToRelay::MobileCommand {
            pane_id: "pane-1".into(),
            command_id: "cmd-1".into(),
            text: String::new(),
            attachments: vec!["up-2".into(), "up-1".into()],
        },
    )
    .await;
    assert_eq!(
        recv_json::<RelayToDesktop>(&mut desktop).await,
        Some(RelayToDesktop::MobileCommand {
            pane_id: "pane-1".into(),
            command_id: "cmd-1".into(),
            text: String::new(),
            attachments: vec!["up-2".into(), "up-1".into()],
        })
    );

    // 桌面端判附件不可用的失败回执原样送回
    send_json(
        &mut desktop,
        &DesktopToRelay::CommandReceipt {
            pane_id: "pane-1".into(),
            command_id: "cmd-1".into(),
            ok: false,
            reason: Some(CommandFailReason::AttachmentNotReady),
        },
    )
    .await;
    assert_eq!(
        recv_json::<RelayToMobile>(&mut mobile).await,
        Some(RelayToMobile::CommandReceipt {
            pane_id: "pane-1".into(),
            command_id: "cmd-1".into(),
            ok: false,
            reason: Some(CommandFailReason::AttachmentNotReady),
        })
    );

    // 带附件的指令在桌面端离线时同样路由层即拒
    take_desktop_offline(desktop, &mut mobile).await;
    send_json(
        &mut mobile,
        &MobileToRelay::MobileCommand {
            pane_id: "pane-1".into(),
            command_id: "cmd-2".into(),
            text: "看看这张图".into(),
            attachments: vec!["up-1".into()],
        },
    )
    .await;
    assert_eq!(
        recv_json::<RelayToMobile>(&mut mobile).await,
        Some(RelayToMobile::CommandReceipt {
            pane_id: "pane-1".into(),
            command_id: "cmd-2".into(),
            ok: false,
            reason: Some(CommandFailReason::DesktopOffline),
        })
    );
}

/// 能力位是附件入口的唯一开关:中转必须把它带过去(旧中转会丢掉 → 手机不显示入口)。
#[tokio::test]
async fn snapshot_supports_attachments_flag_is_forwarded() {
    let addr = spawn_relay().await;
    let (mut desktop, mut mobile) = paired_pair(addr).await;

    for supports_attachments in [true, false] {
        send_json(
            &mut desktop,
            &DesktopToRelay::SessionsSnapshot {
                projects: vec![],
                launchers: vec![],
                supports_history: true,
                supports_terminal_view: true,
                supports_input_assist: true,
                supports_attachments,
                supports_question_batch: supports_attachments,
                gui_drivers: vec![],
                supports_agent_sessions: supports_attachments,
                supports_terminal_stream: supports_attachments,
            },
        )
        .await;
        assert_eq!(
            recv_json::<RelayToMobile>(&mut mobile).await,
            Some(RelayToMobile::SessionsSnapshot {
                projects: vec![],
                launchers: vec![],
                supports_history: true,
                supports_terminal_view: true,
                supports_input_assist: true,
                supports_attachments,
                supports_question_batch: supports_attachments,
                gui_drivers: vec![],
                supports_agent_sessions: supports_attachments,
                supports_terminal_stream: supports_attachments,
            })
        );
    }
}

/// 上传按房间隔离。判据靠帧序:路由在处理该帧时同步完成,先确认本房间已收到,
/// 再让另一房间发自己的帧 —— 若有串房,串过去的帧会排在另一房间自己的帧之前。
#[tokio::test]
async fn uploads_stay_within_their_desktop_room() {
    let addr = spawn_relay().await;
    let mut desktop_a = desktop_connect(addr, Some("desk-a")).await;
    let mut desktop_b = desktop_connect(addr, Some("desk-b")).await;
    let mut mobile_a = pair_mobile(addr, &mut desktop_a).await;
    let mut mobile_b = pair_mobile(addr, &mut desktop_b).await;

    // 上行:A 手机的 begin / chunk 只到 A 桌面
    send_json(&mut mobile_a, &begin("up-a", "pane-a")).await;
    assert!(matches!(
        recv_json::<RelayToDesktop>(&mut desktop_a).await,
        Some(RelayToDesktop::UploadBegin { upload_id, .. }) if upload_id == "up-a"
    ));
    send_json(
        &mut mobile_a,
        &MobileToRelay::UploadChunk {
            upload_id: "up-a".into(),
            seq: 0,
            data: "QUFB".into(),
        },
    )
    .await;
    assert!(matches!(
        recv_json::<RelayToDesktop>(&mut desktop_a).await,
        Some(RelayToDesktop::UploadChunk { upload_id, .. }) if upload_id == "up-a"
    ));
    send_json(&mut mobile_b, &begin("up-b", "pane-b")).await;
    assert!(matches!(
        recv_json::<RelayToDesktop>(&mut desktop_b).await,
        Some(RelayToDesktop::UploadBegin { upload_id, .. }) if upload_id == "up-b"
    ));

    // 下行:B 桌面的确认 / 结果只到 B 手机(哪怕它冒用 A 的 upload_id)
    send_json(
        &mut desktop_b,
        &DesktopToRelay::UploadAck {
            upload_id: "up-a".into(),
            ok: true,
            next_seq: 1,
            reason: None,
        },
    )
    .await;
    assert_eq!(
        recv_json::<RelayToMobile>(&mut mobile_b).await,
        Some(RelayToMobile::UploadAck {
            upload_id: "up-a".into(),
            ok: true,
            next_seq: 1,
            reason: None,
        })
    );
    send_json(
        &mut desktop_b,
        &DesktopToRelay::UploadResult {
            upload_id: "up-b".into(),
            ok: true,
            reason: None,
            detail: None,
        },
    )
    .await;
    assert!(matches!(
        recv_json::<RelayToMobile>(&mut mobile_b).await,
        Some(RelayToMobile::UploadResult { upload_id, .. }) if upload_id == "up-b"
    ));
    send_json(
        &mut desktop_a,
        &DesktopToRelay::UploadAck {
            upload_id: "up-a".into(),
            ok: true,
            next_seq: 0,
            reason: None,
        },
    )
    .await;
    assert_eq!(
        recv_json::<RelayToMobile>(&mut mobile_a).await,
        Some(RelayToMobile::UploadAck {
            upload_id: "up-a".into(),
            ok: true,
            next_seq: 0,
            reason: None,
        })
    );

    // B 桌面离线只影响 B 手机:A 房间的上传照常转发
    take_desktop_offline(desktop_b, &mut mobile_b).await;
    send_json(&mut mobile_b, &begin("up-b2", "pane-b")).await;
    assert_eq!(
        recv_json::<RelayToMobile>(&mut mobile_b).await,
        Some(offline_ack("up-b2"))
    );
    send_json(
        &mut mobile_a,
        &MobileToRelay::UploadCancel {
            upload_id: "up-a".into(),
        },
    )
    .await;
    assert_eq!(
        recv_json::<RelayToDesktop>(&mut desktop_a).await,
        Some(RelayToDesktop::UploadCancel {
            upload_id: "up-a".into(),
        })
    );
}
