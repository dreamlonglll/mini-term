import '../i18n/app_strings.dart';
import '../rust/api/types.dart';

enum AssistTriggerKind { file, skill }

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

  String get cacheKey => '${kind.name}:$start:$query';
}

final _whitespaceRe = RegExp(r'\s');
final _extBadgeRe = RegExp(r'^[A-Za-z0-9]{1,5}$');

/// 解析输入框光标处是否处于 `@文件` 或 `/技能`（含 Codex `$技能`）补全上下文。
/// 触发符必须在文本开头或空白字符之后，避免在邮箱 / URL 中间误弹。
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
  if (head == '/' || head == r'$') {
    return AssistTrigger(
      kind: AssistTriggerKind.skill,
      start: start,
      end: safeCaret,
      query: token.substring(1),
    );
  }
  return null;
}

/// 按前缀 > 名称包含 > 描述包含排序过滤技能候选列表。
List<UiSkillItem> filterSkills(List<UiSkillItem> skills, String query) {
  final q = query.trim().toLowerCase();
  if (q.isEmpty) return skills;
  final scored = <(int, UiSkillItem)>[];
  for (final item in skills) {
    final name = item.name.toLowerCase();
    final desc = item.description.toLowerCase();
    if (name.startsWith(q)) {
      scored.add((0, item));
    } else if (name.contains(q)) {
      scored.add((1, item));
    } else if (desc.contains(q)) {
      scored.add((2, item));
    }
  }
  scored.sort((a, b) {
    final cmp = a.$1.compareTo(b.$1);
    if (cmp != 0) return cmp;
    return a.$2.name.compareTo(b.$2.name);
  });
  return scored.map((e) => e.$2).toList(growable: false);
}

String formatFileInsertion(String path) =>
    _whitespaceRe.hasMatch(path) ? '@"$path" ' : '@$path ';

String formatSkillInsertion(String prefix, String name) {
  final p = prefix.isEmpty ? '/' : prefix;
  return '$p$name ';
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
