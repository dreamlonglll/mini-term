//! 会话区 Markdown 代码块操作栏：友好语言名 + 自动换行开关 + 复制（✓ 1.5s，Windows 上 CRLF）。

use std::collections::HashSet;
use std::time::Duration;

use gpui::{
    AnyElement, App, ClickEvent, ClipboardItem, Context, Entity, InteractiveElement as _,
    IntoElement as _, MouseButton, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Task, WeakEntity, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_base::text::CodeBlock;
use mt_app_core::agent_session::{clipboard_line_endings, code_fence_language_label};
use mt_ui::tooltip::TooltipExt as _;

use crate::i18n::t;
use crate::ui;

use super::icons::{ICON_CHECK, ICON_COPY, ICON_WRAP, icon};
use super::theme::ChatTokens;

/// 复制成功反馈停留时长（orca 规格：1.5s）。
const COPIED_DURATION: Duration = Duration::from_millis(1500);

/// 代码块头部高度（orca 规格：30px）。
pub(super) const CODE_HEADER_HEIGHT: f32 = 30.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct SessionCodeKey {
    pub scope: usize,
    pub start: Option<usize>,
}

/// 会话区代码块交互状态：管理复制反馈（1.5s ✓）与每个代码块的自动换行开关。
#[derive(Default)]
pub(super) struct SessionCodeFeedback {
    copied: Option<SessionCodeKey>,
    wrapped: HashSet<SessionCodeKey>,
    _reset: Option<Task<()>>,
}

impl SessionCodeFeedback {
    pub fn is_copied(&self, key: SessionCodeKey) -> bool {
        self.copied == Some(key)
    }

    pub fn is_wrapped(&self, key: SessionCodeKey) -> bool {
        self.wrapped.contains(&key)
    }

    pub fn any_wrapped_in_scope(&self, scope: usize) -> bool {
        self.wrapped.iter().any(|k| k.scope == scope)
    }

    pub fn toggle_wrap(&mut self, key: SessionCodeKey, cx: &mut Context<Self>) {
        if !self.wrapped.remove(&key) {
            self.wrapped.insert(key);
        }
        cx.notify();
    }

    pub fn mark_copied(&mut self, key: SessionCodeKey, cx: &mut Context<Self>) {
        self.copied = Some(key);
        self._reset = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPIED_DURATION).await;
            let _ = this.update(cx, |this: &mut Self, cx| {
                if this.copied == Some(key) {
                    this.copied = None;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }
}

/// 为 `TextView::code_block_actions` 生成会话专用操作条（orca `NativeChatCodeBlock` 头部：
/// 友好语言名 + 自动换行开关 + 复制 ✓ 1.5s）。
///
/// GPUI 限制：gpui-base 把操作条容器固定画在代码块右上角（`text/node.rs` 2715–2724：
/// `absolute().top_2().right_2().bg(code_background).rounded(md)`），做不出 orca 那条左语言名、
/// 右按钮的整宽 30px 头部，语言名只能和按钮挤在右上角。没有语言标签的代码块（orca 不画头部、
/// 按钮悬停才出现）按 `hover_group`（所在消息行的 group）悬停显隐。
pub(super) fn session_code_block_actions(
    feedback: &Entity<SessionCodeFeedback>,
    scope: usize,
    tokens: ChatTokens,
    hover_group: Option<SharedString>,
) -> impl Fn(&CodeBlock, &mut Window, &mut App) -> AnyElement + Send + Sync + 'static {
    let feedback = feedback.downgrade();
    move |block, _window, cx| {
        let key = SessionCodeKey {
            scope,
            start: block.span.map(|span| span.start),
        };
        let (copied, wrapped) = feedback
            .upgrade()
            .map(|fb| {
                let r = fb.read(cx);
                (r.is_copied(key), r.is_wrapped(key))
            })
            .unwrap_or((false, false));
        render_code_actions(
            block,
            key,
            copied,
            wrapped,
            tokens,
            hover_group.clone(),
            feedback.clone(),
            cx,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn render_code_actions(
    block: &CodeBlock,
    key: SessionCodeKey,
    copied: bool,
    wrapped: bool,
    tokens: ChatTokens,
    hover_group: Option<SharedString>,
    feedback: WeakEntity<SessionCodeFeedback>,
    cx: &App,
) -> AnyElement {
    let family = ui::ui_font_family().or_else(|| {
        cx.try_global::<gpui_base::Theme>()
            .map(|theme| theme.tokens.typography.sans.clone())
    });
    let raw_lang = block.lang();
    let lang = code_fence_language_label(raw_lang.as_ref().map(|s| s.as_ref()));
    let code = block.code();
    let fb_wrap = feedback.clone();
    let fb_copy = feedback;
    let faint = tokens.text_subtle;
    // 没有语言标签：按钮平时隐藏，悬停所在消息时出现（orca `group-hover/code`）
    let reveal_on_hover = lang.is_none() && !copied;

    div()
        .h(px(24.0))
        .flex()
        .items_center()
        .gap(px(2.0))
        .when_some(family, |el, f| el.font_family(f))
        .text_size(px(12.0))
        .line_height(px(16.0))
        .when(reveal_on_hover, |el| match hover_group.clone() {
            Some(group) => el.opacity(0.0).group_hover(group, |s| s.opacity(1.0)),
            None => el,
        })
        .when_some(lang, |el, l| {
            el.child(div().px(px(6.0)).text_color(faint).child(l))
        })
        // 自动换行开关（aria-pressed 态用 accent 底）
        .child(
            div()
                .id("session-code-wrap")
                .size(px(24.0))
                .rounded(px(6.0))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .when(wrapped, |el| el.bg(tokens.accent_subtle))
                .hover(move |s| s.bg(tokens.hover_bg))
                .tip(if wrapped {
                    t("agentSession", "codeUnwrapLines")
                } else {
                    t("agentSession", "codeWrapLines")
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    gpui_component::GlobalState::suppress_text_selection(cx)
                })
                .on_click(move |_: &ClickEvent, _window, cx| {
                    cx.stop_propagation();
                    if let Some(fb) = fb_wrap.upgrade() {
                        fb.update(cx, |state, cx| state.toggle_wrap(key, cx));
                    }
                })
                .child(icon(
                    ICON_WRAP,
                    14.0,
                    if wrapped { tokens.accent } else { faint },
                )),
        )
        // 复制（Windows 上按 CRLF 写剪贴板）/ 1.5s ✓
        .child(
            div()
                .id("session-code-copy")
                .size(px(24.0))
                .rounded(px(6.0))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(move |s| s.bg(tokens.hover_bg))
                .tip(if copied {
                    t("agentSession", "copied")
                } else {
                    t("agentSession", "copyCode")
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    gpui_component::GlobalState::suppress_text_selection(cx)
                })
                .on_click(move |_: &ClickEvent, _window, cx| {
                    cx.stop_propagation();
                    let text = clipboard_line_endings(code.as_ref(), cfg!(windows)).into_owned();
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    if let Some(fb) = fb_copy.upgrade() {
                        fb.update(cx, |state, cx| state.mark_copied(key, cx));
                    }
                })
                .child(if copied {
                    icon(ICON_CHECK, 14.0, tokens.success)
                } else {
                    icon(ICON_COPY, 14.0, faint)
                }),
        )
        .into_any_element()
}
