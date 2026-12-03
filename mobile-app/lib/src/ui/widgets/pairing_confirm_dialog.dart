import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:material_ui/material_ui.dart';

import '../../i18n/app_strings.dart';
import '../../state/app_controller.dart';
import '../../state/pairing_confirm.dart';
import '../../theme/app_theme.dart';
import '../../utils/project_tree.dart';

/// 确认按钮在框出现后短暂禁用：防止上一个框被新链接替换的瞬间，用户落下的那次点击
/// 直接点中新框的「确认」（点击劫持）。
const Duration pairingConfirmArmDelay = Duration(milliseconds: 600);

/// 弹出配对确认框；用户点「确认」返回 true，取消 / 点遮罩 / 返回键一律返回 false。
Future<bool> showPairingConfirmDialog({
  required BuildContext context,
  required AppStrings strings,
  required PairingConfirmRequest request,
}) async {
  final confirmed = await showDialog<bool>(
    context: context,
    builder: (_) => PairingConfirmDialog(request: request, strings: strings),
  );
  return confirmed == true;
}

/// 配对确认框：完整中转地址与是否加密、桌面标识、是否为新中转、明文警告、会离开当前桌面。
class PairingConfirmDialog extends StatefulWidget {
  const PairingConfirmDialog({
    super.key,
    required this.request,
    required this.strings,
  });

  final PairingConfirmRequest request;
  final AppStrings strings;

  @override
  State<PairingConfirmDialog> createState() => _PairingConfirmDialogState();
}

class _PairingConfirmDialogState extends State<PairingConfirmDialog> {
  Timer? _armTimer;
  bool _armed = false;

  @override
  void initState() {
    super.initState();
    _armTimer = Timer(pairingConfirmArmDelay, () {
      if (mounted) setState(() => _armed = true);
    });
  }

  @override
  void dispose() {
    _armTimer?.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final s = widget.strings;
    final c = context.appColors;
    final req = widget.request;
    final link = req.link;
    final hasCode = req.hasPairingCode;
    final desktopId = link.desktopId;

    return AlertDialog(
      icon: Icon(
        req.plaintext ? Icons.gpp_maybe_outlined : Icons.link_rounded,
        color: req.plaintext ? c.error : c.accent,
      ),
      title: Text(hasCode ? s.pairConfirmTitle : s.connectConfirmTitle),
      scrollable: true,
      content: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Text(
            hasCode ? s.pairConfirmIntro : s.connectConfirmIntro,
            style: TextStyle(
              fontSize: 13.5,
              height: 1.5,
              color: c.textSecondary,
            ),
          ),
          const SizedBox(height: 14),
          _InfoBlock(
            label: s.pairConfirmRelayLabel,
            value: link.relayWsUrl,
            trailing: RelaySecurityBadge(
              plaintext: req.plaintext,
              strings: s,
            ),
          ),
          if (desktopId != null && desktopId.isNotEmpty) ...[
            const SizedBox(height: 10),
            _InfoBlock(label: s.pairConfirmDesktopLabel, value: desktopId),
          ],
          if (req.newRelay) ...[
            const SizedBox(height: 12),
            _NoticeBox(
              icon: Icons.fiber_new_rounded,
              color: c.attention,
              text: s.pairConfirmNewRelay,
            ),
          ],
          if (req.plaintext) ...[
            const SizedBox(height: 10),
            PlaintextRelayWarning(strings: s),
          ],
          if (req.leavesCurrentDesktop) ...[
            const SizedBox(height: 10),
            _NoticeBox(
              icon: Icons.swap_horiz_rounded,
              color: c.textSecondary,
              text: s.pairConfirmLeaveCurrent(
                formatDesktopLabel(
                  desktopId: req.currentDesktopId,
                  desktopName: req.currentDesktopName,
                  defaultLabel: s.defaultDesktopName,
                ),
              ),
            ),
          ],
        ],
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.of(context).pop(false),
          child: Text(s.cancel),
        ),
        FilledButton(
          style: req.plaintext
              ? FilledButton.styleFrom(backgroundColor: c.error)
              : null,
          onPressed: _armed ? () => Navigator.of(context).pop(true) : null,
          child: Text(hasCode ? s.pairConfirmAction : s.connectConfirmAction),
        ),
      ],
    );
  }
}

class _InfoBlock extends StatelessWidget {
  const _InfoBlock({
    required this.label,
    required this.value,
    this.trailing,
  });

  final String label;
  final String value;
  final Widget? trailing;

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    return Container(
      padding: const EdgeInsets.fromLTRB(12, 9, 12, 10),
      decoration: BoxDecoration(
        color: c.bgBase,
        borderRadius: BorderRadius.circular(12),
        border: Border.all(color: c.borderSubtle),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              Expanded(
                child: Text(
                  label,
                  style: TextStyle(fontSize: 11.5, color: c.textMuted),
                ),
              ),
              ?trailing,
            ],
          ),
          const SizedBox(height: 4),
          // 完整地址逐字展示（不截断、可选中），方便与桌面端核对
          SelectableText(
            value,
            style: TextStyle(
              fontSize: 13,
              fontFamily: 'monospace',
              fontWeight: FontWeight.w600,
              color: c.textPrimary,
              height: 1.35,
            ),
          ),
        ],
      ),
    );
  }
}

class _NoticeBox extends StatelessWidget {
  const _NoticeBox({
    required this.icon,
    required this.color,
    required this.text,
  });

  final IconData icon;
  final Color color;
  final String text;

  @override
  Widget build(BuildContext context) {
    return Container(
      padding: const EdgeInsets.fromLTRB(10, 9, 12, 9),
      decoration: BoxDecoration(
        color: color.withValues(alpha: 0.1),
        borderRadius: BorderRadius.circular(10),
        border: Border.all(color: color.withValues(alpha: 0.35)),
      ),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Icon(icon, size: 17, color: color),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              text,
              style: TextStyle(fontSize: 12.5, height: 1.45, color: color),
            ),
          ),
        ],
      ),
    );
  }
}

/// 中转连接是否加密的小标识（加密 / 未加密）。
class RelaySecurityBadge extends StatelessWidget {
  const RelaySecurityBadge({
    super.key,
    required this.plaintext,
    required this.strings,
  });

  final bool plaintext;
  final AppStrings strings;

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    final color = plaintext ? c.error : c.success;
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 2),
      decoration: BoxDecoration(
        color: color.withValues(alpha: 0.12),
        borderRadius: BorderRadius.circular(99),
        border: Border.all(color: color.withValues(alpha: 0.4)),
      ),
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          Icon(
            plaintext ? Icons.lock_open_rounded : Icons.lock_rounded,
            size: 12,
            color: color,
          ),
          const SizedBox(width: 4),
          Text(
            plaintext ? strings.relayPlaintext : strings.relayEncrypted,
            style: TextStyle(
              fontSize: 11,
              fontWeight: FontWeight.w600,
              color: color,
            ),
          ),
        ],
      ),
    );
  }
}

/// 明文中转的醒目警告（确认框与粘贴配对链接抽屉同一口径）。
class PlaintextRelayWarning extends StatelessWidget {
  const PlaintextRelayWarning({super.key, required this.strings});

  final AppStrings strings;

  @override
  Widget build(BuildContext context) {
    return _NoticeBox(
      icon: Icons.warning_amber_rounded,
      color: context.appColors.error,
      text: strings.plaintextRelayWarning,
    );
  }
}

/// 深链配对确认框的宿主：监听 [AppController.pendingPairing]，在根 Navigator 上弹出
/// 确认框（镜像页、历史页、扫码页、底部抽屉在最上层时也盖在它们之上）。
///
/// - 同一时间只有一个确认框：挂起请求被新链接替换时，先移除旧框再为新请求弹新框；
/// - 旧框的确认 / 取消经 [AppController.confirmPendingPairing] /
///   [AppController.cancelPendingPairing] 按实例同一性核对，作用不到新请求上；
/// - 冷启动时链接可能早于本组件挂载到达：挂载后的第一帧会补弹。
class PairingConfirmHost extends StatefulWidget {
  const PairingConfirmHost({
    super.key,
    required this.controller,
    required this.child,
  });

  final AppController controller;
  final Widget child;

  @override
  State<PairingConfirmHost> createState() => _PairingConfirmHostState();
}

class _PairingConfirmHostState extends State<PairingConfirmHost> {
  PairingConfirmRequest? _shownRequest;
  Route<bool>? _shownRoute;
  bool _syncScheduled = false;

  ValueListenable<PairingConfirmRequest?> get _pending =>
      widget.controller.pendingPairing;

  @override
  void initState() {
    super.initState();
    _pending.addListener(_scheduleSync);
    _scheduleSync();
  }

  @override
  void didUpdateWidget(covariant PairingConfirmHost oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (!identical(oldWidget.controller, widget.controller)) {
      oldWidget.controller.pendingPairing.removeListener(_scheduleSync);
      _pending.addListener(_scheduleSync);
      _scheduleSync();
    }
  }

  @override
  void dispose() {
    _pending.removeListener(_scheduleSync);
    super.dispose();
  }

  /// 弹框 / 关框挪到帧尾做：通知可能在 build 期间或 Navigator 加锁时到达。
  void _scheduleSync() {
    if (_syncScheduled) return;
    _syncScheduled = true;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      _syncScheduled = false;
      _sync();
    });
    WidgetsBinding.instance.ensureVisualUpdate();
  }

  void _sync() {
    if (!mounted) return;
    final request = _pending.value;
    if (identical(request, _shownRequest)) return;

    // 先撤掉旧框（不论它是否在栈顶），保证同一时间只有一个确认框
    final oldRoute = _shownRoute;
    _shownRoute = null;
    _shownRequest = null;
    if (oldRoute != null && oldRoute.isActive) {
      oldRoute.navigator?.removeRoute(oldRoute);
    }
    if (request == null) return;

    final navigator = Navigator.of(context, rootNavigator: true);
    final route = DialogRoute<bool>(
      context: context,
      builder: (_) => PairingConfirmDialog(
        request: request,
        strings: widget.controller.strings,
      ),
    );
    _shownRequest = request;
    _shownRoute = route;
    navigator.push<bool>(route).then((confirmed) {
      if (identical(_shownRoute, route)) {
        _shownRoute = null;
        _shownRequest = null;
      }
      if (confirmed == true) {
        unawaited(widget.controller.confirmPendingPairing(request));
      } else {
        widget.controller.cancelPendingPairing(request);
      }
    });
  }

  @override
  Widget build(BuildContext context) => widget.child;
}
