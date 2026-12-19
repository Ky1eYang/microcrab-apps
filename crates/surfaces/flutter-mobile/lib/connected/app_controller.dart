import 'dart:async';

import 'package:flutter/foundation.dart';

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
  /// Server answered 200 without credentials: entered the workspace directly.
  connected,

  /// Server answered 401: the user must sign in (open the WebView login).
  loginRequired,

  /// Origin rejected (403), network failure, or other error. A diagnostic
  /// message is exposed via authErrorMessage; do not open the WebView.
  failed,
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

  final CredentialStore credentialStore;
  final CookieExtractor cookieExtractor;
  final HttpTransport Function() _httpTransportFactory;
  final WsConnector _wsConnector;

  AppAuthStage _authStage = AppAuthStage.loading;
  List<ServerProfile> _profiles = const [];
  ServerProfile? _activeProfile;
  String? _sessionCookie;
  IdentityInfo? _identity;

  AuthFailureKind? _authErrorKind;
  String? _authErrorMessage;
  String? _bannerError;
  final Map<String, AgentCatalog> _projectAgentCatalogs = {};

  List<NativeProject> _projects = const [];
  List<NativeSession> _sessions = const [];
  Set<String> _pinnedSessionIds = const {};
  Map<String, String> _drafts = const {};
  String _searchQuery = '';
  String? _selectedSessionId;
  bool _busy = false;
  bool _creatingSession = false;

  MicrocrabApiClient? _apiClient;
  GlobalWsClient? _globalWs;
  SessionWsClient? _sessionWs;
  SessionTranscriptState _transcript = const SessionTranscriptState();

  AppAuthStage get authStage => _authStage;
  List<ServerProfile> get profiles => List.unmodifiable(_profiles);
  ServerProfile? get activeProfile => _activeProfile;
  IdentityInfo? get identity => _identity;
  AuthFailureKind? get authErrorKind => _authErrorKind;
  String? get authErrorMessage => _authErrorMessage;
  String? get bannerError => _bannerError;
  List<NativeProject> get projects => List.unmodifiable(_projects);
  List<NativeSession> get sessions => List.unmodifiable(_sessions);
  Set<String> get pinnedSessionIds => Set.unmodifiable(_pinnedSessionIds);
  String get searchQuery => _searchQuery;
  String? get selectedSessionId => _selectedSessionId;
  bool get busy => _busy;

  /// True while a New Chat Only creation (binding + POST) is in flight.
  bool get creatingSession => _creatingSession;
  SessionTranscriptState get transcript => _transcript;

  NativeSession? get selectedSession {
    if (_selectedSessionId == null) return null;
    for (final s in _sessions) {
      if (s.id == _selectedSessionId) return s;
    }
    return _transcript.sessionMeta;
  }

  String draftForSession(String sessionId) => _drafts[sessionId] ?? '';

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

  Future<void> initialize() async {
    _authStage = AppAuthStage.loading;
    notifyListeners();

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

  /// Returns to the server endpoint picker/login screen without revoking the
  /// current server's saved session cookie.
  Future<void> openServerSwitcher() async {
    await _disconnectSockets();
    _apiClient?.close();
    _apiClient = null;
    _projectAgentCatalogs.clear();
    _authStage = AppAuthStage.signedOut;
    _authErrorKind = null;
    _authErrorMessage = null;
    notifyListeners();
  }

  Future<void> selectServerProfile(ServerProfile profile) async {
    await _disconnectSockets();
    _activeProfile = profile;
    _authErrorKind = null;
    _authErrorMessage = null;
    await credentialStore.saveActiveServerId(profile.id);
    await _tryRestoreSession(profile);
  }

  /// Verifies a cookie token against `GET /api/v1/identity` for [profile].
  /// A null/empty [cookieToken] sends no Cookie header (no-auth probe).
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

  /// Completes authentication after WebView login extracts and verifies the cookie.
  Future<void> completeWebViewLogin(
    ServerProfile profile,
    VerifiedWebViewLogin login,
  ) async {
    _activeProfile = profile;
    _sessionCookie = login.cookieToken;
    _identity = login.identity;
    _authErrorKind = null;
    _authErrorMessage = null;
    await credentialStore.saveActiveServerId(profile.id);
    await credentialStore.saveSessionCookie(profile.id, login.cookieToken);
    await _enterAuthenticatedWorkspace();
  }

  /// Probes whether [profile] is a no-auth server by calling
  /// GET /api/v1/identity without any Cookie (Origin is still sent).
  ///
  /// On 200 the workspace is entered directly with a null session cookie.
  /// On 401 [NoAuthProbeResult.loginRequired] is returned so the caller can
  /// fall back to the WebView login. Other failures set authErrorMessage.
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
    _authErrorKind = null;
    _authErrorMessage = null;
    await credentialStore.saveActiveServerId(profile.id);
    // Drop any stale cookie so later restarts use the no-auth probe again.
    await credentialStore.deleteSessionCookie(profile.id);
    await _enterAuthenticatedWorkspace();
    return NoAuthProbeResult.connected;
  }

  Future<void> _tryRestoreSession(ServerProfile profile) async {
    final savedCookie = await credentialStore.loadSessionCookie(profile.id);
    if (savedCookie == null || savedCookie.isEmpty) {
      // No saved cookie: the server may be a no-auth LAN deployment. Probe once
      // so restarting the app reconnects seamlessly.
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
    // Null in no-auth mode: requests are then sent without a Cookie header.
    final cookie = _sessionCookie;

    _apiClient?.close();
    _apiClient = MicrocrabApiClient(
      profile: profile,
      sessionCookie: cookie,
      transport: _httpTransportFactory(),
    );

    _pinnedSessionIds = await credentialStore.loadPinnedSessionIds(profile.id);
    _drafts = await credentialStore.loadDrafts(profile.id);
    _authStage = AppAuthStage.authenticated;
    notifyListeners();

    await refreshWorkspace();
    try {
      await _connectGlobalWs();
    } catch (e) {
      // REST still works; New Chat Only retries the connection and reports it.
      _bannerError ??= 'Global WebSocket $_globalWsUri connection failed: $e';
      notifyListeners();
    }
  }

  Future<void> refreshWorkspace() async {
    final client = _apiClient;
    if (client == null) return;
    _busy = true;
    // Do not clear _bannerError here: background refreshes (sessions.changed,
    // resync, pull-to-refresh) must not wipe an error from a failed action.
    notifyListeners();
    try {
      final results = await Future.wait([
        client.listProjects(),
        client.listSessions(),
      ]);
      _projects = results[0] as List<NativeProject>;
      _sessions = results[1] as List<NativeSession>;
      // Prefetch Remote Host project agent catalogs (best effort) so that
      // creating a project session can pick the exact component digest.
      for (final project in _projects) {
        try {
          _projectAgentCatalogs[project.id] = await client.listProjectAgents(project.id);
        } catch (_) {
          // Retried lazily in createProjectSession().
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

  /// Opens the global /api/v1/ws socket and subscribes to sessions.watch.
  ///
  /// Failures are rethrown to the caller so user actions (e.g. New Chat Only)
  /// can surface the exact reason; background callers may choose to ignore.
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
    } catch (_) {
      if (identical(_globalWs, ws)) _globalWs = null;
      await ws.dispose();
      rethrow;
    }
  }

  /// Ensures the global socket is connected before conversation.binding.
  /// Throws with the WS URI and the underlying error when it cannot connect.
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

  /// Loads the agent catalog (cached from [refreshWorkspace] when available,
  /// otherwise fetched lazily) and picks the default component digest the same
  /// way microcrab-web does. Throws a descriptive error when no usable
  /// component exists.
  Future<AgentComponentSelection> _resolveAgentComponent(
    MicrocrabApiClient client, {
    String? conversationId,
    String? projectId,
  }) async {
    AgentCatalog catalog;
    if (conversationId != null) {
      // Conversation catalogs are bound to one Conversation; always fetch fresh.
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
    SessionDefaults defaults = const SessionDefaults();
    try {
      defaults = projectId != null
          ? await client.getProjectSessionDefaults(projectId)
          : await client.getUserSessionDefaults();
    } catch (_) {
      // Defaults are optional; fall back to the first catalog row.
    }
    final selection = selectDefaultAgentComponent(catalog.items, defaults: defaults);
    if (selection == null) {
      final suffix = catalog.unavailable > 0
          ? ' (${catalog.unavailable} configured component(s) unavailable)'
          : '';
      throw StateError('No available agent component on the server$suffix');
    }
    return selection;
  }

  /// Creates a server-owned **Chat Only** session:
  /// 1. Sends `conversation.binding` with `host_flavor: "chat_only"` on `/api/v1/ws`.
  /// 2. Calls `POST /api/v1/sessions` with `project_id: null` + `conversation_id`.
  Future<NativeSession?> createChatOnlySession({String? title}) async {
    final profile = _activeProfile;
    final client = _apiClient;
    if (profile == null || client == null) return null;
    if (_creatingSession) return null;

    _creatingSession = true;
    _busy = true;
    _bannerError = null;
    notifyListeners();

    try {
      final globalWs = await _ensureGlobalWsConnected();
      final conversationId = generateUuidV4();
      final browserId = await credentialStore.getOrCreateDeviceToken(profile.id, 'browser_id');
      // microcrab-web stores one workspace_id per conversation; the server pins
      // (host_id = browser_id, workspace_id) to a single Conversation and rejects
      // reuse with workspace_in_use. Use a fresh workspace per conversation.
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

      // The server requires the exact agent component digest when more than
      // one backend component is configured (`component_required`).
      final selection = await _resolveAgentComponent(client, conversationId: conversationId);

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
        _bannerError = 'Failed to create Chat Only session: ${e.code}: ${e.message}';
      }
      return null;
    } catch (e) {
      _bannerError = 'Failed to create Chat Only session: $e';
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
  }) async {
    final client = _apiClient;
    if (client == null) return null;
    _busy = true;
    _bannerError = null;
    notifyListeners();
    try {
      final selection = await _resolveAgentComponent(client, projectId: projectId);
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
        _bannerError = 'Failed to create project session: ${e.code}: ${e.message}';
      }
      return null;
    } catch (e) {
      _bannerError = 'Failed to create project session: $e';
      return null;
    } finally {
      _busy = false;
      notifyListeners();
    }
  }

  Future<void> selectSession(String? sessionId) async {
    if (_selectedSessionId == sessionId && _sessionWs?.isConnected == true) {
      return;
    }
    final previousWs = _sessionWs;
    _sessionWs = null;
    if (_selectedSessionId != sessionId) {
      // Leaving a chat (back to the list) or switching sessions: drop errors
      // raised inside the previous chat (e.g. a failed message send) so they
      // do not linger on the session list or in the next session. Errors on
      // the list itself (failed New Chat Only) are untouched because the
      // selection does not change there.
      _bannerError = null;
    }
    _selectedSessionId = sessionId;

    if (sessionId == null) {
      _transcript = const SessionTranscriptState();
      notifyListeners();
      await previousWs?.dispose();
      return;
    }

    final meta = _sessions.where((s) => s.id == sessionId).firstOrNull;
    _transcript = SessionTranscriptState(
      sessionId: sessionId,
      sessionMeta: meta,
    );
    notifyListeners();

    await previousWs?.dispose();
    if (_selectedSessionId != sessionId) return;

    final profile = _activeProfile;
    if (profile == null || _authStage != AppAuthStage.authenticated) return;
    final cookie = _sessionCookie;

    final clientId = await credentialStore.getOrCreateDeviceToken(profile.id, 'client_id');
    final ws = SessionWsClient(
      profile: profile,
      sessionCookie: cookie,
      sessionId: sessionId,
      clientId: clientId,
      connector: _wsConnector,
      onStateChanged: (next) {
        _transcript = next;
        if (next.sessionMeta != null) {
          _sessions = [
            for (final s in _sessions) s.id == next.sessionMeta!.id ? next.sessionMeta! : s,
          ];
        }
        notifyListeners();
      },
    );
    _sessionWs = ws;
    try {
      await ws.connect();
    } catch (e) {
      _bannerError = 'Session stream connection error: $e';
      notifyListeners();
    }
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

  Future<void> sendMessage(String text) async {
    final sessionId = _selectedSessionId;
    final ws = _sessionWs;
    if (sessionId == null || text.trim().isEmpty) return;
    if (ws == null || !ws.isConnected) {
      _bannerError = 'Cannot send message: the session connection is not open. '
          'Re-open the session or check the server connection.';
      notifyListeners();
      return;
    }

    await updateDraft(sessionId, '');
    try {
      await ws.submitTurn(text.trim());
    } catch (e) {
      // Restore draft if send failed so user never loses text.
      await updateDraft(sessionId, text);
      _bannerError = 'Failed to send message: $e';
      notifyListeners();
    }
  }

  Future<void> cancelActiveTurn() async {
    try {
      await _sessionWs?.cancelTurn();
    } catch (e) {
      _bannerError = 'Failed to interrupt turn: $e';
      notifyListeners();
    }
  }

  Future<void> replyPermission({
    required String requestId,
    required bool allow,
    String? reason,
  }) async {
    try {
      await _sessionWs?.replyPermission(
        requestId: requestId,
        allow: allow,
        userReason: reason,
      );
    } catch (e) {
      _bannerError = 'Failed to reply to permission: $e';
      notifyListeners();
    }
  }

  Future<void> replyRoundLimit({
    required String requestId,
    required bool continueRunning,
  }) async {
    try {
      await _sessionWs?.replyRoundLimit(
        requestId: requestId,
        continueRunning: continueRunning,
      );
    } catch (e) {
      _bannerError = 'Failed to reply to round limit: $e';
      notifyListeners();
    }
  }

  Future<void> replyClientToolQuestion({
    required String invocationId,
    required bool dismissed,
    List<Map<String, dynamic>> answers = const [],
  }) async {
    try {
      await _sessionWs?.replyClientToolQuestion(
        invocationId: invocationId,
        dismissed: dismissed,
        answers: answers,
      );
    } catch (e) {
      _bannerError = 'Failed to submit answer: $e';
      notifyListeners();
    }
  }

  Future<void> submitClientToolSecret({
    required String invocationId,
    required Map<String, String> values,
  }) async {
    try {
      await _sessionWs?.submitClientToolSecret(
        invocationId: invocationId,
        values: values,
      );
    } catch (e) {
      _bannerError = 'Failed to submit secret: $e';
      notifyListeners();
    }
  }

  Future<void> declineClientToolSecret({required String invocationId}) async {
    try {
      await _sessionWs?.declineClientToolSecret(invocationId: invocationId);
    } catch (e) {
      _bannerError = 'Failed to decline secret request: $e';
      notifyListeners();
    }
  }

  /// Logs out via `POST /api/auth/logout` (with `Origin` + `Cookie`), clears
  /// WebView cookies and stored token, and returns to the login screen.
  Future<void> logout() async {
    final profile = _activeProfile;
    // In no-auth mode there is no server session to revoke; just disconnect.
    if (_sessionCookie != null && _sessionCookie!.isNotEmpty) {
      try {
        await _apiClient?.logout();
      } catch (_) {
        // Proceed to clear local credentials even if server is unreachable.
      }
    }
    await _disconnectSockets();
    if (profile != null) {
      await credentialStore.deleteSessionCookie(profile.id);
      try {
        await cookieExtractor.clearCookies(profile.baseUri);
      } catch (_) {
        // Ignore platform cookie manager errors in headless environments.
      }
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
    _bannerError = null;
    _authStage = AppAuthStage.signedOut;
    notifyListeners();
  }

  void clearBannerError() {
    _bannerError = null;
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
      _authStage = AppAuthStage.signedOut;
    } else {
      _bannerError = e.message;
    }
    notifyListeners();
  }

  Future<void> _disconnectSockets() async {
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
