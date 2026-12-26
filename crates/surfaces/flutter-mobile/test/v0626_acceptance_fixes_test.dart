import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:microcrab_mobile/auth/cookie_extractor.dart';
import 'package:microcrab_mobile/auth/credential_store.dart';
import 'package:microcrab_mobile/auth/server_profile.dart';
import 'package:microcrab_mobile/connected/android_sandbox_host.dart';
import 'package:microcrab_mobile/connected/api_client.dart';
import 'package:microcrab_mobile/connected/app_controller.dart';
import 'package:microcrab_mobile/connected/global_ws_client.dart';
import 'package:microcrab_mobile/connected/models.dart';
import 'package:microcrab_mobile/connected/session_reducer.dart';
import 'package:microcrab_mobile/connected/ws_transport.dart';

const _profile = ServerProfile(
  id: 'srv-acc',
  label: 'Local',
  serverUrl: 'http://127.0.0.1:18080',
  originHeader: 'http://127.0.0.1:18080',
);

class _NoopCookies implements CookieExtractor {
  @override
  Future<String?> readSessionCookie(Uri serverUri) async => 'tok';

  @override
  Future<void> clearCookies(Uri serverUri) async {}
}

class _FakeBackend implements AndroidHostBackend {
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
  }) async =>
      const [];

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

class _FakeHttp implements HttpTransport {
  _FakeHttp(this.handler);
  final Future<HttpResponseData> Function(String method, Uri uri, String? body) handler;

  @override
  Future<HttpResponseData> send({
    required String method,
    required Uri uri,
    required Map<String, String> headers,
    String? body,
    Duration timeout = const Duration(seconds: 30),
  }) =>
      handler(method, uri, body);

  @override
  void close() {}
}

class _FakeConn implements WsConnection {
  _FakeConn(this.onFrame);
  final void Function(Map<String, dynamic> frame, _FakeConn conn) onFrame;
  final StreamController<String> _incoming = StreamController<String>.broadcast();
  bool closed = false;

  void push(Map<String, dynamic> frame) {
    if (!closed && !_incoming.isClosed) _incoming.add(jsonEncode(frame));
  }

  @override
  Stream<String> get incoming => _incoming.stream;

  @override
  void sendText(String data) {
    final decoded = jsonDecode(data) as Map<String, dynamic>;
    onFrame(decoded, this);
  }

  @override
  Future<void> close([int? code, String? reason]) async {
    closed = true;
    if (!_incoming.isClosed) await _incoming.close();
  }
}

class _FakeConnector implements WsConnector {
  _FakeConnector(this.onFrame, {this.onConnect});
  final void Function(Uri uri, Map<String, dynamic> frame, _FakeConn conn) onFrame;
  final void Function(Uri uri, _FakeConn conn)? onConnect;

  @override
  Future<WsConnection> connect(Uri uri, {required Map<String, String> headers}) async {
    final conn = _FakeConn((frame, c) => onFrame(uri, frame, c));
    onConnect?.call(uri, conn);
    return conn;
  }
}

HttpResponseData _json(int status, Object body) =>
    HttpResponseData(statusCode: status, body: jsonEncode(body));

void main() {
  group('NativeSession flavor boundaries (261219-5 preserved)', () {
    test('android_sandbox and project sessions require runtime; browser_sandbox stays read-only', () {
      const android = NativeSession(
        id: 'a1',
        title: 'Android',
        hostFlavor: 'android_sandbox',
      );
      expect(android.isAndroidSandbox, isTrue);
      expect(android.isBrowserSandbox, isFalse);
      expect(android.requiresRuntimeOpen, isTrue);

      const web = NativeSession(
        id: 'w1',
        title: 'Web',
        hostFlavor: 'browser_sandbox',
      );
      expect(web.isBrowserSandbox, isTrue);
      expect(web.requiresRuntimeOpen, isFalse);

      const proj = NativeSession(
        id: 'p1',
        title: 'Project',
        projectId: 'proj-1',
        hostFlavor: 'grpc',
      );
      expect(proj.isProjectSession, isTrue);
      expect(proj.requiresRuntimeOpen, isTrue);
    });
  });

  group('Slash catalog parsing and feedback', () {
    const reducer = SessionStateReducer();

    test('parses nested slash_catalog/items/commands and preserves on session.meta', () {
      var state = reducer.applyFrame(const SessionTranscriptState(sessionId: 's1'), {
        'type': 'subscribed',
        'session_id': 's1',
        'meta': {
          'session': {
            'id': 's1',
            'commands': {
              'items': [
                {'name': 'goal', 'owner': 'agent'},
              ],
            },
          },
        },
      });
      expect(state.slashCatalog.map((e) => e.name), ['goal']);

      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'session.meta',
        'data': {
          'session': {'id': 's1', 'title': 'Renamed', 'status': 'idle'},
        },
      });
      expect(state.slashCatalog.map((e) => e.name), ['goal']);
    });

    test('slashTurnFeedback only shows ephemeral or rejected output, never result.content', () {
      expect(
        slashTurnFeedback({
          'method': 'session.slash',
          'status': 'completed',
          'result': {
            'content': 'Assistant reply should NOT appear as toast',
            'slash': {
              'command': 'goal',
              'visibility': 'recorded',
              'output': '',
            },
          },
        }),
        isNull,
      );

      expect(
        slashTurnFeedback({
          'method': 'session.slash',
          'status': 'completed',
          'result': {
            'slash': {
              'command': 'goal',
              'control_outputs': [
                {
                  'command': 'goal',
                  'visibility': 'ephemeral',
                  'output': 'No active Coding goal.',
                },
              ],
            },
          },
        }),
        '/goal: No active Coding goal.',
      );

      expect(
        slashTurnFeedback({
          'method': 'session.slash',
          'status': 'completed',
          'result': {
            'slash': {
              'command': 'goal',
              'rejected': true,
              'output': 'Goal rejected.',
            },
          },
        }),
        '/goal: Goal rejected.',
      );
    });

    test('completed turn clears stale lastError and hostDetached; readiness clears hostDetached', () {
      var state = const SessionTranscriptState(
        sessionId: 's1',
        lastError: 'stale',
        hostDetached: true,
      );
      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'host_connection',
        'data': {
          'readiness': {'ready': true},
        },
      });
      expect(state.hostDetached, isFalse);

      state = state.copyWith(hostDetached: true);
      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'client_tools.lease_changed',
        'data': {'can_interact': true, 'executor_connected': true},
      });
      expect(state.hostDetached, isFalse);

      state = state.copyWith(hostDetached: true);
      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'turn',
        'data': {'status': 'completed'},
      });
      expect(state.hostDetached, isFalse);
      expect(state.lastError, isNull);
    });
  });

  group('AppController runtime ordering, dedupe, and read-only safety', () {
    late Directory tmpDir;

    setUp(() async {
      tmpDir = await Directory.systemTemp.createTemp('mc_acc_261226_');
    });

    tearDown(() async {
      if (tmpDir.existsSync()) await tmpDir.delete(recursive: true);
    });

    test('android_sandbox waits for client_tools.bind before PUT /runtime and deduplicates opens', () async {
      final order = <String>[];
      var runtimePuts = 0;

      final http = _FakeHttp((method, uri, body) async {
        if (uri.path == '/api/v1/identity') return _json(200, {'id': 'u1', 'user_id': 'u1'});
        if (uri.path == '/api/v1/projects') return _json(200, {'items': []});
        if (uri.path == '/api/v1/sessions' && method == 'GET') {
          return _json(200, {'items': [], 'complete': true, 'unavailable': []});
        }
        if (uri.path.endsWith('/agents')) {
          return _json(200, {
            'items': [
              {
                'component': 'sha256:c1',
                'name': 'coding',
                'modes': [
                  {'name': 'default', 'role': 'main_agent'},
                ],
              },
            ],
            'unavailable': 0,
          });
        }
        if (uri.path == '/api/v1/settings') return _json(200, {'effective': {}});
        if (uri.path == '/api/v1/sessions' && method == 'POST') {
          final b = jsonDecode(body!) as Map<String, dynamic>;
          return _json(200, {
            'id': b['conversation_id'],
            'title': 'Android',
            'project_id': null,
            'host_flavor': 'android_sandbox',
            'status': 'idle',
          });
        }
        if (method == 'PUT' && uri.path.endsWith('/runtime')) {
          runtimePuts++;
          order.add('PUT runtime');
          return _json(200, {});
        }
        return _json(404, {});
      });

      final connector = _FakeConnector((uri, frame, conn) {
        final reqId = frame['request_id'];
        if (frame['type'] != 'command' || reqId == null) return;
        final method = frame['method'];
        if (method == 'conversation.binding') {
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
                  'conversation_id': frame['params']['conversation_id'],
                },
              }));
        } else if (method == 'conversation.attach') {
          order.add('conversation.attach');
          scheduleMicrotask(() => conn.push({
                'type': 'result',
                'v': 1,
                'request_id': reqId,
                'ok': true,
                'data': {'attached': true, 'connection_generation': '1'},
              }));
        } else if (method == 'client_tools.bind') {
          Timer(const Duration(milliseconds: 20), () {
            order.add('client_tools.bind done');
            conn.push({
              'type': 'result',
              'v': 1,
              'request_id': reqId,
              'ok': true,
              'data': {'role': 'executor', 'can_interact': true, 'lease_id': 'l1'},
            });
          });
        } else {
          scheduleMicrotask(() => conn.push({
                'type': 'result',
                'v': 1,
                'request_id': reqId,
                'ok': true,
                'data': <String, dynamic>{},
              }));
        }
      }, onConnect: (uri, conn) {
        if (uri.path.startsWith('/api/v1/sessions/')) {
          final sid = uri.pathSegments[uri.pathSegments.length - 2];
          Timer(
            const Duration(milliseconds: 1),
            () => conn.push({
              'v': 1,
              'type': 'subscribed',
              'session_id': sid,
              'client_tools': {'catalog_digest': 'sha256:tools'},
              'meta': {
                'session': {'id': sid, 'status': 'idle', 'host_flavor': 'android_sandbox'},
              },
            }),
          );
        }
      });

      final store = MemoryCredentialStore();
      await store.saveProfiles([_profile]);
      await store.saveActiveServerId(_profile.id);
      final c = AppController(
        credentialStore: store,
        cookieExtractor: _NoopCookies(),
        httpTransportFactory: () => http,
        wsConnector: connector,
        hostBackend: _FakeBackend(),
        allowAndroidSandbox: true,
        sandboxBaseDir: tmpDir,
      );
      await c.initialize();
      final created = await c.createChatOnlySession(title: 'Android');
      expect(created, isNotNull);
      expect(runtimePuts, 1);
      expect(order.indexOf('client_tools.bind done'), lessThan(order.indexOf('PUT runtime')));

      await c.sendMessage('hello');
      expect(runtimePuts, 1);

      await c.selectSession(null);
      await c.selectSession(created!.id);
      expect(runtimePuts, 1);
      c.dispose();
    });

    test('Web browser_sandbox does not issue PUT /runtime and offline project shows notice', () async {
      final putPaths = <String>[];
      final http = _FakeHttp((method, uri, body) async {
        if (uri.path == '/api/v1/identity') return _json(200, {'id': 'u1', 'user_id': 'u1'});
        if (uri.path == '/api/v1/projects') return _json(200, {'items': []});
        if (uri.path == '/api/v1/sessions') {
          return _json(200, {
            'items': [
              {'id': 'web-1', 'title': 'Web', 'project_id': null, 'host_flavor': 'browser_sandbox', 'status': 'idle'},
              {'id': 'proj-1', 'title': 'Offline', 'project_id': 'p-1', 'host_flavor': 'grpc', 'status': 'idle'},
            ],
            'complete': true,
            'unavailable': [],
          });
        }
        if (method == 'PUT' && uri.path.endsWith('/runtime')) {
          putPaths.add(uri.path);
          return _json(409, {'error': {'code': 'host_detached', 'message': 'Host disconnected'}});
        }
        return _json(200, {});
      });

      final connector = _FakeConnector((uri, frame, conn) {
        final reqId = frame['request_id'];
        if (reqId != null) {
          scheduleMicrotask(() => conn.push({
                'type': 'result',
                'v': 1,
                'request_id': reqId,
                'ok': true,
                'data': <String, dynamic>{},
              }));
        }
      });

      final store = MemoryCredentialStore();
      await store.saveProfiles([_profile]);
      await store.saveActiveServerId(_profile.id);
      final c = AppController(
        credentialStore: store,
        cookieExtractor: _NoopCookies(),
        httpTransportFactory: () => http,
        wsConnector: connector,
        hostBackend: _FakeBackend(),
        allowAndroidSandbox: true,
        sandboxBaseDir: tmpDir,
      );
      await c.initialize();

      await c.selectSession('web-1');
      expect(putPaths, isEmpty);

      await c.selectSession('proj-1');
      expect(putPaths, ['/api/v1/sessions/proj-1/runtime']);
      expect(c.uiErrorFor(UiErrorScope.sessionStream)?.message, kProjectHostOfflineMessage);
      c.dispose();
    });

    test('GlobalWsClient fires onSandboxRecovered after Ok recovery response', () async {
      final recovered = <String>[];
      late _FakeConn serverConn;
      final connector = _FakeConnector((uri, frame, conn) {
        serverConn = conn;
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
            serverConn.push({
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

      final gw = GlobalWsClient(
        profile: _profile,
        connector: connector,
        hostBackend: _RecoveringBackend(),
        onSandboxRecovered: recovered.add,
      );
      await gw.connect();
      await gw.attachSandbox(
        profileId: 'p1',
        ownerId: 'u1',
        conversationId: 'conv-1',
        hostId: 'h1',
        workspaceId: 'w1',
      );
      await Future<void>.delayed(const Duration(milliseconds: 5));
      expect(recovered, ['conv-1']);
      await gw.dispose();
    });
  });
}

class _RecoveringBackend extends _FakeBackend {
  @override
  Future<List<Map<String, dynamic>>> handleHostFrame({
    required String profileId,
    required String ownerId,
    required String workspaceId,
    required String leaseGeneration,
    required Map<String, dynamic> scope,
    required Map<String, dynamic> frame,
  }) async {
    return [
      {
        'kind': 'response',
        'request_id': frame['request_id'],
        'operation_id': frame['operation_id'],
        'result': {'Ok': const <Map<String, dynamic>>[]},
      },
    ];
  }
}
