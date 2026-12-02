//! Seam 1:消息体不落盘。
//!
//! 以真实子进程启动中转,把工作目录 / HOME / TMP 全部指向全新临时目录,
//! 从两头驱动配对、结构快照、镜像、指令与附件上传(开始 / 分块 / 确认 / 结果 / 取消,
//! 含桌面端离线时的路由层拒绝)全套真实协议帧(均含"消息体"),
//! 结束后检查临时目录树里没有产生任何文件,且中转日志里没有任何消息体。

use futures_util::{SinkExt, StreamExt};
use mt_relay_protocol::{
    DesktopToRelay, MirrorMessage, MobileToRelay, RelayToDesktop, RelayToMobile, UploadFailReason,
    PROTOCOL_VERSION,
};
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type WsClient = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// 递归收集目录下所有文件(不含目录本身)。
fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, out);
        } else {
            out.push(path);
        }
    }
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

#[tokio::test]
async fn relay_process_leaves_no_files_behind() {
    // 全新隔离目录:进程 cwd 与所有常见落盘位置都指到这里
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("mt-relay-no-persist-{ts}"));
    let home = root.join("home");
    let tmp = root.join("tmp");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&tmp).unwrap();

    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_mt-relay-server"))
        .current_dir(&root)
        .env("RELAY_BIND", "127.0.0.1")
        .env("RELAY_PORT", "0") // 临时端口,从 stderr 日志解析实际值
        .env("MT_RELAY_DESKTOP_KEY", "no-persist-key")
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("TMP", &tmp)
        .env("TEMP", &tmp)
        .env("TMPDIR", &tmp)
        // 用中转的缺省日志级别:既保证能从日志里解析端口,也让结尾的日志检查口径固定
        .env_remove("RUST_LOG")
        .stderr(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .expect("failed to spawn relay binary");

    // 从 stderr 拿实际端口;之后持续排空管道防止子进程 eprintln 阻塞
    let stderr = child.stderr.take().unwrap();
    let mut reader = std::io::BufReader::new(stderr);
    let port: u16 = {
        let mut port = None;
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap_or(0) > 0 {
            if let Some((_, rest)) = line.trim().split_once("[relay] listening on 127.0.0.1:") {
                port = rest
                    .split_whitespace()
                    .next()
                    .and_then(|p| p.parse().ok());
                break;
            }
            line.clear();
        }
        port.expect("relay did not report listening port")
    };
    // 排空的同时收下其余日志,结尾检查里面没有消息体(子进程退出时管道关闭,线程随之结束)
    let log_drain = std::thread::spawn(move || {
        let mut logs = String::new();
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap_or(0) > 0 {
            logs.push_str(&line);
            line.clear();
        }
        logs
    });

    // ── 驱动带消息体的全套协议流量 ──
    let connect = |path: &'static str| async move {
        let (ws, _) = tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{port}{path}"))
            .await
            .expect("ws connect failed");
        ws
    };

    // 桌面端握手
    let mut desktop = connect("/ws/desktop").await;
    send_json(
        &mut desktop,
        &DesktopToRelay::Hello {
            protocol_version: PROTOCOL_VERSION,
            desktop_key: "no-persist-key".into(),
            desktop_id: None,
            desktop_name: None,
        },
    )
    .await;
    assert!(matches!(
        recv_json::<RelayToDesktop>(&mut desktop).await,
        Some(RelayToDesktop::HelloAck { .. })
    ));
    let _ = recv_json::<RelayToDesktop>(&mut desktop).await; // pairingUpdate

    // 配对
    send_json(&mut desktop, &DesktopToRelay::RequestPairingCode).await;
    let code = match recv_json::<RelayToDesktop>(&mut desktop).await {
        Some(RelayToDesktop::PairingCode { code }) => code,
        other => panic!("expected pairingCode, got {other:?}"),
    };
    let mut mobile = connect("/ws/mobile").await;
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
    let _ = recv_json::<RelayToMobile>(&mut mobile).await; // presence
    let _ = recv_json::<RelayToDesktop>(&mut desktop).await; // pairingUpdate(true)
    let _ = recv_json::<RelayToDesktop>(&mut desktop).await; // snapshot request

    // 镜像订阅 + 携带明文"对话内容"的镜像消息 + 移动端指令
    send_json(
        &mut mobile,
        &MobileToRelay::SubscribePane {
            pane_id: "pane-1".into(),
        },
    )
    .await;
    let _ = recv_json::<RelayToDesktop>(&mut desktop).await; // subscribe
    send_json(
        &mut desktop,
        &DesktopToRelay::MirrorAppend {
            pane_id: "pane-1".into(),
            messages: vec![MirrorMessage {
                seq: 0,
                source: "assistant".into(),
                content: "SECRET-CONVERSATION-BODY-must-not-touch-disk".into(),
                timestamp: String::new(),
                ..Default::default()
            }],
        },
    )
    .await;
    assert!(matches!(
        recv_json::<RelayToMobile>(&mut mobile).await,
        Some(RelayToMobile::MirrorAppend { .. })
    ));
    send_json(
        &mut mobile,
        &MobileToRelay::MobileCommand {
            pane_id: "pane-1".into(),
            command_id: "cmd-1".into(),
            text: "SECRET-COMMAND-must-not-touch-disk".into(),
            attachments: vec![],
        },
    )
    .await;
    assert!(matches!(
        recv_json::<RelayToDesktop>(&mut desktop).await,
        Some(RelayToDesktop::MobileCommand { .. })
    ));

    // 附件上传:开始 → 确认 → 分块(文件字节)→ 确认 → 结果 → 带附件的指令 → 取消
    // (分块内容取 base64 字母表里的字符,形同真实分块)
    let secret_chunk = "SECRETUPLOADCHUNKmustNOTtouchDISKorLOGS0";
    send_json(
        &mut mobile,
        &MobileToRelay::UploadBegin {
            upload_id: "up-1".into(),
            pane_id: "pane-1".into(),
            file_name: "SECRET-FILE-NAME.png".into(),
            mime: "image/png".into(),
            size: 30,
        },
    )
    .await;
    assert!(matches!(
        recv_json::<RelayToDesktop>(&mut desktop).await,
        Some(RelayToDesktop::UploadBegin { .. })
    ));
    let ack = |next_seq| DesktopToRelay::UploadAck {
        upload_id: "up-1".into(),
        ok: true,
        next_seq,
        reason: None,
    };
    send_json(&mut desktop, &ack(0)).await;
    assert!(matches!(
        recv_json::<RelayToMobile>(&mut mobile).await,
        Some(RelayToMobile::UploadAck { next_seq: 0, .. })
    ));
    send_json(
        &mut mobile,
        &MobileToRelay::UploadChunk {
            upload_id: "up-1".into(),
            seq: 0,
            data: secret_chunk.into(),
        },
    )
    .await;
    assert!(matches!(
        recv_json::<RelayToDesktop>(&mut desktop).await,
        Some(RelayToDesktop::UploadChunk { .. })
    ));
    send_json(&mut desktop, &ack(1)).await;
    assert!(matches!(
        recv_json::<RelayToMobile>(&mut mobile).await,
        Some(RelayToMobile::UploadAck { next_seq: 1, .. })
    ));
    send_json(
        &mut desktop,
        &DesktopToRelay::UploadResult {
            upload_id: "up-1".into(),
            ok: false,
            reason: Some(UploadFailReason::RemoteFailed),
            detail: Some("SECRET-REMOTE-ERROR-DETAIL".into()),
        },
    )
    .await;
    assert!(matches!(
        recv_json::<RelayToMobile>(&mut mobile).await,
        Some(RelayToMobile::UploadResult { .. })
    ));
    send_json(
        &mut mobile,
        &MobileToRelay::MobileCommand {
            pane_id: "pane-1".into(),
            command_id: "cmd-2".into(),
            text: "SECRET-COMMAND-WITH-ATTACHMENT".into(),
            attachments: vec!["up-1".into()],
        },
    )
    .await;
    assert!(matches!(
        recv_json::<RelayToDesktop>(&mut desktop).await,
        Some(RelayToDesktop::MobileCommand { .. })
    ));
    send_json(
        &mut mobile,
        &MobileToRelay::UploadCancel {
            upload_id: "up-1".into(),
        },
    )
    .await;
    assert!(matches!(
        recv_json::<RelayToDesktop>(&mut desktop).await,
        Some(RelayToDesktop::UploadCancel { .. })
    ));

    // 桌面端离线后的上传走路由层拒绝:这条路径会打 warn 日志,同样不得带出消息体
    desktop.close(None).await.ok();
    assert!(matches!(
        recv_json::<RelayToMobile>(&mut mobile).await,
        Some(RelayToMobile::Presence {
            desktop_online: false,
            ..
        })
    ));
    send_json(
        &mut mobile,
        &MobileToRelay::UploadBegin {
            upload_id: "up-2".into(),
            pane_id: "pane-1".into(),
            file_name: "SECRET-FILE-NAME-OFFLINE.png".into(),
            mime: "image/png".into(),
            size: 30,
        },
    )
    .await;
    send_json(
        &mut mobile,
        &MobileToRelay::UploadChunk {
            upload_id: "up-2".into(),
            seq: 0,
            data: secret_chunk.into(),
        },
    )
    .await;
    for _ in 0..2 {
        assert!(matches!(
            recv_json::<RelayToMobile>(&mut mobile).await,
            Some(RelayToMobile::UploadAck {
                ok: false,
                reason: Some(UploadFailReason::DesktopOffline),
                ..
            })
        ));
    }

    // 收尾:断开连接,结束进程,检查无残留文件
    mobile.close(None).await.ok();
    tokio::time::sleep(Duration::from_millis(200)).await;
    child.kill().ok();
    let _ = child.wait();

    let mut files = Vec::new();
    collect_files(&root, &mut files);
    assert!(
        files.is_empty(),
        "中转不得写任何文件,发现残留: {files:?}"
    );

    // 日志只记元数据:上面每条带消息体的帧都以 SECRET 开头标记,日志里一个都不能出现
    let logs = log_drain.join().expect("log drain thread panicked");
    assert!(
        logs.contains("desktop connected"),
        "未收集到中转日志,日志检查失去意义: {logs}"
    );
    assert!(!logs.contains("SECRET"), "中转日志不得包含消息体: {logs}");

    std::fs::remove_dir_all(&root).ok();
}
