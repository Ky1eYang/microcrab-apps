import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:microcrab_mobile/connected/context_usage.dart';
import 'package:microcrab_mobile/connected/session_reducer.dart';
import 'package:microcrab_mobile/ui/theme.dart';
import 'package:microcrab_mobile/ui/widgets/context_usage_panel.dart';

Map<String, dynamic> _stats({
  String freshness = 'current',
  String reason = '',
  int? input = 42000,
  int? window = 128000,
}) =>
    {
      'context': {
        'categories': {
          'system': 4000,
          'tools': 6000,
          'state': 1000,
          'user': 3000,
          'assistant': 5000,
          'tool_result': 1000,
          'framing': 0,
        },
      },
      'activity': {'turns': 3},
      'usage': {
        'aggregate': {'input_tokens': 90000, 'output_tokens': 5000, 'total_tokens': 95000},
        'aggregate_cache_hit_rate': 0.5,
      },
      'provider': {
        'latest_prompt': {
          'input_tokens': input,
          'freshness': freshness,
          'freshness_reason': reason,
        },
      },
      'model': {'context_window_tokens': window},
    };

void main() {
  group('context usage calculation (web 0.7.3 parity)', () {
    test('largest remainder allocation sums exactly to total', () {
      final out = allocateTokens(100, [1, 1, 1])!;
      expect(out.reduce((a, b) => a + b), 100);
      expect(out, [34, 33, 33]);
      expect(allocateTokens(10, [0, 0]), isNull);
      expect(allocateTokens(7, [3, 5]), [3, 4]);
    });

    test('groups use byte shares of measured prompt tokens', () {
      final s = ContextUsageSummary.fromStatistics(_stats());
      expect(s.used, 42000);
      expect(s.window, 128000);
      final groups = s.groups!;
      expect(groups.fold<int>(0, (a, g) => a + g.tokens), 42000);
      final byKey = {for (final g in groups) g.key: g.tokens};
      expect(byKey[ContextGroupKey.system], 8400);
      expect(byKey[ContextGroupKey.tools], 12600);
      expect(byKey[ContextGroupKey.conversation], 16800);
      expect(byKey[ContextGroupKey.toolResults], 4200);
      expect(byKey.containsKey(ContextGroupKey.framing), isFalse);
      expect(s.usedRatio, closeTo(42000 / 128000, 1e-9));
      expect(s.remaining, 86000);
      expect(s.remainingRatio, closeTo(1 - 42000 / 128000, 1e-9));
      expect(s.level, UsageLevel.normal);
      expect(s.pillLabel, '32.8%');
    });

    test('stale last-request measurement is usable, other stale is not', () {
      final last = ContextUsageSummary.fromStatistics(
          _stats(freshness: 'stale', reason: 'context_changed_since_request'));
      expect(last.used, 42000);
      expect(last.isStale, isTrue);
      final other = ContextUsageSummary.fromStatistics(_stats(freshness: 'stale', reason: 'other'));
      expect(other.used, isNull);
      final unknown = ContextUsageSummary.fromStatistics(_stats(freshness: 'unknown'));
      expect(unknown.used, isNull);
    });

    test('levels and formatting', () {
      expect(occupancyLevel(0.69), UsageLevel.normal);
      expect(occupancyLevel(0.7), UsageLevel.warn);
      expect(occupancyLevel(0.85), UsageLevel.critical);
      expect(occupancyLevel(1.01), UsageLevel.over);
      expect(formatTokensCompact(573), '573');
      expect(formatTokensCompact(1234), '1.2k');
      expect(formatTokensCompact(99949), '99.9k');
      expect(formatTokensCompact(120000), '120k');
      expect(formatTokensCompact(1234567), '1.2M');
      expect(formatPercent(0.0005), '<0.1%');
      expect(formatPercent(0), '0.0%');
      final over = ContextUsageSummary.fromStatistics(_stats(input: 130000));
      expect(over.over, isTrue);
      expect(over.overBy, 2000);
      expect(over.remaining, 0);
    });

    test('unknown window falls back to share of used', () {
      final s = ContextUsageSummary.fromStatistics(_stats(window: null));
      expect(s.window, isNull);
      expect(s.usedRatio, isNull);
      expect(s.pillLabel, '42k');
    });
  });

  group('statistics.updated storage', () {
    test('stores statistics payload and keeps it across unrelated events', () {
      const reducer = SessionStateReducer();
      var state = const SessionTranscriptState(sessionId: 's1');
      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'statistics.updated',
        'data': _stats(),
      });
      expect(state.statistics, isNotNull);
      expect(state.statistics!['model']['context_window_tokens'], 128000);
      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'audit.available',
        'data': <String, dynamic>{},
      });
      expect(state.statistics!['model']['context_window_tokens'], 128000);
      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'statistics.updated',
        'data': {'statistics': _stats(input: 1000)},
      });
      expect(state.statistics!['provider']['latest_prompt']['input_tokens'], 1000);
      expect(state.diagnosticEvents, isEmpty);
    });
  });

  testWidgets('panel shows used/window, remaining and breakdown', (tester) async {
    await tester.pumpWidget(MaterialApp(
      theme: ThemeData(extensions: const [McThemeTokens.light]),
      home: Scaffold(body: SingleChildScrollView(child: ContextUsagePanel(statistics: _stats()))),
    ));
    expect(find.byKey(const Key('context-usage-used')), findsOneWidget);
    expect(find.text('Remaining 86k · 67.2%'), findsOneWidget);
    expect(find.text('System prompt'), findsOneWidget);
    expect(find.text('Tool definitions'), findsOneWidget);
    expect(find.text('32.8%'), findsOneWidget);
  });

  testWidgets('panel empty state before first message', (tester) async {
    await tester.pumpWidget(MaterialApp(
      theme: ThemeData(extensions: const [McThemeTokens.light]),
      home: Scaffold(body: ContextUsagePanel(statistics: null)),
    ));
    expect(find.byKey(const Key('context-usage-empty')), findsOneWidget);
  });
}
