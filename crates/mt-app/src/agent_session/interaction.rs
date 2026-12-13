//! 交互卡（对齐 orca `native-chat/prompts/`）：
//! - 工具审批 = **quiet 卡**（`NativeChatApprovalCard` quiet 档）：ShieldQuestion 14px + 「Allow Bash?」、
//!   正文缩进 20px 弱色、命令 12px 等宽无底框按 3 行截断 + 按钮行尾「Details ⌄」、24px 按钮；
//! - 计划审批 = **完整卡**：16/12px 内边距、`shadow-xs`、计划按 Markdown 渲染（最高 288px 可滚）；
//! - 两种审批卡都带页脚回复行（`NativeChatApprovalReplyFooter`）：贯穿全卡的细线下自增高输入框，
//!   选项**倒序**、默认项在最右带 ↵；打了字只剩实心「Deny and send / Send and keep planning」+「Cancel Esc」；
//!   ✕ 与 Esc 都是取消回合，审批卡**不能折叠**；提交后全部按钮锁定，被点那颗显示旋转 spinner；
//! - 提问卡（`NativeChatQuestionCard`）：`primary/9` 头部色带、图标翻页、选项瓦片（选中内描边 / 键盘焦点外描边）、
//!   仅选中时出现的 preview、单选 200ms 自动跳题且末题自动提交、单一确认按钮 Skip / Skip and submit / Next / Submit ↵、
//!   按驱动决定是否显示手填框 / 遮蔽 / 多行 / 占位；只有提问卡能折叠成 strip；
//! - 时间线记录（`NativeChatApprovalRecord` / `NativeChatResolutionReceipt` / `NativeChatAwaitingInputRow`）
//!   由 timeline.rs 调本文件的 [`render_interaction_record`] / [`render_awaiting_input_row`]。
//!
//! 卡片挂在底部 dock 里**顶替输入框**（有待处理交互时 `render_composer` 只留排队列表），草稿留在输入框实体里；
//! 焦点口径见 [`InteractionCardState::sync_for_pending`]。颜色一律取 [`ChatTokens`]（orca 混比在 theme.rs 推导）。

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, AnyElement, AppContext as _, Context, Entity, FocusHandle,
    Focusable as _, FontWeight, Hsla, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, Subscription, Task, Window,
    div, prelude::FluentBuilder as _, px, relative,
};
use gpui_component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_component::text::{TextView, TextViewStyle};
use mt_app_core::agent_session::{
    AgentDriverKind, ApprovalDecision, ApprovalDetail, ApprovalOption, ApprovalOptionLook,
    ApprovalRecordTone, ApprovalRecordTool, ApprovalTitle, AskAdvance, AskConfirmAction,
    AskConfirmLabel, InteractionRecord, InteractionReply, InteractiveQuestion, PendingInteraction,
    PlanRecordOutcome, QUESTION_AUTO_ADVANCE_MS, QuestionForm, approval_card_title,
    approval_detail_clamps, approval_footer_options, approval_options, approval_options_for,
    approval_quiet_detail, approval_record_detail, approval_record_tool, ask_advance_or_submit,
    ask_confirm_action, ask_confirm_label, ask_unanswered_required, question_option_label,
};
use mt_ui::tooltip::TooltipExt as _;

use crate::i18n::{t, tr};
use crate::notify::ToastKind;
use crate::toast;
use crate::ui;
use mt_ui::wave::WaveExt as _;

use super::icons::{
    ICON_CHECK, ICON_CHEVRON_DOWN, ICON_CHEVRON_LEFT, ICON_CHEVRON_RIGHT, ICON_CHEVRON_UP,
    ICON_CLOSE, ICON_MESSAGE_MORE, ICON_MESSAGE_QUESTION, ICON_PENCIL, ICON_SHIELD_CHECK,
    ICON_SHIELD_MINUS, ICON_SHIELD_QUESTION, ICON_SHIELD_X, ICON_SQUARE_TERMINAL, icon,
};
use super::pulse::{breathe, pulse_curve};
use super::theme::{ChatTokens, ChatTypography};
use super::{AgentSessionView, AgentViewEvent, DockCardPart};

/// 提问卡换题时卡体的淡入时长（orca 换题高度动画 180ms 的近似，见模块注释）。
const QUESTION_STEP_ANIM_MS: u64 = 180;

/// 挂在 `AgentSessionView` 上的交互卡状态机。
pub(super) struct InteractionCardState {
    pub active_request_id: Option<String>,
    /// 提问卡折叠成 strip（审批卡不能折叠）。
    pub collapsed: bool,
    /// 正在提交的按钮标签（锁定全部按钮，被点那颗显示 spinner）。
    pub submitting_choice: Option<String>,
    /// quiet 审批卡的「Details」展开。
    pub details_expanded: bool,
    /// 审批卡键盘焦点所在选项（[`approval_options`] 的逻辑下标，0 = 默认项）。
    pub focused_btn_idx: usize,
    /// 键盘焦点环可见（卡刚获焦 / 键盘导航后；鼠标按下后隐藏）。
    pub focus_visible: bool,
    /// 审批卡页脚回复框（1–6 行自增高）。
    pub reason_input: Entity<TextareaState>,
    pub reason_focused: bool,
    /// 提问卡手填框（单行题 1–6 行、多行题 3–12 行）。
    pub question_input: Entity<TextareaState>,
    /// `is_secret` 题的遮蔽输入框。
    pub question_secret_input: Entity<InputState>,
    /// 页脚回复框 / 手填框的占位字。组件库 Input 每帧把占位色投成全局主题的 `muted_foreground`
    /// （暗色下对比度只有 2.5–2.9），没法按元素改；这几个框的组件占位一律清空，改由
    /// [`placeholder_overlay`] 按 orca `placeholder:text-muted-foreground`（`tokens.text_muted`）画。
    pub reason_placeholder: SharedString,
    pub question_placeholder: SharedString,
    pub field_focused: bool,
    pub question_step: usize,
    /// 提问卡键盘焦点行（选项下标；`None` = 卡本身）。
    pub question_focus_row: Option<usize>,
    pub question_form: QuestionForm,
    /// 换题代号（驱动卡体淡入动画重新播放）。
    pub step_generation: usize,
    /// 新卡顶替正在编辑的主输入框草稿时为 `true`，防止抢焦点/劫持打字。
    pub yielded_to_draft: bool,
    pub card_focus: FocusHandle,
    pub auto_advance_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl InteractionCardState {
    pub fn new(window: &mut Window, cx: &mut Context<AgentSessionView>) -> Self {
        // 占位字不交给组件画（见 `reason_placeholder` 字段注释）
        let reason_input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 6));
        let question_input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 6));
        let question_secret_input = cx.new(|cx| InputState::new(window, cx).masked(true));
        let subscriptions = vec![
            cx.subscribe_in(
                &reason_input,
                window,
                |this, _, event: &InputEvent, _window, cx| match event {
                    InputEvent::Change => cx.notify(),
                    InputEvent::Focus => {
                        this.interaction_card.reason_focused = true;
                        this.interaction_card.yielded_to_draft = false;
                        cx.emit(AgentViewEvent::Focused);
                        cx.notify();
                    }
                    InputEvent::Blur => {
                        this.interaction_card.reason_focused = false;
                        cx.notify();
                    }
                    _ => {}
                },
            ),
            cx.subscribe_in(
                &question_input,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    this.on_question_field_event(event, false, window, cx);
                },
            ),
            cx.subscribe_in(
                &question_secret_input,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    this.on_question_field_event(event, true, window, cx);
                },
            ),
        ];
        Self {
            active_request_id: None,
            collapsed: false,
            submitting_choice: None,
            details_expanded: false,
            focused_btn_idx: 0,
            focus_visible: false,
            reason_input,
            reason_focused: false,
            question_input,
            question_secret_input,
            reason_placeholder: tr!("agentSession", "approvalReasonPlaceholder", agent = "AI")
                .into(),
            question_placeholder: t("agentSession", "promptAnswerPlaceholder").into(),
            field_focused: false,
            question_step: 0,
            question_focus_row: None,
            question_form: QuestionForm::default(),
            step_generation: 0,
            yielded_to_draft: false,
            card_focus: cx.focus_handle(),
            auto_advance_task: None,
            _subscriptions: subscriptions,
        }
    }

    /// 当首条待处理交互发生切换时重置卡片瞬态，并按 orca `use-native-chat-prompt-card-focus` 决定焦点
    /// （卡片顶替了输入框，见 `composer::render_composer` 的 `input_visible`）：
    /// - `take_focus`：焦点此刻在本面板里（或无人持有）、且不在查找条 / 排队编辑里 → 卡片接焦点；
    /// - `mid_draft`：被顶替的输入框正获焦且草稿非空 → 焦点只落在卡片容器，不落到默认项 / 手填框、
    ///   不亮焦点环（`yielded_to_draft`，Enter / Space 不会误批准，第一次 Tab 才落到默认项），
    ///   草稿留在输入框实体里不丢，卡片离开后由视图把焦点交还输入框。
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
            // 同一请求驱动补发了题目：补齐表单，不丢已答内容
            if let Some(PendingInteraction::UserQuestion { questions, .. }) = first {
                self.question_form.ensure_len(questions.len());
            }
            return;
        }
        self.active_request_id = next_id;
        self.collapsed = false;
        self.submitting_choice = None;
        self.details_expanded = false;
        self.focused_btn_idx = 0;
        self.question_step = 0;
        self.question_focus_row = None;
        self.step_generation = 0;
        self.auto_advance_task = None;
        self.yielded_to_draft = mid_draft;
        self.question_form = match first {
            Some(PendingInteraction::UserQuestion { questions, .. }) => {
                QuestionForm::new(questions.len())
            }
            _ => QuestionForm::default(),
        };

        let plan = matches!(first, Some(PendingInteraction::PlanApproval { .. }));
        let agent = driver.label();
        self.reason_placeholder = if plan {
            tr!(
                "agentSession",
                "promptDeclinePlanPlaceholder",
                agent = agent
            )
        } else {
            tr!("agentSession", "approvalReasonPlaceholder", agent = agent)
        }
        .into();
        self.reason_input.update(cx, |inp, cx| {
            inp.set_value(String::new(), window, cx);
        });
        let first_question = match first {
            Some(PendingInteraction::UserQuestion { questions, .. }) => questions.first(),
            _ => None,
        };
        self.configure_question_field(first_question, "", window, cx);

        // 焦点在面板里就交给新交互卡（orca `takesFocus`）：审批卡落在默认项（焦点环可见），
        // 没有选项的提问直接聚焦手填框；顶替了写到一半的草稿时只聚焦卡片容器
        self.focus_visible = false;
        if first.is_some() && take_focus {
            match first_question {
                Some(q)
                    if !self.yielded_to_draft && q.options.is_empty() && q.shows_answer_field() =>
                {
                    self.focus_question_field(q.is_secret, window, cx);
                }
                _ => {
                    self.card_focus.focus(window, cx);
                    self.focus_visible = !self.yielded_to_draft
                        && !matches!(first, Some(PendingInteraction::UserQuestion { .. }));
                }
            }
        }
    }

    /// 按当前题配置手填框：占位（驱动给的或缺省「Type your answer」）、单 / 多行高度与内容。
    fn configure_question_field(
        &mut self,
        question: Option<&InteractiveQuestion>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<AgentSessionView>,
    ) {
        self.question_placeholder = question
            .and_then(|q| q.placeholder.clone())
            .filter(|p| !p.trim().is_empty())
            .map(SharedString::from)
            .unwrap_or_else(|| t("agentSession", "promptAnswerPlaceholder").into());
        let multiline = question.is_some_and(|q| q.multiline);
        let (min_rows, max_rows) = if multiline { (3, 12) } else { (1, 6) };
        let value = text.to_string();
        self.question_input.update(cx, |inp, cx| {
            inp.set_auto_grow(min_rows, max_rows, cx);
            inp.set_value(value.clone(), window, cx);
        });
        self.question_secret_input.update(cx, |inp, cx| {
            inp.set_value(value, window, cx);
        });
    }

    /// 焦点是否在卡片里（卡片容器 / 页脚回复框 / 手填框 / 遮蔽框）：卡片离开时据此把焦点交还输入框。
    pub fn has_focus(&self, window: &Window, cx: &gpui::App) -> bool {
        self.card_focus.is_focused(window)
            || self
                .reason_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self
                .question_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self
                .question_secret_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
    }

    fn focus_question_field(
        &mut self,
        secret: bool,
        window: &mut Window,
        cx: &mut Context<AgentSessionView>,
    ) {
        if secret {
            self.question_secret_input
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
        } else {
            self.question_input
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
        }
    }
}

/// 审批卡根节点的 key context。组件库 `Root` 把 Tab / Shift+Tab 绑成焦点遍历，且 gpui 先派发
/// 动作绑定、后跑 key 监听：不压掉的话第一次 Tab 直接把焦点挪进理由框（12-10 B3 E2E），
/// 卡片自己的「Tab 在选项间移动 / 让位后第一次 Tab 落默认项」（orca `NativeChatApprovalCard`
/// 的 onKeyDown）永远收不到。`hotkeys::internal_bindings` 在这个 context（及卡内 Input）上
/// 绑 `NoAction`，按键退回 `handle_approval_key`。
pub const APPROVAL_CARD_CONTEXT: &str = "AgentApprovalCard";

/// 提问卡**单行题**手填框外层的 key context（多行题不挂）。手填框是多行 Textarea，组件库 Input 的
/// enter 会先插换行、`handle_question_key` 收不到；`hotkeys::internal_bindings` 在 `这个 > Input`
/// 上把 enter / shift-enter 绑成 `NoAction`，按键退回卡片：单行题 Enter（含 Shift+Enter）就是确认
/// （orca `NativeChatQuestionAnswerField` 单行档的 onKeyDown）。
pub const QUESTION_LINE_CONTEXT: &str = "AgentQuestionLine";

/// 交互卡用到的审批选项列表（按驱动与卡种）。
fn options_for(pending: &PendingInteraction, driver: AgentDriverKind) -> Vec<ApprovalOption> {
    match pending {
        PendingInteraction::ToolApproval {
            available_decisions,
            ..
        } => approval_options_for(driver, available_decisions),
        PendingInteraction::PlanApproval { .. } => approval_options(driver, true),
        PendingInteraction::UserQuestion { .. } => Vec::new(),
    }
}

/// 选项按钮的提交标签（锁定期间据此在被点的按钮上转 spinner）。
fn option_tag(option: ApprovalOption) -> String {
    match option {
        ApprovalOption::Allow => "allow".into(),
        ApprovalOption::AllowForSession => "allow_session".into(),
        ApprovalOption::Deny => "deny".into(),
        ApprovalOption::Stop => "stop".into(),
        ApprovalOption::ApprovePlan => "approve_plan".into(),
        ApprovalOption::KeepPlanning => "keep_plan".into(),
    }
}

impl AgentSessionView {
    /// 当前挂着的第一条交互与驱动。
    fn first_pending(&self, cx: &gpui::App) -> Option<(PendingInteraction, AgentDriverKind)> {
        let st = self.snapshot(cx)?;
        let driver = st.driver;
        st.pending_interactions
            .into_iter()
            .next()
            .map(|p| (p, driver))
    }

    fn current_questions(&self, cx: &gpui::App) -> Option<(String, Vec<InteractiveQuestion>)> {
        match self.first_pending(cx)?.0 {
            PendingInteraction::UserQuestion {
                request_id,
                questions,
                ..
            } => Some((request_id, questions)),
            _ => None,
        }
    }

    /// 带回执的交互卡提交：提交中锁定全部按钮防重复点击；失败时理由回到还开着的卡上，
    /// 卡已关则追加进主输入框草稿（orca `useNativeChatApprovalDeclineWords.onSend`）。
    pub(super) fn submit_interaction_reply(
        &mut self,
        tag: &str,
        reply: InteractionReply,
        fallback_reason_draft: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.interaction_card.submitting_choice.is_some() {
            return;
        }
        self.interaction_card.submitting_choice = Some(tag.to_string());
        self.interaction_card.auto_advance_task = None;
        let rid = match &reply {
            InteractionReply::QuestionAnswers { request_id, .. }
            | InteractionReply::Approval { request_id, .. } => request_id.clone(),
        };
        let is_question = matches!(reply, InteractionReply::QuestionAnswers { .. });
        let mgr = self.store.read(cx).agent_manager();
        let ack_rx = mgr.reply_interaction_with_ack(&self.id, reply);
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let outcome = ack_rx
                .await
                .unwrap_or_else(|_| Err("interaction reply channel closed".into()));
            let _ = this.update_in(cx, |this, window, cx| {
                this.interaction_card.submitting_choice = None;
                match outcome {
                    Ok(()) => {
                        if is_question {
                            this.question_drafts.remove(&rid);
                        }
                        this.interaction_card.reason_input.update(cx, |inp, cx| {
                            inp.set_value(String::new(), window, cx);
                        });
                        this.refresh_rows_now(cx);
                    }
                    Err(err) => {
                        if let Some(reason) = fallback_reason_draft
                            && !reason.trim().is_empty()
                        {
                            let card_open = this.interaction_card.active_request_id.as_deref()
                                == Some(rid.as_str());
                            if card_open {
                                this.interaction_card.reason_input.update(cx, |inp, cx| {
                                    inp.set_value(reason, window, cx);
                                });
                            } else {
                                let cur_draft = this.composer_input.read(cx).value().to_string();
                                let merged = if cur_draft.trim().is_empty() {
                                    reason
                                } else {
                                    format!("{cur_draft}\n{reason}")
                                };
                                this.composer_input.update(cx, |inp, cx| {
                                    inp.set_value(merged, window, cx);
                                });
                                this.focus_composer(window, cx);
                            }
                        }
                        if let Some(st) = this.snapshot(cx) {
                            toast::push_message(ToastKind::Error, st.project_id, st.title, err, cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// ✕ / Esc / Codex「Stop」：取消当前回合（审批卡与提问卡同一动作）。
    pub(super) fn cancel_pending_interaction(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((first, _)) = self.first_pending(cx) else {
            return;
        };
        self.submit_interaction_reply(
            "cancel",
            InteractionReply::Approval {
                request_id: first.request_id().to_string(),
                decision: ApprovalDecision::CancelTurn,
            },
            None,
            window,
            cx,
        );
    }

    /// 页脚回复框里的话随拒绝项一起发出（「Deny and send」/「Send and keep planning」）。
    pub(super) fn send_decline_words(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let reason = self
            .interaction_card
            .reason_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if reason.is_empty() {
            return;
        }
        let Some((first, _)) = self.first_pending(cx) else {
            return;
        };
        let tag = if matches!(first, PendingInteraction::PlanApproval { .. }) {
            option_tag(ApprovalOption::KeepPlanning)
        } else {
            option_tag(ApprovalOption::Deny)
        };
        self.submit_interaction_reply(
            &tag,
            InteractionReply::Approval {
                request_id: first.request_id().to_string(),
                decision: ApprovalDecision::Deny {
                    reason: Some(reason.clone()),
                },
            },
            Some(reason),
            window,
            cx,
        );
    }

    /// 点 / 按下审批卡上的一个选项。
    pub(super) fn choose_approval_option(
        &mut self,
        option: ApprovalOption,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((first, _)) = self.first_pending(cx) else {
            return;
        };
        let typed = !self
            .interaction_card
            .reason_input
            .read(cx)
            .value()
            .trim()
            .is_empty();
        if option.takes_words() && typed {
            self.send_decline_words(window, cx);
            return;
        }
        let decision = match option {
            ApprovalOption::Allow | ApprovalOption::ApprovePlan => ApprovalDecision::AllowOnce,
            ApprovalOption::AllowForSession => ApprovalDecision::AllowForSession,
            ApprovalOption::Deny | ApprovalOption::KeepPlanning => {
                ApprovalDecision::Deny { reason: None }
            }
            ApprovalOption::Stop => ApprovalDecision::CancelTurn,
        };
        self.submit_interaction_reply(
            &option_tag(option),
            InteractionReply::Approval {
                request_id: first.request_id().to_string(),
                decision,
            },
            None,
            window,
            cx,
        );
    }

    /// 把作答表单镜像进 `question_drafts`（旧字段，保留给外部读取）。
    fn mirror_question_drafts(&mut self, rid: &str, questions: &[InteractiveQuestion]) {
        let answers = self.interaction_card.question_form.answers(questions);
        self.question_drafts.insert(rid.to_string(), answers);
    }

    /// 手填框事件：改字同步进表单（非空即成为选中答案）；单行题把换行换成空格。
    fn on_question_field_event(
        &mut self,
        event: &InputEvent,
        secret: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Focus => {
                self.interaction_card.field_focused = true;
                self.interaction_card.yielded_to_draft = false;
                self.interaction_card.question_focus_row = None;
                cx.emit(AgentViewEvent::Focused);
                cx.notify();
            }
            InputEvent::Blur => {
                self.interaction_card.field_focused = false;
                cx.notify();
            }
            InputEvent::Change => {
                let Some((rid, questions)) = self.current_questions(cx) else {
                    return;
                };
                let step = self
                    .interaction_card
                    .question_step
                    .min(questions.len().saturating_sub(1));
                let Some(q) = questions.get(step) else {
                    return;
                };
                if q.is_secret != secret {
                    return;
                }
                let raw = if secret {
                    self.interaction_card
                        .question_secret_input
                        .read(cx)
                        .value()
                        .to_string()
                } else {
                    self.interaction_card
                        .question_input
                        .read(cx)
                        .value()
                        .to_string()
                };
                let mut text = raw.clone();
                if !q.multiline && text.contains(['\n', '\r', '\u{2028}', '\u{2029}']) {
                    text = text.replace(['\n', '\r', '\u{2028}', '\u{2029}'], " ");
                }
                let form = &mut self.interaction_card.question_form;
                form.ensure_len(questions.len());
                if form.typed[step] == text && text == raw {
                    return;
                }
                self.interaction_card.auto_advance_task = None;
                self.interaction_card
                    .question_form
                    .set_typed(step, text.clone(), q.multi_select);
                if text != raw {
                    self.interaction_card.question_input.update(cx, |inp, cx| {
                        inp.set_value(text, window, cx);
                    });
                }
                self.mirror_question_drafts(&rid, &questions);
                cx.notify();
            }
            _ => {}
        }
    }

    /// 点进手填框：已有文字时把它重新选为答案（orca `onPointerChoose`）。
    fn choose_typed_answer(&mut self, cx: &mut Context<Self>) {
        let Some((rid, questions)) = self.current_questions(cx) else {
            return;
        };
        let step = self.interaction_card.question_step;
        let Some(q) = questions.get(step) else {
            return;
        };
        self.interaction_card.auto_advance_task = None;
        self.interaction_card
            .question_form
            .choose_typed(step, q.multi_select);
        self.mirror_question_drafts(&rid, &questions);
        cx.notify();
    }

    /// 选中一个选项（鼠标 / 数字键 / 行上回车）：单选且无预览时 200ms 后自动跳题，末题自动提交。
    pub(super) fn pick_question_option(
        &mut self,
        option: usize,
        via: PickVia,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.interaction_card.submitting_choice.is_some() {
            return;
        }
        let Some((rid, questions)) = self.current_questions(cx) else {
            return;
        };
        let step = self
            .interaction_card
            .question_step
            .min(questions.len().saturating_sub(1));
        let Some(q) = questions.get(step).cloned() else {
            return;
        };
        if option >= q.options.len() {
            return;
        }
        let shows_previews = q.shows_previews();
        if shows_previews && via == PickVia::Digit {
            self.interaction_card.question_focus_row = Some(option);
            self.interaction_card.focus_visible = true;
        }
        self.interaction_card
            .question_form
            .ensure_len(questions.len());
        let chosen = self.interaction_card.question_form.picked[step].contains(&option);
        // 行上回车：已选中的单选行（或带预览的行）= 按页脚确认
        if chosen && (shows_previews || (via == PickVia::Enter && !q.multi_select)) {
            if via == PickVia::Enter {
                self.confirm_question(true, window, cx);
            }
            cx.notify();
            return;
        }
        let newly = self
            .interaction_card
            .question_form
            .pick(step, option, q.multi_select, false);
        self.mirror_question_drafts(&rid, &questions);
        self.interaction_card.auto_advance_task = None;
        if newly && !q.multi_select && !shows_previews {
            let target_rid = rid.clone();
            self.interaction_card.auto_advance_task =
                Some(cx.spawn_in(window, async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(QUESTION_AUTO_ADVANCE_MS))
                        .await;
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.interaction_card.auto_advance_task = None;
                        if this.interaction_card.question_step == step
                            && this.interaction_card.active_request_id.as_deref()
                                == Some(target_rid.as_str())
                        {
                            this.advance_or_submit_question(window, cx);
                        }
                    });
                }));
        }
        cx.notify();
    }

    /// 换到第 `step` 题（保留每题已答内容，手填框回填该题文字）。
    pub(super) fn set_question_step(
        &mut self,
        step: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.interaction_card.auto_advance_task = None;
        let Some((_, questions)) = self.current_questions(cx) else {
            return;
        };
        if questions.is_empty() {
            return;
        }
        let next = step.min(questions.len() - 1);
        let changed = next != self.interaction_card.question_step;
        self.interaction_card.question_step = next;
        self.interaction_card.question_focus_row = None;
        if changed {
            self.interaction_card.step_generation += 1;
        }
        let q = &questions[next];
        let text = self
            .interaction_card
            .question_form
            .typed
            .get(next)
            .cloned()
            .unwrap_or_default();
        self.interaction_card
            .configure_question_field(Some(q), &text, window, cx);
        if !self.interaction_card.yielded_to_draft {
            if q.options.is_empty() && q.shows_answer_field() {
                self.interaction_card
                    .focus_question_field(q.is_secret, window, cx);
            } else {
                self.interaction_card.card_focus.focus(window, cx);
            }
        }
        cx.notify();
    }

    /// 非末题跳下一题；末题提交（还有必答题没答就跳过去）。
    fn advance_or_submit_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, questions)) = self.current_questions(cx) else {
            return;
        };
        let step = self.interaction_card.question_step;
        match ask_advance_or_submit(&questions, &self.interaction_card.question_form, step) {
            AskAdvance::GoTo(i) => self.set_question_step(i, window, cx),
            AskAdvance::Submit => self.submit_question_answers(window, cx),
        }
    }

    /// 页脚确认按钮 / 卡上回车（orca `confirm`）。
    pub(super) fn confirm_question(
        &mut self,
        from_keyboard: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.interaction_card.auto_advance_task = None;
        if self.interaction_card.submitting_choice.is_some() {
            return;
        }
        let Some((_, questions)) = self.current_questions(cx) else {
            return;
        };
        let total = questions.len().max(1);
        let step = self.interaction_card.question_step.min(total - 1);
        let form = &self.interaction_card.question_form;
        let waits = questions.get(step).is_some_and(|q| q.required) && !form.answered_at(step);
        match ask_confirm_action(step + 1 >= total, form.any_answered(), from_keyboard, waits) {
            AskConfirmAction::Proceed => self.advance_or_submit_question(window, cx),
            AskConfirmAction::Cancel => self.cancel_pending_interaction(window, cx),
            AskConfirmAction::Stay => {}
        }
    }

    pub(super) fn submit_question_answers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((rid, questions)) = self.current_questions(cx) else {
            return;
        };
        let answers = self.interaction_card.question_form.answers(&questions);
        if answers.is_empty() {
            return;
        }
        self.question_drafts.insert(rid.clone(), answers.clone());
        self.submit_interaction_reply(
            "submit_answers",
            InteractionReply::QuestionAnswers {
                request_id: rid,
                answers,
            },
            None,
            window,
            cx,
        );
    }

    /// 提问卡折叠成 strip（提交中不折叠）；strip 接过焦点，Enter / Space 展开。
    fn collapse_question_card(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.interaction_card.submitting_choice.is_some() {
            return;
        }
        self.interaction_card.auto_advance_task = None;
        self.interaction_card.collapsed = true;
        self.interaction_card.card_focus.focus(window, cx);
        cx.notify();
    }

    fn expand_question_card(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.interaction_card.collapsed = false;
        self.interaction_card.yielded_to_draft = false;
        self.interaction_card.card_focus.focus(window, cx);
        cx.notify();
    }

    /// 提问卡当前题显示手填框时返回 `Some(is_secret)`（折叠成 strip 时先展开）。
    fn question_answer_field(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<bool> {
        let (_, questions) = self.current_questions(cx)?;
        let step = self
            .interaction_card
            .question_step
            .min(questions.len().saturating_sub(1));
        let q = questions.get(step)?;
        if !q.shows_answer_field() {
            return None;
        }
        if self.interaction_card.collapsed {
            self.expand_question_card(window, cx);
        }
        Some(q.is_secret)
    }

    /// 卡片顶替了输入框时的「主输入」（面板里按 `/`、Ctrl+V 等转入输入框的去处）：提问卡当前题有手填框
    /// 就落在手填框（遮蔽题落在遮蔽框），其余落在卡片本身（审批卡上再打字由卡转进页脚回复框）。
    pub(super) fn focus_interaction_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.interaction_card.yielded_to_draft = false;
        match self.question_answer_field(window, cx) {
            Some(secret) => self
                .interaction_card
                .focus_question_field(secret, window, cx),
            None => self.interaction_card.card_focus.focus(window, cx),
        }
        cx.notify();
    }

    /// 打字转入卡片（orca `insertTypedText` 落到卡上，替换选区写进去并聚焦）：提问卡写进当前题的手填框
    /// （发 `Change`，作答表单随之同步），审批卡写进页脚回复框；当前题没有手填框（只有选项）就只把焦点
    /// 交给卡片，文字丢弃 —— 选项靠数字键选。
    pub(super) fn type_into_interaction_card(
        &mut self,
        text: &str,
        is_question: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.interaction_card.yielded_to_draft = false;
        let field = if is_question {
            self.question_answer_field(window, cx)
        } else {
            None
        };
        if !is_question {
            self.interaction_card.reason_input.update(cx, |inp, cx| {
                inp.replace(text.to_string(), window, cx);
                inp.focus_handle(cx).focus(window, cx);
            });
        } else if field == Some(true) {
            self.interaction_card
                .question_secret_input
                .update(cx, |inp, cx| {
                    inp.replace(text.to_string(), window, cx);
                    inp.focus_handle(cx).focus(window, cx);
                });
        } else if field == Some(false) {
            self.interaction_card.question_input.update(cx, |inp, cx| {
                inp.replace(text.to_string(), window, cx);
                inp.focus_handle(cx).focus(window, cx);
            });
        } else {
            self.interaction_card.card_focus.focus(window, cx);
        }
        cx.notify();
    }

    /// 交互卡键盘（orca `use-native-chat-prompt-card-focus` / `use-native-chat-question-keys`）：
    /// - 一律忽略按键自动重复（`event.is_held`）；
    /// - 审批卡：Tab / Shift+Tab 在选项间移动（默认项起步），Enter / Space 执行，Esc 取消回合，
    ///   直接打字进入页脚回复框；回复框里 Enter 发送、Shift+Enter 换行、Esc 先清空再取消；
    /// - 提问卡：数字键 1–9 选项，↑↓ 在选项与手填框间循环，←→ 换题，Enter 确认已答的题，Esc 折叠成 strip。
    pub(super) fn handle_interaction_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.is_held {
            return;
        }
        let Some((first, driver)) = self.first_pending(cx) else {
            return;
        };
        match first {
            PendingInteraction::UserQuestion { questions, .. } => {
                self.handle_question_key(event, &questions, window, cx)
            }
            other => self.handle_approval_key(event, &other, driver, window, cx),
        }
    }

    fn handle_approval_key(
        &mut self,
        event: &KeyDownEvent,
        pending: &PendingInteraction,
        driver: AgentDriverKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &event.keystroke;
        let key = ks.key.as_str();
        let plain = !ks.modifiers.control && !ks.modifiers.alt && !ks.modifiers.platform;
        let submitting = self.interaction_card.submitting_choice.is_some();
        let reason_text = self
            .interaction_card
            .reason_input
            .read(cx)
            .value()
            .to_string();
        let typed = !reason_text.trim().is_empty();
        let reason_focused = self
            .interaction_card
            .reason_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        if reason_focused {
            match key {
                "enter" if plain && !ks.modifiers.shift => {
                    cx.stop_propagation();
                    if !submitting && typed {
                        self.send_decline_words(window, cx);
                    }
                }
                "escape" => {
                    cx.stop_propagation();
                    if !reason_text.is_empty() {
                        self.interaction_card.reason_input.update(cx, |inp, cx| {
                            inp.set_value(String::new(), window, cx);
                        });
                        cx.notify();
                    } else if !submitting {
                        self.cancel_pending_interaction(window, cx);
                    }
                }
                // orca 页脚里理由框排在选项前：Tab 落到最左的选项、Shift+Tab 落到默认项（最右），
                // 焦点交还卡片、亮焦点环
                "tab" => {
                    cx.stop_propagation();
                    let options = options_for(pending, driver);
                    let visual = approval_footer_options(&options, typed);
                    let target = if ks.modifiers.shift {
                        visual.last()
                    } else {
                        visual.first()
                    };
                    if let Some(idx) =
                        target.and_then(|(opt, _)| options.iter().position(|o| o == opt))
                    {
                        self.interaction_card.focused_btn_idx = idx;
                    }
                    self.interaction_card.yielded_to_draft = false;
                    self.interaction_card.focus_visible = true;
                    self.interaction_card.card_focus.focus(window, cx);
                    cx.notify();
                }
                _ => {}
            }
            return;
        }
        if self.interaction_card.yielded_to_draft {
            // 顶替了写到一半的草稿（orca mid-draft）：卡片拿着焦点但 Enter / Space 不按到按钮；
            // 第一次 Tab 落到默认项并亮焦点环，其它键（Esc / 打字）照常进卡片并解除让位
            match key {
                "enter" | "space" => return,
                "tab" => {
                    cx.stop_propagation();
                    self.interaction_card.yielded_to_draft = false;
                    self.interaction_card.focused_btn_idx = 0;
                    self.interaction_card.focus_visible = true;
                    cx.notify();
                    return;
                }
                _ => self.interaction_card.yielded_to_draft = false,
            }
        }
        let options = options_for(pending, driver);
        let visual = approval_footer_options(&options, typed);
        match key {
            "tab" => {
                cx.stop_propagation();
                if visual.is_empty() {
                    return;
                }
                let focused = options.get(self.interaction_card.focused_btn_idx).copied();
                let pos = visual.iter().position(|(o, _)| Some(*o) == focused);
                let len = visual.len();
                let next = match pos {
                    None => len - 1,
                    Some(p) if ks.modifiers.shift => (p + len - 1) % len,
                    Some(p) => (p + 1) % len,
                };
                let target = visual[next].0;
                if let Some(idx) = options.iter().position(|o| *o == target) {
                    self.interaction_card.focused_btn_idx = idx;
                }
                self.interaction_card.focus_visible = true;
                cx.notify();
            }
            "enter" | "space" if plain && !ks.modifiers.shift => {
                cx.stop_propagation();
                if submitting {
                    return;
                }
                let focused = options
                    .get(self.interaction_card.focused_btn_idx)
                    .copied()
                    .unwrap_or(ApprovalOption::Allow);
                // 打了字时页脚只剩拒绝项：回车就是发送
                let option = if typed {
                    options
                        .iter()
                        .copied()
                        .find(|o| o.takes_words())
                        .unwrap_or(focused)
                } else {
                    focused
                };
                self.choose_approval_option(option, window, cx);
            }
            "escape" => {
                cx.stop_propagation();
                if !submitting {
                    self.cancel_pending_interaction(window, cx);
                }
            }
            _ => {
                if submitting {
                    return;
                }
                // 焦点在卡上直接敲可打印字符 → 聚焦页脚回复框并写入该字符
                if let Some(ch) = super::printable_typing_char(ks) {
                    self.interaction_card.reason_input.update(cx, |inp, cx| {
                        let cur = inp.value().to_string();
                        inp.set_value(format!("{cur}{ch}"), window, cx);
                        inp.focus_handle(cx).focus(window, cx);
                    });
                    cx.stop_propagation();
                    cx.notify();
                }
            }
        }
    }

    fn handle_question_key(
        &mut self,
        event: &KeyDownEvent,
        questions: &[InteractiveQuestion],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &event.keystroke;
        let key = ks.key.as_str();
        let plain = !ks.modifiers.control && !ks.modifiers.alt && !ks.modifiers.platform;
        let total = questions.len().max(1);
        let step = self.interaction_card.question_step.min(total - 1);
        let Some(q) = questions.get(step) else {
            return;
        };
        if self.interaction_card.collapsed {
            if matches!(key, "enter" | "space") && plain {
                cx.stop_propagation();
                self.expand_question_card(window, cx);
            }
            return;
        }
        let input_focused = self
            .interaction_card
            .question_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let secret_focused = self
            .interaction_card
            .question_secret_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        if input_focused || secret_focused {
            let (cursor, len) = if secret_focused {
                let inp = self.interaction_card.question_secret_input.read(cx);
                (inp.cursor(), inp.value().len())
            } else {
                let inp = self.interaction_card.question_input.read(cx);
                (inp.cursor(), inp.value().len())
            };
            match key {
                "enter" if plain && !q.multiline => {
                    // 单行题：Enter / Shift+Enter 都是确认、不换行（orca 单行手填框 `e.key === 'Enter'`）
                    cx.stop_propagation();
                    self.confirm_question(true, window, cx);
                }
                // 文字框里的 Esc 是编辑，不折叠卡片（orca `foldNativeChatQuestionOnEscape`）
                "escape" => cx.stop_propagation(),
                "up" if plain && cursor == 0 && !q.options.is_empty() => {
                    cx.stop_propagation();
                    self.interaction_card.question_focus_row = Some(q.options.len() - 1);
                    self.interaction_card.focus_visible = true;
                    self.interaction_card.card_focus.focus(window, cx);
                    cx.notify();
                }
                "down" if plain && cursor >= len && !q.options.is_empty() => {
                    cx.stop_propagation();
                    self.interaction_card.question_focus_row = Some(0);
                    self.interaction_card.focus_visible = true;
                    self.interaction_card.card_focus.focus(window, cx);
                    cx.notify();
                }
                _ => {}
            }
            return;
        }
        if !plain {
            return;
        }
        if self.interaction_card.yielded_to_draft {
            // 顶替了写到一半的草稿（orca mid-draft）：Enter / Space 不确认，其它键照常进卡片并解除让位
            if matches!(key, "enter" | "space") {
                return;
            }
            self.interaction_card.yielded_to_draft = false;
        }
        let field_shown = q.shows_answer_field();
        match key {
            "left" => {
                cx.stop_propagation();
                if step > 0 {
                    self.set_question_step(step - 1, window, cx);
                }
            }
            "right" => {
                cx.stop_propagation();
                if step + 1 < total {
                    self.set_question_step(step + 1, window, cx);
                }
            }
            "up" | "down" => {
                cx.stop_propagation();
                let rows = q.options.len();
                let stops = rows + usize::from(field_shown);
                if stops == 0 {
                    return;
                }
                let up = key == "up";
                let current = self.interaction_card.question_focus_row;
                let next = match current {
                    None if up => stops - 1,
                    None => 0,
                    Some(c) if up => (c + stops - 1) % stops,
                    Some(c) => (c + 1) % stops,
                };
                if next >= rows {
                    self.interaction_card.question_focus_row = None;
                    self.interaction_card
                        .focus_question_field(q.is_secret, window, cx);
                } else {
                    self.interaction_card.question_focus_row = Some(next);
                    self.interaction_card.focus_visible = true;
                }
                cx.notify();
            }
            "enter" if !ks.modifiers.shift => {
                cx.stop_propagation();
                match self.interaction_card.question_focus_row {
                    Some(row) if row < q.options.len() => {
                        self.pick_question_option(row, PickVia::Enter, window, cx);
                    }
                    _ => {
                        if self.interaction_card.question_form.answered_at(step) {
                            self.confirm_question(true, window, cx);
                        }
                    }
                }
            }
            "space" => {
                if let Some(row) = self.interaction_card.question_focus_row
                    && row < q.options.len()
                {
                    cx.stop_propagation();
                    self.pick_question_option(row, PickVia::Pointer, window, cx);
                }
            }
            "escape" => {
                cx.stop_propagation();
                self.collapse_question_card(window, cx);
            }
            digit if !ks.modifiers.shift => {
                if let Ok(d) = digit.parse::<usize>()
                    && (1..=9).contains(&d)
                    && d <= q.options.len()
                {
                    cx.stop_propagation();
                    self.pick_question_option(d - 1, PickVia::Digit, window, cx);
                }
            }
            _ => {}
        }
    }
}

/// 选项是怎么被选中的（orca `pickOption` 的 `via`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PickVia {
    Pointer,
    Digit,
    Enter,
}

// ───────────────────────────── 渲染：待处理卡 ─────────────────────────────

/// 渲染第一条待用户处理的交互卡（审批卡两档、提问卡、提问卡折叠 strip），挂在 dock 里顶替输入框。
/// `scroll_body`：dock 分级收缩到「交互卡内滚」档（orca `data-dock-fit~=card`）时卡片可压矮：标题行与
/// 页脚钉住，只有正文收缩并在卡内滚动，正文至少留两行（orca `data-native-chat-dock-floor-lines=2`；
/// 再放不下就交给下一档）。dock 整体滚动的终档由调用方传 `false`（orca `dock-scrolls > * { shrink-0 }`）。
/// 折叠 strip 本身就矮，不参与。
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
    let _ = drafts;
    let first = pending.first()?;
    let driver = view
        .snapshot(cx)
        .map(|st| st.driver)
        .unwrap_or(AgentDriverKind::ClaudeStream);
    let card_state = &view.interaction_card;

    let apply_max_w = move |d: gpui::Div| -> gpui::Div {
        if let Some(w) = typo.max_width_px {
            d.max_w(px(w))
        } else {
            d
        }
    };
    let card_focus = card_state.card_focus.clone();
    // 竖排一路 `min_h(0)` + 可收缩传到卡片：卡片内部再把标题行与页脚钉住、只让正文收缩内滚
    // （orca `approvalCardFrameClasses` 的 `min-h-0 shrink overflow-hidden` / `h-full max-h-full`）
    let frame = |bottom: f32, scrolls: bool, child: AnyElement| -> AnyElement {
        div()
            .when(!scrolls, |el| el.flex_none())
            .when(scrolls, |el| el.flex_shrink(1.0).min_h(px(0.0)))
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .px(px(24.0))
            .pt(px(8.0))
            .pb(px(bottom))
            .child(
                apply_max_w(div().w_full())
                    .flex()
                    .flex_col()
                    .when(scrolls, |el| el.flex_shrink(1.0).min_h(px(0.0)))
                    .child(child),
            )
            .into_any_element()
    };

    // 只有提问卡能折叠：strip = 问题文本 + 展开按钮（orca `NativeChatPromptStrip`）
    if card_state.collapsed
        && let PendingInteraction::UserQuestion { questions, .. } = first
    {
        let title = questions
            .first()
            .map(|q| q.question.clone())
            .unwrap_or_default();
        let strip = div()
            .id("interaction-collapsed-strip")
            .track_focus(&card_focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.handle_interaction_key_down(event, window, cx);
            }))
            .w_full()
            .flex()
            .items_center()
            .gap(px(8.0))
            .rounded(px(tokens.card_radius))
            .border_1()
            .border_color(tokens.composer_border)
            .bg(tokens.card_bg)
            .when(tokens.shadow_strength > 0.05, |el| el.shadow_xs())
            .py(px(4.0))
            .pr(px(6.0))
            .pl(px(14.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(typo.ui_px))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(tokens.text_strong)
                    .child(title),
            )
            .child(
                icon_button("interaction-strip-expand", ICON_CHEVRON_UP, false, tokens)
                    .tip(t("agentSession", "promptExpand"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.expand_question_card(window, cx);
                    })),
            )
            .into_any_element();
        return Some(frame(16.0, false, strip));
    }

    let text_style = super::timeline::session_markdown_style(tokens, typo, true, cx);
    let card = match first {
        PendingInteraction::UserQuestion {
            request_id,
            questions,
            ..
        } => render_question_card(
            view,
            request_id,
            questions,
            scroll_body,
            tokens,
            typo,
            &text_style,
            cx,
        ),
        other => render_approval_card(
            view,
            other,
            driver,
            scroll_body,
            tokens,
            typo,
            &text_style,
            cx,
        ),
    };
    let is_question = matches!(first, PendingInteraction::UserQuestion { .. });
    let root = div()
        .id("agent-interaction-card-root")
        // 审批卡的 Tab 要归卡片自己（在选项间移动），见 `hotkeys` 里对它的 `NoAction`
        .when(!is_question, |el| el.key_context(APPROVAL_CARD_CONTEXT))
        .track_focus(&card_focus)
        .w_full()
        .flex()
        .flex_col()
        .when(scroll_body, |el| el.flex_shrink(1.0).min_h(px(0.0)))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _window, cx| {
                this.interaction_card.yielded_to_draft = false;
                this.interaction_card.focus_visible = false;
                cx.notify();
            }),
        )
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
            this.handle_interaction_key_down(event, window, cx);
        }))
        .child(card)
        .into_any_element();
    Some(frame(
        if is_question { 16.0 } else { 8.0 },
        scroll_body,
        root,
    ))
}

/// 24px 图标按钮（✕ / 折叠 / 翻页）。
fn icon_button(
    id: impl Into<gpui::ElementId>,
    shapes: &'static [mt_ui::icons::Shape],
    disabled: bool,
    tokens: ChatTokens,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex_none()
        .size(px(24.0))
        .rounded(px(6.0))
        .flex()
        .items_center()
        .justify_center()
        .text_color(tokens.text_muted)
        .when(disabled, |el| el.opacity(0.5))
        .when(!disabled, |el| {
            el.cursor_pointer()
                .hover(move |s| s.bg(tokens.chip_bg).text_color(tokens.text_body))
                .wave_rounded(px(6.0))
        })
        .child(icon(
            shapes,
            14.0,
            if disabled {
                tokens.text_subtle
            } else {
                tokens.text_muted
            },
        ))
}

/// 审批选项按钮外观（orca `NativeChatApprovalOption`）。
#[allow(clippy::too_many_arguments)]
fn option_button(
    id: impl Into<gpui::ElementId>,
    label: SharedString,
    look: ApprovalOptionLook,
    quiet: bool,
    focused: bool,
    disabled: bool,
    sending: bool,
    enter_hint: bool,
    tokens: ChatTokens,
    typo: ChatTypography,
) -> gpui::Stateful<gpui::Div> {
    let (bg, fg, hover_bg, hover_fg, border) = if look.primary {
        (
            tokens.accent,
            tokens.primary_fg,
            tokens.primary_hover,
            tokens.primary_fg,
            gpui::transparent_black(),
        )
    } else if look.ghost {
        (
            gpui::transparent_black(),
            tokens.text_muted,
            tokens.hover_bg,
            tokens.text_strong,
            gpui::transparent_black(),
        )
    } else if quiet {
        (
            tokens.chip_bg,
            tokens.text_body,
            tokens.quiet_hover_bg,
            tokens.text_body,
            gpui::transparent_black(),
        )
    } else {
        (
            tokens.canvas_bg,
            tokens.text_strong,
            tokens.hover_bg,
            tokens.text_strong,
            tokens.border_card,
        )
    };
    // 键盘焦点环（orca `focus-visible:ring-2 ring-ring`）：按钮外圈 2px 的 ring 色（fg 44%）。默认项
    // 「允许」本身是实心 primary 底，环若跟它同色（旧写法 `tokens.accent`）就看不见；画在按钮外面、
    // 用负外边距抵掉，布局与没获焦时一样
    let inner = div()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_color(fg)
        .when(quiet, |el| {
            el.h(px(24.0))
                .px(px(10.0))
                .text_size(px(typo.xs_px))
                .font_weight(FontWeight::MEDIUM)
        })
        .when(!quiet, |el| {
            el.px(px(16.0))
                .py(px(6.0))
                .text_size(px(typo.ui_px))
                .font_weight(FontWeight::SEMIBOLD)
        })
        .when(disabled, |el| el.opacity(0.5))
        .when(!disabled, |el| {
            el.relative()
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
                .child(mt_ui::wave::wave_layer("__mt_wave__", px(6.0), None))
        })
        .when(sending, |el| el.child(ui::spinner(px(14.0), fg)))
        .child(label)
        .when(enter_hint, |el| {
            el.child(
                div()
                    .text_size(px((typo.xxs_px - 1.0).max(9.0)))
                    .font_weight(FontWeight::MEDIUM)
                    .opacity(0.7)
                    .child("↵"),
            )
        });
    div()
        .id(id)
        .flex_none()
        .m(px(-2.0))
        .rounded(px(8.0))
        .border_2()
        .border_color(if focused {
            tokens.ring
        } else {
            gpui::transparent_black()
        })
        .child(inner)
}

fn approval_option_label(option: ApprovalOption) -> SharedString {
    match option {
        ApprovalOption::Allow => t("agentSession", "promptAllow").into(),
        ApprovalOption::AllowForSession => t("agentSession", "promptAllowForSession").into(),
        ApprovalOption::Deny => t("agentSession", "deny").into(),
        ApprovalOption::Stop => t("agentSession", "promptStop").into(),
        ApprovalOption::ApprovePlan => t("agentSession", "approvePlan").into(),
        ApprovalOption::KeepPlanning => t("agentSession", "keepPlanning").into(),
    }
}

fn approval_title_text(title: &ApprovalTitle) -> String {
    match title {
        ApprovalTitle::AllowTool(tool) => {
            tr!("agentSession", "promptAllowTool", tool = tool.as_str()).to_string()
        }
        ApprovalTitle::ReviewPlan => t("agentSession", "promptReviewPlan").to_string(),
        ApprovalTitle::RunCommand => t("agentSession", "promptRunCommand").to_string(),
        ApprovalTitle::ApplyFileChanges => t("agentSession", "promptApplyFileChanges").to_string(),
        ApprovalTitle::ApproveAction => t("agentSession", "promptApproveAction").to_string(),
        ApprovalTitle::Custom(text) => text.clone(),
    }
}

/// 一行「<b>Label:</b> 正文」。
fn labelled_line(label: SharedString, body: AnyElement, label_color: Hsla) -> gpui::Div {
    div()
        .w_full()
        .flex()
        .flex_wrap()
        .items_baseline()
        .gap(px(4.0))
        .child(
            div()
                .flex_none()
                .font_weight(FontWeight::MEDIUM)
                .text_color(label_color)
                .child(format!("{label}:")),
        )
        .child(div().flex_1().min_w_0().child(body))
}

/// 审批卡（工具审批 quiet 档 / 计划审批完整档）。
#[allow(clippy::too_many_arguments)]
/// 输入框占位字叠层：叠在 `appearance(false)`、Medium 尺寸的组件库输入框上，位置照组件自己
/// 画占位的地方（多行：编辑区内边距上 8 / 左 10；单行：左 10、竖直居中），字号 `text_sm`、
/// 行高 1.25rem 同组件。颜色按 orca `placeholder:text-muted-foreground`。不挂任何监听、不注册
/// 命中区，点击与光标照常落到下面的输入框。
fn placeholder_overlay(text: SharedString, multiline: bool, color: Hsla) -> gpui::Div {
    div()
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .when(multiline, |el| el.pt(px(8.0)))
        .when(!multiline, |el| el.bottom_0().flex().items_center())
        .px(px(10.0))
        .text_sm()
        .line_height(gpui::rems(1.25))
        .text_color(color)
        .child(div().w_full().truncate().child(text))
}

/// 交互卡正文在 dock 收缩时至少留几行的高（orca `data-native-chat-dock-floor-lines`）：按卡片
/// 正文字号的 1.6 倍行高估，正文本来就更短时只留它自己的行数，免得压出空白。
fn card_body_floor_px(typo: ChatTypography, lines: usize) -> f32 {
    (typo.ui_px * 1.6 * lines.clamp(1, 2) as f32).ceil()
}

#[allow(clippy::too_many_arguments)]
fn render_approval_card(
    view: &AgentSessionView,
    pending: &PendingInteraction,
    driver: AgentDriverKind,
    scrolls: bool,
    tokens: ChatTokens,
    typo: ChatTypography,
    text_style: &TextViewStyle,
    cx: &mut Context<AgentSessionView>,
) -> AnyElement {
    let state = &view.interaction_card;
    let plan = matches!(pending, PendingInteraction::PlanApproval { .. });
    let quiet = !plan;
    let is_submitting = state.submitting_choice.is_some();
    let submitting_tag = state.submitting_choice.clone();
    let reason_text = state.reason_input.read(cx).value().to_string();
    let typed = !reason_text.trim().is_empty();
    let options = options_for(pending, driver);
    let focused_option = options.get(state.focused_btn_idx).copied();
    let show_ring = state.focus_visible && !state.yielded_to_draft && !state.reason_focused;

    let (tool_name, request_title, detail, decision_reason, blocked_path) = match pending {
        PendingInteraction::ToolApproval {
            tool_name,
            title,
            detail,
            decision_reason,
            blocked_path,
            ..
        } => (
            tool_name.as_str(),
            title.as_str(),
            Some(detail),
            decision_reason.clone().or_else(|| match detail {
                ApprovalDetail::Command { reason, .. }
                | ApprovalDetail::FileChange { reason, .. } => reason.clone(),
                ApprovalDetail::Generic { .. } => None,
            }),
            blocked_path.clone(),
        ),
        _ => ("", "", None, None, None),
    };
    let title = approval_title_text(&approval_card_title(
        driver,
        tool_name,
        request_title,
        detail.unwrap_or(&ApprovalDetail::Generic {
            description: String::new(),
            input_json: String::new(),
        }),
        plan,
    ));

    // ── 头部：盾牌 + 标题（最多 2 行）+ ✕ 取消回合
    let header = div()
        .w_full()
        .flex()
        .items_start()
        .gap(px(if quiet { 6.0 } else { 8.0 }))
        .when(quiet, |el| el.min_h(px(24.0)))
        .child(
            div()
                .flex_none()
                .mt(px(if quiet { 5.0 } else { 2.0 }))
                .child(icon(
                    ICON_SHIELD_QUESTION,
                    if quiet { 14.0 } else { 16.0 },
                    tokens.text_muted,
                )),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .line_clamp(2)
                .text_size(px(typo.ui_px))
                .when(quiet, |el| {
                    el.font_weight(FontWeight::MEDIUM)
                        .line_height(relative(1.625))
                        .text_color(tokens.text_body)
                })
                .when(!quiet, |el| {
                    el.font_weight(FontWeight::SEMIBOLD)
                        .text_color(tokens.text_strong)
                })
                .child(title),
        )
        .child(
            icon_button("approval-cancel-x-btn", ICON_CLOSE, is_submitting, tokens)
                .tip(t("agentSession", "promptCancel"))
                .when(!is_submitting, |el| {
                    el.on_click(cx.listener(|this, _, window, cx| {
                        this.cancel_pending_interaction(window, cx);
                    }))
                }),
        );

    // ── 正文：说明 / Reason / Needs access to / 命令（quiet）或计划 Markdown（完整卡）
    let label_color = if quiet {
        tokens.text_body
    } else {
        tokens.text_strong
    };
    let quiet_detail = detail.map(approval_quiet_detail).unwrap_or_default();
    let detail_text = quiet_detail.text.clone();
    let clamps = detail_text.as_deref().is_some_and(approval_detail_clamps);
    let details_open = state.details_expanded;
    let mut content = div()
        .w_full()
        .flex()
        .flex_col()
        .text_size(px(typo.ui_px))
        .when(quiet, |el| {
            el.gap(px(6.0)).pl(px(20.0)).text_color(tokens.text_subtle)
        })
        .when(!quiet, |el| el.gap(px(8.0)).text_color(tokens.text_muted));
    let mut has_content = false;
    // 正文估计有几行：只用来定 dock 收缩时的保底高（最多两行）
    let mut content_lines = 0usize;
    if let Some(desc) = quiet_detail.description.clone() {
        has_content = true;
        content_lines += desc.lines().count().max(1);
        content = content.child(div().w_full().whitespace_normal().child(desc));
    }
    if let Some(reason) = decision_reason.clone() {
        has_content = true;
        content_lines += 1;
        content = content.child(labelled_line(
            t("agentSession", "approvalReason").into(),
            div().child(reason).into_any_element(),
            label_color,
        ));
    }
    if let Some(path) = blocked_path.clone() {
        has_content = true;
        content_lines += 1;
        content = content.child(labelled_line(
            t("agentSession", "approvalNeedsAccess").into(),
            ui::mono(div()).child(path).into_any_element(),
            label_color,
        ));
    }
    if let PendingInteraction::PlanApproval {
        request_id,
        plan_markdown,
        ..
    } = pending
        && !plan_markdown.trim().is_empty()
    {
        has_content = true;
        content_lines += 2;
        // 最高 288px 的滚动交给外层正文区（整块正文一起滚，不再套一层滚动）
        content = content.child(
            div().w_full().text_color(tokens.text_body).child(
                TextView::markdown(
                    SharedString::from(format!("approval-plan-{request_id}")),
                    SharedString::from(plan_markdown.clone()),
                )
                .style(text_style.clone())
                .selectable(true),
            ),
        );
    } else if let Some(text) = detail_text.clone() {
        has_content = true;
        content_lines += text.lines().count().max(1);
        content = content.child(
            ui::mono(div())
                .id("approval-detail-text")
                .w_full()
                .text_size(typo.code_size())
                .line_height(relative(1.45))
                .text_color(tokens.code_fg)
                .whitespace_normal()
                .when(!details_open, |el| el.line_clamp(3))
                .child(text),
        );
    }

    // ── Details 切换（quiet 卡正文被截时）
    let pad_x = if quiet { 10.0 } else { 16.0 };
    let gap = if quiet { 6.0 } else { 8.0 };
    let details_toggle = (quiet && clamps).then(|| {
        div()
            .flex_none()
            .w_full()
            .flex()
            .mt(px(gap))
            .pl(px(pad_x + 20.0))
            .pr(px(pad_x))
            .child(
                div()
                    .id("approval-details-toggle")
                    .h(px(24.0))
                    .px(px(6.0))
                    .rounded(px(6.0))
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .text_size(px(typo.xs_px))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(tokens.text_subtle)
                    .cursor_pointer()
                    .hover(move |s| s.bg(tokens.chip_bg).text_color(tokens.text_body))
                    .wave_rounded(px(6.0))
                    .child(t("agentSession", "promptDetails"))
                    .child(icon(
                        if details_open {
                            ICON_CHEVRON_UP
                        } else {
                            ICON_CHEVRON_DOWN
                        },
                        14.0,
                        tokens.text_subtle,
                    ))
                    .on_click(cx.listener(|this, _, _window, cx| {
                        this.interaction_card.details_expanded =
                            !this.interaction_card.details_expanded;
                        cx.notify();
                    })),
            )
    });

    // ── 页脚：细线下的回复框 + 倒序选项（默认项最右）
    let footer_options = approval_footer_options(&options, typed);
    let mut buttons = div()
        .ml_auto()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_end()
        .gap(px(if quiet { 6.0 } else { 8.0 }));
    if typed {
        buttons = buttons.child(
            div()
                .id("approval-cancel-words")
                .flex_none()
                .flex()
                .items_center()
                .gap(px(6.0))
                .rounded(px(6.0))
                .text_color(tokens.text_muted)
                .when(quiet, |el| {
                    el.h(px(24.0))
                        .px(px(8.0))
                        .text_size(px(typo.xs_px))
                        .font_weight(FontWeight::MEDIUM)
                })
                .when(!quiet, |el| {
                    el.px(px(12.0))
                        .py(px(6.0))
                        .text_size(px(typo.ui_px))
                        .font_weight(FontWeight::SEMIBOLD)
                })
                .when(is_submitting, |el| el.opacity(0.5))
                .when(!is_submitting, |el| {
                    el.cursor_pointer()
                        .hover(move |s| s.bg(tokens.hover_bg).text_color(tokens.text_strong))
                        .wave_rounded(px(6.0))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.interaction_card.reason_input.update(cx, |inp, cx| {
                                inp.set_value(String::new(), window, cx);
                                inp.focus_handle(cx).focus(window, cx);
                            });
                            cx.notify();
                        }))
                })
                .child(t("agentSession", "promptCancelWords"))
                .child(
                    div()
                        .text_size(px((typo.xxs_px - 1.0).max(9.0)))
                        .font_weight(FontWeight::MEDIUM)
                        .opacity(0.7)
                        .child(t("agentSession", "promptEscKey")),
                ),
        );
    }
    for (option, look) in footer_options {
        let label = if typed && option.takes_words() {
            if plan {
                t("agentSession", "sendAndKeepPlanning").into()
            } else {
                t("agentSession", "denyAndSend").into()
            }
        } else {
            approval_option_label(option)
        };
        let tag = option_tag(option);
        let sending = is_submitting && submitting_tag.as_deref() == Some(tag.as_str());
        let focused = show_ring && !typed && focused_option == Some(option);
        buttons = buttons.child(
            option_button(
                SharedString::from(format!("approval-opt-{tag}")),
                label,
                look,
                quiet,
                focused,
                is_submitting,
                sending,
                look.primary,
                tokens,
                typo,
            )
            .when(!is_submitting, |el| {
                el.on_click(cx.listener(move |this, _, window, cx| {
                    this.choose_approval_option(option, window, cx);
                }))
            }),
        );
    }
    let footer = div()
        .debug_selector(|| "agent-card-footer".into())
        .flex_none()
        .w_full()
        .child(view.dock_card_probe(DockCardPart::Pinned))
        .flex()
        .flex_wrap()
        .items_end()
        .gap_x(px(8.0))
        .gap_y(px(4.0))
        .border_t_1()
        .border_color(if state.reason_focused {
            tokens.accent
        } else {
            tokens.border_card
        })
        .when(quiet, |el| {
            el.mt(px(2.0)).py(px(6.0)).pr(px(8.0)).pl(px(30.0))
        })
        .when(!quiet, |el| el.mt(px(4.0)).px(px(16.0)).py(px(8.0)))
        .child(
            div()
                .flex_1()
                .min_w(px(192.0))
                .py(px(if quiet { 2.0 } else { 6.0 }))
                .text_size(px(typo.ui_px))
                .text_color(tokens.text_strong)
                .child(
                    div()
                        .relative()
                        .w_full()
                        .child(Textarea::new(&state.reason_input).appearance(false))
                        .when(reason_text.is_empty(), |el| {
                            el.child(placeholder_overlay(
                                state.reason_placeholder.clone(),
                                true,
                                tokens.text_muted,
                            ))
                        }),
                ),
        )
        .child(buttons);

    // 标题行与页脚钉住，只有正文区收缩、内滚（orca 正文 `max-h-72 min-h-0 shrink overflow-auto`，
    // dock 收缩时至少留两行）
    let header = div()
        .debug_selector(|| "agent-card-header".into())
        .flex_none()
        .w_full()
        .px(px(pad_x))
        .pt(px(if quiet { 6.0 } else { 12.0 }))
        .child(view.dock_card_probe(DockCardPart::Pinned))
        .child(header);
    // 正文自己滚到边界再交给 dock（dock 整体滚动的终档里，滚轮停在正文上也能把页脚滚出来）
    let content = has_content.then(|| {
        super::chained_scroll::chained_scroll(
            "approval-content-chain",
            div()
                .id("approval-content")
                .debug_selector(|| "agent-card-body".into())
                .w_full()
                .mt(px(gap))
                .px(px(pad_x))
                .max_h(px(288.0))
                .overflow_y_scroll()
                .when(scrolls, |el| {
                    el.flex_shrink(1.0)
                        .min_h(px(card_body_floor_px(typo, content_lines)))
                })
                .when(!scrolls, |el| el.flex_none())
                .child(content),
        )
    });

    div()
        .debug_selector(|| "agent-card-frame".into())
        .w_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .when(scrolls, |el| el.flex_shrink(1.0).min_h(px(0.0)))
        .rounded(px(tokens.card_radius))
        .border_1()
        .border_color(tokens.border_card)
        .bg(tokens.card_bg)
        .when(!quiet && tokens.shadow_strength > 0.05, |el| el.shadow_xs())
        .child(view.dock_card_probe(DockCardPart::Clip))
        .child(header)
        .children(content)
        .children(details_toggle)
        .child(div().flex_none().h(px(gap)))
        .child(footer)
        .into_any_element()
}

/// 问题文本里有 Markdown 记号时走 Markdown 渲染（orca `NativeChatQuestionText`），否则按纯文本折行，
/// 保住「sm medium」的字重。
fn question_text_element(
    id: String,
    text: &str,
    tokens: ChatTokens,
    typo: ChatTypography,
    text_style: &TextViewStyle,
) -> AnyElement {
    let markdownish = text.contains(['`', '*', '_', '[', '#', '\n', '|', '>']);
    if markdownish {
        div()
            .w_full()
            .text_color(tokens.text_strong)
            .child(
                TextView::markdown(SharedString::from(id), SharedString::from(text.to_string()))
                    .style(text_style.clone())
                    .selectable(true),
            )
            .into_any_element()
    } else {
        div()
            .w_full()
            .whitespace_normal()
            .text_size(px(typo.ui_px))
            .font_weight(FontWeight::MEDIUM)
            .text_color(tokens.text_strong)
            .child(text.to_string())
            .into_any_element()
    }
}

/// 提问卡（orca `NativeChatQuestionCard`）。
#[allow(clippy::too_many_arguments)]
fn render_question_card(
    view: &AgentSessionView,
    request_id: &str,
    questions: &[InteractiveQuestion],
    scrolls: bool,
    tokens: ChatTokens,
    typo: ChatTypography,
    text_style: &TextViewStyle,
    cx: &mut Context<AgentSessionView>,
) -> AnyElement {
    let state = &view.interaction_card;
    let total = questions.len().max(1);
    let step = state.question_step.min(total - 1);
    let Some(q) = questions.get(step) else {
        return div().into_any_element();
    };
    let form = &state.question_form;
    let is_submitting = state.submitting_choice.is_some();
    let is_last = step + 1 >= total;
    let current_answered = form.answered_at(step);
    let any_answered = form.any_answered();
    let waits_for_answer = q.required && !current_answered;
    let unanswered_required = ask_unanswered_required(questions, |i| form.answered_at(i));
    let confirm_label = ask_confirm_label(
        current_answered || waits_for_answer,
        is_last,
        any_answered,
        unanswered_required.is_some_and(|i| i != step),
    );
    let confirm_blocked = ask_confirm_action(is_last, any_answered, false, waits_for_answer)
        == AskConfirmAction::Stay;
    let skip_and_submit = confirm_label == AskConfirmLabel::Submit
        && !current_answered
        && total > 1
        && !waits_for_answer;
    let confirm_answered = confirm_label != AskConfirmLabel::Skip && !skip_and_submit;
    let enter_hint = current_answered && !is_submitting && !q.multi_select && !q.multiline;
    let show_ring = state.focus_visible && !state.yielded_to_draft;

    // ── 头部色带（dock 收缩时钉住，只有选项 / 手填区内滚）
    let header = div()
        .debug_selector(|| "agent-card-header".into())
        .flex_none()
        .w_full()
        .child(view.dock_card_probe(DockCardPart::Pinned))
        .flex()
        .flex_wrap()
        .items_start()
        .gap(px(6.0))
        .min_h(px(36.0))
        .bg(tokens.question_band)
        .py(px(8.0))
        .pr(px(6.0))
        .pl(px(14.0))
        .text_size(px(typo.xs_px))
        .child(div().flex_none().mt(px(3.0)).child(icon(
            ICON_MESSAGE_QUESTION,
            14.0,
            tokens.accent,
        )))
        // 钉住的标题行不能被超长问题撑满：dock 收缩时问题文字最多四行、在自己的框里滚
        // （orca `.native-chat-question-card-question` 的 `overflow-y-auto`）
        .child(
            div()
                .id("question-text-box")
                .flex_1()
                .min_w(px(160.0))
                .when(scrolls, |el| {
                    el.max_h(px((typo.ui_px * 1.6 * 4.0).ceil()))
                        .overflow_y_scroll()
                })
                .child(question_text_element(
                    format!("question-text-{request_id}-{step}"),
                    &q.question,
                    tokens,
                    typo,
                    text_style,
                )),
        )
        .child(
            div()
                .ml_auto()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(4.0))
                .when(total > 1 && current_answered, |el| {
                    el.child(icon(ICON_CHECK, 12.0, tokens.success))
                })
                .when(total > 1, |el| {
                    el.child(
                        div()
                            .flex_none()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(tokens.text_muted)
                            .child(tr!(
                                "agentSession",
                                "promptStepOf",
                                index = step + 1,
                                total = total
                            )),
                    )
                    .child(
                        icon_button(
                            "question-prev",
                            ICON_CHEVRON_LEFT,
                            is_submitting || step == 0,
                            tokens,
                        )
                        .tip(t("agentSession", "promptPrevQuestion"))
                        .when(!is_submitting && step > 0, |el| {
                            el.on_click(cx.listener(move |this, _, window, cx| {
                                this.set_question_step(step - 1, window, cx);
                            }))
                        }),
                    )
                    .child(
                        icon_button(
                            "question-next",
                            ICON_CHEVRON_RIGHT,
                            is_submitting || is_last,
                            tokens,
                        )
                        .tip(t("agentSession", "promptNextQuestion"))
                        .when(!is_submitting && !is_last, |el| {
                            el.on_click(cx.listener(move |this, _, window, cx| {
                                this.set_question_step(step + 1, window, cx);
                            }))
                        }),
                    )
                })
                .child(
                    icon_button(
                        "question-collapse",
                        ICON_CHEVRON_DOWN,
                        is_submitting,
                        tokens,
                    )
                    .tip(format!(
                        "{}  {}",
                        t("agentSession", "promptCollapse"),
                        t("agentSession", "promptEscKey")
                    ))
                    .when(!is_submitting, |el| {
                        el.on_click(cx.listener(|this, _, window, cx| {
                            this.collapse_question_card(window, cx);
                        }))
                    }),
                )
                .child(
                    icon_button("question-cancel", ICON_CLOSE, false, tokens)
                        .tip(t("agentSession", "promptCancel"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.interaction_card.auto_advance_task = None;
                            this.cancel_pending_interaction(window, cx);
                        })),
                ),
        );

    // ── 选项瓦片
    let picked = form.picked.get(step).cloned().unwrap_or_default();
    let options_el = (!q.options.is_empty()).then(|| {
        let mut col = div().w_full().flex().flex_col().gap(px(6.0));
        for (i, opt) in q.options.iter().enumerate() {
            let selected = picked.contains(&i);
            let focused = show_ring && state.question_focus_row == Some(i);
            let (shown, recommended) = question_option_label(&opt.label);
            let preview = opt.preview.clone().filter(|p| !p.is_empty() && selected);
            col = col.child(
                div()
                    .id(SharedString::from(format!(
                        "question-opt-{request_id}-{step}-{i}"
                    )))
                    .debug_selector(move || format!("question-opt-{i}"))
                    .w_full()
                    .flex()
                    .flex_col()
                    .rounded(px(10.0))
                    .border_2()
                    .border_color(if focused {
                        tokens.accent
                    } else if selected {
                        tokens.option_ring
                    } else {
                        gpui::transparent_black()
                    })
                    .bg(if selected {
                        tokens.accent_subtle
                    } else {
                        tokens.chip_bg
                    })
                    .when(!selected && !is_submitting, |el| {
                        el.hover(move |s| s.bg(tokens.chip_hover_bg))
                    })
                    .when(!is_submitting, |el| {
                        el.cursor_pointer()
                            .wave_rounded(px(6.0))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.interaction_card.question_focus_row = Some(i);
                                this.pick_question_option(i, PickVia::Pointer, window, cx);
                            }))
                    })
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_start()
                            .gap(px(10.0))
                            .px(px(10.0))
                            .py(px(8.0))
                            .child(
                                div()
                                    .flex_none()
                                    .size(px(22.0))
                                    .rounded(px(6.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(typo.xs_px))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .when(selected, |el| {
                                        el.bg(tokens.accent).child(icon(
                                            ICON_CHECK,
                                            14.0,
                                            tokens.primary_fg,
                                        ))
                                    })
                                    .when(!selected, |el| {
                                        el.bg(tokens.composer_bg)
                                            .border_1()
                                            .border_color(tokens.question_option_border)
                                            .text_color(tokens.text_strong)
                                            .child(format!("{}", i + 1))
                                    }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(1.0))
                                    .child(
                                        div()
                                            .w_full()
                                            .flex()
                                            .flex_wrap()
                                            .items_center()
                                            .gap(px(6.0))
                                            .text_size(px(typo.ui_px))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(tokens.text_strong)
                                            .child(
                                                div()
                                                    .debug_selector(move || {
                                                        format!("question-opt-label-{i}")
                                                    })
                                                    .min_w_0()
                                                    .max_w_full()
                                                    .whitespace_normal()
                                                    .child(shown.to_string()),
                                            )
                                            .when(recommended, |el| {
                                                el.child(
                                                    div()
                                                        .debug_selector(move || {
                                                            format!("question-opt-rec-{i}")
                                                        })
                                                        .flex_none()
                                                        .rounded_full()
                                                        .px(px(6.0))
                                                        .bg(tokens.success_soft_bg)
                                                        .text_color(tokens.success)
                                                        .text_size(px(typo.xxs_px))
                                                        .line_height(px(16.0))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .child(t(
                                                            "agentSession",
                                                            "questionRecommended",
                                                        )),
                                                )
                                            }),
                                    )
                                    .when(!opt.description.trim().is_empty(), |el| {
                                        el.child(
                                            div()
                                                .w_full()
                                                .whitespace_normal()
                                                .text_size(px(typo.ui_px * 13.0 / 14.0))
                                                .line_height(relative(1.375))
                                                .text_color(tokens.text_muted)
                                                .child(opt.description.clone()),
                                        )
                                    }),
                            ),
                    )
                    .when_some(preview, |el, preview| {
                        el.child(
                            ui::mono(div())
                                .id(SharedString::from(format!(
                                    "question-preview-{request_id}-{step}-{i}"
                                )))
                                .mt(px(-6.0))
                                .mr(px(10.0))
                                .mb(px(8.0))
                                .ml(px(42.0))
                                .max_h(px(224.0))
                                .overflow_scroll()
                                .rounded(px(6.0))
                                .bg(tokens.code_bg)
                                .px(px(10.0))
                                .py(px(8.0))
                                .text_size(typo.code_size())
                                .line_height(relative(1.375))
                                .text_color(tokens.text_body)
                                .whitespace_nowrap()
                                .child(preview),
                        )
                    }),
            );
        }
        div()
            .w_full()
            .px(px(14.0))
            .pt(px(10.0))
            .pb(px(4.0))
            .child(col)
    });

    // ── 手填框（驱动允许 / 无选项时）
    let typed_chosen = form.typed_answer_chosen(step);
    let field_el = q.shows_answer_field().then(|| {
        let (input, field_empty): (AnyElement, bool) = if q.is_secret {
            (
                Input::new(&state.question_secret_input)
                    .appearance(false)
                    .into_any_element(),
                state.question_secret_input.read(cx).value().is_empty(),
            )
        } else {
            (
                Textarea::new(&state.question_input)
                    .appearance(false)
                    .into_any_element(),
                state.question_input.read(cx).value().is_empty(),
            )
        };
        let input = div()
            .relative()
            .w_full()
            .child(input)
            .when(field_empty, |el| {
                el.child(placeholder_overlay(
                    state.question_placeholder.clone(),
                    !q.is_secret,
                    tokens.text_muted,
                ))
            });
        div()
            .id("question-answer-field")
            .when(!q.multiline, |el| el.key_context(QUESTION_LINE_CONTEXT))
            .mx(px(14.0))
            .mt(px(8.0))
            .flex()
            .when(q.multiline, |el| el.items_start())
            .when(!q.multiline, |el| el.items_center())
            .gap(px(10.0))
            .rounded(px(10.0))
            .border_2()
            .border_color(if state.field_focused {
                tokens.option_ring
            } else {
                gpui::transparent_black()
            })
            .bg(tokens.chip_bg)
            .px(px(10.0))
            .py(px(6.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _window, cx| {
                    this.choose_typed_answer(cx);
                }),
            )
            .child(
                div()
                    .flex_none()
                    .size(px(22.0))
                    .rounded(px(6.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(typed_chosen, |el| {
                        el.bg(tokens.accent)
                            .child(icon(ICON_CHECK, 14.0, tokens.primary_fg))
                    })
                    .when(!typed_chosen, |el| {
                        el.child(icon(ICON_PENCIL, 14.0, tokens.text_muted))
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(typo.ui_px))
                    .text_color(if typed_chosen || form.typed_text(step).is_empty() {
                        tokens.text_strong
                    } else {
                        tokens.text_muted
                    })
                    .child(input),
            )
    });

    // ── 页脚：Back（非首题）+ 单一确认按钮
    let confirm_text: SharedString = if is_submitting {
        t("agentSession", "promptQuestionSending").into()
    } else if skip_and_submit {
        t("agentSession", "promptQuestionSkipAndSubmit").into()
    } else {
        match confirm_label {
            AskConfirmLabel::Submit => t("agentSession", "promptQuestionSubmit").into(),
            AskConfirmLabel::Next => t("agentSession", "promptQuestionNext").into(),
            AskConfirmLabel::Skip => t("agentSession", "promptQuestionSkip").into(),
        }
    };
    let confirm_disabled = is_submitting || confirm_blocked;
    let text_13 = px(typo.ui_px * 13.0 / 14.0);
    let footer = div()
        .debug_selector(|| "agent-card-footer".into())
        .flex_none()
        .w_full()
        .child(view.dock_card_probe(DockCardPart::Pinned))
        .flex()
        .items_center()
        .gap(px(8.0))
        .px(px(14.0))
        .pt(px(12.0))
        .pb(px(14.0))
        .when(step > 0, |el| {
            el.child(
                div()
                    .id("question-back")
                    .flex_none()
                    .h(px(32.0))
                    .px(px(12.0))
                    .rounded(px(8.0))
                    .flex()
                    .items_center()
                    .text_size(text_13)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(tokens.text_muted)
                    .when(is_submitting, |el| el.opacity(0.5))
                    .when(!is_submitting, |el| {
                        el.cursor_pointer()
                            .hover(move |s| s.bg(tokens.chip_bg).text_color(tokens.text_strong))
                            .wave_rounded(px(6.0))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.set_question_step(step - 1, window, cx);
                            }))
                    })
                    .child(t("agentSession", "promptQuestionBack")),
            )
        })
        .child(div().flex_1())
        .child(
            div()
                .id("question-confirm")
                .flex_none()
                .h(px(32.0))
                .min_w(px(92.0))
                .px(px(14.0))
                .rounded(px(8.0))
                .border_1()
                .flex()
                .items_center()
                .justify_center()
                .whitespace_nowrap()
                .text_size(text_13)
                .font_weight(FontWeight::SEMIBOLD)
                .when(confirm_answered, |el| {
                    el.border_color(tokens.accent)
                        .bg(tokens.accent)
                        .text_color(tokens.primary_fg)
                        .when(!confirm_disabled, |el| {
                            el.hover(move |s| s.bg(tokens.primary_hover))
                        })
                })
                .when(!confirm_answered, |el| {
                    el.border_color(tokens.question_option_border)
                        .text_color(tokens.text_strong)
                        .when(!confirm_disabled, |el| {
                            el.hover(move |s| s.bg(tokens.chip_bg))
                        })
                })
                .when(is_submitting, |el| {
                    el.child(div().mr(px(6.0)).child(ui::spinner(
                        px(14.0),
                        if confirm_answered {
                            tokens.primary_fg
                        } else {
                            tokens.text_strong
                        },
                    )))
                })
                .child(confirm_text)
                .when(enter_hint, |el| {
                    el.child(
                        div()
                            .ml(px(6.0))
                            .text_size(px(typo.xxs_px))
                            .font_weight(FontWeight::MEDIUM)
                            .opacity(0.7)
                            .child("↵"),
                    )
                })
                .when(confirm_disabled, |el| el.opacity(0.5))
                .when(!confirm_disabled, |el| {
                    el.cursor_pointer()
                        .wave_tint(px(6.0), tokens.primary_fg)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.confirm_question(false, window, cx);
                        }))
                }),
        );

    // dock 收缩时正文保底：有选项留住第一个选项瓦片（orca `data-native-chat-dock-floor-first-item`），
    // 只有手填框时留两行
    let body_floor = if q.options.is_empty() {
        card_body_floor_px(typo, 2)
    } else {
        (10.0 + 16.0 + (typo.ui_px * 1.6).max(22.0)).ceil()
    };
    // 换题时卡体按 180ms 淡入（orca 换题高度动画的近似，见模块注释）
    let generation = state.step_generation;
    let body = div()
        .id("question-card-body")
        .debug_selector(|| "agent-card-body".into())
        .w_full()
        .flex()
        .flex_col()
        .when(scrolls, |el| {
            el.flex_shrink(1.0)
                .min_h(px(body_floor))
                .overflow_y_scroll()
        })
        .when(!scrolls, |el| el.flex_none())
        .children(options_el)
        .children(field_el)
        .with_animation(
            SharedString::from(format!("question-step-{request_id}-{generation}")),
            Animation::new(Duration::from_millis(QUESTION_STEP_ANIM_MS))
                .with_easing(gpui::ease_out_quint()),
            move |el, delta| {
                if generation == 0 {
                    el
                } else {
                    el.opacity(0.35 + 0.65 * delta)
                }
            },
        );

    div()
        .debug_selector(|| "agent-card-frame".into())
        .w_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .when(scrolls, |el| el.flex_shrink(1.0).min_h(px(0.0)))
        .rounded(px(tokens.bubble_radius))
        .border_1()
        .border_color(tokens.question_card_border)
        .bg(tokens.composer_bg)
        .when(tokens.shadow_strength > 0.05, |el| el.shadow_sm())
        .child(view.dock_card_probe(DockCardPart::Clip))
        .child(header)
        .child(body)
        .child(footer)
        .into_any_element()
}

// ───────────────────────────── 渲染：时间线记录 ─────────────────────────────

fn format_hhmm(ts_ms: Option<i64>) -> Option<String> {
    let ts = ts_ms.filter(|&t| t > 0)?;
    use chrono::TimeZone as _;
    let dt = chrono::Local.timestamp_millis_opt(ts).single()?;
    Some(dt.format("%H:%M").to_string())
}

/// 把 i18n 句式按 `{tool}` 拆成前后两段（工具名以 chip 嵌在中间）。
fn split_tool_sentence(template: &str) -> (String, String) {
    match template.split_once("{tool}") {
        Some((a, b)) => (a.to_string(), b.to_string()),
        None => (format!("{template} "), String::new()),
    }
}

/// 审批记录行 / 计划回执 / 提问回执（SystemNotice 带 record 时 timeline.rs 调用；返回内容列整宽元素，外层 centered 由 timeline 包）。
/// 展开状态 key 一律以 `format!("record:{notice_key}")` 开头，切换用 `view.update(cx, |this, cx| this.toggle_expanded(&key, cx))`。
pub(super) fn render_interaction_record(
    notice_key: &str,
    record: &InteractionRecord,
    expanded: &HashSet<String>,
    tokens: ChatTokens,
    typo: ChatTypography,
    text_style: &TextViewStyle,
    view: Entity<AgentSessionView>,
) -> AnyElement {
    let key = format!("record:{notice_key}");
    let open = expanded.contains(&key);
    match record {
        InteractionRecord::Approval {
            tone,
            tool,
            detail,
            reason,
            said,
            at_ms,
        } => render_approval_record(
            &key,
            open,
            *tone,
            tool,
            detail.as_deref(),
            reason.as_deref(),
            said.as_deref(),
            *at_ms,
            tokens,
            typo,
            view,
        ),
        InteractionRecord::Plan {
            outcome,
            plan,
            said,
            at_ms,
        } => {
            let answer: String = match outcome {
                PlanRecordOutcome::Approved => t("agentSession", "approvePlan").to_string(),
                PlanRecordOutcome::KeepPlanning => t("agentSession", "keepPlanning").to_string(),
                PlanRecordOutcome::Cancelled => String::new(),
            };
            let cancelled = *outcome == PlanRecordOutcome::Cancelled;
            let plan_body = plan.trim();
            // 计划是 Markdown：按 Markdown 渲染（orca 回执是 `line-clamp-3` 的纯文本，会把 `#` / `-`
            // 这些源码原样露出来）。收起时只露三行左右，长计划给「展开 / 收起」
            let long_plan = plan_body.lines().filter(|l| !l.trim().is_empty()).count() > 3
                || plan_body.chars().count() > 240;
            let plan_el = (!plan_body.is_empty()).then(|| {
                let mut style = text_style.clone();
                style.heading_base_font_size = px(typo.xs_px);
                style.paragraph_gap = gpui::rems(0.4);
                let style = style.heading_font_size(
                    |level, base| {
                        if level <= 2 { base * 1.08 } else { base }
                    },
                );
                let toggle_key = key.clone();
                let view = view.clone();
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .w_full()
                            .when(long_plan && !open, |el| {
                                el.max_h(px((typo.xs_px * 1.6 * 3.0).ceil()))
                                    .overflow_hidden()
                            })
                            .child(
                                TextView::markdown(
                                    SharedString::from(format!("{key}-plan")),
                                    SharedString::from(plan_body.to_string()),
                                )
                                .style(style)
                                .selectable(true),
                            ),
                    )
                    .when(long_plan, |el| {
                        el.child(
                            div()
                                .id(SharedString::from(format!("{key}-plan-toggle")))
                                .flex()
                                .items_center()
                                .gap(px(2.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(tokens.text_muted)
                                .px(px(4.0))
                                .rounded(px(4.0))
                                .cursor_pointer()
                                .hover(move |s| s.text_color(tokens.text_body))
                                .wave_rounded(px(4.0))
                                .child(if open {
                                    t("agentSession", "promptRecordShowLess")
                                } else {
                                    t("agentSession", "promptRecordShowMore")
                                })
                                .child(icon(
                                    if open {
                                        ICON_CHEVRON_UP
                                    } else {
                                        ICON_CHEVRON_DOWN
                                    },
                                    12.0,
                                    tokens.text_muted,
                                ))
                                .on_click(move |_, _window, cx| {
                                    view.update(cx, |this, cx| {
                                        this.toggle_expanded(&toggle_key, cx)
                                    });
                                }),
                        )
                    })
            });
            receipt_frame(typo, tokens)
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .child(t("agentSession", "promptReviewPlan")),
                )
                .children(plan_el)
                .when(!answer.is_empty(), |el| {
                    el.child(div().w_full().line_clamp(3).child(answer))
                })
                .when_some(said.clone().filter(|s| !s.trim().is_empty()), |el, said| {
                    el.child(div().w_full().line_clamp(3).whitespace_normal().child(said))
                })
                .child(receipt_footer(cancelled, *at_ms))
                .into_any_element()
        }
        InteractionRecord::Questions {
            answers,
            cancelled,
            at_ms,
        } => {
            let single = answers.len() == 1;
            let subject: Option<String> = if answers.is_empty() {
                None
            } else if single {
                Some(answers[0].question.clone())
            } else {
                Some(tr!("agentSession", "promptQuestionCount", count = answers.len()).to_string())
            };
            let mut frame = receipt_frame(typo, tokens).child(ask_row(
                &key,
                open,
                false,
                subject,
                single.then(|| answers[0].question.clone()),
                None,
                tokens,
                typo,
                text_style,
                view,
            ));
            for answer in answers {
                let text: String = if answer.secret {
                    t("agentSession", "promptReceiptHiddenAnswer").to_string()
                } else if answer.answer.trim().is_empty() {
                    t("agentSession", "promptReceiptEmptyAnswer").to_string()
                } else {
                    answer.answer.clone()
                };
                frame = frame.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .when(!single && !answer.question.trim().is_empty(), |el| {
                            el.child(
                                div()
                                    .w_full()
                                    .whitespace_normal()
                                    .text_color(tokens.text_body)
                                    .child(answer.question.clone()),
                            )
                        })
                        .child(div().w_full().line_clamp(3).whitespace_normal().child(text)),
                );
            }
            frame
                .child(receipt_footer(*cancelled, *at_ms))
                .into_any_element()
        }
    }
}

/// 回执外框：左 1px 边线 + `pl-3 text-xs` 弱色（orca `NativeChatResolutionReceipt`）。
fn receipt_frame(typo: ChatTypography, tokens: ChatTokens) -> gpui::Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .border_l_1()
        .border_color(tokens.quiet_hover_bg)
        .pl(px(12.0))
        .text_size(px(typo.xs_px))
        .text_color(tokens.text_subtle)
}

/// 回执末行「Resolved · Answered on this computer · 12:30」。
fn receipt_footer(cancelled: bool, at_ms: Option<i64>) -> gpui::Div {
    div()
        .w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x(px(8.0))
        .gap_y(px(4.0))
        .child(if cancelled {
            t("agentSession", "promptReceiptCancelled")
        } else {
            t("agentSession", "promptReceiptResolved")
        })
        .child(if cancelled {
            t("agentSession", "promptReceiptCancelledHere")
        } else {
            t("agentSession", "promptReceiptAnsweredHere")
        })
        .children(format_hhmm(at_ms))
}

/// 审批记录行（orca `NativeChatApprovalRecord`）。
#[allow(clippy::too_many_arguments)]
fn render_approval_record(
    key: &str,
    open: bool,
    tone: ApprovalRecordTone,
    tool: &str,
    detail: Option<&str>,
    reason: Option<&str>,
    said: Option<&str>,
    at_ms: Option<i64>,
    tokens: ChatTokens,
    typo: ChatTypography,
    view: Entity<AgentSessionView>,
) -> AnyElement {
    let (shield, template) = match tone {
        ApprovalRecordTone::Allowed => {
            (ICON_SHIELD_CHECK, t("agentSession", "promptRecordAllowed"))
        }
        ApprovalRecordTone::AllowedForSession => (
            ICON_SHIELD_CHECK,
            t("agentSession", "promptRecordAllowedForSession"),
        ),
        ApprovalRecordTone::Denied => (ICON_SHIELD_X, t("agentSession", "promptRecordDenied")),
        ApprovalRecordTone::Cancelled => (
            ICON_SHIELD_MINUS,
            t("agentSession", "promptRecordCancelled"),
        ),
    };
    let (before, after) = split_tool_sentence(template);
    let detail = detail
        .map(approval_record_detail)
        .filter(|d| !d.trim().is_empty());
    let reason = reason.map(str::to_string).filter(|r| !r.trim().is_empty());
    let opens = detail.is_some() || reason.is_some();
    let toggle_key = key.to_string();
    // Codex / agy 的审批只带内部类名（`commandExecution` / `run_command` …）：换成说人话的名字
    let tool_label = match approval_record_tool(tool) {
        ApprovalRecordTool::Named(name) => name,
        ApprovalRecordTool::Command => t("agentSession", "promptRecordToolCommand").to_string(),
        ApprovalRecordTool::FileChanges => {
            t("agentSession", "promptRecordToolFileChanges").to_string()
        }
        ApprovalRecordTool::Action => t("agentSession", "promptRecordToolAction").to_string(),
    };
    let chip = div()
        .flex_none()
        .max_w(px(256.0))
        .flex()
        .items_center()
        .gap(px(4.0))
        .rounded(px(6.0))
        .bg(tokens.chip_bg)
        .px(px(6.0))
        .text_size(px(typo.xs_px))
        .line_height(px(20.0))
        .text_color(tokens.text_body)
        .child(icon(ICON_SQUARE_TERMINAL, 12.0, tokens.text_body))
        .child(div().min_w_0().truncate().child(tool_label));
    let sentence = div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x(px(4.0))
        .when(!before.trim().is_empty(), |el| {
            el.child(before.trim().to_string())
        })
        .child(chip)
        .when(!after.trim().is_empty(), |el| {
            el.child(after.trim().to_string())
        });
    let row = div()
        .w_full()
        .min_h(px(24.0))
        .flex()
        .items_start()
        .gap(px(6.0))
        .text_size(px(typo.ui_px))
        .line_height(relative(1.625))
        .text_color(tokens.text_subtle)
        .child(
            div()
                .flex_none()
                .mt(px(5.0))
                .child(icon(shield, 14.0, tokens.text_subtle)),
        )
        .child(sentence)
        .when(opens, |el| {
            let view = view.clone();
            el.child(
                div()
                    .id(SharedString::from(format!("{key}-toggle")))
                    .flex_none()
                    .mt(px(3.0))
                    .rounded(px(4.0))
                    .cursor_pointer()
                    .wave_rounded(px(4.0))
                    .tip(if open {
                        t("agentSession", "promptRecordShowLess")
                    } else {
                        t("agentSession", "promptRecordShowMore")
                    })
                    .child(icon(
                        if open {
                            ICON_CHEVRON_DOWN
                        } else {
                            ICON_CHEVRON_RIGHT
                        },
                        14.0,
                        tokens.text_subtle,
                    ))
                    .on_click(move |_, _window, cx| {
                        view.update(cx, |this, cx| this.toggle_expanded(&toggle_key, cx));
                    }),
            )
        })
        .children(format_hhmm(at_ms).map(|time| {
            div()
                .flex_none()
                .mt(px(3.0))
                .text_size(px(typo.xs_px))
                .child(time)
        }));
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(row)
        .when_some(
            said.map(str::to_string).filter(|s| !s.trim().is_empty()),
            |el, said| {
                el.child(
                    div()
                        .id(SharedString::from(format!("{key}-said")))
                        .ml(px(20.0))
                        .max_h(px(160.0))
                        .overflow_y_scroll()
                        .border_l_2()
                        .border_color(tokens.quiet_hover_bg)
                        .pl(px(8.0))
                        .text_size(px(typo.ui_px))
                        .text_color(tokens.text_body)
                        .whitespace_normal()
                        .child(said),
                )
            },
        )
        .when(open, |el| {
            el.child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .pl(px(20.0))
                    .text_size(px(typo.xs_px))
                    .text_color(tokens.text_subtle)
                    .when_some(reason, |el, reason| {
                        el.child(labelled_line(
                            t("agentSession", "approvalReason").into(),
                            div().whitespace_normal().child(reason).into_any_element(),
                            tokens.text_subtle,
                        ))
                    })
                    .when_some(detail, |el, detail| {
                        el.child(
                            ui::mono(div())
                                .id(SharedString::from(format!("{key}-detail")))
                                .w_full()
                                .max_h(px(288.0))
                                .overflow_y_scroll()
                                .text_size(typo.code_size())
                                .whitespace_normal()
                                .child(detail),
                        )
                    }),
            )
        })
        .into_any_element()
}

/// 「Awaiting user input: …」/「Asked: …」行（orca `NativeChatAwaitingInputRow`）。
#[allow(clippy::too_many_arguments)]
fn ask_row(
    key: &str,
    open: bool,
    pending: bool,
    subject: Option<String>,
    single_question: Option<String>,
    listed: Option<Vec<String>>,
    tokens: ChatTokens,
    typo: ChatTypography,
    text_style: &TextViewStyle,
    view: Entity<AgentSessionView>,
) -> AnyElement {
    let _ = text_style;
    let label = if !pending {
        t("agentSession", "promptAsked")
    } else if subject.is_none() {
        t("agentSession", "promptAwaitingUnnamed")
    } else {
        t("agentSession", "promptAwaiting")
    };
    let toggles = single_question.is_some() || listed.is_some();
    let hide_subject = toggles && open && single_question.is_some();
    let group = SharedString::from(format!("{key}-group"));
    let label_el = div().flex_none().child(label);
    let label_el: AnyElement = if pending {
        breathe(label_el, Duration::from_millis(2000), pulse_curve).into_any_element()
    } else {
        label_el.into_any_element()
    };
    let toggle_key = key.to_string();
    let header = div()
        .id(SharedString::from(format!("{key}-row")))
        .group(group.clone())
        .w_full()
        .min_h(px(24.0))
        .flex()
        .items_center()
        .gap(px(6.0))
        .py(px(2.0))
        .rounded(px(6.0))
        .text_size(px(typo.ui_px))
        .line_height(relative(1.625))
        .text_color(tokens.text_subtle)
        .child(
            div()
                .flex_none()
                .child(icon(ICON_MESSAGE_MORE, 14.0, tokens.text_subtle)),
        )
        .child(label_el)
        .when_some(subject.filter(|_| !hide_subject), |el, subject| {
            el.child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(tokens.text_body)
                    .child(subject),
            )
        })
        .when(toggles, |el| {
            let view = view.clone();
            el.cursor_pointer()
                .wave_rounded(px(6.0))
                .child(
                    div()
                        .flex_none()
                        .when(!open, |d| {
                            d.invisible().group_hover(group.clone(), |s| s.visible())
                        })
                        .child(icon(
                            if open {
                                ICON_CHEVRON_DOWN
                            } else {
                                ICON_CHEVRON_RIGHT
                            },
                            14.0,
                            tokens.text_subtle,
                        )),
                )
                .on_click(move |_, _window, cx| {
                    view.update(cx, |this, cx| this.toggle_expanded(&toggle_key, cx));
                })
        });
    div()
        .w_full()
        .flex()
        .flex_col()
        .child(header)
        .when(open, |el| {
            el.when_some(single_question, |el, question| {
                el.child(
                    div()
                        .w_full()
                        .pl(px(22.0))
                        .whitespace_normal()
                        .text_size(px(typo.ui_px))
                        .line_height(relative(1.625))
                        .text_color(tokens.text_body)
                        .child(question),
                )
            })
            .when_some(listed, |el, list| {
                el.child(
                    div()
                        .w_full()
                        .pl(px(22.0))
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .text_size(px(typo.ui_px))
                        .line_height(relative(1.625))
                        .text_color(tokens.text_body)
                        .children(list.into_iter().enumerate().map(|(i, q)| {
                            div()
                                .w_full()
                                .flex()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex_none()
                                        .text_color(tokens.text_subtle)
                                        .child(format!("{}.", i + 1)),
                                )
                                .child(div().flex_1().min_w_0().whitespace_normal().child(q))
                        })),
                )
            })
        })
        .into_any_element()
}

/// 「Awaiting user input」时间线行（#13）；展开 key 以 `format!("awaiting:{row_key}")` 开头。
pub(super) fn render_awaiting_input_row(
    row_key: &str,
    questions: &[InteractiveQuestion],
    expanded: &HashSet<String>,
    tokens: ChatTokens,
    typo: ChatTypography,
    text_style: &TextViewStyle,
    view: Entity<AgentSessionView>,
) -> AnyElement {
    let key = format!("awaiting:{row_key}");
    let open = expanded.contains(&key);
    let named: Vec<String> = questions
        .iter()
        .map(|q| q.question.trim().to_string())
        .filter(|q| !q.is_empty())
        .collect();
    let (subject, single, listed) = match named.len() {
        0 => (None, None, None),
        1 => (Some(named[0].clone()), Some(named[0].clone()), None),
        n => (
            Some(tr!("agentSession", "promptQuestionCount", count = n).to_string()),
            None,
            Some(named),
        ),
    };
    ask_row(
        &key, open, true, subject, single, listed, tokens, typo, text_style, view,
    )
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use gpui::{
        AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
        Window, div,
    };
    use mt_app_core::agent_session::{
        AgentDriverKind, ApprovalDetail, ApprovalRecordTone, ChatContentWidth, ComposerSubmission,
        DriverEvent, InteractionRecord, InteractiveQuestion, InteractiveQuestionOption,
        PendingInteraction, PermissionMode, PlanRecordOutcome, QuestionRecordAnswer,
    };
    use mt_service::agent_session::CreateSessionRequest;

    use super::super::AgentSessionView;
    use super::super::theme::{ChatTokens, ChatTypography};
    use super::{render_awaiting_input_row, render_interaction_record};
    use crate::store::AppStore;
    use crate::toast;

    /// 只为把记录行 / 等待输入行真正画一遍（布局 + 绘制阶段的 id / hover / 动画都会跑到）。
    struct RecordsHost {
        view: Entity<AgentSessionView>,
        records: Vec<(String, InteractionRecord)>,
        questions: Vec<InteractiveQuestion>,
        expanded: HashSet<String>,
    }

    impl Render for RecordsHost {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let tokens = ChatTokens::resolve(false);
            let typo = ChatTypography::resolve(13, ChatContentWidth::Comfortable);
            let style = super::super::timeline::session_markdown_style(tokens, typo, true, cx);
            let mut root = div().w(gpui::px(640.0));
            for (key, record) in &self.records {
                root = root.child(render_interaction_record(
                    key,
                    record,
                    &self.expanded,
                    tokens,
                    typo,
                    &style,
                    self.view.clone(),
                ));
            }
            root.child(render_awaiting_input_row(
                "a1",
                &self.questions,
                &self.expanded,
                tokens,
                typo,
                &style,
                self.view.clone(),
            ))
            .child(render_awaiting_input_row(
                "a2",
                &self.questions[..1],
                &self.expanded,
                tokens,
                typo,
                &style,
                self.view.clone(),
            ))
        }
    }

    fn question(key: &str, options: &[(&str, Option<&str>)]) -> InteractiveQuestion {
        InteractiveQuestion {
            key: key.into(),
            question: format!("{key}?"),
            options: options
                .iter()
                .map(|(label, preview)| InteractiveQuestionOption {
                    label: (*label).into(),
                    description: "desc".into(),
                    preview: preview.map(str::to_string),
                })
                .collect(),
            ..Default::default()
        }
    }

    #[gpui::test]
    fn b3_交互卡各形态与记录行可完整绘制(cx: &mut gpui::TestAppContext) {
        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);
        cx.update(toast::init);
        let store = cx.new(|cx| AppStore::git_test_store(mt_config::AppConfig::default(), cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));
        let mgr = store.read_with(cx, |s, _| s.agent_manager());
        let created = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::CodexAppServer,
            cwd: std::env::temp_dir(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });
        let (view, vcx) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
        });
        let draw = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|window, cx| {
                view.update(cx, |v, cx| v.refresh_rows_now(cx));
                let _ = window.draw(cx);
            });
        };

        // 1. Codex 命令审批（quiet 卡，长命令 → Details）+ 页脚打字 → 只剩「Deny and send」
        mgr.apply_driver_events_batch(
            &created.id,
            vec![
                DriverEvent::TurnStarted {
                    turn_id: "t1".into(),
                    user_submission: Some(ComposerSubmission {
                        text: "go".into(),
                        attachments: vec![],
                        steer: false,
                        reply_to: None,
                    }),
                    now_ms: 1000,
                },
                DriverEvent::InteractionRequested(PendingInteraction::ToolApproval {
                    request_id: "r1".into(),
                    tool_use_id: None,
                    tool_name: "shell".into(),
                    title: String::new(),
                    detail: ApprovalDetail::Command {
                        command: "a\nb\nc\nd\ne".into(),
                        cwd: None,
                        reason: None,
                    },
                    suggestions: vec![],
                    decision_reason: Some("why".into()),
                    blocked_path: Some("/etc".into()),
                    available_decisions: Vec::new(),
                }),
            ],
        );
        draw(vcx);
        view.update(vcx, |v, _| {
            assert_eq!(v.interaction_card.focused_btn_idx, 0, "默认项是 Allow");
            assert!(v.interaction_card.focus_visible, "卡出现时默认项显示焦点环");
        });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.interaction_card.details_expanded = true;
                v.interaction_card.reason_input.update(cx, |inp, cx| {
                    inp.set_value("use dry run".to_string(), window, cx);
                });
            });
        });
        draw(vcx);

        // 2. 计划审批（完整卡，Markdown 计划）
        mgr.apply_driver_events_batch(
            &created.id,
            vec![
                DriverEvent::InteractionResolved {
                    request_id: "r1".into(),
                    denied: true,
                    summary_text: None,
                    record: None,
                },
                DriverEvent::InteractionRequested(PendingInteraction::PlanApproval {
                    request_id: "p1".into(),
                    tool_use_id: None,
                    plan_markdown: "# Plan\n\n1. read\n2. `patch`\n".into(),
                    restore_mode: None,
                }),
            ],
        );
        draw(vcx);

        // 3. 提问卡：带预览的单选（选中后预览出现、不自动跳题）、秘密手填题；再折叠成 strip
        let mut secret = question("token", &[]);
        secret.question = "Paste the `API` token".into();
        secret.is_secret = true;
        secret.required = true;
        mgr.apply_driver_events_batch(
            &created.id,
            vec![
                DriverEvent::InteractionResolved {
                    request_id: "p1".into(),
                    denied: false,
                    summary_text: None,
                    record: None,
                },
                DriverEvent::InteractionRequested(PendingInteraction::UserQuestion {
                    request_id: "q1".into(),
                    tool_use_id: None,
                    questions: vec![
                        question(
                            "layout",
                            &[("Grid (Recommended)", Some("[ ][ ]")), ("List", None)],
                        ),
                        secret,
                    ],
                }),
            ],
        );
        draw(vcx);
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.interaction_card.yielded_to_draft = false;
                v.pick_question_option(0, super::PickVia::Pointer, window, cx);
            });
        });
        vcx.background_executor
            .advance_clock(std::time::Duration::from_millis(300));
        vcx.run_until_parked();
        draw(vcx);
        view.update(vcx, |v, _| {
            assert_eq!(
                v.interaction_card.question_step, 0,
                "带预览的题选中不自动跳题"
            );
            assert_eq!(v.interaction_card.question_form.picked[0], vec![0]);
        });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.set_question_step(1, window, cx));
        });
        draw(vcx);
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                // 必答题没答：确认按钮原地不动（不会提交，也不会取消回合）
                v.confirm_question(false, window, cx);
                assert!(v.interaction_card.submitting_choice.is_none());
                v.collapse_question_card(window, cx);
            });
        });
        draw(vcx);
        view.update(vcx, |v, _| assert!(v.interaction_card.collapsed));

        // 4. 时间线记录：审批记录（展开）、计划回执、提问回执、等待输入行（单题 / 多题，展开）
        let records = vec![
            (
                "n1".to_string(),
                InteractionRecord::Approval {
                    tone: ApprovalRecordTone::Denied,
                    tool: "Bash".into(),
                    detail: Some(r#"{"command":"rm -rf build"}"#.into()),
                    reason: Some("cleanup".into()),
                    said: Some("use cargo clean".into()),
                    at_ms: Some(1_700_000_000_000),
                },
            ),
            (
                "n2".to_string(),
                InteractionRecord::Approval {
                    tone: ApprovalRecordTone::AllowedForSession,
                    tool: "Read".into(),
                    detail: None,
                    reason: None,
                    said: None,
                    at_ms: None,
                },
            ),
            (
                "n3".to_string(),
                InteractionRecord::Plan {
                    outcome: PlanRecordOutcome::KeepPlanning,
                    plan: "1. a\n2. b\n3. c\n4. d".into(),
                    said: Some("smaller steps".into()),
                    at_ms: Some(1_700_000_000_000),
                },
            ),
            (
                "n4".to_string(),
                InteractionRecord::Questions {
                    answers: vec![
                        QuestionRecordAnswer {
                            question: "layout?".into(),
                            answer: "Grid".into(),
                            secret: false,
                        },
                        QuestionRecordAnswer {
                            question: "token?".into(),
                            answer: "s3cr3t".into(),
                            secret: true,
                        },
                    ],
                    cancelled: false,
                    at_ms: Some(1_700_000_000_000),
                },
            ),
        ];
        let questions = vec![question("a", &[]), question("b", &[])];
        let expanded: HashSet<String> = ["record:n1", "record:n3", "awaiting:a1"]
            .into_iter()
            .map(String::from)
            .collect();
        let view_for_host = view.clone();
        let (_host, hcx) = cx.add_window_view(move |_window, _cx| RecordsHost {
            view: view_for_host,
            records,
            questions,
            expanded,
        });
        hcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
    }

    /// 12-10 B3 E2E：矮窗口下计划审批卡 / 提问卡高度没封顶。dock 收缩到「交互卡内滚」档后，
    /// 标题行与页脚钉在窗口里，只有正文收缩内滚，正文至少留两行。
    #[gpui::test]
    fn b3_矮窗口下交互卡钉住标题与页脚_正文卡内滚(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);
        cx.update(toast::init);
        let store = cx.new(|cx| AppStore::git_test_store(mt_config::AppConfig::default(), cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));
        let mgr = store.read_with(cx, |s, _| s.agent_manager());
        let created = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::ClaudeStream,
            cwd: std::env::temp_dir(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });
        let (view, vcx) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
        });
        let window_h = 340.0;
        vcx.simulate_resize(gpui::size(gpui::px(720.0), gpui::px(window_h)));
        // 分级收缩一帧升一档：多画几帧让它停在放得下的那一档
        let settle = |vcx: &mut gpui::VisualTestContext| {
            for _ in 0..10 {
                vcx.update(|window, cx| {
                    view.update(cx, |v, cx| v.refresh_rows_now(cx));
                    let _ = window.draw(cx);
                });
                vcx.run_until_parked();
            }
        };
        let check = |vcx: &mut gpui::VisualTestContext, what: &str| {
            let level = view.read_with(vcx, |v, _| v.dock_fit.level());
            assert!(
                level.card_scrolls(),
                "{what}：dock 收缩到了交互卡内滚档（实际 {level:?}）"
            );
            let header = vcx
                .debug_bounds("agent-card-header")
                .expect("标题行画出来了");
            let body = vcx.debug_bounds("agent-card-body").expect("正文画出来了");
            let footer = vcx.debug_bounds("agent-card-footer").expect("页脚画出来了");
            assert!(
                header.top().as_f32() >= -0.5,
                "{what}：标题行没被顶出窗口 {header:?}"
            );
            assert!(
                footer.bottom().as_f32() <= window_h + 0.5,
                "{what}：页脚钉在窗口里 {footer:?}"
            );
            assert!(
                body.top() >= header.bottom() && footer.top() >= body.bottom(),
                "{what}：正文夹在中间"
            );
            assert!(
                body.size.height.as_f32() >= 30.0,
                "{what}：正文至少两行 {body:?}"
            );
        };

        let plan: String = (1..=60)
            .map(|i| format!("{i}. step number {i}\n"))
            .collect();
        mgr.apply_driver_events_batch(
            &created.id,
            vec![
                DriverEvent::TurnStarted {
                    turn_id: "t1".into(),
                    user_submission: Some(ComposerSubmission {
                        text: "plan".into(),
                        attachments: vec![],
                        steer: false,
                        reply_to: None,
                    }),
                    now_ms: 1000,
                },
                DriverEvent::InteractionRequested(PendingInteraction::PlanApproval {
                    request_id: "p1".into(),
                    tool_use_id: None,
                    plan_markdown: format!("# Plan\n\n{plan}"),
                    restore_mode: None,
                }),
            ],
        );
        settle(vcx);
        check(vcx, "计划审批卡");

        let options: Vec<(String, Option<&str>)> =
            (1..=10).map(|i| (format!("Option {i}"), None)).collect();
        let options: Vec<(&str, Option<&str>)> =
            options.iter().map(|(l, p)| (l.as_str(), *p)).collect();
        mgr.apply_driver_events_batch(
            &created.id,
            vec![
                DriverEvent::InteractionResolved {
                    request_id: "p1".into(),
                    denied: false,
                    summary_text: None,
                    record: None,
                },
                DriverEvent::InteractionRequested(PendingInteraction::UserQuestion {
                    request_id: "q1".into(),
                    tool_use_id: None,
                    questions: vec![question("pick", &options)],
                }),
            ],
        );
        settle(vcx);
        check(vcx, "提问卡");
    }

    /// 12-10 合并版 E2E：窗口 420 高正常，压到 360 / 300 高时 dock 不滚动、审批卡页脚被卡体裁掉
    /// （300 高完全看不见）。卡片外框收缩到放得进 dock、页脚溢出被裁时也算放不下，继续升档；
    /// 任何高度下页脚要么整个落在窗口和卡体里，要么 dock 整体滚动、滚得到页脚。
    #[gpui::test]
    fn 矮窗口下审批卡页脚总能看见或滚得到(cx: &mut gpui::TestAppContext) {
        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);
        cx.update(toast::init);
        let store = cx.new(|cx| AppStore::git_test_store(mt_config::AppConfig::default(), cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));
        let mgr = store.read_with(cx, |s, _| s.agent_manager());
        let created = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::ClaudeStream,
            cwd: std::env::temp_dir(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });
        let (view, vcx) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
        });
        let command: String = (1..=30).map(|i| format!("echo step {i}\n")).collect();
        mgr.apply_driver_events_batch(
            &created.id,
            vec![
                DriverEvent::TurnStarted {
                    turn_id: "t1".into(),
                    user_submission: Some(ComposerSubmission {
                        text: "run".into(),
                        attachments: vec![],
                        steer: false,
                        reply_to: None,
                    }),
                    now_ms: 1000,
                },
                DriverEvent::InteractionRequested(PendingInteraction::ToolApproval {
                    request_id: "r1".into(),
                    tool_use_id: None,
                    tool_name: "Bash".into(),
                    title: String::new(),
                    detail: ApprovalDetail::Command {
                        command,
                        cwd: None,
                        reason: None,
                    },
                    suggestions: vec![],
                    decision_reason: Some("needs approval".into()),
                    blocked_path: None,
                    available_decisions: Vec::new(),
                }),
            ],
        );
        let pump = |vcx: &mut gpui::VisualTestContext| {
            for _ in 0..10 {
                vcx.update(|window, cx| {
                    view.update(cx, |v, cx| v.refresh_rows_now(cx));
                    let _ = window.draw(cx);
                });
                vcx.run_until_parked();
            }
        };
        for window_h in [420.0_f32, 360.0, 300.0] {
            vcx.simulate_resize(gpui::size(gpui::px(720.0), gpui::px(window_h)));
            pump(vcx);
            let level = view.read_with(vcx, |v, _| v.dock_fit.level());
            let card = vcx.debug_bounds("agent-card-frame").expect("卡体画出来了");
            let footer = vcx.debug_bounds("agent-card-footer").expect("页脚画出来了");
            let header = vcx
                .debug_bounds("agent-card-header")
                .expect("标题行画出来了");
            // 页脚没被卡体裁掉（卡片可以整个落在 dock 的滚动内容里）
            assert!(
                footer.bottom() <= card.bottom() + gpui::px(0.5),
                "{window_h}：页脚溢出卡体被裁掉 {footer:?} / 卡体 {card:?}（档位 {level:?}）"
            );
            if footer.bottom().as_f32() <= window_h + 0.5 {
                assert!(
                    header.top().as_f32() >= -0.5,
                    "{window_h}：标题行被顶出窗口 {header:?}"
                );
                continue;
            }
            // 放不下就是 dock 整体滚动：在标题行上滚轮往下，页脚滚进窗口
            assert!(
                level.dock_scrolls(),
                "{window_h}：页脚在窗口外却没升到 dock 滚动档（{level:?}）"
            );
            vcx.simulate_event(gpui::ScrollEvent {
                position: header.center(),
                delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.0), gpui::px(-2000.0))),
                modifiers: gpui::Modifiers::default(),
                touch_phase: gpui::TouchPhase::Moved,
                ..Default::default()
            });
            pump(vcx);
            let footer = vcx.debug_bounds("agent-card-footer").expect("页脚画出来了");
            assert!(
                footer.bottom().as_f32() <= window_h + 0.5 && footer.top().as_f32() >= 0.0,
                "{window_h}：dock 滚到底后页脚应在窗口里 {footer:?}"
            );
        }
    }

    #[gpui::test]
    fn 提问卡长选项标题自动折行不溢出卡片(cx: &mut gpui::TestAppContext) {
        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);
        cx.update(toast::init);
        let store = cx.new(|cx| AppStore::git_test_store(mt_config::AppConfig::default(), cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));
        let mgr = store.read_with(cx, |s, _| s.agent_manager());
        let created = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::ClaudeStream,
            cwd: std::env::temp_dir(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });
        let (view, vcx) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
        });
        vcx.simulate_resize(gpui::size(gpui::px(520.0), gpui::px(600.0)));

        let long_rec = "扩展搜索字段与筛选语法（支持收件人 To/Cc、附件名、引号短语、-排除词及 from:/to:/subject:/has:attachment 等常用过滤条件） (Recommended)";
        let long_plain = "增强 IMAP 服务端搜索（支持多词拆分 AND、服务端字段/日期条件映射、加载更多批次、放开单账户跨文件夹搜索范围）";
        let short_rec = "短选项 (Recommended)";
        let long_unbreakable = "from:/to:/subject:/has:attachment/after:2026-01-01/before:2026-12-31/in:inbox/is:unread/filename:report_final_v2.pdf";
        let q = InteractiveQuestion {
            key: "search".into(),
            question: "你希望优先完善哪些方面的搜索能力？".into(),
            options: vec![
                InteractiveQuestionOption {
                    label: long_rec.into(),
                    description: String::new(),
                    preview: None,
                },
                InteractiveQuestionOption {
                    label: long_plain.into(),
                    description: "补充说明同样很长，需要在选项瓦片内部正常折行，不得越过选项框右边界或外层卡片边界。".into(),
                    preview: None,
                },
                InteractiveQuestionOption {
                    label: short_rec.into(),
                    description: String::new(),
                    preview: None,
                },
                InteractiveQuestionOption {
                    label: long_unbreakable.into(),
                    description: String::new(),
                    preview: None,
                },
            ],
            ..Default::default()
        };
        mgr.apply_driver_events_batch(
            &created.id,
            vec![
                DriverEvent::TurnStarted {
                    turn_id: "t1".into(),
                    user_submission: Some(ComposerSubmission {
                        text: "ask".into(),
                        attachments: vec![],
                        steer: false,
                        reply_to: None,
                    }),
                    now_ms: 1000,
                },
                DriverEvent::InteractionRequested(PendingInteraction::UserQuestion {
                    request_id: "q-wrap".into(),
                    tool_use_id: None,
                    questions: vec![q],
                }),
            ],
        );
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.refresh_rows_now(cx));
            let _ = window.draw(cx);
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });

        let card = vcx.debug_bounds("agent-card-frame").expect("卡片已绘制");
        let short_tile = vcx.debug_bounds("question-opt-2").expect("短选项已绘制");
        let short_label = vcx
            .debug_bounds("question-opt-label-2")
            .expect("短选项标题已绘制");
        let short_badge = vcx
            .debug_bounds("question-opt-rec-2")
            .expect("短选项推荐徽标已绘制");

        for (i, tile_sel, label_sel) in [
            (0usize, "question-opt-0", "question-opt-label-0"),
            (1usize, "question-opt-1", "question-opt-label-1"),
            (3usize, "question-opt-3", "question-opt-label-3"),
        ] {
            let tile = vcx.debug_bounds(tile_sel).expect("长选项瓦片已绘制");
            let label = vcx.debug_bounds(label_sel).expect("长选项标题已绘制");
            assert!(
                tile.right() <= card.right() + gpui::px(0.5),
                "选项 {i} 瓦片不应超出卡片右边界: tile={tile:?}, card={card:?}"
            );
            assert!(
                label.right() <= tile.right() - gpui::px(8.0),
                "选项 {i} 标题不应溢出选项瓦片右边界: label={label:?}, tile={tile:?}"
            );
            assert!(
                label.bottom() <= tile.bottom() + gpui::px(0.5),
                "选项 {i} 标题不应溢出选项瓦片底边界: label={label:?}, tile={tile:?}"
            );
            assert!(
                label.size.height > short_label.size.height + gpui::px(4.0),
                "选项 {i} 长标题应自动折成多行: long={label:?}, short={short_label:?}"
            );
        }

        let long_tile = vcx.debug_bounds("question-opt-0").expect("长选项0已绘制");
        let long_badge = vcx
            .debug_bounds("question-opt-rec-0")
            .expect("长选项0推荐徽标已绘制");
        assert!(
            long_badge.right() <= long_tile.right() + gpui::px(0.5)
                && long_badge.bottom() <= long_tile.bottom() + gpui::px(0.5),
            "长选项推荐徽标应留在选项瓦片内: badge={long_badge:?}, tile={long_tile:?}"
        );

        // 短选项：标题不占满整行，推荐徽标紧跟其后且在同一行
        assert!(
            short_badge.top() < short_label.bottom() && short_badge.bottom() > short_label.top(),
            "短选项推荐徽标应与标题同行: label={short_label:?}, badge={short_badge:?}"
        );
        assert!(
            short_badge.left() >= short_label.right()
                && short_badge.right() < short_tile.right() - gpui::px(40.0),
            "短选项推荐徽标应紧跟标题，不被拉到最右侧: label={short_label:?}, badge={short_badge:?}, tile={short_tile:?}"
        );
    }
}
