//! Windows ConPTY win32-input-mode（`CSI ? 9001h`）的传统前缀查表。
//!
//! conhost 收到过一条 win32-input-mode 记录后，就不再把写入末尾的不完整序列当按键冲掉：
//! 裸 `ESC` 与 `ESC` + `[ O DEL` 会挂到下一键，`ESC` + `] P X ^ _` 更会吞掉之后的所有按键
//! 直到下一条 Esc 记录。这里提供全仓唯一一份「传统前缀字节 → 等价 WSI 记录」映射表，
//! 供桌面键盘编码（`mt-ui`）与移动端应急按键（`mt-service`）共用，避免两侧漂移。

/// 按传统前缀字节查对应的 win32-input-mode 按键记录。
///
/// 按传统字节查表而不是按键名，`Esc` / `Ctrl+[` / `Shift+Esc` / `Ctrl+Alt+[` 这些
/// 同字节的键才不会漏。VK / Sc 按美式布局写死。
pub fn held_prefix_record(legacy: &[u8]) -> Option<&'static [u8]> {
    let record: &'static [u8] = match legacy {
        // VK_ESCAPE / Sc 0x01 / Uc ESC / 无修饰。
        b"\x1b" => b"\x1b[27;1;27;1;0;1_",
        // 以下都带 LEFT_ALT(Cs=2),要按 Shift 才打得出的再加 SHIFT(Cs=18)。
        b"\x1b[" => b"\x1b[219;26;91;1;2;1_",
        b"\x1b]" => b"\x1b[221;27;93;1;2;1_",
        b"\x1b\\" => b"\x1b[220;43;92;1;2;1_",
        b"\x1bO" => b"\x1b[79;24;79;1;18;1_",
        b"\x1bP" => b"\x1b[80;25;80;1;18;1_",
        b"\x1bX" => b"\x1b[88;45;88;1;18;1_",
        b"\x1b^" => b"\x1b[54;7;94;1;18;1_",
        b"\x1b_" => b"\x1b[189;12;95;1;18;1_",
        // Alt+Backspace:Uc 与真实键盘一样是 BS,conhost 自己翻成 `ESC DEL`。
        b"\x1b\x7f" => b"\x1b[8;14;8;1;2;1_",
        _ => return None,
    };
    Some(record)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 裸_esc_与会挂起的前缀命中记录其余放行() {
        assert_eq!(
            held_prefix_record(b"\x1b"),
            Some(&b"\x1b[27;1;27;1;0;1_"[..])
        );
        assert_eq!(
            held_prefix_record(b"\x1b\x7f"),
            Some(&b"\x1b[8;14;8;1;2;1_"[..])
        );
        assert_eq!(held_prefix_record(b"\x1b[A"), None);
        assert_eq!(held_prefix_record(b"a"), None);
    }
}
