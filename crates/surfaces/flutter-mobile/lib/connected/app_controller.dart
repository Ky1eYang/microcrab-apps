import 'dart:async';

import 'package:material_ui/material_ui.dart';

import '../auth/cookie_extractor.dart';
import '../auth/credential_store.dart';
import '../auth/server_profile.dart';
import 'api_client.dart';
import 'global_ws_client.dart';
import 'models.dart';
import 'session_reducer.dart';
import 'session_ws_client.dart';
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
    this.count = 1,
  });

  final UiErrorScope scope;
  final String message;
  final String? detail;
  final String? sessionId;
  final String? cardId;
  final int count;

  UiError increment() => UiError(
        scope: scope,
        message: message,
        detail: detail,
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
  });

  final String? projectId;
  final String? agent;
  final String? mode;
  final String? component;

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
  }) {
    return DraftRunTarget(
      projectId: clearProject ? null : (projectId ?? this.projectId),
      agent: clearAgent ? null : (agent ?? this.agent),
      mode: clearMode ? null : (mode ?? this.mode),
      component: clearComponent ? null : (component ?? this.component),
    );
  }
}

/// Converts raw exceptions (including ApiException) into concise, user-friendly
/// messages without exposing raw `ApiException(...)` strings.
String friendlyErrorMessage(Object error, {String? fallback}) {
  if (error is ApiException) {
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
    HttpTransport Function()? httpTransportFactory,
    WsConnector? wsConnector,
  })  : _httpTransportFactory = httpTransportFactory ?? (() => DartIoHttpTransport()),
        _wsConnector = wsConnector ?? DartIoWsConnector();

  static const draftNewSessionKey = '__draft_new__';

  final CredentialStore credentialStore;
  final CookieExtractor cookieExtractor;
  final HttpTransport Function() _httpTransportFactory;
  final WsConnector _wsConnector;

  AppAuthStage _authStage = AppAuthStage.loading;
  ThemeMode _themeMode = ThemeMode.system;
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

  MicrocrabApiClient? _apiClient;
  GlobalWsClient? _globalWs;
  SessionWsClient? _sessionWs;
  SessionTranscriptState _transcript = const SessionTranscriptState();
  SessionConnectionStatus _connectionStatus = SessionConnectionStatus.idle;
  Timer? _reconnectTimer;
  int _reconnectAttempt = 0;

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
  SessionTranscriptState get transcript => _transcript;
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
      );
    }
    if (scope == UiErrorScope.toast) {
      _pendingToast = _errors[scope];
    }
  }

  void clearUiError(UiErrorScope scope) {
    if (_errors.remove(scope) != null) {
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

  void setDraftTarget(DraftRunTarget target) {
    _draftTarget = target;
    notifyListeners();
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
  }) async {
    final normalizedUrl = ServerProfile.normalizeServerUrl(serverUrl);
    final normalizedOrigin = originHeader.trim().isEmpty
        ? ServerProfile.deriveDefaultOrigin(normalizedUrl)
        : ServerProfile.normalizeOrigin(originHeader);
    final profile = ServerProfile(
      id: id ?? generateUuidV4(),
      label: label.trim().isEmpty ? Uri.parse(normalizedUrl).host : label.trim(),
      serverUrl: normalizedUrl,
      originHeader: normalizedOrigin,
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
    _canReturnToWorkspace = false;
    _authErrorKind = null;
    _authErrorMessage = null;
    await credentialStore.saveActiveServerId(profile.id);
    await _tryRestoreSession(profile);
  }

  Future<IdentityInfo> verifyCookieForProfile(
    ServerProfile profile,
    String? cookieToken,
  ) async {
    final client = MicrocrabApiClient(
      profile: profile,
      sessionCookie: cookieToken,
      transport: _httpTransportFactory(),
    );
    try {
      return await client.getIdentity();
    } finally {
      client.close();
    }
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
      identity = await verifyCookieForProfile(profile, null);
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
      final identity = await verifyCookieForProfile(profile, savedCookie);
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
      transport: _httpTransportFactory(),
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
    try {
      final results = await Future.wait([
        client.listProjects(),
        client.listSessions(),
      ]);
      _projects = results[0] as List<NativeProject>;
      _sessions = results[1] as List<NativeSession>;
      for (final project in _projects) {
        try {
          _projectAgentCatalogs[project.id] = await client.listProjectAgents(project.id);
        } catch (_) {
          // Retried lazily when opening RunTargetSheet or creating a project session.
        }
      }
    } on ApiException catch (e) {
      _handleRuntimeApiError(e);
    } finally {
      _busy = false;
      notifyListeners();
    }
  }

  Uri? get _globalWsUri => _activeProfile?.webSocketUri('/api/v1/ws');

  Future<void> _connectGlobalWs() async {
    final profile = _activeProfile;
    if (profile == null || _authStage != AppAuthStage.authenticated) return;

    await _globalWs?.dispose();
    final ws = GlobalWsClient(
      profile: profile,
      sessionCookie: _sessionCookie,
      connector: _wsConnector,
      onSessionsChanged: () => unawaited(refreshWorkspace()),
      onResyncRequired: () => unawaited(refreshWorkspace()),
    );
    _globalWs = ws;
    try {
      await ws.connect();
      await ws.watchSessions();
      _errors.remove(UiErrorScope.serverConnection);
    } catch (_) {
      if (identical(_globalWs, ws)) _globalWs = null;
      await ws.dispose();
      rethrow;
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

  /// Creates a server-owned **Chat Only** session.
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

    _creatingSession = true;
    _busy = true;
    _errors.remove(UiErrorScope.composer);
    notifyListeners();

    try {
      final globalWs = await _ensureGlobalWsConnected();
      final conversationId = generateUuidV4();
      final browserId = await credentialStore.getOrCreateDeviceToken(profile.id, 'browser_id');
      final workspaceId = generateUuidV4();

      try {
        await globalWs.bindChatOnlyConversation(
          conversationId: conversationId,
          browserId: browserId,
          workspaceId: workspaceId,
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
      );
      _sessions = [created, ..._sessions.where((s) => s.id != created.id)];
      await selectSession(created.id);
      return created;
    } on ApiException catch (e) {
      _handleRuntimeApiError(e);
      if (!(e.isUnauthenticated || e.isOriginNotAllowed)) {
        _setUiError(
          UiErrorScope.composer,
          'Could not start chat: ${friendlyErrorMessage(e)}',
          detail: 'Failed to create Chat Only session: ${e.code}: ${e.message}',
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
      );
      _sessions = [created, ..._sessions.where((s) => s.id != created.id)];
      await selectSession(created.id);
      return created;
    } on ApiException catch (e) {
      _handleRuntimeApiError(e);
      if (!(e.isUnauthenticated || e.isOriginNotAllowed)) {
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
    _transcript = SessionTranscriptState(
      sessionId: sessionId,
      sessionMeta: meta,
    );
    _connectionStatus = SessionConnectionStatus.idle;
    notifyListeners();

    if (_activeProfile != null) {
      unawaited(credentialStore.saveLastSessionId(_activeProfile!.id, sessionId));
    }

    await previousWs?.dispose();
    if (_selectedSessionId != sessionId) return;

    await _connectSessionWs(sessionId);
  }

  Future<void> _connectSessionWs(String sessionId) async {
    final profile = _activeProfile;
    if (profile == null || _authStage != AppAuthStage.authenticated) return;
    if (_selectedSessionId != sessionId) return;

    final clientId = await credentialStore.getOrCreateDeviceToken(profile.id, 'client_id');
    final ws = SessionWsClient(
      profile: profile,
      sessionCookie: _sessionCookie,
      sessionId: sessionId,
      clientId: clientId,
      initialHistoryLineage: _transcript.historyLineage,
      connector: _wsConnector,
      onStateChanged: (next) {
        _transcript = next;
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
        } else {
          _errors.remove(UiErrorScope.sessionStream);
        }
        notifyListeners();
      },
      onDisconnected: () {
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
    try {
      await ws.connect();
      if (_selectedSessionId != sessionId) return;
      _reconnectAttempt = 0;
      _connectionStatus = SessionConnectionStatus.connected;
      _errors.remove(UiErrorScope.sessionStream);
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
    final ws = _sessionWs;
    if (text.trim().isEmpty) return;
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

    _errors.remove(UiErrorScope.composer);
    _failedSendText = null;
    _failedSendSessionId = null;
    await updateDraft(sessionId, '');
    try {
      await ws.submitTurn(text.trim());
    } catch (e) {
      await updateDraft(sessionId, text);
      _failedSendText = text.trim();
      _failedSendSessionId = sessionId;
      _setUiError(
        UiErrorScope.composer,
        'Couldn\'t send message. ${friendlyErrorMessage(e)}',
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
    try {
      await _sessionWs?.submitClientToolSecret(
        invocationId: invocationId,
        values: values,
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
    _selectedSessionId = null;
    _transcript = const SessionTranscriptState();
    _errors.clear();
    _failedSendText = null;
    _failedSendSessionId = null;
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
    await _sessionWs?.dispose();
    _sessionWs = null;
    await _globalWs?.dispose();
    _globalWs = null;
  }

  @override
  void dispose() {
    unawaited(_disconnectSockets());
    _apiClient?.close();
    super.dispose();
  }
}
