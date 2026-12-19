import 'package:material_ui/material_ui.dart';

import '../../connected/app_controller.dart';
import '../theme.dart';

/// Dismissible error banner bound to [AppController.bannerError].
///
/// Rendered on the session list (and the empty detail pane) so failures such as
/// a failed New Chat Only are always visible, not only inside an open chat.
class ControllerErrorBanner extends StatelessWidget {
  const ControllerErrorBanner({super.key, required this.controller});

  final AppController controller;

  @override
  Widget build(BuildContext context) {
    final error = controller.bannerError;
    if (error == null) return const SizedBox.shrink();
    final tokens = EnterpriseTrustTheme.of(context);
    return Container(
      key: const Key('workspace-error-banner'),
      width: double.infinity,
      margin: const EdgeInsets.fromLTRB(12, 8, 12, 4),
      padding: const EdgeInsets.fromLTRB(12, 8, 4, 8),
      decoration: BoxDecoration(
        color: tokens.danger.withValues(alpha: 0.10),
        border: Border.all(color: tokens.danger.withValues(alpha: 0.5)),
        borderRadius: BorderRadius.circular(8),
      ),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Padding(
            padding: const EdgeInsets.only(top: 2),
            child: Icon(Icons.error_outline, size: 18, color: tokens.danger),
          ),
          const SizedBox(width: 8),
          Expanded(
            child: SelectableText(
              error,
              style: TextStyle(color: tokens.danger, fontSize: 13),
            ),
          ),
          TextButton(
            key: const Key('workspace-error-dismiss'),
            onPressed: controller.clearBannerError,
            child: const Text('Dismiss'),
          ),
        ],
      ),
    );
  }
}
