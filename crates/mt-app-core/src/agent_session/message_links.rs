//! 会话消息里的链接点下去去哪儿（orca `links/actions/*`、`markdown/native-chat-markdown-file-destinations.ts`，R3#36 / #37）。
//!
//! 三种写法都落到本地文件：我们自己改写出来的 `mt-file://<绝对路径>#行:列`、Markdown 链接里的
//! `file:` 目标、以及相对 / 绝对路径目标（`[x](src/a.rs#L12)`）。网址交给浏览器，其余协议与
//! 页内锚点不处理。行列号一路带到打开文件那一步（以前在提取候选时就剥掉了）。

use std::path::{Component, Path, PathBuf};

/// 一个链接的去处。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MessageLinkTarget {
    Web(String),
    File {
        path: PathBuf,
        line: Option<u32>,
        column: Option<u32>,
    },
    /// 别的协议（`mailto:` 等）、页内锚点、空串：不处理。
    Ignore,
}

/// `a.rs:12:3` → (`a.rs`, 12, 3)；只认结尾的一到两段纯数字。
pub fn split_line_col_suffix(s: &str) -> (&str, Option<u32>, Option<u32>) {
    let mut nums: Vec<u32> = Vec::new();
    let mut cur = s;
    for _ in 0..2 {
        match cur.rsplit_once(':') {
            Some((head, tail))
                if !tail.is_empty()
                    && tail.len() <= 9
                    && tail.chars().all(|c| c.is_ascii_digit())
                    && head.len() > 2 =>
            {
                nums.push(tail.parse().unwrap_or(0));
                cur = head;
            }
            _ => break,
        }
    }
    nums.reverse();
    let line = nums.first().copied().filter(|n| *n > 0);
    let column = nums.get(1).copied().filter(|n| *n > 0);
    (cur, line, column)
}

/// 链接片段里的行列：`L12`、`L12C3`、`L12-L20`（取起始行）、`12`、`12:3`。
fn parse_fragment(fragment: &str) -> (Option<u32>, Option<u32>) {
    let f = fragment.trim();
    let f = f.split('-').next().unwrap_or(f);
    let f = f
        .strip_prefix('L')
        .or_else(|| f.strip_prefix('l'))
        .unwrap_or(f);
    let (line_part, col_part) = match f.find(['C', 'c', ':']) {
        Some(ix) => (&f[..ix], Some(&f[ix + 1..])),
        None => (f, None),
    };
    let line = line_part.parse::<u32>().ok().filter(|n| *n > 0);
    let column = line
        .and(col_part)
        .and_then(|c| c.parse::<u32>().ok())
        .filter(|n| *n > 0);
    (line, column)
}

/// `%XX` 解码（`file:` 目标与我们自己的 `mt-file://`）。
fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(v) = u8::from_str_radix(hex, 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

/// 只做字面上的 `.` / `..` 折叠（不碰磁盘）。
fn normalize_lexically(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// 「看起来像协议」：`scheme:` 且 scheme 长于一个字母（一个字母是 Windows 盘符）。
fn has_scheme(href: &str) -> bool {
    href.split_once(':').is_some_and(|(scheme, _)| {
        scheme.len() > 1
            && scheme
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    })
}

/// 把 `/D:/x` 这种 `file:///D:/x` 剥出来的写法还原成 `D:/x`。
fn strip_slash_before_drive(path: &str) -> &str {
    let b = path.as_bytes();
    if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
        &path[1..]
    } else {
        path
    }
}

/// 链接去处：`cwd` 是相对路径的基准（会话的工作目录）。
pub fn classify_message_link(href: &str, cwd: &Path) -> MessageLinkTarget {
    let href = href.trim();
    if href.is_empty() || href.starts_with('#') {
        return MessageLinkTarget::Ignore;
    }
    if href.starts_with("http://") || href.starts_with("https://") {
        return MessageLinkTarget::Web(href.to_string());
    }
    let (raw_path, fragment) = match href.rsplit_once('#') {
        Some((p, f)) => (p, Some(f)),
        None => (href, None),
    };
    let decoded: String = if let Some(rest) = raw_path.strip_prefix("mt-file://") {
        match percent_decode(rest) {
            Some(p) => p,
            None => return MessageLinkTarget::Ignore,
        }
    } else if let Some(rest) = raw_path.strip_prefix("file:") {
        let rest = rest.strip_prefix("//").unwrap_or(rest);
        // `file://host/path` 只认本机（空 host 或 localhost）
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        match percent_decode(rest) {
            Some(p) => strip_slash_before_drive(&p).to_string(),
            None => return MessageLinkTarget::Ignore,
        }
    } else if has_scheme(raw_path) {
        return MessageLinkTarget::Ignore;
    } else {
        percent_decode(raw_path).unwrap_or_else(|| raw_path.to_string())
    };
    let (base, mut line, mut column) = split_line_col_suffix(&decoded);
    if let Some(f) = fragment {
        let (fl, fc) = parse_fragment(f);
        if fl.is_some() {
            line = fl;
            column = fc;
        }
    }
    if base.is_empty() {
        return MessageLinkTarget::Ignore;
    }
    let p = Path::new(base);
    let path = if p.is_absolute() || base.starts_with('/') || base.starts_with('\\') {
        normalize_lexically(p)
    } else {
        normalize_lexically(&cwd.join(p))
    };
    MessageLinkTarget::File { path, line, column }
}

/// 我们自己改写的文件链接：`mt-file://<绝对路径>`，带行列号时接 `#行[:列]`。
pub fn encode_mt_file_link_at(abs_path: &str, line: Option<u32>, column: Option<u32>) -> String {
    let mut out = super::encode_mt_file_link(abs_path);
    if let Some(line) = line {
        out.push('#');
        out.push_str(&line.to_string());
        if let Some(col) = column {
            out.push(':');
            out.push_str(&col.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, line: Option<u32>, column: Option<u32>) -> MessageLinkTarget {
        MessageLinkTarget::File {
            path: PathBuf::from(path),
            line,
            column,
        }
    }

    #[test]
    fn line_col_suffix() {
        assert_eq!(
            split_line_col_suffix("src/a.rs:12:3"),
            ("src/a.rs", Some(12), Some(3))
        );
        assert_eq!(
            split_line_col_suffix("src/a.rs:12"),
            ("src/a.rs", Some(12), None)
        );
        assert_eq!(split_line_col_suffix("src/a.rs"), ("src/a.rs", None, None));
        // 盘符那一段不是行号
        assert_eq!(
            split_line_col_suffix("D:/x/a.rs:7"),
            ("D:/x/a.rs", Some(7), None)
        );
    }

    #[test]
    fn our_own_file_links_keep_line_and_column() {
        let cwd = Path::new("/proj");
        let href = encode_mt_file_link_at("/proj/src/a b.rs", Some(12), Some(3));
        assert_eq!(href, "mt-file:///proj/src/a%20b.rs#12:3");
        assert_eq!(
            classify_message_link(&href, cwd),
            file("/proj/src/a b.rs", Some(12), Some(3))
        );
        let plain = encode_mt_file_link_at("/proj/src/a.rs", None, Some(3));
        assert_eq!(
            classify_message_link(&plain, cwd),
            file("/proj/src/a.rs", None, None)
        );
    }

    #[test]
    fn markdown_relative_and_file_targets_resolve_against_cwd() {
        let cwd = Path::new("/proj/sub");
        assert_eq!(
            classify_message_link("src/a.rs#L12", cwd),
            file("/proj/sub/src/a.rs", Some(12), None)
        );
        assert_eq!(
            classify_message_link("./src/a.rs#L12-L20", cwd),
            file("/proj/sub/src/a.rs", Some(12), None)
        );
        assert_eq!(
            classify_message_link("../b.md", cwd),
            file("/proj/b.md", None, None)
        );
        assert_eq!(
            classify_message_link("src/a.rs:4:2", cwd),
            file("/proj/sub/src/a.rs", Some(4), Some(2))
        );
        assert_eq!(
            classify_message_link("file:///tmp/x%20y.txt", cwd),
            file("/tmp/x y.txt", None, None)
        );
        assert_eq!(
            classify_message_link("/abs/c.rs#L3C9", cwd),
            file("/abs/c.rs", Some(3), Some(9))
        );
    }

    #[test]
    fn web_and_other_schemes() {
        let cwd = Path::new("/proj");
        assert_eq!(
            classify_message_link("https://example.com/a#b", cwd),
            MessageLinkTarget::Web("https://example.com/a#b".into())
        );
        assert_eq!(
            classify_message_link("mailto:a@b.c", cwd),
            MessageLinkTarget::Ignore
        );
        assert_eq!(
            classify_message_link("#section", cwd),
            MessageLinkTarget::Ignore
        );
        assert_eq!(classify_message_link("", cwd), MessageLinkTarget::Ignore);
    }

    #[cfg(windows)]
    #[test]
    fn windows_drive_paths() {
        let cwd = Path::new("D:\\proj");
        assert_eq!(
            classify_message_link("file:///D:/x/a.rs", cwd),
            file("D:/x/a.rs", None, None)
        );
        assert_eq!(
            classify_message_link("C:/y/b.rs:5", cwd),
            file("C:/y/b.rs", Some(5), None)
        );
        assert_eq!(
            classify_message_link("src/a.rs", cwd),
            MessageLinkTarget::File {
                path: PathBuf::from("D:\\proj\\src\\a.rs"),
                line: None,
                column: None
            }
        );
    }
}
