import 'dart:async';
import 'dart:convert';
import 'dart:ui' show DisplayFeature, DisplayFeatureState, DisplayFeatureType;

import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:microcrab_mobile/auth/cookie_extractor.dart';
import 'package:microcrab_mobile/auth/credential_store.dart';
import 'package:microcrab_mobile/auth/server_profile.dart';
import 'package:microcrab_mobile/connected/api_client.dart';
import 'package:microcrab_mobile/connected/app_controller.dart';
import 'package:microcrab_mobile/connected/global_ws_client.dart';
import 'package:microcrab_mobile/connected/models.dart';
import 'package:microcrab_mobile/connected/session_reducer.dart';
import 'package:microcrab_mobile/connected/session_ws_client.dart';
import 'package:microcrab_mobile/connected/ws_transport.dart';
import 'package:microcrab_mobile/main.dart';
import 'package:microcrab_mobile/ui/responsive.dart';
import 'package:microcrab_mobile/ui/screens/error_banner.dart';
import 'package:microcrab_mobile/ui/screens/model_picker_sheet.dart';
import 'package:microcrab_mobile/ui/screens/trace_inspector.dart';
import 'package:microcrab_mobile/ui/theme.dart';
import 'package:microcrab_mobile/ui/widgets/assistant_status_line.dart';
import 'package:microcrab_mobile/ui/widgets/composer_card.dart';

class _FakeCookieExtractor implements CookieExtractor {
  @override
  Future<String?> readSessionCookie(Uri serverUri) async => 'tok';

  @override
  Future<void> clearCookies(Uri serverUri) async {}
}

class _FakeWsConnection implements WsConnection {
  final StreamController<String> incomingCtrl = StreamController<String>.broadcast();
  final List<Map<String, dynamic>> sentFrames = [];
  bool closed = false;

  @override
  Stream<String> get incoming => incomingCtrl.stream;

  @override
  void sendText(String text) {
    final decoded = jsonDecode(text) as Map<String, dynamic>;
    sentFrames.add(decoded);
    final method = decoded['method'];
    final reqId = decoded['request_id'];
    if (method == 'sessions.watch' || method == 'turn.submit' || method == 'client_tools.bind') {
      incomingCtrl.add(jsonEncode({
        'v': 1,
        'type': 'result',
        'request_id': reqId,
        'ok': true,
        'data': method == 'client_tools.bind'
            ? {'role': 'owner', 'can_interact': true, 'lease_id': 'lease-1', 'pending': []}
            : <String, dynamic>{},
      }));
    }
  }

  void drop() {
    closed = true;
    incomingCtrl.close();
  }

  @override
  Future<void> close([int? code, String? reason]) async {
    closed = true;
    await incomingCtrl.close();
  }
}

class _FakeWsConnector implements WsConnector {
  final List<_FakeWsConnection> globalConns = [];
  final List<_FakeWsConnection> sessionConns = [];

  @override
  Future<WsConnection> connect(Uri uri, {required Map<String, String> headers}) async {
    final conn = _FakeWsConnection();
    if (uri.path == '/api/v1/ws') {
      globalConns.add(conn);
    } else {
      sessionConns.add(conn);
      Future<void>.microtask(() {
        if (!conn.closed) {
          conn.incomingCtrl.add(jsonEncode({
            'v': 1,
            'type': 'subscribed',
            'session_id': uri.pathSegments[uri.pathSegments.length - 2],
            'meta': {'session': {'id': uri.pathSegments[uri.pathSegments.length - 2], 'title': 'Web Project Chat', 'project_id': 'proj-grpc', 'status': 'idle', 'host_connected': true, 'revision': 2}},
          }));
        }
      });
    }
    return conn;
  }
}

class _FakeHttpTransport implements HttpTransport {
  final List<String> calls = [];
  final List<Map<String, dynamic>> postedBodies = [];
  bool failListProjects = false;
  bool failOpenRuntimeOffline = false;
  int modelConflictCount = 0;
  int sessionRevision = 2;

  @override
  Future<HttpResponseData> send({
    required String method,
    required Uri uri,
    required Map<String, String> headers,
    String? body,
    Duration timeout = const Duration(seconds: 30),
  }) async {
    calls.add('$method ${uri.path}');
    Map<String, dynamic>? parsedBody;
    if (body != null && body.isNotEmpty) {
      parsedBody = jsonDecode(body) as Map<String, dynamic>;
      postedBodies.add(parsedBody);
    }

    if (uri.path == '/api/v1/identity') {
      return const HttpResponseData(statusCode: 200, body: '{"display_name":"Tester"}');
    }
    if (uri.path == '/api/v1/projects') {
      if (failListProjects) {
        return const HttpResponseData(
          statusCode: 500,
          body: '{"error":{"code":"internal","message":"projects down"}}',
        );
      }
      return HttpResponseData(
        statusCode: 200,
        body: jsonEncode({
          'items': [
            {
              'id': 'proj-grpc',
              'name': 'Remote gRPC Repo',
              'root': '/repo',
              'host_connected': true,
            },
          ],
        }),
      );
    }
    if (uri.path == '/api/v1/sessions' && method == 'GET') {
      return HttpResponseData(
        statusCode: 200,
        body: jsonEncode({
          'items': [
            {
              'id': 'sess-web-grpc',
              'title': 'Web Project Chat',
              'project_id': 'proj-grpc',
              'status': 'idle',
              'host_connected': true,
              'model': 'gpt-5',
              'model_selection': {'provider_id': 'openai', 'model': 'gpt-5', 'variant': 'high'},
              'revision': sessionRevision,
              'updated_at_ms': DateTime.now().millisecondsSinceEpoch,
            },
          ],
        }),
      );
    }
    if (uri.path == '/api/v1/sessions/sess-web-grpc/runtime' && method == 'PUT') {
      if (failOpenRuntimeOffline) {
        return const HttpResponseData(
          statusCode: 503,
          body: '{"error":{"code":"host_offline","message":"gRPC host is offline"}}',
        );
      }
      return const HttpResponseData(statusCode: 200, body: '{}');
    }
    if (uri.path == '/api/v1/models') {
      return HttpResponseData(
        statusCode: 200,
        body: jsonEncode({
          'items': [
            {
              'id': 'gpt-5',
              'name': 'GPT-5',
              'provider_id': 'openai',
              'variants': ['default', 'low', 'medium', 'high'],
            },
            {
              'id': 'claude-sonnet',
              'name': 'Claude Sonnet',
              'provider_id': 'anthropic',
              'variants': ['default'],
            },
          ],
          'default_model_selection': {'provider_id': 'openai', 'model': 'gpt-5'},
        }),
      );
    }
    if (uri.path == '/api/v1/sessions/sess-web-grpc/model' && method == 'PUT') {
      if (modelConflictCount > 0) {
        modelConflictCount--;
        sessionRevision = 5;
        return const HttpResponseData(
          statusCode: 409,
          body: '{"error":{"code":"revision_conflict","message":"Revision changed"}}',
        );
      }
      sessionRevision++;
      return HttpResponseData(
        statusCode: 200,
        body: jsonEncode({
          'session': {
            'id': 'sess-web-grpc',
            'title': 'Web Project Chat',
            'project_id': 'proj-grpc',
            'status': 'idle',
            'host_connected': true,
            'model': parsedBody?['model'],
            'model_selection': {
              'provider_id': parsedBody?['provider_id'],
              'model': parsedBody?['model'],
              if (parsedBody?['variant'] != null) 'variant': parsedBody?['variant'],
            },
            'revision': sessionRevision,
          },
        }),
      );
    }
    if (uri.path == '/api/v1/sessions/sess-web-grpc/display/observations/query') {
      return HttpResponseData(
        statusCode: 200,
        body: jsonEncode({
          'coverage': 'available',
          'high_water': 2,
          'records': [
            {
              'sequence': 1,
              'attempt_id': 'att-1',
              'event': {'phase': 'reasoning_delta', 'text': 'Checking files... ', 'epoch': 0, 'turn': 1},
            },
            {
              'sequence': 2,
              'attempt_id': 'att-1',
              'event': {'phase': 'reasoning_delta', 'text': 'Done.', 'epoch': 0, 'turn': 1},
            },
          ],
        }),
      );
    }
    if (uri.path == '/api/v1/sessions/sess-web-grpc/executions') {
      return HttpResponseData(
        statusCode: 200,
        body: jsonEncode({
          'items': [
            {
              'execution_id': 'exec-1',
              'tool': 'read_file',
              'status': 'succeeded',
              'elapsed_ms': 320,
              'arguments': {'path': 'pubspec.yaml'},
              'result': 'name: microcrab_mobile',
            },
          ],
          'witness': {'rows_revision': 'rev-1'},
        }),
      );
    }
    if (uri.path == '/api/v1/sessions/sess-web-grpc/audit/requests') {
      return HttpResponseData(
        statusCode: 200,
        body: jsonEncode({
          'status': 'available',
          'attempts': [
            {
              'request_hash': 'h1',
              'epoch': parsedBody?['epoch'] ?? 0,
              'turn': parsedBody?['turn'] ?? 1,
              'completion': 'succeeded',
              'response_status': 200,
              'first_token_ms': 420,
              'generation_ms': 1800,
              'usage': {'input_tokens': 1200, 'output_tokens': 350},
              'sent_request': {'model': 'gpt-5'},
            },
          ],
        }),
      );
    }
    if (uri.path.endsWith('/agents')) {
      return HttpResponseData(
        statusCode: 200,
        body: jsonEncode({
          'items': [
            {'component': 'comp-1', 'name': 'Default', 'modes': [{'name': 'build'}]},
          ],
        }),
      );
    }
    return const HttpResponseData(statusCode: 200, body: '{}');
  }

  @override
  void close() {}
}

void main() {
  group('1. Foldable & Tablet Responsive Split', () {
    test('Flat foldable (postureFlat) ignores vertical fold crease and caps sidebar <=32%', () {
      const flatFold = DisplayFeature(
        bounds: Rect.fromLTWH(410, 0, 0, 900),
        type: DisplayFeatureType.fold,
        state: DisplayFeatureState.postureFlat,
      );
      final metrics820 = ResponsiveMetrics.resolve(
        const MediaQueryData(size: Size(820, 900), displayFeatures: [flatFold]),
      );
      expect(metrics820.posture, LayoutPosture.mediumPinned);
      expect(metrics820.leftPaneWidth!, lessThanOrEqualTo(820 * 0.32));
      expect(metrics820.leftPaneWidth!, closeTo(246.0, 0.1));

      final metrics680 = ResponsiveMetrics.resolve(
        const MediaQueryData(
          size: Size(680, 840),
          displayFeatures: [
            DisplayFeature(
              bounds: Rect.fromLTWH(340, 0, 0, 840),
              type: DisplayFeatureType.fold,
              state: DisplayFeatureState.postureFlat,
            ),
          ],
        ),
      );
      expect(metrics680.posture, LayoutPosture.mediumOverlay);
      expect(metrics680.usesOverlayDrawer, isTrue);
    });

    test('Half-opened book posture aligns to physical hinge bounds', () {
      const halfOpenHinge = DisplayFeature(
        bounds: Rect.fromLTWH(400, 0, 20, 900),
        type: DisplayFeatureType.hinge,
        state: DisplayFeatureState.postureHalfOpened,
      );
      final metrics = ResponsiveMetrics.resolve(
        const MediaQueryData(size: Size(820, 900), displayFeatures: [halfOpenHinge]),
      );
      expect(metrics.posture, LayoutPosture.bookHinge);
      expect(metrics.leftPaneWidth, 400);
      expect(metrics.hingeWidth, 20);
      expect(metrics.rightPaneWidth(820), 400);
    });
  });

  group('2. Single-row collapsible Composer (⋮)', () {
    testWidgets('Starts collapsed, expands on ⋮ tap, auto-collapses on send', (tester) async {
      final textCtrl = TextEditingController();
      final focus = FocusNode();
      var expanded = false;
      var sentCount = 0;

      await tester.pumpWidget(
        MaterialApp(
          theme: McTheme.light(),
          home: StatefulBuilder(
            builder: (ctx, setState) => Scaffold(
              body: Align(
                alignment: Alignment.bottomCenter,
                child: ComposerCard(
                  textController: textCtrl,
                  focusNode: focus,
                  onChanged: (_) {},
                  onSend: () => sentCount++,
                  onStop: () {},
                  isRunning: false,
                  isSubmitting: false,
                  isReadOnly: false,
                  isConnected: true,
                  targetLabel: 'Chat only',
                  modelLabel: 'GPT-5 · High',
                  expanded: expanded,
                  onExpandedChanged: (v) => setState(() => expanded = v),
                ),
              ),
            ),
          ),
        ),
      );

      // Collapsed by default: pills hidden, expand button visible
      expect(find.byKey(const Key('composer-expand-btn')), findsOneWidget);
      expect(find.byKey(const Key('composer-target-pill')), findsNothing);
      expect(find.byKey(const Key('composer-model-pill')), findsNothing);
      expect(find.byKey(const Key('composer-agent-pill')), findsNothing);

      // Tap ⋮ -> expands 2 pills
      await tester.tap(find.byKey(const Key('composer-expand-btn')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('composer-target-pill')), findsOneWidget);
      expect(find.byKey(const Key('composer-model-pill')), findsOneWidget);

      // Enter text and send -> auto-collapses back to single row
      await tester.enterText(find.byKey(const Key('composer-field')), 'Hello');
      await tester.pump();
      await tester.tap(find.byKey(const Key('send-turn-button')));
      await tester.pumpAndSettle();
      expect(sentCount, 1);
      expect(expanded, isFalse);
      expect(find.byKey(const Key('composer-model-pill')), findsNothing);

      textCtrl.dispose();
      focus.dispose();
    });
  });

  group('3. Model & Variant Picker + 409 retry', () {
    test('updateSessionModel retries once automatically on 409 revision_conflict', () async {
      final http = _FakeHttpTransport()..modelConflictCount = 1;
      final ws = _FakeWsConnector();
      final store = MemoryCredentialStore();
      await store.saveProfiles([
        const ServerProfile(
          id: 's1',
          label: 'Local',
          serverUrl: 'http://127.0.0.1:4096',
          originHeader: 'http://127.0.0.1:4096',
        ),
      ]);
      await store.saveActiveServerId('s1');
      await store.saveSessionCookie('s1', 'tok');

      final ctrl = AppController(
        credentialStore: store,
        cookieExtractor: _FakeCookieExtractor(),
        httpTransportFactory: () => http,
        wsConnector: ws,
      );
      await ctrl.initialize();
      await ctrl.selectSession('sess-web-grpc');

      final err = await ctrl.updateSessionModel(
        const ModelSelection(providerId: 'openai', model: 'gpt-5', variant: 'medium'),
      );
      expect(err, isNull);
      expect(ctrl.selectedSession?.modelSelection?.variant, 'medium');
      expect(http.calls.where((c) => c == 'PUT /api/v1/sessions/sess-web-grpc/model').length, 2);
      ctrl.dispose();
    });

    testWidgets('ModelPickerSheet groups by provider and shows dynamic variants', (tester) async {
      final http = _FakeHttpTransport();
      final ws = _FakeWsConnector();
      final store = MemoryCredentialStore();
      await store.saveProfiles([
        const ServerProfile(
          id: 's1',
          label: 'Local',
          serverUrl: 'http://127.0.0.1:4096',
          originHeader: 'http://127.0.0.1:4096',
        ),
      ]);
      await store.saveActiveServerId('s1');
      await store.saveSessionCookie('s1', 'tok');

      final ctrl = AppController(
        credentialStore: store,
        cookieExtractor: _FakeCookieExtractor(),
        httpTransportFactory: () => http,
        wsConnector: ws,
      );
      await ctrl.initialize();

      await tester.pumpWidget(
        MaterialApp(
          theme: McTheme.light(),
          home: Scaffold(body: ModelPickerSheet(controller: ctrl)),
        ),
      );
      await tester.pumpAndSettle();

      expect(find.text('OPENAI'), findsOneWidget);
      expect(find.text('ANTHROPIC'), findsOneWidget);
      expect(find.text('GPT-5'), findsOneWidget);
      expect(find.text('Claude Sonnet'), findsOneWidget);
      expect(find.byKey(const Key('model-variant-high')), findsOneWidget);
      ctrl.dispose();
    });
  });

  group('4. True Token-by-Token Streaming & display.ack', () {
    test('Reducer accumulates model_observation deltas and clears on authoritative blocks.upsert', () {
      const reducer = SessionStateReducer();
      var state = const SessionTranscriptState(sessionId: 's1');

      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'model_observation',
        'data': {
          'phase': 'reasoning_delta',
          'attempt_id': 'att-1',
          'text': 'Thinking step 1. ',
        },
      });
      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'model_observation',
        'data': {
          'phase': 'text_delta',
          'attempt_id': 'att-1',
          'text': 'Hello ',
        },
      });
      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'model_observation',
        'data': {
          'phase': 'text_delta',
          'attempt_id': 'att-1',
          'text': 'world!',
        },
      });

      expect(state.streamingPreview.reasoning, 'Thinking step 1. ');
      expect(state.streamingPreview.text, 'Hello world!');

      // Authoritative assistant message arrives -> clears streamingPreview (no duplicate)
      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'blocks.upsert',
        'data': {
          'messages': [
            {
              'id': 'm-a1',
              'role': 'assistant',
              'parts': [
                {'type': 'text', 'text': 'Hello world!'},
              ],
            },
          ],
        },
      });
      expect(state.streamingPreview.isEmpty, isTrue);
      expect(state.messages, hasLength(1));
      expect(state.messages.single.renderedText, 'Hello world!');
    });

    test('SessionWsClient sends display.ack for preview_progress frames', () async {
      final wsConn = _FakeWsConnection();
      final connector = _SingleWsConnector(wsConn);
      final client = SessionWsClient(
        profile: const ServerProfile(
          id: 's1',
          label: 'Local',
          serverUrl: 'http://127.0.0.1:4096',
          originHeader: 'http://127.0.0.1:4096',
        ),
        sessionId: 'sess-1',
        clientId: 'cli-1',
        connector: connector,
      );
      await client.connect();

      wsConn.incomingCtrl.add(jsonEncode({
        'v': 1,
        'type': 'event',
        'event': 'model_observation',
        'data': {'phase': 'text_delta', 'text': 'tok', 'preview_progress': 3},
      }));
      await Future<void>.delayed(const Duration(milliseconds: 10));

      expect(
        wsConn.sentFrames.any(
          (f) => f['method'] == 'display.ack' && (f['params'] as Map)['applied'] == 3,
        ),
        isTrue,
      );
      await client.dispose();
    });

    testWidgets('AssistantStatusLine uses breathing text without CircularProgressIndicator', (tester) async {
      await tester.pumpWidget(
        MaterialApp(
          theme: McTheme.light(),
          home: const Scaffold(body: AssistantStatusLine()),
        ),
      );
      expect(find.text('Thinking…'), findsOneWidget);
      expect(find.byType(CircularProgressIndicator), findsNothing);
    });
  });

  group('5. Trace Inspector & VIS-2 Inverted Toast', () {
    testWidgets('TraceInspectorView renders Thinking, Tool executions & Model requests', (tester) async {
      final http = _FakeHttpTransport();
      final ws = _FakeWsConnector();
      final store = MemoryCredentialStore();
      await store.saveProfiles([
        const ServerProfile(
          id: 's1',
          label: 'Local',
          serverUrl: 'http://127.0.0.1:4096',
          originHeader: 'http://127.0.0.1:4096',
        ),
      ]);
      await store.saveActiveServerId('s1');
      await store.saveSessionCookie('s1', 'tok');

      final ctrl = AppController(
        credentialStore: store,
        cookieExtractor: _FakeCookieExtractor(),
        httpTransportFactory: () => http,
        wsConnector: ws,
      );
      await ctrl.initialize();
      await ctrl.selectSession('sess-web-grpc');

      await tester.pumpWidget(
        MaterialApp(
          theme: McTheme.light(),
          home: Scaffold(
            body: TraceInspectorView(
              controller: ctrl,
              sessionId: 'sess-web-grpc',
              initialTurn: const TraceTurnKey(epoch: 0, turn: 1),
              onClose: () {},
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();

      expect(find.textContaining('Checking files... Done.'), findsOneWidget);
      expect(find.textContaining('read_file', findRichText: true), findsOneWidget);
      expect(find.textContaining('in 1200 / out 350', findRichText: true), findsOneWidget);
      expect(http.calls, contains('POST /api/v1/sessions/sess-web-grpc/audit/requests'));
      ctrl.dispose();
    });

    testWidgets('VIS-2 Toast uses high-contrast inverted colors above live composer height', (tester) async {
      McFloatingOverlayRegistry.composerHeight.value = 68.0;
      addTearDown(() => McFloatingOverlayRegistry.composerHeight.value = 0);

      await tester.pumpWidget(
        MaterialApp(
          theme: McTheme.light(),
          home: Builder(
            builder: (ctx) => Scaffold(
              body: ElevatedButton(
                onPressed: () => showMcToast(ctx, 'Press back again to exit'),
                child: const Text('Show'),
              ),
            ),
          ),
        ),
      );
      await tester.tap(find.text('Show'));
      await tester.pumpAndSettle();

      final snack = tester.widget<SnackBar>(find.byKey(const Key('mc-floating-toast')));
      expect(snack.backgroundColor, const Color(0xFF242424));
      expect((snack.margin as EdgeInsets).bottom, closeTo(80.0, 0.1));
    });
  });

  group('6. Web-created Project + gRPC Host Sessions & Global WS Reconnect', () {
    testWidgets('Displays project session with project label, calls PUT /runtime, and sends turn.submit', (tester) async {
      tester.view.physicalSize = const Size(1100, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      final http = _FakeHttpTransport();
      final ws = _FakeWsConnector();
      final store = MemoryCredentialStore();
      await store.saveProfiles([
        const ServerProfile(
          id: 's1',
          label: 'Local',
          serverUrl: 'http://127.0.0.1:4096',
          originHeader: 'http://127.0.0.1:4096',
        ),
      ]);
      await store.saveActiveServerId('s1');
      await store.saveSessionCookie('s1', 'tok');

      final ctrl = AppController(
        credentialStore: store,
        cookieExtractor: _FakeCookieExtractor(),
        httpTransportFactory: () => http,
        wsConnector: ws,
      );
      await ctrl.initialize();

      await tester.pumpWidget(MicrocrabApp(controller: ctrl));
      await tester.pumpAndSettle();

      // Session list renders Web-created project session with project label
      expect(find.text('Web Project Chat'), findsOneWidget);
      expect(find.text('Remote gRPC Repo'), findsOneWidget);

      // Tap project session -> calls PUT /api/v1/sessions/sess-web-grpc/runtime
      await tester.tap(find.byKey(const ValueKey('session-tile-sess-web-grpc')));
      await tester.pumpAndSettle();
      expect(http.calls, contains('PUT /api/v1/sessions/sess-web-grpc/runtime'));

      // Send a message into the gRPC Host project session
      await tester.enterText(find.byKey(const Key('composer-field')), 'Hi gRPC Host');
      await tester.pump();
      await tester.tap(find.byKey(const Key('send-turn-button')));
      await tester.pumpAndSettle();

      expect(
        ws.sessionConns.last.sentFrames.any((f) => f['method'] == 'turn.submit'),
        isTrue,
      );
      ctrl.dispose();
    });

    test('Offline gRPC host still attaches WS for history and surfaces L3 notice', () async {
      final http = _FakeHttpTransport()..failOpenRuntimeOffline = true;
      final ws = _FakeWsConnector();
      final store = MemoryCredentialStore();
      await store.saveProfiles([
        const ServerProfile(
          id: 's1',
          label: 'Local',
          serverUrl: 'http://127.0.0.1:4096',
          originHeader: 'http://127.0.0.1:4096',
        ),
      ]);
      await store.saveActiveServerId('s1');
      await store.saveSessionCookie('s1', 'tok');

      final ctrl = AppController(
        credentialStore: store,
        cookieExtractor: _FakeCookieExtractor(),
        httpTransportFactory: () => http,
        wsConnector: ws,
      );
      await ctrl.initialize();
      await ctrl.selectSession('sess-web-grpc');

      expect(http.calls, contains('PUT /api/v1/sessions/sess-web-grpc/runtime'));
      expect(ws.sessionConns, isNotEmpty);
      expect(ctrl.isSessionSocketConnected, isTrue);
      ctrl.dispose();
    });

    test('refreshWorkspace preserves sessions when listProjects fails & GlobalWsClient fires onDisconnected', () async {
      final http = _FakeHttpTransport()..failListProjects = true;
      final ws = _FakeWsConnector();
      final store = MemoryCredentialStore();
      await store.saveProfiles([
        const ServerProfile(
          id: 's1',
          label: 'Local',
          serverUrl: 'http://127.0.0.1:4096',
          originHeader: 'http://127.0.0.1:4096',
        ),
      ]);
      await store.saveActiveServerId('s1');
      await store.saveSessionCookie('s1', 'tok');

      final ctrl = AppController(
        credentialStore: store,
        cookieExtractor: _FakeCookieExtractor(),
        httpTransportFactory: () => http,
        wsConnector: ws,
      );
      await ctrl.initialize();
      expect(ctrl.sessions, hasLength(1));
      expect(ctrl.sessions.single.hostConnected, isTrue);

      // Verify GlobalWsClient fires onDisconnected when connection drops
      var dropped = false;
      final conn = _FakeWsConnection();
      final gws = GlobalWsClient(
        profile: const ServerProfile(
          id: 's1',
          label: 'Local',
          serverUrl: 'http://127.0.0.1:4096',
          originHeader: 'http://127.0.0.1:4096',
        ),
        connector: _SingleWsConnector(conn),
        onDisconnected: () => dropped = true,
      );
      await gws.connect();
      conn.drop();
      await Future<void>.delayed(const Duration(milliseconds: 10));
      expect(dropped, isTrue);
      await gws.dispose();
      ctrl.dispose();
    });
  });
}

class _SingleWsConnector implements WsConnector {
  _SingleWsConnector(this.conn);
  final WsConnection conn;

  @override
  Future<WsConnection> connect(Uri uri, {required Map<String, String> headers}) async => conn;
}
