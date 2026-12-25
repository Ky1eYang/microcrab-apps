import 'dart:async';
import 'dart:convert';
import 'dart:io';

import '../auth/server_profile.dart';
import 'android_sandbox_host.dart';
import 'models.dart';
import 'wire_fragment.dart';
import 'ws_transport.dart';

/// Global WebSocket client for `/api/v1/ws`.
///
/// Supports `sessions.watch` and Android Sandbox `conversation.binding` / `conversation.attach`.
/// Commands on `/api/v1/ws` intentionally omit `session_id`.
class GlobalWsClient {
  GlobalWsClient({
    required this.profile,
    this.sessionCookie,
    WsConnector? connector,
    this.onSessionsChanged,
    this.onResyncRequired,
    this.onDisconnected,
    this.onError,
  }) : _connector = connector ?? DartIoWsConnector();

  final ServerProfile profile;
  /// Session cookie token, or null/empty for no-auth servers (no Cookie header).
  final String? sessionCookie;
  final WsConnector _connector;
  final void Function()? onSessionsChanged;
  final void Function()? onResyncRequired;
  final void Function()? onDisconnected;
  final void Function(String message)? onError;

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
      onError: (Object error) => _failPending('Global WebSocket error: $error'),
      onDone: () => _failPending('Global WebSocket closed'),
    );
  }

  Future<void> watchSessions() async {
    await sendCommand('sessions.watch', const <String, dynamic>{});
  }

  final Map<String, _SandboxAttachment> _sandboxes = {};

  /// Binds an Android Sandbox conversation (`host_flavor: browser_sandbox`).
  Future<ConversationBindingResult> bindSandboxConversation({
    required String conversationId,
    required String browserId,
    required String workspaceId,
  }) async {
    final data = await sendCommand('conversation.binding', {
      'conversation_id': conversationId,
      'browser_id': browserId,
      'workspace_id': workspaceId,
      'host_flavor': 'browser_sandbox',
    });
    return ConversationBindingResult.fromJson(conversationId, data);
  }

  /// Binds and attaches the local [AndroidSandboxHost] for [conversationId].
  ///
  /// The host is registered before `conversation.attach` is sent so early
  /// `recovery` / `process_inventory` / `status` / `ping` frames are answered
  /// with the incoming `connection_generation`.
  Future<Map<String, dynamic>> attachSandbox({
    required String conversationId,
    required String browserId,
    required String workspaceId,
    required Directory baseDir,
  }) async {
    final binding = await bindSandboxConversation(
      conversationId: conversationId,
      browserId: browserId,
      workspaceId: workspaceId,
    );
    final host = AndroidSandboxHost(
      browserId: browserId,
      workspaceId: workspaceId,
      baseDir: baseDir,
      onDiagnostic: onError,
    );
    await host.prepare();
    final attachment = _SandboxAttachment(host: host, scope: binding.scope);
    _sandboxes[conversationId] = attachment;
    try {
      final attached = await sendCommand('conversation.attach', {
        'conversation_id': conversationId,
        'descriptor': host.descriptor(),
        'lease_generation': host.lease,
        'host_flavor': 'browser_sandbox',
        'force_takeover': false,
      });
      attachment.generation = attached['connection_generation']?.toString();
      attachment.attached = attached['attached'] != false;
      return attached;
    } catch (_) {
      _sandboxes.remove(conversationId);
      await host.close();
      rethrow;
    }
  }

  bool isSandboxAttached(String conversationId) =>
      _sandboxes[conversationId]?.attached == true;

  void sendHostFrame(
    String conversationId,
    String connectionGeneration,
    Map<String, dynamic> frame,
  ) {
    final conn = _connection;
    if (conn == null) return;
    // conversation_host replies are sent as plain envelopes, never wire.part.
    conn.sendText(jsonEncode({
      'lane': 'conversation_host',
      'conversation_id': conversationId,
      'connection_generation': connectionGeneration,
      'frame': frame,
    }));
  }

  void _onHostLane(Map<String, dynamic> envelope) {
    final id = envelope['conversation_id']?.toString();
    final generation = envelope['connection_generation']?.toString();
    final frame = envelope['frame'];
    if (id == null || generation == null || frame is! Map) return;
    final attachment = _sandboxes[id];
    if (attachment == null) return;
    final body = Map<String, dynamic>.from(frame);
    if (attachment.generation == null) {
      final method = body['method'];
      final methodName = method is Map ? method['method']?.toString() : null;
      final early = body['lease_generation'] == attachment.host.lease &&
          (body['kind'] == 'ping' ||
              body['kind'] == 'status' ||
              (body['kind'] == 'request' &&
                  (methodName == 'recovery' || methodName == 'process_inventory')));
      if (!early) return;
    } else if (attachment.generation != generation) {
      return;
    }
    unawaited(attachment.host
        .handle(body, attachment.scope, (reply) async {
          sendHostFrame(id, generation, reply);
        })
        .catchError((Object e) {
          onError?.call('Sandbox host error: $e');
        }));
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
    final Map<String, dynamic>? frame;
    try {
      frame = _reassembler.pushFrame(raw);
    } catch (e) {
      onError?.call('Malformed global WebSocket frame: $e');
      return;
    }
    if (frame == null) return;

    if (frame['lane'] == 'conversation_host') {
      _onHostLane(frame);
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

    if (type == 'error') {
      final err = frame['error'];
      final msg = err is Map
          ? (err['message'] ?? err['code'] ?? 'Global WebSocket error').toString()
          : 'Global WebSocket error';
      onError?.call(msg);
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

class _SandboxAttachment {
  _SandboxAttachment({required this.host, required this.scope});
  final AndroidSandboxHost host;
  final Map<String, dynamic> scope;
  String? generation;
  bool attached = false;
}
