//! 镜像消息数组 → UI 渲染行切分（文本 / 打断提示 / 提问卡片 / 连续工具调用组）。
//!
//! 规则与 PWA `mirrorRows.ts` 对齐，供 Flutter 列表零业务逻辑直接渲染。

use std::collections::HashMap;

use mt_relay_protocol::MirrorMessage;

const INTERRUPT_PREFIX: &str = "[Request interrupted by user";

#[derive(Debug, Clone, PartialEq)]
pub enum MirrorRowKind {
    Message {
        msg: MirrorMessage,
    },
    Interrupt {
        msg: MirrorMessage,
    },
    Question {
        msg: MirrorMessage,
        /// 仍可作答：其后无非工具消息且未收到 `questionAnswered` 标记。
        active: bool,
        /// 回流的作答标记（若已作答）。
        marker: Option<Box<MirrorMessage>>,
    },
    Approval {
        msg: MirrorMessage,
        active: bool,
    },
    ApprovalResolved {
        msg: MirrorMessage,
    },
    Thinking {
        msg: MirrorMessage,
    },
    Plan {
        msg: MirrorMessage,
    },
    Notice {
        msg: MirrorMessage,
    },
    Tools {
        tools: Vec<MirrorMessage>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct BuiltMirrorRow {
    pub key: u64,
    pub kind: MirrorRowKind,
}

pub fn is_interrupt_marker(m: &MirrorMessage) -> bool {
    if m.kind.as_deref() == Some("interrupt") {
        return true;
    }
    (m.source == "desktop" || m.source == "mobile")
        && m.content.trim().starts_with(INTERRUPT_PREFIX)
}

pub fn build_mirror_rows(messages: &[MirrorMessage]) -> Vec<BuiltMirrorRow> {
    let mut markers: HashMap<u64, &MirrorMessage> = HashMap::new();
    let mut last_non_tool: Option<usize> = None;
    let mut last_non_interaction: Option<usize> = None;

    for (i, m) in messages.iter().enumerate() {
        let k = m.kind.as_deref();
        if k == Some("questionAnswered") {
            if let Some(ref_seq) = m.ref_seq {
                markers.insert(ref_seq, m);
            }
        }
        if k != Some("tool") {
            last_non_tool = Some(i);
            if k != Some("approval") && k != Some("question") {
                last_non_interaction = Some(i);
            }
        }
    }

    let mut rows = Vec::new();
    let mut tool_group: Vec<MirrorMessage> = Vec::new();

    let flush_tools = |group: &mut Vec<MirrorMessage>, out: &mut Vec<BuiltMirrorRow>| {
        if let Some(first) = group.first() {
            let key = first.seq;
            let tools = std::mem::take(group);
            out.push(BuiltMirrorRow {
                key,
                kind: MirrorRowKind::Tools { tools },
            });
        }
    };

    for (i, m) in messages.iter().enumerate() {
        let k = m.kind.as_deref();
        if k == Some("tool") {
            tool_group.push(m.clone());
            continue;
        }
        flush_tools(&mut tool_group, &mut rows);

        if k == Some("questionAnswered") {
            if m.ref_seq.is_none() {
                rows.push(BuiltMirrorRow {
                    key: m.seq,
                    kind: MirrorRowKind::Notice { msg: m.clone() },
                });
            }
            continue;
        }
        if k == Some("question") {
            let marker = markers.get(&m.seq).copied().cloned().map(Box::new);
            let is_trailing =
                last_non_tool == Some(i) || last_non_interaction.is_none_or(|n| i > n);
            let active = is_trailing && marker.is_none();
            rows.push(BuiltMirrorRow {
                key: m.seq,
                kind: MirrorRowKind::Question {
                    msg: m.clone(),
                    active,
                    marker,
                },
            });
            continue;
        }
        if k == Some("approval") {
            let is_trailing =
                last_non_tool == Some(i) || last_non_interaction.is_none_or(|n| i > n);
            let active = is_trailing && m.approval.is_some();
            rows.push(BuiltMirrorRow {
                key: m.seq,
                kind: MirrorRowKind::Approval {
                    msg: m.clone(),
                    active,
                },
            });
            continue;
        }
        if k == Some("approvalResolved") {
            rows.push(BuiltMirrorRow {
                key: m.seq,
                kind: MirrorRowKind::ApprovalResolved { msg: m.clone() },
            });
            continue;
        }
        if k == Some("thinking") {
            rows.push(BuiltMirrorRow {
                key: m.seq,
                kind: MirrorRowKind::Thinking { msg: m.clone() },
            });
            continue;
        }
        if k == Some("plan") {
            rows.push(BuiltMirrorRow {
                key: m.seq,
                kind: MirrorRowKind::Plan { msg: m.clone() },
            });
            continue;
        }
        if k == Some("notice") {
            rows.push(BuiltMirrorRow {
                key: m.seq,
                kind: MirrorRowKind::Notice { msg: m.clone() },
            });
            continue;
        }
        if is_interrupt_marker(m) {
            rows.push(BuiltMirrorRow {
                key: m.seq,
                kind: MirrorRowKind::Interrupt { msg: m.clone() },
            });
        } else {
            rows.push(BuiltMirrorRow {
                key: m.seq,
                kind: MirrorRowKind::Message { msg: m.clone() },
            });
        }
    }
    flush_tools(&mut tool_group, &mut rows);
    rows
}

pub fn has_active_question(rows: &[BuiltMirrorRow]) -> bool {
    for row in rows.iter().rev() {
        match &row.kind {
            MirrorRowKind::Tools { .. } | MirrorRowKind::Approval { .. } => continue,
            MirrorRowKind::Question { active, .. } => return *active,
            _ => return false,
        }
    }
    false
}

pub fn has_active_approval(rows: &[BuiltMirrorRow]) -> bool {
    for row in rows.iter().rev() {
        match &row.kind {
            MirrorRowKind::Tools { .. } | MirrorRowKind::Question { .. } => continue,
            MirrorRowKind::Approval { msg, active } => return *active && msg.approval.is_some(),
            _ => return false,
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(seq: u64, name: &str) -> MirrorMessage {
        MirrorMessage {
            seq,
            source: "assistant".into(),
            content: name.into(),
            kind: Some("tool".into()),
            tool_name: Some(name.into()),
            ..Default::default()
        }
    }

    #[test]
    fn groups_tools_and_keeps_question_active_even_with_trailing_tools() {
        let messages = vec![
            tool(0, "Read"),
            tool(1, "Grep"),
            MirrorMessage {
                seq: 2,
                source: "assistant".into(),
                kind: Some("question".into()),
                question_id: Some("q1".into()),
                ..Default::default()
            },
            tool(3, "Bash"),
        ];
        let rows = build_mirror_rows(&messages);
        assert_eq!(rows.len(), 3);
        assert!(matches!(rows[0].kind, MirrorRowKind::Tools { ref tools } if tools.len() == 2));
        assert!(matches!(
            rows[1].kind,
            MirrorRowKind::Question {
                active: true,
                marker: None,
                ..
            }
        ));
        assert!(matches!(rows[2].kind, MirrorRowKind::Tools { ref tools } if tools.len() == 1));
        assert!(has_active_question(&rows));
    }

    #[test]
    fn marks_question_answered_and_detects_interrupt() {
        let messages = vec![
            MirrorMessage {
                seq: 0,
                source: "assistant".into(),
                kind: Some("question".into()),
                question_id: Some("q1".into()),
                ..Default::default()
            },
            MirrorMessage {
                seq: 1,
                source: "assistant".into(),
                kind: Some("questionAnswered".into()),
                ref_seq: Some(0),
                labels: vec!["Allow".into()],
                ..Default::default()
            },
            MirrorMessage {
                seq: 2,
                source: "desktop".into(),
                content: "[Request interrupted by user for tool use]".into(),
                ..Default::default()
            },
        ];
        let rows = build_mirror_rows(&messages);
        assert_eq!(rows.len(), 2);
        assert!(matches!(
            rows[0].kind,
            MirrorRowKind::Question {
                active: false,
                marker: Some(_),
                ..
            }
        ));
        assert!(matches!(rows[1].kind, MirrorRowKind::Interrupt { .. }));
        assert!(!has_active_question(&rows));
    }
}
