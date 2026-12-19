import 'dart:async';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../theme.dart';

/// 24dp rounded floating bottom composer card with pill selectors and
/// Send / Loading / Stop state machine (Section 5.3).
///
/// Follows the single-layer card rule: the composer itself is the card;
/// internal pills and buttons have no inner card containers.
class ComposerCard extends StatelessWidget {
  const ComposerCard({
    super.key,
    required this.textController,
    required this.focusNode,
    required this.onChanged,
    required this.onSend,
    required this.onStop,
    required this.isRunning,
    required this.isSubmitting,
    required this.isReadOnly,
    required this.isConnected,
    this.targetLabel,
    this.agentLabel,
    this.onTapTarget,
    this.onTapAgent,
    this.inlineNotice,
    this.pendingInteractionNotice,
    this.onTapPendingInteraction,
  });

  final TextEditingController textController;
  final FocusNode focusNode;
  final ValueChanged<String> onChanged;
  final VoidCallback onSend;
  final VoidCallback onStop;
  final bool isRunning;
  final bool isSubmitting;
  final bool isReadOnly;
  final bool isConnected;
  final String? targetLabel;
  final String? agentLabel;
  final VoidCallback? onTapTarget;
  final VoidCallback? onTapAgent;
  final Widget? inlineNotice;
  final String? pendingInteractionNotice;
  final VoidCallback? onTapPendingInteraction;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);

    return SafeArea(
      top: false,
      child: Padding(
        padding: const EdgeInsets.fromLTRB(12, 4, 12, 10),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            if (pendingInteractionNotice != null)
              Padding(
                padding: const EdgeInsets.only(bottom: 6),
                child: InkWell(
                  onTap: onTapPendingInteraction,
                  borderRadius: BorderRadius.circular(McRadius.sm),
                  child: Padding(
                    padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
                    child: Row(
                      children: [
                        StatusDot(color: t.warning, size: 7),
                        const SizedBox(width: 8),
                        Expanded(
                          child: Text(
                            pendingInteractionNotice!,
                            style: TextStyle(fontSize: 13, color: t.warning),
                            overflow: TextOverflow.ellipsis,
                          ),
                        ),
                        Icon(Icons.arrow_upward, size: 15, color: t.warning),
                      ],
                    ),
                  ),
                ),
              ),
            if (inlineNotice != null)
              Padding(
                padding: const EdgeInsets.only(bottom: 6),
                child: inlineNotice!,
              ),
            Container(
              decoration: BoxDecoration(
                color: t.surfaceRaised,
                borderRadius: BorderRadius.circular(McRadius.lg),
                border: Border.all(color: t.hairline, width: 1),
                boxShadow: t.floatingShadow,
              ),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                children: [
                  Padding(
                    padding: const EdgeInsets.fromLTRB(16, 10, 16, 4),
                    child: CallbackShortcuts(
                      bindings: {
                        const SingleActivator(LogicalKeyboardKey.enter, control: true):
                            _tryKeyboardSend,
                        const SingleActivator(LogicalKeyboardKey.enter, meta: true):
                            _tryKeyboardSend,
                      },
                      child: TextField(
                        key: const Key('composer-field'),
                        controller: textController,
                        focusNode: focusNode,
                        enabled: !isReadOnly,
                        minLines: 1,
                        maxLines: 6,
                        keyboardType: TextInputType.multiline,
                        textInputAction: TextInputAction.newline,
                        onChanged: onChanged,
                        style: TextStyle(
                          fontSize: 16,
                          height: 22 / 16,
                          color: t.inkPrimary,
                        ),
                        decoration: InputDecoration(
                          filled: false,
                          border: InputBorder.none,
                          enabledBorder: InputBorder.none,
                          focusedBorder: InputBorder.none,
                          disabledBorder: InputBorder.none,
                          contentPadding: const EdgeInsets.symmetric(vertical: 4),
                          hintText: isReadOnly
                              ? 'Read-only mode · another device holds control'
                              : 'Message MicroCrab…',
                          hintStyle: TextStyle(
                            fontSize: 16,
                            color: t.inkSecondary,
                          ),
                        ),
                      ),
                    ),
                  ),
                  Padding(
                    padding: const EdgeInsets.fromLTRB(10, 0, 10, 8),
                    child: Row(
                      children: [
                        Expanded(
                          child: SingleChildScrollView(
                            scrollDirection: Axis.horizontal,
                            child: Row(
                              children: [
                                if (targetLabel != null)
                                  _ComposerPill(
                                    key: const Key('composer-target-pill'),
                                    label: targetLabel!,
                                    onTap: onTapTarget,
                                  ),
                                if (targetLabel != null && agentLabel != null)
                                  const SizedBox(width: 6),
                                if (agentLabel != null)
                                  _ComposerPill(
                                    key: const Key('composer-agent-pill'),
                                    label: agentLabel!,
                                    onTap: onTapAgent,
                                  ),
                              ],
                            ),
                          ),
                        ),
                        const SizedBox(width: 8),
                        ValueListenableBuilder<TextEditingValue>(
                          valueListenable: textController,
                          builder: (context, value, _) {
                            return _buildActionButton(t, value.text.trim().isNotEmpty);
                          },
                        ),
                      ],
                    ),
                  ),
                ],
              ),
            ),
          ],
        ),
      ),
    );
  }

  void _tryKeyboardSend() {
    if (!isReadOnly && !isRunning && !isSubmitting && textController.text.trim().isNotEmpty) {
      unawaited(HapticFeedback.lightImpact());
      onSend();
    }
  }

  Widget _buildActionButton(McThemeTokens t, bool hasText) {
    if (isSubmitting) {
      return SizedBox(
        key: const Key('composer-submitting-spinner'),
        width: 36,
        height: 36,
        child: Center(
          child: SizedBox(
            width: 18,
            height: 18,
            child: CircularProgressIndicator(
              strokeWidth: 2,
              color: t.inkSecondary,
            ),
          ),
        ),
      );
    }

    if (isRunning) {
      return Semantics(
        button: true,
        label: 'Stop generation',
        child: InkWell(
          key: const Key('stop-turn-button'),
          onTap: () {
            unawaited(HapticFeedback.mediumImpact());
            onStop();
          },
          borderRadius: BorderRadius.circular(McRadius.pill),
          child: Container(
            width: 36,
            height: 36,
            decoration: BoxDecoration(
              color: t.surfacePressed,
              shape: BoxShape.circle,
            ),
            child: Center(
              child: Container(
                width: 12,
                height: 12,
                decoration: BoxDecoration(
                  color: t.inkPrimary,
                  borderRadius: BorderRadius.circular(2),
                ),
              ),
            ),
          ),
        ),
      );
    }

    final enabled = !isReadOnly && hasText;
    final fill = enabled && isConnected ? t.actionFill : t.surfacePressed;
    final iconColor = enabled && isConnected ? t.onActionFill : t.inkDisabled;

    return Semantics(
      button: true,
      label: 'Send message',
      child: InkWell(
        key: const Key('send-turn-button'),
        onTap: enabled
            ? () {
                unawaited(HapticFeedback.lightImpact());
                onSend();
              }
            : null,
        borderRadius: BorderRadius.circular(McRadius.pill),
        child: AnimatedContainer(
          duration: const Duration(milliseconds: 120),
          curve: Curves.easeOut,
          width: 36,
          height: 36,
          decoration: BoxDecoration(
            color: fill,
            shape: BoxShape.circle,
          ),
          child: Icon(
            Icons.arrow_upward_rounded,
            size: 20,
            color: iconColor,
          ),
        ),
      ),
    );
  }
}

class _ComposerPill extends StatelessWidget {
  const _ComposerPill({
    super.key,
    required this.label,
    this.onTap,
  });

  final String label;
  final VoidCallback? onTap;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    return InkWell(
      onTap: onTap,
      borderRadius: BorderRadius.circular(McRadius.pill),
      child: Container(
        height: 32,
        padding: const EdgeInsets.symmetric(horizontal: 10),
        decoration: BoxDecoration(
          borderRadius: BorderRadius.circular(McRadius.pill),
          border: Border.all(color: t.hairline, width: 1),
        ),
        child: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            ConstrainedBox(
              constraints: const BoxConstraints(maxWidth: 136),
              child: Text(
                label,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: TextStyle(
                  fontSize: 13,
                  fontWeight: FontWeight.w500,
                  color: t.inkSecondary,
                ),
              ),
            ),
            if (onTap != null) ...[
              const SizedBox(width: 2),
              Icon(Icons.keyboard_arrow_down, size: 15, color: t.inkTertiary),
            ],
          ],
        ),
      ),
    );
  }
}
