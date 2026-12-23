//! 会话正文里的 Markdown 图片与 Mermaid 图（orca `media/images/NativeChatMarkdownImage.tsx`、
//! `shared/native-chat/media/remote-chat-image-url.ts`、`NativeChatMarkdown.tsx` 的
//! `renderMermaid`，R3#20 / #21 / #40）。
//!
//! 正文整体仍按「不读盘、不联网」清洗（图片一律退成 alt 文字），只有**独占一行**的图片
//! （`![alt](src)`、`[![alt](src)](href)`，一行可以并排几张）被单独拎出来，由会话视图自己画：
//! 本地 / 工作区图片直接显示；网络图片先画一张闸卡，用户点「Load image」才拉。行内夹在文字里的
//! 图片照旧是 alt 文字。

use std::path::{Path, PathBuf};

/// 一张独占一行的 Markdown 图片。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MdImageRef {
    pub alt: String,
    pub src: String,
    /// 外面套的链接（`[![alt](src)](href)`）。
    pub href: Option<String>,
}

/// 正文按独占一行的图片、```mermaid 围栏切开后的一段。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MessageSegment {
    Text(String),
    Images(Vec<MdImageRef>),
    /// 一块闭合的 ```mermaid 围栏：`code` 是图表正文，`fence` 是含围栏的原文（画不出来时照它显示源码）。
    Mermaid {
        code: String,
        fence: String,
    },
}

/// 图片从哪儿来。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatImageSrc {
    /// 本地文件（相对路径按会话 cwd 解析；只认图片扩展名）。
    Local(PathBuf),
    /// `https://`：闸卡上可以「Load image」。`host` 是闸卡上显示的主机名。
    RemoteHttps { url: String, host: String },
    /// `http://`：不在应用里拉，只给「Open in browser」。
    RemoteHttp { url: String, host: String },
    /// `data:`、别的协议、不是图片的文件：退成 alt 文字。
    Unsupported,
}

const IMAGE_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "bmp", "svg", "ico", "tif", "tiff",
];

/// 按扩展名看是不是图片。
pub fn is_image_path(path: &str) -> bool {
    path.rsplit_once('.')
        .is_some_and(|(_, ext)| IMAGE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

fn url_host(rest: &str) -> String {
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    host.rsplit('@').next().unwrap_or(host).to_string()
}

/// 图片 `src` 去哪儿取。
pub fn classify_chat_image_src(src: &str, cwd: &Path) -> ChatImageSrc {
    let src = src.trim();
    if let Some(rest) = src.strip_prefix("https://") {
        return ChatImageSrc::RemoteHttps {
            url: src.to_string(),
            host: url_host(rest),
        };
    }
    if let Some(rest) = src.strip_prefix("http://") {
        return ChatImageSrc::RemoteHttp {
            url: src.to_string(),
            host: url_host(rest),
        };
    }
    match super::classify_message_link(src, cwd) {
        super::MessageLinkTarget::File { path, .. }
            if is_image_path(&path.to_string_lossy()) && !foreign_network_path(&path, cwd) =>
        {
            ChatImageSrc::Local(path)
        }
        _ => ChatImageSrc::Unsupported,
    }
}

/// 网络共享路径（`\\host\share\…`、`//host/share/…`）自动读盘会在 Windows 上发起 SMB 连接
/// （连带交出 NTLM 凭据），正文里写一张图就能触发。只放行与会话工作目录同一个共享的（WSL 项目的
/// cwd 本身就是 `\\wsl.localhost\…`）。正文图片、文件链接与路径候选核对共用这一条。
pub fn foreign_network_path(path: &Path, cwd: &Path) -> bool {
    mt_core::path_key::is_foreign_share(&path.to_string_lossy(), &cwd.to_string_lossy())
}

/// 从 `s` 开头解析一张 `![alt](src "title")`，返回图片与吃掉的字节数。
fn parse_image(s: &str) -> Option<(String, String, usize)> {
    let rest = s.strip_prefix("![")?;
    let alt_end = rest.find("](")?;
    let alt = &rest[..alt_end];
    if alt.contains(['[', ']']) {
        return None;
    }
    let after = &rest[alt_end + 2..];
    let close = after.find(')')?;
    let inner = after[..close].trim();
    // 可选的 `"title"`
    let src = match inner.split_once(char::is_whitespace) {
        Some((src, title)) if title.trim_start().starts_with(['"', '\'']) => src,
        Some(_) => return None,
        None => inner,
    };
    let src = src.trim_start_matches('<').trim_end_matches('>');
    if src.is_empty() {
        return None;
    }
    let used = 2 + alt_end + 2 + close + 1;
    Some((alt.to_string(), src.to_string(), used))
}

/// 一行是不是只由一到几张图片组成；是就返回它们。
fn parse_image_line(line: &str) -> Option<Vec<MdImageRef>> {
    let mut rest = line.trim();
    if rest.is_empty() {
        return None;
    }
    let mut images = Vec::new();
    while !rest.is_empty() {
        if let Some(linked) = rest.strip_prefix('[') {
            // `[![alt](src)](href)`
            let (alt, src, used) = parse_image(linked)?;
            let after = linked[used..].strip_prefix("](")?;
            let close = after.find(')')?;
            let href = after[..close].trim().to_string();
            images.push(MdImageRef {
                alt,
                src,
                href: (!href.is_empty()).then_some(href),
            });
            rest = after[close + 1..].trim_start();
        } else {
            let (alt, src, used) = parse_image(rest)?;
            images.push(MdImageRef {
                alt,
                src,
                href: None,
            });
            rest = rest[used..].trim_start();
        }
    }
    (!images.is_empty()).then_some(images)
}

/// 一行是不是 ```mermaid 围栏的开头（`~~~mermaid` 同理），返回围栏记号。
fn mermaid_fence_open(line: &str) -> Option<&'static str> {
    let t = line.trim();
    for mark in ["```", "~~~"] {
        if let Some(info) = t.strip_prefix(mark)
            && info.trim().eq_ignore_ascii_case("mermaid")
        {
            return Some(mark);
        }
    }
    None
}

/// 把正文按独占一行的图片与 ```mermaid 围栏切开；都没有时返回 `None`（照旧整段一个 TextView）。
/// 别的代码围栏里的不算；没闭合的 mermaid 围栏留在文字里。相邻的图片行并成一组（画廊里按组左右切换）。
pub fn split_standalone_images(markdown: &str) -> Option<Vec<MessageSegment>> {
    let mut segments: Vec<MessageSegment> = Vec::new();
    let mut text = String::new();
    let mut in_fence = false;
    let mut found = false;
    let lines: Vec<&str> = markdown.split_inclusive('\n').collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        i += 1;
        let trimmed = line.trim_start();
        if !in_fence && let Some(mark) = mermaid_fence_open(line) {
            // 收尾围栏：同一种记号、至少三个、整行只有它
            let mark_char = if mark == "```" { '`' } else { '~' };
            let close = lines[i..].iter().position(|l| {
                let t = l.trim();
                t.len() >= 3 && t.chars().all(|c| c == mark_char)
            });
            if let Some(rel) = close {
                let body: String = lines[i..i + rel].concat();
                let fence: String = lines[i - 1..i + rel + 1].concat();
                i += rel + 1;
                found = true;
                if !text.trim().is_empty() {
                    segments.push(MessageSegment::Text(std::mem::take(&mut text)));
                } else {
                    text.clear();
                }
                segments.push(MessageSegment::Mermaid {
                    code: body.trim_end().to_string(),
                    fence: fence.trim_end().to_string(),
                });
                continue;
            }
        }
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            text.push_str(line);
            continue;
        }
        let images = (!in_fence).then(|| parse_image_line(line)).flatten();
        let Some(images) = images else {
            text.push_str(line);
            continue;
        };
        found = true;
        if !text.trim().is_empty() {
            segments.push(MessageSegment::Text(std::mem::take(&mut text)));
        } else {
            text.clear();
        }
        match segments.last_mut() {
            Some(MessageSegment::Images(group)) => group.extend(images),
            _ => segments.push(MessageSegment::Images(images)),
        }
    }
    if !found {
        return None;
    }
    if !text.trim().is_empty() {
        segments.push(MessageSegment::Text(text));
    }
    Some(segments)
}

/// 流式中的切法（R3#20）：只切**已经收尾的行**（后面跟了换行）里的独占一行图片与闭合的
/// mermaid 围栏；还在写的最后一行接在最后一段文字后面（没有文字段时自成一段）。
///
/// 已收尾的部分只会在末尾长，所以前面各段的下标不会变：渲染层按下标给每段文字配
/// `TextView`，正在长的那段一直是同一个，流式淡入不被打断。
pub fn split_streaming_images(markdown: &str) -> Option<Vec<MessageSegment>> {
    let settled_len = markdown.rfind('\n').map(|i| i + 1)?;
    let (settled, tail) = markdown.split_at(settled_len);
    let mut segments = split_standalone_images(settled)?;
    if !tail.is_empty() {
        match segments.last_mut() {
            Some(MessageSegment::Text(text)) => text.push_str(tail),
            _ => segments.push(MessageSegment::Text(tail.to_string())),
        }
    }
    Some(segments)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(alt: &str, src: &str) -> MdImageRef {
        MdImageRef {
            alt: alt.into(),
            src: src.into(),
            href: None,
        }
    }

    #[test]
    fn no_standalone_images_keeps_one_segment() {
        assert_eq!(split_standalone_images("hello ![x](a.png) inline"), None);
        assert_eq!(split_standalone_images("```\n![x](a.png)\n```\n"), None);
        assert_eq!(split_standalone_images("plain text"), None);
    }

    #[test]
    fn splits_text_and_image_groups() {
        let md = "Before\n\n![shot](out/a.png)\n![two](b.png \"t\") [![three](c.png)](https://x.y)\n\nAfter\n";
        let segs = split_standalone_images(md).expect("有独占一行的图片");
        assert_eq!(
            segs,
            vec![
                MessageSegment::Text("Before\n\n".into()),
                MessageSegment::Images(vec![
                    image("shot", "out/a.png"),
                    image("two", "b.png"),
                    MdImageRef {
                        alt: "three".into(),
                        src: "c.png".into(),
                        href: Some("https://x.y".into())
                    },
                ]),
                MessageSegment::Text("\nAfter\n".into()),
            ]
        );
    }

    #[test]
    fn mermaid_fences_become_their_own_segment() {
        let md = "图：\n```mermaid\ngraph TD\n  A-->B\n```\n结束\n";
        let segs = split_standalone_images(md).expect("有 mermaid 围栏");
        assert_eq!(
            segs,
            vec![
                MessageSegment::Text("图：\n".into()),
                MessageSegment::Mermaid {
                    code: "graph TD\n  A-->B".into(),
                    fence: "```mermaid\ngraph TD\n  A-->B\n```".into(),
                },
                MessageSegment::Text("结束\n".into()),
            ]
        );
        // 没闭合的围栏、别的语言不切
        assert_eq!(split_standalone_images("```mermaid\ngraph TD\n"), None);
        assert_eq!(split_standalone_images("```rust\nfn a() {}\n```\n"), None);
    }

    #[test]
    fn streaming_splits_only_settled_lines() {
        // 图片那一行还在写（没有换行）：不切
        assert_eq!(split_streaming_images("看图：\n\n![shot](a.png)"), None);
        assert_eq!(split_streaming_images("![shot](a.pn"), None);
        // 那一行写完了：图片拎出来，后面正在写的半行接成最后一段文字
        assert_eq!(
            split_streaming_images("看图：\n\n![shot](a.png)\n继续写"),
            Some(vec![
                MessageSegment::Text("看图：\n\n".into()),
                MessageSegment::Images(vec![image("shot", "a.png")]),
                MessageSegment::Text("继续写".into()),
            ])
        );
        // 已收尾的文字段与正在写的半行并成同一段（下标不变）
        assert_eq!(
            split_streaming_images("![shot](a.png)\n第一行\n第二"),
            Some(vec![
                MessageSegment::Images(vec![image("shot", "a.png")]),
                MessageSegment::Text("第一行\n第二".into()),
            ])
        );
        // 刚写完图片行、后面还没字：只有图片段
        assert_eq!(
            split_streaming_images("![shot](a.png)\n"),
            Some(vec![MessageSegment::Images(vec![image("shot", "a.png")])])
        );
        // 还没闭合的代码围栏里的图片行不切
        assert_eq!(split_streaming_images("```\n![x](a.png)\n"), None);
    }

    #[test]
    fn streaming_segment_indices_only_grow_at_the_end() {
        let full =
            "前言\n\n![a](a.png)\n![b](b.png)\n\n中段\n```mermaid\ngraph TD\n  A-->B\n```\n尾巴";
        let mut prev: Vec<MessageSegment> = Vec::new();
        for end in (0..=full.len()).filter(|i| full.is_char_boundary(*i)) {
            let Some(segs) = split_streaming_images(&full[..end]) else {
                continue;
            };
            // 前面已经出现过的段：种类不变（文字段只会变长、图片组只会多图）
            for (i, old) in prev.iter().enumerate().take(segs.len().saturating_sub(1)) {
                let same_kind = matches!(
                    (old, &segs[i]),
                    (MessageSegment::Text(_), MessageSegment::Text(_))
                        | (MessageSegment::Images(_), MessageSegment::Images(_))
                        | (
                            MessageSegment::Mermaid { .. },
                            MessageSegment::Mermaid { .. }
                        )
                );
                assert!(
                    same_kind || i + 1 == prev.len(),
                    "第 {i} 段变了种类：{old:?} → {:?}",
                    segs[i]
                );
            }
            prev = segs;
        }
        assert_eq!(prev, split_standalone_images(full).unwrap());
    }

    #[test]
    fn classify_sources() {
        let cwd = Path::new("/proj");
        assert_eq!(
            classify_chat_image_src("shots/a.PNG", cwd),
            ChatImageSrc::Local(PathBuf::from("/proj/shots/a.PNG"))
        );
        assert_eq!(
            classify_chat_image_src("https://user@img.example.com:8443/x.png?q", cwd),
            ChatImageSrc::RemoteHttps {
                url: "https://user@img.example.com:8443/x.png?q".into(),
                host: "img.example.com:8443".into()
            }
        );
        assert!(matches!(
            classify_chat_image_src("http://a.b/c.png", cwd),
            ChatImageSrc::RemoteHttp { .. }
        ));
        assert_eq!(
            classify_chat_image_src("data:image/png;base64,AAAA", cwd),
            ChatImageSrc::Unsupported
        );
        assert_eq!(
            classify_chat_image_src("notes.txt", cwd),
            ChatImageSrc::Unsupported
        );
    }

    #[cfg(windows)]
    #[test]
    fn unc_images_only_under_the_session_cwd() {
        let wsl = Path::new("\\\\wsl.localhost\\Ubuntu\\home\\u\\proj");
        assert!(matches!(
            classify_chat_image_src("shots/a.png", wsl),
            ChatImageSrc::Local(_)
        ));
        assert_eq!(
            classify_chat_image_src("\\\\evil\\share\\x.png", Path::new("D:\\proj")),
            ChatImageSrc::Unsupported
        );
        assert_eq!(
            classify_chat_image_src("//evil.host/share/x.png", Path::new("D:\\proj")),
            ChatImageSrc::Unsupported
        );
        assert_eq!(
            classify_chat_image_src("/\\evil\\share\\x.png", Path::new("D:\\proj")),
            ChatImageSrc::Unsupported,
            "斜杠混写 Windows 照样当网络路径"
        );
    }
}
