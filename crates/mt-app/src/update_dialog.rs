//! 「发现新版本」弹窗:边条那颗更新按钮(或后台下载完成 toast)点开的。
//!
//! 标题带新版本号,正文是发布时间 + 发布说明(release 的 `body`)+ 在线更新下载/校验/安装状态,
//! 底部按当前阶段动态切换按钮:
//! - `Idle`(有匹配本平台的安装包):「忽略此版本 / 前往 GitHub / 稍后 / 下载更新」;
//! - `Idle`(无匹配安装包,例如仅发了部分平台):降级为「忽略此版本 / 稍后 / 前往下载」;
//! - `FetchingChecksum` / `Downloading` / `Verifying`:「取消下载 / 后台下载」(收弹窗不中断);
//! - `Ready`:「稍后 / 打开所在文件夹 / 重启并更新(或运行安装程序 / 打开安装包)」;
//! - `Failed`:「忽略此版本 / 前往 GitHub / 稍后 / 重试下载」。
//!
//! # 发布说明怎么画
//!
//! 与 AI 会话正文同一套:`TextView::markdown`(可选中复制),先过
//! [`crate::file_viewer::sanitize_session_markdown`]。正文来自网络,图片一律退成 alt 文字、
//! 裸 HTML 变成可见的惰性文本 —— 打开弹窗不会发出任何后台请求(会话正文同一条红线);
//! 链接保留,点了用系统浏览器开(`TextView` 的默认行为)。超高时在正文区里滚。

use gpui::{
    AnyElement, App, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::ActiveTheme as _;
use gpui_component::button::ButtonVariants as _;
use gpui_component::dialog::DialogFooter;
use gpui_component::text::{TextView, TextViewStyle};

use crate::extensions::format_size;
use crate::i18n::{t, tr};
use crate::prompt::{close_guarded, footer_button, is_open, kind, open_guarded};
use crate::store::AppStore;
use crate::ui;
use crate::update_check::{ReleaseInfo, format_published_at};
use crate::updater::{self, UpdateStage};

/// 弹窗宽度(与 Git 的「内容多的弹窗」同档,见 `git_ui::DIALOG_W_LG`)。
const DIALOG_W: f32 = 560.0;
/// 整块弹窗的舒适高度上限;正文区按视口钳制(见 [`ui::clamp_dialog_body_height`])。
const DIALOG_MAX_H: f32 = 640.0;
/// 正文之外的固定占用(Idle 态):标题行 + 发布时间 + 底部提示 + 按钮行 + 内边距。
const DIALOG_CHROME_IDLE: f32 = 196.0;
/// 有下载进度条 / 就绪 / 失败横幅时的固定占用。
const DIALOG_CHROME_ACTIVE: f32 = 264.0;

/// 打开「发现新版本」弹窗。同种类只开一个(连点按钮不叠开)。
pub fn open(release: &ReleaseInfo, window: &mut Window, cx: &mut App) {
    // 已经开着就不再清洗一遍正文(守卫本身在 `open_guarded` 里)
    if is_open(kind::UPDATE_NOTES) {
        return;
    }
    let notes: SharedString =
        crate::file_viewer::sanitize_session_markdown(release.body.trim()).into();
    let title = tr!(
        "app",
        "update.dialogTitle",
        version = release.version.as_str()
    );
    let published = tr!(
        "settings",
        "about.publishedAt",
        date = format_published_at(&release.published_at)
    );
    // 正文的 element id 带版本号:换了版本不复用上一份的解析缓存
    let notes_id = SharedString::from(format!("update-notes-{}", release.version));
    let release_owned = release.clone();
    let matched_asset = updater::match_asset(release);
    let store = AppStore::global(cx);

    open_guarded(kind::UPDATE_NOTES, window, cx, move |dialog, window, cx| {
        let stage = updater::stage_for(&release_owned.version);
        let viewport = window.viewport_size();
        let chrome = if matches!(stage, UpdateStage::Idle) {
            DIALOG_CHROME_IDLE
        } else {
            DIALOG_CHROME_ACTIVE
        };
        let body_h = ui::clamp_dialog_body_height(px(DIALOG_MAX_H), viewport, 0.8, px(chrome));
        let status_block = render_update_status(&stage);
        let footer = build_footer(&release_owned, matched_asset.as_ref(), &stage, &store);
        let is_pre = release_owned.is_prerelease();

        dialog
            .title(title.clone())
            .w(ui::clamp_dialog_width(px(DIALOG_W), viewport))
            .overlay_closable(true)
            .footer(footer)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(ui::hint(published.clone()))
                            .when(is_pre, |el| el.child(prerelease_badge())),
                    )
                    .child(
                        div()
                            .id("update-notes-scroll")
                            .max_h(body_h)
                            .overflow_y_scroll()
                            .px(px(12.0))
                            .py(px(10.0))
                            .rounded(px(6.0))
                            .bg(ui::bg_base())
                            .border_1()
                            .border_color(ui::border_subtle())
                            .text_size(ui::font_px(13.0))
                            .text_color(ui::text_secondary())
                            .child(if notes.is_empty() {
                                div()
                                    .text_color(ui::text_muted())
                                    .child(t("app", "update.noNotes"))
                                    .into_any_element()
                            } else {
                                TextView::markdown(notes_id.clone(), notes.clone())
                                    .style(notes_style(cx))
                                    .selectable(true)
                                    .into_any_element()
                            }),
                    )
                    .when_some(status_block, |el, block| el.child(block))
                    .child(ui::hint(if matches!(stage, UpdateStage::Failed(_)) {
                        t("app", "update.mirrorHint")
                    } else {
                        t("app", "update.ignoreHint")
                    })),
            )
    });
}

fn build_footer(
    release: &ReleaseInfo,
    matched_asset: Option<&crate::update_check::ReleaseAsset>,
    stage: &UpdateStage,
    store: &gpui::Entity<AppStore>,
) -> DialogFooter {
    let url = release.url.clone();
    let version = release.version.clone();

    match stage {
        UpdateStage::Idle => {
            let store = store.clone();
            let ignore_ver = version.clone();
            let mut footer = DialogFooter::new().child(
                footer_button("update-ignore", t("app", "update.ignore")).on_click(
                    move |_, window, cx| {
                        let ignore_ver = ignore_ver.clone();
                        store.update(cx, |store, cx| {
                            store.set_ignored_update_version(Some(ignore_ver), cx)
                        });
                        close_guarded(kind::UPDATE_NOTES, window, cx);
                    },
                ),
            );
            if let Some(asset) = matched_asset {
                let github_url = url.clone();
                let dl_release = release.clone();
                let dl_label = tr!(
                    "app",
                    "update.downloadWithSize",
                    size = format_size(asset.size)
                );
                footer = footer
                    .child(
                        footer_button("update-github", t("app", "update.downloadFromGitHub"))
                            .on_click(move |_, _window, cx| {
                                cx.open_url(&github_url);
                            }),
                    )
                    .child(
                        footer_button("update-later", t("app", "update.later")).on_click(
                            |_, window, cx| {
                                close_guarded(kind::UPDATE_NOTES, window, cx);
                            },
                        ),
                    )
                    .child(
                        footer_button("update-download-now", dl_label)
                            .primary()
                            .on_click(move |_, _window, _cx| {
                                updater::start_download(dl_release.clone());
                            }),
                    );
            } else {
                footer = footer
                    .child(
                        footer_button("update-later", t("app", "update.later")).on_click(
                            |_, window, cx| {
                                close_guarded(kind::UPDATE_NOTES, window, cx);
                            },
                        ),
                    )
                    .child(
                        footer_button("update-download", t("app", "update.download"))
                            .primary()
                            .on_click(move |_, window, cx| {
                                cx.open_url(&url);
                                close_guarded(kind::UPDATE_NOTES, window, cx);
                            }),
                    );
            }
            footer
        }
        UpdateStage::FetchingChecksum
        | UpdateStage::Downloading { .. }
        | UpdateStage::Verifying => DialogFooter::new()
            .child(
                footer_button("update-cancel-download", t("app", "update.cancelDownload"))
                    .on_click(|_, _window, _cx| {
                        updater::cancel_download();
                    }),
            )
            .child(
                footer_button("update-background", t("app", "update.hideInBackground"))
                    .primary()
                    .on_click(|_, window, cx| {
                        close_guarded(kind::UPDATE_NOTES, window, cx);
                    }),
            ),
        UpdateStage::Ready { mode, .. } => {
            let reveal_ver = version.clone();
            let install_ver = version.clone();
            let action_label = updater::ready_action_label(*mode);
            DialogFooter::new()
                .child(
                    footer_button("update-later", t("app", "update.later")).on_click(
                        |_, window, cx| {
                            close_guarded(kind::UPDATE_NOTES, window, cx);
                        },
                    ),
                )
                .child(
                    footer_button("update-open-folder", t("app", "update.openFolder")).on_click(
                        move |_, _window, cx| {
                            updater::reveal_downloaded(&reveal_ver, cx);
                        },
                    ),
                )
                .child(
                    footer_button("update-install-ready", action_label)
                        .primary()
                        .on_click(move |_, window, cx| {
                            updater::install_ready(&install_ver, window, cx);
                        }),
                )
        }
        UpdateStage::Failed(_) => {
            let store = store.clone();
            let ignore_ver = version.clone();
            let github_url = url.clone();
            let retry_release = release.clone();
            DialogFooter::new()
                .child(
                    footer_button("update-ignore", t("app", "update.ignore")).on_click(
                        move |_, window, cx| {
                            let ignore_ver = ignore_ver.clone();
                            store.update(cx, |store, cx| {
                                store.set_ignored_update_version(Some(ignore_ver), cx)
                            });
                            close_guarded(kind::UPDATE_NOTES, window, cx);
                        },
                    ),
                )
                .child(
                    footer_button("update-github", t("app", "update.downloadFromGitHub")).on_click(
                        move |_, _window, cx| {
                            cx.open_url(&github_url);
                        },
                    ),
                )
                .child(
                    footer_button("update-later", t("app", "update.later")).on_click(
                        |_, window, cx| {
                            close_guarded(kind::UPDATE_NOTES, window, cx);
                        },
                    ),
                )
                .child(
                    footer_button("update-retry", t("app", "update.retryDownload"))
                        .primary()
                        .on_click(move |_, _window, _cx| {
                            updater::start_download(retry_release.clone());
                        }),
                )
        }
    }
}

/// 预览版小标记:设置 →「关于」页与「发现新版本」弹窗共用。
pub(crate) fn prerelease_badge() -> gpui::Div {
    div()
        .flex_none()
        .px(px(6.0))
        .py(px(1.0))
        .rounded(px(3.0))
        .bg(ui::with_alpha(ui::color_warning(), 0.14))
        .text_size(ui::font_px(11.0))
        .text_color(ui::color_warning())
        .child(t("settings", "about.prereleaseBadge"))
}

/// 渲染在线更新的状态区(进度条 / 就绪绿条 / 失败红条),弹窗与设置 →「关于」页共用。
/// `Idle` 时返回 `None`。
pub(crate) fn render_update_status(stage: &UpdateStage) -> Option<AnyElement> {
    match stage {
        UpdateStage::Idle => None,
        UpdateStage::FetchingChecksum => Some(
            status_box(ui::color_info())
                .child(
                    div()
                        .text_size(ui::font_px(12.0))
                        .text_color(ui::text_secondary())
                        .child(t("app", "update.fetchingChecksum")),
                )
                .child(progress_bar(0.05))
                .into_any_element(),
        ),
        UpdateStage::Downloading { received, total } => {
            let percent = stage.percent();
            let ratio = if *total > 0 {
                (*received as f32 / *total as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let label = tr!(
                "app",
                "update.downloading",
                percent = percent,
                received = format_size(*received),
                total = format_size(*total)
            );
            Some(
                status_box(ui::accent())
                    .child(
                        div()
                            .text_size(ui::font_px(12.0))
                            .text_color(ui::text_primary())
                            .child(label),
                    )
                    .child(progress_bar(ratio))
                    .into_any_element(),
            )
        }
        UpdateStage::Verifying => Some(
            status_box(ui::accent())
                .child(
                    div()
                        .text_size(ui::font_px(12.0))
                        .text_color(ui::text_primary())
                        .child(t("app", "update.verifying")),
                )
                .child(progress_bar(1.0))
                .into_any_element(),
        ),
        UpdateStage::Ready { mode, .. } => Some(
            status_box(ui::color_success())
                .child(
                    div()
                        .text_size(ui::font_px(12.0))
                        .text_color(ui::color_success())
                        .child(updater::ready_hint(*mode)),
                )
                .into_any_element(),
        ),
        UpdateStage::Failed(error) => {
            let text = tr!(
                "app",
                "update.failedHint",
                reason = updater::describe_error(error)
            );
            Some(
                status_box(ui::color_error())
                    .child(
                        div()
                            .text_size(ui::font_px(12.0))
                            .text_color(ui::color_error())
                            .child(text),
                    )
                    .into_any_element(),
            )
        }
    }
}

fn status_box(border_color: gpui::Hsla) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .px(px(12.0))
        .py(px(10.0))
        .rounded(px(6.0))
        .bg(ui::bg_base())
        .border_1()
        .border_color(border_color)
}

fn progress_bar(ratio: f32) -> gpui::Div {
    let clamped = ratio.clamp(0.0, 1.0);
    div()
        .w_full()
        .h(px(4.0))
        .rounded(px(2.0))
        .overflow_hidden()
        .bg(ui::border_subtle())
        .child(div().h_full().w(gpui::relative(clamped)).bg(ui::accent()))
}

/// 发布说明的排版:按 13px 正文定基准,标题只比正文略大(发布说明里常有一串 `##` 小节,
/// 按文档视图的比例放大会显得很吵)。设置 →「关于」页查到新版时那段说明也用它。
pub(crate) fn notes_style(cx: &App) -> TextViewStyle {
    let mut code_block = gpui::StyleRefinement::default();
    {
        let text = &mut code_block.text;
        text.font_size = Some(ui::font_px(12.0).into());
        text.line_height = Some(gpui::relative(1.5));
    }
    TextViewStyle {
        highlight_theme: cx.theme().highlight_theme.clone(),
        is_dark: cx.theme().mode.is_dark(),
        heading_base_font_size: ui::font_px(13.0),
        paragraph_gap: gpui::rems(0.6),
        code_block,
        // 行内 code 与会话正文 / md 预览同一口径(accent 字 + elevated 底)
        inline_code: gpui::HighlightStyle {
            color: Some(ui::accent()),
            background_color: Some(ui::bg_elevated()),
            ..Default::default()
        },
        ..Default::default()
    }
    .heading_font_size(|level, base| match level {
        1 => base * 1.3,
        2 => base * 1.15,
        _ => base,
    })
}
