//! Markdown / HTML 预览的渲染:[`FileViewer`] 的另一半 `impl`(分块缓存、虚拟化
//! 列表、自绘图片 / 表格 / mermaid、链接处置),外加几件无状态的渲染辅助。
//! 纯逻辑在 [`super::markdown`];不可信输入先过 [`super::sanitize`]。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, LazyLock};
use std::time::Instant;

use gpui::{
    App, AppContext, ClickEvent, Context, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Resource, StatefulInteractiveElement, Styled, StyledImage as _, WeakEntity,
    Window, div, img, list, prelude::FluentBuilder as _, px,
};
use gpui_component::ActiveTheme as _;
use gpui_component::scroll::Scrollbar;
use gpui_component::text::{
    InlineElement, InlineRenderContext, MarkdownExtensions, MarkdownNode, MarkdownParseContext,
    MarkdownPlugin, TextView, TextViewStyle, markdown_ast,
};
use mt_ui::tooltip::TooltipExt as _;

use super::code_copy::{code_copy_actions, reserve_code_actions_space};
use super::file_kind::file_name_of;
use super::html_urls::rewrite_html_urls;
use super::images::{
    local_image_resource, md_image_resources, release_viewer_images, remote_image_resource,
};
use super::markdown::{
    LinkAction, MdAlign, MdBlock, MdDefinitionsCache, MdHeading, MdImage, MdImageSrc, MdSegment,
    MdTable, block_has_anchor, block_top_margin, classify_link, column_weights,
    image_needs_definitions, is_plain_cell, markdown_image_from_node, parse_pure_html_images,
    parse_single_html_img, resolve_image_src, rewrite_md_image_urls, split_md_document,
    split_top_level_image_paragraph,
};
use super::mermaid::{MermaidAsset, MermaidError, MermaidKey, release_mermaid_assets};
use super::sanitize::sanitize_remote_markdown;
use super::view_motion::{outline_offset, outline_tween};
use super::{DocumentSource, FileViewer};
use crate::i18n::t;
use crate::image_lightbox::{ImageLightbox, ImageLightboxEvent};
use crate::prompt::{Confirm, show_alert};
use crate::ui;
use mt_ui::wave::WaveExt as _;

/// markdown 预览的分块缓存。key 是「源码 + 所在目录」,两者都没变就复用。
///
/// 有它是因为**滚动一次就是整个视图重 render 一遍**(`gpui::list` 的滚轮处理
/// 改完位置就 notify 当前 view),而 [`split_md_document`] 与
/// [`rewrite_md_image_urls`] 都是全文逐字符扫描 —— 一份 40 KB 的文档每帧
/// 重切一次纯属白烧。缓存的是**分块结果**,不是元素:视口附近的块每帧照建
/// (gpui 的 retained 边界在 Element 那一层,不在这里)。
pub(super) struct MdCache {
    source: String,
    base_dir: PathBuf,
    local_resources: bool,
    /// 分块代次:每重切一次 +1。[`FileViewer::sync_md_list`] 靠它知道「块的
    /// 内容变了、量过的高度全作废」—— 只比块数不够,改一段话块数不变
    generation: u64,
    /// `(块顶间距, 块)`。`Rc` 让 [`FileViewer::render_md_item`] 拿完就撒手,
    /// 不必攥着 `RefCell` 的借用穿过整段渲染
    blocks: Rc<Vec<(f32, MdBlock)>>,
    /// 目录栏的条目(顶层标题 → 块号),与分块同一次解析得出
    outline: Rc<Vec<MdHeading>>,
}

/// 标题少于这么多条就不出目录栏(也不出工具栏的「目录」按钮):只有一个大标题的
/// 文档,目录里那一行什么也导航不了,白占一栏宽。
const MD_OUTLINE_MIN_HEADINGS: usize = 2;

/// 目录栏宽度。按 13px 字号能放下约 16 个汉字,再长的截断、悬停看全文。
const MD_OUTLINE_WIDTH: f32 = 248.0;

/// 目录栏开着没有(配置里的跨页签开关,缺省开)。
pub(super) fn md_outline_visible(cx: &App) -> bool {
    crate::store::AppStore::try_global(cx)
        .and_then(|store| store.read(cx).config().md_outline_visible)
        .unwrap_or(true)
}

/// 与组件库无回调时的默认口径一致:左/中键、键盘、非长按触摸才算「点开」。
fn is_primary_link_click(event: &ClickEvent) -> bool {
    match event {
        ClickEvent::Mouse(click) => {
            matches!(
                click.up.button,
                gpui::MouseButton::Left | gpui::MouseButton::Middle
            )
        }
        ClickEvent::Keyboard(_) => true,
        ClickEvent::Touch(click) => !click.long_press,
    }
}

/// 一个格子的内容元素:纯文字走快路,其余仍逐格按 markdown 渲染。
#[allow(clippy::too_many_arguments)]
fn render_md_cell(
    seg_ix: usize,
    row_ix: usize,
    col_ix: usize,
    cell: &str,
    style: &TextViewStyle,
    md_extensions: Option<&MarkdownExtensions>,
    _window: &mut Window,
    _cx: &mut App,
) -> gpui::AnyElement {
    let id = gpui::SharedString::from(format!("md-tbl-{seg_ix}-{row_ix}-{col_ix}"));
    if is_plain_cell(cell) {
        // 外层刻意与 TextView 那条路同形(它的最外层也是 `div().size_full()`,
        // 见 `text/text_view.rs` 的 `request_layout`)—— 两类格子混在同一张表里,
        // 盒模型差一点就是一行高矮不齐。
        //
        // 文字用 `SelectableText` 而不是裸字符串:TextView 构造即可选,裸字符串
        // 不接窗口级选区 —— 同一张表里纯文字的列选不中、带行内 code 的列选得中。
        // 它与 TextView 共用 gpui-base 的窗口级选区(复制、选区底色同源),每格
        // 自成一段选区,与 TextView「在哪格起拖只选那格」同一口径;排版同为
        // `StyledText` 吃继承的 text_style,与原先逐像素一致。它不自己设光标,
        // 这里补 I-beam 与 TextView 格子对齐
        return div()
            .size_full()
            .cursor_text()
            .child(gpui_base::SelectableText::new(id, cell.to_string()))
            .into_any_element();
    }
    TextView::markdown(id, cell.to_string())
        .style(style.clone())
        .when_some(md_extensions, |el, ext| el.markdown_extensions(ext.clone()))
        .into_any_element()
}

/// 自绘一张表。样式逐条对照 `.md-preview table`(styles.css:889-910):
/// 100% 宽、0.92em、collapse 边框(--border-default)、格子 8×12 padding、
/// 表头 --bg-elevated + 600、偶数数据行 --bg-surface 斑马纹;格子**自动换行**
/// (min_w_0,不 truncate),列宽按内容长度加权 —— 浏览器 auto 布局的近似。
fn render_md_table(
    seg_ix: usize,
    table: &MdTable,
    style: &TextViewStyle,
    md_extensions: Option<&MarkdownExtensions>,
    window: &mut Window,
    cx: &mut App,
) -> gpui::AnyElement {
    let weights = column_weights(table);
    let row_count = table.rows.len() + 1;
    let mut rows_el = Vec::with_capacity(row_count);
    for (row_ix, cells) in std::iter::once(&table.header)
        .chain(table.rows.iter())
        .enumerate()
    {
        let is_header = row_ix == 0;
        let mut cell_els = Vec::with_capacity(cells.len());
        for (col_ix, cell) in cells.iter().enumerate() {
            let weight = weights.get(col_ix).copied().unwrap_or(0.2);
            let align = table.aligns.get(col_ix).copied().unwrap_or(MdAlign::Left);
            cell_els.push(
                div()
                    .w(gpui::relative(weight))
                    .min_w(px(0.0))
                    .px(px(12.0))
                    .py(px(8.0))
                    .when(col_ix + 1 != cells.len(), |el| {
                        el.border_r_1().border_color(ui::border_default())
                    })
                    .when(align == MdAlign::Center, |el| el.flex().justify_center())
                    .when(align == MdAlign::Right, |el| el.flex().justify_end())
                    // 带标记的格子仍按 markdown 渲染(行内 code 胶囊/加粗/链接不丢),
                    // 纯文字的走快路 —— 理由见 [`is_plain_cell`]
                    .child(render_md_cell(
                        seg_ix,
                        row_ix,
                        col_ix,
                        cell,
                        style,
                        md_extensions,
                        window,
                        cx,
                    ))
                    .into_any_element(),
            );
        }
        rows_el.push(
            div()
                .flex()
                .flex_row()
                .w_full()
                .when(is_header, |el| {
                    el.bg(ui::bg_elevated())
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                })
                // 原版 `tr:nth-child(even)`:数据行在 tbody 里从 1 数,偶数行上色
                .when(!is_header && row_ix % 2 == 0, |el| el.bg(ui::bg_surface()))
                .when(row_ix + 1 != row_count, |el| {
                    el.border_b_1().border_color(ui::border_default())
                })
                .children(cell_els)
                .into_any_element(),
        );
    }
    div()
        .w_full()
        // 上下外边距不在这里:块间距统一由 render_markdown 的 block_top_margin 给
        .text_size(ui::font_px(12.9))
        .border_1()
        .border_color(ui::border_default())
        .children(rows_el)
        .into_any_element()
}

/// 目标是不是 svg。远程 URL 只看路径末尾 —— 查询串(`?style=flat`)不算扩展名,
/// 徽章那类 URL 常带。
pub(super) fn is_svg_target(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    file_name_of(path)
        .rsplit_once('.')
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("svg"))
}

const MARKDOWN_CONTENT_MAX_WIDTH: f32 = 860.0;

/// frontmatter 那一块([`MdBlock::Frontmatter`])的 TextView 开的扩展。与分块侧的
/// `split_parse_options`(见 [`super::markdown`])是同一个开关,口径一处说清在那边。
///
/// 只开 frontmatter、不注册渲染插件:上游此时把 YAML / TOML 节点画成语言为
/// `yml` / `toml` 的普通代码块(gpui-base `text/format/markdown.rs` 的 `Node::Yaml`
/// 那一支),原文一字不改、带高亮,也挂得上复制按钮。gpui-component 另有
/// `FrontmatterPlugin`(画成键值描述列表),但它只认平铺的纯标量,带引号 / 列表 /
/// 嵌套的又退回代码块 —— 同一种文件时而表格时而代码,不如一律代码块。
///
/// 存成全局一份:`MarkdownExtensions` 每建一次换一个修订号,每帧新建的话 TextView
/// 每帧都要比一遍解析配置;同一份克隆修订号不变,当场早退。
static FRONTMATTER_EXTENSIONS: LazyLock<MarkdownExtensions> =
    LazyLock::new(|| MarkdownExtensions::default().frontmatter());

/// 画 frontmatter 那一块的 TextView。`text` 必须正好是分块切出来的那一段(从文首的
/// 开栅栏到闭栅栏):它单独解析时开栅栏仍在文首、闭栅栏仍是第一道匹配的栅栏,
/// 结果只会是一个 YAML / TOML 代码块,所以这一块不必过图片改写与远程清洗。
fn frontmatter_text_view(id: gpui::SharedString, text: gpui::SharedString) -> TextView {
    TextView::markdown(id, text).markdown_extensions(FRONTMATTER_EXTENSIONS.clone())
}

/// 图片该占多宽(逻辑像素):原尺寸与可用宽取小 —— 小图保持原大(原版
/// `max-width:100%` 也不放大),大图压到可用宽。
///
/// `size()` 给的是**设备像素**。svg 那条路(本地/远程 svg 与 mermaid 图表都算)
/// 由 `SvgRenderer` 按 [`gpui::SMOOTH_SVG_SCALE_FACTOR`] 放大后光栅化,换算回逻辑
/// 像素要除回去。位图自己记着的倍率(`RenderImage::scale_factor`)是 `pub(crate)`
/// 的,外面读不到,只能读同样由 gpui 公开的那个常量 —— 至少上游调它的时候这里
/// 跟着变,不再是写死的 2.0。
fn image_display_width(data: &gpui::RenderImage, is_svg: bool, avail_w: f32) -> f32 {
    image_natural_size(data, is_svg)
        .width
        .clamp(1.0, avail_w.max(1.0))
}

/// 图片的原始**逻辑**尺寸(svg 那条路已把栅格倍率除回去,口径同上)。放大浮层
/// 与看图页签(`image_view`)按它算「适应窗口」与 100%。
pub(super) fn image_natural_size(data: &gpui::RenderImage, is_svg: bool) -> gpui::Size<f32> {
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

fn image_aspect_ratio(data: &gpui::RenderImage) -> f32 {
    let size = data.size(0);
    let width = size.width.0.max(1) as f32;
    let height = size.height.0.max(1) as f32;
    width / height
}

fn markdown_image_can_load(is_remote_document: bool, approved: bool) -> bool {
    !is_remote_document || approved
}

/// 图片是不是套了可点击的外链(`[![alt](img)](https://...)`,如 README 徽章)。
/// 有外链时点击仍开外链,不劫持进放大浮层;没有外链的普通图片点开放大浮层。
pub(super) fn external_image_link(image: &MdImage) -> Option<&str> {
    let link = image.link.as_deref()?.trim();
    let lower = link.to_ascii_lowercase();
    (lower.starts_with("http://") || lower.starts_with("https://")).then_some(link)
}

/// 图片悬停提示:有 title 时附在「点击放大查看」上方。
fn md_image_tooltip(title: Option<&str>) -> String {
    let open = t("fileViewer", "lightboxOpen");
    match title.map(str::trim).filter(|s| !s.is_empty()) {
        Some(title) => format!("{title}\n{open}"),
        None => open.to_string(),
    }
}

/// 图片在正文里的`(显示宽, 宽高比)`:HTML `<img>` 显式给了 `width` / `height` 时尊重它
/// (且宽不超过 `avail_w`),否则按原尺寸与 `avail_w` 取小;点开浮层时仍按真实原始分辨率展示。
fn md_image_display_size(
    data: &gpui::RenderImage,
    is_svg: bool,
    image: &MdImage,
    avail_w: f32,
) -> (f32, f32) {
    let avail_w = avail_w.max(1.0);
    let nat_ratio = image_aspect_ratio(data);
    match (image.html_width, image.html_height) {
        (Some(w), Some(h)) => {
            let ratio = (w.max(1) as f32) / (h.max(1) as f32);
            ((w as f32).clamp(1.0, avail_w), ratio)
        }
        (Some(w), None) => ((w as f32).clamp(1.0, avail_w), nat_ratio),
        (None, Some(h)) => (((h as f32) * nat_ratio).clamp(1.0, avail_w), nat_ratio),
        (None, None) => (image_display_width(data, is_svg, avail_w), nat_ratio),
    }
}

/// 传给本地 Markdown `TextView` 的图片插件集(在 `FileViewer::new` 里建一次、跨帧复用):
///
/// - **块插件**(`MdImageBlockPlugin`):接管列表 / 引用 / 表格格子 / 引用定义文档里的纯图片段落,
///   以及 `<img ...>` / `<p align="center"><img ...></p>` 这类纯 HTML 图片块;走 `ViewerImage`
///   账本 + 响应式 `max_w_full` + 点击打开放大浮层。
/// - **行内插件**(`MdImageInlinePlugin`):接管「文字 + 图片」混合段落里的行内图片与单个行内
///   `<img ...>`,同样走 `ViewerImage` 并支持点击打开放大浮层。
///
/// 引用式写法(`![alt][id]` + `[id]: img/a.png`)两个插件都认:文档里一有引用就整篇交给
/// 一个 TextView(见 [`split_md_document`]),`parse` 收到的源码就是全文,定义表从这里取
/// ([`MdDefinitionsCache`],两个插件共用一份)。
pub(super) fn md_image_extensions(viewer: WeakEntity<FileViewer>) -> MarkdownExtensions {
    let defs = Arc::new(MdDefinitionsCache::default());
    MarkdownExtensions::default()
        .plugin(MdImageBlockPlugin {
            viewer: viewer.clone(),
            defs: Arc::clone(&defs),
        })
        .plugin(MdImageInlinePlugin { viewer, defs })
}

struct MdImageBlockData {
    rows: Vec<Vec<MdImage>>,
    align: Option<MdAlign>,
    offset: usize,
}

struct MdImageBlockPlugin {
    viewer: WeakEntity<FileViewer>,
    defs: Arc<MdDefinitionsCache>,
}

impl MarkdownPlugin for MdImageBlockPlugin {
    fn is_block(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        "mt-md-image-block"
    }

    fn parse(
        &self,
        node: &markdown_ast::Node,
        cx: &MarkdownParseContext<'_>,
    ) -> Option<MarkdownNode> {
        let offset = node.position().map_or(0, |p| p.start.offset);
        let (rows, align) = match node {
            markdown_ast::Node::Paragraph(_) => {
                let defs = image_needs_definitions(node).then(|| self.defs.for_source(cx.source()));
                let segs = split_top_level_image_paragraph(node, defs.as_deref())?;
                let rows: Vec<Vec<MdImage>> = segs
                    .into_iter()
                    .filter_map(|seg| match seg {
                        MdSegment::Images(images) => Some(images),
                        _ => None,
                    })
                    .collect();
                if rows.is_empty() {
                    return None;
                }
                (rows, None)
            }
            markdown_ast::Node::Html(html) => {
                let block = parse_pure_html_images(&html.value)?;
                (vec![block.images], block.align)
            }
            _ => return None,
        };
        let alt_text = rows
            .iter()
            .flatten()
            .filter_map(|img| (!img.alt.is_empty()).then_some(img.alt.as_str()))
            .collect::<Vec<_>>()
            .join(" ");
        let source = cx.node_source(node).unwrap_or_default();
        Some(
            MarkdownNode::new(
                self.name(),
                MdImageBlockData {
                    rows,
                    align,
                    offset,
                },
            )
            .text(alt_text)
            .markdown(source.to_string()),
        )
    }

    fn render(&self, node: &MarkdownNode, window: &mut Window, cx: &mut App) -> impl IntoElement {
        crate::overlay::observe_changes(cx);
        let Some(data) = node.data::<MdImageBlockData>() else {
            return div().into_any_element();
        };
        let Some(viewer) = self.viewer.upgrade() else {
            return div().into_any_element();
        };
        viewer.update(cx, |this, cx| {
            if data.rows.len() == 1 {
                return this.render_md_images_with_prefix(
                    &format!("md-blk-img-{}", data.offset),
                    &data.rows[0],
                    data.align,
                    MARKDOWN_CONTENT_MAX_WIDTH,
                    window,
                    cx,
                );
            }
            let children: Vec<_> = data
                .rows
                .iter()
                .enumerate()
                .map(|(row_ix, row)| {
                    this.render_md_images_with_prefix(
                        &format!("md-blk-img-{}-{row_ix}", data.offset),
                        row,
                        data.align,
                        MARKDOWN_CONTENT_MAX_WIDTH,
                        window,
                        cx,
                    )
                })
                .collect();
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .children(children)
                .into_any_element()
        })
    }
}

struct MdImageInlineData {
    image: MdImage,
    offset: usize,
}

struct MdImageInlinePlugin {
    viewer: WeakEntity<FileViewer>,
    defs: Arc<MdDefinitionsCache>,
}

impl MarkdownPlugin for MdImageInlinePlugin {
    fn is_block(&self) -> bool {
        false
    }

    fn name(&self) -> &str {
        "mt-md-image-inline"
    }

    fn parse(
        &self,
        node: &markdown_ast::Node,
        cx: &MarkdownParseContext<'_>,
    ) -> Option<MarkdownNode> {
        let image = match node {
            markdown_ast::Node::Html(html) => parse_single_html_img(&html.value)?,
            _ => {
                let defs = image_needs_definitions(node).then(|| self.defs.for_source(cx.source()));
                markdown_image_from_node(node, defs.as_deref())?
            }
        };
        let offset = node.position().map_or(0, |p| p.start.offset);
        let alt = image.alt.clone();
        let source = cx.node_source(node).unwrap_or_default();
        Some(
            MarkdownNode::new(self.name(), MdImageInlineData { image, offset })
                .text(alt)
                .markdown(source.to_string()),
        )
    }

    fn render_inline(
        &self,
        node: &MarkdownNode,
        _context: &InlineRenderContext,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<InlineElement> {
        crate::overlay::observe_changes(cx);
        let data = node.data::<MdImageInlineData>()?;
        let viewer = self.viewer.upgrade()?;
        Some(viewer.update(cx, |this, cx| {
            this.render_md_inline_image(data.offset, &data.image, window, cx)
        }))
    }
}

/// 图片画不出来时的占位:一枚描边小卡片,写 alt(没有就写文件名)。
///
/// 三种情况共用 —— 还在取(读盘 / 拉网)、取不到(文件不在、格式解不了、403、
/// 离线)、`data:` 之类不支持的目标。`hint` 给悬停提示(远程 URL / 解析后的
/// 本地路径),`open` 有值时可点,点了用系统浏览器打开原图。
fn md_image_placeholder(
    id: gpui::SharedString,
    label: gpui::SharedString,
    hint: Option<String>,
    open: Option<String>,
) -> gpui::AnyElement {
    div()
        .id(id)
        .max_w_full()
        .min_w_0()
        .flex()
        .items_center()
        .px(px(10.0))
        .py(px(6.0))
        .rounded(px(4.0))
        .border_1()
        .border_color(ui::border_default())
        .bg(ui::bg_elevated())
        .text_size(ui::font_px(12.0))
        .text_color(ui::text_muted())
        .child(div().min_w_0().truncate().child(label))
        .when_some(hint, |el, hint| el.tip(hint))
        .when_some(open, |el, url| {
            el.cursor_pointer()
                .hover(|el| el.text_color(ui::text_primary()))
                .wave_rounded(px(4.0))
                .on_click(move |_: &ClickEvent, _window, cx| {
                    cx.stop_propagation();
                    cx.open_url(&url);
                })
        })
        .into_any_element()
}

impl FileViewer {
    /// 自绘一行 md 图片(顶层纯图片段落由 [`super::markdown`] 的
    /// `split_top_level_image_paragraph` 拆出,容器 / 表格 / 纯 HTML 图片块由
    /// [`MdImageBlockPlugin`] 转调本方法)。
    ///
    /// TextView 那条路把图片目标一律当**网络 URI**(见 [`super::markdown`] 开头
    /// 「markdown 分段」一节),于是 README 里 `![主界面](docs/screenshots/main.png)`
    /// 这种相对路径在预览里什么都不出 —— 原版是 `convertFileSrc(fileDir + '/' + src)`。
    /// 这里按当前文件所在目录解析成 `Resource::Path` 自己画;点非外链图片打开
    /// [`ImageLightbox`] 支持滚轮缩放、拖动平移与原始大小切换。
    ///
    /// 远程图片先画不触网的占位；用户明确点击后才把 `Resource::Uri` 交给
    /// [`super::PreviewHttpClient`]。本地 Markdown 维持原来的自动加载行为。
    ///
    /// 860px 只用于算设计宽；真实布局由带原图宽高比的外层框负责。父栏变窄时
    /// `max_w_full` 会压缩框宽，`aspect_ratio` 同步重算高度，不再依赖整窗 viewport。
    fn render_md_images(
        &self,
        seg_ix: usize,
        images: &[MdImage],
        avail_w: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        self.render_md_images_with_prefix(
            &format!("file-viewer-md-img-{seg_ix}"),
            images,
            None,
            avail_w,
            window,
            cx,
        )
    }

    fn render_md_images_with_prefix(
        &self,
        id_prefix: &str,
        images: &[MdImage],
        align: Option<MdAlign>,
        avail_w: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        // 并排多张(徽章行)时按张数分宽;单张吃满
        let each_w = (avail_w / images.len().max(1) as f32 - 8.0).max(24.0);
        let mut els = Vec::with_capacity(images.len());
        for (ix, image) in images.iter().enumerate() {
            els.push(self.render_md_single_image(id_prefix, ix, image, each_w, false, window, cx));
        }
        div()
            .w_full()
            .max_w_full()
            .min_w_0()
            .flex()
            .flex_wrap()
            .items_center()
            .when(align == Some(MdAlign::Center), |el| el.justify_center())
            .when(align == Some(MdAlign::Right), |el| el.justify_end())
            .gap(px(8.0))
            .children(els)
            .into_any_element()
    }

    /// 混合段落里的单张行内图片([`MdImageInlinePlugin`]):`InlineObject` 按 `MaxContent`
    /// 量尺寸、`max_w_full` 不会自动收缩,所以这里按列表当前视口宽算好显式宽高。
    fn render_md_inline_image(
        &self,
        offset: usize,
        image: &MdImage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> InlineElement {
        let avail_w = self.md_inline_image_max_width();
        let el = self.render_md_single_image(
            &format!("md-inline-img-{offset}"),
            0,
            image,
            avail_w,
            true,
            window,
            cx,
        );
        InlineElement::new(el)
    }

    /// 行内图片的可用最大宽:读 `md_list_sync` 缓存的上一帧列表视口宽(不能在这里调
    /// `self.md_list.viewport_bounds()`,本方法在 `gpui::list` prepaint 途中被插件调到,
    /// 此时列表内部 `RefCell` 正被可变借用),首帧未量到时回落列宽上限。
    fn md_inline_image_max_width(&self) -> f32 {
        let (_, width) = self.md_list_sync.get();
        let vp = f32::from(width);
        if vp > 0.0 {
            (vp - 88.0).clamp(120.0, MARKDOWN_CONTENT_MAX_WIDTH - 40.0)
        } else {
            MARKDOWN_CONTENT_MAX_WIDTH - 40.0
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_md_single_image(
        &self,
        id_prefix: &str,
        ix: usize,
        image: &MdImage,
        avail_w: f32,
        explicit_height: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let base_dir = self.preview_base_dir();
        let id = gpui::SharedString::from(format!("{id_prefix}-{ix}"));
        let label_text = if image.alt.is_empty() {
            file_name_of(&image.url).to_string()
        } else {
            image.alt.clone()
        };
        let label = gpui::SharedString::from(label_text.clone());
        let external_link = external_image_link(image);
        let clickable_lightbox = external_link.is_none();
        let lightbox_open = self.lightbox.is_some();
        let source = resolve_image_src(&image.url, &base_dir);
        let el = if self.source.is_untrusted() {
            match source {
                MdImageSrc::Remote(url)
                    if markdown_image_can_load(
                        true,
                        self.approved_remote_images.contains(&url),
                    ) =>
                {
                    self.render_md_remote_image(
                        id,
                        label,
                        &url,
                        image,
                        avail_w,
                        clickable_lightbox,
                        explicit_height,
                        window,
                        cx,
                    )
                }
                MdImageSrc::Remote(url) => {
                    let consent_id = gpui::SharedString::from(format!("{id_prefix}-consent-{ix}"));
                    let approved_url = url.clone();
                    let prompt = t("fileViewer", "remoteImageClickToLoad");
                    let placeholder_label =
                        gpui::SharedString::from(format!("{label_text} · {prompt}"));
                    div()
                        .id(consent_id)
                        .max_w_full()
                        .min_w_0()
                        .cursor_pointer()
                        .wave_rounded(px(4.0))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            this.approved_remote_images.insert(approved_url.clone());
                            cx.notify();
                        }))
                        .child(md_image_placeholder(
                            id,
                            placeholder_label,
                            Some(format!("{prompt}\n{url}")),
                            None,
                        ))
                        .into_any_element()
                }
                MdImageSrc::Local(_) | MdImageSrc::Unsupported => md_image_placeholder(
                    id,
                    label,
                    Some(t("fileViewer", "remoteRelativeImage").to_string()),
                    None,
                ),
            }
        } else {
            match source {
                MdImageSrc::Local(path) => self.render_md_local_image(
                    id,
                    label,
                    &path,
                    image,
                    avail_w,
                    clickable_lightbox,
                    explicit_height,
                    window,
                    cx,
                ),
                MdImageSrc::Remote(url) => self.render_md_remote_image(
                    id,
                    label,
                    &url,
                    image,
                    avail_w,
                    clickable_lightbox,
                    explicit_height,
                    window,
                    cx,
                ),
                MdImageSrc::Unsupported => {
                    md_image_placeholder(id, label, Some(image.url.clone()), None)
                }
            }
        };
        // 外层链接(`[![alt](img)](link)`):点图开外链。只认 http(s) ——
        // 本地目标不截流,交由上面的放大浮层处理
        match external_link {
            Some(link) => {
                let url = link.to_string();
                let tip = link.to_string();
                let link_id = gpui::SharedString::from(format!("{id_prefix}-link-{ix}"));
                let link_debug_id = link_id.clone();
                div()
                    .id(link_id)
                    .debug_selector(move || link_debug_id.to_string())
                    .max_w_full()
                    .min_w_0()
                    .cursor_pointer()
                    .wave_rounded(px(4.0))
                    .when(!lightbox_open, |el| el.tip(tip))
                    .on_click(move |_: &ClickEvent, _window, cx| {
                        cx.stop_propagation();
                        cx.open_url(&url);
                    })
                    .child(el)
                    .into_any_element()
            }
            None => el,
        }
    }

    /// 渲染一张已加载完成的 Markdown 图片(本地 / 网络共用)。
    #[allow(clippy::too_many_arguments)]
    fn render_md_image_frame(
        &self,
        id: gpui::SharedString,
        data: Arc<gpui::RenderImage>,
        is_svg: bool,
        image: &MdImage,
        avail_w: f32,
        clickable_lightbox: bool,
        explicit_height: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        // ImgState 会按 element id 跨帧保存 GIF/WebP 的 frame_index。资源换代
        // 后必须换 id，否则旧动画帧下标可能越过新图片的 frame_count。
        let image_id = gpui::SharedString::from(format!("{id}-{}", data.id.0));
        let (width, ratio) = md_image_display_size(&data, is_svg, image, avail_w);
        let natural = image_natural_size(&data, is_svg);
        let pixelate = !is_svg && data.frame_count() == 1;
        let lightbox_open = self.lightbox.is_some();
        let tip = md_image_tooltip(image.title.as_deref());
        let mut frame = div();
        if explicit_height {
            frame = frame.w(px(width)).h(px((width / ratio).max(1.0)));
        } else {
            frame.style().aspect_ratio = Some(ratio);
            frame = frame.w(px(width)).max_w_full().min_w_0();
        }
        let img_el = img(data.clone())
            .id(image_id)
            .size_full()
            .object_fit(gpui::ObjectFit::Contain);
        if clickable_lightbox {
            let image_for_click = data;
            let debug_id = id.clone();
            frame
                .id(id)
                .debug_selector(move || debug_id.to_string())
                .cursor_pointer()
                .wave_rounded(px(4.0))
                // 浮层开着时把提示摘掉(理由见 `render_md_mermaid` 注释)
                .when(!lightbox_open, |el| el.tip(tip))
                // 阻断左键按下冒泡:图片嵌在 `TextView::selectable(true)` 内时,
                // 若不拦住 MouseDown,父级文本选区层会把它当成选区起点并把周围
                // 文字拖选高亮(对齐 gpui-base `text_view.rs` 插件控件范例)。
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_lightbox(image_for_click.clone(), natural, pixelate, window, cx);
                }))
                .child(img_el)
                .into_any_element()
        } else {
            frame.child(img_el).into_any_element()
        }
    }

    /// 一张本地图片:读得出来画图,读不出来 / 还在读画占位。
    #[allow(clippy::too_many_arguments)]
    fn render_md_local_image(
        &self,
        id: gpui::SharedString,
        label: gpui::SharedString,
        path: &Path,
        image: &MdImage,
        avail_w: f32,
        clickable_lightbox: bool,
        explicit_height: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let resource = local_image_resource(path);
        let hint = path.to_string_lossy().to_string();
        match self.use_viewer_image(&resource, window, cx) {
            // 还在读 / 读不出来(文件不在、格式解不了)都给占位,不留白
            None | Some(Err(_)) => {
                let card = md_image_placeholder(id, label, Some(hint), None);
                if explicit_height {
                    div().max_w(px(avail_w)).child(card).into_any_element()
                } else {
                    card
                }
            }
            Some(Ok(data)) => self.render_md_image_frame(
                id,
                data,
                is_svg_target(&hint),
                image,
                avail_w,
                clickable_lightbox,
                explicit_height,
                cx,
            ),
        }
    }

    /// 一张网络图片(徽章、外链截图)。与本地那支同一套尺寸规则,差别只在资源
    /// 是 URI —— 字节由 [`super::PreviewHttpClient`] 拉回来。
    ///
    /// 拉不动(离线 / 403 / 超时)时占位**可点**,用系统浏览器打开原图:总比
    /// 一个死框强。还在拉的时候也是占位,拿到字节后自然换成图。
    #[allow(clippy::too_many_arguments)]
    fn render_md_remote_image(
        &self,
        id: gpui::SharedString,
        label: gpui::SharedString,
        url: &str,
        image: &MdImage,
        avail_w: f32,
        clickable_lightbox: bool,
        explicit_height: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let resource = remote_image_resource(url);
        match self.use_viewer_image(&resource, window, cx) {
            None | Some(Err(_)) => {
                let card =
                    md_image_placeholder(id, label, Some(url.to_string()), Some(url.to_string()));
                if explicit_height {
                    div().max_w(px(avail_w)).child(card).into_any_element()
                } else {
                    card
                }
            }
            Some(Ok(data)) => self.render_md_image_frame(
                id,
                data,
                is_svg_target(url),
                image,
                avail_w,
                clickable_lightbox,
                explicit_height,
                cx,
            ),
        }
    }

    /// 一块 ```mermaid 围栏(issue #80)。图表由 [`MermaidAsset`] 在后台渲染成
    /// 位图,这里三态:还没好 → 占位卡片;好了 → 与本地图片同一套框(原尺寸与
    /// 列宽取小、等比缩);失败 → **退回代码块**照 TextView 画,底下补一行原因
    /// —— 画不出来的图表至少要让人看得见原文,与 GitHub 对错误围栏的处置一致。
    ///
    /// 与图片不同,这条路**不分本地 / 远程文档**:渲染是纯文本计算,不碰盘不触网。
    #[allow(clippy::too_many_arguments)]
    fn render_md_mermaid(
        &mut self,
        seg_ix: usize,
        code: &Arc<str>,
        fallback: &gpui::SharedString,
        style: &TextViewStyle,
        avail_w: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let id = gpui::SharedString::from(format!("file-viewer-md-mermaid-{seg_ix}"));
        let key = MermaidKey::new(code, cx);
        // 先记后要:use_asset 一旦调用,资源系统里就有了这个 key 的任务
        self.mermaid_requested.get_mut().insert(key.clone());
        let copy_feedback = self.code_copy.clone();
        let failure = |id: gpui::SharedString, err: &MermaidError| {
            let reason = format!("{}: {err}", t("fileViewer", "mermaidRenderFailed"));
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    // 画成了图的那条路上没有代码块、也就没有复制按钮;退回代码块时
                    // 它就是一块普通代码,与正文里的代码块一样给复制
                    TextView::markdown(id, fallback.clone())
                        .style(style.clone())
                        .selectable(true)
                        .code_block_actions(code_copy_actions(&copy_feedback, seg_ix)),
                )
                .child(
                    div()
                        .text_size(ui::font_px(12.0))
                        .text_color(ui::text_muted())
                        .child(reason),
                )
                .into_any_element()
        };
        match window.use_asset::<MermaidAsset>(&key, cx) {
            // 主题切换后同一张图要按新配色重画,期间若换成一张矮矮的占位卡片,
            // 列表总高一缩、滚动位置就被夹回上面(在文末切主题会被顶回开头,
            // 真机复现)。旧配色的那份还在缓存里(重切分块前不放):画成功过的
            // 按它的尺寸把占位撑到同高;失败过的直接照旧画退回的代码块(排版与
            // 配色无关,新一轮结论必然相同)。首次渲染没有旧图,照旧一张卡片。
            None => {
                let placeholder = md_image_placeholder(
                    id.clone(),
                    t("fileViewer", "mermaidRendering").into(),
                    None,
                    None,
                );
                match self.mermaid_sibling_result(&key, cx) {
                    Some(Ok(data)) => {
                        let width = image_display_width(&data, true, avail_w);
                        div()
                            .w_full()
                            .h(px(width / image_aspect_ratio(&data)))
                            .flex()
                            .flex_col()
                            .justify_center()
                            .child(placeholder)
                            .into_any_element()
                    }
                    Some(Err(err)) => failure(id, &err),
                    None => placeholder,
                }
            }
            Some(Ok(data)) => {
                // 点开在整窗浮层里看(滚轮缩放 / 拖动平移):大一点的架构图缩进
                // 860px 的列里字全糊在一起,原地放大又会与文档滚动抢滚轮,
                // 所以是弹窗(用户拍板)。浮层拿的是同一份位图,不重新渲染。
                let natural = image_natural_size(&data, true);
                let image = data.clone();
                let lightbox_open = self.lightbox.is_some();
                let mut frame = div().id(id);
                frame.style().aspect_ratio = Some(image_aspect_ratio(&data));
                frame
                    .w(px(image_display_width(&data, true, avail_w)))
                    .max_w_full()
                    .min_w_0()
                    .cursor_pointer()
                    .wave_rounded(px(4.0))
                    // 浮层开着时把提示摘掉:gpui 的延时显示任务按元素**绝对边界**判
                    // 悬停、不认遮挡(div.rs `handle_tooltip_mouse_move` 上方的 TODO),
                    // 移上来就点的话提示会在浮层打开后才冒出来、盖在浮层上;元素这一帧
                    // 没有 tooltip builder 时上游会把挂起的任务连同提示一起丢掉。
                    .when(!lightbox_open, |el| el.tip(t("fileViewer", "lightboxOpen")))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.open_lightbox(image.clone(), natural, false, window, cx);
                    }))
                    .child(
                        img(data.clone())
                            .size_full()
                            .object_fit(gpui::ObjectFit::Contain),
                    )
                    .into_any_element()
            }
            Some(Err(err)) => failure(id, &err),
        }
    }

    /// 打开图片放大浮层。先清后建:换浮层时旧实体必须先 drop 掉,否则 overlay 栈
    /// 会错乱(理由见 `ImageLightbox::new` 的注释)。
    fn open_lightbox(
        &mut self,
        image: Arc<gpui::RenderImage>,
        natural: gpui::Size<f32>,
        pixelate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.lightbox = None;
        self._lightbox_sub = None;
        let lightbox = cx.new(|cx| ImageLightbox::new(image, natural, pixelate, window, cx));
        self._lightbox_sub = Some(cx.subscribe_in(
            &lightbox,
            window,
            |this: &mut Self, _, event, _window, cx| {
                // 文件预览不开画廊 / 图片操作,只认关闭
                if !matches!(event, ImageLightboxEvent::Dismissed) {
                    return;
                }
                // 只丢实体、不动 `_lightbox_sub` —— 那是正在跑的这条订阅自己,
                // 实体一没它也不会再触发,真正的清理在下一次 open_lightbox 开头
                this.lightbox = None;
                cx.notify();
            },
        ));
        self.lightbox = Some(lightbox);
        cx.notify();
    }

    /// 同一张图表另一套配色的渲染结果(还在缓存里的话)。只翻
    /// [`Self::mermaid_requested`] 里要过的 key —— `fetch_asset` 对没见过的 key
    /// 会发起渲染,这里只准取现成的。
    fn mermaid_sibling_result(
        &self,
        key: &MermaidKey,
        cx: &mut App,
    ) -> Option<<MermaidAsset as gpui::Asset>::Output> {
        let sibling = self
            .mermaid_requested
            .borrow()
            .iter()
            .find(|other| other.code == key.code && *other != key)
            .cloned()?;
        cx.fetch_asset::<MermaidAsset>(&sibling)
    }

    /// 预览里链接的点击回调(挂在每个 `TextView` 上)。组件要 `Send + Sync`,
    /// 只捕获 `WeakEntity`(它是 `PhantomData<fn(T) -> T>`,与 `T` 无关);
    /// 真正的处置在 [`Self::follow_link`]。
    fn preview_link_handler(
        &self,
        cx: &Context<Self>,
    ) -> impl Fn(&gpui::SharedString, &ClickEvent, &mut Window, &mut App) + Send + Sync + 'static
    {
        let this = cx.weak_entity();
        move |url, event, window, cx| {
            if !is_primary_link_click(event) {
                return;
            }
            let url = url.to_string();
            let _ = this.update(cx, |viewer, cx| viewer.follow_link(&url, window, cx));
        }
    }

    /// 原版 `handleLinkClick` 的四条处置(分类在 [`classify_link`]):
    /// 外链与白名单协议(mailto:/tel:)弹确认再交系统;锚点滚到标题所在的块;
    /// 本地文件作为页签打开(本地来源先验文件在不在,远程交给页签自己报错)。
    pub(super) fn follow_link(&mut self, href: &str, window: &mut Window, cx: &mut Context<Self>) {
        match classify_link(&self.current_path.to_string_lossy(), href) {
            LinkAction::External(url) | LinkAction::Scheme(url) => {
                let open = url.clone();
                Confirm::new(t("externalLink", "openConfirm"), url).open(
                    move |_window, cx| cx.open_url(&open),
                    window,
                    cx,
                );
            }
            LinkAction::Anchor(id) => self.scroll_to_anchor(&id, cx),
            LinkAction::Local(target) => {
                // 解析结果是正斜杠的;本地来源按组件重拼成平台分隔符,页头显示的
                // 路径才与从文件树打开的一致(页签去重本身不看分隔符)
                let path: PathBuf = PathBuf::from(&target).components().collect();
                let source = match &self.source {
                    DocumentSource::Local {
                        project_id,
                        project_root,
                        external,
                        ..
                    } => {
                        if !path.is_file() {
                            show_alert(t("fileViewer", "linkTargetMissing"), target, window, cx);
                            return;
                        }
                        // 按项目根重新判一次项目里 / 项目外:项目外文档的 `project_root` 只是它
                        // 所在的目录,链接可能指回项目里;项目里的文档也可能链到项目外
                        let root = if *external {
                            crate::store::AppStore::global(cx)
                                .read(cx)
                                .project(project_id)
                                .map(|project| PathBuf::from(&project.path))
                                .unwrap_or_else(|| project_root.clone())
                        } else {
                            project_root.clone()
                        };
                        crate::workbench_area::local_document_source(project_id.clone(), root, path)
                    }
                    DocumentSource::Remote {
                        project_id,
                        connection,
                        project_root,
                        ..
                    } => DocumentSource::Remote {
                        project_id: project_id.clone(),
                        connection: connection.clone(),
                        project_root: project_root.clone(),
                        // 远程一律 POSIX,保持解析出来的正斜杠形态
                        path: PathBuf::from(&target),
                    },
                };
                // 回调在事件派发里跑,开页签要动 WorkbenchArea 与(可能是本页签的)
                // 文档实体,推到下一轮 effect 再做
                window.defer(cx, move |window, cx| {
                    crate::workbench_area::open_document_source(source, window, cx);
                });
            }
            LinkAction::Ignore => {}
        }
    }

    /// 文档内锚点:找到含该标题的块,滚到块顶(原版 `scrollIntoView({block: "start"})`)。
    /// 分块缓存一定在(能点到链接就说明预览已经渲染过)。
    fn scroll_to_anchor(&mut self, id: &str, cx: &mut Context<Self>) {
        let blocks = self.md_cache.borrow().as_ref().map(|c| c.blocks.clone());
        let Some(blocks) = blocks else {
            return;
        };
        let hit = blocks.iter().position(|(_, block)| match block {
            MdBlock::Text(text) => block_has_anchor(text, id),
            _ => false,
        });
        if let Some(item_ix) = hit {
            self.scroll_md_to_block(item_ix, cx);
        }
    }

    fn scroll_md_to_block(&mut self, item_ix: usize, cx: &mut Context<Self>) {
        self.md_list.scroll_to(gpui::ListOffset {
            item_ix,
            offset_in_item: px(0.0),
        });
        cx.notify();
    }

    /// 当前 markdown 预览出得了目录没有(标题够数)。缓存由本帧的
    /// [`Self::render_markdown`] 填好,所以要在渲染内容区之后问。
    pub(super) fn md_outline_available(&self) -> bool {
        self.md_cache
            .borrow()
            .as_ref()
            .is_some_and(|cache| cache.outline.len() >= MD_OUTLINE_MIN_HEADINGS)
    }

    /// 工具栏「目录」按钮:开合目录栏,所有页签共用一份、跨启动记住。
    pub(super) fn toggle_md_outline(&mut self, cx: &mut Context<Self>) {
        let next = !md_outline_visible(cx);
        // 重新打开时把当前高亮条目滚进可视区(关着的那段时间正文可能滚走了)
        self.outline_active.set(None);
        // 本页签点的这一下:下一次画目录栏时开合补间(别的页签跟着配置变时直接到位)
        self.outline_toggled.set(true);
        crate::store::AppStore::global(cx).update(cx, |store, cx| {
            store.patch_config(|config| config.md_outline_visible = Some(next), cx)
        });
        cx.notify();
    }

    /// 目录栏:顶层标题按级缩进,点一条滚到那一节;当前读到的那一节高亮
    /// (视口顶上那一块之前的最后一个标题),滚动正文时跟着走。
    ///
    /// 只画文字,不画底色:着色由容器层统一承担(背景图皮肤下要透出氛围图,
    /// 见 `FileViewer::render` 的注释),这里只用一条分隔线与正文分开。
    fn render_md_outline(&self, outline: &[MdHeading], cx: &mut Context<Self>) -> gpui::AnyElement {
        let top_block = self.md_list.logical_scroll_top().item_ix;
        let current = outline
            .iter()
            .rposition(|heading| heading.block <= top_block);
        // 高亮换了一条(正文滚过一节、点了一条、刚打开目录)才请求把它滚进目录栏
        // 可视区:每帧都请求的话,用户手动滚目录栏看别处会被立刻拽回来
        if self.outline_active.replace(current) != current
            && let Some(ix) = current
        {
            self.outline_scroll.scroll_to_item(ix);
        }
        let min_level = outline
            .iter()
            .map(|heading| heading.level)
            .min()
            .unwrap_or(1);
        let items = outline.iter().enumerate().map(|(ix, heading)| {
            let depth = f32::from(heading.level.saturating_sub(min_level).min(4));
            let active = current == Some(ix);
            let block = heading.block;
            let text = gpui::SharedString::from(heading.text.clone());
            div()
                .id(("file-viewer-md-outline-item", ix))
                .w_full()
                .flex()
                .items_center()
                .pl(px(10.0 + depth * 14.0))
                .pr(px(10.0))
                .py(px(5.0))
                .rounded(px(4.0))
                .cursor_pointer()
                .wave_rounded(px(4.0))
                .text_size(ui::font_px(13.0))
                .when(active, |el| {
                    el.bg(ui::accent_subtle()).text_color(ui::accent())
                })
                .when(!active, |el| {
                    el.text_color(if heading.level == min_level {
                        ui::text_primary()
                    } else {
                        ui::text_secondary()
                    })
                    .hover(|el| el.bg(ui::with_alpha(ui::text_primary(), 0.06)))
                })
                .child(div().min_w_0().truncate().child(text.clone()))
                .tip(text)
                .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                    this.scroll_md_to_block(block, cx)
                }))
        });
        div()
            .id("file-viewer-md-outline")
            .flex_none()
            .w(px(MD_OUTLINE_WIDTH))
            .h_full()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(ui::border_subtle())
            .child(
                div()
                    .flex_none()
                    .px(px(18.0))
                    .pt(px(18.0))
                    .pb(px(10.0))
                    .text_size(ui::font_px(13.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(ui::text_muted())
                    .child(t("fileViewer", "outline")),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .relative()
                    .child(
                        div()
                            .id("file-viewer-md-outline-list")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.outline_scroll)
                            .px(px(8.0))
                            .pb(px(16.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .children(items),
                    )
                    .child(self.scrollbar_overlay(
                        "file-viewer-md-outline-scrollbar",
                        &self.outline_scroll,
                    )),
            )
            .into_any_element()
    }

    /// 预览态的正文当前目录:相对路径的图片 / 资源按它解析。
    fn preview_base_dir(&self) -> PathBuf {
        self.current_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default()
    }

    /// 预览态要渲染的源码:切到预览那一刻的草稿快照,没有草稿就用磁盘现内容。
    ///
    /// 借出去而不是 clone —— 这条每帧都走(滚动即重画),而正文动辄几十 KB。
    pub(super) fn preview_source(&self) -> &str {
        self.preview_draft.as_deref().unwrap_or(self.doc.disk())
    }

    /// 正文分块(带缓存,见 [`MdCache`])。源码或所在目录变了才重切。
    /// 返回 `(分块, 代次)`,代次每重切一次 +1(见 [`MdCache::generation`])。
    ///
    /// 重切时顺手把文档里已经没有的 mermaid 图表从资源系统里放掉
    /// ([`Self::release_stale_mermaid`]),`window` / `cx` 只为这一件事。
    fn md_blocks(
        &self,
        source: &str,
        base_dir: &Path,
        local_resources: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> (Rc<Vec<(f32, MdBlock)>>, u64) {
        // 先把命中与否算完再撒手,别让 borrow 活到 borrow_mut 那一行
        let (hit, last_generation) = {
            let cache = self.md_cache.borrow();
            let hit = cache.as_ref().and_then(|c| {
                (c.source == source
                    && c.base_dir == base_dir
                    && c.local_resources == local_resources)
                    .then(|| (c.blocks.clone(), c.generation))
            });
            (hit, cache.as_ref().map_or(0, |c| c.generation))
        };
        if let Some(hit) = hit {
            return hit;
        }
        let generation = last_generation + 1;

        let doc = split_md_document(source);
        let blocks: Vec<(f32, MdBlock)> = doc
            .segs
            .into_iter()
            .enumerate()
            .map(|(ix, seg)| {
                let mt = block_top_margin(ix, &seg);
                let block = match seg {
                    // 交给 TextView 的段里还可能有**内联**图片(列表项 / 引用块 /
                    // 表格格子),它们的本地路径得先转成 file:// 才画得出来
                    // (见 rewrite_md_image_urls);块级图片行不走这里,
                    // 拿的是拆好的原始 url
                    MdSegment::Text(text) => MdBlock::Text(if local_resources {
                        rewrite_md_image_urls(&text, base_dir).into()
                    } else {
                        sanitize_remote_markdown(&text).into()
                    }),
                    MdSegment::Table(mut table) => {
                        for cell in table
                            .header
                            .iter_mut()
                            .chain(table.rows.iter_mut().flatten())
                        {
                            *cell = if local_resources {
                                rewrite_md_image_urls(cell, base_dir)
                            } else {
                                sanitize_remote_markdown(cell)
                            };
                        }
                        MdBlock::Table(table)
                    }
                    MdSegment::Images(images) => MdBlock::Images(images),
                    // 围栏原文按与 Text 段相同的口径过一遍(代码块里没有活动构造,
                    // 两个函数对它都是恒等,过一遍只是不让它成为口径上的例外)
                    MdSegment::Mermaid { code, raw } => MdBlock::Mermaid {
                        code: code.into(),
                        fallback: if local_resources {
                            rewrite_md_image_urls(&raw, base_dir).into()
                        } else {
                            sanitize_remote_markdown(&raw).into()
                        },
                    },
                    // 原样交出去,不过改写与清洗(理由见 MdBlock::Frontmatter)
                    MdSegment::Frontmatter(raw) => MdBlock::Frontmatter(raw.into()),
                };
                (mt, block)
            })
            .collect();

        self.release_stale_mermaid(&blocks, window, cx);
        self.release_stale_images(&blocks, base_dir, local_resources, window, cx);

        let blocks = Rc::new(blocks);
        *self.md_cache.borrow_mut() = Some(MdCache {
            source: source.to_string(),
            base_dir: base_dir.to_path_buf(),
            local_resources,
            generation,
            blocks: blocks.clone(),
            outline: Rc::new(doc.outline),
        });
        (blocks, generation)
    }

    /// 重切分块后,把要过但新分块里已经没有的 mermaid 图表放掉(理由见
    /// [`Self::mermaid_requested`])。按图表文本比,不按 key 比:主题切换后旧配色
    /// 的那份也一并放掉 —— 切回来重画一次是 ms 级的事,留着是几 MB 的显存。
    fn release_stale_mermaid(&self, blocks: &[(f32, MdBlock)], window: &mut Window, cx: &mut App) {
        let mut requested = self.mermaid_requested.borrow_mut();
        if requested.is_empty() {
            return;
        }
        let live: HashSet<&str> = blocks
            .iter()
            .filter_map(|(_, block)| match block {
                MdBlock::Mermaid { code, .. } => Some(&**code),
                _ => None,
            })
            .collect();
        let stale: Vec<MermaidKey> = requested
            .iter()
            .filter(|key| !live.contains(&*key.code))
            .cloned()
            .collect();
        for key in &stale {
            requested.remove(key);
        }
        release_mermaid_assets(&stale, cx, Some(window));
    }

    /// 重切分块后,撤掉本页签对新分块里已经没有的图片的持有(改了图片链接、
    /// 删了图片行、所在目录变了)。别的页签还在用的由账本留着,见 [`super::images::HoldTable`]。
    ///
    /// 在渲染途中放是安全的:所有 render / prepaint 都先于本帧任何 paint
    /// (`window.rs` 的 `draw_roots`),这些图本帧不会再被画;上一帧的场景在
    /// 本帧画完后就被替换,不会再呈现。
    fn release_stale_images(
        &self,
        blocks: &[(f32, MdBlock)],
        base_dir: &Path,
        local_resources: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        let stale: Vec<Resource> = {
            let mut requested = self.images_requested.borrow_mut();
            if requested.is_empty() {
                return;
            }
            let live = md_image_resources(blocks, base_dir, local_resources);
            requested.extract_if(|key| !live.contains(key)).collect()
        };
        release_viewer_images(stale, cx, Some(window));
    }

    /// 让 [`Self::md_list`] 与当前分块对齐:块数变了、分块代次变了(源码或所在
    /// 目录变)、视口宽变了(拖分栏 / 缩放窗口,块高全部作废)三种情况都重置列表
    /// 让它重新量高,但**保住逻辑滚动位置**(块序号 + 块内偏移)—— `reset` 会把
    /// 位置清零,这里先存后还;块数变少时 `scroll_to` 自己夹到末尾。
    ///
    /// 宽度看的是列表**上一帧**的布局边界:`gpui::list` 自己在 prepaint 里发现
    /// 变宽会把块高作废,但只重量视口内的块,视口外的按 0 计,滚动条就会随着
    /// 滚动一路乱跳;这里晚一帧补一次全量测量(`measure_all` 经 `reset` 重新
    /// 武装),代价与旧路径的一帧相同,只在真的变宽时付。首帧的宽是 0,不算变。
    fn sync_md_list(&self, block_count: usize, generation: u64) {
        let width = self.md_list.viewport_bounds().size.width;
        let (last_generation, last_width) = self.md_list_sync.get();
        let width_changed = last_width != px(0.0) && width != last_width;
        if self.md_list.item_count() != block_count
            || generation != last_generation
            || width_changed
        {
            let keep = self.md_list.logical_scroll_top();
            self.md_list.reset(block_count);
            self.md_list.scroll_to(keep);
        }
        self.md_list_sync.set((generation, width));
    }

    /// 富文本排版。markdown 与 html 两支预览共用一份 —— 两边走的是
    /// gpui-component 的同一个渲染器,样式没有理由分家。
    ///
    /// 对齐原版 `.md-preview`(styles.css:814-887):基准 1.08rem ≈ 14px
    /// (root=uiFontSize,走 ui::font_px 保持随设置缩放)、行高 1.7、标题
    /// 1.8/1.4/1.15/1em、段距 0.8em、代码块 0.85em —— TextView 默认基准吃
    /// gpui 的 16px、标题倍率 2/1.5/1.25,整体明显偏大(用户实测)。
    fn preview_text_style(&self, cx: &mut Context<Self>) -> TextViewStyle {
        let mut code_block = gpui::StyleRefinement::default();
        {
            // `refine_style` 排在组件自己的 `.text_size(mono_font_size)` 之后,
            // 这里的字号能赢(node.rs:384-386)
            let text = &mut code_block.text;
            text.font_size = Some(ui::font_px(11.9).into());
            text.line_height = Some(gpui::relative(1.6));
        }
        // 右上角常驻复制按钮(见 render_md_item),正文让出那一行
        let code_block = reserve_code_actions_space(code_block);
        TextViewStyle {
            highlight_theme: cx.theme().highlight_theme.clone(),
            is_dark: cx.theme().mode.is_dark(),
            heading_base_font_size: ui::font_px(14.0),
            // 段间距曾按原版 p margin 0.8em 压到 0.7rem,用户体感偏密 ——
            // 回到组件默认 1rem(16px,也接近原版 ul 的浏览器默认 margin 档)
            paragraph_gap: gpui::rems(1.0),
            code_block,
            // 行内 code 对齐原版 `.md-preview code`:字 --accent 橙、底 --bg-elevated。
            // 0.6.2 起 TextViewStyle 有了 inline_code 钩子(设了的字段赢,None 沿用
            // 主题默认),不再借全局 `Theme.colors.accent` 换底
            inline_code: gpui::HighlightStyle {
                color: Some(ui::accent()),
                background_color: Some(ui::bg_elevated()),
                ..Default::default()
            },
            ..Default::default()
        }
        .heading_font_size(|level, base| match level {
            1 => base * 1.8,
            2 => base * 1.4,
            3 => base * 1.15,
            _ => base,
        })
    }

    /// 预览滚动壳:内容器挂上 [`Self::preview_scroll`](进度跨卸载存活),
    /// 再叠一层滚动条(见 [`Self::scrollbar_overlay`])。html 预览用;markdown
    /// 预览的滚动由 `gpui::list` 自己管,见 [`Self::render_markdown`]。
    fn preview_scroll_shell(
        &self,
        bar_id: &'static str,
        content: gpui::Stateful<gpui::Div>,
    ) -> gpui::AnyElement {
        div()
            .size_full()
            .relative()
            .child(content.track_scroll(&self.preview_scroll))
            .child(self.scrollbar_overlay(bar_id, &self.preview_scroll))
            .into_any_element()
    }

    /// 叠在滚动内容之上的滚动条层(显隐跟主题的 `scrollbar_show`,默认滚动时
    /// 现身、闲置淡出,与终端滚动条同口径)。
    ///
    /// 滚动条要自己套一层 `absolute` + 四边贴 0 的壳,理由与 `menu.rs` 那处相同:
    /// `Scrollbar` 元素自身是 absolute 却不带 inset,直接塞进流式布局会被 taffy
    /// 按静态位置摆到内容下方去。壳上没有监听器,不挡内容的点击与选择。
    fn scrollbar_overlay<H: gpui_component::scroll::ScrollbarHandle + Clone>(
        &self,
        bar_id: &'static str,
        handle: &H,
    ) -> gpui::Div {
        div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .bottom_0()
            .child(Scrollbar::vertical(handle).id(bar_id))
    }

    /// Markdown 预览。样式对照 `src/styles.css:813-943` 的 `.md-preview`:
    /// 容器 `p-6 max-w-[860px] mx-auto`、段间距 1 rem、正文 1.08rem/1.7。
    ///
    /// 代码块高亮是**改善**(原版 `.md-preview pre code` 只设颜色不做高亮),
    /// 且与编辑器同一份 `highlight_theme`,两处颜色一致。
    ///
    /// # 为什么是 `gpui::list` 而不是 `overflow_y_scroll`
    ///
    /// GPUI 没有跨帧的布局缓存:一次 notify = 整棵元素树重建 + taffy 全量布局。
    /// 非虚拟化容器下滚一格就把整篇文档重排一遍,视口外的也不例外。2026-09-09
    /// 对一份 65 KB / 17 张表 / 226 个列表项的文档采样(debug 带符号):主线程
    /// 90% 在 `Window::draw`,其中 **taffy 布局 81.5%**、元素构建 6.6%、文本整形
    /// 6.4%(DirectWrite 本身 0.18%,行排版有缓存)、绘制 <2%;装机版实测每滚
    /// 一格 130ms(≈8fps),同文件源码视图 16ms。成本 ∝ 元素数,不 ∝ 字节数
    /// (每个表格格子 ≈0.04ms,列表项比同文字段落贵 1.7 倍),release 只比 debug
    /// 快 1.3 倍 —— 编译优化救不了,只能不排视口外的东西。
    ///
    /// 于是这里一块([`MdBlock`])一项交给 `gpui::list`:只有视口 ± overdraw 里的
    /// 块会被 [`Self::render_md_item`] 建出来、参与布局;块高量过就记在
    /// [`Self::md_list`] 里,拖分栏 / 改源码时由 [`Self::sync_md_list`] 作废重量。
    /// 只留第一屏内容的对照文档实测 28ms/帧,这就是虚拟化后的预期档位。
    ///
    /// 已知取舍:① 滚出视口的块的 TextView 状态(含选区)随 element state 一起
    /// 回收,滚回来重新解析那一块(几百微秒);② 滚轮步长由 list 写死为每行 20px,
    /// 比 `overflow_y_scroll` 按行高算的略慢;③ 水平内边距放在每一项上而不是
    /// 列表上 —— list 的 padding 只影响纵向,横向不缩项宽。
    pub(super) fn render_markdown(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let base_dir = self.preview_base_dir();
        // 表格、图片与 mermaid 图表拆出来自绘(组件表格单行截断、图片只认网络
        // URI、mermaid 只会画成代码,见 split_md_document 一节的说明),其余段落照走
        // TextView。分块结果跨帧缓存(见 MdCache)——「滚一格重 render 一遍」
        // 这条路上,每帧重切 40 KB 正文是白烧。
        let (blocks, generation) = self.md_blocks(
            self.preview_source(),
            &base_dir,
            !self.source.is_untrusted(),
            window,
            cx,
        );
        self.sync_md_list(blocks.len(), generation);
        let content = div()
            .size_full()
            .text_size(ui::font_px(14.0))
            // 原版 .md-preview 是 1.7;数值对齐后用户仍觉得密(体感口径),
            // 放宽到 1.85 —— 表格格子行高同源跟随
            .line_height(gpui::relative(1.85))
            .child(
                list(self.md_list.clone(), cx.processor(Self::render_md_item))
                    .size_full()
                    // 原版容器 p-6 的纵向那一半;横向的在每一项上(见方法注释)
                    .pt(px(24.0))
                    .pb(px(24.0)),
            );
        let body = div()
            .size_full()
            .relative()
            .child(content)
            .child(self.scrollbar_overlay("file-viewer-md-scrollbar", &self.md_list));
        // 目录栏在左(对照 PDF 阅读器的目录)。开合会改正文宽度,块高由
        // sync_md_list 的「视口宽变了」那一支作废重量,滚动位置保住。
        //
        // 开合动画:正文宽度**一次跳到位**(给宽度补间的话每帧都要让虚拟列表重量块高),
        // 只让目录栏内容在裁剪层里横向滑 —— 打开时目录栏那一栏当场占好,内容从左缘外滑进来;
        // 收起时正文当场铺满,一层短暂的出场层画着旧目录栏滑出左缘
        let outline = self.md_cache.borrow().as_ref().map(|c| c.outline.clone());
        let available = outline
            .as_ref()
            .is_some_and(|outline| outline.len() >= MD_OUTLINE_MIN_HEADINGS);
        let open = md_outline_visible(cx);
        let openness = self.md_outline_openness(open, available, window);
        match outline {
            Some(outline) if available && open => {
                let panel = self.render_md_outline(&outline, cx);
                let column = if openness >= 1.0 {
                    panel
                } else {
                    div()
                        .flex_none()
                        .w(px(MD_OUTLINE_WIDTH))
                        .h_full()
                        .relative()
                        .overflow_hidden()
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .left(px(outline_offset(openness, MD_OUTLINE_WIDTH)))
                                .w(px(MD_OUTLINE_WIDTH))
                                .h_full()
                                .child(panel),
                        )
                        .into_any_element()
                };
                div()
                    .size_full()
                    .flex()
                    .child(column)
                    .child(div().flex_1().min_w_0().h_full().child(body))
                    .into_any_element()
            }
            // 收起途中:正文已铺满,出场层叠在正文左侧滑走。目录栏本身不刷底色(着色归
            // 容器层),出场层得自己垫一层页面底色,否则底下正文的字会透上来;不接鼠标 ——
            // 拦鼠标的是**最后一个子元素**那张透明罩:`occlude` 挂在容器上只挡先于它插入的
            // 命中框,目录项是后插入的、在它之上,照样点得到(同 `motion_kit::push_pair`)
            Some(outline) if available && openness > 0.0 => div()
                .size_full()
                .relative()
                .child(body)
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .w(px(MD_OUTLINE_WIDTH))
                        .h_full()
                        .overflow_hidden()
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .left(px(outline_offset(openness, MD_OUTLINE_WIDTH)))
                                .w(px(MD_OUTLINE_WIDTH))
                                .h_full()
                                // 外置主题包下 `bg_document` 可能带半透明,退场滑走层用不透明 `bg_overlay` 防止透出正文重影
                                .bg(ui::bg_overlay())
                                .child(self.render_md_outline(&outline, cx))
                                .child(div().absolute().inset_0().occlude()),
                        ),
                )
                .into_any_element(),
            _ => body.into_any_element(),
        }
    }

    /// md 目录栏这一帧的开合程度(0 = 收起,1 = 展开,已缓动;见 `render_markdown`)。
    ///
    /// 只有**本页签**刚点过「目录」按钮才补间([`FileViewer::outline_toggled`]):开关是
    /// 所有页签共用的一份配置,别的页签跟着它变时直接到位;标题不够数、出不了目录栏时也
    /// 直接到位。动画中顺手要下一帧。
    fn md_outline_openness(&self, open: bool, available: bool, window: &Window) -> f32 {
        let now = Instant::now();
        let target = if open { 1.0 } else { 0.0 };
        let animate = self.outline_toggled.replace(false);
        let tween = match self.outline_slide.get() {
            Some(mut tween) if available => {
                if (tween.target() - target).abs() > f32::EPSILON {
                    if animate {
                        tween.retarget_at(target, now);
                    } else {
                        tween = outline_tween(open);
                    }
                }
                tween
            }
            _ => outline_tween(open),
        };
        self.outline_slide.set(Some(tween));
        if tween.running_at(now) {
            window.request_animation_frame();
        }
        tween.value_at(now)
    }

    /// 虚拟化列表的一项 = 一块正文([`MdBlock`]),只有视口附近的块会被调到
    /// (见 [`Self::render_markdown`])。行根必须撑满列表宽(`w_full`,否则里面
    /// `relative()` 的宽度没有参照),再按原版 `.md-preview` 收成 860px 居中列。
    ///
    /// 段落 id 按块序编,文档不变即稳定,TextView 的解析结果与选区靠它跨帧复用。
    fn render_md_item(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        // 缓存一定已由本帧的 render_markdown 填好;拿 Rc 就撒手,别让 borrow
        // 活到下面 render_md_images 的 &self 调用
        let blocks = self.md_cache.borrow().as_ref().map(|c| c.blocks.clone());
        let Some((mt, block)) = blocks.as_ref().and_then(|blocks| blocks.get(ix)) else {
            return div().into_any_element();
        };
        let style = self.preview_text_style(cx);
        let md_extensions = (!self.source.is_untrusted()).then_some(&self.md_image_extensions);
        // 块间距按原版纵向节奏由这里统一给(em 基准,随 uiFontSize 缩放),
        // TextView 内部的 paragraph_gap 在非虚拟化路径上是坏的(见 split_md_document
        // 注释)
        let content = match block {
            MdBlock::Text(text) => TextView::markdown(
                gpui::SharedString::from(format!("file-viewer-md-body-{ix}")),
                text.clone(),
            )
            .style(style.clone())
            .selectable(true)
            .on_link_click(self.preview_link_handler(cx))
            .when_some(md_extensions, |el, ext| el.markdown_extensions(ext.clone()))
            // 围栏代码块右上角的复制按钮(见 code_copy 模块注释);mermaid 围栏
            // 在分块时已拆成 MdBlock::Mermaid、画成图,不走这里
            .code_block_actions(code_copy_actions(&self.code_copy, ix))
            .into_any_element(),
            // 只有这一块开 frontmatter(理由见 markdown::split_parse_options):画成
            // 一个 yml / toml 代码块,同样挂复制按钮
            MdBlock::Frontmatter(text) => frontmatter_text_view(
                gpui::SharedString::from(format!("file-viewer-md-frontmatter-{ix}")),
                text.clone(),
            )
            .style(style.clone())
            .selectable(true)
            .code_block_actions(code_copy_actions(&self.code_copy, ix))
            .into_any_element(),
            MdBlock::Table(table) => render_md_table(ix, table, &style, md_extensions, window, cx),
            MdBlock::Images(images) => {
                self.render_md_images(ix, images, MARKDOWN_CONTENT_MAX_WIDTH, window, cx)
            }
            MdBlock::Mermaid { code, fallback } => self.render_md_mermaid(
                ix,
                code,
                fallback,
                &style,
                MARKDOWN_CONTENT_MAX_WIDTH,
                window,
                cx,
            ),
        };
        div()
            .w_full()
            .px(px(24.0))
            .child(
                div()
                    .w_full()
                    .max_w(px(MARKDOWN_CONTENT_MAX_WIDTH))
                    .min_w_0()
                    .mx_auto()
                    .when(*mt > 0.0, |el| el.mt(ui::font_px(*mt)))
                    .child(content),
            )
            .into_any_element()
    }

    /// Trusted local HTML preview。Windows / macOS 先走系统 WebView(见 [`super::webview`]),
    /// 效果与浏览器一致;建不起来或在 Linux 上时回落到下面的**富文本简版渲染** ——
    /// `TextView::html` 与 markdown 那支是同一个渲染器:标题 / 段落 / 列表 /
    /// 表格 / 图片 / 链接认得,CSS 与脚本一概不跑,带样式的页面会走样。
    ///
    /// 简版配套两条:顶上一句说明写清楚它是简版,工具栏常驻「用浏览器打开」给真效果
    /// 的出口。图片与其它本地资源靠 [`rewrite_html_urls`] 转 `file://`(原版是
    /// `convertFileSrc`),由 [`super::PreviewHttpClient`] 读盘。
    pub(super) fn render_html(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        debug_assert!(!self.source.is_untrusted());
        #[cfg(any(windows, target_os = "macos"))]
        if let Some(webview) = self.render_web_preview(super::webview::PageKind::Html, window, cx) {
            return webview;
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        let _ = window;
        let source = rewrite_html_urls(self.preview_source(), &self.preview_base_dir());
        let style = self.preview_text_style(cx);
        let content = div()
            .id("file-viewer-html")
            .size_full()
            .overflow_y_scroll()
            .p(px(24.0))
            .text_size(ui::font_px(14.0))
            .line_height(gpui::relative(1.85))
            .child(
                div()
                    .w_full()
                    .max_w(px(MARKDOWN_CONTENT_MAX_WIDTH))
                    .min_w_0()
                    .mx_auto()
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    // 说明条:别让人对着走样的排版猜是不是文件坏了
                    .child(
                        div()
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(ui::border_subtle())
                            .bg(ui::bg_elevated())
                            .text_size(ui::font_px(12.0))
                            .text_color(ui::text_muted())
                            .child(t("fileViewer", "htmlPreviewNote")),
                    )
                    .child(
                        TextView::html("file-viewer-html-body", source)
                            .style(style)
                            .selectable(true)
                            .on_link_click(self.preview_link_handler(cx))
                            // `<pre>` 也是代码块,与 markdown 预览同一颗复制按钮
                            .code_block_actions(code_copy_actions(&self.code_copy, 0)),
                    ),
            );
        self.preview_scroll_shell("file-viewer-html-scrollbar", content)
    }
}

#[cfg(test)]
#[path = "preview_tests.rs"]
mod tests;
