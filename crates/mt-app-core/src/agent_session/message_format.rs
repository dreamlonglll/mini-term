//! 消息行的纯逻辑格式化（B2：对齐 orca 消息与正文渲染）。
//!
//! - 消息时间戳：今天只显时间、昨天「Yesterday {time}」、今年「Mar 3, {time}」、往年带年份
//!   （orca `native-chat-message-time.ts`）；
//! - 代码块语言名：别名归一 + 友好名（orca `code-fence-language-label.ts` +
//!   `rich-markdown-code-block-languages.ts`）；
//! - 复制换行：Windows 上 ≤256KB 的文本按 CRLF 写剪贴板（orca `clipboard-line-endings.ts`）；
//! - 限流重试：倒计时秒数与「第几次 / 共几次」（orca `native-chat-retry-status.ts`）；
//! - 回复引用摘录：最多 500 字（orca `native-chat-reply-quote.ts` 的 `EXCERPT_MAX`）。

use std::borrow::Cow;

use chrono::{Datelike as _, NaiveDateTime};

use super::model::RateLimitRetry;

/// 消息时间戳的分档（文案由 UI 层按语言拼）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MessageTimeLabel {
    /// 今天：只显示 `HH:MM`。
    Today { time: String },
    /// 昨天：`Yesterday HH:MM`。
    Yesterday { time: String },
    /// 今年更早：`Mar 3, HH:MM`。
    ThisYear { month: u32, day: u32, time: String },
    /// 往年：`Mar 3, 2025, HH:MM`。
    Earlier {
        year: i32,
        month: u32,
        day: u32,
        time: String,
    },
}

/// 按本地日历把消息时间分档（`ts` 与 `now` 都是本地时间）。
pub fn classify_message_time(ts: NaiveDateTime, now: NaiveDateTime) -> MessageTimeLabel {
    let time = ts.format("%H:%M").to_string();
    let day = ts.date();
    let today = now.date();
    if day == today {
        return MessageTimeLabel::Today { time };
    }
    if today.pred_opt() == Some(day) {
        return MessageTimeLabel::Yesterday { time };
    }
    if day.year() == today.year() {
        MessageTimeLabel::ThisYear {
            month: day.month(),
            day: day.day(),
            time,
        }
    } else {
        MessageTimeLabel::Earlier {
            year: day.year(),
            month: day.month(),
            day: day.day(),
            time,
        }
    }
}

/// 悬停提示里的完整时间（`2026-12-10 15:04:05`）。
pub fn format_message_time_full(ts: NaiveDateTime) -> String {
    ts.format("%Y-%m-%d %H:%M:%S").to_string()
}

/// 英文月份缩写（时间戳 `Mar 3` 用）。
pub fn month_short_en(month: u32) -> &'static str {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    month
        .checked_sub(1)
        .and_then(|ix| MONTHS.get(ix as usize))
        .copied()
        .unwrap_or("")
}

/// 代码块语言标签的别名表（orca `KNOWN_LANGUAGE_ALIASES`），值为空串表示纯文本。
const LANGUAGE_ALIASES: &[(&str, &str)] = &[
    ("c++", "cpp"),
    ("cc", "cpp"),
    ("cjs", "javascript"),
    ("cxx", "cpp"),
    ("gql", "graphql"),
    ("h", "c"),
    ("hpp", "cpp"),
    ("htm", "html"),
    ("js", "javascript"),
    ("kt", "kotlin"),
    ("kts", "kotlin"),
    ("md", "markdown"),
    ("mjs", "javascript"),
    ("mts", "typescript"),
    ("patch", "diff"),
    ("plain", ""),
    ("plaintext", ""),
    ("ps", "powershell"),
    ("ps1", "powershell"),
    ("pwsh", "powershell"),
    ("py", "python"),
    ("rb", "ruby"),
    ("rs", "rust"),
    ("sh", "shell"),
    ("shellscript", "shell"),
    ("svg", "xml"),
    ("text", ""),
    ("ts", "typescript"),
    ("txt", ""),
    ("yml", "yaml"),
    ("zsh", "shell"),
];

/// 编辑器认识的语言及其友好名（orca `LANGUAGE_ENTRIES`）。
const KNOWN_LANGUAGES: &[(&str, &str)] = &[
    ("", "Plain text"),
    ("bash", "Bash"),
    ("c", "C"),
    ("cpp", "C++"),
    ("css", "CSS"),
    ("diff", "Diff"),
    ("go", "Go"),
    ("graphql", "GraphQL"),
    ("html", "HTML"),
    ("java", "Java"),
    ("javascript", "JavaScript"),
    ("json", "JSON"),
    ("kotlin", "Kotlin"),
    ("markdown", "Markdown"),
    ("mermaid", "Mermaid"),
    ("powershell", "PowerShell"),
    ("python", "Python"),
    ("ruby", "Ruby"),
    ("rust", "Rust"),
    ("scss", "SCSS"),
    ("shell", "Shell"),
    ("sql", "SQL"),
    ("swift", "Swift"),
    ("typescript", "TypeScript"),
    ("xml", "XML"),
    ("yaml", "YAML"),
];

/// 其余常见围栏标签的友好名（orca `EXTRA_LANGUAGE_LABELS`）。
const EXTRA_LANGUAGE_LABELS: &[(&str, &str)] = &[
    ("asm", "Assembly"),
    ("assembly", "Assembly"),
    ("astro", "Astro"),
    ("bat", "Batch"),
    ("batch", "Batch"),
    ("clj", "Clojure"),
    ("clojure", "Clojure"),
    ("cmake", "CMake"),
    ("cmd", "Batch"),
    ("coffee", "CoffeeScript"),
    ("coffeescript", "CoffeeScript"),
    ("cs", "C#"),
    ("csharp", "C#"),
    ("csv", "CSV"),
    ("cue", "CUE"),
    ("dart", "Dart"),
    ("docker", "Dockerfile"),
    ("dockerfile", "Dockerfile"),
    ("dotenv", "dotenv"),
    ("elisp", "Emacs Lisp"),
    ("elixir", "Elixir"),
    ("elm", "Elm"),
    ("env", "dotenv"),
    ("erl", "Erlang"),
    ("erlang", "Erlang"),
    ("ex", "Elixir"),
    ("exs", "Elixir"),
    ("fish", "Fish"),
    ("fortran", "Fortran"),
    ("fs", "F#"),
    ("fsharp", "F#"),
    ("glsl", "GLSL"),
    ("groovy", "Groovy"),
    ("handlebars", "Handlebars"),
    ("haskell", "Haskell"),
    ("hbs", "Handlebars"),
    ("hcl", "HCL"),
    ("hlsl", "HLSL"),
    ("hs", "Haskell"),
    ("http", "HTTP"),
    ("ini", "INI"),
    ("jl", "Julia"),
    ("json5", "JSON5"),
    ("jsonc", "JSONC"),
    ("jsonl", "JSONL"),
    ("jsx", "JSX"),
    ("julia", "Julia"),
    ("latex", "LaTeX"),
    ("less", "Less"),
    ("lisp", "Lisp"),
    ("lua", "Lua"),
    ("make", "Makefile"),
    ("makefile", "Makefile"),
    ("matlab", "MATLAB"),
    ("mdx", "MDX"),
    ("ml", "OCaml"),
    ("nginx", "Nginx"),
    ("nim", "Nim"),
    ("nix", "Nix"),
    ("objc", "Objective-C"),
    ("objective-c", "Objective-C"),
    ("objective-cpp", "Objective-C++"),
    ("ocaml", "OCaml"),
    ("perl", "Perl"),
    ("php", "PHP"),
    ("pl", "Perl"),
    ("prisma", "Prisma"),
    ("properties", "Properties"),
    ("proto", "Protobuf"),
    ("protobuf", "Protobuf"),
    ("pug", "Pug"),
    ("r", "R"),
    ("regex", "RegExp"),
    ("regexp", "RegExp"),
    ("sass", "Sass"),
    ("scala", "Scala"),
    ("scheme", "Scheme"),
    ("sol", "Solidity"),
    ("solidity", "Solidity"),
    ("svelte", "Svelte"),
    ("tex", "TeX"),
    ("tf", "Terraform"),
    ("terraform", "Terraform"),
    ("toml", "TOML"),
    ("tsv", "TSV"),
    ("tsx", "TSX"),
    ("typst", "Typst"),
    ("vb", "Visual Basic"),
    ("verilog", "Verilog"),
    ("vhdl", "VHDL"),
    ("vim", "Vim Script"),
    ("viml", "Vim Script"),
    ("vue", "Vue"),
    ("wasm", "WebAssembly"),
    ("wat", "WebAssembly"),
    ("wgsl", "WGSL"),
    ("zig", "Zig"),
];

fn lookup(table: &[(&str, &'static str)], key: &str) -> Option<&'static str> {
    table.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
}

/// 代码块头部显示的语言名（orca `getCodeFenceLanguageLabel`）：
/// 认识的语言给友好名，别名先归一，其余按原样（去掉首尾空白）。没有语言标签返回 `None`
/// —— 这种代码块不画头部，按钮悬停才出现。
pub fn code_fence_language_label(tag: Option<&str>) -> Option<String> {
    let raw = tag.map(str::trim).filter(|s| !s.is_empty())?;
    let key = raw.to_ascii_lowercase();
    if let Some(label) = lookup(KNOWN_LANGUAGES, &key) {
        return Some(label.to_string());
    }
    if let Some(alias) = lookup(LANGUAGE_ALIASES, &key) {
        return Some(lookup(KNOWN_LANGUAGES, alias).unwrap_or(alias).to_string());
    }
    Some(
        lookup(EXTRA_LANGUAGE_LABELS, &key)
            .map(str::to_string)
            .unwrap_or_else(|| raw.to_string()),
    )
}

/// 剪贴板换行转换的上限（orca：超过 256KB 的文本原样写入，免得卡住 UI）。
pub const CLIPBOARD_CRLF_MAX_BYTES: usize = 256 * 1024;

/// 复制到剪贴板前的换行处理：Windows 上把 LF 统一成 CRLF（记事本等老程序才认），
/// 太大的文本原样返回；其它平台原样返回。
pub fn clipboard_line_endings(text: &str, windows: bool) -> Cow<'_, str> {
    if !windows || text.len() > CLIPBOARD_CRLF_MAX_BYTES || !text.contains('\n') {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + text.len() / 32);
    let mut prev_cr = false;
    for ch in text.chars() {
        if ch == '\n' && !prev_cr {
            out.push('\r');
        }
        out.push(ch);
        prev_cr = ch == '\r';
    }
    Cow::Owned(out)
}

/// 限流活动行的结构化部分：剩余秒数（倒计时归零或不知道重试时刻为 `None`）与次数。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetryStatusParts {
    pub remaining_secs: Option<u64>,
    pub attempt: Option<(u32, u32)>,
    pub server_busy: bool,
}

/// 由限流重试状态算出活动行的倒计时与次数（orca `retryStatusLabel` 的分支依据）。
/// 剩余时间向上取整到秒，倒计时走完后只剩「retrying」。
pub fn retry_status_parts(retry: &RateLimitRetry, now_ms: i64) -> RetryStatusParts {
    let remaining_secs = retry
        .retry_at_ms
        .map(|at| at.saturating_sub(now_ms))
        .filter(|&ms| ms > 0)
        .map(|ms| (ms as u64).div_ceil(1000));
    let attempt = match (retry.attempt, retry.max_attempts) {
        (Some(cur), Some(max)) if max > 0 => Some((cur, max)),
        _ => None,
    };
    RetryStatusParts {
        remaining_secs,
        attempt,
        server_busy: retry.server_busy,
    }
}

/// 驱动报的重试是不是「服务端繁忙」而非限流（orca `provider-retry-activity.ts` `classifyRetryKind`）：
/// HTTP 429、错误码属于限流一族、或没有状态码且原始消息里有 `429` / 「rate limit」字样的算限流，
/// 其余（5xx / overloaded / 连不上）一律算繁忙。
pub fn retry_is_server_busy(status: Option<u16>, error_code: Option<&str>, raw: &str) -> bool {
    const RATE_LIMIT_CODES: &[&str] = &[
        "rate_limit",
        "rate_limit_exceeded",
        "ratelimitexceeded",
        "too_many_requests",
        "toomanyrequests",
    ];
    if status == Some(429) {
        return false;
    }
    if let Some(code) = error_code {
        let code = code.trim().to_ascii_lowercase().replace('-', "_");
        if RATE_LIMIT_CODES.contains(&code.as_str()) {
            return false;
        }
    }
    if status.is_none() {
        let has_429 = raw
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| word == "429");
        let lower = raw.to_ascii_lowercase();
        // orca 只认 `\b429\b`；Codex 的限流消息常常只有文字没有状态码，这里多认一种文字写法
        if has_429 || lower.contains("rate limit") || lower.contains("too many requests") {
            return false;
        }
    }
    true
}

/// Codex 重连状态 `Reconnecting... 2/5` 里的「第几次 / 共几次」（orca `parseRetryAttemptRatio`）。
pub fn parse_retry_attempt_ratio(text: &str) -> Option<(u32, u32)> {
    let trimmed = text.trim();
    let head = trimmed.get(..12)?;
    if !head.eq_ignore_ascii_case("reconnecting") {
        return None;
    }
    let rest = &trimmed[12..];
    let rest = rest
        .strip_prefix("...")
        .or_else(|| rest.strip_prefix('…'))?;
    let (a, b) = rest.trim().split_once('/')?;
    let attempt: u32 = a.trim().parse().ok()?;
    let max: u32 = b.trim().parse().ok()?;
    (attempt > 0 && max >= attempt).then_some((attempt, max))
}

/// 驱动没给原始消息时的兜底（orca：`429 Too Many Requests` / `529 Overloaded` 等）。
pub fn retry_fallback_message(status: Option<u16>) -> Option<String> {
    let status = status?;
    let reason = match status {
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        529 => "Overloaded",
        _ => return Some(status.to_string()),
    };
    Some(format!("{status} {reason}"))
}

/// 压缩前后的上下文 token 数（驱动报多少记多少，存进 `ContextCompacted` 通知的 `details`）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CompactionSizes {
    pub before: Option<u64>,
    pub after: Option<u64>,
}

/// 把压缩前后 token 数写成通知 `details` 存的 JSON（两样都没有返回 `None`）。
pub fn compaction_details_json(sizes: CompactionSizes) -> Option<String> {
    if sizes.before.is_none() && sizes.after.is_none() {
        return None;
    }
    let mut obj = serde_json::Map::new();
    if let Some(before) = sizes.before {
        obj.insert("preTokens".into(), before.into());
    }
    if let Some(after) = sizes.after {
        obj.insert("postTokens".into(), after.into());
    }
    Some(serde_json::Value::Object(obj).to_string())
}

/// 读回 [`compaction_details_json`] 写的 JSON；读不懂按「不知道大小」处理。
pub fn parse_compaction_sizes(details: Option<&str>) -> CompactionSizes {
    let Some(value) = details.and_then(|d| serde_json::from_str::<serde_json::Value>(d).ok())
    else {
        return CompactionSizes::default();
    };
    let read = |key: &str| {
        value
            .get(key)
            .and_then(serde_json::Value::as_u64)
            .filter(|&n| n > 0)
    };
    CompactionSizes {
        before: read("preTokens"),
        after: read("postTokens"),
    }
}

/// 压缩分隔行里的 token 数缩写：`950` / `9.8k` / `152k` / `1.2M`（orca 「152k → 9.8k tokens」）。
pub fn format_token_count_short(n: u64) -> String {
    fn trim_one_decimal(v: f64, unit: &str) -> String {
        let s = format!("{v:.1}");
        let s = s.strip_suffix(".0").unwrap_or(&s);
        format!("{s}{unit}")
    }
    if n < 1_000 {
        n.to_string()
    } else if n < 10_000 {
        trim_one_decimal(n as f64 / 1_000.0, "k")
    } else if n < 999_500 {
        format!("{}k", (n as f64 / 1_000.0).round() as u64)
    } else {
        trim_one_decimal(n as f64 / 1_000_000.0, "M")
    }
}

/// 回复引用摘录的上限（orca `EXCERPT_MAX`）。
pub const REPLY_EXCERPT_MAX_CHARS: usize = 500;

/// 把被回复的消息截成引用摘录：去掉首尾空白，最多 500 字，截断处补 `…`。
pub fn reply_excerpt(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= REPLY_EXCERPT_MAX_CHARS {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(REPLY_EXCERPT_MAX_CHARS).collect();
    out.push('…');
    out
}

/// 气泡里引用条只显示一行：摘录的第一行非空文字。
pub fn reply_quote_first_line(excerpt: &str) -> Option<&str> {
    excerpt.lines().map(str::trim).find(|l| !l.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn at(y: i32, m: u32, d: u32, h: u32, min: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(y, m, d)
            .unwrap()
            .and_hms_opt(h, min, 0)
            .unwrap()
    }

    #[test]
    fn 消息时间按今天昨天今年往年分档() {
        let now = at(2026, 12, 10, 9, 0);
        assert_eq!(
            classify_message_time(at(2026, 12, 10, 8, 5), now),
            MessageTimeLabel::Today {
                time: "08:05".into()
            }
        );
        assert_eq!(
            classify_message_time(at(2026, 12, 9, 23, 59), now),
            MessageTimeLabel::Yesterday {
                time: "23:59".into()
            }
        );
        assert_eq!(
            classify_message_time(at(2026, 3, 3, 15, 4), now),
            MessageTimeLabel::ThisYear {
                month: 3,
                day: 3,
                time: "15:04".into()
            }
        );
        assert_eq!(
            classify_message_time(at(2025, 12, 31, 7, 30), now),
            MessageTimeLabel::Earlier {
                year: 2025,
                month: 12,
                day: 31,
                time: "07:30".into()
            }
        );
        // 跨年的「昨天」仍是昨天
        assert_eq!(
            classify_message_time(at(2025, 12, 31, 22, 0), at(2026, 1, 1, 1, 0)),
            MessageTimeLabel::Yesterday {
                time: "22:00".into()
            }
        );
        assert_eq!(
            format_message_time_full(at(2026, 3, 3, 15, 4)),
            "2026-03-03 15:04:00"
        );
        assert_eq!(month_short_en(3), "Mar");
        assert_eq!(month_short_en(0), "");
    }

    #[test]
    fn 代码块语言名按orca归一() {
        assert_eq!(code_fence_language_label(None), None);
        assert_eq!(code_fence_language_label(Some("  ")), None);
        assert_eq!(
            code_fence_language_label(Some("ts")).as_deref(),
            Some("TypeScript")
        );
        assert_eq!(
            code_fence_language_label(Some("RS")).as_deref(),
            Some("Rust")
        );
        assert_eq!(
            code_fence_language_label(Some("sh")).as_deref(),
            Some("Shell")
        );
        assert_eq!(
            code_fence_language_label(Some("bash")).as_deref(),
            Some("Bash")
        );
        assert_eq!(
            code_fence_language_label(Some("text")).as_deref(),
            Some("Plain text")
        );
        assert_eq!(
            code_fence_language_label(Some("csharp")).as_deref(),
            Some("C#")
        );
        assert_eq!(
            code_fence_language_label(Some("tsx")).as_deref(),
            Some("TSX")
        );
        assert_eq!(
            code_fence_language_label(Some("c++")).as_deref(),
            Some("C++")
        );
        // 不认识的标签原样显示
        assert_eq!(
            code_fence_language_label(Some("MyDSL")).as_deref(),
            Some("MyDSL")
        );
    }

    #[test]
    fn 复制在windows上按crlf且大文本原样() {
        assert_eq!(clipboard_line_endings("a\nb", false), "a\nb");
        assert_eq!(clipboard_line_endings("a\nb\n", true), "a\r\nb\r\n");
        // 已是 CRLF 的不重复加
        assert_eq!(clipboard_line_endings("a\r\nb", true), "a\r\nb");
        assert!(matches!(
            clipboard_line_endings("single", true),
            Cow::Borrowed(_)
        ));
        let big = "x\n".repeat(CLIPBOARD_CRLF_MAX_BYTES);
        assert!(matches!(
            clipboard_line_endings(&big, true),
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn 限流倒计时向上取整且归零后只剩重试中() {
        let retry = RateLimitRetry {
            attempt: Some(2),
            max_attempts: Some(10),
            retry_at_ms: Some(20_000),
            server_busy: false,
            raw_message: None,
        };
        assert_eq!(
            retry_status_parts(&retry, 8_100),
            RetryStatusParts {
                remaining_secs: Some(12),
                attempt: Some((2, 10)),
                server_busy: false,
            }
        );
        assert_eq!(retry_status_parts(&retry, 20_000).remaining_secs, None);
        let no_max = RateLimitRetry {
            attempt: Some(3),
            ..RateLimitRetry::default()
        };
        assert_eq!(retry_status_parts(&no_max, 0).attempt, None);
    }

    #[test]
    fn 重试按状态码与错误码分限流和服务端繁忙() {
        assert!(!retry_is_server_busy(Some(429), None, ""));
        assert!(!retry_is_server_busy(None, Some("rate_limit_exceeded"), ""));
        assert!(!retry_is_server_busy(None, Some("Rate-Limit"), ""));
        assert!(!retry_is_server_busy(None, None, "HTTP 429 from upstream"));
        // 有状态码时以状态码为准（orca 只在没有状态码时看原文里的 429）
        assert!(retry_is_server_busy(
            Some(500),
            None,
            "HTTP 429 from upstream"
        ));
        assert!(
            retry_is_server_busy(None, None, "error 4290"),
            "4290 不是 429"
        );
        assert!(retry_is_server_busy(
            Some(529),
            Some("overloaded_error"),
            "Overloaded"
        ));
        assert!(retry_is_server_busy(Some(503), None, ""));
        assert!(!retry_is_server_busy(
            None,
            None,
            "Rate limit reached, retrying"
        ));
        assert!(retry_is_server_busy(None, None, "server is overloaded"));
        assert!(retry_is_server_busy(None, None, "Reconnecting... 2/5"));
        assert_eq!(
            retry_fallback_message(Some(529)).as_deref(),
            Some("529 Overloaded")
        );
        assert_eq!(
            retry_fallback_message(Some(429)).as_deref(),
            Some("429 Too Many Requests")
        );
        assert_eq!(retry_fallback_message(Some(418)).as_deref(), Some("418"));
        assert_eq!(retry_fallback_message(None), None);
        assert_eq!(
            parse_retry_attempt_ratio("Reconnecting... 2/5"),
            Some((2, 5))
        );
        assert_eq!(
            parse_retry_attempt_ratio("  reconnecting… 1 / 3 "),
            Some((1, 3))
        );
        assert_eq!(parse_retry_attempt_ratio("Reconnecting... 6/5"), None);
        assert_eq!(parse_retry_attempt_ratio("Reconnecting 2/5"), None);
        assert_eq!(parse_retry_attempt_ratio("stream error"), None);
    }

    #[test]
    fn 压缩大小往返且缩写对齐orca() {
        let sizes = CompactionSizes {
            before: Some(152_000),
            after: Some(9_800),
        };
        let json = compaction_details_json(sizes).unwrap();
        assert_eq!(parse_compaction_sizes(Some(&json)), sizes);
        assert_eq!(compaction_details_json(CompactionSizes::default()), None);
        assert_eq!(
            parse_compaction_sizes(Some("not json")),
            CompactionSizes::default()
        );
        assert_eq!(parse_compaction_sizes(None), CompactionSizes::default());
        assert_eq!(
            parse_compaction_sizes(Some(r#"{"preTokens":0,"postTokens":12}"#)),
            CompactionSizes {
                before: None,
                after: Some(12)
            }
        );
        assert_eq!(format_token_count_short(950), "950");
        assert_eq!(format_token_count_short(9_800), "9.8k");
        assert_eq!(format_token_count_short(2_000), "2k");
        assert_eq!(format_token_count_short(152_340), "152k");
        assert_eq!(format_token_count_short(1_260_000), "1.3M");
        assert_eq!(format_token_count_short(1_000_000), "1M");
    }

    #[test]
    fn 回复摘录最多500字且引用条只取首行() {
        assert_eq!(reply_excerpt("  hi \n"), "hi");
        let long = "字".repeat(501);
        let ex = reply_excerpt(&long);
        assert_eq!(ex.chars().count(), 501);
        assert!(ex.ends_with('…'));
        assert_eq!(
            reply_quote_first_line("\n\n  第一行 \n第二行"),
            Some("第一行")
        );
        assert_eq!(reply_quote_first_line("  \n "), None);
    }
}
