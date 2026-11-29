//! 设置面板的 extensions(按需扩展)页:远程 Git helper(阶段 A),阶段 B / C 的 SSH 工具与
//! 语法高亮扩展包进了清单就自动多出一行。四个服务器平台的 Git helper 合成一张卡片,
//! 用平台下拉切换([`SettingsView::render_git_helper_card`]);其余扩展一个一张。
//!
//! 状态表、下载与 toast 在 [`crate::extensions`];本页只画行、发起动作。阻塞的动作(删除 /
//! 导入 / 打开目录)一律丢后台,结果就地写进页内的提示条 —— 设置是弹窗,toast 在遮罩下看不见。

use gpui::{
    AnyElement, App, ClickEvent, Context, Hsla, InteractiveElement, IntoElement, ParentElement,
    PathPromptOptions, SharedString, StatefulInteractiveElement, Styled, div, point,
    prelude::FluentBuilder, px,
};
use gpui_component::input::Input;
use mt_extensions::{ComponentId, ComponentKind, ComponentStatus, ManifestState};

use crate::extensions::{self, ComponentRow, JobState, Origin};
use crate::i18n::{t, tr};
use crate::menu;
use crate::ui;

use super::SettingsView;
use super::widgets::{banner, page_root, section};

/// 页内提示条:导入结果 / 删除失败 / 打开目录失败。
#[derive(Clone, Debug)]
pub(super) struct ExtensionsNotice {
    pub text: String,
    pub error: bool,
}

impl SettingsView {
    pub(super) fn render_extensions_page(&mut self, cx: &mut Context<Self>) -> AnyElement {
        // 每次打开设置后第一次进这一页:后台重 stat 一遍(用户可能在外面动过扩展目录)
        if !self.ext_refreshed {
            self.ext_refreshed = true;
            cx.background_executor()
                .spawn(async { extensions::refresh_statuses() })
                .detach();
        }

        let mut components = section("extensions.componentsGroup")
            .child(ui::desc_text(t("settings", "extensions.intro")));
        let mut loaded = false;
        match extensions::manifest_state() {
            ManifestState::Missing => {
                components = components.child(banner(
                    t("settings", "extensions.noManifest").to_string(),
                    ui::color_warning(),
                ));
            }
            ManifestState::TooNew { schema } => {
                components = components.child(banner(
                    tr!("settings", "extensions.manifestTooNew", schema = schema),
                    ui::color_error(),
                ));
            }
            ManifestState::Invalid(detail) => {
                components = components.child(banner(
                    tr!("settings", "extensions.manifestInvalid", detail = detail),
                    ui::color_error(),
                ));
            }
            ManifestState::Loaded(manifest) => {
                loaded = true;
                let rows = extensions::rows();
                let downloadable: Vec<ComponentId> = rows
                    .iter()
                    .filter(|row| row.status == ComponentStatus::Missing && row.job.is_none())
                    .map(|row| row.component.id)
                    .collect();
                // 四个平台的 Git helper 合成一张卡片,画在清单里第一个 helper 的位置
                let mut helpers: Vec<ComponentRow> = rows
                    .iter()
                    .filter(|row| row.component.id.kind() == ComponentKind::GitHelper)
                    .cloned()
                    .collect();
                helpers.sort_by_key(|row| {
                    ComponentId::ALL
                        .iter()
                        .position(|id| *id == row.component.id)
                });
                let mut helper_drawn = false;
                for row in &rows {
                    if row.component.id.kind() == ComponentKind::GitHelper {
                        if !helper_drawn {
                            helper_drawn = true;
                            components =
                                components.child(self.render_git_helper_card(&helpers, cx));
                        }
                        continue;
                    }
                    components = components.child(self.render_extension_row(row, cx));
                }
                let busy = self.ext_busy;
                components = components.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(8.0))
                        .child(
                            ui::primary_button(
                                "ext-download-all",
                                t("settings", "extensions.downloadAll"),
                            )
                            .when(downloadable.is_empty(), |el| el.opacity(0.5))
                            .when(!downloadable.is_empty(), |el| {
                                el.on_click(cx.listener(move |this, _, _window, cx| {
                                    this.ext_notice = None;
                                    for id in &downloadable {
                                        drop(extensions::ensure(*id, Origin::User));
                                    }
                                    cx.notify();
                                }))
                            }),
                        )
                        .child(
                            ui::ghost_button(
                                "ext-import",
                                t("settings", "extensions.importOffline"),
                            )
                            .when(busy, |el| el.opacity(0.5))
                            .when(!busy, |el| {
                                el.on_click(
                                    cx.listener(|this, _, _window, cx| this.import_extensions(cx)),
                                )
                            }),
                        )
                        .child(
                            ui::ghost_button("ext-open-dir", t("settings", "extensions.openDir"))
                                .on_click(
                                    cx.listener(|this, _, _window, cx| {
                                        this.open_extensions_dir(cx)
                                    }),
                                ),
                        ),
                );
                if let Some(bundle) = &manifest.offline_bundle {
                    components = components.child(ui::hint(tr!(
                        "settings",
                        "extensions.offlineBundleHint",
                        name = bundle
                    )));
                }
            }
        }
        if let Some(notice) = self.ext_notice.clone() {
            components = components.child(banner(
                notice.text,
                if notice.error {
                    ui::color_error()
                } else {
                    ui::color_success()
                },
            ));
        }

        page_root()
            .child(components)
            .when(loaded, |el| el.child(self.render_extensions_source(cx)))
            .into_any_element()
    }

    /// 单个扩展一张卡片(SSH 工具 / 语法高亮扩展包)。
    fn render_extension_row(&self, row: &ComponentRow, cx: &mut Context<Self>) -> AnyElement {
        let title = div()
            .text_size(ui::font_px(13.0))
            .text_color(ui::text_primary())
            .child(extensions::component_name(row.component.id))
            .into_any_element();
        self.render_component_card(title, row, None, cx)
    }

    /// 四个服务器平台的远程 Git helper 合成一张卡片:标题旁一个平台下拉,大小 / 状态 /
    /// 下载删除按钮跟着所选平台走;所选之外还装了别的平台时,底下多一行列出已装的平台。
    fn render_git_helper_card(
        &self,
        helpers: &[ComponentRow],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ranked: Vec<(ComponentId, u8)> = helpers
            .iter()
            .map(|row| (row.component.id, helper_rank(row)))
            .collect();
        let row = &helpers[pick_helper(&ranked, self.ext_helper_pick)];
        let selected = row.component.id;
        let installed: Vec<ComponentId> = helpers
            .iter()
            .filter(|row| is_installed(row))
            .map(|row| row.component.id)
            .collect();
        let title = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .text_size(ui::font_px(13.0))
                    .text_color(ui::text_primary())
                    .child(t("settings", "extensions.gitHelperGroupName")),
            )
            .child(self.render_helper_dropdown(helpers, selected, cx))
            .into_any_element();
        self.render_component_card(title, row, installed_summary(&installed, selected), cx)
    }

    /// 平台下拉框(自绘,与用量面板 / 启动器的 shell 选择同款):菜单每项带勾选与状态副标题。
    fn render_helper_dropdown(
        &self,
        helpers: &[ComponentRow],
        selected: ComponentId,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let options: Vec<(ComponentId, String)> = helpers
            .iter()
            .map(|row| (row.component.id, short_status(row)))
            .collect();
        // 菜单贴着框底弹:量下这一帧的 bounds 供下一次点开用(刻意不 notify,同用量面板)
        let measure_entity = cx.entity();
        let measure = gpui::canvas(
            move |bounds: gpui::Bounds<gpui::Pixels>, _window, cx| {
                measure_entity.update(cx, |this: &mut SettingsView, _cx| {
                    this.ext_helper_anchor =
                        Some(point(bounds.origin.x, bounds.bottom() + px(4.0)));
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();
        let entity = cx.entity();
        div()
            .id("ext-helper-platform")
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.0))
            .px(px(8.0))
            .py(px(2.0))
            .rounded(px(4.0))
            .border_1()
            .border_color(ui::border_default())
            .bg(ui::bg_base())
            .text_size(ui::font_px(12.0))
            .text_color(ui::text_secondary())
            .cursor_pointer()
            .hover(|el| el.border_color(ui::accent()))
            .child(measure)
            .child(helper_label(selected))
            .child(div().text_color(ui::text_muted()).child("▾"))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                let entries = options
                    .iter()
                    .map(|(id, status)| {
                        let id = *id;
                        let entity = entity.clone();
                        let mark = if id == selected { "✓ " } else { "　" };
                        menu::MenuEntry::Item(
                            menu::MenuItem::new(format!("{mark}{}", helper_label(id)))
                                .detail(status.clone())
                                .on_click(move |_window, cx: &mut App| {
                                    entity.update(cx, |this, cx| {
                                        this.ext_helper_pick = Some(id);
                                        cx.notify();
                                    });
                                }),
                        )
                    })
                    .collect();
                let anchor = this.ext_helper_anchor.unwrap_or(event.position());
                menu::show(anchor, entries, window, cx);
            }))
    }

    /// 卡片骨架:标题(调用方给)+ 说明 + 大小 + 状态 +(可选)补充一行,右侧下载 / 删除。
    fn render_component_card(
        &self,
        title: AnyElement,
        row: &ComponentRow,
        extra: Option<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = row.component.id;
        // 在合并卡片上点了下载 / 删除就把平台钉住,免得状态一变卡片自己换到别的平台
        let pin_helper = id.kind() == ComponentKind::GitHelper;
        let (status_text, status_color) = row_status(row);
        let running = row.job.is_some();
        let installed = matches!(row.status, ComponentStatus::Installed(_));
        let missing = row.status == ComponentStatus::Missing;
        let busy = self.ext_busy;
        let download_label = if row.failure.is_some() {
            t("settings", "extensions.retry")
        } else {
            t("settings", "extensions.download")
        };

        ui::settings_card()
            .flex()
            .items_center()
            .gap(px(12.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(title)
                    .child(ui::desc_text(extensions::component_description(id)))
                    .child(ui::desc_text(tr!(
                        "settings",
                        "extensions.size",
                        download = extensions::format_size(row.component.size),
                        installed = extensions::format_size(row.component.unpacked_size())
                    )))
                    .child(
                        div()
                            .pt(px(2.0))
                            .text_size(ui::font_px(11.0))
                            .text_color(status_color)
                            .children(
                                status_text
                                    .split('\n')
                                    .map(|line| div().child(line.to_string()))
                                    .collect::<Vec<_>>(),
                            ),
                    )
                    .children(extra.map(ui::desc_text)),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .gap(px(6.0))
                    .when(missing && !running, |el| {
                        el.child(
                            ui::primary_button(
                                SharedString::from(format!("ext-download-{id}")),
                                download_label,
                            )
                            .on_click(cx.listener(
                                move |this, _, _window, cx| {
                                    this.ext_notice = None;
                                    if pin_helper {
                                        this.ext_helper_pick = Some(id);
                                    }
                                    drop(extensions::ensure(id, Origin::User));
                                    cx.notify();
                                },
                            )),
                        )
                    })
                    .when(installed && !running, |el| {
                        el.child(
                            ui::danger_button(
                                SharedString::from(format!("ext-delete-{id}")),
                                t("settings", "extensions.delete"),
                            )
                            .when(busy, |el| el.opacity(0.5))
                            .when(!busy, |el| {
                                el.on_click(cx.listener(move |this, _, _window, cx| {
                                    if pin_helper {
                                        this.ext_helper_pick = Some(id);
                                    }
                                    this.delete_extension(id, cx)
                                }))
                            }),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_extensions_source(&self, cx: &mut Context<Self>) -> AnyElement {
        let draft = self.txt_extensions_url.read(cx).value().to_string();
        let invalid = !draft.trim().is_empty() && !extensions::is_valid_template(&draft);
        let custom = self
            .store
            .read(cx)
            .config()
            .extensions_download_url
            .is_some();
        section("extensions.sourceGroup")
            .child(
                ui::settings_card()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(ui::font_px(13.0))
                            .text_color(ui::text_primary())
                            .child(t("settings", "extensions.sourceTitle")),
                    )
                    .child(ui::desc_text(t("settings", "extensions.sourceDesc")))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Input::new(&self.txt_extensions_url)),
                            )
                            .when(custom || !draft.trim().is_empty(), |el| {
                                el.child(
                                    ui::ghost_button(
                                        "ext-source-reset",
                                        t("settings", "extensions.sourceReset"),
                                    )
                                    .flex_none()
                                    .on_click(cx.listener(
                                        |this, _, window, cx| {
                                            this.txt_extensions_url.update(cx, |state, cx| {
                                                state.set_value("", window, cx)
                                            });
                                            this.store.update(cx, |store, cx| {
                                                store.set_extensions_download_url(None, cx)
                                            });
                                            cx.notify();
                                        },
                                    )),
                                )
                            }),
                    ),
            )
            .when(invalid, |el| {
                el.child(banner(
                    t("settings", "extensions.sourceInvalid").to_string(),
                    ui::color_error(),
                ))
            })
            .into_any_element()
    }

    fn delete_extension(&mut self, id: ComponentId, cx: &mut Context<Self>) {
        if self.ext_busy {
            return;
        }
        self.ext_busy = true;
        self.ext_notice = None;
        cx.notify();
        self._ext_job = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { extensions::remove(id) })
                .await;
            let _ = this.update(cx, |this: &mut SettingsView, cx| {
                this.ext_busy = false;
                if let Err(error) = result {
                    this.ext_notice = Some(ExtensionsNotice {
                        text: format!(
                            "{}: {}",
                            extensions::component_name(id),
                            extensions::describe(&error)
                        ),
                        error: true,
                    });
                }
                cx.notify();
            });
        }));
    }

    fn import_extensions(&mut self, cx: &mut Context<Self>) {
        // gpui 的选择框没有扩展名过滤,选错文件由导入自己报错
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(t("settings", "extensions.importDialogTitle").into()),
        });
        self._ext_job = Some(cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |this: &mut SettingsView, cx| {
                this.ext_busy = true;
                this.ext_notice = None;
                cx.notify();
            });
            let result = cx
                .background_executor()
                .spawn(async move { extensions::import_offline(&path) })
                .await;
            let _ = this.update(cx, |this: &mut SettingsView, cx| {
                this.ext_busy = false;
                this.ext_notice = Some(import_notice(result));
                cx.notify();
            });
        }));
    }

    fn open_extensions_dir(&mut self, cx: &mut Context<Self>) {
        let Some(root) = extensions::extensions()
            .root()
            .map(|root| root.to_path_buf())
        else {
            self.ext_notice = Some(ExtensionsNotice {
                text: t("settings", "extensions.errNoRoot").to_string(),
                error: true,
            });
            cx.notify();
            return;
        };
        // 建目录 + 起文件管理器都是阻塞 IO,丢后台;失败写进页内提示条
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    std::fs::create_dir_all(&root)?;
                    crate::fs_ops::reveal_in_file_manager(&root)
                })
                .await;
            if let Err(error) = result {
                tracing::warn!("[settings] 打开扩展目录失败: {error}");
                let _ = this.update(cx, |this: &mut SettingsView, cx| {
                    this.ext_notice = Some(ExtensionsNotice {
                        text: format!("{}: {error}", t("settings", "extensions.errIo")),
                        error: true,
                    });
                    cx.notify();
                });
            }
        })
        .detach();
    }
}

/// 一行的状态文案与颜色(卡片状态行)。
fn row_status(row: &ComponentRow) -> (String, Hsla) {
    match (&row.job, &row.failure, &row.status) {
        (Some(JobState::Verifying), _, _) => (
            t("settings", "extensions.statusVerifying").to_string(),
            ui::color_info(),
        ),
        (Some(job), _, _) => (
            tr!(
                "settings",
                "extensions.statusDownloading",
                percent = job.percent()
            ),
            ui::color_info(),
        ),
        (None, _, ComponentStatus::Installed(_)) => (
            t("settings", "extensions.statusInstalled").to_string(),
            ui::color_success(),
        ),
        (None, _, ComponentStatus::Bundled) => (
            t("settings", "extensions.statusBundled").to_string(),
            ui::color_success(),
        ),
        (None, Some(error), ComponentStatus::Missing) => (
            tr!(
                "settings",
                "extensions.statusFailed",
                reason = extensions::describe(error)
            ),
            ui::color_error(),
        ),
        (None, None, ComponentStatus::Missing) => (
            t("settings", "extensions.statusMissing").to_string(),
            ui::text_muted(),
        ),
    }
}

/// 平台下拉菜单项的副标题:状态一个短语(失败原因太长,只在卡片上展开)。
fn short_status(row: &ComponentRow) -> String {
    if row.job.is_none() && row.failure.is_some() && row.status == ComponentStatus::Missing {
        return t("settings", "extensions.statusFailedShort").to_string();
    }
    row_status(row).0
}

fn is_installed(row: &ComponentRow) -> bool {
    matches!(
        row.status,
        ComponentStatus::Installed(_) | ComponentStatus::Bundled
    )
}

/// 自动挑平台时的优先级(小的先):正在下载 / 校验 > 下载失败 > 已安装 > 未安装。
fn helper_rank(row: &ComponentRow) -> u8 {
    if row.job.is_some() {
        0
    } else if is_installed(row) {
        2
    } else if row.failure.is_some() {
        1
    } else {
        3
    }
}

/// 合并卡片显示哪个平台(`ranked` 里的下标;`ranked` 非空)。用户选过且还在清单里 → 那个;
/// 否则取优先级最高的([`helper_rank`]),同级里 Linux x86_64 优先,再按列表顺序 ——
/// 打开设置先看到有动静 / 装了的那个,一个都没装时落在最常见的服务器平台上。
fn pick_helper(ranked: &[(ComponentId, u8)], chosen: Option<ComponentId>) -> usize {
    if let Some(index) = chosen.and_then(|chosen| ranked.iter().position(|(id, _)| *id == chosen)) {
        return index;
    }
    ranked
        .iter()
        .enumerate()
        .min_by_key(|(_, (id, rank))| (*rank, *id != ComponentId::GitHelperLinuxX86_64))
        .map(|(index, _)| index)
        .unwrap_or(0)
}

/// helper 的平台显示名。
fn helper_label(id: ComponentId) -> &'static str {
    extensions::platform_label(id.helper_target().unwrap_or_default())
}

/// 「已安装的平台:…」那一行:一个都没装,或装的恰好只有当前所选(状态行已经说了)时不出。
fn installed_summary(installed: &[ComponentId], selected: ComponentId) -> Option<String> {
    if installed.is_empty() || installed == [selected] {
        return None;
    }
    let platforms = installed
        .iter()
        .map(|id| helper_label(*id))
        .collect::<Vec<_>>()
        .join(" / ");
    Some(tr!(
        "settings",
        "extensions.gitHelperInstalled",
        platforms = platforms
    ))
}

/// 导入结果 → 页内提示条(纯函数,可测)。
fn import_notice(
    result: Result<mt_extensions::ImportReport, mt_extensions::ExtensionError>,
) -> ExtensionsNotice {
    let report = match result {
        Ok(report) => report,
        Err(error) => {
            return ExtensionsNotice {
                text: extensions::describe_extension_error(&error),
                error: true,
            };
        }
    };
    let mut lines = Vec::new();
    if report.installed.is_empty() && report.failed.is_empty() {
        lines.push(t("settings", "extensions.importNothing").to_string());
    }
    if !report.installed.is_empty() {
        lines.push(tr!(
            "settings",
            "extensions.importDone",
            count = report.installed.len()
        ));
    }
    if report.skipped > 0 {
        lines.push(tr!(
            "settings",
            "extensions.importSkipped",
            count = report.skipped
        ));
    }
    for (id, error) in &report.failed {
        lines.push(tr!(
            "settings",
            "extensions.importFailedItem",
            name = extensions::component_name(*id),
            reason = extensions::describe_extension_error(error)
        ));
    }
    ExtensionsNotice {
        text: lines.join("\n"),
        error: !report.failed.is_empty() || report.installed.is_empty(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_extensions::{ExtensionError, ImportReport};

    #[test]
    fn 导入结果的提示条() {
        let ok = import_notice(Ok(ImportReport {
            installed: vec![ComponentId::GitHelperLinuxX86_64],
            skipped: 2,
            failed: vec![],
        }));
        assert!(!ok.error);
        assert_eq!(ok.text.lines().count(), 2);

        let nothing = import_notice(Ok(ImportReport::default()));
        assert!(nothing.error, "一个都没装上要标红");
        assert_eq!(nothing.text.lines().count(), 1);

        let partial = import_notice(Ok(ImportReport {
            installed: vec![ComponentId::GitHelperLinuxX86_64],
            skipped: 0,
            failed: vec![(
                ComponentId::GitHelperLinuxAarch64,
                ExtensionError::Integrity("sha256 mismatch".into()),
            )],
        }));
        assert!(partial.error);
        assert!(partial.text.contains("sha256 mismatch"));

        let failed = import_notice(Err(ExtensionError::NoManifest));
        assert!(failed.error);
    }

    const X64: ComponentId = ComponentId::GitHelperLinuxX86_64;
    const ARM: ComponentId = ComponentId::GitHelperLinuxAarch64;
    const MAC: ComponentId = ComponentId::GitHelperMacosX86_64;

    #[test]
    fn 合并卡片自动挑平台() {
        // 一个都没装、没动静:落在 Linux x86_64,哪怕它不在第一个
        assert_eq!(pick_helper(&[(ARM, 3), (X64, 3), (MAC, 3)], None), 1);
        // 装了的优先于没装的
        assert_eq!(pick_helper(&[(X64, 3), (MAC, 2)], None), 1);
        // 下载失败优先于已安装(要让人看到原因)
        assert_eq!(pick_helper(&[(X64, 2), (ARM, 1)], None), 1);
        // 正在下载的最优先
        assert_eq!(pick_helper(&[(X64, 1), (ARM, 2), (MAC, 0)], None), 2);
        // 同级里先 x86_64,再按列表顺序
        assert_eq!(pick_helper(&[(ARM, 2), (MAC, 2), (X64, 2)], None), 2);
        assert_eq!(pick_helper(&[(ARM, 2), (MAC, 2)], None), 0);
    }

    #[test]
    fn 合并卡片尊重用户选的平台() {
        assert_eq!(pick_helper(&[(X64, 0), (ARM, 3)], Some(ARM)), 1);
        // 选的那个不在清单里了:退回自动规则
        assert_eq!(pick_helper(&[(X64, 3), (ARM, 2)], Some(MAC)), 1);
    }

    #[test]
    fn 已安装平台那一行() {
        assert_eq!(installed_summary(&[], X64), None, "一个没装不出");
        assert_eq!(
            installed_summary(&[X64], X64),
            None,
            "只装了所选的,状态行已说明"
        );
        let other = installed_summary(&[MAC], X64).expect("装了别的平台要列出来");
        assert!(other.contains(helper_label(MAC)));
        let both = installed_summary(&[X64, MAC], X64).expect("所选之外还有别的");
        assert!(both.contains(helper_label(X64)) && both.contains(helper_label(MAC)));
    }
}
