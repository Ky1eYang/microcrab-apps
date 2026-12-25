import 'package:flutter_inappwebview/flutter_inappwebview.dart';

import 'server_profile.dart';

const String kMicrocrabSessionCookieName = 'microcrab_session';

/// Native cookie bridge abstraction so WebView cookie reading/clearing can be
/// mocked in unit and widget tests.
abstract class CookieExtractor {
  Future<String?> readSessionCookie(Uri serverUri);
  Future<void> clearCookies(Uri serverUri);
}

/// Uses `flutter_inappwebview`'s native CookieManager:
/// - Android: `android.webkit.CookieManager`
/// - iOS: `WKHTTPCookieStore`
/// Both can read `HttpOnly` cookies that JavaScript cannot access.
class InAppWebViewCookieExtractor implements CookieExtractor {
  InAppWebViewCookieExtractor({CookieManager? cookieManager})
      : this._(cookieManager);

  InAppWebViewCookieExtractor._(this._cookieManager);

  final CookieManager? _cookieManager;

  CookieManager get _manager => _cookieManager ?? CookieManager.instance();

  @override
  Future<String?> readSessionCookie(Uri serverUri) async {
    final cookies = await _manager.getCookies(url: WebUri.uri(serverUri));
    for (final cookie in cookies) {
      if (cookie.name == kMicrocrabSessionCookieName) {
        final value = cookie.value?.toString().trim();
        if (value != null && value.isNotEmpty) {
          return value;
        }
      }
    }
    return null;
  }

  @override
  Future<void> clearCookies(Uri serverUri) async {
    await _manager.deleteCookies(url: WebUri.uri(serverUri));
  }
}

class VerifiedWebViewLogin {
  const VerifiedWebViewLogin({
    required this.cookieToken,
    required this.identity,
  });

  final String cookieToken;
  final IdentityInfo identity;
}

/// Polls native WebView cookie storage (accounting for iOS WKHTTPCookieStore
/// synchronization delay after 302 callback redirects) and confirms the token
/// against `GET /api/v1/identity`.
class CookiePollingCoordinator {
  const CookiePollingCoordinator({
    required this.cookieExtractor,
    required this.verifyIdentity,
    this.maxAttempts = 8,
    this.pollInterval = const Duration(milliseconds: 250),
  });

  final CookieExtractor cookieExtractor;
  final Future<IdentityInfo> Function(String cookieToken) verifyIdentity;
  final int maxAttempts;
  final Duration pollInterval;

  Future<VerifiedWebViewLogin?> pollAndVerify(Uri serverUri) async {
    String? lastToken;
    for (var attempt = 0; attempt < maxAttempts; attempt++) {
      final token = await cookieExtractor.readSessionCookie(serverUri);
      if (token != null && token.isNotEmpty && token != lastToken) {
        lastToken = token;
        try {
          final identity = await verifyIdentity(token);
          return VerifiedWebViewLogin(cookieToken: token, identity: identity);
        } on ApiException catch (e) {
          if (e.isOriginNotAllowed) {
            rethrow;
          }
          // 401 or transient mismatch: keep polling in case cookie was stale.
        }
      }
      if (attempt + 1 < maxAttempts) {
        await Future<void>.delayed(pollInterval);
      }
    }
    return null;
  }
}
