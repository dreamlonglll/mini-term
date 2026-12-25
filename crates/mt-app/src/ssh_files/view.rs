//! 文件面板的画面与键鼠。
//!
//! 单击选中(Ctrl 加减、Shift 连选),双击 / 回车进目录或预览,退格回上一级,F5 刷新,Esc 丢下正等着
//! 的。本机文件拖进来就传到当前目录:资源管理器拖的和文件树里拖的都收。
//!
//! 等服务器的提示各归各处,互不遮挡:换目录 / 预览在发起它的那一行或那颗按钮上转圈,话写在最下面
//! 一行;传输另有一条,在它上面展开。

use std::time::Instant;

use gpui::{
    AnyElement, App, Context, Div, DragMoveEvent, ExternalPaths, Focusable,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    ParentElement as _, Pixels, Point, Render, ScrollStrategy, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, canvas, div, prelude::FluentBuilder as _,
    px, relative, uniform_list,
};
use gpui_component::Sizable as _;
use gpui_component::input::Input;
use mt_remote::{RemoteFileEntry, RemoteFileKind};
use mt_ui::icons::FileIcon;
use mt_ui::tooltip::TooltipExt as _;
use mt_ui::wave::WaveExt as _;

use super::browse::{Origin, Page};
use super::selection::Selection;
use super::transfer::Stage;
use super::{SshFilesEvent, SshFilesPanel};
use crate::dnd::DragFilePath;
use crate::extensions::format_size;
use crate::git::history::format_absolute_time;
use crate::git::ui::{self as git_ui, busy_icon_button, icon_button};
use crate::i18n::{t, tr};
use crate::menu::{self, MenuItem};
use crate::motion_kit::{PushAxis, push_pair};
use crate::store::AppStore;
use crate::ui;

const ROW_HEIGHT: f32 = 24.0;
/// 面板宽到这个数才摆得下「修改时间」一列;窄的时候看悬停提示。
const MTIME_MIN_WIDTH: f32 = 440.0;

impl Focusable for SshFilesPanel {
    fn focus_handle(&self, _: &App) -> gpui::FocusHandle {
        self.focus.clone()
    }
}

impl SshFilesPanel {
    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // 路径框里打字不归列表管
        if !self.focus.is_focused(window) {
            return;
        }
        let modifiers = event.keystroke.modifiers;
        let secondary = modifiers.secondary(cx);
        if (modifiers.modified() && !modifiers.shift && !secondary) || modifiers.alt {
            return;
        }
        match event.keystroke.key.as_str() {
            "up" | "down" if !secondary => {
                let down = event.keystroke.key == "down";
                if let Some(page) = &mut self.page {
                    let len = page.listing.entries.len();
                    page.selection.step(down, modifiers.shift, len);
                    if let Some(row) = page.selection.cursor() {
                        page.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
                    }
                }
                cx.notify();
            }
            "a" if secondary && !modifiers.shift => {
                if let Some(page) = &mut self.page {
                    page.selection = Selection::all(page.listing.entries.len());
                }
                cx.notify();
            }
            "c" if secondary && !modifiers.shift => self.copy_selected_paths(cx),
            "enter" if !modifiers.modified() => {
                let row = self.page.as_ref().and_then(|page| page.selection.cursor());
                if let Some(row) = row {
                    self.activate(row, false, window, cx);
                }
            }
            "backspace" if !modifiers.modified() => self.open_parent(false, window, cx),
            "f5" if !modifiers.modified() => self.refresh(window, cx),
            "escape" if !modifiers.modified() => {
                if !self.stop_waiting(cx) {
                    return;
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// 本机文件拖过面板:在面板里、又收得下才亮提示。
    fn note_drop_over(&mut self, inside: bool, cx: &mut Context<Self>) {
        let over = inside && self.page.is_some();
        if self.drop_over != over {
            self.drop_over = over;
            cx.notify();
        }
    }

    fn drop_paths(
        &mut self,
        paths: Vec<std::path::PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drop_over = false;
        cx.notify();
        let Some(target) = self.current_dir() else {
            return;
        };
        // 资源管理器的拖放跑在 COM 回调里,在那里 panic 会直接 abort:出了这次派发再动手
        let this = cx.entity();
        window.defer(cx, move |window, cx| {
            this.update(cx, |this, cx| this.upload(target, paths, window, cx));
        });
    }

    // ─── 右键菜单 ─────────────────────────────────────────────

    fn show_menu(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let entries = self.entries();
        let rows: Vec<usize> = self
            .page
            .iter()
            .flat_map(|page| page.selection.rows())
            .collect();
        let picked: Vec<&RemoteFileEntry> =
            rows.iter().filter_map(|row| entries.get(*row)).collect();
        let mut items = Vec::new();
        if let ([only], [row]) = (picked.as_slice(), rows.as_slice()) {
            let row = *row;
            let label = match only.kind {
                RemoteFileKind::Directory => t("sshFiles", "open"),
                RemoteFileKind::File | RemoteFileKind::Other => t("sshFiles", "preview"),
            };
            let this = cx.entity();
            items.push(
                MenuItem::new(label)
                    .disabled(only.kind == RemoteFileKind::Other)
                    .on_click(move |window, cx| {
                        this.update(cx, |this, cx| this.activate(row, true, window, cx));
                    })
                    .into(),
            );
        }
        if !picked.is_empty() {
            let this = cx.entity();
            items.push(
                MenuItem::new(t("fileTree", "menu.download"))
                    .disabled(picked.iter().all(|e| e.kind == RemoteFileKind::Other))
                    .on_click(move |window, cx| {
                        this.update(cx, |this, cx| this.download_selected(window, cx));
                    })
                    .into(),
            );
            let this = cx.entity();
            items.push(menu::item(t("terminal", "copyPath"), move |_, cx| {
                this.update(cx, |this, cx| this.copy_selected_paths(cx));
            }));
            items.push(menu::separator());
        }
        items.extend(self.upload_items(self.page.is_some(), cx));
        items.push(menu::separator());
        let this = cx.entity();
        items.push(menu::item(t("sshFiles", "refresh"), move |window, cx| {
            this.update(cx, |this, cx| this.refresh(window, cx));
        }));
        menu::show(position, items, window, cx);
    }

    fn upload_items(&self, enabled: bool, cx: &mut Context<Self>) -> Vec<menu::MenuEntry> {
        [("menu.uploadFiles", false), ("menu.uploadFolder", true)]
            .into_iter()
            .map(|(key, directories)| {
                let this = cx.entity();
                MenuItem::new(t("fileTree", key))
                    .disabled(!enabled)
                    .on_click(move |window, cx| {
                        this.update(cx, |this, cx| this.choose_upload(directories, window, cx));
                    })
                    .into()
            })
            .collect()
    }

    // ─── 画面 ─────────────────────────────────────────────────

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let conn = self.files.connection();
        let name = conn.name.trim();
        let name = if name.is_empty() { &conn.host } else { name };
        let refreshing = self.waiting_at(Origin::Refresh);
        div()
            .flex_none()
            .h(px(ui::PANEL_HEADER_H))
            .pl(px(10.0))
            .pr(px(4.0))
            .flex()
            .items_center()
            .gap(px(2.0))
            .border_b_1()
            .border_color(ui::border_subtle())
            .child(
                div()
                    .id("ssh-files-title")
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .text_size(ui::font_px(12.0))
                    .text_color(ui::text_primary())
                    .tip(mt_remote::terminal_target(conn))
                    .child(name.to_string()),
            )
            .child(
                icon_button(
                    "ssh-files-upload",
                    git_ui::ICON_PUSH,
                    t("sshFiles", "upload"),
                    self.page.is_some(),
                )
                .debug_selector(|| "ssh-files-upload".into())
                .when(self.page.is_some(), |el| {
                    el.on_click(cx.listener(|this, event: &gpui::ClickEvent, window, cx| {
                        let items = this.upload_items(true, cx);
                        menu::show(event.position(), items, window, cx);
                    }))
                }),
            )
            .child(
                busy_icon_button(
                    "ssh-files-refresh",
                    git_ui::ICON_REFRESH,
                    t("sshFiles", "refresh"),
                    refreshing,
                    false,
                )
                .when(!refreshing, |el| {
                    el.on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx)))
                }),
            )
            .child(
                icon_button(
                    "ssh-files-close",
                    git_ui::ICON_CLOSE,
                    t("sshFiles", "closeTip"),
                    true,
                )
                .debug_selector(|| "ssh-files-close".into())
                .on_click(cx.listener(|_, _, _, cx| cx.emit(SshFilesEvent::Close))),
            )
    }

    fn render_path_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let has_parent = self
            .page
            .as_ref()
            .is_some_and(|page| page.listing.parent.is_some());
        let going_up = self.waiting_at(Origin::Up);
        let can_go_up = has_parent && !going_up;
        div()
            .flex_none()
            .px(px(6.0))
            .py(px(4.0))
            .flex()
            .items_center()
            .gap(px(4.0))
            .border_b_1()
            .border_color(ui::border_subtle())
            .child(
                busy_icon_button(
                    "ssh-files-up",
                    git_ui::ICON_ARROW_UP,
                    t("sshFiles", "up"),
                    going_up,
                    !has_parent,
                )
                .debug_selector(|| "ssh-files-up".into())
                .when(can_go_up, |el| {
                    el.on_click(
                        cx.listener(|this, _, window, cx| this.open_parent(true, window, cx)),
                    )
                }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    // 输入框自己不吃 Esc:放弃改了一半的路径,回到列表
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        if event.keystroke.key == "escape" {
                            cx.stop_propagation();
                            let path = this.current_dir().unwrap_or_default();
                            this.path_input.update(cx, |input, cx| {
                                input.set_value(path, window, cx);
                            });
                            this.focus.focus(window, cx);
                        }
                    }))
                    .child(Input::new(&self.path_input).small()),
            )
    }

    /// 换目录 / 预览正等着服务器,而且是从 `entry` 这一行发起的。
    fn waiting_on(&self, entry: &RemoteFileEntry) -> bool {
        let opening = self.waiting_at(Origin::Row)
            && self
                .loading
                .as_ref()
                .is_some_and(|(request, _)| request.path == entry.path);
        opening
            || self
                .previewing
                .as_ref()
                .is_some_and(|p| p.path == entry.path && p.waiting.visible())
    }

    /// 换目录正等着服务器(等得够久、该亮出来了),而且是从 `origin` 发起的。
    fn waiting_at(&self, origin: Origin) -> bool {
        self.loading
            .as_ref()
            .is_some_and(|(request, waiting)| request.origin == origin && waiting.visible())
    }

    fn render_row(&self, page: &Page, row: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(entry) = page.listing.entries.get(row) else {
            return div().h(px(ROW_HEIGHT)).into_any_element();
        };
        let selected = page.selection.contains(row);
        let is_dir = entry.kind == RemoteFileKind::Directory;
        let color = match entry.kind {
            RemoteFileKind::Directory => ui::color_folder(),
            RemoteFileKind::File => ui::color_file(),
            RemoteFileKind::Other => ui::text_muted(),
        };
        let wide = f32::from(self.bounds.get().size.width) >= MTIME_MIN_WIDTH;
        let cell = |text: String| {
            div()
                .flex_none()
                .text_right()
                .text_size(ui::font_px(11.0))
                .text_color(ui::text_muted())
                .child(text)
        };
        let name = entry.name.clone();
        div()
            .id(row)
            .debug_selector(move || format!("ssh-files-row:{name}"))
            .h(px(ROW_HEIGHT))
            .w_full()
            .px(px(10.0))
            .flex()
            .items_center()
            .gap(px(6.0))
            .cursor_pointer()
            .text_size(ui::font_px(12.0))
            .text_color(color)
            .when(selected, |el| el.bg(ui::accent_subtle()))
            .when(!selected, |el| el.hover(|el| el.bg(ui::bg_overlay())))
            .wave_rounded(px(3.0))
            .tip(row_tip(entry))
            .child(if self.waiting_on(entry) {
                ui::spinner(px(14.0), ui::accent()).into_any_element()
            } else {
                FileIcon::new(&entry.name, is_dir, false)
                    .size(px(14.0))
                    .into_any_element()
            })
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .child(entry.name.clone()),
            )
            .when_some(entry.size, |el, size| {
                el.child(cell(format_size(size)).w(px(64.0)))
            })
            .when_some(entry.mtime_secs.filter(|_| wide), |el, secs| {
                el.child(cell(format_absolute_time(secs as i64)).w(px(130.0)))
            })
            .on_click(
                cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                    let modifiers = event.modifiers();
                    if event.click_count() == 2 && !modifiers.modified() {
                        this.activate(row, true, window, cx);
                        return;
                    }
                    if let Some(page) = &mut this.page {
                        page.selection
                            .click(row, modifiers.secondary(cx), modifiers.shift);
                    }
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if let Some(page) = &mut this.page
                        && !page.selection.contains(row)
                    {
                        page.selection.click(row, false, false);
                        cx.notify();
                    }
                    this.show_menu(event.position, window, cx);
                }),
            )
            .into_any_element()
    }

    /// 列表那一块;换目录时新旧两页整幅推移。
    fn render_body(&mut self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let turning = self.swap.frame(window);
        if turning.is_none() {
            self.leaving = None;
        }
        let page = match &self.page {
            Some(page) => self.render_page(page, cx),
            None => self.render_first_wait(cx),
        };
        let body = match turning {
            Some((_, progress, dir)) => {
                let old = match &self.leaving {
                    Some(page) => self.render_page(page, cx),
                    None => loading_notice(None).into_any_element(),
                };
                push_pair(page, Some(old), progress, PushAxis::Horizontal, dir).into_any_element()
            }
            None => page,
        };
        div().flex_1().min_h(px(0.0)).child(body)
    }

    fn render_page(&self, page: &Page, cx: &mut Context<Self>) -> AnyElement {
        if page.listing.entries.is_empty() {
            return notice(t("sshFiles", "empty")).into_any_element();
        }
        let shown = page.clone();
        uniform_list(
            // 推移时新旧两份列表同时在树上,各认各的
            SharedString::from(format!("ssh-files-list:{}", page.path())),
            page.listing.entries.len(),
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                range.map(|row| this.render_row(&shown, row, cx)).collect()
            }),
        )
        .track_scroll(&page.scroll)
        .size_full()
        .into_any_element()
    }

    /// 头一次还没列出来:没成就说原因,等得够久了说正在读取。
    fn render_first_wait(&self, cx: &mut Context<Self>) -> AnyElement {
        if let Some(failure) = &self.failure {
            return notice(failure.error.clone())
                .text_color(ui::color_error())
                .child(
                    ui::ghost_button("ssh-files-retry", t("sshFiles", "retry"))
                        .on_click(cx.listener(|this, _, window, cx| this.retry(window, cx))),
                )
                .into_any_element();
        }
        match &self.loading {
            Some((_, waiting)) if waiting.visible() => {
                loading_notice(waiting.long()).into_any_element()
            }
            _ => div().into_any_element(),
        }
    }

    /// 最下面一行:正等着什么 / 上次没列出来的原因 / 选中几项 / 一共几项。
    fn render_status(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let waiting = self.waiting_text();
        let failure = self.failure.as_ref().filter(|_| self.page.is_some());
        let (text, color, action) = if let Some(text) = waiting {
            let stop = git_ui::text_button("ssh-files-stop", t("prompt", "cancel"), true, false)
                .debug_selector(|| "ssh-files-stop".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.stop_waiting(cx);
                }));
            (text, ui::text_secondary(), Some(stop))
        } else if let Some(failure) = failure {
            let retry = git_ui::text_button("ssh-files-again", t("sshFiles", "retry"), true, false)
                .debug_selector(|| "ssh-files-again".into())
                .on_click(cx.listener(|this, _, window, cx| this.retry(window, cx)));
            (failure.error.clone(), ui::color_error(), Some(retry))
        } else {
            let selected = self.page.as_ref().map_or(0, |page| page.selection.len());
            let text = if selected > 1 {
                tr!("sshFiles", "selected", count = selected)
            } else {
                tr!("sshFiles", "items", count = self.entries().len())
            };
            (text, ui::text_muted(), None)
        };
        let text = SharedString::from(text);
        div()
            .flex_none()
            .h(px(24.0))
            .px(px(10.0))
            .flex()
            .items_center()
            .gap(px(6.0))
            .border_t_1()
            .border_color(ui::border_subtle())
            .text_size(ui::font_px(11.0))
            .text_color(color)
            .child(
                div()
                    .id("ssh-files-status")
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .tip(text.clone())
                    .child(text),
            )
            .children(action)
    }

    /// 预览 / 换目录等得够久了:在等什么、取到哪了、等了多久。
    fn waiting_text(&mut self) -> Option<String> {
        if let Some(previewing) = self.previewing.as_mut().filter(|p| p.waiting.visible()) {
            let (now, bytes) = (Instant::now(), previewing.control.bytes());
            previewing.meter.sample(bytes, now);
            let mut parts = vec![tr!("sshFiles", "fetching", name = previewing.name)];
            if bytes > 0 {
                parts.push(progress_text(bytes, previewing.control.total()));
                let stalled = previewing.meter.stalled(now);
                parts.extend(stalled.map(|s| tr!("sshFiles", "stalled", seconds = s)));
            } else {
                parts.extend(previewing.waiting.long().map(waited_text));
            }
            return Some(parts.join(" · "));
        }
        self.page.as_ref()?;
        let (request, waiting) = self.loading.as_ref().filter(|(_, w)| w.visible())?;
        let doing = if self.current_dir().as_deref() == Some(&request.path) {
            t("sshFiles", "loading").to_string()
        } else {
            let leaf = request.path.trim_end_matches('/').rsplit('/').next();
            let name = leaf.filter(|name| !name.is_empty()).unwrap_or("/");
            tr!("sshFiles", "opening", name = name)
        };
        let parts = std::iter::once(doing).chain(waiting.long().map(waited_text));
        Some(parts.collect::<Vec<_>>().join(" · "))
    }

    /// 传输那一条:传到哪个文件、多少、多快,停住了说停了多久。开合时高度平滑让位。
    fn render_transfer(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        self.transfer_reveal.set_open(self.transfer.is_some());
        if !self.transfer_reveal.is_mounted() {
            self.ended_transfer = None;
            return None;
        }
        let transfer = self.transfer.as_mut().or(self.ended_transfer.as_mut())?;
        let (now, bytes) = (Instant::now(), transfer.control.bytes());
        transfer.meter.sample(bytes, now);
        let stalled = transfer.meter.stalled(now);
        let (title, detail) = match transfer.stage {
            Stage::Checking | Stage::Asking => {
                let waited = stalled.filter(|_| transfer.stage == Stage::Checking);
                let title = t("fileTree", "operation.checkingConflicts").to_string();
                (title, waited.map(waited_text).unwrap_or_default())
            }
            Stage::Moving => {
                let file = transfer.control.file();
                let title = match (transfer.uploading, file.is_empty()) {
                    (true, true) => t("fileTree", "operation.uploading").to_string(),
                    (false, true) => t("fileTree", "operation.downloading").to_string(),
                    (true, false) => tr!("sshFiles", "uploading", name = file),
                    (false, false) => tr!("sshFiles", "downloading", name = file),
                };
                let pace = match (stalled, transfer.meter.speed()) {
                    (Some(seconds), _) => Some(tr!("sshFiles", "stalled", seconds = seconds)),
                    (None, Some(speed)) => Some(format!("{}/s", format_size(speed))),
                    (None, None) => None,
                };
                let parts = std::iter::once(progress_text(bytes, transfer.control.total()));
                let detail = parts.chain(pace).collect::<Vec<_>>().join(" · ");
                (title, detail)
            }
        };
        let ratio = transfer
            .control
            .total()
            .filter(|total| *total > 0 && transfer.stage == Stage::Moving)
            .map(|total| (bytes as f32 / total as f32).min(1.0));
        let detail_color = match stalled {
            Some(_) => ui::color_warning(),
            None => ui::text_muted(),
        };
        let strip = div()
            .debug_selector(|| "ssh-files-transfer".into())
            .pl(px(10.0))
            .pr(px(4.0))
            .pt(px(2.0))
            .pb(px(6.0))
            .flex()
            .flex_col()
            .gap(px(2.0))
            .border_t_1()
            .border_color(ui::border_subtle())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(ui::font_px(12.0))
                    .text_color(ui::text_primary())
                    .child(ui::spinner(px(12.0), ui::accent()))
                    .child(div().flex_1().min_w(px(0.0)).truncate().child(title))
                    .child(
                        icon_button(
                            "ssh-files-transfer-cancel",
                            git_ui::ICON_CLOSE,
                            t("sshFiles", "cancelTransfer"),
                            true,
                        )
                        .debug_selector(|| "ssh-files-transfer-cancel".into())
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_transfer(cx))),
                    ),
            )
            .child(progress_track(ratio).mr(px(6.0)))
            .child(
                div()
                    .h(px(16.0))
                    .truncate()
                    .text_size(ui::font_px(11.0))
                    .text_color(detail_color)
                    .child(detail),
            );
        Some(self.transfer_reveal.render(strip, window))
    }

    fn render_drop_hint(&self) -> Option<impl IntoElement> {
        let page = self.page.as_ref().filter(|_| self.drop_over)?;
        Some(
            div()
                .absolute()
                .inset(px(6.0))
                .flex()
                .items_center()
                .justify_center()
                .px(px(16.0))
                .rounded(px(6.0))
                .border_2()
                .border_dashed()
                .border_color(ui::accent())
                .bg(ui::with_alpha(ui::accent(), 0.12))
                .text_center()
                .text_size(ui::font_px(12.0))
                .text_color(ui::text_primary())
                .child(tr!("sshFiles", "dropHint", path = page.path())),
        )
    }
}

/// 列表那一块正中的一句话。
fn notice(text: impl Into<SharedString>) -> Div {
    div()
        .size_full()
        .px(px(16.0))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(10.0))
        .text_center()
        .text_size(ui::font_px(12.0))
        .text_color(ui::text_muted())
        .child(text.into())
}

fn loading_notice(waited: Option<u64>) -> Div {
    notice(t("sshFiles", "loading"))
        .child(ui::spinner(px(16.0), ui::accent()))
        .children(waited.map(waited_text))
}

fn waited_text(seconds: u64) -> String {
    tr!("sshFiles", "waited", seconds = seconds)
}

fn progress_text(bytes: u64, total: Option<u64>) -> String {
    match total {
        Some(total) => format!("{} / {}", format_size(bytes), format_size(total)),
        None => format_size(bytes),
    }
}

/// 进度条。还不知道一共多少时整条淡淡地铺满:在传,但说不准到哪了。
fn progress_track(ratio: Option<f32>) -> Div {
    let fill = div().h_full().bg(ui::accent());
    div()
        .h(px(4.0))
        .rounded(px(2.0))
        .overflow_hidden()
        .bg(ui::border_subtle())
        .child(match ratio {
            Some(ratio) => fill.w(relative(ratio)),
            None => fill.w_full().opacity(0.25),
        })
}

/// 悬停提示:全名、大小、修改时间。
fn row_tip(entry: &RemoteFileEntry) -> String {
    let mut lines = vec![entry.name.clone()];
    if entry.is_symlink {
        lines.push(t("sshFiles", "symlink").to_string());
    }
    if let Some(size) = entry.size {
        lines.push(format_size(size));
    }
    if let Some(secs) = entry.mtime_secs {
        lines.push(format_absolute_time(secs as i64));
    }
    lines.join("\n")
}

/// 文件树拖出来的是不是本机文件(远程项目的文件树拖出来的是服务器上的路径)。
fn dragged_from_local_tree(cx: &App) -> bool {
    AppStore::global(cx)
        .read(cx)
        .active_project()
        .is_some_and(|project| !crate::ssh_conn::is_remote_project(project))
}

impl Render for SshFilesPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dragging = cx.has_active_drag();
        if !dragging {
            self.drop_over = false;
        }
        let this = cx.entity().downgrade();
        div()
            .id("ssh-files-panel")
            .debug_selector(|| "ssh-files-panel".into())
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(ui::bg_surface())
            .track_focus(&self.focus)
            // 外面那层(终端分组)点一下会把键盘抢回终端。拖拽中不挡:页签拖到这儿照样能分屏
            .when(!dragging, |el| el.occlude())
            .on_key_down(cx.listener(Self::on_key))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if let Some(page) = &mut this.page {
                        page.selection = Selection::default();
                    }
                    cx.notify();
                    this.show_menu(event.position, window, cx);
                }),
            )
            .on_drag_move(
                cx.listener(|this, event: &DragMoveEvent<ExternalPaths>, _, cx| {
                    this.note_drop_over(event.bounds.contains(&event.event.position), cx);
                }),
            )
            .on_drag_move(
                cx.listener(|this, event: &DragMoveEvent<DragFilePath>, _, cx| {
                    let inside = event.bounds.contains(&event.event.position);
                    this.note_drop_over(inside && dragged_from_local_tree(cx), cx);
                }),
            )
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.drop_paths(paths.paths().to_vec(), window, cx);
            }))
            .on_drop(cx.listener(|this, item: &DragFilePath, window, cx| {
                if dragged_from_local_tree(cx) {
                    this.drop_paths(vec![item.path.clone()], window, cx);
                }
            }))
            .child(
                canvas(
                    move |bounds, _, cx| {
                        let _ = this.update(cx, |this, _| this.bounds.set(bounds));
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(self.render_header(cx))
            .child(self.render_path_bar(cx))
            .child(self.render_body(window, cx))
            .children(self.render_transfer(window, cx))
            .child(self.render_status(cx))
            .children(self.render_drop_hint())
    }
}
