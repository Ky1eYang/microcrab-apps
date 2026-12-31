import 'dart:async';
import 'dart:convert';

import 'package:flutter_test/flutter_test.dart';
import 'package:microcrab_mobile/auth/server_profile.dart';
import 'package:microcrab_mobile/connected/api_client.dart';
import 'package:microcrab_mobile/connected/app_controller.dart';
import 'package:microcrab_mobile/connected/session_reducer.dart';
import 'package:microcrab_mobile/connected/session_vault.dart';
import 'package:microcrab_mobile/connected/session_ws_client.dart';
import 'package:microcrab_mobile/connected/vault_key.dart';
import 'package:microcrab_mobile/connected/ws_transport.dart';

class _Transport implements HttpTransport {
  final List<Map<String, String>> headers = [];
  final List<Uri> uris = [];

  @override
  Future<HttpResponseData> send({
    required String method,
    required Uri uri,
    required Map<String, String> headers,
    String? body,
    Duration timeout = const Duration(seconds: 30),
  }) async {
    this.headers.add(Map.of(headers));
    uris.add(uri);
    return const HttpResponseData(statusCode: 200, body: '{}', headers: {});
  }

  @override
  void close() {}
}

class _Conn implements WsConnection {
  final StreamController<String> incomingCtrl = StreamController<String>.broadcast();
  final List<Map<String, dynamic>> sent = [];

  void push(Map<String, dynamic> frame) => incomingCtrl.add(jsonEncode(frame));

  @override
  Stream<String> get incoming => incomingCtrl.stream;

  @override
  void sendText(String data) => sent.add(jsonDecode(data) as Map<String, dynamic>);

  @override
  Future<void> close([int? code, String? reason]) async {
    if (!incomingCtrl.isClosed) await incomingCtrl.close();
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
  serverUrl: 'https://zhihou.site',
  originHeader: 'https://zhihou.site',
);

const _key = 'bc897b87cc0491cb0c9b36c3707aeae6799f38103f14b2d2b11de0db92f31cd5';

void main() {
  group('caller vault key derivation (web vault-key.ts formula)', () {
    test('matches Node SHA-256 vectors', () {
      final seed = List<int>.generate(32, (i) => i + 1);
      expect(deriveCallerVaultKeyHex('https://zhihou.site/', 'tester', seed), _key);
      expect(
        deriveCallerVaultKeyHex('http://127.0.0.1:18080/', 'owner', List<int>.filled(32, 7)),
        '46d83d748ce4a870dc881ef02d7356a66b4922d6a6030e1576a41f3839b833f1',
      );
      expect(normalizeVaultApiBase(Uri.parse('https://Zhihou.site:443/x')), 'https://zhihou.site/');
    });

    test('seed persists per (server, owner) and differs across owners', () async {
      final store = MemoryVaultSeedStore();
      final keys = CallerVaultKeyStore(store: store);
      final a = await keys.keyHex(serverId: 'srv1', apiBase: Uri.parse('https://zhihou.site'), owner: 'alice');
      final again = await CallerVaultKeyStore(store: store)
          .keyHex(serverId: 'srv1', apiBase: Uri.parse('https://zhihou.site'), owner: 'alice');
      final b = await keys.keyHex(serverId: 'srv1', apiBase: Uri.parse('https://zhihou.site'), owner: 'bob');
      expect(a, again);
      expect(a, isNot(b));
      expect(a, matches(RegExp(r'^[0-9a-f]{64}$')));
      expect(store.values.keys, containsAll(['microcrab.vault.seed.v1.srv1.alice', 'microcrab.vault.seed.v1.srv1.bob']));
    });
  });

  group('REST vault header', () {
    test('sends X-MicroCrab-Vault-Key on owner /api/v1 calls', () async {
      final t = _Transport();
      final api = MicrocrabApiClient(profile: _profile, sessionCookie: 'c', transport: t)
        ..vaultKeyProvider = () async => _key;
      await api.listProjects();
      expect(t.headers.last['X-MicroCrab-Vault-Key'], _key);
      expect(t.headers.last['Origin'], 'https://zhihou.site');
    });

    test('omits header without provider or when provider fails', () async {
      final t = _Transport();
      final api = MicrocrabApiClient(profile: _profile, sessionCookie: 'c', transport: t);
      await api.listProjects();
      expect(t.headers.last.containsKey('X-MicroCrab-Vault-Key'), isFalse);
      api.vaultKeyProvider = () async => throw StateError('no storage');
      await api.listProjects();
      expect(t.headers.last.containsKey('X-MicroCrab-Vault-Key'), isFalse);
    });
  });

  group('vault.unlock after subscribe', () {
    test('sends vault.unlock after every subscribed frame', () async {
      final conn = _Conn();
      final ws = SessionWsClient(
        profile: _profile,
        sessionCookie: 'c',
        sessionId: 's1',
        clientId: 'client',
        connector: _Connector(conn),
        vaultKeyProvider: () async => _key,
      );
      await ws.connect();
      conn.push({'type': 'subscribed', 'session_id': 's1', 'meta': {'session': {'id': 's1'}}});
      await Future<void>.delayed(const Duration(milliseconds: 20));
      conn.push({'type': 'subscribed', 'session_id': 's1', 'meta': {'session': {'id': 's1'}}});
      await Future<void>.delayed(const Duration(milliseconds: 20));
      final unlocks = conn.sent.where((f) => f['method'] == 'vault.unlock').toList();
      expect(unlocks.length, 2);
      expect(unlocks.first['params'], {'key_hex': _key});
      final reply = unlocks.last;
      conn.push({
        'type': 'result',
        'request_id': reply['request_id'],
        'ok': true,
        'data': {'session_id': 's1', 'vault_status': 'caller_key_mismatch', 'sealed_vault': 'abc', 'surrogates': []},
      });
      await Future<void>.delayed(const Duration(milliseconds: 20));
      expect(ws.vaultUnlockResult?.status, 'caller_key_mismatch');
      expect(ws.state.diagnosticEvents.any((d) => d.kind == 'vault_status'), isTrue);
      await ws.dispose();
    });
  });

  group('session.vault parsing', () {
    test('parses vault from subscribed meta and session events', () {
      const reducer = SessionStateReducer();
      var state = const SessionTranscriptState(sessionId: 's1');
      state = reducer.applyFrame(state, {
        'type': 'subscribed',
        'session_id': 's1',
        'meta': {
          'session': {
            'id': 's1',
            'vault': {
              'status': 'awaiting_caller_key',
              'sealed_vault': 'TUMx',
              'surrogates': [
                {'surrogate': 'mc_vault_key_a1b2c3d4', 'kind': 'key', 'raw_bytes': 12, 'label': 'API key'},
              ],
            },
          },
        },
      });
      expect(state.vault?.status, 'awaiting_caller_key');
      expect(state.vault?.sealedVault, 'TUMx');
      expect(state.vault?.surrogates.single.label, 'API key');
      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'session.meta',
        'data': {
          'session': {
            'id': 's1',
            'vault': {'status': 'unlocked', 'sealed_vault': 'TUMx', 'surrogates': []},
          },
        },
      });
      expect(state.vault?.status, 'unlocked');
      expect(SessionVaultState.tryParse(null), isNull);
    });
  });

  test('vault_locked errors get a friendly message', () {
    final e = ApiException(
      statusCode: 400,
      code: 'vault_locked',
      message: 'Session vault is locked (caller_key_mismatch)',
      kind: AuthFailureKind.serverError,
    );
    expect(friendlyErrorMessage(e), contains('locked on this device'));
  });
}
