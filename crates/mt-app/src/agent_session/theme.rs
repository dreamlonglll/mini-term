//! 原生聊天界面设计 token（对标 orca `main.css` 混色公式，源色取 mini-term 当前主题）。
//!
//! 所有表面底色、边框与文字层级均由当前主题前景 `fg` 与背景 `bg` 按固定比例
//! `sRGB` 混合推导，从而在亮色、暗色及任意外置主题包下自动与终端区视觉统一；
//! 当存在外置主题包背景图时，主画布遵循终端区单层着色约定保持通透，并对气泡/输入卡/
//! 浮层保底不透明度（≥80% 对比可读性）。

use gpui::{Hsla, Rgba, px};
use mt_app_core::agent_session::{CHAT_FONT_SIZE_MAX, CHAT_FONT_SIZE_MIN, ChatContentWidth};

use crate::ui;

/// 在 sRGB 空间把 `fg` 按 `fg_ratio`（0.0–1.0）混入 `bg`（等价于 CSS `color-mix(in srgb, fg P%, bg)`）。
pub(super) fn mix_srgb(bg: Hsla, fg: Hsla, fg_ratio: f32) -> Hsla {
    let t = fg_ratio.clamp(0.0, 1.0);
    let b: Rgba = bg.into();
    let f: Rgba = fg.into();
    let mixed = Rgba {
        r: b.r * (1.0 - t) + f.r * t,
        g: b.g * (1.0 - t) + f.g * t,
        b: b.b * (1.0 - t) + f.b * t,
        a: 1.0,
    };
    mixed.into()
}

/// 字体阶梯与列宽布局参数（§4.2）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ChatTypography {
    /// 正文字号（默认 13px，范围 12–28px）。
    pub body_px: f32,
    /// 正文行高（13px 时精确 20px，随字号等比缩放）。
    pub body_line_height_px: f32,
    /// UI 控件基准字号（默认 14px，微调跟随正文字号）。
    pub ui_px: f32,
    /// 次级/小字（12px）。
    pub xs_px: f32,
    /// 极小徽章/分组标题（11px）。
    pub xxs_px: f32,
    /// 代码块与行内代码字号（默认 12px，与正文保持 -1px 阶梯）。
    pub code_px: f32,
    /// 内容列最大宽（`None` = Full）。
    pub max_width_px: Option<f32>,
}

impl ChatTypography {
    pub fn resolve(font_size: u32, width: ChatContentWidth) -> Self {
        let clamped = font_size.clamp(CHAT_FONT_SIZE_MIN, CHAT_FONT_SIZE_MAX) as f32;
        let delta = clamped - 13.0;
        Self {
            body_px: clamped,
            body_line_height_px: (clamped * (20.0 / 13.0)).round(),
            ui_px: (14.0 + delta * 0.5).clamp(12.0, 20.0),
            xs_px: (12.0 + delta * 0.35).clamp(11.0, 17.0),
            xxs_px: (11.0 + delta * 0.25).clamp(10.0, 15.0),
            code_px: (clamped - 1.0).max(11.0),
            max_width_px: width.max_width_px(),
        }
    }

    pub fn body_size(self) -> gpui::Pixels {
        px(self.body_px)
    }

    pub fn body_line_height(self) -> gpui::Pixels {
        px(self.body_line_height_px)
    }

    pub fn xs_size(self) -> gpui::Pixels {
        px(self.xs_px)
    }

    pub fn xxs_size(self) -> gpui::Pixels {
        px(self.xxs_px)
    }

    pub fn code_size(self) -> gpui::Pixels {
        px(self.code_px)
    }
}

/// 原生聊天全套配色 token（替换旧 `SurfaceTone`）。
#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub(super) struct ChatTokens {
    pub is_dark: bool,
    pub has_bg_art: bool,
    /// 主画布底色：暗色 fg 5% 轻混入（透明背景下不叠实底，以 5% fg 柔化层体现层次）。
    pub canvas_bg: Hsla,
    pub header_bg: Hsla,
    /// 正文文字（fg 88%）。
    pub text_body: Hsla,
    /// 强调/标题文字（fg 98%）。
    pub text_strong: Hsla,
    /// 柔和次要文字（fg 58%）。
    pub text_muted: Hsla,
    /// 极弱提示/时间戳（fg 42%）。
    pub text_subtle: Hsla,
    /// 用户气泡底 / 边（亮 4%/7%，暗 7%/6%）。
    pub user_bubble_bg: Hsla,
    pub user_bubble_border: Hsla,
    /// 折叠渐变底部融合色。
    pub user_bubble_fade: Hsla,
    /// 代码块底 / 边（亮 2%/7%，暗 3.5%/7%）。
    pub code_bg: Hsla,
    pub code_border: Hsla,
    /// 代码块头部底色。
    pub code_header_bg: Hsla,
    /// 行内代码底 / 边（亮 4%/9%，暗 6%/8%）。
    pub inline_code_bg: Hsla,
    pub inline_code_border: Hsla,
    /// 输入卡底 / 恒定边框（亮 11% / 暗 9%，聚焦不变色）。
    pub composer_bg: Hsla,
    pub composer_border: Hsla,
    /// 卡片 / 浮层底 / 边。
    pub card_bg: Hsla,
    pub border_soft: Hsla,
    pub border_card: Hsla,
    pub hover_bg: Hsla,
    pub pill_bg: Hsla,
    /// 链接色（主题蓝混 70%）。
    pub link: Hsla,
    /// 查找高亮 / 当前项（黄 50% / 橙 60%）。
    pub search_match_bg: Hsla,
    pub search_current_bg: Hsla,
    /// 语义色直通。
    pub accent: Hsla,
    pub accent_subtle: Hsla,
    pub success: Hsla,
    pub warning: Hsla,
    pub error: Hsla,
    pub attention: Hsla,
}

impl ChatTokens {
    /// 从当前 mini-term 主题色盘推导整套聊天配色 token。
    pub fn resolve(has_bg_art: bool) -> Self {
        let fg = ui::text_primary();
        let bg = ui::bg_base();
        let is_dark = bg.l < 0.5;
        Self::from_theme(
            fg,
            bg,
            ui::accent(),
            ui::color_info(),
            is_dark,
            has_bg_art,
        )
    }

    pub fn from_theme(
        fg: Hsla,
        bg: Hsla,
        accent: Hsla,
        link_blue: Hsla,
        is_dark: bool,
        has_bg_art: bool,
    ) -> Self {
        let opaque_bg = Hsla { a: 1.0, ..bg };
        let opaque_fg = Hsla { a: 1.0, ..fg };

        let canvas_solid = if is_dark {
            mix_srgb(opaque_bg, opaque_fg, 0.05)
        } else {
            opaque_bg
        };

        // 透明外置背景图模式下，主画布保持单层通透（仅暗色叠极轻 4% 前景纱罩，不破坏终端区一致性），
        // 卡片与输入卡底色保底 ≥80% 不透明度（orca ≥80% 规则），确保文字清晰可读。
        let canvas_bg = if has_bg_art {
            if is_dark {
                ui::with_alpha(opaque_fg, 0.03)
            } else {
                gpui::transparent_black()
            }
        } else if is_dark {
            // TerminalArea 已铺 bg_terminal()，无背景图时同样叠一层 5% fg 达成 orca 暗色 canvas 效果
            ui::with_alpha(opaque_fg, 0.05)
        } else {
            gpui::transparent_black()
        };

        let user_bubble_solid = mix_srgb(canvas_solid, opaque_fg, if is_dark { 0.07 } else { 0.04 });
        let code_solid = mix_srgb(canvas_solid, opaque_fg, if is_dark { 0.035 } else { 0.02 });
        let code_header_solid = mix_srgb(canvas_solid, opaque_fg, if is_dark { 0.055 } else { 0.035 });
        let inline_code_solid = mix_srgb(canvas_solid, opaque_fg, if is_dark { 0.06 } else { 0.04 });
        let composer_solid = if is_dark {
            mix_srgb(canvas_solid, opaque_fg, 0.03)
        } else {
            opaque_bg
        };
        let card_solid = mix_srgb(canvas_solid, opaque_fg, if is_dark { 0.045 } else { 0.025 });

        let surface_alpha = if has_bg_art { 0.84 } else { 1.0 };

        Self {
            is_dark,
            has_bg_art,
            canvas_bg,
            header_bg: gpui::transparent_black(),
            text_body: ui::with_alpha(opaque_fg, 0.88),
            text_strong: ui::with_alpha(opaque_fg, 0.98),
            text_muted: ui::with_alpha(opaque_fg, 0.58),
            text_subtle: ui::with_alpha(opaque_fg, 0.42),
            user_bubble_bg: Hsla {
                a: surface_alpha,
                ..user_bubble_solid
            },
            user_bubble_border: ui::with_alpha(opaque_fg, if is_dark { 0.06 } else { 0.07 }),
            user_bubble_fade: user_bubble_solid,
            code_bg: Hsla {
                a: if has_bg_art { 0.82 } else { 1.0 },
                ..code_solid
            },
            code_border: ui::with_alpha(opaque_fg, 0.07),
            code_header_bg: Hsla {
                a: if has_bg_art { 0.86 } else { 1.0 },
                ..code_header_solid
            },
            inline_code_bg: Hsla {
                a: if has_bg_art { 0.82 } else { 1.0 },
                ..inline_code_solid
            },
            inline_code_border: ui::with_alpha(opaque_fg, if is_dark { 0.08 } else { 0.09 }),
            composer_bg: Hsla {
                a: if has_bg_art { 0.86 } else { 1.0 },
                ..composer_solid
            },
            composer_border: ui::with_alpha(opaque_fg, if is_dark { 0.09 } else { 0.11 }),
            card_bg: Hsla {
                a: if has_bg_art { 0.86 } else { 1.0 },
                ..card_solid
            },
            border_soft: ui::with_alpha(opaque_fg, if is_dark { 0.07 } else { 0.08 }),
            border_card: ui::with_alpha(opaque_fg, if is_dark { 0.10 } else { 0.11 }),
            hover_bg: ui::with_alpha(opaque_fg, if is_dark { 0.07 } else { 0.05 }),
            pill_bg: ui::with_alpha(opaque_fg, if is_dark { 0.06 } else { 0.045 }),
            link: mix_srgb(opaque_fg, Hsla { a: 1.0, ..link_blue }, 0.70),
            search_match_bg: Hsla {
                a: 0.50,
                ..mt_ui::rgb8(0xf5, 0xc5, 0x18)
            },
            search_current_bg: Hsla {
                a: 0.60,
                ..mt_ui::rgb8(0xf0, 0x88, 0x3e)
            },
            accent,
            accent_subtle: ui::with_alpha(accent, if is_dark { 0.14 } else { 0.10 }),
            success: ui::color_success(),
            warning: ui::color_warning(),
            error: ui::color_error(),
            attention: ui::color_attention(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orca_mix_formula_derives_light_and_dark_tokens() {
        let dark = ChatTokens::from_theme(
            mt_ui::rgb8(0xf0, 0xec, 0xe6),
            mt_ui::rgb8(0x08, 0x07, 0x06),
            mt_ui::rgb8(0xc8, 0x80, 0x5a),
            mt_ui::rgb8(0x6a, 0x9f, 0xd4),
            true,
            false,
        );
        assert!(dark.user_bubble_bg.l > mt_ui::rgb8(0x08, 0x07, 0x06).l);
        assert!((dark.text_body.a - 0.88).abs() < 0.01);
        assert!((dark.text_strong.a - 0.98).abs() < 0.01);
        assert!((dark.composer_border.a - 0.09).abs() < 0.01);

        let light = ChatTokens::from_theme(
            mt_ui::rgb8(0x0a, 0x0a, 0x0a),
            mt_ui::rgb8(0xff, 0xff, 0xff),
            mt_ui::rgb8(0xb0, 0x68, 0x30),
            mt_ui::rgb8(0x28, 0x60, 0xa0),
            false,
            false,
        );
        assert!(light.user_bubble_bg.l < 1.0);
        assert!((light.composer_border.a - 0.11).abs() < 0.01);

        // 透明背景图下保持 ≥80% 卡片与输入卡不透明度
        let glass = ChatTokens::from_theme(
            mt_ui::rgb8(0xf0, 0xec, 0xe6),
            mt_ui::rgb8(0x08, 0x07, 0x06),
            mt_ui::rgb8(0xc8, 0x80, 0x5a),
            mt_ui::rgb8(0x6a, 0x9f, 0xd4),
            true,
            true,
        );
        assert!(glass.user_bubble_bg.a >= 0.80);
        assert!(glass.composer_bg.a >= 0.80);
    }

    #[test]
    fn typography_scales_and_clamps_properly() {
        let def = ChatTypography::resolve(13, ChatContentWidth::Comfortable);
        assert_eq!(def.body_px, 13.0);
        assert_eq!(def.body_line_height_px, 20.0);
        assert_eq!(def.code_px, 12.0);
        assert_eq!(def.max_width_px, Some(736.0));

        let wide = ChatTypography::resolve(16, ChatContentWidth::Wide);
        assert_eq!(wide.body_px, 16.0);
        assert_eq!(wide.max_width_px, Some(960.0));

        let full = ChatTypography::resolve(99, ChatContentWidth::Full);
        assert_eq!(full.body_px, 28.0);
        assert_eq!(full.max_width_px, None);
    }
}
