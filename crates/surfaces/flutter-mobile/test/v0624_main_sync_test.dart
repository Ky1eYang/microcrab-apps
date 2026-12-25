import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:crypto/crypto.dart';
import 'package:flutter_test/flutter_test.dart';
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

class _NoopCookies implements CookieExtractor {
  @override
  Future<void> clearCookies(Uri serverUri) async {}

  @override
  Future<String?> readSessionCookie(Uri serverUri) async => null;
}

void main() {
  group('v0.6.24 version & metadata', () {
    test('kAppVersion is 0.6.24', () {
      expect(kAppVersion, '0.6.24');
    });
  });

  group('AndroidSandboxHost protocol v2', () {
    late Directory tmpDir;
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
      host = AndroidSandboxHost(
        browserId: '11111111-1111-4111-8111-111111111111',
        workspaceId: '22222222-2222-4222-8222-222222222222',
        baseDir: tmpDir,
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
      expect(d['host_id'], host.browserId);
      expect(d['workspace_id'], host.workspaceId);
      expect(d['workspace_root'], '/workspace');
      expect((d['bridge_instance_id'] as String).isNotEmpty, isTrue);

      // Recompute independently clearing descriptor_digest and bridge_instance_id.
      final canonical = jsonDecode(jsonEncode(d)) as Map<String, dynamic>;
      canonical['descriptor_digest'] = '';
      canonical['bridge_instance_id'] = '';
      canonical['tool_capabilities'] = (canonical['tool_capabilities'] as List).cast<String>()..sort();
      canonical['supported_primitives'] = (canonical['supported_primitives'] as List).cast<String>()..sort();
      final expected = sha256.convert(utf8.encode(jsonEncode(canonical))).toString();
      expect(d['descriptor_digest'], expected);

      // Restarting host yields a new bridge_instance_id but identical descriptor_digest.
      final restarted = AndroidSandboxHost(
        browserId: host.browserId,
        workspaceId: host.workspaceId,
        baseDir: tmpDir,
      );
      expect(restarted.descriptor()['bridge_instance_id'], isNot(d['bridge_instance_id']));
      expect(restarted.descriptor()['descriptor_digest'], d['descriptor_digest']);
    });

    test('canonical path containment blocks .. traversal and symlink escape', () async {
      expect(
        () => host.realPath('/workspace/../etc/passwd'),
        throwsA(isA<HostFault>().having((e) => e.code, 'code', 'denied')),
      );
      expect(
        () => host.realPath('../../etc/passwd'),
        throwsA(isA<HostFault>().having((e) => e.code, 'code', 'denied')),
      );
      expect(
        () => host.realPath('/etc/passwd'),
        throwsA(isA<HostFault>().having((e) => e.code, 'code', 'denied')),
      );

      // Create an outside file and a symlink inside workspace pointing to it.
      final outside = File('${tmpDir.path}/secret.txt');
      await outside.writeAsString('top-secret');
      final escapeLink = Link('${host.root.path}/escape.txt');
      await escapeLink.create(outside.path);

      expect(
        () => host.realPath('/workspace/escape.txt'),
        throwsA(isA<HostFault>().having((e) => e.code, 'code', 'denied')),
      );
    });

    test('write, mutate, and idempotent operation receipts + status/recovery', () async {
      final replies = <Map<String, dynamic>>[];
      Future<void> send(Map<String, dynamic> f) async => replies.add(f);

      final writeFrame = <String, dynamic>{
        'kind': 'request',
        'request_id': 'req-1',
        'operation_id': 'op-write-1',
        'lease_generation': host.lease,
        'method': {
          'method': 'write',
          'params': {
            'path': 'hello.txt',
            'content': 'hello sandbox\n',
            'precondition': 'missing',
          },
        },
      };

      await host.handle(writeFrame, scope, send);
      expect(replies.length, 1);
      final firstOk = (replies.first['result'] as Map)['Ok'] as Map;
      final version = firstOk['version'] as String;
      expect(firstOk['bytes'], 14);

      // Replay with same operation_id + payload returns cached Ok without conflict.
      await host.handle(writeFrame, scope, send);
      expect(replies.length, 2);
      expect((replies[1]['result'] as Map)['Ok']['version'], version);

      // Conflicting payload with same operation_id returns operation_conflict.
      await host.handle({
        ...writeFrame,
        'request_id': 'req-2',
        'method': {
          'method': 'write',
          'params': {
            'path': 'hello.txt',
            'content': 'different',
            'precondition': 'missing',
          },
        },
      }, scope, send);
      expect((replies[2]['result'] as Map)['Err']['code'], 'operation_conflict');

      // Status frame returns durable receipt.
      await host.handle({
        'kind': 'status',
        'request_id': 'req-status',
        'operation_id': 'op-write-1',
        'lease_generation': host.lease,
      }, scope, send);
      expect(replies[3]['kind'], 'receipt');
      expect((replies[3]['receipt'] as Map)['operation_id'], 'op-write-1');

      // Mutate (move) succeeds using expected_version.
      await host.handle({
        'kind': 'request',
        'request_id': 'req-move',
        'operation_id': 'op-move-1',
        'lease_generation': host.lease,
        'method': {
          'method': 'mutate',
          'params': {
            'move': {
              'path': 'hello.txt',
              'destination': 'moved.txt',
              'expected_version': version,
              'content': 'moved content',
            },
          },
        },
      }, scope, send);
      final moveOk = (replies[4]['result'] as Map)['Ok'] as Map;
      expect(moveOk['source_removed'], isTrue);
      expect(moveOk['destination_written'], isTrue);
      expect(File('${host.root.path}/hello.txt').existsSync(), isFalse);
      expect(File('${host.root.path}/moved.txt').readAsStringSync(), 'moved content');
    });

    test('shell_launch executes inside sandbox root with HOME/TMPDIR confined', () async {
      final launched = await host.execute('shell_launch', {
        'command': r'pwd && echo "HOME=$HOME" && echo "TMPDIR=$TMPDIR"',
        'output_bytes': 65536,
      }) as Map;
      final handle = launched['handle'] as int;
      final waited = await host.execute('process_wait', {'handle': handle}) as Map;
      expect(waited['code'], 0);
      final read = await host.execute('shell_read', {'handle': handle}) as Map;
      final stdout = read['stdout'] as String;
      final canonicalRoot = await host.root.resolveSymbolicLinks();
      expect(stdout, contains(canonicalRoot));
      expect(stdout, contains('HOME=${host.root.path}'));
      expect(stdout, contains('TMPDIR=${host.root.path}/tmp'));
    });

    test('read_file streams 16 KiB transfer_chunk frames without wire.part', () async {
      final payload = List<int>.generate(40960, (i) => i % 251);
      await File('${host.root.path}/big.bin').writeAsBytes(payload, flush: true);

      final replies = <Map<String, dynamic>>[];
      await host.handle({
        'kind': 'request',
        'request_id': 'req-big',
        'operation_id': 'op-big',
        'lease_generation': host.lease,
        'method': {
          'method': 'read_file',
          'params': {'path': 'big.bin', 'max_bytes': 1024 * 1024},
        },
      }, scope, (f) async => replies.add(f));

      // 1 header response + ceil(40960 / 16384) = 3 chunks.
      expect(replies.length, 4);
      final header = (replies.first['result'] as Map)['Ok'] as Map;
      expect(header['byte_length'], 40960);
      expect(header['kind'], 'bytes');
      expect(header['sha256'], sha256.convert(payload).toString());

      final reassembled = <int>[];
      for (var i = 1; i < replies.length; i++) {
        final chunk = replies[i];
        expect(chunk['kind'], 'transfer_chunk');
        expect(chunk['transfer_id'], header['transfer_id']);
        expect(chunk['sequence'], i - 1);
        expect(chunk['eof'], i == replies.length - 1);
        final data = (chunk['data'] as List).cast<int>();
        expect(data.length, lessThanOrEqualTo(kHostChunkBytes));
        reassembled.addAll(data);
      }
      expect(reassembled, payload);
    });

    test('GlobalWsClient answers early ping & recovery frames before conversation.attach resolves', () async {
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
        // Verify conversation_host replies are NEVER wrapped in wire.part.
        if (decoded['lane'] == 'conversation_host') {
          expect(decoded['type'], isNot('wire.part'));
          hostReplies.add(decoded);
          if (hostReplies.length == 2) {
            // Now resolve conversation.attach after early frames were answered.
            scheduleMicrotask(() => conn.push({
                  'type': 'result',
                  'v': 1,
                  'request_id': attachReqId,
                  'ok': true,
                  'data': {
                    'attached': true,
                    'ready': true,
                    'host_flavor': 'browser_sandbox',
                    'connection_generation': '7',
                    'scope': scope,
                  },
                }));
          }
          return;
        }
        final reqId = decoded['request_id']?.toString();
        if (decoded['method'] == 'conversation.binding') {
          scheduleMicrotask(() => conn.push({
                'type': 'result',
                'v': 1,
                'request_id': reqId,
                'ok': true,
                'data': {
                  'host_flavor': 'browser_sandbox',
                  'server_owned': false,
                  ...scope,
                },
              }));
        } else if (decoded['method'] == 'conversation.attach') {
          attachReqId = reqId!;
          final lease = (decoded['params'] as Map)['lease_generation'] as String;
          // Send early ping & recovery BEFORE replying to conversation.attach.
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

      final client = GlobalWsClient(profile: profile, connector: connector);
      await client.connect();
      final attached = await client.attachSandbox(
        conversationId: scope['conversation_id'] as String,
        browserId: host.browserId,
        workspaceId: host.workspaceId,
        baseDir: tmpDir,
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
