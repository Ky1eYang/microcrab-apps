import 'dart:convert';

/// Normalized server connection profile with explicit Origin header support.
///
/// microcrab-server's `check_origin` requires the `Origin` header to appear
/// exactly once and match an entry in `auth.allowed_origins` verbatim.
class ServerProfile {
  const ServerProfile({
    required this.id,
    required this.label,
    required this.serverUrl,
    required this.originHeader,
  });

  final String id;
  final String label;
  final String serverUrl;
  final String originHeader;

  Uri get baseUri => Uri.parse(normalizeServerUrl(serverUrl));

  String get normalizedOrigin => normalizeOrigin(originHeader);

  Uri endpointUri(String path, [Map<String, String>? queryParameters]) {
    final base = baseUri;
    final cleanPath = path.startsWith('/') ? path : '/$path';
    final combinedPath = base.path.endsWith('/')
        ? '${base.path.substring(0, base.path.length - 1)}$cleanPath'
        : '${base.path}$cleanPath';
    return base.replace(
      path: combinedPath,
      queryParameters:
          (queryParameters == null || queryParameters.isEmpty) ? null : queryParameters,
    );
  }

  Uri webSocketUri(String path, [Map<String, String>? queryParameters]) {
    final httpUri = endpointUri(path, queryParameters);
    final wsScheme = httpUri.scheme == 'https' ? 'wss' : 'ws';
    return httpUri.replace(scheme: wsScheme);
  }

  ServerProfile copyWith({
    String? id,
    String? label,
    String? serverUrl,
    String? originHeader,
  }) {
    return ServerProfile(
      id: id ?? this.id,
      label: label ?? this.label,
      serverUrl: serverUrl ?? this.serverUrl,
      originHeader: originHeader ?? this.originHeader,
    );
  }

  Map<String, dynamic> toJson() => {
        'id': id,
        'label': label,
        'serverUrl': serverUrl,
        'originHeader': originHeader,
      };

  factory ServerProfile.fromJson(Map<String, dynamic> json) {
    final rawUrl = (json['serverUrl'] as String? ?? '').trim();
    final rawOrigin = (json['originHeader'] as String? ?? '').trim();
    return ServerProfile(
      id: json['id'] as String,
      label: (json['label'] as String? ?? '').trim(),
      serverUrl: normalizeServerUrl(rawUrl),
      originHeader: rawOrigin.isEmpty ? deriveDefaultOrigin(rawUrl) : normalizeOrigin(rawOrigin),
    );
  }

  static String normalizeServerUrl(String raw) {
    var value = raw.trim();
    if (value.isEmpty) return '';
    if (!value.startsWith('http://') && !value.startsWith('https://')) {
      value = 'https://$value';
    }
    while (value.endsWith('/')) {
      value = value.substring(0, value.length - 1);
    }
    return value;
  }

  static String deriveDefaultOrigin(String serverUrl) {
    final normalized = normalizeServerUrl(serverUrl);
    if (normalized.isEmpty) return '';
    final uri = Uri.tryParse(normalized);
    if (uri == null || !uri.hasScheme || uri.host.isEmpty) return normalized;
    return normalizeOrigin(uri.origin);
  }

  static String normalizeOrigin(String raw) {
    var value = raw.trim();
    if (value.isEmpty) return '';
    while (value.endsWith('/')) {
      value = value.substring(0, value.length - 1);
    }
    final uri = Uri.tryParse(value);
    if (uri != null && uri.hasScheme && uri.host.isNotEmpty) {
      return uri.origin;
    }
    return value;
  }

  static String encodeList(List<ServerProfile> profiles) =>
      jsonEncode(profiles.map((p) => p.toJson()).toList());

  static List<ServerProfile> decodeList(String? raw) {
    if (raw == null || raw.trim().isEmpty) return const [];
    final decoded = jsonDecode(raw);
    if (decoded is! List) return const [];
    return decoded
        .whereType<Map<String, dynamic>>()
        .map(ServerProfile.fromJson)
        .toList();
  }
}

class IdentityInfo {
  const IdentityInfo({
    required this.id,
    required this.userId,
    this.subject,
    this.name,
    this.expiresAt,
  });

  final String id;
  final String userId;
  final String? subject;
  final String? name;
  final String? expiresAt;

  String get displayName =>
      (name != null && name!.trim().isNotEmpty) ? name!.trim() : (subject ?? userId);

  factory IdentityInfo.fromJson(Map<String, dynamic> json) {
    final id = (json['id'] ?? json['user_id'] ?? json['subject'] ?? '').toString();
    final userId = (json['user_id'] ?? json['id'] ?? '').toString();
    return IdentityInfo(
      id: id,
      userId: userId,
      subject: json['subject']?.toString(),
      name: json['name']?.toString(),
      expiresAt: json['expires_at']?.toString(),
    );
  }
}

enum AuthFailureKind {
  originNotAllowed,
  unauthenticated,
  outcomeUnknown,
  network,
  serverError,
}

class ApiException implements Exception {
  const ApiException({
    required this.statusCode,
    required this.code,
    required this.message,
    required this.kind,
    this.retryable = false,
    this.details,
  });

  final int statusCode;
  final String code;
  final String message;
  final AuthFailureKind kind;
  final bool retryable;
  final Map<String, dynamic>? details;

  bool get isOriginNotAllowed => kind == AuthFailureKind.originNotAllowed;
  bool get isUnauthenticated => kind == AuthFailureKind.unauthenticated;
  bool get isOutcomeUnknown => kind == AuthFailureKind.outcomeUnknown;

  @override
  String toString() => 'ApiException($statusCode $code): $message';
}
