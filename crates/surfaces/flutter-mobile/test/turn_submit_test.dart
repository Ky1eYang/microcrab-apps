import 'dart:async';
import 'dart:convert';

import 'package:flutter_test/flutter_test.dart';
import 'package:microcrab_mobile/auth/server_profile.dart';
import 'package:microcrab_mobile/connected/session_ws_client.dart';
import 'package:microcrab_mobile/connected/ws_transport.dart';

class _Conn implements WsConnection {
  final StreamController<String> _incoming = StreamController<String>();
  final List<Map<String, dynamic>> sent = [];

  @override
  Stream<String> get incoming => _incoming.stream;

  @override
  void sendText(String data) {
    final frame = jsonDecode(data) as Map<String, dynamic>;
    sent.add(frame);
    scheduleMicrotask(() {
      if (!_incoming.isClosed) {
        _incoming.add(jsonEncode({
          'type': 'result',
          'v': 1,
          'request_id': frame['request_id'],
          'ok': true,
          'data': <String, dynamic>{},
        }));
      }
    });
  }

  @override
  Future<void> close([int? code, String? reason]) async {
    if (!_incoming.isClosed) await _incoming.close();
  }
}

class _Connector implements WsConnector {
  final _Conn conn = _Conn();

  @override
  Future<WsConnection> connect(Uri uri, {required Map<String, String> headers}) async => conn;
}

void main() {
  const profile = ServerProfile(
    id: 'srv',
    label: 'LAN',
    serverUrl: 'http://192.168.1.50:4096',
    originHeader: 'http://192.168.1.50:4096',
  );

  test('buildTurnSubmitParams has input.parts/variables + operation_id, no activate_if_idle', () {
    final params = buildTurnSubmitParams('hello', operationId: 'op-1');
    expect(params.keys.toSet(), {'input', 'operation_id'});
    expect(params.containsKey('activate_if_idle'), isFalse);
    expect(params['operation_id'], 'op-1');
    final input = params['input'] as Map<String, dynamic>;
    expect(input['parts'], [
      {'type': 'text', 'text': 'hello'},
    ]);
    expect(input['variables'], <String, dynamic>{});
    final generated = buildTurnSubmitParams('x');
    expect(generated['operation_id'], isA<String>());
    expect((generated['operation_id'] as String).isNotEmpty, isTrue);
  });

  test('turn.submit frame on the wire never contains activate_if_idle', () async {
    final connector = _Connector();
    final ws = SessionWsClient(
      profile: profile,
      sessionCookie: null,
      sessionId: 's1',
      clientId: 'c1',
      connector: connector,
    );
    await ws.connect();
    await ws.submitTurn('First_message_alpha', operationId: 'op-42');
    final frame = connector.conn.sent.singleWhere((f) => f['method'] == 'turn.submit');
    expect(frame['type'], 'command');
    expect(frame['v'], 1);
    final params = frame['params'] as Map<String, dynamic>;
    expect(params.containsKey('activate_if_idle'), isFalse);
    expect(jsonEncode(frame).contains('activate_if_idle'), isFalse);
    expect(params['operation_id'], 'op-42');
    expect(params['input'], {
      'parts': [
        {'type': 'text', 'text': 'First_message_alpha'},
      ],
      'variables': <String, dynamic>{},
    });
    await ws.dispose();
  });
}
