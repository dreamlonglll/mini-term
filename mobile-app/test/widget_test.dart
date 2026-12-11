import 'dart:async';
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

    testWidgets(
        'QuestionCardWidget updates local draft and submits only on Submit tap',
        (tester) async {
      (int, String, List<UiQuestionAnswerItem>)? captured;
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
              allowOther: false,
              options: [
                UiQuestionOption(label: 'Yes', description: 'Proceed'),
                UiQuestionOption(label: 'No', description: 'Wait'),
                UiQuestionOption(label: 'Other', description: ''),
              ],
            ),
          ],
          labels: [],
        ),
        tools: [],
        questionActive: true,
        questionAnswered: false,
        answeredLabels: [],
        approvalActive: false,
      );

      await tester.pumpWidget(
        MaterialApp(
          theme: buildAppTheme(Brightness.dark),
          home: Scaffold(
            body: SingleChildScrollView(
              child: QuestionCardWidget(
                row: row,
                strings: const AppStrings(AppLang.en),
                canInteract: true,
                sending: false,
                answeredProgress: 0,
                onSubmitAnswers: (seq, qid, answers) async {
                  captured = (seq, qid, answers);
                  return true;
                },
              ),
            ),
          ),
        ),
      );

      // 点选项仅更新本地草稿，不立刻发送
      await tester.tap(find.text('Yes'));
      await tester.pump();
      expect(captured, isNull);

      // 选 Other 展开自定义输入框并打字；切回 No 再切回 Other，已输入草稿不丢失
      await tester.tap(find.text('Other'));
      await tester.pump();
      expect(find.byType(TextField), findsOneWidget);
      await tester.enterText(find.byType(TextField), 'Deploy tomorrow');
      await tester.pump();

      await tester.tap(find.text('No'));
      await tester.pump();
      expect(find.byType(TextField), findsNothing);

      await tester.tap(find.text('Other'));
      await tester.pump();
      expect(find.text('Deploy tomorrow'), findsOneWidget);

      // 点提交按钮才一次性回传
      await tester.tap(find.text('Submit answer'));
      await tester.pump();
      expect(captured?.$1, 7);
      expect(captured?.$2, 'q-7');
      expect(captured?.$3.length, 1);
      expect(captured?.$3.first.optionIndices, [2]);
      expect(captured?.$3.first.customText, 'Deploy tomorrow');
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

    testWidgets(
        'QuestionCardWidget supports mixed single + multi-select batch submit and legacy terminal fallback',
        (tester) async {
      (int, String, List<UiQuestionAnswerItem>)? submitted;
      const mixedRow = UiMirrorRow(
        key: 9,
        kind: UiMirrorRowKind.question,
        message: UiMirrorMessage(
          seq: 9,
          source: 'assistant',
          content: 'Pick features',
          timestamp: '',
          kind: 'question',
          questionId: 'q-mixed',
          questions: [
            UiQuestionItem(
              header: 'Mode',
              question: 'Pick one mode',
              multiSelect: false,
              allowOther: false,
              options: [
                UiQuestionOption(label: 'Fast', description: ''),
                UiQuestionOption(label: 'Safe', description: ''),
              ],
            ),
            UiQuestionItem(
              header: 'Modules',
              question: 'Select modules to enable',
              multiSelect: true,
              allowOther: false,
              options: [
                UiQuestionOption(label: 'Auth', description: ''),
                UiQuestionOption(label: 'Metrics', description: ''),
                UiQuestionOption(label: 'Tracing', description: ''),
              ],
            ),
          ],
          labels: [],
        ),
        tools: [],
        questionActive: true,
        questionAnswered: false,
        answeredLabels: [],
        approvalActive: false,
      );

      await tester.pumpWidget(
        MaterialApp(
          theme: buildAppTheme(Brightness.dark),
          home: Scaffold(
            body: SingleChildScrollView(
              child: QuestionCardWidget(
                row: mixedRow,
                strings: const AppStrings(AppLang.zh),
                canInteract: true,
                sending: false,
                answeredProgress: 0,
                supportsBatch: true,
                onSubmitAnswers: (seq, qid, answers) async {
                  submitted = (seq, qid, answers);
                  return true;
                },
              ),
            ),
          ),
        ),
      );

      // 先只选第一题：底部提示未选齐，不可提交
      await tester.tap(find.text('Safe'));
      await tester.pump();
      expect(find.text('已完成 1/2 题，选齐后可提交'), findsOneWidget);

      // 第二题多选：勾选两项再取消一项再勾第三项
      await tester.tap(find.text('Tracing'));
      await tester.pump();
      await tester.tap(find.text('Auth'));
      await tester.pump();
      await tester.tap(find.text('Metrics'));
      await tester.pump();
      await tester.tap(find.text('Metrics'));
      await tester.pump();

      expect(find.text('提交全部 2 题回答'), findsOneWidget);
      await tester.tap(find.text('提交全部 2 题回答'));
      await tester.pump();

      expect(submitted?.$1, 9);
      expect(submitted?.$2, 'q-mixed');
      expect(submitted?.$3.length, 2);
      expect(submitted?.$3[0].optionIndices, [1]);
      expect(submitted?.$3[1].optionIndices, [0, 2]);

      // 旧端 supportsBatch=false 时，多选题退回显示「打开终端作答」入口
      var opened = false;
      await tester.pumpWidget(
        MaterialApp(
          theme: buildAppTheme(Brightness.dark),
          home: Scaffold(
            body: SingleChildScrollView(
              child: QuestionCardWidget(
                row: mixedRow,
                strings: const AppStrings(AppLang.zh),
                canInteract: true,
                sending: false,
                answeredProgress: 0,
                supportsBatch: false,
                onOpenTerminal: () => opened = true,
                onSubmitAnswers: (_, _, _) async => true,
              ),
            ),
          ),
        ),
      );

      expect(find.text('打开终端作答'), findsWidgets);
      await tester.tap(find.text('打开终端作答').first);
      await tester.pump();
      expect(opened, isTrue);
    });

    testWidgets(
        'QuestionCardWidget requires custom text once the fallback option is picked',
        (tester) async {
      List<UiQuestionAnswerItem>? captured;
      await tester.pumpWidget(
        _questionCardHost(
          row: _questionRow(
            seq: 11,
            questionId: 'q-custom',
            questions: const [
              UiQuestionItem(
                header: '',
                question: 'Ship it?',
                multiSelect: false,
                allowOther: false,
                options: [
                  UiQuestionOption(label: 'Yes', description: ''),
                  UiQuestionOption(label: 'No', description: ''),
                  UiQuestionOption(label: 'Other', description: ''),
                ],
              ),
            ],
          ),
          onSubmitAnswers: (_, _, answers) async {
            captured = answers;
            return true;
          },
        ),
      );

      await tester.tap(find.text('Other'));
      await tester.pump();
      // 文本框不再标「可选」；没填时按钮禁用并明确说明原因
      expect(find.text('Type a custom answer…'), findsOneWidget);
      expect(find.text('Enter your custom answer to submit'), findsOneWidget);
      expect(_submitButton(tester).onPressed, isNull);

      // 只填空白仍算没填
      await tester.enterText(find.byType(TextField), '   ');
      await tester.pump();
      expect(_submitButton(tester).onPressed, isNull);

      await tester.enterText(find.byType(TextField), ' Next week ');
      await tester.pump();
      expect(find.text('Submit answer'), findsOneWidget);
      expect(_submitButton(tester).onPressed, isNotNull);
      await tester.tap(find.text('Submit answer'));
      await tester.pump();
      expect(captured?.single.optionIndices, [2]);
      expect(captured?.single.customText, 'Next week');
    });

    testWidgets(
        'QuestionCardWidget leaves the waiting state when submit returns false',
        (tester) async {
      final reply = Completer<bool>();
      var calls = 0;
      final row = _questionRow(
        seq: 12,
        questionId: 'q-reject',
        questions: const [
          UiQuestionItem(
            header: '',
            question: 'Continue?',
            multiSelect: false,
            allowOther: false,
            options: [
              UiQuestionOption(label: 'Yes', description: ''),
              UiQuestionOption(label: 'No', description: ''),
            ],
          ),
        ],
      );
      await tester.pumpWidget(
        _questionCardHost(
          row: row,
          onSubmitAnswers: (_, _, _) {
            calls++;
            return reply.future;
          },
        ),
      );

      await tester.tap(find.text('Yes'));
      await tester.pump();
      await tester.tap(find.text('Submit answer'));
      await tester.pump();
      expect(calls, 1);
      expect(find.text('Submitted, waiting…'), findsOneWidget);

      // Rust 侧直接回 false（sending 从未翻转）：解除等待态、保留草稿，可直接重试
      reply.complete(false);
      await tester.pump();
      expect(find.text('Submitted, waiting…'), findsNothing);
      expect(find.text('Submit answer'), findsOneWidget);
      expect(_submitButton(tester).onPressed, isNotNull);
    });

    testWidgets(
        'QuestionCardWidget treats None of the above as a plain option',
        (tester) async {
      List<UiQuestionAnswerItem>? captured;
      const codexQuestions = [
        UiQuestionItem(
          header: 'H1',
          question: 'First?',
          multiSelect: false,
          allowOther: false,
          options: [
            UiQuestionOption(label: 'A', description: ''),
            UiQuestionOption(label: 'B', description: ''),
            UiQuestionOption(label: 'None of the above', description: ''),
          ],
        ),
        UiQuestionItem(
          header: 'H2',
          question: 'Second?',
          multiSelect: false,
          allowOther: false,
          options: [
            UiQuestionOption(label: 'C', description: ''),
            UiQuestionOption(label: 'D', description: ''),
            UiQuestionOption(label: 'None of the above', description: ''),
          ],
        ),
      ];
      for (final supportsBatch in [true, false]) {
        captured = null;
        await tester.pumpWidget(
          _questionCardHost(
            key: ValueKey(supportsBatch),
            row: _questionRow(
              seq: 13,
              questionId: 'q-codex',
              questions: codexQuestions,
            ),
            supportsBatch: supportsBatch,
            onSubmitAnswers: (_, _, answers) async {
              captured = answers;
              return true;
            },
          ),
        );

        // 非末题选它：不出文本框、不挡提交（降级模式下也一样）
        await tester.tap(find.text('None of the above').first);
        await tester.pump();
        await tester.tap(find.text('C'));
        await tester.pump();
        expect(find.byType(TextField), findsNothing);
        expect(_submitButton(tester).onPressed, isNotNull);
        await tester.tap(find.text('Submit all 2 answers'));
        await tester.pump();
        expect(captured?[0].optionIndices, [2]);
        expect(captured?[0].customText, isNull);
        expect(captured?[1].optionIndices, [0]);
      }
    });

    testWidgets(
        'QuestionCardWidget in legacy mode blocks the fallback option on non-last questions only',
        (tester) async {
      List<UiQuestionAnswerItem>? captured;
      var opened = false;
      const questions = [
        UiQuestionItem(
          header: 'H1',
          question: 'First?',
          multiSelect: false,
          allowOther: false,
          options: [
            UiQuestionOption(label: 'A', description: ''),
            UiQuestionOption(label: 'B', description: ''),
            UiQuestionOption(label: 'Other', description: ''),
          ],
        ),
        UiQuestionItem(
          header: 'H2',
          question: 'Second?',
          multiSelect: false,
          allowOther: false,
          options: [
            UiQuestionOption(label: 'C', description: ''),
            UiQuestionOption(label: 'D', description: ''),
            UiQuestionOption(label: 'Other', description: ''),
          ],
        ),
      ];
      await tester.pumpWidget(
        _questionCardHost(
          row: _questionRow(
            seq: 14,
            questionId: 'q-legacy',
            questions: questions,
          ),
          supportsBatch: false,
          onOpenTerminal: () => opened = true,
          onSubmitAnswers: (_, _, answers) async {
            captured = answers;
            return true;
          },
        ),
      );

      // 非末题选 Other：禁用提交，提示去终端作答
      await tester.tap(find.text('Other').first);
      await tester.pump();
      await tester.tap(find.text('D'));
      await tester.pump();
      expect(find.byType(TextField), findsNothing);
      expect(find.text('Answer this custom option in Terminal'), findsOneWidget);
      expect(
        find.text(
          "Answer this question's custom option in Terminal view, or update desktop/relay",
        ),
        findsOneWidget,
      );
      expect(_submitButton(tester).onPressed, isNull);
      await tester.tap(find.text('Answer in Terminal'));
      await tester.pump();
      expect(opened, isTrue);

      // 末题选 Other 仍允许（随后在底部指令框接着打字）
      await tester.tap(find.text('A'));
      await tester.pump();
      await tester.tap(find.text('Other').last);
      await tester.pump();
      expect(_submitButton(tester).onPressed, isNotNull);
      await tester.tap(find.text('Submit all 2 answers'));
      await tester.pump();
      expect(captured?[0].optionIndices, [0]);
      expect(captured?[1].optionIndices, [2]);
      expect(captured?[1].customText, isNull);
    });
  });

  group('stage 2 pure logic & widgets', () {
    test(r'detectAssistTrigger parses @ / $ with path and currency exclusions',
        () {
      final f1 = detectAssistTrigger('@src/ma', 7);
      expect(f1?.kind, AssistTriggerKind.file);
      expect(f1?.query, 'src/ma');

      final s1 = detectAssistTrigger('run /td', 7);
      expect(s1?.kind, AssistTriggerKind.slash);
      expect(s1?.query, 'td');
      expect(s1?.atMessageStart, isFalse);

      final s0 = detectAssistTrigger('/sk', 3);
      expect(s0?.kind, AssistTriggerKind.slash);
      expect(s0?.atMessageStart, isTrue);

      final s2 = detectAssistTrigger(r'$commit', 7);
      expect(s2?.kind, AssistTriggerKind.skill);
      expect(s2?.query, 'commit');

      // 邮箱、URL、路径词与货币金额绝不误触发
      expect(detectAssistTrigger('user@example.com', 12), isNull);
      expect(detectAssistTrigger('https://a.com/x', 15), isNull);
      expect(detectAssistTrigger('/src/main.dart', 4), isNull);
      expect(detectAssistTrigger(r'price $9.99', 11), isNull);
      expect(detectAssistTrigger(r'budget $10k', 11), isNull);
    });

    test('filterSkills and buildSlashAssistItems match t3code ranking rules',
        () {
      const skills = [
        UiSkillItem(
            name: 'mini-term-release',
            description: 'Release workflow',
            source: 'project'),
        UiSkillItem(name: 'my-commit', description: 'desc', source: 'user'),
        UiSkillItem(
            name: 'review', description: 'commit helper', source: 'user'),
        UiSkillItem(
            name: 'commit', description: 'git commit', source: 'project'),
      ];
      final res = filterSkills(skills, 'commit');
      expect(res.map((e) => e.name).toList(), ['commit', 'my-commit', 'review']);

      const builtins = [
        BuiltinSlashCommand(name: 'compact', description: 'Compact'),
        BuiltinSlashCommand(name: 'commit', description: 'Dup command'),
      ];
      // 行首：去重掉与 skill 同名的 commit 命令，保留 compact + 全部 skills
      final head = buildSlashAssistItems(
        skills: skills,
        builtinCommands: builtins,
        query: '',
        atMessageStart: true,
      );
      expect(head.first.kind, SlashAssistEntryKind.command);
      expect(head.first.commandName, 'compact');
      expect(
        head.where((e) => e.kind == SlashAssistEntryKind.command).length,
        1,
      );

      // 非行首：隐藏命令，保留 skills
      final mid = buildSlashAssistItems(
        skills: skills,
        builtinCommands: builtins,
        query: '',
        atMessageStart: false,
      );
      expect(mid.every((e) => e.kind == SlashAssistEntryKind.skill), isTrue);

      // `/skill:rel` 命中词边界 mini-term-release，`/mtr` 模糊命中
      final bySkillPrefix = buildSlashAssistItems(
        skills: skills,
        builtinCommands: builtins,
        query: 'skill:rel',
        atMessageStart: true,
      );
      expect(bySkillPrefix.length, 1);
      expect(bySkillPrefix.first.skill?.name, 'mini-term-release');

      final byFuzzy = buildSlashAssistItems(
        skills: skills,
        builtinCommands: builtins,
        query: 'mtr',
        atMessageStart: true,
      );
      expect(byFuzzy.length, 1);
      expect(byFuzzy.first.skill?.name, 'mini-term-release');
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

    testWidgets('AssistPopover renders /skill: rows and picks slash skill',
        (tester) async {
      String? pickedPrefix;
      UiSkillItem? pickedSkill;
      await tester.pumpWidget(
        MaterialApp(
          theme: buildAppTheme(Brightness.dark),
          home: Scaffold(
            body: AssistPopover(
              trigger: const AssistTrigger(
                kind: AssistTriggerKind.slash,
                start: 4,
                end: 14,
                query: 'skill:rel',
              ),
              paneId: 'p1',
              assist: const UiAssistState(
                files: null,
                skills: UiSkillsAssistState(
                  paneId: 'p1',
                  loading: false,
                  loaded: true,
                  prefix: r'$',
                  skills: [
                    UiSkillItem(
                      name: 'mini-term-release',
                      description: 'Release workflow',
                      source: 'project',
                    ),
                  ],
                ),
              ),
              strings: const AppStrings(AppLang.zh),
              onPickFile: (_) {},
              onPickSkill: (p, sk) {
                pickedPrefix = p;
                pickedSkill = sk;
              },
              onDismiss: () {},
            ),
          ),
        ),
      );

      expect(find.text('命令与技能'), findsOneWidget);
      expect(find.textContaining('/skill:mini-term-release'), findsOneWidget);
      await tester.tap(find.textContaining('/skill:mini-term-release'));
      await tester.pump();
      expect(pickedPrefix, r'$');
      expect(pickedSkill?.name, 'mini-term-release');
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
            approvalActive: false,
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

UiMirrorRow _questionRow({
  required int seq,
  required String questionId,
  required List<UiQuestionItem> questions,
}) {
  return UiMirrorRow(
    key: seq,
    kind: UiMirrorRowKind.question,
    message: UiMirrorMessage(
      seq: seq,
      source: 'assistant',
      content: 'question',
      timestamp: '',
      kind: 'question',
      questionId: questionId,
      questions: questions,
      labels: const [],
    ),
    tools: const [],
    questionActive: true,
    questionAnswered: false,
    answeredLabels: const [],
    approvalActive: false,
  );
}

Widget _questionCardHost({
  Key? key,
  required UiMirrorRow row,
  required Future<bool> Function(int, String, List<UiQuestionAnswerItem>)
      onSubmitAnswers,
  bool supportsBatch = true,
  VoidCallback? onOpenTerminal,
}) {
  return MaterialApp(
    theme: buildAppTheme(Brightness.dark),
    home: Scaffold(
      body: SingleChildScrollView(
        child: QuestionCardWidget(
          key: key,
          row: row,
          strings: const AppStrings(AppLang.en),
          canInteract: true,
          sending: false,
          answeredProgress: 0,
          supportsBatch: supportsBatch,
          onOpenTerminal: onOpenTerminal,
          onSubmitAnswers: onSubmitAnswers,
        ),
      ),
    ),
  );
}

FilledButton _submitButton(WidgetTester tester) =>
    tester.widget<FilledButton>(find.byType(FilledButton));
