//! 文件面板停靠在终端右边的那一层:什么时候出现 / 收起、多宽、分隔条、滑进滑出。
//!
//! 面板跟着**连接**走,不进分屏树、不落盘:右键「SSH 连接」(内置客户端)一连上就出现,断开就收起;
//! 点 × 只收这一次连接的,右键菜单能再叫回来。连接勾了「终端使用系统 OpenSSH 客户端」时那条连接在
//! ssh.exe 手里,面板要另登录一次,所以不自动出现,只能从右键菜单打开。
//!
//! 出现与收起都以会话此刻的真值为准,每次渲染终端时对一遍账([`FilesDock::sync`]),不靠事件增删。
//!
//! 打开那一帧终端就让出右边,面板整块从右缘滑进来;收起(点 ×、断开)那一帧终端就把位置拿回去,面板
//! 在它上面滑走。终端前后只重排一次,不逐帧改宽 —— 那样 PTY 会一路 resize。半路反悔从当前位置掉头。

use std::cell::Cell;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, AppContext as _, Context, Empty, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Point, StatefulInteractiveElement as _, Styled as _, Subscription,
    Window, div, prelude::FluentBuilder as _, px, relative,
};
use mt_config::SshConnection;
use mt_remote::TerminalFiles;
use mt_service::terminal_session::TerminalSession;
use mt_ui::motion::{DRAWER_IN, DRAWER_OUT, animations_enabled};

use super::{SshFilesEvent, SshFilesPanel};
use crate::overlay_motion::Presence;
use crate::pane::TerminalPane;
use crate::ui;

const DEFAULT_WIDTH: f32 = 320.0;
const MIN_WIDTH: f32 = 220.0;
/// 面板最多占整个终端区的几成。
const MAX_SHARE: f32 = 0.6;
/// 分隔条两侧各多出来的拖拽区。
const HANDLE_PAD: f32 = 4.0;
/// 说了有变化、过了这么久才轮到画的,是当时终端不在屏幕上:直接摆好,不补播。
const STALE: Duration = Duration::from_millis(500);

thread_local! {
    /// 面板宽度,各终端共用(拖一次,后面打开的都按它)。
    static WIDTH: Cell<f32> = const { Cell::new(DEFAULT_WIDTH) };
}

/// 正拖着某个终端的面板分隔条(载荷是 `pty_id`)。
pub(crate) struct DragFilesDivider(pub u32);

/// 面板跟着的那条连接。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Link {
    /// 内置客户端,值是会话给的代号。
    Builtin(u64),
    /// 系统 OpenSSH,值是右键连接的次数。
    System(u64),
}

impl Link {
    /// 用户没动过手时开不开。
    fn opens_by_itself(self) -> bool {
        matches!(self, Self::Builtin(_))
    }
}

struct Docked {
    link: Link,
    panel: Entity<SshFilesPanel>,
    slide: Presence,
    _events: Subscription,
}

#[derive(Default)]
pub(crate) struct FilesDock {
    docked: Option<Docked>,
    /// 用户对某条连接的手动开合,换了连接就不作数。
    choice: Option<(Link, bool)>,
    /// 最近一次右键连接走的是系统 OpenSSH 时,第几次与连的是谁。
    system: Option<(u64, SshConnection)>,
    system_seq: u64,
    /// 连接或开合有变化的消息是什么时候来的,下一次对账取走(见 [`STALE`])。消息可能比对账晚到
    /// (终端先因为别的重画了),那就没有它,照常播。
    changed_at: Option<Instant>,
    /// 上一条连接断开时停在哪(连接 id 与目录):同一个终端重新连上同一台,从那儿接着看。
    left_at: Option<(String, String)>,
    /// 单测里没有真的 SSH 会话,拿它冒充一条连着的。
    #[cfg(test)]
    pub(super) faked: Option<(u64, TerminalFiles)>,
}

impl FilesDock {
    /// 右键连接把 `ssh` 敲进了本地终端(系统 OpenSSH)。
    pub(crate) fn note_system_ssh(&mut self, conn: SshConnection) {
        self.system_seq += 1;
        self.system = Some((self.system_seq, conn));
    }

    fn link(&self, session: &TerminalSession) -> Option<Link> {
        #[cfg(test)]
        if let Some((id, _)) = &self.faked {
            return Some(Link::Builtin(*id));
        }
        if let Some(id) = session.takeover_link() {
            return Some(Link::Builtin(id));
        }
        let (seq, _) = self.system.as_ref()?;
        session
            .quick_ssh_connected()
            .is_some()
            .then_some(Link::System(*seq))
    }

    fn files_of(&self, link: Link, session: &TerminalSession) -> Option<TerminalFiles> {
        #[cfg(test)]
        if let Some((_, files)) = &self.faked {
            return Some(files.clone());
        }
        match link {
            Link::Builtin(_) => session.takeover_files(),
            Link::System(_) => Some(TerminalFiles::on_pool(self.system.as_ref()?.1.clone())),
        }
    }

    fn wanted(&self, link: Link) -> bool {
        match self.choice {
            Some((chosen, open)) if chosen == link => open,
            _ => link.opens_by_itself(),
        }
    }

    /// 右键菜单那一项:没连着为 `None`,否则是面板此刻开没开。
    pub(crate) fn menu_state(&self, session: &TerminalSession) -> Option<bool> {
        self.link(session).map(|link| self.wanted(link))
    }

    /// 打开 / 收起面板(只对当前这条连接)。
    pub(crate) fn set_open(&mut self, open: bool, session: &TerminalSession) {
        let Some(link) = self.link(session) else {
            return;
        };
        self.choice = Some((link, open));
        self.note_change();
    }

    /// 连接连上 / 断开了,或者用户开合了面板。
    pub(crate) fn note_change(&mut self) {
        self.changed_at = Some(Instant::now());
    }

    /// 对账:该开的开出来;连接断了 / 用户收起的往外滑,断了的滑完就拆。返回面板这会儿开不开着 ——
    /// 正往外滑的不算,终端已经把位置拿回去了。
    pub(crate) fn sync(
        &mut self,
        session: &Arc<TerminalSession>,
        window: &mut Window,
        cx: &mut Context<TerminalPane>,
    ) -> bool {
        let alive = self.link(session);
        let open = alive.filter(|link| self.wanted(*link));
        if let Some(link) = open
            && self
                .docked
                .as_ref()
                .is_none_or(|docked| docked.link != link)
            && let Some(files) = self.files_of(link, session)
        {
            // 上一条连接的还没滑完就又连上了:新的从它此刻的位置接着走
            let slide = self
                .take_down(cx)
                .unwrap_or_else(|| Presence::hidden(DRAWER_IN, DRAWER_OUT));
            let pty_id = session.pty_id();
            let start = self
                .left_at
                .take_if(|(id, _)| *id == files.connection().id)
                .map(|(_, dir)| dir)
                .unwrap_or_default();
            let panel = cx.new(|cx| SshFilesPanel::new(pty_id, files, start, window, cx));
            let events = cx.subscribe_in(&panel, window, |pane, _, event, window, cx| {
                pane.on_files_event(event, window, cx);
            });
            self.docked = Some(Docked {
                link,
                panel,
                slide,
                _events: events,
            });
        }
        let now = Instant::now();
        let stale = self.changed_at.take().is_some_and(|at| now - at >= STALE);
        let Some(docked) = self.docked.as_mut() else {
            return false;
        };
        let target = if open.is_some() { 1.0 } else { 0.0 };
        if docked.slide.target_open() != open.is_some() {
            docked
                .slide
                .retarget(target, now, !stale && animations_enabled());
        }
        if Some(docked.link) != alive && !docked.slide.mounted_at(now) {
            self.take_down(cx);
        }
        open.is_some()
    }

    /// 拆掉面板,记下它停在哪。返回它滑到了哪。
    fn take_down(&mut self, cx: &App) -> Option<Presence> {
        let docked = self.docked.take()?;
        let panel = docked.panel.read(cx);
        if let Some(dir) = panel.current_dir() {
            self.left_at = Some((panel.files.connection().id.clone(), dir));
        }
        Some(docked.slide)
    }

    #[cfg(test)]
    pub(super) fn panel_for_test(&self) -> Option<Entity<SshFilesPanel>> {
        self.docked.as_ref().map(|docked| docked.panel.clone())
    }

    /// 键盘焦点在面板里(列表或路径框)。
    pub(crate) fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.docked
            .as_ref()
            .is_some_and(|docked| docked.panel.read(cx).focus.contains_focused(window, cx))
    }

    /// 这个(窗口坐标的)位置在不在开着的面板上。
    pub(crate) fn contains(&self, position: Point<Pixels>, cx: &App) -> bool {
        self.docked.as_ref().is_some_and(|docked| {
            docked.slide.target_open() && docked.panel.read(cx).bounds().contains(&position)
        })
    }

    /// 面板连同左缘的分隔条,挂在「终端 + 面板」那一行里。
    pub(crate) fn render(&self, pty_id: u32, window: &Window) -> Option<AnyElement> {
        let docked = self.docked.as_ref()?;
        if !docked.slide.mounted_at(Instant::now()) {
            return None;
        }
        let progress = docked.slide.drive(window);
        let slot = div().h_full().w(px(WIDTH.get())).max_w(relative(MAX_SHARE));
        let open = docked.slide.target_open();
        let body = div()
            .absolute()
            .inset_0()
            .overflow_hidden()
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left(relative(1.0 - progress))
                    .size_full()
                    .border_l_1()
                    .border_color(ui::border_default())
                    .child(docked.panel.clone()),
            )
            // 正往外滑的不再接鼠标(罩子要排在最后)
            .when(!open, |el| el.child(div().absolute().inset_0().occlude()));
        if !open {
            let leaving = slot.absolute().top_0().right_0().child(body);
            return Some(leaving.into_any_element());
        }
        // 骑在左缘上、画在面板之后:两侧各 4px 都拖得动
        let divider = div()
            .id("ssh-files-divider")
            .debug_selector(|| "ssh-files-divider".into())
            .absolute()
            .top_0()
            .bottom_0()
            .left(px(-HANDLE_PAD))
            .w(px(2.0 * HANDLE_PAD))
            .cursor_col_resize()
            .hover(|el| el.bg(ui::accent_muted()))
            .on_drag(DragFilesDivider(pty_id), |_, _, _, cx| cx.new(|_| Empty));
        Some(
            slot.relative()
                .flex_none()
                .child(body)
                .child(divider)
                .into_any_element(),
        )
    }
}

/// 分隔条拖到了 `x`:面板该多宽。`left` / `width` 是整个终端区(终端 + 面板)的左缘与宽度。
fn dragged_width(left: f32, width: f32, x: f32) -> f32 {
    let max = (width * MAX_SHARE).max(1.0);
    (left + width - x).clamp(MIN_WIDTH.min(max), max)
}

/// 分隔条拖动中:记下新宽度。返回变了没有。
pub(crate) fn drag_divider(left: f32, width: f32, x: f32) -> bool {
    let next = dragged_width(left, width, x);
    WIDTH.replace(next) != next
}

impl TerminalPane {
    fn on_files_event(
        &mut self,
        event: &SshFilesEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SshFilesEvent::Close => self.set_files_open(false, window, cx),
            SshFilesEvent::Focused => cx.emit(crate::pane::PaneEvent::Focused),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 分隔条只在上下限之间走() {
        // 终端区 100..1100
        assert_eq!(dragged_width(100.0, 1000.0, 800.0), 300.0);
        assert_eq!(dragged_width(100.0, 1000.0, 1090.0), MIN_WIDTH);
        assert_eq!(dragged_width(100.0, 1000.0, 150.0), 600.0);
        // 窄到六成都不够下限:以六成为准,不许把终端挤没
        assert_eq!(dragged_width(0.0, 300.0, 290.0), 180.0);
    }

    #[test]
    fn 手动开合只对当前这条连接作数() {
        let mut dock = FilesDock::default();
        assert!(dock.wanted(Link::Builtin(1)), "内置客户端连上就开");
        assert!(!dock.wanted(Link::System(1)), "系统 OpenSSH 要用户自己开");
        dock.choice = Some((Link::Builtin(1), false));
        assert!(!dock.wanted(Link::Builtin(1)));
        assert!(dock.wanted(Link::Builtin(2)), "下一次连接照常自动出现");
        dock.choice = Some((Link::System(1), true));
        assert!(dock.wanted(Link::System(1)));
        assert!(!dock.wanted(Link::System(2)));
    }
}
