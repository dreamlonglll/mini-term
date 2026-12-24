//! 鼠标悬停移动时的**整窗出帧限速**(Windows)。
//!
//! # 治的是什么
//!
//! GPUI 没有局部重绘:悬停高亮每换一行就是一次整窗重画。鼠标在项目列表 / 文件树里划过,
//! 一秒跨几十上百行就是几十上百帧,而且没有上限 —— 屏幕刷新率多高就能画到多高。
//! 在此之上引擎还会翻倍:100ms 内有 6 次以上输入引起失效,`InputRateTracker` 就认定
//! 「高频输入」,之后 1 秒里画面没变的那些帧也照样把整个 scene 重新画一遍再提交
//! (`gpui-fast/src/window.rs` 的 `high_rate_input`,意图是别让可变刷新率的屏降频;
//! 0.1.17 ~ 0.1.23 都有,没有开关)。两笔加起来,核显带 2560×1440@320Hz 时,**关掉全部
//! 动画**光移动鼠标 GPU 就到 90%+。
//!
//! # 怎么治
//!
//! 主窗口子类化,在 `WM_PAINT` 上把关:鼠标**纯悬停移动**期间,离上一帧不到一拍的
//! `WM_PAINT` 先记为已画(`ValidateRect`),到点再由一条小线程 `RedrawWindow` 补上。
//! 引擎的脏标记不受影响,攒着的失效在补的那一帧里一起画出来。
//!
//! - **只限出帧,不丢输入**:每条 `WM_MOUSEMOVE` 照常进引擎,划得再快每一行的移入
//!   水波([`mt_ui::wave`])都照样起。
//! - **只管悬停**:按键、滚轮、拖拽(按着键移动)、触摸、改窗口大小之后
//!   [`ACTIVE_GRACE`] 内一律不限,滚动、拖选与点击引出的过渡仍按屏幕刷新率走。
//! - **空的 `WM_PAINT` 不占名额**:引擎每画完一帧都会再要一帧,那次什么都不画。算它一帧的话,
//!   波纹节拍([`mt_ui::wave`])要的下一帧就得再等一拍,慢慢移过一行时间隔变成
//!   16 / 16 / 16 / 33ms 循环(2026-12-24)。
//! - 一拍的长短跟随设置页「前台帧率」,但不低于 [`MIN_HOVER_FPS`]:那一项默认 30,悬停
//!   高亮按 30 帧走看得出跟手发涩。再对齐到屏幕刷新率的整分频(144Hz 屏上是 48),与水波纹
//!   同一把尺子([`mt_ui::motion::align_to_refresh`]):两边拍长不同,波纹的帧会时早时晚。
//!
//! macOS / Linux 不装:它们的帧由各自的显示链路驱动,没有这条 `WM_PAINT` 通路。
//!
//! `MT_DISABLE_HOVER_PACING=1` 关掉,用于开 / 关对比与排障。

#[cfg(windows)]
use std::sync::atomic::AtomicU64;
#[cfg(any(windows, test))]
use std::sync::atomic::{AtomicU32, Ordering};
#[cfg(any(windows, test))]
use std::time::{Duration, Instant};

/// 关掉本模块的环境变量,只认 `1`。
#[cfg(windows)]
const DISABLE_ENV: &str = "MT_DISABLE_HOVER_PACING";

/// 悬停出帧上限的下限。见模块注释。
#[cfg(any(windows, test))]
const MIN_HOVER_FPS: u32 = 60;

/// 最后一次悬停移动之后还管多久。要盖过引擎「高频输入」那 1 秒的尾巴。
#[cfg(any(windows, test))]
const HOVER_LINGER: Duration = Duration::from_millis(1200);

/// 按键 / 滚轮 / 拖拽之后多久内不限帧。盖得住点击引出的那一段过渡。
#[cfg(any(windows, test))]
const ACTIVE_GRACE: Duration = Duration::from_millis(600);

/// `WM_PAINT` 处理得比这还快就是没东西可画(实测空的 0.02 ~ 0.06ms,真画一帧 2ms 起)。
/// 判错了也只是多放或多压一帧。
#[cfg(any(windows, test))]
const EMPTY_PAINT: Duration = Duration::from_micros(300);

/// 到点的容差:补画线程睡醒与 `WM_PAINT` 派发都有零点几毫秒的抖动。
#[cfg(any(windows, test))]
const DUE_TOLERANCE: Duration = Duration::from_millis(1);

#[cfg(any(windows, test))]
static HOVER_FPS: AtomicU32 = AtomicU32::new(MIN_HOVER_FPS);

/// 主窗口所在屏幕的刷新间隔(纳秒),0 = 取不到。
#[cfg(windows)]
static REFRESH_NANOS: AtomicU64 = AtomicU64::new(0);

/// 设置页「前台帧率」下发到这里(`redraw::set_frame_rates`),当场生效。
pub(crate) fn set_foreground_fps(fps: u32) {
    #[cfg(any(windows, test))]
    HOVER_FPS.store(hover_fps_of(fps), Ordering::Relaxed);
    #[cfg(not(any(windows, test)))]
    let _ = fps;
}

#[cfg(any(windows, test))]
fn hover_fps_of(foreground_fps: u32) -> u32 {
    foreground_fps.max(MIN_HOVER_FPS)
}

/// 悬停期间一拍的时长。只有 Windows 的子类化回调用它(单测直接给拍长),
/// 写成 `any(windows, test)` 会让 Linux / macOS 的测试构建报 dead_code。
#[cfg(windows)]
fn hover_tick() -> Duration {
    let cap =
        Duration::from_micros(1_000_000 / u64::from(HOVER_FPS.load(Ordering::Relaxed).max(1)));
    let refresh = Duration::from_nanos(REFRESH_NANOS.load(Ordering::Relaxed));
    mt_ui::motion::align_to_refresh(cap, Some(refresh))
}

#[cfg(windows)]
fn note_refresh(window: &gpui::Window, cx: &gpui::App) {
    let nanos = window
        .refresh_interval(cx)
        .map_or(0, |refresh| refresh.as_nanos() as u64);
    REFRESH_NANOS.store(nanos, Ordering::Relaxed);
}

/// 一条窗口消息对出帧限速意味着什么。
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Input {
    /// 没按键的鼠标移动。
    Hover,
    /// 其余用户操作:要按屏幕刷新率跟手。
    Active,
}

/// 按消息号归类;与输入无关的消息是 `None`。`WM_MOUSEMOVE` 的 `wparam` 带着按键状态。
#[cfg(any(windows, test))]
fn classify(msg: u32, wparam: usize) -> Option<Input> {
    const WM_SIZE: u32 = 0x0005;
    const WM_ACTIVATE: u32 = 0x0006;
    const WM_NCMOUSEMOVE: u32 = 0x00A0;
    const WM_MOUSEMOVE: u32 = 0x0200;
    const WM_ENTERSIZEMOVE: u32 = 0x0231;
    const WM_DPICHANGED: u32 = 0x02E0;
    /// `MK_LBUTTON | MK_RBUTTON | MK_MBUTTON | MK_XBUTTON1 | MK_XBUTTON2`
    const MK_ANY_BUTTON: usize = 0x0001 | 0x0002 | 0x0010 | 0x0020 | 0x0040;

    match msg {
        WM_MOUSEMOVE if wparam & MK_ANY_BUTTON == 0 => Some(Input::Hover),
        WM_NCMOUSEMOVE => Some(Input::Hover),
        WM_MOUSEMOVE
        | WM_SIZE
        | WM_ACTIVATE
        | WM_ENTERSIZEMOVE
        | WM_DPICHANGED
        // 非客户区按键(标题栏)
        | 0x00A1..=0x00AD
        // 键盘(WM_KEYFIRST ..= WM_KEYLAST)与输入法组字
        | 0x0100..=0x0109
        | 0x010D..=0x010F
        | 0x0281..=0x0291
        // 鼠标按键与滚轮(WM_LBUTTONDOWN ..= WM_MOUSEHWHEEL)
        | 0x0201..=0x020E
        // 触摸 / 笔 / 触控板(WM_TOUCH、WM_POINTER*、DM_POINTERHITTEST)
        | 0x0240..=0x0257 => Some(Input::Active),
        _ => None,
    }
}

/// 一次 `WM_PAINT` 怎么处理。
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Paint {
    /// 放行,引擎照常画。
    Now,
    /// 还没到下一拍:先记为已画。带时刻的要约一次补画,`None` 是已经约过了。
    Later(Option<Instant>),
}

/// 出帧限速的判定。只认时刻,不碰窗口。
#[cfg(any(windows, test))]
#[derive(Debug, Default)]
struct Pacer {
    last_hover: Option<Instant>,
    last_active: Option<Instant>,
    last_paint: Option<Instant>,
    /// 放行这一次之前的 `last_paint`,这一次要是空的就还回去。
    paint_before: Option<Instant>,
    /// 上一次悬停的坐标。窗口内容一变 Windows 就补发同一坐标的 `WM_MOUSEMOVE`,
    /// 那不是用户在动鼠标。
    last_position: Option<isize>,
    /// 有一帧压着没画,补画已经约好。
    deferred: bool,
}

#[cfg(any(windows, test))]
impl Pacer {
    /// 记一次输入。返回 `true` = 有一帧压着而用户已经在做别的了,要当场补画。
    fn note(&mut self, input: Input, position: isize, now: Instant) -> bool {
        match input {
            Input::Hover => {
                if self.last_position.replace(position) != Some(position) {
                    self.last_hover = Some(now);
                }
                false
            }
            Input::Active => {
                self.last_active = Some(now);
                std::mem::take(&mut self.deferred)
            }
        }
    }

    fn paced(&self, now: Instant) -> bool {
        let within = |at: Option<Instant>, span| {
            at.is_some_and(|at: Instant| now.saturating_duration_since(at) < span)
        };
        within(self.last_hover, HOVER_LINGER) && !within(self.last_active, ACTIVE_GRACE)
    }

    fn on_paint(&mut self, now: Instant, tick: Duration) -> Paint {
        let due = self.last_paint.map(|at| at + tick);
        if self.paced(now)
            && let Some(due) = due
            && now + DUE_TOLERANCE < due
        {
            let book = !std::mem::replace(&mut self.deferred, true);
            return Paint::Later(book.then_some(due));
        }
        self.deferred = false;
        self.paint_before = self.last_paint;
        // 只晚了一点点就按原定时刻记账,否则每拍都把抖动加进去,实际帧率越走越低
        self.last_paint = Some(match due {
            Some(due) if now >= due && now - due <= tick / 4 => due,
            _ => now,
        });
        Paint::Now
    }

    /// 放行的那次 `WM_PAINT` 处理完了,用了 `cost`。
    fn painted(&mut self, cost: Duration) {
        if cost < EMPTY_PAINT {
            self.last_paint = self.paint_before;
        }
    }
}

/// 给主窗口装上。窗口销毁时自己摘掉。
#[cfg(windows)]
pub(crate) fn install(window: &gpui::Window, cx: &gpui::App) {
    if std::env::var_os(DISABLE_ENV).is_some_and(|v| v == "1") {
        tracing::info!("[hover-pace] {DISABLE_ENV}=1,悬停移动不限帧");
        return;
    }
    note_refresh(window, cx);
    // 拖到另一块屏幕、改了刷新率
    window
        .observe_window_display(|window, cx| note_refresh(window, cx))
        .detach();
    match crate::tray::main_window_handle(window) {
        Some(hwnd) => platform::install(hwnd),
        None => tracing::warn!("[hover-pace] 取不到主窗口句柄,悬停移动不限帧"),
    }
}

#[cfg(not(windows))]
pub(crate) fn install(_window: &gpui::Window, _cx: &gpui::App) {}

#[cfg(windows)]
mod platform {
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::sync::mpsc::{Sender, channel};
    use std::time::Instant;

    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Gdi::{RDW_INVALIDATE, RedrawWindow, ValidateRect};
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::{IsWindow, WM_NCDESTROY, WM_PAINT};

    use super::{Pacer, Paint, classify, hover_tick};

    const SUBCLASS_ID: usize = 0x4D54_4850;

    struct Ctx {
        pacer: RefCell<Pacer>,
        /// 约补画。对端线程随窗口销毁(发送端 drop)退出。
        book: Sender<Instant>,
    }

    /// 在 UI 线程(= 窗口的创建线程)上调。
    pub(super) fn install(hwnd: isize) {
        let (book, booked) = channel::<Instant>();
        let spawned = std::thread::Builder::new()
            .name("mt-hover-pace".into())
            .spawn(move || {
                // `std::thread::sleep` 在 Windows 上用高精度定时器,误差约 1ms;
                // `BackgroundExecutor::timer` 的粒度是 15.6ms,60fps 会掉到三十几帧
                while let Ok(due) = booked.recv() {
                    std::thread::sleep(due.saturating_duration_since(Instant::now()));
                    redraw(HWND(hwnd as *mut c_void));
                }
            });
        if let Err(err) = spawned {
            tracing::warn!("[hover-pace] 补画线程起不来,悬停移动不限帧: {err}");
            return;
        }
        let ctx = Box::into_raw(Box::new(Ctx {
            pacer: RefCell::default(),
            book,
        }));
        // SAFETY: 句柄是本进程的主窗口,调用方在它的创建线程上;ctx 由回调在
        // WM_NCDESTROY 时收回
        let installed = unsafe {
            SetWindowSubclass(
                HWND(hwnd as *mut c_void),
                Some(subclass_proc),
                SUBCLASS_ID,
                ctx as usize,
            )
            .as_bool()
        };
        if !installed {
            // SAFETY: 没挂上,回调不会再碰它
            drop(unsafe { Box::from_raw(ctx) });
            tracing::warn!("[hover-pace] 主窗口子类化失败,悬停移动不限帧");
        }
    }

    fn redraw(hwnd: HWND) {
        // SAFETY: 可以跨线程调;窗口已销毁时只是失败
        let _ = unsafe { RedrawWindow(Some(hwnd), None, None, RDW_INVALIDATE) };
    }

    unsafe extern "system" fn subclass_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        id: usize,
        data: usize,
    ) -> LRESULT {
        // SAFETY: data 是 install 里分配的 Ctx,只在 WM_NCDESTROY 收回一次;回调都在 UI
        // 线程上,`pacer` 的借用不跨 DefSubclassProc,嵌套派发不会撞上
        unsafe {
            if msg == WM_NCDESTROY {
                let _ = RemoveWindowSubclass(hwnd, Some(subclass_proc), id);
                drop(Box::from_raw(data as *mut Ctx));
                return DefSubclassProc(hwnd, msg, wparam, lparam);
            }
            let ctx = &*(data as *const Ctx);
            if msg == WM_PAINT {
                let verdict = ctx
                    .pacer
                    .borrow_mut()
                    .on_paint(Instant::now(), hover_tick());
                if let Paint::Later(book) = verdict {
                    // 约不上(线程没了)就放行:宁可多画,不能让画面停住
                    if book.is_none_or(|due| ctx.book.send(due).is_ok()) {
                        let _ = ValidateRect(Some(hwnd), None);
                        return LRESULT(0);
                    }
                }
                let start = Instant::now();
                let result = DefSubclassProc(hwnd, msg, wparam, lparam);
                // 窗口要是在这次处理里销毁了,ctx 已经收回,不能再碰
                if IsWindow(Some(hwnd)).as_bool() {
                    ctx.pacer.borrow_mut().painted(start.elapsed());
                }
                return result;
            } else if let Some(input) = classify(msg, wparam.0) {
                let flush = ctx.pacer.borrow_mut().note(input, lparam.0, Instant::now());
                if flush {
                    redraw(hwnd);
                }
            }
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TICK: Duration = Duration::from_micros(16_666);
    const MS: Duration = Duration::from_millis(1);

    /// 按 `hz` 的刷新率一直有 `WM_PAINT` 进来、补画到点也进来,数一秒里放行几帧。
    fn frames_in_one_second(pacer: &mut Pacer, start: Instant, hz: u32, hovering: bool) -> usize {
        let step = Duration::from_micros(1_000_000 / u64::from(hz));
        let mut painted = 0;
        for i in 0..hz {
            let now = start + step * i;
            if hovering {
                pacer.note(Input::Hover, i as isize, now);
            }
            if pacer.on_paint(now, TICK) == Paint::Now {
                painted += 1;
            }
        }
        painted
    }

    #[test]
    fn 悬停移动时高刷屏也只按一拍出帧() {
        let start = Instant::now();
        let painted = frames_in_one_second(&mut Pacer::default(), start, 320, true);
        assert!((55..=61).contains(&painted), "一秒放行了 {painted} 帧");
    }

    #[test]
    fn 没在悬停移动时一帧都不拦() {
        let start = Instant::now();
        assert_eq!(
            frames_in_one_second(&mut Pacer::default(), start, 320, false),
            320
        );
    }

    #[test]
    fn 停手后过了引擎那一秒尾巴就不再管() {
        let t0 = Instant::now();
        let mut pacer = Pacer::default();
        pacer.note(Input::Hover, 1, t0);
        assert_eq!(pacer.on_paint(t0, TICK), Paint::Now);
        let tail = t0 + Duration::from_millis(1000);
        assert_eq!(pacer.on_paint(tail, TICK), Paint::Now);
        assert!(matches!(pacer.on_paint(tail + MS, TICK), Paint::Later(_)));
        let later = t0 + HOVER_LINGER;
        assert_eq!(pacer.on_paint(later, TICK), Paint::Now);
        assert_eq!(pacer.on_paint(later + MS, TICK), Paint::Now);
    }

    #[test]
    fn 压着的帧只约一次补画_到点放行() {
        let t0 = Instant::now();
        let mut pacer = Pacer::default();
        pacer.note(Input::Hover, 1, t0);
        assert_eq!(pacer.on_paint(t0, TICK), Paint::Now);
        assert_eq!(
            pacer.on_paint(t0 + MS * 3, TICK),
            Paint::Later(Some(t0 + TICK))
        );
        assert_eq!(pacer.on_paint(t0 + MS * 6, TICK), Paint::Later(None));
        assert_eq!(pacer.on_paint(t0 + TICK, TICK), Paint::Now);
        // 放行之后再压,要重新约
        assert_eq!(
            pacer.on_paint(t0 + TICK + MS, TICK),
            Paint::Later(Some(t0 + TICK * 2))
        );
    }

    /// 引擎每画完一帧都会再发一次空的 `WM_PAINT`。48fps 的波纹节拍夹着它们,仍要一拍一帧。
    #[test]
    fn 空的绘制不占名额_波纹节拍不被推迟() {
        let t0 = Instant::now();
        let mut pacer = Pacer::default();
        pacer.note(Input::Hover, 1, t0);
        let beat = Duration::from_micros(20_833);
        for i in 0..20 {
            let at = t0 + beat * i;
            assert_eq!(pacer.on_paint(at, TICK), Paint::Now, "第 {i} 拍");
            pacer.painted(MS * 2);
            // 紧跟着的空请求先被压下,到点补画时发现没东西可画
            assert!(matches!(pacer.on_paint(at + MS * 5, TICK), Paint::Later(_)));
            assert_eq!(pacer.on_paint(at + TICK, TICK), Paint::Now);
            pacer.painted(Duration::from_micros(60));
        }
    }

    #[test]
    fn 点击滚轮按键立刻补画并放开限速() {
        let t0 = Instant::now();
        let mut pacer = Pacer::default();
        pacer.note(Input::Hover, 1, t0);
        pacer.on_paint(t0, TICK);
        assert!(!pacer.note(Input::Active, 0, t0 + MS), "没有压着的帧");
        // 放开期间照旧全速
        pacer.note(Input::Hover, 2, t0 + MS * 2);
        assert_eq!(pacer.on_paint(t0 + MS * 3, TICK), Paint::Now);
        assert_eq!(pacer.on_paint(t0 + MS * 6, TICK), Paint::Now);
        // 过了宽限又回到限速,这时压着一帧再点下去要当场补
        let t1 = t0 + MS + ACTIVE_GRACE;
        pacer.note(Input::Hover, 3, t1);
        assert_eq!(pacer.on_paint(t1, TICK), Paint::Now);
        assert!(matches!(pacer.on_paint(t1 + MS * 3, TICK), Paint::Later(_)));
        assert!(pacer.note(Input::Active, 0, t1 + MS * 4));
        assert_eq!(pacer.on_paint(t1 + MS * 5, TICK), Paint::Now);
    }

    /// 窗口内容变了 Windows 会在原地补发 `WM_MOUSEMOVE`,不能把没动鼠标的用户算进来。
    #[test]
    fn 原地补发的移动不算悬停() {
        let t0 = Instant::now();
        let mut pacer = Pacer::default();
        pacer.note(Input::Hover, 7, t0);
        let t1 = t0 + HOVER_LINGER;
        for i in 0..5 {
            let now = t1 + MS * i;
            pacer.note(Input::Hover, 7, now);
            assert_eq!(pacer.on_paint(now, TICK), Paint::Now);
        }
    }

    #[test]
    fn 消息归类() {
        assert_eq!(classify(0x0200, 0), Some(Input::Hover));
        assert_eq!(
            classify(0x0200, 0x0008),
            Some(Input::Hover),
            "Ctrl 不是按键"
        );
        assert_eq!(classify(0x0200, 0x0001), Some(Input::Active), "左键拖拽");
        assert_eq!(classify(0x0200, 0x0010), Some(Input::Active), "中键拖拽");
        assert_eq!(classify(0x00A0, 2), Some(Input::Hover), "标题栏上移动");
        for msg in [
            0x0005, 0x00A1, 0x0100, 0x0102, 0x010F, 0x0201, 0x020A, 0x020E, 0x0231, 0x0250, 0x0286,
        ] {
            assert_eq!(classify(msg, 0), Some(Input::Active), "{msg:#06x}");
        }
        // WM_PAINT / WM_TIMER / WM_MOUSELEAVE / WM_SETCURSOR / WM_NCHITTEST
        for msg in [0x000F, 0x0113, 0x02A3, 0x0020, 0x0084] {
            assert_eq!(classify(msg, 0), None, "{msg:#06x}");
        }
    }

    #[test]
    fn 上限跟随前台帧率_不低于下限() {
        assert_eq!(hover_fps_of(10), MIN_HOVER_FPS);
        assert_eq!(hover_fps_of(30), MIN_HOVER_FPS);
        assert_eq!(hover_fps_of(60), 60);
        assert_eq!(hover_fps_of(144), 144);
        assert!(HOVER_LINGER > Duration::from_secs(1), "要盖过引擎的尾巴");
    }
}
