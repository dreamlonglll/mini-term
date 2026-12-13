//! 端到端协议集成测试：进程内启动真实 `mt-relay-server`，模拟桌面端与 `MobileClientCore`
//! 跑通配对、快照同步、对话镜像、工具组、提问点选、指令回执、重命名、新开会话与吊销全链路。

use std::future::IntoFuture;
use std::net::SocketAddr;
use std::time::Duration;

use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use mt_mobile_core::api::types::{
    UiAssistFailReason, UiAttachmentState, UiMirrorRowKind, UiMirrorViewMode, UiPhase,
    UiReceiptKind, UiState, UiTerminalKey, UiUploadFileInput,
};
use mt_mobile_core::{MobileClientCore, IDLE_TIMEOUT_ERROR};
use mt_relay_protocol::{
    DesktopToRelay, MirrorMessage, MirrorQuestionItem, MirrorQuestionOption, MobileHistorySession,
    MobileLauncher, MobilePane, MobileProject, MobileProjectFile, MobileSkillItem, RelayToDesktop,
    TerminalKey, TerminalLine, TerminalSpan, PROTOCOL_VERSION, UPLOAD_CHUNK_BYTES,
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
    let (mut desktop_ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws/desktop"))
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
                    done_seq: 0,
                    session_kind: None,
                    driver: None,
                }],
            }],
            launchers: vec![MobileLauncher {
                id: "claude".into(),
                name: "Claude Code".into(),
            }],
            gui_drivers: vec![],
            supports_history: true,
            supports_terminal_view: true,
            supports_input_assist: true,
            supports_attachments: true,
            supports_question_batch: true,
            supports_agent_sessions: true,
            supports_terminal_stream: false,
        },
    )
    .await;

    let with_projects = wait_state(&mut state_rx, |s| s.projects.len() == 1).await;
    assert_eq!(with_projects.projects[0].name, "mini-term");
    assert!(with_projects.projects[0].panes[0].needs_attention);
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
                        allow_other: false,
                        placeholder: None,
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
        s.mirror
            .as_ref()
            .is_some_and(|m| m.loaded && m.rows.len() == 3)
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
        answered.mirror.as_ref().unwrap().answered_progress.get(&2),
        Some(&1)
    );

    // 发送文本指令
    let cmd_id = client
        .send_command("ship it".into(), Vec::new())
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

#[tokio::test]
async fn stage2_terminal_history_assist_and_chunked_upload_flow() {
    let addr = spawn_relay().await;
    let (mut desktop_ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws/desktop"))
        .await
        .expect("desktop connect failed");

    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::Hello {
            protocol_version: PROTOCOL_VERSION,
            desktop_key: DESKTOP_KEY.into(),
            desktop_id: Some("desk-s2".into()),
            desktop_name: Some("Stage2Box".into()),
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

    let client = MobileClientCore::new();
    let (state_tx, mut state_rx) = mpsc::unbounded_channel::<UiState>();
    client.set_listener(Box::new(move |s| {
        let _ = state_tx.send(s);
    }));
    let _ = wait_state(&mut state_rx, |s| s.phase == UiPhase::Idle).await;

    client
        .pair_with_link(format!("http://{addr}/?desktop=desk-s2#pair={code}"))
        .await
        .unwrap();
    for _ in 0..2 {
        let _ = recv_desktop(&mut desktop_ws).await;
    }
    let _ = wait_state(&mut state_rx, |s| {
        s.phase == UiPhase::Connected && s.desktop_online == Some(true)
    })
    .await;

    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::SessionsSnapshot {
            projects: vec![MobileProject {
                project_id: "proj-s2".into(),
                name: "mini-term".into(),
                can_start_session: true,
                group_path: vec![],
                panes: vec![MobilePane {
                    pane_id: "pane-s2".into(),
                    title: "Codex".into(),
                    status: "ai-working".into(),
                    needs_attention: true,
                    done_seq: 0,
                    session_kind: None,
                    driver: None,
                }],
            }],
            launchers: vec![MobileLauncher {
                id: "codex".into(),
                name: "Codex".into(),
            }],
            gui_drivers: vec![],
            supports_history: true,
            supports_terminal_view: true,
            supports_input_assist: true,
            supports_attachments: true,
            supports_question_batch: true,
            supports_agent_sessions: true,
            supports_terminal_stream: false,
        },
    )
    .await;
    let _ = wait_state(&mut state_rx, |s| s.projects.len() == 1).await;

    // 1) 实时终端视图：打开镜像 → 切到终端 → 接收快照 → 发送应急键 KeyY → 切回对话
    client.open_mirror("pane-s2".into(), "Codex".into());
    assert!(matches!(
        recv_desktop(&mut desktop_ws).await,
        RelayToDesktop::SubscribePane { pane_id } if pane_id == "pane-s2"
    ));

    client.set_mirror_view_mode(UiMirrorViewMode::Terminal);
    assert!(matches!(
        recv_desktop(&mut desktop_ws).await,
        RelayToDesktop::SubscribeTerminal { pane_id } if pane_id == "pane-s2"
    ));

    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::TerminalScreen {
            pane_id: "pane-s2".into(),
            cols: 80,
            rows: 24,
            cursor_row: 0,
            cursor_col: 12,
            cursor_visible: true,
            alt_screen: true,
            lines: vec![TerminalLine {
                wrapped: false,
                spans: vec![TerminalSpan {
                    text: "Allow tool? [y/n]".into(),
                    fg: Some("ansi:11".into()),
                    bg: None,
                    bold: true,
                    dim: false,
                    inverse: false,
                }],
            }],
        },
    )
    .await;

    let term_state = wait_state(&mut state_rx, |s| {
        s.mirror
            .as_ref()
            .and_then(|m| m.terminal_screen.as_ref())
            .is_some()
    })
    .await;
    let screen = term_state
        .mirror
        .as_ref()
        .unwrap()
        .terminal_screen
        .as_ref()
        .unwrap();
    assert_eq!(screen.cols, 80);
    assert!(screen.alt_screen);
    assert_eq!(screen.lines[0].spans[0].text, "Allow tool? [y/n]");

    assert!(client.send_terminal_key(UiTerminalKey::KeyY).await);
    let key_cmd_id = match recv_desktop(&mut desktop_ws).await {
        RelayToDesktop::SendTerminalKey {
            pane_id,
            command_id,
            key,
        } => {
            assert_eq!(pane_id, "pane-s2");
            assert_eq!(key, TerminalKey::KeyY);
            command_id
        }
        other => panic!("expected SendTerminalKey, got {other:?}"),
    };
    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::CommandReceipt {
            pane_id: "pane-s2".into(),
            command_id: key_cmd_id,
            ok: true,
            reason: None,
        },
    )
    .await;

    client.set_mirror_view_mode(UiMirrorViewMode::Chat);
    assert!(matches!(
        recv_desktop(&mut desktop_ws).await,
        RelayToDesktop::UnsubscribeTerminal { pane_id } if pane_id == "pane-s2"
    ));

    // 2) 输入辅助：@ 文件引用 + / 技能补全（带 Codex `$` prefix）
    client.request_project_files("pane-s2".into(), "src/".into());
    let files_req_id = match recv_desktop(&mut desktop_ws).await {
        RelayToDesktop::RequestProjectFiles {
            request_id,
            pane_id,
            query,
        } => {
            assert_eq!(pane_id, "pane-s2");
            assert_eq!(query, "src/");
            request_id
        }
        other => panic!("expected RequestProjectFiles, got {other:?}"),
    };
    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::ProjectFiles {
            request_id: files_req_id,
            pane_id: "pane-s2".into(),
            ok: true,
            files: vec![MobileProjectFile {
                path: "src/main.rs".into(),
            }],
            truncated: false,
            reason: None,
        },
    )
    .await;
    let files_state = wait_state(&mut state_rx, |s| {
        s.assist
            .files
            .as_ref()
            .is_some_and(|f| !f.loading && f.files.len() == 1)
    })
    .await;
    assert_eq!(
        files_state.assist.files.as_ref().unwrap().files[0].path,
        "src/main.rs"
    );

    client.request_project_skills("pane-s2".into(), false);
    let skills_req_id = match recv_desktop(&mut desktop_ws).await {
        RelayToDesktop::RequestProjectSkills {
            request_id,
            pane_id,
        } => {
            assert_eq!(pane_id, "pane-s2");
            request_id
        }
        other => panic!("expected RequestProjectSkills, got {other:?}"),
    };
    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::ProjectSkills {
            request_id: skills_req_id,
            pane_id: "pane-s2".into(),
            ok: true,
            prefix: "$".into(),
            skills: vec![MobileSkillItem {
                name: "tdd".into(),
                description: "Test-driven development".into(),
                source: "user".into(),
            }],
            reason: None,
        },
    )
    .await;
    let skills_state = wait_state(&mut state_rx, |s| {
        s.assist
            .skills
            .as_ref()
            .is_some_and(|sk| sk.loaded && sk.skills.len() == 1)
    })
    .await;
    assert_eq!(skills_state.assist.skills.as_ref().unwrap().prefix, "$");

    // 3) 多块 256KiB 停等流式附件上传 + 纯附件空文本指令发送 + 回执清理
    let tmp_dir = std::env::temp_dir().join("mt-mobile-stage2-int");
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let payload: Vec<u8> = (0..(UPLOAD_CHUNK_BYTES + 1234))
        .map(|i| (i % 251) as u8)
        .collect();
    let file_path = tmp_dir.join(format!("blob-{}.bin", uuid::Uuid::new_v4()));
    std::fs::write(&file_path, &payload).unwrap();

    client.add_attachments(
        "pane-s2".into(),
        vec![UiUploadFileInput {
            local_path: file_path.to_string_lossy().into(),
            name: "blob.bin".into(),
            mime: "application/octet-stream".into(),
        }],
    );

    let upload_id = match recv_desktop(&mut desktop_ws).await {
        RelayToDesktop::UploadBegin {
            upload_id,
            pane_id,
            file_name,
            size,
            ..
        } => {
            assert_eq!(pane_id, "pane-s2");
            assert_eq!(file_name, "blob.bin");
            assert_eq!(size, payload.len() as u64);
            upload_id
        }
        other => panic!("expected UploadBegin, got {other:?}"),
    };

    // Ack begin -> 收到第 0 块
    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::UploadAck {
            upload_id: upload_id.clone(),
            ok: true,
            next_seq: 0,
            reason: None,
        },
    )
    .await;
    let mut reconstructed = Vec::new();
    match recv_desktop(&mut desktop_ws).await {
        RelayToDesktop::UploadChunk {
            upload_id: uid,
            seq,
            data,
        } => {
            assert_eq!(uid, upload_id);
            assert_eq!(seq, 0);
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(data)
                .unwrap();
            assert_eq!(decoded.len(), UPLOAD_CHUNK_BYTES);
            reconstructed.extend_from_slice(&decoded);
        }
        other => panic!("expected UploadChunk 0, got {other:?}"),
    }

    // Ack chunk 0 -> 收到第 1 块
    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::UploadAck {
            upload_id: upload_id.clone(),
            ok: true,
            next_seq: 1,
            reason: None,
        },
    )
    .await;
    match recv_desktop(&mut desktop_ws).await {
        RelayToDesktop::UploadChunk {
            upload_id: uid,
            seq,
            data,
        } => {
            assert_eq!(uid, upload_id);
            assert_eq!(seq, 1);
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(data)
                .unwrap();
            assert_eq!(decoded.len(), 1234);
            reconstructed.extend_from_slice(&decoded);
        }
        other => panic!("expected UploadChunk 1, got {other:?}"),
    }
    assert_eq!(reconstructed, payload);

    // Ack chunk 1 + UploadResult(ok) -> 附件就绪
    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::UploadAck {
            upload_id: upload_id.clone(),
            ok: true,
            next_seq: 2,
            reason: None,
        },
    )
    .await;
    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::UploadResult {
            upload_id: upload_id.clone(),
            ok: true,
            reason: None,
            detail: None,
        },
    )
    .await;

    let ready_state = wait_state(&mut state_rx, |s| {
        s.attachments_by_pane
            .get("pane-s2")
            .and_then(|v| v.first())
            .is_some_and(|a| a.state == UiAttachmentState::Ready)
    })
    .await;
    let ready_uid = ready_state.attachments_by_pane["pane-s2"][0]
        .upload_id
        .clone();
    assert_eq!(ready_uid, upload_id);

    // 纯附件空文本发送指令
    let attach_cmd_id = client
        .send_command(String::new(), vec![upload_id.clone()])
        .await
        .expect("attachment-only send should succeed");
    match recv_desktop(&mut desktop_ws).await {
        RelayToDesktop::MobileCommand {
            pane_id,
            command_id,
            text,
            attachments,
        } => {
            assert_eq!(pane_id, "pane-s2");
            assert_eq!(command_id, attach_cmd_id);
            assert!(text.is_empty());
            assert_eq!(attachments, vec![upload_id.clone()]);
        }
        other => panic!("expected MobileCommand with attachment, got {other:?}"),
    }
    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::CommandReceipt {
            pane_id: "pane-s2".into(),
            command_id: attach_cmd_id,
            ok: true,
            reason: None,
        },
    )
    .await;
    let _ = wait_state(&mut state_rx, |s| {
        !s.attachments_by_pane.contains_key("pane-s2")
    })
    .await;
    let _ = std::fs::remove_file(file_path);

    // 4) 历史会话列表 → 只读正文分页 → 续接历史会话并自动进入新 pane 镜像
    client.close_mirror();
    assert!(matches!(
        recv_desktop(&mut desktop_ws).await,
        RelayToDesktop::UnsubscribePane { pane_id } if pane_id == "pane-s2"
    ));

    client.open_project_history("proj-s2".into(), "mini-term".into());
    let hist_req = match recv_desktop(&mut desktop_ws).await {
        RelayToDesktop::RequestSessionHistory {
            request_id,
            project_id,
        } => {
            assert_eq!(project_id, "proj-s2");
            request_id
        }
        other => panic!("expected RequestSessionHistory, got {other:?}"),
    };
    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::SessionHistory {
            request_id: hist_req,
            project_id: "proj-s2".into(),
            ok: true,
            sessions: vec![MobileHistorySession {
                session_id: "sess-9".into(),
                agent: "claude".into(),
                agent_label: "Claude Code".into(),
                title: "Fix scroll bug".into(),
                timestamp: "2026-12-03T02:00:00Z".into(),
                can_resume: true,
                live_pane_id: None,
            }],
            reason: None,
        },
    )
    .await;
    let hist_state = wait_state(&mut state_rx, |s| {
        s.history_list
            .as_ref()
            .is_some_and(|h| !h.loading && h.sessions.len() == 1)
    })
    .await;
    let sess = hist_state.history_list.as_ref().unwrap().sessions[0].clone();

    client.open_history_preview("proj-s2".into(), "mini-term".into(), sess.clone());
    let content_req = match recv_desktop(&mut desktop_ws).await {
        RelayToDesktop::RequestSessionContent {
            request_id,
            before_seq,
            ..
        } => {
            assert_eq!(before_seq, None);
            request_id
        }
        other => panic!("expected RequestSessionContent, got {other:?}"),
    };
    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::SessionContent {
            request_id: content_req,
            project_id: "proj-s2".into(),
            session_id: "sess-9".into(),
            ok: true,
            has_more: true,
            messages: vec![MirrorMessage {
                seq: 10,
                source: "assistant".into(),
                content: "Recent reply".into(),
                ..Default::default()
            }],
            reason: None,
        },
    )
    .await;
    let _ = wait_state(&mut state_rx, |s| {
        s.history_preview
            .as_ref()
            .is_some_and(|p| p.loaded && p.rows.len() == 1 && p.has_more)
    })
    .await;

    // 翻页加载更早消息
    client.load_older_history_preview();
    let older_req = match recv_desktop(&mut desktop_ws).await {
        RelayToDesktop::RequestSessionContent {
            request_id,
            before_seq,
            ..
        } => {
            assert_eq!(before_seq, Some(10));
            request_id
        }
        other => panic!("expected older RequestSessionContent, got {other:?}"),
    };
    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::SessionContent {
            request_id: older_req,
            project_id: "proj-s2".into(),
            session_id: "sess-9".into(),
            ok: true,
            has_more: false,
            messages: vec![MirrorMessage {
                seq: 5,
                source: "desktop".into(),
                content: "Earlier prompt".into(),
                ..Default::default()
            }],
            reason: None,
        },
    )
    .await;
    let _ = wait_state(&mut state_rx, |s| {
        s.history_preview
            .as_ref()
            .is_some_and(|p| !p.loading_older && p.rows.len() == 2 && !p.has_more)
    })
    .await;

    // 续接历史会话 -> 收到回执 + SessionsDelta -> 自动打开新 pane 镜像并标绿历史条目
    assert!(
        client
            .resume_ai_session("proj-s2".into(), "mini-term".into(), sess)
            .await
    );
    let resume_req = match recv_desktop(&mut desktop_ws).await {
        RelayToDesktop::ResumeAiSession {
            request_id,
            project_id,
            agent,
            session_id,
        } => {
            assert_eq!(project_id, "proj-s2");
            assert_eq!(agent, "claude");
            assert_eq!(session_id, "sess-9");
            request_id
        }
        other => panic!("expected ResumeAiSession, got {other:?}"),
    };
    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::StartSessionReceipt {
            request_id: resume_req,
            ok: true,
            pane_id: Some("pane-resumed".into()),
            reason: None,
        },
    )
    .await;
    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::SessionsDelta {
            upserts: vec![MobileProject {
                project_id: "proj-s2".into(),
                name: "mini-term".into(),
                can_start_session: true,
                group_path: vec![],
                panes: vec![
                    MobilePane {
                        pane_id: "pane-s2".into(),
                        title: "Codex".into(),
                        status: "ai-idle".into(),
                        needs_attention: false,
                        done_seq: 0,
                        session_kind: None,
                        driver: None,
                    },
                    MobilePane {
                        pane_id: "pane-resumed".into(),
                        title: "Fix scroll bug".into(),
                        status: "ai-idle".into(),
                        needs_attention: false,
                        done_seq: 0,
                        session_kind: None,
                        driver: None,
                    },
                ],
            }],
            removed_project_ids: vec![],
        },
    )
    .await;

    assert!(matches!(
        recv_desktop(&mut desktop_ws).await,
        RelayToDesktop::SubscribePane { pane_id } if pane_id == "pane-resumed"
    ));
    let resumed_state = wait_state(&mut state_rx, |s| {
        s.mirror
            .as_ref()
            .is_some_and(|m| m.pane_id == "pane-resumed")
    })
    .await;
    assert!(resumed_state.history_preview.is_none());
    assert_eq!(
        resumed_state.history_list.as_ref().unwrap().sessions[0]
            .live_pane_id
            .as_deref(),
        Some("pane-resumed")
    );
}

#[tokio::test]
async fn assist_converges_on_link_loss_and_terminal_mode_falls_back_on_legacy_snapshot() {
    let addr = spawn_relay().await;
    let base_http = format!("http://{addr}");
    let desktop_ws_url = format!("ws://{addr}/ws/desktop");
    let (mut desktop_ws, _) = tokio_tungstenite::connect_async(&desktop_ws_url)
        .await
        .expect("desktop connect failed");

    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::Hello {
            protocol_version: PROTOCOL_VERSION,
            desktop_key: DESKTOP_KEY.into(),
            desktop_id: Some("desk-s2-edge".into()),
            desktop_name: Some("Edge Desktop".into()),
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

    let client = MobileClientCore::new();
    let (state_tx, mut state_rx) = mpsc::unbounded_channel();
    client.set_listener(Box::new(move |st| {
        let _ = state_tx.send(st);
    }));
    client.bootstrap(vec![], None);
    client
        .pair_with_link(format!("{base_http}/?desktop=desk-s2-edge#pair={code}"))
        .await
        .expect("pair link should parse");

    assert!(matches!(
        recv_desktop(&mut desktop_ws).await,
        RelayToDesktop::PairingUpdate { paired: true }
    ));
    assert!(matches!(
        recv_desktop(&mut desktop_ws).await,
        RelayToDesktop::SessionsSnapshotRequest
    ));

    let project = MobileProject {
        project_id: "proj-edge".into(),
        name: "edge".into(),
        can_start_session: true,
        group_path: vec![],
        panes: vec![MobilePane {
            pane_id: "pane-edge".into(),
            title: "Claude".into(),
            status: "ai-idle".into(),
            needs_attention: false,
            done_seq: 0,
            session_kind: None,
            driver: None,
        }],
    };
    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::SessionsSnapshot {
            projects: vec![project.clone()],
            launchers: vec![],
            gui_drivers: vec![],
            supports_history: true,
            supports_terminal_view: true,
            supports_input_assist: true,
            supports_attachments: true,
            supports_question_batch: true,
            supports_agent_sessions: true,
            supports_terminal_stream: false,
        },
    )
    .await;
    let _ = wait_state(&mut state_rx, |s| {
        s.phase == UiPhase::Connected && s.supports_terminal_view && s.supports_input_assist
    })
    .await;

    // 打开镜像、切终端视图，并触发技能补全但不回复（模拟断线时在途）
    client.open_mirror("pane-edge".into(), "Claude".into());
    assert!(matches!(
        recv_desktop(&mut desktop_ws).await,
        RelayToDesktop::SubscribePane { pane_id } if pane_id == "pane-edge"
    ));
    client.set_mirror_view_mode(UiMirrorViewMode::Terminal);
    assert!(matches!(
        recv_desktop(&mut desktop_ws).await,
        RelayToDesktop::SubscribeTerminal { pane_id } if pane_id == "pane-edge"
    ));
    client.request_project_skills("pane-edge".into(), false);
    assert!(matches!(
        recv_desktop(&mut desktop_ws).await,
        RelayToDesktop::RequestProjectSkills { pane_id, .. } if pane_id == "pane-edge"
    ));
    let _ = wait_state(&mut state_rx, |s| {
        s.assist.skills.as_ref().is_some_and(|sk| sk.loading)
            && s.mirror
                .as_ref()
                .is_some_and(|m| m.view_mode == UiMirrorViewMode::Terminal)
    })
    .await;

    // 主动断开重连（teardown_connection(true)）：在途补全必须立刻收敛，不能永远卡在 loading=true
    client.refresh_sessions();
    let lost_state = wait_state(&mut state_rx, |s| {
        s.assist
            .skills
            .as_ref()
            .is_some_and(|sk| !sk.loading && sk.error == Some(UiAssistFailReason::DesktopOffline))
    })
    .await;
    assert!(!lost_state.assist.skills.as_ref().unwrap().loaded);

    // 消费旧连接退订并等到新连接发来的 SessionsSnapshotRequest
    loop {
        match recv_desktop(&mut desktop_ws).await {
            RelayToDesktop::SessionsSnapshotRequest => break,
            RelayToDesktop::UnsubscribePane { .. } | RelayToDesktop::UnsubscribeTerminal { .. } => {
                continue
            }
            other => panic!("unexpected message during reconnect: {other:?}"),
        }
    }

    // 重连后下发 supports_terminal_view=false 的快照：应自动回退回 Chat 视图且不发 SubscribeTerminal
    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::SessionsSnapshot {
            projects: vec![project],
            launchers: vec![],
            gui_drivers: vec![],
            supports_history: false,
            supports_terminal_view: false,
            supports_input_assist: true,
            supports_attachments: false,
            supports_question_batch: false,
            supports_agent_sessions: false,
            supports_terminal_stream: false,
        },
    )
    .await;
    assert!(matches!(
        recv_desktop(&mut desktop_ws).await,
        RelayToDesktop::SubscribePane { pane_id } if pane_id == "pane-edge"
    ));

    let recovered = wait_state(&mut state_rx, |s| {
        s.phase == UiPhase::Connected
            && !s.supports_terminal_view
            && s.mirror
                .as_ref()
                .is_some_and(|m| m.view_mode == UiMirrorViewMode::Chat)
    })
    .await;
    assert!(recovered.mirror.as_ref().unwrap().terminal_screen.is_none());

    // 再次请求技能补全（force=false）：此前断线已收敛，本次必须正常重发而非被 loading=true 挡住
    client.request_project_skills("pane-edge".into(), false);
    let skill_req = match recv_desktop(&mut desktop_ws).await {
        RelayToDesktop::RequestProjectSkills {
            request_id,
            pane_id,
        } => {
            assert_eq!(pane_id, "pane-edge");
            request_id
        }
        other => panic!("expected re-fetched RequestProjectSkills, got {other:?}"),
    };
    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::ProjectSkills {
            request_id: skill_req,
            pane_id: "pane-edge".into(),
            ok: true,
            prefix: "/".into(),
            skills: vec![MobileSkillItem {
                name: "review".into(),
                description: "Review PR".into(),
                source: "project".into(),
            }],
            reason: None,
        },
    )
    .await;
    let skills_ok = wait_state(&mut state_rx, |s| {
        s.assist
            .skills
            .as_ref()
            .is_some_and(|sk| sk.loaded && !sk.loading && sk.skills.len() == 1)
    })
    .await;
    assert_eq!(
        skills_ok.assist.skills.as_ref().unwrap().skills[0].name,
        "review"
    );
}

#[tokio::test]
async fn miniterm_deeplink_opens_pane_in_place_and_resume_preserves_inflight_upload() {
    let addr = spawn_relay().await;
    let base_http = format!("http://{addr}");
    let (mut desktop_ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws/desktop"))
        .await
        .expect("desktop connect failed");

    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::Hello {
            protocol_version: PROTOCOL_VERSION,
            desktop_key: DESKTOP_KEY.into(),
            desktop_id: Some("desk-dl".into()),
            desktop_name: Some("DeepLinkBox".into()),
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

    let client = MobileClientCore::new();
    let (state_tx, mut state_rx) = mpsc::unbounded_channel::<UiState>();
    client.set_listener(Box::new(move |s| {
        let _ = state_tx.send(s);
    }));
    let _ = wait_state(&mut state_rx, |s| s.phase == UiPhase::Idle).await;

    client
        .pair_with_link(format!("{base_http}/?desktop=desk-dl#pair={code}"))
        .await
        .expect("pair link should parse");
    for _ in 0..2 {
        let _ = recv_desktop(&mut desktop_ws).await;
    }

    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::SessionsSnapshot {
            projects: vec![MobileProject {
                project_id: "proj-dl".into(),
                name: "mini-term".into(),
                can_start_session: true,
                group_path: vec![],
                panes: vec![MobilePane {
                    pane_id: "pane-dl".into(),
                    title: "Claude".into(),
                    status: "ai-idle".into(),
                    needs_attention: true,
                    done_seq: 0,
                    session_kind: None,
                    driver: None,
                }],
            }],
            launchers: vec![],
            gui_drivers: vec![],
            supports_history: true,
            supports_terminal_view: true,
            supports_input_assist: true,
            supports_attachments: true,
            supports_question_batch: true,
            supports_agent_sessions: true,
            supports_terminal_stream: false,
        },
    )
    .await;
    let _ = wait_state(&mut state_rx, |s| {
        s.phase == UiPhase::Connected && s.projects.len() == 1
    })
    .await;

    // 1) 同桌面已连接时触发 miniterm:// 深链：不断开 WS，直接订阅目标 pane 打开镜像
    let encoded_inner = format!("http%3A%2F%2F{addr}%2F%3Fdesktop%3Ddesk-dl%23pane%3Dpane-dl");
    client
        .pair_with_link(format!("miniterm://open?url={encoded_inner}"))
        .await
        .expect("miniterm deeplink should succeed");

    assert!(matches!(
        recv_desktop(&mut desktop_ws).await,
        RelayToDesktop::SubscribePane { pane_id } if pane_id == "pane-dl"
    ));
    let opened = wait_state(&mut state_rx, |s| {
        s.phase == UiPhase::Connected && s.mirror.as_ref().is_some_and(|m| m.pane_id == "pane-dl")
    })
    .await;
    assert_eq!(opened.mirror.as_ref().unwrap().title, "Claude");

    // 2) 附件在途上传时从外部选择器返回（background_ms >= 30s）：不得强拆健康连接打断上传
    let tmp_path =
        std::env::temp_dir().join(format!("mt_resume_upload_{}.txt", std::process::id()));
    std::fs::write(&tmp_path, b"hello resume upload").expect("write temp file");

    client.add_attachments(
        "pane-dl".into(),
        vec![UiUploadFileInput {
            local_path: tmp_path.to_string_lossy().into_owned(),
            name: "note.txt".into(),
            mime: "text/plain".into(),
        }],
    );

    let upload_id = match recv_desktop(&mut desktop_ws).await {
        RelayToDesktop::UploadBegin { upload_id, .. } => upload_id,
        other => panic!("expected UploadBegin, got {other:?}"),
    };
    let _ = wait_state(&mut state_rx, |s| {
        s.attachments_by_pane
            .get("pane-dl")
            .and_then(|list| list.first())
            .is_some_and(|a| a.state == UiAttachmentState::Uploading)
    })
    .await;

    client.on_app_resumed(45_000);
    // 已连接且有在途上传时下拉刷新同样不得拆连接
    client.refresh_sessions();

    // 桌面端确认 begin → chunk → result：若连接被拆，这里会失败或收到重连请求
    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::UploadAck {
            upload_id: upload_id.clone(),
            ok: true,
            next_seq: 0,
            reason: None,
        },
    )
    .await;
    assert!(matches!(
        recv_desktop(&mut desktop_ws).await,
        RelayToDesktop::UploadChunk { upload_id: uid, seq: 0, .. } if uid == upload_id
    ));
    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::UploadAck {
            upload_id: upload_id.clone(),
            ok: true,
            next_seq: 1,
            reason: None,
        },
    )
    .await;
    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::UploadResult {
            upload_id: upload_id.clone(),
            ok: true,
            reason: None,
            detail: None,
        },
    )
    .await;

    let ready = wait_state(&mut state_rx, |s| {
        s.phase == UiPhase::Connected
            && s.attachments_by_pane
                .get("pane-dl")
                .and_then(|list| list.first())
                .is_some_and(|a| a.state == UiAttachmentState::Ready)
    })
    .await;
    assert_eq!(ready.attachments_by_pane["pane-dl"][0].upload_id, upload_id);

    let _ = std::fs::remove_file(&tmp_path);
}

/// 读空闲看门狗：中转的 Ping 周期调到远超客户端空闲时限（等价于链路静默中断、
/// 半开连接下 `stream.next()` 永久挂起），客户端必须自行判定断线、带固定文案走
/// `WsClosed` → 退避重连，并自动回到 Connected。
#[tokio::test]
async fn idle_watchdog_drops_silent_link_and_reconnects() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let relay_state = RelayState::new()
        .with_desktop_key(Some(DESKTOP_KEY.into()))
        .with_heartbeat(Duration::from_secs(60), Duration::from_secs(120));
    tokio::spawn(axum::serve(listener, app(relay_state)).into_future());

    let (mut desktop_ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws/desktop"))
        .await
        .expect("desktop connect failed");
    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::Hello {
            protocol_version: PROTOCOL_VERSION,
            desktop_key: DESKTOP_KEY.into(),
            desktop_id: Some("desk-idle".into()),
            desktop_name: Some("Idle Box".into()),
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

    let client = MobileClientCore::with_idle_timeout(Duration::from_millis(600));
    let (state_tx, mut state_rx) = mpsc::unbounded_channel::<UiState>();
    client.set_listener(Box::new(move |s| {
        let _ = state_tx.send(s);
    }));
    let _ = wait_state(&mut state_rx, |s| s.phase == UiPhase::Idle).await;

    client
        .pair_with_link(format!("http://{addr}/?desktop=desk-idle#pair={code}"))
        .await
        .expect("pair link should parse");
    let mut got_snapshot_req = false;
    for _ in 0..2 {
        if matches!(
            recv_desktop(&mut desktop_ws).await,
            RelayToDesktop::SessionsSnapshotRequest
        ) {
            got_snapshot_req = true;
        }
    }
    assert!(got_snapshot_req);
    let _ = wait_state(&mut state_rx, |s| {
        s.phase == UiPhase::Connected && s.desktop_online == Some(true)
    })
    .await;

    // 此后中转与桌面端都不再发任何帧：看门狗到点按断线处理，进入退避重连并带上固定文案
    let dropped = wait_state(&mut state_rx, |s| {
        s.last_error.as_deref() == Some(IDLE_TIMEOUT_ERROR)
    })
    .await;
    assert_eq!(dropped.phase, UiPhase::Reconnecting);
    assert_eq!(dropped.current_desktop_id.as_deref(), Some("desk-idle"));

    // 退避到点后用已存凭证自动重连：回到 Connected，握手成功清掉错误文案
    let recovered = wait_state(&mut state_rx, |s| {
        s.phase == UiPhase::Connected && s.last_error.is_none()
    })
    .await;
    assert_eq!(recovered.current_desktop_id.as_deref(), Some("desk-idle"));
    assert_eq!(recovered.saved_desktops.len(), 1);

    // 桌面端侧也能看到这是一条新连接：中转为重连上来的移动端再要一次快照
    loop {
        match recv_desktop(&mut desktop_ws).await {
            RelayToDesktop::SessionsSnapshotRequest => break,
            RelayToDesktop::PairingUpdate { .. } => continue,
            other => panic!("unexpected desktop message after reconnect: {other:?}"),
        }
    }
}

#[tokio::test]
async fn terminal_stream_subscribe_reset_data_ack_scroll_and_unsubscribe() {
    use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
    use base64::Engine as _;

    let addr = spawn_relay().await;
    let (mut desktop_ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws/desktop"))
        .await
        .expect("desktop connect failed");

    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::Hello {
            protocol_version: PROTOCOL_VERSION,
            desktop_key: DESKTOP_KEY.into(),
            desktop_id: Some("desk-stream".into()),
            desktop_name: Some("StreamPC".into()),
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

    let client = MobileClientCore::new();
    let (state_tx, mut state_rx) = mpsc::unbounded_channel::<UiState>();
    client.set_listener(Box::new(move |s| {
        let _ = state_tx.send(s);
    }));
    let (tick_tx, mut tick_rx) = mpsc::unbounded_channel::<i64>();
    client.subscribe_terminal_ticks(Box::new(move |tick| tick_tx.send(tick).is_ok()));
    let _ = wait_state(&mut state_rx, |s| s.phase == UiPhase::Idle).await;

    client
        .pair_with_link(format!("http://{addr}/?desktop=desk-stream#pair={code}"))
        .await
        .expect("pair link");
    for _ in 0..2 {
        let _ = recv_desktop(&mut desktop_ws).await;
    }

    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::SessionsSnapshot {
            projects: vec![MobileProject {
                project_id: "proj-s".into(),
                name: "StreamRepo".into(),
                can_start_session: true,
                group_path: vec![],
                panes: vec![MobilePane {
                    pane_id: "pane-stream".into(),
                    title: "Claude".into(),
                    status: "ai-idle".into(),
                    needs_attention: false,
                    done_seq: 0,
                    session_kind: None,
                    driver: None,
                }],
            }],
            launchers: vec![],
            gui_drivers: vec![],
            supports_history: true,
            supports_terminal_view: true,
            supports_input_assist: true,
            supports_attachments: true,
            supports_question_batch: true,
            supports_agent_sessions: true,
            supports_terminal_stream: true,
        },
    )
    .await;
    let ready = wait_state(&mut state_rx, |s| {
        s.phase == UiPhase::Connected && s.supports_terminal_stream
    })
    .await;
    assert!(ready.supports_terminal_stream);

    // 打开镜像并切入终端视图 → 桌面应收到 SubscribeTerminalStream（无 resume）
    client.open_mirror("pane-stream".into(), "Claude".into());
    assert!(matches!(
        recv_desktop(&mut desktop_ws).await,
        RelayToDesktop::SubscribePane { pane_id } if pane_id == "pane-stream"
    ));
    client.set_mirror_view_mode(UiMirrorViewMode::Terminal);
    assert!(matches!(
        recv_desktop(&mut desktop_ws).await,
        RelayToDesktop::SubscribeTerminalStream { pane_id, resume: None }
            if pane_id == "pane-stream"
    ));

    // 桌面下发 Reset（5 行历史 + 屏幕）
    let snap_bytes = b"L1\r\nL2\r\nL3\r\nL4\r\nL5\r\nL6";
    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::TerminalStreamReset {
            pane_id: "pane-stream".into(),
            epoch: 88,
            seq: 100,
            cols: 40,
            rows: 4,
            data: BASE64_STANDARD.encode(snap_bytes),
        },
    )
    .await;
    let loaded = wait_state(&mut state_rx, |s| {
        s.mirror.as_ref().is_some_and(|m| m.terminal_loaded)
    })
    .await;
    assert!(loaded.mirror.unwrap().terminal_loaded);

    let vp = client.terminal_viewport(4).expect("viewport ready");
    assert_eq!((vp.cols, vp.rows, vp.display_offset), (40, 4, 0));
    assert!(vp.history_size >= 2);

    // 桌面下发 Data → 不重推 UiState，tick 递增，且 200ms 后自动收到 TerminalStreamAck
    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::TerminalStreamData {
            pane_id: "pane-stream".into(),
            epoch: 88,
            seq: 100,
            end_seq: 108,
            data: BASE64_STANDARD.encode(b"\r\nL7_new"),
            sync_release: false,
        },
    )
    .await;
    assert_eq!(
        recv_desktop(&mut desktop_ws).await,
        RelayToDesktop::TerminalStreamAck {
            pane_id: "pane-stream".into(),
            epoch: 88,
            seq: 108,
        }
    );
    // 消费 tick 确认收到通知，视口已含新行，全文包含最早历史 L1
    assert!(tokio::time::timeout(Duration::from_secs(1), tick_rx.recv())
        .await
        .is_ok());
    let full = client.terminal_text(true);
    assert!(full.contains("L1\n") && full.contains("L7_new\n"), "{full}");

    // 本地滚动与回底
    client.terminal_scroll(2);
    assert_eq!(client.terminal_viewport(4).unwrap().display_offset, 2);
    client.terminal_scroll_to_bottom();
    assert_eq!(client.terminal_viewport(4).unwrap().display_offset, 0);

    // 转发远程滚动 → 桌面收到 TerminalScroll
    assert!(client.send_terminal_scroll(-3).await);
    assert!(matches!(
        recv_desktop(&mut desktop_ws).await,
        RelayToDesktop::TerminalScroll { pane_id, lines: -3, .. }
            if pane_id == "pane-stream"
    ));

    // 切回对话视图 → 桌面收到 UnsubscribeTerminal，本地模拟器释放
    client.set_mirror_view_mode(UiMirrorViewMode::Chat);
    assert_eq!(
        recv_desktop(&mut desktop_ws).await,
        RelayToDesktop::UnsubscribeTerminal {
            pane_id: "pane-stream".into(),
        }
    );
    assert!(client.terminal_viewport(4).is_none());
}

#[tokio::test]
async fn terminal_stream_falls_back_to_legacy_snapshot_when_unsupported() {
    let addr = spawn_relay().await;
    let (mut desktop_ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws/desktop"))
        .await
        .expect("desktop connect failed");

    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::Hello {
            protocol_version: PROTOCOL_VERSION,
            desktop_key: DESKTOP_KEY.into(),
            desktop_id: Some("desk-legacy".into()),
            desktop_name: Some("LegacyPC".into()),
        },
    )
    .await;
    let _ = recv_desktop(&mut desktop_ws).await;
    let _ = recv_desktop(&mut desktop_ws).await;
    send_desktop(&mut desktop_ws, &DesktopToRelay::RequestPairingCode).await;
    let code = match recv_desktop(&mut desktop_ws).await {
        RelayToDesktop::PairingCode { code } => code,
        other => panic!("expected PairingCode, got {other:?}"),
    };

    let client = MobileClientCore::new();
    let (state_tx, mut state_rx) = mpsc::unbounded_channel::<UiState>();
    client.set_listener(Box::new(move |s| {
        let _ = state_tx.send(s);
    }));
    let _ = wait_state(&mut state_rx, |s| s.phase == UiPhase::Idle).await;

    client
        .pair_with_link(format!("http://{addr}/?desktop=desk-legacy#pair={code}"))
        .await
        .expect("pair link");
    for _ in 0..2 {
        let _ = recv_desktop(&mut desktop_ws).await;
    }

    send_desktop(
        &mut desktop_ws,
        &DesktopToRelay::SessionsSnapshot {
            projects: vec![MobileProject {
                project_id: "proj-l".into(),
                name: "LegacyRepo".into(),
                can_start_session: true,
                group_path: vec![],
                panes: vec![MobilePane {
                    pane_id: "pane-legacy".into(),
                    title: "Claude".into(),
                    status: "ai-idle".into(),
                    needs_attention: false,
                    done_seq: 0,
                    session_kind: None,
                    driver: None,
                }],
            }],
            launchers: vec![],
            gui_drivers: vec![],
            supports_history: true,
            supports_terminal_view: true,
            supports_input_assist: false,
            supports_attachments: false,
            supports_question_batch: false,
            supports_agent_sessions: false,
            supports_terminal_stream: false,
        },
    )
    .await;
    let ready = wait_state(&mut state_rx, |s| {
        s.phase == UiPhase::Connected && s.supports_terminal_view
    })
    .await;
    assert!(!ready.supports_terminal_stream);

    client.open_mirror("pane-legacy".into(), "Claude".into());
    assert!(matches!(
        recv_desktop(&mut desktop_ws).await,
        RelayToDesktop::SubscribePane { pane_id } if pane_id == "pane-legacy"
    ));
    client.set_mirror_view_mode(UiMirrorViewMode::Terminal);
    assert_eq!(
        recv_desktop(&mut desktop_ws).await,
        RelayToDesktop::SubscribeTerminal {
            pane_id: "pane-legacy".into(),
        }
    );
}
