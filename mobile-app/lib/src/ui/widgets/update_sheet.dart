import 'package:flutter/services.dart';
import 'package:flutter_markdown_plus/flutter_markdown_plus.dart';
import 'package:markdown/markdown.dart' as md;
import 'package:material_ui/material_ui.dart';

import '../../i18n/app_strings.dart';
import '../../services/app_updater.dart';
import '../../services/native_bridge.dart';
import '../../state/app_controller.dart';
import '../../theme/app_theme.dart';

/// 清洗来自网络的发布说明 Markdown：将图片语法退化为纯文本（与桌面端同口径，打开弹窗不发额外网络请求）。
String sanitizeReleaseNotesMarkdown(String raw) {
  final trimmed = raw.trim();
  if (trimmed.isEmpty) return '';
  return trimmed.replaceAllMapped(
    RegExp(r'!\[([^\]]*)\]\([^)]*\)'),
    (m) {
      final alt = (m.group(1) ?? '').trim();
      return alt.isEmpty ? '' : '[$alt]';
    },
  );
}

/// 首页顶部紧凑更新提示条：展示发现新版本、后台下载实时进度、校验中或就绪一键重启安装升级。
class UpdateStatusBanner extends StatelessWidget {
  const UpdateStatusBanner({
    super.key,
    required this.controller,
    required this.onOpenSheet,
  });

  final AppController controller;
  final VoidCallback onOpenSheet;

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    final s = controller.strings;
    final stage = controller.updateStage;

    final Color bg;
    final Color fg;
    final IconData icon;
    final String label;
    double? progressValue;
    Widget? trailing;

    switch (stage) {
      case UpdateStageAvailable(:final release):
        bg = c.accentSoft;
        fg = c.accent;
        icon = Icons.system_update_rounded;
        label = s.updateAvailableBanner(release.version);
        trailing = Icon(Icons.chevron_right_rounded, size: 18, color: fg);
      case UpdateStageFetchingChecksum():
        bg = c.accentSoft;
        fg = c.accent;
        icon = Icons.verified_user_outlined;
        label = s.updateFetchingChecksum;
        trailing = SizedBox(
          width: 14,
          height: 14,
          child: CircularProgressIndicator(strokeWidth: 2, color: fg),
        );
      case UpdateStageDownloading(:final percent):
        bg = c.accentSoft;
        fg = c.accent;
        icon = Icons.downloading_rounded;
        label = s.updateDownloadingBanner(percent);
        progressValue = percent / 100.0;
        trailing = Icon(Icons.chevron_right_rounded, size: 18, color: fg);
      case UpdateStageVerifying():
        bg = c.accentSoft;
        fg = c.accent;
        icon = Icons.verified_user_outlined;
        label = s.updateVerifyingBanner();
        trailing = SizedBox(
          width: 14,
          height: 14,
          child: CircularProgressIndicator(strokeWidth: 2, color: fg),
        );
      case UpdateStageReady(:final release, :final needsInstallPermission):
        bg = c.success.withValues(alpha: 0.14);
        fg = c.success;
        icon = Icons.verified_rounded;
        label = s.updateReadyBanner(release.version);
        trailing = FilledButton.tonal(
          onPressed: () => controller.installReadyUpdate(),
          style: FilledButton.styleFrom(
            backgroundColor: c.success,
            foregroundColor: Colors.white,
            padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 4),
            minimumSize: const Size(0, 28),
            tapTargetSize: MaterialTapTargetSize.shrinkWrap,
            textStyle: const TextStyle(
              fontSize: 12,
              fontWeight: FontWeight.w600,
            ),
          ),
          child: Text(
            needsInstallPermission
                ? s.updateGrantInstallPerm
                : s.updateRestartAndInstall,
          ),
        );
      default:
        return const SizedBox.shrink();
    }

    return Material(
      color: bg,
      child: InkWell(
        onTap: onOpenSheet,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            Padding(
              padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 8),
              child: Row(
                children: [
                  Icon(icon, size: 17, color: fg),
                  const SizedBox(width: 8),
                  Expanded(
                    child: Text(
                      label,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(
                        fontSize: 12.8,
                        fontWeight: FontWeight.w600,
                        color: fg,
                      ),
                    ),
                  ),
                  const SizedBox(width: 8),
                  trailing,
                ],
              ),
            ),
            if (progressValue != null)
              LinearProgressIndicator(
                value: progressValue,
                minHeight: 2.5,
                backgroundColor: fg.withValues(alpha: 0.16),
                valueColor: AlwaysStoppedAnimation<Color>(fg),
              ),
          ],
        ),
      ),
    );
  }
}

/// 打开应用内更新详情底部弹窗（展示发布说明、流式下载进度、SHA-256 校验状态与一键重启安装）。
Future<void> showAppUpdateSheet({
  required BuildContext context,
  required AppController controller,
}) {
  return showModalBottomSheet<void>(
    context: context,
    isScrollControlled: true,
    builder: (_) => _AppUpdateSheet(controller: controller),
  );
}

class _AppUpdateSheet extends StatelessWidget {
  const _AppUpdateSheet({required this.controller});

  final AppController controller;

  Future<void> _openUrl(BuildContext context, String? url) async {
    final trimmed = url?.trim() ?? '';
    if (trimmed.isEmpty) return;
    final ok = await NativeBridge.openExternalUrl(trimmed);
    if (!ok && context.mounted) {
      await Clipboard.setData(ClipboardData(text: trimmed));
      if (!context.mounted) return;
      ScaffoldMessenger.of(context)
        ..hideCurrentSnackBar()
        ..showSnackBar(
          SnackBar(content: Text(controller.strings.openLinkFailedCopied)),
        );
    }
  }

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: controller,
      builder: (context, _) {
        final s = controller.strings;
        final c = context.appColors;
        final stage = controller.updateStage;
        final release = controller.latestUpdateRelease;
        final maxH = MediaQuery.of(context).size.height * 0.84;

        if (release == null) {
          return SafeArea(
            top: false,
            child: Padding(
              padding: const EdgeInsets.fromLTRB(20, 8, 20, 24),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  Row(
                    children: [
                      Text(
                        s.aboutSectionTitle,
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
                  if (stage is UpdateStageFailed)
                    _StatusCard(
                      color: c.error,
                      icon: Icons.error_outline_rounded,
                      text: s.updateErrorText(stage.error),
                    )
                  else
                    Text(
                      s.upToDateStatus,
                      style: TextStyle(fontSize: 14, color: c.textSecondary),
                    ),
                  const SizedBox(height: 16),
                  FilledButton(
                    onPressed: stage is UpdateStageChecking
                        ? null
                        : () => controller.checkForUpdates(silent: false),
                    child: Text(
                      stage is UpdateStageChecking
                          ? s.checkingUpdates
                          : s.checkForUpdatesAction,
                    ),
                  ),
                ],
              ),
            ),
          );
        }

        final notes = sanitizeReleaseNotesMarkdown(release.body);
        final publishedDate = formatReleaseDate(release.publishedAt);

        return SafeArea(
          top: false,
          child: ConstrainedBox(
            constraints: BoxConstraints(maxHeight: maxH),
            child: Padding(
              padding: const EdgeInsets.fromLTRB(20, 4, 20, 20),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  Row(
                    children: [
                      Icon(
                        Icons.system_update_rounded,
                        size: 22,
                        color: c.accent,
                      ),
                      const SizedBox(width: 8),
                      Expanded(
                        child: Text(
                          s.updateDialogTitle(release.version),
                          style: TextStyle(
                            fontSize: 18,
                            fontWeight: FontWeight.w700,
                            color: c.textPrimary,
                          ),
                        ),
                      ),
                      IconButton(
                        onPressed: () => Navigator.of(context).pop(),
                        icon: Icon(Icons.close_rounded, color: c.textSecondary),
                      ),
                    ],
                  ),
                  Wrap(
                    spacing: 8,
                    runSpacing: 4,
                    crossAxisAlignment: WrapCrossAlignment.center,
                    children: [
                      Container(
                        padding: const EdgeInsets.symmetric(
                          horizontal: 8,
                          vertical: 2,
                        ),
                        decoration: BoxDecoration(
                          color: c.bgElevated,
                          borderRadius: BorderRadius.circular(99),
                          border: Border.all(color: c.borderSubtle, width: 0.8),
                        ),
                        child: Text(
                          'v${controller.appInfo.versionName} → v${release.version}',
                          style: TextStyle(
                            fontSize: 12,
                            fontWeight: FontWeight.w600,
                            color: c.textSecondary,
                          ),
                        ),
                      ),
                      if (publishedDate.isNotEmpty)
                        Text(
                          s.updatePublishedAt(publishedDate),
                          style: TextStyle(fontSize: 12, color: c.textMuted),
                        ),
                    ],
                  ),
                  const SizedBox(height: 12),
                  Flexible(
                    child: Container(
                      width: double.infinity,
                      padding: const EdgeInsets.all(12),
                      decoration: BoxDecoration(
                        color: c.bgBase,
                        borderRadius: BorderRadius.circular(12),
                        border: Border.all(color: c.borderSubtle, width: 0.8),
                      ),
                      child: SingleChildScrollView(
                        child: notes.isEmpty
                            ? Text(
                                s.updateNoNotes,
                                style: TextStyle(
                                  fontSize: 13.5,
                                  color: c.textMuted,
                                ),
                              )
                            : MarkdownBody(
                                data: notes,
                                selectable: false,
                                extensionSet: md.ExtensionSet.gitHubFlavored,
                                onTapLink: (_, href, _) =>
                                    _openUrl(context, href),
                                styleSheet: MarkdownStyleSheet(
                                  p: TextStyle(
                                    fontSize: 13.8,
                                    height: 1.55,
                                    color: c.textPrimary,
                                  ),
                                  a: TextStyle(
                                    color: c.accent,
                                    decoration: TextDecoration.underline,
                                  ),
                                  h1: TextStyle(
                                    fontSize: 16.5,
                                    fontWeight: FontWeight.w700,
                                    color: c.textPrimary,
                                  ),
                                  h2: TextStyle(
                                    fontSize: 15.5,
                                    fontWeight: FontWeight.w700,
                                    color: c.textPrimary,
                                  ),
                                  h3: TextStyle(
                                    fontSize: 14.5,
                                    fontWeight: FontWeight.w600,
                                    color: c.textPrimary,
                                  ),
                                  listBullet: TextStyle(
                                    fontSize: 13.8,
                                    color: c.textSecondary,
                                  ),
                                  code: TextStyle(
                                    fontFamily: 'monospace',
                                    fontSize: 12.5,
                                    color: c.accent,
                                    backgroundColor: c.bgElevated,
                                  ),
                                ),
                              ),
                      ),
                    ),
                  ),
                  const SizedBox(height: 14),
                  _buildStageSection(context, stage, release, s, c),
                ],
              ),
            ),
          ),
        );
      },
    );
  }

  Widget _buildStageSection(
    BuildContext context,
    UpdateStage stage,
    MobileReleaseInfo release,
    AppStrings s,
    AppColors c,
  ) {
    switch (stage) {
      case UpdateStageAvailable(:final matchedAsset):
        if (controller.appInfo.canInstallApk && matchedAsset != null) {
          return Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              FilledButton.icon(
                onPressed: () => controller.startUpdateDownload(),
                icon: const Icon(Icons.download_rounded, size: 19),
                label: Text(
                  s.updateDownloadWithSize(formatByteSize(matchedAsset.size)),
                ),
              ),
              const SizedBox(height: 8),
              Row(
                children: [
                  Expanded(
                    child: OutlinedButton(
                      onPressed: () async {
                        await controller.ignoreUpdateVersion(release.version);
                        if (context.mounted) Navigator.of(context).pop();
                      },
                      child: Text(s.updateIgnoreVersion),
                    ),
                  ),
                  const SizedBox(width: 8),
                  Expanded(
                    child: OutlinedButton(
                      onPressed: () => _openUrl(context, release.htmlUrl),
                      child: Text(s.updateOpenInBrowser),
                    ),
                  ),
                ],
              ),
            ],
          );
        }
        // iOS 或该 Release 缺少适配本机 ABI 的 APK：展示原因 + 外链下载
        return Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            _StatusCard(
              color: c.textSecondary,
              icon: Icons.info_outline_rounded,
              text: controller.appInfo.isIos
                  ? s.updateIosDownloadHint
                  : s.updateNoMatchingApkHint,
            ),
            const SizedBox(height: 10),
            FilledButton.icon(
              onPressed: () => _openUrl(context, release.htmlUrl),
              icon: const Icon(Icons.open_in_new_rounded, size: 18),
              label: Text(s.updateOpenInBrowser),
            ),
            const SizedBox(height: 8),
            Row(
              children: [
                Expanded(
                  child: OutlinedButton(
                    onPressed: () async {
                      await controller.ignoreUpdateVersion(release.version);
                      if (context.mounted) Navigator.of(context).pop();
                    },
                    child: Text(s.updateIgnoreVersion),
                  ),
                ),
                const SizedBox(width: 8),
                Expanded(
                  child: OutlinedButton(
                    onPressed: () => Navigator.of(context).pop(),
                    child: Text(s.updateLater),
                  ),
                ),
              ],
            ),
          ],
        );

      case UpdateStageFetchingChecksum():
        return _buildProgressActions(
          context,
          s: s,
          c: c,
          label: s.updateFetchingChecksum,
          progress: null,
        );

      case UpdateStageDownloading(:final received, :final total, :final percent):
        return _buildProgressActions(
          context,
          s: s,
          c: c,
          label: s.updateDownloadingProgress(
            percent,
            formatByteSize(received),
            formatByteSize(total),
          ),
          progress: total > 0 ? received / total : 0,
        );

      case UpdateStageVerifying():
        return _buildProgressActions(
          context,
          s: s,
          c: c,
          label: s.updateVerifying,
          progress: null,
        );

      case UpdateStageReady(:final needsInstallPermission):
        return Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            _StatusCard(
              color: c.success,
              icon: Icons.verified_rounded,
              text: needsInstallPermission
                  ? s.updateReadyNeedPermHint
                  : s.updateReadyHint,
            ),
            const SizedBox(height: 10),
            FilledButton.icon(
              onPressed: () => controller.installReadyUpdate(),
              style: FilledButton.styleFrom(
                backgroundColor: c.success,
                foregroundColor: Colors.white,
              ),
              icon: Icon(
                needsInstallPermission
                    ? Icons.security_rounded
                    : Icons.restart_alt_rounded,
                size: 20,
              ),
              label: Text(
                needsInstallPermission
                    ? s.updateGrantInstallPerm
                    : s.updateRestartAndInstall,
              ),
            ),
            const SizedBox(height: 8),
            Row(
              children: [
                Expanded(
                  child: OutlinedButton(
                    onPressed: () => Navigator.of(context).pop(),
                    child: Text(s.updateLater),
                  ),
                ),
                const SizedBox(width: 8),
                Expanded(
                  child: OutlinedButton(
                    onPressed: () =>
                        controller.startUpdateDownload(forceRedownload: true),
                    child: Text(s.updateRedownload),
                  ),
                ),
              ],
            ),
          ],
        );

      case UpdateStageFailed(:final error, :final asset):
        return Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            _StatusCard(
              color: c.error,
              icon: Icons.error_outline_rounded,
              text: s.updateErrorText(error),
              footnote: s.updateCheckMirrorTip,
            ),
            const SizedBox(height: 10),
            FilledButton.icon(
              onPressed: () {
                if (asset != null && controller.appInfo.canInstallApk) {
                  controller.startUpdateDownload();
                } else {
                  controller.checkForUpdates(silent: false);
                }
              },
              icon: const Icon(Icons.refresh_rounded, size: 18),
              label: Text(
                asset != null && controller.appInfo.canInstallApk
                    ? s.updateRetryDownload
                    : s.checkForUpdatesAction,
              ),
            ),
            const SizedBox(height: 8),
            Row(
              children: [
                Expanded(
                  child: OutlinedButton(
                    onPressed: () => _openUrl(context, release.htmlUrl),
                    child: Text(s.updateOpenInBrowser),
                  ),
                ),
                const SizedBox(width: 8),
                Expanded(
                  child: OutlinedButton(
                    onPressed: () => Navigator.of(context).pop(),
                    child: Text(s.updateLater),
                  ),
                ),
              ],
            ),
          ],
        );

      default:
        return const SizedBox.shrink();
    }
  }

  Widget _buildProgressActions(
    BuildContext context, {
    required AppStrings s,
    required AppColors c,
    required String label,
    required double? progress,
  }) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Container(
          padding: const EdgeInsets.all(12),
          decoration: BoxDecoration(
            color: c.bgElevated,
            borderRadius: BorderRadius.circular(12),
            border: Border.all(color: c.borderSubtle, width: 0.8),
          ),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Text(
                label,
                style: TextStyle(
                  fontSize: 13,
                  fontWeight: FontWeight.w600,
                  color: c.textPrimary,
                ),
              ),
              const SizedBox(height: 10),
              ClipRRect(
                borderRadius: BorderRadius.circular(99),
                child: LinearProgressIndicator(
                  value: progress,
                  minHeight: 6,
                  backgroundColor: c.borderSubtle,
                  valueColor: AlwaysStoppedAnimation<Color>(c.accent),
                ),
              ),
            ],
          ),
        ),
        const SizedBox(height: 10),
        Row(
          children: [
            Expanded(
              child: OutlinedButton(
                onPressed: controller.cancelUpdateDownload,
                child: Text(s.updateCancelDownload),
              ),
            ),
            const SizedBox(width: 8),
            Expanded(
              child: FilledButton.tonal(
                onPressed: () => Navigator.of(context).pop(),
                child: Text(s.updateHideInBackground),
              ),
            ),
          ],
        ),
      ],
    );
  }
}

class _StatusCard extends StatelessWidget {
  const _StatusCard({
    required this.color,
    required this.icon,
    required this.text,
    this.footnote,
  });

  final Color color;
  final IconData icon;
  final String text;
  final String? footnote;

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    return Container(
      padding: const EdgeInsets.all(12),
      decoration: BoxDecoration(
        color: color.withValues(alpha: 0.11),
        borderRadius: BorderRadius.circular(12),
        border: Border.all(color: color.withValues(alpha: 0.35), width: 0.9),
      ),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Icon(icon, size: 18, color: color),
          const SizedBox(width: 8),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(
                  text,
                  style: TextStyle(
                    fontSize: 12.8,
                    height: 1.45,
                    color: c.textPrimary,
                  ),
                ),
                if (footnote != null) ...[
                  const SizedBox(height: 4),
                  Text(
                    footnote!,
                    style: TextStyle(
                      fontSize: 11.8,
                      color: c.textMuted,
                    ),
                  ),
                ],
              ],
            ),
          ),
        ],
      ),
    );
  }
}
