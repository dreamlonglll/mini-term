//! 输入卡闪一次（R1#51，orca `native-chat-composer-glow.ts` + `main.css` 的
//! `@keyframes native-chat-composer-glow`）：外部把文字交给输入框（「Add to chat」、回到此处回填原文）
//! 时，输入卡描一圈 1px ring 再加 16px 光晕；整段 2s，前一半保持、后一半按 `ease-out` 淡掉；再触发
//! 从头来；开着「减少动态效果」不播（orca `prefers-reduced-motion: reduce` → `animation: none`）。

/// 整段时长（orca `NATIVE_CHAT_COMPOSER_GLOW_MS`）。
pub const COMPOSER_GLOW_MS: u64 = 2_000;

/// CSS `ease-out` = `cubic-bezier(0, 0, 0.58, 1)`：按 x 解出 t 再取 y。
fn ease_out(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    let (x1, y1, x2, y2) = (0.0f32, 0.0f32, 0.58f32, 1.0f32);
    let bez = |t: f32, a: f32, b: f32| {
        let u = 1.0 - t;
        3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
    };
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    for _ in 0..30 {
        let mid = (lo + hi) / 2.0;
        if bez(mid, x1, x2) < x {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    bez((lo + hi) / 2.0, y1, y2)
}

/// 触发后 `elapsed_ms` 时光晕的强度（0..=1，乘到 ring 与光晕的不透明度上）；播完或减少动态效果时
/// 返回 `None`（不画、也不用再要帧）。
pub fn composer_glow_strength(elapsed_ms: u64, reduce_motion: bool) -> Option<f32> {
    if reduce_motion || elapsed_ms >= COMPOSER_GLOW_MS {
        return None;
    }
    let half = COMPOSER_GLOW_MS / 2;
    if elapsed_ms <= half {
        return Some(1.0);
    }
    let x = (elapsed_ms - half) as f32 / half as f32;
    Some((1.0 - ease_out(x)).clamp(0.0, 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 前一秒保持_后一秒淡出_播完与减少动态效果不画() {
        assert_eq!(composer_glow_strength(0, false), Some(1.0));
        assert_eq!(composer_glow_strength(1_000, false), Some(1.0));
        let mid = composer_glow_strength(1_500, false).unwrap();
        // ease-out：前段降得快，中点已过半
        assert!(mid < 0.5 && mid > 0.05, "{mid}");
        let late = composer_glow_strength(1_900, false).unwrap();
        assert!(late < mid && late >= 0.0);
        assert_eq!(composer_glow_strength(2_000, false), None);
        assert_eq!(composer_glow_strength(5_000, false), None);
        assert_eq!(composer_glow_strength(0, true), None);
    }

    #[test]
    fn ease_out_端点与单调() {
        assert!(ease_out(0.0).abs() < 1e-4);
        assert!((ease_out(1.0) - 1.0).abs() < 1e-4);
        let mut prev = 0.0;
        for i in 1..=20 {
            let v = ease_out(i as f32 / 20.0);
            assert!(v >= prev);
            prev = v;
        }
    }
}
