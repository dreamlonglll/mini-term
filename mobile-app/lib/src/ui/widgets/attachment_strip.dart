import 'dart:io';

import 'package:file_selector/file_selector.dart';
import 'package:flutter/services.dart';
import 'package:image_picker/image_picker.dart';
import 'package:material_ui/material_ui.dart';

import '../../i18n/app_strings.dart';
import '../../rust/api/types.dart';
import '../../services/native_bridge.dart';
import '../../state/app_controller.dart';
import '../../theme/app_theme.dart';
import '../../utils/input_assist.dart';

Directory _uploadTempDir() => Directory(
      '${Directory.systemTemp.path}${Platform.pathSeparator}mt_uploads',
    );

/// 应用启动时清理上次遗留的 SAF 拷贝与图片压缩临时文件，避免缓存目录无限增长。
Future<void> cleanupStaleUploadTempFiles() async {
  try {
    final dir = _uploadTempDir();
    if (!await dir.exists()) return;
    await for (final entity in dir.list(followLinks: false)) {
      try {
        await entity.delete(recursive: true);
      } catch (_) {}
    }
  } catch (_) {}
}

/// 仅当路径严格位于本应用托管的 `mt_uploads` 临时目录内时删除该副本（绝不误删用户原文件）。
Future<void> deleteManagedUploadTempFile(String localPath) async {
  if (localPath.isEmpty) return;
  try {
    final dirPath = _uploadTempDir().absolute.path;
    final prefix = dirPath.endsWith(Platform.pathSeparator)
        ? dirPath
        : '$dirPath${Platform.pathSeparator}';
    final target = File(localPath).absolute;
    if (!target.path.startsWith(prefix)) return;
    if (await target.exists()) {
      await target.delete();
    }
  } catch (_) {}
}

/// 把系统选择器（`image_picker` 拍照 / 相册）落在应用临时目录里的副本挪进托管的
/// `mt_uploads`，让 [deleteManagedUploadTempFile] / [cleanupStaleUploadTempFiles] 覆盖到它，
/// 不再在缓存目录里无限累积。返回之后应使用的路径。
///
/// 硬约束：只挪动解析后确实位于 [tempRoot]（默认 `Directory.systemTemp`）之下、且尚不在
/// [managedDir]（默认 `mt_uploads`）里的文件；同分区 rename，不复制、不删除。任何一步不满足
/// 或失败都原样返回 [path]，绝不移动或删除用户的原始文件，也不让添加附件失败。
Future<String> adoptPickerTempFile(
  String path, {
  Directory? tempRoot,
  Directory? managedDir,
}) async {
  if (path.isEmpty) return path;
  try {
    final source = File(path);
    if (!await source.exists()) return path;

    final root = await (tempRoot ?? Directory.systemTemp).resolveSymbolicLinks();
    final managed = managedDir ?? _uploadTempDir();
    final resolvedSource = await source.resolveSymbolicLinks();
    if (!_isStrictlyInside(resolvedSource, root)) return path;
    if (await managed.exists() &&
        _isStrictlyInside(
          resolvedSource,
          await managed.resolveSymbolicLinks(),
        )) {
      return path;
    }

    if (!await managed.exists()) {
      await managed.create(recursive: true);
    }
    final rawName = source.uri.pathSegments.isNotEmpty
        ? source.uri.pathSegments.last
        : 'picked';
    final safeName = rawName.replaceAll(RegExp(r'[^A-Za-z0-9._-]'), '_');
    final stamp = DateTime.now().microsecondsSinceEpoch;
    final target =
        '${managed.path}${Platform.pathSeparator}pick_${stamp}_$safeName';
    final moved = await source.rename(target);
    return moved.path;
  } catch (_) {
    return path;
  }
}

bool _isStrictlyInside(String child, String parent) {
  final sep = Platform.pathSeparator;
  final prefix = parent.endsWith(sep) ? parent : '$parent$sep';
  if (Platform.isWindows) {
    return child.toLowerCase().startsWith(prefix.toLowerCase());
  }
  return child.startsWith(prefix);
}

/// 只有移动端的 `image_picker` 一定返回应用自己的缓存副本；桌面端实现会直接返回用户选中的
/// 原文件路径（哪怕它恰好在系统临时目录里），不能挪动。
bool get _pickerReturnsAppOwnedCopies => Platform.isAndroid || Platform.isIOS;

Future<String> _adoptIfAppOwnedCopy(String path) =>
    _pickerReturnsAppOwnedCopies ? adoptPickerTempFile(path) : Future.value(path);

/// 底部弹出附件来源选择抽屉：拍照 / 从相册选图 / 选择任意文件。
///
/// - 图片来源使用 `ImagePicker` 原生按长边 2048、JPEG 质量 85 压缩；
/// - 任意文件来源使用 Flutter 官方 `file_selector`（`openFiles`），若 Android SAF
///   返回 `content://` URI 或非常规文件路径则按 `openRead()` 字节流拷贝至应用临时目录，
///   再交给 Rust Core 256KiB 停等分块上传。
Future<void> showAttachmentSourceSheet({
  required BuildContext context,
  required AppController controller,
  required String paneId,
}) async {
  final c = context.appColors;
  final s = controller.strings;

  final source = await showModalBottomSheet<_AttachSource>(
    context: context,
    builder: (ctx) => SafeArea(
      top: false,
      child: Padding(
        padding: const EdgeInsets.fromLTRB(16, 4, 16, 16),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Padding(
              padding: const EdgeInsets.fromLTRB(4, 2, 4, 10),
              child: Text(
                s.attachAdd,
                style: TextStyle(
                  fontSize: 16.5,
                  fontWeight: FontWeight.w700,
                  color: c.textPrimary,
                ),
              ),
            ),
            _SourceTile(
              icon: Icons.photo_camera_outlined,
              label: s.attachTakePhoto,
              onTap: () => Navigator.of(ctx).pop(_AttachSource.camera),
            ),
            const SizedBox(height: 8),
            _SourceTile(
              icon: Icons.photo_library_outlined,
              label: s.attachPickPhotos,
              onTap: () => Navigator.of(ctx).pop(_AttachSource.gallery),
            ),
            const SizedBox(height: 8),
            _SourceTile(
              icon: Icons.folder_open_outlined,
              label: s.attachPickFiles,
              onTap: () => Navigator.of(ctx).pop(_AttachSource.files),
            ),
          ],
        ),
      ),
    ),
  );

  if (source == null || !context.mounted) return;

  try {
    final inputs = await controller.runExternalActivity(
      () => _pickForSource(source),
    );
    if (inputs.isNotEmpty) {
      controller.addAttachments(paneId, inputs);
    }
  } catch (e) {
    if (!context.mounted) return;
    ScaffoldMessenger.of(context)
      ..hideCurrentSnackBar()
      ..showSnackBar(
        SnackBar(
          content: Text('${s.attachFailReason('readFailed')}: $e'),
        ),
      );
  }
}

enum _AttachSource { camera, gallery, files }

Future<List<UiUploadFileInput>> _pickForSource(_AttachSource source) async {
  final picker = ImagePicker();
  switch (source) {
    case _AttachSource.camera:
      final photo = await picker.pickImage(
        source: ImageSource.camera,
        maxWidth: 2048,
        maxHeight: 2048,
        imageQuality: 85,
      );
      if (photo == null) return const [];
      return [
        UiUploadFileInput(
          localPath: await _adoptIfAppOwnedCopy(photo.path),
          name: photo.name.isNotEmpty ? photo.name : 'photo.jpg',
          mime: photo.mimeType ?? 'image/jpeg',
        ),
      ];
    case _AttachSource.gallery:
      final photos = await picker.pickMultiImage(
        maxWidth: 2048,
        maxHeight: 2048,
        imageQuality: 85,
      );
      final out = <UiUploadFileInput>[];
      for (final p in photos) {
        out.add(
          UiUploadFileInput(
            localPath: await _adoptIfAppOwnedCopy(p.path),
            name: p.name.isNotEmpty ? p.name : 'image.jpg',
            mime: p.mimeType ?? '',
          ),
        );
      }
      return out;
    case _AttachSource.files:
      final picked = await openFiles();
      if (picked.isEmpty) return const [];
      final out = <UiUploadFileInput>[];
      for (final file in picked) {
        final materialized = await _materializeXFile(file);
        if (materialized == null) continue;
        final origName = file.name.isNotEmpty ? file.name : 'file';
        final origMime = file.mimeType ?? '';
        var finalPath = materialized;
        var finalName = origName;
        var finalMime = origMime;

        // 对通过系统文件选择器选中的 JPEG/PNG/WebP 图片也执行与拍照/相册一致的按需压缩
        if (isCompressibleImageFile(origName, origMime)) {
          final tmpDir = _uploadTempDir();
          if (!await tmpDir.exists()) {
            await tmpDir.create(recursive: true);
          }
          final stamp = DateTime.now().microsecondsSinceEpoch;
          final compressedPath =
              '${tmpDir.path}${Platform.pathSeparator}cmp_$stamp.jpg';
          final compressed = await NativeBridge.compressImageFile(
            inputPath: materialized,
            outputPath: compressedPath,
          );
          if (compressed) {
            await deleteManagedUploadTempFile(materialized);
            finalPath = compressedPath;
            finalName = compressedJpegName(origName);
            finalMime = 'image/jpeg';
          }
        }

        out.add(
          UiUploadFileInput(
            localPath: finalPath,
            name: finalName,
            mime: finalMime,
          ),
        );
      }
      return out;
  }
}

/// 若 `XFile.path` 已有本地磁盘路径则直接复用；若为 Android SAF `content://` URI，
/// 按字节流拷贝至系统临时目录，避免将大文件整份读入 Dart 堆内存。
Future<String?> _materializeXFile(XFile file) async {
  final direct = file.path;
  if (direct.isNotEmpty &&
      !direct.startsWith('content://') &&
      await File(direct).exists()) {
    return direct;
  }
  final tmpDir = _uploadTempDir();
  if (!await tmpDir.exists()) {
    await tmpDir.create(recursive: true);
  }
  final rawName = file.name.isNotEmpty ? file.name : 'file';
  final safeName = rawName.replaceAll(RegExp(r'[^A-Za-z0-9._-]'), '_');
  final stamp = DateTime.now().microsecondsSinceEpoch;
  final outFile = File(
    '${tmpDir.path}${Platform.pathSeparator}${stamp}_$safeName',
  );
  final sink = outFile.openWrite();
  try {
    await for (final chunk in file.openRead()) {
      sink.add(chunk);
    }
    await sink.flush();
    return outFile.path;
  } catch (_) {
    try {
      await outFile.delete();
    } catch (_) {}
    return null;
  } finally {
    await sink.close();
  }
}

class _SourceTile extends StatelessWidget {
  const _SourceTile({
    required this.icon,
    required this.label,
    required this.onTap,
  });

  final IconData icon;
  final String label;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    return Material(
      color: c.bgBase,
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(13),
        side: BorderSide(color: c.borderSubtle, width: 0.9),
      ),
      clipBehavior: Clip.antiAlias,
      child: InkWell(
        onTap: onTap,
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 13),
          child: Row(
            children: [
              Icon(icon, size: 20, color: c.accent),
              const SizedBox(width: 12),
              Expanded(
                child: Text(
                  label,
                  style: TextStyle(
                    fontSize: 15,
                    fontWeight: FontWeight.w500,
                    color: c.textPrimary,
                  ),
                ),
              ),
              Icon(Icons.chevron_right_rounded, size: 18, color: c.textMuted),
            ],
          ),
        ),
      ),
    );
  }
}

/// 输入框上方的横向滚动附件卡片条。
class AttachmentStrip extends StatelessWidget {
  const AttachmentStrip({
    super.key,
    required this.paneId,
    required this.attachments,
    required this.locked,
    required this.strings,
    required this.onRemove,
    required this.onRetry,
  });

  final String paneId;
  final List<UiAttachment> attachments;
  final bool locked;
  final AppStrings strings;
  final void Function(String id) onRemove;
  final void Function(String id) onRetry;

  @override
  Widget build(BuildContext context) {
    if (attachments.isEmpty) return const SizedBox.shrink();
    return Container(
      width: double.infinity,
      padding: const EdgeInsets.fromLTRB(12, 6, 12, 4),
      child: SingleChildScrollView(
        scrollDirection: Axis.horizontal,
        child: Row(
          children: attachments
              .map(
                (a) => Padding(
                  padding: const EdgeInsets.only(right: 8),
                  child: _AttachmentCard(
                    attachment: a,
                    locked: locked,
                    strings: strings,
                    onRemove: () => onRemove(a.id),
                    onRetry: () => onRetry(a.id),
                  ),
                ),
              )
              .toList(growable: false),
        ),
      ),
    );
  }
}

class _AttachmentCard extends StatelessWidget {
  const _AttachmentCard({
    required this.attachment,
    required this.locked,
    required this.strings,
    required this.onRemove,
    required this.onRetry,
  });

  final UiAttachment attachment;
  final bool locked;
  final AppStrings strings;
  final VoidCallback onRemove;
  final VoidCallback onRetry;

  String _statusLabel() {
    switch (attachment.state) {
      case UiAttachmentState.queued:
        return strings.attachQueued;
      case UiAttachmentState.uploading:
        return strings.attachUploading(uploadPercent(attachment));
      case UiAttachmentState.finalizing:
        return strings.attachFinalizing;
      case UiAttachmentState.ready:
        return strings.attachReady;
      case UiAttachmentState.failed:
        return strings.attachFailed;
    }
  }

  String _failReasonText() {
    final code = switch (attachment.failReason) {
      UiAttachmentFailReason.desktopOffline => 'desktopOffline',
      UiAttachmentFailReason.paneNotFound => 'paneNotFound',
      UiAttachmentFailReason.uploadNotFound => 'uploadNotFound',
      UiAttachmentFailReason.invalidChunk => 'invalidChunk',
      UiAttachmentFailReason.remoteFailed => 'remoteFailed',
      UiAttachmentFailReason.timeout => 'timeout',
      UiAttachmentFailReason.disconnected => 'disconnected',
      UiAttachmentFailReason.readFailed => 'readFailed',
      UiAttachmentFailReason.expired => 'expired',
      UiAttachmentFailReason.writeFailed || null => 'writeFailed',
    };
    final base = strings.attachFailReason(code);
    final detail = attachment.detail?.trim() ?? '';
    return detail.isEmpty ? base : '$base ($detail)';
  }

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    final a = attachment;
    final busy = a.state == UiAttachmentState.uploading ||
        a.state == UiAttachmentState.finalizing;
    final failed = a.state == UiAttachmentState.failed;
    final ready = a.state == UiAttachmentState.ready;
    final percent = uploadPercent(a);

    final borderColor = failed
        ? c.error.withValues(alpha: 0.6)
        : ready
            ? c.success.withValues(alpha: 0.5)
            : c.borderSubtle;

    return Container(
      width: 214,
      decoration: BoxDecoration(
        color: c.bgBase,
        borderRadius: BorderRadius.circular(12),
        border: Border.all(color: borderColor, width: 0.9),
      ),
      clipBehavior: Clip.antiAlias,
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Padding(
            padding: const EdgeInsets.fromLTRB(8, 8, 6, 7),
            child: Row(
              children: [
                _Thumb(attachment: a),
                const SizedBox(width: 8),
                Expanded(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Text(
                        a.name,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(
                          fontSize: 12.5,
                          fontWeight: FontWeight.w600,
                          color: c.textPrimary,
                        ),
                      ),
                      const SizedBox(height: 2),
                      Row(
                        children: [
                          Text(
                            formatBytes(a.size),
                            style: TextStyle(fontSize: 11, color: c.textMuted),
                          ),
                          const SizedBox(width: 6),
                          Flexible(
                            child: Text(
                              _statusLabel(),
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                              style: TextStyle(
                                fontSize: 11,
                                fontWeight: FontWeight.w500,
                                color: failed
                                    ? c.error
                                    : ready
                                        ? c.success
                                        : c.accent,
                              ),
                            ),
                          ),
                        ],
                      ),
                    ],
                  ),
                ),
                InkWell(
                  borderRadius: BorderRadius.circular(6),
                  onTap: locked
                      ? null
                      : () {
                          HapticFeedback.selectionClick();
                          onRemove();
                        },
                  child: Padding(
                    padding: const EdgeInsets.all(4),
                    child: Icon(
                      Icons.close_rounded,
                      size: 16,
                      color: locked
                          ? c.textMuted.withValues(alpha: 0.4)
                          : c.textMuted,
                    ),
                  ),
                ),
              ],
            ),
          ),
          if (failed)
            Container(
              padding: const EdgeInsets.fromLTRB(8, 4, 6, 6),
              color: c.error.withValues(alpha: 0.1),
              child: Row(
                children: [
                  Expanded(
                    child: Text(
                      _failReasonText(),
                      maxLines: 2,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(fontSize: 11, color: c.error),
                    ),
                  ),
                  const SizedBox(width: 4),
                  TextButton(
                    style: TextButton.styleFrom(
                      visualDensity: VisualDensity.compact,
                      padding: const EdgeInsets.symmetric(
                        horizontal: 8,
                        vertical: 2,
                      ),
                      minimumSize: Size.zero,
                    ),
                    onPressed: locked ? null : onRetry,
                    child: Text(
                      strings.attachRetry,
                      style: const TextStyle(fontSize: 11.5),
                    ),
                  ),
                ],
              ),
            )
          else if (a.large && !ready)
            Padding(
              padding: const EdgeInsets.fromLTRB(8, 0, 8, 6),
              child: Text(
                strings.attachLargeWarn(formatBytes(a.size)),
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: TextStyle(fontSize: 10.5, color: c.attention),
              ),
            ),
          if (busy)
            LinearProgressIndicator(
              value: a.state == UiAttachmentState.finalizing
                  ? null
                  : percent / 100.0,
              minHeight: 2.5,
              backgroundColor: c.borderSubtle,
              color: c.accent,
            ),
        ],
      ),
    );
  }
}

class _Thumb extends StatelessWidget {
  const _Thumb({required this.attachment});

  final UiAttachment attachment;

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    Widget badge() => Container(
          width: 36,
          height: 36,
          decoration: BoxDecoration(
            color: c.bgElevated,
            borderRadius: BorderRadius.circular(8),
          ),
          alignment: Alignment.center,
          child: Text(
            extensionBadge(attachment.name),
            style: TextStyle(
              fontFamily: 'monospace',
              fontSize: 10,
              fontWeight: FontWeight.w700,
              color: c.textSecondary,
            ),
          ),
        );

    if (!attachment.isImage || attachment.localPath.isEmpty) {
      return badge();
    }
    return ClipRRect(
      borderRadius: BorderRadius.circular(8),
      child: Image.file(
        File(attachment.localPath),
        width: 36,
        height: 36,
        fit: BoxFit.cover,
        cacheWidth: 96,
        errorBuilder: (_, _, _) => badge(),
      ),
    );
  }
}
