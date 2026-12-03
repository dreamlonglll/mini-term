import 'package:material_ui/material_ui.dart';
import 'package:flutter/services.dart';

import '../../state/app_controller.dart';
import '../../theme/app_theme.dart';

/// 重命名会话原生弹窗（不做乐观更新，等待桌面端结构增量回流生效）。
Future<void> showRenameSessionDialog({
  required BuildContext context,
  required AppController controller,
  required String paneId,
  required String currentTitle,
}) async {
  final textController = TextEditingController(text: currentTitle);
  textController.selection = TextSelection(
    baseOffset: 0,
    extentOffset: currentTitle.length,
  );

  try {
    final result = await showDialog<String>(
      context: context,
      builder: (ctx) {
        final s = controller.strings;
        final c = ctx.appColors;
        return AlertDialog(
          title: Text(
            s.renameTitle,
            style: const TextStyle(fontSize: 17, fontWeight: FontWeight.w600),
          ),
          content: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              TextField(
                controller: textController,
                autofocus: true,
                textInputAction: TextInputAction.done,
                decoration: InputDecoration(
                  hintText: s.renamePlaceholder,
                  suffixIcon: IconButton(
                    icon: const Icon(Icons.close_rounded, size: 18),
                    onPressed: () => textController.clear(),
                  ),
                ),
                onSubmitted: (v) => Navigator.of(ctx).pop(v),
              ),
              const SizedBox(height: 10),
              Text(
                s.renameHint,
                style: TextStyle(fontSize: 12.5, color: c.textMuted, height: 1.4),
              ),
            ],
          ),
          actions: [
            TextButton(
              onPressed: () => Navigator.of(ctx).pop(),
              child: Text(s.cancel),
            ),
            FilledButton(
              onPressed: () => Navigator.of(ctx).pop(textController.text),
              child: Text(s.confirm),
            ),
          ],
        );
      },
    );

    if (result == null) return;
    HapticFeedback.selectionClick();
    final ok = await controller.renamePane(paneId, result);
    if (!ok && context.mounted) {
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(content: Text(controller.strings.renameUnavailable)),
      );
    }
  } finally {
    textController.dispose();
  }
}
