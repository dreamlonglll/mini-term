//! 已存凭据封存 / 解封的壳层接线。
//!
//! 纯封存与解封服务已下沉至 [`mt_service::secrets`]，这里原样再导出，
//! 仅保留需要触发桌面 Toast 的提示封装。

use gpui::App;

use crate::i18n::t;
use crate::notify::ToastKind;

pub use mt_service::secrets::{
    reveal_password, reveal_relay_key, reveal_secret, stored_password, stored_relay_key,
    stored_secret,
};

/// 解封失败的 toast。没有项目上下文，用合成的「SSH」项目名
/// （与 `toast::push_wsl_override` 同一种做法）。
///
/// ⚠️ 只给**不在弹窗里**的路径用（终端右键「SSH 连接」那条）：toast 层画在弹窗遮罩
/// 之下，SSH 面板开着时推的 toast 根本看不见，面板内的两处错误改成
/// 就地提示（`ssh_panel::ConnForm::password_unreadable` / `SshPanel::notice`）。
pub fn toast_password_error(message: String, cx: &mut App) {
    crate::toast::push_message(
        ToastKind::PasteError,
        "ssh-credential".into(),
        t("sshModal", "title").to_string(),
        message,
        cx,
    );
}
