import 'dart:math';

/// Cryptographically random UUID v4 generator (no external package required).
String generateUuidV4([Random? random]) {
  final rng = random ?? Random.secure();
  final bytes = List<int>.generate(16, (_) => rng.nextInt(256));
  bytes[6] = (bytes[6] & 0x0f) | 0x40;
  bytes[8] = (bytes[8] & 0x3f) | 0x80;
  String hex(int b) => b.toRadixString(16).padLeft(2, '0');
  final h = bytes.map(hex).join();
  return '${h.substring(0, 8)}-${h.substring(8, 12)}-${h.substring(12, 16)}-'
      '${h.substring(16, 20)}-${h.substring(20, 32)}';
}

/// Client tool definitions sent during session creation so microcrab v0.6.19
/// enables interactive ask_user_question and request_secret cards on mobile.
const List<Map<String, dynamic>> kMobileClientToolDefinitions = [
  {
    'name': 'ask_user_question',
    'description':
        'Ask the user questions with stable question and option IDs, multiple selection, custom answers and dismissal.',
    'permissions': [
      {
        'tool': {'kind': 'exact', 'value': 'ask_user_question'},
        'action': 'allow',
      },
    ],
    'reclaimable': true,
    'interaction': {'mode_pointer': '/blocking_mode', 'wait_timeout_ms': 300000},
    'parameters': {
      'type': 'object',
      'additionalProperties': false,
      'required': ['questions'],
      'properties': {
        'blocking_mode': {
          'type': 'string',
          'enum': ['blocking', 'deferred'],
          'default': 'blocking',
        },
        'questions': {
          'type': 'array',
          'minItems': 1,
          'maxItems': 20,
          'items': {
            'type': 'object',
            'additionalProperties': false,
            'required': ['id', 'question'],
            'properties': {
              'id': {'type': 'string', 'minLength': 1, 'maxLength': 4000},
              'header': {'type': 'string', 'minLength': 1, 'maxLength': 4000},
              'question': {'type': 'string', 'minLength': 1, 'maxLength': 4000},
              'multiple': {'type': 'boolean', 'default': false},
              'custom': {'type': 'boolean', 'default': true},
              'options': {
                'type': 'array',
                'maxItems': 100,
                'items': {
                  'type': 'object',
                  'additionalProperties': false,
                  'required': ['id', 'label'],
                  'properties': {
                    'id': {'type': 'string', 'minLength': 1, 'maxLength': 4000},
                    'label': {'type': 'string', 'minLength': 1, 'maxLength': 4000},
                    'description': {'type': 'string', 'minLength': 1, 'maxLength': 4000},
                    'recommended': {'type': 'boolean', 'default': false},
                  },
                },
              },
            },
          },
        },
      },
    },
  },
  {
    'name': 'request_secret',
    'description': 'Request sensitive secret values from the user without logging them.',
    'permissions': [
      {
        'tool': {'kind': 'exact', 'value': 'request_secret'},
        'action': 'allow',
      },
    ],
    'reclaimable': true,
    'interaction': {
      'mode_pointer': '/blocking_mode',
      'wait_timeout_ms': 300000,
      'secret_writes': {'keys_pointer': '/secrets/*/key', 'max_keys': 8},
    },
    'parameters': {
      'type': 'object',
      'additionalProperties': false,
      'required': ['reason', 'secrets'],
      'properties': {
        'blocking_mode': {
          'type': 'string',
          'enum': ['blocking'],
          'default': 'blocking',
        },
        'reason': {'type': 'string', 'minLength': 1, 'maxLength': 4000},
        'secrets': {
          'type': 'array',
          'minItems': 1,
          'maxItems': 8,
          'items': {
            'type': 'object',
            'additionalProperties': false,
            'required': ['key', 'label'],
            'properties': {
              'key': {'type': 'string', 'minLength': 1, 'maxLength': 128},
              'label': {'type': 'string', 'minLength': 1, 'maxLength': 4000},
              'description': {'type': 'string', 'minLength': 1, 'maxLength': 4000},
            },
          },
        },
      },
    },
  },
];

class NativeProject {
  const NativeProject({
    required this.id,
    required this.name,
    required this.root,
    this.hostId,
    this.workspaceId,
    this.hostConnected = false,
    this.status,
  });

  final String id;
  final String name;
  final String root;
  final String? hostId;
  final String? workspaceId;
  final bool hostConnected;
  final String? status;

  factory NativeProject.fromJson(Map<String, dynamic> json) {
    return NativeProject(
      id: (json['id'] ?? '').toString(),
      name: (json['name'] ?? json['id'] ?? 'Project').toString(),
      root: (json['root'] ?? '').toString(),
      hostId: json['host_id']?.toString(),
      workspaceId: json['workspace_id']?.toString(),
      hostConnected: json['host_connected'] == true,
      status: json['status']?.toString(),
    );
  }
}

class NativeSession {
  const NativeSession({
    required this.id,
    required this.title,
    this.projectId,
    this.status = 'idle',
    this.agent,
    this.mode,
    this.model,
    this.modelSelection,
    this.revision = 0,
    this.archived = false,
    this.createdAtMs = 0,
    this.updatedAtMs = 0,
    this.hostFlavor,
    this.hostConnected,
    this.awaitingInteraction = false,
  });

  final String id;
  final String title;
  final String? projectId;
  final String status;
  final String? agent;
  final String? mode;
  final String? model;
  final ModelSelection? modelSelection;
  final int revision;
  final bool archived;
  final int createdAtMs;
  final int updatedAtMs;
  final String? hostFlavor;
  final bool? hostConnected;
  final bool awaitingInteraction;

  bool get isChatOnly => projectId == null;
  bool get isAndroidSandbox => hostFlavor == 'android_sandbox';
  bool get isBrowserSandbox => hostFlavor == 'browser_sandbox';
  /// Project-backed sessions execute on a remote gRPC Host.
  bool get isProjectSession => projectId != null && projectId!.isNotEmpty;
  /// Whether this device may open the session runtime (`PUT /runtime`).
  /// Remote Web `browser_sandbox` and retired `chat_only` sessions stay read-only.
  bool get requiresRuntimeOpen => isProjectSession || isAndroidSandbox;
  bool get isRunning => status == 'running';

  String get displayTitle => title.trim().isEmpty ? 'Untitled session' : title.trim();

  NativeSession copyWith({
    String? title,
    String? status,
    String? agent,
    String? mode,
    String? model,
    ModelSelection? modelSelection,
    int? revision,
    bool? archived,
    int? updatedAtMs,
    String? hostFlavor,
    bool? hostConnected,
    bool? awaitingInteraction,
  }) {
    return NativeSession(
      id: id,
      title: title ?? this.title,
      projectId: projectId,
      status: status ?? this.status,
      agent: agent ?? this.agent,
      mode: mode ?? this.mode,
      model: model ?? this.model,
      modelSelection: modelSelection ?? this.modelSelection,
      revision: revision ?? this.revision,
      archived: archived ?? this.archived,
      createdAtMs: createdAtMs,
      updatedAtMs: updatedAtMs ?? this.updatedAtMs,
      hostFlavor: hostFlavor ?? this.hostFlavor,
      hostConnected: hostConnected ?? this.hostConnected,
      awaitingInteraction: awaitingInteraction ?? this.awaitingInteraction,
    );
  }

  factory NativeSession.fromJson(Map<String, dynamic> json) {
    return NativeSession(
      id: (json['id'] ?? '').toString(),
      title: (json['title'] ?? '').toString(),
      projectId: json['project_id']?.toString(),
      status: (json['status'] ?? 'idle').toString(),
      agent: json['agent']?.toString(),
      mode: json['mode']?.toString() ?? json['configured_mode']?.toString(),
      model: json['model']?.toString(),
      modelSelection: json['model_selection'] is Map<String, dynamic>
          ? ModelSelection.fromJson(json['model_selection'] as Map<String, dynamic>)
          : null,
      revision: (json['revision'] as num?)?.toInt() ?? 0,
      archived: json['archived'] == true,
      createdAtMs: (json['created_at_ms'] as num?)?.toInt() ?? 0,
      updatedAtMs: (json['updated_at_ms'] as num?)?.toInt() ?? 0,
      hostFlavor: json['host_flavor']?.toString(),
      hostConnected: json['host_connected'] is bool ? json['host_connected'] as bool : null,
      awaitingInteraction: json['awaiting_interaction'] == true,
    );
  }
}

class MessagePart {
  const MessagePart({
    required this.type,
    this.text,
    this.mediaType,
    this.sourceOmitted = false,
  });

  final String type;
  final String? text;
  final String? mediaType;
  final bool sourceOmitted;

  factory MessagePart.fromJson(Map<String, dynamic> json) {
    return MessagePart(
      type: (json['type'] ?? 'text').toString(),
      text: json['text']?.toString(),
      mediaType: json['media_type']?.toString(),
      sourceOmitted: json['source_omitted'] == true,
    );
  }
}

class ToolCallRecord {
  const ToolCallRecord({
    required this.id,
    required this.name,
    this.arguments,
    this.executionId,
    this.executionStatus,
  });

  final String id;
  final String name;
  final dynamic arguments;
  final String? executionId;
  final String? executionStatus;

  factory ToolCallRecord.fromJson(Map<String, dynamic> json) {
    return ToolCallRecord(
      id: (json['id'] ?? '').toString(),
      name: (json['name'] ?? 'tool').toString(),
      arguments: json['arguments'],
      executionId: json['execution_id']?.toString(),
      executionStatus: json['execution_status']?.toString(),
    );
  }
}

/// Canonical message position sent by microcrab-server:
/// `{"epoch": int?, "turn": int?, "round": int?}`, or legacy integer position.
class HistoryPosition implements Comparable<HistoryPosition> {
  const HistoryPosition({this.epoch, this.turn, this.round});

  final int? epoch;
  final int? turn;
  final int? round;

  static HistoryPosition? tryParse(dynamic raw) {
    if (raw == null) return null;
    if (raw is num) {
      return HistoryPosition(epoch: 0, turn: raw.toInt(), round: 0);
    }
    if (raw is Map) {
      final epoch = (raw['epoch'] as num?)?.toInt();
      final turn = (raw['turn'] as num?)?.toInt();
      final round = (raw['round'] as num?)?.toInt();
      if (epoch == null && turn == null && round == null) return null;
      return HistoryPosition(epoch: epoch, turn: turn, round: round);
    }
    return null;
  }

  @override
  int compareTo(HistoryPosition other) {
    final e = (epoch ?? -1).compareTo(other.epoch ?? -1);
    if (e != 0) return e;
    final t = (turn ?? -1).compareTo(other.turn ?? -1);
    if (t != 0) return t;
    return (round ?? -1).compareTo(other.round ?? -1);
  }

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      other is HistoryPosition &&
          epoch == other.epoch &&
          turn == other.turn &&
          round == other.round;

  @override
  int get hashCode => Object.hash(epoch, turn, round);

  @override
  String toString() => 'HistoryPosition(epoch: $epoch, turn: $turn, round: $round)';
}

class NativeMessage {
  const NativeMessage({
    required this.id,
    required this.role,
    required this.text,
    this.parts = const [],
    this.toolCalls = const [],
    this.callId,
    this.toolName,
    this.position,
  });

  final String id;
  final String role;
  final String text;
  final List<MessagePart> parts;
  final List<ToolCallRecord> toolCalls;
  final String? callId;
  final String? toolName;
  final HistoryPosition? position;

  String get renderedText {
    if (text.isNotEmpty) return text;
    return parts
        .where((p) => p.type == 'text' && p.text != null)
        .map((p) => p.text!)
        .join('\n');
  }

  factory NativeMessage.fromJson(Map<String, dynamic> json) {
    final rawParts = json['parts'];
    final parts = rawParts is List
        ? rawParts.whereType<Map<String, dynamic>>().map(MessagePart.fromJson).toList()
        : const <MessagePart>[];
    final rawCalls = json['tool_calls'];
    final calls = rawCalls is List
        ? rawCalls.whereType<Map<String, dynamic>>().map(ToolCallRecord.fromJson).toList()
        : const <ToolCallRecord>[];
    return NativeMessage(
      id: (json['id'] ?? '').toString(),
      role: (json['role'] ?? 'assistant').toString(),
      text: (json['text'] ?? '').toString(),
      parts: parts,
      toolCalls: calls,
      callId: json['call_id']?.toString(),
      toolName: json['tool_name']?.toString(),
      position: HistoryPosition.tryParse(json['position']),
    );
  }
}

class PermissionRequest {
  const PermissionRequest({
    required this.requestId,
    required this.tool,
    this.sessionId,
    this.agent,
    this.mode,
    this.summary,
    this.arguments,
    this.subjectKind,
  });

  final String requestId;
  final String tool;
  final String? subjectKind;
  final String? sessionId;
  final String? agent;
  final String? mode;
  final String? summary;
  final dynamic arguments;

  factory PermissionRequest.fromJson(Map<String, dynamic> json) {
    return PermissionRequest(
      requestId: (json['request_id'] ?? '').toString(),
      tool: (json['tool'] ?? 'unknown_tool').toString(),
      sessionId: json['session_id']?.toString(),
      agent: json['agent']?.toString(),
      mode: json['mode']?.toString(),
      summary: (json['summary'] ?? json['reason'] ?? json['description'])?.toString(),
      arguments: json['arguments'] ?? json['input'],
      subjectKind: json['subject'] is Map ? (json['subject'] as Map)['kind']?.toString() : null,
    );
  }

  /// Display label; `agent_lifecycle` subjects are shown by subject when the
  /// tool name is empty.
  String get displayTool {
    if (tool.isNotEmpty && tool != 'unknown_tool') return tool;
    if (subjectKind == 'agent_lifecycle') return 'agent lifecycle';
    return subjectKind ?? tool;
  }
}

class RoundLimitRequest {
  const RoundLimitRequest({
    required this.requestId,
    this.sessionId,
    this.kind,
    this.used,
    this.block,
    this.roundsCompleted,
    this.maxRounds,
    this.reason,
  });

  final String requestId;
  final String? sessionId;
  /// microcrab-server renewable budget kind: `rounds`, `tool_calls`, or `context_bytes`.
  final String? kind;
  final int? used;
  final int? block;
  final int? roundsCompleted;
  final int? maxRounds;
  final String? reason;

  factory RoundLimitRequest.fromJson(Map<String, dynamic> json) {
    return RoundLimitRequest(
      requestId: (json['request_id'] ?? '').toString(),
      sessionId: json['session_id']?.toString(),
      kind: json['kind']?.toString(),
      used: (json['used'] as num?)?.toInt(),
      block: (json['block'] as num?)?.toInt(),
      roundsCompleted: (json['rounds_completed'] as num?)?.toInt(),
      maxRounds: (json['max_rounds'] as num?)?.toInt(),
      reason: json['reason']?.toString(),
    );
  }
}

class QuestionOption {
  const QuestionOption({
    required this.id,
    required this.label,
    this.description,
    this.recommended = false,
  });

  final String id;
  final String label;
  final String? description;
  final bool recommended;

  factory QuestionOption.fromJson(Map<String, dynamic> json) {
    return QuestionOption(
      id: (json['id'] ?? '').toString(),
      label: (json['label'] ?? '').toString(),
      description: json['description']?.toString(),
      recommended: json['recommended'] == true,
    );
  }
}

class QuestionItem {
  const QuestionItem({
    required this.id,
    required this.question,
    this.header,
    this.options = const [],
    this.multiple = false,
    this.custom = true,
  });

  final String id;
  final String question;
  final String? header;
  final List<QuestionOption> options;
  final bool multiple;
  final bool custom;

  factory QuestionItem.fromJson(Map<String, dynamic> json) {
    final rawOpts = json['options'];
    final opts = rawOpts is List
        ? rawOpts.whereType<Map<String, dynamic>>().map(QuestionOption.fromJson).toList()
        : const <QuestionOption>[];
    return QuestionItem(
      id: (json['id'] ?? '').toString(),
      question: (json['question'] ?? '').toString(),
      header: json['header']?.toString(),
      options: opts,
      multiple: json['multiple'] == true,
      custom: json['custom'] != false,
    );
  }
}

class SecretField {
  const SecretField({
    required this.key,
    required this.label,
    this.description,
  });

  final String key;
  final String label;
  final String? description;

  factory SecretField.fromJson(Map<String, dynamic> json) {
    return SecretField(
      key: (json['key'] ?? '').toString(),
      label: (json['label'] ?? json['key'] ?? '').toString(),
      description: json['description']?.toString(),
    );
  }
}

class ClientToolCall {
  const ClientToolCall({
    required this.invocationId,
    required this.tool,
    required this.status,
    required this.arguments,
  });

  final String invocationId;
  final String tool;
  final String status;
  final Map<String, dynamic> arguments;

  bool get isAskUserQuestion => tool == 'ask_user_question';
  bool get isRequestSecret => tool == 'request_secret';

  List<QuestionItem> get questions {
    final raw = arguments['questions'];
    if (raw is! List) return const [];
    return raw.whereType<Map<String, dynamic>>().map(QuestionItem.fromJson).toList();
  }

  String get secretReason => (arguments['reason'] ?? 'Secret required').toString();

  List<SecretField> get secretFields {
    final raw = arguments['secrets'];
    if (raw is! List) return const [];
    return raw.whereType<Map<String, dynamic>>().map(SecretField.fromJson).toList();
  }

  factory ClientToolCall.fromJson(Map<String, dynamic> json) {
    final rawArgs = json['arguments'];
    return ClientToolCall(
      invocationId: (json['invocation_id'] ?? '').toString(),
      tool: (json['tool'] ?? '').toString(),
      status: (json['status'] ?? 'requested').toString(),
      arguments: rawArgs is Map<String, dynamic> ? rawArgs : const <String, dynamic>{},
    );
  }
}

class ConversationBindingResult {
  const ConversationBindingResult({
    required this.conversationId,
    required this.hostFlavor,
    required this.serverOwned,
    this.scopeVersion,
    this.scopeKind,
    this.scope = const <String, dynamic>{},
  });

  final String conversationId;
  final String hostFlavor;
  final bool serverOwned;
  final int? scopeVersion;
  final String? scopeKind;

  /// Full conversation scope (`scope_version`, `scope_kind`, `binding_id`,
  /// `backend_id`, `conversation_id`) used by `conversation_host` receipts.
  final Map<String, dynamic> scope;

  factory ConversationBindingResult.fromJson(
    String conversationId,
    Map<String, dynamic> json,
  ) {
    final scope = json['scope'];
    final scopeMap = scope is Map<String, dynamic> ? scope : const <String, dynamic>{};
    return ConversationBindingResult(
      conversationId: (json['conversation_id'] ?? conversationId).toString(),
      hostFlavor: (json['host_flavor'] ?? 'android_sandbox').toString(),
      serverOwned: json['server_owned'] == true,
      scopeVersion: (scopeMap['scope_version'] ?? json['scope_version']) as int?,
      scopeKind: (scopeMap['scope_kind'] ?? json['scope_kind'])?.toString(),
      scope: <String, dynamic>{
        'scope_version': scopeMap['scope_version'] ?? json['scope_version'] ?? 3,
        'scope_kind': scopeMap['scope_kind'] ?? json['scope_kind'] ?? 'conversation',
        'binding_id': scopeMap['binding_id'] ?? json['binding_id'],
        'backend_id': scopeMap['backend_id'] ?? json['backend_id'],
        'conversation_id': scopeMap['conversation_id'] ?? json['conversation_id'] ?? conversationId,
      },
    );
  }
}

class ClientToolBindResult {
  const ClientToolBindResult({
    required this.role,
    required this.canInteract,
    this.leaseId,
    this.pending = const [],
  });

  final String role;
  final bool canInteract;
  final String? leaseId;
  final List<ClientToolCall> pending;

  factory ClientToolBindResult.fromJson(Map<String, dynamic> json) {
    final rawPending = json['pending'] ?? json['calls'];
    final pending = rawPending is List
        ? rawPending.whereType<Map<String, dynamic>>().map(ClientToolCall.fromJson).toList()
        : const <ClientToolCall>[];
    return ClientToolBindResult(
      role: (json['role'] ?? 'observer').toString(),
      canInteract: json['can_interact'] == true,
      leaseId: json['lease_id']?.toString(),
      pending: pending,
    );
  }
}

/// One row of the `agent.catalog` result (`GET /api/v1/conversations/{id}/agents`
/// or `GET /api/v1/projects/{id}/agents`): `{component, name, modes}`.
class AgentCatalogItem {
  const AgentCatalogItem({
    required this.component,
    required this.name,
    this.modes = const [],
  });

  /// Exact agent component digest required by `session.create` (`component`).
  final String component;
  final String name;

  /// Mode descriptors: `{name, role, ...}` where `role == "sub_agent"` is not a main mode.
  final List<Map<String, dynamic>> modes;

  List<String> get mainModes => modes
      .where((m) => m['role'] != 'sub_agent')
      .map((m) => (m['name'] ?? '').toString())
      .where((n) => n.isNotEmpty)
      .toList();

  factory AgentCatalogItem.fromJson(Map<String, dynamic> json) {
    final rawModes = json['modes'];
    return AgentCatalogItem(
      component: (json['component'] ?? '').toString(),
      name: (json['name'] ?? '').toString(),
      modes: rawModes is List
          ? rawModes.whereType<Map>().map((m) => Map<String, dynamic>.from(m)).toList()
          : const [],
    );
  }
}

/// Parsed agent catalog plus the number of configured-but-unavailable components.
class AgentCatalog {
  const AgentCatalog({required this.items, this.unavailable = 0});

  final List<AgentCatalogItem> items;
  final int unavailable;

  factory AgentCatalog.fromJson(dynamic data) {
    if (data is Map<String, dynamic>) {
      final raw = data['items'];
      return AgentCatalog(
        items: raw is List
            ? raw.whereType<Map>().map((m) => AgentCatalogItem.fromJson(Map<String, dynamic>.from(m))).toList()
            : const [],
        unavailable: data['unavailable'] is num
            ? (data['unavailable'] as num).toInt()
            : (data['unavailable'] is List ? (data['unavailable'] as List).length : 0),
      );
    }
    return const AgentCatalog(items: []);
  }
}

/// Effective default `agent` / `mode` from `settings.get` / `project.settings.get`.
class SessionDefaults {
  const SessionDefaults({this.agent, this.mode, this.modelSelection});

  final String? agent;
  final String? mode;
  final ModelSelection? modelSelection;

  factory SessionDefaults.fromSettingsJson(dynamic data) {
    if (data is Map<String, dynamic> && data['effective'] is Map) {
      final eff = data['effective'] as Map;
      final agent = eff['agent'];
      final mode = eff['mode'];
      final rawModel = eff['model_selection'];
      return SessionDefaults(
        agent: agent is String && agent.isNotEmpty ? agent : null,
        mode: mode is String && mode.isNotEmpty ? mode : null,
        modelSelection: rawModel is Map
            ? ModelSelection.fromJson(Map<String, dynamic>.from(rawModel))
            : null,
      );
    }
    return const SessionDefaults();
  }
}

/// The agent component / agent / mode chosen for a new session.
class AgentComponentSelection {
  const AgentComponentSelection({required this.component, this.agent, this.mode});

  final String component;
  final String? agent;
  final String? mode;
}

/// Mirrors microcrab-web draft agent selection (`applyDraftAgentDefaults` +
/// `draftAgentRow`): use the default agent row when the effective defaults name
/// one present in the catalog, otherwise the first catalog row; use the default
/// mode when it is a main mode of that agent, otherwise its first main mode.
/// Rows without a component digest are ignored (web rejects them as missing ids).
AgentComponentSelection? selectDefaultAgentComponent(
  List<AgentCatalogItem> items, {
  SessionDefaults defaults = const SessionDefaults(),
}) {
  final usable = items.where((i) => i.component.trim().isNotEmpty).toList();
  if (usable.isEmpty) return null;
  AgentCatalogItem row = usable.first;
  final wanted = defaults.agent;
  if (wanted != null) {
    for (final item in usable) {
      if (item.name == wanted) {
        row = item;
        break;
      }
    }
  }
  final mainModes = row.mainModes;
  String? mode;
  final wantedMode = defaults.mode;
  if (wantedMode != null && (wanted == null || wanted == row.name) && mainModes.contains(wantedMode)) {
    mode = wantedMode;
  } else if (mainModes.isNotEmpty) {
    mode = mainModes.first;
  }
  return AgentComponentSelection(
    component: row.component.trim(),
    agent: row.name.isNotEmpty ? row.name : null,
    mode: mode,
  );
}

/// Server model selection payload: {provider_id, model, variant?}.
class ModelSelection {
  const ModelSelection({
    required this.providerId,
    required this.model,
    this.variant,
  });

  final String providerId;
  final String model;
  final String? variant;

  String? get normalizedVariant {
    final v = variant?.trim();
    if (v == null || v.isEmpty || v.toLowerCase() == 'default') return null;
    return v;
  }

  Map<String, dynamic> toJson() {
    final nv = normalizedVariant;
    return <String, dynamic>{
      'provider_id': providerId,
      'model': model,
      'variant': ?nv,
    };
  }

  factory ModelSelection.fromJson(Map<String, dynamic> json) {
    final rawVariant = json['variant']?.toString().trim();
    return ModelSelection(
      providerId: (json['provider_id'] ?? '').toString(),
      model: (json['model'] ?? '').toString(),
      variant: (rawVariant == null || rawVariant.isEmpty || rawVariant.toLowerCase() == 'default')
          ? null
          : rawVariant,
    );
  }

  static String formatVariantLabel(String variant) {
    final v = variant.trim();
    if (v.isEmpty || v.toLowerCase() == 'default') return 'Default';
    return v[0].toUpperCase() + v.substring(1);
  }

  @override
  bool operator ==(Object other) =>
      other is ModelSelection &&
      other.providerId == providerId &&
      other.model == model &&
      other.normalizedVariant == normalizedVariant;

  @override
  int get hashCode => Object.hash(providerId, model, normalizedVariant);
}

/// One row from GET /api/v1/models (items[]).
class ModelChoice {
  const ModelChoice({
    required this.id,
    required this.name,
    required this.providerId,
    this.protocol,
    this.variants = const [],
    this.contextWindowTokens,
    this.maxOutputTokens,
    this.providerOutputTokenLimit,
  });

  final String id;
  final String name;
  final String providerId;
  final String? protocol;
  final List<String> variants;
  final int? contextWindowTokens;
  final int? maxOutputTokens;
  final int? providerOutputTokenLimit;

  /// Native Decision models cannot be selected as the main chat model.
  bool get isDecisionModel {
    final p = protocol?.toLowerCase();
    return p == 'systemone' || p == 'openai-decision' || p == 'google-decision';
  }

  bool get hasNonDefaultVariants {
    final cleaned = variants.where((v) => v.trim().isNotEmpty).toList();
    if (cleaned.isEmpty) return false;
    if (cleaned.length == 1 && cleaned.first.toLowerCase() == 'default') {
      return false;
    }
    return true;
  }

  factory ModelChoice.fromJson(Map<String, dynamic> json) {
    final rawVariants = json['variants'];
    return ModelChoice(
      id: (json['id'] ?? '').toString(),
      name: (json['name'] ?? json['id'] ?? '').toString(),
      providerId: (json['provider_id'] ?? '').toString(),
      protocol: json['protocol']?.toString(),
      variants: rawVariants is List
          ? rawVariants.map((e) => e.toString()).where((s) => s.isNotEmpty).toList()
          : const [],
      contextWindowTokens: (json['context_window_tokens'] as num?)?.toInt(),
      maxOutputTokens: (json['max_output_tokens'] as num?)?.toInt(),
      providerOutputTokenLimit: (json['provider_output_token_limit'] as num?)?.toInt(),
    );
  }
}

/// Parsed response from GET /api/v1/models.
class ModelCatalogResponse {
  const ModelCatalogResponse({
    this.items = const [],
    this.metadataStatus,
    this.defaultModelSelection,
  });

  final List<ModelChoice> items;
  final String? metadataStatus;
  final ModelSelection? defaultModelSelection;

  ModelChoice? findChoice(ModelSelection? selection) {
    if (selection == null) return null;
    for (final item in items) {
      if (item.providerId == selection.providerId && item.id == selection.model) {
        return item;
      }
    }
    return null;
  }

  factory ModelCatalogResponse.fromJson(dynamic data) {
    if (data is! Map<String, dynamic>) {
      return const ModelCatalogResponse();
    }
    final rawItems = data['items'];
    final rawDefault = data['default_model_selection'];
    return ModelCatalogResponse(
      items: rawItems is List
          ? rawItems
              .whereType<Map>()
              .map((m) => ModelChoice.fromJson(Map<String, dynamic>.from(m)))
              .toList()
          : const [],
      metadataStatus: data['metadata_status']?.toString(),
      defaultModelSelection: rawDefault is Map
          ? ModelSelection.fromJson(Map<String, dynamic>.from(rawDefault))
          : null,
    );
  }
}

/// One record from POST /api/v1/sessions/{id}/display/observations/query.
class DisplayObservationRecord {
  const DisplayObservationRecord({
    required this.sequence,
    required this.attemptId,
    required this.phase,
    this.text = '',
    this.arguments = '',
    this.blockType,
    this.epoch,
    this.turn,
    this.round,
    this.timestampMs,
  });

  final int sequence;
  final String attemptId;
  final String phase;
  final String text;
  final String arguments;
  final String? blockType;
  final int? epoch;
  final int? turn;
  final int? round;
  final int? timestampMs;

  factory DisplayObservationRecord.fromJson(Map<String, dynamic> json) {
    final event = json['event'] is Map
        ? Map<String, dynamic>.from(json['event'] as Map)
        : const <String, dynamic>{};
    final displayBlock = event['display_block'] is Map
        ? Map<String, dynamic>.from(event['display_block'] as Map)
        : const <String, dynamic>{};
    final pos = event['position'] is Map
        ? Map<String, dynamic>.from(event['position'] as Map)
        : const <String, dynamic>{};
    return DisplayObservationRecord(
      sequence: (json['sequence'] as num?)?.toInt() ?? 0,
      attemptId: (json['attempt_id'] ??
              event['attempt_id'] ??
              displayBlock['attempt_id'] ??
              '')
          .toString(),
      phase: (event['phase'] ?? '').toString(),
      text: (event['text'] ?? '').toString(),
      arguments: (event['arguments'] ?? '').toString(),
      blockType: displayBlock['block_type']?.toString(),
      epoch: (event['epoch'] as num?)?.toInt() ?? (pos['epoch'] as num?)?.toInt(),
      turn: (event['turn'] as num?)?.toInt() ?? (pos['turn'] as num?)?.toInt(),
      round: (event['round'] as num?)?.toInt() ?? (pos['round'] as num?)?.toInt(),
      timestampMs: (displayBlock['timestamp_ms'] as num?)?.toInt() ??
          (event['timestamp_ms'] as num?)?.toInt(),
    );
  }
}

class DisplayObservationsResponse {
  const DisplayObservationsResponse({
    this.records = const [],
    this.highWater,
    this.nextCursor,
    this.historyLineage,
    this.coverage = 'available',
  });

  final List<DisplayObservationRecord> records;
  final int? highWater;
  final int? nextCursor;
  final String? historyLineage;
  final String coverage;

  bool get isUnavailable => coverage == 'unavailable' || coverage == 'missing';

  factory DisplayObservationsResponse.fromJson(dynamic data) {
    if (data is! Map<String, dynamic>) {
      return const DisplayObservationsResponse(coverage: 'unavailable');
    }
    final rawRecords = data['records'];
    return DisplayObservationsResponse(
      records: rawRecords is List
          ? rawRecords
              .whereType<Map>()
              .map((m) => DisplayObservationRecord.fromJson(Map<String, dynamic>.from(m)))
              .toList()
          : const [],
      highWater: (data['high_water'] as num?)?.toInt(),
      nextCursor: (data['next_cursor'] as num?)?.toInt(),
      historyLineage: data['history_lineage']?.toString(),
      coverage: (data['coverage'] ?? 'available').toString(),
    );
  }
}

/// One row from GET /api/v1/sessions/{id}/executions.
class ExecutionSnapshotItem {
  const ExecutionSnapshotItem({
    required this.executionId,
    required this.tool,
    required this.status,
    this.sessionId,
    this.callId,
    this.agent,
    this.mode,
    this.failure,
    this.diagnostic,
    this.output,
    this.startedAtUnixMs,
    this.elapsedMs,
    this.result,
    this.arguments,
    this.argumentsAvailable = false,
    this.resultAvailable = false,
    this.subjectKind,
  });

  final String executionId;
  final String tool;
  final String? subjectKind;

  /// TRACE-UX-1: empty tool names fall back to `subject.kind`, then `call_id`.
  String get displayTool {
    if (tool.trim().isNotEmpty) return tool;
    final kind = subjectKind?.trim() ?? '';
    if (kind.isNotEmpty) return kind;
    final call = callId?.trim() ?? '';
    return call.isNotEmpty ? call : 'tool';
  }
  final String status;
  final String? sessionId;
  final String? callId;
  final String? agent;
  final String? mode;
  final dynamic failure;
  final dynamic diagnostic;
  final dynamic output;
  final int? startedAtUnixMs;
  final int? elapsedMs;
  final dynamic result;
  final dynamic arguments;
  final bool argumentsAvailable;
  final bool resultAvailable;

  bool get isActive =>
      status == 'running' || status == 'waiting' || status == 'cancelling';
  bool get isSucceeded => status == 'succeeded';
  bool get isFailed => status == 'failed';
  bool get isCancelled => status == 'cancelled' || status == 'interrupted';

  factory ExecutionSnapshotItem.fromJson(Map<String, dynamic> json) {
    return ExecutionSnapshotItem(
      executionId: (json['execution_id'] ?? '').toString(),
      tool: (json['tool'] ?? '').toString(),
      subjectKind: json['subject'] is Map ? (json['subject'] as Map)['kind']?.toString() : null,
      status: (json['status'] ?? 'running').toString().toLowerCase(),
      sessionId: json['session_id']?.toString(),
      callId: json['call_id']?.toString(),
      agent: json['agent']?.toString(),
      mode: json['mode']?.toString(),
      failure: json['failure'],
      diagnostic: json['diagnostic'],
      output: json['output'],
      startedAtUnixMs: (json['started_at_unix_ms'] as num?)?.toInt(),
      elapsedMs: (json['elapsed_ms'] as num?)?.toInt(),
      result: json['result'],
      arguments: json['arguments'],
      argumentsAvailable: json['arguments_available'] == true,
      resultAvailable: json['result_available'] == true,
    );
  }
}

class ExecutionListResponse {
  const ExecutionListResponse({
    this.items = const [],
    this.nextCursor,
    this.rowsRevision,
  });

  final List<ExecutionSnapshotItem> items;
  final String? nextCursor;
  final String? rowsRevision;

  factory ExecutionListResponse.fromJson(dynamic data) {
    if (data is! Map<String, dynamic>) {
      return const ExecutionListResponse();
    }
    final rawItems = data['items'];
    final witness = data['witness'] is Map ? data['witness'] as Map : null;
    return ExecutionListResponse(
      items: rawItems is List
          ? rawItems
              .whereType<Map>()
              .map((m) => ExecutionSnapshotItem.fromJson(Map<String, dynamic>.from(m)))
              .toList()
          : const [],
      nextCursor: data['next_cursor']?.toString(),
      rowsRevision: witness?['rows_revision']?.toString(),
    );
  }
}

/// One row from POST /api/v1/sessions/{id}/audit/requests (attempts[]).
class AuditAttemptItem {
  const AuditAttemptItem({
    this.requestHash,
    this.sequence,
    this.callId,
    this.epoch,
    this.turn,
    this.round,
    this.status,
    this.completion = 'pending',
    this.responseStatus,
    this.startedAtMs,
    this.endedAtMs,
    this.firstTokenMs,
    this.generationMs,
    this.usage = const {},
    this.sentRequest,
    this.response,
    this.responseRaw,
    this.modelName,
  });

  final String? requestHash;
  final int? sequence;
  final String? callId;
  final int? epoch;
  final int? turn;
  final int? round;
  final String? status;
  final String completion;
  final int? responseStatus;
  final int? startedAtMs;
  final int? endedAtMs;
  final int? firstTokenMs;
  final int? generationMs;
  final Map<String, dynamic> usage;
  final dynamic sentRequest;
  final dynamic response;
  final dynamic responseRaw;
  final String? modelName;

  int? get inputTokens => (usage['input_tokens'] as num?)?.toInt();
  int? get outputTokens => (usage['output_tokens'] as num?)?.toInt();
  int? get totalTokens => (usage['total_tokens'] as num?)?.toInt();
  int? get cacheReadTokens => (usage['cache_read_tokens'] as num?)?.toInt();
  int? get cacheWriteTokens => (usage['cache_write_tokens'] as num?)?.toInt();

  bool get isFailed =>
      completion == 'failed' || (responseStatus != null && responseStatus! >= 400);

  factory AuditAttemptItem.fromJson(Map<String, dynamic> json) {
    final sent = json['sent_request'];
    String? reqModel;
    if (sent is Map && sent['model'] != null) {
      reqModel = sent['model'].toString();
    }
    return AuditAttemptItem(
      requestHash: json['request_hash']?.toString(),
      sequence: (json['sequence'] as num?)?.toInt(),
      callId: json['call_id']?.toString(),
      epoch: (json['epoch'] as num?)?.toInt(),
      turn: (json['turn'] as num?)?.toInt(),
      round: (json['round'] as num?)?.toInt(),
      status: json['status']?.toString(),
      completion: (json['completion'] ?? 'pending').toString().toLowerCase(),
      responseStatus: (json['response_status'] as num?)?.toInt(),
      startedAtMs: (json['started_at_ms'] as num?)?.toInt(),
      endedAtMs: (json['ended_at_ms'] as num?)?.toInt(),
      firstTokenMs: (json['first_token_ms'] as num?)?.toInt(),
      generationMs: (json['generation_ms'] as num?)?.toInt(),
      usage: json['usage'] is Map
          ? Map<String, dynamic>.from(json['usage'] as Map)
          : const {},
      sentRequest: sent,
      response: json['response'],
      responseRaw: json['response_raw'],
      modelName: reqModel,
    );
  }
}

class AuditRequestsResponse {
  const AuditRequestsResponse({
    this.status = 'missing',
    this.attempts = const [],
    this.selectedRequestHash,
  });

  final String status;
  final List<AuditAttemptItem> attempts;
  final String? selectedRequestHash;

  bool get isMissing => status == 'missing' || status == 'omitted';

  factory AuditRequestsResponse.fromJson(dynamic data) {
    if (data is! Map<String, dynamic>) {
      return const AuditRequestsResponse();
    }
    final rawAttempts = data['attempts'];
    return AuditRequestsResponse(
      status: (data['status'] ?? 'missing').toString().toLowerCase(),
      attempts: rawAttempts is List
          ? rawAttempts
              .whereType<Map>()
              .map((m) => AuditAttemptItem.fromJson(Map<String, dynamic>.from(m)))
              .toList()
          : const [],
      selectedRequestHash: data['selected_request_hash']?.toString(),
    );
  }
}
