//! 粘性待办交互面板：权限审批（ToolApproval）与结构化提问（UserQuestion / AskUserQuestion）。
//!
//! 居中对齐 `CONTENT_MAX_W` 并悬浮在 Composer 正上方，采用轻量半透明玻璃底 + 单色矢量图标，
//! 防止长输出滚走待审批卡，同时保持与 T3 Code 风格一致的通透层次。

use std::collections::HashMap;

use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder as _, px,
};
use mt_app_core::agent_session::{
    ApprovalDecision, ApprovalDetail, InteractionReply, PendingInteraction,
};

use crate::i18n::{t, tr};
use crate::ui;

use super::AgentSessionView;
use super::icons::{CONTENT_MAX_W, ICON_ALERT, ICON_CHECK, SurfaceTone, icon};

/// 渲染第一条待用户处理的交互卡（若有更多待办则标明队列余量）。
pub(super) fn render_pending_interaction(
    pending: &[PendingInteraction],
    drafts: &HashMap<String, HashMap<String, String>>,
    tone: SurfaceTone,
    cx: &mut Context<AgentSessionView>,
) -> Option<AnyElement> {
    let first = pending.first()?;
    let extra = pending.len().saturating_sub(1);

    let card = match first {
        PendingInteraction::ToolApproval {
            request_id,
            tool_name,
            title,
            detail,
            suggestions,
            ..
        } => {
            let rid_allow = request_id.clone();
            let rid_sess = request_id.clone();
            let rid_deny = request_id.clone();
            let rid_cancel = request_id.clone();

            let detail_view = match detail {
                ApprovalDetail::Command {
                    command,
                    cwd,
                    reason,
                } => div()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .when_some(reason.as_ref(), |el, r| {
                        el.child(
                            div()
                                .text_size(ui::font_px(11.5))
                                .text_color(ui::text_secondary())
                                .child(r.clone()),
                        )
                    })
                    .child(
                        ui::mono(div())
                            .p(px(9.0))
                            .rounded(px(7.0))
                            .bg(tone.code_bg)
                            .border_1()
                            .border_color(tone.border_soft)
                            .text_size(ui::font_px(12.0))
                            .text_color(ui::text_primary())
                            .child(format!("$ {command}")),
                    )
                    .when_some(cwd.as_ref(), |el, c| {
                        el.child(
                            ui::mono(div())
                                .text_size(ui::font_px(10.5))
                                .text_color(ui::text_muted())
                                .child(format!("cwd: {c}")),
                        )
                    }),
                ApprovalDetail::FileChange {
                    path,
                    preview,
                    reason,
                } => div()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .when_some(reason.as_ref(), |el, r| {
                        el.child(
                            div()
                                .text_size(ui::font_px(11.5))
                                .text_color(ui::text_secondary())
                                .child(r.clone()),
                        )
                    })
                    .child(
                        ui::mono(div())
                            .text_size(ui::font_px(12.0))
                            .text_color(ui::text_primary())
                            .child(path.clone()),
                    )
                    .when(!preview.is_empty(), |el| {
                        let snippet: String =
                            preview.lines().take(10).collect::<Vec<_>>().join("\n");
                        el.child(
                            ui::mono(div())
                                .p(px(8.0))
                                .rounded(px(7.0))
                                .bg(tone.code_bg)
                                .border_1()
                                .border_color(tone.border_soft)
                                .text_size(ui::font_px(11.0))
                                .text_color(ui::text_secondary())
                                .child(snippet),
                        )
                    }),
                ApprovalDetail::Generic {
                    description,
                    input_json,
                } => div()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .child(
                        div()
                            .text_size(ui::font_px(12.0))
                            .text_color(ui::text_primary())
                            .child(description.clone()),
                    )
                    .when(!input_json.is_empty(), |el| {
                        let snippet: String = input_json.chars().take(400).collect();
                        el.child(
                            ui::mono(div())
                                .p(px(8.0))
                                .rounded(px(7.0))
                                .bg(tone.code_bg)
                                .border_1()
                                .border_color(tone.border_soft)
                                .text_size(ui::font_px(11.0))
                                .text_color(ui::text_muted())
                                .child(snippet),
                        )
                    }),
            };

            div()
                .w_full()
                .p(px(12.0))
                .rounded(px(12.0))
                .bg(tone.card_bg)
                .border_1()
                .border_color(ui::with_alpha(ui::color_attention(), 0.65))
                .flex()
                .flex_col()
                .gap(px(9.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .text_size(ui::font_px(12.0))
                                .text_color(ui::color_attention())
                                .child(icon(ICON_ALERT, 13.5, ui::color_attention()))
                                .child(format!("{title} ({tool_name})")),
                        )
                        .when(extra > 0, |el| {
                            el.child(
                                div()
                                    .text_size(ui::font_px(11.0))
                                    .text_color(ui::text_muted())
                                    .child(tr!("agentSession", "pendingMore", count = extra)),
                            )
                        }),
                )
                .child(detail_view)
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            action_btn(
                                format!("approve-once-{rid_allow}"),
                                t("agentSession", "allowOnce"),
                                ui::color_success(),
                                gpui::white(),
                            )
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                this.send_interaction_reply(
                                    InteractionReply::Approval {
                                        request_id: rid_allow.clone(),
                                        decision: ApprovalDecision::AllowOnce,
                                    },
                                    cx,
                                );
                            })),
                        )
                        .child(
                            action_btn(
                                format!("approve-sess-{rid_sess}"),
                                t("agentSession", "allowSession"),
                                tone.pill_bg,
                                ui::text_primary(),
                            )
                            .border_1()
                            .border_color(tone.border_card)
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                this.send_interaction_reply(
                                    InteractionReply::Approval {
                                        request_id: rid_sess.clone(),
                                        decision: ApprovalDecision::AllowForSession,
                                    },
                                    cx,
                                );
                            })),
                        )
                        .children(suggestions.iter().enumerate().map(|(sidx, sug)| {
                            let rid = request_id.clone();
                            let payload = sug.payload_json.clone();
                            action_btn(
                                format!("approve-sug-{rid}-{sidx}"),
                                &sug.label,
                                ui::accent_subtle(),
                                ui::accent(),
                            )
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                this.send_interaction_reply(
                                    InteractionReply::Approval {
                                        request_id: rid.clone(),
                                        decision: ApprovalDecision::AllowWithSuggestion {
                                            payload_json: payload.clone(),
                                        },
                                    },
                                    cx,
                                );
                            }))
                        }))
                        .child(
                            action_btn(
                                format!("approve-deny-{rid_deny}"),
                                t("agentSession", "deny"),
                                ui::with_alpha(ui::color_error(), 0.14),
                                ui::color_error(),
                            )
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                this.send_interaction_reply(
                                    InteractionReply::Approval {
                                        request_id: rid_deny.clone(),
                                        decision: ApprovalDecision::Deny { reason: None },
                                    },
                                    cx,
                                );
                            })),
                        )
                        .child(
                            ghost_action_btn(
                                format!("approve-cancel-{rid_cancel}"),
                                t("agentSession", "cancelTurn"),
                                ui::text_muted(),
                                tone,
                            )
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                this.send_interaction_reply(
                                    InteractionReply::Approval {
                                        request_id: rid_cancel.clone(),
                                        decision: ApprovalDecision::CancelTurn,
                                    },
                                    cx,
                                );
                            })),
                        ),
                )
                .into_any_element()
        }

        PendingInteraction::UserQuestion {
            request_id,
            questions,
            ..
        } => {
            let current_answers = drafts.get(request_id).cloned().unwrap_or_default();
            let rid_submit = request_id.clone();
            let all_answered = questions
                .iter()
                .all(|q| current_answers.get(&q.key).is_some_and(|v| !v.is_empty()));

            div()
                .w_full()
                .p(px(12.0))
                .rounded(px(12.0))
                .bg(tone.card_bg)
                .border_1()
                .border_color(ui::with_alpha(ui::color_attention(), 0.65))
                .flex()
                .flex_col()
                .gap(px(9.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .text_size(ui::font_px(12.0))
                                .text_color(ui::color_attention())
                                .child(icon(ICON_ALERT, 13.5, ui::color_attention()))
                                .child(t("agentSession", "questionTitle")),
                        )
                        .when(extra > 0, |el| {
                            el.child(
                                div()
                                    .text_size(ui::font_px(11.0))
                                    .text_color(ui::text_muted())
                                    .child(tr!("agentSession", "pendingMore", count = extra)),
                            )
                        }),
                )
                .children(questions.iter().enumerate().map(|(qidx, q)| {
                    let chosen = current_answers.get(&q.key).cloned().unwrap_or_default();
                    let chosen_set: Vec<&str> = chosen.split(", ").collect();
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .child(
                            div()
                                .text_size(ui::font_px(12.5))
                                .text_color(ui::text_primary())
                                .child(if q.header.is_empty() {
                                    q.question.clone()
                                } else {
                                    format!("[{}] {}", q.header, q.question)
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(px(6.0))
                                .children(q.options.iter().enumerate().map(|(oidx, opt)| {
                                    let selected = chosen_set.contains(&opt.label.as_str());
                                    let rid = request_id.clone();
                                    let qkey = q.key.clone();
                                    let label = opt.label.clone();
                                    let multi = q.multi_select;
                                    div()
                                        .id(SharedString::from(format!(
                                            "qopt-{rid}-{qidx}-{oidx}"
                                        )))
                                        .px(px(10.0))
                                        .py(px(5.0))
                                        .rounded(px(7.0))
                                        .bg(if selected {
                                            ui::accent_subtle()
                                        } else {
                                            tone.pill_bg
                                        })
                                        .border_1()
                                        .border_color(if selected {
                                            ui::accent()
                                        } else {
                                            tone.border_soft
                                        })
                                        .cursor_pointer()
                                        .hover(move |s| s.border_color(ui::accent()))
                                        .flex()
                                        .flex_col()
                                        .gap(px(1.5))
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(5.0))
                                                .text_size(ui::font_px(12.0))
                                                .text_color(if selected {
                                                    ui::accent()
                                                } else {
                                                    ui::text_primary()
                                                })
                                                .when(selected, |el| {
                                                    el.child(icon(ICON_CHECK, 11.5, ui::accent()))
                                                })
                                                .child(opt.label.clone()),
                                        )
                                        .when(!opt.description.is_empty(), |el| {
                                            el.child(
                                                div()
                                                    .text_size(ui::font_px(10.5))
                                                    .text_color(ui::text_muted())
                                                    .child(opt.description.clone()),
                                            )
                                        })
                                        .on_click(cx.listener(move |this, _, _window, cx| {
                                            this.toggle_question_option(
                                                &rid, &qkey, &label, multi, cx,
                                            );
                                        }))
                                })),
                        )
                }))
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .child(
                            action_btn(
                                format!("submit-q-{rid_submit}"),
                                t("agentSession", "submitAnswers"),
                                if all_answered {
                                    ui::accent()
                                } else {
                                    tone.pill_bg
                                },
                                if all_answered {
                                    gpui::white()
                                } else {
                                    ui::text_muted()
                                },
                            )
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                this.submit_question_answers(&rid_submit, cx);
                            })),
                        ),
                )
                .into_any_element()
        }
    };

    Some(
        div()
            .flex_none()
            .w_full()
            .flex()
            .justify_center()
            .px(px(24.0))
            .pt(px(6.0))
            .pb(px(4.0))
            .child(div().w_full().max_w(px(CONTENT_MAX_W)).child(card))
            .into_any_element(),
    )
}

fn action_btn(
    id: String,
    label: &str,
    bg: gpui::Hsla,
    fg: gpui::Hsla,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(SharedString::from(id))
        .px(px(11.0))
        .py(px(5.0))
        .rounded(px(7.0))
        .bg(bg)
        .text_size(ui::font_px(11.5))
        .text_color(fg)
        .cursor_pointer()
        .hover(|s| s.opacity(0.9))
        .child(label.to_string())
}

fn ghost_action_btn(
    id: String,
    label: &str,
    fg: gpui::Hsla,
    tone: SurfaceTone,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(SharedString::from(id))
        .px(px(11.0))
        .py(px(5.0))
        .rounded(px(7.0))
        .bg(gpui::transparent_black())
        .text_size(ui::font_px(11.5))
        .text_color(fg)
        .cursor_pointer()
        .hover(move |s| s.bg(tone.hover_bg).text_color(ui::text_primary()))
        .child(label.to_string())
}
