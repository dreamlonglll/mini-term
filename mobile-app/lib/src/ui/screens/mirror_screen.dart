import 'dart:async';

import 'package:material_ui/material_ui.dart';
import 'package:flutter/services.dart';

import '../../rust/api/types.dart';
import '../../state/app_controller.dart';
import '../../theme/app_theme.dart';
import '../widgets/mirror_widgets.dart';
import '../widgets/rename_session_dialog.dart';
import '../widgets/status_dot.dart';

/// 实时对话镜像页：完全原生的软键盘联动、平滑锚定滚动、提问卡片作答与单槽指令发送。
class MirrorScreen extends StatefulWidget {
  const MirrorScreen({
    super.key,
    required this.controller,
  });

  final AppController controller;

  @override
  State<MirrorScreen> createState() => _MirrorScreenState();
}

class _MirrorScreenState extends State<MirrorScreen> {
  final _scrollController = ScrollController();
  final _inputController = TextEditingController();
  final _inputFocus = FocusNode();
  final Set<int> _expandedToolGroups = {};

  bool _atBottom = true;
  int _lastTailKey = -1;
  int _lastRowCount = 0;
  String? _lastSentText;
  String? _lastSentCommandId;
  String? _lastReceiptId;
  Timer? _receiptClearTimer;
  bool _popped = false;
  UiMirrorState? _cachedMirror;

  @override
  void initState() {
    super.initState();
    _cachedMirror = widget.controller.state.mirror;
    _scrollController.addListener(_onScroll);
    widget.controller.addListener(_onControllerUpdate);
    _syncScrollSnapshot(initial: true);
  }

  @override
  void dispose() {
    _receiptClearTimer?.cancel();
    widget.controller.removeListener(_onControllerUpdate);
    _scrollController.removeListener(_onScroll);
    _scrollController.dispose();
    _inputController.dispose();
    _inputFocus.dispose();
    super.dispose();
  }

  void _onScroll() {
    if (!_scrollController.hasClients) return;
    final pos = _scrollController.position;
    final nearBottom = (pos.maxScrollExtent - pos.pixels) < 56;
    if (nearBottom != _atBottom) {
      setState(() => _atBottom = nearBottom);
    }
  }

  void _jumpToBottom({bool animated = true}) {
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!_scrollController.hasClients) return;
      final target = _scrollController.position.maxScrollExtent;
      if (animated) {
        _scrollController.animateTo(
          target,
          duration: const Duration(milliseconds: 220),
          curve: Curves.easeOutCubic,
        );
      } else {
        _scrollController.jumpTo(target);
      }
      if (!_atBottom && mounted) {
        setState(() => _atBottom = true);
      }
    });
  }

  void _syncScrollSnapshot({bool initial = false}) {
    final mirror = widget.controller.state.mirror;
    if (mirror == null) return;
    final count = mirror.rows.length;
    final tailKey = count > 0 ? mirror.rows.last.key : -1;

    if (initial || (_lastRowCount == 0 && count > 0)) {
      _lastRowCount = count;
      _lastTailKey = tailKey;
      _jumpToBottom(animated: false);
      return;
    }

    if (tailKey != _lastTailKey && tailKey > _lastTailKey) {
      _lastRowCount = count;
      _lastTailKey = tailKey;
      if (_atBottom) {
        _jumpToBottom(animated: true);
      }
      return;
    }

    _lastRowCount = count;
    _lastTailKey = tailKey;
  }

  void _onControllerUpdate() {
    final mirror = widget.controller.state.mirror;

    if (mirror != null) {
      _cachedMirror = mirror;
    } else {
      // 仅在本页仍是当前活跃顶层路由、且不是用户已触发返回时才自动退出
      // （避免用户返回后 HomeScreen.then 调 closeMirror 引发二次 pop）。
      if (!_popped && mounted) {
        final route = ModalRoute.of(context);
        if (route != null && route.isActive && route.isCurrent) {
          _popped = true;
          WidgetsBinding.instance.addPostFrameCallback((_) {
            if (!mounted) return;
            final currentRoute = ModalRoute.of(context);
            if (currentRoute != null &&
                currentRoute.isActive &&
                currentRoute.isCurrent &&
                Navigator.of(context).canPop()) {
              Navigator.of(context).pop();
            }
          });
        }
      }
      return;
    }

    // 处理指令回执：确定写入成功且草稿未改动时清空输入框；ok 回执 2.5s 自动淡出。
    final receipt = mirror.receipt;
    if (receipt != null && receipt.commandId != _lastReceiptId) {
      _lastReceiptId = receipt.commandId;
      if (receipt.kind == UiReceiptKind.ok &&
          _lastSentCommandId == receipt.commandId &&
          _lastSentText != null &&
          _inputController.text.trim() == _lastSentText) {
        _inputController.clear();
        _lastSentText = null;
        _lastSentCommandId = null;
      }
      _receiptClearTimer?.cancel();
      if (receipt.kind == UiReceiptKind.ok) {
        _receiptClearTimer = Timer(const Duration(milliseconds: 2600), () {
          if (mounted) widget.controller.clearCommandReceipt();
        });
      }
    }

    _syncScrollSnapshot();
  }

  Future<void> _send() async {
    final text = _inputController.text.trim();
    if (text.isEmpty) return;
    HapticFeedback.lightImpact();
    final cmdId = await widget.controller.sendCommand(text);
    if (cmdId != null) {
      _lastSentCommandId = cmdId;
      _lastSentText = text;
    }
  }

  String _receiptText(UiCommandReceipt receipt) {
    final s = widget.controller.strings;
    switch (receipt.kind) {
      case UiReceiptKind.ok:
        return s.receiptOk;
      case UiReceiptKind.failed:
        final reason = switch (receipt.failReason) {
          UiCommandFailReason.desktopOffline => 'desktopOffline',
          UiCommandFailReason.paneNotFound => 'paneNotFound',
          UiCommandFailReason.writeFailed => 'writeFailed',
          UiCommandFailReason.questionNotPending => 'questionNotPending',
          UiCommandFailReason.attachmentNotReady => 'attachmentNotReady',
          null => null,
        };
        return s.receiptFail(reason);
      case UiReceiptKind.unknown:
        final cause = switch (receipt.unknownCause) {
          UiCommandUnknownCause.disconnected => 'disconnected',
          UiCommandUnknownCause.desktopOffline => 'desktopOffline',
          UiCommandUnknownCause.timeout || null => 'timeout',
        };
        return s.receiptUnknown(cause);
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
        final mirror = st.mirror ?? _cachedMirror;

        if (mirror == null) {
          return Scaffold(backgroundColor: c.bgBase);
        }

        final pane = widget.controller.findPane(mirror.paneId);
        final status = pane?.status ?? (mirror.closed ? 'error' : 'ai-idle');
        final needsAttention = pane?.needsAttention ?? false;
        final lightKind = paneLightFromState(status, needsAttention);

        final linkDown = widget.controller.linkDown;
        final offline = widget.controller.desktopOffline;
        final sending = mirror.pendingCommandId != null;
        final canSend = !mirror.closed && !linkDown && !offline && !sending;

        final placeholder = mirror.closed
            ? s.inputClosedPlaceholder
            : offline
                ? s.inputOfflinePlaceholder
                : linkDown
                    ? s.inputLinkDownPlaceholder
                    : s.inputPlaceholder;

        return PopScope(
          onPopInvokedWithResult: (didPop, _) {
            if (didPop) _popped = true;
          },
          child: Scaffold(
            backgroundColor: c.bgBase,
            resizeToAvoidBottomInset: true,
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
                  mirror.title,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(
                    fontSize: 16,
                    fontWeight: FontWeight.w600,
                    color: c.textPrimary,
                  ),
                ),
                const SizedBox(height: 2),
                Row(
                  children: [
                    StatusDot(kind: lightKind, size: 7),
                    const SizedBox(width: 6),
                    Text(
                      s.statusLabel(status, needsAttention),
                      style: TextStyle(
                        fontSize: 11.5,
                        color: needsAttention ? c.attention : c.textMuted,
                        fontWeight:
                            needsAttention ? FontWeight.w600 : FontWeight.w400,
                      ),
                    ),
                  ],
                ),
              ],
            ),
            actions: [
              IconButton(
                tooltip: s.renameTitle,
                onPressed: linkDown || offline || mirror.closed
                    ? null
                    : () => showRenameSessionDialog(
                          context: context,
                          controller: widget.controller,
                          paneId: mirror.paneId,
                          currentTitle: mirror.title,
                        ),
                icon: const Icon(Icons.edit_outlined, size: 20),
              ),
            ],
          ),
          body: Column(
            children: [
              if (linkDown)
                _TopNoticeBanner(
                  color: c.accentSoft,
                  textColor: c.accent,
                  icon: Icons.sync_rounded,
                  text: st.phase == UiPhase.reconnecting
                      ? s.reconnecting
                      : s.syncing,
                  actionLabel:
                      st.phase == UiPhase.reconnecting ? s.retryNow : null,
                  onAction: st.phase == UiPhase.reconnecting
                      ? widget.controller.retryNow
                      : null,
                )
              else if (offline)
                _TopNoticeBanner(
                  color: c.attention.withValues(alpha: 0.14),
                  textColor: c.attention,
                  icon: Icons.cloud_off_rounded,
                  text: s.desktopOfflineTitle,
                ),
              if (mirror.closed)
                _TopNoticeBanner(
                  color: c.error.withValues(alpha: 0.14),
                  textColor: c.error,
                  icon: Icons.stop_circle_outlined,
                  text: s.paneClosedBanner,
                ),
              Expanded(
                child: Stack(
                  children: [
                    GestureDetector(
                      behavior: HitTestBehavior.translucent,
                      onTap: () => _inputFocus.unfocus(),
                      child: !mirror.loaded
                          ? _MirrorSkeleton(label: s.mirrorLoading)
                          : mirror.rows.isEmpty
                              ? Center(
                                  child: Text(
                                    s.mirrorEmpty,
                                    style: TextStyle(
                                      color: c.textMuted,
                                      fontSize: 14.5,
                                    ),
                                  ),
                                )
                              : ListView.builder(
                                  controller: _scrollController,
                                  keyboardDismissBehavior:
                                      ScrollViewKeyboardDismissBehavior.onDrag,
                                  padding: const EdgeInsets.fromLTRB(
                                    14,
                                    12,
                                    14,
                                    20,
                                  ),
                                  itemCount:
                                      mirror.rows.length + (mirror.hasMore ? 1 : 0),
                                  itemBuilder: (context, index) {
                                    if (mirror.hasMore && index == 0) {
                                      return Padding(
                                        padding:
                                            const EdgeInsets.only(bottom: 10),
                                        child: Center(
                                          child: OutlinedButton.icon(
                                            onPressed: mirror.loadingOlder ||
                                                    linkDown ||
                                                    offline
                                                ? null
                                                : widget.controller.loadOlderMirror,
                                            icon: mirror.loadingOlder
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
                                              mirror.loadingOlder
                                                  ? s.loadingOlder
                                                  : s.loadOlder,
                                            ),
                                          ),
                                        ),
                                      );
                                    }

                                    final row = mirror
                                        .rows[index - (mirror.hasMore ? 1 : 0)];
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
                                                _expandedToolGroups.add(row.key);
                                              }
                                            }),
                                          ),
                                        UiMirrorRowKind.question =>
                                          QuestionCardWidget(
                                            row: row,
                                            strings: s,
                                            canInteract: !mirror.closed &&
                                                !linkDown &&
                                                !offline,
                                            sending: sending,
                                            answeredProgress:
                                                mirror.answeredProgress[
                                                        row.key] ??
                                                    0,
                                            onSelectOption: (seq, qid, qi, oi) {
                                              widget.controller.answerQuestion(
                                                seq: seq,
                                                questionId: qid,
                                                questionIndex: qi,
                                                optionIndex: oi,
                                              );
                                            },
                                          ),
                                      },
                                    );
                                  },
                                ),
                    ),
                    // 上翻阅读历史时浮现的「回到底部」胶囊
                    if (!_atBottom && mirror.rows.isNotEmpty)
                      Positioned(
                        right: 16,
                        bottom: 14,
                        child: Material(
                          elevation: 4,
                          color: c.bgElevated,
                          shape: StadiumBorder(
                            side: BorderSide(color: c.borderStrong),
                          ),
                          clipBehavior: Clip.antiAlias,
                          child: InkWell(
                            onTap: () => _jumpToBottom(animated: true),
                            child: Padding(
                              padding: const EdgeInsets.symmetric(
                                horizontal: 12,
                                vertical: 8,
                              ),
                              child: Row(
                                mainAxisSize: MainAxisSize.min,
                                children: [
                                  Icon(
                                    Icons.arrow_downward_rounded,
                                    size: 16,
                                    color: c.accent,
                                  ),
                                  const SizedBox(width: 4),
                                  Text(
                                    s.jumpToBottom,
                                    style: TextStyle(
                                      fontSize: 12.5,
                                      fontWeight: FontWeight.w600,
                                      color: c.textPrimary,
                                    ),
                                  ),
                                ],
                              ),
                            ),
                          ),
                        ),
                      ),
                  ],
                ),
              ),
              // 活动提示条（工作中 / 等待作答）
              if (!mirror.closed &&
                  (needsAttention ||
                      mirror.hasActiveQuestion ||
                      status == 'ai-working'))
                Container(
                  width: double.infinity,
                  padding: const EdgeInsets.symmetric(
                    horizontal: 16,
                    vertical: 7,
                  ),
                  decoration: BoxDecoration(
                    color: c.bgSurface,
                    border: Border(
                      top: BorderSide(color: c.borderSubtle, width: 0.7),
                    ),
                  ),
                  child: Row(
                    children: [
                      StatusDot(
                        kind: needsAttention || mirror.hasActiveQuestion
                            ? PaneLightKind.attention
                            : PaneLightKind.working,
                        size: 7,
                      ),
                      const SizedBox(width: 8),
                      Expanded(
                        child: Text(
                          mirror.hasActiveQuestion
                              ? s.activityAnswerAbove
                              : needsAttention
                                  ? s.activityAttention
                                  : s.activityWorking,
                          style: TextStyle(
                            fontSize: 12.5,
                            color: needsAttention || mirror.hasActiveQuestion
                                ? c.attention
                                : c.textSecondary,
                            fontWeight: FontWeight.w500,
                          ),
                        ),
                      ),
                    ],
                  ),
                ),
              // 单槽指令回执条
              if (mirror.receipt != null)
                _ReceiptBanner(
                  receipt: mirror.receipt!,
                  text: _receiptText(mirror.receipt!),
                  onDismiss: widget.controller.clearCommandReceipt,
                ),
              // 原生紧贴软键盘的底部输入栏
              Container(
                decoration: BoxDecoration(
                  color: c.bgSurface,
                  border: Border(
                    top: BorderSide(color: c.borderSubtle, width: 0.75),
                  ),
                ),
                child: SafeArea(
                  top: false,
                  child: Padding(
                    padding: const EdgeInsets.fromLTRB(12, 8, 12, 10),
                    child: Row(
                      crossAxisAlignment: CrossAxisAlignment.end,
                      children: [
                        Expanded(
                          child: ValueListenableBuilder<TextEditingValue>(
                            valueListenable: _inputController,
                            builder: (context, value, _) {
                              return TextField(
                                controller: _inputController,
                                focusNode: _inputFocus,
                                enabled: !mirror.closed,
                                minLines: 1,
                                maxLines: 5,
                                textInputAction: TextInputAction.newline,
                                decoration: InputDecoration(
                                  hintText: placeholder,
                                  isDense: true,
                                  contentPadding: const EdgeInsets.symmetric(
                                    horizontal: 14,
                                    vertical: 11,
                                  ),
                                ),
                                style: TextStyle(
                                  fontSize: 15,
                                  color: c.textPrimary,
                                  height: 1.4,
                                ),
                              );
                            },
                          ),
                        ),
                        const SizedBox(width: 8),
                        ValueListenableBuilder<TextEditingValue>(
                          valueListenable: _inputController,
                          builder: (context, value, _) {
                            final enabled =
                                canSend && value.text.trim().isNotEmpty;
                            return SizedBox(
                              width: 44,
                              height: 44,
                              child: FilledButton(
                                style: FilledButton.styleFrom(
                                  padding: EdgeInsets.zero,
                                  shape: RoundedRectangleBorder(
                                    borderRadius: BorderRadius.circular(13),
                                  ),
                                ),
                                onPressed: enabled ? _send : null,
                                child: sending
                                    ? const SizedBox(
                                        width: 18,
                                        height: 18,
                                        child: CircularProgressIndicator(
                                          strokeWidth: 2,
                                          color: Colors.white,
                                        ),
                                      )
                                    : const Icon(
                                        Icons.arrow_upward_rounded,
                                        size: 22,
                                      ),
                              ),
                            );
                          },
                        ),
                      ],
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

class _TopNoticeBanner extends StatelessWidget {
  const _TopNoticeBanner({
    required this.color,
    required this.textColor,
    required this.icon,
    required this.text,
    this.actionLabel,
    this.onAction,
  });

  final Color color;
  final Color textColor;
  final IconData icon;
  final String text;
  final String? actionLabel;
  final VoidCallback? onAction;

  @override
  Widget build(BuildContext context) {
    return Container(
      width: double.infinity,
      color: color,
      padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 8),
      child: Row(
        children: [
          Icon(icon, size: 16, color: textColor),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              text,
              style: TextStyle(
                fontSize: 12.5,
                fontWeight: FontWeight.w500,
                color: textColor,
              ),
            ),
          ),
          if (actionLabel != null && onAction != null)
            TextButton(
              style: TextButton.styleFrom(
                visualDensity: VisualDensity.compact,
                foregroundColor: textColor,
              ),
              onPressed: onAction,
              child: Text(actionLabel!),
            ),
        ],
      ),
    );
  }
}

class _ReceiptBanner extends StatelessWidget {
  const _ReceiptBanner({
    required this.receipt,
    required this.text,
    required this.onDismiss,
  });

  final UiCommandReceipt receipt;
  final String text;
  final VoidCallback onDismiss;

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    final (bg, fg, icon) = switch (receipt.kind) {
      UiReceiptKind.ok => (
          c.success.withValues(alpha: 0.14),
          c.success,
          Icons.check_circle_outline_rounded,
        ),
      UiReceiptKind.failed => (
          c.error.withValues(alpha: 0.15),
          c.error,
          Icons.error_outline_rounded,
        ),
      UiReceiptKind.unknown => (
          c.attention.withValues(alpha: 0.16),
          c.attention,
          Icons.warning_amber_rounded,
        ),
    };

    return Container(
      width: double.infinity,
      color: bg,
      padding: const EdgeInsets.fromLTRB(14, 8, 8, 8),
      child: Row(
        children: [
          Icon(icon, size: 17, color: fg),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              text,
              style: TextStyle(
                fontSize: 12.5,
                color: fg,
                fontWeight: FontWeight.w500,
                height: 1.35,
              ),
            ),
          ),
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

class _MirrorSkeleton extends StatelessWidget {
  const _MirrorSkeleton({required this.label});

  final String label;

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    return ListView(
      padding: const EdgeInsets.all(16),
      children: [
        Center(
          child: Padding(
            padding: const EdgeInsets.only(bottom: 16),
            child: Text(
              label,
              style: TextStyle(fontSize: 13, color: c.textMuted),
            ),
          ),
        ),
        for (var i = 0; i < 3; i++)
          Container(
            margin: const EdgeInsets.only(bottom: 12),
            padding: const EdgeInsets.all(14),
            decoration: BoxDecoration(
              color: c.bgSurface,
              borderRadius: BorderRadius.circular(14),
              border: Border.all(color: c.borderSubtle, width: 0.8),
            ),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                _SkeletonBar(width: 96, color: c.bgElevated),
                const SizedBox(height: 10),
                _SkeletonBar(width: double.infinity, color: c.bgElevated),
                const SizedBox(height: 8),
                _SkeletonBar(width: 200, color: c.bgElevated),
              ],
            ),
          ),
      ],
    );
  }
}

class _SkeletonBar extends StatelessWidget {
  const _SkeletonBar({required this.width, required this.color});

  final double width;
  final Color color;

  @override
  Widget build(BuildContext context) {
    return Container(
      width: width,
      height: 12,
      decoration: BoxDecoration(
        color: color,
        borderRadius: BorderRadius.circular(6),
      ),
    );
  }
}
