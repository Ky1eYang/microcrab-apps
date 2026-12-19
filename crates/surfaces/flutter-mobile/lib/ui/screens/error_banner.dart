import 'package:material_ui/material_ui.dart';

import '../../connected/app_controller.dart';
import '../theme.dart';

/// L2 transient 3-second floating toast helper (Section 5.6).
void showMcToast(BuildContext context, String message) {
  final messenger = ScaffoldMessenger.maybeOf(context);
  if (messenger == null) return;
  messenger
    ..hideCurrentSnackBar()
    ..showSnackBar(
      SnackBar(
        content: Text(message),
        duration: const Duration(seconds: 3),
        behavior: SnackBarBehavior.floating,
        margin: const EdgeInsets.fromLTRB(16, 0, 16, 16),
      ),
    );
}

/// L1 inline error strip (above composer or for message/session-create failure).
class InlineErrorStrip extends StatelessWidget {
  const InlineErrorStrip({
    super.key,
    required this.message,
    this.actionLabel,
    this.onAction,
    this.onDismiss,
  });

  final String message;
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
      ),
      child: Row(
        children: [
          Icon(Icons.error_outline, size: 16, color: t.danger),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              message,
              style: TextStyle(fontSize: 13, color: t.danger),
              maxLines: 3,
              overflow: TextOverflow.ellipsis,
            ),
          ),
          if (actionLabel != null && onAction != null)
            TextButton(
              onPressed: onAction,
              style: TextButton.styleFrom(
                visualDensity: VisualDensity.compact,
                foregroundColor: t.inkPrimary,
              ),
              child: Text(actionLabel!),
            ),
          if (onDismiss != null)
            IconButton(
              key: const Key('workspace-error-dismiss'),
              tooltip: 'Dismiss',
              icon: Icon(Icons.close, size: 16, color: t.inkSecondary),
              visualDensity: VisualDensity.compact,
              constraints: const BoxConstraints(minWidth: 32, minHeight: 32),
              onPressed: onDismiss,
            ),
        ],
      ),
    );
  }
}

/// L3 single-line session stream notice at top of the message list.
class SessionStreamErrorBar extends StatelessWidget {
  const SessionStreamErrorBar({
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
      margin: const EdgeInsets.fromLTRB(16, 8, 16, 4),
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
      decoration: BoxDecoration(
        color: t.surface,
        borderRadius: BorderRadius.circular(McRadius.sm),
      ),
      child: Row(
        children: [
          StatusDot(color: t.warning, size: 7),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              message,
              style: TextStyle(fontSize: 13, color: t.inkPrimary),
              maxLines: 2,
              overflow: TextOverflow.ellipsis,
            ),
          ),
          if (onRetry != null)
            TextButton(
              onPressed: onRetry,
              style: TextButton.styleFrom(
                visualDensity: VisualDensity.compact,
                foregroundColor: t.inkPrimary,
              ),
              child: const Text('Retry'),
            ),
          if (onDismiss != null)
            IconButton(
              tooltip: 'Dismiss',
              icon: Icon(Icons.close, size: 16, color: t.inkSecondary),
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
  const ControllerErrorBanner({super.key, required this.controller});

  final AppController controller;

  @override
  Widget build(BuildContext context) {
    final err = controller.uiErrorFor(UiErrorScope.composer) ??
        controller.uiErrorFor(UiErrorScope.sessionStream);
    if (err == null) return const SizedBox.shrink();
    return Padding(
      padding: const EdgeInsets.fromLTRB(12, 8, 12, 4),
      child: InlineErrorStrip(
        message: err.message,
        onDismiss: controller.clearBannerError,
      ),
    );
  }
}
