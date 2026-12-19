import 'package:material_ui/material_ui.dart';

import '../../connected/app_controller.dart';
import '../../connected/models.dart';
import '../cards/client_tool_sheets.dart';
import '../cards/permission_card.dart';
import '../cards/round_limit_card.dart';
import '../markdown_text.dart';
import '../theme.dart';
import 'error_banner.dart';

/// Detail chat pane rendering streaming `blocks.upsert` messages, interactive
/// approval / round-limit / client-tool cards, and a draft-preserving composer.
class ChatPane extends StatefulWidget {
  const ChatPane({
    super.key,
    required this.controller,
    this.showBackButton = false,
    this.onBack,
  });

  final AppController controller;
  final bool showBackButton;
  final VoidCallback? onBack;

  @override
  State<ChatPane> createState() => _ChatPaneState();
}

class _ChatPaneState extends State<ChatPane> {
  final TextEditingController _composerController = TextEditingController();
  String? _boundSessionId;

  @override
  void initState() {
    super.initState();
    _syncDraft();
  }

  @override
  void didUpdateWidget(covariant ChatPane oldWidget) {
    super.didUpdateWidget(oldWidget);
    _syncDraft();
  }

  void _syncDraft() {
    final sessionId = widget.controller.selectedSessionId;
    if (sessionId != _boundSessionId) {
      _boundSessionId = sessionId;
      final savedDraft = sessionId == null ? '' : widget.controller.draftForSession(sessionId);
      _composerController.text = savedDraft;
      _composerController.selection = TextSelection.collapsed(offset: savedDraft.length);
    }
  }

  @override
  void dispose() {
    _composerController.dispose();
    super.dispose();
  }

  Future<void> _handleSend() async {
    final text = _composerController.text.trim();
    if (text.isEmpty) return;
    _composerController.clear();
    await widget.controller.sendMessage(text);
  }

  @override
  Widget build(BuildContext context) {
    final tokens = EnterpriseTrustTheme.of(context);
    final session = widget.controller.selectedSession;
    final transcript = widget.controller.transcript;

    if (session == null) {
      return Scaffold(
        body: Column(
          children: [
            ControllerErrorBanner(controller: widget.controller),
            Expanded(
              child: Center(
                child: Column(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    Icon(Icons.forum_outlined, size: 44, color: tokens.inkSecondary),
                    const SizedBox(height: 12),
                    Text(
                      'Select a session or start a Chat Only conversation',
                      style: TextStyle(color: tokens.inkSecondary),
                    ),
                  ],
                ),
              ),
            ),
          ],
        ),
      );
    }

    return Scaffold(
      appBar: AppBar(
        leading: widget.showBackButton
            ? IconButton(
                icon: const Icon(Icons.arrow_back),
                onPressed: widget.onBack,
              )
            : null,
        title: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(
              session.displayTitle,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: const TextStyle(fontSize: 15, fontWeight: FontWeight.w700),
            ),
            const SizedBox(height: 2),
            Wrap(
              spacing: 6,
              children: [
                StatusBadge(
                  label: session.isChatOnly ? 'Chat Only' : 'Remote Host',
                  color: session.isChatOnly ? tokens.accent : tokens.inkSecondary,
                ),
                StatusBadge(
                  label: session.status,
                  color: session.isRunning ? tokens.accent : tokens.success,
                ),
                if (!transcript.canInteract)
                  StatusBadge(label: 'Observer (Read-only)', color: tokens.warning),
              ],
            ),
          ],
        ),
      ),
      body: Column(
        children: [
          if (widget.controller.bannerError != null)
            MaterialBanner(
              content: Text(widget.controller.bannerError!),
              actions: [
                TextButton(
                  onPressed: widget.controller.clearBannerError,
                  child: const Text('Dismiss'),
                ),
              ],
            ),
          if (transcript.hostDetached)
            Container(
              width: double.infinity,
              color: tokens.warning.withValues(alpha: 0.12),
              padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 8),
              child: Text(
                'Host is currently detached. Waiting for reconnection...',
                style: TextStyle(fontSize: 12.5, color: tokens.warning),
              ),
            ),
          Expanded(
            child: ListView(
              padding: const EdgeInsets.all(14),
              children: [
                if (transcript.messages.isEmpty)
                  Padding(
                    padding: const EdgeInsets.symmetric(vertical: 32),
                    child: Center(
                      child: Text(
                        'No messages yet. Send a prompt below.',
                        style: TextStyle(color: tokens.inkSecondary),
                      ),
                    ),
                  )
                else
                  for (final msg in transcript.messages) ...[
                    _MessageBubble(message: msg),
                    const SizedBox(height: 10),
                  ],
                for (final req in transcript.pendingPermissions) ...[
                  PermissionApprovalCard(
                    request: req,
                    canInteract: transcript.canInteract,
                    onReply: ({required allow, reason}) => widget.controller.replyPermission(
                      requestId: req.requestId,
                      allow: allow,
                      reason: reason,
                    ),
                  ),
                  const SizedBox(height: 10),
                ],
                for (final req in transcript.pendingRoundLimits) ...[
                  RoundLimitCard(
                    request: req,
                    canInteract: transcript.canInteract,
                    onReply: (cont) => widget.controller.replyRoundLimit(
                      requestId: req.requestId,
                      continueRunning: cont,
                    ),
                  ),
                  const SizedBox(height: 10),
                ],
                for (final call in transcript.pendingClientTools) ...[
                  ClientToolActionCard(
                    call: call,
                    canInteract: transcript.canInteract,
                    onAnswerQuestion: ({required dismissed, required answers}) =>
                        widget.controller.replyClientToolQuestion(
                      invocationId: call.invocationId,
                      dismissed: dismissed,
                      answers: answers,
                    ),
                    onSubmitSecret: (values) => widget.controller.submitClientToolSecret(
                      invocationId: call.invocationId,
                      values: values,
                    ),
                    onDeclineSecret: () => widget.controller.declineClientToolSecret(
                      invocationId: call.invocationId,
                    ),
                  ),
                  const SizedBox(height: 10),
                ],
              ],
            ),
          ),
          const Divider(height: 1),
          SafeArea(
            top: false,
            child: Padding(
              padding: const EdgeInsets.fromLTRB(12, 8, 12, 10),
              child: Row(
                crossAxisAlignment: CrossAxisAlignment.end,
                children: [
                  Expanded(
                    child: TextField(
                      key: const Key('composer-field'),
                      controller: _composerController,
                      minLines: 1,
                      maxLines: 5,
                      onChanged: (value) {
                        final id = widget.controller.selectedSessionId;
                        if (id != null) {
                          widget.controller.updateDraft(id, value);
                        }
                      },
                      decoration: const InputDecoration(
                        hintText: 'Message microcrab...',
                      ),
                    ),
                  ),
                  const SizedBox(width: 8),
                  if (session.isRunning)
                    OutlinedButton.icon(
                      key: const Key('stop-turn-button'),
                      onPressed: widget.controller.cancelActiveTurn,
                      icon: const Icon(Icons.stop_circle_outlined, size: 18),
                      label: const Text('Stop'),
                    )
                  else
                    FilledButton.icon(
                      key: const Key('send-turn-button'),
                      onPressed: _handleSend,
                      icon: const Icon(Icons.send, size: 16),
                      label: const Text('Send'),
                    ),
                ],
              ),
            ),
          ),
        ],
      ),
    );
  }
}

class _MessageBubble extends StatelessWidget {
  const _MessageBubble({required this.message});

  final NativeMessage message;

  @override
  Widget build(BuildContext context) {
    final tokens = EnterpriseTrustTheme.of(context);
    final isUser = message.role == 'user';
    final isTool = message.role == 'tool';

    return Align(
      alignment: isUser ? Alignment.centerRight : Alignment.centerLeft,
      child: ConstrainedBox(
        constraints: const BoxConstraints(maxWidth: 680),
        child: Container(
          padding: const EdgeInsets.all(12),
          decoration: BoxDecoration(
            color: isUser ? tokens.accent.withValues(alpha: 0.1) : tokens.surface,
            borderRadius: BorderRadius.circular(12),
            border: Border.all(
              color: isUser ? tokens.accent.withValues(alpha: 0.35) : tokens.border,
            ),
          ),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  Text(
                    isUser
                        ? 'You'
                        : (isTool ? 'Tool: ${message.toolName ?? 'output'}' : 'Assistant'),
                    style: TextStyle(
                      fontSize: 11.5,
                      fontWeight: FontWeight.w700,
                      color: isUser ? tokens.accent : tokens.inkSecondary,
                    ),
                  ),
                ],
              ),
              const SizedBox(height: 6),
              if (message.renderedText.isNotEmpty)
                MarkdownText(data: message.renderedText),
              if (message.toolCalls.isNotEmpty) ...[
                const SizedBox(height: 8),
                Wrap(
                  spacing: 6,
                  runSpacing: 6,
                  children: [
                    for (final call in message.toolCalls)
                      StatusBadge(
                        label: '${call.name}${call.executionStatus != null ? ' • ${call.executionStatus}' : ''}',
                        color: tokens.inkSecondary,
                        icon: Icons.build_outlined,
                      ),
                  ],
                ),
              ],
            ],
          ),
        ),
      ),
    );
  }
}
