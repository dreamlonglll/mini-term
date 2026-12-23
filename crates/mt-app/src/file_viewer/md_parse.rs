//! 解析 Markdown 的唯一入口:把解析器自己的 panic 挡在里面。
//!
//! `markdown` 1.0.0 遇到某些输入会 panic(wooorm/markdown-rs#275),最常见的是 setext 标题紧跟
//! 分隔线 —— 日志、构建输出里随处可见的 `------\nStep 1\n------\n------\nStep 2\n------`。这些
//! 文本来自 AI 回复、磁盘文件、远端机器,而解析跑在窗口过程里,展开穿不过 `extern "system"`,
//! 一次 panic 就是整个应用退出、所有终端一起没。gpui-base 0.12 渲染那一侧已经同样包过
//! (`text/format/markdown.rs` 的 `to_mdast`),这里管我们自己在它之前跑的几遍解析。
//!
//! 守门单测 `markdown_只经受保护的入口解析` 扫全 `src/`:别处不许直接调 `markdown::to_mdast`。

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

use markdown::{ParseOptions, mdast::Node as MarkdownNode};

thread_local! {
    /// 本线程正在受保护的解析里,见 [`in_guarded_markdown_parse`]。
    static PARSING: Cell<bool> = const { Cell::new(false) };
}

/// 本线程此刻的 panic 是不是会被 [`parse_markdown`] 接住。全局 panic 钩子据此跳过抓栈与打印:
/// 流式输出时同一段文本每 33ms 重解析一次,每次都符号化一份 backtrace 会把界面拖死、把日志刷爆。
pub(crate) fn in_guarded_markdown_parse() -> bool {
    PARSING.get()
}

/// 解析成 AST;语法错误与解析器 panic 都返回 `None`,调用方按「解析不了」各自兜底。
pub(super) fn parse_markdown(source: &str, options: &ParseOptions) -> Option<MarkdownNode> {
    static REPORTED: AtomicBool = AtomicBool::new(false);

    let outer = PARSING.replace(true);
    // 解析器只借走 source 与 options、不留任何共享状态,展开后没有半成品要担心
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        markdown::to_mdast(source, options)
    }));
    PARSING.set(outer);
    match result {
        Ok(parsed) => parsed.ok(),
        Err(_) => {
            // 每次运行记一行就够;正文可能含隐私,只写长度
            if !REPORTED.swap(true, Ordering::Relaxed) {
                eprintln!(
                    "[markdown] 解析器 panic,这段文本({} 字节)改按源文本显示",
                    source.len()
                );
            }
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::super::markdown::{
        MdDefinitions, collect_markdown_image_urls, rewrite_md_image_urls, split_md_document,
    };
    use super::super::sanitize::{sanitize_remote_markdown, sanitize_session_markdown};
    use super::*;

    /// 让 `markdown` 1.0.0 panic 的真实写法。
    const PANICKING: [&str; 2] = [
        "------\nStep 1\n------\n------\nStep 2\n------\n",
        "---\na: 1\n---\n---\nb: 2\n---\n",
    ];

    /// 每个会解析 Markdown 的入口都要扛得住,而且正文一个字都不能丢。
    #[test]
    fn 解析器_panic_时各入口退回源文本() {
        for source in PANICKING {
            let _ = parse_markdown(source, &ParseOptions::gfm());
            assert!(!in_guarded_markdown_parse(), "接住之后要复位");

            for cleaned in [
                sanitize_session_markdown(source),
                sanitize_remote_markdown(source),
            ] {
                for line in source.lines() {
                    assert!(cleaned.contains(line), "{line:?} 丢了: {cleaned:?}");
                }
            }
            assert!(!split_md_document(source).segs.is_empty());
            assert_eq!(rewrite_md_image_urls(source, Path::new("/base")), source);
            assert_eq!(MdDefinitions::from_source(source), MdDefinitions::default());
            let mut urls = Vec::new();
            collect_markdown_image_urls(source, &mut urls);
            assert!(urls.is_empty());
        }
    }

    #[test]
    fn 正常文本照常解析() {
        let ast = parse_markdown("# a\n\nb", &ParseOptions::gfm()).expect("应当解析成功");
        assert_eq!(ast.children().map(Vec::len), Some(2));
        assert!(!in_guarded_markdown_parse());
    }

    /// 直接调 `markdown::to_mdast` 的地方遇到上面的输入就是整个应用退出。
    #[test]
    fn markdown_只经受保护的入口解析() {
        let mut stack = vec![PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")];
        let mut offenders = Vec::new();
        let mut scanned = 0usize;
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).expect("读目录") {
                let path = entry.expect("目录项").path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                if !name.ends_with(".rs") || name.ends_with("tests.rs") || name == "md_parse.rs" {
                    continue;
                }
                scanned += 1;
                let text = std::fs::read_to_string(&path).expect("读源码");
                for (index, line) in text.lines().enumerate() {
                    if line.contains("to_mdast(") && !line.trim_start().starts_with("//") {
                        offenders.push(format!("{}:{}", path.display(), index + 1));
                    }
                }
            }
        }
        assert!(scanned > 50, "没扫到源码: {scanned}");
        assert!(offenders.is_empty(), "改用 parse_markdown: {offenders:#?}");
    }
}
