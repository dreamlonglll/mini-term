//! GUI 会话输入框贴图纯逻辑（对标 T3 Code）：
//! - 图片格式魔数识别（`packages/shared/src/image.ts::imageMimeTypeFromBytes`）与附件分类；
//! - 尺寸缩放计算（`IMAGE_ATTACHMENT_MAX_EDGE = 2000`）与分级压缩阶梯；
//! - 字节级内容指纹（截图连贴去重，避免重复落盘与重复发送）；
//! - `CF_HTML` 剪贴板图文分类与粘贴决策（区分浏览器「复制图片」、QQ/微信图文混排、
//!   Word/Excel/WPS 富文本带文字快照、`Ctrl+Shift+V` 纯文本粘贴）；
//! - 单行 / 多行本地图片路径与 `file://` URI 解析；
//! - 单条消息图片数量上限（100）与总字节上限（80 MiB）校验。

use std::ops::Range;
use std::path::{Path, PathBuf};

use super::model::MessageAttachment;

/// Anthropic 在多图会话（>20 张）里会拒绝长边超过 2000px 的图片，且运行中插话会原样转发
/// （对齐 t3code `IMAGE_ATTACHMENT_MAX_EDGE`）。
pub const IMAGE_ATTACHMENT_MAX_EDGE: u32 = 2000;

/// 单张图片发送字节上限：10 MiB（对齐 t3code `PROVIDER_SEND_TURN_MAX_IMAGE_BYTES`）。
pub const MAX_IMAGE_ATTACHMENT_BYTES: u64 = 10 * 1024 * 1024;

/// 单条消息内全部图片附件总大小上限：80 MiB（对齐 t3code `PROVIDER_SEND_TURN_MAX_TOTAL_IMAGE_BYTES`）。
pub const MAX_TOTAL_IMAGE_ATTACHMENT_BYTES: u64 = 80 * 1024 * 1024;

/// 允许尝试解码 / 压缩的源图片大小上限：50 MiB，防止解码超大原图引发 OOM
/// （对齐 t3code `MAX_COMPRESSIBLE_SOURCE_BYTES`）。
pub const MAX_COMPRESSIBLE_IMAGE_SOURCE_BYTES: u64 = 50 * 1024 * 1024;

/// 单条消息最多附加的图片数量（含正在后台准备中的占位槽位，对齐 t3code `PROVIDER_SEND_TURN_MAX_ATTACHMENTS`）。
pub const MAX_IMAGE_ATTACHMENTS_PER_MESSAGE: usize = 100;

/// 超出单图字节上限时尝试的 JPEG 压缩质量阶梯（对齐 t3code `QUALITY_STEPS`）。
pub const JPEG_QUALITY_STEPS: [u8; 4] = [92, 85, 78, 68];

/// 仅降质量仍超限时继续按比例缩小的阶梯（对齐 t3code `FALLBACK_SCALE_STEPS`）。
pub const FALLBACK_SCALE_STEPS: [f64; 2] = [0.75, 0.55];

// ─── 1. 格式魔数识别与附件分类 ────────────────────────────────────────

/// 附件文件按扩展名的归类（对齐 t3code `classifyComposerAttachmentFile`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageIntakeKind {
    /// 支持直接发送或无损转 PNG 的光栅图片（PNG / JPEG / JFIF / GIF / WebP / BMP / TIFF / ICO）。
    RasterImage,
    /// SVG 或非图片文件：走 `@file` 行内文件引用，绝不当光栅图发给视觉 API。
    FileReference,
    /// 已知但当前无法解码发给模型的专有/相机图像格式（如 HEIC / HEIF / PSD / RAW 等）。
    UnsupportedImage,
}

/// 根据文件路径扩展名判断该附件如何入列。
pub fn classify_attachment_path(path: &Path) -> ImageIntakeKind {
    let Some(ext) = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
    else {
        return ImageIntakeKind::FileReference;
    };
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "jfif" | "gif" | "webp" | "bmp" | "tif" | "tiff" | "ico" => {
            ImageIntakeKind::RasterImage
        }
        "heic" | "heif" | "avif" | "psd" | "cr2" | "nef" | "arw" | "raw" | "rw2" | "orf"
        | "raf" => ImageIntakeKind::UnsupportedImage,
        // SVG 与普通代码/文档一样走文件引用（agent 可直接读 SVG XML，且视觉 API 不收 image/svg+xml）
        _ => ImageIntakeKind::FileReference,
    }
}

/// 路径是否为支持附加的光栅图片扩展名（包含 `.jfif`）。
pub fn is_supported_raster_image_path(path: &Path) -> bool {
    classify_attachment_path(path) == ImageIntakeKind::RasterImage
}

/// 按真实文件头魔数（Magic Bytes）识别模型支持的四种标准图片 MIME
/// （对齐 t3code `packages/shared/src/image.ts::imageMimeTypeFromBytes`）。
///
/// 视觉 API（Claude / Gemini / Pi 等）在声明 `media_type` 与实际字节不符时会直接 400 拒收，
/// 且坏图片会留在会话历史里污染后续请求，因此驱动侧必须以真实字节头为准。
pub fn image_mime_from_bytes(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && bytes[..8] == [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a] {
        return Some("image/png");
    }
    if bytes.len() >= 3 && bytes[..3] == [0xff, 0xd8, 0xff] {
        return Some("image/jpeg");
    }
    if bytes.len() >= 6 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}

/// 标准视觉 MIME 对应的规范文件扩展名（不含点）。
pub fn image_ext_for_mime(mime: &str) -> Option<&'static str> {
    match mime.to_ascii_lowercase().as_str() {
        "image/png" => Some("png"),
        "image/jpeg" | "image/jpg" => Some("jpg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        _ => None,
    }
}

/// 仅按扩展名猜测四大标准视觉 MIME。
pub fn image_mime_from_path(path: &Path) -> Option<&'static str> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())?;
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" | "jfif" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

/// 驱动发图时的最终 MIME：真实文件头魔数优先，认不出再回退扩展名，最终兜底 `image/png`。
pub fn detect_image_mime(bytes: &[u8], path: &Path) -> &'static str {
    image_mime_from_bytes(bytes)
        .or_else(|| image_mime_from_path(path))
        .unwrap_or("image/png")
}

// ─── 2. 尺寸缩放与分级压缩阶梯 ────────────────────────────────────────

/// 计算将 `(width, height)` 等比缩放到长边不超过 `max_edge` 的目标尺寸；
/// 原图已满足上限（或尺寸无效为 0）时返回 `None`。
/// 对齐 t3code `packages/client-runtime/src/imageAttachmentSize.ts::fitImageAttachmentSize`。
pub fn fit_image_attachment_size(width: u32, height: u32, max_edge: u32) -> Option<(u32, u32)> {
    if width == 0 || height == 0 || max_edge == 0 {
        return None;
    }
    let longest = width.max(height);
    if longest <= max_edge {
        return None;
    }
    let scale = max_edge as f64 / longest as f64;
    let w = ((width as f64 * scale).round() as u32).clamp(1, max_edge);
    let h = ((height as f64 * scale).round() as u32).clamp(1, max_edge);
    Some((w, h))
}

/// 生成超字节上限时的目标长边尝试序列（对齐 t3code `reencodeWithinBudget`）：
/// - `resize == true`：以 `min(2000, longest)` 为基准，依次尝试 `1.0x / 0.75x / 0.55x`；
/// - `resize == false`：先按原尺寸 `1.0x / 0.75x / 0.55x` 尝试，若原图长边 > 2000 且仍超限，
///   继续追加 `2000 * [1.0, 0.75, 0.55]` 中严格更小的档位。
pub fn compression_target_edges(width: u32, height: u32, resize: bool) -> Vec<u32> {
    let original = width.max(height);
    if original == 0 {
        return Vec::new();
    }
    let base = if resize {
        IMAGE_ATTACHMENT_MAX_EDGE.min(original)
    } else {
        original
    };
    let mut edges: Vec<u32> = [1.0, FALLBACK_SCALE_STEPS[0], FALLBACK_SCALE_STEPS[1]]
        .into_iter()
        .map(|s| ((base as f64 * s).round() as u32).max(1))
        .collect();
    edges.dedup();
    if !resize && original > IMAGE_ATTACHMENT_MAX_EDGE {
        for s in [1.0, FALLBACK_SCALE_STEPS[0], FALLBACK_SCALE_STEPS[1]] {
            let candidate = ((IMAGE_ATTACHMENT_MAX_EDGE as f64 * s).round() as u32).max(1);
            if candidate < *edges.last().unwrap_or(&u32::MAX) {
                edges.push(candidate);
            }
        }
    }
    edges
}

// ─── 3. 字节级内容指纹（剪贴板连贴去重） ──────────────────────────────

/// 图片字节级内容指纹（长度 + 双 64 位独立流哈希），用于区分「连贴两次同一张截图」与
/// 「同尺寸不同像素的两张截图」（对齐 t3code `rememberComposerImageBytes`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImageContentFingerprint {
    pub size_bytes: u64,
    pub hash_a: u64,
    pub hash_b: u64,
}

/// 计算图片字节内容指纹（确定性、零外部依赖、单趟线性扫描）。
pub fn fingerprint_image_bytes(bytes: &[u8]) -> ImageContentFingerprint {
    // 两条不同初值与素数乘子的 FNV-1a + 末尾雪崩混合，128 位哈希 + 字节长度
    let mut a: u64 = 0xcbf29ce484222325;
    let mut b: u64 = 0x84222325cbf29ce4;
    for &byte in bytes {
        a ^= byte as u64;
        a = a.wrapping_mul(0x00000100000001b3);
        b ^= (byte as u64).wrapping_add(0x9e);
        b = b.wrapping_mul(0x9e3779b97f4a7c15);
    }
    a ^= a >> 33;
    a = a.wrapping_mul(0xff51afd7ed558ccd);
    a ^= a >> 33;
    b ^= b >> 30;
    b = b.wrapping_mul(0xbf58476d1ce4e5b9);
    b ^= b >> 27;
    ImageContentFingerprint {
        size_bytes: bytes.len() as u64,
        hash_a: a,
        hash_b: b,
    }
}

// ─── 4. `CF_HTML` 剪贴板图文分类与粘贴决策 ───────────────────────────

/// 剪贴板 HTML 里的图文构成（对齐 t3code `clipboardHtmlImageContent`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipboardHtmlImageContent {
    /// HTML 里不含 `<img>`（例如 Word / Excel / WPS / 网页复制纯文字，即使附带了 `CF_DIB` 快照）。
    None,
    /// HTML 里只有 `<img>`、没有可见文本（例如浏览器右键「复制图片」）。
    OnlyImage,
    /// HTML 里同时有 `<img>` 和可见文本（例如 QQ / 微信复制图文混排消息）。
    ImageAndText,
}

/// 分析剪贴板 HTML（兼容 Windows `CF_HTML` 头部与 `<!--StartFragment-->` 标记）是否含图与文本。
pub fn classify_clipboard_html(raw_html: &str) -> ClipboardHtmlImageContent {
    if raw_html.trim().is_empty() {
        return ClipboardHtmlImageContent::None;
    }
    let fragment = extract_cf_html_fragment(raw_html);
    let mut has_img = false;
    let mut visible_text = String::new();
    let bytes = fragment.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'<' {
            // HTML 注释 <!-- ... -->
            if fragment[i..].starts_with("<!--") {
                if let Some(end) = fragment[i + 4..].find("-->") {
                    i = i + 4 + end + 3;
                    continue;
                }
                break;
            }
            let Some(close_rel) = find_tag_end(&fragment[i..]) else {
                break;
            };
            let tag_inner = fragment[i + 1..i + close_rel].trim();
            let tag_name = tag_inner
                .split(|c: char| c.is_ascii_whitespace() || c == '/')
                .next()
                .unwrap_or("");
            if tag_name.eq_ignore_ascii_case("img") {
                has_img = true;
            } else if matches!(
                tag_name.to_ascii_lowercase().as_str(),
                "style" | "script" | "head" | "title"
            ) {
                // 跳过整个块内容直至闭合标签
                let close_tag = format!("</{}", tag_name.to_ascii_lowercase());
                let after = i + close_rel + 1;
                if let Some(pos) = find_ascii_case_insensitive(&fragment[after..], &close_tag) {
                    let close_start = after + pos;
                    if let Some(end_rel) = fragment[close_start..].find('>') {
                        i = close_start + end_rel + 1;
                        continue;
                    }
                }
                i = bytes.len();
                continue;
            }
            i += close_rel + 1;
            continue;
        }
        // 收集标签外文本直到下一个 `<`
        let next_lt = fragment[i..].find('<').map_or(bytes.len(), |rel| i + rel);
        visible_text.push_str(&fragment[i..next_lt]);
        i = next_lt;
    }

    if !has_img {
        return ClipboardHtmlImageContent::None;
    }
    if has_visible_html_text(&visible_text) {
        ClipboardHtmlImageContent::ImageAndText
    } else {
        ClipboardHtmlImageContent::OnlyImage
    }
}

/// Windows `CF_HTML` 带有 `Version:0.9\r\nStartHTML:...` 头部和 `<!--StartFragment-->...<!--EndFragment-->`
/// 标记；优先截取 Fragment 区间，避免头部元数据被当成可见文字。
fn extract_cf_html_fragment(raw: &str) -> &str {
    const START_MARK: &str = "<!--StartFragment-->";
    const END_MARK: &str = "<!--EndFragment-->";
    if let Some(start) = raw.find(START_MARK) {
        let content_start = start + START_MARK.len();
        if let Some(end_rel) = raw[content_start..].find(END_MARK) {
            return &raw[content_start..content_start + end_rel];
        }
        return &raw[content_start..];
    }
    // 有些来源有 CF_HTML 头部但没写注释标记：从第一个 `<` 开始，避开 Version/StartHTML 行
    if raw.starts_with("Version:")
        && let Some(lt) = raw.find('<')
    {
        return &raw[lt..];
    }
    raw
}

/// 找标签闭合 `>`（跳过单/双引号属性值里的 `>`）。
fn find_tag_end(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut quote: Option<u8> = None;
    for (idx, &b) in bytes.iter().enumerate().skip(1) {
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Some(idx),
            None => {}
        }
    }
    None
}

fn find_ascii_case_insensitive(haystack: &str, needle_lower: &str) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() || h.len() < n.len() {
        return None;
    }
    for i in 0..=h.len() - n.len() {
        if h[i..i + n.len()]
            .iter()
            .zip(n.iter())
            .all(|(&a, &b)| a.to_ascii_lowercase() == b)
        {
            return Some(i);
        }
    }
    None
}

/// 忽略普通空白和 HTML 空格实体（`&nbsp;` / `&#160;` / `&#xa0;` / `\u{feff}`）后是否还有可见文字。
fn has_visible_html_text(raw: &str) -> bool {
    let mut s = raw;
    while !s.is_empty() {
        if let Some(rest) = s
            .strip_prefix("&nbsp;")
            .or_else(|| s.strip_prefix("&NBSP;"))
            .or_else(|| s.strip_prefix("&#160;"))
            .or_else(|| s.strip_prefix("&#xA0;"))
            .or_else(|| s.strip_prefix("&#xa0;"))
            .or_else(|| s.strip_prefix("&ensp;"))
            .or_else(|| s.strip_prefix("&emsp;"))
            .or_else(|| s.strip_prefix("&thinsp;"))
            .or_else(|| s.strip_prefix("&#8203;"))
        {
            s = rest;
            continue;
        }
        let mut chars = s.chars();
        let Some(ch) = chars.next() else {
            break;
        };
        if !ch.is_whitespace() && ch != '\u{feff}' && ch != '\u{200b}' {
            return true;
        }
        s = chars.as_str();
    }
    false
}

/// 剪贴板粘贴决策的输入摘要。
#[derive(Clone, Copy, Debug)]
pub struct ClipboardPasteInput<'a> {
    pub has_image: bool,
    pub plain_text: Option<&'a str>,
    /// `None` 表示剪贴板没有 HTML 格式；`Some(...)` 表示读到了 HTML 并已完成分类。
    pub html_image_content: Option<ClipboardHtmlImageContent>,
    /// 是否由「纯文本粘贴」快捷键（`Ctrl+Shift+V` / `Cmd+Shift+V`）触发。
    pub bypass_auto_attachment: bool,
    /// `plain_text` 本身就是一条或多条本地存在的图片路径。
    pub text_is_image_paths: bool,
}

/// 剪贴板中出现图片（及可能的伴随文本/HTML）时的粘贴路由结论。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipboardPasteDecision {
    /// 剪贴板里没有位图，交给后续文本路径 / 长粘贴 / 普通粘贴逻辑。
    NoImage,
    /// 只贴文本，不附图片（例如 `Ctrl+Shift+V`，或 Word/Excel/WPS 复制富文本附带的文字快照）。
    PlainTextOnly,
    /// 只附图片，不贴文本（纯截图、浏览器「复制图片」、文本仅是图片路径或图片 URL）。
    ImageOnly,
    /// 同时贴文本与附图片（QQ/微信图文混排、或无 HTML 元数据的双内容剪贴板）。
    TextAndImage,
}

/// 判定剪贴板位图与伴随文本该如何落入输入框
/// （对齐 t3code `shouldHandleComposerAttachmentPaste` + `imagesToAttachBesidePastedText`）。
pub fn decide_clipboard_image_paste(input: ClipboardPasteInput<'_>) -> ClipboardPasteDecision {
    let non_empty_text = input.plain_text.filter(|t| !t.trim().is_empty());

    // `Ctrl+Shift+V` / `Cmd+Shift+V` 有纯文本时始终按纯文本粘贴，忽略附带图片与自动折叠
    if input.bypass_auto_attachment && non_empty_text.is_some() {
        return ClipboardPasteDecision::PlainTextOnly;
    }

    if !input.has_image {
        return ClipboardPasteDecision::NoImage;
    }

    let Some(text) = non_empty_text else {
        return ClipboardPasteDecision::ImageOnly;
    };

    if input.text_is_image_paths {
        return ClipboardPasteDecision::ImageOnly;
    }

    match input.html_image_content {
        // Word / Excel / WPS / Pages 复制富文本时常附带一份文字渲染截图，HTML 中无 `<img>`：
        // 只保留文字，不把文字截图当成图片附件塞进去！
        Some(ClipboardHtmlImageContent::None) => ClipboardPasteDecision::PlainTextOnly,
        // 浏览器「复制图片」在 HTML 里只放了 `<img>`，纯文本通常是图片 URL：只附图片，不贴 URL！
        Some(ClipboardHtmlImageContent::OnlyImage) => ClipboardPasteDecision::ImageOnly,
        // QQ / 微信等聊天消息同时包含 `<img>` 和文字：文字和图片两样都要！
        Some(ClipboardHtmlImageContent::ImageAndText) => ClipboardPasteDecision::TextAndImage,
        // 剪贴板没有 HTML 元数据：若纯文本只是单行图片 URL（如部分浏览器复制图片），只附图片；
        // 否则（如非富文本来源或图文双通道剪贴板）保留文字与图片两样都要。
        None => {
            if is_single_line_image_url(text) {
                ClipboardPasteDecision::ImageOnly
            } else {
                ClipboardPasteDecision::TextAndImage
            }
        }
    }
}

/// 单行 `http(s)://...` 且路径看起来指向常见图片扩展名（无空白）——浏览器复制图片时常附带的 URL。
fn is_single_line_image_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return false;
    }
    let path_part = lower.split(['?', '#']).next().unwrap_or("");
    [
        ".png", ".jpg", ".jpeg", ".jfif", ".gif", ".webp", ".bmp", ".ico",
    ]
    .iter()
    .any(|ext| path_part.ends_with(ext))
}

// ─── 5. 剪贴板图片路径与 `file://` URI 解析 ──────────────────────────

/// 将 `file://` URI（兼容 `file:///C:/foo%20bar.png`、`file://localhost/...`、POSIX `file:///tmp/a.png`）
/// 解码为本地路径；非 `file://` 返回 `None`。
pub fn decode_file_uri_to_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    let rest = trimmed
        .strip_prefix("file://")
        .or_else(|| trimmed.strip_prefix("FILE://"))?;
    // 去掉可选主机名 localhost（保留 UNC `file://server/share` 的双斜杠处理）
    let without_host = if let Some(after_local) = rest.strip_prefix("localhost/") {
        format!("/{after_local}")
    } else if let Some(after_local) = rest.strip_prefix("LOCALHOST/") {
        format!("/{after_local}")
    } else {
        rest.to_string()
    };
    let decoded = percent_decode_utf8(&without_host)?;
    // Windows 盘符 URI：`file:///C:/dir/a.png` 解码成 `/C:/dir/a.png`，去掉前导 `/`
    let bytes = decoded.as_bytes();
    if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
        return Some(PathBuf::from(&decoded[1..]));
    }
    if decoded.is_empty() {
        None
    } else {
        Some(PathBuf::from(decoded))
    }
}

fn percent_decode_utf8(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = hex_val(bytes[i + 1])?;
            let lo = hex_val(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// 识别剪贴板纯文本中的单条或多条本地图片文件路径：
/// - 兼容单行与多行（每非空行都必须是存在的支持光栅图片文件，避免误吞夹杂路径的普通段落）；
/// - 兼容双引号 / 单引号包裹（Windows「复制文件地址」）；
/// - 兼容 `file://` URI。
pub fn parse_clipboard_image_paths(
    raw: &str,
    is_file: impl Fn(&Path) -> bool,
) -> Option<Vec<PathBuf>> {
    let lines: Vec<&str> = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() || lines.len() > MAX_IMAGE_ATTACHMENTS_PER_MESSAGE {
        return None;
    }
    let mut out = Vec::with_capacity(lines.len());
    for line in lines {
        let unquoted = line
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| line.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
            .unwrap_or(line);
        let path = decode_file_uri_to_path(unquoted).unwrap_or_else(|| PathBuf::from(unquoted));
        if is_supported_raster_image_path(&path) && is_file(&path) {
            out.push(path);
        } else {
            return None;
        }
    }
    Some(out)
}

// ─── 6. 总图片字节上限 & 纯文本粘贴快捷键 ────────────────────────────

/// 汇总草稿里全部图片附件的磁盘字节总数（读不到大小的按 0 算，缺图另由缺图检查挡下）。
pub fn total_image_attachment_bytes(
    attachments: &[MessageAttachment],
    file_size: impl Fn(&str) -> Option<u64>,
) -> u64 {
    attachments
        .iter()
        .filter_map(|a| match a {
            MessageAttachment::LocalImage { path, .. } => file_size(path),
            MessageAttachment::FileMention { .. } => None,
        })
        .fold(0u64, u64::saturating_add)
}

/// 当前总图片大小是否超过单条消息 80 MiB 上限。
pub const fn exceeds_total_image_bytes(total_bytes: u64) -> bool {
    total_bytes > MAX_TOTAL_IMAGE_ATTACHMENT_BYTES
}

/// 是否命中「以纯文本粘贴（跳过自动图片附件与长文本折叠）」快捷键：
/// macOS 为 `Cmd+Shift+V`，Windows / Linux 为 `Ctrl+Shift+V`（对齐 t3code `isPasteAsTextShortcut`）。
pub fn is_paste_as_text_shortcut(
    key: &str,
    control: bool,
    shift: bool,
    alt: bool,
    platform: bool,
    is_macos: bool,
) -> bool {
    key.eq_ignore_ascii_case("v")
        && shift
        && !alt
        && if is_macos {
            platform && !control
        } else {
            control && !platform
        }
}

// ─── 7. 异步贴图期间的粘贴位置锚点追踪（对齐 t3code `composerAttachmentInsertion.ts`） ───

/// 单次粘贴/拖入/选图动作在后台图片准备期间占住的文本插入锚点。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingInsertionAnchor {
    pub id: u64,
    /// 单调递增的捕获序号：早贴入的图片批次完成后会推动晚贴入批次的锚点前进，保证 `[Image #1] [Image #2]` 不乱序。
    pub order: u64,
    pub from: usize,
    pub to: usize,
    /// 若用户做了跨过粘贴点的大段替换/清空，锚点标记为失效，完成时安全回落到当前光标。
    pub lost: bool,
}

/// 追踪所有处于后台准备中（或等待 IME 组字结束）的图片插入锚点：
/// - 粘贴点之前插入/删除文字：锚点整体跟随平移；
/// - 在粘贴点处继续打字：锚点保持在新打文字之前（`Before ` + 贴图 + 打 `yaz` → `Before [Image #1] yaz`）；
/// - 同一批次多张图或连续多次粘贴：按 `order` 顺序依次推进，保证先后顺序严格一致；
/// - 跨过粘贴点的大段替换/删除：标记 `lost`，避免把 chip 插进错位或越界偏移。
#[derive(Clone, Debug, Default)]
pub struct PendingImageInsertionTracker {
    next_id: u64,
    next_order: u64,
    anchors: Vec<PendingInsertionAnchor>,
}

impl PendingImageInsertionTracker {
    pub fn is_empty(&self) -> bool {
        self.anchors.is_empty()
    }

    /// 捕获一次粘贴/选图触发时刻的光标或选区区间，返回锚点 id。
    pub fn capture(&mut self, range: Range<usize>) -> u64 {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.next_order = self.next_order.wrapping_add(1).max(1);
        let id = self.next_id;
        let from = range.start.min(range.end);
        let to = range.start.max(range.end);
        self.anchors.push(PendingInsertionAnchor {
            id,
            order: self.next_order,
            from,
            to,
            lost: false,
        });
        id
    }

    /// 响应一次由用户（或补全 / `@file` 插入）引起的输入框文本变更，按字符边界 diff 映射全部挂起锚点。
    pub fn on_text_edit(&mut self, old_text: &str, new_text: &str) {
        if self.anchors.is_empty() || old_text == new_text {
            return;
        }
        let (edit_start, edit_old_end, new_len) = compute_single_text_edit(old_text, new_text);
        for anchor in &mut self.anchors {
            apply_edit_to_anchor(anchor, edit_start, edit_old_end, new_len, false);
        }
    }

    /// 某个挂起锚点刚刚在 `edit_start..edit_old_end` 完成了长度为 `new_len` 的图片 chip 插入：
    /// - 该锚点本身推进到 `inserted_end..inserted_end`（供同一批次的后续图片紧随其后）；
    /// - 晚于本次捕获的锚点（`order > current_order`）以右偏向推进，保证后贴的图片排在先贴图片后面；
    /// - 早于本次捕获的锚点（`order < current_order`）以左偏向映射，仍停留在前面。
    pub fn on_anchor_inserted(
        &mut self,
        anchor_id: u64,
        edit_start: usize,
        edit_old_end: usize,
        new_len: usize,
    ) {
        let current_order = self
            .anchors
            .iter()
            .find(|a| a.id == anchor_id)
            .map(|a| a.order);
        let inserted_end = edit_start + new_len;

        for anchor in &mut self.anchors {
            if anchor.id == anchor_id {
                anchor.from = inserted_end;
                anchor.to = inserted_end;
                anchor.lost = false;
                continue;
            }
            let follows_earlier = current_order.is_some_and(|ord| ord < anchor.order);
            if follows_earlier && anchor.from == anchor.to && anchor.from == edit_start {
                // 对齐 t3code：前一次插入吸收尾随空格时，同一粘贴点处的后续锚点也要完整推到新 chip 之后
                anchor.from = inserted_end;
                anchor.to = inserted_end;
                continue;
            }
            apply_edit_to_anchor(anchor, edit_start, edit_old_end, new_len, follows_earlier);
        }
    }

    /// 配合 `ChipRewrite::map_offset`（删缩略图 / 重新附加重写输入框时）同步映射所有挂起锚点。
    pub fn map_with(&mut self, map_offset: impl Fn(usize) -> usize) {
        for anchor in &mut self.anchors {
            if anchor.lost {
                continue;
            }
            let from = map_offset(anchor.from);
            let to = map_offset(anchor.to);
            anchor.from = from.min(to);
            anchor.to = from.max(to);
        }
    }

    /// 整段文本被外部替换（如恢复草稿 / 历史取回 / 清空）时令所有旧锚点失效。
    pub fn mark_all_lost(&mut self) {
        for anchor in &mut self.anchors {
            anchor.lost = true;
        }
    }

    /// 解析某个锚点在当前 `text` 中的合法 UTF-8 字节区间；若锚点已失效或不存在返回 `None`。
    pub fn resolve(&self, anchor_id: u64, text: &str) -> Option<Range<usize>> {
        let anchor = self.anchors.iter().find(|a| a.id == anchor_id)?;
        if anchor.lost {
            return None;
        }
        let from = clamp_char_boundary(text, anchor.from);
        let to = clamp_char_boundary(text, anchor.to).max(from);
        Some(from..to)
    }

    /// 批次全部完成或取消后释放锚点。
    pub fn release(&mut self, anchor_id: u64) {
        self.anchors.retain(|a| a.id != anchor_id);
    }

    pub fn clear(&mut self) {
        self.anchors.clear();
    }
}

fn clamp_char_boundary(text: &str, mut index: usize) -> usize {
    index = index.min(text.len());
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// 从编辑前后的文本快照推导单次替换区间 `(edit_start, edit_old_end, new_len)`，
/// 严格落在 UTF-8 字符边界上，避免多字节中文字符共享首字节造成伪前缀。
fn compute_single_text_edit(old_text: &str, new_text: &str) -> (usize, usize, usize) {
    let old_b = old_text.as_bytes();
    let new_b = new_text.as_bytes();
    let max_prefix = old_b.len().min(new_b.len());
    let mut prefix = 0;
    while prefix < max_prefix && old_b[prefix] == new_b[prefix] {
        prefix += 1;
    }
    while prefix > 0 && (!old_text.is_char_boundary(prefix) || !new_text.is_char_boundary(prefix)) {
        prefix -= 1;
    }

    let max_suffix = (old_b.len() - prefix).min(new_b.len() - prefix);
    let mut suffix = 0;
    while suffix < max_suffix && old_b[old_b.len() - 1 - suffix] == new_b[new_b.len() - 1 - suffix]
    {
        suffix += 1;
    }
    while suffix > 0
        && (!old_text.is_char_boundary(old_b.len() - suffix)
            || !new_text.is_char_boundary(new_b.len() - suffix))
    {
        suffix -= 1;
    }

    let old_end = old_b.len() - suffix;
    let new_len = new_b.len() - suffix - prefix;
    (prefix, old_end, new_len)
}

fn apply_edit_to_anchor(
    anchor: &mut PendingInsertionAnchor,
    edit_start: usize,
    edit_old_end: usize,
    new_len: usize,
    bias_right: bool,
) {
    if anchor.lost {
        return;
    }
    let old_len = edit_old_end - edit_start;
    let delta = new_len as isize - old_len as isize;
    let edit_new_end = edit_start + new_len;

    // 严格跨越整个锚点的替换/删除（例如全选替换或删掉包裹粘贴点的一大段）：标记失效
    if edit_start < anchor.from && edit_old_end > anchor.to {
        anchor.lost = true;
        return;
    }

    if anchor.from == anchor.to {
        let pos = anchor.from;
        let next = if edit_old_end < pos || (edit_old_end == pos && edit_start < pos) {
            (pos as isize + delta) as usize
        } else if edit_start == pos && edit_old_end == pos {
            if bias_right { edit_new_end } else { pos }
        } else {
            pos
        };
        anchor.from = next;
        anchor.to = next;
        return;
    }

    // 非空选区：若编辑跨越选区任一边界，无法安全保留原选区语义，标记失效
    let start_crossed = edit_start < anchor.from && edit_old_end > anchor.from;
    let end_crossed = edit_start < anchor.to && edit_old_end > anchor.to;
    if start_crossed || end_crossed {
        anchor.lost = true;
        return;
    }

    let old_from = anchor.from;
    let old_to = anchor.to;
    let map_point = |p: usize| -> usize {
        if edit_old_end < p || (edit_old_end == p && edit_start < p) {
            (p as isize + delta) as usize
        } else if edit_start == p && edit_old_end == p {
            if bias_right { edit_new_end } else { p }
        } else {
            p
        }
    };

    let next_from = map_point(old_from);
    let next_to = map_point(old_to);
    // 用户编辑触及了选区内部（或在选区左端插入新文字）：不再覆盖原选区（避免误删用户新打的字），折叠为光标
    let touched_interior = !bias_right
        && ((edit_start < old_to && edit_old_end > old_from)
            || (edit_start >= old_from && edit_start < old_to && new_len > 0));
    if touched_interior {
        anchor.from = next_from;
        anchor.to = next_from;
    } else {
        anchor.from = next_from;
        anchor.to = next_to.max(next_from);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_real_image_mime_from_magic_bytes_and_falls_back() {
        assert_eq!(
            image_mime_from_bytes(b"\x89PNG\r\n\x1a\nrest"),
            Some("image/png")
        );
        assert_eq!(
            image_mime_from_bytes(b"\xff\xd8\xff\xe0rest"),
            Some("image/jpeg")
        );
        assert_eq!(image_mime_from_bytes(b"GIF87a...."), Some("image/gif"));
        assert_eq!(image_mime_from_bytes(b"GIF89a...."), Some("image/gif"));
        assert_eq!(
            image_mime_from_bytes(b"RIFF\x12\x34\x56\x78WEBPVP8 "),
            Some("image/webp")
        );
        assert_eq!(image_mime_from_bytes(b"<svg></svg>"), None);
        assert_eq!(image_mime_from_bytes(b""), None);

        // 假后缀 `.png` 实为 JPEG：以真实字节为准（防驱动发 400 污染会话）
        assert_eq!(
            detect_image_mime(b"\xff\xd8\xff\xe1...", Path::new("fake.png")),
            "image/jpeg"
        );
        // 无法识别魔数时回退扩展名（含 .jfif）
        assert_eq!(
            detect_image_mime(b"unknown", Path::new("photo.jfif")),
            "image/jpeg"
        );
        assert_eq!(
            detect_image_mime(b"unknown", Path::new("anim.webp")),
            "image/webp"
        );
    }

    #[test]
    fn classifies_raster_svg_and_unsupported_images() {
        for ext in [
            "png", "jpg", "jpeg", "JFIF", "gif", "webp", "bmp", "tif", "tiff", "ico",
        ] {
            assert_eq!(
                classify_attachment_path(Path::new(&format!("a.{ext}"))),
                ImageIntakeKind::RasterImage,
                "{ext}"
            );
        }
        // SVG 与普通代码文件统一走文件引用
        assert_eq!(
            classify_attachment_path(Path::new("diagram.svg")),
            ImageIntakeKind::FileReference
        );
        assert_eq!(
            classify_attachment_path(Path::new("notes.txt")),
            ImageIntakeKind::FileReference
        );
        // 专有/当前未内置解码器的图像格式显式拒绝，避免静默发坏图
        for ext in ["heic", "HEIF", "psd", "cr2", "nef", "arw"] {
            assert_eq!(
                classify_attachment_path(Path::new(&format!("photo.{ext}"))),
                ImageIntakeKind::UnsupportedImage,
                "{ext}"
            );
        }
    }

    #[test]
    fn fits_long_edge_to_2000px_and_builds_compression_ladder() {
        assert_eq!(fit_image_attachment_size(1920, 1080, 2000), None);
        assert_eq!(fit_image_attachment_size(2000, 2000, 2000), None);
        assert_eq!(
            fit_image_attachment_size(4000, 2000, 2000),
            Some((2000, 1000))
        );
        assert_eq!(
            fit_image_attachment_size(1000, 3000, 2000),
            Some((667, 2000))
        );
        assert_eq!(fit_image_attachment_size(10000, 1, 2000), Some((2000, 1)));
        assert_eq!(fit_image_attachment_size(0, 100, 2000), None);

        assert_eq!(
            compression_target_edges(3840, 2160, true),
            vec![2000, 1500, 1100]
        );
        assert_eq!(
            compression_target_edges(1600, 900, true),
            vec![1600, 1200, 880]
        );
        assert_eq!(
            compression_target_edges(3840, 2160, false),
            vec![3840, 2880, 2112, 2000, 1500, 1100]
        );
    }

    #[test]
    fn classifies_cf_html_image_and_text_combinations() {
        // Word / Excel / WPS 富文本（含 CF_HTML 头部，无 <img>）
        let word_cf_html = "Version:0.9\r\nStartHTML:00000097\r\nEndHTML:00000210\r\n\
            <html><body><!--StartFragment--><p>Hello from Word</p><!--EndFragment--></body></html>";
        assert_eq!(
            classify_clipboard_html(word_cf_html),
            ClipboardHtmlImageContent::None
        );

        // 浏览器右键「复制图片」（只有 <img>，无文字）
        let browser_copy_img = "Version:0.9\r\nStartHTML:00000097\r\n\
            <html><head><title>Ignored Title</title><style>img{width:10px}</style></head>\
            <body><!--StartFragment--><img src=\"https://example.com/a.png\" alt=\"shot\"/><!--EndFragment--></body></html>";
        assert_eq!(
            classify_clipboard_html(browser_copy_img),
            ClipboardHtmlImageContent::OnlyImage
        );

        // 只有 <img> 加 &nbsp; 空白，仍属纯图
        let img_with_nbsp = "<div><img src=\"a.png\"> &nbsp; \n </div>";
        assert_eq!(
            classify_clipboard_html(img_with_nbsp),
            ClipboardHtmlImageContent::OnlyImage
        );

        // QQ / 微信复制图文混排消息
        let wechat_mixed = "<!--StartFragment--><div>看看这个报错<img src=\"file:///tmp/1.png\"></div><!--EndFragment-->";
        assert_eq!(
            classify_clipboard_html(wechat_mixed),
            ClipboardHtmlImageContent::ImageAndText
        );
    }

    #[test]
    fn decides_clipboard_paste_matching_t3code_rules() {
        // Word / Excel 复制文字附带文字快照 → 只贴文字，绝不误贴截图
        assert_eq!(
            decide_clipboard_image_paste(ClipboardPasteInput {
                has_image: true,
                plain_text: Some("单元格 A1"),
                html_image_content: Some(ClipboardHtmlImageContent::None),
                bypass_auto_attachment: false,
                text_is_image_paths: false,
            }),
            ClipboardPasteDecision::PlainTextOnly
        );

        // 浏览器「复制图片」（HTML 仅含 <img>，纯文本为 URL）→ 只附图片，不贴 URL
        assert_eq!(
            decide_clipboard_image_paste(ClipboardPasteInput {
                has_image: true,
                plain_text: Some("https://cdn.example.com/shot.png"),
                html_image_content: Some(ClipboardHtmlImageContent::OnlyImage),
                bypass_auto_attachment: false,
                text_is_image_paths: false,
            }),
            ClipboardPasteDecision::ImageOnly
        );

        // QQ / 微信图文混排 → 文字与图片两样都要
        assert_eq!(
            decide_clipboard_image_paste(ClipboardPasteInput {
                has_image: true,
                plain_text: Some("看这张图"),
                html_image_content: Some(ClipboardHtmlImageContent::ImageAndText),
                bypass_auto_attachment: false,
                text_is_image_paths: false,
            }),
            ClipboardPasteDecision::TextAndImage
        );

        // 无 HTML 元数据但有普通文字 + 位图 → 两样都要（兼容非富文本来源与测试）
        assert_eq!(
            decide_clipboard_image_paste(ClipboardPasteInput {
                has_image: true,
                plain_text: Some("看这张图"),
                html_image_content: None,
                bypass_auto_attachment: false,
                text_is_image_paths: false,
            }),
            ClipboardPasteDecision::TextAndImage
        );

        // 无 HTML 元数据但纯文本只是图片 URL → 只附图片
        assert_eq!(
            decide_clipboard_image_paste(ClipboardPasteInput {
                has_image: true,
                plain_text: Some("https://example.com/a.webp?w=800"),
                html_image_content: None,
                bypass_auto_attachment: false,
                text_is_image_paths: false,
            }),
            ClipboardPasteDecision::ImageOnly
        );

        // Ctrl+Shift+V 纯文本粘贴：绕过图片附件
        assert_eq!(
            decide_clipboard_image_paste(ClipboardPasteInput {
                has_image: true,
                plain_text: Some("只要文字"),
                html_image_content: Some(ClipboardHtmlImageContent::ImageAndText),
                bypass_auto_attachment: true,
                text_is_image_paths: false,
            }),
            ClipboardPasteDecision::PlainTextOnly
        );
    }

    #[test]
    fn parses_single_multiline_and_file_uri_image_paths() {
        let existing = |p: &Path| {
            let s = p.to_string_lossy();
            s.contains("a.png") || s.contains("b c.jpg")
        };

        // 单行引号路径
        assert_eq!(
            parse_clipboard_image_paths("\"C:\\shots\\a.png\"", existing),
            Some(vec![PathBuf::from(r"C:\shots\a.png")])
        );
        // file:// URI 带空格转义
        assert_eq!(
            parse_clipboard_image_paths("file:///C:/shots/b%20c.jpg", existing),
            Some(vec![PathBuf::from("C:/shots/b c.jpg")])
        );
        // 多行全部都是存在的图片路径
        assert_eq!(
            parse_clipboard_image_paths("C:\\shots\\a.png\nfile:///C:/shots/b%20c.jpg", existing),
            Some(vec![
                PathBuf::from(r"C:\shots\a.png"),
                PathBuf::from("C:/shots/b c.jpg"),
            ])
        );
        // 混有普通文字行：不误判为图片路径列表
        assert_eq!(
            parse_clipboard_image_paths("C:\\shots\\a.png\n请看看这个", existing),
            None
        );
        // SVG 走普通文件不走图片路径快捷分支
        assert_eq!(
            parse_clipboard_image_paths("C:\\shots\\a.svg", |_| true),
            None
        );
    }

    #[test]
    fn fingerprints_distinguish_different_pixels_of_same_size() {
        let a = vec![1u8; 128];
        let b = vec![1u8; 128];
        let mut c = vec![1u8; 128];
        c[64] = 2;
        assert_eq!(fingerprint_image_bytes(&a), fingerprint_image_bytes(&b));
        assert_ne!(fingerprint_image_bytes(&a), fingerprint_image_bytes(&c));
    }

    #[test]
    fn enforces_total_image_size_limit_and_paste_as_text_shortcut() {
        let atts = vec![
            MessageAttachment::LocalImage {
                path: "/a.png".into(),
                name: "a.png".into(),
            },
            MessageAttachment::FileMention {
                path: "/big.bin".into(),
                display: "big.bin".into(),
            },
            MessageAttachment::LocalImage {
                path: "/b.png".into(),
                name: "b.png".into(),
            },
        ];
        let total = total_image_attachment_bytes(&atts, |p| match p {
            "/a.png" => Some(50 * 1024 * 1024),
            "/b.png" => Some(31 * 1024 * 1024),
            _ => Some(999 * 1024 * 1024),
        });
        assert_eq!(total, 81 * 1024 * 1024);
        assert!(exceeds_total_image_bytes(total));
        assert!(!exceeds_total_image_bytes(MAX_TOTAL_IMAGE_ATTACHMENT_BYTES));

        assert!(is_paste_as_text_shortcut(
            "v", true, true, false, false, false
        ));
        assert!(is_paste_as_text_shortcut(
            "V", false, true, false, true, true
        ));
        assert!(!is_paste_as_text_shortcut(
            "v", true, false, false, false, false
        ));
        assert!(!is_paste_as_text_shortcut(
            "v", true, true, true, false, false
        ));
    }

    #[test]
    fn tracks_pending_paste_anchor_across_typing_before_at_and_after_paste_point() {
        let mut tracker = PendingImageInsertionTracker::default();
        // `Before ` 后贴图
        let t0 = "Before ";
        let a1 = tracker.capture(t0.len()..t0.len());

        // 用户先在开头加了 `Intro ` → 锚点右移 6 字节
        let t1 = "Intro Before ";
        tracker.on_text_edit(t0, t1);
        assert_eq!(tracker.resolve(a1, t1), Some(t1.len()..t1.len()));

        // 用户在粘贴点继续打 `yaz` → 锚点留在 `Intro Before ` 末尾，`yaz` 排在待插图后面
        let t2 = "Intro Before yaz";
        tracker.on_text_edit(t1, t2);
        assert_eq!(
            tracker.resolve(a1, t2),
            Some("Intro Before ".len().."Intro Before ".len())
        );

        // 用户继续在中文前文里插中文（测试多字节 UTF-8 边界）
        let t3 = "前面Intro Before yaz";
        tracker.on_text_edit(t2, t3);
        assert_eq!(
            tracker.resolve(a1, t3),
            Some("前面Intro Before ".len().."前面Intro Before ".len())
        );
    }

    #[test]
    fn preserves_insertion_order_for_rapid_consecutive_pastes_and_handles_spanning_delete() {
        let mut tracker = PendingImageInsertionTracker::default();
        let pos = "看图：".len();
        let first = tracker.capture(pos..pos);
        let second = tracker.capture(pos..pos);

        // 第一张图在 `pos..pos+1`（吸收后面空格）插入 `" [Image #1] "`（12 字节）
        let inserted = " [Image #1] ";
        let after_first = format!("看图：{inserted}对比");
        tracker.on_anchor_inserted(first, pos, pos + 1, inserted.len());

        let expected_second = pos + inserted.len();
        assert_eq!(
            tracker.resolve(second, &after_first),
            Some(expected_second..expected_second),
            "第二张图应紧跟在第一张图后面"
        );

        // 跨越粘贴点的大段替换使旧锚点安全失效
        let wiped = "全新的另一句话";
        tracker.on_text_edit(&after_first, wiped);
        assert_eq!(tracker.resolve(second, wiped), None);
    }

    #[test]
    fn collapses_selection_anchor_if_user_edits_inside_selection_before_image_finishes() {
        let mut tracker = PendingImageInsertionTracker::default();
        let t0 = "前文 old 后文";
        let from = "前文 ".len();
        let to = "前文 old".len();
        let a = tracker.capture(from..to);

        // 用户自己把 `old` 改打成了 `new`：锚点折叠到 `from..from`，不再覆盖 `new`
        let t1 = "前文 new 后文";
        tracker.on_text_edit(t0, t1);
        assert_eq!(tracker.resolve(a, t1), Some(from..from));
    }
}
