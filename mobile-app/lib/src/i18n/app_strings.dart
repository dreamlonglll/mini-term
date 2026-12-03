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

  // ── 会话列表 ──
  String get activeSessionsTitle => isZh ? '活跃 AI 会话' : 'Active AI Sessions';
  String get sessionsEmptyTitle => isZh ? '当前没有活跃的 AI 会话' : 'No active AI sessions';
  String get sessionsEmptyHint => isZh
      ? '在桌面端终端启动 Claude / Codex / agy 等 AI 工具，或点右下角「+」远程新开会话。'
      : 'Start Claude / Codex / agy on your desktop, or tap "+" below to launch a session remotely.';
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
  String get startPickLauncher => isZh ? '选择 AI 启动器' : 'Choose AI Launcher';
  String get startAction => isZh ? '立即启动' : 'Launch';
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
  String get questionMultiSelectHint =>
      isZh ? '多选题请回到桌面终端作答' : 'Multi-select questions must be answered on desktop';
  String get interruptedLabel => isZh ? '已打断' : 'Interrupted';

  String get activityWorking => isZh ? 'AI 工作中' : 'AI working';
  String get activityAttention => isZh ? '等待你的处理' : 'Waiting for your input';
  String get activityAnswerAbove => isZh ? '请点选上方提问卡片作答' : 'Tap an option in the question card above';

  String toolsSummary(int count) => isZh ? '工具调用 $count 次' : '$count tool calls';
  String toolsLatest(String label) => isZh ? '最近：$label' : 'Latest: $label';
  String get expandText => isZh ? '展开全文' : 'Expand';
  String get collapseText => isZh ? '收起' : 'Collapse';

  String get inputPlaceholder => isZh ? '输入指令，写入桌面终端…' : 'Send instruction to desktop terminal…';
  String get inputOfflinePlaceholder => isZh ? '桌面端离线，暂时无法发送' : 'Desktop offline';
  String get inputLinkDownPlaceholder => isZh ? '正在重连，暂时无法发送' : 'Reconnecting…';
  String get inputClosedPlaceholder => isZh ? '会话已结束' : 'Session ended';

  String get receiptOk => isZh ? '已写入桌面终端' : 'Written to desktop terminal';
  String receiptFail(String? reason) {
    switch (reason) {
      case 'desktopOffline':
        return isZh ? '发送失败：桌面端离线' : 'Failed: desktop offline';
      case 'paneNotFound':
        return isZh ? '发送失败：会话已结束或终端已关闭' : 'Failed: pane closed';
      case 'writeFailed':
        return isZh ? '发送失败：终端写入失败' : 'Failed: terminal write failed';
      case 'questionNotPending':
        return isZh ? '作答失败：该提问已处理或已失效' : 'Failed: question is no longer pending';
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
  String get openTerminalAction => isZh ? '查看终端' : 'Open Terminal';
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

  // ── 输入辅助 `@` / `/`（阶段 2） ──
  String get assistFilesTitle => isZh ? '引用项目文件' : 'Reference Project File';
  String get assistSkillsTitle => isZh ? '调用技能' : 'Invoke Skill';
  String get assistTruncated => isZh ? '仅显示前部分结果' : 'Truncated';
  String get assistLoading => isZh ? '正在检索…' : 'Loading…';
  String get assistNoFiles => isZh ? '没有匹配的项目文件' : 'No matching files';
  String get assistNoSkills => isZh ? '当前会话暂无可用技能' : 'No available skills';
  String get assistSourceProject => isZh ? '项目' : 'Project';
  String get assistSourceUser => isZh ? '用户' : 'User';

  String assistErrorText(String code) {
    switch (code) {
      case 'desktopOffline':
        return isZh ? '桌面端离线' : 'Desktop offline';
      case 'paneNotFound':
        return isZh ? '会话已关闭' : 'Session closed';
      case 'notSupported':
        return isZh ? '该项目不支持文件/技能扫描' : 'Not supported for this project';
      default:
        return isZh ? '获取补全列表失败' : 'Failed to load suggestions';
    }
  }

  // ── 附件上传（阶段 2） ──
  String get attachAdd => isZh ? '添加附件' : 'Attach';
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
