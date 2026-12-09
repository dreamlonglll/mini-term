import '../i18n/app_strings.dart';
import '../rust/api/types.dart';

enum AssistTriggerKind { file, slash, skill }

class AssistTrigger {
  const AssistTrigger({
    required this.kind,
    required this.start,
    required this.end,
    required this.query,
  });

  final AssistTriggerKind kind;
  final int start;
  final int end;
  final String query;

  bool get atMessageStart => start == 0;

  String get cacheKey => '${kind.name}:$start:$query';
}

class BuiltinSlashCommand {
  const BuiltinSlashCommand({
    required this.name,
    required this.description,
  });

  final String name;
  final String description;
}

enum SlashAssistEntryKind { command, skill }

class SlashAssistEntry {
  const SlashAssistEntry.command({
    required String name,
    required String description,
  })  : kind = SlashAssistEntryKind.command,
        commandName = name,
        commandDescription = description,
        skill = null;

  const SlashAssistEntry.skill(UiSkillItem this.skill)
      : kind = SlashAssistEntryKind.skill,
        commandName = '',
        commandDescription = '';

  final SlashAssistEntryKind kind;
  final String commandName;
  final String commandDescription;
  final UiSkillItem? skill;
}

final _whitespaceRe = RegExp(r'\s');
final _extBadgeRe = RegExp(r'^[A-Za-z0-9]{1,5}$');
final _pathSepRe = RegExp(r'[/\\]');
final _currencyPrefixRe = RegExp(r'^\p{Sc}', unicode: true);
final _leadingCurrencyRe = RegExp(r'^\p{Sc}+', unicode: true);
final _currencyAmountRe = RegExp(
  r'^\.?[0-9][0-9,._]*(?:[kKmMbBtT]|[eE][0-9]+)?[.,;:!?)]*$',
);
const _identBoundaries = ['-', '_', '/'];
const _defaultBoundaries = [' ', '-', '_', '/'];

/// 词内第二个 `/` 或 `\` 让整个词成为路径（如 `/src/main.dart`），不触发 `/` 补全。
bool isPathWord(String text, int wordStart, int caret) {
  var wordEnd = caret.clamp(0, text.length);
  while (wordEnd < text.length && !_whitespaceRe.hasMatch(text[wordEnd])) {
    wordEnd += 1;
  }
  final afterHead = (wordStart + 1).clamp(0, wordEnd);
  return _pathSepRe.hasMatch(text.substring(afterHead, wordEnd));
}

/// `$5`、`€9.99`、`$10k`、`($5)` 等金额写法不触发 skill 补全。
bool isCurrencyAmountQuery(String query) =>
    query.isNotEmpty && _currencyAmountRe.hasMatch(query);

/// 解析输入框光标处是否处于 `@文件`、`/命令与技能` 或 `$技能` 补全上下文（对标 T3 Code）。
/// 触发符必须在文本开头或空白字符之后，自动避开邮箱、URL、路径词与货币金额。
AssistTrigger? detectAssistTrigger(String text, int caret) {
  if (caret < 0) return null;
  final safeCaret = caret.clamp(0, text.length);
  var start = safeCaret;
  while (start > 0 && !_whitespaceRe.hasMatch(text[start - 1])) {
    start -= 1;
  }
  if (start >= safeCaret) return null;
  final token = text.substring(start, safeCaret);
  final head = token[0];
  if (head == '@') {
    return AssistTrigger(
      kind: AssistTriggerKind.file,
      start: start,
      end: safeCaret,
      query: token.substring(1),
    );
  }
  if (head == '/') {
    if (isPathWord(text, start, safeCaret)) return null;
    return AssistTrigger(
      kind: AssistTriggerKind.slash,
      start: start,
      end: safeCaret,
      query: token.substring(1),
    );
  }
  final currency = _currencyPrefixRe.firstMatch(token);
  if (currency != null) {
    final query = token.substring(currency.end);
    if (isCurrencyAmountQuery(query)) return null;
    return AssistTrigger(
      kind: AssistTriggerKind.skill,
      start: start,
      end: safeCaret,
      query: query,
    );
  }
  return null;
}

List<UiSkillItem> dedupeSkillsByName(List<UiSkillItem> skills) {
  final seen = <String>{};
  final out = <UiSkillItem>[];
  for (final item in skills) {
    final key = item.name.trim().toLowerCase();
    if (key.isEmpty || !seen.add(key)) continue;
    out.add(item);
  }
  return out;
}

int _lengthPenalty(String value, String query) {
  final diff = value.length - query.length;
  if (diff <= 0) return 0;
  return diff > 64 ? 64 : diff;
}

int? _findBoundaryMatchIndex(
  String value,
  String query,
  List<String> markers,
) {
  int? best;
  for (final marker in markers) {
    final idx = value.indexOf('$marker$query');
    if (idx < 0) continue;
    final matchIdx = idx + marker.length;
    if (best == null || matchIdx < best) {
      best = matchIdx;
    }
  }
  return best;
}

int? _scoreSubsequenceMatch(String value, String query) {
  if (query.isEmpty) return 0;
  var qi = 0;
  var firstIdx = -1;
  var prevIdx = -1;
  var gapPenalty = 0;
  for (var vi = 0; vi < value.length; vi += 1) {
    if (value.codeUnitAt(vi) != query.codeUnitAt(qi)) continue;
    if (firstIdx == -1) firstIdx = vi;
    if (prevIdx != -1) gapPenalty += vi - prevIdx - 1;
    prevIdx = vi;
    qi += 1;
    if (qi == query.length) {
      final spanPenalty = vi - firstIdx + 1 - query.length;
      return firstIdx * 2 +
          gapPenalty * 3 +
          spanPenalty +
          _lengthPenalty(value, query);
    }
  }
  return null;
}

int? _scoreQueryMatch({
  required String value,
  required String query,
  required int exactBase,
  int? prefixBase,
  int? boundaryBase,
  int? includesBase,
  int? fuzzyBase,
  List<String> boundaryMarkers = _defaultBoundaries,
}) {
  if (value.isEmpty || query.isEmpty) return null;
  final penalty = _lengthPenalty(value, query);
  if (value == query) return exactBase;
  if (prefixBase != null && value.startsWith(query)) {
    return prefixBase + penalty;
  }
  if (boundaryBase != null) {
    final bIdx = _findBoundaryMatchIndex(value, query, boundaryMarkers);
    if (bIdx != null) return boundaryBase + bIdx * 2 + penalty;
  }
  if (includesBase != null) {
    final idx = value.indexOf(query);
    if (idx >= 0) return includesBase + idx * 2 + penalty;
  }
  if (fuzzyBase != null) {
    final fuzzy = _scoreSubsequenceMatch(value, query);
    if (fuzzy != null) return fuzzyBase + fuzzy;
  }
  return null;
}

/// 单条 Skill 打分（越低越好；对齐 T3 Code `scoreProviderSkill`）。
int? scoreSkill(UiSkillItem item, String queryLower) {
  final name = item.name.toLowerCase();
  final desc = item.description.toLowerCase();
  final source = item.source.toLowerCase();
  final candidates = <int?>[
    _scoreQueryMatch(
      value: name,
      query: queryLower,
      exactBase: 0,
      prefixBase: 2,
      boundaryBase: 4,
      includesBase: 6,
      fuzzyBase: 100,
      boundaryMarkers: _identBoundaries,
    ),
    _scoreQueryMatch(
      value: desc,
      query: queryLower,
      exactBase: 20,
      prefixBase: 22,
      boundaryBase: 24,
      includesBase: 26,
    ),
    _scoreQueryMatch(
      value: source,
      query: queryLower,
      exactBase: 40,
      prefixBase: 42,
      includesBase: 44,
    ),
  ];
  int? best;
  for (final s in candidates) {
    if (s != null && (best == null || s < best)) {
      best = s;
    }
  }
  return best;
}

/// 按精确 > 前缀 > 词边界 > 名称包含 > 描述 > 模糊子序列排序过滤技能候选列表。
List<UiSkillItem> filterSkills(List<UiSkillItem> skills, String query) {
  final unique = dedupeSkillsByName(skills);
  final q = query.trim().replaceFirst(_leadingCurrencyRe, '').toLowerCase();
  if (q.isEmpty) return unique;
  final scored = <(int, UiSkillItem)>[];
  for (final item in unique) {
    final score = scoreSkill(item, q);
    if (score != null) {
      scored.add((score, item));
    }
  }
  scored.sort((a, b) {
    final cmp = a.$1.compareTo(b.$1);
    if (cmp != 0) return cmp;
    return a.$2.name.compareTo(b.$2.name);
  });
  return scored.map((e) => e.$2).toList(growable: false);
}

/// `/` 菜单构建与打分排序（对齐 T3 Code `composerSlashCommandSearch` + `use-composer-command-menu`）：
/// - 消息开头展示原生斜杠命令（按小写名剔除与可用 skill 重复的项）+ Skills；
/// - 消息中间隐藏仅限行首的命令，保留全部 Skills；
/// - 支持 `/skill`、`/skill:<q>`、`/sk` 专属搜索及词边界/子序列匹配。
List<SlashAssistEntry> buildSlashAssistItems({
  required List<UiSkillItem> skills,
  required List<BuiltinSlashCommand> builtinCommands,
  required String query,
  required bool atMessageStart,
}) {
  final uniqueSkills = dedupeSkillsByName(skills);
  final skillNames = uniqueSkills.map((s) => s.name.trim().toLowerCase()).toSet();

  final entries = <SlashAssistEntry>[];
  if (atMessageStart) {
    for (final cmd in builtinCommands) {
      if (!skillNames.contains(cmd.name.trim().toLowerCase())) {
        entries.add(SlashAssistEntry.command(
          name: cmd.name,
          description: cmd.description,
        ));
      }
    }
  }
  for (final skill in uniqueSkills) {
    entries.add(SlashAssistEntry.skill(skill));
  }

  final q = query.trim().replaceFirst(RegExp(r'^/+'), '').toLowerCase();
  if (q.isEmpty) return entries;

  const fallbackRank = 1 << 30;
  final ranked = <(int, int, String, SlashAssistEntry)>[];
  for (final entry in entries) {
    int? score;
    if (entry.kind == SlashAssistEntryKind.skill) {
      final sk = entry.skill!;
      if (q == 'skill') {
        score = 0;
      } else {
        final sq = q.startsWith('skill:') ? q.substring('skill:'.length) : q;
        if (sq.isEmpty) {
          score = 0;
        } else {
          final hit = scoreSkill(sk, sq);
          score = hit ?? ('skill'.startsWith(q) ? fallbackRank : null);
        }
      }
    } else {
      final s1 = _scoreQueryMatch(
        value: entry.commandName.toLowerCase(),
        query: q,
        exactBase: 0,
        prefixBase: 2,
        boundaryBase: 4,
        includesBase: 6,
        fuzzyBase: 100,
        boundaryMarkers: _identBoundaries,
      );
      final s2 = _scoreQueryMatch(
        value: entry.commandDescription.toLowerCase(),
        query: q,
        exactBase: 20,
        prefixBase: 22,
        boundaryBase: 24,
        includesBase: 26,
      );
      if (s1 != null && s2 != null) {
        score = s1 < s2 ? s1 : s2;
      } else {
        score = s1 ?? s2;
      }
    }

    if (score != null) {
      final group = entry.kind == SlashAssistEntryKind.command ? 0 : 1;
      final name = entry.kind == SlashAssistEntryKind.command
          ? entry.commandName.toLowerCase()
          : entry.skill!.name.toLowerCase();
      ranked.add((score, group, name, entry));
    }
  }

  ranked.sort((a, b) {
    final c1 = a.$1.compareTo(b.$1);
    if (c1 != 0) return c1;
    final c2 = a.$2.compareTo(b.$2);
    if (c2 != 0) return c2;
    return a.$3.compareTo(b.$3);
  });
  return ranked.map((e) => e.$4).toList(growable: false);
}

int extendReplacementEndForTrailingSpace(
  String text,
  int end,
  String inserted,
) {
  final safeEnd = end.clamp(0, text.length);
  if (inserted.endsWith(' ') &&
      safeEnd < text.length &&
      text[safeEnd] == ' ') {
    return safeEnd + 1;
  }
  return safeEnd;
}

String formatFileInsertion(String path) =>
    _whitespaceRe.hasMatch(path) ? '@"$path" ' : '@$path ';

String formatSkillInsertion(String prefix, String name) {
  final p = prefix.isEmpty ? '/' : prefix;
  return '$p$name ';
}

String formatCommandInsertion(String name) => '/$name ';

bool isSkillReloadCommand(String text) {
  final normalized = text.trim().toLowerCase();
  return normalized == '/reload-skills' || normalized == '/reload-plugins';
}

enum AttachmentSendGate { ok, empty, pending, failed }

/// 发送闸门：有失败附件拦阻；有上传/落盘/排队中附件拦阻；空正文且无附件拦阻；
/// 附件全部就绪时允许正文为空直接发送。
AttachmentSendGate attachmentSendGate(
  String text,
  List<UiAttachment> attachments,
) {
  if (attachments.any((a) => a.state == UiAttachmentState.failed)) {
    return AttachmentSendGate.failed;
  }
  if (attachments.any((a) => a.state != UiAttachmentState.ready)) {
    return AttachmentSendGate.pending;
  }
  if (text.trim().isEmpty && attachments.isEmpty) {
    return AttachmentSendGate.empty;
  }
  return AttachmentSendGate.ok;
}

int uploadPercent(UiAttachment a) {
  if (a.state == UiAttachmentState.finalizing ||
      a.state == UiAttachmentState.ready) {
    return 100;
  }
  if (a.size <= 0) return 0;
  return ((a.sentBytes / a.size) * 100).floor().clamp(0, 100);
}

String formatBytes(int size) {
  final n = size < 0 ? 0 : size;
  if (n < 1024) return '$n B';
  const units = ['KB', 'MB', 'GB', 'TB'];
  var value = n / 1024.0;
  var unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024.0;
    unit += 1;
  }
  final text = value < 10
      ? value.toStringAsFixed(1).replaceFirst(RegExp(r'\.0$'), '')
      : value.round().toString();
  return '$text ${units[unit]}';
}

String extensionBadge(String name) {
  final dot = name.lastIndexOf('.');
  if (dot <= 0 || dot == name.length - 1) return 'FILE';
  final ext = name.substring(dot + 1);
  return _extBadgeRe.hasMatch(ext) ? ext.toUpperCase() : 'FILE';
}

/// ISO 8601 → 相对时间（与桌面端与 PWA 同口径）。
String formatRelativeTime(String iso, AppStrings s, {DateTime? now}) {
  if (iso.isEmpty) return '';
  final dt = DateTime.tryParse(iso)?.toLocal();
  if (dt == null) return '';
  final ref = now ?? DateTime.now();
  final diffMin = ref.difference(dt).inMinutes;
  if (diffMin < 1) return s.timeJustNow;
  if (diffMin < 60) return s.timeMinutesAgo(diffMin);
  final hours = diffMin ~/ 60;
  if (hours < 24) return s.timeHoursAgo(hours);
  final days = hours ~/ 24;
  if (days < 7) return s.timeDaysAgo(days);
  if (dt.year == ref.year) {
    return s.timeMonthDay(dt.month, dt.day);
  }
  return '${dt.year}/${dt.month}/${dt.day}';
}

/// 估算 Unicode 码点在终端网格中的列宽（处理中日韩全角与 Emoji 宽字符）。
int charCellWidth(int cp) {
  if ((cp >= 0x1100 && cp <= 0x115f) ||
      (cp >= 0x2e80 && cp <= 0xa4cf) ||
      (cp >= 0xac00 && cp <= 0xd7a3) ||
      (cp >= 0xf900 && cp <= 0xfaff) ||
      (cp >= 0xfe10 && cp <= 0xfe6f) ||
      (cp >= 0xff00 && cp <= 0xff60) ||
      (cp >= 0xffe0 && cp <= 0xffe6) ||
      (cp >= 0x1f300 && cp <= 0x1faff) ||
      (cp >= 0x20000 && cp <= 0x3fffd)) {
    return 2;
  }
  return 1;
}

/// 双向锚定滚动切分结果：
/// - `olderReversed` 挂在 `CustomScrollView.center` 上方（倒序向上生长，零跳动）；
/// - `newer` 从 `center` 起向下正常顺序排列。
class AnchoredRows {
  const AnchoredRows({
    required this.olderReversed,
    required this.newer,
    required this.anchorKey,
  });

  final List<UiMirrorRow> olderReversed;
  final List<UiMirrorRow> newer;
  final int? anchorKey;
}

/// 按锚点 key 将行列表拆为上方历史段（倒序）与下方主段（正序）。
/// 若锚点缺失或已被整体替换（换绑快照），则以当前首行重新立锚。
AnchoredRows splitRowsAroundAnchor(List<UiMirrorRow> rows, int? anchorKey) {
  if (rows.isEmpty) {
    return const AnchoredRows(
      olderReversed: [],
      newer: [],
      anchorKey: null,
    );
  }
  final anchorIdx =
      anchorKey == null ? -1 : rows.indexWhere((r) => r.key == anchorKey);
  if (anchorIdx < 0) {
    return AnchoredRows(
      olderReversed: const [],
      newer: rows,
      anchorKey: rows.first.key,
    );
  }
  return AnchoredRows(
    olderReversed: rows.sublist(0, anchorIdx).reversed.toList(growable: false),
    newer: rows.sublist(anchorIdx),
    anchorKey: anchorKey,
  );
}

/// 判断文件是否属于可安全转 JPEG 压缩的图片类型（对齐 PWA `imageCompress.ts`：
/// 仅处理 JPEG / PNG / WebP，不动 GIF / SVG / HEIC 及非图片文件）。
bool isCompressibleImageFile(String name, String mime) {
  final lowerMime = mime.trim().toLowerCase();
  if (lowerMime == 'image/jpeg' ||
      lowerMime == 'image/jpg' ||
      lowerMime == 'image/png' ||
      lowerMime == 'image/webp') {
    return true;
  }
  if (lowerMime.isNotEmpty && lowerMime != 'application/octet-stream') {
    return false;
  }
  final dot = name.lastIndexOf('.');
  if (dot <= 0 || dot == name.length - 1) return false;
  final ext = name.substring(dot + 1).toLowerCase();
  return ext == 'jpg' || ext == 'jpeg' || ext == 'png' || ext == 'webp';
}

/// 压缩为 JPEG 后同步调整文件名后缀（对齐 PWA `compressedFileName`）。
String compressedJpegName(String name) {
  final trimmed = name.trim();
  if (trimmed.isEmpty) return 'image.jpg';
  final dot = trimmed.lastIndexOf('.');
  if (dot <= 0) return '$trimmed.jpg';
  final ext = trimmed.substring(dot + 1).toLowerCase();
  if (ext == 'jpg' || ext == 'jpeg') return trimmed;
  return '${trimmed.substring(0, dot)}.jpg';
}

/// 将终端画面快照拼接为可复制/选词的纯文本（重排模式合并软换行，网格模式保留原行）。
String terminalScreenToPlainText(
  UiTerminalScreen screen, {
  required bool reflow,
}) {
  final rawLines = <String>[];
  if (reflow) {
    final buf = StringBuffer();
    for (var i = 0; i < screen.lines.length; i++) {
      final line = screen.lines[i];
      if (i > 0 && !line.wrapped) {
        rawLines.add(buf.toString().trimRight());
        buf.clear();
      }
      for (final span in line.spans) {
        buf.write(span.text);
      }
    }
    if (screen.lines.isNotEmpty) {
      rawLines.add(buf.toString().trimRight());
    }
  } else {
    for (final line in screen.lines) {
      final buf = StringBuffer();
      for (final span in line.spans) {
        buf.write(span.text);
      }
      rawLines.add(buf.toString().trimRight());
    }
  }
  while (rawLines.isNotEmpty && rawLines.last.isEmpty) {
    rawLines.removeLast();
  }
  return rawLines.join('\n');
}
