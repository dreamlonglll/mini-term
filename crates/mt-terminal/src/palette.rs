//! 无 GUI 依赖的终端 RGB 调色板与 OSC 4/10/11/12 应答解析。
//!
//! 终端程序发来 `TermEvent::ColorRequest(index, format)` 时，需要按
//! 「OSC 4 运行时覆写 → 主题调色板 → 256 色公式」返回真实 `Rgb`。
//! 此前这项计算依赖 `mt-ui::TerminalTheme`（含 `gpui::Hsla`），导致无头服务层
//! 无法独立完成终端应答；这里拆出纯 RGB 调色板，GUI 侧在换主题时推一份过来即可，
//! 无头模式下也能以默认暗色调色板正确应答。

use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{NamedColor, Rgb};

use crate::TerminalEmulator;

const fn rgb(r: u8, g: u8, b: u8) -> Rgb {
    Rgb { r, g, b }
}

/// 终端调色板的纯 RGB 表示（不含任何 UI 颜色类型）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerminalPalette {
    pub background: Rgb,
    pub foreground: Rgb,
    pub bright_foreground: Rgb,
    pub dim_foreground: Rgb,
    pub cursor: Rgb,
    pub ansi: [Rgb; 16],
}

impl Default for TerminalPalette {
    /// 对齐 `mt-ui::TerminalTheme::default()` 的默认暗色配色。
    fn default() -> Self {
        Self {
            background: rgb(0x1a, 0x1a, 0x1a),
            foreground: rgb(0xe6, 0xe6, 0xe6),
            bright_foreground: rgb(0xff, 0xff, 0xff),
            dim_foreground: rgb(0x9a, 0x9a, 0x9a),
            cursor: rgb(0xe6, 0xe6, 0xe6),
            ansi: [
                rgb(0x1a, 0x1a, 0x1a), // 0 black
                rgb(0xe5, 0x5f, 0x5f), // 1 red
                rgb(0x5f, 0xd7, 0x87), // 2 green
                rgb(0xe5, 0xc0, 0x7b), // 3 yellow
                rgb(0x61, 0xaf, 0xef), // 4 blue
                rgb(0xc6, 0x78, 0xdd), // 5 magenta
                rgb(0x56, 0xb6, 0xc2), // 6 cyan
                rgb(0xc8, 0xc8, 0xc8), // 7 white
                rgb(0x6b, 0x6b, 0x6b), // 8 bright black
                rgb(0xff, 0x7b, 0x7b), // 9 bright red
                rgb(0x7d, 0xf2, 0xa5), // 10 bright green
                rgb(0xff, 0xdb, 0x94), // 11 bright yellow
                rgb(0x84, 0xc7, 0xff), // 12 bright blue
                rgb(0xdd, 0x96, 0xf2), // 13 bright magenta
                rgb(0x74, 0xd3, 0xdd), // 14 bright cyan
                rgb(0xff, 0xff, 0xff), // 15 bright white
            ],
        }
    }
}

fn dim_rgb(c: Rgb) -> Rgb {
    Rgb {
        r: ((c.r as f32) * 0.66).round() as u8,
        g: ((c.g as f32) * 0.66).round() as u8,
        b: ((c.b as f32) * 0.66).round() as u8,
    }
}

fn named_from_index(index: usize) -> Option<NamedColor> {
    use NamedColor::*;
    Some(match index {
        0 => Black,
        1 => Red,
        2 => Green,
        3 => Yellow,
        4 => Blue,
        5 => Magenta,
        6 => Cyan,
        7 => White,
        8 => BrightBlack,
        9 => BrightRed,
        10 => BrightGreen,
        11 => BrightYellow,
        12 => BrightBlue,
        13 => BrightMagenta,
        14 => BrightCyan,
        15 => BrightWhite,
        256 => Foreground,
        257 => Background,
        258 => Cursor,
        259 => DimBlack,
        260 => DimRed,
        261 => DimGreen,
        262 => DimYellow,
        263 => DimBlue,
        264 => DimMagenta,
        265 => DimCyan,
        266 => DimWhite,
        267 => BrightForeground,
        268 => DimForeground,
        _ => return None,
    })
}

fn named_rgb(color: NamedColor, colors: &Colors, palette: &TerminalPalette) -> Rgb {
    if let Some(rgb) = colors[color] {
        return rgb;
    }
    match color {
        NamedColor::Foreground => palette.foreground,
        NamedColor::Background => palette.background,
        NamedColor::Cursor => palette.cursor,
        NamedColor::BrightForeground => palette.bright_foreground,
        NamedColor::DimForeground => palette.dim_foreground,
        NamedColor::DimBlack
        | NamedColor::DimRed
        | NamedColor::DimGreen
        | NamedColor::DimYellow
        | NamedColor::DimBlue
        | NamedColor::DimMagenta
        | NamedColor::DimCyan
        | NamedColor::DimWhite => {
            let base = palette.ansi[color as usize - NamedColor::DimBlack as usize];
            dim_rgb(base)
        }
        other => palette
            .ansi
            .get(other as usize)
            .copied()
            .unwrap_or(palette.foreground),
    }
}

fn indexed_rgb(index: u8, colors: &Colors, palette: &TerminalPalette) -> Rgb {
    if let Some(rgb) = colors[index as usize] {
        return rgb;
    }
    match index {
        0..=15 => palette.ansi[index as usize],
        16..=231 => {
            let i = index as u32 - 16;
            let step = |v: u32| if v == 0 { 0u8 } else { (v * 40 + 55) as u8 };
            rgb(step(i / 36), step((i / 6) % 6), step(i % 6))
        }
        232..=255 => {
            let level = ((index as u32 - 232) * 10 + 8) as u8;
            rgb(level, level, level)
        }
    }
}

/// 解析 OSC 4/10/11/12 调色板查询的 RGB 应答色。
///
/// `colors` 中 OSC 4 改过的值优先于 `palette`。
pub fn color_request_rgb(index: usize, colors: &Colors, palette: &TerminalPalette) -> Rgb {
    match index {
        0..=15 => match named_from_index(index) {
            Some(name) => named_rgb(name, colors, palette),
            None => palette.foreground,
        },
        16..=255 => indexed_rgb(index as u8, colors, palette),
        _ => match named_from_index(index) {
            Some(name) => named_rgb(name, colors, palette),
            None => palette.foreground,
        },
    }
}

/// 直接在 [`TerminalEmulator`] 上查询指定调色板槽位的应答色。
pub fn emulator_color_rgb(
    emulator: &TerminalEmulator,
    palette: &TerminalPalette,
    index: usize,
) -> Rgb {
    emulator.with_term(|term| color_request_rgb(index, term.colors(), palette))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TermSize;

    #[test]
    fn 调色板查询支持标准前景背景光标与256色() {
        let emu = TerminalEmulator::new(TermSize::new(80, 24));
        let palette = TerminalPalette::default();
        assert_eq!(emulator_color_rgb(&emu, &palette, 256), palette.foreground);
        assert_eq!(emulator_color_rgb(&emu, &palette, 257), palette.background);
        assert_eq!(emulator_color_rgb(&emu, &palette, 258), palette.cursor);
        assert_eq!(emulator_color_rgb(&emu, &palette, 1), palette.ansi[1]);
        assert_eq!(
            emulator_color_rgb(&emu, &palette, 196),
            Rgb { r: 255, g: 0, b: 0 }
        );
        // 未知槽位回默认前景
        assert_eq!(emulator_color_rgb(&emu, &palette, 999), palette.foreground);
    }

    #[test]
    fn osc4覆写优先于主题调色板() {
        let emu = TerminalEmulator::new(TermSize::new(80, 24));
        let palette = TerminalPalette::default();
        emu.advance(b"\x1b]4;1;rgb:12/34/56\x07");
        assert_eq!(
            emulator_color_rgb(&emu, &palette, 1),
            Rgb {
                r: 0x12,
                g: 0x34,
                b: 0x56
            }
        );
    }
}
