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

/// 加号（新增文件 diff）。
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

/// 垃圾桶/减号（删除文件 diff）。
pub(super) const ICON_TRASH: &[Shape] = &[
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(3.2), u(4.8)), (u(12.8), u(4.8))]),
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polygon(&[
            (u(4.6), u(4.8)),
            (u(11.4), u(4.8)),
            (u(10.8), u(13.2)),
            (u(5.2), u(13.2)),
        ]),
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(6.2), u(2.8)), (u(9.8), u(2.8))]),
    ),
];

/// 右向箭头（文件改名 old -> new）。
pub(super) const ICON_ARROW_RIGHT: &[Shape] = &[
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(3.2), u(8.0)), (u(12.6), u(8.0))]),
    ),
    Shape::line(
        Ink::Current,
        STROKE_THIN,
        Geom::Polyline(&[(u(9.2), u(4.8)), (u(12.6), u(8.0)), (u(9.2), u(11.2))]),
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

/// 盾牌（手动审批模式）。
pub(super) const ICON_SHIELD: &[Shape] = &[Shape::line(
    Ink::Current,
    STROKE_THIN,
    Geom::Polygon(&[
        (u(8.0), u(2.2)),
        (u(13.0), u(4.2)),
        (u(12.6), u(9.2)),
        (u(8.0), u(13.8)),
        (u(3.4), u(9.2)),
        (u(3.0), u(4.2)),
    ]),
)];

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

/// 水平省略号 `···`（极窄面板溢出控件菜单）。
pub(super) const ICON_MORE: &[Shape] = &[
    Shape::fill(
        Ink::Current,
        Geom::Circle {
            c: (u(3.6), u(8.0)),
            r: u(1.15),
        },
    ),
    Shape::fill(
        Ink::Current,
        Geom::Circle {
            c: (u(8.0), u(8.0)),
            r: u(1.15),
        },
    ),
    Shape::fill(
        Ink::Current,
        Geom::Circle {
            c: (u(12.4), u(8.0)),
            r: u(1.15),
        },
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

/// 按工具类别取对应的 14px 单色矢量图标（§5.3 完整 10 类）。
pub(super) fn tool_category_icon(category: ToolCategory) -> &'static [Shape] {
    match category {
        ToolCategory::Read => ICON_FILE,
        ToolCategory::Search => ICON_SEARCH,
        ToolCategory::ListFiles => ICON_FOLDER,
        ToolCategory::Edit => ICON_EDIT,
        ToolCategory::Shell => ICON_TERMINAL,
        ToolCategory::Web => ICON_GLOBE,
        ToolCategory::Mcp => ICON_MCP,
        ToolCategory::Subagent => ICON_BOT,
        ToolCategory::Todo => ICON_PLAN,
        ToolCategory::Other => ICON_TOOL,
    }
}
