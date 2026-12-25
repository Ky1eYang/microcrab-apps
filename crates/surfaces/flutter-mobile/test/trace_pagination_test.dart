import 'dart:async';

import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:microcrab_mobile/auth/cookie_extractor.dart';
import 'package:microcrab_mobile/auth/credential_store.dart';
import 'package:microcrab_mobile/auth/server_profile.dart';
import 'package:microcrab_mobile/connected/app_controller.dart';
import 'package:microcrab_mobile/connected/models.dart';
import 'package:microcrab_mobile/ui/screens/trace_inspector.dart';
import 'package:microcrab_mobile/ui/theme.dart';

class _NoopCookies implements CookieExtractor {
  @override
  Future<void> clearCookies(Uri serverUri) async {}
  @override
  Future<String?> readSessionCookie(Uri serverUri) async => null;
}

class _PagedTraceController extends AppController {
  _PagedTraceController({
    required this.obsHandler,
    required this.execHandler,
  }) : super(
          credentialStore: MemoryCredentialStore(),
          cookieExtractor: _NoopCookies(),
        );

  final Future<DisplayObservationsResponse> Function(
    String sessionId, {
    int? after,
    int? highWater,
    int? limit,
    String? historyLineage,
  }) obsHandler;

  final Future<ExecutionListResponse> Function(
    String sessionId, {
    String? cursor,
    int limit,
    String? expectedRevision,
  }) execHandler;

  @override
  Future<DisplayObservationsResponse> queryDisplayObservations(
    String sessionId, {
    int? after,
    int? highWater,
    int? limit,
    String? historyLineage,
  }) =>
      obsHandler(
        sessionId,
        after: after,
        highWater: highWater,
        limit: limit,
        historyLineage: historyLineage,
      );

  @override
  Future<ExecutionListResponse> listExecutions(
    String sessionId, {
    String? cursor,
    int limit = 64,
    String? expectedRevision,
  }) =>
      execHandler(
        sessionId,
        cursor: cursor,
        limit: limit,
        expectedRevision: expectedRevision,
      );

  @override
  Future<AuditRequestsResponse> queryAuditRequests(
    String sessionId, {
    required int epoch,
    int? turn,
    int? round,
  }) async =>
      const AuditRequestsResponse(status: 'missing');
}

void main() {
  testWidgets('observations paginate with frozen high_water through empty filtered pages',
      (tester) async {
    final calls = <Map<String, Object?>>[];
    final controller = _PagedTraceController(
      obsHandler: (sessionId, {after, highWater, limit, historyLineage}) async {
        calls.add({
          'after': after,
          'highWater': highWater,
          'historyLineage': historyLineage,
        });
        if (after == null) {
          return const DisplayObservationsResponse(
            records: [
              DisplayObservationRecord(
                sequence: 1,
                attemptId: 'a1',
                phase: 'reasoning_delta',
                text: 'First thought ',
              ),
            ],
            highWater: 10,
            nextCursor: 4,
            historyLineage: 'lin-frozen',
            coverage: 'available',
          );
        }
        if (after == 4) {
          // Empty filtered page with progressing cursor must continue looping.
          return const DisplayObservationsResponse(
            records: [],
            highWater: 20, // Server appended later; client must keep frozen high_water=10.
            nextCursor: 8,
            historyLineage: 'lin-frozen',
            coverage: 'available',
          );
        }
        return const DisplayObservationsResponse(
          records: [
            DisplayObservationRecord(
              sequence: 9,
              attemptId: 'a1',
              phase: 'reasoning_delta',
              text: 'second thought.',
            ),
          ],
          highWater: 20,
          nextCursor: null,
          historyLineage: 'lin-frozen',
          coverage: 'available',
        );
      },
      execHandler: (sessionId, {cursor, limit = 64, expectedRevision}) async =>
          const ExecutionListResponse(),
    );

    await tester.pumpWidget(
      MaterialApp(
        theme: McTheme.light(),
        home: Scaffold(
          body: TraceInspectorView(
            controller: controller,
            sessionId: 's1',
            onClose: () {},
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();

    expect(calls, hasLength(3));
    expect(calls[0]['after'], isNull);
    expect(calls[0]['highWater'], isNull);
    expect(calls[1]['after'], 4);
    expect(calls[1]['highWater'], 10);
    expect(calls[1]['historyLineage'], 'lin-frozen');
    expect(calls[2]['after'], 8);
    expect(calls[2]['highWater'], 10);
    expect(calls[2]['historyLineage'], 'lin-frozen');
    expect(find.textContaining('First thought second thought.'), findsOneWidget);
    controller.dispose();
  });

  testWidgets('executions paginate with expected_revision and restart on execution_history_changed',
      (tester) async {
    var pageCalls = 0;
    final sentRevisions = <String?>[];
    final controller = _PagedTraceController(
      obsHandler: (sessionId, {after, highWater, limit, historyLineage}) async =>
          const DisplayObservationsResponse(coverage: 'available'),
      execHandler: (sessionId, {cursor, limit = 64, expectedRevision}) async {
        pageCalls++;
        sentRevisions.add(expectedRevision);
        if (pageCalls == 1) {
          return const ExecutionListResponse(
            items: [
              ExecutionSnapshotItem(executionId: 'e1', tool: 'read', status: 'succeeded'),
            ],
            nextCursor: '1',
            rowsRevision: 'rev-1',
          );
        }
        if (pageCalls == 2) {
          throw const ApiException(
            statusCode: 409,
            code: 'execution_history_changed',
            message: 'History changed',
            kind: AuthFailureKind.serverError,
            retryable: true,
          );
        }
        if (cursor == null) {
          return const ExecutionListResponse(
            items: [
              ExecutionSnapshotItem(executionId: 'e1', tool: 'read', status: 'succeeded'),
            ],
            nextCursor: '1',
            rowsRevision: 'rev-2',
          );
        }
        return const ExecutionListResponse(
          items: [
            ExecutionSnapshotItem(executionId: 'e2', tool: 'shell', status: 'succeeded'),
          ],
          nextCursor: null,
          rowsRevision: 'rev-2',
        );
      },
    );

    await tester.pumpWidget(
      MaterialApp(
        theme: McTheme.light(),
        home: Scaffold(
          body: TraceInspectorView(
            controller: controller,
            sessionId: 's1',
            onClose: () {},
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();

    expect(sentRevisions, [null, 'rev-1', null, 'rev-2']);
    expect(find.text('read'), findsOneWidget);
    expect(find.text('shell'), findsOneWidget);
    controller.dispose();
  });

  testWidgets('stale observations response is dropped after sessionId change', (tester) async {
    final s1Completer = Completer<DisplayObservationsResponse>();
    final controller = _PagedTraceController(
      obsHandler: (sessionId, {after, highWater, limit, historyLineage}) {
        if (sessionId == 's1') return s1Completer.future;
        return Future.value(const DisplayObservationsResponse(
          records: [
            DisplayObservationRecord(
              sequence: 1,
              attemptId: 'a2',
              phase: 'reasoning_delta',
              text: 'Session two thought',
            ),
          ],
          highWater: 1,
          coverage: 'available',
        ));
      },
      execHandler: (sessionId, {cursor, limit = 64, expectedRevision}) async =>
          const ExecutionListResponse(),
    );

    await tester.pumpWidget(
      MaterialApp(
        theme: McTheme.light(),
        home: Scaffold(
          body: TraceInspectorView(
            controller: controller,
            sessionId: 's1',
            onClose: () {},
          ),
        ),
      ),
    );
    await tester.pump();

    // Switch session before s1 finishes.
    await tester.pumpWidget(
      MaterialApp(
        theme: McTheme.light(),
        home: Scaffold(
          body: TraceInspectorView(
            controller: controller,
            sessionId: 's2',
            onClose: () {},
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();

    // Resolve stale s1 response.
    s1Completer.complete(const DisplayObservationsResponse(
      records: [
        DisplayObservationRecord(
          sequence: 1,
          attemptId: 'a1',
          phase: 'reasoning_delta',
          text: 'STALE session one thought',
        ),
      ],
      highWater: 1,
      coverage: 'available',
    ));
    await tester.pumpAndSettle();

    expect(find.text('Session two thought'), findsOneWidget);
    expect(find.text('STALE session one thought'), findsNothing);
    controller.dispose();
  });
}
