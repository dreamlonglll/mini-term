//! orca 风格粘性待办交互面板（§5.4）：
//! - 权限审批卡（`ToolApproval`）：Allow / Allow for this session / Deny、首项主按钮默认获焦带 `↵`、
//!   底部理由框「Or tell X what to do instead…」（有内容切为「Deny and send」、Esc 清空、在卡上打字自动进入）、
//!   长命令默认 3 行 + Details、展示 Reason / Needs access to、`×` 取消回合、提交中全禁用、失败退回主输入框草稿；
//! - 计划审批卡（`PlanApproval`）：Approve plan（批准后自动恢复原权限模式）/ Keep planning / Send and keep planning；
//! - 提问卡（`UserQuestion`）：分步导航（`1 of 3`、`‹ ›`、已答 ✓）、数字徽标 1–9（选中变绿 ✓）、
//!   绿色 `Recommended` 徽章、描述与代码预览、单选 200ms 自动下一题、多选手动确认、自由输入、Back / Skip→Next / Submit ↵；
//! - 多待处理可折叠成输入框上方紧凑 strip；卡片顶替草稿时不抢焦点；忽略按键自动重复（`event.is_held`）。

use std::collections::HashMap;
use std::time::Duration;

use gpui::{
    AnyElement, AppContext as _, Context, Entity, FocusHandle, FontWeight, InteractiveElement,
    IntoElement, KeyDownEvent, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Task, Window, div, prelude::FluentBuilder as _, px,
    relative,
};
use gpui_component::Sizable as _;
use gpui_component::input::{Input, InputState};
use mt_app_core::agent_session::{
    AgentDriverKind, ApprovalDecision, ApprovalDetail, InteractionReply, InteractiveQuestion,
    PendingInteraction,
};

use crate::i18n::{t, tr};
use crate::ui;

use super::AgentSessionView;
use super::icons::{
    ICON_ALERT, ICON_CHECK, ICON_CHEVRON_DOWN, ICON_CHEVRON_RIGHT, ICON_CLOSE, ICON_PLAN, icon,
};
use super::theme::{ChatTokens, ChatTypography};

/// 单选选中后自动跳到下一题的停留延迟（orca §5.4：200ms）。
const QUESTION_AUTO_ADVANCE_DELAY: Duration = Duration::from_millis(200);

/// 命令详情折叠前的最大展示行数（orca §5.4：3 行）。
const APPROVAL_CMD_PREVIEW_LINES: usize = 3;

/// 挂在 `AgentSessionView` 上的交互卡状态机。
pub(super) struct InteractionCardState {
    pub active_request_id: Option<String>,
    pub collapsed: bool,
    pub submitting_choice: Option<String>,
    pub details_expanded: bool,
    pub focused_btn_idx: usize,
    pub reason_input: Entity<InputState>,
    pub question_input: Entity<InputState>,
    pub question_step: usize,
    pub question_focus_row: usize,
    /// 新卡顶替正在编辑的主输入框草稿时为 `true`，防止抢焦点/劫持打字。
    pub yielded_to_draft: bool,
    pub card_focus: FocusHandle,
    pub auto_advance_task: Option<Task<()>>,
}

impl InteractionCardState {
    pub fn new(window: &mut Window, cx: &mut Context<AgentSessionView>) -> Self {
        let reason_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("agentSession", "approvalReasonPlaceholder", agent = "AI"))
        });
        let question_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t("agentSession", "questionOtherPlaceholder"))
        });
        Self {
            active_request_id: None,
            collapsed: false,
            submitting_choice: None,
            details_expanded: false,
            focused_btn_idx: 0,
            reason_input,
            question_input,
            question_step: 0,
            question_focus_row: 0,
            yielded_to_draft: false,
            card_focus: cx.focus_handle(),
            auto_advance_task: None,
        }
    }

    /// 当首条待处理交互发生切换时重置卡片瞬态，并按 orca `use-native-chat-prompt-card-focus` 决定焦点：
    /// - `take_focus`：焦点此刻在本面板里（或无人持有）、且不在查找条 / 排队编辑里 → 卡片接焦点；
    /// - `mid_draft`：被顶替的输入框正获焦且草稿非空 → 焦点落在卡片容器而不是默认按钮
    ///   （`yielded_to_draft`，Enter 不会误批准），草稿留在输入框实体里不丢。
    pub fn sync_for_pending(
        &mut self,
        first: Option<&PendingInteraction>,
        driver: AgentDriverKind,
        take_focus: bool,
        mid_draft: bool,
        window: &mut Window,
        cx: &mut Context<AgentSessionView>,
    ) {
        let next_id = first.map(|p| p.request_id().to_string());
        if self.active_request_id == next_id {
            return;
        }
        self.active_request_id = next_id;
        self.collapsed = false;
        self.submitting_choice = None;
        self.details_expanded = false;
        self.focused_btn_idx = 0;
        self.question_step = 0;
        self.question_focus_row = 0;
        self.auto_advance_task = None;
        self.yielded_to_draft = mid_draft;

        let agent_name = driver.label();
        self.reason_input.update(cx, |inp, cx| {
            inp.set_value(String::new(), window, cx);
            inp.set_placeholder(
                tr!("agentSession", "approvalReasonPlaceholder", agent = agent_name),
                window,
                cx,
            );
        });
        self.question_input.update(cx, |inp, cx| {
            inp.set_value(String::new(), window, cx);
        });

        // 卡片顶替了输入框：焦点在面板里就交给卡片（未让位时首项主按钮默认获焦带 ↵）
        if first.is_some() && take_focus {
            self.card_focus.focus(window, cx);
        }
    }
}

/// 拆分选项标签中的 `(Recommended)` 标注，供绿色 Recommended 徽章展示。
pub(super) fn split_recommended_label(raw: &str) -> (&str, bool) {
    for suffix in ["(Recommended)", "(recommended)", "（推荐）", "(推荐)"] {
        if let Some(stripped) = raw.trim().strip_suffix(suffix) {
            return (stripped.trim_end(), true);
        }
    }
    (raw.trim(), false)
}

/// 渲染第一条待用户处理的交互卡（支持折叠 strip、审批卡、计划审批卡与分步提问卡）。
/// `scroll_body`：dock 分级收缩到「交互卡内滚」档（orca `data-dock-fit~=card`）时卡片可压矮、内部滚动。
#[allow(clippy::too_many_arguments)]
pub(super) fn render_pending_interaction(
    view: &AgentSessionView,
    pending: &[PendingInteraction],
    drafts: &HashMap<String, HashMap<String, String>>,
    scroll_body: bool,
    tokens: ChatTokens,
    typo: ChatTypography,
    cx: &mut Context<AgentSessionView>,
) -> Option<AnyElement> {
    let first = pending.first()?;
    let total = pending.len();
    let extra = total.saturating_sub(1);
    let card_state = &view.interaction_card;

    let apply_max_w = move |d: gpui::Div| -> gpui::Div {
        if let Some(w) = typo.max_width_px {
            d.max_w(px(w))
        } else {
            d
        }
    };

    // 折叠态：输入框上方一条紧凑 strip，保留待处理计数与快捷展开入口
    if card_state.collapsed {
        let strip_title = match first {
            PendingInteraction::ToolApproval { title, tool_name, .. } => {
                if title.trim().is_empty() {
                    tool_name.clone()
                } else {
                    title.clone()
                }
            }
            PendingInteraction::PlanApproval { .. } => {
                t("agentSession", "planApprovalTitle").to_string()
            }
            PendingInteraction::UserQuestion { questions, .. } => questions
                .first()
                .map(|q| q.question.clone())
                .unwrap_or_else(|| t("agentSession", "questionTitle").to_string()),
        };

        return Some(
            div()
                .flex_none()
                .w_full()
                .flex()
                .justify_center()
                .px(px(24.0))
                .pb(px(6.0))
                .child(
                    apply_max_w(div().w_full()).child(
                        div()
                            .id("interaction-collapsed-strip")
                            .w_full()
                            .px(px(12.0))
                            .py(px(7.0))
                            .rounded(px(10.0))
                            .bg(tokens.card_bg)
                            .border_1()
                            .border_color(tokens.attention)
                            .cursor_pointer()
                            .hover(move |s| s.bg(tokens.hover_bg))
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.interaction_card.collapsed = false;
                                this.interaction_card.yielded_to_draft = false;
                                this.interaction_card.card_focus.focus(window, cx);
                                cx.notify();
                            }))
                            .child(icon(ICON_ALERT, 13.0, tokens.attention))
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(typo.xs_size())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(tokens.text_strong)
                                    .child(tr!(
                                        "agentSession",
                                        "approvalCardCollapsed",
                                        count = total
                                    )),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(typo.xxs_size())
                                    .text_color(tokens.text_muted)
                                    .child(strip_title),
                            )
                            .child(icon(ICON_CHEVRON_RIGHT, 12.0, tokens.text_muted)),
                    ),
                )
                .into_any_element(),
        );
    }

    let is_submitting = card_state.submitting_choice.is_some();
    let submitting_tag = card_state.submitting_choice.clone();

    let card_inner = match first {
        PendingInteraction::ToolApproval {
            request_id,
            tool_name,
            title,
            detail,
            suggestions,
            decision_reason,
            blocked_path,
            ..
        } => render_tool_approval_card(
            view,
            request_id,
            tool_name,
            title,
            detail,
            suggestions,
            decision_reason.as_deref(),
            blocked_path.as_deref(),
            extra,
            is_submitting,
            submitting_tag.as_deref(),
            tokens,
            typo,
            cx,
        ),
        PendingInteraction::PlanApproval {
            request_id,
            plan_markdown,
            ..
        } => render_plan_approval_card(
            view,
            request_id,
            plan_markdown,
            extra,
            is_submitting,
            submitting_tag.as_deref(),
            tokens,
            typo,
            cx,
        ),
        PendingInteraction::UserQuestion {
            request_id,
            questions,
            ..
        } => render_question_card(
            view,
            request_id,
            questions,
            drafts.get(request_id),
            extra,
            is_submitting,
            tokens,
            typo,
            cx,
        ),
    };

    let card_focus = card_state.card_focus.clone();

    Some(
        div()
            .when(!scroll_body, |el| el.flex_none())
            .when(scroll_body, |el| el.flex_shrink(1.0).min_h(px(0.0)))
            .w_full()
            .flex()
            .justify_center()
            .px(px(24.0))
            .pb(px(8.0))
            .child(
                apply_max_w(div().w_full())
                    .when(scroll_body, |el| el.min_h(px(0.0)).flex().flex_col())
                    .child(
                    div()
                        .id("agent-interaction-card-root")
                        .track_focus(&card_focus)
                        .w_full()
                        .when(scroll_body, |el| {
                            el.flex_shrink(1.0).min_h(px(0.0)).overflow_y_scroll()
                        })
                        .rounded(px(12.0))
                        .bg(tokens.card_bg)
                        .border_1()
                        .border_color(tokens.border_card)
                        .shadow_md()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _window, _cx| {
                                this.interaction_card.yielded_to_draft = false;
                            }),
                        )
                        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                            this.handle_interaction_key_down(event, window, cx);
                        }))
                        .child(card_inner),
                ),
            )
            .into_any_element(),
    )
}

#[allow(clippy::too_many_arguments)]
fn render_tool_approval_card(
    view: &AgentSessionView,
    request_id: &str,
    tool_name: &str,
    title: &str,
    detail: &ApprovalDetail,
    suggestions: &[mt_app_core::agent_session::ApprovalSuggestion],
    decision_reason: Option<&str>,
    blocked_path: Option<&str>,
    extra: usize,
    is_submitting: bool,
    submitting_tag: Option<&str>,
    tokens: ChatTokens,
    typo: ChatTypography,
    cx: &mut Context<AgentSessionView>,
) -> gpui::Div {
    let reason_text = view.interaction_card.reason_input.read(cx).value().to_string();
    let has_reason = !reason_text.trim().is_empty();
    let details_expanded = view.interaction_card.details_expanded;
    let focused_idx = view.interaction_card.focused_btn_idx;

    let effective_reason = decision_reason.or(match detail {
        ApprovalDetail::Command { reason, .. } | ApprovalDetail::FileChange { reason, .. } => {
            reason.as_deref()
        }
        ApprovalDetail::Generic { .. } => None,
    });

    let detail_view = match detail {
        ApprovalDetail::Command { command, cwd, .. } => {
            let total_lines = command.lines().count();
            let is_long = total_lines > APPROVAL_CMD_PREVIEW_LINES;
            let shown_cmd = if is_long && !details_expanded {
                let head: String = command
                    .lines()
                    .take(APPROVAL_CMD_PREVIEW_LINES)
                    .collect::<Vec<_>>()
                    .join("\n");
                format!("{head}\n…")
            } else {
                command.clone()
            };
            div()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .child(
                    div()
                        .rounded(px(7.0))
                        .bg(tokens.code_bg)
                        .border_1()
                        .border_color(tokens.code_border)
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .child(
                            ui::mono(div())
                                .p(px(9.0))
                                .text_size(typo.code_size())
                                .line_height(relative(1.45))
                                .text_color(tokens.text_strong)
                                .child(format!("$ {shown_cmd}")),
                        )
                        .when(is_long, |el| {
                            el.child(
                                div()
                                    .id("approval-cmd-details-toggle")
                                    .px(px(9.0))
                                    .py(px(4.0))
                                    .border_t_1()
                                    .border_color(tokens.code_border)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(tokens.hover_bg))
                                    .text_size(typo.xxs_size())
                                    .text_color(tokens.link)
                                    .child(if details_expanded {
                                        t("agentSession", "approvalHideDetails")
                                    } else {
                                        t("agentSession", "approvalDetails")
                                    })
                                    .on_click(cx.listener(|this, _, _window, cx| {
                                        this.interaction_card.details_expanded =
                                            !this.interaction_card.details_expanded;
                                        cx.notify();
                                    })),
                            )
                        }),
                )
                .when_some(cwd.as_ref(), |el, c| {
                    el.child(
                        ui::mono(div())
                            .text_size(typo.xxs_size())
                            .text_color(tokens.text_muted)
                            .child(format!("cwd: {c}")),
                    )
                })
        }
        ApprovalDetail::FileChange { path, preview, .. } => div()
            .flex()
            .flex_col()
            .gap(px(5.0))
            .child(
                ui::mono(div())
                    .text_size(typo.code_size())
                    .text_color(tokens.text_strong)
                    .child(path.clone()),
            )
            .when(!preview.is_empty(), |el| {
                let limit = if details_expanded { 40 } else { 8 };
                let snippet: String = preview.lines().take(limit).collect::<Vec<_>>().join("\n");
                let has_more = preview.lines().count() > 8;
                el.child(
                    div()
                        .rounded(px(7.0))
                        .bg(tokens.code_bg)
                        .border_1()
                        .border_color(tokens.code_border)
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .child(
                            ui::mono(div())
                                .p(px(8.0))
                                .text_size(typo.xxs_size())
                                .text_color(tokens.text_body)
                                .child(snippet),
                        )
                        .when(has_more, |d| {
                            d.child(
                                div()
                                    .id("approval-file-details-toggle")
                                    .px(px(8.0))
                                    .py(px(3.5))
                                    .border_t_1()
                                    .border_color(tokens.code_border)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(tokens.hover_bg))
                                    .text_size(typo.xxs_size())
                                    .text_color(tokens.link)
                                    .child(if details_expanded {
                                        t("agentSession", "approvalHideDetails")
                                    } else {
                                        t("agentSession", "approvalDetails")
                                    })
                                    .on_click(cx.listener(|this, _, _window, cx| {
                                        this.interaction_card.details_expanded =
                                            !this.interaction_card.details_expanded;
                                        cx.notify();
                                    })),
                            )
                        }),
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
                    .text_size(typo.xs_size())
                    .text_color(tokens.text_body)
                    .child(description.clone()),
            )
            .when(!input_json.is_empty(), |el| {
                let limit = if details_expanded { 30 } else { 5 };
                let snippet: String = input_json
                    .lines()
                    .take(limit)
                    .collect::<Vec<_>>()
                    .join("\n");
                el.child(
                    ui::mono(div())
                        .p(px(8.0))
                        .rounded(px(7.0))
                        .bg(tokens.code_bg)
                        .border_1()
                        .border_color(tokens.code_border)
                        .text_size(typo.xxs_size())
                        .text_color(tokens.text_muted)
                        .child(snippet),
                )
            }),
    };

    let rid_allow = request_id.to_string();
    let rid_sess = request_id.to_string();
    let rid_deny = request_id.to_string();
    let rid_cancel = request_id.to_string();
    let rid_deny_send = request_id.to_string();

    div()
        .p(px(12.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        // 头部：图标 + 标题 + 工具名 + 队列余量 + 折叠 + × 取消回合
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(7.0))
                .child(icon(ICON_ALERT, 14.0, tokens.attention))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(typo.xs_size())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(tokens.text_strong)
                        .child(format!("{title} · {tool_name}")),
                )
                .when(extra > 0, |el| {
                    el.child(
                        div()
                            .flex_none()
                            .px(px(6.0))
                            .py(px(1.5))
                            .rounded(px(5.0))
                            .bg(tokens.pill_bg)
                            .text_size(typo.xxs_size())
                            .text_color(tokens.text_muted)
                            .child(tr!("agentSession", "pendingMore", count = extra)),
                    )
                })
                .child(
                    div()
                        .id("approval-collapse-btn")
                        .w(px(22.0))
                        .h(px(22.0))
                        .rounded(px(5.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(move |s| s.bg(tokens.hover_bg))
                        .child(icon(ICON_CHEVRON_DOWN, 11.5, tokens.text_muted))
                        .on_click(cx.listener(|this, _, _window, cx| {
                            this.interaction_card.collapsed = true;
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .id("approval-cancel-x-btn")
                        .w(px(22.0))
                        .h(px(22.0))
                        .rounded(px(5.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(!is_submitting, |el| {
                            el.cursor_pointer()
                                .hover(move |s| s.bg(tokens.hover_bg))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.submit_interaction_reply(
                                        "cancel",
                                        InteractionReply::Approval {
                                            request_id: rid_cancel.clone(),
                                            decision: ApprovalDecision::CancelTurn,
                                        },
                                        None,
                                        window,
                                        cx,
                                    );
                                }))
                        })
                        .child(icon(ICON_CLOSE, 11.5, tokens.text_muted)),
                ),
        )
        // D5: Reason 与 Needs access to 元信息行
        .when(effective_reason.is_some() || blocked_path.is_some(), |el| {
            el.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .when_some(effective_reason, |col, r| {
                        col.child(
                            div()
                                .flex()
                                .items_start()
                                .gap(px(6.0))
                                .text_size(typo.xxs_size())
                                .child(
                                    div()
                                        .flex_none()
                                        .text_color(tokens.text_subtle)
                                        .child(format!("{}:", t("agentSession", "approvalReason"))),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .text_color(tokens.text_body)
                                        .child(r.to_string()),
                                ),
                        )
                    })
                    .when_some(blocked_path, |col, path| {
                        col.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .text_size(typo.xxs_size())
                                .child(
                                    div()
                                        .flex_none()
                                        .text_color(tokens.text_subtle)
                                        .child(format!(
                                            "{}:",
                                            t("agentSession", "approvalNeedsAccess")
                                        )),
                                )
                                .child(
                                    ui::mono(div())
                                        .flex_1()
                                        .truncate()
                                        .text_color(tokens.warning)
                                        .child(path.to_string()),
                                ),
                        )
                    }),
            )
        })
        .child(detail_view)
        // 底部理由框：输入后只剩「Deny and send」，Esc 清空
        .child(
            div()
                .w_full()
                .rounded(px(7.0))
                .bg(tokens.code_bg)
                .border_1()
                .border_color(tokens.border_soft)
                .px(px(6.0))
                .py(px(2.0))
                .child(
                    Input::new(&view.interaction_card.reason_input)
                        .appearance(false)
                        .small(),
                ),
        )
        // 按钮区：输入理由时仅显示单一实心「Deny and send」，否则展示 Allow(主/↵) / Allow session / 建议 / Deny
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .when(has_reason, |el| {
                    let reason_owned = reason_text.trim().to_string();
                    let label = if submitting_tag == Some("deny_send") {
                        t("agentSession", "approvalSubmitting")
                    } else {
                        t("agentSession", "denyAndSend")
                    };
                    el.child(
                        primary_action_btn(
                            "approve-deny-send",
                            label,
                            true,
                            is_submitting,
                            tokens,
                            typo,
                        )
                        .when(!is_submitting, |b| {
                            b.on_click(cx.listener(move |this, _, window, cx| {
                                let r = reason_owned.clone();
                                this.submit_interaction_reply(
                                    "deny_send",
                                    InteractionReply::Approval {
                                        request_id: rid_deny_send.clone(),
                                        decision: ApprovalDecision::Deny {
                                            reason: Some(r.clone()),
                                        },
                                    },
                                    Some(r),
                                    window,
                                    cx,
                                );
                            }))
                        }),
                    )
                })
                .when(!has_reason, |el| {
                    let allow_label = if submitting_tag == Some("allow_once") {
                        t("agentSession", "approvalSubmitting")
                    } else {
                        t("agentSession", "allowOnce")
                    };
                    let sess_label = if submitting_tag == Some("allow_session") {
                        t("agentSession", "approvalSubmitting")
                    } else {
                        t("agentSession", "allowSession")
                    };
                    let deny_label = if submitting_tag == Some("deny") {
                        t("agentSession", "approvalSubmitting")
                    } else {
                        t("agentSession", "deny")
                    };
                    el.child(
                        primary_action_btn(
                            "approve-once",
                            allow_label,
                            focused_idx == 0,
                            is_submitting,
                            tokens,
                            typo,
                        )
                        .when(!is_submitting, |b| {
                            b.on_click(cx.listener(move |this, _, window, cx| {
                                this.submit_interaction_reply(
                                    "allow_once",
                                    InteractionReply::Approval {
                                        request_id: rid_allow.clone(),
                                        decision: ApprovalDecision::AllowOnce,
                                    },
                                    None,
                                    window,
                                    cx,
                                );
                            }))
                        }),
                    )
                    .child(
                        secondary_action_btn(
                            "approve-session",
                            sess_label,
                            focused_idx == 1,
                            is_submitting,
                            tokens,
                            typo,
                        )
                        .when(!is_submitting, |b| {
                            b.on_click(cx.listener(move |this, _, window, cx| {
                                this.submit_interaction_reply(
                                    "allow_session",
                                    InteractionReply::Approval {
                                        request_id: rid_sess.clone(),
                                        decision: ApprovalDecision::AllowForSession,
                                    },
                                    None,
                                    window,
                                    cx,
                                );
                            }))
                        }),
                    )
                    .children(suggestions.iter().enumerate().map(|(sidx, sug)| {
                        let rid = request_id.to_string();
                        let payload = sug.payload_json.clone();
                        let tag = format!("sug-{sidx}");
                        secondary_action_btn(
                            SharedString::from(format!("approve-sug-{sidx}")),
                            sug.label.clone(),
                            false,
                            is_submitting,
                            tokens,
                            typo,
                        )
                        .when(!is_submitting, |b| {
                            b.on_click(cx.listener(move |this, _, window, cx| {
                                this.submit_interaction_reply(
                                    &tag,
                                    InteractionReply::Approval {
                                        request_id: rid.clone(),
                                        decision: ApprovalDecision::AllowWithSuggestion {
                                            payload_json: payload.clone(),
                                        },
                                    },
                                    None,
                                    window,
                                    cx,
                                );
                            }))
                        })
                    }))
                    .child(
                        secondary_action_btn(
                            "approve-deny",
                            deny_label,
                            focused_idx == 2,
                            is_submitting,
                            tokens,
                            typo,
                        )
                        .when(!is_submitting, |b| {
                            b.on_click(cx.listener(move |this, _, window, cx| {
                                this.submit_interaction_reply(
                                    "deny",
                                    InteractionReply::Approval {
                                        request_id: rid_deny.clone(),
                                        decision: ApprovalDecision::Deny { reason: None },
                                    },
                                    None,
                                    window,
                                    cx,
                                );
                            }))
                        }),
                    )
                }),
        )
}

#[allow(clippy::too_many_arguments)]
fn render_plan_approval_card(
    view: &AgentSessionView,
    request_id: &str,
    plan_markdown: &str,
    extra: usize,
    is_submitting: bool,
    submitting_tag: Option<&str>,
    tokens: ChatTokens,
    typo: ChatTypography,
    cx: &mut Context<AgentSessionView>,
) -> gpui::Div {
    let reason_text = view.interaction_card.reason_input.read(cx).value().to_string();
    let has_reason = !reason_text.trim().is_empty();
    let details_expanded = view.interaction_card.details_expanded;
    let focused_idx = view.interaction_card.focused_btn_idx;

    let rid_approve = request_id.to_string();
    let rid_keep = request_id.to_string();
    let rid_keep_send = request_id.to_string();
    let rid_cancel = request_id.to_string();

    let preview_lines = if details_expanded { 40 } else { 6 };
    let total_lines = plan_markdown.lines().count();
    let snippet: String = plan_markdown
        .lines()
        .take(preview_lines)
        .collect::<Vec<_>>()
        .join("\n");

    div()
        .p(px(12.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(7.0))
                .child(icon(ICON_PLAN, 14.0, tokens.accent))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(typo.xs_size())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(tokens.text_strong)
                        .child(t("agentSession", "planApprovalTitle")),
                )
                .when(extra > 0, |el| {
                    el.child(
                        div()
                            .flex_none()
                            .px(px(6.0))
                            .py(px(1.5))
                            .rounded(px(5.0))
                            .bg(tokens.pill_bg)
                            .text_size(typo.xxs_size())
                            .text_color(tokens.text_muted)
                            .child(tr!("agentSession", "pendingMore", count = extra)),
                    )
                })
                .child(
                    div()
                        .id("plan-approval-collapse")
                        .w(px(22.0))
                        .h(px(22.0))
                        .rounded(px(5.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(move |s| s.bg(tokens.hover_bg))
                        .child(icon(ICON_CHEVRON_DOWN, 11.5, tokens.text_muted))
                        .on_click(cx.listener(|this, _, _window, cx| {
                            this.interaction_card.collapsed = true;
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .id("plan-approval-cancel")
                        .w(px(22.0))
                        .h(px(22.0))
                        .rounded(px(5.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(!is_submitting, |el| {
                            el.cursor_pointer()
                                .hover(move |s| s.bg(tokens.hover_bg))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.submit_interaction_reply(
                                        "cancel",
                                        InteractionReply::Approval {
                                            request_id: rid_cancel.clone(),
                                            decision: ApprovalDecision::CancelTurn,
                                        },
                                        None,
                                        window,
                                        cx,
                                    );
                                }))
                        })
                        .child(icon(ICON_CLOSE, 11.5, tokens.text_muted)),
                ),
        )
        .when(!plan_markdown.trim().is_empty(), |el| {
            el.child(
                div()
                    .rounded(px(7.0))
                    .bg(tokens.code_bg)
                    .border_1()
                    .border_color(tokens.code_border)
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .p(px(9.0))
                            .text_size(typo.xs_size())
                            .line_height(relative(1.5))
                            .text_color(tokens.text_body)
                            .child(snippet),
                    )
                    .when(total_lines > 6, |d| {
                        d.child(
                            div()
                                .id("plan-approval-details-toggle")
                                .px(px(9.0))
                                .py(px(4.0))
                                .border_t_1()
                                .border_color(tokens.code_border)
                                .cursor_pointer()
                                .hover(move |s| s.bg(tokens.hover_bg))
                                .text_size(typo.xxs_size())
                                .text_color(tokens.link)
                                .child(if details_expanded {
                                    t("agentSession", "approvalHideDetails")
                                } else {
                                    t("agentSession", "approvalDetails")
                                })
                                .on_click(cx.listener(|this, _, _window, cx| {
                                    this.interaction_card.details_expanded =
                                        !this.interaction_card.details_expanded;
                                    cx.notify();
                                })),
                        )
                    }),
            )
        })
        .child(
            div()
                .w_full()
                .rounded(px(7.0))
                .bg(tokens.code_bg)
                .border_1()
                .border_color(tokens.border_soft)
                .px(px(6.0))
                .py(px(2.0))
                .child(
                    Input::new(&view.interaction_card.reason_input)
                        .appearance(false)
                        .small(),
                ),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .when(has_reason, |el| {
                    let reason_owned = reason_text.trim().to_string();
                    let label = if submitting_tag == Some("keep_send") {
                        t("agentSession", "approvalSubmitting")
                    } else {
                        t("agentSession", "sendAndKeepPlanning")
                    };
                    el.child(
                        primary_action_btn(
                            "plan-send-keep",
                            label,
                            true,
                            is_submitting,
                            tokens,
                            typo,
                        )
                        .when(!is_submitting, |b| {
                            b.on_click(cx.listener(move |this, _, window, cx| {
                                let r = reason_owned.clone();
                                this.submit_interaction_reply(
                                    "keep_send",
                                    InteractionReply::Approval {
                                        request_id: rid_keep_send.clone(),
                                        decision: ApprovalDecision::Deny {
                                            reason: Some(r.clone()),
                                        },
                                    },
                                    Some(r),
                                    window,
                                    cx,
                                );
                            }))
                        }),
                    )
                })
                .when(!has_reason, |el| {
                    let approve_lbl = if submitting_tag == Some("approve_plan") {
                        t("agentSession", "approvalSubmitting")
                    } else {
                        t("agentSession", "approvePlan")
                    };
                    let keep_lbl = if submitting_tag == Some("keep_plan") {
                        t("agentSession", "approvalSubmitting")
                    } else {
                        t("agentSession", "keepPlanning")
                    };
                    el.child(
                        primary_action_btn(
                            "plan-approve",
                            approve_lbl,
                            focused_idx == 0,
                            is_submitting,
                            tokens,
                            typo,
                        )
                        .when(!is_submitting, |b| {
                            b.on_click(cx.listener(move |this, _, window, cx| {
                                this.submit_interaction_reply(
                                    "approve_plan",
                                    InteractionReply::Approval {
                                        request_id: rid_approve.clone(),
                                        decision: ApprovalDecision::AllowOnce,
                                    },
                                    None,
                                    window,
                                    cx,
                                );
                            }))
                        }),
                    )
                    .child(
                        secondary_action_btn(
                            "plan-keep",
                            keep_lbl,
                            focused_idx == 1,
                            is_submitting,
                            tokens,
                            typo,
                        )
                        .when(!is_submitting, |b| {
                            b.on_click(cx.listener(move |this, _, window, cx| {
                                this.submit_interaction_reply(
                                    "keep_plan",
                                    InteractionReply::Approval {
                                        request_id: rid_keep.clone(),
                                        decision: ApprovalDecision::Deny { reason: None },
                                    },
                                    None,
                                    window,
                                    cx,
                                );
                            }))
                        }),
                    )
                }),
        )
}

#[allow(clippy::too_many_arguments)]
fn render_question_card(
    view: &AgentSessionView,
    request_id: &str,
    questions: &[InteractiveQuestion],
    draft: Option<&HashMap<String, String>>,
    extra: usize,
    is_submitting: bool,
    tokens: ChatTokens,
    typo: ChatTypography,
    cx: &mut Context<AgentSessionView>,
) -> gpui::Div {
    let total_q = questions.len().max(1);
    let step = view.interaction_card.question_step.min(total_q - 1);
    let focus_row = view.interaction_card.question_focus_row;
    let Some(q) = questions.get(step) else {
        return div();
    };

    let current_ans = draft.and_then(|d| d.get(&q.key)).cloned().unwrap_or_default();
    let is_answered = !current_ans.trim().is_empty();
    let any_answered = draft.is_some_and(|d| d.values().any(|v| !v.trim().is_empty()))
        || !view
            .interaction_card
            .question_input
            .read(cx)
            .value()
            .trim()
            .is_empty();
    let is_last = step + 1 >= total_q;
    let rid_submit = request_id.to_string();
    let rid_cancel = request_id.to_string();

    div()
        .p(px(12.0))
        .flex()
        .flex_col()
        .gap(px(9.0))
        // 头部：问号图标 + 问题 + "1 of 3" + ‹ › + 已答 ✓ + 折叠 + ×
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(7.0))
                .child(
                    div()
                        .flex_none()
                        .w(px(18.0))
                        .h(px(18.0))
                        .rounded_full()
                        .bg(tokens.accent_subtle)
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(typo.xxs_size())
                        .font_weight(FontWeight::BOLD)
                        .text_color(tokens.accent)
                        .child("?"),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(typo.xs_size())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(tokens.text_strong)
                        .child(q.question.clone()),
                )
                .when(is_answered, |el| {
                    el.child(icon(ICON_CHECK, 12.5, tokens.success))
                })
                .when(total_q > 1, |el| {
                    el.child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                ui::mono(div())
                                    .text_size(typo.xxs_size())
                                    .text_color(tokens.text_muted)
                                    .child(tr!(
                                        "agentSession",
                                        "questionOf",
                                        current = step + 1,
                                        total = total_q
                                    )),
                            )
                            .child(
                                div()
                                    .id("q-nav-prev")
                                    .w(px(20.0))
                                    .h(px(20.0))
                                    .rounded(px(4.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(typo.xs_size())
                                    .text_color(if step > 0 {
                                        tokens.text_body
                                    } else {
                                        tokens.text_subtle
                                    })
                                    .when(step > 0, |b| {
                                        b.cursor_pointer()
                                            .hover(move |s| s.bg(tokens.hover_bg))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.navigate_question_step(-1, window, cx);
                                            }))
                                    })
                                    .child("‹"),
                            )
                            .child(
                                div()
                                    .id("q-nav-next")
                                    .w(px(20.0))
                                    .h(px(20.0))
                                    .rounded(px(4.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(typo.xs_size())
                                    .text_color(if !is_last {
                                        tokens.text_body
                                    } else {
                                        tokens.text_subtle
                                    })
                                    .when(!is_last, |b| {
                                        b.cursor_pointer()
                                            .hover(move |s| s.bg(tokens.hover_bg))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.navigate_question_step(1, window, cx);
                                            }))
                                    })
                                    .child("›"),
                            ),
                    )
                })
                .when(extra > 0, |el| {
                    el.child(
                        div()
                            .flex_none()
                            .px(px(6.0))
                            .py(px(1.5))
                            .rounded(px(5.0))
                            .bg(tokens.pill_bg)
                            .text_size(typo.xxs_size())
                            .text_color(tokens.text_muted)
                            .child(tr!("agentSession", "pendingMore", count = extra)),
                    )
                })
                .child(
                    div()
                        .id("q-collapse-btn")
                        .w(px(22.0))
                        .h(px(22.0))
                        .rounded(px(5.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(move |s| s.bg(tokens.hover_bg))
                        .child(icon(ICON_CHEVRON_DOWN, 11.5, tokens.text_muted))
                        .on_click(cx.listener(|this, _, _window, cx| {
                            this.interaction_card.collapsed = true;
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .id("q-cancel-btn")
                        .w(px(22.0))
                        .h(px(22.0))
                        .rounded(px(5.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(!is_submitting, |el| {
                            el.cursor_pointer()
                                .hover(move |s| s.bg(tokens.hover_bg))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.submit_interaction_reply(
                                        "cancel",
                                        InteractionReply::Approval {
                                            request_id: rid_cancel.clone(),
                                            decision: ApprovalDecision::CancelTurn,
                                        },
                                        None,
                                        window,
                                        cx,
                                    );
                                }))
                        })
                        .child(icon(ICON_CLOSE, 11.5, tokens.text_muted)),
                ),
        )
        // 选项瓦片列表（数字徽标 1–9，选中变绿 ✓，Recommended 绿色徽章，描述与可选代码预览）
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .children(q.options.iter().enumerate().map(|(oidx, opt)| {
                    let selected = if q.multi_select {
                        current_ans.split(", ").any(|p| p == opt.label)
                    } else {
                        current_ans == opt.label
                    };
                    let focused = focus_row == oidx;
                    let (clean_label, is_recommended) = split_recommended_label(&opt.label);
                    let rid = request_id.to_string();
                    let qkey = q.key.clone();
                    let label_val = opt.label.clone();
                    let multi = q.multi_select;
                    let has_code_preview = opt.description.contains("```")
                        || opt.description.contains('\n');

                    div()
                        .id(SharedString::from(format!("q-tile-{step}-{oidx}")))
                        .w_full()
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .bg(if selected {
                            tokens.accent_subtle
                        } else if focused {
                            tokens.hover_bg
                        } else {
                            tokens.code_bg
                        })
                        .border_1()
                        .border_color(if selected {
                            tokens.accent
                        } else if focused {
                            tokens.border_card
                        } else {
                            tokens.border_soft
                        })
                        .when(!is_submitting, |el| {
                            el.cursor_pointer()
                                .hover(move |s| s.bg(tokens.hover_bg))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.interaction_card.question_focus_row = oidx;
                                    this.select_question_option_and_maybe_advance(
                                        &rid,
                                        &qkey,
                                        &label_val,
                                        multi,
                                        window,
                                        cx,
                                    );
                                }))
                        })
                        .flex()
                        .items_start()
                        .gap(px(8.0))
                        // 数字徽标 / 选中绿 ✓
                        .child(
                            div()
                                .flex_none()
                                .mt(px(1.0))
                                .w(px(18.0))
                                .h(px(18.0))
                                .rounded(px(5.0))
                                .bg(if selected {
                                    tokens.success
                                } else {
                                    tokens.pill_bg
                                })
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(if selected {
                                    icon(ICON_CHECK, 11.0, gpui::white()).into_any_element()
                                } else {
                                    ui::mono(div())
                                        .text_size(typo.xxs_size())
                                        .text_color(tokens.text_muted)
                                        .child(format!("{}", oidx + 1))
                                        .into_any_element()
                                }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.5))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .text_size(typo.xs_size())
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(tokens.text_strong)
                                                .child(clean_label.to_string()),
                                        )
                                        .when(is_recommended, |el| {
                                            el.child(
                                                div()
                                                    .px(px(5.0))
                                                    .py(px(1.0))
                                                    .rounded(px(4.0))
                                                    .bg(ui::diff_add_bg())
                                                    .text_size(typo.xxs_size())
                                                    .text_color(tokens.success)
                                                    .child(t("agentSession", "questionRecommended")),
                                            )
                                        }),
                                )
                                .when(!opt.description.trim().is_empty(), |el| {
                                    if has_code_preview {
                                        el.child(
                                            ui::mono(div())
                                                .mt(px(2.0))
                                                .p(px(6.0))
                                                .rounded(px(5.0))
                                                .bg(tokens.code_header_bg)
                                                .text_size(typo.xxs_size())
                                                .text_color(tokens.text_muted)
                                                .child(opt.description.trim().to_string()),
                                        )
                                    } else {
                                        el.child(
                                            div()
                                                .text_size(typo.xxs_size())
                                                .text_color(tokens.text_muted)
                                                .child(opt.description.trim().to_string()),
                                        )
                                    }
                                }),
                        )
                })),
        )
        // 自由输入栏「Type your answer…」
        .child(
            div()
                .w_full()
                .rounded(px(7.0))
                .bg(tokens.code_bg)
                .border_1()
                .border_color(if focus_row == q.options.len() {
                    tokens.accent
                } else {
                    tokens.border_soft
                })
                .px(px(6.0))
                .py(px(2.0))
                .child(
                    Input::new(&view.interaction_card.question_input)
                        .appearance(false)
                        .small(),
                ),
        )
        // 底部导航与提交行：Back / Skip→Next / Submit ↵
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .when(step > 0, |el| {
                            el.child(
                                secondary_action_btn(
                                    "q-back-btn",
                                    t("agentSession", "questionBack"),
                                    false,
                                    is_submitting,
                                    tokens,
                                    typo,
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.navigate_question_step(-1, window, cx);
                                })),
                            )
                        }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .when(!is_last, |el| {
                            let label = if is_answered {
                                t("agentSession", "questionNext")
                            } else {
                                t("agentSession", "questionSkip")
                            };
                            el.child(
                                secondary_action_btn(
                                    "q-next-skip-btn",
                                    label,
                                    false,
                                    is_submitting,
                                    tokens,
                                    typo,
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.navigate_question_step(1, window, cx);
                                })),
                            )
                        })
                        .child(
                            primary_action_btn(
                                "q-submit-btn",
                                t("agentSession", "submitAnswers"),
                                is_last,
                                is_submitting || !any_answered,
                                tokens,
                                typo,
                            )
                            .when(!is_submitting && any_answered, |b| {
                                b.on_click(cx.listener(move |this, _, window, cx| {
                                    this.commit_current_question_freeform(window, cx);
                                    this.submit_question_answers_with_ack(&rid_submit, window, cx);
                                }))
                            }),
                        ),
                ),
        )
}

fn primary_action_btn(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    show_enter_hint: bool,
    disabled: bool,
    tokens: ChatTokens,
    typo: ChatTypography,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id.into())
        .px(px(12.0))
        .py(px(5.0))
        .rounded(px(7.0))
        .bg(if disabled {
            tokens.pill_bg
        } else {
            tokens.accent
        })
        .text_size(typo.xs_size())
        .font_weight(FontWeight::MEDIUM)
        .text_color(if disabled {
            tokens.text_subtle
        } else {
            tokens.primary_fg
        })
        .flex()
        .items_center()
        .gap(px(6.0))
        .when(!disabled, |el| el.cursor_pointer().hover(|s| s.opacity(0.92)))
        .child(label.into())
        .when(show_enter_hint && !disabled, |el| {
            el.child(
                ui::mono(div())
                    .text_size(typo.xxs_size())
                    .opacity(0.85)
                    .child("↵"),
            )
        })
}

fn secondary_action_btn(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    focused: bool,
    disabled: bool,
    tokens: ChatTokens,
    typo: ChatTypography,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id.into())
        .px(px(10.0))
        .py(px(5.0))
        .rounded(px(7.0))
        .bg(if focused && !disabled {
            tokens.hover_bg
        } else {
            tokens.pill_bg
        })
        .border_1()
        .border_color(if focused && !disabled {
            tokens.accent
        } else {
            tokens.border_soft
        })
        .text_size(typo.xs_size())
        .text_color(if disabled {
            tokens.text_subtle
        } else {
            tokens.text_body
        })
        .when(!disabled, |el| {
            el.cursor_pointer()
                .hover(move |s| s.bg(tokens.hover_bg).text_color(tokens.text_strong))
        })
        .child(label.into())
}

/// 单选选中后等待 200ms 自动推进的延迟常量供 `mod.rs` 使用。
pub(super) const fn question_auto_advance_delay() -> Duration {
    QUESTION_AUTO_ADVANCE_DELAY
}
