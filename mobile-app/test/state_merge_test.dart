import 'package:flutter_test/flutter_test.dart';
import 'package:mini_term_mobile/src/rust/api/types.dart';
import 'package:mini_term_mobile/src/state/state_merge.dart';

UiMirrorRow _row(int key, String content) => UiMirrorRow(
      key: key,
      kind: UiMirrorRowKind.message,
      message: UiMirrorMessage(
        seq: key,
        source: 'assistant',
        content: content,
        timestamp: '',
        questions: const [],
        labels: const [],
      ),
      tools: const [],
      questionActive: false,
      questionAnswered: false,
      answeredLabels: const [],
      approvalActive: false,
    );

UiTerminalScreen _screen(int cursorCol) => UiTerminalScreen(
      cols: 80,
      rows: 24,
      cursorRow: 0,
      cursorCol: cursorCol,
      cursorVisible: true,
      altScreen: false,
      lines: const [],
    );

UiMirrorState _mirror({
  String paneId = 'pane-1',
  required List<UiMirrorRow> rows,
  bool rowsUnchanged = false,
  UiTerminalScreen? terminalScreen,
  bool loadingOlder = false,
}) =>
    UiMirrorState(
      paneId: paneId,
      title: 'Claude',
      rows: rows,
      rowsUnchanged: rowsUnchanged,
      hasMore: true,
      loaded: true,
      loadingOlder: loadingOlder,
      closed: false,
      hasActiveQuestion: false,
      hasActiveApproval: false,
      pendingCommandId: 'cmd-1',
      answeredProgress: const {},
      viewMode: UiMirrorViewMode.terminal,
      terminalScreen: terminalScreen,
      terminalLoaded: terminalScreen != null,
    );

UiHistoryPreviewState _preview({
  String sessionId = 's-1',
  required List<UiMirrorRow> rows,
  bool rowsUnchanged = false,
  bool loadingOlder = false,
}) =>
    UiHistoryPreviewState(
      projectId: 'proj',
      projectName: 'mini-term',
      session: UiHistorySession(
        sessionId: sessionId,
        agent: 'claude',
        agentLabel: 'Claude',
        title: 'Fix bug',
        timestamp: '',
        canResume: true,
      ),
      rows: rows,
      rowsUnchanged: rowsUnchanged,
      hasMore: true,
      loaded: true,
      loadingOlder: loadingOlder,
    );

UiState _state({
  UiMirrorState? mirror,
  UiHistoryPreviewState? historyPreview,
  String? lastError,
  int savedDesktopsRev = 3,
}) =>
    UiState(
      phase: UiPhase.connected,
      lastError: lastError,
      currentDesktopKey: 'ws://relay/ws/mobile::desk',
      currentDesktopId: 'desk',
      currentDesktopName: 'Box',
      currentRelayDisplay: 'relay',
      establishedDesktopKey: 'ws://relay/ws/mobile::desk',
      savedDesktops: const [],
      savedDesktopsRev: savedDesktopsRev,
      desktopOnline: true,
      supportsHistory: true,
      supportsTerminalView: true,
      supportsInputAssist: true,
      supportsAttachments: true,
      supportsQuestionBatch: true,
      supportsAgentSessions: true,
      supportsTerminalStream: true,
      projects: const [],
      launchers: const [],
      guiDrivers: const [],
      mirror: mirror,
      historyPreview: historyPreview,
      assist: const UiAssistState(),
      attachmentsByPane: const {},
      alerts: const [],
    );

void main() {
  group('mergeElidedState', () {
    test('nothing elided returns next itself', () {
      final prev = _state(mirror: _mirror(rows: [_row(0, 'a')]));
      final next = _state(mirror: _mirror(rows: [_row(0, 'a'), _row(1, 'b')]));
      expect(identical(mergeElidedState(prev, next), next), isTrue);
      expect(identical(mergeElidedState(null, next), next), isTrue);
    });

    test('elided mirror rows reuse the previous List instance', () {
      final rows = [_row(0, 'hello'), _row(1, 'world')];
      final prev = _state(mirror: _mirror(rows: rows));
      final next = _state(
        mirror: _mirror(
          rows: const [],
          rowsUnchanged: true,
          terminalScreen: _screen(5),
        ),
        lastError: 'boom',
        savedDesktopsRev: 4,
      );

      final merged = mergeElidedState(prev, next);
      final m = merged.mirror!;
      expect(identical(m.rows, rows), isTrue);
      expect(m.rowsUnchanged, isFalse);
      // 其它字段一律取本次（next）的值
      expect(m.terminalScreen, same(next.mirror!.terminalScreen));
      expect(m.terminalLoaded, isTrue);
      expect(m.pendingCommandId, 'cmd-1');
      expect(m.viewMode, UiMirrorViewMode.terminal);
      expect(merged.lastError, 'boom');
      expect(merged.savedDesktopsRev, 4);
      expect(merged.currentDesktopKey, next.currentDesktopKey);
      expect(merged.assist, same(next.assist));
      expect(merged.historyPreview, isNull);
    });

    test('identity survives a chain of elided frames', () {
      final rows = [_row(0, 'x')];
      var state = mergeElidedState(null, _state(mirror: _mirror(rows: rows)));
      for (var i = 0; i < 3; i++) {
        state = mergeElidedState(
          state,
          _state(
            mirror: _mirror(
              rows: const [],
              rowsUnchanged: true,
              terminalScreen: _screen(i),
            ),
          ),
        );
        expect(identical(state.mirror!.rows, rows), isTrue);
        expect(state.mirror!.terminalScreen!.cursorCol, i);
      }
      // 行真的变了：换成本次送来的新列表
      final newRows = [_row(0, 'x'), _row(1, 'y')];
      state = mergeElidedState(state, _state(mirror: _mirror(rows: newRows)));
      expect(identical(state.mirror!.rows, newRows), isTrue);
    });

    test('elided history preview rows reuse the previous List instance', () {
      final mirrorRows = [_row(0, 'live')];
      final previewRows = [_row(10, 'old')];
      final prev = _state(
        mirror: _mirror(rows: mirrorRows),
        historyPreview: _preview(rows: previewRows),
      );
      // 只有预览被省略：镜像照常带了新行
      final freshMirrorRows = [_row(0, 'live'), _row(1, 'more')];
      final next = _state(
        mirror: _mirror(rows: freshMirrorRows),
        historyPreview:
            _preview(rows: const [], rowsUnchanged: true, loadingOlder: true),
      );

      final merged = mergeElidedState(prev, next);
      expect(identical(merged.historyPreview!.rows, previewRows), isTrue);
      expect(merged.historyPreview!.rowsUnchanged, isFalse);
      expect(merged.historyPreview!.loadingOlder, isTrue);
      expect(identical(merged.mirror, next.mirror), isTrue);
      expect(identical(merged.mirror!.rows, freshMirrorRows), isTrue);
    });

    test('elided without reusable rows falls back to an empty list', () {
      final elidedMirror = _state(
        mirror: _mirror(rows: const [], rowsUnchanged: true),
      );
      // 没有上一份状态
      final fromNull = mergeElidedState(null, elidedMirror);
      expect(fromNull.mirror!.rows, isEmpty);
      expect(fromNull.mirror!.rowsUnchanged, isFalse);

      // 上一份是别的 pane 的行：不能张冠李戴
      final otherPane = _state(
        mirror: _mirror(paneId: 'pane-2', rows: [_row(0, 'other')]),
      );
      final fromOther = mergeElidedState(otherPane, elidedMirror);
      expect(fromOther.mirror!.rows, isEmpty);

      // 上一份是另一条历史会话的预览
      final otherSession = _state(
        historyPreview: _preview(sessionId: 's-2', rows: [_row(0, 'other')]),
      );
      final fromOtherSession = mergeElidedState(
        otherSession,
        _state(historyPreview: _preview(rows: const [], rowsUnchanged: true)),
      );
      expect(fromOtherSession.historyPreview!.rows, isEmpty);
      expect(fromOtherSession.historyPreview!.rowsUnchanged, isFalse);
    });
  });
}
