//! 助手正文里的数学公式（R3#41，orca `chat-markdown-math-*` + KaTeX）：`$…$` 行内、`$$…$$`
//! 展示式。
//!
//! 管线：Markdown 解析器（gpui-base 默认开着 `math_text` / `math_flow`）给出公式节点 → 这里的
//! 两个插件接管 → `latex-rust` 排版成 SVG（字形是 STIX Two Math 轮廓）→ gpui 自带的
//! `SvgRenderer` 栅格化（同 Mermaid，挂在 gpui 资源系统上后台渲染、好了自动重画）。
//!
//! - 行内公式是正文行里的原生行内元素，按排版结果的基线对齐周围文字；价格、shell 变量这类
//!   `$` 文字由 `accept_inline_math` 退回原文（orca `markdown-math-rules`）；
//! - 写在一行里的 `$$…$$`（解析器给的是行内公式节点）独占一段时按展示式居中画，与文字同段时
//!   仍是行内公式（orca `displayMath`）；
//! - 排不出来（语法错、不支持的命令）或还在渲染：行内退回原文，展示式退回等宽原文块
//!   （orca：无效公式显示可读的原文，不出错误 UI）；
//! - 复制按原文（含定界符）。
//!
//! 与 orca 的差异：不认 `\(…\)` / `\[…\]` 定界（markdown-rs 把 `\(` 当转义）；展示式超宽时
//! 横向滚动、不缩小。

use std::future::Future;
use std::sync::{Arc, LazyLock};

use gpui::{
    App, ImageSource, InteractiveElement, IntoElement, ParentElement, StatefulInteractiveElement,
    Styled, Window, div, img, px,
};
use gpui_component::text::{
    InlineElement, InlineRenderContext, MarkdownExtensions, MarkdownNode, MarkdownParseContext,
    MarkdownPlugin, markdown_ast,
};
use latex_rust::{Dim, MathFont, MathStyle, SvgOptions, layout_with_em_size_pt, parse, render_svg};
use mt_app_core::agent_session::accept_inline_math;

/// 展示式公式比正文大一档（KaTeX `.katex-display` 是 1.21em）。
const DISPLAY_SCALE: f32 = 1.21;

/// 内嵌的 STIX Two Math（解析一次，进程内共用）。
static MATH_FONT: LazyLock<Option<MathFont>> = LazyLock::new(|| match MathFont::stix_two_math() {
    Ok(font) => Some(font),
    Err(err) => {
        tracing::warn!(error = %err, "数学字体加载失败，公式退回原文");
        None
    }
});

/// 助手正文 TextView 用的扩展（全局一份：同一份克隆修订号不变，TextView 不重新解析）。
pub(super) static MATH_EXTENSIONS: LazyLock<MarkdownExtensions> = LazyLock::new(|| {
    MarkdownExtensions::default()
        .plugin(MathBlockPlugin)
        .plugin(MathInlinePlugin)
});

/// 一条公式（插件解析出的数据）。
struct MathSource {
    latex: Arc<str>,
    display: bool,
}

/// [`MathAsset`] 的键：字号与颜色变了要重画。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct MathKey {
    latex: Arc<str>,
    display: bool,
    /// 字号（逻辑像素 × 100，取整）。
    font_px_x100: u32,
    /// 字色 `0xRRGGBBAA`。
    color: u32,
}

impl MathKey {
    fn new(latex: &Arc<str>, display: bool, font_px: f32, color: gpui::Hsla) -> Self {
        let rgba = gpui::Rgba::from(color);
        let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
        Self {
            latex: latex.clone(),
            display,
            font_px_x100: (font_px.max(1.0) * 100.0).round() as u32,
            color: (byte(rgba.r) << 24) | (byte(rgba.g) << 16) | (byte(rgba.b) << 8) | byte(rgba.a),
        }
    }

    fn font_px(&self) -> f32 {
        self.font_px_x100 as f32 / 100.0
    }
}

/// 排好、画好的一条公式（尺寸是逻辑像素）。
pub(super) struct MathImage {
    image: Arc<gpui::RenderImage>,
    width: f32,
    height: f32,
    /// 顶边到基线的距离。
    baseline: f32,
}

/// 排版 / 栅格化失败的原因（只进日志；界面上退回原文）。
#[derive(Clone, Debug)]
pub(super) struct MathError(Arc<str>);

/// 公式 → 位图，挂在 gpui 资源系统上：同一 key 只渲染一次、后台线程跑、好了重画当前视图。
pub(super) enum MathAsset {}

impl gpui::Asset for MathAsset {
    type Source = MathKey;
    type Output = Result<Arc<MathImage>, MathError>;

    #[allow(clippy::manual_async_fn)]
    fn load(
        source: Self::Source,
        cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        let renderer = cx.svg_renderer();
        async move { render_math_image(&source, &renderer) }
    }
}

fn dim_f32(d: &Dim) -> f32 {
    d.to_dec_string().parse::<f32>().unwrap_or(0.0)
}

/// 公式排成 SVG，连同逻辑像素尺寸。SVG 的 `width` / `height` 单位是 pt（1pt = 4/3 px），
/// 所以 em 取 `字号 × 0.75` pt，栅格出来的自然尺寸正好是逻辑像素。
pub(super) fn render_math_svg(
    latex: &str,
    display: bool,
    font_px: f32,
    color: u32,
) -> Result<(String, f32, f32, f32), MathError> {
    let font = MATH_FONT
        .as_ref()
        .ok_or_else(|| MathError("math font unavailable".into()))?;
    fn err(e: impl std::fmt::Display) -> MathError {
        MathError(e.to_string().into())
    }
    let ast = parse(latex).map_err(err)?;
    let style = if display {
        MathStyle::Display
    } else {
        MathStyle::Text
    };
    let em_pt = Dim::parse(&format!("{:.3}", font_px * 0.75));
    let tree = layout_with_em_size_pt(&ast, font, style, &em_pt).map_err(err)?;
    let options = SvgOptions {
        font_size_pt: em_pt,
        color: latex_rust::Color::rgb(
            ((color >> 24) & 0xff) as u8,
            ((color >> 16) & 0xff) as u8,
            ((color >> 8) & 0xff) as u8,
        ),
        display,
    };
    let svg = render_svg(&tree, font, &options).map_err(err)?;
    let (w, h, d) = (
        dim_f32(&tree.width),
        dim_f32(&tree.height),
        dim_f32(&tree.depth),
    );
    if w <= 0.0 || h + d <= 0.0 {
        return Err(MathError("empty formula".into()));
    }
    Ok((svg, w * font_px, (h + d) * font_px, h * font_px))
}

fn render_math_image(
    key: &MathKey,
    renderer: &gpui::SvgRenderer,
) -> Result<Arc<MathImage>, MathError> {
    let (svg, width, height, baseline) =
        render_math_svg(&key.latex, key.display, key.font_px(), key.color)?;
    let image = renderer
        .render_single_frame(svg.as_bytes(), 1.0)
        .map_err(|err| MathError(err.to_string().into()))?;
    Ok(Arc::new(MathImage {
        image,
        width,
        height,
        baseline,
    }))
}

fn math_node(name: &str, latex: String, display: bool, source: &str) -> MarkdownNode {
    MarkdownNode::new(
        name.to_string(),
        MathSource {
            latex: latex.into(),
            display,
        },
    )
    .text(source.to_string())
    .markdown(source.to_string())
}

/// 行内公式插件。
struct MathInlinePlugin;

impl MarkdownPlugin for MathInlinePlugin {
    fn name(&self) -> &str {
        "mt-math-inline"
    }

    fn parse(
        &self,
        node: &markdown_ast::Node,
        cx: &MarkdownParseContext<'_>,
    ) -> Option<MarkdownNode> {
        let markdown_ast::Node::InlineMath(_) = node else {
            return None;
        };
        let source = cx.node_source(node)?;
        let next = node
            .position()
            .and_then(|p| cx.source().get(p.end.offset..))
            .and_then(|rest| rest.chars().next());
        let (latex, display) = accept_inline_math(source, next)?;
        Some(math_node(self.name(), latex, display, source))
    }

    fn render_inline(
        &self,
        node: &MarkdownNode,
        context: &InlineRenderContext,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<InlineElement> {
        let data = node.data::<MathSource>()?;
        let font_px = f32::from(context.font_size());
        let key = MathKey::new(
            &data.latex,
            data.display,
            font_px,
            context.text_style().color,
        );
        let math = match window.use_asset::<MathAsset>(&key, cx)? {
            Ok(math) => math,
            Err(err) => {
                tracing::debug!(error = %err.0, latex = %data.latex, "行内公式排不出来，退回原文");
                return None;
            }
        };
        Some(
            InlineElement::new(
                div()
                    .debug_selector(|| "agent-math-inline".into())
                    .w(px(math.width))
                    .h(px(math.height))
                    .child(img(ImageSource::Render(math.image.clone())).size_full()),
            )
            .with_baseline(px(math.baseline)),
        )
    }
}

/// 展示式块的数据：一条或几条公式。
struct MathBlockSource {
    formulas: Vec<Arc<str>>,
}

/// 一段里只有写成一行的 `$$…$$`（中间只夹空白 / 换行）时，这几条按展示式居中画（orca
/// `chat-markdown-math-nodes.ts` 的 `displayMath`：段落的子节点全是完整的 `$$` 公式、空白文字
/// 或换行，才把它们改成 `math-display`）。和文字写在同一段里的 `$$…$$` 照旧是行内公式。
fn display_paragraph_formulas(
    paragraph: &markdown_ast::Paragraph,
    cx: &MarkdownParseContext<'_>,
) -> Option<Vec<Arc<str>>> {
    let mut formulas = Vec::new();
    for child in &paragraph.children {
        match child {
            markdown_ast::Node::Text(text) if text.value.trim().is_empty() => {}
            markdown_ast::Node::Break(_) => {}
            markdown_ast::Node::InlineMath(_) => {
                let source = cx.node_source(child)?;
                match accept_inline_math(source, None)? {
                    (latex, true) => formulas.push(Arc::from(latex)),
                    (_, false) => return None,
                }
            }
            _ => return None,
        }
    }
    (!formulas.is_empty()).then_some(formulas)
}

/// 展示式公式插件（`$$` 独占的块，以及整段只有 `$$…$$` 的段落）。
struct MathBlockPlugin;

impl MarkdownPlugin for MathBlockPlugin {
    fn is_block(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        "mt-math-block"
    }

    fn parse(
        &self,
        node: &markdown_ast::Node,
        cx: &MarkdownParseContext<'_>,
    ) -> Option<MarkdownNode> {
        let (formulas, source) = match node {
            markdown_ast::Node::Math(math) => {
                if math.value.trim().is_empty() {
                    return None;
                }
                let source = cx.node_source(node).unwrap_or(&math.value);
                (vec![Arc::from(math.value.as_str())], source)
            }
            markdown_ast::Node::Paragraph(paragraph) => (
                display_paragraph_formulas(paragraph, cx)?,
                cx.node_source(node)?,
            ),
            _ => return None,
        };
        Some(
            MarkdownNode::new(self.name().to_string(), MathBlockSource { formulas })
                .text(source.to_string())
                .markdown(source.to_string()),
        )
    }

    fn render(&self, node: &MarkdownNode, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Some(data) = node.data::<MathBlockSource>() else {
            return div().into_any_element();
        };
        let style = window.text_style();
        let font_px = f32::from(style.font_size.to_pixels(window.rem_size())) * DISPLAY_SCALE;
        // 几条都先要一遍（同时开始渲染），全到了才画
        let results: Vec<_> = data
            .formulas
            .iter()
            .map(|latex| {
                let key = MathKey::new(latex, true, font_px, style.color);
                let result = window.use_asset::<MathAsset>(&key, cx);
                (key, result)
            })
            .collect();
        let mut rendered = Vec::with_capacity(results.len());
        for (key, result) in results {
            match result {
                Some(Ok(math)) => rendered.push((key, math)),
                other => {
                    if let Some(Err(err)) = other {
                        tracing::debug!(error = %err.0, latex = %key.latex, "展示式公式排不出来，退回原文");
                    }
                    // 还在渲染 / 排不出来：等宽原文（与没装插件时的代码块同样可读）
                    return crate::ui::mono(div().w_full().py(px(4.0)))
                        .child(node.as_markdown().to_string())
                        .into_any_element();
                }
            }
        }
        div()
            .w_full()
            .flex()
            .flex_col()
            .children(rendered.into_iter().map(|(key, math)| {
                div()
                    .id(gpui::SharedString::from(format!(
                        "agent-math-block-{:x}",
                        hash_key(&key)
                    )))
                    .debug_selector(|| "agent-math-block".into())
                    .w_full()
                    .py(px(4.0))
                    .overflow_x_scroll()
                    .flex()
                    // 居中靠子元素的 auto 外边距而不是 justify_center：比栏宽还宽时 auto 外边距
                    // 归零、溢出只朝右，横向滚动从公式开头滚得到（justify_center 会两头溢出，
                    // 左边那截永远滚不到）
                    .child(
                        div()
                            .debug_selector(|| "agent-math-block-formula".into())
                            .mx_auto()
                            .flex_none()
                            .w(px(math.width))
                            .h(px(math.height))
                            .child(img(ImageSource::Render(math.image.clone())).size_full()),
                    )
            }))
            .into_any_element()
    }
}

fn hash_key(key: &MathKey) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut h);
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 公式排成带尺寸与基线的_svg() {
        let (svg, w, h, baseline) =
            render_math_svg(r"\frac{1}{2} + x^2", false, 16.0, 0x112233ff).unwrap();
        assert!(
            svg.contains("<svg") && svg.contains("<path"),
            "字形是轮廓路径"
        );
        assert!(w > 16.0 && h > 16.0, "{w}×{h}");
        assert!(
            baseline > 0.0 && baseline < h,
            "基线在框里：{baseline} / {h}"
        );
        assert!(svg.to_ascii_lowercase().contains("#112233"), "字色进 SVG");
        // 展示式比行内大
        let (_, dw, dh, _) = render_math_svg(r"\sum_{i=1}^n i", true, 16.0, 0).unwrap();
        let (_, tw, th, _) = render_math_svg(r"\sum_{i=1}^n i", false, 16.0, 0).unwrap();
        assert!(dw * dh > tw * th);
        // 字号翻倍，尺寸跟着翻倍
        let (_, w2, h2, _) = render_math_svg(r"\frac{1}{2} + x^2", false, 32.0, 0).unwrap();
        assert!((w2 / w - 2.0).abs() < 0.05 && (h2 / h - 2.0).abs() < 0.05);
    }

    #[test]
    fn 排不出来的报错() {
        assert!(render_math_svg(r"\frac{1}{", false, 16.0, 0).is_err());
        assert!(render_math_svg(r"\notacommandxyz{1}", false, 16.0, 0).is_err());
    }
}
