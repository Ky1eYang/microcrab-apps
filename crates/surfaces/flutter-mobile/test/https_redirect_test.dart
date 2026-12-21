import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:microcrab_mobile/auth/cookie_extractor.dart';
import 'package:microcrab_mobile/auth/credential_store.dart';
import 'package:microcrab_mobile/auth/server_profile.dart';
import 'package:microcrab_mobile/connected/api_client.dart';
import 'package:microcrab_mobile/connected/app_controller.dart';
import 'package:microcrab_mobile/connected/ws_transport.dart';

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

  @override
  Future<WsConnection> connect(Uri uri, {required Map<String, String> headers}) async {
    uris.add(uri);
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

HttpResponseData _redirect(int status, String location) => HttpResponseData(
      statusCode: status,
      body: '',
      headers: {'location': location},
    );

/// Caddy-like behaviour: http:// is answered with a permanent redirect to the
/// same path on https://, https:// serves the API.
HttpResponseData _caddyHandler(_Req req, {int status = 308, String? location}) {
  if (req.uri.scheme == 'http') {
    return _redirect(
      status,
      location ?? 'https://${req.uri.host}${req.uri.path}',
    );
  }
  if (req.uri.path == '/api/v1/identity') return _identityOk;
  if (req.uri.path == '/api/v1/projects' || req.uri.path == '/api/v1/sessions') {
    return const HttpResponseData(statusCode: 200, body: '[]');
  }
  return const HttpResponseData(statusCode: 404, body: '{}');
}

const _lan = ServerProfile(
  id: 'caddy-1',
  label: 'microcrab',
  serverUrl: 'http://microcrab.lan.internal',
  originHeader: 'http://microcrab.lan.internal',
);

Future<MemoryCredentialStore> _storeWith(ServerProfile profile) async {
  final store = MemoryCredentialStore();
  await store.saveProfiles([profile]);
  await store.saveActiveServerId(profile.id);
  return store;
}

void main() {
  group('Same-host http -> https 301/308 upgrade', () {
    for (final status in [308, 301]) {
      test('HTTP $status to same-host https upgrades, persists and retries', () async {
        final http = _Http((req) async => _caddyHandler(req, status: status));
        final ws = _Ws();
        final store = await _storeWith(_lan);
        final controller = AppController(
          credentialStore: store,
          cookieExtractor: _NoCookies(),
          httpTransportFactory: () => http,
          wsConnector: ws,
        );

        final result = await controller.tryDirectConnectWithoutCookie(_lan);
        expect(result, NoAuthProbeResult.connected);
        expect(controller.authStage, AppAuthStage.authenticated);

        final identityReqs =
            http.requests.where((r) => r.uri.path == '/api/v1/identity').toList();
        expect(identityReqs.length, 2);
        expect(identityReqs[0].uri.toString(), 'http://microcrab.lan.internal/api/v1/identity');
        expect(identityReqs[1].uri.toString(), 'https://microcrab.lan.internal/api/v1/identity');
        expect(identityReqs[1].headers['Origin'], 'https://microcrab.lan.internal');

        expect(controller.activeProfile?.serverUrl, 'https://microcrab.lan.internal');
        expect(controller.activeProfile?.originHeader, 'https://microcrab.lan.internal');
        final saved = (await store.loadProfiles()).single;
        expect(saved.serverUrl, 'https://microcrab.lan.internal');
        expect(saved.originHeader, 'https://microcrab.lan.internal');
        expect(saved.webSocketUri('/api/v1/ws').scheme, 'wss');
        controller.dispose();
      });
    }

    test('saved-cookie restore upgrades an http profile on same-host 308', () async {
      final http = _Http((req) async => _caddyHandler(req));
      final store = await _storeWith(_lan);
      await store.saveSessionCookie(_lan.id, 'tok');
      final controller = AppController(
        credentialStore: store,
        cookieExtractor: _NoCookies(),
        httpTransportFactory: () => http,
        wsConnector: _Ws(),
      );
      await controller.initialize();
      expect(controller.authStage, AppAuthStage.authenticated);
      expect(controller.activeProfile?.serverUrl, 'https://microcrab.lan.internal');
      expect((await store.loadProfiles()).single.originHeader, 'https://microcrab.lan.internal');
      final httpsIdentity = http.requests.firstWhere(
        (r) => r.uri.scheme == 'https' && r.uri.path == '/api/v1/identity',
      );
      expect(httpsIdentity.headers['Cookie'], 'microcrab_session=tok');
      controller.dispose();
    });

    test('custom Origin that differs from the old http origin is preserved', () async {
      const custom = ServerProfile(
        id: 'caddy-1',
        label: 'microcrab',
        serverUrl: 'http://microcrab.lan.internal',
        originHeader: 'https://custom.example',
      );
      final http = _Http((req) async => _caddyHandler(req));
      final store = await _storeWith(custom);
      final controller = AppController(
        credentialStore: store,
        cookieExtractor: _NoCookies(),
        httpTransportFactory: () => http,
        wsConnector: _Ws(),
      );
      await controller.tryDirectConnectWithoutCookie(custom);
      expect(controller.activeProfile?.serverUrl, 'https://microcrab.lan.internal');
      expect(controller.activeProfile?.originHeader, 'https://custom.example');
      controller.dispose();
    });

    test('cross-host 308 is not followed and keeps the HTTP 308 failure', () async {
      final http = _Http(
        (req) async => _caddyHandler(req, location: 'https://evil.example/api/v1/identity'),
      );
      final store = await _storeWith(_lan);
      final controller = AppController(
        credentialStore: store,
        cookieExtractor: _NoCookies(),
        httpTransportFactory: () => http,
        wsConnector: _Ws(),
      );
      final result = await controller.tryDirectConnectWithoutCookie(_lan);
      expect(result, NoAuthProbeResult.failed);
      expect(controller.authErrorMessage, contains('HTTP 308'));
      expect(http.requests.every((r) => r.uri.host == 'microcrab.lan.internal'), isTrue);
      expect(http.requests.every((r) => r.uri.scheme == 'http'), isTrue);
      expect((await store.loadProfiles()).single.serverUrl, 'http://microcrab.lan.internal');
      controller.dispose();
    });

    test('helper rules: ports, base path, host case, relative and downgrade', () {
      const p = ServerProfile(
        id: 'x',
        label: '',
        serverUrl: 'http://Microcrab.lan.internal:8443/crab',
        originHeader: 'http://microcrab.lan.internal:8443',
      );
      final up = p.httpsUpgradeForRedirect(
        308,
        'https://microcrab.LAN.internal:8443/crab/api/v1/identity',
      );
      expect(up?.serverUrl, 'https://microcrab.lan.internal:8443/crab');

      const q = ServerProfile(
        id: 'y',
        label: '',
        serverUrl: 'http://microcrab.lan.internal',
        originHeader: '',
      );
      expect(
        q.httpsUpgradeForRedirect(301, 'https://microcrab.lan.internal:443/')?.serverUrl,
        'https://microcrab.lan.internal',
      );
      expect(q.httpsUpgradeForRedirect(301, 'https://microcrab.lan.internal:443/')?.originHeader,
          'https://microcrab.lan.internal');
      expect(q.httpsUpgradeForRedirect(308, '/api/v1/identity'), isNull);
      expect(q.httpsUpgradeForRedirect(308, 'http://microcrab.lan.internal/'), isNull);
      expect(q.httpsUpgradeForRedirect(302, 'https://microcrab.lan.internal/'), isNull);
      expect(q.httpsUpgradeForRedirect(308, 'https://evil.example/'), isNull);
      expect(q.httpsUpgradeForRedirect(308, null), isNull);
      expect(
        q.copyWith(serverUrl: 'https://microcrab.lan.internal')
            .httpsUpgradeForRedirect(308, 'https://microcrab.lan.internal/'),
        isNull,
      );
    });
  });

  group('Unconditional TLS certificate acceptance (v0.6.23)', () {
    late Directory tmp;
    late HttpServer server;

    setUpAll(() async {
      tmp = await Directory.systemTemp.createTemp('mc_tls_');
      final cert = '${tmp.path}/cert.pem';
      final key = '${tmp.path}/key.pem';
      final gen = await Process.run('openssl', [
        'req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1',
        '-subj', '/CN=localhost', '-keyout', key, '-out', cert,
      ]);
      expect(gen.exitCode, 0, reason: gen.stderr.toString());
      final ctx = SecurityContext()
        ..useCertificateChain(cert)
        ..usePrivateKey(key);
      server = await HttpServer.bindSecure(InternetAddress.loopbackIPv4, 0, ctx);
      server.listen((req) async {
        if (WebSocketTransformer.isUpgradeRequest(req)) {
          final socket = await WebSocketTransformer.upgrade(req);
          socket.listen((data) => socket.add('echo:$data'));
          return;
        }
        req.response
          ..statusCode = 200
          ..headers.contentType = ContentType.json
          ..write('{"id":"local","user_id":"local"}');
        await req.response.close();
      });
    });

    tearDownAll(() async {
      await server.close(force: true);
      await tmp.delete(recursive: true);
    });

    test('default dart:io client rejects the self-signed certificate', () async {
      final client = HttpClient();
      await expectLater(
        client.getUrl(Uri.parse('https://localhost:${server.port}/api/v1/identity')).then((r) => r.close()),
        throwsA(isA<HandshakeException>()),
      );
      client.close(force: true);
    });

    test('DartIoHttpTransport connects to a self-signed HTTPS server', () async {
      final transport = DartIoHttpTransport();
      final res = await transport.send(
        method: 'GET',
        uri: Uri.parse('https://localhost:${server.port}/api/v1/identity'),
        headers: const {},
      );
      expect(res.statusCode, 200);
      transport.close();
    });

    test('MicrocrabApiClient getIdentity succeeds over self-signed HTTPS', () async {
      final client = MicrocrabApiClient(
        profile: ServerProfile(
          id: 's',
          label: '',
          serverUrl: 'https://localhost:${server.port}',
          originHeader: 'https://localhost:${server.port}',
        ),
      );
      final identity = await client.getIdentity();
      expect(identity.userId, 'local');
      client.close();
    });

    test('DartIoWsConnector connects to a self-signed WSS server', () async {
      final conn = await DartIoWsConnector().connect(
        Uri.parse('wss://localhost:${server.port}/api/v1/ws'),
        headers: const {'Origin': 'https://localhost'},
      );
      final reply = conn.incoming.first;
      conn.sendText('ping');
      expect(await reply.timeout(const Duration(seconds: 5)), 'echo:ping');
      await conn.close();
    });
  });
}
