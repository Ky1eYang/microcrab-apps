import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

/// Current mobile app semantic version (kept in sync with pubspec.yaml).
const String kAppVersion = '0.6.29';

/// Spacing scale (dp).
abstract final class McSpacing {
  static const double xxs = 4;
  static const double xs = 8;
  static const double sm = 12;
  static const double md = 16;
  static const double lg = 20;
  static const double xl = 24;
  static const double xxl = 32;
}

/// Corner radius scale (dp).
abstract final class McRadius {
  static const double xs = 6;
  static const double sm = 10;
  static const double md = 16;
  static const double lg = 24;
  static const double pill = 999;
}

/// Monospace font fallback stack for code, tool output, secrets, and URLs.
const List<String> kMonoFontFallback = [
  'Menlo',
  'Roboto Mono',
  'Noto Sans Mono CJK SC',
];

@immutable
class McThemeTokens extends ThemeExtension<McThemeTokens> {
  const McThemeTokens({
    required this.canvas,
    required this.drawer,
    required this.surface,
    required this.surfaceRaised,
    required this.surfacePressed,
    required this.hairline,
    required this.hairlineStrong,
    required this.inkPrimary,
    required this.inkSecondary,
    required this.inkTertiary,
    required this.inkDisabled,
    required this.actionFill,
    required this.onActionFill,
    required this.success,
    required this.warning,
    required this.danger,
    required this.info,
    required this.scrim,
    required this.ctxSystem,
    required this.ctxTools,
    required this.ctxConversation,
    required this.ctxToolResults,
    required this.ctxFraming,
  });

  final Color canvas;
  final Color drawer;
  final Color surface;
  final Color surfaceRaised;
  final Color surfacePressed;
  final Color hairline;
  final Color hairlineStrong;
  final Color inkPrimary;
  final Color inkSecondary;
  final Color inkTertiary;
  final Color inkDisabled;
  final Color actionFill;
  final Color onActionFill;
  final Color success;
  final Color warning;
  final Color danger;
  final Color info;
  final Color scrim;
  final Color ctxSystem;
  final Color ctxTools;
  final Color ctxConversation;
  final Color ctxToolResults;
  final Color ctxFraming;

  /// Legacy aliases preserved for smooth migration.
  Color get border => hairline;
  Color get muted => inkSecondary;
  Color get primary => actionFill;
  Color get surfaceMuted => surface;
  Color get accent => info;

  static const dark = McThemeTokens(
    canvas: Color(0xFF121212),
    drawer: Color(0xFF1A1A1A),
    surface: Color(0xFF1C1C1C),
    surfaceRaised: Color(0xFF222222),
    surfacePressed: Color(0xFF2A2A2A),
    hairline: Color(0x14FFFFFF),
    hairlineStrong: Color(0x24FFFFFF),
    inkPrimary: Color(0xFFECECEC),
    inkSecondary: Color(0xFFA3A3A3),
    inkTertiary: Color(0xFF8A8A8A),
    inkDisabled: Color(0xFF6E6E6E),
    actionFill: Color(0xFFECECEC),
    onActionFill: Color(0xFF121212),
    success: Color(0xFF6FCF97),
    warning: Color(0xFFE6B566),
    danger: Color(0xFFF08A80),
    info: Color(0xFF7FB3FF),
    scrim: Color(0x73000000),
    ctxSystem: Color(0xFF8FA5C4),
    ctxTools: Color(0xFFB3A3C9),
    ctxConversation: Color(0xFF8FB5A6),
    ctxToolResults: Color(0xFFC9B48F),
    ctxFraming: Color(0xFF8A8A8A),
  );

  static const light = McThemeTokens(
    canvas: Color(0xFFFAFAF9),
    drawer: Color(0xFFF3F3F1),
    surface: Color(0xFFF1F1EF),
    surfaceRaised: Color(0xFFFFFFFF),
    surfacePressed: Color(0xFFE9E9E6),
    hairline: Color(0x14000000),
    hairlineStrong: Color(0x24000000),
    inkPrimary: Color(0xFF1C1C1C),
    inkSecondary: Color(0xFF5C5C5C),
    inkTertiary: Color(0xFF767676),
    inkDisabled: Color(0xFFA3A3A3),
    actionFill: Color(0xFF1C1C1C),
    onActionFill: Color(0xFFFFFFFF),
    success: Color(0xFF1F7A4D),
    warning: Color(0xFF9A6700),
    danger: Color(0xFFB42318),
    info: Color(0xFF2F5FD0),
    scrim: Color(0x52000000),
    ctxSystem: Color(0xFF4F6A91),
    ctxTools: Color(0xFF75629A),
    ctxConversation: Color(0xFF4F7D6C),
    ctxToolResults: Color(0xFF94783F),
    ctxFraming: Color(0xFF767676),
  );

  static McThemeTokens of(BuildContext context) =>
      Theme.of(context).extension<McThemeTokens>() ??
      (Theme.of(context).brightness == Brightness.dark ? dark : light);

  bool get isDark => canvas.computeLuminance() < 0.2;

  List<BoxShadow> get floatingShadow => isDark
      ? const []
      : const [
          BoxShadow(
            color: Color(0x0F000000),
            blurRadius: 12,
            offset: Offset(0, 2),
          ),
        ];

  @override
  McThemeTokens copyWith({
    Color? canvas,
    Color? drawer,
    Color? surface,
    Color? surfaceRaised,
    Color? surfacePressed,
    Color? hairline,
    Color? hairlineStrong,
    Color? inkPrimary,
    Color? inkSecondary,
    Color? inkTertiary,
    Color? inkDisabled,
    Color? actionFill,
    Color? onActionFill,
    Color? success,
    Color? warning,
    Color? danger,
    Color? info,
    Color? scrim,
    Color? ctxSystem,
    Color? ctxTools,
    Color? ctxConversation,
    Color? ctxToolResults,
    Color? ctxFraming,
  }) {
    return McThemeTokens(
      canvas: canvas ?? this.canvas,
      drawer: drawer ?? this.drawer,
      surface: surface ?? this.surface,
      surfaceRaised: surfaceRaised ?? this.surfaceRaised,
      surfacePressed: surfacePressed ?? this.surfacePressed,
      hairline: hairline ?? this.hairline,
      hairlineStrong: hairlineStrong ?? this.hairlineStrong,
      inkPrimary: inkPrimary ?? this.inkPrimary,
      inkSecondary: inkSecondary ?? this.inkSecondary,
      inkTertiary: inkTertiary ?? this.inkTertiary,
      inkDisabled: inkDisabled ?? this.inkDisabled,
      actionFill: actionFill ?? this.actionFill,
      onActionFill: onActionFill ?? this.onActionFill,
      success: success ?? this.success,
      warning: warning ?? this.warning,
      danger: danger ?? this.danger,
      info: info ?? this.info,
      scrim: scrim ?? this.scrim,
      ctxSystem: ctxSystem ?? this.ctxSystem,
      ctxTools: ctxTools ?? this.ctxTools,
      ctxConversation: ctxConversation ?? this.ctxConversation,
      ctxToolResults: ctxToolResults ?? this.ctxToolResults,
      ctxFraming: ctxFraming ?? this.ctxFraming,
    );
  }

  @override
  McThemeTokens lerp(ThemeExtension<McThemeTokens>? other, double t) {
    if (other is! McThemeTokens) return this;
    Color c(Color a, Color b) => Color.lerp(a, b, t)!;
    return McThemeTokens(
      canvas: c(canvas, other.canvas),
      drawer: c(drawer, other.drawer),
      surface: c(surface, other.surface),
      surfaceRaised: c(surfaceRaised, other.surfaceRaised),
      surfacePressed: c(surfacePressed, other.surfacePressed),
      hairline: c(hairline, other.hairline),
      hairlineStrong: c(hairlineStrong, other.hairlineStrong),
      inkPrimary: c(inkPrimary, other.inkPrimary),
      inkSecondary: c(inkSecondary, other.inkSecondary),
      inkTertiary: c(inkTertiary, other.inkTertiary),
      inkDisabled: c(inkDisabled, other.inkDisabled),
      actionFill: c(actionFill, other.actionFill),
      onActionFill: c(onActionFill, other.onActionFill),
      success: c(success, other.success),
      warning: c(warning, other.warning),
      danger: c(danger, other.danger),
      info: c(info, other.info),
      scrim: c(scrim, other.scrim),
      ctxSystem: c(ctxSystem, other.ctxSystem),
      ctxTools: c(ctxTools, other.ctxTools),
      ctxConversation: c(ctxConversation, other.ctxConversation),
      ctxToolResults: c(ctxToolResults, other.ctxToolResults),
      ctxFraming: c(ctxFraming, other.ctxFraming),
    );
  }
}

/// Neutral matte-charcoal Dark and warm-paper Light ThemeData factory.
abstract final class McTheme {
  static ThemeData light() => _build(McThemeTokens.light, Brightness.light);
  static ThemeData dark() => _build(McThemeTokens.dark, Brightness.dark);

  static McThemeTokens of(BuildContext context) => McThemeTokens.of(context);

  static ThemeData _build(McThemeTokens t, Brightness brightness) {
    final isDark = brightness == Brightness.dark;
    final scheme = ColorScheme(
      brightness: brightness,
      primary: t.actionFill,
      onPrimary: t.onActionFill,
      secondary: t.inkSecondary,
      onSecondary: t.canvas,
      error: t.danger,
      onError: isDark ? const Color(0xFF121212) : Colors.white,
      surface: t.canvas,
      onSurface: t.inkPrimary,
      surfaceContainerLowest: t.canvas,
      surfaceContainerLow: t.drawer,
      surfaceContainer: t.surface,
      surfaceContainerHigh: t.surfaceRaised,
      surfaceContainerHighest: t.surfacePressed,
      outline: t.hairlineStrong,
      outlineVariant: t.hairline,
    );

    final overlayStyle = isDark
        ? SystemUiOverlayStyle.light.copyWith(
            statusBarColor: Colors.transparent,
            systemNavigationBarColor: t.canvas,
            systemNavigationBarIconBrightness: Brightness.light,
          )
        : SystemUiOverlayStyle.dark.copyWith(
            statusBarColor: Colors.transparent,
            systemNavigationBarColor: t.canvas,
            systemNavigationBarIconBrightness: Brightness.dark,
          );

    return ThemeData(
      useMaterial3: true,
      brightness: brightness,
      colorScheme: scheme,
      scaffoldBackgroundColor: t.canvas,
      dividerColor: t.hairline,
      splashFactory: InkRipple.splashFactory,
      extensions: [t],
      appBarTheme: AppBarTheme(
        backgroundColor: t.canvas,
        foregroundColor: t.inkPrimary,
        surfaceTintColor: Colors.transparent,
        elevation: 0,
        scrolledUnderElevation: 0,
        centerTitle: true,
        systemOverlayStyle: overlayStyle,
        titleTextStyle: TextStyle(
          fontSize: 17,
          height: 22 / 17,
          fontWeight: FontWeight.w600,
          color: t.inkPrimary,
        ),
        iconTheme: IconThemeData(color: t.inkPrimary, size: 22),
      ),
      drawerTheme: DrawerThemeData(
        backgroundColor: t.drawer,
        surfaceTintColor: Colors.transparent,
        elevation: 0,
        scrimColor: t.scrim,
        shape: const RoundedRectangleBorder(),
      ),
      bottomSheetTheme: BottomSheetThemeData(
        backgroundColor: t.surfaceRaised,
        surfaceTintColor: Colors.transparent,
        modalBarrierColor: t.scrim,
        elevation: 0,
        shape: const RoundedRectangleBorder(
          borderRadius: BorderRadius.vertical(top: Radius.circular(McRadius.lg)),
        ),
      ),
      dialogTheme: DialogThemeData(
        backgroundColor: t.surfaceRaised,
        surfaceTintColor: Colors.transparent,
        elevation: 0,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(McRadius.md),
          side: BorderSide(color: t.hairline),
        ),
      ),
      popupMenuTheme: PopupMenuThemeData(
        color: t.surfaceRaised,
        surfaceTintColor: Colors.transparent,
        elevation: isDark ? 0 : 4,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(12),
          side: BorderSide(color: t.hairline),
        ),
        textStyle: TextStyle(fontSize: 14, color: t.inkPrimary),
      ),
      snackBarTheme: SnackBarThemeData(
        behavior: SnackBarBehavior.floating,
        backgroundColor: isDark ? const Color(0xFFECECEC) : const Color(0xFF242424),
        contentTextStyle: TextStyle(
          color: isDark ? const Color(0xFF121212) : const Color(0xFFFFFFFF),
          fontSize: 14,
          fontWeight: FontWeight.w500,
        ),
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(McRadius.pill),
        ),
        elevation: 0,
      ),
      cardTheme: CardThemeData(
        color: t.surfaceRaised,
        surfaceTintColor: Colors.transparent,
        elevation: 0,
        margin: EdgeInsets.zero,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(McRadius.md),
          side: BorderSide(color: t.hairline),
        ),
      ),
      inputDecorationTheme: InputDecorationTheme(
        filled: true,
        fillColor: t.surface,
        isDense: true,
        hintStyle: TextStyle(color: t.inkSecondary),
        labelStyle: TextStyle(color: t.inkSecondary),
        contentPadding: const EdgeInsets.symmetric(horizontal: 14, vertical: 12),
        border: OutlineInputBorder(
          borderRadius: BorderRadius.circular(McRadius.sm),
          borderSide: BorderSide(color: t.hairline),
        ),
        enabledBorder: OutlineInputBorder(
          borderRadius: BorderRadius.circular(McRadius.sm),
          borderSide: BorderSide(color: t.hairline),
        ),
        focusedBorder: OutlineInputBorder(
          borderRadius: BorderRadius.circular(McRadius.sm),
          borderSide: BorderSide(color: t.hairlineStrong),
        ),
      ),
      filledButtonTheme: FilledButtonThemeData(
        style: FilledButton.styleFrom(
          backgroundColor: t.actionFill,
          foregroundColor: t.onActionFill,
          disabledBackgroundColor: t.surfacePressed,
          disabledForegroundColor: t.inkDisabled,
          elevation: 0,
          shape: RoundedRectangleBorder(
            borderRadius: BorderRadius.circular(McRadius.sm),
          ),
          textStyle: const TextStyle(fontSize: 14, fontWeight: FontWeight.w500),
        ),
      ),
      outlinedButtonTheme: OutlinedButtonThemeData(
        style: OutlinedButton.styleFrom(
          foregroundColor: t.inkPrimary,
          side: BorderSide(color: t.hairlineStrong),
          shape: RoundedRectangleBorder(
            borderRadius: BorderRadius.circular(McRadius.sm),
          ),
          textStyle: const TextStyle(fontSize: 14, fontWeight: FontWeight.w500),
        ),
      ),
      textButtonTheme: TextButtonThemeData(
        style: TextButton.styleFrom(
          foregroundColor: t.inkSecondary,
          textStyle: const TextStyle(fontSize: 14, fontWeight: FontWeight.w500),
        ),
      ),
      dividerTheme: DividerThemeData(
        color: t.hairline,
        thickness: 1,
        space: 1,
      ),
    );
  }
}

/// Backward-compatible alias so existing references keep compiling cleanly.
typedef EnterpriseTrustColors = McThemeTokens;

abstract final class EnterpriseTrustTheme {
  static ThemeData light() => McTheme.light();
  static ThemeData dark() => McTheme.dark();
  static McThemeTokens of(BuildContext context) => McThemeTokens.of(context);
}

/// Subtle neutral dot + text status indicator (replaces colored-border badges).
class StatusDot extends StatelessWidget {
  const StatusDot({
    super.key,
    required this.color,
    this.size = 6,
  });

  final Color color;
  final double size;

  @override
  Widget build(BuildContext context) {
    return Container(
      width: size,
      height: size,
      decoration: BoxDecoration(
        color: color,
        shape: BoxShape.circle,
      ),
    );
  }
}
