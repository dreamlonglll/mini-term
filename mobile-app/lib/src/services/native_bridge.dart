import 'package:flutter/services.dart';

/// 轻量原生通道（Android `MainActivity` / iOS `AppDelegate`）：
/// - `openExternalUrl`：安全唤起系统浏览器或邮件客户端打开外链；
/// - `compressImageFile`：调用系统硬件编解码按长边 2048、JPEG 质量 85 压缩大图并垫白透明区。
class NativeBridge {
  NativeBridge._();

  static const MethodChannel _channel =
      MethodChannel('com.miniterm.mini_term_mobile/native');

  /// 允许唤起外部应用的 URL 协议白名单。
  static bool isAllowedExternalUrl(String raw) {
    final uri = Uri.tryParse(raw.trim());
    if (uri == null || !uri.hasScheme) return false;
    final scheme = uri.scheme.toLowerCase();
    return scheme == 'http' || scheme == 'https' || scheme == 'mailto';
  }

  /// 调用系统原生意图打开外链；不支持的协议或测试环境返回 `false`。
  static Future<bool> openExternalUrl(String rawUrl) async {
    final trimmed = rawUrl.trim();
    if (!isAllowedExternalUrl(trimmed)) return false;
    try {
      final ok = await _channel.invokeMethod<bool>(
        'openUrl',
        {'url': trimmed},
      );
      return ok == true;
    } on MissingPluginException {
      return false;
    } on PlatformException {
      return false;
    }
  }

  /// 对 `jpeg` / `png` / `webp` 图片按需压缩为 JPEG（长边 > 2048 或体积 > 2 MiB 时触发，
  /// 结果不比原文件小则放弃）；任何异常静默返回 `false`，由调用方回退原文件。
  static Future<bool> compressImageFile({
    required String inputPath,
    required String outputPath,
    int maxLongEdge = 2048,
    int quality = 85,
  }) async {
    try {
      final ok = await _channel.invokeMethod<bool>(
        'compressImage',
        {
          'inputPath': inputPath,
          'outputPath': outputPath,
          'maxLongEdge': maxLongEdge,
          'quality': quality,
        },
      );
      return ok == true;
    } on MissingPluginException {
      return false;
    } on PlatformException {
      return false;
    }
  }
}
