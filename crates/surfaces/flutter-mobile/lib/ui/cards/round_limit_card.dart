import 'dart:async';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../../connected/models.dart';
import '../theme.dart';
import 'interaction_card_shell.dart';

/// Unified single-layer round-limit pause card (`round_limit.reply`).
class RoundLimitCard extends StatefulWidget {
  const RoundLimitCard({
    super.key,
    required this.request,
    required this.canInteract,
    required this.onReply,
    this.errorText,
  });

  final RoundLimitRequest request;
  final bool canInteract;
  final Future<void> Function(bool continueRunning) onReply;
  final String? errorText;

  @override
  State<RoundLimitCard> createState() => _RoundLimitCardState();
}

class _RoundLimitCardState extends State<RoundLimitCard> {
  bool _submitting = false;
  bool? _submittingContinue;

  String _describeLimit() {
    final r = widget.request;
    if (r.reason != null && r.reason!.trim().isNotEmpty) {
      return r.reason!.trim();
    }
    final kind = r.kind ?? 'rounds';
    final used = r.used ?? r.roundsCompleted;
    final block = r.block ?? r.maxRounds;
    switch (kind) {
      case 'tool_calls':
        if (used != null && block != null) {
          return 'Used $used tool calls. Continue for $block more?';
        }
        return 'Tool call budget reached. Continue execution?';
      case 'context_bytes':
        if (used != null && block != null) {
          return 'Context budget reached ($used bytes). Continue for $block more?';
        }
        return 'Context budget reached. Continue execution?';
      default:
        if (used != null && block != null) {
          return 'Completed $used rounds. Continue for $block more?';
        }
        return 'Execution round limit reached. Continue running?';
    }
  }

  Future<void> _submit(bool cont) async {
    if (_submitting || !widget.canInteract) return;
    setState(() {
      _submitting = true;
      _submittingContinue = cont;
    });
    try {
      await widget.onReply(cont);
      unawaited(HapticFeedback.lightImpact());
    } catch (_) {
      unawaited(HapticFeedback.heavyImpact());
    } finally {
      if (mounted) {
        setState(() {
          _submitting = false;
          _submittingContinue = null;
        });
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    return InteractionCardShell(
      key: ValueKey('round-limit-card-${widget.request.requestId}'),
      icon: Icons.loop_rounded,
      title: 'Execution limit reached',
      isReadOnly: !widget.canInteract,
      errorText: widget.errorText,
      body: Text(
        _describeLimit(),
        style: TextStyle(fontSize: 14, height: 20 / 14, color: t.inkPrimary),
      ),
      actions: [
        OutlinedButton(
          key: ValueKey('round-limit-stop-${widget.request.requestId}'),
          onPressed: _submitting ? null : () => _submit(false),
          child: _submitting && _submittingContinue == false
              ? SizedBox(
                  width: 14,
                  height: 14,
                  child: CircularProgressIndicator(strokeWidth: 1.5, color: t.inkPrimary),
                )
              : const Text('Stop'),
        ),
        FilledButton(
          key: ValueKey('round-limit-continue-${widget.request.requestId}'),
          onPressed: _submitting ? null : () => _submit(true),
          child: _submitting && _submittingContinue == true
              ? SizedBox(
                  width: 14,
                  height: 14,
                  child: CircularProgressIndicator(strokeWidth: 1.5, color: t.onActionFill),
                )
              : const Text('Continue'),
        ),
      ],
    );
  }
}
