import 'dart:io';

import 'package:material_ui/material_ui.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:mini_term_mobile/src/i18n/app_strings.dart';
import 'package:mini_term_mobile/src/rust/api/types.dart';
import 'package:mini_term_mobile/src/services/native_bridge.dart';
import 'package:mini_term_mobile/src/state/app_controller.dart';
import 'package:mini_term_mobile/src/theme/app_theme.dart';
import 'package:mini_term_mobile/src/ui/widgets/assist_popover.dart';
import 'package:mini_term_mobile/src/ui/widgets/attachment_strip.dart';
import 'package:mini_term_mobile/src/ui/widgets/mirror_widgets.dart';
import 'package:mini_term_mobile/src/utils/input_assist.dart';
import 'package:mini_term_mobile/src/utils/project_tree.dart';

void main() {
  group('project_tree & formatting', () {
    test('buildProjectTree nests projects by groupPath without merging siblings across parents', () {
      const projects = [
        UiProject(
          projectId: 'p1',
          name: 'api',
          panes: [
            UiPane(
              paneId: 'pane-1',
              title: 'Claude',
              status: 'ai-working',
              needsAttention: false,
            ),
          ],
          canStartSession: true,
          groupPath: ['Work', 'Core'],
        ),
        UiProject(
          projectId: 'p2',
          name: 'web',
          panes: [],
          canStartSession: true,
          groupPath: ['Work', 'Core'],
        ),
        UiProject(
          projectId: 'p3',
          name: 'hobby',
          panes: [
            UiPane(
              paneId: 'pane-2',
              title: 'Codex',
              status: 'ai-idle',
              needsAttention: true,
            ),
          ],
          canStartSession: true,
          groupPath: ['Personal', 'Core'],
        ),
      ];

      final tree = buildProjectTree(projects);
      expect(tree.length, 2);

      final work = tree[0] as ProjectGroupNode;
      expect(work.name, 'Work');
      expect(work.projectCount, 2);
      expect(work.activePaneCount, 1);

      final personal = tree[1] as ProjectGroupNode;
      expect(personal.name, 'Personal');
      expect(personal.projectCount, 1);
      expect(personal.activePaneCount, 1);
    });

    test('formatDesktopLabel prefers custom name and truncates long ids', () {
      expect(
        formatDesktopLabel(
          desktopId: 'abcdef1234567890',
          desktopName: '  Studio Mac  ',
          defaultLabel: 'Desktop',
        ),
        'Studio Mac',
      );
      expect(
        formatDesktopLabel(
          desktopId: 'default',
          desktopName: null,
          defaultLabel: 'Desktop',
        ),
        'Desktop',
      );
      expect(
        formatDesktopLabel(
          desktopId: 'abcdef1234567890',
          desktopName: '',
          defaultLabel: 'Desktop',
        ),
        'abcdef12',
      );
    });
  });

  group('mirror widgets', () {
    testWidgets('ToolGroupCard toggles expanded tool list', (tester) async {
      var expanded = false;
      const tools = [
        UiMirrorMessage(
          seq: 1,
          source: 'assistant',
          content: 'Read lib/main.dart',
          timestamp: '',
          kind: 'tool',
          questions: [],
          labels: [],
          toolName: 'Read',
          toolTarget: 'lib/main.dart',
        ),
        UiMirrorMessage(
          seq: 2,
          source: 'assistant',
          content: 'Bash flutter test',
          timestamp: '',
          kind: 'tool',
          questions: [],
          labels: [],
          toolName: 'Bash',
          toolTarget: 'flutter test',
        ),
      ];

      await tester.pumpWidget(
        MaterialApp(
          theme: buildAppTheme(Brightness.dark),
          home: Scaffold(
            body: StatefulBuilder(
              builder: (context, setState) => ToolGroupCard(
                tools: tools,
                expanded: expanded,
                strings: const AppStrings(AppLang.zh),
                onToggle: () => setState(() => expanded = !expanded),
              ),
            ),
          ),
        ),
      );

      expect(find.text('工具调用 2 次'), findsOneWidget);
      await tester.tap(find.text('工具调用 2 次'));
      await tester.pumpAndSettle();
      expect(find.text('lib/main.dart'), findsOneWidget);
    });

    testWidgets('QuestionCardWidget triggers option callback when active',
        (tester) async {
      (int, String, int, int)? captured;
      const row = UiMirrorRow(
        key: 7,
        kind: UiMirrorRowKind.question,
        message: UiMirrorMessage(
          seq: 7,
          source: 'assistant',
          content: 'Continue?',
          timestamp: '',
          kind: 'question',
          questionId: 'q-7',
          questions: [
            UiQuestionItem(
              header: 'Confirm',
              question: 'Deploy now?',
              multiSelect: false,
              options: [
                UiQuestionOption(label: 'Yes', description: 'Proceed'),
                UiQuestionOption(label: 'No', description: 'Wait'),
              ],
            ),
          ],
          labels: [],
        ),
        tools: [],
        questionActive: true,
        questionAnswered: false,
        answeredLabels: [],
      );

      await tester.pumpWidget(
        MaterialApp(
          theme: buildAppTheme(Brightness.dark),
          home: Scaffold(
            body: QuestionCardWidget(
              row: row,
              strings: const AppStrings(AppLang.en),
              canInteract: true,
              sending: false,
              answeredProgress: 0,
              onSelectOption: (seq, qid, qi, oi) {
                captured = (seq, qid, qi, oi);
              },
            ),
          ),
        ),
      );

      await tester.tap(find.text('Yes'));
      await tester.pump();
      expect(captured, (7, 'q-7', 0, 0));
    });

    testWidgets(
        'MirrorMessageCard renders Markdown without spawning EditableText in list and opens select-text sheet',
        (tester) async {
      const msg = UiMirrorMessage(
        seq: 10,
        source: 'assistant',
        content: '# Summary\n\n- item one\n- item two\n\n```dart\nprint(1);\n```',
        timestamp: '2026-12-03T02:00:00Z',
        questions: [],
        labels: [],
      );

      await tester.pumpWidget(
        MaterialApp(
          theme: buildAppTheme(Brightness.dark),
          home: const Scaffold(
            body: SingleChildScrollView(
              child: MirrorMessageCard(
                message: msg,
                strings: AppStrings(AppLang.zh),
              ),
            ),
          ),
        ),
      );

      expect(find.byType(EditableText), findsNothing);
      expect(find.text('Summary'), findsOneWidget);

      await tester.tap(find.byIcon(Icons.select_all_rounded));
      await tester.pumpAndSettle();
      expect(find.text('选择文本'), findsOneWidget);
      expect(find.byType(SelectableText), findsOneWidget);
    });

    testWidgets('QuestionCardWidget multiSelect shows open-terminal action',
        (tester) async {
      var opened = false;
      const row = UiMirrorRow(
        key: 9,
        kind: UiMirrorRowKind.question,
        message: UiMirrorMessage(
          seq: 9,
          source: 'assistant',
          content: 'Pick features',
          timestamp: '',
          kind: 'question',
          questionId: 'q-multi',
          questions: [
            UiQuestionItem(
              header: 'Modules',
              question: 'Select modules to enable',
              multiSelect: true,
              options: [
                UiQuestionOption(label: 'Auth', description: ''),
                UiQuestionOption(label: 'Metrics', description: ''),
              ],
            ),
          ],
          labels: [],
        ),
        tools: [],
        questionActive: true,
        questionAnswered: false,
        answeredLabels: [],
      );

      await tester.pumpWidget(
        MaterialApp(
          theme: buildAppTheme(Brightness.dark),
          home: Scaffold(
            body: QuestionCardWidget(
              row: row,
              strings: const AppStrings(AppLang.zh),
              canInteract: true,
              sending: false,
              answeredProgress: 0,
              onOpenTerminal: () => opened = true,
              onSelectOption: (_, _, _, _) {},
            ),
          ),
        ),
      );

      expect(find.text('打开终端作答'), findsOneWidget);
      await tester.tap(find.text('打开终端作答'));
      await tester.pump();
      expect(opened, isTrue);
    });
  });

  group('stage 2 pure logic & widgets', () {
    test(r'detectAssistTrigger parses @ / $ at start or after whitespace only', () {
      final f1 = detectAssistTrigger('@src/ma', 7);
      expect(f1?.kind, AssistTriggerKind.file);
      expect(f1?.query, 'src/ma');

      final s1 = detectAssistTrigger('run /td', 7);
      expect(s1?.kind, AssistTriggerKind.skill);
      expect(s1?.query, 'td');

      final s2 = detectAssistTrigger(r'$commit', 7);
      expect(s2?.kind, AssistTriggerKind.skill);
      expect(s2?.query, 'commit');

      // 邮箱与 URL 中间绝不误触发
      expect(detectAssistTrigger('user@example.com', 12), isNull);
      expect(detectAssistTrigger('https://a.com/x', 15), isNull);
    });

    test('filterSkills ranks prefix > name match > description match', () {
      const skills = [
        UiSkillItem(name: 'my-commit', description: 'desc', source: 'user'),
        UiSkillItem(name: 'review', description: 'commit helper', source: 'user'),
        UiSkillItem(name: 'commit', description: 'git commit', source: 'project'),
      ];
      final res = filterSkills(skills, 'commit');
      expect(res.map((e) => e.name).toList(), ['commit', 'my-commit', 'review']);
    });

    test('attachmentSendGate enforces ready/pending/failed/empty rules', () {
      const ready = UiAttachment(
        id: '1',
        uploadId: 'u1',
        name: 'a.png',
        mime: 'image/png',
        localPath: '',
        size: 100,
        sentBytes: 100,
        isImage: true,
        large: false,
        state: UiAttachmentState.ready,
      );
      const uploading = UiAttachment(
        id: '2',
        uploadId: 'u2',
        name: 'b.bin',
        mime: 'application/octet-stream',
        localPath: '',
        size: 100,
        sentBytes: 40,
        isImage: false,
        large: false,
        state: UiAttachmentState.uploading,
      );
      const failed = UiAttachment(
        id: '3',
        uploadId: 'u3',
        name: 'c.pdf',
        mime: 'application/pdf',
        localPath: '',
        size: 100,
        sentBytes: 0,
        isImage: false,
        large: false,
        state: UiAttachmentState.failed,
        failReason: UiAttachmentFailReason.timeout,
      );

      expect(attachmentSendGate('', const []), AttachmentSendGate.empty);
      expect(attachmentSendGate('', const [ready]), AttachmentSendGate.ok);
      expect(
        attachmentSendGate('hi', const [ready, uploading]),
        AttachmentSendGate.pending,
      );
      expect(
        attachmentSendGate('hi', const [ready, failed]),
        AttachmentSendGate.failed,
      );
      expect(formatBytes(1536), '1.5 KB');
      expect(extensionBadge('archive.tar.gz'), 'GZ');
      expect(charCellWidth('中'.runes.first), 2);
      expect(charCellWidth('a'.runes.first), 1);
    });

    testWidgets('AssistPopover picks file and skill cleanly', (tester) async {
      String? pickedFile;
      await tester.pumpWidget(
        MaterialApp(
          theme: buildAppTheme(Brightness.dark),
          home: Scaffold(
            body: AssistPopover(
              trigger: const AssistTrigger(
                kind: AssistTriggerKind.file,
                start: 0,
                end: 4,
                query: 'lib',
              ),
              paneId: 'p1',
              assist: const UiAssistState(
                files: UiFilesAssistState(
                  paneId: 'p1',
                  query: 'lib',
                  loading: false,
                  files: [UiProjectFile(path: 'lib/main.dart')],
                  truncated: true,
                ),
                skills: null,
              ),
              strings: const AppStrings(AppLang.zh),
              onPickFile: (p) => pickedFile = p,
              onPickSkill: (_, _) {},
              onDismiss: () {},
            ),
          ),
        ),
      );

      expect(find.text('仅显示前部分结果'), findsOneWidget);
      await tester.tap(find.text('lib/main.dart'));
      await tester.pump();
      expect(pickedFile, 'lib/main.dart');
    });

    testWidgets('AttachmentStrip renders failed card with retry & remove',
        (tester) async {
      String? retried;
      String? removed;
      const att = UiAttachment(
        id: 'att-1',
        uploadId: 'u-1',
        name: 'report.pdf',
        mime: 'application/pdf',
        localPath: '',
        size: 2048,
        sentBytes: 0,
        isImage: false,
        large: false,
        state: UiAttachmentState.failed,
        failReason: UiAttachmentFailReason.timeout,
      );

      await tester.pumpWidget(
        MaterialApp(
          theme: buildAppTheme(Brightness.dark),
          home: Scaffold(
            body: AttachmentStrip(
              paneId: 'p1',
              attachments: const [att],
              locked: false,
              strings: const AppStrings(AppLang.zh),
              onRemove: (id) => removed = id,
              onRetry: (id) => retried = id,
            ),
          ),
        ),
      );

      expect(find.text('report.pdf'), findsOneWidget);
      expect(find.text('PDF'), findsOneWidget);
      await tester.tap(find.text('重试'));
      await tester.pump();
      expect(retried, 'att-1');

      await tester.tap(find.byIcon(Icons.close_rounded));
      await tester.pump();
      expect(removed, 'att-1');
    });

    test('splitRowsAroundAnchor keeps older reversed above anchor and resets on rebind', () {
      UiMirrorRow makeRow(int key) => UiMirrorRow(
            key: key,
            kind: UiMirrorRowKind.message,
            message: UiMirrorMessage(
              seq: key,
              source: 'assistant',
              content: 'msg-$key',
              timestamp: '',
              questions: const [],
              labels: const [],
            ),
            questionActive: false,
            questionAnswered: false,
            answeredLabels: const [],
            tools: const [],
          );

      final initial = splitRowsAroundAnchor([makeRow(10), makeRow(11)], null);
      expect(initial.anchorKey, 10);
      expect(initial.olderReversed, isEmpty);
      expect(initial.newer.map((r) => r.key).toList(), [10, 11]);

      final prepended = splitRowsAroundAnchor(
        [makeRow(7), makeRow(8), makeRow(9), makeRow(10), makeRow(11), makeRow(12)],
        initial.anchorKey,
      );
      expect(prepended.anchorKey, 10);
      expect(prepended.olderReversed.map((r) => r.key).toList(), [9, 8, 7]);
      expect(prepended.newer.map((r) => r.key).toList(), [10, 11, 12]);

      final rebound = splitRowsAroundAnchor([makeRow(100), makeRow(101)], 10);
      expect(rebound.anchorKey, 100);
      expect(rebound.olderReversed, isEmpty);
      expect(rebound.newer.map((r) => r.key).toList(), [100, 101]);
    });

    test('image compression helpers, url whitelist, terminal plain text and localized errors', () {
      expect(isCompressibleImageFile('shot.png', 'image/png'), isTrue);
      expect(isCompressibleImageFile('photo.WEBP', ''), isTrue);
      expect(isCompressibleImageFile('anim.gif', 'image/gif'), isFalse);
      expect(isCompressibleImageFile('doc.pdf', 'application/pdf'), isFalse);
      expect(compressedJpegName('screen.png'), 'screen.jpg');
      expect(compressedJpegName('photo.jpeg'), 'photo.jpeg');

      expect(NativeBridge.isAllowedExternalUrl('https://example.com/a'), isTrue);
      expect(NativeBridge.isAllowedExternalUrl('mailto:dev@example.com'), isTrue);
      expect(NativeBridge.isAllowedExternalUrl('javascript:alert(1)'), isFalse);
      expect(NativeBridge.isAllowedExternalUrl('file:///etc/passwd'), isFalse);

      const screen = UiTerminalScreen(
        cols: 40,
        rows: 5,
        cursorRow: 1,
        cursorCol: 0,
        cursorVisible: true,
        altScreen: false,
        lines: [
          UiTerminalLine(
            spans: [UiTerminalSpan(text: 'hello ', bold: false, dim: false, inverse: false)],
            wrapped: false,
          ),
          UiTerminalLine(
            spans: [UiTerminalSpan(text: 'world   ', bold: false, dim: false, inverse: false)],
            wrapped: true,
          ),
          UiTerminalLine(
            spans: [UiTerminalSpan(text: 'next line', bold: false, dim: false, inverse: false)],
            wrapped: false,
          ),
          UiTerminalLine(spans: [], wrapped: false),
        ],
      );
      expect(terminalScreenToPlainText(screen, reflow: true), 'hello world\nnext line');
      expect(terminalScreenToPlainText(screen, reflow: false), 'hello\nworld\nnext line');

      const zh = AppStrings(AppLang.zh);
      expect(
        zh.localizeCoreError('AnyhowException(Relay URL is empty)'),
        '中转链接不能为空',
      );
      expect(
        zh.localizeCoreError('Unsupported URL scheme: ftp'),
        contains('ftp'),
      );
      expect(
        zh.localizeCoreError('Connection timed out'),
        contains('超时'),
      );
    });

    test('deleteManagedUploadTempFile only deletes files inside mt_uploads', () async {
      final managedDir = Directory(
        '${Directory.systemTemp.path}${Platform.pathSeparator}mt_uploads',
      );
      await managedDir.create(recursive: true);
      final managedFile = File(
        '${managedDir.path}${Platform.pathSeparator}test_cleanup_${DateTime.now().microsecondsSinceEpoch}.tmp',
      );
      await managedFile.writeAsString('temp');

      final externalFile = File(
        '${Directory.systemTemp.path}${Platform.pathSeparator}mt_outside_${DateTime.now().microsecondsSinceEpoch}.tmp',
      );
      await externalFile.writeAsString('keep');

      try {
        await deleteManagedUploadTempFile(managedFile.path);
        await deleteManagedUploadTempFile(externalFile.path);
        expect(await managedFile.exists(), isFalse);
        expect(await externalFile.exists(), isTrue);
      } finally {
        if (await externalFile.exists()) {
          await externalFile.delete();
        }
      }
    });

    testWidgets('MirrorMessageCard opens Markdown links and wraps wide GFM tables in horizontal scroll',
        (tester) async {
      String? tappedUrl;
      const msg = UiMirrorMessage(
        seq: 1,
        source: 'assistant',
        content:
            'Visit [mini-term](https://example.com/docs)\n\n'
            '| Column A | Column B | Column C | Column D |\n'
            '| --- | --- | --- | --- |\n'
            '| alpha-123456 | beta-123456 | gamma-123456 | delta-123456 |',
        timestamp: '',
        questions: [],
        labels: [],
      );

      await tester.pumpWidget(
        MaterialApp(
          theme: buildAppTheme(Brightness.dark),
          home: Scaffold(
            body: SingleChildScrollView(
              child: MirrorMessageCard(
                message: msg,
                strings: const AppStrings(AppLang.zh),
                onTapLink: (url) async {
                  tappedUrl = url;
                  return true;
                },
              ),
            ),
          ),
        ),
      );

      // GFM 表格走 IntrinsicColumnWidth，自动包在横向 SingleChildScrollView 中
      final horizontalScrollers = tester
          .widgetList<SingleChildScrollView>(find.byType(SingleChildScrollView))
          .where((w) => w.scrollDirection == Axis.horizontal)
          .toList();
      expect(horizontalScrollers, isNotEmpty);

      // 触发 Markdown 链接回调
      await tester.tap(find.textContaining('mini-term'));
      await tester.pump();
      expect(tappedUrl, 'https://example.com/docs');
    });

    testWidgets('anchored CustomScrollView preserves reading position when older rows are prepended',
        (tester) async {
      final centerKey = GlobalKey();
      final controller = ScrollController();
      addTearDown(controller.dispose);

      Widget buildAnchoredList(List<int> olderReversed, List<int> newer) {
        return MaterialApp(
          home: Scaffold(
            body: SizedBox(
              height: 300,
              child: CustomScrollView(
                controller: controller,
                center: centerKey,
                slivers: [
                  if (olderReversed.isNotEmpty)
                    SliverList.builder(
                      itemCount: olderReversed.length,
                      itemBuilder: (_, i) => SizedBox(
                        height: 80,
                        child: Text('row-${olderReversed[i]}'),
                      ),
                    ),
                  SliverList.builder(
                    key: centerKey,
                    itemCount: newer.length,
                    itemBuilder: (_, i) => SizedBox(
                      height: 80,
                      child: Text('row-${newer[i]}'),
                    ),
                  ),
                ],
              ),
            ),
          ),
        );
      }

      await tester.pumpWidget(buildAnchoredList(const [], const [10, 11, 12, 13, 14]));
      final beforeY = tester.getTopLeft(find.text('row-10')).dy;

      // 在锚点之上插入 4 条更早消息：row-10 的屏幕纵坐标应纹丝不动（0px 跳动）
      await tester.pumpWidget(
        buildAnchoredList(const [9, 8, 7, 6], const [10, 11, 12, 13, 14]),
      );
      await tester.pump();
      final afterY = tester.getTopLeft(find.text('row-10')).dy;
      expect(afterY, beforeY);
      expect(controller.position.minScrollExtent, lessThan(0));
    });
  });

  group('stage 3 native bridge, lifecycle & deeplink localization', () {
    test('NativeBridge.parseEvent parses deepLink and network events safely', () {
      final dl = NativeBridge.parseEvent({
        'type': 'deepLink',
        'url': '  miniterm://open?url=https%3A%2F%2Fr.example.com%2F%23pane%3Dp1  ',
      });
      expect(dl, isA<NativeDeepLinkEvent>());
      expect(
        (dl as NativeDeepLinkEvent).url,
        'miniterm://open?url=https%3A%2F%2Fr.example.com%2F%23pane%3Dp1',
      );

      final net = NativeBridge.parseEvent({
        'type': 'network',
        'online': true,
        'switched': true,
        'transport': 'cellular',
      });
      expect(net, isA<NativeNetworkEvent>());
      final netEv = net as NativeNetworkEvent;
      expect(netEv.online, isTrue);
      expect(netEv.switched, isTrue);
      expect(netEv.transport, 'cellular');

      expect(NativeBridge.parseEvent(null), isNull);
      expect(NativeBridge.parseEvent({'type': 'deepLink', 'url': '   '}), isNull);
      expect(NativeBridge.parseEvent({'type': 'network', 'online': 'yes'}), isNull);
      expect(NativeBridge.parseEvent({'type': 'unknown'}), isNull);
    });

    test('shouldNotifyResumeToCore protects active uploads and external pickers', () {
      // 重连中切回前台始终立刻触发重连
      expect(
        shouldNotifyResumeToCore(
          phase: UiPhase.reconnecting,
          backgroundMs: 100,
          pausedDuringExternalActivity: true,
          hasActiveUploads: true,
        ),
        isTrue,
      );

      // 健康连接期间拉起文件/相册选择器返回，不强拆连接
      expect(
        shouldNotifyResumeToCore(
          phase: UiPhase.connected,
          backgroundMs: 45000,
          pausedDuringExternalActivity: true,
          hasActiveUploads: false,
        ),
        isFalse,
      );

      // 健康连接且有在途上传时切回前台，不强拆连接
      expect(
        shouldNotifyResumeToCore(
          phase: UiPhase.connected,
          backgroundMs: 45000,
          pausedDuringExternalActivity: false,
          hasActiveUploads: true,
        ),
        isFalse,
      );

      // 普通后台返回且无在途上传，正常交由 Rust 判断 30s 探活阈值
      expect(
        shouldNotifyResumeToCore(
          phase: UiPhase.connected,
          backgroundMs: 35000,
          pausedDuringExternalActivity: false,
          hasActiveUploads: false,
        ),
        isTrue,
      );
      expect(
        shouldNotifyResumeToCore(
          phase: UiPhase.connected,
          backgroundMs: 0,
          pausedDuringExternalActivity: false,
          hasActiveUploads: false,
        ),
        isFalse,
      );
    });

    test('AppStrings localizes miniterm deep link errors in zh and en', () {
      const zh = AppStrings(AppLang.zh);
      const en = AppStrings(AppLang.en);
      expect(
        zh.localizeCoreError('Invalid URL: miniterm link missing url parameter'),
        contains('目标中转地址'),
      );
      expect(
        en.localizeCoreError('Invalid URL: miniterm link missing url parameter'),
        contains('missing target relay URL'),
      );
      expect(
        zh.localizeCoreError('Unsupported URL scheme: nested miniterm'),
        contains('miniterm'),
      );
    });
  });
}
