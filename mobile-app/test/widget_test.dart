import 'package:material_ui/material_ui.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:mini_term_mobile/src/i18n/app_strings.dart';
import 'package:mini_term_mobile/src/rust/api/types.dart';
import 'package:mini_term_mobile/src/theme/app_theme.dart';
import 'package:mini_term_mobile/src/ui/widgets/mirror_widgets.dart';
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
  });
}
