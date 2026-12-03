import 'package:material_ui/material_ui.dart';

import '../../i18n/app_strings.dart';
import '../../services/app_updater.dart';
import '../../state/app_controller.dart';
import '../../theme/app_theme.dart';
import 'update_sheet.dart';

Future<void> showPreferencesSheet({
  required BuildContext context,
  required AppController controller,
}) {
  return showModalBottomSheet<void>(
    context: context,
    isScrollControlled: true,
    builder: (ctx) => _PreferencesSheet(controller: controller),
  );
}

class _PreferencesSheet extends StatefulWidget {
  const _PreferencesSheet({required this.controller});

  final AppController controller;

  @override
  State<_PreferencesSheet> createState() => _PreferencesSheetState();
}

class _PreferencesSheetState extends State<_PreferencesSheet> {
  late final TextEditingController _mirrorCtrl;
  bool _mirrorExpanded = false;
  String? _mirrorFeedback;
  bool _mirrorIsError = false;

  @override
  void initState() {
    super.initState();
    final initial = widget.controller.updateDownloadMirror ?? '';
    _mirrorCtrl = TextEditingController(text: initial);
    _mirrorExpanded = initial.isNotEmpty;
  }

  @override
  void dispose() {
    _mirrorCtrl.dispose();
    super.dispose();
  }

  Future<void> _saveMirror() async {
    final s = widget.controller.strings;
    final raw = _mirrorCtrl.text.trim();
    final ok = await widget.controller.setUpdateDownloadMirror(raw);
    if (!mounted) return;
    setState(() {
      if (!ok) {
        _mirrorIsError = true;
        _mirrorFeedback = s.updateMirrorInvalid;
      } else {
        _mirrorIsError = false;
        _mirrorFeedback =
            raw.isEmpty ? s.updateMirrorCleared : s.updateMirrorSaved;
      }
    });
  }

  Future<void> _resetMirror() async {
    _mirrorCtrl.clear();
    await _saveMirror();
  }

  @override
  Widget build(BuildContext context) {
    final controller = widget.controller;
    return ListenableBuilder(
      listenable: controller,
      builder: (context, _) {
        final s = controller.strings;
        final c = context.appColors;
        final stage = controller.updateStage;
        final bottomInset = MediaQuery.of(context).viewInsets.bottom;
        final primaryAbi = controller.appInfo.supportedAbis.isNotEmpty
            ? controller.appInfo.supportedAbis.first
            : null;

        return SafeArea(
          top: false,
          child: SingleChildScrollView(
            padding: EdgeInsets.fromLTRB(20, 4, 20, 24 + bottomInset),
            child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Row(
                  children: [
                    Text(
                      s.settingsTitle,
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
                const SizedBox(height: 16),
                Text(
                  s.languageLabel,
                  style: TextStyle(
                    fontSize: 13,
                    fontWeight: FontWeight.w500,
                    color: c.textSecondary,
                  ),
                ),
                const SizedBox(height: 8),
                SegmentedButton<AppLang>(
                  showSelectedIcon: false,
                  segments: const [
                    ButtonSegment(value: AppLang.zh, label: Text('中文')),
                    ButtonSegment(value: AppLang.en, label: Text('English')),
                  ],
                  selected: {controller.lang},
                  onSelectionChanged: (set) {
                    if (set.isNotEmpty) controller.setLang(set.first);
                  },
                ),
                const SizedBox(height: 20),
                Text(
                  s.themeLabel,
                  style: TextStyle(
                    fontSize: 13,
                    fontWeight: FontWeight.w500,
                    color: c.textSecondary,
                  ),
                ),
                const SizedBox(height: 8),
                SegmentedButton<ThemeMode>(
                  showSelectedIcon: false,
                  segments: [
                    ButtonSegment(
                      value: ThemeMode.dark,
                      label: Text(s.themeDark),
                    ),
                    ButtonSegment(
                      value: ThemeMode.light,
                      label: Text(s.themeLight),
                    ),
                    ButtonSegment(
                      value: ThemeMode.system,
                      label: Text(s.themeSystem),
                    ),
                  ],
                  selected: {controller.themeMode},
                  onSelectionChanged: (set) {
                    if (set.isNotEmpty) controller.setThemeMode(set.first);
                  },
                ),
                if (controller.supportsSystemNotifications) ...[
                  const SizedBox(height: 22),
                  Divider(height: 1, color: c.borderSubtle),
                  const SizedBox(height: 16),
                  _NotificationSection(controller: controller),
                ],
                const SizedBox(height: 22),
                Divider(height: 1, color: c.borderSubtle),
                const SizedBox(height: 16),
                Text(
                  s.aboutSectionTitle,
                  style: TextStyle(
                    fontSize: 13,
                    fontWeight: FontWeight.w600,
                    color: c.textSecondary,
                  ),
                ),
                const SizedBox(height: 10),
                Container(
                  padding: const EdgeInsets.all(12),
                  decoration: BoxDecoration(
                    color: c.bgBase,
                    borderRadius: BorderRadius.circular(12),
                    border: Border.all(color: c.borderSubtle, width: 0.8),
                  ),
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: [
                      Row(
                        children: [
                          Expanded(
                            child: Column(
                              crossAxisAlignment: CrossAxisAlignment.start,
                              children: [
                                Text(
                                  '${s.currentVersionLabel}: ${controller.appVersionLabel}',
                                  style: TextStyle(
                                    fontSize: 13.8,
                                    fontWeight: FontWeight.w600,
                                    color: c.textPrimary,
                                  ),
                                ),
                                if (primaryAbi != null) ...[
                                  const SizedBox(height: 2),
                                  Text(
                                    primaryAbi,
                                    style: TextStyle(
                                      fontSize: 11.5,
                                      color: c.textMuted,
                                    ),
                                  ),
                                ],
                              ],
                            ),
                          ),
                          const SizedBox(width: 8),
                          _buildUpdateActionButton(context, stage, s, c),
                        ],
                      ),
                      _buildUpdateStatusRow(context, stage, s, c),
                    ],
                  ),
                ),
                const SizedBox(height: 8),
                SwitchListTile(
                  contentPadding: EdgeInsets.zero,
                  title: Text(
                    s.includePrereleaseLabel,
                    style: TextStyle(
                      fontSize: 14,
                      fontWeight: FontWeight.w500,
                      color: c.textPrimary,
                    ),
                  ),
                  subtitle: Text(
                    s.includePrereleaseHint,
                    style: TextStyle(fontSize: 12, color: c.textMuted),
                  ),
                  value: controller.includePrerelease,
                  onChanged: (v) => controller.setIncludePrerelease(v),
                ),
                InkWell(
                  borderRadius: BorderRadius.circular(8),
                  onTap: () =>
                      setState(() => _mirrorExpanded = !_mirrorExpanded),
                  child: Padding(
                    padding: const EdgeInsets.symmetric(vertical: 8),
                    child: Row(
                      children: [
                        Icon(
                          _mirrorExpanded
                              ? Icons.keyboard_arrow_down_rounded
                              : Icons.chevron_right_rounded,
                          size: 18,
                          color: c.textSecondary,
                        ),
                        const SizedBox(width: 4),
                        Expanded(
                          child: Text(
                            s.updateMirrorLabel,
                            style: TextStyle(
                              fontSize: 13.5,
                              fontWeight: FontWeight.w500,
                              color: c.textSecondary,
                            ),
                          ),
                        ),
                        if (controller.updateDownloadMirror != null)
                          Container(
                            padding: const EdgeInsets.symmetric(
                              horizontal: 6,
                              vertical: 2,
                            ),
                            decoration: BoxDecoration(
                              color: c.accentSoft,
                              borderRadius: BorderRadius.circular(99),
                            ),
                            child: Text(
                              'Custom',
                              style: TextStyle(
                                fontSize: 11,
                                fontWeight: FontWeight.w600,
                                color: c.accent,
                              ),
                            ),
                          ),
                      ],
                    ),
                  ),
                ),
                if (_mirrorExpanded) ...[
                  Text(
                    s.updateMirrorHint,
                    style: TextStyle(
                      fontSize: 11.8,
                      height: 1.45,
                      color: c.textMuted,
                    ),
                  ),
                  const SizedBox(height: 8),
                  TextField(
                    controller: _mirrorCtrl,
                    keyboardType: TextInputType.url,
                    autocorrect: false,
                    style: TextStyle(fontSize: 13, color: c.textPrimary),
                    decoration: InputDecoration(
                      hintText: s.updateMirrorPlaceholder,
                      isDense: true,
                    ),
                    onSubmitted: (_) => _saveMirror(),
                  ),
                  if (_mirrorFeedback != null) ...[
                    const SizedBox(height: 6),
                    Text(
                      _mirrorFeedback!,
                      style: TextStyle(
                        fontSize: 12,
                        color: _mirrorIsError ? c.error : c.success,
                      ),
                    ),
                  ],
                  const SizedBox(height: 8),
                  Row(
                    mainAxisAlignment: MainAxisAlignment.end,
                    children: [
                      TextButton(
                        onPressed: _resetMirror,
                        child: Text(s.resetDefault),
                      ),
                      const SizedBox(width: 8),
                      FilledButton.tonal(
                        onPressed: _saveMirror,
                        child: Text(s.saveAction),
                      ),
                    ],
                  ),
                ],
              ],
            ),
          ),
        );
      },
    );
  }

  Widget _buildUpdateActionButton(
    BuildContext context,
    UpdateStage stage,
    AppStrings s,
    AppColors c,
  ) {
    final controller = widget.controller;
    switch (stage) {
      case UpdateStageChecking():
        return FilledButton.tonal(
          onPressed: null,
          child: SizedBox(
            width: 16,
            height: 16,
            child: CircularProgressIndicator(strokeWidth: 2, color: c.accent),
          ),
        );
      case UpdateStageReady(:final needsInstallPermission):
        return FilledButton(
          onPressed: () => controller.installReadyUpdate(),
          style: FilledButton.styleFrom(
            backgroundColor: c.success,
            foregroundColor: Colors.white,
          ),
          child: Text(
            needsInstallPermission
                ? s.updateGrantInstallPerm
                : s.updateRestartAndInstall,
          ),
        );
      case UpdateStageAvailable() ||
          UpdateStageFetchingChecksum() ||
          UpdateStageDownloading() ||
          UpdateStageVerifying():
        return FilledButton(
          onPressed: () {
            Navigator.of(context).pop();
            showAppUpdateSheet(context: context, controller: controller);
          },
          child: Text(s.viewUpdateAction),
        );
      default:
        return FilledButton.tonal(
          onPressed: () => controller.checkForUpdates(silent: false),
          child: Text(s.checkForUpdatesAction),
        );
    }
  }

  Widget _buildUpdateStatusRow(
    BuildContext context,
    UpdateStage stage,
    AppStrings s,
    AppColors c,
  ) {
    final controller = widget.controller;
    switch (stage) {
      case UpdateStageIdle():
        return const SizedBox.shrink();
      case UpdateStageChecking():
        return Padding(
          padding: const EdgeInsets.only(top: 8),
          child: Text(
            s.checkingUpdates,
            style: TextStyle(fontSize: 12.2, color: c.textSecondary),
          ),
        );
      case UpdateStageUpToDate():
        return Padding(
          padding: const EdgeInsets.only(top: 8),
          child: Row(
            children: [
              Icon(Icons.check_circle_outline_rounded,
                  size: 15, color: c.success),
              const SizedBox(width: 6),
              Text(
                s.upToDateStatus,
                style: TextStyle(fontSize: 12.2, color: c.success),
              ),
            ],
          ),
        );
      case UpdateStageAvailable(:final release):
        return Padding(
          padding: const EdgeInsets.only(top: 8),
          child: InkWell(
            onTap: () {
              Navigator.of(context).pop();
              showAppUpdateSheet(context: context, controller: controller);
            },
            child: Text(
              s.updateAvailableBanner(release.version),
              style: TextStyle(
                fontSize: 12.4,
                fontWeight: FontWeight.w600,
                color: c.accent,
              ),
            ),
          ),
        );
      case UpdateStageFetchingChecksum():
        return Padding(
          padding: const EdgeInsets.only(top: 8),
          child: Text(
            s.updateFetchingChecksum,
            style: TextStyle(fontSize: 12.2, color: c.accent),
          ),
        );
      case UpdateStageDownloading(:final percent, :final received, :final total):
        return Padding(
          padding: const EdgeInsets.only(top: 8),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Text(
                s.updateDownloadingProgress(
                  percent,
                  formatByteSize(received),
                  formatByteSize(total),
                ),
                style: TextStyle(fontSize: 12.2, color: c.accent),
              ),
              const SizedBox(height: 6),
              ClipRRect(
                borderRadius: BorderRadius.circular(99),
                child: LinearProgressIndicator(
                  value: total > 0 ? received / total : 0,
                  minHeight: 4,
                ),
              ),
            ],
          ),
        );
      case UpdateStageVerifying():
        return Padding(
          padding: const EdgeInsets.only(top: 8),
          child: Text(
            s.updateVerifying,
            style: TextStyle(fontSize: 12.2, color: c.accent),
          ),
        );
      case UpdateStageReady(:final release):
        return Padding(
          padding: const EdgeInsets.only(top: 8),
          child: InkWell(
            onTap: () {
              Navigator.of(context).pop();
              showAppUpdateSheet(context: context, controller: controller);
            },
            child: Text(
              s.updateReadyBanner(release.version),
              style: TextStyle(
                fontSize: 12.4,
                fontWeight: FontWeight.w600,
                color: c.success,
              ),
            ),
          ),
        );
      case UpdateStageFailed(:final error, :final release):
        return Padding(
          padding: const EdgeInsets.only(top: 8),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Text(
                s.updateErrorText(error),
                style: TextStyle(fontSize: 12.2, color: c.error),
              ),
              if (release != null) ...[
                const SizedBox(height: 4),
                InkWell(
                  onTap: () {
                    Navigator.of(context).pop();
                    showAppUpdateSheet(context: context, controller: controller);
                  },
                  child: Text(
                    s.updateDialogTitle(release.version),
                    style: TextStyle(
                      fontSize: 12.2,
                      fontWeight: FontWeight.w600,
                      color: c.accent,
                    ),
                  ),
                ),
              ],
            ],
          ),
        );
    }
  }
}

/// 「通知」分区：AI 任务通知总开关、权限缺失提示、后台保持连接与电池优化引导（仅 Android 显示）。
class _NotificationSection extends StatelessWidget {
  const _NotificationSection({required this.controller});

  final AppController controller;

  @override
  Widget build(BuildContext context) {
    final s = controller.strings;
    final c = context.appColors;
    final permissionMissing =
        controller.notifyEnabled && controller.notificationsGranted == false;
    final batteryRestricted = controller.keepAliveEnabled &&
        controller.batteryOptimizationIgnored == false;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Text(
          s.notificationsSectionTitle,
          style: TextStyle(
            fontSize: 13,
            fontWeight: FontWeight.w600,
            color: c.textSecondary,
          ),
        ),
        SwitchListTile(
          contentPadding: EdgeInsets.zero,
          title: Text(
            s.notifyEnabledLabel,
            style: TextStyle(
              fontSize: 14,
              fontWeight: FontWeight.w500,
              color: c.textPrimary,
            ),
          ),
          subtitle: Text(
            s.notifyEnabledHint,
            style: TextStyle(fontSize: 12, color: c.textMuted),
          ),
          value: controller.notifyEnabled,
          onChanged: (v) => controller.setNotifyEnabled(v),
        ),
        if (permissionMissing)
          _NoticeRow(
            icon: Icons.notifications_off_outlined,
            color: c.error,
            text: s.notifyPermissionMissing,
            actionLabel: s.notifyPermissionAction,
            onAction: () => controller.requestNotificationPermission(),
          ),
        SwitchListTile(
          contentPadding: EdgeInsets.zero,
          title: Text(
            s.keepAliveLabel,
            style: TextStyle(
              fontSize: 14,
              fontWeight: FontWeight.w500,
              color: c.textPrimary,
            ),
          ),
          subtitle: Text(
            s.keepAliveHint,
            style: TextStyle(fontSize: 12, color: c.textMuted),
          ),
          value: controller.keepAliveEnabled,
          onChanged: controller.notifyEnabled
              ? (v) => controller.setKeepAliveEnabled(v)
              : null,
        ),
        if (batteryRestricted)
          _NoticeRow(
            icon: Icons.battery_alert_outlined,
            color: c.accent,
            text: s.batteryOptimizationHint,
            actionLabel: s.batteryOptimizationAction,
            onAction: () => controller.requestIgnoreBatteryOptimizations(),
          ),
        const SizedBox(height: 4),
        Text(
          s.notifyRequirementHint,
          style: TextStyle(fontSize: 11.5, height: 1.45, color: c.textMuted),
        ),
      ],
    );
  }
}

class _NoticeRow extends StatelessWidget {
  const _NoticeRow({
    required this.icon,
    required this.color,
    required this.text,
    required this.actionLabel,
    required this.onAction,
  });

  final IconData icon;
  final Color color;
  final String text;
  final String actionLabel;
  final VoidCallback onAction;

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    return Padding(
      padding: const EdgeInsets.only(bottom: 6),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.center,
        children: [
          Icon(icon, size: 16, color: color),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              text,
              style: TextStyle(fontSize: 12, height: 1.4, color: c.textSecondary),
            ),
          ),
          const SizedBox(width: 8),
          TextButton(onPressed: onAction, child: Text(actionLabel)),
        ],
      ),
    );
  }
}
