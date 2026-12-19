import 'package:material_ui/material_ui.dart';

import '../../connected/models.dart';
import '../theme.dart';

/// Inline card that opens the bottom sheet for `ask_user_question` or `request_secret`.
class ClientToolActionCard extends StatelessWidget {
  const ClientToolActionCard({
    super.key,
    required this.call,
    required this.canInteract,
    required this.onAnswerQuestion,
    required this.onSubmitSecret,
    required this.onDeclineSecret,
  });

  final ClientToolCall call;
  final bool canInteract;
  final Future<void> Function({
    required bool dismissed,
    required List<Map<String, dynamic>> answers,
  }) onAnswerQuestion;
  final Future<void> Function(Map<String, String> values) onSubmitSecret;
  final Future<void> Function() onDeclineSecret;

  Future<void> _openSheet(BuildContext context) async {
    if (call.isAskUserQuestion) {
      await showModalBottomSheet<void>(
        context: context,
        isScrollControlled: true,
        showDragHandle: true,
        builder: (sheetCtx) => _AskUserQuestionSheet(
          questions: call.questions,
          onSubmit: (dismissed, answers) async {
            Navigator.of(sheetCtx).pop();
            await onAnswerQuestion(dismissed: dismissed, answers: answers);
          },
        ),
      );
    } else if (call.isRequestSecret) {
      await showModalBottomSheet<void>(
        context: context,
        isScrollControlled: true,
        showDragHandle: true,
        builder: (sheetCtx) => _RequestSecretSheet(
          reason: call.secretReason,
          fields: call.secretFields,
          onSubmit: (values) async {
            Navigator.of(sheetCtx).pop();
            await onSubmitSecret(values);
          },
          onDecline: () async {
            Navigator.of(sheetCtx).pop();
            await onDeclineSecret();
          },
        ),
      );
    }
  }

  @override
  Widget build(BuildContext context) {
    final tokens = EnterpriseTrustTheme.of(context);
    final isSecret = call.isRequestSecret;
    final title = isSecret
        ? 'Secret Input Requested'
        : (call.isAskUserQuestion ? 'Assistant Question' : 'Tool Action: ${call.tool}');
    final subtitle = isSecret
        ? call.secretReason
        : (call.questions.isNotEmpty ? call.questions.first.question : 'Tap to respond');

    return Card(
      key: ValueKey('client-tool-card-${call.invocationId}'),
      child: Padding(
        padding: const EdgeInsets.all(14),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Row(
              children: [
                StatusBadge(
                  label: title,
                  color: isSecret ? tokens.danger : tokens.accent,
                  icon: isSecret ? Icons.key_outlined : Icons.help_outline,
                ),
                const Spacer(),
                if (!canInteract)
                  StatusBadge(label: 'Read-only', color: tokens.inkSecondary),
              ],
            ),
            const SizedBox(height: 8),
            Text(
              subtitle,
              maxLines: 3,
              overflow: TextOverflow.ellipsis,
              style: Theme.of(context).textTheme.bodyMedium,
            ),
            if (canInteract && (call.isAskUserQuestion || call.isRequestSecret)) ...[
              const SizedBox(height: 12),
              Align(
                alignment: Alignment.centerRight,
                child: FilledButton(
                  onPressed: () => _openSheet(context),
                  child: Text(isSecret ? 'Provide Secret' : 'Answer Question'),
                ),
              ),
            ],
          ],
        ),
      ),
    );
  }
}

class _AskUserQuestionSheet extends StatefulWidget {
  const _AskUserQuestionSheet({
    required this.questions,
    required this.onSubmit,
  });

  final List<QuestionItem> questions;
  final Future<void> Function(bool dismissed, List<Map<String, dynamic>> answers) onSubmit;

  @override
  State<_AskUserQuestionSheet> createState() => _AskUserQuestionSheetState();
}

class _AskUserQuestionSheetState extends State<_AskUserQuestionSheet> {
  final Map<String, Set<String>> _selectedOptions = {};
  final Map<String, TextEditingController> _customControllers = {};

  @override
  void initState() {
    super.initState();
    for (final q in widget.questions) {
      _selectedOptions[q.id] = <String>{};
      _customControllers[q.id] = TextEditingController();
    }
  }

  @override
  void dispose() {
    for (final c in _customControllers.values) {
      c.dispose();
    }
    super.dispose();
  }

  void _submitAnswers() {
    final answers = <Map<String, dynamic>>[];
    for (final q in widget.questions) {
      final selected = _selectedOptions[q.id]?.toList() ?? const <String>[];
      final customText = _customControllers[q.id]?.text.trim() ?? '';
      answers.add({
        'id': q.id,
        'option_ids': selected,
        if (customText.isNotEmpty) 'custom': customText,
      });
    }
    widget.onSubmit(false, answers);
  }

  @override
  Widget build(BuildContext context) {
    final bottomInset = MediaQuery.of(context).viewInsets.bottom;
    return Padding(
      padding: EdgeInsets.fromLTRB(20, 8, 20, 20 + bottomInset),
      child: SingleChildScrollView(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(
              'Questions from Assistant',
              style: Theme.of(context).textTheme.titleMedium?.copyWith(fontWeight: FontWeight.w700),
            ),
            const SizedBox(height: 12),
            for (final q in widget.questions) ...[
              if (q.header != null && q.header!.isNotEmpty)
                Text(
                  q.header!,
                  style: Theme.of(context).textTheme.labelMedium?.copyWith(
                        fontWeight: FontWeight.w700,
                      ),
                ),
              Text(q.question, style: Theme.of(context).textTheme.bodyMedium),
              const SizedBox(height: 8),
              Wrap(
                spacing: 8,
                runSpacing: 8,
                children: [
                  for (final opt in q.options)
                    FilterChip(
                      label: Text(opt.recommended ? '${opt.label} (Recommended)' : opt.label),
                      selected: _selectedOptions[q.id]!.contains(opt.id),
                      onSelected: (selected) {
                        setState(() {
                          final set = _selectedOptions[q.id]!;
                          if (!q.multiple) set.clear();
                          if (selected) {
                            set.add(opt.id);
                          } else {
                            set.remove(opt.id);
                          }
                        });
                      },
                    ),
                ],
              ),
              if (q.custom) ...[
                const SizedBox(height: 8),
                TextField(
                  controller: _customControllers[q.id],
                  decoration: const InputDecoration(
                    hintText: 'Custom answer (optional)',
                    isDense: true,
                  ),
                ),
              ],
              const SizedBox(height: 16),
            ],
            Row(
              mainAxisAlignment: MainAxisAlignment.end,
              children: [
                OutlinedButton(
                  onPressed: () => widget.onSubmit(true, const []),
                  child: const Text('Dismiss'),
                ),
                const SizedBox(width: 8),
                FilledButton(
                  onPressed: _submitAnswers,
                  child: const Text('Submit Answer'),
                ),
              ],
            ),
          ],
        ),
      ),
    );
  }
}

class _RequestSecretSheet extends StatefulWidget {
  const _RequestSecretSheet({
    required this.reason,
    required this.fields,
    required this.onSubmit,
    required this.onDecline,
  });

  final String reason;
  final List<SecretField> fields;
  final Future<void> Function(Map<String, String> values) onSubmit;
  final Future<void> Function() onDecline;

  @override
  State<_RequestSecretSheet> createState() => _RequestSecretSheetState();
}

class _RequestSecretSheetState extends State<_RequestSecretSheet> {
  final Map<String, TextEditingController> _controllers = {};

  @override
  void initState() {
    super.initState();
    for (final f in widget.fields) {
      _controllers[f.key] = TextEditingController();
    }
  }

  @override
  void dispose() {
    for (final c in _controllers.values) {
      c.dispose();
    }
    super.dispose();
  }

  void _submit() {
    final values = <String, String>{};
    for (final f in widget.fields) {
      values[f.key] = _controllers[f.key]?.text ?? '';
    }
    widget.onSubmit(values);
  }

  @override
  Widget build(BuildContext context) {
    final bottomInset = MediaQuery.of(context).viewInsets.bottom;
    return Padding(
      padding: EdgeInsets.fromLTRB(20, 8, 20, 20 + bottomInset),
      child: SingleChildScrollView(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(
              'Provide Secret',
              style: Theme.of(context).textTheme.titleMedium?.copyWith(fontWeight: FontWeight.w700),
            ),
            const SizedBox(height: 6),
            Text(widget.reason, style: Theme.of(context).textTheme.bodySmall),
            const SizedBox(height: 14),
            for (final f in widget.fields) ...[
              TextField(
                controller: _controllers[f.key],
                obscureText: true,
                autocorrect: false,
                enableSuggestions: false,
                decoration: InputDecoration(
                  labelText: f.label,
                  helperText: f.description,
                ),
              ),
              const SizedBox(height: 12),
            ],
            Row(
              mainAxisAlignment: MainAxisAlignment.end,
              children: [
                OutlinedButton(
                  onPressed: widget.onDecline,
                  child: const Text('Decline'),
                ),
                const SizedBox(width: 8),
                FilledButton(
                  onPressed: _submit,
                  child: const Text('Submit Secret'),
                ),
              ],
            ),
          ],
        ),
      ),
    );
  }
}
