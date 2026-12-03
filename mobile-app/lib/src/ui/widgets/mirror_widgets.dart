import 'dart:typed_data';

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

/// AI 提问卡片：借鉴 t3code 的本地草稿表单交互——单选/多选/Other 自定义文本均在本地即时
/// 切换高亮、支持随时改选，填齐全部题目后由底部「提交回答」按钮一次性提交。
class QuestionCardWidget extends StatefulWidget {
  const QuestionCardWidget({
    super.key,
    required this.row,
    required this.strings,
    required this.canInteract,
    required this.sending,
    required this.answeredProgress,
    required this.onSubmitAnswers,
    this.supportsBatch = true,
    this.readOnly = false,
    this.onOpenTerminal,
  });

  final UiMirrorRow row;
  final AppStrings strings;
  final bool canInteract;
  final bool sending;
  final int answeredProgress;
  final bool supportsBatch;

  /// 整组提交。返回 false = 没发出去（镜像未就绪、槽位占用、降级模式拒收等），
  /// 卡片据此立即解除「已提交，等待确认」并保留草稿。
  final Future<bool> Function(
    int seq,
    String questionId,
    List<UiQuestionAnswerItem> answers,
  ) onSubmitAnswers;
  final bool readOnly;
  final VoidCallback? onOpenTerminal;

  @override
  State<QuestionCardWidget> createState() => _QuestionCardWidgetState();
}

class _QuestionCardWidgetState extends State<QuestionCardWidget> {
  final Map<int, Set<int>> _selectedByQuestion = {};
  final Map<int, TextEditingController> _customControllers = {};
  bool _submittedDraft = false;

  @override
  void didUpdateWidget(covariant QuestionCardWidget oldWidget) {
    super.didUpdateWidget(oldWidget);
    final oldMsg = oldWidget.row.message;
    final newMsg = widget.row.message;
    if (oldMsg?.seq != newMsg?.seq || oldMsg?.questionId != newMsg?.questionId) {
      _selectedByQuestion.clear();
      for (final ctrl in _customControllers.values) {
        ctrl.dispose();
      }
      _customControllers.clear();
      _submittedDraft = false;
      return;
    }

    final total = newMsg?.questions.length ?? 0;
    if (widget.row.questionAnswered) {
      _submittedDraft = false;
    } else if (oldWidget.sending &&
        !widget.sending &&
        widget.answeredProgress < total) {
      // 提交失败或超时：解除等待态并完整保留用户草稿，方便直接点重试
      _submittedDraft = false;
    }
  }

  @override
  void dispose() {
    for (final ctrl in _customControllers.values) {
      ctrl.dispose();
    }
    super.dispose();
  }

  TextEditingController _controllerFor(int qi) {
    return _customControllers.putIfAbsent(qi, TextEditingController.new);
  }

  /// 桌面端追加在单选题尾部、选中后 TUI 进文本输入态的自定义兜底项（Claude / agy「Other」、
  /// OMP「Other (type your own)」、Grok「Type your answer here」）。Codex 的
  /// 「None of the above」选中即提交、没有输入态，是普通选项，不在此列。
  bool _isCustomFallbackOption(UiQuestionItem q, int oi) {
    if (q.multiSelect || q.options.isEmpty || oi != q.options.length - 1) {
      return false;
    }
    final label = q.options[oi].label;
    return label == 'Other' ||
        label == 'Other (type your own)' ||
        label == 'Type your answer here';
  }

  /// 该题当前选中的是会进输入态的兜底项。
  bool _fallbackPicked(int qi, UiQuestionItem q) {
    final chosen = _selectedByQuestion[qi];
    return chosen != null &&
        chosen.length == 1 &&
        _isCustomFallbackOption(q, chosen.first);
  }

  String _customText(int qi) => _customControllers[qi]?.text.trim() ?? '';

  /// 降级逐题作答（旧桌面 / 旧中转）时非末题选了兜底项：文本送不过去，下一题的按键
  /// 还会灌进 TUI 打开的输入框。末题仍允许（随后在底部指令框接着打字）。
  bool _legacyFallbackBlocked(int qi, UiQuestionItem q, int total) =>
      !widget.supportsBatch && qi < total - 1 && _fallbackPicked(qi, q);

  void _toggleOption(int qi, UiQuestionItem q, int oi) {
    HapticFeedback.selectionClick();
    setState(() {
      final chosen = _selectedByQuestion.putIfAbsent(qi, () => <int>{});
      if (q.multiSelect) {
        if (!chosen.remove(oi)) {
          chosen.add(oi);
        }
      } else {
        chosen
          ..clear()
          ..add(oi);
      }
    });
  }

  Future<void> _submit(UiMirrorMessage msg, String questionId) async {
    final questions = msg.questions;
    final answers = <UiQuestionAnswerItem>[];
    for (var qi = 0; qi < questions.length; qi++) {
      final q = questions[qi];
      final chosen = (_selectedByQuestion[qi] ?? const <int>{}).toList()..sort();
      if (chosen.isEmpty) return;
      String? customText;
      if (!q.multiSelect &&
          widget.supportsBatch &&
          _isCustomFallbackOption(q, chosen.first)) {
        final text = _customText(qi);
        // 兜底项的自定义回答必填（按钮已据此禁用，这里兜底）
        if (text.isEmpty) return;
        customText = text;
      }
      answers.add(
        UiQuestionAnswerItem(
          optionIndices: Uint32List.fromList(chosen),
          customText: customText,
        ),
      );
    }

    HapticFeedback.mediumImpact();
    setState(() {
      _submittedDraft = true;
    });
    bool sent;
    try {
      sent = await widget.onSubmitAnswers(msg.seq, questionId, answers);
    } catch (_) {
      sent = false;
    }
    if (sent || !mounted) return;
    final current = widget.row.message;
    // 没发出去（Rust 侧直接回 false，sending 不会翻转）：仍是同一个提问就解除等待态、保留草稿
    if (current?.seq == msg.seq && current?.questionId == questionId) {
      setState(() {
        _submittedDraft = false;
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    final s = widget.strings;
    final row = widget.row;
    final msg = row.message!;
    final time = formatMessageTime(msg.timestamp);
    final answered = row.questionAnswered;
    final active = !widget.readOnly && row.questionActive && !answered;
    final interactive = active && widget.canInteract;
    final questionId = msg.questionId ?? '';
    final total = msg.questions.length;

    final waitingConfirm = !answered &&
        (_submittedDraft || (total > 0 && widget.answeredProgress >= total));
    final editable =
        interactive && !widget.sending && !waitingConfirm && questionId.isNotEmpty;

    final hasBlockedMultiSelect =
        !widget.supportsBatch && msg.questions.any((q) => q.multiSelect);
    var completedCount = 0;
    // 整组作答时选了兜底项就必须填自定义回答，否则 TUI 停在输入框里
    var customMissing = false;
    var legacyCustomBlocked = false;
    for (var qi = 0; qi < total; qi++) {
      final q = msg.questions[qi];
      if ((_selectedByQuestion[qi]?.isNotEmpty ?? false)) {
        completedCount++;
      }
      if (widget.supportsBatch &&
          _fallbackPicked(qi, q) &&
          _customText(qi).isEmpty) {
        customMissing = true;
      }
      if (_legacyFallbackBlocked(qi, q, total)) {
        legacyCustomBlocked = true;
      }
    }
    final allSelected =
        total > 0 && completedCount == total && !hasBlockedMultiSelect;
    final allReady = allSelected && !customMissing && !legacyCustomBlocked;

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
                s.questionBadge,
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
              if (active && total > 1) ...[
                const SizedBox(width: 8),
                Container(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 7,
                    vertical: 2,
                  ),
                  decoration: BoxDecoration(
                    color: allReady
                        ? c.success.withValues(alpha: 0.16)
                        : c.bgElevated,
                    borderRadius: BorderRadius.circular(999),
                    border: Border.all(
                      color: allReady ? c.success : c.borderSubtle,
                      width: 0.8,
                    ),
                  ),
                  child: Text(
                    s.questionProgressBadge(completedCount, total),
                    style: TextStyle(
                      fontSize: 10.5,
                      fontWeight: FontWeight.w600,
                      color: allReady ? c.success : c.textSecondary,
                    ),
                  ),
                ),
              ],
              const Spacer(),
              if (interactive && widget.onOpenTerminal != null)
                InkWell(
                  borderRadius: BorderRadius.circular(8),
                  onTap: widget.onOpenTerminal,
                  child: Padding(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 6,
                      vertical: 2,
                    ),
                    child: Row(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        Icon(
                          Icons.terminal_rounded,
                          size: 13.5,
                          color: c.textMuted,
                        ),
                        const SizedBox(width: 4),
                        Text(
                          s.questionTerminalShortcut,
                          style: TextStyle(
                            fontSize: 11.5,
                            color: c.textMuted,
                            fontWeight: FontWeight.w500,
                          ),
                        ),
                      ],
                    ),
                  ),
                ),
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
                    final qBlockedMulti = q.multiSelect && !widget.supportsBatch;
                    final qEditable = editable && !qBlockedMulti;
                    final selectedSet = _selectedByQuestion[qi] ?? const <int>{};
                    final qAnsweredLocally = selectedSet.isNotEmpty;

                    return Padding(
                      padding: EdgeInsets.only(top: qi == 0 ? 0 : 16),
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.stretch,
                        children: [
                          if (qi > 0) ...[
                            Divider(
                              height: 1,
                              thickness: 0.7,
                              color: c.borderSubtle,
                            ),
                            const SizedBox(height: 14),
                          ],
                          Row(
                            crossAxisAlignment: CrossAxisAlignment.center,
                            children: [
                              if (total > 1) ...[
                                Container(
                                  width: 20,
                                  height: 20,
                                  alignment: Alignment.center,
                                  decoration: BoxDecoration(
                                    shape: BoxShape.circle,
                                    color: answered || qAnsweredLocally
                                        ? (answered ? c.success : c.accent)
                                            .withValues(alpha: 0.18)
                                        : c.bgElevated,
                                    border: Border.all(
                                      color: answered
                                          ? c.success
                                          : qAnsweredLocally
                                              ? c.accent
                                              : c.borderStrong,
                                      width: 0.9,
                                    ),
                                  ),
                                  child: answered || qAnsweredLocally
                                      ? Icon(
                                          Icons.check_rounded,
                                          size: 13,
                                          color:
                                              answered ? c.success : c.accent,
                                        )
                                      : Text(
                                          '${qi + 1}',
                                          style: TextStyle(
                                            fontSize: 11,
                                            fontWeight: FontWeight.w700,
                                            color: c.textSecondary,
                                          ),
                                        ),
                                ),
                                const SizedBox(width: 7),
                              ],
                              if (q.header.trim().isNotEmpty) ...[
                                Flexible(
                                  child: Text(
                                    q.header,
                                    maxLines: 1,
                                    overflow: TextOverflow.ellipsis,
                                    style: TextStyle(
                                      fontSize: 12,
                                      fontWeight: FontWeight.w700,
                                      color: c.attention,
                                    ),
                                  ),
                                ),
                                const SizedBox(width: 6),
                              ],
                              Container(
                                padding: const EdgeInsets.symmetric(
                                  horizontal: 6,
                                  vertical: 1.5,
                                ),
                                decoration: BoxDecoration(
                                  color: q.multiSelect
                                      ? c.accentSoft
                                      : c.bgElevated,
                                  borderRadius: BorderRadius.circular(6),
                                ),
                                child: Text(
                                  q.multiSelect
                                      ? s.questionMultiTag
                                      : s.questionSingleTag,
                                  style: TextStyle(
                                    fontSize: 10.5,
                                    fontWeight: FontWeight.w600,
                                    color: q.multiSelect
                                        ? c.accent
                                        : c.textMuted,
                                  ),
                                ),
                              ),
                            ],
                          ),
                          const SizedBox(height: 6),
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
                            final confirmedChosen =
                                answered && row.answeredLabels.contains(opt.label);
                            final draftChosen =
                                !answered && selectedSet.contains(oi);
                            final isHighlighted = confirmedChosen || draftChosen;
                            final highlightColor =
                                confirmedChosen ? c.success : c.accent;
                            final showInlineCustomInput = draftChosen &&
                                widget.supportsBatch &&
                                _isCustomFallbackOption(q, oi);

                            return Padding(
                              padding: const EdgeInsets.only(bottom: 8),
                              child: Column(
                                crossAxisAlignment: CrossAxisAlignment.stretch,
                                children: [
                                  Material(
                                    color: isHighlighted
                                        ? highlightColor.withValues(alpha: 0.15)
                                        : qEditable
                                            ? c.bgBase
                                            : c.bgBase.withValues(alpha: 0.55),
                                    shape: RoundedRectangleBorder(
                                      borderRadius: BorderRadius.circular(12),
                                      side: BorderSide(
                                        color: isHighlighted
                                            ? highlightColor
                                            : qEditable
                                                ? c.borderStrong
                                                : c.borderSubtle,
                                        width: isHighlighted ? 1.35 : 0.9,
                                      ),
                                    ),
                                    clipBehavior: Clip.antiAlias,
                                    child: InkWell(
                                      onTap: qEditable
                                          ? () => _toggleOption(qi, q, oi)
                                          : null,
                                      child: Padding(
                                        padding: const EdgeInsets.symmetric(
                                          horizontal: 12,
                                          vertical: 11.5,
                                        ),
                                        child: Row(
                                          crossAxisAlignment:
                                              CrossAxisAlignment.center,
                                          children: [
                                            Icon(
                                              q.multiSelect
                                                  ? (isHighlighted
                                                      ? Icons.check_box_rounded
                                                      : Icons
                                                          .check_box_outline_blank_rounded)
                                                  : (isHighlighted
                                                      ? Icons
                                                          .check_circle_rounded
                                                      : Icons
                                                          .radio_button_unchecked_rounded),
                                              size: 20,
                                              color: isHighlighted
                                                  ? highlightColor
                                                  : qEditable
                                                      ? c.textMuted
                                                      : c.borderStrong,
                                            ),
                                            const SizedBox(width: 10),
                                            Expanded(
                                              child: Column(
                                                crossAxisAlignment:
                                                    CrossAxisAlignment.start,
                                                children: [
                                                  Text(
                                                    opt.label,
                                                    style: TextStyle(
                                                      fontSize: 14.5,
                                                      fontWeight: isHighlighted
                                                          ? FontWeight.w700
                                                          : FontWeight.w600,
                                                      color: qEditable ||
                                                              isHighlighted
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
                                          ],
                                        ),
                                      ),
                                    ),
                                  ),
                                  if (showInlineCustomInput) ...[
                                    const SizedBox(height: 6),
                                    TextField(
                                      controller: _controllerFor(qi),
                                      enabled: qEditable,
                                      // 文本必填决定提交按钮能否点：随输入刷新
                                      onChanged: (_) => setState(() {}),
                                      minLines: 1,
                                      maxLines: 3,
                                      textInputAction: TextInputAction.done,
                                      style: TextStyle(
                                        fontSize: 14,
                                        color: c.textPrimary,
                                      ),
                                      decoration: InputDecoration(
                                        isDense: true,
                                        hintText: s.questionCustomPlaceholder,
                                        hintStyle: TextStyle(
                                          fontSize: 13,
                                          color: c.textMuted,
                                        ),
                                        filled: true,
                                        fillColor: c.bgBase,
                                        contentPadding:
                                            const EdgeInsets.symmetric(
                                          horizontal: 12,
                                          vertical: 10,
                                        ),
                                        border: OutlineInputBorder(
                                          borderRadius:
                                              BorderRadius.circular(10),
                                          borderSide: BorderSide(
                                            color: c.borderStrong,
                                          ),
                                        ),
                                        enabledBorder: OutlineInputBorder(
                                          borderRadius:
                                              BorderRadius.circular(10),
                                          borderSide: BorderSide(
                                            color: c.accent.withValues(
                                              alpha: 0.65,
                                            ),
                                          ),
                                        ),
                                        focusedBorder: OutlineInputBorder(
                                          borderRadius:
                                              BorderRadius.circular(10),
                                          borderSide: BorderSide(
                                            color: c.accent,
                                            width: 1.4,
                                          ),
                                        ),
                                      ),
                                    ),
                                  ],
                                ],
                              ),
                            );
                          }),
                          if (!widget.readOnly && qBlockedMulti) ...[
                            Row(
                              children: [
                                Expanded(
                                  child: Text(
                                    interactive && widget.onOpenTerminal != null
                                        ? s.questionMultiSelectTerminalHint
                                        : s.questionMultiSelectHint,
                                    style: TextStyle(
                                      fontSize: 12,
                                      color: c.textMuted,
                                    ),
                                  ),
                                ),
                                if (interactive &&
                                    widget.onOpenTerminal != null) ...[
                                  const SizedBox(width: 8),
                                  TextButton.icon(
                                    style: TextButton.styleFrom(
                                      visualDensity: VisualDensity.compact,
                                      padding: const EdgeInsets.symmetric(
                                        horizontal: 10,
                                        vertical: 4,
                                      ),
                                    ),
                                    onPressed: widget.onOpenTerminal,
                                    icon: const Icon(
                                      Icons.terminal_rounded,
                                      size: 15,
                                    ),
                                    label: Text(
                                      s.openTerminalToAnswer,
                                      style: const TextStyle(fontSize: 12.5),
                                    ),
                                  ),
                                ],
                              ],
                            ),
                          ],
                          if (active && _legacyFallbackBlocked(qi, q, total)) ...[
                            Row(
                              children: [
                                Expanded(
                                  child: Text(
                                    interactive && widget.onOpenTerminal != null
                                        ? s.questionCustomLegacyTerminalHint
                                        : s.questionCustomLegacyHint,
                                    style: TextStyle(
                                      fontSize: 12,
                                      color: c.textMuted,
                                    ),
                                  ),
                                ),
                                if (interactive &&
                                    widget.onOpenTerminal != null) ...[
                                  const SizedBox(width: 8),
                                  TextButton.icon(
                                    style: TextButton.styleFrom(
                                      visualDensity: VisualDensity.compact,
                                      padding: const EdgeInsets.symmetric(
                                        horizontal: 10,
                                        vertical: 4,
                                      ),
                                    ),
                                    onPressed: widget.onOpenTerminal,
                                    icon: const Icon(
                                      Icons.terminal_rounded,
                                      size: 15,
                                    ),
                                    label: Text(
                                      s.openTerminalToAnswer,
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
                if (active && total > 0 && questionId.isNotEmpty) ...[
                  const SizedBox(height: 10),
                  if (hasBlockedMultiSelect)
                    if (interactive && widget.onOpenTerminal != null)
                      SizedBox(
                        width: double.infinity,
                        child: OutlinedButton.icon(
                          onPressed: widget.onOpenTerminal,
                          icon: const Icon(Icons.terminal_rounded, size: 17),
                          label: Text(s.openTerminalToAnswer),
                        ),
                      )
                    else
                      const SizedBox.shrink()
                  else
                    SizedBox(
                      width: double.infinity,
                      height: 44,
                      child: FilledButton(
                        onPressed: (editable && allReady)
                            ? () => _submit(msg, questionId)
                            : null,
                        style: FilledButton.styleFrom(
                          backgroundColor: c.accent,
                          foregroundColor: Colors.white,
                          disabledBackgroundColor:
                              c.bgElevated.withValues(alpha: 0.9),
                          disabledForegroundColor: c.textMuted,
                          shape: RoundedRectangleBorder(
                            borderRadius: BorderRadius.circular(11),
                          ),
                        ),
                        child: widget.sending || waitingConfirm
                            ? Row(
                                mainAxisAlignment: MainAxisAlignment.center,
                                mainAxisSize: MainAxisSize.min,
                                children: [
                                  SizedBox(
                                    width: 15,
                                    height: 15,
                                    child: CircularProgressIndicator(
                                      strokeWidth: 2,
                                      color: c.accent,
                                    ),
                                  ),
                                  const SizedBox(width: 8),
                                  Text(
                                    widget.sending
                                        ? s.questionSubmitting
                                        : s.questionWaitingConfirm,
                                    style: TextStyle(
                                      fontSize: 14,
                                      fontWeight: FontWeight.w600,
                                      color: c.textPrimary,
                                    ),
                                  ),
                                ],
                              )
                            : Text(
                                allReady
                                    ? (total == 1
                                        ? s.questionSubmitSingle
                                        : s.questionSubmitAll(total))
                                    : !allSelected
                                        ? (total == 1
                                            ? s.questionSelectHint
                                            : s.questionRemainingHint(
                                                completedCount,
                                                total,
                                              ))
                                        : customMissing
                                            ? s.questionCustomRequired
                                            : s.questionCustomLegacyBlocked,
                                style: const TextStyle(
                                  fontSize: 14,
                                  fontWeight: FontWeight.w600,
                                ),
                              ),
                      ),
                    ),
                ],
                if (answered) ...[
                  const SizedBox(height: 4),
                  Row(
                    children: [
                      Icon(
                        Icons.check_circle_outline_rounded,
                        size: 15,
                        color: c.success,
                      ),
                      const SizedBox(width: 6),
                      Expanded(
                        child: Text(
                          row.answeredLabels.isNotEmpty
                              ? '${s.questionAnswered}: ${row.answeredLabels.join(', ')}'
                              : s.questionHandled,
                          style: TextStyle(
                            fontSize: 12.5,
                            fontWeight: FontWeight.w500,
                            color: c.success,
                          ),
                        ),
                      ),
                    ],
                  ),
                ] else if (!widget.readOnly && !row.questionActive) ...[
                  const SizedBox(height: 4),
                  Text(
                    s.questionExpired,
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
