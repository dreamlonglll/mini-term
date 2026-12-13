//! 屏幕摘要:可视区逐行文本 + 光标位置的 FNV-1a 64。两端同一份代码,用来发现分叉。
//!
//! # 口径
//!
//! - 只看**活动屏的可视区**(`Line(0)..screen_lines`),不看回看、也不看用户翻到了哪里
//!   (`display_offset`):两端各自滚动,回看长短也可以不同(手机端回滚上限另算);
//! - 逐格取字符与它的 0 宽字符,每行裁掉行尾空格,行与行之间插一个 `\n`;
//! - 宽字符的占位格(`WIDE_CHAR_SPACER` / `LEADING_…`)按一个空格算,不管格子里存的是什么
//!   (`\t` 也能写进占位格)。**不能跳过**:快照还原不了的占位格(孤儿占位格、行中间的
//!   `LEADING_…`,见 `snapshot` 模块注释)在手机端退化成普通空白,跳过的话两端摘要永远对不上,
//!   手机端会一遍遍重发快照。按空格算时这些退化只差标记位,摘要一致;正常的宽字符两端都是
//!   「字 + 空格」,照样一致;
//! - 不看颜色与属性:颜色两端各按主题画,属性的分叉不影响读;只看「字对不对、光标在不在」,
//!   这也是手机端肉眼能看出来的那部分;
//! - 光标取 grid 坐标(行、列),不看可见性与待折行。
//!
//! 只拼哈希,不分配:一行的「行尾」先倒着找出来,再正着把字符喂进哈希。

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::Term;
use alacritty_terminal::term::cell::{Cell, Flags};

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

struct Fnv(u64);

impl Fnv {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(FNV_PRIME);
        }
    }

    fn write_char(&mut self, c: char) {
        let mut buf = [0u8; 4];
        self.write(c.encode_utf8(&mut buf).as_bytes());
    }
}

fn is_spacer(cell: &Cell) -> bool {
    cell.flags
        .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
}

/// 行文本里算「空格」的格子:占位格,或者基字是空格、没有 0 宽字符。
fn is_space(cell: &Cell) -> bool {
    is_spacer(cell) || (cell.c == ' ' && cell.zerowidth().is_none_or(<[char]>::is_empty))
}

/// 可视区文本 + 光标的摘要,口径见模块注释。
pub fn screen_digest<T>(term: &Term<T>) -> u64 {
    let grid = term.grid();
    let columns = term.columns();
    let mut hash = Fnv(FNV_OFFSET);
    for line in 0..term.screen_lines() {
        let row = &grid[Line(line as i32)];
        let width = columns.min(row.len());
        let end = (0..width)
            .rev()
            .find(|&col| !is_space(&row[Column(col)]))
            .map_or(0, |col| col + 1);
        for col in 0..end {
            let cell = &row[Column(col)];
            if is_spacer(cell) {
                hash.write(b" ");
                continue;
            }
            hash.write_char(cell.c);
            for &c in cell.zerowidth().unwrap_or(&[]) {
                hash.write_char(c);
            }
        }
        hash.write(b"\n");
    }
    let cursor = grid.cursor.point;
    hash.write(&i64::from(cursor.line.0).to_le_bytes());
    hash.write(&(cursor.column.0 as u64).to_le_bytes());
    hash.0
}

#[cfg(test)]
mod tests {
    use crate::{TermSize, TerminalEmulator};

    fn digest(bytes: &[u8]) -> u64 {
        let e = TerminalEmulator::new(TermSize::new(20, 4));
        e.advance(bytes);
        e.screen_digest()
    }

    #[test]
    fn 文字与光标决定摘要_颜色与行尾空格不算() {
        let base = digest(b"hello\r\nworld");
        assert_eq!(base, digest(b"\x1b[31mhello\x1b[0m\r\nworld"), "颜色不算");
        assert_ne!(base, digest(b"hellO\r\nworld"), "字变了");
        assert_ne!(base, digest(b"hello\r\nworld\x1b[1;1H"), "光标变了");
        assert_ne!(base, digest(b"hellow\r\norld"), "换行位置变了");
        // 行尾空格裁掉:写过空格再回来,与没写过一样
        assert_eq!(
            digest(b"hello\r\nworld   \x1b[2;6H"),
            digest(b"hello\r\nworld"),
            "行尾空格不算"
        );
    }

    #[test]
    fn 宽字符占位按空格算_零宽字符算() {
        assert_ne!(digest("中a".as_bytes()), digest("中 a".as_bytes()));
        assert_ne!(digest("e\u{301}".as_bytes()), digest(b"e"));
        // ECH 抹掉宽字符留下孤儿占位格:与两个普通空格的摘要一样(快照还原不了时按空白写)
        assert_eq!(
            digest("中x\x1b[1;1H\x1b[X".as_bytes()),
            digest(b"  x\x1b[1;1H"),
            "孤儿占位格"
        );
        // 行尾的 `LEADING_WIDE_CHAR_SPACER` 与空格一样被裁掉
        let e = TerminalEmulator::new(TermSize::new(5, 4));
        e.advance("abcd中".as_bytes());
        let f = TerminalEmulator::new(TermSize::new(5, 4));
        f.advance("abcd \r\n中".as_bytes());
        assert_eq!(e.screen_digest(), f.screen_digest(), "行尾占位");
    }
}
