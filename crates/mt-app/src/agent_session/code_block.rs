//! 会话区 Markdown 代码块 30px 头部操作栏：语言名 + 自动换行开关 + 复制（✓ 1.5s）。

use std::collections::HashSet;
use std::time::Duration;

use gpui::{
    AnyElement, App, ClickEvent, ClipboardItem, Context, Entity, InteractiveElement as _,
    IntoElement as _, MouseButton, ParentElement as _, StatefulInteractiveElement as _,
    Styled as _, Task, WeakEntity, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_base::text::CodeBlock;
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

/// 为 `TextView::code_block_actions` 生成会话专用操作条（语言名 + 换行开关 + 复制 ✓ 1.5s）。
pub(super) fn session_code_block_actions(
    feedback: &Entity<SessionCodeFeedback>,
    scope: usize,
    tokens: ChatTokens,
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
        render_code_actions(block, key, copied, wrapped, tokens, feedback.clone(), cx)
    }
}

fn render_code_actions(
    block: &CodeBlock,
    key: SessionCodeKey,
    copied: bool,
    wrapped: bool,
    tokens: ChatTokens,
    feedback: WeakEntity<SessionCodeFeedback>,
    cx: &App,
) -> AnyElement {
    let family = ui::ui_font_family().or_else(|| {
        cx.try_global::<gpui_base::Theme>()
            .map(|theme| theme.tokens.typography.sans.clone())
    });
    let lang = block
        .lang()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let code = block.code();
    let fb_wrap = feedback.clone();
    let fb_copy = feedback;

    div()
        .h(px(22.0))
        .px(px(4.0))
        .rounded(px(6.0))
        .bg(tokens.code_header_bg)
        .border_1()
        .border_color(tokens.code_border)
        .flex()
        .items_center()
        .gap(px(4.0))
        .when_some(family, |el, f| el.font_family(f))
        .text_size(px(11.0))
        .line_height(px(16.0))
        .when_some(lang, |el, l| {
            el.child(
                div()
                    .px(px(4.0))
                    .text_color(tokens.text_muted)
                    .child(l),
            )
        })
        // 自动换行开关按钮
        .child(
            div()
                .id("session-code-wrap")
                .h(px(18.0))
                .px(px(4.0))
                .rounded(px(4.0))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .when(wrapped, |el| el.bg(tokens.accent_subtle))
                .hover(move |s| s.bg(tokens.hover_bg))
                .tip(if wrapped {
                    t("agentSession", "unwrapLines")
                } else {
                    t("agentSession", "wrapLines")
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
                    12.0,
                    if wrapped {
                        tokens.accent
                    } else {
                        tokens.text_muted
                    },
                )),
        )
        // 复制按钮 / 1.5s ✓ 已复制反馈
        .child(if copied {
            div()
                .px(px(4.0))
                .h(px(18.0))
                .flex()
                .items_center()
                .gap(px(3.0))
                .text_color(tokens.success)
                .child(icon(ICON_CHECK, 11.5, tokens.success))
                .child(t("agentSession", "copied"))
                .into_any_element()
        } else {
            div()
                .id("session-code-copy")
                .h(px(18.0))
                .px(px(4.0))
                .rounded(px(4.0))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(move |s| s.bg(tokens.hover_bg))
                .tip(t("fileViewer", "copyCode"))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    gpui_component::GlobalState::suppress_text_selection(cx)
                })
                .on_click(move |_: &ClickEvent, _window, cx| {
                    cx.stop_propagation();
                    cx.write_to_clipboard(ClipboardItem::new_string(code.to_string()));
                    if let Some(fb) = fb_copy.upgrade() {
                        fb.update(cx, |state, cx| state.mark_copied(key, cx));
                    }
                })
                .child(icon(ICON_COPY, 12.0, tokens.text_muted))
                .into_any_element()
        })
        .into_any_element()
}
