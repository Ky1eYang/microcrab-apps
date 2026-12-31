import 'models.dart';
import 'session_vault.dart';

enum SettledInteractionKind {
  permission,
  roundLimit,
  question,
  secret,
}

/// Compact archived summary of a settled interactive card.
class SettledInteraction {
  const SettledInteraction({
    required this.id,
    required this.kind,
    required this.summary,
    required this.accepted,
  });

  final String id;
  final SettledInteractionKind kind;
  final String summary;
  final bool accepted;
}

/// Ephemeral live preview accumulated from WS `model_observation` deltas
/// (`text_delta`, `reasoning_delta`, `tool_call_delta`) before authoritative
/// `blocks.upsert` commits the assistant message.
class LiveStreamingPreview {
  const LiveStreamingPreview({
    this.attemptId,
    this.text = '',
    this.reasoning = '',
    this.toolCallArgs = const {},
    this.startedAtMs,
    this.lastDeltaAtMs,
  });

  static const empty = LiveStreamingPreview();

  final String? attemptId;
  final String text;
  final String reasoning;
  final Map<int, String> toolCallArgs;
  final int? startedAtMs;
  final int? lastDeltaAtMs;

  bool get isEmpty => text.isEmpty && reasoning.isEmpty && toolCallArgs.isEmpty;
  bool get hasText => text.isNotEmpty;
  bool get hasReasoning => reasoning.isNotEmpty;

  LiveStreamingPreview copyWith({
    String? attemptId,
    String? text,
    String? reasoning,
    Map<int, String>? toolCallArgs,
    int? startedAtMs,
    int? lastDeltaAtMs,
  }) {
    return LiveStreamingPreview(
      attemptId: attemptId ?? this.attemptId,
      text: text ?? this.text,
      reasoning: reasoning ?? this.reasoning,
      toolCallArgs: toolCallArgs ?? this.toolCallArgs,
      startedAtMs: startedAtMs ?? this.startedAtMs,
      lastDeltaAtMs: lastDeltaAtMs ?? this.lastDeltaAtMs,
    );
  }
}

/// Diagnostic record for unknown events, malformed frames, turn errors, or transport drops.
class SessionDiagnosticEvent {
  const SessionDiagnosticEvent({
    required this.kind,
    required this.summary,
    this.detail,
    required this.timestampMs,
    this.isError = false,
  });

  final String kind;
  final String summary;
  final String? detail;
  final int timestampMs;
  final bool isError;
}

/// Immutable snapshot of an active microcrab session transcript & interactive cards.
class SessionTranscriptState {
  const SessionTranscriptState({
    this.sessionId,
    this.sessionMeta,
    this.historyLineage,
    this.catalogDigest,
    this.messages = const [],
    this.pendingPermissions = const [],
    this.pendingRoundLimits = const [],
    this.pendingClientTools = const [],
    this.settledInteractions = const [],
    this.streamingPreview = LiveStreamingPreview.empty,
    this.executionsVersion = 0,
    this.canInteract = true,
    this.leaseId,
    this.hostDetached = false,
    this.needsResync = false,
    this.lastError,
    this.slashCatalog = const [],
    this.controlModel,
    this.diagnosticEvents = const [],
    this.slashFeedback,
    this.slashFeedbackSeq = 0,
    this.statistics,
    this.vault,
  });

  final String? sessionId;
  final NativeSession? sessionMeta;
  final String? historyLineage;
  final String? catalogDigest;
  final List<NativeMessage> messages;
  final List<PermissionRequest> pendingPermissions;
  final List<RoundLimitRequest> pendingRoundLimits;
  final List<ClientToolCall> pendingClientTools;
  final List<SettledInteraction> settledInteractions;
  final LiveStreamingPreview streamingPreview;
  final int executionsVersion;
  final bool canInteract;
  final String? leaseId;
  final bool hostDetached;
  final bool needsResync;
  final String? lastError;
  final List<SlashCatalogEntry> slashCatalog;
  final ControlModelActivity? controlModel;
  final List<SessionDiagnosticEvent> diagnosticEvents;
  /// Formatted feedback (e.g. "/goal: No active Coding goal.") from the latest
  /// completed `session.slash` turn event.
  final String? slashFeedback;
  /// Monotonic counter incremented for every new [slashFeedback].
  final int slashFeedbackSeq;

  /// Latest session `statistics` object from `statistics.updated` (context
  /// bytes by category, latest prompt token measurement, model window, usage).
  final Map<String, dynamic>? statistics;

  /// Latest `session.vault` projection (status, sealed box, public surrogates).
  final SessionVaultState? vault;

  bool get hasActiveTurn =>
      (sessionMeta?.isRunning ?? false) ||
      !streamingPreview.isEmpty ||
      (controlModel?.isActive ?? false);

  bool get hasPendingInteractions =>
      pendingPermissions.isNotEmpty ||
      pendingRoundLimits.isNotEmpty ||
      pendingClientTools.isNotEmpty;

  SessionTranscriptState copyWith({
    String? sessionId,
    NativeSession? sessionMeta,
    String? historyLineage,
    String? catalogDigest,
    List<NativeMessage>? messages,
    List<PermissionRequest>? pendingPermissions,
    List<RoundLimitRequest>? pendingRoundLimits,
    List<ClientToolCall>? pendingClientTools,
    List<SettledInteraction>? settledInteractions,
    LiveStreamingPreview? streamingPreview,
    int? executionsVersion,
    bool? canInteract,
    String? leaseId,
    bool? hostDetached,
    bool? needsResync,
    String? lastError,
    bool clearError = false,
    List<SlashCatalogEntry>? slashCatalog,
    ControlModelActivity? controlModel,
    bool clearControlModel = false,
    List<SessionDiagnosticEvent>? diagnosticEvents,
    String? slashFeedback,
    int? slashFeedbackSeq,
    Map<String, dynamic>? statistics,
    SessionVaultState? vault,
  }) {
    return SessionTranscriptState(
      sessionId: sessionId ?? this.sessionId,
      sessionMeta: sessionMeta ?? this.sessionMeta,
      historyLineage: historyLineage ?? this.historyLineage,
      catalogDigest: catalogDigest ?? this.catalogDigest,
      messages: messages ?? this.messages,
      pendingPermissions: pendingPermissions ?? this.pendingPermissions,
      pendingRoundLimits: pendingRoundLimits ?? this.pendingRoundLimits,
      pendingClientTools: pendingClientTools ?? this.pendingClientTools,
      settledInteractions: settledInteractions ?? this.settledInteractions,
      streamingPreview: streamingPreview ?? this.streamingPreview,
      executionsVersion: executionsVersion ?? this.executionsVersion,
      canInteract: canInteract ?? this.canInteract,
      leaseId: leaseId ?? this.leaseId,
      hostDetached: hostDetached ?? this.hostDetached,
      needsResync: needsResync ?? this.needsResync,
      lastError: clearError ? null : (lastError ?? this.lastError),
      slashCatalog: slashCatalog ?? this.slashCatalog,
      controlModel: clearControlModel ? null : (controlModel ?? this.controlModel),
      diagnosticEvents: diagnosticEvents ?? this.diagnosticEvents,
      slashFeedback: slashFeedback ?? this.slashFeedback,
      slashFeedbackSeq: slashFeedbackSeq ?? this.slashFeedbackSeq,
      statistics: statistics ?? this.statistics,
      vault: vault ?? this.vault,
    );
  }
}

/// Pure reducer for microcrab session WebSocket (`?protocol=2`) frames.
class SessionStateReducer {
  const SessionStateReducer();

  /// Records a non-success `vault.unlock` status in session diagnostics
  /// without raising an error banner.
  SessionTranscriptState appendVaultDiagnostic(SessionTranscriptState state, String status) {
    return _appendDiagnostic(
      state,
      SessionDiagnosticEvent(
        kind: 'vault_status',
        summary: 'Session vault: $status',
        detail: vaultStatusDescription(status),
        timestampMs: DateTime.now().millisecondsSinceEpoch,
      ),
    );
  }

  SessionTranscriptState applyFrame(
    SessionTranscriptState state,
    Map<String, dynamic> frame,
  ) {
    try {
      return _applyFrameInner(state, frame);
    } catch (e) {
      final type = frame['type']?.toString() ?? 'unknown';
      final eventName = frame['event']?.toString();
      final label = eventName != null && eventName.isNotEmpty ? '$type:$eventName' : type;
      return applyMalformedRawFrame(
        state,
        'Malformed session frame ($label)',
        e.toString(),
      );
    }
  }

  SessionTranscriptState _applyFrameInner(
    SessionTranscriptState state,
    Map<String, dynamic> frame,
  ) {
    final type = frame['type']?.toString() ?? '';
    if (type == 'subscribed') {
      return _applySubscribed(state, frame);
    }
    if (type == 'event') {
      final eventName = frame['event']?.toString() ?? '';
      final rawData = frame['data'];
      final data = rawData is Map
          ? Map<String, dynamic>.from(rawData)
          : const <String, dynamic>{};
      return _applyEvent(state, eventName, data);
    }
    if (type == 'error') {
      final nested = frame['error'];
      final nestedMap = nested is Map ? Map<String, dynamic>.from(nested) : null;
      final code = (frame['code'] ?? nestedMap?['code'])?.toString().trim();
      final message = (frame['message'] ?? nestedMap?['message'])?.toString().trim();
      final extracted = _extractErrorMessage(frame);
      String text;
      if (message != null && message.isNotEmpty) {
        text = (code != null && code.isNotEmpty && !message.contains(code))
            ? '$message ($code)'
            : message;
      } else if (extracted != null) {
        text = extracted;
      } else if (code != null && code.isNotEmpty) {
        text = code;
      } else {
        text = 'Session protocol error';
      }
      final summary = (code != null && code.isNotEmpty)
          ? 'Protocol error $code'
          : 'Protocol error';
      return _settleWithError(
        state,
        kind: (code != null && code.isNotEmpty) ? code : 'protocol_error',
        summary: summary,
        message: text,
      );
    }
    if (type == 'result' || type == 'pong' || type == 'ack') {
      return state;
    }
    final errMsg = _extractErrorMessage(frame);
    final isError = errMsg != null || _looksLikeErrorName(type);
    if (isError) {
      final msg = errMsg ?? 'Unexpected server frame: ${type.isEmpty ? "unknown" : type}';
      return _settleWithError(
        state,
        kind: 'unknown_frame',
        summary: 'Unknown frame: ${type.isEmpty ? "unknown" : type}',
        message: msg,
      );
    }
    return _appendDiagnostic(
      state,
      SessionDiagnosticEvent(
        kind: 'unknown_frame',
        summary: 'Unknown frame type: ${type.isEmpty ? "unknown" : type}',
        detail: frame.keys.take(12).join(', '),
        timestampMs: DateTime.now().millisecondsSinceEpoch,
      ),
    );
  }

  /// Records a transport-level disconnect/error and settles any active turn so
  /// the UI never remains stuck in a busy/thinking state.
  SessionTranscriptState applyTransportError(
    SessionTranscriptState state,
    String reason,
  ) {
    final msg = reason.trim().isEmpty ? 'Session connection interrupted' : reason.trim();
    return _settleWithError(
      state,
      kind: 'transport_error',
      summary: 'Connection interrupted',
      message: msg,
    );
  }

  /// Records a malformed raw WS frame or reducer exception without crashing the
  /// stream. Settles any active turn so the user can retry immediately.
  SessionTranscriptState applyMalformedRawFrame(
    SessionTranscriptState state,
    String summary,
    String detail,
  ) {
    final cleanDetail = detail.length > 320 ? '${detail.substring(0, 320)}…' : detail;
    final msg = '$summary: $cleanDetail';
    return _settleWithError(
      state,
      kind: 'malformed_frame',
      summary: summary,
      message: msg,
      settleTurn: state.hasActiveTurn,
    );
  }

  SessionTranscriptState clearError(SessionTranscriptState state) {
    if (state.lastError == null) return state;
    return state.copyWith(clearError: true);
  }

  SessionTranscriptState _appendDiagnostic(
    SessionTranscriptState state,
    SessionDiagnosticEvent event,
  ) {
    final next = [...state.diagnosticEvents, event];
    final bounded = next.length > 50 ? next.sublist(next.length - 50) : next;
    return state.copyWith(diagnosticEvents: bounded);
  }

  SessionTranscriptState _settleWithError(
    SessionTranscriptState state, {
    required String kind,
    required String summary,
    required String message,
    bool settleTurn = true,
  }) {
    final diag = SessionDiagnosticEvent(
      kind: kind,
      summary: summary,
      detail: message,
      timestampMs: DateTime.now().millisecondsSinceEpoch,
      isError: true,
    );
    final nextDiagnostics = [...state.diagnosticEvents, diag];
    final bounded = nextDiagnostics.length > 50
        ? nextDiagnostics.sublist(nextDiagnostics.length - 50)
        : nextDiagnostics;
    final nextMeta = settleTurn && state.sessionMeta != null && state.sessionMeta!.isRunning
        ? state.sessionMeta!.copyWith(status: 'idle')
        : state.sessionMeta;
    final nextControl = settleTurn && state.controlModel?.isActive == true
        ? state.controlModel!.copyWith(phase: 'failed', outcome: message)
        : state.controlModel;
    return state.copyWith(
      sessionMeta: nextMeta,
      streamingPreview: settleTurn ? LiveStreamingPreview.empty : state.streamingPreview,
      controlModel: nextControl,
      lastError: message,
      diagnosticEvents: bounded,
    );
  }

  SessionTranscriptState applyBindResult(
    SessionTranscriptState state,
    ClientToolBindResult bind,
  ) {
    final pendingMap = <String, ClientToolCall>{
      for (final call in state.pendingClientTools) call.invocationId: call,
    };
    for (final call in bind.pending) {
      if (call.status != 'settled' && call.status != 'completed' && call.status != 'cancelled') {
        pendingMap[call.invocationId] = call;
      }
    }
    return state.copyWith(
      canInteract: bind.canInteract,
      leaseId: bind.leaseId,
      pendingClientTools: pendingMap.values.toList(),
    );
  }

  SessionTranscriptState _applySubscribed(
    SessionTranscriptState state,
    Map<String, dynamic> frame,
  ) {
    final resume = frame['resume'];
    final resumeMode = resume is Map<String, dynamic> ? resume['mode']?.toString() : null;
    final resetHistory = resumeMode == 'reset';

    final meta = frame['meta'];
    NativeSession? sessionMeta = state.sessionMeta;
    String? catalogDigest = state.catalogDigest;
    if (meta is Map<String, dynamic>) {
      if (meta['session'] is Map<String, dynamic>) {
        sessionMeta = NativeSession.fromJson(meta['session'] as Map<String, dynamic>);
      }
      final ct = meta['client_tools'];
      if (ct is Map<String, dynamic> && ct['catalog_digest'] != null) {
        catalogDigest = ct['catalog_digest'].toString();
      }
    }
    final topCt = frame['client_tools'];
    if (topCt is Map<String, dynamic> && topCt['catalog_digest'] != null) {
      catalogDigest = topCt['catalog_digest'].toString();
    }

    final pending = frame['pending'];
    var permissions = state.pendingPermissions;
    var roundLimits = state.pendingRoundLimits;
    if (pending is Map<String, dynamic>) {
      final permObj = pending['permissions'];
      if (permObj is Map<String, dynamic> && permObj['requests'] is List) {
        permissions = (permObj['requests'] as List)
            .whereType<Map<String, dynamic>>()
            .map(PermissionRequest.fromJson)
            .toList();
      } else if (permObj == null) {
        permissions = const [];
      }

      final rlObj = pending['round_limits'];
      if (rlObj is Map<String, dynamic> && rlObj['requests'] is List) {
        roundLimits = (rlObj['requests'] as List)
            .whereType<Map<String, dynamic>>()
            .map(RoundLimitRequest.fromJson)
            .toList();
      } else if (rlObj == null) {
        roundLimits = const [];
      }
    }

    final catalog = _slashCatalogFrom(frame) ??
        (meta is Map ? _slashCatalogFrom(Map<String, dynamic>.from(meta)) : null) ??
        (meta is Map && meta['session'] is Map
            ? _slashCatalogFrom(Map<String, dynamic>.from(meta['session'] as Map))
            : null);

    final vault = meta is Map ? SessionVaultState.fromSession(meta['session']) : null;

    final incomingId = frame['session_id']?.toString() ?? state.sessionId;
    final switched = state.sessionId != null &&
        incomingId != null &&
        incomingId != state.sessionId;

    return state.copyWith(
      slashCatalog: catalog ?? state.slashCatalog,
      diagnosticEvents: switched ? const <SessionDiagnosticEvent>[] : state.diagnosticEvents,
      sessionId: frame['session_id']?.toString() ?? state.sessionId,
      sessionMeta: sessionMeta,
      vault: vault,
      catalogDigest: catalogDigest,
      messages: resetHistory ? const [] : state.messages,
      pendingPermissions: permissions,
      pendingRoundLimits: roundLimits,
      needsResync: false,
      clearError: true,
      clearControlModel: resetHistory,
    );
  }

  List<SettledInteraction> _appendSettled(
    List<SettledInteraction> existing,
    SettledInteraction item,
  ) {
    final filtered = existing.where((e) => e.id != item.id).toList();
    filtered.add(item);
    if (filtered.length > 20) {
      return filtered.sublist(filtered.length - 20);
    }
    return filtered;
  }

  SessionTranscriptState _applyEvent(
    SessionTranscriptState state,
    String eventName,
    Map<String, dynamic> data,
  ) {
    switch (eventName) {
      case 'blocks.page':
        return _applyBlocksPage(state, data);
      case 'blocks.upsert':
        return _applyBlocksUpsert(state, data);
      case 'model_observation':
        return _applyModelObservation(state, data);
      case 'statistics.updated':
        final stats = data['statistics'] is Map
            ? Map<String, dynamic>.from(data['statistics'] as Map)
            : data;
        if (stats.isEmpty) return state;
        return state.copyWith(statistics: stats);
      case 'display.dirty':
      case 'audit.available':
        return state;
      case 'executions.updated':
        return state.copyWith(executionsVersion: state.executionsVersion + 1);
      case 'turn':
        final slashFeedback = slashTurnFeedback(data);
        if (slashFeedback != null) {
          state = state.copyWith(
            slashFeedback: slashFeedback,
            slashFeedbackSeq: state.slashFeedbackSeq + 1,
          );
        }
        final turnStatus = (data['status'] ?? data['state'] ?? '').toString().toLowerCase();
        if (turnStatus == 'failed' ||
            turnStatus == 'error' ||
            turnStatus == 'interrupted' ||
            turnStatus == 'panic') {
          final msg = _extractErrorMessage(data) ?? 'Turn $turnStatus';
          return _settleWithError(
            state,
            kind: 'turn_error',
            summary: 'Turn $turnStatus',
            message: msg,
          );
        }
        if (turnStatus == 'completed' ||
            turnStatus == 'cancelled' ||
            turnStatus == 'stopped' ||
            turnStatus == 'idle') {
          final nextMeta = state.sessionMeta != null && state.sessionMeta!.isRunning
              ? state.sessionMeta!.copyWith(status: 'idle')
              : state.sessionMeta;
          // A turn that settled normally proves the Session is healthy again:
          // drop a stale transient error banner and a stale host-detached notice.
          return state.copyWith(
            sessionMeta: nextMeta,
            streamingPreview: LiveStreamingPreview.empty,
            clearControlModel: true,
            clearError: turnStatus == 'completed',
            hostDetached: turnStatus == 'completed' ? false : state.hostDetached,
          );
        }
        return state;
      case 'turn.failed':
      case 'session.error':
      case 'model_error':
      case 'provider_error':
      case 'error':
        final errMsg = _extractErrorMessage(data) ?? 'Session error ($eventName)';
        return _settleWithError(
          state,
          kind: 'turn_error',
          summary: eventName,
          message: errMsg,
        );
      case 'history.reset':
        final lineage = _extractLineage(data) ?? state.historyLineage;
        return state.copyWith(
          historyLineage: lineage,
          messages: const [],
          streamingPreview: LiveStreamingPreview.empty,
          needsResync: false,
          clearControlModel: true,
        );
      case 'session.meta':
      case 'session':
        final rawSession = data['session'] is Map<String, dynamic>
            ? data['session'] as Map<String, dynamic>
            : data;
        final catalog = _slashCatalogFrom(data) ?? _slashCatalogFrom(rawSession);
        if (rawSession['id'] != null) {
          final nextMeta = NativeSession.fromJson(rawSession);
          final nextVault = SessionVaultState.fromSession(rawSession);
          final clearTerminalControl = !nextMeta.isRunning &&
              state.controlModel != null &&
              !state.controlModel!.isActive;
          return state.copyWith(
            sessionMeta: nextMeta,
            vault: nextVault,
            slashCatalog: catalog ?? state.slashCatalog,
            streamingPreview: nextMeta.isRunning
                ? state.streamingPreview
                : LiveStreamingPreview.empty,
            clearControlModel: clearTerminalControl,
          );
        }
        if (catalog != null) {
          return state.copyWith(slashCatalog: catalog);
        }
        return state;
      case 'permission.requested':
      case 'permission.updated':
        final rawReq = data['request'] is Map<String, dynamic>
            ? data['request'] as Map<String, dynamic>
            : data;
        final req = PermissionRequest.fromJson(rawReq);
        if (req.requestId.isEmpty) return state;
        final next = [
          ...state.pendingPermissions.where((r) => r.requestId != req.requestId),
          req,
        ];
        return state.copyWith(pendingPermissions: next);
      case 'permission.settled':
        final id = (data['request_id'] ??
                (data['request'] is Map<String, dynamic>
                    ? (data['request'] as Map<String, dynamic>)['request_id']
                    : null))
            ?.toString();
        if (id == null) return state;
        final prior = state.pendingPermissions.where((r) => r.requestId == id).firstOrNull;
        final toolName = data['tool']?.toString() ?? prior?.tool ?? 'tool';
        final decision = data['decision']?.toString().toLowerCase() ?? '';
        final allowed = decision == 'allow';
        final settled = SettledInteraction(
          id: 'perm:$id',
          kind: SettledInteractionKind.permission,
          summary: allowed ? 'Allowed · $toolName' : 'Denied · $toolName',
          accepted: allowed,
        );
        return state.copyWith(
          pendingPermissions:
              state.pendingPermissions.where((r) => r.requestId != id).toList(),
          settledInteractions: _appendSettled(state.settledInteractions, settled),
        );
      case 'round_limit.requested':
        final rawReq = data['request'] is Map<String, dynamic>
            ? data['request'] as Map<String, dynamic>
            : data;
        final req = RoundLimitRequest.fromJson(rawReq);
        if (req.requestId.isEmpty) return state;
        final next = [
          ...state.pendingRoundLimits.where((r) => r.requestId != req.requestId),
          req,
        ];
        return state.copyWith(pendingRoundLimits: next);
      case 'round_limit.settled':
        final id = (data['request_id'] ??
                (data['request'] is Map<String, dynamic>
                    ? (data['request'] as Map<String, dynamic>)['request_id']
                    : null))
            ?.toString();
        if (id == null) return state;
        final decision = data['decision']?.toString().toLowerCase() ?? '';
        final continued = decision == 'continue';
        final settled = SettledInteraction(
          id: 'rl:$id',
          kind: SettledInteractionKind.roundLimit,
          summary: continued ? 'Continued execution' : 'Stopped execution',
          accepted: continued,
        );
        return state.copyWith(
          pendingRoundLimits:
              state.pendingRoundLimits.where((r) => r.requestId != id).toList(),
          settledInteractions: _appendSettled(state.settledInteractions, settled),
        );
      case 'client_tool.requested':
      case 'client_tool.prepared':
      case 'client_tool.paused':
        final rawCall = data['call'] is Map<String, dynamic>
            ? data['call'] as Map<String, dynamic>
            : data;
        final call = ClientToolCall.fromJson(rawCall);
        if (call.invocationId.isEmpty) return state;
        final next = [
          ...state.pendingClientTools.where((c) => c.invocationId != call.invocationId),
          call,
        ];
        return state.copyWith(pendingClientTools: next);
      case 'client_tool.settled':
      case 'client_tool.cancel_requested':
        final callObj = data['call'] is Map<String, dynamic>
            ? data['call'] as Map<String, dynamic>
            : null;
        final id = (data['invocation_id'] ?? callObj?['invocation_id'])?.toString();
        if (id == null) return state;
        final prior = state.pendingClientTools.where((c) => c.invocationId == id).firstOrNull;
        final isSecret = prior?.isRequestSecret ??
            (callObj?['tool_name']?.toString().toLowerCase().contains('secret') ?? false);
        final status = (callObj?['status'] ?? data['status'] ?? '').toString().toLowerCase();
        final cancelled = eventName == 'client_tool.cancel_requested' ||
            status == 'cancelled' ||
            status == 'declined' ||
            status == 'dismissed';
        final settled = SettledInteraction(
          id: 'ct:$id',
          kind: isSecret ? SettledInteractionKind.secret : SettledInteractionKind.question,
          summary: isSecret
              ? (cancelled ? 'Secret declined' : 'Secret provided')
              : (cancelled ? 'Question skipped' : 'Answered'),
          accepted: !cancelled,
        );
        return state.copyWith(
          pendingClientTools:
              state.pendingClientTools.where((c) => c.invocationId != id).toList(),
          settledInteractions: _appendSettled(state.settledInteractions, settled),
        );
      case 'client_tools.lease_changed':
        final rawCanInteract = data['can_interact'];
        final canInteract = rawCanInteract is bool ? rawCanInteract : null;
        final leaseId = data['lease_id']?.toString();
        // The Android Sandbox executor re-binding after a detach means the
        // local host is back.
        final executorBack = data['executor_connected'] == true;
        return state.copyWith(
          canInteract: canInteract ?? state.canInteract,
          leaseId: leaseId ?? state.leaseId,
          hostDetached: executorBack ? false : state.hostDetached,
        );
      case 'host_detached':
        return state.copyWith(hostDetached: true);
      case 'host_connection':
        final readiness = data['readiness'];
        final ready = readiness is Map && readiness['ready'] == true;
        final stateName = data['state']?.toString();
        if (stateName == 'detached') return state.copyWith(hostDetached: true);
        final connected = data['connected'] == true ||
            ready ||
            stateName == 'connected' ||
            stateName == 'ready' ||
            stateName == 'attached';
        return state.copyWith(hostDetached: !connected);
      case 'resync_required':
        return state.copyWith(needsResync: true);
      case 'session.slash_catalog_updated':
        return state.copyWith(slashCatalog: _slashCatalogFrom(data) ?? const []);
      case 'control_model':
        return _applyControlModel(state, data);
      case 'compaction':
      case 'sessions.changed':
      case 'session.cleanup_failed':
      case 'display.unavailable':
      case 'child.display.available':
      case 'child.display.unavailable':
      case 'child.status':
      case 'child.permission.updated':
      case 'tool':
        // Known server events that carry no separate mobile transcript state.
        return state;
      default:
        final errMsg = _extractErrorMessage(data);
        final status = (data['status'] ?? data['state'] ?? '').toString().toLowerCase();
        final isError = errMsg != null ||
            _looksLikeErrorName(eventName) ||
            status == 'failed' ||
            status == 'error' ||
            status == 'panic' ||
            status == 'faulted';
        final label = eventName.isEmpty ? 'unnamed' : eventName;
        if (isError) {
          final msg = errMsg ?? 'Unexpected server event: $label';
          return _settleWithError(
            state,
            kind: 'unknown_event',
            summary: 'Unknown error event: $label',
            message: msg,
          );
        }
        return _appendDiagnostic(
          state,
          SessionDiagnosticEvent(
            kind: 'unknown_event',
            summary: 'Unknown event: $label',
            detail: data.keys.take(12).join(', '),
            timestampMs: DateTime.now().millisecondsSinceEpoch,
          ),
        );
    }
  }

  SessionTranscriptState _applyModelObservation(
    SessionTranscriptState state,
    Map<String, dynamic> data,
  ) {
    final phase = (data['phase'] ?? '').toString();
    if (phase == 'invalidated') {
      return state.copyWith(streamingPreview: LiveStreamingPreview.empty);
    }
    if (phase != 'text_delta' &&
        phase != 'reasoning_delta' &&
        phase != 'tool_call_delta') {
      return state;
    }

    final displayBlock = data['display_block'] is Map
        ? Map<String, dynamic>.from(data['display_block'] as Map)
        : const <String, dynamic>{};
    final incomingAttemptId =
        (data['attempt_id'] ?? displayBlock['attempt_id'])?.toString();
    final nowMs = (displayBlock['timestamp_ms'] as num?)?.toInt() ??
        DateTime.now().millisecondsSinceEpoch;

    var preview = state.streamingPreview;
    if (incomingAttemptId != null &&
        incomingAttemptId.isNotEmpty &&
        preview.attemptId != null &&
        preview.attemptId != incomingAttemptId) {
      // New model attempt (e.g. next round or retry) — start a fresh preview.
      preview = LiveStreamingPreview(
        attemptId: incomingAttemptId,
        startedAtMs: nowMs,
        lastDeltaAtMs: nowMs,
      );
    } else if (preview.isEmpty) {
      preview = LiveStreamingPreview(
        attemptId: incomingAttemptId ?? preview.attemptId,
        startedAtMs: nowMs,
        lastDeltaAtMs: nowMs,
      );
    }

    if (phase == 'text_delta') {
      final delta = (data['text'] ?? '').toString();
      if (delta.isEmpty) return state;
      return state.copyWith(
        streamingPreview: preview.copyWith(
          attemptId: incomingAttemptId ?? preview.attemptId,
          text: preview.text + delta,
          lastDeltaAtMs: nowMs,
        ),
      );
    }

    if (phase == 'reasoning_delta') {
      final delta = (data['text'] ?? '').toString();
      if (delta.isEmpty) return state;
      return state.copyWith(
        streamingPreview: preview.copyWith(
          attemptId: incomingAttemptId ?? preview.attemptId,
          reasoning: preview.reasoning + delta,
          lastDeltaAtMs: nowMs,
        ),
      );
    }

    // phase == 'tool_call_delta'
    final idx = (data['index'] as num?)?.toInt() ?? 0;
    final argsDelta = (data['arguments'] ?? '').toString();
    if (argsDelta.isEmpty) return state;
    final nextArgs = Map<int, String>.from(preview.toolCallArgs);
    nextArgs[idx] = (nextArgs[idx] ?? '') + argsDelta;
    return state.copyWith(
      streamingPreview: preview.copyWith(
        attemptId: incomingAttemptId ?? preview.attemptId,
        toolCallArgs: nextArgs,
        lastDeltaAtMs: nowMs,
      ),
    );
  }

  SessionTranscriptState _applyBlocksPage(
    SessionTranscriptState state,
    Map<String, dynamic> data,
  ) {
    final incoming = _parseMessages(data['messages']);
    final lineage = _extractLineage(data) ?? state.historyLineage;
    final reason = data['reason']?.toString();
    final replaceAll = reason == 'attach' || reason == 'reset' || state.messages.isEmpty;
    final merged = replaceAll ? incoming : _mergeMessages(state.messages, incoming);
    return state.copyWith(
      historyLineage: lineage,
      messages: merged,
      streamingPreview: replaceAll ? LiveStreamingPreview.empty : state.streamingPreview,
    );
  }

  SessionTranscriptState _applyBlocksUpsert(
    SessionTranscriptState state,
    Map<String, dynamic> data,
  ) {
    final incoming = _parseMessages(data['messages']);
    final lineage = _extractLineage(data) ?? state.historyLineage;
    final rawIds = data['ids'];
    final authoritativeIds = rawIds is List
        ? rawIds.whereType<String>().where((id) => id.isNotEmpty).toList()
        : null;
    final merged = _mergeMessages(
      state.messages,
      incoming,
      authoritativeIds: authoritativeIds,
    );
    // Clear live streaming preview once authoritative assistant content or
    // tool calls arrive so there is zero duplicate text or flicker.
    final hasAuthoritativeAssistant = incoming.any(
      (m) => m.role == 'assistant' && (m.renderedText.trim().isNotEmpty || m.toolCalls.isNotEmpty),
    );
    return state.copyWith(
      historyLineage: lineage,
      messages: merged,
      executionsVersion: state.executionsVersion + 1,
      streamingPreview: hasAuthoritativeAssistant
          ? LiveStreamingPreview.empty
          : state.streamingPreview,
    );
  }

  List<NativeMessage> _parseMessages(dynamic raw) {
    if (raw is! List) return const [];
    return raw.whereType<Map<String, dynamic>>().map(NativeMessage.fromJson).toList();
  }

  List<NativeMessage> _mergeMessages(
    List<NativeMessage> existing,
    List<NativeMessage> incoming, {
    List<String>? authoritativeIds,
  }) {
    if (incoming.isEmpty && (authoritativeIds == null || authoritativeIds.isEmpty)) {
      return existing;
    }
    final byId = <String, NativeMessage>{
      for (final msg in existing) msg.id: msg,
    };
    final order = <String>[for (final msg in existing) msg.id];
    for (final msg in incoming) {
      if (!byId.containsKey(msg.id)) {
        order.add(msg.id);
      }
      byId[msg.id] = msg;
    }
    if (authoritativeIds != null && authoritativeIds.isNotEmpty) {
      return [
        for (final id in authoritativeIds)
          if (byId.containsKey(id)) byId[id]!,
      ];
    }
    final result = [for (final id in order) byId[id]!];
    final hasPositions = result.every((m) => m.position != null);
    if (hasPositions) {
      final indexById = <String, int>{
        for (var i = 0; i < result.length; i++) result[i].id: i,
      };
      result.sort((a, b) {
        final cmp = a.position!.compareTo(b.position!);
        if (cmp != 0) return cmp;
        return (indexById[a.id] ?? 0).compareTo(indexById[b.id] ?? 0);
      });
    }
    return result;
  }

  String? _extractLineage(Map<String, dynamic> data) {
    final hv = data['history_view'];
    if (hv is Map<String, dynamic> && hv['lineage'] != null) {
      return hv['lineage'].toString();
    }
    if (data['history_lineage'] != null) {
      return data['history_lineage'].toString();
    }
    return null;
  }
}


List<SlashCatalogEntry>? _slashCatalogFrom(Map<String, dynamic> json) {
  dynamic raw = json['slash_catalog'] ?? json['items'] ?? json['commands'];
  if (raw is Map) {
    raw = raw['items'] ?? raw['commands'] ?? raw['slash_catalog'];
  }
  if (raw is! List) return null;
  return raw
      .whereType<Map>()
      .map((e) => SlashCatalogEntry.fromJson(Map<String, dynamic>.from(e)))
      .toList();
}

class SlashCatalogEntry {
  const SlashCatalogEntry({
    required this.name,
    this.canonicalName,
    this.owner = 'server',
    this.description = '',
    this.usage = '',
    this.allowWhileBusy = false,
  });

  final String name;
  final String? canonicalName;
  final String owner;
  final String description;
  final String usage;
  final bool allowWhileBusy;

  factory SlashCatalogEntry.fromJson(Map<String, dynamic> json) => SlashCatalogEntry(
        name: (json['name'] ?? '').toString(),
        canonicalName: json['canonical_name']?.toString(),
        owner: (json['owner'] ?? 'server').toString(),
        description: (json['description'] ?? '').toString(),
        usage: (json['usage'] ?? '').toString(),
        allowWhileBusy: json['allow_while_busy'] == true,
      );
}

class ControlModelActivity {
  const ControlModelActivity({
    required this.callId,
    required this.phase,
    this.kind = 'decision',
    this.model,
    this.thinking = '',
    this.outcome,
  });

  final String callId;
  /// started | reasoning_delta | deciding | settled | failed | cancelled
  final String phase;
  final String kind;
  final String? model;
  final String thinking;
  final String? outcome;

  bool get isActive => phase == 'started' || phase == 'reasoning_delta' || phase == 'deciding';

  String get label {
    switch (phase) {
      case 'deciding':
        return 'Deciding…';
      case 'settled':
        return outcome == null || outcome!.isEmpty ? 'Decision settled' : 'Decision: $outcome';
      case 'failed':
        return 'Decision failed';
      case 'cancelled':
        return 'Decision cancelled';
      default:
        return 'Control model thinking…';
    }
  }

  ControlModelActivity copyWith({String? phase, String? thinking, String? outcome}) =>
      ControlModelActivity(
        callId: callId,
        phase: phase ?? this.phase,
        kind: kind,
        model: model,
        thinking: thinking ?? this.thinking,
        outcome: outcome ?? this.outcome,
      );
}

extension ControlModelReducer on SessionStateReducer {
  SessionTranscriptState applyControlModelForTest(
    SessionTranscriptState state,
    Map<String, dynamic> data,
  ) =>
      _applyControlModel(state, data);
}

SessionTranscriptState _applyControlModel(
  SessionTranscriptState state,
  Map<String, dynamic> data,
) {
  final callId = data['call_id']?.toString() ?? '';
  if (callId.isEmpty) return state;
  final phase = data['phase']?.toString() ?? '';
  final current = state.controlModel;
  switch (phase) {
    case 'started':
      return state.copyWith(
        controlModel: ControlModelActivity(
          callId: callId,
          phase: 'started',
          kind: data['kind'] == 'generate' ? 'generate' : 'decision',
          model: data['model']?.toString(),
        ),
      );
    case 'reasoning_delta':
      final chunk = data['text']?.toString() ?? '';
      final base = current != null && current.callId == callId
          ? current
          : ControlModelActivity(callId: callId, phase: 'reasoning_delta');
      var thinking = base.thinking + chunk;
      if (thinking.length > 65536) thinking = thinking.substring(thinking.length - 65536);
      return state.copyWith(
        controlModel: base.copyWith(phase: 'reasoning_delta', thinking: thinking),
      );
    case 'deciding':
      final base = current != null && current.callId == callId
          ? current
          : ControlModelActivity(callId: callId, phase: 'deciding');
      return state.copyWith(controlModel: base.copyWith(phase: 'deciding'));
    case 'settled':
    case 'failed':
    case 'cancelled':
      if (current != null && current.callId != callId) return state;
      final base = current ?? ControlModelActivity(callId: callId, phase: phase);
      final outcome = data['outcome']?.toString();
      final errMsg = phase == 'failed'
          ? (_extractErrorMessage(data) ?? (outcome != null && outcome.isNotEmpty ? outcome : null))
          : null;
      final nextDiagnostics = errMsg != null
          ? [
              ...state.diagnosticEvents,
              SessionDiagnosticEvent(
                kind: 'control_model_error',
                summary: 'Control model failed',
                detail: errMsg,
                timestampMs: DateTime.now().millisecondsSinceEpoch,
                isError: true,
              ),
            ]
          : state.diagnosticEvents;
      final bounded = nextDiagnostics.length > 50
          ? nextDiagnostics.sublist(nextDiagnostics.length - 50)
          : nextDiagnostics;
      // Advisory control-model failures (e.g. goal_eval invalid_response) are
      // recorded in Session diagnostics rather than raising a retryable turn banner.
      return state.copyWith(
        controlModel: base.copyWith(phase: phase, outcome: outcome),
        diagnosticEvents: bounded,
      );
    default:
      return state;
  }
}

bool _looksLikeErrorName(String name) {
  final lower = name.toLowerCase();
  return lower.contains('error') ||
      lower.contains('fail') ||
      lower.contains('panic') ||
      lower.contains('exception') ||
      lower.contains('fault') ||
      lower.contains('abort') ||
      lower.contains('crash') ||
      lower.contains('unsupported');
}

String? _extractErrorMessage(Map<String, dynamic> payload) {
  String? formatErrorObj(dynamic raw) {
    if (raw is String) {
      final t = raw.trim();
      return t.isEmpty ? null : t;
    }
    if (raw is Map) {
      final code = raw['code']?.toString().trim();
      final message = raw['message']?.toString().trim();
      final reason = raw['reason']?.toString().trim();
      final details = raw['details'];
      final detailReason =
          details is Map ? details['reason']?.toString().trim() : null;
      final primary = (message != null && message.isNotEmpty)
          ? message
          : (reason != null && reason.isNotEmpty)
              ? reason
              : (detailReason != null && detailReason.isNotEmpty)
                  ? detailReason
                  : null;
      if (primary != null) {
        if (code != null && code.isNotEmpty && !primary.contains(code)) {
          return '$primary ($code)';
        }
        return primary;
      }
      if (code != null && code.isNotEmpty) return code;
    }
    return null;
  }

  final direct = formatErrorObj(payload['error']);
  if (direct != null) return direct;

  final result = payload['result'];
  if (result is Map) {
    final resultErr = formatErrorObj(result['error']);
    if (resultErr != null) return resultErr;
    final resultErrVariant = formatErrorObj(result['Err']);
    if (resultErrVariant != null) return resultErrVariant;
  }

  final status = (payload['status'] ?? payload['state'] ?? '').toString().toLowerCase();
  if (status == 'failed' || status == 'error' || status == 'panic' || status == 'faulted') {
    final fallback = formatErrorObj(payload);
    if (fallback != null) return fallback;
  }

  final reason = payload['reason']?.toString().trim();
  if (reason != null && reason.isNotEmpty && _looksLikeErrorName(reason)) {
    return reason;
  }
  return null;
}

/// Extracts user-visible feedback from a completed `session.slash` turn event
/// (`method: "session.slash"`, `status: "completed"`), mirroring microcrab-web
/// `slashNoticeText`: only `slash.control_outputs` / `slash.output` entries that
/// are ephemeral or rejected are shown. `result.content` is never used.
String? slashTurnFeedback(Map<String, dynamic> data) {
  if (data['method']?.toString() != 'session.slash') return null;
  final status = (data['status'] ?? data['state'] ?? '').toString().toLowerCase();
  if (status != 'completed') return null;
  Map<String, dynamic>? asMap(Object? v) =>
      v is Map ? Map<String, dynamic>.from(v) : null;
  final result = asMap(data['result']) ?? const <String, dynamic>{};
  final slash = asMap(result['slash']) ?? asMap(data['slash']);
  if (slash == null) return null;
  final command = (slash['command'] ?? data['command'] ?? '').toString().trim();
  final batchRejected = slash['rejected'] == true;
  String format(String cmd, String out) {
    if (out.startsWith('/')) return out;
    final name = cmd.isNotEmpty ? cmd : command;
    return name.isEmpty ? out : '/$name: $out';
  }

  final lines = <String>[];
  final outputs = slash['control_outputs'];
  if (outputs is List) {
    for (final item in outputs) {
      final m = asMap(item);
      if (m == null) continue;
      final out = (m['output'] ?? '').toString().trim();
      if (out.isEmpty) continue;
      final visible =
          m['visibility'] == 'ephemeral' || m['rejected'] == true || batchRejected;
      if (!visible) continue;
      lines.add(format((m['command'] ?? '').toString().trim(), out));
    }
  }
  if (lines.isEmpty) {
    final out = (slash['output'] ?? '').toString().trim();
    final visible = slash['visibility'] == 'ephemeral' || batchRejected;
    if (out.isNotEmpty && visible) lines.add(format('', out));
  }
  if (lines.isEmpty) return null;
  return lines.join('\n');
}

/// Human-readable explanation of a Vault unlock status.
String vaultStatusDescription(String status) => switch (status) {
      'unlocked' => 'Secrets are unlocked for this device.',
      'awaiting_caller_key' =>
        'The session vault is sealed and waiting for a caller key.',
      'caller_key_mismatch' =>
        'This device\'s vault key does not match the key that sealed this session (for example secrets created in a Web browser).',
      'expired_process_incarnation' =>
        'Secrets sealed before a server restart expired and must be submitted again.',
      'scope_or_integrity_mismatch' =>
        'The session vault failed its scope or integrity check.',
      _ => 'Unknown vault status.',
    };
