//! 设置面板的 ai-sessions(会话记录)页:勾选要读哪几家 AI CLI 的会话记录。
//!
//! 只管**扫描**:取消勾选的那家不再出现在 AI 历史面板(含 WSL / SSH 远程项目)、分支树、
//! 用量统计与手机端会话列表里,状态灯 / hook / 续接照旧(口径见 `mt_ai::scan_scope`)。
//! 勾选即生效 —— `AppStore::set_session_scan_enabled` 当场推给 mt-ai,历史 / 用量面板
//! 收到 `Config(SessionScan)` 自己重扫,这一页不碰任何会话目录。

use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};
use mt_ai::AgentKind;

use crate::i18n::t;
use crate::ui;

use super::SettingsView;
use super::widgets::page_root;

/// 这一页列出的几家:接了历史面板的(`AgentSpec::history`)。没有会话记录可读的
/// (opencode)停不停都一样,不列。
pub(super) fn listed_agents() -> impl Iterator<Item = AgentKind> {
    AgentKind::ALL.into_iter().filter(|k| k.spec().history)
}

/// 一行的副标题:停用这家会影响到哪几处(i18n key)。
fn covers_key(kind: AgentKind) -> &'static str {
    if mt_usage::has_usage_stats(kind) {
        "aiSessions.coversHistoryUsage"
    } else {
        "aiSessions.coversHistory"
    }
}

impl SettingsView {
    pub(super) fn render_sessions_page(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let scope = self.store.read(cx).session_scan_scope();

        let mut targets = ui::settings_card().p_0().flex().flex_col().child(
            div()
                .px(px(12.0))
                .pt(px(10.0))
                .pb(px(4.0))
                .text_size(ui::font_px(11.0))
                .text_color(ui::text_muted())
                .child(t("settings", "aiSessions.targetsLabel")),
        );
        for kind in listed_agents() {
            let checked = scope.scans(kind);
            let key = kind.key();
            targets = targets.child(
                div()
                    .id(SharedString::from(format!("session-scan-{key}")))
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .px(px(12.0))
                    .py(px(8.0))
                    .cursor_pointer()
                    .hover(|el| el.bg(ui::border_subtle()))
                    .child(ui::checkbox(
                        SharedString::from(format!("session-scan-check-{key}")),
                        checked,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(ui::font_px(13.0))
                                    .text_color(ui::text_primary())
                                    // 产品名不翻译(与 hook 页的注入目标同一来源)
                                    .child(kind.spec().label),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(ui::font_px(11.0))
                                    .text_color(ui::text_muted())
                                    .child(t("settings", covers_key(kind))),
                            ),
                    )
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        this.store.update(cx, |store, cx| {
                            store.set_session_scan_enabled(kind, !checked, cx)
                        });
                    })),
            );
        }

        let none_selected = !listed_agents().any(|k| scope.scans(k));
        page_root()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(ui::settings_section_title(t(
                        "settings",
                        "aiSessions.title",
                    )))
                    .child(targets)
                    .when(none_selected, |el| {
                        el.child(
                            div()
                                .flex()
                                .justify_center()
                                .text_size(ui::font_px(11.0))
                                .text_color(ui::color_warning())
                                .child(t("settings", "aiSessions.noneSelected")),
                        )
                    })
                    .child(ui::hint(t("settings", "aiSessions.footer"))),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 列出的恰好是有会话记录可读的几家(与 mt-ai 的本机来源表同集,由
    /// `sessions::sources` 的对账单测钉着);opencode 不在其中。
    #[test]
    fn 列出有会话记录的几家() {
        let listed: Vec<AgentKind> = listed_agents().collect();
        assert_eq!(
            listed,
            [
                AgentKind::Claude,
                AgentKind::Codex,
                AgentKind::Pi,
                AgentKind::Grok,
                AgentKind::Omp,
                AgentKind::Agy
            ]
        );
        assert!(!listed.contains(&AgentKind::OpenCode));
    }

    /// 副标题按「接没接用量统计」分两档(pi / omp 只有历史)。
    #[test]
    fn 副标题标出影响范围() {
        assert_eq!(
            covers_key(AgentKind::Claude),
            "aiSessions.coversHistoryUsage"
        );
        assert_eq!(covers_key(AgentKind::Agy), "aiSessions.coversHistoryUsage");
        assert_eq!(covers_key(AgentKind::Pi), "aiSessions.coversHistory");
        assert_eq!(covers_key(AgentKind::Omp), "aiSessions.coversHistory");
    }
}
