import 'package:material_ui/material_ui.dart';

import '../../connected/session_reducer.dart';
import '../theme.dart';

/// Unified single-layer card shell shared by PermissionCard, RoundLimitCard,
/// AskUserQuestionCard, and RequestSecretCard (Section 5.5).
class InteractionCardShell extends StatelessWidget {
  const InteractionCardShell({
    super.key,
    required this.icon,
    required this.title,
    required this.body,
    required this.actions,
    this.statusLabel = 'Pending',
    this.statusColor,
    this.isReadOnly = false,
    this.errorText,
  });

  final IconData icon;
  final String title;
  final Widget body;
  final List<Widget> actions;
  final String statusLabel;
  final Color? statusColor;
  final bool isReadOnly;
  final String? errorText;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    final effectiveStatus = isReadOnly ? 'Read-only' : statusLabel;
    final effectiveStatusColor =
        isReadOnly ? t.inkSecondary : (statusColor ?? t.warning);

    return Container(
      margin: const EdgeInsets.symmetric(vertical: 8),
      padding: const EdgeInsets.all(McSpacing.md),
      decoration: BoxDecoration(
        color: t.surfaceRaised,
        borderRadius: BorderRadius.circular(McRadius.md),
        border: Border.all(color: t.hairline, width: 1),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Row(
            children: [
              Icon(icon, size: 17, color: t.inkPrimary),
              const SizedBox(width: 8),
              Expanded(
                child: Text(
                  title,
                  style: TextStyle(
                    fontSize: 15,
                    fontWeight: FontWeight.w600,
                    color: t.inkPrimary,
                  ),
                ),
              ),
              Text(
                effectiveStatus,
                style: TextStyle(
                  fontSize: 12,
                  fontWeight: FontWeight.w500,
                  color: effectiveStatusColor,
                ),
              ),
            ],
          ),
          const SizedBox(height: 12),
          body,
          if (errorText != null && errorText!.isNotEmpty) ...[
            const SizedBox(height: 10),
            Text(
              errorText!,
              style: TextStyle(fontSize: 12, color: t.danger),
            ),
          ],
          const SizedBox(height: 12),
          Divider(height: 1, color: t.hairline),
          const SizedBox(height: 12),
          if (isReadOnly)
            Text(
              'Another device holds interactive control for this session.',
              style: TextStyle(fontSize: 13, color: t.inkSecondary),
            )
          else
            Row(
              mainAxisAlignment: MainAxisAlignment.end,
              children: [
                for (var i = 0; i < actions.length; i++) ...[
                  if (i > 0) const SizedBox(width: 8),
                  actions[i],
                ],
              ],
            ),
        ],
      ),
    );
  }
}

/// Compact 36dp single-line archived summary shown after an interactive card settles.
class SettledInteractionRow extends StatelessWidget {
  const SettledInteractionRow({
    super.key,
    required this.item,
  });

  final SettledInteraction item;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    return SizedBox(
      height: 36,
      child: Row(
        children: [
          Icon(
            item.accepted ? Icons.check_rounded : Icons.close_rounded,
            size: 15,
            color: item.accepted ? t.success : t.inkSecondary,
          ),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              item.summary,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: TextStyle(
                fontSize: 13,
                color: t.inkSecondary,
              ),
            ),
          ),
        ],
      ),
    );
  }
}
