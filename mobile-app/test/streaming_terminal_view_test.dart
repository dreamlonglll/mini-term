import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:mini_term_mobile/src/i18n/app_strings.dart';
import 'package:mini_term_mobile/src/rust/api/types.dart';
import 'package:mini_term_mobile/src/services/local_storage.dart';
import 'package:mini_term_mobile/src/ui/widgets/streaming_terminal_view.dart';
import 'package:mini_term_mobile/src/ui/widgets/terminal_view.dart';

import 'support/fakes.dart';

UiTerminalLine _line(String text, {bool wrapped = false}) => UiTerminalLine(
      spans: text.isEmpty
          ? const []
          : [
              UiTerminalSpan(
                text: text,
                bold: false,
                dim: false,
                inverse: false,
              ),
            ],
      wrapped: wrapped,
    );

Future<void> _pushAndPump(
  WidgetTester tester,
  FakeRelayClient client,
  UiState state, {
  bool waitRouteTransition = false,
}) async {
  client.push(state);
  await tester.pump();
  await tester.pump();
  if (waitRouteTransition) {
    await tester.pump(const Duration(milliseconds: 400));
    await tester.pump();
  }
}

void main() {
  group('VerticalLineAccumulator', () {
    test('accumulates sub-line pixels across updates without dropping remainder',
        () {
      final acc = VerticalLineAccumulator();
      // 行高 20px：两次 +12px 累加为 24px -> 1 行余 4px
      expect(acc.addPixels(12, 20), 0);
      expect(acc.addPixels(12, 20), 1);
      // 再 +16px -> 正好凑够第 2 行
      expect(acc.addPixels(16, 20), 1);
      // 反向 -45px -> -2 行余 -5px
      expect(acc.addPixels(-45, 20), -2);
      expect(acc.addPixels(-15, 20), -1);
    });
  });

  group('StreamingTerminalViewWidget', () {
    testWidgets(
      'bottom-anchors multi-line viewport without overflow and merges wrapped lines in reflow mode',
      (tester) async {
        final client = FakeRelayClient();
        // 40 行内容超过手机高度，验证底边锚定无 overflow 且底部行可见
        final allLines = [
          for (var i = 1; i <= 38; i++) _line('HISTORY-$i'),
          _line('WRAPPED-FIRST-', wrapped: false),
          _line('SECOND-PART', wrapped: true),
        ];
        client.viewportBuilder = (maxRows) {
          final start =
              allLines.length > maxRows ? allLines.length - maxRows : 0;
          return UiTerminalViewport(
            cols: 120,
            rows: 36,
            historySize: 1200,
            displayOffset: 0,
            altScreen: false,
            cursorRow: allLines.length - start - 1,
            cursorCol: 5,
            cursorVisible: true,
            generation: 1,
            lines: allLines.sublist(start),
          );
        };
        client.fakeTerminalText = 'FULL-HISTORY-TEXT\n';

        final controller = await pumpTestApp(tester, client: client);
        try {
          await _pushAndPump(
            tester,
            client,
            connectedState(
              supportsTerminalView: true,
              supportsTerminalStream: true,
              mirror: mirrorState(
                rows: const [],
                viewMode: UiMirrorViewMode.terminal,
                terminalLoaded: true,
              ),
            ),
            waitRouteTransition: true,
          );

          expect(find.byType(StreamingTerminalViewWidget), findsOneWidget);
          expect(find.byType(TerminalViewWidget), findsNothing);
          expect(find.text('120×36'), findsOneWidget);

          // 重排模式下软换行续行合并在同一段 RichText 里渲染
          final richTexts = tester.widgetList<RichText>(find.byType(RichText));
          final mergedFound = richTexts.any(
            (r) => r.text.toPlainText().contains('WRAPPED-FIRST-SECOND-PART'),
          );
          expect(mergedFound, isTrue);

          // 切原屏模式也不报 overflow
          await controller.setTermRenderMode(TermRenderMode.grid);
          await tester.pump();
          expect(tester.takeException(), isNull);
        } finally {
          await tearDownTestApp(tester, controller);
        }
      },
    );

    testWidgets(
      'vertical drag converts pixels to terminalScroll calls and jump-to-bottom resets offset',
      (tester) async {
        final client = FakeRelayClient();
        var displayOffset = 0;
        client.viewportBuilder = (maxRows) => UiTerminalViewport(
              cols: 80,
              rows: 24,
              historySize: 500,
              displayOffset: displayOffset,
              altScreen: false,
              cursorRow: displayOffset == 0 ? 2 : null,
              cursorCol: displayOffset == 0 ? 0 : null,
              cursorVisible: true,
              generation: 1 + displayOffset,
              lines: [
                _line('line-a'),
                _line('line-b'),
                _line('line-c'),
              ],
            );

        final controller = await pumpTestApp(tester, client: client);
        try {
          await _pushAndPump(
            tester,
            client,
            connectedState(
              supportsTerminalView: true,
              supportsTerminalStream: true,
              mirror: mirrorState(
                rows: const [],
                viewMode: UiMirrorViewMode.terminal,
                terminalLoaded: true,
              ),
            ),
            waitRouteTransition: true,
          );

          final s = AppStrings(controller.lang);
          expect(find.text(s.jumpToBottom), findsNothing);

          // 手指向下拉 120px（想看上方更早历史）→ 产生正数 terminalScroll 调用
          final surface = find.byKey(const ValueKey('streaming-terminal-surface'));
          await tester.drag(surface, const Offset(0, 120));
          await tester.pump();

          expect(client.terminalScrollCalls, isNotEmpty);
          final totalScrolled =
              client.terminalScrollCalls.fold<int>(0, (sum, v) => sum + v);
          expect(totalScrolled, greaterThan(0));
          expect(client.remoteScrollCalls, isEmpty);

          // 模拟本地 offset 增加并推 tick → 出现「回到底部」胶囊
          displayOffset = 10;
          client.pushTick(2);
          await tester.pump();
          expect(find.text(s.jumpToBottom), findsOneWidget);

          await tester.tap(find.text(s.jumpToBottom));
          await tester.pump();
          expect(client.scrollToBottomCalls, 1);
        } finally {
          await tearDownTestApp(tester, controller);
        }
      },
    );

    testWidgets(
      'altScreen vertical drag forwards sendTerminalScroll instead of local terminalScroll',
      (tester) async {
        final client = FakeRelayClient();
        client.fakeViewport = UiTerminalViewport(
          cols: 100,
          rows: 30,
          historySize: 0,
          displayOffset: 0,
          altScreen: true,
          cursorRow: 0,
          cursorCol: 0,
          cursorVisible: true,
          generation: 1,
          lines: [
            _line('VIM BUFFER'),
            _line('~'),
          ],
        );

        final controller = await pumpTestApp(tester, client: client);
        try {
          await _pushAndPump(
            tester,
            client,
            connectedState(
              supportsTerminalView: true,
              supportsTerminalStream: true,
              mirror: mirrorState(
                rows: const [],
                viewMode: UiMirrorViewMode.terminal,
                terminalLoaded: true,
              ),
            ),
            waitRouteTransition: true,
          );

          expect(find.text('TUI · 100×30'), findsOneWidget);

          final surface = find.byKey(const ValueKey('streaming-terminal-surface'));
          // 手指向下拉（deltaY > 0）→ 向上滚 → 协议约定负数
          await tester.drag(surface, const Offset(0, 100));
          await tester.pump(const Duration(milliseconds: 120));

          expect(client.terminalScrollCalls, isEmpty);
          expect(client.remoteScrollCalls, isNotEmpty);
          final sumDownDrag =
              client.remoteScrollCalls.fold<int>(0, (sum, v) => sum + v);
          expect(sumDownDrag, lessThan(0));

          client.remoteScrollCalls.clear();
          // 手指向上推（deltaY < 0）→ 向下滚 → 协议约定正数
          await tester.drag(surface, const Offset(0, -100));
          await tester.pump(const Duration(milliseconds: 120));
          final sumUpDrag =
              client.remoteScrollCalls.fold<int>(0, (sum, v) => sum + v);
          expect(sumUpDrag, greaterThan(0));
        } finally {
          await tearDownTestApp(tester, controller);
        }
      },
    );

    testWidgets(
      'falls back to legacy TerminalViewWidget when supportsTerminalStream is false',
      (tester) async {
        final client = FakeRelayClient();
        final controller = await pumpTestApp(tester, client: client);
        try {
          await _pushAndPump(
            tester,
            client,
            connectedState(
              supportsTerminalView: true,
              supportsTerminalStream: false,
              mirror: mirrorState(
                rows: const [],
                viewMode: UiMirrorViewMode.terminal,
                terminalLoaded: true,
                terminalScreen: UiTerminalScreen(
                  cols: 80,
                  rows: 24,
                  cursorRow: 0,
                  cursorCol: 0,
                  cursorVisible: true,
                  altScreen: false,
                  lines: [_line('LEGACY SNAPSHOT')],
                ),
              ),
            ),
            waitRouteTransition: true,
          );

          expect(find.byType(TerminalViewWidget), findsOneWidget);
          expect(find.byType(StreamingTerminalViewWidget), findsNothing);
          final hasLegacyText = tester
              .widgetList<RichText>(find.byType(RichText))
              .any((r) => r.text.toPlainText().contains('LEGACY SNAPSHOT'));
          expect(hasLegacyText, isTrue);
        } finally {
          await tearDownTestApp(tester, controller);
        }
      },
    );
  });
}
