import 'package:flutter/foundation.dart';

import '../rust/api/types.dart';

/// 首页（`HomeScreen`）渲染依赖的 [UiState] 切片在 [prev] → [next] 之间是否变化。
///
/// 只看首页真正读到的字段：连接阶段 / 错误、当前桌面、已保存桌面、能力位、项目与 pane、
/// 启动器、发起会话进度与报错。**不看** `mirror` / `historyList` / `historyPreview` /
/// `assist` / `attachmentsByPane`——这些高频切片（终端帧、上传进度、补全结果）单独变化时
/// 首页不必重建，哪怕它此刻被镜像页盖着仍然挂载。
///
/// ⚠️ FRB 生成的 `==` 对 `List` 只比实例同一性，而每次推送都是新解码出来的列表，所以这里
/// 逐元素比较；首页新读到 [UiState] 的字段时要同步加进来，否则那个字段单独变化时首页不刷新。
bool homeSliceChanged(UiState prev, UiState next) {
  if (identical(prev, next)) return false;
  return prev.phase != next.phase ||
      prev.rejectReason != next.rejectReason ||
      prev.lastError != next.lastError ||
      prev.currentDesktopKey != next.currentDesktopKey ||
      prev.currentDesktopId != next.currentDesktopId ||
      prev.currentDesktopName != next.currentDesktopName ||
      prev.currentRelayDisplay != next.currentRelayDisplay ||
      prev.establishedDesktopKey != next.establishedDesktopKey ||
      prev.savedDesktopsRev != next.savedDesktopsRev ||
      prev.desktopOnline != next.desktopOnline ||
      prev.supportsHistory != next.supportsHistory ||
      prev.supportsTerminalView != next.supportsTerminalView ||
      prev.supportsInputAssist != next.supportsInputAssist ||
      prev.supportsAttachments != next.supportsAttachments ||
      prev.supportsQuestionBatch != next.supportsQuestionBatch ||
      prev.supportsAgentSessions != next.supportsAgentSessions ||
      prev.supportsTerminalStream != next.supportsTerminalStream ||
      prev.starting != next.starting ||
      prev.startError != next.startError ||
      !listEquals(prev.savedDesktops, next.savedDesktops) ||
      !listEquals(prev.launchers, next.launchers) ||
      !listEquals(prev.guiDrivers, next.guiDrivers) ||
      !_projectsEqual(prev.projects, next.projects);
}

bool _projectsEqual(List<UiProject> a, List<UiProject> b) {
  if (identical(a, b)) return true;
  if (a.length != b.length) return false;
  for (var i = 0; i < a.length; i++) {
    final x = a[i];
    final y = b[i];
    if (identical(x, y)) continue;
    if (x.projectId != y.projectId ||
        x.name != y.name ||
        x.canStartSession != y.canStartSession ||
        !listEquals(x.groupPath, y.groupPath) ||
        !listEquals(x.panes, y.panes)) {
      return false;
    }
  }
  return true;
}
