import 'dart:async';

import '../auth/server_profile.dart';
import 'models.dart';
import 'session_reducer.dart';
import 'session_vault.dart';
import 'vault_key.dart';
import 'wire_fragment.dart';
import 'ws_transport.dart';

/// Builds `turn.submit` params: `input` (`parts`, `variables`) plus
/// `operation_id`. Never includes `activate_if_idle` (only valid for `turn.queue`).
Map<String, dynamic> buildTurnSubmitParams(String text, {String? operationId}) {
  return <String, dynamic>{
    'input': {
      'parts': [
        {'type': 'text', 'text': text},
      ],
      'variables': const <String, dynamic>{},
    },
    'operation_id': operationId ?? generateUuidV4(),
  };
}

/// Session WebSocket client for `/api/v1/sessions/{id}/ws?protocol=2`.
class SessionWsClient {
  SessionWsClient({
    required this.profile,
    this.sessionCookie,
    required this.sessionId,
    required this.clientId,
    this.initialHistoryLineage,
    WsConnector? connector,
    SessionStateReducer? reducer,
    this.onStateChanged,
    this.onDisconnected,
    SessionTranscriptState? initialState,
    this.vaultKeyProvider,
  })  : _connector = connector ?? DartIoWsConnector(profile: profile),
        _reducer = reducer ?? const SessionStateReducer(),
        _state = initialState ??
            SessionTranscriptState(
              sessionId: sessionId,
              historyLineage: initialHistoryLineage,
            );

  final ServerProfile profile;
  /// Session cookie token, or null/empty for no-auth servers (no Cookie header).
  final String? sessionCookie;
  final String sessionId;
  final String clientId;
  final String? initialHistoryLineage;
  final WsConnector _connector;
  final SessionStateReducer _reducer;
  final void Function(SessionTranscriptState state)? onStateChanged;
  final void Function()? onDisconnected;

  /// Supplies the caller Vault key; when set, `vault.unlock` is sent after
  /// every `subscribed` frame (initial subscribe, reconnect/resubscribe, and
  /// reopening a session that was hibernated while idle).
  final VaultKeyProvider? vaultKeyProvider;

  final WireFragmentReassembler _reassembler = WireFragmentReassembler();
  final WireFragmentSplitter _splitter = WireFragmentSplitter();
  final Map<String, Completer<Map<String, dynamic>>> _pending = {};

  WsConnection? _connection;
  StreamSubscription<String>? _subscription;
  SessionTranscriptState _state;
  bool _boundClientTools = false;
  // Completes once this connection's client_tools.bind has settled (or the
  // server advertised no client-tool catalog, so no bind is needed). The
  // Android Sandbox executor is only bound after this, so PUT /runtime must
  // wait for it instead of racing into 400 executor_required.
  final Completer<void> _clientToolsBindSettled = Completer<void>();
  int _lastAckedPreviewProgress = 0;
  bool _disposed = false;
  bool _closeHandled = false;

  SessionTranscriptState get state => _state;
  bool get isConnected => _connection != null;

  /// Resolves when client_tools.bind has completed for this connection.
  Future<void> get clientToolsBindSettled => _clientToolsBindSettled.future;

  SessionVaultState? _vaultUnlockResult;

  /// Vault state returned by the latest `vault.unlock` reply on this connection.
  SessionVaultState? get vaultUnlockResult => _vaultUnlockResult;

  bool _vaultUnlockDeferred = false;
  bool _vaultUnlockInFlight = false;
  bool _vaultRetryAfterInFlight = false;
  Timer? _vaultUnlockRetryTimer;
  int _vaultUnlockDeferredRetries = 0;

  /// True when the latest vault.unlock was rejected because the runtime was
  /// not open yet (agent_init_deferred) and has not succeeded since.
  bool get vaultUnlockDeferred => _vaultUnlockDeferred;

  static const List<Duration> _deferredRetryDelays = [
    Duration(milliseconds: 300),
    Duration(seconds: 1),
    Duration(seconds: 2),
    Duration(seconds: 4),
    Duration(seconds: 8),
  ];

  void _cancelVaultUnlockRetry() {
    _vaultUnlockRetryTimer?.cancel();
    _vaultUnlockRetryTimer = null;
  }

  /// Called after PUT /runtime succeeds. Retries an unlock that was deferred,
  /// or marks an in-flight initial unlock to retry if it then returns deferred.
  Future<void> onRuntimeOpened() async {
    if (_disposed || _connection == null || vaultKeyProvider == null) return;
    if (_vaultUnlockDeferred) {
      _cancelVaultUnlockRetry();
      _vaultUnlockDeferredRetries = 0;
      await _unlockVaultOnce();
    } else if (_vaultUnlockInFlight) {
      _vaultRetryAfterInFlight = true;
    }
  }

  void _scheduleDeferredVaultUnlockRetry() {
    if (_disposed || _connection == null) return;
    if (_vaultRetryAfterInFlight) {
      _vaultRetryAfterInFlight = false;
      _cancelVaultUnlockRetry();
      _vaultUnlockRetryTimer = Timer(Duration.zero, () {
        _vaultUnlockRetryTimer = null;
        if (_disposed || _connection == null) return;
        unawaited(_unlockVaultOnce());
      });
      return;
    }
    if (_vaultUnlockDeferredRetries >= _deferredRetryDelays.length) return;
    final delay = _deferredRetryDelays[_vaultUnlockDeferredRetries++];
    _cancelVaultUnlockRetry();
    _vaultUnlockRetryTimer = Timer(delay, () {
      _vaultUnlockRetryTimer = null;
      if (_disposed || _connection == null) return;
      unawaited(_unlockVaultOnce());
    });
  }

  int _vaultUnlockCount = 0;

  Future<void> _unlockVaultOnce() async {
    _vaultUnlockCount++;
    _vaultUnlockInFlight = true;
    try {
      await _sendVaultUnlock();
    } finally {
      _vaultUnlockCount--;
      _vaultUnlockInFlight = _vaultUnlockCount > 0;
      if (!_vaultUnlockInFlight && !_vaultUnlockDeferred && _vaultRetryAfterInFlight) {
        _vaultRetryAfterInFlight = false;
      }
    }
  }

  Future<void> _sendVaultUnlock() async {
    final provider = vaultKeyProvider;
    if (provider == null) return;
    try {
      final key = await provider();
      if (key == null || key.isEmpty || _connection == null || _disposed) return;
      final result = await sendCommand('vault.unlock', {'key_hex': key});
      _vaultUnlockDeferred = false;
      _cancelVaultUnlockRetry();
      final status = result['vault_status']?.toString();
      if (status == null) return;
      _vaultUnlockResult = SessionVaultState(
        status: status,
        sealedVault: result['sealed_vault'] is String ? result['sealed_vault'] as String : null,
        surrogates: result['surrogates'] is List
            ? (result['surrogates'] as List)
                .whereType<Map>()
                .map((m) => VaultSurrogateInfo.fromJson(Map<String, dynamic>.from(m)))
                .toList()
            : const [],
      );
      if (_disposed) return;
      if (status != 'unlocked' && status != 'expired_process_incarnation') {
        _updateState(_reducer.appendVaultDiagnostic(_state, status));
      } else if (_state.vault?.status != status) {
        _updateState(_state.copyWith(vault: _vaultUnlockResult));
      }
    } catch (e) {
      // Best-effort unlock never tears down the session subscription.
      // The initial subscription can precede PUT /runtime. Retry if the
      // server answers agent_init_deferred; onRuntimeOpened retries immediately.
      if (e is ApiException &&
          (e.code == 'agent_init_deferred' || e.message.contains('agent_init_deferred'))) {
        _vaultUnlockDeferred = true;
        _scheduleDeferredVaultUnlockRetry();
      } else {
        _vaultUnlockDeferred = false;
        _cancelVaultUnlockRetry();
      }
    }
  }

  Future<void> _unlockVault() async {
    _vaultUnlockDeferredRetries = 0;
    _cancelVaultUnlockRetry();
    await _unlockVaultOnce();
  }

  /// Clears a stale `hostDetached` flag on cached reducer state after the
  /// Android Sandbox recovers so subsequent WS events do not re-assert it.
  void clearHostDetached() {
    if (_state.hostDetached) {
      _state = _state.copyWith(hostDetached: false);
    }
  }

  void _settleClientToolsBind() {
    if (!_clientToolsBindSettled.isCompleted) _clientToolsBindSettled.complete();
  }

  Future<void> connect() async {
    if (_connection != null) return;
    final query = <String, String>{
      'protocol': '2',
      'delivery_progress': 'true',
      if (_state.historyLineage != null && _state.historyLineage!.isNotEmpty)
        'history_lineage': _state.historyLineage!,
    };
    final uri = profile.webSocketUri('/api/v1/sessions/$sessionId/ws', query);
    final headers = buildUpgradeHeaders(profile, sessionCookie);
    _connection = await _connector.connect(uri, headers: headers);
    _subscription = _connection!.incoming.listen(
      _onRawFrame,
      onError: (Object error) => _handleClose('Session WebSocket error: $error'),
      onDone: () => _handleClose('Session WebSocket closed unexpectedly'),
    );
  }

  /// Submits a new user turn via `turn.submit`.
  ///
  /// `activate_if_idle` is deliberately never sent: the server only accepts it
  /// (when true) for `turn.queue` and rejects `turn.submit` with
  /// `invalid_request: Idle activation is only valid for turn.queue`.
  Future<Map<String, dynamic>> submitTurn(
    String text, {
    String? operationId,
  }) {
    return sendCommand(
      'turn.submit',
      buildTurnSubmitParams(text, operationId: operationId),
    );
  }

  /// Runs a slash command via `session.slash`.
  Future<Map<String, dynamic>> submitSlash(
    String command,
    String rawArgs, {
    String? operationId,
  }) {
    return sendCommand('session.slash', {
      'operation_id': operationId ?? generateUuidV4(),
      'commands': [
        {'command': command, 'raw_args': rawArgs},
      ],
    });
  }

  /// Cancels / interrupts the active turn via v0.6.19 `session.interrupt`.
  Future<Map<String, dynamic>> cancelTurn() {
    return sendCommand('session.interrupt', const <String, dynamic>{});
  }

  /// Replies to a pending tool permission request (`permission.reply`).
  Future<Map<String, dynamic>> replyPermission({
    required String requestId,
    required bool allow,
    String? userReason,
  }) {
    return sendCommand('permission.reply', {
      'request_id': requestId,
      if (_state.leaseId != null) 'lease_id': _state.leaseId,
      'decision': allow ? 'allow' : 'deny',
      if (userReason != null && userReason.trim().isNotEmpty)
        'user_reason': userReason.trim(),
    });
  }

  /// Replies to a pending round-limit pause (`round_limit.reply`).
  Future<Map<String, dynamic>> replyRoundLimit({
    required String requestId,
    required bool continueRunning,
  }) {
    return sendCommand('round_limit.reply', {
      'request_id': requestId,
      if (_state.leaseId != null) 'lease_id': _state.leaseId,
      'decision': continueRunning ? 'continue' : 'stop',
    });
  }

  /// Binds mobile client tools using the session's `catalog_digest`.
  Future<ClientToolBindResult> bindClientTools(String catalogDigest) async {
    final data = await sendCommand('client_tools.bind', {
      'client_id': clientId,
      'catalog_digest': catalogDigest,
    });
    final bind = ClientToolBindResult.fromJson(data);
    _updateState(_reducer.applyBindResult(_state, bind));
    return bind;
  }

  /// Answers or dismisses an `ask_user_question` client tool call.
  Future<Map<String, dynamic>> replyClientToolQuestion({
    required String invocationId,
    required bool dismissed,
    List<Map<String, dynamic>> answers = const [],
  }) {
    return sendCommand('client_tools.result', {
      if (_state.leaseId != null) 'lease_id': _state.leaseId,
      'invocation_id': invocationId,
      'result': {
        'dismissed': dismissed,
        'answers': dismissed ? const <Map<String, dynamic>>[] : answers,
      },
    });
  }

  /// Submits secret values via `client_tools.secret`. Secret values are never logged.
  Future<Map<String, dynamic>> submitClientToolSecret({
    required String invocationId,
    required Map<String, String> values,
    String? operationId,
  }) {
    return sendCommand('client_tools.secret', {
      'invocation_id': invocationId,
      'operation_id': operationId ?? generateUuidV4(),
      'values': values,
    });
  }

  /// Declines a secret request via `client_tools.result`.
  Future<Map<String, dynamic>> declineClientToolSecret({
    required String invocationId,
  }) {
    return sendCommand('client_tools.result', {
      if (_state.leaseId != null) 'lease_id': _state.leaseId,
      'invocation_id': invocationId,
      'result': {'status': 'declined'},
    });
  }

  /// Queries a retained interaction outcome (`permission` or `round_limit`)
  /// via `client_tools.decision` for recovery after an uncertain reply.
  Future<Map<String, dynamic>> queryClientToolDecision({
    required String kind,
    required String requestId,
  }) {
    return sendCommand('client_tools.decision', {
      'kind': kind,
      'request_id': requestId,
    });
  }

  /// Queries the outcome of a prior `client_tools.secret` operation via
  /// `client_tools.secret_operation` for recovery after an uncertain submit.
  Future<Map<String, dynamic>> querySecretOperation({
    required String operationId,
  }) {
    return sendCommand('client_tools.secret_operation', {
      'operation_id': operationId,
    });
  }

  Future<Map<String, dynamic>> sendCommand(
    String method,
    Map<String, dynamic> params,
  ) async {
    final conn = _connection;
    if (conn == null) {
      throw StateError('SessionWsClient is not connected');
    }
    final requestId = generateUuidV4();
    final completer = Completer<Map<String, dynamic>>();
    _pending[requestId] = completer;

    final envelope = <String, dynamic>{
      'v': 1,
      'type': 'command',
      'request_id': requestId,
      'method': method,
      'params': params,
    };

    for (final frame in _splitter.splitJson(envelope)) {
      conn.sendText(frame);
    }

    return completer.future.timeout(const Duration(seconds: 30));
  }

  void _onRawFrame(String raw) {
    final Map<String, dynamic>? frame;
    try {
      frame = _reassembler.pushFrame(raw);
    } catch (e) {
      _updateState(_reducer.applyMalformedRawFrame(
        _state,
        'Malformed session WebSocket frame',
        e.toString(),
      ));
      return;
    }
    if (frame == null) return;

    final type = frame['type']?.toString();
    if (type == 'result') {
      final requestId = frame['request_id']?.toString();
      final completer = requestId != null ? _pending.remove(requestId) : null;
      if (completer == null || completer.isCompleted) return;
      if (frame['ok'] == true) {
        final data = frame['data'];
        completer.complete(data is Map<String, dynamic> ? data : const <String, dynamic>{});
      } else {
        final err = frame['error'];
        final errMap = err is Map<String, dynamic> ? err : const <String, dynamic>{};
        completer.completeError(ApiException(
          statusCode: 400,
          code: (errMap['code'] ?? 'ws_command_failed').toString(),
          message: (errMap['message'] ?? 'Session command failed').toString(),
          kind: AuthFailureKind.serverError,
        ));
      }
      return;
    }

    final next = _reducer.applyFrame(_state, frame);
    _updateState(next);

    // Acknowledge preview_progress on model_observation frames so server
    // backpressure credit (PREVIEW_IN_FLIGHT = 8) stays open during streaming.
    if (type == 'event') {
      final rawData = frame['data'];
      if (rawData is Map<String, dynamic>) {
        final progress = (rawData['preview_progress'] as num?)?.toInt();
        if (progress != null && progress > _lastAckedPreviewProgress) {
          _lastAckedPreviewProgress = progress;
          _sendFireAndForgetCommand('display.ack', {'applied': progress});
        }
      }
    }

    if (type == 'subscribed') {
      unawaited(_unlockVault());
    }

    // Auto-bind client tools once subscribed if server advertises a catalog_digest.
    if (type == 'subscribed' &&
        !_boundClientTools &&
        next.catalogDigest != null &&
        next.catalogDigest!.isNotEmpty) {
      _boundClientTools = true;
      unawaited(bindClientTools(next.catalogDigest!).then<void>((_) {
        _settleClientToolsBind();
      }).catchError((Object e) {
        final detail = e is ApiException ? '${e.code}: ${e.message}' : '$e';
        _updateState(_state.copyWith(
          canInteract: false,
          lastError: 'Client tools binding failed: $detail',
        ));
        _settleClientToolsBind();
      }));
    } else if (type == 'subscribed' &&
        (next.catalogDigest == null || next.catalogDigest!.isEmpty)) {
      _settleClientToolsBind();
    }
  }

  void _sendFireAndForgetCommand(String method, Map<String, dynamic> params) {
    final conn = _connection;
    if (conn == null) return;
    final envelope = <String, dynamic>{
      'v': 1,
      'type': 'command',
      'request_id': generateUuidV4(),
      'method': method,
      'params': params,
    };
    for (final frame in _splitter.splitJson(envelope)) {
      conn.sendText(frame);
    }
  }

  void _updateState(SessionTranscriptState next) {
    _state = next;
    onStateChanged?.call(next);
  }

  void clearLastError() {
    if (_state.lastError == null) return;
    _updateState(_reducer.clearError(_state));
  }

  void _handleClose(String reason) {
    _cancelVaultUnlockRetry();
    _settleClientToolsBind();
    if (_closeHandled) return;
    _closeHandled = true;
    final error = StateError(reason);
    for (final c in _pending.values) {
      if (!c.isCompleted) c.completeError(error);
    }
    _pending.clear();
    _connection = null;
    if (!_disposed) {
      // Record unexpected disconnects even when idle and even if the client
      // immediately auto-reconnects, so Trace diagnostics keep the drop.
      _updateState(_reducer.applyTransportError(_state, reason));
    }
    if (!_disposed) {
      onDisconnected?.call();
    }
  }

  Future<void> dispose() async {
    _disposed = true;
    _cancelVaultUnlockRetry();
    _settleClientToolsBind();
    await _subscription?.cancel();
    _subscription = null;
    final conn = _connection;
    _connection = null;
    for (final c in _pending.values) {
      if (!c.isCompleted) c.completeError(StateError('SessionWsClient disposed'));
    }
    _pending.clear();
    await conn?.close();
  }
}
