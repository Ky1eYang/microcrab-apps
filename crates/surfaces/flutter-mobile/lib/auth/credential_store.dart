import 'dart:convert';

import 'package:flutter_secure_storage/flutter_secure_storage.dart';

import '../connected/models.dart';
import 'server_profile.dart';

/// Persistence contract for credentials, server profiles, pinned sessions, drafts, and UI preferences.
abstract class CredentialStore {
  Future<List<ServerProfile>> loadProfiles();
  Future<void> saveProfiles(List<ServerProfile> profiles);

  Future<String?> loadActiveServerId();
  Future<void> saveActiveServerId(String? serverId);

  Future<String?> loadSessionCookie(String serverId);
  Future<void> saveSessionCookie(String serverId, String cookieValue);
  Future<void> deleteSessionCookie(String serverId);

  Future<String> getOrCreateDeviceToken(String serverId, String kind);

  Future<Set<String>> loadPinnedSessionIds(String serverId);
  Future<void> savePinnedSessionIds(String serverId, Set<String> ids);

  Future<Map<String, String>> loadDrafts(String serverId);
  Future<void> saveDraft(String serverId, String sessionId, String draft);

  Future<String?> loadThemeMode();
  Future<void> saveThemeMode(String? mode);

  Future<String?> loadLastSessionId(String serverId);
  Future<void> saveLastSessionId(String serverId, String? sessionId);

  Future<bool?> loadSidebarPinned();
  Future<void> saveSidebarPinned(bool pinned);
}

class SecureCredentialStore implements CredentialStore {
  SecureCredentialStore({FlutterSecureStorage? storage})
      : _storage = storage ??
            const FlutterSecureStorage(
              aOptions: AndroidOptions(),
              iOptions: IOSOptions(accessibility: KeychainAccessibility.first_unlock),
            );

  final FlutterSecureStorage _storage;

  static const _profilesKey = 'microcrab.server_profiles.v1';
  static const _activeServerKey = 'microcrab.active_server_id.v1';
  static const _themeModeKey = 'microcrab.theme_mode.v1';
  static const _sidebarPinnedKey = 'microcrab.sidebar_pinned.v1';

  String _cookieKey(String serverId) => 'microcrab.cookie.$serverId';
  String _deviceKey(String serverId, String kind) => 'microcrab.device.$kind.$serverId';
  String _pinsKey(String serverId) => 'microcrab.pins.$serverId';
  String _draftsKey(String serverId) => 'microcrab.drafts.$serverId';
  String _lastSessionKey(String serverId) => 'microcrab.last_session.$serverId';

  @override
  Future<List<ServerProfile>> loadProfiles() async {
    final raw = await _storage.read(key: _profilesKey);
    return ServerProfile.decodeList(raw);
  }

  @override
  Future<void> saveProfiles(List<ServerProfile> profiles) async {
    await _storage.write(key: _profilesKey, value: ServerProfile.encodeList(profiles));
  }

  @override
  Future<String?> loadActiveServerId() => _storage.read(key: _activeServerKey);

  @override
  Future<void> saveActiveServerId(String? serverId) async {
    if (serverId == null) {
      await _storage.delete(key: _activeServerKey);
    } else {
      await _storage.write(key: _activeServerKey, value: serverId);
    }
  }

  @override
  Future<String?> loadSessionCookie(String serverId) =>
      _storage.read(key: _cookieKey(serverId));

  @override
  Future<void> saveSessionCookie(String serverId, String cookieValue) =>
      _storage.write(key: _cookieKey(serverId), value: cookieValue);

  @override
  Future<void> deleteSessionCookie(String serverId) =>
      _storage.delete(key: _cookieKey(serverId));

  @override
  Future<String> getOrCreateDeviceToken(String serverId, String kind) async {
    final key = _deviceKey(serverId, kind);
    final existing = await _storage.read(key: key);
    if (existing != null && existing.isNotEmpty) return existing;
    final generated = generateUuidV4();
    await _storage.write(key: key, value: generated);
    return generated;
  }

  @override
  Future<Set<String>> loadPinnedSessionIds(String serverId) async {
    final raw = await _storage.read(key: _pinsKey(serverId));
    if (raw == null || raw.isEmpty) return <String>{};
    final decoded = jsonDecode(raw);
    if (decoded is! List) return <String>{};
    return decoded.map((e) => e.toString()).toSet();
  }

  @override
  Future<void> savePinnedSessionIds(String serverId, Set<String> ids) async {
    await _storage.write(key: _pinsKey(serverId), value: jsonEncode(ids.toList()));
  }

  @override
  Future<Map<String, String>> loadDrafts(String serverId) async {
    final raw = await _storage.read(key: _draftsKey(serverId));
    if (raw == null || raw.isEmpty) return <String, String>{};
    final decoded = jsonDecode(raw);
    if (decoded is! Map) return <String, String>{};
    return decoded.map((k, v) => MapEntry(k.toString(), v.toString()));
  }

  @override
  Future<void> saveDraft(String serverId, String sessionId, String draft) async {
    final drafts = await loadDrafts(serverId);
    if (draft.trim().isEmpty) {
      drafts.remove(sessionId);
    } else {
      drafts[sessionId] = draft;
    }
    await _storage.write(key: _draftsKey(serverId), value: jsonEncode(drafts));
  }

  @override
  Future<String?> loadThemeMode() => _storage.read(key: _themeModeKey);

  @override
  Future<void> saveThemeMode(String? mode) async {
    if (mode == null || mode.isEmpty) {
      await _storage.delete(key: _themeModeKey);
    } else {
      await _storage.write(key: _themeModeKey, value: mode);
    }
  }

  @override
  Future<String?> loadLastSessionId(String serverId) =>
      _storage.read(key: _lastSessionKey(serverId));

  @override
  Future<void> saveLastSessionId(String serverId, String? sessionId) async {
    final key = _lastSessionKey(serverId);
    if (sessionId == null || sessionId.isEmpty) {
      await _storage.delete(key: key);
    } else {
      await _storage.write(key: key, value: sessionId);
    }
  }

  @override
  Future<bool?> loadSidebarPinned() async {
    final raw = await _storage.read(key: _sidebarPinnedKey);
    if (raw == null) return null;
    return raw == 'true';
  }

  @override
  Future<void> saveSidebarPinned(bool pinned) async {
    await _storage.write(key: _sidebarPinnedKey, value: pinned ? 'true' : 'false');
  }
}

/// In-memory store for deterministic unit & widget tests.
class MemoryCredentialStore implements CredentialStore {
  List<ServerProfile> _profiles = [];
  String? _activeServerId;
  String? _themeMode;
  bool? _sidebarPinned;
  final Map<String, String> _cookies = {};
  final Map<String, String> _deviceTokens = {};
  final Map<String, Set<String>> _pins = {};
  final Map<String, Map<String, String>> _drafts = {};
  final Map<String, String> _lastSessions = {};

  @override
  Future<List<ServerProfile>> loadProfiles() async => List.unmodifiable(_profiles);

  @override
  Future<void> saveProfiles(List<ServerProfile> profiles) async {
    _profiles = List<ServerProfile>.from(profiles);
  }

  @override
  Future<String?> loadActiveServerId() async => _activeServerId;

  @override
  Future<void> saveActiveServerId(String? serverId) async {
    _activeServerId = serverId;
  }

  @override
  Future<String?> loadSessionCookie(String serverId) async => _cookies[serverId];

  @override
  Future<void> saveSessionCookie(String serverId, String cookieValue) async {
    _cookies[serverId] = cookieValue;
  }

  @override
  Future<void> deleteSessionCookie(String serverId) async {
    _cookies.remove(serverId);
  }

  @override
  Future<String> getOrCreateDeviceToken(String serverId, String kind) async {
    final key = '$serverId::$kind';
    return _deviceTokens.putIfAbsent(key, generateUuidV4);
  }

  @override
  Future<Set<String>> loadPinnedSessionIds(String serverId) async =>
      Set<String>.from(_pins[serverId] ?? const <String>{});

  @override
  Future<void> savePinnedSessionIds(String serverId, Set<String> ids) async {
    _pins[serverId] = Set<String>.from(ids);
  }

  @override
  Future<Map<String, String>> loadDrafts(String serverId) async =>
      Map<String, String>.from(_drafts[serverId] ?? const <String, String>{});

  @override
  Future<void> saveDraft(String serverId, String sessionId, String draft) async {
    final map = _drafts.putIfAbsent(serverId, () => <String, String>{});
    if (draft.trim().isEmpty) {
      map.remove(sessionId);
    } else {
      map[sessionId] = draft;
    }
  }

  @override
  Future<String?> loadThemeMode() async => _themeMode;

  @override
  Future<void> saveThemeMode(String? mode) async {
    _themeMode = mode;
  }

  @override
  Future<String?> loadLastSessionId(String serverId) async => _lastSessions[serverId];

  @override
  Future<void> saveLastSessionId(String serverId, String? sessionId) async {
    if (sessionId == null || sessionId.isEmpty) {
      _lastSessions.remove(serverId);
    } else {
      _lastSessions[serverId] = sessionId;
    }
  }

  @override
  Future<bool?> loadSidebarPinned() async => _sidebarPinned;

  @override
  Future<void> saveSidebarPinned(bool pinned) async {
    _sidebarPinned = pinned;
  }
}
