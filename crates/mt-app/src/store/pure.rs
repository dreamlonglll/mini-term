//! `store` 里的纯函数与领域类型再导出 + GPUI 终端字体样式装配。
//!
//! 全部无 GPUI 纯函数与领域聚合已下沉至 [`mt_service::store::pure`]；
//! 本文件原样再导出并只保留依赖 `mt_ui::TerminalStyle` / `gpui::px` 的 [`terminal_style_from`]。

use mt_ui::TerminalStyle;

pub use mt_service::store::pure::*;

/// CSS 通用族名。gpui 的字体解析不认它们，留在回退串里等于占一个查不到的位置。
const GENERIC_FAMILIES: [&str; 5] = [
    "monospace",
    "sans-serif",
    "serif",
    "system-ui",
    "ui-monospace",
];

/// CJK 回退串（`terminalCache.ts:48` 的 `CJK_FALLBACK_FONTS`）。
const CJK_FALLBACK_FONTS: [&str; 3] = ["Microsoft YaHei", "PingFang SC", "Noto Sans CJK SC"];

/// emoji 回退。三家并列，让同一串字族配置在三个平台上表现一致。
const EMOJI_FALLBACK_FONTS: [&str; 3] = ["Segoe UI Emoji", "Apple Color Emoji", "Noto Color Emoji"];

/// 字族串 → 字族名列表，去掉 gpui 认不出的通用族名。
fn named_families(list: Option<&str>) -> Vec<String> {
    let mut families = list.map(crate::ui::font_family_list).unwrap_or_default();
    families.retain(|f| !GENERIC_FAMILIES.contains(&f.to_ascii_lowercase().as_str()));
    families
}

/// `config.terminalFontSize` + `terminalFontFamily` + `terminalCjkFontFamily` →
/// [`TerminalStyle`]。
pub fn terminal_style_from(
    size: f64,
    family: Option<&str>,
    cjk_family: Option<&str>,
    ligatures: bool,
) -> TerminalStyle {
    let mut style = TerminalStyle {
        font_size: gpui::px(size as f32),
        ligatures,
        ..TerminalStyle::default()
    };
    let mut families = named_families(family);
    if !families.is_empty() {
        style.font_family = families.remove(0).into();
        for extra in CJK_FALLBACK_FONTS.iter().chain(EMOJI_FALLBACK_FONTS.iter()) {
            if !families.iter().any(|f| f == extra) {
                families.push((*extra).to_string());
            }
        }
        style.font_fallbacks = families.into_iter().map(Into::into).collect();
    }
    let cjk = named_families(cjk_family);
    style
        .font_fallbacks
        .retain(|f| !cjk.iter().any(|c| c.eq_ignore_ascii_case(f)));
    for font in cjk.into_iter().rev() {
        if !font.eq_ignore_ascii_case(&style.font_family) {
            style.font_fallbacks.insert(0, font.into());
        }
    }
    style
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 终端字族自动补_cjk_回退() {
        let style = terminal_style_from(
            15.0,
            Some("'JetBrainsMono Nerd Font', 'Cascadia Code', monospace"),
            None,
            false,
        );
        assert_eq!(style.font_size, gpui::px(15.0));
        assert_eq!(style.font_family.as_ref(), "JetBrainsMono Nerd Font");
        let fallbacks: Vec<String> = style
            .font_fallbacks
            .iter()
            .map(|f| f.to_string())
            .collect();
        assert_eq!(fallbacks[0], "Cascadia Code");
        assert!(!fallbacks.iter().any(|f| f == "monospace"));
        for cjk in CJK_FALLBACK_FONTS {
            assert!(fallbacks.iter().any(|f| f == cjk), "缺 CJK 回退 {cjk}");
        }
        for emoji in EMOJI_FALLBACK_FONTS {
            assert!(
                fallbacks.iter().any(|f| f == emoji),
                "缺 emoji 回退 {emoji}"
            );
        }
    }

    #[test]
    fn 终端字族为空时回落默认() {
        let default = TerminalStyle::default();
        for family in [None, Some(""), Some("   "), Some("monospace, serif")] {
            let style = terminal_style_from(14.0, family, None, false);
            assert_eq!(style.font_family, default.font_family, "{family:?}");
            assert_eq!(style.font_fallbacks, default.font_fallbacks, "{family:?}");
        }
    }

    #[test]
    fn 终端字族回退不重复() {
        let style = terminal_style_from(14.0, Some("Consolas, 'Microsoft YaHei'"), None, false);
        let yahei = style
            .font_fallbacks
            .iter()
            .filter(|f| f.as_ref() == "Microsoft YaHei")
            .count();
        assert_eq!(yahei, 1);
    }

    #[test]
    fn 终端中文字体排在回退最前() {
        let style = terminal_style_from(
            14.0,
            Some("'JetBrains Mono', 'Cascadia Code'"),
            Some("'Sarasa Fixed SC', 'LXGW WenKai Mono'"),
            false,
        );
        assert_eq!(style.font_family.as_ref(), "JetBrains Mono");
        let fallbacks: Vec<&str> = style.font_fallbacks.iter().map(|f| f.as_ref()).collect();
        assert_eq!(
            fallbacks[..3],
            ["Sarasa Fixed SC", "LXGW WenKai Mono", "Cascadia Code"]
        );
        for extra in CJK_FALLBACK_FONTS.iter().chain(EMOJI_FALLBACK_FONTS.iter()) {
            assert!(fallbacks.contains(extra), "缺默认回退 {extra}");
        }
    }

    #[test]
    fn 终端字体留空时中文字体照样生效() {
        let default = TerminalStyle::default();
        let style = terminal_style_from(14.0, None, Some("Sarasa Fixed SC"), false);
        assert_eq!(style.font_family, default.font_family);
        assert_eq!(style.font_fallbacks[0].as_ref(), "Sarasa Fixed SC");
        assert_eq!(style.font_fallbacks[1..], default.font_fallbacks[..]);
    }

    #[test]
    fn 终端中文字体留空时样式不变() {
        for family in [None, Some("Fira Code")] {
            let base = terminal_style_from(14.0, family, None, false);
            for cjk in [Some(""), Some("   "), Some("monospace")] {
                let style = terminal_style_from(14.0, family, cjk, false);
                assert_eq!(style, base, "{family:?} + {cjk:?}");
            }
        }
    }

    #[test]
    fn 终端中文字体不重复() {
        let style = terminal_style_from(14.0, Some("Consolas"), Some("microsoft yahei"), false);
        assert_eq!(style.font_fallbacks[0].as_ref(), "microsoft yahei");
        let yahei = style
            .font_fallbacks
            .iter()
            .filter(|f| f.eq_ignore_ascii_case("Microsoft YaHei"))
            .count();
        assert_eq!(yahei, 1);

        let main = Some("Sarasa Fixed SC");
        assert_eq!(
            terminal_style_from(14.0, main, main, false),
            terminal_style_from(14.0, main, None, false)
        );
    }

    #[test]
    fn 连字开关穿到样式并存活于早退分支() {
        let on = terminal_style_from(14.0, Some("Fira Code"), None, true);
        assert!(on.ligatures);
        assert!(!terminal_style_from(14.0, Some("Fira Code"), None, false).ligatures);
        assert!(terminal_style_from(14.0, None, None, true).ligatures);
        assert!(terminal_style_from(14.0, Some("monospace"), None, true).ligatures);
    }
}
