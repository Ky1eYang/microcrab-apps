import 'models.dart';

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
    this.canInteract = true,
    this.leaseId,
    this.hostDetached = false,
    this.needsResync = false,
    this.lastError,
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
  final bool canInteract;
  final String? leaseId;
  final bool hostDetached;
  final bool needsResync;
  final String? lastError;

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
    bool? canInteract,
    String? leaseId,
    bool? hostDetached,
    bool? needsResync,
    String? lastError,
    bool clearError = false,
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
      canInteract: canInteract ?? this.canInteract,
      leaseId: leaseId ?? this.leaseId,
      hostDetached: hostDetached ?? this.hostDetached,
      needsResync: needsResync ?? this.needsResync,
      lastError: clearError ? null : (lastError ?? this.lastError),
    );
  }
}

/// Pure reducer for microcrab session WebSocket (`?protocol=2`) frames.
class SessionStateReducer {
  const SessionStateReducer();

  SessionTranscriptState applyFrame(
    SessionTranscriptState state,
    Map<String, dynamic> frame,
  ) {
    final type = frame['type']?.toString();
    if (type == 'subscribed') {
      return _applySubscribed(state, frame);
    }
    if (type == 'event') {
      final eventName = frame['event']?.toString() ?? '';
      final rawData = frame['data'];
      final data = rawData is Map<String, dynamic> ? rawData : const <String, dynamic>{};
      return _applyEvent(state, eventName, data);
    }
    if (type == 'error') {
      final err = frame['error'];
      final msg = err is Map<String, dynamic>
          ? (err['message'] ?? err['code'] ?? 'Session socket error').toString()
          : 'Session socket error';
      return state.copyWith(lastError: msg);
    }
    return state;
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

    return state.copyWith(
      sessionId: frame['session_id']?.toString() ?? state.sessionId,
      sessionMeta: sessionMeta,
      catalogDigest: catalogDigest,
      messages: resetHistory ? const [] : state.messages,
      pendingPermissions: permissions,
      pendingRoundLimits: roundLimits,
      needsResync: false,
      clearError: true,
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
      case 'history.reset':
        final lineage = _extractLineage(data) ?? state.historyLineage;
        return state.copyWith(
          historyLineage: lineage,
          messages: const [],
          needsResync: false,
        );
      case 'session.meta':
      case 'session':
        final rawSession = data['session'] is Map<String, dynamic>
            ? data['session'] as Map<String, dynamic>
            : data;
        if (rawSession['id'] != null) {
          return state.copyWith(sessionMeta: NativeSession.fromJson(rawSession));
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
        final canInteract = data['can_interact'] as bool?;
        final leaseId = data['lease_id']?.toString();
        return state.copyWith(
          canInteract: canInteract ?? state.canInteract,
          leaseId: leaseId ?? state.leaseId,
        );
      case 'host_detached':
        return state.copyWith(hostDetached: true);
      case 'host_connection':
        final connected = data['connected'] == true;
        return state.copyWith(hostDetached: !connected);
      case 'resync_required':
        return state.copyWith(needsResync: true);
      default:
        return state;
    }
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
    return state.copyWith(
      historyLineage: lineage,
      messages: merged,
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
