//! 图片放大浮层(lightbox)。Markdown 预览里的普通图片与 Mermaid 图表按列宽缩到
//! 860px 以内,截图与大架构图缩进正文后小字容易看不清。点一下在整窗遮罩上放大查看:
//! 滚轮 / 触控板捏合缩放(以光标为中心)、按住拖动平移、双击在适应窗口与原始大小间切换、
//! Esc / 右上 × / 点遮罩空白关闭。
//!
//! # 层级
//!
//! 与 `date_picker.rs` 同一套:`deferred(priority 1)` → `anchored(0,0)` → 全窗口
//! 遮罩(`occlude`,把底下的悬停 / 滚动 / 点击全吃掉)。毛玻璃由根层那张共用快照
//! 承担(`main.rs` 按 overlay 栈里有没有本浮层决定抓不抓),遮罩自己只叠 black/50,
//! 与 Dialog 族 / 用量面板同一观感。宿主只要在自己的 render 里把实体 `child`
//! 出来即可 —— `deferred` 不吃祖先的 ContentMask,挂在虚拟化列表深处也不会被裁。
//!
//! # 缩放模型
//!
//! [`ImageLightbox::zoom`] 是「显示尺寸 / 图片原始逻辑尺寸」,[`ImageLightbox::offset`]
//! 是图片左上角在视口里的位置。图比视口小的那一轴永远居中(拖不动),比视口大
//! 的那一轴把偏移夹在「边缘不离开视口」之内 —— 拖到头就停,不会把图拖丢
//! ([`clamp_offset`])。缩放围绕光标:先算光标落在图上的哪一点,换倍率后让那一点
//! 仍在光标下,再夹一次偏移([`zoom_about`])。
//!
//! 位图复用预览那条路已经解码 / 栅格好的同一份(svg 与 mermaid 走 2× 栅格),**不为放大
//! 重新解码** —— 单帧位图放大到 ≥ 300% 时复用看图页签的最近邻像素格贴图
//! (`file_viewer::image_pixels`),小字与像素图不糊;svg / 动图沿用双线性采样。
//!
//! # 开合
//!
//! 遮罩压暗渐变;图片**不淡入**:从点开它的那一点(打开时的光标位置)放大到位,收起反向
//! 缩回那一点([`zoom_rect`])。工具栏从顶边滑进、提示行从底边滑进。宿主拿不到预览里那张
//! 图的原矩形(`ClickEvent` 不带元素 bounds),所以原点只能是点击点。宿主收到关闭事件就
//! drop 实体,退场没处播 —— 关闭那一刻先还焦点、摘覆盖物栈登记,再交给离场托管层
//! (`overlay_motion::linger`)画完,最后才发事件。退场中不接鼠标、不收键盘。

use std::sync::Arc;
use std::time::Instant;

use gpui::{
    AnyElement, App, Context, EventEmitter, FocusHandle, InteractiveElement, IntoElement,
    KeyDownEvent, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ParentElement, PinchEvent, Pixels, Point, Render, ScrollDelta, ScrollEvent, SharedString, Size,
    StatefulInteractiveElement, Styled, StyledImage as _, Window, anchored, canvas, deferred, div,
    img, point, prelude::FluentBuilder, px, size,
};
use mt_ui::motion::{OVERLAY_IN, OVERLAY_OUT};
use mt_ui::tooltip::TooltipExt as _;

use crate::file_viewer::{
    FrameGeom, PIXELATE_FROM, PixelTiles, format_dimensions, format_zoom, paint_with_tile,
    step_zoom, visible_src,
};
use crate::i18n::t;
use crate::overlay;
use crate::overlay_motion::{self, Presence};
use crate::ui;

/// 图片四周至少留这么多空(逻辑像素),「适应窗口」按扣掉它之后的视口算。
const MARGIN: f32 = 32.0;
/// 顶部工具栏占的高度(适应窗口时从视口里扣掉,免得图顶进按钮底下)。
const TOOLBAR_H: f32 = 44.0;
/// 底部提示行占的高度(同上)。
const HINT_H: f32 = 36.0;
/// 滚轮一格 / 按钮一下的倍率。1.25 三格约 2×,与浏览器 Ctrl+滚轮同一手感;
/// 1.1 太磨叽,1.5 一格就跳过头。看图页签(`file_viewer::image_view`)沿用同一档。
pub(crate) const ZOOM_STEP: f32 = 1.25;
/// 一格滚轮折算成多少像素:[`wheel_zoom_factor`] 吃到这么多正好一档 [`ZOOM_STEP`]。
/// 滚轮报的「行」先按平台的每格行数折回格数再乘它(见 [`zoom_scroll_px`])。
const WHEEL_NOTCH_PX: f32 = 60.0;
/// 首次打开的「适应窗口」最多放到原始尺寸的几倍:小图撑满整窗只是一团模糊的大字,
/// 2× 正好用尽 2× 栅格的像素;用户要更大可以自己滚。
const MAX_INITIAL_ZOOM: f32 = 2.0;
/// 手动缩放的绝对上下限(相对原始尺寸,与看图页签一致)。下限另与「适应窗口」取小 ——
/// 超大图的 fit 本身就可能低于 0.1。
const MIN_ZOOM: f32 = 0.1;
const MAX_ZOOM: f32 = 32.0;
/// 认作「就是 100%」的误差(滚轮的连续倍率很难恰好回到 1.0)。
const ACTUAL_EPS: f32 = 1e-3;
/// 按下到松开之间移动不超过这么多像素算「点了一下」(点遮罩空白关闭),超过算拖。
const CLICK_SLOP: f32 = 4.0;

pub enum ImageLightboxEvent {
    /// 用户关掉了浮层(Esc / × / 点遮罩)。宿主收到后 drop 实体即可。
    Dismissed,
    /// 画廊要切到第几张(←/→、工具栏 ‹ ›)。宿主取到那张图后调 [`ImageLightbox::replace_image`]。
    Navigate(usize),
    /// 「复制图片」完成(复制成 PNG)。
    Copied,
    /// 「下载」存好了。
    Saved(std::path::PathBuf),
    /// 复制 / 下载失败(原因)。
    ActionFailed(String),
}

/// 画廊位置(聊天图片查看器用;文件预览不开):第几张 / 共几张。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LightboxGallery {
    pub index: usize,
    pub count: usize,
}

/// 图片操作(复制成 PNG、下载)。`source` = 本地原文件(下载时原样拷贝;没有就把位图存成 PNG)。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LightboxActions {
    pub name: String,
    pub source: Option<std::path::PathBuf>,
}

/// 一次按住拖动的锚点。
#[derive(Clone, Copy, Debug)]
struct Drag {
    /// 按下时的鼠标位置(窗口坐标)。
    anchor: Point<Pixels>,
    /// 按下时的图片偏移。
    origin: Point<f32>,
    /// 按在遮罩空白上(不在图上)—— 松开时若没拖动就关闭。
    on_backdrop: bool,
    /// 已经拖出 [`CLICK_SLOP`] 之外。
    moved: bool,
}

pub struct ImageLightbox {
    /// 正在看的图；`None` = 这一张还在读 / 读不出来，中间画 [`Self::status`] 那行字
    /// （orca 画廊的 `Loading image…` / `Couldn't load {name}`、单图查看器的 `Preview unavailable`），
    /// 画廊照样能 ←/→ 翻走。
    image: Option<Arc<gpui::RenderImage>>,
    /// 没有图时画在中间的那行字。
    status: Option<SharedString>,
    /// 图片原始逻辑尺寸(svg 那条路已把 `SMOOTH_SVG_SCALE_FACTOR` 除回去,
    /// 与预览里 `image_display_width` 同一口径)。
    natural: Size<f32>,
    /// 放大到 ≥ 300% 时要不要按像素格画(单帧位图开启;svg / mermaid / 动图关闭)。
    pixelate: bool,
    /// 放大后的像素格贴图状态(实体释放时在 `on_release` 放纹理)。
    pixel_tiles: PixelTiles,
    /// 显示尺寸 / 原始尺寸。
    zoom: f32,
    /// 图片左上角在视口里的位置(逻辑像素)。
    offset: Point<f32>,
    /// 用户还没手动缩放过 —— 窗口尺寸变化时保持「适应窗口」;一旦缩放过,
    /// 尺寸变化只重夹偏移,不动倍率。
    fitted: bool,
    /// 上一帧的视口尺寸,变了要重算。
    viewport: Size<Pixels>,
    drag: Option<Drag>,
    /// 打开前的焦点,关闭时还回去(顺序纪律同 `menu.rs`:先还焦点再发事件)。
    prev_focus: Option<FocusHandle>,
    focus: FocusHandle,
    /// 开合(`OVERLAY_IN` / `OVERLAY_OUT`,浮层进出场豁免「减少动画」)。
    presence: Presence,
    /// 图片从这一点放大出来、收起时缩回这一点(打开时的光标位置,窗口坐标)。
    origin: Point<f32>,
    /// 已经关了、正在播退场(不接鼠标、不收键盘,由离场托管层画完)。
    closing: bool,
    /// 覆盖物栈里的登记还在不在(关闭那一刻就摘,drop 时只摘自己还没摘的那份)。
    registered: bool,
    gallery: Option<LightboxGallery>,
    actions: Option<LightboxActions>,
}

impl EventEmitter<ImageLightboxEvent> for ImageLightbox {}

impl ImageLightbox {
    /// `natural` 是图片的原始逻辑尺寸,`pixelate` 控制放大到 ≥ 300% 时是否按像素格画
    /// (单帧位图传 `true`,svg / mermaid / 动图传 `false`)。首帧按当前视口「适应窗口」
    /// (最多放到 [`MAX_INITIAL_ZOOM`] 倍)。
    ///
    /// ⚠️ 宿主换浮层时必须先把旧实体清掉再建新的(`self.lightbox = None;` 单独
    /// 一行),理由见 `DatePicker::new` 的注释:overlay 栈防叠开会把「先建后 drop」
    /// 的新登记挡掉,旧的 drop 时再把栈摘空。
    pub fn new(
        image: Arc<gpui::RenderImage>,
        natural: Size<f32>,
        pixelate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(Some(image), natural, pixelate, None, window, cx)
    }

    /// 还没有图可看（在读 / 读不出来）时先把浮层开起来，中间画 `status` 那行字；图到了由宿主
    /// [`Self::replace_image`] 换上。点了就有反应，不等读盘（orca 点缺图也是先开灯箱再画
    /// `Preview unavailable`）。
    pub fn placeholder(status: SharedString, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::build(None, size(1.0, 1.0), false, Some(status), window, cx)
    }

    fn build(
        image: Option<Arc<gpui::RenderImage>>,
        natural: Size<f32>,
        pixelate: bool,
        status: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        overlay::push(overlay::key(overlay::kind::IMAGE_LIGHTBOX));
        overlay::notify_changed(cx);
        let prev_focus = window.focused(cx);
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let viewport = window.viewport_size();
        let natural = size(natural.width.max(1.0), natural.height.max(1.0));
        // 宿主是在点击回调里建的:此刻的光标就是点图的那一点
        let at = window.mouse_position();
        let mut presence = Presence::hidden(OVERLAY_IN, OVERLAY_OUT);
        presence.show(Instant::now());
        // 实体被 drop 时把已上传到图集的像素格贴图一并放掉
        cx.on_release(|this: &mut Self, cx: &mut App| {
            if let Some(tile) = this.pixel_tiles.release_all() {
                cx.drop_image(tile, None);
            }
        })
        .detach();
        let mut this = Self {
            image,
            status,
            natural,
            pixelate,
            pixel_tiles: PixelTiles::default(),
            zoom: 1.0,
            offset: point(0.0, 0.0),
            fitted: true,
            viewport,
            drag: None,
            prev_focus,
            focus,
            presence,
            origin: point(f32::from(at.x), f32::from(at.y)),
            closing: false,
            registered: true,
            gallery: None,
            actions: None,
        };
        this.fit();
        this
    }

    /// 打开画廊翻页(←/→ 与工具栏 ‹ n / total ›)。只有一张时不显示。
    pub fn with_gallery(mut self, gallery: LightboxGallery) -> Self {
        self.gallery = (gallery.count > 1).then_some(gallery);
        self
    }

    /// 打开「复制图片」「下载」。
    pub fn with_actions(mut self, actions: LightboxActions) -> Self {
        self.actions = Some(actions);
        self
    }

    /// 画廊翻到另一张:换图、回到适应窗口。
    pub fn replace_image(
        &mut self,
        image: Arc<gpui::RenderImage>,
        natural: Size<f32>,
        pixelate: bool,
        index: usize,
        actions: Option<LightboxActions>,
        cx: &mut Context<Self>,
    ) {
        if let Some(tile) = self.pixel_tiles.release_all() {
            cx.drop_image(tile, None);
        }
        self.image = Some(image);
        self.status = None;
        self.natural = size(natural.width.max(1.0), natural.height.max(1.0));
        self.pixelate = pixelate;
        if let Some(g) = self.gallery.as_mut() {
            g.index = index.min(g.count.saturating_sub(1));
        }
        if actions.is_some() {
            self.actions = actions;
        }
        self.drag = None;
        self.fit();
        cx.notify();
    }

    /// 画廊翻到一张还没有图的（在读 / 读不出来）：撤掉上一张，中间画 `status`，翻页照常（orca
    /// 画廊翻到坏图显示「Couldn't load …」，← → 不卡在这里）。
    pub fn show_status(
        &mut self,
        status: SharedString,
        index: usize,
        actions: Option<LightboxActions>,
        cx: &mut Context<Self>,
    ) {
        if let Some(tile) = self.pixel_tiles.release_all() {
            cx.drop_image(tile, None);
        }
        self.image = None;
        self.status = Some(status);
        self.natural = size(1.0, 1.0);
        self.pixelate = false;
        if let Some(g) = self.gallery.as_mut() {
            g.index = index.min(g.count.saturating_sub(1));
        }
        if actions.is_some() {
            self.actions = actions;
        }
        self.drag = None;
        self.fit();
        cx.notify();
    }

    /// 中间那行字（没有图时）。
    #[cfg(test)]
    pub(crate) fn status_text(&self) -> Option<SharedString> {
        self.status.clone()
    }

    /// 有没有图在画。
    #[cfg(test)]
    pub(crate) fn has_image(&self) -> bool {
        self.image.is_some()
    }

    /// 画廊往前 / 往后一张(到头不绕回,同 orca)。
    fn navigate(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(g) = self.gallery else {
            return;
        };
        let target = if forward {
            (g.index + 1 < g.count).then_some(g.index + 1)
        } else {
            g.index.checked_sub(1)
        };
        if let Some(target) = target {
            cx.emit(ImageLightboxEvent::Navigate(target));
        }
    }

    /// 当前这张编码成 PNG(第一帧;gpui 的位图是 BGRA)。
    fn encode_png(&self) -> Result<Vec<u8>, String> {
        let image = self.image.as_ref().ok_or_else(|| "no image".to_string())?;
        let bytes = image.as_bytes(0).ok_or_else(|| "no frame".to_string())?;
        let dims = image.size(0);
        let (w, h) = (dims.width.0.max(0) as u32, dims.height.0.max(0) as u32);
        let mut rgba = bytes.to_vec();
        let (pixels, _) = rgba.as_chunks_mut::<4>();
        for px in pixels {
            px.swap(0, 2);
        }
        let buf = image::RgbaImage::from_raw(w, h, rgba).ok_or_else(|| "bad frame".to_string())?;
        let mut out = std::io::Cursor::new(Vec::new());
        buf.write_to(&mut out, image::ImageFormat::Png)
            .map_err(|e| e.to_string())?;
        Ok(out.into_inner())
    }

    /// 「复制图片」:复制成 PNG(orca「Copied as PNG」)。
    fn copy_image(&mut self, cx: &mut Context<Self>) {
        match self.encode_png() {
            Ok(png) => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_image(&gpui::Image::from_bytes(
                    gpui::ImageFormat::Png,
                    png,
                )));
                cx.emit(ImageLightboxEvent::Copied);
            }
            Err(err) => cx.emit(ImageLightboxEvent::ActionFailed(err)),
        }
    }

    /// 「下载」:选个位置存下来。本地原文件原样拷贝,其余存成 PNG。
    fn save_image(&mut self, cx: &mut Context<Self>) {
        let Some(actions) = self.actions.clone() else {
            return;
        };
        let suggested = match &actions.source {
            Some(src) => src
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| actions.name.clone()),
            None => {
                let stem = actions
                    .name
                    .rsplit_once('.')
                    .map_or(actions.name.as_str(), |(s, _)| s);
                format!("{}.png", if stem.is_empty() { "image" } else { stem })
            }
        };
        // 默认落在「下载」目录(没有就家目录);mt-app 不为这一处引 dirs
        let home = std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(std::path::PathBuf::from);
        let dir = home
            .as_ref()
            .map(|h| h.join("Downloads"))
            .filter(|d| d.is_dir())
            .or(home)
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        let png = if actions.source.is_none() {
            match self.encode_png() {
                Ok(png) => Some(png),
                Err(err) => {
                    cx.emit(ImageLightboxEvent::ActionFailed(err));
                    return;
                }
            }
        } else {
            None
        };
        let picked = cx.prompt_for_new_path(&dir, Some(&suggested));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(dest))) = picked.await else {
                return;
            };
            let result = match (&actions.source, png) {
                (Some(src), _) => std::fs::copy(src, &dest).map(|_| ()),
                (None, Some(png)) => std::fs::write(&dest, png),
                (None, None) => Ok(()),
            };
            let _ = this.update(cx, |_, cx| match result {
                Ok(()) => cx.emit(ImageLightboxEvent::Saved(dest)),
                Err(err) => cx.emit(ImageLightboxEvent::ActionFailed(err.to_string())),
            });
        })
        .detach();
    }

    /// 视口里留给图片的那块(扣掉四周留白与上下两条)。
    fn avail(&self) -> Size<f32> {
        let vw = f32::from(self.viewport.width);
        let vh = f32::from(self.viewport.height);
        size(
            (vw - 2.0 * MARGIN).max(1.0),
            (vh - TOOLBAR_H - HINT_H - 2.0 * MARGIN).max(1.0),
        )
    }

    fn view_size(&self) -> Size<f32> {
        size(
            f32::from(self.viewport.width),
            f32::from(self.viewport.height),
        )
    }

    /// 「适应窗口」的倍率(不封顶,给缩放下限用)。
    fn fit_zoom(&self) -> f32 {
        fit_zoom(self.natural, self.avail())
    }

    fn display_size(&self) -> Size<f32> {
        size(
            self.natural.width * self.zoom,
            self.natural.height * self.zoom,
        )
    }

    fn zoom_bounds(&self) -> (f32, f32) {
        zoom_bounds(self.fit_zoom())
    }

    fn is_actual(&self) -> bool {
        !self.fitted && (self.zoom - 1.0).abs() < ACTUAL_EPS
    }

    #[cfg(test)]
    pub(crate) fn current_zoom(&self) -> f32 {
        self.zoom
    }

    #[cfg(test)]
    pub(crate) fn is_fitted(&self) -> bool {
        self.fitted
    }

    #[cfg(test)]
    pub(crate) fn gallery_index(&self) -> Option<usize> {
        self.gallery.map(|g| g.index)
    }

    fn can_zoom(&self, zoom_in: bool) -> bool {
        let (lo, hi) = self.zoom_bounds();
        if zoom_in {
            self.zoom < hi * (1.0 - ACTUAL_EPS)
        } else {
            self.zoom > lo * (1.0 + ACTUAL_EPS)
        }
    }

    /// 回到「适应窗口」:倍率取 fit 与 [`MAX_INITIAL_ZOOM`] 的小者,图居中。
    fn fit(&mut self) {
        self.zoom = self.fit_zoom().min(MAX_INITIAL_ZOOM);
        self.fitted = true;
        self.offset = clamp_offset(point(0.0, 0.0), self.display_size(), self.view_size());
    }

    /// 以 `cursor`(窗口坐标)为中心换到 `zoom` 倍。
    fn zoom_to(&mut self, zoom: f32, cursor: Point<f32>, cx: &mut Context<Self>) {
        // 没有图（在读 / 读不出来）：没得缩放
        if !zoom.is_finite() || self.image.is_none() {
            return;
        }
        let (lo, hi) = self.zoom_bounds();
        let zoom = zoom.clamp(lo, hi);
        let was_fitted = std::mem::replace(&mut self.fitted, false);
        if (zoom - self.zoom).abs() < f32::EPSILON {
            if was_fitted {
                cx.notify();
            }
            return;
        }
        let offset = zoom_about(cursor, self.offset, self.zoom, zoom);
        self.zoom = zoom;
        self.offset = clamp_offset(offset, self.display_size(), self.view_size());
        cx.notify();
    }

    /// 工具栏 − / + 与键盘:跳到相邻档位(与看图页签同一档位表),围绕视口中心。
    fn step(&mut self, zoom_in: bool, cx: &mut Context<Self>) {
        self.zoom_to(step_zoom(self.zoom, zoom_in), self.view_center(), cx);
    }

    /// 回到原始大小(100%),围绕 `cursor`。
    fn actual_size(&mut self, cursor: Point<f32>, cx: &mut Context<Self>) {
        self.zoom_to(1.0, cursor, cx);
    }

    /// 双击图面:适应窗口时切到 100%(若适应窗口本身就是 ~100%,放大到 200%);
    /// 其余任意倍率回到适应窗口。
    fn toggle_fit_actual(&mut self, cursor: Point<f32>, cx: &mut Context<Self>) {
        match double_click_target_zoom(self.fitted, self.zoom) {
            Some(target) => self.zoom_to(target, cursor, cx),
            None => {
                self.fit();
                cx.notify();
            }
        }
    }

    /// 视口中心(工具栏 / 按钮触发的缩放围绕它)。
    fn view_center(&self) -> Point<f32> {
        let v = self.view_size();
        point(v.width / 2.0, v.height / 2.0)
    }

    /// 视口尺寸变了(拖窗口 / 最大化):没缩放过的保持适应,缩放过的只重夹偏移。
    fn sync_viewport(&mut self, viewport: Size<Pixels>) {
        if viewport == self.viewport {
            return;
        }
        self.viewport = viewport;
        if self.fitted {
            self.fit();
        } else {
            let (lo, hi) = self.zoom_bounds();
            self.zoom = self.zoom.clamp(lo, hi);
            self.offset = clamp_offset(self.offset, self.display_size(), self.view_size());
        }
    }

    fn image_bounds(&self) -> gpui::Bounds<f32> {
        gpui::Bounds {
            origin: self.offset,
            size: self.display_size(),
        }
    }

    /// 图有没有哪一轴比视口大(= 拖得动)。决定光标样式。
    fn pannable(&self) -> bool {
        if self.image.is_none() {
            return false;
        }
        let d = self.display_size();
        let v = self.view_size();
        d.width > v.width || d.height > v.height
    }

    fn restore_focus(&mut self, window: &mut Window, cx: &mut App) {
        if let Some(prev) = self.prev_focus.take() {
            window.focus(&prev, cx);
        }
    }

    /// 摘覆盖物栈登记(幂等)。根层按栈里有没有本浮层垫毛玻璃 —— 关闭那一刻摘,
    /// 玻璃就与这边的遮罩同步淡出。
    fn unregister(&mut self) {
        if std::mem::take(&mut self.registered) {
            overlay::pop(overlay::key(overlay::kind::IMAGE_LIGHTBOX));
        }
    }

    /// 关闭(Esc / × / 点遮罩):还焦点、摘登记、播退场,把实体交给离场托管层多活一个
    /// 退场时长,最后才发事件(宿主收到就 drop 自己那份)。
    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        self.closing = true;
        self.drag = None;
        self.restore_focus(window, cx);
        self.unregister();
        overlay::notify_changed(cx);
        let now = Instant::now();
        self.presence.hide(now);
        let remaining = self.presence.remaining_at(now);
        if !remaining.is_zero() {
            overlay_motion::linger(cx.entity().into(), remaining, cx);
        }
        cx.notify();
        cx.emit(ImageLightboxEvent::Dismissed);
    }

    // ─── 事件 ─────────────────────────────────────────────────

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        let Some(action) = lightbox_key_action(&ks.key, &ks.modifiers) else {
            return;
        };
        // 没开画廊时 ←/→ 照旧不归浮层管
        if matches!(action, LightboxKey::Prev | LightboxKey::Next) && self.gallery.is_none() {
            return;
        }
        cx.stop_propagation();
        match action {
            LightboxKey::Prev => self.navigate(false, cx),
            LightboxKey::Next => self.navigate(true, cx),
            LightboxKey::Dismiss => self.dismiss(window, cx),
            LightboxKey::ZoomIn => self.step(true, cx),
            LightboxKey::ZoomOut => self.step(false, cx),
            LightboxKey::Fit => {
                self.fit();
                cx.notify();
            }
            LightboxKey::ActualSize => self.actual_size(self.view_center(), cx),
        }
    }

    fn on_scroll_wheel(
        &mut self,
        event: &ScrollEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 遮罩盖住整窗,滚轮不能再漏给底下的文档
        cx.stop_propagation();
        let factor = wheel_zoom_factor(zoom_scroll_px(&event.delta));
        let cursor = point(f32::from(event.position.x), f32::from(event.position.y));
        self.zoom_to(self.zoom * factor, cursor, cx);
    }

    fn on_pinch(&mut self, event: &PinchEvent, _window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let cursor = point(f32::from(event.position.x), f32::from(event.position.y));
        self.zoom_to(self.zoom * (1.0 + event.delta), cursor, cx);
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let at = point(f32::from(event.position.x), f32::from(event.position.y));
        let on_image = self.image.is_some() && self.image_bounds().contains(&at);
        if event.click_count == 2 && on_image {
            // 双击在「适应窗口」与「原始大小(100%)」间切换;这一下不算拖动的开始
            self.drag = None;
            self.toggle_fit_actual(at, cx);
            return;
        }
        self.drag = Some(Drag {
            anchor: event.position,
            origin: self.offset,
            on_backdrop: !on_image,
            moved: false,
        });
        cx.notify();
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut drag) = self.drag else {
            return;
        };
        // 在窗口外松开的左键收不到 mouse_up,靠这一步收尾
        if event.pressed_button != Some(MouseButton::Left) {
            self.drag = None;
            cx.notify();
            return;
        }
        let dx = f32::from(event.position.x - drag.anchor.x);
        let dy = f32::from(event.position.y - drag.anchor.y);
        if !drag.moved && (dx.abs() > CLICK_SLOP || dy.abs() > CLICK_SLOP) {
            drag.moved = true;
        }
        if drag.moved {
            self.offset = clamp_offset(
                point(drag.origin.x + dx, drag.origin.y + dy),
                self.display_size(),
                self.view_size(),
            );
        }
        self.drag = Some(drag);
        cx.notify();
    }

    fn on_mouse_up(&mut self, _event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.take() else {
            return;
        };
        if drag.on_backdrop && !drag.moved {
            self.dismiss(window, cx);
            return;
        }
        cx.notify();
    }

    // ─── 绘制 ─────────────────────────────────────────────────

    /// 工具栏图标按钮:26×26 的圆角方块,悬停提亮。`on_click` 收 `cx.listener`。
    fn tool_button(
        id: &'static str,
        label: &'static str,
        tip: &'static str,
        enabled: bool,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            .debug_selector(move || id.to_string())
            .flex()
            .items_center()
            .justify_center()
            .w(px(26.0))
            .h(px(26.0))
            .rounded(px(4.0))
            .text_size(ui::font_px(15.0))
            .text_color(if enabled {
                ui::text_secondary()
            } else {
                ui::with_alpha(ui::text_muted(), 0.4)
            })
            .tip(tip)
            // 按下不冒泡到遮罩:否则一点按钮就顺手起了一次拖动 / 关闭
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when(enabled, |el| {
                el.cursor_pointer()
                    .hover(|el| el.bg(ui::border_subtle()).text_color(ui::text_primary()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        // 退场中不接点击(工具栏正往顶边外滑)
                        if this.closing {
                            return;
                        }
                        on_click(this, window, cx);
                    }))
            })
            .child(label)
            .into_any_element()
    }

    /// 工具栏文字模式按钮(适应窗口 / 原始大小):当前态染 accent。
    fn mode_button(
        id: &'static str,
        label: &'static str,
        active: bool,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            .debug_selector(move || id.to_string())
            .px(px(8.0))
            .h(px(26.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.0))
            .cursor_pointer()
            .text_size(ui::font_px(12.0))
            .text_color(if active {
                ui::accent()
            } else {
                ui::text_secondary()
            })
            .when(active, |el| el.bg(ui::accent_subtle()))
            .when(!active, |el| {
                el.hover(|el| el.bg(ui::border_subtle()).text_color(ui::text_primary()))
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                if this.closing {
                    return;
                }
                on_click(this, window, cx);
            }))
            .child(label)
            .into_any_element()
    }

    fn toolbar_divider() -> AnyElement {
        div()
            .w(px(1.0))
            .h(px(16.0))
            .mx(px(3.0))
            .bg(ui::border_default())
            .into_any_element()
    }

    /// 工具栏:原始尺寸 · − 百分比 + · 适应窗口 · 原始大小 · ×。
    /// `slide` = 往上收进顶边外的距离(开合动画,全开时 0)。
    fn render_toolbar(&self, slide: f32, cx: &mut Context<Self>) -> AnyElement {
        let percent = format_zoom(self.zoom);
        let dimensions = format_dimensions(self.natural);
        let (can_out, can_in) = (self.can_zoom(false), self.can_zoom(true));
        // 没有图（在读 / 读不出来）：只留画廊翻页与关闭
        let has_image = self.image.is_some();
        div()
            .absolute()
            .top(px(8.0 - slide))
            .right(px(12.0))
            .flex()
            .items_center()
            .gap(px(2.0))
            .p(px(4.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(ui::border_default())
            .bg(ui::bg_overlay())
            // 工具栏底板自己也截住鼠标事件:点到尺寸文字或按钮缝隙不误关浮层
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            // 画廊:‹ n / total ›(聊天图片查看器;文件预览没有)
            .when_some(self.gallery, |el, g| {
                el.child(Self::tool_button(
                    "lightbox-prev",
                    "‹",
                    t("fileViewer", "lightboxPrev"),
                    g.index > 0,
                    |this, _window, cx| this.navigate(false, cx),
                    cx,
                ))
                .child(
                    div()
                        .px(px(4.0))
                        .text_size(ui::font_px(12.0))
                        .text_color(ui::text_secondary())
                        .child(format!("{} / {}", g.index + 1, g.count)),
                )
                .child(Self::tool_button(
                    "lightbox-next",
                    "›",
                    t("fileViewer", "lightboxNext"),
                    g.index + 1 < g.count,
                    |this, _window, cx| this.navigate(true, cx),
                    cx,
                ))
                .child(Self::toolbar_divider())
            })
            .when(has_image, |el| {
                el.child(
                    div()
                        .px(px(6.0))
                        .text_size(ui::font_px(12.0))
                        .text_color(ui::text_muted())
                        .child(dimensions),
                )
                .child(Self::toolbar_divider())
                .child(Self::tool_button(
                    "lightbox-zoom-out",
                    "−",
                    t("fileViewer", "lightboxZoomOut"),
                    can_out,
                    |this, _window, cx| this.step(false, cx),
                    cx,
                ))
                .child(
                    div()
                        .id("lightbox-zoom-percent")
                        .min_w(px(48.0))
                        .px(px(4.0))
                        .h(px(26.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(ui::font_px(12.0))
                        .text_color(ui::text_secondary())
                        .child(percent),
                )
                .child(Self::tool_button(
                    "lightbox-zoom-in",
                    "+",
                    t("fileViewer", "lightboxZoomIn"),
                    can_in,
                    |this, _window, cx| this.step(true, cx),
                    cx,
                ))
                .child(Self::toolbar_divider())
                .child(Self::mode_button(
                    "lightbox-fit",
                    t("fileViewer", "lightboxFit"),
                    self.fitted,
                    |this, _window, cx| {
                        this.fit();
                        cx.notify();
                    },
                    cx,
                ))
                .child(Self::mode_button(
                    "lightbox-actual",
                    t("fileViewer", "imageActualSize"),
                    self.is_actual(),
                    |this, _window, cx| this.actual_size(this.view_center(), cx),
                    cx,
                ))
                .child(Self::toolbar_divider())
                // 图片操作:复制成 PNG、下载(聊天图片查看器)
                .when(self.actions.is_some(), |el| {
                    el.child(Self::mode_button(
                        "lightbox-copy",
                        t("fileViewer", "lightboxCopy"),
                        false,
                        |this, _window, cx| this.copy_image(cx),
                        cx,
                    ))
                    .child(Self::mode_button(
                        "lightbox-save",
                        t("fileViewer", "lightboxDownload"),
                        false,
                        |this, _window, cx| this.save_image(cx),
                        cx,
                    ))
                    .child(Self::toolbar_divider())
                })
            })
            .child(Self::tool_button(
                "lightbox-close",
                "×",
                t("fileViewer", "lightboxClose"),
                true,
                |this, window, cx| this.dismiss(window, cx),
                cx,
            ))
            .into_any_element()
    }

    /// 底部提示行。`slide` = 往下收进底边外的距离(开合动画,全开时 0)。
    fn render_hint(&self, slide: f32) -> AnyElement {
        div()
            .absolute()
            .bottom(px(10.0 - slide))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded(px(4.0))
                    .bg(ui::with_alpha(ui::bg_overlay(), 0.85))
                    .text_size(ui::font_px(11.5))
                    .text_color(ui::text_muted())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(t("fileViewer", "lightboxHint")),
            )
            .into_any_element()
    }
}

/// 实体被 drop(宿主关掉浮层 / 文档页签关掉)时摘掉登记 —— 关闭那一刻已经摘过
/// ([`ImageLightbox::dismiss`]),这里兜的是宿主不经关闭事件、直接丢弃实体那条路
/// (同 `DatePicker`)。
impl Drop for ImageLightbox {
    fn drop(&mut self) {
        self.unregister();
    }
}

impl Render for ImageLightbox {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let progress = self.presence.drive(window);
        if self.closing && !self.presence.mounted_at(Instant::now()) {
            // 退场播完了,等离场托管层把实体丢掉
            return div();
        }
        let interactive = !self.closing;
        self.sync_viewport(window.viewport_size());
        let viewport = self.viewport;
        let frame = zoom_rect(progress, self.origin, self.image_bounds());
        let dragging = interactive && self.drag.is_some_and(|d| d.moved);
        let pannable = interactive && self.pannable();
        // 工具栏 / 提示行跟着开合从顶边 / 底边滑进滑出(收进窗口外)
        let hidden = 1.0 - progress.clamp(0.0, 1.0);
        let toolbar = self.render_toolbar(hidden * (8.0 + TOOLBAR_H), cx);
        let hint = self.render_hint(hidden * (10.0 + HINT_H));

        let picture = match self.image.clone() {
            Some(image) => self.render_picture(image, frame, progress, interactive, window, cx),
            None => self.render_status(progress),
        };

        div().child(
            deferred(
                anchored().position(point(px(0.0), px(0.0))).child(
                    div()
                        .id("image-lightbox")
                        .debug_selector(|| "image-lightbox".into())
                        .w(viewport.width)
                        .h(viewport.height)
                        // 遮罩压暗随开合渐变(不是内容闪现);图片本身不淡入
                        .bg(gpui::hsla(0.0, 0.0, 0.0, 0.5 * progress))
                        // 退场中不拦:点哪儿都直接落到下面,也不再收键盘
                        .when(interactive, |el| {
                            el.track_focus(&self.focus)
                                .key_context("ImageLightbox")
                                .occlude()
                                .on_key_down(cx.listener(Self::on_key_down))
                                .on_scroll(cx.listener(Self::on_scroll_wheel))
                                .on_pinch(cx.listener(Self::on_pinch))
                                .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
                                .on_mouse_move(cx.listener(Self::on_mouse_move))
                                .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
                        })
                        .when(pannable && !dragging, |el| el.cursor_grab())
                        .when(dragging, |el| el.cursor_grabbing())
                        .child(picture)
                        .child(toolbar)
                        .when(self.image.is_some(), |el| el.child(hint)),
                ),
            )
            .with_priority(1),
        )
    }
}

impl ImageLightbox {
    /// 没有图时画在中间的一枚胶囊（orca 画廊的 `Loading image…` / `Couldn't load {name}`），随开合淡入。
    fn render_status(&self, progress: f32) -> AnyElement {
        let text = self.status.clone().unwrap_or_default();
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .opacity(progress.clamp(0.0, 1.0))
            .child(
                div()
                    .debug_selector(|| "image-lightbox-status".into())
                    .max_w(px(480.0))
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(ui::border_default())
                    .bg(ui::bg_overlay())
                    .text_size(ui::font_px(13.0))
                    .text_color(ui::text_primary())
                    // 点在胶囊上不算点遮罩空白（不关浮层）
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(text),
            )
            .into_any_element()
    }

    fn render_picture(
        &mut self,
        image: Arc<gpui::RenderImage>,
        frame: gpui::Bounds<f32>,
        progress: f32,
        interactive: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // 阴影随开合进度同步淡入淡出，避免图片缩到 0×0 一点时仍拖着满强度阴影
        let mut img_shadows = overlay_motion::chrome_style(|el| el.shadow_lg()).box_shadow;
        let shadow_alpha = progress.clamp(0.0, 1.0);
        for shadow in img_shadows.iter_mut() {
            shadow.color.a *= shadow_alpha;
        }

        let src = image.size(0);
        let image_px = (src.width.0.max(0) as u32, src.height.0.max(0) as u32);
        // 动画进行中沿用双线性 img;静止且倍率 ≥ 300% 时给单帧位图上最近邻像素格贴图
        let geom = (interactive && self.pixelate && progress >= 1.0)
            .then(|| {
                lightbox_pixel_geom(
                    image_px,
                    frame.size,
                    frame.origin,
                    self.view_size(),
                    window.scale_factor(),
                )
            })
            .flatten();
        let tile = self
            .pixel_tiles
            .sync_for_frame(&image, geom, window, cx, |this| &mut this.pixel_tiles);
        match tile {
            None => img(image.clone())
                // 挂上稳定 id 才会有 ImgState,多帧 GIF / WebP 动图在浮层里才会推进帧
                .id(("image-lightbox-img", image.id.0))
                .absolute()
                .left(px(frame.origin.x))
                .top(px(frame.origin.y))
                .w(px(frame.size.width))
                .h(px(frame.size.height))
                .rounded(px(6.0))
                .shadow(img_shadows)
                .object_fit(gpui::ObjectFit::Fill)
                .into_any_element(),
            Some(draw) => div()
                .absolute()
                .left(px(frame.origin.x))
                .top(px(frame.origin.y))
                .w(px(frame.size.width))
                .h(px(frame.size.height))
                .shadow(img_shadows)
                .child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, (), window, _| {
                            paint_with_tile(bounds, &image, image_px, &draw, window);
                        },
                    )
                    .size_full(),
                )
                .into_any_element(),
        }
    }
}

/// 开合进度 `progress` 下图片该画在哪:中心从 `origin` 那一点走到终矩形的中心,尺寸从 0
/// 等比长到终尺寸 —— 从点开它的地方放大到位。起点零尺寸,收起时缩回那一点就是没了,
/// 不留一块小图「啪」地消失。
fn zoom_rect(progress: f32, origin: Point<f32>, target: gpui::Bounds<f32>) -> gpui::Bounds<f32> {
    let p = progress.clamp(0.0, 1.0);
    if p >= 1.0 {
        return target;
    }
    let lerp = |from: f32, to: f32| from + (to - from) * p;
    let center_x = lerp(origin.x, target.origin.x + target.size.width / 2.0);
    let center_y = lerp(origin.y, target.origin.y + target.size.height / 2.0);
    let (width, height) = (target.size.width * p, target.size.height * p);
    gpui::Bounds {
        origin: point(center_x - width / 2.0, center_y - height / 2.0),
        size: size(width, height),
    }
}

// ─── 纯函数(单测靶子) ─────────────────────────────────────────
//
// `fit_zoom` / `zoom_about` / `wheel_zoom_factor` 与看图页签(`file_viewer::image_view`)
// 共用:那边的坐标原点换成了视口中心,公式不变。

/// 「适应窗口」倍率:宽高各自够放的最大倍率取小。不封顶 —— 封顶是
/// [`ImageLightbox::fit`] 的事,这里给缩放下限也要用原值。
pub(crate) fn fit_zoom(natural: Size<f32>, avail: Size<f32>) -> f32 {
    let w = natural.width.max(1.0);
    let h = natural.height.max(1.0);
    (avail.width / w)
        .min(avail.height / h)
        .max(f32::MIN_POSITIVE)
}

/// 手动缩放的 `(下限, 上限)`:下限取 [`MIN_ZOOM`] 与 fit 的小者(超大图的 fit 本身
/// 就可能低于 0.1,得让它缩得回去),上限取 [`MAX_ZOOM`] 与 fit 的大者。
fn zoom_bounds(fit: f32) -> (f32, f32) {
    (MIN_ZOOM.min(fit), MAX_ZOOM.max(fit))
}

/// 浮层里双击图面后的目标倍率:`Some(z)` = 缩放到 `z`;`None` = 回到「适应窗口」。
/// 处于适应窗口时切到 100%(原始大小);若适应窗口本身就已经是 ~100%,放大到 200%,
/// 保证双击总有反馈。
fn double_click_target_zoom(fitted: bool, zoom: f32) -> Option<f32> {
    if !fitted {
        return None;
    }
    Some(if (zoom - 1.0).abs() < ACTUAL_EPS {
        2.0
    } else {
        1.0
    })
}

/// 浮层认的按键。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LightboxKey {
    Prev,
    Next,
    Dismiss,
    ZoomIn,
    ZoomOut,
    Fit,
    ActualSize,
}

/// `Esc` 关闭;`+`/`=` 放大、`-` 缩小、`0` 适应窗口、`1` 原始大小(可带 Ctrl/⌘,带 Alt 不认)。
fn lightbox_key_action(key: &str, mods: &Modifiers) -> Option<LightboxKey> {
    if key == "escape" {
        return Some(LightboxKey::Dismiss);
    }
    if mods.alt || mods.function {
        return None;
    }
    match key {
        "=" | "+" | "plus" => Some(LightboxKey::ZoomIn),
        "-" | "minus" => Some(LightboxKey::ZoomOut),
        "0" => Some(LightboxKey::Fit),
        "1" => Some(LightboxKey::ActualSize),
        "left" => Some(LightboxKey::Prev),
        "right" => Some(LightboxKey::Next),
        _ => None,
    }
}

/// 浮层这一帧要不要按像素格画、可见的是原图哪一片(口径同 `image_view::pixel_geom`,
/// 只是这里 `origin` 本来就是图左上角相对视口左上角)。
fn lightbox_pixel_geom(
    image: (u32, u32),
    display: Size<f32>,
    origin: Point<f32>,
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
    let visible = visible_src(image, k, origin, view)?;
    Some(FrameGeom {
        image,
        k,
        scale,
        visible,
        view,
    })
}

/// 单轴夹偏移:图比视口小 → 居中(偏移唯一);比视口大 → 边缘不许离开视口。
fn clamp_axis(offset: f32, image: f32, view: f32) -> f32 {
    if image <= view {
        (view - image) / 2.0
    } else {
        offset.clamp(view - image, 0.0)
    }
}

fn clamp_offset(offset: Point<f32>, image: Size<f32>, view: Size<f32>) -> Point<f32> {
    point(
        clamp_axis(offset.x, image.width, view.width),
        clamp_axis(offset.y, image.height, view.height),
    )
}

/// 围绕 `cursor` 缩放后的新偏移:光标下的那个图上点缩放前后都在光标下。
/// 不夹 —— 调用方随后按新尺寸 [`clamp_offset`]。`cursor` 与 `offset` 只要在同一个
/// 坐标系里就成立(看图页签用的是「相对视口中心」)。
pub(crate) fn zoom_about(cursor: Point<f32>, offset: Point<f32>, from: f32, to: f32) -> Point<f32> {
    let ratio = to / from;
    point(
        cursor.x - (cursor.x - offset.x) * ratio,
        cursor.y - (cursor.y - offset.y) * ratio,
    )
}

/// 滚轮位移(像素,向上为正)→ 倍率因子:一格 [`ZOOM_STEP`],连续量按指数插值,
/// 触控板的细碎位移因此也是平滑的。
pub(crate) fn wheel_zoom_factor(dy_px: f32) -> f32 {
    ZOOM_STEP.powf(dy_px / WHEEL_NOTCH_PX)
}

/// 缩放用的竖向滚动量(像素口径,向上为正),喂给 [`wheel_zoom_factor`]。
///
/// 鼠标滚轮报的 `Lines` 是「格数 × 平台每格滚动行数」:Windows 跟用户设置走
/// (`SPI_GETWHEELSCROLLLINES`,默认 3,可改成 1~100 或「一次滚一屏」),Linux 固定 3,
/// macOS 普通滚轮约 1。直接按行折像素的话,同一格滚轮在不同机器上放大的倍数不一样
/// (每格 5 行时一格 ×1.45、跳过档位),所以先折回格数:一格恒为一档。触控板这类连续
/// 设备报 `Pixels`,原样用。
pub(crate) fn zoom_scroll_px(delta: &ScrollDelta) -> f32 {
    match delta {
        ScrollDelta::Pixels(p) => f32::from(p.y),
        ScrollDelta::Lines(l) => lines_to_zoom_px(l.y, wheel_lines_per_notch()),
    }
}

/// `lines` 行滚动 → 缩放像素量:按每格 `per_notch` 行折回格数(见 [`zoom_scroll_px`])。
fn lines_to_zoom_px(lines: f32, per_notch: f32) -> f32 {
    lines / per_notch.max(1.0) * WHEEL_NOTCH_PX
}

/// 平台层报一格滚轮时给多少「行」(gpui-fast 各平台后端的口径)。
fn wheel_lines_per_notch() -> f32 {
    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::{
            SPI_GETWHEELSCROLLLINES, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
        };

        // gpui-fast-windows 按同一个系统值乘(`events.rs` 的 `handle_mouse_wheel_msg`):
        // 「一次滚一屏」是 WHEEL_PAGESCROLL = u32::MAX,两边同样乘除,照样约掉。设成 0 时
        // 平台层报 0 行、根本不缩放,返回什么都一样,只防除零
        let mut lines: u32 = 3;
        let ok = unsafe {
            SystemParametersInfoW(
                SPI_GETWHEELSCROLLLINES,
                0,
                Some(&mut lines as *mut u32 as *mut core::ffi::c_void),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
        };
        if ok.is_err() || lines == 0 {
            3.0
        } else {
            lines as f32
        }
    }
    // AppKit 普通滚轮的 `scrollingDeltaY` 每格约 1 行(快速连滚有加速)
    #[cfg(target_os = "macos")]
    {
        1.0
    }
    // gpui-fast-linux 的 X11 / Wayland 都按 `SCROLL_LINES = 3` 乘
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        3.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    /// 开合:起点是点击点上的零尺寸,终点严丝合缝落在终矩形上;全程等比(宽高比不变)。
    #[test]
    fn 从点击处放大到位() {
        let target = gpui::Bounds {
            origin: point(100.0, 50.0),
            size: size(400.0, 200.0),
        };
        let click = point(30.0, 600.0);
        let start = zoom_rect(0.0, click, target);
        assert_eq!(start.size, size(0.0, 0.0));
        assert!(close(start.origin.x, click.x) && close(start.origin.y, click.y));
        assert_eq!(zoom_rect(1.0, click, target), target);
        assert_eq!(zoom_rect(2.0, click, target), target, "越界钳住");
        let mid = zoom_rect(0.5, click, target);
        assert!(close(mid.size.width / mid.size.height, 2.0), "宽高比不变");
        let center = point(
            mid.origin.x + mid.size.width / 2.0,
            mid.origin.y + mid.size.height / 2.0,
        );
        assert!(close(center.x, (30.0 + 300.0) / 2.0) && close(center.y, (600.0 + 150.0) / 2.0));
    }

    #[test]
    fn 适应窗口按宽高各自够放取小() {
        // 宽是瓶颈
        assert!(close(
            fit_zoom(size(1000.0, 200.0), size(500.0, 500.0)),
            0.5
        ));
        // 高是瓶颈
        assert!(close(
            fit_zoom(size(200.0, 1000.0), size(500.0, 500.0)),
            0.5
        ));
        // 小图能放大
        assert!(close(fit_zoom(size(100.0, 100.0), size(500.0, 300.0)), 3.0));
        // 零尺寸不除零
        assert!(fit_zoom(size(0.0, 0.0), size(500.0, 300.0)).is_finite());
    }

    #[test]
    fn 缩放上下限随适应倍率放宽() {
        assert_eq!(zoom_bounds(1.0), (MIN_ZOOM, MAX_ZOOM));
        // 超大图:fit 低于下限,下限跟着放低,否则缩不回适应
        assert_eq!(zoom_bounds(0.05), (0.05, MAX_ZOOM));
        // 极小图:fit 高于上限,上限跟着放高
        assert_eq!(zoom_bounds(40.0), (MIN_ZOOM, 40.0));
    }

    #[test]
    fn 双击在适应窗口与原始大小间切换() {
        // 大图适应窗口(65%) → 双击到 100%
        assert_eq!(double_click_target_zoom(true, 0.65), Some(1.0));
        // 适应窗口刚好 100% → 双击放大到 200%,不至于毫无反应
        assert_eq!(double_click_target_zoom(true, 1.0), Some(2.0));
        // 手动缩放或 100% 态 → 双击回到适应窗口
        assert_eq!(double_click_target_zoom(false, 1.0), None);
        assert_eq!(double_click_target_zoom(false, 2.5), None);
    }

    #[test]
    fn 浮层快捷键_带_ctrl_照认_带_alt_让路() {
        let plain = Modifiers::default();
        let ctrl = Modifiers {
            control: true,
            ..Default::default()
        };
        let alt = Modifiers {
            alt: true,
            ..Default::default()
        };
        assert_eq!(
            lightbox_key_action("escape", &plain),
            Some(LightboxKey::Dismiss)
        );
        assert_eq!(lightbox_key_action("+", &plain), Some(LightboxKey::ZoomIn));
        assert_eq!(lightbox_key_action("=", &ctrl), Some(LightboxKey::ZoomIn));
        assert_eq!(lightbox_key_action("-", &ctrl), Some(LightboxKey::ZoomOut));
        assert_eq!(lightbox_key_action("0", &plain), Some(LightboxKey::Fit));
        assert_eq!(
            lightbox_key_action("1", &ctrl),
            Some(LightboxKey::ActualSize)
        );
        assert_eq!(lightbox_key_action("+", &alt), None);
        assert_eq!(lightbox_key_action("1", &alt), None);
        // 画廊翻页(没开画廊时 `navigate` 什么都不做)
        assert_eq!(lightbox_key_action("left", &plain), Some(LightboxKey::Prev));
        assert_eq!(
            lightbox_key_action("right", &plain),
            Some(LightboxKey::Next)
        );
    }

    #[test]
    fn 浮层像素格几何_三倍起启用() {
        assert!(
            lightbox_pixel_geom(
                (100, 100),
                size(299.0, 299.0),
                point(0.0, 0.0),
                size(800.0, 600.0),
                1.0
            )
            .is_none()
        );
        let geom = lightbox_pixel_geom(
            (100, 100),
            size(400.0, 400.0),
            point(-40.0, -20.0),
            size(200.0, 100.0),
            1.5,
        )
        .expect("4 倍应启用像素格");
        assert!(close(geom.k, 4.0));
        assert!(close(geom.scale, 1.5));
        assert_eq!(geom.visible, [10.0, 5.0, 60.0, 30.0]);
    }

    #[test]
    fn 图比视口小时居中且拖不动() {
        let out = clamp_offset(point(-999.0, 999.0), size(200.0, 100.0), size(800.0, 600.0));
        assert!(close(out.x, 300.0) && close(out.y, 250.0));
    }

    #[test]
    fn 图比视口大时边缘不离开视口() {
        let img = size(2000.0, 1500.0);
        let view = size(800.0, 600.0);
        // 往右下拖过头 → 左上角贴 0
        let out = clamp_offset(point(50.0, 30.0), img, view);
        assert!(close(out.x, 0.0) && close(out.y, 0.0));
        // 往左上拖过头 → 右下角贴视口右下
        let out = clamp_offset(point(-5000.0, -5000.0), img, view);
        assert!(close(out.x, -1200.0) && close(out.y, -900.0));
        // 中间的值原样保留
        let out = clamp_offset(point(-300.0, -200.0), img, view);
        assert!(close(out.x, -300.0) && close(out.y, -200.0));
    }

    #[test]
    fn 围绕光标缩放光标下的图点不动() {
        let offset = point(-100.0, -50.0);
        let cursor = point(300.0, 200.0);
        let (from, to) = (1.0, 2.0);
        // 缩放前光标落在图上的点
        let on_image = point((cursor.x - offset.x) / from, (cursor.y - offset.y) / from);
        let new_offset = zoom_about(cursor, offset, from, to);
        // 缩放后同一图点的屏幕位置仍是光标
        let screen = point(
            new_offset.x + on_image.x * to,
            new_offset.y + on_image.y * to,
        );
        assert!(close(screen.x, cursor.x) && close(screen.y, cursor.y));
    }

    #[test]
    fn 滚轮一格正好一档且方向对() {
        assert!(close(wheel_zoom_factor(WHEEL_NOTCH_PX), ZOOM_STEP));
        assert!(close(wheel_zoom_factor(-WHEEL_NOTCH_PX), 1.0 / ZOOM_STEP));
        assert!(close(wheel_zoom_factor(0.0), 1.0));
        // 半格是开方,连续量平滑
        assert!(close(
            wheel_zoom_factor(WHEEL_NOTCH_PX / 2.0),
            ZOOM_STEP.sqrt()
        ));
    }

    /// 一格滚轮恒为一档,与系统「每格滚几行」无关(用户机器设 5 行时原先一格 ×1.45)。
    #[test]
    fn 滚轮一格一档不随每格行数变() {
        for per_notch in [1.0, 3.0, 5.0, 10.0, 100.0] {
            let one = lines_to_zoom_px(per_notch, per_notch);
            assert!(
                close(wheel_zoom_factor(one), ZOOM_STEP),
                "每格 {per_notch} 行"
            );
            let back = lines_to_zoom_px(-2.0 * per_notch, per_notch);
            assert!(close(
                wheel_zoom_factor(back),
                1.0 / (ZOOM_STEP * ZOOM_STEP)
            ));
        }
        // 「一次滚一屏」(WHEEL_PAGESCROLL = u32::MAX):平台层同样乘过,照样约掉
        let page = u32::MAX as f32;
        assert!(close(
            wheel_zoom_factor(lines_to_zoom_px(page, page)),
            ZOOM_STEP
        ));
        // 系统值异常(0)时不除零
        assert!(lines_to_zoom_px(0.0, 0.0).is_finite());
    }

    /// 触控板(`Pixels`)原样用,不按格折。
    #[test]
    fn 触控板像素量不折算() {
        let delta = ScrollDelta::Pixels(point(px(0.0), px(30.0)));
        assert!(close(zoom_scroll_px(&delta), 30.0));
    }
}
