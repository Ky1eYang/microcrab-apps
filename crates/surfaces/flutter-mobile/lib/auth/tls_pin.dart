import 'dart:io';

import 'package:crypto/crypto.dart';

import 'server_profile.dart';

/// Normalizes a SHA-256 certificate fingerprint to 64 lowercase hex characters.
/// Returns `null` when [raw] is null, empty, or not a valid SHA-256 hex digest.
String? normalizeCertFingerprint(String? raw) =>
    ServerProfile.normalizeCertSha256(raw);

/// Formats a SHA-256 fingerprint as uppercase colon-separated byte pairs
/// (e.g. `AA:BB:CC:...`). Returns the normalized string or trimmed input if
/// it is not a valid 64-hex SHA-256 digest.
String formatCertFingerprint(String raw) {
  final normalized = normalizeCertFingerprint(raw);
  if (normalized == null) return raw.trim();
  final upper = normalized.toUpperCase();
  final pairs = <String>[];
  for (var i = 0; i < upper.length; i += 2) {
    pairs.add(upper.substring(i, i + 2));
  }
  return pairs.join(':');
}

/// Returns the effective port for [uri] (443 for https/wss, 80 for http/ws).
int effectivePortForUri(Uri uri) {
  if (uri.hasPort && uri.port > 0) return uri.port;
  final scheme = uri.scheme.toLowerCase();
  if (scheme == 'https' || scheme == 'wss') return 443;
  return 80;
}

/// Computes the lowercase hex SHA-256 digest of DER-encoded certificate bytes.
String certDerSha256Hex(List<int> derBytes) =>
    sha256.convert(derBytes).toString();

/// Verifies whether DER-encoded leaf certificate bytes match [profile]'s
/// confirmed SHA-256 pin for the exact `host:port` of [profile.baseUri].
///
/// Fails closed when no valid pin is configured, when [derBytes] is empty,
/// when [targetUri] is not TLS (`https`/`wss`), or when host or normalized
/// port does not match [profile.baseUri].
bool matchesPinnedCertBytes(
  List<int>? derBytes,
  Uri targetUri,
  ServerProfile profile,
) {
  if (derBytes == null || derBytes.isEmpty) return false;
  final pin = normalizeCertFingerprint(profile.pinnedCertSha256);
  if (pin == null) return false;

  final scheme = targetUri.scheme.toLowerCase();
  if (scheme != 'https' && scheme != 'wss') return false;

  final base = profile.baseUri;
  if (!base.hasScheme || base.host.isEmpty || targetUri.host.isEmpty) {
    return false;
  }
  if (targetUri.host.toLowerCase() != base.host.toLowerCase()) {
    return false;
  }
  if (effectivePortForUri(targetUri) != effectivePortForUri(base)) {
    return false;
  }
  return certDerSha256Hex(derBytes) == pin;
}

/// Verifies whether [cert] matches [profile]'s confirmed SHA-256 pin for
/// [targetUri]'s `host:port` (normalized default 443/80).
bool matchesPinnedCert(
  X509Certificate cert,
  Uri targetUri,
  ServerProfile profile,
) =>
    matchesPinnedCertBytes(cert.der, targetUri, profile);

/// Returns a `dart:io` `badCertificateCallback` strictly scoped to [profile]'s
/// `host:port` and confirmed SHA-256 leaf certificate pin.
bool Function(X509Certificate cert, String host, int port)
    pinnedBadCertificateCallback(ServerProfile profile) {
  return (X509Certificate cert, String host, int port) {
    final targetUri = Uri(
      scheme: 'https',
      host: host,
      port: port > 0 ? port : 443,
    );
    return matchesPinnedCert(cert, targetUri, profile);
  };
}
