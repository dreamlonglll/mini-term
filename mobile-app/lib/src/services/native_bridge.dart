import 'dart:async';

import 'package:flutter/services.dart';

/// 原生事件通道推送的结构化事件（深链冷/热拉起、网络在线/离线与切换）。
sealed class NativeBridgeEvent {
  const NativeBridgeEvent();
}

final class NativeDeepLinkEvent extends NativeBridgeEvent {
  const NativeDeepLinkEvent(this.url);

  final String url;
}

final class NativeNetworkEvent extends NativeBridgeEvent {
  const NativeNetworkEvent({
    required this.online,
    required this.switched,
    required this.transport,
  });

  final bool online;
  final bool switched;
  final String transport;
}

/// 轻量原生通道（Android `MainActivity` / iOS `AppDelegate` & `SceneDelegate`）：
/// - `openExternalUrl`：安全唤起系统浏览器或邮件客户端打开外链；
/// - `compressImageFile`：调用系统硬件编解码按长边 2048、JPEG 质量 85 压缩大图并垫白透明区；
/// - `getInitialLink` / `events()`：接收 `miniterm://` 与 http(s) 深链及系统网络变化。
class NativeBridge {
  NativeBridge._();

  static const MethodChannel _channel =
      MethodChannel('com.miniterm.mini_term_mobile/native');
  static const EventChannel _eventChannel =
      EventChannel('com.miniterm.mini_term_mobile/events');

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

  /// 读取冷启动携带的一次性深链（原生侧返回后自动清空，避免热重启重复触发）。
  static Future<String?> getInitialLink() async {
    try {
      final raw = await _channel.invokeMethod<String>('getInitialLink');
      final trimmed = raw?.trim();
      return (trimmed == null || trimmed.isEmpty) ? null : trimmed;
    } on MissingPluginException {
      return null;
    } on PlatformException {
      return null;
    }
  }

  /// 读取当前设备是否具有可用网络（默认视为在线，避免无插件测试环境误报离线）。
  static Future<bool> getNetworkOnline() async {
    try {
      final online = await _channel.invokeMethod<bool>('getNetworkOnline');
      return online ?? true;
    } on MissingPluginException {
      return true;
    } on PlatformException {
      return true;
    }
  }

  /// 解析原生 `EventChannel` 推送的原始字典为强类型事件。
  static NativeBridgeEvent? parseEvent(Object? raw) {
    if (raw is! Map) return null;
    final type = raw['type'];
    if (type == 'deepLink') {
      final url = raw['url'];
      if (url is String && url.trim().isNotEmpty) {
        return NativeDeepLinkEvent(url.trim());
      }
      return null;
    }
    if (type == 'network') {
      final online = raw['online'];
      if (online is! bool) return null;
      final switched = raw['switched'] == true;
      final transport = raw['transport'] is String
          ? raw['transport'] as String
          : 'unknown';
      return NativeNetworkEvent(
        online: online,
        switched: switched,
        transport: transport,
      );
    }
    return null;
  }

  /// 订阅热启动深链与系统网络变化事件；无插件测试环境静默返回空流。
  static Stream<NativeBridgeEvent> events() {
    StreamSubscription<dynamic>? sub;
    final controller = StreamController<NativeBridgeEvent>();
    controller.onListen = () {
      try {
        sub = _eventChannel.receiveBroadcastStream().listen(
          (raw) {
            final parsed = parseEvent(raw);
            if (parsed != null && !controller.isClosed) {
              controller.add(parsed);
            }
          },
          onError: (Object error, StackTrace stack) {
            // 测试环境或非移动宿主缺少插件时静默降级，不抛出未捕获异常
            if (error is MissingPluginException || error is PlatformException) {
              return;
            }
          },
        );
      } on MissingPluginException {
        // 静默忽略
      } on PlatformException {
        // 静默忽略
      }
    };
    controller.onCancel = () async {
      await sub?.cancel();
      sub = null;
    };
    return controller.stream;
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
