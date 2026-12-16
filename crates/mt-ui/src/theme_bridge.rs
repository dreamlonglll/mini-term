//! 主题桥：mini-term 的外置主题包 → 终端配色 + gpui-component 主题层。
//!
//! # 一份 theme.json，两个下游
//!
//! ```text
//!                        ┌── TerminalTheme ─────→ TerminalElement（16 色/前后景/光标/选择）
//! themes/<id>/theme.json ┤
//!  (mt_theme_packs::ThemePacks)└── gpui_component::ThemeConfig → Theme 全局（面板/按钮/边框/tab）
//! ```
//!
//! **内置明暗两套走同一份映射**：mt-app 把 `ui::Palette`（`styles.css` 那份唯一
//! 来源）改名成 [`ThemeTokens`] 传进 [`switch_to_builtin`]，与皮肤共用
//! [`build_theme_config`]。否则内置主题下 `Theme` 停在 `ThemeRegistry` 的出厂
//! 中性灰上，暖棕系的自绘面板里套一个灰底 Dialog / 灰边 Input / 灰滚动条。
//!
//! 原来这两条在 Web 侧是「CSS 变量」与「xterm setTheme」，各走各的；GPUI 侧
//! 后者换成 gpui-component 自带的 JSON 主题层 + 运行时注册表，前者仍是我们自己的
//! [`TerminalTheme`]。**语义映射逐条对齐 `src/utils/themePackManager.ts`** ——
//! 同一个皮肤包在新旧两版里必须长得一样，否则用户会以为是自己的包坏了。
//!
//! # 为什么解析放在 mt-ui 而不是 mt-theme-packs
//!
//! 文件层（`mt-theme-packs`，自 mt-config 拆出）明确不依赖 gpui（它的测试要能脱离
//! GPUI 跑）。而映射的产物全是 gpui 类型（`Hsla` / `ThemeConfig`），所以校验与映射
//! 整块归 mt-ui，文件层只管「目录里有哪些包、原文是什么」。这条分界是该 crate
//! 模块注释里就写好的。
//!
//! # 背景图
//!
//! 本模块只出**数据**（[`BackgroundArt`]：图片路径、焦点、压暗色），渲染在
//! [`crate::background`]：cover/contain 的 bounds 自算 + `focus` 的百分比定位 +
//! 压暗纱罩。终端侧「默认背景不发 quad」+ 半透明的 `TerminalTheme::background`
//! 是它能透上来的前提，两边合起来才是一套。

use std::path::{Path, PathBuf};
use std::rc::Rc;

use anyhow::{Context as _, Result, anyhow, bail};
use gpui::{App, Hsla, Rgba, Window};
use gpui_component::{Theme, ThemeConfig, ThemeMode, ThemeRegistry};
use serde::Deserialize;

use crate::terminal::{TerminalTheme, rgb8};

// ───────────────────────── theme.json 的形状 ─────────────────────────

/// theme.json 的语义色（Dream Skin 契约 + 扩展槽位）。前 7 个必填，其余全部可选。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThemePackColors {
    pub background: String,
    pub panel: String,
    pub panel_alt: String,
    pub accent: String,
    pub text: String,
    pub muted: String,
    pub line: String,
    #[serde(default)]
    pub accent_alt: Option<String>,
    #[serde(default)]
    pub secondary: Option<String>,
    #[serde(default)]
    pub highlight: Option<String>,
    /// 错误 / 危险态（不写则保留明暗内置基线）
    #[serde(default)]
    pub error: Option<String>,
    /// AI 工作中状态灯（不写则保留明暗内置基线）
    #[serde(default)]
    pub ai_working: Option<String>,
    /// AI 等你处理状态灯（不写则保留明暗内置基线）
    #[serde(default)]
    pub attention: Option<String>,
    /// 文件树文件夹图标色
    #[serde(default)]
    pub folder: Option<String>,
    /// 文件树文件图标色
    #[serde(default)]
    pub file: Option<String>,
    /// AI 品牌 / 排行渐变 / 默认语法 keyword 色
    #[serde(default)]
    pub ai: Option<String>,
    /// 次级文本色（不写 = text 75% alpha）
    #[serde(default)]
    pub text_secondary: Option<String>,
    /// 极淡强调底（不写 = accent 18% alpha）
    #[serde(default)]
    pub accent_subtle: Option<String>,
    /// 较实强调底（不写 = accent 33% alpha）
    #[serde(default)]
    pub accent_muted: Option<String>,
    /// 弱分隔线（不写 = line 60% alpha）
    #[serde(default)]
    pub border_subtle: Option<String>,
    /// 强分隔线（不写 = line 140% alpha）
    #[serde(default)]
    pub border_strong: Option<String>,
}

/// 支持 `"12px"` / `"12"` 字符串或纯数字 `12` 的可选长度反序列化器。
fn deserialize_opt_length<'de, D>(deserializer: D) -> std::result::Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum StringOrNum {
        Str(String),
        Num(f64),
    }
    Ok(
        Option::<StringOrNum>::deserialize(deserializer)?.map(|v| match v {
            StringOrNum::Str(s) => s,
            StringOrNum::Num(n) => format!("{n}px"),
        }),
    )
}

/// 背景图构图参数。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThemePackArt {
    pub focus_x: Option<f32>,
    pub focus_y: Option<f32>,
}

/// 氛围层与材质旋钮（全部可选）。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThemePackEffects {
    pub surface_opacity: Option<f32>,
    pub background_dim: Option<f32>,
    pub terminal_opacity: Option<f32>,
    /// 通用面板/卡片基准圆角（如 `"10px"` 或 `10`），驱动 GUI 会话与主壳圆角阶梯。
    #[serde(default, deserialize_with = "deserialize_opt_length")]
    pub surface_radius: Option<String>,
    /// 弹窗毛玻璃快照模糊强度（如 `"12px"`，`"0px"` = 关闭毛玻璃）。
    #[serde(default, deserialize_with = "deserialize_opt_length")]
    pub surface_blur: Option<String>,
    /// 背景图解码期静态轻模糊半径（逻辑 px，0..24；0 = 原图清晰）。
    #[serde(default)]
    pub background_blur: Option<f32>,
    /// 纱罩顶部/整体颜色（默认取 `colors.background`；不带 alpha 时自动套 `backgroundDim`）。
    #[serde(default)]
    pub dim_color: Option<String>,
    /// 可选底部纱罩色：声明后自动启用自顶向下的双色氛围渐变纱罩。
    #[serde(default)]
    pub dim_gradient_bottom: Option<String>,
    /// 弹窗遮罩压暗色（默认 `rgba(0, 0, 0, 0.5)`）。
    #[serde(default)]
    pub overlay_scrim: Option<String>,
    /// 阴影强度倍率（0.0 = 扁平无影，1.0 = 默认，上限 1.8）。
    #[serde(default)]
    pub shadow_strength: Option<f32>,
    /// 文件编辑器/预览页在带背景图时的不透明度（默认跟随 `surfaceOpacity`）。
    #[serde(default)]
    pub document_opacity: Option<f32>,
}

/// GUI AI 会话的强调色模式。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatAccentMode {
    /// orca 极简单色（强调色 = 正文前景，缺省兼容行为）。
    #[default]
    Monochrome,
    /// 使用主题包的 `colors.accent` 驱动发送按钮、聚焦框、选中项、进度条与提问卡色带。
    Themed,
}

/// GUI AI 会话里用户消息的排版与外观风格。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatUserStyle {
    /// 右对齐圆角气泡（缺省，orca 原版风格）。
    #[default]
    Bubble,
    /// 全宽左侧强调竖线 + 轻底卡片（冷峻机能 / 工程风）。
    Stripe,
    /// 全宽极轻底通栏条（清透文档阅读风）。
    Flat,
}

/// GUI AI 会话专属样式覆盖（`theme.json` 的 `chat` 字段，全部可选）。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThemePackChat {
    #[serde(default)]
    pub accent_mode: Option<ChatAccentMode>,
    #[serde(default)]
    pub user_style: Option<ChatUserStyle>,
    /// 会话主画布着色（可含 alpha）。
    #[serde(default)]
    pub canvas_bg: Option<String>,
    /// 带背景图时会话画布的着色不透明度（0..1）。
    #[serde(default)]
    pub canvas_opacity: Option<f32>,
    /// 带背景图时气泡 / 输入卡 / 卡片的保底不透明度（夹在 0.72..1.0）。
    #[serde(default)]
    pub surface_opacity: Option<f32>,
    #[serde(default)]
    pub user_bubble_bg: Option<String>,
    #[serde(default)]
    pub user_bubble_border: Option<String>,
    #[serde(default)]
    pub user_bubble_text: Option<String>,
    /// 助手正文可选轻衬底（不写 = 保持透明流式无框）。
    #[serde(default)]
    pub assistant_surface_bg: Option<String>,
    #[serde(default)]
    pub assistant_surface_border: Option<String>,
    #[serde(default)]
    pub composer_bg: Option<String>,
    #[serde(default)]
    pub composer_border: Option<String>,
    /// 输入卡获得焦点时的边框色（themed 模式下未写则自动给柔和 accent）。
    #[serde(default)]
    pub composer_focus_border: Option<String>,
    /// 输入卡提醒光晕色（如跳到输入框时的呼吸光晕）。
    #[serde(default)]
    pub composer_glow: Option<String>,
    #[serde(default)]
    pub code_bg: Option<String>,
    #[serde(default)]
    pub code_header_bg: Option<String>,
    #[serde(default)]
    pub code_border: Option<String>,
    #[serde(default)]
    pub inline_code_bg: Option<String>,
    #[serde(default)]
    pub inline_code_border: Option<String>,
    #[serde(default)]
    pub card_bg: Option<String>,
    #[serde(default)]
    pub card_border: Option<String>,
    #[serde(default)]
    pub popover_bg: Option<String>,
    #[serde(default)]
    pub question_band_bg: Option<String>,
    #[serde(default)]
    pub question_card_border: Option<String>,
    #[serde(default)]
    pub link: Option<String>,
    #[serde(default)]
    pub selection_bg: Option<String>,
    #[serde(default)]
    pub search_match_bg: Option<String>,
    #[serde(default)]
    pub search_current_bg: Option<String>,
    /// 额度条与上下文环常规进度色。
    #[serde(default)]
    pub progress_fill: Option<String>,
    /// 几何圆角单独覆盖（px，0..28；未写时按 `effects.surfaceRadius` 自动派生）。
    #[serde(default)]
    pub bubble_radius: Option<f32>,
    #[serde(default)]
    pub composer_radius: Option<f32>,
    #[serde(default)]
    pub code_radius: Option<f32>,
    #[serde(default)]
    pub card_radius: Option<f32>,
    #[serde(default)]
    pub control_radius: Option<f32>,
}

/// 代码语法高亮 9 组语义色覆盖（`theme.json` 的 `syntax` 字段，全部可选）。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThemePackSyntax {
    #[serde(default)]
    pub keyword: Option<String>,
    #[serde(default)]
    pub string: Option<String>,
    #[serde(default)]
    pub number: Option<String>,
    #[serde(default)]
    pub function: Option<String>,
    #[serde(default, rename = "type")]
    pub type_name: Option<String>,
    #[serde(default)]
    pub property: Option<String>,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub operator: Option<String>,
}

/// Diff 视图配色覆盖（`theme.json` 的 `diff` 字段，全部可选）。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThemePackDiff {
    #[serde(default)]
    pub add_bg: Option<String>,
    #[serde(default)]
    pub add_text: Option<String>,
    #[serde(default)]
    pub del_bg: Option<String>,
    #[serde(default)]
    pub del_text: Option<String>,
    #[serde(default)]
    pub mod_bg: Option<String>,
    #[serde(default)]
    pub mod_text: Option<String>,
}

/// 作者可覆盖的 24 个 xterm 字段（全部可选）。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThemePackTerminal {
    pub background: Option<String>,
    pub foreground: Option<String>,
    pub cursor: Option<String>,
    pub cursor_accent: Option<String>,
    pub selection_background: Option<String>,
    pub selection_foreground: Option<String>,
    pub black: Option<String>,
    pub red: Option<String>,
    pub green: Option<String>,
    pub yellow: Option<String>,
    pub blue: Option<String>,
    pub magenta: Option<String>,
    pub cyan: Option<String>,
    pub white: Option<String>,
    pub bright_black: Option<String>,
    pub bright_red: Option<String>,
    pub bright_green: Option<String>,
    pub bright_yellow: Option<String>,
    pub bright_blue: Option<String>,
    pub bright_magenta: Option<String>,
    pub bright_cyan: Option<String>,
    pub bright_white: Option<String>,
}

impl ThemePackTerminal {
    /// 按 ANSI 槽位取覆盖值（0..16）。
    fn ansi(&self, index: usize) -> Option<&String> {
        let slot = match index {
            0 => &self.black,
            1 => &self.red,
            2 => &self.green,
            3 => &self.yellow,
            4 => &self.blue,
            5 => &self.magenta,
            6 => &self.cyan,
            7 => &self.white,
            8 => &self.bright_black,
            9 => &self.bright_red,
            10 => &self.bright_green,
            11 => &self.bright_yellow,
            12 => &self.bright_blue,
            13 => &self.bright_magenta,
            14 => &self.bright_cyan,
            15 => &self.bright_white,
            _ => return None,
        };
        slot.as_ref()
    }
}

/// 明暗态。皮肤的明暗由作者在 theme.json 里定死（不跟随系统）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    Dark,
    Light,
}

impl Appearance {
    pub fn is_dark(self) -> bool {
        matches!(self, Appearance::Dark)
    }

    fn theme_mode(self) -> ThemeMode {
        match self {
            Appearance::Dark => ThemeMode::Dark,
            Appearance::Light => ThemeMode::Light,
        }
    }
}

/// 解析并校验之后的主题包定义。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThemePackDef {
    pub id: String,
    pub name: String,
    pub appearance: Appearance,
    pub colors: ThemePackColors,
    /// 背景图文件名（相对包目录）。无 = 纯 token 主题。
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub art: ThemePackArt,
    #[serde(default)]
    pub effects: ThemePackEffects,
    #[serde(default)]
    pub chat: ThemePackChat,
    #[serde(default)]
    pub syntax: ThemePackSyntax,
    #[serde(default)]
    pub diff: ThemePackDiff,
    #[serde(default)]
    pub terminal: ThemePackTerminal,
}

// ───────────────────────── 校验 ─────────────────────────

/// 解析 theme.json 原文。不合法直接报错（错误文本面向设置页展示）。
///
/// 校验口径与前端 `parseThemePack` 一致：色值必须解析得出、`image` 必须是包内
/// 文件名（不许含路径分隔符与 `..`）、空串 `image` 归一成「没有背景图」。
///
/// 最后一条不是洁癖：`image: ""` 曾能通过校验，此后「有没有背景图」两处判据
/// 各说各话，终端被透明化而氛围层根本没挂上 —— 用户看到的是一个纯黑窗口。
pub fn parse_theme_pack(theme_id: &str, json: &str) -> Result<ThemePackDef> {
    let mut def: ThemePackDef =
        serde_json::from_str(json).map_err(|e| anyhow!("theme.json 解析失败: {e}"))?;
    if def.id.trim().is_empty() {
        bail!("theme.json 缺少 id");
    }
    if def.name.trim().is_empty() {
        bail!("theme.json 缺少 name");
    }
    if def.id != theme_id {
        // 与前端同样只警告：以目录名为准，包还是能用
        tracing::warn!(
            "[mt-ui] 主题包目录名 {theme_id} 与 theme.json id {} 不一致，以目录名为准",
            def.id
        );
    }

    let colors = &def.colors;
    for (label, value) in [
        ("background", &colors.background),
        ("panel", &colors.panel),
        ("panelAlt", &colors.panel_alt),
        ("accent", &colors.accent),
        ("text", &colors.text),
        ("muted", &colors.muted),
        ("line", &colors.line),
    ] {
        parse_color(value).with_context(|| format!("colors.{label} 不是合法色值: {value}"))?;
    }
    for (label, value) in [
        ("accentAlt", &colors.accent_alt),
        ("secondary", &colors.secondary),
        ("highlight", &colors.highlight),
        ("error", &colors.error),
        ("aiWorking", &colors.ai_working),
        ("attention", &colors.attention),
        ("folder", &colors.folder),
        ("file", &colors.file),
        ("ai", &colors.ai),
        ("textSecondary", &colors.text_secondary),
        ("accentSubtle", &colors.accent_subtle),
        ("accentMuted", &colors.accent_muted),
        ("borderSubtle", &colors.border_subtle),
        ("borderStrong", &colors.border_strong),
    ] {
        if let Some(v) = value {
            parse_color(v).with_context(|| format!("colors.{label} 不是合法色值: {v}"))?;
        }
    }

    for (label, value) in [
        ("dimColor", &def.effects.dim_color),
        ("dimGradientBottom", &def.effects.dim_gradient_bottom),
        ("overlayScrim", &def.effects.overlay_scrim),
    ] {
        if let Some(v) = value {
            parse_color(v).with_context(|| format!("effects.{label} 不是合法色值: {v}"))?;
        }
    }
    for (label, value) in [
        ("surfaceRadius", &def.effects.surface_radius),
        ("surfaceBlur", &def.effects.surface_blur),
    ] {
        if let Some(v) = value {
            parse_px_length(v).with_context(|| format!("effects.{label} 不是合法像素值: {v}"))?;
        }
    }

    for (label, value) in [
        ("canvasBg", &def.chat.canvas_bg),
        ("userBubbleBg", &def.chat.user_bubble_bg),
        ("userBubbleBorder", &def.chat.user_bubble_border),
        ("userBubbleText", &def.chat.user_bubble_text),
        ("assistantSurfaceBg", &def.chat.assistant_surface_bg),
        ("assistantSurfaceBorder", &def.chat.assistant_surface_border),
        ("composerBg", &def.chat.composer_bg),
        ("composerBorder", &def.chat.composer_border),
        ("composerFocusBorder", &def.chat.composer_focus_border),
        ("composerGlow", &def.chat.composer_glow),
        ("codeBg", &def.chat.code_bg),
        ("codeHeaderBg", &def.chat.code_header_bg),
        ("codeBorder", &def.chat.code_border),
        ("inlineCodeBg", &def.chat.inline_code_bg),
        ("inlineCodeBorder", &def.chat.inline_code_border),
        ("cardBg", &def.chat.card_bg),
        ("cardBorder", &def.chat.card_border),
        ("popoverBg", &def.chat.popover_bg),
        ("questionBandBg", &def.chat.question_band_bg),
        ("questionCardBorder", &def.chat.question_card_border),
        ("link", &def.chat.link),
        ("selectionBg", &def.chat.selection_bg),
        ("searchMatchBg", &def.chat.search_match_bg),
        ("searchCurrentBg", &def.chat.search_current_bg),
        ("progressFill", &def.chat.progress_fill),
    ] {
        if let Some(v) = value {
            parse_color(v).with_context(|| format!("chat.{label} 不是合法色值: {v}"))?;
        }
    }

    for (label, value) in [
        ("keyword", &def.syntax.keyword),
        ("string", &def.syntax.string),
        ("number", &def.syntax.number),
        ("function", &def.syntax.function),
        ("type", &def.syntax.type_name),
        ("property", &def.syntax.property),
        ("tag", &def.syntax.tag),
        ("comment", &def.syntax.comment),
        ("operator", &def.syntax.operator),
    ] {
        if let Some(v) = value {
            parse_color(v).with_context(|| format!("syntax.{label} 不是合法色值: {v}"))?;
        }
    }

    for (label, value) in [
        ("addBg", &def.diff.add_bg),
        ("addText", &def.diff.add_text),
        ("delBg", &def.diff.del_bg),
        ("delText", &def.diff.del_text),
        ("modBg", &def.diff.mod_bg),
        ("modText", &def.diff.mod_text),
    ] {
        if let Some(v) = value {
            parse_color(v).with_context(|| format!("diff.{label} 不是合法色值: {v}"))?;
        }
    }

    // terminal.* 与 colors 同一把尺子：坏色值必须在应用之前拦掉，
    // 否则换主题会换到一半，剩下的终端停在旧配色上
    for index in 0..16 {
        if let Some(v) = def.terminal.ansi(index) {
            parse_color(v).with_context(|| format!("terminal 第 {index} 号色不是合法色值: {v}"))?;
        }
    }
    for (label, value) in [
        ("background", &def.terminal.background),
        ("foreground", &def.terminal.foreground),
        ("cursor", &def.terminal.cursor),
        ("cursorAccent", &def.terminal.cursor_accent),
        ("selectionBackground", &def.terminal.selection_background),
        ("selectionForeground", &def.terminal.selection_foreground),
    ] {
        if let Some(v) = value {
            parse_color(v).with_context(|| format!("terminal.{label} 不是合法色值: {v}"))?;
        }
    }

    if let Some(image) = def.image.as_deref() {
        if image.trim().is_empty() {
            def.image = None;
        } else if image.contains(['/', '\\']) || image.contains("..") {
            bail!("image 必须是包内文件名: {image}");
        }
    }
    Ok(def)
}

// ───────────────────────── 色值解析 ─────────────────────────

/// 解析 `#rgb` / `#rgba` / `#rrggbb` / `#rrggbbaa` / `rgb()` / `rgba()`。
///
/// 命名色（`red` / `steelblue`）**不支持** —— Web 侧靠 `CSS.supports` 白送，
/// 这里没有 CSS 引擎；主题包写命名色会在校验阶段就被拒，不会静默变成黑色。
pub fn parse_color(input: &str) -> Result<Rgba> {
    let s = input.trim();
    if let Some(hex) = s.strip_prefix('#') {
        let digits: Vec<u32> = hex
            .chars()
            .map(|c| c.to_digit(16).ok_or_else(|| anyhow!("非法十六进制: {s}")))
            .collect::<Result<_>>()?;
        let (r, g, b, a) = match digits.len() {
            3 | 4 => {
                let e = |i: usize| (digits[i] * 17) as f32 / 255.0;
                (
                    e(0),
                    e(1),
                    e(2),
                    if digits.len() == 4 { e(3) } else { 1.0 },
                )
            }
            6 | 8 => {
                let e = |i: usize| (digits[i] * 16 + digits[i + 1]) as f32 / 255.0;
                (
                    e(0),
                    e(2),
                    e(4),
                    if digits.len() == 8 { e(6) } else { 1.0 },
                )
            }
            _ => bail!("十六进制色值位数不对: {s}"),
        };
        return Ok(Rgba { r, g, b, a });
    }

    let lower = s.to_ascii_lowercase();
    let body = lower
        .strip_prefix("rgba(")
        .or_else(|| lower.strip_prefix("rgb("))
        .and_then(|rest| rest.strip_suffix(')'))
        .ok_or_else(|| anyhow!("无法解析色值: {s}"))?;
    let parts: Vec<&str> = body.split(',').map(str::trim).collect();
    if parts.len() < 3 || parts.len() > 4 {
        bail!("rgb() 分量个数不对: {s}");
    }
    let channel = |v: &str| -> Result<f32> {
        let n: f32 = v.parse().map_err(|_| anyhow!("非法分量 {v}"))?;
        Ok((n / 255.0).clamp(0.0, 1.0))
    };
    let a = match parts.get(3) {
        Some(v) => v.parse::<f32>().map_err(|_| anyhow!("非法 alpha {v}"))?.clamp(0.0, 1.0),
        None => 1.0,
    };
    Ok(Rgba {
        r: channel(parts[0])?,
        g: channel(parts[1])?,
        b: channel(parts[2])?,
        a,
    })
}

/// 解析非负像素长度（如 `"12px"` / `"12"` / `"6.5px"`）。
pub fn parse_px_length(input: &str) -> Result<f32> {
    let s = input.trim();
    let num = s
        .strip_suffix("px")
        .or_else(|| s.strip_suffix("PX"))
        .unwrap_or(s)
        .trim();
    let value: f32 = num.parse().map_err(|_| anyhow!("非法像素长度: {input}"))?;
    if !value.is_finite() || value < 0.0 {
        bail!("像素长度必须为非负有限数: {input}");
    }
    Ok(value)
}

/// 解析成 [`Hsla`]（解析失败时用 `fallback`）。
fn color_or(input: &str, fallback: Hsla) -> Hsla {
    parse_color(input).map(Into::into).unwrap_or(fallback)
}

/// 解析可选色值。
fn opt_color(input: &Option<String>) -> Option<Hsla> {
    input
        .as_deref()
        .and_then(|s| parse_color(s).ok().map(Into::into))
}

/// 纱罩层色值：若作者给了不透明色（`a >= 0.999`）则自动乘 `default_dim`，若自带透明度则原样使用。
fn resolve_dim_color(raw: &str, default_dim: f32) -> Option<Hsla> {
    let rgba = parse_color(raw).ok()?;
    let hsla: Hsla = rgba.into();
    if rgba.a >= 0.999 {
        Some(with_alpha(hsla, default_dim))
    } else {
        Some(hsla)
    }
}

/// 换一个 alpha（乘性，与前端 `withAlpha` 同语义）。
fn with_alpha(color: Hsla, alpha: f32) -> Hsla {
    Hsla {
        a: (color.a * alpha).clamp(0.0, 1.0),
        ..color
    }
}

/// 输出成 gpui 认的 `#rrggbbaa` 字符串。
fn to_hex(color: Hsla) -> String {
    let rgba = Rgba::from(color);
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!(
        "#{:02x}{:02x}{:02x}{:02x}",
        byte(rgba.r),
        byte(rgba.g),
        byte(rgba.b),
        byte(rgba.a)
    )
}

// ───────────────────────── 内置基线 ─────────────────────────

const DEFAULT_SURFACE_OPACITY: f32 = 0.72;
const DEFAULT_BACKGROUND_DIM: f32 = 0.35;
const DEFAULT_TERMINAL_OPACITY: f32 = 0.6;

/// 内置暗色终端配色（= 旧版 `src/utils/builtinThemes.ts` 的 `DARK_TERMINAL_THEME`）。
///
/// 主题包只给了 10 个语义色时，ANSI 16 色**照抄这份基线**而不是从语义色乱推 ——
/// 推出来的 16 色会毁掉 TUI 的可读性（红绿撞色、亮色暗于暗色）。
pub fn builtin_dark_terminal_theme() -> TerminalTheme {
    TerminalTheme {
        background: rgb8(0x0a, 0x09, 0x08),
        foreground: rgb8(0xd8, 0xd4, 0xcc),
        bright_foreground: rgb8(0xe5, 0xe0, 0xd8),
        dim_foreground: rgb8(0x8f, 0x8b, 0x84),
        cursor: rgb8(0xc8, 0x80, 0x5a),
        cursor_text: rgb8(0x0a, 0x09, 0x08),
        selection: with_alpha(rgb8(0xc8, 0x80, 0x5a), 0.19),
        ansi: [
            rgb8(0x2a, 0x28, 0x24),
            rgb8(0xd4, 0x60, 0x5a),
            rgb8(0x6b, 0xb8, 0x7a),
            rgb8(0xd4, 0xa8, 0x4a),
            rgb8(0x68, 0x96, 0xc8),
            rgb8(0xb0, 0x8c, 0xd4),
            rgb8(0x7d, 0xcf, 0xb8),
            rgb8(0xd8, 0xd4, 0xcc),
            rgb8(0x5c, 0x58, 0x50),
            rgb8(0xe0, 0x70, 0x60),
            rgb8(0x80, 0xd0, 0x90),
            rgb8(0xe0, 0xb8, 0x60),
            rgb8(0x80, 0xaa, 0xd8),
            rgb8(0xc0, 0xa0, 0xe0),
            rgb8(0x90, 0xe0, 0xc8),
            rgb8(0xe5, 0xe0, 0xd8),
        ],
    }
}

/// 内置亮色终端配色（= `LIGHT_TERMINAL_THEME`）。
pub fn builtin_light_terminal_theme() -> TerminalTheme {
    TerminalTheme {
        background: rgb8(0xfa, 0xfa, 0xfa),
        foreground: rgb8(0x1a, 0x1a, 0x1a),
        bright_foreground: rgb8(0x00, 0x00, 0x00),
        dim_foreground: rgb8(0x66, 0x66, 0x66),
        cursor: rgb8(0xb0, 0x68, 0x30),
        cursor_text: rgb8(0xfa, 0xfa, 0xfa),
        selection: with_alpha(rgb8(0xb0, 0x68, 0x30), 0.19),
        ansi: [
            rgb8(0x1a, 0x1a, 0x1a),
            rgb8(0xc0, 0x39, 0x2b),
            rgb8(0x2d, 0x8a, 0x46),
            rgb8(0xb0, 0x86, 0x20),
            rgb8(0x28, 0x60, 0xa0),
            rgb8(0x8a, 0x5c, 0xb8),
            rgb8(0x1a, 0x8a, 0x6a),
            rgb8(0x80, 0x80, 0x80),
            rgb8(0x66, 0x66, 0x66),
            rgb8(0xe0, 0x40, 0x30),
            rgb8(0x38, 0xa0, 0x58),
            rgb8(0xc8, 0x98, 0x30),
            rgb8(0x38, 0x70, 0xb8),
            rgb8(0xa0, 0x70, 0xd0),
            rgb8(0x28, 0xa0, 0x80),
            rgb8(0xa0, 0xa0, 0xa0),
        ],
    }
}

/// 按明暗取内置终端配色。
pub fn builtin_terminal_theme(appearance: Appearance) -> TerminalTheme {
    match appearance {
        Appearance::Dark => builtin_dark_terminal_theme(),
        Appearance::Light => builtin_light_terminal_theme(),
    }
}

// ───────────────────────── 映射 ─────────────────────────

/// 背景图氛围层的参数。渲染在 [`crate::background`]（`BackgroundArtElement`）——
/// cover 缩放、focus 百分比定位、纱罩（纯色或双色垂直渐变）与解码期静态轻模糊。
#[derive(Debug, Clone, PartialEq)]
pub struct BackgroundArt {
    /// 图片绝对路径。
    pub image: PathBuf,
    /// 焦点（0..1），图片焦点落在视口的哪个位置。
    pub focus: (f32, f32),
    /// 压在图上的顶部/整体纱罩色（已含 alpha）。
    pub dim: Hsla,
    /// 可选底部纱罩色；有值时自顶（`dim`）到底（`dim_bottom`）线性渐变。
    pub dim_bottom: Option<Hsla>,
    /// 背景图静态模糊半径（逻辑 px，0.0 = 原图清晰）。
    pub blur: f32,
}

/// 主题包扩展语义色（已解析为 `Hsla`，未声明项为 `None` → 宿主回落明暗基线或派生值）。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ExtraPaletteColors {
    pub error: Option<Hsla>,
    pub ai_working: Option<Hsla>,
    pub attention: Option<Hsla>,
    pub folder: Option<Hsla>,
    pub file: Option<Hsla>,
    pub ai: Option<Hsla>,
    pub text_secondary: Option<Hsla>,
    pub accent_subtle: Option<Hsla>,
    pub accent_muted: Option<Hsla>,
    pub border_subtle: Option<Hsla>,
    pub border_strong: Option<Hsla>,
}

/// 主题包表面几何与材质参数（已解析与钳位）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThemeSurfaceStyle {
    /// 通用面板/卡片基准圆角（px，来自 `effects.surfaceRadius`，钳位 0..24）。`None` = 默认几何。
    pub surface_radius: Option<f32>,
    /// 弹窗毛玻璃模糊半径（px，来自 `effects.surfaceBlur`，钳位 0..32；`Some(0.0)` = 关闭）。
    pub surface_blur: Option<f32>,
    /// 阴影强度倍率（0.0..1.8，默认 1.0）。
    pub shadow_strength: f32,
    /// 弹窗遮罩压暗色（默认 `None` → 宿主沿用 `black 50%`）。
    pub overlay_scrim: Option<Hsla>,
    /// 文档页不透明度（无背景图时恒为 1.0）。
    pub document_opacity: f32,
}

impl Default for ThemeSurfaceStyle {
    fn default() -> Self {
        Self {
            surface_radius: None,
            surface_blur: None,
            shadow_strength: 1.0,
            overlay_scrim: None,
            document_opacity: 1.0,
        }
    }
}

/// 解析完成的 GUI AI 会话主题覆盖。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ChatThemePack {
    pub accent_mode: ChatAccentMode,
    pub user_style: ChatUserStyle,
    pub canvas_bg: Option<Hsla>,
    pub canvas_opacity: Option<f32>,
    pub surface_opacity: Option<f32>,
    pub user_bubble_bg: Option<Hsla>,
    pub user_bubble_border: Option<Hsla>,
    pub user_bubble_text: Option<Hsla>,
    pub assistant_surface_bg: Option<Hsla>,
    pub assistant_surface_border: Option<Hsla>,
    pub composer_bg: Option<Hsla>,
    pub composer_border: Option<Hsla>,
    pub composer_focus_border: Option<Hsla>,
    pub composer_glow: Option<Hsla>,
    pub code_bg: Option<Hsla>,
    pub code_header_bg: Option<Hsla>,
    pub code_border: Option<Hsla>,
    pub inline_code_bg: Option<Hsla>,
    pub inline_code_border: Option<Hsla>,
    pub card_bg: Option<Hsla>,
    pub card_border: Option<Hsla>,
    pub popover_bg: Option<Hsla>,
    pub question_band_bg: Option<Hsla>,
    pub question_card_border: Option<Hsla>,
    pub link: Option<Hsla>,
    pub selection_bg: Option<Hsla>,
    pub search_match_bg: Option<Hsla>,
    pub search_current_bg: Option<Hsla>,
    pub progress_fill: Option<Hsla>,
    pub bubble_radius: Option<f32>,
    pub composer_radius: Option<f32>,
    pub code_radius: Option<f32>,
    pub card_radius: Option<f32>,
    pub control_radius: Option<f32>,
}

/// 解析完成的代码语法高亮 9 组语义色覆盖。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SyntaxThemePack {
    pub keyword: Option<Hsla>,
    pub string: Option<Hsla>,
    pub number: Option<Hsla>,
    pub function: Option<Hsla>,
    pub type_name: Option<Hsla>,
    pub property: Option<Hsla>,
    pub tag: Option<Hsla>,
    pub comment: Option<Hsla>,
    pub operator: Option<Hsla>,
}

/// 解析完成的 Diff 配色覆盖。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct DiffThemePack {
    pub add_bg: Option<Hsla>,
    pub add_text: Option<Hsla>,
    pub del_bg: Option<Hsla>,
    pub del_text: Option<Hsla>,
    pub mod_bg: Option<Hsla>,
    pub mod_text: Option<Hsla>,
}

/// 一次主题应用的产物。
#[derive(Debug, Clone)]
pub struct AppliedThemePack {
    /// 主题包身份 = **themes/ 下的目录名**（`config.custom_theme_id` 存的就是它）。
    ///
    /// 不是 theme.json 里的 `id` 字段：两者允许不一致（用户改过目录名），
    /// 一致性口径见 [`mt_theme_packs::ThemePackEntry::theme_id`]。目录未知时
    /// （单测直接喂 `def`）才退回 `def.id`。
    pub theme_id: String,
    pub name: String,
    pub appearance: Appearance,
    /// 主题包声明的语义色**原文**（`panel` / `panelAlt` / `muted` / `line` …）。
    ///
    /// `gpui_theme` 只承载 gpui-component 认得的那套键，而 mt-app 的壳配色表
    /// （`ui.rs` 里 `bg_surface` / `bg_elevated` / `text_muted` / `border_*` 那一串）
    /// 是 mini-term 自己的语义，两边不是一一对应。少了这份原文，宿主就得绕开
    /// [`switch_to_theme_pack`] 自己手拆四步（read → parse → resolve → install）
    /// 才拿得到 —— 所以直接带出来。
    ///
    /// 要 `Hsla` 用 [`Self::color`]。
    pub colors: ThemePackColors,
    /// 扩展语义色覆盖（`error` / `aiWorking` / `attention` / `folder` / `file` / `ai` 及派生槽）。
    pub extra_colors: ExtraPaletteColors,
    /// 表面圆角、阴影、毛玻璃、遮罩与文档不透明度参数。
    pub surface_style: ThemeSurfaceStyle,
    /// GUI AI 会话专属样式覆盖。
    pub chat: ChatThemePack,
    /// 代码语法高亮 9 色覆盖。
    pub syntax: SyntaxThemePack,
    /// Diff 配色覆盖。
    pub diff: DiffThemePack,
    /// 递给 [`crate::TerminalElement`] / `TerminalView` 的终端配色。
    pub terminal: TerminalTheme,
    /// 递给 gpui-component 主题层的配置。
    pub gpui_theme: ThemeConfig,
    /// 有背景图时的氛围层参数。
    pub background: Option<BackgroundArt>,
    /// 面板不透明度（背景图模式下 UI 表面要半透明才看得见图）。
    pub surface_opacity: f32,
}

/// [`AppliedThemePack::colors`] 里的一个语义槽位。
///
/// 命名与 theme.json 的键一致（camelCase → 这里的蛇形），与
/// `src/utils/themePackManager.ts` 往 CSS 变量里塞的那批是同一批。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ThemeSlot {
    /// 窗口底色 `--bg-base`
    Background,
    /// 面板底色 `--bg-surface`
    Panel,
    /// 次级面板 / 悬浮层 `--bg-elevated`
    PanelAlt,
    /// 强调色 `--accent`
    Accent,
    /// 主文本 `--text-primary`
    Text,
    /// 次要文本 `--text-muted`
    Muted,
    /// 分隔线 `--border-default`
    Line,
    /// 第二强调色（可选，未声明时回落 `Accent`）
    AccentAlt,
    /// 辅助色（可选，回落 `Accent`）
    Secondary,
    /// 高亮色（可选，回落 `Accent`）
    Highlight,
}

impl AppliedThemePack {
    /// 取某个语义色。可选槽位未声明时回落到 `accent`——与
    /// `themePackManager.ts` 写 CSS 变量时的回落一致（那边是
    /// `c.accentAlt ?? c.accent`）。
    ///
    /// 色值在 [`parse_theme_pack`] 阶段就校验过，这里不会失败。
    pub fn color(&self, slot: ThemeSlot) -> Hsla {
        let c = &self.colors;
        let fallback = || color_or(&c.accent, Hsla::default());
        let pick = |v: &Option<String>| v.as_ref().map(|s| color_or(s, fallback()));
        match slot {
            ThemeSlot::Background => color_or(&c.background, Hsla::default()),
            ThemeSlot::Panel => color_or(&c.panel, Hsla::default()),
            ThemeSlot::PanelAlt => color_or(&c.panel_alt, Hsla::default()),
            ThemeSlot::Accent => fallback(),
            ThemeSlot::Text => color_or(&c.text, Hsla::default()),
            ThemeSlot::Muted => color_or(&c.muted, Hsla::default()),
            ThemeSlot::Line => color_or(&c.line, Hsla::default()),
            ThemeSlot::AccentAlt => pick(&c.accent_alt).unwrap_or_else(fallback),
            ThemeSlot::Secondary => pick(&c.secondary).unwrap_or_else(fallback),
            ThemeSlot::Highlight => pick(&c.highlight).unwrap_or_else(fallback),
        }
    }
}

fn surface_opacity_of(effects: &ThemePackEffects) -> f32 {
    clamp01(effects.surface_opacity, DEFAULT_SURFACE_OPACITY)
}

fn terminal_opacity_of(effects: &ThemePackEffects) -> f32 {
    clamp01(effects.terminal_opacity, DEFAULT_TERMINAL_OPACITY)
}

fn clamp01(value: Option<f32>, fallback: f32) -> f32 {
    match value {
        Some(v) if (0.0..=1.0).contains(&v) => v,
        _ => fallback,
    }
}

/// theme.json → [`TerminalTheme`]。
///
/// `with_background` = 这个包带背景图且图找得到。带图时**丢掉作者写的
/// `terminal.background`**：一个照着内置主题抄全 24 个字段的皮肤（声明里写的就是
/// 「完整/部分 xterm 24 字段」，抄全是自然做法）会把氛围图整块盖死，而且毫无提示。
pub fn to_terminal_theme(def: &ThemePackDef, with_background: bool) -> TerminalTheme {
    let base = builtin_terminal_theme(def.appearance);
    let c = &def.colors;
    let background = color_or(&c.background, base.background);
    let text = color_or(&c.text, base.foreground);
    let accent = color_or(&c.accent, base.cursor);
    let muted = color_or(&c.muted, base.dim_foreground);

    let mut theme = TerminalTheme {
        // 带背景图时终端自身背景透明，着色交给氛围层
        background: if with_background {
            with_alpha(background, terminal_opacity_of(&def.effects))
        } else {
            background
        },
        foreground: text,
        // 主题包没有「bold 默认前景」这一项：用作者给的 brightWhite，
        // 没有就退回文本色（不自己提亮 —— 提亮量没有任何依据）
        bright_foreground: def
            .terminal
            .bright_white
            .as_deref()
            .map(|v| color_or(v, text))
            .unwrap_or(text),
        dim_foreground: muted,
        cursor: accent,
        cursor_text: background,
        selection: with_alpha(accent, 0.22),
        ansi: base.ansi,
    };

    for index in 0..16 {
        if let Some(v) = def.terminal.ansi(index) {
            theme.ansi[index] = color_or(v, theme.ansi[index]);
        }
    }
    // 作者显式写的几个字段最后覆盖（与前端 `...overrides` 的展开顺序一致）
    if let Some(v) = &def.terminal.foreground {
        theme.foreground = color_or(v, theme.foreground);
    }
    if let Some(v) = &def.terminal.cursor {
        theme.cursor = color_or(v, theme.cursor);
    }
    if let Some(v) = &def.terminal.cursor_accent {
        theme.cursor_text = color_or(v, theme.cursor_text);
    }
    if let Some(v) = &def.terminal.selection_background {
        theme.selection = color_or(v, theme.selection);
    }
    if !with_background && let Some(v) = &def.terminal.background {
        theme.background = color_or(v, theme.background);
    }
    theme
}

/// 装进 gpui-component 主题层的一组语义色 —— **内置调色板与外置主题包共用的输入**。
///
/// 十个字段与 theme.json 的十个语义色一一对应（前七必填、后三可选）。两条来源：
///
/// - **外置主题包**：[`to_gpui_theme_config`] 把 `colors` 原文解析出来填；
/// - **内置明暗**：mt-app 拿 `ui::Palette`（逐值抄 `styles.css` 的那份表，也是
///   壳自绘面板的唯一来源）改名填进来，经 [`switch_to_builtin`] 装配。
///
/// 两条路最终都落到 [`build_theme_config`] 那一份映射上 —— 这是「上游组件
/// （Dialog 外壳 / Input / Scrollbar / PopupMenu / TextView …）与壳自绘面板同色」
/// 的唯一保证。此前内置主题走的是 `ThemeRegistry` 的出厂**中性灰**，于是暖棕系
/// 的面板里套一个灰底弹窗，同框可见（`modal.rs` 的确认框最扎眼）。
///
/// ⚠️ 这是**单向下发**：壳的 `ui::Palette` 不读 `cx.theme()`。两套是不同语义
/// （壳有 `bg_overlay` / `border_strong` / diff 四色，组件库有 120+ 个 token），
/// 反向打通会失控。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThemeTokens {
    /// 窗口底色（壳的 `bg_base`）。
    pub background: Hsla,
    /// 面板底色（壳的 `bg_surface`）。
    pub panel: Hsla,
    /// 次级面板 / 浮层底色（壳的 `bg_elevated`）。
    pub panel_alt: Hsla,
    /// 强调色（壳的 `accent`）。
    pub accent: Hsla,
    /// 主文本（壳的 `text_primary`）。
    pub text: Hsla,
    /// 次要文本（壳的 `text_muted`）。
    pub muted: Hsla,
    /// 分隔线（壳的 `border_default`）。
    pub line: Hsla,
    /// 第二强调色 → `warning.*`。`None` = 不覆盖，保留组件库基线。
    pub accent_alt: Option<Hsla>,
    /// 辅助色 → `info.*`。
    pub secondary: Option<Hsla>,
    /// 高亮色 → `success.*`。
    pub highlight: Option<Hsla>,
}

/// theme.json → gpui-component 的 [`ThemeConfig`]。
///
/// 只负责「十个语义色的取值与回落」，映射本体在 [`build_theme_config`]。
pub fn to_gpui_theme_config(def: &ThemePackDef, with_background: bool) -> ThemeConfig {
    let c = &def.colors;
    let fallback = if def.appearance.is_dark() {
        builtin_dark_terminal_theme()
    } else {
        builtin_light_terminal_theme()
    };
    let background = color_or(&c.background, fallback.background);
    let panel = color_or(&c.panel, background);
    let panel_alt = color_or(&c.panel_alt, panel);
    let accent = color_or(&c.accent, fallback.cursor);
    let text = color_or(&c.text, fallback.foreground);
    let muted = color_or(&c.muted, fallback.dim_foreground);
    let line = color_or(&c.line, muted);
    let optional = |v: &Option<String>| v.as_deref().map(|s| color_or(s, accent));

    // 背景图模式下面板半透明，图才透得出来；浮层（popover / overlay）保持不透明 ——
    // 弹窗叠在任意内容上，半透明是拿可读性换观感
    let surface_alpha = if with_background {
        surface_opacity_of(&def.effects)
    } else {
        1.0
    };
    build_theme_config(
        &def.name,
        def.appearance,
        &ThemeTokens {
            background,
            panel,
            panel_alt,
            accent,
            text,
            muted,
            line,
            accent_alt: optional(&c.accent_alt),
            secondary: optional(&c.secondary),
            highlight: optional(&c.highlight),
        },
        surface_alpha,
    )
}

/// 组件库滚动条滑块的不透明度(正文色 × 它,静息 / 悬停与拖动)。
///
/// 取**正文色**而不是分隔线色:分隔线在内置主题里是 8% ~ 10% 的白 / 黑,拿来画滑块与
/// 轨道只差 1.2:1,常显的滑块几乎看不出来;正文色对面板底的反差是每套皮肤自己保证的。
const SCROLLBAR_THUMB_ALPHA: f32 = 0.40;
const SCROLLBAR_THUMB_HOVER_ALPHA: f32 = 0.60;

/// 一组语义色 → gpui-component 的 [`ThemeConfig`]（**那份 82 条 token 的映射**）。
///
/// `surface_alpha` 是面板不透明度：带背景图的皮肤 < 1（图要透上来），
/// 外置纯色皮肤与内置明暗都是 1.0。
///
/// 用 JSON 中转而不是直接填 `ThemeConfigColors` 的字段：那个结构有 120+ 个字段、
/// 字段名与 JSON 键名各一套，gpui-component 升个版就可能改。走 JSON 键名等于
/// 用它对外承诺的 schema，**没写到的键一律 `None`**，由
/// `Theme::apply_config` 回落到内置 dark/light 基线 —— 我们只覆盖十个语义色
/// 说得清归宿的那些，其余保持组件库自己的搭配。
pub fn build_theme_config(
    name: &str,
    appearance: Appearance,
    tokens: &ThemeTokens,
    surface_alpha: f32,
) -> ThemeConfig {
    let ThemeTokens {
        background,
        panel,
        panel_alt,
        accent,
        text,
        muted,
        line,
        accent_alt,
        secondary,
        highlight,
    } = *tokens;
    let panel_surface = with_alpha(panel, surface_alpha);
    let panel_alt_surface = with_alpha(panel_alt, surface_alpha);

    let mut map = serde_json::Map::new();
    let mut put = |key: &str, color: Hsla| {
        map.insert(key.to_string(), serde_json::Value::String(to_hex(color)));
    };

    put("background", background);
    put("foreground", text);
    put("border", line);
    put("input.border", line);
    put("window.border", line);
    put("ring", accent);
    put("caret", accent);
    put("link", accent);
    put("link.hover", accent);
    put("link.active", accent);
    put("selection.background", with_alpha(accent, 0.22));
    put("drag.border", accent);
    put("drop_target.background", with_alpha(accent, 0.18));

    put("muted.background", panel_alt_surface);
    put("muted.foreground", muted);
    put("accent.background", panel_alt_surface);
    put("accent.foreground", text);

    put("primary.background", accent);
    put("primary.foreground", background);
    put("primary.hover.background", with_alpha(accent, 0.85));
    put("primary.active.background", with_alpha(accent, 0.7));

    put("secondary.background", panel_surface);
    put("secondary.foreground", text);
    put("secondary.hover.background", panel_alt_surface);
    put("secondary.active.background", panel_alt_surface);

    put("popover.background", panel_alt);
    put("popover.foreground", text);
    put("overlay", with_alpha(background, 0.55));

    put("list.background", panel_surface);
    put("list.hover.background", with_alpha(accent, 0.12));
    put("list.active.background", with_alpha(accent, 0.2));
    put("list.active.border", accent);
    put("list.head.background", panel_alt_surface);

    put("table.background", panel_surface);
    put("table.head.background", panel_alt_surface);
    put("table.head.foreground", muted);
    put("table.hover.background", with_alpha(accent, 0.12));
    put("table.active.background", with_alpha(accent, 0.2));
    put("table.active.border", accent);
    put("table.row.border", line);

    put("sidebar.background", panel_surface);
    put("sidebar.foreground", text);
    put("sidebar.border", line);
    put("sidebar.accent.background", with_alpha(accent, 0.16));
    put("sidebar.accent.foreground", text);
    put("sidebar.primary.background", accent);
    put("sidebar.primary.foreground", background);

    put("title_bar.background", panel_surface);
    put("title_bar.border", line);
    put("tab_bar.background", panel_alt_surface);
    put("tab_bar.segmented.background", panel_alt_surface);
    put("tab.background", panel_alt_surface);
    put("tab.foreground", muted);
    put("tab.active.background", panel_surface);
    put("tab.active.foreground", text);

    put("group_box.background", panel_surface);
    put("group_box.foreground", text);
    put("group_box.title.foreground", text);
    put("progress.bar.background", accent);
    put("slider.background", panel_alt_surface);
    put("slider.thumb.background", accent);
    put("switch.background", panel_alt_surface);
    put("switch.thumb.background", background);
    put("skeleton.background", panel_alt_surface);
    put("scrollbar.background", panel_alt_surface);
    put(
        "scrollbar.thumb.background",
        with_alpha(text, SCROLLBAR_THUMB_ALPHA),
    );
    put(
        "scrollbar.thumb.hover.background",
        with_alpha(text, SCROLLBAR_THUMB_HOVER_ALPHA),
    );
    put("accordion.background", panel_surface);
    put("accordion.hover.background", panel_alt_surface);
    put("tiles.background", background);

    // 三个可选语义色的近似归宿，与前端 buildTokenMap 一一对应
    if let Some(warning) = accent_alt {
        put("warning.background", warning);
        put("warning.hover.background", with_alpha(warning, 0.85));
        put("warning.active.background", with_alpha(warning, 0.7));
        put("warning.foreground", background);
    }
    if let Some(info) = secondary {
        put("info.background", info);
        put("info.hover.background", with_alpha(info, 0.85));
        put("info.active.background", with_alpha(info, 0.7));
        put("info.foreground", background);
    }
    if let Some(success) = highlight {
        put("success.background", success);
        put("success.hover.background", with_alpha(success, 0.85));
        put("success.active.background", with_alpha(success, 0.7));
        put("success.foreground", background);
    }

    let value = serde_json::json!({
        "name": name,
        "mode": if appearance.is_dark() { "dark" } else { "light" },
        "colors": serde_json::Value::Object(map),
    });
    // 这里的 unwrap 有 schema 保证：值全是我们自己塞的字符串。
    // 真炸了说明 gpui-component 换了 schema，属于必须立刻发现的编译期级事故。
    serde_json::from_value(value).expect("主题桥生成的 ThemeConfig 必须能被 gpui-component 解析")
}

/// theme.json + 包目录 → 完整的应用产物（不改任何全局状态，可单测）。
pub fn resolve_theme_pack(def: &ThemePackDef, dir: Option<&Path>) -> AppliedThemePack {
    let default_dim = clamp01(def.effects.background_dim, DEFAULT_BACKGROUND_DIM);
    let background = def.image.as_deref().zip(dir).and_then(|(image, dir)| {
        let path = dir.join(image);
        // 图不在盘上就当没有背景图：否则终端被透明化、氛围层却是空的
        if !path.is_file() {
            tracing::warn!(
                "[mt-ui] 主题包 {} 声明了背景图 {image}，但文件不存在，按无背景图处理",
                def.id
            );
            return None;
        }
        let base = color_or(&def.colors.background, Hsla::default());
        let dim = def
            .effects
            .dim_color
            .as_deref()
            .and_then(|s| resolve_dim_color(s, default_dim))
            .unwrap_or_else(|| with_alpha(base, default_dim));
        let dim_bottom = def
            .effects
            .dim_gradient_bottom
            .as_deref()
            .and_then(|s| resolve_dim_color(s, default_dim));
        let blur = def
            .effects
            .background_blur
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(0.0, 24.0))
            .unwrap_or(0.0);
        Some(BackgroundArt {
            image: path,
            focus: (
                def.art.focus_x.unwrap_or(0.5).clamp(0.0, 1.0),
                def.art.focus_y.unwrap_or(0.5).clamp(0.0, 1.0),
            ),
            dim,
            dim_bottom,
            blur,
        })
    });
    let with_background = background.is_some();
    let surface_opacity = if with_background {
        surface_opacity_of(&def.effects)
    } else {
        1.0
    };
    let document_opacity = if with_background {
        clamp01(def.effects.document_opacity, surface_opacity)
    } else {
        1.0
    };

    let c = &def.colors;
    let extra_colors = ExtraPaletteColors {
        error: opt_color(&c.error),
        ai_working: opt_color(&c.ai_working),
        attention: opt_color(&c.attention),
        folder: opt_color(&c.folder),
        file: opt_color(&c.file),
        ai: opt_color(&c.ai),
        text_secondary: opt_color(&c.text_secondary),
        accent_subtle: opt_color(&c.accent_subtle),
        accent_muted: opt_color(&c.accent_muted),
        border_subtle: opt_color(&c.border_subtle),
        border_strong: opt_color(&c.border_strong),
    };

    let surface_style = ThemeSurfaceStyle {
        surface_radius: def
            .effects
            .surface_radius
            .as_deref()
            .and_then(|s| parse_px_length(s).ok())
            .map(|v| v.clamp(0.0, 24.0)),
        surface_blur: def
            .effects
            .surface_blur
            .as_deref()
            .and_then(|s| parse_px_length(s).ok())
            .map(|v| v.clamp(0.0, 32.0)),
        shadow_strength: def
            .effects
            .shadow_strength
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(0.0, 1.8))
            .unwrap_or(1.0),
        overlay_scrim: opt_color(&def.effects.overlay_scrim),
        document_opacity,
    };

    let clamp_radius = |v: Option<f32>| v.filter(|x| x.is_finite()).map(|x| x.clamp(0.0, 28.0));
    let ch = &def.chat;
    let chat = ChatThemePack {
        accent_mode: ch.accent_mode.unwrap_or_default(),
        user_style: ch.user_style.unwrap_or_default(),
        canvas_bg: opt_color(&ch.canvas_bg),
        canvas_opacity: ch
            .canvas_opacity
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(0.0, 1.0)),
        surface_opacity: ch
            .surface_opacity
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(0.55, 1.0)),
        user_bubble_bg: opt_color(&ch.user_bubble_bg),
        user_bubble_border: opt_color(&ch.user_bubble_border),
        user_bubble_text: opt_color(&ch.user_bubble_text),
        assistant_surface_bg: opt_color(&ch.assistant_surface_bg),
        assistant_surface_border: opt_color(&ch.assistant_surface_border),
        composer_bg: opt_color(&ch.composer_bg),
        composer_border: opt_color(&ch.composer_border),
        composer_focus_border: opt_color(&ch.composer_focus_border),
        composer_glow: opt_color(&ch.composer_glow),
        code_bg: opt_color(&ch.code_bg),
        code_header_bg: opt_color(&ch.code_header_bg),
        code_border: opt_color(&ch.code_border),
        inline_code_bg: opt_color(&ch.inline_code_bg),
        inline_code_border: opt_color(&ch.inline_code_border),
        card_bg: opt_color(&ch.card_bg),
        card_border: opt_color(&ch.card_border),
        popover_bg: opt_color(&ch.popover_bg),
        question_band_bg: opt_color(&ch.question_band_bg),
        question_card_border: opt_color(&ch.question_card_border),
        link: opt_color(&ch.link),
        selection_bg: opt_color(&ch.selection_bg),
        search_match_bg: opt_color(&ch.search_match_bg),
        search_current_bg: opt_color(&ch.search_current_bg),
        progress_fill: opt_color(&ch.progress_fill),
        bubble_radius: clamp_radius(ch.bubble_radius),
        composer_radius: clamp_radius(ch.composer_radius),
        code_radius: clamp_radius(ch.code_radius),
        card_radius: clamp_radius(ch.card_radius),
        control_radius: clamp_radius(ch.control_radius),
    };

    let syn = &def.syntax;
    let syntax = SyntaxThemePack {
        keyword: opt_color(&syn.keyword),
        string: opt_color(&syn.string),
        number: opt_color(&syn.number),
        function: opt_color(&syn.function),
        type_name: opt_color(&syn.type_name),
        property: opt_color(&syn.property),
        tag: opt_color(&syn.tag),
        comment: opt_color(&syn.comment),
        operator: opt_color(&syn.operator),
    };

    let df = &def.diff;
    let diff = DiffThemePack {
        add_bg: opt_color(&df.add_bg),
        add_text: opt_color(&df.add_text),
        del_bg: opt_color(&df.del_bg),
        del_text: opt_color(&df.del_text),
        mod_bg: opt_color(&df.mod_bg),
        mod_text: opt_color(&df.mod_text),
    };

    AppliedThemePack {
        // 身份取目录名（`themes/<theme_id>/`），theme.json 的 `id` 只是包作者
        // 自己写的展示值 —— 两者不一致时按目录名走，与 `packs.read()` 同一把尺子
        theme_id: dir
            .and_then(|d| d.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| def.id.clone()),
        name: def.name.clone(),
        appearance: def.appearance,
        colors: def.colors.clone(),
        extra_colors,
        surface_style,
        chat,
        syntax,
        diff,
        terminal: to_terminal_theme(def, with_background),
        gpui_theme: to_gpui_theme_config(def, with_background),
        background,
        surface_opacity,
    }
}

// ───────────────────────── 运行时切换 ─────────────────────────

/// 把一份 [`AppliedThemePack`] 装进 gpui-component 的全局主题并刷新窗口。
///
/// 明暗跟着皮肤的 `appearance` 走，不跟随系统 —— 与旧版一致（皮肤的明暗由作者
/// 定死，切明暗 = 退出皮肤回内置）。
pub fn install_gpui_theme(applied: &AppliedThemePack, window: Option<&mut Window>, cx: &mut App) {
    install_theme_config(applied.appearance, applied.gpui_theme.clone(), window, cx);
}

/// 把一份 [`ThemeConfig`] 装进全局主题对应明暗的那一槽并切过去。
///
/// `Theme::dark_theme` / `light_theme` 就是「这个明暗态长什么样」的唯一来源，
/// `Theme::change` 每次都从它 `apply_config` 重算整套 colors —— 所以**先写槽、
/// 再 change**，顺序反了这一帧还是旧配色。只写当前明暗那一槽：另一槽的值要等
/// 用户真切过去时由 mt-app 再装一次（皮肤与内置都是一次只算一套）。
fn install_theme_config(
    appearance: Appearance,
    config: ThemeConfig,
    window: Option<&mut Window>,
    cx: &mut App,
) {
    let mode = appearance.theme_mode();
    // Theme 全局可能还没初始化（gpui_component::init 之前）：先建一个再改
    if !cx.has_global::<Theme>() {
        Theme::change(mode, None, cx);
    }
    let config = Rc::new(config);
    {
        let theme = Theme::global_mut(cx);
        if mode.is_dark() {
            theme.dark_theme = config;
        } else {
            theme.light_theme = config;
        }
    }
    Theme::change(mode, window, cx);
}

/// **「按主题包 id 切换」的入口**（mt-app 接线点）。
///
/// ```ignore
/// let packs = mt_theme_packs::ThemePacks::at(mt_config::themes_dir()?); // 目录口径归宿主
/// let applied = mt_ui::theme_bridge::switch_to_theme_pack(&packs, "dracula", Some(window), cx)?;
/// store.set_terminal_theme(applied.terminal.clone(), cx); // 逐 pane 下发
/// ```
///
/// 只做「读包 → 校验 → 应用」。**不写 config.json**：持久化归 mt-app
/// （它才知道要不要连带改 `theme` 字段）。
pub fn switch_to_theme_pack(
    packs: &mt_theme_packs::ThemePacks,
    theme_id: &str,
    window: Option<&mut Window>,
    cx: &mut App,
) -> Result<AppliedThemePack> {
    let data = packs.read(theme_id)?;
    let def = parse_theme_pack(theme_id, &data.theme_json)?;
    let applied = resolve_theme_pack(&def, Some(&data.dir));
    install_gpui_theme(&applied, window, cx);
    Ok(applied)
}

/// 退出皮肤，回内置明暗态。返回该明暗的内置终端配色。
///
/// `tokens` 是**内置调色板**（mt-app 的 `ui::Palette`，逐值抄 `styles.css`）改名
/// 来的十个语义色 —— mt-ui 不依赖 mt-app，所以由宿主传进来，内置配色的唯一来源
/// 仍然只有 `ui.rs` 那一份。走的是与外置皮肤同一份 [`build_theme_config`]，于是
/// 内置主题下 Dialog 外壳 / Input / Scrollbar / PopupMenu 这些上游组件也跟着壳
/// 的暖棕系走，不再是 `ThemeRegistry` 的出厂中性灰。
///
/// # 两步不能合并
///
/// 1. ⚠️ **不能只调 `Theme::change`**。[`install_gpui_theme`] 是把皮肤的
///    `ThemeConfig` **持久写进** `Theme::dark_theme` / `light_theme` 的
///    —— 那两个字段就是「这个明暗态长什么样」的唯一来源。只切 mode 的话
///    全局主题仍然指着皮肤那份配置，面板/按钮/浮层会原地停在皮肤配色上，
///    用户会看到「退出皮肤了但界面没变」。所以必须先把两份配置从
///    `ThemeRegistry` 的内置基线恢复回去（[`restore_builtin_gpui_theme`]）。
/// 2. 恢复完**再叠内置映射**。顺序反过来的话，恢复基线会把刚装好的内置配色
///    重新抹成中性灰；而少了第 1 步，皮肤在**另一个**明暗槽里的残留会留着
///    （内置映射只写当前明暗那一槽）。
pub fn switch_to_builtin(
    appearance: Appearance,
    tokens: &ThemeTokens,
    window: Option<&mut Window>,
    cx: &mut App,
) -> TerminalTheme {
    restore_builtin_gpui_theme(cx);
    let config = build_theme_config(builtin_theme_name(appearance), appearance, tokens, 1.0);
    install_theme_config(appearance, config, window, cx);
    builtin_terminal_theme(appearance)
}

/// 内置主题在 `ThemeConfig::name` 里的展示名（只用于标识，没有查表语义）。
fn builtin_theme_name(appearance: Appearance) -> &'static str {
    match appearance {
        Appearance::Dark => "mini-term Dark",
        Appearance::Light => "mini-term Light",
    }
}

/// 把 gpui-component 全局主题的明暗两份配置恢复成 `ThemeRegistry` 的出厂基线。
///
/// 只是**擦掉皮肤残留**的一步，不是终态：[`switch_to_builtin`] 擦完还要叠上
/// 内置调色板那份映射，否则界面会停在组件库的出厂中性灰上。
///
/// 单独暴露是给「只想撤掉皮肤、暂时不切明暗」的宿主用（比如主题包读取失败
/// 要回退时）。调完记得 `Theme::change(mode, window, cx)` 让窗口重绘。
pub fn restore_builtin_gpui_theme(cx: &mut App) {
    if !cx.has_global::<Theme>() {
        // 还没 init 过：没有被污染的字段，也就没什么好恢复的
        return;
    }
    let (light, dark) = {
        let registry = ThemeRegistry::global(cx);
        (
            registry.default_light_theme().clone(),
            registry.default_dark_theme().clone(),
        )
    };
    let theme = Theme::global_mut(cx);
    theme.light_theme = light;
    theme.dark_theme = dark;
}

/// 皮肤列表里的一项：**目录名（身份）+ 解析好的定义 + 包目录**。
///
/// 对应原版 `ThemePackMeta`（`themePackManager.ts:75-81`）的三个字段，
/// 一字不差地包括那条注释：`themeId` 是「themes/ 下目录名（read_theme_pack
/// 用它定位）」。此前这里只返回 `(def, dir)` 把目录名丢了，调用方只好拿
/// `def.id` 当身份 —— 目录名与 `id` 不一致的包（`themes/ember-new/` 里写着
/// `"id": "ember-dusk"`）于是列得出来、一点「应用」就 `read("ember-dusk")`
/// 找不到目录，报「皮肤应用失败」。
pub struct ThemePackListing {
    /// themes/ 下的目录名。应用 / 删除 / 读资源全用它。
    pub theme_id: String,
    /// theme.json 解析校验后的定义（`def.id` 只用于展示与告警）。
    pub def: ThemePackDef,
    /// 包目录绝对路径（缩略图、背景图拼路径用）。
    pub dir: PathBuf,
}

/// 扫一遍 themes/ 目录，返回能用的包（坏包跳过并打日志，不阻塞列表）。
///
/// 设置页的皮肤列表用这个：一个坏包不该让整张列表打不开。
pub fn list_theme_packs(packs: &mt_theme_packs::ThemePacks) -> Result<Vec<ThemePackListing>> {
    let mut out = Vec::new();
    for entry in packs.list()? {
        match parse_theme_pack(&entry.theme_id, &entry.theme_json) {
            Ok(def) => out.push(ThemePackListing {
                theme_id: entry.theme_id,
                def,
                dir: entry.dir,
            }),
            Err(e) => tracing::warn!("[mt-ui] 主题包 {} 无效，已跳过: {e:#}", entry.theme_id),
        }
    }
    Ok(out)
}

// 背景图渲染已落在 [`crate::background`]：
//   - `fit_bounds` 按 cover/contain 算 bounds（取较大/较小缩放系数，
//     再按 focus 平移 `(container - scaled) * focus`）；
//   - `BackgroundArtElement` 画图 + 盖一层 `fill(bounds, art.dim)` 的纱罩；
//   - 终端侧不用改一行：「默认背景不发 quad」+ 本模块给的半透明 `background`。
// 仍要留神的是 overdraw：窗口级铺一张之后**不要**再给每个终端铺一张
// （两层纱罩会把 dim 平方），`docs/gpui-migration.md` 第 5 节的坑位表里点了这条。

#[cfg(test)]
mod tests {
    use super::*;

    /// 用 mt-theme-packs 的示例主题包生成函数造数据 —— 文档模板与这里共用同一份文件，
    /// 模板改了这个测试立刻会知道。
    fn example_pack() -> (ThemePackDef, PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "mt-ui-theme-bridge-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let packs = mt_theme_packs::ThemePacks::at(root.join("themes"));
        let id = packs.create_example().unwrap();
        let data = packs.read(&id).unwrap();
        let def = parse_theme_pack(&id, &data.theme_json).unwrap();
        let dir = data.dir.clone();
        // 目录留到测试结束由调用方删；这里先把定义与目录交出去
        (def, dir)
    }

    #[test]
    fn 示例主题包能解析并映射() {
        let (def, dir) = example_pack();
        assert_eq!(def.id, "example");
        assert_eq!(def.appearance, Appearance::Dark);
        assert!(def.image.is_none(), "示例包不带背景图");

        let applied = resolve_theme_pack(&def, Some(&dir));
        assert!(applied.background.is_none());
        assert_eq!(applied.surface_opacity, 1.0);

        // theme.json 里 background=#0f1115 / text=#e6e9ef / accent=#6aa9ff
        assert_eq!(to_hex(applied.terminal.background), "#0f1115ff");
        assert_eq!(to_hex(applied.terminal.foreground), "#e6e9efff");
        assert_eq!(to_hex(applied.terminal.cursor), "#6aa9ffff");
        // 光标块下的字用背景色反白
        assert_eq!(to_hex(applied.terminal.cursor_text), "#0f1115ff");
        // 示例包写全了 16 色，ANSI 必须来自包而不是内置基线
        assert_eq!(to_hex(applied.terminal.ansi[1]), "#e06c75ff"); // red
        assert_eq!(to_hex(applied.terminal.ansi[15]), "#f5f7faff"); // brightWhite
        // brightWhite 同时是 bold 默认前景的来源
        assert_eq!(to_hex(applied.terminal.bright_foreground), "#f5f7faff");
        // dim 前景取 muted
        assert_eq!(to_hex(applied.terminal.dim_foreground), "#8b93a4ff");

        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap());
    }

    /// 仓库 `theme/` 下分发的成品皮肤要经得起**语义**校验。mt-theme-packs 那侧只管
    /// 文件层（能不能导入、manifest 对不对）；色值合不合法、`image` 是不是包内
    /// 文件名、背景图最终能不能真解析成氛围层，只有走完这条路才知道。
    #[test]
    fn 仓库分发的成品皮肤能解析出氛围层() {
        let shipped = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../theme");
        let mut count = 0;
        for entry in std::fs::read_dir(&shipped).unwrap().flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue; // theme/README.md 这类说明文件不是皮肤
            }
            let id = entry.file_name().to_string_lossy().into_owned();
            let json = std::fs::read_to_string(dir.join("theme.json"))
                .unwrap_or_else(|e| panic!("{id}/theme.json 读不到: {e}"));
            let def =
                parse_theme_pack(&id, &json).unwrap_or_else(|e| panic!("{id} 校验不过: {e:#}"));

            let applied = resolve_theme_pack(&def, Some(&dir));
            assert_eq!(applied.theme_id, id, "身份取目录名");
            if def.image.is_some() {
                // 图在盘上才有氛围层。拿不到就是 resolve 按「无背景图」降级了 ——
                // 而这类皮肤的 effects 是照着有图配的，降级后终端只剩一片纯色底
                assert!(applied.background.is_some(), "{id} 的背景图没解析出来");
                assert!(applied.surface_opacity < 1.0, "{id} 带图却没开面板透明");
            }
            count += 1;
        }
        assert!(count > 0, "theme/ 下一个成品皮肤都没有 —— 路径写错了？");
    }

    /// `Option<SharedString>` 取 `&str`（`as_deref` 给的是 `&ArcCow<str>`，比不了）
    fn slot(value: &Option<gpui::SharedString>) -> Option<&str> {
        value.as_ref().map(|s| s.as_ref())
    }

    #[test]
    fn 示例主题包映射进_gpui_主题层() {
        let (def, dir) = example_pack();
        let config = to_gpui_theme_config(&def, false);
        assert_eq!(config.name.as_ref(), def.name.as_str());
        assert_eq!(config.mode, ThemeMode::Dark);
        assert_eq!(slot(&config.colors.background), Some("#0f1115ff"));
        assert_eq!(slot(&config.colors.foreground), Some("#e6e9efff"));
        assert_eq!(slot(&config.colors.border), Some("#2a3140ff"));
        // primary = accent，前景用背景色（按钮上的字）
        assert_eq!(slot(&config.colors.primary), Some("#6aa9ffff"));
        assert_eq!(slot(&config.colors.primary_foreground), Some("#0f1115ff"));
        // 可选语义色的近似归宿
        assert_eq!(slot(&config.colors.warning), Some("#f0b429ff")); // accentAlt
        assert_eq!(slot(&config.colors.info), Some("#7dd3c0ff")); // secondary
        assert_eq!(slot(&config.colors.success), Some("#7bd88fff")); // highlight
        // 没写到的键保持 None，由 gpui-component 回落内置暗色基线
        assert!(config.colors.danger.is_none());

        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap());
    }

    /// 内置调色板走的就是这条路（mt-app 的 `theme::builtin_tokens` 把
    /// `ui::Palette` 改名成这十个语义色再喂进来），所以关键键位必须逐条钉住：
    /// 少一条就是一处上游组件与自绘面板不同色。
    ///
    /// 这里用的正是内置暗色那几个值（`ui.rs` 的 `Palette::dark()`），
    /// mt-app 侧另有一条「改名表没写反」的对账测试。
    #[test]
    fn 语义色经_token_映射落到关键键位() {
        let tokens = ThemeTokens {
            background: rgb8(0x08, 0x07, 0x06),
            panel: rgb8(0x12, 0x11, 0x10),
            panel_alt: rgb8(0x1c, 0x1a, 0x18),
            accent: rgb8(0xc8, 0x80, 0x5a),
            text: rgb8(0xf0, 0xec, 0xe6),
            muted: rgb8(0x6a, 0x62, 0x58),
            line: with_alpha(rgb8(0xff, 0xff, 0xff), 0.08),
            accent_alt: Some(rgb8(0xd4, 0xa8, 0x4a)),
            secondary: Some(rgb8(0x6a, 0x9f, 0xd4)),
            highlight: Some(rgb8(0x6b, 0xb8, 0x7a)),
        };
        let config = build_theme_config("mini-term Dark", Appearance::Dark, &tokens, 1.0);

        assert_eq!(config.name.as_ref(), "mini-term Dark");
        assert_eq!(config.mode, ThemeMode::Dark);
        // 窗口底 / 主文本：Dialog 的面板本体画的就是 `tokens.background`
        assert_eq!(slot(&config.colors.background), Some("#080706ff"));
        assert_eq!(slot(&config.colors.foreground), Some("#f0ece6ff"));
        // 边框三处同源（半透明白照样落进去，不许被 to_hex 丢掉 alpha）
        assert_eq!(slot(&config.colors.border), Some("#ffffff14"));
        assert_eq!(slot(&config.colors.input), Some("#ffffff14"));
        // 聚焦圈 / 光标 / 链接 = accent（theme.rs 那条 link 补丁因此可以删）
        assert_eq!(slot(&config.colors.ring), Some("#c8805aff"));
        assert_eq!(slot(&config.colors.caret), Some("#c8805aff"));
        assert_eq!(slot(&config.colors.link), Some("#c8805aff"));
        // 浮层（PopupMenu / Select 的外壳）= panelAlt
        assert_eq!(slot(&config.colors.popover), Some("#1c1a18ff"));
        assert_eq!(slot(&config.colors.secondary), Some("#121110ff"));
        assert_eq!(slot(&config.colors.title_bar), Some("#121110ff"));
        assert_eq!(slot(&config.colors.muted_foreground), Some("#6a6258ff"));
        // 三个可选语义色：内置那头总是给，不留组件库自己的绿/黄/蓝
        assert_eq!(slot(&config.colors.warning), Some("#d4a84aff"));
        assert_eq!(slot(&config.colors.info), Some("#6a9fd4ff"));
        assert_eq!(slot(&config.colors.success), Some("#6bb87aff"));
    }

    /// `surface_alpha` 只压面板类的键（背景图皮肤要透出图），浮层与窗口底不动。
    #[test]
    fn 面板不透明度只压面板类键位() {
        let tokens = ThemeTokens {
            background: rgb8(0x10, 0x10, 0x10),
            panel: rgb8(0x20, 0x20, 0x20),
            panel_alt: rgb8(0x30, 0x30, 0x30),
            accent: rgb8(0x40, 0x80, 0xff),
            text: rgb8(0xee, 0xee, 0xee),
            muted: rgb8(0x88, 0x88, 0x88),
            line: rgb8(0x40, 0x40, 0x40),
            accent_alt: None,
            secondary: None,
            highlight: None,
        };
        let config = build_theme_config("t", Appearance::Dark, &tokens, 0.5);
        assert_eq!(slot(&config.colors.secondary), Some("#20202080"));
        assert_eq!(slot(&config.colors.background), Some("#101010ff"));
        // 弹窗叠在任意内容上，半透明是拿可读性换观感 —— popover 恒不透明
        assert_eq!(slot(&config.colors.popover), Some("#303030ff"));
        // 可选槽位给 None 就不写键，由 gpui-component 回落自己的基线
        assert!(config.colors.warning.is_none());
        assert!(config.colors.info.is_none());
        assert!(config.colors.success.is_none());
    }

    fn minimal_json(extra: &str) -> String {
        format!(
            r##"{{
              "id": "t", "name": "T", "appearance": "dark",
              "colors": {{
                "background": "#101010", "panel": "#202020", "panelAlt": "#303030",
                "accent": "#4080ff", "text": "#eeeeee", "muted": "#888888", "line": "#404040"
              }}{extra}
            }}"##
        )
    }

    #[test]
    fn 只给十色时_ansi_照抄内置基线() {
        let def = parse_theme_pack("t", &minimal_json("")).unwrap();
        let theme = to_terminal_theme(&def, false);
        let base = builtin_dark_terminal_theme();
        // 乱推 16 色会毁掉 TUI 可读性，必须原样照抄
        assert_eq!(theme.ansi, base.ansi);
        assert_eq!(to_hex(theme.foreground), "#eeeeeeff");
        // 没写 brightWhite 时 bold 默认前景退回文本色
        assert_eq!(to_hex(theme.bright_foreground), "#eeeeeeff");
    }

    #[test]
    fn 亮色包走亮色基线() {
        let json = minimal_json("").replace("\"dark\"", "\"light\"");
        let def = parse_theme_pack("t", &json).unwrap();
        assert_eq!(def.appearance, Appearance::Light);
        let theme = to_terminal_theme(&def, false);
        assert_eq!(theme.ansi, builtin_light_terminal_theme().ansi);
        assert_eq!(to_gpui_theme_config(&def, false).mode, ThemeMode::Light);
    }

    #[test]
    fn 带背景图时丢掉作者写的终端背景() {
        let def = parse_theme_pack(
            "t",
            &minimal_json(r##", "terminal": {"background": "#000000"}, "image": "bg.jpg""##),
        )
        .unwrap();

        // 无背景图：作者写的 terminal.background 生效
        let opaque = to_terminal_theme(&def, false);
        assert_eq!(to_hex(opaque.background), "#000000ff");

        // 有背景图：丢掉它，改成按 terminalOpacity 半透明的语义背景色
        let transparent = to_terminal_theme(&def, true);
        assert_eq!(&to_hex(transparent.background)[..7], "#101010"); // RGB 分量不变
        assert!(
            (transparent.background.a - DEFAULT_TERMINAL_OPACITY).abs() < 0.01,
            "实际 alpha {}",
            transparent.background.a
        );
    }

    #[test]
    fn 背景图文件不存在时按无背景图处理() {
        let def = parse_theme_pack("t", &minimal_json(r#", "image": "missing.jpg""#)).unwrap();
        let applied = resolve_theme_pack(&def, Some(Path::new("/definitely/not/here")));
        assert!(applied.background.is_none());
        // 终端不能被透明化 —— 否则用户看到的是一个纯黑窗口
        assert_eq!(applied.terminal.background.a, 1.0);
    }

    #[test]
    fn 产物带出主题包的十个语义色原文() {
        // mt-app 的壳配色表(bg_surface / text_muted / border_* …)要的是这份原文,
        // gpui_theme 那份键名对不上。少了它宿主只能绕开 switch_to_theme_pack 手拆四步
        // 注意 minimal_json 的 extra 是插在 colors **之后**(根级),
        // 可选语义色必须写进 colors 里面,所以这条自己拼
        let json = minimal_json("").replace(
            r##""line": "#404040""##,
            r##""line": "#404040", "accentAlt": "#f0b429", "highlight": "#7bd88f""##,
        );
        let def = parse_theme_pack("t", &json).unwrap();
        let applied = resolve_theme_pack(&def, None);
        assert_eq!(applied.colors.panel, "#202020");
        assert_eq!(applied.colors.panel_alt, "#303030");
        assert_eq!(to_hex(applied.color(ThemeSlot::Panel)), "#202020ff");
        assert_eq!(to_hex(applied.color(ThemeSlot::PanelAlt)), "#303030ff");
        assert_eq!(to_hex(applied.color(ThemeSlot::Muted)), "#888888ff");
        assert_eq!(to_hex(applied.color(ThemeSlot::Line)), "#404040ff");
        assert_eq!(to_hex(applied.color(ThemeSlot::AccentAlt)), "#f0b429ff");
        assert_eq!(to_hex(applied.color(ThemeSlot::Highlight)), "#7bd88fff");
        // 可选槽位没写就回落 accent —— 与 themePackManager.ts 的 `?? c.accent` 同
        assert_eq!(
            to_hex(applied.color(ThemeSlot::Secondary)),
            to_hex(applied.color(ThemeSlot::Accent))
        );
    }

    #[test]
    fn 坏色值在校验阶段就被拦下() {
        // 命名色没有 CSS 引擎支撑，直接拒（而不是静默变黑）
        let err = parse_theme_pack("t", &minimal_json("").replace("#101010", "rebeccapurple"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("colors.background"), "实际: {err}");

        // terminal.* 与 colors 同一把尺子
        let err = parse_theme_pack("t", &minimal_json(r#", "terminal": {"red": "nope"}"#))
            .unwrap_err()
            .to_string();
        assert!(err.contains("terminal"), "实际: {err}");
    }

    #[test]
    fn image_必须是包内文件名_空串归一成没有() {
        for bad in ["../../evil.png", "a/b.png", "a\\b.png"] {
            let json = minimal_json(&format!(r#", "image": "{}""#, bad.replace('\\', "\\\\")));
            assert!(parse_theme_pack("t", &json).is_err(), "应拒绝 {bad}");
        }
        // 空串：归一成「没有背景图」，两处判据不能各说各话
        let def = parse_theme_pack("t", &minimal_json(r#", "image": "  ""#)).unwrap();
        assert!(def.image.is_none());
    }

    /// 回归测试（用户真机 v0.13.x GPUI 版）：目录名与 theme.json 的 `id` 不一致的
    /// 包，列表项的身份必须是**目录名**，拿它回头 `read` 得读得到。
    ///
    /// 此前 `list_theme_packs` 只返回 `(def, dir)`，设置页只好拿 `def.id` 当身份
    /// 去应用 —— 落到 `packs.read("ember-dusk")` 上找不到 `themes/ember-dusk/`，
    /// 红条报「皮肤应用失败: ember-dusk」。
    #[test]
    fn 列表项的身份是目录名而非_json_里的_id() {
        let root = std::env::temp_dir().join(format!(
            "mt-ui-theme-listing-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let packs = mt_theme_packs::ThemePacks::at(root.join("themes"));
        let dir = packs.root().join("ember-new");
        std::fs::create_dir_all(&dir).unwrap();
        let json = minimal_json("").replace(r#""id": "t""#, r#""id": "ember-dusk""#);
        std::fs::write(dir.join("theme.json"), &json).unwrap();

        let listed = list_theme_packs(&packs).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].theme_id, "ember-new", "身份=目录名");
        assert_eq!(listed[0].def.id, "ember-dusk", "定义里仍是作者写的 id");
        assert_eq!(listed[0].dir, dir);

        // 拿列表项的身份回头读包 —— 这正是「应用皮肤」那条路的第一步
        assert!(packs.read(&listed[0].theme_id).is_ok());
        assert!(
            packs.read(&listed[0].def.id).is_err(),
            "按 json 的 id 定位必然落空，别再走这条"
        );

        // resolve 出来的产物同样带目录名，免得下游又把 def.id 当身份写回配置
        let applied = resolve_theme_pack(&listed[0].def, Some(&dir));
        assert_eq!(applied.theme_id, "ember-new");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn 色值解析覆盖四种写法() {
        let cases: [(&str, [u8; 4]); 6] = [
            ("#abc", [0xaa, 0xbb, 0xcc, 0xff]),
            ("#abcd", [0xaa, 0xbb, 0xcc, 0xdd]),
            ("#0f1115", [0x0f, 0x11, 0x15, 0xff]),
            ("#0f111580", [0x0f, 0x11, 0x15, 0x80]),
            ("rgb(15, 17, 21)", [15, 17, 21, 0xff]),
            ("rgba(15, 17, 21, 0.5)", [15, 17, 21, 128]),
        ];
        for (input, expect) in cases {
            let rgba = parse_color(input).unwrap_or_else(|e| panic!("{input}: {e}"));
            let byte = |v: f32| (v * 255.0).round() as u8;
            assert_eq!(
                [byte(rgba.r), byte(rgba.g), byte(rgba.b), byte(rgba.a)],
                expect,
                "输入 {input}"
            );
        }
        for bad in ["#ab", "#12345", "rgb(1,2)", "hsl(0,0%,0%)", "", "red"] {
            assert!(parse_color(bad).is_err(), "应拒绝 {bad:?}");
        }
    }

    #[test]
    fn 背景图参数的默认值与钳位() {
        let json = minimal_json(
            r#", "image": "bg.png", "art": {"focusX": 1.8, "focusY": 0.25},
               "effects": {"backgroundDim": 2.0, "surfaceOpacity": 0.5}"#,
        );
        let def = parse_theme_pack("t", &json).unwrap();

        // 造一个真有图的目录
        let dir = std::env::temp_dir().join(format!(
            "mt-ui-bg-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("bg.png"), b"not really a png").unwrap();

        let applied = resolve_theme_pack(&def, Some(&dir));
        let art = applied.background.expect("图在盘上就该有氛围层");
        assert_eq!(art.focus, (1.0, 0.25), "focusX 越界要钳到 1.0");
        // backgroundDim 越界回默认值而不是钳到 1（与前端 clamp01 同语义）
        assert!((art.dim.a - DEFAULT_BACKGROUND_DIM).abs() < 0.01);
        assert!((applied.surface_opacity - 0.5).abs() < 0.01);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 扩展字段_chat_syntax_diff_effects_解析与钳位() {
        let json = minimal_json(
            r##",
              "image": "bg.png",
              "effects": {
                "surfaceOpacity": 0.8,
                "backgroundDim": 0.3,
                "surfaceRadius": "14px",
                "surfaceBlur": 0,
                "backgroundBlur": 3.5,
                "dimColor": "#112233",
                "dimGradientBottom": "rgba(10, 20, 40, 0.6)",
                "overlayScrim": "rgba(5, 8, 16, 0.55)",
                "shadowStrength": 1.4,
                "documentOpacity": 0.9
              },
              "chat": {
                "accentMode": "themed",
                "userStyle": "stripe",
                "canvasBg": "#141824",
                "canvasOpacity": 0.45,
                "surfaceOpacity": 0.5,
                "userBubbleBg": "#1c2436",
                "userBubbleBorder": "#4080ff",
                "composerBg": "#161d2c",
                "composerFocusBorder": "#66aaff",
                "composerGlow": "#88ccff",
                "codeBg": "#0c1018",
                "searchMatchBg": "rgba(255, 200, 80, 0.45)",
                "bubbleRadius": 16,
                "composerRadius": 18,
                "codeRadius": 8,
                "cardRadius": 10,
                "controlRadius": 6
              },
              "syntax": {
                "keyword": "#ff79c6",
                "string": "#50fa7b",
                "type": "#8be9fd"
              },
              "diff": {
                "addText": "#50fa7b",
                "delText": "#ff5555",
                "modBg": "rgba(100, 160, 255, 0.2)"
              }
            "##,
        );
        let def = parse_theme_pack("t", &json).unwrap();
        let dir = std::env::temp_dir().join(format!(
            "mt-ui-ext-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("bg.png"), b"img").unwrap();

        let applied = resolve_theme_pack(&def, Some(&dir));
        assert_eq!(applied.surface_style.surface_radius, Some(14.0));
        assert_eq!(applied.surface_style.surface_blur, Some(0.0));
        assert!((applied.surface_style.shadow_strength - 1.4).abs() < 0.01);
        assert!((applied.surface_style.document_opacity - 0.9).abs() < 0.01);
        assert!(applied.surface_style.overlay_scrim.is_some());

        let art = applied.background.as_ref().unwrap();
        assert!((art.blur - 3.5).abs() < 0.01);
        // dimColor 无 alpha → 乘 backgroundDim(0.3)
        assert!((art.dim.a - 0.3).abs() < 0.01);
        // dimGradientBottom 自带 alpha(0.6) → 保留 0.6
        let bottom = art.dim_bottom.expect("应解析出底部渐变纱罩色");
        assert!((bottom.a - 0.6).abs() < 0.01);

        assert_eq!(applied.chat.accent_mode, ChatAccentMode::Themed);
        assert_eq!(applied.chat.user_style, ChatUserStyle::Stripe);
        // chat.surfaceOpacity 保底钳位到 0.55 防止透明过度读不清
        assert_eq!(applied.chat.surface_opacity, Some(0.55));
        assert_eq!(applied.chat.canvas_opacity, Some(0.45));
        assert_eq!(applied.chat.bubble_radius, Some(16.0));
        assert_eq!(applied.chat.composer_radius, Some(18.0));
        assert!(applied.chat.composer_focus_border.is_some());
        assert!(applied.chat.composer_glow.is_some());
        assert!(applied.syntax.keyword.is_some());
        assert!(applied.syntax.type_name.is_some());
        assert!(applied.diff.add_text.is_some());
        assert!(applied.diff.mod_bg.is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 扩展字段里的坏色值与坏长度在校验阶段被拦下() {
        let bad_chat = minimal_json(r#", "chat": { "userBubbleBg": "not-a-color" }"#);
        let err = parse_theme_pack("t", &bad_chat).unwrap_err().to_string();
        assert!(err.contains("chat.userBubbleBg"), "实际: {err}");

        let bad_syntax = minimal_json(r#", "syntax": { "type": "rebeccapurple" }"#);
        let err = parse_theme_pack("t", &bad_syntax).unwrap_err().to_string();
        assert!(err.contains("syntax.type"), "实际: {err}");

        let bad_radius = minimal_json(r#", "effects": { "surfaceRadius": "-5px" }"#);
        let err = parse_theme_pack("t", &bad_radius).unwrap_err().to_string();
        assert!(err.contains("effects.surfaceRadius"), "实际: {err}");
    }
}
