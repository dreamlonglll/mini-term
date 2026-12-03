import 'package:material_ui/material_ui.dart';

import '../../theme/app_theme.dart';

enum PaneLightKind {
  working,
  idle,
  attention,
  error,
  online,
  offline,
  pending,
}

PaneLightKind paneLightFromState(String status, bool needsAttention) {
  if (status == 'error') return PaneLightKind.error;
  if (needsAttention) return PaneLightKind.attention;
  if (status == 'ai-working') return PaneLightKind.working;
  return PaneLightKind.idle;
}

/// 终端与 AI 会话状态指示灯（working / attention 附带克制的呼吸脉冲动画）。
class StatusDot extends StatefulWidget {
  const StatusDot({
    super.key,
    required this.kind,
    this.size = 9,
  });

  final PaneLightKind kind;
  final double size;

  @override
  State<StatusDot> createState() => _StatusDotState();
}

class _StatusDotState extends State<StatusDot>
    with SingleTickerProviderStateMixin {
  late final AnimationController _controller;

  bool get _animated =>
      widget.kind == PaneLightKind.working ||
      widget.kind == PaneLightKind.attention ||
      widget.kind == PaneLightKind.pending;

  @override
  void initState() {
    super.initState();
    _controller = AnimationController(
      vsync: this,
      duration: const Duration(milliseconds: 1400),
    );
    if (_animated) _controller.repeat(reverse: true);
  }

  @override
  void didUpdateWidget(covariant StatusDot oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (_animated && !_controller.isAnimating) {
      _controller.repeat(reverse: true);
    } else if (!_animated && _controller.isAnimating) {
      _controller.stop();
      _controller.value = 0;
    }
  }

  @override
  void dispose() {
    _controller.dispose();
    super.dispose();
  }

  Color _color(AppColors c) => switch (widget.kind) {
        PaneLightKind.working => c.success,
        PaneLightKind.online => c.success,
        PaneLightKind.idle => c.accent,
        PaneLightKind.attention => c.attention,
        PaneLightKind.error => c.error,
        PaneLightKind.offline => c.textMuted,
        PaneLightKind.pending => c.attention,
      };

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    final color = _color(c);
    final size = widget.size;

    if (!_animated) {
      return Container(
        width: size,
        height: size,
        decoration: BoxDecoration(
          color: color,
          shape: BoxShape.circle,
        ),
      );
    }

    return AnimatedBuilder(
      animation: _controller,
      builder: (context, _) {
        final pulse = _controller.value;
        return SizedBox(
          width: size + 6,
          height: size + 6,
          child: Center(
            child: Stack(
              alignment: Alignment.center,
              children: [
                Container(
                  width: size + 5 * pulse,
                  height: size + 5 * pulse,
                  decoration: BoxDecoration(
                    color: color.withValues(alpha: 0.34 * (1 - pulse * 0.6)),
                    shape: BoxShape.circle,
                  ),
                ),
                Container(
                  width: size,
                  height: size,
                  decoration: BoxDecoration(
                    color: color,
                    shape: BoxShape.circle,
                  ),
                ),
              ],
            ),
          ),
        );
      },
    );
  }
}
