//! 看图页签的缩放与平移。
//!
//! 打开时按**原始尺寸**(100%:一个图像像素 = 一个逻辑像素,与 Markdown 预览里
//! `image_display_width` 同一口径)居中显示。旧版是 `object-fit: contain` 撑满内容区 ——
//! 小图(图标、截图局部)被放大成一团糊,大图被压得看不清细节,也没有任何缩放手段。
//! 比视口大的那一轴拖得动。
//!
//! # 交互
//!
//! | 输入 | 动作 |
//! |---|---|
//! | 鼠标滚轮(逐格) | 以光标为中心缩放(与 [`crate::image_lightbox`] 同一手感) |
//! | Ctrl / ⌘ + 滚轮、触控板捏合 | 以光标为中心缩放 |
//! | 触控板双指滑动、触屏拖、Shift + 滚轮 | 平移 |
//! | 左键拖动 | 平移(拖出内容区也跟手,见 [`image_view_probe`] 的窗口级监听) |
//! | 双击 | 原始大小 ↔ 适应窗口 |
//! | `+` / `=`、`-`、`0`(可带 Ctrl / ⌘) | 放大 / 缩小 / 原始大小 |
//! | 工具栏 | 尺寸 · − 百分比 + · 适应窗口 · 原始大小 |
//!
//! 鼠标滚轮与触控板靠 [`gpui::ScrollDelta::precise`] 分开:Windows 上滚轮报 `Lines`
//! (Shift 已由平台层换成横向),精确触控板经 DirectManipulation 报 `Pixels`。滚轮缩放
//! 按「格」算(一格一档 [`ZOOM_STEP`]),不跟系统「每格滚几行」变,见
//! [`crate::image_lightbox::zoom_scroll_px`]。
//!
//! # 坐标模型
//!
//! [`ImageView::pan`] 是**图片中心相对视口中心**的位移。布局上图片是 flex 居中的子元素,
//! 再用 `relative` 偏移挪 `pan` —— 首帧还没量到视口也能把 100% 的图画在正中,视口变大
//! 变小时图跟着中心走。比视口小的那一轴 pan 恒为 0(居中、拖不动),比视口大的那一轴夹在
//! 「边缘不离开视口」之内([`clamp_pan`])。围绕光标缩放与放大浮层是同一个公式
//! ([`zoom_about`]),只是原点换成了视口中心。
//!
//! 视口(内容区在窗口里的矩形)由同层一块 canvas 在 prepaint 里量,变了且影响画面
//! (「适应窗口」要重算倍率、pan 要重夹)时排下一帧重画 —— 绘制阶段里的 `notify` 与
//! `window.refresh()` 都不会再触发一帧,只能走 `on_next_frame`。
//!
//! 位图不为缩放重新解码:放大 3 倍以内是 GPU 双线性采样,再往上按像素格画(后台最近邻放大
//! 可见那一片,见 [`super::image_pixels`]);svg 用的是 2× 栅格那一份(同放大浮层),一律
//! 双线性。画图时位置吸附到设备像素(`Window::paint_image` 的 `snap_bounds`),100% 不会
//! 因为半像素居中而发糊。

use std::sync::Arc;

use gpui::{
    AnyElement, Bounds, ClickEvent, Context, Entity, InteractiveElement, IntoElement, Keystroke,
    Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement,
    PinchEvent, Pixels, Point, ScrollEvent, Size, StatefulInteractiveElement, Styled,
    StyledImage as _, Window, canvas, div, img, point, prelude::FluentBuilder as _, px, size,
};
use mt_ui::tooltip::TooltipExt as _;

use super::image_pixels::{FrameGeom, PIXELATE_FROM, paint_with_tile, visible_src};
use super::{FileViewer, TOOLBAR_CONTROL_H, toolbar_outline_button};
use crate::i18n::t;
use crate::image_lightbox::{ZOOM_STEP, fit_zoom, wheel_zoom_factor, zoom_about, zoom_scroll_px};
use crate::ui;

/// 「适应窗口」时图片四周至少留这么多空(逻辑像素),与旧版内容区的 `p(24)` 一致。
const FIT_PADDING: f32 = 24.0;
/// 手动缩放的绝对上下限(相对原始尺寸)。下限另与「适应窗口」取小(超大图的 fit
/// 本身就可能更低),上限另与之取大(极小的图标适应窗口时可能超过 32×)。32× 是给
/// 像素图 / 图标逐像素看用的;放浮层那边 8× 就够,那里只放 mermaid 图表。
const MIN_ZOOM: f32 = 0.1;
const MAX_ZOOM: f32 = 32.0;
/// 工具栏 − / + 与键盘一下跳到的档位(相对原始尺寸)。滚轮是连续的,不走档位。
/// 档位之外(超大图的 fit 低于 0.1、极小图的 fit 高于 32)按 [`ZOOM_STEP`] 乘除。
const ZOOM_LEVELS: [f32; 18] = [
    0.1, 0.25, 0.33, 0.5, 0.67, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0, 4.0, 6.0, 8.0, 12.0, 16.0, 24.0,
    32.0,
];
/// 认作「就是 100%」的误差(滚轮的连续倍率很难恰好回到 1.0)。
const ACTUAL_EPS: f32 = 1e-3;

/// 一次按住拖动的锚点。
#[derive(Clone, Copy, Debug)]
struct Drag {
    /// 按下时的鼠标位置(窗口坐标)。
    anchor: Point<Pixels>,
    /// 按下时的 [`ImageView::pan`]。
    origin: Point<f32>,
}

/// 看图页签的视图状态:倍率、位移、上一帧量到的视口。只有纯数据,事件与绘制在
/// `impl FileViewer` 那一半。
#[derive(Debug)]
pub(super) struct ImageView {
    /// 当前这张图的原始逻辑尺寸(还没取到图时 `None`)。
    natural: Option<Size<f32>>,
    /// 这张图此刻画得出来(最近一次取图成功;解码失败时为假,工具栏据此收起控件,
    /// 重新读盘那几帧「加载中」保持上一次的结论,控件不闪)。
    ready: bool,
    /// 显示尺寸 / 原始尺寸。
    zoom: f32,
    /// 图片中心相对视口中心的位移(逻辑像素)。
    pan: Point<f32>,
    /// 处于「适应窗口」:视口或图片尺寸变了要跟着重算倍率。手动缩放过就清掉。
    fitted: bool,
    /// 上一帧量到的内容区(窗口坐标)。
    viewport: Option<Bounds<Pixels>>,
    drag: Option<Drag>,
}

impl Default for ImageView {
    fn default() -> Self {
        Self {
            natural: None,
            ready: false,
            zoom: 1.0,
            pan: point(0.0, 0.0),
            fitted: false,
            viewport: None,
            drag: None,
        }
    }
}

impl ImageView {
    /// 本帧取到了图:第一次取到按原始尺寸居中;换了尺寸(磁盘上的图被改写)时,
    /// 「适应窗口」的重新适应,其余保持倍率、重夹位移。
    pub(super) fn sync_image(&mut self, natural: Size<f32>) {
        self.ready = true;
        let natural = size(natural.width.max(1.0), natural.height.max(1.0));
        if self.natural == Some(natural) {
            return;
        }
        let first = self.natural.is_none();
        self.natural = Some(natural);
        if first {
            self.zoom = 1.0;
            self.pan = point(0.0, 0.0);
            self.fitted = false;
            self.drag = None;
        } else if self.fitted {
            self.refit();
        } else {
            self.clamp();
        }
    }

    /// 本帧这张图画不出来(解码失败)。
    pub(super) fn mark_unavailable(&mut self) {
        self.ready = false;
        self.drag = None;
    }

    /// canvas 量到的内容区。返回画面是否因此要变(倍率或位移变了),调用方据此排下一帧。
    pub(super) fn set_viewport(&mut self, bounds: Bounds<Pixels>) -> bool {
        let before = (self.zoom, self.pan);
        let resized = self.viewport.is_none_or(|v| v.size != bounds.size);
        self.viewport = Some(bounds);
        if resized {
            if self.fitted {
                self.refit();
            } else {
                self.clamp();
            }
        }
        (self.zoom, self.pan) != before
    }

    pub(super) fn natural(&self) -> Option<Size<f32>> {
        self.natural
    }

    /// 工具栏要不要画缩放控件。
    pub(super) fn shows_controls(&self) -> bool {
        self.ready && self.natural.is_some()
    }

    pub(super) fn zoom(&self) -> f32 {
        self.zoom
    }

    pub(super) fn pan(&self) -> Point<f32> {
        self.pan
    }

    pub(super) fn is_fitted(&self) -> bool {
        self.fitted
    }

    /// 正是原始大小(且不是「恰好等于 1 的适应窗口」)。
    pub(super) fn is_actual(&self) -> bool {
        !self.fitted && (self.zoom - 1.0).abs() < ACTUAL_EPS
    }

    pub(super) fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub(super) fn display_size(&self) -> Option<Size<f32>> {
        self.natural
            .map(|n| size(n.width * self.zoom, n.height * self.zoom))
    }

    fn view_size(&self) -> Option<Size<f32>> {
        self.viewport
            .map(|b| size(f32::from(b.size.width), f32::from(b.size.height)))
    }

    /// 图有没有哪一轴比视口大(= 拖得动)。决定光标样式与按下是否起拖。
    pub(super) fn pannable(&self) -> bool {
        match (self.display_size(), self.view_size()) {
            (Some(d), Some(v)) => d.width > v.width + 0.5 || d.height > v.height + 0.5,
            _ => false,
        }
    }

    /// 「适应窗口」的倍率(不封顶:小图也放大到撑满)。视口还没量到时 `None`。
    fn fit_zoom(&self) -> Option<f32> {
        let natural = self.natural?;
        let view = self.view_size()?;
        Some(fit_zoom(
            natural,
            size(
                (view.width - 2.0 * FIT_PADDING).max(1.0),
                (view.height - 2.0 * FIT_PADDING).max(1.0),
            ),
        ))
    }

    fn zoom_bounds(&self) -> (f32, f32) {
        zoom_bounds(self.fit_zoom())
    }

    /// 还能不能往这个方向缩放(工具栏按钮置灰用)。
    pub(super) fn can_zoom(&self, zoom_in: bool) -> bool {
        let (lo, hi) = self.zoom_bounds();
        if zoom_in {
            self.zoom < hi * (1.0 - ACTUAL_EPS)
        } else {
            self.zoom > lo * (1.0 + ACTUAL_EPS)
        }
    }

    fn refit(&mut self) {
        if let Some(fit) = self.fit_zoom() {
            self.zoom = fit;
            self.pan = point(0.0, 0.0);
            self.fitted = true;
        }
    }

    fn clamp(&mut self) {
        if let (Some(display), Some(view)) = (self.display_size(), self.view_size()) {
            self.pan = clamp_pan(self.pan, display, view);
        }
    }

    /// `anchor`(窗口坐标)相对视口中心的位置;没给锚点或还没量到视口就是中心本身。
    fn anchor_offset(&self, anchor: Option<Point<Pixels>>) -> Point<f32> {
        match (anchor, self.viewport) {
            (Some(at), Some(view)) => point(
                f32::from(at.x - view.origin.x) - f32::from(view.size.width) / 2.0,
                f32::from(at.y - view.origin.y) - f32::from(view.size.height) / 2.0,
            ),
            _ => point(0.0, 0.0),
        }
    }

    /// 以 `anchor`(窗口坐标,`None` = 视口中心)为中心换到 `zoom` 倍。返回画面是否变了。
    pub(super) fn zoom_to(&mut self, zoom: f32, anchor: Option<Point<Pixels>>) -> bool {
        if self.natural.is_none() || !zoom.is_finite() {
            return false;
        }
        let (lo, hi) = self.zoom_bounds();
        let zoom = zoom.clamp(lo, hi);
        // 清「适应窗口」本身也算变化:工具栏的高亮要跟着灭
        let was_fitted = std::mem::replace(&mut self.fitted, false);
        if (zoom - self.zoom).abs() < f32::EPSILON {
            return was_fitted;
        }
        let at = self.anchor_offset(anchor);
        self.pan = zoom_about(at, self.pan, self.zoom, zoom);
        self.zoom = zoom;
        self.clamp();
        true
    }

    /// 工具栏 − / + 与键盘:跳到相邻档位([`step_zoom`]),围绕视口中心。
    pub(super) fn step(&mut self, zoom_in: bool) -> bool {
        self.zoom_to(step_zoom(self.zoom, zoom_in), None)
    }

    /// 回到原始大小(100%)。
    pub(super) fn actual_size(&mut self, anchor: Option<Point<Pixels>>) -> bool {
        self.zoom_to(1.0, anchor)
    }

    /// 适应窗口(图居中)。视口还没量到时什么也不做。
    pub(super) fn fit(&mut self) -> bool {
        let before = (self.zoom, self.pan, self.fitted);
        self.refit();
        (self.zoom, self.pan, self.fitted) != before
    }

    /// 双击:原始大小 → 适应窗口,其余(适应窗口 / 任意倍率)→ 原始大小。
    pub(super) fn toggle_actual_fit(&mut self, anchor: Option<Point<Pixels>>) -> bool {
        if self.is_actual() {
            self.fit()
        } else {
            self.actual_size(anchor)
        }
    }

    /// 平移 `delta`(逻辑像素,正方向 = 图往右下走,与滚动内容的方向一致)。
    pub(super) fn pan_by(&mut self, delta: Point<f32>) -> bool {
        let before = self.pan;
        self.pan = point(self.pan.x + delta.x, self.pan.y + delta.y);
        self.clamp();
        self.pan != before
    }

    /// 左键按下:拖得动才起拖。
    pub(super) fn begin_drag(&mut self, at: Point<Pixels>) -> bool {
        if !self.pannable() {
            return false;
        }
        self.drag = Some(Drag {
            anchor: at,
            origin: self.pan,
        });
        true
    }

    /// 拖动中鼠标移到 `at`。`pressed` 为假(在窗口外松开了左键,收不到 mouse_up)时就地收尾。
    pub(super) fn drag_to(&mut self, at: Point<Pixels>, pressed: bool) -> bool {
        let Some(drag) = self.drag else {
            return false;
        };
        if !pressed {
            return self.end_drag();
        }
        let before = self.pan;
        self.pan = point(
            drag.origin.x + f32::from(at.x - drag.anchor.x),
            drag.origin.y + f32::from(at.y - drag.anchor.y),
        );
        self.clamp();
        self.pan != before
    }

    pub(super) fn end_drag(&mut self) -> bool {
        self.drag.take().is_some()
    }
}

// ─── 纯函数(单测靶子) ─────────────────────────────────────────

/// 手动缩放的 `(下限, 上限)`:与「适应窗口」的倍率各取宽的那一边(见 [`MIN_ZOOM`])。
fn zoom_bounds(fit: Option<f32>) -> (f32, f32) {
    match fit {
        Some(fit) => (MIN_ZOOM.min(fit), MAX_ZOOM.max(fit)),
        None => (MIN_ZOOM, MAX_ZOOM),
    }
}

/// 下一档倍率:严格大于(放大)/ 小于(缩小)当前值的最近一档;档位之外按
/// [`ZOOM_STEP`] 乘除。不夹上下限 —— 调用方随后按 [`zoom_bounds`] 夹。
pub(crate) fn step_zoom(current: f32, zoom_in: bool) -> f32 {
    if zoom_in {
        ZOOM_LEVELS
            .iter()
            .copied()
            .find(|&z| z > current * (1.0 + ACTUAL_EPS))
            .unwrap_or(current * ZOOM_STEP)
    } else {
        ZOOM_LEVELS
            .iter()
            .rev()
            .copied()
            .find(|&z| z < current * (1.0 - ACTUAL_EPS))
            .unwrap_or(current / ZOOM_STEP)
    }
}

/// 单轴夹位移:图不比视口大 → 0(居中);比视口大 → 边缘不许离开视口。
fn clamp_pan_axis(pan: f32, image: f32, view: f32) -> f32 {
    if image <= view {
        0.0
    } else {
        let slack = (image - view) / 2.0;
        pan.clamp(-slack, slack)
    }
}

pub(super) fn clamp_pan(pan: Point<f32>, image: Size<f32>, view: Size<f32>) -> Point<f32> {
    point(
        clamp_pan_axis(pan.x, image.width, view.width),
        clamp_pan_axis(pan.y, image.height, view.height),
    )
}

/// 一次滚动该做什么。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum ScrollIntent {
    /// 乘上这个倍率因子,围绕光标。
    Zoom(f32),
    /// 平移这么多逻辑像素。
    Pan(Point<f32>),
    None,
}

/// 滚动 → 意图。`delta` 已折成像素(向上 / 向左为正);`precise` = 触控板 / 触屏这类
/// 连续设备;`zoom_modifier` = 按着 Ctrl / ⌘。
///
/// - 按着 Ctrl / ⌘:缩放(各种设备都是,与浏览器一致)
/// - 连续设备:平移(双指滑动就是在挪图,缩放交给捏合)
/// - 鼠标滚轮竖向:缩放(看图器惯例,与放大浮层同一手感);横向(Shift + 滚轮、横滚轮):平移
pub(super) fn scroll_intent(delta: Point<f32>, precise: bool, zoom_modifier: bool) -> ScrollIntent {
    if zoom_modifier {
        return if delta.y != 0.0 {
            ScrollIntent::Zoom(wheel_zoom_factor(delta.y))
        } else {
            ScrollIntent::None
        };
    }
    if precise {
        return if delta.x != 0.0 || delta.y != 0.0 {
            ScrollIntent::Pan(delta)
        } else {
            ScrollIntent::None
        };
    }
    if delta.y != 0.0 {
        ScrollIntent::Zoom(wheel_zoom_factor(delta.y))
    } else if delta.x != 0.0 {
        ScrollIntent::Pan(point(delta.x, 0.0))
    } else {
        ScrollIntent::None
    }
}

/// 看图页签认的按键。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ImageKey {
    ZoomIn,
    ZoomOut,
    ActualSize,
}

/// `+` / `=` 放大、`-` 缩小、`0` 原始大小;可以带 Ctrl / ⌘(浏览器肌肉记忆),也可以
/// 不带(看图页签里没有输入框)。带 Alt 的一律不认,留给别的绑定。Shift 不看:多数布局上
/// `+` 本来就要按 Shift。
pub(super) fn image_key_action(key: &str, mods: &Modifiers) -> Option<ImageKey> {
    if mods.alt || mods.function {
        return None;
    }
    match key {
        "=" | "+" | "plus" => Some(ImageKey::ZoomIn),
        "-" | "minus" => Some(ImageKey::ZoomOut),
        "0" => Some(ImageKey::ActualSize),
        _ => None,
    }
}

/// 工具栏上的百分比:10% 以下留一位小数(超大图适应窗口时会到这一段),其余取整。
pub(crate) fn format_zoom(zoom: f32) -> String {
    let percent = zoom * 100.0;
    if percent < 10.0 {
        format!("{percent:.1}%")
    } else {
        format!("{}%", percent.round() as i64)
    }
}

/// 这一帧要不要按像素格画、可见的是原图哪一片(见 [`super::image_pixels`])。`image`:
/// 原图像素尺寸;`display`:显示尺寸;`pan`、`view`:同 [`ImageView`](图在视口里 flex
/// 居中再挪 `pan`)。放大不到 [`PIXELATE_FROM`] 倍、或整张图都在视口外时 `None`。
pub(super) fn pixel_geom(
    image: (u32, u32),
    display: Size<f32>,
    pan: Point<f32>,
    view: Size<f32>,
    scale: f32,
) -> Option<FrameGeom> {
    if image.0 == 0 || image.1 == 0 {
        return None;
    }
    let k = display.width / image.0 as f32;
    if k.is_nan() || k < PIXELATE_FROM {
        return None;
    }
    let origin = point(
        (view.width - display.width) / 2.0 + pan.x,
        (view.height - display.height) / 2.0 + pan.y,
    );
    let visible = visible_src(image, k, origin, view)?;
    Some(FrameGeom {
        image,
        k,
        scale,
        visible,
        view,
    })
}

/// 工具栏上的原始尺寸「宽 × 高」。
pub(crate) fn format_dimensions(natural: Size<f32>) -> String {
    format!(
        "{} × {}",
        natural.width.round() as i64,
        natural.height.round() as i64
    )
}

// ─── 绘制与事件(`impl FileViewer` 的这一半) ─────────────────────

impl FileViewer {
    /// 看图页签的内容区:图按 [`ImageView`] 的倍率与位移画在内容区里。`pixelate`:这张图
    /// 能不能在放大后按像素格画(单帧位图;见 [`super::image_pixels`])。
    pub(super) fn render_image_view(
        &self,
        data: Arc<gpui::RenderImage>,
        natural: Size<f32>,
        pixelate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (display, pan, pannable, dragging, view_size) = {
            let mut view = self.image_view.borrow_mut();
            view.sync_image(natural);
            (
                view.display_size().unwrap_or(natural),
                view.pan(),
                view.pannable(),
                view.dragging(),
                view.view_size(),
            )
        };
        let src = data.size(0);
        let image_px = (src.width.0.max(0) as u32, src.height.0.max(0) as u32);
        let geom = pixelate
            .then_some(view_size)
            .flatten()
            .and_then(|view| pixel_geom(image_px, display, pan, view, window.scale_factor()));
        let tile = self.pixel_tile_for_frame(&data, geom, window, cx);
        // 图是 flex 居中的子元素,再按 pan 相对挪(模块注释「坐标模型」);有像素格贴图时
        // 换成同一个盒子里的 canvas 自己画(贴图 + 原图补边,见 `image_pixels::paint_with_tile`)
        let picture = match tile {
            None => img(data)
                .flex_none()
                .relative()
                .left(px(pan.x))
                .top(px(pan.y))
                .w(px(display.width))
                .h(px(display.height))
                .object_fit(gpui::ObjectFit::Fill)
                .into_any_element(),
            Some(draw) => div()
                .flex_none()
                .relative()
                .left(px(pan.x))
                .top(px(pan.y))
                .w(px(display.width))
                .h(px(display.height))
                .child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, (), window, _| {
                            paint_with_tile(bounds, &data, image_px, &draw, window);
                        },
                    )
                    .size_full(),
                )
                .into_any_element(),
        };
        div()
            .id("file-viewer-image")
            .size_full()
            .relative()
            .overflow_hidden()
            // 图是 flex 居中的子元素,再按 pan 相对挪 —— 比内容区大时两边对称溢出、
            // 被 overflow_hidden 裁掉(模块注释「坐标模型」)
            .flex()
            .items_center()
            .justify_center()
            .when(pannable && !dragging, |el| el.cursor_grab())
            .when(dragging, |el| el.cursor_grabbing())
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_image_mouse_down))
            .on_scroll(cx.listener(Self::on_image_scroll))
            .on_pinch(cx.listener(Self::on_image_pinch))
            .child(picture)
            .child(image_view_probe(cx.entity()))
            .into_any_element()
    }

    /// 解码失败那一帧:工具栏收起缩放控件、丢掉在途的拖动。
    pub(super) fn image_view_unavailable(&self) {
        self.image_view.borrow_mut().mark_unavailable();
    }

    fn on_image_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 点进图里就把键盘交给页签(+ / - / 0)
        self.focus.focus(window, cx);
        let view = self.image_view.get_mut();
        let changed = if event.click_count >= 2 {
            view.end_drag();
            view.toggle_actual_fit(Some(event.position))
        } else {
            view.begin_drag(event.position)
        };
        if changed {
            cx.notify();
        }
    }

    fn on_image_scroll(
        &mut self,
        event: &ScrollEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 内容区里没有别的可滚,吃掉免得往外冒
        cx.stop_propagation();
        // 竖向:滚轮(`Lines`)只用来缩放,按格折算(一格恒为一档,见 `zoom_scroll_px`);
        // 触控板(`Pixels`)两种口径相同。横向(Shift + 滚轮、横滚轮)仍按行折像素平移
        let delta = event.delta.pixel_delta(px(20.0));
        let intent = scroll_intent(
            point(f32::from(delta.x), zoom_scroll_px(&event.delta)),
            event.delta.precise(),
            event.modifiers.control || event.modifiers.platform,
        );
        let view = self.image_view.get_mut();
        let changed = match intent {
            ScrollIntent::Zoom(factor) => view.zoom_to(view.zoom() * factor, Some(event.position)),
            ScrollIntent::Pan(delta) => view.pan_by(delta),
            ScrollIntent::None => false,
        };
        if changed {
            cx.notify();
        }
    }

    fn on_image_pinch(&mut self, event: &PinchEvent, _window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let view = self.image_view.get_mut();
        if view.zoom_to(view.zoom() * (1.0 + event.delta), Some(event.position)) {
            cx.notify();
        }
    }

    /// 页签根上的按键监听转进来的:是看图页签认的键就处理掉并返回 `true`。
    pub(super) fn on_image_key(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) -> bool {
        if !self.renders_local_image() || !self.image_view.get_mut().shows_controls() {
            return false;
        }
        let Some(action) = image_key_action(&keystroke.key, &keystroke.modifiers) else {
            return false;
        };
        let view = self.image_view.get_mut();
        let changed = match action {
            ImageKey::ZoomIn => view.step(true),
            ImageKey::ZoomOut => view.step(false),
            ImageKey::ActualSize => view.actual_size(None),
        };
        if changed {
            cx.notify();
        }
        true
    }

    /// 工具栏右侧的缩放控件:原始尺寸 · − 百分比 + · 适应窗口 · 原始大小。
    /// 不是本地看图页签、或图还没画出来时 `None`。
    pub(super) fn render_image_controls(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.renders_local_image() {
            return None;
        }
        let view = self.image_view.borrow();
        if !view.shows_controls() {
            return None;
        }
        let natural = view.natural()?;
        let zoom = view.zoom();
        let (fitted, actual) = (view.is_fitted(), view.is_actual());
        let (can_out, can_in) = (view.can_zoom(false), view.can_zoom(true));
        drop(view);

        let step_button = |id: &'static str,
                           glyph: &'static str,
                           tip: &'static str,
                           zoom_in: bool,
                           enabled: bool| {
            div()
                .id(id)
                .flex()
                .items_center()
                .justify_center()
                .w(px(22.0))
                .h_full()
                .text_size(ui::font_px(12.0))
                .text_color(if enabled {
                    ui::text_muted()
                } else {
                    ui::with_alpha(ui::text_muted(), 0.4)
                })
                .tip(tip)
                .when(enabled, |el| {
                    el.cursor_pointer()
                        .hover(|el| el.bg(ui::border_subtle()).text_color(ui::text_primary()))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                            if this.image_view.get_mut().step(zoom_in) {
                                cx.notify();
                            }
                        }))
                })
                .child(glyph)
        };
        let stepper = div()
            .h(px(TOOLBAR_CONTROL_H))
            .flex()
            .items_stretch()
            .rounded(px(4.0))
            .border_1()
            .border_color(ui::border_default())
            .overflow_hidden()
            .child(step_button(
                "file-viewer-image-zoom-out",
                "−",
                t("fileViewer", "lightboxZoomOut"),
                false,
                can_out,
            ))
            .child(
                div()
                    .id("file-viewer-image-zoom")
                    .min_w(px(44.0))
                    .h_full()
                    .px(px(4.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_l_1()
                    .border_r_1()
                    .border_color(ui::border_subtle())
                    .text_size(ui::font_px(11.5))
                    .text_color(ui::text_secondary())
                    .tip(t("fileViewer", "imageViewHint"))
                    .child(format_zoom(zoom)),
            )
            .child(step_button(
                "file-viewer-image-zoom-in",
                "+",
                t("fileViewer", "lightboxZoomIn"),
                true,
                can_in,
            ));
        // 选中态与「目录」开关同一套:描边与字都染 accent
        let mode_button = |id: &'static str, label: &'static str, active: bool| {
            toolbar_outline_button(id, label).when(active, |el| {
                el.text_color(ui::accent()).border_color(ui::accent())
            })
        };
        Some(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(ui::font_px(11.5))
                        .text_color(ui::text_muted())
                        .child(format_dimensions(natural)),
                )
                .child(stepper)
                .child(
                    mode_button(
                        "file-viewer-image-fit",
                        t("fileViewer", "lightboxFit"),
                        fitted,
                    )
                    .on_click(cx.listener(
                        |this, _: &ClickEvent, _window, cx| {
                            if this.image_view.get_mut().fit() {
                                cx.notify();
                            }
                        },
                    )),
                )
                .child(
                    mode_button(
                        "file-viewer-image-actual",
                        t("fileViewer", "imageActualSize"),
                        actual,
                    )
                    .on_click(cx.listener(
                        |this, _: &ClickEvent, _window, cx| {
                            if this.image_view.get_mut().actual_size(None) {
                                cx.notify();
                            }
                        },
                    )),
                )
                .into_any_element(),
        )
    }
}

/// 只量不画的探针,铺满看图内容区:
///
/// - prepaint 里把内容区矩形交给 [`ImageView::set_viewport`],画面因此要变时排下一帧
///   重画(绘制阶段的 `notify` 不会再出一帧,见模块注释);
/// - 拖动中 paint 里挂窗口级的移动 / 松开监听 —— `on_mouse_move` / `on_mouse_up` 只在悬停
///   时触发,拖出内容区就收不到了(同 diff 拖选的 `drag_listener`)。捕获相处理,不怕途经的
///   元素停止冒泡;监听随帧清掉,不拖时不挂。
fn image_view_probe(viewer: Entity<FileViewer>) -> impl IntoElement {
    let measured = viewer.clone();
    canvas(
        move |bounds, window, cx| {
            let changed =
                measured.update(cx, |this, _| this.image_view.get_mut().set_viewport(bounds));
            if changed {
                let weak = measured.downgrade();
                window.on_next_frame(move |_, cx| {
                    let _ = weak.update(cx, |_, cx| cx.notify());
                });
            }
        },
        move |_, _, window, cx| {
            if !viewer.read(cx).image_view.borrow().dragging() {
                return;
            }
            let moved = viewer.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _window, cx| {
                if phase.capture() {
                    moved.update(cx, |this, cx| {
                        if this
                            .image_view
                            .get_mut()
                            .drag_to(event.position, event.dragging())
                        {
                            cx.notify();
                        }
                    });
                }
            });
            let released = viewer.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, _window, cx| {
                if phase.capture() && event.button == MouseButton::Left {
                    released.update(cx, |this, cx| {
                        if this.image_view.get_mut().end_drag() {
                            cx.notify();
                        }
                    });
                }
            });
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

#[cfg(test)]
#[path = "image_view_tests.rs"]
mod tests;
