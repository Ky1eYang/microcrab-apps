import 'dart:math' as math;

import 'package:material_ui/material_ui.dart';

import '../../connected/context_usage.dart';
import '../theme.dart';

Map<ContextGroupKey, Color> _groupColors(McThemeTokens t) => {
      ContextGroupKey.system: t.ctxSystem,
      ContextGroupKey.tools: t.ctxTools,
      ContextGroupKey.conversation: t.ctxConversation,
      ContextGroupKey.toolResults: t.ctxToolResults,
      ContextGroupKey.framing: t.ctxFraming,
    };

String? _levelLabel(UsageLevel? level) => switch (level) {
      UsageLevel.warn => 'Near limit',
      UsageLevel.critical => 'Almost full',
      UsageLevel.over => 'Over window',
      _ => null,
    };

Color _levelColor(UsageLevel? level, McThemeTokens t) => switch (level) {
      UsageLevel.warn => t.warning,
      UsageLevel.critical || UsageLevel.over => t.danger,
      _ => t.inkPrimary,
    };

/// Opens the Context window token usage panel (mirrors the web 0.7.3 popover).
Future<void> showContextUsagePanel(
  BuildContext context,
  Map<String, dynamic>? statistics,
) {
  return showModalBottomSheet<void>(
    context: context,
    isScrollControlled: true,
    showDragHandle: true,
    constraints: const BoxConstraints(maxWidth: 560),
    builder: (ctx) => SafeArea(
      child: SingleChildScrollView(
        padding: const EdgeInsets.fromLTRB(20, 0, 20, 20),
        child: ContextUsagePanel(statistics: statistics),
      ),
    ),
  );
}

/// Compact pill shown directly in the composer's primary row.
class ContextUsagePill extends StatelessWidget {
  const ContextUsagePill({
    super.key,
    required this.statistics,
    required this.onTap,
    this.extendedLabel = false,
  });

  final Map<String, dynamic>? statistics;
  final VoidCallback onTap;

  /// Wider layouts have room to spell out "Context" before the value.
  final bool extendedLabel;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    final summary = ContextUsageSummary.fromStatistics(statistics);
    final label = summary.pillLabel;
    final color = _levelColor(summary.level, t);
    final level = _levelLabel(summary.level);
    final text = label == null
        ? 'Tokens'
        : extendedLabel
            ? 'Context $label'
            : label;
    final semanticValue = [label ?? 'Unavailable', ?level].join(', ');
    return Semantics(
      container: true,
      button: true,
      label: 'Context token usage',
      value: semanticValue,
      onTap: onTap,
      excludeSemantics: true,
      child: InkWell(
        key: const Key('composer-usage-pill'),
        borderRadius: BorderRadius.circular(McRadius.sm),
        onTap: onTap,
        child: SizedBox(
          height: 40,
          child: Center(
            widthFactor: 1,
            child: Container(
              padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 5),
              decoration: BoxDecoration(
                borderRadius: BorderRadius.circular(McRadius.sm),
                border: Border.all(color: t.hairline),
              ),
              child: FittedBox(
                fit: BoxFit.scaleDown,
                child: Row(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    Icon(
                      Icons.data_usage_rounded,
                      size: 14,
                      color: label == null ? t.inkTertiary : color,
                    ),
                    if (level != null) ...[
                      const SizedBox(width: 4),
                      StatusDot(
                        key: const Key('composer-usage-status-dot'),
                        color: color,
                        size: 6,
                      ),
                    ],
                    const SizedBox(width: 4),
                    Text(
                      text,
                      maxLines: 1,
                      style: TextStyle(
                        fontSize: 12,
                        fontWeight: FontWeight.w500,
                        fontFeatures: const [FontFeature.tabularFigures()],
                        color: label == null ? t.inkSecondary : color,
                      ),
                    ),
                  ],
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class ContextUsagePanel extends StatelessWidget {
  const ContextUsagePanel({super.key, required this.statistics});

  final Map<String, dynamic>? statistics;

  String _exact(double? v) {
    if (v == null) return '—';
    final n = v.round().toString();
    final buf = StringBuffer();
    for (var i = 0; i < n.length; i++) {
      if (i > 0 && (n.length - i) % 3 == 0) buf.write(',');
      buf.write(n[i]);
    }
    return buf.toString();
  }

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    final s = ContextUsageSummary.fromStatistics(statistics);
    final ratio = s.usedRatio;
    final levelColor = _levelColor(s.level, t);

    final children = <Widget>[
      Row(
        children: [
          Text(
            'Context window',
            key: const Key('context-usage-title'),
            style: TextStyle(fontSize: 16, fontWeight: FontWeight.w600, color: t.inkPrimary),
          ),
          const SizedBox(width: 8),
          Expanded(
            child: Wrap(
              alignment: WrapAlignment.end,
              crossAxisAlignment: WrapCrossAlignment.center,
              spacing: 8,
              runSpacing: 4,
              children: [
                if (s.isStale)
                  Row(
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      StatusDot(
                        key: const Key('context-usage-stale-dot'),
                        color: t.warning,
                        size: 6,
                      ),
                      const SizedBox(width: 4),
                      Flexible(
                        child: Text(
                          'Changed since last request',
                          style: TextStyle(fontSize: 12, color: t.inkSecondary),
                        ),
                      ),
                    ],
                  ),
                if (_levelLabel(s.level) != null)
                  Text(
                    _levelLabel(s.level)!,
                    key: const Key('context-usage-level'),
                    style: TextStyle(
                      fontSize: 11,
                      fontWeight: FontWeight.w500,
                      color: s.level == UsageLevel.warn ? t.warning : t.danger,
                    ),
                  ),
              ],
            ),
          ),
        ],
      ),
      const SizedBox(height: 12),
      Divider(key: const Key('context-usage-header-divider'), height: 1, color: t.hairline),
      const SizedBox(height: 12),
    ];

    if (s.used == null) {
      if (s.window != null) {
        children.add(Text('Window ${formatTokensCompact(s.window!)}',
            style: TextStyle(fontSize: 13, color: t.inkSecondary)));
        children.add(const SizedBox(height: 8));
      }
      children.add(Container(
        height: 10,
        decoration: BoxDecoration(color: t.surfacePressed, borderRadius: BorderRadius.circular(5)),
      ));
      children.add(const SizedBox(height: 8));
      children.add(Text(
        s.started ? 'No context usage available yet' : 'Context usage appears after the first message',
        key: const Key('context-usage-empty'),
        style: TextStyle(fontSize: 13, color: t.inkSecondary),
      ));
    } else {
      children.add(Row(
        crossAxisAlignment: CrossAxisAlignment.end,
        children: [
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(s.isStale ? 'Used (last request)' : 'Used',
                    style: TextStyle(fontSize: 12, color: t.inkSecondary)),
                Text.rich(
                  TextSpan(children: [
                    TextSpan(
                      text: formatTokensCompact(s.used!),
                      style: TextStyle(fontSize: 24, fontWeight: FontWeight.w600, color: t.inkPrimary),
                    ),
                    if (s.window != null)
                      TextSpan(
                        text: ' / ${formatTokensCompact(s.window!)}',
                        style: TextStyle(fontSize: 15, color: t.inkSecondary),
                      ),
                  ]),
                  key: const Key('context-usage-used'),
                ),
              ],
            ),
          ),
          if (ratio != null)
            Column(
              crossAxisAlignment: CrossAxisAlignment.end,
              children: [
                Text('Usage', style: TextStyle(fontSize: 12, color: t.inkSecondary)),
                Text(formatPercent(ratio),
                    key: const Key('context-usage-occupancy'),
                    style: TextStyle(fontSize: 20, fontWeight: FontWeight.w600, color: levelColor)),
              ],
            ),
        ],
      ));
      children.add(const SizedBox(height: 10));
      children.add(_bar(s, t));
      children.add(const SizedBox(height: 8));
      if (s.window == null) {
        children.add(Text('This model does not report a context window',
            style: TextStyle(fontSize: 12, color: t.inkSecondary)));
      } else if (s.over) {
        children.add(Text('Over window by ${formatTokensCompact(s.overBy)}',
            key: const Key('context-usage-remaining'),
            style: TextStyle(fontSize: 13, color: levelColor)));
      } else if (s.remaining != null && s.remainingRatio != null) {
        children.add(Text(
          'Remaining ${formatTokensCompact(s.remaining!)} · ${formatPercent(s.remainingRatio!)}',
          key: const Key('context-usage-remaining'),
          style: TextStyle(fontSize: 13, color: levelColor),
        ));
      }
      final groups = s.groups;
      children.add(const SizedBox(height: 14));
      if (groups == null) {
        children.add(Text('No breakdown available', style: TextStyle(fontSize: 13, color: t.inkSecondary)));
      } else {
        final shareOfUsed = s.window == null || s.over;
        children.add(Row(
          children: [
            Expanded(child: Text('Breakdown', style: TextStyle(fontSize: 12, fontWeight: FontWeight.w600, color: t.inkSecondary))),
            Text(shareOfUsed ? 'of used' : 'of window', style: TextStyle(fontSize: 11, color: t.inkTertiary)),
          ],
        ));
        children.add(const SizedBox(height: 6));
        for (final g in groups) {
          final share = shareOfUsed ? g.usedShare : (g.windowShare ?? 0);
          children.add(Padding(
            padding: const EdgeInsets.symmetric(vertical: 3),
            child: Row(
              children: [
                Container(key: ValueKey('context-usage-dot-${g.key.name}'), width: 8, height: 8, decoration: BoxDecoration(color: _groupColors(t)[g.key], shape: BoxShape.circle)),
                const SizedBox(width: 8),
                Expanded(child: Text(g.key.label, style: TextStyle(fontSize: 13, color: t.inkPrimary))),
                Text('~${formatTokensCompact(g.tokens)}', style: TextStyle(fontSize: 13, color: t.inkPrimary)),
                const SizedBox(width: 10),
                SizedBox(
                  width: 52,
                  child: Text(formatPercent(share), textAlign: TextAlign.right, style: TextStyle(fontSize: 12, color: t.inkSecondary)),
                ),
              ],
            ),
          ));
        }
        children.add(const SizedBox(height: 6));
        children.add(Text(
          s.isStale
              ? "Estimated from each part's share of current context bytes; content changed after the last request, so values may differ"
              : "Estimated from each part's share of current context bytes",
          style: TextStyle(fontSize: 11.5, color: t.inkTertiary),
        ));
      }
    }

    children.add(const SizedBox(height: 16));
    children.add(Divider(height: 1, color: t.hairline));
    children.add(const SizedBox(height: 12));
    children.add(Text('Session total · incl. child sessions',
        style: TextStyle(fontSize: 13, fontWeight: FontWeight.w600, color: t.inkPrimary)));
    children.add(const SizedBox(height: 8));
    Widget cell(String label, String value) => Expanded(
          child: Row(
            mainAxisAlignment: MainAxisAlignment.spaceBetween,
            children: [
              Flexible(child: Text(label, style: TextStyle(fontSize: 11.5, color: t.inkTertiary))),
              const SizedBox(width: 4),
              Text(
                value,
                textAlign: TextAlign.right,
                style: TextStyle(
                  fontSize: 14,
                  fontWeight: FontWeight.w500,
                  color: t.inkPrimary,
                  fontFeatures: const [FontFeature.tabularFigures()],
                ),
              ),
            ],
          ),
        );
    children.add(Row(children: [
      cell('Cache hit rate', s.cacheHitRate == null ? '—' : formatPercent(s.cacheHitRate!)),
      const SizedBox(width: 16),
      cell('Input', _exact(s.totalInput)),
    ]));
    children.add(const SizedBox(height: 8));
    children.add(Row(children: [
      cell('Output', _exact(s.totalOutput)),
      const SizedBox(width: 16),
      cell('Total', _exact(s.totalAll)),
    ]));

    return Column(
      key: const Key('context-usage-panel'),
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: children,
    );
  }

  Widget _bar(ContextUsageSummary s, McThemeTokens t) {
    final groups = s.groups;
    final ratio = s.usedRatio;
    final shareOfUsed = s.window == null || s.over;
    final colors = _groupColors(t);

    Widget content;
    if (groups != null) {
      final parts = <({ContextGroupKey key, double share})>[];
      for (final g in groups) {
        final share = shareOfUsed ? g.usedShare : (g.windowShare ?? 0);
        if (share > 0) parts.add((key: g.key, share: share));
      }
      content = LayoutBuilder(
        builder: (context, constraints) {
          if (parts.isEmpty) return const SizedBox.shrink();
          final width = constraints.maxWidth;
          final gapCount = parts.length - 1;
          final gapTotal = gapCount * 1.0;
          final fraction = shareOfUsed ? 1.0 : (ratio ?? 0).clamp(0.0, 1.0).toDouble();
          final target = math.max(width * fraction, math.min(width, parts.length * 2.0 + gapTotal));
          final available = math.max(0.0, target - gapTotal);
          final widths = List<double>.filled(parts.length, 0);
          var active = List<int>.generate(parts.length, (i) => i);
          var remaining = available;
          while (active.isNotEmpty) {
            final total = active.fold<double>(0, (sum, i) => sum + parts[i].share);
            for (final i in active) {
              widths[i] = total > 0 ? remaining * parts[i].share / total : 0;
            }
            final small = active.where((i) => widths[i] < 2).toList();
            if (small.isEmpty) break;
            for (final i in small) {
              widths[i] = 2;
              remaining = math.max(0.0, remaining - 2);
            }
            active = active.where((i) => !small.contains(i)).toList();
          }
          return Row(
            children: [
              for (var i = 0; i < parts.length; i++) ...[
                if (i > 0)
                  SizedBox(
                    key: ValueKey('context-usage-gap-$i'),
                    width: 1,
                    height: 10,
                    child: ColoredBox(color: t.surfaceRaised),
                  ),
                SizedBox(
                  key: ValueKey('context-usage-segment-${parts[i].key.name}'),
                  width: widths[i],
                  height: 10,
                  child: ColoredBox(color: colors[parts[i].key]!),
                ),
              ],
            ],
          );
        },
      );
    } else {
      final segments = <Widget>[];
      if (ratio != null) {
        final used = (ratio.clamp(0, 1) * 10000).round();
        if (used > 0) segments.add(Expanded(flex: used, child: Container(color: _levelColor(s.level, t))));
        if (used < 10000) segments.add(Expanded(flex: 10000 - used, child: const SizedBox.shrink()));
      }
      content = segments.isEmpty ? const SizedBox.shrink() : Row(children: segments);
    }
    return ClipRRect(
      borderRadius: BorderRadius.circular(5),
      child: Container(
        height: 10,
        color: t.surfacePressed,
        child: content,
      ),
    );
  }
}
