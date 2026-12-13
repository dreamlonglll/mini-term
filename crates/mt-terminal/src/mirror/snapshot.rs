//! 快照:把 grid 写成一串 VT 字节,喂给同尺寸的全新模拟器后得到与桌面端一致的状态。
//!
//! # 顺序
//!
//! 1. 停在备用屏的,先 `CSI ? 1049 h`(之后写的都落在新模拟器的备用屏上);
//! 2. DECSC 存的光标:摆好位置、模板、字符集再 `ESC 7`。**放在内容之前**:要还原它的
//!    「待折行」得在最后一列写一格,写在内容之前,这一格随后被内容覆盖或保持空白,
//!    不会抹掉内容那一行的 `WRAPLINE`;
//! 3. 内容:主屏是回看最后若干行 + 整屏,从上往下逐行写,写满一屏之后每次换行把最上面
//!    一行顶进回看 —— 回看就是这么长出来的;
//! 4. 滚动区域 → 原点模式(两者都会挪光标,所以在光标之前);
//! 5. REP(`CSI b`)要重复的「上一个字符」与光标:见下;
//! 6. 光标模板(SGR + 超链接)、字符集、模式位、光标样式、SO。这些都不挪光标。
//!
//! 写内容期间新模拟器保持新建时的模式(自动折行开、原点 / 插入 / LNM 关、字符集 ASCII),
//! 格子里存的是字符集映射**之后**的字,原样写回去就对。
//!
//! # 一行怎么写
//!
//! - 逐格写:每格先对齐 SGR 与超链接,再写基字与 0 宽字符(0 宽字符经列宽封装贴回同一格,
//!   emoji 簇照样就地拓宽);宽字符的占位格不写,写宽字符时自然带出来(不成对的见下面
//!   「拆散了的宽字符」);
//! - **软换行**(行尾格带 `WRAPLINE`):整行写满,光标停在最后一列「待折行」,再发一个 HT ——
//!   alacritty 的 `put_tab` 在待折行时只做 `wrapline`(给行尾格打 `WRAPLINE`、换到下一行
//!   行首)不写字,比「接着写下一行的第一个字」干净:不用担心下一行开头的字与上一行末尾
//!   并成一簇;
//! - 行尾是 `LEADING_WIDE_CHAR_SPACER`(宽字符放不下、折到下一行):在最后一列写一个
//!   确定为 2 列的占位字(全角空格),让 alacritty 自己留出这一格并折行,再回行首把下一行
//!   整行 ECH 掉(抹掉占位字;折行滚了屏的话,滚上来的新行是按这一格的底色清空的),下一行
//!   照常从行首写。这一格的属性取自原来那一格;
//! - 硬换行:写到最后一个有内容的格(带背景色的空格也算内容),`CR LF`。换行前 SGR 复位,
//!   因为滚上来的新行按当时的模板底色清空;
//! - 制表符:`put_tab` 只在空格上写 `\t`(只看字,宽字符的占位格也会被写上)、写完把光标挪到
//!   下一个制表位,所以先写空格,这一行换完行之后再回去逐个 `CUP + HT` 补(此时光标不在
//!   待折行,软换行的 `WRAPLINE` 也不受影响);
//! - 一格里 2 列宽的簇却没有 `WIDE_CHAR`(当初写在最后一列时自动折行关着,列宽封装拓不了宽):
//!   照样临时关掉自动折行、在最后一列写它;它本来不在最后一列的(之后被 DCH 挪过来、或者列数
//!   变大了),写完再用 DCH 把它挪回原位(这时它右边还都是空白);
//! - 最底下一行也是软换行(SD / IL 能把折行的那一行推到底):在底行折行就会滚屏,所以写这一行
//!   之前临时把滚动区域收到它上面一行为止 —— 光标在区域下方时 `wrapline` 只打标记、不滚屏,
//!   写完再把区域放开。只有 1、2 行的终端设不出这样的区域,还原不了。
//!
//! # 拆散了的宽字符
//!
//! ICH / DCH / ECH / EL 与插入模式只挪、只抹格子,不管宽字符与占位格成对,会留下三种
//! 「拆散」的状态。照常重放要么写坏(宽字符写在最后一列会折行,整屏错一行),要么看着一样
//! 但之后两端走岔(alacritty 在占位格上写字会顺手清掉左边那格,在最后一列的宽字符上写字
//! 也是),所以逐个还原:
//!
//! - 宽字符右边不是它的占位格(DCH 删掉了占位格、ICH 在占位格上插了空白):照常写,再回到
//!   右边那格把带出来的占位格 ECH 掉,接着写右边那格;
//! - 孤儿占位格(左边的宽字符被 ECH / EL 抹掉,或被 DCH 挪走):就地写一个 2 列占位字,
//!   占位格落在右边一格,再 DCH 1 删掉占位字、占位格左移到位(此时右边还都是空白,DCH
//!   挪不坏别的)。在行尾的(右边没地方)改借左边一格写占位字、再 ECH 掉借道那格补回原样;
//!   软换行的行尾要停在待折行,借道那格等折完行再回头补。左边补不回原样(行首、
//!   `LEADING_…`、孤儿占位格、窄格 2 列簇)的只好按普通空白写;
//! - 最后一列是宽字符(ICH / 插入模式把它的占位格挤出了行尾),连同左边紧挨着的、同样没有
//!   占位格的宽字符:借左边一格,整串往左挪一列写(除了最后一个都按第一种处理),再在借的
//!   那格 ICH 1 把整串推到位、最后那个占位格被挤出行尾,借的那格补回原样。这样的行不当软
//!   换行写(`WRAPLINE` 在原来的行尾格上,早被挤掉了)。
//!
//! 光标与 REP 要重写的格子同理避开这几种;待折行停在它们上面时只好放弃待折行。屏幕摘要把
//! 占位格按空格算,退化成普通空白的占位格不会引起反复重发快照。
//!
//! # 按顺序重放会被并成一簇的相邻格
//!
//! 列宽封装看的是「光标前那一格」:乱序写入(先写右边、再回头写左边)能让两格本可并成
//! 一簇却分着,按顺序重放就并上了。拦不住,只能事后用 CHA 把光标挪回该在的列,别让同一行
//! 后面的格子跟着错位。判据与列宽封装同一份([`joining`])。
//!
//! # 待折行与 REP
//!
//! 「待折行」(`input_needs_wrap`)只能由「在最后一列写一个字」得到,所以光标(以及 DECSC
//! 存的光标)停在待折行时,把最后一列那格(或它左边的宽字符)**原样重写一遍**。重写会改坏
//! 格子的(拆散了的宽字符,或者重写会抹掉软换行的 `WRAPLINE` —— alacritty 写字时把标志位
//! 整个换成模板的)改用另一个办法:关着自动折行在最后一列写一个宽字符,alacritty 这时
//! 一格不写、只置上待折行。DECSC 那份在内容之前写,不受这些影响。
//!
//! REP 重复的是 vte 记着的「上一个打印的字符」,它是解析器私有的。这里由列宽封装跟着记
//! (`Scratch::last_input`),快照的最后一次打印要正好是它:找一格以它结尾的簇原样重写
//! (优先光标前那一格 —— 上一个字多半就写在那)。光标要重写待折行那一格、而那一格恰好
//! 以它结尾时两件事一起办了;改用「关折行写宽字符」时,上一个字本身是不并簇的宽字符就拿它
//! 来写,也一起办了,否则写全角空格、REP 还原不了(两样都得赶上才会遇到)。字符集映射过的字
//! (线框字符集下打的 `q` 存成 `─`)在格子里找不到原字,这时也还原不了。
//!
//! # 不重建的(设计文档已列为限制)
//!
//! 自定义制表位、标题与标题栈、kitty 键盘协议栈、程序改过的调色板(手机端用自己的主题)、
//! kitty 图片锚(私有 scheme 的超链接,不带过去;锚格为了让 `is_empty` 为假改过的前景色
//! 一并按默认色写)、备用屏里的 DECSC(停在主屏时取快照,非活动的备用屏读不到)。
//!
//! 已知做不到逐格一致、但不影响其余格子的:上面说的「本可并成一簇却分在两格」与几种只好
//! 按空白写的孤儿占位格;1、2 行终端最底下一行的 `WRAPLINE`;原点模式下停在滚动区域外的
//! 光标(CUP 只能落进区域);只有 1 行的终端里被顶进回看的那行里的 `\t`;快照第一行是上一行
//! (没带上的回看)的接续这件事 —— 标记在上一行的行尾格上;DCH 从行尾挪到行中间的
//! `WRAPLINE` / `LEADING_WIDE_CHAR_SPACER`(VT 序列只能在行尾打这两个标记)—— 它们只影响
//! 复制时的折行判定,以及之后 ED 2 把多少行顶进回看(alacritty 把带这两个标记的空格算作
//! 有内容),不影响屏幕上的字。

use alacritty_terminal::grid::{Charsets, Cursor, Dimensions, Grid, Row};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags, Hyperlink};
use alacritty_terminal::term::{Term, TermMode};
use alacritty_terminal::vte::ansi::{
    CharsetIndex, Color, CursorShape, CursorStyle, NamedColor, StandardCharset,
};
use unicode_width::UnicodeWidthChar;

use crate::EventQueue;
use crate::kitty;
use crate::screen::row_wraps;
use crate::width::{Joining, cluster_width, joining};

/// 借道用的 2 列占位字(与列宽封装同一个:U+3000 全角空格,unicode-width 口径稳定为 2 列)。
const PLACEHOLDER: char = '\u{3000}';

/// 快照要读的东西。`term` 之外的几样是解析器随身跟着记的(alacritty 不给读回口)。
pub(crate) struct Source<'a> {
    pub term: &'a Term<EventQueue>,
    /// DECSTBM 的跟踪值,见 `Scratch::scroll_region`。
    pub scroll_region: Option<(usize, Option<usize>)>,
    /// SO / SI 选中的字符集,见 `Scratch::active_charset`。
    pub active_charset: CharsetIndex,
    /// vte 记着的上一个打印字符,见 `Scratch::last_input`。
    pub last_input: Option<char>,
}

/// 能用 SGR 设的那几个属性位。
fn sgr_flags() -> Flags {
    Flags::INVERSE
        | Flags::BOLD
        | Flags::ITALIC
        | Flags::ALL_UNDERLINES
        | Flags::DIM
        | Flags::HIDDEN
        | Flags::STRIKEOUT
}

/// 一格的「笔」:SGR 能表达的全部。
#[derive(Clone, Debug, PartialEq)]
struct Pen {
    fg: Color,
    bg: Color,
    flags: Flags,
    underline: Option<Color>,
}

impl Default for Pen {
    fn default() -> Self {
        Self {
            fg: Color::Named(NamedColor::Foreground),
            bg: Color::Named(NamedColor::Background),
            flags: Flags::empty(),
            underline: None,
        }
    }
}

/// SGR 能设出来的命名色:16 色 + 前景 / 背景默认色。别的命名色(暗色、亮前景、光标色)
/// 只有渲染层或 kitty 锚格才会放进格子,按默认色写。
fn settable(color: Color, default: NamedColor) -> Color {
    match color {
        Color::Named(named) if (named as usize) < 16 || named == default => color,
        Color::Named(_) => Color::Named(default),
        other => other,
    }
}

fn pen_of(cell: &Cell) -> Pen {
    Pen {
        fg: settable(cell.fg, NamedColor::Foreground),
        bg: settable(cell.bg, NamedColor::Background),
        flags: cell.flags & sgr_flags(),
        // SGR 58 只设得出 256 色与真彩色
        underline: cell
            .underline_color()
            .filter(|color| !matches!(color, Color::Named(_))),
    }
}

/// 格子上的超链接,kitty 图片锚(私有 scheme)不算。
fn link_of(cell: &Cell) -> Option<Hyperlink> {
    cell.extra.as_ref()?;
    cell.hyperlink()
        .filter(|link| !link.uri().starts_with(kitty::SCHEME))
}

/// 与新建模拟器里的空白格写出来一模一样的格子:不必写。
fn is_blank(cell: &Cell) -> bool {
    if cell.c != ' ' || pen_of(cell) != Pen::default() {
        return false;
    }
    cell.extra.is_none()
        || (cell.zerowidth().is_none_or(<[char]>::is_empty) && link_of(cell).is_none())
}

/// 占位格的左边不是宽字符:它的宽字符被抹掉或挪走了,见模块注释「拆散了的宽字符」。
fn orphan(row: &Row<Cell>, col: usize) -> bool {
    col == 0 || !row[Column(col - 1)].flags.contains(Flags::WIDE_CHAR)
}

/// 最后一个要写的格子之后那一列。宽字符的占位格跟着它的宽字符走,孤儿占位格自己算。
fn content_end(row: &Row<Cell>, columns: usize) -> usize {
    (0..columns.min(row.len()))
        .rev()
        .find(|&col| {
            let cell = &row[Column(col)];
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                orphan(row, col)
            } else {
                !is_blank(cell)
            }
        })
        .map_or(0, |col| {
            let wide = row[Column(col)].flags.contains(Flags::WIDE_CHAR);
            (col + if wide { 2 } else { 1 }).min(columns)
        })
}

/// 最后一列是宽字符(占位格被 ICH 挤出了行尾)时,它连同左边紧挨着的、同样没有占位格的
/// 宽字符这一串的起点。整行都是这样的宽字符时没有借道的地方,不算(按退化处理)。
fn wide_tail_start(row: &Row<Cell>, columns: usize) -> Option<usize> {
    if columns < 2
        || row.len() < columns
        || !row[Column(columns - 1)].flags.contains(Flags::WIDE_CHAR)
    {
        return None;
    }
    let mut start = columns - 1;
    while start > 0 && row[Column(start - 1)].flags.contains(Flags::WIDE_CHAR) {
        start -= 1;
    }
    (start > 0).then_some(start)
}

/// 原样重写这一格不会改到别的格子:不是占位格;宽字符要带着自己的占位格,而且占位格里
/// 存的是空格(重写时占位格按空格写,HT 写进去的 `\t` 就没了)。
fn reprintable(row: &Row<Cell>, col: usize, columns: usize) -> bool {
    let flags = row[Column(col)].flags;
    if flags.contains(Flags::WIDE_CHAR_SPACER) {
        return false;
    }
    !flags.contains(Flags::WIDE_CHAR)
        || (col + 1 < columns && {
            let spacer = &row[Column(col + 1)];
            spacer.flags.contains(Flags::WIDE_CHAR_SPACER) && spacer.c == ' '
        })
}

/// 原样重写这一格(宽字符连同它的占位格)会抹掉 `WRAPLINE`:alacritty 写字时把格子的
/// 标志位整个换成模板的。
fn drops_wrap(row: &Row<Cell>, col: usize, columns: usize) -> bool {
    let flags = row[Column(col)].flags;
    flags.contains(Flags::WRAPLINE)
        || (flags.contains(Flags::WIDE_CHAR)
            && col + 1 < columns
            && row[Column(col + 1)].flags.contains(Flags::WRAPLINE))
}

/// 在一行的前两列重写宽字符时,alacritty 会顺手摘掉上一行行尾的 `LEADING_WIDE_CHAR_SPACER`
/// (`write_at_cursor` 清理宽字符的那一段)。按桌面端的回看算,宁可多躲。
fn clears_leading(grid: &Grid<Cell>, line: usize, col: usize, columns: usize) -> bool {
    let line = line as i32;
    col <= 1
        && grid[Line(line)][Column(col)]
            .flags
            .contains(Flags::WIDE_CHAR)
        && line > -(grid.history_size() as i32)
        && grid[Line(line - 1)][Column(columns - 1)]
            .flags
            .contains(Flags::LEADING_WIDE_CHAR_SPACER)
}

/// 重放写到 `col` 那一刻,列宽封装眼里「光标前那一格」(口径同 `WidthOverride::anchor`)。
fn left_neighbor(row: &Row<Cell>, col: usize) -> Option<&Cell> {
    let mut k = col.checked_sub(1)?;
    if row[Column(k)].flags.contains(Flags::WIDE_CHAR_SPACER) {
        k = k.checked_sub(1)?;
        if !row[Column(k)].flags.contains(Flags::WIDE_CHAR) {
            return None;
        }
    }
    Some(&row[Column(k)])
}

/// 实际写进去的基字:`\t` 这类控制字符先写成空格(`\t` 之后由 HT 补)。
fn base_char(cell: &Cell) -> char {
    if cell.c.is_control() { ' ' } else { cell.c }
}

/// 在 `row` 的 `col` 这一格写 `c`,会不会被列宽封装并进左边那一格的簇。
fn joins(row: &Row<Cell>, col: usize, c: char, text: &mut String) -> bool {
    left_neighbor(row, col).is_some_and(|prev| joining(prev, c, text) != Joining::Separate)
}

/// 按顺序重放时,`row` 的 `col` 这一格会不会被列宽封装并进左边那一格的簇。
fn joins_left(row: &Row<Cell>, col: usize, text: &mut String) -> bool {
    joins(row, col, base_char(&row[Column(col)]), text)
}

/// 一格存的是 2 列宽的簇,却没有 `WIDE_CHAR`(写在最后一列时自动折行关着,没拓成)。
fn narrow_wide(cell: &Cell, text: &mut String) -> bool {
    let zerowidth = cell.zerowidth().unwrap_or(&[]);
    if zerowidth.is_empty() || cell.flags.contains(Flags::WIDE_CHAR) {
        return false;
    }
    text.clear();
    text.push(base_char(cell));
    text.extend(zerowidth);
    cluster_width(text) == 2
}

fn push_num(out: &mut Vec<u8>, mut n: usize) {
    let mut buf = [0u8; 20];
    let mut at = buf.len();
    loop {
        at -= 1;
        buf[at] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    out.extend_from_slice(&buf[at..]);
}

fn push_char(out: &mut Vec<u8>, c: char) {
    let mut buf = [0u8; 4];
    out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
}

/// `;30+n` / `;90+n` / `;38;5;i` / `;38;2;r;g;b` 这一类。默认色不写(前面已经 `0` 复位)。
fn push_color(out: &mut Vec<u8>, color: Color, base: usize, extended: usize, default: NamedColor) {
    match color {
        Color::Named(named) if named == default => {}
        Color::Named(named) => {
            let index = named as usize;
            let code = if index < 8 {
                base + index
            } else {
                base + 60 + index - 8
            };
            out.push(b';');
            push_num(out, code);
        }
        Color::Indexed(index) => {
            out.push(b';');
            push_num(out, extended);
            out.extend_from_slice(b";5;");
            push_num(out, usize::from(index));
        }
        Color::Spec(rgb) => {
            out.push(b';');
            push_num(out, extended);
            out.extend_from_slice(b";2;");
            push_num(out, usize::from(rgb.r));
            out.push(b';');
            push_num(out, usize::from(rgb.g));
            out.push(b';');
            push_num(out, usize::from(rgb.b));
        }
    }
}

/// 一整条 `CSI 0 ; … m`:先复位再逐项设,不依赖之前的状态。
fn push_sgr(out: &mut Vec<u8>, pen: &Pen) {
    out.extend_from_slice(b"\x1b[0");
    for (flag, code) in [
        (Flags::BOLD, &b";1"[..]),
        (Flags::DIM, b";2"),
        (Flags::ITALIC, b";3"),
        (Flags::UNDERLINE, b";4"),
        (Flags::DOUBLE_UNDERLINE, b";4:2"),
        (Flags::UNDERCURL, b";4:3"),
        (Flags::DOTTED_UNDERLINE, b";4:4"),
        (Flags::DASHED_UNDERLINE, b";4:5"),
        (Flags::INVERSE, b";7"),
        (Flags::HIDDEN, b";8"),
        (Flags::STRIKEOUT, b";9"),
    ] {
        if pen.flags.contains(flag) {
            out.extend_from_slice(code);
        }
    }
    push_color(out, pen.fg, 30, 38, NamedColor::Foreground);
    push_color(out, pen.bg, 40, 48, NamedColor::Background);
    if let Some(color) = pen.underline {
        push_color(out, color, 0, 58, NamedColor::Foreground);
    }
    out.push(b'm');
}

/// 用 DECSET / DECRST 设的模式位,按 alacritty 新建 `Term` 的默认值比对。
const DEC_MODES: [(TermMode, u16); 12] = [
    (TermMode::APP_CURSOR, 1),
    (TermMode::LINE_WRAP, 7),
    (TermMode::SHOW_CURSOR, 25),
    (TermMode::MOUSE_REPORT_CLICK, 1000),
    (TermMode::MOUSE_DRAG, 1002),
    (TermMode::MOUSE_MOTION, 1003),
    (TermMode::FOCUS_IN_OUT, 1004),
    (TermMode::UTF8_MOUSE, 1005),
    (TermMode::SGR_MOUSE, 1006),
    (TermMode::ALTERNATE_SCROLL, 1007),
    (TermMode::URGENCY_HINTS, 1042),
    (TermMode::BRACKETED_PASTE, 2004),
];

const CHARSET_SLOTS: [(CharsetIndex, u8); 4] = [
    (CharsetIndex::G0, b'('),
    (CharsetIndex::G1, b')'),
    (CharsetIndex::G2, b'*'),
    (CharsetIndex::G3, b'+'),
];

fn special_graphics(charset: StandardCharset) -> Option<u8> {
    (charset == StandardCharset::SpecialCharacterAndLineDrawing).then_some(b'0')
}

fn back_to_ascii(charset: StandardCharset) -> Option<u8> {
    (charset == StandardCharset::SpecialCharacterAndLineDrawing).then_some(b'B')
}

/// 一行写完之后怎么走。
#[derive(Clone, Copy, PartialEq)]
enum EndWrap {
    /// 硬换行、或者是最后一行:不必停在待折行。
    No,
    /// 软换行,折完行还能回到这一行(屏幕坐标里还在)。
    Revisit,
    /// 软换行,折行就把这一行顶进回看了(只有 1 行的终端)。
    Lost,
}

/// 一边写字节一边记着新模拟器此刻的笔与超链接,只在变了的时候才发序列。
#[derive(Default)]
struct Writer {
    out: Vec<u8>,
    pen: Pen,
    link: Option<Hyperlink>,
    /// 拼簇文本的暂存。
    text: String,
}

impl Writer {
    fn raw(&mut self, bytes: &[u8]) {
        self.out.extend_from_slice(bytes);
    }

    fn set_pen(&mut self, pen: &Pen) {
        if *pen != self.pen {
            push_sgr(&mut self.out, pen);
            self.pen = pen.clone();
        }
    }

    fn set_link(&mut self, link: Option<&Hyperlink>) {
        if link == self.link.as_ref() {
            return;
        }
        match link {
            Some(link) => {
                self.out.extend_from_slice(b"\x1b]8;id=");
                self.out.extend_from_slice(link.id().as_bytes());
                self.out.push(b';');
                self.out.extend_from_slice(link.uri().as_bytes());
                self.out.extend_from_slice(b"\x1b\\");
            }
            None => self.out.extend_from_slice(b"\x1b]8;;\x1b\\"),
        }
        self.link = link.cloned();
    }

    fn style_of(&mut self, cell: &Cell) {
        self.set_pen(&pen_of(cell));
        self.set_link(link_of(cell).as_ref());
    }

    fn reset_pen(&mut self) {
        self.set_pen(&Pen::default());
        self.set_link(None);
    }

    /// 绝对坐标(原点模式关着时)。
    fn cup(&mut self, line: usize, col: usize) {
        self.raw(b"\x1b[");
        push_num(&mut self.out, line + 1);
        self.raw(b";");
        push_num(&mut self.out, col + 1);
        self.raw(b"H");
    }

    /// 原点模式开着时 CUP 相对滚动区域且落不出区域,`origin` 是区域 `[top, bottom)`。
    fn cup_in(&mut self, line: usize, col: usize, origin: Option<(usize, usize)>) {
        match origin {
            Some((top, bottom)) => self.cup(line.clamp(top, bottom - 1) - top, col),
            None => self.cup(line, col),
        }
    }

    /// CHA:只挪列。
    fn cha(&mut self, col: usize) {
        self.raw(b"\x1b[");
        push_num(&mut self.out, col + 1);
        self.raw(b"G");
    }

    /// 基字与 0 宽字符。
    fn glyphs(&mut self, cell: &Cell) {
        push_char(&mut self.out, base_char(cell));
        for &c in cell.zerowidth().unwrap_or(&[]) {
            push_char(&mut self.out, c);
        }
    }

    /// 在光标处(第 `col` 列)写一格:笔、超链接、基字、0 宽字符。写完光标在它后面。
    /// 窄格 2 列簇的写法见模块注释「一行怎么写」。
    fn cell(&mut self, cell: &Cell, col: usize, columns: usize) {
        self.style_of(cell);
        if !narrow_wide(cell, &mut self.text) {
            self.glyphs(cell);
            return;
        }
        let moved = col + 1 < columns;
        if moved {
            self.cha(columns - 1);
        }
        self.raw(b"\x1b[?7l");
        self.glyphs(cell);
        self.raw(b"\x1b[?7h");
        if moved {
            // DCH 补进来的空格按模板底色清,先复位
            self.cha(col);
            self.reset_pen();
            self.raw(b"\x1b[");
            push_num(&mut self.out, columns - 1 - col);
            self.raw(b"P");
            self.cha(col + 1);
        }
    }

    /// 写一行里 `[0, end)` 的格子,遇到 `\t` 记下列号(换完行再补)。拆散了的宽字符见模块
    /// 注释「拆散了的宽字符」。`end_wrap`:这一行写完怎么走;`right_blank`:写到哪里,哪里
    /// 右边就还都是空白(底行软换行的行尾占位格是先写的,不是)。返回折完行之后要回头补的
    /// 一列(见 [`Self::orphan_spacer`])。
    fn cells(
        &mut self,
        row: &Row<Cell>,
        end: usize,
        columns: usize,
        end_wrap: EndWrap,
        right_blank: bool,
        tabs: &mut Vec<usize>,
    ) -> Option<usize> {
        let mut revisit = None;
        let mut col = 0;
        while col < end {
            let cell = &row[Column(col)];
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                // 跟着宽字符的占位格写宽字符时已经带出来了,走到这里的都是孤儿
                if cell.c == '\t' {
                    tabs.push(col);
                }
                revisit = self
                    .orphan_spacer(row, col, columns, right_blank, end_wrap)
                    .or(revisit);
                col += 1;
                continue;
            }
            let wide = cell.flags.contains(Flags::WIDE_CHAR);
            if wide && col + 1 == columns {
                // 最后一列的宽字符由 `wide_tail` 写;走到这里的是它也还原不了的,只好丢掉
                col += 1;
                continue;
            }
            if cell.c == '\t' {
                tabs.push(col);
            }
            let joins = joins_left(row, col, &mut self.text);
            self.cell(cell, col, columns);
            col += if wide { 2 } else { 1 };
            if wide && !row[Column(col - 1)].flags.contains(Flags::WIDE_CHAR_SPACER) {
                // 宽字符右边不是它的占位格:刚带出来的占位格抹回普通空白,接着写右边那格
                col -= 1;
                self.cha(col);
                self.reset_pen();
                self.raw(b"\x1b[X");
                continue;
            }
            if wide && row[Column(col - 1)].c == '\t' {
                // HT 只认格子里的字是不是空格,占位格里也能写进 `\t`
                tabs.push(col - 1);
            }
            if joins && col < columns {
                // 被并进了左边那一格:光标不一定在该在的列上
                self.cha(col);
            }
        }
        revisit
    }

    /// 借道写坏了第 `k` 列之后把原来的格子补回去,写完光标在它右边。`k` 是(跟着宽字符的)
    /// 占位格的,补的是它左边那格宽字符(借道时被连带清掉了)。窄格 2 列簇只补基字:照常写
    /// 会被就地拓宽,把右边摆好的格子又挤掉。
    fn restore_cell(&mut self, row: &Row<Cell>, k: usize) {
        let at = if row[Column(k)].flags.contains(Flags::WIDE_CHAR_SPACER) {
            k - 1
        } else {
            k
        };
        let cell = &row[Column(at)];
        self.cha(at);
        self.style_of(cell);
        if narrow_wide(cell, &mut self.text) {
            push_char(&mut self.out, base_char(cell));
        } else {
            self.glyphs(cell);
        }
    }

    /// 补回第 `k` 列,孤儿占位格也算(此时右边已经写好了)。
    fn restore_at(&mut self, row: &Row<Cell>, k: usize, columns: usize) {
        if row[Column(k)].flags.contains(Flags::WIDE_CHAR_SPACER) && orphan(row, k) {
            self.cha(k);
            self.orphan_spacer(row, k, columns, false, EndWrap::No);
        } else {
            self.restore_cell(row, k);
        }
    }

    /// 第 `p` 列的孤儿占位格,光标此刻在 `p`。写完光标停在 `p` 右边。
    ///
    /// - 右边还都是空白(`right_blank`)、`p` 不在行尾:就地写一个 2 列占位字,占位格落在
    ///   右边一格,再 DCH 1 删掉占位字、占位格左移到位(行尾补进来的是空白);
    /// - 否则借左边一格写占位字把占位格带出来,再把借道那格 ECH 掉、补回原样。左边是行首、
    ///   `LEADING_…`、孤儿占位格或窄格 2 列簇时补不回原样,只好按普通空白写;
    /// - 软换行行尾的那一格写完要停在待折行,回头补左边那格就停不住了:写完占位字就停下,
    ///   返回借道那一列,等折完行再回头补([`Self::revisit`])。折行就把这一行顶进回看的
    ///   (只有 1 行的终端)回不去,按普通空白写。
    fn orphan_spacer(
        &mut self,
        row: &Row<Cell>,
        p: usize,
        columns: usize,
        right_blank: bool,
        end_wrap: EndWrap,
    ) -> Option<usize> {
        let spacer = &row[Column(p)];
        if right_blank && p + 1 < columns {
            self.style_of(spacer);
            push_char(&mut self.out, PLACEHOLDER);
            self.cha(p);
            // DCH 在行尾补的空格按模板底色清,先复位
            self.reset_pen();
            self.raw(b"\x1b[P");
            self.cha(p + 1);
            return None;
        }
        let at_wrap = p + 1 == columns && end_wrap != EndWrap::No;
        let borrowable = p > 0 && {
            let left = &row[Column(p - 1)];
            !left.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER)
                && !(left.flags.contains(Flags::WIDE_CHAR_SPACER) && orphan(row, p - 1))
                && !narrow_wide(left, &mut self.text)
        };
        if !borrowable || (at_wrap && end_wrap == EndWrap::Lost) {
            self.style_of(spacer);
            self.raw(b" ");
            return None;
        }
        self.cha(p - 1);
        self.style_of(spacer);
        push_char(&mut self.out, PLACEHOLDER);
        if at_wrap {
            return Some(p - 1);
        }
        self.cha(p - 1);
        self.raw(b"\x1b[X");
        self.restore_cell(row, p - 1);
        if p + 1 < columns {
            self.cha(p + 1);
        }
        None
    }

    /// 折完行之后回到第 `line` 行,把借道写坏的第 `k` 列补回去(ECH 不碰右边的占位格与它
    /// 身上的 `WRAPLINE`)。
    fn revisit(&mut self, row: &Row<Cell>, line: usize, k: usize) {
        self.cup(line, k);
        self.raw(b"\x1b[X");
        self.restore_cell(row, k);
    }

    /// 最后一列的宽字符连同左边那一串没有占位格的宽字符(`[start, columns)`):借左边一格,
    /// 整串往左挪一列写(除了最后一个,每个写完都把带出来的占位格抹掉),再在借的那格 ICH 1
    /// 把整串推到位、最后那个占位格被挤出行尾,借的那格补回原样。这一行别的格子都已经写好了。
    fn wide_tail(&mut self, row: &Row<Cell>, start: usize, columns: usize) {
        self.cha(start - 1);
        for col in start..columns {
            let cell = &row[Column(col)];
            self.style_of(cell);
            self.glyphs(cell);
            if col + 1 < columns {
                self.cha(col);
                self.reset_pen();
                self.raw(b"\x1b[X");
            }
        }
        // ICH 补进来的空格按模板底色清,先复位
        self.cha(start - 1);
        self.reset_pen();
        self.raw(b"\x1b[@");
        self.restore_at(row, start - 1, columns);
    }

    /// 行尾的 `LEADING_WIDE_CHAR_SPACER`:光标在最后一列,写一个占位宽字符让 alacritty
    /// 留出这一格并折行,再回行首把落下的占位字抹掉(ECH `clear` 格)。
    ///
    /// 折行要是滚了屏,滚上来的新行按写占位字时的模板(也就是这一格的底色)清空,所以平常
    /// 把落到的那一行整行抹掉(`clear` = 列数,这一行本来就该是空的);底行软换行(见 `rows`
    /// 的 `pinned`)不滚屏、占位字落在同一行行首,只抹它占的两格。
    fn leading_spacer(&mut self, spacer: &Cell, clear: usize) {
        self.style_of(spacer);
        push_char(&mut self.out, PLACEHOLDER);
        self.reset_pen();
        self.raw(b"\r\x1b[");
        push_num(&mut self.out, clear);
        self.raw(b"X");
    }

    fn designate(&mut self, charsets: &Charsets, final_byte: fn(StandardCharset) -> Option<u8>) {
        for (index, intro) in CHARSET_SLOTS {
            if let Some(byte) = final_byte(charsets[index]) {
                self.raw(&[0x1b, intro, byte]);
            }
        }
    }

    /// DECSC 存的光标,见模块注释「顺序」第 2 条。
    fn saved_cursor(&mut self, saved: &Cursor<Cell>, columns: usize) {
        let line = saved.point.line.0.max(0) as usize;
        let col = saved.point.column.0;
        self.cup(line, col);
        if saved.input_needs_wrap && col + 1 == columns {
            // 默认笔写一个空格:格子与新建时一样,光标停在原地、置上待折行
            self.reset_pen();
            self.raw(b" ");
        }
        self.style_of(&saved.template);
        self.designate(&saved.charsets, special_graphics);
        self.raw(b"\x1b7");
        self.designate(&saved.charsets, back_to_ascii);
        self.cup(0, 0);
    }

    /// 回看最后 `history` 行 + 整屏,见模块注释「一行怎么写」。
    fn rows(&mut self, grid: &Grid<Cell>, history: usize, columns: usize, screen_lines: usize) {
        let total = history + screen_lines;
        let first = -(history as i32);
        // 新模拟器里正在写的那一行(屏幕坐标)
        let mut at = 0usize;
        let mut tabs: Vec<usize> = Vec::new();
        for index in 0..total {
            let row = &grid[Line(first + index as i32)];
            let last = index + 1 == total;
            let tail = wide_tail_start(row, columns);
            // 最后一列是宽字符的不当折行写(它是被 ICH 推过去的,`WRAPLINE` 早随原来的
            // 行尾格挤掉了)
            let wraps = tail.is_none() && columns.min(row.len()) == columns && row_wraps(row, columns);
            // 最底下一行的软换行:临时收窄滚动区域,折行不滚屏(见模块注释「一行怎么写」)
            let pinned = last && wraps && screen_lines >= 3;
            let wraps = wraps && (!last || pinned);
            let leading = wraps
                && row[Column(columns - 1)]
                    .flags
                    .contains(Flags::LEADING_WIDE_CHAR_SPACER);
            let end = match (wraps, leading, tail) {
                (_, _, Some(start)) => start,
                (true, true, None) => columns - 1,
                (true, false, None) => columns,
                (false, _, None) => content_end(row, columns),
            };
            tabs.clear();
            if pinned {
                self.raw(b"\x1b[1;");
                push_num(&mut self.out, screen_lines - 1);
                self.raw(b"r");
                if leading {
                    // 先折行、抹掉占位字,再从行首写正文
                    self.cup(at, columns - 1);
                    self.leading_spacer(&row[Column(columns - 1)], 2);
                } else {
                    self.cup(at, 0);
                }
            }
            let end_wrap = match (wraps, screen_lines) {
                (false, _) => EndWrap::No,
                (true, 1) => EndWrap::Lost,
                (true, _) => EndWrap::Revisit,
            };
            let revisit = self.cells(row, end, columns, end_wrap, !(pinned && leading), &mut tabs);
            if leading && row[Column(columns - 1)].c == '\t' {
                tabs.push(columns - 1);
            }
            if let Some(start) = tail {
                self.wide_tail(row, start, columns);
            }
            if last {
                if pinned {
                    if !leading {
                        self.reset_pen();
                        self.raw(b"\t");
                    }
                    self.raw(b"\x1b[r");
                }
                if let Some(k) = revisit {
                    self.revisit(row, at, k);
                }
                self.fix_tabs(at, &tabs);
                break;
            }
            if leading {
                self.leading_spacer(&row[Column(columns - 1)], columns);
            } else if wraps {
                self.reset_pen();
                self.raw(b"\t");
            } else {
                self.reset_pen();
                self.raw(b"\r\n");
            }
            let scrolled = at + 1 == screen_lines;
            if (!tabs.is_empty() || revisit.is_some()) && !(scrolled && at == 0) {
                // 折完行回头补这一行:滚了屏的话它已经上移了一行
                let done = if scrolled { at - 1 } else { at };
                if let Some(k) = revisit {
                    self.revisit(row, done, k);
                }
                self.fix_tabs(done, &tabs);
                self.reset_pen();
                self.cup(if scrolled { at } else { at + 1 }, 0);
            }
            if !scrolled {
                at += 1;
            }
        }
    }

    /// 在 `line` 这一行的这几列补上 `\t`:光标挪过去发 HT(那一格此刻是空格)。
    fn fix_tabs(&mut self, line: usize, tabs: &[usize]) {
        for &col in tabs {
            self.cup(line, col);
            self.raw(b"\t");
        }
    }

    /// 光标(含待折行)与 REP 的上一个字符,见模块注释「待折行与 REP」。
    fn cursor(
        &mut self,
        grid: &Grid<Cell>,
        columns: usize,
        origin: Option<(usize, usize)>,
        last_input: Option<char>,
    ) {
        let cursor = &grid.cursor;
        let line = cursor.point.line.0.max(0) as usize;
        let col = cursor.point.column.0;
        let row = &grid[Line(line as i32)];
        let pending = cursor.input_needs_wrap && col + 1 == columns;
        // 待折行:能原样重写那一格就重写;重写会改坏格子的(拆散了的宽字符、会抹掉行尾的
        // `WRAPLINE`)改成关着自动折行、在最后一列写一个宽字符 —— alacritty 这时一格不写,
        // 只置上待折行。写的字顺带当 REP 的上一个字符,能用 `last_input` 就用它
        let base = pending.then(|| wide_base(row, col)).filter(|&base| {
            reprintable(row, base, columns) && !drops_wrap(row, base, columns)
        });
        let stand_in = (pending && base.is_none()).then(|| {
            last_input
                .filter(|&c| {
                    c.width() == Some(2) && !joins(row, columns - 1, c, &mut self.text)
                })
                .unwrap_or(PLACEHOLDER)
        });
        if let Some(c) = last_input {
            let covered = base.is_some_and(|base| cluster_last(&row[Column(base)]) == c)
                || stand_in == Some(c);
            if !covered
                && let Some((l, k)) =
                    rep_candidate(grid, columns, (line, col), c, origin, &mut self.text)
            {
                self.reprint(grid, l, k, columns, origin);
            }
        }
        match (base, stand_in) {
            (Some(base), _) => self.reprint(grid, line, base, columns, origin),
            (None, Some(c)) => {
                self.cup_in(line, col, origin);
                self.raw(b"\x1b[?7l");
                push_char(&mut self.out, c);
                self.raw(b"\x1b[?7h");
            }
            (None, None) => self.cup_in(line, col, origin),
        }
    }

    fn reprint(
        &mut self,
        grid: &Grid<Cell>,
        line: usize,
        col: usize,
        columns: usize,
        origin: Option<(usize, usize)>,
    ) {
        self.cup_in(line, col, origin);
        self.cell(&grid[Line(line as i32)][Column(col)], col, columns);
    }

    fn modes(&mut self, mode: TermMode) {
        let default = TermMode::default();
        for (bit, code) in DEC_MODES {
            let suffix = match (default.contains(bit), mode.contains(bit)) {
                (false, true) => b'h',
                (true, false) => b'l',
                _ => continue,
            };
            self.raw(b"\x1b[?");
            push_num(&mut self.out, usize::from(code));
            self.out.push(suffix);
        }
        if mode.contains(TermMode::INSERT) {
            self.raw(b"\x1b[4h");
        }
        if mode.contains(TermMode::LINE_FEED_NEW_LINE) {
            self.raw(b"\x1b[20h");
        }
        if mode.contains(TermMode::APP_KEYPAD) {
            self.raw(b"\x1b=");
        }
    }

    fn cursor_style(&mut self, style: CursorStyle) {
        if style == CursorStyle::default() {
            return;
        }
        let code = match style.shape {
            CursorShape::Block => 1,
            CursorShape::Underline => 3,
            CursorShape::Beam => 5,
            // DECSCUSR 设不出来的形状
            CursorShape::HollowBlock | CursorShape::Hidden => return,
        } + usize::from(!style.blinking);
        self.raw(b"\x1b[");
        push_num(&mut self.out, code);
        self.raw(b" q");
    }
}

/// 光标落在宽字符的占位格上时,要重写的是它左边那格宽字符本身。
fn wide_base(row: &Row<Cell>, col: usize) -> usize {
    if row[Column(col)].flags.contains(Flags::WIDE_CHAR_SPACER) && !orphan(row, col) {
        col - 1
    } else {
        col
    }
}

/// 一格簇文本的最后一个字符(vte 的「上一个打印字符」就是它)。
fn cluster_last(cell: &Cell) -> char {
    cell.zerowidth()
        .and_then(<[char]>::last)
        .copied()
        .unwrap_or(cell.c)
}

/// 找一格「以 `c` 结尾、原样重写不改任何东西」的格子:光标前那格优先,再从光标往回、
/// 再往后扫可视区。原点模式下只找滚动区域里的(CUP 到不了区域外)。
fn rep_candidate(
    grid: &Grid<Cell>,
    columns: usize,
    (line, col): (usize, usize),
    c: char,
    origin: Option<(usize, usize)>,
    text: &mut String,
) -> Option<(usize, usize)> {
    let screen_lines = grid.screen_lines();
    let (top, bottom) = origin.unwrap_or((0, screen_lines));
    let mut usable = |l: usize, k: usize| -> bool {
        if l < top || l >= bottom {
            return false;
        }
        let row = &grid[Line(l as i32)];
        if k >= columns.min(row.len()) {
            return false;
        }
        let cell = &row[Column(k)];
        // 占位格写不出来;`WRAPLINE` 重写一遍就没了;控制字符(`\t`)写不回原样;拆散了的
        // 宽字符、会摘掉上一行行尾标记的宽字符重写会改到别的格子
        let skip = Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER;
        !cell.flags.intersects(skip)
            && !cell.c.is_control()
            && cluster_last(cell) == c
            && reprintable(row, k, columns)
            && !drops_wrap(row, k, columns)
            && !clears_leading(grid, l, k, columns)
            && !narrow_wide(cell, text)
            && !joins_left(row, k, text)
    };
    // 光标前那一格(跳过宽字符的占位格)
    if col > 0 {
        let k = wide_base(&grid[Line(line as i32)], col - 1);
        if usable(line, k) {
            return Some((line, k));
        }
    }
    // 光标所在行往前、再往上逐行,最后是光标之后的部分
    let before = (0..=line).rev().flat_map(|l| {
        let end = if l == line { col } else { columns };
        (0..end).rev().map(move |k| (l, k))
    });
    let after = (col..columns)
        .map(|k| (line, k))
        .chain((line + 1..screen_lines).flat_map(|l| (0..columns).map(move |k| (l, k))));
    before.chain(after).find(|&(l, k)| usable(l, k))
}

/// 滚动区域 `[top, bottom)`(屏幕行号),口径同 alacritty `set_scrolling_region`。
fn region_bounds(region: Option<(usize, Option<usize>)>, screen_lines: usize) -> (usize, usize) {
    match region {
        Some((top, bottom)) => {
            let top = top.saturating_sub(1).min(screen_lines);
            let bottom = bottom.unwrap_or(screen_lines).min(screen_lines);
            if top < bottom {
                (top, bottom)
            } else {
                (0, screen_lines)
            }
        }
        None => (0, screen_lines),
    }
}

/// 生成快照字节,见模块注释。调用方持着 term 锁与解析器锁,并已确认解析器空闲、
/// 没有同步块在攒。
pub(crate) fn encode(src: &Source<'_>, max_history_lines: usize) -> Vec<u8> {
    let term = src.term;
    let grid = term.grid();
    let columns = term.columns();
    let screen_lines = term.screen_lines();
    let mode = *term.mode();
    let alt_screen = mode.contains(TermMode::ALT_SCREEN);
    let history = if alt_screen {
        0
    } else {
        grid.history_size().min(max_history_lines)
    };

    let mut w = Writer::default();
    if alt_screen {
        w.raw(b"\x1b[?1049h");
    }
    if grid.saved_cursor != Cursor::default() {
        w.saved_cursor(&grid.saved_cursor, columns);
    }
    w.rows(grid, history, columns, screen_lines);
    w.reset_pen();

    if let Some((top, bottom)) = src.scroll_region {
        w.raw(b"\x1b[");
        push_num(&mut w.out, top);
        if let Some(bottom) = bottom {
            w.raw(b";");
            push_num(&mut w.out, bottom);
        }
        w.raw(b"r");
    }
    let origin = mode
        .contains(TermMode::ORIGIN)
        .then(|| region_bounds(src.scroll_region, screen_lines));
    if origin.is_some() {
        w.raw(b"\x1b[?6h");
    }

    w.cursor(grid, columns, origin, src.last_input);
    w.style_of(&grid.cursor.template);
    w.designate(&grid.cursor.charsets, special_graphics);
    w.modes(mode);
    w.cursor_style(term.cursor_style());
    if src.active_charset == CharsetIndex::G1 {
        // SO:G1 生效(vte 只认 SO / SI,G2 / G3 选不中)
        w.raw(b"\x0e");
    }
    w.out
}
