import 'dart:async';

import 'package:material_ui/material_ui.dart';
import 'package:flutter/services.dart';

import '../../rust/api/types.dart';
import '../../services/local_storage.dart';
import '../../state/app_controller.dart';
import '../../theme/app_theme.dart';
import '../../utils/input_assist.dart';

enum _KeyEmphasis { normal, accent, success, danger }

class _QuickKeyDef {
  const _QuickKeyDef(
    this.key,
    this.label, [
    this.emphasis = _KeyEmphasis.normal,
  ]);

  final UiTerminalKey key;
  final String label;
  final _KeyEmphasis emphasis;
}

/// 待授权/待确认时在按键栏上方浮现的一键确认条（无须横向滚动即可触达）。
const List<_QuickKeyDef> _confirmKeys = [
  _QuickKeyDef(UiTerminalKey.keyY, 'y', _KeyEmphasis.success),
  _QuickKeyDef(UiTerminalKey.keyA, 'a', _KeyEmphasis.accent),
  _QuickKeyDef(UiTerminalKey.keyN, 'n', _KeyEmphasis.danger),
  _QuickKeyDef(UiTerminalKey.up, '↑'),
  _QuickKeyDef(UiTerminalKey.down, '↓'),
  _QuickKeyDef(UiTerminalKey.enter, '↵', _KeyEmphasis.accent),
  _QuickKeyDef(UiTerminalKey.space, 'Space'),
  _QuickKeyDef(UiTerminalKey.digit1, '1'),
  _QuickKeyDef(UiTerminalKey.digit2, '2'),
  _QuickKeyDef(UiTerminalKey.digit3, '3'),
  _QuickKeyDef(UiTerminalKey.digit4, '4'),
  _QuickKeyDef(UiTerminalKey.escape, 'Esc', _KeyEmphasis.accent),
];

/// 24 键完整应急特殊按键栏（对齐协议 `TerminalKey` 与最新 PWA 布局）。
const List<_QuickKeyDef> _quickKeys = [
  _QuickKeyDef(UiTerminalKey.escape, 'Esc', _KeyEmphasis.accent),
  _QuickKeyDef(UiTerminalKey.ctrlC, 'Ctrl+C', _KeyEmphasis.danger),
  _QuickKeyDef(UiTerminalKey.up, '↑'),
  _QuickKeyDef(UiTerminalKey.down, '↓'),
  _QuickKeyDef(UiTerminalKey.enter, '↵', _KeyEmphasis.accent),
  _QuickKeyDef(UiTerminalKey.keyY, 'y', _KeyEmphasis.success),
  _QuickKeyDef(UiTerminalKey.keyN, 'n', _KeyEmphasis.danger),
  _QuickKeyDef(UiTerminalKey.keyA, 'a', _KeyEmphasis.accent),
  _QuickKeyDef(UiTerminalKey.digit1, '1'),
  _QuickKeyDef(UiTerminalKey.digit2, '2'),
  _QuickKeyDef(UiTerminalKey.digit3, '3'),
  _QuickKeyDef(UiTerminalKey.digit4, '4'),
  _QuickKeyDef(UiTerminalKey.tab, 'Tab'),
  _QuickKeyDef(UiTerminalKey.shiftTab, '⇧Tab'),
  _QuickKeyDef(UiTerminalKey.left, '←'),
  _QuickKeyDef(UiTerminalKey.right, '→'),
  _QuickKeyDef(UiTerminalKey.space, 'Space'),
  _QuickKeyDef(UiTerminalKey.backspace, '⌫'),
  _QuickKeyDef(UiTerminalKey.ctrlD, 'Ctrl+D'),
  _QuickKeyDef(UiTerminalKey.ctrlU, 'Ctrl+U'),
  _QuickKeyDef(UiTerminalKey.home, 'Home'),
  _QuickKeyDef(UiTerminalKey.end, 'End'),
  _QuickKeyDef(UiTerminalKey.pageUp, 'PgUp'),
  _QuickKeyDef(UiTerminalKey.pageDown, 'PgDn'),
];

final _hexColorRe = RegExp(r'^#([0-9a-fA-F]{6})$');

Color? _resolveTermColor(String? raw, AppColors c) {
  if (raw == null || raw.isEmpty) return null;
  if (raw.startsWith('ansi:')) {
    final idx = int.tryParse(raw.substring(5));
    if (idx != null && idx >= 0 && idx < c.ansiColors.length) {
      return c.ansiColors[idx];
    }
    return null;
  }
  final m = _hexColorRe.firstMatch(raw);
  if (m != null) {
    final hex = int.tryParse(m.group(1)!, radix: 16);
    if (hex != null) {
      return Color(0xFF000000 | hex);
    }
  }
  return null;
}

TextStyle _buildSpanStyle(
  UiTerminalSpan span,
  TextStyle baseStyle,
  AppColors c,
) {
  final fg = _resolveTermColor(span.fg, c);
  final bg = _resolveTermColor(span.bg, c);
  Color? textColor = baseStyle.color;
  Color? bgColor;

  if (span.inverse) {
    textColor = bg ?? c.termBg;
    bgColor = fg ?? c.termFg;
  } else {
    if (fg != null) textColor = fg;
    if (bg != null) bgColor = bg;
  }
  if (span.dim && textColor != null) {
    textColor = textColor.withValues(alpha: 0.62);
  }
  return baseStyle.copyWith(
    color: textColor,
    backgroundColor: bgColor,
    fontWeight: span.bold ? FontWeight.w600 : FontWeight.w400,
  );
}

List<InlineSpan> _buildPlainSpans(
  List<UiTerminalSpan> spans,
  TextStyle baseStyle,
  AppColors c,
) {
  if (spans.isEmpty) return const [];
  return spans
      .map(
        (s) => TextSpan(
          text: s.text,
          style: _buildSpanStyle(s, baseStyle, c),
        ),
      )
      .toList(growable: false);
}

List<InlineSpan> _buildSpansWithCursor(
  List<UiTerminalSpan> spans,
  int cursorCol,
  bool padToCursor,
  TextStyle baseStyle,
  AppColors c,
) {
  final out = <InlineSpan>[];
  final cursorStyle = baseStyle.copyWith(
    color: c.termCursorFg,
    backgroundColor: c.termCursorBg,
    fontWeight: FontWeight.w600,
  );
  var col = 0;
  var placed = false;

  for (final span in spans) {
    final style = _buildSpanStyle(span, baseStyle, c);
    if (placed) {
      out.add(TextSpan(text: span.text, style: style));
      continue;
    }

    final before = StringBuffer();
    String? cursorChar;
    final after = StringBuffer();

    for (final rune in span.text.runes) {
      final ch = String.fromCharCode(rune);
      final w = charCellWidth(rune);
      if (!placed && cursorCol >= col && cursorCol < col + w) {
        cursorChar = ch;
        placed = true;
      } else if (!placed) {
        before.write(ch);
      } else {
        after.write(ch);
      }
      col += w;
    }

    if (before.isNotEmpty) {
      out.add(TextSpan(text: before.toString(), style: style));
    }
    if (cursorChar != null) {
      out.add(TextSpan(text: cursorChar, style: cursorStyle));
    }
    if (after.isNotEmpty) {
      out.add(TextSpan(text: after.toString(), style: style));
    }
  }

  if (!placed) {
    if (padToCursor && cursorCol > col) {
      out.add(TextSpan(text: ' ' * (cursorCol - col), style: baseStyle));
    }
    out.add(TextSpan(text: ' ', style: cursorStyle));
  }

  return out;
}

class _ReflowParagraph {
  _ReflowParagraph(this.rows);
  final List<(int, List<UiTerminalSpan>)> rows;
}

/// 将连续 `wrapped: true` 的软换行归并为自然段，适配手机竖屏自然折行。
List<_ReflowParagraph> _buildReflowParagraphs(List<UiTerminalLine> lines) {
  final result = <_ReflowParagraph>[];
  for (var i = 0; i < lines.length; i++) {
    final line = lines[i];
    if (result.isEmpty || !line.wrapped) {
      result.add(_ReflowParagraph([(i, line.spans)]));
    } else {
      result.last.rows.add((i, line.spans));
    }
  }
  return result;
}

/// 移动端实时终端画面 + 快捷确认条 + 24 键应急按键栏。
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
  UiTerminalKey? _flashedKey;
  Timer? _flashTimer;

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
    _flashTimer?.cancel();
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

  Future<void> _sendKey(UiTerminalKey key, bool disabled) async {
    if (disabled) return;
    HapticFeedback.selectionClick();
    final sent = await widget.controller.sendTerminalKey(key);
    if (!sent || !mounted) return;
    setState(() => _flashedKey = key);
    _flashTimer?.cancel();
    _flashTimer = Timer(const Duration(milliseconds: 160), () {
      if (mounted) setState(() => _flashedKey = null);
    });
  }

  Future<void> _openCopySheet(UiTerminalScreen screen, TermRenderMode mode) {
    final c = context.appColors;
    final s = widget.controller.strings;
    final plain = terminalScreenToPlainText(
      screen,
      reflow: mode == TermRenderMode.reflow,
    );
    HapticFeedback.lightImpact();
    return showModalBottomSheet<void>(
      context: context,
      isScrollControlled: true,
      builder: (ctx) => SafeArea(
        top: false,
        child: ConstrainedBox(
          constraints: BoxConstraints(
            maxHeight: MediaQuery.of(ctx).size.height * 0.78,
          ),
          child: Padding(
            padding: const EdgeInsets.fromLTRB(20, 4, 20, 20),
            child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Row(
                  children: [
                    Text(
                      s.termCopyTitle,
                      style: TextStyle(
                        fontSize: 17,
                        fontWeight: FontWeight.w600,
                        color: c.textPrimary,
                      ),
                    ),
                    const Spacer(),
                    TextButton.icon(
                      onPressed: () async {
                        await Clipboard.setData(ClipboardData(text: plain));
                        HapticFeedback.lightImpact();
                        if (!ctx.mounted) return;
                        Navigator.of(ctx).pop();
                        if (!mounted) return;
                        ScaffoldMessenger.of(context)
                          ..hideCurrentSnackBar()
                          ..showSnackBar(
                            SnackBar(
                              duration: const Duration(milliseconds: 1400),
                              content: Text(s.copied),
                            ),
                          );
                      },
                      icon: const Icon(Icons.copy_rounded, size: 16),
                      label: Text(s.copyAll),
                    ),
                  ],
                ),
                const SizedBox(height: 8),
                Flexible(
                  child: Container(
                    padding: const EdgeInsets.all(12),
                    decoration: BoxDecoration(
                      color: c.termBg,
                      borderRadius: BorderRadius.circular(12),
                      border: Border.all(color: c.borderSubtle),
                    ),
                    child: SingleChildScrollView(
                      child: SelectableText(
                        plain.isEmpty ? s.termEmpty : plain,
                        style: TextStyle(
                          fontFamily: 'monospace',
                          fontSize: 12.5,
                          height: 1.45,
                          color: c.termFg,
                        ),
                      ),
                    ),
                  ),
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }

  Widget _buildKeyChip(_QuickKeyDef def, bool disabled, AppColors c) {
    final flashed = _flashedKey == def.key;
    final (Color bg, Color fg, Color border) = switch (def.emphasis) {
      _KeyEmphasis.danger => (
          c.error.withValues(alpha: flashed ? 0.32 : 0.14),
          c.error,
          c.error.withValues(alpha: 0.45),
        ),
      _KeyEmphasis.success => (
          c.success.withValues(alpha: flashed ? 0.32 : 0.14),
          c.success,
          c.success.withValues(alpha: 0.45),
        ),
      _KeyEmphasis.accent => (
          c.accent.withValues(alpha: flashed ? 0.32 : 0.15),
          c.accent,
          c.accent.withValues(alpha: 0.45),
        ),
      _KeyEmphasis.normal => (
          flashed ? c.accentSoft : c.bgElevated,
          flashed ? c.accent : c.textPrimary,
          flashed ? c.accent.withValues(alpha: 0.5) : c.borderSubtle,
        ),
    };

    return Padding(
      padding: const EdgeInsets.only(right: 6),
      child: Material(
        color: disabled ? c.bgElevated.withValues(alpha: 0.45) : bg,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(8),
          side: BorderSide(
            color: disabled ? c.borderSubtle.withValues(alpha: 0.5) : border,
            width: 0.9,
          ),
        ),
        clipBehavior: Clip.antiAlias,
        child: InkWell(
          onTap: disabled ? null : () => _sendKey(def.key, disabled),
          child: Container(
            constraints: const BoxConstraints(minWidth: 38, minHeight: 34),
            padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
            alignment: Alignment.center,
            child: Text(
              def.label,
              style: TextStyle(
                fontFamily: 'monospace',
                fontSize: 12.5,
                fontWeight: FontWeight.w600,
                color: disabled ? c.textMuted.withValues(alpha: 0.5) : fg,
              ),
            ),
          ),
        ),
      ),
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
      final paragraphs = _buildReflowParagraphs(screen.lines);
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
                _buildSpansWithCursor(
                  row.$2,
                  screen.cursorCol,
                  false,
                  baseStyle,
                  c,
                ),
              );
            } else {
              spans.addAll(_buildPlainSpans(row.$2, baseStyle, c));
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
            ? _buildSpansWithCursor(
                line.spans,
                screen.cursorCol,
                true,
                baseStyle,
                c,
              )
            : _buildPlainSpans(line.spans, baseStyle, c);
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
        // 终端顶部控制条（模式切换 + 尺寸信息 + 字号调节）
        Container(
          padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 7),
          decoration: BoxDecoration(
            color: c.bgSurface,
            border: Border(bottom: BorderSide(color: c.borderSubtle, width: 0.7)),
          ),
          child: Row(
            children: [
              _ModeToggle(
                reflowLabel: s.termReflowMode,
                gridLabel: s.termGridMode,
                mode: mode,
                onChanged: widget.controller.setTermRenderMode,
              ),
              const Spacer(),
              if (screen != null)
                Padding(
                  padding: const EdgeInsets.only(right: 8),
                  child: Text(
                    '${screen.altScreen ? 'TUI · ' : ''}${screen.cols}×${screen.rows}',
                    style: TextStyle(
                      fontFamily: 'monospace',
                      fontSize: 11.5,
                      color: c.textMuted,
                    ),
                  ),
                ),
              _FontButton(
                label: 'A-',
                tooltip: s.termFontSmaller,
                enabled: fontSize > LocalStorageService.minTermFontSize,
                onTap: () => widget.controller.stepTermFontSize(-1),
              ),
              const SizedBox(width: 4),
              _FontButton(
                label: 'A+',
                tooltip: s.termFontLarger,
                enabled: fontSize < LocalStorageService.maxTermFontSize,
                onTap: () => widget.controller.stepTermFontSize(1),
              ),
              const SizedBox(width: 4),
              Tooltip(
                message: s.termCopyTooltip,
                child: Material(
                  color: c.bgElevated,
                  shape: RoundedRectangleBorder(
                    borderRadius: BorderRadius.circular(7),
                    side: BorderSide(color: c.borderSubtle, width: 0.8),
                  ),
                  clipBehavior: Clip.antiAlias,
                  child: InkWell(
                    onTap: screen == null || screen.lines.isEmpty
                        ? null
                        : () => _openCopySheet(screen, mode),
                    child: Padding(
                      padding: const EdgeInsets.symmetric(
                        horizontal: 7,
                        vertical: 5,
                      ),
                      child: Icon(
                        Icons.copy_rounded,
                        size: 14,
                        color: screen == null || screen.lines.isEmpty
                            ? c.textMuted.withValues(alpha: 0.45)
                            : c.textPrimary,
                      ),
                    ),
                  ),
                ),
              ),
            ],
          ),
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
                  Positioned(
                    right: 14,
                    bottom: 12,
                    child: Material(
                      elevation: 4,
                      color: c.bgElevated,
                      shape: StadiumBorder(
                        side: BorderSide(color: c.borderStrong),
                      ),
                      clipBehavior: Clip.antiAlias,
                      child: InkWell(
                        onTap: _jumpToBottom,
                        child: Padding(
                          padding: const EdgeInsets.symmetric(
                            horizontal: 11,
                            vertical: 7,
                          ),
                          child: Row(
                            mainAxisSize: MainAxisSize.min,
                            children: [
                              Icon(
                                Icons.arrow_downward_rounded,
                                size: 15,
                                color: c.accent,
                              ),
                              const SizedBox(width: 4),
                              Text(
                                s.jumpToBottom,
                                style: TextStyle(
                                  fontSize: 12,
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
        ),

        // 待处理 / 待授权时浮出的快捷确认条
        if (widget.needsAttention && !widget.mirror.closed)
          Container(
            width: double.infinity,
            padding: const EdgeInsets.fromLTRB(10, 7, 10, 6),
            decoration: BoxDecoration(
              color: c.attention.withValues(alpha: 0.1),
              border: Border(
                top: BorderSide(
                  color: c.attention.withValues(alpha: 0.35),
                  width: 0.8,
                ),
              ),
            ),
            child: SingleChildScrollView(
              scrollDirection: Axis.horizontal,
              child: Row(
                children: [
                  Container(
                    margin: const EdgeInsets.only(right: 8),
                    padding: const EdgeInsets.symmetric(
                      horizontal: 7,
                      vertical: 4,
                    ),
                    decoration: BoxDecoration(
                      color: c.attention.withValues(alpha: 0.18),
                      borderRadius: BorderRadius.circular(6),
                    ),
                    child: Text(
                      s.termConfirmLabel,
                      style: TextStyle(
                        fontSize: 11.5,
                        fontWeight: FontWeight.w700,
                        color: c.attention,
                      ),
                    ),
                  ),
                  for (final k in _confirmKeys)
                    _buildKeyChip(k, keysDisabled, c),
                ],
              ),
            ),
          ),

        // 24 键应急特殊按键栏
        Container(
          width: double.infinity,
          decoration: BoxDecoration(
            color: c.bgSurface,
            border: Border(
              top: BorderSide(color: c.borderSubtle, width: 0.75),
            ),
          ),
          padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 7),
          child: SingleChildScrollView(
            scrollDirection: Axis.horizontal,
            child: Row(
              children: [
                for (final k in _quickKeys) _buildKeyChip(k, keysDisabled, c),
              ],
            ),
          ),
        ),
      ],
    );
  }
}

class _ModeToggle extends StatelessWidget {
  const _ModeToggle({
    required this.reflowLabel,
    required this.gridLabel,
    required this.mode,
    required this.onChanged,
  });

  final String reflowLabel;
  final String gridLabel;
  final TermRenderMode mode;
  final ValueChanged<TermRenderMode> onChanged;

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    Widget tab(String label, TermRenderMode target) {
      final active = mode == target;
      return InkWell(
        borderRadius: BorderRadius.circular(7),
        onTap: () => onChanged(target),
        child: Container(
          padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 5),
          decoration: BoxDecoration(
            color: active ? c.accentSoft : Colors.transparent,
            borderRadius: BorderRadius.circular(7),
          ),
          child: Text(
            label,
            style: TextStyle(
              fontSize: 12,
              fontWeight: active ? FontWeight.w600 : FontWeight.w500,
              color: active ? c.accent : c.textSecondary,
            ),
          ),
        ),
      );
    }

    return Container(
      padding: const EdgeInsets.all(2),
      decoration: BoxDecoration(
        color: c.bgBase,
        borderRadius: BorderRadius.circular(9),
        border: Border.all(color: c.borderSubtle, width: 0.8),
      ),
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          tab(reflowLabel, TermRenderMode.reflow),
          tab(gridLabel, TermRenderMode.grid),
        ],
      ),
    );
  }
}

class _FontButton extends StatelessWidget {
  const _FontButton({
    required this.label,
    required this.tooltip,
    required this.enabled,
    required this.onTap,
  });

  final String label;
  final String tooltip;
  final bool enabled;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    return Tooltip(
      message: tooltip,
      child: Material(
        color: c.bgElevated,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(7),
          side: BorderSide(color: c.borderSubtle, width: 0.8),
        ),
        clipBehavior: Clip.antiAlias,
        child: InkWell(
          onTap: enabled ? onTap : null,
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 5),
            child: Text(
              label,
              style: TextStyle(
                fontSize: 12,
                fontWeight: FontWeight.w600,
                color: enabled ? c.textPrimary : c.textMuted.withValues(alpha: 0.45),
              ),
            ),
          ),
        ),
      ),
    );
  }
}
