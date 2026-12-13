//! 镜像流的端到端用例。
//!
//! - **往返矩阵**:把模拟器 A 推到各种状态 → 快照 → 喂给全新的 B → 逐格比(字符、0 宽字符、
//!   标志位、前景、背景、下划线色、超链接)、比光标(含待折行)、DECSC、模式位、滚动区域、
//!   模板、字符集、光标样式;再给 A、B 喂同一段后续字节,再比一次;
//! - **随机流**:模拟桌面端随机分批喂 PTY 字节、定时器随机强制释放同步块,流任务按日志随机
//!   合批转发、手机端照应用(`NeedReset` 就重拿快照),手机端每次追平都逐格比一遍;
//! - 日志、代号、快照前提、分批无关的单项用例。

use std::time::{Duration, Instant};

use alacritty_terminal::grid::{Charsets, Cursor, Dimensions};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::vte::ansi::{CharsetIndex, Color, CursorStyle};

use super::*;
use crate::{SyncRelease, TermSize, TerminalEmulator};

/// 手机端模拟器的回滚上限(设计文档的 `PHONE_SCROLLBACK`)。
const PHONE_SCROLLBACK: usize = 5000;

fn far_future() -> Instant {
    Instant::now() + Duration::from_secs(3600)
}

/// 确定性的伪随机(xorshift),不为测试引随机数依赖。
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

// ───────────────────────── 逐格比对 ─────────────────────────

/// 一格里两端应当一致的东西。超链接只比 uri:没写 id 的链接由 alacritty 按进程内的
/// 计数器起名,两个模拟器各起各的(手机端本来也不显示超链接)。
#[derive(Clone, Debug, PartialEq)]
struct CellState {
    c: char,
    zerowidth: Vec<char>,
    flags: Flags,
    fg: Color,
    bg: Color,
    underline: Option<Color>,
    link: Option<String>,
}

fn cell_state(cell: &Cell) -> CellState {
    CellState {
        c: cell.c,
        zerowidth: cell.zerowidth().map(<[char]>::to_vec).unwrap_or_default(),
        flags: cell.flags,
        fg: cell.fg,
        bg: cell.bg,
        underline: cell.underline_color(),
        link: cell.hyperlink().map(|link| link.uri().to_owned()),
    }
}

#[derive(Clone, Debug, PartialEq)]
struct CursorState {
    point: (i32, usize),
    input_needs_wrap: bool,
    template: CellState,
    charsets: Charsets,
}

fn cursor_state(cursor: &Cursor<Cell>) -> CursorState {
    CursorState {
        point: (cursor.point.line.0, cursor.point.column.0),
        input_needs_wrap: cursor.input_needs_wrap,
        template: cell_state(&cursor.template),
        charsets: cursor.charsets,
    }
}

#[derive(Debug, PartialEq)]
struct State {
    size: (usize, usize),
    /// 回看最后若干行,旧的在前。
    history: Vec<Vec<CellState>>,
    screen: Vec<Vec<CellState>>,
    cursor: CursorState,
    saved_cursor: CursorState,
    mode: TermMode,
    scroll_region: Option<(usize, Option<usize>)>,
    active_charset: CharsetIndex,
    cursor_style: CursorStyle,
}

/// 活动屏:回看最后 `history` 行 + 整屏,以及光标与各项状态。行中间的 `WRAPLINE` /
/// `LEADING_WIDE_CHAR_SPACER`(DCH 从行尾挪过来的)不比:快照还原不了,见 `snapshot`
/// 模块注释「不重建的」。
fn capture(e: &TerminalEmulator, history: usize) -> State {
    let term = e.term.lock();
    let parser = e.parser.lock();
    let grid = term.grid();
    let columns = term.columns();
    let row = |line: i32| -> Vec<CellState> {
        (0..columns)
            .map(|col| {
                let mut state = cell_state(&grid[Line(line)][Column(col)]);
                if col + 1 < columns {
                    state
                        .flags
                        .remove(Flags::WRAPLINE | Flags::LEADING_WIDE_CHAR_SPACER);
                }
                state
            })
            .collect()
    };
    let history = history.min(grid.history_size()) as i32;
    State {
        size: (columns, term.screen_lines()),
        history: (-history..0).map(row).collect(),
        screen: (0..term.screen_lines() as i32).map(row).collect(),
        cursor: cursor_state(&grid.cursor),
        saved_cursor: cursor_state(&grid.saved_cursor),
        mode: *term.mode(),
        scroll_region: parser.cluster.scroll_region,
        active_charset: parser.cluster.active_charset,
        cursor_style: term.cursor_style(),
    }
}

fn history_size(e: &TerminalEmulator) -> usize {
    e.with_term(|t| t.grid().history_size())
}

fn row_text(row: &[CellState]) -> String {
    row.iter()
        .filter(|cell| !cell.flags.contains(Flags::WIDE_CHAR_SPACER))
        .flat_map(|cell| std::iter::once(cell.c).chain(cell.zerowidth.iter().copied()))
        .collect()
}

/// 第一处不同,给人看的。
fn first_diff(desktop: &State, phone: &State) -> Option<String> {
    if desktop.size != phone.size {
        return Some(format!("尺寸 {:?} ≠ {:?}", desktop.size, phone.size));
    }
    for (name, a, b) in [
        ("回看", &desktop.history, &phone.history),
        ("屏幕", &desktop.screen, &phone.screen),
    ] {
        if a.len() != b.len() {
            return Some(format!("{name}行数 {} ≠ {}", a.len(), b.len()));
        }
        for (line, (x, y)) in a.iter().zip(b).enumerate() {
            if let Some(col) = (0..x.len()).find(|&col| x[col] != y[col]) {
                return Some(format!(
                    "{name}第 {line} 行第 {col} 列\n  桌面 {:?}\n  手机 {:?}\n  桌面整行 {:?}\n  手机整行 {:?}",
                    x[col],
                    y[col],
                    row_text(x),
                    row_text(y)
                ));
            }
        }
    }
    let fields: [(&str, String, String); 7] = [
        (
            "光标",
            format!("{:?}", desktop.cursor),
            format!("{:?}", phone.cursor),
        ),
        (
            "DECSC",
            format!("{:?}", desktop.saved_cursor),
            format!("{:?}", phone.saved_cursor),
        ),
        (
            "模式位",
            format!("{:?}", desktop.mode),
            format!("{:?}", phone.mode),
        ),
        (
            "滚动区域",
            format!("{:?}", desktop.scroll_region),
            format!("{:?}", phone.scroll_region),
        ),
        (
            "SO/SI",
            format!("{:?}", desktop.active_charset),
            format!("{:?}", phone.active_charset),
        ),
        (
            "光标样式",
            format!("{:?}", desktop.cursor_style),
            format!("{:?}", phone.cursor_style),
        ),
        ("整体", format!("{desktop:?}"), format!("{phone:?}")),
    ];
    fields
        .into_iter()
        .find(|(_, a, b)| a != b)
        .map(|(name, a, b)| format!("{name}\n  桌面 {a}\n  手机 {b}"))
}

/// 手机端(回看是桌面端回看的后缀)与桌面端的第一处不同;摘要也要一致。
fn mirror_diff(desktop: &TerminalEmulator, phone: &TerminalEmulator) -> Option<String> {
    let history = history_size(desktop).min(history_size(phone));
    let (a, b) = (capture(desktop, history), capture(phone, history));
    first_diff(&a, &b).or_else(|| {
        (desktop.screen_digest() != phone.screen_digest()).then(|| "摘要不同".to_owned())
    })
}

fn assert_mirrors(desktop: &TerminalEmulator, phone: &TerminalEmulator, context: &str) {
    if let Some(diff) = mirror_diff(desktop, phone) {
        panic!("{context}:{diff}");
    }
}

/// 给人看的字节:可见 ASCII 原样,其余转义。
fn escaped(bytes: &[u8]) -> String {
    bytes.escape_ascii().to_string()
}

/// 手机端:按快照尺寸新建、喂快照字节。
fn phone_from(snapshot: &MirrorSnapshot) -> TerminalEmulator {
    let phone = TerminalEmulator::with_scrollback(
        TermSize::new(snapshot.cols.into(), snapshot.rows.into()),
        PHONE_SCROLLBACK,
    );
    phone.mirror_apply(&snapshot.data);
    phone
}

// ───────────────────────── 往返矩阵 ─────────────────────────

/// 各用例共用的后续字节:用到模板、待折行、SO / SI、DECRC、制表位、滚动、插删、REP。
const TAIL: &[u8] = b"Zq\x0eq\x0fq\x1b8R\x1b[2;1H\x1b[1;31mcolor\x1b[0m\t\tT\r\n\n\n\n\n\n\nend\x1b[3A\x1b[2Ldel\x1b[1Pins\x1b[2@x\x1b[3bY";

struct Case {
    name: &'static str,
    size: (usize, usize),
    /// 快照带多少行回看。
    history: usize,
    setup: Vec<u8>,
    /// 快照之后先喂这段(专测某个状态),再喂 [`TAIL`]。
    then: Vec<u8>,
}

fn case(name: &'static str, setup: impl AsRef<[u8]>) -> Case {
    Case {
        name,
        size: (20, 6),
        history: 1000,
        setup: setup.as_ref().to_vec(),
        then: Vec::new(),
    }
}

impl Case {
    fn then(mut self, bytes: impl AsRef<[u8]>) -> Self {
        self.then = bytes.as_ref().to_vec();
        self
    }

    fn size(mut self, columns: usize, lines: usize) -> Self {
        self.size = (columns, lines);
        self
    }

    fn history(mut self, lines: usize) -> Self {
        self.history = lines;
        self
    }
}

fn cases() -> Vec<Case> {
    let many_lines: String = (0..50).map(|i| format!("line-{i}\r\n")).collect();
    vec![
        case("空终端", ""),
        case(
            "颜色与属性",
            "\x1b[31mred\x1b[0m \x1b[1;3;4mbiu\x1b[0m\r\n\x1b[2;7;8;9mdhs\x1b[0m \
             \x1b[4:3;58;5;196mcurl\x1b[0m\r\n\x1b[38;5;200;48;2;1;2;3mx\x1b[0m\
             \x1b[91;102mbright\x1b[0m\x1b[4:2mdbl\x1b[4:4mdot\x1b[4:5mdash\
             \x1b[58;2;9;8;7;4mU\x1b[0m\x1b[38;5;3mi3",
        ),
        case(
            "软折行与硬换行",
            "0123456789abcdefghijKLMNOPQRSTUVWXYZ0123456789\r\nshort\r\n\r\nafter blank",
        ),
        case(
            "宽字符与行尾占位",
            "中文字符混排abc\r\n0123456789012345678中x\r\n全角",
        ),
        case(
            "emoji 簇",
            "❤\u{FE0F}👍🏽👨\u{200D}👩\u{200D}👧🇨🇳1\u{FE0F}\u{20E3}e\u{301}\r\n\
             abcdefghijklmnopqrs❤\u{FE0F}z",
        ),
        case(
            "带背景色的空白",
            "\x1b[44m   \x1b[0m mid \x1b[41m\x1b[K\x1b[0m\r\nabc\x1b[45m\x1b[3X\x1b[0m\
             \x1b[6Cend\r\n\x1b[42m\x1b[2J\x1b[0m\x1b[Hgreen-cleared",
        ),
        case(
            "超链接",
            "\x1b]8;id=a;https://a.example\x1b\\link\x1b]8;;\x1b\\ \
             \x1b]8;;https://b.example/x;y\x1b\\auto\x1b]8;;\x1b\\ \
             \x1b]8;;https://c.example\x07open",
        ),
        case(
            "超链接与宽字符",
            "\x1b]8;;https://w.example\x1b\\中文\x1b]8;;\x1b\\后",
        ),
        case(
            "备用屏",
            "main-1\r\nmain-2\x1b[?1049h\x1b[2;3H\x1b[33malt\x1b[0m\x1b[6;1Hbottom",
        ),
        case(
            "备用屏里的 DECSC",
            "\x1b[?1049h\x1b[3;3H\x1b[31m\x1b7\x1b[0m\x1b[Hx",
        ),
        case("光标在行尾待折行", "ABCDEFGHIJKLMNOPQRST"),
        case("宽字符在行尾待折行", "ABCDEFGHIJKLMNOPQR中"),
        case("emoji 在行尾待折行", "ABCDEFGHIJKLMNOPQR❤\u{FE0F}"),
        case(
            "DECSC 带属性与字符集",
            "\x1b[3;5H\x1b[35;1m\x1b(0\x1b7\x1b(B\x1b[0m\x1b[1;1Hhello",
        ),
        case(
            "DECSC 在行尾待折行",
            "\x1b[2;1HABCDEFGHIJKLMNOPQRST\x1b7\x1b[5;1Hmore",
        ),
        case(
            "滚动区域与原点模式",
            "top\r\n\x1b[2;5r\x1b[?6h\x1b[3;2Hin-region",
        ),
        case("只设了上边的滚动区域", "a\r\nb\r\n\x1b[3r\x1b[4;1Hc"),
        case(
            "模式位",
            "\x1b[?1h\x1b=\x1b[?2004h\x1b[?1002h\x1b[?1006h\x1b[?1004h\x1b[?7l\x1b[?25l\
             \x1b[4h\x1b[20h\x1b[?1007l\x1b[?1042lmodes",
        ),
        case(
            "模板悬空",
            "text\x1b[1;32;48;5;17m\x1b]8;;https://t.example\x1b\\",
        ),
        case(
            "字符集与 SO",
            "\x1b)0\x0eqx\x0fqx\r\n\x1b(0lqk\x1b(B\x1b)0\x0e",
        ),
        case("制表符", "a\tb\tc\r\n\td\r\nABCDEFGHIJKLMNOP\tQ\tR"),
        case("REP 重复光标前一格", "hello x").then("\x1b[3b"),
        case("REP 重复零宽字符", "cafe\u{301}").then("\x1b[2b"),
        case("REP 的字在行尾待折行", "ABCDEFGHIJKLMNOPQRSz").then("\x1b[2b"),
        case("REP 的字在别处", "abc\x1b[4;3H").then("\x1b[3b"),
        case("光标样式", "\x1b[5 q"),
        case("光标样式与闪烁位", "\x1b[4 q\x1b[?12h"),
        case("大量回看", &many_lines),
        case("回看只带一截", &many_lines).history(10),
        case("不带回看", &many_lines).history(0),
        case(
            "关自动折行时行尾的窄格 2 列簇",
            "\x1b[?7lABCDEFGHIJKLMNOPQRS❤\u{FE0F}",
        ),
        case(
            "窄格 2 列簇被 DCH 挪到行中",
            "\x1b[?7lABCDEFGHIJKLMNOPQRS❤\u{FE0F}\x1b[1;5H\x1b[3P\x1b[?7h",
        ),
        case("宽字符被覆盖一半", "中文\x1b[1;2Hx"),
        // 拆散了的宽字符(见 snapshot 模块注释)。后续字节先在拆散处写字:alacritty 在孤儿
        // 占位格、最后一列的宽字符上写字会顺手清掉左边那格,两端要清得一样
        case(
            "ICH 把宽字符挤到最后一列",
            "012345678901234567中\x1b[1;1H\x1b[@",
        )
        .then("\x1b[1;20Hw\x1b[1;5H"),
        case(
            "插入模式把宽字符挤到最后一列",
            "012345678901234567中\x1b[1;1H\x1b[4hA\x1b[4l",
        )
        .then("\x1b[1;20Hw"),
        case(
            "最后一列的宽字符左边是宽字符",
            "0123456789012345中文\x1b[1;1H\x1b[@",
        )
        .then("\x1b[1;20Hw"),
        case(
            "最后一列连着一串没有占位格的宽字符",
            "01234567890123中文\x1b[1;16H\x1b[P\x1b[1;1H\x1b[4@",
        )
        .then("\x1b[1;19Hw"),
        case("DCH 删掉宽字符的占位格", "中文abc\x1b[1;2H\x1b[P").then("\x1b[1;1Hw"),
        case("ICH 插在占位格上", "中文abc\x1b[1;2H\x1b[@").then("\x1b[1;3Hw"),
        case("ECH 抹掉宽字符留下占位格", "x中文abc\x1b[1;2H\x1b[X").then("\x1b[1;3Hw"),
        case("EL 1 抹到宽字符为止", "ab中文\x1b[1;3H\x1b[1K").then("\x1b[1;4Hw"),
        case("行首的孤儿占位格", "中文\x1b[1;1H\x1b[P"),
        case(
            "软折行行尾的孤儿占位格",
            "012345678901234567中xyz\x1b[1;19H\x1b[X",
        )
        .then("\x1b[1;20Hw"),
        case(
            "底行是软折行_行尾是孤儿占位格",
            "\x1b[5;1H012345678901234567中xyz\x1b[5;19H\x1b[X\x1b[1T\x1b[2;1H",
        ),
        case(
            "回看里软折行行尾的孤儿占位格",
            "012345678901234567中xyz\x1b[1;19H\x1b[X\x1b[6;1H\n\n\n",
        ),
        case(
            "DCH 把软折行的行尾挪到行中间",
            "0123456789abcdefghijKLM\x1b[1;5H\x1b[3P",
        ),
        case("2J 之后", "a\r\nb\r\n\x1b[2J\x1b[Hc"),
        case(
            "底行是软折行",
            "\x1b[5;1HABCDEFGHIJKLMNOPQRSTUVWXY\x1b[1T\x1b[2;1H",
        ),
        case(
            "底行是宽字符行尾占位",
            "\x1b[5;1H0123456789012345678中x\x1b[1T\x1b[2;1H",
        ),
        case(
            "软折行连续跨过屏幕底",
            "0123456789abcdefghij0123456789abcdefghij0123456789abcdefghij\
             0123456789abcdefghij0123456789abcdefghij0123456789abcdefghij\
             0123456789abcdefghij0123456789abcdefghij",
        ),
        case("窄终端里的宽字符与制表符", "中\t文\r\n\tx中").size(3, 4),
        case("DECALN", "\x1b#8\x1b[3;3H"),
        case("RIS 之后", "garbage\x1b[31m\x1b[?1h\x1bcclean"),
    ]
}

/// **守门**:各种状态下「快照 → 新模拟器」与桌面端逐格一致,再喂同一段后续字节仍一致。
#[test]
fn 往返矩阵_快照还原与后续字节都一致() {
    for case in cases() {
        let desktop =
            TerminalEmulator::with_scrollback(TermSize::new(case.size.0, case.size.1), 1000);
        desktop.advance(&case.setup);
        let snapshot = desktop
            .mirror_snapshot(case.history)
            .unwrap_or_else(|err| panic!("{}:取不到快照 {err:?}", case.name));
        assert_eq!(
            (snapshot.cols as usize, snapshot.rows as usize),
            case.size,
            "{}",
            case.name
        );
        assert_eq!(snapshot.seq, desktop.mirror_cursor().seq, "{}", case.name);
        let phone = phone_from(&snapshot);
        assert!(
            history_size(&phone) <= case.history,
            "{}:回看不超过要求的行数",
            case.name
        );
        assert_mirrors(&desktop, &phone, &format!("{}(快照之后)", case.name));
        for bytes in [&case.then[..], TAIL] {
            desktop.advance(bytes);
            phone.mirror_apply(bytes);
        }
        assert_mirrors(&desktop, &phone, &format!("{}(后续字节之后)", case.name));
    }
}

/// REP 要重复的字确实还原了:快照之后的 `CSI 3 b` 在两端重复同一个字。
#[test]
fn rep_的上一个字符随快照还原() {
    let desktop = TerminalEmulator::new(TermSize::new(20, 4));
    desktop.advance(b"abc\x1b[3;1H");
    let phone = phone_from(&desktop.mirror_snapshot(100).expect("空闲"));
    for e in [&desktop, &phone] {
        e.advance(b"\x1b[3b");
    }
    assert_eq!(phone.visible_lines()[2], "ccc");
    assert_eq!(desktop.visible_lines(), phone.visible_lines());
}

/// kitty 图片锚(私有 scheme 的超链接)不带进快照。
#[test]
fn kitty_锚不带进快照() {
    let desktop = TerminalEmulator::new(TermSize::new(20, 4));
    // 开关关着时这条标记就是普通 OSC 8,格子上挂着私有 scheme 的链接
    desktop.advance(b"\x1b]8;;mt-kitty:00:1\x1b\\img\x1b]8;;\x1b\\ \x1b]8;;https://ok\x1b\\ok");
    let snapshot = desktop.mirror_snapshot(100).expect("空闲");
    let data = String::from_utf8_lossy(&snapshot.data);
    assert!(!data.contains("mt-kitty"), "{data:?}");
    assert!(data.contains("https://ok"));
    let phone = phone_from(&snapshot);
    phone.with_term(|t| {
        assert_eq!(t.grid()[Line(0)][Column(0)].hyperlink(), None);
        assert!(t.grid()[Line(0)][Column(4)].hyperlink().is_some());
    });
    assert_eq!(phone.visible_lines(), desktop.visible_lines());
}

// ───────────────────────── 随机流 ─────────────────────────

/// 偏向转义序列与宽字符的随机流的组成部分。刻意不放的(都是模块注释里列过的已知限制,
/// 放进来只会让用例随机地红):自定义制表位(HTS / TBC)、原点模式、改尺寸(另有用例)、
/// 备用屏里存 DECSC(由生成器拦着)、乱序拼出「本可并成一簇」的相邻格(只放整簇)、
/// 线框字符集下的 REP(REP 只跟大写字母 / 数字 / 非 ASCII)。
const TOKENS: &[&[u8]] = &[
    // 文字(多放几份,屏幕才写得满)
    b"hello",
    b"hello",
    b"x",
    b"0123456789",
    b"0123456789",
    b"The quick brown fox ",
    "中文".as_bytes(),
    "宽字符测试".as_bytes(),
    "❤\u{FE0F}".as_bytes(),
    "👍🏽".as_bytes(),
    "👨\u{200D}👩\u{200D}👧".as_bytes(),
    "🇨🇳".as_bytes(),
    "e\u{301}".as_bytes(),
    "1\u{FE0F}\u{20E3}".as_bytes(),
    // 半截 UTF-8(相邻两段拼起来才是一个字)与非法字节
    b"\xe4\xb8",
    b"\xad",
    b"\xc3",
    b"\xa9",
    b"\xf0\x9f",
    b"\x98\x80",
    b"\xff",
    b"\x80",
    // 控制字符
    b"\r\n",
    b"\r\n",
    b"\n",
    b"\r",
    b"\t",
    b"\x08",
    b"\x07",
    b"\x0e",
    b"\x0f",
    // 光标
    b"\x1b[H",
    b"\x1b[3;5H",
    b"\x1b[10;80H",
    b"\x1b[2A",
    b"\x1b[3B",
    b"\x1b[4C",
    b"\x1b[2D",
    b"\x1b[7G",
    b"\x1b[2d",
    b"\x1b7",
    b"\x1b8",
    b"\x1b[s",
    b"\x1b[u",
    b"\x1bD",
    b"\x1bM",
    b"\x1bE",
    // 擦除与插删
    b"\x1b[K",
    b"\x1b[1K",
    b"\x1b[2K",
    b"\x1b[J",
    b"\x1b[1J",
    b"\x1b[2J",
    b"\x1b[3J",
    b"\x1b[2X",
    b"\x1b[2P",
    b"\x1b[2@",
    b"\x1b[2L",
    b"\x1b[2M",
    b"\x1b[2S",
    b"\x1b[2T",
    // SGR
    b"\x1b[0m",
    b"\x1b[1;31m",
    b"\x1b[2;4:3;58;5;99m",
    b"\x1b[7m",
    b"\x1b[38;2;10;20;30;48;5;200m",
    b"\x1b[44m",
    b"\x1b[9;3m",
    b"\x1b[22;24;27m",
    // 超链接
    b"\x1b]8;id=k;https://a.example\x1b\\",
    b"\x1b]8;;https://b.example\x07",
    b"\x1b]8;;\x1b\\",
    // OSC 52(日志里剔除)、标题、调色板
    b"\x1b]52;c;aGVsbG8=\x07",
    b"\x1b]52;c;d29ybGQ=\x1b\\",
    b"\x1b]0;title\x07",
    b"\x1b]4;1;rgb:11/22/33\x1b\\",
    // 字符集
    b"\x1b(0",
    b"\x1b(B",
    b"\x1b)0",
    b"\x1b)B",
    // 模式
    b"\x1b[?7l",
    b"\x1b[?7h",
    b"\x1b[?7h",
    b"\x1b[4h",
    b"\x1b[4l",
    b"\x1b[4l",
    b"\x1b[?25l",
    b"\x1b[?25h",
    b"\x1b[?1h",
    b"\x1b[?1l",
    b"\x1b[?2004h",
    b"\x1b[?1000h\x1b[?1006h",
    b"\x1b[?1000l",
    b"\x1b[20h",
    b"\x1b[20l",
    b"\x1b[20l",
    b"\x1b=",
    b"\x1b>",
    b"\x1b[?3h",
    // 滚动区域(底边都是屏底)
    b"\x1b[2r",
    b"\x1b[3r",
    b"\x1b[r",
    // 备用屏
    ALT_ON,
    ALT_OFF,
    // 同步块
    BSU,
    BSU,
    ESU,
    // REP(紧跟一个打印)
    b"R\x1b[3b",
    b"5\x1b[2b",
    "é\x1b[2b".as_bytes(),
    // 光标样式
    b"\x1b[5 q",
    b"\x1b[2 q",
    b"\x1b[0 q",
    // 杂项
    b"\x1b#8",
    b"\x1b[6n",
    RIS,
];

const ALT_ON: &[u8] = b"\x1b[?1049h";
const ALT_OFF: &[u8] = b"\x1b[?1049l";
const RIS: &[u8] = b"\x1bc";
const BSU: &[u8] = b"\x1b[?2026h";
const ESU: &[u8] = b"\x1b[?2026l";

/// 拼一段随机流。备用屏里不发 DECSC(主屏时取的快照读不到备用屏残留的 DECSC,已知限制)。
fn random_stream(rng: &mut Rng, len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len + 64);
    let mut in_alt = false;
    while out.len() < len {
        let token = *rng.pick(TOKENS);
        if in_alt && (token == b"\x1b7" || token == b"\x1b[s") {
            continue;
        }
        if token == ALT_ON {
            in_alt = true;
        } else if token == ALT_OFF || token == RIS {
            in_alt = false;
        }
        out.extend_from_slice(token);
    }
    out
}

/// 手机端:模拟器连同它的流位置,以及最近收到的东西(出错时给人看)。
struct Phone {
    emulator: TerminalEmulator,
    epoch: u64,
    seq: u64,
    trace: Vec<String>,
}

/// 流任务把日志搬给手机端,直到读到末尾。要重发快照时取不到(`NotReady`)就先放着。
fn pump(desktop: &TerminalEmulator, phone: &mut Option<Phone>, rng: &mut Rng, history: usize) {
    loop {
        let Some(current) = phone.as_mut() else {
            match desktop.mirror_snapshot(history) {
                Ok(snapshot) => {
                    *phone = Some(Phone {
                        emulator: phone_from(&snapshot),
                        epoch: snapshot.epoch,
                        seq: snapshot.seq,
                        trace: vec![format!(
                            "快照 seq={} {}",
                            snapshot.seq,
                            escaped(&snapshot.data)
                        )],
                    });
                    continue;
                }
                Err(_) => return,
            }
        };
        let max_bytes = 1 + rng.below(200);
        match desktop.mirror_read(current.epoch, current.seq, max_bytes) {
            MirrorRead::Data(chunk) => {
                assert_eq!(chunk.seq, current.seq, "Data 从要的位置接起");
                assert!(chunk.end_seq > chunk.seq);
                assert!(chunk.data.len() <= max_bytes);
                current.emulator.mirror_apply(&chunk.data);
                if chunk.sync_release {
                    current.emulator.force_release_sync();
                }
                current.seq = chunk.end_seq;
                current.trace.push(format!(
                    "Data [{}, {}) 释放={} {}",
                    chunk.seq,
                    chunk.end_seq,
                    chunk.sync_release,
                    escaped(&chunk.data)
                ));
            }
            MirrorRead::UpToDate => return,
            MirrorRead::NeedReset => *phone = None,
        }
    }
}

/// 手机端追平了(同一代、位置与日志末尾相同,且桌面端此刻给得出摘要)就逐格比一遍。
fn check_if_caught_up(desktop: &TerminalEmulator, phone: &Option<Phone>, context: &str) -> bool {
    let Some(phone) = phone else {
        return false;
    };
    // 给不出摘要的时刻(跟踪器扣着 OSC 52 前缀)本来就比不得,见 `mirror_digest`
    let Some(digest) = desktop.mirror_digest() else {
        return false;
    };
    if (digest.epoch, digest.seq) != (phone.epoch, phone.seq) {
        return false;
    }
    if let Some(diff) = mirror_diff(desktop, &phone.emulator) {
        panic!(
            "{context}:{diff}\n手机端自上次快照起收到的:\n{}",
            phone.trace.join("\n")
        );
    }
    assert_eq!(digest.digest, phone.emulator.screen_digest(), "{context}");
    true
}

/// 随机流跑一个种子,返回(逐格比对的次数,手机端已有模拟器、因换代被迫重拿快照的次数)。
fn random_stream_seed(seed: u64) -> (usize, usize) {
    const SIZES: [(usize, usize); 4] = [(20, 6), (13, 4), (40, 10), (7, 3)];
    // 至少带 1 行回看(生产是 3000):alacritty 的 `Grid::clear_viewport`(CSI 2J)在全空屏且
    // `history_size == 0` 时会多滚 1 行空白进回看,而桌面端 `history_size > 0` 时滚 0 行,
    // 只有 `max_history_lines == 0` 才会让两端在这个分支上分叉(可视区与摘要仍一致)。
    const HISTORIES: [usize; 3] = [1, 4, 1000];
    let (mut compared, mut resets) = (0, 0);
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let (columns, lines) = *rng.pick(&SIZES);
    let history = *rng.pick(&HISTORIES);
    let desktop = TerminalEmulator::with_scrollback(TermSize::new(columns, lines), 100);
    desktop.mirror_acquire();
    let stream = random_stream(&mut rng, 5000);
    let mut phone: Option<Phone> = None;
    let mut at = 0;
    while at < stream.len() {
        let end = (at + 1 + rng.below(48)).min(stream.len());
        desktop.advance(&stream[at..end]);
        at = end;
        if rng.below(6) == 0 && desktop.sync_deadline().is_some() {
            assert_eq!(
                desktop.release_expired_sync_at(far_future()),
                SyncRelease::Released
            );
        }
        if rng.below(3) == 0 {
            if rng.below(12) == 0 {
                // 手机端断线重连:顺带在随机状态下多取几次快照
                phone = None;
            }
            let before = phone.as_ref().map(|p| p.epoch);
            pump(&desktop, &mut phone, &mut rng, history);
            let after = phone.as_ref().map(|p| p.epoch);
            if before.is_some() && after.is_some() && before != after {
                resets += 1;
            }
            let context = format!("seed {seed},第 {at} 字节({columns}×{lines})");
            if check_if_caught_up(&desktop, &phone, &context) {
                compared += 1;
            }
        }
    }
    // 收尾:放完同步块、补一个 ST 收掉可能悬着的串,再追平
    desktop.release_expired_sync_at(far_future());
    desktop.advance(b"\x1b\\");
    pump(&desktop, &mut phone, &mut rng, history);
    let context = format!("seed {seed},收尾({columns}×{lines})");
    assert!(
        check_if_caught_up(&desktop, &phone, &context),
        "{context}:收尾时手机端要追平"
    );
    (compared, resets)
}

/// **守门**:随机字节流随机分批喂桌面端,定时器随机强制释放同步块;流任务按日志随机合批
/// 转发,手机端照应用、`NeedReset` 就重拿快照,偶尔断线重连。手机端每次追平都与桌面端
/// 逐格一致。
#[test]
fn 随机流_手机端每次追平都与桌面端逐格一致() {
    let (mut compared, mut resets) = (0, 0);
    for seed in 1..=48 {
        let (c, r) = random_stream_seed(seed);
        compared += c;
        resets += r;
    }
    assert!(compared > 500, "比对次数太少,用例没起作用:{compared}");
    assert!(resets > 3, "换代重发快照的路径要走到:{resets}");
}

/// 同一个随机流用例多跑些种子。改了快照、跟踪器或解析器接入点之后在本地跑:
/// `cargo test -p mt-terminal --release --lib 随机流_深跑 -- --ignored`
#[test]
#[ignore = "慢,改动镜像流之后本地深跑"]
fn 随机流_深跑() {
    for seed in 49..=3000 {
        random_stream_seed(seed);
    }
}

// ───────────────────────── 分批无关 ─────────────────────────

/// vte 带着半截 UTF-8 进下一批时会吞掉一个 ASCII(`é` 切在首字节后、下一批是
/// `\xA9 \xC3\xA9`,空格就丢了)。解析器先单独喂凑满字符的那几个字节,结果与分批无关。
#[test]
fn 半截字符跨批次不吞字() {
    let whole = TerminalEmulator::new(TermSize::new(20, 2));
    whole.advance("é é".as_bytes());
    let split = TerminalEmulator::new(TermSize::new(20, 2));
    split.advance(b"\xc3");
    split.advance(b"\xa9 \xc3\xa9");
    assert_eq!(whole.visible_lines()[0], "é é");
    assert_eq!(split.visible_lines()[0], "é é");
}

/// 同一段混合字节,任意切成两批、三批,grid 都与整批喂一样。
#[test]
fn 任意切法的结果都与整批一样() {
    let mut bytes = "a中\x1b[31mé\x1b]52;c;eA==\x07\u{1F600}x"
        .as_bytes()
        .to_vec();
    // 非法序列:半截的「中」后面跟一个 ASCII
    bytes.extend_from_slice(b"\xe4\xb8z");
    bytes.extend_from_slice("\x1b[0m文 é".as_bytes());
    let bytes = bytes.as_slice();
    let whole = TerminalEmulator::new(TermSize::new(30, 3));
    whole.advance(bytes);
    let expected = capture(&whole, 0);
    for i in 0..=bytes.len() {
        for j in i..=bytes.len() {
            let e = TerminalEmulator::new(TermSize::new(30, 3));
            for part in [&bytes[..i], &bytes[i..j], &bytes[j..]] {
                e.advance(part);
            }
            if let Some(diff) = first_diff(&expected, &capture(&e, 0)) {
                panic!("切在 {i} / {j}:{diff}");
            }
        }
    }
}

// ───────────────────────── 快照前提 ─────────────────────────

#[test]
fn 序列中间_串中间_半截字符_同步块里都取不了快照() {
    let e = TerminalEmulator::new(TermSize::new(20, 4));
    for (bytes, rest, expect) in [
        (&b"abc\x1b[3"[..], &b"1m"[..], NotReady::MidSequence),
        (b"\xe4", b"\xb8\xad", NotReady::MidSequence),
        (b"\x1b]0;tit", b"le\x07", NotReady::MidSequence),
        (b"\x1b]52;c;aG", b"k=\x07", NotReady::MidSequence),
        (b"\x1bP1$r", b"\x1b\\", NotReady::MidSequence),
        // 只有一个 `ESC` 的话,上游的 OSC 52 透传过滤器先把它扣下了(可能是 `ESC P`),
        // vte 根本没见到 —— 那时取快照是对的。这里让 `ESC` 后面跟一个中间字节
        (b"x\x1b#", b"3", NotReady::MidSequence),
        (b"\x1b[?2026hframe", b"\x1b[?2026l", NotReady::SyncPending),
    ] {
        e.advance(bytes);
        assert_eq!(
            e.mirror_snapshot(10),
            Err(expect),
            "{:?}",
            String::from_utf8_lossy(bytes)
        );
        e.advance(rest);
        assert!(e.mirror_snapshot(10).is_ok());
    }
    // 同步块被强制释放之后也取得到
    e.advance(b"\x1b[?2026hmore");
    assert_eq!(e.mirror_snapshot(10), Err(NotReady::SyncPending));
    assert_eq!(e.force_release_sync(), SyncRelease::Released);
    assert!(e.mirror_snapshot(10).is_ok());
}

/// 快照的位置正好接得上日志:之后读到的就是快照之后的字节。
#[test]
fn 快照的位置接得上日志() {
    let e = TerminalEmulator::new(TermSize::new(20, 4));
    e.mirror_acquire();
    e.advance(b"before\r\n");
    let snapshot = e.mirror_snapshot(10).expect("空闲");
    e.advance(b"after");
    let MirrorRead::Data(chunk) = e.mirror_read(snapshot.epoch, snapshot.seq, 1024) else {
        panic!("要读到快照之后的字节");
    };
    assert_eq!(chunk.data, b"after");
    assert_eq!(chunk.end_seq, snapshot.seq + 5);
    let phone = phone_from(&snapshot);
    phone.mirror_apply(&chunk.data);
    assert_mirrors(&e, &phone, "快照 + 增量");
}

// ───────────────────────── 日志 ─────────────────────────

#[test]
fn 没有订阅者时不记日志_序号照走() {
    let e = TerminalEmulator::new(TermSize::new(20, 4));
    let start = e.mirror_cursor();
    e.advance(b"hello");
    let cursor = e.mirror_cursor();
    assert_eq!(cursor.seq, start.seq + 5, "序号照常推进");
    assert_eq!(cursor.epoch, start.epoch);
    assert!(e.parser.lock().mirror.log.is_none());
    assert_eq!(
        e.mirror_read(cursor.epoch, start.seq, 100),
        MirrorRead::NeedReset
    );
}

#[test]
fn 日志从订阅那一刻开起_按区间读() {
    let e = TerminalEmulator::new(TermSize::new(20, 4));
    e.advance(b"old");
    e.mirror_acquire();
    let from = e.mirror_cursor();
    e.advance(b"abc");
    e.advance(b"def");
    assert_eq!(
        e.mirror_read(from.epoch, from.seq - 1, 100),
        MirrorRead::NeedReset,
        "开日志之前的读不到"
    );
    let MirrorRead::Data(chunk) = e.mirror_read(from.epoch, from.seq, 4) else {
        panic!("要读到数据");
    };
    assert_eq!(
        (chunk.data.as_slice(), chunk.end_seq),
        (&b"abcd"[..], from.seq + 4)
    );
    let MirrorRead::Data(rest) = e.mirror_read(from.epoch, chunk.end_seq, 100) else {
        panic!("要读到剩下的");
    };
    assert_eq!(rest.data, b"ef");
    assert_eq!(
        e.mirror_read(from.epoch, rest.end_seq, 100),
        MirrorRead::UpToDate
    );
    assert_eq!(e.mirror_cursor().seq, rest.end_seq);
}

/// OSC 52(剪贴板)不进日志,序号照算;剔掉之后手机端的 grid 不受影响。
#[test]
fn 日志里剔除_osc52_序号照算() {
    let e = TerminalEmulator::new(TermSize::new(20, 4));
    e.mirror_acquire();
    let from = e.mirror_cursor();
    let bytes = b"a\x1b]52;c;c2VjcmV0\x07b\x1b]52;c;c2VjcmV0\x1b\\c";
    // 切成小批喂:跨批次也剔得干净
    for chunk in bytes.chunks(3) {
        e.advance(chunk);
    }
    let MirrorRead::Data(chunk) = e.mirror_read(from.epoch, from.seq, 1024) else {
        panic!("要读到数据");
    };
    assert_eq!(chunk.end_seq - chunk.seq, bytes.len() as u64);
    assert_eq!(chunk.data, b"a\x1b\\b\x1b\\\x1b\\c");
    assert!(!chunk.data.windows(8).any(|w| w == b"c2VjcmV0"));
    let phone = TerminalEmulator::new(TermSize::new(20, 4));
    phone.mirror_apply(&chunk.data);
    assert_eq!(phone.visible_lines(), e.visible_lines());
    assert!(
        phone
            .events()
            .drain()
            .iter()
            .all(|event| !matches!(event, alacritty_terminal::event::Event::ClipboardStore(..))),
        "手机端收不到剪贴板内容"
    );
}

/// 同步块被宿主定时器强制释放:日志里在同一位置记一个标记,读的时候在标记处切开;
/// 手机端应用完这段再释放,两端一致。
#[test]
fn 强制释放记成标记_读的时候在标记处切开() {
    let e = TerminalEmulator::new(TermSize::new(20, 4));
    e.mirror_acquire();
    let from = e.mirror_cursor();
    e.advance(b"\x1b[?2026hframe");
    let before = e.mirror_cursor().seq;
    assert_eq!(
        e.release_expired_sync_at(far_future()),
        SyncRelease::Released
    );
    assert_eq!(e.mirror_cursor().seq, before + 1, "释放占一个序号");
    e.advance(b" after");

    let phone = TerminalEmulator::new(TermSize::new(20, 4));
    let MirrorRead::Data(first) = e.mirror_read(from.epoch, from.seq, 1024) else {
        panic!("要读到数据");
    };
    assert!(first.sync_release);
    assert_eq!(first.data, b"\x1b[?2026hframe");
    assert_eq!(first.end_seq, before + 1);
    phone.mirror_apply(&first.data);
    assert_eq!(phone.visible_lines()[0], "", "还在同步块里");
    assert_eq!(phone.force_release_sync(), SyncRelease::Released);
    assert_eq!(phone.visible_lines()[0], "frame");

    let MirrorRead::Data(second) = e.mirror_read(from.epoch, first.end_seq, 1024) else {
        panic!("要读到标记之后的");
    };
    assert!(!second.sync_release);
    phone.mirror_apply(&second.data);
    assert_eq!(phone.visible_lines(), e.visible_lines());
    assert_eq!(
        phone.force_release_sync(),
        SyncRelease::Idle,
        "没在攒就什么都不做"
    );
}

/// 订阅者归零后日志再留 60s:期间重新订阅能接着读,过了就丢,之后得重发快照。
#[test]
fn 退订之后的宽限期() {
    let e = TerminalEmulator::new(TermSize::new(20, 4));
    e.mirror_acquire();
    let from = e.mirror_cursor();
    e.advance(b"abc");
    e.mirror_release();
    e.advance(b"def");
    // 宽限期里照记,重新订阅后从断开前的位置接着读
    e.mirror_acquire();
    let MirrorRead::Data(chunk) = e.mirror_read(from.epoch, from.seq, 1024) else {
        panic!("宽限期里日志还在");
    };
    assert_eq!(chunk.data, b"abcdef");

    // 两个订阅者:退一个不进宽限期
    e.mirror_acquire();
    e.mirror_release();
    assert!(e.parser.lock().mirror.grace_until.is_none());
    e.mirror_release();
    let grace = e.parser.lock().mirror.grace_until.expect("归零进宽限期");
    assert!(grace > Instant::now() + MIRROR_LOG_GRACE - Duration::from_secs(5));

    // 宽限期过了:丢日志
    e.parser.lock().mirror.expire(grace);
    assert!(e.parser.lock().mirror.log.is_none());
    assert_eq!(
        e.mirror_read(from.epoch, from.seq, 1024),
        MirrorRead::NeedReset
    );
    // 再订阅从此刻重开,旧位置读不到
    e.mirror_acquire();
    let now = e.mirror_cursor();
    assert_eq!(
        e.mirror_read(now.epoch, now.seq, 1024),
        MirrorRead::UpToDate
    );
    assert_eq!(
        e.mirror_read(now.epoch, from.seq, 1024),
        MirrorRead::NeedReset
    );
    // 多退几次不出错
    e.mirror_release();
    e.mirror_release();
}

/// 日志装不下时挤掉最老的部分,落后太多的读要重发快照。
#[test]
fn 日志满了挤掉的部分要重发快照() {
    let e = TerminalEmulator::with_scrollback(TermSize::new(80, 4), 10);
    e.mirror_acquire();
    let from = e.mirror_cursor();
    let line = [b'x'; 1024];
    for _ in 0..(MIRROR_LOG_CAPACITY / line.len() + 8) {
        e.advance(&line);
    }
    assert_eq!(
        e.mirror_read(from.epoch, from.seq, 1024),
        MirrorRead::NeedReset
    );
    let tail = e.mirror_cursor().seq - 10;
    let MirrorRead::Data(chunk) = e.mirror_read(from.epoch, tail, 1024) else {
        panic!("最近的还读得到");
    };
    assert_eq!(chunk.data, [b'x'; 10]);
}

// ───────────────────────── 代号 ─────────────────────────

#[test]
fn 代号_各触发点() {
    let e = TerminalEmulator::with_scrollback(TermSize::new(20, 4), 100);
    let epoch = |e: &TerminalEmulator| e.mirror_cursor().epoch;
    let other = TerminalEmulator::new(TermSize::new(20, 4));
    assert_ne!(epoch(&e), 0);
    assert_ne!(epoch(&e), epoch(&other), "每个模拟器一个代号");

    let mut last = epoch(&e);
    let mut changed = |e: &TerminalEmulator, what: &str, expect: bool| {
        let now = epoch(e);
        assert_eq!(now != last, expect, "{what}");
        last = now;
    };
    e.advance(b"text\r\n");
    changed(&e, "普通字节不换代", false);
    e.resize(TermSize::new(20, 4));
    changed(&e, "尺寸没变不换代", false);
    e.resize(TermSize::new(25, 4));
    changed(&e, "列变了换代", true);
    e.resize(TermSize::new(25, 6));
    changed(&e, "行变了换代", true);
    e.set_scrollback(100);
    changed(&e, "回滚行数没变不换代", false);
    e.set_scrollback(50);
    changed(&e, "回滚行数变了换代", true);
    let snapshot = e.begin_takeover();
    changed(&e, "接管开始换代", true);
    e.advance(b"remote\r\n");
    e.end_takeover(snapshot);
    changed(&e, "接管结束换代", true);
    e.clear_scrollback();
    changed(&e, "清回看换代", true);
    e.clear_all();
    changed(&e, "全部清除换代", true);
    e.advance(b"\x1b[?1049h\x1b[?1049l");
    changed(&e, "没在备用屏里取过快照,进出备用屏不换代", false);
}

/// 快照是在备用屏里取的,手机端没有主屏:切回主屏就换代,旧代读不到。
#[test]
fn 代号_备用屏里取的快照切回主屏时换代() {
    let e = TerminalEmulator::new(TermSize::new(20, 4));
    e.mirror_acquire();
    e.advance(b"main\x1b[?1049hvim");
    let snapshot = e.mirror_snapshot(10).expect("空闲");
    e.advance(b"\x1b[2;1Hmore");
    assert_eq!(e.mirror_cursor().epoch, snapshot.epoch, "还在备用屏里");
    assert!(matches!(
        e.mirror_read(snapshot.epoch, snapshot.seq, 100),
        MirrorRead::Data(_)
    ));
    // 切回主屏的字节与别的字节同一批到达,也在这一批之后换代
    e.advance(b"\x1b[?1049lback");
    let cursor = e.mirror_cursor();
    assert_ne!(cursor.epoch, snapshot.epoch);
    assert_eq!(
        e.mirror_read(snapshot.epoch, snapshot.seq, 100),
        MirrorRead::NeedReset
    );
    // 重取的快照在主屏上,之后再进出备用屏不换代
    let again = e.mirror_snapshot(10).expect("空闲");
    let phone = phone_from(&again);
    assert_mirrors(&e, &phone, "主屏快照");
    e.advance(b"\x1b[?1049hx\x1b[?1049l");
    assert_eq!(e.mirror_cursor().epoch, again.epoch);
}

/// RIS 也会退出备用屏,同样换代。
#[test]
fn 代号_备用屏快照之后_ris_也换代() {
    let e = TerminalEmulator::new(TermSize::new(20, 4));
    e.advance(b"\x1b[?1049h");
    let snapshot = e.mirror_snapshot(10).expect("空闲");
    e.advance(b"\x1bc");
    assert_ne!(e.mirror_cursor().epoch, snapshot.epoch);
}

/// 同一批里出去又进来,批尾看还在备用屏,也要换代:再进备用屏时光标与字符集是从主屏
/// 抄过来的,手机端的主屏是空的,抄过来的不一样。
#[test]
fn 代号_同一批里出去又进来也换代() {
    for again in [&b"\x1b[?1049l\x1b[?1049h"[..], b"\x1bc\x1b[?1049h"] {
        let e = TerminalEmulator::new(TermSize::new(20, 4));
        e.advance(b"\x1b)0\x1b[3;5Hmain\x1b[?1049hvim");
        let snapshot = e.mirror_snapshot(10).expect("空闲");
        e.advance(again);
        assert_ne!(
            e.mirror_cursor().epoch,
            snapshot.epoch,
            "{}",
            escaped(again)
        );
    }
    // 同步块里出去又进来,放出来的那一下换代
    let e = TerminalEmulator::new(TermSize::new(20, 4));
    e.advance(b"\x1b[?1049h");
    let snapshot = e.mirror_snapshot(10).expect("空闲");
    e.advance(b"\x1b[?2026h\x1b[?1049l\x1b[?1049h");
    assert_eq!(
        e.release_expired_sync_at(far_future()),
        SyncRelease::Released
    );
    assert_ne!(e.mirror_cursor().epoch, snapshot.epoch);
}

/// 备用屏里取快照之后,定时器放出的同步块里切回了主屏:放的那一下也要换代。
#[test]
fn 代号_同步块放出来时切回主屏也换代() {
    let e = TerminalEmulator::new(TermSize::new(20, 4));
    e.advance(b"\x1b[?1049h");
    let snapshot = e.mirror_snapshot(10).expect("空闲");
    e.advance(b"\x1b[?2026h\x1b[?1049l");
    assert_eq!(e.mirror_cursor().epoch, snapshot.epoch, "还攒在同步块里");
    assert_eq!(
        e.release_expired_sync_at(far_future()),
        SyncRelease::Released
    );
    assert_ne!(e.mirror_cursor().epoch, snapshot.epoch);
}

// ───────────────────────── 摘要 ─────────────────────────

/// 摘要与位置在同一把锁里取;跟踪器扣着、还没交给日志的字节不算在位置里,扣着的时候
/// 不给摘要。
#[test]
fn 摘要连同位置一起取() {
    let e = TerminalEmulator::new(TermSize::new(20, 4));
    e.mirror_acquire();
    let start = e.mirror_cursor().seq;
    e.advance(b"hello\x1b[?2026hframe");
    let digest = e.mirror_digest().expect("没扣着字节");
    assert_eq!(
        (digest.epoch, digest.seq),
        (e.mirror_cursor().epoch, start + 18),
        "同步块在攒也给得出:两端都还没画"
    );
    assert_eq!(digest.digest, e.screen_digest());
    // `]5` 还不知道是不是 OSC 52,扣着;这时强制释放,标记也得排在它后面
    e.advance(b"\x1b]5");
    assert_eq!(
        e.mirror_cursor().seq,
        start + 19,
        "扣着的两个字节不在日志末尾之内"
    );
    assert_eq!(
        e.release_expired_sync_at(far_future()),
        SyncRelease::Released
    );
    assert_eq!(e.mirror_cursor().seq, start + 19, "释放标记也扣在后面");
    assert_eq!(
        e.mirror_digest(),
        None,
        "桌面端的 grid 已经放出来了,日志还没到"
    );
    e.advance(b"2;c;eA==\x07");
    let digest = e.mirror_digest().expect("前缀了结");
    assert_eq!(digest.seq, start + 18 + 1 + 2 + 1 + 9);
    // 手机端照日志走到同一位置,摘要相同
    let phone = TerminalEmulator::new(TermSize::new(20, 4));
    let mut seq = start;
    while let MirrorRead::Data(chunk) = e.mirror_read(digest.epoch, seq, 1024) {
        phone.mirror_apply(&chunk.data);
        if chunk.sync_release {
            phone.force_release_sync();
        }
        seq = chunk.end_seq;
    }
    assert_eq!(seq, digest.seq);
    assert_eq!(phone.screen_digest(), digest.digest);
    assert_eq!(phone.visible_lines()[0], "helloframe");
}
