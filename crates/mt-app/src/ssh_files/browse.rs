//! 换目录:发请求、等服务器、把新的一页摆上来。
//!
//! 链路慢或卡住时照样要跟手:
//!
//! - 去过的目录先摆上记着的那一页(连同滚到哪、选中谁),再悄悄核对一遍;
//! - 不到 [`QUIET`] 就回来的什么提示都不亮 —— 局域网里一闪而过的反而碍眼;还没回来就在发起它的
//!   那一行 / 那颗按钮上转圈,等过 [`LONG_WAIT`] 再说等了几秒、给「取消」;
//! - 等着的时候原来的列表照样能滚、能选、能去别处,点了别的就丢下这一趟;同一个又点一遍接着等,
//!   不从头来。
//!
//! 鼠标点进去 / 点上一级时新旧两页整幅推移(进去从右边来,回上一级从左边来);键盘一秒能翻好几层,
//! 敲路径与刷新也不涉及「去了哪边」,都瞬切。

use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{Context, Focusable as _, ScrollStrategy, Task, UniformListScrollHandle, Window};
use mt_remote::{RemoteFileEntry, RemoteFileKind, RemoteFileListing};
use mt_ui::motion::DRAWER_IN;

use super::SshFilesPanel;
use super::selection::Selection;
use crate::i18n::tr;
use crate::notify::ToastKind;
use crate::pane::toast_for_pty;

/// 等服务器不到这么久,界面上什么都不动。
const QUIET: Duration = Duration::from_millis(150);
/// 等过这么久,说清等了几秒。
pub(super) const LONG_WAIT: Duration = Duration::from_secs(5);
/// 最多记着这么多页、这么多项。
const MAX_VISITED: usize = 16;
const MAX_VISITED_ENTRIES: usize = 20_000;

/// 一个目录摆在面板上的样子。
#[derive(Clone)]
pub(super) struct Page {
    pub listing: Rc<RemoteFileListing>,
    pub selection: Selection,
    pub scroll: UniformListScrollHandle,
}

impl Page {
    fn new(listing: RemoteFileListing) -> Self {
        Self {
            listing: Rc::new(listing),
            selection: Selection::default(),
            scroll: UniformListScrollHandle::new(),
        }
    }

    /// 选中 `path` 那一项,滚到看得见。已经选着什么的不动。
    fn reveal(mut self, path: Option<&str>) -> Self {
        if self.selection.is_empty()
            && let Some(row) = path.and_then(|path| row_of(&self.listing, path))
        {
            self.selection = Selection::only(row);
            self.scroll.scroll_to_item(row, ScrollStrategy::Center);
        }
        self
    }

    pub fn path(&self) -> &str {
        &self.listing.path
    }
}

fn row_of(listing: &RemoteFileListing, path: &str) -> Option<usize> {
    listing.entries.iter().position(|entry| entry.path == path)
}

/// 去过的目录,最近的在后面。
#[derive(Default)]
pub(super) struct Visited(Vec<Page>);

impl Visited {
    fn put(&mut self, page: Page) {
        self.0.retain(|kept| kept.path() != page.path());
        self.0.push(page);
        while self.0.len() > MAX_VISITED
            || self
                .0
                .iter()
                .map(|p| p.listing.entries.len())
                .sum::<usize>()
                > MAX_VISITED_ENTRIES
        {
            self.0.remove(0);
        }
    }

    fn take(&mut self, path: &str) -> Option<Page> {
        let at = self.0.iter().position(|page| page.path() == path)?;
        Some(self.0.remove(at))
    }
}

/// 从哪儿发起的:圈转在哪,新的一页从哪边来。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Origin {
    Row,
    Up,
    /// 路径框、刷新按钮,以及面板自己要的核对。
    Refresh,
}

#[derive(Clone)]
pub(super) struct Request {
    /// 空串 = home;相对路径按当前目录。
    pub path: String,
    /// 列出来之后选中哪一项。
    reveal: Option<String>,
    pub origin: Origin,
    /// 新的一页怎么来:`1` 从右边推进来,`-1` 从左边,`0` 瞬切。
    push: f32,
}

impl Request {
    fn refresh(path: String) -> Self {
        Self {
            path,
            reveal: None,
            origin: Origin::Refresh,
            push: 0.0,
        }
    }
}

/// 列不出来的那一次,留着给「重试」用。
pub(super) struct Failure {
    pub error: String,
    request: Request,
}

/// 一件正等着服务器的事,丢掉它就是取消。
pub(super) struct Waiting {
    since: Instant,
    quiet: Duration,
    _work: Task<()>,
    /// 到点还没好:让面板重画,亮出转圈;之后每秒一次,给读秒用。
    _nudge: Task<()>,
}

impl Waiting {
    pub fn new(work: Task<()>, cx: &mut Context<SshFilesPanel>) -> Self {
        Self::quiet_for(QUIET, work, cx)
    }

    fn quiet_for(quiet: Duration, work: Task<()>, cx: &mut Context<SshFilesPanel>) -> Self {
        let nudge = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(quiet).await;
            while this.update(cx, |_, cx| cx.notify()).is_ok() {
                cx.background_executor().timer(Duration::from_secs(1)).await;
            }
        });
        Self {
            since: Instant::now(),
            quiet,
            _work: work,
            _nudge: nudge,
        }
    }

    pub fn visible(&self) -> bool {
        self.since.elapsed() >= self.quiet
    }

    /// 等久了:已经等了几秒。
    pub fn long(&self) -> Option<u64> {
        let waited = self.since.elapsed();
        (waited >= LONG_WAIT).then_some(waited.as_secs())
    }
}

impl SshFilesPanel {
    pub(super) fn entries(&self) -> &[RemoteFileEntry] {
        self.page
            .as_ref()
            .map_or(&[], |page| page.listing.entries.as_slice())
    }

    /// 正停在哪个目录。
    pub(super) fn current_dir(&self) -> Option<String> {
        self.page.as_ref().map(|page| page.path().to_string())
    }

    /// 双击 / 回车 / 右键「打开」:目录进去,文件预览。`by_mouse` 时新的一页推着进来。
    pub(super) fn activate(
        &mut self,
        row: usize,
        by_mouse: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.entries().get(row).cloned() else {
            return;
        };
        match entry.kind {
            RemoteFileKind::Directory => {
                let request = Request {
                    path: entry.path,
                    reveal: None,
                    origin: Origin::Row,
                    push: if by_mouse { 1.0 } else { 0.0 },
                };
                self.go(request, window, cx);
            }
            RemoteFileKind::File => self.preview(entry, window, cx),
            RemoteFileKind::Other => {
                let message = tr!("sshFiles", "notOpenable", name = entry.name);
                toast_for_pty(self.pty_id, ToastKind::Info, message, cx);
            }
        }
    }

    pub(super) fn open_parent(
        &mut self,
        by_mouse: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(listing) = self.page.as_ref().map(|page| page.listing.clone()) else {
            return;
        };
        if let Some(parent) = &listing.parent {
            let request = Request {
                path: parent.clone(),
                reveal: Some(listing.path.clone()),
                origin: Origin::Up,
                push: if by_mouse { -1.0 } else { 0.0 },
            };
            self.go(request, window, cx);
        }
    }

    /// 去用户敲的路径(空串 = home)。
    pub(super) fn open_path(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        self.go(Request::refresh(path), window, cx);
    }

    pub(super) fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_path(self.current_dir().unwrap_or_default(), window, cx);
    }

    /// 刚才没列出来的再来一次。
    pub(super) fn retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.failure.take() {
            Some(failure) => self.go(failure.request, window, cx),
            None => self.refresh(window, cx),
        }
    }

    /// 丢下手上正等着的(预览先于换目录)。什么都没在等为 `false`;头一页没得可退,不丢。
    pub(super) fn stop_waiting(&mut self, cx: &mut Context<Self>) -> bool {
        let stopped = self.previewing.take().is_some()
            || (self.page.is_some() && self.loading.take().is_some());
        if stopped {
            cx.notify();
        }
        stopped
    }

    /// 列不出来就留在原地,原因显示在面板上。
    fn go(&mut self, mut request: Request, window: &mut Window, cx: &mut Context<Self>) {
        // 等不及又点了一遍。卡得久了的照样重来:那条 channel 会跟着换掉
        let repeated = self.loading.as_ref().is_some_and(|(going, waiting)| {
            request.origin != Origin::Refresh
                && going.path == request.path
                && waiting.long().is_none()
        });
        if repeated {
            return;
        }
        self.failure = None;
        if self.current_dir().as_deref() != Some(&request.path)
            && let Some(page) = self.visited.take(&request.path)
        {
            let page = page.reveal(request.reveal.as_deref());
            self.turn_to(page, request.push, window, cx);
            request = Request::refresh(request.path);
        }
        let base = self.current_dir().unwrap_or_default();
        let listing = self.files.list(&base, &request.path);
        let asked = request.clone();
        let work = cx.spawn_in(window, async move |this, cx| {
            let result = listing.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.listed(asked, result, window, cx);
            });
        });
        // 头一次列目录时面板正滑进来,停稳了再说在等
        let quiet = match self.page {
            Some(_) => QUIET,
            None => DRAWER_IN.duration,
        };
        self.loading = Some((request, Waiting::quiet_for(quiet, work, cx)));
        cx.notify();
    }

    fn listed(
        &mut self,
        request: Request,
        result: Result<RemoteFileListing, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.loading = None;
        cx.notify();
        match result {
            Ok(listing) => {
                self.show_listing(listing, request.reveal.as_deref(), request.push, window, cx);
            }
            // 重连后想回到断开前的目录,它却没了:退回 home
            Err(_) if self.page.is_none() && !request.path.is_empty() => {
                self.open_path(String::new(), window, cx);
            }
            Err(error) => self.failure = Some(Failure { error, request }),
        }
    }

    pub(super) fn show_listing(
        &mut self,
        listing: RemoteFileListing,
        reveal: Option<&str>,
        push: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match &mut self.page {
            // 同一个目录重新列了一遍:滚到哪不动,选中的跟着文件走
            Some(page) if page.path() == listing.path => {
                let old = &page.listing.entries;
                page.selection = page
                    .selection
                    .remap(|row| row_of(&listing, &old.get(row)?.path));
                page.listing = Rc::new(listing);
            }
            Some(_) => self.turn_to(Page::new(listing).reveal(reveal), push, window, cx),
            None => {
                // 面板已经停稳、「正在读取」摆出来了:把它推走;还在滑就直接换上
                let settled = self.opened_at.elapsed() >= DRAWER_IN.duration;
                let push = if settled { 1.0 } else { 0.0 };
                self.turn_to(Page::new(listing), push, window, cx);
            }
        }
    }

    fn turn_to(&mut self, page: Page, push: f32, window: &mut Window, cx: &mut Context<Self>) {
        let path = page.path().to_string();
        self.swap.observe(&Some(path.clone()), |_, _| push);
        self.leaving = self.page.replace(page);
        let old_path = self.leaving.as_ref().map_or("", Page::path);
        // 等的这一会儿里用户可能正在路径框里打字:改过了就别冲掉
        let input = self.path_input.read(cx);
        let typing = input.focus_handle(cx).is_focused(window) && input.value() != old_path;
        if !typing {
            self.path_input
                .update(cx, |input, cx| input.set_value(path, window, cx));
        }
        if let Some(old) = &self.leaving {
            self.visited.put(old.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(path: &str, entries: usize) -> Page {
        let entry = |i: usize| RemoteFileEntry {
            name: i.to_string(),
            path: format!("{path}/{i}"),
            kind: RemoteFileKind::File,
            is_symlink: false,
            size: None,
            mtime_secs: None,
        };
        let listing = RemoteFileListing {
            path: path.into(),
            parent: None,
            entries: (0..entries).map(entry).collect(),
        };
        Page::new(listing)
    }

    #[test]
    fn 去过的目录只记最近一些() {
        let mut visited = Visited::default();
        for i in 0..MAX_VISITED + 2 {
            visited.put(page(&format!("/{i}"), 1));
        }
        assert!(visited.take("/0").is_none() && visited.take("/1").is_none());
        assert_eq!(visited.take("/2").unwrap().path(), "/2");
        assert!(visited.take("/2").is_none(), "拿走就不在里面了");

        // 同一个目录只留最新的一份
        visited.put(page("/3", 7));
        assert_eq!(visited.take("/3").unwrap().listing.entries.len(), 7);
        assert!(visited.take("/3").is_none());

        // 一个目录太大:老的让位,连它自己都装不下就不记
        visited.put(page("/huge", MAX_VISITED_ENTRIES + 1));
        assert!(visited.0.is_empty());
    }
}
