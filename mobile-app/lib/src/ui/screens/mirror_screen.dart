import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/rendering.dart';
import 'package:material_ui/material_ui.dart';
import 'package:flutter/services.dart';

import '../../i18n/app_strings.dart';
import '../../rust/api/types.dart';
import '../../state/app_controller.dart';
import '../../theme/app_theme.dart';
import '../../utils/input_assist.dart';
import '../../utils/mirror_guidance.dart';
import '../widgets/assist_popover.dart';
import '../widgets/attachment_strip.dart';
import '../widgets/mirror_widgets.dart';
import '../widgets/rename_session_dialog.dart';
import '../widgets/status_dot.dart';
import '../widgets/streaming_terminal_view.dart';
import '../widgets/terminal_view.dart';

/// 实时对话镜像 & 终端视图页：
/// - 对话视图：平滑锚定滚动、提问卡片作答、`@` 文件与 `/` 技能补全、附件流式上传、单槽指令发送；
/// - 终端视图：文本重排 / 原屏网格双模式、ANSI 16 色与真彩色渲染、快捷授权条与 24 键应急栏。
class MirrorScreen extends StatefulWidget {
  const MirrorScreen({
    super.key,
    required this.controller,
  });

  final AppController controller;

  /// 测试钩子：对话视图消息列表子树真正（重新）构建的次数（仅 debug 构建计数），
  /// 用于验证记忆化裁剪生效。
  @visibleForTesting
  static int debugChatListBuildCount = 0;

  @override
  State<MirrorScreen> createState() => _MirrorScreenState();
}

class _MirrorScreenState extends State<MirrorScreen> {
  final _scrollController = ScrollController();
  final _inputController = TextEditingController();
  final _inputFocus = FocusNode();
  final Set<int> _expandedToolGroups = {};
  final GlobalKey _centerKey = GlobalKey();

  bool _atBottom = true;
  bool _initialScrollDone = false;
  int? _anchorRowKey;
  int _lastTailKey = -1;
  int _lastRowCount = 0;
  String? _lastSentText;
  String? _lastSentCommandId;
  String? _lastReceiptId;
  Timer? _receiptClearTimer;
  Timer? _fileAssistDebounce;
  String? _dismissedTriggerKey;
  String? _lastTriggeredKey;
  bool _popped = false;
  UiMirrorState? _cachedMirror;

  /// 对话消息列表子树的记忆：输入（见 [_ChatListInputs]）全部未变时复用同一 Widget 实例。
  _ChatListInputs? _chatListInputs;
  Widget? _chatListWidget;

  /// 列表依赖的本地状态（工具组展开、跨 pane 复位）变化时递增，作废上面的记忆。
  int _chatListLocalRev = 0;

  @override
  void initState() {
    super.initState();
    _cachedMirror = widget.controller.state.mirror;
    _scrollController.addListener(_onScroll);
    _inputController.addListener(_onInputChanged);
    widget.controller.addListener(_onControllerUpdate);
    _syncScrollSnapshot(initial: true);
  }

  @override
  void dispose() {
    _receiptClearTimer?.cancel();
    _fileAssistDebounce?.cancel();
    widget.controller.removeListener(_onControllerUpdate);
    _inputController.removeListener(_onInputChanged);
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
    if (_initialScrollDone &&
        pos.userScrollDirection != ScrollDirection.reverse &&
        pos.pixels <= pos.minScrollExtent + 48) {
      _maybeAutoLoadOlder();
    }
  }

  void _maybeAutoLoadOlder() {
    final mirror = widget.controller.state.mirror;
    if (mirror == null ||
        !mirror.hasMore ||
        mirror.loadingOlder ||
        mirror.rows.isEmpty ||
        widget.controller.linkDown ||
        widget.controller.desktopOffline) {
      return;
    }
    widget.controller.loadOlderMirror();
  }

  void _jumpToBottom({bool animated = true, bool markInitial = false}) {
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted || !_scrollController.hasClients) return;
      final pos = _scrollController.position;
      // 短对话不满一屏且顶部有「加载更早」按钮时，停在 minScrollExtent 让按钮直接可见
      final target = (markInitial &&
              pos.maxScrollExtent <= 0 &&
              pos.minScrollExtent < 0)
          ? pos.minScrollExtent
          : pos.maxScrollExtent;
      if (animated) {
        _scrollController.animateTo(
          target,
          duration: const Duration(milliseconds: 220),
          curve: Curves.easeOutCubic,
        );
      } else {
        _scrollController.jumpTo(target);
      }
      if (markInitial) {
        _initialScrollDone = true;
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

    if ((initial && count > 0) || (_lastRowCount == 0 && count > 0)) {
      _lastRowCount = count;
      _lastTailKey = tailKey;
      _jumpToBottom(animated: false, markInitial: true);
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

  AssistTrigger? _currentAssistTrigger() {
    final st = widget.controller.state;
    final mirror = st.mirror;
    if (mirror == null ||
        mirror.closed ||
        !st.supportsInputAssist ||
        widget.controller.desktopOffline ||
        widget.controller.linkDown) {
      return null;
    }
    final sel = _inputController.selection;
    final caret = sel.isValid ? sel.extentOffset : _inputController.text.length;
    final raw = detectAssistTrigger(_inputController.text, caret);
    if (raw == null) return null;
    if (raw.cacheKey == _dismissedTriggerKey) return null;
    return raw;
  }

  void _onInputChanged() {
    final st = widget.controller.state;
    final mirror = st.mirror;
    if (mirror == null) return;

    final sel = _inputController.selection;
    final caret = sel.isValid ? sel.extentOffset : _inputController.text.length;
    final raw = detectAssistTrigger(_inputController.text, caret);
    if (raw == null && _dismissedTriggerKey != null) {
      _dismissedTriggerKey = null;
    }

    final trigger = _currentAssistTrigger();
    final nextKey = trigger?.cacheKey;
    if (nextKey != _lastTriggeredKey) {
      _lastTriggeredKey = nextKey;
      _fileAssistDebounce?.cancel();
      if (trigger != null) {
        if (trigger.kind == AssistTriggerKind.file) {
          final paneId = mirror.paneId;
          final query = trigger.query;
          _fileAssistDebounce = Timer(const Duration(milliseconds: 150), () {
            if (!mounted) return;
            widget.controller.requestProjectFiles(paneId, query);
          });
        } else {
          widget.controller.requestProjectSkills(mirror.paneId);
        }
      }
    }
  }

  void _applyAssistReplacement(int start, int end, String inserted) {
    final prev = _inputController.text;
    final safeStart = start.clamp(0, prev.length);
    final safeEnd = extendReplacementEndForTrailingSpace(
      prev,
      end.clamp(safeStart, prev.length),
      inserted,
    );
    final nextText =
        prev.substring(0, safeStart) + inserted + prev.substring(safeEnd);
    final nextCaret = safeStart + inserted.length;
    _dismissedTriggerKey = null;
    _inputController.value = TextEditingValue(
      text: nextText,
      selection: TextSelection.collapsed(offset: nextCaret),
    );
    _inputFocus.requestFocus();
  }

  void _insertTriggerChar(String ch) {
    final text = _inputController.text;
    final sel = _inputController.selection;
    final start = sel.isValid ? sel.start.clamp(0, text.length) : text.length;
    final end = sel.isValid ? sel.end.clamp(start, text.length) : text.length;
    final needSpace = start > 0 && !RegExp(r'\s').hasMatch(text[start - 1]);
    _applyAssistReplacement(start, end, needSpace ? ' $ch' : ch);
  }

  void _onControllerUpdate() {
    final mirror = widget.controller.state.mirror;

    if (mirror != null) {
      // 跨 pane 切换时复位本地草稿、锚点与补全关闭记录
      if (_cachedMirror != null && _cachedMirror!.paneId != mirror.paneId) {
        _inputController.clear();
        _dismissedTriggerKey = null;
        _lastTriggeredKey = null;
        _lastSentText = null;
        _lastSentCommandId = null;
        _expandedToolGroups.clear();
        _chatListLocalRev++;
        _anchorRowKey = null;
        _initialScrollDone = false;
        _lastRowCount = 0;
        _lastTailKey = -1;
      }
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

    // 处理指令回执：确定写入成功且草稿未改动时清空输入框；自动淡出时长按语义分级。
    final receipt = mirror.receipt;
    if (receipt != null && receipt.commandId != _lastReceiptId) {
      _lastReceiptId = receipt.commandId;
      if (receipt.kind == UiReceiptKind.ok &&
          _lastSentCommandId == receipt.commandId &&
          _lastSentText != null) {
        if (isSkillReloadCommand(_lastSentText!)) {
          widget.controller.requestProjectSkills(mirror.paneId, force: true);
        }
        if (_inputController.text.trim() == _lastSentText) {
          _inputController.clear();
          _lastSentText = null;
          _lastSentCommandId = null;
        }
      }
      _receiptClearTimer?.cancel();
      final delayMs = switch (receipt.kind) {
        UiReceiptKind.ok => 2600,
        UiReceiptKind.failed => 5000,
        UiReceiptKind.unknown => 9000,
      };
      _receiptClearTimer = Timer(Duration(milliseconds: delayMs), () {
        if (mounted) widget.controller.clearCommandReceipt();
      });
    }

    _syncScrollSnapshot();
  }

  Future<void> _send(List<UiAttachment> attachments) async {
    final text = _inputController.text.trim();
    if (attachmentSendGate(text, attachments) != AttachmentSendGate.ok) {
      return;
    }
    HapticFeedback.lightImpact();
    final uploadIds = attachments.map((a) => a.uploadId).toList(growable: false);
    final cmdId = await widget.controller.sendCommand(
      text,
      attachments: uploadIds,
    );
    if (cmdId != null) {
      _lastSentCommandId = cmdId;
      _lastSentText = text;
    }
  }

  void _switchToTerminal() {
    HapticFeedback.selectionClick();
    _inputFocus.unfocus();
    widget.controller.setMirrorViewMode(UiMirrorViewMode.terminal);
  }

  String _receiptText(UiCommandReceipt receipt, {required bool isAgentSession}) {
    final s = widget.controller.strings;
    switch (receipt.kind) {
      case UiReceiptKind.ok:
        return isAgentSession ? s.agentReceiptOk : s.receiptOk;
      case UiReceiptKind.failed:
        final reason = switch (receipt.failReason) {
          UiCommandFailReason.desktopOffline => 'desktopOffline',
          UiCommandFailReason.paneNotFound => 'paneNotFound',
          UiCommandFailReason.writeFailed => 'writeFailed',
          UiCommandFailReason.questionNotPending => 'questionNotPending',
          UiCommandFailReason.interactionNotPending => 'interactionNotPending',
          UiCommandFailReason.notSupported => 'notSupported',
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

  void _toggleToolGroup(int rowKey) {
    setState(() {
      if (!_expandedToolGroups.remove(rowKey)) {
        _expandedToolGroups.add(rowKey);
      }
      _chatListLocalRev++;
    });
  }

  /// 对话消息列表（含骨架 / 空态）的记忆化入口。
  ///
  /// 上传进度每个分块、补全结果、终端帧、回执、`_atBottom` 切换都会让整页 builder 重跑；
  /// 只要 [_ChatListInputs] 全部未变就原样返回上一次构建出的同一个 Widget 实例，Flutter
  /// 据 identical 跳过整棵子树（`CustomScrollView` 与各 `SliverList`）的重建。对话行按实例
  /// 同一性比较：`mergeElidedState` 保证行没变时沿用上一份的同一个 `List`。
  Widget _memoChatList({
    required UiMirrorState mirror,
    required AppStrings s,
    required AppColors c,
    required bool linkDown,
    required bool offline,
    required bool sending,
    required bool supportsTerminalView,
    required bool supportsQuestionBatch,
    required bool showEmptyTerminalGuide,
  }) {
    final inputs = _ChatListInputs(
      rows: mirror.rows,
      loaded: mirror.loaded,
      hasMore: mirror.hasMore,
      loadingOlder: mirror.loadingOlder,
      closed: mirror.closed,
      answeredProgress: mirror.answeredProgress,
      linkDown: linkDown,
      offline: offline,
      sending: sending,
      supportsTerminalView: supportsTerminalView,
      supportsQuestionBatch: supportsQuestionBatch,
      showEmptyTerminalGuide: showEmptyTerminalGuide,
      lang: s.lang,
      colors: c,
      anchorKey: _anchorRowKey,
      localRev: _chatListLocalRev,
    );
    final cachedInputs = _chatListInputs;
    final cachedWidget = _chatListWidget;
    if (cachedWidget != null &&
        cachedInputs != null &&
        cachedInputs.sameAs(inputs)) {
      return cachedWidget;
    }
    final built = _buildChatList(
      mirror: mirror,
      s: s,
      c: c,
      linkDown: linkDown,
      offline: offline,
      sending: sending,
      supportsTerminalView: supportsTerminalView,
      supportsQuestionBatch: supportsQuestionBatch,
      showEmptyTerminalGuide: showEmptyTerminalGuide,
    );
    // 构建时可能刚立 / 换了锚点（_anchorRowKey 在构建中更新）：按构建后的锚点记忆，
    // 下一次同样的输入才能命中。
    _chatListInputs = inputs.withAnchorKey(_anchorRowKey);
    _chatListWidget = built;
    return built;
  }

  Widget _buildChatList({
    required UiMirrorState mirror,
    required AppStrings s,
    required AppColors c,
    required bool linkDown,
    required bool offline,
    required bool sending,
    required bool supportsTerminalView,
    required bool supportsQuestionBatch,
    required bool showEmptyTerminalGuide,
  }) {
    assert(() {
      MirrorScreen.debugChatListBuildCount++;
      return true;
    }());

    if (!mirror.loaded) {
      return _MirrorSkeleton(label: s.mirrorLoading);
    }
    if (mirror.rows.isEmpty) {
      if (showEmptyTerminalGuide) {
        return _TerminalGuideEmptyCard(
          strings: s,
          canOpenTerminal: supportsTerminalView && !mirror.closed,
          onOpenTerminal: _switchToTerminal,
        );
      }
      return Center(
        child: Text(
          s.mirrorEmpty,
          style: TextStyle(
            color: c.textMuted,
            fontSize: 14.5,
          ),
        ),
      );
    }

    final anchored = splitRowsAroundAnchor(mirror.rows, _anchorRowKey);
    _anchorRowKey = anchored.anchorKey;

    Widget buildRow(UiMirrorRow row) {
      return KeyedSubtree(
        key: ValueKey(row.key),
        child: switch (row.kind) {
          UiMirrorRowKind.message => MirrorMessageCard(
              message: row.message!,
              strings: s,
            ),
          UiMirrorRowKind.interrupt => InterruptRowWidget(
              message: row.message!,
              strings: s,
            ),
          UiMirrorRowKind.tools => ToolGroupCard(
              tools: row.tools,
              expanded: _expandedToolGroups.contains(row.key),
              strings: s,
              onToggle: () => _toggleToolGroup(row.key),
            ),
          UiMirrorRowKind.question => QuestionCardWidget(
              row: row,
              strings: s,
              canInteract: !mirror.closed && !linkDown && !offline,
              sending: sending,
              answeredProgress: mirror.answeredProgress[row.key] ?? 0,
              supportsBatch: supportsQuestionBatch,
              onOpenTerminal: supportsTerminalView ? _switchToTerminal : null,
              onSubmitAnswers: (seq, qid, answers) =>
                  widget.controller.answerQuestionBatch(
                seq: seq,
                questionId: qid,
                answers: answers,
              ),
            ),
          UiMirrorRowKind.approval => ApprovalCardWidget(
              row: row,
              strings: s,
              canInteract: !mirror.closed && !linkDown && !offline,
              sending: sending,
              onReply: (requestId, action, {reason, suggestionPayload}) =>
                  widget.controller.replyApproval(
                requestId: requestId,
                action: action,
                reason: reason,
                suggestionPayload: suggestionPayload,
              ),
            ),
          UiMirrorRowKind.approvalResolved => ApprovalResolvedRowWidget(
              message: row.message!,
              strings: s,
            ),
          UiMirrorRowKind.thinking => ThinkingCardWidget(
              message: row.message!,
              strings: s,
            ),
          UiMirrorRowKind.plan => PlanCardWidget(
              message: row.message!,
              strings: s,
            ),
          UiMirrorRowKind.notice => NoticeRowWidget(
              message: row.message!,
              strings: s,
            ),
        },
      );
    }

    return CustomScrollView(
      controller: _scrollController,
      center: _centerKey,
      keyboardDismissBehavior: ScrollViewKeyboardDismissBehavior.onDrag,
      slivers: [
        if (mirror.hasMore)
          SliverPadding(
            padding: const EdgeInsets.fromLTRB(14, 12, 14, 10),
            sliver: SliverToBoxAdapter(
              child: Center(
                child: OutlinedButton.icon(
                  onPressed: mirror.loadingOlder || linkDown || offline
                      ? null
                      : widget.controller.loadOlderMirror,
                  icon: mirror.loadingOlder
                      ? const SizedBox(
                          width: 14,
                          height: 14,
                          child: CircularProgressIndicator(strokeWidth: 2),
                        )
                      : const Icon(Icons.history_rounded, size: 16),
                  label: Text(
                    mirror.loadingOlder ? s.loadingOlder : s.loadOlder,
                  ),
                ),
              ),
            ),
          ),
        if (anchored.olderReversed.isNotEmpty)
          SliverPadding(
            padding: EdgeInsets.fromLTRB(14, mirror.hasMore ? 0 : 12, 14, 0),
            sliver: SliverList.builder(
              itemCount: anchored.olderReversed.length,
              itemBuilder: (_, idx) => buildRow(anchored.olderReversed[idx]),
            ),
          ),
        SliverPadding(
          key: _centerKey,
          padding: EdgeInsets.fromLTRB(
            14,
            (mirror.hasMore || anchored.olderReversed.isNotEmpty) ? 0 : 12,
            14,
            20,
          ),
          sliver: SliverList.builder(
            itemCount: anchored.newer.length,
            itemBuilder: (_, idx) => buildRow(anchored.newer[idx]),
          ),
        ),
      ],
    );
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
        final effectiveAttention = status != 'error' && needsAttention;
        final lightKind = paneLightFromState(status, needsAttention);
        final isAgentSession = mirror.sessionKind == 'agent' ||
            pane?.sessionKind == 'agent';
        final canUseTerminal = st.supportsTerminalView && !isAgentSession;

        final linkDown = widget.controller.linkDown;
        final offline = widget.controller.desktopOffline;
        final sending = mirror.pendingCommandId != null;
        final disabled = mirror.closed || offline;
        final canSend = !disabled && !linkDown && !sending;
        final canStopAgent = isAgentSession &&
            st.supportsAgentSessions &&
            status == 'ai-working' &&
            !disabled &&
            !linkDown;
        final assistEnabled = st.supportsInputAssist && !disabled && !linkDown;
        final attachEnabled = st.supportsAttachments && !disabled;
        final attachments = widget.controller.attachmentsForPane(mirror.paneId);
        final attachWaitingForLink = (linkDown || offline) &&
            attachments.any((a) => a.state == UiAttachmentState.queued);
        final isTerminal =
            canUseTerminal && mirror.viewMode == UiMirrorViewMode.terminal;

        final activeApproval = hasActiveApproval(mirror.rows);
        final answerableQuestion = hasAnswerableQuestion(
          mirror.rows,
          supportsQuestionBatch: st.supportsQuestionBatch,
        );
        final activity = resolveMirrorActivity(
          loaded: mirror.loaded,
          closed: mirror.closed,
          desktopOffline: offline,
          paneStatus: pane?.status ?? (mirror.closed ? 'error' : null),
          needsAttention: needsAttention,
          hasAnswerableQuestion: answerableQuestion,
          hasActiveApproval: activeApproval,
          isAgentSession: isAgentSession,
        );
        final isTerminalGuide =
            activity == MirrorActivityKind.terminalGuide && !isAgentSession;
        final canOpenTerminal = canUseTerminal && !mirror.closed;
        final showTerminalDot =
            !isTerminal && isTerminalGuide && canOpenTerminal;
        final showEmptyTerminalGuide =
            mirror.loaded && mirror.rows.isEmpty && isTerminalGuide;
        final showPinnedTerminalGuide =
            !isTerminal && isTerminalGuide && !showEmptyTerminalGuide;

        final placeholder = mirror.closed
            ? s.inputClosedPlaceholder
            : offline
                ? s.inputOfflinePlaceholder
                : linkDown
                    ? s.inputLinkDownPlaceholder
                    : (isAgentSession
                        ? s.agentInputPlaceholder
                        : s.inputPlaceholder);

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
              title: InkWell(
                borderRadius: BorderRadius.circular(8),
                onTap: linkDown || offline || mirror.closed
                    ? null
                    : () => showRenameSessionDialog(
                          context: context,
                          controller: widget.controller,
                          paneId: mirror.paneId,
                          currentTitle: mirror.title,
                        ),
                child: Padding(
                  padding: const EdgeInsets.symmetric(vertical: 4),
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Row(
                        children: [
                          if (isAgentSession) ...[
                            Container(
                              padding: const EdgeInsets.symmetric(
                                horizontal: 5,
                                vertical: 1,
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
                                  fontSize: 9.5,
                                  fontWeight: FontWeight.w700,
                                  color: c.accent,
                                ),
                              ),
                            ),
                            const SizedBox(width: 6),
                          ],
                          Expanded(
                            child: Text(
                              mirror.title,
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
                      const SizedBox(height: 2),
                      Row(
                        children: [
                          StatusDot(kind: lightKind, size: 7),
                          const SizedBox(width: 6),
                          Text(
                            s.statusLabel(status, effectiveAttention),
                            style: TextStyle(
                              fontSize: 11.5,
                              color: effectiveAttention
                                  ? c.attention
                                  : c.textMuted,
                              fontWeight: effectiveAttention
                                  ? FontWeight.w600
                                  : FontWeight.w400,
                            ),
                          ),
                        ],
                      ),
                    ],
                  ),
                ),
              ),
              actions: [
                if (canUseTerminal)
                  Padding(
                    padding: const EdgeInsets.only(right: 6),
                    child: Center(
                      child: _ViewModePill(
                        chatLabel: s.mirrorViewChat,
                        terminalLabel: s.mirrorViewTerminal,
                        isTerminal: isTerminal,
                        terminalNeedsAttention: showTerminalDot,
                        onSelect: (mode) {
                          if (mode == UiMirrorViewMode.terminal) {
                            _inputFocus.unfocus();
                          }
                          widget.controller.setMirrorViewMode(mode);
                        },
                      ),
                    ),
                  )
                else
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
                if (widget.controller.networkOffline)
                  _TopNoticeBanner(
                    color: c.error.withValues(alpha: 0.14),
                    textColor: c.error,
                    icon: Icons.wifi_off_rounded,
                    text: s.networkOfflineShort,
                  )
                else if (linkDown)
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

                // 主体区：实时终端视图 vs 对话镜像视图
                if (isTerminal)
                  Expanded(
                    child: Column(
                      children: [
                        Expanded(
                          child: st.supportsTerminalStream
                              ? StreamingTerminalViewWidget(
                                  controller: widget.controller,
                                  mirror: mirror,
                                  needsAttention: needsAttention && !offline,
                                )
                              : TerminalViewWidget(
                                  controller: widget.controller,
                                  mirror: mirror,
                                  needsAttention: needsAttention && !offline,
                                ),
                        ),
                        if (mirror.receipt != null)
                          _ReceiptBanner(
                            receipt: mirror.receipt!,
                            text: _receiptText(
                              mirror.receipt!,
                              isAgentSession: isAgentSession,
                            ),
                            onDismiss: widget.controller.clearCommandReceipt,
                          ),
                        const SafeArea(top: false, child: SizedBox.shrink()),
                      ],
                    ),
                  )
                else ...[
                  Expanded(
                    child: Stack(
                      children: [
                        GestureDetector(
                          behavior: HitTestBehavior.translucent,
                          onTap: () => _inputFocus.unfocus(),
                          child: _memoChatList(
                            mirror: mirror,
                            s: s,
                            c: c,
                            linkDown: linkDown,
                            offline: offline,
                            sending: sending,
                            supportsTerminalView: canUseTerminal,
                            supportsQuestionBatch: st.supportsQuestionBatch,
                            showEmptyTerminalGuide: showEmptyTerminalGuide,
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

                  // 待确认/授权且无法映射到问答：醒目常驻引导卡（不随滚动消失），一键前往终端回答
                  if (showPinnedTerminalGuide)
                    _TerminalGuideBanner(
                      strings: s,
                      canOpenTerminal: canOpenTerminal,
                      onOpenTerminal: _switchToTerminal,
                    )
                  // 常规活动提示条（工作中 / 等待审批 / 等待作答上方卡片）
                  else if (activity == MirrorActivityKind.approval ||
                      activity == MirrorActivityKind.answer ||
                      activity == MirrorActivityKind.working)
                    Container(
                      width: double.infinity,
                      padding: const EdgeInsets.symmetric(
                        horizontal: 14,
                        vertical: 6,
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
                            kind: activity == MirrorActivityKind.working
                                ? PaneLightKind.working
                                : PaneLightKind.attention,
                            size: 7,
                          ),
                          const SizedBox(width: 8),
                          Expanded(
                            child: Text(
                              activity == MirrorActivityKind.approval
                                  ? s.activityApprovalAbove
                                  : activity == MirrorActivityKind.answer
                                      ? s.activityAnswerAbove
                                      : s.activityWorking,
                              style: TextStyle(
                                fontSize: 12.5,
                                color: activity == MirrorActivityKind.working
                                    ? c.textSecondary
                                    : c.attention,
                                fontWeight: FontWeight.w500,
                              ),
                            ),
                          ),
                        ],
                      ),
                    ),

                  // `@` 文件与 `/` 技能补全浮层（随光标变化刷新）
                  ValueListenableBuilder<TextEditingValue>(
                    valueListenable: _inputController,
                    builder: (context, _, _) {
                      final trigger = _currentAssistTrigger();
                      if (trigger == null) return const SizedBox.shrink();
                      return AssistPopover(
                        trigger: trigger,
                        paneId: mirror.paneId,
                        assist: st.assist,
                        strings: s,
                        onPickFile: (path) => _applyAssistReplacement(
                          trigger.start,
                          trigger.end,
                          formatFileInsertion(path),
                        ),
                        onPickSkill: (prefix, skill) => _applyAssistReplacement(
                          trigger.start,
                          trigger.end,
                          formatSkillInsertion(prefix, skill.name),
                        ),
                        onPickCommand: (cmd) => _applyAssistReplacement(
                          trigger.start,
                          trigger.end,
                          formatCommandInsertion(cmd),
                        ),
                        onDismiss: () => setState(() {
                          _dismissedTriggerKey = trigger.cacheKey;
                        }),
                      );
                    },
                  ),

                  // 单槽指令回执条
                  if (mirror.receipt != null)
                    _ReceiptBanner(
                      receipt: mirror.receipt!,
                      text: _receiptText(
                        mirror.receipt!,
                        isAgentSession: isAgentSession,
                      ),
                      onDismiss: widget.controller.clearCommandReceipt,
                    ),

                  // 底部输入与附件容器
                  Container(
                    decoration: BoxDecoration(
                      color: c.bgSurface,
                      border: Border(
                        top: BorderSide(color: c.borderSubtle, width: 0.75),
                      ),
                    ),
                    child: SafeArea(
                      top: false,
                      child: ValueListenableBuilder<TextEditingValue>(
                        valueListenable: _inputController,
                        builder: (context, value, _) {
                          final sendGate =
                              attachmentSendGate(value.text, attachments);
                          final trigger = _currentAssistTrigger();
                          final sendEnabled =
                              canSend && sendGate == AttachmentSendGate.ok;

                          return Column(
                            mainAxisSize: MainAxisSize.min,
                            children: [
                              if (attachWaitingForLink)
                                _ComposerHintLine(
                                  text: s.attachResumeAfterReconnect,
                                  color: c.textMuted,
                                )
                              else if (!disabled &&
                                  sendGate == AttachmentSendGate.pending)
                                _ComposerHintLine(
                                  text: s.attachWaitBeforeSend,
                                  color: c.textMuted,
                                )
                              else if (!disabled &&
                                  sendGate == AttachmentSendGate.failed)
                                _ComposerHintLine(
                                  text: s.attachFailedBeforeSend,
                                  color: c.attention,
                                ),
                              AttachmentStrip(
                                paneId: mirror.paneId,
                                attachments: attachments,
                                locked: sending,
                                strings: s,
                                onRemove: (id) => widget.controller
                                    .removeAttachment(mirror.paneId, id),
                                onRetry: (id) => widget.controller
                                    .retryAttachment(mirror.paneId, id),
                              ),
                              Padding(
                                padding:
                                    const EdgeInsets.fromLTRB(10, 8, 10, 10),
                                child: Row(
                                  crossAxisAlignment: CrossAxisAlignment.end,
                                  children: [
                                    if (st.supportsAttachments)
                                      _ComposerIconBtn(
                                        icon: Icons.attach_file_rounded,
                                        tooltip: s.attachAdd,
                                        enabled: attachEnabled,
                                        onTap: () => showAttachmentSourceSheet(
                                          context: context,
                                          controller: widget.controller,
                                          paneId: mirror.paneId,
                                        ),
                                      ),
                                    if (st.supportsInputAssist) ...[
                                      _ComposerTextBtn(
                                        label: '@',
                                        tooltip: s.assistFilesTitle,
                                        enabled: assistEnabled,
                                        active: trigger?.kind ==
                                            AssistTriggerKind.file,
                                        onTap: () => _insertTriggerChar('@'),
                                      ),
                                      _ComposerTextBtn(
                                        label: '/',
                                        tooltip: s.assistCommandsTitle,
                                        enabled: assistEnabled,
                                        active: trigger?.kind ==
                                                AssistTriggerKind.slash ||
                                            trigger?.kind ==
                                                AssistTriggerKind.skill,
                                        onTap: () => _insertTriggerChar('/'),
                                      ),
                                    ],
                                    Expanded(
                                      child: TextField(
                                        controller: _inputController,
                                        focusNode: _inputFocus,
                                        enabled: !mirror.closed,
                                        minLines: 1,
                                        maxLines: 5,
                                        textInputAction:
                                            TextInputAction.newline,
                                        decoration: InputDecoration(
                                          hintText: placeholder,
                                          // 默认跟 maxLines(5) 走：窄屏上提示文字折行会把空输入框撑成两行
                                          hintMaxLines: 1,
                                          isDense: true,
                                          contentPadding:
                                              const EdgeInsets.symmetric(
                                            horizontal: 13,
                                            vertical: 10,
                                          ),
                                        ),
                                        style: TextStyle(
                                          fontSize: 15,
                                          color: c.textPrimary,
                                          height: 1.4,
                                        ),
                                      ),
                                    ),
                                    if (canStopAgent) ...[
                                      const SizedBox(width: 8),
                                      SizedBox(
                                        width: 42,
                                        height: 42,
                                        child: IconButton.filledTonal(
                                          tooltip: s.stopTooltip,
                                          style: IconButton.styleFrom(
                                            backgroundColor:
                                                c.error.withValues(alpha: 0.16),
                                            foregroundColor: c.error,
                                            shape: RoundedRectangleBorder(
                                              borderRadius:
                                                  BorderRadius.circular(12),
                                              side: BorderSide(
                                                color: c.error.withValues(
                                                  alpha: 0.5,
                                                ),
                                              ),
                                            ),
                                          ),
                                          onPressed: () {
                                            HapticFeedback.mediumImpact();
                                            widget.controller.interruptSession();
                                          },
                                          icon: const Icon(
                                            Icons.stop_rounded,
                                            size: 21,
                                          ),
                                        ),
                                      ),
                                    ],
                                    const SizedBox(width: 8),
                                    SizedBox(
                                      width: 42,
                                      height: 42,
                                      child: FilledButton(
                                        style: FilledButton.styleFrom(
                                          padding: EdgeInsets.zero,
                                          shape: RoundedRectangleBorder(
                                            borderRadius:
                                                BorderRadius.circular(12),
                                          ),
                                        ),
                                        onPressed: sendEnabled
                                            ? () => _send(attachments)
                                            : null,
                                        child: sending
                                            ? const SizedBox(
                                                width: 18,
                                                height: 18,
                                                child:
                                                    CircularProgressIndicator(
                                                  strokeWidth: 2,
                                                  color: Colors.white,
                                                ),
                                              )
                                            : const Icon(
                                                Icons.arrow_upward_rounded,
                                                size: 21,
                                              ),
                                      ),
                                    ),
                                  ],
                                ),
                              ),
                            ],
                          );
                        },
                      ),
                    ),
                  ),
                ],
              ],
            ),
          ),
        );
      },
    );
  }
}

/// 对话消息列表子树的全部输入。任何一项变化都要重建列表；全部相同则复用上次的 Widget 实例。
///
/// ⚠️ 列表构建（[_MirrorScreenState._buildChatList]）新读到的外部值要同步加进来，否则那个值
/// 单独变化时列表不会刷新。
@immutable
class _ChatListInputs {
  const _ChatListInputs({
    required this.rows,
    required this.loaded,
    required this.hasMore,
    required this.loadingOlder,
    required this.closed,
    required this.answeredProgress,
    required this.linkDown,
    required this.offline,
    required this.sending,
    required this.supportsTerminalView,
    required this.supportsQuestionBatch,
    required this.showEmptyTerminalGuide,
    required this.lang,
    required this.colors,
    required this.anchorKey,
    required this.localRev,
  });

  /// 按实例同一性比较（行没变时 `mergeElidedState` 沿用同一个 List）。
  final List<UiMirrorRow> rows;
  final bool loaded;
  final bool hasMore;
  final bool loadingOlder;
  final bool closed;

  /// 每次推送都是新解码的 Map，按内容比较。
  final Map<int, int> answeredProgress;
  final bool linkDown;
  final bool offline;
  final bool sending;
  final bool supportsTerminalView;
  final bool supportsQuestionBatch;
  final bool showEmptyTerminalGuide;
  final AppLang lang;

  /// 主题色板（亮 / 暗切换或主题动画插值时实例会变）。
  final AppColors colors;
  final int? anchorKey;
  final int localRev;

  _ChatListInputs withAnchorKey(int? key) => _ChatListInputs(
        rows: rows,
        loaded: loaded,
        hasMore: hasMore,
        loadingOlder: loadingOlder,
        closed: closed,
        answeredProgress: answeredProgress,
        linkDown: linkDown,
        offline: offline,
        sending: sending,
        supportsTerminalView: supportsTerminalView,
        supportsQuestionBatch: supportsQuestionBatch,
        showEmptyTerminalGuide: showEmptyTerminalGuide,
        lang: lang,
        colors: colors,
        anchorKey: key,
        localRev: localRev,
      );

  bool sameAs(_ChatListInputs o) =>
      identical(rows, o.rows) &&
      loaded == o.loaded &&
      hasMore == o.hasMore &&
      loadingOlder == o.loadingOlder &&
      closed == o.closed &&
      linkDown == o.linkDown &&
      offline == o.offline &&
      sending == o.sending &&
      supportsTerminalView == o.supportsTerminalView &&
      supportsQuestionBatch == o.supportsQuestionBatch &&
      showEmptyTerminalGuide == o.showEmptyTerminalGuide &&
      lang == o.lang &&
      identical(colors, o.colors) &&
      anchorKey == o.anchorKey &&
      localRev == o.localRev &&
      mapEquals(answeredProgress, o.answeredProgress);
}

class _ViewModePill extends StatelessWidget {
  const _ViewModePill({
    required this.chatLabel,
    required this.terminalLabel,
    required this.isTerminal,
    required this.onSelect,
    this.terminalNeedsAttention = false,
  });

  final String chatLabel;
  final String terminalLabel;
  final bool isTerminal;
  final ValueChanged<UiMirrorViewMode> onSelect;
  final bool terminalNeedsAttention;

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    Widget item(
      String label,
      bool active,
      UiMirrorViewMode target, {
      bool attentionHint = false,
    }) {
      return InkWell(
        borderRadius: BorderRadius.circular(8),
        onTap: () => onSelect(target),
        child: Container(
          padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 5),
          decoration: BoxDecoration(
            color: active
                ? c.accentSoft
                : attentionHint
                    ? c.attention.withValues(alpha: 0.16)
                    : Colors.transparent,
            borderRadius: BorderRadius.circular(8),
          ),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Text(
                label,
                style: TextStyle(
                  fontSize: 12.5,
                  fontWeight: active || attentionHint
                      ? FontWeight.w700
                      : FontWeight.w500,
                  color: active
                      ? c.accent
                      : attentionHint
                          ? c.attention
                          : c.textSecondary,
                ),
              ),
              if (attentionHint) ...[
                const SizedBox(width: 5),
                const StatusDot(
                  key: ValueKey('terminal-mode-attention-dot'),
                  kind: PaneLightKind.attention,
                  size: 6.5,
                ),
              ],
            ],
          ),
        ),
      );
    }

    return Container(
      padding: const EdgeInsets.all(2),
      decoration: BoxDecoration(
        color: c.bgBase,
        borderRadius: BorderRadius.circular(10),
        border: Border.all(
          color: terminalNeedsAttention && !isTerminal
              ? c.attention.withValues(alpha: 0.5)
              : c.borderSubtle,
          width: 0.8,
        ),
      ),
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          item(chatLabel, !isTerminal, UiMirrorViewMode.chat),
          item(
            terminalLabel,
            isTerminal,
            UiMirrorViewMode.terminal,
            attentionHint: terminalNeedsAttention && !isTerminal,
          ),
        ],
      ),
    );
  }
}

/// 输入区上方常驻引导卡：AI 待确认/授权且无法映射到对话问答时固定展示，不随消息滚动消失。
class _TerminalGuideBanner extends StatelessWidget {
  const _TerminalGuideBanner({
    required this.strings,
    required this.canOpenTerminal,
    required this.onOpenTerminal,
  });

  final AppStrings strings;
  final bool canOpenTerminal;
  final VoidCallback onOpenTerminal;

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    const onAttention = Color(0xFF1A1A1A);
    final body = Padding(
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
      child: Row(
        children: [
          Container(
            width: 26,
            height: 26,
            alignment: Alignment.center,
            decoration: BoxDecoration(
              shape: BoxShape.circle,
              color: c.attention,
            ),
            child: const Text(
              '!',
              style: TextStyle(
                color: onAttention,
                fontSize: 15,
                fontWeight: FontWeight.w800,
                height: 1.0,
              ),
            ),
          ),
          const SizedBox(width: 10),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              mainAxisSize: MainAxisSize.min,
              children: [
                Text(
                  strings.activityAttention,
                  style: TextStyle(
                    fontSize: 13.5,
                    fontWeight: FontWeight.w700,
                    color: c.attention,
                  ),
                ),
                const SizedBox(height: 2),
                Text(
                  canOpenTerminal
                      ? strings.activityAttentionHint
                      : strings.activityAttentionDesktopHint,
                  style: TextStyle(
                    fontSize: 12,
                    color: c.textSecondary,
                    height: 1.35,
                  ),
                ),
              ],
            ),
          ),
          if (canOpenTerminal) ...[
            const SizedBox(width: 10),
            Container(
              padding: const EdgeInsets.symmetric(horizontal: 11, vertical: 7),
              decoration: BoxDecoration(
                color: c.attention,
                borderRadius: BorderRadius.circular(9),
              ),
              child: Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  const Icon(
                    Icons.terminal_rounded,
                    size: 14.5,
                    color: onAttention,
                  ),
                  const SizedBox(width: 4),
                  Text(
                    strings.openTerminalAction,
                    style: const TextStyle(
                      fontSize: 12.5,
                      fontWeight: FontWeight.w700,
                      color: onAttention,
                    ),
                  ),
                ],
              ),
            ),
          ],
        ],
      ),
    );

    return Container(
      key: const ValueKey('terminal-guide-banner'),
      width: double.infinity,
      padding: const EdgeInsets.fromLTRB(12, 8, 12, 6),
      decoration: BoxDecoration(
        color: c.bgBase,
        border: Border(
          top: BorderSide(
            color: c.attention.withValues(alpha: 0.35),
            width: 0.85,
          ),
        ),
      ),
      child: Material(
        color: c.attention.withValues(alpha: 0.14),
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(12),
          side: BorderSide(
            color: c.attention.withValues(alpha: 0.6),
            width: 1.1,
          ),
        ),
        clipBehavior: Clip.antiAlias,
        child: canOpenTerminal
            ? InkWell(onTap: onOpenTerminal, child: body)
            : body,
      ),
    );
  }
}

/// 空对话态居中引导卡：会话暂无消息但 AI 正等待确认/授权时，直接引导前往终端回答。
class _TerminalGuideEmptyCard extends StatelessWidget {
  const _TerminalGuideEmptyCard({
    required this.strings,
    required this.canOpenTerminal,
    required this.onOpenTerminal,
  });

  final AppStrings strings;
  final bool canOpenTerminal;
  final VoidCallback onOpenTerminal;

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    const onAttention = Color(0xFF1A1A1A);
    return Center(
      child: SingleChildScrollView(
        padding: const EdgeInsets.all(20),
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 340),
          child: Container(
            key: const ValueKey('terminal-guide-empty-card'),
            padding: const EdgeInsets.fromLTRB(20, 22, 20, 20),
            decoration: BoxDecoration(
              color: c.attention.withValues(alpha: 0.11),
              borderRadius: BorderRadius.circular(16),
              border: Border.all(
                color: c.attention.withValues(alpha: 0.5),
                width: 1.1,
              ),
            ),
            child: Column(
              mainAxisSize: MainAxisSize.min,
              children: [
                Container(
                  width: 40,
                  height: 40,
                  alignment: Alignment.center,
                  decoration: BoxDecoration(
                    shape: BoxShape.circle,
                    color: c.attention,
                  ),
                  child: const Text(
                    '!',
                    style: TextStyle(
                      color: onAttention,
                      fontSize: 21,
                      fontWeight: FontWeight.w800,
                      height: 1.0,
                    ),
                  ),
                ),
                const SizedBox(height: 12),
                Text(
                  strings.emptyAttentionTitle,
                  textAlign: TextAlign.center,
                  style: TextStyle(
                    fontSize: 16,
                    fontWeight: FontWeight.w700,
                    color: c.attention,
                  ),
                ),
                const SizedBox(height: 8),
                Text(
                  canOpenTerminal
                      ? strings.emptyAttentionHint
                      : strings.emptyAttentionDesktopHint,
                  textAlign: TextAlign.center,
                  style: TextStyle(
                    fontSize: 13.5,
                    color: c.textSecondary,
                    height: 1.5,
                  ),
                ),
                if (canOpenTerminal) ...[
                  const SizedBox(height: 16),
                  SizedBox(
                    width: double.infinity,
                    height: 42,
                    child: FilledButton.icon(
                      style: FilledButton.styleFrom(
                        backgroundColor: c.attention,
                        foregroundColor: onAttention,
                        shape: RoundedRectangleBorder(
                          borderRadius: BorderRadius.circular(11),
                        ),
                      ),
                      onPressed: onOpenTerminal,
                      icon: const Icon(Icons.terminal_rounded, size: 18),
                      label: Text(
                        strings.emptyOpenTerminalAction,
                        style: const TextStyle(
                          fontSize: 14,
                          fontWeight: FontWeight.w700,
                        ),
                      ),
                    ),
                  ),
                ],
              ],
            ),
          ),
        ),
      ),
    );
  }
}

class _ComposerHintLine extends StatelessWidget {
  const _ComposerHintLine({required this.text, required this.color});

  final String text;
  final Color color;

  @override
  Widget build(BuildContext context) {
    return Container(
      width: double.infinity,
      padding: const EdgeInsets.fromLTRB(14, 5, 14, 0),
      child: Text(
        text,
        style: TextStyle(fontSize: 11.5, color: color),
      ),
    );
  }
}

class _ComposerIconBtn extends StatelessWidget {
  const _ComposerIconBtn({
    required this.icon,
    required this.tooltip,
    required this.enabled,
    required this.onTap,
  });

  final IconData icon;
  final String tooltip;
  final bool enabled;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    return Padding(
      padding: const EdgeInsets.only(right: 5),
      child: Tooltip(
        message: tooltip,
        child: Material(
          color: c.bgBase,
          shape: RoundedRectangleBorder(
            borderRadius: BorderRadius.circular(10),
            side: BorderSide(color: c.borderSubtle, width: 0.85),
          ),
          clipBehavior: Clip.antiAlias,
          child: InkWell(
            onTap: enabled ? onTap : null,
            child: SizedBox(
              width: 36,
              height: 42,
              child: Icon(
                icon,
                size: 19,
                color: enabled
                    ? c.textSecondary
                    : c.textMuted.withValues(alpha: 0.4),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class _ComposerTextBtn extends StatelessWidget {
  const _ComposerTextBtn({
    required this.label,
    required this.tooltip,
    required this.enabled,
    required this.active,
    required this.onTap,
  });

  final String label;
  final String tooltip;
  final bool enabled;
  final bool active;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    return Padding(
      padding: const EdgeInsets.only(right: 5),
      child: Tooltip(
        message: tooltip,
        child: Material(
          color: active ? c.accentSoft : c.bgBase,
          shape: RoundedRectangleBorder(
            borderRadius: BorderRadius.circular(10),
            side: BorderSide(
              color: active ? c.accent : c.borderSubtle,
              width: 0.85,
            ),
          ),
          clipBehavior: Clip.antiAlias,
          child: InkWell(
            onTap: enabled ? onTap : null,
            child: SizedBox(
              width: 32,
              height: 42,
              child: Center(
                child: Text(
                  label,
                  style: TextStyle(
                    fontFamily: 'monospace',
                    fontSize: 15,
                    fontWeight: FontWeight.w700,
                    color: !enabled
                        ? c.textMuted.withValues(alpha: 0.4)
                        : active
                            ? c.accent
                            : c.textSecondary,
                  ),
                ),
              ),
            ),
          ),
        ),
      ),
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
