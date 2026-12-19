import 'dart:async';

import '../auth/cookie_extractor.dart';
import '../auth/server_profile.dart';
import 'models.dart';
import 'session_reducer.dart';
import 'wire_fragment.dart';
import 'ws_transport.dart';

/// Session WebSocket client for `/api/v1/sessions/{id}/ws?protocol=2`.
class SessionWsClient {
  SessionWsClient({
    required this.profile,
    required this.sessionCookie,
    required this.sessionId,
    required this.clientId,
    this.initialHistoryLineage,
    WsConnector? connector,
    SessionStateReducer? reducer,
    this.onStateChanged,
    this.onDisconnected,
  })  : _connector = connector ?? DartIoWsConnector(),
        _reducer = reducer ?? const SessionStateReducer(),
        _state = SessionTranscriptState(
          sessionId: sessionId,
          historyLineage: initialHistoryLineage,
        );

  final ServerProfile profile;
  final String sessionCookie;
  final String sessionId;
  final String clientId;
  final String? initialHistoryLineage;
  final WsConnector _connector;
  final SessionStateReducer _reducer;
  final void Function(SessionTranscriptState state)? onStateChanged;
  final void Function()? onDisconnected;

  final WireFragmentReassembler _reassembler = WireFragmentReassembler();
  final WireFragmentSplitter _splitter = WireFragmentSplitter();
  final Map<String, Completer<Map<String, dynamic>>> _pending = {};

  WsConnection? _connection;
  StreamSubscription<String>? _subscription;
  SessionTranscriptState _state;
  bool _boundClientTools = false;

  SessionTranscriptState get state => _state;
  bool get isConnected => _connection != null;

  Future<void> connect() async {
    if (_connection != null) return;
    final query = <String, String>{
      'protocol': '2',
      'delivery_progress': 'true',
      if (_state.historyLineage != null && _state.historyLineage!.isNotEmpty)
        'history_lineage': _state.historyLineage!,
    };
    final uri = profile.webSocketUri('/api/v1/sessions/$sessionId/ws', query);
    final headers = <String, String>{
      'Origin': profile.normalizedOrigin,
      'Cookie': '$kMicrocrabSessionCookieName=$sessionCookie',
    };
    _connection = await _connector.connect(uri, headers: headers);
    _subscription = _connection!.incoming.listen(
      _onRawFrame,
      onError: (_) => _handleClose('Session WebSocket error'),
      onDone: () => _handleClose('Session WebSocket closed'),
    );
  }

  /// Submits a new user turn via `turn.submit`.
  Future<Map<String, dynamic>> submitTurn(
    String text, {
    String? operationId,
    bool activateIfIdle = true,
  }) {
    return sendCommand('turn.submit', {
      'input': {
        'parts': [
          {'type': 'text', 'text': text},
        ],
        'variables': const <String, dynamic>{},
      },
      'operation_id': operationId ?? generateUuidV4(),
      'activate_if_idle': activateIfIdle,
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
    final frame = _reassembler.pushFrame(raw);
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

    // Auto-bind client tools once subscribed if server advertises a catalog_digest.
    if (type == 'subscribed' &&
        !_boundClientTools &&
        next.catalogDigest != null &&
        next.catalogDigest!.isNotEmpty) {
      _boundClientTools = true;
      unawaited(bindClientTools(next.catalogDigest!).catchError((_) {
        return const ClientToolBindResult(role: 'observer', canInteract: false);
      }));
    }
  }

  void _updateState(SessionTranscriptState next) {
    _state = next;
    onStateChanged?.call(next);
  }

  void _handleClose(String reason) {
    final error = StateError(reason);
    for (final c in _pending.values) {
      if (!c.isCompleted) c.completeError(error);
    }
    _pending.clear();
    _connection = null;
    onDisconnected?.call();
  }

  Future<void> dispose() async {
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
