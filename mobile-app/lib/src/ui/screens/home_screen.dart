import 'dart:async';

import 'package:material_ui/material_ui.dart';
import 'package:flutter/services.dart';

import '../../rust/api/types.dart';
import '../../state/app_controller.dart';
import '../../theme/app_theme.dart';
import '../../utils/project_tree.dart';
import '../widgets/desktop_switcher_sheet.dart';
import '../widgets/pairing_sheets.dart';
import '../widgets/preferences_sheet.dart';
import '../widgets/rename_session_dialog.dart';
import '../widgets/start_session_sheet.dart';
import '../widgets/status_dot.dart';
import '../widgets/update_sheet.dart';
import 'history_list_screen.dart';
import 'mirror_screen.dart';

/// 主入口页：承接未配对引导态、连接态与活跃会话分组列表，并自动协调原生 `MirrorScreen` 路由栈。
class HomeScreen extends StatefulWidget {
  const HomeScreen({
    super.key,
    required this.controller,
  });

  final AppController controller;

  /// 测试钩子：首页整页 builder 的执行次数（仅 debug 构建计数），用于验证重建裁剪。
  @visibleForTesting
  static int debugBuildCount = 0;

  @override
  State<HomeScreen> createState() => _HomeScreenState();
}

class _HomeScreenState extends State<HomeScreen> {
  final Set<String> _collapsedGroups = {};
  final Set<String> _collapsedHistoryGroups = {};
  int _selectedTab = 0; // 0 = 活跃会话, 1 = 历史记录
  bool _mirrorRouteOpen = false;
  Timer? _startErrorTimer;
  UiStartError? _lastStartError;

  @override
  void initState() {
    super.initState();
    widget.controller.addListener(_onStateChanged);
  }

  @override
  void dispose() {
    _startErrorTimer?.cancel();
    widget.controller.removeListener(_onStateChanged);
    super.dispose();
  }

  void _onStateChanged() {
    final st = widget.controller.state;

    // 统一路由协调：不论是用户点列表、发起会话就绪还是深链触发，统一推入单个原生 MirrorScreen。
    if (st.mirror != null && !_mirrorRouteOpen && mounted) {
      _mirrorRouteOpen = true;
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (!mounted || widget.controller.state.mirror == null) {
          _mirrorRouteOpen = false;
          return;
        }
        Navigator.of(context)
            .push(
              MaterialPageRoute<void>(
                builder: (_) => MirrorScreen(controller: widget.controller),
              ),
            )
            .then((_) {
          _mirrorRouteOpen = false;
          if (widget.controller.state.mirror != null) {
            widget.controller.closeMirror();
          }
        });
      });
      // 首页只听首页切片，镜像打开这次推送不会让首页重建、也就不会排帧：
      // 主动请求一帧，保证上面的帧尾回调（推入镜像页）及时执行。
      WidgetsBinding.instance.ensureVisualUpdate();
    }

    // 发起会话报错 6 秒后自动收起
    if (st.startError != _lastStartError) {
      _lastStartError = st.startError;
      _startErrorTimer?.cancel();
      if (st.startError != null) {
        _startErrorTimer = Timer(const Duration(seconds: 6), () {
          if (mounted) widget.controller.clearStartError();
        });
      }
    }

    // 原生深链解析或配对失败时给明确提示，而不是静默吞掉
    final dlErr = widget.controller.deepLinkError;
    if (dlErr != null && mounted) {
      widget.controller.clearDeepLinkError();
      final s = widget.controller.strings;
      final text = '${s.deepLinkFailedPrefix}${s.localizeCoreError(dlErr)}';
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (!mounted) return;
        ScaffoldMessenger.of(context)
          ..hideCurrentSnackBar()
          ..showSnackBar(SnackBar(content: Text(text)));
      });
      WidgetsBinding.instance.ensureVisualUpdate();
    }
  }

  Future<void> _openQrScanner() async {
    final switchToPaste = await Navigator.of(context).push<bool>(
      MaterialPageRoute<bool>(
        builder: (_) => QrScannerScreen(controller: widget.controller),
      ),
    );
    if (switchToPaste == true && mounted) {
      _openPasteSheet();
    }
  }

  void _openPasteSheet() {
    showPastePairingLinkSheet(
      context: context,
      controller: widget.controller,
    );
  }

  void _openDesktopSwitcher() {
    showDesktopSwitcherSheet(
      context: context,
      controller: widget.controller,
      onAddByQr: _openQrScanner,
      onAddByLink: _openPasteSheet,
    );
  }

  Future<void> _onRefresh() async {
    widget.controller.refreshSessions();
    // 给连接重对齐留一点反馈时长，避免刷新球瞬间闪退像没触发。
    await Future<void>.delayed(const Duration(milliseconds: 650));
  }

  String _rejectText(UiRejectReason? reason) {
    final s = widget.controller.strings;
    return switch (reason) {
      UiRejectReason.invalidPairingCode =>
        s.rejectMessage('invalidPairingCode'),
      UiRejectReason.invalidCredential => s.rejectMessage('invalidCredential'),
      UiRejectReason.versionMismatch => s.rejectMessage('versionMismatch'),
      UiRejectReason.missingAuth || null => s.rejectMessage('missingAuth'),
    };
  }

  String _startErrorText(UiStartError error) {
    final s = widget.controller.strings;
    return switch (error) {
      UiStartError.desktopOffline => s.startErrorText('desktopOffline'),
      UiStartError.projectNotFound => s.startErrorText('projectNotFound'),
      UiStartError.launcherNotFound => s.startErrorText('launcherNotFound'),
      UiStartError.notSupported => s.startErrorText('notSupported'),
      UiStartError.timeout => s.startErrorText('timeout'),
      UiStartError.sessionNotFound => s.startErrorText('sessionNotFound'),
      UiStartError.resumeUnsupported => s.startErrorText('resumeUnsupported'),
      UiStartError.spawnFailed => s.startErrorText('spawnFailed'),
    };
  }

  Future<void> _openProjectHistory(UiProject project) async {
    HapticFeedback.selectionClick();
    widget.controller.openProjectHistory(project.projectId, project.name);
    await Navigator.of(context).push(
      MaterialPageRoute<void>(
        builder: (_) => HistoryListScreen(controller: widget.controller),
      ),
    );
    if (widget.controller.state.historyList != null) {
      widget.controller.closeProjectHistory();
    }
  }

  List<Widget> _buildHistoryProjectTree(
    List<ProjectTreeNode> nodes,
    int depth,
    AppColors c,
    bool disabledAll,
  ) {
    final s = widget.controller.strings;
    final widgets = <Widget>[];
    for (final node in nodes) {
      switch (node) {
        case ProjectGroupNode g:
          final collapsed = _collapsedHistoryGroups.contains(g.key);
          widgets.add(
            Padding(
              padding: EdgeInsets.only(
                left: depth * 12.0,
                top: depth == 0 ? 10 : 6,
                bottom: 4,
              ),
              child: InkWell(
                borderRadius: BorderRadius.circular(10),
                onTap: () => setState(() {
                  if (!_collapsedHistoryGroups.remove(g.key)) {
                    _collapsedHistoryGroups.add(g.key);
                  }
                }),
                child: Padding(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 6,
                    vertical: 6,
                  ),
                  child: Row(
                    children: [
                      Icon(
                        collapsed
                            ? Icons.chevron_right_rounded
                            : Icons.keyboard_arrow_down_rounded,
                        size: 18,
                        color: c.textMuted,
                      ),
                      const SizedBox(width: 4),
                      Text(
                        g.name,
                        style: TextStyle(
                          fontSize: 13,
                          fontWeight: FontWeight.w700,
                          color: c.textSecondary,
                        ),
                      ),
                      const SizedBox(width: 6),
                      Container(
                        padding: const EdgeInsets.symmetric(
                          horizontal: 6,
                          vertical: 1,
                        ),
                        decoration: BoxDecoration(
                          color: c.bgElevated,
                          borderRadius: BorderRadius.circular(99),
                        ),
                        child: Text(
                          '${g.projectCount}',
                          style: TextStyle(fontSize: 11, color: c.textMuted),
                        ),
                      ),
                    ],
                  ),
                ),
              ),
            ),
          );
          if (!collapsed) {
            widgets.addAll(
              _buildHistoryProjectTree(g.children, depth + 1, c, disabledAll),
            );
          }
        case ProjectLeafNode leaf:
          final project = leaf.project;
          final supported = project.canStartSession;
          final enabled = supported && !disabledAll;
          widgets.add(
            Padding(
              padding: EdgeInsets.only(left: depth * 12.0, bottom: 8),
              child: Material(
                color: c.bgSurface,
                shape: RoundedRectangleBorder(
                  borderRadius: BorderRadius.circular(14),
                  side: BorderSide(color: c.borderSubtle, width: 0.85),
                ),
                clipBehavior: Clip.antiAlias,
                child: InkWell(
                  onTap: enabled ? () => _openProjectHistory(project) : null,
                  child: Padding(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 14,
                      vertical: 13,
                    ),
                    child: Row(
                      children: [
                        Icon(
                          Icons.history_rounded,
                          size: 18,
                          color: enabled ? c.accent : c.textMuted,
                        ),
                        const SizedBox(width: 10),
                        Expanded(
                          child: Text(
                            project.name,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: TextStyle(
                              fontSize: 15,
                              fontWeight: FontWeight.w600,
                              color: enabled ? c.textPrimary : c.textMuted,
                            ),
                          ),
                        ),
                        if (supported) ...[
                          if (project.panes.isNotEmpty)
                            Container(
                              margin: const EdgeInsets.only(right: 6),
                              padding: const EdgeInsets.symmetric(
                                horizontal: 7,
                                vertical: 2,
                              ),
                              decoration: BoxDecoration(
                                color: c.accentSoft,
                                borderRadius: BorderRadius.circular(99),
                              ),
                              child: Text(
                                '${project.panes.length}',
                                style: TextStyle(
                                  fontSize: 11.5,
                                  fontWeight: FontWeight.w600,
                                  color: c.accent,
                                ),
                              ),
                            ),
                          Icon(
                            Icons.chevron_right_rounded,
                            size: 19,
                            color: c.textMuted,
                          ),
                        ] else
                          Text(
                            s.historyProjectUnsupported,
                            style: TextStyle(
                              fontSize: 12,
                              color: c.textMuted,
                            ),
                          ),
                      ],
                    ),
                  ),
                ),
              ),
            ),
          );
      }
    }
    return widgets;
  }

  List<Widget> _buildProjectTreeWidgets(
    List<ProjectTreeNode> nodes,
    int depth,
    AppColors c,
  ) {
    final widgets = <Widget>[];
    for (final node in nodes) {
      switch (node) {
        case ProjectGroupNode g:
          final collapsed = _collapsedGroups.contains(g.key);
          widgets.add(
            Padding(
              padding: EdgeInsets.only(
                left: depth * 12.0,
                top: depth == 0 ? 10 : 6,
                bottom: 4,
              ),
              child: InkWell(
                borderRadius: BorderRadius.circular(10),
                onTap: () => setState(() {
                  if (!_collapsedGroups.remove(g.key)) {
                    _collapsedGroups.add(g.key);
                  }
                }),
                child: Padding(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 6,
                    vertical: 6,
                  ),
                  child: Row(
                    children: [
                      Icon(
                        collapsed
                            ? Icons.chevron_right_rounded
                            : Icons.keyboard_arrow_down_rounded,
                        size: 18,
                        color: c.textMuted,
                      ),
                      const SizedBox(width: 4),
                      Text(
                        g.name,
                        style: TextStyle(
                          fontSize: 13,
                          fontWeight: FontWeight.w700,
                          letterSpacing: 0.2,
                          color: c.textSecondary,
                        ),
                      ),
                      const SizedBox(width: 6),
                      Container(
                        padding: const EdgeInsets.symmetric(
                          horizontal: 6,
                          vertical: 1,
                        ),
                        decoration: BoxDecoration(
                          color: c.bgElevated,
                          borderRadius: BorderRadius.circular(99),
                        ),
                        child: Text(
                          '${g.activePaneCount}',
                          style: TextStyle(fontSize: 11, color: c.textMuted),
                        ),
                      ),
                    ],
                  ),
                ),
              ),
            ),
          );
          if (!collapsed) {
            widgets.addAll(_buildProjectTreeWidgets(g.children, depth + 1, c));
          }
        case ProjectLeafNode leaf:
          widgets.add(
            Padding(
              padding: EdgeInsets.only(left: depth * 12.0, bottom: 12),
              child: _ProjectSessionCard(
                project: leaf.project,
                controller: widget.controller,
                onOpenHistory: widget.controller.state.supportsHistory &&
                        leaf.project.canStartSession
                    ? () => _openProjectHistory(leaf.project)
                    : null,
              ),
            ),
          );
      }
    }
    return widgets;
  }

  @override
  Widget build(BuildContext context) {
    // 只听首页切片：镜像 / 历史 / 补全 / 附件单独变化时（终端帧、上传进度、补全结果）
    // 不重建整页——首页被镜像页盖住时仍挂载，以前会跟着每一帧整页重建。
    // 路由协调、报错计时、深链报错提示仍由 initState 里对整个 controller 的监听负责。
    return ListenableBuilder(
      listenable: widget.controller.homeListenable,
      builder: (context, _) {
        assert(() {
          HomeScreen.debugBuildCount++;
          return true;
        }());
        final c = context.appColors;
        final s = widget.controller.strings;
        final st = widget.controller.state;

        final showMain = widget.controller.showMainView;
        final showDesktopTrigger = st.savedDesktops.isNotEmpty || showMain;
        final offline = widget.controller.desktopOffline;
        final linkDown = widget.controller.linkDown;
        final hasSupportedProjects =
            st.projects.any((p) => p.canStartSession);
        final hasStartTargets =
            st.launchers.isNotEmpty || st.guiDrivers.isNotEmpty;
        final canStart = showMain &&
            !offline &&
            !linkDown &&
            hasStartTargets &&
            hasSupportedProjects &&
            st.starting == null;
        final String? fabDisabledHint = !showMain ||
                canStart ||
                linkDown ||
                st.starting != null
            ? null
            : offline
                ? s.fabDisabledOffline
                : !hasStartTargets
                    ? s.fabDisabledNoLaunchers
                    : s.fabDisabledNoProjects;

        return Scaffold(
          backgroundColor: c.bgBase,
          appBar: AppBar(
            title: showDesktopTrigger
                ? DesktopTriggerChip(
                    controller: widget.controller,
                    onTap: _openDesktopSwitcher,
                  )
                : Row(
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      Icon(Icons.terminal_rounded, size: 20, color: c.accent),
                      const SizedBox(width: 8),
                      Text(
                        s.appName,
                        style: TextStyle(
                          fontSize: 17,
                          fontWeight: FontWeight.w700,
                          color: c.textPrimary,
                        ),
                      ),
                    ],
                  ),
            actions: [
              IconButton(
                tooltip: s.scanQrAction,
                onPressed: _openQrScanner,
                icon: const Icon(Icons.qr_code_scanner_rounded, size: 22),
              ),
              IconButton(
                tooltip: s.settingsTitle,
                onPressed: () => showPreferencesSheet(
                  context: context,
                  controller: widget.controller,
                ),
                icon: Stack(
                  clipBehavior: Clip.none,
                  children: [
                    const Icon(Icons.tune_rounded, size: 22),
                    if (widget.controller.hasUpdateBadge)
                      Positioned(
                        right: -2,
                        top: -2,
                        child: Container(
                          width: 8,
                          height: 8,
                          decoration: BoxDecoration(
                            color: c.accent,
                            shape: BoxShape.circle,
                          ),
                        ),
                      ),
                  ],
                ),
              ),
            ],
          ),
          body: !widget.controller.initialized
              ? const Center(child: CircularProgressIndicator())
              : Column(
                  children: [
                    if (widget.controller.networkOffline)
                      Container(
                        width: double.infinity,
                        color: c.error.withValues(alpha: 0.14),
                        padding: const EdgeInsets.symmetric(
                          horizontal: 14,
                          vertical: 9,
                        ),
                        child: Row(
                          children: [
                            Icon(
                              Icons.wifi_off_rounded,
                              size: 16,
                              color: c.error,
                            ),
                            const SizedBox(width: 8),
                            Expanded(
                              child: Text(
                                s.networkOfflineBanner,
                                style: TextStyle(
                                  fontSize: 12.8,
                                  fontWeight: FontWeight.w500,
                                  color: c.error,
                                ),
                              ),
                            ),
                          ],
                        ),
                      ),
                    if (widget.controller.hasVisibleUpdateBanner)
                      UpdateStatusBanner(
                        controller: widget.controller,
                        onOpenSheet: () => showAppUpdateSheet(
                          context: context,
                          controller: widget.controller,
                        ),
                      ),
                    Expanded(
                      child: showMain
                          ? _buildMainView(context, c)
                          : _buildStatusView(context, c),
                    ),
                  ],
                ),
          floatingActionButton: showMain
              ? Column(
                  mainAxisSize: MainAxisSize.min,
                  crossAxisAlignment: CrossAxisAlignment.end,
                  children: [
                    if (fabDisabledHint != null)
                      Container(
                        margin: const EdgeInsets.only(bottom: 8),
                        padding: const EdgeInsets.symmetric(
                          horizontal: 10,
                          vertical: 5,
                        ),
                        decoration: BoxDecoration(
                          color: c.bgElevated,
                          borderRadius: BorderRadius.circular(10),
                          border: Border.all(color: c.borderSubtle, width: 0.8),
                        ),
                        child: Text(
                          fabDisabledHint,
                          style: TextStyle(
                            fontSize: 11.5,
                            color: c.textSecondary,
                          ),
                        ),
                      ),
                    FloatingActionButton.extended(
                      onPressed: canStart
                          ? () => showStartSessionSheet(
                                context: context,
                                controller: widget.controller,
                              )
                          : null,
                      backgroundColor: canStart ? c.accent : c.bgElevated,
                      foregroundColor: canStart ? Colors.white : c.textMuted,
                      icon: st.starting != null
                          ? const SizedBox(
                              width: 18,
                              height: 18,
                              child: CircularProgressIndicator(strokeWidth: 2),
                            )
                          : const Icon(Icons.add_rounded),
                      label: Text(s.startSessionFab),
                    ),
                  ],
                )
              : null,
        );
      },
    );
  }

  Widget _buildMainView(BuildContext context, AppColors c) {
    final s = widget.controller.strings;
    final st = widget.controller.state;
    final offline = widget.controller.desktopOffline;
    final linkDown = widget.controller.linkDown;
    final activeProjects = widget.controller.activeProjects;
    final tree = buildProjectTree(activeProjects);
    final allTree = buildProjectTree(st.projects);
    final showHistoryTab = st.supportsHistory;
    final activeTab = showHistoryTab ? _selectedTab : 0;

    return Column(
      children: [
        if (showHistoryTab)
          Container(
            width: double.infinity,
            padding: const EdgeInsets.fromLTRB(14, 10, 14, 6),
            decoration: BoxDecoration(
              color: c.bgSurface,
              border: Border(
                bottom: BorderSide(color: c.borderSubtle, width: 0.7),
              ),
            ),
            child: Row(
              children: [
                Expanded(
                  child: _HomeTabButton(
                    icon: Icons.chat_bubble_outline_rounded,
                    label: s.tabActive,
                    count: widget.controller.totalActivePanes,
                    selected: activeTab == 0,
                    onTap: () => setState(() => _selectedTab = 0),
                  ),
                ),
                const SizedBox(width: 8),
                Expanded(
                  child: _HomeTabButton(
                    icon: Icons.history_rounded,
                    label: s.tabHistory,
                    selected: activeTab == 1,
                    onTap: () => setState(() => _selectedTab = 1),
                  ),
                ),
              ],
            ),
          ),
        if (linkDown && !widget.controller.networkOffline)
          Container(
            width: double.infinity,
            color: c.accentSoft,
            padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 8),
            child: Row(
              children: [
                SizedBox(
                  width: 14,
                  height: 14,
                  child: CircularProgressIndicator(
                    strokeWidth: 2,
                    color: c.accent,
                  ),
                ),
                const SizedBox(width: 10),
                Expanded(
                  child: Text(
                    st.phase == UiPhase.reconnecting
                        ? s.reconnecting
                        : s.syncing,
                    style: TextStyle(
                      fontSize: 13,
                      fontWeight: FontWeight.w500,
                      color: c.accent,
                    ),
                  ),
                ),
                if (st.phase == UiPhase.reconnecting)
                  TextButton(
                    style: TextButton.styleFrom(
                      visualDensity: VisualDensity.compact,
                    ),
                    onPressed: widget.controller.retryNow,
                    child: Text(s.retryNow),
                  ),
              ],
            ),
          ),
        if (offline)
          Container(
            width: double.infinity,
            margin: const EdgeInsets.fromLTRB(14, 12, 14, 0),
            padding: const EdgeInsets.all(14),
            decoration: BoxDecoration(
              color: c.attention.withValues(alpha: 0.12),
              borderRadius: BorderRadius.circular(14),
              border: Border.all(color: c.attention.withValues(alpha: 0.4)),
            ),
            child: Row(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Icon(Icons.cloud_off_rounded, size: 20, color: c.attention),
                const SizedBox(width: 10),
                Expanded(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Text(
                        s.desktopOfflineTitle,
                        style: TextStyle(
                          fontSize: 14,
                          fontWeight: FontWeight.w600,
                          color: c.attention,
                        ),
                      ),
                      const SizedBox(height: 3),
                      Text(
                        s.desktopOfflineHint,
                        style: TextStyle(
                          fontSize: 12.5,
                          color: c.textSecondary,
                          height: 1.4,
                        ),
                      ),
                    ],
                  ),
                ),
              ],
            ),
          ),
        if (st.starting != null)
          Container(
            width: double.infinity,
            margin: const EdgeInsets.fromLTRB(14, 12, 14, 0),
            padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 11),
            decoration: BoxDecoration(
              color: c.accentSoft,
              borderRadius: BorderRadius.circular(12),
              border: Border.all(color: c.accent.withValues(alpha: 0.35)),
            ),
            child: Row(
              children: [
                SizedBox(
                  width: 15,
                  height: 15,
                  child: CircularProgressIndicator(
                    strokeWidth: 2,
                    color: c.accent,
                  ),
                ),
                const SizedBox(width: 10),
                Expanded(
                  child: Text(
                    st.starting!.mode == UiStartMode.resume
                        ? s.resumingBanner(st.starting!.projectName)
                        : s.startingBanner(st.starting!.projectName),
                    style: TextStyle(
                      fontSize: 13,
                      fontWeight: FontWeight.w500,
                      color: c.accent,
                    ),
                  ),
                ),
              ],
            ),
          ),
        if (st.startError != null)
          Container(
            width: double.infinity,
            margin: const EdgeInsets.fromLTRB(14, 12, 14, 0),
            padding: const EdgeInsets.fromLTRB(14, 10, 8, 10),
            decoration: BoxDecoration(
              color: c.error.withValues(alpha: 0.13),
              borderRadius: BorderRadius.circular(12),
              border: Border.all(color: c.error.withValues(alpha: 0.4)),
            ),
            child: Row(
              children: [
                Icon(Icons.error_outline_rounded, size: 18, color: c.error),
                const SizedBox(width: 8),
                Expanded(
                  child: Text(
                    _startErrorText(st.startError!),
                    style: TextStyle(
                      fontSize: 13,
                      color: c.error,
                      height: 1.35,
                    ),
                  ),
                ),
                IconButton(
                  visualDensity: VisualDensity.compact,
                  onPressed: widget.controller.clearStartError,
                  icon: Icon(Icons.close_rounded, size: 16, color: c.error),
                ),
              ],
            ),
          ),
        Expanded(
          child: RefreshIndicator(
            onRefresh: _onRefresh,
            color: c.accent,
            backgroundColor: c.bgSurface,
            child: activeTab == 1
                ? st.projects.isEmpty
                    ? ListView(
                        physics: const AlwaysScrollableScrollPhysics(),
                        padding: const EdgeInsets.symmetric(
                          horizontal: 28,
                          vertical: 84,
                        ),
                        children: [
                          Icon(
                            Icons.history_rounded,
                            size: 46,
                            color: c.textMuted.withValues(alpha: 0.7),
                          ),
                          const SizedBox(height: 16),
                          Text(
                            s.historyProjectsEmpty,
                            textAlign: TextAlign.center,
                            style: TextStyle(
                              fontSize: 16,
                              fontWeight: FontWeight.w600,
                              color: c.textPrimary,
                            ),
                          ),
                        ],
                      )
                    : ListView(
                        physics: const AlwaysScrollableScrollPhysics(),
                        padding: const EdgeInsets.fromLTRB(14, 14, 14, 96),
                        children: _buildHistoryProjectTree(
                          allTree,
                          0,
                          c,
                          offline || linkDown,
                        ),
                      )
                : activeProjects.isEmpty
                    ? ListView(
                        physics: const AlwaysScrollableScrollPhysics(),
                        padding: const EdgeInsets.symmetric(
                          horizontal: 28,
                          vertical: 84,
                        ),
                        children: [
                          Icon(
                            Icons.chat_bubble_outline_rounded,
                            size: 46,
                            color: c.textMuted.withValues(alpha: 0.7),
                          ),
                          const SizedBox(height: 16),
                          Text(
                            s.sessionsEmptyTitle,
                            textAlign: TextAlign.center,
                            style: TextStyle(
                              fontSize: 16.5,
                              fontWeight: FontWeight.w600,
                              color: c.textPrimary,
                            ),
                          ),
                          const SizedBox(height: 8),
                          Text(
                            s.sessionsEmptyHint,
                            textAlign: TextAlign.center,
                            style: TextStyle(
                              fontSize: 13.5,
                              color: c.textMuted,
                              height: 1.5,
                            ),
                          ),
                        ],
                      )
                    : ListView(
                        physics: const AlwaysScrollableScrollPhysics(),
                        padding: const EdgeInsets.fromLTRB(14, 14, 14, 96),
                        children: _buildProjectTreeWidgets(tree, 0, c),
                      ),
          ),
        ),
      ],
    );
  }

  Widget _buildStatusView(BuildContext context, AppColors c) {
    final s = widget.controller.strings;
    final st = widget.controller.state;
    final hasOtherDesktop = st.savedDesktops
        .any((d) => d.key != st.currentDesktopKey);
    final hasAnyDesktop = st.savedDesktops.isNotEmpty;

    final (icon, iconColor, title, hint, spinning) = switch (st.phase) {
      UiPhase.pairing => (
          Icons.qr_code_2_rounded,
          c.accent,
          s.pairing,
          st.currentRelayDisplay ?? '',
          true,
        ),
      UiPhase.connecting => (
          Icons.sync_rounded,
          c.accent,
          s.connecting,
          st.currentRelayDisplay ?? '',
          true,
        ),
      UiPhase.reconnecting => (
          Icons.sync_problem_rounded,
          c.attention,
          s.reconnecting,
          st.lastError != null
              ? s.localizeCoreError(st.lastError!)
              : (st.currentRelayDisplay ?? ''),
          true,
        ),
      UiPhase.revoked => (
          Icons.link_off_rounded,
          c.error,
          s.revokedTitle,
          s.revokedHint,
          false,
        ),
      UiPhase.rejected => (
          Icons.gpp_bad_outlined,
          c.error,
          _rejectText(st.rejectReason),
          st.currentRelayDisplay ?? '',
          false,
        ),
      UiPhase.idle || UiPhase.connected => (
          Icons.terminal_rounded,
          c.accent,
          s.appSubtitle,
          st.lastError != null
              ? '${s.localizeCoreError(st.lastError!)}\n\n${s.scanHint}'
              : s.scanHint,
          false,
        ),
    };

    return Center(
      child: SingleChildScrollView(
        padding: const EdgeInsets.symmetric(horizontal: 28, vertical: 32),
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 400),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: [
              Container(
                width: 68,
                height: 68,
                decoration: BoxDecoration(
                  color: iconColor.withValues(alpha: 0.14),
                  borderRadius: BorderRadius.circular(20),
                  border: Border.all(
                    color: iconColor.withValues(alpha: 0.35),
                  ),
                ),
                child: spinning
                    ? Padding(
                        padding: const EdgeInsets.all(20),
                        child: CircularProgressIndicator(
                          strokeWidth: 2.6,
                          color: iconColor,
                        ),
                      )
                    : Icon(icon, size: 34, color: iconColor),
              ),
              const SizedBox(height: 20),
              Text(
                title,
                textAlign: TextAlign.center,
                style: TextStyle(
                  fontSize: 19,
                  fontWeight: FontWeight.w700,
                  color: c.textPrimary,
                ),
              ),
              if (hint.isNotEmpty) ...[
                const SizedBox(height: 10),
                Text(
                  hint,
                  textAlign: TextAlign.center,
                  style: TextStyle(
                    fontSize: 14,
                    color: c.textSecondary,
                    height: 1.55,
                  ),
                ),
              ],
              const SizedBox(height: 28),
              if (st.phase == UiPhase.reconnecting) ...[
                FilledButton.icon(
                  onPressed: widget.controller.retryNow,
                  style: FilledButton.styleFrom(
                    minimumSize: const Size.fromHeight(48),
                    shape: RoundedRectangleBorder(
                      borderRadius: BorderRadius.circular(14),
                    ),
                  ),
                  icon: const Icon(Icons.refresh_rounded),
                  label: Text(s.retryNow),
                ),
                const SizedBox(height: 12),
              ],
              if (!spinning) ...[
                FilledButton.icon(
                  onPressed: _openQrScanner,
                  style: FilledButton.styleFrom(
                    minimumSize: const Size.fromHeight(50),
                    shape: RoundedRectangleBorder(
                      borderRadius: BorderRadius.circular(14),
                    ),
                  ),
                  icon: const Icon(Icons.qr_code_scanner_rounded),
                  label: Text(
                    s.scanQrAction,
                    style: const TextStyle(
                      fontSize: 15.5,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                ),
                const SizedBox(height: 12),
                OutlinedButton.icon(
                  onPressed: _openPasteSheet,
                  style: OutlinedButton.styleFrom(
                    minimumSize: const Size.fromHeight(48),
                    shape: RoundedRectangleBorder(
                      borderRadius: BorderRadius.circular(14),
                    ),
                  ),
                  icon: const Icon(Icons.link_rounded),
                  label: Text(s.pasteLinkAction),
                ),
              ],
              if (hasOtherDesktop ||
                  (st.phase == UiPhase.idle && hasAnyDesktop)) ...[
                const SizedBox(height: 12),
                TextButton.icon(
                  onPressed: _openDesktopSwitcher,
                  icon: const Icon(Icons.devices_rounded, size: 18),
                  label: Text(s.switchOtherDesktop),
                ),
              ],
            ],
          ),
        ),
      ),
    );
  }
}

class _ProjectSessionCard extends StatelessWidget {
  const _ProjectSessionCard({
    required this.project,
    required this.controller,
    this.onOpenHistory,
  });

  final UiProject project;
  final AppController controller;
  final VoidCallback? onOpenHistory;

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    final s = controller.strings;
    final linkDown = controller.linkDown;
    final offline = controller.desktopOffline;
    final historyDisabled = linkDown || offline;

    return Container(
      decoration: BoxDecoration(
        color: c.bgSurface,
        borderRadius: BorderRadius.circular(16),
        border: Border.all(color: c.borderSubtle, width: 0.9),
      ),
      clipBehavior: Clip.antiAlias,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Padding(
            padding: const EdgeInsets.fromLTRB(14, 10, 8, 8),
            child: Row(
              children: [
                Icon(Icons.folder_outlined, size: 16, color: c.textMuted),
                const SizedBox(width: 7),
                Expanded(
                  child: Text(
                    project.name,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(
                      fontSize: 13.5,
                      fontWeight: FontWeight.w700,
                      color: c.textSecondary,
                    ),
                  ),
                ),
                if (onOpenHistory != null)
                  InkWell(
                    borderRadius: BorderRadius.circular(8),
                    onTap: historyDisabled ? null : onOpenHistory,
                    child: Padding(
                      padding: const EdgeInsets.symmetric(
                        horizontal: 8,
                        vertical: 4,
                      ),
                      child: Row(
                        mainAxisSize: MainAxisSize.min,
                        children: [
                          Icon(
                            Icons.history_rounded,
                            size: 14,
                            color: historyDisabled
                                ? c.textMuted.withValues(alpha: 0.45)
                                : c.textSecondary,
                          ),
                          const SizedBox(width: 3),
                          Text(
                            s.historyQuickEntry,
                            style: TextStyle(
                              fontSize: 12,
                              fontWeight: FontWeight.w500,
                              color: historyDisabled
                                  ? c.textMuted.withValues(alpha: 0.45)
                                  : c.textSecondary,
                            ),
                          ),
                          Icon(
                            Icons.chevron_right_rounded,
                            size: 15,
                            color: historyDisabled
                                ? c.textMuted.withValues(alpha: 0.45)
                                : c.textMuted,
                          ),
                        ],
                      ),
                    ),
                  ),
              ],
            ),
          ),
          Divider(height: 1, color: c.borderSubtle),
          ...project.panes.asMap().entries.map((entry) {
            final idx = entry.key;
            final pane = entry.value;
            final lightKind = paneLightFromState(
              pane.status,
              pane.needsAttention,
            );
            final statusText = s.statusLabel(pane.status, pane.needsAttention);
            final statusColor = pane.needsAttention
                ? c.attention
                : switch (pane.status) {
                    'ai-working' => c.success,
                    'error' => c.error,
                    _ => c.textMuted,
                  };

            return Column(
              children: [
                if (idx > 0)
                  Divider(
                    height: 1,
                    indent: 14,
                    endIndent: 14,
                    color: c.borderSubtle.withValues(alpha: 0.7),
                  ),
                InkWell(
                  onTap: () {
                    HapticFeedback.selectionClick();
                    controller.openMirror(pane.paneId, pane.title);
                  },
                  onLongPress: linkDown || offline
                      ? null
                      : () {
                          HapticFeedback.mediumImpact();
                          showRenameSessionDialog(
                            context: context,
                            controller: controller,
                            paneId: pane.paneId,
                            currentTitle: pane.title,
                          );
                        },
                  child: Padding(
                    padding: const EdgeInsets.fromLTRB(14, 13, 6, 13),
                    child: Row(
                      children: [
                        StatusDot(kind: lightKind, size: 9),
                        const SizedBox(width: 11),
                        Expanded(
                          child: Column(
                            crossAxisAlignment: CrossAxisAlignment.start,
                            children: [
                              Row(
                                children: [
                                  if (pane.sessionKind == 'agent') ...[
                                    Container(
                                      padding: const EdgeInsets.symmetric(
                                        horizontal: 5,
                                        vertical: 1.5,
                                      ),
                                      decoration: BoxDecoration(
                                        color: c.accentSoft,
                                        borderRadius: BorderRadius.circular(5),
                                        border: Border.all(
                                          color: c.accent.withValues(alpha: 0.4),
                                          width: 0.7,
                                        ),
                                      ),
                                      child: Text(
                                        s.guiSessionBadge,
                                        style: TextStyle(
                                          fontSize: 10,
                                          fontWeight: FontWeight.w700,
                                          color: c.accent,
                                        ),
                                      ),
                                    ),
                                    const SizedBox(width: 6),
                                  ],
                                  Expanded(
                                    child: Text(
                                      pane.title,
                                      maxLines: 1,
                                      overflow: TextOverflow.ellipsis,
                                      style: TextStyle(
                                        fontSize: 15.5,
                                        fontWeight: FontWeight.w600,
                                        color: c.textPrimary,
                                      ),
                                    ),
                                  ),
                                ],
                              ),
                              const SizedBox(height: 3),
                              Text(
                                statusText,
                                style: TextStyle(
                                  fontSize: 12,
                                  color: statusColor,
                                  fontWeight: pane.needsAttention
                                      ? FontWeight.w600
                                      : FontWeight.w400,
                                ),
                              ),
                            ],
                          ),
                        ),
                        IconButton(
                          tooltip: s.renameTitle,
                          onPressed: linkDown || offline
                              ? null
                              : () => showRenameSessionDialog(
                                    context: context,
                                    controller: controller,
                                    paneId: pane.paneId,
                                    currentTitle: pane.title,
                                  ),
                          icon: Icon(
                            Icons.edit_outlined,
                            size: 18,
                            color: c.textMuted,
                          ),
                        ),
                        Icon(
                          Icons.chevron_right_rounded,
                          size: 20,
                          color: c.textMuted,
                        ),
                      ],
                    ),
                  ),
                ),
              ],
            );
          }),
        ],
      ),
    );
  }
}

class _HomeTabButton extends StatelessWidget {
  const _HomeTabButton({
    required this.icon,
    required this.label,
    required this.selected,
    required this.onTap,
    this.count,
  });

  final IconData icon;
  final String label;
  final bool selected;
  final VoidCallback onTap;
  final int? count;

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    return Material(
      color: selected ? c.accentSoft : c.bgBase,
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(11),
        side: BorderSide(
          color: selected ? c.accent.withValues(alpha: 0.45) : c.borderSubtle,
          width: 0.9,
        ),
      ),
      clipBehavior: Clip.antiAlias,
      child: InkWell(
        onTap: onTap,
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
          child: Row(
            mainAxisAlignment: MainAxisAlignment.center,
            children: [
              Icon(
                icon,
                size: 16.5,
                color: selected ? c.accent : c.textSecondary,
              ),
              const SizedBox(width: 6),
              Text(
                label,
                style: TextStyle(
                  fontSize: 13.5,
                  fontWeight: selected ? FontWeight.w700 : FontWeight.w500,
                  color: selected ? c.accent : c.textSecondary,
                ),
              ),
              if (count != null && count! > 0) ...[
                const SizedBox(width: 6),
                Container(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 6,
                    vertical: 1,
                  ),
                  decoration: BoxDecoration(
                    color: selected ? c.accent : c.bgElevated,
                    borderRadius: BorderRadius.circular(99),
                  ),
                  child: Text(
                    '$count',
                    style: TextStyle(
                      fontSize: 11,
                      fontWeight: FontWeight.w700,
                      color: selected ? Colors.white : c.textMuted,
                    ),
                  ),
                ),
              ],
            ],
          ),
        ),
      ),
    );
  }
}
