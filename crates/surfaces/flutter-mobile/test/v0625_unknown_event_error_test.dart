import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:microcrab_mobile/auth/server_profile.dart';
import 'package:microcrab_mobile/connected/android_sandbox_host.dart';
import 'package:microcrab_mobile/connected/global_ws_client.dart';
import 'package:microcrab_mobile/connected/models.dart';
import 'package:microcrab_mobile/connected/session_reducer.dart';
import 'package:microcrab_mobile/connected/session_ws_client.dart';
import 'package:microcrab_mobile/connected/ws_transport.dart';
import 'package:microcrab_mobile/ui/theme.dart';

class _FakeWsConnection implements WsConnection {
  final StreamController<String> incomingCtrl = StreamController<String>.broadcast();
  final List<String> sent = [];
  bool closed = false;

  @override
  Stream<String> get incoming => incomingCtrl.stream;

  @override
  void sendText(String data) {
    sent.add(data);
  }

  @override
  Future<void> close([int? code, String? reason]) async {
    closed = true;
    if (!incomingCtrl.isClosed) {
      await incomingCtrl.close();
    }
  }
}

class _FakeWsConnector implements WsConnector {
  _FakeWsConnector(this.connection);
  final _FakeWsConnection connection;

  @override
  Future<WsConnection> connect(Uri uri, {Map<String, String>? headers}) async {
    return connection;
  }
}

ServerProfile _profile() => const ServerProfile(
      id: 'srv-test',
      label: 'Test Server',
      serverUrl: 'http://127.0.0.1:18080',
      originHeader: 'http://127.0.0.1:18080',
    );

SessionTranscriptState _runningState() => SessionTranscriptState(
      sessionId: 'sess-1',
      sessionMeta: const NativeSession(
        id: 'sess-1',
        title: 'Test',
        status: 'running',
      ),
      streamingPreview: const LiveStreamingPreview(
        attemptId: 'att-1',
        text: 'Partial reply...',
      ),
      controlModel: const ControlModelActivity(
        callId: 'cm-1',
        phase: 'deciding',
      ),
    );

void main() {
  group('v0.6.25 version metadata', () {
    test('kAppVersion is 0.6.25', () {
      expect(kAppVersion, '0.6.25');
    });
  });

  group('SessionStateReducer unknown-event & error resilience', () {
    const reducer = SessionStateReducer();

    test('turn event with status=failed surfaces result.error and settles active turn', () {
      final initial = _runningState();
      final next = reducer.applyFrame(initial, {
        'type': 'event',
        'event': 'turn',
        'data': {
          'method': 'turn.submit',
          'status': 'failed',
          'result': {
            'error': {
              'code': 'protocol',
              'message': 'unsupported Responses stream event',
              'details': {'reason': 'unsupported Responses stream event'},
            },
          },
        },
      });

      expect(next.hasActiveTurn, isFalse);
      expect(next.sessionMeta!.isRunning, isFalse);
      expect(next.streamingPreview.isEmpty, isTrue);
      expect(next.controlModel!.phase, 'failed');
      expect(next.lastError, contains('unsupported Responses stream event'));
      expect(next.lastError, contains('protocol'));
      expect(next.diagnosticEvents, isNotEmpty);
      expect(next.diagnosticEvents.last.kind, 'turn_error');
      expect(next.diagnosticEvents.last.isError, isTrue);
    });

    test('turn.failed, session.error, and socket type=error settle active turn and report error', () {
      for (final frame in <Map<String, dynamic>>[
        {
          'type': 'event',
          'event': 'turn.failed',
          'data': {'error': {'code': 'provider', 'message': 'Upstream stream aborted'}},
        },
        {
          'type': 'event',
          'event': 'session.error',
          'data': {'error': 'Internal panic in worker'},
        },
        {
          'type': 'error',
          'error': {'code': 'protocol', 'message': 'Unexpected frame sequence'},
        },
      ]) {
        final next = reducer.applyFrame(_runningState(), frame);
        expect(next.hasActiveTurn, isFalse, reason: 'Failed to settle for $frame');
        expect(next.sessionMeta!.isRunning, isFalse);
        expect(next.streamingPreview.isEmpty, isTrue);
        expect(next.lastError, isNotNull);
        expect(next.lastError, isNotEmpty);
      }
    });

    test('unknown benign event is recorded in diagnostics without disrupting active turn', () {
      final initial = _runningState();
      final next = reducer.applyFrame(initial, {
        'type': 'event',
        'event': 'codex.rate_limits',
        'data': {'remaining': 42, 'window': '60s'},
      });

      expect(next.hasActiveTurn, isTrue);
      expect(next.lastError, isNull);
      expect(next.diagnosticEvents.length, 1);
      expect(next.diagnosticEvents.first.kind, 'unknown_event');
      expect(next.diagnosticEvents.first.summary, contains('codex.rate_limits'));
      expect(next.diagnosticEvents.first.isError, isFalse);
    });

    test('unknown error-bearing event settles active turn and surfaces error', () {
      final initial = _runningState();
      final next = reducer.applyFrame(initial, {
        'type': 'event',
        'event': 'runtime.unexpected_panic',
        'data': {'reason': 'thread panicked at unsupported Responses stream event'},
      });

      expect(next.hasActiveTurn, isFalse);
      expect(next.sessionMeta!.isRunning, isFalse);
      expect(next.streamingPreview.isEmpty, isTrue);
      expect(next.lastError, contains('unsupported Responses stream event'));
      expect(next.diagnosticEvents.last.kind, 'unknown_event');
      expect(next.diagnosticEvents.last.isError, isTrue);
    });

    test('control_model failed surfaces error reason', () {
      final initial = _runningState();
      final next = reducer.applyFrame(initial, {
        'type': 'event',
        'event': 'control_model',
        'data': {
          'call_id': 'cm-1',
          'phase': 'failed',
          'error': {'code': 'decision_error', 'message': 'Decision model timed out'},
        },
      });

      expect(next.controlModel!.phase, 'failed');
      expect(next.lastError, contains('Decision model timed out'));
      expect(next.diagnosticEvents.last.kind, 'control_model_error');
    });

    test('malformed payload in known event does not throw TypeError', () {
      final initial = _runningState();
      final next = reducer.applyFrame(initial, {
        'type': 'event',
        'event': 'client_tools.lease_changed',
        'data': {'can_interact': 'not-a-bool', 'lease_id': 12345},
      });
      expect(next.leaseId, '12345');
      expect(next.canInteract, isTrue);
    });
  });

  group('SessionWsClient error & disconnect resilience', () {
    test('malformed raw JSON frame does not crash stream and subsequent frames still apply', () async {
      final conn = _FakeWsConnection();
      final states = <SessionTranscriptState>[];
      final client = SessionWsClient(
        profile: _profile(),
        sessionId: 'sess-1',
        clientId: 'client-1',
        connector: _FakeWsConnector(conn),
        onStateChanged: states.add,
      );
      await client.connect();

      // Send broken JSON frame
      conn.incomingCtrl.add('{not valid json!!!');
      await Future<void>.delayed(Duration.zero);

      expect(client.state.lastError, contains('Malformed session WebSocket frame'));
      expect(client.state.diagnosticEvents.last.kind, 'malformed_frame');

      // Stream is still alive: valid event still reduces cleanly
      conn.incomingCtrl.add(jsonEncode({
        'type': 'event',
        'event': 'session.meta',
        'data': {
          'session': {'id': 'sess-1', 'title': 'Recovered', 'status': 'idle'},
        },
      }));
      await Future<void>.delayed(Duration.zero);

      expect(client.state.sessionMeta?.title, 'Recovered');
      await client.dispose();
    });

    test('unexpected WS close during active turn settles busy state and surfaces error', () async {
      final conn = _FakeWsConnection();
      var disconnectedCount = 0;
      final client = SessionWsClient(
        profile: _profile(),
        sessionId: 'sess-1',
        clientId: 'client-1',
        connector: _FakeWsConnector(conn),
        onDisconnected: () => disconnectedCount++,
      );
      await client.connect();

      // Put session into running + streaming state
      conn.incomingCtrl.add(jsonEncode({
        'type': 'event',
        'event': 'session.meta',
        'data': {
          'session': {'id': 'sess-1', 'title': 'Active', 'status': 'running'},
        },
      }));
      conn.incomingCtrl.add(jsonEncode({
        'type': 'event',
        'event': 'model_observation',
        'data': {'phase': 'text_delta', 'attempt_id': 'a1', 'text': 'Working'},
      }));
      await Future<void>.delayed(Duration.zero);
      expect(client.state.hasActiveTurn, isTrue);

      // Simulate unexpected socket error + close
      conn.incomingCtrl.addError(const SocketException('Connection reset by peer'));
      await Future<void>.delayed(Duration.zero);

      expect(client.state.hasActiveTurn, isFalse);
      expect(client.state.sessionMeta!.isRunning, isFalse);
      expect(client.state.streamingPreview.isEmpty, isTrue);
      expect(client.state.lastError, contains('Connection reset by peer'));
      expect(disconnectedCount, greaterThanOrEqualTo(1));

      // clearLastError clears banner state cleanly
      client.clearLastError();
      expect(client.state.lastError, isNull);
      await client.dispose();
    });
  });

  group('GlobalWsClient & AndroidSandboxHost fault reporting', () {
    test('GlobalWsClient reports malformed frames and error frames without crashing', () async {
      final conn = _FakeWsConnection();
      final errors = <String>[];
      var sessionsChanged = 0;
      final client = GlobalWsClient(
        profile: _profile(),
        connector: _FakeWsConnector(conn),
        onError: errors.add,
        onSessionsChanged: () => sessionsChanged++,
      );
      await client.connect();

      conn.incomingCtrl.add('<<<not-json>>>');
      conn.incomingCtrl.add(jsonEncode({
        'type': 'error',
        'error': {'code': 'protocol', 'message': 'Global stream fault'},
      }));
      conn.incomingCtrl.add(jsonEncode({
        'type': 'event',
        'event': 'sessions.changed',
      }));
      await Future<void>.delayed(Duration.zero);

      expect(errors.length, 2);
      expect(errors[0], contains('Malformed global WebSocket frame'));
      expect(errors[1], 'Global stream fault');
      expect(sessionsChanged, 1);
      await client.dispose();
    });

    test('AndroidSandboxHost replies with structured Err on unknown method, malformed method, and unknown kind', () async {
      final tempDir = await Directory.systemTemp.createTemp('mc_host_v0625_');
      addTearDown(() async {
        if (tempDir.existsSync()) tempDir.deleteSync(recursive: true);
      });
      final diagnostics = <String>[];
      final host = AndroidSandboxHost(
        browserId: 'browser-1',
        workspaceId: 'ws-1',
        baseDir: tempDir,
        onDiagnostic: diagnostics.add,
      );
      final replies = <Map<String, dynamic>>[];
      Future<void> send(Map<String, dynamic> frame) async => replies.add(frame);
      const scope = <String, dynamic>{'conversation_id': 'c1'};

      // 1. Unknown method
      await host.handle(
        {
          'kind': 'request',
          'lease_generation': host.lease,
          'request_id': 'req-unknown',
          'operation_id': 'op-1',
          'method': {'method': 'future_v99_tool', 'params': <String, dynamic>{}},
        },
        scope,
        send,
      );
      expect(replies.length, 1);
      expect(replies[0]['request_id'], 'req-unknown');
      expect(replies[0]['result']['Err']['code'], 'unsupported_method');

      // 2. Malformed non-Map method
      await host.handle(
        {
          'kind': 'request',
          'lease_generation': host.lease,
          'request_id': 'req-bad-method',
          'operation_id': 'op-2',
          'method': 'not-an-object',
        },
        scope,
        send,
      );
      expect(replies.length, 2);
      expect(replies[1]['request_id'], 'req-bad-method');
      expect(replies[1]['result']['Err']['code'], 'invalid_request');

      // 3. Unknown frame kind carrying request_id
      await host.handle(
        {
          'kind': 'mystery_frame',
          'lease_generation': host.lease,
          'request_id': 'req-mystery',
          'operation_id': 'op-3',
        },
        scope,
        send,
      );
      expect(replies.length, 3);
      expect(replies[2]['request_id'], 'req-mystery');
      expect(replies[2]['result']['Err']['code'], 'unsupported_method');
      expect(diagnostics.length, greaterThanOrEqualTo(3));

      await host.close();
    });
  });
}
