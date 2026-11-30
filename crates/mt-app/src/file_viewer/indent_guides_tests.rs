use gpui::px;

use super::*;

/// 截图里那种 C# 片段(四空格缩进),行号从 0 数。
const CSHARP: &str = "\
class A
{
    void M()
    {
        if (x)
        {
            y();
        }

        return;
    }
}";

fn style(unit: usize) -> IndentStyle {
    IndentStyle {
        unit,
        off_side: false,
    }
}

fn levels_of(text: &str, style: IndentStyle) -> Levels {
    let lines: Vec<&str> = text.split('\n').collect();
    line_levels(0..lines.len(), lines.len(), style, |l| {
        lines.get(l).and_then(|line| indent_columns(line.chars()))
    })
}

fn all_levels(text: &str, style: IndentStyle) -> Vec<usize> {
    let n = text.split('\n').count();
    let levels = levels_of(text, style);
    (0..n).map(|l| levels.get(l).unwrap()).collect()
}

fn rows(lines: Range<usize>) -> Vec<RowSpan> {
    lines
        .map(|line| RowSpan {
            line,
            top: px(line as f32 * 20.0),
            bottom: px(line as f32 * 20.0 + 20.0),
        })
        .collect()
}

#[test]
fn 缩进列数只认空格与tab_整行空白为none() {
    assert_eq!(indent_columns("    x".chars()), Some(4));
    assert_eq!(indent_columns("x".chars()), Some(0));
    assert_eq!(indent_columns("\tx".chars()), Some(TAB_WIDTH));
    assert_eq!(indent_columns("  \tx".chars()), Some(TAB_WIDTH));
    assert_eq!(indent_columns("".chars()), None);
    assert_eq!(indent_columns("    ".chars()), None);
    assert_eq!(indent_columns("  \r".chars()), None);
}

#[test]
fn 四空格文件猜出4_两空格文件猜出2() {
    assert_eq!(guess_indent_unit(CSHARP.lines()), 4);
    let two = "a:\n  b:\n    c: 1\n  d: 2\ne:\n  f: 3\n";
    assert_eq!(guess_indent_unit(two.lines()), 2);
}

#[test]
fn 没有缩进的文件按默认4() {
    assert_eq!(guess_indent_unit("a\nb\n\nc".lines()), DEFAULT_UNIT);
    assert_eq!(guess_indent_unit("".lines()), DEFAULT_UNIT);
}

#[test]
fn 差1不计票_jsdoc星号不会把单位拉成1() {
    let text = "/**\n * doc\n */\nfunction f() {\n    a();\n    if (x) {\n        b();\n    }\n}";
    assert_eq!(guess_indent_unit(text.lines()), 4);
}

#[test]
fn 四格文件里零星的2格差不改判() {
    // 差 4 有 5 票,差 2 只有 1 票(不到一半)
    let text = "a\n    b\nc\n    d\ne\n    f\n      g\nh\n";
    assert_eq!(guess_indent_unit(text.lines()), 4);
}

#[test]
fn tab缩进与语言口径() {
    let tabbed = IndentStyle::detect("func f() {\n    x()\n}", true, "go");
    assert_eq!(tabbed.unit, TAB_WIDTH);
    assert!(!tabbed.off_side);
    assert!(IndentStyle::detect("", false, "python").off_side);
    assert!(IndentStyle::detect("", false, "yaml").off_side);
    assert!(!IndentStyle::detect("", false, "csharp").off_side);
}

#[test]
fn 层数_闭括号行比块体浅一级_空行跟着上下文() {
    // 0 class A / 1 { / 2 void M() / 3 { / 4 if / 5 { / 6 y(); / 7 } / 8 空 / 9 return / 10 } / 11 }
    assert_eq!(
        all_levels(CSHARP, style(4)),
        vec![0, 0, 1, 1, 2, 2, 3, 2, 2, 2, 1, 0]
    );
}

#[test]
fn 两格单位下四格缩进的文件每级两条线() {
    // 组件自带参考线的毛病:单位取 2 时 `if` 体(8 列)有 4 条线
    assert_eq!(levels_of(CSHARP, style(2)).get(6), Some(6));
    assert_eq!(levels_of(CSHARP, style(4)).get(6), Some(3));
}

#[test]
fn 空白行_上浅下深属于新块() {
    let text = "if x {\n\n    y\n}";
    assert_eq!(all_levels(text, style(4)), vec![0, 1, 1, 0]);
}

#[test]
fn 空白行_上深下浅_花括号语言归上面那块_缩进语言归外层() {
    let text = "def f():\n    x = 1\n\ny = 2";
    assert_eq!(all_levels(text, style(4)), vec![0, 1, 1, 0]);
    let python = IndentStyle {
        unit: 4,
        off_side: true,
    };
    assert_eq!(all_levels(text, python), vec![0, 1, 0, 0]);
}

#[test]
fn 空白行_文件头尾没有邻居时为0() {
    assert_eq!(all_levels("\n    x\n", style(4)), vec![0, 1, 0]);
}

#[test]
fn 空白行的邻居可以在计算范围之外() {
    let lines = ["{", "    a", "", "", "    b", "}"];
    let indent_of = |l: usize| lines.get(l).and_then(|s| indent_columns(s.chars()));
    let levels = line_levels(2..4, lines.len(), style(4), indent_of);
    assert_eq!(levels.get(2), Some(1));
    assert_eq!(levels.get(3), Some(1));
    assert_eq!(levels.get(1), None);
    assert_eq!(levels.get(4), None);
}

#[test]
fn 一长串空白行共用一次向下查找() {
    use std::cell::Cell;
    let mut lines = vec!["{", "    a"];
    lines.extend(std::iter::repeat_n("", 500));
    lines.push("    b");
    lines.push("}");
    let calls = Cell::new(0usize);
    let indent_of = |l: usize| {
        calls.set(calls.get() + 1);
        lines.get(l).and_then(|s| indent_columns(s.chars()))
    };
    let levels = line_levels(0..lines.len(), lines.len(), style(4), indent_of);
    assert_eq!(levels.get(300), Some(1));
    // 每行自己问一次 + 那串空白行向下扫一遍,远少于 500 × 500
    assert!(calls.get() < lines.len() * 3, "调用了 {} 次", calls.get());
}

#[test]
fn 当前块_光标在块体里亮本块() {
    let levels = levels_of(CSHARP, style(4));
    // `y();`:if 体只有这一行
    assert_eq!(
        active_guide(&levels, 6, 0, 11, 12),
        Some(ActiveGuide {
            start: 6,
            end: 6,
            level: 3
        })
    );
    // `if (x)`:方法体 4..=9(第 2 条线),不含方法的花括号行
    assert_eq!(
        active_guide(&levels, 4, 0, 11, 12),
        Some(ActiveGuide {
            start: 4,
            end: 9,
            level: 2
        })
    );
    // 块里的空白行同样
    assert_eq!(
        active_guide(&levels, 8, 0, 11, 12),
        Some(ActiveGuide {
            start: 4,
            end: 9,
            level: 2
        })
    );
}

#[test]
fn 当前块_块首行亮子块_块尾行亮刚结束的块() {
    let levels = levels_of(CSHARP, style(4));
    // `{`(5):下一行深一级 → if 体
    assert_eq!(
        active_guide(&levels, 5, 0, 11, 12),
        Some(ActiveGuide {
            start: 6,
            end: 6,
            level: 3
        })
    );
    // `}`(7):上一行深一级 → if 体
    assert_eq!(
        active_guide(&levels, 7, 0, 11, 12),
        Some(ActiveGuide {
            start: 6,
            end: 6,
            level: 3
        })
    );
    // 顶层的 `{`(1):类体 2..=10
    assert_eq!(
        active_guide(&levels, 1, 0, 11, 12),
        Some(ActiveGuide {
            start: 2,
            end: 10,
            level: 1
        })
    );
}

#[test]
fn 当前块_顶层行没有() {
    let levels = levels_of(CSHARP, style(4));
    assert_eq!(active_guide(&levels, 0, 0, 11, 12), None);
}

#[test]
fn 当前块_扩展止于可见范围() {
    let levels = levels_of(CSHARP, style(4));
    // 方法头 `void M()`(2)所在的类体本应扩到 10,可见范围只到 6
    assert_eq!(
        active_guide(&levels, 2, 0, 6, 12),
        Some(ActiveGuide {
            start: 2,
            end: 6,
            level: 1
        })
    );
    // 光标在视口下方(9),视口是 5..=6:往上扫进视口,止于视口顶(块本身到 4)
    assert_eq!(
        active_guide(&levels, 9, 5, 6, 12),
        Some(ActiveGuide {
            start: 5,
            end: 9,
            level: 2
        })
    );
}

#[test]
fn 线段_同一条线首尾相接并成一段() {
    let levels = levels_of(CSHARP, style(4));
    let segs = guide_segments(&rows(0..12), &levels, None);
    let of = |index: usize| -> Vec<(f32, f32)> {
        segs.iter()
            .filter(|s| s.index == index)
            .map(|s| (f32::from(s.top), f32::from(s.bottom)))
            .collect()
    };
    // 第 0 列:类体 2..=10
    assert_eq!(of(0), vec![(40.0, 220.0)]);
    // 第 4 列:方法体 4..=9
    assert_eq!(of(1), vec![(80.0, 200.0)]);
    // 第 8 列:if 体只有 6
    assert_eq!(of(2), vec![(120.0, 140.0)]);
    assert!(segs.iter().all(|s| !s.active));
}

#[test]
fn 线段_当前块那一截单独成段并加亮() {
    let levels = levels_of(CSHARP, style(4));
    let active = Some(ActiveGuide {
        start: 4,
        end: 9,
        level: 1,
    });
    let mut segs: Vec<_> = guide_segments(&rows(0..12), &levels, active)
        .into_iter()
        .filter(|s| s.index == 0)
        .map(|s| (f32::from(s.top), f32::from(s.bottom), s.active))
        .collect();
    segs.sort_by(|a, b| a.0.total_cmp(&b.0));
    assert_eq!(
        segs,
        vec![
            (40.0, 80.0, false),
            (80.0, 200.0, true),
            (200.0, 220.0, false)
        ]
    );
}

#[test]
fn 线段_行之间有空隙时断开() {
    let levels = levels_of(CSHARP, style(4));
    let mut gappy = rows(2..5);
    gappy.push(RowSpan {
        line: 9,
        top: px(300.0),
        bottom: px(320.0),
    });
    let segs: Vec<_> = guide_segments(&gappy, &levels, None)
        .into_iter()
        .filter(|s| s.index == 0)
        .collect();
    assert_eq!(segs.len(), 2);
}
