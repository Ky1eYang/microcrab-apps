import 'package:material_ui/material_ui.dart';

import '../../connected/app_controller.dart';
import '../theme.dart';

/// Shared live composer height & toast visibility coordination for VIS-1 & VIS-2.
///
/// Composer reports its rendered height here so floating Toasts (including
/// WorkspaceShell's double-back exit notice) always sit composerHeight + 12dp
/// above the bottom without overlapping composer controls, and VIS-1's centered
/// scroll-to-bottom button temporarily hides while a Toast is visible.
abstract final class McFloatingOverlayRegistry {
  static final ValueNotifier<double> composerHeight = ValueNotifier<double>(0);
  static final ValueNotifier<bool> toastVisible = ValueNotifier<bool>(false);
}

/// Shows an L2 transient floating Toast (VIS-2) with high-contrast inverted
/// styling positioned above the live composer height (composerHeight + 12dp).
void showMcToast(
  BuildContext context,
  String message, {
  bool isError = false,
  double? bottomOffsetOverride,
}) {
  final messenger = ScaffoldMessenger.maybeOf(context);
  if (messenger == null) return;
  final isDark = Theme.of(context).brightness == Brightness.dark;
  final bgColor = isDark ? const Color(0xFFECECEC) : const Color(0xFF242424);
  final fgColor = isDark ? const Color(0xFF121212) : const Color(0xFFFFFFFF);
  final measuredComposer = McFloatingOverlayRegistry.composerHeight.value;
  final bottomMargin = bottomOffsetOverride ??
      (measuredComposer > 0 ? measuredComposer + 12.0 : 16.0);

  messenger.hideCurrentSnackBar();
  McFloatingOverlayRegistry.toastVisible.value = true;
  final controller = messenger.showSnackBar(
    SnackBar(
      key: const Key('mc-floating-toast'),
      content: Text(
        message,
        textAlign: TextAlign.center,
        style: TextStyle(
          color: fgColor,
          fontSize: 14,
          fontWeight: FontWeight.w500,
        ),
      ),
      duration: const Duration(seconds: 3),
      behavior: SnackBarBehavior.floating,
      backgroundColor: bgColor,
      elevation: 0,
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(
          message.contains('\n') || message.length > 42 ? McRadius.md : McRadius.pill,
        ),
      ),
      margin: EdgeInsets.fromLTRB(16, 0, 16, bottomMargin),
      padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 10),
    ),
  );
  controller.closed.whenComplete(() {
    McFloatingOverlayRegistry.toastVisible.value = false;
  });
}

/// L1 inline message/composer error line rendered directly above the composer
/// with one-tap Retry & optional Dismiss.
class ComposerInlineError extends StatelessWidget {
  const ComposerInlineError({
    super.key,
    required this.error,
    this.onRetry,
    this.onDismiss,
  });

  final UiError error;
  final VoidCallback? onRetry;
  final VoidCallback? onDismiss;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    final label = error.count > 1 ? '${error.message} (${error.count}×)' : error.message;
    return Container(
      key: const Key('composer-inline-error'),
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
      decoration: BoxDecoration(
        color: t.surface,
        borderRadius: BorderRadius.circular(McRadius.sm),
        border: Border.all(color: t.danger.withValues(alpha: 0.35)),
      ),
      child: Row(
        children: [
          Icon(Icons.error_outline, size: 16, color: t.danger),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              label,
              maxLines: 2,
              overflow: TextOverflow.ellipsis,
              style: TextStyle(fontSize: 13, color: t.inkPrimary),
            ),
          ),
          if (onRetry != null)
            TextButton(
              onPressed: onRetry,
              style: TextButton.styleFrom(
                foregroundColor: t.inkPrimary,
                padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 4),
                minimumSize: const Size(0, 28),
                tapTargetSize: MaterialTapTargetSize.shrinkWrap,
              ),
              child: const Text('Retry'),
            ),
          if (onDismiss != null)
            IconButton(
              key: const Key('workspace-error-dismiss'),
              icon: Icon(Icons.close, size: 16, color: t.inkSecondary),
              padding: EdgeInsets.zero,
              visualDensity: VisualDensity.compact,
              constraints: const BoxConstraints(minWidth: 28, minHeight: 28),
              onPressed: onDismiss,
            ),
        ],
      ),
    );
  }
}

/// L3 single-line session stream error bar at the top of the message stream.
typedef SessionStreamErrorBar = StreamStatusErrorBar;

class StreamStatusErrorBar extends StatelessWidget {
  const StreamStatusErrorBar({
    super.key,
    required this.message,
    this.onRetry,
    this.onDismiss,
  });

  final String message;
  final VoidCallback? onRetry;
  final VoidCallback? onDismiss;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    return Container(
      key: const Key('controller-error-banner'),
      padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 8),
      decoration: BoxDecoration(
        color: t.surface,
        border: Border(bottom: BorderSide(color: t.hairline)),
      ),
      child: Row(
        children: [
          Icon(Icons.info_outline, size: 16, color: t.danger),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              message,
              maxLines: 2,
              overflow: TextOverflow.ellipsis,
              style: TextStyle(fontSize: 13, color: t.inkPrimary),
            ),
          ),
          if (onRetry != null)
            TextButton(
              onPressed: onRetry,
              style: TextButton.styleFrom(
                foregroundColor: t.inkPrimary,
                padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 4),
                minimumSize: const Size(0, 28),
              ),
              child: const Text('Retry'),
            ),
          if (onDismiss != null)
            IconButton(
              icon: Icon(Icons.close, size: 16, color: t.inkSecondary),
              padding: EdgeInsets.zero,
              visualDensity: VisualDensity.compact,
              constraints: const BoxConstraints(minWidth: 32, minHeight: 32),
              onPressed: onDismiss,
            ),
        ],
      ),
    );
  }
}

/// L4 subtle 28dp server connection / host status micro-bar below the top bar.
class ConnectionMicroBar extends StatelessWidget {
  const ConnectionMicroBar({
    super.key,
    required this.message,
    this.isWarning = true,
    this.actionLabel,
    this.onAction,
  });

  final String message;
  final bool isWarning;
  final String? actionLabel;
  final VoidCallback? onAction;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    return Container(
      height: 28,
      padding: const EdgeInsets.symmetric(horizontal: 16),
      color: t.canvas,
      child: Row(
        children: [
          StatusDot(color: isWarning ? t.warning : t.inkSecondary, size: 6),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              message,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: TextStyle(
                fontSize: 12,
                color: isWarning ? t.warning : t.inkSecondary,
              ),
            ),
          ),
          if (actionLabel != null && onAction != null)
            InkWell(
              onTap: onAction,
              child: Padding(
                padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 2),
                child: Text(
                  actionLabel!,
                  style: TextStyle(
                    fontSize: 12,
                    fontWeight: FontWeight.w600,
                    color: t.inkPrimary,
                  ),
                ),
              ),
            ),
        ],
      ),
    );
  }
}

/// Backward-compatible wrapper rendering scoped composer/stream errors.
class ControllerErrorBanner extends StatelessWidget {
  const ControllerErrorBanner({
    super.key,
    required this.controller,
  });

  final AppController controller;

  @override
  Widget build(BuildContext context) {
    final err = controller.uiErrorFor(UiErrorScope.sessionStream) ??
        controller.uiErrorFor(UiErrorScope.composer);
    if (err == null) return const SizedBox.shrink();
    return StreamStatusErrorBar(
      message: err.message,
      onDismiss: controller.clearBannerError,
    );
  }
}

/// Compact single-line inline error strip rendered above the composer.
class InlineErrorStrip extends StatelessWidget {
  const InlineErrorStrip({
    super.key,
    required this.message,
    this.actionLabel,
    this.onAction,
    this.onDismiss,
    this.maxLines = 2,
  });

  final String message;
  final int maxLines;
  final String? actionLabel;
  final VoidCallback? onAction;
  final VoidCallback? onDismiss;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    return Container(
      key: const Key('workspace-error-banner'),
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
      decoration: BoxDecoration(
        color: t.surface,
        borderRadius: BorderRadius.circular(McRadius.sm),
        border: Border.all(color: t.danger.withValues(alpha: 0.35)),
      ),
      child: Row(
        children: [
          Icon(Icons.error_outline, size: 16, color: t.danger),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              message,
              maxLines: maxLines,
              overflow: TextOverflow.ellipsis,
              style: TextStyle(fontSize: 13, color: t.inkPrimary),
            ),
          ),
          if (actionLabel != null && onAction != null)
            TextButton(
              onPressed: onAction,
              style: TextButton.styleFrom(
                foregroundColor: t.inkPrimary,
                padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 4),
                minimumSize: const Size(0, 28),
                tapTargetSize: MaterialTapTargetSize.shrinkWrap,
              ),
              child: Text(actionLabel!),
            ),
          if (onDismiss != null)
            IconButton(
              key: const Key('workspace-error-dismiss'),
              icon: Icon(Icons.close, size: 16, color: t.inkSecondary),
              padding: EdgeInsets.zero,
              visualDensity: VisualDensity.compact,
              constraints: const BoxConstraints(minWidth: 28, minHeight: 28),
              onPressed: onDismiss,
            ),
        ],
      ),
    );
  }
}
