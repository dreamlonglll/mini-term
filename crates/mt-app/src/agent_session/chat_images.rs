//! 会话里的图片：正文里独占一行的 Markdown 图片（R3#20）、网络图片加载闸（R3#21）与
//! 图片查看器 / 画廊（R2#24、R3#22 / #23 第一阶段）。
//!
//! - 本地 / 工作区图片：`max-h 384px`、6px 圆角、细描边，点开查看器；套了网址链接的点开网址。
//!   读不出来的画成一行弱色名字，点了重读一次（R3#22）；流式中那一行写完就画（R3#20）。
//! - 网络图片：`https` 先画一张闸卡（图片图标 + alt + 等宽主机名 +「Load image」+ 复制地址），
//!   点过的地址进程内记住、之后自动显示；`http` 不在应用里拉，只给「Open in browser」。
//!   字节经进程级 `PreviewHttpClient`（10s 超时、32MB 上限）拉回。
//! - 查看器：[`crate::image_lightbox::ImageLightbox`] 加画廊（←/→、「1 / 3」）与复制成 PNG、下载。
//!   位图取的是时间线里 `img()` 已经解好的同一份（`ImgResourceLoader` 资源缓存），不重新解码。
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

use super::AgentSessionView;
use super::icons::{ICON_CHECK, ICON_COPY, ICON_EXTERNAL_LINK, ICON_IMAGE, icon};
use super::theme::{ChatTokens, ChatTypography};

/// 正文图片的最大显示高度（orca `max-h-96`）。
const MARKDOWN_IMAGE_MAX_H: f32 = 384.0;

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
        let name = match &self.resource {
            Resource::Path(p) => p.to_string_lossy().to_ascii_lowercase(),
            Resource::Uri(u) => u.to_string().to_ascii_lowercase(),
            Resource::Embedded(e) => e.to_string().to_ascii_lowercase(),
        };
        name.split(['?', '#'])
            .next()
            .is_some_and(|n| n.ends_with(".svg"))
    }
}

/// 位图的原始逻辑尺寸（svg 那条路按 `SMOOTH_SVG_SCALE_FACTOR` 栅格化，除回去；口径同文件预览）。
fn natural_size(data: &gpui::RenderImage, is_svg: bool) -> gpui::Size<f32> {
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

    /// 读不出来的图（R3#22，orca `ExpandableMarkdownImage` 在图没到手时）：一行弱色的名字
    /// （alt / 文件名 /「图片」），悬停给原因；点了重读一次再开查看器 —— 读到了就看图（文件
    /// 后来生成了也认），还读不到 toast「预览不可用」（orca 的灯箱里画 `Preview unavailable`）。
    fn missing(&self, resource: Resource, detail: String) -> gpui::AnyElement {
        let label = self.image.label();
        let label = if label.trim().is_empty() {
            t("agentSession", "imageFallbackName").to_string()
        } else {
            label
        };
        let view = self.view.clone();
        let gallery: Vec<MediaItem> = self.group.iter().filter_map(RowImage::media_item).collect();
        let me = self.image.media_item();
        div()
            .id(self.id.clone())
            .debug_selector(|| "chat-image-missing".into())
            .max_w_full()
            .cursor_pointer()
            .text_size(self.typo.ui_size())
            .text_color(self.tokens.text_muted)
            .tip(detail)
            .child(label)
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                // orca 打开灯箱时 `retryKey + 1`：丢掉缓存里的失败结果，重读一次
                cx.remove_asset::<gpui::ImgResourceLoader>(&resource);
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
        let resource = item.resource.clone();
        let data = match window.use_asset::<gpui::ImgResourceLoader>(&resource, cx) {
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
            Some(Err(err)) => return self.missing(resource, err.to_string()),
        };
        let natural = natural_size(&data, item.is_svg());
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
            .tip(self.image.label())
            // 框上的选择器是按图定位的 id（B5 E2E 测试用）；「正文里有没有画成图」另挂在图本身上（B6b 测试用）
            .child(
                img(ImageSource::Render(data))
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

/// 一块 ```mermaid 图（R3#40，复用文件预览的 [`crate::file_viewer::MermaidAsset`]：后台排版 +
/// 栅格化、按配色缓存）。画好之前显示源码（orca `keepMermaidSourceWhilePending`），画不出来时
/// 显示源码并在下面补一行原因；画好后点开在查看器里放大。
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
        match window.use_asset::<crate::file_viewer::MermaidAsset>(&key, cx) {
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
        self.pending_media = None;
        self.media_lightbox = None;
        self._media_sub = None;
        let lightbox = cx.new(|cx| {
            ImageLightbox::new(data, natural, false, window, cx)
                .with_actions(LightboxActions { name, source: None })
        });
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
            |this: &mut Self, _, event: &ImageLightboxEvent, _window, cx| match event {
                // 只丢实体，不动正在跑的这条订阅（同文件预览）
                ImageLightboxEvent::Dismissed => {
                    this.media_lightbox = None;
                    this.pending_media = None;
                    this.pending_media_nav = None;
                    cx.notify();
                }
                ImageLightboxEvent::Navigate(target) => {
                    this.navigate_media_viewer(*target, cx);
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

    /// 打开图片查看器（画廊 = `items`，从第 `index` 张开始）。在点击 / 事件回调里调：
    /// 位图从资源缓存里取（`cx.fetch_asset`，与 `img()` 同一份），已经解好就当场开；还没解好先记下，
    /// 由 render 订阅资源（[`Self::poll_pending_media`]），到了再开；读不出来 toast「预览不可用」。
    /// 缺图那行点了先 `remove_asset` 丢掉缓存里的失败结果再调这里，于是走的是同一条「重读 → 订阅 → 再开」。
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
        match cx.fetch_asset::<gpui::ImgResourceLoader>(&item.resource) {
            Some(Ok(data)) => {
                self.pending_media = None;
                // 先清后建（理由见 `ImageLightbox::new`）
                self.media_lightbox = None;
                self._media_sub = None;
                let natural = natural_size(&data, item.is_svg());
                let count = items.len();
                let actions = LightboxActions {
                    name: item.name.clone(),
                    source: item.local.clone(),
                };
                let lightbox = cx.new(|cx| {
                    ImageLightbox::new(data, natural, !item.is_svg(), window, cx)
                        .with_gallery(LightboxGallery { index, count })
                        .with_actions(actions)
                });
                self.subscribe_media_lightbox(&lightbox, window, cx);
                self.media_items = items;
                self.media_lightbox = Some(lightbox);
            }
            // 还在读：render 里订阅资源，到了再开
            None => self.pending_media = Some((items, index)),
            // 读不出来（orca 灯箱里画 `Preview unavailable`）
            Some(Err(_)) => {
                self.pending_media = None;
                let name = item.name.clone();
                self.toast(
                    ToastKind::Info,
                    tr!("agentSession", "imagePreviewUnavailable", name = name),
                    cx,
                );
            }
        }
        cx.notify();
    }

    /// 画廊翻到第 `target` 张（查看器的 ←/→ 事件里调）：图解好了就换上，没解好先记下等
    /// render 订阅到资源再翻（理由同 [`Self::open_media_viewer`]）。
    fn navigate_media_viewer(&mut self, target: usize, cx: &mut Context<Self>) {
        let Some(item) = self.media_items.get(target).cloned() else {
            return;
        };
        let Some(lightbox) = self.media_lightbox.clone() else {
            return;
        };
        match cx.fetch_asset::<gpui::ImgResourceLoader>(&item.resource) {
            Some(Ok(data)) => {
                self.pending_media_nav = None;
                let natural = natural_size(&data, item.is_svg());
                let actions = LightboxActions {
                    name: item.name.clone(),
                    source: item.local.clone(),
                };
                lightbox.update(cx, |lb, cx| {
                    lb.replace_image(data, natural, !item.is_svg(), target, Some(actions), cx)
                });
            }
            None => {
                self.pending_media_nav = Some(target);
                cx.notify();
            }
            // 画廊翻到读不出来的那张：原图留着，说一声（不然按 ← → 像没反应）
            Some(Err(_)) => {
                self.pending_media_nav = None;
                let name = item.name.clone();
                self.toast(
                    ToastKind::Info,
                    tr!("agentSession", "imagePreviewUnavailable", name = name),
                    cx,
                );
            }
        }
    }

    /// render 里调：替还在等图的查看器订阅资源（`use_asset` 让资源到了时重画本视图），
    /// 到了就推迟到这一帧画完之后（[`Self::retry_pending_media`]，事件上下文）再开 / 再翻 ——
    /// 建查看器要抢焦点、建实体，不放在排版阶段做。
    pub(super) fn poll_pending_media(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut due = false;
        if let Some((items, index)) = &self.pending_media {
            match items.get(*index) {
                Some(item) => {
                    due |= window
                        .use_asset::<gpui::ImgResourceLoader>(&item.resource, cx)
                        .is_some();
                }
                None => self.pending_media = None,
            }
        }
        if let Some(target) = self.pending_media_nav {
            match self.media_items.get(target) {
                Some(item) => {
                    due |= window
                        .use_asset::<gpui::ImgResourceLoader>(&item.resource, cx)
                        .is_some();
                }
                None => self.pending_media_nav = None,
            }
        }
        if due {
            cx.defer_in(window, |this, window, cx| {
                this.retry_pending_media(window, cx)
            });
        }
    }

    /// 补开 / 补翻还在等图的查看器（事件上下文；图到了才会走到这里）。
    fn retry_pending_media(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((items, index)) = self.pending_media.take() {
            self.open_media_viewer(items, index, window, cx);
        }
        if let Some(target) = self.pending_media_nav.take() {
            self.navigate_media_viewer(target, cx);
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
        let id = created.id.clone();
        let (view, vcx) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
        });
        (view, vcx, mgr, id)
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

    /// R3#22：读不出来的图画成一行弱色名字（不是带边框的小标签）；点了重读一次 —— 还读不到不开
    /// 查看器，文件补上后再点就开。
    #[gpui::test]
    fn r3_22_缺图显示名字_点了重读_文件补上后能开查看器(
        cx: &mut TestAppContext,
    ) {
        let root = scratch_dir("missing");
        let (view, vcx, mgr, id) = setup(cx, &root);
        start_turn(&mgr, &id, "看图：\n\n![shot](shot.png)\n\n完。");
        finish_turn(&mgr, &id);
        settle(vcx, &view);

        let label = vcx
            .debug_bounds("chat-image-missing")
            .expect("缺图画成名字");
        assert!(vcx.debug_bounds("chat-image-frame").is_none());
        vcx.simulate_click(label.center(), Modifiers::none());
        settle(vcx, &view);
        assert!(
            view.read_with(&*vcx, |v, _| v.media_lightbox.is_none()
                && v.pending_media.is_none()),
            "还读不到：不开查看器（toast 预览不可用）"
        );

        write_png(&root.join("shot.png"));
        let label = vcx
            .debug_bounds("chat-image-missing")
            .expect("文件补上之前仍是名字");
        vcx.simulate_click(label.center(), Modifiers::none());
        settle(vcx, &view);
        assert!(
            view.read_with(&*vcx, |v, _| v.media_lightbox.is_some()),
            "重读到了：开查看器"
        );
        assert!(
            vcx.debug_bounds("chat-image-frame").is_some(),
            "正文里换成了图"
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
}
