import 'dart:async';
import 'dart:io';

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
  _DartIoWsConnection(this._socket)
      : _incoming = _socket
            .where((event) => event is String)
            .cast<String>()
            .asBroadcastStream();

  final WebSocket _socket;
  final Stream<String> _incoming;

  @override
  Stream<String> get incoming => _incoming;

  @override
  void sendText(String data) {
    _socket.add(data);
  }

  @override
  Future<void> close([int? code, String? reason]) => _socket.close(code, reason);
}

class DartIoWsConnector implements WsConnector {
  @override
  Future<WsConnection> connect(Uri uri, {required Map<String, String> headers}) async {
    final socket = await WebSocket.connect(uri.toString(), headers: headers);
    return _DartIoWsConnection(socket);
  }
}
