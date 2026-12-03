import 'package:material_ui/material_ui.dart';

import '../../i18n/app_strings.dart';
import '../../rust/api/types.dart';
import '../../theme/app_theme.dart';
import '../../utils/input_assist.dart';

/// 输入框上方的 `@` 文件引用与 `/` 技能补全浮层。
class AssistPopover extends StatelessWidget {
  const AssistPopover({
    super.key,
    required this.trigger,
    required this.paneId,
    required this.assist,
    required this.strings,
    required this.onPickFile,
    required this.onPickSkill,
    required this.onDismiss,
  });

  final AssistTrigger trigger;
  final String paneId;
  final UiAssistState assist;
  final AppStrings strings;
  final ValueChanged<String> onPickFile;
  final void Function(String prefix, UiSkillItem skill) onPickSkill;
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

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    final isFile = trigger.kind == AssistTriggerKind.file;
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
    final matchedSkills = !isFile && skillsState != null
        ? filterSkills(skillsState.skills, trigger.query)
        : const <UiSkillItem>[];

    return Container(
      constraints: const BoxConstraints(maxHeight: 224),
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
                  isFile ? Icons.description_outlined : Icons.bolt_rounded,
                  size: 14.5,
                  color: c.accent,
                ),
                const SizedBox(width: 6),
                Text(
                  isFile
                      ? strings.assistFilesTitle
                      : strings.assistSkillsTitle,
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
                    ? files.isEmpty
                        ? Padding(
                            padding: const EdgeInsets.all(14),
                            child: Text(
                              loading
                                  ? strings.assistLoading
                                  : strings.assistNoFiles,
                              style: TextStyle(
                                fontSize: 13,
                                color: c.textMuted,
                              ),
                            ),
                          )
                        : ListView.separated(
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
                                  padding: const EdgeInsets.symmetric(
                                    horizontal: 14,
                                    vertical: 10,
                                  ),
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
                          )
                    : matchedSkills.isEmpty
                        ? Padding(
                            padding: const EdgeInsets.all(14),
                            child: Text(
                              loading
                                  ? strings.assistLoading
                                  : strings.assistNoSkills,
                              style: TextStyle(
                                fontSize: 13,
                                color: c.textMuted,
                              ),
                            ),
                          )
                        : ListView.separated(
                            shrinkWrap: true,
                            padding: const EdgeInsets.symmetric(vertical: 4),
                            itemCount: matchedSkills.length,
                            separatorBuilder: (_, _) => Divider(
                              height: 1,
                              indent: 12,
                              endIndent: 12,
                              color: c.borderSubtle.withValues(alpha: 0.6),
                            ),
                            itemBuilder: (context, idx) {
                              final skill = matchedSkills[idx];
                              final sourceLabel = skill.source == 'project'
                                  ? strings.assistSourceProject
                                  : skill.source == 'user'
                                      ? strings.assistSourceUser
                                      : skill.source;
                              return InkWell(
                                onTap: () => onPickSkill(prefix, skill),
                                child: Padding(
                                  padding: const EdgeInsets.symmetric(
                                    horizontal: 14,
                                    vertical: 9,
                                  ),
                                  child: Column(
                                    crossAxisAlignment:
                                        CrossAxisAlignment.start,
                                    children: [
                                      Row(
                                        children: [
                                          Text(
                                            '$prefix${skill.name}',
                                            style: TextStyle(
                                              fontFamily: 'monospace',
                                              fontSize: 13.5,
                                              fontWeight: FontWeight.w600,
                                              color: c.accent,
                                            ),
                                          ),
                                          if (sourceLabel.isNotEmpty) ...[
                                            const SizedBox(width: 8),
                                            Container(
                                              padding:
                                                  const EdgeInsets.symmetric(
                                                horizontal: 6,
                                                vertical: 1,
                                              ),
                                              decoration: BoxDecoration(
                                                color: c.bgElevated,
                                                borderRadius:
                                                    BorderRadius.circular(5),
                                              ),
                                              child: Text(
                                                sourceLabel,
                                                style: TextStyle(
                                                  fontSize: 10.5,
                                                  color: c.textMuted,
                                                ),
                                              ),
                                            ),
                                          ],
                                        ],
                                      ),
                                      if (skill.description.isNotEmpty) ...[
                                        const SizedBox(height: 3),
                                        Text(
                                          skill.description,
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
                            },
                          ),
          ),
        ],
      ),
    );
  }
}
