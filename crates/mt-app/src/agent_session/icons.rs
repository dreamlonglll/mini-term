//! GUI Agent Session 专用单色矢量图标与透底玻璃表面材质。
//!
//! 统一使用 `mt_ui::icons::VectorIcon` 自绘 16×16 线性描边图标（跟随主题 `Ink::Current` 变色），
//! 彻底告别 Windows 彩色 Emoji 混排带来的廉价感；并提供感知外置主题包背景图的 `SurfaceTone`，
//! 确保画布与背景图自然融合、绝不叠成实心砖块遮挡背景。

use gpui::{Hsla, px};
use mt_app_core::agent_session::ToolCategory;
use mt_ui::icons::{Geom, Ink, Shape, VectorIcon};

use crate::ui;

const fn u(v: f32) -> f32 {
    v / 16.0
}

const STROKE: f32 = 1.35 / 16.0;
const STROKE_THIN: f32 = 1.2 / 16.0;

pub(super) fn icon(shapes: &'static [Shape], size: f32, color: Hsla) -> VectorIcon {
    VectorIcon::new(shapes, px(size)).ink(color)
}

/// 居中阅读列最大宽度（对齐 Tailwind `max-w-3xl` 黄金可读宽，宽屏两侧完整透出背景图）。
pub(super) const CONTENT_MAX_W: f32 = 780.0;

/// 会话视图与各子部件共享的透底材质色板。
///
/// 会话视图现在与 `TerminalPane` 同级挂载在 `TerminalArea` 内部（`TerminalArea` 根容器
/// 已单层铺设 `ui::bg_terminal()`），因此这里严格遵循单层着色红线：
/// - 主画布与顶栏一律透明（`transparent_black()`），直接透出 `TerminalArea` 唯一的
///   `bg_terminal()` 图层，与相邻终端 tab 保持 100% 像素一致的背景透明度、绝不叠乘；
/// - 用户气泡、浮空 Composer、代码块、展开详情、Plan 与待审批卡在 `bg_terminal()` 之上
///   仅叠加轻薄半透明玻璃层，层次柔和且不遮挡背景。
#[derive(Clone, Copy, Debug)]
pub(super) struct SurfaceTone {
    pub canvas_bg: Hsla,
    pub header_bg: Hsla,
    pub user_bubble_bg: Hsla,
    pub composer_bg: Hsla,
    pub card_bg: Hsla,
    pub code_bg: Hsla,
    pub hover_bg: Hsla,
    pub pill_bg: Hsla,
    pub border_soft: Hsla,
    pub border_card: Hsla,
}

impl SurfaceTone {
    pub fn resolve(has_bg: bool) -> Self {
        let base = ui::bg_base();
        let text = ui::text_primary();
        if has_bg {
            Self {
                canvas_bg: gpui::transparent_black(),
                header_bg: gpui::transparent_black(),
                user_bubble_bg: ui::with_alpha(base, 0.34),
                composer_bg: ui::with_alpha(base, 0.42),
                card_bg: ui::with_alpha(base, 0.44),
                code_bg: ui::with_alpha(base, 0.32),
                hover_bg: ui::with_alpha(text, 0.07),
                pill_bg: ui::with_alpha(text, 0.06),
                border_soft: ui::with_alpha(text, 0.09),
                border_card: ui::with_alpha(text, 0.14),
            }
        } else {
            Self {
                canvas_bg: gpui::transparent_black(),
                header_bg: gpui::transparent_black(),
                user_bubble_bg: ui::bg_surface(),
                composer_bg: ui::bg_surface(),
                card_bg: ui::bg_surface(),
                code_bg: ui::bg_elevated(),
                hover_bg: ui::with_alpha(text, 0.06),
                pill_bg: ui::with_alpha(text, 0.05),
                border_soft: ui::border_subtle(),
                border_card: ui::border_default(),
            }
        }
    }
}

/// 折叠态右向尖括号 `›`。
pub(super) const ICON_CHEVRON_RIGHT: &[Shape] = &[Shape::line(
    Ink::Current,
    STROKE,
    Geom::Polyline(&[(u(6.0), u(4.0)), (u(10.0), u(8.0)), (u(6.0), u(12.0))]),
)];

/// 展开态下向尖括号 `⌄`。
pub(super) const ICON_CHEVRON_DOWN: &[Shape] = &[Shape::line(
    Ink::Current,
    STROKE,
    Geom::Polyline(&[(u(4.0), u(6.0)), (u(8.0), u(10.0)), (u(12.0), u(6.0))]),
)];

/// 终端 `>_`（Shell 工具 & 顶栏在终端打开）。
pub(super) const ICON_TERMINAL: &[Shape] = &[
    Shape::line(
        Ink::Current,
        STROKE,
        Geom::Polyline(&[(u(3.2), u(5.0)), (u(6.8), u(8.2)), (u(3.2), u(11.4))]),
    ),
    Shape::line(
        Ink::Current,
        STROKE,
        Geom::Polyline(&[(u(8.2), u(11.4)), (u(13.0), u(11.4))]),
    ),
];

/// 文档折角（Read 工具 & 文件引用）。
pub(super) const ICON_FILE: &[Shape] = &[
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polygon(&[
            (u(3.5), u(2.2)),
            (u(9.6), u(2.2)),
            (u(12.5), u(5.1)),
            (u(12.5), u(13.8)),
            (u(3.5), u(13.8)),
        ]),
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(9.4), u(2.3)), (u(9.4), u(5.3)), (u(12.4), u(5.3))]),
    ),
];

/// 放大镜（Search / Grep / Glob / ToolSearch）。
pub(super) const ICON_SEARCH: &[Shape] = &[
    Shape::line(
        Ink::Current,
        STROKE,
        Geom::Circle {
            c: (u(7.0), u(7.0)),
            r: u(4.0),
        },
    ),
    Shape::line(
        Ink::Current,
        STROKE,
        Geom::Polyline(&[(u(10.0), u(10.0)), (u(13.5), u(13.5))]),
    ),
];

/// 铅笔编辑（Edit / Write）。
pub(super) const ICON_EDIT: &[Shape] = &[
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polygon(&[
            (u(11.2), u(2.4)),
            (u(13.6), u(4.8)),
            (u(5.8), u(12.6)),
            (u(2.6), u(13.4)),
            (u(3.4), u(10.2)),
        ]),
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(9.5), u(4.1)), (u(11.9), u(6.5))]),
    ),
];

/// MCP / 外部工具连接（折线闪电）。
pub(super) const ICON_MCP: &[Shape] = &[Shape::line(
    Ink::Current,
    STROKE_THIN,
    Geom::Polygon(&[
        (u(9.2), u(2.0)),
        (u(4.0), u(8.8)),
        (u(8.0), u(8.8)),
        (u(6.8), u(14.0)),
        (u(12.0), u(7.2)),
        (u(8.0), u(7.2)),
    ]),
)];

/// Git 分支 / 子代理（分叉节点）。
pub(super) const ICON_BRANCH: &[Shape] = &[
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Circle {
            c: (u(4.8), u(4.0)),
            r: u(1.6),
        },
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Circle {
            c: (u(4.8), u(12.0)),
            r: u(1.6),
        },
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Circle {
            c: (u(11.4), u(6.2)),
            r: u(1.6),
        },
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(4.8), u(5.6)), (u(4.8), u(10.4))]),
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(4.8), u(9.2)), (u(11.4), u(7.8))]),
    ),
];

/// 星芒（思考 / 空态 / GUI Agent 会话页签标识）。
pub(crate) const ICON_SPARKLE: &[Shape] = &[Shape::line(
    Ink::Current,
    STROKE_THIN,
    Geom::Polygon(&[
        (u(8.0), u(2.0)),
        (u(9.5), u(6.5)),
        (u(14.0), u(8.0)),
        (u(9.5), u(9.5)),
        (u(8.0), u(14.0)),
        (u(6.5), u(9.5)),
        (u(2.0), u(8.0)),
        (u(6.5), u(6.5)),
    ]),
)];

/// 齿轮/通用工具（方框内点）。
pub(super) const ICON_TOOL: &[Shape] = &[
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Rect {
            x: u(3.0),
            y: u(3.0),
            w: u(10.0),
            h: u(10.0),
            round: u(2.5),
        },
    ),
    Shape::fill(
        Ink::Current,
        Geom::Circle {
            c: (u(8.0), u(8.0)),
            r: u(1.5),
        },
    ),
];

/// 对勾。
pub(super) const ICON_CHECK: &[Shape] = &[Shape::line(
    Ink::Current,
    STROKE,
    Geom::Polyline(&[(u(3.2), u(8.2)), (u(6.5), u(11.5)), (u(12.8), u(4.8))]),
)];

/// 叉号（失败/关闭）。
pub(super) const ICON_CLOSE: &[Shape] = &[
    Shape::line(
        Ink::Current,
        STROKE,
        Geom::Polyline(&[(u(4.0), u(4.0)), (u(12.0), u(12.0))]),
    ),
    Shape::line(
        Ink::Current,
        STROKE,
        Geom::Polyline(&[(u(12.0), u(4.0)), (u(4.0), u(12.0))]),
    ),
];

/// 警告三角（审批/注意事项）。
pub(super) const ICON_ALERT: &[Shape] = &[
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polygon(&[(u(8.0), u(2.4)), (u(14.0), u(13.2)), (u(2.0), u(13.2))]),
    ),
    Shape::line(
        Ink::Current,
        STROKE,
        Geom::Polyline(&[(u(8.0), u(6.4)), (u(8.0), u(9.6))]),
    ),
    Shape::fill(
        Ink::Current,
        Geom::Circle {
            c: (u(8.0), u(11.4)),
            r: u(0.8),
        },
    ),
];

/// 向上发送箭头。
pub(super) const ICON_ARROW_UP: &[Shape] = &[
    Shape::line(
        Ink::Current,
        1.6 / 16.0,
        Geom::Polyline(&[(u(8.0), u(12.5)), (u(8.0), u(3.5))]),
    ),
    Shape::line(
        Ink::Current,
        1.6 / 16.0,
        Geom::Polyline(&[(u(4.2), u(7.2)), (u(8.0), u(3.4)), (u(11.8), u(7.2))]),
    ),
];

/// 实心停止方块。
pub(super) const ICON_STOP: &[Shape] = &[Shape::fill(
    Ink::Current,
    Geom::Rect {
        x: u(4.2),
        y: u(4.2),
        w: u(7.6),
        h: u(7.6),
        round: u(1.4),
    },
)];

/// 图片框（附加剪贴板图片）。
pub(super) const ICON_IMAGE: &[Shape] = &[
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Rect {
            x: u(2.2),
            y: u(3.2),
            w: u(11.6),
            h: u(9.6),
            round: u(1.8),
        },
    ),
    Shape::fill(
        Ink::Current,
        Geom::Circle {
            c: (u(5.6), u(6.2)),
            r: u(1.0),
        },
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[
            (u(2.6), u(11.4)),
            (u(6.2), u(8.2)),
            (u(9.0), u(10.6)),
            (u(11.0), u(8.8)),
            (u(13.4), u(11.4)),
        ]),
    ),
];

/// 差异对比（+/- 文档）。
pub(super) const ICON_DIFF: &[Shape] = &[
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(8.0), u(3.2)), (u(8.0), u(8.4))]),
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(5.4), u(5.8)), (u(10.6), u(5.8))]),
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(5.4), u(11.8)), (u(10.6), u(11.8))]),
    ),
];

/// 回滚箭头（Checkpoint Rewind）。
pub(super) const ICON_REWIND: &[Shape] = &[
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Arc {
            c: (u(8.2), u(8.4)),
            r: u(4.6),
            from: -135.0,
            sweep: 265.0,
        },
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(3.2), u(3.8)), (u(3.6), u(7.2)), (u(7.0), u(6.8))]),
    ),
];

/// 清单（Plan 卡片）。
pub(super) const ICON_PLAN: &[Shape] = &[
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(6.0), u(4.5)), (u(13.2), u(4.5))]),
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(6.0), u(8.0)), (u(13.2), u(8.0))]),
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(6.0), u(11.5)), (u(13.2), u(11.5))]),
    ),
    Shape::fill(
        Ink::Current,
        Geom::Circle {
            c: (u(3.4), u(4.5)),
            r: u(0.9),
        },
    ),
    Shape::fill(
        Ink::Current,
        Geom::Circle {
            c: (u(3.4), u(8.0)),
            r: u(0.9),
        },
    ),
    Shape::fill(
        Ink::Current,
        Geom::Circle {
            c: (u(3.4), u(11.5)),
            r: u(0.9),
        },
    ),
];

/// 复制双矩形。
pub(super) const ICON_COPY: &[Shape] = &[
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Rect {
            x: u(5.6),
            y: u(5.6),
            w: u(7.8),
            h: u(7.8),
            round: u(1.4),
        },
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[
            (u(3.8), u(10.4)),
            (u(2.6), u(10.4)),
            (u(2.6), u(2.6)),
            (u(10.4), u(2.6)),
            (u(10.4), u(3.8)),
        ]),
    ),
];

/// 按工具类别取对应的单色矢量图标。
pub(super) fn tool_category_icon(category: ToolCategory) -> &'static [Shape] {
    match category {
        ToolCategory::Read => ICON_FILE,
        ToolCategory::Search => ICON_SEARCH,
        ToolCategory::Edit => ICON_EDIT,
        ToolCategory::Shell => ICON_TERMINAL,
        ToolCategory::Mcp => ICON_MCP,
        ToolCategory::Subagent => ICON_BRANCH,
        ToolCategory::Other => ICON_TOOL,
    }
}
