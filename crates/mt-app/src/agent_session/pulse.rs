//! GUI 会话里的永续动画：转圈、透明度呼吸、扫光文字。
//!
//! 相位一律取 `mt_ui::motion` 的低频泵（最小化停泵、失焦 2fps），
//! **不用 `with_animation(..).repeat()` 与 gpui-component 的 `ShimmerText`**：这两条路只要挂在
//! 树上就每帧 `request_animation_frame`，gpui-fast 把它落成 `cx.notify(当前视图)` —— 一颗 8px
//! 的转圈就让整个 `AgentSessionView`（时间线可见行、输入框、刻度栏）按屏幕刷新率重建，AI 跑
//! 多久就满帧多久；「等你作答」那一行更是你离开多久就满帧多久。守门测试 `永续动画不走逐帧重绘`
//! 扫整个 `src/`。
//!
//! 前台分两档：转圈走 [`mt_ui::motion::pulse_phase`]（10fps，读得出「在转」就够）；呼吸与扫光走
//! [`mt_ui::motion::pulse_phase_smooth`]（跟随设置页「前台帧率」，默认 30fps、封顶 60）——
//! 10fps 下 2s 的呼吸只有 20 个台阶、扫光每拍跳出字宽的 7%，一眼看得出一顿一顿。
//!
//! 动画总开关（`terminalAnimations`）的口径与 `with_animation` 一致：gpui 那道闸 = `!总开关`
//! （见 `crate::motion`），关掉时呼吸 / 扫光停在 `with_animation` 会停的那一帧（相位 0）；
//! 转圈例外，只放慢不停（[`mt_ui::motion::spin_period`]，与 `ui::spinner` 同口径 —— 停住的
//! 「进行中」指示器读作卡死）。

use std::time::Duration;

use gpui::{
    App, Bounds, ContentMask, Element, ElementId, GlobalElementId, Hsla, InspectorElementId,
    IntoElement, LayoutId, LineLayout, ParentElement as _, Pixels, Point, RenderOnce, SharedString,
    StyleRefinement, Styled, StyledText, TextAlign, Window, WrapBoundary, div, point, px, size,
};
use gpui_component::{ActiveTheme as _, Colorize as _, StyledExt as _};
use mt_ui::icons::Shape;

use super::icons::icon;

/// 扫光一个来回的周期（与 `ShimmerText` 缺省的 2s 一致）。
const SHIMMER_PERIOD: Duration = Duration::from_secs(2);

// ─────────────────────────────── 转圈 ───────────────────────────────

/// 匀速转圈的矢量图标。`period` 是一圈的时长，减弱动效 / 总开关关掉时放慢到 2.4s。
#[derive(IntoElement)]
pub(super) struct SpinIcon {
    shapes: &'static [Shape],
    size: f32,
    color: Hsla,
    period: Duration,
}

pub(super) fn spin_icon(
    shapes: &'static [Shape],
    size: f32,
    color: Hsla,
    period: Duration,
) -> SpinIcon {
    SpinIcon {
        shapes,
        size,
        color,
        period,
    }
}

impl RenderOnce for SpinIcon {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let period = mt_ui::motion::spin_period(self.period);
        // 相位 0..1 一圈，`VectorIcon::rotation` 的单位也是「圈」
        let phase = mt_ui::motion::pulse_phase(period, window, cx);
        icon(self.shapes, self.size, self.color).rotation(phase)
    }
}

// ─────────────────────────────── 呼吸 ───────────────────────────────

/// orca `animate-pulse`：2s 一个周期，透明度在 1 与 0.5 之间起伏（余弦，相位 0 时为 1）。
pub(super) fn pulse_curve(phase: f32) -> f32 {
    let wave = (phase * std::f32::consts::TAU).cos();
    0.75 + 0.25 * wave
}

/// 给任意元素挂透明度呼吸：每拍按 `curve(相位)` 设 `opacity`，不另包一层（不改排版）。
#[derive(IntoElement)]
pub(super) struct Breathe<E: IntoElement + Styled + 'static> {
    el: E,
    period: Duration,
    curve: fn(f32) -> f32,
}

pub(super) fn breathe<E: IntoElement + Styled + 'static>(
    el: E,
    period: Duration,
    curve: fn(f32) -> f32,
) -> Breathe<E> {
    Breathe { el, period, curve }
}

impl<E: IntoElement + Styled + 'static> RenderOnce for Breathe<E> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let phase = breathe_phase(cx.reduce_motion(), || {
            mt_ui::motion::pulse_phase_smooth(self.period, window, cx)
        });
        self.el.opacity((self.curve)(phase))
    }
}

/// 闸关着（总开关关）就停在相位 0，且**不去登记泵** —— 谁都不挂泵，泵自然就停。
fn breathe_phase(gate_closed: bool, phase: impl FnOnce() -> f32) -> f32 {
    if gate_closed { 0.0 } else { phase() }
}

// ─────────────────────────────── 扫光 ───────────────────────────────

/// 进行中的标签文字（「Reasoning」「Compacting context…」）：一道柔边亮带从左扫到右。
///
/// 画法照搬 gpui-component 0.10 的 `ShimmerText`（Apache-2.0）：`StyledText` 负责排版与原色字形，
/// 再按 12 层逐渐收窄的裁剪窗把同一批字形用高光色叠画一遍；只把相位换成低频泵给的。字体、
/// 颜色、截断等照样从父级继承，或经 [`Styled`] 覆盖。
#[derive(IntoElement)]
pub(super) struct ShimmerLabel {
    text: SharedString,
    style: StyleRefinement,
}

pub(super) fn shimmer_label(text: impl Into<SharedString>) -> ShimmerLabel {
    ShimmerLabel {
        text: text.into(),
        style: StyleRefinement::default(),
    }
}

impl Styled for ShimmerLabel {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl RenderOnce for ShimmerLabel {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let container = div().min_w_0().refine_style(&self.style);
        if cx.reduce_motion() {
            return container
                .child(StyledText::new(self.text))
                .into_any_element();
        }
        let phase = mt_ui::motion::pulse_phase_smooth(SHIMMER_PERIOD, window, cx);
        let theme = cx.theme();
        let colors = theme.semantic_tokens().colors;
        container
            .child(ShimmerGlyphs {
                text: StyledText::new(self.text),
                background: colors.background,
                foreground: colors.foreground,
                dark: theme.is_dark(),
                phase,
            })
            .into_any_element()
    }
}

const SHIMMER_LAYER_COUNT: usize = 12;
/// 亮带半宽占文字宽度的比例。
const SHIMMER_SPREAD: f32 = 0.3;
/// 高光与字色明度差小于它就看不出来，改朝另一端取色。
const MIN_HIGHLIGHT_LIGHTNESS_GAP: f32 = 0.1;

struct ShimmerGlyphs {
    text: StyledText,
    background: Hsla,
    foreground: Hsla,
    dark: bool,
    phase: f32,
}

impl ShimmerGlyphs {
    fn paint_highlight(&self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        let masks = std::array::from_fn::<_, SHIMMER_LAYER_COUNT, _>(|layer| {
            shimmer_band_bounds(bounds, self.phase, layer).map(|bounds| ContentMask { bounds })
        });
        if masks.iter().all(Option::is_none) {
            return;
        }
        let color = shimmer_highlight_color(
            window.text_style().color,
            self.background,
            self.foreground,
            self.dark,
        );
        let layout = self.text.layout();
        let line_height = layout.line_height();
        let text_align = window.text_style().text_align;
        let mut line_origin = bounds.origin;

        window.paint_layer(bounds, |window| {
            for wrapped_line in layout.line_layouts() {
                let line = &wrapped_line.unwrapped_layout;
                let baseline_offset = point(
                    px(0.),
                    (line_height - line.ascent - line.descent) / 2. + line.ascent,
                );
                let mut wraps = wrapped_line.wrap_boundaries.iter().peekable();
                let mut glyph_origin = point(
                    aligned_origin_x(
                        line_origin,
                        bounds.size.width,
                        px(0.),
                        text_align,
                        line,
                        wraps.peek().copied(),
                    ),
                    line_origin.y,
                );
                let mut previous_glyph_position = Point::default();

                for (run_index, run) in line.runs.iter().enumerate() {
                    let glyph_size = cx
                        .text_system()
                        .bounding_box(run.font_id, line.font_size)
                        .size;
                    for (glyph_index, glyph) in run.glyphs.iter().enumerate() {
                        glyph_origin.x += glyph.position.x - previous_glyph_position.x;
                        if wraps.peek().is_some_and(|wrap| {
                            wrap.run_ix == run_index && wrap.glyph_ix == glyph_index
                        }) {
                            wraps.next();
                            glyph_origin.x = aligned_origin_x(
                                line_origin,
                                bounds.size.width,
                                glyph.position.x,
                                text_align,
                                line,
                                wraps.peek().copied(),
                            );
                            glyph_origin.y += line_height;
                        }
                        previous_glyph_position = glyph.position;
                        if glyph.is_emoji {
                            continue;
                        }
                        let glyph_bounds = Bounds::new(glyph_origin, glyph_size);
                        let paint_origin =
                            glyph_origin + baseline_offset + point(px(0.), glyph.position.y);
                        for mask in masks.iter().flatten() {
                            if !glyph_bounds.intersects(&mask.bounds) {
                                continue;
                            }
                            window.with_content_mask(Some(*mask), |window| {
                                let _ = window.paint_glyph(
                                    paint_origin,
                                    run.font_id,
                                    glyph.id,
                                    line.font_size,
                                    color,
                                );
                            });
                        }
                    }
                }
                line_origin.y += wrapped_line.size(line_height).height;
            }
        });
    }
}

impl Element for ShimmerGlyphs {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        self.text.request_layout(id, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.text
            .prepaint(id, inspector_id, bounds, request_layout, window, cx);
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut (),
        prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.text.paint(
            id,
            inspector_id,
            bounds,
            request_layout,
            prepaint,
            window,
            cx,
        );
        self.paint_highlight(bounds, window, cx);
    }
}

/// 高光色：深色主题朝前景、浅色主题朝背景混 20%；字色已经在那一端就朝另一端。每层透明度
/// 取使 12 层叠满后峰值为 0.6（深）/ 0.75（浅）的值。
fn shimmer_highlight_color(text: Hsla, background: Hsla, foreground: Hsla, dark: bool) -> Hsla {
    let (target, opposite) = if dark {
        (foreground, background)
    } else {
        (background, foreground)
    };
    let target = if (target.l - text.l).abs() < MIN_HIGHLIGHT_LIGHTNESS_GAP {
        opposite
    } else {
        target
    };
    let highlight = text.mix_oklab(target, 0.2);
    let peak_opacity: f32 = if dark { 0.6 } else { 0.75 };
    let layer_opacity = 1. - (1. - peak_opacity).powf(1. / SHIMMER_LAYER_COUNT as f32);
    highlight.opacity(layer_opacity)
}

/// 第 `layer` 层亮带的裁剪窗：亮带中心从左外侧扫到右外侧（两端各留出半宽 + 5%，
/// 相位 0 / 1 时完全不可见），层数越大越窄。
fn shimmer_band_bounds(bounds: Bounds<Pixels>, phase: f32, layer: usize) -> Option<Bounds<Pixels>> {
    let width = f32::from(bounds.size.width);
    if width <= 0. || bounds.size.height <= px(0.) || layer >= SHIMMER_LAYER_COUNT {
        return None;
    }
    let half_width = width * SHIMMER_SPREAD;
    let padding = half_width / width + 0.05;
    let center = phase.mul_add(1. + padding * 2., -padding) * width;
    let radius = half_width * (1. - layer as f32 / SHIMMER_LAYER_COUNT as f32);
    let left = (center - radius).max(0.);
    let right = (center + radius).min(width);
    (right > left).then(|| {
        Bounds::new(
            point(bounds.origin.x + px(left), bounds.origin.y),
            size(px(right - left), bounds.size.height),
        )
    })
}

fn aligned_origin_x(
    origin: Point<Pixels>,
    align_width: Pixels,
    previous_glyph_x: Pixels,
    align: TextAlign,
    layout: &LineLayout,
    next_wrap: Option<&WrapBoundary>,
) -> Pixels {
    let line_end = next_wrap
        .map(|wrap| layout.runs[wrap.run_ix].glyphs[wrap.glyph_ix].position.x)
        .unwrap_or(layout.width);
    let line_width = line_end - previous_glyph_x;
    match align {
        TextAlign::Left => origin.x,
        TextAlign::Center => (origin.x * 2. + align_width - line_width) / 2.,
        TextAlign::Right => origin.x + align_width - line_width,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 呼吸曲线与原_pulse_一致() {
        // 原写法：opacity = 0.75 + 0.25 * cos(delta * 2π)，相位 0 时为 1、半周期时为 0.5
        assert!((pulse_curve(0.0) - 1.0).abs() < 1e-6);
        assert!((pulse_curve(0.5) - 0.5).abs() < 1e-6);
        assert!((pulse_curve(1.0) - 1.0).abs() < 1e-5);
    }

    #[test]
    fn 总开关关着时呼吸停在相位_0_且不登记泵() {
        let mut pumped = false;
        let phase = breathe_phase(true, || {
            pumped = true;
            0.4
        });
        assert_eq!(phase, 0.0);
        assert!(!pumped, "闸关着不该去取泵相位（取了就挂上泵）");
        assert_eq!(breathe_phase(false, || 0.4), 0.4);
    }

    #[test]
    fn 扫光亮带从左扫到右且两端不可见() {
        let bounds = Bounds::new(point(px(10.), px(20.)), size(px(100.), px(18.)));
        assert!(shimmer_band_bounds(bounds, 0., 0).is_none());
        assert!(shimmer_band_bounds(bounds, 1., 0).is_none());
        let early = shimmer_band_bounds(bounds, 0.35, 0).unwrap();
        let late = shimmer_band_bounds(bounds, 0.65, 0).unwrap();
        assert!(early.origin.x < late.origin.x);
        let outer = shimmer_band_bounds(bounds, 0.5, 0).unwrap();
        let inner = shimmer_band_bounds(bounds, 0.5, SHIMMER_LAYER_COUNT - 1).unwrap();
        assert!(inner.size.width < outer.size.width);
        assert!(shimmer_band_bounds(bounds, 0.5, SHIMMER_LAYER_COUNT).is_none());
    }

    #[test]
    fn 高光叠满后峰值透明度对得上() {
        let black = Hsla::black();
        let white = Hsla::white();
        let light = shimmer_highlight_color(black, white, black, false);
        assert!(light.l > black.l);
        let peak = 1. - (1. - light.a).powi(SHIMMER_LAYER_COUNT as i32);
        assert!((peak - 0.75).abs() < 0.001);
        // 字色已经是目标那一端（深色主题下的前景色字）：朝另一端取色，不会画成同色
        let on_fg = shimmer_highlight_color(white, black, white, true);
        assert!(white.l - on_fg.l > 0.3);
    }

    /// `with_animation(..).repeat()` 以及内部就是它的 gpui-component `ShimmerText` / `Spinner`，
    /// 只要挂在树上就每帧请求重绘，gpui-fast 落成 `cx.notify(当前视图)`，整个视图按屏幕刷新率
    /// 重建（GUI 会话里 AI 跑多久满帧多久）。永续动画一律走 `mt_ui::motion::pulse_phase`（本模块、
    /// `ui::spinner`、`mt_ui::icons::status`）。扫整个 `src/` 的生产代码（`#[cfg(test)] mod … {`
    /// 之后与 `*tests.rs` 不算），新写法一出现就红。
    #[test]
    fn 永续动画不走逐帧重绘() {
        const FORBIDDEN: [&str; 4] = [
            ".repeat()",
            ".repeat_synced()",
            "ShimmerText",
            "spinner::Spinner",
        ];
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let this_file = std::path::Path::new(file!())
            .file_name()
            .expect("测试文件名")
            .to_owned();
        let mut stack = vec![root];
        let mut scanned = 0usize;
        let mut offenders = Vec::new();
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).expect("读目录") {
                let path = entry.expect("目录项").path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
                if path.extension().is_none_or(|e| e != "rs")
                    || path.file_name() == Some(this_file.as_os_str())
                    || name.as_deref().is_some_and(|n| n.ends_with("tests.rs"))
                {
                    continue;
                }
                scanned += 1;
                let text = std::fs::read_to_string(&path).expect("读源码");
                let lines: Vec<&str> = text.lines().collect();
                for (ix, line) in lines.iter().enumerate() {
                    let trimmed = line.trim_start();
                    // 内联测试模块（`#[cfg(test)]` 紧跟 `mod xxx {`）之后都是测试代码
                    if trimmed == "#[cfg(test)]"
                        && lines.get(ix + 1).is_some_and(|next| {
                            let next = next.trim();
                            next.starts_with("mod ") && next.ends_with('{')
                        })
                    {
                        break;
                    }
                    // 整行注释（文档里会提到反面写法）不算
                    if trimmed.starts_with("//") {
                        continue;
                    }
                    for pat in FORBIDDEN {
                        if line.contains(pat) {
                            offenders.push(format!("{}:{}: {}", path.display(), ix + 1, trimmed));
                        }
                    }
                }
            }
        }
        assert!(scanned > 50, "只扫到 {scanned} 个文件，路径不对？");
        assert!(
            offenders.is_empty(),
            "永续动画请改用 `mt_ui::motion::pulse_phase`（见 agent_session/pulse.rs）：\n{}",
            offenders.join("\n")
        );
    }
}
