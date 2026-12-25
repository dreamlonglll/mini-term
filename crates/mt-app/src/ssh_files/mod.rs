//! 终端右侧的 SSH 文件面板:看这条连接里的文件,上传、下载、只读预览。
//!
//! | 子模块 | 职责 |
//! |---|---|
//! | 本文件 | [`SshFilesPanel`] 实体与打开预览 |
//! | [`browse`] | 换目录:等服务器时怎么显示、去过的目录、新旧两页的推移 |
//! | [`transfer`] | 上传 / 下载:问同名、进度、叫停、报结果 |
//! | [`view`] | 面板的画面与键鼠 |
//! | [`dock`] | 停靠在终端右边:什么时候出现、多宽、滑进滑出 |
//! | [`preview`] | 预览用的本机副本 |
//! | [`selection`] | 列表的选中态 |
//!
//! 远端那一侧(走哪条连接、覆盖上传保住什么、预览为什么不改远端文件、网络卡住时怎么办)见
//! `mt_remote::TerminalFiles` 的模块注释。

mod browse;
mod dock;
mod preview;
mod selection;
#[cfg(test)]
mod tests;
mod transfer;
mod view;

use std::cell::Cell;
use std::path::PathBuf;
use std::time::Instant;

use gpui::{
    App, AppContext as _, Bounds, ClipboardItem, Context, Entity, EventEmitter, FocusHandle,
    Pixels, Subscription, Window,
};
use gpui_component::input::{InputEvent, InputState};
use mt_remote::{RemoteFileEntry, TerminalFiles, TransferControl};
use mt_ui::motion::PANEL_SWAP;

use browse::{Failure, Page, Request, Visited, Waiting};
pub(crate) use dock::{DragFilesDivider, FilesDock, drag_divider};
pub(crate) use preview::{
    cleanup_stale as cleanup_stale_previews, clear as clear_previews, origin as preview_origin,
};
use transfer::{Meter, Transfer};

use crate::extensions::format_size;
use crate::file_viewer::DocumentSource;
use crate::height_reveal::HeightReveal;
use crate::i18n::{t, tr};
use crate::motion_kit::KeyedSwap;
use crate::notify::ToastKind;
use crate::pane::toast_for_pty;
use crate::store::AppStore;

pub(crate) enum SshFilesEvent {
    /// 点了 ×。
    Close,
    /// 键盘焦点进了面板。
    Focused,
}

pub(crate) struct SshFilesPanel {
    pty_id: u32,
    files: TerminalFiles,
    focus: FocusHandle,
    path_input: Entity<InputState>,
    opened_at: Instant,
    /// 摆着的这一页;头一次还没列出来为 `None`。
    page: Option<Page>,
    /// 正被推出去的那一页,推完就丢。
    leaving: Option<Page>,
    /// 新旧两页的推移,按路径认(`None` = 头一次的「正在读取」)。
    swap: KeyedSwap<Option<String>>,
    visited: Visited,
    /// 正在列的目录。
    loading: Option<(Request, Waiting)>,
    /// 最近一次没列出来的原因;再去哪儿就清掉。
    failure: Option<Failure>,
    /// 正在取的预览。再点别的就丢掉这一趟。
    previewing: Option<Previewing>,
    transfer: Option<Transfer>,
    /// 刚传完 / 刚叫停的那一件,条子收起来的那几帧还要画它。
    ended_transfer: Option<Transfer>,
    transfer_reveal: HeightReveal,
    /// 一共传过几件(给每件编号)。
    transfers: u64,
    /// 正拖着本机文件悬在面板上。
    drop_over: bool,
    bounds: Cell<Bounds<Pixels>>,
    _subs: Vec<Subscription>,
}

/// 正在取回来预览的那个文件。
struct Previewing {
    name: String,
    path: String,
    control: TransferControl,
    meter: Meter,
    waiting: Waiting,
}

impl EventEmitter<SshFilesEvent> for SshFilesPanel {}

impl SshFilesPanel {
    /// 建出来就开始列目录:`start` 为空是登录用户的 home,否则先去那儿、去不了再回 home。
    fn new(
        pty_id: u32,
        files: TerminalFiles,
        start: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        let path_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t("sshFiles", "pathPlaceholder")));
        let subs = vec![
            cx.subscribe_in(&path_input, window, |this, input, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    let path = input.read(cx).value().to_string();
                    this.focus.focus(window, cx);
                    this.open_path(path, window, cx);
                }
            }),
            cx.on_focus_in(&focus, window, |_, _, cx| cx.emit(SshFilesEvent::Focused)),
        ];
        let mut swap = KeyedSwap::new(PANEL_SWAP);
        swap.jump(&None);
        let mut panel = Self {
            pty_id,
            files,
            focus,
            path_input,
            opened_at: Instant::now(),
            page: None,
            leaving: None,
            swap,
            visited: Visited::default(),
            loading: None,
            failure: None,
            previewing: None,
            transfer: None,
            ended_transfer: None,
            transfer_reveal: HeightReveal::new(false),
            transfers: 0,
            drop_over: false,
            bounds: Cell::default(),
            _subs: subs,
        };
        panel.open_path(start, window, cx);
        panel
    }

    /// 上一帧画在哪(窗口坐标)。
    fn bounds(&self) -> Bounds<Pixels> {
        self.bounds.get()
    }

    fn preview(&mut self, entry: RemoteFileEntry, window: &mut Window, cx: &mut Context<Self>) {
        // 等不及又双击了一遍:还在动就接着取,别从头来
        let repeated = self.previewing.as_ref().is_some_and(|previewing| {
            previewing.path == entry.path && previewing.meter.stalled(Instant::now()).is_none()
        });
        if repeated {
            return;
        }
        let limit = preview::size_limit(&entry.name, cx);
        if let Some(size) = entry.size.filter(|size| *size > limit) {
            self.toast_too_large(&entry.name, Some(size), limit, cx);
            return;
        }
        let control = TransferControl::default();
        control.set_total(entry.size);
        let fetch = cx.background_executor().spawn(preview::fetch(
            self.files.clone(),
            entry.path.clone(),
            limit,
            control.clone(),
        ));
        let name = entry.name.clone();
        let work = cx.spawn_in(window, async move |this, cx| {
            let result = fetch.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.previewing = None;
                cx.notify();
                match result {
                    // 开页签要回头读这个终端,等这次 update 结束再开
                    Ok(preview::Fetched::Ready(path)) => {
                        window.defer(cx, move |window, cx| open_preview(path, window, cx));
                    }
                    Ok(preview::Fetched::TooLarge(size)) => {
                        this.toast_too_large(&name, size, limit, cx);
                    }
                    Err(error) => {
                        let message = tr!("sshFiles", "previewFailed", name = name, error = error);
                        toast_for_pty(this.pty_id, ToastKind::Error, message, cx);
                    }
                }
            });
        });
        self.previewing = Some(Previewing {
            name: entry.name,
            path: entry.path,
            control,
            meter: Meter::new(Instant::now()),
            waiting: Waiting::new(work, cx),
        });
        cx.notify();
    }

    fn toast_too_large(&self, name: &str, size: Option<u64>, limit: u64, cx: &mut App) {
        let message = tr!(
            "sshFiles",
            "tooLarge",
            name = name,
            size = size.map_or_else(|| "?".to_string(), format_size),
            limit = format_size(limit)
        );
        toast_for_pty(self.pty_id, ToastKind::Info, message, cx);
    }

    fn copy_selected_paths(&self, cx: &mut Context<Self>) {
        let Some(page) = &self.page else {
            return;
        };
        let paths: Vec<&str> = page
            .selection
            .rows()
            .filter_map(|row| page.listing.entries.get(row))
            .map(|entry| entry.path.as_str())
            .collect();
        if !paths.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(paths.join("\n")));
        }
    }
}

/// 把取回来的副本按「项目外的文件」只读打开,放进当前项目的页签区。
fn open_preview(path: PathBuf, window: &mut Window, cx: &mut App) {
    let Some(project_id) = AppStore::global(cx).read(cx).active_project_id.clone() else {
        return;
    };
    let Some(project_root) = path.parent().map(PathBuf::from) else {
        return;
    };
    crate::workbench_area::open_document_source(
        DocumentSource::Local {
            project_id,
            project_root,
            path,
            external: true,
        },
        window,
        cx,
    );
}
