import 'dart:async';

import '../auth/server_profile.dart';
import 'models.dart';
import 'wire_fragment.dart';
import 'ws_transport.dart';

/// Global WebSocket client for `/api/v1/ws`.
///
/// Supports `sessions.watch` and server-owned Chat Only `conversation.binding`.
/// Commands on `/api/v1/ws` intentionally omit `session_id`.
class GlobalWsClient {
  GlobalWsClient({
    required this.profile,
    this.sessionCookie,
    WsConnector? connector,
    this.onSessionsChanged,
    this.onResyncRequired,
    this.onDisconnected,
  }) : _connector = connector ?? DartIoWsConnector();

  final ServerProfile profile;
  /// Session cookie token, or null/empty for no-auth servers (no Cookie header).
  final String? sessionCookie;
  final WsConnector _connector;
  final void Function()? onSessionsChanged;
  final void Function()? onResyncRequired;
  final void Function()? onDisconnected;

  final WireFragmentReassembler _reassembler = WireFragmentReassembler();
  final WireFragmentSplitter _splitter = WireFragmentSplitter();
  final Map<String, Completer<Map<String, dynamic>>> _pending = {};

  WsConnection? _connection;
  StreamSubscription<String>? _subscription;
  bool _disposed = false;

  bool get isConnected => _connection != null;

  Future<void> connect() async {
    if (_connection != null) return;
    final uri = profile.webSocketUri('/api/v1/ws');
    final headers = buildUpgradeHeaders(profile, sessionCookie);
    _connection = await _connector.connect(uri, headers: headers);
    _subscription = _connection!.incoming.listen(
      _onRawFrame,
      onError: (_) => _failPending('Global WebSocket error'),
      onDone: () => _failPending('Global WebSocket closed'),
    );
  }

  Future<void> watchSessions() async {
    await sendCommand('sessions.watch', const <String, dynamic>{});
  }

  /// Binds a server-owned Chat Only conversation on `/api/v1/ws`.
  Future<ConversationBindingResult> bindChatOnlyConversation({
    required String conversationId,
    required String browserId,
    required String workspaceId,
  }) async {
    final data = await sendCommand('conversation.binding', {
      'conversation_id': conversationId,
      'browser_id': browserId,
      'workspace_id': workspaceId,
      'host_flavor': 'chat_only',
    });
    return ConversationBindingResult.fromJson(conversationId, data);
  }

  Future<Map<String, dynamic>> sendCommand(
    String method,
    Map<String, dynamic> params,
  ) async {
    final conn = _connection;
    if (conn == null) {
      throw StateError('GlobalWsClient is not connected');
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

    // Ignore unknown conversation_host lane frames (server-owned Chat Only does not require replies).
    if (frame['lane'] == 'conversation_host') {
      return;
    }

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
          message: (errMap['message'] ?? 'WebSocket command failed').toString(),
          kind: AuthFailureKind.serverError,
        ));
      }
      return;
    }

    if (type == 'event') {
      final eventName = frame['event']?.toString();
      if (eventName == 'sessions.changed') {
        onSessionsChanged?.call();
      } else if (eventName == 'resync_required') {
        onResyncRequired?.call();
      }
    }
  }

  void _failPending(String reason) {
    final wasConnected = _connection != null;
    final error = StateError(reason);
    for (final c in _pending.values) {
      if (!c.isCompleted) c.completeError(error);
    }
    _pending.clear();
    _connection = null;
    if (wasConnected && !_disposed) {
      onDisconnected?.call();
    }
  }

  Future<void> dispose() async {
    _disposed = true;
    await _subscription?.cancel();
    _subscription = null;
    final conn = _connection;
    _connection = null;
    _failPending('GlobalWsClient disposed');
    await conn?.close();
  }
}
