import 'package:material_ui/material_ui.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:mini_term_mobile/src/i18n/app_strings.dart';
import 'package:mini_term_mobile/src/rust/api/types.dart';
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
  });
}
