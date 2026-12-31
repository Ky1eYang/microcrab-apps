import 'package:material_ui/material_ui.dart';

import '../../connected/context_usage.dart';
import '../theme.dart';

const _groupColors = <ContextGroupKey, Color>{
  ContextGroupKey.system: Color(0xFF6366F1),
  ContextGroupKey.tools: Color(0xFF0EA5E9),
  ContextGroupKey.conversation: Color(0xFF10B981),
  ContextGroupKey.toolResults: Color(0xFFF59E0B),
  ContextGroupKey.framing: Color(0xFF94A3B8),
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
    builder: (ctx) => SafeArea(
      child: SingleChildScrollView(
        padding: const EdgeInsets.fromLTRB(20, 0, 20, 20),
        child: ContextUsagePanel(statistics: statistics),
      ),
    ),
  );
}

/// Compact pill shown in the composer options row.
class ContextUsagePill extends StatelessWidget {
  const ContextUsagePill({super.key, required this.statistics, required this.onTap});

  final Map<String, dynamic>? statistics;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    final summary = ContextUsageSummary.fromStatistics(statistics);
    final label = summary.pillLabel;
    final color = _levelColor(summary.level, t);
    return Semantics(
      button: true,
      label: 'Context token usage',
      child: InkWell(
        key: const Key('composer-usage-pill'),
        borderRadius: BorderRadius.circular(McRadius.sm),
        onTap: onTap,
        child: Container(
          padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 5),
          decoration: BoxDecoration(
            borderRadius: BorderRadius.circular(McRadius.sm),
            border: Border.all(color: t.hairline),
          ),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Icon(Icons.data_usage_rounded, size: 14, color: label == null ? t.inkTertiary : color),
              const SizedBox(width: 5),
              Text(
                label ?? 'Tokens',
                style: TextStyle(fontSize: 12, fontWeight: FontWeight.w500, color: label == null ? t.inkSecondary : color),
              ),
            ],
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
          Expanded(
            child: Text(
              'Context window',
              key: const Key('context-usage-title'),
              style: TextStyle(fontSize: 16, fontWeight: FontWeight.w600, color: t.inkPrimary),
            ),
          ),
          if (s.isStale)
            Text('May be outdated', style: TextStyle(fontSize: 12, color: t.warning)),
        ],
      ),
      const SizedBox(height: 14),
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
            Expanded(child: Text('Breakdown', style: TextStyle(fontSize: 13, fontWeight: FontWeight.w600, color: t.inkPrimary))),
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
                Container(width: 10, height: 10, decoration: BoxDecoration(color: _groupColors[g.key], borderRadius: BorderRadius.circular(2))),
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
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Text(label, style: TextStyle(fontSize: 11.5, color: t.inkSecondary)),
              Text(value, style: TextStyle(fontSize: 14, fontWeight: FontWeight.w500, color: t.inkPrimary)),
            ],
          ),
        );
    children.add(Row(children: [
      cell('Cache hit rate', s.cacheHitRate == null ? '—' : formatPercent(s.cacheHitRate!)),
      cell('Input', _exact(s.totalInput)),
    ]));
    children.add(const SizedBox(height: 8));
    children.add(Row(children: [
      cell('Output', _exact(s.totalOutput)),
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
    final segments = <Widget>[];
    if (groups != null) {
      for (final g in groups) {
        final share = shareOfUsed ? g.usedShare : (g.windowShare ?? 0);
        final flex = (share * 10000).round();
        if (flex <= 0) continue;
        segments.add(Expanded(flex: flex, child: Container(color: _groupColors[g.key])));
      }
      if (!shareOfUsed && ratio != null && ratio < 1) {
        final rest = ((1 - ratio) * 10000).round();
        if (rest > 0) segments.add(Expanded(flex: rest, child: const SizedBox.shrink()));
      }
    } else if (ratio != null) {
      final used = (ratio.clamp(0, 1) * 10000).round();
      if (used > 0) segments.add(Expanded(flex: used, child: Container(color: _levelColor(s.level, t))));
      if (used < 10000) segments.add(Expanded(flex: 10000 - used, child: const SizedBox.shrink()));
    }
    return ClipRRect(
      borderRadius: BorderRadius.circular(5),
      child: Container(
        height: 10,
        color: t.surfacePressed,
        child: segments.isEmpty ? null : Row(children: segments),
      ),
    );
  }
}
