//! 视口的「底部」:平时就是 grid 的最后一行,SSH 接管收场后暂时是**最后一行有内容的地方**。
//!
//! # 为什么需要它
//!
//! 接管收场时本地 shell 的提示符必须写回接管前那一行(conhost 按自己的屏幕模型发绝对行号,
//! 见 [`crate::takeover`])。新终端的提示符就在屏幕最上面几行,写回去之后下面是一大片空行、
//! 远端内容全在回看里 —— 看上去就是断开时被清了屏。
//!
//! grid 不能动,那就动视口:屏幕底部的空行先不露出来,视口往上让出同样多的行给回看。于是
//! 画面与真的在 shell 里敲 `ssh`、退出之后一样:远端内容原地不动,提示符紧跟在收场那一行
//! 下面。之后输出往下走一行,空行就少一行、视口跟着下移一行,看着是普通的往上滚;空行用完
//! 即恢复平常的样子,此后与没有接管过完全一致。
//!
//! # 口径
//!
//! - [`TerminalEmulator::bottom_offset`] 是「在底部」对应的 `display_offset`,平时恒 0;
//! - 判「有没有往回翻」、算滚动条、限住往下滚,一律相对它。所以**滚动视口必须走
//!   [`TerminalEmulator::scroll`] / [`TerminalEmulator::scroll_in`]**,别直接调
//!   `term.scroll_display`(那样能滚过头,露出底部的空行);
//! - 屏幕行 ↔ grid 行的换算仍用原始的 `display_offset`,与它无关;
//! - 藏起来的行数只减不增:光标或内容到过的行不再藏。清屏(`ED 2`、光标在左上角的 `ED 0`、
//!   RIS)直接归零 —— 用户清了屏,提示符就该在最上面;
//! - 程序自己管屏幕时(备用屏 / 鼠标上报)按 0 算:那时屏幕行必须就是 grid 行。

use std::sync::atomic::Ordering;

use alacritty_terminal::grid::{Dimensions, GridCell, Row, Scroll};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Cell;
use alacritty_terminal::term::{Term, TermMode};

use crate::{EventQueue, TerminalEmulator};

/// 这一行一个可见的东西都没有(口径同 alacritty 的 `clear_viewport`:带底色 / 反色的空格算内容)。
pub(crate) fn row_is_blank(row: &Row<Cell>) -> bool {
    (0..row.len()).all(|column| row[Column(column)].is_empty())
}

/// 屏幕底部、光标以下连续的空行数。
fn blank_rows_below(term: &Term<EventQueue>) -> usize {
    let grid = term.grid();
    let cursor = grid.cursor.point.line.0;
    (cursor + 1..grid.screen_lines() as i32)
        .rev()
        .take_while(|&line| row_is_blank(&grid[Line(line)]))
        .count()
}

impl TerminalEmulator {
    /// 「在底部」对应的 `display_offset`,见模块注释。平时恒 0。
    pub fn bottom_offset(&self, term: &Term<EventQueue>) -> usize {
        let hidden = self.hidden_rows.load(Ordering::Relaxed);
        if hidden == 0
            || term
                .mode()
                .intersects(TermMode::ALT_SCREEN | TermMode::MOUSE_MODE)
        {
            return 0;
        }
        hidden.min(term.history_size())
    }

    /// 从底部往回翻了多少行。0 = 在底部。
    pub fn scrolled_lines(&self) -> usize {
        self.with_term(|term| self.scrolled_lines_in(term))
    }

    /// [`Self::scrolled_lines`] 的持锁版本。
    pub fn scrolled_lines_in(&self, term: &Term<EventQueue>) -> usize {
        term.grid()
            .display_offset()
            .saturating_sub(self.bottom_offset(term))
    }

    /// 滚动视口。返回回看位置动没动。
    pub fn scroll(&self, scroll: Scroll) -> bool {
        self.with_term_mut(|term| self.scroll_in(term, scroll))
    }

    /// [`Self::scroll`] 的持锁版本:往下最多滚到 [`Self::bottom_offset`]。
    pub fn scroll_in(&self, term: &mut Term<EventQueue>, scroll: Scroll) -> bool {
        let before = term.grid().display_offset();
        term.scroll_display(scroll);
        self.clamp_to_bottom(term);
        term.grid().display_offset() != before
    }

    fn clamp_to_bottom(&self, term: &mut Term<EventQueue>) {
        let short = self
            .bottom_offset(term)
            .saturating_sub(term.grid().display_offset());
        if short > 0 {
            term.scroll_display(Scroll::Delta(short as i32));
        }
    }

    /// 接管收场:屏幕底部最多藏 `rows` 行空行,视口停到底部。
    pub(crate) fn hide_blank_rows(&self, term: &mut Term<EventQueue>, rows: usize) {
        // 此前清没清过屏与从现在起藏几行无关
        self.parser.lock().cluster.cleared_screen = false;
        let rows = rows.min(blank_rows_below(term)).min(term.history_size());
        self.hidden_rows.store(rows, Ordering::Relaxed);
        self.scroll_in(term, Scroll::Bottom);
    }

    /// 改动 grid 之前问一声:视口此刻是不是停在底部。`None` = 没藏着空行,改完不用管视口。
    pub(crate) fn pinned_to_bottom(&self, term: &Term<EventQueue>) -> Option<bool> {
        (self.hidden_rows.load(Ordering::Relaxed) > 0).then(|| self.scrolled_lines_in(term) == 0)
    }

    /// 改动 grid 之后:重算还能藏几行,原先停在底部的继续停在底部。`pinned` 是改动前
    /// [`Self::pinned_to_bottom`] 的结论;`cleared` 是「清过屏」的标记,用掉了就清零。
    pub(crate) fn settle_bottom(
        &self,
        term: &mut Term<EventQueue>,
        pinned: Option<bool>,
        cleared: &mut bool,
    ) {
        let Some(pinned) = pinned else {
            return;
        };
        // 备用屏期间主屏在非活动 grid 上,看不到也动不了;回到主屏那一批再算(标记也留到那时)
        if term.mode().contains(TermMode::ALT_SCREEN) {
            return;
        }
        if std::mem::take(cleared) {
            self.hidden_rows.store(0, Ordering::Relaxed);
        }
        let hidden = self.hidden_rows.load(Ordering::Relaxed);
        if hidden > 0 {
            let hidden = hidden.min(blank_rows_below(term)).min(term.history_size());
            self.hidden_rows.store(hidden, Ordering::Relaxed);
        }
        let offset = term.grid().display_offset();
        let bottom = self.bottom_offset(term);
        if pinned && offset != bottom {
            term.scroll_display(Scroll::Delta(bottom as i32 - offset as i32));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TermSize;

    /// 20×8:先有 30 行历史,`CSI 2J` 清屏后提示符在第 1 行,底部藏 `rows` 行。
    fn hidden(rows: usize) -> TerminalEmulator {
        let e = TerminalEmulator::with_scrollback(TermSize::new(20, 8), 1000);
        for i in 0..30 {
            e.advance(format!("old{i}\r\n").as_bytes());
        }
        e.advance(b"\x1b[2J\x1b[Hhead\r\n$ ");
        e.with_term_mut(|term| e.hide_blank_rows(term, rows));
        e
    }

    fn offset(e: &TerminalEmulator) -> usize {
        e.with_term(|term| term.grid().display_offset())
    }

    #[test]
    fn 平时底部就是零() {
        let e = TerminalEmulator::with_scrollback(TermSize::new(20, 4), 100);
        for i in 0..10 {
            e.advance(format!("line{i}\r\n").as_bytes());
        }
        assert_eq!(e.with_term(|term| e.bottom_offset(term)), 0);
        assert!(e.scroll(Scroll::Delta(3)));
        assert_eq!(e.scrolled_lines(), 3);
        assert!(e.scroll(Scroll::Bottom));
        assert_eq!((offset(&e), e.scrolled_lines()), (0, 0));
    }

    /// 底部的空行藏着:视口最后一行就是提示符;输出往下走一行视口跟一行,用完恢复平常。
    #[test]
    fn 空行随输出一行行用完() {
        let e = hidden(100);
        assert_eq!(offset(&e), 6, "提示符在第 1 行,下面六行空行全藏");
        assert_eq!(e.scrolled_lines(), 0, "这就是底部,不算往回翻");
        assert_eq!(e.visible_lines()[6..], ["head", "$"]);

        e.advance(b"ls\r\nout");
        assert_eq!(offset(&e), 5);
        assert_eq!(e.visible_lines()[5..], ["head", "$ ls", "out"]);

        e.advance(b"\r\n1\r\n2\r\n3\r\n4\r\n5\r\n6");
        assert_eq!(offset(&e), 0);
        e.scroll(Scroll::Delta(2));
        e.advance(b"\r\n7");
        assert_eq!(offset(&e), 3, "恢复成 alacritty 的老规矩:翻上去就停在原处");
    }

    /// 藏起来的行数只减不增:光标下去过又回来,不再重新藏。
    #[test]
    fn 露出来的行不再藏回去() {
        let e = hidden(100);
        e.advance(b"\r\n\r\n");
        assert_eq!(offset(&e), 4);
        e.advance(b"\x1b[2A");
        assert_eq!(offset(&e), 4);
    }

    /// 往下滚到「底部」为止,滚不出空行来;往回翻着时新输出不拽视口。
    #[test]
    fn 往下滚不露空行且往回翻时不被拽回() {
        let e = hidden(100);
        assert!(!e.scroll(Scroll::Delta(-3)));
        assert!(!e.scroll(Scroll::PageDown));
        assert_eq!(offset(&e), 6);

        assert!(e.scroll(Scroll::Delta(4)));
        assert_eq!(e.scrolled_lines(), 4);
        let before = e.visible_lines();
        e.advance(b"\r\nnew");
        assert_eq!(e.visible_lines(), before, "翻上去看着的内容不动");
        assert!(e.scroll(Scroll::Bottom));
        assert_eq!((offset(&e), e.scrolled_lines()), (5, 0));
    }

    /// 清屏就是清屏:提示符回到屏幕最上面,不再藏空行。只清一部分(TUI 的 `CSI J`)不算。
    #[test]
    fn 清屏后不再藏空行() {
        for clear in [
            &b"\x1b[H\x1b[2J"[..],
            b"\x1b[H\x1b[J",
            b"\x1b[2J\x1b[H",
            b"\x1bc",
        ] {
            let e = hidden(100);
            e.advance(clear);
            e.advance(b"$ ");
            assert_eq!(offset(&e), 0, "{clear:?}");
            assert_eq!(e.visible_lines()[0], "$", "{clear:?}");
        }
        let e = hidden(100);
        e.advance(b"\r\x1b[J$ ");
        assert_eq!(offset(&e), 6);
    }

    /// 备用屏 / 鼠标上报期间屏幕行就是 grid 行;退出来回到原先的底部。
    #[test]
    fn 全屏程序期间按零算() {
        let e = hidden(100);
        e.advance(b"\x1b[?1049h\x1b[Hvim");
        assert_eq!((offset(&e), e.scrolled_lines()), (0, 0));
        assert_eq!(e.visible_lines()[0], "vim");
        e.advance(b"\x1b[?1049l");
        assert_eq!(offset(&e), 6);

        e.advance(b"\x1b[?1000h");
        assert_eq!(offset(&e), 0);
        e.advance(b"\x1b[?1000l");
        assert_eq!(offset(&e), 6);

        // 同一批里清了屏又进备用屏:退出来时照样按清过屏算
        e.advance(b"\x1b[H\x1b[2J\x1b[?1049h");
        e.advance(b"\x1b[?1049l$ ");
        assert_eq!(offset(&e), 0);
        assert_eq!(e.visible_lines()[0], "$");
    }

    /// 改尺寸:变矮时空行先被裁掉;变高时 alacritty 从回看拉行补上,提示符还在最底下。
    #[test]
    fn 改尺寸后提示符仍在最底下() {
        for lines in [5, 12] {
            let e = hidden(100);
            e.resize(TermSize::new(20, lines));
            let visible = e.visible_lines();
            assert_eq!(visible[lines - 2..], ["head", "$"], "{lines} 行");
            assert_eq!(e.scrolled_lines(), 0);
        }
    }

    /// 回看被清掉就没有东西可垫,视口落回 grid。
    #[test]
    fn 清回看后落回_grid() {
        let e = hidden(100);
        e.clear_scrollback();
        assert_eq!((offset(&e), e.scrolled_lines()), (0, 0));
        assert_eq!(e.visible_lines()[..2], ["head", "$"]);

        let e = hidden(100);
        e.advance(b"\x1b[3J");
        assert_eq!((offset(&e), e.scrolled_lines()), (0, 0));
    }

    /// 回看比空行短:藏多少由回看说了算。
    #[test]
    fn 回看不够时只藏得下那么多() {
        let e = TerminalEmulator::with_scrollback(TermSize::new(20, 8), 1000);
        e.advance(b"a\r\nb\r\n\x1b[2J\x1b[H$ ");
        assert_eq!(e.history_lines(), 2);
        e.with_term_mut(|term| e.hide_blank_rows(term, 100));
        assert_eq!(offset(&e), 2);
        assert_eq!(e.visible_lines()[..3], ["a", "b", "$"]);
    }
}
