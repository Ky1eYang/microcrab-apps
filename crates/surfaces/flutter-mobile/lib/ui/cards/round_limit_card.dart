import 'package:material_ui/material_ui.dart';

import '../../connected/models.dart';
import '../theme.dart';

/// Round-limit continuation card emitting `round_limit.reply`.
class RoundLimitCard extends StatelessWidget {
  const RoundLimitCard({
    super.key,
    required this.request,
    required this.canInteract,
    required this.onReply,
  });

  final RoundLimitRequest request;
  final bool canInteract;
  final Future<void> Function(bool continueRunning) onReply;

  @override
  Widget build(BuildContext context) {
    final tokens = EnterpriseTrustTheme.of(context);
    final String detail;
    if (request.used != null && request.block != null) {
      final unit = switch (request.kind) {
        'tool_calls' => 'tool calls',
        'context_bytes' => 'context bytes',
        _ => 'rounds',
      };
      detail = 'Used ${request.used} $unit. Continue for ${request.block} more?';
    } else if (request.roundsCompleted != null && request.maxRounds != null) {
      detail = 'Completed ${request.roundsCompleted} of ${request.maxRounds} tool rounds.';
    } else {
      detail = request.reason ?? 'The assistant reached the round limit and paused.';
    }

    return Card(
      key: ValueKey('round-limit-card-${request.requestId}'),
      child: Padding(
        padding: const EdgeInsets.all(14),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Row(
              children: [
                StatusBadge(
                  label: 'Round Limit Reached',
                  color: tokens.warning,
                  icon: Icons.autorenew,
                ),
                const Spacer(),
                if (!canInteract)
                  StatusBadge(label: 'Read-only', color: tokens.inkSecondary),
              ],
            ),
            const SizedBox(height: 10),
            Text(detail, style: Theme.of(context).textTheme.bodyMedium),
            if (canInteract) ...[
              const SizedBox(height: 12),
              Row(
                mainAxisAlignment: MainAxisAlignment.end,
                children: [
                  OutlinedButton(
                    onPressed: () => onReply(false),
                    child: const Text('Stop'),
                  ),
                  const SizedBox(width: 8),
                  FilledButton(
                    onPressed: () => onReply(true),
                    child: const Text('Continue'),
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
