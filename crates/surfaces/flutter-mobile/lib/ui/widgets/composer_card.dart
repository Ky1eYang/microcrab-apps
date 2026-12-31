import 'dart:async';

import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'context_usage_panel.dart';

import '../theme.dart';

/// 24dp rounded floating bottom composer card (v0.6.22 Sections 2.1 & 2.2).
///
/// Default collapsed state is a single compact row (~52dp):
///   [ TextField (grows up to 5 lines) ...   Context usage   ⋮  (↑/■) ]
///
/// Tapping `⋮` (`composer-expand-btn`) smoothly expands a full-width second row
/// via AnimatedSize (180ms) with 2 pills: Run Target and Model · Variant.
/// Sending a message or tapping `⋮` again collapses back to a single row.
class ComposerCard extends StatefulWidget {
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
    this.isChatOnly = true,
    this.targetLabel,
    this.modelLabel,
    this.hasNonDefaultVariant = false,
    this.compactMode = false,
    this.expanded = false,
    this.onExpandedChanged,
    this.onTapTarget,
    this.onTapModel,
    this.inlineNotice,
    this.pendingInteractionNotice,
    this.onTapPendingInteraction,
    this.onHeightChanged,
    this.statistics,
    this.showUsage = false,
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
  final bool isChatOnly;
  final String? targetLabel;
  final String? modelLabel;
  final bool hasNonDefaultVariant;
  final bool compactMode;
  final bool expanded;
  final ValueChanged<bool>? onExpandedChanged;
  final VoidCallback? onTapTarget;
  final VoidCallback? onTapModel;
  final Widget? inlineNotice;
  final String? pendingInteractionNotice;
  final VoidCallback? onTapPendingInteraction;
  final ValueChanged<double>? onHeightChanged;

  /// Latest session statistics (`statistics.updated`) for the token usage panel.
  final Map<String, dynamic>? statistics;

  /// Shows the context token usage pill directly in the primary composer row.
  final bool showUsage;

  @override
  State<ComposerCard> createState() => _ComposerCardState();
}

class _ComposerCardState extends State<ComposerCard> {
  void _triggerSend() {
    if (widget.expanded) {
      widget.onExpandedChanged?.call(false);
    }
    widget.onSend();
  }

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    final isDark = Theme.of(context).brightness == Brightness.dark;
    final baseCanSend = !widget.isReadOnly &&
        !widget.isSubmitting &&
        !widget.isRunning &&
        widget.isConnected;
    final hasOptions =
        widget.targetLabel != null || widget.modelLabel != null;

    final content = SafeArea(
      top: false,
      child: Padding(
        padding: const EdgeInsets.fromLTRB(12, 4, 12, 8),
        child: Center(
          child: ConstrainedBox(
            constraints: const BoxConstraints(maxWidth: 760),
            child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                if (widget.pendingInteractionNotice != null) ...[
                  GestureDetector(
                    onTap: widget.onTapPendingInteraction,
                    child: Container(
                      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 7),
                      margin: const EdgeInsets.only(bottom: 6),
                      decoration: BoxDecoration(
                        color: t.surface,
                        borderRadius: BorderRadius.circular(McRadius.sm),
                        border: Border.all(color: t.hairline),
                      ),
                      child: Row(
                        children: [
                          StatusDot(color: t.warning, size: 6),
                          const SizedBox(width: 8),
                          Expanded(
                            child: Text(
                              widget.pendingInteractionNotice!,
                              style: TextStyle(
                                fontSize: 12,
                                fontWeight: FontWeight.w500,
                                color: t.inkPrimary,
                              ),
                            ),
                          ),
                          Icon(Icons.arrow_upward, size: 14, color: t.inkSecondary),
                        ],
                      ),
                    ),
                  ),
                ],
                if (widget.inlineNotice != null) ...[
                  widget.inlineNotice!,
                  const SizedBox(height: 6),
                ],
                Container(
                  decoration: BoxDecoration(
                    color: t.surfaceRaised,
                    borderRadius: BorderRadius.circular(McRadius.lg),
                    border: Border.all(color: t.hairline),
                    boxShadow: isDark
                        ? const []
                        : const [
                            BoxShadow(
                              color: Color(0x0D000000),
                              blurRadius: 12,
                              offset: Offset(0, 2),
                            ),
                          ],
                  ),
                  child: Column(
                    mainAxisSize: MainAxisSize.min,
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: [
                      // Primary single row: [ TextField   Context usage   ⋮  (↑/■) ]
                      Padding(
                        padding: const EdgeInsets.fromLTRB(12, 6, 8, 6),
                        child: LayoutBuilder(
                          builder: (context, constraints) {
                            final availableWidth = constraints.maxWidth;
                            return Row(
                              crossAxisAlignment: CrossAxisAlignment.end,
                              children: [
                                Expanded(
                                  child: Padding(
                                    padding: const EdgeInsets.only(left: 4, bottom: 2),
                                    child: TextField(
                                      key: const Key('composer-field'),
                                      controller: widget.textController,
                                      focusNode: widget.focusNode,
                                      enabled: !widget.isReadOnly && !widget.isSubmitting,
                                      minLines: 1,
                                      maxLines: 5,
                                      textInputAction: TextInputAction.newline,
                                      onChanged: widget.onChanged,
                                      style: TextStyle(
                                        fontSize: 16,
                                        height: 1.4,
                                        color: t.inkPrimary,
                                      ),
                                      decoration: InputDecoration(
                                        hintText: widget.isReadOnly
                                            ? 'Read-only observer session'
                                            : 'Message MicroCrab…',
                                        hintStyle: TextStyle(
                                          fontSize: 16,
                                          color: t.inkTertiary,
                                        ),
                                        filled: false,
                                        border: InputBorder.none,
                                        enabledBorder: InputBorder.none,
                                        focusedBorder: InputBorder.none,
                                        disabledBorder: InputBorder.none,
                                        isCollapsed: true,
                                        contentPadding: const EdgeInsets.symmetric(vertical: 8),
                                      ),
                                    ),
                                  ),
                                ),
                                SizedBox(width: widget.showUsage ? 4 : 8),
                                if (widget.showUsage) ...[
                                  ConstrainedBox(
                                    constraints: BoxConstraints(
                                      maxWidth: (availableWidth * 0.35).clamp(0.0, 220.0).toDouble(),
                                    ),
                                    child: ContextUsagePill(
                                      statistics: widget.statistics,
                                      extendedLabel: !widget.compactMode && availableWidth >= 520,
                                      onTap: () => showContextUsagePanel(
                                        context,
                                        widget.statistics,
                                      ),
                                    ),
                                  ),
                                  const SizedBox(width: 4),
                                ],
                                if (hasOptions) ...[
                                  _ExpandOptionsButton(
                                    expanded: widget.expanded,
                                    onPressed: () =>
                                        widget.onExpandedChanged?.call(!widget.expanded),
                                  ),
                                  const SizedBox(width: 4),
                                ],
                                ValueListenableBuilder<TextEditingValue>(
                                  valueListenable: widget.textController,
                                  builder: (context, textValue, _) {
                                    final canSend =
                                        baseCanSend && textValue.text.trim().isNotEmpty;
                                    return _ComposerActionButton(
                                      isRunning: widget.isRunning,
                                      isSubmitting: widget.isSubmitting,
                                      canSend: canSend,
                                      onSend: () {
                                        unawaited(HapticFeedback.lightImpact());
                                        _triggerSend();
                                      },
                                      onStop: () {
                                        unawaited(HapticFeedback.mediumImpact());
                                        widget.onStop();
                                      },
                                    );
                                  },
                                ),
                              ],
                            );
                          },
                        ),
                      ),
                      // Expandable 2nd row: full-width Run Target + Model pills
                      AnimatedSize(
                        duration: const Duration(milliseconds: 180),
                        curve: Curves.easeOutCubic,
                        alignment: Alignment.topCenter,
                        child: widget.expanded && hasOptions
                            ? Padding(
                                key: const Key('composer-expanded-options-row'),
                                padding: const EdgeInsets.fromLTRB(12, 0, 12, 10),
                                child: LayoutBuilder(
                                  builder: (context, constraints) {
                                    final useCompact =
                                        widget.compactMode || constraints.maxWidth < 220;
                                    return SingleChildScrollView(
                                      scrollDirection: Axis.horizontal,
                                      child: Row(
                                        mainAxisSize: MainAxisSize.min,
                                        children: [
                                          if (widget.targetLabel != null)
                                            _ComposerPill(
                                              key: const Key('composer-target-pill'),
                                              label: widget.targetLabel!,
                                              icon: widget.isChatOnly
                                                  ? Icons.chat_bubble_outline_rounded
                                                  : Icons.folder_outlined,
                                              iconOnly: useCompact,
                                              maxTextWidth: 96,
                                              onTap: widget.onTapTarget,
                                            ),
                                          if (widget.targetLabel != null &&
                                              widget.modelLabel != null)
                                            const SizedBox(width: 6),
                                          if (widget.modelLabel != null)
                                            _ComposerPill(
                                              key: const Key('composer-model-pill'),
                                              label: widget.modelLabel!,
                                              maxTextWidth: 148,
                                              showVariantDot:
                                                  useCompact && widget.hasNonDefaultVariant,
                                              onTap: widget.onTapModel,
                                            ),
                                        ],
                                      ),
                                    );
                                  },
                                ),
                              )
                            : const SizedBox.shrink(),
                      ),
                    ],
                  ),
                ),
              ],
            ),
          ),
        ),
      ),
    );

    if (widget.onHeightChanged == null) return content;
    return _MeasureHeight(
      onHeightChanged: widget.onHeightChanged!,
      child: content,
    );
  }
}

class _ExpandOptionsButton extends StatelessWidget {
  const _ExpandOptionsButton({
    required this.expanded,
    required this.onPressed,
  });

  final bool expanded;
  final VoidCallback onPressed;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    return Semantics(
      button: true,
      label: expanded ? 'Hide chat options' : 'Show chat options',
      child: SizedBox(
        width: 40,
        height: 40,
        child: Center(
          child: Material(
            color: expanded ? t.surfacePressed : Colors.transparent,
            shape: const CircleBorder(),
            child: InkWell(
              key: const Key('composer-expand-btn'),
              onTap: onPressed,
              customBorder: const CircleBorder(),
              child: SizedBox(
                width: 36,
                height: 36,
                child: Icon(
                  Icons.more_vert,
                  size: 19,
                  color: expanded ? t.inkPrimary : t.inkSecondary,
                ),
              ),
            ),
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
    this.icon,
    this.iconOnly = false,
    this.maxTextWidth = 136,
    this.showVariantDot = false,
    this.onTap,
  });

  final String label;
  final IconData? icon;
  final bool iconOnly;
  final double maxTextWidth;
  final bool showVariantDot;
  final VoidCallback? onTap;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    return Material(
      color: t.surface,
      borderRadius: BorderRadius.circular(McRadius.pill),
      child: InkWell(
        onTap: onTap,
        borderRadius: BorderRadius.circular(McRadius.pill),
        child: Container(
          height: 32,
          padding: EdgeInsets.symmetric(horizontal: iconOnly ? 8 : 10),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              if (icon != null && iconOnly)
                Icon(icon, size: 15, color: t.inkSecondary)
              else ...[
                ConstrainedBox(
                  constraints: BoxConstraints(maxWidth: maxTextWidth),
                  child: Text(
                    label,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(
                      fontSize: 12,
                      fontWeight: FontWeight.w500,
                      color: t.inkSecondary,
                    ),
                  ),
                ),
                if (showVariantDot) ...[
                  const SizedBox(width: 4),
                  Container(
                    width: 4,
                    height: 4,
                    decoration: BoxDecoration(
                      color: t.inkSecondary,
                      shape: BoxShape.circle,
                    ),
                  ),
                ],
              ],
              if (onTap != null) ...[
                const SizedBox(width: 2),
                Icon(Icons.keyboard_arrow_down, size: 15, color: t.inkTertiary),
              ],
            ],
          ),
        ),
      ),
    );
  }
}

class _ComposerActionButton extends StatelessWidget {
  const _ComposerActionButton({
    required this.isRunning,
    required this.isSubmitting,
    required this.canSend,
    required this.onSend,
    required this.onStop,
  });

  final bool isRunning;
  final bool isSubmitting;
  final bool canSend;
  final VoidCallback onSend;
  final VoidCallback onStop;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);

    if (isRunning) {
      return SizedBox(
        width: 40,
        height: 40,
        child: Center(
          child: SizedBox(
            width: 36,
            height: 36,
            child: Material(
              color: t.actionFill,
              shape: const CircleBorder(),
              child: InkWell(
                key: const Key('chat-stop-button'),
                onTap: onStop,
                customBorder: const CircleBorder(),
                child: Center(
                  child: Icon(Icons.stop_rounded, size: 18, color: t.onActionFill),
                ),
              ),
            ),
          ),
        ),
      );
    }

    if (isSubmitting) {
      return SizedBox(
        width: 40,
        height: 40,
        child: Center(
          child: Container(
            width: 36,
            height: 36,
            decoration: BoxDecoration(
              color: t.surfacePressed,
              shape: BoxShape.circle,
            ),
            child: Center(
              child: SizedBox(
                width: 16,
                height: 16,
                child: CircularProgressIndicator(
                  strokeWidth: 2,
                  color: t.inkPrimary,
                ),
              ),
            ),
          ),
        ),
      );
    }

    return SizedBox(
      width: 40,
      height: 40,
      child: Center(
        child: SizedBox(
          width: 36,
          height: 36,
          child: Material(
            color: canSend ? t.actionFill : t.surfacePressed,
            shape: const CircleBorder(),
            child: InkWell(
              key: const Key('send-turn-button'),
              onTap: canSend ? onSend : null,
              customBorder: const CircleBorder(),
              child: Center(
                child: Icon(
                  Icons.arrow_upward_rounded,
                  size: 19,
                  color: canSend ? t.onActionFill : t.inkDisabled,
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class _MeasureHeight extends SingleChildRenderObjectWidget {
  const _MeasureHeight({
    required this.onHeightChanged,
    required super.child,
  });

  final ValueChanged<double> onHeightChanged;

  @override
  RenderObject createRenderObject(BuildContext context) =>
      _MeasureHeightRenderObject(onHeightChanged);

  @override
  void updateRenderObject(
    BuildContext context,
    covariant _MeasureHeightRenderObject renderObject,
  ) {
    renderObject.onHeightChanged = onHeightChanged;
  }
}

class _MeasureHeightRenderObject extends RenderProxyBox {
  _MeasureHeightRenderObject(this.onHeightChanged);

  ValueChanged<double> onHeightChanged;
  double? _lastHeight;

  @override
  void performLayout() {
    super.performLayout();
    final h = child?.size.height ?? 0;
    if (_lastHeight != h) {
      _lastHeight = h;
      WidgetsBinding.instance.addPostFrameCallback((_) {
        onHeightChanged(h);
      });
    }
  }
}
