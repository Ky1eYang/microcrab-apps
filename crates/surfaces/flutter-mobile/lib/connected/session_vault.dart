/// Public, non-sensitive Vault projection carried on `session.vault`.
library;

class VaultSurrogateInfo {
  const VaultSurrogateInfo({
    required this.surrogate,
    this.kind,
    this.rawBytes,
    this.label,
  });

  final String surrogate;
  final String? kind;
  final int? rawBytes;
  final String? label;

  factory VaultSurrogateInfo.fromJson(Map<String, dynamic> json) => VaultSurrogateInfo(
        surrogate: (json['surrogate'] ?? '').toString(),
        kind: json['kind']?.toString(),
        rawBytes: (json['raw_bytes'] as num?)?.toInt(),
        label: json['label']?.toString(),
      );
}

/// `session.vault = {status, sealed_vault, surrogates}` from session snapshots
/// and `vault.unlock` replies.
class SessionVaultState {
  const SessionVaultState({
    required this.status,
    this.sealedVault,
    this.surrogates = const [],
  });

  /// unlocked | awaiting_caller_key | caller_key_mismatch |
  /// expired_process_incarnation | scope_or_integrity_mismatch
  final String status;

  /// Base64url MCV1 cipher box, when the session has sealed secrets.
  final String? sealedVault;
  final List<VaultSurrogateInfo> surrogates;

  bool get isUnlocked => status == 'unlocked';

  static SessionVaultState? tryParse(Object? json) {
    if (json is! Map) return null;
    final status = json['status']?.toString();
    if (status == null || status.isEmpty) return null;
    final raw = json['surrogates'];
    return SessionVaultState(
      status: status,
      sealedVault: json['sealed_vault'] is String ? json['sealed_vault'] as String : null,
      surrogates: raw is List
          ? raw
              .whereType<Map>()
              .map((m) => VaultSurrogateInfo.fromJson(Map<String, dynamic>.from(m)))
              .where((s) => s.surrogate.isNotEmpty)
              .toList()
          : const [],
    );
  }

  /// Extracts `session.vault` from a session object, if present.
  static SessionVaultState? fromSession(Object? session) {
    if (session is! Map) return null;
    return tryParse(session['vault']);
  }

  VaultSurrogateInfo? surrogate(String token) {
    for (final s in surrogates) {
      if (s.surrogate == token) return s;
    }
    return null;
  }
}
