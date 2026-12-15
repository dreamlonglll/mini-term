import 'dart:math' as math;

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../../theme/app_theme.dart';

/// 输入栏「+」菜单里的一项。[icon] 与 [glyph] 二选一：`@` / `/` 直接画字符，
/// 顺带告诉用户手动键入同一个字符也能呼出补全。
@immutable
class ComposerMenuAction {
  const ComposerMenuAction({
    this.icon,
    this.glyph,
    required this.label,
    required this.enabled,
    required this.onSelected,
    this.dividerAbove = false,
  }) : assert((icon == null) != (glyph == null));

  final IconData? icon;
  final String? glyph;
  final String label;
  final bool enabled;
  final VoidCallback onSelected;
  final bool dividerAbove;
}

/// 输入框左侧的「+」按钮：点开后菜单从按钮处向上弹出，再点 / 点外面 / 返回键收起。
///
/// - 菜单挂在 [OverlayPortal] 里而不是另推一条路由：路由会抢走输入框焦点、把软键盘收掉，
///   输入栏随之跳位，菜单也就脱离了按钮；
/// - 位置在布局阶段按按钮的实时位置算，键盘升降、输入框长高时菜单跟着走；
/// - 点外面只收起菜单、这一下不往下传：底下的对话里有审批 / 作答按钮，不能被误触；
/// - 输入内容一变（[dismissOn]）就收起，不挡着补全浮层。
class ComposerMenuButton extends StatefulWidget {
  const ComposerMenuButton({
    super.key,
    required this.actions,
    required this.openLabel,
    required this.closeLabel,
    this.dismissOn,
  });

  final List<ComposerMenuAction> actions;
  final String openLabel;
  final String closeLabel;
  final Listenable? dismissOn;

  /// 与发送键同高同宽，左右对称。
  static const double size = 42;

  @override
  State<ComposerMenuButton> createState() => _ComposerMenuButtonState();
}

class _ComposerMenuButtonState extends State<ComposerMenuButton>
    with SingleTickerProviderStateMixin {
  static const double _gap = 8;
  static const double _menuWidth = 236;

  final _portal = OverlayPortalController();
  late final AnimationController _motion;
  bool _open = false;

  bool get _enabled => widget.actions.any((a) => a.enabled);

  @override
  void initState() {
    super.initState();
    _motion = AnimationController(vsync: this)
      ..addStatusListener(_onMotionStatus);
    widget.dismissOn?.addListener(_close);
  }

  @override
  void didUpdateWidget(ComposerMenuButton oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.dismissOn != widget.dismissOn) {
      oldWidget.dismissOn?.removeListener(_close);
      widget.dismissOn?.addListener(_close);
    }
    // 断线 / 会话结束让所有项都不可用：按钮已置灰，菜单不能还开着
    if (_open && !_enabled) {
      _open = false;
      _animateOut();
    }
  }

  @override
  void dispose() {
    widget.dismissOn?.removeListener(_close);
    _motion.dispose();
    super.dispose();
  }

  void _onMotionStatus(AnimationStatus status) {
    if (status == AnimationStatus.dismissed && _portal.isShowing) {
      _portal.hide();
    }
  }

  // 用 animateTo / animateBack 而不是 forward / reverse + CurvedAnimation：开到一半又点收起时，
  // 从当前值重新起一段 ease-out，不跳变、也不会变成倒放的 ease-in。
  void _animateIn() => _motion.animateTo(
        1,
        duration: AppMotion.popoverIn,
        curve: AppMotion.easeOut,
      );

  void _animateOut() => _motion.animateBack(
        0,
        duration: AppMotion.popoverOut,
        curve: AppMotion.easeOut,
      );

  void _toggle() {
    HapticFeedback.selectionClick();
    if (_open) {
      _close();
      return;
    }
    setState(() => _open = true);
    _portal.show();
    _animateIn();
  }

  void _close() {
    if (!_open || !mounted) return;
    setState(() => _open = false);
    _animateOut();
  }

  void _select(ComposerMenuAction action) {
    _close();
    action.onSelected();
  }

  /// 减弱动效：去掉位移 / 缩放 / 旋转，只留淡入淡出。
  bool _reduceMotion(BuildContext context) =>
      MediaQuery.disableAnimationsOf(context) ||
      MediaQuery.reduceMotionOf(context);

  @override
  Widget build(BuildContext context) {
    return PopScope(
      canPop: !_open,
      onPopInvokedWithResult: (didPop, _) {
        if (!didPop) _close();
      },
      child: OverlayPortal.overlayChildLayoutBuilder(
        controller: _portal,
        overlayChildBuilder: _buildMenu,
        child: TapRegion(groupId: this, child: _buildButton(context)),
      ),
    );
  }

  Widget _buildButton(BuildContext context) {
    final c = context.appColors;
    final enabled = _enabled;
    final reduce = _reduceMotion(context);
    final label = _open ? widget.closeLabel : widget.openLabel;

    return Semantics(
      button: true,
      enabled: enabled,
      expanded: _open,
      label: label,
      excludeSemantics: true,
      onTap: enabled ? _toggle : null,
      child: Tooltip(
        message: label,
        child: AnimatedBuilder(
          animation: _motion,
          builder: (context, _) {
            final t = _motion.value;
            final turn = reduce ? (_open ? 1.0 : 0.0) : t;
            return Material(
              color: Color.lerp(
                c.bgBase,
                Color.alphaBlend(c.accentSoft, c.bgBase),
                t,
              ),
              shape: RoundedRectangleBorder(
                borderRadius: BorderRadius.circular(12),
                side: BorderSide(
                  color: Color.lerp(c.borderSubtle, c.accent, t)!,
                  width: 0.85,
                ),
              ),
              clipBehavior: Clip.antiAlias,
              child: InkWell(
                onTap: enabled ? _toggle : null,
                child: SizedBox.square(
                  dimension: ComposerMenuButton.size,
                  // 转 45°：同一个「+」变成「×」，不换图标
                  child: Transform.rotate(
                    angle: turn * math.pi / 4,
                    child: Icon(
                      Icons.add_rounded,
                      size: 23,
                      color: enabled
                          ? Color.lerp(c.textSecondary, c.accent, t)
                          : c.textMuted.withValues(alpha: 0.4),
                    ),
                  ),
                ),
              ),
            );
          },
        ),
      ),
    );
  }

  Widget _buildMenu(BuildContext context, OverlayChildLayoutInfo info) {
    final anchor = MatrixUtils.transformRect(
      info.childPaintTransform,
      Offset.zero & info.childSize,
    );
    // 这里的 MediaQuery 在 Scaffold body 之下，顶部安全区已被 AppBar 吃掉，要问 View 本身
    final safeTop = MediaQueryData.fromView(View.of(context)).padding.top;
    final maxHeight = math.max(0.0, anchor.top - _gap - safeTop - 8);
    final maxWidth = math.max(0.0, info.overlaySize.width - anchor.left - 10);
    final reduce = _reduceMotion(context);

    return Stack(
      children: [
        Positioned(
          left: anchor.left,
          bottom: info.overlaySize.height - anchor.top + _gap,
          width: math.min(_menuWidth, maxWidth),
          child: IgnorePointer(
            ignoring: !_open,
            child: TapRegion(
              groupId: this,
              consumeOutsideTaps: _open,
              onTapOutside: (_) => _close(),
              child: FadeTransition(
                opacity: _motion,
                child: AnimatedBuilder(
                  animation: _motion,
                  builder: (context, child) {
                    final rest = reduce ? 0.0 : 1 - _motion.value;
                    return Transform.translate(
                      offset: Offset(0, 8 * rest),
                      child: Transform.scale(
                        scale: 1 - 0.05 * rest,
                        // 缩放原点落在「+」的上沿中点：菜单是从按钮里长出来的
                        alignment: Alignment.bottomLeft,
                        origin: Offset(anchor.width / 2, _gap),
                        child: child,
                      ),
                    );
                  },
                  child: RepaintBoundary(
                    child: ConstrainedBox(
                      constraints: BoxConstraints(maxHeight: maxHeight),
                      child: _MenuPanel(
                        actions: widget.actions,
                        onSelect: _select,
                      ),
                    ),
                  ),
                ),
              ),
            ),
          ),
        ),
      ],
    );
  }
}

class _MenuPanel extends StatelessWidget {
  const _MenuPanel({required this.actions, required this.onSelect});

  final List<ComposerMenuAction> actions;
  final ValueChanged<ComposerMenuAction> onSelect;

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    return DecoratedBox(
      decoration: BoxDecoration(
        borderRadius: BorderRadius.circular(16),
        boxShadow: [
          BoxShadow(
            color: Colors.black.withValues(alpha: 0.24),
            blurRadius: 24,
            offset: const Offset(0, 8),
          ),
        ],
      ),
      child: Material(
        color: c.bgSurface,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(16),
          side: BorderSide(color: c.borderStrong, width: 0.85),
        ),
        clipBehavior: Clip.antiAlias,
        child: SingleChildScrollView(
          padding: const EdgeInsets.symmetric(vertical: 6),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              for (final action in actions) ...[
                if (action.dividerAbove)
                  Padding(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 14,
                      vertical: 5,
                    ),
                    child: Divider(
                      height: 0.8,
                      thickness: 0.8,
                      color: c.borderSubtle,
                    ),
                  ),
                _MenuTile(action: action, onTap: () => onSelect(action)),
              ],
            ],
          ),
        ),
      ),
    );
  }
}

class _MenuTile extends StatelessWidget {
  const _MenuTile({required this.action, required this.onTap});

  final ComposerMenuAction action;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final c = context.appColors;
    final fade = c.textMuted.withValues(alpha: 0.5);
    final leadColor = action.enabled ? c.accent : fade;
    return Semantics(
      button: true,
      enabled: action.enabled,
      child: InkWell(
        onTap: action.enabled ? onTap : null,
        child: ConstrainedBox(
          constraints: const BoxConstraints(minHeight: 46),
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 8),
            child: Row(
              children: [
                SizedBox(
                  width: 22,
                  child: Center(
                    child: action.icon != null
                        ? Icon(action.icon, size: 20, color: leadColor)
                        : ExcludeSemantics(
                            child: Text(
                              action.glyph!,
                              style: TextStyle(
                                fontFamily: 'monospace',
                                fontSize: 17,
                                height: 1.1,
                                fontWeight: FontWeight.w700,
                                color: leadColor,
                              ),
                            ),
                          ),
                  ),
                ),
                const SizedBox(width: 12),
                Expanded(
                  child: Text(
                    action.label,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(
                      fontSize: 15,
                      fontWeight: FontWeight.w500,
                      color: action.enabled ? c.textPrimary : fade,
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
