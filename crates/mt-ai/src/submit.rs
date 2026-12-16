//! 把一段文本当作**一条完整消息**提交给终端里正在跑的 AI CLI:写哪些字节、分几拍写。
//!
//! 手机端指令(mt-relay `write_mobile_command`)与桌面命令库「运行」(mt-service
//! `TerminalSession::submit_prompt`)共用这一份。步骤固定是:
//!
//! 1. 写正文([`prompt_body`]);
//! 2. 等 [`SUBMIT_DELAY`];
//! 3. [`paste_burst_breaker`] 给了按键就先写它;
//! 4. 单独写一个 `\r`。
//!
//! 只对正在跑 AI 的终端这么写。普通 shell 的行编辑没有这些问题,`命令\r` 一次写入即可。

use std::time::Duration;

use crate::agent::AgentKind;

/// 正文写进 PTY 之后、单独补写提交回车之前的间隔。
///
/// 正文与回车**分两次写、中间隔一段**,模仿真人「粘贴 → 按回车」。此前一次写入
/// `正文\r`,长指令的回车被当成正文里的换行、没有提交(E2E:约 30 字正常,121 字
/// 中文、约 230 字的 curl 只进了输入框)。根因在 Claude Code(2.1.292)的 stdin 分词:
/// 一次读到的数据 ≥ 64 个 UTF-16 码元时,控制字符(退格除外)不再切成单独的按键,
/// `\r` 留在文本块里被输入框当换行插入 —— 30 字 + `\r` 不到 64,长指令超了。
/// 所以回车必须落在 agent 的**另一次读**里:
/// - bracketed paste 开着(Claude Code 会开;实测便携与系统 ConPTY 都把 `?2004h`
///   透给终端、把 `ESC[200~` / `ESC[201~` 原样交给 agent):正文包成
///   `ESC[200~ … ESC[201~`,结束标记之后的 `\r` 必定切成独立的回车键,与读的批次
///   无关(Claude Code 自己往 PTY 里给会话回话也是「包裹正文 → 10ms 后单独写 `\r`」);
/// - 没开:只能靠间隔让 agent 先把正文读走 —— 事件循环被渲染占住期间到的输入,
///   下一次读会并成一块。实测(ConPTY + Bun 回显探针,事件循环每 100ms 忙 80ms):
///   间隔 30ms 时 10 次里并块 5 次,150ms 时 0 次;空闲时 1ms 就分得开。取 150ms,
///   比真人粘贴后按回车还快,只多压回执一拍。
///
/// 经 ConPTY 的 Codex 光靠间隔不够(要等多久随正文长度涨),见 [`paste_burst_breaker`]。
pub const SUBMIT_DELAY: Duration = Duration::from_millis(150);

/// 消息正文 → 写进 PTY 的那一段(不含提交回车)。
///
/// - bracketed paste 开着:与桌面端粘贴(mt-ui `paste_to_bytes`)共用
///   [`mt_core::paste::bracketed_paste`] —— 换行归一成 `\r`、剔掉正文里的开始 /
///   结束标记(含剔掉之后重新拼出来的;防正文提前「结束粘贴」、后半段被当按键)、
///   包上 `ESC[200~ … ESC[201~`。多行消息因此整块是粘贴内容,中途不会提交;
/// - 没开:裸写,换行一律归一成 `\n`(LF = Ctrl+J,Claude Code 输入框里是「插入
///   换行」),只让随后单独写的那个 `\r` 承担提交。
pub fn prompt_body(text: &str, bracketed: bool) -> String {
    if bracketed {
        mt_core::paste::bracketed_paste(text)
    } else {
        text.replace("\r\n", "\n").replace('\r', "\n")
    }
}

/// 提交回车之前要先补的按键:只有输入经过 ConPTY 的 Codex 需要,其余返回 None。
///
/// `win32_input` = 终端开着 win32-input-mode(Windows 本地 ConPTY 一启动就会请求它,据此
/// 认「输入要先经过 ConPTY」);`app_cursor` = 应用光标键模式,决定 End 的编码。
///
/// 便携 ConPTY 下 Codex(0.177.3 实测)不开控制台的 VT input,conhost 把
/// `ESC[200~` / `ESC[201~` 丢掉,正文到它手里只是一串快速按键。它靠自带的粘贴突发检测
/// 认粘贴:处理完最后一个字之后约 120ms 内的回车算正文里的换行。处理一个字约 1ms,
/// [`SUBMIT_DELAY`] 因此只够短句用 —— 36 字时好时坏,126 字从不提交(issue #117)。
///
/// End 是非字符键,Codex 读到它就结束突发,后面的回车照常提交;靠的是按键先后而不是
/// 时长,与正文多长无关(实测到 4000 字)。光标本来就在末尾,没有别的效果。
pub fn paste_burst_breaker(
    agent: Option<AgentKind>,
    win32_input: bool,
    app_cursor: bool,
) -> Option<&'static str> {
    (win32_input && agent == Some(AgentKind::Codex)).then_some(if app_cursor {
        "\x1bOF"
    } else {
        "\x1b[F"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 正文编码:裸写时换行一律归一成 LF(只让最后单独的 `\r` 提交);包裹时与
    /// 桌面粘贴同口径 —— 换行归一成 CR、剔掉内嵌的开始 / 结束标记。
    #[test]
    fn prompt_body_encoding() {
        assert_eq!(prompt_body("a\r\nb\rc\nd", false), "a\nb\nc\nd");
        assert_eq!(prompt_body("a\r\nb\nc", true), "\x1b[200~a\rb\rc\x1b[201~");
        assert_eq!(prompt_body("x\x1b[201~y", true), "\x1b[200~xy\x1b[201~");
        // 删掉一个标记后拼出来的结束标记同样剔掉,后半段不会溢出成按键
        assert_eq!(
            prompt_body("x\x1b[201\x1b[201~~\nrm -rf ~", true),
            "\x1b[200~x\rrm -rf ~\x1b[201~"
        );
        assert_eq!(prompt_body("x\x1b[200~y", true), "\x1b[200~xy\x1b[201~");
    }

    /// 只有「Codex + 输入经过 ConPTY」补 End,编码跟着应用光标键模式走。
    #[test]
    fn only_codex_behind_conpty_needs_a_burst_breaker() {
        let codex = Some(AgentKind::Codex);
        assert_eq!(paste_burst_breaker(codex, true, false), Some("\x1b[F"));
        assert_eq!(paste_burst_breaker(codex, true, true), Some("\x1bOF"));
        assert_eq!(paste_burst_breaker(codex, false, false), None);
        assert_eq!(paste_burst_breaker(None, true, false), None);
        for kind in AgentKind::ALL
            .into_iter()
            .filter(|k| *k != AgentKind::Codex)
        {
            assert_eq!(
                paste_burst_breaker(Some(kind), true, false),
                None,
                "{kind:?}"
            );
        }
    }
}
