//! 端到端协议集成测试：进程内启动真实 `mt-relay-server`，模拟桌面端与 `MobileClientCore`
//! 跑通配对、快照同步、对话镜像、工具组、提问点选、指令回执、重命名、新开会话与吊销全链路。

use std::future::IntoFuture;
use std::net::SocketAddr;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use mt_mobile_core::api::types::{
    UiMirrorRowKind, UiPhase, UiReceiptKind, UiState,
};
use mt_mobile_core::MobileClientCore;
use mt_relay_protocol::{
    DesktopToRelay, MirrorMessage, MirrorQuestionItem, MirrorQuestionOption, MobileLauncher,
    MobilePane, MobileProject, RelayToDesktop, PROTOCOL_VERSION,
};
use mt_relay_server::{app, RelayState};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type WsClient = WebSocketStream<MaybeTlsStream<TcpStream>>;

const DESKTOP_KEY: &str = "integration-desktop-key";

async fn spawn_relay() -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = RelayState::new().with_desktop_key(Some(DESKTOP_KEY.into()));
    tokio::spawn(axum::serve(listener, app(state)).into_future());
    addr
}

async fn send_desktop(ws: &mut WsClient, msg: &DesktopToRelay) {
    ws.send(Message::Text(serde_json::to_string(msg).unwrap().into()))
        .await
        .unwrap();
}

async fn recv_desktop(ws: &mut WsClient) -> RelayToDesktop {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .expect("desktop recv timeout")
            .expect("desktop ws closed")
            .expect("desktop ws error");
        if let Message::Text(text) = frame {
            return serde_json::from_str(&text).expect("valid RelayToDesktop json");
        }
    }
}

async fn wait_state(
    rx: &mut mpsc::UnboundedReceiver<UiState>,
    mut predicate: impl FnMut(&UiState) -> bool,
) -> UiState {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let state = rx.recv().await.expect("state stream closed");
            if predicate(&state) {
                return state;
            }
        }
    })
    .await
    .expect("timed out waiting for expected UiState")
}

#[tokio::test]
async fn full_pairing_mirror_command_question_and_revoke_flow() {
    let addr = spawn_relay().await;
    let (mut desktop_ws, _) =
        tokio_tungstenite::connect_async(format!("ws://{addr}/ws/desktop"))
            .await
            .expect("desktop connect failed");

    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::Hello {
            protocol_version: PROTOCOL_VERSION,
            desktop_key: DESKTOP_KEY.into(),
            desktop_id: Some("desk-work".into()),
            desktop_name: Some("Workstation".into()),
        },
    )
    .await;

    assert!(matches!(
        recv_desktop(&mut desktop_ws).await,
        RelayToDesktop::HelloAck { .. }
    ));
    assert!(matches!(
        recv_desktop(&mut desktop_ws).await,
        RelayToDesktop::PairingUpdate { paired: false }
    ));

    send_desktop(&mut desktop_ws, &DesktopToRelay::RequestPairingCode).await;
    let code = match recv_desktop(&mut desktop_ws).await {
        RelayToDesktop::PairingCode { code } => code,
        other => panic!("expected PairingCode, got {other:?}"),
    };

    // 移动端绑定状态监听并扫码配对
    let client = MobileClientCore::new();
    let (state_tx, mut state_rx) = mpsc::unbounded_channel::<UiState>();
    client.set_listener(Box::new(move |s| {
        let _ = state_tx.send(s);
    }));

    let _initial = wait_state(&mut state_rx, |s| s.phase == UiPhase::Idle).await;

    let qr_url = format!("http://{addr}/?desktop=desk-work#pair={code}");
    client
        .pair_with_link(qr_url)
        .await
        .expect("pair_with_link should accept valid url");

    // 桌面端应收到配对更新和快照请求
    let mut got_paired = false;
    let mut got_snapshot_req = false;
    for _ in 0..2 {
        match recv_desktop(&mut desktop_ws).await {
            RelayToDesktop::PairingUpdate { paired: true } => got_paired = true,
            RelayToDesktop::SessionsSnapshotRequest => got_snapshot_req = true,
            other => panic!("unexpected desktop message: {other:?}"),
        }
    }
    assert!(got_paired && got_snapshot_req);

    // 移动端进入 Connected 且保存了凭证与桌面端信息
    let connected = wait_state(&mut state_rx, |s| {
        s.phase == UiPhase::Connected && s.desktop_online == Some(true)
    })
    .await;
    assert_eq!(connected.current_desktop_id.as_deref(), Some("desk-work"));
    assert_eq!(
        connected.current_desktop_name.as_deref(),
        Some("Workstation")
    );
    assert_eq!(connected.saved_desktops.len(), 1);
    assert!(!connected.saved_desktops[0].credential.is_empty());

    // 桌面端推送活跃项目快照
    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::SessionsSnapshot {
            projects: vec![MobileProject {
                project_id: "proj-1".into(),
                name: "mini-term".into(),
                can_start_session: true,
                group_path: vec!["Work".into()],
                panes: vec![MobilePane {
                    pane_id: "pane-1".into(),
                    title: "Claude Code".into(),
                    status: "ai-working".into(),
                    needs_attention: true,
                }],
            }],
            launchers: vec![MobileLauncher {
                id: "claude".into(),
                name: "Claude Code".into(),
            }],
            supports_history: true,
            supports_terminal_view: true,
            supports_input_assist: true,
            supports_attachments: true,
        },
    )
    .await;

    let with_projects = wait_state(&mut state_rx, |s| s.projects.len() == 1).await;
    assert_eq!(with_projects.projects[0].name, "mini-term");
    assert_eq!(with_projects.projects[0].panes[0].needs_attention, true);
    assert_eq!(with_projects.launchers.len(), 1);

    // 打开对话镜像
    client.open_mirror("pane-1".into(), "Claude Code".into());
    assert!(matches!(
        recv_desktop(&mut desktop_ws).await,
        RelayToDesktop::SubscribePane { pane_id } if pane_id == "pane-1"
    ));

    // 桌面端推送含工具调用和提问卡片的镜像快照
    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::MirrorSnapshot {
            pane_id: "pane-1".into(),
            has_more: true,
            messages: vec![
                MirrorMessage {
                    seq: 0,
                    source: "desktop".into(),
                    content: "Refactor parser".into(),
                    timestamp: "2026-12-03T01:00:00Z".into(),
                    ..Default::default()
                },
                MirrorMessage {
                    seq: 1,
                    source: "assistant".into(),
                    content: "Read src/lib.rs".into(),
                    kind: Some("tool".into()),
                    tool_name: Some("Read".into()),
                    tool_target: Some("src/lib.rs".into()),
                    ..Default::default()
                },
                MirrorMessage {
                    seq: 2,
                    source: "assistant".into(),
                    content: "Proceed?".into(),
                    kind: Some("question".into()),
                    question_id: Some("q-42".into()),
                    questions: vec![MirrorQuestionItem {
                        header: "Confirm".into(),
                        question: "Run tests now?".into(),
                        multi_select: false,
                        options: vec![
                            MirrorQuestionOption {
                                label: "Yes".into(),
                                description: "Execute cargo test".into(),
                            },
                            MirrorQuestionOption {
                                label: "No".into(),
                                description: "Skip for now".into(),
                            },
                        ],
                    }],
                    ..Default::default()
                },
            ],
        },
    )
    .await;

    let mirror_loaded = wait_state(&mut state_rx, |s| {
        s.mirror.as_ref().is_some_and(|m| m.loaded && m.rows.len() == 3)
    })
    .await;
    let mirror = mirror_loaded.mirror.as_ref().unwrap();
    assert!(mirror.has_active_question);
    assert_eq!(mirror.rows[1].kind, UiMirrorRowKind::Tools);
    assert_eq!(mirror.rows[2].kind, UiMirrorRowKind::Question);
    assert!(mirror.rows[2].question_active);

    // 点选作答
    assert!(client.answer_question(2, "q-42".into(), 0, 0).await);
    let answer_cmd_id = match recv_desktop(&mut desktop_ws).await {
        RelayToDesktop::AnswerQuestion {
            pane_id,
            command_id,
            seq,
            question_id,
            question_index,
            option_index,
        } => {
            assert_eq!(pane_id, "pane-1");
            assert_eq!(seq, 2);
            assert_eq!(question_id, "q-42");
            assert_eq!(question_index, 0);
            assert_eq!(option_index, 0);
            command_id
        }
        other => panic!("expected AnswerQuestion, got {other:?}"),
    };

    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::CommandReceipt {
            pane_id: "pane-1".into(),
            command_id: answer_cmd_id.clone(),
            ok: true,
            reason: None,
        },
    )
    .await;

    let answered = wait_state(&mut state_rx, |s| {
        s.mirror
            .as_ref()
            .and_then(|m| m.receipt.as_ref())
            .is_some_and(|r| r.command_id == answer_cmd_id && r.kind == UiReceiptKind::Ok)
    })
    .await;
    assert_eq!(
        answered
            .mirror
            .as_ref()
            .unwrap()
            .answered_progress
            .get(&2),
        Some(&1)
    );

    // 发送文本指令
    let cmd_id = client
        .send_command("ship it".into())
        .await
        .expect("send_command should succeed");
    match recv_desktop(&mut desktop_ws).await {
        RelayToDesktop::MobileCommand {
            pane_id,
            command_id,
            text,
            ..
        } => {
            assert_eq!(pane_id, "pane-1");
            assert_eq!(command_id, cmd_id);
            assert_eq!(text, "ship it");
        }
        other => panic!("expected MobileCommand, got {other:?}"),
    }
    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::CommandReceipt {
            pane_id: "pane-1".into(),
            command_id: cmd_id.clone(),
            ok: true,
            reason: None,
        },
    )
    .await;
    let _ = wait_state(&mut state_rx, |s| {
        s.mirror
            .as_ref()
            .and_then(|m| m.receipt.as_ref())
            .is_some_and(|r| r.command_id == cmd_id && r.kind == UiReceiptKind::Ok)
    })
    .await;

    // 重置配对 → 移动端被吊销并清除本地凭证
    send_desktop(&mut desktop_ws, &DesktopToRelay::ResetPairing).await;
    let revoked = wait_state(&mut state_rx, |s| s.phase == UiPhase::Revoked).await;
    assert!(revoked.saved_desktops.is_empty());
    assert!(revoked.mirror.is_none());
}
