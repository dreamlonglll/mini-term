//! Windows 任务栏图标角标（`ITaskbarList3::SetOverlayIcon`）与点击定位。
//!
//! # 四态聚合口径（与系统托盘 [`crate::tray`] 完全同源）
//!
//! ```text
//! 优先级: Attention（感叹号黄色）> Working（旋转黄色）> Done（绿色）> None（无）
//! ```
//!
//! 数据来自同一份 `store.ai_projects(DoneScope::Unread)`：
//! - `Attention`：有 pane 待确认 / 异常（`pane.status == Error || pane.attention`）
//! - `Working`：有 pane 正在 AI 处理中（`AiWorking`）
//! - `Done`：有未读完成（窗口一聚焦即清）
//! - `None`：全部安静，清除角标
//!
//! # 线程与 COM 模型
//!
//! `ITaskbarList3` 是 STA COM 对象；为避免往 GPUI 主线程消息循环插 COM 定时器，
//! 与 [`crate::tray`] 同样单独跑一条轻量 STA 消息线程（`mt-taskbar`）：
//! - 隐藏顶层 `WS_EX_TOOLWINDOW` 窗口接收 `TaskbarCreated` 广播与旋转帧 `WM_TIMER`；
//! - 主窗口轻量子类化（`SetWindowSubclass`）只做两件零阻塞的事：
//!   1. 收到 `TaskbarButtonCreated` / `WM_DPICHANGED` 时通知后台线程重设 / 按新 DPI 重建缓存图标；
//!   2. 收到外部激活 `WM_ACTIVATE(WA_ACTIVE)` 且判定为点击任务栏图标、并且该跳时，经 channel
//!      回推 [`TaskbarBadgeEvent::Jump`] 给主线程（判据见下一节）。
//!
//! # 点任务栏图标什么时候跳项目
//!
//! 只在点击那一刻角标是「待确认」或「已完成」、且窗口是**被这一下从后台唤起**时才跳，
//! 跳到角标代表的那个 pane（[`click_should_jump`]）：
//! - 角标转圈（处理中）或不亮：只把窗口带到前台，不跳；
//! - 窗口本来就在最前面（中间只经过任务栏缩略图 / 开始菜单 / 通知中心这类外壳界面）：不跳；
//! - 点别的程序的任务栏图标把它最小化、在缩略图上关掉它，系统顺带把本窗口顶到前台：不跳。
//!
//! **点击快照**：「已完成」是未读完成，窗口一聚焦就清（`AppStore::set_window_focused`），
//! 等事件绕回主线程再看角标早已熄灭。所以主线程每次同步角标时把「角标 + 它代表的 pane」
//! 一并存进快照（[`TaskbarBadgeController::push`]），子类化回调在 `WM_ACTIVATE` 当场
//! 取用 —— 这一刻 gpui 还没处理激活（它排在 `DefSubclassProc` 之后，且焦点回调是异步派发的）。
//!
//! **窗口本来在不在前面**：后台线程挂一个 `EVENT_SYSTEM_FOREGROUND` 的 WinEvent 钩子
//! （进程外、跳过本进程），别的程序每拿到一次前台就给计数器加一，外壳界面不算
//! （[`is_shell_foreground_class`]）。激活时计数器与上次激活时一样 = 这段时间没有别的程序
//! 到过前台 = 窗口本来就摆在最前面。钩子没装上时这一条不参与判定，退回只看角标。
//!
//! # 为什么「旋转黄色」预缓存帧而不每帧重建
//!
//! `SetOverlayIcon` 只接受静态 `HICON`。这里按当前 DPI 一次预生成 36 帧（每帧 10°）
//! 旋转弧 `HICON` 缓存在线程里，仅在 `Working` 态开定时器并按墙钟相位轮换句柄、
//! 离开 `Working` 立刻停表：零逐帧 GDI 分配、零句柄泄漏、静止态零后台唤醒。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use futures::channel::mpsc::{self, UnboundedReceiver};

use crate::store::AiProjects;
use crate::tray::main_window_handle;

// ─── 四态模型与聚合纯函数 ────────────────────────────────────

/// 任务栏图标右下角叠层的四档状态。
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum TaskbarBadge {
    /// 全部安静：清除角标。
    #[default]
    None,
    /// 有未读完成：绿色圆 + 白色对勾（窗口一聚焦即清）。
    Done,
    /// 有 pane 处理中：旋转黄色弧环。
    Working,
    /// 有 pane 待确认 / 异常：黄色圆 + 深色感叹号。
    Attention,
}

/// 从与系统托盘共享的 [`AiProjects`] 聚合出任务栏角标状态。
///
/// 优先级严格对齐系统托盘：待确认/异常 > 处理中 > 未读完成 > 无。
pub fn badge_from_projects(projects: &AiProjects) -> TaskbarBadge {
    if projects.attention > 0 {
        TaskbarBadge::Attention
    } else if projects.working > 0 {
        TaskbarBadge::Working
    } else if projects.done > 0 {
        TaskbarBadge::Done
    } else {
        TaskbarBadge::None
    }
}

/// 点任务栏图标要跳去的 pane：主线程按角标算好，子类化回调在点击那一刻取用。
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct TaskbarJumpTarget {
    pub project_id: String,
    pub pane_id: String,
}

/// 点击快照：任务栏上此刻亮着的角标 + 它代表的跳转目标（见模块注释「点击快照」）。
#[derive(Clone, Default, PartialEq, Eq, Debug)]
#[cfg_attr(not(windows), allow(dead_code))]
struct ClickSnapshot {
    badge: TaskbarBadge,
    target: Option<TaskbarJumpTarget>,
}

/// 任务栏交互事件（经 channel 送回主线程）。
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum TaskbarBadgeEvent {
    /// 用户点任务栏图标把窗口从后台唤起，且那一刻角标是「待确认」或「已完成」：
    /// 带的是那一刻角标代表的 pane。主线程再按 `tray_click_focus` 决定跳不跳。
    #[cfg_attr(not(windows), allow(dead_code))]
    Jump(TaskbarJumpTarget),
}

/// 一次「点任务栏图标激活窗口」那一刻的上下文（主窗口子类化回调里同步采集）。
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) struct ClickContext {
    /// 点击那一刻任务栏图标上的角标（未读完成窗口一聚焦就清，只能在这一刻取）。
    pub badge: TaskbarBadge,
    /// 自上次激活以来窗口被最小化过：这一下是把它从任务栏还原出来。
    pub was_minimized: bool,
    /// 自上次激活以来没有别的程序拿到过前台 —— 中间只经过任务栏缩略图 / 开始菜单 /
    /// 通知中心这类外壳界面，窗口本来就摆在最前面。
    pub was_foreground: bool,
    /// 最近一个拿到前台的别的程序此刻已最小化或已关掉：窗口是给它让位被系统顺带激活的
    /// （点别的程序的任务栏图标把它最小化、在缩略图上关掉它），不是点了本程序的图标。
    pub yielded_by_other: bool,
}

/// 点任务栏图标这一下该不该跳项目（见模块注释「点任务栏图标什么时候跳项目」）。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn click_should_jump(ctx: ClickContext) -> bool {
    if !matches!(ctx.badge, TaskbarBadge::Attention | TaskbarBadge::Done) {
        return false;
    }
    // 系统顺带激活只会挑没最小化的窗口：从最小化还原一定是用户自己点出来的
    if ctx.was_minimized {
        return true;
    }
    !ctx.was_foreground && !ctx.yielded_by_other
}

/// 前台切到这些窗口**不算**「别的程序到了前台」：任务栏与缩略图、托盘溢出区、开始菜单 /
/// 搜索 / 通知中心 / 各类弹出面板（`Windows.UI.Core.CoreWindow`）、Alt+Tab 与任务视图、
/// 输入法切换面板、弹出菜单，以及激活切换途中一闪而过的 `ForegroundStaging`。
///
/// 桌面（`Progman` / `WorkerW`）**算**别的程序：点过桌面，本窗口就不在前台了。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn is_shell_foreground_class(class: &str) -> bool {
    matches!(
        class,
        "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "TaskListThumbnailWnd"
            | "NotifyIconOverflowWindow"
            | "TopLevelWindowForOverflowXamlIsland"
            | "Windows.UI.Core.CoreWindow"
            | "ForegroundStaging"
            | "XamlExplorerHostIslandWindow"
            | "MultitaskingViewFrame"
            | "TaskSwitcherWnd"
            | "Xaml_WindowedPopupClass"
            | "Shell_InputSwitchTopLevelWindow"
            | "#32768"
    )
}

// ─── 托盘唤窗防重标记 ────────────────────────────────────────

/// 托盘唤起主窗口的去重窗口（ms）。
///
/// 系统托盘图标位于 `Shell_TrayWnd` 内部：点击托盘时托盘线程调 `SetForegroundWindow`
/// 会让主窗口收到 `WM_ACTIVATE(WA_ACTIVE)` 且光标正好落在任务栏里。托盘唤窗前调用
/// [`note_external_summon`]，主窗口子类化在这个时间窗内跳过任务栏点击派发，避免
/// 一次托盘点击被二次处理（尤其是右键托盘选具体项目时不能被全局待办跳转覆盖）。
#[cfg_attr(not(windows), allow(dead_code))]
const EXTERNAL_SUMMON_SUPPRESS_MS: u64 = 600;

#[cfg_attr(not(windows), allow(dead_code))]
static LAST_EXTERNAL_SUMMON_MS: AtomicU64 = AtomicU64::new(0);

#[cfg_attr(not(windows), allow(dead_code))]
fn monotonic_ms() -> u64 {
    use std::sync::OnceLock;
    use std::time::Instant;

    static EPOCH: OnceLock<Instant> = OnceLock::new();
    let epoch = EPOCH.get_or_init(Instant::now);
    // +1 保证有效时间戳永远非 0（0 留作「从未发生」哨兵）
    epoch.elapsed().as_millis().saturating_add(1) as u64
}

/// 记录「刚刚由系统托盘等进程内入口主动唤起主窗口」，避免随后到达的
/// `WM_ACTIVATE` 被误判为点击任务栏图标。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn note_external_summon() {
    LAST_EXTERNAL_SUMMON_MS.store(monotonic_ms(), Ordering::Release);
}

#[cfg_attr(not(windows), allow(dead_code))]
fn is_suppressed_by_external_summon(now_ms: u64, last_ms: u64) -> bool {
    last_ms != 0 && now_ms.saturating_sub(last_ms) <= EXTERNAL_SUMMON_SUPPRESS_MS
}

// ─── 图形渲染（纯函数，4×4 超采样抗锯齿，跨平台可测） ─────────

/// 旋转黄色角标的预渲染帧数（每帧顺时针转 10°，兼顾高流畅度与极低 GDI 占用）。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const SPIN_FRAMES: usize = 36;

/// 正常模式转一圈的周期（ms，约 0.96s，与主窗口 StatusDot 0.9s 接近）。
#[cfg_attr(not(windows), allow(dead_code))]
const SPIN_PERIOD_MS: u64 = 960;

/// 减弱动效下转一圈的周期（ms）：适度放慢转速，但仍保持流畅帧率而非低帧率卡顿。
#[cfg_attr(not(windows), allow(dead_code))]
const SPIN_PERIOD_REDUCED_MS: u64 = 1500;

/// 正常模式定时器唤醒间隔（ms，约 32 FPS，配合墙钟相位查表消除时钟抖动）。
#[cfg_attr(not(windows), allow(dead_code))]
const SPIN_INTERVAL_MS: u32 = 30;

/// 减弱动效下定时器唤醒间隔（ms，约 25 FPS，每帧 10° 柔和顺滑慢转）。
#[cfg_attr(not(windows), allow(dead_code))]
const SPIN_INTERVAL_REDUCED_MS: u32 = 40;

/// 根据旋转已耗时与周期，计算当前墙钟相位对应的帧序号（`0..SPIN_FRAMES`）。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn spin_frame_for_elapsed(elapsed_ms: u128, period_ms: u64) -> usize {
    let period = period_ms.max(1) as u128;
    (((elapsed_ms % period) * SPIN_FRAMES as u128) / period) as usize % SPIN_FRAMES
}

/// 任务栏 Overlay Icon 的默认逻辑尺寸（100% DPI 下 16×16）。
#[cfg_attr(not(windows), allow(dead_code))]
const BASE_OVERLAY_PX: u32 = 16;

// 色板（感叹号对齐终端 tab 的琥珀金圆 + 白叹号，其余对齐托盘与 StatusDot）
#[cfg_attr(not(windows), allow(dead_code))]
const ATTENTION_FILL: [f32; 3] = [
    0xD4 as f32 / 255.0,
    0x9A as f32 / 255.0,
    0x1A as f32 / 255.0,
]; // #D49A1A
#[cfg_attr(not(windows), allow(dead_code))]
const ATTENTION_MARK: [f32; 3] = [1.0, 1.0, 1.0]; // #FFFFFF

#[cfg_attr(not(windows), allow(dead_code))]
const WORKING_BG: [f32; 3] = [
    0x1C as f32 / 255.0,
    0x19 as f32 / 255.0,
    0x14 as f32 / 255.0,
];
#[cfg_attr(not(windows), allow(dead_code))]
const WORKING_ARC: [f32; 3] = [1.0, 0xD0 as f32 / 255.0, 0x26 as f32 / 255.0]; // #FFD026

#[cfg_attr(not(windows), allow(dead_code))]
const DONE_FILL: [f32; 3] = [
    0x2E as f32 / 255.0,
    0xC9 as f32 / 255.0,
    0x56 as f32 / 255.0,
]; // #2EC956
#[cfg_attr(not(windows), allow(dead_code))]
const DONE_RING: [f32; 3] = [
    0x0E as f32 / 255.0,
    0x26 as f32 / 255.0,
    0x16 as f32 / 255.0,
];
#[cfg_attr(not(windows), allow(dead_code))]
const DONE_CHECK: [f32; 3] = [1.0, 1.0, 1.0];

/// 按目标 DPI 计算角标画布像素边长（96 DPI → 16px，钳制在 16..=64）。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn overlay_size_for_dpi(dpi: u32) -> u32 {
    if dpi == 0 {
        return BASE_OVERLAY_PX;
    }
    ((BASE_OVERLAY_PX * dpi + 48) / 96).clamp(16, 64)
}

/// Porter-Duff `source-over`（预乘 RGBA 累加）。
#[inline]
#[cfg_attr(not(windows), allow(dead_code))]
fn over(dst: [f32; 4], rgb: [f32; 3], a: f32) -> [f32; 4] {
    let a = a.clamp(0.0, 1.0);
    if a <= 0.0 {
        return dst;
    }
    let inv = 1.0 - a;
    [
        rgb[0] * a + dst[0] * inv,
        rgb[1] * a + dst[1] * inv,
        rgb[2] * a + dst[2] * inv,
        a + dst[3] * inv,
    ]
}

/// 点 `(px, py)` 到线段 `a -> b` 的欧氏距离。
#[inline]
#[cfg_attr(not(windows), allow(dead_code))]
fn dist_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let vx = bx - ax;
    let vy = by - ay;
    let len_sq = vx * vx + vy * vy;
    if len_sq <= 1e-12 {
        return (px - ax).hypot(py - ay);
    }
    let t = (((px - ax) * vx + (py - ay) * vy) / len_sq).clamp(0.0, 1.0);
    let cx = ax + vx * t;
    let cy = ay + vy * t;
    (px - cx).hypot(py - cy)
}

/// 点 `(px, py)` 到圆弧（圆心 `0.5, 0.5`，半径 `r`，起点角 `start_rad`，顺时针扫过
/// `sweep_rad`，屏幕坐标系 y 向下）的最短距离（含圆头端帽）。
#[inline]
#[cfg_attr(not(windows), allow(dead_code))]
fn dist_arc(px: f32, py: f32, r: f32, start_rad: f32, sweep_rad: f32) -> f32 {
    let dx = px - 0.5;
    let dy = py - 0.5;
    let angle = dy.atan2(dx);
    let rel = (angle - start_rad).rem_euclid(std::f32::consts::TAU);
    if rel <= sweep_rad {
        (dx.hypot(dy) - r).abs()
    } else {
        let end_rad = start_rad + sweep_rad;
        let sx = 0.5 + r * start_rad.cos();
        let sy = 0.5 + r * start_rad.sin();
        let ex = 0.5 + r * end_rad.cos();
        let ey = 0.5 + r * end_rad.sin();
        (px - sx).hypot(py - sy).min((px - ex).hypot(py - ey))
    }
}

/// 对归一化画布 `[0, 1]^2` 执行 4×4 超采样，输出直通 RGBA 字节。
#[cfg_attr(not(windows), allow(dead_code))]
fn render_ssaa(size: u32, sample: impl Fn(f32, f32) -> [f32; 4]) -> Vec<u8> {
    const GRID: u32 = 4;
    const INV_SAMPLES: f32 = 1.0 / (GRID * GRID) as f32;
    let inv_size = 1.0 / size as f32;
    let mut out = vec![0u8; (size * size * 4) as usize];

    for y in 0..size {
        for x in 0..size {
            let mut acc = [0.0f32; 4];
            for sy in 0..GRID {
                let ny = (y as f32 + (sy as f32 + 0.5) / GRID as f32) * inv_size;
                for sx in 0..GRID {
                    let nx = (x as f32 + (sx as f32 + 0.5) / GRID as f32) * inv_size;
                    let s = sample(nx, ny);
                    acc[0] += s[0];
                    acc[1] += s[1];
                    acc[2] += s[2];
                    acc[3] += s[3];
                }
            }
            let a = (acc[3] * INV_SAMPLES).clamp(0.0, 1.0);
            let idx = ((y * size + x) * 4) as usize;
            if a > 1e-4 {
                let inv_a = 1.0 / (acc[3] * INV_SAMPLES);
                out[idx] = ((acc[0] * INV_SAMPLES * inv_a).clamp(0.0, 1.0) * 255.0).round() as u8;
                out[idx + 1] =
                    ((acc[1] * INV_SAMPLES * inv_a).clamp(0.0, 1.0) * 255.0).round() as u8;
                out[idx + 2] =
                    ((acc[2] * INV_SAMPLES * inv_a).clamp(0.0, 1.0) * 255.0).round() as u8;
                out[idx + 3] = (a * 255.0).round() as u8;
            }
        }
    }
    out
}

/// 绘制「感叹号黄色」角标（对齐终端 tab 的 StatusDot(Attention)：琥珀金实心圆 + 白色感叹号）。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn compose_attention_rgba(size: u32) -> Vec<u8> {
    render_ssaa(size, |x, y| {
        let dist_c = (x - 0.5).hypot(y - 0.5);
        let mut col = [0.0f32; 4];
        if dist_c <= 0.46 {
            col = over(col, ATTENTION_FILL, 1.0);
        }
        // 感叹号竖杠 + 底部圆点（比例对齐 mt-ui StatusDot::ATTENTION，16×16 上留出清晰金黄缝隙）
        let stem = dist_segment(x, y, 0.50, 0.245, 0.50, 0.525) <= 0.068;
        let dot = (x - 0.50).hypot(y - 0.745) <= 0.072;
        if stem || dot {
            col = over(col, ATTENTION_MARK, 1.0);
        }
        col
    })
}

/// 绘制「旋转黄色」角标的第 `frame` 帧（深色圆底盘 + 暗黄底环 + 115° 亮黄旋转弧）。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn compose_working_rgba(size: u32, frame: usize) -> Vec<u8> {
    let step = std::f32::consts::TAU / SPIN_FRAMES as f32;
    let start_rad = -std::f32::consts::FRAC_PI_2 + (frame % SPIN_FRAMES) as f32 * step;
    let sweep_rad = 115.0_f32.to_radians();
    let ring_r = 0.315;
    let half_w = 0.088;

    render_ssaa(size, |x, y| {
        let dist_c = (x - 0.5).hypot(y - 0.5);
        let mut col = [0.0f32; 4];
        if dist_c <= 0.48 {
            col = over(col, WORKING_BG, 0.92);
        }
        if (dist_c - ring_r).abs() <= half_w {
            col = over(col, WORKING_ARC, 0.28);
        }
        if dist_arc(x, y, ring_r, start_rad, sweep_rad) <= half_w {
            col = over(col, WORKING_ARC, 1.0);
        }
        col
    })
}

/// 绘制「绿色」角标（深绿外描边 + 亮绿实心圆 + 白色对勾）。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn compose_done_rgba(size: u32) -> Vec<u8> {
    render_ssaa(size, |x, y| {
        let dist_c = (x - 0.5).hypot(y - 0.5);
        let mut col = [0.0f32; 4];
        if dist_c <= 0.48 {
            col = over(col, DONE_RING, 0.92);
        }
        if dist_c <= 0.42 {
            col = over(col, DONE_FILL, 1.0);
        }
        let d1 = dist_segment(x, y, 0.27, 0.52, 0.43, 0.68);
        let d2 = dist_segment(x, y, 0.43, 0.68, 0.74, 0.34);
        if d1.min(d2) <= 0.068 {
            col = over(col, DONE_CHECK, 1.0);
        }
        col
    })
}

/// 任务栏点击判定的纯逻辑：综合激活类型、目标窗口类名、键盘修饰态与托盘防重窗。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn is_taskbar_click_activation(
    is_wa_active: bool,
    root_class: &str,
    under_tray_notify: bool,
    keyboard_switch_down: bool,
    suppressed_by_external: bool,
) -> bool {
    if !is_wa_active || under_tray_notify || keyboard_switch_down || suppressed_by_external {
        return false;
    }
    matches!(
        root_class,
        "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "TaskListThumbnailWnd"
    )
}

// ─── 对外句柄 ────────────────────────────────────────────────

/// 任务栏角标控制器。**主线程持有**，drop 时清除角标、摘掉子类化并收掉后台线程。
pub struct TaskbarBadgeController {
    handle: Option<platform::TaskbarHandle>,
    /// 点击快照（与主窗口子类化回调共享，见模块注释「点击快照」）。
    snapshot: Arc<Mutex<ClickSnapshot>>,
    last_badge: Option<TaskbarBadge>,
    last_reduced_motion: bool,
}

impl TaskbarBadgeController {
    /// 启动任务栏角标控制器，返回句柄与点击事件接收端。
    ///
    /// 非 Windows 或取不到 HWND 时退化为空壳，不阻断主窗口启动。
    pub fn start(window: &gpui::Window) -> (Self, UnboundedReceiver<TaskbarBadgeEvent>) {
        let (tx, rx) = mpsc::unbounded();
        let reduced_motion = mt_ui::motion::reduce_motion();
        let snapshot = Arc::new(Mutex::new(ClickSnapshot::default()));
        let handle = main_window_handle(window)
            .and_then(|hwnd| platform::start(hwnd, reduced_motion, snapshot.clone(), tx));
        (
            Self {
                handle,
                snapshot,
                last_badge: None,
                last_reduced_motion: reduced_motion,
            },
            rx,
        )
    }

    /// 推送最新聚合后的角标状态与它代表的跳转目标。
    ///
    /// 点击快照每次都刷新（角标档位没变、代表的 pane 也可能换了）；往后台线程的推送
    /// 在角标相同且减弱动效未变时去重跳过。
    pub fn push(&mut self, badge: TaskbarBadge, target: Option<TaskbarJumpTarget>) {
        let Some(handle) = self.handle.as_ref() else {
            return;
        };
        {
            // 子类化回调与这里同在 UI 线程、各自只短暂持锁，不会真的争用；
            // 中毒也照常写（快照是整体覆盖，不存在写到一半的状态）
            let mut snapshot = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            snapshot.badge = badge;
            snapshot.target = target;
        }
        let reduced_motion = mt_ui::motion::reduce_motion();
        if self.last_badge == Some(badge) && self.last_reduced_motion == reduced_motion {
            return;
        }
        self.last_badge = Some(badge);
        self.last_reduced_motion = reduced_motion;
        handle.push(badge, reduced_motion);
    }
}

// ─── 平台实现 ────────────────────────────────────────────────

#[cfg(not(windows))]
mod platform {
    use std::sync::{Arc, Mutex};

    use super::{ClickSnapshot, TaskbarBadge, TaskbarBadgeEvent};
    use futures::channel::mpsc::UnboundedSender;

    pub struct TaskbarHandle;

    pub fn start(
        _main_hwnd: isize,
        _reduced_motion: bool,
        _snapshot: Arc<Mutex<ClickSnapshot>>,
        _events: UnboundedSender<TaskbarBadgeEvent>,
    ) -> Option<TaskbarHandle> {
        None
    }

    impl TaskbarHandle {
        pub fn push(&self, _badge: TaskbarBadge, _reduced_motion: bool) {}
    }
}

#[cfg(windows)]
mod platform {
    use std::cell::Cell;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use futures::channel::mpsc::UnboundedSender;
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
        DeleteObject, HBITMAP,
    };
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VK_LWIN, VK_MENU, VK_RWIN, VK_TAB,
    };
    use windows::Win32::UI::Shell::{
        DefSubclassProc, ITaskbarList3, RemoveWindowSubclass, SetWindowSubclass, TaskbarList,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateIconIndirect, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow,
        DispatchMessageW, EVENT_SYSTEM_FOREGROUND, GA_PARENT, GA_ROOT, GWLP_USERDATA, GetAncestor,
        GetClassNameW, GetCursorPos, GetMessageW, GetSystemMetrics, GetWindowLongPtrW, HICON,
        ICONINFO, IsIconic, IsWindow, KillTimer, MSG, OBJID_WINDOW, PostMessageW, PostQuitMessage,
        RegisterClassW, RegisterWindowMessageW, SIZE_MINIMIZED, SM_CXSMICON, SetTimer,
        SetWindowLongPtrW, TranslateMessage, WA_ACTIVE, WA_INACTIVE, WINEVENT_OUTOFCONTEXT,
        WINEVENT_SKIPOWNPROCESS, WM_ACTIVATE, WM_APP, WM_DESTROY, WM_DPICHANGED, WM_NCDESTROY,
        WM_SIZE, WM_TIMER, WNDCLASSW, WS_EX_TOOLWINDOW, WS_OVERLAPPED, WindowFromPoint,
    };
    use windows::core::{PCWSTR, w};

    use super::{
        ClickContext, ClickSnapshot, LAST_EXTERNAL_SUMMON_MS, SPIN_FRAMES, SPIN_INTERVAL_MS,
        SPIN_INTERVAL_REDUCED_MS, SPIN_PERIOD_MS, SPIN_PERIOD_REDUCED_MS, TaskbarBadge,
        TaskbarBadgeEvent, click_should_jump, compose_attention_rgba, compose_done_rgba,
        compose_working_rgba, is_shell_foreground_class, is_suppressed_by_external_summon,
        is_taskbar_click_activation, monotonic_ms, overlay_size_for_dpi, spin_frame_for_elapsed,
    };

    // ─── 前台监听（WinEvent 钩子回调写、UI 线程读） ──────────
    //
    // 钩子回调没有用户数据指针可带，只能落在静态量上；进程里只有一个主窗口，
    // 与 [`LAST_EXTERNAL_SUMMON_MS`] 同一个口径。

    /// 前台监听钩子是否在工作。没装上时「窗口本来就在前面」这一条不参与判定。
    static FG_HOOK_ACTIVE: AtomicBool = AtomicBool::new(false);
    /// 「别的程序拿到前台」的累计次数（只增不减；外壳界面不算，本进程窗口不进钩子）。
    static OTHER_FG_EPOCH: AtomicU64 = AtomicU64::new(0);
    /// 最近一个拿到前台的别的程序的顶层窗口（判「给它让位被顺带激活」用）。
    static LAST_OTHER_FG_HWND: AtomicIsize = AtomicIsize::new(0);

    /// 主窗口子类化唯一 ID（"MTTB"），不与 `native_view.rs` 冲突。
    const TASKBAR_SUBCLASS_ID: usize = 0x4D54_5442;
    /// 后台线程唤醒消息。
    const WM_BADGE_SYNC: u32 = WM_APP + 11;
    /// 旋转帧定时器 ID。
    const SPIN_TIMER_ID: usize = 1;
    /// 首次启动任务栏按钮尚未就绪时的短重试定时器 ID。
    const RETRY_TIMER_ID: usize = 2;
    const RETRY_INTERVAL_MS: u32 = 300;
    const MAX_RETRY_ATTEMPTS: u8 = 5;

    enum Command {
        SetState {
            badge: TaskbarBadge,
            reduced_motion: bool,
        },
        /// 收到 `TaskbarButtonCreated` / `TaskbarCreated`：重建 COM 实例并重设角标。
        RebuildTaskbar,
        /// 收到 `WM_DPICHANGED`：刷新图标尺寸并重设角标。
        RefreshDpi,
        Quit,
    }

    struct OwnedIcon(HICON);

    impl Drop for OwnedIcon {
        fn drop(&mut self) {
            // SAFETY: 由 CreateIconIndirect 创建，本结构独占，销毁一次。
            unsafe {
                let _ = DestroyIcon(self.0);
            }
        }
    }

    struct OwnedBitmap(HBITMAP);

    impl Drop for OwnedBitmap {
        fn drop(&mut self) {
            // SAFETY: 由 CreateDIBSection / CreateBitmap 创建，本结构独占。
            unsafe {
                let _ = DeleteObject(self.0.into());
            }
        }
    }

    /// 针对某一画布像素尺寸预生成的全套角标句柄缓存。
    struct IconCache {
        size: u32,
        attention: Option<OwnedIcon>,
        done: Option<OwnedIcon>,
        working: Vec<Option<OwnedIcon>>,
    }

    impl IconCache {
        fn build(size: u32) -> Self {
            let attention = make_icon_from_rgba(size, &compose_attention_rgba(size));
            let done = make_icon_from_rgba(size, &compose_done_rgba(size));
            let working = (0..SPIN_FRAMES)
                .map(|frame| make_icon_from_rgba(size, &compose_working_rgba(size, frame)))
                .collect();
            Self {
                size,
                attention,
                done,
                working,
            }
        }
    }

    #[cfg(test)]
    pub(super) fn build_icon_cache_for_test(size: u32) -> bool {
        let cache = IconCache::build(size);
        let ok = cache.attention.as_ref().is_some_and(|i| !i.0.is_invalid())
            && cache.done.as_ref().is_some_and(|i| !i.0.is_invalid())
            && cache.working.len() == SPIN_FRAMES
            && cache
                .working
                .iter()
                .all(|slot| slot.as_ref().is_some_and(|i| !i.0.is_invalid()));
        drop(cache);
        ok
    }

    /// 挂在主窗口子类化 `dwRefData` 里的轻上下文（在 UI 线程创建与释放）。
    struct SubclassCtx {
        tx: Sender<Command>,
        worker_hwnd: isize,
        events: UnboundedSender<TaskbarBadgeEvent>,
        taskbar_button_created: u32,
        /// 点击快照（主线程 [`super::TaskbarBadgeController::push`] 写，这里在点击那一刻读）。
        snapshot: Arc<Mutex<ClickSnapshot>>,
        /// 上次激活时的 [`OTHER_FG_EPOCH`]。只在 UI 线程读写。
        seen_epoch: Cell<u64>,
        /// 自上次激活以来窗口被最小化过。只在 UI 线程读写。
        minimized_since_active: Cell<bool>,
    }

    impl SubclassCtx {
        fn notify_worker(&self, cmd: Command) {
            if self.tx.send(cmd).is_ok() {
                wake_hwnd(self.worker_hwnd);
            }
        }

        /// 主窗口被激活（`WA_ACTIVE` / `WA_CLICKACTIVE`）。只在 UI 线程、gpui 处理激活之前调用。
        ///
        /// 是点任务栏图标唤起的，就按点击那一刻的快照判跳不跳；不论是不是，都把
        /// 「上次激活」的两样记录翻到这一刻。
        fn on_activated(&self, hwnd: HWND, wparam: WPARAM) {
            let epoch = OTHER_FG_EPOCH.load(Ordering::Acquire);
            let active_kind = (wparam.0 & 0xFFFF) as u32;
            if active_kind == WA_ACTIVE && detect_taskbar_click() {
                // 高位字是「被激活时是否最小化」；有的还原路径先还原再激活，再看一眼
                // 自上次激活以来记下的最小化
                // SAFETY: 只读查询主窗口状态
                let iconic_now =
                    ((wparam.0 >> 16) & 0xFFFF) != 0 || unsafe { IsIconic(hwnd) }.as_bool();
                let was_minimized = self.minimized_since_active.get() || iconic_now;
                // 与主线程同在 UI 线程，`push` 只在赋值那一瞬持锁，正常拿得到；
                // 万一拿不到就当角标没亮 —— 宁可不跳也不乱跳
                let snapshot = self
                    .snapshot
                    .try_lock()
                    .map(|guard| guard.clone())
                    .unwrap_or_default();
                let click = ClickContext {
                    badge: snapshot.badge,
                    was_minimized,
                    was_foreground: FG_HOOK_ACTIVE.load(Ordering::Acquire)
                        && epoch == self.seen_epoch.get(),
                    yielded_by_other: !was_minimized && last_other_yielded(),
                };
                let jump = click_should_jump(click);
                tracing::info!(
                    "[taskbar] click detected {click:?} target={} jump={jump}",
                    snapshot.target.is_some()
                );
                if jump && let Some(target) = snapshot.target {
                    let _ = self.events.unbounded_send(TaskbarBadgeEvent::Jump(target));
                }
            }
            self.seen_epoch.set(epoch);
            self.minimized_since_active.set(false);
        }
    }

    /// 最近一个拿到前台的别的程序此刻已最小化或已关掉。
    fn last_other_yielded() -> bool {
        let raw = LAST_OTHER_FG_HWND.load(Ordering::Acquire);
        if raw == 0 {
            return false;
        }
        let other = HWND(raw as *mut c_void);
        // SAFETY: 只读查询；句柄失效时 IsWindow 返回 false，IsIconic 不会被调用
        unsafe { !IsWindow(Some(other)).as_bool() || IsIconic(other).as_bool() }
    }

    /// `EVENT_SYSTEM_FOREGROUND` 的进程外回调：经后台线程的消息循环派发。
    ///
    /// 装钩子时带了 `WINEVENT_SKIPOWNPROCESS`，本进程的窗口（主窗口、对话框、托盘菜单）
    /// 根本进不来；外壳界面在这里滤掉，剩下的才算「别的程序到了前台」。
    unsafe extern "system" fn foreground_event_proc(
        _hook: HWINEVENTHOOK,
        event: u32,
        hwnd: HWND,
        id_object: i32,
        _id_child: i32,
        _event_thread: u32,
        _event_time: u32,
    ) {
        if event != EVENT_SYSTEM_FOREGROUND || hwnd.0.is_null() || id_object != OBJID_WINDOW.0 {
            return;
        }
        if is_shell_foreground_class(&window_class_name(hwnd)) {
            return;
        }
        LAST_OTHER_FG_HWND.store(hwnd.0 as isize, Ordering::Release);
        OTHER_FG_EPOCH.fetch_add(1, Ordering::AcqRel);
    }

    /// 在后台线程上装前台监听钩子（进程外回调要求装钩子的线程跑消息循环）。
    fn install_foreground_hook() -> Option<HWINEVENTHOOK> {
        // SAFETY: 标准 WinEvent 钩子注册；回调是无状态的 `extern "system"` 函数
        let hook = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(foreground_event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        if hook.is_invalid() {
            tracing::warn!("[taskbar] 前台监听钩子安装失败，任务栏点击只按角标判定是否跳转");
            return None;
        }
        FG_HOOK_ACTIVE.store(true, Ordering::Release);
        Some(hook)
    }

    fn wake_hwnd(hwnd: isize) {
        if hwnd == 0 {
            return;
        }
        // SAFETY: PostMessageW 跨线程投递是设计用法；目标窗口已销毁时返回错误并忽略。
        unsafe {
            let _ = PostMessageW(
                Some(HWND(hwnd as *mut c_void)),
                WM_BADGE_SYNC,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }

    /// 主线程持有的任务栏角标句柄。
    pub struct TaskbarHandle {
        tx: Sender<Command>,
        worker_hwnd: isize,
        main_hwnd: isize,
        /// `SubclassCtx` 裸指针；仅在 UI 线程 `drop` 或 `WM_NCDESTROY` 里释放一次。
        subclass_ctx: *mut SubclassCtx,
        thread: Option<JoinHandle<()>>,
    }

    impl TaskbarHandle {
        pub fn push(&self, badge: TaskbarBadge, reduced_motion: bool) {
            if self
                .tx
                .send(Command::SetState {
                    badge,
                    reduced_motion,
                })
                .is_ok()
            {
                wake_hwnd(self.worker_hwnd);
            }
        }
    }

    impl Drop for TaskbarHandle {
        fn drop(&mut self) {
            // 先在 UI 线程摘掉主窗口子类化（`RemoveWindowSubclass` 成功说明还没走过
            // `WM_NCDESTROY`，此处安全收回 ctx；否则已在 `WM_NCDESTROY` 里释放）。
            if !self.subclass_ctx.is_null() {
                // SAFETY: `TaskbarHandle` 由主线程持有并在主线程 drop，与子类化注册同线程。
                unsafe {
                    let removed = RemoveWindowSubclass(
                        HWND(self.main_hwnd as *mut c_void),
                        Some(taskbar_subclass_proc),
                        TASKBAR_SUBCLASS_ID,
                    )
                    .as_bool();
                    if removed {
                        drop(Box::from_raw(self.subclass_ctx));
                    }
                }
                self.subclass_ctx = std::ptr::null_mut();
            }

            let _ = self.tx.send(Command::Quit);
            wake_hwnd(self.worker_hwnd);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    pub fn start(
        main_hwnd: isize,
        reduced_motion: bool,
        snapshot: Arc<Mutex<ClickSnapshot>>,
        events: UnboundedSender<TaskbarBadgeEvent>,
    ) -> Option<TaskbarHandle> {
        let (tx, rx) = channel::<Command>();
        let (ready_tx, ready_rx) = channel::<isize>();
        let thread = std::thread::Builder::new()
            .name("mt-taskbar".into())
            .spawn(move || run_worker(main_hwnd, reduced_motion, rx, ready_tx))
            .ok()?;

        let worker_hwnd = ready_rx.recv_timeout(Duration::from_secs(5)).ok()?;
        if worker_hwnd == 0 {
            let _ = thread.join();
            return None;
        }

        // 在主窗口挂轻量子类化：接 `TaskbarButtonCreated` / `WM_DPICHANGED` / `WM_SIZE` /
        // `WM_ACTIVATE`。
        // SAFETY: `start` 在 GPUI 主线程调用，与主窗口创建线程一致。
        let taskbar_button_created = unsafe { RegisterWindowMessageW(w!("TaskbarButtonCreated")) };
        let ctx_ptr = Box::into_raw(Box::new(SubclassCtx {
            tx: tx.clone(),
            worker_hwnd,
            events,
            taskbar_button_created,
            snapshot,
            // 主窗口此刻正当前台（刚建出来），以现在的计数为起点
            seen_epoch: Cell::new(OTHER_FG_EPOCH.load(Ordering::Acquire)),
            minimized_since_active: Cell::new(false),
        }));
        let installed = unsafe {
            SetWindowSubclass(
                HWND(main_hwnd as *mut c_void),
                Some(taskbar_subclass_proc),
                TASKBAR_SUBCLASS_ID,
                ctx_ptr as usize,
            )
            .as_bool()
        };
        let subclass_ctx = if installed {
            ctx_ptr
        } else {
            // SAFETY: 注册失败，子类化回调不会被调用，立即收回刚分配的 Box。
            unsafe {
                drop(Box::from_raw(ctx_ptr));
            }
            tracing::warn!("[taskbar] 主窗口子类化失败，任务栏点击定位与重建监听不可用");
            std::ptr::null_mut()
        };

        Some(TaskbarHandle {
            tx,
            worker_hwnd,
            main_hwnd,
            subclass_ctx,
            thread: Some(thread),
        })
    }

    // ─── 主窗口子类化回调（UI 线程） ─────────────────────────

    unsafe extern "system" fn taskbar_subclass_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        id: usize,
        ref_data: usize,
    ) -> LRESULT {
        // SAFETY: 按 Win32 子类化约定执行；ref_data 为 start() 分配的 SubclassCtx。
        unsafe {
            let ctx = ref_data as *mut SubclassCtx;
            if !ctx.is_null() {
                if msg == WM_NCDESTROY {
                    let _ = RemoveWindowSubclass(hwnd, Some(taskbar_subclass_proc), id);
                    drop(Box::from_raw(ctx));
                    return DefSubclassProc(hwnd, msg, wparam, lparam);
                }

                let tbc = (*ctx).taskbar_button_created;
                if tbc != 0 && msg == tbc {
                    (*ctx).notify_worker(Command::RebuildTaskbar);
                } else if msg == WM_DPICHANGED {
                    (*ctx).notify_worker(Command::RefreshDpi);
                } else if msg == WM_SIZE && wparam.0 as u32 == SIZE_MINIMIZED {
                    (*ctx).minimized_since_active.set(true);
                } else if msg == WM_ACTIVATE && (wparam.0 & 0xFFFF) as u32 != WA_INACTIVE {
                    (*ctx).on_activated(hwnd, wparam);
                }
            }
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }
    }

    /// 同步探测本次 `WM_ACTIVATE(WA_ACTIVE)` 是否源于用户左键点击任务栏图标。
    fn detect_taskbar_click() -> bool {
        let now = monotonic_ms();
        let last_summon = LAST_EXTERNAL_SUMMON_MS.load(Ordering::Acquire);
        let suppressed = is_suppressed_by_external_summon(now, last_summon);

        // SAFETY: 纯只读 Win32 状态查询，无窗口修改副作用。
        unsafe {
            let key_down = |vk: u16| (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0;
            let keyboard_switch = key_down(VK_MENU.0)
                || key_down(VK_TAB.0)
                || key_down(VK_LWIN.0)
                || key_down(VK_RWIN.0);

            let mut pt = POINT::default();
            if GetCursorPos(&mut pt).is_err() {
                return false;
            }
            let hit = WindowFromPoint(pt);
            if hit.0.is_null() {
                return false;
            }
            let root = GetAncestor(hit, GA_ROOT);
            let root_hwnd = if root.0.is_null() { hit } else { root };
            let root_class = window_class_name(root_hwnd);
            let under_tray = is_under_tray_notify(hit);

            is_taskbar_click_activation(true, &root_class, under_tray, keyboard_switch, suppressed)
        }
    }

    fn window_class_name(hwnd: HWND) -> String {
        let mut buf = [0u16; 128];
        // SAFETY: buf 合法可写，GetClassNameW 返回写入的 UTF-16 码元数（不含 NUL）。
        let len = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
        if len == 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..len.min(buf.len())])
    }

    /// 检查光标命中窗口或其父链是否落在托盘通知区（`TrayNotifyWnd` / 溢出托盘窗）。
    fn is_under_tray_notify(mut hwnd: HWND) -> bool {
        for _ in 0..16 {
            if hwnd.0.is_null() {
                break;
            }
            let cls = window_class_name(hwnd);
            if matches!(
                cls.as_str(),
                "TrayNotifyWnd"
                    | "NotifyIconOverflowWindow"
                    | "TopLevelWindowForOverflowXamlIsland"
            ) {
                return true;
            }
            // SAFETY: 只读父链遍历。
            hwnd = unsafe { GetAncestor(hwnd, GA_PARENT) };
        }
        false
    }

    // ─── 后台 STA 线程（COM + 定时器） ───────────────────────

    fn run_worker(
        main_hwnd: isize,
        reduced_motion: bool,
        rx: Receiver<Command>,
        ready: Sender<isize>,
    ) {
        // SAFETY: 本线程独占 STA 初始化，退出前保证所有 COM 对象释放完毕再反初始化。
        let com_ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();

        run_worker_loop(main_hwnd, reduced_motion, rx, ready);

        if com_ok {
            // SAFETY: 此时 `WorkerThread`（连同 `ITaskbarList3`）已在 `WM_DESTROY` 中释放。
            unsafe {
                CoUninitialize();
            }
        }
    }

    fn run_worker_loop(
        main_hwnd: isize,
        reduced_motion: bool,
        rx: Receiver<Command>,
        ready: Sender<isize>,
    ) {
        let Some(hwnd) = create_worker_window() else {
            let _ = ready.send(0);
            return;
        };

        let main = HWND(main_hwnd as *mut c_void);
        // SAFETY: 注册系统广播消息号。
        let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        let initial_size = current_overlay_size(main);

        let taskbar = create_taskbar_list();
        let fg_hook = install_foreground_hook();
        tracing::info!(
            "[taskbar] worker started size={} com_ready={} fg_hook={}",
            initial_size,
            taskbar.is_some(),
            fg_hook.is_some()
        );
        let mut state = Box::new(WorkerThread {
            rx,
            main_hwnd: main,
            taskbar_created,
            taskbar,
            fg_hook,
            cache: IconCache::build(initial_size),
            badge: TaskbarBadge::None,
            reduced_motion,
            spin_frame: 0,
            spin_started: Instant::now(),
            spin_ticks: 0,
            spin_timer_ms: None,
            retry_left: 0,
        });
        state.sync_timer(hwnd);

        // SAFETY: USERDATA 只归本线程 worker_wndproc 访问，WM_DESTROY 时回收释放。
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
        }

        if ready.send(hwnd.0 as isize).is_err() {
            // SAFETY: 主线程已超时放弃，立即销毁窗口走 WM_DESTROY 收尾。
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return;
        }

        let mut msg = MSG::default();
        // SAFETY: 标准消息循环。
        unsafe {
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    fn create_worker_window() -> Option<HWND> {
        const CLASS_NAME: PCWSTR = w!("MiniTermTaskbarWorker");
        // SAFETY: 标准隐藏顶层窗口创建；重复注册返回 0 不视为失败。
        unsafe {
            let hinstance: HINSTANCE = GetModuleHandleW(None).ok()?.into();
            let class = WNDCLASSW {
                lpfnWndProc: Some(worker_wndproc),
                hInstance: hinstance,
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };
            RegisterClassW(&class);
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                CLASS_NAME,
                w!("mini-term taskbar"),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinstance),
                None,
            )
            .ok()
        }
    }

    fn create_taskbar_list() -> Option<ITaskbarList3> {
        // SAFETY: 在已 CoInitializeEx(STA) 的后台线程中创建标准 Shell COM 对象。
        unsafe {
            let list: ITaskbarList3 =
                CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER).ok()?;
            list.HrInit().ok()?;
            Some(list)
        }
    }

    fn current_overlay_size(main_hwnd: HWND) -> u32 {
        // SAFETY: 只读查询主窗口所在显示器 DPI；若返回 0 则退回系统小图标尺寸。
        let dpi = unsafe { GetDpiForWindow(main_hwnd) };
        if dpi > 0 {
            return overlay_size_for_dpi(dpi);
        }
        let sm = unsafe { GetSystemMetrics(SM_CXSMICON) };
        if sm > 0 {
            (sm as u32).clamp(16, 64)
        } else {
            super::BASE_OVERLAY_PX
        }
    }

    struct WorkerThread {
        rx: Receiver<Command>,
        main_hwnd: HWND,
        taskbar_created: u32,
        taskbar: Option<ITaskbarList3>,
        /// 前台监听钩子（本线程装、本线程在 `teardown` 里摘）。
        fg_hook: Option<HWINEVENTHOOK>,
        cache: IconCache,
        badge: TaskbarBadge,
        reduced_motion: bool,
        spin_frame: usize,
        spin_started: Instant,
        spin_ticks: u64,
        spin_timer_ms: Option<u32>,
        retry_left: u8,
    }

    impl WorkerThread {
        fn drain(&mut self, hwnd: HWND) -> bool {
            let mut quit = false;
            let mut need_apply = false;
            let mut need_rebuild = false;
            let mut need_dpi = false;
            let prev_badge = self.badge;
            let prev_spin_ticks = self.spin_ticks;

            while let Ok(cmd) = self.rx.try_recv() {
                match cmd {
                    Command::SetState {
                        badge,
                        reduced_motion,
                    } => {
                        if self.badge != badge {
                            self.badge = badge;
                            if badge == TaskbarBadge::Working {
                                self.spin_frame = 0;
                                self.spin_started = Instant::now();
                                self.spin_ticks = 0;
                            }
                            need_apply = true;
                        }
                        if self.reduced_motion != reduced_motion {
                            self.reduced_motion = reduced_motion;
                        }
                    }
                    Command::RebuildTaskbar => {
                        need_rebuild = true;
                        need_apply = true;
                    }
                    Command::RefreshDpi => {
                        need_dpi = true;
                        need_apply = true;
                    }
                    Command::Quit => {
                        quit = true;
                    }
                }
            }

            if quit {
                return true;
            }

            if need_rebuild {
                self.taskbar = create_taskbar_list();
            }
            if need_dpi {
                self.ensure_cache_dpi();
            }
            self.sync_timer(hwnd);
            if need_apply {
                let ok = self.apply_overlay(hwnd, true);
                if prev_badge != self.badge {
                    tracing::info!(
                        "[taskbar] badge {:?} -> {:?} size={} spin_ticks={} ok={}",
                        prev_badge,
                        self.badge,
                        self.cache.size,
                        if prev_badge == TaskbarBadge::Working {
                            prev_spin_ticks
                        } else {
                            0
                        },
                        ok
                    );
                } else if need_rebuild || need_dpi {
                    tracing::info!(
                        "[taskbar] refresh rebuild={} dpi={} badge={:?} size={} com_ready={} ok={}",
                        need_rebuild,
                        need_dpi,
                        self.badge,
                        self.cache.size,
                        self.taskbar.is_some(),
                        ok
                    );
                }
            }
            false
        }

        fn ensure_cache_dpi(&mut self) {
            let desired = current_overlay_size(self.main_hwnd);
            if desired != self.cache.size {
                self.cache = IconCache::build(desired);
            }
        }

        fn sync_timer(&mut self, hwnd: HWND) {
            let want = if self.badge == TaskbarBadge::Working {
                Some(if self.reduced_motion {
                    SPIN_INTERVAL_REDUCED_MS
                } else {
                    SPIN_INTERVAL_MS
                })
            } else {
                None
            };
            if self.spin_timer_ms == want {
                return;
            }
            // SAFETY: 定时器归本隐藏窗口持有。
            unsafe {
                if self.spin_timer_ms.is_some() {
                    let _ = KillTimer(Some(hwnd), SPIN_TIMER_ID);
                }
                if let Some(ms) = want {
                    let _ = SetTimer(Some(hwnd), SPIN_TIMER_ID, ms, None);
                }
            }
            self.spin_timer_ms = want;
        }

        fn on_spin_timer(&mut self, hwnd: HWND) {
            if self.badge != TaskbarBadge::Working {
                self.sync_timer(hwnd);
                return;
            }
            let period_ms = if self.reduced_motion {
                SPIN_PERIOD_REDUCED_MS
            } else {
                SPIN_PERIOD_MS
            };
            let next_frame =
                spin_frame_for_elapsed(self.spin_started.elapsed().as_millis(), period_ms);
            if next_frame == self.spin_frame {
                return;
            }
            self.spin_frame = next_frame;
            self.spin_ticks = self.spin_ticks.saturating_add(1);
            let _ = self.apply_overlay(hwnd, false);
        }

        fn on_retry_timer(&mut self, hwnd: HWND) {
            if self.retry_left == 0 {
                // SAFETY: 定时器归本隐藏窗口持有。
                unsafe {
                    let _ = KillTimer(Some(hwnd), RETRY_TIMER_ID);
                }
                return;
            }
            self.retry_left -= 1;
            if self.taskbar.is_none() {
                self.taskbar = create_taskbar_list();
            }
            let ok = self.apply_overlay_once();
            if ok || self.retry_left == 0 {
                self.retry_left = 0;
                // SAFETY: 同上。
                unsafe {
                    let _ = KillTimer(Some(hwnd), RETRY_TIMER_ID);
                }
            }
        }

        fn apply_overlay(&mut self, hwnd: HWND, allow_retry: bool) -> bool {
            if allow_retry && self.taskbar.is_none() {
                self.taskbar = create_taskbar_list();
            }
            if self.apply_overlay_once() {
                if self.retry_left > 0 {
                    self.retry_left = 0;
                    // SAFETY: 定时器归本隐藏窗口持有。
                    unsafe {
                        let _ = KillTimer(Some(hwnd), RETRY_TIMER_ID);
                    }
                }
                true
            } else {
                if allow_retry && self.badge != TaskbarBadge::None {
                    self.retry_left = MAX_RETRY_ATTEMPTS;
                    // SAFETY: 同上。
                    unsafe {
                        let _ = SetTimer(Some(hwnd), RETRY_TIMER_ID, RETRY_INTERVAL_MS, None);
                    }
                }
                false
            }
        }

        fn apply_overlay_once(&self) -> bool {
            let Some(taskbar) = self.taskbar.as_ref() else {
                return false;
            };
            let (hicon, desc) = match self.badge {
                TaskbarBadge::None => (HICON::default(), PCWSTR::null()),
                TaskbarBadge::Attention => {
                    let Some(icon) = self.cache.attention.as_ref() else {
                        return false;
                    };
                    (icon.0, w!("Attention"))
                }
                TaskbarBadge::Working => {
                    let Some(icon) = self
                        .cache
                        .working
                        .get(self.spin_frame % SPIN_FRAMES)
                        .and_then(|i| i.as_ref())
                    else {
                        return false;
                    };
                    (icon.0, w!("Working"))
                }
                TaskbarBadge::Done => {
                    let Some(icon) = self.cache.done.as_ref() else {
                        return false;
                    };
                    (icon.0, w!("Done"))
                }
            };
            // SAFETY: `taskbar` 在本 STA 线程创建，`hicon` 在调用期间有效且由本线程缓存持有。
            unsafe { taskbar.SetOverlayIcon(self.main_hwnd, hicon, desc) }.is_ok()
        }

        fn teardown(&mut self, hwnd: HWND) {
            // SAFETY: 停掉本窗口持有的全部定时器。
            unsafe {
                let _ = KillTimer(Some(hwnd), SPIN_TIMER_ID);
                let _ = KillTimer(Some(hwnd), RETRY_TIMER_ID);
            }
            self.spin_timer_ms = None;
            self.retry_left = 0;
            if let Some(hook) = self.fg_hook.take() {
                FG_HOOK_ACTIVE.store(false, Ordering::Release);
                // SAFETY: 钩子由本线程的 `install_foreground_hook` 装上，只摘这一次。
                unsafe {
                    let _ = UnhookWinEvent(hook);
                }
            }
            if let Some(taskbar) = self.taskbar.as_ref() {
                // SAFETY: 退出前尝试清空残留角标；主窗口已销毁时返回错误并忽略。
                unsafe {
                    let _ =
                        taskbar.SetOverlayIcon(self.main_hwnd, HICON::default(), PCWSTR::null());
                }
            }
            self.taskbar = None;
        }
    }

    unsafe extern "system" fn worker_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        // SAFETY: USERDATA 只在本线程创建与销毁；DestroyWindow 同步走 WM_DESTROY，
        // 故各分支不跨越 DestroyWindow 持有 `&mut`。
        unsafe {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WorkerThread;
            if ptr.is_null() {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            match msg {
                WM_BADGE_SYNC => {
                    let quit = (*ptr).drain(hwnd);
                    if quit {
                        let _ = DestroyWindow(hwnd);
                    }
                    LRESULT(0)
                }
                WM_TIMER if wparam.0 == SPIN_TIMER_ID => {
                    (*ptr).on_spin_timer(hwnd);
                    LRESULT(0)
                }
                WM_TIMER if wparam.0 == RETRY_TIMER_ID => {
                    (*ptr).on_retry_timer(hwnd);
                    LRESULT(0)
                }
                WM_DESTROY => {
                    (*ptr).teardown(hwnd);
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    drop(Box::from_raw(ptr));
                    PostQuitMessage(0);
                    LRESULT(0)
                }
                other if other != 0 && other == (*ptr).taskbar_created => {
                    (*ptr).taskbar = create_taskbar_list();
                    let ok = (*ptr).apply_overlay(hwnd, true);
                    tracing::info!(
                        "[taskbar] TaskbarCreated rebuilt com_ready={} badge={:?} ok={}",
                        (*ptr).taskbar.is_some(),
                        (*ptr).badge,
                        ok
                    );
                    LRESULT(0)
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }
    }

    /// 把直通 RGBA 像素缓冲区转为 32bpp 预乘 BGRA `HICON`。
    fn make_icon_from_rgba(size: u32, rgba: &[u8]) -> Option<OwnedIcon> {
        let size_i = size as i32;
        let pixels = (size * size) as usize;
        if rgba.len() != pixels * 4 {
            return None;
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size_i,
                biHeight: -size_i, // top-down，行序与 rgba 一致
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        // SAFETY: 仅读写刚创建的 DIBSection 与 1bpp 掩码位图。
        unsafe {
            let mut bits: *mut c_void = std::ptr::null_mut();
            let color_bitmap =
                OwnedBitmap(CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?);
            if bits.is_null() {
                return None;
            }
            let dst = std::slice::from_raw_parts_mut(bits as *mut u8, pixels * 4);
            for i in 0..pixels {
                let (r, g, b, a) = (
                    rgba[i * 4] as u32,
                    rgba[i * 4 + 1] as u32,
                    rgba[i * 4 + 2] as u32,
                    rgba[i * 4 + 3] as u32,
                );
                let premul = |c: u32| ((c * a + 127) / 255) as u8;
                dst[i * 4] = premul(b);
                dst[i * 4 + 1] = premul(g);
                dst[i * 4 + 2] = premul(r);
                dst[i * 4 + 3] = a as u8;
            }

            let mask_stride = (((size_i + 31) / 32) * 4) as usize;
            let mask_bits = vec![0u8; mask_stride * size as usize];
            let mask = CreateBitmap(
                size_i,
                size_i,
                1,
                1,
                Some(mask_bits.as_ptr() as *const c_void),
            );
            if mask.is_invalid() {
                return None;
            }
            let mask_bitmap = OwnedBitmap(mask);

            let info = ICONINFO {
                fIcon: true.into(),
                xHotspot: 0,
                yHotspot: 0,
                hbmMask: mask_bitmap.0,
                hbmColor: color_bitmap.0,
            };
            let icon = CreateIconIndirect(&info).ok()?;
            Some(OwnedIcon(icon))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{AiProjectEntry, AiProjectKind};

    fn counts(attention: usize, working: usize, done: usize) -> AiProjects {
        AiProjects {
            attention,
            working,
            done,
            entries: vec![],
        }
    }

    #[test]
    fn 角标优先级与系统托盘一致_黄叹号大于黄转圈大于绿大于无() {
        assert_eq!(badge_from_projects(&counts(0, 0, 0)), TaskbarBadge::None);
        assert_eq!(badge_from_projects(&counts(0, 0, 2)), TaskbarBadge::Done);
        assert_eq!(badge_from_projects(&counts(0, 1, 2)), TaskbarBadge::Working);
        assert_eq!(
            badge_from_projects(&counts(1, 1, 2)),
            TaskbarBadge::Attention
        );
        assert_eq!(
            badge_from_projects(&counts(1, 0, 0)),
            TaskbarBadge::Attention
        );
        // 仅有 ai-idle 条目、三计数都为 0 时无角标（同托盘不点灯）
        let idle_only = AiProjects {
            attention: 0,
            working: 0,
            done: 0,
            entries: vec![AiProjectEntry {
                id: "p1".into(),
                name: "demo".into(),
                kind: AiProjectKind::Idle,
            }],
        };
        assert_eq!(badge_from_projects(&idle_only), TaskbarBadge::None);
    }

    #[test]
    fn 任务栏点击判定精准区分来源并挡掉误触() {
        // 标准命中：主屏任务栏 / 副屏任务栏 / 缩略图预览
        assert!(is_taskbar_click_activation(
            true,
            "Shell_TrayWnd",
            false,
            false,
            false
        ));
        assert!(is_taskbar_click_activation(
            true,
            "Shell_SecondaryTrayWnd",
            false,
            false,
            false
        ));
        assert!(is_taskbar_click_activation(
            true,
            "TaskListThumbnailWnd",
            false,
            false,
            false
        ));
        // 点击窗口客户区（WA_CLICKACTIVE）不触发
        assert!(!is_taskbar_click_activation(
            false,
            "Shell_TrayWnd",
            false,
            false,
            false
        ));
        // 鼠标在托盘区 / 键盘 Alt+Tab / 托盘刚唤起 / 普通应用窗口都不触发
        assert!(!is_taskbar_click_activation(
            true,
            "Shell_TrayWnd",
            true,
            false,
            false
        ));
        assert!(!is_taskbar_click_activation(
            true,
            "Shell_TrayWnd",
            false,
            true,
            false
        ));
        assert!(!is_taskbar_click_activation(
            true,
            "Shell_TrayWnd",
            false,
            false,
            true
        ));
        assert!(!is_taskbar_click_activation(
            true,
            "CabinetWClass",
            false,
            false,
            false
        ));
    }

    fn click(badge: TaskbarBadge) -> ClickContext {
        ClickContext {
            badge,
            ..ClickContext::default()
        }
    }

    #[test]
    fn 只有待确认与已完成角标点击才跳项目() {
        // 从后台唤起:只认黄叹号与绿对勾
        assert!(click_should_jump(click(TaskbarBadge::Attention)));
        assert!(click_should_jump(click(TaskbarBadge::Done)));
        assert!(!click_should_jump(click(TaskbarBadge::Working)));
        assert!(!click_should_jump(click(TaskbarBadge::None)));

        // 处理中 / 无角标:哪怕是从最小化还原也不跳
        for badge in [TaskbarBadge::Working, TaskbarBadge::None] {
            assert!(!click_should_jump(ClickContext {
                was_minimized: true,
                ..click(badge)
            }));
        }
    }

    #[test]
    fn 窗口本来就在前台或被顺带顶上来时不跳() {
        for badge in [TaskbarBadge::Attention, TaskbarBadge::Done] {
            // 中间只经过缩略图 / 开始菜单等外壳界面:窗口本来就摆在最前面
            assert!(!click_should_jump(ClickContext {
                was_foreground: true,
                ..click(badge)
            }));
            // 点别的程序的图标把它最小化 / 在缩略图上关掉它,本窗口被系统顺带激活
            assert!(!click_should_jump(ClickContext {
                yielded_by_other: true,
                ..click(badge)
            }));
            // 从最小化还原一定是用户点出来的:压过上面两条
            assert!(click_should_jump(ClickContext {
                was_minimized: true,
                was_foreground: true,
                yielded_by_other: true,
                ..click(badge)
            }));
        }
    }

    #[test]
    fn 外壳界面不算别的程序到了前台() {
        for class in [
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
            "TaskListThumbnailWnd",
            "Windows.UI.Core.CoreWindow",
            "ForegroundStaging",
            "XamlExplorerHostIslandWindow",
            "MultitaskingViewFrame",
            "NotifyIconOverflowWindow",
            "TopLevelWindowForOverflowXamlIsland",
        ] {
            assert!(is_shell_foreground_class(class), "{class} 应算外壳界面");
        }
        // 普通程序窗口、UWP 程序外框与桌面都算别的程序
        for class in [
            "Chrome_WidgetWin_1",
            "CabinetWClass",
            "ApplicationFrameWindow",
            "Progman",
            "WorkerW",
            "",
        ] {
            assert!(!is_shell_foreground_class(class), "{class} 应算别的程序");
        }
    }

    #[test]
    fn 外部唤窗防重时间窗() {
        assert!(!is_suppressed_by_external_summon(1000, 0));
        assert!(is_suppressed_by_external_summon(1000, 1000));
        assert!(is_suppressed_by_external_summon(1500, 1000));
        assert!(is_suppressed_by_external_summon(1600, 1000));
        assert!(!is_suppressed_by_external_summon(1601, 1000));
    }

    #[test]
    fn dpi_换算角标像素尺寸() {
        assert_eq!(overlay_size_for_dpi(0), 16);
        assert_eq!(overlay_size_for_dpi(96), 16);
        assert_eq!(overlay_size_for_dpi(120), 20);
        assert_eq!(overlay_size_for_dpi(144), 24);
        assert_eq!(overlay_size_for_dpi(192), 32);
        assert_eq!(overlay_size_for_dpi(960), 64);
    }

    #[test]
    fn 三种非空角标像素特征与四角透明() {
        for size in [16u32, 24, 32] {
            let att = compose_attention_rgba(size);
            let done = compose_done_rgba(size);
            let work0 = compose_working_rgba(size, 0);
            let work6 = compose_working_rgba(size, SPIN_FRAMES / 2);

            let bytes = (size * size * 4) as usize;
            for buf in [&att, &done, &work0, &work6] {
                assert_eq!(buf.len(), bytes);
                assert_eq!(buf[3], 0, "左上角应透明 size={size}");
                assert_eq!(buf[bytes - 1], 0, "右下角应透明 size={size}");
            }

            // 感叹号黄色（终端 tab 同款琥珀金圆 + 白色感叹号）：主体应有大量琥珀黄像素、白色感叹号及中间金黄缝隙
            let yellow_pixels = att
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|p| p[3] > 200 && p[0] > 180 && p[1] > 120 && p[2] < 60)
                .count();
            assert!(
                yellow_pixels > (size as usize),
                "感叹号角标应有明显琥珀黄面积"
            );
            let white_mark_pixels = att
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|p| p[3] > 200 && p[0] > 220 && p[1] > 220 && p[2] > 220)
                .count();
            assert!(white_mark_pixels >= 4, "感叹号角标应含清晰白色感叹号");
            // 中心列 y≈0.635 处落在竖杠与圆点之间的缝隙，应当保持琥珀金色（非白色）
            let mid_x = size / 2;
            let gap_y = ((size as f32) * 0.635).floor() as u32;
            let gap_idx = ((gap_y * size + mid_x) * 4) as usize;
            assert!(
                att[gap_idx] > 170 && att[gap_idx + 1] > 110 && att[gap_idx + 2] < 120,
                "16px 下感叹号竖杠与圆点之间应保留琥珀黄缝隙 size={size}, px={:?}",
                &att[gap_idx..gap_idx + 4]
            );

            // 绿色对勾：主体应有明显绿色像素与白色对勾像素
            let green_pixels = done
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|p| {
                    p[3] > 200
                        && p[1] > 170
                        && p[1] > p[0].saturating_add(60)
                        && p[1] > p[2].saturating_add(60)
                })
                .count();
            let white_pixels = done
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|p| p[3] > 200 && p[0] > 220 && p[1] > 220 && p[2] > 220)
                .count();
            assert!(green_pixels > (size as usize), "绿色角标应有明显绿色面积");
            assert!(white_pixels >= 4, "绿色角标应含白色对勾");

            // 旋转黄色：12 帧彼此不同且每帧均有稳定的亮黄弧像素
            assert_ne!(work0, work6, "旋转弧不同帧应有明显位移 size={size}");
            let frames: Vec<Vec<u8>> = (0..SPIN_FRAMES)
                .map(|f| compose_working_rgba(size, f))
                .collect();
            for f in 0..SPIN_FRAMES {
                let arc_px = frames[f]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .filter(|p| p[3] > 200 && p[0] > 200 && p[1] > 160 && p[2] < 80)
                    .count();
                assert!(
                    arc_px >= (size as usize / 2),
                    "旋转帧 {f} 应有清晰亮黄弧像素 size={size}, arc_px={arc_px}"
                );
                assert_ne!(
                    frames[f],
                    frames[(f + 1) % SPIN_FRAMES],
                    "相邻旋转帧 {f} 不应重合 size={size}"
                );
            }
        }
    }

    #[test]
    fn 墙钟相位映射平滑单调且正确回绕() {
        assert_eq!(spin_frame_for_elapsed(0, 960), 0);
        assert_eq!(spin_frame_for_elapsed(480, 960), SPIN_FRAMES / 2);
        assert_eq!(spin_frame_for_elapsed(960, 960), 0);
        assert_eq!(spin_frame_for_elapsed(960 + 240, 960), SPIN_FRAMES / 4);
        // 半周期内应单调不减
        let mut prev = 0;
        for ms in (0..960).step_by(10) {
            let f = spin_frame_for_elapsed(ms, 960);
            assert!(f >= prev && f < SPIN_FRAMES, "ms={ms} prev={prev} f={f}");
            prev = f;
        }
    }

    #[cfg(windows)]
    #[test]
    fn win32_hicon_缓存构建与销毁() {
        for size in [16u32, 24, 32] {
            let cache = platform::build_icon_cache_for_test(size);
            assert!(
                cache,
                "size={size} 应成功创建全部 {} 个非空 HICON 并正常释放",
                SPIN_FRAMES + 2
            );
        }
    }
}
