import 'dart:convert';

import '../rust/api/types.dart';

sealed class ProjectTreeNode {
  const ProjectTreeNode();
}

class ProjectGroupNode extends ProjectTreeNode {
  ProjectGroupNode({
    required this.key,
    required this.name,
    required this.children,
  });

  final String key;
  final String name;
  final List<ProjectTreeNode> children;

  int get projectCount {
    var total = 0;
    for (final child in children) {
      total += switch (child) {
        ProjectGroupNode g => g.projectCount,
        ProjectLeafNode _ => 1,
      };
    }
    return total;
  }

  int get activePaneCount {
    var total = 0;
    for (final child in children) {
      total += switch (child) {
        ProjectGroupNode g => g.activePaneCount,
        ProjectLeafNode p => p.project.panes.length,
      };
    }
    return total;
  }
}

class ProjectLeafNode extends ProjectTreeNode {
  const ProjectLeafNode(this.project);

  final UiProject project;
}

/// 按关键字过滤项目列表（不区分大小写，匹配项目名或任意祖先分组名），保持原顺序。
List<UiProject> filterProjectsByQuery(List<UiProject> projects, String query) {
  final needle = query.trim().toLowerCase();
  if (needle.isEmpty) return projects;
  return projects.where((project) {
    if (project.name.toLowerCase().contains(needle)) return true;
    for (final segment in project.groupPath) {
      if (segment.toLowerCase().contains(needle)) return true;
    }
    return false;
  }).toList(growable: false);
}

/// 将带 `groupPath` 的扁平项目清单重建成可折叠的分组树（与桌面端及 PWA 严格对齐）。
List<ProjectTreeNode> buildProjectTree(List<UiProject> projects) {
  final roots = <ProjectTreeNode>[];
  final groups = <String, ProjectGroupNode>{};

  for (final project in projects) {
    var siblings = roots;
    final path = <String>[];
    for (final groupName in project.groupPath) {
      path.add(groupName);
      final key = jsonEncode(path);
      var group = groups[key];
      if (group == null) {
        group = ProjectGroupNode(key: key, name: groupName, children: []);
        groups[key] = group;
        siblings.add(group);
      }
      siblings = group.children;
    }
    siblings.add(ProjectLeafNode(project));
  }

  return roots;
}

/// ISO 8601 → 本地时钟 `MM-DD HH:mm:ss`（与桌面端及 PWA 保持同一口径）。
String? formatMessageTime(String raw) {
  if (raw.isEmpty) return null;
  final parsed = DateTime.tryParse(raw);
  if (parsed == null) return null;
  final local = parsed.toLocal();
  String pad(int n) => n.toString().padLeft(2, '0');
  return '${pad(local.month)}-${pad(local.day)} ${pad(local.hour)}:${pad(local.minute)}:${pad(local.second)}';
}

/// 格式化桌面端展示名。
String formatDesktopLabel({
  required String? desktopId,
  required String? desktopName,
  required String defaultLabel,
}) {
  final trimmed = desktopName?.trim() ?? '';
  if (trimmed.isNotEmpty) return trimmed;
  if (desktopId == null || desktopId.isEmpty || desktopId == 'default') {
    return defaultLabel;
  }
  return desktopId.length > 8 ? desktopId.substring(0, 8) : desktopId;
}

/// 格式化工具调用一行摘要。
String formatToolLabel(UiMirrorMessage msg) {
  final name = msg.toolName?.trim() ?? '';
  if (name.isEmpty) return msg.content;
  final target = msg.toolTarget?.trim() ?? '';
  return target.isEmpty ? name : '$name $target';
}
