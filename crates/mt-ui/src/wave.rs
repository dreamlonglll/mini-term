//! 可点击控件的「点击水波纹 + 鼠标移入选中波动」GPU 原生反馈层。
//!
//! # 设计理念
//!
//! - **零延迟响应（pointer-down）**：按下左键的同一帧即从精确点击点向外荡开清透双层水波纹
//!   （柔和内波面 + 领跑光环 + 滞后余波环），并伴随极克制的按压微沉触感；快速连点可同时
//!   叠加最多 [`MAX_RIPPLES`] 圈，互不硬切重启。
//! - **鼠标移入选中波动**：光标移入瞬间记录落点，在控件边界内荡开一道柔和的选中涟漪波
//!   （宽扁列表行/菜单项自动延展为水平舒展椭圆波，方形图标钮呈圆润扩散波），伴随贴合圆角
//!   的微光轮廓脉冲与平滑悬停底韵；移出时柔滑淡出，快速扫过列表不留硬切闪烁。
//! - **可打断**：移入中途移出或刚移出又折返，从当前显示亮度无缝反向接续，绝不跳变。
//! - **零重排、零闲置帧、不挡交互**：绘制走 GPUI 原生 `paint_quad` / `paint_path` + 局部
//!   `ContentMask` 裁剪，圆角 / 胶囊 / 圆形按钮的扩散波按真实圆角轮廓做凸多边形裁剪，杜绝四角溢出
//!   成圆角正方形（不要求父元素加 `overflow_hidden`，子菜单/角标/悬浮标签完全不受影响）；hitbox 用
//!   `HitboxBehavior::Normal` 且监听不 `stop_propagation`；状态挂在 `window.with_element_state`
//!   随元素生命周期自动回收；只在动画进行中要下一帧，静止悬停或播完后立刻回到 0 帧开销；
//!   服从 [`crate::motion::animations_enabled`] 总开关。
//! - **限帧**：重绘以设置页的「前台帧率」为上限、封顶 60fps，再对齐到屏幕刷新率的整分频
//!   （144Hz 屏上是 48fps），帧间隔均匀且不多出帧（见下文「限帧重绘」）。
//! - **嵌套防双波纹**：父行与行内小按钮都挂了波纹时，点击事件在 Bubble 阶段由最内层认领并按
//!   坐标去重，点击小按钮时绝不连带把整行震出一圈波纹。

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, AsyncApp, BorderStyle, Bounds, ContentMask, Corners, DispatchPhase, Edges,
    Element, ElementId, EntityId, FillOptions, FillRule, GlobalElementId, Hitbox, HitboxBehavior,
    Hsla, InspectorElementId, IntoElement, LayoutId, MouseButton, MouseDownEvent, MouseExitEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement, PathBuilder, PathStyle, Pixels, Point, Position,
    ScrollEvent, StatefulInteractiveElement, Style, Styled, Window, fill, point, px, quad, size,
};

use crate::motion::{
    Easing, WAVE_CLICK_DURATION, WAVE_HOVER_DURATION, WAVE_HOVER_IN_DURATION,
    WAVE_HOVER_OUT_DURATION, align_to_refresh, animations_enabled, ease, smooth_tick,
};
use crate::terminal::rgb8;

/// 同一控件最多同时叠加的点击水波纹数量（快速连点互不截断）。
const MAX_RIPPLES: usize = 3;
/// 嵌套控件同一次点击去重的时间窗（同一事件同步 Bubble 派发在微秒内完成）。
const CLICK_CLAIM_WINDOW: Duration = Duration::from_millis(8);
/// 次余波环相对主波的滞后时长（毫秒）。
const ECHO_LAG_MS: f32 = 85.0;
/// 按下松手后的触感回弹时长（毫秒）。
const PRESS_RELEASE_MS: f32 = 160.0;
/// 波纹播到全长的这个比例就停帧：剩下那截各层透明度都不足 1/255，画了也看不出来，
/// 而每一帧都是一次整窗重画。
const VISIBLE_SPAN: f32 = 0.935;
/// 全圆角哨兵值（绘制时自动钳到 `min(w, h) / 2`）。
const FULL_RADIUS_SENTINEL: f32 = 9999.0;

// ─── 主题配色快照 ────────────────────────────────────────────

/// 波纹与选中波动的主题底色快照（换主题 / 亮暗切换时由宿主同步一次）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WavePalette {
    pub accent: Hsla,
    pub foreground: Hsla,
    pub is_light: bool,
}

impl Default for WavePalette {
    fn default() -> Self {
        Self {
            accent: rgb8(0xc8, 0x80, 0x5a),
            foreground: rgb8(0xf0, 0xec, 0xe6),
            is_light: false,
        }
    }
}

/// 最近一次被认领的点击记录：嵌套父子控件都挂波动时，无论 `WaveLayer`
/// 挂在 `.child(...)` 前还是后，始终由面积最小的最内层控件独享本次点击波纹。
struct ClickClaim {
    pos: Point<Pixels>,
    at: Instant,
    area: f32,
    owner: Weak<RefCell<WaveState>>,
}

thread_local! {
    static WAVE_PALETTE: Cell<WavePalette> = Cell::new(WavePalette::default());
    /// 最近一次被最内层 `WaveLayer` / `WaveBox` 认领的左键按下（嵌套防双波纹）。
    static LAST_CLICK_CLAIM: RefCell<Option<ClickClaim>> = const { RefCell::new(None) };
    /// 全部波纹共用的限帧节拍（见「限帧重绘」）。
    static WAVE_FRAMES: RefCell<WaveFrames> = RefCell::new(WaveFrames::default());
}

/// 同步当前主题的波动配色（与 `ui::set_palette` 同入口）。
pub fn set_palette(palette: WavePalette) {
    WAVE_PALETTE.with(|p| p.set(palette));
}

/// 读取当前波动配色。
pub fn palette() -> WavePalette {
    WAVE_PALETTE.with(Cell::get)
}

/// 尝试为 `owner` 认领一次点击事件；同一次点击（窗口期内同坐标）若命中嵌套父子控件：
/// - 若已认领者更小或同等面积，当前控件放弃；
/// - 若当前控件更小（更内层），自动撤销外层刚压入的波纹并由当前控件接管。
fn try_claim_click(
    pos: Point<Pixels>,
    bounds: Bounds<Pixels>,
    owner: &SharedWaveState,
    now: Instant,
) -> bool {
    let area = f32::from(bounds.size.width).max(0.0) * f32::from(bounds.size.height).max(0.0);
    LAST_CLICK_CLAIM.with(|cell| {
        let mut slot = cell.borrow_mut();
        if let Some(prev) = slot.as_ref()
            && now.saturating_duration_since(prev.at) < CLICK_CLAIM_WINDOW
            && (f32::from(pos.x - prev.pos.x)).abs() < 0.5
            && (f32::from(pos.y - prev.pos.y)).abs() < 0.5
        {
            if area + 1.0 >= prev.area {
                return false;
            }
            if let Some(prev_state) = prev.owner.upgrade()
                && !Rc::ptr_eq(&prev_state, owner)
            {
                prev_state.borrow_mut().revoke_click(prev.at);
            }
        }
        *slot = Some(ClickClaim {
            pos,
            at: now,
            area,
            owner: Rc::downgrade(owner),
        });
        true
    })
}

/// 按 RGB 空间混合两色（不绕色相环）。
fn mix_rgb(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let t = t.clamp(0.0, 1.0);
    let (ra, rb) = (gpui::Rgba::from(a), gpui::Rgba::from(b));
    gpui::Rgba {
        r: ra.r + (rb.r - ra.r) * t,
        g: ra.g + (rb.g - ra.g) * t,
        b: ra.b + (rb.b - ra.b) * t,
        a: 1.0,
    }
    .into()
}

fn with_alpha(color: Hsla, alpha: f32) -> Hsla {
    Hsla {
        a: alpha.clamp(0.0, 1.0),
        ..color
    }
}

/// 决定点击波纹与移入波动的基础色：调用方显式指定时用其色调，否则取强调色与前景色的温润融合。
fn resolve_tint(custom: Option<Hsla>, pal: WavePalette) -> (Hsla, Hsla) {
    match custom {
        Some(c) => (with_alpha(c, 1.0), with_alpha(c, 1.0)),
        None => {
            // 移入波动偏柔和中性并带一丝主题暖/冷强调，点击波纹强调感更清晰
            let hover_tint = mix_rgb(pal.foreground, pal.accent, 0.38);
            let click_tint = mix_rgb(pal.accent, pal.foreground, 0.25);
            (hover_tint, click_tint)
        }
    }
}

// ─── 纯数学采样（单测直打） ──────────────────────────────────

/// 将局部坐标钳制到圆角矩形 `[0, w] × [0, h]`（圆角 `cr`）内部。
fn clamp_point_to_rounded_rect(pos: (f32, f32), w: f32, h: f32, cr: f32) -> (f32, f32) {
    let x = pos.0.clamp(0.0, w);
    let y = pos.1.clamp(0.0, h);
    let r = cr.clamp(0.0, w.min(h) * 0.5);
    if r <= 0.0 {
        return (x, y);
    }
    let cx = if x < r {
        Some(r)
    } else if x > w - r {
        Some(w - r)
    } else {
        None
    };
    let cy = if y < r {
        Some(r)
    } else if y > h - r {
        Some(h - r)
    } else {
        None
    };
    if let (Some(cx), Some(cy)) = (cx, cy) {
        let dx = x - cx;
        let dy = y - cy;
        let dist = dx.hypot(dy);
        if dist > r {
            let scale = r / dist;
            return (cx + dx * scale, cy + dy * scale);
        }
    }
    (x, y)
}

/// 点 `(ox, oy)`（相对元素左上角）到元素四顶点的最远欧氏距离。
pub fn max_corner_distance(origin: (f32, f32), width: f32, height: f32) -> f32 {
    let w = width.max(0.0);
    let h = height.max(0.0);
    let ox = origin.0.clamp(0.0, w);
    let oy = origin.1.clamp(0.0, h);
    let dx = ox.max(w - ox);
    let dy = oy.max(h - oy);
    (dx * dx + dy * dy).sqrt()
}

/// 点 `origin`（相对元素左上角）到圆角矩形 `[0, w] × [0, h]`（圆角 `cr`）内部的最远欧氏距离。
///
/// 依据闵可夫斯基和 `R = [cr, w - cr] × [cr, h - cr] ⊕ B(0, cr)`：最远距离严格等于到内矩形
/// 四顶点的最远距离再加 `cr`。`cr == 0` 时退化为 [`max_corner_distance`]。
pub fn max_rounded_rect_distance(
    origin: (f32, f32),
    width: f32,
    height: f32,
    corner_radius: f32,
) -> f32 {
    let w = width.max(0.0);
    let h = height.max(0.0);
    let cr = corner_radius.clamp(0.0, w.min(h) * 0.5);
    let (ox, oy) = clamp_point_to_rounded_rect(origin, w, h, cr);
    let dx = (ox - cr).abs().max((w - cr - ox).abs());
    let dy = (oy - cr).abs().max((h - cr - oy).abs());
    (dx * dx + dy * dy).sqrt() + cr
}

/// 单圈点击水波纹某一帧的视觉参数。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RippleFrame {
    /// 主水波半径（逻辑像素）。
    pub radius: f32,
    /// 内波面透明度（0..1）。
    pub fill_alpha: f32,
    /// 外波峰光环透明度（0..1）。
    pub ring_alpha: f32,
    /// 外波峰光环线宽（逻辑像素）。
    pub ring_width: f32,
    /// 滞后的次余波环 `(半径, 透明度)`。
    pub echo: Option<(f32, f32)>,
}

/// 计算点击水波纹在 `elapsed_ms` 处的采样参数；播完返回 `None`。
pub fn click_ripple_frame(elapsed_ms: f32, max_dist: f32, is_light: bool) -> Option<RippleFrame> {
    let total = WAVE_CLICK_DURATION.as_secs_f32() * 1000.0;
    if elapsed_ms < 0.0 || elapsed_ms >= total {
        return None;
    }
    let t = (elapsed_ms / total).clamp(0.0, 1.0);
    let target_r = (max_dist * 1.12).max(12.0);
    let start_r = (target_r * 0.10).clamp(2.0, 9.0);
    // 用柔和 EaseOut 代替暴冲 EaseOutUi，让水波从点击点匀速舒展荡开而非前 3 帧冲满边界
    let radius = start_r + (target_r - start_r) * ease(Easing::EaseOut, t);

    // 前 14% 柔和拉起形成波峰，后 86% 柔滑消散
    let env = if t < 0.14 {
        t / 0.14
    } else {
        (1.0 - (t - 0.14) / 0.86).powf(1.65)
    };
    let (fill_peak, ring_peak) = if is_light { (0.11, 0.24) } else { (0.14, 0.30) };
    let fill_alpha = fill_peak * env;
    let ring_alpha = ring_peak * env * (1.0 - 0.22 * t);
    let ring_width = 1.5 - 0.8 * t;

    // 滞后次余波环：形成柔和涟漪层叠感
    let echo_ms = elapsed_ms - ECHO_LAG_MS;
    let echo = if echo_ms > 0.0 && echo_ms < total - ECHO_LAG_MS {
        let et = (echo_ms / (total - ECHO_LAG_MS)).clamp(0.0, 1.0);
        let er = start_r * 0.7 + (target_r * 0.92 - start_r * 0.7) * ease(Easing::EaseOut, et);
        let e_env = if et < 0.16 {
            et / 0.16
        } else {
            (1.0 - (et - 0.16) / 0.84).powf(1.75)
        };
        let ea = (ring_peak * 0.52) * e_env;
        (ea > 0.004).then_some((er, ea))
    } else {
        None
    };

    Some(RippleFrame {
        radius,
        fill_alpha,
        ring_alpha,
        ring_width,
        echo,
    })
}

/// 鼠标移入选中波动某一帧的视觉参数。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HoverWaveFrame {
    /// 波纹水平半轴（逻辑像素）。
    pub rx: f32,
    /// 波纹垂直半轴（逻辑像素）。
    pub ry: f32,
    /// 内扩散波面透明度。
    pub fill_alpha: f32,
    /// 前沿细波光环透明度。
    pub ring_alpha: f32,
    /// 控件边缘瞬时微光轮廓透明度（带轻微弹性呼吸感）。
    pub border_pulse_alpha: f32,
}

/// 计算鼠标移入选中波动在 `elapsed_ms` 处的采样参数；播完返回 `None`。
pub fn hover_wave_frame(
    elapsed_ms: f32,
    width: f32,
    height: f32,
    origin: (f32, f32),
    is_light: bool,
) -> Option<HoverWaveFrame> {
    hover_wave_frame_with_radius(elapsed_ms, width, height, origin, 0.0, is_light)
}

/// 带圆角半径的鼠标移入选中波动采样：圆形 / 胶囊按钮按真实圆角边界计算扩散半径，
/// 避免把圆外矩形四角算进目标半径导致波纹过早冲出圆形边界。
fn hover_wave_frame_with_radius(
    elapsed_ms: f32,
    width: f32,
    height: f32,
    origin: (f32, f32),
    corner_radius: f32,
    is_light: bool,
) -> Option<HoverWaveFrame> {
    let total = WAVE_HOVER_DURATION.as_secs_f32() * 1000.0;
    if elapsed_ms < 0.0 || elapsed_ms >= total {
        return None;
    }
    let t = (elapsed_ms / total).clamp(0.0, 1.0);
    let w = width.max(1.0);
    let h = height.max(1.0);
    let cr = corner_radius.clamp(0.0, w.min(h) * 0.5);
    let (ox, oy) = clamp_point_to_rounded_rect(origin, w, h, cr);
    // 用柔和 EaseOut 替代暴冲 EaseOutUi：前 4 帧不再一下撞满边缘，整圈水波从光标落点舒展荡开
    let expand = ease(Easing::EaseOut, t);

    // 宽扁条（菜单项 / 列表行 / 页签）水平方向舒展扫过，方形/圆形图标钮保持圆润扩散
    let wide = w > h * 2.0;
    let (rx, ry) = if wide {
        let max_dx = ox.max(w - ox).max(w * 0.5);
        let max_dy = oy.max(h - oy).max(h * 0.65);
        let start_rx = (h * 0.38).min(w * 0.16);
        let start_ry = h * 0.28;
        (
            start_rx + (max_dx * 1.10 - start_rx) * expand,
            start_ry + (max_dy * 1.25 - start_ry) * expand,
        )
    } else {
        let max_d = max_rounded_rect_distance((ox, oy), w, h, cr).max(8.0);
        let start_r = (w.min(h) * 0.14).max(2.5);
        let r = start_r + (max_d * 1.08 - start_r) * expand;
        (r, r)
    };

    // 前 18% 柔和涌起亮起，后 82% 随波纹扩散缓缓融进悬停底韵
    let env = if t < 0.18 {
        t / 0.18
    } else {
        (1.0 - (t - 0.18) / 0.82).powf(1.5)
    };
    // 边缘微光随涟漪同步柔和亮起后缓缓收隐，不再突兀一闪而过
    let pulse_env = if t < 0.24 {
        ease(Easing::EaseOut, t / 0.24)
    } else {
        (1.0 - (t - 0.24) / 0.76).powf(1.65)
    };
    let (fill_peak, ring_peak, border_peak) = if is_light {
        (0.065, 0.13, 0.18)
    } else {
        (0.085, 0.17, 0.22)
    };

    Some(HoverWaveFrame {
        rx,
        ry,
        fill_alpha: fill_peak * env,
        ring_alpha: ring_peak * env,
        border_pulse_alpha: (border_peak * pulse_env).clamp(0.0, 1.0),
    })
}

/// 平滑悬停常驻微光透明度（移入柔和亮起、移出柔滑淡出）。
pub fn hover_glow_alpha(level: f32, is_light: bool) -> f32 {
    let l = level.clamp(0.0, 1.0);
    let peak = if is_light { 0.032 } else { 0.042 };
    peak * l
}

// ─── 元素级动画状态（挂在 window.with_element_state） ──────────

#[derive(Clone, Copy, Debug)]
struct ClickRipple {
    /// 点击点（相对元素左上角，像素）。
    origin: (f32, f32),
    started_at: Instant,
}

#[derive(Clone, Copy, Debug)]
struct HoverWave {
    origin: (f32, f32),
    started_at: Instant,
}

#[derive(Clone, Copy, Debug)]
struct HoverFade {
    from: f32,
    to: f32,
    started_at: Instant,
    duration: Duration,
}

impl HoverFade {
    fn settled(value: f32) -> Self {
        Self {
            from: value,
            to: value,
            started_at: Instant::now(),
            duration: Duration::ZERO,
        }
    }

    fn value_at(&self, now: Instant) -> f32 {
        if self.duration.is_zero() {
            return self.to;
        }
        let elapsed = now.saturating_duration_since(self.started_at);
        if elapsed >= self.duration {
            return self.to;
        }
        let t = elapsed.as_secs_f32() / self.duration.as_secs_f32();
        self.from + (self.to - self.from) * ease(Easing::EaseOut, t)
    }

    fn running_at(&self, now: Instant) -> bool {
        !self.duration.is_zero() && now.saturating_duration_since(self.started_at) < self.duration
    }

    fn retarget(&mut self, target: f32, now: Instant) {
        let current = self.value_at(now);
        if (target - self.to).abs() < 1e-4 {
            return;
        }
        let full = if target > current {
            WAVE_HOVER_IN_DURATION
        } else {
            WAVE_HOVER_OUT_DURATION
        };
        self.from = current;
        self.to = target;
        self.started_at = now;
        self.duration = full.mul_f32((target - current).abs().clamp(0.0, 1.0));
    }
}

#[derive(Debug)]
struct WaveState {
    hovered: bool,
    hover_fade: HoverFade,
    hover_wave: Option<HoverWave>,
    ripples: Vec<ClickRipple>,
    pressed: bool,
    released_at: Option<Instant>,
}

impl Default for WaveState {
    fn default() -> Self {
        Self {
            hovered: false,
            hover_fade: HoverFade::settled(0.0),
            hover_wave: None,
            ripples: Vec::new(),
            pressed: false,
            released_at: None,
        }
    }
}

impl WaveState {
    fn local_origin(pos: Point<Pixels>, bounds: Bounds<Pixels>) -> (f32, f32) {
        (
            f32::from(pos.x - bounds.origin.x).clamp(0.0, f32::from(bounds.size.width).max(0.0)),
            f32::from(pos.y - bounds.origin.y).clamp(0.0, f32::from(bounds.size.height).max(0.0)),
        )
    }

    fn on_hover_change(
        &mut self,
        now_hovered: bool,
        pos: Point<Pixels>,
        bounds: Bounds<Pixels>,
        now: Instant,
    ) -> bool {
        if self.hovered == now_hovered {
            return false;
        }
        self.hovered = now_hovered;
        if now_hovered {
            self.hover_fade.retarget(1.0, now);
            self.hover_wave = Some(HoverWave {
                origin: Self::local_origin(pos, bounds),
                started_at: now,
            });
        } else {
            self.hover_fade.retarget(0.0, now);
            if self.pressed {
                self.pressed = false;
                self.released_at = Some(now);
            }
        }
        true
    }

    fn push_click(&mut self, pos: Point<Pixels>, bounds: Bounds<Pixels>, now: Instant) {
        self.ripples
            .retain(|r| still_visible(r.started_at, WAVE_CLICK_DURATION, now));
        if self.ripples.len() >= MAX_RIPPLES {
            self.ripples.remove(0);
        }
        self.ripples.push(ClickRipple {
            origin: Self::local_origin(pos, bounds),
            started_at: now,
        });
        self.pressed = true;
        self.released_at = None;
    }

    fn revoke_click(&mut self, started_at: Instant) {
        if let Some(idx) = self
            .ripples
            .iter()
            .rposition(|r| r.started_at == started_at)
        {
            self.ripples.remove(idx);
        }
        self.pressed = false;
    }

    fn on_mouse_up(&mut self, now: Instant) -> bool {
        if !self.pressed {
            return false;
        }
        self.pressed = false;
        self.released_at = Some(now);
        true
    }

    fn press_alpha(&self, now: Instant, is_light: bool) -> f32 {
        let peak = if is_light { 0.055 } else { 0.065 };
        if self.pressed {
            return peak;
        }
        let Some(at) = self.released_at else {
            return 0.0;
        };
        let elapsed_ms = now.saturating_duration_since(at).as_secs_f32() * 1000.0;
        if elapsed_ms >= PRESS_RELEASE_MS {
            return 0.0;
        }
        let t = (elapsed_ms / PRESS_RELEASE_MS).clamp(0.0, 1.0);
        peak * (1.0 - ease(Easing::EaseOutUi, t))
    }

    fn prune_and_is_animating(&mut self, now: Instant) -> bool {
        self.ripples
            .retain(|r| still_visible(r.started_at, WAVE_CLICK_DURATION, now));
        if self
            .hover_wave
            .is_some_and(|w| !still_visible(w.started_at, WAVE_HOVER_DURATION, now))
        {
            self.hover_wave = None;
        }
        if self.released_at.is_some_and(|at| {
            now.saturating_duration_since(at).as_secs_f32() * 1000.0 >= PRESS_RELEASE_MS
        }) {
            self.released_at = None;
        }
        !self.ripples.is_empty()
            || self.hover_wave.is_some()
            || self.hover_fade.running_at(now)
            || self.released_at.is_some()
    }
}

/// 一条波纹还看不看得见（见 [`VISIBLE_SPAN`]）。
fn still_visible(started_at: Instant, total: Duration, now: Instant) -> bool {
    now.saturating_duration_since(started_at) < total.mul_f32(VISIBLE_SPAN)
}

type SharedWaveState = Rc<RefCell<WaveState>>;

// ─── 限帧重绘 ────────────────────────────────────────────────
//
// 波纹**不用** `Window::request_animation_frame`:它按屏幕刷新率要帧,而一帧就是整窗重画
// 一遍。鼠标在项目列表 / 文件树上移动时,上一行的波没播完下一行又起,等于一直满帧 ——
// 320Hz 屏 + 核显上实测能把 GPU 顶到 90% 以上(2026-12-17)。
//
// 换成一条全局共用的节拍:还在播的波纹重绘时把自己所在的视图登记进来,到拍一起 notify
// (同一拍合成一帧),没播完的在那次重绘里重新登记;一拍下来没人登记就收摊,不留常驻定时器。
// 拍长以 [`smooth_tick`] 为下限(设置页的「前台帧率」、封顶 60fps,改设置下一拍就生效),再对齐到
// 屏幕刷新间隔的整数倍([`align_to_refresh`]):60 除不尽 144,硬按 60 出帧上屏是 14 / 21ms 交替,
// 对齐成 48 每帧都停 3 次刷新,更匀、还少画两成。
//
// ⚠️ 节拍叫醒的那一帧**按拍点记账,不按画完的时刻**:拍点之后还要等下一次合成(240Hz 约 4ms)、
// 再走整窗布局绘制,加起来过半拍是常态。按画完算会把它当成「别的原因刚画过」扣掉下一拍,
// 60fps 掉到 30、间隔在 16 / 33ms 间来回跳(2026-12-24)。
//
// 波形按墙钟采样([`click_ripple_frame`] 等只吃已播毫秒数),帧率高低只影响细腻程度,不影响
// 播多久。移入 / 移出 / 按下那一刻的重绘不经这里、当场画,手感不受限帧影响。

#[derive(Default)]
struct WaveFrames {
    running: bool,
    /// 等着下一拍重绘的视图,与它上一次画波纹的时刻(节拍叫醒的那一帧记的是拍点)。
    views: Vec<(EntityId, Instant)>,
    /// 上一拍叫醒、还没画完的视图,与那一拍的时刻。
    ticked: Vec<(EntityId, Instant)>,
    /// 最近一次登记的窗口所在屏幕的刷新间隔。
    refresh: Option<Duration>,
}

impl WaveFrames {
    /// 登记一个还在播波纹的视图;返回要不要起一条新节拍。
    ///
    /// 同一次绘制里有几条波在播就会登记几次,所以这里不摘 `ticked`,由 [`Self::painted`] 收尾。
    fn request(&mut self, view: EntityId, now: Instant) -> bool {
        let at = self.ticked_at(view).unwrap_or(now);
        match self.views.iter_mut().find(|(v, _)| *v == view) {
            Some((_, painted)) => *painted = at,
            None => self.views.push((view, at)),
        }
        !std::mem::replace(&mut self.running, true)
    }

    /// 这个视图正在画的是不是节拍叫醒的那一帧;是则给出拍点。
    fn ticked_at(&self, view: EntityId) -> Option<Instant> {
        self.ticked
            .iter()
            .find_map(|(v, at)| (*v == view).then_some(*at))
    }

    /// 节拍叫醒的那一帧画完了,之后再画就是别的原因。
    fn painted(&mut self, view: EntityId) {
        self.ticked.retain(|(v, _)| *v != view);
    }

    /// 到拍:取走该重绘的视图。`None` = 没人登记了,节拍收摊。
    ///
    /// 半拍之内刚画过的(鼠标换行、终端出字之类别的原因带着重绘了)留到下一拍,
    /// 免得两帧挤在一起、总帧数超出上限。
    fn take_due(&mut self, now: Instant, tick: Duration) -> Option<Vec<EntityId>> {
        self.ticked.clear();
        if self.views.is_empty() {
            self.running = false;
            return None;
        }
        let mut due = Vec::new();
        self.views.retain(|(view, painted)| {
            let hold = now.saturating_duration_since(*painted) < tick / 2;
            if !hold {
                due.push(*view);
            }
            hold
        });
        self.ticked.extend(due.iter().map(|view| (*view, now)));
        Some(due)
    }
}

/// 离下一拍还有多久。拍点落在 `epoch + k × tick` 的固定网格上,醒晚了的那一点不会逐拍累积;
/// 不足半拍就跳到再下一拍。
fn until_next_tick(since_epoch: Duration, tick: Duration) -> Duration {
    let tick_ns = tick.as_nanos().max(1) as u64;
    let into = (since_epoch.as_nanos() % u128::from(tick_ns)) as u64;
    let left = tick_ns - into;
    Duration::from_nanos(if left < tick_ns / 2 {
        left + tick_ns
    } else {
        left
    })
}

/// 要这个视图在下一拍重绘。必须在它的 paint 里调(取的是 `current_view`)。
fn request_wave_frame(window: &Window, cx: &mut App) {
    let now = cx.background_executor().now();
    let view = window.current_view();
    let refresh = window.refresh_interval(cx);
    let (ticked, start) = WAVE_FRAMES.with(|frames| {
        let mut frames = frames.borrow_mut();
        frames.refresh = refresh;
        (frames.ticked_at(view).is_some(), frames.request(view, now))
    });
    if ticked {
        // defer 在这次绘制所在的 update 收尾时才跑 = 「这一帧画完了」
        cx.defer(move |_| WAVE_FRAMES.with(|frames| frames.borrow_mut().painted(view)));
    }
    if !start {
        return;
    }
    cx.spawn(async move |cx| {
        let tick = align_to_refresh(smooth_tick(), refresh);
        // 起拍的这一帧是当场画的,后面每一帧从拍点到画出都要再等一次合成:起点往前挪一点,
        // 第一个间隔才不会比后面的长
        let epoch = now.checked_sub(tick / 4).unwrap_or(now);
        let mut beat = epoch + tick;
        loop {
            let wait = beat.saturating_duration_since(cx.background_executor().now());
            sleep_for_tick(wait, cx).await;
            let next = cx.update(|cx| {
                let now = cx.background_executor().now();
                let (tick, due) = WAVE_FRAMES.with(|frames| {
                    let mut frames = frames.borrow_mut();
                    let tick = align_to_refresh(smooth_tick(), frames.refresh);
                    (tick, frames.take_due(now, tick))
                });
                // notify 已释放的 view 是无害 no-op
                for view in due.iter().flatten() {
                    cx.notify(*view);
                }
                // 下一拍在放行这一刻就定下,不把这一帧的绘制耗时算进去
                due.map(|_| now + until_next_tick(now.saturating_duration_since(epoch), tick))
            });
            match next {
                Some(at) => beat = at,
                None => return,
            }
        }
    })
    .detach();
}

/// 睡一拍。
///
/// ⚠️ Windows 上不能用 `BackgroundExecutor::timer`:它底下是线程池定时器,只按约 15.6ms 的
/// 系统时钟粒度醒,要 16.7ms 实得约 28ms —— 60fps 会变成 35fps 上下、而且忽快忽慢。
/// 标准库的 `sleep` 走高精度定时器,误差约 1ms。占住的是一条后台线程,只在有波纹时才有。
/// 单测里时钟是假的,照用 `timer`,不真睡。
async fn sleep_for_tick(wait: Duration, cx: &AsyncApp) {
    let executor = cx.background_executor();
    if cfg!(windows) && !executor.is_test() {
        executor
            .spawn(async move { std::thread::sleep(wait) })
            .await;
    } else {
        executor.timer(wait).await;
    }
}

// ─── 共用绘制与事件接线 ──────────────────────────────────────

fn clamped_radius(radius: Pixels, bounds: Bounds<Pixels>) -> Pixels {
    let half_min = f32::from(bounds.size.width).min(f32::from(bounds.size.height)) * 0.5;
    let r = f32::from(radius);
    if r >= FULL_RADIUS_SENTINEL - 1.0 {
        px(half_min.max(0.0))
    } else {
        px(r.clamp(0.0, half_min.max(0.0)))
    }
}

// ─── 圆角几何裁剪（GPUI ContentMask 仅为轴对齐矩形，圆形/胶囊/大圆角控件的扩散波需按圆角轮廓裁剪）──

/// 生成圆角矩形 `[0, w] × [0, h]`（圆角 `cr`）的顺时针凸多边形顶点（屏幕坐标系 +x 向右、+y 向下）。
fn rounded_rect_polygon(w: f32, h: f32, cr: f32) -> Vec<(f32, f32)> {
    let r = cr.clamp(0.0, w.min(h) * 0.5);
    if r <= 0.05 {
        return vec![(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)];
    }
    let segs = (r * 0.75).ceil().clamp(6.0, 16.0) as usize;
    let mut pts = Vec::with_capacity(segs * 4 + 4);
    let corners = [
        (w - r, r, -std::f32::consts::FRAC_PI_2),
        (w - r, h - r, 0.0),
        (r, h - r, std::f32::consts::FRAC_PI_2),
        (r, r, std::f32::consts::PI),
    ];
    for (cx, cy, start) in corners {
        for i in 0..=segs {
            let angle = start + std::f32::consts::FRAC_PI_2 * (i as f32 / segs as f32);
            let p = (cx + r * angle.cos(), cy + r * angle.sin());
            if pts
                .last()
                .is_none_or(|&q: &(f32, f32)| (p.0 - q.0).hypot(p.1 - q.1) > 1e-3)
            {
                pts.push(p);
            }
        }
    }
    while pts.len() >= 2 {
        let first = pts[0];
        let last = *pts.last().unwrap();
        if (last.0 - first.0).hypot(last.1 - first.1) <= 1e-3 {
            pts.pop();
        } else {
            break;
        }
    }
    pts
}

/// 生成椭圆 `(ox, oy, rx, ry)` 的顺时针多边形顶点。
fn ellipse_polygon(origin: (f32, f32), rx: f32, ry: f32, segments: usize) -> Vec<(f32, f32)> {
    let mut pts = Vec::with_capacity(segments);
    let step = std::f32::consts::TAU / segments as f32;
    for i in 0..segments {
        let angle = i as f32 * step;
        pts.push((origin.0 + rx * angle.cos(), origin.1 + ry * angle.sin()));
    }
    pts
}

fn ellipse_segments(rx: f32, ry: f32) -> usize {
    (rx.max(ry) * 1.5).ceil().clamp(40.0, 72.0) as usize
}

/// 保守判断点 `p` 是否严格落在圆角矩形（及其内接裁剪多边形）内部，用于跳过无需裁剪的快路径。
fn is_well_inside_rounded_rect(p: (f32, f32), w: f32, h: f32, cr: f32) -> bool {
    let (x, y) = p;
    if x < 0.0 || x > w || y < 0.0 || y > h {
        return false;
    }
    if cr <= 0.0 {
        return true;
    }
    let cx = if x < cr {
        Some(cr)
    } else if x > w - cr {
        Some(w - cr)
    } else {
        None
    };
    let cy = if y < cr {
        Some(cr)
    } else if y > h - cr {
        Some(h - cr)
    } else {
        None
    };
    if let (Some(cx), Some(cy)) = (cx, cy) {
        let dx = x - cx;
        let dy = y - cy;
        let safe_r = (cr - 0.1).max(0.0);
        dx * dx + dy * dy <= safe_r * safe_r
    } else {
        true
    }
}

/// 判断凸裁剪多边形 `clip` 的全部顶点是否都已落在椭圆 `(origin, rx, ry)` 内部。
fn ellipse_contains_all(clip: &[(f32, f32)], origin: (f32, f32), rx: f32, ry: f32) -> bool {
    if rx <= 1e-4 || ry <= 1e-4 || clip.is_empty() {
        return false;
    }
    let inv_rx = 1.0 / rx;
    let inv_ry = 1.0 / ry;
    clip.iter().all(|&(x, y)| {
        let nx = (x - origin.0) * inv_rx;
        let ny = (y - origin.1) * inv_ry;
        nx * nx + ny * ny <= 1.0 - 1e-4
    })
}

/// 始终按「内点 → 外点」规范方向求交，确保相邻环段共享径向边上的交点按位一致（0 ULP 缝隙）。
fn clip_edge_intersection(
    in_pt: (f32, f32),
    in_s: f32,
    out_pt: (f32, f32),
    out_s: f32,
) -> (f32, f32) {
    let denom = in_s - out_s;
    if denom.abs() <= 1e-12 {
        return in_pt;
    }
    let t = (in_s / denom).clamp(0.0, 1.0);
    (
        in_pt.0 + (out_pt.0 - in_pt.0) * t,
        in_pt.1 + (out_pt.1 - in_pt.1) * t,
    )
}

/// 用顺时针凸多边形 `clip`（屏幕坐标系 +x 向右、+y 向下）裁剪 `subject` 多边形（Sutherland-Hodgman）。
fn clip_polygon_to_convex(
    subject: &[(f32, f32)],
    clip: &[(f32, f32)],
    scratch: &mut Vec<(f32, f32)>,
    out: &mut Vec<(f32, f32)>,
) {
    out.clear();
    out.extend_from_slice(subject);
    if out.len() < 3 || clip.len() < 3 {
        out.clear();
        return;
    }

    let eps = -1e-5;
    for i in 0..clip.len() {
        if out.is_empty() {
            return;
        }
        let a = clip[i];
        let b = clip[(i + 1) % clip.len()];
        let ex = b.0 - a.0;
        let ey = b.1 - a.1;
        let side = |p: (f32, f32)| ex * (p.1 - a.1) - ey * (p.0 - a.0);

        let mut all_in = true;
        let mut any_in = false;
        for &p in out.iter() {
            if side(p) >= eps {
                any_in = true;
            } else {
                all_in = false;
            }
        }
        if all_in {
            continue;
        }
        if !any_in {
            out.clear();
            return;
        }

        scratch.clear();
        let mut prev = *out.last().unwrap();
        let mut prev_s = side(prev);
        let mut prev_in = prev_s >= eps;
        for &curr in out.iter() {
            let curr_s = side(curr);
            let curr_in = curr_s >= eps;
            if curr_in {
                if !prev_in {
                    scratch.push(clip_edge_intersection(curr, curr_s, prev, prev_s));
                }
                scratch.push(curr);
            } else if prev_in {
                scratch.push(clip_edge_intersection(prev, prev_s, curr, curr_s));
            }
            prev = curr;
            prev_s = curr_s;
            prev_in = curr_in;
        }
        std::mem::swap(out, scratch);
    }

    if out.len() >= 2 {
        scratch.clear();
        for &p in out.iter() {
            if scratch
                .last()
                .is_none_or(|&q| (p.0 - q.0).hypot(p.1 - q.1) > 1e-3)
            {
                scratch.push(p);
            }
        }
        while scratch.len() >= 2 {
            let first = scratch[0];
            let last = *scratch.last().unwrap();
            if (last.0 - first.0).hypot(last.1 - first.1) <= 1e-3 {
                scratch.pop();
            } else {
                break;
            }
        }
        std::mem::swap(out, scratch);
    }
    if out.len() < 3 {
        out.clear();
    }
}

fn push_closed_polygon(builder: &mut PathBuilder, origin: Point<Pixels>, pts: &[(f32, f32)]) {
    if pts.len() < 3 {
        return;
    }
    builder.move_to(point(origin.x + px(pts[0].0), origin.y + px(pts[0].1)));
    for &(x, y) in &pts[1..] {
        builder.line_to(point(origin.x + px(x), origin.y + px(y)));
    }
    builder.close();
}

/// 用 `clip_poly` 严格裁剪已离散好的椭圆外轮廓（局部坐标）。
fn clip_outer_to_rounded_rect(outer: &[(f32, f32)], clip_poly: &[(f32, f32)]) -> Vec<(f32, f32)> {
    let mut scratch = Vec::with_capacity(outer.len() + 8);
    let mut clipped = Vec::with_capacity(outer.len() + 8);
    clip_polygon_to_convex(outer, clip_poly, &mut scratch, &mut clipped);
    clipped
}

/// 生成被 `clip_poly` 严格裁剪后的椭圆光环多边形切片列表（每段为一个无越界凸多边形，
/// 合并进同一 `PathBuilder::fill()` 一次光栅化，避免与圆角边界共边产生的重影或帽端溢出）。
#[allow(clippy::too_many_arguments)]
fn clip_ellipse_ring_polygons(
    origin: (f32, f32),
    rx: f32,
    ry: f32,
    ring_width: f32,
    w: f32,
    h: f32,
    cr: f32,
    clip_poly: &[(f32, f32)],
    outer: &[(f32, f32)],
) -> Vec<Vec<(f32, f32)>> {
    let rx_in = rx - ring_width;
    let ry_in = ry - ring_width;
    if rx_in <= 0.1 || ry_in <= 0.1 {
        let clipped = clip_outer_to_rounded_rect(outer, clip_poly);
        return if clipped.len() >= 3 {
            vec![clipped]
        } else {
            Vec::new()
        };
    }
    if ellipse_contains_all(clip_poly, origin, rx_in, ry_in) {
        return Vec::new();
    }
    let segs = outer.len();
    let inner = ellipse_polygon(origin, rx_in, ry_in, segs);
    let mut scratch = Vec::with_capacity(12);
    let mut clipped = Vec::with_capacity(12);
    let mut pieces = Vec::with_capacity(segs);
    for i in 0..segs {
        let j = (i + 1) % segs;
        let q = [outer[i], outer[j], inner[j], inner[i]];
        if q.iter().all(|&p| is_well_inside_rounded_rect(p, w, h, cr)) {
            pieces.push(q.to_vec());
        } else {
            clip_polygon_to_convex(&q, clip_poly, &mut scratch, &mut clipped);
            if clipped.len() >= 3 {
                pieces.push(clipped.clone());
            }
        }
    }
    pieces
}

/// 绘制一圈受圆角边界严格裁剪的扩散波（填充 + 可选前沿光环）。
#[allow(clippy::too_many_arguments)]
fn paint_clipped_ellipse_wave(
    bounds: Bounds<Pixels>,
    corner_r: Pixels,
    clip_poly: Option<&[(f32, f32)]>,
    origin: (f32, f32),
    rx: f32,
    ry: f32,
    fill_color: Option<Hsla>,
    ring: Option<(f32, Hsla)>,
    window: &mut Window,
) {
    if rx <= 0.05 || ry <= 0.05 {
        return;
    }
    let Some(clip_poly) = clip_poly else {
        // 直角矩形：外层 ContentMask { bounds } 已完全精确，沿用单次 paint_quad 快路径
        let cx = f32::from(bounds.origin.x) + origin.0;
        let cy = f32::from(bounds.origin.y) + origin.1;
        let wave_bounds = Bounds::new(
            point(px(cx - rx), px(cy - ry)),
            size(px(rx * 2.0), px(ry * 2.0)),
        );
        let wave_r = px(rx.min(ry));
        let (ring_w, ring_color) = ring.unwrap_or((0.0, gpui::transparent_black()));
        window.paint_quad(quad(
            wave_bounds,
            Corners::all(wave_r),
            fill_color.unwrap_or_else(gpui::transparent_black),
            Edges::all(px(ring_w)),
            ring_color,
            BorderStyle::Solid,
        ));
        return;
    };

    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    let cr = f32::from(corner_r);
    let outer_covers_all = ellipse_contains_all(clip_poly, origin, rx, ry);

    // 仅在填充或光环确实需要外轮廓顶点时才离散一次，供两者复用
    let active_ring = ring.filter(|(rw, _)| *rw > 0.05);
    let ring_already_outside = active_ring.is_some_and(|(rw, _)| {
        let rx_in = rx - rw;
        let ry_in = ry - rw;
        rx_in > 0.1 && ry_in > 0.1 && ellipse_contains_all(clip_poly, origin, rx_in, ry_in)
    });
    let need_outer = (fill_color.is_some() && !outer_covers_all)
        || (active_ring.is_some() && !ring_already_outside);
    let outer_buf = need_outer.then(|| ellipse_polygon(origin, rx, ry, ellipse_segments(rx, ry)));
    let outer_well_inside = outer_buf.as_ref().is_some_and(|pts| {
        pts.iter()
            .all(|&p| is_well_inside_rounded_rect(p, w, h, cr))
    });
    let mut clipped_fill_buf: Option<Vec<(f32, f32)>> = None;

    // 1. 内波面填充
    if let Some(fc) = fill_color {
        if outer_covers_all {
            window.paint_quad(fill(bounds, fc).corner_radii(Corners::all(corner_r)));
        } else if let Some(outer) = outer_buf.as_deref() {
            let poly = if outer_well_inside {
                outer
            } else {
                clipped_fill_buf = Some(clip_outer_to_rounded_rect(outer, clip_poly));
                clipped_fill_buf.as_deref().unwrap_or(&[])
            };
            if poly.len() >= 3 {
                let mut builder = PathBuilder::fill();
                push_closed_polygon(&mut builder, bounds.origin, poly);
                if let Ok(path) = builder.build() {
                    window.paint_path(path, fc);
                }
            }
        }
    }

    // 2. 前沿光环 / 余波环
    if let Some((ring_w, rc)) = active_ring {
        if ring_already_outside {
            return;
        }
        let rx_in = rx - ring_w;
        let ry_in = ry - ring_w;
        if rx_in <= 0.1 || ry_in <= 0.1 {
            if outer_covers_all {
                window.paint_quad(fill(bounds, rc).corner_radii(Corners::all(corner_r)));
            } else if let Some(outer) = outer_buf.as_deref() {
                let poly = if outer_well_inside {
                    outer
                } else if let Some(cached) = clipped_fill_buf.as_deref() {
                    cached
                } else {
                    clipped_fill_buf = Some(clip_outer_to_rounded_rect(outer, clip_poly));
                    clipped_fill_buf.as_deref().unwrap_or(&[])
                };
                if poly.len() >= 3 {
                    let mut builder = PathBuilder::fill();
                    push_closed_polygon(&mut builder, bounds.origin, poly);
                    if let Ok(path) = builder.build() {
                        window.paint_path(path, rc);
                    }
                }
            }
            return;
        }
        let Some(outer) = outer_buf.as_deref() else {
            return;
        };
        if outer_well_inside {
            // 整圈光环完全落在圆角内部：两道同心不相交轮廓用 EvenOdd 一次画完
            let inner = ellipse_polygon(origin, rx_in, ry_in, outer.len());
            let mut builder = PathBuilder::fill().with_style(PathStyle::Fill(FillOptions {
                fill_rule: FillRule::EvenOdd,
            }));
            push_closed_polygon(&mut builder, bounds.origin, outer);
            push_closed_polygon(&mut builder, bounds.origin, &inner);
            if let Ok(path) = builder.build() {
                window.paint_path(path, rc);
            }
        } else {
            let pieces =
                clip_ellipse_ring_polygons(origin, rx, ry, ring_w, w, h, cr, clip_poly, outer);
            if !pieces.is_empty() {
                let mut builder = PathBuilder::fill();
                for piece in &pieces {
                    push_closed_polygon(&mut builder, bounds.origin, piece);
                }
                if let Ok(path) = builder.build() {
                    window.paint_path(path, rc);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_wave_effects(
    state_rc: &SharedWaveState,
    hitbox: &Hitbox,
    bounds: Bounds<Pixels>,
    radius: Pixels,
    tint: Option<Hsla>,
    clickable: bool,
    window: &mut Window,
    cx: &mut App,
) {
    if !animations_enabled() {
        return;
    }
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    if w < 1.0 || h < 1.0 {
        return;
    }
    let now = Instant::now();
    let pal = palette();
    let (hover_tint, click_tint) = resolve_tint(tint, pal);
    let corner_r = clamped_radius(radius, bounds);
    let cr = f32::from(corner_r);

    // 同步本帧实际悬停状态（兜底捕获鼠标在树重建或列表滚动后离开/落入）
    let currently_hovered = hitbox.is_hovered(window);
    let mouse_pos = window.mouse_position();
    let (hover_level, hover_wave_snap, ripples_snap, press_alpha, animating) = {
        let mut st = state_rc.borrow_mut();
        st.on_hover_change(currently_hovered, mouse_pos, bounds, now);
        let animating = st.prune_and_is_animating(now);
        let hover_level = st.hover_fade.value_at(now);
        let hover_wave_snap = st.hover_wave;
        let ripples_snap = st.ripples.clone();
        let press_alpha = st.press_alpha(now, pal.is_light);
        (
            hover_level,
            hover_wave_snap,
            ripples_snap,
            press_alpha,
            animating,
        )
    };

    let glow_alpha = hover_glow_alpha(hover_level, pal.is_light);
    let has_paint = glow_alpha > 0.002
        || hover_wave_snap.is_some()
        || !ripples_snap.is_empty()
        || press_alpha > 0.002;

    if has_paint && bounds.intersects(&window.content_mask().bounds) {
        let needs_wave_clip = cr > 0.5 && (hover_wave_snap.is_some() || !ripples_snap.is_empty());
        let clip_poly_buf = needs_wave_clip.then(|| rounded_rect_polygon(w, h, cr));
        let clip_poly = clip_poly_buf.as_deref();

        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            // 1. 平滑悬停微光底韵
            if glow_alpha > 0.002 {
                window.paint_quad(
                    fill(bounds, with_alpha(hover_tint, glow_alpha))
                        .corner_radii(Corners::all(corner_r)),
                );
            }

            // 2. 鼠标移入选中波动（涟漪扩散 + 圆角内缘呼吸微光）
            if let Some(hw) = hover_wave_snap {
                let elapsed_ms =
                    now.saturating_duration_since(hw.started_at).as_secs_f32() * 1000.0;
                let origin = clamp_point_to_rounded_rect(hw.origin, w, h, cr);
                if let Some(frame) =
                    hover_wave_frame_with_radius(elapsed_ms, w, h, origin, cr, pal.is_light)
                {
                    paint_clipped_ellipse_wave(
                        bounds,
                        corner_r,
                        clip_poly,
                        origin,
                        frame.rx,
                        frame.ry,
                        (frame.fill_alpha > 0.002)
                            .then(|| with_alpha(hover_tint, frame.fill_alpha)),
                        (frame.ring_alpha > 0.002)
                            .then(|| (1.0, with_alpha(hover_tint, frame.ring_alpha))),
                        window,
                    );
                    if frame.border_pulse_alpha > 0.004 {
                        window.paint_quad(quad(
                            bounds,
                            Corners::all(corner_r),
                            gpui::transparent_black(),
                            Edges::all(px(1.0)),
                            with_alpha(hover_tint, frame.border_pulse_alpha),
                            BorderStyle::Solid,
                        ));
                    }
                }
            }

            // 3. 按下瞬间触感反馈
            if press_alpha > 0.002 {
                window.paint_quad(
                    fill(bounds, with_alpha(click_tint, press_alpha))
                        .corner_radii(Corners::all(corner_r)),
                );
            }

            // 4. 点击水波纹（主波面 + 领跑光环 + 滞后次余波环）
            for ripple in &ripples_snap {
                let elapsed_ms = now
                    .saturating_duration_since(ripple.started_at)
                    .as_secs_f32()
                    * 1000.0;
                let origin = clamp_point_to_rounded_rect(ripple.origin, w, h, cr);
                let max_d = max_rounded_rect_distance(origin, w, h, cr);
                if let Some(frame) = click_ripple_frame(elapsed_ms, max_d, pal.is_light) {
                    let r = frame.radius;
                    paint_clipped_ellipse_wave(
                        bounds,
                        corner_r,
                        clip_poly,
                        origin,
                        r,
                        r,
                        (frame.fill_alpha > 0.002)
                            .then(|| with_alpha(click_tint, frame.fill_alpha)),
                        (frame.ring_alpha > 0.002)
                            .then(|| (frame.ring_width, with_alpha(click_tint, frame.ring_alpha))),
                        window,
                    );
                    if let Some((er, ea)) = frame.echo {
                        paint_clipped_ellipse_wave(
                            bounds,
                            corner_r,
                            clip_poly,
                            origin,
                            er,
                            er,
                            None,
                            (ea > 0.002).then(|| (1.0, with_alpha(click_tint, ea))),
                            window,
                        );
                    }
                }
            }
        });
    }

    // 只在有活跃动效时要下一帧；播完立刻停帧
    if animating {
        request_wave_frame(window, cx);
    }

    // 挂事件监听：不拦鼠标、不吞事件，只在跨边界或点击时 notify 当前视图
    let view = window.current_view();

    {
        let st = state_rc.clone();
        let hb = hitbox.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture || !animations_enabled() {
                return;
            }
            let now_hovered = hb.is_hovered(window);
            let changed = st.borrow_mut().on_hover_change(
                now_hovered,
                event.position,
                bounds,
                Instant::now(),
            );
            if changed {
                cx.notify(view);
            }
        });
    }

    {
        let st = state_rc.clone();
        let hb = hitbox.clone();
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture || !animations_enabled() {
                return;
            }
            let now_hovered = hb.is_hovered(window);
            let changed = st.borrow_mut().on_hover_change(
                now_hovered,
                event.position,
                bounds,
                Instant::now(),
            );
            if changed {
                cx.notify(view);
            }
        });
    }

    {
        let st = state_rc.clone();
        window.on_mouse_event(move |_: &MouseExitEvent, phase, _window, cx| {
            if phase != DispatchPhase::Capture || !animations_enabled() {
                return;
            }
            let changed = st.borrow_mut().on_hover_change(
                false,
                point(px(0.0), px(0.0)),
                bounds,
                Instant::now(),
            );
            if changed {
                cx.notify(view);
            }
        });
    }

    if clickable {
        {
            let st = state_rc.clone();
            let hb = hitbox.clone();
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble
                    || event.button != MouseButton::Left
                    || !animations_enabled()
                    || !hb.is_hovered(window)
                {
                    return;
                }
                let now = Instant::now();
                if !try_claim_click(event.position, bounds, &st, now) {
                    return;
                }
                st.borrow_mut().push_click(event.position, bounds, now);
                cx.notify(view);
            });
        }
        {
            let st = state_rc.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, _window, cx| {
                if phase != DispatchPhase::Capture || event.button != MouseButton::Left {
                    return;
                }
                if st.borrow_mut().on_mouse_up(Instant::now()) {
                    cx.notify(view);
                }
            });
        }
    }
}

// ─── 子元素型波动叠加层（挂在 Stateful<Div> 上，不改返回类型） ──

/// 绝对定位铺满父控件的波动反馈叠加层。
pub struct WaveLayer {
    id: ElementId,
    radius: Pixels,
    tint: Option<Hsla>,
    clickable: bool,
}

impl WaveLayer {
    pub fn new(radius: Pixels, tint: Option<Hsla>) -> Self {
        Self {
            id: ElementId::Name("__mt_wave__".into()),
            radius,
            tint,
            clickable: true,
        }
    }

    pub fn with_id(mut self, id: impl Into<ElementId>) -> Self {
        self.id = id.into();
        self
    }

    pub fn hover_only(mut self) -> Self {
        self.clickable = false;
        self
    }
}

/// 创建一个独立的波动子层（给无 `Stateful` 的普通 `Div` 使用，需传入局部唯一 id）。
pub fn wave_layer(id: impl Into<ElementId>, radius: Pixels, tint: Option<Hsla>) -> WaveLayer {
    WaveLayer::new(radius, tint).with_id(id)
}

pub struct WavePrepaint {
    hitbox: Hitbox,
    state: SharedWaveState,
}

impl Element for WaveLayer {
    type RequestLayoutState = ();
    type PrepaintState = WavePrepaint;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let style = Style {
            position: Position::Absolute,
            inset: Edges::all(px(0.0).into()),
            ..Style::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let state = match id {
            Some(gid) => window.with_element_state::<SharedWaveState, _>(gid, |prev, _| {
                let s = prev.unwrap_or_default();
                (s.clone(), s)
            }),
            None => Rc::new(RefCell::new(WaveState::default())),
        };
        WavePrepaint { hitbox, state }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        paint_wave_effects(
            &prepaint.state,
            &prepaint.hitbox,
            bounds,
            self.radius,
            self.tint,
            self.clickable,
            window,
            cx,
        );
    }
}

// ─── 包装型波动元素（给无法 `.child()` 的组件如 gpui-component Button 用） ──

/// 包裹任意元素以叠加点击水波纹与鼠标移入选中波动（零布局改动）。
pub struct WaveBox {
    id: ElementId,
    child: AnyElement,
    radius: Pixels,
    tint: Option<Hsla>,
    clickable: bool,
}

/// 把任意 `IntoElement` 包上点击水波纹与移入选中波动。
pub fn wave_box(
    id: impl Into<ElementId>,
    child: impl IntoElement,
    radius: Pixels,
    tint: Option<Hsla>,
) -> WaveBox {
    WaveBox {
        id: id.into(),
        child: child.into_any_element(),
        radius,
        tint,
        clickable: true,
    }
}

impl Element for WaveBox {
    type RequestLayoutState = ();
    type PrepaintState = WavePrepaint;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.child.prepaint(window, cx);
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let state = match id {
            Some(gid) => window.with_element_state::<SharedWaveState, _>(gid, |prev, _| {
                let s = prev.unwrap_or_default();
                (s.clone(), s)
            }),
            None => Rc::new(RefCell::new(WaveState::default())),
        };
        WavePrepaint { hitbox, state }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
        paint_wave_effects(
            &prepaint.state,
            &prepaint.hitbox,
            bounds,
            self.radius,
            self.tint,
            self.clickable,
            window,
            cx,
        );
    }
}

// ─── 链式扩展 Trait（与 TooltipExt 同风格） ───────────────────

/// 给任意带 `.id(...)` 的可交互容器一键挂载「点击水波纹 + 鼠标移入选中波动」。
///
/// ```ignore
/// div().id("save-btn").cursor_pointer().wave().on_click(...)
/// div().id("danger-btn").cursor_pointer().wave_tint(px(4.0), ui::color_error())
/// ```
///
/// ⚠️ 这里不许设定位方式：波动层总是铺满父元素，父元素是 `relative`（gpui 默认）还是
/// `absolute` 都行。加一句 `.relative()` 就会冲掉调用方前面写的 `.absolute()`，浮钮掉回普通
/// 排版、跑出可视区。
pub trait WaveExt: StatefulInteractiveElement + ParentElement + Styled + Sized {
    /// 默认 4px 圆角、主题自适应色调的点击水波纹 + 移入选中波动。
    fn wave(self) -> Self {
        self.child(WaveLayer::new(px(4.0), None))
    }

    /// 指定圆角（轮廓微光贴合控件圆角）。
    fn wave_rounded(self, radius: Pixels) -> Self {
        self.child(WaveLayer::new(radius, None))
    }

    /// 全圆角胶囊 / 圆形按钮（圆角自动钳到短边一半）。
    fn wave_full(self) -> Self {
        self.child(WaveLayer::new(px(FULL_RADIUS_SENTINEL), None))
    }

    /// 指定圆角与专属波动色调（如危险按钮红、主按钮对比色）。
    fn wave_tint(self, radius: Pixels, tint: Hsla) -> Self {
        self.child(WaveLayer::new(radius, Some(tint)))
    }
}

impl<T: StatefulInteractiveElement + ParentElement + Styled> WaveExt for T {}

#[cfg(test)]
mod tests {
    use super::*;

    /// 终端的「回到底部」按钮、并排 diff 中间栏的按钮都是先 `.absolute()` 再挂波动的。
    #[test]
    fn 挂波动不改调用方的定位方式() {
        use gpui::{InteractiveElement as _, div};

        let floating = || div().id("button").absolute();
        for mut button in [
            floating().wave(),
            floating().wave_rounded(px(4.0)),
            floating().wave_full(),
            floating().wave_tint(px(4.0), gpui::red()),
        ] {
            assert_eq!(button.style().position, Some(Position::Absolute));
        }
    }

    #[test]
    fn 最远顶点距离按实际落点算() {
        // 落在正中:到四角等距
        let d_center = max_corner_distance((50.0, 20.0), 100.0, 40.0);
        assert!((d_center - (50.0_f32.hypot(20.0))).abs() < 1e-4);
        // 落在左上角:到右下角最远
        let d_corner = max_corner_distance((0.0, 0.0), 100.0, 40.0);
        assert!((d_corner - (100.0_f32.hypot(40.0))).abs() < 1e-4);
        assert!(d_corner > d_center);
        // 越界坐标自动钳回矩形内
        assert_eq!(max_corner_distance((-20.0, -10.0), 100.0, 40.0), d_corner);
    }

    #[test]
    fn 点击水波纹单调扩散并在终态收零() {
        let max_d = 120.0;
        let early = click_ripple_frame(20.0, max_d, false).expect("起步活跃");
        let mid = click_ripple_frame(140.0, max_d, false).expect("中段活跃");
        let late = click_ripple_frame(320.0, max_d, false).expect("尾段活跃");
        assert!(early.radius < mid.radius && mid.radius < late.radius);
        assert!(mid.echo.is_some(), "中段应有滞后次余波环");
        assert!(late.fill_alpha < mid.fill_alpha, "后半程平滑淡出");
        assert!(
            click_ripple_frame(WAVE_CLICK_DURATION.as_secs_f32() * 1000.0, max_d, false).is_none(),
            "播完即停"
        );
    }

    #[test]
    fn 移入选中波动宽条呈椭圆_方钮呈圆形_播完即停() {
        let wide = hover_wave_frame(80.0, 220.0, 28.0, (20.0, 14.0), false).unwrap();
        assert!(wide.rx > wide.ry * 1.5, "宽条应水平舒展扫过: {wide:?}");
        assert!(wide.border_pulse_alpha > 0.0);

        let square = hover_wave_frame(80.0, 32.0, 32.0, (16.0, 16.0), false).unwrap();
        assert!((square.rx - square.ry).abs() < 1e-4, "方钮呈圆形扩散");

        assert!(
            hover_wave_frame(
                WAVE_HOVER_DURATION.as_secs_f32() * 1000.0,
                220.0,
                28.0,
                (20.0, 14.0),
                false,
            )
            .is_none(),
            "播完即停"
        );
    }

    #[test]
    fn 嵌套控件同坐标点击只认领最内层() {
        let t0 = Instant::now();
        let p = point(px(120.0), px(64.0));
        let outer_bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(280.0), px(60.0)));
        let inner_bounds = Bounds::new(point(px(108.0), px(52.0)), size(px(24.0), px(24.0)));
        let outer: SharedWaveState = Rc::new(RefCell::new(WaveState::default()));
        let inner: SharedWaveState = Rc::new(RefCell::new(WaveState::default()));

        // 情形 1：内层先认领，外层后到 -> 外层被拒
        assert!(try_claim_click(p, inner_bounds, &inner, t0));
        inner.borrow_mut().push_click(p, inner_bounds, t0);
        assert!(!try_claim_click(
            p,
            outer_bounds,
            &outer,
            t0 + Duration::from_millis(1)
        ));
        assert_eq!(inner.borrow().ripples.len(), 1);
        assert_eq!(outer.borrow().ripples.len(), 0);

        // 情形 2：外层先认领，内层后到 -> 自动撤销外层波纹并由内层接管
        let t1 = t0 + CLICK_CLAIM_WINDOW + Duration::from_millis(5);
        assert!(try_claim_click(p, outer_bounds, &outer, t1));
        outer.borrow_mut().push_click(p, outer_bounds, t1);
        assert_eq!(outer.borrow().ripples.len(), 1);
        let t2 = t1 + Duration::from_millis(1);
        assert!(try_claim_click(p, inner_bounds, &inner, t2));
        inner.borrow_mut().push_click(p, inner_bounds, t2);
        assert_eq!(
            outer.borrow().ripples.len(),
            0,
            "外层波纹被更小内层自动撤销"
        );
        assert!(!outer.borrow().pressed);
        assert_eq!(inner.borrow().ripples.len(), 2);
    }

    #[test]
    fn 悬停渐变半路掉头不跳变() {
        let t0 = Instant::now();
        let mut fade = HoverFade::settled(0.0);
        fade.retarget(1.0, t0);
        let mid = t0 + Duration::from_millis(50);
        let shown = fade.value_at(mid);
        assert!(shown > 0.0 && shown < 1.0);
        // 半路移出：从当前显示值平滑回落
        fade.retarget(0.0, mid);
        assert!((fade.value_at(mid) - shown).abs() < 1e-5);
        assert!(!fade.running_at(mid + WAVE_HOVER_OUT_DURATION + Duration::from_millis(5)));
        assert_eq!(
            fade.value_at(mid + WAVE_HOVER_OUT_DURATION + Duration::from_millis(5)),
            0.0
        );
    }

    #[test]
    fn 连点最多叠加三圈且旧波自然淘汰() {
        let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(100.0), px(30.0)));
        let p = point(px(50.0), px(15.0));
        let t0 = Instant::now();
        let mut st = WaveState::default();
        for i in 0..5 {
            st.push_click(p, bounds, t0 + Duration::from_millis(i * 40));
        }
        assert_eq!(st.ripples.len(), MAX_RIPPLES);
        // 播完后全部清理，不再请求帧
        let after =
            t0 + Duration::from_millis(4 * 40) + WAVE_CLICK_DURATION + Duration::from_millis(10);
        assert!(!st.prune_and_is_animating(after));
        assert!(st.ripples.is_empty());
    }

    #[test]
    fn 限帧_没人登记就收摊_再登记重新起拍() {
        let tick = Duration::from_micros(16_667);
        let (a, b) = (EntityId::from(1), EntityId::from(2));
        let t0 = Instant::now();
        let mut frames = WaveFrames::default();

        assert!(frames.request(a, t0), "第一个登记的起拍");
        assert!(!frames.request(b, t0), "在跑就不再起第二条");
        assert!(!frames.request(a, t0), "同一视图不重复登记");
        // 到拍一起取走,合成一帧
        assert_eq!(frames.take_due(t0 + tick, tick), Some(vec![a, b]));
        // 波播完了没人再登记:收摊
        assert_eq!(frames.take_due(t0 + tick * 2, tick), None);
        assert!(frames.request(a, t0 + tick * 3), "收摊后再登记要重新起拍");
    }

    #[test]
    fn 限帧_半拍内刚画过的留到下一拍() {
        let tick = Duration::from_millis(16);
        let (a, b) = (EntityId::from(1), EntityId::from(2));
        let t0 = Instant::now();
        let mut frames = WaveFrames::default();
        frames.request(a, t0);
        frames.request(b, t0);
        // 鼠标换行让 b 在拍点前 4ms 又画了一遍
        frames.request(b, t0 + Duration::from_millis(12));
        assert_eq!(frames.take_due(t0 + tick, tick), Some(vec![a]));
        assert_eq!(frames.take_due(t0 + tick * 2, tick), Some(vec![b]));
    }

    /// 拍点 → 等合成 → 整窗布局绘制,加起来超过半拍是常态。那一帧就是节拍自己要的,
    /// 按画完的时刻扣留会隔一拍丢一拍,60fps 变成 16 / 33ms 来回跳。
    #[test]
    fn 限帧_节拍自己引出的那一帧画得慢_下一拍照样放行() {
        let tick = Duration::from_micros(16_667);
        let a = EntityId::from(1);
        let t0 = Instant::now();
        let mut frames = WaveFrames::default();
        frames.request(a, t0);
        for i in 1..=10 {
            let beat = t0 + tick * i;
            assert_eq!(frames.take_due(beat, tick), Some(vec![a]), "第 {i} 拍");
            // 12ms 后才画到;同一次绘制里有两条波在播,各登记一次
            frames.request(a, beat + Duration::from_millis(12));
            frames.request(a, beat + Duration::from_millis(13));
            frames.painted(a);
        }
        // 节拍那一帧画完之后,别的原因又带着重绘了一次:仍按实际时刻扣留
        let beat = t0 + tick * 11;
        assert_eq!(frames.take_due(beat, tick), Some(vec![a]));
        frames.request(a, beat + Duration::from_millis(3));
        frames.painted(a);
        frames.request(a, beat + Duration::from_millis(12));
        assert_eq!(frames.take_due(t0 + tick * 12, tick), Some(vec![]));
        assert_eq!(frames.take_due(t0 + tick * 13, tick), Some(vec![a]));
    }

    #[test]
    fn 限帧_拍点落在固定网格上_醒晚了不累积() {
        let tick = Duration::from_millis(16);
        // 起拍那一刻:睡满一拍
        assert_eq!(until_next_tick(Duration::ZERO, tick), tick);
        // 晚醒 2ms:下一觉少睡 2ms,仍落回网格
        assert_eq!(
            until_next_tick(Duration::from_millis(18), tick),
            Duration::from_millis(14)
        );
        // 晚到不足半拍:跳到再下一拍,不连着画两帧
        assert_eq!(
            until_next_tick(Duration::from_millis(29), tick),
            Duration::from_millis(19)
        );
        // 模拟每次都晚醒 1.5ms 跑一秒:拍数仍是 62(1000 / 16)
        let (mut at, mut ticks) = (Duration::ZERO, 0);
        while at < Duration::from_secs(1) {
            at += until_next_tick(at, tick) + Duration::from_micros(1_500);
            ticks += 1;
        }
        assert!((61..=63).contains(&ticks), "一秒 {ticks} 拍");
    }

    #[test]
    fn 停帧时波纹各层都淡到看不出来() {
        const LEVEL: f32 = 1.0 / 255.0;
        for is_light in [false, true] {
            let at = WAVE_CLICK_DURATION.as_secs_f32() * 1000.0 * VISIBLE_SPAN;
            let f = click_ripple_frame(at, 120.0, is_light).unwrap();
            assert!(f.fill_alpha < LEVEL && f.ring_alpha < LEVEL, "{f:?}");
            assert!(f.echo.is_none_or(|(_, alpha)| alpha < LEVEL), "{f:?}");
            let at = WAVE_HOVER_DURATION.as_secs_f32() * 1000.0 * VISIBLE_SPAN;
            let f = hover_wave_frame(at, 220.0, 28.0, (20.0, 14.0), is_light).unwrap();
            assert!(
                f.fill_alpha < LEVEL && f.ring_alpha < LEVEL && f.border_pulse_alpha < LEVEL,
                "{f:?}"
            );
        }
    }

    #[test]
    fn 圆角矩形最远距离与落点钳制精确符合圆形与胶囊几何() {
        // 32×32 正圆：圆心到边界最远距离严格等于半径 16（而非正方形对角线 22.63）
        assert!((max_rounded_rect_distance((16.0, 16.0), 32.0, 32.0, 16.0) - 16.0).abs() < 1e-4);
        // 32×32 正圆：落点在圆周最左端，最远距离等于直径 32
        assert!((max_rounded_rect_distance((0.0, 16.0), 32.0, 32.0, 16.0) - 32.0).abs() < 1e-4);
        // 落点位于包围正方形左上角（圆外）：自动投影到圆周上，再量最远距离等于直径 32
        let clamped = clamp_point_to_rounded_rect((0.0, 0.0), 32.0, 32.0, 16.0);
        assert!(((clamped.0 - 16.0).hypot(clamped.1 - 16.0) - 16.0).abs() < 1e-3);
        assert!((max_rounded_rect_distance((0.0, 0.0), 32.0, 32.0, 16.0) - 32.0).abs() < 1e-3);
        // 36×20 胶囊：中心到左右端弧最远 18，最左端到最右端 36
        assert!((max_rounded_rect_distance((18.0, 10.0), 36.0, 20.0, 10.0) - 18.0).abs() < 1e-4);
        assert!((max_rounded_rect_distance((0.0, 10.0), 36.0, 20.0, 10.0) - 36.0).abs() < 1e-4);
        // 圆角为 0 时与 max_corner_distance 严格一致
        assert!(
            (max_rounded_rect_distance((12.0, 8.0), 100.0, 40.0, 0.0)
                - max_corner_distance((12.0, 8.0), 100.0, 40.0))
            .abs()
                < 1e-4
        );
    }

    #[test]
    fn 圆形按钮扩散波与光环被严格裁剪在圆内绝不溢出成圆角正方形() {
        let (w, h, cr) = (32.0, 32.0, 16.0);
        let clip_poly = rounded_rect_polygon(w, h, cr);
        assert!(clip_poly.len() >= 32, "圆形裁剪多边形应平滑细分");
        for &(x, y) in &clip_poly {
            let d = (x - 16.0).hypot(y - 16.0);
            assert!(
                (d - 16.0).abs() < 1e-3,
                "裁剪顶点必须落在圆周上: ({x}, {y}) d={d}"
            );
        }

        // 覆盖中心、偏心、边缘以及圆外正方形角点投影后的落点，和从小到超界的全阶段半径
        let origins = [
            (16.0, 16.0),
            (4.0, 16.0),
            (28.0, 20.0),
            clamp_point_to_rounded_rect((0.0, 0.0), w, h, cr),
            clamp_point_to_rounded_rect((31.0, 1.0), w, h, cr),
        ];
        let radii = [1.0, 5.0, 12.0, 15.8, 16.2, 19.0, 24.0, 36.0];
        for origin in origins {
            for r in radii {
                let outer = ellipse_polygon(origin, r, r, ellipse_segments(r, r));
                // 填充多边形：所有顶点距圆心 <= 16.0，且可被 PathBuilder 正常构建
                let fill_poly = clip_outer_to_rounded_rect(&outer, &clip_poly);
                assert!(fill_poly.len() >= 3, "origin={origin:?} r={r} 应有填充区域");
                for &(x, y) in &fill_poly {
                    let dist = (x - 16.0).hypot(y - 16.0);
                    assert!(
                        dist <= cr + 1e-2,
                        "填充波纹溢出圆形边界变成圆角正方形: origin={origin:?} r={r} pt=({x},{y}) dist={dist}"
                    );
                }
                let mut fb = PathBuilder::fill();
                push_closed_polygon(&mut fb, point(px(10.0), px(20.0)), &fill_poly);
                assert!(fb.build().is_ok(), "填充路径 tessellation 应成功");

                // 光环切片：所有顶点距圆心 <= 16.0，且合并进单一 PathBuilder 可正常构建
                let ring_pieces =
                    clip_ellipse_ring_polygons(origin, r, r, 1.2, w, h, cr, &clip_poly, &outer);
                let mut rb = PathBuilder::fill();
                for piece in &ring_pieces {
                    assert!(piece.len() >= 3);
                    for &(x, y) in piece {
                        let dist = (x - 16.0).hypot(y - 16.0);
                        assert!(
                            dist <= cr + 1e-2,
                            "光环溢出圆形边界: origin={origin:?} r={r} pt=({x},{y}) dist={dist}"
                        );
                    }
                    push_closed_polygon(&mut rb, point(px(10.0), px(20.0)), piece);
                }
                if !ring_pieces.is_empty() {
                    assert!(rb.build().is_ok(), "光环路径 tessellation 应成功");
                }
            }
        }
        // 当光环内径完全包住整颗圆钮后，光环切片应为空（彻底离开圆钮，0 绘制）
        let big_r = 35.0;
        let big_outer = ellipse_polygon((16.0, 16.0), big_r, big_r, ellipse_segments(big_r, big_r));
        assert!(
            clip_ellipse_ring_polygons(
                (16.0, 16.0),
                big_r,
                big_r,
                1.0,
                w,
                h,
                cr,
                &clip_poly,
                &big_outer,
            )
            .is_empty()
        );
    }

    #[test]
    fn 胶囊与宽条圆角按钮的椭圆波纹同样不越出四角圆弧() {
        let cases = [
            // 36×20 开关胶囊
            (
                36.0_f32,
                20.0_f32,
                10.0_f32,
                (4.0, 10.0),
                28.0_f32,
                22.0_f32,
            ),
            // 200×28 宽菜单项（水平椭圆波）
            (200.0, 28.0, 6.0, (12.0, 14.0), 190.0, 22.0),
        ];
        for (w, h, cr, origin, rx, ry) in cases {
            let clip_poly = rounded_rect_polygon(w, h, cr);
            let outer = ellipse_polygon(origin, rx, ry, ellipse_segments(rx, ry));
            let fill_poly = clip_outer_to_rounded_rect(&outer, &clip_poly);
            assert!(fill_poly.len() >= 3);
            let pieces =
                clip_ellipse_ring_polygons(origin, rx, ry, 1.0, w, h, cr, &clip_poly, &outer);
            for pt in fill_poly.iter().chain(pieces.iter().flatten()) {
                let (x, y) = *pt;
                assert!(x >= -1e-2 && x <= w + 1e-2 && y >= -1e-2 && y <= h + 1e-2);
                // 若落在四角圆角区，必须落在对应圆弧半径内
                let cx = if x < cr {
                    Some(cr)
                } else if x > w - cr {
                    Some(w - cr)
                } else {
                    None
                };
                let cy = if y < cr {
                    Some(cr)
                } else if y > h - cr {
                    Some(h - cr)
                } else {
                    None
                };
                if let (Some(cx), Some(cy)) = (cx, cy) {
                    let dist = (x - cx).hypot(y - cy);
                    assert!(
                        dist <= cr + 1e-2,
                        "椭圆波纹越出圆角: ({w}x{h} r={cr}) pt=({x},{y}) dist={dist}"
                    );
                }
            }
        }
    }
}
