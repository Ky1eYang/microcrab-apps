import 'package:material_ui/material_ui.dart';

import '../theme.dart';

/// Shown at the Assistant position while a turn is running and no text or
/// tool call has arrived yet (Section 5.4).
class AssistantStatusLine extends StatelessWidget {
  const AssistantStatusLine({
    super.key,
    this.label = 'Thinking…',
  });

  final String label;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 8),
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          SizedBox(
            width: 12,
            height: 12,
            child: CircularProgressIndicator(
              strokeWidth: 1.5,
              color: t.inkSecondary,
            ),
          ),
          const SizedBox(width: 8),
          Text(
            label,
            style: TextStyle(
              fontSize: 14,
              color: t.inkSecondary,
            ),
          ),
        ],
      ),
    );
  }
}
