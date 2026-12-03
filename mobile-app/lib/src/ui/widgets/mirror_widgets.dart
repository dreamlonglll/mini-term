import 'package:material_ui/material_ui.dart';
import 'package:flutter/services.dart';
import 'package:flutter_markdown_plus/flutter_markdown_plus.dart';
import 'package:markdown/markdown.dart' as md;

import '../../i18n/app_strings.dart';
import '../../rust/api/types.dart';
import '../../services/native_bridge.dart';
import '../../theme/app_theme.dart';
import '../../utils/project_tree.dart';

/// 代码块渲染器：顶部带语言标签与一键复制按钮，代码区可横向流畅滚动。
class _CodeBlockBuilder extends MarkdownElementBuilder {
  _CodeBlockBuilder({
    required this.colors,
    required this.strings,
  });

  final AppColors colors;
  final AppStrings strings;

  @override
  Widget? visitElementAfter(md.Element element, TextStyle? preferredStyle) {
    final text = element.textContent;
    final className = element.attributes['class'] ?? '';
    final isBlock = text.contains('\n') || className.startsWith('language-');
    if (!isBlock) {
      return null;
    }

    final language = className.startsWith('language-')
        ? className.substring('language-'.length).trim()
        : '';

    return _CopyableCodeBlock(
      code: text.endsWith('\n') ? text.substring(0, text.length - 1) : text,
      language: language,
      colors: colors,
      strings: strings,
    );
  }
}

class _CopyableCodeBlock extends StatefulWidget {
  const _CopyableCodeBlock({
    required this.code,
    required this.language,
    required this.colors,
    required this.strings,
  });

  final String code;
  final String language;
  final AppColors colors;
  final AppStrings strings;

  @override
  State<_CopyableCodeBlock> createState() => _CopyableCodeBlockState();
}

class _CopyableCodeBlockState extends State<_CopyableCodeBlock> {
  bool _copied = false;

  Future<void> _copy() async {
    await Clipboard.setData(ClipboardData(text: widget.code));
    HapticFeedback.lightImpact();
    if (!mounted) return;
    setState(() => _copied = true);
    await Future<void>.delayed(const Duration(seconds: 2));
    if (mounted) setState(() => _copied = false);
  }

  @override
  Widget build(BuildContext context) {
    final c = widget.colors;
    return Container(
      margin: const EdgeInsets.symmetric(vertical: 6),
      decoration: BoxDecoration(
        color: c.codeBg,
        borderRadius: BorderRadius.circular(10),
        border: Border.all(color: c.borderSubtle),
      ),
      clipBehavior: Clip.antiAlias,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Container(
            padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 5),
            decoration: BoxDecoration(
              color: c.bgElevated.withValues(alpha: 0.7),
              border: Border(bottom: BorderSide(color: c.borderSubtle, width: 0.6)),
            ),
            child: Row(
              children: [
                Text(
                  widget.language.isEmpty ? 'code' : widget.language,
                  style: TextStyle(
                    fontSize: 11.5,
                    fontFamily: 'monospace',
                    color: c.textMuted,
                  ),
                ),
                const Spacer(),
                InkWell(
                  borderRadius: BorderRadius.circular(6),
                  onTap: _copy,
                  child: Padding(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 6,
                      vertical: 2,
                    ),
                    child: Row(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        Icon(
                          _copied ? Icons.check_rounded : Icons.copy_rounded,
                          size: 13.5,
                          color: _copied ? c.success : c.textSecondary,
                        ),
                        const SizedBox(width: 4),
                        Text(
                          _copied ? widget.strings.copied : widget.strings.copy,
                          style: TextStyle(
                            fontSize: 11.5,
                            color: _copied ? c.success : c.textSecondary,
                          ),
                        ),
                      ],
                    ),
                  ),
                ),
              ],
            ),
          ),
          SingleChildScrollView(
            scrollDirection: Axis.horizontal,
            padding: const EdgeInsets.all(12),
            child: Text(
              widget.code,
              style: TextStyle(
                fontFamily: 'monospace',
                fontSize: 12.5,
                height: 1.48,
                color: c.textPrimary,
              ),
            ),
          ),
        ],
      ),
    );
  }
}

/// AI 回复与普通文本气泡。
class MirrorMessageCard extends StatefulWidget {
  const MirrorMessageCard({
    super.key,
    required this.message,
    required this.strings,
    this.onTapLink,
  });

  final UiMirrorMessage message;
  final AppStrings strings;

  /// 可选链接打开回调（测试或自定义覆盖）；缺省调用原生浏览器并失败兜底复制。
  final Future<bool> Function(String url)? onTapLink;

  @override
  State<MirrorMessageCard> createState() => _MirrorMessageCardState();
}

class _MirrorMessageCardState extends State<MirrorMessageCard> {
  static const _collapseChars = 420;
  static const _collapseLines = 9;
  bool _expanded = false;

  bool get _isAssistant => widget.message.source == 'assistant';

  bool get _shouldOfferCollapse {
    if (_isAssistant) return false;
    final text = widget.message.content;
    if (text.length > _collapseChars) return true;
    return '\n'.allMatches(text).length >= _collapseLines;
  }

  Future<void> _copyMessage(BuildContext context) async {
    await Clipboard.setData(ClipboardData(text: widget.message.content));
    HapticFeedback.lightImpact();
    if (!context.mounted) return;
    ScaffoldMessenger.of(context)
      ..hideCurrentSnackBar()
      ..showSnackBar(
        SnackBar(
          duration: const Duration(milliseconds: 1400),
          content: Text(widget.strings.copied),
        ),
      );
  }

  Future<void> _handleLinkTap(BuildContext context, String? href) async {
    final target = href?.trim() ?? '';
    if (target.isEmpty || target.startsWith('#')) return;
    HapticFeedback.selectionClick();
    final opened = widget.onTapLink != null
        ? await widget.onTapLink!(target)
        : await NativeBridge.openExternalUrl(target);
    if (opened || !context.mounted) return;
    await Clipboard.setData(ClipboardData(text: target));
    if (!context.mounted) return;
    ScaffoldMessenger.of(context)
      ..hideCurrentSnackBar()
      ..showSnackBar(
        SnackBar(
          duration: const Duration(milliseconds: 2200),
          content: Text(widget.strings.openLinkFailedCopied),
        ),
      );
  }

  Future<void> _openSelectTextSheet(BuildContext context) {
    final c = context.appColors;
    final s = widget.strings;
    final content = widget.message.content;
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
                      s.selectTextTitle,
                      style: TextStyle(
                        fontSize: 17,
                        fontWeight: FontWeight.w600,
                        color: c.textPrimary,
                      ),
                    ),
                    const Spacer(),
                    TextButton.icon(
                      onPressed: () {
                        Navigator.of(ctx).pop();
                        _copyMessage(context);
                      },
                      icon: const Icon(Icons.copy_rounded, size: 16),
                      label: Text(s.copyAll),
                    ),
                  ],
                ),
                const SizedBox(height: 8),
                Flexible(
                  child: SingleChildScrollView(
                    child: SelectableText(
                      content,
                      style: TextStyle(
                        fontSize: 14.5,
                        height: 1.55,
                        color: c.textPrimary,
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

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    final s = widget.strings;
    final msg = widget.message;
    final time = formatMessageTime(msg.timestamp);

    if (_isAssistant) {
      return Padding(
        padding: const EdgeInsets.symmetric(vertical: 6),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Row(
              children: [
                Icon(Icons.auto_awesome_rounded, size: 13.5, color: c.accent),
                const SizedBox(width: 5),
                Text(
                  s.sourceLabel(msg.source),
                  style: TextStyle(
                    fontSize: 12,
                    fontWeight: FontWeight.w600,
                    color: c.textSecondary,
                  ),
                ),
                if (time != null) ...[
                  const SizedBox(width: 8),
                  Text(
                    time,
                    style: TextStyle(fontSize: 11, color: c.textMuted),
                  ),
                ],
                const Spacer(),
                InkWell(
                  borderRadius: BorderRadius.circular(6),
                  onTap: () => _openSelectTextSheet(context),
                  child: Padding(
                    padding: const EdgeInsets.all(4),
                    child: Icon(
                      Icons.select_all_rounded,
                      size: 15,
                      color: c.textMuted,
                    ),
                  ),
                ),
                const SizedBox(width: 4),
                InkWell(
                  borderRadius: BorderRadius.circular(6),
                  onTap: () => _copyMessage(context),
                  child: Padding(
                    padding: const EdgeInsets.all(4),
                    child: Icon(
                      Icons.copy_rounded,
                      size: 14.5,
                      color: c.textMuted,
                    ),
                  ),
                ),
              ],
            ),
            const SizedBox(height: 6),
            GestureDetector(
              onLongPress: () {
                HapticFeedback.lightImpact();
                _openSelectTextSheet(context);
              },
              child: Container(
                padding:
                    const EdgeInsets.symmetric(horizontal: 14, vertical: 12),
                decoration: BoxDecoration(
                  color: c.bgSurface,
                  borderRadius: BorderRadius.circular(14),
                  border: Border.all(color: c.borderSubtle, width: 0.8),
                ),
                // 列表内绝不开 MarkdownBody(selectable: true)：它会给每个段落生成
                // 带 UniqueKey 的 EditableText/FocusNode，既拖慢滚动又易触发
                // InheritedElement._dependents 断言；选词改由独立底栏承担。
                child: MarkdownBody(
                  data: msg.content,
                  selectable: false,
                  extensionSet: md.ExtensionSet.gitHubFlavored,
                  onTapLink: (_, href, _) => _handleLinkTap(context, href),
                  builders: {
                    'code': _CodeBlockBuilder(colors: c, strings: s),
                  },
                  styleSheet: MarkdownStyleSheet(
                    p: TextStyle(
                      fontSize: 14.5,
                      height: 1.56,
                      color: c.textPrimary,
                    ),
                    a: TextStyle(
                      color: c.accent,
                      decoration: TextDecoration.underline,
                      decorationColor: c.accent.withValues(alpha: 0.7),
                    ),
                    h1: TextStyle(
                      fontSize: 18,
                      fontWeight: FontWeight.w700,
                      color: c.textPrimary,
                    ),
                    h2: TextStyle(
                      fontSize: 16.5,
                      fontWeight: FontWeight.w700,
                      color: c.textPrimary,
                    ),
                    h3: TextStyle(
                      fontSize: 15,
                      fontWeight: FontWeight.w600,
                      color: c.textPrimary,
                    ),
                    code: TextStyle(
                      fontFamily: 'monospace',
                      fontSize: 13,
                      color: c.accent,
                      backgroundColor: c.codeBg,
                    ),
                    codeblockPadding: EdgeInsets.zero,
                    codeblockDecoration: const BoxDecoration(),
                    blockquote: TextStyle(
                      color: c.textSecondary,
                      fontSize: 14,
                      height: 1.5,
                    ),
                    blockquoteDecoration: BoxDecoration(
                      color: c.bgBase,
                      border: Border(
                        left: BorderSide(color: c.borderStrong, width: 3),
                      ),
                    ),
                    listBullet:
                        TextStyle(color: c.textSecondary, fontSize: 14.5),
                    horizontalRuleDecoration: BoxDecoration(
                      border: Border(
                        top: BorderSide(color: c.borderSubtle, width: 1),
                      ),
                    ),
                    tableBorder:
                        TableBorder.all(color: c.borderSubtle, width: 0.7),
                    tableColumnWidth: const IntrinsicColumnWidth(),
                    tableHeadCellsDecoration: BoxDecoration(
                      color: c.bgElevated.withValues(alpha: 0.75),
                    ),
                    tableHead: TextStyle(
                      fontWeight: FontWeight.w600,
                      color: c.textPrimary,
                      fontSize: 13,
                    ),
                    tableBody: TextStyle(color: c.textPrimary, fontSize: 13),
                    tableCellsPadding: const EdgeInsets.symmetric(
                      horizontal: 10,
                      vertical: 6,
                    ),
                  ),
                ),
              ),
            ),
          ],
        ),
      );
    }

    // 桌面输入 / 移动端指令：折叠长文本 + 清晰来源区分
    final canCollapse = _shouldOfferCollapse;
    final collapsed = canCollapse && !_expanded;
    final isMobileSource = msg.source == 'mobile';

    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 6),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Row(
            children: [
              Icon(
                isMobileSource
                    ? Icons.smartphone_rounded
                    : Icons.terminal_rounded,
                size: 13.5,
                color: isMobileSource ? c.accent : c.textMuted,
              ),
              const SizedBox(width: 5),
              Text(
                s.sourceLabel(msg.source),
                style: TextStyle(
                  fontSize: 12,
                  fontWeight: FontWeight.w600,
                  color: isMobileSource ? c.accent : c.textSecondary,
                ),
              ),
              if (time != null) ...[
                const SizedBox(width: 8),
                Text(
                  time,
                  style: TextStyle(fontSize: 11, color: c.textMuted),
                ),
              ],
              const Spacer(),
              InkWell(
                borderRadius: BorderRadius.circular(6),
                onTap: () => _copyMessage(context),
                child: Padding(
                  padding: const EdgeInsets.all(4),
                  child: Icon(
                    Icons.copy_rounded,
                    size: 14.5,
                    color: c.textMuted,
                  ),
                ),
              ),
            ],
          ),
          const SizedBox(height: 6),
          GestureDetector(
            onLongPress: () {
              HapticFeedback.lightImpact();
              _openSelectTextSheet(context);
            },
            child: Container(
              padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 11),
              decoration: BoxDecoration(
                color: c.userBubbleBg,
                borderRadius: BorderRadius.circular(14),
                border: Border.all(color: c.userBubbleBorder, width: 0.9),
              ),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(
                    msg.content,
                    maxLines: collapsed ? _collapseLines : null,
                    overflow: collapsed ? TextOverflow.ellipsis : null,
                    style: TextStyle(
                      fontSize: 14.5,
                      height: 1.5,
                      color: c.textPrimary,
                    ),
                  ),
                  if (canCollapse) ...[
                    const SizedBox(height: 6),
                    Align(
                      alignment: Alignment.centerRight,
                      child: TextButton(
                        style: TextButton.styleFrom(
                          visualDensity: VisualDensity.compact,
                          padding: const EdgeInsets.symmetric(
                            horizontal: 8,
                            vertical: 2,
                          ),
                        ),
                        onPressed: () => setState(() => _expanded = !_expanded),
                        child: Text(
                          _expanded ? s.collapseText : s.expandText,
                          style: const TextStyle(fontSize: 12.5),
                        ),
                      ),
                    ),
                  ],
                ],
              ),
            ),
          ),
        ],
      ),
    );
  }
}

/// 居中打断提示。
class InterruptRowWidget extends StatelessWidget {
  const InterruptRowWidget({
    super.key,
    required this.message,
    required this.strings,
  });

  final UiMirrorMessage message;
  final AppStrings strings;

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    final time = formatMessageTime(message.timestamp);
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 10),
      child: Row(
        children: [
          Expanded(child: Divider(color: c.borderSubtle, height: 1)),
          Container(
            margin: const EdgeInsets.symmetric(horizontal: 10),
            padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 4),
            decoration: BoxDecoration(
              color: c.bgSurface,
              borderRadius: BorderRadius.circular(99),
              border: Border.all(color: c.borderSubtle),
            ),
            child: Text(
              time == null
                  ? strings.interruptedLabel
                  : '${strings.interruptedLabel} · $time',
              style: TextStyle(fontSize: 11.5, color: c.textMuted),
            ),
          ),
          Expanded(child: Divider(color: c.borderSubtle, height: 1)),
        ],
      ),
    );
  }
}

/// 连续工具调用可折叠组。
class ToolGroupCard extends StatelessWidget {
  const ToolGroupCard({
    super.key,
    required this.tools,
    required this.expanded,
    required this.strings,
    required this.onToggle,
  });

  final List<UiMirrorMessage> tools;
  final bool expanded;
  final AppStrings strings;
  final VoidCallback onToggle;

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    final latest = tools.last;
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 4),
      child: Material(
        color: c.bgSurface,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(12),
          side: BorderSide(color: c.borderSubtle, width: 0.8),
        ),
        clipBehavior: Clip.antiAlias,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            InkWell(
              onTap: onToggle,
              child: Padding(
                padding: const EdgeInsets.symmetric(
                  horizontal: 12,
                  vertical: 9,
                ),
                child: Row(
                  children: [
                    AnimatedRotation(
                      turns: expanded ? 0.25 : 0,
                      duration: const Duration(milliseconds: 160),
                      child: Icon(
                        Icons.chevron_right_rounded,
                        size: 18,
                        color: c.textMuted,
                      ),
                    ),
                    const SizedBox(width: 6),
                    Text(
                      strings.toolsSummary(tools.length),
                      style: TextStyle(
                        fontSize: 12.5,
                        fontWeight: FontWeight.w600,
                        color: c.textSecondary,
                      ),
                    ),
                    const SizedBox(width: 8),
                    Expanded(
                      child: Text(
                        strings.toolsLatest(formatToolLabel(latest)),
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(
                          fontSize: 12,
                          fontFamily: 'monospace',
                          color: c.textMuted,
                        ),
                      ),
                    ),
                  ],
                ),
              ),
            ),
            AnimatedCrossFade(
              duration: const Duration(milliseconds: 180),
              crossFadeState: expanded
                  ? CrossFadeState.showSecond
                  : CrossFadeState.showFirst,
              firstChild: const SizedBox.shrink(),
              secondChild: Container(
                padding: const EdgeInsets.fromLTRB(12, 4, 12, 10),
                decoration: BoxDecoration(
                  border: Border(
                    top: BorderSide(color: c.borderSubtle, width: 0.6),
                  ),
                ),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: tools.map((m) {
                    final name = m.toolName?.trim() ?? '';
                    final target = m.toolTarget?.trim() ?? '';
                    return Padding(
                      padding: const EdgeInsets.symmetric(vertical: 3),
                      child: Row(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [
                          if (name.isNotEmpty) ...[
                            Container(
                              padding: const EdgeInsets.symmetric(
                                horizontal: 6,
                                vertical: 1.5,
                              ),
                              decoration: BoxDecoration(
                                color: c.bgElevated,
                                borderRadius: BorderRadius.circular(5),
                              ),
                              child: Text(
                                name,
                                style: TextStyle(
                                  fontSize: 11.5,
                                  fontFamily: 'monospace',
                                  fontWeight: FontWeight.w600,
                                  color: c.accent,
                                ),
                              ),
                            ),
                            const SizedBox(width: 8),
                          ],
                          Expanded(
                            child: Text(
                              name.isNotEmpty ? target : m.content,
                              style: TextStyle(
                                fontSize: 12,
                                fontFamily: 'monospace',
                                color: c.textSecondary,
                                height: 1.35,
                              ),
                            ),
                          ),
                        ],
                      ),
                    );
                  }).toList(growable: false),
                ),
              ),
            ),
          ],
        ),
      ),
    );
  }
}

/// AI 提问卡片：大触控热区单选按钮、进度防抖、已答/过期明确标记。
class QuestionCardWidget extends StatelessWidget {
  const QuestionCardWidget({
    super.key,
    required this.row,
    required this.strings,
    required this.canInteract,
    required this.sending,
    required this.answeredProgress,
    required this.onSelectOption,
    this.readOnly = false,
    this.onOpenTerminal,
  });

  final UiMirrorRow row;
  final AppStrings strings;
  final bool canInteract;
  final bool sending;
  final int answeredProgress;
  final void Function(int seq, String questionId, int questionIndex, int optionIndex)
      onSelectOption;
  final bool readOnly;
  final VoidCallback? onOpenTerminal;

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    final msg = row.message!;
    final time = formatMessageTime(msg.timestamp);
    final answered = row.questionAnswered;
    final active = !readOnly && row.questionActive && !answered;
    final interactive = active && canInteract;
    final questionId = msg.questionId ?? '';

    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 6),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Row(
            children: [
              Icon(Icons.help_outline_rounded, size: 14, color: c.attention),
              const SizedBox(width: 5),
              Text(
                strings.questionBadge,
                style: TextStyle(
                  fontSize: 12,
                  fontWeight: FontWeight.w600,
                  color: c.attention,
                ),
              ),
              if (time != null) ...[
                const SizedBox(width: 8),
                Text(time, style: TextStyle(fontSize: 11, color: c.textMuted)),
              ],
            ],
          ),
          const SizedBox(height: 6),
          Container(
            padding: const EdgeInsets.all(14),
            decoration: BoxDecoration(
              color: c.bgSurface,
              borderRadius: BorderRadius.circular(14),
              border: Border.all(
                color: interactive ? c.attention : c.borderSubtle,
                width: interactive ? 1.3 : 0.9,
              ),
            ),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                if (msg.questions.isEmpty)
                  Text(
                    msg.content,
                    style: TextStyle(
                      fontSize: 14.5,
                      color: c.textPrimary,
                      height: 1.5,
                    ),
                  )
                else
                  ...msg.questions.asMap().entries.map((entry) {
                    final qi = entry.key;
                    final q = entry.value;
                    final stepInteractive = interactive &&
                        !sending &&
                        !q.multiSelect &&
                        questionId.isNotEmpty &&
                        qi == answeredProgress;

                    return Padding(
                      padding: EdgeInsets.only(top: qi == 0 ? 0 : 14),
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.stretch,
                        children: [
                          if (q.header.trim().isNotEmpty) ...[
                            Text(
                              q.header,
                              style: TextStyle(
                                fontSize: 12,
                                fontWeight: FontWeight.w700,
                                color: c.attention,
                              ),
                            ),
                            const SizedBox(height: 3),
                          ],
                          Text(
                            q.question,
                            style: TextStyle(
                              fontSize: 14.5,
                              fontWeight: FontWeight.w600,
                              color: c.textPrimary,
                              height: 1.45,
                            ),
                          ),
                          const SizedBox(height: 10),
                          ...q.options.asMap().entries.map((optEntry) {
                            final oi = optEntry.key;
                            final opt = optEntry.value;
                            final chosen = row.answeredLabels.contains(opt.label);
                            return Padding(
                              padding: const EdgeInsets.only(bottom: 8),
                              child: Material(
                                color: chosen
                                    ? c.success.withValues(alpha: 0.16)
                                    : stepInteractive
                                        ? c.bgBase
                                        : c.bgBase.withValues(alpha: 0.55),
                                shape: RoundedRectangleBorder(
                                  borderRadius: BorderRadius.circular(12),
                                  side: BorderSide(
                                    color: chosen
                                        ? c.success
                                        : stepInteractive
                                            ? c.borderStrong
                                            : c.borderSubtle,
                                    width: chosen ? 1.2 : 0.9,
                                  ),
                                ),
                                clipBehavior: Clip.antiAlias,
                                child: InkWell(
                                  onTap: stepInteractive
                                      ? () {
                                          HapticFeedback.mediumImpact();
                                          onSelectOption(
                                            msg.seq,
                                            questionId,
                                            qi,
                                            oi,
                                          );
                                        }
                                      : null,
                                  child: Padding(
                                    padding: const EdgeInsets.symmetric(
                                      horizontal: 13,
                                      vertical: 12,
                                    ),
                                    child: Row(
                                      children: [
                                        Expanded(
                                          child: Column(
                                            crossAxisAlignment:
                                                CrossAxisAlignment.start,
                                            children: [
                                              Text(
                                                opt.label,
                                                style: TextStyle(
                                                  fontSize: 14.5,
                                                  fontWeight: FontWeight.w600,
                                                  color: stepInteractive || chosen
                                                      ? c.textPrimary
                                                      : c.textSecondary,
                                                ),
                                              ),
                                              if (opt.description
                                                  .trim()
                                                  .isNotEmpty) ...[
                                                const SizedBox(height: 3),
                                                Text(
                                                  opt.description,
                                                  style: TextStyle(
                                                    fontSize: 12.5,
                                                    color: c.textMuted,
                                                    height: 1.38,
                                                  ),
                                                ),
                                              ],
                                            ],
                                          ),
                                        ),
                                        if (chosen)
                                          Icon(
                                            Icons.check_circle_rounded,
                                            size: 18,
                                            color: c.success,
                                          )
                                        else if (stepInteractive)
                                          Icon(
                                            Icons.chevron_right_rounded,
                                            size: 18,
                                            color: c.textMuted,
                                          ),
                                      ],
                                    ),
                                  ),
                                ),
                              ),
                            );
                          }),
                          if (!readOnly && q.multiSelect) ...[
                            Row(
                              children: [
                                Expanded(
                                  child: Text(
                                    interactive && onOpenTerminal != null
                                        ? strings.questionMultiSelectTerminalHint
                                        : strings.questionMultiSelectHint,
                                    style: TextStyle(
                                      fontSize: 12,
                                      color: c.textMuted,
                                    ),
                                  ),
                                ),
                                if (interactive && onOpenTerminal != null) ...[
                                  const SizedBox(width: 8),
                                  TextButton.icon(
                                    style: TextButton.styleFrom(
                                      visualDensity: VisualDensity.compact,
                                      padding: const EdgeInsets.symmetric(
                                        horizontal: 10,
                                        vertical: 4,
                                      ),
                                    ),
                                    onPressed: onOpenTerminal,
                                    icon: const Icon(
                                      Icons.terminal_rounded,
                                      size: 15,
                                    ),
                                    label: Text(
                                      strings.openTerminalToAnswer,
                                      style: const TextStyle(fontSize: 12.5),
                                    ),
                                  ),
                                ],
                              ],
                            ),
                          ],
                        ],
                      ),
                    );
                  }),
                if (answered) ...[
                  const SizedBox(height: 4),
                  Row(
                    children: [
                      Icon(Icons.check_circle_outline_rounded,
                          size: 15, color: c.success),
                      const SizedBox(width: 6),
                      Expanded(
                        child: Text(
                          row.answeredLabels.isNotEmpty
                              ? '${strings.questionAnswered}: ${row.answeredLabels.join(', ')}'
                              : strings.questionHandled,
                          style: TextStyle(
                            fontSize: 12.5,
                            fontWeight: FontWeight.w500,
                            color: c.success,
                          ),
                        ),
                      ),
                    ],
                  ),
                ] else if (!readOnly && !row.questionActive) ...[
                  const SizedBox(height: 4),
                  Text(
                    strings.questionExpired,
                    style: TextStyle(fontSize: 12.5, color: c.textMuted),
                  ),
                ],
              ],
            ),
          ),
        ],
      ),
    );
  }
}
