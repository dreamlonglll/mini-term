import 'dart:async';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:material_ui/material_ui.dart';

import '../i18n/app_strings.dart';
import '../rust/api.dart';
import '../rust/api/types.dart';
import '../services/app_updater.dart';
import '../services/local_storage.dart';
import '../services/native_bridge.dart';
import '../services/system_notifier.dart';
import '../ui/widgets/attachment_strip.dart';
import 'pairing_confirm.dart';
import 'pane_notifications.dart';
import 'state_merge.dart';
import 'state_slices.dart';

/// 根据应用生命周期与当前上传/外部选择器状态，判断是否应在回到前台时触发 Rust 探活重连。
///
/// - 处于 `reconnecting` 态时始终立即触发重连（取消退避等待）；
/// - 正在拉起系统相机/相册/文件选择器或已有在途上传且链路本身仍健康时，不因后台超过 30s
///   强拆健康连接，避免中断正在进行的分块上传。
bool shouldNotifyResumeToCore({
  required UiPhase phase,
  required int backgroundMs,
  required bool pausedDuringExternalActivity,
  required bool hasActiveUploads,
}) {
  if (phase == UiPhase.reconnecting) return true;
  if (phase == UiPhase.connected &&
      (pausedDuringExternalActivity || hasActiveUploads)) {
    return false;
  }
  return backgroundMs > 0;
}

/// 全局应用控制器：承接 Rust Core 状态快照流、凭据安全落盘、原生深链与网络感知、前后台重连与 UI 偏好。
class AppController extends ChangeNotifier with WidgetsBindingObserver {
  AppController({
    LocalStorageService? storage,
    MobileRelayClient? client,
    AppUpdaterService? updater,
    Future<String?> Function()? readInitialLink,
    Future<bool> Function()? readNetworkOnline,
    Future<NativeAppInfo?> Function()? readAppInfo,
    Future<bool> Function()? checkInstallPermission,
    Future<bool> Function()? openInstallPermSettings,
    Future<ApkInstallResult> Function(String path)? installApk,
    Stream<NativeBridgeEvent>? nativeEvents,
    UiParsedLink Function(String rawLink)? parseLink,
    SystemNotifier? notifier,
    this.autoCheckUpdatesOnInit = true,
  })  : _storage = storage ?? LocalStorageService(),
        _notifier = notifier ?? const NativeSystemNotifier(),
        _client = client ?? MobileRelayClient(),
        _updater = updater ?? AppUpdaterService(),
        _readInitialLink = readInitialLink ?? NativeBridge.getInitialLink,
        _readNetworkOnline = readNetworkOnline ?? NativeBridge.getNetworkOnline,
        _readAppInfo = readAppInfo ?? NativeBridge.getAppInfo,
        _checkInstallPermission =
            checkInstallPermission ?? NativeBridge.canRequestPackageInstalls,
        _openInstallPermSettings =
            openInstallPermSettings ?? NativeBridge.openInstallPermissionSettings,
        _installApk = installApk ?? NativeBridge.installApk,
        _nativeEventsOverride = nativeEvents,
        _parseLink = parseLink ?? _parseWithCore;

  static UiParsedLink _parseWithCore(String rawLink) =>
      parsePairingUrl(rawLink: rawLink);

  final LocalStorageService _storage;
  final SystemNotifier _notifier;
  final MobileRelayClient _client;
  final AppUpdaterService _updater;
  final Future<String?> Function() _readInitialLink;
  final Future<bool> Function() _readNetworkOnline;
  final Future<NativeAppInfo?> Function() _readAppInfo;
  final Future<bool> Function() _checkInstallPermission;
  final Future<bool> Function() _openInstallPermSettings;
  final Future<ApkInstallResult> Function(String path) _installApk;
  final Stream<NativeBridgeEvent>? _nativeEventsOverride;
  final UiParsedLink Function(String rawLink) _parseLink;
  final bool autoCheckUpdatesOnInit;

  /// 首页专用的切片通知：镜像 / 历史 / 补全 / 附件切片单独变化时不触发（见 [notifyListeners]）。
  final _SliceNotifier _homeNotifier = _SliceNotifier();

  /// 当前挂起、等用户确认的深链配对请求（同一时间至多一份，新链接到达即替换）。
  final ValueNotifier<PairingConfirmRequest?> _pendingPairing =
      ValueNotifier<PairingConfirmRequest?>(null);

  /// 安全存储里读出的桌面列表：核心首帧状态到达之前（冷启动深链）用它判断「新中转」与当前桌面。
  List<UiSavedDesktop> _bootDesktops = const [];
  String? _bootActiveDesktopKey;
  bool _hasCoreState = false;

  StreamSubscription<UiState>? _sub;
  StreamSubscription<NativeBridgeEvent>? _nativeSub;
  Timer? _autoCheckTimer;
  int _lastPersistedRev = 0;
  DateTime? _pausedAt;
  int _externalActivityDepth = 0;
  bool _pausedDuringExternalActivity = false;
  bool _networkOnline = true;
  String? _deepLinkError;
  String? _lastDeepLinkUrl;
  DateTime? _lastDeepLinkAt;
  bool _initialized = false;
  bool _disposed = false;

  AppLang _lang = AppLang.zh;
  TermRenderMode _termRenderMode = TermRenderMode.reflow;
  int _termFontSize = LocalStorageService.defaultTermFontSize;
  bool _includePrerelease = false;
  String? _ignoredUpdateVersion;
  String? _updateDownloadMirror;
  NativeAppInfo _appInfo = const NativeAppInfo(
    platform: 'unknown',
    versionName: '1.0.0',
    versionCode: 1,
    packageName: 'com.miniterm.mini_term_mobile',
    supportedAbis: [],
    updatesDir: '',
    canInstallApk: false,
  );
  UpdateStage _updateStage = const UpdateStageIdle();
  int _updateJobSeq = 0;
  bool _pendingInstallAfterPermission = false;

  // ── 系统通知与后台保持连接（仅 Android） ──
  bool _notifyEnabled = true;
  bool _keepAliveEnabled = false;
  bool _notifyPermissionAsked = false;
  bool? _notificationsGranted;
  bool? _batteryOptimizationIgnored;
  bool _permissionPromptInFlight = false;

  /// 已处理过的最大告警序号（Rust 侧 `UiState.alerts` 是滑动窗口，只挑比它大的）。
  int _lastAlertSeq = 0;

  /// 界面是否在前台（resumed）。`inactive`（拉通知栏、系统弹框）不改变它。
  bool _appForeground = true;

  /// 已请求启动前台服务且尚未停止；与 [_keepAliveText] 一起做「同值不重复调原生」。
  bool _keepAliveActive = false;
  String? _keepAliveText;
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
    supportsQuestionBatch: false,
    supportsAgentSessions: false,
    supportsTerminalStream: false,
    projects: [],
    launchers: [],
    guiDrivers: [],
    mirror: null,
    starting: null,
    startError: null,
    historyList: null,
    historyPreview: null,
    assist: UiAssistState(files: null, skills: null),
    attachmentsByPane: {},
    alerts: [],
  );

  bool get initialized => _initialized;
  UiState get state => _state;
  AppLang get lang => _lang;
  AppStrings get strings => AppStrings(_lang);
  ThemeMode get themeMode => themeModeNotifier.value;
  TermRenderMode get termRenderMode => _termRenderMode;
  int get termFontSize => _termFontSize;
  NativeAppInfo get appInfo => _appInfo;
  String get appVersionLabel =>
      'v${_appInfo.versionName} (${_appInfo.versionCode})';
  UpdateStage get updateStage => _updateStage;
  bool get includePrerelease => _includePrerelease;
  String? get ignoredUpdateVersion => _ignoredUpdateVersion;
  String? get updateDownloadMirror => _updateDownloadMirror;

  /// 本机是否支持系统通知与后台保持连接（目前只做了 Android 原生实现）。
  bool get supportsSystemNotifications => _appInfo.isAndroid;
  bool get notifyEnabled => _notifyEnabled;
  bool get keepAliveEnabled => _keepAliveEnabled;

  /// 系统层面能否弹出通知；`null` = 还没读到。
  bool? get notificationsGranted => _notificationsGranted;

  /// 是否已在电池优化白名单；`null` = 还没读到。
  bool? get batteryOptimizationIgnored => _batteryOptimizationIgnored;

  MobileReleaseInfo? get latestUpdateRelease => switch (_updateStage) {
        UpdateStageAvailable(:final release) => release,
        UpdateStageFetchingChecksum(:final release) => release,
        UpdateStageDownloading(:final release) => release,
        UpdateStageVerifying(:final release) => release,
        UpdateStageReady(:final release) => release,
        UpdateStageFailed(:final release) => release,
        _ => null,
      };

  /// 是否在首页顶部展示更新提示条（发现未忽略的新版本、或正在下载/校验/已就绪）。
  bool get hasVisibleUpdateBanner => switch (_updateStage) {
        UpdateStageAvailable(:final release) =>
          _ignoredUpdateVersion == null ||
              compareSemver(release.version, _ignoredUpdateVersion!) != 0,
        UpdateStageFetchingChecksum() ||
        UpdateStageDownloading() ||
        UpdateStageVerifying() ||
        UpdateStageReady() =>
          true,
        _ => false,
      };

  /// AppBar 设置图标角标（有未忽略的新版本或已下载就绪待安装）。
  bool get hasUpdateBadge => switch (_updateStage) {
        UpdateStageAvailable(:final release) =>
          _ignoredUpdateVersion == null ||
              compareSemver(release.version, _ignoredUpdateVersion!) != 0,
        UpdateStageReady() => true,
        _ => false,
      };

  /// 同一台桌面端断线重连 / 下拉刷新期间保持主视图挂载不卸载。
  bool get keepMainView =>
      (_state.phase == UiPhase.connecting ||
          _state.phase == UiPhase.reconnecting) &&
      _state.establishedDesktopKey != null &&
      _state.establishedDesktopKey == _state.currentDesktopKey;

  bool get showMainView => _state.phase == UiPhase.connected || keepMainView;
  bool get linkDown => _state.phase != UiPhase.connected;
  bool get desktopOffline => _state.desktopOnline == false;
  bool get networkOffline => !_networkOnline;
  String? get deepLinkError => _deepLinkError;

  /// 首页该监听的 Listenable：除状态流里首页切片之外的变化都不会触发它。
  ///
  /// `AppController` 本身仍是完整的 `ChangeNotifier`（每次状态推送都通知），别处照常监听它。
  Listenable get homeListenable => _homeNotifier;

  /// 当前挂起、等用户确认的深链配对请求；由 `PairingConfirmHost` 弹确认框。
  ValueListenable<PairingConfirmRequest?> get pendingPairing => _pendingPairing;

  /// 是否存在仍在排队、传输或落盘中的附件。
  bool get hasActiveUploads {
    for (final list in _state.attachmentsByPane.values) {
      for (final a in list) {
        if (a.state == UiAttachmentState.queued ||
            a.state == UiAttachmentState.uploading ||
            a.state == UiAttachmentState.finalizing) {
          return true;
        }
      }
    }
    return false;
  }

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
    _includePrerelease = prefs.includePrerelease;
    _ignoredUpdateVersion = prefs.ignoredUpdateVersion;
    _updateDownloadMirror = prefs.updateDownloadMirror;
    _notifyEnabled = prefs.notifyEnabled;
    _keepAliveEnabled = prefs.keepAliveEnabled;
    _notifyPermissionAsked = prefs.notifyPermissionAsked;
    themeModeNotifier.value = prefs.themeMode;

    final nativeInfo = await _readAppInfo();
    if (nativeInfo != null) {
      _appInfo = nativeInfo;
    }
    if (_appInfo.updatesDir.isNotEmpty) {
      unawaited(
        cleanupStaleUpdateFiles(
          Directory(_appInfo.updatesDir),
          _appInfo.versionName,
        ),
      );
    }

    final stored = await _storage.loadDesktops();
    _bootDesktops = stored.desktops;
    _bootActiveDesktopKey = stored.activeDesktopKey;
    _networkOnline = await _readNetworkOnline();

    _sub = _client.subscribeState().listen(_onStateUpdate);
    _client.bootstrap(
      savedDesktops: stored.desktops,
      activeDesktopKey: stored.activeDesktopKey,
    );

    _nativeSub = (_nativeEventsOverride ?? NativeBridge.events())
        .listen(_onNativeEvent);

    final initialLink = await _readInitialLink();
    if (initialLink != null && initialLink.isNotEmpty) {
      unawaited(handleIncomingDeepLink(initialLink));
    }

    _initialized = true;
    notifyListeners();

    if (supportsSystemNotifications) {
      unawaited(_refreshNotificationStatus());
      _syncKeepAlive();
    }

    if (autoCheckUpdatesOnInit && _networkOnline) {
      _autoCheckTimer?.cancel();
      _autoCheckTimer = Timer(const Duration(milliseconds: 1500), () {
        if (!_disposed && _networkOnline) {
          unawaited(checkForUpdates(silent: true));
        }
      });
    }
  }

  void _onNativeEvent(NativeBridgeEvent event) {
    if (_disposed) return;
    switch (event) {
      case NativeDeepLinkEvent(:final url):
        unawaited(handleIncomingDeepLink(url));
      case NativeNetworkEvent():
        handleNetworkEvent(event);
    }
  }

  /// 处理系统网络通断与网络切换（Wi-Fi ↔ 蜂窝）：
  /// - 断网时立即通知 UI 展示离线提示条；
  /// - 恢复联网或切换底层网卡时，取消退避立即重连（正在上传且仍在线时不强拆连接）。
  void handleNetworkEvent(NativeNetworkEvent event) {
    if (_disposed) return;
    final wasOffline = !_networkOnline;
    final changed = _networkOnline != event.online;
    _networkOnline = event.online;
    if (changed) {
      notifyListeners();
    }
    if (!event.online) return;
    if (!wasOffline && !event.switched) return;

    if (_state.phase == UiPhase.reconnecting ||
        _state.phase == UiPhase.connecting) {
      _client.retryNow();
    } else if (_state.phase == UiPhase.connected && !hasActiveUploads) {
      _client.refreshSessions();
    }
  }

  /// 处理冷/热启动传入的 `miniterm://` 或中转配对/会话深链。
  ///
  /// 系统深链谁都能触发（Android 过滤器是 BROWSABLE），所以：
  /// - 先解析，解析失败沿用原报错路径；
  /// - 不带配对码：只会切到本机已保存的桌面或报错，直接交给核心（行为不变）；
  /// - 带配对码：只挂起一份 [PairingConfirmRequest]，由界面弹确认框，用户确认后才
  ///   [confirmPendingPairing]；取消即丢弃，不产生任何连接动作。
  ///
  /// 新链接一律以最新为准：挂起中的旧请求被替换（或作废），旧框的确认不会作用到新链接上。
  Future<void> handleIncomingDeepLink(String rawUrl) async {
    if (_disposed) return;
    final trimmed = rawUrl.trim();
    if (trimmed.isEmpty) return;
    final now = DateTime.now();
    if (_lastDeepLinkUrl == trimmed &&
        _lastDeepLinkAt != null &&
        now.difference(_lastDeepLinkAt!).inMilliseconds < 500) {
      return;
    }
    _lastDeepLinkUrl = trimmed;
    _lastDeepLinkAt = now;

    // 同一条链接已经在等用户确认（冷启动 getInitialLink 与热启动事件重复送达等）：沿用现有确认框。
    if (_pendingPairing.value?.rawLink == trimmed) return;

    final UiParsedLink parsed;
    try {
      parsed = _parseLink(trimmed);
    } catch (e) {
      _pendingPairing.value = null;
      _deepLinkError = e.toString();
      notifyListeners();
      return;
    }

    if (pairingLinkNeedsConfirmation(parsed, PairingLinkOrigin.deepLink)) {
      _pendingPairing.value = describePairingLink(trimmed, parsed);
      return;
    }

    _pendingPairing.value = null;
    await _pairWithLinkReportingError(trimmed);
  }

  /// 用户在确认框里点了「确认」。只认当前挂起的那一份请求（按实例同一性）：已被新链接
  /// 替换或已取消的旧请求一律忽略，返回 false。
  Future<bool> confirmPendingPairing(PairingConfirmRequest request) async {
    if (_disposed || !identical(_pendingPairing.value, request)) return false;
    _pendingPairing.value = null;
    await _pairWithLinkReportingError(request.rawLink);
    return true;
  }

  /// 用户取消（或关闭）确认框：丢弃该请求，不产生任何连接动作。旧请求的取消不影响新请求。
  void cancelPendingPairing(PairingConfirmRequest request) {
    if (_disposed || !identical(_pendingPairing.value, request)) return;
    _pendingPairing.value = null;
  }

  /// 为确认框整理链接信息。核心首帧状态还没到（冷启动深链）时，用安全存储里读出的桌面列表
  /// 推断已保存中转与核心即将连接的当前桌面（与核心 bootstrap 同一选法）。
  PairingConfirmRequest describePairingLink(String rawLink, UiParsedLink link) {
    final List<UiSavedDesktop> saved;
    final String? currentKey;
    if (_hasCoreState) {
      saved = _state.savedDesktops;
      currentKey = _state.currentDesktopKey;
    } else {
      saved = _bootDesktops;
      final active = _bootActiveDesktopKey;
      currentKey = (active != null && saved.any((d) => d.key == active))
          ? active
          : (saved.isNotEmpty ? saved.first.key : null);
    }
    return buildPairingConfirmRequest(
      rawLink: rawLink,
      link: link,
      savedDesktops: saved,
      currentDesktopKey: currentKey,
    );
  }

  Future<void> _pairWithLinkReportingError(String rawLink) async {
    try {
      await _client.pairWithLink(rawLink: rawLink);
    } catch (e) {
      if (_disposed) return;
      _deepLinkError = e.toString();
      notifyListeners();
    }
  }

  void clearDeepLinkError() {
    if (_deepLinkError == null) return;
    _deepLinkError = null;
    notifyListeners();
  }

  /// 在拉起系统相机/相册/文件选择器等外部页面期间包裹调用，防止短暂离开界面被误判为长后台断开。
  Future<T> runExternalActivity<T>(Future<T> Function() action) async {
    _externalActivityDepth += 1;
    try {
      return await action();
    } finally {
      _externalActivityDepth =
          (_externalActivityDepth - 1).clamp(0, 1 << 20);
    }
  }

  void _onStateUpdate(UiState raw) {
    if (_disposed) return;
    // Rust 出口会省略与上一份相同的对话行（rowsUnchanged），先接回上一份的同一 List 实例。
    final prev = _state;
    final next = mergeElidedState(prev, raw);
    final prevAttachments = prev.attachmentsByPane;
    _state = next;
    _hasCoreState = true;
    _cleanupRetiredAttachmentTemps(prevAttachments, next.attachmentsByPane);
    if (next.savedDesktopsRev != _lastPersistedRev) {
      _lastPersistedRev = next.savedDesktopsRev;
      unawaited(
        _storage.saveDesktops(next.savedDesktops, next.currentDesktopKey),
      );
    }
    _postNewAlerts(next);
    _clearAlertOfViewedPane(prev, next);
    _maybeAskNotificationPermission(prev, next);
    _syncKeepAlive();
    // 完整通知照发（别处仍监听整个 controller）；首页切片没变时不惊动首页。
    super.notifyListeners();
    if (homeSliceChanged(prev, next)) {
      _homeNotifier.notify();
    }
  }

  /// 非状态流的通知（初始化、偏好、更新进度、网络通断、深链报错）首页都可能展示，
  /// 一律同时转发给 [homeListenable]；状态流推送走 [_onStateUpdate]，按首页切片裁剪。
  @override
  void notifyListeners() {
    super.notifyListeners();
    _homeNotifier.notify();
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
    // 通知口径：只有 resumed 算「人在看」；detached（Activity 被划掉、引擎仍由前台服务保活）同后台。
    if (state == AppLifecycleState.resumed) {
      _appForeground = true;
      _onForegroundForNotifications();
    } else if (state == AppLifecycleState.paused ||
        state == AppLifecycleState.hidden ||
        state == AppLifecycleState.detached) {
      _appForeground = false;
    }

    // 仅在真正切入后台（paused / hidden）时计时；拉通知栏、系统弹窗等短暂 inactive 不视为后台断开。
    if (state == AppLifecycleState.paused ||
        state == AppLifecycleState.hidden) {
      _pausedAt ??= DateTime.now();
      if (_externalActivityDepth > 0) {
        _pausedDuringExternalActivity = true;
      }
    } else if (state == AppLifecycleState.resumed) {
      final paused = _pausedAt;
      final duringExternal = _pausedDuringExternalActivity;
      _pausedAt = null;
      _pausedDuringExternalActivity = false;
      if (paused != null) {
        final bgMs = DateTime.now().difference(paused).inMilliseconds;
        if (shouldNotifyResumeToCore(
          phase: _state.phase,
          backgroundMs: bgMs,
          pausedDuringExternalActivity: duringExternal,
          hasActiveUploads: hasActiveUploads,
        )) {
          _client.onAppResumed(backgroundMs: bgMs);
        }
      }
      if (_pendingInstallAfterPermission) {
        _pendingInstallAfterPermission = false;
        unawaited(_resumeInstallAfterPermissionReturn());
      }
    }
  }

  // ── 系统通知与后台保持连接 ──────────────────────────────

  /// 把状态里新出现的告警弹成系统通知（判据见 [shouldPostAlert]）。
  void _postNewAlerts(UiState next) {
    final fresh = newAlertsSince(next.alerts, _lastAlertSeq);
    if (fresh.isEmpty) return;
    _lastAlertSeq = fresh.last.seq;
    if (!supportsSystemNotifications) return;
    final s = strings;
    for (final alert in fresh) {
      if (!shouldPostAlert(
        alert: alert,
        notificationsEnabled: _notifyEnabled,
        appInForeground: _appForeground,
        currentDesktopKey: next.currentDesktopKey,
        viewingPaneId: next.mirror?.paneId,
      )) {
        continue;
      }
      unawaited(
        _notifier.show(
          id: alertNotificationId(alert.desktopKey, alert.paneId),
          title: s.alertTitle(alert.kind, alert.paneTitle),
          body: s.alertBody(alert.kind, alert.projectName, alert.desktopName),
          link: alert.openLink,
          channelName: s.alertChannelName,
          channelDescription: s.alertChannelDescription,
        ),
      );
    }
  }

  /// 进了某个会话的镜像页（点通知进来或自己点进来）：那条会话的通知已经没有意义，撤掉。
  void _clearAlertOfViewedPane(UiState prev, UiState next) {
    if (!supportsSystemNotifications || !_appForeground) return;
    final paneId = next.mirror?.paneId;
    final key = next.currentDesktopKey;
    if (paneId == null || key == null) return;
    if (prev.mirror?.paneId == paneId && prev.currentDesktopKey == key) return;
    unawaited(_notifier.cancel(alertNotificationId(key, paneId)));
  }

  /// 首次连上桌面时（此时用户刚完成配对、最能理解为什么要通知权限）自动申请一次；之后只走设置页。
  void _maybeAskNotificationPermission(UiState prev, UiState next) {
    if (!supportsSystemNotifications ||
        !_notifyEnabled ||
        _notifyPermissionAsked ||
        !_appForeground) {
      return;
    }
    if (next.phase != UiPhase.connected || prev.phase == UiPhase.connected) {
      return;
    }
    _notifyPermissionAsked = true;
    unawaited(_storage.saveNotifyPermissionAsked(true));
    unawaited(requestNotificationPermission(openSettingsIfDenied: false));
  }

  void _onForegroundForNotifications() {
    if (!supportsSystemNotifications || _disposed) return;
    // 用户可能刚从系统设置里改了通知权限 / 电池优化
    unawaited(_refreshNotificationStatus());
    unawaited(_verifyKeepAliveRunning());
    final paneId = _state.mirror?.paneId;
    final key = _state.currentDesktopKey;
    if (paneId != null && key != null) {
      unawaited(_notifier.cancel(alertNotificationId(key, paneId)));
    }
  }

  Future<void> _refreshNotificationStatus() async {
    if (!supportsSystemNotifications) return;
    final granted = await _notifier.notificationsEnabled();
    final battery = await _notifier.ignoringBatteryOptimizations();
    if (_disposed) return;
    if (granted != _notificationsGranted ||
        battery != _batteryOptimizationIgnored) {
      _notificationsGranted = granted;
      _batteryOptimizationIgnored = battery;
      notifyListeners();
    }
  }

  /// 前台服务可能被系统 / 用户停掉（进程还在）：回到前台时核对一次，不在跑就重新拉起。
  Future<void> _verifyKeepAliveRunning() async {
    if (!_keepAliveActive) {
      _syncKeepAlive();
      return;
    }
    final running = await _notifier.keepAliveRunning();
    if (_disposed || running) return;
    _keepAliveActive = false;
    _keepAliveText = null;
    _syncKeepAlive();
  }

  /// 「后台保持连接」期望态与实际态对齐：开着且有一台要连的桌面 → 跑；否则停。
  ///
  /// Android 12+ 不允许后台启动前台服务，所以只在界面位于前台时启动（回到前台会再调一次）；
  /// 运行中只在文案变了时更新常驻通知。
  void _syncKeepAlive({bool force = false}) {
    if (!supportsSystemNotifications || _disposed) return;
    final phase = _state.phase;
    final want = _keepAliveEnabled &&
        _state.currentDesktopKey != null &&
        _state.savedDesktops.isNotEmpty &&
        phase != UiPhase.idle &&
        phase != UiPhase.revoked &&
        phase != UiPhase.rejected;
    if (!want) {
      if (_keepAliveActive) {
        _keepAliveActive = false;
        _keepAliveText = null;
        unawaited(_notifier.stopKeepAlive());
      }
      return;
    }
    final s = strings;
    final linkPhase = phase == UiPhase.connected
        ? (_state.desktopOnline == false ? 'offline' : 'connected')
        : 'connecting';
    final text = s.keepAliveText(linkPhase, _state.currentDesktopName);
    if (!_keepAliveActive) {
      if (!_appForeground) return;
      _keepAliveActive = true;
      _keepAliveText = text;
      unawaited(
        _notifier
            .startKeepAlive(
          title: s.keepAliveTitle,
          text: text,
          channelName: s.keepAliveChannelName,
        )
            .then((ok) {
          if (!ok && !_disposed) {
            _keepAliveActive = false;
            _keepAliveText = null;
          }
        }),
      );
      return;
    }
    if (force || text != _keepAliveText) {
      _keepAliveText = text;
      unawaited(_notifier.updateKeepAlive(title: s.keepAliveTitle, text: text));
    }
  }

  /// 通知总开关。打开时顺手申请权限（不跳设置页），关掉时撤掉已弹出的告警。
  Future<void> setNotifyEnabled(bool value) async {
    if (_notifyEnabled == value) return;
    _notifyEnabled = value;
    notifyListeners();
    await _storage.saveNotifyEnabled(value);
    if (!supportsSystemNotifications || _disposed) return;
    if (value) {
      if (_notificationsGranted != true) {
        await requestNotificationPermission(openSettingsIfDenied: false);
      }
    } else {
      await _notifier.cancelAll();
    }
  }

  /// 「后台保持连接」开关。打开时一并确保通知权限（常驻通知要能显示）。
  Future<void> setKeepAliveEnabled(bool value) async {
    if (_keepAliveEnabled == value) return;
    _keepAliveEnabled = value;
    notifyListeners();
    await _storage.saveKeepAliveEnabled(value);
    if (_disposed) return;
    if (value && supportsSystemNotifications && _notificationsGranted != true) {
      await requestNotificationPermission(openSettingsIfDenied: false);
    }
    _syncKeepAlive(force: true);
  }

  /// 申请通知权限；被拒（或已被设为不再询问）且 [openSettingsIfDenied] 时跳系统通知设置页。
  /// 从设置页回来后由回到前台的 [_refreshNotificationStatus] 读到最新结果。
  Future<void> requestNotificationPermission({
    bool openSettingsIfDenied = true,
  }) async {
    if (!supportsSystemNotifications || _permissionPromptInFlight) return;
    _permissionPromptInFlight = true;
    try {
      final granted = await runExternalActivity(_notifier.requestPermission);
      if (_disposed) return;
      if (granted != _notificationsGranted) {
        _notificationsGranted = granted;
        notifyListeners();
      }
      if (!granted && openSettingsIfDenied) {
        await runExternalActivity(_notifier.openNotificationSettings);
      }
    } finally {
      _permissionPromptInFlight = false;
    }
  }

  /// 引导把本 App 加入电池优化白名单（回到前台时重新读取结果）。
  Future<void> requestIgnoreBatteryOptimizations() async {
    if (!supportsSystemNotifications) return;
    await runExternalActivity(_notifier.requestIgnoreBatteryOptimizations);
  }

  Future<void> _resumeInstallAfterPermissionReturn() async {
    final stage = _updateStage;
    if (_disposed || stage is! UpdateStageReady) return;
    final granted = await _checkInstallPermission();
    if (_disposed || _updateStage is! UpdateStageReady) return;
    if (granted) {
      _updateStage = UpdateStageReady(
        release: stage.release,
        asset: stage.asset,
        filePath: stage.filePath,
        needsInstallPermission: false,
      );
      notifyListeners();
      await installReadyUpdate();
    }
  }

  /// 检查独立移动端 `mobile-v*` 更新。
  /// - `silent = true`（启动自动检查）：正在下载/已就绪时不打扰；网络出错不展示红错。
  /// - `silent = false`（用户手动点检查）：清空旧忽略屏蔽，明确反馈检查结果。
  Future<void> checkForUpdates({bool silent = false}) async {
    if (_disposed) return;
    if (_updateStage is UpdateStageFetchingChecksum ||
        _updateStage is UpdateStageDownloading ||
        _updateStage is UpdateStageVerifying ||
        _updateStage is UpdateStageChecking) {
      return;
    }
    if (silent && _updateStage is UpdateStageReady) {
      return;
    }
    if (!silent) {
      _updateStage = const UpdateStageChecking();
      notifyListeners();
    }

    final res = await _updater.checkForUpdates(
      currentVersion: _appInfo.versionName,
      includePrerelease: _includePrerelease,
      supportedAbis: _appInfo.supportedAbis,
      canInstallApk: _appInfo.canInstallApk,
    );
    if (_disposed) return;
    // 检查期间若已有下载任务启动，不覆盖其进度状态
    if (_updateStage is UpdateStageFetchingChecksum ||
        _updateStage is UpdateStageDownloading ||
        _updateStage is UpdateStageVerifying) {
      return;
    }

    if (res.error != null) {
      if (!silent) {
        _updateStage = UpdateStageFailed(error: res.error!);
        notifyListeners();
      }
      return;
    }

    final release = res.latestRelease;
    if (release == null) {
      if (!silent) {
        _updateStage = UpdateStageUpToDate(checkedAt: DateTime.now());
        notifyListeners();
      }
      return;
    }

    // 若用户主动手动检查，则解除对该版本的隐藏，方便重新下载
    if (!silent &&
        _ignoredUpdateVersion != null &&
        compareSemver(release.version, _ignoredUpdateVersion!) == 0) {
      _ignoredUpdateVersion = null;
      unawaited(_storage.saveIgnoredUpdateVersion(null));
    }

    // 若当前已有同版本 Ready 文件在磁盘上，保持 Ready
    final prev = _updateStage;
    if (prev is UpdateStageReady &&
        compareSemver(prev.release.version, release.version) == 0 &&
        await File(prev.filePath).exists()) {
      return;
    }

    _updateStage = UpdateStageAvailable(
      release: release,
      matchedAsset: res.matchedAsset,
    );
    notifyListeners();
  }

  /// 开始下载当前发现的新版本 APK，并在校验通过后进入 `UpdateStageReady`。
  Future<void> startUpdateDownload({bool forceRedownload = false}) async {
    if (_disposed) return;
    final MobileReleaseInfo? release;
    final MobileReleaseAsset? asset;
    switch (_updateStage) {
      case UpdateStageAvailable(release: final r, matchedAsset: final a):
        release = r;
        asset = a;
      case UpdateStageFailed(release: final r, asset: final a):
        release = r;
        asset = a;
      case UpdateStageReady(release: final r, asset: final a, :final filePath):
        if (!forceRedownload && await File(filePath).exists()) {
          return;
        }
        if (forceRedownload) {
          try {
            await File(filePath).delete();
          } catch (_) {}
        }
        release = r;
        asset = a;
      case UpdateStageFetchingChecksum() ||
          UpdateStageDownloading() ||
          UpdateStageVerifying():
        return;
      default:
        return;
    }

    if (release == null) return;
    if (!_appInfo.canInstallApk) {
      _updateStage = UpdateStageFailed(
        error: const UpdateError(UpdateErrorKind.unsupportedPlatform),
        release: release,
      );
      notifyListeners();
      return;
    }
    if (asset == null) {
      _updateStage = UpdateStageFailed(
        error: const UpdateError(UpdateErrorKind.assetMissing),
        release: release,
      );
      notifyListeners();
      return;
    }

    _updateJobSeq += 1;
    final jobSeq = _updateJobSeq;
    _updateStage = asset.sha256 != null
        ? UpdateStageDownloading(
            release: release,
            asset: asset,
            received: 0,
            total: asset.size,
          )
        : UpdateStageFetchingChecksum(release: release, asset: asset);
    notifyListeners();

    final res = await _updater.downloadApk(
      release: release,
      asset: asset,
      updatesDirPath: _appInfo.updatesDir,
      downloadTemplate: _updateDownloadMirror,
      onStage: (stage) {
        if (_disposed || jobSeq != _updateJobSeq) return;
        _updateStage = stage;
        notifyListeners();
      },
      isCancelled: () => _disposed || jobSeq != _updateJobSeq,
    );

    if (_disposed || jobSeq != _updateJobSeq || res.cancelled) return;
    if (res.error != null || res.filePath == null) {
      _updateStage = UpdateStageFailed(
        error: res.error ?? const UpdateError(UpdateErrorKind.network),
        release: release,
        asset: asset,
      );
      notifyListeners();
      return;
    }

    final hasPerm = await _checkInstallPermission();
    if (_disposed || jobSeq != _updateJobSeq) return;
    _updateStage = UpdateStageReady(
      release: release,
      asset: asset,
      filePath: res.filePath!,
      needsInstallPermission: !hasPerm,
    );
    notifyListeners();
  }

  /// 取消当前正在进行的更新下载，回退到可下载状态。
  void cancelUpdateDownload() {
    final stage = _updateStage;
    MobileReleaseInfo? release;
    MobileReleaseAsset? asset;
    if (stage is UpdateStageFetchingChecksum) {
      release = stage.release;
      asset = stage.asset;
    } else if (stage is UpdateStageDownloading) {
      release = stage.release;
      asset = stage.asset;
    } else if (stage is UpdateStageVerifying) {
      release = stage.release;
      asset = stage.asset;
    } else {
      return;
    }
    _updateJobSeq += 1;
    _updateStage = UpdateStageAvailable(release: release, matchedAsset: asset);
    notifyListeners();
  }

  /// 忽略当前版本提醒（隐藏首页提示条和角标，仍可在设置页手动检查）。
  Future<void> ignoreUpdateVersion(String version) async {
    _ignoredUpdateVersion = version.trim();
    notifyListeners();
    await _storage.saveIgnoredUpdateVersion(_ignoredUpdateVersion);
  }

  /// 切换是否接收预发布版本（`mobile-v*-beta` 等）。
  Future<void> setIncludePrerelease(bool value) async {
    if (_includePrerelease == value) return;
    _includePrerelease = value;
    notifyListeners();
    await _storage.saveIncludePrerelease(value);
  }

  /// 设置或清空自定义下载镜像模板；变更后将已有下载失败状态重置为可重试。
  Future<bool> setUpdateDownloadMirror(String? rawTemplate) async {
    final trimmed = rawTemplate?.trim() ?? '';
    if (trimmed.isNotEmpty && !isValidDownloadTemplate(trimmed)) {
      return false;
    }
    final next = trimmed.isEmpty ? null : trimmed;
    if (_updateDownloadMirror != next) {
      _updateDownloadMirror = next;
      final stage = _updateStage;
      if (stage is UpdateStageFailed && stage.release != null) {
        _updateStage = UpdateStageAvailable(
          release: stage.release!,
          matchedAsset: stage.asset,
        );
      }
      notifyListeners();
      await _storage.saveUpdateDownloadMirror(next);
    }
    return true;
  }

  /// 拉起系统安装器完成覆盖升级并重启（Android 首次缺少未知来源安装权限时自动跳转授权页，
  /// 授权返回应用后自动续接安装）。
  Future<ApkInstallResult> installReadyUpdate() async {
    final stage = _updateStage;
    if (stage is! UpdateStageReady) {
      return const ApkInstallResult(
        status: ApkInstallStatus.missing,
        message: 'No ready update package',
      );
    }

    final result = await runExternalActivity(() => _installApk(stage.filePath));
    if (_disposed) return result;

    switch (result.status) {
      case ApkInstallStatus.launched:
        _updateStage = UpdateStageReady(
          release: stage.release,
          asset: stage.asset,
          filePath: stage.filePath,
          needsInstallPermission: false,
        );
        notifyListeners();
      case ApkInstallStatus.needsPermission:
        _pendingInstallAfterPermission = true;
        _updateStage = UpdateStageReady(
          release: stage.release,
          asset: stage.asset,
          filePath: stage.filePath,
          needsInstallPermission: true,
        );
        notifyListeners();
        await runExternalActivity(_openInstallPermSettings);
      case ApkInstallStatus.missing || ApkInstallStatus.invalidPath:
        _updateStage = UpdateStageFailed(
          error: UpdateError(UpdateErrorKind.io, detail: result.message),
          release: stage.release,
          asset: stage.asset,
        );
        notifyListeners();
      case ApkInstallStatus.invalidApk:
        try {
          await File(stage.filePath).delete();
        } catch (_) {}
        _updateStage = UpdateStageFailed(
          error: const UpdateError(UpdateErrorKind.invalidApk),
          release: stage.release,
          asset: stage.asset,
        );
        notifyListeners();
      case ApkInstallStatus.packageMismatch:
        try {
          await File(stage.filePath).delete();
        } catch (_) {}
        _updateStage = UpdateStageFailed(
          error: const UpdateError(UpdateErrorKind.packageMismatch),
          release: stage.release,
          asset: stage.asset,
        );
        notifyListeners();
      case ApkInstallStatus.unsupported:
        _updateStage = UpdateStageFailed(
          error: const UpdateError(UpdateErrorKind.unsupportedPlatform),
          release: stage.release,
          asset: stage.asset,
        );
        notifyListeners();
      case ApkInstallStatus.launchFailed:
        _updateStage = UpdateStageFailed(
          error: UpdateError(UpdateErrorKind.launchFailed, detail: result.message),
          release: stage.release,
          asset: stage.asset,
        );
        notifyListeners();
    }
    return result;
  }

  Future<void> setLang(AppLang lang) async {
    if (_lang == lang) return;
    _lang = lang;
    notifyListeners();
    // 常驻通知的文案跟着界面语言走
    _syncKeepAlive(force: true);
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

  UiParsedLink parsePairingLink(String raw) => _parseLink(raw);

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

  Future<bool> answerQuestionBatch({
    required int seq,
    required String questionId,
    required List<UiQuestionAnswerItem> answers,
  }) =>
      _client.answerQuestionBatch(
        seq: seq,
        questionId: questionId,
        answers: answers,
      );

  Future<bool> replyApproval({
    required String requestId,
    required UiApprovalAction action,
    String? reason,
    String? suggestionPayload,
  }) =>
      _client.replyApproval(
        requestId: requestId,
        action: action,
        reason: reason,
        suggestionPayload: suggestionPayload,
      );

  Future<bool> interruptSession() => _client.interruptSession();

  void clearCommandReceipt() => _client.clearCommandReceipt();

  void setMirrorViewMode(UiMirrorViewMode mode) =>
      _client.setMirrorViewMode(mode: mode);

  Future<bool> sendTerminalKey(UiTerminalKey key) =>
      _client.sendTerminalKey(key: key);

  Stream<int> subscribeTerminalTicks() => _client.subscribeTerminalTicks();

  UiTerminalViewport? terminalViewport(int maxRows) =>
      _client.terminalViewport(maxRows: maxRows);

  void terminalScroll(int lines) => _client.terminalScroll(lines: lines);

  void terminalScrollToBottom() => _client.terminalScrollToBottom();

  String terminalText({required bool reflow}) =>
      _client.terminalText(reflow: reflow);

  Future<bool> sendTerminalScroll(int lines) =>
      _client.sendTerminalScroll(lines: lines);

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

  Future<bool> startGuiSession({
    required String projectId,
    required String projectName,
    required String driver,
  }) =>
      _client.startGuiSession(
        projectId: projectId,
        projectName: projectName,
        driver: driver,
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
    _updateJobSeq += 1;
    _autoCheckTimer?.cancel();
    WidgetsBinding.instance.removeObserver(this);
    unawaited(_nativeSub?.cancel());
    unawaited(_sub?.cancel());
    themeModeNotifier.dispose();
    _pendingPairing.dispose();
    _homeNotifier.dispose();
    _client.dispose();
    super.dispose();
  }
}

/// 可从外部触发通知的 [ChangeNotifier]（`notifyListeners` 是 protected）。
class _SliceNotifier extends ChangeNotifier {
  void notify() => notifyListeners();
}
