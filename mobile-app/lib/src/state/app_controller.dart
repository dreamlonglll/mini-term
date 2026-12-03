import 'dart:async';

import 'package:material_ui/material_ui.dart';

import '../i18n/app_strings.dart';
import '../rust/api.dart';
import '../rust/api/types.dart';
import '../services/local_storage.dart';
import '../ui/widgets/attachment_strip.dart';

/// 全局应用控制器：承接 Rust Core 状态快照流、凭据安全落盘、前后台重连与 UI 偏好。
class AppController extends ChangeNotifier with WidgetsBindingObserver {
  AppController({
    LocalStorageService? storage,
    MobileRelayClient? client,
  })  : _storage = storage ?? LocalStorageService(),
        _client = client ?? MobileRelayClient();

  final LocalStorageService _storage;
  final MobileRelayClient _client;

  StreamSubscription<UiState>? _sub;
  int _lastPersistedRev = 0;
  DateTime? _pausedAt;
  bool _initialized = false;
  bool _disposed = false;

  AppLang _lang = AppLang.zh;
  TermRenderMode _termRenderMode = TermRenderMode.reflow;
  int _termFontSize = LocalStorageService.defaultTermFontSize;
  final ValueNotifier<ThemeMode> themeModeNotifier =
      ValueNotifier<ThemeMode>(ThemeMode.dark);
  UiState _state = const UiState(
    phase: UiPhase.idle,
    rejectReason: null,
    lastError: null,
    currentDesktopKey: null,
    currentDesktopId: null,
    currentDesktopName: null,
    currentRelayDisplay: null,
    establishedDesktopKey: null,
    savedDesktops: [],
    savedDesktopsRev: 0,
    desktopOnline: null,
    supportsHistory: false,
    supportsTerminalView: false,
    supportsInputAssist: false,
    supportsAttachments: false,
    projects: [],
    launchers: [],
    mirror: null,
    starting: null,
    startError: null,
    historyList: null,
    historyPreview: null,
    assist: UiAssistState(files: null, skills: null),
    attachmentsByPane: {},
  );

  bool get initialized => _initialized;
  UiState get state => _state;
  AppLang get lang => _lang;
  AppStrings get strings => AppStrings(_lang);
  ThemeMode get themeMode => themeModeNotifier.value;
  TermRenderMode get termRenderMode => _termRenderMode;
  int get termFontSize => _termFontSize;

  /// 同一台桌面端断线重连 / 下拉刷新期间保持主视图挂载不卸载。
  bool get keepMainView =>
      (_state.phase == UiPhase.connecting ||
          _state.phase == UiPhase.reconnecting) &&
      _state.establishedDesktopKey != null &&
      _state.establishedDesktopKey == _state.currentDesktopKey;

  bool get showMainView => _state.phase == UiPhase.connected || keepMainView;
  bool get linkDown => _state.phase != UiPhase.connected;
  bool get desktopOffline => _state.desktopOnline == false;

  List<UiProject> get activeProjects =>
      _state.projects.where((p) => p.panes.isNotEmpty).toList(growable: false);

  int get totalActivePanes =>
      _state.projects.fold(0, (sum, p) => sum + p.panes.length);

  UiPane? findPane(String paneId) {
    for (final p in _state.projects) {
      for (final pane in p.panes) {
        if (pane.paneId == paneId) return pane;
      }
    }
    return null;
  }

  Future<void> init(Locale systemLocale) async {
    WidgetsBinding.instance.addObserver(this);
    unawaited(cleanupStaleUploadTempFiles());
    final prefs = await _storage.loadPreferences(systemLocale);
    _lang = prefs.lang;
    _termRenderMode = prefs.termRenderMode;
    _termFontSize = prefs.termFontSize;
    themeModeNotifier.value = prefs.themeMode;

    final stored = await _storage.loadDesktops();

    _sub = _client.subscribeState().listen(_onStateUpdate);
    _client.bootstrap(
      savedDesktops: stored.desktops,
      activeDesktopKey: stored.activeDesktopKey,
    );

    _initialized = true;
    notifyListeners();
  }

  void _onStateUpdate(UiState next) {
    if (_disposed) return;
    final prevAttachments = _state.attachmentsByPane;
    _state = next;
    _cleanupRetiredAttachmentTemps(prevAttachments, next.attachmentsByPane);
    if (next.savedDesktopsRev != _lastPersistedRev) {
      _lastPersistedRev = next.savedDesktopsRev;
      unawaited(
        _storage.saveDesktops(next.savedDesktops, next.currentDesktopKey),
      );
    }
    notifyListeners();
  }

  void _cleanupRetiredAttachmentTemps(
    Map<String, List<UiAttachment>> prev,
    Map<String, List<UiAttachment>> next,
  ) {
    if (prev.isEmpty) return;
    final stillInUse = <String>{};
    for (final list in next.values) {
      for (final item in list) {
        if (item.localPath.isNotEmpty) {
          stillInUse.add(item.localPath);
        }
      }
    }
    for (final list in prev.values) {
      for (final item in list) {
        if (item.localPath.isNotEmpty && !stillInUse.contains(item.localPath)) {
          unawaited(deleteManagedUploadTempFile(item.localPath));
        }
      }
    }
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.paused ||
        state == AppLifecycleState.inactive) {
      _pausedAt ??= DateTime.now();
    } else if (state == AppLifecycleState.resumed) {
      final paused = _pausedAt;
      _pausedAt = null;
      if (paused != null) {
        final bgMs = DateTime.now().difference(paused).inMilliseconds;
        _client.onAppResumed(backgroundMs: bgMs);
      }
    }
  }

  Future<void> setLang(AppLang lang) async {
    if (_lang == lang) return;
    _lang = lang;
    notifyListeners();
    await _storage.saveLang(lang);
  }

  Future<void> setThemeMode(ThemeMode mode) async {
    if (themeModeNotifier.value == mode) return;
    themeModeNotifier.value = mode;
    notifyListeners();
    await _storage.saveThemeMode(mode);
  }

  Future<void> setTermRenderMode(TermRenderMode mode) async {
    if (_termRenderMode == mode) return;
    _termRenderMode = mode;
    notifyListeners();
    await _storage.saveTermRenderMode(mode);
  }

  Future<void> stepTermFontSize(int delta) async {
    final next = (_termFontSize + delta).clamp(
      LocalStorageService.minTermFontSize,
      LocalStorageService.maxTermFontSize,
    );
    if (next == _termFontSize) return;
    _termFontSize = next;
    notifyListeners();
    await _storage.saveTermFontSize(next);
  }

  List<UiAttachment> attachmentsForPane(String paneId) {
    if (!_state.supportsAttachments || paneId.isEmpty) return const [];
    return _state.attachmentsByPane[paneId] ?? const [];
  }

  UiParsedLink parsePairingLink(String raw) =>
      parsePairingUrl(rawLink: raw);

  Future<void> pairWithLink(String rawLink) =>
      _client.pairWithLink(rawLink: rawLink);

  void switchDesktop(String desktopKey) =>
      _client.switchDesktop(desktopKey: desktopKey);

  void removeDesktop(String desktopKey) =>
      _client.removeDesktop(desktopKey: desktopKey);

  void retryNow() => _client.retryNow();

  void refreshSessions() => _client.refreshSessions();

  void openMirror(String paneId, String title) =>
      _client.openMirror(paneId: paneId, title: title);

  void closeMirror() => _client.closeMirror();

  void loadOlderMirror() => _client.loadOlderMirror();

  Future<String?> sendCommand(
    String text, {
    List<String> attachments = const [],
  }) =>
      _client.sendCommand(text: text, attachments: attachments);

  Future<bool> answerQuestion({
    required int seq,
    required String questionId,
    required int questionIndex,
    required int optionIndex,
  }) =>
      _client.answerQuestion(
        seq: seq,
        questionId: questionId,
        questionIndex: questionIndex,
        optionIndex: optionIndex,
      );

  void clearCommandReceipt() => _client.clearCommandReceipt();

  void setMirrorViewMode(UiMirrorViewMode mode) =>
      _client.setMirrorViewMode(mode: mode);

  Future<bool> sendTerminalKey(UiTerminalKey key) =>
      _client.sendTerminalKey(key: key);

  Future<bool> renamePane(String paneId, String title) =>
      _client.renamePane(paneId: paneId, title: title);

  Future<bool> startAiSession({
    required String projectId,
    required String projectName,
    required String launcherId,
  }) =>
      _client.startAiSession(
        projectId: projectId,
        projectName: projectName,
        launcherId: launcherId,
      );

  Future<bool> resumeAiSession({
    required String projectId,
    required String projectName,
    required UiHistorySession session,
  }) =>
      _client.resumeAiSession(
        projectId: projectId,
        projectName: projectName,
        session: session,
      );

  void clearStartError() => _client.clearStartError();

  void openProjectHistory(String projectId, String projectName) =>
      _client.openProjectHistory(
        projectId: projectId,
        projectName: projectName,
      );

  void refreshProjectHistory() => _client.refreshProjectHistory();

  void closeProjectHistory() => _client.closeProjectHistory();

  void openHistoryPreview({
    required String projectId,
    required String projectName,
    required UiHistorySession session,
  }) =>
      _client.openHistoryPreview(
        projectId: projectId,
        projectName: projectName,
        session: session,
      );

  void loadOlderHistoryPreview() => _client.loadOlderHistoryPreview();

  void closeHistoryPreview() => _client.closeHistoryPreview();

  void requestProjectFiles(String paneId, String query) =>
      _client.requestProjectFiles(paneId: paneId, query: query);

  void requestProjectSkills(String paneId, {bool force = false}) =>
      _client.requestProjectSkills(paneId: paneId, force: force);

  void addAttachments(String paneId, List<UiUploadFileInput> files) =>
      _client.addAttachments(paneId: paneId, files: files);

  void removeAttachment(String paneId, String id) =>
      _client.removeAttachment(paneId: paneId, id: id);

  void retryAttachment(String paneId, String id) =>
      _client.retryAttachment(paneId: paneId, id: id);

  @override
  void dispose() {
    _disposed = true;
    WidgetsBinding.instance.removeObserver(this);
    unawaited(_sub?.cancel());
    themeModeNotifier.dispose();
    _client.dispose();
    super.dispose();
  }
}
