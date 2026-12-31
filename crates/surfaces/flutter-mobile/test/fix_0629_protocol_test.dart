import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:microcrab_mobile/connected/android_sandbox_host.dart';
import 'package:microcrab_mobile/connected/global_ws_client.dart';
import 'package:microcrab_mobile/connected/models.dart';
import 'package:microcrab_mobile/connected/ws_transport.dart';
import 'package:microcrab_mobile/auth/server_profile.dart';

const _profile = ServerProfile(
  id: 'srv-fix',
  label: 'Local',
  serverUrl: 'http://127.0.0.1:18080',
  originHeader: 'http://127.0.0.1:18080',
);

class _Backend implements AndroidHostBackend {
  _Backend(this.recoveryOk);
  final Object? recoveryOk;

  @override
  Future<Map<String, dynamic>> prepareWorkspace({
    required String profileId,
    required String ownerId,
    required String workspaceId,
  }) async =>
      const {'workspaceRoot': '/workspace', 'ready': true};

  @override
  Future<List<Map<String, dynamic>>> handleHostFrame({
    required String profileId,
    required String ownerId,
    required String workspaceId,
    required String leaseGeneration,
    required Map<String, dynamic> scope,
    required Map<String, dynamic> frame,
  }) async {
    final method = frame['method'];
    final name = method is Map ? method['method'] : null;
    if (frame['kind'] == 'ping') {
      return [
        {'kind': 'pong', 'lease_generation': leaseGeneration},
      ];
    }
    return [
      {
        'kind': 'response',
        'request_id': frame['request_id'],
        'operation_id': frame['operation_id'],
        'result': {'Ok': name == 'recovery' ? recoveryOk : <String, dynamic>{}},
      },
    ];
  }

  @override
  Future<bool> cancelExecution({
    required String profileId,
    required String ownerId,
    required String workspaceId,
    int? handle,
    String? operationId,
  }) async =>
      true;

  @override
  Future<void> closeWorkspace({
    required String profileId,
    required String ownerId,
    required String workspaceId,
  }) async {}

  @override
  Future<Map<String, dynamic>> probeIsolation() async => const {};
}

class _Conn implements WsConnection {
  _Conn(this.onFrame);
  final void Function(Map<String, dynamic> frame, _Conn conn) onFrame;
  final StreamController<String> _incoming = StreamController<String>.broadcast();
  final List<Map<String, dynamic>> sent = [];

  void push(Map<String, dynamic> frame) {
    if (!_incoming.isClosed) _incoming.add(jsonEncode(frame));
  }

  @override
  Stream<String> get incoming => _incoming.stream;

  @override
  void sendText(String data) {
    final decoded = jsonDecode(data) as Map<String, dynamic>;
    sent.add(decoded);
    onFrame(decoded, this);
  }

  @override
  Future<void> close([int? code, String? reason]) async {
    if (!_incoming.isClosed) await _incoming.close();
  }
}

class _Connector implements WsConnector {
  _Connector(this.onFrame);
  final void Function(Map<String, dynamic> frame, _Conn conn) onFrame;

  @override
  Future<WsConnection> connect(Uri uri, {required Map<String, String> headers}) async =>
      _Conn((frame, c) => onFrame(frame, c));
}

Future<List<Map<String, dynamic>>> _recoveryReplies(Object? recoveryOk) async {
  late _Conn conn;
  final connector = _Connector((frame, c) {
    conn = c;
    final reqId = frame['request_id'];
    if (frame['method'] == 'conversation.binding') {
      scheduleMicrotask(() => conn.push({
            'type': 'result',
            'v': 1,
            'request_id': reqId,
            'ok': true,
            'data': {
              'host_flavor': 'android_sandbox',
              'scope_version': 3,
              'scope_kind': 'conversation',
              'binding_id': 'b1',
              'backend_id': 'bk1',
              'conversation_id': 'conv-1',
            },
          }));
    } else if (frame['method'] == 'conversation.attach') {
      final lease = frame['params']['lease_generation'];
      scheduleMicrotask(() {
        conn.push({
          'lane': 'conversation_host',
          'conversation_id': 'conv-1',
          'connection_generation': '1',
          'frame': {
            'kind': 'request',
            'request_id': 'rec-1',
            'operation_id': 'op-rec',
            'lease_generation': lease,
            'method': {'method': 'recovery'},
          },
        });
        conn.push({
          'type': 'result',
          'v': 1,
          'request_id': reqId,
          'ok': true,
          'data': {'attached': true, 'connection_generation': '1'},
        });
      });
    }
  });
  final gw = GlobalWsClient(profile: _profile, connector: connector, hostBackend: _Backend(recoveryOk));
  await gw.connect();
  await gw.attachSandbox(
    profileId: 'p1',
    ownerId: 'u1',
    conversationId: 'conv-1',
    hostId: 'h1',
    workspaceId: 'w1',
  );
  await Future<void>.delayed(const Duration(milliseconds: 20));
  final replies = conn.sent
      .where((f) => f['lane'] == 'conversation_host')
      .map((f) => Map<String, dynamic>.from(f['frame'] as Map))
      .where((f) => f['kind'] == 'response' && f['request_id'] == 'rec-1')
      .toList();
  await gw.dispose();
  return replies;
}

void main() {
  group('Android host recovery receipts', () {
    test('normalizeRecoveryReply unwraps the legacy object shape', () {
      final reply = normalizeRecoveryReply({
        'kind': 'response',
        'request_id': 'r',
        'result': {
          'Ok': {
            'receipts': [
              {'operation_id': 'op1'},
            ],
            'active_operations': <String>[],
          },
        },
      });
      expect((reply['result'] as Map)['Ok'], [
        {'operation_id': 'op1'},
      ]);
    });

    test('normalizeRecoveryReply leaves an array result unchanged', () {
      final input = {
        'kind': 'response',
        'result': {'Ok': <dynamic>[]},
      };
      expect(normalizeRecoveryReply(input), same(input));
    });

    test('legacy native object recovery reply is sent to the server as an array', () async {
      final replies = await _recoveryReplies({
        'receipts': <dynamic>[],
        'active_operations': <dynamic>[],
      });
      expect(replies, isNotEmpty);
      expect((replies.first['result'] as Map)['Ok'], isA<List>());
    });

    test('array recovery reply stays an array on the wire', () async {
      final replies = await _recoveryReplies(<dynamic>[]);
      expect(replies, isNotEmpty);
      expect((replies.first['result'] as Map)['Ok'], isA<List>());
    });

    test('Kotlin recovery handler returns the receipts array, not an object', () {
      final src = File(
        'android/app/src/main/kotlin/com/microcrab/microcrab_mobile/host/AndroidHostSupervisor.kt',
      ).readAsStringSync();
      final start = src.indexOf('"recovery" -> {');
      expect(start, greaterThan(0));
      final end = src.indexOf('"settle_unknown"', start);
      final body = src
          .substring(start, end)
          .split('\n')
          .where((l) => !l.trim().startsWith('//'))
          .join('\n');
      expect(body.contains('.put("receipts"'), isFalse);
      expect(body.contains('active_operations'), isFalse);
      expect(RegExp(r'\n\s*receipts\s*\n').hasMatch(body), isTrue);
    });
  });

  test('request_secret declares keys_pointer /secrets (server requires an array of {key})', () {
    final def = kMobileClientToolDefinitions.firstWhere((d) => d['name'] == 'request_secret');
    final interaction = def['interaction'] as Map;
    expect((interaction['secret_writes'] as Map)['keys_pointer'], '/secrets');
  });
}
