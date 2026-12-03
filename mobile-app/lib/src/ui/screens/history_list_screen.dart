import 'package:material_ui/material_ui.dart';
import 'package:flutter/services.dart';

import '../../rust/api/types.dart';
import '../../state/app_controller.dart';
import '../../theme/app_theme.dart';
import '../../utils/input_assist.dart';
import '../widgets/status_dot.dart';
import 'history_preview_screen.dart';

/// 项目历史会话列表页：支持搜索过滤、实时运行中徽章、进入只读预览与一键续接对话。
class HistoryListScreen extends StatefulWidget {
  const HistoryListScreen({
    super.key,
    required this.controller,
  });

  final AppController controller;

  @override
  State<HistoryListScreen> createState() => _HistoryListScreenState();
}

class _HistoryListScreenState extends State<HistoryListScreen> {
  final _searchController = TextEditingController();
  String _query = '';
  UiHistoryListState? _cachedList;
  bool _popped = false;

  @override
  void initState() {
    super.initState();
    _cachedList = widget.controller.state.historyList;
    widget.controller.addListener(_onUpdate);
  }

  @override
  void dispose() {
    widget.controller.removeListener(_onUpdate);
    _searchController.dispose();
    super.dispose();
  }

  void _onUpdate() {
    final list = widget.controller.state.historyList;
    if (list != null) {
      _cachedList = list;
      return;
    }

    // 切换桌面端、配对被吊销/拒绝导致 historyList 被清空时，自动收起本路由，
    // 避免滞留在旧桌面端的历史列表上。
    if (!_popped && mounted) {
      final route = ModalRoute.of(context);
      if (route != null && route.isActive) {
        _popped = true;
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (!mounted) return;
          final current = ModalRoute.of(context);
          if (current == null || !current.isActive) return;
          final nav = Navigator.of(context);
          if (current.isCurrent) {
            if (nav.canPop()) nav.pop();
          } else {
            nav.removeRoute(current);
          }
        });
      }
    }
  }

  String _historyErrorText(UiHistoryFailReason reason) {
    final s = widget.controller.strings;
    final code = switch (reason) {
      UiHistoryFailReason.desktopOffline => 'desktopOffline',
      UiHistoryFailReason.projectNotFound => 'projectNotFound',
      UiHistoryFailReason.notSupported => 'notSupported',
      UiHistoryFailReason.sessionNotFound => 'sessionNotFound',
      UiHistoryFailReason.unsupportedAgent => 'unsupportedAgent',
      UiHistoryFailReason.timeout => 'timeout',
      UiHistoryFailReason.readFailed => 'readFailed',
    };
    return s.historyErrorText(code);
  }

  String _startErrorText(UiStartError error) {
    final s = widget.controller.strings;
    final code = switch (error) {
      UiStartError.desktopOffline => 'desktopOffline',
      UiStartError.projectNotFound => 'projectNotFound',
      UiStartError.launcherNotFound => 'launcherNotFound',
      UiStartError.notSupported => 'notSupported',
      UiStartError.timeout => 'timeout',
      UiStartError.sessionNotFound => 'sessionNotFound',
      UiStartError.resumeUnsupported => 'resumeUnsupported',
      UiStartError.spawnFailed => 'spawnFailed',
    };
    return s.startErrorText(code);
  }

  Future<void> _openPreview(
    String projectId,
    String projectName,
    UiHistorySession session,
  ) async {
    HapticFeedback.selectionClick();
    widget.controller.openHistoryPreview(
      projectId: projectId,
      projectName: projectName,
      session: session,
    );
    await Navigator.of(context).push(
      MaterialPageRoute<void>(
        builder: (_) => HistoryPreviewScreen(controller: widget.controller),
      ),
    );
    if (widget.controller.state.historyPreview != null) {
      widget.controller.closeHistoryPreview();
    }
  }

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: widget.controller,
      builder: (context, _) {
        final c = context.appColors;
        final s = widget.controller.strings;
        final st = widget.controller.state;
        final list = st.historyList ?? _cachedList;
        if (st.historyList != null) _cachedList = st.historyList;

        if (list == null) {
          return Scaffold(backgroundColor: c.bgBase);
        }

        final offline = widget.controller.desktopOffline;
        final linkDown = widget.controller.linkDown;
        final cannotRequest = offline || linkDown;
        final needle = _query.trim().toLowerCase();
        final filtered = needle.isEmpty
            ? list.sessions
            : list.sessions.where((item) {
                return item.title.toLowerCase().contains(needle) ||
                    item.agent.toLowerCase().contains(needle) ||
                    item.agentLabel.toLowerCase().contains(needle);
              }).toList(growable: false);

        return PopScope(
          onPopInvokedWithResult: (didPop, _) {
            if (didPop) _popped = true;
          },
          child: Scaffold(
          backgroundColor: c.bgBase,
          appBar: AppBar(
            leading: IconButton(
              icon: const Icon(Icons.arrow_back_ios_new_rounded, size: 20),
              onPressed: () => Navigator.of(context).maybePop(),
            ),
            titleSpacing: 0,
            title: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(
                  list.projectName,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(
                    fontSize: 16,
                    fontWeight: FontWeight.w600,
                    color: c.textPrimary,
                  ),
                ),
                Text(
                  s.historyTitle,
                  style: TextStyle(fontSize: 11.5, color: c.textMuted),
                ),
              ],
            ),
            actions: [
              IconButton(
                tooltip: s.historyRefresh,
                onPressed: cannotRequest || list.loading
                    ? null
                    : widget.controller.refreshProjectHistory,
                icon: list.loading
                    ? SizedBox(
                        width: 18,
                        height: 18,
                        child: CircularProgressIndicator(
                          strokeWidth: 2,
                          color: c.accent,
                        ),
                      )
                    : const Icon(Icons.refresh_rounded, size: 21),
              ),
            ],
          ),
          body: Column(
            children: [
              if (offline)
                _HistoryBanner(
                  color: c.attention.withValues(alpha: 0.14),
                  fg: c.attention,
                  icon: Icons.cloud_off_rounded,
                  text: s.desktopOfflineTitle,
                )
              else if (linkDown)
                _HistoryBanner(
                  color: c.accentSoft,
                  fg: c.accent,
                  icon: Icons.sync_rounded,
                  text: s.reconnecting,
                ),
              if (st.starting != null)
                _HistoryBanner(
                  color: c.accentSoft,
                  fg: c.accent,
                  icon: Icons.play_circle_outline_rounded,
                  text: st.starting!.mode == UiStartMode.resume
                      ? s.resumingBanner(st.starting!.projectName)
                      : s.startingBanner(st.starting!.projectName),
                ),
              if (st.startError != null)
                _HistoryBanner(
                  color: c.error.withValues(alpha: 0.14),
                  fg: c.error,
                  icon: Icons.error_outline_rounded,
                  text: _startErrorText(st.startError!),
                  onDismiss: widget.controller.clearStartError,
                ),
              if (list.sessions.isNotEmpty)
                Padding(
                  padding: const EdgeInsets.fromLTRB(14, 10, 14, 6),
                  child: TextField(
                    controller: _searchController,
                    onChanged: (v) => setState(() => _query = v),
                    decoration: InputDecoration(
                      hintText: s.historySearchPlaceholder,
                      isDense: true,
                      prefixIcon: Icon(
                        Icons.search_rounded,
                        size: 19,
                        color: c.textMuted,
                      ),
                      suffixIcon: _query.isNotEmpty
                          ? IconButton(
                              onPressed: () {
                                _searchController.clear();
                                setState(() => _query = '');
                              },
                              icon: Icon(
                                Icons.close_rounded,
                                size: 17,
                                color: c.textMuted,
                              ),
                            )
                          : null,
                      contentPadding: const EdgeInsets.symmetric(
                        horizontal: 12,
                        vertical: 10,
                      ),
                    ),
                    style: TextStyle(fontSize: 14, color: c.textPrimary),
                  ),
                ),
              Expanded(
                child: list.loading && list.sessions.isEmpty
                    ? Center(
                        child: Column(
                          mainAxisSize: MainAxisSize.min,
                          children: [
                            CircularProgressIndicator(
                              strokeWidth: 2.2,
                              color: c.accent,
                            ),
                            const SizedBox(height: 12),
                            Text(
                              s.historyLoading,
                              style: TextStyle(
                                fontSize: 13.5,
                                color: c.textMuted,
                              ),
                            ),
                          ],
                        ),
                      )
                    : list.error != null && list.sessions.isEmpty
                        ? Center(
                            child: Padding(
                              padding: const EdgeInsets.all(24),
                              child: Column(
                                mainAxisSize: MainAxisSize.min,
                                children: [
                                  Icon(
                                    Icons.error_outline_rounded,
                                    size: 36,
                                    color: c.error,
                                  ),
                                  const SizedBox(height: 10),
                                  Text(
                                    _historyErrorText(list.error!),
                                    textAlign: TextAlign.center,
                                    style: TextStyle(
                                      fontSize: 14,
                                      color: c.textSecondary,
                                    ),
                                  ),
                                  const SizedBox(height: 14),
                                  OutlinedButton.icon(
                                    onPressed: cannotRequest
                                        ? null
                                        : widget
                                            .controller.refreshProjectHistory,
                                    icon: const Icon(Icons.refresh_rounded,
                                        size: 18),
                                    label: Text(s.historyRetry),
                                  ),
                                ],
                              ),
                            ),
                          )
                        : filtered.isEmpty
                            ? Center(
                                child: Text(
                                  list.sessions.isEmpty
                                      ? s.historyEmpty
                                      : s.historyEmptyFiltered,
                                  style: TextStyle(
                                    fontSize: 14,
                                    color: c.textMuted,
                                  ),
                                ),
                              )
                            : RefreshIndicator(
                                onRefresh: () async {
                                  if (!cannotRequest) {
                                    widget.controller.refreshProjectHistory();
                                  }
                                },
                                color: c.accent,
                                backgroundColor: c.bgSurface,
                                child: ListView.separated(
                                  padding: const EdgeInsets.fromLTRB(
                                    14,
                                    8,
                                    14,
                                    28,
                                  ),
                                  itemCount: filtered.length,
                                  separatorBuilder: (_, _) =>
                                      const SizedBox(height: 8),
                                  itemBuilder: (context, idx) {
                                    final session = filtered[idx];
                                    final livePane = session.livePaneId != null
                                        ? widget.controller
                                            .findPane(session.livePaneId!)
                                        : null;
                                    final isLive = livePane != null;
                                    final liveLight = livePane == null
                                        ? null
                                        : paneLightFromState(
                                            livePane.status,
                                            livePane.needsAttention,
                                          );
                                    final timeText = formatRelativeTime(
                                      session.timestamp,
                                      s,
                                    );
                                    final canAct = isLive ||
                                        (session.canResume &&
                                            !cannotRequest &&
                                            st.starting == null);

                                    return Material(
                                      color: c.bgSurface,
                                      shape: RoundedRectangleBorder(
                                        borderRadius: BorderRadius.circular(14),
                                        side: BorderSide(
                                          color: c.borderSubtle,
                                          width: 0.85,
                                        ),
                                      ),
                                      clipBehavior: Clip.antiAlias,
                                      child: InkWell(
                                        onTap: cannotRequest
                                            ? null
                                            : () => _openPreview(
                                                  list.projectId,
                                                  list.projectName,
                                                  session,
                                                ),
                                        child: Padding(
                                          padding: const EdgeInsets.fromLTRB(
                                            14,
                                            12,
                                            10,
                                            12,
                                          ),
                                          child: Row(
                                            children: [
                                              Expanded(
                                                child: Column(
                                                  crossAxisAlignment:
                                                      CrossAxisAlignment.start,
                                                  children: [
                                                    Text(
                                                      session.title.isNotEmpty
                                                          ? session.title
                                                          : session.agentLabel,
                                                      maxLines: 2,
                                                      overflow:
                                                          TextOverflow.ellipsis,
                                                      style: TextStyle(
                                                        fontSize: 14.5,
                                                        fontWeight:
                                                            FontWeight.w600,
                                                        color: c.textPrimary,
                                                        height: 1.35,
                                                      ),
                                                    ),
                                                    const SizedBox(height: 6),
                                                    Wrap(
                                                      spacing: 8,
                                                      runSpacing: 4,
                                                      crossAxisAlignment:
                                                          WrapCrossAlignment
                                                              .center,
                                                      children: [
                                                        Container(
                                                          padding:
                                                              const EdgeInsets
                                                                  .symmetric(
                                                            horizontal: 7,
                                                            vertical: 2,
                                                          ),
                                                          decoration:
                                                              BoxDecoration(
                                                            color: c.bgElevated,
                                                            borderRadius:
                                                                BorderRadius
                                                                    .circular(
                                                                        6),
                                                          ),
                                                          child: Text(
                                                            session.agentLabel,
                                                            style: TextStyle(
                                                              fontSize: 11.5,
                                                              fontWeight:
                                                                  FontWeight
                                                                      .w600,
                                                              color: c
                                                                  .textSecondary,
                                                            ),
                                                          ),
                                                        ),
                                                        if (liveLight != null)
                                                          Container(
                                                            padding:
                                                                const EdgeInsets
                                                                    .symmetric(
                                                              horizontal: 7,
                                                              vertical: 2,
                                                            ),
                                                            decoration:
                                                                BoxDecoration(
                                                              color: c.success
                                                                  .withValues(
                                                                      alpha:
                                                                          0.14),
                                                              borderRadius:
                                                                  BorderRadius
                                                                      .circular(
                                                                          99),
                                                            ),
                                                            child: Row(
                                                              mainAxisSize:
                                                                  MainAxisSize
                                                                      .min,
                                                              children: [
                                                                StatusDot(
                                                                  kind:
                                                                      liveLight,
                                                                  size: 6.5,
                                                                ),
                                                                const SizedBox(
                                                                    width: 5),
                                                                Text(
                                                                  s.historyRunningBadge,
                                                                  style:
                                                                      TextStyle(
                                                                    fontSize:
                                                                        11,
                                                                    fontWeight:
                                                                        FontWeight
                                                                            .w600,
                                                                    color: c
                                                                        .success,
                                                                  ),
                                                                ),
                                                              ],
                                                            ),
                                                          ),
                                                        if (timeText.isNotEmpty)
                                                          Text(
                                                            timeText,
                                                            style: TextStyle(
                                                              fontSize: 11.5,
                                                              color:
                                                                  c.textMuted,
                                                            ),
                                                          ),
                                                      ],
                                                    ),
                                                  ],
                                                ),
                                              ),
                                              if (isLive ||
                                                  session.canResume) ...[
                                                const SizedBox(width: 8),
                                                isLive
                                                    ? FilledButton.tonal(
                                                        style: FilledButton
                                                            .styleFrom(
                                                          visualDensity:
                                                              VisualDensity
                                                                  .compact,
                                                          padding:
                                                              const EdgeInsets
                                                                  .symmetric(
                                                            horizontal: 11,
                                                            vertical: 6,
                                                          ),
                                                        ),
                                                        onPressed: canAct
                                                            ? () {
                                                                HapticFeedback
                                                                    .lightImpact();
                                                                widget
                                                                    .controller
                                                                    .resumeAiSession(
                                                                  projectId: list
                                                                      .projectId,
                                                                  projectName: list
                                                                      .projectName,
                                                                  session:
                                                                      session,
                                                                );
                                                              }
                                                            : null,
                                                        child: Text(
                                                          s.historyOpenLive,
                                                          style:
                                                              const TextStyle(
                                                            fontSize: 12.5,
                                                          ),
                                                        ),
                                                      )
                                                    : OutlinedButton(
                                                        style: OutlinedButton
                                                            .styleFrom(
                                                          visualDensity:
                                                              VisualDensity
                                                                  .compact,
                                                          padding:
                                                              const EdgeInsets
                                                                  .symmetric(
                                                            horizontal: 11,
                                                            vertical: 6,
                                                          ),
                                                        ),
                                                        onPressed: canAct
                                                            ? () {
                                                                HapticFeedback
                                                                    .lightImpact();
                                                                widget
                                                                    .controller
                                                                    .resumeAiSession(
                                                                  projectId: list
                                                                      .projectId,
                                                                  projectName: list
                                                                      .projectName,
                                                                  session:
                                                                      session,
                                                                );
                                                              }
                                                            : null,
                                                        child: Text(
                                                          s.historyContinue,
                                                          style:
                                                              const TextStyle(
                                                            fontSize: 12.5,
                                                          ),
                                                        ),
                                                      ),
                                              ],
                                            ],
                                          ),
                                        ),
                                      ),
                                    );
                                  },
                                ),
                              ),
              ),
            ],
          ),
        ),
        );
      },
    );
  }
}

class _HistoryBanner extends StatelessWidget {
  const _HistoryBanner({
    required this.color,
    required this.fg,
    required this.icon,
    required this.text,
    this.onDismiss,
  });

  final Color color;
  final Color fg;
  final IconData icon;
  final String text;
  final VoidCallback? onDismiss;

  @override
  Widget build(BuildContext context) {
    return Container(
      width: double.infinity,
      color: color,
      padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 8),
      child: Row(
        children: [
          Icon(icon, size: 16, color: fg),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              text,
              style: TextStyle(
                fontSize: 12.5,
                fontWeight: FontWeight.w500,
                color: fg,
              ),
            ),
          ),
          if (onDismiss != null)
            IconButton(
              visualDensity: VisualDensity.compact,
              onPressed: onDismiss,
              icon: Icon(Icons.close_rounded, size: 16, color: fg),
            ),
        ],
      ),
    );
  }
}
