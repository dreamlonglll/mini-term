import '../rust/api/types.dart';

/// 配对 / 深链链接的来源。
enum PairingLinkOrigin {
  /// 系统传入的 `miniterm://` 或 http(s) 深链（任何网页、任何 App 都能触发）。
  deepLink,

  /// 用户在 App 内主动对准二维码扫到的链接。
  qrScan,
}

/// 中转端点是否为明文连接：只有 `wss://` 算加密，其余一律按明文处理（fail-safe）。
bool isPlaintextRelayUrl(String relayWsUrl) =>
    !relayWsUrl.trim().toLowerCase().startsWith('wss://');

/// 链接是否携带一次性配对码。
bool linkHasPairingCode(UiParsedLink link) =>
    (link.pairingCode ?? '').trim().isNotEmpty;

/// 判定链接在交给核心（`pairWithLink`）之前是否必须先经用户确认。
///
/// - 深链：带配对码的链接会让核心立刻清空当前会话、连到链接里的中转，对方回应后被存成
///   已配对桌面并成为下次启动的默认连接——任何网页都能触发，必须确认；不带配对码的只会
///   切到本机已保存的桌面或报错，不会把凭证交给未知中转，原样放行。
/// - 扫码：用户主动对准二维码，加密（`wss://`）链接维持直接配对；明文链接先确认。
bool pairingLinkNeedsConfirmation(
  UiParsedLink link,
  PairingLinkOrigin origin,
) =>
    switch (origin) {
      PairingLinkOrigin.deepLink => linkHasPairingCode(link),
      PairingLinkOrigin.qrScan => isPlaintextRelayUrl(link.relayWsUrl),
    };

/// 一份待用户确认的配对请求，承载确认框要展示的全部信息。
///
/// ⚠️ 请求按**实例同一性**区分（不覆写 `==`、不提供 const 构造）：被新链接替换后，旧框
/// 里的「确认」认不出当前挂起的请求，作用不到新链接上。
class PairingConfirmRequest {
  PairingConfirmRequest({
    required this.rawLink,
    required this.link,
    required this.newRelay,
    required this.leavesCurrentDesktop,
    this.currentDesktopId,
    this.currentDesktopName,
  });

  /// 原样交给核心的链接文本（核心会用同一个解析器重新解析，展示与执行一致）。
  final String rawLink;
  final UiParsedLink link;

  /// 中转地址不在任何已保存桌面里：这是一个新的中转服务器。
  final bool newRelay;

  /// 确认后会离开当前连接（或正在连接）的桌面。
  final bool leavesCurrentDesktop;
  final String? currentDesktopId;
  final String? currentDesktopName;

  bool get plaintext => isPlaintextRelayUrl(link.relayWsUrl);
  bool get hasPairingCode => linkHasPairingCode(link);
}

/// 根据已保存桌面与当前桌面，整理一份确认框信息。
///
/// [currentDesktopKey] 是核心的复合键 `"{relay_ws_url}::{desktop_id}"`。
PairingConfirmRequest buildPairingConfirmRequest({
  required String rawLink,
  required UiParsedLink link,
  required List<UiSavedDesktop> savedDesktops,
  required String? currentDesktopKey,
}) {
  final knownRelay =
      savedDesktops.any((d) => d.relayWsUrl == link.relayWsUrl);
  UiSavedDesktop? current;
  if (currentDesktopKey != null) {
    for (final d in savedDesktops) {
      if (d.key == currentDesktopKey) {
        current = d;
        break;
      }
    }
  }
  final leaves = currentDesktopKey != null &&
      currentDesktopKey.isNotEmpty &&
      !_staysOnCurrentDesktop(link, currentDesktopKey);
  return PairingConfirmRequest(
    rawLink: rawLink,
    link: link,
    newRelay: !knownRelay,
    leavesCurrentDesktop: leaves,
    currentDesktopId: current?.desktopId ??
        _desktopIdFromKey(currentDesktopKey),
    currentDesktopName: current?.desktopName,
  );
}

/// 不带配对码、且指向当前桌面所在中转（及同一桌面标识）时，核心不会离开当前桌面。
/// 带配对码时核心总会清空当前会话重新配对。
bool _staysOnCurrentDesktop(UiParsedLink link, String currentKey) {
  if (linkHasPairingCode(link)) return false;
  final prefix = '${link.relayWsUrl}::';
  if (!currentKey.startsWith(prefix)) return false;
  final did = link.desktopId;
  return did == null || currentKey == '$prefix$did';
}

String? _desktopIdFromKey(String? key) {
  if (key == null) return null;
  final idx = key.lastIndexOf('::');
  if (idx < 0 || idx + 2 >= key.length) return null;
  return key.substring(idx + 2);
}
