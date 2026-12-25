import 'dart:async';
import 'dart:convert';

import 'package:flutter_test/flutter_test.dart';
import 'package:microcrab_mobile/auth/cookie_extractor.dart';
import 'package:microcrab_mobile/auth/credential_store.dart';
import 'package:microcrab_mobile/auth/server_profile.dart';
import 'package:microcrab_mobile/connected/api_client.dart';
import 'package:microcrab_mobile/connected/app_controller.dart';
import 'package:microcrab_mobile/connected/models.dart';
import 'package:microcrab_mobile/connected/session_reducer.dart';
import 'package:microcrab_mobile/connected/ws_transport.dart';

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

class _FakeWsConn implements WsConnection {
  final StreamController<String> _incoming = StreamController<String>();
  @override
  Stream<String> get incoming => _incoming.stream;
  @override
  void sendText(String data) {
    final decoded = jsonDecode(data) as Map<String, dynamic>;
    final reqId = decoded['request_id'];
    if (decoded['type'] == 'command' && reqId != null) {
      scheduleMicrotask(() {
        if (!_incoming.isClosed) {
          _incoming.add(jsonEncode({
            'type': 'result',
            'v': 1,
            'request_id': reqId,
            'ok': true,
            'data': <String, dynamic>{'host_flavor': 'android_sandbox', 'server_owned': true},
          }));
        }
      });
    }
  }

  @override
  Future<void> close([int? code, String? reason]) async {
    if (!_incoming.isClosed) await _incoming.close();
  }
}

class _FakeWsConnector implements WsConnector {
  @override
  Future<WsConnection> connect(Uri uri, {required Map<String, String> headers}) async {
    return _FakeWsConn();
  }
}

class _NoopCookies implements CookieExtractor {
  @override
  Future<void> clearCookies(Uri serverUri) async {}
  @override
  Future<String?> readSessionCookie(Uri serverUri) async => null;
}

void main() {
  const profile = ServerProfile(
    id: 'srv-audit',
    label: 'Audit Server',
    serverUrl: 'http://192.168.1.50:4096',
    originHeader: 'http://192.168.1.50:4096',
  );

  group('REST list parsing ({items: [...]})', () {
    test('parses GET /api/v1/sessions and GET /api/v1/projects with items envelope', () async {
      final client = MicrocrabApiClient(
        profile: profile,
        transport: _FakeHttp((method, uri, body) async {
          if (uri.path == '/api/v1/projects') {
            return HttpResponseData(
              statusCode: 200,
              body: jsonEncode({
                'items': [
                  {
                    'id': 'p-1',
                    'name': 'Microcrab',
                    'root': '/workspace/microcrab',
                    'host_id': 'host-1',
                    'workspace_id': 'ws-1',
                    'provisional': false,
                    'host_connected': true,
                    'status': 'online',
                  },
                ],
              }),
            );
          }
          if (uri.path == '/api/v1/sessions') {
            return HttpResponseData(
              statusCode: 200,
              body: jsonEncode({
                'items': [
                  {
                    'id': 's-1',
                    'title': 'LAN Chat',
                    'project_id': null,
                    'host_flavor': 'android_sandbox',
                    'status': 'idle',
                    'agent': 'coding',
                    'mode': null,
                    'configured_mode': 'chat',
                    'model': 'gpt-5',
                    'revision': 3,
                    'archived': false,
                    'created_at_ms': 1700000000000,
                    'updated_at_ms': 1700000005000,
                    'awaiting_interaction': false,
                  },
                ],
                'complete': true,
                'unavailable': [],
              }),
            );
          }
          return const HttpResponseData(statusCode: 404, body: '{}');
        }),
      );

      final projects = await client.listProjects();
      expect(projects, hasLength(1));
      expect(projects.first.id, 'p-1');
      expect(projects.first.name, 'Microcrab');
      expect(projects.first.root, '/workspace/microcrab');
      expect(projects.first.hostConnected, isTrue);

      final sessions = await client.listSessions();
      expect(sessions, hasLength(1));
      expect(sessions.first.id, 's-1');
      expect(sessions.first.title, 'LAN Chat');
      expect(sessions.first.isChatOnly, isTrue);
      expect(sessions.first.isAndroidSandbox, isTrue);
      expect(sessions.first.isBrowserSandbox, isFalse);
      expect(sessions.first.mode, 'chat'); // falls back to configured_mode when mode is null
      expect(sessions.first.revision, 3);
      client.close();
    });
  });

  group('Agent catalog & default component selection', () {
    test('selects effective default agent/mode when present, else first usable item and main mode', () {
      final catalog = AgentCatalog.fromJson({
        'items': [
          {
            'component': '',
            'name': 'broken',
            'modes': [{'name': 'default', 'role': 'main_agent'}],
          },
          {
            'component': 'sha256:aaa',
            'name': 'general',
            'modes': [
              {'name': 'helper', 'role': 'sub_agent'},
              {'name': 'chat', 'role': 'main_agent'},
              {'name': 'plan', 'role': 'main_agent'},
            ],
          },
          {
            'component': 'sha256:bbb',
            'name': 'coding',
            'modes': [
              {'name': 'build', 'role': 'main_agent'},
              {'name': 'review', 'role': 'main_agent'},
            ],
          },
        ],
        'unavailable': ['bad.wasm'],
      });

      expect(catalog.unavailable, 1);

      // Uses settings default when matching.
      final byDefault = selectDefaultAgentComponent(
        catalog.items,
        defaults: const SessionDefaults(agent: 'coding', mode: 'review'),
      );
      expect(byDefault, isNotNull);
      expect(byDefault!.component, 'sha256:bbb');
      expect(byDefault.agent, 'coding');
      expect(byDefault.mode, 'review');

      // Falls back to first usable item and first non-sub_agent mode when defaults absent/unknown.
      final fallback = selectDefaultAgentComponent(
        catalog.items,
        defaults: const SessionDefaults(agent: 'missing', mode: 'unknown'),
      );
      expect(fallback, isNotNull);
      expect(fallback!.component, 'sha256:aaa');
      expect(fallback.agent, 'general');
      expect(fallback.mode, 'chat');
    });

    test('createProjectSession fetches /projects/{id}/agents + /settings and posts component', () async {
      Map<String, dynamic>? posted;
      final store = MemoryCredentialStore();
      await store.saveProfiles([profile]);
      await store.saveActiveServerId(profile.id);

      final controller = AppController(
        credentialStore: store,
        cookieExtractor: _NoopCookies(),
        wsConnector: _FakeWsConnector(),
        httpTransportFactory: () => _FakeHttp((method, uri, body) async {
          if (uri.path == '/api/v1/identity') {
            return const HttpResponseData(statusCode: 200, body: '{"id":"alice","user_id":"alice"}');
          }
          if (uri.path == '/api/v1/projects') {
            return const HttpResponseData(
              statusCode: 200,
              body: '{"items":[{"id":"p-42","name":"Repo","root":"/repo","host_connected":true}]}',
            );
          }
          if (uri.path == '/api/v1/sessions' && method == 'GET') {
            return const HttpResponseData(statusCode: 200, body: '{"items":[]}');
          }
          if (uri.path == '/api/v1/projects/p-42/agents') {
            return const HttpResponseData(
              statusCode: 200,
              body: '{"items":[{"component":"sha256:proj-digest","name":"coder","modes":[{"name":"edit","role":"main_agent"}]}],"unavailable":0}',
            );
          }
          if (uri.path == '/api/v1/projects/p-42/settings') {
            return const HttpResponseData(
              statusCode: 200,
              body: '{"effective":{"agent":"coder","mode":"edit"}}',
            );
          }
          if (uri.path == '/api/v1/sessions' && method == 'POST') {
            posted = jsonDecode(body!) as Map<String, dynamic>;
            return HttpResponseData(
              statusCode: 200,
              body: jsonEncode({
                'id': 's-proj-1',
                'title': 'Repo Session',
                'project_id': 'p-42',
                'status': 'idle',
              }),
            );
          }
          return const HttpResponseData(statusCode: 404, body: '{}');
        }),
      );

      await controller.initialize();
      expect(controller.projects, hasLength(1));
      final created = await controller.createProjectSession('p-42');
      expect(created, isNotNull);
      expect(posted, isNotNull);
      expect(posted!['project_id'], 'p-42');
      expect(posted!['component'], 'sha256:proj-digest');
      expect(posted!['agent'], 'coder');
      expect(posted!['mode'], 'edit');

      await controller.logout();
      expect(controller.authStage, AppAuthStage.signedOut);
      expect(controller.projects, isEmpty);
      expect(controller.sessions, isEmpty);
      expect(controller.bannerError, isNull);
      controller.dispose();
    });
  });

  group('NativeMessage position & SessionStateReducer contract', () {
    test('parses object position {epoch, turn, round}, all-null object, legacy int, and null', () {
      final objMsg = NativeMessage.fromJson({
        'id': 'm1',
        'role': 'assistant',
        'text': 'Hello',
        'position': {'epoch': 1, 'turn': 2, 'round': 3},
      });
      expect(objMsg.position, const HistoryPosition(epoch: 1, turn: 2, round: 3));

      final allNullObj = NativeMessage.fromJson({
        'id': 'm2',
        'role': 'user',
        'text': 'Hi',
        'position': {'epoch': null, 'turn': null, 'round': null},
      });
      expect(allNullObj.position, isNull);

      final nullPos = NativeMessage.fromJson({
        'id': 'm3',
        'role': 'user',
        'text': 'Pending',
        'position': null,
      });
      expect(nullPos.position, isNull);

      final legacyInt = NativeMessage.fromJson({
        'id': 'm4',
        'role': 'assistant',
        'text': 'Legacy',
        'position': 5,
      });
      expect(legacyInt.position, const HistoryPosition(epoch: 0, turn: 5, round: 0));
    });

    test('blocks.page and blocks.upsert preserve server ids order and shared {epoch, turn, round}', () {
      const reducer = SessionStateReducer();
      var state = const SessionTranscriptState(sessionId: 's1');

      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'blocks.page',
        'data': {
          'reason': 'attach',
          'history_view': {'lineage': 'lin-1'},
          'messages': [
            {
              'id': 'u1',
              'role': 'user',
              'text': 'Hi',
              'position': {'epoch': 0, 'turn': 1, 'round': 1},
            },
            {
              'id': 'a1',
              'role': 'assistant',
              'text': 'Thinking...',
              'position': {'epoch': 0, 'turn': 1, 'round': 1},
            },
          ],
        },
      });

      expect(state.messages.map((m) => m.id).toList(), ['u1', 'a1']);

      // Upsert with authoritative ids list updates a1 and appends t1 + a2.
      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'blocks.upsert',
        'data': {
          'ids': ['u1', 'a1', 't1', 'a2'],
          'messages': [
            {
              'id': 'a1',
              'role': 'assistant',
              'text': 'Calling tool',
              'position': {'epoch': 0, 'turn': 1, 'round': 1},
            },
            {
              'id': 't1',
              'role': 'tool',
              'text': 'ok',
              'call_id': 'c1',
              'tool_name': 'search',
              'position': {'epoch': 0, 'turn': 1, 'round': 1},
            },
            {
              'id': 'a2',
              'role': 'assistant',
              'text': 'Done!',
              'position': {'epoch': 0, 'turn': 1, 'round': 2},
            },
          ],
        },
      });

      expect(state.messages.map((m) => m.id).toList(), ['u1', 'a1', 't1', 'a2']);
      expect(state.messages[1].text, 'Calling tool');
      expect(state.messages[3].text, 'Done!');
    });

    test('parses RoundLimitRequest kind/used/block and session event updates sessionMeta', () {
      const reducer = SessionStateReducer();
      var state = const SessionTranscriptState(sessionId: 's1');

      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'session',
        'data': {
          'id': 's1',
          'title': 'Live Session',
          'status': 'running',
        },
      });
      expect(state.sessionMeta?.status, 'running');
      expect(state.sessionMeta?.isRunning, isTrue);

      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'round_limit.requested',
        'data': {
          'request': {
            'request_id': 'rl-99',
            'parent_session_id': 's1',
            'session_id': 's1',
            'epoch': 0,
            'turn_id': 't-1',
            'kind': 'rounds',
            'used': 12,
            'block': 8,
            'created_at_ms': 1700000000000,
          },
        },
      });
      expect(state.pendingRoundLimits, hasLength(1));
      expect(state.pendingRoundLimits.first.kind, 'rounds');
      expect(state.pendingRoundLimits.first.used, 12);
      expect(state.pendingRoundLimits.first.block, 8);
    });
  });
}
