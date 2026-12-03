import '../rust/api/types.dart';

/// 系统通知的纯决策（不碰平台通道，便于单测）。
///
/// 哪些边沿算「完成 / 等你处理」由 Rust 核心判定（`pane_alerts` 模块，见 [UiPaneAlert]）；
/// 这里只决定**这一条要不要弹出来**，以及通知 id 怎么取。

/// 同一台桌面上同一个 pane 的通知共用一个 id：新的一条覆盖旧的，通知栏里每个会话最多一条。
///
/// FNV-1a 32 位，跨进程稳定（`String.hashCode` 不保证）；恒带 0x10000 位，
/// 不会撞上前台服务常驻通知的固定 id（1）。
int alertNotificationId(String desktopKey, String paneId) {
  var hash = 0x811c9dc5;
  for (final unit in '$desktopKey\u0000$paneId'.codeUnits) {
    hash ^= unit;
    hash = (hash * 0x01000193) & 0xffffffff;
  }
  return (hash & 0x3fffffff) | 0x10000;
}

/// 这条告警要不要弹成系统通知。
///
/// - 通知总开关关着 → 不弹；
/// - 告警属于已经离开的桌面（换桌面前的最后几条）→ 不弹；
/// - App 在前台时：正看着这个会话的镜像 → 不弹（就在眼前）；重连快照补报的 → 不弹
///   （用户刚把 App 切回来，列表上的状态灯已经说明了一切，横幅一串只是噪音）；
/// - 其余一律弹：后台 / 锁屏 / 前台但在看别的会话。
bool shouldPostAlert({
  required UiPaneAlert alert,
  required bool notificationsEnabled,
  required bool appInForeground,
  required String? currentDesktopKey,
  required String? viewingPaneId,
}) {
  if (!notificationsEnabled) return false;
  if (alert.desktopKey != currentDesktopKey) return false;
  if (appInForeground) {
    if (alert.catchUp) return false;
    if (viewingPaneId != null && viewingPaneId == alert.paneId) return false;
  }
  return true;
}

/// 从一份状态里挑出 `seq` 比 [lastSeq] 大的告警（窗口按 seq 升序）。
List<UiPaneAlert> newAlertsSince(List<UiPaneAlert> window, int lastSeq) =>
    window.where((a) => a.seq > lastSeq).toList(growable: false);
