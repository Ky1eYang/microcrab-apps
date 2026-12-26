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
import 'package:microcrab_mobile/connected/ws_transport.dart';
import 'package:microcrab_mobile/main.dart';

class _TestHttpTransport implements HttpTransport {
  _TestHttpTransport(this.handler);
  final Future<HttpResponseData> Function(String method, Uri uri, Map<String, String> headers) handler;

  @override
  Future<HttpResponseData> send({
    required String method,
    required Uri uri,
    required Map<String, String> headers,
    String? body,
    Duration timeout = const Duration(seconds: 30),
  }) =>
      handler(method, uri, headers);

  @override
  void close() {}
}

class _TestWsConnection implements WsConnection {
  final StreamController<String> _incoming = StreamController<String>.broadcast();
  final List<Map<String, dynamic>> sentFrames = [];
  bool _closed = false;

  void emit(Map<String, dynamic> frame) {
    if (!_closed) _incoming.add(jsonEncode(frame));
  }

  @override
  Stream<String> get incoming => _incoming.stream;

  @override
  void sendText(String data) {
    final frame = jsonDecode(data) as Map<String, dynamic>;
    sentFrames.add(frame);
    if (frame['type'] == 'command' && frame['request_id'] != null) {
      scheduleMicrotask(() => emit({
            'type': 'result',
            'v': 1,
            'request_id': frame['request_id'],
            'ok': true,
            'data': <String, dynamic>{},
          }));
    }
  }

  @override
  Future<void> close([int? code, String? reason]) async {
    _closed = true;
    await _incoming.close();
  }
}

class _TestWsConnector implements WsConnector {
  final Map<String, _TestWsConnection> byPath = {};

  @override
  Future<WsConnection> connect(Uri uri, {required Map<String, String> headers}) async {
    final conn = _TestWsConnection();
    byPath[uri.path] = conn;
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
    return conn;
  }
}

class _NoopCookieExtractor implements CookieExtractor {
  @override
  Future<void> clearCookies(Uri serverUri) async {}

  @override
  Future<String?> readSessionCookie(Uri serverUri) async => null;
}

void main() {
  const profile = ServerProfile(
    id: 'srv-1',
    label: 'Office Server',
    serverUrl: 'https://crab.example.com',
    originHeader: 'https://crab.example.com',
  );

  testWidgets('Server login screen shows 403 origin_not_allowed guidance distinct from 401',
      (tester) async {
    final store = MemoryCredentialStore();
    await store.saveProfiles([profile]);
    await store.saveActiveServerId(profile.id);
    await store.saveSessionCookie(profile.id, 'tok-1');

    final controller = AppController(
      credentialStore: store,
      cookieExtractor: _NoopCookieExtractor(),
      httpTransportFactory: () => _TestHttpTransport((method, uri, headers) async {
        return const HttpResponseData(
          statusCode: 403,
          body: '{"error":{"code":"origin_not_allowed","message":"Origin rejected"}}',
        );
      }),
      wsConnector: _TestWsConnector(),
    );

    await controller.initialize();
    await tester.pumpWidget(MicrocrabApp(controller: controller));
    await tester.pumpAndSettle();

    final banner = find.byKey(const ValueKey('origin-error-banner'));
    expect(banner, findsOneWidget);
    expect(find.textContaining('Origin Not Allowed (403)'), findsOneWidget);
    expect(
      find.descendant(of: banner, matching: find.textContaining('auth.allowed_origins')),
      findsOneWidget,
    );
    controller.dispose();
  });

  testWidgets('Responsive layout switches between compact phone, tablet split pane, and foldable hinge',
      (tester) async {
    final store = MemoryCredentialStore();
    await store.saveProfiles([profile]);
    await store.saveActiveServerId(profile.id);
    await store.saveSessionCookie(profile.id, 'tok-2');

    final ws = _TestWsConnector();
    final controller = AppController(
      credentialStore: store,
      cookieExtractor: _NoopCookieExtractor(),
      httpTransportFactory: () => _TestHttpTransport((method, uri, headers) async {
        if (uri.path == '/api/v1/identity') {
          return const HttpResponseData(statusCode: 200, body: '{"id":"u1","user_id":"u1","name":"Kyle"}');
        }
        if (uri.path == '/api/v1/projects') {
          return const HttpResponseData(statusCode: 200, body: '[]');
        }
        if (uri.path == '/api/v1/sessions') {
          return const HttpResponseData(
            statusCode: 200,
            body: '[{"id":"s1","title":"Alpha","project_id":null,"status":"idle","updated_at_ms":100}]',
          );
        }
        return const HttpResponseData(statusCode: 200, body: '{}');
      }),
      wsConnector: ws,
    );

    await controller.initialize();

    // 1. Compact phone (400x800)
    tester.view.physicalSize = const Size(400, 800);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);

    await tester.pumpWidget(MicrocrabApp(controller: controller));
    await tester.pumpAndSettle();
    expect(find.byKey(const Key('compact-chat-pane')), findsOneWidget);
    expect(find.byKey(const Key('split-workspace-shell')), findsNothing);

    // 2. Wide tablet (1024x768)
    tester.view.physicalSize = const Size(1024, 768);
    await tester.pumpAndSettle();
    expect(find.byKey(const Key('split-workspace-shell')), findsOneWidget);

    // 3. Foldable book posture with vertical hinge
    await tester.pumpWidget(
      MediaQuery(
        data: const MediaQueryData(
          size: Size(840, 720),
          displayFeatures: [
            DisplayFeature(
              bounds: Rect.fromLTWH(410, 0, 20, 720),
              type: DisplayFeatureType.hinge,
              state: DisplayFeatureState.postureHalfOpened,
            ),
          ],
        ),
        child: MicrocrabApp(controller: controller),
      ),
    );
    await tester.pumpAndSettle();
    expect(find.byKey(const Key('split-workspace-shell')), findsOneWidget);
    controller.dispose();
  });

  testWidgets('Chat view renders streaming blocks, approval/round-limit/question cards, search, pins & drafts',
      (tester) async {
    tester.view.physicalSize = const Size(1100, 850);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);

    final store = MemoryCredentialStore();
    await store.saveProfiles([profile]);
    await store.saveActiveServerId(profile.id);
    await store.saveSessionCookie(profile.id, 'tok-3');

    final ws = _TestWsConnector();
    final controller = AppController(
      credentialStore: store,
      cookieExtractor: _NoopCookieExtractor(),
      httpTransportFactory: () => _TestHttpTransport((method, uri, headers) async {
        if (uri.path == '/api/v1/identity') {
          return const HttpResponseData(statusCode: 200, body: '{"id":"u1","user_id":"u1","name":"Kyle"}');
        }
        if (uri.path == '/api/v1/projects') {
          return const HttpResponseData(statusCode: 200, body: '[]');
        }
        if (uri.path == '/api/v1/sessions') {
          return const HttpResponseData(
            statusCode: 200,
            body: '['
                '{"id":"s1","title":"Deploy API","project_id":null,"status":"idle","updated_at_ms":200},'
                '{"id":"s2","title":"Fix Bug","project_id":null,"status":"idle","updated_at_ms":300}'
                ']',
          );
        }
        return const HttpResponseData(statusCode: 200, body: '{}');
      }),
      wsConnector: ws,
    );

    await controller.initialize();
    await tester.pumpWidget(MicrocrabApp(controller: controller));
    await tester.pumpAndSettle();

    // Pin s1 via long-press menu
    await tester.longPress(find.byKey(const ValueKey('session-tile-s1')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey('pin-session-s1')));
    await tester.pumpAndSettle();
    expect(controller.pinnedSessionIds.contains('s1'), isTrue);

    // Search filters to Deploy API
    await tester.tap(find.byKey(const Key('session-search-toggle')));
    await tester.pumpAndSettle();
    await tester.enterText(find.byKey(const Key('session-search-field')), 'Deploy');
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('session-tile-s1')), findsOneWidget);
    expect(find.byKey(const ValueKey('session-tile-s2')), findsNothing);
    await tester.enterText(find.byKey(const Key('session-search-field')), '');
    await tester.pumpAndSettle();

    // Select s1 and write a draft, switch to s2, switch back to s1 -> draft preserved
    await tester.tap(find.byKey(const ValueKey('session-tile-s1')));
    await tester.pumpAndSettle();
    await tester.enterText(find.byKey(const Key('composer-field')), 'Draft for s1');
    await tester.pumpAndSettle();

    await tester.tap(find.byKey(const ValueKey('session-tile-s2')));
    await tester.pumpAndSettle();
    expect(find.text('Draft for s1'), findsNothing);

    await tester.tap(find.byKey(const ValueKey('session-tile-s1')));
    await tester.pumpAndSettle();
    expect(find.text('Draft for s1'), findsOneWidget);

    // Stream blocks + interactive cards on s1 WebSocket
    final sessionConn = ws.byPath['/api/v1/sessions/s1/ws']!;
    sessionConn.emit({
      'type': 'subscribed',
      'session_id': 's1',
      'resume': {'mode': 'fresh'},
      'pending': {
        'permissions': {
          'requests': [
            {'request_id': 'perm-9', 'tool': 'git_push', 'summary': 'Push branch'},
          ],
        },
        'round_limits': {
          'requests': [
            {'request_id': 'rl-9', 'rounds_completed': 8, 'max_rounds': 8},
          ],
        },
      },
    });
    sessionConn.emit({
      'type': 'event',
      'event': 'blocks.upsert',
      'data': {
        'messages': [
          {'id': 'm1', 'role': 'assistant', 'text': 'Ready to deploy **v0.6.19**.', 'position': 0},
        ],
      },
    });
    sessionConn.emit({
      'type': 'event',
      'event': 'client_tool.requested',
      'data': {
        'call': {
          'invocation_id': 'inv-q1',
          'tool': 'ask_user_question',
          'status': 'requested',
          'arguments': {
            'questions': [
              {
                'id': 'q1',
                'question': 'Target environment?',
                'options': [
                  {'id': 'staging', 'label': 'Staging', 'recommended': true},
                ],
              },
            ],
          },
        },
      },
    });
    await tester.pumpAndSettle();

    expect(find.byKey(const ValueKey('permission-card-perm-9')), findsOneWidget);
    expect(find.byKey(const ValueKey('round-limit-card-rl-9')), findsOneWidget);
    expect(find.byKey(const ValueKey('client-tool-card-inv-q1')), findsOneWidget);

    // Approve permission -> sends permission.reply
    await tester.tap(find.text('Allow'));
    await tester.pump();
    expect(
      sessionConn.sentFrames.any(
        (f) => f['method'] == 'permission.reply' && f['params']['decision'] == 'allow',
      ),
      isTrue,
    );

    // Continue round limit -> sends round_limit.reply
    await tester.tap(find.text('Continue'));
    await tester.pump();
    expect(
      sessionConn.sentFrames.any(
        (f) => f['method'] == 'round_limit.reply' && f['params']['decision'] == 'continue',
      ),
      isTrue,
    );

    // Inline AskUserQuestion card -> select option & submit -> sends client_tools.result
    final stagingFinder = find.textContaining('Staging').first;
    await tester.ensureVisible(stagingFinder);
    await tester.tap(stagingFinder);
    await tester.pump();
    final submitFinder = find.text('Submit');
    await tester.ensureVisible(submitFinder);
    await tester.tap(submitFinder);
    await tester.pumpAndSettle();
    expect(
      sessionConn.sentFrames.any(
        (f) => f['method'] == 'client_tools.result' && f['params']['invocation_id'] == 'inv-q1',
      ),
      isTrue,
    );
  });
}
