//! FRB 出口的状态流瘦身：对话行没变时省略重传。
//!
//! 核心 Actor 每次变更都推一份完整 `UiState`。终端视图下桌面端最快 200ms 推一帧
//! `TerminalScreen`、分块上传每确认一个 256 KiB 分块推一次，若每次都把上百条长 Markdown
//! 对话行（`mirror.rows` / `history_preview.rows`）过一遍 FFI，就会在 Dart 主 isolate 上
//! 反复解码同一批数据。
//!
//! 这里只在 FRB 出口（`api::MobileRelayClient::subscribe_state`）做差分：本次的行与
//! **上次成功送达** Flutter 的同一 pane / 同一条历史会话的行完全相同时，把行清空并置
//! `rows_unchanged = true`，由 Dart 侧 `mergeElidedState` 沿用上一份行。核心快照与
//! `StateListener`（集成测试走这条）仍然拿到完整状态，`rows_unchanged` 恒为 false。

use std::sync::Arc;

use crate::api::types::{UiHistoryPreviewState, UiMirrorRow, UiMirrorState, UiState};

/// 历史预览行的归属：同一项目下、同一 agent 的同一条会话。
#[derive(Debug, Clone, PartialEq, Eq)]
struct PreviewIdentity {
    project_id: String,
    agent: String,
    session_id: String,
}

impl PreviewIdentity {
    fn of(preview: &UiHistoryPreviewState) -> Self {
        Self {
            project_id: preview.project_id.clone(),
            agent: preview.session.agent.clone(),
            session_id: preview.session.session_id.clone(),
        }
    }
}

/// 上次**成功送达** Flutter 的对话行（按归属区分）；`Arc` 共享，行没变时只是计数加一。
#[derive(Debug, Clone, Default)]
pub(crate) struct SentRows {
    mirror: Option<(String, Arc<Vec<UiMirrorRow>>)>,
    history_preview: Option<(PreviewIdentity, Arc<Vec<UiMirrorRow>>)>,
}

/// 给定上次成功送出的行记忆与本次完整状态，产出实际要送出的状态，以及**送出成功后**应换上的记忆
/// （送出失败时调用方保留旧记忆不动）。
///
/// - 本次行非空，且与记忆里同一归属的行完全相同 → 行清空、`rows_unchanged = true`，记忆沿用；
/// - 否则照常送出完整行，记忆换成本次的行（空行也照常送，省略它没有收益）；
/// - 本次没有镜像 / 预览 → 对应记忆清空：Flutter 那边随之没有可沿用的行，下次必须整份重送。
pub(crate) fn elide_unchanged_rows(sent: &SentRows, mut state: UiState) -> (UiState, SentRows) {
    let mirror = state
        .mirror
        .as_mut()
        .map(|mirror| elide_mirror(sent.mirror.as_ref(), mirror));
    let history_preview = state
        .history_preview
        .as_mut()
        .map(|preview| elide_preview(sent.history_preview.as_ref(), preview));
    (
        state,
        SentRows {
            mirror,
            history_preview,
        },
    )
}

fn elide_mirror(
    sent: Option<&(String, Arc<Vec<UiMirrorRow>>)>,
    mirror: &mut UiMirrorState,
) -> (String, Arc<Vec<UiMirrorRow>>) {
    if let Some((pane_id, rows)) = sent {
        if !mirror.rows.is_empty() && *pane_id == mirror.pane_id && **rows == mirror.rows {
            mirror.rows = Vec::new();
            mirror.rows_unchanged = true;
            return (pane_id.clone(), Arc::clone(rows));
        }
    }
    mirror.rows_unchanged = false;
    (mirror.pane_id.clone(), Arc::new(mirror.rows.clone()))
}

fn elide_preview(
    sent: Option<&(PreviewIdentity, Arc<Vec<UiMirrorRow>>)>,
    preview: &mut UiHistoryPreviewState,
) -> (PreviewIdentity, Arc<Vec<UiMirrorRow>>) {
    let identity = PreviewIdentity::of(preview);
    if let Some((sent_identity, rows)) = sent {
        if !preview.rows.is_empty() && *sent_identity == identity && **rows == preview.rows {
            preview.rows = Vec::new();
            preview.rows_unchanged = true;
            return (identity, Arc::clone(rows));
        }
    }
    preview.rows_unchanged = false;
    (identity, Arc::new(preview.rows.clone()))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::api::types::{
        UiAssistState, UiHistorySession, UiMirrorMessage, UiMirrorRowKind, UiMirrorViewMode,
        UiPhase, UiTerminalScreen,
    };

    fn row(key: i64, content: &str) -> UiMirrorRow {
        UiMirrorRow {
            key,
            kind: UiMirrorRowKind::Message,
            message: Some(UiMirrorMessage {
                seq: key,
                source: "assistant".into(),
                content: content.into(),
                timestamp: "2026-12-03T00:00:00Z".into(),
                kind: None,
                questions: Vec::new(),
                question_id: None,
                ref_seq: None,
                labels: Vec::new(),
                tool_name: None,
                tool_target: None,
                tool_status: None,
                approval: None,
                approval_outcome: None,
            }),
            tools: Vec::new(),
            question_active: false,
            question_answered: false,
            answered_labels: Vec::new(),
            approval_active: false,
        }
    }

    fn mirror(pane_id: &str, rows: Vec<UiMirrorRow>) -> UiMirrorState {
        UiMirrorState {
            pane_id: pane_id.into(),
            title: "Claude".into(),
            session_kind: None,
            driver: None,
            rows,
            rows_unchanged: false,
            has_more: false,
            loaded: true,
            loading_older: false,
            closed: false,
            has_active_question: false,
            has_active_approval: false,
            pending_command_id: None,
            answered_progress: HashMap::new(),
            receipt: None,
            view_mode: UiMirrorViewMode::Terminal,
            terminal_screen: None,
            terminal_loaded: false,
        }
    }

    fn preview(session_id: &str, rows: Vec<UiMirrorRow>) -> UiHistoryPreviewState {
        UiHistoryPreviewState {
            project_id: "proj".into(),
            project_name: "mini-term".into(),
            session: UiHistorySession {
                session_id: session_id.into(),
                agent: "claude".into(),
                agent_label: "Claude".into(),
                title: "Fix bug".into(),
                timestamp: "2026-12-03T00:00:00Z".into(),
                can_resume: true,
                live_pane_id: None,
            },
            rows,
            rows_unchanged: false,
            has_more: false,
            loaded: true,
            loading_older: false,
            error: None,
        }
    }

    fn state(
        mirror: Option<UiMirrorState>,
        history_preview: Option<UiHistoryPreviewState>,
    ) -> UiState {
        UiState {
            phase: UiPhase::Connected,
            reject_reason: None,
            last_error: None,
            current_desktop_key: None,
            current_desktop_id: None,
            current_desktop_name: None,
            current_relay_display: None,
            established_desktop_key: None,
            saved_desktops: Vec::new(),
            saved_desktops_rev: 0,
            desktop_online: Some(true),
            supports_history: true,
            supports_terminal_view: true,
            supports_input_assist: true,
            supports_attachments: true,
            supports_question_batch: true,
            supports_agent_sessions: true,
            supports_terminal_stream: true,
            projects: Vec::new(),
            launchers: Vec::new(),
            gui_drivers: Vec::new(),
            mirror,
            starting: None,
            start_error: None,
            history_list: None,
            history_preview,
            assist: UiAssistState::default(),
            attachments_by_pane: HashMap::new(),
            alerts: Vec::new(),
        }
    }

    fn screen(cursor_col: u16) -> UiTerminalScreen {
        UiTerminalScreen {
            cols: 80,
            rows: 24,
            cursor_row: 0,
            cursor_col,
            cursor_visible: true,
            alt_screen: false,
            lines: Vec::new(),
        }
    }

    #[test]
    fn 首帧整份送出_行未变的后续帧省略行并沿用记忆() {
        let rows = vec![row(0, "hello"), row(1, "world")];
        let first = state(Some(mirror("p1", rows.clone())), None);
        let (out, sent) = elide_unchanged_rows(&SentRows::default(), first.clone());
        assert_eq!(out, first, "没有记忆时原样送出");

        // 终端帧更新：只有 terminal_screen 变了，对话行原封不动 → 省略
        let mut second = first.clone();
        second.mirror.as_mut().unwrap().terminal_screen = Some(screen(3));
        let (out, sent2) = elide_unchanged_rows(&sent, second.clone());
        let m = out.mirror.as_ref().unwrap();
        assert!(m.rows.is_empty());
        assert!(m.rows_unchanged);
        assert_eq!(m.terminal_screen, Some(screen(3)), "其它字段照常送");

        // 把省略的行补回来就等于原状态（Dart 合并的语义）
        let mut restored = out.clone();
        let rm = restored.mirror.as_mut().unwrap();
        rm.rows = rows.clone();
        rm.rows_unchanged = false;
        assert_eq!(restored, second);

        // 记忆沿用同一份 Arc，没有深拷贝
        assert!(Arc::ptr_eq(
            &sent.mirror.as_ref().unwrap().1,
            &sent2.mirror.as_ref().unwrap().1
        ));
    }

    #[test]
    fn 行变化或换_pane_时整份送出并更新记忆() {
        let (_, sent) = elide_unchanged_rows(
            &SentRows::default(),
            state(Some(mirror("p1", vec![row(0, "a")])), None),
        );

        // 追加一行 → 整份送出
        let appended = state(Some(mirror("p1", vec![row(0, "a"), row(1, "b")])), None);
        let (out, sent) = elide_unchanged_rows(&sent, appended.clone());
        assert_eq!(out, appended);

        // 换到另一个 pane，行内容恰好相同也必须整份送出（归属不同）
        let other_pane = state(Some(mirror("p2", vec![row(0, "a"), row(1, "b")])), None);
        let (out, sent) = elide_unchanged_rows(&sent, other_pane.clone());
        assert_eq!(out, other_pane);
        assert_eq!(sent.mirror.as_ref().unwrap().0, "p2");
    }

    #[test]
    fn 镜像关闭后记忆清空_重开同一_pane_必须整份重送() {
        let rows = vec![row(0, "a")];
        let open = state(Some(mirror("p1", rows.clone())), None);
        let (_, sent) = elide_unchanged_rows(&SentRows::default(), open.clone());
        let (_, sent) = elide_unchanged_rows(&sent, state(None, None));
        assert!(sent.mirror.is_none());
        let (out, _) = elide_unchanged_rows(&sent, open.clone());
        assert_eq!(out, open, "Flutter 那边已经没有可沿用的行");
    }

    #[test]
    fn 空行不省略() {
        let empty = state(Some(mirror("p1", Vec::new())), None);
        let (_, sent) = elide_unchanged_rows(&SentRows::default(), empty.clone());
        let (out, _) = elide_unchanged_rows(&sent, empty.clone());
        assert_eq!(out, empty);
        assert!(!out.mirror.unwrap().rows_unchanged);
    }

    #[test]
    fn 历史预览按会话归属省略() {
        let rows = vec![row(0, "old message")];
        let first = state(None, Some(preview("s1", rows.clone())));
        let (_, sent) = elide_unchanged_rows(&SentRows::default(), first.clone());

        // 同一会话、行未变（例如只是 loading_older 翻转）→ 省略
        let mut loading = first.clone();
        loading.history_preview.as_mut().unwrap().loading_older = true;
        let (out, sent) = elide_unchanged_rows(&sent, loading);
        let p = out.history_preview.as_ref().unwrap();
        assert!(p.rows.is_empty() && p.rows_unchanged && p.loading_older);

        // 换了一条会话，行恰好相同也整份送出
        let other = state(None, Some(preview("s2", rows.clone())));
        let (out, _) = elide_unchanged_rows(&sent, other.clone());
        assert_eq!(out, other);
    }

    #[test]
    fn 镜像与预览互不影响() {
        let rows = vec![row(0, "x")];
        let both = state(
            Some(mirror("p1", rows.clone())),
            Some(preview("s1", vec![row(5, "y")])),
        );
        let (_, sent) = elide_unchanged_rows(&SentRows::default(), both.clone());

        // 只有预览的行变了：镜像照样省略，预览整份送
        let mut next = both.clone();
        next.history_preview
            .as_mut()
            .unwrap()
            .rows
            .push(row(6, "z"));
        let (out, _) = elide_unchanged_rows(&sent, next.clone());
        assert!(out.mirror.as_ref().unwrap().rows_unchanged);
        assert_eq!(out.history_preview, next.history_preview);
    }
}
