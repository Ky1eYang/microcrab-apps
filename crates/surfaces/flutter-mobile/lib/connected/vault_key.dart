import 'dart:convert';
import 'dart:math';
import 'dart:typed_data';

import 'package:crypto/crypto.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';

/// Caller composite Vault key (`VaultKekSource::CallerComposite`), derived with
/// the same formula as microcrab-web `src/client/vault-key.ts`:
///
///   sha256("mc-caller-composite-v1\0" + normalizedBase + "\0" + owner + "\0" || seed32)
///
/// The Web client keeps its random 32-byte seed in the browser's IndexedDB, so
/// a mobile-generated seed yields a different key: secrets sealed by a Web
/// browser stay locked on mobile (and vice versa) unless the seed is shared.
const String kVaultKeyDomain = 'mc-caller-composite-v1\u0000';

/// Supplies the 64-hex caller Vault key for the active server and owner.
typedef VaultKeyProvider = Future<String?> Function();

/// Mirrors web `normalizeBaseUrl`: `<origin>/`.
String normalizeVaultApiBase(Uri base) => '${base.origin}/';

String _hex(List<int> bytes) =>
    bytes.map((b) => b.toRadixString(16).padLeft(2, '0')).join();

/// Pure derivation of the composite key hex from base, owner and 32-byte seed.
String deriveCallerVaultKeyHex(String normalizedBase, String owner, List<int> seed32) {
  final prefix = utf8.encode('$kVaultKeyDomain$normalizedBase\u0000$owner\u0000');
  final combined = Uint8List(prefix.length + seed32.length)
    ..setAll(0, prefix)
    ..setAll(prefix.length, seed32);
  final hex = _hex(sha256.convert(combined).bytes);
  // Defensive non-zero guard for VaultKekSource::CallerComposite.
  if (RegExp(r'^0+$').hasMatch(hex)) return '01${hex.substring(2)}';
  return hex;
}

Uint8List generateNonZeroSeed([Random? random]) {
  final rng = random ?? Random.secure();
  final seed = Uint8List(32);
  for (var attempt = 0; attempt < 8; attempt++) {
    for (var i = 0; i < 32; i++) {
      seed[i] = rng.nextInt(256);
    }
    if (seed.any((b) => b != 0)) return seed;
  }
  seed[0] = 1;
  return seed;
}

abstract class VaultSeedStore {
  Future<String?> read(String key);
  Future<void> write(String key, String value);
}

class SecureVaultSeedStore implements VaultSeedStore {
  SecureVaultSeedStore({FlutterSecureStorage? storage})
      : _storage = storage ??
            const FlutterSecureStorage(
              aOptions: AndroidOptions(),
              iOptions: IOSOptions(accessibility: KeychainAccessibility.first_unlock),
            );

  final FlutterSecureStorage _storage;

  @override
  Future<String?> read(String key) => _storage.read(key: key);

  @override
  Future<void> write(String key, String value) => _storage.write(key: key, value: value);
}

class MemoryVaultSeedStore implements VaultSeedStore {
  final Map<String, String> values = {};

  @override
  Future<String?> read(String key) async => values[key];

  @override
  Future<void> write(String key, String value) async => values[key] = value;
}

/// Persists one mobile-generated seed per (server, owner) and derives the key.
class CallerVaultKeyStore {
  CallerVaultKeyStore({VaultSeedStore? store, this._random})
      : _store = store ?? SecureVaultSeedStore();

  final VaultSeedStore _store;
  final Random? _random;
  final Map<String, Future<String>> _inflight = {};

  static String storageKey(String serverId, String owner) =>
      'microcrab.vault.seed.v1.$serverId.$owner';

  Future<Uint8List> _seed(String serverId, String owner) async {
    final key = storageKey(serverId, owner);
    try {
      final raw = await _store.read(key);
      if (raw != null && raw.isNotEmpty) {
        final bytes = base64Decode(raw);
        if (bytes.length == 32 && bytes.any((b) => b != 0)) {
          return Uint8List.fromList(bytes);
        }
      }
    } catch (_) {
      // Unreadable seed: fall through and create a new one.
    }
    final seed = generateNonZeroSeed(_random);
    try {
      await _store.write(key, base64Encode(seed));
    } catch (_) {
      // Storage failure: key stays valid for this process only.
    }
    return seed;
  }

  /// Returns the 64-hex caller key for [serverId] / [apiBase] / [owner].
  Future<String> keyHex({
    required String serverId,
    required Uri apiBase,
    required String owner,
  }) {
    final scope = '$serverId\u0000$owner';
    final existing = _inflight[scope];
    if (existing != null) return existing;
    final future = _seed(serverId, owner)
        .then((seed) => deriveCallerVaultKeyHex(normalizeVaultApiBase(apiBase), owner, seed))
        .whenComplete(() {
          _inflight.remove(scope);
        });
    _inflight[scope] = future;
    return future;
  }
}
