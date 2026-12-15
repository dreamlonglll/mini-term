import '../rust/api/types.dart';
import '../services/app_updater.dart';

enum AppLang { zh, en }

/// 中/英双语文案（与桌面端及 PWA 术语表保持一致）。
class AppStrings {
  const AppStrings(this.lang);

  final AppLang lang;

  bool get isZh => lang == AppLang.zh;

  String get appName => isZh ? 'mini-term' : 'mini-term';
  String get appSubtitle => isZh ? '原生移动控制台' : 'Native Mobile Companion';

  // ── 配对与连接状态 ──
  String get scanQrAction => isZh ? '扫描二维码配对' : 'Scan Pairing QR';
  String get pasteLinkAction => isZh ? '粘贴配对链接' : 'Paste Pairing Link';
  String get scanHint => isZh
      ? '打开桌面端 mini-term 的「移动端」面板生成二维码，使用本 App 扫码或粘贴配对链接即可连接。'
      : 'Open the "Mobile" panel in desktop mini-term to generate a QR code, then scan it or paste the pairing link.';
  String get pasteLinkTitle => isZh ? '粘贴配对链接' : 'Paste Pairing Link';
  String get pasteLinkPlaceholder =>
      isZh ? 'https://relay.example.com/?desktop=...#pair=...' : 'https://relay.example.com/?desktop=...#pair=...';
  String get pasteFromClipboard => isZh ? '从剪贴板粘贴' : 'Paste from clipboard';
  String get connectAction => isZh ? '配对并连接' : 'Pair & Connect';
  String get scanTitle => isZh ? '扫描桌面端二维码' : 'Scan Desktop QR Code';
  String get scanOverlayHint => isZh ? '将桌面端 mini-term 的配对二维码对准取景框' : 'Align the desktop mini-term pairing QR inside the frame';
  String get cameraPermissionDenied =>
      isZh ? '需要相机权限才能扫码，您也可以改用「粘贴配对链接」。' : 'Camera permission is required to scan QR codes. You can also paste the pairing link.';

  String get pairing => isZh ? '正在配对…' : 'Pairing…';
  String get connecting => isZh ? '正在连接中转…' : 'Connecting…';
  String get reconnecting => isZh ? '正在重新连接…' : 'Reconnecting…';
  String get syncing => isZh ? '正在同步最新状态…' : 'Syncing latest state…';
  String get retryNow => isZh ? '立即重试' : 'Retry now';
  String get networkOfflineBanner => isZh
      ? '当前无网络连接，恢复联网后将自动重连'
      : 'No internet connection — will reconnect automatically';
  String get networkOfflineShort => isZh ? '当前无网络连接' : 'No internet connection';
  String get deepLinkFailedPrefix => isZh ? '无法打开链接：' : 'Could not open link: ';

  // ── 配对确认（深链 / 明文扫码）与加密提示 ──
  String get pairConfirmTitle => isZh ? '与这台桌面端配对？' : 'Pair with this desktop?';
  String get connectConfirmTitle => isZh ? '连接这个中转服务器？' : 'Connect to this relay?';
  String get pairConfirmIntro => isZh
      ? '有链接请求本 App 与下面的中转服务器配对。只有在你刚刚于桌面端 mini-term 生成这个二维码或链接时才确认：配对后，你发出的指令和上传的附件都会经过这个中转。'
      : 'A link is asking this app to pair with the relay below. Only confirm if you just generated this QR code or link in desktop mini-term — after pairing, your commands and attachments go through this relay.';
  String get connectConfirmIntro => isZh
      ? '扫到的链接会让本 App 连接下面的中转服务器，请核对地址。'
      : 'The scanned link will connect this app to the relay below. Check the address.';
  String get pairConfirmRelayLabel => isZh ? '中转地址' : 'Relay';
  String get pairConfirmDesktopLabel => isZh ? '桌面标识' : 'Desktop ID';
  String get relayEncrypted => isZh ? '加密连接（wss://）' : 'Encrypted (wss://)';
  String get relayPlaintext => isZh ? '未加密（ws:// 明文）' : 'Not encrypted (ws://)';
  String get pairConfirmNewRelay => isZh
      ? '这是一个新的中转服务器：本机已配对的桌面端都不在这个地址上。'
      : 'This is a new relay server — none of your paired desktops use this address.';
  String get plaintextRelayWarning => isZh
      ? '明文连接：配对凭证以及之后的指令、附件都会以明文传输，同一网络中的他人可以窃听或篡改。仅建议在可信的局域网内使用。'
      : 'Unencrypted connection: the pairing credential and all later commands and attachments are sent in plain text and can be read or altered by others on the network. Only use this on a trusted local network.';
  String pairConfirmLeaveCurrent(String desktopLabel) => isZh
      ? '确认后将离开当前连接的桌面端「$desktopLabel」，改连这个中转。'
      : 'Confirming will leave the current desktop "$desktopLabel" and switch to this relay.';
  String get pairConfirmAction => isZh ? '确认配对' : 'Pair';
  String get connectConfirmAction => isZh ? '确认连接' : 'Connect';
  String get scanDeclinedHint => isZh
      ? '已取消该链接，可对准其他二维码重新扫描'
      : 'Cancelled — point the camera at another QR code';

  String get revokedTitle => isZh ? '配对已失效，请重新扫码' : 'Pairing revoked';
  String get revokedHint => isZh
      ? '新设备完成了配对，或桌面端重置了配对。请在桌面端重新生成二维码。'
      : 'Another device paired or the desktop reset pairing. Generate a new QR code on your desktop.';

  String rejectMessage(String code) {
    switch (code) {
      case 'invalidPairingCode':
        return isZh
            ? '配对码无效或已过期，请在桌面端重新生成二维码'
            : 'Pairing code invalid or expired — generate a new QR code on desktop.';
      case 'invalidCredential':
        return isZh
            ? '凭证已失效，请重新扫码配对'
            : 'Credential expired or revoked — scan again to pair.';
      case 'versionMismatch':
        return isZh
            ? '协议版本不匹配，请升级 mini-term 与中转服务器'
            : 'Protocol version mismatch — upgrade mini-term and relay server.';
      default:
        return isZh
            ? '缺少有效配对信息，请重新扫码或粘贴配对链接'
            : 'Missing auth info — scan the QR code or paste a pairing link.';
    }
  }

  // ── 多桌面端切换 ──
  String get desktopsTitle => isZh ? '已配对的桌面端' : 'Paired Desktops';
  String get defaultDesktopName => isZh ? '桌面端' : 'Desktop';
  String get addDesktop => isZh ? '添加新桌面端' : 'Add Desktop';
  String get removeDesktop => isZh ? '从本机移除' : 'Remove';
  String get removeDesktopConfirmTitle => isZh ? '移除此桌面端？' : 'Remove this desktop?';
  String get removeDesktopConfirmBody => isZh
      ? '只会清除本机保存的凭证，不会影响桌面端运行中的会话。'
      : 'This only removes the credential stored on this phone.';
  String get switchOtherDesktop => isZh ? '切换到其他已配对桌面端' : 'Switch to another desktop';
  String get desktopsEmpty => isZh ? '还没有已配对的桌面端。' : 'No paired desktops yet.';
  String get desktopsHint => isZh
      ? '支持同时配对多台中转服务器下的多台电脑，点击即可秒切；每台电脑同时绑定一部手机。'
      : 'Pair desktops across one or multiple relays and switch instantly. Each desktop stays paired to one phone at a time.';

  // ── 通用按钮与设置 ──
  String get cancel => isZh ? '取消' : 'Cancel';
  String get confirm => isZh ? '确定' : 'Confirm';
  String get close => isZh ? '关闭' : 'Close';
  String get copy => isZh ? '复制' : 'Copy';
  String get copied => isZh ? '已复制' : 'Copied';
  String get selectTextTitle => isZh ? '选择文本' : 'Select Text';
  String get copyAll => isZh ? '复制全文' : 'Copy all';
  String get openLinkFailedCopied =>
      isZh ? '无法直接打开链接，已复制到剪贴板' : 'Could not open link — copied to clipboard';
  String get settingsTitle => isZh ? '偏好设置' : 'Preferences';
  String get languageLabel => isZh ? '界面语言' : 'Language';
  String get themeLabel => isZh ? '外观主题' : 'Theme';
  String get themeSystem => isZh ? '跟随系统' : 'System';
  String get themeDark => isZh ? '暗色' : 'Dark';
  String get themeLight => isZh ? '亮色' : 'Light';

  // ── 系统通知与后台保持连接 ──
  String get notificationsSectionTitle => isZh ? '通知' : 'Notifications';
  String get notifyEnabledLabel => isZh ? 'AI 任务通知' : 'AI task notifications';
  String get notifyEnabledHint => isZh
      ? 'AI 任务完成、或停下来等你确认 / 回答时发系统通知，点开直达该会话'
      : 'Notify when an AI task finishes or stops to wait for your approval or answer; tap to open the session';
  String get notifyPermissionMissing => isZh
      ? '系统通知权限未开启，收不到通知'
      : 'Notification permission is off — notifications cannot be shown';
  String get notifyPermissionAction => isZh ? '去开启' : 'Enable';
  String get keepAliveLabel => isZh ? '后台保持连接' : 'Stay connected in background';
  String get keepAliveHint => isZh
      ? '通知栏常驻一条「保持连接」，锁屏或从最近任务划掉后仍能收到通知；会增加少量耗电。关闭时只在 App 未被系统冻结前能收到'
      : 'Keeps a persistent notification so alerts still arrive when locked or swiped away from recents; uses a little more battery. When off, alerts only arrive until the system suspends the app';
  String get batteryOptimizationHint => isZh
      ? '建议允许本 App 忽略电池优化，部分系统（MIUI / ColorOS / EMUI 等）还需在系统设置里允许自启动与后台运行'
      : 'Allow this app to ignore battery optimization; some systems (MIUI / ColorOS / EMUI, etc.) also need auto-start and background activity enabled';
  String get batteryOptimizationAction => isZh ? '去设置' : 'Settings';
  String get notifyRequirementHint => isZh
      ? '「任务完成」通知需要桌面端与中转服务器都更新到支持它的版本；旧版本只会收到「等你处理」通知。'
      : '"Task done" alerts need both the desktop app and the relay server updated to a version that supports them; older versions only send "needs you" alerts.';

  /// 告警通知渠道（Android 系统设置里显示的名称）。
  String get alertChannelName => isZh ? 'AI 任务提醒' : 'AI task alerts';
  String get alertChannelDescription => isZh
      ? 'AI 任务完成、或等你确认 / 回答时提醒'
      : 'When an AI task finishes or waits for your approval or answer';
  String get keepAliveChannelName => isZh ? '后台连接' : 'Background connection';

  String alertTitle(UiPaneAlertKind kind, String paneTitle) {
    final name = paneTitle.trim().isEmpty ? 'AI' : paneTitle.trim();
    return switch (kind) {
      UiPaneAlertKind.completion => isZh ? '任务完成 · $name' : 'Task done · $name',
      UiPaneAlertKind.attention => isZh ? '等你处理 · $name' : 'Needs you · $name',
    };
  }

  String alertBody(
    UiPaneAlertKind kind,
    String projectName,
    String? desktopName,
  ) {
    final where = [
      projectName.trim(),
      if (desktopName != null && desktopName.trim().isNotEmpty) desktopName.trim(),
    ].where((s) => s.isNotEmpty).join(' · ');
    final tail = switch (kind) {
      UiPaneAlertKind.completion => isZh ? 'AI 已完成这一轮任务' : 'AI finished this turn',
      UiPaneAlertKind.attention =>
        isZh ? 'AI 在等你确认或回答' : 'AI is waiting for your approval or answer',
    };
    return where.isEmpty ? tail : '$where — $tail';
  }

  String get keepAliveTitle => isZh ? 'mini-term 保持连接中' : 'mini-term is staying connected';
  String keepAliveText(String phase, String? desktopName) {
    final desktop = (desktopName == null || desktopName.trim().isEmpty)
        ? defaultDesktopName
        : desktopName.trim();
    return switch (phase) {
      'connected' => isZh ? '已连接「$desktop」，有新动态会通知你' : 'Connected to "$desktop" — you will be notified',
      'offline' => isZh ? '「$desktop」当前离线，上线后自动恢复' : '"$desktop" is offline — will resume when it is back',
      _ => isZh ? '正在连接「$desktop」…' : 'Connecting to "$desktop"…',
    };
  }

  // ── 应用内更新与关于 ──
  String get aboutSectionTitle => isZh ? '应用更新' : 'App Updates';
  String get currentVersionLabel => isZh ? '当前版本' : 'Current Version';
  String get checkForUpdatesAction => isZh ? '检查更新' : 'Check for Updates';
  String get checkingUpdates => isZh ? '正在检查更新…' : 'Checking for updates…';
  String get upToDateStatus => isZh ? '已是最新版本' : "You're up to date";
  String get viewUpdateAction => isZh ? '查看更新' : 'View Update';
  String updateAvailableBanner(String version) =>
      isZh ? '发现新版本 v$version · 查看更新' : 'Update v$version available · View';
  String updateDownloadingBanner(int percent) =>
      isZh ? '正在下载更新 $percent% · 点击查看' : 'Downloading update $percent% · Tap to view';
  String updateVerifyingBanner() =>
      isZh ? '正在校验安装包完整性…' : 'Verifying package integrity…';
  String updateReadyBanner(String version) =>
      isZh ? 'v$version 已就绪 · 点击重启并安装升级' : 'v$version ready · Tap to restart & install';
  String get includePrereleaseLabel => isZh ? '接收预发布版本' : 'Include pre-releases';
  String get includePrereleaseHint => isZh
      ? '同时检查 mobile-v* 预发布测试版本'
      : 'Also check mobile-v* pre-release builds';
  String get updateMirrorLabel => isZh ? '下载镜像模板（可选）' : 'Download Mirror (Optional)';
  String get updateMirrorHint => isZh
      ? '留空直连 GitHub；支持 {url}、{tag}、{asset}。SHA-256 校验始终直连官方，不经镜像。'
      : 'Leave blank for GitHub direct. Supports {url}, {tag}, {asset}. Official SHA-256 checksums always bypass mirrors.';
  String get updateMirrorPlaceholder => 'https://mirror.example.com/{url}';
  String get updateMirrorInvalid => isZh
      ? '模板格式无效：需以 http:// 或 https:// 开头，包含 {asset} 或 {url}，且不含空格'
      : 'Invalid template: must start with http(s)://, include {asset} or {url}, and contain no spaces';
  String get updateMirrorSaved => isZh ? '已保存镜像模板' : 'Mirror template saved';
  String get updateMirrorCleared => isZh ? '已恢复默认官方下载源' : 'Reset to official GitHub source';
  String get saveAction => isZh ? '保存' : 'Save';
  String get resetDefault => isZh ? '恢复默认' : 'Reset';
  String updateDialogTitle(String version) =>
      isZh ? '发现新版本 v$version' : 'Update Available: v$version';
  String updatePublishedAt(String date) =>
      isZh ? '发布于 $date' : 'Published $date';
  String get updateNoNotes => isZh ? '该版本未附带更新说明。' : 'No release notes provided.';
  String get updateIgnoreVersion => isZh ? '忽略此版本' : 'Skip Version';
  String get updateLater => isZh ? '稍后' : 'Later';
  String get updateOpenInBrowser => isZh ? '前往 GitHub' : 'Open on GitHub';
  String updateDownloadWithSize(String size) =>
      isZh ? '下载更新（$size）' : 'Download Update ($size)';
  String get updateFetchingChecksum =>
      isZh ? '正在获取官方 SHA-256 校验和…' : 'Fetching official SHA-256 checksum…';
  String updateDownloadingProgress(int percent, String received, String total) =>
      isZh ? '正在下载 $percent%（$received / $total）' : 'Downloading $percent% ($received / $total)';
  String get updateVerifying =>
      isZh ? '正在校验安装包 SHA-256 完整性…' : 'Verifying package SHA-256 integrity…';
  String get updateCancelDownload => isZh ? '取消下载' : 'Cancel';
  String get updateHideInBackground => isZh ? '后台下载' : 'Background';
  String get updateReadyHint => isZh
      ? '安装包已通过官方 SHA-256 校验。点击后将拉起系统安装器覆盖升级并重启进入新版本。'
      : 'Package verified with official SHA-256. Tap to launch the system installer to upgrade and restart.';
  String get updateReadyNeedPermHint => isZh
      ? '安装包已校验就绪。首次应用内升级需先开启「允许来自此来源的应用」权限，授权返回后将自动继续安装。'
      : 'Package verified. Enable "Install unknown apps" permission first; installation resumes automatically on return.';
  String get updateRestartAndInstall => isZh ? '重启并安装升级' : 'Restart & Install';
  String get updateGrantInstallPerm => isZh ? '开启安装权限并升级' : 'Allow & Upgrade';
  String get updateRedownload => isZh ? '重新下载' : 'Redownload';
  String get updateRetryDownload => isZh ? '重试下载' : 'Retry Download';
  String get updateIosDownloadHint => isZh
      ? '受 iOS 系统限制无法在应用内直接安装安装包，请前往 GitHub 发布页或 TestFlight 更新。'
      : 'iOS does not allow in-app package installs. Please update via GitHub Releases or TestFlight.';
  String get updateNoMatchingApkHint => isZh
      ? '该版本未找到匹配当前设备架构的 APK，可前往 GitHub 发布页手动下载。'
      : 'No APK matched your device ABI in this release. You can download manually from GitHub.';
  String get updateCheckMirrorTip => isZh
      ? '如果 GitHub 访问缓慢，可在偏好设置中配置下载镜像模板。'
      : 'If GitHub is slow, you can configure a download mirror template in Preferences.';

  String updateErrorText(UpdateError error) {
    switch (error.kind) {
      case UpdateErrorKind.noRelease:
        return isZh ? '暂未发布移动端安装包' : 'No mobile releases published yet';
      case UpdateErrorKind.assetMissing:
        return isZh ? '该版本缺少适配当前设备的安装包' : 'No compatible installer found in this release';
      case UpdateErrorKind.checksumUnavailable:
        return isZh
            ? '无法获取官方 SHA-256 校验和，已拒绝不安全安装'
            : 'Official SHA-256 checksum unavailable — refusing unverified install';
      case UpdateErrorKind.invalidTemplate:
        return updateMirrorInvalid;
      case UpdateErrorKind.http:
        final code = error.statusCode;
        return isZh
            ? '下载源返回异常状态码（HTTP ${code ?? '?'}）'
            : 'Server returned HTTP ${code ?? '?'}';
      case UpdateErrorKind.stalled:
        return isZh ? '连接或下载长时间无响应，请稍后重试' : 'Connection or download timed out';
      case UpdateErrorKind.tooLarge:
        return isZh ? '下载文件大小超出官方声明，已中止' : 'Downloaded file exceeded declared size';
      case UpdateErrorKind.integrity:
        return isZh
            ? '安装包 SHA-256 校验不通过，文件可能损坏或被篡改，已自动清理'
            : 'Package SHA-256 mismatch — deleted corrupted or tampered file';
      case UpdateErrorKind.io:
        return isZh
            ? '本机缓存读写失败${error.detail != null ? '：${error.detail}' : ''}'
            : 'Local storage error${error.detail != null ? ': ${error.detail}' : ''}';
      case UpdateErrorKind.permissionDenied:
        return isZh
            ? '未授予「安装未知应用」权限，请先在系统设置中开启'
            : 'Permission to install unknown apps is not granted';
      case UpdateErrorKind.invalidApk:
        return isZh ? '下载的 APK 无法解析，请重新下载' : 'Downloaded APK is invalid — please redownload';
      case UpdateErrorKind.packageMismatch:
        return isZh
            ? '安装包应用标识与当前应用不匹配，已拒绝安装'
            : 'APK package identifier does not match this app — install rejected';
      case UpdateErrorKind.launchFailed:
        return isZh
            ? '无法拉起系统安装器${error.detail != null ? '：${error.detail}' : ''}'
            : 'Failed to launch installer${error.detail != null ? ': ${error.detail}' : ''}';
      case UpdateErrorKind.unsupportedPlatform:
        return isZh ? '当前平台不支持应用内直接安装' : 'In-app installation is not supported on this platform';
      case UpdateErrorKind.network:
        return isZh
            ? '网络请求失败，请检查网络连接后重试'
            : 'Network request failed — check your connection and retry';
    }
  }

  // ── 会话列表 ──
  String get activeSessionsTitle => isZh ? '活跃 AI 会话' : 'Active AI Sessions';
  String get sessionsEmptyTitle => isZh ? '当前没有活跃的 AI 会话' : 'No active AI sessions';
  String get sessionsEmptyHint => isZh
      ? '在桌面端终端或 GUI 对话启动 Claude / Codex / agy，或点右下角「+」远程新开会话。'
      : 'Start Claude / Codex / agy in a desktop terminal or GUI chat, or tap "+" below to launch one remotely.';
  String get guiSessionBadge => 'GUI';
  String get desktopOfflineTitle => isZh ? '桌面端离线' : 'Desktop offline';
  String get desktopOfflineHint => isZh
      ? 'mini-term 桌面端当前未连接中转，恢复上线后将自动同步。'
      : 'Desktop mini-term is offline. Sessions will sync automatically once it reconnects.';

  String statusLabel(String status, bool needsAttention) {
    if (needsAttention) return isZh ? '等你处理' : 'Needs input';
    switch (status) {
      case 'ai-working':
        return isZh ? '工作中' : 'Working';
      case 'ai-idle':
        return isZh ? '空闲' : 'Idle';
      default:
        return isZh ? '错误' : 'Error';
    }
  }

  // ── 重命名与新建会话 ──
  String get renameTitle => isZh ? '重命名会话' : 'Rename Session';
  String get renamePlaceholder => isZh ? '输入自定义名称（留空恢复默认）' : 'Custom name (empty to reset)';
  String get renameHint => isZh ? '修改会同步到桌面端的终端标签栏。' : 'Changes sync to the desktop tab bar.';
  String get renameUnavailable =>
      isZh ? '重连中或桌面端离线，暂时无法改名' : 'Unavailable while reconnecting or offline';

  String get startSessionFab => isZh ? '新建会话' : 'New Session';
  String get startSessionTitle => isZh ? '发起新 AI 会话' : 'Start AI Session';
  String get startPickProject => isZh ? '选择项目' : 'Choose Project';
  String get startPickLauncher => isZh ? '选择会话方式' : 'Choose Session Mode';
  String get startGuiSection => isZh ? '桌面 GUI 对话' : 'Desktop GUI Chat';
  String get startGuiTab => isZh ? 'GUI 对话' : 'GUI Chat';
  String get startGuiSectionHint =>
      isZh ? '原生对话界面，支持审批卡片（无终端视图）' : 'Native chat with approval cards (no terminal view)';
  String get startTerminalSection => isZh ? '终端启动器' : 'Terminal Launchers';
  String get startTerminalTab => isZh ? '终端启动器' : 'Terminal';
  String get startTerminalSectionHint =>
      isZh ? '支持对话镜像与终端画面切换' : 'Supports both chat mirror and terminal view';
  String get startChangeMode => isZh ? '切换' : 'Change';
  String get startSearchProjectsHint =>
      isZh ? '搜索项目或分组…' : 'Search projects or groups…';
  String get startSearchProjectsTooltip => isZh ? '搜索项目' : 'Search projects';
  String get startNoMatchingProjects =>
      isZh ? '没有匹配的项目' : 'No matching projects';
  String get startProjectUnsupported => isZh ? '不支持' : 'Unavailable';
  String get startAction => isZh ? '立即启动' : 'Launch';
  String startActionWithTarget(String targetName) =>
      isZh ? '立即启动 · $targetName' : 'Launch · $targetName';
  String get startNoLaunchers =>
      isZh ? '桌面端尚未配置移动端 AI 启动器' : 'No AI launchers configured on desktop';
  String get startNoSupportedProjects =>
      isZh ? '没有可远程发起会话的本机项目' : 'No supported local projects available';
  String get fabDisabledOffline =>
      isZh ? '桌面端离线，暂时无法新建会话' : 'Desktop offline — cannot start session';
  String get fabDisabledNoLaunchers =>
      isZh ? '请先在桌面端配置移动端 AI 启动器' : 'Configure AI launchers on desktop first';
  String get fabDisabledNoProjects =>
      isZh ? '暂无支持远程新建会话的本机项目' : 'No supported local projects available';
  String startingBanner(String projectName) =>
      isZh ? '正在「$projectName」启动 AI 会话…' : 'Starting AI session in "$projectName"…';

  String startErrorText(String code) {
    switch (code) {
      case 'desktopOffline':
        return isZh ? '启动失败：桌面端离线' : 'Failed to start: desktop offline';
      case 'projectNotFound':
        return isZh ? '启动失败：项目已不存在' : 'Failed to start: project not found';
      case 'launcherNotFound':
        return isZh ? '启动失败：启动器已被删除' : 'Failed to start: launcher not found';
      case 'notSupported':
        return isZh ? '该项目不支持移动端发起会话' : 'This project does not support remote launch';
      case 'timeout':
        return isZh
            ? '启动超时：命令已写入终端，但尚未检测到 AI 会话就绪（可能正在等待确认）'
            : 'Timed out waiting for AI session to appear (it may be awaiting confirmation on desktop).';
      case 'sessionNotFound':
        return isZh ? '恢复失败：历史会话不存在或不属于该项目' : 'Failed to resume: session not found';
      case 'resumeUnsupported':
        return isZh ? '该 AI 工具不支持从移动端继续此会话' : 'This agent does not support resuming sessions';
      default:
        return isZh ? '启动失败：创建终端或命令写入失败' : 'Failed to spawn terminal or start AI session';
    }
  }

  String resumingBanner(String projectName) =>
      isZh ? '正在「$projectName」恢复历史会话…' : 'Resuming session in "$projectName"…';

  // ── 对话镜像 ──
  String get mirrorLoading => isZh ? '正在加载对话记录…' : 'Loading conversation…';
  String get mirrorEmpty => isZh ? '该会话暂无消息记录' : 'No messages yet';
  String get loadOlder => isZh ? '加载更早的消息' : 'Load earlier messages';
  String get loadingOlder => isZh ? '正在加载更早消息…' : 'Loading earlier messages…';
  String get paneClosedBanner =>
      isZh ? '该 AI 会话已结束或终端已关闭' : 'This AI session has ended or the pane was closed';
  String get jumpToBottom => isZh ? '回到底部' : 'Jump to bottom';

  String sourceLabel(String source) {
    switch (source) {
      case 'assistant':
        return isZh ? 'AI 回复' : 'Assistant';
      case 'mobile':
        return isZh ? '移动端指令' : 'Mobile';
      default:
        return isZh ? '桌面输入' : 'Desktop';
    }
  }

  String get questionBadge => isZh ? 'AI 提问' : 'Question';
  String get questionAnswered => isZh ? '已作答' : 'Answered';
  String get questionHandled => isZh ? '已处理' : 'Handled';
  String get questionExpired => isZh ? '该提问已在桌面端处理' : 'Already handled on desktop';
  String get questionSingleTag => isZh ? '单选' : 'Single';
  String get questionMultiTag => isZh ? '多选' : 'Multi';
  String get questionTextTag => isZh ? '填空' : 'Text';
  String get questionOtherOptionLabel => isZh ? '其他（自定义输入）' : 'Other (type your own)';
  String get questionCustomPlaceholder =>
      isZh ? '输入自定义回答…' : 'Type a custom answer…';
  String get questionCustomRequired =>
      isZh ? '请填写自定义回答' : 'Enter your custom answer to submit';
  String get questionCustomLegacyBlocked =>
      isZh ? '该题的自定义项请到终端作答' : 'Answer this custom option in Terminal';
  String get questionCustomLegacyHint => isZh
      ? '当前桌面/中转版本不支持在卡片里填写该题的自定义回答，请回到桌面终端作答，或更新桌面端/中转'
      : "This desktop/relay version can't take a custom answer for this question here — answer it on desktop, or update desktop/relay";
  String get questionCustomLegacyTerminalHint => isZh
      ? '该题的自定义项请到终端视图作答，或更新桌面端/中转'
      : "Answer this question's custom option in Terminal view, or update desktop/relay";
  String get questionSubmitSingle => isZh ? '提交回答' : 'Submit answer';
  String questionSubmitAll(int total) =>
      isZh ? '提交全部 $total 题回答' : 'Submit all $total answers';
  String get questionSelectHint => isZh ? '请先选择一个选项' : 'Select an option to submit';
  String questionRemainingHint(int answered, int total) => isZh
      ? '已完成 $answered/$total 题，选齐后可提交'
      : '$answered/$total answered — select remaining to submit';
  String get questionSubmitting => isZh ? '正在提交…' : 'Submitting…';
  String get questionWaitingConfirm => isZh ? '已提交，等待确认…' : 'Submitted, waiting…';
  String questionProgressBadge(int answered, int total) =>
      isZh ? '已选 $answered/$total' : '$answered/$total';
  String get questionTerminalShortcut => isZh ? '终端' : 'Terminal';
  String get questionMultiSelectHint =>
      isZh ? '当前桌面/中转版本暂不支持多选直提交，请回到桌面终端作答' : 'Multi-select requires updating desktop/relay or answering on desktop';
  String get interruptedLabel => isZh ? '已打断' : 'Interrupted';

  String get activityWorking => isZh ? 'AI 工作中' : 'AI working';
  String get activityAttention =>
      isZh ? '等待确认或授权' : 'Waiting for confirmation';
  String get activityAttentionHint => isZh
      ? '当前操作无法在对话中直接作答，请前往终端回答'
      : "Can't be answered in chat — respond in Terminal";
  String get activityAttentionDesktopHint => isZh
      ? '当前操作无法在对话中直接作答，请回到桌面端终端处理'
      : "Can't be answered in chat — handle it in the desktop terminal";
  String get emptyAttentionTitle =>
      isZh ? '等待确认或授权' : 'Waiting for confirmation';
  String get emptyAttentionHint => isZh
      ? '该会话当前等待确认或授权，无法映射到对话问答，请前往终端查看并回答'
      : "This prompt can't be mapped to a chat card. Switch to Terminal to view and respond.";
  String get emptyAttentionDesktopHint => isZh
      ? '该会话当前等待确认或授权，无法映射到对话问答，请回到桌面端终端处理'
      : "This prompt can't be mapped to a chat card. Handle it in the desktop terminal.";
  String get emptyOpenTerminalAction =>
      isZh ? '前往终端回答' : 'Open Terminal to Answer';
  String get activityAnswerAbove =>
      isZh ? '请在上方提问卡片选择并提交作答' : 'Select and submit your answer in the card above';
  String get activityApprovalAbove =>
      isZh ? 'AI 在等你确认上方的审批卡片' : 'AI is waiting for your approval above';

  // ── PC 原生 GUI 会话专属（审批 / 思考 / 计划 / 停止） ──
  String get approvalBadge => isZh ? '权限审批' : 'Permission Approval';
  String get planApprovalBadge => isZh ? '计划审批' : 'Plan Approval';
  String get planBadge => isZh ? '任务计划' : 'Plan';
  String get approvalAllowOnce => isZh ? '允许一次' : 'Allow once';
  String get approvalAllowSession => isZh ? '本会话允许' : 'Allow for session';
  String get approvalApprovePlan => isZh ? '批准并执行' : 'Approve & run';
  String get approvalRevisePlan => isZh ? '继续规划' : 'Keep planning';
  String get approvalDeny => isZh ? '拒绝' : 'Deny';
  String get approvalCancelTurn => isZh ? '取消回合' : 'Cancel turn';
  String get approvalReasonPlaceholder =>
      isZh ? '可选：填写拒绝或补充说明…' : 'Optional reason or note…';
  String get approvalPlanReasonPlaceholder =>
      isZh ? '可选：填写修改建议…' : 'Optional revision notes…';
  String get approvalTargetLabel => isZh ? '目标' : 'Target';
  String get approvalReasonLabel => isZh ? '原因' : 'Reason';
  String approvalResolvedLabel(String? outcome) {
    switch (outcome) {
      case 'allowed':
        return isZh ? '已允许' : 'Allowed';
      case 'allowedForSession':
        return isZh ? '本会话已允许' : 'Allowed for session';
      case 'approved':
        return isZh ? '已批准执行' : 'Plan approved';
      case 'keepPlanning':
        return isZh ? '继续规划' : 'Keep planning';
      case 'denied':
        return isZh ? '已拒绝' : 'Denied';
      case 'cancelled':
        return isZh ? '已取消' : 'Cancelled';
      default:
        return isZh ? '已处理' : 'Handled';
    }
  }

  String get thinkingSummary => isZh ? '思考过程' : 'Reasoning';
  String thinkingChars(int count) => isZh ? '$count 字' : '$count chars';
  String get stopAction => isZh ? '停止' : 'Stop';
  String get stopTooltip => isZh ? '停止当前 AI 回合' : 'Stop current AI turn';

  String toolsSummary(int count) => isZh ? '工具调用 $count 次' : '$count tool calls';
  String toolsLatest(String label) => isZh ? '最近：$label' : 'Latest: $label';
  String get expandText => isZh ? '展开全文' : 'Expand';
  String get collapseText => isZh ? '收起' : 'Collapse';

  String get inputPlaceholder => isZh ? '输入指令，写入桌面终端…' : 'Send instruction to desktop terminal…';
  String get agentInputPlaceholder =>
      isZh ? '发送消息给桌面 GUI 会话…' : 'Message the desktop GUI session…';
  String get inputOfflinePlaceholder => isZh ? '桌面端离线，暂时无法发送' : 'Desktop offline';
  String get inputLinkDownPlaceholder => isZh ? '正在重连，暂时无法发送' : 'Reconnecting…';
  String get inputClosedPlaceholder => isZh ? '会话已结束' : 'Session ended';

  String get receiptOk => isZh ? '已写入桌面终端' : 'Written to desktop terminal';
  String get agentReceiptOk => isZh ? '已发送到桌面会话' : 'Sent to desktop session';
  String receiptFail(String? reason) {
    switch (reason) {
      case 'desktopOffline':
        return isZh ? '发送失败：桌面端离线' : 'Failed: desktop offline';
      case 'paneNotFound':
        return isZh ? '发送失败：会话已结束或终端已关闭' : 'Failed: pane closed';
      case 'writeFailed':
        return isZh ? '发送失败：写入失败' : 'Failed: write failed';
      case 'questionNotPending':
        return isZh ? '作答失败：该提问已处理或已失效' : 'Failed: question is no longer pending';
      case 'interactionNotPending':
        return isZh ? '操作失败：该审批或交互已处理或已失效' : 'Failed: interaction is no longer pending';
      case 'notSupported':
        return isZh ? '当前会话不支持此操作' : 'This action is not supported for this session';
      case 'attachmentNotReady':
        return isZh ? '发送失败：部分附件已失效，请重试或移除' : 'Failed: attachment expired or unavailable';
      default:
        return isZh ? '发送失败' : 'Send failed';
    }
  }

  String receiptUnknown(String? cause) {
    switch (cause) {
      case 'disconnected':
        return isZh
            ? '结果未知：发送后连接中断。指令可能已写入终端，请在对话里确认，不会自动重发'
            : 'Outcome unknown: disconnected while waiting. Check conversation before retrying.';
      case 'desktopOffline':
        return isZh
            ? '结果未知：发送后桌面端掉线。指令可能已写入终端，请在对话里确认，不会自动重发'
            : 'Outcome unknown: desktop went offline. Check conversation before retrying.';
      default:
        return isZh
            ? '结果未知：等待回执超时。指令可能已写入终端，请在对话里确认，不会自动重发'
            : 'Outcome unknown: receipt timed out. Check conversation before retrying.';
    }
  }

  // ── 实时终端视图（阶段 2） ──
  String get mirrorViewChat => isZh ? '对话' : 'Chat';
  String get mirrorViewTerminal => isZh ? '终端' : 'Terminal';
  String get openTerminalAction => isZh ? '去终端回答' : 'Answer in Terminal';
  String get questionMultiSelectTerminalHint => isZh
      ? '多选题请切换到终端视图使用方向键与空格作答'
      : 'Switch to Terminal view to answer multi-select questions';
  String get openTerminalToAnswer => isZh ? '打开终端作答' : 'Answer in Terminal';
  String get termReflowMode => isZh ? '文本重排' : 'Reflow';
  String get termGridMode => isZh ? '原屏网格' : 'Grid';
  String get termLoading => isZh ? '正在同步终端画面…' : 'Syncing terminal screen…';
  String get termEmpty => isZh ? '终端屏幕当前为空' : 'Terminal screen is empty';
  String get termConfirmLabel => isZh ? '快捷确认' : 'Confirm';
  String get termFontSmaller => isZh ? '缩小字号' : 'Smaller font';
  String get termFontLarger => isZh ? '放大字号' : 'Larger font';
  String get termCopyTooltip => isZh ? '选择或复制终端文本' : 'Select or copy terminal text';
  String get termCopyTitle => isZh ? '终端文本' : 'Terminal Text';

  // ── 历史会话（阶段 2） ──
  String get tabActive => isZh ? '活跃会话' : 'Active';
  String get tabHistory => isZh ? '历史记录' : 'History';
  String get historyQuickEntry => isZh ? '历史' : 'History';
  String get historyTitle => isZh ? '历史会话' : 'History';
  String get historyProjectsEmpty => isZh ? '桌面端暂无项目' : 'No projects on desktop';
  String get historyProjectUnsupported => isZh ? '不支持远程历史' : 'Not supported';
  String get historySearchPlaceholder => isZh ? '搜索标题或 AI 工具…' : 'Search title or agent…';
  String get historyLoading => isZh ? '正在加载历史会话…' : 'Loading history…';
  String get historyEmpty => isZh ? '该项目暂无历史会话记录' : 'No historical sessions in this project';
  String get historyEmptyFiltered => isZh ? '没有匹配的历史会话' : 'No matching sessions';
  String get historyRefresh => isZh ? '刷新' : 'Refresh';
  String get historyRetry => isZh ? '重试' : 'Retry';
  String get historyRunningBadge => isZh ? '运行中' : 'Live';
  String get historyOpenLive => isZh ? '进入对话' : 'Open Live';
  String get historyContinue => isZh ? '继续' : 'Continue';
  String get historyContinueConversation => isZh ? '继续此对话' : 'Continue Conversation';
  String get historyOpenLiveConversation => isZh ? '进入实时对话' : 'Open Live Conversation';
  String get historyResumeUnsupported => isZh ? '该 AI 工具不支持继续对话' : 'Resume not supported';
  String get historyPreviewEmpty => isZh ? '该历史会话暂无可展示内容' : 'No messages in this session';

  String historyErrorText(String code) {
    switch (code) {
      case 'desktopOffline':
        return isZh ? '桌面端离线，无法拉取历史记录' : 'Desktop is offline';
      case 'projectNotFound':
        return isZh ? '项目已不存在' : 'Project not found';
      case 'notSupported':
        return isZh ? '该项目不支持移动端历史记录' : 'History not supported for this project';
      case 'sessionNotFound':
        return isZh ? '找不到该历史会话' : 'Session not found';
      case 'unsupportedAgent':
        return isZh ? '该 AI 工具暂不支持查看历史正文' : 'Unsupported agent history';
      case 'timeout':
        return isZh ? '拉取历史超时，请重试' : 'Request timed out';
      default:
        return isZh ? '读取历史记录失败' : 'Failed to read history';
    }
  }

  String get timeJustNow => isZh ? '刚刚' : 'Just now';
  String timeMinutesAgo(int n) => isZh ? '$n 分钟前' : '${n}m ago';
  String timeHoursAgo(int n) => isZh ? '$n 小时前' : '${n}h ago';
  String timeDaysAgo(int n) => isZh ? '$n 天前' : '${n}d ago';
  String timeMonthDay(int m, int d) => isZh ? '$m月$d日' : '$m/$d';

  // ── 输入辅助 `@` / `/` / `$`（阶段 2 + T3 Code 风格技能补全） ──
  String get assistFilesTitle => isZh ? '引用项目文件' : 'Reference Project File';
  String get assistCommandsTitle => isZh ? '命令与技能' : 'Commands & Skills';
  String get assistSkillsTitle => isZh ? '调用技能' : 'Invoke Skill';
  String get assistTruncated => isZh ? '仅显示前部分结果' : 'Truncated';
  String get assistLoading => isZh ? '正在检索…' : 'Loading…';
  String get assistNoFiles => isZh ? '没有匹配的项目文件' : 'No matching files';
  String get assistNoCommands =>
      isZh ? '没有匹配的命令或技能' : 'No matching commands or skills';
  String get assistNoSkills => isZh ? '当前会话暂无可用技能' : 'No available skills';
  String get assistSourceProject => isZh ? '项目' : 'Project';
  String get assistSourceUser => isZh ? '用户' : 'User';
  String get assistSourceSystem => isZh ? '系统' : 'System';
  String get assistSourceCommand => isZh ? '命令' : 'Cmd';
  String get assistCmdCompact =>
      isZh ? '压缩当前会话上下文' : 'Compact conversation context';
  String get assistCmdClear =>
      isZh ? '清空当前会话并开启新对话' : 'Clear current session';
  String get assistCmdModel =>
      isZh ? '切换或查看当前模型' : 'Switch or view model';

  String assistErrorText(String code) {
    switch (code) {
      case 'desktopOffline':
        return isZh ? '桌面端离线' : 'Desktop offline';
      case 'paneNotFound':
        return isZh ? '会话已关闭' : 'Session closed';
      case 'notSupported':
        return isZh ? '该项目不支持文件/技能扫描' : 'Not supported for this project';
      case 'timeout':
        return isZh
            ? '桌面端响应超时，请稍后重试'
            : 'Desktop did not respond in time — try again';
      default:
        return isZh ? '获取补全列表失败' : 'Failed to load suggestions';
    }
  }

  // ── 附件上传（阶段 2） ──
  String get composerMenuOpen => isZh ? '添加内容' : 'Add to message';
  String get composerMenuClose => isZh ? '收起菜单' : 'Close menu';
  String get composerNewline => isZh ? '换行' : 'New Line';
  String get attachTakePhoto => isZh ? '拍照' : 'Take Photo';
  String get attachPickPhotos => isZh ? '从相册选图' : 'Photo Library';
  String get attachPickFiles => isZh ? '选择任意文件' : 'Choose Files';
  String get attachQueued => isZh ? '等待上传' : 'Queued';
  String attachUploading(int percent) => isZh ? '上传中 $percent%' : 'Uploading $percent%';
  String get attachFinalizing => isZh ? '桌面落盘中…' : 'Finalizing…';
  String get attachReady => isZh ? '已就绪' : 'Ready';
  String get attachFailed => isZh ? '上传失败' : 'Failed';
  String get attachRetry => isZh ? '重试' : 'Retry';
  String get attachWaitBeforeSend =>
      isZh ? '附件上传中，全部就绪后即可发送' : 'Wait for attachments to finish uploading';
  String get attachFailedBeforeSend =>
      isZh ? '有附件上传失败，请重试或移除后再发送' : 'Retry or remove failed attachments before sending';
  String get attachResumeAfterReconnect =>
      isZh ? '链路恢复后将继续上传排队中的附件' : 'Queued uploads will resume after reconnecting';
  String attachLargeWarn(String sizeText) =>
      isZh ? '文件较大（$sizeText），上传可能较慢' : 'Large file ($sizeText), upload may take longer';

  String attachFailReason(String? code) {
    switch (code) {
      case 'desktopOffline':
        return isZh ? '桌面端离线' : 'Desktop offline';
      case 'paneNotFound':
        return isZh ? '会话已结束' : 'Session closed';
      case 'uploadNotFound':
        return isZh ? '上传会话已失效' : 'Upload expired';
      case 'invalidChunk':
        return isZh ? '分块校验失败' : 'Invalid chunk';
      case 'remoteFailed':
        return isZh ? '远端传输失败' : 'Remote transfer failed';
      case 'timeout':
        return isZh ? '上传超时' : 'Upload timed out';
      case 'disconnected':
        return isZh ? '连接中断' : 'Connection interrupted';
      case 'readFailed':
        return isZh ? '读取本机文件失败' : 'Failed to read local file';
      case 'expired':
        return isZh ? '附件已过期，请重传' : 'Attachment expired';
      default:
        return isZh ? '桌面端写入失败' : 'Desktop write failed';
    }
  }

  /// 将 Rust Core 返回的英文解析/连接错误映射为当前语言文案，并保留必要的底层细节。
  String localizeCoreError(String raw) {
    var msg = raw.trim();
    if (msg.startsWith('AnyhowException(') && msg.endsWith(')')) {
      msg = msg.substring('AnyhowException('.length, msg.length - 1).trim();
    }
    if (msg.isEmpty) return msg;

    if (msg == 'Relay URL is empty') {
      return isZh ? '中转链接不能为空' : 'Relay URL is empty';
    }
    if (msg == 'Relay URL missing host') {
      return isZh ? '中转链接缺少主机地址' : 'Relay URL is missing host';
    }
    if (msg.startsWith('Unsupported URL scheme:')) {
      final detail = msg.substring('Unsupported URL scheme:'.length).trim();
      return isZh
          ? '不支持的链接协议：$detail（仅支持 http / https / ws / wss / miniterm）'
          : 'Unsupported URL scheme: $detail (use http, https, ws, wss, or miniterm)';
    }
    if (msg == 'Invalid URL: miniterm link missing url parameter') {
      return isZh
          ? '深链缺少目标中转地址（请携带 ?url=... 或中转域名）'
          : 'Deep link is missing target relay URL';
    }
    if (msg.startsWith('Invalid URL:')) {
      final detail = msg.substring('Invalid URL:'.length).trim();
      return isZh ? '链接格式无效：$detail' : 'Invalid URL: $detail';
    }
    if (msg.startsWith('Pairing link missing #pair= code')) {
      return isZh
          ? '链接缺少 #pair= 配对码，且本机未保存该中转对应的桌面端凭证'
          : 'Link is missing #pair= code and no saved desktop matches this relay';
    }
    if (msg == 'Connection timed out') {
      return isZh ? '连接中转超时，请检查网络或中转地址' : 'Connection to relay timed out';
    }
    if (msg == 'Handshake timed out') {
      return isZh ? '中转握手超时，请稍后重试' : 'Relay handshake timed out';
    }
    if (msg == 'Relay heartbeat timed out') {
      return isZh
          ? '中转长时间无响应（心跳超时），连接已断开'
          : 'Relay stopped responding (heartbeat timed out)';
    }
    if (msg == 'Client stopped') {
      return isZh ? '客户端已停止' : 'Client stopped';
    }
    if (msg.startsWith('Connection failed:')) {
      final detail = msg.substring('Connection failed:'.length).trim();
      return isZh ? '无法连接中转：$detail' : 'Connection failed: $detail';
    }
    if (msg.startsWith('WebSocket error:')) {
      final detail = msg.substring('WebSocket error:'.length).trim();
      return isZh ? '连接异常中断：$detail' : 'WebSocket error: $detail';
    }
    if (msg.startsWith('Send hello failed:')) {
      final detail = msg.substring('Send hello failed:'.length).trim();
      return isZh ? '发送握手消息失败：$detail' : 'Failed to send handshake: $detail';
    }
    return msg;
  }
}
