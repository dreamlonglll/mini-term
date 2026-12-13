import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:mini_term_mobile/src/rust/api/types.dart';
import 'package:mini_term_mobile/src/state/app_controller.dart';
import 'package:mini_term_mobile/src/theme/app_theme.dart';
import 'package:mini_term_mobile/src/ui/widgets/start_session_sheet.dart';
import 'package:mini_term_mobile/src/utils/project_tree.dart';
import 'package:shared_preferences/shared_preferences.dart';

import 'support/fakes.dart';

List<UiGuiDriver> _manyGuiDrivers() => const [
      UiGuiDriver(id: 'claude', name: 'Claude Code'),
      UiGuiDriver(id: 'codex', name: 'Codex'),
      UiGuiDriver(id: 'agy', name: 'Antigravity'),
      UiGuiDriver(id: 'pi', name: 'Pi Agent'),
      UiGuiDriver(id: 'opencode', name: 'OpenCode GUI'),
    ];

List<UiLauncher> _manyLaunchers() => const [
      UiLauncher(id: 'l1', name: 'Claude CLI'),
      UiLauncher(id: 'l2', name: 'Codex CLI'),
      UiLauncher(id: 'l3', name: 'OpenCode'),
      UiLauncher(id: 'l4', name: 'Gemini CLI'),
      UiLauncher(id: 'l5', name: 'Pi CLI'),
      UiLauncher(id: 'l6', name: 'Aider'),
      UiLauncher(id: 'l7', name: 'Cursor Agent'),
      UiLauncher(id: 'l8', name: 'Custom Shell'),
    ];

List<UiProject> _manyProjects() => [
      for (var i = 1; i <= 6; i++)
        UiProject(
          projectId: 'work-$i',
          name: 'service-$i',
          panes: i == 1
              ? const [
                  UiPane(
                    paneId: 'pane-1',
                    title: 'Claude',
                    status: 'ai-idle',
                    needsAttention: false,
                  ),
                ]
              : const [],
          canStartSession: true,
          groupPath: const ['Work'],
        ),
      for (var i = 1; i <= 5; i++)
        UiProject(
          projectId: 'side-$i',
          name: 'mini-app-$i',
          panes: const [],
          canStartSession: true,
          groupPath: const ['Personal', 'Apps'],
        ),
      const UiProject(
        projectId: 'ssh-prod',
        name: 'prod-box',
        panes: [],
        canStartSession: false,
        groupPath: ['Remote'],
      ),
    ];

Future<AppController> _openStartSheet(
  WidgetTester tester, {
  required FakeRelayClient client,
  required UiState state,
  Size surfaceSize = const Size(390, 844),
  String lang = 'en',
}) async {
  tester.view.physicalSize = surfaceSize;
  tester.view.devicePixelRatio = 1.0;
  addTearDown(() {
    tester.view.resetPhysicalSize();
    tester.view.resetDevicePixelRatio();
  });

  SharedPreferences.setMockInitialValues({'mt.mobile.lang': lang});
  final controller = buildTestController(client: client);
  await controller.init(const Locale('en'));
  client.push(state);
  await tester.pump();

  await tester.pumpWidget(
    MaterialApp(
      theme: buildAppTheme(Brightness.dark),
      home: Scaffold(
        body: Builder(
          builder: (context) => Center(
            child: ElevatedButton(
              onPressed: () => showStartSessionSheet(
                context: context,
                controller: controller,
              ),
              child: const Text('Open'),
            ),
          ),
        ),
      ),
    ),
  );

  await tester.tap(find.text('Open'));
  await tester.pumpAndSettle();
  return controller;
}

void main() {
  group('filterProjectsByQuery', () {
    test('matches project names and ancestor group segments case-insensitively', () {
      final projects = _manyProjects();
      expect(filterProjectsByQuery(projects, '   '), same(projects));

      final byName = filterProjectsByQuery(projects, 'MINI-APP-3');
      expect(byName.map((p) => p.projectId).toList(), ['side-3']);

      final byGroup = filterProjectsByQuery(projects, 'personal');
      expect(byGroup.length, 5);
      expect(byGroup.first.projectId, 'side-1');
      expect(byGroup.last.projectId, 'side-5');

      expect(filterProjectsByQuery(projects, 'does-not-exist'), isEmpty);
    });
  });

  group('StartSessionSheet layout & interaction', () {
    testWidgets(
      'keeps parameter section compact and gives project list dominant viewport even with many drivers and launchers',
      (tester) async {
        final client = FakeRelayClient();
        final controller = await _openStartSheet(
          tester,
          client: client,
          state: connectedState(
            projects: _manyProjects(),
            guiDrivers: _manyGuiDrivers(),
            launchers: _manyLaunchers(),
          ),
          surfaceSize: const Size(390, 844),
        );
        addTearDown(() => tearDownTestApp(tester, controller));

        expect(tester.takeException(), isNull);

        final paramsRect = tester.getRect(
          find.byKey(const Key('start-session-params-card')),
        );
        final projectListRect = tester.getRect(
          find.byKey(const Key('start-session-project-list')),
        );

        // 顶部参数卡保持紧凑定高（不随驱动/启动器数量多行膨胀），主体大面积留给项目选择
        expect(paramsRect.height, lessThanOrEqualTo(135));
        expect(projectListRect.height, greaterThanOrEqualTo(360));
        expect(projectListRect.height, greaterThan(paramsRect.height * 2.5));

        // 不可远程启动的项目带清晰状态提示，点击不改变选中项
        final prodBoxFinder = find.text('prod-box');
        await tester.scrollUntilVisible(
          prodBoxFinder,
          200,
          scrollable: find.descendant(
            of: find.byKey(const Key('start-session-project-list')),
            matching: find.byType(Scrollable),
          ),
        );
        await tester.ensureVisible(prodBoxFinder);
        await tester.pumpAndSettle();
        expect(find.text('Unavailable'), findsOneWidget);
        await tester.tap(prodBoxFinder);
        await tester.pump();
        expect(find.text('service-1 · GUI Chat'), findsOneWidget);
      },
    );

    testWidgets(
      'preserves independent target selection across GUI and Terminal tabs and submits the right command',
      (tester) async {
        final client = FakeRelayClient();
        final controller = await _openStartSheet(
          tester,
          client: client,
          state: connectedState(
            projects: _manyProjects(),
            guiDrivers: _manyGuiDrivers(),
            launchers: _manyLaunchers(),
          ),
        );
        addTearDown(() => tearDownTestApp(tester, controller));

        // 在 GUI 模式下选 Codex
        await tester.tap(find.byKey(const Key('start-target-gui-codex')));
        await tester.pump();
        expect(find.text('Launch · Codex'), findsOneWidget);

        // 切到终端模式横向滚动选中 OpenCode
        await tester.tap(find.byKey(const Key('start-mode-terminal')));
        await tester.pumpAndSettle();
        final openCodePill = find.byKey(const Key('start-target-term-l3'));
        await tester.scrollUntilVisible(
          openCodePill,
          120,
          scrollable: find.descendant(
            of: find.byKey(const Key('start-session-target-strip')),
            matching: find.byType(Scrollable),
          ),
        );
        await tester.ensureVisible(openCodePill);
        await tester.pumpAndSettle();
        await tester.tap(openCodePill);
        await tester.pump();
        expect(find.text('Launch · OpenCode'), findsOneWidget);
        expect(find.text('service-1 · Terminal'), findsOneWidget);

        // 切回 GUI 模式应记住 Codex，而不是重置回首项
        await tester.tap(find.byKey(const Key('start-mode-gui')));
        await tester.pumpAndSettle();
        expect(find.text('Launch · Codex'), findsOneWidget);

        // 选第二个项目并切回终端模式提交（应记住 OpenCode）
        await tester.tap(find.text('service-2'));
        await tester.pump();
        await tester.tap(find.byKey(const Key('start-mode-terminal')));
        await tester.pumpAndSettle();
        expect(find.text('Launch · OpenCode'), findsOneWidget);
        expect(find.text('service-2 · Terminal'), findsOneWidget);

        await tester.tap(find.byKey(const Key('start-session-submit')));
        await tester.pumpAndSettle();

        expect(client.aiSessionCalls, [('work-2', 'service-2', 'l3')]);
        expect(client.guiSessionCalls, isEmpty);
        expect(find.byKey(const Key('start-session-submit')), findsNothing);
      },
    );

    testWidgets(
      'search collapses top parameters into a summary bar and finds projects inside collapsed groups',
      (tester) async {
        final client = FakeRelayClient();
        final controller = await _openStartSheet(
          tester,
          client: client,
          state: connectedState(
            projects: _manyProjects(),
            guiDrivers: _manyGuiDrivers(),
            launchers: _manyLaunchers(),
          ),
        );
        addTearDown(() => tearDownTestApp(tester, controller));

        // 先折叠 Personal 分组
        final personalGroup = find.text('Personal');
        await tester.scrollUntilVisible(
          personalGroup,
          200,
          scrollable: find.descendant(
            of: find.byKey(const Key('start-session-project-list')),
            matching: find.byType(Scrollable),
          ),
        );
        await tester.ensureVisible(personalGroup);
        await tester.pumpAndSettle();
        await tester.tap(personalGroup);
        await tester.pump();
        expect(find.text('mini-app-4'), findsNothing);

        // 点开搜索：顶部参数自动收成单行摘要条，空出更大列表区域
        await tester.tap(find.byKey(const Key('start-session-search-toggle')));
        await tester.pumpAndSettle();
        expect(
          find.byKey(const Key('start-session-params-collapsed')),
          findsOneWidget,
        );
        expect(find.byKey(const Key('start-session-params-card')), findsNothing);

        // 搜索被折叠分组内的项目，应自动展开命中结果，且搜索框位置不随结果变少而下坠跳动
        final searchFieldTopBefore = tester
            .getRect(find.byKey(const Key('start-session-search-field')))
            .top;
        await tester.enterText(
          find.byKey(const Key('start-session-search-field')),
          'mini-app-4',
        );
        await tester.pump();
        final searchFieldTopAfter = tester
            .getRect(find.byKey(const Key('start-session-search-field')))
            .top;
        expect(searchFieldTopAfter, equals(searchFieldTopBefore));
        final matchedProject = find.descendant(
          of: find.byKey(const Key('start-session-project-list')),
          matching: find.text('mini-app-4'),
        );
        expect(matchedProject, findsOneWidget);

        await tester.tap(matchedProject);
        await tester.pump();
        await tester.tap(find.byKey(const Key('start-session-submit')));
        await tester.pumpAndSettle();

        expect(client.guiSessionCalls, [('side-4', 'mini-app-4', 'claude')]);
      },
    );

    testWidgets(
      'auto-collapses parameters on short landscape screens and allows expanding inline without overflow',
      (tester) async {
        final client = FakeRelayClient();
        final controller = await _openStartSheet(
          tester,
          client: client,
          state: connectedState(
            projects: _manyProjects(),
            guiDrivers: _manyGuiDrivers(),
            launchers: _manyLaunchers(),
          ),
          surfaceSize: const Size(640, 360),
        );
        addTearDown(() => tearDownTestApp(tester, controller));

        expect(tester.takeException(), isNull);
        expect(
          find.byKey(const Key('start-session-params-collapsed')),
          findsOneWidget,
        );

        // 点摘要条可原位展开切换参数，再收起不溢出
        await tester.tap(find.byKey(const Key('start-session-params-collapsed')));
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);
        expect(find.byKey(const Key('start-session-params-card')), findsOneWidget);

        await tester.tap(find.byIcon(Icons.keyboard_arrow_up_rounded));
        await tester.pumpAndSettle();
        expect(
          find.byKey(const Key('start-session-params-collapsed')),
          findsOneWidget,
        );
      },
    );

    testWidgets(
      'hides mode switcher when only terminal launchers are available and stays compact on small portrait screen',
      (tester) async {
        final client = FakeRelayClient();
        final controller = await _openStartSheet(
          tester,
          client: client,
          state: connectedState(
            projects: _manyProjects(),
            guiDrivers: const [],
            launchers: _manyLaunchers(),
          ),
          surfaceSize: const Size(360, 640),
        );
        addTearDown(() => tearDownTestApp(tester, controller));

        expect(tester.takeException(), isNull);
        expect(find.byKey(const Key('start-mode-gui')), findsNothing);
        expect(find.byKey(const Key('start-mode-terminal')), findsNothing);

        final paramsRect = tester.getRect(
          find.byKey(const Key('start-session-params-card')),
        );
        final projectListRect = tester.getRect(
          find.byKey(const Key('start-session-project-list')),
        );
        expect(paramsRect.height, lessThanOrEqualTo(92));
        expect(projectListRect.height, greaterThanOrEqualTo(240));
      },
    );

    testWidgets(
      'handles soft keyboard inset while searching without overflow and keeps results tappable',
      (tester) async {
        final client = FakeRelayClient();
        final controller = await _openStartSheet(
          tester,
          client: client,
          state: connectedState(
            projects: _manyProjects(),
            guiDrivers: _manyGuiDrivers(),
            launchers: _manyLaunchers(),
          ),
          surfaceSize: const Size(390, 844),
        );
        addTearDown(() {
          tester.view.resetViewInsets();
          return tearDownTestApp(tester, controller);
        });

        await tester.tap(find.byKey(const Key('start-session-search-toggle')));
        tester.view.viewInsets = const FakeViewPadding(bottom: 280);
        await tester.pumpAndSettle();

        expect(tester.takeException(), isNull);
        expect(
          find.byKey(const Key('start-session-params-collapsed')),
          findsOneWidget,
        );

        await tester.enterText(
          find.byKey(const Key('start-session-search-field')),
          'service-5',
        );
        await tester.pumpAndSettle();

        final hit = find.descendant(
          of: find.byKey(const Key('start-session-project-list')),
          matching: find.text('service-5'),
        );
        expect(hit, findsOneWidget);
        await tester.tap(hit);
        await tester.pumpAndSettle();
        expect(find.text('service-5 · GUI Chat'), findsOneWidget);
      },
    );
  });
}
