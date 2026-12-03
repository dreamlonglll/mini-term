import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:mini_term_mobile/src/i18n/app_strings.dart';
import 'package:mini_term_mobile/src/rust/api/types.dart';
import 'package:mini_term_mobile/src/state/pairing_confirm.dart';
import 'package:mini_term_mobile/src/theme/app_theme.dart';
import 'package:mini_term_mobile/src/ui/widgets/pairing_confirm_dialog.dart';

import 'support/fakes.dart';

const _linkA = 'miniterm://relay-a.example.com/?desktop=desk-a#pair=CODEA';
const _linkB = 'miniterm://relay-b.example.com/?desktop=desk-b#pair=CODEB';
const _plainLink =
    'miniterm://192.168.1.5:8080/?desktop=lan&scheme=http#pair=CODEP';
const _noCodeLink = 'miniterm://relay.example.com/?desktop=desk-1#pane=pane-7';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  group('pairing confirmation policy (pure)', () {
    test('deep links need confirmation only when they carry a pairing code', () {
      expect(
        pairingLinkNeedsConfirmation(
          fakeParseLink(_linkA),
          PairingLinkOrigin.deepLink,
        ),
        isTrue,
      );
      expect(
        pairingLinkNeedsConfirmation(
          fakeParseLink(_noCodeLink),
          PairingLinkOrigin.deepLink,
        ),
        isFalse,
      );
      // 空白配对码视同没有
      expect(
        pairingLinkNeedsConfirmation(
          const UiParsedLink(
            relayWsUrl: 'wss://r/ws/mobile',
            relayDisplayUrl: 'r',
            pairingCode: '  ',
          ),
          PairingLinkOrigin.deepLink,
        ),
        isFalse,
      );
    });

    test('scanned links need confirmation only when the relay is plaintext', () {
      expect(
        pairingLinkNeedsConfirmation(
          fakeParseLink(_linkA),
          PairingLinkOrigin.qrScan,
        ),
        isFalse,
      );
      expect(
        pairingLinkNeedsConfirmation(
          fakeParseLink(_plainLink),
          PairingLinkOrigin.qrScan,
        ),
        isTrue,
      );
      expect(isPlaintextRelayUrl('WSS://Relay/ws/mobile'), isFalse);
      expect(isPlaintextRelayUrl('ws://10.0.0.2/ws/mobile'), isTrue);
      // 任何不是 wss:// 的端点都按明文处理（fail-safe）
      expect(isPlaintextRelayUrl('http://x/ws/mobile'), isTrue);
    });

    test('buildPairingConfirmRequest flags new relays and leaving the current desktop', () {
      final saved = [savedDesktop()];
      final unknown = buildPairingConfirmRequest(
        rawLink: _linkA,
        link: fakeParseLink(_linkA),
        savedDesktops: saved,
        currentDesktopKey: testDesktopKey,
      );
      expect(unknown.newRelay, isTrue);
      expect(unknown.leavesCurrentDesktop, isTrue);
      expect(unknown.currentDesktopName, 'Studio');
      expect(unknown.plaintext, isFalse);

      // 已保存中转上重新配对：不是新中转，但带配对码仍会离开当前会话
      const repair =
          'miniterm://relay.example.com/?desktop=desk-1#pair=AGAIN';
      final known = buildPairingConfirmRequest(
        rawLink: repair,
        link: fakeParseLink(repair),
        savedDesktops: saved,
        currentDesktopKey: testDesktopKey,
      );
      expect(known.newRelay, isFalse);
      expect(known.leavesCurrentDesktop, isTrue);

      // 不带配对码且指向当前桌面：不会离开
      final stay = buildPairingConfirmRequest(
        rawLink: _noCodeLink,
        link: fakeParseLink(_noCodeLink),
        savedDesktops: saved,
        currentDesktopKey: testDesktopKey,
      );
      expect(stay.leavesCurrentDesktop, isFalse);

      // 当前没有桌面：没有可离开的
      final fresh = buildPairingConfirmRequest(
        rawLink: _plainLink,
        link: fakeParseLink(_plainLink),
        savedDesktops: const [],
        currentDesktopKey: null,
      );
      expect(fresh.leavesCurrentDesktop, isFalse);
      expect(fresh.newRelay, isTrue);
      expect(fresh.plaintext, isTrue);
    });
  });

  group('AppController deep link gating', () {
    test('a link without pairing code goes straight to the core', () async {
      final client = FakeRelayClient();
      final controller = buildTestController(client: client);
      addTearDown(controller.dispose);

      await controller.handleIncomingDeepLink(_noCodeLink);
      expect(client.pairedLinks, [_noCodeLink]);
      expect(controller.pendingPairing.value, isNull);
    });

    test('a link with pairing code is held until confirmed', () async {
      final client = FakeRelayClient();
      final controller = buildTestController(client: client);
      addTearDown(controller.dispose);

      await controller.handleIncomingDeepLink(_linkA);
      expect(client.pairedLinks, isEmpty);
      final pending = controller.pendingPairing.value;
      expect(pending, isNotNull);
      expect(pending!.rawLink, _linkA);
      expect(pending.link.relayWsUrl, 'wss://relay-a.example.com/ws/mobile');

      expect(await controller.confirmPendingPairing(pending), isTrue);
      expect(client.pairedLinks, [_linkA]);
      expect(controller.pendingPairing.value, isNull);
      // 已确认过的请求不能再确认一次
      expect(await controller.confirmPendingPairing(pending), isFalse);
      expect(client.pairedLinks, [_linkA]);
    });

    test('cancel discards the request without any connection', () async {
      final client = FakeRelayClient();
      final controller = buildTestController(client: client);
      addTearDown(controller.dispose);

      await controller.handleIncomingDeepLink(_linkA);
      final pending = controller.pendingPairing.value!;
      controller.cancelPendingPairing(pending);
      expect(controller.pendingPairing.value, isNull);
      expect(await controller.confirmPendingPairing(pending), isFalse);
      expect(client.pairedLinks, isEmpty);
    });

    test('a newer link replaces the pending one; stale confirm/cancel are ignored', () async {
      final client = FakeRelayClient();
      final controller = buildTestController(client: client);
      addTearDown(controller.dispose);

      await controller.handleIncomingDeepLink(_linkA);
      final reqA = controller.pendingPairing.value!;
      await controller.handleIncomingDeepLink(_linkB);
      final reqB = controller.pendingPairing.value!;
      expect(identical(reqA, reqB), isFalse);
      expect(reqB.rawLink, _linkB);

      // 旧框的取消 / 确认都作用不到新请求上
      controller.cancelPendingPairing(reqA);
      expect(identical(controller.pendingPairing.value, reqB), isTrue);
      expect(await controller.confirmPendingPairing(reqA), isFalse);
      expect(client.pairedLinks, isEmpty);

      expect(await controller.confirmPendingPairing(reqB), isTrue);
      expect(client.pairedLinks, [_linkB]);
    });

    test('a newer link without code or an invalid link voids the pending request', () async {
      final client = FakeRelayClient();
      final controller = buildTestController(client: client);
      addTearDown(controller.dispose);

      await controller.handleIncomingDeepLink(_linkA);
      final reqA = controller.pendingPairing.value!;
      await controller.handleIncomingDeepLink(_noCodeLink);
      expect(controller.pendingPairing.value, isNull);
      expect(client.pairedLinks, [_noCodeLink]);
      expect(await controller.confirmPendingPairing(reqA), isFalse);

      await controller.handleIncomingDeepLink(_linkB);
      expect(controller.pendingPairing.value, isNotNull);
      await controller.handleIncomingDeepLink('https://not-a-miniterm-link');
      expect(controller.pendingPairing.value, isNull);
      expect(controller.deepLinkError, contains('Invalid URL'));
      expect(client.pairedLinks, [_noCodeLink]);
    });
  });

  group('PairingConfirmHost & dialog', () {
    Future<void> pumpHost(WidgetTester tester, Widget child) {
      return tester.pumpWidget(
        MaterialApp(
          theme: buildAppTheme(Brightness.dark),
          home: child,
        ),
      );
    }

    Finder confirmButton() => find.descendant(
          of: find.byType(PairingConfirmDialog),
          matching: find.byType(FilledButton),
        );

    testWidgets('shows above a pushed page, arms after a delay, and pairs only on confirm',
        (tester) async {
      final client = FakeRelayClient();
      final controller = buildTestController(client: client);
      await pumpHost(
        tester,
        PairingConfirmHost(
          controller: controller,
          child: const Scaffold(body: Text('home')),
        ),
      );
      // 模拟镜像页盖在首页之上
      tester.state<NavigatorState>(find.byType(Navigator)).push(
            MaterialPageRoute<void>(
              builder: (_) => const Scaffold(body: Text('mirror page')),
            ),
          );
      await tester.pumpAndSettle();

      await controller.handleIncomingDeepLink(_linkA);
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 300));

      expect(find.byType(PairingConfirmDialog), findsOneWidget);
      expect(find.text('wss://relay-a.example.com/ws/mobile'), findsOneWidget);
      expect(find.text('desk-a'), findsOneWidget);
      expect(find.text('mirror page', skipOffstage: false), findsOneWidget);
      expect(client.pairedLinks, isEmpty);

      // 刚弹出时确认按钮未就绪（防点击劫持）
      expect(tester.widget<FilledButton>(confirmButton()).onPressed, isNull);
      await tester.pump(pairingConfirmArmDelay);
      expect(tester.widget<FilledButton>(confirmButton()).onPressed, isNotNull);

      await tester.tap(confirmButton());
      await tester.pumpAndSettle();
      expect(client.pairedLinks, [_linkA]);
      expect(find.byType(PairingConfirmDialog), findsNothing);
      expect(controller.pendingPairing.value, isNull);
      // 确认框盖在上面的页面没被弹掉
      expect(find.text('mirror page'), findsOneWidget);

      await tester.pumpWidget(const SizedBox.shrink());
      controller.dispose();
    });

    testWidgets('cancel closes the dialog without connecting', (tester) async {
      final client = FakeRelayClient();
      final controller = buildTestController(client: client);
      await pumpHost(
        tester,
        PairingConfirmHost(
          controller: controller,
          child: const Scaffold(body: Text('home')),
        ),
      );

      await controller.handleIncomingDeepLink(_linkA);
      await tester.pumpAndSettle();
      await tester.tap(
        find.descendant(
          of: find.byType(PairingConfirmDialog),
          matching: find.byType(TextButton),
        ),
      );
      await tester.pumpAndSettle();

      expect(find.byType(PairingConfirmDialog), findsNothing);
      expect(controller.pendingPairing.value, isNull);
      expect(client.pairedLinks, isEmpty);

      await tester.pumpWidget(const SizedBox.shrink());
      controller.dispose();
    });

    testWidgets('a newer link replaces the open dialog instead of stacking another', (tester) async {
      final client = FakeRelayClient();
      final controller = buildTestController(client: client);
      await pumpHost(
        tester,
        PairingConfirmHost(
          controller: controller,
          child: const Scaffold(body: Text('home')),
        ),
      );

      await controller.handleIncomingDeepLink(_linkA);
      await tester.pumpAndSettle();
      final reqA = controller.pendingPairing.value!;
      expect(find.text('wss://relay-a.example.com/ws/mobile'), findsOneWidget);

      await controller.handleIncomingDeepLink(_linkB);
      await tester.pumpAndSettle();
      expect(find.byType(PairingConfirmDialog), findsOneWidget);
      expect(find.text('wss://relay-a.example.com/ws/mobile'), findsNothing);
      expect(find.text('wss://relay-b.example.com/ws/mobile'), findsOneWidget);

      // 旧框的确认作用不到新链接上
      expect(await controller.confirmPendingPairing(reqA), isFalse);
      expect(client.pairedLinks, isEmpty);

      await tester.pump(pairingConfirmArmDelay);
      await tester.tap(confirmButton());
      await tester.pumpAndSettle();
      expect(client.pairedLinks, [_linkB]);
      expect(find.byType(PairingConfirmDialog), findsNothing);

      await tester.pumpWidget(const SizedBox.shrink());
      controller.dispose();
    });

    testWidgets('plaintext relay shows the unencrypted badge and warning', (tester) async {
      final client = FakeRelayClient();
      final controller = buildTestController(client: client);
      await pumpHost(
        tester,
        PairingConfirmHost(
          controller: controller,
          child: const Scaffold(body: Text('home')),
        ),
      );

      await controller.handleIncomingDeepLink(_plainLink);
      await tester.pumpAndSettle();
      final s = controller.strings;
      expect(find.text('ws://192.168.1.5:8080/ws/mobile'), findsOneWidget);
      expect(find.text(s.relayPlaintext), findsOneWidget);
      expect(find.text(s.plaintextRelayWarning), findsOneWidget);
      expect(find.text(s.pairConfirmNewRelay), findsOneWidget);

      await tester.pumpWidget(const SizedBox.shrink());
      controller.dispose();
    });

    testWidgets('cold start: a pairing link read before the UI is ready is held and shown after init',
        (tester) async {
      final client = FakeRelayClient();
      final saved = savedDesktop();
      final secure = MemorySecureStorage(
        data: {
          'mt.mobile.saved_desktops.v1':
              '[{"key":"${saved.key}","relayWsUrl":"${saved.relayWsUrl}",'
                  '"relayDisplayUrl":"relay.example.com","desktopId":"desk-1",'
                  '"desktopName":"Studio","credential":"c1","updatedAtMs":1}]',
          'mt.mobile.active_desktop_key.v1': saved.key,
        },
      );
      final controller = await pumpTestApp(
        tester,
        client: client,
        initialLink: _linkA,
        secure: secure,
      );
      await tester.pumpAndSettle();

      expect(client.bootstraps.single.single.key, saved.key);
      expect(find.byType(PairingConfirmDialog), findsOneWidget);
      final s = controller.strings;
      // 核心首帧状态未到：按安全存储里的桌面判断「新中转」与将离开的当前桌面
      expect(find.text(s.pairConfirmNewRelay), findsOneWidget);
      expect(find.text(s.pairConfirmLeaveCurrent('Studio')), findsOneWidget);
      expect(client.pairedLinks, isEmpty);

      await tester.tap(
        find.descendant(
          of: find.byType(PairingConfirmDialog),
          matching: find.byType(TextButton),
        ),
      );
      await tester.pumpAndSettle();
      expect(client.pairedLinks, isEmpty);
      expect(controller.pendingPairing.value, isNull);

      await tearDownTestApp(tester, controller);
    });
  });

  group('localization of new core values', () {
    test('heartbeat timeout and assist timeout have dedicated zh/en text', () {
      const zh = AppStrings(AppLang.zh);
      const en = AppStrings(AppLang.en);
      expect(
        zh.localizeCoreError('Relay heartbeat timed out'),
        contains('心跳超时'),
      );
      expect(
        en.localizeCoreError('AnyhowException(Relay heartbeat timed out)'),
        contains('heartbeat timed out'),
      );
      expect(
        zh.localizeCoreError('Relay heartbeat timed out'),
        isNot('Relay heartbeat timed out'),
      );
      expect(zh.assistErrorText('timeout'), contains('超时'));
      expect(en.assistErrorText('timeout'), contains('in time'));
      expect(zh.assistErrorText('timeout'), isNot(zh.assistErrorText('other')));
      expect(
        en.pairConfirmLeaveCurrent('Studio'),
        contains('"Studio"'),
      );
      expect(zh.relayPlaintext, contains('ws://'));
      expect(en.relayEncrypted, contains('wss://'));
    });
  });
}
