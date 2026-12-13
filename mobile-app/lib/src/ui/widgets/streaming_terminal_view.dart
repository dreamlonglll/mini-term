import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/scheduler.dart';
import 'package:material_ui/material_ui.dart';

import '../../rust/api/types.dart';
import '../../services/local_storage.dart';
import '../../state/app_controller.dart';
import '../../theme/app_theme.dart';
import 'terminal_chrome.dart';

/// 纵向手势像素累加器：将连续的垂直拖动像素按行高无损换算成整数滚动步数。
///
/// 约定 `deltaY > 0`（手指向下拉，查看更早历史）产出正整数步数；
/// `deltaY < 0`（手指向上推，查看最新输出）产出负整数步数。
class VerticalLineAccumulator {
  double _remainderPx = 0;

  void reset() {
    _remainderPx = 0;
  }

  int addPixels(double deltaY, double lineHeight) {
    if (lineHeight <= 0 || deltaY == 0) return 0;
    _remainderPx += deltaY;
    final steps = (_remainderPx / lineHeight).truncate();
    if (steps != 0) {
      _remainderPx -= steps * lineHeight;
    }
    return steps;
  }
}

/// 移动端流式终端视图（issue #116）：桌面端推字节流，手机端本地运行 `mt-terminal` 模拟器。
///
/// - 通过轻量 `terminalTicks` 流（≤ 30Hz）感知新字节，按视口同步读 `terminalViewport(maxRows)`；
/// - 原屏 / 重排双模式均为底部锚定（短内容顶对齐，超屏内容底边对齐并裁切顶部，绝不溢出）；
/// - 主屏纵向拖动与惯性全部在本地驱动 `terminalScroll`，新输出到来时回看位置纹丝不动；
/// - alt screen（全屏 TUI）下将纵向拖动合并节流（≤ 10 条/秒）转发给桌面端 `sendTerminalScroll`；
/// - 长按或复制按钮直接取本地完整回滚缓冲（最多 5000 行）打开复制面板。
class StreamingTerminalViewWidget extends StatefulWidget {
  const StreamingTerminalViewWidget({
    super.key,
    required this.controller,
    required this.mirror,
    required this.needsAttention,
  });

  final AppController controller;
  final UiMirrorState mirror;
  final bool needsAttention;

  @override
  State<StreamingTerminalViewWidget> createState() =>
      _StreamingTerminalViewWidgetState();
}

class _StreamingTerminalViewWidgetState
    extends State<StreamingTerminalViewWidget>
    with SingleTickerProviderStateMixin {
  static const double _lineHeightFactor = 1.38;
  static const double _flingMinVelocity = 80.0;
  static const double _flingStopVelocity = 40.0;
  static const double _flingFriction = 4.5;
  static const Duration _remoteScrollInterval = Duration(milliseconds: 100);

  final _horizontalController = ScrollController();
  final _accumulator = VerticalLineAccumulator();

  StreamSubscription<int>? _tickSub;
  Ticker? _flingTicker;
  Duration _lastFlingElapsed = Duration.zero;
  double _flingVelocity = 0;
  double _lastLineHeight = 18;
  bool _lastAltScreen = false;

  int _pendingRemoteScrollLines = 0;
  DateTime _lastRemoteScrollAt = DateTime.fromMillisecondsSinceEpoch(0);
  Timer? _remoteScrollTimer;

  @override
  void initState() {
    super.initState();
    _flingTicker = createTicker(_onFlingTick);
    _tickSub = widget.controller.subscribeTerminalTicks().listen((_) {
      if (mounted) {
        setState(() {});
      }
    });
  }

  @override
  void didUpdateWidget(covariant StreamingTerminalViewWidget oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (widget.mirror.paneId != oldWidget.mirror.paneId) {
      _stopFling();
      _accumulator.reset();
      _pendingRemoteScrollLines = 0;
      _remoteScrollTimer?.cancel();
      _remoteScrollTimer = null;
    }
  }

  @override
  void dispose() {
    _stopFling();
    _flingTicker?.dispose();
    _remoteScrollTimer?.cancel();
    unawaited(_tickSub?.cancel());
    _horizontalController.dispose();
    super.dispose();
  }

  void _stopFling() {
    if (_flingTicker != null && _flingTicker!.isActive) {
      _flingTicker!.stop();
    }
    _flingVelocity = 0;
    _lastFlingElapsed = Duration.zero;
  }

  void _onFlingTick(Duration elapsed) {
    if (!mounted || _lastAltScreen) {
      _stopFling();
      return;
    }
    final dt = _lastFlingElapsed == Duration.zero
        ? 1 / 60.0
        : (elapsed - _lastFlingElapsed).inMicroseconds / 1e6;
    _lastFlingElapsed = elapsed;
    if (dt <= 0) return;

    final clampedDt = dt.clamp(0.0, 0.05);
    final steps = _accumulator.addPixels(_flingVelocity * clampedDt, _lastLineHeight);
    if (steps != 0) {
      widget.controller.terminalScroll(steps);
      setState(() {});
    }
    _flingVelocity *= math.exp(-_flingFriction * clampedDt);
    if (_flingVelocity.abs() < _flingStopVelocity) {
      _stopFling();
    }
  }

  void _queueRemoteScroll(int protocolLines) {
    if (protocolLines == 0) return;
    _pendingRemoteScrollLines += protocolLines;
    final now = DateTime.now();
    final elapsed = now.difference(_lastRemoteScrollAt);
    if (elapsed >= _remoteScrollInterval) {
      _flushRemoteScroll();
    } else {
      _remoteScrollTimer ??= Timer(
        _remoteScrollInterval - elapsed,
        _flushRemoteScroll,
      );
    }
  }

  void _flushRemoteScroll() {
    _remoteScrollTimer?.cancel();
    _remoteScrollTimer = null;
    final batch = _pendingRemoteScrollLines;
    if (batch == 0 || !mounted) return;
    _pendingRemoteScrollLines = 0;
    _lastRemoteScrollAt = DateTime.now();
    unawaited(widget.controller.sendTerminalScroll(batch));
  }

  void _onVerticalDragStart(DragStartDetails details) {
    _stopFling();
    _accumulator.reset();
  }

  void _onVerticalDragUpdate(DragUpdateDetails details) {
    final steps = _accumulator.addPixels(details.delta.dy, _lastLineHeight);
    if (steps == 0) return;
    if (_lastAltScreen) {
      // 协议约定：lines < 0 向上滚，lines > 0 向下滚；手指向下拉(steps > 0)想看上方内容 → 发负值
      _queueRemoteScroll(-steps);
    } else {
      widget.controller.terminalScroll(steps);
      setState(() {});
    }
  }

  void _onVerticalDragEnd(DragEndDetails details) {
    if (_lastAltScreen) {
      _flushRemoteScroll();
      return;
    }
    final velocity = details.velocity.pixelsPerSecond.dy;
    if (velocity.abs() < _flingMinVelocity) return;
    _flingVelocity = velocity;
    _lastFlingElapsed = Duration.zero;
    _flingTicker?.start();
  }

  void _jumpToBottom() {
    _stopFling();
    _accumulator.reset();
    widget.controller.terminalScrollToBottom();
    setState(() {});
  }

  Future<void> _openCopySheet(TermRenderMode mode) {
    final plain = widget.controller.terminalText(
      reflow: mode == TermRenderMode.reflow,
    );
    return showTerminalCopySheet(
      context: context,
      strings: widget.controller.strings,
      plainText: plain,
    );
  }

  Widget _buildViewportBody(
    UiTerminalViewport vp,
    TermRenderMode mode,
    int fontSize,
    double viewportWidth,
    double viewportHeight,
    AppColors c,
  ) {
    final baseStyle = TextStyle(
      fontFamily: 'monospace',
      fontSize: fontSize.toDouble(),
      height: _lineHeightFactor,
      color: c.termFg,
    );

    final Widget content;
    if (mode == TermRenderMode.reflow) {
      final paragraphs = buildReflowParagraphs(vp.lines);
      final children = <Widget>[];
      for (final para in paragraphs) {
        final hasCursor = vp.cursorVisible &&
            vp.cursorRow != null &&
            para.rows.any((r) => r.$1 == vp.cursorRow);
        final isEmpty = para.rows.every((r) => r.$2.isEmpty);
        if (isEmpty && !hasCursor) {
          children.add(Text('\u00a0', style: baseStyle));
          continue;
        }
        final spans = <InlineSpan>[];
        for (final row in para.rows) {
          if (vp.cursorVisible &&
              vp.cursorRow != null &&
              vp.cursorCol != null &&
              row.$1 == vp.cursorRow) {
            spans.addAll(
              buildTermSpansWithCursor(
                row.$2,
                vp.cursorCol!,
                false,
                baseStyle,
                c,
              ),
            );
          } else {
            spans.addAll(buildTermPlainSpans(row.$2, baseStyle, c));
          }
        }
        children.add(
          RichText(
            text: TextSpan(style: baseStyle, children: spans),
            softWrap: true,
          ),
        );
      }
      content = Padding(
        padding: const EdgeInsets.fromLTRB(12, 10, 12, 12),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: children,
        ),
      );
    } else {
      final children = <Widget>[];
      for (var rowIdx = 0; rowIdx < vp.lines.length; rowIdx++) {
        final line = vp.lines[rowIdx];
        final hasCursor = vp.cursorVisible &&
            vp.cursorRow == rowIdx &&
            vp.cursorCol != null;
        if (line.spans.isEmpty && !hasCursor) {
          children.add(Text('\u00a0', style: baseStyle, softWrap: false));
        } else {
          final spans = hasCursor
              ? buildTermSpansWithCursor(
                  line.spans,
                  vp.cursorCol!,
                  true,
                  baseStyle,
                  c,
                )
              : buildTermPlainSpans(line.spans, baseStyle, c);
          children.add(
            RichText(
              text: TextSpan(style: baseStyle, children: spans),
              softWrap: false,
              overflow: TextOverflow.visible,
            ),
          );
        }
      }
      content = SingleChildScrollView(
        controller: _horizontalController,
        scrollDirection: Axis.horizontal,
        padding: const EdgeInsets.fromLTRB(12, 10, 12, 12),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: children,
        ),
      );
    }

    // 短内容（不足一屏）顶对齐自然阅读；满屏/含历史内容底边锚定并裁切顶部余行，零 overflow。
    return ClipRect(
      child: OverflowBox(
        minWidth: viewportWidth,
        maxWidth: viewportWidth,
        minHeight: viewportHeight,
        maxHeight: double.infinity,
        alignment: Alignment.bottomLeft,
        child: ConstrainedBox(
          constraints: BoxConstraints(
            minWidth: viewportWidth,
            maxWidth: viewportWidth,
            minHeight: viewportHeight,
          ),
          child: Align(
            alignment: Alignment.topLeft,
            child: content,
          ),
        ),
      ),
    );
  }

  Widget _buildScrollbar(
    UiTerminalViewport vp,
    double viewportHeight,
    AppColors c,
  ) {
    final trackHeight = (viewportHeight - 16).clamp(24.0, double.infinity);
    final total = (vp.historySize + vp.rows).clamp(1, 1 << 30);
    final thumbFraction = (vp.rows / total).clamp(0.08, 1.0);
    final thumbHeight = (trackHeight * thumbFraction).clamp(22.0, trackHeight);
    final progress = vp.historySize == 0
        ? 1.0
        : (1.0 - vp.displayOffset / vp.historySize).clamp(0.0, 1.0);
    final thumbTop = progress * (trackHeight - thumbHeight);

    return Positioned(
      right: 3,
      top: 8,
      bottom: 8,
      width: 4,
      child: IgnorePointer(
        child: Stack(
          children: [
            Positioned.fill(
              child: DecoratedBox(
                decoration: BoxDecoration(
                  color: c.termFg.withValues(alpha: 0.08),
                  borderRadius: BorderRadius.circular(2),
                ),
              ),
            ),
            Positioned(
              left: 0,
              right: 0,
              top: thumbTop,
              height: thumbHeight,
              child: DecoratedBox(
                decoration: BoxDecoration(
                  color: vp.displayOffset > 0
                      ? c.accent.withValues(alpha: 0.72)
                      : c.termFg.withValues(alpha: 0.32),
                  borderRadius: BorderRadius.circular(2),
                ),
              ),
            ),
          ],
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    final s = widget.controller.strings;
    final mode = widget.controller.termRenderMode;
    final fontSize = widget.controller.termFontSize;
    final lineHeight = fontSize * _lineHeightFactor;
    _lastLineHeight = lineHeight;
    final keysDisabled = widget.mirror.closed ||
        widget.controller.desktopOffline ||
        widget.controller.linkDown;

    // 预取一份视口元数据用于顶部控制条的尺寸与复制按钮；真正渲染在 LayoutBuilder 内按高度精确取行。
    final headerVp = widget.controller.terminalViewport(1);

    return Column(
      children: [
        TerminalTopBar(
          strings: s,
          mode: mode,
          fontSize: fontSize,
          sizeLabel: headerVp == null
              ? null
              : '${headerVp.altScreen ? 'TUI · ' : ''}${headerVp.cols}×${headerVp.rows}',
          onModeChanged: widget.controller.setTermRenderMode,
          onStepFontSize: widget.controller.stepTermFontSize,
          onCopy: headerVp == null ? null : () => _openCopySheet(mode),
        ),
        Expanded(
          child: Container(
            color: c.termBg,
            width: double.infinity,
            child: LayoutBuilder(
              builder: (context, constraints) {
                final width = constraints.maxWidth.isFinite &&
                        constraints.maxWidth > 0
                    ? constraints.maxWidth
                    : 360.0;
                final height = constraints.maxHeight.isFinite &&
                        constraints.maxHeight > 0
                    ? constraints.maxHeight
                    : 480.0;
                final extraRows = mode == TermRenderMode.reflow ? 8 : 2;
                final maxRows =
                    ((height / lineHeight).ceil() + extraRows).clamp(8, 256);
                final vp = widget.controller.terminalViewport(maxRows);
                _lastAltScreen = vp?.altScreen ?? false;

                if (!widget.mirror.terminalLoaded && vp == null) {
                  return Center(
                    child: Column(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        SizedBox(
                          width: 22,
                          height: 22,
                          child: CircularProgressIndicator(
                            strokeWidth: 2.2,
                            color: c.accent,
                          ),
                        ),
                        const SizedBox(height: 10),
                        Text(
                          s.termLoading,
                          style: TextStyle(fontSize: 13, color: c.textMuted),
                        ),
                      ],
                    ),
                  );
                }
                if (vp == null || vp.lines.isEmpty) {
                  return Center(
                    child: Text(
                      s.termEmpty,
                      style: TextStyle(fontSize: 13.5, color: c.textMuted),
                    ),
                  );
                }

                return Stack(
                  children: [
                    Positioned.fill(
                      child: GestureDetector(
                        key: const ValueKey('streaming-terminal-surface'),
                        behavior: HitTestBehavior.opaque,
                        onVerticalDragStart: _onVerticalDragStart,
                        onVerticalDragUpdate: _onVerticalDragUpdate,
                        onVerticalDragEnd: _onVerticalDragEnd,
                        onLongPress: () => _openCopySheet(mode),
                        child: _buildViewportBody(
                          vp,
                          mode,
                          fontSize,
                          width,
                          height,
                          c,
                        ),
                      ),
                    ),
                    if (!vp.altScreen && vp.historySize > 0)
                      _buildScrollbar(vp, height, c),
                    if (!vp.altScreen && vp.displayOffset > 0)
                      TerminalJumpBottomPill(
                        label: s.jumpToBottom,
                        onTap: _jumpToBottom,
                      ),
                  ],
                );
              },
            ),
          ),
        ),
        TerminalKeyBars(
          strings: s,
          showConfirmBar: widget.needsAttention && !widget.mirror.closed,
          disabled: keysDisabled,
          onSendKey: widget.controller.sendTerminalKey,
        ),
      ],
    );
  }
}
