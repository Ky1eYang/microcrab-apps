import 'dart:async';
import 'dart:convert';

import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:microcrab_mobile/auth/cookie_extractor.dart';
import 'package:microcrab_mobile/auth/credential_store.dart';
import 'package:microcrab_mobile/auth/server_profile.dart';
import 'package:microcrab_mobile/connected/api_client.dart';
import 'package:microcrab_mobile/connected/app_controller.dart';
import 'package:microcrab_mobile/connected/global_ws_client.dart';
import 'package:microcrab_mobile/connected/session_ws_client.dart';
import 'package:microcrab_mobile/connected/ws_transport.dart';
import 'package:microcrab_mobile/main.dart';

class _Req {
  _Req(this.method, this.uri, this.headers);
  final String method;
  final Uri uri;
  final Map<String, String> headers;
}

class _Http implements HttpTransport {
  _Http(this.handler);
  final Future<HttpResponseData> Function(_Req req) handler;
  final List<_Req> requests = [];

  @override
  Future<HttpResponseData> send({
    required String method,
    required Uri uri,
    required Map<String, String> headers,
    String? body,
    Duration timeout = const Duration(seconds: 30),
  }) async {
    final req = _Req(method, uri, Map.of(headers));
    requests.add(req);
    return handler(req);
  }

  @override
  void close() {}
}

class _WsConn implements WsConnection {
  final StreamController<String> _incoming = StreamController<String>.broadcast();

  @override
  Stream<String> get incoming => _incoming.stream;

  @override
  void sendText(String data) {
    final frame = jsonDecode(data) as Map<String, dynamic>;
    if (frame['type'] == 'command' && frame['request_id'] != null) {
      scheduleMicrotask(() {
        if (!_incoming.isClosed) {
          _incoming.add(jsonEncode({
            'type': 'result',
            'v': 1,
            'request_id': frame['request_id'],
            'ok': true,
            'data': <String, dynamic>{},
          }));
        }
      });
    }
  }

  @override
  Future<void> close([int? code, String? reason]) async {
    await _incoming.close();
  }
}

class _Ws implements WsConnector {
  final List<Uri> uris = [];
  final List<Map<String, String>> headers = [];

  @override
  Future<WsConnection> connect(Uri uri, {required Map<String, String> headers}) async {
    uris.add(uri);
    this.headers.add(Map.of(headers));
    return _WsConn();
  }
}

class _NoCookies implements CookieExtractor {
  @override
  Future<void> clearCookies(Uri serverUri) async {}

  @override
  Future<String?> readSessionCookie(Uri serverUri) async => null;
}

const _identityOk = HttpResponseData(
  statusCode: 200,
  body: '{"id":"local","user_id":"local","name":"Local"}',
);
const _unauth = HttpResponseData(
  statusCode: 401,
  body: '{"error":{"code":"unauthenticated","message":"login required"}}',
);

HttpResponseData _lanNoAuthHandler(_Req req) {
  if (req.uri.path == '/api/v1/identity') {
    return req.headers.containsKey('Cookie') ? _unauth : _identityOk;
  }
  if (req.uri.path == '/api/v1/projects' || req.uri.path == '/api/v1/sessions') {
    return const HttpResponseData(statusCode: 200, body: '[]');
  }
  return const HttpResponseData(statusCode: 404, body: '{}');
}

HttpResponseData _authRequiredHandler(_Req req) {
  if (req.uri.path == '/api/v1/identity' ||
      req.uri.path == '/api/v1/projects' ||
      req.uri.path == '/api/v1/sessions') {
    if (!req.headers.containsKey('Cookie')) return _unauth;
    return req.uri.path == '/api/v1/identity' ? _identityOk : const HttpResponseData(statusCode: 200, body: '[]');
  }
  return const HttpResponseData(statusCode: 404, body: '{}');
}

void main() {
  group('normalizeServerUrl smart scheme default', () {
    test('LAN / loopback / Tailscale hosts without scheme default to http://', () {
      expect(ServerProfile.normalizeServerUrl('192.168.1.50:4096'), 'http://192.168.1.50:4096');
      expect(ServerProfile.normalizeServerUrl('localhost:4096'), 'http://localhost:4096');
      expect(ServerProfile.normalizeServerUrl('127.0.0.1:4096'), 'http://127.0.0.1:4096');
      expect(ServerProfile.normalizeServerUrl('10.0.0.8:4096'), 'http://10.0.0.8:4096');
      expect(ServerProfile.normalizeServerUrl('172.16.3.4:4096'), 'http://172.16.3.4:4096');
      expect(ServerProfile.normalizeServerUrl('172.31.255.1'), 'http://172.31.255.1');
      expect(ServerProfile.normalizeServerUrl('100.90.197.22:4096'), 'http://100.90.197.22:4096');
      expect(ServerProfile.normalizeServerUrl('microcrab.local:4096'), 'http://microcrab.local:4096');
      expect(ServerProfile.normalizeServerUrl('[::1]:4096'), 'http://[::1]:4096');
      expect(ServerProfile.normalizeServerUrl('8.8.8.8:4096'), 'http://8.8.8.8:4096');
      expect(ServerProfile.normalizeServerUrl('  192.168.1.50:4096/  '), 'http://192.168.1.50:4096');
    });

    test('public domains without scheme default to https://', () {
      expect(ServerProfile.normalizeServerUrl('crab.example.com'), 'https://crab.example.com');
      expect(ServerProfile.normalizeServerUrl('crab.example.com:8443/'), 'https://crab.example.com:8443');
    });

    test('explicit scheme is preserved (case-insensitive)', () {
      expect(ServerProfile.normalizeServerUrl('https://192.168.1.50:4096'), 'https://192.168.1.50:4096');
      expect(ServerProfile.normalizeServerUrl('http://crab.example.com'), 'http://crab.example.com');
      expect(ServerProfile.normalizeServerUrl('HTTP://192.168.1.50:4096'), 'http://192.168.1.50:4096');
      expect(ServerProfile.normalizeServerUrl('HTTPS://crab.example.com'), 'https://crab.example.com');
    });

    test('derived default Origin follows the normalized scheme', () {
      expect(ServerProfile.deriveDefaultOrigin('192.168.1.50:4096'), 'http://192.168.1.50:4096');
      expect(ServerProfile.deriveDefaultOrigin('localhost:4096'), 'http://localhost:4096');
      expect(ServerProfile.deriveDefaultOrigin('crab.example.com'), 'https://crab.example.com');
      expect(ServerProfile.normalizeOrigin('192.168.1.50:4096'), 'http://192.168.1.50:4096');
      expect(ServerProfile.normalizeOrigin('https://192.168.1.50:4096/'), 'https://192.168.1.50:4096');

      final profile = ServerProfile.fromJson({
        'id': 'lan',
        'label': '',
        'serverUrl': '192.168.1.50:4096',
        'originHeader': '',
      });
      expect(profile.serverUrl, 'http://192.168.1.50:4096');
      expect(profile.originHeader, 'http://192.168.1.50:4096');
      expect(profile.endpointUri('/api/v1/identity').toString(), 'http://192.168.1.50:4096/api/v1/identity');
      expect(profile.webSocketUri('/api/v1/ws').scheme, 'ws');
    });
  });

  group('No-auth direct connection', () {
    const lan = ServerProfile(
      id: 'lan-1',
      label: 'LAN',
      serverUrl: 'http://192.168.1.50:4096',
      originHeader: 'http://192.168.1.50:4096',
    );

    test('probe 200 without Cookie enters authenticated stage; HTTP & WS omit Cookie but keep Origin',
        () async {
      final http = _Http((req) async => _lanNoAuthHandler(req));
      final ws = _Ws();
      final store = MemoryCredentialStore();
      final controller = AppController(
        credentialStore: store,
        cookieExtractor: _NoCookies(),
        httpTransportFactory: () => http,
        wsConnector: ws,
      );

      final result = await controller.tryDirectConnectWithoutCookie(lan);
      expect(result, NoAuthProbeResult.connected);
      expect(controller.authStage, AppAuthStage.authenticated);
      expect(controller.identity?.displayName, 'Local');
      expect(await store.loadSessionCookie(lan.id), isNull);

      final identityReq = http.requests.firstWhere((r) => r.uri.path == '/api/v1/identity');
      expect(identityReq.uri.scheme, 'http');
      expect(identityReq.headers.containsKey('Cookie'), isFalse);
      expect(identityReq.headers['Origin'], 'http://192.168.1.50:4096');

      for (final r in http.requests) {
        expect(r.headers.containsKey('Cookie'), isFalse, reason: '${r.method} ${r.uri}');
        expect(r.headers['Origin'], 'http://192.168.1.50:4096');
      }
      expect(ws.headers, isNotEmpty);
      for (final h in ws.headers) {
        expect(h.containsKey('Cookie'), isFalse);
        expect(h['Origin'], 'http://192.168.1.50:4096');
      }

      // Session WS also omits Cookie in no-auth mode.
      await controller.selectSession('s-none');
      final sessionIdx = ws.uris.indexWhere((u) => u.path.contains('/sessions/'));
      expect(sessionIdx, isNonNegative);
      expect(ws.headers[sessionIdx].containsKey('Cookie'), isFalse);
      expect(ws.headers[sessionIdx]['Origin'], 'http://192.168.1.50:4096');

      // Logout / disconnect in no-auth mode must not crash and returns to signedOut.
      await controller.logout();
      expect(controller.authStage, AppAuthStage.signedOut);
      expect(http.requests.any((r) => r.uri.path == '/api/auth/logout'), isFalse);
      controller.dispose();
    });

    test('restart without saved cookie probes no-auth server and auto-reconnects', () async {
      final http = _Http((req) async => _lanNoAuthHandler(req));
      final store = MemoryCredentialStore();
      await store.saveProfiles([lan]);
      await store.saveActiveServerId(lan.id);

      final controller = AppController(
        credentialStore: store,
        cookieExtractor: _NoCookies(),
        httpTransportFactory: () => http,
        wsConnector: _Ws(),
      );
      await controller.initialize();
      expect(controller.authStage, AppAuthStage.authenticated);
      expect(http.requests.first.headers.containsKey('Cookie'), isFalse);
      controller.dispose();
    });

    test('probe 401 does not authenticate and reports loginRequired (WebView fallback)', () async {
      final http = _Http((req) async => _authRequiredHandler(req));
      final store = MemoryCredentialStore();
      await store.saveProfiles([lan]);
      await store.saveActiveServerId(lan.id);
      final controller = AppController(
        credentialStore: store,
        cookieExtractor: _NoCookies(),
        httpTransportFactory: () => http,
        wsConnector: _Ws(),
      );
      await controller.initialize();
      expect(controller.authStage, AppAuthStage.signedOut);
      expect(controller.authErrorMessage, isNull);

      final result = await controller.tryDirectConnectWithoutCookie(lan);
      expect(result, NoAuthProbeResult.loginRequired);
      expect(controller.authStage, AppAuthStage.signedOut);
      controller.dispose();
    });

    test('probe 403 origin_not_allowed and network errors report failed with diagnostics', () async {
      final store = MemoryCredentialStore();
      final forbidden = AppController(
        credentialStore: store,
        cookieExtractor: _NoCookies(),
        httpTransportFactory: () => _Http((req) async => const HttpResponseData(
              statusCode: 403,
              body: '{"error":{"code":"origin_not_allowed","message":"Origin rejected"}}',
            )),
        wsConnector: _Ws(),
      );
      expect(await forbidden.tryDirectConnectWithoutCookie(lan), NoAuthProbeResult.failed);
      expect(forbidden.authStage, isNot(AppAuthStage.authenticated));
      expect(forbidden.authErrorKind, AuthFailureKind.originNotAllowed);
      forbidden.dispose();

      final offline = AppController(
        credentialStore: MemoryCredentialStore(),
        cookieExtractor: _NoCookies(),
        httpTransportFactory: () => _Http((req) async => throw Exception('Connection refused')),
        wsConnector: _Ws(),
      );
      expect(await offline.tryDirectConnectWithoutCookie(lan), NoAuthProbeResult.failed);
      expect(offline.authErrorKind, AuthFailureKind.network);
      expect(offline.authErrorMessage, contains('Cannot reach http://192.168.1.50:4096'));
      offline.dispose();
    });

    test('WS clients omit Cookie header when sessionCookie is null or empty', () async {
      final ws = _Ws();
      final g = GlobalWsClient(profile: lan, sessionCookie: null, connector: ws);
      await g.connect();
      final s = SessionWsClient(
        profile: lan,
        sessionCookie: '',
        sessionId: 's1',
        clientId: 'c1',
        connector: ws,
      );
      await s.connect();
      final withCookie = GlobalWsClient(profile: lan, sessionCookie: 'tok', connector: ws);
      await withCookie.connect();
      expect(ws.headers[0].containsKey('Cookie'), isFalse);
      expect(ws.headers[0]['Origin'], 'http://192.168.1.50:4096');
      expect(ws.headers[1].containsKey('Cookie'), isFalse);
      expect(ws.headers[2]['Cookie'], 'microcrab_session=tok');
      await g.dispose();
      await s.dispose();
      await withCookie.dispose();
    });

    testWidgets('login screen: LAN URL without scheme connects directly to no-auth server',
        (tester) async {
      final http = _Http((req) async => _lanNoAuthHandler(req));
      final controller = AppController(
        credentialStore: MemoryCredentialStore(),
        cookieExtractor: _NoCookies(),
        httpTransportFactory: () => http,
        wsConnector: _Ws(),
      );
      await controller.initialize();
      var launcherCalls = 0;
      await tester.pumpWidget(MicrocrabApp(
        controller: controller,
        loginLauncher: (context, profile) async {
          launcherCalls += 1;
          return null;
        },
      ));
      await tester.pumpAndSettle();

      expect(find.text('Connect / Sign in'), findsOneWidget);
      await tester.enterText(find.byKey(const Key('server-url-field')), '192.168.1.50:4096');
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('sign-in-button')));
      await tester.pumpAndSettle();

      expect(launcherCalls, 0);
      expect(controller.authStage, AppAuthStage.authenticated);
      expect(controller.activeProfile?.serverUrl, 'http://192.168.1.50:4096');
      expect(controller.activeProfile?.normalizedOrigin, 'http://192.168.1.50:4096');
      expect(http.requests.every((r) => r.uri.scheme == 'http'), isTrue);
      expect(http.requests.every((r) => !r.headers.containsKey('Cookie')), isTrue);
      controller.dispose();
    });

    testWidgets('login screen: 401 probe falls back to WebView login', (tester) async {
      final http = _Http((req) async => _authRequiredHandler(req));
      final controller = AppController(
        credentialStore: MemoryCredentialStore(),
        cookieExtractor: _NoCookies(),
        httpTransportFactory: () => http,
        wsConnector: _Ws(),
      );
      await controller.initialize();
      var launcherCalls = 0;
      await tester.pumpWidget(MicrocrabApp(
        controller: controller,
        loginLauncher: (context, profile) async {
          launcherCalls += 1;
          return null;
        },
      ));
      await tester.pumpAndSettle();

      await tester.enterText(find.byKey(const Key('server-url-field')), 'crab.example.com');
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('sign-in-button')));
      await tester.pumpAndSettle();

      expect(launcherCalls, 1);
      expect(controller.authStage, AppAuthStage.signedOut);
      expect(controller.activeProfile?.serverUrl, 'https://crab.example.com');
      controller.dispose();
    });

    testWidgets('login screen: unreachable server shows error and does not open WebView',
        (tester) async {
      final controller = AppController(
        credentialStore: MemoryCredentialStore(),
        cookieExtractor: _NoCookies(),
        httpTransportFactory: () => _Http((req) async => throw Exception('Connection refused')),
        wsConnector: _Ws(),
      );
      await controller.initialize();
      var launcherCalls = 0;
      await tester.pumpWidget(MicrocrabApp(
        controller: controller,
        loginLauncher: (context, profile) async {
          launcherCalls += 1;
          return null;
        },
      ));
      await tester.pumpAndSettle();

      await tester.enterText(find.byKey(const Key('server-url-field')), '192.168.1.77:4096');
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('sign-in-button')));
      await tester.pumpAndSettle();

      expect(launcherCalls, 0);
      expect(controller.authStage, AppAuthStage.signedOut);
      expect(find.text('Cannot Reach Server'), findsOneWidget);
      controller.dispose();
    });
  });
}
