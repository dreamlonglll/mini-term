//! T3 Code 风格底部浮空居中 Composer。
//!
//! - 外围完全透明，绝不画横贯全屏的实色底板（完整保留两侧背景图透出）。
//! - 居中 `max-w: 780px` 单层半透明圆角大卡片（`rounded(14px)`），内嵌
//!   `Textarea::appearance(false)` 零内框融入，彻底告别“框套框”。
//! - 底部左侧为极简无框幽灵选择器（图片附件 / 模型 / 推理强度 / 权限模式），右侧为精致圆形发送与停止按钮。

use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, ObjectFit, ParentElement, SharedString, StatefulInteractiveElement, Styled,
    StyledImage as _, Window, div, img, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{Paste, Textarea};
use mt_app_core::agent_session::{
    AgentRunStatus, AgentThreadState, MessageAttachment, PermissionMode,
};
use mt_ui::tooltip::TooltipExt as _;

use crate::i18n::t;
use crate::menu::{self, MenuEntry, MenuItem};
use crate::ui;

use super::icons::{
    CONTENT_MAX_W, ICON_ARROW_UP, ICON_CHEVRON_DOWN, ICON_CLOSE, ICON_FILE, ICON_IMAGE, ICON_STOP,
    SurfaceTone, icon,
};
use super::{AgentSessionView, CompletionKind, CompletionPopup};

pub const COMPOSER_CONTEXT: &str = "AgentSessionComposer";

/// 渲染底部居中浮空 Composer（排队条 + `@`/`/` 补全浮层 + 玻璃输入卡）。
pub(super) fn render_composer(
    view: &AgentSessionView,
    state: &AgentThreadState,
    tone: SurfaceTone,
    cx: &mut Context<AgentSessionView>,
) -> AnyElement {
    let is_working = state.status == AgentRunStatus::Working;
    let can_steer = state.capabilities.can_steer;
    let has_text = !view.composer_input.read(cx).value().trim().is_empty()
        || !view.attachments.is_empty();

    let model_label = state
        .display_model_label()
        .unwrap_or_else(|| t("agentSession", "defaultModel").to_string());
    let current_model_id = state
        .active_model_option()
        .map(|m| m.id.clone())
        .or_else(|| state.model.clone());
    let show_effort_picker =
        state.capabilities.can_switch_effort && !state.available_efforts.is_empty();
    let effort_label = state
        .display_effort_label()
        .unwrap_or_else(|| t("agentSession", "defaultEffort").to_string());
    let current_effort_id = state.reasoning_effort.clone();
    let mode_label = permission_mode_label(state.permission_mode);

    let queued_bar = (!state.queued_prompts.is_empty()).then(|| {
        div()
            .w_full()
            .flex()
            .justify_center()
            .px(px(24.0))
            .pb(px(6.0))
            .child(
                div()
                    .w_full()
                    .max_w(px(CONTENT_MAX_W))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .children(state.queued_prompts.iter().enumerate().map(|(qidx, sub)| {
                        let preview: String = sub
                            .text
                            .lines()
                            .next()
                            .unwrap_or("")
                            .chars()
                            .take(80)
                            .collect();
                        div()
                            .px(px(10.0))
                            .py(px(4.0))
                            .rounded(px(8.0))
                            .bg(tone.card_bg)
                            .border_1()
                            .border_color(tone.border_soft)
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .text_size(ui::font_px(11.5))
                            .text_color(ui::text_secondary())
                            .child(
                                div()
                                    .flex_1()
                                    .truncate()
                                    .child(format!(
                                        "{} #{}: {preview}",
                                        t("agentSession", "queued"),
                                        qidx + 1
                                    )),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("rm-queue-{qidx}")))
                                    .p(px(2.0))
                                    .rounded(px(4.0))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(tone.hover_bg))
                                    .child(icon(ICON_CLOSE, 11.0, ui::text_muted()))
                                    .on_click(cx.listener(move |this, _, _window, cx| {
                                        this.remove_queued(qidx, cx);
                                    })),
                            )
                    })),
            )
    });

    let completion_popup = view
        .completion
        .as_ref()
        .map(|popup| render_completion_popup(popup, tone, cx));

    let attachments_bar = (!view.attachments.is_empty()).then(|| {
        div()
            .w_full()
            .px(px(4.0))
            .pt(px(2.0))
            .pb(px(4.0))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .children(view.attachments.iter().enumerate().map(|(aidx, att)| {
                let remove_btn = div()
                    .id(SharedString::from(format!("rm-att-{aidx}")))
                    .p(px(2.0))
                    .rounded(px(4.0))
                    .cursor_pointer()
                    .hover(move |s| s.bg(tone.hover_bg))
                    .child(icon(ICON_CLOSE, 10.5, ui::text_muted()))
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        this.remove_attachment(aidx, cx);
                    }));
                match att {
                    MessageAttachment::LocalImage { name, path } => {
                        let label = if name.is_empty() {
                            Path::new(path)
                                .file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or(path)
                        } else {
                            name.as_str()
                        };
                        let path_buf = PathBuf::from(path);
                        let exists = path_buf.is_file();
                        div()
                            .pl(px(4.0))
                            .pr(px(6.0))
                            .py(px(4.0))
                            .rounded(px(8.0))
                            .bg(tone.pill_bg)
                            .border_1()
                            .border_color(tone.border_soft)
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(if exists {
                                img(path_buf)
                                    .w(px(32.0))
                                    .h(px(32.0))
                                    .rounded(px(5.0))
                                    .object_fit(ObjectFit::Cover)
                                    .into_any_element()
                            } else {
                                div()
                                    .w(px(22.0))
                                    .h(px(22.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(icon(ICON_IMAGE, 13.0, ui::text_muted()))
                                    .into_any_element()
                            })
                            .child(
                                div()
                                    .max_w(px(140.0))
                                    .truncate()
                                    .text_size(ui::font_px(11.0))
                                    .text_color(ui::text_secondary())
                                    .child(label.to_string()),
                            )
                            .child(remove_btn)
                            .into_any_element()
                    }
                    MessageAttachment::FileMention { display, path } => {
                        let n = if display.is_empty() { path } else { display };
                        div()
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .bg(tone.pill_bg)
                            .border_1()
                            .border_color(tone.border_soft)
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .text_size(ui::font_px(11.0))
                            .text_color(ui::text_secondary())
                            .child(icon(ICON_FILE, 11.5, ui::accent()))
                            .child(format!("@{n}"))
                            .child(remove_btn)
                            .into_any_element()
                    }
                }
            }))
    });

    let available_models = state.available_models.clone();
    let available_efforts = state.available_efforts.clone();
    let current_mode = state.permission_mode;

    div()
        .flex_none()
        .w_full()
        .flex()
        .flex_col()
        .children(queued_bar)
        .children(completion_popup)
        .child(
            div()
                .key_context(COMPOSER_CONTEXT)
                .w_full()
                .flex()
                .justify_center()
                .px(px(24.0))
                .pt(px(6.0))
                .pb(px(16.0))
                // 捕获阶段优先拦截 `input::Paste`（同时覆盖 Ctrl/Cmd+V 与右键「粘贴」）：
                // Windows 截图（CF_DIB/CF_BITMAP）下 gpui `read_from_clipboard` 可能为 None，
                // 必须早于 `Textarea::on_paste` 和 `InputBaseState::paste` 介入；纯文本放行。
                .capture_action(cx.listener(|this, _: &Paste, _window, cx| {
                    if this.try_paste_clipboard_attachment(cx) {
                        cx.stop_propagation();
                    }
                }))
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    this.handle_composer_key_down(event, window, cx);
                }))
                .child(
                    div()
                        .w_full()
                        .max_w(px(CONTENT_MAX_W))
                        .px(px(12.0))
                        .pt(px(10.0))
                        .pb(px(8.0))
                        .rounded(px(14.0))
                        .bg(tone.composer_bg)
                        .border_1()
                        .border_color(tone.border_card)
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .children(attachments_bar)
                        .child(Textarea::new(&view.composer_input).appearance(false))
                        .child(
                            div()
                                .px(px(2.0))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(4.0))
                                        // 附加图片（极简幽灵图标钮）
                                        .child(
                                            div()
                                                .id("agent-attach-img")
                                                .w(px(26.0))
                                                .h(px(26.0))
                                                .rounded(px(7.0))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(tone.hover_bg))
                                                .tip(t("agentSession", "attachImage"))
                                                .child(icon(ICON_IMAGE, 14.0, ui::text_muted()))
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.pick_image_files(window, cx);
                                                })),
                                        )
                                        // 模型选择（极简幽灵按钮）
                                        .child(
                                            ghost_selector(
                                                "agent-model-picker",
                                                model_label,
                                                tone,
                                            )
                                            .tip(t("agentSession", "modelTip"))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(
                                                    move |this, event: &MouseDownEvent, window, cx| {
                                                        cx.stop_propagation();
                                                        show_model_menu(
                                                            this,
                                                            &available_models,
                                                            current_model_id.as_deref(),
                                                            event.position,
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                ),
                                            ),
                                        )
                                        // 推理强度选择（按当前驱动/模型支持动态显隐）
                                        .when(show_effort_picker, |el| {
                                            el.child(
                                                ghost_selector(
                                                    "agent-effort-picker",
                                                    effort_label,
                                                    tone,
                                                )
                                                .tip(t("agentSession", "effortTip"))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(
                                                        move |this, event: &MouseDownEvent, window, cx| {
                                                            cx.stop_propagation();
                                                            show_effort_menu(
                                                                this,
                                                                &available_efforts,
                                                                current_effort_id.as_deref(),
                                                                event.position,
                                                                window,
                                                                cx,
                                                            );
                                                        },
                                                    ),
                                                ),
                                            )
                                        })
                                        // 权限模式选择（极简幽灵按钮）
                                        .child(
                                            ghost_selector(
                                                "agent-mode-picker",
                                                mode_label.to_string(),
                                                tone,
                                            )
                                            .tip(t("agentSession", "modeTip"))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(
                                                    move |this, event: &MouseDownEvent, window, cx| {
                                                        cx.stop_propagation();
                                                        show_mode_menu(
                                                            this,
                                                            current_mode,
                                                            event.position,
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                ),
                                            ),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .when(is_working && can_steer && has_text, |el| {
                                            el.child(
                                                div()
                                                    .id("agent-steer-btn")
                                                    .h(px(26.0))
                                                    .px(px(10.0))
                                                    .rounded_full()
                                                    .bg(ui::accent_subtle())
                                                    .border_1()
                                                    .border_color(ui::with_alpha(
                                                        ui::accent(),
                                                        0.45,
                                                    ))
                                                    .flex()
                                                    .items_center()
                                                    .text_size(ui::font_px(11.5))
                                                    .text_color(ui::accent())
                                                    .cursor_pointer()
                                                    .hover(|s| s.opacity(0.9))
                                                    .child(t("agentSession", "steer"))
                                                    .on_click(cx.listener(
                                                        |this, _, window, cx| {
                                                            this.submit_composer(true, window, cx);
                                                        },
                                                    )),
                                            )
                                        })
                                        .when(is_working, |el| {
                                            el.child(
                                                div()
                                                    .id("agent-stop-btn")
                                                    .w(px(28.0))
                                                    .h(px(28.0))
                                                    .rounded_full()
                                                    .bg(ui::with_alpha(ui::color_error(), 0.16))
                                                    .border_1()
                                                    .border_color(ui::with_alpha(
                                                        ui::color_error(),
                                                        0.55,
                                                    ))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .cursor_pointer()
                                                    .hover(|s| s.opacity(0.88))
                                                    .tip(t("agentSession", "stop"))
                                                    .child(icon(ICON_STOP, 12.0, ui::color_error()))
                                                    .on_click(cx.listener(
                                                        |this, _, _window, cx| {
                                                            this.interrupt(cx);
                                                        },
                                                    )),
                                            )
                                        })
                                        // 精致圆形发送/排队按钮（有输入时高亮强调色）
                                        .when(!is_working || has_text, |el| {
                                            let tip_text = if is_working {
                                                t("agentSession", "queue")
                                            } else {
                                                t("agentSession", "send")
                                            };
                                            el.child(
                                                div()
                                                    .id("agent-send-btn")
                                                    .w(px(28.0))
                                                    .h(px(28.0))
                                                    .rounded_full()
                                                    .bg(if has_text {
                                                        ui::accent()
                                                    } else {
                                                        tone.pill_bg
                                                    })
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .cursor_pointer()
                                                    .hover(|s| s.opacity(0.9))
                                                    .tip(tip_text)
                                                    .child(icon(
                                                        ICON_ARROW_UP,
                                                        14.0,
                                                        if has_text {
                                                            gpui::white()
                                                        } else {
                                                            ui::text_muted()
                                                        },
                                                    ))
                                                    .on_click(cx.listener(
                                                        |this, _, window, cx| {
                                                            this.submit_composer(false, window, cx);
                                                        },
                                                    )),
                                            )
                                        }),
                                ),
                        ),
                ),
        )
        .into_any_element()
}

fn ghost_selector(id: &'static str, label: String, tone: SurfaceTone) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(26.0))
        .px(px(8.0))
        .rounded(px(7.0))
        .flex()
        .items_center()
        .gap(px(4.0))
        .text_size(ui::font_px(11.5))
        .text_color(ui::text_secondary())
        .cursor_pointer()
        .hover(move |s| s.bg(tone.hover_bg).text_color(ui::text_primary()))
        .child(label)
        .child(icon(ICON_CHEVRON_DOWN, 11.0, ui::text_muted()))
}

fn render_completion_popup(
    popup: &CompletionPopup,
    tone: SurfaceTone,
    cx: &mut Context<AgentSessionView>,
) -> AnyElement {
    let header = match popup.kind {
        CompletionKind::File => t("agentSession", "mentionFiles"),
        CompletionKind::Command => t("agentSession", "commandsAndSkills"),
        CompletionKind::Skill => t("agentSession", "skillMenuTitle"),
    };
    let empty_text = match popup.kind {
        CompletionKind::File => t("agentSession", "noMatchingFile"),
        CompletionKind::Command => t("agentSession", "noMatchingCommand"),
        CompletionKind::Skill => t("agentSession", "noMatchingSkill"),
    };
    div()
        .w_full()
        .flex()
        .justify_center()
        .px(px(24.0))
        .pb(px(6.0))
        .child(
            div()
                .id("agent-completion-scroll")
                .w_full()
                .max_w(px(CONTENT_MAX_W))
                .max_h(px(220.0))
                .overflow_y_scroll()
                .rounded(px(10.0))
                .bg(tone.card_bg)
                .border_1()
                .border_color(tone.border_card)
                .p(px(5.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .px(px(8.0))
                        .py(px(3.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(ui::font_px(10.5))
                                .text_color(ui::text_muted())
                                .child(header),
                        )
                        .child(
                            div()
                                .id("agent-completion-dismiss")
                                .p(px(2.0))
                                .rounded(px(4.0))
                                .cursor_pointer()
                                .hover(move |s| s.bg(tone.hover_bg))
                                .child(icon(ICON_CLOSE, 10.5, ui::text_muted()))
                                .on_click(cx.listener(|this, _, _window, cx| {
                                    this.dismiss_completion(cx);
                                })),
                        ),
                )
                .when(popup.items.is_empty(), |el| {
                    el.child(
                        div()
                            .px(px(10.0))
                            .py(px(8.0))
                            .text_size(ui::font_px(11.5))
                            .text_color(ui::text_muted())
                            .child(empty_text),
                    )
                })
                .children(popup.items.iter().enumerate().map(|(idx, item)| {
                    let selected = idx == popup.selected;
                    let muted_prefix = item.muted_prefix.clone();
                    let label = item.label.clone();
                    let desc = item.description.clone();
                    let has_desc = !desc.is_empty();
                    let badge = item.badge.clone();
                    div()
                        .id(SharedString::from(format!("comp-item-{idx}")))
                        .px(px(8.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .when(selected, |el| el.bg(ui::accent_subtle()))
                        .hover(move |s| s.bg(tone.hover_bg))
                        .text_size(ui::font_px(12.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .flex_none()
                                .max_w(px(260.0))
                                .truncate()
                                .children(muted_prefix.map(|p| {
                                    div()
                                        .text_color(ui::text_muted())
                                        .child(p)
                                }))
                                .child(
                                    div()
                                        .text_color(if selected {
                                            ui::accent()
                                        } else {
                                            ui::text_primary()
                                        })
                                        .child(label),
                                ),
                        )
                        .when(has_desc, |el| {
                            el.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(ui::font_px(11.0))
                                    .text_color(ui::text_muted())
                                    .child(desc),
                            )
                        })
                        .when(!has_desc, |el| el.child(div().flex_1()))
                        .children(badge.map(|b| {
                            div()
                                .flex_none()
                                .px(px(6.0))
                                .py(px(1.0))
                                .rounded(px(5.0))
                                .bg(tone.pill_bg)
                                .border_1()
                                .border_color(tone.border_soft)
                                .text_size(ui::font_px(10.0))
                                .text_color(ui::text_muted())
                                .child(b)
                        }))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.apply_completion(idx, window, cx);
                        }))
                })),
        )
        .into_any_element()
}

pub(super) fn permission_mode_label(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Manual => t("agentSession", "modeManual"),
        PermissionMode::AcceptEdits => t("agentSession", "modeAcceptEdits"),
        PermissionMode::Plan => t("agentSession", "modePlan"),
        PermissionMode::Auto => t("agentSession", "modeAuto"),
    }
}

pub(super) fn open_model_menu(
    view: &mut AgentSessionView,
    models: &[mt_app_core::agent_session::ModelOption],
    current_id: Option<&str>,
    pos: gpui::Point<gpui::Pixels>,
    window: &mut Window,
    cx: &mut Context<AgentSessionView>,
) {
    show_model_menu(view, models, current_id, pos, window, cx);
}

fn show_model_menu(
    view: &mut AgentSessionView,
    models: &[mt_app_core::agent_session::ModelOption],
    current_id: Option<&str>,
    pos: gpui::Point<gpui::Pixels>,
    window: &mut Window,
    cx: &mut Context<AgentSessionView>,
) {
    let weak = cx.entity().downgrade();
    let mut entries: Vec<MenuEntry> = Vec::new();
    if models.is_empty() {
        entries.push(MenuEntry::Item(
            MenuItem::new(t("agentSession", "noModelsYet")).disabled(true),
        ));
    } else {
        for m in models {
            let mid = m.id.clone();
            let selected = current_id.is_some_and(|c| c.eq_ignore_ascii_case(&m.id));
            let label = if selected {
                format!("✓ {}", m.label)
            } else {
                m.label.clone()
            };
            let weak_c = weak.clone();
            entries.push(MenuEntry::Item(
                MenuItem::new(label).on_click(move |_window, cx| {
                    let _ = weak_c.update(cx, |this, cx| this.select_model(mid.clone(), cx));
                }),
            ));
        }
    }
    let _ = view;
    menu::show(pos, entries, window, cx);
}

fn show_effort_menu(
    _view: &mut AgentSessionView,
    efforts: &[mt_app_core::agent_session::EffortOption],
    current_id: Option<&str>,
    pos: gpui::Point<gpui::Pixels>,
    window: &mut Window,
    cx: &mut Context<AgentSessionView>,
) {
    let weak = cx.entity().downgrade();
    let entries: Vec<MenuEntry> = efforts
        .iter()
        .map(|ef| {
            let eid = ef.id.clone();
            let selected = current_id.is_some_and(|c| c.eq_ignore_ascii_case(&ef.id));
            let label = if selected {
                format!("✓ {}", ef.label)
            } else {
                ef.label.clone()
            };
            let weak_c = weak.clone();
            MenuEntry::Item(MenuItem::new(label).on_click(move |_window, cx| {
                let _ = weak_c.update(cx, |this, cx| this.select_effort(eid.clone(), cx));
            }))
        })
        .collect();
    menu::show(pos, entries, window, cx);
}

fn show_mode_menu(
    _view: &mut AgentSessionView,
    current: PermissionMode,
    pos: gpui::Point<gpui::Pixels>,
    window: &mut Window,
    cx: &mut Context<AgentSessionView>,
) {
    let weak = cx.entity().downgrade();
    let entries: Vec<MenuEntry> = PermissionMode::all()
        .iter()
        .map(|&mode| {
            let label = if mode == current {
                format!("✓ {}", permission_mode_label(mode))
            } else {
                permission_mode_label(mode).to_string()
            };
            let weak_c = weak.clone();
            MenuEntry::Item(MenuItem::new(label).on_click(move |_window, cx| {
                let _ = weak_c.update(cx, |this, cx| this.select_permission_mode(mode, cx));
            }))
        })
        .collect();
    menu::show(pos, entries, window, cx);
}
