//! 补全菜单里的技能加载状态（R1#24，orca `NativeChatAutocompleteMenus.tsx:60-133`、
//! `native-chat-picker-empty-text.ts`、`use-native-chat-skills.ts`；纯逻辑在
//! `mt_app_core::agent_session::skill_catalog`，扫描与状态在 `mt_service` 管理器的 `skills_catalog`）：
//! - 每次新打开 `/` 或 `$` 菜单（换了触发词）都让管理器重扫一遍技能目录；
//! - 手上还没有目录：Skills 分组里一行「Loading skills…」+ 转圈；扫描失败：「Couldn't load skills」+ Retry；
//! - 目录就绪、命令与技能都没有匹配：空文案三选一；后台重扫跑满 150ms 时换成
//!   「Checking for new skills…」+ 转圈，重扫结束后再留 250ms。
//!
//! 状态行排在所有条目之后（加载中 / 失败时手上没有技能条目，只可能有命令），`/` 菜单有命令时它上面
//! 照样画 Skills 分组标题（见 `completion_shows_group_headers`）；条目下标不受影响，滚动定位照旧。

use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Task, Window, div, px,
};
use mt_app_core::agent_session::{
    PickerEmptyText, SkillCheckingIndicator, SkillMenuStatusRow, SkillPickerStatus,
    skill_menu_layout, skill_menu_opened,
};

use crate::i18n::t;
use crate::ui;

use super::icons::{ICON_ROTATE_CCW, icon};
use super::theme::{ChatTokens, ChatTypography};
use super::{AgentSessionView, CompletionKind, CompletionPopup};

/// 视图上跟技能状态行有关的状态：「Checking…」的显隐与到点重算的计时器（每次打开菜单重来）。
#[derive(Default)]
pub(super) struct SkillMenuState {
    checking: SkillCheckingIndicator,
    timer: Option<Task<()>>,
}

impl AgentSessionView {
    /// `refresh_completion` 排好条目后调：`/` 或 `$` 菜单是新打开的就让管理器重扫技能目录，
    /// 再按目录状态排出状态行与空文案。
    pub(super) fn sync_skill_menu(
        &mut self,
        prev_trigger_key: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let Some(popup) = self.completion.as_ref() else {
            return;
        };
        if popup.kind == CompletionKind::File {
            return;
        }
        if skill_menu_opened(prev_trigger_key, &popup.trigger_key) {
            self.skill_menu_state.checking = SkillCheckingIndicator::default();
            self.manager.refresh_skills(&self.id);
        }
        self.update_skill_menu_layout(cx);
    }

    /// 按此刻的目录状态重排状态行与空文案；「Checking…」到点会翻时挂个计时器再来一次。
    fn update_skill_menu_layout(&mut self, cx: &mut Context<Self>) {
        let Some(popup) = self
            .completion
            .as_ref()
            .filter(|p| p.kind != CompletionKind::File)
        else {
            self.skill_menu_state.timer = None;
            return;
        };
        let status = self.manager.skill_picker_status(&self.id);
        let checking = matches!(status, SkillPickerStatus::Ready { checking: true });
        let now = cx.background_executor().now();
        let wake = self.skill_menu_state.checking.update(checking, now);
        // 三家 agent 都有技能目录（`mt_ai::skills`）；`$` 菜单只列技能，不列命令
        let layout = skill_menu_layout(
            status,
            self.skill_menu_state.checking.visible(),
            !popup.items.is_empty(),
            popup.kind == CompletionKind::Command,
            true,
        );
        if let Some(popup) = self.completion.as_mut() {
            popup.skill_menu = layout;
        }
        self.skill_menu_state.timer = wake.map(|delay| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(delay).await;
                let _ = this.update(cx, |this, cx| {
                    this.update_skill_menu_layout(cx);
                    cx.notify();
                });
            })
        });
    }

    /// 状态行里点了 Retry（orca `retrySkills`）：回到加载中并重扫，焦点留在输入框。
    pub(super) fn retry_skill_catalog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.manager.retry_skills(&self.id);
        self.skill_menu_state.checking = SkillCheckingIndicator::default();
        self.update_skill_menu_layout(cx);
        self.focus_composer(window, cx);
        cx.notify();
    }
}

/// 空文案（orca `nativeChatPickerEmptyText`）。
pub(super) fn picker_empty_label(text: PickerEmptyText) -> &'static str {
    match text {
        PickerEmptyText::CheckingSkills => t("agentSession", "skillsChecking"),
        PickerEmptyText::NoSkills => t("agentSession", "noMatchingSkill"),
        PickerEmptyText::NoCommandsOrSkills => t("agentSession", "noMatchingCommandOrSkill"),
        PickerEmptyText::NoCommands => t("agentSession", "noMatchingCommand"),
    }
}

/// 分组标题：2xs、semibold、大写、`px-2 pt-1.5 pb-1`（orca `PickerGroupHeading`）。
pub(super) fn completion_group_heading(
    label: &str,
    tokens: ChatTokens,
    typo: ChatTypography,
) -> AnyElement {
    div()
        .px(px(8.0))
        .pt(px(6.0))
        .pb(px(4.0))
        .text_size(typo.xxs_size())
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(tokens.text_subtle)
        .child(label.to_uppercase())
        .into_any_element()
}

/// 状态行外壳（orca `PickerStatus`）：`flex items-center gap-2 px-2 py-1.5 text-xs text-muted`，
/// `busy` 时前面一个 14px 转圈。
fn picker_status_row(busy: bool, tokens: ChatTokens, typo: ChatTypography) -> gpui::Div {
    let row = div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .px(px(8.0))
        .py(px(6.0))
        .text_size(typo.xs_size())
        .text_color(tokens.text_muted);
    if busy {
        row.child(
            div()
                .flex_none()
                .child(ui::spinner(px(14.0), tokens.text_muted)),
        )
    } else {
        row
    }
}

/// `/` 与 `$` 菜单条目之后的几行：Skills 分组标题 + 状态行（加载中 / 失败），或空文案。
pub(super) fn render_skill_menu_rows(
    popup: &CompletionPopup,
    show_headers: bool,
    tokens: ChatTokens,
    typo: ChatTypography,
    cx: &mut Context<AgentSessionView>,
) -> Vec<AnyElement> {
    let mut rows = Vec::new();
    if popup.kind == CompletionKind::File {
        return rows;
    }
    let layout = popup.skill_menu;
    if let Some(status) = layout.status_row {
        if show_headers {
            rows.push(completion_group_heading(
                t("agentSession", "completionGroupSkills"),
                tokens,
                typo,
            ));
        }
        let row = match status {
            SkillMenuStatusRow::Loading => picker_status_row(true, tokens, typo)
                .debug_selector(|| "agent-skills-loading".into())
                .child(t("agentSession", "skillsLoading")),
            SkillMenuStatusRow::Failed => picker_status_row(false, tokens, typo)
                .debug_selector(|| "agent-skills-failed".into())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(t("agentSession", "skillsLoadFailed")),
                )
                .child(
                    div()
                        .id("agent-skills-retry")
                        .debug_selector(|| "agent-skills-retry".into())
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .rounded(px(2.0))
                        .px(px(6.0))
                        .py(px(2.0))
                        .cursor_pointer()
                        .text_color(tokens.text_strong)
                        .hover(move |s| s.bg(tokens.hover_bg))
                        .child(icon(ICON_ROTATE_CCW, 12.0, tokens.text_strong))
                        .child(t("agentSession", "skillsRetry"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            cx.stop_propagation();
                            this.retry_skill_catalog(window, cx);
                        })),
                ),
        };
        rows.push(row.into_any_element());
    }
    if let Some(empty) = layout.empty {
        rows.push(
            picker_status_row(layout.empty_busy(), tokens, typo)
                .debug_selector(|| "agent-completion-empty".into())
                .child(SharedString::from(picker_empty_label(empty)))
                .into_any_element(),
        );
    }
    rows
}
