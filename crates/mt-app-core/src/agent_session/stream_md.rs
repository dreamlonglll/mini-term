//! 流式 Markdown 增量稳定块切分器（零第三方依赖、纯函数）。
//!
//! # 为什么需要它
//!
//! `gpui-component` 的 `TextView::markdown` 每次新建都会同步解析全文并常驻后台任务。
//! 如果在 AI 以 30~60 tokens/s 流式输出时对整条消息反复重建 `TextView`，主线程会掉帧。
//!
//! 本模块把一段正在增长的 Markdown 拆成：
//! - `frozen`: 已经语义闭合的顶层块（段落、闭合代码围栏、标题、表格、列表块）。
//!   这些块在后续流式追加中**内容不再变化**，视图层可按 `(item_id, block_idx, hash)` 永久缓存；
//! - `tail`: 正在吐字的最后一个未闭合块（或流未结束时的最后一块），只有它随 33ms 节流刷新。
//!
//! 当整条消息标记 `finished == true` 时，所有块全部进入 `frozen`，`tail` 为空。

/// 切分结果。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StreamingMarkdownSplit {
    /// 已闭合、可安全冻结缓存的顶层 Markdown 块。
    pub frozen: Vec<String>,
    /// 仍在流式增长中的尾块（`finished == true` 时恒为空）。
    pub tail: String,
    /// `tail` 是否处于未闭合的代码围栏内部（UI 可直接用轻量等宽块渲染，避免每帧重跑 tree-sitter）。
    pub tail_in_code_fence: bool,
}

/// 将 `markdown` 切成「已闭合块 + 活跃尾块」。
pub fn split_streaming_markdown(markdown: &str, finished: bool) -> StreamingMarkdownSplit {
    if markdown.is_empty() {
        return StreamingMarkdownSplit::default();
    }

    let mut blocks: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut fence: Option<(char, usize)> = None;

    for raw_line in markdown.split_inclusive('\n') {
        let line = raw_line.trim_end_matches(['\r', '\n']);

        if let Some((fence_ch, fence_len)) = fence {
            current.push_str(raw_line);
            if is_closing_fence(line, fence_ch, fence_len) {
                fence = None;
                // 闭合代码围栏立刻单独成块，避免紧跟正文时整段重解析
                flush_block(&mut blocks, &mut current);
            }
            continue;
        }

        if let Some(open) = parse_opening_fence(line) {
            // 新开代码围栏前先将前面的普通文本刷成独立块
            flush_block(&mut blocks, &mut current);
            fence = Some(open);
            current.push_str(raw_line);
            continue;
        }

        // 空行作为顶层块分隔符（不在围栏内）
        if line.trim().is_empty() {
            if !current.is_empty() {
                flush_block(&mut blocks, &mut current);
            }
            continue;
        }

        // ATX 标题单独成块（前面若有正文先刷出）
        if is_atx_heading(line) && !current.is_empty() {
            flush_block(&mut blocks, &mut current);
        }

        current.push_str(raw_line);

        if is_atx_heading(line) && raw_line.ends_with('\n') {
            flush_block(&mut blocks, &mut current);
        }
    }

    let tail_in_code_fence = fence.is_some();

    if finished {
        flush_block(&mut blocks, &mut current);
        return StreamingMarkdownSplit {
            frozen: blocks,
            tail: String::new(),
            tail_in_code_fence: false,
        };
    }

    // 流未结束时：
    // - 如果 `current` 非空，它就是活跃尾块；
    // - 如果 `current` 为空（刚读到一个空行或刚闭合一个围栏），所有已有 blocks 都已稳定闭合，
    //   但如果原文末尾并没有以 `\n\n` 或闭合围栏结束（实际上 current 为空说明已经碰到空行或闭合围栏），
    //   这里所有 `blocks` 都可以安全冻结！
    let tail = current.trim_end_matches('\n').to_string();
    StreamingMarkdownSplit {
        frozen: blocks,
        tail,
        tail_in_code_fence,
    }
}

fn flush_block(blocks: &mut Vec<String>, current: &mut String) {
    let trimmed = current.trim();
    if !trimmed.is_empty() {
        blocks.push(current.trim_end_matches(['\r', '\n']).to_string());
    }
    current.clear();
}

fn parse_opening_fence(line: &str) -> Option<(char, usize)> {
    let trimmed = line.trim_start_matches(' ');
    let leading_spaces = line.len() - trimmed.len();
    if leading_spaces > 3 {
        return None;
    }
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    if count < 3 {
        return None;
    }
    // 反引号围栏的 info string 里不允许出现反引号（CommonMark 规范）
    if first == '`' && trimmed[count..].contains('`') {
        return None;
    }
    Some((first, count))
}

fn is_closing_fence(line: &str, ch: char, min_len: usize) -> bool {
    let trimmed = line.trim_start_matches(' ');
    let leading_spaces = line.len() - trimmed.len();
    if leading_spaces > 3 {
        return false;
    }
    let count = trimmed.chars().take_while(|&c| c == ch).count();
    count >= min_len && trimmed[count..].trim().is_empty()
}

fn is_atx_heading(line: &str) -> bool {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return false;
    }
    let hashes = trimmed.chars().take_while(|&c| c == '#').count();
    (1..=6).contains(&hashes)
        && trimmed[hashes..]
            .chars()
            .next()
            .is_some_and(|c| c == ' ' || c == '\t')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn freezes_closed_paragraphs_and_keeps_active_tail() {
        let md = "第一段已完成。\n\n第二段正在流式输出中";
        let split = split_streaming_markdown(md, false);
        assert_eq!(split.frozen, vec!["第一段已完成。"]);
        assert_eq!(split.tail, "第二段正在流式输出中");
        assert!(!split.tail_in_code_fence);
    }

    #[test]
    fn handles_unclosed_and_closed_code_fences() {
        let streaming = "先看代码：\n```rust\nfn main() {\n    println!(\"hi\");";
        let s1 = split_streaming_markdown(streaming, false);
        assert_eq!(s1.frozen, vec!["先看代码："]);
        assert!(s1.tail_in_code_fence);
        assert!(s1.tail.starts_with("```rust"));

        let closed = format!("{streaming}\n}}\n```\n后续解释中");
        let s2 = split_streaming_markdown(&closed, false);
        assert_eq!(s2.frozen.len(), 2);
        assert!(s2.frozen[1].ends_with("```"));
        assert_eq!(s2.tail, "后续解释中");
        assert!(!s2.tail_in_code_fence);
    }

    #[test]
    fn respects_longer_outer_fence_containing_triple_backticks() {
        let md = "````markdown\n```rust\nlet x = 1;\n```\n````\n尾段";
        let split = split_streaming_markdown(md, false);
        assert_eq!(split.frozen.len(), 1);
        assert!(split.frozen[0].contains("let x = 1;"));
        assert_eq!(split.tail, "尾段");
    }

    #[test]
    fn finished_flushes_everything_into_frozen() {
        let md = "# 标题\n\n第一段\n\n第二段";
        let split = split_streaming_markdown(md, true);
        assert_eq!(split.frozen, vec!["# 标题", "第一段", "第二段"]);
        assert!(split.tail.is_empty());
        assert!(!split.tail_in_code_fence);
    }
}
