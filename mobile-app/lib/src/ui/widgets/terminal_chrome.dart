import 'dart:async';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../../i18n/app_strings.dart';
import '../../rust/api/types.dart';
import '../../services/local_storage.dart';
import '../../theme/app_theme.dart';
import '../../utils/input_assist.dart';

enum TermKeyEmphasis { normal, accent, success, danger }

class TermQuickKeyDef {
  const TermQuickKeyDef(
    this.key,
    this.label, [
    this.emphasis = TermKeyEmphasis.normal,
  ]);

  final UiTerminalKey key;
  final String label;
  final TermKeyEmphasis emphasis;
}

/// 待授权/待确认时在按键栏上方浮现的一键确认条（无须横向滚动即可触达）。
const List<TermQuickKeyDef> termConfirmKeys = [
  TermQuickKeyDef(UiTerminalKey.keyY, 'y', TermKeyEmphasis.success),
  TermQuickKeyDef(UiTerminalKey.keyA, 'a', TermKeyEmphasis.accent),
  TermQuickKeyDef(UiTerminalKey.keyN, 'n', TermKeyEmphasis.danger),
  TermQuickKeyDef(UiTerminalKey.up, '↑'),
  TermQuickKeyDef(UiTerminalKey.down, '↓'),
  TermQuickKeyDef(UiTerminalKey.enter, '↵', TermKeyEmphasis.accent),
  TermQuickKeyDef(UiTerminalKey.space, 'Space'),
  TermQuickKeyDef(UiTerminalKey.digit1, '1'),
  TermQuickKeyDef(UiTerminalKey.digit2, '2'),
  TermQuickKeyDef(UiTerminalKey.digit3, '3'),
  TermQuickKeyDef(UiTerminalKey.digit4, '4'),
  TermQuickKeyDef(UiTerminalKey.escape, 'Esc', TermKeyEmphasis.accent),
];

/// 24 键完整应急特殊按键栏（对齐协议 `TerminalKey` 与最新 PWA 布局）。
const List<TermQuickKeyDef> termQuickKeys = [
  TermQuickKeyDef(UiTerminalKey.escape, 'Esc', TermKeyEmphasis.accent),
  TermQuickKeyDef(UiTerminalKey.ctrlC, 'Ctrl+C', TermKeyEmphasis.danger),
  TermQuickKeyDef(UiTerminalKey.up, '↑'),
  TermQuickKeyDef(UiTerminalKey.down, '↓'),
  TermQuickKeyDef(UiTerminalKey.enter, '↵', TermKeyEmphasis.accent),
  TermQuickKeyDef(UiTerminalKey.keyY, 'y', TermKeyEmphasis.success),
  TermQuickKeyDef(UiTerminalKey.keyN, 'n', TermKeyEmphasis.danger),
  TermQuickKeyDef(UiTerminalKey.keyA, 'a', TermKeyEmphasis.accent),
  TermQuickKeyDef(UiTerminalKey.digit1, '1'),
  TermQuickKeyDef(UiTerminalKey.digit2, '2'),
  TermQuickKeyDef(UiTerminalKey.digit3, '3'),
  TermQuickKeyDef(UiTerminalKey.digit4, '4'),
  TermQuickKeyDef(UiTerminalKey.tab, 'Tab'),
  TermQuickKeyDef(UiTerminalKey.shiftTab, '⇧Tab'),
  TermQuickKeyDef(UiTerminalKey.left, '←'),
  TermQuickKeyDef(UiTerminalKey.right, '→'),
  TermQuickKeyDef(UiTerminalKey.space, 'Space'),
  TermQuickKeyDef(UiTerminalKey.backspace, '⌫'),
  TermQuickKeyDef(UiTerminalKey.ctrlD, 'Ctrl+D'),
  TermQuickKeyDef(UiTerminalKey.ctrlU, 'Ctrl+U'),
  TermQuickKeyDef(UiTerminalKey.home, 'Home'),
  TermQuickKeyDef(UiTerminalKey.end, 'End'),
  TermQuickKeyDef(UiTerminalKey.pageUp, 'PgUp'),
  TermQuickKeyDef(UiTerminalKey.pageDown, 'PgDn'),
];

final _hexColorRe = RegExp(r'^#([0-9a-fA-F]{6})$');

Color? resolveTermColor(String? raw, AppColors c) {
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

TextStyle buildTermSpanStyle(
  UiTerminalSpan span,
  TextStyle baseStyle,
  AppColors c,
) {
  final fg = resolveTermColor(span.fg, c);
  final bg = resolveTermColor(span.bg, c);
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

List<InlineSpan> buildTermPlainSpans(
  List<UiTerminalSpan> spans,
  TextStyle baseStyle,
  AppColors c,
) {
  if (spans.isEmpty) return const [];
  return spans
      .map(
        (s) => TextSpan(
          text: s.text,
          style: buildTermSpanStyle(s, baseStyle, c),
        ),
      )
      .toList(growable: false);
}

List<InlineSpan> buildTermSpansWithCursor(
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
    final style = buildTermSpanStyle(span, baseStyle, c);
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

class ReflowParagraph {
  ReflowParagraph(this.rows);
  final List<(int, List<UiTerminalSpan>)> rows;
}

/// 将连续 `wrapped: true` 的软换行归并为自然段，适配手机竖屏自然折行。
List<ReflowParagraph> buildReflowParagraphs(List<UiTerminalLine> lines) {
  final result = <ReflowParagraph>[];
  for (var i = 0; i < lines.length; i++) {
    final line = lines[i];
    if (result.isEmpty || !line.wrapped) {
      result.add(ReflowParagraph([(i, line.spans)]));
    } else {
      result.last.rows.add((i, line.spans));
    }
  }
  return result;
}

/// 终端全文复制弹层（旧快照组件与新流式组件共用）。
Future<void> showTerminalCopySheet({
  required BuildContext context,
  required AppStrings strings,
  required String plainText,
}) {
  final c = context.appColors;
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
                    strings.termCopyTitle,
                    style: TextStyle(
                      fontSize: 17,
                      fontWeight: FontWeight.w600,
                      color: c.textPrimary,
                    ),
                  ),
                  const Spacer(),
                  TextButton.icon(
                    onPressed: () async {
                      await Clipboard.setData(ClipboardData(text: plainText));
                      HapticFeedback.lightImpact();
                      if (!ctx.mounted) return;
                      Navigator.of(ctx).pop();
                      if (!context.mounted) return;
                      ScaffoldMessenger.of(context)
                        ..hideCurrentSnackBar()
                        ..showSnackBar(
                          SnackBar(
                            duration: const Duration(milliseconds: 1400),
                            content: Text(strings.copied),
                          ),
                        );
                    },
                    icon: const Icon(Icons.copy_rounded, size: 16),
                    label: Text(strings.copyAll),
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
                      plainText.isEmpty ? strings.termEmpty : plainText,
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

/// 终端顶部控制条（重排/原屏切换 + 尺寸徽标 + 字号调节 + 复制按钮）。
class TerminalTopBar extends StatelessWidget {
  const TerminalTopBar({
    super.key,
    required this.strings,
    required this.mode,
    required this.fontSize,
    required this.onModeChanged,
    required this.onStepFontSize,
    required this.onCopy,
    this.sizeLabel,
  });

  final AppStrings strings;
  final TermRenderMode mode;
  final int fontSize;
  final ValueChanged<TermRenderMode> onModeChanged;
  final ValueChanged<int> onStepFontSize;
  final VoidCallback? onCopy;
  final String? sizeLabel;

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 7),
      decoration: BoxDecoration(
        color: c.bgSurface,
        border: Border(bottom: BorderSide(color: c.borderSubtle, width: 0.7)),
      ),
      child: Row(
        children: [
          _ModeToggle(
            reflowLabel: strings.termReflowMode,
            gridLabel: strings.termGridMode,
            mode: mode,
            onChanged: onModeChanged,
          ),
          const Spacer(),
          if (sizeLabel != null)
            Padding(
              padding: const EdgeInsets.only(right: 8),
              child: Text(
                sizeLabel!,
                style: TextStyle(
                  fontFamily: 'monospace',
                  fontSize: 11.5,
                  color: c.textMuted,
                ),
              ),
            ),
          _FontButton(
            label: 'A-',
            tooltip: strings.termFontSmaller,
            enabled: fontSize > LocalStorageService.minTermFontSize,
            onTap: () => onStepFontSize(-1),
          ),
          const SizedBox(width: 4),
          _FontButton(
            label: 'A+',
            tooltip: strings.termFontLarger,
            enabled: fontSize < LocalStorageService.maxTermFontSize,
            onTap: () => onStepFontSize(1),
          ),
          const SizedBox(width: 4),
          Tooltip(
            message: strings.termCopyTooltip,
            child: Material(
              color: c.bgElevated,
              shape: RoundedRectangleBorder(
                borderRadius: BorderRadius.circular(7),
                side: BorderSide(color: c.borderSubtle, width: 0.8),
              ),
              clipBehavior: Clip.antiAlias,
              child: InkWell(
                onTap: onCopy,
                child: Padding(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 7,
                    vertical: 5,
                  ),
                  child: Icon(
                    Icons.copy_rounded,
                    size: 14,
                    color: onCopy == null
                        ? c.textMuted.withValues(alpha: 0.45)
                        : c.textPrimary,
                  ),
                ),
              ),
            ),
          ),
        ],
      ),
    );
  }
}

/// 终端「回到底部」悬浮胶囊按钮。
class TerminalJumpBottomPill extends StatelessWidget {
  const TerminalJumpBottomPill({
    super.key,
    required this.label,
    required this.onTap,
  });

  final String label;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    return Positioned(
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
          onTap: onTap,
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
                  label,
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
    );
  }
}

/// 终端底部确认条（待授权时浮出）+ 24 键应急特殊按键栏。
class TerminalKeyBars extends StatefulWidget {
  const TerminalKeyBars({
    super.key,
    required this.strings,
    required this.showConfirmBar,
    required this.disabled,
    required this.onSendKey,
  });

  final AppStrings strings;
  final bool showConfirmBar;
  final bool disabled;
  final Future<bool> Function(UiTerminalKey key) onSendKey;

  @override
  State<TerminalKeyBars> createState() => _TerminalKeyBarsState();
}

class _TerminalKeyBarsState extends State<TerminalKeyBars> {
  UiTerminalKey? _flashedKey;
  Timer? _flashTimer;

  @override
  void dispose() {
    _flashTimer?.cancel();
    super.dispose();
  }

  Future<void> _sendKey(UiTerminalKey key) async {
    if (widget.disabled) return;
    HapticFeedback.selectionClick();
    final sent = await widget.onSendKey(key);
    if (!sent || !mounted) return;
    setState(() => _flashedKey = key);
    _flashTimer?.cancel();
    _flashTimer = Timer(const Duration(milliseconds: 160), () {
      if (mounted) setState(() => _flashedKey = null);
    });
  }

  Widget _buildKeyChip(TermQuickKeyDef def, AppColors c) {
    final disabled = widget.disabled;
    final flashed = _flashedKey == def.key;
    final (Color bg, Color fg, Color border) = switch (def.emphasis) {
      TermKeyEmphasis.danger => (
          c.error.withValues(alpha: flashed ? 0.32 : 0.14),
          c.error,
          c.error.withValues(alpha: 0.45),
        ),
      TermKeyEmphasis.success => (
          c.success.withValues(alpha: flashed ? 0.32 : 0.14),
          c.success,
          c.success.withValues(alpha: 0.45),
        ),
      TermKeyEmphasis.accent => (
          c.accent.withValues(alpha: flashed ? 0.32 : 0.15),
          c.accent,
          c.accent.withValues(alpha: 0.45),
        ),
      TermKeyEmphasis.normal => (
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
          onTap: disabled ? null : () => _sendKey(def.key),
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

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    return Column(
      mainAxisSize: MainAxisSize.min,
      children: [
        if (widget.showConfirmBar)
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
                      widget.strings.termConfirmLabel,
                      style: TextStyle(
                        fontSize: 11.5,
                        fontWeight: FontWeight.w700,
                        color: c.attention,
                      ),
                    ),
                  ),
                  for (final k in termConfirmKeys) _buildKeyChip(k, c),
                ],
              ),
            ),
          ),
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
                for (final k in termQuickKeys) _buildKeyChip(k, c),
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
                color: enabled
                    ? c.textPrimary
                    : c.textMuted.withValues(alpha: 0.45),
              ),
            ),
          ),
        ),
      ),
    );
  }
}
