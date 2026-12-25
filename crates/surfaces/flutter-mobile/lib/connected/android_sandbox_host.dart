import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:crypto/crypto.dart';
import 'package:path_provider/path_provider.dart';

import 'models.dart';

/// Sends one `conversation_host` lane frame body (never wrapped in `wire.part`).
typedef HostFrameSender = Future<void> Function(Map<String, dynamic> frame);

const int kHostChunkBytes = 16384;
const int kHostFrameBytes = 131072;
const int _maxFileBytes = 20 * 1024 * 1024;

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

/// Persistent per-device sandbox identity: one stable `browser_id` and a
/// `conversation_id -> workspace_id` map for sandboxes created on this device.
class SandboxIdentityStore {
  SandboxIdentityStore(this.baseDir);
  final Directory baseDir;

  File get _file => File('${baseDir.path}/sandbox-identity.json');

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

  Future<String> browserId() async {
    final data = await _read();
    final existing = data['browser_id'];
    if (existing is String && existing.isNotEmpty) return existing;
    final fresh = generateUuidV4();
    data['browser_id'] = fresh;
    await _write(data);
    return fresh;
  }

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

class _Proc {
  _Proc(this.handle, this.process, this.outputLimit, this.rawStreams);
  final int handle;
  final Process process;
  final int outputLimit;
  final bool rawStreams;
  String state = 'running';
  int? code;
  String? signal;
  String? reason;
  int revision = 1;
  final DateTime started = DateTime.now();
  final List<int> stdoutBytes = [];
  final List<int> stderrBytes = [];
  final List<_Line> lines = [];
  int nextLine = 1;
  int capturedBytes = 0;
  _Pos cursor = const _Pos(1, 0);
  bool truncated = false;
  bool stdoutOpened = false;
  bool stderrOpened = false;
  final Completer<void> done = Completer<void>();
}

class _Line {
  _Line(this.number, this.channel);
  final int number;
  final String channel;
  final List<int> bytes = [];
  bool complete = false;
}

class _Pos {
  const _Pos(this.line, this.column);
  final int line;
  final int column;
  Map<String, dynamic> toJson() => {'line': line, 'column': column};
}

/// A lightweight conversation host confined to the Android APK private
/// directory (`<appPrivateDir>/sandboxes/<workspaceId>`), speaking the
/// `conversation_host` v2 protocol used by Browser Sandbox conversations.
class AndroidSandboxHost {
  AndroidSandboxHost({
    required this.browserId,
    required this.workspaceId,
    required this.baseDir,
    this.onDiagnostic,
  }) : lease = generateUuidV4(),
       bridgeInstanceId = generateUuidV4();

  final String browserId;
  final String workspaceId;
  final Directory baseDir;
  final String lease;
  final String bridgeInstanceId;
  final void Function(String message)? onDiagnostic;

  final Map<int, _Proc> _procs = {};
  int _nextHandle = 0;
  final Map<String, Map<String, dynamic>> _receipts = {};
  bool _receiptsLoaded = false;
  Future<void> _lane = Future<void>.value();
  bool closed = false;

  static final bool _isAndroid = Platform.isAndroid;
  static String get shellPath => _isAndroid ? '/system/bin/sh' : '/bin/sh';

  Directory get root => Directory('${baseDir.path}/sandboxes/$workspaceId');
  Directory get _meta => Directory('${baseDir.path}/sandbox-meta/$workspaceId');
  File get _receiptFile => File('${_meta.path}/receipts.json');

  Future<void> prepare() async {
    root.createSync(recursive: true);
    Directory('${root.path}/tmp').createSync(recursive: true);
    _meta.createSync(recursive: true);
    await _loadReceipts();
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
      'host_id': browserId,
      'workspace_id': workspaceId,
      'bridge_instance_id': '',
      'workspace_root': '/workspace',
      'platform': _isAndroid ? 'android' : Platform.operatingSystem,
      'info': <String, dynamic>{
        'os_family': 'unix',
        'os': _isAndroid ? 'android' : Platform.operatingSystem,
        'arch': 'native',
        'shell': shellPath,
        'path_separator': '/',
        'newline': '\n',
        'capabilities': capabilities,
        'description':
            'This Host runs inside the mobile app private sandbox (Android APK sandbox). '
            'Workspace files live in app-private storage; commands run with the system shell.',
      },
      'tool_capabilities': List<String>.from(capabilities),
      'supported_primitives': primitives,
      'descriptor_digest': '',
    };
    descriptor['descriptor_digest'] = descriptorFingerprint(descriptor);
    descriptor['bridge_instance_id'] = bridgeInstanceId;
    return descriptor;
  }

  /// Mirrors Rust `descriptor_fingerprint`: clears `descriptor_digest` and
  /// `bridge_instance_id`, sorts both capability lists, SHA-256 of serde JSON.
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

  Future<String> _rootCanonical() async {
    await root.create(recursive: true);
    return root.resolveSymbolicLinks();
  }

  /// Normalizes [input] to an absolute virtual `/workspace/...` path.
  static String virtualPath(dynamic input) {
    if (input is! String || input.isEmpty || input.contains('\u0000') || input.length > 4096) {
      throw HostFault('invalid_request', 'Invalid workspace path');
    }
    final path = input.startsWith('/') ? input : '/workspace/$input';
    final parts = <String>[];
    for (final part in path.split('/')) {
      if (part.isEmpty || part == '.') continue;
      if (part == '..') {
        if (parts.length <= 1) throw HostFault('denied', 'Path leaves workspace');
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

  /// Maps a virtual path to a real path and verifies canonical containment,
  /// including symlink resolution of the deepest existing ancestor.
  Future<String> realPath(dynamic input) async {
    final virt = virtualPath(input);
    final rel = virt == '/workspace' ? '' : virt.substring('/workspace/'.length);
    final rootReal = await _rootCanonical();
    final candidate = rel.isEmpty ? root.path : '${root.path}/$rel';
    var probe = candidate;
    final tail = <String>[];
    while (true) {
      final type = await FileSystemEntity.type(probe, followLinks: false);
      if (type != FileSystemEntityType.notFound) break;
      final idx = probe.lastIndexOf('/');
      if (idx <= 0) break;
      tail.insert(0, probe.substring(idx + 1));
      probe = probe.substring(0, idx);
    }
    String resolvedProbe;
    try {
      resolvedProbe = await Link(probe).resolveSymbolicLinks();
    } catch (_) {
      throw HostFault('denied', 'Path cannot be resolved inside the sandbox');
    }
    final resolved = tail.isEmpty ? resolvedProbe : '$resolvedProbe/${tail.join('/')}';
    if (resolved != rootReal && !resolved.startsWith('$rootReal/')) {
      throw HostFault('denied', 'Path escapes the sandbox');
    }
    if (await FileSystemEntity.type(candidate, followLinks: false) == FileSystemEntityType.link) {
      String target;
      try {
        target = await Link(candidate).resolveSymbolicLinks();
      } catch (_) {
        target = '';
      }
      if (target.isEmpty || (target != rootReal && !target.startsWith('$rootReal/'))) {
        throw HostFault('denied', 'Symlink escapes the sandbox');
      }
    }
    return candidate;
  }

  String _relative(String virt) =>
      virt == '/workspace' ? '.' : virt.substring('/workspace/'.length);

  Future<void> _loadReceipts() async {
    if (_receiptsLoaded) return;
    _receiptsLoaded = true;
    try {
      if (_receiptFile.existsSync()) {
        final decoded = jsonDecode(_receiptFile.readAsStringSync());
        if (decoded is Map) {
          decoded.forEach((k, v) {
            if (v is Map) _receipts[k.toString()] = Map<String, dynamic>.from(v);
          });
        }
      }
    } catch (_) {}
  }

  Future<void> _saveReceipts() async {
    await _meta.create(recursive: true);
    final tmp = File('${_receiptFile.path}.tmp');
    await tmp.writeAsString(jsonEncode(_receipts), flush: true);
    await tmp.rename(_receiptFile.path);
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

  static bool _mutation(String method) => const [
        'write',
        'mutate',
        'process_spawn',
        'shell_launch',
        'process_kill',
        'process_release',
        'shell_drain',
      ].contains(method);

  static String _stateOf(Map<String, dynamic> receipt) =>
      (receipt['state'] is Map ? (receipt['state'] as Map)['state'] : '').toString();

  /// Handles one incoming `conversation_host` frame. [scope] is the binding scope.
  Future<void> handle(
    Map<String, dynamic> frame,
    Map<String, dynamic> scope,
    HostFrameSender send,
  ) async {
    if (closed) return;
    final kind = frame['kind'];
    if (frame['lease_generation'] != lease && kind != 'cancel') {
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
    if (kind == 'ping') {
      await send({'kind': 'pong', 'lease_generation': lease});
      return;
    }
    if (kind == 'cancel') return;
    final operation = frame['operation_id']?.toString() ?? '';
    if (kind != 'status' && kind != 'request') {
      final msg = 'Unsupported conversation_host frame kind: $kind';
      onDiagnostic?.call(msg);
      if (frame['request_id'] != null) {
        await send({
          'kind': 'response',
          'request_id': frame['request_id'],
          'operation_id': operation,
          'result': {
            'Err': {'code': 'unsupported_method', 'message': msg},
          },
        });
      }
      return;
    }
    try {
      await prepare();
    } catch (e) {
      final msg = _bounded('Sandbox prepare failed: $e');
      onDiagnostic?.call(msg);
      if (kind == 'request') {
        await send({
          'kind': 'response',
          'request_id': frame['request_id'],
          'operation_id': operation,
          'result': {
            'Err': {'code': 'internal_error', 'message': msg},
          },
        });
      }
      return;
    }
    if (kind == 'status') {
      final receipt = _receipts[operation];
      await send({
        'kind': 'receipt',
        'request_id': frame['request_id'],
        'receipt': receipt != null && sameScope(receipt['scope'], scope) ? receipt : null,
      });
      return;
    }
    final method = frame['method'];
    if (method is! Map) {
      const msg = 'Malformed conversation_host request: method must be an object';
      onDiagnostic?.call(msg);
      await send({
        'kind': 'response',
        'request_id': frame['request_id'],
        'operation_id': operation,
        'result': {
          'Err': {'code': 'invalid_request', 'message': msg},
        },
      });
      return;
    }
    final request = Map<String, dynamic>.from(method);
    final name = request['method']?.toString() ?? '';

    Map<String, dynamic> result;
    try {
      if (name == 'recovery') {
        result = {
          'Ok': _receipts.values.where((r) => sameScope(r['scope'], scope)).toList(),
        };
      } else if (name == 'settle_unknown') {
        result = {'Ok': await _settleUnknown(_params(request), scope)};
      } else if (_mutation(name)) {
        result = await _serialized(() => _runMutation(name, request, operation, scope));
      } else {
        result = {'Ok': await execute(name, _params(request))};
      }
    } on HostFault catch (e) {
      if (e.code == 'unsupported_method') {
        onDiagnostic?.call('Unsupported sandbox host method "$name": ${e.message}');
      }
      result = {'Err': e.toJson()};
    } catch (e) {
      final msg = _bounded(e.toString());
      onDiagnostic?.call('Sandbox host error in "$name": $msg');
      result = {
        'Err': {'code': 'internal_error', 'message': msg},
      };
    }

    final ok = result.containsKey('Ok') ? result['Ok'] : null;
    final raw = name == 'read_file' && result.containsKey('Ok') ? List<int>.from(ok as List) : null;
    final bytes = raw ?? (result.containsKey('Ok') ? utf8.encode(jsonEncode(ok)) : <int>[]);
    if (result.containsKey('Ok') && (raw != null || bytes.length > kHostFrameBytes ~/ 2)) {
      final transferId = generateUuidV4();
      await send({
        'kind': 'response',
        'request_id': frame['request_id'],
        'operation_id': operation,
        'result': {
          'Ok': {
            'transfer_id': transferId,
            'byte_length': bytes.length,
            'sha256': sha256Hex(bytes),
            'kind': raw != null ? 'bytes' : 'json',
          },
        },
      });
      for (var offset = 0, sequence = 0;
          offset < bytes.length || sequence == 0;
          offset += kHostChunkBytes, sequence++) {
        final end = (offset + kHostChunkBytes) < bytes.length ? offset + kHostChunkBytes : bytes.length;
        await send({
          'kind': 'transfer_chunk',
          'transfer_id': transferId,
          'sequence': sequence,
          'data': bytes.sublist(offset, end),
          'eof': end >= bytes.length,
        });
      }
      return;
    }
    await send({
      'kind': 'response',
      'request_id': frame['request_id'],
      'operation_id': operation,
      'result': result,
    });
  }

  static Map<String, dynamic> _params(Map<String, dynamic> request) {
    final p = request['params'];
    return p is Map ? Map<String, dynamic>.from(p) : <String, dynamic>{};
  }

  Future<T> _serialized<T>(Future<T> Function() action) {
    final completer = Completer<T>();
    _lane = _lane.then((_) async {
      try {
        completer.complete(await action());
      } catch (e, st) {
        completer.completeError(e, st);
      }
    });
    return completer.future;
  }

  Future<Map<String, dynamic>> _runMutation(
    String name,
    Map<String, dynamic> request,
    String operation,
    Map<String, dynamic> scope,
  ) async {
    if (operation.isEmpty || operation.length > 256) {
      throw HostFault('invalid_request', 'Mutation requires a bounded operation identity');
    }
    final hash = sha256Hex(utf8.encode(jsonEncode(request)));
    final old = _receipts[operation];
    if (old != null) {
      if (old['payload_digest'] != hash || !sameScope(old['scope'], scope)) {
        throw HostFault('operation_conflict', 'Operation identity changed');
      }
      if (_stateOf(old) != 'completed') {
        throw HostFault('outcome_unknown', 'Original sandbox effect requires reconciliation');
      }
      final stored = (old['state'] as Map)['result'];
      return stored is Map ? Map<String, dynamic>.from(stored) : {'Ok': stored};
    }
    final consumption = name == 'shell_drain' ? 'shell:${_handleOf(_params(request)['handle'])}' : null;
    final unresolved = _receipts.values.any((r) =>
        sameScope(r['scope'], scope) &&
        (_stateOf(r) == 'intent' || _stateOf(r) == 'indeterminate') &&
        (r['consumption_key'] == null || r['consumption_key'] == consumption));
    if (unresolved) {
      throw HostFault('outcome_unknown', 'Unresolved sandbox effect fences new mutations');
    }
    final receipt = <String, dynamic>{
      'operation_id': operation,
      'payload_digest': hash,
      'scope': scope,
      'state': {'state': 'intent'},
      'consumption_key': ?consumption,
    };
    _receipts[operation] = receipt;
    await _saveReceipts();
    Map<String, dynamic> outcome;
    try {
      outcome = {'Ok': await execute(name, _params(request))};
    } on HostFault catch (e) {
      outcome = {'Err': e.toJson()};
    } catch (e) {
      outcome = {
        'Err': {'code': 'io', 'message': _bounded(e.toString())},
      };
    }
    _receipts[operation] = {
      ...receipt,
      'state': {'state': 'completed', 'result': outcome},
    };
    await _saveReceipts();
    return outcome;
  }

  Future<Map<String, dynamic>> _settleUnknown(
    Map<String, dynamic> p,
    Map<String, dynamic> scope,
  ) async {
    final op = p['operation_id'];
    if (!sameScope(p['scope'], scope) || op is! String || op.isEmpty || op.length > 256) {
      throw HostFault('operation_conflict', 'Original operation scope changed');
    }
    final digest = p['payload_digest'];
    if (digest is! String || !RegExp(r'^[a-f0-9]{64}$').hasMatch(digest)) {
      throw HostFault('invalid_request', 'Invalid original operation digest');
    }
    var receipt = _receipts[op];
    final missing = receipt == null;
    receipt ??= {
      'operation_id': op,
      'payload_digest': digest,
      'scope': scope,
      'state': {'state': 'intent'},
    };
    if (!sameScope(receipt['scope'], scope) || receipt['payload_digest'] != digest) {
      throw HostFault('operation_conflict', 'Original operation payload or scope changed');
    }
    if (_stateOf(receipt) == 'intent' || _stateOf(receipt) == 'indeterminate') {
      receipt = {
        ...receipt,
        'state': {
          'state': 'failed_unknown',
          'result': {
            'reason': {
              'code': 'outcome_unknown',
              'message': missing
                  ? 'Original durable receipt is missing; effects may have occurred'
                  : 'Original sandbox operation has no durable outcome; effects may have occurred',
            },
            'effects_may_have_occurred': true,
          },
        },
      };
      _receipts[op] = receipt;
      await _saveReceipts();
    }
    return receipt;
  }

  static int _handleOf(dynamic h) {
    if (h is int) return h;
    if (h is num) return h.toInt();
    throw HostFault('invalid_request', 'Invalid process handle');
  }

  _Proc _proc(dynamic h) {
    final entry = _procs[_handleOf(h)];
    if (entry == null) throw HostFault('not_found', 'Process handle not found');
    return entry;
  }

  bool get _anyRunning => _procs.values.any((e) => e.state == 'running');

  Future<String?> _versionOf(String real) async {
    final f = File(real);
    if (!await f.exists()) return null;
    return sha256Hex(await f.readAsBytes());
  }

  Future<dynamic> execute(String method, Map<String, dynamic> p) async {
    switch (method) {
      case 'normalize':
        return _relative(virtualPath(p['path']));
      case 'cache_point':
        final maxBytes = p['max_bytes'];
        if (maxBytes is! int || maxBytes < 1 || maxBytes > 8388608) {
          throw HostFault('invalid_request', 'Invalid cache point byte limit');
        }
        final virt = virtualPath(p['path']);
        if (virt == '/workspace') {
          throw HostFault('unsupported', 'Workspace root is not a file cache point');
        }
        final real = await realPath(p['path']);
        final type = await FileSystemEntity.type(real);
        if (type == FileSystemEntityType.directory) {
          throw HostFault('unsupported', 'Directory cache points are unavailable');
        }
        if (type == FileSystemEntityType.notFound) {
          return {'path': _relative(virt), 'data': null, 'version': null};
        }
        final data = await File(real).readAsBytes();
        if (data.length > maxBytes) throw HostFault('limit', 'Cache point exceeds its byte limit');
        return {'path': _relative(virt), 'data': data, 'version': sha256Hex(data)};
      case 'read_file':
        final real = await realPath(p['path']);
        if (!await File(real).exists()) throw HostFault('not_found', 'File not found');
        final data = await File(real).readAsBytes();
        final max = p['max_bytes'];
        if (max is int && data.length > max) throw HostFault('limit', 'File exceeds byte limit');
        return data;
      case 'read':
        final real = await realPath(p['path']);
        if (!await File(real).exists()) throw HostFault('not_found', 'File not found');
        final data = await File(real).readAsBytes();
        final offset = p['offset_line'];
        final maxLines = p['max_lines'];
        final maxBytes = p['max_bytes'];
        if (offset is! int || offset < 1 || maxLines is! int || maxLines < 1 || maxBytes is! int || maxBytes < 1) {
          throw HostFault('invalid_request', 'Invalid text bounds');
        }
        String text;
        try {
          text = utf8.decode(data);
        } catch (_) {
          throw HostFault('invalid_request', 'File is not UTF-8 text');
        }
        final lines = RegExp(r'[^\n]*\n|[^\n]+$').allMatches(text).map((m) => m.group(0)!).toList();
        var content = '';
        var at = offset - 1;
        var count = 0;
        for (; at < lines.length && count < maxLines; at++, count++) {
          if (utf8.encode(content + lines[at]).length > maxBytes) break;
          content += lines[at];
        }
        if (count == 0 && at < lines.length) {
          throw HostFault('limit', 'A file line exceeds the requested byte limit');
        }
        return {
          'content': content,
          'start_line': offset,
          'next_line': at < lines.length ? at + 1 : null,
          'truncated': at < lines.length,
          'version': sha256Hex(data),
        };
      case 'stat':
        final virt = virtualPath(p['path']);
        final real = await realPath(p['path']);
        final type = await FileSystemEntity.type(real);
        if (type == FileSystemEntityType.notFound) throw HostFault('not_found', 'File not found');
        if (type == FileSystemEntityType.directory || virt == '/workspace') {
          final stat = await Directory(real).stat();
          return {'kind': 'directory', 'size': '0', 'modified_ms': stat.modified.millisecondsSinceEpoch};
        }
        final stat = await File(real).stat();
        return {'kind': 'file', 'size': '${stat.size}', 'modified_ms': stat.modified.millisecondsSinceEpoch};
      case 'write':
        if (_anyRunning) throw HostFault('conflict', 'Workspace is owned by a running shell');
        return _writeFile(p['path'], p['content'], p['precondition']);
      case 'preflight_mutations':
        final requests = p['requests'];
        if (requests is! List || requests.isEmpty || requests.length > 32) {
          throw HostFault('invalid_request', 'Mutation preflight requires 1..=32 operations');
        }
        final normalized = <Map<String, dynamic>>[];
        for (final r in requests) {
          final n = _shapeMutation(r);
          await _checkMutation(n);
          normalized.add(n);
        }
        return normalized;
      case 'mutate':
        if (_anyRunning) throw HostFault('conflict', 'Workspace is owned by a running shell');
        return _applyMutation(_shapeMutation(p));
      case 'process_inventory':
        return _procs.values
            .map((e) => {'handle': e.handle, 'pid': e.process.pid, 'state': _procState(e), 'revision': e.revision})
            .toList();
      case 'shell_launch':
      case 'process_spawn':
        return _launch(method, p);
      case 'process_status':
        final e = _proc(p['handle']);
        return {
          'pid': e.process.pid,
          ..._procState(e),
          'elapsed_s': DateTime.now().difference(e.started).inSeconds,
        };
      case 'process_wait':
        final e = _proc(p['handle']);
        if (e.state == 'running') await e.done.future;
        if (e.state == 'failed') throw HostFault('io', e.reason ?? 'Process failed');
        return {'code': e.code, 'signal': e.signal};
      case 'process_kill':
      case 'process_release':
        final e = _proc(p['handle']);
        if (e.state == 'running') {
          e.signal = 'Kill';
          e.process.kill(ProcessSignal.sigkill);
          await e.done.future.timeout(const Duration(seconds: 5), onTimeout: () {});
          if (e.state == 'running') {
            e.state = 'exited';
            e.code = null;
            e.revision++;
          }
        }
        if (method == 'process_release') _procs.remove(e.handle);
        return null;
      case 'process_stream_open':
        final e = _proc(p['handle']);
        if (!e.rawStreams) throw HostFault('unsupported', 'Raw process streams are unavailable for this handle');
        final stderr = p['stderr'] == true;
        if (stderr ? e.stderrOpened : e.stdoutOpened) {
          throw HostFault('conflict', 'Process stream already opened');
        }
        if (stderr) {
          e.stderrOpened = true;
        } else {
          e.stdoutOpened = true;
        }
        return null;
      case 'process_stream_read':
        final e = _proc(p['handle']);
        if (!e.rawStreams) throw HostFault('unsupported', 'Raw process streams are unavailable for this handle');
        final stderr = p['stderr'] == true;
        final buf = stderr ? e.stderrBytes : e.stdoutBytes;
        final offset = p['offset'] is int && (p['offset'] as int) >= 0 ? p['offset'] as int : 0;
        final reqMax = p['max_bytes'] is int ? p['max_bytes'] as int : kHostChunkBytes;
        final maxBytes = reqMax.clamp(1, kHostChunkBytes);
        final deadline = DateTime.now().add(const Duration(seconds: 20));
        while (buf.length <= offset && e.state == 'running' && DateTime.now().isBefore(deadline)) {
          await Future<void>.delayed(const Duration(milliseconds: 25));
        }
        final available = (buf.length - offset).clamp(0, maxBytes);
        final out = buf.sublist(offset, offset + available);
        final next = offset + available;
        return {
          'data': out,
          'eof': e.state != 'running' && next >= buf.length,
          'next_offset': next,
          'dropped': false,
        };
      case 'shell_capture_status':
        final e = _proc(p['handle']);
        return {
          'closed': e.state != 'running',
          'cursor': e.cursor.toJson(),
          'stdout_bytes': e.stdoutBytes.length,
          'stderr_bytes': e.stderrBytes.length,
          'truncated': e.truncated,
        };
      case 'shell_read':
        final e = _proc(p['handle']);
        final from = p['from'];
        return _captureRead(
          e,
          from is Map ? _Pos((from['line'] as num).toInt(), (from['column'] as num).toInt()) : e.cursor,
        );
      case 'shell_drain':
        final e = _proc(p['handle']);
        final max = p['max_bytes'];
        if (max is int && e.capturedBytes > max) {
          throw HostFault('conflict', 'Capture exceeds drain byte limit');
        }
        final out = _captureRead(e, e.cursor);
        e.lines.clear();
        e.capturedBytes = 0;
        e.cursor = _Pos((out['next'] as Map)['line'] as int, (out['next'] as Map)['column'] as int);
        return out;
    }
    throw HostFault('unsupported_method', 'Unsupported host operation: $method');
  }

  Future<Map<String, dynamic>> _writeFile(dynamic path, dynamic content, dynamic precondition) async {
    if (content is! String) throw HostFault('invalid_request', 'Write content must be a string');
    final virt = virtualPath(path);
    if (virt == '/workspace') throw HostFault('invalid_request', 'Cannot replace workspace root');
    final real = await realPath(path);
    final bytes = utf8.encode(content);
    if (bytes.length > _maxFileBytes) throw HostFault('limit', 'File exceeds its quota');
    final exists = await File(real).exists();
    if (precondition == 'missing' && exists) throw HostFault('conflict', 'File version changed');
    if (precondition is Map && precondition['version'] != null) {
      final current = exists ? await _versionOf(real) : null;
      if (current != precondition['version']) throw HostFault('conflict', 'File version changed');
    }
    final parent = Directory(real.substring(0, real.lastIndexOf('/')));
    await parent.create(recursive: true);
    await File(real).writeAsBytes(bytes, flush: true);
    return {'version': sha256Hex(bytes), 'bytes': bytes.length};
  }

  Map<String, dynamic> _shapeMutation(dynamic input) {
    if (input is! Map || input.length != 1) {
      throw HostFault('invalid_request', 'Mutation requires exactly one write, delete or move variant');
    }
    final kind = input.keys.first.toString();
    final r = input[kind];
    if (r is! Map || !const ['write', 'delete', 'move'].contains(kind)) {
      throw HostFault('invalid_request', 'Mutation requires exactly one write, delete or move variant');
    }
    final value = Map<String, dynamic>.from(r);
    final virt = virtualPath(value['path']);
    if (virt == '/workspace') throw HostFault('denied', 'Mutation targets a protected workspace path');
    value['path'] = virt;
    if (kind == 'move') {
      final dest = virtualPath(value['destination']);
      if (dest == '/workspace') throw HostFault('denied', 'Mutation targets a protected workspace path');
      value['destination'] = dest;
    }
    return {kind: value};
  }

  Future<void> _checkMutation(Map<String, dynamic> normalized) async {
    final kind = normalized.keys.first;
    final r = normalized[kind] as Map<String, dynamic>;
    final real = await realPath(r['path']);
    final exists = await FileSystemEntity.type(real) != FileSystemEntityType.notFound;
    if (kind == 'write' && r['precondition'] == 'missing') {
      if (exists) throw HostFault('conflict', 'Mutation destination must be missing');
    } else {
      if (!exists) {
        throw HostFault('conflict', '${r['path']}: mutation source is missing or is not an ordinary file');
      }
      final expected = kind == 'write'
          ? (r['precondition'] is Map ? (r['precondition'] as Map)['version'] : null)
          : r['expected_version'];
      if (await _versionOf(real) != expected) {
        throw HostFault('conflict', '${r['path']}: mutation source version changed');
      }
    }
    if (kind == 'move') {
      final dest = await realPath(r['destination']);
      if (await FileSystemEntity.type(dest) != FileSystemEntityType.notFound) {
        throw HostFault('conflict', 'Move destination must be missing');
      }
    }
    if (kind != 'delete') {
      final content = r['content'];
      if (content is! String || content.contains('\u0000') || utf8.encode(content).length > 1048576) {
        throw HostFault('limit', 'Mutation content exceeds 1048576 UTF-8 bytes or contains NUL');
      }
    }
  }

  Future<Map<String, dynamic>> _applyMutation(Map<String, dynamic> normalized) async {
    await _checkMutation(normalized);
    final kind = normalized.keys.first;
    final r = normalized[kind] as Map<String, dynamic>;
    final real = await realPath(r['path']);
    final data = kind == 'delete' ? null : utf8.encode(r['content'] as String);
    if (kind != 'write') await File(real).delete();
    if (data != null) {
      final dest = kind == 'move' ? await realPath(r['destination']) : real;
      await Directory(dest.substring(0, dest.lastIndexOf('/'))).create(recursive: true);
      await File(dest).writeAsBytes(data, flush: true);
    }
    return {
      'version': data == null ? null : sha256Hex(data),
      'bytes': data?.length ?? 0,
      'source_removed': kind != 'write',
      'destination_written': kind != 'delete',
      'diagnostic': null,
    };
  }

  Map<String, dynamic> _procState(_Proc e) {
    if (e.state == 'running') return {'state': 'running'};
    if (e.state == 'failed') return {'state': 'failed', 'reason': e.reason ?? 'failed'};
    return {
      'state': 'exited',
      'status': {'code': e.code, 'signal': e.signal},
    };
  }

  Future<Map<String, dynamic>> _launch(String method, Map<String, dynamic> p) async {
    String executable = shellPath;
    List<String> args;
    dynamic cwdInput;
    int outputBytes;
    final raw = method == 'process_spawn';
    if (raw) {
      if (p['pty'] != null) throw HostFault('unsupported', 'PTY is unavailable in the Android sandbox');
      final program = p['program']?.toString() ?? '';
      final rawArgs = p['args'] is List ? (p['args'] as List).map((e) => e.toString()).toList() : <String>[];
      if (program.isEmpty) throw HostFault('invalid_request', 'Process program is required');
      if (program == 'wasmsh' || program == 'sh' || program == '/bin/sh' || program == '/system/bin/sh') {
        executable = shellPath;
      } else {
        executable = program;
      }
      args = rawArgs;
      cwdInput = p['cwd'] ?? '/workspace';
      outputBytes = 262144;
    } else {
      final command = p['command'];
      if (command is! String || command.isEmpty) {
        throw HostFault('invalid_request', 'Invalid shell command');
      }
      args = ['-c', command];
      cwdInput = p['cwd'] ?? '/workspace';
      outputBytes = p['output_bytes'] is int ? p['output_bytes'] as int : 262144;
    }
    if (outputBytes < 1 || outputBytes > 1048576) {
      throw HostFault('invalid_request', 'Invalid shell output bounds');
    }
    if (_procs.length >= 64) throw HostFault('limit', 'Process capacity is exhausted');
    final cwd = await realPath(cwdInput);
    if (await FileSystemEntity.type(cwd) != FileSystemEntityType.directory) {
      throw HostFault('invalid_request', 'Working directory is not a directory');
    }
    final env = <String, String>{
      'HOME': root.path,
      'TMPDIR': '${root.path}/tmp',
      'PWD': cwd,
      if (p['env'] is Map)
        for (final entry in (p['env'] as Map).entries) entry.key.toString(): entry.value.toString(),
    };
    Process process;
    try {
      process = await Process.start(
        executable,
        args,
        workingDirectory: cwd,
        environment: env,
      );
    } catch (e) {
      throw HostFault('io', 'Failed to start process: $e');
    }
    final entry = _Proc(++_nextHandle, process, outputBytes, raw);
    _procs[entry.handle] = entry;
    final stdoutDone = Completer<void>();
    final stderrDone = Completer<void>();
    process.stdout.listen(
      (chunk) => _append(entry, 'stdout', chunk),
      onDone: () { if (!stdoutDone.isCompleted) stdoutDone.complete(); },
      onError: (_) { if (!stdoutDone.isCompleted) stdoutDone.complete(); },
    );
    process.stderr.listen(
      (chunk) => _append(entry, 'stderr', chunk),
      onDone: () { if (!stderrDone.isCompleted) stderrDone.complete(); },
      onError: (_) { if (!stderrDone.isCompleted) stderrDone.complete(); },
    );
    unawaited(Future.wait<Object?>([process.exitCode, stdoutDone.future, stderrDone.future]).then((results) {
      final code = results.first as int;
      if (entry.state == 'running') {
        entry.state = 'exited';
        entry.code = entry.signal == 'Kill' ? null : code;
      }
      entry.revision++;
      if (entry.lines.isNotEmpty) entry.lines.last.complete = true;
      if (!entry.done.isCompleted) entry.done.complete();
    }));
    return {'handle': entry.handle, 'pid': process.pid, 'revision': 1};
  }

  void _append(_Proc e, String channel, List<int> chunk) {
    final target = channel == 'stdout' ? e.stdoutBytes : e.stderrBytes;
    final room = e.outputLimit - target.length;
    if (room > 0) target.addAll(chunk.length > room ? chunk.sublist(0, room) : chunk);
    if (chunk.length > room) e.truncated = true;
    if (e.rawStreams) return;
    for (final byte in chunk) {
      if (e.capturedBytes + 1 > e.outputLimit) {
        e.truncated = true;
        return;
      }
      var line = e.lines.isEmpty ? null : e.lines.last;
      if (line == null || line.complete || line.channel != channel) {
        if (line != null) line.complete = true;
        line = _Line(e.nextLine++, channel);
        e.lines.add(line);
      }
      line.bytes.add(byte);
      line.complete = byte == 0x0a;
      e.capturedBytes++;
    }
  }

  _Pos _end(_Proc e) {
    final line = e.lines.isEmpty ? null : e.lines.last;
    return line != null && !line.complete ? _Pos(line.number, line.bytes.length) : _Pos(e.nextLine, 0);
  }

  Map<String, dynamic> _captureRead(_Proc e, _Pos from) {
    final end = _end(e);
    if (from.line < 1 ||
        from.column < 0 ||
        from.line > end.line ||
        (from.line == end.line && from.column > end.column)) {
      throw HostFault('conflict', 'Invalid capture cursor');
    }
    if (from.line < e.cursor.line || (from.line == e.cursor.line && from.column < e.cursor.column)) {
      return {
        ..._captureRead(e, e.cursor),
        'expired': {'through_line': e.cursor.line - 1},
      };
    }
    final out = <String, List<int>>{'stdout': [], 'stderr': []};
    for (final line in e.lines) {
      if (line.number < from.line) continue;
      final offset = line.number == from.line ? from.column : 0;
      if (offset > line.bytes.length) throw HostFault('conflict', 'Invalid capture column');
      out[line.channel]!.addAll(line.bytes.sublist(offset));
    }
    return {
      'stdout': utf8.decode(out['stdout']!, allowMalformed: true),
      'stderr': utf8.decode(out['stderr']!, allowMalformed: true),
      'next': end.toJson(),
      'cursor': e.cursor.toJson(),
      'expired': null,
      'truncated': e.truncated,
    };
  }

  Future<void> close() async {
    closed = true;
    for (final e in _procs.values) {
      if (e.state == 'running') e.process.kill(ProcessSignal.sigkill);
    }
  }
}
