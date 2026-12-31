import 'dart:async';
import 'dart:convert';

import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:microcrab_mobile/auth/cookie_extractor.dart';
import 'package:microcrab_mobile/auth/credential_store.dart';
import 'package:microcrab_mobile/auth/server_profile.dart';
import 'package:microcrab_mobile/connected/api_client.dart';
import 'package:microcrab_mobile/connected/app_controller.dart';
import 'package:microcrab_mobile/connected/session_ws_client.dart';
import 'package:microcrab_mobile/connected/vault_key.dart';
import 'package:microcrab_mobile/connected/ws_transport.dart';
import 'package:microcrab_mobile/ui/markdown_text.dart';
import 'package:microcrab_mobile/ui/theme.dart';
import 'package:microcrab_mobile/ui/vault_secret_mask.dart';

const _profile = ServerProfile(
  id: 'srv1',
  label: 'Test',
  serverUrl: 'https://zhihou.site',
  originHeader: 'https://zhihou.site',
);

class _Conn implements WsConnection {
  final StreamController<String> incomingCtrl = StreamController<String>.broadcast();
  final List<Map<String, dynamic>> sent = [];

  void push(Map<String, dynamic> frame) => incomingCtrl.add(jsonEncode(frame));

  @override
  Stream<String> get incoming => incomingCtrl.stream;

  @override
  void sendText(String data) => sent.add(jsonDecode(data) as Map<String, dynamic>);

  @override
  Future<void> close([int? code, String? reason]) async {
    if (!incomingCtrl.isClosed) await incomingCtrl.close();
  }
}

class _Connector implements WsConnector {
  _Connector(this.conn);
  final _Conn conn;

  @override
  Future<WsConnection> connect(Uri uri, {Map<String, String>? headers}) async => conn;
}

class _Http implements HttpTransport {
  @override
  Future<HttpResponseData> send({
    required String method,
    required Uri uri,
    required Map<String, String> headers,
    String? body,
    Duration timeout = const Duration(seconds: 30),
  }) async {
    if (uri.path == '/api/v1/identity') {
      return const HttpResponseData(statusCode: 200, body: '{"id":"alice","user_id":"alice"}');
    }
    if (uri.path == '/api/v1/projects') {
      return const HttpResponseData(statusCode: 200, body: '{"items":[]}');
    }
    if (uri.path == '/api/v1/sessions') {
      return const HttpResponseData(
        statusCode: 200,
        body: '[{"id":"s1","title":"Vault","project_id":null,"status":"idle","updated_at_ms":1}]',
      );
    }
    return const HttpResponseData(statusCode: 200, body: '{}');
  }

  @override
  void close() {}
}

class _Cookies implements CookieExtractor {
  @override
  Future<void> clearCookies(Uri serverUri) async {}

  @override
  Future<String?> readSessionCookie(Uri serverUri) async => null;
}

/// Fake server socket that answers turn.submit / session.slash with vault_locked.
class _LockedConn implements WsConnection {
  _LockedConn(this.methods);
  final List<String> methods;
  final StreamController<String> _incoming = StreamController<String>.broadcast();

  void push(Map<String, dynamic> frame) {
    if (!_incoming.isClosed) _incoming.add(jsonEncode(frame));
  }

  @override
  Stream<String> get incoming => _incoming.stream;

  @override
  void sendText(String data) {
    final frame = jsonDecode(data) as Map<String, dynamic>;
    final reqId = frame['request_id'];
    if (frame['type'] != 'command' || reqId == null) return;
    final method = frame['method']?.toString() ?? '';
    methods.add(method);
    if (method == 'turn.submit' || method == 'session.slash') {
      scheduleMicrotask(() => push({
            'type': 'result',
            'v': 1,
            'request_id': reqId,
            'ok': false,
            'error': {
              'code': 'vault_locked',
              'message': 'Session vault is locked (caller_key_mismatch)',
              'retryable': false,
            },
          }));
      return;
    }
    scheduleMicrotask(() => push({
          'type': 'result',
          'v': 1,
          'request_id': reqId,
          'ok': true,
          'data': <String, dynamic>{},
        }));
  }

  @override
  Future<void> close([int? code, String? reason]) async {
    if (!_incoming.isClosed) await _incoming.close();
  }
}

class _LockedServer implements WsConnector {
  final List<String> methods = [];

  @override
  Future<WsConnection> connect(Uri uri, {Map<String, String>? headers}) async {
    final conn = _LockedConn(methods);
    if (uri.path.startsWith('/api/v1/sessions/')) {
      final sid = uri.pathSegments[uri.pathSegments.length - 2];
      Timer(const Duration(milliseconds: 1), () {
        conn.push({
          'v': 1,
          'type': 'subscribed',
          'session_id': sid,
          'meta': {
            'session': {'id': sid, 'status': 'idle'},
          },
        });
      });
    }
    return conn;
  }
}

Widget _wrap(Widget child) => MaterialApp(
      theme: McTheme.light(),
      home: Scaffold(body: SingleChildScrollView(child: child)),
    );

Finder _chip(String token) => find.byKey(ValueKey('vault-secret-chip-$token'));

void main() {
  group('secret token parsing', () {
    test('parses secret: link destinations', () {
      expect(parseSecretDestination('secret:mc_vault_key_a1b2c3d4'), 'mc_vault_key_a1b2c3d4');
      expect(parseSecretDestination('secret://mc_vault_token_00ff00ff'), 'mc_vault_token_00ff00ff');
      expect(parseSecretDestination('https://example.com'), isNull);
      expect(parseSecretDestination('secret:not_a_surrogate'), isNull);
      expect(parseSecretDestination(null), isNull);
    });

    test('masked label prefers link label, then kind', () {
      expect(maskedSecretLabel('mc_vault_key_a1b2c3d4', label: 'GEMINI_API_KEY'), 'GEMINI_API_KEY');
      expect(maskedSecretLabel('mc_vault_key_a1b2c3d4', label: 'mc_vault_key_a1b2c3d4'), 'Secret · key');
      expect(maskedSecretLabel('mc_vault_token_00ff00ff'), 'Secret · token');
      expect(vaultSurrogateKind('mc_vault_key_a1b2c3d4'), 'key');
    });
  });

  group('masked secret rendering', () {
    testWidgets('percent-encoded placeholder-style secret link renders a labeled masked chip', (tester) async {
      expect(parseSecretDestination('secret:%7B%7Bsecret:TESTER_DUMMY%7D%7D'), '{{secret:TESTER_DUMMY}}');
      expect(parseSecretDestination('secret:%ZZ'), isNull);
      expect(parseSecretDestination('secret:%FF'), isNull);
      await tester.pumpWidget(_wrap(const MarkdownText(
        'Stored secret: [TESTER_DUMMY](secret:{{secret:TESTER_DUMMY}})',
      )));
      expect(_chip('{{secret:TESTER_DUMMY}}'), findsOneWidget);
      expect(find.text('TESTER_DUMMY'), findsOneWidget);
      expect(find.textContaining('{{secret:TESTER_DUMMY}}', findRichText: true), findsNothing);
    });

    testWidgets('secret: link renders a masked chip with its label', (tester) async {
      await tester.pumpWidget(_wrap(const MarkdownText(
        'Use [GEMINI_API_KEY](secret:mc_vault_key_a1b2c3d4) to call the API.',
      )));
      expect(_chip('mc_vault_key_a1b2c3d4'), findsOneWidget);
      expect(find.text('GEMINI_API_KEY'), findsOneWidget);
      expect(find.textContaining('mc_vault_key_a1b2c3d4'), findsNothing);
      expect(find.textContaining('secret:'), findsNothing);
    });

    testWidgets('bare surrogate in prose renders a masked chip showing the kind', (tester) async {
      await tester.pumpWidget(_wrap(const MarkdownText(
        'The token mc_vault_token_00ff00ff is stored.',
      )));
      expect(_chip('mc_vault_token_00ff00ff'), findsOneWidget);
      expect(find.text('Secret · token'), findsOneWidget);
      expect(find.textContaining('mc_vault_token_00ff00ff'), findsNothing);
    });

    testWidgets('surrogates in lists, tables, quotes and emphasis are masked', (tester) async {
      await tester.pumpWidget(_wrap(const MarkdownText(
        '- item [DB](secret:mc_vault_pass_11112222)\n\n'
        '| name | value |\n|---|---|\n| db | mc_vault_pass_33334444 |\n\n'
        '> quote mc_vault_pass_55556666\n\n'
        '**bold mc_vault_key_77778888**',
      )));
      expect(_chip('mc_vault_pass_11112222'), findsOneWidget);
      expect(find.text('DB'), findsOneWidget);
      expect(_chip('mc_vault_pass_33334444'), findsOneWidget);
      expect(_chip('mc_vault_pass_55556666'), findsOneWidget);
      expect(_chip('mc_vault_key_77778888'), findsOneWidget);
    });

    testWidgets('code blocks and inline code keep the bare token verbatim', (tester) async {
      await tester.pumpWidget(_wrap(const MarkdownText(
        'Inline `mc_vault_key_a1b2c3d4` here.\n\n```sh\necho mc_vault_key_deadbeef\n```',
      )));
      expect(_chip('mc_vault_key_a1b2c3d4'), findsNothing);
      expect(_chip('mc_vault_key_deadbeef'), findsNothing);
      expect(find.text('mc_vault_key_a1b2c3d4'), findsOneWidget);
      expect(find.textContaining('mc_vault_key_deadbeef'), findsOneWidget);
    });

    testWidgets('ordinary links are unchanged', (tester) async {
      await tester.pumpWidget(_wrap(const MarkdownText('See [docs](https://example.com).')));
      expect(find.textContaining('docs', findRichText: true), findsOneWidget);
      expect(find.byIcon(Icons.lock_outline), findsNothing);
    });

    testWidgets('tapping a masked chip does not reveal anything', (tester) async {
      await tester.pumpWidget(_wrap(const MarkdownText(
        '[API key](secret:mc_vault_key_a1b2c3d4)',
      )));
      await tester.tap(_chip('mc_vault_key_a1b2c3d4'), warnIfMissed: false);
      await tester.pump();
      expect(find.text('API key'), findsOneWidget);
      expect(tester.takeException(), isNull);
    });
  });

  group('vault key lookup in widget tests', () {
    testWidgets('default secure-storage seed store completes under fake async', (tester) async {
      final keys = CallerVaultKeyStore();
      final key = await keys.keyHex(
        serverId: 'srv1',
        apiBase: Uri.parse('https://zhihou.site'),
        owner: 'alice',
      );
      expect(key, matches(RegExp(r'^[0-9a-f]{64}$')));
    });
  });

  group('vault_locked command errors', () {
    test('turn.submit and session.slash vault_locked become ApiException with that code', () async {
      final conn = _Conn();
      final ws = SessionWsClient(
        profile: _profile,
        sessionCookie: 'c',
        sessionId: 's1',
        clientId: 'client',
        connector: _Connector(conn),
      );
      await ws.connect();
      Future<void> reject(String method) async {
        final f = method == 'turn.submit' ? ws.submitTurn('hi') : ws.submitSlash('compact', '');
        await Future<void>.delayed(Duration.zero);
        final sent = conn.sent.lastWhere((m) => m['method'] == method);
        conn.push({
          'type': 'result',
          'request_id': sent['request_id'],
          'ok': false,
          'error': {'code': 'vault_locked', 'message': 'Session vault is locked (awaiting_caller_key)'},
        });
        await expectLater(
          f,
          throwsA(isA<ApiException>().having((e) => e.code, 'code', 'vault_locked')),
        );
      }

      await reject('turn.submit');
      await reject('session.slash');
      await ws.dispose();
    });

    test('sendMessage shows a vault_locked message for submit and slash without crashing',
        () async {
      final server = _LockedServer();
      final store = MemoryCredentialStore();
      await store.saveProfiles([_profile]);
      await store.saveActiveServerId(_profile.id);
      await store.saveSessionCookie(_profile.id, 'tok');
      final c = AppController(
        credentialStore: store,
        cookieExtractor: _Cookies(),
        httpTransportFactory: () => _Http(),
        wsConnector: server,
      );
      await c.initialize();
      await c.selectSession('s1');
      await Future<void>.delayed(const Duration(milliseconds: 20));

      await c.sendMessage('please use the key');
      final submitError = c.uiErrorFor(UiErrorScope.composer);
      expect(server.methods, contains('turn.submit'));
      expect(submitError, isNotNull);
      expect(submitError!.message, contains('locked on this device'));
      expect(c.failedSendText, 'please use the key');

      await c.sendMessage('/compact');
      expect(server.methods, contains('session.slash'));
      final slashError = c.uiErrorFor(UiErrorScope.composer);
      expect(slashError, isNotNull);
      expect(slashError!.message, contains('locked on this device'));
      c.dispose();
    });
  });
}
