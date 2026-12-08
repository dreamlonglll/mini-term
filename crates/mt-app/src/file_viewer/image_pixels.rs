//! 放大后「按像素格画」(最近邻),由看图页签(`image_view`)与图片放大浮层
//! (`crate::image_lightbox`)共用。
//!
//! gpui 画图一律走渲染器里那个全局线性采样器(gpui-fast-windows `directx_renderer.rs`
//! 建的是 `D3D11_FILTER_MIN_MAG_MIP_LINEAR`,wgpu / Metal 后端同理),没有按图切换最近邻的
//! 口子 —— 放大几倍之后像素图、图标、截图里的小字都被双线性糊成一片(1px 黑白棋盘到 200%
//! 对比只剩 96 / 159,3200% 几乎全是中间灰)。
//!
//! 做法:原图一个像素放大到 ≥ [`PIXELATE_FROM`] 个逻辑像素时,在后台把**可见那一片**
//! (外加一圈余量)按最近邻放大成「设备像素 1:1」的位图(贴图),画在原图那块的位置上,
//! GPU 不再插值。
//!
//! - **只做可见区域**:贴图大小跟视口走(约视口 × 1.5²),与原图多大无关;超过
//!   [`MAX_TILE_PIXELS`] 就不做,退回双线性。
//! - **何时重做**:贴图在原图坐标里固定、随图一起平移,只有可见区域露出贴图之外、或倍率 /
//!   窗口缩放比变了才重做;停手 [`SETTLE`] 后才在后台生成、做好了下一帧换上 —— 滚轮连续
//!   缩放、拖动途中不在主线程上反复生成大位图。等新贴图的那几帧,倍率变了的旧贴图按新
//!   倍率拉伸着画(仍比双线性的原图清楚,不会每缩放一下先糊一下);图本身换了(磁盘上
//!   改写)旧贴图直接作废。
//! - **贴图之外**(拖过了余量、新贴图还没做好)用原图补画,按贴图矩形挖开(content mask
//!   切四条边带,见 [`bands_around`]),不叠在贴图底下 —— 半透明像素叠两层会变深。
//! - **只管单帧位图**:svg 是 2× 栅格(放大该重新栅格化,不是放大像素),动图要逐帧,都不做。
//! - **纹理**:gpui 的图集不会自己放。换下来的贴图在下一次绘制时 `drop_image`(带当前窗口),
//!   页签关闭时在 `on_release` 里放;后台做好却没画过的(被更新的要求顶掉)还没进图集,
//!   直接丢。
//!
//! 门槛与 VS Code 图片预览的 `PIXELATION_THRESHOLD` 同为 3:再小的放大用双线性更顺眼
//! (照片、斜线不起锯齿),再大像素格本身就是要看的东西。

use std::sync::Arc;
use std::time::Duration;

use gpui::{
    App, Bounds, ContentMask, Context, Corners, ImageId, Pixels, Point, RenderImage, Size, Task,
    Window, point, px, size,
};

use super::FileViewer;

/// 原图一个像素占到这么多逻辑像素才按像素格画(见模块注释)。
pub(crate) const PIXELATE_FROM: f32 = 3.0;
/// 贴图在可见区域四周多做的余量,按视口宽 / 高的比例。
const MARGIN: f32 = 0.25;
/// 贴图像素上限(BGRA 64 MB)。正常只有视口的 1.5² 倍,远到不了;防视口异常大。
const MAX_TILE_PIXELS: u64 = 16 * 1024 * 1024;
/// 停手这么久才在后台做贴图。
const SETTLE: Duration = Duration::from_millis(90);

// ─── 纯函数(单测靶子) ─────────────────────────────────────────

/// 原图上一块整像素区域 `[x0, x1) × [y0, y1)`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SrcRect {
    pub(super) x0: u32,
    pub(super) y0: u32,
    pub(super) x1: u32,
    pub(super) y1: u32,
}

/// 一张贴图怎么做:原图的 `src` 那块放大成 `dst`(设备像素)。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct TilePlan {
    pub(super) src: SrcRect,
    pub(super) dst: (u32, u32),
    /// 原图一个像素占几个设备像素(= 显示倍率 × 窗口缩放比)。一变旧贴图就不能用了
    pub(super) cell: f32,
}

/// 这一帧画面上图的几何:决定要不要、要哪一片贴图。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FrameGeom {
    /// 原图像素尺寸
    pub(crate) image: (u32, u32),
    /// 原图一个像素占几个逻辑像素
    pub(crate) k: f32,
    /// 窗口缩放比
    pub(crate) scale: f32,
    /// 可见区域在原图里的范围(原图像素,浮点):`[x0, y0, x1, y1]`
    pub(crate) visible: [f32; 4],
    /// 视口尺寸(逻辑像素)
    pub(crate) view: Size<f32>,
}

/// 可见的那一片在原图里的范围(原图像素)。`origin`:图左上角相对视口左上角(逻辑像素)。
/// 整张都在视口外时 `None`。
pub(crate) fn visible_src(
    image: (u32, u32),
    k: f32,
    origin: Point<f32>,
    view: Size<f32>,
) -> Option<[f32; 4]> {
    if !(k.is_finite() && k > 0.0) {
        return None;
    }
    let x0 = (-origin.x / k).max(0.0);
    let y0 = (-origin.y / k).max(0.0);
    let x1 = ((view.width - origin.x) / k).min(image.0 as f32);
    let y1 = ((view.height - origin.y) / k).min(image.1 as f32);
    (x1 > x0 && y1 > y0).then_some([x0, y0, x1, y1])
}

/// 为这一帧规划贴图:可见区域外扩 [`MARGIN`],夹在图内,按 `cell` 放大;太大就不带余量
/// 再试一次,还大就不做(`None`)。
pub(super) fn plan_tile(geom: &FrameGeom) -> Option<TilePlan> {
    let cell = geom.k * geom.scale;
    if !(cell.is_finite() && cell > 0.0) {
        return None;
    }
    let margin = [
        geom.view.width * MARGIN / geom.k,
        geom.view.height * MARGIN / geom.k,
    ];
    let [vx0, vy0, vx1, vy1] = geom.visible;
    for m in [1.0, 0.0] {
        // `as u32` 对负数 / NaN 饱和到 0
        let src = SrcRect {
            x0: (vx0 - margin[0] * m).floor() as u32,
            y0: (vy0 - margin[1] * m).floor() as u32,
            x1: ((vx1 + margin[0] * m).ceil() as u32).min(geom.image.0),
            y1: ((vy1 + margin[1] * m).ceil() as u32).min(geom.image.1),
        };
        if src.x1 <= src.x0 || src.y1 <= src.y0 {
            return None;
        }
        let dst = (
            ((src.x1 - src.x0) as f32 * cell).round().max(1.0) as u32,
            ((src.y1 - src.y0) as f32 * cell).round().max(1.0) as u32,
        );
        if u64::from(dst.0) * u64::from(dst.1) <= MAX_TILE_PIXELS {
            return Some(TilePlan { src, dst, cell });
        }
    }
    None
}

/// 两个 `cell` 算不算同一个倍率(同一次计算得出的是同一个数,只防浮点抖动)。
fn same_cell(a: f32, b: f32) -> bool {
    (a - b).abs() <= a.abs().max(b.abs()) * 1e-4
}

/// 现有贴图在这一帧还够不够用:同一倍率,且盖住了整个可见区域。
pub(super) fn covers(plan: &TilePlan, cell: f32, visible: [f32; 4]) -> bool {
    const EPS: f32 = 1e-3;
    same_cell(plan.cell, cell)
        && plan.src.x0 as f32 <= visible[0] + EPS
        && plan.src.y0 as f32 <= visible[1] + EPS
        && plan.src.x1 as f32 >= visible[2] - EPS
        && plan.src.y1 as f32 >= visible[3] - EPS
}

/// 目标第 `t` 个像素(共 `dst` 个)取源的第几个(共 `src` 个):`⌊(t + ½) · src / dst⌋`。
/// 各格宽相差至多一个设备像素,与浏览器 `image-rendering: pixelated` 同一口径。
pub(super) fn nearest(t: usize, src: usize, dst: usize) -> usize {
    (((2 * t + 1) * src) / (2 * dst)).min(src - 1)
}

/// 按最近邻把原图(BGRA,`width` 像素宽,行紧排)的 `plan.src` 那块放大成 `plan.dst`。
/// 字节原样拷,不做通道解释。原图字节不够(尺寸对不上)时 `None`。
pub(super) fn upscale(pixels: &[u8], width: u32, plan: &TilePlan) -> Option<Vec<u8>> {
    let SrcRect { x0, y0, x1, y1 } = plan.src;
    if x1 > width || x1 <= x0 || y1 <= y0 || plan.dst.0 == 0 || plan.dst.1 == 0 {
        return None;
    }
    let stride = width as usize * 4;
    if pixels.len() < stride * y1 as usize {
        return None;
    }
    let (dw, dh) = (plan.dst.0 as usize, plan.dst.1 as usize);
    let (sw, sh) = ((x1 - x0) as usize, (y1 - y0) as usize);
    let cols: Vec<usize> = (0..dw)
        .map(|t| (x0 as usize + nearest(t, sw, dw)) * 4)
        .collect();
    let row_bytes = dw * 4;
    let mut out = vec![0u8; row_bytes * dh];
    // 同一源行连着放大成好几行:做好一行,后面几行整行拷
    let mut last: Option<(usize, usize)> = None;
    for ty in 0..dh {
        let sy = y0 as usize + nearest(ty, sh, dh);
        let at = ty * row_bytes;
        if let Some((prev, from)) = last
            && prev == sy
        {
            out.copy_within(from..from + row_bytes, at);
            continue;
        }
        let src_row = &pixels[sy * stride..(sy + 1) * stride];
        let (row_px, _) = out[at..at + row_bytes].as_chunks_mut::<4>();
        for (px, &col) in row_px.iter_mut().zip(&cols) {
            px.copy_from_slice(&src_row[col..col + 4]);
        }
        last = Some((sy, at));
    }
    Some(out)
}

/// `outer` 挖掉 `inner` 之后剩下的边带(上、下、左、右,空的不要)。
pub(super) fn bands_around(outer: Bounds<Pixels>, inner: Bounds<Pixels>) -> Vec<Bounds<Pixels>> {
    let (ol, ot, or, ob) = (
        outer.origin.x,
        outer.origin.y,
        outer.origin.x + outer.size.width,
        outer.origin.y + outer.size.height,
    );
    let il = inner.origin.x.clamp(ol, or);
    let it = inner.origin.y.clamp(ot, ob);
    let ir = (inner.origin.x + inner.size.width).clamp(ol, or);
    let ib = (inner.origin.y + inner.size.height).clamp(ot, ob);
    [
        (ol, ot, or, it),
        (ol, ib, or, ob),
        (ol, it, il, ib),
        (ir, it, or, ib),
    ]
    .into_iter()
    .filter(|&(l, t, r, b)| r > l && b > t)
    .map(|(l, t, r, b)| Bounds::new(point(l, t), size(r - l, b - t)))
    .collect()
}

/// 后台:按计划做出贴图。
fn build_tile(data: &RenderImage, plan: &TilePlan) -> Option<Arc<RenderImage>> {
    let width = u32::try_from(data.size(0).width.0).ok()?;
    let bytes = upscale(data.as_bytes(0)?, width, plan)?;
    // RenderImage 的帧就是 BGRA 字节(同 `frost.rs`):`RgbaImage` 在这里只是字节容器
    let image = image::RgbaImage::from_raw(plan.dst.0, plan.dst.1, bytes)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(image)])))
}

// ─── 状态 ─────────────────────────────────────────────────────

struct Tile {
    image: ImageId,
    plan: TilePlan,
    data: Arc<RenderImage>,
}

/// 放大后的像素格贴图(见模块注释)。看图页签挂在 [`FileViewer`] 上(`RefCell`,render 只拿得到
/// `&self`),图片放大浮层直接挂在 `ImageLightbox` 上。
#[derive(Default)]
pub(crate) struct PixelTiles {
    /// 正在画的那张(画过就进了图集,换下来要 `drop_image`)
    shown: Option<Tile>,
    /// 后台做好、下一帧换上的(还没画过)
    ready: Option<Tile>,
    /// 在途的那一份(同一份不重复发起;换一份时旧任务随句柄一起丢)
    pending: Option<(ImageId, TilePlan)>,
    task: Option<Task<()>>,
    /// 做失败过的那一份(原图字节对不上之类):不再反复重试
    failed: Option<(ImageId, TilePlan)>,
}

impl PixelTiles {
    /// 宿主关闭:画过的贴图交给调用方放纹理,其余直接丢。
    pub(crate) fn release_all(&mut self) -> Option<Arc<RenderImage>> {
        self.ready = None;
        self.pending = None;
        self.task = None;
        self.shown.take().map(|tile| tile.data)
    }

    /// 每帧画图之前对一次账:换上后台做好的贴图、放掉换下来的纹理、该重做的排进后台。
    /// `geom` 为 `None` = 这一帧不按像素格画(svg / 动图 / 倍率不够 / 视口还没量到 / 动画途中)。
    /// 返回这一帧能画的贴图(同一张图、同一倍率;未必盖满可见区域,缺的由原图补)。
    pub(crate) fn sync_for_frame<V: 'static>(
        &mut self,
        data: &Arc<RenderImage>,
        geom: Option<FrameGeom>,
        window: &mut Window,
        cx: &mut Context<V>,
        mut access: impl FnMut(&mut V) -> &mut PixelTiles + 'static,
    ) -> Option<TileDraw> {
        if let Some(ready) = self.ready.take()
            && ready.image == data.id
        {
            let old = self.shown.replace(ready);
            retire(old, window, cx);
        }
        let Some(geom) = geom else {
            self.pending = None;
            self.task = None;
            let old = self.shown.take();
            retire(old, window, cx);
            return None;
        };
        let cell = geom.k * geom.scale;
        // 换了图(磁盘上改写了)的贴图作废;只是倍率变了的先留着,按新倍率拉伸着画
        // (仍比双线性的原图清楚),新贴图做好再换 —— 否则每缩放一下都先糊一下
        if self
            .shown
            .as_ref()
            .is_some_and(|tile| tile.image != data.id)
        {
            let old = self.shown.take();
            retire(old, window, cx);
        }
        let covered = self
            .shown
            .as_ref()
            .is_some_and(|tile| covers(&tile.plan, cell, geom.visible));
        if covered {
            self.pending = None;
            self.task = None;
        } else if let Some(plan) = plan_tile(&geom) {
            let want = (data.id, plan);
            if self.pending != Some(want) && self.failed != Some(want) {
                self.pending = Some(want);
                let source = data.clone();
                self.task = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(SETTLE).await;
                    let built = cx
                        .background_executor()
                        .spawn(async move { build_tile(&source, &plan) })
                        .await;
                    let _ = this.update(cx, |view: &mut V, cx| {
                        let tiles = access(view);
                        if tiles.pending != Some(want) {
                            return;
                        }
                        tiles.pending = None;
                        match built {
                            Some(data) => {
                                tiles.ready = Some(Tile {
                                    image: want.0,
                                    plan,
                                    data,
                                });
                                cx.notify();
                            }
                            None => tiles.failed = Some(want),
                        }
                    });
                }));
            }
        }
        self.shown.as_ref().map(|tile| TileDraw {
            data: tile.data.clone(),
            plan: tile.plan,
            exact: same_cell(tile.plan.cell, cell),
        })
    }
}

/// 换下来的贴图:在绘制里放纹理(带当前窗口 —— 此刻它不在 `App.windows` 里,
/// 同 `release_mermaid_assets` 的注释);这一帧的场景已经不画它了。
fn retire(tile: Option<Tile>, window: &mut Window, cx: &mut App) {
    if let Some(tile) = tile {
        cx.drop_image(tile.data, Some(window));
    }
}

/// 这一帧画哪张贴图、它对应原图的哪一块。
pub(crate) struct TileDraw {
    pub(super) data: Arc<RenderImage>,
    pub(super) plan: TilePlan,
    /// 贴图正是按这一帧的倍率做的(设备像素 1:1);否则是缩放途中留着的旧贴图,拉伸着画
    pub(super) exact: bool,
}

impl FileViewer {
    /// 看图页签的每帧贴图对账(见 [`PixelTiles::sync_for_frame`])。
    pub(super) fn pixel_tile_for_frame(
        &self,
        data: &Arc<RenderImage>,
        geom: Option<FrameGeom>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<TileDraw> {
        self.pixel_tiles
            .borrow_mut()
            .sync_for_frame(data, geom, window, cx, |this| this.pixel_tiles.get_mut())
    }
}

/// 画一张图:贴图画在它对应的那块上,其余部分用原图补(按贴图挖开)。`bounds` 是整张图
/// 此刻的显示矩形,`image` 是原图像素尺寸。
///
/// 贴图左上角吸附到设备像素;倍率对得上时按贴图本身的设备尺寸画(1:1 不插值),缩放途中
/// 的旧贴图按它那块在新倍率下的大小拉伸。
pub(crate) fn paint_with_tile(
    bounds: Bounds<Pixels>,
    base: &Arc<RenderImage>,
    image: (u32, u32),
    draw: &TileDraw,
    window: &mut Window,
) {
    let scale = window.scale_factor();
    let kx = f32::from(bounds.size.width) / image.0.max(1) as f32;
    let ky = f32::from(bounds.size.height) / image.1.max(1) as f32;
    let snap = |v: f32| (v * scale).round() / scale;
    let src = draw.plan.src;
    let tile_size = if draw.exact {
        size(
            px(draw.plan.dst.0 as f32 / scale),
            px(draw.plan.dst.1 as f32 / scale),
        )
    } else {
        size(
            px((src.x1 - src.x0) as f32 * kx),
            px((src.y1 - src.y0) as f32 * ky),
        )
    };
    let tile = Bounds::new(
        point(
            px(snap(f32::from(bounds.origin.x) + src.x0 as f32 * kx)),
            px(snap(f32::from(bounds.origin.y) + src.y0 as f32 * ky)),
        ),
        tile_size,
    );
    for band in bands_around(bounds, tile) {
        window.with_content_mask(Some(ContentMask { bounds: band }), |window| {
            let _ = window.paint_image(bounds, bounds, Corners::default(), base.clone(), 0, false);
        });
    }
    // 贴图按设备像素取整后可能比图多出不到一个设备像素,夹在图内
    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        let _ = window.paint_image(tile, tile, Corners::default(), draw.data.clone(), 0, false);
    });
}

#[cfg(test)]
#[path = "image_pixels_tests.rs"]
mod tests;
