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
    this.pinnedCertSha256,
  });

  final String id;
  final String label;
  final String serverUrl;
  final String originHeader;

  /// Optional confirmed SHA-256 fingerprint (64 lowercase hex chars) of the
  /// server leaf DER certificate. When null, strict platform CA trust applies.
  final String? pinnedCertSha256;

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
    String? pinnedCertSha256,
    bool clearPinnedCert = false,
  }) {
    return ServerProfile(
      id: id ?? this.id,
      label: label ?? this.label,
      serverUrl: serverUrl ?? this.serverUrl,
      originHeader: originHeader ?? this.originHeader,
      pinnedCertSha256:
          clearPinnedCert ? null : (pinnedCertSha256 ?? this.pinnedCertSha256),
    );
  }

  Map<String, dynamic> toJson() => {
        'id': id,
        'label': label,
        'serverUrl': serverUrl,
        'originHeader': originHeader,
        if (pinnedCertSha256 != null && pinnedCertSha256!.isNotEmpty)
          'pinnedCertSha256': pinnedCertSha256,
      };

  factory ServerProfile.fromJson(Map<String, dynamic> json) {
    final rawUrl = (json['serverUrl'] as String? ?? '').trim();
    final rawOrigin = (json['originHeader'] as String? ?? '').trim();
    final rawPin = json['pinnedCertSha256']?.toString();
    return ServerProfile(
      id: json['id'] as String,
      label: (json['label'] as String? ?? '').trim(),
      serverUrl: normalizeServerUrl(rawUrl),
      originHeader: rawOrigin.isEmpty ? deriveDefaultOrigin(rawUrl) : normalizeOrigin(rawOrigin),
      pinnedCertSha256: normalizeCertSha256(rawPin),
    );
  }

  /// Normalizes a SHA-256 certificate fingerprint to 64 lowercase hex chars.
  /// Strips optional `sha256:` / `sha-256:` prefix, colons, hyphens and spaces.
  /// Returns null when empty or invalid.
  static String? normalizeCertSha256(String? raw) {
    if (raw == null) return null;
    var value = raw.trim().toLowerCase();
    if (value.isEmpty) return null;
    if (value.startsWith('sha256:')) {
      value = value.substring('sha256:'.length);
    } else if (value.startsWith('sha-256:')) {
      value = value.substring('sha-256:'.length);
    }
    value = value.replaceAll(RegExp(r'[:\s-]+'), '');
    if (!RegExp(r'^[0-9a-f]{64}$').hasMatch(value)) return null;
    return value;
  }

  /// Normalizes a user-entered server URL.
  ///
  /// An explicit http/https scheme (case-insensitive) is preserved
  /// (lower-cased). When no scheme is given, LAN / loopback / Tailscale hosts
  /// and bare IPv4 literals default to http (typical local plaintext
  /// microcrab-server deployments), while public domain names default to https.
  static String normalizeServerUrl(String raw) {
    var value = raw.trim();
    if (value.isEmpty) return '';
    final lower = value.toLowerCase();
    if (lower.startsWith('http://')) {
      value = 'http://${value.substring('http://'.length)}';
    } else if (lower.startsWith('https://')) {
      value = 'https://${value.substring('https://'.length)}';
    } else {
      value = '${defaultSchemeForHost(value)}://$value';
    }
    while (value.endsWith('/')) {
      value = value.substring(0, value.length - 1);
    }
    return value;
  }

  /// Returns http for local/LAN/private hosts and bare IPv4 literals,
  /// https for public hostnames. [hostWithOptionalPortAndPath] may include a
  /// port and/or path suffix.
  static String defaultSchemeForHost(String hostWithOptionalPortAndPath) {
    var host = hostWithOptionalPortAndPath.trim();
    final slash = host.indexOf('/');
    if (slash >= 0) host = host.substring(0, slash);
    final at = host.lastIndexOf('@');
    if (at >= 0) host = host.substring(at + 1);
    if (host.startsWith('[')) {
      final end = host.indexOf(']');
      host = end > 0 ? host.substring(1, end) : host.substring(1);
    } else {
      final colon = host.indexOf(':');
      // Only strip the port for non-IPv6 hosts (a bare IPv6 has several colons).
      if (colon >= 0 && host.indexOf(':', colon + 1) < 0) {
        host = host.substring(0, colon);
      }
    }
    host = host.toLowerCase();
    if (host.endsWith('.')) host = host.substring(0, host.length - 1);

    if (host == 'localhost' || host.endsWith('.localhost') || host.endsWith('.local')) {
      return 'http';
    }
    if (host == '::1' || host == '0:0:0:0:0:0:0:1') return 'http';

    // Every bare IPv4 literal (LAN, loopback, CGNAT/Tailscale, or public)
    // defaults to plaintext http; users can still type https:// explicitly.
    if (_parseIpv4(host) != null) return 'http';
    return 'https';
  }

  static List<int>? _parseIpv4(String host) {
    final parts = host.split('.');
    if (parts.length != 4) return null;
    final out = <int>[];
    for (final part in parts) {
      if (part.isEmpty || part.length > 3 || !RegExp(r'^\d+$').hasMatch(part)) return null;
      final n = int.parse(part);
      if (n > 255) return null;
      out.add(n);
    }
    return out;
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
    final lower = value.toLowerCase();
    if (lower.startsWith('http://') || lower.startsWith('https://')) {
      final scheme = lower.startsWith('https://') ? 'https' : 'http';
      value = '$scheme://${value.substring(scheme.length + 3)}';
    } else if (!value.contains('://')) {
      // Bare host / LAN IP typed into the Origin field: apply the same
      // smart scheme default as the server URL.
      value = '${defaultSchemeForHost(value)}://$value';
    }
    final uri = Uri.tryParse(value);
    if (uri != null && uri.hasScheme && uri.host.isNotEmpty) {
      return uri.origin;
    }
    return value;
  }

  /// Returns this profile upgraded to https when an http request was answered
  /// with HTTP 301/308 whose Location points to https on the same host
  /// (case-insensitive). Cross-host redirects, relative locations and
  /// downgrades return null so the original redirect error is kept.
  ///
  /// A non-default HTTPS port from Location is preserved; :443 is omitted.
  /// The base path is preserved: an /api/... suffix in Location is stripped,
  /// otherwise the original base path is kept.
  ServerProfile? httpsUpgradeForRedirect(int statusCode, String? location) {
    if (statusCode != 301 && statusCode != 308) return null;
    final base = baseUri;
    if (base.scheme != 'http' || base.host.isEmpty) return null;
    final raw = location?.trim() ?? '';
    if (raw.isEmpty) return null;
    final target = Uri.tryParse(raw);
    if (target == null || !target.isAbsolute || target.scheme.toLowerCase() != 'https') {
      return null;
    }
    if (target.host.isEmpty || target.host.toLowerCase() != base.host.toLowerCase()) {
      return null;
    }

    final host = target.host.contains(':') ? '[${target.host}]' : target.host;
    final port = target.hasPort && target.port != 443 ? ':${target.port}' : '';
    var path = target.path;
    final apiIndex = path.indexOf('/api/');
    if (apiIndex >= 0) {
      path = path.substring(0, apiIndex);
    } else {
      path = base.path;
    }
    while (path.endsWith('/')) {
      path = path.substring(0, path.length - 1);
    }
    final upgradedUrl = 'https://$host$port$path';
    final newOrigin = Uri.parse(upgradedUrl).origin;

    final oldOrigin = normalizedOrigin;
    final oldHttpOrigin = base.origin;
    final syncOrigin = originHeader.trim().isEmpty ||
        oldOrigin.toLowerCase() == oldHttpOrigin.toLowerCase();
    return copyWith(
      serverUrl: upgradedUrl,
      originHeader: syncOrigin ? newOrigin : originHeader,
    );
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
