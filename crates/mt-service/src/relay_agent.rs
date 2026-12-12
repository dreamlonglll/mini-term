//! PC 原生 GUI 会话（[`AgentSessionManager`]）↔ 移动端中转镜像的纯转换与交互翻译层。
//!
//! 零 GPUI 依赖，全部函数均可直接单测：
//! - [`project_thread_to_mirror_with`]：将 `AgentThreadState`（回合、条目、挂起审批与提问）投影为
//!   按确定性 `seq = turn.seq * 10_000 + ordinal` 严格升序排列的 `Vec<MirrorMessage>`；
//!   分页从 `agent_sessions.db` 在头部前插老回合时，已有条目的 `seq` 一比特不变，流式输出原地刷新。
//!   挂起交互卡片的 seq 由调用方跨轮询持有的 [`PendingSeqAllocator`] 按 `request_id` 分配，
//!   一张卡一个 seq、不复用（见该类型注释）。
//! - [`build_agent_submission`]：将手机上传落盘的附件按扩展名组装为 `LocalImage` / `FileMention`。
//! - [`translate_approval_decision`] / [`translate_question_answers`]：把移动端审批与提问草稿
//!   精确翻译为 `InteractionReply`。
//! - [`agent_skills_payload`]：直接从 GUI 会话内存缓存返回可用 Skills，免重复扫盘。

use std::collections::HashMap;
use std::path::Path;

use chrono::{DateTime, Utc};
use mt_app_core::agent_session::{
    AgentDriverKind, AgentThreadState, ApprovalDecision, ApprovalDetail, ApprovalRecordTone,
    ComposerSubmission, InteractionRecord, InteractionReply, InteractiveQuestion,
    MessageAttachment, NoticeKind, PendingInteraction, PlanRecordOutcome, PlanStepStatus,
    TimelineItem, TurnStatus,
};
use mt_relay::{
    AgentAttachment, ApprovalAction, CommandFailReason, MirrorApproval, MirrorApprovalSuggestion,
    MirrorMessage, MirrorQuestionItem, MirrorQuestionOption, MobileGuiDriver, MobileSkillItem,
    QuestionAnswerItem,
};

/// 每个回合占用的 `seq` 槽位步长：保证 `turn.seq * TURN_SEQ_STRIDE + ordinal` 永不撞号，
/// 顶部前插更早回合时，已载入回合的 `seq` 保持绝对稳定。
pub const TURN_SEQ_STRIDE: u64 = 10_000;

/// 挂起交互在回合尾部之后分配的起始偏移。
const PENDING_INTERACTION_OFFSET: u64 = 9_000;

/// 挂起交互可用的 seq 槽位数（`9_000..10_000`），不越进下一个回合的步长。
const PENDING_SLOT_COUNT: u64 = TURN_SEQ_STRIDE - PENDING_INTERACTION_OFFSET;

/// 挂起交互卡片的镜像 seq 分配器。每个 GUI 会话一份，由中转宿主跨轮询持有。
///
/// 手机端按卡片 `seq` 记录已答题数（PWA 与原生 App 的 `answeredProgress`），所以同一份镜像里，
/// 一个 seq 只能属于一张卡。以前按挂起列表下标分配：同一回合里答完第一张提问卡后，第二张卡
/// 落到同一个 seq，手机把第一张卡的进度算到它头上，一直卡在「已提交，等待确认…」。
///
/// 改为按 `request_id` 记住它第一次出现时分到的序号。序号在会话内单调递增、不回收，
/// 所以仍挂着的卡不会因为别的卡先被处理而挪位，也不会顶到已处理卡用过的 seq 上。
#[derive(Debug, Default)]
pub struct PendingSeqAllocator {
    next: u64,
    assigned: HashMap<String, u64>,
}

impl PendingSeqAllocator {
    /// 按挂起列表顺序给出各交互的序号。已不再挂起的登记一并摘掉，但它们的序号不回收。
    fn ordinals(&mut self, pending: &[PendingInteraction]) -> Vec<u64> {
        self.assigned
            .retain(|id, _| pending.iter().any(|p| p.request_id() == id));
        let mut out = Vec::with_capacity(pending.len());
        for p in pending {
            let ordinal = match self.assigned.get(p.request_id()) {
                Some(&ordinal) => ordinal,
                None => {
                    let ordinal = self.next;
                    self.next += 1;
                    self.assigned.insert(p.request_id().to_string(), ordinal);
                    ordinal
                }
            };
            out.push(ordinal);
        }
        out
    }
}

/// 工具目标摘要单行字符上限（与终端镜像 `crates/mt-relay/src/mirror.rs` 一致）。
const MAX_TOOL_TARGET_CHARS: usize = 160;

/// 将毫秒 Unix 时间戳格式化为 ISO 8601（UTC，秒级精度），无效值返回空串。
fn format_timestamp_ms(ms: i64) -> String {
    if ms <= 0 {
        return String::new();
    }
    DateTime::<Utc>::from_timestamp_millis(ms)
        .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_default()
}

fn truncate_single_line(raw: &str, max_chars: usize) -> String {
    let first = raw
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let count = first.chars().count();
    if count <= max_chars {
        first.to_string()
    } else {
        let mut out: String = first.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// 可用 GUI 驱动列表 → 中转协议 `MobileGuiDriver`。
pub fn to_mobile_gui_drivers(drivers: &[AgentDriverKind]) -> Vec<MobileGuiDriver> {
    drivers
        .iter()
        .map(|d| MobileGuiDriver {
            id: d.key().to_string(),
            name: d.label().to_string(),
        })
        .collect()
}

/// 将 `AgentThreadState` 投影为移动端对话镜像消息流。挂起卡片按列表下标取 seq，只适合一次性投影；
/// 跨轮询推送镜像要用 [`project_thread_to_mirror_with`]。
pub fn project_thread_to_mirror(state: &AgentThreadState) -> Vec<MirrorMessage> {
    project_thread_to_mirror_with(state, &mut PendingSeqAllocator::default())
}

/// 将 `AgentThreadState` 投影为移动端对话镜像消息流。挂起交互卡片的 seq 由 `pending_seqs` 分配；
/// 同一会话的每次投影都要传同一个分配器。
pub fn project_thread_to_mirror_with(
    state: &AgentThreadState,
    pending_seqs: &mut PendingSeqAllocator,
) -> Vec<MirrorMessage> {
    let mut out = Vec::new();

    for turn in &state.turns {
        let base = turn.seq.saturating_mul(TURN_SEQ_STRIDE);
        let turn_ts = format_timestamp_ms(turn.started_at_ms);
        let mut saw_interrupt_notice = false;

        for (idx, item) in turn.items.iter().enumerate() {
            // 跳过子代理内部的思考/正文/子工具，避免主时间线被子代理过程刷屏；
            // 主线上的 Task/Agent 调用本身（subagent_parent == None）仍正常展示。
            if item.subagent_parent().is_some() {
                continue;
            }
            let seq = base.saturating_add((idx as u64).min(8_999));

            match item {
                TimelineItem::UserMessage {
                    text,
                    attachments,
                    reply_to,
                    ..
                } => {
                    let mut parts = Vec::new();
                    if let Some(quote) = reply_to.as_ref().filter(|q| !q.excerpt.trim().is_empty())
                    {
                        parts.push(format!("> {}", truncate_single_line(&quote.excerpt, 120)));
                    }
                    if !text.trim().is_empty() {
                        parts.push(text.clone());
                    }
                    if !attachments.is_empty() {
                        let names: Vec<String> = attachments
                            .iter()
                            .map(|a| match a {
                                MessageAttachment::LocalImage { name, path } => {
                                    if name.trim().is_empty() {
                                        Path::new(path)
                                            .file_name()
                                            .map(|n| n.to_string_lossy().into_owned())
                                            .unwrap_or_else(|| path.clone())
                                    } else {
                                        name.clone()
                                    }
                                }
                                MessageAttachment::FileMention { display, path } => {
                                    if display.trim().is_empty() {
                                        path.clone()
                                    } else {
                                        display.clone()
                                    }
                                }
                            })
                            .collect();
                        if text.trim().is_empty() {
                            parts.push(format!("[附件: {}]", names.join(", ")));
                        }
                    }
                    let content = parts.join("\n\n");
                    if !content.trim().is_empty() {
                        out.push(MirrorMessage {
                            seq,
                            source: "desktop".into(),
                            content,
                            timestamp: turn_ts.clone(),
                            ..Default::default()
                        });
                    }
                }
                TimelineItem::Thinking { text, finished, .. } => {
                    let trimmed = text.trim();
                    if !trimmed.is_empty() || !finished {
                        out.push(MirrorMessage {
                            seq,
                            source: "assistant".into(),
                            content: trimmed.to_string(),
                            timestamp: turn_ts.clone(),
                            kind: Some("thinking".into()),
                            tool_status: Some(
                                if *finished { "completed" } else { "running" }.into(),
                            ),
                            ..Default::default()
                        });
                    }
                }
                TimelineItem::AssistantText { markdown, .. } => {
                    if !markdown.trim().is_empty() {
                        out.push(MirrorMessage {
                            seq,
                            source: "assistant".into(),
                            content: markdown.clone(),
                            timestamp: turn_ts.clone(),
                            ..Default::default()
                        });
                    }
                }
                TimelineItem::ToolCall {
                    name,
                    summary,
                    status,
                    ..
                } => {
                    let target = truncate_single_line(summary, MAX_TOOL_TARGET_CHARS);
                    let tool_target = (!target.is_empty()).then_some(target);
                    let fallback = match &tool_target {
                        Some(t) => format!("{name} {t}"),
                        None => name.clone(),
                    };
                    out.push(MirrorMessage {
                        seq,
                        source: "assistant".into(),
                        content: fallback,
                        timestamp: turn_ts.clone(),
                        kind: Some("tool".into()),
                        tool_name: Some(name.clone()),
                        tool_target,
                        tool_status: Some(status.wire_name().into()),
                        ..Default::default()
                    });
                }
                TimelineItem::Plan { steps, .. } => {
                    if steps.is_empty() {
                        continue;
                    }
                    let lines: Vec<String> = steps
                        .iter()
                        .map(|step| {
                            let mark = match step.status {
                                PlanStepStatus::Completed => "[x]",
                                PlanStepStatus::InProgress => "[~]",
                                PlanStepStatus::Failed | PlanStepStatus::Cancelled => "[-]",
                                PlanStepStatus::Pending => "[ ]",
                            };
                            format!("- {mark} {}", step.label)
                        })
                        .collect();
                    out.push(MirrorMessage {
                        seq,
                        source: "assistant".into(),
                        content: lines.join("\n"),
                        timestamp: turn_ts.clone(),
                        kind: Some("plan".into()),
                        ..Default::default()
                    });
                }
                TimelineItem::SystemNotice {
                    text,
                    notice_kind,
                    record,
                    ..
                } => {
                    if let Some(rec) = record.as_ref() {
                        match rec {
                            InteractionRecord::Approval {
                                tone,
                                tool,
                                detail,
                                said,
                                at_ms,
                                ..
                            } => {
                                let outcome = match tone {
                                    ApprovalRecordTone::Allowed => "allowed",
                                    ApprovalRecordTone::AllowedForSession => "allowedForSession",
                                    ApprovalRecordTone::Denied => "denied",
                                    ApprovalRecordTone::Cancelled => "cancelled",
                                };
                                let mut content = text.clone();
                                if let Some(said) = said.as_deref().filter(|s| !s.trim().is_empty())
                                {
                                    content = format!("{content} ({said})");
                                }
                                let ts = at_ms
                                    .map(format_timestamp_ms)
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or_else(|| turn_ts.clone());
                                out.push(MirrorMessage {
                                    seq,
                                    source: "desktop".into(),
                                    content,
                                    timestamp: ts,
                                    kind: Some("approvalResolved".into()),
                                    tool_name: Some(tool.clone()),
                                    tool_target: detail
                                        .as_deref()
                                        .map(|d| truncate_single_line(d, MAX_TOOL_TARGET_CHARS))
                                        .filter(|d| !d.is_empty()),
                                    approval_outcome: Some(outcome.into()),
                                    ..Default::default()
                                });
                            }
                            InteractionRecord::Plan {
                                outcome,
                                said,
                                at_ms,
                                ..
                            } => {
                                let outcome_str = match outcome {
                                    PlanRecordOutcome::Approved => "approved",
                                    PlanRecordOutcome::KeepPlanning => "keepPlanning",
                                    PlanRecordOutcome::Cancelled => "cancelled",
                                };
                                let mut content = text.clone();
                                if let Some(said) = said.as_deref().filter(|s| !s.trim().is_empty())
                                {
                                    content = format!("{content} ({said})");
                                }
                                let ts = at_ms
                                    .map(format_timestamp_ms)
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or_else(|| turn_ts.clone());
                                out.push(MirrorMessage {
                                    seq,
                                    source: "desktop".into(),
                                    content,
                                    timestamp: ts,
                                    kind: Some("approvalResolved".into()),
                                    tool_name: Some("Plan".into()),
                                    approval_outcome: Some(outcome_str.into()),
                                    ..Default::default()
                                });
                            }
                            InteractionRecord::Questions {
                                answers,
                                cancelled,
                                at_ms,
                            } => {
                                let labels: Vec<String> = if *cancelled {
                                    Vec::new()
                                } else {
                                    answers
                                        .iter()
                                        .filter(|a| !a.secret && !a.answer.trim().is_empty())
                                        .map(|a| a.answer.clone())
                                        .collect()
                                };
                                let ts = at_ms
                                    .map(format_timestamp_ms)
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or_else(|| turn_ts.clone());
                                out.push(MirrorMessage {
                                    seq,
                                    source: "desktop".into(),
                                    content: if labels.is_empty() {
                                        text.clone()
                                    } else {
                                        labels.join(", ")
                                    },
                                    timestamp: ts,
                                    kind: Some("questionAnswered".into()),
                                    labels,
                                    ..Default::default()
                                });
                            }
                        }
                        continue;
                    }
                    if *notice_kind == NoticeKind::InterruptedOnRestart {
                        saw_interrupt_notice = true;
                        out.push(MirrorMessage {
                            seq,
                            source: "desktop".into(),
                            content: text.clone(),
                            timestamp: turn_ts.clone(),
                            kind: Some("interrupt".into()),
                            ..Default::default()
                        });
                    } else if !text.trim().is_empty() {
                        out.push(MirrorMessage {
                            seq,
                            source: "assistant".into(),
                            content: text.clone(),
                            timestamp: turn_ts.clone(),
                            kind: Some("notice".into()),
                            ..Default::default()
                        });
                    }
                }
            }
        }

        if turn.status == TurnStatus::Interrupted && !saw_interrupt_notice {
            let ts = turn
                .completed_at_ms
                .map(format_timestamp_ms)
                .filter(|s| !s.is_empty())
                .unwrap_or(turn_ts);
            out.push(MirrorMessage {
                seq: base.saturating_add(9_500),
                source: "desktop".into(),
                content: String::new(),
                timestamp: ts,
                kind: Some("interrupt".into()),
                ..Default::default()
            });
        }
    }

    // 尾部挂起交互（权限审批 / 计划审批 / 提问卡片）
    let pending_base = state
        .turns
        .last()
        .map(|t| t.seq.saturating_add(1))
        .unwrap_or(1)
        .saturating_mul(TURN_SEQ_STRIDE)
        .saturating_add(PENDING_INTERACTION_OFFSET);
    let updated_ts = format_timestamp_ms(state.updated_at_ms);
    let ordinals = pending_seqs.ordinals(&state.pending_interactions);
    let pending_start = out.len();

    for (pending, ordinal) in state.pending_interactions.iter().zip(ordinals) {
        let seq = pending_base.saturating_add(ordinal % PENDING_SLOT_COUNT);
        match pending {
            PendingInteraction::ToolApproval {
                request_id,
                tool_name,
                title,
                detail,
                suggestions,
                decision_reason,
                blocked_path,
                available_decisions,
                ..
            } => {
                let (detail_text, path_from_detail, reason_from_detail) = match detail {
                    ApprovalDetail::Command {
                        command,
                        cwd,
                        reason,
                    } => (command.clone(), cwd.clone(), reason.clone()),
                    ApprovalDetail::FileChange {
                        path,
                        preview,
                        reason,
                    } => (preview.clone(), Some(path.clone()), reason.clone()),
                    ApprovalDetail::Generic {
                        description,
                        input_json,
                    } => {
                        let body = if !description.trim().is_empty() {
                            description.clone()
                        } else {
                            input_json.clone()
                        };
                        (body, None, None)
                    }
                };
                let path = blocked_path.clone().or(path_from_detail);
                let reason = decision_reason.clone().or(reason_from_detail);
                let mapped_suggestions = suggestions
                    .iter()
                    .map(|s| MirrorApprovalSuggestion {
                        label: s.label.clone(),
                        payload_json: s.payload_json.clone(),
                    })
                    .collect();
                let mapped_decisions = map_available_decisions(available_decisions);
                let fallback = if title.trim().is_empty() {
                    format!("Approve {tool_name}")
                } else {
                    format!("{tool_name}: {title}")
                };
                out.push(MirrorMessage {
                    seq,
                    source: "assistant".into(),
                    content: fallback,
                    timestamp: updated_ts.clone(),
                    kind: Some("approval".into()),
                    tool_name: Some(tool_name.clone()),
                    approval: Some(MirrorApproval {
                        request_id: request_id.clone(),
                        approval_kind: "tool".into(),
                        tool_name: tool_name.clone(),
                        title: if title.trim().is_empty() {
                            tool_name.clone()
                        } else {
                            title.clone()
                        },
                        detail: detail_text,
                        path,
                        reason,
                        suggestions: mapped_suggestions,
                        available_decisions: mapped_decisions,
                    }),
                    ..Default::default()
                });
            }
            PendingInteraction::PlanApproval {
                request_id,
                plan_markdown,
                ..
            } => {
                out.push(MirrorMessage {
                    seq,
                    source: "assistant".into(),
                    content: "Plan approval requested".into(),
                    timestamp: updated_ts.clone(),
                    kind: Some("approval".into()),
                    tool_name: Some("Plan".into()),
                    approval: Some(MirrorApproval {
                        request_id: request_id.clone(),
                        approval_kind: "plan".into(),
                        tool_name: "Plan".into(),
                        title: "Plan Approval".into(),
                        detail: plan_markdown.clone(),
                        path: None,
                        reason: None,
                        suggestions: Vec::new(),
                        available_decisions: Vec::new(),
                    }),
                    ..Default::default()
                });
            }
            PendingInteraction::UserQuestion {
                request_id,
                questions,
                ..
            } => {
                let mapped: Vec<MirrorQuestionItem> = questions
                    .iter()
                    .map(|q| MirrorQuestionItem {
                        question: q.question.clone(),
                        header: q.header.clone(),
                        options: q
                            .options
                            .iter()
                            .map(|o| MirrorQuestionOption {
                                label: o.label.clone(),
                                description: o.description.clone(),
                            })
                            .collect(),
                        multi_select: q.multi_select,
                        allow_other: q.shows_answer_field(),
                        placeholder: q.placeholder.clone(),
                    })
                    .collect();
                let fallback = mapped
                    .iter()
                    .map(|q| {
                        if q.header.trim().is_empty() {
                            q.question.clone()
                        } else {
                            format!("[{}] {}", q.header, q.question)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                out.push(MirrorMessage {
                    seq,
                    source: "assistant".into(),
                    content: fallback,
                    timestamp: updated_ts.clone(),
                    kind: Some("question".into()),
                    questions: mapped,
                    question_id: Some(request_id.clone()),
                    ..Default::default()
                });
            }
        }
    }
    // 序号按到达顺序递增，本来就是升序；只有单会话累计上千次交互、序号回绕时才需要重排
    out[pending_start..].sort_by_key(|m| m.seq);

    out
}

/// 将 Codex 等驱动上报的 `available_decisions`（`accept` / `acceptForSession` / `decline` / `cancel`）
/// 统一归一为协议里的 `ApprovalAction` camelCase 名字。
fn map_available_decisions(raw: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for item in raw {
        let mapped = match item.trim() {
            "accept" | "allowOnce" => "allowOnce",
            "acceptForSession" | "allowForSession" => "allowForSession",
            "decline" | "deny" => "deny",
            "cancel" | "cancelTurn" => "cancelTurn",
            _ => continue,
        };
        if !out.iter().any(|existing| existing == mapped) {
            out.push(mapped.to_string());
        }
    }
    out
}

/// 判断文件扩展名是否为常见图片格式（图片附件转 `LocalImage`，其余转 `FileMention`）。
fn is_image_path(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp"
    )
}

/// 将手机发来的正文与已落盘附件组装为 GUI 会话的 [`ComposerSubmission`]。
pub fn build_agent_submission(
    text: String,
    attachments: Vec<AgentAttachment>,
) -> ComposerSubmission {
    let mapped = attachments
        .into_iter()
        .map(|att| {
            let path_str = att.local_path.to_string_lossy().into_owned();
            if is_image_path(&att.local_path) {
                MessageAttachment::LocalImage {
                    path: path_str,
                    name: att.name,
                }
            } else {
                MessageAttachment::FileMention {
                    path: path_str,
                    display: att.name,
                }
            }
        })
        .collect();
    ComposerSubmission {
        text,
        attachments: mapped,
        steer: false,
        reply_to: None,
    }
}

/// 将移动端审批动作翻译为 GUI 会话领域的 [`ApprovalDecision`]。
pub fn translate_approval_decision(
    action: ApprovalAction,
    reason: Option<String>,
    suggestion_payload: Option<String>,
) -> Result<ApprovalDecision, CommandFailReason> {
    match action {
        ApprovalAction::AllowOnce => Ok(ApprovalDecision::AllowOnce),
        ApprovalAction::AllowForSession => Ok(ApprovalDecision::AllowForSession),
        ApprovalAction::AllowWithSuggestion => {
            let payload_json = suggestion_payload
                .filter(|s| !s.trim().is_empty())
                .ok_or(CommandFailReason::InteractionNotPending)?;
            Ok(ApprovalDecision::AllowWithSuggestion { payload_json })
        }
        ApprovalAction::Deny => Ok(ApprovalDecision::Deny {
            reason: reason.and_then(|r| {
                let t = r.trim();
                (!t.is_empty()).then(|| t.to_string())
            }),
        }),
        ApprovalAction::CancelTurn => Ok(ApprovalDecision::CancelTurn),
    }
}

/// 将移动端提问表单整组回答翻译为 [`InteractionReply::QuestionAnswers`] 的 `answers` 字典。
pub fn translate_question_answers(
    questions: &[InteractiveQuestion],
    answers: &[QuestionAnswerItem],
) -> Result<HashMap<String, String>, CommandFailReason> {
    if questions.is_empty() || answers.len() != questions.len() {
        return Err(CommandFailReason::QuestionNotPending);
    }
    let mut out = HashMap::with_capacity(questions.len());
    for (q, ans) in questions.iter().zip(answers.iter()) {
        let mut chosen: Vec<String> = Vec::new();
        for &idx in &ans.option_indices {
            let Some(opt) = q.options.get(idx as usize) else {
                return Err(CommandFailReason::QuestionNotPending);
            };
            if !chosen.contains(&opt.label) {
                chosen.push(opt.label.clone());
            }
        }
        let custom = ans
            .custom_text
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(custom_text) = custom {
            if !q.shows_answer_field() {
                return Err(CommandFailReason::QuestionNotPending);
            }
            if !q.multi_select {
                chosen.clear();
            }
            chosen.push(custom_text.to_string());
        }
        if chosen.is_empty() && q.required {
            return Err(CommandFailReason::QuestionNotPending);
        }
        out.insert(q.key.clone(), chosen.join(", "));
    }
    Ok(out)
}

/// 构造回复给 `AgentSessionManager::reply_interaction_with_ack` 的 `InteractionReply::QuestionAnswers`。
pub fn build_question_reply(
    state: &AgentThreadState,
    request_id: &str,
    answers: &[QuestionAnswerItem],
) -> Result<InteractionReply, CommandFailReason> {
    let found = state.pending_interactions.iter().find_map(|p| match p {
        PendingInteraction::UserQuestion {
            request_id: rid,
            questions,
            ..
        } if rid == request_id => Some(questions.as_slice()),
        _ => None,
    });
    let Some(questions) = found else {
        return Err(CommandFailReason::QuestionNotPending);
    };
    let map = translate_question_answers(questions, answers)?;
    Ok(InteractionReply::QuestionAnswers {
        request_id: request_id.to_string(),
        answers: map,
    })
}

/// 提取 GUI 会话缓存的可用 Skills（直接给移动端 `/` / `$` 补全使用）。
pub fn agent_skills_payload(state: &AgentThreadState) -> Option<(String, Vec<MobileSkillItem>)> {
    if state.available_skills.is_empty() {
        return None;
    }
    let prefix = match state.driver {
        // pi：`$技能` 由驱动换成开头的 `/skill:<名字>`
        AgentDriverKind::CodexAppServer | AgentDriverKind::PiRpc => "$",
        AgentDriverKind::ClaudeStream | AgentDriverKind::AgyAcp => "/",
    };
    let items: Vec<MobileSkillItem> = state
        .available_skills
        .iter()
        .filter(|s| s.enabled && s.user_invocable)
        .map(|s| MobileSkillItem {
            name: s.name.clone(),
            description: truncate_single_line(s.summary_text(), 100),
            source: match s.scope.as_str() {
                "project" | "repo" => "project".into(),
                "user" | "personal" => "user".into(),
                other => other.to_string(),
            },
        })
        .collect();
    Some((prefix.to_string(), items))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_app_core::agent_session::{
        AgentSessionId, AgentTurn, ApprovalSuggestion, InteractiveQuestionOption, PlanStep,
        ToolCategory, ToolStatus,
    };
    use std::path::PathBuf;

    fn sample_thread() -> AgentThreadState {
        let mut st = AgentThreadState::new(
            AgentSessionId("s1".into()),
            "p1".into(),
            AgentDriverKind::ClaudeStream,
            PathBuf::from(r"D:\repo"),
            None,
            1_700_000_000_000,
        );
        st.turns.push(AgentTurn {
            id: "t1".into(),
            seq: 1,
            status: TurnStatus::Completed,
            started_at_ms: 1_700_000_001_000,
            completed_at_ms: Some(1_700_000_005_000),
            items: vec![
                TimelineItem::UserMessage {
                    id: "u1".into(),
                    text: "修一下登录".into(),
                    attachments: vec![],
                    reply_to: None,
                },
                TimelineItem::Thinking {
                    id: "th1".into(),
                    text: "先看下 auth.rs".into(),
                    estimated_tokens: None,
                    duration_ms: Some(1200),
                    finished: true,
                    parent_tool_use_id: None,
                },
                TimelineItem::ToolCall {
                    id: "tc1".into(),
                    category: ToolCategory::Read,
                    name: "Read".into(),
                    summary: "src/auth.rs".into(),
                    input_json: String::new(),
                    output_text: String::new(),
                    file_diff: None,
                    status: ToolStatus::Completed,
                    exit_code: None,
                    duration_ms: None,
                    started_at_ms: None,
                    parent_tool_use_id: None,
                    meta: Default::default(),
                },
                // 子代理内部思考应被过滤，不进主时间线
                TimelineItem::Thinking {
                    id: "sub-th".into(),
                    text: "subagent inner".into(),
                    estimated_tokens: None,
                    duration_ms: None,
                    finished: true,
                    parent_tool_use_id: Some("tc1".into()),
                },
                TimelineItem::AssistantText {
                    id: "a1".into(),
                    markdown: "已定位问题。".into(),
                    finished: true,
                    parent_tool_use_id: None,
                },
                TimelineItem::Plan {
                    id: "pl1".into(),
                    steps: vec![
                        PlanStep {
                            label: "读代码".into(),
                            status: PlanStepStatus::Completed,
                        },
                        PlanStep {
                            label: "改实现".into(),
                            status: PlanStepStatus::InProgress,
                        },
                    ],
                    prev_steps: vec![],
                },
            ],
            turn_diff: None,
            cost_usd: None,
            cli_anchor: None,
        });
        st
    }

    #[test]
    fn projects_turns_and_pending_approvals_with_stable_seqs() {
        let mut st = sample_thread();
        st.pending_interactions
            .push(PendingInteraction::ToolApproval {
                request_id: "req-1".into(),
                tool_use_id: Some("tu-1".into()),
                tool_name: "Bash".into(),
                title: "Run tests".into(),
                detail: ApprovalDetail::Command {
                    command: "cargo test".into(),
                    cwd: Some("/repo".into()),
                    reason: Some("Need verification".into()),
                },
                suggestions: vec![ApprovalSuggestion {
                    label: "Allow Bash".into(),
                    payload_json: r#"{"mode":"auto"}"#.into(),
                }],
                decision_reason: None,
                blocked_path: None,
                available_decisions: vec!["accept".into(), "decline".into()],
            });

        let msgs = project_thread_to_mirror(&st);
        // 子代理内部思考已被跳过，共 5 条主线 + 1 条挂起审批
        assert_eq!(msgs.len(), 6);
        assert!(msgs.windows(2).all(|w| w[0].seq < w[1].seq));
        assert_eq!(msgs[0].source, "desktop");
        assert_eq!(msgs[0].content, "修一下登录");
        assert_eq!(msgs[1].kind.as_deref(), Some("thinking"));
        assert_eq!(msgs[2].kind.as_deref(), Some("tool"));
        assert_eq!(msgs[2].tool_status.as_deref(), Some("completed"));
        assert_eq!(msgs[3].content, "已定位问题。");
        assert_eq!(msgs[4].kind.as_deref(), Some("plan"));
        assert!(msgs[4].content.contains("- [x] 读代码"));
        assert!(msgs[4].content.contains("- [~] 改实现"));
        assert_eq!(msgs[5].kind.as_deref(), Some("approval"));
        let ap = msgs[5].approval.as_ref().unwrap();
        assert_eq!(ap.request_id, "req-1");
        assert_eq!(ap.approval_kind, "tool");
        assert_eq!(ap.detail, "cargo test");
        assert_eq!(ap.available_decisions, vec!["allowOnce", "deny"]);
        assert_eq!(ap.suggestions.len(), 1);
    }

    fn pending_question(request_id: &str) -> PendingInteraction {
        PendingInteraction::UserQuestion {
            request_id: request_id.into(),
            tool_use_id: None,
            questions: vec![InteractiveQuestion {
                key: "q".into(),
                question: "选哪个？".into(),
                options: vec![
                    InteractiveQuestionOption {
                        label: "A".into(),
                        description: String::new(),
                        preview: None,
                    },
                    InteractiveQuestionOption {
                        label: "B".into(),
                        description: String::new(),
                        preview: None,
                    },
                ],
                ..Default::default()
            }],
        }
    }

    fn card_seq(msgs: &[MirrorMessage], request_id: &str) -> u64 {
        msgs.iter()
            .find(|m| {
                m.question_id.as_deref() == Some(request_id)
                    || m.approval
                        .as_ref()
                        .is_some_and(|a| a.request_id == request_id)
            })
            .map(|m| m.seq)
            .unwrap_or_else(|| panic!("没有找到挂起卡片 {request_id}"))
    }

    #[test]
    fn 同一回合第二张提问卡不复用第一张卡的_seq() {
        let mut alloc = PendingSeqAllocator::default();
        let mut st = sample_thread();

        st.pending_interactions.push(pending_question("q-1"));
        let first = card_seq(&project_thread_to_mirror_with(&st, &mut alloc), "q-1");
        // 轮询期间仍挂着：seq 不动
        assert_eq!(
            card_seq(&project_thread_to_mirror_with(&st, &mut alloc), "q-1"),
            first
        );

        // 答完第一张卡（不一定留决策记录，Codex 就不留），同一回合里又来一张
        st.pending_interactions.clear();
        st.pending_interactions.push(pending_question("q-2"));
        let msgs = project_thread_to_mirror_with(&st, &mut alloc);
        let second = card_seq(&msgs, "q-2");
        assert_ne!(
            second, first,
            "第二张卡复用了第一张卡的 seq，手机会把旧的已答进度算到它头上"
        );
        assert!(second > first);
        assert!(msgs.windows(2).all(|w| w[0].seq < w[1].seq));
    }

    #[test]
    fn 先处理后到的卡_先到的卡不挪位也不顶到已处理卡的_seq() {
        let mut alloc = PendingSeqAllocator::default();
        let mut st = sample_thread();
        st.pending_interactions.push(pending_question("q-a"));
        st.pending_interactions.push(pending_question("q-b"));
        let msgs = project_thread_to_mirror_with(&st, &mut alloc);
        let (a, b) = (card_seq(&msgs, "q-a"), card_seq(&msgs, "q-b"));
        assert!(a < b);

        // 手机先答了后到的 q-b
        st.pending_interactions.retain(|p| p.request_id() != "q-b");
        let msgs = project_thread_to_mirror_with(&st, &mut alloc);
        assert_eq!(card_seq(&msgs, "q-a"), a);

        // 再来一张新卡：既不撞 q-a，也不复用 q-b 用过的 seq
        st.pending_interactions.push(pending_question("q-c"));
        let msgs = project_thread_to_mirror_with(&st, &mut alloc);
        let c = card_seq(&msgs, "q-c");
        assert_eq!(card_seq(&msgs, "q-a"), a);
        assert!(c != a && c != b);
        assert!(msgs.windows(2).all(|w| w[0].seq < w[1].seq));
    }

    #[test]
    fn 挂起卡片_seq_回绕后仍严格升序且不越进下一回合() {
        let mut alloc = PendingSeqAllocator {
            next: PENDING_SLOT_COUNT - 1,
            ..Default::default()
        };
        let mut st = sample_thread();
        st.pending_interactions
            .push(pending_question("q-last-slot"));
        st.pending_interactions.push(pending_question("q-wrapped"));
        let msgs = project_thread_to_mirror_with(&st, &mut alloc);
        assert!(msgs.windows(2).all(|w| w[0].seq < w[1].seq));
        let next_turn_base = (st.turns.last().unwrap().seq + 2) * TURN_SEQ_STRIDE;
        assert!(msgs.iter().all(|m| m.seq < next_turn_base));
    }

    #[test]
    fn translates_single_multi_and_free_text_questions() {
        let qs = vec![
            InteractiveQuestion {
                key: "q1".into(),
                header: "风格".into(),
                question: "选方案".into(),
                multi_select: false,
                options: vec![
                    InteractiveQuestionOption {
                        label: "A".into(),
                        description: String::new(),
                        preview: None,
                    },
                    InteractiveQuestionOption {
                        label: "B".into(),
                        description: String::new(),
                        preview: None,
                    },
                ],
                allow_other: true,
                ..Default::default()
            },
            InteractiveQuestion {
                key: "q2".into(),
                header: "说明".into(),
                question: "填备注".into(),
                multi_select: false,
                options: vec![],
                allow_other: true,
                required: true,
                ..Default::default()
            },
        ];

        let map = translate_question_answers(
            &qs,
            &[
                QuestionAnswerItem {
                    option_indices: vec![1],
                    custom_text: None,
                },
                QuestionAnswerItem {
                    option_indices: vec![],
                    custom_text: Some("自定义备注".into()),
                },
            ],
        )
        .unwrap();
        assert_eq!(map.get("q1").map(String::as_str), Some("B"));
        assert_eq!(map.get("q2").map(String::as_str), Some("自定义备注"));

        // 必答题留空应报错
        let err = translate_question_answers(
            &qs,
            &[
                QuestionAnswerItem {
                    option_indices: vec![0],
                    custom_text: None,
                },
                QuestionAnswerItem {
                    option_indices: vec![],
                    custom_text: Some("   ".into()),
                },
            ],
        )
        .unwrap_err();
        assert_eq!(err, CommandFailReason::QuestionNotPending);
    }

    #[test]
    fn builds_image_and_file_attachments_by_extension() {
        let sub = build_agent_submission(
            "看看".into(),
            vec![
                AgentAttachment {
                    local_path: PathBuf::from(r"D:\repo\.mini-term\pasted\shot.PNG"),
                    name: "shot.PNG".into(),
                    insert_text: String::new(),
                },
                AgentAttachment {
                    local_path: PathBuf::from(r"D:\repo\.mini-term\pasted\log.txt"),
                    name: "log.txt".into(),
                    insert_text: String::new(),
                },
            ],
        );
        assert_eq!(sub.text, "看看");
        assert_eq!(sub.attachments.len(), 2);
        assert!(matches!(
            &sub.attachments[0],
            MessageAttachment::LocalImage { name, .. } if name == "shot.PNG"
        ));
        assert!(matches!(
            &sub.attachments[1],
            MessageAttachment::FileMention { display, .. } if display == "log.txt"
        ));
    }
}
