import 'package:material_ui/material_ui.dart';

/// Enterprise Trust semantic color tokens for Light and Dark themes.
@immutable
class EnterpriseTrustColors extends ThemeExtension<EnterpriseTrustColors> {
  const EnterpriseTrustColors({
    required this.canvas,
    required this.surface,
    required this.surfaceElevated,
    required this.border,
    required this.inkPrimary,
    required this.inkSecondary,
    required this.accent,
    required this.success,
    required this.warning,
    required this.danger,
  });

  final Color canvas;
  final Color surface;
  final Color surfaceElevated;
  final Color border;
  final Color inkPrimary;
  final Color inkSecondary;
  final Color accent;
  final Color success;
  final Color warning;
  final Color danger;

  static const light = EnterpriseTrustColors(
    canvas: Color(0xFFFFFFFF),
    surface: Color(0xFFF8FAFC),
    surfaceElevated: Color(0xFFFFFFFF),
    border: Color(0xFFE2E8F0),
    inkPrimary: Color(0xFF0F172A),
    inkSecondary: Color(0xFF475569),
    accent: Color(0xFF1D5BD0),
    success: Color(0xFF15803D),
    warning: Color(0xFFB45309),
    danger: Color(0xFFB91C1C),
  );

  static const dark = EnterpriseTrustColors(
    canvas: Color(0xFF0B1220),
    surface: Color(0xFF111A2E),
    surfaceElevated: Color(0xFF16213A),
    border: Color(0xFF233252),
    inkPrimary: Color(0xFFF1F5F9),
    inkSecondary: Color(0xFF94A3B8),
    accent: Color(0xFF7EA9FF),
    success: Color(0xFF4ADE80),
    warning: Color(0xFFFBBF24),
    danger: Color(0xFFF87171),
  );

  @override
  EnterpriseTrustColors copyWith({
    Color? canvas,
    Color? surface,
    Color? surfaceElevated,
    Color? border,
    Color? inkPrimary,
    Color? inkSecondary,
    Color? accent,
    Color? success,
    Color? warning,
    Color? danger,
  }) {
    return EnterpriseTrustColors(
      canvas: canvas ?? this.canvas,
      surface: surface ?? this.surface,
      surfaceElevated: surfaceElevated ?? this.surfaceElevated,
      border: border ?? this.border,
      inkPrimary: inkPrimary ?? this.inkPrimary,
      inkSecondary: inkSecondary ?? this.inkSecondary,
      accent: accent ?? this.accent,
      success: success ?? this.success,
      warning: warning ?? this.warning,
      danger: danger ?? this.danger,
    );
  }

  @override
  EnterpriseTrustColors lerp(ThemeExtension<EnterpriseTrustColors>? other, double t) {
    if (other is! EnterpriseTrustColors) return this;
    return EnterpriseTrustColors(
      canvas: Color.lerp(canvas, other.canvas, t)!,
      surface: Color.lerp(surface, other.surface, t)!,
      surfaceElevated: Color.lerp(surfaceElevated, other.surfaceElevated, t)!,
      border: Color.lerp(border, other.border, t)!,
      inkPrimary: Color.lerp(inkPrimary, other.inkPrimary, t)!,
      inkSecondary: Color.lerp(inkSecondary, other.inkSecondary, t)!,
      accent: Color.lerp(accent, other.accent, t)!,
      success: Color.lerp(success, other.success, t)!,
      warning: Color.lerp(warning, other.warning, t)!,
      danger: Color.lerp(danger, other.danger, t)!,
    );
  }
}

class EnterpriseTrustTheme {
  static ThemeData light() => _build(Brightness.light, EnterpriseTrustColors.light);
  static ThemeData dark() => _build(Brightness.dark, EnterpriseTrustColors.dark);

  static EnterpriseTrustColors of(BuildContext context) {
    return Theme.of(context).extension<EnterpriseTrustColors>() ??
        (Theme.of(context).brightness == Brightness.dark
            ? EnterpriseTrustColors.dark
            : EnterpriseTrustColors.light);
  }

  static ThemeData _build(Brightness brightness, EnterpriseTrustColors tokens) {
    final isDark = brightness == Brightness.dark;
    final colorScheme = ColorScheme(
      brightness: brightness,
      primary: tokens.accent,
      onPrimary: isDark ? const Color(0xFF071326) : Colors.white,
      secondary: tokens.inkSecondary,
      onSecondary: isDark ? const Color(0xFF0B1220) : Colors.white,
      error: tokens.danger,
      onError: isDark ? const Color(0xFF1F0909) : Colors.white,
      errorContainer: isDark ? const Color(0xFF3B1318) : const Color(0xFFFEE2E2),
      onErrorContainer: isDark ? const Color(0xFFFECACA) : const Color(0xFF7F1D1D),
      surface: tokens.surface,
      onSurface: tokens.inkPrimary,
      surfaceContainerHighest: tokens.surfaceElevated,
      outline: tokens.border,
    );

    return ThemeData(
      useMaterial3: true,
      brightness: brightness,
      colorScheme: colorScheme,
      scaffoldBackgroundColor: tokens.canvas,
      dividerColor: tokens.border,
      extensions: [tokens],
      appBarTheme: AppBarTheme(
        backgroundColor: tokens.canvas,
        foregroundColor: tokens.inkPrimary,
        elevation: 0,
        scrolledUnderElevation: 0.5,
        surfaceTintColor: Colors.transparent,
      ),
      cardTheme: CardThemeData(
        color: tokens.surfaceElevated,
        elevation: 0,
        margin: EdgeInsets.zero,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(12),
          side: BorderSide(color: tokens.border),
        ),
      ),
      inputDecorationTheme: InputDecorationTheme(
        filled: true,
        fillColor: tokens.surface,
        contentPadding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
        border: OutlineInputBorder(
          borderRadius: BorderRadius.circular(8),
          borderSide: BorderSide(color: tokens.border),
        ),
        enabledBorder: OutlineInputBorder(
          borderRadius: BorderRadius.circular(8),
          borderSide: BorderSide(color: tokens.border),
        ),
        focusedBorder: OutlineInputBorder(
          borderRadius: BorderRadius.circular(8),
          borderSide: BorderSide(color: tokens.accent, width: 1.5),
        ),
      ),
      filledButtonTheme: FilledButtonThemeData(
        style: FilledButton.styleFrom(
          shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(8)),
          padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 12),
        ),
      ),
      outlinedButtonTheme: OutlinedButtonThemeData(
        style: OutlinedButton.styleFrom(
          shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(8)),
          side: BorderSide(color: tokens.border),
          padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
        ),
      ),
    );
  }
}

/// Restrained outlined state badge matching the Enterprise Trust visual language.
class StatusBadge extends StatelessWidget {
  const StatusBadge({
    super.key,
    required this.label,
    required this.color,
    this.icon,
  });

  final String label;
  final Color color;
  final IconData? icon;

  @override
  Widget build(BuildContext context) {
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 3),
      decoration: BoxDecoration(
        borderRadius: BorderRadius.circular(8),
        border: Border.all(color: color.withValues(alpha: 0.45)),
        color: color.withValues(alpha: 0.08),
      ),
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          if (icon != null) ...[
            Icon(icon, size: 12, color: color),
            const SizedBox(width: 4),
          ],
          Text(
            label,
            style: TextStyle(
              fontSize: 11,
              fontWeight: FontWeight.w600,
              color: color,
            ),
          ),
        ],
      ),
    );
  }
}
