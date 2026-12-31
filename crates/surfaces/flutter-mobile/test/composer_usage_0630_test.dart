import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:microcrab_mobile/ui/theme.dart';
import 'package:microcrab_mobile/ui/widgets/composer_card.dart';
import 'package:microcrab_mobile/ui/widgets/context_usage_panel.dart';

Map<String, dynamic> _stats(
  int input, {
  int? window = 100000,
  bool stale = false,
}) => {
  'provider': {
    'latest_prompt': {
      'input_tokens': input,
      'freshness': stale ? 'stale' : 'current',
      'freshness_reason': stale ? 'context_changed_since_request' : '',
    },
  },
  'model': {'context_window_tokens': window},
};

const _pill = Key('composer-usage-pill');
const _dot = Key('composer-usage-status-dot');
const _field = Key('composer-field');
const _expand = Key('composer-expand-btn');
const _options = Key('composer-expanded-options-row');

class _Harness extends StatefulWidget {
  const _Harness({
    required this.statistics,
    required this.dark,
    required this.showUsage,
    required this.textScale,
  });

  final Map<String, dynamic>? statistics;
  final bool dark;
  final bool showUsage;
  final double textScale;

  @override
  State<_Harness> createState() => _HarnessState();
}

class _HarnessState extends State<_Harness> {
  final _text = TextEditingController();
  final _focus = FocusNode();
  bool _expanded = false;

  @override
  void dispose() {
    _text.dispose();
    _focus.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => MaterialApp(
    theme: widget.dark ? McTheme.dark() : McTheme.light(),
    home: MediaQuery.withClampedTextScaling(
      minScaleFactor: widget.textScale,
      maxScaleFactor: widget.textScale,
      child: Scaffold(
        body: Align(
          alignment: Alignment.bottomCenter,
          child: ComposerCard(
            textController: _text,
            focusNode: _focus,
            onChanged: (_) {},
            onSend: () {},
            onStop: () {},
            isRunning: false,
            isSubmitting: false,
            isReadOnly: false,
            isConnected: true,
            targetLabel: 'Sandbox',
            modelLabel: 'Model',
            onTapTarget: () {},
            onTapModel: () {},
            expanded: _expanded,
            onExpandedChanged: (v) => setState(() => _expanded = v),
            statistics: widget.statistics,
            showUsage: widget.showUsage,
          ),
        ),
      ),
    ),
  );
}

void _size(WidgetTester tester, Size size) {
  tester.view.devicePixelRatio = 1;
  tester.view.physicalSize = size;
  addTearDown(tester.view.reset);
}

Future<void> _pump(
  WidgetTester tester,
  Map<String, dynamic>? statistics, {
  bool dark = false,
  bool showUsage = true,
  double textScale = 1,
}) async {
  await tester.pumpWidget(
    _Harness(
      statistics: statistics,
      dark: dark,
      showUsage: showUsage,
      textScale: textScale,
    ),
  );
  await tester.pumpAndSettle();
}

void main() {
  setUpAll(() async {
    // Use the SDK's Roboto font when available; the default test font is much wider.
    var dir = File(Platform.resolvedExecutable).parent;
    final candidates = <String>[];
    final root = Platform.environment['FLUTTER_ROOT'];
    if (root != null) {
      candidates.add(
        '$root/bin/cache/artifacts/material_fonts/Roboto-Regular.ttf',
      );
    }
    for (var i = 0; i < 8; i++) {
      candidates.add(
        '${dir.path}/bin/cache/artifacts/material_fonts/Roboto-Regular.ttf',
      );
      candidates.add('${dir.path}/artifacts/material_fonts/Roboto-Regular.ttf');
      dir = dir.parent;
    }
    final font = candidates
        .map((p) => File(p))
        .where((f) => f.existsSync())
        .firstOrNull;
    if (font == null) return;
    final loader = FontLoader('Roboto')
      ..addFont(Future.value(ByteData.sublistView(font.readAsBytesSync())));
    await loader.load();
  });
  const sizes = {'phone': Size(393, 852), 'foldable': Size(673, 841)};
  for (final entry in sizes.entries) {
    for (final dark in [false, true]) {
      testWidgets(
        'usage is directly visible in the primary composer row: ${entry.key}, dark=$dark',
        (tester) async {
          _size(tester, entry.value);
          final semantics = tester.ensureSemantics();
          await _pump(tester, _stats(43200), dark: dark);

          expect(find.byKey(_options), findsNothing);
          expect(find.byKey(_pill), findsOneWidget);
          expect(find.byKey(_pill).hitTestable(), findsOneWidget);
          expect(find.byKey(_dot), findsNothing);
          final foldable = entry.key == 'foldable';
          expect(
            find.text(foldable ? 'Context 43.2%' : '43.2%'),
            findsOneWidget,
          );

          final field = tester.getRect(find.byKey(_field));
          final pill = tester.getRect(find.byKey(_pill));
          final expand = tester.getRect(find.byKey(_expand));
          final send = tester.getRect(
            find.byKey(const Key('send-turn-button')),
          );
          expect(field.right, lessThanOrEqualTo(pill.left));
          expect(pill.right, lessThanOrEqualTo(expand.left));
          expect(expand.right, lessThanOrEqualTo(send.left));
          expect(pill.center.dy, closeTo(expand.center.dy, 1));
          expect(pill.center.dy, closeTo(send.center.dy, 1));
          expect(pill.height, 40);
          expect(field.width, greaterThan(150));
          expect(
            tester.getSemantics(find.bySemanticsLabel('Context token usage')),
            isSemantics(
              label: 'Context token usage',
              value: '43.2%',
              isButton: true,
              hasTapAction: true,
            ),
          );

          await tester.tap(find.byKey(_expand));
          await tester.pumpAndSettle();
          expect(find.byKey(_options), findsOneWidget);
          expect(find.byKey(_pill), findsOneWidget);
          expect(
            find.descendant(
              of: find.byKey(_options),
              matching: find.byKey(_pill),
            ),
            findsNothing,
          );
          expect(find.byKey(const Key('composer-target-pill')), findsOneWidget);
          expect(find.byKey(const Key('composer-model-pill')), findsOneWidget);

          await tester.tap(find.byKey(_expand));
          await tester.pumpAndSettle();
          expect(find.byKey(_options), findsNothing);

          await tester.enterText(find.byKey(_field), 'Hi');
          await tester.pumpAndSettle();
          expect(
            tester
                .getSize(
                  find
                      .ancestor(
                        of: find.byKey(_field),
                        matching: find.byType(Row),
                      )
                      .first,
                )
                .height,
            40,
          );
          await tester.enterText(find.byKey(_field), '');
          await tester.pumpAndSettle();

          await tester.tap(find.byKey(_pill));
          await tester.pumpAndSettle();
          expect(find.byType(ContextUsagePanel), findsOneWidget);
          expect(find.byKey(_options), findsNothing);
          expect(tester.takeException(), isNull);
          semantics.dispose();
        },
      );
    }

    for (final dark in [false, true]) {
      testWidgets(
        'usage status dot follows panel levels: ${entry.key}, dark=$dark',
        (tester) async {
          _size(tester, entry.value);
          final semantics = tester.ensureSemantics();
          final t = dark ? McThemeTokens.dark : McThemeTokens.light;
          final cases = <(int, String?)>[
            (0, null),
            (69999, null),
            (70000, 'Near limit'),
            (84999, 'Near limit'),
            (85000, 'Almost full'),
            (100000, 'Almost full'),
            (100001, 'Over window'),
            (43200, null),
          ];
          for (final (input, level) in cases) {
            await _pump(tester, _stats(input), dark: dark);
            expect(find.byKey(_options), findsNothing);
            final value = tester
                .getSemantics(find.bySemanticsLabel('Context token usage'))
                .value;
            if (level == null) {
              expect(find.byKey(_dot), findsNothing, reason: 'input $input');
              expect(value, isNot(contains(',')));
            } else {
              final dot = tester.widget<StatusDot>(find.byKey(_dot));
              expect(dot.size, 6);
              expect(dot.color, level == 'Near limit' ? t.warning : t.danger);
              expect(tester.getSize(find.byKey(_dot)), const Size(6, 6));
              expect(value, endsWith(', $level'));
            }
            expect(tester.takeException(), isNull);
          }

          await _pump(tester, _stats(92000, stale: true), dark: dark);
          expect(tester.widget<StatusDot>(find.byKey(_dot)).color, t.danger);
          await tester.tap(find.byKey(_pill));
          await tester.pumpAndSettle();
          expect(
            tester
                .widget<Text>(find.byKey(const Key('context-usage-level')))
                .data,
            'Almost full',
          );
          semantics.dispose();
        },
      );
    }
  }

  testWidgets(
    'unknown usage stays available without a status dot; hidden when disabled',
    (tester) async {
      _size(tester, const Size(673, 841));
      await _pump(tester, null);
      expect(find.text('Tokens'), findsOneWidget);
      expect(find.byKey(_dot), findsNothing);

      await _pump(tester, _stats(42000, window: null));
      expect(find.text('Context 42k'), findsOneWidget);
      expect(find.byKey(_dot), findsNothing);

      await _pump(tester, _stats(90000), showUsage: false);
      expect(find.byKey(_pill), findsNothing);
      await tester.tap(find.byKey(_expand));
      await tester.pumpAndSettle();
      expect(find.byKey(_pill), findsNothing);
      expect(tester.takeException(), isNull);
    },
  );

  testWidgets('narrow composer with large text does not overflow', (
    tester,
  ) async {
    _size(tester, const Size(320, 640));
    await _pump(tester, _stats(1234567), textScale: 2);
    expect(find.byKey(_pill).hitTestable(), findsOneWidget);
    expect(find.byKey(_dot), findsOneWidget);
    expect(tester.takeException(), isNull);
  });
}
