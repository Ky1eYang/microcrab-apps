import 'dart:async';
import 'dart:convert';

import 'package:material_ui/material_ui.dart';

import '../../auth/server_profile.dart';
import '../../connected/app_controller.dart';
import '../../connected/models.dart';
import '../theme.dart';

/// Identifies a specific turn in the session transcript for Trace inspection.
class TraceTurnKey {
  const TraceTurnKey({required this.epoch, this.turn});

  final int epoch;
  final int? turn;

  String get label => turn != null ? 'Turn $turn' : 'Epoch $epoch';

  @override
  bool operator ==(Object other) =>
      other is TraceTurnKey && other.epoch == epoch && other.turn == turn;

  @override
  int get hashCode => Object.hash(epoch, turn);
}

/// Opens the Trace Inspector as a draggable 85%..100% BottomSheet (<760dp or bookHinge).
Future<void> showTraceInspectorSheet(
  BuildContext context, {
  required AppController controller,
  required String sessionId,
  TraceTurnKey? initialTurn,
}) {
  return showModalBottomSheet<void>(
    context: context,
    isScrollControlled: true,
    backgroundColor: Colors.transparent,
    builder: (ctx) {
      final t = McThemeTokens.of(ctx);
      return DraggableScrollableSheet(
        initialChildSize: 0.85,
        minChildSize: 0.5,
        maxChildSize: 0.96,
        expand: false,
        builder: (sheetCtx, scrollController) {
          return Container(
            key: const Key('trace-inspector-sheet'),
            decoration: BoxDecoration(
              color: t.drawer,
              borderRadius: const BorderRadius.vertical(top: Radius.circular(McRadius.lg)),
            ),
            child: Column(
              children: [
                const SizedBox(height: 8),
                Container(
                  width: 36,
                  height: 4,
                  decoration: BoxDecoration(
                    color: t.hairlineStrong,
                    borderRadius: BorderRadius.circular(2),
                  ),
                ),
                Expanded(
                  child: TraceInspectorView(
                    controller: controller,
                    sessionId: sessionId,
                    initialTurn: initialTurn,
                    scrollController: scrollController,
                    onClose: () => Navigator.of(sheetCtx).pop(),
                  ),
                ),
              ],
            ),
          );
        },
      );
    },
  );
}

/// Shared Trace Inspector body used both inside the mobile BottomSheet and
/// inside the >=760dp right-side Inspector panel (v0.6.22 Section 3).
class TraceInspectorView extends StatefulWidget {
  const TraceInspectorView({
    super.key,
    required this.controller,
    required this.sessionId,
    this.initialTurn,
    this.scrollController,
    required this.onClose,
  });

  final AppController controller;
  final String sessionId;
  final TraceTurnKey? initialTurn;
  final ScrollController? scrollController;
  final VoidCallback onClose;

  @override
  State<TraceInspectorView> createState() => _TraceInspectorViewState();
}

class _TraceInspectorViewState extends State<TraceInspectorView> {
  TraceTurnKey? _selectedTurn; // null = All turns
  bool _failedOnly = false;

  // Section 1: Observations / Thinking
  bool _loadingObs = true;
  String? _obsError;
  String _obsCoverage = 'available';
  int? _obsHighWater;
  String? _obsHistoryLineage;
  int _obsRequestGen = 0;
  final List<DisplayObservationRecord> _obsRecords = [];

  // Section 2: Tool Executions
  bool _loadingExec = true;
  String? _execError;
  int _execRequestGen = 0;
  List<ExecutionSnapshotItem> _executions = const [];
  final Map<String, String> _loadedExecResults = {};
  final Set<String> _loadingExecContentIds = {};

  // Section 3: Model Request Audit
  bool _loadingAudit = true;
  String? _auditError;
  AuditRequestsResponse? _auditResponse;

  int _lastExecVersion = 0;
  Timer? _liveThrottleTimer;

  @override
  void initState() {
    super.initState();
    _selectedTurn = widget.initialTurn ?? _availableTurns().lastOrNull;
    _lastExecVersion = widget.controller.transcript.executionsVersion;
    widget.controller.addListener(_onControllerChanged);
    _loadAll(resetObservations: true);
  }

  @override
  void didUpdateWidget(covariant TraceInspectorView oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.sessionId != widget.sessionId) {
      _obsRequestGen++;
      _execRequestGen++;
      _obsRecords.clear();
      _obsHighWater = null;
      _obsHistoryLineage = null;
      _executions = const [];
      _loadedExecResults.clear();
      _loadingExecContentIds.clear();
      _selectedTurn = widget.initialTurn ?? _availableTurns().lastOrNull;
      _loadAll(resetObservations: true);
    } else if (oldWidget.initialTurn != widget.initialTurn && widget.initialTurn != null) {
      _selectedTurn = widget.initialTurn;
      _loadAudit();
    }
  }

  @override
  void dispose() {
    _liveThrottleTimer?.cancel();
    widget.controller.removeListener(_onControllerChanged);
    super.dispose();
  }

  void _onControllerChanged() {
    if (!mounted) return;
    final transcript = widget.controller.transcript;
    final isRunning = widget.controller.selectedSession?.isRunning ?? false;
    if (isRunning && transcript.executionsVersion != _lastExecVersion) {
      _lastExecVersion = transcript.executionsVersion;
      _liveThrottleTimer ??= Timer(const Duration(seconds: 1), () {
        _liveThrottleTimer = null;
        if (!mounted) return;
        _loadObservations(incremental: true);
        _loadExecutions();
      });
    }
    setState(() {});
  }

  List<TraceTurnKey> _availableTurns() {
    final seen = <TraceTurnKey>{};
    final result = <TraceTurnKey>[];
    for (final msg in widget.controller.transcript.messages) {
      final pos = msg.position;
      if (pos != null) {
        final key = TraceTurnKey(epoch: pos.epoch ?? 0, turn: pos.turn);
        if (seen.add(key)) result.add(key);
      }
    }
    return result;
  }

  Set<String> _callIdsForTurn(TraceTurnKey? turn) {
    if (turn == null) return const {};
    final ids = <String>{};
    for (final msg in widget.controller.transcript.messages) {
      final pos = msg.position;
      if (pos != null &&
          (pos.epoch ?? 0) == turn.epoch &&
          (turn.turn == null || pos.turn == turn.turn)) {
        for (final tc in msg.toolCalls) {
          if (tc.id.isNotEmpty) ids.add(tc.id);
        }
      }
    }
    return ids;
  }

  Future<void> _loadAll({bool resetObservations = false}) async {
    await Future.wait([
      _loadObservations(incremental: !resetObservations),
      _loadExecutions(),
      _loadAudit(),
    ]);
  }

  Future<void> _loadObservations({bool incremental = false}) async {
    final reqSessionId = widget.sessionId;
    final reqGen = ++_obsRequestGen;
    final startLineage = widget.controller.transcript.historyLineage;
    final useIncremental =
        incremental && _obsHighWater != null && _obsHistoryLineage == startLineage;

    if (!useIncremental) {
      setState(() {
        _loadingObs = true;
        _obsError = null;
        _obsRecords.clear();
        _obsHighWater = null;
        _obsHistoryLineage = null;
      });
    }

    int? after = useIncremental ? _obsHighWater : null;
    int? frozenHighWater;
    String? frozenLineage = useIncremental ? _obsHistoryLineage : startLineage;
    String coverage = 'available';
    final collected = <DisplayObservationRecord>[];

    try {
      while (true) {
        final resp = await widget.controller.queryDisplayObservations(
          reqSessionId,
          after: after,
          highWater: frozenHighWater,
          limit: 200,
          historyLineage: frozenLineage,
        );
        if (!mounted || reqGen != _obsRequestGen || widget.sessionId != reqSessionId) {
          return;
        }
        final currentLineage = widget.controller.transcript.historyLineage;
        if (currentLineage != startLineage) {
          // Lineage changed while request was in flight; drop stale response.
          return;
        }
        if (frozenLineage != null &&
            resp.historyLineage != null &&
            resp.historyLineage!.isNotEmpty &&
            resp.historyLineage != frozenLineage) {
          // Server switched lineage mid-pagination; drop stale response.
          return;
        }

        frozenHighWater ??= resp.highWater;
        if (frozenLineage == null &&
            resp.historyLineage != null &&
            resp.historyLineage!.isNotEmpty) {
          frozenLineage = resp.historyLineage;
        }
        coverage = resp.coverage;
        collected.addAll(resp.records);

        final next = resp.nextCursor;
        if (next == null) break;
        // Continue through empty filtered pages while cursor progresses.
        if (after != null && next <= after) break;
        after = next;
      }

      if (!mounted || reqGen != _obsRequestGen || widget.sessionId != reqSessionId) {
        return;
      }
      setState(() {
        _loadingObs = false;
        _obsCoverage = coverage;
        if (useIncremental) {
          final existingSeq = {for (final r in _obsRecords) r.sequence};
          for (final rec in collected) {
            if (existingSeq.add(rec.sequence)) _obsRecords.add(rec);
          }
        } else {
          _obsRecords
            ..clear()
            ..addAll(collected);
        }
        // Advance high-water mark only after the final page succeeds.
        if (frozenHighWater != null) _obsHighWater = frozenHighWater;
        _obsHistoryLineage = frozenLineage;
      });
    } catch (e) {
      if (!mounted || reqGen != _obsRequestGen || widget.sessionId != reqSessionId) {
        return;
      }
      setState(() {
        _loadingObs = false;
        _obsError = friendlyErrorMessage(e, fallback: 'Failed to load thinking records.');
      });
    }
  }

  Future<void> _loadExecutions() async {
    final reqSessionId = widget.sessionId;
    final reqGen = ++_execRequestGen;
    setState(() {
      _loadingExec = _executions.isEmpty;
      _execError = null;
    });

    const maxRestarts = 2;
    try {
      for (var restart = 0; restart <= maxRestarts; restart++) {
        String? cursor;
        String? expectedRevision;
        final collected = <ExecutionSnapshotItem>[];
        var shouldRestart = false;

        while (true) {
          final ExecutionListResponse resp;
          try {
            resp = await widget.controller.listExecutions(
              reqSessionId,
              cursor: cursor,
              limit: 64,
              expectedRevision: expectedRevision,
            );
          } on ApiException catch (e) {
            if (!mounted || reqGen != _execRequestGen || widget.sessionId != reqSessionId) {
              return;
            }
            if (e.code == 'execution_history_changed' && restart < maxRestarts) {
              shouldRestart = true;
              break;
            }
            rethrow;
          }

          if (!mounted || reqGen != _execRequestGen || widget.sessionId != reqSessionId) {
            return;
          }

          if (expectedRevision == null) {
            expectedRevision = resp.rowsRevision;
          } else if (resp.rowsRevision != null && resp.rowsRevision != expectedRevision) {
            if (restart < maxRestarts) {
              shouldRestart = true;
              break;
            }
            throw const ApiException(
              statusCode: 409,
              code: 'execution_history_changed',
              message: 'Execution history changed while loading pages.',
              kind: AuthFailureKind.serverError,
              retryable: true,
            );
          }

          collected.addAll(resp.items);
          final next = resp.nextCursor;
          if (next == null || next.isEmpty || next == cursor) break;
          cursor = next;
        }

        if (shouldRestart) continue;

        if (!mounted || reqGen != _execRequestGen || widget.sessionId != reqSessionId) {
          return;
        }
        setState(() {
          _loadingExec = false;
          _executions = collected;
        });
        return;
      }
    } catch (e) {
      if (!mounted || reqGen != _execRequestGen || widget.sessionId != reqSessionId) {
        return;
      }
      setState(() {
        _loadingExec = false;
        _execError = friendlyErrorMessage(e, fallback: 'Failed to load tool executions.');
      });
    }
  }

  Future<void> _loadMoreExecutionContent(String executionId) async {
    if (_loadingExecContentIds.contains(executionId)) return;
    setState(() => _loadingExecContentIds.add(executionId));
    try {
      final data = await widget.controller.getExecutionContent(
        widget.sessionId,
        executionId,
        field: 'result',
      );
      if (!mounted) return;
      final content = (data['content'] ?? data['text'] ?? _formatDynamic(data)).toString();
      setState(() {
        _loadedExecResults[executionId] = content;
        _loadingExecContentIds.remove(executionId);
      });
    } catch (_) {
      if (!mounted) return;
      setState(() => _loadingExecContentIds.remove(executionId));
    }
  }

  Future<void> _loadAudit() async {
    final turn = _selectedTurn ?? _availableTurns().lastOrNull;
    setState(() {
      _loadingAudit = true;
      _auditError = null;
    });
    try {
      final resp = await widget.controller.queryAuditRequests(
        widget.sessionId,
        epoch: turn?.epoch ?? 0,
        turn: turn?.turn,
      );
      if (!mounted) return;
      setState(() {
        _loadingAudit = false;
        _auditResponse = resp;
      });
    } catch (e) {
      if (!mounted) return;
      final text = e.toString();
      final unavailable = text.contains('audit_unavailable') ||
          text.contains('audit query requires a position');
      setState(() {
        _loadingAudit = false;
        if (unavailable) {
          _auditError = null;
          _auditResponse = const AuditRequestsResponse(status: 'available', attempts: []);
        } else {
          _auditError = friendlyErrorMessage(e, fallback: 'Failed to load model requests.');
        }
      });
    }
  }

  List<_ReasoningSegment> _buildReasoningSegments() {
    final sorted = _obsRecords
        .where((r) => r.phase == 'reasoning_delta' && r.text.isNotEmpty)
        .toList()
      ..sort((a, b) => a.sequence.compareTo(b.sequence));

    final filtered = _selectedTurn == null
        ? sorted
        : sorted.where((r) {
            if (r.turn == null) return true;
            return r.turn == _selectedTurn!.turn &&
                (r.epoch == null || r.epoch == _selectedTurn!.epoch);
          });

    final byAttempt = <String, StringBuffer>{};
    final order = <String>[];
    for (final rec in filtered) {
      final key = rec.attemptId.isEmpty ? 'attempt-0' : rec.attemptId;
      if (!byAttempt.containsKey(key)) {
        byAttempt[key] = StringBuffer();
        order.add(key);
      }
      byAttempt[key]!.write(rec.text);
    }

    // Also include live streaming reasoning if active and not yet persisted.
    final liveReasoning = widget.controller.transcript.streamingPreview.reasoning;
    if (liveReasoning.isNotEmpty &&
        !byAttempt.values.any((b) => b.toString().contains(liveReasoning))) {
      final liveKey = widget.controller.transcript.streamingPreview.attemptId ?? 'live';
      byAttempt[liveKey] = StringBuffer(liveReasoning);
      if (!order.contains(liveKey)) order.add(liveKey);
    }

    return [
      for (final id in order)
        _ReasoningSegment(attemptId: id, text: byAttempt[id]!.toString().trim()),
    ].where((s) => s.text.isNotEmpty).toList();
  }

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    final turns = _availableTurns();
    final session = widget.controller.selectedSession;
    final defaultModelName = session?.modelSelection?.model ?? session?.model ?? 'Model';

    final turnCallIds = _callIdsForTurn(_selectedTurn);
    final visibleExecs = _executions.where((item) {
      if (_failedOnly && !item.isFailed) return false;
      if (_selectedTurn != null && turnCallIds.isNotEmpty && item.callId != null) {
        return turnCallIds.contains(item.callId);
      }
      return true;
    }).toList();

    final reasoningSegments = _failedOnly ? const <_ReasoningSegment>[] : _buildReasoningSegments();
    final auditAttempts = (_auditResponse?.attempts ?? const <AuditAttemptItem>[])
        .where((a) => !_failedOnly || a.isFailed)
        .toList();

    return Column(
      key: const Key('trace-inspector-view'),
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        // Top header: Trace + Refresh + Close
        Padding(
          padding: const EdgeInsets.fromLTRB(16, 8, 8, 4),
          child: Row(
            children: [
              Expanded(
                child: Text(
                  'Trace',
                  style: TextStyle(
                    fontSize: 16,
                    fontWeight: FontWeight.w600,
                    color: t.inkPrimary,
                  ),
                ),
              ),
              IconButton(
                key: const Key('trace-refresh-btn'),
                tooltip: 'Refresh trace',
                icon: Icon(Icons.refresh_rounded, size: 19, color: t.inkSecondary),
                onPressed: () => _loadAll(resetObservations: true),
              ),
              IconButton(
                key: const Key('trace-close-btn'),
                tooltip: 'Close trace',
                icon: Icon(Icons.close, size: 19, color: t.inkSecondary),
                onPressed: widget.onClose,
              ),
            ],
          ),
        ),

        // Turn selector + All/Failed text filter
        Padding(
          padding: const EdgeInsets.fromLTRB(16, 0, 16, 8),
          child: Row(
            children: [
              PopupMenuButton<TraceTurnKey?>(
                key: const Key('trace-turn-selector'),
                onSelected: (next) {
                  setState(() => _selectedTurn = next);
                  _loadAudit();
                },
                itemBuilder: (ctx) => [
                  const PopupMenuItem<TraceTurnKey?>(
                    value: null,
                    child: Text('All turns'),
                  ),
                  for (final tk in turns)
                    PopupMenuItem<TraceTurnKey?>(
                      value: tk,
                      child: Text(tk.label),
                    ),
                ],
                child: Padding(
                  padding: const EdgeInsets.symmetric(vertical: 4),
                  child: Row(
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      Text(
                        _selectedTurn?.label ?? 'All turns',
                        style: TextStyle(
                          fontSize: 13,
                          fontWeight: FontWeight.w500,
                          color: t.inkPrimary,
                        ),
                      ),
                      const SizedBox(width: 2),
                      Icon(Icons.keyboard_arrow_down, size: 16, color: t.inkSecondary),
                    ],
                  ),
                ),
              ),
              const Spacer(),
              _FilterTextButton(
                label: 'All',
                selected: !_failedOnly,
                onTap: () => setState(() => _failedOnly = false),
              ),
              Text(' · ', style: TextStyle(fontSize: 12, color: t.inkTertiary)),
              _FilterTextButton(
                label: 'Failed',
                selected: _failedOnly,
                onTap: () => setState(() => _failedOnly = true),
              ),
            ],
          ),
        ),
        Divider(height: 1, color: t.hairline),

        // 3 vertically stacked sections
        Expanded(
          child: ListView(
            controller: widget.scrollController,
            padding: const EdgeInsets.fromLTRB(16, 12, 16, 24),
            children: [
              if (widget.controller.transcript.diagnosticEvents.isNotEmpty) ...[
                _SectionTitle('Session diagnostics'),
                const SizedBox(height: 6),
                for (final diag in widget.controller.transcript.diagnosticEvents.reversed.take(15)) ...[
                  Container(
                    padding: const EdgeInsets.all(10),
                    decoration: BoxDecoration(
                      color: diag.isError ? t.danger.withValues(alpha: 0.08) : t.surface,
                      borderRadius: BorderRadius.circular(McRadius.sm),
                      border: Border.all(
                        color: diag.isError ? t.danger.withValues(alpha: 0.35) : t.hairline,
                      ),
                    ),
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Text(
                          '${diag.summary} [${diag.kind}]',
                          style: TextStyle(
                            fontSize: 12,
                            fontWeight: FontWeight.w600,
                            color: diag.isError ? t.danger : t.inkPrimary,
                          ),
                        ),
                        if (diag.detail != null && diag.detail!.isNotEmpty) ...[
                          const SizedBox(height: 3),
                          Text(
                            diag.detail!,
                            style: TextStyle(fontSize: 12, color: t.inkSecondary),
                          ),
                        ],
                      ],
                    ),
                  ),
                  const SizedBox(height: 6),
                ],
                const SizedBox(height: 6),
                Divider(height: 1, color: t.hairline),
                const SizedBox(height: 12),
              ],

              // Section 1: Thinking
              _SectionTitle('Thinking'),
              const SizedBox(height: 6),
              if (_loadingObs)
                _SectionSkeleton()
              else if (_obsError != null)
                _SectionError(
                  message: _obsError!,
                  onRetry: () => _loadObservations(incremental: false),
                )
              else if (_obsCoverage == 'unavailable' || _obsCoverage == 'missing')
                Text(
                  'No reasoning records available for this session.',
                  style: TextStyle(fontSize: 13, color: t.inkSecondary),
                )
              else if (reasoningSegments.isEmpty)
                Text(
                  'No reasoning in this turn.',
                  style: TextStyle(fontSize: 13, color: t.inkSecondary),
                )
              else
                for (final seg in reasoningSegments) ...[
                  _ReasoningBlock(text: seg.text),
                  const SizedBox(height: 8),
                ],

              const SizedBox(height: 12),
              Divider(height: 1, color: t.hairline),
              const SizedBox(height: 12),

              // Section 2: Tool Executions
              _SectionTitle('Tool executions'),
              const SizedBox(height: 6),
              if (_loadingExec)
                _SectionSkeleton()
              else if (_execError != null)
                _SectionError(
                  message: _execError!,
                  onRetry: _loadExecutions,
                )
              else if (visibleExecs.isEmpty)
                Text(
                  _failedOnly
                      ? 'No failed tool executions.'
                      : 'No tool executions in this turn.',
                  style: TextStyle(fontSize: 13, color: t.inkSecondary),
                )
              else
                for (final exec in visibleExecs)
                  _ExecutionTraceRow(
                    item: exec,
                    loadedFullResult: _loadedExecResults[exec.executionId],
                    loadingContent: _loadingExecContentIds.contains(exec.executionId),
                    onLoadMoreContent: () => _loadMoreExecutionContent(exec.executionId),
                  ),

              const SizedBox(height: 12),
              Divider(height: 1, color: t.hairline),
              const SizedBox(height: 12),

              // Section 3: Model Requests
              _SectionTitle('Model requests'),
              const SizedBox(height: 6),
              if (_loadingAudit)
                _SectionSkeleton()
              else if (_auditError != null)
                _SectionError(
                  message: _auditError!,
                  onRetry: _loadAudit,
                )
              else if (_auditResponse == null || _auditResponse!.isMissing)
                Text(
                  'No audit record retained for this request.',
                  style: TextStyle(fontSize: 13, color: t.inkSecondary),
                )
              else if (auditAttempts.isEmpty)
                Text(
                  _failedOnly
                      ? 'No failed model requests.'
                      : 'No model requests recorded yet',
                  style: TextStyle(fontSize: 13, color: t.inkSecondary),
                )
              else
                for (final attempt in auditAttempts)
                  _AuditAttemptRow(
                    attempt: attempt,
                    fallbackModelName: defaultModelName,
                  ),
            ],
          ),
        ),
      ],
    );
  }
}

class _ReasoningSegment {
  const _ReasoningSegment({required this.attemptId, required this.text});
  final String attemptId;
  final String text;
}

class _SectionTitle extends StatelessWidget {
  const _SectionTitle(this.title);
  final String title;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    return Text(
      title,
      style: TextStyle(
        fontSize: 12,
        fontWeight: FontWeight.w600,
        color: t.inkSecondary,
      ),
    );
  }
}

class _FilterTextButton extends StatelessWidget {
  const _FilterTextButton({
    required this.label,
    required this.selected,
    required this.onTap,
  });

  final String label;
  final bool selected;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    return GestureDetector(
      onTap: onTap,
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 4, vertical: 4),
        child: Text(
          label,
          style: TextStyle(
            fontSize: 13,
            fontWeight: selected ? FontWeight.w600 : FontWeight.w400,
            color: selected ? t.inkPrimary : t.inkSecondary,
          ),
        ),
      ),
    );
  }
}

class _SectionSkeleton extends StatelessWidget {
  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Container(
          height: 12,
          width: double.infinity,
          decoration: BoxDecoration(
            color: t.surfacePressed,
            borderRadius: BorderRadius.circular(4),
          ),
        ),
        const SizedBox(height: 8),
        Container(
          height: 12,
          width: 180,
          decoration: BoxDecoration(
            color: t.surfacePressed,
            borderRadius: BorderRadius.circular(4),
          ),
        ),
      ],
    );
  }
}

class _SectionError extends StatelessWidget {
  const _SectionError({required this.message, required this.onRetry});
  final String message;
  final VoidCallback onRetry;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    return Row(
      children: [
        Expanded(
          child: Text(
            message,
            style: TextStyle(fontSize: 13, color: t.danger),
          ),
        ),
        TextButton(
          onPressed: onRetry,
          child: const Text('Retry'),
        ),
      ],
    );
  }
}

class _ReasoningBlock extends StatefulWidget {
  const _ReasoningBlock({required this.text});
  final String text;

  @override
  State<_ReasoningBlock> createState() => _ReasoningBlockState();
}

class _ReasoningBlockState extends State<_ReasoningBlock> {
  bool _expanded = false;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    final lineCount = widget.text.split('\n').length;
    final needsToggle = lineCount > 3 || widget.text.length > 180;

    return Container(
      padding: const EdgeInsets.only(left: 10),
      decoration: BoxDecoration(
        border: Border(left: BorderSide(color: t.hairlineStrong, width: 2)),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Text(
            widget.text,
            maxLines: _expanded ? null : 3,
            overflow: _expanded ? TextOverflow.visible : TextOverflow.ellipsis,
            style: TextStyle(
              fontSize: 14,
              height: 22 / 14,
              color: t.inkSecondary,
            ),
          ),
          if (needsToggle)
            GestureDetector(
              onTap: () => setState(() => _expanded = !_expanded),
              child: Padding(
                padding: const EdgeInsets.only(top: 4),
                child: Text(
                  _expanded ? 'Show less' : 'Show more',
                  style: TextStyle(
                    fontSize: 12,
                    fontWeight: FontWeight.w500,
                    color: t.inkPrimary,
                  ),
                ),
              ),
            ),
        ],
      ),
    );
  }
}

class _ExecutionTraceRow extends StatefulWidget {
  const _ExecutionTraceRow({
    required this.item,
    this.loadedFullResult,
    required this.loadingContent,
    required this.onLoadMoreContent,
  });

  final ExecutionSnapshotItem item;
  final String? loadedFullResult;
  final bool loadingContent;
  final VoidCallback onLoadMoreContent;

  @override
  State<_ExecutionTraceRow> createState() => _ExecutionTraceRowState();
}

class _ExecutionTraceRowState extends State<_ExecutionTraceRow> {
  bool _expanded = false;
  bool _showAllOutput = false;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    final item = widget.item;
    final argsStr = _formatDynamic(item.arguments);
    final rawResult = widget.loadedFullResult ??
        _formatDynamic(item.result ?? item.output ?? item.failure);
    final resultLines = rawResult.isEmpty ? const <String>[] : rawResult.split('\n');
    final isTruncatedLines = resultLines.length > 8 && !_showAllOutput;
    final visibleResult = isTruncatedLines ? resultLines.take(8).join('\n') : rawResult;

    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 4),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          InkWell(
            onTap: () => setState(() => _expanded = !_expanded),
            borderRadius: BorderRadius.circular(McRadius.xs),
            child: Padding(
              padding: const EdgeInsets.symmetric(vertical: 6, horizontal: 2),
              child: Row(
                children: [
                  _buildStatusIcon(t, item),
                  const SizedBox(width: 8),
                  Expanded(
                    child: Text.rich(
                      TextSpan(
                        children: [
                          TextSpan(
                            text: item.displayTool,
                            style: TextStyle(
                              fontSize: 13.5,
                              fontWeight: FontWeight.w500,
                              color: t.inkPrimary,
                            ),
                          ),
                          if (argsStr.isNotEmpty)
                            TextSpan(
                              text: '  ${argsStr.replaceAll(RegExp(r"\s+"), " ")}',
                              style: TextStyle(
                                fontSize: 12.5,
                                color: t.inkTertiary,
                              ),
                            ),
                        ],
                      ),
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                    ),
                  ),
                  const SizedBox(width: 8),
                  Text(
                    item.isActive ? 'Running' : _formatDurationMs(item.elapsedMs),
                    style: TextStyle(fontSize: 12, color: t.inkTertiary),
                  ),
                  const SizedBox(width: 4),
                  Icon(
                    _expanded ? Icons.keyboard_arrow_up : Icons.keyboard_arrow_down,
                    size: 16,
                    color: t.inkTertiary,
                  ),
                ],
              ),
            ),
          ),
          if (_expanded)
            Container(
              margin: const EdgeInsets.only(left: 7, top: 2, bottom: 6),
              padding: const EdgeInsets.only(left: 12),
              decoration: BoxDecoration(
                border: Border(left: BorderSide(color: t.hairline, width: 1)),
              ),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  if (argsStr.isNotEmpty) ...[
                    Text('Arguments', style: TextStyle(fontSize: 11, color: t.inkTertiary)),
                    const SizedBox(height: 2),
                    SelectableText(
                      argsStr,
                      style: TextStyle(
                        fontSize: 13,
                        height: 20 / 13,
                        fontFamily: 'monospace',
                        fontFamilyFallback: kMonoFontFallback,
                        color: t.inkSecondary,
                      ),
                    ),
                    const SizedBox(height: 8),
                  ],
                  if (item.isFailed && item.failure != null) ...[
                    Text(
                      _formatDynamic(item.failure),
                      style: TextStyle(fontSize: 13, color: t.danger),
                    ),
                    const SizedBox(height: 6),
                  ],
                  if (visibleResult.isNotEmpty) ...[
                    Text('Output', style: TextStyle(fontSize: 11, color: t.inkTertiary)),
                    const SizedBox(height: 2),
                    SelectableText(
                      visibleResult,
                      style: TextStyle(
                        fontSize: 13,
                        height: 20 / 13,
                        fontFamily: 'monospace',
                        fontFamilyFallback: kMonoFontFallback,
                        color: t.inkSecondary,
                      ),
                    ),
                    if (isTruncatedLines)
                      GestureDetector(
                        onTap: () => setState(() => _showAllOutput = true),
                        child: Padding(
                          padding: const EdgeInsets.only(top: 4),
                          child: Text(
                            'Show all (${resultLines.length} lines)',
                            style: TextStyle(
                              fontSize: 12,
                              fontWeight: FontWeight.w500,
                              color: t.inkPrimary,
                            ),
                          ),
                        ),
                      ),
                  ],
                  if (item.resultAvailable && widget.loadedFullResult == null)
                    Padding(
                      padding: const EdgeInsets.only(top: 4),
                      child: GestureDetector(
                        onTap: widget.loadingContent ? null : widget.onLoadMoreContent,
                        child: Text(
                          widget.loadingContent ? 'Loading full output…' : 'Load full output',
                          style: TextStyle(
                            fontSize: 12,
                            fontWeight: FontWeight.w500,
                            color: t.inkPrimary,
                          ),
                        ),
                      ),
                    ),
                ],
              ),
            ),
        ],
      ),
    );
  }

  Widget _buildStatusIcon(McThemeTokens t, ExecutionSnapshotItem item) {
    if (item.isActive) {
      return SizedBox(
        width: 14,
        height: 14,
        child: CircularProgressIndicator(strokeWidth: 1.5, color: t.inkSecondary),
      );
    }
    if (item.isSucceeded) {
      return Icon(Icons.check_rounded, size: 15, color: t.success);
    }
    if (item.isFailed) {
      return Icon(Icons.close_rounded, size: 15, color: t.danger);
    }
    return Icon(Icons.do_not_disturb_alt_rounded, size: 14, color: t.inkSecondary);
  }
}

class _AuditAttemptRow extends StatefulWidget {
  const _AuditAttemptRow({
    required this.attempt,
    required this.fallbackModelName,
  });

  final AuditAttemptItem attempt;
  final String fallbackModelName;

  @override
  State<_AuditAttemptRow> createState() => _AuditAttemptRowState();
}

class _AuditAttemptRowState extends State<_AuditAttemptRow> {
  bool _expanded = false;
  bool _showRequest = false;
  bool _showResponse = false;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    final a = widget.attempt;
    final modelName = a.modelName ?? widget.fallbackModelName;
    final failed = a.isFailed;

    final tokenParts = <String>[];
    if (a.inputTokens != null) tokenParts.add('in ${a.inputTokens}');
    if (a.outputTokens != null) tokenParts.add('out ${a.outputTokens}');
    final tokenSummary = tokenParts.join(' / ');

    final timingParts = <String>[];
    if (a.firstTokenMs != null) timingParts.add('TTFT ${_formatDurationMs(a.firstTokenMs)}');
    if (a.generationMs != null) timingParts.add('gen ${_formatDurationMs(a.generationMs)}');

    final totalMs = (a.startedAtMs != null && a.endedAtMs != null && a.endedAtMs! >= a.startedAtMs!)
        ? a.endedAtMs! - a.startedAtMs!
        : null;

    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 4),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          InkWell(
            onTap: () => setState(() => _expanded = !_expanded),
            borderRadius: BorderRadius.circular(McRadius.xs),
            child: Padding(
              padding: const EdgeInsets.symmetric(vertical: 6, horizontal: 2),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Row(
                    children: [
                      Icon(
                        failed
                            ? Icons.close_rounded
                            : (a.completion == 'succeeded'
                                ? Icons.check_rounded
                                : Icons.schedule_rounded),
                        size: 15,
                        color: failed
                            ? t.danger
                            : (a.completion == 'succeeded' ? t.success : t.inkSecondary),
                      ),
                      const SizedBox(width: 8),
                      Expanded(
                        child: Text.rich(
                          TextSpan(
                            children: [
                              TextSpan(
                                text: modelName,
                                style: TextStyle(
                                  fontSize: 13.5,
                                  fontWeight: FontWeight.w500,
                                  color: t.inkPrimary,
                                ),
                              ),
                              if (a.responseStatus != null)
                                TextSpan(
                                  text: ' · ${a.responseStatus}',
                                  style: TextStyle(
                                    fontSize: 13,
                                    fontWeight: failed ? FontWeight.w600 : FontWeight.w400,
                                    color: failed ? t.danger : t.inkSecondary,
                                  ),
                                ),
                              if (tokenSummary.isNotEmpty)
                                TextSpan(
                                  text: ' · $tokenSummary',
                                  style: TextStyle(fontSize: 12.5, color: t.inkSecondary),
                                ),
                            ],
                          ),
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                        ),
                      ),
                      Icon(
                        _expanded ? Icons.keyboard_arrow_up : Icons.keyboard_arrow_down,
                        size: 16,
                        color: t.inkTertiary,
                      ),
                    ],
                  ),
                  if (timingParts.isNotEmpty)
                    Padding(
                      padding: const EdgeInsets.only(left: 23, top: 2),
                      child: Text(
                        timingParts.join(' · '),
                        style: TextStyle(fontSize: 12, color: t.inkTertiary),
                      ),
                    ),
                ],
              ),
            ),
          ),
          if (_expanded)
            Container(
              margin: const EdgeInsets.only(left: 7, top: 2, bottom: 6),
              padding: const EdgeInsets.only(left: 12),
              decoration: BoxDecoration(
                border: Border(left: BorderSide(color: t.hairline, width: 1)),
              ),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  if (totalMs != null) _kvRow(t, 'Total time', _formatDurationMs(totalMs)),
                  if (a.cacheReadTokens != null)
                    _kvRow(t, 'Cache read', '${a.cacheReadTokens}'),
                  if (a.cacheWriteTokens != null)
                    _kvRow(t, 'Cache write', '${a.cacheWriteTokens}'),
                  if (a.callId != null) _kvRow(t, 'Call ID', a.callId!),
                  if (a.sentRequest != null) ...[
                    const SizedBox(height: 6),
                    GestureDetector(
                      onTap: () => setState(() => _showRequest = !_showRequest),
                      child: Text(
                        _showRequest ? 'Hide request ▴' : 'Request payload ▾',
                        style: TextStyle(
                          fontSize: 12,
                          fontWeight: FontWeight.w500,
                          color: t.inkPrimary,
                        ),
                      ),
                    ),
                    if (_showRequest)
                      Padding(
                        padding: const EdgeInsets.only(top: 4),
                        child: SelectableText(
                          _formatDynamic(a.sentRequest),
                          style: TextStyle(
                            fontSize: 12,
                            fontFamily: 'monospace',
                            fontFamilyFallback: kMonoFontFallback,
                            color: t.inkSecondary,
                          ),
                        ),
                      ),
                  ],
                  if (a.responseRaw != null || a.response != null) ...[
                    const SizedBox(height: 6),
                    GestureDetector(
                      onTap: () => setState(() => _showResponse = !_showResponse),
                      child: Text(
                        _showResponse ? 'Hide response ▴' : 'Response payload ▾',
                        style: TextStyle(
                          fontSize: 12,
                          fontWeight: FontWeight.w500,
                          color: t.inkPrimary,
                        ),
                      ),
                    ),
                    if (_showResponse)
                      Padding(
                        padding: const EdgeInsets.only(top: 4),
                        child: SelectableText(
                          _formatDynamic(a.responseRaw ?? a.response),
                          style: TextStyle(
                            fontSize: 12,
                            fontFamily: 'monospace',
                            fontFamilyFallback: kMonoFontFallback,
                            color: t.inkSecondary,
                          ),
                        ),
                      ),
                  ],
                ],
              ),
            ),
        ],
      ),
    );
  }

  Widget _kvRow(McThemeTokens t, String k, String v) {
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 2),
      child: Row(
        children: [
          SizedBox(
            width: 88,
            child: Text(k, style: TextStyle(fontSize: 12, color: t.inkTertiary)),
          ),
          Expanded(
            child: Text(
              v,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: TextStyle(fontSize: 12, color: t.inkSecondary),
            ),
          ),
        ],
      ),
    );
  }
}

String _formatDurationMs(int? ms) {
  if (ms == null) return '';
  if (ms < 1000) return '${ms}ms';
  final secs = ms / 1000.0;
  if (secs < 60) return '${secs.toStringAsFixed(1)}s';
  final mins = secs ~/ 60;
  final rem = (secs % 60).round().toString().padLeft(2, '0');
  return '${mins}m ${rem}s';
}

String _formatDynamic(dynamic val) {
  if (val == null) return '';
  if (val is String) return val;
  try {
    return const JsonEncoder.withIndent('  ').convert(val);
  } catch (_) {
    return val.toString();
  }
}
