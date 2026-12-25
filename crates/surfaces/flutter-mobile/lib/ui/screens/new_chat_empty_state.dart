import 'package:material_ui/material_ui.dart';

import '../theme.dart';

/// Draft-first empty home state (Section 4.1): centered calm greeting above
/// the floating composer, with zero colored onboarding cards.
class NewChatEmptyState extends StatelessWidget {
  const NewChatEmptyState({
    super.key,
    this.projectName,
    this.hostOffline = false,
  });

  final String? projectName;
  final bool hostOffline;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    return Center(
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 24),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            Text(
              'How can I help?',
              textAlign: TextAlign.center,
              style: TextStyle(
                fontSize: 20,
                height: 28 / 20,
                fontWeight: FontWeight.w600,
                color: t.inkPrimary,
              ),
            ),
            const SizedBox(height: 8),
            Text(
              projectName != null
                  ? 'Start typing to begin a chat in $projectName'
                  : 'Start typing to begin a new chat',
              textAlign: TextAlign.center,
              style: TextStyle(
                fontSize: 14,
                height: 20 / 14,
                color: t.inkSecondary,
              ),
            ),
            if (hostOffline) ...[
              const SizedBox(height: 12),
              Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  StatusDot(color: t.warning, size: 6),
                  const SizedBox(width: 6),
                  Text(
                    'Host is currently offline; messages will run once it reconnects.',
                    style: TextStyle(fontSize: 12, color: t.warning),
                  ),
                ],
              ),
            ],
          ],
        ),
      ),
    );
  }
}
