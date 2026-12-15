import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:mini_term_mobile/src/rust/api/types.dart';
import 'package:mini_term_mobile/src/state/app_controller.dart';
import 'package:mini_term_mobile/src/ui/screens/mirror_screen.dart';
import 'package:mini_term_mobile/src/ui/widgets/composer_menu.dart';

import 'support/fakes.dart';

final _plus = find.byType(ComposerMenuButton);

Future<AppController> _openMirror(
  WidgetTester tester,
  FakeRelayClient client,
) async {
  final controller = await pumpTestApp(tester, client: client);
  client.push(
    connectedState(mirror: mirrorState(rows: [messageRow(1), messageRow(2)])),
  );
  await tester.pumpAndSettle();
  expect(find.byType(MirrorScreen), findsOneWidget);
  return controller;
}

/// 菜单整体的不透明度（不在树里算 0）。
double _menuOpacity(WidgetTester tester, String anyLabel) {
  final fade = find.ancestor(
    of: find.text(anyLabel),
    matching: find.descendant(
      of: _plus,
      matching: find.byType(FadeTransition),
    ),
  );
  if (fade.evaluate().isEmpty) return 0;
  return tester.widget<FadeTransition>(fade.first).opacity.value;
}

TextField _input(WidgetTester tester) =>
    tester.widget<TextField>(find.byType(TextField));

void main() {
  testWidgets('one + button opens a menu upwards with all former entries',
      (tester) async {
    final client = FakeRelayClient();
    final controller = await _openMirror(tester, client);
    final s = controller.strings;
    final labels = [
      s.attachTakePhoto,
      s.attachPickPhotos,
      s.attachPickFiles,
      s.assistFilesTitle,
      s.assistCommandsTitle,
      s.composerNewline,
    ];

    expect(_plus, findsOneWidget);
    for (final label in labels) {
      expect(find.text(label), findsNothing);
    }

    await tester.tap(_plus);
    await tester.pumpAndSettle();

    final button = tester.getRect(_plus);
    for (final label in labels) {
      final rect = tester.getRect(find.text(label));
      expect(rect.bottom, lessThan(button.top), reason: label);
      expect(rect.left, greaterThan(button.left), reason: label);
    }
    // 自上而下的顺序就是列表顺序
    final tops = [for (final l in labels) tester.getTopLeft(find.text(l)).dy];
    expect(tops, [...tops]..sort());

    // 再点一次收起，动画结束后菜单离开控件树
    await tester.tap(_plus);
    await tester.pumpAndSettle();
    expect(find.text(labels.first), findsNothing);

    await tearDownTestApp(tester, controller);
  });

  testWidgets('animates in and out, and retargets without a jump when reversed',
      (tester) async {
    final client = FakeRelayClient();
    final controller = await _openMirror(tester, client);
    final label = controller.strings.attachTakePhoto;

    await tester.tap(_plus);
    await tester.pump();
    expect(_menuOpacity(tester, label), 0);
    await tester.pump(const Duration(milliseconds: 40));
    final midway = _menuOpacity(tester, label);
    expect(midway, inExclusiveRange(0.1, 0.95));

    // 开到一半点收起：从当前值往回走，不跳到 1 也不跳到 0
    await tester.tap(_plus);
    await tester.pump();
    expect(_menuOpacity(tester, label), moreOrLessEquals(midway, epsilon: 0.01));
    await tester.pump(const Duration(milliseconds: 30));
    final closing = _menuOpacity(tester, label);
    expect(closing, inExclusiveRange(0, midway));

    // 收到一半再点开：同样从当前值接着开，最终停在完全展开
    await tester.tap(_plus);
    await tester.pump();
    expect(_menuOpacity(tester, label), moreOrLessEquals(closing, epsilon: 0.01));
    await tester.pumpAndSettle();
    expect(_menuOpacity(tester, label), 1);

    await tester.tap(_plus);
    await tester.pumpAndSettle();
    expect(find.text(label), findsNothing);

    await tearDownTestApp(tester, controller);
  });

  testWidgets('@ and / entries insert the trigger and keep the keyboard up',
      (tester) async {
    final client = FakeRelayClient();
    final controller = await _openMirror(tester, client);
    final s = controller.strings;

    await tester.tap(find.byType(TextField));
    await tester.pump();
    expect(_input(tester).focusNode!.hasFocus, isTrue);
    await tester.enterText(find.byType(TextField), 'look at');

    await tester.tap(_plus);
    await tester.pumpAndSettle();
    expect(_input(tester).focusNode!.hasFocus, isTrue, reason: '开菜单不能收键盘');

    await tester.tap(find.text(s.assistFilesTitle));
    await tester.pump();
    expect(_input(tester).controller!.text, 'look at @');
    expect(_input(tester).focusNode!.hasFocus, isTrue);
    await tester.pump(const Duration(milliseconds: 300));
    expect(find.text(s.attachTakePhoto), findsNothing);

    await tester.enterText(find.byType(TextField), '');
    await tester.tap(_plus);
    await tester.pumpAndSettle();
    await tester.tap(find.text(s.assistCommandsTitle));
    await tester.pump();
    expect(_input(tester).controller!.text, '/');
    await tester.pump(const Duration(milliseconds: 300));

    await tearDownTestApp(tester, controller);
  });

  testWidgets('attachment entries go straight to the matching system picker',
      (tester) async {
    const channel = MethodChannel('plugins.flutter.io/image_picker');
    final calls = <String>[];
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(channel,
        (call) async {
      final source = (call.arguments as Map?)?['source'];
      calls.add(source == null ? call.method : '${call.method}:$source');
      return null;
    });
    addTearDown(
      () => tester.binding.defaultBinaryMessenger
          .setMockMethodCallHandler(channel, null),
    );

    final client = FakeRelayClient();
    final controller = await _openMirror(tester, client);
    final s = controller.strings;

    for (final label in [s.attachTakePhoto, s.attachPickPhotos]) {
      await tester.tap(_plus);
      await tester.pumpAndSettle();
      await tester.tap(find.text(label));
      await tester.pumpAndSettle();
      expect(find.text(label), findsNothing);
    }
    expect(calls, ['pickImage:0', 'pickMultiImage']);

    await tearDownTestApp(tester, controller);
  });

  testWidgets('outside tap and system back only close the menu',
      (tester) async {
    final client = FakeRelayClient();
    final controller = await _openMirror(tester, client);
    final s = controller.strings;

    // 点外面：这一下被菜单吃掉，底下的控件（这里是顶栏的重命名按钮）不响应
    await tester.tap(_plus);
    await tester.pumpAndSettle();
    await tester.tap(find.byTooltip(s.renameTitle));
    await tester.pumpAndSettle();
    expect(find.text(s.attachTakePhoto), findsNothing);
    expect(find.byType(AlertDialog), findsNothing);

    // 返回键：先收菜单，页面还在；再按一次才离开
    await tester.tap(_plus);
    await tester.pumpAndSettle();
    await tester.binding.handlePopRoute();
    await tester.pumpAndSettle();
    expect(find.text(s.attachTakePhoto), findsNothing);
    expect(find.byType(MirrorScreen), findsOneWidget);
    await tester.binding.handlePopRoute();
    await tester.pumpAndSettle();
    expect(find.byType(MirrorScreen), findsNothing);

    await tearDownTestApp(tester, controller);
  });

  testWidgets('menu follows the button when the keyboard shows up',
      (tester) async {
    final client = FakeRelayClient();
    final controller = await _openMirror(tester, client);
    final label = controller.strings.composerNewline;

    await tester.tap(_plus);
    await tester.pumpAndSettle();
    final gap = tester.getRect(_plus).top - tester.getRect(find.text(label)).bottom;
    final before = tester.getRect(_plus).top;

    tester.view.viewInsets = FakeViewPadding(
      bottom: 200 * tester.view.devicePixelRatio,
    );
    addTearDown(tester.view.resetViewInsets);
    await tester.pumpAndSettle();

    expect(tester.getRect(_plus).top, moreOrLessEquals(before - 200));
    expect(
      tester.getRect(_plus).top - tester.getRect(find.text(label)).bottom,
      moreOrLessEquals(gap),
    );

    await tearDownTestApp(tester, controller);
  });

  testWidgets('closes when the desktop goes offline', (tester) async {
    final client = FakeRelayClient();
    final controller = await _openMirror(tester, client);
    final label = controller.strings.attachTakePhoto;

    await tester.tap(_plus);
    await tester.pumpAndSettle();
    client.push(
      connectedState(
        desktopOnline: false,
        mirror: mirrorState(rows: [messageRow(1), messageRow(2)]),
      ),
    );
    await tester.pumpAndSettle();
    expect(find.text(label), findsNothing);

    await tester.tap(_plus);
    await tester.pumpAndSettle();
    expect(find.text(label), findsNothing, reason: '离线时按钮不可用');

    await tearDownTestApp(tester, controller);
  });

  testWidgets('reduced motion keeps the fade but drops all movement',
      (tester) async {
    tester.platformDispatcher.accessibilityFeaturesTestValue =
        const FakeAccessibilityFeatures(reduceMotion: true);
    addTearDown(
      tester.platformDispatcher.clearAccessibilityFeaturesTestValue,
    );
    final client = FakeRelayClient();
    final controller = await _openMirror(tester, client);
    final label = controller.strings.attachTakePhoto;

    await tester.tap(_plus);
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 40));
    expect(_menuOpacity(tester, label), inExclusiveRange(0.1, 0.95));
    final during = tester.getRect(find.text(label));
    await tester.pumpAndSettle();
    expect(tester.getRect(find.text(label)), during);

    await tearDownTestApp(tester, controller);
  });

  group('keyboard send key', () {
    Future<void> pressSend(WidgetTester tester) async {
      await tester.testTextInput.receiveAction(TextInputAction.send);
      await tester.pump();
    }

    testWidgets('replaces the send button and keeps the keyboard up',
        (tester) async {
      final client = FakeRelayClient();
      final controller = await _openMirror(tester, client);

      expect(find.byType(FilledButton), findsNothing);
      await tester.showKeyboard(find.byType(TextField));
      // 键盘拿到的配置：回车键是「发送」，且不是 multiline（否则 Android 固定给换行键）
      final config = tester.testTextInput.setClientArgs!;
      expect(config['inputAction'], 'TextInputAction.send');
      expect((config['inputType'] as Map)['name'], 'TextInputType.text');

      await tester.enterText(find.byType(TextField), '  hello  ');
      await pressSend(tester);
      expect(client.sentCommands, hasLength(1));
      expect(client.sentCommands.single.$1, 'hello');
      expect(_input(tester).focusNode!.hasFocus, isTrue);
      expect(tester.testTextInput.isVisible, isTrue);
      // 等回执说写进去了才清空，草稿先留着
      expect(_input(tester).controller!.text, '  hello  ');

      await tearDownTestApp(tester, controller);
    });

    testWidgets('ignores empty input, in-flight commands and a dropped link',
        (tester) async {
      final client = FakeRelayClient();
      final controller = await _openMirror(tester, client);
      final rows = [messageRow(1), messageRow(2)];

      await tester.showKeyboard(find.byType(TextField));
      await pressSend(tester);
      expect(client.sentCommands, isEmpty, reason: '空输入');

      await tester.enterText(find.byType(TextField), 'again');
      expect(find.byType(LinearProgressIndicator), findsNothing);
      client.push(
        connectedState(mirror: mirrorState(rows: rows, pendingCommandId: 'x')),
      );
      await tester.pump();
      await tester.pump();
      expect(find.byType(LinearProgressIndicator), findsOneWidget);
      await pressSend(tester);
      expect(client.sentCommands, isEmpty, reason: '上一条还在途');

      client.push(
        connectedState(
          phase: UiPhase.reconnecting,
          mirror: mirrorState(rows: rows),
        ),
      );
      await tester.pump();
      await tester.pump();
      await pressSend(tester);
      expect(client.sentCommands, isEmpty, reason: '重连中');
      expect(_input(tester).controller!.text, 'again');

      client.push(connectedState(mirror: mirrorState(rows: rows)));
      await tester.pump();
      await tester.pump();
      await pressSend(tester);
      expect(client.sentCommands.single.$1, 'again');

      await tearDownTestApp(tester, controller);
    });

    testWidgets('New Line entry inserts a line break and scrolls it into view',
        (tester) async {
      final client = FakeRelayClient();
      final controller = await _openMirror(tester, client);
      final s = controller.strings;

      await tester.showKeyboard(find.byType(TextField));
      await tester.enterText(find.byType(TextField), 'ab');
      _input(tester).controller!.selection =
          const TextSelection.collapsed(offset: 1);
      await tester.pump();

      await tester.tap(_plus);
      await tester.pumpAndSettle();
      await tester.tap(find.text(s.composerNewline));
      await tester.pumpAndSettle();
      expect(_input(tester).controller!.text, 'a\nb');
      expect(_input(tester).controller!.selection.extentOffset, 2);
      expect(_input(tester).focusNode!.hasFocus, isTrue);

      // 超过 5 行可见高度：换行后新行要在视野里
      await tester.enterText(
        find.byType(TextField),
        [for (var i = 0; i < 8; i++) 'line $i'].join('\n'),
      );
      await tester.pumpAndSettle();
      await tester.tap(_plus);
      await tester.pumpAndSettle();
      await tester.tap(find.text(s.composerNewline));
      await tester.pumpAndSettle();
      final pos = tester
          .state<ScrollableState>(
            find.descendant(
              of: find.byType(EditableText),
              matching: find.byType(Scrollable),
            ),
          )
          .position;
      expect(pos.maxScrollExtent, greaterThan(0));
      expect(pos.pixels, moreOrLessEquals(pos.maxScrollExtent, epsilon: 2));

      // 多行草稿整条发出
      await pressSend(tester);
      expect(client.sentCommands.single.$1, startsWith('line 0\nline 1'));

      await tearDownTestApp(tester, controller);
    });
  });
}
