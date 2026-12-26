import 'dart:async';
import 'dart:convert';

import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:microcrab_mobile/auth/cookie_extractor.dart';
import 'package:microcrab_mobile/auth/credential_store.dart';
import 'package:microcrab_mobile/auth/server_profile.dart';
import 'package:microcrab_mobile/connected/android_sandbox_host.dart';
import 'package:microcrab_mobile/connected/api_client.dart';
import 'package:microcrab_mobile/connected/app_controller.dart';
import 'package:microcrab_mobile/connected/ws_transport.dart';
import 'package:microcrab_mobile/main.dart';

class _Http implements HttpTransport {
  _Http(this.handler);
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

class _Conn implements WsConnection {
  _Conn(this.uri, this.server);
  final Uri uri;
  final _Server server;
  final StreamController<String> _incoming = StreamController<String>();
  bool closed = false;

  void emit(Map<String, dynamic> frame) {
    if (!closed) _incoming.add(jsonEncode(frame));
  }

  @override
  Stream<String> get incoming => _incoming.stream;

  @override
  void sendText(String data) => server.onFrame(this, jsonDecode(data) as Map<String, dynamic>);

  @override
  Future<void> close([int? code, String? reason]) async {
    closed = true;
    if (!_incoming.isClosed) await _incoming.close();
  }
}

/// Scriptable fake server for global + session sockets.
class _Server implements WsConnector {
  bool failGlobalConnect = false;
  bool failSessionConnect = false;
  bool rejectTurnSubmit = false;
  final List<Map<String, dynamic>> turnSubmits = [];
  String? bindingErrorCode;
  final List<Map<String, dynamic>> bindings = [];
  final List<Uri> uris = [];
  final List<_Conn> globalConns = [];
  final List<_Conn> sessionConns = [];

  @override
  Future<WsConnection> connect(Uri uri, {required Map<String, String> headers}) async {
    uris.add(uri);
    if (uri.path == '/api/v1/ws' && failGlobalConnect) {
      throw Exception('Connection refused');
    }
    if (uri.path.startsWith('/api/v1/sessions/') && failSessionConnect) {
      throw Exception('session socket refused');
    }
    final conn = _Conn(uri, this);
    if (uri.path == '/api/v1/ws') {
      globalConns.add(conn);
    } else {
      sessionConns.add(conn);
      if (uri.path.startsWith('/api/v1/sessions/')) {
        final sid = uri.pathSegments[uri.pathSegments.length - 2];
        Timer(
          const Duration(milliseconds: 1),
          () => conn.emit({
            'v': 1,
            'type': 'subscribed',
            'session_id': sid,
            'meta': {
              'session': {'id': sid, 'status': 'idle'},
            },
          }),
        );
      }
    }
    return conn;
  }

  void onFrame(_Conn conn, Map<String, dynamic> frame) {
    final reqId = frame['request_id'];
    if (frame['type'] != 'command' || reqId == null) return;
    if (frame['method'] == 'turn.submit') {
      turnSubmits.add(Map<String, dynamic>.from(frame['params'] as Map));
      if (rejectTurnSubmit) {
        scheduleMicrotask(() => conn.emit({
              'type': 'result',
              'v': 1,
              'request_id': reqId,
              'ok': false,
              'error': {
                'code': 'invalid_request',
                'message': 'Idle activation is only valid for turn.queue',
                'retryable': false,
              },
            }));
        return;
      }
    }
    if (frame['method'] == 'conversation.binding') {
      bindings.add(Map<String, dynamic>.from(frame['params'] as Map));
      if (bindingErrorCode != null) {
        scheduleMicrotask(() => conn.emit({
              'type': 'result',
              'v': 1,
              'request_id': reqId,
              'ok': false,
              'error': {'code': bindingErrorCode, 'message': 'Browser workspace belongs to another Conversation'},
            }));
        return;
      }
    }
    scheduleMicrotask(() => conn.emit({
          'type': 'result',
          'v': 1,
          'request_id': reqId,
          'ok': true,
          'data': <String, dynamic>{
            'host_flavor': 'android_sandbox',
            'server_owned': true,
          },
        }));
  }
}

class _FakeBackend implements AndroidHostBackend {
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
  Future<Map<String, dynamic>> probeIsolation() async => const {};
}

class _Cookies implements CookieExtractor {
  @override
  Future<void> clearCookies(Uri serverUri) async {}

  @override
  Future<String?> readSessionCookie(Uri serverUri) async => null;
}

void main() {
  const profile = ServerProfile(
    id: 'srv-lan',
    label: 'LAN Server',
    serverUrl: 'http://192.168.1.50:4096',
    originHeader: 'http://192.168.1.50:4096',
  );

  late bool failCreate;
  late List<Map<String, dynamic>> createBodies;

  _Http http() => _Http((method, uri, body) async {
        if (uri.path == '/api/v1/identity') {
          return const HttpResponseData(statusCode: 200, body: '{"id":"alice","user_id":"alice","name":"alice"}');
        }
        if (uri.path == '/api/v1/projects') {
          return const HttpResponseData(statusCode: 200, body: '{"items":[]}');
        }
        if (uri.path == '/api/v1/sessions' && method == 'GET') {
          return const HttpResponseData(statusCode: 200, body: '{"items":[],"complete":true,"unavailable":[]}');
        }
        if (uri.path.startsWith('/api/v1/conversations/') && uri.path.endsWith('/agents')) {
          return const HttpResponseData(
            statusCode: 200,
            body: '{"items":[{"component":"sha256:test-chat-agent","name":"chat","modes":[{"name":"default","role":"main_agent"}]}],"unavailable":0}',
          );
        }
        if (uri.path == '/api/v1/settings') {
          return const HttpResponseData(
            statusCode: 200,
            body: '{"effective":{"agent":"chat","mode":"default"}}',
          );
        }
        if (uri.path == '/api/v1/sessions' && method == 'POST') {
          final b = jsonDecode(body!) as Map<String, dynamic>;
          createBodies.add(b);
          if (failCreate) {
            return const HttpResponseData(
              statusCode: 500,
              body: '{"error":{"code":"internal_error","message":"boom"}}',
            );
          }
          return HttpResponseData(
            statusCode: 200,
            body: jsonEncode({
              'id': b['conversation_id'],
              'title': 'New Chat',
              'project_id': null,
              'host_flavor': 'android_sandbox',
              'status': 'idle',
            }),
          );
        }
        if (method == 'PUT' && uri.path.endsWith('/runtime')) {
          return const HttpResponseData(statusCode: 200, body: '{}');
        }
        return const HttpResponseData(statusCode: 404, body: '{}');
      });

  Future<AppController> boot(_Server server) async {
    final store = MemoryCredentialStore();
    await store.saveProfiles([profile]);
    await store.saveActiveServerId(profile.id);
    final c = AppController(
      credentialStore: store,
      cookieExtractor: _Cookies(),
      httpTransportFactory: http,
      wsConnector: server,
      hostBackend: _FakeBackend(),
      allowAndroidSandbox: true,
    );
    await c.initialize();
    expect(c.authStage, AppAuthStage.authenticated);
    return c;
  }

  setUp(() {
    failCreate = false;
    createBodies = [];
  });

  test('each createChatOnlySession uses a fresh unique workspace_id UUID', () async {
    final server = _Server();
    final c = await boot(server);
    final a = await c.createChatOnlySession();
    await c.selectSession(null);
    final b = await c.createChatOnlySession();
    expect(a, isNotNull);
    expect(b, isNotNull);
    expect(server.bindings.length, 2);
    final w1 = server.bindings[0]['workspace_id'] as String;
    final w2 = server.bindings[1]['workspace_id'] as String;
    final uuid = RegExp(r'^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$');
    expect(uuid.hasMatch(w1), isTrue);
    expect(uuid.hasMatch(w2), isTrue);
    expect(w1, isNot(w2));
    expect(server.bindings[0]['conversation_id'], isNot(server.bindings[1]['conversation_id']));
    expect(server.bindings[0]['browser_id'], server.bindings[1]['browser_id']);
    expect(c.creatingSession, isFalse);
    c.dispose();
  });

  test('successful New Chat Only creates, selects and opens the session', () async {
    final server = _Server();
    final c = await boot(server);
    final created = await c.createChatOnlySession();
    expect(created, isNotNull);
    expect(c.selectedSessionId, created!.id);
    expect(c.sessions.any((s) => s.id == created.id), isTrue);
    expect(c.bannerError, isNull);
    expect(server.uris.any((u) => u.path == '/api/v1/sessions/${created.id}/ws'), isTrue);
    c.dispose();
  });

  test('global WS connect failure sets bannerError with URI and reason', () async {
    final server = _Server()..failGlobalConnect = true;
    final c = await boot(server);
    expect(c.uiErrorFor(UiErrorScope.serverConnection)?.detail, contains('ws://192.168.1.50:4096/api/v1/ws'));
    c.clearBannerError();
    final created = await c.createChatOnlySession();
    expect(created, isNull);
    expect(c.bannerError, contains('Cannot connect global WebSocket ws://192.168.1.50:4096/api/v1/ws'));
    expect(c.bannerError, contains('Connection refused'));
    expect(server.bindings, isEmpty);
    expect(c.creatingSession, isFalse);
    // Server comes back: retry succeeds and reconnects the global socket.
    server.failGlobalConnect = false;
    final retry = await c.createChatOnlySession();
    expect(retry, isNotNull);
    expect(c.bannerError, isNull);
    c.dispose();
  });

  test('conversation.binding error sets bannerError including code', () async {
    final server = _Server()..bindingErrorCode = 'workspace_in_use';
    final c = await boot(server);
    final created = await c.createChatOnlySession();
    expect(created, isNull);
    expect(c.bannerError, contains('workspace_in_use'));
    expect(c.creatingSession, isFalse);
    await c.refreshWorkspace();
    expect(c.bannerError, contains('workspace_in_use'), reason: 'refresh must not wipe the error');
    c.dispose();
  });

  test('POST /api/v1/sessions failure sets bannerError', () async {
    final server = _Server();
    final c = await boot(server);
    failCreate = true;
    final created = await c.createChatOnlySession();
    expect(created, isNull);
    expect(c.bannerError, contains('boom'));
    expect(c.selectedSessionId, isNull);
    c.dispose();
  });

  test('sendMessage without an open session socket sets bannerError', () async {
    final server = _Server()..failSessionConnect = true;
    final c = await boot(server);
    final created = await c.createChatOnlySession();
    expect(created, isNotNull);
    expect(c.uiErrorFor(UiErrorScope.sessionStream)?.message, contains('Session stream disconnected'));
    c.clearBannerError();
    await c.sendMessage('hello');
    expect(c.uiErrorFor(UiErrorScope.composer)?.message, contains('Not connected to server'));
    c.dispose();
  });

  testWidgets('Draft-first send failure shows dismissible inline error on phone', (tester) async {
    tester.view.physicalSize = const Size(400, 800);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    final server = _Server()..bindingErrorCode = 'workspace_in_use';
    final c = await boot(server);
    await tester.pumpWidget(MicrocrabApp(controller: c));
    await tester.pumpAndSettle();
    expect(find.byKey(const Key('compact-chat-pane')), findsOneWidget);
    await tester.enterText(find.byKey(const Key('composer-field')), 'Hello draft');
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('send-turn-button')));
    await tester.pumpAndSettle();
    expect(find.byKey(const Key('workspace-error-banner')), findsOneWidget);
    expect(
      find.descendant(
        of: find.byKey(const Key('workspace-error-banner')),
        matching: find.textContaining('workspace_in_use'),
      ),
      findsOneWidget,
    );
    await tester.tap(find.byKey(const Key('workspace-error-dismiss')));
    await tester.pumpAndSettle();
    expect(find.byKey(const Key('workspace-error-banner')), findsNothing);
    c.dispose();
  });

  testWidgets('Draft-first send failure shows inline error in split layout; retry succeeds', (tester) async {
    tester.view.physicalSize = const Size(1100, 800);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    final server = _Server()..bindingErrorCode = 'workspace_in_use';
    final c = await boot(server);
    await tester.pumpWidget(MicrocrabApp(controller: c));
    await tester.pumpAndSettle();
    expect(find.byKey(const Key('split-workspace-shell')), findsOneWidget);
    await tester.enterText(find.byKey(const Key('composer-field')), 'Hello split');
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('send-turn-button')));
    await tester.pumpAndSettle();
    expect(find.byKey(const Key('workspace-error-banner')), findsOneWidget);

    server.bindingErrorCode = null;
    await tester.tap(find.byKey(const Key('send-turn-button')));
    await tester.pumpAndSettle();
    expect(c.selectedSessionId, isNotNull);
    expect(c.bannerError, isNull);
    c.dispose();
  });

  test('turn.submit sent by sendMessage carries no activate_if_idle', () async {
    final server = _Server();
    final c = await boot(server);
    final created = await c.createChatOnlySession();
    expect(created, isNotNull);
    await c.sendMessage('First_message_alpha');
    await Future<void>.delayed(const Duration(milliseconds: 20));
    expect(server.turnSubmits, hasLength(1));
    final params = server.turnSubmits.single;
    expect(params.containsKey('activate_if_idle'), isFalse);
    expect(params.keys.toSet(), {'input', 'operation_id'});
    expect((params['input'] as Map)['parts'], [
      {'type': 'text', 'text': 'First_message_alpha'},
    ]);
    expect(c.bannerError, isNull);
    c.dispose();
  });

  test('leaving a session (back to list) clears a chat send-failure banner', () async {
    final server = _Server()..rejectTurnSubmit = true;
    final c = await boot(server);
    final created = await c.createChatOnlySession();
    expect(created, isNotNull);
    await c.sendMessage('hello');
    expect(c.uiErrorFor(UiErrorScope.composer)?.message, contains("Couldn't send message"));
    await c.selectSession(null);
    expect(c.selectedSessionId, isNull);
    expect(c.bannerError, isNull);
    // Re-entering the same session does not resurrect the error.
    await c.selectSession(created!.id);
    expect(c.bannerError, isNull);
    c.dispose();
  });

  test('switching to another session clears a chat send-failure banner', () async {
    final server = _Server();
    final c = await boot(server);
    final a = await c.createChatOnlySession();
    await c.selectSession(null);
    final b = await c.createChatOnlySession();
    expect(a, isNotNull);
    expect(b, isNotNull);
    await c.selectSession(a!.id);
    server.rejectTurnSubmit = true;
    await c.sendMessage('hello');
    expect(c.bannerError, contains("Couldn't send message"));
    await c.selectSession(b!.id);
    expect(c.selectedSessionId, b.id);
    expect(c.bannerError, isNull);
    c.dispose();
  });

  test('New Chat Only failure banner on the list survives selectSession(null) and refresh', () async {
    final server = _Server();
    final c = await boot(server);
    failCreate = true;
    expect(await c.createChatOnlySession(), isNull);
    expect(c.bannerError, contains('boom'));
    await c.selectSession(null);
    expect(c.bannerError, contains('boom'));
    await c.refreshWorkspace();
    expect(c.bannerError, contains('boom'));
    c.dispose();
  });

  test('Android Sandbox creation is rejected when allowAndroidSandbox is false (iOS)', () async {
    final store = MemoryCredentialStore();
    await store.saveProfiles([profile]);
    await store.saveActiveServerId(profile.id);
    final c = AppController(
      credentialStore: store,
      cookieExtractor: _Cookies(),
      httpTransportFactory: http,
      wsConnector: _Server(),
      allowAndroidSandbox: false,
    );
    await c.initialize();
    final created = await c.createChatOnlySession();
    expect(created, isNull);
    expect(c.bannerError, contains('only be created on Android'));
    c.dispose();
  });

  test('turn.submit retains identical operation_id on uncertain retry', () async {
    final server = _Server()..rejectTurnSubmit = true;
    final c = await boot(server);
    final created = await c.createChatOnlySession();
    expect(created, isNotNull);
    await c.sendMessage('Retry me');
    await c.retryFailedSend();
    expect(server.turnSubmits, hasLength(2));
    expect(
      server.turnSubmits[0]['operation_id'],
      equals(server.turnSubmits[1]['operation_id']),
    );
    c.dispose();
  });

  test('slash command with allow_while_busy false is blocked while session is running', () async {
    final server = _Server();
    final c = await boot(server);
    final created = await c.createChatOnlySession();
    expect(created, isNotNull);
    final sessionConn = server.sessionConns.last;
    sessionConn.emit({
      'type': 'subscribed',
      'session_id': created!.id,
      'meta': {
        'session': {
          'id': created.id,
          'title': 'Busy',
          'project_id': null,
          'host_flavor': 'android_sandbox',
          'status': 'running',
        },
      },
      'slash_catalog': [
        {
          'name': 'compact',
          'owner': 'server',
          'description': 'Compact context',
          'usage': '/compact',
          'allow_while_busy': false,
        },
      ],
    });
    await Future<void>.delayed(const Duration(milliseconds: 20));
    await c.sendMessage('/compact');
    expect(c.uiErrorFor(UiErrorScope.composer)?.message, contains('cannot run while a turn is active'));
    c.dispose();
  });
}
