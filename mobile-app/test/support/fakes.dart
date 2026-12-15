import 'dart:async';

import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:mini_term_mobile/src/app.dart';
import 'package:mini_term_mobile/src/rust/api.dart';
import 'package:mini_term_mobile/src/rust/api/types.dart';
import 'package:mini_term_mobile/src/services/local_storage.dart';
import 'package:mini_term_mobile/src/services/native_bridge.dart';
import 'package:mini_term_mobile/src/services/system_notifier.dart';
import 'package:mini_term_mobile/src/state/app_controller.dart';
import 'package:shared_preferences/shared_preferences.dart';

/// 不加载 Rust 动态库的 [MobileRelayClient] 替身：状态流由测试手动推送，记录配对调用。
class FakeRelayClient implements MobileRelayClient {
  final StreamController<UiState> states = StreamController<UiState>.broadcast();
  final StreamController<int> terminalTicks = StreamController<int>.broadcast();
  final List<String> pairedLinks = [];
  final List<List<UiSavedDesktop>> bootstraps = [];
  final List<UiMirrorViewMode> viewModeCalls = [];
  final List<(String, UiApprovalAction, String?, String?)> approvalCalls = [];
  final List<(String, String, String)> guiSessionCalls = [];
  final List<(String, String, String)> aiSessionCalls = [];
  final List<int> terminalScrollCalls = [];
  final List<int> remoteScrollCalls = [];
  int scrollToBottomCalls = 0;
  int interruptCalls = 0;
  final List<(String, List<String>)> sentCommands = [];
  UiTerminalViewport? fakeViewport;
  UiTerminalViewport? Function(int maxRows)? viewportBuilder;
  String fakeTerminalText = '';

  void push(UiState state) => states.add(state);
  void pushTick(int generation) => terminalTicks.add(generation);

  @override
  Stream<int> subscribeTerminalTicks() => terminalTicks.stream;

  @override
  UiTerminalViewport? terminalViewport({required int maxRows}) =>
      viewportBuilder != null ? viewportBuilder!(maxRows) : fakeViewport;

  @override
  void terminalScroll({required int lines}) {
    terminalScrollCalls.add(lines);
  }

  @override
  void terminalScrollToBottom() {
    scrollToBottomCalls++;
  }

  @override
  String terminalText({required bool reflow}) => fakeTerminalText;

  @override
  Future<bool> sendTerminalScroll({required int lines}) async {
    remoteScrollCalls.add(lines);
    return true;
  }

  @override
  Future<bool> replyApproval({
    required String requestId,
    required UiApprovalAction action,
    String? reason,
    String? suggestionPayload,
  }) async {
    approvalCalls.add((requestId, action, reason, suggestionPayload));
    return true;
  }

  @override
  Future<String?> sendCommand({
    required String text,
    required List<String> attachments,
  }) async {
    sentCommands.add((text, attachments));
    return 'cmd-${sentCommands.length}';
  }

  @override
  Future<bool> interruptSession() async {
    interruptCalls++;
    return true;
  }

  @override
  Future<bool> startAiSession({
    required String projectId,
    required String projectName,
    required String launcherId,
  }) async {
    aiSessionCalls.add((projectId, projectName, launcherId));
    return true;
  }

  @override
  Future<bool> startGuiSession({
    required String projectId,
    required String projectName,
    required String driver,
  }) async {
    guiSessionCalls.add((projectId, projectName, driver));
    return true;
  }

  @override
  void setMirrorViewMode({required UiMirrorViewMode mode}) {
    viewModeCalls.add(mode);
  }

  @override
  Stream<UiState> subscribeState() => states.stream;

  @override
  void bootstrap({
    required List<UiSavedDesktop> savedDesktops,
    String? activeDesktopKey,
  }) {
    bootstraps.add(savedDesktops);
  }

  @override
  Future<void> pairWithLink({required String rawLink}) async {
    pairedLinks.add(rawLink);
  }

  @override
  void closeMirror() {}

  @override
  void loadOlderMirror() {}

  @override
  void clearCommandReceipt() {}

  @override
  void clearStartError() {}

  @override
  void requestProjectFiles({required String paneId, required String query}) {}

  @override
  void requestProjectSkills({required String paneId, required bool force}) {}

  @override
  void dispose() {}

  @override
  bool get isDisposed => false;

  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}

/// 内存版安全存储：可指定前若干次读取抛异常，统计读取次数。
class MemorySecureStorage extends FlutterSecureStorage {
  MemorySecureStorage({Map<String, String>? data, this.failingReads = 0})
      : data = data ?? {};

  final Map<String, String> data;
  int failingReads;
  int readCalls = 0;

  @override
  Future<String?> read({
    required String key,
    AppleOptions? iOptions,
    AndroidOptions? aOptions,
    LinuxOptions? lOptions,
    WebOptions? webOptions,
    AppleOptions? mOptions,
    WindowsOptions? wOptions,
  }) async {
    readCalls++;
    if (failingReads > 0) {
      failingReads--;
      throw Exception('keystore temporarily unavailable');
    }
    return data[key];
  }

  @override
  Future<void> write({
    required String key,
    required String? value,
    AppleOptions? iOptions,
    AndroidOptions? aOptions,
    LinuxOptions? lOptions,
    WebOptions? webOptions,
    AppleOptions? mOptions,
    WindowsOptions? wOptions,
  }) async {
    if (value == null) {
      data.remove(key);
    } else {
      data[key] = value;
    }
  }

  @override
  Future<void> delete({
    required String key,
    AppleOptions? iOptions,
    AndroidOptions? aOptions,
    LinuxOptions? lOptions,
    WebOptions? webOptions,
    AppleOptions? mOptions,
    WindowsOptions? wOptions,
  }) async {
    data.remove(key);
  }
}

/// 测试用的链接解析（替代 Rust `parsePairingUrl`）：
/// `miniterm://<host>[:port]/?desktop=..[&scheme=http]#pair=..&pane=..`。
UiParsedLink fakeParseLink(String raw) {
  final uri = Uri.parse(raw);
  if (uri.scheme != 'miniterm' || uri.host.isEmpty) {
    throw Exception('Invalid URL: unsupported test link');
  }
  final plaintext = uri.queryParameters['scheme'] == 'http';
  final fragment =
      uri.fragment.isEmpty ? const <String, String>{} : Uri.splitQueryString(uri.fragment);
  final host = uri.hasPort ? '${uri.host}:${uri.port}' : uri.host;
  return UiParsedLink(
    relayWsUrl: '${plaintext ? 'ws' : 'wss'}://$host/ws/mobile',
    relayDisplayUrl: host,
    pairingCode: fragment['pair'] ?? uri.queryParameters['pair'],
    desktopId: uri.queryParameters['desktop'],
    paneId: fragment['pane'],
  );
}

AppController buildTestController({
  FakeRelayClient? client,
  String? initialLink,
  MemorySecureStorage? secure,
  Stream<NativeBridgeEvent>? nativeEvents,
  SystemNotifier? notifier,
  NativeAppInfo? appInfo,
}) {
  return AppController(
    storage: LocalStorageService(
      secureStorage: secure ?? MemorySecureStorage(),
      secureReadRetryDelays: const [],
    ),
    client: client ?? FakeRelayClient(),
    readInitialLink: () async => initialLink,
    readNetworkOnline: () async => true,
    readAppInfo: () async => appInfo,
    nativeEvents: nativeEvents ?? const Stream<NativeBridgeEvent>.empty(),
    parseLink: fakeParseLink,
    notifier: notifier,
    autoCheckUpdatesOnInit: false,
  );
}

/// Android 宿主信息（打开系统通知相关逻辑）。
const NativeAppInfo androidAppInfo = NativeAppInfo(
  platform: 'android',
  versionName: '1.0.1',
  versionCode: 2,
  packageName: 'com.miniterm.mini_term_mobile',
  supportedAbis: ['arm64-v8a'],
  updatesDir: '',
  canInstallApk: true,
);

/// 记录每一次原生通知调用的 [SystemNotifier] 替身。
class FakeSystemNotifier implements SystemNotifier {
  FakeSystemNotifier({this.granted = true, this.grantOnRequest = true});

  bool granted;
  bool grantOnRequest;
  bool batteryIgnored = false;
  bool running = false;
  int permissionRequests = 0;
  int settingsOpened = 0;
  int cancelAllCalls = 0;
  final List<({int id, String title, String body, String? link})> shown = [];
  final List<int> cancelled = [];
  final List<String> keepAliveStarts = [];
  final List<String> keepAliveUpdates = [];
  int keepAliveStops = 0;

  @override
  Future<bool> notificationsEnabled() async => granted;

  @override
  Future<bool> requestPermission() async {
    permissionRequests++;
    if (grantOnRequest) granted = true;
    return granted;
  }

  @override
  Future<bool> openNotificationSettings() async {
    settingsOpened++;
    return true;
  }

  @override
  Future<bool> show({
    required int id,
    required String title,
    required String body,
    String? link,
    required String channelName,
    String? channelDescription,
  }) async {
    shown.add((id: id, title: title, body: body, link: link));
    return true;
  }

  @override
  Future<void> cancel(int id) async => cancelled.add(id);

  @override
  Future<void> cancelAll() async => cancelAllCalls++;

  @override
  Future<bool> startKeepAlive({
    required String title,
    required String text,
    required String channelName,
  }) async {
    keepAliveStarts.add(text);
    running = true;
    return true;
  }

  @override
  Future<bool> updateKeepAlive({
    required String title,
    required String text,
  }) async {
    keepAliveUpdates.add(text);
    return running;
  }

  @override
  Future<void> stopKeepAlive() async {
    keepAliveStops++;
    running = false;
  }

  @override
  Future<bool> keepAliveRunning() async => running;

  @override
  Future<bool> ignoringBatteryOptimizations() async => batteryIgnored;

  @override
  Future<bool> requestIgnoreBatteryOptimizations() async => true;
}

UiPaneAlert paneAlert({
  required int seq,
  UiPaneAlertKind kind = UiPaneAlertKind.completion,
  String paneId = 'pane-1',
  String desktopKey = testDesktopKey,
  bool catchUp = false,
}) =>
    UiPaneAlert(
      seq: seq,
      kind: kind,
      desktopKey: desktopKey,
      desktopName: 'Studio',
      projectName: 'api',
      paneId: paneId,
      paneTitle: 'Claude',
      openLink: 'miniterm://open?url=x#pane=$paneId',
      catchUp: catchUp,
    );

/// 拉起完整 App（`MiniTermMobileApp` → `PairingConfirmHost` → `HomeScreen`），等初始化跑完。
Future<AppController> pumpTestApp(
  WidgetTester tester, {
  required FakeRelayClient client,
  String? initialLink,
  MemorySecureStorage? secure,
}) async {
  // 固定界面语言，断言不随宿主机系统语言变化
  SharedPreferences.setMockInitialValues({'mt.mobile.lang': 'en'});
  final controller = buildTestController(
    client: client,
    initialLink: initialLink,
    secure: secure,
  );
  await tester.pumpWidget(MiniTermMobileApp(controller: controller));
  for (var i = 0; i < 5 && !controller.initialized; i++) {
    await tester.pump();
  }
  expect(controller.initialized, isTrue);
  return controller;
}

/// 卸载界面后再释放 controller（顺序反过来会让仍挂载的页面去监听已释放的通知器）。
Future<void> tearDownTestApp(
  WidgetTester tester,
  AppController controller,
) async {
  await tester.pumpWidget(const SizedBox.shrink());
  controller.dispose();
}

const String testRelay = 'wss://relay.example.com/ws/mobile';
const String testDesktopKey = '$testRelay::desk-1';

UiSavedDesktop savedDesktop({
  String relayWsUrl = testRelay,
  String desktopId = 'desk-1',
  String? name = 'Studio',
}) =>
    UiSavedDesktop(
      key: '$relayWsUrl::$desktopId',
      relayWsUrl: relayWsUrl,
      relayDisplayUrl: Uri.parse(relayWsUrl).host,
      desktopId: desktopId,
      desktopName: name,
      credential: 'cred-$desktopId',
      updatedAtMs: 1,
    );

UiMirrorRow messageRow(int key) => UiMirrorRow(
      key: key,
      kind: UiMirrorRowKind.message,
      message: UiMirrorMessage(
        seq: key,
        source: 'assistant',
        content: 'row $key',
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

UiMirrorRow toolsRow(int key) => UiMirrorRow(
      key: key,
      kind: UiMirrorRowKind.tools,
      tools: [
        UiMirrorMessage(
          seq: key,
          source: 'assistant',
          content: 'Read lib/main.dart',
          timestamp: '',
          kind: 'tool',
          questions: const [],
          labels: const [],
          toolName: 'Read',
          toolTarget: 'lib/main.dart',
        ),
        UiMirrorMessage(
          seq: key + 1,
          source: 'assistant',
          content: 'Bash flutter test',
          timestamp: '',
          kind: 'tool',
          questions: const [],
          labels: const [],
          toolName: 'Bash',
          toolTarget: 'flutter test',
        ),
      ],
      questionActive: false,
      questionAnswered: false,
      answeredLabels: const [],
      approvalActive: false,
    );

UiMirrorState mirrorState({
  required List<UiMirrorRow> rows,
  bool rowsUnchanged = false,
  String paneId = 'pane-1',
  String? sessionKind,
  String? driver,
  bool hasMore = false,
  bool loaded = true,
  bool closed = false,
  bool hasActiveQuestion = false,
  bool hasActiveApproval = false,
  UiMirrorViewMode viewMode = UiMirrorViewMode.chat,
  UiTerminalScreen? terminalScreen,
  bool terminalLoaded = false,
  String? pendingCommandId,
}) =>
    UiMirrorState(
      pendingCommandId: pendingCommandId,
      paneId: paneId,
      title: 'Claude',
      sessionKind: sessionKind,
      driver: driver,
      rows: rows,
      rowsUnchanged: rowsUnchanged,
      hasMore: hasMore,
      loaded: loaded,
      loadingOlder: false,
      closed: closed,
      hasActiveQuestion: hasActiveQuestion,
      hasActiveApproval: hasActiveApproval,
      // 每次都是新 Map（模拟 FRB 每次推送重新解码）
      answeredProgress: <int, int>{},
      viewMode: viewMode,
      terminalScreen: terminalScreen,
      terminalLoaded: terminalLoaded,
    );

UiAttachment uploadingAttachment(int sentBytes) => UiAttachment(
      id: 'att-1',
      uploadId: 'up-1',
      name: 'big.bin',
      mime: 'application/octet-stream',
      localPath: '',
      size: 1000,
      sentBytes: sentBytes,
      isImage: false,
      large: false,
      state: UiAttachmentState.uploading,
    );

/// 一份已连接的状态快照。所有列表都是新实例（模拟 FRB 每次推送重新解码出的对象）。
UiState connectedState({
  String paneStatus = 'ai-idle',
  bool needsAttention = false,
  String? paneSessionKind,
  String? paneDriver,
  bool desktopOnline = true,
  bool supportsTerminalView = false,
  bool supportsQuestionBatch = true,
  bool supportsAgentSessions = true,
  bool supportsTerminalStream = false,
  List<UiProject>? projects,
  List<UiLauncher>? launchers,
  List<UiGuiDriver>? guiDrivers,
  UiMirrorState? mirror,
  Map<String, List<UiAttachment>>? attachments,
  UiAssistState? assist,
  List<UiSavedDesktop>? saved,
  List<UiPaneAlert>? alerts,
  UiPhase phase = UiPhase.connected,
}) {
  return UiState(
    phase: phase,
    currentDesktopKey: testDesktopKey,
    currentDesktopId: 'desk-1',
    currentDesktopName: 'Studio',
    currentRelayDisplay: 'relay.example.com',
    establishedDesktopKey: testDesktopKey,
    savedDesktops: saved ?? [savedDesktop()],
    savedDesktopsRev: 0,
    desktopOnline: desktopOnline,
    supportsHistory: true,
    supportsTerminalView: supportsTerminalView,
    supportsInputAssist: true,
    supportsAttachments: true,
    supportsQuestionBatch: supportsQuestionBatch,
    supportsAgentSessions: supportsAgentSessions,
    supportsTerminalStream: supportsTerminalStream,
    projects: projects ??
        [
          UiProject(
            projectId: 'p1',
            name: 'api',
            panes: [
              UiPane(
                paneId: 'pane-1',
                title: 'Claude',
                status: paneStatus,
                needsAttention: needsAttention,
                sessionKind: paneSessionKind,
                driver: paneDriver,
              ),
            ],
            canStartSession: true,
            groupPath: <String>[],
          ),
        ],
    launchers: launchers ?? [UiLauncher(id: 'l1', name: 'Claude Code')],
    guiDrivers: guiDrivers ?? const [],
    mirror: mirror,
    assist: assist ?? UiAssistState(files: null, skills: null),
    attachmentsByPane: attachments ?? <String, List<UiAttachment>>{},
    alerts: alerts ?? <UiPaneAlert>[],
  );
}
