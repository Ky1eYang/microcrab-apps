import 'dart:async';
import 'dart:io';

import '../auth/cookie_extractor.dart';
import '../auth/server_profile.dart';
import '../auth/tls_pin.dart';

/// Bidirectional text WebSocket connection abstraction for testability.
abstract class WsConnection {
  Stream<String> get incoming;
  void sendText(String data);
  Future<void> close([int? code, String? reason]);
}

/// Factory creating authenticated WebSocket connections with explicit headers.
abstract class WsConnector {
  Future<WsConnection> connect(Uri uri, {required Map<String, String> headers});
}

class _DartIoWsConnection implements WsConnection {
  _DartIoWsConnection(WebSocket socket, [this._client]) : _socket = socket {
    // Subscribe to the socket immediately and buffer into a (pausing)
    // single-subscription controller. The previous asBroadcastStream() dropped
    // any frame that arrived before the client attached its listener.
    _socketSub = _socket.listen(
      (event) {
        if (event is String && !_incoming.isClosed) _incoming.add(event);
      },
      onError: (Object error, StackTrace stack) {
        if (!_incoming.isClosed) _incoming.addError(error, stack);
      },
      onDone: () {
        if (!_incoming.isClosed) _incoming.close();
      },
    );
  }

  final WebSocket _socket;
  final HttpClient? _client;
  late final StreamSubscription<dynamic> _socketSub;
  final StreamController<String> _incoming = StreamController<String>();

  @override
  Stream<String> get incoming => _incoming.stream;

  @override
  void sendText(String data) {
    _socket.add(data);
  }

  @override
  Future<void> close([int? code, String? reason]) async {
    await _socketSub.cancel();
    if (!_incoming.isClosed) unawaited(_incoming.close());
    await _socket.close(code, reason);
    _client?.close(force: true);
  }
}

class DartIoWsConnector implements WsConnector {
  DartIoWsConnector({this.profile});

  /// When non-null and [profile.pinnedCertSha256] is configured, allows that
  /// exact leaf certificate SHA-256 for [profile.baseUri]'s `host:port` only.
  /// Otherwise strict platform CA trust is enforced.
  final ServerProfile? profile;

  @override
  Future<WsConnection> connect(Uri uri, {required Map<String, String> headers}) async {
    final client = HttpClient();
    final p = profile;
    if (p != null && p.pinnedCertSha256 != null && p.pinnedCertSha256!.isNotEmpty) {
      client.badCertificateCallback = pinnedBadCertificateCallback(p);
    }
    try {
      final socket = await WebSocket.connect(
        uri.toString(),
        headers: headers,
        customClient: client,
      );
      return _DartIoWsConnection(socket, client);
    } catch (_) {
      client.close(force: true);
      rethrow;
    }
  }
}

/// Builds WebSocket upgrade headers: always a single explicit Origin, and a
/// Cookie header only when a non-empty session cookie is available (no-auth
/// LAN servers are contacted without any Cookie header).
Map<String, String> buildUpgradeHeaders(ServerProfile profile, String? sessionCookie) {
  final headers = <String, String>{
    'Origin': profile.normalizedOrigin,
  };
  final token = sessionCookie?.trim();
  if (token != null && token.isNotEmpty) {
    headers['Cookie'] = '$kMicrocrabSessionCookieName=$token';
  }
  return headers;
}
