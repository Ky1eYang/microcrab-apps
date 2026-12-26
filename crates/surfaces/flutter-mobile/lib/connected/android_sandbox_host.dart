import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:crypto/crypto.dart';
import 'package:flutter/services.dart';
import 'package:path_provider/path_provider.dart';

import 'models.dart';

/// Sends one `conversation_host` lane frame body (never wrapped in `wire.part`).
typedef HostFrameSender = Future<void> Function(Map<String, dynamic> frame);

const int kHostChunkBytes = 16384;
const int kHostFrameBytes = 131072;
const String kAndroidHostChannelName = 'com.microcrab/android_host';
const String kAndroidSandboxFlavor = 'android_sandbox';

class HostFault implements Exception {
  HostFault(this.code, this.message);
  final String code;
  final String message;
  Map<String, dynamic> toJson() => {'code': code, 'message': _bounded(message)};
  @override
  String toString() => 'HostFault($code): $message';
}

String _bounded(String message) =>
    message.length > 2048 ? message.substring(0, 2048) : message;

String sha256Hex(List<int> bytes) => sha256.convert(bytes).toString();

/// Resolves the app-private base directory (`getApplicationSupportDirectory()`),
/// falling back to a temp directory when the plugin is unavailable (tests).
Future<Directory> defaultSandboxBaseDir() async {
  if (Platform.environment.containsKey('FLUTTER_TEST')) {
    return Directory('${Directory.systemTemp.path}/microcrab-mobile-test');
  }
  try {
    return await getApplicationSupportDirectory();
  } catch (_) {
    return Directory('${Directory.systemTemp.path}/microcrab-mobile');
  }
}

/// Persistent sandbox identity strictly scoped by `(profileId, ownerId)`.
///
/// Prevents cross-profile and cross-account sharing of `host_id` or
/// `conversation_id -> workspace_id` mappings on the same device.
class SandboxIdentityStore {
  SandboxIdentityStore(
    this.baseDir, {
    required this.profileId,
    required this.ownerId,
  });

  final Directory baseDir;
  final String profileId;
  final String ownerId;

  String get _scopeKey =>
      sha256Hex(utf8.encode('$profileId\u0000$ownerId')).substring(0, 24);

  File get _file => File('${baseDir.path}/sandbox-identity-$_scopeKey.json');

  Future<Map<String, dynamic>> _read() async {
    try {
      if (!_file.existsSync()) return <String, dynamic>{};
      final decoded = jsonDecode(_file.readAsStringSync());
      return decoded is Map<String, dynamic> ? decoded : <String, dynamic>{};
    } catch (_) {
      return <String, dynamic>{};
    }
  }

  Future<void> _write(Map<String, dynamic> data) async {
    baseDir.createSync(recursive: true);
    final tmp = File('${_file.path}.tmp');
    tmp.writeAsStringSync(jsonEncode(data), flush: true);
    tmp.renameSync(_file.path);
  }

  /// Stable host UUID scoped to this `(profileId, ownerId)`.
  Future<String> hostId() async {
    final data = await _read();
    final existing = data['host_id'];
    if (existing is String && existing.isNotEmpty) return existing;
    final fresh = generateUuidV4();
    data['host_id'] = fresh;
    await _write(data);
    return fresh;
  }

  /// Returns the mapped `workspace_id` for [conversationId] in this scope.
  Future<String?> workspaceFor(String conversationId) async {
    final map = (await _read())['workspaces'];
    if (map is Map && map[conversationId] is String) {
      return map[conversationId] as String;
    }
    return null;
  }

  Future<void> remember(String conversationId, String workspaceId) async {
    final data = await _read();
    final map = data['workspaces'] is Map
        ? Map<String, dynamic>.from(data['workspaces'] as Map)
        : <String, dynamic>{};
    map[conversationId] = workspaceId;
    data['workspaces'] = map;
    await _write(data);
  }
}

/// Native backend abstraction for the isolated Android L2 Host
/// (`AndroidHostSupervisor` + `IsolatedL2Service`).
///
/// All workspace file I/O, command execution, cancellation, process-tree
/// cleanup, and durable operation receipts live inside the native backend —
/// never inside Dart via `Process.start('/system/bin/sh')`.
abstract class AndroidHostBackend {
  Future<Map<String, dynamic>> prepareWorkspace({
    required String profileId,
    required String ownerId,
    required String workspaceId,
  });

  /// Processes one `conversation_host` lane frame and returns plain reply
  /// frames to send directly without `wire.part` fragmentation.
  Future<List<Map<String, dynamic>>> handleHostFrame({
    required String profileId,
    required String ownerId,
    required String workspaceId,
    required String leaseGeneration,
    required Map<String, dynamic> scope,
    required Map<String, dynamic> frame,
  });

  Future<bool> cancelExecution({
    required String profileId,
    required String ownerId,
    required String workspaceId,
    int? handle,
    String? operationId,
  });

  Future<void> closeWorkspace({
    required String profileId,
    required String ownerId,
    required String workspaceId,
  });

  Future<Map<String, dynamic>> probeIsolation();
}

/// `MethodChannel`-backed bridge to Kotlin `AndroidHostChannelHandler`.
class MethodChannelAndroidHostBackend implements AndroidHostBackend {
  MethodChannelAndroidHostBackend({
    MethodChannel? channel,
  }) : _channel = channel ?? const MethodChannel(kAndroidHostChannelName);

  final MethodChannel _channel;

  Map<String, dynamic> _asMap(Object? raw) {
    if (raw is Map) return Map<String, dynamic>.from(raw);
    return <String, dynamic>{};
  }

  @override
  Future<Map<String, dynamic>> prepareWorkspace({
    required String profileId,
    required String ownerId,
    required String workspaceId,
  }) async {
    final result = await _channel.invokeMethod<Object?>(
      'prepareWorkspace',
      <String, dynamic>{
        'profileId': profileId,
        'ownerId': ownerId,
        'workspaceId': workspaceId,
      },
    );
    return _asMap(result);
  }

  @override
  Future<List<Map<String, dynamic>>> handleHostFrame({
    required String profileId,
    required String ownerId,
    required String workspaceId,
    required String leaseGeneration,
    required Map<String, dynamic> scope,
    required Map<String, dynamic> frame,
  }) async {
    final result = await _channel.invokeMethod<Object?>(
      'handleHostFrame',
      <String, dynamic>{
        'profileId': profileId,
        'ownerId': ownerId,
        'workspaceId': workspaceId,
        'leaseGeneration': leaseGeneration,
        'scope': scope,
        'frame': frame,
      },
    );
    if (result is List) {
      return result
          .whereType<Map>()
          .map((item) => Map<String, dynamic>.from(item))
          .toList();
    }
    return const <Map<String, dynamic>>[];
  }

  @override
  Future<bool> cancelExecution({
    required String profileId,
    required String ownerId,
    required String workspaceId,
    int? handle,
    String? operationId,
  }) async {
    final args = <String, dynamic>{
      'profileId': profileId,
      'ownerId': ownerId,
      'workspaceId': workspaceId,
      'handle': ?handle,
      'operationId': ?operationId,
    };
    final result = await _channel.invokeMethod<Object?>('cancelExecution', args);
    final map = _asMap(result);
    return map['cancelled'] == true;
  }

  @override
  Future<void> closeWorkspace({
    required String profileId,
    required String ownerId,
    required String workspaceId,
  }) async {
    await _channel.invokeMethod<Object?>(
      'closeWorkspace',
      <String, dynamic>{
        'profileId': profileId,
        'ownerId': ownerId,
        'workspaceId': workspaceId,
      },
    );
  }

  @override
  Future<Map<String, dynamic>> probeIsolation() async {
    final result = await _channel.invokeMethod<Object?>(
      'probeIsolation',
      const <String, dynamic>{},
    );
    return _asMap(result);
  }
}

/// Conversation host proxy speaking the `conversation_host` v2 protocol for
/// `android_sandbox` conversations.
///
/// Delegates execution, workspace operations, cancellation, process-tree
/// cleanup, and durable receipts to [backend] (`IsolatedL2Service` on Android).
class AndroidSandboxHost {
  AndroidSandboxHost({
    required this.profileId,
    required this.ownerId,
    required this.hostId,
    required this.workspaceId,
    AndroidHostBackend? backend,
    this.onDiagnostic,
  })  : backend = backend ?? MethodChannelAndroidHostBackend(),
        lease = generateUuidV4(),
        bridgeInstanceId = generateUuidV4();

  final String profileId;
  final String ownerId;
  final String hostId;
  final String workspaceId;
  final AndroidHostBackend backend;
  final void Function(String message)? onDiagnostic;
  final String lease;
  final String bridgeInstanceId;

  bool closed = false;
  String _workspaceRoot = '/workspace';

  String get workspaceRoot => _workspaceRoot;

  Future<void> prepare() async {
    final result = await backend.prepareWorkspace(
      profileId: profileId,
      ownerId: ownerId,
      workspaceId: workspaceId,
    );
    final root = result['workspaceRoot']?.toString();
    if (root != null && root.isNotEmpty) {
      _workspaceRoot = root;
    }
  }

  Map<String, dynamic> descriptor() {
    final capabilities = <String>[
      'read',
      'write',
      'file_mutation',
      'read_file',
      'cache_point',
      'shell',
      'process',
    ]..sort();
    final primitives = <String>[
      'file_mutation',
      'filesystem.stat',
      'process.spawn',
      'process.status',
      'process.wait',
      'process.watch',
      'process.kill-tree',
      'process.stdout',
      'process.stderr',
      'process.release',
      'shell.launch',
      'shell.capture-status',
      'shell.read',
      'shell.drain',
    ]..sort();
    final descriptor = <String, dynamic>{
      'protocol_version': 2,
      'host_id': hostId,
      'workspace_id': workspaceId,
      'bridge_instance_id': '',
      'workspace_root': '/workspace',
      'platform': 'android',
      'info': <String, dynamic>{
        'os_family': 'unix',
        'os': 'android',
        'arch': 'native',
        'shell': 'android-isolated-l2',
        'path_separator': '/',
        'newline': '\n',
        'capabilities': capabilities,
        'description':
            'This Host runs inside the isolated Android L2 sandbox service. '
            'Workspace files and execution are enforced by the native host boundary.',
      },
      'tool_capabilities': List<String>.from(capabilities),
      'supported_primitives': primitives,
      'descriptor_digest': '',
    };
    descriptor['descriptor_digest'] = descriptorFingerprint(descriptor);
    descriptor['bridge_instance_id'] = bridgeInstanceId;
    return descriptor;
  }

  /// Mirrors Rust `descriptor_fingerprint` in `crates/hosts/protocol/src/digest.rs`:
  /// clears `descriptor_digest` and `bridge_instance_id`, sorts both capability
  /// lists, and computes SHA-256 of the canonical JSON bytes.
  static String descriptorFingerprint(Map<String, dynamic> descriptor) {
    final copy = jsonDecode(jsonEncode(descriptor)) as Map<String, dynamic>;
    copy['descriptor_digest'] = '';
    copy['bridge_instance_id'] = '';
    for (final key in ['tool_capabilities', 'supported_primitives']) {
      final list = copy[key];
      if (list is List) {
        copy[key] = list.map((e) => e.toString()).toList()..sort();
      }
    }
    return sha256Hex(utf8.encode(jsonEncode(copy)));
  }

  /// Normalizes [input] to an absolute virtual `/workspace/...` path.
  static String virtualPath(dynamic input) {
    if (input is! String ||
        input.isEmpty ||
        input.contains('\u0000') ||
        input.length > 4096) {
      throw HostFault('invalid_request', 'Invalid workspace path');
    }
    final path = input.startsWith('/') ? input : '/workspace/$input';
    final parts = <String>[];
    for (final part in path.split('/')) {
      if (part.isEmpty || part == '.') continue;
      if (part == '..') {
        if (parts.length <= 1) {
          throw HostFault('denied', 'Path leaves workspace');
        }
        parts.removeLast();
      } else {
        parts.add(part);
      }
    }
    if (parts.isEmpty || parts.first != 'workspace') {
      throw HostFault('denied', 'Path leaves workspace');
    }
    return '/${parts.join('/')}';
  }

  static bool sameScope(dynamic a, dynamic b) =>
      a is Map &&
      b is Map &&
      a['scope_version'] == 3 &&
      b['scope_version'] == 3 &&
      a['scope_kind'] == 'conversation' &&
      b['scope_kind'] == 'conversation' &&
      a['binding_id'] == b['binding_id'] &&
      a['backend_id'] == b['backend_id'] &&
      a['conversation_id'] == b['conversation_id'];

  /// Handles one incoming `conversation_host` lane frame by forwarding to the
  /// native [backend]. Propagates `kind == 'cancel'` frames explicitly.
  Future<void> handle(
    Map<String, dynamic> frame,
    Map<String, dynamic> scope,
    HostFrameSender send,
  ) async {
    if (closed) return;
    final kind = frame['kind']?.toString();

    if (kind == 'cancel') {
      final rawHandle = frame['handle'];
      final handle = rawHandle is int
          ? rawHandle
          : (rawHandle is num ? rawHandle.toInt() : null);
      final operationId = frame['operation_id']?.toString();
      await backend.cancelExecution(
        profileId: profileId,
        ownerId: ownerId,
        workspaceId: workspaceId,
        handle: handle,
        operationId: (operationId != null && operationId.isNotEmpty)
            ? operationId
            : null,
      );
      return;
    }

    if (frame['lease_generation'] != lease) {
      if (kind == 'request') {
        await send({
          'kind': 'response',
          'request_id': frame['request_id'],
          'operation_id': frame['operation_id'],
          'result': {
            'Err': {'code': 'denied', 'message': 'Sandbox Host lease changed'},
          },
        });
      }
      return;
    }

    try {
      final replies = await backend.handleHostFrame(
        profileId: profileId,
        ownerId: ownerId,
        workspaceId: workspaceId,
        leaseGeneration: lease,
        scope: scope,
        frame: frame,
      );
      for (final reply in replies) {
        await send(reply);
      }
    } on HostFault catch (e) {
      if (e.code == 'unsupported_method') {
        onDiagnostic?.call('Unsupported sandbox host method: ${e.message}');
      }
      if (kind == 'request') {
        await send({
          'kind': 'response',
          'request_id': frame['request_id'],
          'operation_id': frame['operation_id'],
          'result': {'Err': e.toJson()},
        });
      }
    } catch (e) {
      final msg = _bounded(e.toString());
      onDiagnostic?.call('Sandbox host error: $msg');
      if (kind == 'request') {
        await send({
          'kind': 'response',
          'request_id': frame['request_id'],
          'operation_id': frame['operation_id'],
          'result': {
            'Err': {'code': 'io', 'message': msg},
          },
        });
      }
    }
  }

  Future<void> close() async {
    if (closed) return;
    closed = true;
    await backend.closeWorkspace(
      profileId: profileId,
      ownerId: ownerId,
      workspaceId: workspaceId,
    );
  }
}
