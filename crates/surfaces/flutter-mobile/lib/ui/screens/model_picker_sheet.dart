import 'package:material_ui/material_ui.dart';

import '../../connected/app_controller.dart';
import '../../connected/models.dart';
import '../theme.dart';

/// Opens the single-layer Model & Reasoning Variant picker BottomSheet
/// (v0.6.22 Sections 2.3 & 2.4).
Future<void> showModelPickerSheet(
  BuildContext context, {
  required AppController controller,
}) {
  return showModalBottomSheet<void>(
    context: context,
    isScrollControlled: true,
    showDragHandle: true,
    constraints: const BoxConstraints(maxWidth: 560),
    builder: (ctx) => ModelPickerSheet(controller: controller),
  );
}

class ModelPickerSheet extends StatefulWidget {
  const ModelPickerSheet({
    super.key,
    required this.controller,
  });

  final AppController controller;

  @override
  State<ModelPickerSheet> createState() => _ModelPickerSheetState();
}

class _ModelPickerSheetState extends State<ModelPickerSheet> {
  ModelSelection? _pendingSelection;
  ModelSelection? _initialSelection;
  bool _submitting = false;
  String? _inlineError;

  @override
  void initState() {
    super.initState();
    _initialSelection = widget.controller.effectiveModelSelection;
    _pendingSelection = _initialSelection;
    widget.controller.addListener(_onControllerChanged);
    // Loading notifies listeners immediately, which is not allowed while the
    // sheet is being mounted.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      widget.controller.loadModels(force: true);
    });
  }

  @override
  void dispose() {
    widget.controller.removeListener(_onControllerChanged);
    super.dispose();
  }

  void _onControllerChanged() {
    if (!mounted) return;
    if (_pendingSelection == null) {
      final eff = widget.controller.effectiveModelSelection;
      if (eff != null) {
        _initialSelection ??= eff;
        _pendingSelection = eff;
      }
    }
    setState(() {});
  }

  Future<void> _selectModelInDraft(ModelChoice choice, {String? variant}) async {
    final next = ModelSelection(
      providerId: choice.providerId,
      model: choice.id,
      variant: variant,
    );
    setState(() {
      _pendingSelection = next;
      _inlineError = null;
    });
    widget.controller.setDraftModelSelection(next);
    if (!choice.hasNonDefaultVariants && mounted) {
      Navigator.of(context).pop();
    }
  }

  void _selectModelInSession(ModelChoice choice) {
    final currentVariant = _pendingSelection?.providerId == choice.providerId &&
            _pendingSelection?.model == choice.id
        ? _pendingSelection?.normalizedVariant
        : null;
    final validVariant = currentVariant != null && choice.variants.contains(currentVariant)
        ? currentVariant
        : null;
    setState(() {
      _pendingSelection = ModelSelection(
        providerId: choice.providerId,
        model: choice.id,
        variant: validVariant,
      );
      _inlineError = null;
    });
  }

  void _selectVariant(String variant) {
    final current = _pendingSelection;
    if (current == null) return;
    final normalized = variant.toLowerCase() == 'default' ? null : variant;
    final next = ModelSelection(
      providerId: current.providerId,
      model: current.model,
      variant: normalized,
    );
    setState(() {
      _pendingSelection = next;
      _inlineError = null;
    });
    if (widget.controller.selectedSession == null) {
      widget.controller.setDraftModelSelection(next);
    }
  }

  Future<void> _applyToActiveSession() async {
    final selection = _pendingSelection;
    if (selection == null || _submitting) return;
    setState(() {
      _submitting = true;
      _inlineError = null;
    });
    final err = await widget.controller.updateSessionModel(selection);
    if (!mounted) return;
    if (err == null) {
      Navigator.of(context).pop();
    } else {
      // Roll back selection to prior value and display inline L1 error.
      setState(() {
        _submitting = false;
        _pendingSelection = _initialSelection ?? widget.controller.effectiveModelSelection;
        _inlineError = err;
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    final controller = widget.controller;
    final session = controller.selectedSession;
    final isDraft = session == null;
    final isRunning = session?.isRunning ?? false;
    final isReadOnly = session != null && !controller.transcript.canInteract;
    final catalog = controller.modelCatalog;
    final items = (catalog?.items ?? const <ModelChoice>[]).where((m) => !m.isDecisionModel).toList();
    final defaultSel = catalog?.defaultModelSelection;

    // Group items by provider_id preserving server order.
    final grouped = <String, List<ModelChoice>>{};
    for (final item in items) {
      grouped.putIfAbsent(item.providerId, () => <ModelChoice>[]).add(item);
    }

    final selectedChoice = catalog?.findChoice(_pendingSelection);
    final showVariants = selectedChoice != null && selectedChoice.hasNonDefaultVariants;
    final variants = selectedChoice?.variants ?? const <String>[];
    final activeVariant = _pendingSelection?.normalizedVariant ?? 'default';

    return ConstrainedBox(
      constraints: BoxConstraints(
        maxHeight: MediaQuery.of(context).size.height * 0.80,
      ),
      child: SafeArea(
        top: false,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            // Header
            Padding(
              padding: const EdgeInsets.fromLTRB(20, 0, 12, 8),
              child: Row(
                children: [
                  Expanded(
                    child: Text(
                      'Model',
                      style: TextStyle(
                        fontSize: 17,
                        fontWeight: FontWeight.w600,
                        color: t.inkPrimary,
                      ),
                    ),
                  ),
                  IconButton(
                    icon: Icon(Icons.close, size: 20, color: t.inkSecondary),
                    onPressed: () => Navigator.of(context).pop(),
                  ),
                ],
              ),
            ),
            Divider(height: 1, color: t.hairline),

            // Model list
            Flexible(
              child: controller.loadingModels && items.isEmpty
                  ? Padding(
                      padding: const EdgeInsets.all(24),
                      child: Center(
                        child: SizedBox(
                          width: 20,
                          height: 20,
                          child: CircularProgressIndicator(
                            strokeWidth: 2,
                            color: t.inkSecondary,
                          ),
                        ),
                      ),
                    )
                  : items.isEmpty
                      ? Padding(
                          padding: const EdgeInsets.all(24),
                          child: Text(
                            'No models available on this server.',
                            style: TextStyle(fontSize: 14, color: t.inkSecondary),
                          ),
                        )
                      : ListView(
                          shrinkWrap: true,
                          padding: const EdgeInsets.fromLTRB(16, 12, 16, 12),
                          children: [
                            for (final entry in grouped.entries) ...[
                              Padding(
                                padding: const EdgeInsets.fromLTRB(8, 8, 8, 6),
                                child: Text(
                                  entry.key.toUpperCase(),
                                  style: TextStyle(
                                    fontSize: 11,
                                    fontWeight: FontWeight.w600,
                                    letterSpacing: 0.6,
                                    color: t.inkSecondary,
                                  ),
                                ),
                              ),
                              for (final choice in entry.value)
                                _ModelRow(
                                  key: Key('model-choice-${choice.providerId}-${choice.id}'),
                                  choice: choice,
                                  selected: _pendingSelection?.providerId == choice.providerId &&
                                      _pendingSelection?.model == choice.id,
                                  isDefault: defaultSel != null &&
                                      defaultSel.providerId == choice.providerId &&
                                      defaultSel.model == choice.id,
                                  enabled: !_submitting && !isReadOnly,
                                  onTap: () {
                                    if (isDraft) {
                                      _selectModelInDraft(choice);
                                    } else {
                                      _selectModelInSession(choice);
                                    }
                                  },
                                ),
                              const SizedBox(height: 6),
                            ],
                          ],
                        ),
            ),

            // Dynamic reasoning variants segmented control
            if (showVariants) ...[
              Divider(height: 1, color: t.hairline),
              Padding(
                padding: const EdgeInsets.fromLTRB(20, 12, 20, 8),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(
                      'Reasoning',
                      style: TextStyle(
                        fontSize: 12,
                        fontWeight: FontWeight.w500,
                        color: t.inkSecondary,
                      ),
                    ),
                    const SizedBox(height: 8),
                    _VariantSegmentedControl(
                      variants: variants,
                      selectedVariant: activeVariant,
                      enabled: !_submitting && !isReadOnly,
                      onSelected: _selectVariant,
                    ),
                  ],
                ),
              ),
            ],

            // Status / error / Apply footer
            if (isRunning && !isDraft)
              Padding(
                padding: const EdgeInsets.fromLTRB(20, 4, 20, 8),
                child: Text(
                  'You can switch models after the response finishes.',
                  style: TextStyle(fontSize: 12, color: t.inkSecondary),
                ),
              ),
            if (_inlineError != null)
              Padding(
                padding: const EdgeInsets.fromLTRB(20, 4, 20, 8),
                child: Text(
                  _inlineError!,
                  key: const Key('model-picker-inline-error'),
                  style: TextStyle(fontSize: 13, color: t.danger),
                ),
              ),
            if (!isDraft && !isReadOnly)
              Padding(
                padding: const EdgeInsets.fromLTRB(20, 8, 20, 16),
                child: Row(
                  mainAxisAlignment: MainAxisAlignment.end,
                  children: [
                    FilledButton(
                      key: const Key('model-picker-apply-btn'),
                      onPressed: (isRunning || _submitting || _pendingSelection == null)
                          ? null
                          : _applyToActiveSession,
                      child: _submitting
                          ? SizedBox(
                              width: 16,
                              height: 16,
                              child: CircularProgressIndicator(
                                strokeWidth: 2,
                                color: t.onActionFill,
                              ),
                            )
                          : const Text('Apply'),
                    ),
                  ],
                ),
              )
            else
              const SizedBox(height: 12),
          ],
        ),
      ),
    );
  }
}

class _ModelRow extends StatelessWidget {
  const _ModelRow({
    super.key,
    required this.choice,
    required this.selected,
    required this.isDefault,
    required this.enabled,
    required this.onTap,
  });

  final ModelChoice choice;
  final bool selected;
  final bool isDefault;
  final bool enabled;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    return Material(
      color: selected ? t.surfacePressed : Colors.transparent,
      borderRadius: BorderRadius.circular(McRadius.sm),
      child: InkWell(
        onTap: enabled ? onTap : null,
        borderRadius: BorderRadius.circular(McRadius.sm),
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 11),
          child: Row(
            children: [
              Icon(
                selected ? Icons.radio_button_checked : Icons.radio_button_off,
                size: 18,
                color: selected ? t.inkPrimary : t.inkTertiary,
              ),
              const SizedBox(width: 10),
              Expanded(
                child: Text(
                  choice.name,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(
                    fontSize: 15,
                    fontWeight: selected ? FontWeight.w600 : FontWeight.w400,
                    color: enabled ? t.inkPrimary : t.inkDisabled,
                  ),
                ),
              ),
              if (isDefault) ...[
                const SizedBox(width: 8),
                Text(
                  'Default',
                  style: TextStyle(fontSize: 12, color: t.inkSecondary),
                ),
              ],
            ],
          ),
        ),
      ),
    );
  }
}

class _VariantSegmentedControl extends StatelessWidget {
  const _VariantSegmentedControl({
    required this.variants,
    required this.selectedVariant,
    required this.enabled,
    required this.onSelected,
  });

  final List<String> variants;
  final String selectedVariant;
  final bool enabled;
  final ValueChanged<String> onSelected;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    final scrollable = variants.length > 4;

    Widget buildSegment(String variant) {
      final isSelected = variant.toLowerCase() == selectedVariant.toLowerCase();
      final label = ModelSelection.formatVariantLabel(variant);
      final chip = GestureDetector(
        key: Key('model-variant-$variant'),
        onTap: enabled ? () => onSelected(variant) : null,
        child: AnimatedContainer(
          duration: const Duration(milliseconds: 140),
          height: 34,
          padding: const EdgeInsets.symmetric(horizontal: 14),
          decoration: BoxDecoration(
            color: isSelected ? t.actionFill : Colors.transparent,
            borderRadius: BorderRadius.circular(McRadius.pill),
          ),
          alignment: Alignment.center,
          child: Text(
            label,
            maxLines: 1,
            style: TextStyle(
              fontSize: 13,
              fontWeight: isSelected ? FontWeight.w600 : FontWeight.w400,
              color: isSelected
                  ? t.onActionFill
                  : (enabled ? t.inkSecondary : t.inkDisabled),
            ),
          ),
        ),
      );
      return scrollable ? chip : Expanded(child: chip);
    }

    final inner = Row(
      mainAxisSize: scrollable ? MainAxisSize.min : MainAxisSize.max,
      children: [for (final v in variants) buildSegment(v)],
    );

    return Container(
      height: 36,
      padding: const EdgeInsets.all(1),
      decoration: BoxDecoration(
        borderRadius: BorderRadius.circular(McRadius.pill),
        border: Border.all(color: t.hairline),
      ),
      child: scrollable
          ? SingleChildScrollView(scrollDirection: Axis.horizontal, child: inner)
          : inner,
    );
  }
}
