import 'dart:async';
import 'dart:convert';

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
  void sendText(String data) => sent.add(data);

  @override
  Future<void> close([int? code, String? reason]) async {
    closed = true;
    if (!incomingCtrl.isClosed) await incomingCtrl.close();
  }
}

class _FakeWsConnector implements WsConnector {
  _FakeWsConnector(this.conn);
  final _FakeWsConnection conn;

  @override
  Future<WsConnection> connect(Uri uri, {required Map<String, String> headers}) async => conn;
}

class _FaultingBackend implements AndroidHostBackend {
  HostFault? nextFault;
  Object? nextError;

  @override
  Future<Map<String, dynamic>> prepareWorkspace({
    required String profileId,
    required String ownerId,
    required String workspaceId,
  }) async =>
      const {'workspaceRoot': '/workspace', 'ready': true};

  @override
  Future<List<Map<String, dynamic>>> handleHostFrame({
    required String profileId,
    required String ownerId,
    required String workspaceId,
    required String leaseGeneration,
    required Map<String, dynamic> scope,
    required Map<String, dynamic> frame,
  }) async {
    if (nextFault != null) throw nextFault!;
    if (nextError != null) throw nextError!;
    return const [];
  }

  @override
  Future<bool> cancelExecution({
    required String profileId,
    required String ownerId,
    required String workspaceId,
    int? handle,
    String? operationId,
  }) async =>
      true;

  @override
  Future<void> closeWorkspace({
    required String profileId,
    required String ownerId,
    required String workspaceId,
  }) async {}

  @override
  Future<Map<String, dynamic>> probeIsolation() async => const {};
}

ServerProfile _profile() => const ServerProfile(
      id: 'srv-1',
      label: 'Local',
      serverUrl: 'http://127.0.0.1:4096',
      originHeader: 'http://127.0.0.1:4096',
    );

SessionTranscriptState _runningState() => SessionTranscriptState(
      sessionId: 's-1',
      sessionMeta: const NativeSession(
        id: 's-1',
        title: 'Test',
        status: 'running',
        hostFlavor: 'android_sandbox',
      ),
      streamingPreview: const LiveStreamingPreview(
        attemptId: 'a-1',
        text: 'partial',
      ),
    );

void main() {
  group('v0.6.26 version metadata', () {
    test('kAppVersion is 0.6.26', () {
      expect(kAppVersion, '0.6.26');
    });
  });

  group('SessionStateReducer diagnostics and error recovery', () {
    const reducer = SessionStateReducer();

    test('turn error settles running state and surfaces protocol message', () {
      final next = reducer.applyFrame(_runningState(), {
        'type': 'event',
        'event': 'turn',
        'data': {
          'status': 'failed',
          'error': {
            'code': 'protocol',
            'message': 'unsupported Responses stream event',
          },
        },
      });
      expect(next.sessionMeta!.isRunning, isFalse);
      expect(next.streamingPreview.isEmpty, isTrue);
      expect(next.lastError, contains('unsupported Responses stream event'));
      expect(next.lastError, contains('protocol'));
      expect(next.diagnosticEvents, isNotEmpty);
      expect(next.diagnosticEvents.last.kind, 'turn_error');
    });

    test('unknown error event settles turn and unknown benign event records diagnostic', () {
      final errNext = reducer.applyFrame(_runningState(), {
        'type': 'event',
        'event': 'vendor.stream_failed',
        'data': {'reason': 'boom'},
      });
      expect(errNext.sessionMeta!.isRunning, isFalse);
      expect(errNext.lastError, isNotNull);
      expect(errNext.diagnosticEvents.last.kind, 'unknown_event');

      final benign = reducer.applyFrame(_runningState(), {
        'type': 'event',
        'event': 'future.hint',
        'data': {'foo': 'bar'},
      });
      expect(benign.sessionMeta!.isRunning, isTrue);
      expect(benign.lastError, isNull);
      expect(benign.diagnosticEvents.last.summary, 'Unknown event: future.hint');
    });

    test('control_model failed records diagnostic without raising lastError banner', () {
      var state = reducer.applyFrame(const SessionTranscriptState(sessionId: 's-1'), {
        'type': 'event',
        'event': 'control_model',
        'data': {'call_id': 'c1', 'phase': 'started', 'kind': 'decision'},
      });
      state = reducer.applyFrame(state, {
        'type': 'event',
        'event': 'control_model',
        'data': {
          'call_id': 'c1',
          'phase': 'failed',
          'error': {'code': 'invalid_response', 'message': 'Decision model timed out'},
        },
      });
      expect(state.controlModel!.phase, 'failed');
      expect(state.lastError, isNull);
      expect(state.diagnosticEvents.last.kind, 'control_model_error');
    });

    test('known server events do not pollute unknown_event diagnostics', () {
      var state = const SessionTranscriptState(sessionId: 's-1');
      for (final name in [
        'compaction',
        'tool',
        'sessions.changed',
        'session.cleanup_failed',
        'display.unavailable',
        'child.display.available',
        'child.display.unavailable',
        'child.status',
        'child.permission.updated',
        'statistics.updated',
        'audit.available',
      ]) {
        state = reducer.applyFrame(state, {
          'type': 'event',
          'event': name,
          'data': const <String, dynamic>{},
        });
      }
      expect(state.diagnosticEvents, isEmpty);
    });

    test('top-level error frame keeps code and message', () {
      final next = reducer.applyFrame(const SessionTranscriptState(sessionId: 's-1'), {
        'type': 'error',
        'code': 'protocol_mismatch',
        'message': 'Unsupported client version',
      });
      expect(next.lastError, 'Unsupported client version (protocol_mismatch)');
      expect(next.diagnosticEvents.last.kind, 'protocol_mismatch');
    });

    test('diagnosticEvents is bounded to 50 entries', () {
      var state = const SessionTranscriptState(sessionId: 's-1');
      for (var i = 0; i < 65; i++) {
        state = reducer.applyFrame(state, {
          'type': 'event',
          'event': 'unknown_$i',
          'data': const <String, dynamic>{},
        });
      }
      expect(state.diagnosticEvents.length, 50);
      expect(state.diagnosticEvents.last.summary, 'Unknown event: unknown_64');
    });
  });

  group('SessionWsClient & GlobalWsClient fault reporting', () {
    test('SessionWsClient reports malformed frames and idle disconnects', () async {
      final conn = _FakeWsConnection();
      final client = SessionWsClient(
        profile: _profile(),
        sessionId: 's-1',
        clientId: 'c-1',
        connector: _FakeWsConnector(conn),
      );
      await client.connect();

      conn.incomingCtrl.add('<<<not-json>>>');
      await Future<void>.delayed(Duration.zero);
      expect(client.state.lastError, contains('Malformed session WebSocket frame'));

      client.clearLastError();
      expect(client.state.lastError, isNull);

      conn.incomingCtrl.addError(Exception('Connection reset by peer'));
      await Future<void>.delayed(Duration.zero);
      expect(client.state.lastError, contains('Connection reset by peer'));
      expect(client.state.diagnosticEvents.last.kind, 'transport_error');
      await client.dispose();
    });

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

    test('AndroidSandboxHost forwards HostFault and unexpected errors to onDiagnostic', () async {
      final backend = _FaultingBackend();
      final diagnostics = <String>[];
      final host = AndroidSandboxHost(
        profileId: 'p-1',
        ownerId: 'u-1',
        hostId: 'h-1',
        workspaceId: 'w-1',
        backend: backend,
        onDiagnostic: diagnostics.add,
      );
      final replies = <Map<String, dynamic>>[];
      const scope = <String, dynamic>{'conversation_id': 'c1'};

      backend.nextFault = HostFault('unsupported_method', 'future_tool');
      await host.handle(
        {
          'kind': 'request',
          'lease_generation': host.lease,
          'request_id': 'r1',
          'operation_id': 'op1',
          'method': {'method': 'future_tool'},
        },
        scope,
        (f) async => replies.add(f),
      );
      expect(replies.last['result']['Err']['code'], 'unsupported_method');
      expect(diagnostics.last, contains('Unsupported sandbox host method'));

      backend.nextFault = null;
      backend.nextError = StateError('native boom');
      await host.handle(
        {
          'kind': 'request',
          'lease_generation': host.lease,
          'request_id': 'r2',
          'operation_id': 'op2',
          'method': {'method': 'stat'},
        },
        scope,
        (f) async => replies.add(f),
      );
      expect(replies.last['result']['Err']['code'], 'io');
      expect(diagnostics.last, contains('native boom'));
      await host.close();
    });
  });
}
