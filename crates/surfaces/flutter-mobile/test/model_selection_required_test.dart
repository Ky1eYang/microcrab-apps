import 'dart:async';
import 'dart:convert';

import 'package:flutter_test/flutter_test.dart';
import 'package:microcrab_mobile/auth/cookie_extractor.dart';
import 'package:microcrab_mobile/auth/credential_store.dart';
import 'package:microcrab_mobile/auth/server_profile.dart';
import 'package:microcrab_mobile/connected/android_sandbox_host.dart';
import 'package:microcrab_mobile/connected/api_client.dart';
import 'package:microcrab_mobile/connected/app_controller.dart';
import 'package:microcrab_mobile/connected/models.dart';
import 'package:microcrab_mobile/connected/ws_transport.dart';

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

class _Server implements WsConnector {
  /// When true, turn.submit on a session without a model fails with
  /// model_selection_required.
  bool requireModel = false;
  final Set<String> sessionsWithModel = {};
  final List<Map<String, dynamic>> turnSubmits = [];

  @override
  Future<WsConnection> connect(Uri uri, {required Map<String, String> headers}) async {
    final conn = _Conn(uri, this);
    if (uri.path.startsWith('/api/v1/sessions/')) {
      final sid = uri.pathSegments[uri.pathSegments.length - 2];
      Timer(
        const Duration(milliseconds: 1),
        () => conn.emit({
          'v': 1,
          'type': 'subscribed',
          'session_id': sid,
          'meta': {
            'session': {'id': sid, 'status': 'idle', 'revision': 3},
          },
        }),
      );
    }
    return conn;
  }

  void onFrame(_Conn conn, Map<String, dynamic> frame) {
    final reqId = frame['request_id'];
    if (frame['type'] != 'command' || reqId == null) return;
    if (frame['method'] == 'turn.submit') {
      turnSubmits.add(Map<String, dynamic>.from(frame['params'] as Map));
      final sid = conn.uri.pathSegments[conn.uri.pathSegments.length - 2];
      if (requireModel && !sessionsWithModel.contains(sid)) {
        scheduleMicrotask(() => conn.emit({
              'type': 'result',
              'v': 1,
              'request_id': reqId,
              'ok': false,
              'error': {
                'code': 'model_selection_required',
                'message':
                    'No model is selected; configure a provider and select a model before starting a model turn',
                'retryable': false,
              },
            }));
        return;
      }
    }
    scheduleMicrotask(() => conn.emit({
          'type': 'result',
          'v': 1,
          'request_id': reqId,
          'ok': true,
          'data': <String, dynamic>{'host_flavor': 'android_sandbox', 'server_owned': true},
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
  Future<void> closeWorkspace({required String profileId, required String ownerId, required String workspaceId}) async {}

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

  /// Server default model; null simulates a server without a default model.
  Map<String, dynamic>? serverDefault;
  late bool rejectCreateWithoutModel;
  late List<Map<String, dynamic>> createBodies;
  late List<Map<String, dynamic>> setModelBodies;
  late List<Map<String, dynamic>> listedSessions;
  late _Server server;

  const requiredError = HttpResponseData(
    statusCode: 400,
    body:
        '{"error":{"code":"model_selection_required","message":"No model is selected; configure a provider and select a model before starting a model turn"}}',
  );

  _Http http() => _Http((method, uri, body) async {
        if (uri.path == '/api/v1/identity') {
          return const HttpResponseData(statusCode: 200, body: '{"id":"alice","user_id":"alice","name":"alice"}');
        }
        if (uri.path == '/api/v1/projects') {
          return const HttpResponseData(statusCode: 200, body: '{"items":[]}');
        }
        if (uri.path == '/api/v1/models') {
          return HttpResponseData(
            statusCode: 200,
            body: jsonEncode({
              'items': [
                {'provider_id': 'user:personal', 'id': 'personal-model', 'name': 'Personal'},
              ],
              'default_model_selection': serverDefault,
            }),
          );
        }
        if (uri.path == '/api/v1/sessions' && method == 'GET') {
          return HttpResponseData(
            statusCode: 200,
            body: jsonEncode({'items': listedSessions, 'complete': true, 'unavailable': []}),
          );
        }
        if (uri.path.startsWith('/api/v1/conversations/') && uri.path.endsWith('/agents')) {
          return const HttpResponseData(
            statusCode: 200,
            body:
                '{"items":[{"component":"sha256:test-chat-agent","name":"chat","modes":[{"name":"default","role":"main_agent"}]}],"unavailable":0}',
          );
        }
        if (uri.path == '/api/v1/settings') {
          return HttpResponseData(
            statusCode: 200,
            body: jsonEncode({
              'effective': {'agent': 'chat', 'mode': 'default', 'model_selection': serverDefault},
            }),
          );
        }
        if (uri.path == '/api/v1/sessions' && method == 'POST') {
          final b = jsonDecode(body!) as Map<String, dynamic>;
          createBodies.add(b);
          if (rejectCreateWithoutModel && b['model_selection'] == null && serverDefault == null) {
            return requiredError;
          }
          final sel = b['model_selection'] ?? serverDefault;
          return HttpResponseData(
            statusCode: 200,
            body: jsonEncode({
              'id': b['conversation_id'],
              'title': 'New Chat',
              'project_id': null,
              'host_flavor': 'android_sandbox',
              'status': 'idle',
              'revision': 0,
              'model_selection': sel,
            }),
          );
        }
        if (method == 'PUT' && uri.path.endsWith('/model')) {
          final b = jsonDecode(body!) as Map<String, dynamic>;
          setModelBodies.add(b);
          final sid = uri.pathSegments[uri.pathSegments.length - 2];
          server.sessionsWithModel.add(sid);
          return HttpResponseData(
            statusCode: 200,
            body: jsonEncode({
              'session': {
                'id': sid,
                'title': 'Legacy',
                'project_id': null,
                'host_flavor': 'android_sandbox',
                'status': 'idle',
                'revision': (b['expected_revision'] as int) + 1,
                'model_selection': {
                  'provider_id': b['provider_id'],
                  'model': b['model'],
                  if (b['variant'] != null) 'variant': b['variant'],
                },
              },
            }),
          );
        }
        if (method == 'PUT' && uri.path.endsWith('/runtime')) {
          return const HttpResponseData(statusCode: 200, body: '{}');
        }
        return const HttpResponseData(statusCode: 404, body: '{}');
      });

  Future<AppController> boot() async {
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

  Future<void> settle() => Future<void>.delayed(const Duration(milliseconds: 40));

  setUp(() {
    serverDefault = null;
    rejectCreateWithoutModel = false;
    createBodies = [];
    setModelBodies = [];
    listedSessions = [];
    server = _Server();
  });

  test('session creation includes the model picked in the draft (with variant)', () async {
    final c = await boot();
    c.setDraftModelSelection(
      const ModelSelection(providerId: 'user:personal', model: 'personal-model', variant: 'high'),
    );
    final created = await c.createChatOnlySession(title: 'hello');
    expect(created, isNotNull);
    expect(createBodies.single['model_selection'], {
      'provider_id': 'user:personal',
      'model': 'personal-model',
      'variant': 'high',
    });
    c.dispose();
  });

  test('session creation includes the server-reported default when nothing was picked', () async {
    serverDefault = {'provider_id': 'openai', 'model': 'gpt-5'};
    final c = await boot();
    final created = await c.createChatOnlySession(title: 'hello');
    expect(created, isNotNull);
    expect(createBodies.single['model_selection'], {'provider_id': 'openai', 'model': 'gpt-5'});
    c.dispose();
  });

  test('session creation omits model_selection when neither a pick nor a default exists', () async {
    final c = await boot();
    final created = await c.createChatOnlySession(title: 'hello');
    expect(created, isNotNull);
    expect(createBodies.single.containsKey('model_selection'), isFalse);
    c.dispose();
  });

  test('model_selection_required on create shows a prompt, requests the picker, and retries after selection',
      () async {
    rejectCreateWithoutModel = true;
    final c = await boot();
    final seqBefore = c.modelPickerRequestSeq;
    const longText =
        'Please summarise the quarterly report and list every open risk with its owner and due date';
    await c.sendDraftMessage(longText);
    await settle();
    expect(createBodies, hasLength(1));
    expect(c.selectedSessionId, isNull);
    expect(c.modelPickerRequestSeq, seqBefore + 1);
    expect(c.awaitingModelSelection, isTrue);
    expect(c.uiErrorFor(UiErrorScope.composer)?.code, kModelSelectionRequiredCode);
    expect(c.bannerError, kModelSelectionRequiredMessage);
    expect(c.bannerError, isNot(contains('model_selection_required')));
    expect(c.draftNewSessionText, longText);
    expect(
      friendlyErrorMessage(const ApiException(
        statusCode: 400,
        code: 'model_selection_required',
        message: 'No model is selected; configure a provider and select a model',
        kind: AuthFailureKind.serverError,
      )),
      kModelSelectionRequiredMessage,
    );

    // User picks a model in the picker: the deferred draft send is retried
    // with the full original text and the chosen model.
    c.setDraftModelSelection(
      const ModelSelection(providerId: 'user:personal', model: 'personal-model'),
    );
    await settle();
    await settle();
    expect(createBodies, hasLength(2));
    expect(createBodies.last['model_selection'], {
      'provider_id': 'user:personal',
      'model': 'personal-model',
    });
    expect(((server.turnSubmits.single['input'] as Map)['parts'] as List).single['text'], longText);
    expect(c.selectedSessionId, isNotNull);
    expect(c.awaitingModelSelection, isFalse);
    expect(server.turnSubmits, hasLength(1));
    c.dispose();
  });

  test('dormant session without a model gets the remembered/default model before turn.submit', () async {
    serverDefault = {'provider_id': 'openai', 'model': 'gpt-5'};
    listedSessions = [
      {
        'id': 'legacy-1',
        'title': 'Legacy',
        'project_id': null,
        'host_flavor': 'android_sandbox',
        'status': 'idle',
        'revision': 3,
        'model': null,
        'model_selection': null,
      },
    ];
    server.requireModel = true;
    final c = await boot();
    await c.refreshWorkspace();
    await c.selectSession('legacy-1');
    await settle();
    await c.sendMessage('continue');
    await settle();
    expect(setModelBodies, hasLength(1));
    expect(setModelBodies.single['provider_id'], 'openai');
    expect(setModelBodies.single['model'], 'gpt-5');
    expect(setModelBodies.single['expected_revision'], 3);
    expect(server.turnSubmits, hasLength(1));
    expect(c.bannerError, isNull);
    c.dispose();
  });

  test('model_selection_required on turn.submit prompts for a model and retries after selection', () async {
    listedSessions = [
      {
        'id': 'legacy-2',
        'title': 'Legacy',
        'project_id': null,
        'host_flavor': 'android_sandbox',
        'status': 'idle',
        'revision': 1,
        'model': null,
        'model_selection': null,
      },
    ];
    server.requireModel = true;
    final c = await boot();
    await c.refreshWorkspace();
    await c.selectSession('legacy-2');
    await settle();
    final seqBefore = c.modelPickerRequestSeq;
    await c.sendMessage('continue please');
    await settle();
    expect(setModelBodies, isEmpty, reason: 'no pick, default or remembered model');
    expect(c.modelPickerRequestSeq, seqBefore + 1);
    expect(c.bannerError, kModelSelectionRequiredMessage);
    expect(c.draftForSession('legacy-2'), 'continue please');

    final err = await c.updateSessionModel(
      const ModelSelection(providerId: 'user:personal', model: 'personal-model', variant: 'low'),
    );
    expect(err, isNull);
    await settle();
    await settle();
    expect(setModelBodies.single['variant'], 'low');
    expect(server.turnSubmits, hasLength(2));
    expect(c.bannerError, isNull);
    expect(c.awaitingModelSelection, isFalse);
    c.dispose();
  });
}
