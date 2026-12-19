import 'package:material_ui/material_ui.dart';

import '../../connected/models.dart';
import '../theme.dart';

/// Outlined permission approval card emitting `permission.reply`.
class PermissionApprovalCard extends StatefulWidget {
  const PermissionApprovalCard({
    super.key,
    required this.request,
    required this.canInteract,
    required this.onReply,
  });

  final PermissionRequest request;
  final bool canInteract;
  final Future<void> Function({required bool allow, String? reason}) onReply;

  @override
  State<PermissionApprovalCard> createState() => _PermissionApprovalCardState();
}

class _PermissionApprovalCardState extends State<PermissionApprovalCard> {
  final TextEditingController _reasonController = TextEditingController();
  bool _submitting = false;

  @override
  void dispose() {
    _reasonController.dispose();
    super.dispose();
  }

  Future<void> _submit(bool allow) async {
    setState(() => _submitting = true);
    try {
      await widget.onReply(allow: allow, reason: _reasonController.text);
    } finally {
      if (mounted) setState(() => _submitting = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final tokens = EnterpriseTrustTheme.of(context);
    return Card(
      key: ValueKey('permission-card-${widget.request.requestId}'),
      child: Padding(
        padding: const EdgeInsets.all(14),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Row(
              children: [
                StatusBadge(
                  label: 'Permission Required',
                  color: tokens.warning,
                  icon: Icons.verified_user_outlined,
                ),
                const Spacer(),
                if (!widget.canInteract)
                  StatusBadge(label: 'Read-only', color: tokens.inkSecondary),
              ],
            ),
            const SizedBox(height: 10),
            Text(
              widget.request.tool,
              style: Theme.of(context).textTheme.titleSmall?.copyWith(
                    fontWeight: FontWeight.w700,
                    fontFamily: 'monospace',
                  ),
            ),
            if (widget.request.summary != null && widget.request.summary!.isNotEmpty) ...[
              const SizedBox(height: 6),
              Text(
                widget.request.summary!,
                style: Theme.of(context).textTheme.bodySmall?.copyWith(
                      color: tokens.inkSecondary,
                    ),
              ),
            ],
            if (widget.canInteract) ...[
              const SizedBox(height: 10),
              TextField(
                controller: _reasonController,
                enabled: !_submitting,
                decoration: const InputDecoration(
                  hintText: 'Optional note for this decision',
                  isDense: true,
                ),
              ),
              const SizedBox(height: 10),
              Row(
                mainAxisAlignment: MainAxisAlignment.end,
                children: [
                  OutlinedButton(
                    onPressed: _submitting ? null : () => _submit(false),
                    child: const Text('Deny'),
                  ),
                  const SizedBox(width: 8),
                  FilledButton(
                    onPressed: _submitting ? null : () => _submit(true),
                    child: const Text('Allow'),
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
