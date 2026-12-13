import 'package:material_ui/material_ui.dart';

import '../../rust/api/types.dart';
import '../../services/local_storage.dart';
import '../../state/app_controller.dart';
import '../../theme/app_theme.dart';
import '../../utils/input_assist.dart';
import 'terminal_chrome.dart';

/// 移动端实时终端画面 + 快捷确认条 + 24 键应急按键栏（旧整屏快照回退路径）。
///
/// 保持桌面端尺寸所有权（绝不反向 resize）；所有文本使用轻量 `RichText` 渲染以保持 60fps。
class TerminalViewWidget extends StatefulWidget {
  const TerminalViewWidget({
    super.key,
    required this.controller,
    required this.mirror,
    required this.needsAttention,
  });

  final AppController controller;
  final UiMirrorState mirror;
  final bool needsAttention;

  @override
  State<TerminalViewWidget> createState() => _TerminalViewWidgetState();
}

class _TerminalViewWidgetState extends State<TerminalViewWidget> {
  final _verticalController = ScrollController();
  final _horizontalController = ScrollController();
  bool _stickToBottom = true;
  bool _showJumpBottom = false;

  @override
  void initState() {
    super.initState();
    _verticalController.addListener(_onScroll);
    _scheduleStickBottom();
  }

  @override
  void didUpdateWidget(covariant TerminalViewWidget oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (widget.mirror.terminalScreen != oldWidget.mirror.terminalScreen) {
      _scheduleStickBottom();
    }
  }

  @override
  void dispose() {
    _verticalController.removeListener(_onScroll);
    _verticalController.dispose();
    _horizontalController.dispose();
    super.dispose();
  }

  void _onScroll() {
    if (!_verticalController.hasClients) return;
    final pos = _verticalController.position;
    final atBottom = (pos.maxScrollExtent - pos.pixels) < 42;
    _stickToBottom = atBottom;
    if (_showJumpBottom != !atBottom && mounted) {
      setState(() => _showJumpBottom = !atBottom);
    }
  }

  void _scheduleStickBottom() {
    if (!_stickToBottom) return;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted || !_verticalController.hasClients || !_stickToBottom) {
        return;
      }
      _verticalController.jumpTo(_verticalController.position.maxScrollExtent);
    });
  }

  void _jumpToBottom() {
    _stickToBottom = true;
    setState(() => _showJumpBottom = false);
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted || !_verticalController.hasClients) return;
      _verticalController.animateTo(
        _verticalController.position.maxScrollExtent,
        duration: const Duration(milliseconds: 180),
        curve: Curves.easeOutCubic,
      );
    });
  }

  Future<void> _openCopySheet(UiTerminalScreen screen, TermRenderMode mode) {
    final plain = terminalScreenToPlainText(
      screen,
      reflow: mode == TermRenderMode.reflow,
    );
    return showTerminalCopySheet(
      context: context,
      strings: widget.controller.strings,
      plainText: plain,
    );
  }

  Widget _buildScreenBody(
    UiTerminalScreen screen,
    TermRenderMode mode,
    int fontSize,
    AppColors c,
  ) {
    final baseStyle = TextStyle(
      fontFamily: 'monospace',
      fontSize: fontSize.toDouble(),
      height: 1.38,
      color: c.termFg,
    );

    if (mode == TermRenderMode.reflow) {
      final paragraphs = buildReflowParagraphs(screen.lines);
      return ListView.builder(
        controller: _verticalController,
        padding: const EdgeInsets.fromLTRB(12, 10, 12, 18),
        itemCount: paragraphs.length,
        itemBuilder: (context, idx) {
          final para = paragraphs[idx];
          final hasCursor = screen.cursorVisible &&
              para.rows.any((r) => r.$1 == screen.cursorRow);
          final isEmpty = para.rows.every((r) => r.$2.isEmpty);
          if (isEmpty && !hasCursor) {
            return Text('\u00a0', style: baseStyle);
          }
          final spans = <InlineSpan>[];
          for (final row in para.rows) {
            if (screen.cursorVisible && row.$1 == screen.cursorRow) {
              spans.addAll(
                buildTermSpansWithCursor(
                  row.$2,
                  screen.cursorCol,
                  false,
                  baseStyle,
                  c,
                ),
              );
            } else {
              spans.addAll(buildTermPlainSpans(row.$2, baseStyle, c));
            }
          }
          return RichText(
            text: TextSpan(style: baseStyle, children: spans),
            softWrap: true,
          );
        },
      );
    }

    // 原屏网格模式：精确保留列宽，横向与纵向双轴平滑滚动。
    final children = <Widget>[];
    for (var rowIdx = 0; rowIdx < screen.lines.length; rowIdx++) {
      final line = screen.lines[rowIdx];
      final hasCursor = screen.cursorVisible && rowIdx == screen.cursorRow;
      if (line.spans.isEmpty && !hasCursor) {
        children.add(Text('\u00a0', style: baseStyle, softWrap: false));
      } else {
        final spans = hasCursor
            ? buildTermSpansWithCursor(
                line.spans,
                screen.cursorCol,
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

    return Scrollbar(
      controller: _verticalController,
      child: SingleChildScrollView(
        controller: _verticalController,
        padding: const EdgeInsets.fromLTRB(12, 10, 12, 18),
        child: SingleChildScrollView(
          controller: _horizontalController,
          scrollDirection: Axis.horizontal,
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: children,
          ),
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
    final screen = widget.mirror.terminalScreen;
    final loaded = widget.mirror.terminalLoaded;
    final keysDisabled = widget.mirror.closed ||
        widget.controller.desktopOffline ||
        widget.controller.linkDown;

    return Column(
      children: [
        TerminalTopBar(
          strings: s,
          mode: mode,
          fontSize: fontSize,
          sizeLabel: screen == null
              ? null
              : '${screen.altScreen ? 'TUI · ' : ''}${screen.cols}×${screen.rows}',
          onModeChanged: widget.controller.setTermRenderMode,
          onStepFontSize: widget.controller.stepTermFontSize,
          onCopy: screen == null || screen.lines.isEmpty
              ? null
              : () => _openCopySheet(screen, mode),
        ),

        // 终端视口
        Expanded(
          child: Container(
            color: c.termBg,
            width: double.infinity,
            child: Stack(
              children: [
                if (!loaded)
                  Center(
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
                  )
                else if (screen == null || screen.lines.isEmpty)
                  Center(
                    child: Text(
                      s.termEmpty,
                      style: TextStyle(fontSize: 13.5, color: c.textMuted),
                    ),
                  )
                else
                  GestureDetector(
                    behavior: HitTestBehavior.translucent,
                    onLongPress: () => _openCopySheet(screen, mode),
                    child: _buildScreenBody(screen, mode, fontSize, c),
                  ),
                if (_showJumpBottom && screen != null && screen.lines.isNotEmpty)
                  TerminalJumpBottomPill(
                    label: s.jumpToBottom,
                    onTap: _jumpToBottom,
                  ),
              ],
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
