import 'native_bridge.dart';

/// 系统通知与「后台保持连接」的原生能力口子。
///
/// 抽成接口是为了让 [AppController] 的通知决策能在 `flutter test` 里用替身验证；
/// 生产实现 [NativeSystemNotifier] 只是 [NativeBridge] 的薄转发（iOS / 无插件时全部安全降级）。
abstract class SystemNotifier {
  Future<bool> notificationsEnabled();
  Future<bool> requestPermission();
  Future<bool> openNotificationSettings();

  Future<bool> show({
    required int id,
    required String title,
    required String body,
    String? link,
    required String channelName,
    String? channelDescription,
  });
  Future<void> cancel(int id);
  Future<void> cancelAll();

  Future<bool> startKeepAlive({
    required String title,
    required String text,
    required String channelName,
  });
  Future<bool> updateKeepAlive({required String title, required String text});
  Future<void> stopKeepAlive();
  Future<bool> keepAliveRunning();

  Future<bool> ignoringBatteryOptimizations();
  Future<bool> requestIgnoreBatteryOptimizations();
}

class NativeSystemNotifier implements SystemNotifier {
  const NativeSystemNotifier();

  @override
  Future<bool> notificationsEnabled() => NativeBridge.getNotificationsEnabled();

  @override
  Future<bool> requestPermission() =>
      NativeBridge.requestNotificationPermission();

  @override
  Future<bool> openNotificationSettings() =>
      NativeBridge.openNotificationSettings();

  @override
  Future<bool> show({
    required int id,
    required String title,
    required String body,
    String? link,
    required String channelName,
    String? channelDescription,
  }) =>
      NativeBridge.showAlertNotification(
        id: id,
        title: title,
        body: body,
        link: link,
        channelName: channelName,
        channelDescription: channelDescription,
      );

  @override
  Future<void> cancel(int id) => NativeBridge.cancelAlertNotification(id);

  @override
  Future<void> cancelAll() => NativeBridge.cancelAllAlertNotifications();

  @override
  Future<bool> startKeepAlive({
    required String title,
    required String text,
    required String channelName,
  }) =>
      NativeBridge.startKeepAlive(
        title: title,
        text: text,
        channelName: channelName,
      );

  @override
  Future<bool> updateKeepAlive({required String title, required String text}) =>
      NativeBridge.updateKeepAlive(title: title, text: text);

  @override
  Future<void> stopKeepAlive() => NativeBridge.stopKeepAlive();

  @override
  Future<bool> keepAliveRunning() => NativeBridge.isKeepAliveRunning();

  @override
  Future<bool> ignoringBatteryOptimizations() =>
      NativeBridge.isIgnoringBatteryOptimizations();

  @override
  Future<bool> requestIgnoreBatteryOptimizations() =>
      NativeBridge.requestIgnoreBatteryOptimizations();
}
