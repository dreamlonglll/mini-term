//! GUI 会话里的图片：按显示尺寸降采样后再缓存，并且有人负责放。
//!
//! # 为什么要有这一层（2026-12，装机版内存 1~4 GB）
//!
//! 此前时间线里的图一律 `img(path)` / `use_asset::<ImgResourceLoader>`：gpui 按**原图尺寸**整张
//! 解码（1600×1000 的截图 6.1 MB，2560×1600 的 15.6 MB），结果进 `App::loading_assets`——那张表
//! 只有显式 `remove_asset` 才删，上传进图集的纹理也只有 `drop_image` 才摘。96×72 的缩略图背着整张
//! 原图常驻，E2E 会话动辄上百张截图（agent 用 Read 看过的图都会画成缩略图），翻一遍就是 1 GB
//! 起步，关标签也不放，只有重启才放。
//!
//! 现在分两种资源：
//!
//! - [`ChatImageAsset`]：时间线里画的那份（看过的图片缩略图、用户附件、输入框附件栏、正文
//!   图片）。后台整张解码，按显示框（设备像素）缩到刚好够用（缩略图先居中裁成框的比例），原图
//!   随即丢掉。1600×1000 的截图画成 96×72 缩略图，在 1.6 倍屏上只剩约 70 KB。每个会话视图用
//!   [`ViewImages`] 记下自己用过哪些图。
//! - [`ChatFullImage`]：查看器（灯箱）里看的原图。只在查看器打开时解，翻走或查看器实体释放时
//!   就放（[`FullHolds`] + 进程级的 [`FULL`]，记账在 `chat_images.rs` 的查看器那几步里）。
//! - [`ChatMermaidAsset`]：正文里的 ```mermaid 图。渲染原样借文件预览的
//!   [`crate::file_viewer::MermaidAsset`]，**只换资源类型**：缓存条目只归会话管，放的时候不会
//!   连带摘掉文件预览正在画的同一张（两边 key 可能撞上）。记账与时间线图片同一套
//!   （[`ViewImages::use_mermaid`]，最后一个视图释放时放）。此前它直接挂在 `MermaidAsset` 上、
//!   从不放：30 张流程图的会话翻一遍内存 +140 MB、显存 +250 MB，关标签一点不退。
//!
//! # 什么时候能放（⚠️ 别加按时间 / 按预算的淘汰）
//!
//! 摘纹理的唯一雷是「摘了还在场景里的那张」：DirectX 后端取纹理直接 unwrap 到 `None`
//! （见 `file_viewer/images.rs::evict_viewer_image`）。而 gpui-fast 有两层复用，会让
//! 「这几帧没画到」不等于「不在场景里」：
//!
//! - **视图保留**：没被 notify 的视图直接复用上一帧图元，不重跑 paint（见
//!   `workspace/mod.rs::cached_panel`）；
//! - **滚动层**（`gpui-fast/src/fast/layers/lists.rs`）：`list` 的层里留着视口上下各两屏的行，
//!   单纯滚动的帧里这些行既不渲染也不绘制，图元却还在层里，脏瓦片会照着它重新栅格化。
//!
//! 所以这里只在一个确定的点放：**最后一个用过这张图的会话视图释放时**（关标签，
//! `AgentSessionView` 的 `on_release`）。那时视图已从布局里摘掉、窗口已脏，下一帧不会再画它。
//! 同一张图可能同时挂在两个视图上（分叉会话与源会话并排），所以持有数记在进程级的
//! [`SHARED`] 里，归零才真放。降采样之后一张缩略图只有几十 KB，开着的标签各留各的也有限。
//!
//! 记账不放进 gpui 的 Global：gpui-fast 把 render 期间读写过的全局记成依赖，元素每帧在 render
//! 里改全局，读它的视图就会每帧失效重画。
//!
//! 摘纹理用「墓碑位图」（[`tombstone`]：同 id、同帧数的 1×1 位图）：`drop_image` 只看这两样，
//! 不必为了将来摘纹理一直攥着原图的 `Arc`。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::future::Future;
use std::hash::Hash;
use std::rc::Rc;
use std::sync::{Arc, LazyLock, Mutex};

use gpui::{
    App, Entity, EntityId, ImageAssetLoader, ImageId, Pixels, RenderImage, Resource, SharedString,
    Size, WeakEntity, Window,
};

use crate::file_viewer::{MermaidAsset, MermaidKey};
use crate::image_lightbox::ImageLightbox;

/// 缩得不多（线性比例 ≥ 这个值，像素省不到约三成）就不缩：白白多一次重采样还糊一点，
/// 动图也能保住原样。
const SHRINK_MIN_GAIN: f64 = 0.85;

/// 怎么铺进显示框。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum ChatImageFit {
    /// 铺满框、溢出裁掉（缩略图）：短边要够。
    Cover,
    /// 整张放进框里（正文图片）：长边不超。
    Contain,
}

/// [`ChatImageAsset`] 的 key：图从哪来 + 显示框（设备像素）+ 铺法。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct ChatImageKey {
    pub resource: Resource,
    frame: (u32, u32),
    fit: ChatImageFit,
}

impl ChatImageKey {
    /// `frame` 是逻辑像素的显示框，按窗口倍率折成设备像素（向上取整：宁可多一个像素，不糊）。
    pub fn new(
        resource: Resource,
        frame: Size<Pixels>,
        fit: ChatImageFit,
        scale_factor: f32,
    ) -> Self {
        let scale = scale_factor.max(0.25);
        let dev = |v: Pixels| (f32::from(v) * scale).ceil().max(1.0) as u32;
        Self {
            resource,
            frame: (dev(frame.width), dev(frame.height)),
            fit,
        }
    }
}

/// 时间线里画的那份图。
#[derive(Clone)]
pub(super) struct ChatImage {
    /// 降采样后的位图（原图本来就不比显示框需要的大时，就是原图那份）。
    pub image: Arc<RenderImage>,
    /// 原图的逻辑尺寸（svg 已把 `SMOOTH_SVG_SCALE_FACTOR` 除回去）：排版按它，不按缩过的位图。
    pub natural: gpui::Size<f32>,
}

/// 时间线里画的图：后台解码 → 按显示框缩 → 原图丢掉。读不出来时是原因。
pub(super) enum ChatImageAsset {}

impl gpui::Asset for ChatImageAsset {
    type Source = ChatImageKey;
    type Output = Result<ChatImage, SharedString>;

    fn load(
        key: Self::Source,
        cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        let svg = resource_is_svg(&key.resource);
        // 解码原样借 `ImageAssetLoader` 的（读盘 / 拉网、格式、svg 栅格化都在里面）；它返回的 future
        // 连同下面的缩放整个在后台线程跑，原图只在这里活一下（口径同设置页的 `ThemeThumbnail`）
        let decode = <ImageAssetLoader as gpui::Asset>::load(key.resource.clone(), cx);
        async move {
            let full = decode
                .await
                .map_err(|err| SharedString::from(err.to_string()))?;
            Ok(shrink(full, key.frame, key.fit, svg))
        }
    }
}

/// 查看器里看的原图。加载原样转交 [`ImageAssetLoader`]，**只换资源类型**：缓存条目只归会话的
/// 查看器管，放的时候不会连带放掉别处（窗口背景、文件预览）正在用的同一张。
pub(super) enum ChatFullImage {}

impl gpui::Asset for ChatFullImage {
    type Source = Resource;
    type Output = <ImageAssetLoader as gpui::Asset>::Output;

    fn load(
        source: Self::Source,
        cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        <ImageAssetLoader as gpui::Asset>::load(source, cx)
    }
}

/// 正文里的 mermaid 图。渲染原样转交 [`MermaidAsset`]，**只换资源类型**（理由同
/// [`ChatFullImage`]）：会话放自己的图时不会把文件预览正画着的同一张摘掉。
pub(super) enum ChatMermaidAsset {}

impl gpui::Asset for ChatMermaidAsset {
    type Source = MermaidKey;
    type Output = <MermaidAsset as gpui::Asset>::Output;

    fn load(
        source: Self::Source,
        cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        <MermaidAsset as gpui::Asset>::load(source, cx)
    }
}

/// 按扩展名认 svg（svg 走栅格化，原始尺寸要除回倍率）。
pub(super) fn resource_is_svg(resource: &Resource) -> bool {
    let name = match resource {
        Resource::Path(p) => p.to_string_lossy().to_ascii_lowercase(),
        Resource::Uri(u) => u.to_string().to_ascii_lowercase(),
        Resource::Embedded(e) => e.to_string().to_ascii_lowercase(),
    };
    name.split(['?', '#'])
        .next()
        .is_some_and(|n| n.ends_with(".svg"))
}

/// 位图的原始逻辑尺寸（svg 那条路按 `SMOOTH_SVG_SCALE_FACTOR` 栅格化，除回去；口径同文件预览）。
pub(super) fn natural_size(data: &RenderImage, is_svg: bool) -> gpui::Size<f32> {
    let scale = if is_svg {
        gpui::SMOOTH_SVG_SCALE_FACTOR
    } else {
        1.0
    };
    let size = data.size(0);
    gpui::size(
        (size.width.0.max(1) as f32 / scale).max(1.0),
        (size.height.0.max(1) as f32 / scale).max(1.0),
    )
}

/// 怎么缩：先从原图里裁出哪块（像素，x / y / 宽 / 高），再缩到多大。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ShrinkPlan {
    crop: (u32, u32, u32, u32),
    size: (u32, u32),
}

/// 原图 `src`（像素）要画进显示框 `frame`（设备像素）时怎么缩；`None` = 原样用（原图本来就不比
/// 框需要的大，或省下的像素不到约三成，不值当）。只缩不放大。
///
/// - `Cover`（缩略图，画的时候 `object_fit(Cover)` 铺满、溢出裁掉）：先按框的宽高比居中裁出看得见
///   的那块，再缩到框那么大。不先裁的话长截图（1280×20000 的整页截图）短边够了、长边还剩两千多
///   像素，一张缩略图就是 MB 级。
/// - `Contain`（正文图片）：整张等比缩到放得进框。
fn shrink_plan(src: (u32, u32), frame: (u32, u32), fit: ChatImageFit) -> Option<ShrinkPlan> {
    let (sw, sh) = (src.0.max(1), src.1.max(1));
    let (swf, shf) = (f64::from(sw), f64::from(sh));
    let (fw, fh) = (f64::from(frame.0.max(1)), f64::from(frame.1.max(1)));
    let (crop, scale) = match fit {
        ChatImageFit::Cover => {
            let aspect = fw / fh;
            let (cw, ch) = if swf / shf > aspect {
                (((shf * aspect).round() as u32).clamp(1, sw), sh)
            } else {
                (sw, ((swf / aspect).round() as u32).clamp(1, sh))
            };
            let scale = (fw / f64::from(cw)).max(fh / f64::from(ch));
            (((sw - cw) / 2, (sh - ch) / 2, cw, ch), scale.min(1.0))
        }
        ChatImageFit::Contain => ((0, 0, sw, sh), (fw / swf).min(fh / shf).min(1.0)),
    };
    let size = (
        ((f64::from(crop.2) * scale).round() as u32).max(1),
        ((f64::from(crop.3) * scale).round() as u32).max(1),
    );
    let kept = f64::from(size.0) * f64::from(size.1) / (swf * shf);
    (kept < SHRINK_MIN_GAIN * SHRINK_MIN_GAIN).then_some(ShrinkPlan { crop, size })
}

/// 帧里有没有不透明以外的像素（BGRA / RGBA 都是第 4 个字节存 alpha）。
fn has_translucency(bytes: &[u8]) -> bool {
    bytes.as_chunks::<4>().0.iter().any(|p| p[3] != u8::MAX)
}

/// 直通 alpha → 预乘 alpha。`imageops::resize` 按预乘算（文档原话 "assumes alpha
/// pre-multiplication"），而 RenderImage 是直通 alpha：不先乘，透明像素的颜色会渗进边缘，
/// 缩完带一圈暗边 / 杂色边。
fn premultiply(bytes: &[u8]) -> Vec<u8> {
    let mut out = bytes.to_vec();
    for p in out.as_chunks_mut::<4>().0 {
        let a = u32::from(p[3]);
        for c in &mut p[..3] {
            *c = ((u32::from(*c) * a + 127) / 255) as u8;
        }
    }
    out
}

/// 预乘 alpha → 直通 alpha（[`premultiply`] 的逆）。
fn unpremultiply(bytes: &mut [u8]) {
    for p in bytes.as_chunks_mut::<4>().0 {
        let a = u32::from(p[3]);
        match a {
            0 => p[..3].fill(0),
            255 => {}
            _ => {
                for c in &mut p[..3] {
                    *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
    }
}

/// 按方案裁 + 缩一帧。
///
/// RenderImage 的帧是 BGRA，这里借 `Rgba<u8>` 当四通道容器：缩放是逐通道的线性组合，不解释通道
/// 顺序，缩完还是 BGRA（与 frost.rs / 设置页缩略图同一手法）。不透明的帧直接借原图字节，不先拷。
fn shrink_frame(bytes: &[u8], w: u32, h: u32, plan: ShrinkPlan) -> Option<image::RgbaImage> {
    let translucent = has_translucency(bytes);
    let premultiplied;
    let bytes = if translucent {
        premultiplied = premultiply(bytes);
        premultiplied.as_slice()
    } else {
        bytes
    };
    let src = image::ImageBuffer::<image::Rgba<u8>, &[u8]>::from_raw(w, h, bytes)?;
    let (x, y, cw, ch) = plan.crop;
    let mut out = if (cw, ch) == plan.size {
        // 只裁不缩（`SubImage::to_image` 要求 'static，借来的字节用不了）
        image::RgbaImage::from_fn(cw, ch, |px, py| *src.get_pixel(x + px, y + py))
    } else {
        let view = image::imageops::crop_imm(&src, x, y, cw, ch);
        // Triangle 缩小时按比例放宽采样核，是真正的区域平均，几倍缩小也不出摩尔纹
        image::imageops::resize(
            &*view,
            plan.size.0,
            plan.size.1,
            image::imageops::FilterType::Triangle,
        )
    };
    if translucent {
        unpremultiply(&mut out);
    }
    Some(out)
}

/// 整张位图 → 按显示框缩过的那份。动图逐帧缩、保留每帧时长。
fn shrink(full: Arc<RenderImage>, frame: (u32, u32), fit: ChatImageFit, svg: bool) -> ChatImage {
    let natural = natural_size(&full, svg);
    let px = full.size(0);
    let src = (px.width.0.max(1) as u32, px.height.0.max(1) as u32);
    let Some(plan) = shrink_plan(src, frame, fit) else {
        return ChatImage {
            image: full,
            natural,
        };
    };
    let frames: Option<Vec<image::Frame>> = (0..full.frame_count())
        .map(|i| {
            let size = full.size(i);
            let (w, h) = (
                u32::try_from(size.width.0).ok()?,
                u32::try_from(size.height.0).ok()?,
            );
            // 方案按第一帧定；尺寸不一样的帧（不该有）整张退回原图
            if (w, h) != src {
                return None;
            }
            let small = shrink_frame(full.as_bytes(i)?, w, h, plan)?;
            Some(image::Frame::from_parts(small, 0, 0, full.delay(i)))
        })
        .collect();
    match frames {
        Some(frames) if !frames.is_empty() => ChatImage {
            image: Arc::new(RenderImage::new(frames)),
            natural,
        },
        _ => ChatImage {
            image: full,
            natural,
        },
    }
}

/// 只带 id 与帧数的 1×1 位图：`drop_image` 只看这两样，拿它摘掉真图留在图集里的纹理。
fn tombstone(id: ImageId, frames: usize) -> Arc<RenderImage> {
    let frame = image::Frame::new(image::RgbaImage::new(1, 1));
    let mut image = RenderImage::new(vec![frame; frames.max(1)]);
    image.id = id;
    Arc::new(image)
}

// ─── 时间线图片：每个视图记下自己用过哪些，最后一个视图走了才放 ─────────────

/// 一张图（[`ChatImageAsset`] 的 key）在进程里的账：几个活着的会话视图用过它，以及它解出来过的
/// 纹理（id + 帧数）。
#[derive(Default)]
struct Shared {
    holders: usize,
    textures: Vec<(ImageId, usize)>,
}

/// 进程级持有账本（一种资源一本）。见模块注释「什么时候能放」。
type Ledger<K> = LazyLock<Mutex<HashMap<K, Shared>>>;

/// 时间线图片（[`ChatImageAsset`]）的账本。
static SHARED: Ledger<ChatImageKey> = LazyLock::new(Default::default);
/// 正文 mermaid 图（[`ChatMermaidAsset`]）的账本。
static SHARED_MERMAID: Ledger<MermaidKey> = LazyLock::new(Default::default);

/// 某个视图头一次用到这张图（`first`），和 / 或这张图解出了一份新纹理（`texture`）。
fn ledger_note<K: Clone + Eq + Hash>(
    ledger: &Mutex<HashMap<K, Shared>>,
    key: &K,
    first: bool,
    texture: Option<(ImageId, usize)>,
) {
    let Ok(mut table) = ledger.lock() else {
        return;
    };
    let entry = table.entry(key.clone()).or_default();
    if first {
        entry.holders += 1;
    }
    if let Some(texture) = texture
        && !entry.textures.contains(&texture)
    {
        entry.textures.push(texture);
    }
}

/// 一个视图不再持有这张图。是最后一个持有者时账目删掉、交回它解出来过的纹理（调用方据此放）；
/// 还有别的持有者、或账本里根本没有（宁可漏放，不能放掉别人的图）时返回 `None`。
fn ledger_release<K: Eq + Hash>(
    ledger: &Mutex<HashMap<K, Shared>>,
    key: &K,
) -> Option<Vec<(ImageId, usize)>> {
    let mut table = ledger.lock().ok()?;
    let entry = table.get_mut(key)?;
    if entry.holders > 1 {
        entry.holders -= 1;
        return None;
    }
    table.remove(key).map(|entry| entry.textures)
}

/// 账本里还有没有这张（有 = 又有视图用上了）。
fn ledger_holds<K: Eq + Hash>(ledger: &Mutex<HashMap<K, Shared>>, key: &K) -> bool {
    ledger.lock().is_ok_and(|table| table.contains_key(key))
}

fn shared_note(key: &ChatImageKey, first: bool, texture: Option<(ImageId, usize)>) {
    ledger_note(&SHARED, key, first, texture);
}

fn shared_release(key: &ChatImageKey) -> Option<Vec<(ImageId, usize)>> {
    ledger_release(&SHARED, key)
}

/// 视图在 render 里取一张记账的图：`seen` 是这个视图上次看到的纹理 id。返回 `(first, changed)`：
/// 视图头一次用它、解出的纹理变了（要去进程账本补记）。
fn note_seen<K: Clone + Eq + Hash>(
    used: &mut HashMap<K, Option<ImageId>>,
    key: &K,
    texture: Option<ImageId>,
) -> (bool, bool) {
    match used.get_mut(key) {
        None => {
            used.insert(key.clone(), texture);
            (true, texture.is_some())
        }
        Some(seen) => {
            let changed = texture.is_some_and(|t| *seen != Some(t));
            if changed {
                *seen = texture;
            }
            (false, changed)
        }
    }
}

/// 摘掉这些 mermaid 图的纹理、丢掉缓存条目。延后执行的那次（查看器退场后）先看一眼账本：
/// 这期间又有视图用上了同一张的，不动。
fn drop_mermaid(
    drops: Vec<(MermaidKey, Vec<(ImageId, usize)>)>,
    cx: &mut App,
    mut window: Option<&mut Window>,
) {
    for (key, textures) in drops {
        if ledger_holds(&SHARED_MERMAID, &key) {
            continue;
        }
        for (id, frames) in textures {
            cx.drop_image(tombstone(id, frames), window.as_deref_mut());
        }
        cx.remove_asset::<ChatMermaidAsset>(&key);
    }
}

/// 一个视图对一张图上次看到的结果。
#[derive(Clone, Copy, Default)]
struct Seen {
    /// 上次看到的那份纹理 id（变了才去进程账本里补记）。
    texture: Option<ImageId>,
    /// 上次是「读不出来」：查看器里重读同一张时顺带丢掉这份失败结果（[`ViewImages::reread_failed`]）。
    failed: bool,
}

/// 一个会话视图用过的时间线图片与正文 mermaid 图。
///
/// 只在元素 render 里登记（[`Self::use_image`] / [`Self::use_mermaid`]）、视图释放时一次放光
/// （[`Self::release_all`]）。
#[derive(Default)]
pub(super) struct ViewImages {
    used: RefCell<HashMap<ChatImageKey, Seen>>,
    /// 画过的 mermaid 图 → 上次看到的纹理 id。
    mermaid: RefCell<HashMap<MermaidKey, Option<ImageId>>>,
    /// 点开过 mermaid 图的查看器：它们画的就是时间线那份纹理，视图释放时还在画（退场托管层）
    /// 的话，等它们都释放了再摘。
    mermaid_viewers: RefCell<Vec<WeakEntity<ImageLightbox>>>,
}

impl ViewImages {
    /// 元素 render 里取图（`window.use_asset`：还在读返回 `None`，读完会重画本视图）并记账。
    pub fn use_image(
        &self,
        key: &ChatImageKey,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<ChatImage, SharedString>> {
        let out = window.use_asset::<ChatImageAsset>(key, cx);
        let texture = match &out {
            Some(Ok(img)) => Some((img.image.id, img.image.frame_count())),
            _ => None,
        };
        let failed = matches!(out, Some(Err(_)));
        let mut used = self.used.borrow_mut();
        let (first, changed) = match used.get_mut(key) {
            None => {
                used.insert(
                    key.clone(),
                    Seen {
                        texture: texture.map(|t| t.0),
                        failed,
                    },
                );
                (true, texture.is_some())
            }
            Some(seen) => {
                seen.failed = failed;
                let changed = texture.is_some_and(|t| seen.texture != Some(t.0));
                if changed {
                    seen.texture = texture.map(|t| t.0);
                }
                (false, changed)
            }
        };
        drop(used);
        if first || changed {
            shared_note(key, first, texture.filter(|_| changed));
        }
        out
    }

    /// 这张图在时间线里读不出来的那几份（不论显示框）丢掉失败结果，下次画的时候重读；丢了任何
    /// 一份返回 `true`（调用方重画视图）。查看器读到这张图时调：文件后来补上了，关掉查看器正文里
    /// 也跟着换成图，不必再点一次缺图行。
    pub fn reread_failed(&self, resource: &Resource, cx: &mut App) -> bool {
        let mut any = false;
        for (key, seen) in self.used.borrow_mut().iter_mut() {
            if seen.failed && key.resource == *resource {
                seen.failed = false;
                cx.remove_asset::<ChatImageAsset>(key);
                any = true;
            }
        }
        any
    }

    /// 元素 render 里取一张 mermaid 图（还在画返回 `None`，画完会重画本视图）并记账。
    pub fn use_mermaid(
        &self,
        key: &MermaidKey,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<<ChatMermaidAsset as gpui::Asset>::Output> {
        let out = window.use_asset::<ChatMermaidAsset>(key, cx);
        let texture = match &out {
            Some(Ok(image)) => Some((image.id, image.frame_count())),
            _ => None,
        };
        let (first, changed) = note_seen(&mut self.mermaid.borrow_mut(), key, texture.map(|t| t.0));
        if first || changed {
            ledger_note(&SHARED_MERMAID, key, first, texture.filter(|_| changed));
        }
        out
    }

    /// 查看器 `lightbox` 画的是本视图的一张 mermaid 图（同一份纹理）。
    pub fn note_mermaid_viewer(&self, lightbox: &Entity<ImageLightbox>) {
        let mut viewers = self.mermaid_viewers.borrow_mut();
        viewers.retain(|v| v.upgrade().is_some());
        viewers.push(lightbox.downgrade());
    }

    /// 视图释放：撤掉它对每张图的持有，最后一个持有者走了就把纹理与缓存条目一起放掉。
    /// `window` 的口径同 `file_viewer::mermaid::release_mermaid_assets`：渲染途中递当前窗口，
    /// `on_release` 传 `None`。
    pub fn release_all(&self, cx: &mut App, mut window: Option<&mut Window>) {
        let used = std::mem::take(&mut *self.used.borrow_mut());
        for key in used.into_keys() {
            let Some(textures) = shared_release(&key) else {
                continue;
            };
            for (id, frames) in textures {
                cx.drop_image(tombstone(id, frames), window.as_deref_mut());
            }
            cx.remove_asset::<ChatImageAsset>(&key);
        }

        let mermaid = std::mem::take(&mut *self.mermaid.borrow_mut());
        let drops: Vec<_> = mermaid
            .into_keys()
            .filter_map(|key| ledger_release(&SHARED_MERMAID, &key).map(|t| (key, t)))
            .collect();
        let viewers: Vec<_> = std::mem::take(&mut *self.mermaid_viewers.borrow_mut())
            .into_iter()
            .filter_map(|v| v.upgrade())
            .collect();
        if drops.is_empty() {
            return;
        }
        if viewers.is_empty() {
            drop_mermaid(drops, cx, window);
            return;
        }
        // 点开过 mermaid 的查看器还活着（关掉后还在离场托管层上画退场）：它画的就是这份纹理，
        // 这时摘了下一帧会原样重新上传、之后再没人管。等这些查看器都释放了再摘。
        let pending = Rc::new(RefCell::new(Some(drops)));
        let left = Rc::new(Cell::new(viewers.len()));
        for lightbox in viewers {
            let pending = pending.clone();
            let left = left.clone();
            cx.observe_release(&lightbox, move |_, cx| {
                left.set(left.get() - 1);
                if left.get() == 0
                    && let Some(drops) = pending.borrow_mut().take()
                {
                    drop_mermaid(drops, cx, None);
                }
            })
            .detach();
        }
    }

    #[cfg(test)]
    pub fn used_keys(&self) -> Vec<ChatImageKey> {
        self.used.borrow().keys().cloned().collect()
    }

    #[cfg(test)]
    pub fn used_mermaid_keys(&self) -> Vec<MermaidKey> {
        self.mermaid.borrow().keys().cloned().collect()
    }
}

// ─── 查看器原图：每个查看器实体此刻看的那张，没有查看器看了就放 ─────────────

/// 一张原图在进程里的账：几个查看器正看着它，以及它解出来过的纹理。和时间线图片一样记在进程级：
/// [`ChatFullImage`] 的缓存按图共享，并排的两个会话视图（分叉与源会话）各开一个查看器看同一张时，
/// 一边翻走不能把另一边正在画的那份摘掉。
#[derive(Default)]
struct FullShared {
    watchers: usize,
    textures: Vec<(ImageId, usize)>,
}

static FULL: LazyLock<Mutex<HashMap<Resource, FullShared>>> = LazyLock::new(Default::default);

/// 多了一个查看器看这张（`watch`），和 / 或这张解出了一份纹理（`texture`）。
fn full_note(resource: &Resource, watch: bool, texture: Option<(ImageId, usize)>) {
    let Ok(mut table) = FULL.lock() else {
        return;
    };
    let entry = table.entry(resource.clone()).or_default();
    if watch {
        entry.watchers += 1;
    }
    if let Some(texture) = texture
        && !entry.textures.contains(&texture)
    {
        entry.textures.push(texture);
    }
}

/// 一个查看器不再看这张：是最后一个时摘掉它解出来过的纹理、丢掉缓存条目（还在读的那次一起丢）。
fn full_release(resource: &Resource, cx: &mut App, mut window: Option<&mut Window>) {
    let textures = {
        let Ok(mut table) = FULL.lock() else {
            return;
        };
        let Some(entry) = table.get_mut(resource) else {
            return;
        };
        if entry.watchers > 1 {
            entry.watchers -= 1;
            return;
        }
        table
            .remove(resource)
            .map(|e| e.textures)
            .unwrap_or_default()
    };
    for (id, frames) in textures {
        cx.drop_image(tombstone(id, frames), window.as_deref_mut());
    }
    cx.remove_asset::<ChatFullImage>(resource);
}

struct FullHold {
    lightbox: WeakEntity<ImageLightbox>,
    resource: Resource,
}

/// 会话视图开过的查看器各自正看着哪张原图（[`ChatFullImage`]）。关掉的查看器还会由离场托管层
/// 多画一个退场时长，所以按查看器实体记：翻走（[`Self::show`] 换了一张）或实体释放
/// （[`Self::forget`]）时撤掉它的「在看」，进程里没有查看器在看这张了才放。
#[derive(Default)]
pub(super) struct FullHolds(Vec<FullHold>);

impl FullHolds {
    /// 查看器 `lightbox` 现在看的是 `resource`（`image` = 已经解好的那份，还在读 / 读不出来时
    /// 为 `None`——也照记，查看器关掉时把读到一半的那次一起丢掉）。
    pub fn show(
        &mut self,
        lightbox: &Entity<ImageLightbox>,
        resource: Resource,
        image: Option<&Arc<RenderImage>>,
        cx: &mut App,
        window: Option<&mut Window>,
    ) {
        let texture = image.map(|i| (i.id, i.frame_count()));
        let id = lightbox.entity_id();
        match self.0.iter_mut().find(|h| h.lightbox.entity_id() == id) {
            Some(hold) if hold.resource == resource => full_note(&resource, false, texture),
            Some(hold) => {
                full_note(&resource, true, texture);
                let old = std::mem::replace(&mut hold.resource, resource);
                full_release(&old, cx, window);
            }
            None => {
                full_note(&resource, true, texture);
                self.0.push(FullHold {
                    lightbox: lightbox.downgrade(),
                    resource,
                });
            }
        }
    }

    /// 查看器实体释放了（退场播完）：撤掉它看着的那张。
    pub fn forget(&mut self, lightbox: EntityId, cx: &mut App, window: Option<&mut Window>) {
        if let Some(pos) = self
            .0
            .iter()
            .position(|h| h.lightbox.entity_id() == lightbox)
        {
            let old = self.0.remove(pos);
            full_release(&old.resource, cx, window);
        }
    }

    /// 会话视图释放（`on_release`）。查看器已经没了的当场放；还活着的（关掉后还在离场托管层上
    /// 画退场，或者正随视图一起释放）等它自己释放了再放——退场那几帧还在画这张，这时摘了它下一帧
    /// 会原样重新上传，之后就没人管了。
    pub fn release_all(&mut self, cx: &mut App, mut window: Option<&mut Window>) {
        for hold in std::mem::take(&mut self.0) {
            match hold.lightbox.upgrade() {
                Some(lightbox) => {
                    let resource = hold.resource;
                    cx.observe_release(&lightbox, move |_, cx| {
                        full_release(&resource, cx, None);
                    })
                    .detach();
                }
                None => full_release(&hold.resource, cx, window.as_deref_mut()),
            }
        }
    }

    #[cfg(test)]
    pub fn resources(&self) -> Vec<Resource> {
        self.0.iter().map(|h| h.resource.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 缩略图先居中裁成框的比例_再缩到框那么大() {
        // 1600×1000 的截图画进 96×72（1.6 倍屏 = 154×116 设备像素）：左右各裁 136，缩到框大小
        assert_eq!(
            shrink_plan((1600, 1000), (154, 116), ChatImageFit::Cover),
            Some(ShrinkPlan {
                crop: (136, 0, 1328, 1000),
                size: (154, 116)
            })
        );
        // 整页长截图：只留中间那一屏，不再背着两千多像素的长边
        assert_eq!(
            shrink_plan((1280, 20000), (154, 116), ChatImageFit::Cover),
            Some(ShrinkPlan {
                crop: (0, 9518, 1280, 964),
                size: (154, 116)
            })
        );
    }

    #[test]
    fn 正文图片按放进框算_长边不超() {
        // 2560×1600 放进 2048×615（1280×384 逻辑像素 × 1.6）：按高缩
        assert_eq!(
            shrink_plan((2560, 1600), (2048, 615), ChatImageFit::Contain),
            Some(ShrinkPlan {
                crop: (0, 0, 2560, 1600),
                size: (984, 615)
            })
        );
        // 很宽的全景图按宽缩
        assert_eq!(
            shrink_plan((8000, 400), (2048, 615), ChatImageFit::Contain).map(|p| p.size),
            Some((2048, 102))
        );
    }

    #[test]
    fn 原图不比框大或省得太少就不缩() {
        assert_eq!(
            shrink_plan((100, 80), (154, 116), ChatImageFit::Cover),
            None
        );
        assert_eq!(
            shrink_plan((600, 400), (2048, 615), ChatImageFit::Contain),
            None
        );
        // 只缩 10%：不值当
        assert_eq!(
            shrink_plan((170, 129), (154, 116), ChatImageFit::Cover),
            None
        );
    }

    #[test]
    fn 比框小的长图只裁不放大() {
        // 100×2000 的竖条画进 154×116：裁出中间 100×75，不放大
        assert_eq!(
            shrink_plan((100, 2000), (154, 116), ChatImageFit::Cover),
            Some(ShrinkPlan {
                crop: (0, 962, 100, 75),
                size: (100, 75)
            })
        );
    }

    #[test]
    fn 尺寸为零不崩() {
        assert_eq!(shrink_plan((0, 0), (154, 116), ChatImageFit::Cover), None);
        assert!(shrink_plan((4000, 3000), (0, 0), ChatImageFit::Contain).is_some());
        assert!(shrink_plan((4000, 3000), (0, 0), ChatImageFit::Cover).is_some());
    }

    #[test]
    fn 半透明图缩完边缘不渗出透明像素的颜色() {
        // 左半边不透明白，右半边全透明（颜色是纯黑）：直接当预乘缩，交界处会混进黑色变灰
        let mut src = image::RgbaImage::new(400, 100);
        for (x, _, p) in src.enumerate_pixels_mut() {
            *p = if x < 200 {
                image::Rgba([255, 255, 255, 255])
            } else {
                image::Rgba([0, 0, 0, 0])
            };
        }
        let full = Arc::new(RenderImage::new(vec![image::Frame::new(src)]));
        let out = shrink(full, (40, 10), ChatImageFit::Contain, false);
        let bytes = out.image.as_bytes(0).unwrap();
        for p in bytes.as_chunks::<4>().0 {
            if p[3] > 0 {
                assert_eq!(&p[..3], &[255, 255, 255], "只要不全透明，颜色仍是白：{p:?}");
            }
        }
        assert!(
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .any(|p| p[3] > 0 && p[3] < 255),
            "交界确实有半透明像素（测到了该测的地方）"
        );
    }

    #[test]
    fn 预乘与反预乘互逆() {
        let px = [200u8, 100, 50, 128, 10, 20, 30, 0, 1, 2, 3, 255];
        let mut back = premultiply(&px);
        assert_eq!(&back[..4], &[100, 50, 25, 128]);
        unpremultiply(&mut back);
        assert_eq!(&back[..4], &[199, 100, 50, 128], "8 位往返误差在 1 以内");
        assert_eq!(&back[4..8], &[0, 0, 0, 0], "全透明颜色清零");
        assert_eq!(&back[8..], &[1, 2, 3, 255], "不透明原样");
    }

    #[test]
    fn 缩完的位图不超过显示框_排版尺寸仍是原图的() {
        let src = image::RgbaImage::from_pixel(1600, 1000, image::Rgba([10, 20, 30, 255]));
        let full = Arc::new(RenderImage::new(vec![image::Frame::new(src)]));
        let out = shrink(full.clone(), (154, 116), ChatImageFit::Cover, false);
        let size = out.image.size(0);
        assert_eq!((size.width.0, size.height.0), (154, 116));
        assert_eq!(out.natural, gpui::size(1600.0, 1000.0));
        assert_ne!(out.image.id, full.id, "缩过的是一份新位图");
        // 缩放不改颜色（BGRA 当四通道容器、逐通道线性组合）
        assert_eq!(&out.image.as_bytes(0).unwrap()[..4], &[10, 20, 30, 255]);

        let small = Arc::new(RenderImage::new(vec![image::Frame::new(
            image::RgbaImage::new(64, 48),
        )]));
        let kept = shrink(small.clone(), (154, 116), ChatImageFit::Cover, false);
        assert_eq!(kept.image.id, small.id, "不用缩的原样用，不另拷一份");
    }

    #[test]
    fn 动图逐帧缩_保留帧数与时长() {
        let delay = image::Delay::from_numer_denom_ms(70, 1);
        let frames: Vec<image::Frame> = (0..3)
            .map(|_| image::Frame::from_parts(image::RgbaImage::new(800, 600), 0, 0, delay))
            .collect();
        let full = Arc::new(RenderImage::new(frames));
        let out = shrink(full, (100, 75), ChatImageFit::Contain, false);
        assert_eq!(out.image.frame_count(), 3);
        assert_eq!(out.image.delay(2), delay);
        assert_eq!(out.image.size(1).width.0, 100);
    }

    #[test]
    fn 墓碑带着原图的_id_与帧数() {
        let t = tombstone(ImageId(4242), 3);
        assert_eq!(t.id, ImageId(4242));
        assert_eq!(t.frame_count(), 3);
    }

    fn key(name: &str) -> ChatImageKey {
        ChatImageKey::new(
            Resource::Path(Arc::from(std::path::Path::new(&format!(
                "/chat-image-cache-test/{name}-{}.png",
                std::process::id()
            )))),
            gpui::size(gpui::px(96.0), gpui::px(72.0)),
            ChatImageFit::Cover,
            1.0,
        )
    }

    #[test]
    fn 两个视图共用一张图_最后一个走了才交回纹理() {
        let k = key("shared");
        shared_note(&k, true, None);
        shared_note(&k, false, Some((ImageId(7), 1)));
        shared_note(&k, true, Some((ImageId(7), 1)));
        assert_eq!(shared_release(&k), None, "还有一个视图用着");
        assert_eq!(shared_release(&k), Some(vec![(ImageId(7), 1)]));
        assert_eq!(shared_release(&k), None, "账目已删，不重复放");
    }

    #[test]
    fn 重新解码过的每一份纹理都记着() {
        let k = key("regen");
        shared_note(&k, true, Some((ImageId(1), 1)));
        shared_note(&k, false, Some((ImageId(2), 1)));
        shared_note(&k, false, Some((ImageId(2), 1)));
        assert_eq!(
            shared_release(&k),
            Some(vec![(ImageId(1), 1), (ImageId(2), 1)])
        );
    }

    #[test]
    fn 没登记过的不放() {
        assert_eq!(shared_release(&key("never")), None);
    }

    /// 并排的两个会话视图各开一个查看器看同一张原图：一边翻走 / 关掉不能放掉另一边正在画的那份。
    #[gpui::test]
    fn 查看器原图按进程记账_都不看了才放(cx: &mut gpui::TestAppContext) {
        let res = Resource::Path(Arc::from(std::path::Path::new(&format!(
            "/chat-image-cache-test/full-{}.png",
            std::process::id()
        ))));
        cx.update(|cx| {
            // 发起一次读：文件不在也会留下缓存条目
            let _ = cx.fetch_asset::<ChatFullImage>(&res);
            assert!(cx.has_asset::<ChatFullImage>(&res));
            full_note(&res, true, None);
            full_note(&res, true, None);
            full_release(&res, cx, None);
            assert!(cx.has_asset::<ChatFullImage>(&res), "另一个查看器还在看");
            full_release(&res, cx, None);
            assert!(!cx.has_asset::<ChatFullImage>(&res), "都不看了：放");
            // 账目已删：再放一次什么都不动（宁可漏放，不放别人的）
            let _ = cx.fetch_asset::<ChatFullImage>(&res);
            full_release(&res, cx, None);
            assert!(cx.has_asset::<ChatFullImage>(&res));
        });
    }

    /// mermaid 图延后到查看器退场后才放：这期间又有视图用上了同一张的不能动（摘了就是摘别人
    /// 正在画的纹理）；账本里没人了才放。
    #[gpui::test]
    fn mermaid_延后的那次放_期间又被用上就不动(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.update(|cx| {
            let code: Arc<str> =
                Arc::from(format!("graph TD\n  A{} --> B", std::process::id()).as_str());
            let key = MermaidKey::with_background(&code, gpui::black(), cx);
            // 发起一次渲染：还没画完也会留下缓存条目
            let _ = cx.fetch_asset::<ChatMermaidAsset>(&key);
            assert!(cx.has_asset::<ChatMermaidAsset>(&key));
            ledger_note(&SHARED_MERMAID, &key, true, None);
            drop_mermaid(vec![(key.clone(), vec![])], cx, None);
            assert!(
                cx.has_asset::<ChatMermaidAsset>(&key),
                "账本里还有人用：不动"
            );
            assert_eq!(ledger_release(&SHARED_MERMAID, &key), Some(vec![]));
            drop_mermaid(vec![(key.clone(), vec![])], cx, None);
            assert!(!cx.has_asset::<ChatMermaidAsset>(&key), "没人用了：放");
        });
    }

    #[test]
    fn 显示框按倍率折成设备像素_向上取整() {
        let k = ChatImageKey::new(
            Resource::Path(Arc::from(std::path::Path::new("/a.png"))),
            gpui::size(gpui::px(96.0), gpui::px(72.0)),
            ChatImageFit::Cover,
            1.25,
        );
        assert_eq!(k.frame, (120, 90));
        let k = ChatImageKey::new(
            Resource::Path(Arc::from(std::path::Path::new("/a.png"))),
            gpui::size(gpui::px(80.0), gpui::px(80.0)),
            ChatImageFit::Cover,
            1.33,
        );
        assert_eq!(k.frame, (107, 107));
    }

    #[test]
    fn 按扩展名认_svg() {
        let p = |s: &str| Resource::Path(Arc::from(std::path::Path::new(s)));
        assert!(resource_is_svg(&p("/x/Logo.SVG")));
        assert!(!resource_is_svg(&p("/x/shot.png")));
        assert!(resource_is_svg(&Resource::Uri(gpui::SharedUri::from(
            "https://x.dev/a.svg?v=2".to_string()
        ))));
    }
}
