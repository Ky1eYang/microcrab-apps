import 'dart:io';
import 'dart:async';

import 'package:material_ui/material_ui.dart';

import '../auth/cookie_extractor.dart';
import '../auth/credential_store.dart';
import '../auth/server_profile.dart';
import 'android_sandbox_host.dart';
import 'api_client.dart';
import 'global_ws_client.dart';
import 'models.dart';
import 'session_reducer.dart';
import 'session_ws_client.dart';
import 'vault_key.dart';
import 'ws_transport.dart';

enum AppAuthStage {
  loading,
  signedOut,
  authenticated,
}

/// Outcome of probing a server with GET /api/v1/identity and no Cookie.
enum NoAuthProbeResult {
  connected,
  loginRequired,
  failed,
}

/// 4-tier error scopes matching the non-intrusive error hierarchy.
enum UiErrorScope {
  /// L1: inline composer or message-send error.
  composer,

  /// L1: inline interactive card submission error.
  card,

  /// L2: transient 3-second floating toast.
  toast,

  /// L3: single-line session stream notice at top of transcript.
  sessionStream,

  /// L4: subtle 28dp server connection micro-bar below top bar.
  serverConnection,
}

enum SessionConnectionStatus {
  idle,
  connected,
  reconnecting,
  disconnected,
}

/// Scoped, user-friendly error entry with optional raw detail for diagnostics.
class UiError {
  const UiError({
    required this.scope,
    required this.message,
    this.detail,
    this.sessionId,
    this.cardId,
    this.code,
    this.count = 1,
  });

  final UiErrorScope scope;
  final String message;
  final String? detail;
  final String? sessionId;
  final String? cardId;
  final String? code;
  final int count;

  UiError increment() => UiError(
        scope: scope,
        message: message,
        detail: detail,
        code: code,
        sessionId: sessionId,
        cardId: cardId,
        count: count + 1,
      );
}

/// Draft run-target preset used on the draft-first home screen before the
/// first message lazily creates a server session.
class DraftRunTarget {
  const DraftRunTarget({
    this.projectId,
    this.agent,
    this.mode,
    this.component,
    this.modelSelection,
  });

  final String? projectId;
  final String? agent;
  final String? mode;
  final String? component;
  final ModelSelection? modelSelection;

  bool get isChatOnly => projectId == null;

  DraftRunTarget copyWith({
    String? projectId,
    bool clearProject = false,
    String? agent,
    bool clearAgent = false,
    String? mode,
    bool clearMode = false,
    String? component,
    bool clearComponent = false,
    ModelSelection? modelSelection,
    bool clearModelSelection = false,
  }) {
    return DraftRunTarget(
      projectId: clearProject ? null : (projectId ?? this.projectId),
      agent: clearAgent ? null : (agent ?? this.agent),
      mode: clearMode ? null : (mode ?? this.mode),
      component: clearComponent ? null : (component ?? this.component),
      modelSelection: clearModelSelection ? null : (modelSelection ?? this.modelSelection),
    );
  }
}

/// Server error code returned when a session has no model and the server has
/// no default model (server 0.9.20+ optional provider).
const String kModelSelectionRequiredCode = 'model_selection_required';

/// Composer prompt shown instead of the raw server error.
const String kModelSelectionRequiredMessage =
    'No model is selected. Choose a model to continue.';

const String kProjectHostOfflineMessage =
    'Project host is offline/disconnected. Reconnect the gRPC host to continue this session.';

bool _isHostOfflineError(ApiException e) {
  final code = e.code.toLowerCase();
  final message = e.message.toLowerCase();
  return code.contains('host_detached') ||
      code.contains('host_offline') ||
      code.contains('host_unavailable') ||
      message.contains('host_detached') ||
      message.contains('host is disconnected') ||
      message.contains('host detached') ||
      message.contains('host is offline');
}

/// Converts raw exceptions (including ApiException) into concise, user-friendly
/// messages without exposing raw `ApiException(...)` strings.
String friendlyErrorMessage(Object error, {String? fallback}) {
  if (error is ApiException) {
    if (error.code == kModelSelectionRequiredCode) {
      return kModelSelectionRequiredMessage;
    }
    if (error.code == 'vault_locked') {
      return "Secrets in this session are locked on this device. Secrets saved by another client, such as a web browser, can't be unlocked here.";
    }
    if (error.isOriginNotAllowed) {
      return 'Server rejected this app origin (403). Check allowed_origins on the server.';
    }
    if (error.isUnauthenticated) {
      return 'Session expired. Please sign in again.';
    }
    if (error.kind == AuthFailureKind.network) {
      return 'Cannot reach the server. Check your connection and try again.';
    }
    final cleanMsg = error.message.trim();
    if (cleanMsg.isNotEmpty) {
      return error.code.isNotEmpty && !cleanMsg.contains(error.code)
          ? '$cleanMsg (${error.code})'
          : cleanMsg;
    }
    return fallback ?? 'Server request failed (HTTP ${error.statusCode}).';
  }
  final raw = error.toString();
  if (raw.startsWith('Bad state: ')) {
    return raw.substring('Bad state: '.length);
  }
  return fallback ?? raw;
}

/// Top-level application state & protocol coordinator for microcrab mobile.
class AppController extends ChangeNotifier {
  AppController({
    required this.credentialStore,
    required this.cookieExtractor,
    this._httpTransportFactory,
    this._wsConnector,
    this._hostBackend,
    this._allowAndroidSandbox,
    this.sandboxBaseDir,
    CallerVaultKeyStore? vaultKeyStore,
  }) : _vaultKeyStore = vaultKeyStore ?? CallerVaultKeyStore();

  /// Overrides the app-private sandbox base directory (tests).
  final Directory? sandboxBaseDir;

  /// Per-(server, owner) caller Vault key (mobile-generated seed).
  final CallerVaultKeyStore _vaultKeyStore;

  Future<String?> callerVaultKeyHex() async {
    final profile = _activeProfile;
    final identity = _identity;
    if (profile == null || identity == null) return null;
    final owner = identity.id.isNotEmpty ? identity.id : identity.userId;
    if (owner.isEmpty) return null;
    try {
      return await _vaultKeyStore.keyHex(
        serverId: profile.id,
        apiBase: profile.baseUri,
        owner: owner,
      );
    } catch (_) {
      return null;
    }
  }
  Directory? _sandboxBase;
  final AndroidHostBackend? _hostBackend;
  final bool? _allowAndroidSandbox;

  bool get canCreateAndroidSandbox => _allowAndroidSandbox ?? Platform.isAndroid;

  String get _currentOwnerId {
    final id = _identity;
    if (id != null) {
      if (id.id.isNotEmpty) return id.id;
      if (id.userId.isNotEmpty) return id.userId;
    }
    return 'anonymous';
  }

  Future<Directory> _sandboxBaseDirectory() async {
    final override = sandboxBaseDir;
    if (override != null) return override;
    return _sandboxBase ??= await defaultSandboxBaseDir();
  }

  static const draftNewSessionKey = '__draft_new__';

  final CredentialStore credentialStore;
  final CookieExtractor cookieExtractor;
  final HttpTransport Function()? _httpTransportFactory;
  final WsConnector? _wsConnector;

  HttpTransport _createHttpTransport(ServerProfile profile) =>
      _httpTransportFactory?.call() ?? DartIoHttpTransport(profile: profile);

  WsConnector _createWsConnector(ServerProfile profile) =>
      _wsConnector ?? DartIoWsConnector(profile: profile);

  AppAuthStage _authStage = AppAuthStage.loading;
  ThemeMode _themeMode = ThemeMode.system;
  bool _sidebarPinned = true;
  ModelCatalogResponse? _modelCatalog;
  bool _loadingModels = false;
  List<ServerProfile> _profiles = const [];
  ServerProfile? _activeProfile;
  String? _sessionCookie;
  IdentityInfo? _identity;
  bool _canReturnToWorkspace = false;

  AuthFailureKind? _authErrorKind;
  String? _authErrorMessage;
  final Map<UiErrorScope, UiError> _errors = {};
  UiError? _pendingToast;

  final Map<String, AgentCatalog> _projectAgentCatalogs = {};
  DraftRunTarget _draftTarget = const DraftRunTarget();

  /// Last model the user picked or that a session on this server used; only
  /// consulted when the server reports no default model.
  ModelSelection? _rememberedModelSelection;

  /// Incremented to ask the UI to open the model picker.
  int _modelPickerRequestSeq = 0;

  /// Action deferred until the user chooses a model.
  _ModelSelectionRetry? _modelSelectionRetry;

  /// Full draft text currently being sent (the session title is truncated).
  String? _draftSendText;

  List<NativeProject> _projects = const [];
  List<NativeSession> _sessions = const [];
  Set<String> _pinnedSessionIds = const {};
  Map<String, String> _drafts = const {};
  String _searchQuery = '';
  String? _selectedSessionId;
  bool _busy = false;
  bool _creatingSession = false;
  bool _sendingDraft = false;
  String? _failedSendText;
  String? _failedSendSessionId;
  String? _failedSendOperationId;
  final Map<String, String> _pendingOperations = {};

  MicrocrabApiClient? _apiClient;
  GlobalWsClient? _globalWs;
  SessionWsClient? _sessionWs;
  SessionTranscriptState _transcript = const SessionTranscriptState();
  final Set<String> _runtimeOpenedSessions = <String>{};
  // In-flight PUT /runtime per Session so concurrent calls share one request.
  final Map<String, Future<void>> _runtimeOpenInFlight = <String, Future<void>>{};
  // Session diagnostics kept per Session so WS reconnects preserve history.
  final Map<String, List<SessionDiagnosticEvent>> _diagnosticsBySession =
      <String, List<SessionDiagnosticEvent>>{};
  // Last time the local Android Sandbox host answered a server `recovery` request.
  final Map<String, int> _sandboxRecoveredAtMs = <String, int>{};
  // Local slash command feedback kept per Session across WS state updates.
  final Map<String, List<NativeMessage>> _slashNotices = <String, List<NativeMessage>>{};
  int _slashNoticeSeq = 0;
  final Map<String, int> _slashFeedbackSeen = <String, int>{};
  final Map<String, String> _slashReceiptFeedback = <String, String>{};
  final Map<String, String> _lastSlashCommand = <String, String>{};
  final Set<String> _offlineProjectSessions = <String>{};
  SessionConnectionStatus _connectionStatus = SessionConnectionStatus.idle;

  void _rememberDiagnostics(String sessionId, SessionTranscriptState state) {
    if (state.sessionId != null && state.sessionId != sessionId) return;
    final known = _diagnosticsBySession[sessionId] ?? const <SessionDiagnosticEvent>[];
    if (state.diagnosticEvents.length >= known.length) {
      _diagnosticsBySession[sessionId] = state.diagnosticEvents;
    }
  }

  SessionTranscriptState _restoreDiagnostics(String sessionId, SessionTranscriptState state) {
    final known = _diagnosticsBySession[sessionId];
    if (known == null || known.isEmpty) return state;
    String key(SessionDiagnosticEvent e) => '${e.timestampMs}|${e.kind}|${e.summary}|${e.detail}';
    final present = state.diagnosticEvents.map(key).toSet();
    final missing = known.where((e) => !present.contains(key(e))).toList();
    if (missing.isEmpty) return state;
    final merged = [...missing, ...state.diagnosticEvents]
      ..sort((a, b) => a.timestampMs.compareTo(b.timestampMs));
    final bounded = merged.length > 50 ? merged.sublist(merged.length - 50) : merged;
    return state.copyWith(diagnosticEvents: bounded);
  }

  void _onSandboxRecovered(String sessionId) {
    _sandboxRecoveredAtMs[sessionId] = DateTime.now().millisecondsSinceEpoch;
    final ws = _sessionWs;
    if (ws != null && ws.sessionId == sessionId) {
      ws.clearHostDetached();
    }
    if (_selectedSessionId == sessionId && _transcript.hostDetached) {
      _transcript = _transcript.copyWith(hostDetached: false);
      notifyListeners();
    }
  }

  bool _runtimeAlreadyOpen(String sessionId) =>
      _runtimeOpenedSessions.contains(sessionId) &&
      !(_transcript.sessionId == sessionId && _transcript.hostDetached) &&
      !_offlineProjectSessions.contains(sessionId);

  Future<void> _openRuntimeDeduped(MicrocrabApiClient client, String sessionId) {
    final pending = _runtimeOpenInFlight[sessionId];
    if (pending != null) return pending;
    late final Future<void> future;
    future = client.openSession(sessionId).then((_) {
      // A new session can subscribe before its runtime exists. Its initial
      // vault.unlock is then rejected with agent_init_deferred.
      final ws = _sessionWs;
      if (ws != null && ws.sessionId == sessionId && ws.isConnected) {
        unawaited(ws.onRuntimeOpened());
      }
    }).whenComplete(() {
      if (identical(_runtimeOpenInFlight[sessionId], future)) {
        _runtimeOpenInFlight.remove(sessionId);
      }
    });
    _runtimeOpenInFlight[sessionId] = future;
    return future;
  }

  void _ingestSlashTurnFeedback(String sessionId, SessionTranscriptState next) {
    if (next.sessionId != null && next.sessionId != sessionId) return;
    final seen = _slashFeedbackSeen[sessionId] ?? 0;
    if (next.slashFeedbackSeq <= seen) return;
    _slashFeedbackSeen[sessionId] = next.slashFeedbackSeq;
    var text = next.slashFeedback?.trim() ?? '';
    if (text.isEmpty) return;
    final command = _lastSlashCommand[sessionId];
    if (!text.startsWith('/') && command != null && command.isNotEmpty) {
      text = '/$command: $text';
    }
    final fromReceipt = _slashReceiptFeedback.remove(sessionId);
    if (fromReceipt != null && fromReceipt == text) return;
    _recordSlashNotice(sessionId, text);
  }

  SessionTranscriptState _withSlashNotices(SessionTranscriptState state) {
    final id = state.sessionId ?? _selectedSessionId;
    final notices = id == null ? null : _slashNotices[id];
    if (notices == null || notices.isEmpty) return state;
    final existing = state.messages.map((m) => m.id).toSet();
    final extra = notices.where((n) => !existing.contains(n.id)).toList();
    if (extra.isEmpty) return state;
    return state.copyWith(messages: [...state.messages, ...extra]);
  }

  void _recordSlashNotice(String sessionId, String text) {
    final trimmed = text.trim();
    if (trimmed.isEmpty) return;
    _slashNoticeSeq++;
    final list = _slashNotices.putIfAbsent(sessionId, () => <NativeMessage>[]);
    list.add(NativeMessage(
      id: 'local-slash-notice-$_slashNoticeSeq',
      role: 'assistant',
      text: trimmed,
    ));
    if (list.length > 20) list.removeRange(0, list.length - 20);
  }
  Timer? _reconnectTimer;
  int _reconnectAttempt = 0;
  Timer? _globalReconnectTimer;
  int _globalReconnectAttempt = 0;
  bool _disposed = false;

  AppAuthStage get authStage => _authStage;
  ThemeMode get themeMode => _themeMode;
  List<ServerProfile> get profiles => List.unmodifiable(_profiles);
  ServerProfile? get activeProfile => _activeProfile;
  IdentityInfo? get identity => _identity;
  bool get isNoAuthMode => _authStage == AppAuthStage.authenticated && (_sessionCookie == null || _sessionCookie!.isEmpty);
  bool get canReturnToWorkspace => _canReturnToWorkspace;
  AuthFailureKind? get authErrorKind => _authErrorKind;
  String? get authErrorMessage => _authErrorMessage;
  DraftRunTarget get draftTarget => _draftTarget;
  SessionConnectionStatus get connectionStatus => _connectionStatus;

  /// Backward-compatible summary error getter (reads L1 composer, L3 sessionStream, or L4 serverConnection).
  String? get bannerError {
    final comp = uiErrorFor(UiErrorScope.composer);
    if (comp != null) return comp.message;
    final stream = uiErrorFor(UiErrorScope.sessionStream);
    if (stream != null) return stream.message;
    final conn = uiErrorFor(UiErrorScope.serverConnection);
    if (conn != null) return conn.message;
    return null;
  }

  UiError? uiErrorFor(UiErrorScope scope, {String? cardId}) {
    final err = _errors[scope];
    if (err == null) return null;
    if ((scope == UiErrorScope.composer || scope == UiErrorScope.sessionStream || scope == UiErrorScope.card) &&
        err.sessionId != null &&
        err.sessionId != _selectedSessionId) {
      return null;
    }
    if (cardId != null && err.cardId != null && err.cardId != cardId) {
      return null;
    }
    return err;
  }

  UiError? get pendingToast => _pendingToast;

  UiError? consumePendingToast() {
    final t = _pendingToast;
    _pendingToast = null;
    return t;
  }

  List<NativeProject> get projects => List.unmodifiable(_projects);
  List<NativeSession> get sessions => List.unmodifiable(_sessions);
  Set<String> get pinnedSessionIds => Set.unmodifiable(_pinnedSessionIds);
  String get searchQuery => _searchQuery;
  String? get selectedSessionId => _selectedSessionId;
  bool get busy => _busy;
  bool get creatingSession => _creatingSession || _sendingDraft;
  bool get isSessionSocketConnected => _sessionWs?.isConnected == true;
  SessionTranscriptState get transcript => _withSlashNotices(_transcript);
  String? get failedSendText =>
      _failedSendSessionId == _selectedSessionId ? _failedSendText : null;

  NativeSession? get selectedSession {
    if (_selectedSessionId == null) return null;
    for (final s in _sessions) {
      if (s.id == _selectedSessionId) return s;
    }
    return _transcript.sessionMeta;
  }

  AgentCatalog? cachedProjectCatalog(String projectId) => _projectAgentCatalogs[projectId];

  String draftForSession(String sessionId) => _drafts[sessionId] ?? '';
  String get draftNewSessionText => _drafts[draftNewSessionKey] ?? '';

  /// Returns non-archived sessions filtered by [searchQuery], pinned first,
  /// then ordered by most recently updated.
  List<NativeSession> get filteredSessions {
    final q = _searchQuery.trim().toLowerCase();
    final visible = _sessions.where((s) => !s.archived).where((s) {
      if (q.isEmpty) return true;
      return s.displayTitle.toLowerCase().contains(q) ||
          (s.agent?.toLowerCase().contains(q) ?? false) ||
          (s.model?.toLowerCase().contains(q) ?? false);
    }).toList();

    visible.sort((a, b) {
      final aPinned = _pinnedSessionIds.contains(a.id);
      final bPinned = _pinnedSessionIds.contains(b.id);
      if (aPinned != bPinned) return aPinned ? -1 : 1;
      return b.updatedAtMs.compareTo(a.updatedAtMs);
    });
    return visible;
  }

  void _setUiError(
    UiErrorScope scope,
    String message, {
    String? detail,
    String? sessionId,
    String? cardId,
    String? code,
  }) {
    final existing = _errors[scope];
    if (existing != null &&
        existing.message == message &&
        existing.sessionId == sessionId &&
        existing.cardId == cardId) {
      _errors[scope] = existing.increment();
    } else {
      _errors[scope] = UiError(
        scope: scope,
        message: message,
        detail: detail,
        sessionId: sessionId,
        cardId: cardId,
        code: code,
      );
    }
    if (scope == UiErrorScope.toast) {
      _pendingToast = _errors[scope];
    }
  }

  void clearUiError(UiErrorScope scope) {
    var changed = _errors.remove(scope) != null;
    if (scope == UiErrorScope.sessionStream) {
      if (_sessionWs != null) {
        _sessionWs!.clearLastError();
      } else if (_transcript.lastError != null) {
        _transcript = _transcript.copyWith(clearError: true);
        changed = true;
      }
    }
    if (changed) {
      notifyListeners();
    }
  }

  void clearBannerError() {
    _errors.remove(UiErrorScope.composer);
    _errors.remove(UiErrorScope.sessionStream);
    _errors.remove(UiErrorScope.serverConnection);
    _failedSendText = null;
    _failedSendSessionId = null;
    notifyListeners();
  }

  void showToast(String message) {
    _setUiError(UiErrorScope.toast, message);
    notifyListeners();
  }

  bool get sidebarPinned => _sidebarPinned;
  ModelCatalogResponse? get modelCatalog => _modelCatalog;
  bool get loadingModels => _loadingModels;

  /// Effective model selection for the active session (or draft home).
  ModelSelection? get effectiveModelSelection {
    final session = selectedSession;
    if (session != null) {
      return session.modelSelection ?? _modelCatalog?.defaultModelSelection;
    }
    return _draftTarget.modelSelection ?? _modelCatalog?.defaultModelSelection;
  }

  /// Human-readable label for the composer model pill (e.g. "GPT-5 · High").
  String get currentModelLabel {
    final sel = effectiveModelSelection;
    if (sel != null) {
      final choice = _modelCatalog?.findChoice(sel);
      final base = choice?.name ?? sel.model;
      final v = sel.normalizedVariant;
      if (v != null) {
        return '$base · ${ModelSelection.formatVariantLabel(v)}';
      }
      return base;
    }
    final fallback = selectedSession?.model;
    if (fallback != null && fallback.trim().isNotEmpty) {
      return fallback.trim();
    }
    return 'Default model';
  }

  bool get hasNonDefaultModelVariant =>
      effectiveModelSelection?.normalizedVariant != null;

  Future<void> setSidebarPinned(bool pinned) async {
    if (_sidebarPinned == pinned) return;
    _sidebarPinned = pinned;
    notifyListeners();
    await credentialStore.saveSidebarPinned(pinned);
  }

  Future<void> setThemeMode(ThemeMode mode) async {
    if (_themeMode == mode) return;
    _themeMode = mode;
    notifyListeners();
    await credentialStore.saveThemeMode(switch (mode) {
      ThemeMode.light => 'light',
      ThemeMode.dark => 'dark',
      ThemeMode.system => 'system',
    });
  }

  int get modelPickerRequestSeq => _modelPickerRequestSeq;

  bool get awaitingModelSelection => _modelSelectionRetry != null;

  /// Model to send when creating a session: the user's draft pick, else the
  /// server-reported default for the target (settings / model catalog), else
  /// the remembered selection. Null lets the server apply its own default.
  Future<ModelSelection?> _creationModelSelection(
    MicrocrabApiClient client, {
    String? projectId,
  }) async {
    final picked = _draftTarget.modelSelection;
    if (picked != null) return picked;
    try {
      final defaults = projectId != null
          ? await client.getProjectSessionDefaults(projectId)
          : await client.getUserSessionDefaults();
      if (defaults.modelSelection != null) return defaults.modelSelection;
    } catch (_) {
      // Defaults are optional.
    }
    final catalog = _modelCatalog ?? await loadModels();
    return catalog?.defaultModelSelection ?? _rememberedModelSelection;
  }

  void _rememberModel(ModelSelection? selection) {
    if (selection != null) _rememberedModelSelection = selection;
  }

  bool _isModelSelectionRequired(Object e) =>
      e is ApiException && e.code == kModelSelectionRequiredCode;

  /// Records a clear prompt and asks the UI to open the model picker.
  void _promptModelSelection(_ModelSelectionRetry retry, {required String? sessionId}) {
    _modelSelectionRetry = retry;
    _setUiError(
      UiErrorScope.composer,
      kModelSelectionRequiredMessage,
      code: kModelSelectionRequiredCode,
      sessionId: sessionId,
    );
    _modelPickerRequestSeq++;
    notifyListeners();
  }

  /// Called after the user picks a model; retries the deferred action once.
  void _retryAfterModelSelection() {
    final retry = _modelSelectionRetry;
    if (retry == null) return;
    _modelSelectionRetry = null;
    scheduleMicrotask(() async {
      if (_disposed) return;
      if (retry.sessionId == null) {
        if (_selectedSessionId != null) return;
        if (retry.text.trim().isEmpty) return;
        await sendDraftMessage(retry.text);
      } else {
        if (_selectedSessionId != retry.sessionId) return;
        await sendMessage(retry.text);
      }
    });
  }

  /// Ensures a session without a model gets one before a model-dependent
  /// command. Returns false when no selection is known (caller proceeds and
  /// handles the server's model_selection_required).
  Future<bool> _ensureSessionModel(String sessionId) async {
    final client = _apiClient;
    if (client == null) return false;
    final session = _sessions.where((s) => s.id == sessionId).firstOrNull ??
        (_transcript.sessionId == sessionId ? _transcript.sessionMeta : null);
    if (session == null || session.modelSelection != null) return true;
    if (session.model != null && session.model!.trim().isNotEmpty) return true;
    ModelSelection? candidate = _draftTarget.modelSelection;
    if (candidate == null) {
      final catalog = _modelCatalog ?? await loadModels();
      candidate = catalog?.defaultModelSelection ?? _rememberedModelSelection;
    }
    if (candidate == null) return false;
    try {
      var revision = session.revision;
      try {
        final updated = await client.setSessionModel(
          sessionId,
          expectedRevision: revision,
          selection: candidate,
        );
        _applyUpdatedSession(updated);
      } on ApiException catch (e) {
        if (e.statusCode != 409 && e.code != 'revision_conflict') rethrow;
        final latest = await client.listSessions();
        final refreshed = latest.where((s) => s.id == sessionId).firstOrNull;
        if (refreshed == null) return false;
        if (refreshed.modelSelection != null) {
          _sessions = latest;
          notifyListeners();
          return true;
        }
        revision = refreshed.revision;
        final updated = await client.setSessionModel(
          sessionId,
          expectedRevision: revision,
          selection: candidate,
        );
        _applyUpdatedSession(updated);
      }
      _rememberModel(candidate);
      return true;
    } catch (_) {
      return false;
    }
  }

  void setDraftTarget(DraftRunTarget target) {
    _draftTarget = target;
    notifyListeners();
  }

  void setDraftModelSelection(ModelSelection? selection) {
    _draftTarget = _draftTarget.copyWith(
      modelSelection: selection,
      clearModelSelection: selection == null,
    );
    _rememberModel(selection);
    notifyListeners();
    if (selection != null && _selectedSessionId == null) {
      _retryAfterModelSelection();
    }
  }

  Future<ModelCatalogResponse?> loadModels({bool force = false}) async {
    final client = _apiClient;
    if (client == null) return null;
    if (!force && _modelCatalog != null && _modelCatalog!.items.isNotEmpty) {
      return _modelCatalog;
    }
    _loadingModels = true;
    if (!_disposed) notifyListeners();
    try {
      final catalog = await client.listModels();
      if (_disposed) return null;
      _modelCatalog = catalog;
      return catalog;
    } catch (_) {
      return _modelCatalog;
    } finally {
      _loadingModels = false;
      if (!_disposed) notifyListeners();
    }
  }

  /// Hot-switches the active session's primary model & reasoning variant.
  /// Automatically refreshes session revision and retries once on 409 conflict.
  /// Returns null on success or a friendly inline error message on failure.
  Future<String?> updateSessionModel(ModelSelection selection) async {
    final client = _apiClient;
    final session = selectedSession;
    if (client == null || session == null) {
      return 'No active session selected.';
    }

    Future<NativeSession> applyWithRevision(int revision) {
      return client.setSessionModel(
        session.id,
        expectedRevision: revision,
        selection: selection,
      );
    }

    try {
      final updated = await applyWithRevision(session.revision);
      _applyUpdatedSession(updated);
      _rememberModel(selection);
      _retryAfterModelSelection();
      return null;
    } on ApiException catch (e) {
      if (e.statusCode == 409 || e.code == 'revision_conflict') {
        // Refresh session list once to pick up latest revision and retry.
        try {
          final latestList = await client.listSessions();
          _sessions = latestList;
          final refreshed = _sessions.where((s) => s.id == session.id).firstOrNull;
          if (refreshed != null) {
            final updated = await applyWithRevision(refreshed.revision);
            _applyUpdatedSession(updated);
            _rememberModel(selection);
            _retryAfterModelSelection();
            return null;
          }
        } on ApiException catch (retryErr) {
          if (retryErr.statusCode == 409 || retryErr.code == 'revision_conflict') {
            return 'Session was updated on another device. Please try again.';
          }
          return friendlyErrorMessage(retryErr, fallback: "Couldn't switch model. Try again.");
        } catch (_) {
          return 'Session was updated on another device. Please try again.';
        }
        return 'Session was updated on another device. Please try again.';
      }
      return friendlyErrorMessage(e, fallback: "Couldn't switch model. Try again.");
    } catch (e) {
      return friendlyErrorMessage(e, fallback: "Couldn't switch model. Try again.");
    }
  }

  void _applyUpdatedSession(NativeSession updated) {
    _sessions = [
      for (final s in _sessions) s.id == updated.id ? updated : s,
    ];
    if (_transcript.sessionId == updated.id) {
      _transcript = _transcript.copyWith(sessionMeta: updated);
    }
    notifyListeners();
  }

  /// Trace Inspector API delegates.
  Future<DisplayObservationsResponse> queryDisplayObservations(
    String sessionId, {
    int? after,
    int? highWater,
    int? limit,
    String? historyLineage,
  }) {
    final client = _apiClient;
    if (client == null) {
      return Future.value(const DisplayObservationsResponse(coverage: 'unavailable'));
    }
    return client.queryDisplayObservations(
      sessionId,
      after: after,
      highWater: highWater,
      limit: limit,
      historyLineage: historyLineage,
    );
  }

  Future<ExecutionListResponse> listExecutions(
    String sessionId, {
    String? cursor,
    int limit = 64,
    String? expectedRevision,
  }) {
    final client = _apiClient;
    if (client == null) {
      return Future.value(const ExecutionListResponse());
    }
    return client.listExecutions(
      sessionId,
      cursor: cursor,
      limit: limit,
      expectedRevision: expectedRevision,
    );
  }

  Future<Map<String, dynamic>> getExecutionContent(
    String sessionId,
    String executionId, {
    required String field,
    int? cursor,
    int? maxBytes,
  }) {
    final client = _apiClient;
    if (client == null) {
      return Future.value(const <String, dynamic>{});
    }
    return client.getExecutionContent(
      sessionId,
      executionId,
      field: field,
      cursor: cursor,
      maxBytes: maxBytes,
    );
  }

  Future<AuditRequestsResponse> queryAuditRequests(
    String sessionId, {
    required int epoch,
    int? turn,
    int? round,
  }) {
    final client = _apiClient;
    if (client == null) {
      return Future.value(const AuditRequestsResponse(status: 'missing'));
    }
    return client.queryAuditRequests(
      sessionId,
      epoch: epoch,
      turn: turn,
      round: round,
    );
  }

  Future<void> initialize() async {
    _authStage = AppAuthStage.loading;
    notifyListeners();

    final savedTheme = await credentialStore.loadThemeMode();
    _themeMode = switch (savedTheme) {
      'light' => ThemeMode.light,
      'dark' => ThemeMode.dark,
      _ => ThemeMode.system,
    };
    _sidebarPinned = (await credentialStore.loadSidebarPinned()) ?? true;

    _profiles = await credentialStore.loadProfiles();
    final activeId = await credentialStore.loadActiveServerId();
    if (_profiles.isNotEmpty) {
      _activeProfile = _profiles.firstWhere(
        (p) => p.id == activeId,
        orElse: () => _profiles.first,
      );
      await _tryRestoreSession(_activeProfile!);
    } else {
      _authStage = AppAuthStage.signedOut;
      notifyListeners();
    }
  }

  Future<ServerProfile> upsertServerProfile({
    String? id,
    required String label,
    required String serverUrl,
    required String originHeader,
    String? pinnedCertSha256,
    bool clearPinnedCert = false,
  }) async {
    final normalizedUrl = ServerProfile.normalizeServerUrl(serverUrl);
    final normalizedOrigin = originHeader.trim().isEmpty
        ? ServerProfile.deriveDefaultOrigin(normalizedUrl)
        : ServerProfile.normalizeOrigin(originHeader);
    final targetId = id ?? generateUuidV4();
    final existing = _profiles.where((p) => p.id == targetId).firstOrNull;
    final String? effectivePin;
    if (clearPinnedCert) {
      effectivePin = null;
    } else if (pinnedCertSha256 != null) {
      effectivePin = ServerProfile.normalizeCertSha256(pinnedCertSha256);
    } else {
      effectivePin = existing?.pinnedCertSha256;
    }
    final profile = ServerProfile(
      id: targetId,
      label: label.trim().isEmpty ? Uri.parse(normalizedUrl).host : label.trim(),
      serverUrl: normalizedUrl,
      originHeader: normalizedOrigin,
      pinnedCertSha256: effectivePin,
    );
    final next = [
      ..._profiles.where((p) => p.id != profile.id),
      profile,
    ];
    _profiles = next;
    _activeProfile = profile;
    _authErrorKind = null;
    _authErrorMessage = null;
    await credentialStore.saveProfiles(next);
    await credentialStore.saveActiveServerId(profile.id);
    notifyListeners();
    return profile;
  }

  /// Sets, rotates, or clears the active server's confirmed SHA-256 TLS pin
  /// and reconnects HTTP/WS clients when authenticated.
  Future<void> updateActiveServerTlsPin(String? rawPin) async {
    final active = _activeProfile;
    if (active == null) return;
    final normalized = ServerProfile.normalizeCertSha256(rawPin);
    final updated = normalized == null
        ? active.copyWith(clearPinnedCert: true)
        : active.copyWith(pinnedCertSha256: normalized);
    _profiles = [
      for (final p in _profiles) p.id == updated.id ? updated : p,
    ];
    _activeProfile = updated;
    await credentialStore.saveProfiles(_profiles);
    if (_authStage == AppAuthStage.authenticated) {
      await _disconnectSockets();
      _apiClient?.close();
      _apiClient = MicrocrabApiClient(
        profile: updated,
        sessionCookie: _sessionCookie,
        transport: _createHttpTransport(updated),
        vaultKeyProvider: callerVaultKeyHex,
      );
      try {
        await _connectGlobalWs();
        if (_selectedSessionId != null) {
          await _connectSessionWs(_selectedSessionId!);
        }
      } catch (e) {
        _setUiError(
          UiErrorScope.serverConnection,
          'Real-time updates unavailable after TLS pin update. Retrying…',
          detail: '$e',
        );
      }
    }
    notifyListeners();
  }

  Future<void> removeServerProfile(String profileId) async {
    final wasActive = _activeProfile?.id == profileId;
    _profiles = _profiles.where((p) => p.id != profileId).toList();
    await credentialStore.saveProfiles(_profiles);
    await credentialStore.deleteSessionCookie(profileId);
    if (wasActive) {
      await _disconnectSockets();
      _apiClient?.close();
      _apiClient = null;
      _activeProfile = _profiles.isNotEmpty ? _profiles.first : null;
      await credentialStore.saveActiveServerId(_activeProfile?.id);
      _selectedSessionId = null;
      _transcript = const SessionTranscriptState();
      _modelCatalog = null;
      _rememberedModelSelection = null;
      _modelSelectionRetry = null;
      _errors.clear();
      _canReturnToWorkspace = false;
      _authStage = AppAuthStage.signedOut;
    }
    notifyListeners();
  }

  /// Opens the server endpoint picker/login screen. Remembers whether we were
  /// already authenticated so pressing Android Back can return to the workspace.
  Future<void> openServerSwitcher() async {
    _canReturnToWorkspace = _authStage == AppAuthStage.authenticated && _activeProfile != null;
    _authStage = AppAuthStage.signedOut;
    _authErrorKind = null;
    _authErrorMessage = null;
    notifyListeners();
  }

  /// Returns from the server switcher back to the active authenticated workspace
  /// when the user presses Back without choosing a new server.
  void cancelServerSwitcher() {
    if (!_canReturnToWorkspace || _activeProfile == null || _apiClient == null) return;
    _canReturnToWorkspace = false;
    _authStage = AppAuthStage.authenticated;
    _authErrorKind = null;
    _authErrorMessage = null;
    notifyListeners();
  }

  Future<void> selectServerProfile(ServerProfile profile) async {
    await _disconnectSockets();
    _activeProfile = profile;
    _selectedSessionId = null;
    _transcript = const SessionTranscriptState();
    _draftTarget = const DraftRunTarget();
    _errors.clear();
    _failedSendText = null;
    _failedSendSessionId = null;
    _runtimeOpenedSessions.clear();
    _runtimeOpenInFlight.clear();
    _diagnosticsBySession.clear();
    _sandboxRecoveredAtMs.clear();
    _slashNotices.clear();
    _slashFeedbackSeen.clear();
    _slashReceiptFeedback.clear();
    _lastSlashCommand.clear();
    _offlineProjectSessions.clear();
    _canReturnToWorkspace = false;
    _authErrorKind = null;
    _authErrorMessage = null;
    await credentialStore.saveActiveServerId(profile.id);
    await _tryRestoreSession(profile);
  }

  Future<IdentityInfo> verifyCookieForProfile(
    ServerProfile profile,
    String? cookieToken,
  ) async =>
      (await _verifyIdentityWithHttpsUpgrade(profile, cookieToken)).identity;

  /// Probes GET /api/v1/identity.
  ///
  /// For cleartext `http://` profiles, sends **NO `Cookie` header** until
  /// HTTPS identity succeeds (preventing cookie leakage during HTTP→HTTPS
  /// upgrade redirects). Follows same-host `301`/`308` upgrades to `https://`,
  /// rejecting cross-host redirects, downgrades, and redirect loops.
  Future<({IdentityInfo identity, ServerProfile profile})> _verifyIdentityWithHttpsUpgrade(
    ServerProfile profile,
    String? cookieToken,
  ) async {
    var current = profile;
    final visited = <String>{current.baseUri.toString().toLowerCase()};
    var upgradedFromHttp = false;

    const maxRedirects = 3;
    for (var attempt = 0; attempt <= maxRedirects; attempt++) {
      final isHttp = current.baseUri.scheme.toLowerCase() == 'http';
      final probeCookie = isHttp ? null : cookieToken;
      final client = MicrocrabApiClient(
        profile: current,
        sessionCookie: probeCookie,
        transport: _createHttpTransport(current),
      );
      try {
        try {
          final identity = await client.getIdentity();
          if (upgradedFromHttp) {
            await _persistUpgradedProfile(current);
          }
          return (identity: identity, profile: current);
        } on ApiException catch (e) {
          if ((e.statusCode == 301 || e.statusCode == 308) && isHttp) {
            final location = e.details?['location']?.toString();
            final upgraded = current.httpsUpgradeForRedirect(e.statusCode, location);
            if (upgraded == null) rethrow;
            final nextKey = upgraded.baseUri.toString().toLowerCase();
            if (!visited.add(nextKey)) {
              throw ApiException(
                statusCode: e.statusCode,
                code: 'redirect_loop',
                message: 'Rejected HTTPS upgrade redirect loop for ${upgraded.serverUrl}',
                kind: AuthFailureKind.serverError,
                details: e.details,
              );
            }
            if (attempt >= maxRedirects) {
              throw ApiException(
                statusCode: e.statusCode,
                code: 'too_many_redirects',
                message: 'Too many redirects while upgrading ${current.serverUrl} to HTTPS',
                kind: AuthFailureKind.serverError,
                details: e.details,
              );
            }
            current = upgraded;
            upgradedFromHttp = true;
            await _persistUpgradedProfile(current);
            continue;
          }
          // If an explicit http:// server returned 401 (no HTTPS upgrade redirect)
          // and we have a saved cookie, verify with the cookie once.
          if (isHttp &&
              e.isUnauthenticated &&
              cookieToken != null &&
              cookieToken.isNotEmpty) {
            final authClient = MicrocrabApiClient(
              profile: current,
              sessionCookie: cookieToken,
              transport: _createHttpTransport(current),
            );
            try {
              final identity = await authClient.getIdentity();
              return (identity: identity, profile: current);
            } finally {
              authClient.close();
            }
          }
          rethrow;
        }
      } finally {
        client.close();
      }
    }

    throw ApiException(
      statusCode: 0,
      code: 'too_many_redirects',
      message: 'Too many redirects while connecting to ${profile.serverUrl}',
      kind: AuthFailureKind.serverError,
    );
  }

  Future<void> _persistUpgradedProfile(ServerProfile upgradedProfile) async {
    List<ServerProfile> replaceIn(List<ServerProfile> list) =>
        list.any((p) => p.id == upgradedProfile.id)
            ? [for (final p in list) p.id == upgradedProfile.id ? upgradedProfile : p]
            : [...list, upgradedProfile];
    final base = _profiles.isNotEmpty ? _profiles : await credentialStore.loadProfiles();
    _profiles = replaceIn(base);
    if (_activeProfile == null || _activeProfile?.id == upgradedProfile.id) {
      _activeProfile = upgradedProfile;
    }
    await credentialStore.saveProfiles(_profiles);
  }

  Future<void> completeWebViewLogin(
    ServerProfile profile,
    VerifiedWebViewLogin login,
  ) async {
    _activeProfile = profile;
    _sessionCookie = login.cookieToken;
    _identity = login.identity;
    _canReturnToWorkspace = false;
    _authErrorKind = null;
    _authErrorMessage = null;
    await credentialStore.saveActiveServerId(profile.id);
    await credentialStore.saveSessionCookie(profile.id, login.cookieToken);
    await _enterAuthenticatedWorkspace();
  }

  Future<NoAuthProbeResult> tryDirectConnectWithoutCookie(ServerProfile profile) async {
    final IdentityInfo identity;
    try {
      final probe = await _verifyIdentityWithHttpsUpgrade(profile, null);
      identity = probe.identity;
      profile = probe.profile;
    } on ApiException catch (e) {
      if (e.isUnauthenticated) {
        return NoAuthProbeResult.loginRequired;
      }
      _activeProfile = profile;
      _handleAuthException(e);
      if (e.kind == AuthFailureKind.network) {
        _authErrorMessage =
            'Cannot reach ${profile.serverUrl}: ${e.message}. '
            'Check the address, scheme (http:// vs https://) and that the server is running.';
      } else if (!e.isOriginNotAllowed) {
        _authErrorMessage =
            'Server ${profile.serverUrl} returned HTTP ${e.statusCode} (${e.code}): ${e.message}';
      }
      notifyListeners();
      return NoAuthProbeResult.failed;
    }

    _activeProfile = profile;
    _sessionCookie = null;
    _identity = identity;
    _canReturnToWorkspace = false;
    _authErrorKind = null;
    _authErrorMessage = null;
    await credentialStore.saveActiveServerId(profile.id);
    await credentialStore.deleteSessionCookie(profile.id);
    await _enterAuthenticatedWorkspace();
    return NoAuthProbeResult.connected;
  }

  Future<void> _tryRestoreSession(ServerProfile profile) async {
    final savedCookie = await credentialStore.loadSessionCookie(profile.id);
    if (savedCookie == null || savedCookie.isEmpty) {
      final probe = await tryDirectConnectWithoutCookie(profile);
      if (probe == NoAuthProbeResult.connected) return;
      if (probe == NoAuthProbeResult.loginRequired) {
        _authErrorKind = null;
        _authErrorMessage = null;
      }
      _authStage = AppAuthStage.signedOut;
      notifyListeners();
      return;
    }

    try {
      final probe = await _verifyIdentityWithHttpsUpgrade(profile, savedCookie);
      final identity = probe.identity;
      _activeProfile = probe.profile;
      _sessionCookie = savedCookie;
      _identity = identity;
      _authErrorKind = null;
      _authErrorMessage = null;
      await _enterAuthenticatedWorkspace();
    } on ApiException catch (e) {
      _handleAuthException(e);
      if (e.isUnauthenticated) {
        await credentialStore.deleteSessionCookie(profile.id);
      }
      _authStage = AppAuthStage.signedOut;
      notifyListeners();
    }
  }

  Future<void> _enterAuthenticatedWorkspace() async {
    final profile = _activeProfile!;
    final cookie = _sessionCookie;

    _apiClient?.close();
    _apiClient = MicrocrabApiClient(
      profile: profile,
      sessionCookie: cookie,
      transport: _createHttpTransport(profile),
      vaultKeyProvider: callerVaultKeyHex,
    );

    _errors.clear();
    _selectedSessionId = null;
    _transcript = const SessionTranscriptState();
    _pinnedSessionIds = await credentialStore.loadPinnedSessionIds(profile.id);
    _drafts = await credentialStore.loadDrafts(profile.id);
    _authStage = AppAuthStage.authenticated;
    _canReturnToWorkspace = false;
    notifyListeners();

    await refreshWorkspace();
    try {
      await _connectGlobalWs();
    } catch (e) {
      _setUiError(
        UiErrorScope.serverConnection,
        'Real-time updates unavailable. Retrying…',
        detail: 'Global WebSocket $_globalWsUri: $e',
      );
      notifyListeners();
    }
  }

  Future<void> refreshWorkspace() async {
    final client = _apiClient;
    if (client == null) return;
    _busy = true;
    notifyListeners();
    ApiException? authFailure;
    try {
      // Fetch projects and sessions independently so a failure in one never drops the other.
      final projectsFuture = client.listProjects().then<List<NativeProject>?>((v) => v).catchError((Object e) {
        if (e is ApiException && (e.isUnauthenticated || e.isOriginNotAllowed)) {
          authFailure ??= e;
        }
        return null;
      });
      final sessionsFuture = client.listSessions().then<List<NativeSession>?>((v) => v).catchError((Object e) {
        if (e is ApiException && (e.isUnauthenticated || e.isOriginNotAllowed)) {
          authFailure ??= e;
        }
        return null;
      });
      final results = await Future.wait([projectsFuture, sessionsFuture]);
      final nextProjects = results[0] as List<NativeProject>?;
      final nextSessions = results[1] as List<NativeSession>?;
      if (nextProjects != null) _projects = nextProjects;
      if (nextSessions != null) _sessions = nextSessions;
      if (authFailure != null) {
        _handleRuntimeApiError(authFailure!);
        return;
      }
      if (nextProjects != null) {
        for (final project in nextProjects) {
          try {
            _projectAgentCatalogs[project.id] = await client.listProjectAgents(project.id);
          } catch (_) {
            // Retried lazily when opening RunTargetSheet or creating a project session.
          }
        }
      }
      if (_modelCatalog == null && !_loadingModels) {
        unawaited(loadModels());
      }
    } finally {
      _busy = false;
      notifyListeners();
    }
  }

  Uri? get _globalWsUri => _activeProfile?.webSocketUri('/api/v1/ws');

  Future<void> _connectGlobalWs() async {
    final profile = _activeProfile;
    if (profile == null || _authStage != AppAuthStage.authenticated) return;

    _globalReconnectTimer?.cancel();
    _globalReconnectTimer = null;
    await _globalWs?.dispose();
    late final GlobalWsClient ws;
    ws = GlobalWsClient(
      profile: profile,
      sessionCookie: _sessionCookie,
      connector: _createWsConnector(profile),
      hostBackend: _hostBackend,
      onSessionsChanged: () => unawaited(refreshWorkspace()),
      onResyncRequired: () => unawaited(refreshWorkspace()),
      onSandboxRecovered: _onSandboxRecovered,
      onError: (msg) {
        _setUiError(
          UiErrorScope.sessionStream,
          msg,
          sessionId: _selectedSessionId,
        );
        notifyListeners();
      },
      onDisconnected: () {
        if (_disposed || !identical(_globalWs, ws)) return;
        _globalWs = null;
        _scheduleGlobalReconnect();
      },
    );
    _globalWs = ws;
    try {
      await ws.connect();
      await ws.watchSessions();
      _globalReconnectAttempt = 0;
      final selected = _selectedSessionId;
      final selectedMeta = selected == null
          ? null
          : _sessions.where((s) => s.id == selected).firstOrNull;
      if (selected != null && selectedMeta != null && selectedMeta.projectId == null) {
        unawaited(_reattachSandbox(selected));
      }
      _errors.remove(UiErrorScope.serverConnection);
    } catch (_) {
      if (identical(_globalWs, ws)) _globalWs = null;
      await ws.dispose();
      rethrow;
    }
  }

  void _scheduleGlobalReconnect() {
    if (_disposed || _authStage != AppAuthStage.authenticated || _activeProfile == null) {
      return;
    }
    _globalReconnectTimer?.cancel();
    _globalReconnectAttempt = (_globalReconnectAttempt + 1).clamp(1, 6);
    final delaySeconds = (1 << _globalReconnectAttempt).clamp(2, 30);
    _globalReconnectTimer = Timer(Duration(seconds: delaySeconds), () async {
      if (_disposed || _authStage != AppAuthStage.authenticated || _activeProfile == null) {
        return;
      }
      try {
        await _connectGlobalWs();
        await refreshWorkspace();
      } catch (_) {
        _scheduleGlobalReconnect();
      }
    });
  }

  /// Called when the app returns to the foreground (AppLifecycleState.resumed).
  Future<void> handleAppResumed() async {
    if (_disposed || _authStage != AppAuthStage.authenticated || _activeProfile == null) {
      return;
    }
    unawaited(refreshWorkspace());
    if (_globalWs == null || !_globalWs!.isConnected) {
      try {
        await _connectGlobalWs();
      } catch (_) {
        _scheduleGlobalReconnect();
      }
    }
  }

  Future<GlobalWsClient> _ensureGlobalWsConnected() async {
    final existing = _globalWs;
    if (existing != null && existing.isConnected) return existing;
    try {
      await _connectGlobalWs();
    } catch (e) {
      throw StateError('Cannot connect global WebSocket $_globalWsUri: $e');
    }
    final ws = _globalWs;
    if (ws == null || !ws.isConnected) {
      throw StateError('Global WebSocket $_globalWsUri is not connected');
    }
    return ws;
  }

  Future<AgentComponentSelection> _resolveAgentComponent(
    MicrocrabApiClient client, {
    String? conversationId,
    String? projectId,
    String? preferredAgent,
    String? preferredMode,
    String? preferredComponent,
  }) async {
    AgentCatalog catalog;
    if (conversationId != null) {
      catalog = await client.listConversationAgents(conversationId);
    } else {
      final cached = _projectAgentCatalogs[projectId];
      if (cached != null && cached.items.isNotEmpty) {
        catalog = cached;
      } else {
        catalog = await client.listProjectAgents(projectId!);
        _projectAgentCatalogs[projectId] = catalog;
      }
    }
    if (preferredComponent != null &&
        preferredComponent.isNotEmpty &&
        preferredAgent != null &&
        preferredAgent.isNotEmpty) {
      return AgentComponentSelection(
        component: preferredComponent,
        agent: preferredAgent,
        mode: preferredMode,
      );
    }
    SessionDefaults defaults = const SessionDefaults();
    try {
      defaults = projectId != null
          ? await client.getProjectSessionDefaults(projectId)
          : await client.getUserSessionDefaults();
    } catch (_) {
      // Defaults are optional.
    }
    final effectiveDefaults = SessionDefaults(
      agent: preferredAgent ?? defaults.agent,
      mode: preferredMode ?? defaults.mode,
    );
    final selection = selectDefaultAgentComponent(catalog.items, defaults: effectiveDefaults);
    if (selection == null) {
      final suffix = catalog.unavailable > 0
          ? ' (${catalog.unavailable} configured component(s) unavailable)'
          : '';
      throw StateError('No available agent component on the server$suffix');
    }
    return selection;
  }

  /// Re-attaches the local Android Sandbox host when reopening a sandbox
  /// session created on this device. Returns `true` when this device owns a
  /// local workspace mapping and the sandbox host is attached; foreign-device
  /// and Web `browser_sandbox` sessions return `false` and stay read-only.
  Future<bool> _reattachSandbox(String sessionId) async {
    final profile = _activeProfile;
    if (profile == null || !canCreateAndroidSandbox) return false;
    try {
      final ownerId = _currentOwnerId;
      final base = await _sandboxBaseDirectory();
      final identity = SandboxIdentityStore(
        base,
        profileId: profile.id,
        ownerId: ownerId,
      );
      final workspaceId = await identity.workspaceFor(sessionId);
      if (workspaceId == null) return false;
      final globalWs = await _ensureGlobalWsConnected();
      if (globalWs.isSandboxAttached(sessionId)) return true;
      await globalWs.attachSandbox(
        profileId: profile.id,
        ownerId: ownerId,
        conversationId: sessionId,
        hostId: await identity.hostId(),
        workspaceId: workspaceId,
        backend: _hostBackend,
      );
      return true;
    } catch (_) {
      // History remains readable even if the sandbox host cannot re-attach.
      return false;
    }
  }

  /// Creates an **Android Sandbox** session (`host_flavor: android_sandbox`).
  /// Gated to Android via [canCreateAndroidSandbox] (`Platform.isAndroid`).
  Future<NativeSession?> createChatOnlySession({
    String? title,
    String? agent,
    String? mode,
    String? component,
  }) async {
    final profile = _activeProfile;
    final client = _apiClient;
    if (profile == null || client == null) return null;
    if (_creatingSession) return null;

    if (!canCreateAndroidSandbox) {
      _setUiError(
        UiErrorScope.composer,
        'Android Sandbox sessions can only be created on Android. Select a Project instead.',
        sessionId: _selectedSessionId,
      );
      notifyListeners();
      return null;
    }

    _creatingSession = true;
    _busy = true;
    _errors.remove(UiErrorScope.composer);
    notifyListeners();

    try {
      final ownerId = _currentOwnerId;
      final globalWs = await _ensureGlobalWsConnected();
      final conversationId = generateUuidV4();
      final base = await _sandboxBaseDirectory();
      final identity = SandboxIdentityStore(
        base,
        profileId: profile.id,
        ownerId: ownerId,
      );
      final hostId = await identity.hostId();
      final workspaceId = generateUuidV4();

      try {
        await identity.remember(conversationId, workspaceId);
        await globalWs.attachSandbox(
          profileId: profile.id,
          ownerId: ownerId,
          conversationId: conversationId,
          hostId: hostId,
          workspaceId: workspaceId,
          backend: _hostBackend,
        );
      } on ApiException {
        rethrow;
      } catch (e) {
        throw StateError('conversation.binding on $_globalWsUri failed: $e');
      }

      final selection = await _resolveAgentComponent(
        client,
        conversationId: conversationId,
        preferredAgent: agent ?? _draftTarget.agent,
        preferredMode: mode ?? _draftTarget.mode,
        preferredComponent: component ?? _draftTarget.component,
      );

      final created = await client.createSession(
        projectId: null,
        conversationId: conversationId,
        title: title,
        component: selection.component,
        agent: selection.agent,
        mode: selection.mode,
        modelSelection: await _creationModelSelection(client),
      );
      _rememberModel(created.modelSelection);
      _sessions = [created, ..._sessions.where((s) => s.id != created.id)];
      await selectSession(created.id);
      return created;
    } on ApiException catch (e) {
      _handleRuntimeApiError(e);
      if (_isModelSelectionRequired(e)) {
        _promptModelSelection(
          _ModelSelectionRetry(sessionId: null, text: _draftSendText ?? title ?? ''),
          sessionId: null,
        );
      } else if (!(e.isUnauthenticated || e.isOriginNotAllowed)) {
        _setUiError(
          UiErrorScope.composer,
          'Could not start chat: ${friendlyErrorMessage(e)}',
          detail: 'Failed to create Android Sandbox session: ${e.code}: ${e.message}',
          sessionId: _selectedSessionId,
        );
      }
      return null;
    } catch (e) {
      _setUiError(
        UiErrorScope.composer,
        'Could not start chat: ${friendlyErrorMessage(e)}',
        detail: e.toString(),
        sessionId: _selectedSessionId,
      );
      return null;
    } finally {
      _creatingSession = false;
      _busy = false;
      notifyListeners();
    }
  }

  /// Creates a new session bound to a Remote Host [projectId].
  Future<NativeSession?> createProjectSession(
    String projectId, {
    String? title,
    String? agent,
    String? mode,
    String? component,
  }) async {
    final client = _apiClient;
    if (client == null) return null;
    _busy = true;
    _errors.remove(UiErrorScope.composer);
    notifyListeners();
    try {
      final selection = await _resolveAgentComponent(
        client,
        projectId: projectId,
        preferredAgent: agent ?? _draftTarget.agent,
        preferredMode: mode ?? _draftTarget.mode,
        preferredComponent: component ?? _draftTarget.component,
      );
      final created = await client.createSession(
        projectId: projectId,
        title: title,
        component: selection.component,
        agent: selection.agent,
        mode: selection.mode,
        modelSelection: await _creationModelSelection(client, projectId: projectId),
      );
      _rememberModel(created.modelSelection);
      _sessions = [created, ..._sessions.where((s) => s.id != created.id)];
      await selectSession(created.id);
      return created;
    } on ApiException catch (e) {
      _handleRuntimeApiError(e);
      if (_isModelSelectionRequired(e)) {
        _promptModelSelection(
          _ModelSelectionRetry(sessionId: null, text: _draftSendText ?? title ?? ''),
          sessionId: null,
        );
      } else if (!(e.isUnauthenticated || e.isOriginNotAllowed)) {
        _setUiError(
          UiErrorScope.composer,
          'Could not start project chat: ${friendlyErrorMessage(e)}',
          detail: 'Failed to create project session: ${e.code}: ${e.message}',
          sessionId: _selectedSessionId,
        );
      }
      return null;
    } catch (e) {
      _setUiError(
        UiErrorScope.composer,
        'Could not start project chat: ${friendlyErrorMessage(e)}',
        detail: e.toString(),
        sessionId: _selectedSessionId,
      );
      return null;
    } finally {
      _busy = false;
      notifyListeners();
    }
  }

  /// Draft-first lazy session creation: creates a session for [_draftTarget]
  /// when the user sends their first message, then immediately submits the turn.
  Future<void> sendDraftMessage(String text) async {
    final trimmed = text.trim();
    if (trimmed.isEmpty || _sendingDraft) return;
    _draftSendText = trimmed;
    _sendingDraft = true;
    _errors.remove(UiErrorScope.composer);
    notifyListeners();

    try {
      final summaryTitle = trimmed.length > 48 ? '${trimmed.substring(0, 48)}…' : trimmed;
      final NativeSession? created;
      if (_draftTarget.projectId != null) {
        created = await createProjectSession(
          _draftTarget.projectId!,
          title: summaryTitle,
          agent: _draftTarget.agent,
          mode: _draftTarget.mode,
          component: _draftTarget.component,
        );
      } else {
        created = await createChatOnlySession(
          title: summaryTitle,
          agent: _draftTarget.agent,
          mode: _draftTarget.mode,
          component: _draftTarget.component,
        );
      }
      if (created == null) {
        // Keep draft text so the user never loses their prompt.
        await updateDraftNewSession(text);
        return;
      }
      await updateDraftNewSession('');
      await sendMessage(trimmed);
    } finally {
      _draftSendText = null;
      _sendingDraft = false;
      notifyListeners();
    }
  }

  /// Switches to the draft-first empty state without creating an empty server session.
  Future<void> startNewDraftSession() async {
    await selectSession(null);
  }

  Future<void> selectSession(String? sessionId) async {
    if (_selectedSessionId == sessionId &&
        (sessionId == null || _sessionWs?.isConnected == true)) {
      return;
    }
    if (sessionId != null) {
      _rememberDiagnostics(
        sessionId,
        _transcript.sessionId == sessionId ? _transcript : const SessionTranscriptState(),
      );
    }
    _reconnectTimer?.cancel();
    _reconnectTimer = null;
    _reconnectAttempt = 0;

    final previousWs = _sessionWs;
    _sessionWs = null;
    if (_selectedSessionId != sessionId) {
      // Auto-clear session-scoped L1 and L3 errors on session switch.
      _errors.remove(UiErrorScope.composer);
      _errors.remove(UiErrorScope.card);
      _errors.remove(UiErrorScope.sessionStream);
      _failedSendText = null;
      _failedSendSessionId = null;
      _failedSendOperationId = null;
    }
    _selectedSessionId = sessionId;

    if (sessionId == null) {
      _transcript = const SessionTranscriptState();
      _connectionStatus = SessionConnectionStatus.idle;
      notifyListeners();
      await previousWs?.dispose();
      return;
    }

    final meta = _sessions.where((s) => s.id == sessionId).firstOrNull;
    _transcript = _restoreDiagnostics(
      sessionId,
      SessionTranscriptState(
        sessionId: sessionId,
        sessionMeta: meta,
      ),
    );
    _connectionStatus = SessionConnectionStatus.idle;
    notifyListeners();

    if (_activeProfile != null) {
      unawaited(credentialStore.saveLastSessionId(_activeProfile!.id, sessionId));
    }

    await previousWs?.dispose();
    if (_selectedSessionId != sessionId) return;

    // Only locally owned Android Sandbox sessions and remote Project sessions
    // open the runtime. Web `browser_sandbox` and foreign-device sandboxes
    // remain read-only on mobile without triggering 409 host_detached.
    var sandboxAttached = false;
    final isLocalSandboxCandidate = meta != null && meta.isAndroidSandbox;
    if (isLocalSandboxCandidate) {
      sandboxAttached = await _reattachSandbox(sessionId);
      if (_selectedSessionId != sessionId) return;
      if (sandboxAttached) {
        // The Android Sandbox executor is bound by client_tools.bind on the
        // Session socket, so attach WS first and wait for bind to settle before
        // PUT /runtime (otherwise the server answers 400 executor_required).
        await _connectSessionWs(sessionId);
        if (_selectedSessionId != sessionId) return;
        await _waitForSandboxExecutorBind(sessionId);
        if (_selectedSessionId != sessionId) return;
      }
    }

    final shouldOpenRuntime = meta != null &&
        (meta.isProjectSession || (meta.isAndroidSandbox && sandboxAttached));
    final client = _apiClient;
    if (client != null && shouldOpenRuntime && !_runtimeAlreadyOpen(sessionId)) {
      try {
        await _openRuntimeDeduped(client, sessionId);
        _runtimeOpenedSessions.add(sessionId);
        _offlineProjectSessions.remove(sessionId);
      } on ApiException catch (e) {
        if (_selectedSessionId != sessionId) return;
        if (meta.isProjectSession && _isHostOfflineError(e)) {
          _offlineProjectSessions.add(sessionId);
          _setUiError(
            UiErrorScope.sessionStream,
            kProjectHostOfflineMessage,
            detail: '${e.code}: ${e.message}',
            sessionId: sessionId,
          );
        } else {
          _setUiError(
            UiErrorScope.sessionStream,
            meta.isProjectSession
                ? 'Could not open project runtime: ${friendlyErrorMessage(e)}'
                : 'Could not open Android Sandbox runtime: ${friendlyErrorMessage(e)}',
            detail: '${e.code}: ${e.message}',
            sessionId: sessionId,
          );
        }
        notifyListeners();
      } catch (_) {
        // Proceed to WS attach so transcript history is still readable.
      }
      if (_selectedSessionId != sessionId) return;
    }

    if (!sandboxAttached) await _connectSessionWs(sessionId);
  }

  /// Waits (bounded) until the Session socket has completed client_tools.bind.
  Future<void> _waitForSandboxExecutorBind(String sessionId) async {
    final ws = _sessionWs;
    if (ws == null || ws.sessionId != sessionId || !ws.isConnected) return;
    try {
      await ws.clientToolsBindSettled.timeout(const Duration(seconds: 5));
    } catch (_) {
      // Fall through: PUT /runtime still runs and sendMessage retries it.
    }
  }

  Future<void> _connectSessionWs(String sessionId) async {
    final profile = _activeProfile;
    if (profile == null || _authStage != AppAuthStage.authenticated) return;
    if (_selectedSessionId != sessionId) return;

    final clientId = await credentialStore.getOrCreateDeviceToken(profile.id, 'client_id');
    final previous = _sessionWs;
    if (previous != null) {
      _sessionWs = null;
      _rememberDiagnostics(sessionId, previous.state);
      unawaited(previous.dispose());
    }
    SessionTranscriptState? carry =
        _transcript.sessionId == sessionId ? _transcript : null;
    if (carry != null) carry = _restoreDiagnostics(sessionId, carry);
    if (carry == null || carry.slashFeedbackSeq == 0) {
      _slashFeedbackSeen.remove(sessionId);
    }
    late final SessionWsClient ws;
    ws = SessionWsClient(
      profile: profile,
      sessionCookie: _sessionCookie,
      sessionId: sessionId,
      clientId: clientId,
      initialHistoryLineage: _transcript.historyLineage,
      initialState: carry,
      vaultKeyProvider: callerVaultKeyHex,
      connector: _createWsConnector(profile),
      onStateChanged: (next) {
        if (_disposed || !identical(_sessionWs, ws)) return;
        _ingestSlashTurnFeedback(sessionId, next);
        var merged = _restoreDiagnostics(sessionId, next);
        if (next.hostDetached) {
          _runtimeOpenedSessions.remove(sessionId);
          final recoveredAt = _sandboxRecoveredAtMs[sessionId];
          if (recoveredAt != null &&
              DateTime.now().millisecondsSinceEpoch - recoveredAt < 5000) {
            merged = merged.copyWith(hostDetached: false);
            ws.clearHostDetached();
            _sandboxRecoveredAtMs.remove(sessionId);
          }
        }
        _rememberDiagnostics(sessionId, merged);
        _transcript = merged;
        if (next.sessionMeta != null) {
          _sessions = [
            for (final s in _sessions) s.id == next.sessionMeta!.id ? next.sessionMeta! : s,
          ];
        }
        if (next.lastError != null && next.lastError!.isNotEmpty) {
          _setUiError(
            UiErrorScope.sessionStream,
            next.lastError!,
            sessionId: sessionId,
          );
        } else if (!_offlineProjectSessions.contains(sessionId)) {
          _errors.remove(UiErrorScope.sessionStream);
        }
        notifyListeners();
      },
      onDisconnected: () {
        if (_disposed || !identical(_sessionWs, ws)) return;
        _rememberDiagnostics(sessionId, ws.state);
        if (_selectedSessionId != sessionId) return;
        _connectionStatus = SessionConnectionStatus.reconnecting;
        _setUiError(
          UiErrorScope.serverConnection,
          'Disconnected, reconnecting…',
        );
        notifyListeners();
        _scheduleSessionReconnect(sessionId);
      },
    );
    _sessionWs = ws;
    if (carry != null && !identical(carry, _transcript) && _selectedSessionId == sessionId) {
      _transcript = carry;
    }
    try {
      await ws.connect();
      if (_selectedSessionId != sessionId) return;
      _reconnectAttempt = 0;
      _connectionStatus = SessionConnectionStatus.connected;
      if (!_offlineProjectSessions.contains(sessionId)) {
        _errors.remove(UiErrorScope.sessionStream);
      }
      _errors.remove(UiErrorScope.serverConnection);
      notifyListeners();
    } catch (e) {
      if (_selectedSessionId != sessionId) return;
      _connectionStatus = SessionConnectionStatus.disconnected;
      _setUiError(
        UiErrorScope.sessionStream,
        'Session stream disconnected. Tap retry to reconnect.',
        detail: e.toString(),
        sessionId: sessionId,
      );
      notifyListeners();
    }
  }

  void _scheduleSessionReconnect(String sessionId) {
    _reconnectTimer?.cancel();
    final delaySeconds = (1 << _reconnectAttempt).clamp(1, 15);
    _reconnectAttempt = (_reconnectAttempt + 1).clamp(0, 5);
    _reconnectTimer = Timer(Duration(seconds: delaySeconds), () {
      if (_selectedSessionId != sessionId || _authStage != AppAuthStage.authenticated) {
        return;
      }
      unawaited(_connectSessionWs(sessionId));
    });
  }

  Future<void> retrySessionConnection() async {
    final id = _selectedSessionId;
    if (id == null) return;
    _reconnectTimer?.cancel();
    _reconnectAttempt = 0;
    await _sessionWs?.dispose();
    _sessionWs = null;
    await _connectSessionWs(id);
  }

  void setSearchQuery(String query) {
    _searchQuery = query;
    notifyListeners();
  }

  Future<void> togglePinSession(String sessionId) async {
    final profile = _activeProfile;
    if (profile == null) return;
    final next = Set<String>.from(_pinnedSessionIds);
    if (!next.add(sessionId)) {
      next.remove(sessionId);
    }
    _pinnedSessionIds = next;
    await credentialStore.savePinnedSessionIds(profile.id, next);
    notifyListeners();
  }

  Future<void> renameSession(String sessionId, String newTitle) async {
    final client = _apiClient;
    if (client == null || newTitle.trim().isEmpty) return;
    final existing = _sessions.where((s) => s.id == sessionId).firstOrNull;
    final rev = existing?.revision ?? _transcript.sessionMeta?.revision ?? 0;
    try {
      final updated = await client.renameSession(
        sessionId,
        title: newTitle.trim(),
        expectedRevision: rev,
      );
      _sessions = [
        for (final s in _sessions) s.id == sessionId ? updated : s,
      ];
      if (_transcript.sessionId == sessionId) {
        _transcript = _transcript.copyWith(sessionMeta: updated);
      }
      notifyListeners();
    } catch (e) {
      showToast('Could not rename chat: ${friendlyErrorMessage(e)}');
    }
  }

  Future<void> archiveSession(String sessionId) async {
    final client = _apiClient;
    if (client == null) return;
    final existing = _sessions.where((s) => s.id == sessionId).firstOrNull;
    final rev = existing?.revision ?? _transcript.sessionMeta?.revision ?? 0;
    try {
      await client.archiveSession(sessionId, expectedRevision: rev);
      _sessions = _sessions.where((s) => s.id != sessionId).toList();
      if (_selectedSessionId == sessionId) {
        await selectSession(null);
      } else {
        notifyListeners();
      }
    } catch (e) {
      showToast('Could not archive chat: ${friendlyErrorMessage(e)}');
    }
  }

  Future<void> setSessionMode(String sessionId, String mode) async {
    final client = _apiClient;
    if (client == null || mode.trim().isEmpty) return;
    final existing = _sessions.where((s) => s.id == sessionId).firstOrNull;
    final rev = existing?.revision ?? _transcript.sessionMeta?.revision;
    try {
      await client.setSessionMode(sessionId, mode: mode.trim(), expectedRevision: rev);
      await refreshWorkspace();
    } catch (e) {
      showToast('Could not switch mode: ${friendlyErrorMessage(e)}');
    }
  }

  Future<void> updateDraft(String sessionId, String text) async {
    final profile = _activeProfile;
    if (profile == null) return;
    final next = Map<String, String>.from(_drafts);
    if (text.trim().isEmpty) {
      next.remove(sessionId);
    } else {
      next[sessionId] = text;
    }
    _drafts = next;
    await credentialStore.saveDraft(profile.id, sessionId, text);
  }

  Future<void> updateDraftNewSession(String text) =>
      updateDraft(draftNewSessionKey, text);

  Future<void> sendMessage(String text) async {
    final sessionId = _selectedSessionId;
    if (sessionId == null) {
      await sendDraftMessage(text);
      return;
    }
    if (text.trim().isEmpty) return;
    final activeMeta = selectedSession ?? _transcript.sessionMeta;
    // Sessions without a model on a server with no default model reject
    // model-dependent commands with model_selection_required; apply the
    // effective selection first when one is known.
    final modelMeta = _sessions.where((s) => s.id == sessionId).firstOrNull ?? activeMeta;
    if (modelMeta != null &&
        modelMeta.modelSelection == null &&
        (modelMeta.model == null || modelMeta.model!.trim().isEmpty)) {
      await _ensureSessionModel(sessionId);
      if (_selectedSessionId != sessionId) return;
    }

    final client = _apiClient;
    if (client != null && activeMeta != null && activeMeta.requiresRuntimeOpen) {
      var canOpen = activeMeta.isProjectSession;
      if (activeMeta.isAndroidSandbox) {
        canOpen = await _reattachSandbox(sessionId);
        if (_selectedSessionId != sessionId) return;
        if (canOpen && !_runtimeOpenedSessions.contains(sessionId)) {
          await _waitForSandboxExecutorBind(sessionId);
          if (_selectedSessionId != sessionId) return;
        }
      }
      if (canOpen) {
        // Draft-first creation already issued PUT /runtime after
        // client_tools.bind; avoid repeating it while open and connected.
        final alreadyOpen = _runtimeAlreadyOpen(sessionId) &&
            _sessionWs != null &&
            _sessionWs!.sessionId == sessionId &&
            _sessionWs!.isConnected;
        try {
          if (!alreadyOpen) await _openRuntimeDeduped(client, sessionId);
          _runtimeOpenedSessions.add(sessionId);
          _offlineProjectSessions.remove(sessionId);
        } on ApiException catch (e) {
          final offline = activeMeta.isProjectSession &&
              (_isHostOfflineError(e) ||
                  activeMeta.hostConnected == false ||
                  _transcript.hostDetached ||
                  _offlineProjectSessions.contains(sessionId));
          if (offline) {
            _offlineProjectSessions.add(sessionId);
            await updateDraft(sessionId, text);
            _failedSendText = text.trim();
            _failedSendSessionId = sessionId;
            _setUiError(
              UiErrorScope.composer,
              kProjectHostOfflineMessage,
              detail: '${e.code}: ${e.message}',
              sessionId: sessionId,
            );
            notifyListeners();
            return;
          }
        } catch (_) {
          if (activeMeta.isProjectSession &&
              (activeMeta.hostConnected == false ||
                  _transcript.hostDetached ||
                  _offlineProjectSessions.contains(sessionId))) {
            await updateDraft(sessionId, text);
            _failedSendText = text.trim();
            _failedSendSessionId = sessionId;
            _setUiError(
              UiErrorScope.composer,
              kProjectHostOfflineMessage,
              sessionId: sessionId,
            );
            notifyListeners();
            return;
          }
        }
      }
    }
    final ws = _sessionWs;
    if (ws == null || !ws.isConnected) {
      _failedSendText = text.trim();
      _failedSendSessionId = sessionId;
      _setUiError(
        UiErrorScope.composer,
        'Not connected to server yet. Check your connection and try again.',
        sessionId: sessionId,
      );
      notifyListeners();
      return;
    }

    final trimmed = text.trim();
    final slash = parseSlashCommand(trimmed);
    if (slash != null && activeMeta != null && activeMeta.isRunning) {
      final entry = _transcript.slashCatalog.where((e) {
        final target = slash.command.toLowerCase();
        return e.name.toLowerCase() == target ||
            (e.canonicalName?.toLowerCase() == target);
      }).firstOrNull;
      if (entry != null && !entry.allowWhileBusy) {
        _setUiError(
          UiErrorScope.composer,
          '/${slash.command} cannot run while a turn is active.',
          sessionId: sessionId,
        );
        notifyListeners();
        return;
      }
    }

    final opKey = slash != null
        ? 'slash:$sessionId:${slash.command}:${slash.rawArgs}'
        : 'turn:$sessionId:$trimmed';
    final operationId = (_failedSendSessionId == sessionId &&
            _failedSendText == trimmed &&
            _failedSendOperationId != null)
        ? _failedSendOperationId!
        : (_pendingOperations[opKey] ??= generateUuidV4());

    _errors.remove(UiErrorScope.composer);
    _failedSendText = null;
    _failedSendSessionId = null;
    _failedSendOperationId = null;
    await updateDraft(sessionId, '');
    try {
      if (slash != null) {
        _slashReceiptFeedback.remove(sessionId);
        _lastSlashCommand[sessionId] = slash.command;
        final slashResult = await ws.submitSlash(
          slash.command,
          slash.rawArgs,
          operationId: operationId,
        );
        final feedback = formatSlashFeedback(slash.command, slashResult);
        if (feedback != null) {
          _slashReceiptFeedback[sessionId] = feedback;
          _recordSlashNotice(sessionId, feedback);
          if (_selectedSessionId == sessionId) notifyListeners();
        }
      } else {
        await ws.submitTurn(trimmed, operationId: operationId);
      }
      _pendingOperations.remove(opKey);
    } catch (e) {
      if (e is ApiException &&
          (e.code == 'unsupported_slash_command' || e.code == 'unsupported_slash_batch')) {
        _pendingOperations.remove(opKey);
        await updateDraft(sessionId, text);
        _setUiError(
          UiErrorScope.composer,
          e.code == 'unsupported_slash_batch'
              ? 'This slash command cannot be combined with other commands or text.'
              : 'Unsupported slash command. Type / to see available commands.',
          detail: '${e.code}: ${e.message}',
          sessionId: sessionId,
        );
        notifyListeners();
        return;
      }
      if (_isModelSelectionRequired(e)) {
        _pendingOperations.remove(opKey);
        await updateDraft(sessionId, text);
        _promptModelSelection(
          _ModelSelectionRetry(sessionId: sessionId, text: trimmed),
          sessionId: sessionId,
        );
        return;
      }
      // Retain operationId on uncertain/retryable failures so retries are idempotent.
      await updateDraft(sessionId, text);
      _failedSendText = trimmed;
      _failedSendSessionId = sessionId;
      _failedSendOperationId = operationId;
      final offlineProject = activeMeta != null &&
          activeMeta.isProjectSession &&
          (activeMeta.hostConnected == false ||
              _transcript.hostDetached ||
              _offlineProjectSessions.contains(sessionId) ||
              (e is ApiException && _isHostOfflineError(e)));
      final deferred = e is ApiException &&
          (e.code == 'agent_init_deferred' || e.message.contains('agent_init_deferred'));
      final vaultLocked = e is ApiException && e.code == 'vault_locked';
      _setUiError(
        UiErrorScope.composer,
        vaultLocked
            ? friendlyErrorMessage(e)
            : offlineProject && (deferred || (e is ApiException && _isHostOfflineError(e)))
            ? kProjectHostOfflineMessage
            : 'Couldn\'t send message. ${friendlyErrorMessage(e)}',
        code: e is ApiException ? e.code : null,
        detail: e.toString(),
        sessionId: sessionId,
      );
      notifyListeners();
    }
  }

  Future<void> retryFailedSend() async {
    final text = failedSendText;
    if (text == null || text.isEmpty) return;
    await sendMessage(text);
  }

  Future<void> cancelActiveTurn() async {
    try {
      await _sessionWs?.cancelTurn();
    } catch (e) {
      showToast('Could not stop generation: ${friendlyErrorMessage(e)}');
    }
  }

  Future<void> replyPermission({
    required String requestId,
    required bool allow,
    String? reason,
  }) async {
    _errors.remove(UiErrorScope.card);
    try {
      await _sessionWs?.replyPermission(
        requestId: requestId,
        allow: allow,
        userReason: reason,
      );
    } catch (e) {
      _setUiError(
        UiErrorScope.card,
        'Submission failed. Please try again.',
        detail: e.toString(),
        sessionId: _selectedSessionId,
        cardId: requestId,
      );
      notifyListeners();
    }
  }

  Future<void> replyRoundLimit({
    required String requestId,
    required bool continueRunning,
  }) async {
    _errors.remove(UiErrorScope.card);
    try {
      await _sessionWs?.replyRoundLimit(
        requestId: requestId,
        continueRunning: continueRunning,
      );
    } catch (e) {
      _setUiError(
        UiErrorScope.card,
        'Submission failed. Please try again.',
        detail: e.toString(),
        sessionId: _selectedSessionId,
        cardId: requestId,
      );
      notifyListeners();
    }
  }

  Future<void> replyClientToolQuestion({
    required String invocationId,
    required bool dismissed,
    List<Map<String, dynamic>> answers = const [],
  }) async {
    _errors.remove(UiErrorScope.card);
    try {
      await _sessionWs?.replyClientToolQuestion(
        invocationId: invocationId,
        dismissed: dismissed,
        answers: answers,
      );
    } catch (e) {
      _setUiError(
        UiErrorScope.card,
        'Submission failed. Please try again.',
        detail: e.toString(),
        sessionId: _selectedSessionId,
        cardId: invocationId,
      );
      notifyListeners();
    }
  }

  Future<void> submitClientToolSecret({
    required String invocationId,
    required Map<String, String> values,
  }) async {
    _errors.remove(UiErrorScope.card);
    final opKey = 'secret:${_selectedSessionId ?? ''}:$invocationId';
    final operationId = _pendingOperations[opKey] ??= generateUuidV4();
    try {
      await _sessionWs?.submitClientToolSecret(
        invocationId: invocationId,
        values: values,
        operationId: operationId,
      );
      _pendingOperations.remove(opKey);
    } catch (e) {
      _setUiError(
        UiErrorScope.card,
        'Submission failed. Please try again.',
        detail: e.toString(),
        sessionId: _selectedSessionId,
        cardId: invocationId,
      );
      notifyListeners();
    }
  }

  Future<void> declineClientToolSecret({required String invocationId}) async {
    _errors.remove(UiErrorScope.card);
    try {
      await _sessionWs?.declineClientToolSecret(invocationId: invocationId);
    } catch (e) {
      _setUiError(
        UiErrorScope.card,
        'Submission failed. Please try again.',
        detail: e.toString(),
        sessionId: _selectedSessionId,
        cardId: invocationId,
      );
      notifyListeners();
    }
  }

  Future<void> logout() async {
    final profile = _activeProfile;
    if (_sessionCookie != null && _sessionCookie!.isNotEmpty) {
      try {
        await _apiClient?.logout();
      } catch (_) {}
    }
    await _disconnectSockets();
    if (profile != null) {
      await credentialStore.deleteSessionCookie(profile.id);
      try {
        await cookieExtractor.clearCookies(profile.baseUri);
      } catch (_) {}
    }
    _apiClient?.close();
    _apiClient = null;
    _sessionCookie = null;
    _identity = null;
    _projects = const [];
    _sessions = const [];
    _projectAgentCatalogs.clear();
    _modelCatalog = null;
    _rememberedModelSelection = null;
    _modelSelectionRetry = null;
    _selectedSessionId = null;
    _transcript = const SessionTranscriptState();
    _errors.clear();
    _failedSendText = null;
    _failedSendSessionId = null;
    _failedSendOperationId = null;
    _pendingOperations.clear();
    _runtimeOpenedSessions.clear();
    _runtimeOpenInFlight.clear();
    _diagnosticsBySession.clear();
    _sandboxRecoveredAtMs.clear();
    _slashNotices.clear();
    _slashFeedbackSeen.clear();
    _slashReceiptFeedback.clear();
    _lastSlashCommand.clear();
    _offlineProjectSessions.clear();
    _canReturnToWorkspace = false;
    _authStage = AppAuthStage.signedOut;
    notifyListeners();
  }

  void _handleAuthException(ApiException e) {
    _authErrorKind = e.kind;
    if (e.isOriginNotAllowed) {
      _authErrorMessage =
          '403 origin_not_allowed: Server rejected Origin "${_activeProfile?.normalizedOrigin ?? ''}". '
          'Ensure this exact Origin is listed in auth.allowed_origins on microcrab-server.';
    } else if (e.isUnauthenticated) {
      _authErrorMessage = 'Session expired (401). Please sign in again.';
    } else {
      _authErrorMessage = e.message;
    }
  }

  void _handleRuntimeApiError(ApiException e) {
    if (e.isUnauthenticated || e.isOriginNotAllowed) {
      _handleAuthException(e);
      if (e.isUnauthenticated && _activeProfile != null) {
        unawaited(credentialStore.deleteSessionCookie(_activeProfile!.id));
      }
      _canReturnToWorkspace = false;
      _authStage = AppAuthStage.signedOut;
    } else {
      _setUiError(
        UiErrorScope.serverConnection,
        friendlyErrorMessage(e),
        detail: e.toString(),
      );
    }
    notifyListeners();
  }

  Future<void> _disconnectSockets() async {
    _reconnectTimer?.cancel();
    _reconnectTimer = null;
    _globalReconnectTimer?.cancel();
    _globalReconnectTimer = null;
    await _sessionWs?.dispose();
    _sessionWs = null;
    await _globalWs?.dispose();
    _globalWs = null;
  }

  @override
  void dispose() {
    _disposed = true;
    unawaited(_disconnectSockets());
    _apiClient?.close();
    super.dispose();
  }
}

class SlashCommandInput {
  const SlashCommandInput(this.command, this.rawArgs);
  final String command;
  final String rawArgs;
}

/// Parses a single leading slash command (`/name args`). Returns null for
/// ordinary text or paths such as `/workspace/file`.
SlashCommandInput? parseSlashCommand(String text) {
  final trimmed = text.trim();
  if (!trimmed.startsWith('/') || trimmed.startsWith('//')) return null;
  final match = RegExp(r'^/([A-Za-z][A-Za-z0-9_-]*)(?:\s+([\s\S]*))?$').firstMatch(trimmed);
  if (match == null) return null;
  return SlashCommandInput(match.group(1)!, (match.group(2) ?? '').trim());
}

/// Extracts the user-visible output of a `session.slash` receipt, mirroring
/// microcrab-web: ephemeral or rejected control outputs are shown as
/// `/command: output`. Returns null when the command produced no direct output.
String? formatSlashFeedback(String command, Map<String, dynamic> receipt) {
  Map<String, dynamic>? asMap(Object? v) =>
      v is Map ? Map<String, dynamic>.from(v) : null;
  final result = asMap(receipt['result']) ?? receipt;
  final slash = asMap(result['slash']) ?? asMap(receipt['slash']);
  final lines = <String>[];
  if (slash != null) {
    final batchRejected = slash['rejected'] == true;
    final outputs = slash['control_outputs'];
    if (outputs is List) {
      for (final item in outputs) {
        final m = asMap(item);
        if (m == null) continue;
        final out = (m['output'] ?? '').toString().trim();
        if (out.isEmpty) continue;
        final visible = m['visibility'] == 'ephemeral' || m['rejected'] == true || batchRejected;
        if (!visible) continue;
        final cmd = (m['command'] ?? command).toString();
        lines.add('/$cmd: $out');
      }
    }
    if (lines.isEmpty) {
      final out = (slash['output'] ?? '').toString().trim();
      final visible = slash['visibility'] == 'ephemeral' || batchRejected;
      if (out.isNotEmpty && visible) {
        final cmd = (slash['command'] ?? command).toString();
        lines.add(out.startsWith('/') ? out : '/$cmd: $out');
      }
    }
  }
  if (lines.isEmpty) {
    for (final key in ['output', 'message']) {
      final v = result[key];
      if (v is String && v.trim().isNotEmpty) {
        lines.add('/$command: ${v.trim()}');
        break;
      }
    }
  }
  if (lines.isEmpty) return null;
  return lines.join('\n');
}

/// Action deferred until the user chooses a model after
/// model_selection_required. [sessionId] null means the draft-first home.
class _ModelSelectionRetry {
  const _ModelSelectionRetry({required this.sessionId, required this.text});

  final String? sessionId;
  final String text;
}
