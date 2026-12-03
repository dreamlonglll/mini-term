import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:mini_term_mobile/src/rust/api/types.dart';
import 'package:mini_term_mobile/src/state/pane_notifications.dart';
import 'package:shared_preferences/shared_preferences.dart';

import 'support/fakes.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  group('pane notifications policy (pure)', () {
    test('notification id is stable, per pane, and never the keep-alive id', () {
      final a = alertNotificationId(testDesktopKey, 'pane-1');
      expect(alertNotificationId(testDesktopKey, 'pane-1'), a);
      expect(alertNotificationId(testDesktopKey, 'pane-2'), isNot(a));
      expect(alertNotificationId('$testRelay::desk-2', 'pane-1'), isNot(a));
      for (final id in [
        a,
        alertNotificationId('', ''),
        alertNotificationId('k', 'p'),
      ]) {
        expect(id, greaterThan(1));
        expect(id, lessThan(0x80000000));
        expect(id & 0x10000, 0x10000);
      }
    });

    test('decision matrix', () {
      bool decide(
        UiPaneAlert alert, {
        bool enabled = true,
        bool foreground = true,
        String? desktop = testDesktopKey,
        String? viewing,
      }) =>
          shouldPostAlert(
            alert: alert,
            notificationsEnabled: enabled,
            appInForeground: foreground,
            currentDesktopKey: desktop,
            viewingPaneId: viewing,
          );

      final live = paneAlert(seq: 1);
      final catchUp = paneAlert(seq: 2, catchUp: true);
      expect(decide(live), isTrue, reason: 'foreground, looking elsewhere');
      expect(decide(live, enabled: false), isFalse);
      expect(decide(live, desktop: 'other'), isFalse,
          reason: 'alert from a desktop we already left');
      expect(decide(live, viewing: 'pane-1'), isFalse,
          reason: 'user is looking at this very session');
      expect(decide(live, viewing: 'pane-9'), isTrue);
      expect(decide(catchUp), isFalse, reason: 'catch-up while foreground');
      expect(decide(catchUp, foreground: false), isTrue);
      expect(decide(live, foreground: false, viewing: 'pane-1'), isTrue,
          reason: 'mirror open but app in background');
    });

    test('newAlertsSince keeps only higher sequence numbers', () {
      final window = [paneAlert(seq: 3), paneAlert(seq: 4), paneAlert(seq: 5)];
      expect(newAlertsSince(window, 4).map((a) => a.seq), [5]);
      expect(newAlertsSince(window, 0), hasLength(3));
      expect(newAlertsSince(window, 9), isEmpty);
    });
  });

  group('AppController system notifications', () {
    late FakeRelayClient client;
    late FakeSystemNotifier notifier;

    Future<dynamic> start({
      bool android = true,
      Map<String, Object> prefs = const {},
    }) async {
      SharedPreferences.setMockInitialValues({
        'mt.mobile.lang': 'en',
        ...prefs,
      });
      client = FakeRelayClient();
      notifier = FakeSystemNotifier();
      final controller = buildTestController(
        client: client,
        notifier: notifier,
        appInfo: android ? androidAppInfo : null,
      );
      addTearDown(controller.dispose);
      await controller.init(const Locale('en'));
      // init 里不等待的权限 / 电池状态读取先落定，免得和用例里的操作抢写
      await pumpEventQueue();
      return controller;
    }

    Future<void> push(UiState state) async {
      client.push(state);
      await pumpEventQueue();
    }

    test('posts each new alert once; skips the viewed pane and foreground catch-ups',
        () async {
      final c = await start();

      await push(connectedState(alerts: [paneAlert(seq: 1)]));
      expect(notifier.shown, hasLength(1));
      final first = notifier.shown.single;
      expect(first.title, 'Task done · Claude');
      expect(first.body, 'api · Studio — AI finished this turn');
      expect(first.link, contains('#pane=pane-1'));
      expect(first.id, alertNotificationId(testDesktopKey, 'pane-1'));

      // 同一扇窗口再来一份：按 seq 去重
      await push(connectedState(alerts: [paneAlert(seq: 1)]));
      expect(notifier.shown, hasLength(1));

      // 前台正看着 pane-1 / 前台的补报：都不弹；进镜像页时撤掉 pane-1 的旧通知
      await push(
        connectedState(
          mirror: mirrorState(rows: const [], paneId: 'pane-1'),
          alerts: [
            paneAlert(seq: 1),
            paneAlert(seq: 2),
            paneAlert(seq: 3, paneId: 'pane-2', catchUp: true),
          ],
        ),
      );
      expect(notifier.shown, hasLength(1));
      expect(
        notifier.cancelled,
        contains(alertNotificationId(testDesktopKey, 'pane-1')),
      );

      // 切到后台：都弹
      c.didChangeAppLifecycleState(AppLifecycleState.paused);
      await push(
        connectedState(
          mirror: mirrorState(rows: const [], paneId: 'pane-1'),
          alerts: [
            paneAlert(seq: 4),
            paneAlert(
              seq: 5,
              kind: UiPaneAlertKind.attention,
              paneId: 'pane-2',
              catchUp: true,
            ),
          ],
        ),
      );
      expect(notifier.shown.map((n) => n.title), [
        'Task done · Claude',
        'Task done · Claude',
        'Needs you · Claude',
      ]);
      expect(
        notifier.shown.last.body,
        'api · Studio — AI is waiting for your approval or answer',
      );
    });

    test('switch off: nothing posts and shown alerts are withdrawn', () async {
      final c = await start();
      await push(connectedState());
      await c.setNotifyEnabled(false);
      expect(notifier.cancelAllCalls, 1);

      await push(connectedState(alerts: [paneAlert(seq: 1)]));
      expect(notifier.shown, isEmpty);
      // 关掉期间的告警不会在重新打开后补弹
      await c.setNotifyEnabled(true);
      await push(connectedState(alerts: [paneAlert(seq: 1)]));
      expect(notifier.shown, isEmpty);
      await push(connectedState(alerts: [paneAlert(seq: 1), paneAlert(seq: 2)]));
      expect(notifier.shown, hasLength(1));
    });

    test('alerts belonging to another desktop are dropped', () async {
      await start();
      await push(
        connectedState(
          alerts: [paneAlert(seq: 1, desktopKey: '$testRelay::desk-2')],
        ),
      );
      expect(notifier.shown, isEmpty);
    });

    test('asks for permission once, on the first connection', () async {
      await start();
      expect(notifier.permissionRequests, 0);
      await push(connectedState());
      expect(notifier.permissionRequests, 1);
      expect(notifier.settingsOpened, 0, reason: 'auto prompt never jumps to settings');
      await push(connectedState(phase: UiPhase.reconnecting));
      await push(connectedState());
      expect(notifier.permissionRequests, 1);

      // 已经问过（偏好里记着）的新进程不再自动弹
      await start(prefs: {'mt.mobile.notify_permission_asked': true});
      await push(connectedState());
      expect(notifier.permissionRequests, 0);
    });

    test('settings button opens system settings when permission stays denied',
        () async {
      final c = await start();
      notifier
        ..granted = false
        ..grantOnRequest = false;
      await c.requestNotificationPermission();
      expect(notifier.permissionRequests, 1);
      expect(notifier.settingsOpened, 1);
      expect(c.notificationsGranted, isFalse);
    });

    test('keep-alive follows the preference, link state and foreground rule',
        () async {
      final c = await start();
      await push(connectedState());
      expect(notifier.keepAliveStarts, isEmpty, reason: 'off by default');

      await c.setKeepAliveEnabled(true);
      expect(notifier.keepAliveStarts, [
        'Connected to "Studio" — you will be notified',
      ]);

      await push(connectedState(phase: UiPhase.reconnecting));
      expect(notifier.keepAliveUpdates.last, 'Connecting to "Studio"…');
      // 文案没变不重复调原生
      final updates = notifier.keepAliveUpdates.length;
      await push(connectedState(phase: UiPhase.reconnecting));
      expect(notifier.keepAliveUpdates, hasLength(updates));

      await c.setKeepAliveEnabled(false);
      expect(notifier.keepAliveStops, 1);

      // 后台打开开关：等回到前台才启动（Android 12+ 不许后台启动前台服务）
      c.didChangeAppLifecycleState(AppLifecycleState.paused);
      await c.setKeepAliveEnabled(true);
      expect(notifier.keepAliveStarts, hasLength(1));
      c.didChangeAppLifecycleState(AppLifecycleState.resumed);
      await pumpEventQueue();
      expect(notifier.keepAliveStarts, hasLength(2));

      // 服务被系统停掉：回到前台时核对并重新拉起
      notifier.running = false;
      c.didChangeAppLifecycleState(AppLifecycleState.paused);
      c.didChangeAppLifecycleState(AppLifecycleState.resumed);
      await pumpEventQueue();
      expect(notifier.keepAliveStarts, hasLength(3));
    });

    test('non-Android hosts never touch the native notifier', () async {
      final c = await start(android: false);
      expect(c.supportsSystemNotifications, isFalse);
      await push(connectedState(alerts: [paneAlert(seq: 1)]));
      await c.setKeepAliveEnabled(true);
      expect(notifier.shown, isEmpty);
      expect(notifier.permissionRequests, 0);
      expect(notifier.keepAliveStarts, isEmpty);
    });
  });
}
