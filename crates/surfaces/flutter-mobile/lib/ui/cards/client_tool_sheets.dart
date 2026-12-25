import 'dart:async';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../../connected/models.dart';
import '../theme.dart';
import 'interaction_card_shell.dart';

/// Unified inline interactive card for `ask_user_question` and `request_secret`
/// (Section 5.5).
class ClientToolActionCard extends StatelessWidget {
  const ClientToolActionCard({
    super.key,
    required this.call,
    required this.canInteract,
    required this.onAnswerQuestion,
    required this.onSubmitSecret,
    required this.onDeclineSecret,
    this.errorText,
  });

  final ClientToolCall call;
  final bool canInteract;
  final Future<void> Function(bool dismissed, List<Map<String, dynamic>> answers)
      onAnswerQuestion;
  final Future<void> Function(Map<String, String> values) onSubmitSecret;
  final Future<void> Function() onDeclineSecret;
  final String? errorText;

  @override
  Widget build(BuildContext context) {
    if (call.isRequestSecret) {
      return _InlineSecretCard(
        call: call,
        canInteract: canInteract,
        onSubmitSecret: onSubmitSecret,
        onDeclineSecret: onDeclineSecret,
        errorText: errorText,
      );
    }
    return _InlineQuestionCard(
      call: call,
      canInteract: canInteract,
      onAnswerQuestion: onAnswerQuestion,
      errorText: errorText,
    );
  }
}

class _InlineQuestionCard extends StatefulWidget {
  const _InlineQuestionCard({
    required this.call,
    required this.canInteract,
    required this.onAnswerQuestion,
    this.errorText,
  });

  final ClientToolCall call;
  final bool canInteract;
  final Future<void> Function(bool dismissed, List<Map<String, dynamic>> answers)
      onAnswerQuestion;
  final String? errorText;

  @override
  State<_InlineQuestionCard> createState() => _InlineQuestionCardState();
}

class _InlineQuestionCardState extends State<_InlineQuestionCard> {
  final Map<String, Set<String>> _selected = {};
  final Map<String, TextEditingController> _customControllers = {};
  bool _submitting = false;

  @override
  void initState() {
    super.initState();
    for (final q in widget.call.questions) {
      _selected[q.id] = <String>{};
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

  bool get _hasAnyAnswer {
    for (final q in widget.call.questions) {
      if ((_selected[q.id]?.isNotEmpty ?? false) ||
          (_customControllers[q.id]?.text.trim().isNotEmpty ?? false)) {
        return true;
      }
    }
    return widget.call.questions.isEmpty;
  }

  void _toggleOption(QuestionItem q, String optionId) {
    if (!widget.canInteract || _submitting) return;
    setState(() {
      final set = _selected.putIfAbsent(q.id, () => <String>{});
      if (q.multiple) {
        if (!set.add(optionId)) set.remove(optionId);
      } else {
        set
          ..clear()
          ..add(optionId);
      }
    });
  }

  Future<void> _submit({required bool dismissed}) async {
    if (_submitting || !widget.canInteract) return;
    setState(() => _submitting = true);
    try {
      final answers = <Map<String, dynamic>>[];
      if (!dismissed) {
        for (final q in widget.call.questions) {
          final picked = _selected[q.id]?.toList() ?? const <String>[];
          final custom = _customControllers[q.id]?.text.trim() ?? '';
          answers.add({
            'id': q.id,
            'selected': picked,
            if (custom.isNotEmpty) 'custom': custom,
          });
        }
      }
      await widget.onAnswerQuestion(dismissed, answers);
      unawaited(HapticFeedback.lightImpact());
    } catch (_) {
      unawaited(HapticFeedback.heavyImpact());
    } finally {
      if (mounted) setState(() => _submitting = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    final questions = widget.call.questions;

    return InteractionCardShell(
      key: ValueKey('client-tool-card-${widget.call.invocationId}'),
      icon: Icons.help_outline_rounded,
      title: 'Your answer is needed',
      statusLabel: questions.length > 1 ? '${questions.length} questions' : 'Pending',
      isReadOnly: !widget.canInteract,
      errorText: widget.errorText,
      body: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          for (var i = 0; i < questions.length; i++) ...[
            if (i > 0) ...[
              const SizedBox(height: 12),
              Divider(height: 1, color: t.hairline),
              const SizedBox(height: 12),
            ],
            _buildQuestionBlock(questions[i], t),
          ],
        ],
      ),
      actions: [
        TextButton(
          key: ValueKey('question-skip-${widget.call.invocationId}'),
          onPressed: _submitting ? null : () => _submit(dismissed: true),
          child: const Text('Skip'),
        ),
        FilledButton(
          key: ValueKey('question-submit-${widget.call.invocationId}'),
          onPressed: _submitting || !_hasAnyAnswer ? null : () => _submit(dismissed: false),
          child: _submitting
              ? SizedBox(
                  width: 14,
                  height: 14,
                  child: CircularProgressIndicator(strokeWidth: 1.5, color: t.onActionFill),
                )
              : const Text('Submit'),
        ),
      ],
    );
  }

  Widget _buildQuestionBlock(QuestionItem q, McThemeTokens t) {
    final picked = _selected[q.id] ?? const <String>{};
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        if (q.header != null && q.header!.trim().isNotEmpty) ...[
          Text(
            q.header!.trim(),
            style: TextStyle(fontSize: 12, fontWeight: FontWeight.w500, color: t.inkSecondary),
          ),
          const SizedBox(height: 4),
        ],
        Text(
          q.question,
          style: TextStyle(fontSize: 15, height: 22 / 15, color: t.inkPrimary),
        ),
        const SizedBox(height: 8),
        for (final opt in q.options)
          InkWell(
            key: ValueKey('question-option-${q.id}-${opt.id}'),
            onTap: widget.canInteract ? () => _toggleOption(q, opt.id) : null,
            borderRadius: BorderRadius.circular(McRadius.sm),
            child: Container(
              constraints: const BoxConstraints(minHeight: 44),
              padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
              margin: const EdgeInsets.only(bottom: 4),
              decoration: BoxDecoration(
                color: picked.contains(opt.id) ? t.surfacePressed : Colors.transparent,
                borderRadius: BorderRadius.circular(McRadius.sm),
              ),
              child: Row(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Padding(
                    padding: const EdgeInsets.only(top: 2),
                    child: Icon(
                      q.multiple
                          ? (picked.contains(opt.id)
                              ? Icons.check_box
                              : Icons.check_box_outline_blank)
                          : (picked.contains(opt.id)
                              ? Icons.radio_button_checked
                              : Icons.radio_button_off),
                      size: 18,
                      color: picked.contains(opt.id) ? t.inkPrimary : t.inkTertiary,
                    ),
                  ),
                  const SizedBox(width: 10),
                  Expanded(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Row(
                          children: [
                            Expanded(
                              child: Text(
                                opt.label,
                                style: TextStyle(fontSize: 14, color: t.inkPrimary),
                              ),
                            ),
                            if (opt.recommended)
                              Text(
                                'Recommended',
                                style: TextStyle(
                                  fontSize: 12,
                                  color: t.inkSecondary,
                                  fontWeight: FontWeight.w500,
                                ),
                              ),
                          ],
                        ),
                        if (opt.description != null && opt.description!.trim().isNotEmpty) ...[
                          const SizedBox(height: 2),
                          Text(
                            opt.description!.trim(),
                            style: TextStyle(fontSize: 12, color: t.inkSecondary),
                          ),
                        ],
                      ],
                    ),
                  ),
                ],
              ),
            ),
          ),
        if (q.custom && widget.canInteract) ...[
          const SizedBox(height: 6),
          TextField(
            key: ValueKey('question-custom-${q.id}'),
            controller: _customControllers[q.id],
            enabled: !_submitting,
            onChanged: (_) => setState(() {}),
            decoration: const InputDecoration(hintText: 'Other…'),
            style: TextStyle(fontSize: 14, color: t.inkPrimary),
          ),
        ],
      ],
    );
  }
}

/// Inline secret entry card with background privacy mask via WidgetsBindingObserver.
class _InlineSecretCard extends StatefulWidget {
  const _InlineSecretCard({
    required this.call,
    required this.canInteract,
    required this.onSubmitSecret,
    required this.onDeclineSecret,
    this.errorText,
  });

  final ClientToolCall call;
  final bool canInteract;
  final Future<void> Function(Map<String, String> values) onSubmitSecret;
  final Future<void> Function() onDeclineSecret;
  final String? errorText;

  @override
  State<_InlineSecretCard> createState() => _InlineSecretCardState();
}

class _InlineSecretCardState extends State<_InlineSecretCard>
    with WidgetsBindingObserver {
  final Map<String, TextEditingController> _controllers = {};
  final Map<String, bool> _obscured = {};
  bool _submitting = false;
  bool _privacyMasked = false;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    for (final field in widget.call.secretFields) {
      _controllers[field.key] = TextEditingController();
      _obscured[field.key] = true;
    }
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    final shouldMask = state == AppLifecycleState.inactive ||
        state == AppLifecycleState.paused ||
        state == AppLifecycleState.hidden;
    if (shouldMask != _privacyMasked && mounted) {
      setState(() => _privacyMasked = shouldMask);
    }
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    for (final c in _controllers.values) {
      c.clear();
      c.dispose();
    }
    super.dispose();
  }

  bool get _allFilled =>
      widget.call.secretFields.isNotEmpty &&
      widget.call.secretFields.every((f) => (_controllers[f.key]?.text ?? '').isNotEmpty);

  Future<void> _submit() async {
    if (_submitting || !widget.canInteract || !_allFilled) return;
    setState(() => _submitting = true);
    try {
      final values = <String, String>{
        for (final f in widget.call.secretFields) f.key: _controllers[f.key]!.text,
      };
      await widget.onSubmitSecret(values);
      for (final c in _controllers.values) {
        c.clear();
      }
      unawaited(HapticFeedback.lightImpact());
    } catch (_) {
      unawaited(HapticFeedback.heavyImpact());
    } finally {
      if (mounted) setState(() => _submitting = false);
    }
  }

  Future<void> _decline() async {
    if (_submitting || !widget.canInteract) return;
    setState(() => _submitting = true);
    try {
      await widget.onDeclineSecret();
      unawaited(HapticFeedback.lightImpact());
    } catch (_) {
      unawaited(HapticFeedback.heavyImpact());
    } finally {
      if (mounted) setState(() => _submitting = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    return Stack(
      children: [
        InteractionCardShell(
          key: ValueKey('secret-card-${widget.call.invocationId}'),
          icon: Icons.key_outlined,
          title: 'Secret required',
          isReadOnly: !widget.canInteract,
          errorText: widget.errorText,
          body: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Text(
                widget.call.secretReason,
                style: TextStyle(fontSize: 14, height: 20 / 14, color: t.inkPrimary),
              ),
              const SizedBox(height: 12),
              for (final field in widget.call.secretFields) ...[
                Text(
                  field.label,
                  style: TextStyle(fontSize: 13, fontWeight: FontWeight.w500, color: t.inkPrimary),
                ),
                if (field.description != null && field.description!.trim().isNotEmpty) ...[
                  const SizedBox(height: 2),
                  Text(
                    field.description!.trim(),
                    style: TextStyle(fontSize: 12, color: t.inkSecondary),
                  ),
                ],
                const SizedBox(height: 6),
                TextField(
                  key: ValueKey('secret-field-${field.key}'),
                  controller: _controllers[field.key],
                  enabled: widget.canInteract && !_submitting,
                  obscureText: _obscured[field.key] ?? true,
                  autocorrect: false,
                  enableSuggestions: false,
                  onChanged: (_) => setState(() {}),
                  style: TextStyle(
                    fontFamily: 'monospace',
                    fontFamilyFallback: kMonoFontFallback,
                    fontSize: 14,
                    color: t.inkPrimary,
                  ),
                  decoration: InputDecoration(
                    hintText: 'Enter ${field.label}…',
                    suffixIcon: IconButton(
                      tooltip: (_obscured[field.key] ?? true) ? 'Show' : 'Hide',
                      icon: Icon(
                        (_obscured[field.key] ?? true)
                            ? Icons.visibility_outlined
                            : Icons.visibility_off_outlined,
                        size: 18,
                        color: t.inkTertiary,
                      ),
                      onPressed: () => setState(() {
                        _obscured[field.key] = !(_obscured[field.key] ?? true);
                      }),
                    ),
                  ),
                ),
                const SizedBox(height: 10),
              ],
              Text(
                'Secrets are submitted directly to the connected server and are not saved on this device.',
                style: TextStyle(fontSize: 12, color: t.inkSecondary),
              ),
            ],
          ),
          actions: [
            OutlinedButton(
              key: ValueKey('secret-decline-${widget.call.invocationId}'),
              onPressed: _submitting ? null : _decline,
              child: const Text('Decline'),
            ),
            FilledButton(
              key: ValueKey('secret-submit-${widget.call.invocationId}'),
              onPressed: _submitting || !_allFilled ? null : _submit,
              child: _submitting
                  ? SizedBox(
                      width: 14,
                      height: 14,
                      child: CircularProgressIndicator(strokeWidth: 1.5, color: t.onActionFill),
                    )
                  : const Text('Submit'),
            ),
          ],
        ),
        if (_privacyMasked)
          Positioned.fill(
            child: Container(
              key: const Key('secret-privacy-mask'),
              margin: const EdgeInsets.symmetric(vertical: 8),
              decoration: BoxDecoration(
                color: t.canvas,
                borderRadius: BorderRadius.circular(McRadius.md),
              ),
              child: Center(
                child: Icon(Icons.lock_outline, size: 28, color: t.inkSecondary),
              ),
            ),
          ),
      ],
    );
  }
}
