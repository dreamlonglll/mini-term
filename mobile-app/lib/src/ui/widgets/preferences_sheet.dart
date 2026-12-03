import 'package:material_ui/material_ui.dart';

import '../../i18n/app_strings.dart';
import '../../state/app_controller.dart';
import '../../theme/app_theme.dart';

Future<void> showPreferencesSheet({
  required BuildContext context,
  required AppController controller,
}) {
  return showModalBottomSheet<void>(
    context: context,
    isScrollControlled: true,
    builder: (ctx) => _PreferencesSheet(controller: controller),
  );
}

class _PreferencesSheet extends StatelessWidget {
  const _PreferencesSheet({required this.controller});

  final AppController controller;

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: controller,
      builder: (context, _) {
        final s = controller.strings;
        final c = context.appColors;
        return SafeArea(
          top: false,
          child: Padding(
            padding: const EdgeInsets.fromLTRB(20, 4, 20, 24),
            child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Row(
                  children: [
                    Text(
                      s.settingsTitle,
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
                const SizedBox(height: 16),
                Text(
                  s.languageLabel,
                  style: TextStyle(
                    fontSize: 13,
                    fontWeight: FontWeight.w500,
                    color: c.textSecondary,
                  ),
                ),
                const SizedBox(height: 8),
                SegmentedButton<AppLang>(
                  showSelectedIcon: false,
                  segments: const [
                    ButtonSegment(value: AppLang.zh, label: Text('中文')),
                    ButtonSegment(value: AppLang.en, label: Text('English')),
                  ],
                  selected: {controller.lang},
                  onSelectionChanged: (set) {
                    if (set.isNotEmpty) controller.setLang(set.first);
                  },
                ),
                const SizedBox(height: 20),
                Text(
                  s.themeLabel,
                  style: TextStyle(
                    fontSize: 13,
                    fontWeight: FontWeight.w500,
                    color: c.textSecondary,
                  ),
                ),
                const SizedBox(height: 8),
                SegmentedButton<ThemeMode>(
                  showSelectedIcon: false,
                  segments: [
                    ButtonSegment(
                      value: ThemeMode.dark,
                      label: Text(s.themeDark),
                    ),
                    ButtonSegment(
                      value: ThemeMode.light,
                      label: Text(s.themeLight),
                    ),
                    ButtonSegment(
                      value: ThemeMode.system,
                      label: Text(s.themeSystem),
                    ),
                  ],
                  selected: {controller.themeMode},
                  onSelectionChanged: (set) {
                    if (set.isNotEmpty) controller.setThemeMode(set.first);
                  },
                ),
              ],
            ),
          ),
        );
      },
    );
  }
}
