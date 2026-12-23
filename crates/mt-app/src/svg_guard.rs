//! 栅格化不可信 SVG 之前,摘掉它对外部文件的引用。
//!
//! gpui 的 `SvgRenderer` 用的是 usvg 默认的图片解析器:`<image href="…">` 里只要不是 `data:`,
//! 就当本机路径 `exists()` + `read()`。Windows 上路径写成 `\\host\share\x.png`,光是打开一份
//! README(正文图片、徽章会自动加载)就会去连那台主机,连带交出当前账户的 NTLM 凭据。那份
//! `usvg::Options` 在 gpui 里、换不掉,所以在字节进去之前清一遍。
//!
//! 摘掉的引用本来也画不出东西:gpui 没给 `resources_dir`,相对路径会按进程工作目录去找。
//! 内嵌的 `data:` 图片与文档内引用(`#id`)原样保留;`data:` 里再套一层 SVG 的,usvg 自己就不
//! 认外部图片。
//!
//! 入口有两个:位图 / SVG 都可能的字节走 [`guard_image_bytes`](文件预览的 HTTP 客户端)与
//! [`load_image`](直接读盘的图片资源),自己生成的 SVG 文本走 [`strip_external_refs`]。

use std::borrow::Cow;
use std::future::Future;
use std::io::Read as _;
use std::path::Path;

use gpui::{App, ImageAssetLoader, Resource};

type LoadedImage = <ImageAssetLoader as gpui::Asset>::Output;

/// 把 `href` / `xlink:href` 里不是 `#…`、`data:…` 的值清空。
///
/// 逐字找 `href` + `=` + 引号,**不解析 XML 结构**:注释、正文里碰巧写成这样的也会被清空,
/// 换来的是没有「我们与 usvg 对结构理解不一致」的空子可钻。标签与属性名里不能用实体,唯一能
/// 藏标签的地方是 DTD 实体的取值,那种整份拒绝(Illustrator 导出的命名空间实体只是网址,照常)。
pub(crate) fn strip_external_refs(svg: &str) -> anyhow::Result<Cow<'_, str>> {
    anyhow::ensure!(!has_markup_entity(svg), "SVG 的实体里带标签,不渲染");

    let bytes = svg.as_bytes();
    let skip_space = |mut at: usize| {
        while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
            at += 1;
        }
        at
    };
    let mut out = String::new();
    let mut copied = 0;
    let mut from = 0;
    while let Some(found) = svg[from..].find("href") {
        from += found + "href".len();
        let eq = skip_space(from);
        if bytes.get(eq) != Some(&b'=') {
            continue;
        }
        let open = skip_space(eq + 1);
        let Some(&quote @ (b'"' | b'\'')) = bytes.get(open) else {
            continue;
        };
        let start = open + 1;
        let Some(len) = svg[start..].find(char::from(quote)) else {
            continue;
        };
        let value = svg[start..start + len].trim_start().as_bytes();
        let internal = value.starts_with(b"#")
            || value
                .get(..5)
                .is_some_and(|head| head.eq_ignore_ascii_case(b"data:"));
        // 留下的值里面也接着找:引号没配对时,真正的属性可能落在这段「值」里
        if !internal {
            out.push_str(&svg[copied..start]);
            copied = start + len;
            from = copied;
        }
    }
    if copied == 0 {
        return Ok(Cow::Borrowed(svg));
    }
    out.push_str(&svg[copied..]);
    Ok(Cow::Owned(out))
}

/// 有没有取值里带标签(或再引用别的实体)的 `<!ENTITY …>`。
fn has_markup_entity(svg: &str) -> bool {
    svg.split("<!ENTITY").skip(1).any(|decl| {
        let Some(open) = decl.find(['"', '\'']) else {
            return true;
        };
        let quote = char::from(decl.as_bytes()[open]);
        let value = &decl[open + 1..];
        let value = value.split(quote).next().unwrap_or(value);
        value.contains(['<', '&'])
    })
}

/// 图片字节交给 gpui 解码之前过一遍:位图原样放行,SVG 摘掉外部引用。
///
/// gzip 压过的 SVG 看不见里面写了什么,拒绝。不是 UTF-8 的原样交还 —— usvg 只收 UTF-8,会报错。
pub(crate) fn guard_image_bytes(bytes: Vec<u8>) -> anyhow::Result<Vec<u8>> {
    if image::guess_format(&bytes).is_ok() {
        return Ok(bytes);
    }
    anyhow::ensure!(!bytes.starts_with(&[0x1F, 0x8B]), "不支持压缩过的 SVG");
    let stripped = match std::str::from_utf8(&bytes) {
        Ok(svg) => match strip_external_refs(svg)? {
            Cow::Owned(svg) => Some(svg),
            Cow::Borrowed(_) => None,
        },
        Err(_) => None,
    };
    Ok(stripped.map_or(bytes, String::into_bytes))
}

/// [`ImageAssetLoader`] 的替身,供自定义图片资源转交:本地 SVG 先摘外部引用再栅格化,其余原样。
/// `Resource::Uri` 的字节来自 [`crate::file_viewer::PreviewHttpClient`],那边已经清过。
pub(crate) fn load_image(
    source: Resource,
    cx: &mut App,
) -> impl Future<Output = LoadedImage> + Send + 'static + use<> {
    let renderer = cx.svg_renderer();
    let plain = <ImageAssetLoader as gpui::Asset>::load(source.clone(), cx);
    async move {
        if let Resource::Path(path) = &source
            && !is_bitmap_file(path)?
        {
            let svg = guard_image_bytes(std::fs::read(path)?)?;
            return renderer.render_single_frame(&svg, 1.0).map_err(Into::into);
        }
        plain.await
    }
}

/// 只读文件头判断是不是位图(与 gpui 选解码器同一把尺子),位图不必为此多读一遍全文。
fn is_bitmap_file(path: &Path) -> std::io::Result<bool> {
    let mut head = Vec::with_capacity(64);
    std::fs::File::open(path)?.take(64).read_to_end(&mut head)?;
    Ok(image::guess_format(&head).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 外部图片引用清空_内嵌与文档内引用保留() {
        let svg = r##"<svg xmlns:xlink="x"><defs><path id="p"/></defs>
<image href="\\host\share\a.png" width="1"/>
<image xlink:href = '//host/share/b.png'/>
<feImage href="C:\c.png"/><image href="&#92;&#92;host\share\d.png"/>
<image href="data:image/png;base64,AAAA"/><use xlink:href="#p"/></svg>"##;
        let out = strip_external_refs(svg).unwrap();
        assert!(!out.contains("host") && !out.contains("c.png"), "{out}");
        assert!(out.contains(r#"<image href="" width="1"/>"#), "{out}");
        assert!(out.contains("data:image/png;base64,AAAA"), "{out}");
        assert!(out.contains(r##"<use xlink:href="#p"/>"##), "{out}");

        let clean = r##"<svg><use href="#p"/><text>href 是属性名</text></svg>"##;
        assert!(matches!(
            strip_external_refs(clean).unwrap(),
            Cow::Borrowed(_)
        ));
    }

    /// 注释里放一个配不上对的引号,想把后面真正的属性藏进「值」里。
    #[test]
    fn 引号不配对也藏不住外部引用() {
        for svg in [
            r##"<svg><!-- href='# --><image href="\\host\share\a.png" x='0'/></svg>"##,
            r##"<svg><!-- href="data: --><image href='\\host\share\a.png'/></svg>"##,
            r#"<svg><!-- href=" --><image href="\\host\share\a.png"/></svg>"#,
        ] {
            let out = strip_external_refs(svg).unwrap();
            for attr in [r#"href="\\host"#, r"href='\\host"] {
                assert!(!out.contains(attr), "{svg} → {out}");
            }
        }
    }

    #[test]
    fn 实体里带标签的整份拒绝_命名空间实体照常() {
        let hidden = r#"<!DOCTYPE svg [<!ENTITY e '<image width="1"/>'>]><svg>&e;</svg>"#;
        assert!(strip_external_refs(hidden).is_err());
        let chained = r#"<!DOCTYPE svg [<!ENTITY e "&#60;image/>">]><svg>&e;</svg>"#;
        assert!(strip_external_refs(chained).is_err());
        let adobe = r#"<!DOCTYPE svg [<!ENTITY ns_svg "http://www.w3.org/2000/svg">]><svg xmlns="&ns_svg;"/>"#;
        assert!(strip_external_refs(adobe).is_ok());
    }

    #[test]
    fn 位图与非文本原样_压缩过的_svg_拒绝() {
        let png = b"\x89PNG\r\n\x1a\n href=\"x\"".to_vec();
        assert_eq!(guard_image_bytes(png.clone()).unwrap(), png);
        let binary = vec![0xFF, 0x00, 0xFE];
        assert_eq!(guard_image_bytes(binary.clone()).unwrap(), binary);
        assert!(guard_image_bytes(vec![0x1F, 0x8B, 8, 0]).is_err());
        assert_eq!(
            guard_image_bytes(br#"<svg><image href="x.png"/></svg>"#.to_vec()).unwrap(),
            br#"<svg><image href=""/></svg>"#
        );
    }

    /// 图片资源只许经这里转交 gpui 的加载器;用户自己挑的窗口背景与主题缩略图除外。
    #[test]
    fn 预览图片只经受保护的加载器() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut offenders = Vec::new();
        let mut dirs = vec![src];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|ext| ext == "rs")
                    && !path.ends_with("svg_guard.rs")
                    && !path.ends_with("settings/pages_appearance.rs")
                {
                    let text = std::fs::read_to_string(&path).unwrap();
                    if text.contains("<ImageAssetLoader as gpui::Asset>::load(") {
                        offenders.push(path);
                    }
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "改走 svg_guard::load_image:{offenders:?}"
        );
    }
}
