import '../rust/api/types.dart';

/// 把 Rust FRB 出口省略掉的对话行（`rowsUnchanged == true`）接回去。
///
/// Rust 侧（`rust/src/state_elision.rs`）在本次 `mirror.rows` / `historyPreview.rows`
/// 与上一份**成功送达**的同一 pane / 同一条历史会话的行完全相同时，把行清空并置
/// `rowsUnchanged`，避免终端帧、上传进度这类高频推送把上百条长消息反复跨 FFI 解码。
///
/// 合并规则：
/// - 被省略的部分沿用 [prev] 里**同一个 List 实例**（保持对象同一性，渲染层可据
///   `identical()` 跳过重建），合并结果里的 `rowsUnchanged` 还原为 false；
/// - 没被省略的部分原样用 [next] 里的对象；两处都没省略时直接返回 [next] 本身；
/// - 标记为省略、但 [prev] 里没有同一归属的行可沿用（理论上不会发生：Rust 只在 Flutter
///   确实持有那批行时才省略）时按空列表处理，不抛异常。
///
/// ⚠️ 生成的 FRB 类型没有 `copyWith`，下面按字段逐个重建；`UiState` / `UiMirrorState` /
/// `UiHistoryPreviewState` 加字段后（尤其是可空的、不会因漏传而编译报错的字段）要同步这里。
UiState mergeElidedState(UiState? prev, UiState next) {
  final mirror = next.mirror;
  final preview = next.historyPreview;

  final mergedMirror = (mirror != null && mirror.rowsUnchanged)
      ? _mirrorWithRows(mirror, _reusableMirrorRows(prev?.mirror, mirror))
      : mirror;
  final mergedPreview = (preview != null && preview.rowsUnchanged)
      ? _previewWithRows(preview, _reusablePreviewRows(prev?.historyPreview, preview))
      : preview;

  if (identical(mergedMirror, mirror) && identical(mergedPreview, preview)) {
    return next;
  }
  return _stateWith(next, mergedMirror, mergedPreview);
}

List<UiMirrorRow> _reusableMirrorRows(UiMirrorState? prev, UiMirrorState next) {
  if (prev == null || prev.paneId != next.paneId) {
    return const <UiMirrorRow>[];
  }
  return prev.rows;
}

List<UiMirrorRow> _reusablePreviewRows(
  UiHistoryPreviewState? prev,
  UiHistoryPreviewState next,
) {
  if (prev == null ||
      prev.projectId != next.projectId ||
      prev.session.agent != next.session.agent ||
      prev.session.sessionId != next.session.sessionId) {
    return const <UiMirrorRow>[];
  }
  return prev.rows;
}

UiMirrorState _mirrorWithRows(UiMirrorState m, List<UiMirrorRow> rows) {
  return UiMirrorState(
    paneId: m.paneId,
    title: m.title,
    sessionKind: m.sessionKind,
    driver: m.driver,
    rows: rows,
    rowsUnchanged: false,
    hasMore: m.hasMore,
    loaded: m.loaded,
    loadingOlder: m.loadingOlder,
    closed: m.closed,
    hasActiveQuestion: m.hasActiveQuestion,
    hasActiveApproval: m.hasActiveApproval,
    pendingCommandId: m.pendingCommandId,
    answeredProgress: m.answeredProgress,
    receipt: m.receipt,
    viewMode: m.viewMode,
    terminalScreen: m.terminalScreen,
    terminalLoaded: m.terminalLoaded,
  );
}

UiHistoryPreviewState _previewWithRows(
  UiHistoryPreviewState p,
  List<UiMirrorRow> rows,
) {
  return UiHistoryPreviewState(
    projectId: p.projectId,
    projectName: p.projectName,
    session: p.session,
    rows: rows,
    rowsUnchanged: false,
    hasMore: p.hasMore,
    loaded: p.loaded,
    loadingOlder: p.loadingOlder,
    error: p.error,
  );
}

UiState _stateWith(
  UiState s,
  UiMirrorState? mirror,
  UiHistoryPreviewState? historyPreview,
) {
  return UiState(
    phase: s.phase,
    rejectReason: s.rejectReason,
    lastError: s.lastError,
    currentDesktopKey: s.currentDesktopKey,
    currentDesktopId: s.currentDesktopId,
    currentDesktopName: s.currentDesktopName,
    currentRelayDisplay: s.currentRelayDisplay,
    establishedDesktopKey: s.establishedDesktopKey,
    savedDesktops: s.savedDesktops,
    savedDesktopsRev: s.savedDesktopsRev,
    desktopOnline: s.desktopOnline,
    supportsHistory: s.supportsHistory,
    supportsTerminalView: s.supportsTerminalView,
    supportsInputAssist: s.supportsInputAssist,
    supportsAttachments: s.supportsAttachments,
    supportsQuestionBatch: s.supportsQuestionBatch,
    supportsAgentSessions: s.supportsAgentSessions,
    supportsTerminalStream: s.supportsTerminalStream,
    projects: s.projects,
    launchers: s.launchers,
    guiDrivers: s.guiDrivers,
    mirror: mirror,
    starting: s.starting,
    startError: s.startError,
    historyList: s.historyList,
    historyPreview: historyPreview,
    assist: s.assist,
    attachmentsByPane: s.attachmentsByPane,
    alerts: s.alerts,
  );
}
