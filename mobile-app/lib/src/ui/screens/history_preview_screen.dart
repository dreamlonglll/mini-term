import 'package:flutter/rendering.dart';
import 'package:material_ui/material_ui.dart';
import 'package:flutter/services.dart';

import '../../rust/api/types.dart';
import '../../state/app_controller.dart';
import '../../theme/app_theme.dart';
import '../../utils/input_assist.dart';
import '../widgets/mirror_widgets.dart';

/// 历史会话只读预览页：复用对话渲染组件、支持顶部加载更早历史与底部一键续接对话。
class HistoryPreviewScreen extends StatefulWidget {
  const HistoryPreviewScreen({
    super.key,
    required this.controller,
  });

  final AppController controller;

  @override
  State<HistoryPreviewScreen> createState() => _HistoryPreviewScreenState();
}

class _HistoryPreviewScreenState extends State<HistoryPreviewScreen> {
  final _scrollController = ScrollController();
  final Set<int> _expandedToolGroups = {};
  final GlobalKey _centerKey = GlobalKey();
  UiHistoryPreviewState? _cachedPreview;
  int? _anchorRowKey;
  bool _scrolledInitial = false;
  bool _popped = false;

  @override
  void initState() {
    super.initState();
    _cachedPreview = widget.controller.state.historyPreview;
    _scrollController.addListener(_onScroll);
    widget.controller.addListener(_onUpdate);
    _maybeInitialScroll();
  }

  @override
  void dispose() {
    widget.controller.removeListener(_onUpdate);
    _scrollController.removeListener(_onScroll);
    _scrollController.dispose();
    super.dispose();
  }

  void _onScroll() {
    if (!_scrolledInitial || !_scrollController.hasClients) return;
    final pos = _scrollController.position;
    if (pos.userScrollDirection != ScrollDirection.reverse &&
        pos.pixels <= pos.minScrollExtent + 48) {
      final preview = widget.controller.state.historyPreview;
      if (preview != null &&
          preview.hasMore &&
          !preview.loadingOlder &&
          preview.rows.isNotEmpty &&
          !widget.controller.desktopOffline &&
          !widget.controller.linkDown) {
        widget.controller.loadOlderHistoryPreview();
      }
    }
  }

  void _maybeInitialScroll() {
    final preview = widget.controller.state.historyPreview;
    if (preview != null && preview.loaded && !_scrolledInitial) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (!mounted || !_scrollController.hasClients) return;
        final pos = _scrollController.position;
        final target = (pos.maxScrollExtent <= 0 && pos.minScrollExtent < 0)
            ? pos.minScrollExtent
            : pos.maxScrollExtent;
        _scrollController.jumpTo(target);
        _scrolledInitial = true;
      });
    }
  }

  void _onUpdate() {
    final preview = widget.controller.state.historyPreview;
    if (preview != null) {
      _cachedPreview = preview;
      _maybeInitialScroll();
      return;
    }

    // 若因恢复成功（进入实时镜像）或切桌面导致 historyPreview 被清空，自动收起预览路由：
    // 若 MirrorScreen 已被压在本页之上（isCurrent == false），用 removeRoute 无痕摘除本路由，
    // 保证用户从实时镜像返回时直接回到历史列表并看到「运行中」徽章。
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

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: widget.controller,
      builder: (context, _) {
        final c = context.appColors;
        final s = widget.controller.strings;
        final st = widget.controller.state;
        final preview = st.historyPreview ?? _cachedPreview;

        if (preview == null) {
          return Scaffold(backgroundColor: c.bgBase);
        }

        final offline = widget.controller.desktopOffline;
        final linkDown = widget.controller.linkDown;
        final cannotRequest = offline || linkDown;
        final hasLivePane = preview.session.livePaneId != null &&
            widget.controller.findPane(preview.session.livePaneId!) != null;
        final canResume = preview.session.canResume;
        final actionDisabled = hasLivePane
            ? false
            : !canResume || cannotRequest || st.starting != null;

        final buttonLabel = hasLivePane
            ? s.historyOpenLiveConversation
            : !canResume
                ? s.historyResumeUnsupported
                : st.starting != null
                    ? s.resumingBanner(preview.projectName)
                    : s.historyContinueConversation;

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
                    preview.session.title.isNotEmpty
                        ? preview.session.title
                        : preview.session.agentLabel,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(
                      fontSize: 15.5,
                      fontWeight: FontWeight.w600,
                      color: c.textPrimary,
                    ),
                  ),
                  Text(
                    '${preview.projectName} · ${preview.session.agentLabel}',
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(fontSize: 11.5, color: c.textMuted),
                  ),
                ],
              ),
            ),
            body: Column(
              children: [
                if (offline)
                  Container(
                    width: double.infinity,
                    color: c.attention.withValues(alpha: 0.14),
                    padding:
                        const EdgeInsets.symmetric(horizontal: 14, vertical: 8),
                    child: Text(
                      s.desktopOfflineTitle,
                      style: TextStyle(
                        fontSize: 12.5,
                        color: c.attention,
                        fontWeight: FontWeight.w500,
                      ),
                    ),
                  ),
                if (st.startError != null)
                  Container(
                    width: double.infinity,
                    color: c.error.withValues(alpha: 0.14),
                    padding:
                        const EdgeInsets.fromLTRB(14, 6, 8, 6),
                    child: Row(
                      children: [
                        Expanded(
                          child: Text(
                            _startErrorText(st.startError!),
                            style: TextStyle(fontSize: 12.5, color: c.error),
                          ),
                        ),
                        IconButton(
                          visualDensity: VisualDensity.compact,
                          onPressed: widget.controller.clearStartError,
                          icon: Icon(Icons.close_rounded,
                              size: 16, color: c.error),
                        ),
                      ],
                    ),
                  ),
                Expanded(
                  child: !preview.loaded && preview.error == null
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
                                s.mirrorLoading,
                                style:
                                    TextStyle(fontSize: 13, color: c.textMuted),
                              ),
                            ],
                          ),
                        )
                      : preview.error != null && preview.rows.isEmpty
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
                                      _historyErrorText(preview.error!),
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
                                          : () => widget.controller
                                                  .openHistoryPreview(
                                                projectId: preview.projectId,
                                                projectName:
                                                    preview.projectName,
                                                session: preview.session,
                                              ),
                                      icon: const Icon(Icons.refresh_rounded,
                                          size: 18),
                                      label: Text(s.historyRetry),
                                    ),
                                  ],
                                ),
                              ),
                            )
                          : preview.rows.isEmpty
                              ? Center(
                                  child: Text(
                                    s.historyPreviewEmpty,
                                    style: TextStyle(
                                      fontSize: 14,
                                      color: c.textMuted,
                                    ),
                                  ),
                                )
                              : () {
                                  final anchored = splitRowsAroundAnchor(
                                    preview.rows,
                                    _anchorRowKey,
                                  );
                                  _anchorRowKey = anchored.anchorKey;

                                  Widget buildRow(UiMirrorRow row) {
                                    return KeyedSubtree(
                                      key: ValueKey(row.key),
                                      child: switch (row.kind) {
                                        UiMirrorRowKind.message =>
                                          MirrorMessageCard(
                                            message: row.message!,
                                            strings: s,
                                          ),
                                        UiMirrorRowKind.interrupt =>
                                          InterruptRowWidget(
                                            message: row.message!,
                                            strings: s,
                                          ),
                                        UiMirrorRowKind.tools => ToolGroupCard(
                                            tools: row.tools,
                                            expanded: _expandedToolGroups
                                                .contains(row.key),
                                            strings: s,
                                            onToggle: () => setState(() {
                                              if (!_expandedToolGroups
                                                  .remove(row.key)) {
                                                _expandedToolGroups
                                                    .add(row.key);
                                              }
                                            }),
                                          ),
                                        UiMirrorRowKind.question =>
                                          QuestionCardWidget(
                                            row: row,
                                            strings: s,
                                            canInteract: false,
                                            sending: false,
                                            answeredProgress: 0,
                                            readOnly: true,
                                            onSubmitAnswers: (_, _, _) async =>
                                                false,
                                          ),
                                        UiMirrorRowKind.approval =>
                                          ApprovalCardWidget(
                                            row: row,
                                            strings: s,
                                            canInteract: false,
                                            sending: false,
                                            readOnly: true,
                                            onReply: (
                                              _,
                                              _, {
                                              reason,
                                              suggestionPayload,
                                            }) async =>
                                                false,
                                          ),
                                        UiMirrorRowKind.approvalResolved =>
                                          ApprovalResolvedRowWidget(
                                            message: row.message!,
                                            strings: s,
                                          ),
                                        UiMirrorRowKind.thinking =>
                                          ThinkingCardWidget(
                                            message: row.message!,
                                            strings: s,
                                          ),
                                        UiMirrorRowKind.plan => PlanCardWidget(
                                            message: row.message!,
                                            strings: s,
                                          ),
                                        UiMirrorRowKind.notice =>
                                          NoticeRowWidget(
                                            message: row.message!,
                                            strings: s,
                                          ),
                                      },
                                    );
                                  }

                                  return CustomScrollView(
                                    controller: _scrollController,
                                    center: _centerKey,
                                    slivers: [
                                      if (preview.hasMore)
                                        SliverPadding(
                                          padding: const EdgeInsets.fromLTRB(
                                            14,
                                            12,
                                            14,
                                            10,
                                          ),
                                          sliver: SliverToBoxAdapter(
                                            child: Center(
                                              child: OutlinedButton.icon(
                                                onPressed:
                                                    preview.loadingOlder ||
                                                            cannotRequest
                                                        ? null
                                                        : widget.controller
                                                            .loadOlderHistoryPreview,
                                                icon: preview.loadingOlder
                                                    ? const SizedBox(
                                                        width: 14,
                                                        height: 14,
                                                        child:
                                                            CircularProgressIndicator(
                                                          strokeWidth: 2,
                                                        ),
                                                      )
                                                    : const Icon(
                                                        Icons.history_rounded,
                                                        size: 16,
                                                      ),
                                                label: Text(
                                                  preview.loadingOlder
                                                      ? s.loadingOlder
                                                      : s.loadOlder,
                                                ),
                                              ),
                                            ),
                                          ),
                                        ),
                                      if (anchored.olderReversed.isNotEmpty)
                                        SliverPadding(
                                          padding: EdgeInsets.fromLTRB(
                                            14,
                                            preview.hasMore ? 0 : 12,
                                            14,
                                            0,
                                          ),
                                          sliver: SliverList.builder(
                                            itemCount:
                                                anchored.olderReversed.length,
                                            itemBuilder: (_, idx) => buildRow(
                                              anchored.olderReversed[idx],
                                            ),
                                          ),
                                        ),
                                      SliverPadding(
                                        key: _centerKey,
                                        padding: EdgeInsets.fromLTRB(
                                          14,
                                          (preview.hasMore ||
                                                  anchored.olderReversed
                                                      .isNotEmpty)
                                              ? 0
                                              : 12,
                                          14,
                                          20,
                                        ),
                                        sliver: SliverList.builder(
                                          itemCount: anchored.newer.length,
                                          itemBuilder: (_, idx) => buildRow(
                                            anchored.newer[idx],
                                          ),
                                        ),
                                      ),
                                    ],
                                  );
                                }(),
                ),
                // 底部继续对话操作栏
                Container(
                  width: double.infinity,
                  decoration: BoxDecoration(
                    color: c.bgSurface,
                    border: Border(
                      top: BorderSide(color: c.borderSubtle, width: 0.75),
                    ),
                  ),
                  child: SafeArea(
                    top: false,
                    child: Padding(
                      padding: const EdgeInsets.fromLTRB(14, 10, 14, 12),
                      child: FilledButton.icon(
                        style: FilledButton.styleFrom(
                          minimumSize: const Size.fromHeight(46),
                          shape: RoundedRectangleBorder(
                            borderRadius: BorderRadius.circular(13),
                          ),
                        ),
                        onPressed: actionDisabled
                            ? null
                            : () {
                                HapticFeedback.lightImpact();
                                widget.controller.resumeAiSession(
                                  projectId: preview.projectId,
                                  projectName: preview.projectName,
                                  session: preview.session,
                                );
                              },
                        icon: st.starting != null
                            ? const SizedBox(
                                width: 16,
                                height: 16,
                                child: CircularProgressIndicator(
                                  strokeWidth: 2,
                                  color: Colors.white,
                                ),
                              )
                            : Icon(
                                hasLivePane
                                    ? Icons.forum_rounded
                                    : Icons.play_arrow_rounded,
                                size: 20,
                              ),
                        label: Text(
                          buttonLabel,
                          style: const TextStyle(
                            fontSize: 15,
                            fontWeight: FontWeight.w600,
                          ),
                        ),
                      ),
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
