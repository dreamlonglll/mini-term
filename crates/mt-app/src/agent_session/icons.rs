//! GUI Agent Session 专用单色矢量图标。
//!
//! 统一使用 `mt_ui::icons::VectorIcon` 自绘 16×16 线性描边图标（跟随主题 `Ink::Current` 变色），
//! 配色与排版 token 见 [`super::theme`]。

use gpui::{Hsla, px};
use mt_app_core::agent_session::ToolCategory;
use mt_ui::icons::{Geom, Ink, Shape, VectorIcon};

const fn u(v: f32) -> f32 {
    v / 16.0
}

const STROKE: f32 = 1.35 / 16.0;
const STROKE_THIN: f32 = 1.2 / 16.0;

pub(super) fn icon(shapes: &'static [Shape], size: f32, color: Hsla) -> VectorIcon {
    VectorIcon::new(shapes, px(size)).ink(color)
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

/// 齿轮（聊天面板右上角 ⚙ 外观设置菜单）。
pub(super) const ICON_SETTINGS: &[Shape] = &[
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Circle {
            c: (u(8.0), u(8.0)),
            r: u(2.3),
        },
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Circle {
            c: (u(8.0), u(8.0)),
            r: u(5.2),
        },
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(8.0), u(1.6)), (u(8.0), u(3.0))]),
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(8.0), u(13.0)), (u(8.0), u(14.4))]),
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(1.6), u(8.0)), (u(3.0), u(8.0))]),
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(13.0), u(8.0)), (u(14.4), u(8.0))]),
    ),
];

/// 回复曲箭头（消息下方操作行）。
pub(super) const ICON_REPLY: &[Shape] = &[
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(6.4), u(4.2)), (u(3.0), u(7.4)), (u(6.4), u(10.6))]),
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(3.2), u(7.4)), (u(10.2), u(7.4)), (u(12.6), u(9.8)), (u(12.6), u(12.4))]),
    ),
];

/// 换行箭头（代码块头部换行开关）。
pub(super) const ICON_WRAP: &[Shape] = &[
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(2.6), u(4.2)), (u(13.4), u(4.2))]),
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[
            (u(2.6), u(8.0)),
            (u(11.4), u(8.0)),
            (u(12.8), u(9.4)),
            (u(11.4), u(11.6)),
            (u(7.8), u(11.6)),
        ]),
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(9.6), u(9.8)), (u(7.8), u(11.6)), (u(9.6), u(13.2))]),
    ),
];

/// 推理大脑轮廓（推理块图标）。
pub(super) const ICON_BRAIN: &[Shape] = &[
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Circle {
            c: (u(5.8), u(6.2)),
            r: u(2.8),
        },
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Circle {
            c: (u(10.2), u(6.2)),
            r: u(2.8),
        },
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Circle {
            c: (u(6.2), u(10.2)),
            r: u(2.4),
        },
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Circle {
            c: (u(9.8), u(10.2)),
            r: u(2.4),
        },
    ),
];

/// 地球（网页工具）。
pub(super) const ICON_GLOBE: &[Shape] = &[
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Circle {
            c: (u(8.0), u(8.0)),
            r: u(5.4),
        },
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(2.8), u(8.0)), (u(13.2), u(8.0))]),
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(8.0), u(2.6)), (u(8.0), u(13.4))]),
    ),
];

/// 文件夹（列目录工具）。
pub(super) const ICON_FOLDER: &[Shape] = &[Shape::line(
    Ink::Current,
    STROKE_THIN,
    Geom::Polygon(&[
        (u(2.4), u(4.2)),
        (u(6.4), u(4.2)),
        (u(7.8), u(5.6)),
        (u(13.6), u(5.6)),
        (u(13.6), u(12.6)),
        (u(2.4), u(12.6)),
    ]),
)];

/// 机器人（子代理行内状态）。
pub(super) const ICON_BOT: &[Shape] = &[
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Rect {
            x: u(2.8),
            y: u(5.0),
            w: u(10.4),
            h: u(8.2),
            round: u(2.2),
        },
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(8.0), u(2.4)), (u(8.0), u(5.0))]),
    ),
    Shape::fill(
        Ink::Current,
        Geom::Circle {
            c: (u(6.0), u(9.0)),
            r: u(1.0),
        },
    ),
    Shape::fill(
        Ink::Current,
        Geom::Circle {
            c: (u(10.0), u(9.0)),
            r: u(1.0),
        },
    ),
];

/// 向下箭头（排队下移）。
pub(super) const ICON_ARROW_DOWN: &[Shape] = &[
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(8.0), u(3.5)), (u(8.0), u(12.5))]),
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(4.4), u(9.0)), (u(8.0), u(12.6)), (u(11.6), u(9.0))]),
    ),
];

/// 剪贴板文档（≥32KB 长粘贴文本 pill）。
pub(super) const ICON_CLIPBOARD: &[Shape] = &[
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Rect {
            x: u(3.4),
            y: u(3.6),
            w: u(9.2),
            h: u(10.2),
            round: u(1.6),
        },
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Rect {
            x: u(5.6),
            y: u(2.0),
            w: u(4.8),
            h: u(2.6),
            round: u(0.9),
        },
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(5.6), u(7.8)), (u(10.4), u(7.8))]),
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(5.6), u(10.6)), (u(9.0), u(10.6))]),
    ),
];

/// 加号（⚙ 菜单「增大字体大小」，lucide `Plus`）。
pub(super) const ICON_PLUS: &[Shape] = &[
    Shape::line(
        Ink::Current,
        STROKE,
        Geom::Polyline(&[(u(8.0), u(3.5)), (u(8.0), u(12.5))]),
    ),
    Shape::line(
        Ink::Current,
        STROKE,
        Geom::Polyline(&[(u(3.5), u(8.0)), (u(12.5), u(8.0))]),
    ),
];

/// 减号（⚙ 菜单「减小字体大小」，lucide `Minus`）。
pub(super) const ICON_MINUS: &[Shape] = &[Shape::line(
    Ink::Current,
    STROKE,
    Geom::Polyline(&[(u(3.5), u(8.0)), (u(12.5), u(8.0))]),
)];

/// 逆时针回转（⚙ 菜单「重置」，lucide `RotateCcw`）。
pub(super) const ICON_RESET: &[Shape] = &[
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Arc {
            c: (u(8.0), u(8.0)),
            r: u(5.2),
            from: 200.0,
            sweep: 290.0,
        },
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(2.6), u(3.2)), (u(2.9), u(6.4)), (u(6.0), u(6.0))]),
    ),
];

/// 对话气泡（空态，lucide `MessageSquare`）。
pub(super) const ICON_MESSAGE_SQUARE: &[Shape] = &[Shape::line(
    Ink::Current,
    STROKE_THIN,
    Geom::Polygon(&[
        (u(2.4), u(3.0)),
        (u(13.6), u(3.0)),
        (u(13.6), u(10.6)),
        (u(5.4), u(10.6)),
        (u(2.4), u(13.4)),
    ]),
)];

/// 引号（右键「添加到聊天」，lucide `TextQuote`）。
pub(super) const ICON_QUOTE: &[Shape] = &[
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(3.0), u(3.4)), (u(3.0), u(12.6))]),
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(6.2), u(4.6)), (u(13.4), u(4.6))]),
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(6.2), u(8.0)), (u(13.4), u(8.0))]),
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(6.2), u(11.4)), (u(11.0), u(11.4))]),
    ),
];

// ── B3 交互卡图标 ──

/// 一笔 Lucide `path`（viewBox 24，ISC 许可；交互卡 / 记录行用）。
const fn prompt_lucide_path(d: &'static str) -> Shape {
    Shape::line(
        Ink::Current,
        STROKE,
        Geom::Path {
            d,
            view: (0.0, 0.0, 24.0),
            even_odd: false,
        },
    )
}

/// Lucide 的 `h.01` 圆点（线宽 2 / 24 的实心小圆），换算到单位坐标。
const fn prompt_lucide_dot(x24: f32, y24: f32) -> Shape {
    Shape::fill(
        Ink::Current,
        Geom::Circle {
            c: (x24 / 24.0, y24 / 24.0),
            r: 1.15 / 24.0,
        },
    )
}

const SHIELD_OUTLINE: &str = "M20 13c0 5-3.5 7.5-7.66 8.95a1 1 0 0 1-.67-.01C7.5 20.5 4 18 4 13V6a1 1 0 0 1 1-1c2 0 4.5-1.2 6.24-2.72a1.17 1.17 0 0 1 1.52 0C14.51 3.81 17 5 19 5a1 1 0 0 1 1 1z";

/// Lucide `shield-question`（审批卡标题、未决记录）。
pub(super) const ICON_SHIELD_QUESTION: &[Shape] = &[
    prompt_lucide_path(SHIELD_OUTLINE),
    prompt_lucide_path("M9.1 9a3 3 0 0 1 5.82 1c0 2-3 3-3 3"),
    prompt_lucide_dot(12.0, 17.0),
];

/// Lucide `shield-check`（记录行：已允许）。
pub(super) const ICON_SHIELD_CHECK: &[Shape] = &[
    prompt_lucide_path(SHIELD_OUTLINE),
    prompt_lucide_path("m9 12 2 2 4-4"),
];

/// Lucide `shield-x`（记录行：已拒绝）。
pub(super) const ICON_SHIELD_X: &[Shape] = &[
    prompt_lucide_path(SHIELD_OUTLINE),
    prompt_lucide_path("m14.5 9.5-5 5"),
    prompt_lucide_path("m9.5 9.5 5 5"),
];

/// Lucide `shield-minus`（记录行：请求已取消）。
pub(super) const ICON_SHIELD_MINUS: &[Shape] = &[
    prompt_lucide_path(SHIELD_OUTLINE),
    prompt_lucide_path("M9 12h6"),
];

/// Lucide `square-terminal`（记录行里的工具 chip）。
pub(super) const ICON_SQUARE_TERMINAL: &[Shape] = &[
    prompt_lucide_path("m7 11 2-2-2-2"),
    prompt_lucide_path("M11 13h4"),
    prompt_lucide_path("M5 3h14a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2z"),
];

/// Lucide `message-circle-question`（提问卡头部）。
pub(super) const ICON_MESSAGE_QUESTION: &[Shape] = &[
    prompt_lucide_path("M7.9 20A9 9 0 1 0 4 16.1L2 22Z"),
    prompt_lucide_path("M9.09 9a3 3 0 0 1 5.83 1c0 2-3 3-3 3"),
    prompt_lucide_dot(12.0, 17.0),
];

/// Lucide `message-square-more`（「Awaiting user input」行）。
pub(super) const ICON_MESSAGE_MORE: &[Shape] = &[
    prompt_lucide_path("M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z"),
    prompt_lucide_dot(8.0, 10.0),
    prompt_lucide_dot(12.0, 10.0),
    prompt_lucide_dot(16.0, 10.0),
];

/// Lucide `pencil`（提问卡手填框徽标）。
pub(super) const ICON_PENCIL: &[Shape] = &[
    prompt_lucide_path(
        "M21.174 6.812a1 1 0 0 0-3.986-3.987L3.842 16.174a2 2 0 0 0-.5.83l-1.321 4.352a.5.5 0 0 0 .623.622l4.353-1.32a2 2 0 0 0 .83-.497z",
    ),
    prompt_lucide_path("m15 5 4 4"),
];

/// Lucide `chevron-left`（提问卡上一题）。
pub(super) const ICON_CHEVRON_LEFT: &[Shape] = &[prompt_lucide_path("m15 18-6-6 6-6")];

/// Lucide `chevron-up`（折叠 strip 的展开按钮）。
pub(super) const ICON_CHEVRON_UP: &[Shape] = &[prompt_lucide_path("m18 15-6-6-6 6")];

// ── B3 diff 图标 ──

/// 一笔 Lucide `path`（viewBox 24，ISC 许可；几何原样搬，线宽与本模块 `STROKE` 同档）。
const fn diff_lucide_path(d: &'static str) -> Shape {
    Shape::line(
        Ink::Current,
        STROKE,
        Geom::Path {
            d,
            view: (0.0, 0.0, 24.0),
            even_odd: false,
        },
    )
}

/// Lucide `file-plus-2`（diff 行：新增文件）。
pub(super) const ICON_FILE_PLUS: &[Shape] = &[
    diff_lucide_path("M4 22h14a2 2 0 0 0 2-2V7l-5-5H6a2 2 0 0 0-2 2v4"),
    diff_lucide_path("M14 2v4a2 2 0 0 0 2 2h4"),
    diff_lucide_path("M3 15h6"),
    diff_lucide_path("M6 12v6"),
];

/// Lucide `file-minus-2`（diff 行：删除文件）。
pub(super) const ICON_FILE_MINUS: &[Shape] = &[
    diff_lucide_path("M4 22h14a2 2 0 0 0 2-2V7l-5-5H6a2 2 0 0 0-2 2v4"),
    diff_lucide_path("M14 2v4a2 2 0 0 0 2 2h4"),
    diff_lucide_path("M3 15h6"),
];

/// Lucide `file-pen`（diff 行：编辑 / 改名）。
pub(super) const ICON_FILE_PEN: &[Shape] = &[
    diff_lucide_path("M12.5 22H18a2 2 0 0 0 2-2V7l-5-5H6a2 2 0 0 0-2 2v9.5"),
    diff_lucide_path("M14 2v4a2 2 0 0 0 2 2h4"),
    diff_lucide_path(
        "M13.378 15.626a1 1 0 1 0-3.004-3.004l-5.01 5.012a2 2 0 0 0-.506.854l-.837 2.87a.5.5 0 0 0 .62.62l2.87-.837a2 2 0 0 0 .854-.506z",
    ),
];

/// Lucide `eye-off`（回合 diff 汇总卡头「隐藏」）。
pub(super) const ICON_EYE_OFF: &[Shape] = &[
    diff_lucide_path(
        "M10.733 5.076a10.744 10.744 0 0 1 11.205 6.575 1 1 0 0 1 0 .696 10.747 10.747 0 0 1-1.444 2.49",
    ),
    diff_lucide_path("M14.084 14.158a3 3 0 0 1-4.242-4.242"),
    diff_lucide_path(
        "M17.479 17.499a10.75 10.75 0 0 1-15.417-5.151 1 1 0 0 1 0-.696 10.75 10.75 0 0 1 4.446-5.143",
    ),
    diff_lucide_path("m2 2 20 20"),
];

// ── B3 工具行图标 ──

/// 一笔 Lucide `path`（viewBox 24，ISC 许可）：工具行 / 任务清单 / 子代理行用的 orca 同款图标。
const fn tool_lucide_path(d: &'static str) -> Shape {
    Shape::line(
        Ink::Current,
        STROKE,
        Geom::Path {
            d,
            view: (0.0, 0.0, 24.0),
            even_odd: false,
        },
    )
}

const LUCIDE_CIRCLE: &str = "M22 12a10 10 0 1 1-20 0 10 10 0 0 1 20 0";

/// Lucide `eye`（读取类工具，orca `read`）。
pub(super) const ICON_EYE: &[Shape] = &[
    tool_lucide_path(
        "M2.062 12.348a1 1 0 0 1 0-.696 10.75 10.75 0 0 1 19.876 0 1 1 0 0 1 0 .696 10.75 10.75 0 0 1-19.876 0",
    ),
    tool_lucide_path("M15 12a3 3 0 1 1-6 0 3 3 0 0 1 6 0"),
];

// `ICON_PENCIL` / `ICON_SQUARE_TERMINAL` 与交互卡共用，定义在上面的交互卡分区。

/// Lucide `plug`（MCP 集成，orca `mcpToolCall`）。
pub(super) const ICON_PLUG: &[Shape] = &[
    tool_lucide_path("M12 22v-5"),
    tool_lucide_path("M9 8V2"),
    tool_lucide_path("M15 8V2"),
    tool_lucide_path("M18 8v5a4 4 0 0 1-4 4h-4a4 4 0 0 1-4-4V8Z"),
];

/// Lucide `wrench`（其它工具 / 混合运行，orca `other`）。
pub(super) const ICON_WRENCH: &[Shape] = &[tool_lucide_path(
    "M14.7 6.3a1 1 0 0 0 0 1.4l1.6 1.6a1 1 0 0 0 1.4 0l3.77-3.77a6 6 0 0 1-7.94 7.94l-6.91 6.91a2.12 2.12 0 0 1-3-3l6.91-6.91a6 6 0 0 1 7.94-7.94l-3.76 3.76z",
)];

/// Lucide `list-checks`（任务清单）。
pub(super) const ICON_LIST_CHECKS: &[Shape] = &[
    tool_lucide_path("m3 17 2 2 4-4"),
    tool_lucide_path("m3 7 2 2 4-4"),
    tool_lucide_path("M13 6h8"),
    tool_lucide_path("M13 12h8"),
    tool_lucide_path("M13 18h8"),
];

/// Lucide `circle`（任务：待处理）。
pub(super) const ICON_TASK_PENDING: &[Shape] = &[tool_lucide_path(LUCIDE_CIRCLE)];

/// Lucide `circle-check`（任务：已完成）。
pub(super) const ICON_TASK_DONE: &[Shape] = &[
    tool_lucide_path(LUCIDE_CIRCLE),
    tool_lucide_path("m9 12 2 2 4-4"),
];

/// Lucide `circle-dot`（任务：进行中）。
pub(super) const ICON_TASK_ACTIVE: &[Shape] = &[
    tool_lucide_path(LUCIDE_CIRCLE),
    tool_lucide_path("M13 12a1 1 0 1 1-2 0 1 1 0 0 1 2 0"),
];

/// Lucide `circle-minus`（任务：跳过）。
pub(super) const ICON_TASK_SKIPPED: &[Shape] = &[
    tool_lucide_path(LUCIDE_CIRCLE),
    tool_lucide_path("M8 12h8"),
];

/// Lucide `circle-x`（任务：失败）。
pub(super) const ICON_TASK_FAILED: &[Shape] = &[
    tool_lucide_path(LUCIDE_CIRCLE),
    tool_lucide_path("m15 9-6 6"),
    tool_lucide_path("m9 9 6 6"),
];

/// Lucide `play`（中断后「继续」）。
pub(super) const ICON_PLAY: &[Shape] = &[tool_lucide_path("M6 3 20 12 6 21 6 3z")];

/// Lucide `loader-circle`（子代理运行中徽标，旋转使用）。
pub(super) const ICON_LOADER: &[Shape] = &[tool_lucide_path("M21 12a9 9 0 1 1-6.219-8.56")];

// ── B2 消息行图标（Lucide，viewBox 24） ──

/// Lucide `minimize-2`（上下文压缩分隔行）。
pub(super) const ICON_MINIMIZE: &[Shape] = &[
    tool_lucide_path("M4 14h6v6"),
    tool_lucide_path("M20 10h-6V4"),
    tool_lucide_path("m14 10 7-7"),
    tool_lucide_path("m3 21 7-7"),
];

/// Lucide `circle-alert`（错误通知 / 压缩失败）。
pub(super) const ICON_CIRCLE_ALERT: &[Shape] = &[
    tool_lucide_path(LUCIDE_CIRCLE),
    tool_lucide_path("M12 8v4"),
    tool_lucide_path("M12 16h.01"),
];

/// Lucide `triangle-alert`（警告通知）。
pub(super) const ICON_TRIANGLE_ALERT: &[Shape] = &[
    tool_lucide_path("m21.73 18-8-14a2 2 0 0 0-3.48 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.73-3"),
    tool_lucide_path("M12 9v4"),
    tool_lucide_path("M12 17h.01"),
];

/// Lucide `info`（普通通知 / 通用事件行）。
pub(super) const ICON_INFO: &[Shape] = &[
    tool_lucide_path(LUCIDE_CIRCLE),
    tool_lucide_path("M12 16v-4"),
    tool_lucide_path("M12 8h.01"),
];

/// Lucide `arrow-up`（操作行「把这条消息滚到顶部」）。
pub(super) const ICON_SCROLL_TOP: &[Shape] = &[
    tool_lucide_path("m5 12 7-7 7 7"),
    tool_lucide_path("M12 19V5"),
];

/// Lucide `file-text`（已发送的文本附件卡）。
pub(super) const ICON_FILE_TEXT: &[Shape] = &[
    tool_lucide_path("M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"),
    tool_lucide_path("M14 2v4a2 2 0 0 0 2 2h4"),
    tool_lucide_path("M10 9H8"),
    tool_lucide_path("M16 13H8"),
    tool_lucide_path("M16 17H8"),
];

/// Lucide `rotate-ccw`（投递失败行「重试」）。
pub(super) const ICON_ROTATE_CCW: &[Shape] = &[
    tool_lucide_path("M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8"),
    tool_lucide_path("M3 3v5h5"),
];

// ── B4 输入框图标（Lucide，viewBox 24） ──

/// Lucide `list-end`（排队 / 排队卡行首）。
pub(super) const ICON_LIST_END: &[Shape] = &[
    tool_lucide_path("M16 12H3"),
    tool_lucide_path("M16 6H3"),
    tool_lucide_path("M10 18H3"),
    tool_lucide_path("M21 6v10a2 2 0 0 1-2 2h-5"),
    tool_lucide_path("m16 16-2 2 2 2"),
];

/// Lucide `corner-down-right`（插话 / Steer queued）。
pub(super) const ICON_CORNER_DOWN_RIGHT: &[Shape] = &[
    tool_lucide_path("m15 10 5 5-5 5"),
    tool_lucide_path("M4 4v7a4 4 0 0 0 4 4h12"),
];

/// Lucide `circle-stop`（打断并发送）。
pub(super) const ICON_CIRCLE_STOP: &[Shape] = &[
    tool_lucide_path(LUCIDE_CIRCLE),
    tool_lucide_path("M10 9h4a1 1 0 0 1 1 1v4a1 1 0 0 1-1 1h-4a1 1 0 0 1-1-1v-4a1 1 0 0 1 1-1z"),
];

/// Lucide `hand`（权限：Ask for approval）。
pub(super) const ICON_HAND: &[Shape] = &[
    tool_lucide_path("M18 11V6a2 2 0 0 0-2-2a2 2 0 0 0-2 2"),
    tool_lucide_path("M14 10V4a2 2 0 0 0-2-2a2 2 0 0 0-2 2v2"),
    tool_lucide_path("M10 10.5V6a2 2 0 0 0-2-2a2 2 0 0 0-2 2v8"),
    tool_lucide_path(
        "M18 8a2 2 0 1 1 4 0v6a8 8 0 0 1-8 8h-2c-2.8 0-4.5-.86-5.99-2.34l-3.6-3.6a2 2 0 0 1 2.83-2.82L7 15",
    ),
];

/// Lucide `file-pen-line`（权限：Accept edits）。
pub(super) const ICON_FILE_PEN_LINE: &[Shape] = &[
    tool_lucide_path(
        "m18 5-2.414-2.414A2 2 0 0 0 14.172 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2",
    ),
    tool_lucide_path(
        "M21.378 12.626a1 1 0 0 0-3.004-3.004l-4.01 4.012a2 2 0 0 0-.506.854l-.837 2.87a.5.5 0 0 0 .62.62l2.87-.837a2 2 0 0 0 .854-.506z",
    ),
    tool_lucide_path("M8 18h1"),
];

/// Lucide `shield-alert`（权限：Full access，警告色）。
pub(super) const ICON_SHIELD_ALERT: &[Shape] = &[
    prompt_lucide_path(SHIELD_OUTLINE),
    tool_lucide_path("M12 8v4"),
    prompt_lucide_dot(12.0, 16.0),
];

/// Lucide `pencil-ruler`（Plan 芯片）。
pub(super) const ICON_PENCIL_RULER: &[Shape] = &[
    tool_lucide_path("M13 7 8.7 2.7a2.41 2.41 0 0 0-3.4 0L2.7 5.3a2.41 2.41 0 0 0 0 3.4L7 13"),
    tool_lucide_path("m8 6 2-2"),
    tool_lucide_path("m18 16 2-2"),
    tool_lucide_path("m17 11 4.3 4.3c.94.94.94 2.46 0 3.4l-2.6 2.6c-.94.94-2.46.94-3.4 0L11 17"),
    tool_lucide_path(
        "M21.174 6.812a1 1 0 0 0-3.986-3.987L3.842 16.174a2 2 0 0 0-.5.83l-1.321 4.352a.5.5 0 0 0 .623.622l4.353-1.32a2 2 0 0 0 .83-.497z",
    ),
    tool_lucide_path("m15 5 4 4"),
];

/// Lucide `x`（芯片悬停时的退出、提示条关闭）。
pub(super) const ICON_X: &[Shape] = &[tool_lucide_path("M18 6 6 18"), tool_lucide_path("m6 6 12 12")];

/// Lucide `sliders-horizontal`（compact 档的模型 pill）。
pub(super) const ICON_SLIDERS: &[Shape] = &[
    tool_lucide_path("M10 5H3"),
    tool_lucide_path("M12 19H3"),
    tool_lucide_path("M14 3v4"),
    tool_lucide_path("M16 17v4"),
    tool_lucide_path("M21 12h-9"),
    tool_lucide_path("M21 19h-5"),
    tool_lucide_path("M21 5h-7"),
    tool_lucide_path("M8 10v4"),
    tool_lucide_path("M8 12H3"),
];

/// Lucide `ellipsis`（More chat controls）。
pub(super) const ICON_ELLIPSIS: &[Shape] = &[
    prompt_lucide_dot(5.0, 12.0),
    prompt_lucide_dot(12.0, 12.0),
    prompt_lucide_dot(19.0, 12.0),
];

/// Lucide `trash-2`（排队卡删除 / Clear all）。
pub(super) const ICON_TRASH: &[Shape] = &[
    tool_lucide_path("M3 6h18"),
    tool_lucide_path("M19 6v14c0 1-1 2-2 2H7c-1 0-2-1-2-2V6"),
    tool_lucide_path("M8 6V4c0-1 1-2 2-2h4c1 0 2 1 2 2v2"),
    tool_lucide_path("M10 11v6"),
    tool_lucide_path("M14 11v6"),
];

/// Lucide `grip-vertical`（排队卡拖拽把手）。
pub(super) const ICON_GRIP_VERTICAL: &[Shape] = &[
    prompt_lucide_dot(9.0, 5.0),
    prompt_lucide_dot(9.0, 12.0),
    prompt_lucide_dot(9.0, 19.0),
    prompt_lucide_dot(15.0, 5.0),
    prompt_lucide_dot(15.0, 12.0),
    prompt_lucide_dot(15.0, 19.0),
];

/// Lucide `paperclip`（拖拽遮罩）。
pub(super) const ICON_PAPERCLIP: &[Shape] = &[tool_lucide_path(
    "m21.44 11.05-9.19 9.19a6 6 0 0 1-8.49-8.49l8.57-8.57A4 4 0 1 1 18 8.84l-8.59 8.57a2 2 0 0 1-2.83-2.83l8.49-8.48",
)];

/// Lucide `file-x`（粘贴没存下的长文本 pill）。
pub(super) const ICON_FILE_X: &[Shape] = &[
    tool_lucide_path("M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"),
    tool_lucide_path("M14 2v4a2 2 0 0 0 2 2h4"),
    tool_lucide_path("m14.5 12.5-5 5"),
    tool_lucide_path("m9.5 12.5 5 5"),
];

/// Lucide `package`（技能 pill / 技能补全行）。
pub(super) const ICON_PACKAGE: &[Shape] = &[
    tool_lucide_path(
        "M11 21.73a2 2 0 0 0 2 0l7-4A2 2 0 0 0 21 16V8a2 2 0 0 0-1-1.73l-7-4a2 2 0 0 0-2 0l-7 4A2 2 0 0 0 3 8v8a2 2 0 0 0 1 1.73z",
    ),
    tool_lucide_path("M12 22V12"),
    tool_lucide_path("m3.3 7 7.703 4.734a2 2 0 0 0 1.994 0L20.7 7"),
    tool_lucide_path("m7.5 4.27 9 5.15"),
];

/// Lucide `arrow-up-right`（回复条跳到原消息）。
pub(super) const ICON_ARROW_UP_RIGHT: &[Shape] = &[
    tool_lucide_path("M7 7h10v10"),
    tool_lucide_path("M7 17 17 7"),
];

/// Lucide `send`（纸飞机：排队卡 Send / Send all）。
pub(super) const ICON_PAPER_PLANE: &[Shape] = &[
    tool_lucide_path(
        "M14.536 21.686a.5.5 0 0 0 .937-.024l6.5-19a.496.496 0 0 0-.635-.635l-19 6.5a.5.5 0 0 0-.024.937l7.93 3.18a2 2 0 0 1 1.112 1.11z",
    ),
    tool_lucide_path("m21.854 2.147-10.94 10.939"),
];

/// Lucide `image-off`（草稿里没能带回来的图片）。
pub(super) const ICON_IMAGE_OFF: &[Shape] = &[
    tool_lucide_path("M2 2l20 20"),
    tool_lucide_path("M10.41 10.41a2 2 0 1 1-2.83-2.83"),
    tool_lucide_path("M13.5 13.5 6 21"),
    tool_lucide_path("M18 12l3 3"),
    tool_lucide_path(
        "M3.59 3.59A1.99 1.99 0 0 0 3 5v14a2 2 0 0 0 2 2h14c.55 0 1.052-.22 1.41-.59",
    ),
    tool_lucide_path("M21 15V5a2 2 0 0 0-2-2H9"),
];

/// 运行头 / 工具行图标（orca `NATIVE_CHAT_TOOL_ICON_NAMES`）。
pub(super) fn run_category_icon(category: mt_app_core::agent_session::RunCategory) -> &'static [Shape] {
    use mt_app_core::agent_session::RunCategory;
    match category {
        RunCategory::Read => ICON_EYE,
        RunCategory::Search => ICON_SEARCH,
        RunCategory::ListFiles => ICON_FOLDER,
        RunCategory::Command => ICON_SQUARE_TERMINAL,
        RunCategory::FileChange => ICON_PENCIL,
        RunCategory::WebSearch => ICON_GLOBE,
        RunCategory::Integration => ICON_PLUG,
        RunCategory::Agent => ICON_BOT,
        RunCategory::Plan => ICON_LIST_CHECKS,
        RunCategory::Tool => ICON_WRENCH,
    }
}

/// 按工具类别取对应的 14px 单色矢量图标（§5.3 完整 10 类）。
pub(super) fn tool_category_icon(category: ToolCategory) -> &'static [Shape] {
    // orca `NATIVE_CHAT_TOOL_ICON_NAMES`：读=eye、编辑=pencil、命令=square-terminal、MCP=plug、
    // 计划=list-checks、其它=wrench
    match category {
        ToolCategory::Read => ICON_EYE,
        ToolCategory::Search => ICON_SEARCH,
        ToolCategory::ListFiles => ICON_FOLDER,
        ToolCategory::Edit => ICON_PENCIL,
        ToolCategory::Shell => ICON_SQUARE_TERMINAL,
        ToolCategory::Web => ICON_GLOBE,
        ToolCategory::Mcp => ICON_PLUG,
        ToolCategory::Subagent => ICON_BOT,
        ToolCategory::Todo => ICON_LIST_CHECKS,
        ToolCategory::Other => ICON_WRENCH,
    }
}

/// Lucide `git-fork`（「Fork from this response」/「Forked from」分隔线）。
pub(super) const ICON_GIT_FORK: &[Shape] = &[
    Shape::line(
        Ink::Current,
        STROKE,
        Geom::Circle {
            c: (u(8.0), u(12.0)),
            r: u(2.0),
        },
    ),
    Shape::line(
        Ink::Current,
        STROKE,
        Geom::Circle {
            c: (u(4.0), u(4.0)),
            r: u(2.0),
        },
    ),
    Shape::line(
        Ink::Current,
        STROKE,
        Geom::Circle {
            c: (u(12.0), u(4.0)),
            r: u(2.0),
        },
    ),
    tool_lucide_path("M18 9v2c0 .6-.4 1-1 1H7c-.6 0-1-.4-1-1V9"),
    tool_lucide_path("M12 12v3"),
];

/// Lucide `zoom-in`（图片查看器放大）。
pub(super) const ICON_ZOOM_IN: &[Shape] = &[
    Shape::line(
        Ink::Current,
        STROKE,
        Geom::Circle {
            c: (u(7.333), u(7.333)),
            r: u(5.333),
        },
    ),
    tool_lucide_path("m21 21-4.3-4.3"),
    tool_lucide_path("M11 8v6"),
    tool_lucide_path("M8 11h6"),
];

/// Lucide `zoom-out`（图片查看器缩小）。
pub(super) const ICON_ZOOM_OUT: &[Shape] = &[
    Shape::line(
        Ink::Current,
        STROKE,
        Geom::Circle {
            c: (u(7.333), u(7.333)),
            r: u(5.333),
        },
    ),
    tool_lucide_path("m21 21-4.3-4.3"),
    tool_lucide_path("M8 11h6"),
];

/// Lucide `scan`（图片查看器「适应窗口」）。
pub(super) const ICON_SCAN: &[Shape] = &[
    tool_lucide_path("M3 7V5a2 2 0 0 1 2-2h2"),
    tool_lucide_path("M17 3h2a2 2 0 0 1 2 2v2"),
    tool_lucide_path("M21 17v2a2 2 0 0 1-2 2h-2"),
    tool_lucide_path("M7 21H5a2 2 0 0 1-2-2v-2"),
];

/// Lucide `download`（图片另存为）。
pub(super) const ICON_DOWNLOAD: &[Shape] = &[
    tool_lucide_path("M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"),
    tool_lucide_path("m7 10 5 5 5-5"),
    tool_lucide_path("M12 15V3"),
];

/// Lucide `external-link`（远程图片「在浏览器中打开」）。
pub(super) const ICON_EXTERNAL_LINK: &[Shape] = &[
    tool_lucide_path("M15 3h6v6"),
    tool_lucide_path("M10 14 21 3"),
    tool_lucide_path("M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6"),
];

/// Lucide `link`（远程图片卡「复制 URL」）。
pub(super) const ICON_LINK: &[Shape] = &[
    tool_lucide_path("M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71"),
    tool_lucide_path("M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71"),
];
