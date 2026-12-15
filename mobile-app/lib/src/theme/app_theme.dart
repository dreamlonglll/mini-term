import 'package:material_ui/material_ui.dart';

/// mini-term 原生移动端设计令牌（沿用桌面端暗色终端美学，并完整支持亮色主题）。
@immutable
class AppColors extends ThemeExtension<AppColors> {
  const AppColors({
    required this.bgBase,
    required this.bgSurface,
    required this.bgElevated,
    required this.borderSubtle,
    required this.borderStrong,
    required this.textPrimary,
    required this.textSecondary,
    required this.textMuted,
    required this.accent,
    required this.accentSoft,
    required this.success,
    required this.attention,
    required this.error,
    required this.userBubbleBg,
    required this.userBubbleBorder,
    required this.codeBg,
    required this.termBg,
    required this.termFg,
    required this.termCursorBg,
    required this.termCursorFg,
    required this.ansiColors,
  });

  final Color bgBase;
  final Color bgSurface;
  final Color bgElevated;
  final Color borderSubtle;
  final Color borderStrong;
  final Color textPrimary;
  final Color textSecondary;
  final Color textMuted;
  final Color accent;
  final Color accentSoft;
  final Color success;
  final Color attention;
  final Color error;
  final Color userBubbleBg;
  final Color userBubbleBorder;
  final Color codeBg;
  final Color termBg;
  final Color termFg;
  final Color termCursorBg;
  final Color termCursorFg;
  final List<Color> ansiColors;

  static const dark = AppColors(
    bgBase: Color(0xFF141416),
    bgSurface: Color(0xFF1D1D21),
    bgElevated: Color(0xFF27272D),
    borderSubtle: Color(0xFF2E2E35),
    borderStrong: Color(0xFF42424C),
    textPrimary: Color(0xFFECEAE6),
    textSecondary: Color(0xFFB3B0A8),
    textMuted: Color(0xFF7B7872),
    accent: Color(0xFF4A9EFF),
    accentSoft: Color(0x264A9EFF),
    success: Color(0xFF4CAF78),
    attention: Color(0xFFE5A93B),
    error: Color(0xFFE56060),
    userBubbleBg: Color(0xFF1B2738),
    userBubbleBorder: Color(0xFF2B4364),
    codeBg: Color(0xFF101012),
    termBg: Color(0xFF0E0F12),
    termFg: Color(0xFFE6E4DF),
    termCursorBg: Color(0xFFE6E4DF),
    termCursorFg: Color(0xFF0E0F12),
    ansiColors: [
      Color(0xFF2C2E34), // 0 black
      Color(0xFFE06C75), // 1 red
      Color(0xFF6BCB77), // 2 green
      Color(0xFFE5C07B), // 3 yellow
      Color(0xFF61AFEF), // 4 blue
      Color(0xFFC678DD), // 5 magenta
      Color(0xFF56B6C2), // 6 cyan
      Color(0xFFD7DAE0), // 7 white
      Color(0xFF697080), // 8 bright black
      Color(0xFFF28B93), // 9 bright red
      Color(0xFF8EE297), // 10 bright green
      Color(0xFFF3D496), // 11 bright yellow
      Color(0xFF84C6F8), // 12 bright blue
      Color(0xFFDA9CED), // 13 bright magenta
      Color(0xFF7AD0DB), // 14 bright cyan
      Color(0xFFFFFFFF), // 15 bright white
    ],
  );

  static const light = AppColors(
    bgBase: Color(0xFFF4F5F7),
    bgSurface: Color(0xFFFFFFFF),
    bgElevated: Color(0xFFECEEF2),
    borderSubtle: Color(0xFFE1E4EA),
    borderStrong: Color(0xFFC8CDD7),
    textPrimary: Color(0xFF1A1C20),
    textSecondary: Color(0xFF4F5560),
    textMuted: Color(0xFF7C8390),
    accent: Color(0xFF1E78E8),
    accentSoft: Color(0x1A1E78E8),
    success: Color(0xFF2E8F5B),
    attention: Color(0xFFC88719),
    error: Color(0xFFD14343),
    userBubbleBg: Color(0xFFEAF2FE),
    userBubbleBorder: Color(0xFFC5DCFC),
    codeBg: Color(0xFFF0F2F6),
    termBg: Color(0xFFFAFAFC),
    termFg: Color(0xFF1E222A),
    termCursorBg: Color(0xFF1E78E8),
    termCursorFg: Color(0xFFFFFFFF),
    ansiColors: [
      Color(0xFF24292F), // 0 black
      Color(0xFFC9372C), // 1 red
      Color(0xFF1F7A4C), // 2 green
      Color(0xFFA86F00), // 3 yellow
      Color(0xFF1E6BD6), // 4 blue
      Color(0xFF8947B8), // 5 magenta
      Color(0xFF117B8A), // 6 cyan
      Color(0xFF6E7781), // 7 white
      Color(0xFF57606A), // 8 bright black
      Color(0xFFE34935), // 9 bright red
      Color(0xFF2A9D5F), // 10 bright green
      Color(0xFFC48200), // 11 bright yellow
      Color(0xFF2F81F7), // 12 bright blue
      Color(0xFFA45CDB), // 13 bright magenta
      Color(0xFF1B9AAA), // 14 bright cyan
      Color(0xFF111318), // 15 bright white
    ],
  );

  @override
  AppColors copyWith({
    Color? bgBase,
    Color? bgSurface,
    Color? bgElevated,
    Color? borderSubtle,
    Color? borderStrong,
    Color? textPrimary,
    Color? textSecondary,
    Color? textMuted,
    Color? accent,
    Color? accentSoft,
    Color? success,
    Color? attention,
    Color? error,
    Color? userBubbleBg,
    Color? userBubbleBorder,
    Color? codeBg,
    Color? termBg,
    Color? termFg,
    Color? termCursorBg,
    Color? termCursorFg,
    List<Color>? ansiColors,
  }) {
    return AppColors(
      bgBase: bgBase ?? this.bgBase,
      bgSurface: bgSurface ?? this.bgSurface,
      bgElevated: bgElevated ?? this.bgElevated,
      borderSubtle: borderSubtle ?? this.borderSubtle,
      borderStrong: borderStrong ?? this.borderStrong,
      textPrimary: textPrimary ?? this.textPrimary,
      textSecondary: textSecondary ?? this.textSecondary,
      textMuted: textMuted ?? this.textMuted,
      accent: accent ?? this.accent,
      accentSoft: accentSoft ?? this.accentSoft,
      success: success ?? this.success,
      attention: attention ?? this.attention,
      error: error ?? this.error,
      userBubbleBg: userBubbleBg ?? this.userBubbleBg,
      userBubbleBorder: userBubbleBorder ?? this.userBubbleBorder,
      codeBg: codeBg ?? this.codeBg,
      termBg: termBg ?? this.termBg,
      termFg: termFg ?? this.termFg,
      termCursorBg: termCursorBg ?? this.termCursorBg,
      termCursorFg: termCursorFg ?? this.termCursorFg,
      ansiColors: ansiColors ?? this.ansiColors,
    );
  }

  @override
  AppColors lerp(ThemeExtension<AppColors>? other, double t) {
    if (other is! AppColors) return this;
    final lerpedAnsi = List<Color>.generate(
      ansiColors.length,
      (i) => Color.lerp(
        ansiColors[i],
        i < other.ansiColors.length ? other.ansiColors[i] : ansiColors[i],
        t,
      )!,
      growable: false,
    );
    return AppColors(
      bgBase: Color.lerp(bgBase, other.bgBase, t)!,
      bgSurface: Color.lerp(bgSurface, other.bgSurface, t)!,
      bgElevated: Color.lerp(bgElevated, other.bgElevated, t)!,
      borderSubtle: Color.lerp(borderSubtle, other.borderSubtle, t)!,
      borderStrong: Color.lerp(borderStrong, other.borderStrong, t)!,
      textPrimary: Color.lerp(textPrimary, other.textPrimary, t)!,
      textSecondary: Color.lerp(textSecondary, other.textSecondary, t)!,
      textMuted: Color.lerp(textMuted, other.textMuted, t)!,
      accent: Color.lerp(accent, other.accent, t)!,
      accentSoft: Color.lerp(accentSoft, other.accentSoft, t)!,
      success: Color.lerp(success, other.success, t)!,
      attention: Color.lerp(attention, other.attention, t)!,
      error: Color.lerp(error, other.error, t)!,
      userBubbleBg: Color.lerp(userBubbleBg, other.userBubbleBg, t)!,
      userBubbleBorder: Color.lerp(userBubbleBorder, other.userBubbleBorder, t)!,
      codeBg: Color.lerp(codeBg, other.codeBg, t)!,
      termBg: Color.lerp(termBg, other.termBg, t)!,
      termFg: Color.lerp(termFg, other.termFg, t)!,
      termCursorBg: Color.lerp(termCursorBg, other.termCursorBg, t)!,
      termCursorFg: Color.lerp(termCursorFg, other.termCursorFg, t)!,
      ansiColors: lerpedAnsi,
    );
  }
}

/// 动效令牌：界面动画的曲线与时长统一从这里取。
abstract final class AppMotion {
  /// 强 ease-out：进场与退场都用它（起步快、收尾稳）。
  static const Curve easeOut = Cubic(0.23, 1, 0.32, 1);

  /// 锚在按钮上的弹层：进场略慢、退场更快（退场只是系统收尾，不该让人等）。
  static const Duration popoverIn = Duration(milliseconds: 200);
  static const Duration popoverOut = Duration(milliseconds: 150);
}

extension AppColorsBuildContext on BuildContext {
  AppColors get appColors =>
      Theme.of(this).extension<AppColors>() ?? AppColors.dark;
}

ThemeData buildAppTheme(Brightness brightness) {
  final c = brightness == Brightness.dark ? AppColors.dark : AppColors.light;
  final base = ThemeData(
    useMaterial3: true,
    brightness: brightness,
    colorScheme: ColorScheme(
      brightness: brightness,
      primary: c.accent,
      onPrimary: Colors.white,
      secondary: c.success,
      onSecondary: Colors.white,
      error: c.error,
      onError: Colors.white,
      surface: c.bgSurface,
      onSurface: c.textPrimary,
      outline: c.borderSubtle,
    ),
    scaffoldBackgroundColor: c.bgBase,
    canvasColor: c.bgSurface,
    dividerColor: c.borderSubtle,
    extensions: [c],
  );

  return base.copyWith(
    appBarTheme: AppBarTheme(
      backgroundColor: c.bgSurface,
      foregroundColor: c.textPrimary,
      elevation: 0,
      scrolledUnderElevation: 0,
      surfaceTintColor: Colors.transparent,
      centerTitle: false,
      titleSpacing: 16,
      shape: Border(bottom: BorderSide(color: c.borderSubtle, width: 0.75)),
    ),
    bottomSheetTheme: BottomSheetThemeData(
      backgroundColor: c.bgSurface,
      surfaceTintColor: Colors.transparent,
      showDragHandle: true,
      dragHandleColor: c.borderStrong,
      shape: const RoundedRectangleBorder(
        borderRadius: BorderRadius.vertical(top: Radius.circular(20)),
      ),
    ),
    dialogTheme: DialogThemeData(
      backgroundColor: c.bgSurface,
      surfaceTintColor: Colors.transparent,
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(18),
        side: BorderSide(color: c.borderSubtle),
      ),
    ),
    inputDecorationTheme: InputDecorationTheme(
      filled: true,
      fillColor: c.bgBase,
      hintStyle: TextStyle(color: c.textMuted, fontSize: 15),
      contentPadding: const EdgeInsets.symmetric(horizontal: 14, vertical: 12),
      border: OutlineInputBorder(
        borderRadius: BorderRadius.circular(12),
        borderSide: BorderSide(color: c.borderSubtle),
      ),
      enabledBorder: OutlineInputBorder(
        borderRadius: BorderRadius.circular(12),
        borderSide: BorderSide(color: c.borderSubtle),
      ),
      focusedBorder: OutlineInputBorder(
        borderRadius: BorderRadius.circular(12),
        borderSide: BorderSide(color: c.accent, width: 1.4),
      ),
    ),
    snackBarTheme: SnackBarThemeData(
      backgroundColor: c.bgElevated,
      contentTextStyle: TextStyle(color: c.textPrimary, fontSize: 13.5),
      behavior: SnackBarBehavior.floating,
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(12),
        side: BorderSide(color: c.borderSubtle),
      ),
    ),
  );
}
