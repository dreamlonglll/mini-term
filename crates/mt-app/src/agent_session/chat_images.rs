//! 会话里的图片：正文里独占一行的 Markdown 图片（R3#20）、网络图片加载闸（R3#21）与
//! 图片查看器 / 画廊（R2#24、R3#22 / #23 第一阶段）。
//!
//! - 本地 / 工作区图片：`max-h 384px`、6px 圆角、细描边，点开查看器；套了网址链接的点开网址。
//!   读不出来的画成一行弱色名字，点了重读一次（R3#22）；流式中那一行写完就画（R3#20）。
//! - 网络图片：`https` 先画一张闸卡（图片图标 + alt + 等宽主机名 +「Load image」+ 复制地址），
//!   点过的地址进程内记住、之后自动显示；`http` 不在应用里拉，只给「Open in browser」。
//!   字节经进程级 `PreviewHttpClient`（10s 超时、32MB 上限）拉回。
//! - 查看器：[`crate::image_lightbox::ImageLightbox`] 加画廊（←/→、「1 / 3」）与复制成 PNG、下载。
//!   时间线里画的是按显示框缩过的那份（[`ChatImageAsset`]），查看器要看原图，另走
//!   [`ChatFullImage`]：打开 / 翻到时才解，翻走 / 查看器关掉就放（见 `chat_image_cache`）。
//! - 缩略图（agent 看过的图片、用户附件）：[`ChatImageTile`]，同样只解显示框那么大。
//!
//! 批注（Annotate / Notes 面板）没做，见 `docs/plans/b5-progress.md`。

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};

use gpui::{
    App, AppContext as _, ClipboardItem, Context, Entity, ImageSource, InteractiveElement,
    IntoElement, ObjectFit, ParentElement, RenderOnce, Resource, SharedString,
    StatefulInteractiveElement, Styled, StyledImage as _, Window, div, img,
    prelude::FluentBuilder as _, px,
};
use mt_app_core::agent_session::ChatImageSrc;
use mt_ui::tooltip::TooltipExt as _;

use crate::i18n::{t, tr};
use crate::image_lightbox::{ImageLightbox, ImageLightboxEvent, LightboxActions, LightboxGallery};
use crate::notify::ToastKind;
use crate::ui;
use mt_ui::wave::WaveExt as _;

use super::AgentSessionView;
use super::chat_image_cache::{
    ChatFullImage, ChatImageAsset, ChatImageFit, ChatImageKey, natural_size, resource_is_svg,
};
use super::icons::{ICON_CHECK, ICON_COPY, ICON_EXTERNAL_LINK, ICON_IMAGE, icon};
use super::theme::{ChatTokens, ChatTypography};

/// 正文图片的最大显示高度（orca `max-h-96`）。
const MARKDOWN_IMAGE_MAX_H: f32 = 384.0;

/// 正文图片解码框的宽（逻辑像素）：正文列最宽 960（`ChatContentWidth::Wide`），铺满模式随面板，
/// 留到 1280；高由 [`MARKDOWN_IMAGE_MAX_H`] 封顶，正常比例的图都是按高缩。
const MARKDOWN_IMAGE_DECODE_W: f32 = 1280.0;

/// 点过「Load image」的网络图片地址（进程内记住，orca `approveRemoteChatImageUrl`）。
static APPROVED_REMOTE: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

fn remote_approved(url: &str) -> bool {
    APPROVED_REMOTE.lock().is_ok_and(|set| set.contains(url))
}

fn approve_remote(url: &str) {
    if let Ok(mut set) = APPROVED_REMOTE.lock() {
        set.insert(url.to_string());
    }
}

/// 查看器里的一张图。
#[derive(Clone, Debug, PartialEq)]
pub(super) struct MediaItem {
    pub resource: Resource,
    pub name: String,
    /// 本地原文件（下载时原样拷贝）。
    pub local: Option<PathBuf>,
}

impl MediaItem {
    pub fn local(path: PathBuf, name: String) -> Self {
        Self {
            resource: Resource::Path(Arc::from(path.as_path())),
            name,
            local: Some(path),
        }
    }

    fn remote(url: &str, name: String) -> Self {
        Self {
            resource: Resource::Uri(gpui::SharedUri::from(url.to_string())),
            name,
            local: None,
        }
    }

    fn is_svg(&self) -> bool {
        resource_is_svg(&self.resource)
    }
}

/// 丢掉查看器原图缓存里这张图的结果（多半是读不出来的那次），下次取图时重新读盘 / 拉取。
fn reread_image(resource: &Resource, cx: &mut App) {
    cx.remove_asset::<ChatFullImage>(resource);
    match resource {
        Resource::Path(path) => tracing::info!("[chat-image] 重读图片 {}", path.display()),
        _ => tracing::info!("[chat-image] 重新拉取图片"),
    }
}

/// 时间线里的一张缩略图（agent 看过的图片、用户附件）：只解显示框那么大的一份
/// （[`ChatImageAsset`]），铺满框、溢出裁掉。还在读 / 读不出来时什么都不画，框的底色由外层给。
///
/// 别退回 `img(path)`：gpui 的 `img()` 按原图尺寸整张解码、常驻不放（见 `chat_image_cache`）。
#[derive(IntoElement)]
pub(super) struct ChatImageTile {
    view: Entity<AgentSessionView>,
    resource: Resource,
    frame: gpui::Size<gpui::Pixels>,
}

impl ChatImageTile {
    /// `frame`：缩略图框的逻辑尺寸（与外层容器一致）。
    pub fn new(
        view: Entity<AgentSessionView>,
        path: &std::path::Path,
        frame: gpui::Size<gpui::Pixels>,
    ) -> Self {
        Self {
            view,
            resource: Resource::Path(Arc::from(path)),
            frame,
        }
    }
}

impl RenderOnce for ChatImageTile {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let key = ChatImageKey::new(
            self.resource,
            self.frame,
            ChatImageFit::Cover,
            window.scale_factor(),
        );
        let images = self.view.read(cx).chat_images.clone();
        match images.use_image(&key, window, cx) {
            Some(Ok(data)) => img(ImageSource::Render(data.image))
                .size_full()
                .object_fit(ObjectFit::Cover)
                .into_any_element(),
            _ => div().size_full().into_any_element(),
        }
    }
}

/// 查看器里「正在加载图片…」。
fn loading_status() -> SharedString {
    t("agentSession", "imageLoading").into()
}

/// 查看器里「预览不可用：名字」。
fn unavailable_status(item: &MediaItem) -> SharedString {
    let name = item.name.clone();
    tr!("agentSession", "imagePreviewUnavailable", name = name).into()
}

/// 正文里一张图片（时间线投影出来的）。
#[derive(Clone, Debug, PartialEq)]
pub(super) struct RowImage {
    pub alt: String,
    pub src: ChatImageSrc,
    /// 外面套的链接（点图开它）。
    pub href: Option<String>,
}

impl RowImage {
    fn label(&self) -> String {
        if !self.alt.trim().is_empty() {
            return self.alt.clone();
        }
        match &self.src {
            ChatImageSrc::Local(p) => p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            ChatImageSrc::RemoteHttps { url, .. } | ChatImageSrc::RemoteHttp { url, .. } => {
                url.rsplit('/').next().unwrap_or(url).to_string()
            }
            ChatImageSrc::Unsupported => String::new(),
        }
    }

    /// 能进查看器的那份（本地、或已获准的 https）。
    fn media_item(&self) -> Option<MediaItem> {
        match &self.src {
            ChatImageSrc::Local(p) => Some(MediaItem::local(p.clone(), self.label())),
            ChatImageSrc::RemoteHttps { url, .. } if remote_approved(url) => {
                Some(MediaItem::remote(url, self.label()))
            }
            _ => None,
        }
    }
}

/// 一组正文图片（并排、可换行），点开时画廊是这一组里能看的那几张。
pub(super) fn render_image_group(
    id_prefix: &str,
    images: &[RowImage],
    tokens: ChatTokens,
    typo: ChatTypography,
    view: Entity<AgentSessionView>,
) -> gpui::AnyElement {
    div()
        .w_full()
        .my(px(6.0))
        .flex()
        .flex_wrap()
        // 默认 stretch 会把矮的图拉到这一行最高那张的高度（B5 E2E）
        .items_start()
        .gap(px(8.0))
        .children(
            images
                .iter()
                .enumerate()
                .map(|(i, image)| ChatMarkdownImage {
                    id: SharedString::from(format!("{id_prefix}-img-{i}")),
                    image: image.clone(),
                    group: images.to_vec(),
                    tokens,
                    typo,
                    view: view.clone(),
                }),
        )
        .into_any_element()
}

#[derive(IntoElement)]
struct ChatMarkdownImage {
    id: SharedString,
    image: RowImage,
    /// 同组的全部图片（画廊）。
    group: Vec<RowImage>,
    tokens: ChatTokens,
    typo: ChatTypography,
    view: Entity<AgentSessionView>,
}

impl ChatMarkdownImage {
    /// 不支持的写法（`data:`、不是图片的文件）：只剩 alt 文字（orca 没有 `src` 时 `<span>{alt}</span>`，
    /// 没有 alt 就什么都不画）。
    fn unsupported(&self) -> gpui::AnyElement {
        let alt = self.image.alt.trim().to_string();
        div()
            .id(self.id.clone())
            .when(!alt.is_empty(), |el| {
                el.text_size(self.typo.ui_size())
                    .text_color(self.tokens.text_muted)
                    .child(alt)
            })
            .into_any_element()
    }

    /// 读不出来的图（R3#22，orca `ExpandableMarkdownImage` 在图没到手时）：弱色的图片图标 + 名字
    /// （alt / 文件名 /「图片」），悬停给原因；点了当场开查看器并重读一次 —— 读到了就看图（文件
    /// 后来生成了也认），还读不到查看器里画「预览不可用」（orca 灯箱里的 `Preview unavailable`）。
    ///
    /// 带图标、留一圈内边距：只有一两个字的 alt（`b`）光画字只有 9px 宽，很难点中、也很难悬停到。
    fn missing(&self, key: ChatImageKey, detail: String) -> gpui::AnyElement {
        let label = self.image.label();
        let label = if label.trim().is_empty() {
            t("agentSession", "imageFallbackName").to_string()
        } else {
            label
        };
        let tokens = self.tokens;
        let view = self.view.clone();
        let gallery: Vec<MediaItem> = self.group.iter().filter_map(RowImage::media_item).collect();
        let me = self.image.media_item();
        div()
            .id(self.id.clone())
            .debug_selector(|| "chat-image-missing".into())
            .max_w_full()
            .flex()
            .items_center()
            .gap(px(4.0))
            .px(px(4.0))
            .py(px(1.0))
            .rounded(px(4.0))
            .cursor_pointer()
            .text_size(self.typo.ui_size())
            .text_color(tokens.text_muted)
            .hover(move |s| s.bg(tokens.hover_bg))
            .wave_rounded(px(4.0))
            .tip(detail)
            .child(icon(ICON_IMAGE, 14.0, tokens.text_subtle))
            .child(div().min_w_0().truncate().child(label))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                // orca 打开灯箱时 `retryKey + 1`：丢掉缓存里的失败结果，重读一次（正文里画的那份
                // 与查看器里的原图各是一个缓存条目，两个都丢）
                cx.remove_asset::<ChatImageAsset>(&key);
                reread_image(&key.resource, cx);
                let Some(me) = me.clone() else {
                    return;
                };
                let index = gallery.iter().position(|g| *g == me).unwrap_or(0);
                let items = gallery.clone();
                view.update(cx, |this, cx| {
                    this.open_media_viewer(items, index, window, cx)
                });
            })
            .into_any_element()
    }

    /// 网络图片的闸卡（orca `NativeChatRemoteImageGate`）。
    fn gate(&self, url: &str, host: &str, https: bool, copied: bool) -> gpui::AnyElement {
        let tokens = self.tokens;
        let typo = self.typo;
        let view = self.view.clone();
        let alt = self.image.alt.trim().to_string();
        let url_load = url.to_string();
        let url_open = url.to_string();
        let url_copy = url.to_string();
        let action_button = |id: &str, label: SharedString| {
            div()
                .id(SharedString::from(format!("{}-{id}", self.id)))
                .flex()
                .items_center()
                .gap(px(4.0))
                .px(px(8.0))
                .py(px(2.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(tokens.border_soft)
                .cursor_pointer()
                .text_size(typo.xs_size())
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(tokens.text_strong)
                .hover(move |s| s.bg(tokens.hover_bg))
                .wave_rounded(px(6.0))
                .child(label)
        };
        let primary = if https {
            action_button("load", t("agentSession", "remoteImageLoad").into())
                .on_click(move |_, _window, cx| {
                    cx.stop_propagation();
                    approve_remote(&url_load);
                    view.update(cx, |_, cx| cx.notify());
                })
                .into_any_element()
        } else {
            action_button("open", t("agentSession", "remoteImageOpenBrowser").into())
                .child(icon(ICON_EXTERNAL_LINK, 12.0, tokens.text_muted))
                .on_click(move |_, _window, cx| {
                    cx.stop_propagation();
                    cx.open_url(&url_open);
                })
                .into_any_element()
        };
        let copy_tip = if copied {
            t("agentSession", "remoteImageCopied")
        } else {
            t("agentSession", "remoteImageCopyUrl")
        };
        let view_copy = self.view.clone();
        div()
            .id(self.id.clone())
            .max_w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .px(px(10.0))
            .py(px(6.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(tokens.border_soft)
            .bg(tokens.canvas_solid)
            .text_size(typo.xs_size())
            .text_color(tokens.text_subtle)
            .child(icon(ICON_IMAGE, 14.0, tokens.text_subtle))
            .child(
                div()
                    .flex()
                    .min_w_0()
                    .items_center()
                    .gap(px(6.0))
                    .when(!alt.is_empty(), |el| {
                        el.child(
                            div()
                                .max_w(px(224.0))
                                .truncate()
                                .text_color(tokens.text_body)
                                .child(alt.clone()),
                        )
                    })
                    .child(ui::mono(
                        div()
                            .truncate()
                            .text_size(typo.xxs_size())
                            .child(host.to_string()),
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(primary)
                    .child(
                        div()
                            .id(SharedString::from(format!("{}-copy", self.id)))
                            .size(px(24.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(6.0))
                            .cursor_pointer()
                            .hover(move |s| s.bg(tokens.hover_bg))
                            .wave_rounded(px(6.0))
                            .tip(copy_tip)
                            .child(icon(
                                if copied { ICON_CHECK } else { ICON_COPY },
                                14.0,
                                tokens.text_subtle,
                            ))
                            .on_click(move |_, _window, cx| {
                                cx.stop_propagation();
                                cx.write_to_clipboard(ClipboardItem::new_string(url_copy.clone()));
                                let key = format!("img-url:{url_copy}");
                                view_copy.update(cx, |this, cx| this.mark_message_copied(key, cx));
                            }),
                    ),
            )
            .into_any_element()
    }
}

impl RenderOnce for ChatMarkdownImage {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let copied = |url: &str, cx: &App| {
            self.view.read(cx).copied_msg_id.as_deref() == Some(format!("img-url:{url}").as_str())
        };
        let item = match &self.image.src {
            ChatImageSrc::Local(path) => MediaItem::local(path.clone(), self.image.label()),
            ChatImageSrc::RemoteHttps { url, host } => {
                if !remote_approved(url) {
                    return self.gate(url, host, true, copied(url, cx));
                }
                MediaItem::remote(url, self.image.label())
            }
            ChatImageSrc::RemoteHttp { url, host } => {
                return self.gate(url, host, false, copied(url, cx));
            }
            ChatImageSrc::Unsupported => return self.unsupported(),
        };
        // 只解显示需要的那么大（高封顶 384，见 `chat_image_cache`）；点开查看器时另解原图
        let key = ChatImageKey::new(
            item.resource.clone(),
            gpui::size(px(MARKDOWN_IMAGE_DECODE_W), px(MARKDOWN_IMAGE_MAX_H)),
            ChatImageFit::Contain,
            window.scale_factor(),
        );
        let images = self.view.read(cx).chat_images.clone();
        let data = match images.use_image(&key, window, cx) {
            Some(Ok(data)) => data,
            // 还在读：占一块，免得图到了把下面的正文整个顶下去太多
            None => {
                let tokens = self.tokens;
                return div()
                    .id(self.id.clone())
                    .w(px(160.0))
                    .h(px(96.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(tokens.border_soft)
                    .bg(tokens.muted_bg)
                    .into_any_element();
            }
            Some(Err(err)) => return self.missing(key, err.to_string()),
        };
        // 排版按原图尺寸（缩过的位图只决定清晰度）
        let natural = data.natural;
        let ratio = natural.width / natural.height;
        // 宽：原尺寸、以及高封顶 384 时的宽，取小；列更窄时 `max_w_full` 再压，高随比例走
        let width = natural.width.min(MARKDOWN_IMAGE_MAX_H * ratio);
        let tokens = self.tokens;
        let view = self.view.clone();
        let href = self
            .image
            .href
            .clone()
            .filter(|h| h.starts_with("http://") || h.starts_with("https://"));
        let gallery: Vec<MediaItem> = self.group.iter().filter_map(RowImage::media_item).collect();
        let me = self.image.media_item();
        let selector = self.id.to_string();
        let mut frame = div().id(self.id.clone());
        frame.style().aspect_ratio = Some(ratio);
        frame
            .debug_selector(move || selector)
            // 同一行几张图：不随行高拉伸、不被挤扁（高度只由宽 × 比例定；组容器另设 items_start）
            .flex_none()
            .w(px(width))
            .max_w_full()
            .rounded(px(6.0))
            .overflow_hidden()
            .border_1()
            .border_color(tokens.border_soft)
            .cursor_pointer()
            .wave_rounded(px(6.0))
            .tip(self.image.label())
            // 框上的选择器是按图定位的 id（B5 E2E 测试用）；「正文里有没有画成图」另挂在图本身上（B6b 测试用）
            .child(
                img(ImageSource::Render(data.image))
                    .debug_selector(|| "chat-image-frame".into())
                    .size_full()
                    .object_fit(ObjectFit::Contain),
            )
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                if let Some(href) = &href {
                    cx.open_url(href);
                    return;
                }
                let Some(me) = me.clone() else {
                    return;
                };
                let index = gallery.iter().position(|g| *g == me).unwrap_or(0);
                let items = gallery.clone();
                view.update(cx, |this, cx| {
                    this.open_media_viewer(items, index, window, cx)
                });
            })
            .into_any_element()
    }
}

/// 一块 ```mermaid 图（R3#40，复用文件预览的 mermaid 渲染：后台排版 + 栅格化、按配色缓存）。
/// 画好之前显示源码（orca `keepMermaidSourceWhilePending`），画不出来时显示源码并在下面补一行
/// 原因；画好后点开在查看器里放大。取图走 [`super::chat_image_cache::ViewImages::use_mermaid`]：
/// 会话自己的资源类型 + 记账，关标签时连缓存带纹理一起放（别退回直接 `use_asset::<MermaidAsset>`，
/// 那份从不放）。
pub(super) fn render_mermaid(
    id_prefix: &str,
    code: &Arc<str>,
    source: gpui::AnyElement,
    tokens: ChatTokens,
    typo: ChatTypography,
    view: Entity<AgentSessionView>,
) -> gpui::AnyElement {
    ChatMermaid {
        id: SharedString::from(format!("{id_prefix}-mermaid")),
        code: code.clone(),
        source,
        tokens,
        typo,
        view,
    }
    .into_any_element()
}

#[derive(IntoElement)]
struct ChatMermaid {
    id: SharedString,
    code: Arc<str>,
    source: gpui::AnyElement,
    tokens: ChatTokens,
    typo: ChatTypography,
    view: Entity<AgentSessionView>,
}

impl RenderOnce for ChatMermaid {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let key = crate::file_viewer::MermaidKey::with_background(
            &self.code,
            self.tokens.canvas_solid,
            cx,
        );
        let images = self.view.read(cx).chat_images.clone();
        match images.use_mermaid(&key, window, cx) {
            None => self.source,
            Some(Err(err)) => div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(self.source)
                .child(
                    div()
                        .text_size(self.typo.xs_size())
                        .text_color(self.tokens.text_muted)
                        .child(format!("{}: {err}", t("fileViewer", "mermaidRenderFailed"))),
                )
                .into_any_element(),
            Some(Ok(data)) => {
                let natural = natural_size(&data, true);
                let mut frame = div().id(self.id.clone());
                frame.style().aspect_ratio = Some(natural.width / natural.height);
                let view = self.view.clone();
                let image = data.clone();
                frame
                    .my(px(6.0))
                    .w(px(natural.width))
                    .max_w_full()
                    .rounded(px(6.0))
                    .overflow_hidden()
                    .border_1()
                    .border_color(self.tokens.border_soft)
                    .cursor_pointer()
                    .wave_rounded(px(6.0))
                    .child(
                        img(ImageSource::Render(data))
                            .size_full()
                            .object_fit(ObjectFit::Contain),
                    )
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        let image = image.clone();
                        view.update(cx, |this, cx| {
                            this.open_rendered_image(image, natural, "mermaid".into(), window, cx)
                        });
                    })
                    .into_any_element()
            }
        }
    }
}

impl AgentSessionView {
    /// 已经在手里的位图（Mermaid 图）直接进查看器：不进画廊，复制 / 下载存 PNG。
    pub(super) fn open_rendered_image(
        &mut self,
        data: Arc<gpui::RenderImage>,
        natural: gpui::Size<f32>,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_all_popovers();
        self.pending_media_nav = None;
        self.media_lightbox = None;
        self._media_sub = None;
        let lightbox = cx.new(|cx| {
            ImageLightbox::new(data, natural, false, window, cx)
                .with_actions(LightboxActions { name, source: None })
        });
        // 查看器画的就是时间线那份纹理：关标签时它若还在画退场，等它释放了再摘
        self.chat_images.note_mermaid_viewer(&lightbox);
        self.subscribe_media_lightbox(&lightbox, window, cx);
        self.media_items = Vec::new();
        self.media_lightbox = Some(lightbox);
        cx.notify();
    }

    fn subscribe_media_lightbox(
        &mut self,
        lightbox: &Entity<ImageLightbox>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self._media_sub = Some(cx.subscribe_in(
            lightbox,
            window,
            |this: &mut Self, _, event: &ImageLightboxEvent, window, cx| match event {
                // 只丢实体，不动正在跑的这条订阅（同文件预览）。原图等实体释放（退场播完）再放，
                // 见 `open_media_viewer` 里的 `observe_release`
                ImageLightboxEvent::Dismissed => {
                    this.media_lightbox = None;
                    this.pending_media_nav = None;
                    cx.notify();
                }
                ImageLightboxEvent::Navigate(target) => {
                    this.navigate_media_viewer(*target, true, window, cx);
                }
                ImageLightboxEvent::Copied => {
                    this.toast(
                        ToastKind::Info,
                        t("agentSession", "imageCopiedPng").to_string(),
                        cx,
                    );
                }
                ImageLightboxEvent::Saved(path) => {
                    let path = path.display().to_string();
                    this.toast(
                        ToastKind::Info,
                        tr!("agentSession", "imageSaved", path = path),
                        cx,
                    );
                }
                ImageLightboxEvent::ActionFailed(err) => {
                    let error = err.clone();
                    this.toast(
                        ToastKind::Error,
                        tr!("agentSession", "imageActionFailed", error = error),
                        cx,
                    );
                }
            },
        ));
    }

    /// 打开图片查看器（画廊 = `items`，从第 `index` 张开始）。在点击 / 事件回调里调，**当场就开**：
    /// 原图从查看器自己的资源缓存里取（`cx.fetch_asset::<ChatFullImage>`；时间线里画的是缩过的
    /// 那份，不能拿来放大看），已经解好就直接看；还在读先画「正在加载图片…」，由 render 订阅资源
    /// （[`Self::poll_pending_media`]），到了换上；读不出来画「预览不可用：名字」（orca 灯箱里的
    /// `Preview unavailable`），画廊照样能翻走。缺图那行点了先丢掉缓存里的失败结果再调这里，
    /// 走的是同一条「重读 → 订阅 → 换上」。
    ///
    /// 查看器看着哪张原图记在 `media_full` 上：翻走时放上一张，查看器实体释放（关掉后退场播完）
    /// 时放最后那张——不放的话每张点开看过的原图都整张常驻。
    ///
    /// ⚠️ 不能在这里调 `window.use_asset`：它只能在 request_layout / prepaint / paint 里调，
    /// 点击回调里调会 debug 断言失败、release 下拿错视图（B5 E2E 点图即崩）。
    pub(super) fn open_media_viewer(
        &mut self,
        items: Vec<MediaItem>,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(item) = items.get(index).cloned() else {
            return;
        };
        self.close_all_popovers();
        self.pending_media_nav = None;
        // 先清后建（理由见 `ImageLightbox::new`）
        self.media_lightbox = None;
        self._media_sub = None;
        let fetched = cx.fetch_asset::<ChatFullImage>(&item.resource);
        if matches!(fetched, Some(Ok(_))) {
            // 理由同 `navigate_media_viewer`：查看器读到了，时间线里这张的失败结果一起丢掉
            self.chat_images.reread_failed(&item.resource, cx);
        }
        let gallery = LightboxGallery {
            index,
            count: items.len(),
        };
        let actions = LightboxActions {
            name: item.name.clone(),
            source: item.local.clone(),
        };
        let lightbox = cx.new(|cx| {
            let lightbox = match &fetched {
                Some(Ok(data)) => ImageLightbox::new(
                    data.clone(),
                    natural_size(data, item.is_svg()),
                    !item.is_svg(),
                    window,
                    cx,
                ),
                Some(Err(_)) => ImageLightbox::placeholder(unavailable_status(&item), window, cx),
                None => ImageLightbox::placeholder(loading_status(), window, cx),
            };
            lightbox.with_gallery(gallery).with_actions(actions)
        });
        if fetched.is_none() {
            // 还在读：render 里订阅资源，到了换上图 / 改成「预览不可用」
            self.pending_media_nav = Some(index);
        }
        let lightbox_id = lightbox.entity_id();
        let shown = match &fetched {
            Some(Ok(data)) => Some(data.clone()),
            _ => None,
        };
        self.media_full.show(
            &lightbox,
            item.resource.clone(),
            shown.as_ref(),
            cx,
            Some(window),
        );
        // 关掉的查看器还要由离场托管层画完退场，等实体真放了再放它看着的原图
        cx.observe_release(&lightbox, move |this, _, cx| {
            this.media_full.forget(lightbox_id, cx, None);
            cx.notify();
        })
        .detach();
        self.subscribe_media_lightbox(&lightbox, window, cx);
        self.media_items = items;
        self.media_lightbox = Some(lightbox);
        cx.notify();
    }

    /// 画廊翻到第 `target` 张（查看器的 ←/→ 事件里调）：图解好了就换上；还在读先画「正在加载
    /// 图片…」，等 render 订阅到资源再换（理由同 [`Self::open_media_viewer`]）；读不出来画「预览
    /// 不可用」—— 都翻过去了，← → 不会卡在坏图上（orca 画廊翻到坏图显示 `Couldn't load …`）。
    ///
    /// `reread`：用户翻过来的（不是资源到了的补翻）时，之前读不出来的那张丢掉失败结果重读一次，
    /// 文件后来补上了翻到它也能看到；补翻不再重读，免得读不出来的图来回重读。
    fn navigate_media_viewer(
        &mut self,
        target: usize,
        reread: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(item) = self.media_items.get(target).cloned() else {
            return;
        };
        let Some(lightbox) = self.media_lightbox.clone() else {
            return;
        };
        let mut fetched = cx.fetch_asset::<ChatFullImage>(&item.resource);
        if reread && matches!(fetched, Some(Err(_))) {
            reread_image(&item.resource, cx);
            fetched = cx.fetch_asset::<ChatFullImage>(&item.resource);
        }
        let actions = LightboxActions {
            name: item.name.clone(),
            source: item.local.clone(),
        };
        let shown = match &fetched {
            Some(Ok(data)) => Some(data.clone()),
            _ => None,
        };
        // 查看器换图时摘掉上一张的像素格贴图：这里在窗口更新里（窗口被借出），要把它递进去，
        // 否则 `drop_image(.., None)` 摘不到当前窗口图集里的那份
        match fetched {
            Some(Ok(data)) => {
                self.pending_media_nav = None;
                // 查看器读到了：时间线里这张之前读不出来的那份（另一个缓存条目）也重读，
                // 文件后来补上的，关掉查看器正文里就是图
                if self.chat_images.reread_failed(&item.resource, cx) {
                    cx.notify();
                }
                let natural = natural_size(&data, item.is_svg());
                lightbox.update(cx, |lb, cx| {
                    lb.replace_image(
                        data,
                        natural,
                        !item.is_svg(),
                        target,
                        Some(actions),
                        window,
                        cx,
                    )
                });
            }
            None => {
                self.pending_media_nav = Some(target);
                lightbox.update(cx, |lb, cx| {
                    lb.show_status(loading_status(), target, Some(actions), window, cx)
                });
                cx.notify();
            }
            Some(Err(_)) => {
                self.pending_media_nav = None;
                lightbox.update(cx, |lb, cx| {
                    lb.show_status(unavailable_status(&item), target, Some(actions), window, cx)
                });
            }
        }
        // 记下查看器现在看的这张；翻走的那张没有查看器在看了就放（查看器上面刚 notify 过，
        // 下一帧重画，不会再画到它）
        self.media_full.show(
            &lightbox,
            item.resource.clone(),
            shown.as_ref(),
            cx,
            Some(window),
        );
    }

    /// render 里调：替查看器里还在等的那张图订阅资源（`use_asset` 让资源到了时重画本视图），
    /// 到了就推迟到这一帧画完之后（[`Self::retry_pending_media`]，事件上下文）再换上 ——
    /// 改查看器要通知别的实体，不放在排版阶段做。
    pub(super) fn poll_pending_media(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.pending_media_nav else {
            return;
        };
        let item = match (self.media_lightbox.as_ref(), self.media_items.get(target)) {
            (Some(_), Some(item)) => item,
            _ => {
                self.pending_media_nav = None;
                return;
            }
        };
        if window
            .use_asset::<ChatFullImage>(&item.resource, cx)
            .is_some()
        {
            cx.defer_in(window, |this, window, cx| {
                this.retry_pending_media(window, cx)
            });
        }
    }

    /// 补换还在等图的那一张（事件上下文；图到了才会走到这里）。
    fn retry_pending_media(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(target) = self.pending_media_nav.take() {
            self.navigate_media_viewer(target, false, window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use mt_app_core::agent_session::{
        AgentDriverKind, AgentSessionId, ComposerSubmission, DriverEvent, PermissionMode,
        TurnOutcome,
    };
    use mt_service::agent_session::{AgentSessionManager, CreateSessionRequest};

    use crate::store::AppStore;

    fn scratch_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mini-term-chat-images-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_png(path: &std::path::Path) {
        image::RgbaImage::from_pixel(4, 3, image::Rgba([0, 128, 255, 255]))
            .save_with_format(path, image::ImageFormat::Png)
            .unwrap();
    }

    fn setup<'a>(
        cx: &'a mut TestAppContext,
        root: &std::path::Path,
    ) -> (
        Entity<AgentSessionView>,
        &'a mut VisualTestContext,
        Arc<AgentSessionManager>,
        AgentSessionId,
    ) {
        let (store, mgr, id) = prepare(cx, root);
        let (view, vcx) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(id.clone(), store.clone(), mgr.clone(), window, cx)
        });
        (view, vcx, mgr, id)
    }

    /// 会话视图挂在一个宿主视图下面：宿主撤掉它就是「关标签」—— 视图最后一个强引用没了、真的
    /// 释放（`on_release`），窗口还在，能看图集。
    struct Host {
        child: Option<Entity<AgentSessionView>>,
    }

    impl gpui::Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().children(self.child.clone())
        }
    }

    #[allow(clippy::type_complexity)]
    fn setup_hosted<'a>(
        cx: &'a mut TestAppContext,
        root: &std::path::Path,
    ) -> (
        Entity<Host>,
        Entity<AgentSessionView>,
        &'a mut VisualTestContext,
        Arc<AgentSessionManager>,
        AgentSessionId,
    ) {
        let (store, mgr, id) = prepare(cx, root);
        let (host, vcx) = cx.add_window_view(|window, cx| Host {
            child: Some(cx.new(|cx| {
                AgentSessionView::new(id.clone(), store.clone(), mgr.clone(), window, cx)
            })),
        });
        let view = host.read_with(&*vcx, |h, _| h.child.clone().unwrap());
        (host, view, vcx, mgr, id)
    }

    fn prepare(
        cx: &mut TestAppContext,
        root: &std::path::Path,
    ) -> (Entity<AppStore>, Arc<AgentSessionManager>, AgentSessionId) {
        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);
        cx.update(crate::toast::init);
        cx.update(crate::menu::init);
        let root_str = root.to_string_lossy().into_owned();
        let config = mt_config::AppConfig {
            projects: vec![mt_config::ProjectConfig::new("p1", "img-proj", &root_str)],
            ..Default::default()
        };
        let store = cx.new(|cx| AppStore::git_test_store(config, cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));
        let mgr = store.read_with(cx, |s, _| s.agent_manager());
        let created = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::ClaudeStream,
            cwd: root.to_path_buf(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });
        (store, mgr, created.id)
    }

    fn start_turn(mgr: &Arc<AgentSessionManager>, id: &AgentSessionId, delta: &str) {
        mgr.apply_driver_events_batch(
            id,
            vec![
                DriverEvent::TurnStarted {
                    turn_id: "t-1".into(),
                    user_submission: Some(ComposerSubmission {
                        text: "看看图".into(),
                        attachments: vec![],
                        steer: false,
                        reply_to: None,
                    }),
                    now_ms: 1000,
                },
                DriverEvent::TextDelta {
                    item_id: "a-1".into(),
                    delta: delta.into(),
                },
            ],
        );
    }

    fn push_delta(mgr: &Arc<AgentSessionManager>, id: &AgentSessionId, delta: &str) {
        mgr.apply_driver_events_batch(
            id,
            vec![DriverEvent::TextDelta {
                item_id: "a-1".into(),
                delta: delta.into(),
            }],
        );
    }

    fn finish_turn(mgr: &Arc<AgentSessionManager>, id: &AgentSessionId) {
        mgr.apply_driver_events_batch(
            id,
            vec![DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Completed,
                error: None,
                cost_usd: None,
                now_ms: 2000,
            }],
        );
    }

    /// 刷行、画几帧，让后台读图的结果回到界面上。
    fn settle(vcx: &mut VisualTestContext, view: &Entity<AgentSessionView>) {
        for _ in 0..3 {
            vcx.update(|window, cx| {
                view.update(cx, |v, cx| v.refresh_rows_now(cx));
                let _ = window.draw(cx);
            });
            vcx.run_until_parked();
        }
    }

    /// 只让事件链路自己推进（不强刷行、不强制每帧重画）：脏了的窗口由测试平台在事件之后补画，
    /// 与真实应用「notify 了才重画」同一口径。
    fn pump(vcx: &mut VisualTestContext) {
        for _ in 0..3 {
            vcx.run_until_parked();
        }
    }

    /// 回复里三张图 `out/a.png` `out/b.png` `out/c.png`（相对会话 cwd），其中 `b` 不在盘上。
    fn three_image_reply<'a>(
        cx: &'a mut TestAppContext,
        tag: &str,
    ) -> (PathBuf, Entity<AgentSessionView>, &'a mut VisualTestContext) {
        let root = scratch_dir(tag);
        std::fs::create_dir_all(root.join("out")).unwrap();
        write_png(&root.join("out").join("a.png"));
        write_png(&root.join("out").join("c.png"));
        let (view, vcx, mgr, id) = setup(cx, &root);
        vcx.simulate_resize(gpui::size(px(900.0), px(760.0)));
        start_turn(
            &mgr,
            &id,
            "三张：\n\n![a](out/a.png)\n![b](out/b.png)\n![c](out/c.png)\n\n完。",
        );
        finish_turn(&mgr, &id);
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.refresh_rows_now(cx);
                cx.notify();
            })
        });
        pump(vcx);
        (root, view, vcx)
    }

    fn viewer(
        vcx: &mut VisualTestContext,
        view: &Entity<AgentSessionView>,
    ) -> Option<(Option<usize>, bool, Option<SharedString>)> {
        view.read_with(&*vcx, |v, cx| {
            v.media_lightbox.as_ref().map(|lb| {
                let lb = lb.read(cx);
                (lb.gallery_index(), lb.has_image(), lb.status_text())
            })
        })
    }

    fn unavailable(name: &str) -> SharedString {
        let name = name.to_string();
        tr!("agentSession", "imagePreviewUnavailable", name = name).into()
    }

    /// R3#22（预览版 E2E 阻塞项）：缺图画成「图标 + 名字」，点得中、悬停有原因；点了当场开查看器、
    /// 重读一次 —— 文件不在就在查看器里画「预览不可用」；把文件补上再点，重读到了就看图，正文里
    /// 也换成了图。全程只走真实的鼠标 / 键盘事件，不强刷。
    #[gpui::test]
    fn r3_22_缺图点名字开查看器_不在提示预览不可用_补上再点能看(
        cx: &mut TestAppContext,
    ) {
        let (root, view, vcx) = three_image_reply(cx, "missing");
        let label = vcx
            .debug_bounds("chat-image-missing")
            .expect("缺图画成名字");
        assert!(
            f32::from(label.size.width) >= 24.0 && f32::from(label.size.height) >= 18.0,
            "单字母 alt 也有够大的点击区：{label:?}"
        );
        assert_eq!(
            vcx.debug_bounds("chat-image-frame").map(|_| ()),
            Some(()),
            "另外两张照常画成图"
        );

        // 悬停：等满提示延迟后弹出原因
        vcx.simulate_mouse_move(label.center(), None, Modifiers::none());
        vcx.background_executor
            .advance_clock(mt_ui::tooltip::SHOW_DELAY + std::time::Duration::from_millis(100));
        pump(vcx);
        assert!(
            vcx.debug_bounds("mt-tooltip").is_some(),
            "悬停给出读不出来的原因"
        );

        // 文件还不在：点了当场开查看器，重读完画「预览不可用」
        vcx.simulate_click(label.center(), Modifiers::none());
        pump(vcx);
        assert_eq!(
            viewer(vcx, &view),
            Some((Some(1), false, Some(unavailable("b")))),
            "查看器开在 b 上，提示预览不可用"
        );
        assert!(
            vcx.debug_bounds("image-lightbox-status").is_some(),
            "提示画在查看器中间"
        );
        vcx.simulate_keystrokes("escape");
        pump(vcx);
        assert!(viewer(vcx, &view).is_none(), "Esc 关掉");

        // 补上文件再点：重读到了，查看器里是图，正文里那一行也换成了图
        write_png(&root.join("out").join("b.png"));
        let label = vcx
            .debug_bounds("chat-image-missing")
            .expect("补上之前仍是名字");
        vcx.simulate_click(label.center(), Modifiers::none());
        pump(vcx);
        assert_eq!(
            viewer(vcx, &view),
            Some((Some(1), true, None)),
            "重读到了：查看器里是 b 这张图"
        );
        assert!(
            vcx.debug_bounds("chat-image-missing").is_none(),
            "正文里也换成了图"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// R3#22（预览版 E2E 阻塞项）：画廊 ←/→ 翻到读不出来的那张不卡住 —— 画「预览不可用」、接着
    /// 能翻到后面的图；文件补上后再翻回来，重读一次就看得到。
    #[gpui::test]
    fn r3_22_画廊翻到坏图显示预览不可用_能接着翻_补上后翻回来能看(
        cx: &mut TestAppContext,
    ) {
        let (root, view, vcx) = three_image_reply(cx, "gallery");
        let key = view.read_with(&*vcx, |v, _| {
            v.cached_rows
                .iter()
                .rev()
                .find(|r| {
                    matches!(
                        r,
                        super::super::timeline::TimelineRow::AssistantMessage { .. }
                    )
                })
                .map(|r| mt_app_core::agent_session::KeyedRow::row_key(r).to_string())
                .unwrap()
        });
        let first: &'static str = Box::leak(format!("{key}-seg1-img-0").into_boxed_str());
        let a = vcx.debug_bounds(first).expect("第一张画成图");
        vcx.simulate_click(a.center(), Modifiers::none());
        pump(vcx);
        assert_eq!(viewer(vcx, &view), Some((Some(0), true, None)));

        vcx.simulate_keystrokes("right");
        pump(vcx);
        assert_eq!(
            viewer(vcx, &view),
            Some((Some(1), false, Some(unavailable("b")))),
            "翻到坏图：画预览不可用，不停在上一张"
        );
        vcx.simulate_keystrokes("right");
        pump(vcx);
        assert_eq!(
            viewer(vcx, &view),
            Some((Some(2), true, None)),
            "接着翻到坏图后面那张"
        );

        write_png(&root.join("out").join("b.png"));
        vcx.simulate_keystrokes("left");
        pump(vcx);
        assert_eq!(
            viewer(vcx, &view),
            Some((Some(1), true, None)),
            "补上后翻回来：重读一次就能看"
        );

        // 正文里那张也跟着重读了：关掉查看器就是图，不必再点一次缺图行（时间线画的是另一份
        // 资源，重读查看器那份时要一起丢掉它的失败结果）
        vcx.simulate_keystrokes("escape");
        pump(vcx);
        vcx.background_executor
            .advance_clock(std::time::Duration::from_secs(2));
        pump(vcx);
        assert!(viewer(vcx, &view).is_none());
        assert!(
            vcx.debug_bounds("chat-image-missing").is_none(),
            "正文里的 b 也换成了图"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// R3#20：流式中独占一行的图片那一行写完就画成图片，后面接着写的字照常长在下一段里。
    #[gpui::test]
    fn r3_20_流式中收尾的图片行就画成图片(cx: &mut TestAppContext) {
        let root = scratch_dir("stream");
        write_png(&root.join("a.png"));
        let (view, vcx, mgr, id) = setup(cx, &root);
        start_turn(&mgr, &id, "看图：\n\n![shot](a.pn");
        settle(vcx, &view);
        assert!(
            vcx.debug_bounds("chat-image-frame").is_none(),
            "那一行还在写：不切"
        );

        push_delta(&mgr, &id, "g)\n继续");
        settle(vcx, &view);
        assert!(
            vcx.debug_bounds("chat-image-frame").is_some(),
            "那一行写完了：画成图片"
        );

        push_delta(&mgr, &id, "写下去");
        settle(vcx, &view);
        assert!(vcx.debug_bounds("chat-image-frame").is_some());
        finish_turn(&mgr, &id);
        settle(vcx, &view);
        assert!(vcx.debug_bounds("chat-image-frame").is_some(), "定稿后照旧");

        // 点开正文里已经画出来的图进查看器（取图曾在点击回调里走 `use_asset`，画帧外调用会 panic）
        let frame = vcx.debug_bounds("chat-image-frame").unwrap();
        vcx.simulate_click(frame.center(), Modifiers::none());
        settle(vcx, &view);
        assert!(
            view.read_with(&*vcx, |v, _| v.media_lightbox.is_some()),
            "点图开查看器"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    // ─── 内存（2026-12：装机版跑 GUI 会话飙到 1~4 GB）────────────────────

    fn write_big_png(path: &std::path::Path, w: u32, h: u32) {
        image::RgbaImage::from_pixel(w, h, image::Rgba([200, 100, 50, 255]))
            .save_with_format(path, image::ImageFormat::Png)
            .unwrap();
    }

    fn refresh(vcx: &mut VisualTestContext, view: &Entity<AgentSessionView>) {
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.refresh_rows_now(cx);
                cx.notify();
            })
        });
        pump(vcx);
    }

    /// 视图登记过的图：key 与解出来的那份。
    fn timeline_images(
        vcx: &mut VisualTestContext,
        view: &Entity<AgentSessionView>,
    ) -> Vec<(ChatImageKey, super::super::chat_image_cache::ChatImage)> {
        let keys = view.read_with(&*vcx, |v, _| v.chat_images.used_keys());
        keys.into_iter()
            .map(|key| {
                let shown = vcx
                    .update(|_, cx| cx.fetch_asset::<ChatImageAsset>(&key))
                    .expect("解好了")
                    .expect("读得出来");
                (key, shown)
            })
            .collect()
    }

    /// 时间线里登记过的唯一一张图。
    fn only_timeline_image(
        vcx: &mut VisualTestContext,
        view: &Entity<AgentSessionView>,
    ) -> (ChatImageKey, super::super::chat_image_cache::ChatImage) {
        let mut all = timeline_images(vcx, view);
        assert_eq!(all.len(), 1, "只画了一张图");
        all.remove(0)
    }

    fn pixel_size(image: &gpui::RenderImage) -> (i32, i32) {
        let size = image.size(0);
        (size.width.0, size.height.0)
    }

    /// 测试窗口的倍率（测试平台是 2）：显示框按它折成设备像素。
    fn scale_factor(vcx: &mut VisualTestContext) -> f32 {
        vcx.update(|window, _| window.scale_factor())
    }

    /// 逻辑尺寸 → 设备像素（与 `ChatImageKey::new` 同一口径：向上取整）。
    fn dev(vcx: &mut VisualTestContext, w: f32, h: f32) -> (i32, i32) {
        let s = scale_factor(vcx);
        ((w * s).ceil() as i32, (h * s).ceil() as i32)
    }

    fn in_atlas(vcx: &mut VisualTestContext, image: &gpui::RenderImage) -> bool {
        vcx.update(|window, _| window.has_image_atlas_entry(image))
    }

    /// 没有哪条路按原图把这张整张解进 gpui 的 `img(path)` 缓存（旧实现就是这么常驻的）。
    fn no_full_decode(vcx: &mut VisualTestContext, res: &Resource) -> bool {
        !vcx.update(|_, cx| cx.has_asset::<gpui::ImgResourceLoader>(res))
    }

    /// agent 用 Read 看过的图（E2E 截图）在运行头下画成 96×72 缩略图：只解缩略图那么大
    /// （居中裁成框的比例再缩），不再按原图整张常驻。
    #[gpui::test]
    fn 看过的图片缩略图只解显示框大小(cx: &mut TestAppContext) {
        use mt_app_core::agent_session::{ToolCallMeta, ToolStatus};
        let root = scratch_dir("viewed");
        let shot = root.join("shot.png");
        write_big_png(&shot, 1600, 1000);
        let (view, vcx, mgr, id) = setup(cx, &root);
        vcx.simulate_resize(gpui::size(px(900.0), px(760.0)));
        start_turn(&mgr, &id, "先看看截图。");
        mgr.apply_driver_events_batch(
            &id,
            vec![
                DriverEvent::ToolStarted {
                    item_id: "tool-1".into(),
                    name: "Read".into(),
                    summary: "shot.png".into(),
                    input_json: "{}".into(),
                    file_diff: None,
                    started_at_ms: Some(1100),
                    parent_tool_use_id: None,
                },
                DriverEvent::ToolCompleted {
                    item_id: "tool-1".into(),
                    output_text: None,
                    file_diff: None,
                    status: ToolStatus::Completed,
                    exit_code: None,
                    duration_ms: Some(5),
                },
                DriverEvent::ToolMetaUpdated {
                    item_id: "tool-1".into(),
                    meta: ToolCallMeta {
                        output_images: vec![shot.to_string_lossy().into_owned()],
                        ..Default::default()
                    },
                },
            ],
        );
        // 回合还在跑：过程区展开着（结束后默认收起，运行行连缩略图一起不画）
        refresh(vcx, &view);

        let (key, shown) = only_timeline_image(vcx, &view);
        assert!(
            matches!(&key.resource, Resource::Path(p) if p.ends_with("shot.png")),
            "{:?}",
            key.resource
        );
        assert_eq!(
            pixel_size(&shown.image),
            dev(vcx, 96.0, 72.0),
            "刚好是框那么大"
        );
        assert_eq!(shown.natural, gpui::size(1600.0, 1000.0));
        assert!(in_atlas(vcx, &shown.image), "画出来了");
        assert!(no_full_decode(vcx, &key.resource));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 用户消息里的图片附件：80×80 方块缩略图只解那么大。
    #[gpui::test]
    fn 用户附件缩略图只解显示框大小(cx: &mut TestAppContext) {
        use mt_app_core::agent_session::MessageAttachment;
        let root = scratch_dir("attach");
        let shot = root.join("pasted.png");
        write_big_png(&shot, 1600, 1000);
        let (view, vcx, mgr, id) = setup(cx, &root);
        vcx.simulate_resize(gpui::size(px(900.0), px(760.0)));
        mgr.apply_driver_events_batch(
            &id,
            vec![DriverEvent::TurnStarted {
                turn_id: "t-1".into(),
                user_submission: Some(ComposerSubmission {
                    text: "看这张".into(),
                    attachments: vec![MessageAttachment::LocalImage {
                        name: "pasted.png".into(),
                        path: shot.to_string_lossy().into_owned(),
                    }],
                    steer: false,
                    reply_to: None,
                }),
                now_ms: 1000,
            }],
        );
        finish_turn(&mgr, &id);
        refresh(vcx, &view);

        let (key, shown) = only_timeline_image(vcx, &view);
        assert_eq!(pixel_size(&shown.image), dev(vcx, 80.0, 80.0));
        assert!(no_full_decode(vcx, &key.resource));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 输入框附件栏（粘贴 / 拖进来还没发的截图）：56px 方块只解那么大，不走 `img(path)`。
    #[gpui::test]
    fn 输入框附件栏缩略图只解显示框大小(cx: &mut TestAppContext) {
        use mt_app_core::agent_session::MessageAttachment;
        let root = scratch_dir("draft");
        let shot = root.join("clip.png");
        write_big_png(&shot, 1600, 1000);
        let (view, vcx, _mgr, _id) = setup(cx, &root);
        vcx.simulate_resize(gpui::size(px(900.0), px(760.0)));
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.attachments.push(MessageAttachment::LocalImage {
                    name: "clip.png".into(),
                    path: shot.to_string_lossy().into_owned(),
                });
                cx.notify();
            })
        });
        pump(vcx);
        pump(vcx);

        let (key, shown) = only_timeline_image(vcx, &view);
        assert!(
            matches!(&key.resource, Resource::Path(p) if p.ends_with("clip.png")),
            "{:?}",
            key.resource
        );
        let side = vcx.update(|window, _| f32::from(window.rem_size()) * 3.5);
        assert_eq!(pixel_size(&shown.image), dev(vcx, side, side));
        assert!(in_atlas(vcx, &shown.image), "附件卡里画出来了");
        assert!(no_full_decode(vcx, &key.resource));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 正文图片只解显示框那么大（高封顶 384），排版仍按原图比例；点开查看器另解原图，关掉（退场
    /// 播完、实体释放）后原图连纹理一起放掉，时间线那份留着。
    #[gpui::test]
    fn 正文图片按显示框解码_查看器原图关掉就放(cx: &mut TestAppContext) {
        let root = scratch_dir("shrink");
        std::fs::create_dir_all(root.join("out")).unwrap();
        write_big_png(&root.join("out").join("big.png"), 2000, 1200);
        let (view, vcx, mgr, id) = setup(cx, &root);
        vcx.simulate_resize(gpui::size(px(900.0), px(760.0)));
        start_turn(&mgr, &id, "看图：\n\n![big](out/big.png)\n\n完。");
        finish_turn(&mgr, &id);
        refresh(vcx, &view);

        let (key, shown) = only_timeline_image(vcx, &view);
        // 放进 1280×384 的框：正常比例按高缩
        let h = (384.0 * scale_factor(vcx)).ceil();
        assert_eq!(
            pixel_size(&shown.image),
            ((2000.0 * h / 1200.0).round() as i32, h as i32),
            "按高 384 缩"
        );
        assert_eq!(shown.natural, gpui::size(2000.0, 1200.0));
        assert!(no_full_decode(vcx, &key.resource));
        let frame = vcx.debug_bounds("chat-image-frame").expect("画成图");
        let ratio = f32::from(frame.size.width) / f32::from(frame.size.height);
        assert!(
            (ratio - 2000.0 / 1200.0).abs() < 0.05,
            "框按原图比例：{frame:?}"
        );

        // 点开查看器：另解原图，整张
        let res = key.resource.clone();
        vcx.simulate_click(frame.center(), Modifiers::none());
        pump(vcx);
        assert_eq!(viewer(vcx, &view), Some((None, true, None)), "查看器里是图");
        let full = vcx
            .update(|_, cx| cx.fetch_asset::<ChatFullImage>(&res))
            .expect("原图解好了")
            .expect("读得出来");
        assert_eq!(pixel_size(&full), (2000, 1200));
        assert!(in_atlas(vcx, &full), "查看器画出了原图");
        assert_eq!(
            view.read_with(&*vcx, |v, _| v.media_full.resources()),
            vec![res.clone()]
        );

        // Esc 关掉：退场播完、查看器实体释放后，原图连纹理放掉；时间线里那份还在（标签没关）
        vcx.simulate_keystrokes("escape");
        pump(vcx);
        vcx.background_executor
            .advance_clock(std::time::Duration::from_secs(2));
        pump(vcx);
        assert!(view.read_with(&*vcx, |v, _| v.media_lightbox.is_none()));
        assert!(
            view.read_with(&*vcx, |v, _| v.media_full.resources())
                .is_empty(),
            "查看器实体释放后不再记着原图"
        );
        assert!(
            !vcx.update(|_, cx| cx.has_asset::<ChatFullImage>(&res)),
            "原图从缓存里放掉"
        );
        assert!(!in_atlas(vcx, &full), "原图的纹理也摘了");
        assert!(vcx.update(|_, cx| cx.has_asset::<ChatImageAsset>(&key)));
        assert!(in_atlas(vcx, &shown.image), "时间线那份还在画");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 关标签：会话视图最后一个强引用没了、真的释放，时间线与输入框附件栏里画过的图连缓存带纹理
    /// 一起放掉（释放挂在视图的 `on_release` 上，这里走真的释放，不手动调）。
    #[gpui::test]
    fn 关标签_视图释放后画过的图连纹理一起放(cx: &mut TestAppContext) {
        use mt_app_core::agent_session::MessageAttachment;
        let root = scratch_dir("release");
        std::fs::create_dir_all(root.join("out")).unwrap();
        write_big_png(&root.join("out").join("big.png"), 2000, 1200);
        let draft = root.join("draft.png");
        write_big_png(&draft, 1600, 1000);
        let (host, view, vcx, mgr, id) = setup_hosted(cx, &root);
        vcx.simulate_resize(gpui::size(px(900.0), px(760.0)));
        start_turn(&mgr, &id, "看图：\n\n![big](out/big.png)\n\n完。");
        finish_turn(&mgr, &id);
        vcx.update(|_, cx| {
            view.update(cx, |v, _| {
                v.attachments.push(MessageAttachment::LocalImage {
                    name: "draft.png".into(),
                    path: draft.to_string_lossy().into_owned(),
                })
            })
        });
        refresh(vcx, &view);
        pump(vcx);

        let images = timeline_images(vcx, &view);
        assert_eq!(images.len(), 2, "正文一张 + 输入框一张");
        for (_, shown) in &images {
            assert!(in_atlas(vcx, &shown.image), "画过、进了图集");
        }

        let weak = view.downgrade();
        drop(view);
        vcx.update(|_, cx| {
            host.update(cx, |h, cx| {
                h.child = None;
                cx.notify();
            })
        });
        pump(vcx);
        // 实体的引用数在重画时归零，`on_release` 要到下一次 flush 才跑
        vcx.update(|_, _| {});
        assert!(weak.upgrade().is_none(), "视图确实释放了（没有别处强持有）");
        for (key, shown) in &images {
            assert!(
                !vcx.update(|_, cx| cx.has_asset::<ChatImageAsset>(key)),
                "缓存条目放掉：{:?}",
                key.resource
            );
            assert!(
                !in_atlas(vcx, &shown.image),
                "纹理也摘了：{:?}",
                key.resource
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 回复里一张 mermaid 图，刷到画出来为止，返回 key 与位图。
    fn drawn_mermaid(
        vcx: &mut VisualTestContext,
        view: &Entity<AgentSessionView>,
    ) -> (crate::file_viewer::MermaidKey, Arc<gpui::RenderImage>) {
        use super::super::chat_image_cache::ChatMermaidAsset;
        for _ in 0..20 {
            settle(vcx, view);
            let keys = view.read_with(&*vcx, |v, _| v.chat_images.used_mermaid_keys());
            if let Some(key) = keys.first().cloned()
                && let Some(Ok(image)) =
                    vcx.update(|_, cx| cx.fetch_asset::<ChatMermaidAsset>(&key))
            {
                settle(vcx, view);
                return (key, image);
            }
        }
        panic!("mermaid 没画出来");
    }

    fn release_hosted(
        vcx: &mut VisualTestContext,
        host: &Entity<Host>,
        view: Entity<AgentSessionView>,
    ) {
        let weak = view.downgrade();
        drop(view);
        vcx.update(|_, cx| {
            host.update(cx, |h, cx| {
                h.child = None;
                cx.notify();
            })
        });
        pump(vcx);
        // 实体的引用数在重画时归零，`on_release` 要到下一次 flush 才跑
        vcx.update(|_, _| {});
        pump(vcx);
        assert!(weak.upgrade().is_none(), "视图确实释放了（没有别处强持有）");
    }

    /// 一条带 mermaid 图的回复。每个测试用自己的图：持有账本是进程级的，并行跑的测试画同一张
    /// 就成了两个持有者，谁都放不掉。
    fn mermaid_reply(tag: &str) -> String {
        format!("画图：\n\n```mermaid\ngraph TD\n    A[开始 {tag}] --> B[结束]\n```\n\n完。")
    }

    /// 正文 mermaid 图（2026-12：30 张流程图的会话翻一遍内存 +140 MB、显存 +250 MB，关标签一点
    /// 不退）：会话用自己的资源类型，关标签时连缓存带纹理一起放；文件预览那边恰好也要了同一个
    /// key 的条目不受影响（两边曾共用 `MermaidAsset`，所以一直不敢放）。
    #[gpui::test]
    fn 关标签_mermaid图连纹理一起放_不碰文件预览那份(cx: &mut TestAppContext) {
        use super::super::chat_image_cache::ChatMermaidAsset;
        use crate::file_viewer::MermaidAsset;
        let root = scratch_dir("mermaid-release");
        let (host, view, vcx, mgr, id) = setup_hosted(cx, &root);
        vcx.simulate_resize(gpui::size(px(900.0), px(760.0)));
        start_turn(&mgr, &id, &mermaid_reply("release"));
        finish_turn(&mgr, &id);
        let (key, image) = drawn_mermaid(vcx, &view);
        assert!(in_atlas(vcx, &image), "画过、进了图集");
        assert!(
            !vcx.update(|_, cx| cx.has_asset::<MermaidAsset>(&key)),
            "会话不再往文件预览的缓存里挂"
        );
        // 文件预览恰好也要了同一个 key：两边各一份条目
        let _ = vcx.update(|_, cx| cx.fetch_asset::<MermaidAsset>(&key));
        pump(vcx);

        release_hosted(vcx, &host, view);
        assert!(
            !vcx.update(|_, cx| cx.has_asset::<ChatMermaidAsset>(&key)),
            "会话那份缓存条目放掉"
        );
        assert!(!in_atlas(vcx, &image), "纹理也摘了");
        assert!(
            vcx.update(|_, cx| cx.has_asset::<MermaidAsset>(&key)),
            "文件预览那份不碰"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 点开 mermaid 图进查看器（查看器画的就是时间线那份纹理）后直接关标签：查看器跟着释放后
    /// 照样放干净，不留条目、不留纹理。
    #[gpui::test]
    fn 开着mermaid查看器关标签_查看器走后照样放干净(cx: &mut TestAppContext) {
        use super::super::chat_image_cache::ChatMermaidAsset;
        let root = scratch_dir("mermaid-viewer");
        let (host, view, vcx, mgr, id) = setup_hosted(cx, &root);
        vcx.simulate_resize(gpui::size(px(900.0), px(760.0)));
        start_turn(&mgr, &id, &mermaid_reply("viewer"));
        finish_turn(&mgr, &id);
        let (key, image) = drawn_mermaid(vcx, &view);
        let natural = natural_size(&image, true);
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.open_rendered_image(image.clone(), natural, "mermaid".into(), window, cx)
            })
        });
        pump(vcx);
        assert!(view.read_with(&*vcx, |v, _| v.media_lightbox.is_some()));
        assert!(in_atlas(vcx, &image));

        release_hosted(vcx, &host, view);
        vcx.background_executor
            .advance_clock(std::time::Duration::from_secs(2));
        pump(vcx);
        vcx.update(|_, _| {});
        assert!(
            !vcx.update(|_, cx| cx.has_asset::<ChatMermaidAsset>(&key)),
            "查看器走了：缓存条目放掉"
        );
        assert!(!in_atlas(vcx, &image), "纹理也摘了");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 查看器画廊翻页：翻走的那张原图连纹理当场放，只留正在看的那张。
    #[gpui::test]
    fn 查看器翻页时放掉翻走的原图(cx: &mut TestAppContext) {
        let (root, view, vcx) = three_image_reply(cx, "flip");
        let key = view.read_with(&*vcx, |v, _| {
            v.cached_rows
                .iter()
                .rev()
                .find(|r| {
                    matches!(
                        r,
                        super::super::timeline::TimelineRow::AssistantMessage { .. }
                    )
                })
                .map(|r| mt_app_core::agent_session::KeyedRow::row_key(r).to_string())
                .unwrap()
        });
        let first: &'static str = Box::leak(format!("{key}-seg1-img-0").into_boxed_str());
        let a = vcx.debug_bounds(first).expect("第一张画成图");
        vcx.simulate_click(a.center(), Modifiers::none());
        pump(vcx);
        assert_eq!(viewer(vcx, &view), Some((Some(0), true, None)));
        let held = view.read_with(&*vcx, |v, _| v.media_full.resources());
        assert_eq!(held.len(), 1);
        let res_a = held[0].clone();
        assert!(
            matches!(&res_a, Resource::Path(p) if p.ends_with("a.png")),
            "{res_a:?}"
        );
        // （4×3 的小图在查看器里放大到像素格档，画的是像素格贴图不是原图本身，这里不看图集）

        // 翻到第二张（读不出来）：第一张的原图放掉，只记着正在看的这张
        vcx.simulate_keystrokes("right");
        pump(vcx);
        assert!(
            !vcx.update(|_, cx| cx.has_asset::<ChatFullImage>(&res_a)),
            "翻走的那张放掉"
        );
        let held = view.read_with(&*vcx, |v, _| v.media_full.resources());
        assert_eq!(held.len(), 1);
        assert!(
            matches!(&held[0], Resource::Path(p) if p.ends_with("b.png")),
            "{held:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
