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

/// 宿主设备与应用包信息（供应用内更新进行版本号比较、ABI 匹配与缓存目录定位）。
class NativeAppInfo {
  const NativeAppInfo({
    required this.platform,
    required this.versionName,
    required this.versionCode,
    required this.packageName,
    required this.supportedAbis,
    required this.updatesDir,
    required this.canInstallApk,
  });

  final String platform;
  final String versionName;
  final int versionCode;
  final String packageName;
  final List<String> supportedAbis;
  final String updatesDir;
  final bool canInstallApk;

  bool get isAndroid => platform == 'android';
  bool get isIos => platform == 'ios';
}

enum ApkInstallStatus {
  launched,
  needsPermission,
  invalidPath,
  missing,
  invalidApk,
  packageMismatch,
  unsupported,
  launchFailed,
}

class ApkInstallResult {
  const ApkInstallResult({
    required this.status,
    this.message,
  });

  final ApkInstallStatus status;
  final String? message;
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

  /// 读取当前安装包版本、设备支持 ABI 与应用私有更新缓存目录；测试环境返回 `null`。
  static Future<NativeAppInfo?> getAppInfo() async {
    try {
      final raw = await _channel.invokeMethod<dynamic>('getAppInfo');
      if (raw is! Map) return null;
      final platform = raw['platform'] is String
          ? (raw['platform'] as String).toLowerCase()
          : 'unknown';
      final versionName = raw['versionName'] is String &&
              (raw['versionName'] as String).trim().isNotEmpty
          ? (raw['versionName'] as String).trim()
          : '1.0.0';
      final versionCodeRaw = raw['versionCode'];
      final versionCode = versionCodeRaw is int
          ? versionCodeRaw
          : int.tryParse(versionCodeRaw?.toString() ?? '') ?? 1;
      final packageName = raw['packageName'] is String
          ? raw['packageName'] as String
          : '';
      final abisRaw = raw['supportedAbis'];
      final supportedAbis = abisRaw is List
          ? abisRaw
              .whereType<String>()
              .map((s) => s.trim())
              .where((s) => s.isNotEmpty)
              .toList(growable: false)
          : const <String>[];
      final updatesDir = raw['updatesDir'] is String
          ? (raw['updatesDir'] as String).trim()
          : '';
      final canInstallApk = raw['canInstallApk'] == true;
      return NativeAppInfo(
        platform: platform,
        versionName: versionName,
        versionCode: versionCode,
        packageName: packageName,
        supportedAbis: supportedAbis,
        updatesDir: updatesDir,
        canInstallApk: canInstallApk,
      );
    } on MissingPluginException {
      return null;
    } on PlatformException {
      return null;
    }
  }

  /// 调用原生硬件加速引擎计算文件 SHA-256（小写 64 位 hex）；无插件测试环境返回 `null`，
  /// 由调用方回退纯 Dart 流式 SHA-256。
  static Future<String?> sha256File(String path) async {
    try {
      final digest = await _channel.invokeMethod<String>(
        'sha256File',
        {'path': path},
      );
      if (digest == null || digest.length != 64) return null;
      return digest.toLowerCase();
    } on MissingPluginException {
      return null;
    } on PlatformException {
      return null;
    }
  }

  /// 检查 Android 是否已授予本应用「安装未知应用」权限（API < 26 恒为 true；iOS 为 false）。
  static Future<bool> canRequestPackageInstalls() async {
    try {
      final ok = await _channel.invokeMethod<bool>('canRequestPackageInstalls');
      return ok == true;
    } on MissingPluginException {
      return false;
    } on PlatformException {
      return false;
    }
  }

  /// 跳转 Android 系统「允许来自此来源的应用」授权设置页。
  static Future<bool> openInstallPermissionSettings() async {
    try {
      final ok =
          await _channel.invokeMethod<bool>('openInstallPermissionSettings');
      return ok == true;
    } on MissingPluginException {
      return false;
    } on PlatformException {
      return false;
    }
  }

  /// 校验 APK 包名并经私有 `FileProvider` 拉起 Android 系统安装器覆盖升级。
  static Future<ApkInstallResult> installApk(String path) async {
    try {
      final raw = await _channel.invokeMethod<dynamic>(
        'installApk',
        {'path': path},
      );
      if (raw is! Map) {
        return const ApkInstallResult(
          status: ApkInstallStatus.launchFailed,
          message: 'Unexpected native response',
        );
      }
      final statusRaw = raw['status']?.toString() ?? 'launchFailed';
      final message = raw['message']?.toString();
      final status = switch (statusRaw) {
        'launched' => ApkInstallStatus.launched,
        'needsPermission' => ApkInstallStatus.needsPermission,
        'invalidPath' => ApkInstallStatus.invalidPath,
        'missing' => ApkInstallStatus.missing,
        'invalidApk' => ApkInstallStatus.invalidApk,
        'packageMismatch' => ApkInstallStatus.packageMismatch,
        'unsupported' => ApkInstallStatus.unsupported,
        _ => ApkInstallStatus.launchFailed,
      };
      return ApkInstallResult(status: status, message: message);
    } on MissingPluginException {
      return const ApkInstallResult(
        status: ApkInstallStatus.unsupported,
        message: 'Native installer unavailable',
      );
    } on PlatformException catch (e) {
      return ApkInstallResult(
        status: ApkInstallStatus.launchFailed,
        message: e.message ?? e.code,
      );
    }
  }

  // ── 系统通知与后台保持连接（Android；iOS / 测试环境一律安全降级为 false / 空操作） ──

  static Future<bool> _invokeBool(
    String method, [
    Map<String, Object?>? args,
  ]) async {
    try {
      final ok = await _channel.invokeMethod<bool>(method, args);
      return ok == true;
    } on MissingPluginException {
      return false;
    } on PlatformException {
      return false;
    }
  }

  /// 系统层面当前能否弹出本 App 的通知（Android 13+ 未授权或用户在系统设置里关掉时为 false）。
  static Future<bool> getNotificationsEnabled() =>
      _invokeBool('getNotificationsEnabled');

  /// 申请通知权限（Android 13+ 弹系统授权框，更低版本直接返回当前开关状态）；返回最终是否可通知。
  static Future<bool> requestNotificationPermission() =>
      _invokeBool('requestNotificationPermission');

  /// 跳转系统里本 App 的通知设置页。
  static Future<bool> openNotificationSettings() =>
      _invokeBool('openNotificationSettings');

  /// 发一条 AI 告警通知；点击后以 [link] 作为深链拉起 App。同一 [id] 会覆盖旧通知。
  static Future<bool> showAlertNotification({
    required int id,
    required String title,
    required String body,
    String? link,
    required String channelName,
    String? channelDescription,
  }) =>
      _invokeBool('showAlertNotification', {
        'id': id,
        'title': title,
        'body': body,
        'link': link,
        'channelName': channelName,
        'channelDescription': channelDescription,
      });

  static Future<bool> cancelAlertNotification(int id) =>
      _invokeBool('cancelAlertNotification', {'id': id});

  static Future<bool> cancelAllAlertNotifications() =>
      _invokeBool('cancelAllAlertNotifications');

  /// 启动「后台保持连接」前台服务（只能在 App 位于前台时成功）。
  static Future<bool> startKeepAlive({
    required String title,
    required String text,
    required String channelName,
  }) =>
      _invokeBool('startKeepAlive', {
        'title': title,
        'text': text,
        'channelName': channelName,
      });

  /// 更新运行中的前台服务常驻通知文案；服务没在跑时返回 false。
  static Future<bool> updateKeepAlive({
    required String title,
    required String text,
  }) =>
      _invokeBool('updateKeepAlive', {'title': title, 'text': text});

  static Future<bool> stopKeepAlive() => _invokeBool('stopKeepAlive');

  static Future<bool> isKeepAliveRunning() => _invokeBool('isKeepAliveRunning');

  /// 本 App 是否已在系统电池优化白名单里（低于 Android 6 恒为 true）。
  static Future<bool> isIgnoringBatteryOptimizations() =>
      _invokeBool('isIgnoringBatteryOptimizations');

  /// 拉起「忽略电池优化」系统弹框（部分 ROM 回落到电池优化列表页）。
  static Future<bool> requestIgnoreBatteryOptimizations() =>
      _invokeBool('requestIgnoreBatteryOptimizations');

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
