import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:mini_term_mobile/src/rust/api/types.dart';
import 'package:mini_term_mobile/src/ui/screens/mirror_screen.dart';
import 'package:mini_term_mobile/src/utils/mirror_guidance.dart';

import 'support/fakes.dart';

UiMirrorRow _questionRow({
  int key = 10,
  bool active = true,
  bool answered = false,
  String? questionId = 'q-10',
  List<UiQuestionItem>? questions,
}) {
  return UiMirrorRow(
    key: key,
    kind: UiMirrorRowKind.question,
    message: UiMirrorMessage(
      seq: key,
      source: 'assistant',
      content: 'Choose one',
      timestamp: '',
      kind: 'question',
      questionId: questionId,
      questions: questions ??
          const [
            UiQuestionItem(
              header: 'Confirm',
              question: 'Proceed?',
              multiSelect: false,
              allowOther: false,
              options: [
                UiQuestionOption(label: 'Yes', description: ''),
                UiQuestionOption(label: 'No', description: ''),
              ],
            ),
          ],
      labels: const [],
    ),
    tools: const [],
    questionActive: active,
    questionAnswered: answered,
    answeredLabels: const [],
    approvalActive: false,
  );
}

void main() {
  group('mirror_guidance (pure)', () {
    test('hasAnswerableQuestion distinguishes answerable cards from unmappable prompts', () {
      expect(hasAnswerableQuestion(const [], supportsQuestionBatch: true), isFalse);
      expect(hasAnswerableQuestion([messageRow(1)], supportsQuestionBatch: true), isFalse);
      expect(hasAnswerableQuestion([toolsRow(1)], supportsQuestionBatch: true), isFalse);

      // 活跃单选提问后接并发工具组仍可作答
      expect(
        hasAnswerableQuestion(
          [_questionRow(), toolsRow(11)],
          supportsQuestionBatch: true,
        ),
        isTrue,
      );

      // 已作答或已过期 → false
      expect(
        hasAnswerableQuestion(
          [_questionRow(answered: true)],
          supportsQuestionBatch: true,
        ),
        isFalse,
      );
      expect(
        hasAnswerableQuestion(
          [_questionRow(active: false)],
          supportsQuestionBatch: true,
        ),
        isFalse,
      );

      // 缺 questionId / 空题目 / 空选项 → false
      expect(
        hasAnswerableQuestion(
          [_questionRow(questionId: '  ')],
          supportsQuestionBatch: true,
        ),
        isFalse,
      );
      expect(
        hasAnswerableQuestion(
          [_questionRow(questions: const [])],
          supportsQuestionBatch: true,
        ),
        isFalse,
      );
      expect(
        hasAnswerableQuestion(
          [
            _questionRow(
              questions: const [
                UiQuestionItem(
                  header: '',
                  question: 'Free input?',
                  multiSelect: false,
                  allowOther: false,
                  options: [],
                ),
              ],
            ),
          ],
          supportsQuestionBatch: true,
        ),
        isFalse,
      );

      // 多选题：支持 batch 时可作答，旧桌面降级模式下不可作答
      final multi = [
        _questionRow(
          questions: const [
            UiQuestionItem(
              header: 'Scope',
              question: 'Select modules',
              multiSelect: true,
              allowOther: false,
              options: [
                UiQuestionOption(label: 'A', description: ''),
                UiQuestionOption(label: 'B', description: ''),
              ],
            ),
          ],
        ),
      ];
      expect(hasAnswerableQuestion(multi, supportsQuestionBatch: true), isTrue);
      expect(hasAnswerableQuestion(multi, supportsQuestionBatch: false), isFalse);
    });

    test('resolveMirrorActivity prioritizes answer > terminalGuide > working and guards terminal states', () {
      expect(
        resolveMirrorActivity(
          loaded: false,
          closed: false,
          desktopOffline: false,
          paneStatus: 'ai-idle',
          needsAttention: true,
          hasAnswerableQuestion: false,
        ),
        isNull,
      );
      expect(
        resolveMirrorActivity(
          loaded: true,
          closed: true,
          desktopOffline: false,
          paneStatus: 'ai-idle',
          needsAttention: true,
          hasAnswerableQuestion: false,
        ),
        isNull,
      );
      expect(
        resolveMirrorActivity(
          loaded: true,
          closed: false,
          desktopOffline: true,
          paneStatus: 'ai-idle',
          needsAttention: true,
          hasAnswerableQuestion: false,
        ),
        isNull,
      );
      expect(
        resolveMirrorActivity(
          loaded: true,
          closed: false,
          desktopOffline: false,
          paneStatus: 'error',
          needsAttention: true,
          hasAnswerableQuestion: false,
        ),
        isNull,
      );
      expect(
        resolveMirrorActivity(
          loaded: true,
          closed: false,
          desktopOffline: false,
          paneStatus: 'ai-working',
          needsAttention: true,
          hasAnswerableQuestion: false,
        ),
        MirrorActivityKind.terminalGuide,
      );
      expect(
        resolveMirrorActivity(
          loaded: true,
          closed: false,
          desktopOffline: false,
          paneStatus: 'ai-working',
          needsAttention: true,
          hasAnswerableQuestion: true,
        ),
        MirrorActivityKind.answer,
      );
      expect(
        resolveMirrorActivity(
          loaded: true,
          closed: false,
          desktopOffline: false,
          paneStatus: 'ai-working',
          needsAttention: false,
          hasAnswerableQuestion: false,
        ),
        MirrorActivityKind.working,
      );
      expect(
        resolveMirrorActivity(
          loaded: true,
          closed: false,
          desktopOffline: false,
          paneStatus: 'ai-idle',
          needsAttention: false,
          hasAnswerableQuestion: false,
        ),
        isNull,
      );
    });
  });

  /// 推入状态并推进路由与构建帧（attention/working 下 StatusDot 含无限呼吸动画，
  /// 不能用 pumpAndSettle，改用确定性帧推进）。
  Future<void> pushAndPump(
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

  group('MirrorScreen terminal guidance widget', () {
    testWidgets(
      'shows pinned terminal guide banner and header dot when attention has no answerable card, and switches to terminal on tap',
      (tester) async {
        final client = FakeRelayClient();
        final controller = await pumpTestApp(tester, client: client);
        final s = controller.strings;

        await pushAndPump(
          tester,
          client,
          connectedState(
            paneStatus: 'ai-working',
            needsAttention: true,
            supportsTerminalView: true,
            mirror: mirrorState(rows: [messageRow(1), messageRow(2)]),
          ),
          waitRouteTransition: true,
        );

        expect(find.byKey(const ValueKey('terminal-guide-banner')), findsOneWidget);
        expect(find.byKey(const ValueKey('terminal-guide-empty-card')), findsNothing);
        expect(find.byKey(const ValueKey('terminal-mode-attention-dot')), findsOneWidget);
        expect(find.text(s.activityAttentionHint), findsOneWidget);
        expect(find.text(s.openTerminalAction), findsOneWidget);

        await tester.tap(find.byKey(const ValueKey('terminal-guide-banner')));
        await tester.pump();
        expect(client.viewModeCalls, [UiMirrorViewMode.terminal]);

        await tearDownTestApp(tester, controller);
      },
    );

    testWidgets(
      'shows centered empty terminal guide card (without duplicate bottom banner) when session has no messages',
      (tester) async {
        final client = FakeRelayClient();
        final controller = await pumpTestApp(tester, client: client);
        final s = controller.strings;

        await pushAndPump(
          tester,
          client,
          connectedState(
            paneStatus: 'ai-idle',
            needsAttention: true,
            supportsTerminalView: true,
            mirror: mirrorState(rows: const []),
          ),
          waitRouteTransition: true,
        );

        expect(find.byKey(const ValueKey('terminal-guide-empty-card')), findsOneWidget);
        expect(find.byKey(const ValueKey('terminal-guide-banner')), findsNothing);
        expect(find.byKey(const ValueKey('terminal-mode-attention-dot')), findsOneWidget);
        expect(find.text(s.mirrorEmpty), findsNothing);
        expect(find.text(s.emptyOpenTerminalAction), findsOneWidget);

        await tester.tap(find.text(s.emptyOpenTerminalAction));
        await tester.pump();
        expect(client.viewModeCalls, [UiMirrorViewMode.terminal]);

        await tearDownTestApp(tester, controller);
      },
    );

    testWidgets(
      'hides terminal guide when an answerable question card is present, and shows guide for legacy blocked multi-select',
      (tester) async {
        final client = FakeRelayClient();
        final controller = await pumpTestApp(tester, client: client);
        final s = controller.strings;

        // 存在可作答单选卡片：只轻声引导到上方卡片，不出终端引导卡与顶栏黄点
        await pushAndPump(
          tester,
          client,
          connectedState(
            paneStatus: 'ai-idle',
            needsAttention: true,
            supportsTerminalView: true,
            supportsQuestionBatch: true,
            mirror: mirrorState(
              rows: [_questionRow()],
              hasActiveQuestion: true,
            ),
          ),
          waitRouteTransition: true,
        );

        expect(find.byKey(const ValueKey('terminal-guide-banner')), findsNothing);
        expect(find.byKey(const ValueKey('terminal-mode-attention-dot')), findsNothing);
        expect(find.text(s.activityAnswerAbove), findsOneWidget);

        // 旧桌面不支持批量提交的多选题：虽然有 question 行但没法在卡片内作答 → 升级为终端引导
        await pushAndPump(
          tester,
          client,
          connectedState(
            paneStatus: 'ai-idle',
            needsAttention: true,
            supportsTerminalView: true,
            supportsQuestionBatch: false,
            mirror: mirrorState(
              rows: [
                _questionRow(
                  key: 20,
                  questionId: 'q-20',
                  questions: const [
                    UiQuestionItem(
                      header: 'Modules',
                      question: 'Select modules',
                      multiSelect: true,
                      allowOther: false,
                      options: [
                        UiQuestionOption(label: 'Auth', description: ''),
                        UiQuestionOption(label: 'Metrics', description: ''),
                      ],
                    ),
                  ],
                ),
              ],
              hasActiveQuestion: true,
            ),
          ),
        );

        expect(find.byKey(const ValueKey('terminal-guide-banner')), findsOneWidget);
        expect(find.byKey(const ValueKey('terminal-mode-attention-dot')), findsOneWidget);

        await tearDownTestApp(tester, controller);
      },
    );

    testWidgets(
      'falls back to desktop terminal hint when desktop does not support mobile terminal view, and preserves list memoization when attention toggles',
      (tester) async {
        final client = FakeRelayClient();
        final controller = await pumpTestApp(tester, client: client);
        final s = controller.strings;

        final rows = [messageRow(1), messageRow(2)];
        await pushAndPump(
          tester,
          client,
          connectedState(
            paneStatus: 'ai-idle',
            needsAttention: false,
            supportsTerminalView: false,
            mirror: mirrorState(rows: rows),
          ),
          waitRouteTransition: true,
        );
        final baseBuilds = MirrorScreen.debugChatListBuildCount;

        // 切到待确认（且列表行未变）：非空会话的聊天列表记忆化子树不应重建，且给出回桌面端提示
        await pushAndPump(
          tester,
          client,
          connectedState(
            paneStatus: 'ai-idle',
            needsAttention: true,
            supportsTerminalView: false,
            mirror: mirrorState(rows: const [], rowsUnchanged: true),
          ),
        );

        expect(MirrorScreen.debugChatListBuildCount, baseBuilds);
        expect(find.byKey(const ValueKey('terminal-guide-banner')), findsOneWidget);
        expect(find.text(s.activityAttentionDesktopHint), findsOneWidget);
        expect(find.text(s.openTerminalAction), findsNothing);
        expect(find.byKey(const ValueKey('terminal-mode-attention-dot')), findsNothing);

        await tearDownTestApp(tester, controller);
      },
    );

    testWidgets(
      'PC GUI session hides terminal switch, never shows terminal guide, renders approval card and stop button',
      (tester) async {
        final client = FakeRelayClient();
        final controller = await pumpTestApp(tester, client: client);
        final s = controller.strings;

        final approvalRow = UiMirrorRow(
          key: 20001,
          kind: UiMirrorRowKind.approval,
          message: const UiMirrorMessage(
            seq: 20001,
            source: 'assistant',
            content: 'Approve Bash',
            timestamp: '',
            kind: 'approval',
            questions: [],
            labels: [],
            toolName: 'Bash',
            approval: UiMirrorApproval(
              requestId: 'req-9',
              approvalKind: 'tool',
              toolName: 'Bash',
              title: 'Run tests',
              detail: 'cargo test',
              suggestions: [],
              availableDecisions: [
                UiApprovalAction.allowOnce,
                UiApprovalAction.deny,
              ],
            ),
          ),
          tools: const [],
          questionActive: false,
          questionAnswered: false,
          answeredLabels: const [],
          approvalActive: true,
        );

        await pushAndPump(
          tester,
          client,
          connectedState(
            paneStatus: 'ai-working',
            needsAttention: true,
            paneSessionKind: 'agent',
            paneDriver: 'claude',
            supportsTerminalView: true,
            supportsAgentSessions: true,
            mirror: mirrorState(
              sessionKind: 'agent',
              driver: 'claude',
              hasActiveApproval: true,
              rows: [approvalRow],
            ),
          ),
          waitRouteTransition: true,
        );

        // GUI 会话绝不展示终端切换胶囊，也绝不展示终端引导横幅
        expect(find.text(s.mirrorViewTerminal), findsNothing);
        expect(find.byKey(const ValueKey('terminal-guide-banner')), findsNothing);
        expect(find.text(s.guiSessionBadge), findsWidgets);

        // 展示审批卡片并可点击允许一次
        expect(find.text('Run tests'), findsOneWidget);
        expect(find.text(s.approvalAllowOnce), findsOneWidget);
        await tester.tap(find.text(s.approvalAllowOnce));
        await tester.pump();
        expect(client.approvalCalls.length, 1);
        expect(client.approvalCalls.first.$1, 'req-9');
        expect(client.approvalCalls.first.$2, UiApprovalAction.allowOnce);

        // 工作中提供停止按钮并触发 interruptSession
        expect(find.byIcon(Icons.stop_rounded), findsOneWidget);
        await tester.tap(find.byIcon(Icons.stop_rounded));
        await tester.pump();
        expect(client.interruptCalls, 1);

        await tearDownTestApp(tester, controller);
      },
    );
  });
}
