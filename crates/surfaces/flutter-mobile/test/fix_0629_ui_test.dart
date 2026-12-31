// Regression tests for the 0.6.29 UI review fixes.
import 'dart:async';
import 'dart:convert';

import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:microcrab_mobile/auth/cookie_extractor.dart';
import 'package:microcrab_mobile/auth/credential_store.dart';
import 'package:microcrab_mobile/auth/server_profile.dart';
import 'package:microcrab_mobile/connected/api_client.dart';
import 'package:microcrab_mobile/connected/app_controller.dart';
import 'package:microcrab_mobile/connected/ws_transport.dart';
import 'package:microcrab_mobile/main.dart';
import 'package:microcrab_mobile/connected/context_usage.dart';
import 'package:microcrab_mobile/ui/screens/error_banner.dart';
import 'package:microcrab_mobile/ui/screens/model_picker_sheet.dart';
import 'package:microcrab_mobile/ui/theme.dart';
import 'package:microcrab_mobile/ui/widgets/context_usage_panel.dart';



const _profile = ServerProfile(
  id: 'srv1',
  label: 'Test',
  serverUrl: 'https://example.test',
  originHeader: 'https://example.test',
);

class _Conn implements WsConnection {
  _Conn(this.locked);
  final bool locked;
  final StreamController<String> _in = StreamController<String>.broadcast();
  void push(Map<String, dynamic> f) {
    if (!_in.isClosed) _in.add(jsonEncode(f));
  }

  @override
  Stream<String> get incoming => _in.stream;

  @override
  void sendText(String data) {
    final frame = jsonDecode(data) as Map<String, dynamic>;
    final reqId = frame['request_id'];
    if (frame['type'] != 'command' || reqId == null) return;
    final method = frame['method']?.toString() ?? '';
    final reject = locked && (method == 'turn.submit' || method == 'session.slash');
    scheduleMicrotask(() => push(reject
        ? {
            'type': 'result',
            'v': 1,
            'request_id': reqId,
            'ok': false,
            'error': {'code': 'vault_locked', 'message': 'Session vault is locked (caller_key_mismatch)', 'retryable': false},
          }
        : {'type': 'result', 'v': 1, 'request_id': reqId, 'ok': true, 'data': <String, dynamic>{}}));
  }

  @override
  Future<void> close([int? code, String? reason]) async {
    if (!_in.isClosed) await _in.close();
  }
}

class _Connector implements WsConnector {
  _Connector({this.locked = false});
  final bool locked;
  final Map<String, _Conn> bySession = {};
  @override
  Future<WsConnection> connect(Uri uri, {Map<String, String>? headers}) async {
    final c = _Conn(locked);
    if (uri.path.startsWith('/api/v1/sessions/')) {
      final sid = uri.pathSegments[uri.pathSegments.length - 2];
      bySession[sid] = c;
      Timer(const Duration(milliseconds: 1), () {
        c.push({
          'v': 1,
          'type': 'subscribed',
          'session_id': sid,
          'meta': {'session': {'id': sid, 'status': 'idle'}},
        });
      });
    }
    return c;
  }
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
      return const HttpResponseData(statusCode: 200, body: '{"id":"alice","user_id":"alice","name":"Alice"}');
    }
    if (uri.path == '/api/v1/projects') {
      return const HttpResponseData(statusCode: 200, body: '{"items":[]}');
    }
    if (uri.path == '/api/v1/sessions') {
      return const HttpResponseData(
        statusCode: 200,
        body: '[{"id":"s1","title":"Deploy credentials","project_id":null,"status":"idle","updated_at_ms":3},'
            '{"id":"s2","title":"Refactor auth flow","project_id":null,"status":"idle","updated_at_ms":2}]',
      );
    }
    if (uri.path == '/api/v1/models') {
      return HttpResponseData(
        statusCode: 200,
        body: jsonEncode({
          'items': [
            {'id': 'gpt-6.2-sol', 'name': 'GPT-6.2 Sol', 'provider_id': 'openai', 'variants': ['default', 'low', 'medium', 'high']},
            {'id': 'gpt-6.2-mini', 'name': 'GPT-6.2 Mini', 'provider_id': 'openai', 'variants': ['default']},
            {'id': 'claude-sonnet', 'name': 'Claude Sonnet', 'provider_id': 'anthropic', 'variants': ['default']},
          ],
          'default_model_selection': {'provider_id': 'openai', 'model': 'gpt-6.2-sol'},
        }),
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

Map<String, dynamic> _stats({
  String freshness = 'current',
  String reason = '',
  int? input = 86400,
  int? window = 200000,
  int turns = 6,
}) =>
    {
      'context': {
        'categories': {
          'system': 40000,
          'tools': 53000,
          'state': 12000,
          'user': 30000,
          'assistant': 39500,
          'tool_result': 25000,
          'framing': 1330,
        },
      },
      'activity': {'turns': turns},
      'usage': {
        'aggregate': {'input_tokens': 1234567, 'output_tokens': 48120, 'total_tokens': 1282687},
        'aggregate_cache_hit_rate': 0.824,
      },
      'provider': {
        'latest_prompt': {'input_tokens': input, 'freshness': freshness, 'freshness_reason': reason},
      },
      'model': {'context_window_tokens': window},
    };

const _secretMd = 'Token: mc_vault_token_00ff00ff';

class _Env {
  _Env(this.c, this.ws);
  final AppController c;
  final _Connector ws;
}

Future<_Env> _boot(WidgetTester tester, {required bool dark, required Size logical, bool locked = false}) async {
  tester.view.devicePixelRatio = 3.0;
  tester.view.physicalSize = logical * 3.0;
  addTearDown(tester.view.reset);
  final store = MemoryCredentialStore();
  await store.saveProfiles([_profile]);
  await store.saveActiveServerId(_profile.id);
  await store.saveSessionCookie(_profile.id, 'tok');
  final ws = _Connector(locked: locked);
  final c = AppController(
    credentialStore: store,
    cookieExtractor: _Cookies(),
    httpTransportFactory: () => _Http(),
    wsConnector: ws,
  );
  await c.initialize();
  await c.setThemeMode(dark ? ThemeMode.dark : ThemeMode.light);
  await tester.pumpWidget(MicrocrabApp(controller: c));
  await tester.pumpAndSettle();
  await c.selectSession('s1');
  await tester.pumpAndSettle();
  await tester.pump(const Duration(milliseconds: 50));
  await tester.pumpAndSettle();
  return _Env(c, ws);
}

void _emitConversation(_Conn conn, {Map<String, dynamic>? statistics}) {
  conn.push({
    'type': 'event',
    'event': 'blocks.upsert',
    'data': {
      'messages': [
        {'id': 'm1', 'role': 'user', 'parts': [{'type': 'text', 'text': '帮我把部署用的密钥保存到 Vault，并告诉我怎么引用。'}]},
        {
          'id': 'm2',
          'role': 'assistant',
          'parts': [{'type': 'text', 'text': _secretMd}],
          'tool_calls': [
            {'id': 'tc1', 'name': 'vault_store', 'arguments': '{}'},
            {'id': 'tc2', 'name': 'shell', 'arguments': '{}'},
          ],
        },
      ],
    },
  });
  if (statistics != null) {
    conn.push({'type': 'event', 'event': 'statistics.updated', 'data': statistics});
  }
}

Future<void> _closeOverlay(WidgetTester tester) async {
  await tester.tapAt(const Offset(10, 10));
  await tester.pumpAndSettle();
}

Future<void> _ensureExpanded(WidgetTester tester) async {
  if (find.byKey(const Key('composer-expanded-options-row')).evaluate().isEmpty) {
    await tester.tap(find.byKey(const Key('composer-expand-btn')));
    await tester.pumpAndSettle();
  }
}


void main() {
  testWidgets('vault_locked banner shows the full message without code or Retry', (tester) async {
    final env = await _boot(tester, dark: true, logical: const Size(393, 852), locked: true);
    _emitConversation(env.ws.bySession['s1']!, statistics: _stats());
    await tester.pumpAndSettle();
    await tester.enterText(find.byKey(const Key('composer-field')), 'please use the key');
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('send-turn-button')));
    await tester.pumpAndSettle();
    await tester.pump(const Duration(milliseconds: 100));
    await tester.pumpAndSettle();

    final strip = find.byKey(const Key('workspace-error-banner'));
    expect(strip, findsOneWidget);
    const expected = "Secrets in this session are locked on this device. Secrets saved by another client, such as a web browser, can't be unlocked here.";
    final text = tester.widget<Text>(find.descendant(of: strip, matching: find.text(expected)));
    expect(text.maxLines, 4);
    expect(find.descendant(of: strip, matching: find.text('Retry')), findsNothing);
    expect(find.descendant(of: strip, matching: find.byKey(const Key('workspace-error-dismiss'))), findsOneWidget);
    expect(env.c.uiErrorFor(UiErrorScope.composer)?.code, 'vault_locked');
    expect(
      tester.widget<TextField>(find.byKey(const Key('composer-field'))).controller?.text,
      'please use the key',
    );
    await tester.pumpWidget(const SizedBox.shrink());
    env.c.dispose();
  });

  testWidgets('InlineErrorStrip keeps two lines for other errors', (tester) async {
    await tester.pumpWidget(MaterialApp(
      theme: McTheme.light(),
      home: Scaffold(body: InlineErrorStrip(message: 'Other error', actionLabel: 'Retry', onAction: () {})),
    ));
    expect(tester.widget<Text>(find.text('Other error')).maxLines, 2);
    expect(find.text('Retry'), findsOneWidget);
  });

  for (final dark in [false, true]) {
    testWidgets('token panel palette, levels, stale state and layout dark=$dark', (tester) async {
      tester.view.devicePixelRatio = 1;
      tester.view.physicalSize = const Size(393, 852);
      addTearDown(tester.view.reset);
      final t = dark ? McThemeTokens.dark : McThemeTokens.light;
      Map<String, dynamic> data(int input, {bool stale = false}) => {
        'context': {'categories': {'system': 4000, 'tools': 6000, 'state': 1000, 'user': 3000, 'assistant': 5000, 'tool_result': 1000, 'framing': 1}},
        'usage': {'aggregate': {'input_tokens': 90000, 'output_tokens': 5000, 'total_tokens': 95000}, 'aggregate_cache_hit_rate': 0.5},
        'provider': {'latest_prompt': {'input_tokens': input, 'freshness': stale ? 'stale' : 'current', 'freshness_reason': stale ? 'context_changed_since_request' : ''}},
        'model': {'context_window_tokens': 200000},
      };
      Future<void> show(Map<String, dynamic> d) async {
        await tester.pumpWidget(MaterialApp(
          theme: dark ? McTheme.dark() : McTheme.light(),
          home: Scaffold(body: SingleChildScrollView(child: ContextUsagePanel(statistics: d))),
        ));
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);
      }

      await show(data(86000));
      expect(find.byKey(const Key('context-usage-level')), findsNothing);
      final expected = dark
          ? [0xFF8FA5C4, 0xFFB3A3C9, 0xFF8FB5A6, 0xFFC9B48F, 0xFF8A8A8A]
          : [0xFF4F6A91, 0xFF75629A, 0xFF4F7D6C, 0xFF94783F, 0xFF767676];
      double contrast(Color a, Color b) {
        final x = a.computeLuminance();
        final y = b.computeLuminance();
        return (x > y ? x + 0.05 : y + 0.05) / (x > y ? y + 0.05 : x + 0.05);
      }
      for (final key in ContextGroupKey.values) {
        final dotFinder = find.byKey(ValueKey('context-usage-dot-${key.name}'));
        final decoration = tester.widget<Container>(dotFinder).decoration! as BoxDecoration;
        expect(decoration.color, Color(expected[key.index]));
        expect(decoration.shape, BoxShape.circle);
        expect(tester.getSize(dotFinder), const Size(8, 8));
        expect(contrast(decoration.color!, t.surfaceRaised), greaterThanOrEqualTo(3));
        final segment = find.byKey(ValueKey('context-usage-segment-${key.name}'));
        expect(tester.widget<ColoredBox>(find.descendant(of: segment, matching: find.byType(ColoredBox))).color,
            Color(expected[key.index]));
        expect(tester.getSize(segment).width, greaterThanOrEqualTo(2));
      }
      expect(tester.getSize(find.byKey(const ValueKey('context-usage-segment-framing'))).width, 2);
      for (var i = 1; i < 5; i++) {
        final gap = find.byKey(ValueKey('context-usage-gap-$i'));
        expect(tester.getSize(gap).width, 1);
        expect(tester.widget<ColoredBox>(find.descendant(of: gap, matching: find.byType(ColoredBox))).color,
            t.surfaceRaised);
      }

      final divider = find.byKey(const Key('context-usage-header-divider'));
      expect(tester.widget<Divider>(divider).color, t.hairline);
      final title = find.byKey(const Key('context-usage-title'));
      expect(tester.getTopLeft(divider).dy - tester.getBottomLeft(title).dy, closeTo(12, 1));
      final breakdown = tester.widget<Text>(find.text('Breakdown'));
      expect(breakdown.style!.fontSize, 12);
      expect(breakdown.style!.fontWeight, FontWeight.w600);
      expect(breakdown.style!.color, t.inkSecondary);

      final inputLabel = find.text('Input');
      final inputValue = find.text('90,000');
      expect(tester.getCenter(inputLabel).dy, closeTo(tester.getCenter(inputValue).dy, 1));
      final value = tester.widget<Text>(inputValue);
      expect(value.style!.fontSize, 14);
      expect(value.style!.color, t.inkPrimary);
      expect(value.style!.fontFeatures, contains(const FontFeature.tabularFigures()));
      expect(tester.widget<Text>(inputLabel).style!.color, t.inkTertiary);
      expect(tester.getTopRight(inputValue).dx, closeTo(393, 1));

      for (final entry in <(int, String, Color)>[
        (152000, 'Near limit', t.warning),
        (184000, 'Almost full', t.danger),
        (212000, 'Over window', t.danger),
      ]) {
        await show(data(entry.$1));
        final level = tester.widget<Text>(find.byKey(const Key('context-usage-level')));
        expect(level.data, entry.$2);
        expect(level.style!.color, entry.$3);
        expect(level.style!.fontSize, 11);
        expect(level.style!.fontWeight, FontWeight.w500);
      }

      await show(data(152000, stale: true));
      final staleText = tester.widget<Text>(find.text('Changed since last request'));
      expect(staleText.style!.color, t.inkSecondary);
      final staleDot = tester.widget<StatusDot>(find.byKey(const Key('context-usage-stale-dot')));
      expect(staleDot.size, 6);
      expect(staleDot.color, t.warning);
      expect(find.text('May be outdated'), findsNothing);
      expect(find.text('Near limit'), findsOneWidget);
    });
  }

  testWidgets('foldable token and model panels are centered and at most 560 wide; Trace entry is distinct',
      (tester) async {
    final env = await _boot(tester, dark: false, logical: const Size(673, 841));
    _emitConversation(env.ws.bySession['s1']!, statistics: _stats());
    await tester.pumpAndSettle();
    expect(find.text('View trace · 2 steps'), findsOneWidget);
    expect(find.text('Completed · 2 steps'), findsNothing);
    expect(find.textContaining('Completed 2 steps'), findsWidgets);
    expect(find.text('Secret · token'), findsOneWidget);

    await tester.tap(find.byKey(const Key('composer-expand-btn')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('composer-usage-pill')));
    await tester.pumpAndSettle();
    final panel = tester.getRect(find.byType(ContextUsagePanel));
    expect(panel.width, lessThanOrEqualTo(560));
    expect(panel.center.dx, closeTo(673 / 2, 1));
    await _closeOverlay(tester);

    await _ensureExpanded(tester);
    await tester.tap(find.byKey(const Key('composer-model-pill')));
    await tester.pumpAndSettle();
    final model = tester.getRect(find.byType(ModelPickerSheet));
    expect(model.width, lessThanOrEqualTo(560));
    expect(model.center.dx, closeTo(673 / 2, 1));
    await _closeOverlay(tester);

    await tester.pumpWidget(const SizedBox.shrink());
    env.c.dispose();
  });
}
