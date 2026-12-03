import 'package:material_ui/material_ui.dart';
import 'package:flutter/services.dart';

import '../../state/app_controller.dart';
import '../../theme/app_theme.dart';
import '../../utils/project_tree.dart';

/// 发起新 AI 会话底部抽屉（按项目分组树选项目 + 选桌面端具名启动器）。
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

class _StartSessionSheetState extends State<_StartSessionSheet> {
  String? _selectedProjectId;
  String? _selectedLauncherId;
  final Set<String> _collapsedGroups = {};
  bool _submitting = false;

  @override
  void initState() {
    super.initState();
    final st = widget.controller.state;
    final firstSupported =
        st.projects.where((p) => p.canStartSession).firstOrNull;
    _selectedProjectId = firstSupported?.projectId;
    _selectedLauncherId = st.launchers.firstOrNull?.id;
  }

  Future<void> _submit() async {
    final st = widget.controller.state;
    final project = st.projects
        .where((p) => p.projectId == _selectedProjectId && p.canStartSession)
        .firstOrNull;
    final launcherId = _selectedLauncherId;
    if (project == null || launcherId == null || _submitting) return;

    setState(() => _submitting = true);
    HapticFeedback.mediumImpact();
    final ok = await widget.controller.startAiSession(
      projectId: project.projectId,
      projectName: project.name,
      launcherId: launcherId,
    );
    if (!mounted) return;
    if (ok) {
      Navigator.of(context).pop();
    } else {
      setState(() => _submitting = false);
    }
  }

  List<Widget> _buildTreeWidgets(
    List<ProjectTreeNode> nodes,
    int depth,
    AppColors c,
  ) {
    final widgets = <Widget>[];
    for (final node in nodes) {
      switch (node) {
        case ProjectGroupNode g:
          final collapsed = _collapsedGroups.contains(g.key);
          widgets.add(
            InkWell(
              borderRadius: BorderRadius.circular(10),
              onTap: () => setState(() {
                if (collapsed) {
                  _collapsedGroups.remove(g.key);
                } else {
                  _collapsedGroups.add(g.key);
                }
              }),
              child: Padding(
                padding: EdgeInsets.fromLTRB(8 + depth * 14.0, 8, 8, 8),
                child: Row(
                  children: [
                    Icon(
                      collapsed
                          ? Icons.chevron_right_rounded
                          : Icons.keyboard_arrow_down_rounded,
                      size: 18,
                      color: c.textMuted,
                    ),
                    const SizedBox(width: 6),
                    Expanded(
                      child: Text(
                        g.name,
                        style: TextStyle(
                          fontSize: 13,
                          fontWeight: FontWeight.w600,
                          color: c.textSecondary,
                        ),
                      ),
                    ),
                    Text(
                      '${g.projectCount}',
                      style: TextStyle(fontSize: 12, color: c.textMuted),
                    ),
                  ],
                ),
              ),
            ),
          );
          if (!collapsed) {
            widgets.addAll(_buildTreeWidgets(g.children, depth + 1, c));
          }
        case ProjectLeafNode leaf:
          final p = leaf.project;
          final enabled = p.canStartSession;
          final selected = _selectedProjectId == p.projectId;
          widgets.add(
            Padding(
              padding: EdgeInsets.only(left: depth * 14.0, bottom: 6),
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
                          setState(() => _selectedProjectId = p.projectId);
                        }
                      : null,
                  child: Padding(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 12,
                      vertical: 11,
                    ),
                    child: Row(
                      children: [
                        Icon(
                          selected
                              ? Icons.radio_button_checked_rounded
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
                              fontSize: 14.5,
                              fontWeight: FontWeight.w500,
                              color: enabled
                                  ? c.textPrimary
                                  : c.textMuted.withValues(alpha: 0.55),
                            ),
                          ),
                        ),
                        if (p.panes.isNotEmpty)
                          Container(
                            padding: const EdgeInsets.symmetric(
                              horizontal: 7,
                              vertical: 2,
                            ),
                            decoration: BoxDecoration(
                              color: c.bgElevated,
                              borderRadius: BorderRadius.circular(99),
                            ),
                            child: Text(
                              '${p.panes.length}',
                              style: TextStyle(
                                fontSize: 11,
                                color: c.textSecondary,
                              ),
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
    return widgets;
  }

  @override
  Widget build(BuildContext context) {
    final s = widget.controller.strings;
    final c = context.appColors;
    final st = widget.controller.state;
    final tree = buildProjectTree(st.projects);
    final hasSupported = st.projects.any((p) => p.canStartSession);
    final canSubmit = !_submitting &&
        _selectedProjectId != null &&
        _selectedLauncherId != null &&
        hasSupported &&
        st.launchers.isNotEmpty;

    return SafeArea(
      top: false,
      child: ConstrainedBox(
        constraints: BoxConstraints(
          maxHeight: MediaQuery.of(context).size.height * 0.82,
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
                    s.startSessionTitle,
                    style: TextStyle(
                      fontSize: 18,
                      fontWeight: FontWeight.w600,
                      color: c.textPrimary,
                    ),
                  ),
                  const Spacer(),
                  IconButton(
                    onPressed: () => Navigator.of(context).pop(),
                    icon: Icon(Icons.close_rounded, color: c.textSecondary),
                  ),
                ],
              ),
              const SizedBox(height: 8),
              Text(
                s.startPickLauncher,
                style: TextStyle(
                  fontSize: 13,
                  fontWeight: FontWeight.w600,
                  color: c.textSecondary,
                ),
              ),
              const SizedBox(height: 8),
              if (st.launchers.isEmpty)
                Text(
                  s.startNoLaunchers,
                  style: TextStyle(fontSize: 13, color: c.textMuted),
                )
              else
                Wrap(
                  spacing: 8,
                  runSpacing: 8,
                  children: st.launchers.map((launcher) {
                    final selected = launcher.id == _selectedLauncherId;
                    return ChoiceChip(
                      label: Text(launcher.name),
                      selected: selected,
                      onSelected: (_) {
                        HapticFeedback.selectionClick();
                        setState(() => _selectedLauncherId = launcher.id);
                      },
                    );
                  }).toList(growable: false),
                ),
              const SizedBox(height: 16),
              Text(
                s.startPickProject,
                style: TextStyle(
                  fontSize: 13,
                  fontWeight: FontWeight.w600,
                  color: c.textSecondary,
                ),
              ),
              const SizedBox(height: 8),
              if (!hasSupported)
                Padding(
                  padding: const EdgeInsets.symmetric(vertical: 16),
                  child: Text(
                    s.startNoSupportedProjects,
                    style: TextStyle(fontSize: 13, color: c.textMuted),
                  ),
                )
              else
                Flexible(
                  child: ListView(
                    shrinkWrap: true,
                    children: _buildTreeWidgets(tree, 0, c),
                  ),
                ),
              const SizedBox(height: 14),
              FilledButton(
                onPressed: canSubmit ? _submit : null,
                style: FilledButton.styleFrom(
                  minimumSize: const Size.fromHeight(48),
                  shape: RoundedRectangleBorder(
                    borderRadius: BorderRadius.circular(14),
                  ),
                ),
                child: _submitting
                    ? const SizedBox(
                        width: 20,
                        height: 20,
                        child: CircularProgressIndicator(strokeWidth: 2.2),
                      )
                    : Text(
                        s.startAction,
                        style: const TextStyle(
                          fontSize: 15,
                          fontWeight: FontWeight.w600,
                        ),
                      ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}
