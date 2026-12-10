import 'package:material_ui/material_ui.dart';

import '../../i18n/app_strings.dart';
import '../../rust/api/types.dart';
import '../../theme/app_theme.dart';
import '../../utils/input_assist.dart';

/// 输入框上方的 `@` 文件引用、`/` 命令与技能、`$` 技能补全浮层（对标 T3 Code）。
class AssistPopover extends StatelessWidget {
  const AssistPopover({
    super.key,
    required this.trigger,
    required this.paneId,
    required this.assist,
    required this.strings,
    required this.onPickFile,
    required this.onPickSkill,
    this.onPickCommand,
    required this.onDismiss,
  });

  final AssistTrigger trigger;
  final String paneId;
  final UiAssistState assist;
  final AppStrings strings;
  final ValueChanged<String> onPickFile;
  final void Function(String prefix, UiSkillItem skill) onPickSkill;
  final ValueChanged<String>? onPickCommand;
  final VoidCallback onDismiss;

  String _errorText(UiAssistFailReason reason) {
    final code = switch (reason) {
      UiAssistFailReason.desktopOffline => 'desktopOffline',
      UiAssistFailReason.paneNotFound => 'paneNotFound',
      UiAssistFailReason.notSupported => 'notSupported',
      UiAssistFailReason.readFailed => 'readFailed',
      UiAssistFailReason.timeout => 'timeout',
    };
    return strings.assistErrorText(code);
  }

  String _skillSourceLabel(String source) {
    return switch (source) {
      'project' => strings.assistSourceProject,
      'user' => strings.assistSourceUser,
      'system' => strings.assistSourceSystem,
      _ => source,
    };
  }

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    final isFile = trigger.kind == AssistTriggerKind.file;
    final isSlash = trigger.kind == AssistTriggerKind.slash;
    final filesState =
        assist.files?.paneId == paneId ? assist.files : null;
    final skillsState =
        assist.skills?.paneId == paneId ? assist.skills : null;

    final loading = isFile
        ? (filesState == null || filesState.loading)
        : (skillsState == null || skillsState.loading);
    final error = isFile ? filesState?.error : skillsState?.error;
    final files = filesState?.files ?? const <UiProjectFile>[];
    final truncated = isFile && (filesState?.truncated ?? false);
    final prefix = (skillsState != null && skillsState.prefix.isNotEmpty)
        ? skillsState.prefix
        : '/';
    final builtinCommands = <BuiltinSlashCommand>[
      BuiltinSlashCommand(name: 'compact', description: strings.assistCmdCompact),
      BuiltinSlashCommand(name: 'clear', description: strings.assistCmdClear),
      BuiltinSlashCommand(name: 'model', description: strings.assistCmdModel),
    ];
    final slashItems = isSlash
        ? buildSlashAssistItems(
            skills: skillsState?.skills ?? const <UiSkillItem>[],
            builtinCommands: builtinCommands,
            query: trigger.query,
            atMessageStart: trigger.atMessageStart,
          )
        : const <SlashAssistEntry>[];
    final matchedSkills = !isFile && !isSlash && skillsState != null
        ? filterSkills(skillsState.skills, trigger.query)
        : const <UiSkillItem>[];

    final headerTitle = isFile
        ? strings.assistFilesTitle
        : isSlash
            ? strings.assistCommandsTitle
            : strings.assistSkillsTitle;

    return Container(
      constraints: const BoxConstraints(maxHeight: 236),
      decoration: BoxDecoration(
        color: c.bgSurface,
        border: Border(
          top: BorderSide(color: c.borderStrong, width: 0.8),
        ),
        boxShadow: [
          BoxShadow(
            color: Colors.black.withValues(alpha: 0.16),
            blurRadius: 10,
            offset: const Offset(0, -3),
          ),
        ],
      ),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          // 标题条
          Container(
            padding: const EdgeInsets.fromLTRB(12, 6, 6, 6),
            decoration: BoxDecoration(
              color: c.bgElevated.withValues(alpha: 0.65),
              border: Border(
                bottom: BorderSide(color: c.borderSubtle, width: 0.7),
              ),
            ),
            child: Row(
              children: [
                Icon(
                  isFile
                      ? Icons.description_outlined
                      : isSlash
                          ? Icons.terminal_rounded
                          : Icons.bolt_rounded,
                  size: 14.5,
                  color: c.accent,
                ),
                const SizedBox(width: 6),
                Text(
                  headerTitle,
                  style: TextStyle(
                    fontSize: 12,
                    fontWeight: FontWeight.w600,
                    color: c.textSecondary,
                  ),
                ),
                if (truncated) ...[
                  const SizedBox(width: 8),
                  Container(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 6,
                      vertical: 1.5,
                    ),
                    decoration: BoxDecoration(
                      color: c.accentSoft,
                      borderRadius: BorderRadius.circular(99),
                    ),
                    child: Text(
                      strings.assistTruncated,
                      style: TextStyle(
                        fontSize: 10.5,
                        color: c.accent,
                        fontWeight: FontWeight.w600,
                      ),
                    ),
                  ),
                ],
                if (loading) ...[
                  const SizedBox(width: 8),
                  SizedBox(
                    width: 12,
                    height: 12,
                    child: CircularProgressIndicator(
                      strokeWidth: 1.8,
                      color: c.accent,
                    ),
                  ),
                ],
                const Spacer(),
                InkWell(
                  borderRadius: BorderRadius.circular(6),
                  onTap: onDismiss,
                  child: Padding(
                    padding: const EdgeInsets.all(4),
                    child: Icon(
                      Icons.close_rounded,
                      size: 16,
                      color: c.textMuted,
                    ),
                  ),
                ),
              ],
            ),
          ),
          // 候选列表
          Flexible(
            child: error != null
                ? Padding(
                    padding: const EdgeInsets.all(14),
                    child: Text(
                      _errorText(error),
                      style: TextStyle(fontSize: 13, color: c.error),
                    ),
                  )
                : isFile
                    ? _buildFileList(c, files, loading)
                    : isSlash
                        ? _buildSlashList(c, slashItems, prefix, loading)
                        : _buildSkillList(c, matchedSkills, prefix, loading),
          ),
        ],
      ),
    );
  }

  Widget _buildFileList(AppColors c, List<UiProjectFile> files, bool loading) {
    if (files.isEmpty) {
      return Padding(
        padding: const EdgeInsets.all(14),
        child: Text(
          loading ? strings.assistLoading : strings.assistNoFiles,
          style: TextStyle(fontSize: 13, color: c.textMuted),
        ),
      );
    }
    return ListView.separated(
      shrinkWrap: true,
      padding: const EdgeInsets.symmetric(vertical: 4),
      itemCount: files.length,
      separatorBuilder: (_, _) => Divider(
        height: 1,
        indent: 12,
        endIndent: 12,
        color: c.borderSubtle.withValues(alpha: 0.6),
      ),
      itemBuilder: (context, idx) {
        final item = files[idx];
        return InkWell(
          onTap: () => onPickFile(item.path),
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
            child: Row(
              children: [
                Icon(
                  Icons.insert_drive_file_outlined,
                  size: 15,
                  color: c.textMuted,
                ),
                const SizedBox(width: 8),
                Expanded(
                  child: Text(
                    item.path,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(
                      fontFamily: 'monospace',
                      fontSize: 13,
                      color: c.textPrimary,
                    ),
                  ),
                ),
              ],
            ),
          ),
        );
      },
    );
  }

  Widget _buildSlashList(
    AppColors c,
    List<SlashAssistEntry> items,
    String skillPrefix,
    bool loading,
  ) {
    if (items.isEmpty) {
      return Padding(
        padding: const EdgeInsets.all(14),
        child: Text(
          loading ? strings.assistLoading : strings.assistNoCommands,
          style: TextStyle(fontSize: 13, color: c.textMuted),
        ),
      );
    }
    return ListView.separated(
      shrinkWrap: true,
      padding: const EdgeInsets.symmetric(vertical: 4),
      itemCount: items.length,
      separatorBuilder: (_, _) => Divider(
        height: 1,
        indent: 12,
        endIndent: 12,
        color: c.borderSubtle.withValues(alpha: 0.6),
      ),
      itemBuilder: (context, idx) {
        final entry = items[idx];
        if (entry.kind == SlashAssistEntryKind.command) {
          return _buildRow(
            c: c,
            mutedPrefix: '/',
            label: entry.commandName,
            badge: strings.assistSourceCommand,
            description: entry.commandDescription,
            onTap: () {
              final handler = onPickCommand;
              if (handler != null) {
                handler(entry.commandName);
              } else {
                onPickSkill(
                  '/',
                  UiSkillItem(
                    name: entry.commandName,
                    description: entry.commandDescription,
                    source: 'command',
                  ),
                );
              }
            },
          );
        }
        final skill = entry.skill!;
        return _buildRow(
          c: c,
          mutedPrefix: '/skill:',
          label: skill.name,
          badge: _skillSourceLabel(skill.source),
          description: skill.description,
          onTap: () => onPickSkill(skillPrefix, skill),
        );
      },
    );
  }

  Widget _buildSkillList(
    AppColors c,
    List<UiSkillItem> skills,
    String skillPrefix,
    bool loading,
  ) {
    if (skills.isEmpty) {
      return Padding(
        padding: const EdgeInsets.all(14),
        child: Text(
          loading ? strings.assistLoading : strings.assistNoSkills,
          style: TextStyle(fontSize: 13, color: c.textMuted),
        ),
      );
    }
    return ListView.separated(
      shrinkWrap: true,
      padding: const EdgeInsets.symmetric(vertical: 4),
      itemCount: skills.length,
      separatorBuilder: (_, _) => Divider(
        height: 1,
        indent: 12,
        endIndent: 12,
        color: c.borderSubtle.withValues(alpha: 0.6),
      ),
      itemBuilder: (context, idx) {
        final skill = skills[idx];
        return _buildRow(
          c: c,
          mutedPrefix: skillPrefix,
          label: skill.name,
          badge: _skillSourceLabel(skill.source),
          description: skill.description,
          onTap: () => onPickSkill(skillPrefix, skill),
        );
      },
    );
  }

  Widget _buildRow({
    required AppColors c,
    required String mutedPrefix,
    required String label,
    required String badge,
    required String description,
    required VoidCallback onTap,
  }) {
    return InkWell(
      onTap: onTap,
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 9),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Row(
              children: [
                Flexible(
                  child: Text.rich(
                    TextSpan(
                      children: [
                        if (mutedPrefix.isNotEmpty)
                          TextSpan(
                            text: mutedPrefix,
                            style: TextStyle(
                              fontFamily: 'monospace',
                              fontSize: 13.5,
                              fontWeight: FontWeight.w400,
                              color: c.textMuted,
                            ),
                          ),
                        TextSpan(
                          text: label,
                          style: TextStyle(
                            fontFamily: 'monospace',
                            fontSize: 13.5,
                            fontWeight: FontWeight.w600,
                            color: c.accent,
                          ),
                        ),
                      ],
                    ),
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                  ),
                ),
                if (badge.isNotEmpty) ...[
                  const SizedBox(width: 8),
                  Container(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 6,
                      vertical: 1,
                    ),
                    decoration: BoxDecoration(
                      color: c.bgElevated,
                      borderRadius: BorderRadius.circular(5),
                    ),
                    child: Text(
                      badge,
                      style: TextStyle(
                        fontSize: 10.5,
                        color: c.textMuted,
                      ),
                    ),
                  ),
                ],
              ],
            ),
            if (description.isNotEmpty) ...[
              const SizedBox(height: 3),
              Text(
                description,
                maxLines: 2,
                overflow: TextOverflow.ellipsis,
                style: TextStyle(
                  fontSize: 12,
                  color: c.textSecondary,
                  height: 1.35,
                ),
              ),
            ],
          ],
        ),
      ),
    );
  }
}
