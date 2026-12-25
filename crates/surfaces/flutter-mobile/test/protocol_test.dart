import 'dart:async';
import 'dart:convert';

import 'package:flutter_test/flutter_test.dart';
import 'package:microcrab_mobile/auth/cookie_extractor.dart';
import 'package:microcrab_mobile/auth/credential_store.dart';
import 'package:microcrab_mobile/auth/server_profile.dart';
import 'package:microcrab_mobile/connected/android_sandbox_host.dart';
import 'package:microcrab_mobile/connected/api_client.dart';
import 'package:microcrab_mobile/connected/app_controller.dart';
import 'package:microcrab_mobile/connected/session_reducer.dart';
import 'package:microcrab_mobile/connected/session_ws_client.dart';
import 'package:microcrab_mobile/connected/wire_fragment.dart';
import 'package:microcrab_mobile/connected/ws_transport.dart';

class RecordedHttpRequest {
  RecordedHttpRequest(this.method, this.uri, this.headers, this.body);
  final String method;
  final Uri uri;
  final Map<String, String> headers;
  final String? body;
}

class FakeHttpTransport implements HttpTransport {
  FakeHttpTransport(this.handler);

  final Future<HttpResponseData> Function(RecordedHttpRequest req) handler;
  final List<RecordedHttpRequest> requests = [];

  @override
  Future<HttpResponseData> send({
    required String method,
    required Uri uri,
    required Map<String, String> headers,
    String? body,
    Duration timeout = const Duration(seconds: 30),
  }) async {
    final req = RecordedHttpRequest(method, uri, Map.of(headers), body);
    requests.add(req);
    return handler(req);
  }

  @override
  void close() {}
}

class FakeWsConnection implements WsConnection {
  FakeWsConnection({this.onClientFrame});

  final void Function(Map<String, dynamic> frame, FakeWsConnection conn)? onClientFrame;
  final StreamController<String> _incoming = StreamController<String>.broadcast();
  final List<String> sent = [];
  bool closed = false;

  void pushServerFrame(Map<String, dynamic> frame) {
    if (!closed) {
      _incoming.add(jsonEncode(frame));
    }
  }

  @override
  Stream<String> get incoming => _incoming.stream;

  @override
  void sendText(String data) {
    sent.add(data);
    final decoded = jsonDecode(data);
    if (decoded is Map<String, dynamic>) {
      onClientFrame?.call(decoded, this);
    }
  }

  @override
  Future<void> close([int? code, String? reason]) async {
    closed = true;
    await _incoming.close();
  }
}

class FakeWsConnector implements WsConnector {
  FakeWsConnector({this.onClientFrame});

  final void Function(Uri uri, Map<String, dynamic> frame, FakeWsConnection conn)? onClientFrame;
  final List<Uri> connectedUris = [];
  final List<Map<String, String>> connectedHeaders = [];
  final List<FakeWsConnection> connections = [];

  @override
  Future<WsConnection> connect(Uri uri, {required Map<String, String> headers}) async {
    final conn = FakeWsConnection(
      onClientFrame: (frame, c) {
        if (onClientFrame != null) {
          onClientFrame!(uri, frame, c);
        } else if (frame['type'] == 'command' && frame['request_id'] != null) {
          scheduleMicrotask(() => c.pushServerFrame({
                'type': 'result',
                'v': 1,
                'request_id': frame['request_id'],
                'ok': true,
                'data': <String, dynamic>{},
              }));
        }
      },
    );
    connectedUris.add(uri);
    connectedHeaders.add(Map.of(headers));
    connections.add(conn);
    return conn;
  }
}

class _FakeAndroidHostBackend implements AndroidHostBackend {
  @override
  Future<Map<String, dynamic>> prepareWorkspace({
    required String profileId,
    required String ownerId,
    required String workspaceId,
  }) async =>
      {'workspaceRoot': '/workspace', 'ready': true};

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
  Future<Map<String, dynamic>> probeIsolation() async => const {
        'isolated': true,
        'isolatedUid': 99001,
        'appUid': 10200,
        'directFileDenied': true,
        'directSocketDenied': true,
        'builtinCount': 12,
      };
}

class FakeCookieExtractor implements CookieExtractor {
  FakeCookieExtractor(this._responses);

  final List<String?> _responses;
  int readCount = 0;
  int clearCount = 0;

  @override
  Future<String?> readSessionCookie(Uri serverUri) async {
    final idx = readCount < _responses.length ? readCount : _responses.length - 1;
    readCount += 1;
    return _responses.isEmpty ? null : _responses[idx];
  }

  @override
  Future<void> clearCookies(Uri serverUri) async {
    clearCount += 1;
  }
}

void main() {
  const profile = ServerProfile(
    id: 'srv-1',
    label: 'Prod',
    serverUrl: 'https://crab.example.com',
    originHeader: 'https://app.example.com',
  );

  group('MicrocrabApiClient Origin & Auth Error Classification', () {
    test('sends single Origin and Cookie headers and distinguishes 403 origin_not_allowed vs 401', () async {
      final transport = FakeHttpTransport((req) async {
        if (req.uri.path == '/api/v1/identity' && req.headers['Origin'] == 'https://app.example.com') {
          return const HttpResponseData(
            statusCode: 403,
            body: '{"error":{"code":"origin_not_allowed","message":"Origin rejected","retryable":false}}',
          );
        }
        return const HttpResponseData(
          statusCode: 401,
          body: '{"error":{"code":"unauthenticated","message":"Expired","retryable":false}}',
        );
      });

      final client = MicrocrabApiClient(
        profile: profile,
        sessionCookie: 'jwt-token-123',
        transport: transport,
      );

      await expectLater(
        client.getIdentity(),
        throwsA(isA<ApiException>()
            .having((e) => e.statusCode, 'statusCode', 403)
            .having((e) => e.isOriginNotAllowed, 'isOriginNotAllowed', true)),
      );
      expect(transport.requests.first.headers['Origin'], 'https://app.example.com');
      expect(transport.requests.first.headers['Cookie'], 'microcrab_session=jwt-token-123');

      final client401 = MicrocrabApiClient(
        profile: profile.copyWith(originHeader: 'https://crab.example.com'),
        sessionCookie: 'expired',
        transport: transport,
      );
      await expectLater(
        client401.getIdentity(),
        throwsA(isA<ApiException>()
            .having((e) => e.statusCode, 'statusCode', 401)
            .having((e) => e.isUnauthenticated, 'isUnauthenticated', true)),
      );
    });

    test('logout sends POST /api/auth/logout with Origin + Cookie and clears local state', () async {
      final transport = FakeHttpTransport((req) async {
        if (req.uri.path == '/api/v1/identity') {
          return const HttpResponseData(statusCode: 200, body: '{"id":"u1","user_id":"u1","name":"Alice"}');
        }
        if (req.uri.path == '/api/v1/projects') {
          return const HttpResponseData(statusCode: 200, body: '[]');
        }
        if (req.uri.path == '/api/v1/sessions') {
          return const HttpResponseData(statusCode: 200, body: '[]');
        }
        if (req.method == 'POST' && req.uri.path == '/api/auth/logout') {
          return const HttpResponseData(statusCode: 204, body: '');
        }
        return const HttpResponseData(statusCode: 404, body: '{}');
      });

      final store = MemoryCredentialStore();
      await store.saveProfiles([profile]);
      await store.saveActiveServerId(profile.id);
      await store.saveSessionCookie(profile.id, 'tok-abc');
      final cookies = FakeCookieExtractor(const ['tok-abc']);

      final controller = AppController(
        credentialStore: store,
        cookieExtractor: cookies,
        httpTransportFactory: () => transport,
        wsConnector: FakeWsConnector(),
      );

      await controller.initialize();
      expect(controller.authStage, AppAuthStage.authenticated);

      await controller.logout();
      expect(controller.authStage, AppAuthStage.signedOut);
      expect(await store.loadSessionCookie(profile.id), isNull);
      expect(cookies.clearCount, 1);

      final logoutReq = transport.requests.lastWhere((r) => r.uri.path == '/api/auth/logout');
      expect(logoutReq.method, 'POST');
      expect(logoutReq.headers['Origin'], 'https://app.example.com');
      expect(logoutReq.headers['Cookie'], 'microcrab_session=tok-abc');
      controller.dispose();
    });
  });

  group('wire.part v2 Fragmentation & Reassembly', () {
    test('splits UTF-8 payload across multiple wire.part v2 frames and reassembles cleanly', () {
      final splitter = WireFragmentSplitter(maxFrameBytes: 1024);
      final reassembler = WireFragmentReassembler();

      final payload = {
        'v': 1,
        'type': 'event',
        'event': 'blocks.upsert',
        'data': {'text': List.filled(400, '中文🚀"quoted"').join(' ')},
      };

      final frames = splitter.splitJson(payload);
      expect(frames.length, greaterThan(1));

      Map<String, dynamic>? result;
      for (var i = 0; i < frames.length; i++) {
        final decoded = jsonDecode(frames[i]) as Map<String, dynamic>;
        expect(decoded.keys.toSet(), {'v', 'type', 'index', 'last', 'text'});
        expect(decoded['v'], 2);
        expect(decoded['index'], i);
        expect(decoded['last'], i == frames.length - 1);
        result = reassembler.pushFrame(frames[i]);
        if (i < frames.length - 1) {
          expect(result, isNull);
        }
      }
      expect(result, equals(payload));
    });

    test('rejects interleaved non-part frames and nested wire.part', () {
      final reassembler = WireFragmentReassembler();
      reassembler.pushFrame(jsonEncode({
        'v': 2,
        'type': 'wire.part',
        'index': 0,
        'last': false,
        'text': '{"type":',
      }));
      expect(
        () => reassembler.pushFrame('{"type":"event","event":"ping"}'),
        throwsA(isA<WireFragmentException>()),
      );

      final nested = jsonEncode({
        'v': 2,
        'type': 'wire.part',
        'index': 0,
        'last': true,
        'text': '{"v":2,"type":"wire.part","index":0,"last":true,"text":"{}"}',
      });
      expect(
        () => reassembler.pushFrame(nested),
        throwsA(isA<WireFragmentException>()),
      );
    });
  });

  group('SessionStateReducer (blocks.page, blocks.upsert, history_lineage, interactive cards)', () {
    test('reduces subscribed reset, blocks.page, streaming blocks.upsert, and approval cards', () {
      const reducer = SessionStateReducer();
      var state = const SessionTranscriptState(sessionId: 's1');

      state = reducer.applyFrame(state, {
        'type': 'subscribed',
        'session_id': 's1',
        'resume': {'mode': 'fresh'},
        'meta': {
          'session': {'id': 's1', 'title': 'Demo', 'status': 'running'},
          'client_tools': {'catalog_digest': 'sha256:abc'},
        },
        'pending': {
          'permissions': {
            'requests': [
              {'request_id': 'perm-1', 'tool': 'shell', 'summary': 'Run tests'},
            ],
          },
          'round_limits': {
            'requests': [
              {'request_id': 'rl-1', 'rounds_completed': 10, 'max_rounds': 10},
            ],
          },
        },
      });

      expect(state.catalogDigest, 'sha256:abc');
      expect(state.pendingPermissions.length, 1);
      expect(state.pendingRoundLimits.length, 1);

      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'blocks.page',
        'data': {
          'reason': 'attach',
          'history_view': {'lineage': 'lin-42'},
          'messages': [
            {'id': 'm1', 'role': 'user', 'text': 'Hello', 'position': 0},
          ],
        },
      });
      expect(state.historyLineage, 'lin-42');
      expect(state.messages.length, 1);

      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'blocks.upsert',
        'data': {
          'messages': [
            {'id': 'm2', 'role': 'assistant', 'text': 'Hi there!', 'position': 1},
          ],
        },
      });
      expect(state.messages.length, 2);
      expect(state.messages.last.text, 'Hi there!');

      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'permission.settled',
        'data': {'request_id': 'perm-1'},
      });
      expect(state.pendingPermissions, isEmpty);

      // Reset clears history
      state = reducer.applyFrame(state, {
        'type': 'subscribed',
        'session_id': 's1',
        'resume': {'mode': 'reset'},
      });
      expect(state.messages, isEmpty);
    });
  });

  group('Android Sandbox Creation Flow (conversation.binding + conversation.attach + POST /api/v1/sessions)', () {
    test('binds and attaches host_flavor: android_sandbox on /api/v1/ws then creates session with project_id: null', () async {
      Map<String, dynamic>? createBody;
      final transport = FakeHttpTransport((req) async {
        if (req.uri.path == '/api/v1/identity') {
          return const HttpResponseData(statusCode: 200, body: '{"id":"u1","user_id":"u1"}');
        }
        if (req.uri.path == '/api/v1/projects') {
          return const HttpResponseData(statusCode: 200, body: '{"items":[]}');
        }
        if (req.uri.path == '/api/v1/sessions' && req.method == 'GET') {
          return const HttpResponseData(statusCode: 200, body: '{"items":[],"complete":true,"unavailable":[]}');
        }
        if (req.uri.path.startsWith('/api/v1/conversations/') && req.uri.path.endsWith('/agents')) {
          return const HttpResponseData(
            statusCode: 200,
            body: '{"items":[{"component":"sha256:chat-digest-1","name":"coding","modes":[{"name":"chat","role":"main_agent"}]}],"unavailable":0}',
          );
        }
        if (req.uri.path == '/api/v1/settings') {
          return const HttpResponseData(
            statusCode: 200,
            body: '{"effective":{"agent":"coding","mode":"chat"}}',
          );
        }
        if (req.uri.path == '/api/v1/sessions' && req.method == 'POST') {
          createBody = jsonDecode(req.body!) as Map<String, dynamic>;
          return HttpResponseData(
            statusCode: 200,
            body: jsonEncode({
              'id': createBody!['conversation_id'],
              'title': 'New Chat',
              'project_id': null,
              'host_flavor': 'android_sandbox',
              'status': 'idle',
            }),
          );
        }
        return const HttpResponseData(statusCode: 404, body: '{}');
      });

      final wsConnector = FakeWsConnector(
        onClientFrame: (uri, frame, conn) {
          final reqId = frame['request_id']?.toString();
          if (reqId == null) return;
          if (frame['method'] == 'sessions.watch') {
            scheduleMicrotask(() => conn.pushServerFrame({
                  'type': 'result',
                  'v': 1,
                  'request_id': reqId,
                  'ok': true,
                  'data': {'subscription_id': 'sub-1', 'generation': '1', 'sequence': 0},
                }));
          } else if (frame['method'] == 'conversation.binding') {
            expect(frame['params']['host_flavor'], 'android_sandbox');
            scheduleMicrotask(() => conn.pushServerFrame({
                  'type': 'result',
                  'v': 1,
                  'request_id': reqId,
                  'ok': true,
                  'data': {
                    'host_flavor': 'android_sandbox',
                    'server_owned': false,
                    'scope_version': 3,
                    'scope_kind': 'conversation',
                    'binding_id': 'bind-1',
                    'backend_id': 'backend-1',
                    'conversation_id': frame['params']['conversation_id'],
                  },
                }));
          } else if (frame['method'] == 'conversation.attach') {
            final params = frame['params'] as Map<String, dynamic>;
            expect(params['host_flavor'], 'android_sandbox');
            final desc = params['descriptor'] as Map<String, dynamic>;
            expect(desc['protocol_version'], 2);
            expect((desc['descriptor_digest'] as String).length, 64);
            scheduleMicrotask(() => conn.pushServerFrame({
                  'type': 'result',
                  'v': 1,
                  'request_id': reqId,
                  'ok': true,
                  'data': {
                    'attached': true,
                    'ready': true,
                    'host_flavor': 'android_sandbox',
                    'connection_generation': '1',
                    'scope': {
                      'scope_version': 3,
                      'scope_kind': 'conversation',
                      'binding_id': 'bind-1',
                      'backend_id': 'backend-1',
                      'conversation_id': params['conversation_id'],
                    },
                  },
                }));
          }
        },
      );

      final store = MemoryCredentialStore();
      await store.saveProfiles([profile]);
      await store.saveActiveServerId(profile.id);
      await store.saveSessionCookie(profile.id, 'tok-chat');

      final controller = AppController(
        credentialStore: store,
        cookieExtractor: FakeCookieExtractor(const ['tok-chat']),
        httpTransportFactory: () => transport,
        wsConnector: wsConnector,
        hostBackend: _FakeAndroidHostBackend(),
        allowAndroidSandbox: true,
      );

      await controller.initialize();
      final created = await controller.createChatOnlySession(title: 'New Chat');

      expect(created, isNotNull);
      expect(created!.isChatOnly, isTrue);
      expect(created.isAndroidSandbox, isTrue);
      expect(createBody, isNotNull);
      expect(createBody!['project_id'], isNull);
      expect(createBody!['conversation_id'], isNotEmpty);
      expect(createBody!['operation_id'], isNotEmpty);
      expect(createBody!['component'], 'sha256:chat-digest-1');
      expect(createBody!['agent'], 'coding');
      expect(createBody!['mode'], 'chat');
      expect(
        wsConnector.connectedUris.any((u) => u.path.endsWith('/ws') && u.queryParameters['protocol'] == '2'),
        isTrue,
      );
      controller.dispose();
    });
  });

  group('Session creation recovery & client_tools recovery', () {
    test('createSession recovers authoritatively from listSessions on creation_session_id error', () async {
      var listCalls = 0;
      final client = MicrocrabApiClient(
        profile: profile,
        transport: FakeHttpTransport((req) async {
          if (req.method == 'POST' && req.uri.path == '/api/v1/sessions') {
            return const HttpResponseData(
              statusCode: 500,
              body: '{"error":{"code":"internal_error","message":"late fail","details":{"creation_session_id":"conv-1"}}}',
            );
          }
          if (req.method == 'GET' && req.uri.path == '/api/v1/sessions') {
            listCalls++;
            return const HttpResponseData(
              statusCode: 200,
              body: '{"items":[{"id":"conv-1","title":"Recovered","project_id":null,"host_flavor":"android_sandbox","status":"running"}]}',
            );
          }
          return const HttpResponseData(statusCode: 404, body: '{}');
        }),
      );
      final recovered = await client.createSession(conversationId: 'conv-1');
      expect(listCalls, 1);
      expect(recovered.id, 'conv-1');
      expect(recovered.title, 'Recovered');
      expect(recovered.status, 'running');
      client.close();
    });

    test('createSession throws outcomeUnknown when creation_session_id is missing from listSessions', () async {
      final client = MicrocrabApiClient(
        profile: profile,
        transport: FakeHttpTransport((req) async {
          if (req.method == 'POST' && req.uri.path == '/api/v1/sessions') {
            return const HttpResponseData(
              statusCode: 500,
              body: '{"error":{"code":"internal_error","message":"late fail","details":{"creation_session_id":"conv-2"}}}',
            );
          }
          if (req.method == 'GET' && req.uri.path == '/api/v1/sessions') {
            return const HttpResponseData(statusCode: 200, body: '{"items":[]}');
          }
          return const HttpResponseData(statusCode: 404, body: '{}');
        }),
      );
      await expectLater(
        client.createSession(conversationId: 'conv-2'),
        throwsA(isA<ApiException>()
            .having((e) => e.isOutcomeUnknown, 'isOutcomeUnknown', isTrue)),
      );
      client.close();
    });

    test('SessionWsClient exposes client_tools.decision, secret_operation and surfaces bind failure', () async {
      final sent = <Map<String, dynamic>>[];
      final connector = FakeWsConnector(
        onClientFrame: (uri, frame, conn) {
          sent.add(frame);
          final reqId = frame['request_id']?.toString();
          if (reqId == null) return;
          if (frame['method'] == 'client_tools.bind') {
            scheduleMicrotask(() => conn.pushServerFrame({
                  'type': 'result',
                  'v': 1,
                  'request_id': reqId,
                  'ok': false,
                  'error': {'code': 'permission_denied', 'message': 'Bind rejected'},
                }));
            return;
          }
          scheduleMicrotask(() => conn.pushServerFrame({
                'type': 'result',
                'v': 1,
                'request_id': reqId,
                'ok': true,
                'data': {'decision': 'allow'},
              }));
        },
      );
      final ws = SessionWsClient(
        profile: profile,
        sessionId: 's1',
        clientId: 'c1',
        connector: connector,
      );
      await ws.connect();
      connector.connections.single.pushServerFrame({
        'type': 'subscribed',
        'session_id': 's1',
        'client_tools': {'catalog_digest': 'sha256:dig'},
      });
      await Future<void>.delayed(const Duration(milliseconds: 20));
      expect(ws.state.canInteract, isFalse);
      expect(ws.state.lastError, contains('permission_denied'));

      await ws.queryClientToolDecision(kind: 'permission', requestId: 'req-1');
      await ws.querySecretOperation(operationId: 'op-sec-1');
      expect(sent.any((f) => f['method'] == 'client_tools.decision'), isTrue);
      expect(sent.any((f) => f['method'] == 'client_tools.secret_operation'), isTrue);
      await ws.dispose();
    });
  });

  group('CookiePollingCoordinator (iOS delayed cookie sync)', () {
    test('polls until HttpOnly cookie appears and verifies via /api/v1/identity', () async {
      final extractor = FakeCookieExtractor(const [null, null, 'fresh-jwt']);
      final coordinator = CookiePollingCoordinator(
        cookieExtractor: extractor,
        pollInterval: const Duration(milliseconds: 5),
        verifyIdentity: (token) async {
          expect(token, 'fresh-jwt');
          return const IdentityInfo(id: 'u1', userId: 'u1', name: 'Bob');
        },
      );

      final verified = await coordinator.pollAndVerify(Uri.parse('https://crab.example.com'));
      expect(verified, isNotNull);
      expect(verified!.cookieToken, 'fresh-jwt');
      expect(verified.identity.displayName, 'Bob');
      expect(extractor.readCount, 3);
    });
  });
}
