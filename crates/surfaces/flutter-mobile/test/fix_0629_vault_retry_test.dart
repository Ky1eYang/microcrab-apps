import 'dart:async';
import 'dart:convert';

import 'package:flutter_test/flutter_test.dart';
import 'package:microcrab_mobile/auth/server_profile.dart';
import 'package:microcrab_mobile/connected/session_ws_client.dart';
import 'package:microcrab_mobile/connected/ws_transport.dart';

class _Conn implements WsConnection {
  final StreamController<String> ctrl = StreamController<String>.broadcast();
  final List<Map<String, dynamic>> unlocks = [];
  bool runtimeOpen = false;
  bool hold = false;
  String? permanentError;

  void push(Map<String, dynamic> f) {
    if (!ctrl.isClosed) ctrl.add(jsonEncode(f));
  }

  void reply(Map<String, dynamic> f, {String? error}) {
    push({
      'type': 'result',
      'request_id': f['request_id'],
      'ok': error == null,
      if (error == null)
        'data': {'vault_status': 'unlocked', 'surrogates': []}
      else
        'error': {'code': error, 'message': error},
    });
  }

  @override
  Stream<String> get incoming => ctrl.stream;

  @override
  void sendText(String data) {
    final f = jsonDecode(data) as Map<String, dynamic>;
    if (f['method'] != 'vault.unlock') return;
    unlocks.add(f);
    if (hold) return;
    final error = permanentError ?? (runtimeOpen ? null : 'agent_init_deferred');
    scheduleMicrotask(() => reply(f, error: error));
  }

  @override
  Future<void> close([int? code, String? reason]) async {
    if (!ctrl.isClosed) await ctrl.close();
  }
}

class _Connector implements WsConnector {
  _Connector(this.conn);
  final _Conn conn;
  @override
  Future<WsConnection> connect(Uri uri, {Map<String, String>? headers}) async => conn;
}

const _profile = ServerProfile(
  id: 'srv1',
  label: 'Test',
  serverUrl: 'https://example.test',
  originHeader: 'https://example.test',
);

Future<void> _tick([int ms = 20]) => Future<void>.delayed(Duration(milliseconds: ms));

Future<SessionWsClient> _start(_Conn conn) async {
  final ws = SessionWsClient(
    profile: _profile,
    sessionCookie: 'c',
    sessionId: 's1',
    clientId: 'client',
    connector: _Connector(conn),
    vaultKeyProvider: () async => 'a' * 64,
  );
  await ws.connect();
  conn.push({'type': 'subscribed', 'session_id': 's1', 'meta': {'session': {'id': 's1'}}});
  await _tick();
  return ws;
}

void main() {
  test('runtime open immediately retries a deferred vault.unlock', () async {
    final conn = _Conn();
    final ws = await _start(conn);
    expect(conn.unlocks.length, 1);
    expect(ws.vaultUnlockDeferred, isTrue);
    conn.runtimeOpen = true;
    await ws.onRuntimeOpened();
    expect(conn.unlocks.length, 2);
    expect(ws.vaultUnlockResult?.status, 'unlocked');
    expect(ws.vaultUnlockDeferred, isFalse);
    await _tick(400);
    expect(conn.unlocks.length, 2);
    await ws.onRuntimeOpened();
    expect(conn.unlocks.length, 2);
    await ws.dispose();
  });

  test('runtime open before the deferred reply arrives still retries', () async {
    final conn = _Conn()..hold = true;
    final ws = await _start(conn);
    expect(conn.unlocks.length, 1);
    conn.runtimeOpen = true;
    await ws.onRuntimeOpened();
    conn.hold = false;
    conn.reply(conn.unlocks.first, error: 'agent_init_deferred');
    await _tick(100);
    expect(conn.unlocks.length, 2);
    expect(ws.vaultUnlockResult?.status, 'unlocked');
    await ws.dispose();
  });

  test('agent_init_deferred is retried automatically', () async {
    final conn = _Conn();
    final ws = await _start(conn);
    conn.runtimeOpen = true;
    await _tick(450);
    expect(conn.unlocks.length, 2);
    expect(ws.vaultUnlockResult?.status, 'unlocked');
    await ws.dispose();
  });

  test('other unlock errors are not retried and dispose cancels retries', () async {
    final other = _Conn()..permanentError = 'caller_key_mismatch';
    final a = await _start(other);
    await _tick(400);
    expect(other.unlocks.length, 1);
    await a.dispose();

    final conn = _Conn();
    final b = await _start(conn);
    await b.dispose();
    await _tick(400);
    expect(conn.unlocks.length, 1);
  });
}
