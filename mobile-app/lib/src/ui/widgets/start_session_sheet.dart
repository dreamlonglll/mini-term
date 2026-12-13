import 'dart:math' as math;

import 'package:material_ui/material_ui.dart';
import 'package:flutter/services.dart';

import '../../i18n/app_strings.dart';
import '../../rust/api/types.dart';
import '../../state/app_controller.dart';
import '../../theme/app_theme.dart';
import '../../utils/project_tree.dart';

/// 发起新 AI 会话底部抽屉：
/// - 顶部采用紧凑固定高度的会话方式切换栏（模式分段 + 单行横向滚动目标胶囊 + 单行说明），
///   不再把 GUI 驱动与终端启动器全部多行平铺，避免挤占下方空间；
/// - 主体大面积留给可折叠项目分组树，项目较多时可按需展开搜索过滤，搜索或矮屏态下顶部自动
///   折叠为单行摘要条，保证项目列表始终占据视觉主体；
/// - 底部固定启动按钮并带入当前选中的目标与项目名，滚动项目列表后也能确认无误再启动。
Future<void> showStartSessionSheet({
  required BuildContext context,
  required AppController controller,
}) {
  return showModalBottomSheet<void>(
    context: context,
    isScrollControlled: true,
    builder: (ctx) => _StartSessionSheet(controller: controller),
  );
}

class _StartSessionSheet extends StatefulWidget {
  const _StartSessionSheet({required this.controller});

  final AppController controller;

  @override
  State<_StartSessionSheet> createState() => _StartSessionSheetState();
}

typedef _ResolvedSelection = ({
  bool isGui,
  String? targetId,
  String? targetName,
  UiProject? project,
});

class _StartSessionSheetState extends State<_StartSessionSheet> {
  static const int _searchThreshold = 5;
  static const double _compactHeightThreshold = 420;

  String? _selectedProjectId;
  bool _selectedIsGui = false;
  String? _selectedGuiId;
  String? _selectedLauncherId;
  final Set<String> _collapsedGroups = {};
  bool _submitting = false;
  bool _searching = false;
  bool _forceExpandParams = false;
  final TextEditingController _searchController = TextEditingController();
  final FocusNode _searchFocusNode = FocusNode();
  final ScrollController _projectScrollController = ScrollController();
  String _query = '';

  @override
  void initState() {
    super.initState();
    final st = widget.controller.state;
    _selectedProjectId =
        st.projects.where((p) => p.canStartSession).firstOrNull?.projectId;
    _selectedGuiId = st.guiDrivers.firstOrNull?.id;
    _selectedLauncherId = st.launchers.firstOrNull?.id;
    _selectedIsGui = st.guiDrivers.isNotEmpty;
  }

  @override
  void dispose() {
    _searchController.dispose();
    _searchFocusNode.dispose();
    _projectScrollController.dispose();
    super.dispose();
  }

  _ResolvedSelection _resolveSelection(UiState st) {
    final hasGui = st.guiDrivers.isNotEmpty;
    final hasTerm = st.launchers.isNotEmpty;

    final bool isGui;
    if (!hasGui) {
      isGui = false;
    } else if (!hasTerm) {
      isGui = true;
    } else {
      isGui = _selectedIsGui;
    }

    String? targetId;
    String? targetName;
    if (isGui && hasGui) {
      final matched =
          st.guiDrivers.where((d) => d.id == _selectedGuiId).firstOrNull ??
              st.guiDrivers.first;
      targetId = matched.id;
      targetName = matched.name;
    } else if (!isGui && hasTerm) {
      final matched =
          st.launchers.where((l) => l.id == _selectedLauncherId).firstOrNull ??
              st.launchers.first;
      targetId = matched.id;
      targetName = matched.name;
    }

    final project = st.projects
            .where((p) => p.projectId == _selectedProjectId && p.canStartSession)
            .firstOrNull ??
        st.projects.where((p) => p.canStartSession).firstOrNull;

    return (
      isGui: isGui,
      targetId: targetId,
      targetName: targetName,
      project: project,
    );
  }

  Future<void> _submit() async {
    final resolved = _resolveSelection(widget.controller.state);
    final project = resolved.project;
    final targetId = resolved.targetId;
    if (project == null || targetId == null || _submitting) return;

    setState(() => _submitting = true);
    HapticFeedback.mediumImpact();
    final ok = resolved.isGui
        ? await widget.controller.startGuiSession(
            projectId: project.projectId,
            projectName: project.name,
            driver: targetId,
          )
        : await widget.controller.startAiSession(
            projectId: project.projectId,
            projectName: project.name,
            launcherId: targetId,
          );
    if (!mounted) return;
    if (ok) {
      Navigator.of(context).pop();
    } else {
      setState(() => _submitting = false);
    }
  }

  void _toggleSearch() {
    HapticFeedback.selectionClick();
    if (_searching) {
      _searchController.clear();
      _searchFocusNode.unfocus();
      setState(() {
        _searching = false;
        _query = '';
        _forceExpandParams = false;
      });
    } else {
      setState(() {
        _searching = true;
        _forceExpandParams = false;
      });
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted && _searching) {
          _searchFocusNode.requestFocus();
        }
      });
    }
  }

  Widget _buildModeSection({
    required BuildContext context,
    required AppColors c,
    required AppStrings s,
    required UiState st,
    required _ResolvedSelection resolved,
    required bool autoCollapseParams,
    required bool paramsCollapsed,
  }) {
    final hasGui = st.guiDrivers.isNotEmpty;
    final hasTerm = st.launchers.isNotEmpty;

    if (!hasGui && !hasTerm) {
      return Container(
        key: const Key('start-session-params-card'),
        padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
        decoration: BoxDecoration(
          color: c.bgBase,
          borderRadius: BorderRadius.circular(12),
          border: Border.all(color: c.borderSubtle, width: 0.85),
        ),
        child: Text(
          s.startNoLaunchers,
          style: TextStyle(fontSize: 13, color: c.textMuted),
        ),
      );
    }

    if (paramsCollapsed) {
      final modeLabel = resolved.isGui ? s.startGuiTab : s.startTerminalTab;
      final modeIcon = resolved.isGui
          ? Icons.chat_bubble_outline_rounded
          : Icons.terminal_rounded;
      return Material(
        key: const Key('start-session-params-collapsed'),
        color: c.bgBase,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(12),
          side: BorderSide(color: c.borderSubtle, width: 0.85),
        ),
        clipBehavior: Clip.antiAlias,
        child: InkWell(
          onTap: () {
            HapticFeedback.selectionClick();
            _searchFocusNode.unfocus();
            setState(() => _forceExpandParams = true);
          },
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 9),
            child: Row(
              children: [
                Icon(modeIcon, size: 15, color: c.accent),
                const SizedBox(width: 7),
                Text(
                  modeLabel,
                  style: TextStyle(
                    fontSize: 12.5,
                    fontWeight: FontWeight.w600,
                    color: c.textSecondary,
                  ),
                ),
                Padding(
                  padding: const EdgeInsets.symmetric(horizontal: 6),
                  child: Text(
                    '·',
                    style: TextStyle(
                      fontSize: 13,
                      fontWeight: FontWeight.w700,
                      color: c.textMuted,
                    ),
                  ),
                ),
                Expanded(
                  child: Text(
                    resolved.targetName ?? '',
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(
                      fontSize: 13,
                      fontWeight: FontWeight.w600,
                      color: c.textPrimary,
                    ),
                  ),
                ),
                const SizedBox(width: 8),
                Text(
                  s.startChangeMode,
                  style: TextStyle(
                    fontSize: 12,
                    fontWeight: FontWeight.w600,
                    color: c.accent,
                  ),
                ),
                const SizedBox(width: 2),
                Icon(
                  Icons.keyboard_arrow_down_rounded,
                  size: 16,
                  color: c.accent,
                ),
              ],
            ),
          ),
        ),
      );
    }

    final hasBothModes = hasGui && hasTerm;
    final activeHint =
        resolved.isGui ? s.startGuiSectionHint : s.startTerminalSectionHint;
    final items = resolved.isGui
        ? st.guiDrivers
            .map((d) => (id: d.id, name: d.name))
            .toList(growable: false)
        : st.launchers
            .map((l) => (id: l.id, name: l.name))
            .toList(growable: false);
    final pillHeight = math.max(
      34.0,
      MediaQuery.textScalerOf(context).scale(13.0) + 18.0,
    );

    return Container(
      key: const Key('start-session-params-card'),
      padding: const EdgeInsets.symmetric(vertical: 8),
      decoration: BoxDecoration(
        color: c.bgBase,
        borderRadius: BorderRadius.circular(14),
        border: Border.all(color: c.borderSubtle, width: 0.85),
      ),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Padding(
            padding: const EdgeInsets.symmetric(horizontal: 10),
            child: hasBothModes
                ? _ModeSegmentBar(
                    isGui: resolved.isGui,
                    guiLabel: s.startGuiTab,
                    terminalLabel: s.startTerminalTab,
                    onChanged: (nextIsGui) {
                      if (nextIsGui == resolved.isGui) return;
                      HapticFeedback.selectionClick();
                      setState(() {
                        _selectedIsGui = nextIsGui;
                        if (nextIsGui) {
                          _selectedGuiId ??= st.guiDrivers.firstOrNull?.id;
                        } else {
                          _selectedLauncherId ??= st.launchers.firstOrNull?.id;
                        }
                      });
                    },
                  )
                : Row(
                    children: [
                      Icon(
                        resolved.isGui
                            ? Icons.chat_bubble_outline_rounded
                            : Icons.terminal_rounded,
                        size: 14,
                        color: resolved.isGui ? c.accent : c.textSecondary,
                      ),
                      const SizedBox(width: 6),
                      Text(
                        resolved.isGui
                            ? s.startGuiSection
                            : s.startTerminalSection,
                        style: TextStyle(
                          fontSize: 12,
                          fontWeight: FontWeight.w600,
                          color: resolved.isGui ? c.accent : c.textSecondary,
                        ),
                      ),
                      const SizedBox(width: 6),
                      Expanded(
                        child: Text(
                          activeHint,
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: TextStyle(fontSize: 11.5, color: c.textMuted),
                        ),
                      ),
                      if (autoCollapseParams)
                        _CollapseParamsButton(
                          color: c.textMuted,
                          onTap: () =>
                              setState(() => _forceExpandParams = false),
                        ),
                    ],
                  ),
          ),
          const SizedBox(height: 8),
          SizedBox(
            key: const Key('start-session-target-strip'),
            height: pillHeight,
            child: ListView.separated(
              key: PageStorageKey<String>(
                'start-session-target-list-${resolved.isGui ? 'gui' : 'term'}',
              ),
              scrollDirection: Axis.horizontal,
              primary: false,
              padding: const EdgeInsets.symmetric(horizontal: 10),
              itemCount: items.length,
              separatorBuilder: (_, _) => const SizedBox(width: 8),
              itemBuilder: (context, index) {
                final item = items[index];
                final selected = item.id == resolved.targetId;
                return _TargetPill(
                  key: Key(
                    'start-target-${resolved.isGui ? 'gui' : 'term'}-${item.id}',
                  ),
                  label: item.name,
                  selected: selected,
                  onTap: () {
                    HapticFeedback.selectionClick();
                    setState(() {
                      _selectedIsGui = resolved.isGui;
                      if (resolved.isGui) {
                        _selectedGuiId = item.id;
                      } else {
                        _selectedLauncherId = item.id;
                      }
                    });
                  },
                );
              },
            ),
          ),
          if (hasBothModes) ...[
            const SizedBox(height: 6),
            Padding(
              padding: const EdgeInsets.symmetric(horizontal: 12),
              child: Row(
                children: [
                  Expanded(
                    child: Text(
                      activeHint,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(
                        fontSize: 11.5,
                        color: c.textMuted,
                        height: 1.25,
                      ),
                    ),
                  ),
                  if (autoCollapseParams) ...[
                    const SizedBox(width: 6),
                    _CollapseParamsButton(
                      color: c.textMuted,
                      onTap: () => setState(() => _forceExpandParams = false),
                    ),
                  ],
                ],
              ),
            ),
          ],
        ],
      ),
    );
  }

  List<Widget> _buildTreeWidgets({
    required List<ProjectTreeNode> nodes,
    required int depth,
    required AppColors c,
    required AppStrings s,
    required String? selectedProjectId,
    required bool forceExpandGroups,
  }) {
    final widgets = <Widget>[];
    for (final node in nodes) {
      switch (node) {
        case ProjectGroupNode g:
          final collapsed =
              !forceExpandGroups && _collapsedGroups.contains(g.key);
          widgets.add(
            InkWell(
              borderRadius: BorderRadius.circular(10),
              onTap: forceExpandGroups
                  ? null
                  : () => setState(() {
                        if (!_collapsedGroups.remove(g.key)) {
                          _collapsedGroups.add(g.key);
                        }
                      }),
              child: Padding(
                padding: EdgeInsets.fromLTRB(6 + depth * 12.0, 6, 8, 6),
                child: Row(
                  children: [
                    Icon(
                      collapsed
                          ? Icons.chevron_right_rounded
                          : Icons.keyboard_arrow_down_rounded,
                      size: 17,
                      color: c.textMuted,
                    ),
                    const SizedBox(width: 5),
                    Expanded(
                      child: Text(
                        g.name,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(
                          fontSize: 12.5,
                          fontWeight: FontWeight.w600,
                          color: c.textSecondary,
                        ),
                      ),
                    ),
                    Text(
                      '${g.projectCount}',
                      style: TextStyle(fontSize: 11.5, color: c.textMuted),
                    ),
                  ],
                ),
              ),
            ),
          );
          if (!collapsed) {
            widgets.addAll(
              _buildTreeWidgets(
                nodes: g.children,
                depth: depth + 1,
                c: c,
                s: s,
                selectedProjectId: selectedProjectId,
                forceExpandGroups: forceExpandGroups,
              ),
            );
          }
        case ProjectLeafNode leaf:
          final p = leaf.project;
          final enabled = p.canStartSession;
          final selected = enabled && selectedProjectId == p.projectId;
          widgets.add(
            Padding(
              padding: EdgeInsets.only(left: depth * 12.0, bottom: 6),
              child: Material(
                color: selected ? c.accentSoft : c.bgBase,
                shape: RoundedRectangleBorder(
                  borderRadius: BorderRadius.circular(12),
                  side: BorderSide(
                    color: selected ? c.accent : c.borderSubtle,
                    width: selected ? 1.2 : 0.85,
                  ),
                ),
                clipBehavior: Clip.antiAlias,
                child: InkWell(
                  onTap: enabled
                      ? () {
                          HapticFeedback.selectionClick();
                          if (_searching) {
                            _searchFocusNode.unfocus();
                          }
                          setState(() => _selectedProjectId = p.projectId);
                        }
                      : null,
                  child: Padding(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 12,
                      vertical: 10,
                    ),
                    child: Row(
                      children: [
                        Icon(
                          selected
                              ? Icons.check_circle_rounded
                              : Icons.folder_outlined,
                          size: 18,
                          color: !enabled
                              ? c.textMuted.withValues(alpha: 0.45)
                              : selected
                                  ? c.accent
                                  : c.textSecondary,
                        ),
                        const SizedBox(width: 10),
                        Expanded(
                          child: Text(
                            p.name,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: TextStyle(
                              fontSize: 14,
                              fontWeight:
                                  selected ? FontWeight.w600 : FontWeight.w500,
                              color: enabled
                                  ? c.textPrimary
                                  : c.textMuted.withValues(alpha: 0.55),
                            ),
                          ),
                        ),
                        if (!enabled) ...[
                          const SizedBox(width: 8),
                          Text(
                            s.startProjectUnsupported,
                            style: TextStyle(
                              fontSize: 11.5,
                              color: c.textMuted.withValues(alpha: 0.75),
                            ),
                          ),
                        ] else if (p.panes.isNotEmpty) ...[
                          const SizedBox(width: 8),
                          Container(
                            padding: const EdgeInsets.symmetric(
                              horizontal: 7,
                              vertical: 2,
                            ),
                            decoration: BoxDecoration(
                              color: selected
                                  ? c.accent.withValues(alpha: 0.18)
                                  : c.bgElevated,
                              borderRadius: BorderRadius.circular(99),
                            ),
                            child: Text(
                              '${p.panes.length}',
                              style: TextStyle(
                                fontSize: 11,
                                fontWeight: FontWeight.w600,
                                color: selected ? c.accent : c.textSecondary,
                              ),
                            ),
                          ),
                        ],
                      ],
                    ),
                  ),
                ),
              ),
            ),
          );
      }
    }
    return widgets;
  }

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: widget.controller.homeListenable,
      builder: (context, _) {
        final s = widget.controller.strings;
        final c = context.appColors;
        final st = widget.controller.state;
        final resolved = _resolveSelection(st);
        final supportedCount =
            st.projects.where((p) => p.canStartSession).length;
        final hasSupported = supportedCount > 0;
        final hasAnyTarget = st.guiDrivers.isNotEmpty || st.launchers.isNotEmpty;
        final canSubmit = !_submitting &&
            resolved.project != null &&
            resolved.targetId != null &&
            hasSupported &&
            hasAnyTarget;

        final filteredProjects = filterProjectsByQuery(st.projects, _query);
        final tree = buildProjectTree(filteredProjects);
        final hasQuery = _query.trim().isNotEmpty;
        final showSearchButton =
            st.projects.length >= _searchThreshold || _searching;

        final media = MediaQuery.of(context);
        final bottomInset = media.viewInsets.bottom;
        final availableHeight = math.max(
          220.0,
          media.size.height - media.padding.top - bottomInset,
        );
        final maxSheetHeight = math.max(
          200.0,
          math.min(availableHeight * 0.88, availableHeight - 52.0),
        );
        final autoCollapseParams =
            _searching || maxSheetHeight < _compactHeightThreshold;
        final paramsCollapsed =
            autoCollapseParams && !_forceExpandParams && hasAnyTarget;

        return AnimatedPadding(
          duration: const Duration(milliseconds: 120),
          curve: Curves.easeOut,
          padding: EdgeInsets.only(bottom: bottomInset),
          child: SafeArea(
            top: false,
            bottom: bottomInset == 0,
            child: ConstrainedBox(
              constraints: BoxConstraints(
                minHeight: _searching ? maxSheetHeight : 0,
                maxHeight: maxSheetHeight,
              ),
              child: Column(
                mainAxisSize: _searching ? MainAxisSize.max : MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  // ── 顶部标题行 ──
                  Padding(
                    padding: const EdgeInsets.fromLTRB(20, 0, 10, 6),
                    child: Row(
                      children: [
                        Expanded(
                          child: Text(
                            s.startSessionTitle,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: TextStyle(
                              fontSize: 17.5,
                              fontWeight: FontWeight.w600,
                              color: c.textPrimary,
                            ),
                          ),
                        ),
                        IconButton(
                          visualDensity: VisualDensity.compact,
                          tooltip: s.close,
                          onPressed: () => Navigator.of(context).pop(),
                          icon: Icon(
                            Icons.close_rounded,
                            size: 21,
                            color: c.textSecondary,
                          ),
                        ),
                      ],
                    ),
                  ),

                  // ── 紧凑会话方式与启动目标选择条（高度受控，不挤占项目列表） ──
                  Padding(
                    padding: const EdgeInsets.symmetric(horizontal: 16),
                    child: _buildModeSection(
                      context: context,
                      c: c,
                      s: s,
                      st: st,
                      resolved: resolved,
                      autoCollapseParams: autoCollapseParams,
                      paramsCollapsed: paramsCollapsed,
                    ),
                  ),

                  const SizedBox(height: 10),

                  // ── 项目区块标题与按需搜索开关 ──
                  Padding(
                    padding: const EdgeInsets.fromLTRB(20, 0, 12, 4),
                    child: Row(
                      children: [
                        Text(
                          s.startPickProject,
                          style: TextStyle(
                            fontSize: 13,
                            fontWeight: FontWeight.w600,
                            color: c.textSecondary,
                          ),
                        ),
                        if (st.projects.isNotEmpty) ...[
                          const SizedBox(width: 6),
                          Container(
                            padding: const EdgeInsets.symmetric(
                              horizontal: 6,
                              vertical: 1,
                            ),
                            decoration: BoxDecoration(
                              color: c.bgElevated,
                              borderRadius: BorderRadius.circular(99),
                            ),
                            child: Text(
                              '$supportedCount',
                              style: TextStyle(
                                fontSize: 11,
                                fontWeight: FontWeight.w600,
                                color: c.textMuted,
                              ),
                            ),
                          ),
                        ],
                        const Spacer(),
                        if (showSearchButton)
                          IconButton(
                            key: const Key('start-session-search-toggle'),
                            visualDensity: VisualDensity.compact,
                            constraints: const BoxConstraints(
                              minWidth: 32,
                              minHeight: 32,
                            ),
                            padding: EdgeInsets.zero,
                            tooltip: s.startSearchProjectsTooltip,
                            onPressed: _toggleSearch,
                            icon: Icon(
                              _searching
                                  ? Icons.search_off_rounded
                                  : Icons.search_rounded,
                              size: 19,
                              color: _searching ? c.accent : c.textSecondary,
                            ),
                          ),
                      ],
                    ),
                  ),

                  if (_searching)
                    Padding(
                      padding: const EdgeInsets.fromLTRB(16, 2, 16, 6),
                      child: TextField(
                        key: const Key('start-session-search-field'),
                        controller: _searchController,
                        focusNode: _searchFocusNode,
                        onTap: () {
                          if (_forceExpandParams) {
                            setState(() => _forceExpandParams = false);
                          }
                        },
                        onChanged: (value) => setState(() {
                          _query = value;
                          _forceExpandParams = false;
                        }),
                        textInputAction: TextInputAction.search,
                        style: TextStyle(fontSize: 13.5, color: c.textPrimary),
                        decoration: InputDecoration(
                          hintText: s.startSearchProjectsHint,
                          hintStyle: TextStyle(
                            fontSize: 13.5,
                            color: c.textMuted,
                          ),
                          isDense: true,
                          prefixIcon: Icon(
                            Icons.search_rounded,
                            size: 18,
                            color: c.textMuted,
                          ),
                          prefixIconConstraints: const BoxConstraints(
                            minWidth: 36,
                            minHeight: 34,
                          ),
                          suffixIcon: _query.isNotEmpty
                              ? IconButton(
                                  visualDensity: VisualDensity.compact,
                                  onPressed: () {
                                    _searchController.clear();
                                    setState(() => _query = '');
                                  },
                                  icon: Icon(
                                    Icons.close_rounded,
                                    size: 16,
                                    color: c.textMuted,
                                  ),
                                )
                              : null,
                          contentPadding: const EdgeInsets.symmetric(
                            horizontal: 10,
                            vertical: 8,
                          ),
                        ),
                      ),
                    ),

                  // ── 项目分组树主体区域 ──
                  if (!hasSupported)
                    Flexible(
                      fit: _searching ? FlexFit.tight : FlexFit.loose,
                      child: Padding(
                        padding: const EdgeInsets.fromLTRB(20, 14, 20, 18),
                        child: Text(
                          s.startNoSupportedProjects,
                          style: TextStyle(fontSize: 13, color: c.textMuted),
                        ),
                      ),
                    )
                  else if (tree.isEmpty)
                    Flexible(
                      fit: _searching ? FlexFit.tight : FlexFit.loose,
                      child: Center(
                        child: Padding(
                          padding: const EdgeInsets.fromLTRB(20, 20, 20, 24),
                          child: Text(
                            s.startNoMatchingProjects,
                            textAlign: TextAlign.center,
                            style: TextStyle(fontSize: 13, color: c.textMuted),
                          ),
                        ),
                      ),
                    )
                  else
                    Flexible(
                      fit: _searching ? FlexFit.tight : FlexFit.loose,
                      child: Scrollbar(
                        controller: _projectScrollController,
                        child: ListView(
                          key: const Key('start-session-project-list'),
                          controller: _projectScrollController,
                          primary: false,
                          shrinkWrap: !_searching,
                          padding: const EdgeInsets.fromLTRB(16, 2, 16, 8),
                          children: _buildTreeWidgets(
                            nodes: tree,
                            depth: 0,
                            c: c,
                            s: s,
                            selectedProjectId: resolved.project?.projectId,
                            forceExpandGroups: hasQuery,
                          ),
                        ),
                      ),
                    ),

                  // ── 底部固定启动按钮 ──
                  Divider(height: 1, thickness: 0.75, color: c.borderSubtle),
                  Padding(
                    padding: EdgeInsets.fromLTRB(
                      16,
                      10,
                      16,
                      bottomInset > 0 ? 10 : 14,
                    ),
                    child: FilledButton(
                      key: const Key('start-session-submit'),
                      onPressed: canSubmit ? _submit : null,
                      style: FilledButton.styleFrom(
                        minimumSize: const Size.fromHeight(50),
                        padding: const EdgeInsets.symmetric(
                          horizontal: 16,
                          vertical: 8,
                        ),
                        shape: RoundedRectangleBorder(
                          borderRadius: BorderRadius.circular(14),
                        ),
                      ),
                      child: _submitting
                          ? const SizedBox(
                              width: 20,
                              height: 20,
                              child: CircularProgressIndicator(
                                strokeWidth: 2.2,
                                color: Colors.white,
                              ),
                            )
                          : (resolved.project != null &&
                                  resolved.targetName != null)
                              ? Column(
                                  mainAxisSize: MainAxisSize.min,
                                  children: [
                                    Text(
                                      s.startActionWithTarget(
                                        resolved.targetName!,
                                      ),
                                      maxLines: 1,
                                      overflow: TextOverflow.ellipsis,
                                      style: const TextStyle(
                                        fontSize: 14.5,
                                        fontWeight: FontWeight.w600,
                                        height: 1.2,
                                      ),
                                    ),
                                    const SizedBox(height: 2),
                                    Text(
                                      '${resolved.project!.name} · ${resolved.isGui ? s.startGuiTab : s.startTerminalTab}',
                                      maxLines: 1,
                                      overflow: TextOverflow.ellipsis,
                                      style: TextStyle(
                                        fontSize: 11.5,
                                        fontWeight: FontWeight.w500,
                                        color: canSubmit
                                            ? Colors.white
                                                .withValues(alpha: 0.82)
                                            : c.textMuted,
                                        height: 1.15,
                                      ),
                                    ),
                                  ],
                                )
                              : Text(
                                  s.startAction,
                                  style: const TextStyle(
                                    fontSize: 15,
                                    fontWeight: FontWeight.w600,
                                  ),
                                ),
                    ),
                  ),
                ],
              ),
            ),
          ),
        );
      },
    );
  }
}

class _ModeSegmentBar extends StatelessWidget {
  const _ModeSegmentBar({
    required this.isGui,
    required this.guiLabel,
    required this.terminalLabel,
    required this.onChanged,
  });

  final bool isGui;
  final String guiLabel;
  final String terminalLabel;
  final ValueChanged<bool> onChanged;

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    return Container(
      padding: const EdgeInsets.all(3),
      decoration: BoxDecoration(
        color: c.bgSurface,
        borderRadius: BorderRadius.circular(10),
        border: Border.all(color: c.borderSubtle, width: 0.85),
      ),
      child: Row(
        children: [
          Expanded(
            child: _ModeSegmentButton(
              key: const Key('start-mode-gui'),
              icon: Icons.chat_bubble_outline_rounded,
              label: guiLabel,
              selected: isGui,
              onTap: () => onChanged(true),
            ),
          ),
          const SizedBox(width: 4),
          Expanded(
            child: _ModeSegmentButton(
              key: const Key('start-mode-terminal'),
              icon: Icons.terminal_rounded,
              label: terminalLabel,
              selected: !isGui,
              onTap: () => onChanged(false),
            ),
          ),
        ],
      ),
    );
  }
}

class _ModeSegmentButton extends StatelessWidget {
  const _ModeSegmentButton({
    super.key,
    required this.icon,
    required this.label,
    required this.selected,
    required this.onTap,
  });

  final IconData icon;
  final String label;
  final bool selected;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    return Semantics(
      button: true,
      selected: selected,
      child: Material(
        color: selected ? c.accentSoft : Colors.transparent,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(8),
          side: BorderSide(
            color: selected
                ? c.accent.withValues(alpha: 0.45)
                : Colors.transparent,
            width: 0.9,
          ),
        ),
        clipBehavior: Clip.antiAlias,
        child: InkWell(
          onTap: onTap,
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 6),
            child: Row(
              mainAxisAlignment: MainAxisAlignment.center,
              children: [
                Icon(
                  icon,
                  size: 14.5,
                  color: selected ? c.accent : c.textSecondary,
                ),
                const SizedBox(width: 5),
                Flexible(
                  child: Text(
                    label,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(
                      fontSize: 12.5,
                      fontWeight: selected ? FontWeight.w700 : FontWeight.w500,
                      color: selected ? c.accent : c.textSecondary,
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
}

class _TargetPill extends StatelessWidget {
  const _TargetPill({
    super.key,
    required this.label,
    required this.selected,
    required this.onTap,
  });

  final String label;
  final bool selected;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    return Semantics(
      button: true,
      selected: selected,
      child: Material(
        color: selected ? c.accentSoft : c.bgSurface,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(10),
          side: BorderSide(
            color: selected ? c.accent : c.borderSubtle,
            width: selected ? 1.2 : 0.85,
          ),
        ),
        clipBehavior: Clip.antiAlias,
        child: InkWell(
          onTap: onTap,
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: 12),
            child: Center(
              child: Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  if (selected) ...[
                    Icon(Icons.check_rounded, size: 14, color: c.accent),
                    const SizedBox(width: 5),
                  ],
                  Text(
                    label,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(
                      fontSize: 13,
                      fontWeight: selected ? FontWeight.w600 : FontWeight.w500,
                      color: selected ? c.accent : c.textPrimary,
                    ),
                  ),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class _CollapseParamsButton extends StatelessWidget {
  const _CollapseParamsButton({
    required this.color,
    required this.onTap,
  });

  final Color color;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    return InkWell(
      borderRadius: BorderRadius.circular(6),
      onTap: onTap,
      child: Padding(
        padding: const EdgeInsets.all(2),
        child: Icon(
          Icons.keyboard_arrow_up_rounded,
          size: 16,
          color: color,
        ),
      ),
    );
  }
}
