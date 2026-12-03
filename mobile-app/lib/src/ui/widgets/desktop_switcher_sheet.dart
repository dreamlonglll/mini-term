import 'package:material_ui/material_ui.dart';
import 'package:flutter/services.dart';

import '../../rust/api/types.dart';
import '../../state/app_controller.dart';
import '../../theme/app_theme.dart';
import '../../utils/project_tree.dart';
import 'status_dot.dart';

/// 顶栏紧凑桌面端胶囊按钮。
class DesktopTriggerChip extends StatelessWidget {
  const DesktopTriggerChip({
    super.key,
    required this.controller,
    required this.onTap,
  });

  final AppController controller;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final s = controller.strings;
    final c = context.appColors;
    final st = controller.state;

    final label = formatDesktopLabel(
      desktopId: st.currentDesktopId,
      desktopName: st.currentDesktopName,
      defaultLabel: s.defaultDesktopName,
    );

    final light = switch (st.phase) {
      UiPhase.connected when st.desktopOnline == true => PaneLightKind.online,
      UiPhase.connected when st.desktopOnline == false => PaneLightKind.offline,
      UiPhase.revoked || UiPhase.rejected => PaneLightKind.error,
      _ => PaneLightKind.pending,
    };

    return Material(
      color: c.bgBase,
      shape: StadiumBorder(side: BorderSide(color: c.borderSubtle)),
      clipBehavior: Clip.antiAlias,
      child: InkWell(
        onTap: onTap,
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 11, vertical: 6),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              StatusDot(kind: light, size: 7),
              const SizedBox(width: 7),
              Flexible(
                child: Text(
                  label,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(
                    fontSize: 13.5,
                    fontWeight: FontWeight.w600,
                    color: c.textPrimary,
                  ),
                ),
              ),
              if (st.savedDesktops.length > 1) ...[
                const SizedBox(width: 6),
                Container(
                  padding: const EdgeInsets.symmetric(horizontal: 5, vertical: 1),
                  decoration: BoxDecoration(
                    color: c.bgElevated,
                    borderRadius: BorderRadius.circular(99),
                  ),
                  child: Text(
                    '${st.savedDesktops.length}',
                    style: TextStyle(
                      fontSize: 11,
                      fontWeight: FontWeight.w600,
                      color: c.textSecondary,
                    ),
                  ),
                ),
              ],
              const SizedBox(width: 3),
              Icon(
                Icons.keyboard_arrow_down_rounded,
                size: 16,
                color: c.textMuted,
              ),
            ],
          ),
        ),
      ),
    );
  }
}

/// 底部已配对桌面端切换抽屉（支持多中转服务器与多台电脑）。
Future<void> showDesktopSwitcherSheet({
  required BuildContext context,
  required AppController controller,
  required VoidCallback onAddByQr,
  required VoidCallback onAddByLink,
}) {
  return showModalBottomSheet<void>(
    context: context,
    isScrollControlled: true,
    builder: (ctx) => _DesktopSwitcherSheet(
      controller: controller,
      onAddByQr: onAddByQr,
      onAddByLink: onAddByLink,
    ),
  );
}

class _DesktopSwitcherSheet extends StatelessWidget {
  const _DesktopSwitcherSheet({
    required this.controller,
    required this.onAddByQr,
    required this.onAddByLink,
  });

  final AppController controller;
  final VoidCallback onAddByQr;
  final VoidCallback onAddByLink;

  Future<void> _confirmRemove(
    BuildContext context,
    UiSavedDesktop desktop,
  ) async {
    final s = controller.strings;
    final ok = await showDialog<bool>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: Text(s.removeDesktopConfirmTitle),
        content: Text(s.removeDesktopConfirmBody),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(ctx).pop(false),
            child: Text(s.cancel),
          ),
          FilledButton(
            style: FilledButton.styleFrom(
              backgroundColor: ctx.appColors.error,
            ),
            onPressed: () => Navigator.of(ctx).pop(true),
            child: Text(s.removeDesktop),
          ),
        ],
      ),
    );
    if (ok != true) return;
    HapticFeedback.lightImpact();
    controller.removeDesktop(desktop.key);
    if (controller.state.savedDesktops.length <= 1 && context.mounted) {
      Navigator.of(context).pop();
    }
  }

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: controller,
      builder: (context, _) {
        final s = controller.strings;
        final c = context.appColors;
        final st = controller.state;

        return SafeArea(
          top: false,
          child: ConstrainedBox(
            constraints: BoxConstraints(
              maxHeight: MediaQuery.of(context).size.height * 0.78,
            ),
            child: Padding(
              padding: const EdgeInsets.fromLTRB(20, 4, 20, 20),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  Row(
                    children: [
                      Text(
                        s.desktopsTitle,
                        style: TextStyle(
                          fontSize: 18,
                          fontWeight: FontWeight.w600,
                          color: c.textPrimary,
                        ),
                      ),
                      const Spacer(),
                      IconButton(
                        onPressed: () => Navigator.of(context).pop(),
                        icon: Icon(Icons.close_rounded, color: c.textSecondary),
                      ),
                    ],
                  ),
                  const SizedBox(height: 8),
                  if (st.savedDesktops.isEmpty)
                    Padding(
                      padding: const EdgeInsets.symmetric(vertical: 20),
                      child: Text(
                        s.desktopsEmpty,
                        textAlign: TextAlign.center,
                        style: TextStyle(color: c.textMuted, fontSize: 14),
                      ),
                    )
                  else
                    Flexible(
                      child: ListView.separated(
                        shrinkWrap: true,
                        itemCount: st.savedDesktops.length,
                        separatorBuilder: (_, _) => const SizedBox(height: 8),
                        itemBuilder: (context, index) {
                          final desktop = st.savedDesktops[index];
                          final active = desktop.key == st.currentDesktopKey;
                          final label = formatDesktopLabel(
                            desktopId: desktop.desktopId,
                            desktopName: desktop.desktopName,
                            defaultLabel: s.defaultDesktopName,
                          );
                          final shortId = desktop.desktopId == 'default'
                              ? 'default'
                              : (desktop.desktopId.length > 8
                                  ? desktop.desktopId.substring(0, 8)
                                  : desktop.desktopId);

                          return Material(
                            color: active ? c.accentSoft : c.bgBase,
                            shape: RoundedRectangleBorder(
                              borderRadius: BorderRadius.circular(14),
                              side: BorderSide(
                                color: active ? c.accent : c.borderSubtle,
                                width: active ? 1.2 : 0.9,
                              ),
                            ),
                            clipBehavior: Clip.antiAlias,
                            child: InkWell(
                              onTap: () {
                                HapticFeedback.selectionClick();
                                controller.switchDesktop(desktop.key);
                                Navigator.of(context).pop();
                              },
                              child: Padding(
                                padding: const EdgeInsets.fromLTRB(14, 12, 6, 12),
                                child: Row(
                                  children: [
                                    Icon(
                                      active
                                          ? Icons.check_circle_rounded
                                          : Icons.computer_rounded,
                                      size: 20,
                                      color: active ? c.accent : c.textMuted,
                                    ),
                                    const SizedBox(width: 12),
                                    Expanded(
                                      child: Column(
                                        crossAxisAlignment:
                                            CrossAxisAlignment.start,
                                        children: [
                                          Text(
                                            label,
                                            maxLines: 1,
                                            overflow: TextOverflow.ellipsis,
                                            style: TextStyle(
                                              fontSize: 15,
                                              fontWeight: FontWeight.w600,
                                              color: c.textPrimary,
                                            ),
                                          ),
                                          const SizedBox(height: 2),
                                          Text(
                                            '${desktop.relayDisplayUrl} · $shortId',
                                            maxLines: 1,
                                            overflow: TextOverflow.ellipsis,
                                            style: TextStyle(
                                              fontSize: 12,
                                              color: c.textMuted,
                                            ),
                                          ),
                                        ],
                                      ),
                                    ),
                                    IconButton(
                                      tooltip: s.removeDesktop,
                                      onPressed: () =>
                                          _confirmRemove(context, desktop),
                                      icon: Icon(
                                        Icons.delete_outline_rounded,
                                        size: 20,
                                        color: c.textMuted,
                                      ),
                                    ),
                                  ],
                                ),
                              ),
                            ),
                          );
                        },
                      ),
                    ),
                  const SizedBox(height: 14),
                  Row(
                    children: [
                      Expanded(
                        child: FilledButton.icon(
                          onPressed: () {
                            Navigator.of(context).pop();
                            onAddByQr();
                          },
                          icon: const Icon(Icons.qr_code_scanner_rounded, size: 18),
                          label: Text(s.scanQrAction),
                        ),
                      ),
                      const SizedBox(width: 10),
                      OutlinedButton.icon(
                        onPressed: () {
                          Navigator.of(context).pop();
                          onAddByLink();
                        },
                        icon: const Icon(Icons.link_rounded, size: 18),
                        label: Text(s.pasteLinkAction),
                      ),
                    ],
                  ),
                  const SizedBox(height: 10),
                  Text(
                    s.desktopsHint,
                    style: TextStyle(
                      fontSize: 12,
                      color: c.textMuted,
                      height: 1.45,
                    ),
                  ),
                ],
              ),
            ),
          ),
        );
      },
    );
  }
}
