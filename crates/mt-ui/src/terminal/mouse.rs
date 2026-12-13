//! 鼠标上报：把点击 / 拖动 / 移动 / 滚轮翻成终端认识的转义序列。
//!
//! 纯编码本体已下沉到 [`mt_terminal::mouse`]（供桌面端渲染与 `mt-service` 移动端远程滚轮共用），
//! 这里原路径再导出，调用方行为不变。

pub use mt_terminal::mouse::{
    GridPos, MouseAction, MouseBtn, MouseMods, WheelDir, alt_screen_scroll_bytes,
    mouse_report_bytes, mouse_reporting_active, prefers_local_handling,
};
