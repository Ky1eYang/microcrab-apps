import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:crypto/crypto.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:microcrab_mobile/ui/screens/trace_inspector.dart';
import 'package:material_ui/material_ui.dart';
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
import 'package:microcrab_mobile/ui/screens/model_picker_sheet.dart';
import 'package:microcrab_mobile/ui/theme.dart';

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
  _FakeConn(this.onSend);
  final void Function(String raw, _FakeConn conn) onSend;
  final StreamController<String> _incoming = StreamController<String>();
  final List<String> sentRaw = [];
  bool closed = false;

  void push(Map<String, dynamic> frame) {
    if (!closed) _incoming.add(jsonEncode(frame));
  }

  @override
  Stream<String> get incoming => _incoming.stream;

  @override
  void sendText(String data) {
    sentRaw.add(data);
    onSend(data, this);
  }

  @override
  Future<void> close([int? code, String? reason]) async {
    closed = true;
    if (!_incoming.isClosed) await _incoming.close();
  }
}

class _FakeConnector implements WsConnector {
  _FakeConnector(this.onSend);
  final void Function(Uri uri, String raw, _FakeConn conn) onSend;
  final List<_FakeConn> conns = [];

  @override
  Future<WsConnection> connect(Uri uri, {required Map<String, String> headers}) async {
    final c = _FakeConn((raw, conn) => onSend(uri, raw, conn));
    conns.add(c);
    return c;
  }
}

class _FakeHostBackend implements AndroidHostBackend {
  final List<Map<String, dynamic>> handledFrames = [];
  final List<int?> cancelledHandles = [];
  final List<String?> cancelledOperations = [];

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
  }) async {
    handledFrames.add(frame);
    if (frame['kind'] == 'ping') {
      return [
        {'kind': 'pong', 'lease_generation': leaseGeneration},
      ];
    }
    final method = frame['method'];
    final name = method is Map ? method['method']?.toString() : null;
    if (name == 'recovery') {
      return [
        {
          'kind': 'response',
          'request_id': frame['request_id'],
          'operation_id': frame['operation_id'],
          'result': {'Ok': const <Map<String, dynamic>>[]},
        },
      ];
    }
    return [
      {
        'kind': 'response',
        'request_id': frame['request_id'],
        'operation_id': frame['operation_id'],
        'result': {'Ok': const <String, dynamic>{}},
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
  }) async {
    cancelledHandles.add(handle);
    cancelledOperations.add(operationId);
    return true;
  }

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

class _NoopCookies implements CookieExtractor {
  @override
  Future<void> clearCookies(Uri serverUri) async {}

  @override
  Future<String?> readSessionCookie(Uri serverUri) async => null;
}

void main() {
  group('v0.6.24 version & metadata', () {
    test('kAppVersion is 0.6.30', () {
      expect(kAppVersion, '0.6.30');
    });
  });

  group('AndroidSandboxHost protocol v2 (native bridge)', () {
    late Directory tmpDir;
    late _FakeHostBackend backend;
    late AndroidSandboxHost host;
    final scope = <String, dynamic>{
      'scope_version': 3,
      'scope_kind': 'conversation',
      'binding_id': '00000000-0000-4000-8000-000000000001',
      'backend_id': 'backend-test',
      'conversation_id': '00000000-0000-4000-8000-000000000002',
    };

    setUp(() async {
      tmpDir = await Directory.systemTemp.createTemp('mc_sandbox_test_');
      backend = _FakeHostBackend();
      host = AndroidSandboxHost(
        profileId: 'prof-1',
        ownerId: 'owner-1',
        hostId: '11111111-1111-4111-8111-111111111111',
        workspaceId: '22222222-2222-4222-8222-222222222222',
        backend: backend,
      );
      await host.prepare();
    });

    tearDown(() async {
      await host.close();
      if (tmpDir.existsSync()) {
        await tmpDir.delete(recursive: true);
      }
    });

    test('descriptor_digest matches canonical Rust descriptor_fingerprint and survives restart', () {
      final d = host.descriptor();
      expect(d['protocol_version'], 2);
      expect(d['host_id'], host.hostId);
      expect(d['workspace_id'], host.workspaceId);
      expect(d['workspace_root'], '/workspace');
      expect((d['bridge_instance_id'] as String).isNotEmpty, isTrue);

      final canonical = jsonDecode(jsonEncode(d)) as Map<String, dynamic>;
      canonical['descriptor_digest'] = '';
      canonical['bridge_instance_id'] = '';
      canonical['tool_capabilities'] = (canonical['tool_capabilities'] as List).cast<String>()..sort();
      canonical['supported_primitives'] = (canonical['supported_primitives'] as List).cast<String>()..sort();
      final expected = sha256.convert(utf8.encode(jsonEncode(canonical))).toString();
      expect(d['descriptor_digest'], expected);

      final restarted = AndroidSandboxHost(
        profileId: 'prof-1',
        ownerId: 'owner-1',
        hostId: host.hostId,
        workspaceId: host.workspaceId,
        backend: backend,
      );
      expect(restarted.descriptor()['bridge_instance_id'], isNot(d['bridge_instance_id']));
      expect(restarted.descriptor()['descriptor_digest'], d['descriptor_digest']);
    });

    test('virtualPath blocks .. traversal and escaping paths', () {
      expect(
        () => AndroidSandboxHost.virtualPath('/workspace/../etc/passwd'),
        throwsA(isA<HostFault>().having((e) => e.code, 'code', 'denied')),
      );
      expect(
        () => AndroidSandboxHost.virtualPath('../../etc/passwd'),
        throwsA(isA<HostFault>().having((e) => e.code, 'code', 'denied')),
      );
      expect(
        () => AndroidSandboxHost.virtualPath('/etc/passwd'),
        throwsA(isA<HostFault>().having((e) => e.code, 'code', 'denied')),
      );
      expect(AndroidSandboxHost.virtualPath('a/b.txt'), '/workspace/a/b.txt');
    });

    test('handle delegates requests to backend and propagates cancel frames', () async {
      final replies = <Map<String, dynamic>>[];
      await host.handle({
        'kind': 'request',
        'request_id': 'req-1',
        'operation_id': 'op-1',
        'lease_generation': host.lease,
        'method': {'method': 'stat', 'params': {'path': 'a.txt'}},
      }, scope, (f) async => replies.add(f));
      expect(backend.handledFrames, hasLength(1));
      expect(replies, hasLength(1));

      await host.handle({
        'kind': 'cancel',
        'handle': 7,
        'operation_id': 'op-run-7',
      }, scope, (f) async => replies.add(f));
      expect(backend.cancelledHandles, contains(7));
      expect(backend.cancelledOperations, contains('op-run-7'));
    });

    test('SandboxIdentityStore isolates host_id and workspace mappings by (profileId, ownerId)', () async {
      final s1 = SandboxIdentityStore(tmpDir, profileId: 'p1', ownerId: 'u1');
      final s2 = SandboxIdentityStore(tmpDir, profileId: 'p1', ownerId: 'u2');
      final s3 = SandboxIdentityStore(tmpDir, profileId: 'p2', ownerId: 'u1');

      final h1 = await s1.hostId();
      final h2 = await s2.hostId();
      final h3 = await s3.hostId();
      expect({h1, h2, h3}, hasLength(3));

      await s1.remember('conv-x', 'ws-1');
      expect(await s1.workspaceFor('conv-x'), 'ws-1');
      expect(await s2.workspaceFor('conv-x'), isNull);
      expect(await s3.workspaceFor('conv-x'), isNull);
    });

    test('GlobalWsClient sends android_sandbox and answers early ping & recovery frames', () async {
      const profile = ServerProfile(
        id: 'srv-1',
        label: 'Test',
        serverUrl: 'http://127.0.0.1:4096',
        originHeader: 'http://127.0.0.1:4096',
      );
      final hostReplies = <Map<String, dynamic>>[];
      late String attachReqId;
      late _FakeConn serverConn;

      final connector = _FakeConnector((uri, raw, conn) {
        serverConn = conn;
        final decoded = jsonDecode(raw) as Map<String, dynamic>;
        if (decoded['lane'] == 'conversation_host') {
          expect(decoded['type'], isNot('wire.part'));
          hostReplies.add(decoded);
          if (hostReplies.length == 2) {
            scheduleMicrotask(() => conn.push({
                  'type': 'result',
                  'v': 1,
                  'request_id': attachReqId,
                  'ok': true,
                  'data': {
                    'attached': true,
                    'ready': true,
                    'host_flavor': 'android_sandbox',
                    'connection_generation': '7',
                    'scope': scope,
                  },
                }));
          }
          return;
        }
        final reqId = decoded['request_id']?.toString();
        if (decoded['method'] == 'conversation.binding') {
          expect(decoded['params']['host_flavor'], 'android_sandbox');
          scheduleMicrotask(() => conn.push({
                'type': 'result',
                'v': 1,
                'request_id': reqId,
                'ok': true,
                'data': {
                  'host_flavor': 'android_sandbox',
                  'server_owned': false,
                  ...scope,
                },
              }));
        } else if (decoded['method'] == 'conversation.attach') {
          expect(decoded['params']['host_flavor'], 'android_sandbox');
          attachReqId = reqId!;
          final lease = (decoded['params'] as Map)['lease_generation'] as String;
          scheduleMicrotask(() {
            serverConn.push({
              'lane': 'conversation_host',
              'conversation_id': scope['conversation_id'],
              'connection_generation': '7',
              'frame': {'kind': 'ping', 'lease_generation': lease},
            });
            serverConn.push({
              'lane': 'conversation_host',
              'conversation_id': scope['conversation_id'],
              'connection_generation': '7',
              'frame': {
                'kind': 'request',
                'request_id': 'early-rec',
                'operation_id': 'op-rec',
                'lease_generation': lease,
                'method': {'method': 'recovery'},
              },
            });
          });
        }
      });

      final client = GlobalWsClient(
        profile: profile,
        connector: connector,
        hostBackend: backend,
      );
      await client.connect();
      final attached = await client.attachSandbox(
        profileId: 'prof-1',
        ownerId: 'owner-1',
        conversationId: scope['conversation_id'] as String,
        hostId: host.hostId,
        workspaceId: host.workspaceId,
      );
      expect(attached['attached'], isTrue);
      expect(hostReplies.length, 2);
      expect(hostReplies[0]['connection_generation'], '7');
      expect((hostReplies[0]['frame'] as Map)['kind'], 'pong');
      expect(hostReplies[1]['connection_generation'], '7');
      expect((hostReplies[1]['frame'] as Map)['kind'], 'response');
      expect(((hostReplies[1]['frame'] as Map)['result'] as Map)['Ok'], isA<List>());
      await client.dispose();
    });
  });

  group('Slash commands, Decision model filter, control_model, TRACE-UX-1, A11Y-1', () {
    test('parseSlashCommand parses slash commands and ignores plain text/paths', () {
      final compact = parseSlashCommand('/compact');
      expect(compact?.command, 'compact');
      expect(compact?.rawArgs, '');

      final custom = parseSlashCommand('/review --strict file.dart');
      expect(custom?.command, 'review');
      expect(custom?.rawArgs, '--strict file.dart');

      expect(parseSlashCommand('hello world'), isNull);
      expect(parseSlashCommand('//comment'), isNull);
      expect(parseSlashCommand('/workspace/file.txt'), isNull);
    });

    test('SessionStateReducer ingests slash_catalog & session.slash_catalog_updated', () {
      const reducer = SessionStateReducer();
      var state = const SessionTranscriptState();

      state = reducer.applyFrame(state, {
        'type': 'subscribed',
        'session_id': 's1',
        'slash_catalog': [
          {
            'name': 'compact',
            'canonical_name': 'compact',
            'owner': 'server',
            'description': 'Compact conversation context',
            'usage': '/compact',
            'allow_while_busy': false,
          },
        ],
      });
      expect(state.slashCatalog.length, 1);
      expect(state.slashCatalog.first.name, 'compact');

      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'session.slash_catalog_updated',
        'data': {
          'items': [
            {
              'name': 'compact',
              'owner': 'server',
              'description': 'Compact',
              'usage': '/compact',
            },
            {
              'name': 'plan',
              'owner': 'agent',
              'description': 'Create a plan',
              'usage': '/plan <topic>',
            },
          ],
        },
      });
      expect(state.slashCatalog.map((e) => e.name).toList(), ['compact', 'plan']);
    });

    test('SessionStateReducer handles all control_model phases', () {
      const reducer = SessionStateReducer();
      var state = const SessionTranscriptState();

      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'control_model',
        'data': {'call_id': 'c1', 'phase': 'started', 'kind': 'decision', 'model': 'systemone'},
      });
      expect(state.controlModel?.phase, 'started');
      expect(state.controlModel?.isActive, isTrue);

      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'control_model',
        'data': {'call_id': 'c1', 'phase': 'reasoning_delta', 'text': 'Checking safety... '},
      });
      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'control_model',
        'data': {'call_id': 'c1', 'phase': 'reasoning_delta', 'text': 'Looks good.'},
      });
      expect(state.controlModel?.thinking, 'Checking safety... Looks good.');

      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'control_model',
        'data': {'call_id': 'c1', 'phase': 'deciding'},
      });
      expect(state.controlModel?.label, 'Deciding…');

      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'control_model',
        'data': {'call_id': 'c1', 'phase': 'settled', 'outcome': 'allow'},
      });
      expect(state.controlModel?.isActive, isFalse);
      expect(state.controlModel?.outcome, 'allow');

      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'control_model',
        'data': {'call_id': 'c2', 'phase': 'started'},
      });
      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'control_model',
        'data': {'call_id': 'c2', 'phase': 'failed'},
      });
      expect(state.controlModel?.phase, 'failed');

      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'control_model',
        'data': {'call_id': 'c3', 'phase': 'started'},
      });
      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'control_model',
        'data': {'call_id': 'c3', 'phase': 'cancelled'},
      });
      expect(state.controlModel?.phase, 'cancelled');

      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'turn',
        'data': {'status': 'completed'},
      });
      expect(state.controlModel, isNull);

      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'control_model',
        'data': {'call_id': 'c4', 'phase': 'started'},
      });
      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'history.reset',
        'data': {'history_lineage': 'lin-2'},
      });
      expect(state.controlModel, isNull);
    });

    test('AppController routes /compact to session.slash and handles unsupported_slash_command', () async {
      const profile = ServerProfile(
        id: 'srv-slash',
        label: 'Slash',
        serverUrl: 'http://127.0.0.1:4096',
        originHeader: 'http://127.0.0.1:4096',
      );
      final sentCommands = <Map<String, dynamic>>[];

      final http = _FakeHttp((method, uri, body) async {
        if (uri.path == '/api/v1/identity') {
          return const HttpResponseData(statusCode: 200, body: '{"id":"u1","user_id":"u1"}');
        }
        if (uri.path == '/api/v1/projects') {
          return const HttpResponseData(statusCode: 200, body: '{"items":[]}');
        }
        if (uri.path == '/api/v1/sessions') {
          return const HttpResponseData(
            statusCode: 200,
            body: '{"items":[{"id":"sess-1","title":"S1","project_id":null,"status":"idle"}],"complete":true,"unavailable":[]}',
          );
        }
        return const HttpResponseData(statusCode: 200, body: '{}');
      });

      final connector = _FakeConnector((uri, raw, conn) {
        final frame = jsonDecode(raw) as Map<String, dynamic>;
        final reqId = frame['request_id']?.toString();
        if (frame['type'] != 'command' || reqId == null) return;
        sentCommands.add(frame);
        if (frame['method'] == 'session.slash') {
          final cmds = (frame['params']['commands'] as List);
          final name = (cmds.first as Map)['command'];
          if (name == 'goal') {
            scheduleMicrotask(() => conn.push({
                  'type': 'result',
                  'v': 1,
                  'request_id': reqId,
                  'ok': false,
                  'error': {'code': 'unsupported_slash_command', 'message': 'Removed'},
                }));
            return;
          }
        }
        scheduleMicrotask(() => conn.push({
              'type': 'result',
              'v': 1,
              'request_id': reqId,
              'ok': true,
              'data': <String, dynamic>{},
            }));
      });

      final store = MemoryCredentialStore();
      await store.saveProfiles([profile]);
      await store.saveActiveServerId(profile.id);
      final c = AppController(
        credentialStore: store,
        cookieExtractor: _NoopCookies(),
        httpTransportFactory: () => http,
        wsConnector: connector,
      );
      await c.initialize();
      await c.selectSession('sess-1');

      await c.sendMessage('/compact');
      final slashCmd = sentCommands.where((f) => f['method'] == 'session.slash').toList();
      expect(slashCmd.length, 1);
      expect(((slashCmd.first['params']['commands'] as List).first as Map)['command'], 'compact');

      await c.sendMessage('/goal ship');
      expect(c.uiErrorFor(UiErrorScope.composer)?.message, contains('Unsupported slash command'));
      c.dispose();
    });

    testWidgets('ModelPickerSheet hides Native Decision models (systemone, openai-decision, google-decision)', (tester) async {
      const profile = ServerProfile(
        id: 'srv-m',
        label: 'Models',
        serverUrl: 'http://127.0.0.1:4096',
        originHeader: 'http://127.0.0.1:4096',
      );
      final http = _FakeHttp((method, uri, body) async {
        if (uri.path == '/api/v1/identity') {
          return const HttpResponseData(statusCode: 200, body: '{"id":"u1","user_id":"u1"}');
        }
        if (uri.path == '/api/v1/projects') {
          return const HttpResponseData(statusCode: 200, body: '{"items":[]}');
        }
        if (uri.path == '/api/v1/sessions') {
          return const HttpResponseData(statusCode: 200, body: '{"items":[],"complete":true,"unavailable":[]}');
        }
        if (uri.path == '/api/v1/models') {
          return HttpResponseData(
            statusCode: 200,
            body: jsonEncode({
              'items': [
                {'id': 'claude-sonnet-4', 'name': 'Claude Sonnet 4', 'provider_id': 'anthropic', 'protocol': 'anthropic', 'variants': ['default']},
                {'id': 'sys1', 'name': 'SystemOne Decision', 'provider_id': 'decision', 'protocol': 'systemone', 'variants': []},
                {'id': 'oai-dec', 'name': 'OpenAI Decision', 'provider_id': 'openai', 'protocol': 'openai-decision', 'variants': []},
                {'id': 'goog-dec', 'name': 'Google Decision', 'provider_id': 'google', 'protocol': 'google-decision', 'variants': []},
              ],
            }),
          );
        }
        return const HttpResponseData(statusCode: 200, body: '{}');
      });

      final connector = _FakeConnector((uri, raw, conn) {
        final frame = jsonDecode(raw) as Map<String, dynamic>;
        final reqId = frame['request_id']?.toString();
        if (reqId != null) {
          scheduleMicrotask(() => conn.push({'type': 'result', 'v': 1, 'request_id': reqId, 'ok': true, 'data': {}}));
        }
      });

      final store = MemoryCredentialStore();
      await store.saveProfiles([profile]);
      await store.saveActiveServerId(profile.id);
      final c = AppController(
        credentialStore: store,
        cookieExtractor: _NoopCookies(),
        httpTransportFactory: () => http,
        wsConnector: connector,
      );
      await c.initialize();
      await c.loadModels(force: true);

      await tester.pumpWidget(
        MaterialApp(
          theme: McTheme.light(),
          home: Scaffold(body: ModelPickerSheet(controller: c)),
        ),
      );
      await tester.pumpAndSettle();

      expect(find.text('Claude Sonnet 4'), findsOneWidget);
      expect(find.text('SystemOne Decision'), findsNothing);
      expect(find.text('OpenAI Decision'), findsNothing);
      expect(find.text('Google Decision'), findsNothing);
      c.dispose();
    });

    testWidgets('opening and closing Trace inspector and ModelPickerSheet does not notify during build', (tester) async {
      const profile = ServerProfile(
        id: 'srv-m',
        label: 'Models',
        serverUrl: 'http://127.0.0.1:4096',
        originHeader: 'http://127.0.0.1:4096',
      );
      var modelCalls = 0;
      final http = _FakeHttp((method, uri, body) async {
        if (uri.path == '/api/v1/identity') {
          return const HttpResponseData(statusCode: 200, body: '{"id":"u1","user_id":"u1"}');
        }
        if (uri.path == '/api/v1/projects') {
          return const HttpResponseData(statusCode: 200, body: '{"items":[]}');
        }
        if (uri.path == '/api/v1/sessions') {
          return const HttpResponseData(statusCode: 200, body: '{"items":[],"complete":true,"unavailable":[]}');
        }
        if (uri.path == '/api/v1/models') {
          modelCalls++;
          return HttpResponseData(
            statusCode: 200,
            body: jsonEncode({
              'items': [
                {'id': 'claude-sonnet-4', 'name': 'Claude Sonnet 4', 'provider_id': 'anthropic', 'protocol': 'anthropic', 'variants': ['default']},
                {'id': 'sys1', 'name': 'SystemOne Decision', 'provider_id': 'decision', 'protocol': 'systemone', 'variants': []},
                {'id': 'oai-dec', 'name': 'OpenAI Decision', 'provider_id': 'openai', 'protocol': 'openai-decision', 'variants': []},
                {'id': 'goog-dec', 'name': 'Google Decision', 'provider_id': 'google', 'protocol': 'google-decision', 'variants': []},
              ],
            }),
          );
        }
        return const HttpResponseData(statusCode: 200, body: '{}');
      });

      final connector = _FakeConnector((uri, raw, conn) {
        final frame = jsonDecode(raw) as Map<String, dynamic>;
        final reqId = frame['request_id']?.toString();
        if (reqId != null) {
          scheduleMicrotask(() => conn.push({'type': 'result', 'v': 1, 'request_id': reqId, 'ok': true, 'data': {}}));
        }
      });

      final store = MemoryCredentialStore();
      await store.saveProfiles([profile]);
      await store.saveActiveServerId(profile.id);
      final c = AppController(
        credentialStore: store,
        cookieExtractor: _NoopCookies(),
        httpTransportFactory: () => http,
        wsConnector: connector,
      );
      await c.initialize();
      await c.loadModels(force: true);

      final before = modelCalls;
      await tester.pumpWidget(
        MaterialApp(
          theme: McTheme.light(),
          home: ListenableBuilder(
            listenable: c,
            builder: (context, _) => Scaffold(
              body: Builder(
                builder: (context) => Column(
                  children: [
                    TextButton(
                      onPressed: () => showTraceInspectorSheet(
                        context,
                        controller: c,
                        sessionId: 'sess-1',
                      ),
                      child: const Text('Open trace'),
                    ),
                    TextButton(
                      onPressed: () => showModelPickerSheet(context, controller: c),
                      child: const Text('Open models'),
                    ),
                  ],
                ),
              ),
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();

      await tester.tap(find.text('Open models'));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      expect(find.byType(ModelPickerSheet), findsOneWidget);
      expect(modelCalls, before + 1);
      expect(find.text('Claude Sonnet 4'), findsOneWidget);
      await tester.binding.handlePopRoute();
      await tester.pumpAndSettle();
      expect(find.byType(ModelPickerSheet), findsNothing);

      await tester.tap(find.text('Open trace'));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      expect(find.byType(TraceInspectorView), findsOneWidget);
      await tester.binding.handlePopRoute();
      await tester.pumpAndSettle();
      expect(find.byType(TraceInspectorView), findsNothing);
      expect(tester.takeException(), isNull);

      await tester.pumpWidget(const SizedBox.shrink());
      c.dispose();
    });

    test('TRACE-UX-1 empty tool falls back to subject.kind then call_id; agent_lifecycle permission subject', () {
      final agentInit = ExecutionSnapshotItem.fromJson({
        'execution_id': '1',
        'tool': '',
        'subject': {'kind': 'agent_init'},
        'status': 'succeeded',
      });
      expect(agentInit.displayTool, 'agent_init');

      final callFallback = ExecutionSnapshotItem.fromJson({
        'execution_id': '2',
        'tool': '',
        'call_id': 'call-42',
        'status': 'succeeded',
      });
      expect(callFallback.displayTool, 'call-42');

      final perm = PermissionRequest.fromJson({
        'request_id': 'p1',
        'tool': '',
        'subject': {'kind': 'agent_lifecycle'},
      });
      expect(perm.displayTool, 'agent lifecycle');
    });

    test('A11Y-1 scroll-to-bottom Semantics label is present in chat_pane.dart', () {
      final src = File('lib/ui/screens/chat_pane.dart').readAsStringSync();
      expect(src, contains("label: 'Scroll to bottom'"));
      expect(src, contains('button: true'));
    });
  });
}
