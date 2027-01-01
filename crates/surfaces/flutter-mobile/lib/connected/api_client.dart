import 'dart:convert';
import 'dart:io';

import '../auth/cookie_extractor.dart';
import '../auth/server_profile.dart';
import '../auth/tls_pin.dart';
import 'models.dart';
import 'vault_key.dart';

class HttpResponseData {
  const HttpResponseData({
    required this.statusCode,
    required this.body,
    this.headers = const {},
  });

  final int statusCode;
  final String body;
  final Map<String, String> headers;
}

/// Injectable HTTP transport so REST calls can be verified without sockets.
abstract class HttpTransport {
  Future<HttpResponseData> send({
    required String method,
    required Uri uri,
    required Map<String, String> headers,
    String? body,
    Duration timeout,
  });

  void close();
}

/// Pure-Dart `dart:io` transport ensuring a single `Origin` header and single
/// `Cookie: microcrab_session=<token>` header on every request.
class DartIoHttpTransport implements HttpTransport {
  DartIoHttpTransport({HttpClient? client, ServerProfile? profile})
      : _client = client ?? _buildHttpClient(profile);

  static HttpClient _buildHttpClient(ServerProfile? profile) {
    final client = HttpClient();
    if (profile != null &&
        profile.pinnedCertSha256 != null &&
        profile.pinnedCertSha256!.isNotEmpty) {
      client.badCertificateCallback = pinnedBadCertificateCallback(profile);
    }
    return client;
  }

  final HttpClient _client;

  @override
  Future<HttpResponseData> send({
    required String method,
    required Uri uri,
    required Map<String, String> headers,
    String? body,
    Duration timeout = const Duration(seconds: 30),
  }) async {
    final request = await _client.openUrl(method, uri).timeout(timeout);
    request.followRedirects = false;
    headers.forEach((key, value) {
      request.headers.set(key, value);
    });
    if (body != null) {
      final bytes = utf8.encode(body);
      request.headers.set(HttpHeaders.contentLengthHeader, bytes.length);
      request.add(bytes);
    }
    final response = await request.close().timeout(timeout);
    final responseBody = await utf8.decoder.bind(response).join().timeout(timeout);
    final responseHeaders = <String, String>{};
    response.headers.forEach((name, values) {
      responseHeaders[name.toLowerCase()] = values.join(', ');
    });
    return HttpResponseData(
      statusCode: response.statusCode,
      body: responseBody,
      headers: responseHeaders,
    );
  }

  @override
  void close() {
    _client.close(force: true);
  }
}

/// microcrab-server REST API client.
class MicrocrabApiClient {
  MicrocrabApiClient({
    required this.profile,
    this.sessionCookie,
    HttpTransport? transport,
    this.vaultKeyProvider,
  }) : _transport = transport ?? DartIoHttpTransport(profile: profile);

  final ServerProfile profile;
  String? sessionCookie;
  final HttpTransport _transport;

  /// Optional caller Vault key provider; when set, authenticated owner `/api/v1/`
  /// calls (except health and A2A) carry `X-MicroCrab-Vault-Key`.
  VaultKeyProvider? vaultKeyProvider;

  void close() => _transport.close();

  Map<String, String> buildHeaders({
    bool includeJsonContentType = false,
    String? overrideCookie,
  }) {
    final headers = <String, String>{
      'Origin': profile.normalizedOrigin,
      'Accept': 'application/json',
    };
    final token = overrideCookie ?? sessionCookie;
    if (token != null && token.isNotEmpty) {
      headers['Cookie'] = '$kMicrocrabSessionCookieName=$token';
    }
    if (includeJsonContentType) {
      headers['Content-Type'] = 'application/json';
    }
    return headers;
  }

  Future<IdentityInfo> getIdentity({String? overrideCookie}) async {
    final data = await _requestJson(
      'GET',
      '/api/v1/identity',
      overrideCookie: overrideCookie,
    );
    return IdentityInfo.fromJson(data is Map<String, dynamic> ? data : const {});
  }

  /// Logs out on the server (`POST /api/auth/logout`) with `Origin` + `Cookie`.
  /// Returns an optional IdP end_session redirect URL if the server returned 200.
  Future<String?> logout() async {
    final response = await _sendRaw('POST', '/api/auth/logout');
    if (response.statusCode == 204) {
      return null;
    }
    if (response.statusCode >= 200 && response.statusCode < 300) {
      if (response.body.trim().isEmpty) return null;
      final decoded = jsonDecode(response.body);
      if (decoded is Map<String, dynamic>) {
        return decoded['redirect']?.toString();
      }
      return null;
    }
    throw _parseError(response);
  }

  Future<List<NativeProject>> listProjects() async {
    final data = await _requestJson('GET', '/api/v1/projects');
    final list = _extractList(data, fallbackKey: 'projects');
    return list.whereType<Map<String, dynamic>>().map(NativeProject.fromJson).toList();
  }

  Future<List<NativeSession>> listSessions() async {
    final data = await _requestJson('GET', '/api/v1/sessions');
    final list = _extractList(data, fallbackKey: 'sessions');
    return list.whereType<Map<String, dynamic>>().map(NativeSession.fromJson).toList();
  }

  List<dynamic> _extractList(dynamic data, {required String fallbackKey}) {
    if (data is Map<String, dynamic>) {
      if (data['items'] is List) return data['items'] as List;
      if (data[fallbackKey] is List) return data[fallbackKey] as List;
      return const [];
    }
    if (data is List) return data;
    return const [];
  }

  /// Creates either a Remote Host project session (`projectId != null`) or an
  /// Android Sandbox session (`projectId == null` + `conversationId`).
  ///
  /// On a `creation_session_id` error matching [conversationId], performs
  /// authoritative recovery via `GET /api/v1/sessions` instead of synthesizing
  /// a fake idle session. If recovery does not confirm the session, throws an
  /// `outcomeUnknown` [ApiException] preserving the original error details.
  Future<NativeSession> createSession({
    String? projectId,
    String? conversationId,
    String? title,
    String? mode,
    String? agent,
    String? component,
    ModelSelection? modelSelection,
    String? operationId,
    List<Map<String, dynamic>> clientTools = kMobileClientToolDefinitions,
  }) async {
    final payload = <String, dynamic>{
      'project_id': projectId,
      'operation_id': operationId ?? generateUuidV4(),
      'client_tools': clientTools,
      'conversation_id': ?conversationId,
      // Exact agent component digest; the server answers `component_required`
      // when it is omitted and more than one component is configured.
      if (component != null && component.trim().isNotEmpty) 'component': component.trim(),
      if (agent != null && agent.trim().isNotEmpty) 'agent': agent.trim(),
      if (title != null && title.trim().isNotEmpty) 'title': title.trim(),
      if (mode != null && mode.trim().isNotEmpty) 'mode': mode.trim(),
      if (modelSelection != null) 'model_selection': modelSelection.toJson(),
    };

    try {
      final data = await _requestJson('POST', '/api/v1/sessions', body: payload);
      if (data is Map<String, dynamic>) {
        final sessionJson = data['session'] is Map<String, dynamic>
            ? data['session'] as Map<String, dynamic>
            : data;
        return NativeSession.fromJson(sessionJson);
      }
      throw const ApiException(
        statusCode: 500,
        code: 'invalid_response',
        message: 'Unexpected createSession response payload',
        kind: AuthFailureKind.serverError,
      );
    } on ApiException catch (e) {
      final createdId = e.details?['creation_session_id']?.toString();
      if (conversationId != null && createdId == conversationId) {
        try {
          final existing = await listSessions();
          for (final session in existing) {
            if (session.id == createdId) return session;
          }
        } catch (_) {
          // Fall through to outcomeUnknown below.
        }
        throw ApiException(
          statusCode: e.statusCode,
          code: e.code,
          message:
              'Session creation outcome for $createdId could not be confirmed: ${e.message}',
          kind: AuthFailureKind.outcomeUnknown,
          retryable: false,
          details: e.details,
        );
      }
      rethrow;
    }
  }

  /// Agent catalog for a bound Chat Only Conversation Host
  /// (`GET /api/v1/conversations/{conversation_id}/agents`, i.e. `agent.catalog`).
  Future<AgentCatalog> listConversationAgents(String conversationId) async {
    final data = await _requestJson(
      'GET',
      '/api/v1/conversations/${Uri.encodeComponent(conversationId)}/agents',
      timeout: const Duration(seconds: 60),
    );
    return AgentCatalog.fromJson(data);
  }

  /// Agent catalog for a Remote Host project
  /// (`GET /api/v1/projects/{project_id}/agents`, i.e. `agent.catalog`).
  Future<AgentCatalog> listProjectAgents(String projectId) async {
    final data = await _requestJson(
      'GET',
      '/api/v1/projects/${Uri.encodeComponent(projectId)}/agents',
      timeout: const Duration(seconds: 60),
    );
    return AgentCatalog.fromJson(data);
  }

  /// User-level session defaults (`GET /api/v1/settings` -> `effective.agent/mode`).
  Future<SessionDefaults> getUserSessionDefaults() async {
    return SessionDefaults.fromSettingsJson(await _requestJson('GET', '/api/v1/settings'));
  }

  /// Project-level session defaults (`GET /api/v1/projects/{id}/settings`).
  Future<SessionDefaults> getProjectSessionDefaults(String projectId) async {
    return SessionDefaults.fromSettingsJson(
      await _requestJson('GET', '/api/v1/projects/${Uri.encodeComponent(projectId)}/settings'),
    );
  }

  /// Activates/hydrates a session runtime (especially for project/gRPC-Host sessions).
  Future<void> openSession(String sessionId) => openRuntime(sessionId);

  Future<void> openRuntime(String sessionId) async {
    await _requestJson(
      'PUT',
      '/api/v1/sessions/$sessionId/runtime',
      body: const <String, dynamic>{},
      timeout: const Duration(seconds: 150),
    );
  }

  Future<void> closeRuntime(String sessionId) async {
    await _requestJson(
      'DELETE',
      '/api/v1/sessions/$sessionId/runtime',
      body: const <String, dynamic>{},
    );
  }

  Future<NativeSession> renameSession(
    String sessionId, {
    required String title,
    required int expectedRevision,
  }) async {
    final data = await _requestJson(
      'PATCH',
      '/api/v1/sessions/$sessionId',
      body: {'title': title, 'expected_revision': expectedRevision},
    );
    return NativeSession.fromJson(data is Map<String, dynamic> ? data : const {});
  }

  Future<void> setSessionMode(
    String sessionId, {
    required String mode,
    int? expectedRevision,
  }) async {
    await _requestJson(
      'PUT',
      '/api/v1/sessions/$sessionId/mode',
      body: {
        'mode': mode,
        'expected_revision': ?expectedRevision,
      },
    );
  }

  Future<void> archiveSession(String sessionId, {required int expectedRevision}) async {
    await _requestJson(
      'POST',
      '/api/v1/sessions/$sessionId/archive',
      body: {'expected_revision': expectedRevision},
    );
  }

  /// Detects a managed self-hosting instance that signs in with a Local Account
  /// (GET /api/v1/setup/status -> authority_kind == "local"). Such servers
  /// answer GET /api/auth/login with 404 and expect the Web login page at
  /// /login, which posts to /api/auth/local/login.
  ///
  /// Returns false for classic servers (404), non-managed deployments, managed
  /// OIDC instances, and any probe failure, so the existing WebView flow is kept.
  Future<bool> usesLocalAccountLogin() async {
    try {
      final response = await _sendRaw(
        'GET',
        '/api/v1/setup/status',
        timeout: const Duration(seconds: 8),
      );
      if (response.statusCode < 200 || response.statusCode >= 300) return false;
      final decoded = jsonDecode(response.body);
      return decoded is Map && decoded['authority_kind'] == 'local';
    } catch (_) {
      return false;
    }
  }

  /// Lists available models and default model selection (GET /api/v1/models).
  Future<ModelCatalogResponse> listModels() async {
    final data = await _requestJson('GET', '/api/v1/models');
    return ModelCatalogResponse.fromJson(data);
  }

  /// Hot-switches the active session's model & reasoning variant
  /// (PUT /api/v1/sessions/{id}/model).
  Future<NativeSession> setSessionModel(
    String sessionId, {
    required int expectedRevision,
    required ModelSelection selection,
  }) async {
    final nv = selection.normalizedVariant;
    final data = await _requestJson(
      'PUT',
      '/api/v1/sessions/$sessionId/model',
      body: <String, dynamic>{
        'expected_revision': expectedRevision,
        'provider_id': selection.providerId,
        'model': selection.model,
        'variant': ?nv,
      },
    );
    if (data is Map<String, dynamic>) {
      final sessionJson = data['session'] is Map<String, dynamic>
          ? data['session'] as Map<String, dynamic>
          : data;
      return NativeSession.fromJson(sessionJson);
    }
    throw const ApiException(
      statusCode: 500,
      code: 'invalid_response',
      message: 'Unexpected setSessionModel response payload',
      kind: AuthFailureKind.serverError,
    );
  }

  /// Queries display observations (reasoning/text/tool deltas) for a session
  /// (POST /api/v1/sessions/{id}/display/observations/query).
  Future<DisplayObservationsResponse> queryDisplayObservations(
    String sessionId, {
    int? after,
    int? highWater,
    int? limit,
    String? historyLineage,
  }) async {
    final body = <String, dynamic>{
      'after': ?after,
      'high_water': ?highWater,
      'limit': ?limit,
      if (historyLineage != null && historyLineage.isNotEmpty)
        'history_lineage': historyLineage,
    };
    final data = await _requestJson(
      'POST',
      '/api/v1/sessions/$sessionId/display/observations/query',
      body: body,
    );
    return DisplayObservationsResponse.fromJson(data);
  }

  /// Lists tool executions for a session (GET /api/v1/sessions/{id}/executions).
  Future<ExecutionListResponse> listExecutions(
    String sessionId, {
    String? cursor,
    int limit = 64,
    String? expectedRevision,
  }) async {
    final params = <String, String>{
      'limit': limit.clamp(1, 64).toString(),
      if (cursor != null && cursor.isNotEmpty) 'cursor': cursor,
      if (expectedRevision != null && expectedRevision.isNotEmpty)
        'expected_revision': expectedRevision,
    };
    final data = await _requestJson(
      'GET',
      '/api/v1/sessions/$sessionId/executions',
      queryParameters: params,
    );
    return ExecutionListResponse.fromJson(data);
  }

  /// Loads paged execution content (GET /api/v1/sessions/{id}/executions/{exec}/content).
  Future<Map<String, dynamic>> getExecutionContent(
    String sessionId,
    String executionId, {
    required String field,
    int? cursor,
    int? maxBytes,
  }) async {
    final params = <String, String>{
      'field': field,
      if (cursor != null) 'cursor': cursor.toString(),
      if (maxBytes != null) 'max_bytes': maxBytes.toString(),
    };
    final encodedExec = Uri.encodeComponent(executionId);
    final data = await _requestJson(
      'GET',
      '/api/v1/sessions/$sessionId/executions/$encodedExec/content',
      queryParameters: params,
    );
    return data is Map<String, dynamic> ? data : const <String, dynamic>{};
  }

  /// Queries per-turn model request audit (POST /api/v1/sessions/{id}/audit/requests).
  Future<AuditRequestsResponse> queryAuditRequests(
    String sessionId, {
    required int epoch,
    int? turn,
    int? round,
  }) async {
    final body = <String, dynamic>{
      'epoch': epoch,
      'turn': ?turn,
      'round': ?round,
    };
    final data = await _requestJson(
      'POST',
      '/api/v1/sessions/$sessionId/audit/requests',
      body: body,
    );
    return AuditRequestsResponse.fromJson(data);
  }

  Future<dynamic> _requestJson(
    String method,
    String path, {
    Map<String, String>? queryParameters,
    Map<String, dynamic>? body,
    String? overrideCookie,
    Duration timeout = const Duration(seconds: 30),
  }) async {
    final response = await _sendRaw(
      method,
      path,
      queryParameters: queryParameters,
      body: body,
      overrideCookie: overrideCookie,
      timeout: timeout,
    );
    if (response.statusCode >= 200 && response.statusCode < 300) {
      if (response.body.trim().isEmpty) return null;
      return jsonDecode(response.body);
    }
    throw _parseError(response);
  }

  Future<HttpResponseData> _sendRaw(
    String method,
    String path, {
    Map<String, String>? queryParameters,
    Map<String, dynamic>? body,
    String? overrideCookie,
    Duration timeout = const Duration(seconds: 30),
  }) async {
    final includeJson = method != 'GET' && body != null;
    try {
      final headers = buildHeaders(
        includeJsonContentType: includeJson,
        overrideCookie: overrideCookie,
      );
      final provider = vaultKeyProvider;
      if (provider != null &&
          path.startsWith('/api/v1/') &&
          path != '/api/v1/health' &&
          !path.startsWith('/api/v1/a2a/') &&
          overrideCookie == null) {
        try {
          final key = await provider();
          if (key != null && key.isNotEmpty) headers['X-MicroCrab-Vault-Key'] = key;
        } catch (_) {
          // Vault key is best-effort; never block the request.
        }
      }
      return await _transport.send(
        method: method,
        uri: profile.endpointUri(path, queryParameters),
        headers: headers,
        body: body != null ? jsonEncode(body) : null,
        timeout: timeout,
      );
    } on ApiException {
      rethrow;
    } catch (e) {
      throw ApiException(
        statusCode: 0,
        code: 'network_error',
        message: 'Network error: $e',
        kind: AuthFailureKind.network,
        retryable: true,
      );
    }
  }

  ApiException _parseError(HttpResponseData response) {
    String code = 'http_${response.statusCode}';
    String message = 'Request failed with HTTP ${response.statusCode}';
    bool retryable = response.statusCode >= 500;
    Map<String, dynamic>? details;

    if (response.body.trim().isNotEmpty) {
      try {
        final decoded = jsonDecode(response.body);
        if (decoded is Map<String, dynamic>) {
          final err = decoded['error'];
          if (err is Map<String, dynamic>) {
            code = (err['code'] ?? code).toString();
            message = (err['message'] ?? message).toString();
            retryable = err['retryable'] == true;
            if (err['details'] is Map<String, dynamic>) {
              details = err['details'] as Map<String, dynamic>;
            }
          }
        }
      } catch (_) {
        // Keep fallback HTTP error details.
      }
    }

    if (response.statusCode == 301 || response.statusCode == 308) {
      // Surface the redirect target so callers can upgrade same-host http -> https.
      for (final entry in response.headers.entries) {
        if (entry.key.toLowerCase() == 'location') {
          details = {...?details, 'location': entry.value};
          break;
        }
      }
    }

    final AuthFailureKind kind;
    if (response.statusCode == 403 && code == 'origin_not_allowed') {
      kind = AuthFailureKind.originNotAllowed;
    } else if (response.statusCode == 401 && code == 'outcome_unknown') {
      kind = AuthFailureKind.outcomeUnknown;
    } else if (response.statusCode == 401) {
      kind = AuthFailureKind.unauthenticated;
    } else {
      kind = AuthFailureKind.serverError;
    }

    return ApiException(
      statusCode: response.statusCode,
      code: code,
      message: message,
      kind: kind,
      retryable: retryable,
      details: details,
    );
  }
}
