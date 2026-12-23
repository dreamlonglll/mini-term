//! 不可信 Markdown 的清洗:远程文档预览与 AI 会话正文共用一套。按渲染器同一份
//! GFM AST 定位节点、按源码区间替换,反复重解析到不动点;收敛不了整篇退成可见
//! 代码块。[`sanitize_session_markdown`] 经 `file_viewer` 再导出给会话面板用。

use markdown::{ParseOptions, mdast::Node as MarkdownNode};

use super::markdown::{MarkdownReplacement, markdown_replacement};
use super::md_parse::parse_markdown;

fn remote_markdown_url_allowed(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
        || lower.starts_with("tel:")
        || lower.starts_with('#')
}

/// 会话正文里显式 Markdown 链接的本地目标：相对 / 绝对路径（可带 `#L3` / `:12:3`）与本机 `file:`。
/// 点了才走会话面板的路径链接逻辑（存在就打开、跳行，不存在提示），不会自动发任何请求；图片照旧只留
/// alt。网络共享（`\\host\share`、`//host/share`、`file://host/…`）不放行：点一下就会去 stat，Windows
/// 上会连 SMB、交出 NTLM 凭据。其它协议（`javascript:` 等）照旧剥成纯文本。
fn session_local_link_allowed(url: &str) -> bool {
    let lower = url
        .trim()
        .to_ascii_lowercase()
        .replace("%5c", "\\")
        .replace("%2f", "/");
    if lower.is_empty() {
        return false;
    }
    let path = match lower.strip_prefix("file:") {
        Some(rest) => {
            // `file:///D:/x`、`file://localhost/x`、`file:/x`：只认本机
            let rest = match rest.strip_prefix("//") {
                Some(after) => match after.strip_prefix("localhost") {
                    Some(local) => local,
                    None if after.starts_with('/') => after,
                    None => return false,
                },
                None => rest,
            };
            rest.to_string()
        }
        None => {
            // 别的协议一律不放行（一个字母的是 Windows 盘符）
            let scheme_like = lower.split_once(':').is_some_and(|(scheme, _)| {
                scheme.len() > 1
                    && scheme
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_alphabetic())
                    && scheme
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
            });
            if scheme_like {
                return false;
            }
            lower
        }
    };
    let network_share = ["\\\\", "//", "\\/", "/\\"]
        .iter()
        .any(|prefix| path.starts_with(prefix));
    !network_share
}

/// 链接放行口径：远程文档只放网址；会话正文另放本地文件链接（[`session_local_link_allowed`]）。
#[derive(Clone, Copy)]
enum LinkPolicy {
    Remote,
    Session,
}

impl LinkPolicy {
    fn allows(self, url: &str) -> bool {
        remote_markdown_url_allowed(url)
            || matches!(self, Self::Session) && session_local_link_allowed(url)
    }
}

const MAX_UNTRUSTED_MARKDOWN_SANITIZE_PASSES: usize = 4;

fn markdown_plain_text(node: &MarkdownNode) -> String {
    match node {
        MarkdownNode::Image(image) => image.alt.clone(),
        MarkdownNode::ImageReference(image) => image.alt.clone(),
        _ => node
            .children()
            .map(|children| {
                children.iter().fold(String::new(), |mut text, child| {
                    text.push_str(&markdown_plain_text(child));
                    text
                })
            })
            .unwrap_or_else(|| node.to_string()),
    }
}

fn markdown_safe_plain_label(value: &str, fallback: &str) -> String {
    if value.trim().is_empty() {
        return fallback.into();
    }
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        if ch.is_ascii_punctuation() {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

/// Turn an untrusted raw-HTML AST node into visible Markdown text. Escape every
/// ASCII punctuation character so a second GFM parse cannot recreate either an
/// `mdast::Html` node or Markdown links/images hidden inside an attribute value.
/// Backslash escapes render as the original punctuation, preserving readable
/// source without giving the replacement any active Markdown syntax.
fn inert_markdown_html_source(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        if ch.is_ascii_punctuation() {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

#[cfg(test)]
fn collect_untrusted_markdown_replacements(
    node: &MarkdownNode,
    replacements: &mut Vec<MarkdownReplacement>,
) {
    collect_markdown_replacements(node, LinkPolicy::Remote, replacements);
}

fn collect_markdown_replacements(
    node: &MarkdownNode,
    policy: LinkPolicy,
    replacements: &mut Vec<MarkdownReplacement>,
) {
    match node {
        MarkdownNode::Link(link) if !policy.allows(&link.url) => {
            let label = markdown_safe_plain_label(&markdown_plain_text(node), "link");
            if let Some(replacement) = markdown_replacement(node, label) {
                replacements.push(replacement);
            }
            return;
        }
        MarkdownNode::Image(image) => {
            let alt = markdown_safe_plain_label(&image.alt, "image");
            if let Some(replacement) = markdown_replacement(node, alt) {
                replacements.push(replacement);
            }
            return;
        }
        MarkdownNode::ImageReference(image) => {
            let alt = markdown_safe_plain_label(&image.alt, "image");
            if let Some(replacement) = markdown_replacement(node, alt) {
                replacements.push(replacement);
            }
            return;
        }
        MarkdownNode::Definition(definition) if !policy.allows(&definition.url) => {
            if let Some(replacement) = markdown_replacement(node, String::new()) {
                replacements.push(replacement);
            }
            return;
        }
        MarkdownNode::Html(html) => {
            if let Some(replacement) =
                markdown_replacement(node, inert_markdown_html_source(&html.value))
            {
                replacements.push(replacement);
            }
            return;
        }
        _ => {}
    }

    if let Some(children) = node.children() {
        for child in children {
            collect_markdown_replacements(child, policy, replacements);
        }
    }
}

#[cfg(test)]
fn collect_remote_markdown_replacements(
    node: &MarkdownNode,
    replacements: &mut Vec<MarkdownReplacement>,
) {
    collect_untrusted_markdown_replacements(node, replacements);
}

fn markdown_as_indented_code(source: &str) -> String {
    source
        .split('\n')
        .map(|line| format!("    {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn apply_markdown_replacements(source: &str, mut replacements: Vec<MarkdownReplacement>) -> String {
    replacements.sort_unstable_by_key(|replacement| std::cmp::Reverse(replacement.start));

    let mut sanitized = source.to_string();
    let mut next_start = source.len();
    for replacement in replacements {
        if replacement.end > next_start
            || replacement.start > replacement.end
            || source.get(replacement.start..replacement.end).is_none()
        {
            continue;
        }
        sanitized.replace_range(replacement.start..replacement.end, &replacement.value);
        next_start = replacement.start;
    }
    sanitized
}

/// Keep reparsing transformed Markdown until the renderer's own GFM grammar
/// sees no disallowed nodes. Escaping an HTML block can change the following
/// indented block into active Markdown, so a single AST generation is not a
/// sufficient security boundary.
fn sanitize_untrusted_markdown_with_pass_limit(
    source: &str,
    policy: LinkPolicy,
    pass_limit: usize,
) -> String {
    let mut sanitized = source.to_string();
    for _ in 0..pass_limit {
        let Some(ast) = parse_markdown(&sanitized, &ParseOptions::gfm()) else {
            return markdown_as_indented_code(source);
        };
        let mut replacements = Vec::new();
        collect_markdown_replacements(&ast, policy, &mut replacements);
        if replacements.is_empty() {
            return sanitized;
        }
        sanitized = apply_markdown_replacements(&sanitized, replacements);
    }

    // A transformed document is safe to render only after reparsing proves it
    // has no active replacements. If the bounded loop cannot establish that
    // fixed point, keep the original source visible as inert code.
    markdown_as_indented_code(source)
}

fn sanitize_untrusted_markdown(source: &str, policy: LinkPolicy) -> String {
    sanitize_untrusted_markdown_with_pass_limit(
        source,
        policy,
        MAX_UNTRUSTED_MARKDOWN_SANITIZE_PASSES,
    )
}

/// Remote rich-text is untrusted input from another machine. Parse with the
/// same GFM AST used by `TextView::markdown`, then replace disallowed links,
/// images, and reference definitions by source byte range. Every real raw-HTML
/// node becomes visible inert source; AST positions keep fenced/indented/inline
/// code byte-for-byte out of scope.
pub(super) fn sanitize_remote_markdown(source: &str) -> String {
    sanitize_untrusted_markdown(source, LinkPolicy::Remote)
}

/// AI session logs are untrusted rich text and share the process-wide preview
/// HTTP client. Preserve Markdown formatting and explicit Markdown links, turn
/// every image into plain alt text, and make raw HTML visible but inert so
/// opening a history entry cannot read local files or issue background network
/// requests.
///
/// 与远程文档不同，会话正文里指向本地文件的显式链接（相对 / 绝对路径、本机 `file:`）保留成链接：
/// 只在点击时由会话面板按路径链接处理（B5 E2E：`[doc](docs/a.md#L3)` 被剥成纯文本点不了）。
pub fn sanitize_session_markdown(source: &str) -> String {
    sanitize_untrusted_markdown(source, LinkPolicy::Session)
}

#[cfg(test)]
#[path = "sanitize_tests.rs"]
mod tests;
