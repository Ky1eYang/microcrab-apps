import 'dart:async';
import 'dart:convert';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../../connected/models.dart';
import '../theme.dart';
import 'interaction_card_shell.dart';

/// Unified single-layer tool permission approval card (`permission.reply`).
class PermissionApprovalCard extends StatefulWidget {
  const PermissionApprovalCard({
    super.key,
    required this.request,
    required this.canInteract,
    required this.onReply,
    this.errorText,
  });

  final PermissionRequest request;
  final bool canInteract;
  final Future<void> Function(bool allow, String? reason) onReply;
  final String? errorText;

  @override
  State<PermissionApprovalCard> createState() => _PermissionApprovalCardState();
}

class _PermissionApprovalCardState extends State<PermissionApprovalCard> {
  final TextEditingController _reasonController = TextEditingController();
  bool _showReasonField = false;
  bool _showAllArgs = false;
  bool _submitting = false;
  bool? _submittingAllow;

  @override
  void dispose() {
    _reasonController.dispose();
    super.dispose();
  }

  Future<void> _submit(bool allow) async {
    if (_submitting || !widget.canInteract) return;
    setState(() {
      _submitting = true;
      _submittingAllow = allow;
    });
    try {
      await widget.onReply(allow, _reasonController.text);
      unawaited(HapticFeedback.lightImpact());
    } catch (_) {
      unawaited(HapticFeedback.heavyImpact());
    } finally {
      if (mounted) {
        setState(() {
          _submitting = false;
          _submittingAllow = null;
        });
      }
    }
  }

  String _formatArguments(dynamic args) {
    if (args == null) return '';
    if (args is String) return args;
    try {
      return const JsonEncoder.withIndent('  ').convert(args);
    } catch (_) {
      return args.toString();
    }
  }

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    final formattedArgs = _formatArguments(widget.request.arguments);
    final argLines = formattedArgs.isEmpty ? const <String>[] : formattedArgs.split('\n');
    final hasMoreArgs = argLines.length > 6 && !_showAllArgs;
    final visibleArgs = hasMoreArgs ? argLines.take(6).join('\n') : formattedArgs;

    return InteractionCardShell(
      key: ValueKey('permission-card-${widget.request.requestId}'),
      icon: Icons.shield_outlined,
      title: 'Approval required',
      isReadOnly: !widget.canInteract,
      errorText: widget.errorText,
      body: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              Text(
                widget.request.displayTool,
                style: TextStyle(
                  fontFamily: 'monospace',
                  fontFamilyFallback: kMonoFontFallback,
                  fontSize: 14,
                  fontWeight: FontWeight.w600,
                  color: t.inkPrimary,
                ),
              ),
              if (widget.request.agent != null || widget.request.mode != null) ...[
                const SizedBox(width: 8),
                Expanded(
                  child: Text(
                    [
                      if (widget.request.agent != null) widget.request.agent!,
                      if (widget.request.mode != null) widget.request.mode!,
                    ].join(' · '),
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(fontSize: 12, color: t.inkSecondary),
                  ),
                ),
              ],
            ],
          ),
          if (widget.request.summary != null && widget.request.summary!.trim().isNotEmpty) ...[
            const SizedBox(height: 6),
            Text(
              widget.request.summary!.trim(),
              style: TextStyle(fontSize: 14, height: 20 / 14, color: t.inkPrimary),
            ),
          ],
          if (visibleArgs.isNotEmpty) ...[
            const SizedBox(height: 8),
            SelectableText(
              visibleArgs,
              style: TextStyle(
                fontFamily: 'monospace',
                fontFamilyFallback: kMonoFontFallback,
                fontSize: 13,
                height: 19 / 13,
                color: t.inkSecondary,
              ),
            ),
            if (hasMoreArgs)
              Padding(
                padding: const EdgeInsets.only(top: 4),
                child: InkWell(
                  onTap: () => setState(() => _showAllArgs = true),
                  child: Text(
                    'Show all (${argLines.length} lines)',
                    style: TextStyle(fontSize: 12, color: t.inkPrimary, fontWeight: FontWeight.w500),
                  ),
                ),
              ),
          ],
          if (widget.canInteract) ...[
            const SizedBox(height: 10),
            if (!_showReasonField)
              InkWell(
                onTap: () => setState(() => _showReasonField = true),
                borderRadius: BorderRadius.circular(6),
                child: Padding(
                  padding: const EdgeInsets.symmetric(vertical: 4),
                  child: Row(
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      Icon(Icons.add, size: 15, color: t.inkSecondary),
                      const SizedBox(width: 4),
                      Text(
                        'Add a note (optional)',
                        style: TextStyle(fontSize: 13, color: t.inkSecondary),
                      ),
                    ],
                  ),
                ),
              )
            else
              TextField(
                controller: _reasonController,
                enabled: !_submitting,
                decoration: const InputDecoration(
                  hintText: 'Optional note…',
                ),
                style: TextStyle(fontSize: 14, color: t.inkPrimary),
              ),
          ],
        ],
      ),
      actions: [
        OutlinedButton(
          key: ValueKey('permission-deny-${widget.request.requestId}'),
          onPressed: _submitting ? null : () => _submit(false),
          child: _submitting && _submittingAllow == false
              ? SizedBox(
                  width: 14,
                  height: 14,
                  child: CircularProgressIndicator(strokeWidth: 1.5, color: t.inkPrimary),
                )
              : const Text('Deny'),
        ),
        FilledButton(
          key: ValueKey('permission-allow-${widget.request.requestId}'),
          onPressed: _submitting ? null : () => _submit(true),
          child: _submitting && _submittingAllow == true
              ? SizedBox(
                  width: 14,
                  height: 14,
                  child: CircularProgressIndicator(strokeWidth: 1.5, color: t.onActionFill),
                )
              : const Text('Allow'),
        ),
      ],
    );
  }
}
