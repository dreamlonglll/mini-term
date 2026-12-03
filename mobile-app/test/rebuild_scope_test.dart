import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:mini_term_mobile/src/rust/api/types.dart';
import 'package:mini_term_mobile/src/state/state_slices.dart';
import 'package:mini_term_mobile/src/ui/screens/home_screen.dart';
import 'package:mini_term_mobile/src/ui/screens/mirror_screen.dart';

import 'support/fakes.dart';

List<UiMirrorRow> _rows(int from, int toInclusive) => [
      for (var k = from; k <= toInclusive; k++) messageRow(k),
    ];

ScrollPosition _chatScrollPosition(WidgetTester tester) {
  final scrollable = find.descendant(
    of: find.byType(CustomScrollView),
    matching: find.byType(Scrollable),
  );
  return tester.state<ScrollableState>(scrollable.first).position;
}

/// 推一份状态并保证它真正送达、且该画的帧已经画完：广播流在微任务里投递，第一次 pump
/// 冲掉微任务（状态送达 controller、按需排帧），第二次 pump 画出可能的重建。
Future<void> _deliver(
  WidgetTester tester,
  FakeRelayClient client,
  UiState state,
) async {
  client.push(state);
  await tester.pump();
  await tester.pump();
}

UiState _rowsElided({
  Map<String, List<UiAttachment>>? attachments,
  UiAssistState? assist,
  String paneStatus = 'ai-idle',
}) =>
    connectedState(
      paneStatus: paneStatus,
      // Rust 出口在行没变时省略行，mergeElidedState 接回上一份的同一 List
      mirror: mirrorState(rows: const [], rowsUnchanged: true),
      attachments: attachments,
      assist: assist,
    );

void main() {
  group('homeSliceChanged (pure)', () {
    test('ignores mirror / history / assist / attachment slices', () {
      final a = connectedState();
      final b = connectedState(
        mirror: mirrorState(rows: _rows(1, 3)),
        attachments: {
          'pane-1': [uploadingAttachment(10)],
        },
        assist: UiAssistState(
          files: UiFilesAssistState(
            paneId: 'pane-1',
            query: 'lib',
            loading: false,
            files: [UiProjectFile(path: 'lib/main.dart')],
            truncated: false,
          ),
        ),
      );
      // 列表全是新实例但内容相同，也不算变化
      expect(identical(a.projects, b.projects), isFalse);
      expect(homeSliceChanged(a, b), isFalse);
    });

    test('detects home-visible changes deep inside lists', () {
      final a = connectedState();
      expect(homeSliceChanged(a, connectedState(paneStatus: 'error')), isTrue);
      expect(
        homeSliceChanged(
          a,
          connectedState(
            saved: [savedDesktop(), savedDesktop(desktopId: 'desk-2')],
          ),
        ),
        isTrue,
      );
    });
  });

  testWidgets('home builder skips mirror / attachment / assist-only pushes, even when covered',
      (tester) async {
    final client = FakeRelayClient();
    final controller = await pumpTestApp(tester, client: client);

    client.push(connectedState());
    await tester.pumpAndSettle();
    expect(find.text('Claude'), findsWidgets);
    final base = HomeScreen.debugBuildCount;

    // 首页内容相同（全是新实例）+ 只有附件进度 / 补全结果变化 → 首页不重建
    await _deliver(
      tester,
      client,
      connectedState(
        attachments: {
          'pane-1': [uploadingAttachment(100)],
        },
      ),
    );
    await _deliver(
      tester,
      client,
      connectedState(
        attachments: {
          'pane-1': [uploadingAttachment(200)],
        },
        assist: UiAssistState(
          files: UiFilesAssistState(
            paneId: 'pane-1',
            query: 'l',
            loading: true,
            files: const [],
            truncated: false,
          ),
        ),
      ),
    );
    expect(controller.state.attachmentsByPane['pane-1']!.single.sentBytes, 200);
    expect(HomeScreen.debugBuildCount, base);

    // 镜像打开：首页推入镜像页并被盖住，首页本身不重建
    client.push(connectedState(mirror: mirrorState(rows: _rows(1, 3))));
    await tester.pumpAndSettle();
    expect(find.byType(MirrorScreen), findsOneWidget);
    expect(HomeScreen.debugBuildCount, base);

    // 被盖住期间的上传进度推送（对话行省略）：首页仍不重建
    for (var sent = 300; sent <= 900; sent += 300) {
      await _deliver(
        tester,
        client,
        _rowsElided(
          attachments: {
            'pane-1': [uploadingAttachment(sent)],
          },
        ),
      );
    }
    expect(controller.state.attachmentsByPane['pane-1']!.single.sentBytes, 900);
    expect(HomeScreen.debugBuildCount, base);

    // 首页切片真正变化（pane 状态）：被盖住时也照常刷新
    await _deliver(tester, client, _rowsElided(paneStatus: 'error'));
    expect(HomeScreen.debugBuildCount, greaterThan(base));

    await tearDownTestApp(tester, controller);
  });

  testWidgets('mirror message list is memoized; scrolling behaviour is preserved',
      (tester) async {
    final client = FakeRelayClient();
    final controller = await pumpTestApp(tester, client: client);
    final s = controller.strings;

    final initialRows = [..._rows(10, 39), toolsRow(40)];
    client.push(connectedState(mirror: mirrorState(rows: initialRows)));
    await tester.pumpAndSettle();
    expect(find.byType(MirrorScreen), findsOneWidget);

    // 首屏贴底
    var pos = _chatScrollPosition(tester);
    expect(pos.maxScrollExtent, greaterThan(0));
    expect(pos.pixels, moreOrLessEquals(pos.maxScrollExtent));
    final base = MirrorScreen.debugChatListBuildCount;

    // ① 上传进度每块一跳（对话行省略 + 附件变化）：页面在重建（进度文案在变），列表子树不重建
    for (var sent = 100; sent <= 500; sent += 100) {
      await _deliver(
        tester,
        client,
        _rowsElided(
          attachments: {
            'pane-1': [uploadingAttachment(sent)],
          },
        ),
      );
      expect(find.text(s.attachUploading(sent ~/ 10)), findsOneWidget);
    }
    expect(MirrorScreen.debugChatListBuildCount, base);

    // ② 补全结果刷新：列表子树不重建
    await _deliver(
      tester,
      client,
      _rowsElided(
        assist: UiAssistState(
          files: UiFilesAssistState(
            paneId: 'pane-1',
            query: 'lib',
            loading: false,
            files: [UiProjectFile(path: 'lib/main.dart')],
            truncated: false,
          ),
        ),
      ),
    );
    expect(controller.state.assist.files?.files.single.path, 'lib/main.dart');
    expect(MirrorScreen.debugChatListBuildCount, base);

    // ③ 本地状态（工具组展开）变化：重建一次
    await tester.tap(find.text(s.toolsSummary(2)));
    await tester.pumpAndSettle();
    expect(MirrorScreen.debugChatListBuildCount, base + 1);
    expect(find.text('flutter test'), findsOneWidget);

    // ④ 新行到达且贴底：重建并自动跟随到底部
    final withTail = [...initialRows, messageRow(41)];
    client.push(connectedState(mirror: mirrorState(rows: withTail)));
    await tester.pumpAndSettle();
    expect(MirrorScreen.debugChatListBuildCount, base + 2);
    expect(find.text('row 41'), findsOneWidget);
    pos = _chatScrollPosition(tester);
    expect(pos.pixels, moreOrLessEquals(pos.maxScrollExtent));

    // ⑤ 上翻加载更早历史：在锚点之上插入更早的行，正在看的那一行纹丝不动
    final beforeY = tester.getTopLeft(find.text('row 41')).dy;
    client.push(
      connectedState(mirror: mirrorState(rows: [..._rows(0, 9), ...withTail])),
    );
    await tester.pumpAndSettle();
    expect(tester.getTopLeft(find.text('row 41')).dy, beforeY);
    pos = _chatScrollPosition(tester);
    expect(pos.minScrollExtent, lessThan(0));

    // ⑥ 切换 pane：锚点复位，展示新 pane 的行（不再挂旧 pane 的更早历史）
    client.push(
      connectedState(
        mirror: mirrorState(paneId: 'pane-2', rows: _rows(100, 104)),
      ),
    );
    await tester.pumpAndSettle();
    expect(find.text('row 100'), findsOneWidget);
    expect(find.text('row 41'), findsNothing);
    pos = _chatScrollPosition(tester);
    expect(pos.minScrollExtent, 0);

    await tearDownTestApp(tester, controller);
  });
}
