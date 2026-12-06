import '../rust/api/types.dart';

/// 对话页活动与引导状态。
enum MirrorActivityKind {
  /// AI 工作中。
  working,

  /// 存在可在对话页直接作答提交的活跃提问卡片。
  answer,

  /// AI 处于待确认/授权状态，但无法映射到可作答的问答卡片，需引导至「终端」回答。
  terminalGuide,
}

/// 当前是否存在一张**能在对话页直接作答提交**的活跃提问卡片。
///
/// 与 PWA `hasAnswerableQuestion` 保持同一口径：从尾部跳过工具组看第一条非工具行，
/// 必须是活跃且未作答的 `question` 行，且具备非空 `questionId`、至少一道题、
/// 每道题均有可选选项；在旧桌面/旧中转降级模式（`supportsQuestionBatch == false`）下，
/// 不得包含无法在卡片内提交的多选题。
bool hasAnswerableQuestion(
  List<UiMirrorRow> rows, {
  required bool supportsQuestionBatch,
}) {
  for (var i = rows.length - 1; i >= 0; i--) {
    final row = rows[i];
    if (row.kind == UiMirrorRowKind.tools) continue;
    if (row.kind != UiMirrorRowKind.question ||
        !row.questionActive ||
        row.questionAnswered) {
      return false;
    }
    final msg = row.message;
    if (msg == null) return false;
    final qid = msg.questionId?.trim() ?? '';
    if (qid.isEmpty) return false;
    if (msg.questions.isEmpty) return false;
    for (final q in msg.questions) {
      if (q.options.isEmpty) return false;
      if (!supportsQuestionBatch && q.multiSelect) return false;
    }
    return true;
  }
  return false;
}

/// 计算对话页的活动与引导状态（与 PWA `resolveMirrorActivity` 同口径）。
///
/// 优先级：未加载/已关闭/离线/错误 → null > 可作答提问卡片 → answer >
/// 待确认或授权 → terminalGuide > AI 工作中 → working > 其余 → null。
MirrorActivityKind? resolveMirrorActivity({
  required bool loaded,
  required bool closed,
  required bool desktopOffline,
  required String? paneStatus,
  required bool needsAttention,
  required bool hasAnswerableQuestion,
}) {
  if (!loaded || closed || desktopOffline || paneStatus == 'error') {
    return null;
  }
  if (hasAnswerableQuestion) return MirrorActivityKind.answer;
  if (needsAttention) return MirrorActivityKind.terminalGuide;
  if (paneStatus == 'ai-working') return MirrorActivityKind.working;
  return null;
}
