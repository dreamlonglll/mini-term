//! 原生聊天界面设计 token（对标 orca `main.css` / `native-chat-appearance-style.ts` 混色公式，
//! 源色取 mini-term 当前主题）。
//!
//! 所有表面底色、边框与文字层级均由当前主题前景 `fg` 与背景 `bg` 按固定比例推导（文字与边框
//! 用 `fg` 的 alpha 叠在画布上，等价于 CSS `color-mix(in srgb, fg P%, canvas)`），从而在亮色、
//! 暗色及任意外置主题包下自动与终端区视觉统一；当存在外置主题包背景图时，主画布遵循终端区
//! 单层着色约定保持通透，并对气泡 / 输入卡 / 浮层保底不透明度（≥80% 对比可读性）。
//!
//! orca 在「终端配色」模式下的混比（相对画布，`native-chat-appearance-style.ts:330-388`）：
//! accent（悬停 / 选中底）9%、muted 7%、popover 与 card 4%、border 与 input 7%、ring 44%；
//! **primary = 强调前景（单色）**、primary-foreground = 画布。选中 / 激活态因此是前景单色，
//! 不再用主题 accent 着色（B1 R5#16）。

use gpui::{Hsla, Rgba, px};
use mt_app_core::agent_session::{
    ChatContentWidth, ChatTypeScale, chat_contrast_mix, chat_strong_mix,
};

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

/// 字体阶梯、间距单位与列宽布局参数（orca `native-chat-appearance.css:1-19`）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ChatTypography {
    /// 正文字号（默认 13px，范围 12–28px）。
    pub body_px: f32,
    /// UI 行高 = round(正文×20/13)（13px 时 20px）。
    pub line_height_px: f32,
    /// 正文散文行高（= 行高 × 用户的行高系数；缺省系数时等于 `line_height_px`）。
    pub prose_line_height_px: f32,
    /// UI 控件基准字号：正文缺省 13 时 14px，否则 clamp(正文, 12, 20)。
    pub ui_px: f32,
    /// 次级 / 小字：min(正文, UI×12/14)。
    pub xs_px: f32,
    /// 极小徽章 / 分组标题：min(正文, UI×11/14)。
    pub xxs_px: f32,
    /// 最小字：max(9, UI×10/14)。
    pub xxxs_px: f32,
    /// 代码块与行内代码字号（独立设置，默认 12px）。
    pub code_px: f32,
    /// 一个 spacing 单位 = UI / 3.5（UI 14px 时 4px），间距、图标随它整体缩放。
    pub spacing_px: f32,
    /// 内容列最大宽（`None` = Full）。
    pub max_width_px: Option<f32>,
    /// 时间线外层左右留白（不含内容列自己的 5px；rail 显示时 9 单位，否则按视口宽 3 / 4 单位，
    /// 由视图按 `transcript_inset_x_px` 每帧写入）。
    pub inset_x_px: f32,
}

impl ChatTypography {
    /// 只给正文字号与列宽时，代码字号与行高取缺省（测试用）。
    #[cfg(test)]
    pub fn resolve(font_size: u32, width: ChatContentWidth) -> Self {
        Self::with(
            font_size,
            mt_app_core::agent_session::CHAT_CODE_FONT_SIZE_DEFAULT,
            mt_app_core::agent_session::CHAT_LINE_HEIGHT_DEFAULT,
            width,
        )
    }

    pub fn with(
        font_size: u32,
        code_font_size: u32,
        line_height: f32,
        width: ChatContentWidth,
    ) -> Self {
        Self::from_scale(
            ChatTypeScale::resolve(font_size, code_font_size, line_height),
            width,
        )
    }

    pub fn from_scale(scale: ChatTypeScale, width: ChatContentWidth) -> Self {
        Self {
            body_px: scale.body_px,
            line_height_px: scale.line_height_px,
            prose_line_height_px: scale.prose_line_height_px,
            ui_px: scale.ui_px,
            xs_px: scale.xs_px,
            xxs_px: scale.xxs_px,
            xxxs_px: scale.xxxs_px,
            code_px: scale.code_px,
            spacing_px: scale.spacing_px,
            max_width_px: width.max_width_px(),
            inset_x_px: scale.space(3.0),
        }
    }

    /// 换上本帧的时间线外层留白（见 [`Self::inset_x_px`]）。
    pub fn with_inset(mut self, inset_x_px: f32) -> Self {
        self.inset_x_px = inset_x_px;
        self
    }

    /// 回到纯逻辑层的字号阶梯（骨架几何计算用）。
    pub fn scale(self) -> ChatTypeScale {
        ChatTypeScale {
            body_px: self.body_px,
            ui_px: self.ui_px,
            xs_px: self.xs_px,
            xxs_px: self.xxs_px,
            xxxs_px: self.xxxs_px,
            code_px: self.code_px,
            line_height_px: self.line_height_px,
            prose_line_height_px: self.prose_line_height_px,
            spacing_px: self.spacing_px,
        }
    }

    pub fn body_size(self) -> gpui::Pixels {
        px(self.body_px)
    }

    /// 正文散文行高（消息段落与列表）。
    pub fn body_line_height(self) -> gpui::Pixels {
        px(self.prose_line_height_px)
    }

    pub fn ui_size(self) -> gpui::Pixels {
        px(self.ui_px)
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

    /// `units` 个 spacing 单位（Tailwind `p-3` = 3 单位）。
    pub fn sp(self, units: f32) -> gpui::Pixels {
        px(units * self.spacing_px)
    }

    /// 以缺省字号（UI 14px）写的定值 px 按当前字号等比换算。
    pub fn scaled(self, px_at_default: f32) -> gpui::Pixels {
        px(px_at_default * self.spacing_px / 4.0)
    }
}

/// 原生聊天全套配色 token。
#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub(super) struct ChatTokens {
    pub is_dark: bool,
    pub has_bg_art: bool,
    /// 主画布底色：暗色 fg 5% 轻混入，亮色即背景（透明背景下不叠实底）。
    pub canvas_bg: Hsla,
    /// 画布的不透明实色（primary-foreground、覆盖按钮底的圆形衬底用）。
    pub canvas_solid: Hsla,
    pub header_bg: Hsla,
    /// 正文文字（fg 88%，随对比度设置在 56/64%–100% 之间变化）。
    pub text_body: Hsla,
    /// 强调 / 标题文字（正文 + 10，封顶 100%）。
    pub text_strong: Hsla,
    /// muted-foreground（fg 62%）。
    pub text_muted: Hsla,
    /// faint：muted 再按亮 100% / 暗 83% 混入画布（≈ fg 62% / 51%）。
    pub text_subtle: Hsla,
    /// hint：faint 再按亮 72% / 暗 67% 混入画布（≈ fg 45% / 34%，对 composer 底保 3:1）。
    pub text_hint: Hsla,
    /// 代码文字（fg 85%）。
    pub code_fg: Hsla,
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
    /// 输入卡底（暗 4%，亮 = 画布）/ 恒定边框（亮 11% / 暗 9%，聚焦不变色）。
    pub composer_bg: Hsla,
    pub composer_border: Hsla,
    /// card / popover 底（4%）。
    pub card_bg: Hsla,
    pub popover_bg: Hsla,
    /// muted 底（7%）。
    pub muted_bg: Hsla,
    /// border / input（7%）。
    pub border_soft: Hsla,
    pub border_card: Hsla,
    /// accent（悬停 / 选中底，9%）。
    pub hover_bg: Hsla,
    pub pill_bg: Hsla,
    /// ring（44%）与聚焦描边（fg 50%）。
    pub ring: Hsla,
    pub focus_ring: Hsla,
    /// 提问卡选项边框（亮 16% / 暗 12%）。
    pub question_option_border: Hsla,
    /// 原生提问卡外框：orca `NativeChatQuestionCard` 的 `border-primary/28`（primary 28%）。
    pub question_card_border: Hsla,
    /// 提问卡头部色带：orca `bg-primary/9`（primary 9%）。
    pub question_band: Hsla,
    /// orca `bg-chat-foreground/5`：quiet 审批卡次按钮、选项瓦片、手填框、记录行工具 chip 的底。
    pub chip_bg: Hsla,
    /// orca `hover:bg-foreground/8`：选项瓦片悬停。
    pub chip_hover_bg: Hsla,
    /// orca `chat-foreground/10`：quiet 按钮悬停、记录行 / 回执的左边线。
    pub quiet_hover_bg: Hsla,
    /// orca `ring-foreground/45` / `outline-foreground/45`：选中瓦片内描边、键盘焦点外描边。
    pub option_ring: Hsla,
    /// orca `bg-status-success/16`：「Recommended」胶囊底。
    pub success_soft_bg: Hsla,
    /// orca `bg-primary/90`：实心主按钮悬停（primary 90%）。
    pub primary_hover: Hsla,
    /// orca `text-destructive/70`：失败工具行的图标。
    pub error_icon: Hsla,
    /// orca diff 行悬停 `hover:bg-accent/20`（accent 9% × 20%）。
    pub row_hover_bg: Hsla,
    /// orca 输入框上方任务清单的底 `bg-muted/30`（muted 7% × 30%）。
    pub task_dock_bg: Hsla,
    /// 全屏 sheet 底（暗 3%，亮 = 画布）。
    pub sheet_bg: Hsla,
    /// 选区底：链接蓝按亮 30% / 暗 40% 混入画布。
    pub selection_bg: Hsla,
    /// 链接色（主题蓝混 70%）。
    pub link: Hsla,
    /// 警告 / 未读 / diff 增删：语义色 70% 混入前景。
    pub chat_warning: Hsla,
    pub unread: Hsla,
    pub diff_added: Hsla,
    pub diff_removed: Hsla,
    /// 查找高亮 / 当前项（黄 50% / 橙 60%）。
    pub search_match_bg: Hsla,
    pub search_current_bg: Hsla,
    /// primary（单色强调前景）与其上的文字色（画布）。
    pub accent: Hsla,
    pub primary_fg: Hsla,
    /// 选中底（= accent 9%）。
    pub accent_subtle: Hsla,
    /// 主题自己的强调色（只留给确需品牌色的地方）。
    pub theme_accent: Hsla,
    pub success: Hsla,
    pub warning: Hsla,
    pub error: Hsla,
    pub attention: Hsla,
}

impl ChatTokens {
    /// 从当前 mini-term 主题色盘推导整套聊天配色 token（缺省对比度，测试用）。
    #[cfg(test)]
    pub fn resolve(has_bg_art: bool) -> Self {
        Self::resolve_with(
            has_bg_art,
            mt_app_core::agent_session::CHAT_CONTRAST_DEFAULT,
        )
    }

    /// 从当前 mini-term 主题色盘推导整套聊天配色 token，带对比度设置（50–150）。
    pub fn resolve_with(has_bg_art: bool, contrast: u32) -> Self {
        let fg = ui::text_primary();
        let bg = ui::bg_base();
        let is_dark = bg.l < 0.5;
        Self::from_theme(
            ThemeSources {
                fg,
                bg,
                accent: ui::accent(),
                link_blue: ui::color_info(),
                success: ui::color_success(),
                warning: ui::color_warning(),
                error: ui::color_error(),
                attention: ui::color_attention(),
            },
            is_dark,
            has_bg_art,
            contrast,
        )
    }

    pub fn from_theme(src: ThemeSources, is_dark: bool, has_bg_art: bool, contrast: u32) -> Self {
        let opaque_bg = Hsla { a: 1.0, ..src.bg };
        let opaque_fg = Hsla { a: 1.0, ..src.fg };
        let fg_at = |p: f32| ui::with_alpha(opaque_fg, p);
        let pick = |light: f32, dark: f32| if is_dark { dark } else { light };

        let canvas_solid = if is_dark {
            mix_srgb(opaque_bg, opaque_fg, 0.05)
        } else {
            opaque_bg
        };

        // 透明外置背景图模式下，主画布保持单层通透（仅暗色叠极轻 3% 前景纱罩，不破坏终端区一致性），
        // 卡片与输入卡底色保底 ≥80% 不透明度（orca ≥80% 规则），确保文字清晰可读。
        let canvas_bg = if has_bg_art {
            if is_dark {
                fg_at(0.03)
            } else {
                gpui::transparent_black()
            }
        } else if is_dark {
            // TerminalArea 已铺 bg_terminal()，无背景图时同样叠一层 5% fg 达成 orca 暗色 canvas 效果
            fg_at(0.05)
        } else {
            gpui::transparent_black()
        };
        let solid = |p: f32| mix_srgb(canvas_solid, opaque_fg, p);
        let surface = |color: Hsla, art_alpha: f32| Hsla {
            a: if has_bg_art { art_alpha } else { 1.0 },
            ..color
        };

        let body_mix = chat_contrast_mix(contrast, !is_dark) / 100.0;
        let strong_mix = chat_strong_mix(body_mix * 100.0) / 100.0;
        let muted = 0.62;
        let faint = muted * pick(1.0, 0.83);
        let hint = faint * pick(0.72, 0.67);

        let user_bubble_solid = solid(pick(0.04, 0.07));
        let semantic = |color: Hsla| mix_srgb(opaque_fg, Hsla { a: 1.0, ..color }, 0.70);

        Self {
            is_dark,
            has_bg_art,
            canvas_bg,
            canvas_solid,
            header_bg: gpui::transparent_black(),
            text_body: fg_at(body_mix),
            text_strong: fg_at(strong_mix),
            text_muted: fg_at(muted),
            text_subtle: fg_at(faint),
            text_hint: fg_at(hint),
            code_fg: fg_at(0.85),
            user_bubble_bg: surface(user_bubble_solid, 0.84),
            user_bubble_border: fg_at(pick(0.07, 0.06)),
            user_bubble_fade: user_bubble_solid,
            code_bg: surface(solid(pick(0.02, 0.035)), 0.82),
            code_border: fg_at(0.07),
            code_header_bg: surface(solid(pick(0.035, 0.055)), 0.86),
            inline_code_bg: surface(solid(pick(0.04, 0.06)), 0.82),
            inline_code_border: fg_at(pick(0.09, 0.08)),
            composer_bg: surface(if is_dark { solid(0.04) } else { opaque_bg }, 0.86),
            composer_border: fg_at(pick(0.11, 0.09)),
            card_bg: surface(solid(0.04), 0.86),
            popover_bg: surface(solid(0.04), 0.94),
            muted_bg: fg_at(0.07),
            border_soft: fg_at(0.07),
            border_card: fg_at(0.07),
            hover_bg: fg_at(0.09),
            pill_bg: fg_at(0.07),
            ring: fg_at(0.44),
            focus_ring: fg_at(0.50),
            question_option_border: fg_at(pick(0.16, 0.12)),
            // primary 是单色强调前景（fg × strong），`primary/N` = 再乘 N%
            question_card_border: fg_at(strong_mix * 0.28),
            question_band: fg_at(strong_mix * 0.09),
            chip_bg: fg_at(0.05),
            chip_hover_bg: fg_at(0.08),
            quiet_hover_bg: fg_at(0.10),
            option_ring: fg_at(0.45),
            success_soft_bg: ui::with_alpha(
                Hsla {
                    a: 1.0,
                    ..src.success
                },
                0.16,
            ),
            primary_hover: fg_at(strong_mix * 0.90),
            error_icon: ui::with_alpha(
                Hsla {
                    a: 1.0,
                    ..src.error
                },
                0.70,
            ),
            row_hover_bg: fg_at(0.09 * 0.20),
            task_dock_bg: fg_at(0.07 * 0.30),
            sheet_bg: surface(if is_dark { solid(0.03) } else { opaque_bg }, 0.92),
            selection_bg: mix_srgb(
                canvas_solid,
                Hsla {
                    a: 1.0,
                    ..src.link_blue
                },
                pick(0.30, 0.40),
            ),
            link: semantic(src.link_blue),
            chat_warning: semantic(src.warning),
            unread: semantic(src.link_blue),
            diff_added: semantic(src.success),
            diff_removed: semantic(src.error),
            search_match_bg: Hsla {
                a: 0.50,
                ..mt_ui::rgb8(0xf5, 0xc5, 0x18)
            },
            search_current_bg: Hsla {
                a: 0.60,
                ..mt_ui::rgb8(0xf0, 0x88, 0x3e)
            },
            accent: fg_at(strong_mix),
            primary_fg: canvas_solid,
            accent_subtle: fg_at(0.09),
            theme_accent: src.accent,
            success: src.success,
            warning: src.warning,
            error: src.error,
            attention: src.attention,
        }
    }
}

/// 推导 token 用到的主题源色。
#[derive(Clone, Copy, Debug)]
pub(super) struct ThemeSources {
    pub fg: Hsla,
    pub bg: Hsla,
    pub accent: Hsla,
    pub link_blue: Hsla,
    pub success: Hsla,
    pub warning: Hsla,
    pub error: Hsla,
    pub attention: Hsla,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sources(fg: Hsla, bg: Hsla) -> ThemeSources {
        ThemeSources {
            fg,
            bg,
            accent: mt_ui::rgb8(0xc8, 0x80, 0x5a),
            link_blue: mt_ui::rgb8(0x44, 0x93, 0xf8),
            success: mt_ui::rgb8(0x81, 0xb8, 0x8b),
            warning: mt_ui::rgb8(0xea, 0xb3, 0x08),
            error: mt_ui::rgb8(0xc7, 0x4e, 0x39),
            attention: mt_ui::rgb8(0xf0, 0x88, 0x3e),
        }
    }

    fn dark_src() -> ThemeSources {
        sources(mt_ui::rgb8(0xf0, 0xec, 0xe6), mt_ui::rgb8(0x08, 0x07, 0x06))
    }

    fn light_src() -> ThemeSources {
        sources(mt_ui::rgb8(0x0a, 0x0a, 0x0a), mt_ui::rgb8(0xff, 0xff, 0xff))
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.005
    }

    #[test]
    fn orca_mix_formula_derives_light_and_dark_tokens() {
        let dark = ChatTokens::from_theme(dark_src(), true, false, 100);
        assert!(dark.user_bubble_bg.l > mt_ui::rgb8(0x08, 0x07, 0x06).l);
        assert!(close(dark.text_body.a, 0.88));
        assert!(close(dark.text_strong.a, 0.98));
        assert!(close(dark.text_muted.a, 0.62));
        assert!(close(dark.text_subtle.a, 0.62 * 0.83));
        assert!(close(dark.text_hint.a, 0.62 * 0.83 * 0.67));
        assert!(close(dark.code_fg.a, 0.85));
        assert!(close(dark.composer_border.a, 0.09));
        assert!(close(dark.hover_bg.a, 0.09));
        assert!(close(dark.border_soft.a, 0.07));
        assert!(close(dark.ring.a, 0.44));
        assert!(close(dark.focus_ring.a, 0.50));
        assert!(close(dark.question_option_border.a, 0.12));
        // primary 是单色强调前景，primary-foreground 是画布
        assert!(close(dark.accent.a, 0.98));
        assert_eq!(
            dark.accent.h,
            ui::with_alpha(mt_ui::rgb8(0xf0, 0xec, 0xe6), 1.0).h
        );
        assert_eq!(dark.primary_fg, dark.canvas_solid);

        let light = ChatTokens::from_theme(light_src(), false, false, 100);
        assert!(light.user_bubble_bg.l < 1.0);
        assert!(close(light.composer_border.a, 0.11));
        assert!(close(light.text_subtle.a, 0.62));
        assert!(close(light.text_hint.a, 0.62 * 0.72));
        // 亮色 composer 底就是画布
        assert_eq!(
            light.composer_bg,
            ui::with_alpha(mt_ui::rgb8(0xff, 0xff, 0xff), 1.0)
        );

        // 透明背景图下保持 ≥80% 卡片与输入卡不透明度
        let glass = ChatTokens::from_theme(dark_src(), true, true, 100);
        assert!(glass.user_bubble_bg.a >= 0.80);
        assert!(glass.composer_bg.a >= 0.80);
    }

    #[test]
    fn 交互卡与工具行token按orca混比推导() {
        let dark = ChatTokens::from_theme(dark_src(), true, false, 100);
        // primary/N 跟着单色强调前景（strong 98%）走
        assert!(close(dark.question_card_border.a, 0.98 * 0.28));
        assert!(close(dark.question_band.a, 0.98 * 0.09));
        assert!(close(dark.primary_hover.a, 0.98 * 0.90));
        assert_eq!(dark.question_band.h, dark.accent.h);
        assert!(close(dark.chip_bg.a, 0.05));
        assert!(close(dark.chip_hover_bg.a, 0.08));
        assert!(close(dark.quiet_hover_bg.a, 0.10));
        assert!(close(dark.option_ring.a, 0.45));
        assert!(close(dark.row_hover_bg.a, 0.018));
        assert!(close(dark.task_dock_bg.a, 0.021));
        // 语义色只调透明度，色相不变
        assert!(close(dark.success_soft_bg.a, 0.16));
        assert_eq!(dark.success_soft_bg.h, dark.success.h);
        assert!(close(dark.error_icon.a, 0.70));
        assert_eq!(dark.error_icon.h, dark.error.h);
        // 对比度调低时 primary 系一起变淡
        let soft = ChatTokens::from_theme(dark_src(), true, false, 50);
        assert!(close(soft.question_band.a, 0.66 * 0.09));
    }

    #[test]
    fn 对比度只调正文与强调两档() {
        let soft = ChatTokens::from_theme(dark_src(), true, false, 50);
        assert!(close(soft.text_body.a, 0.56));
        assert!(close(soft.text_strong.a, 0.66));
        assert!(close(soft.text_muted.a, 0.62));
        let sharp = ChatTokens::from_theme(light_src(), false, false, 150);
        assert!(close(sharp.text_body.a, 1.0));
        assert!(close(sharp.text_strong.a, 1.0));
        let soft_light = ChatTokens::from_theme(light_src(), false, false, 50);
        assert!(close(soft_light.text_body.a, 0.64));
    }

    /// 12-10 E2E：代码块里参数名 / 类型名几乎看不见。高亮表里**每一个**名字（gpui-component
    /// `HIGHLIGHT_NAMES` 全集，外加 tree-sitter 常见的带后缀名，经前缀回落到同一组），在内置
    /// 亮暗两套主题下、会话代码块 / 行内代码 / 代码块头三种底与文档页底上，对比度都 ≥4.5；
    /// 注释、标点、运算符、补全提示放宽到 ≥3（理由见 `crate::theme::CODE_FAINT_MIN_CONTRAST`）。
    #[test]
    fn 代码高亮每个名字在亮暗代码底上都读得清() {
        use crate::theme::{
            CODE_FAINT_MIN_CONTRAST, CODE_TEXT_MIN_CONTRAST, contrast, faint_highlight_name,
            highlight_theme_for,
        };
        use mt_ui::theme_bridge::Appearance;
        const NAMES: &[&str] = &[
            "attribute",
            "boolean",
            "comment",
            "comment.doc",
            "constant",
            "constructor",
            "embedded",
            "emphasis",
            "emphasis.strong",
            "enum",
            "function",
            "hint",
            "keyword",
            "label",
            "link_text",
            "link_uri",
            "number",
            "operator",
            "predictive",
            "preproc",
            "primary",
            "property",
            "punctuation",
            "punctuation.bracket",
            "punctuation.delimiter",
            "punctuation.list_marker",
            "punctuation.special",
            "string",
            "string.escape",
            "string.regex",
            "string.special",
            "string.special.symbol",
            "tag",
            "tag.doctype",
            "text.code.span",
            "text.literal",
            "title",
            "type",
            "variable",
            "variable.special",
            "variant",
            // tree-sitter 查询里常见、表里没有、靠前缀回落的名字（`pub fn add(a: i32, b: i32)`
            // 的参数名就是 `variable.parameter`，`i32` 是 `type.builtin`）
            "variable.parameter",
            "variable.builtin",
            "variable.member",
            "type.builtin",
            "function.method",
            "function.builtin",
            "function.macro",
            "keyword.function",
            "keyword.modifier",
            "constant.builtin",
            "string.documentation",
            "comment.line",
        ];
        for (appearance, palette) in [
            (Appearance::Dark, crate::ui::Palette::dark()),
            (Appearance::Light, crate::ui::Palette::light()),
        ] {
            let is_dark = matches!(appearance, Appearance::Dark);
            let chat = ChatTokens::from_theme(
                ThemeSources {
                    fg: palette.text_primary,
                    bg: palette.bg_base,
                    accent: palette.accent,
                    link_blue: palette.color_info,
                    success: palette.color_success,
                    warning: palette.color_warning,
                    error: palette.color_error,
                    attention: palette.color_attention,
                },
                is_dark,
                false,
                mt_app_core::agent_session::CHAT_CONTRAST_DEFAULT,
            );
            let surfaces = [
                ("代码块", chat.code_bg),
                ("行内代码", chat.inline_code_bg),
                ("代码块头", chat.code_header_bg),
                ("文档页", palette.bg_base),
            ];
            let theme = highlight_theme_for(&palette, appearance);
            for name in NAMES {
                let Some(color) = theme.style.syntax.style(name).and_then(|s| s.color) else {
                    panic!("{appearance:?}：高亮名 {name} 没有配色，会回落到组件库的默认色");
                };
                let min = if faint_highlight_name(name) {
                    CODE_FAINT_MIN_CONTRAST
                } else {
                    CODE_TEXT_MIN_CONTRAST
                };
                for (what, bg) in surfaces {
                    let ratio = contrast(color, bg);
                    assert!(
                        ratio >= min,
                        "{appearance:?}：{name} 在{what}底上对比度 {ratio:.2} < {min}"
                    );
                }
            }
        }
    }

    #[test]
    fn typography_scales_and_clamps_properly() {
        let def = ChatTypography::resolve(13, ChatContentWidth::Comfortable);
        assert_eq!(def.body_px, 13.0);
        assert_eq!(def.line_height_px, 20.0);
        assert_eq!(def.ui_px, 14.0);
        assert_eq!(def.code_px, 12.0);
        assert_eq!(def.max_width_px, Some(736.0));
        assert_eq!(def.sp(3.0), px(12.0));
        assert_eq!(def.scaled(32.0), px(32.0));

        let wide = ChatTypography::with(16, 14, 1.8, ChatContentWidth::Wide);
        assert_eq!(wide.body_px, 16.0);
        assert_eq!(wide.code_px, 14.0);
        assert_eq!(wide.prose_line_height_px, (16.0f32 * 1.8).round());
        assert_eq!(wide.max_width_px, Some(960.0));

        let full = ChatTypography::resolve(99, ChatContentWidth::Full);
        assert_eq!(full.body_px, 28.0);
        assert_eq!(full.ui_px, 20.0);
        assert_eq!(full.max_width_px, None);
        assert_eq!(full.scale().spacing_px, 20.0 / 3.5);
    }
}
