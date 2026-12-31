/// Context-window token usage estimation, ported from microcrab-web 0.7.3
/// `src/client/context-usage.ts` (plan 261227-5).
///
/// Each context part's share of the recorded context bytes is multiplied by the
/// actual prompt token usage returned by the provider, so the per-part values
/// are estimates that sum exactly to the measured usage.
library;

enum ContextGroupKey { system, tools, conversation, toolResults, framing }

extension ContextGroupKeyLabel on ContextGroupKey {
  String get label => switch (this) {
        ContextGroupKey.system => 'System prompt',
        ContextGroupKey.tools => 'Tool definitions',
        ContextGroupKey.conversation => 'Conversation',
        ContextGroupKey.toolResults => 'Tool results & state',
        ContextGroupKey.framing => 'Framing overhead',
      };
}

class ContextGroup {
  const ContextGroup({
    required this.key,
    required this.bytes,
    required this.tokens,
    required this.windowShare,
    required this.usedShare,
  });

  final ContextGroupKey key;
  final double bytes;
  final int tokens;

  /// tokens / window, null when the window is unknown.
  final double? windowShare;

  /// tokens / used.
  final double usedShare;
}

enum UsageLevel { normal, warn, critical, over }

bool _knownNumber(Object? v) => v is num && v.isFinite && v >= 0;

double _num(Object? v) => _knownNumber(v) ? (v as num).toDouble() : 0;

class PromptMeasurement {
  const PromptMeasurement({
    required this.isCurrent,
    required this.isLastRequest,
    required this.used,
  });

  final bool isCurrent;
  final bool isLastRequest;

  /// Usable prompt token count, or null when no usable measurement exists.
  final double? used;

  bool get isStale => isLastRequest;
}

/// Only a current measurement, or a stale one whose reason is
/// `context_changed_since_request` (last request), yields a usable value.
PromptMeasurement promptMeasurement(Object? prompt) {
  if (prompt is! Map) {
    return const PromptMeasurement(isCurrent: false, isLastRequest: false, used: null);
  }
  final measured = prompt['input_tokens'];
  final isCurrent = prompt['freshness'] == 'current' && _knownNumber(measured);
  final isLastRequest = prompt['freshness'] == 'stale' &&
      prompt['freshness_reason'] == 'context_changed_since_request' &&
      _knownNumber(measured);
  final used = isCurrent || isLastRequest ? (measured as num).toDouble() : null;
  return PromptMeasurement(isCurrent: isCurrent, isLastRequest: isLastRequest, used: used);
}

/// Window tokens: null or <= 0 is unknown.
double? knownWindow(Object? value) =>
    _knownNumber(value) && (value as num) > 0 ? value.toDouble() : null;

List<({ContextGroupKey key, double bytes})> groupBytes(Object? categories) {
  final c = categories is Map ? categories : const {};
  return [
    (key: ContextGroupKey.system, bytes: _num(c['system'])),
    (key: ContextGroupKey.tools, bytes: _num(c['tools'])),
    (key: ContextGroupKey.conversation, bytes: _num(c['user']) + _num(c['assistant'])),
    (key: ContextGroupKey.toolResults, bytes: _num(c['tool_result']) + _num(c['state'])),
    (key: ContextGroupKey.framing, bytes: _num(c['framing'])),
  ];
}

/// Largest remainder method: the result sums exactly to [total].
List<int>? allocateTokens(double total, List<double> bytes) {
  final sum = bytes.fold<double>(0, (a, b) => a + b);
  if (!(sum > 0) || !(total >= 0) || !total.isFinite) return null;
  final raw = bytes.map((b) => total * b / sum).toList();
  final out = raw.map((r) => r.floor()).toList();
  final left = total - out.fold<int>(0, (a, b) => a + b);
  final order = [
    for (var i = 0; i < raw.length; i++)
      (frac: raw[i] - raw[i].floor(), bytes: bytes[i], i: i),
  ]..sort((a, b) {
      final f = b.frac.compareTo(a.frac);
      if (f != 0) return f;
      final by = b.bytes.compareTo(a.bytes);
      if (by != 0) return by;
      return a.i.compareTo(b.i);
    });
  final steps = left.floor();
  for (var k = 0; k < steps && k < order.length; k++) {
    out[order[k].i] += 1;
  }
  return out;
}

List<ContextGroup>? buildGroups(Object? categories, double used, double? window) {
  final groups = groupBytes(categories);
  final alloc = allocateTokens(used, groups.map((g) => g.bytes).toList());
  if (alloc == null) return null;
  return [
    for (var i = 0; i < groups.length; i++)
      ContextGroup(
        key: groups[i].key,
        bytes: groups[i].bytes,
        tokens: alloc[i],
        windowShare: window != null ? alloc[i] / window : null,
        usedShare: used > 0 ? alloc[i] / used : 0,
      ),
  ].where((g) => g.tokens > 0).toList();
}

UsageLevel? occupancyLevel(double? ratio) {
  if (ratio == null || !ratio.isFinite) return null;
  if (ratio > 1) return UsageLevel.over;
  if (ratio >= 0.85) return UsageLevel.critical;
  if (ratio >= 0.7) return UsageLevel.warn;
  return UsageLevel.normal;
}

String _trimDotZero(String s) => s.endsWith('.0') ? s.substring(0, s.length - 2) : s;

/// Compact token format: 573, 1.2k, 12.4k, 100k, 1.2M, 1B.
String formatTokensCompact(num value) {
  final n = value.round();
  if (n < 1000) return n.toString();
  if (n < 99950) return '${_trimDotZero((n / 1e3).toStringAsFixed(1))}k';
  if (n < 999500) return '${(n / 1e3).round()}k';
  if (n < 999500000) return '${_trimDotZero((n / 1e6).toStringAsFixed(1))}M';
  return '${_trimDotZero((n / 1e9).toStringAsFixed(1))}B';
}

/// Percentage with one decimal; 0 < x < 0.1% renders "<0.1%".
String formatPercent(double ratio) {
  final pct = ratio * 100;
  if (pct > 0 && pct < 0.1) return '<0.1%';
  return '${pct.toStringAsFixed(1)}%';
}

/// View model computed from one `statistics` object.
class ContextUsageSummary {
  const ContextUsageSummary({
    required this.hasStatistics,
    required this.used,
    required this.isStale,
    required this.window,
    required this.groups,
    required this.turns,
    required this.totalInput,
    required this.totalOutput,
    required this.totalAll,
    required this.cacheHitRate,
  });

  factory ContextUsageSummary.fromStatistics(Map<String, dynamic>? stats) {
    if (stats == null) {
      return const ContextUsageSummary(
        hasStatistics: false,
        used: null,
        isStale: false,
        window: null,
        groups: null,
        turns: null,
        totalInput: null,
        totalOutput: null,
        totalAll: null,
        cacheHitRate: null,
      );
    }
    final provider = stats['provider'];
    final measurement = promptMeasurement(provider is Map ? provider['latest_prompt'] : null);
    final model = stats['model'];
    final window = knownWindow(model is Map ? model['context_window_tokens'] : null);
    final context = stats['context'];
    final used = measurement.used;
    final groups = used == null
        ? null
        : buildGroups(context is Map ? context['categories'] : null, used, window);
    final activity = stats['activity'];
    final usage = stats['usage'];
    final aggregate = usage is Map && usage['aggregate'] is Map ? usage['aggregate'] as Map : null;
    double? pick(Object? v) => _knownNumber(v) ? (v as num).toDouble() : null;
    double? rate = usage is Map ? pick(usage['aggregate_cache_hit_rate']) : null;
    if (rate == null && usage is Map && usage['aggregate_reported_cache'] is Map) {
      rate = pick((usage['aggregate_reported_cache'] as Map)['cache_hit_rate']);
    }
    return ContextUsageSummary(
      hasStatistics: true,
      used: used,
      isStale: measurement.isStale,
      window: window,
      groups: groups,
      turns: activity is Map ? pick(activity['turns']) : null,
      totalInput: aggregate == null ? null : pick(aggregate['input_tokens']),
      totalOutput: aggregate == null ? null : pick(aggregate['output_tokens']),
      totalAll: aggregate == null ? null : pick(aggregate['total_tokens']),
      cacheHitRate: rate,
    );
  }

  final bool hasStatistics;
  final double? used;
  final bool isStale;
  final double? window;
  final List<ContextGroup>? groups;
  final double? turns;
  final double? totalInput;
  final double? totalOutput;
  final double? totalAll;
  final double? cacheHitRate;

  double? get usedRatio => used != null && window != null ? used! / window! : null;
  UsageLevel? get level => occupancyLevel(usedRatio);
  bool get over => used != null && window != null && used! > window!;
  double? get remaining => window != null && used != null ? (window! - used!).clamp(0, double.infinity).toDouble() : null;
  double? get remainingRatio {
    final r = usedRatio;
    return r == null ? null : (1 - r).clamp(0, 1).toDouble();
  }

  double get overBy => over ? used! - window! : 0;

  /// Session already has activity, so a missing measurement is "unavailable"
  /// rather than "appears after the first message".
  bool get started => (turns ?? 0) > 0 || (totalInput ?? 0) > 0;

  /// Short label for the composer pill, e.g. "42.1%" or "12.4k".
  String? get pillLabel {
    if (used == null) return null;
    final r = usedRatio;
    return r != null ? formatPercent(r) : formatTokensCompact(used!);
  }
}
