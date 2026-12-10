//! 聊天正文里的数学公式定界（R3#41，orca `markdown-math-rules.ts`）：Markdown 解析器把 `$…$`
//! 一律认成行内公式，价格、shell 变量这类普通文字（`花了 $5 和 $10`、`$HOME and $PATH`）
//! 要退回原文，不当公式画。
//!
//! 只管「这一段要不要当公式」；排版与绘制在 mt-app（`latex-rust` → SVG → 位图）。
//! orca 另认 `\(…\)` / `\[…\]` 定界，这里的解析器（markdown-rs）不认，见 B7 交接文档。

/// TeX 定界符旁的空白：空格、Tab、换行；文本开头 / 结尾也算。
fn is_delimiter_space(ch: Option<char>) -> bool {
    matches!(ch, None | Some(' ' | '\t' | '\r' | '\n'))
}

/// 以数字开头、数字串后紧跟空白或 `!):;?` 的是金额（`$5 or`），除非正文是不带裸词的 TeX
/// （orca `isDollarAmount`）。
pub fn is_dollar_amount(body: &str) -> bool {
    let mut chars = body.chars().peekable();
    if !chars.peek().is_some_and(char::is_ascii_digit) {
        return false;
    }
    let after_number = body
        .chars()
        .find(|c| !(c.is_ascii_digit() || *c == '.' || *c == ','));
    if !matches!(
        after_number,
        Some(' ' | '\t' | '\r' | '\n' | '!' | ')' | ':' | ';' | '?')
    ) {
        return false;
    }
    let has_tex = body.contains('^')
        || body.contains('_')
        || body
            .as_bytes()
            .windows(2)
            .any(|w| w[0] == b'\\' && w[1].is_ascii_alphabetic());
    if !has_tex {
        return true;
    }
    has_bare_word(body)
}

/// TeX 命令与花括号组之外有连续 3 个以上字母（orca `dollarAmountWordScanner`）。
fn has_bare_word(body: &str) -> bool {
    #[derive(PartialEq)]
    enum Command {
        None,
        Escape,
        Name,
    }
    let mut braces = 0usize;
    let mut command = Command::None;
    let mut letters = 0usize;
    for ch in body.chars() {
        match command {
            Command::Escape => {
                command = if ch.is_ascii_alphabetic() {
                    Command::Name
                } else {
                    Command::None
                };
                continue;
            }
            Command::Name if ch.is_ascii_alphabetic() => continue,
            Command::Name => command = Command::None,
            Command::None => {}
        }
        if ch == '\\' {
            command = Command::Escape;
        } else if ch == '{' {
            braces += 1;
        } else if ch == '}' && braces > 0 {
            braces -= 1;
        } else if braces == 0 && ch.is_alphabetic() {
            letters += 1;
            if letters >= 3 {
                return true;
            }
            continue;
        }
        letters = 0;
    }
    false
}

/// 一段行内公式（解析器给的原文，含定界符）该不该当公式画；`next` 是原文后面紧跟的字符。
/// 返回去掉定界符的 TeX 正文与是否展示式（`$$…$$` 写在段落里也算展示式）；`None` = 退回原文。
pub fn accept_inline_math(source: &str, next: Option<char>) -> Option<(String, bool)> {
    let run = source.chars().take_while(|c| *c == '$').count();
    if run == 0 || source.len() < run * 2 || !source.ends_with(&"$".repeat(run)) {
        return None;
    }
    let body = &source[run..source.len() - run];
    if body.trim().is_empty() {
        return None;
    }
    if run == 1 {
        // `$ 5`：开头是空白不开公式；`$5 + tax $`：结尾空白、`$3$4`：后面紧跟数字都不收尾
        if is_delimiter_space(body.chars().next())
            || is_delimiter_space(body.chars().last())
            || next.is_some_and(|c| c.is_ascii_digit())
            || is_dollar_amount(body)
        {
            return None;
        }
        return Some((body.to_string(), false));
    }
    Some((body.trim().to_string(), true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 价格与_shell_变量不当公式() {
        assert_eq!(
            accept_inline_math("$5 and $", None),
            None,
            "花了 $5 and $10"
        );
        assert_eq!(
            accept_inline_math("$HOME and $", None),
            None,
            "$HOME and $PATH"
        );
        assert_eq!(accept_inline_math("$ 5$", None), None);
        assert_eq!(accept_inline_math("$3$", Some('4')), None, "$3$4");
        assert_eq!(accept_inline_math("$$", None), None);
        assert_eq!(accept_inline_math("$  $", None), None);
        assert!(is_dollar_amount("5 or "));
        assert!(is_dollar_amount("1,200.50!"));
        assert!(!is_dollar_amount("5"), "单个数字照样是公式");
        assert!(!is_dollar_amount("x^2"));
        // 数字开头带 TeX：没有裸词是公式，有裸词是金额
        assert!(!is_dollar_amount("2 \\times 3"));
        assert!(is_dollar_amount("5 each, x_1 total"));
        assert!(
            !is_dollar_amount("2 \\text{cm}^2"),
            "花括号里的字母不算裸词"
        );
    }

    #[test]
    fn 公式正文与展示式() {
        assert_eq!(
            accept_inline_math("$x^2 + y^2$", Some(' ')),
            Some(("x^2 + y^2".into(), false))
        );
        assert_eq!(accept_inline_math("$5$", None), Some(("5".into(), false)));
        assert_eq!(
            accept_inline_math("$$ \\int_0^1 f $$", None),
            Some(("\\int_0^1 f".into(), true))
        );
        assert_eq!(accept_inline_math("x", None), None);
    }
}
