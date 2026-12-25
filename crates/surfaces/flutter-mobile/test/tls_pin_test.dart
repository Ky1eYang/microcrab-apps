import 'package:crypto/crypto.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:microcrab_mobile/auth/server_profile.dart';
import 'package:microcrab_mobile/auth/tls_pin.dart';

void main() {
  final sampleBytes = List<int>.generate(64, (i) => i + 1);
  final sampleHex = sha256.convert(sampleBytes).toString();

  group('TLS fingerprint normalization & formatting', () {
    test('normalizes lowercase, uppercase, colon/dash/space-separated and sha256: prefix', () {
      expect(normalizeCertFingerprint(sampleHex), sampleHex);
      expect(normalizeCertFingerprint(sampleHex.toUpperCase()), sampleHex);
      expect(normalizeCertFingerprint('sha256:${formatCertFingerprint(sampleHex)}'), sampleHex);
      expect(normalizeCertFingerprint('SHA-256: ${sampleHex.substring(0, 32)} ${sampleHex.substring(32)}'), sampleHex);
      expect(normalizeCertFingerprint(''), isNull);
      expect(normalizeCertFingerprint('   '), isNull);
      expect(normalizeCertFingerprint(null), isNull);
      expect(normalizeCertFingerprint('not-a-hash'), isNull);
      expect(normalizeCertFingerprint('abcd'), isNull);
      expect(normalizeCertFingerprint('z' * 64), isNull);
    });

    test('formats 64-hex digest as uppercase colon-separated pairs', () {
      final formatted = formatCertFingerprint(sampleHex);
      expect(formatted.split(':').length, 32);
      expect(formatted, formatted.toUpperCase());
      expect(normalizeCertFingerprint(formatted), sampleHex);
    });
  });

  group('effectivePortForUri', () {
    test('uses default 443 for https/wss and 80 for http/ws', () {
      expect(effectivePortForUri(Uri.parse('https://example.com')), 443);
      expect(effectivePortForUri(Uri.parse('wss://example.com/ws')), 443);
      expect(effectivePortForUri(Uri.parse('http://example.com')), 80);
      expect(effectivePortForUri(Uri.parse('ws://example.com/ws')), 80);
      expect(effectivePortForUri(Uri.parse('https://example.com:8443')), 8443);
      expect(effectivePortForUri(Uri.parse('https://example.com:443')), 443);
    });
  });

  group('matchesPinnedCertBytes', () {
    final profile = ServerProfile(
      id: 'srv-pin',
      label: 'Pinned',
      serverUrl: 'https://crab.internal:443',
      originHeader: 'https://crab.internal',
      pinnedCertSha256: sampleHex,
    );

    test('matches exact host:port (normalized 443) and DER SHA-256', () {
      expect(
        matchesPinnedCertBytes(
          sampleBytes,
          Uri.parse('https://crab.internal/api/v1/identity'),
          profile,
        ),
        isTrue,
      );
      expect(
        matchesPinnedCertBytes(
          sampleBytes,
          Uri.parse('wss://CRAB.INTERNAL:443/api/v1/ws'),
          profile,
        ),
        isTrue,
      );
    });

    test('fails closed on mismatch, wrong host, wrong port, non-TLS, empty bytes, or missing pin', () {
      expect(
        matchesPinnedCertBytes(
          [1, 2, 3],
          Uri.parse('https://crab.internal/api/v1/identity'),
          profile,
        ),
        isFalse,
      );
      expect(
        matchesPinnedCertBytes(
          sampleBytes,
          Uri.parse('https://idp.example.com/oauth'),
          profile,
        ),
        isFalse,
      );
      expect(
        matchesPinnedCertBytes(
          sampleBytes,
          Uri.parse('https://crab.internal:8443/api/v1/identity'),
          profile,
        ),
        isFalse,
      );
      expect(
        matchesPinnedCertBytes(
          sampleBytes,
          Uri.parse('http://crab.internal:443/api/v1/identity'),
          profile,
        ),
        isFalse,
      );
      expect(
        matchesPinnedCertBytes(
          const [],
          Uri.parse('https://crab.internal/api/v1/identity'),
          profile,
        ),
        isFalse,
      );
      expect(
        matchesPinnedCertBytes(
          sampleBytes,
          Uri.parse('https://crab.internal/api/v1/identity'),
          profile.copyWith(clearPinnedCert: true),
        ),
        isFalse,
      );
    });
  });

  group('ServerProfile pinnedCertSha256 persistence', () {
    test('round-trips pinnedCertSha256 and clears cleanly', () {
      final profile = ServerProfile(
        id: 'p1',
        label: 'Lab',
        serverUrl: 'https://lab.local:8443',
        originHeader: 'https://lab.local:8443',
        pinnedCertSha256: sampleHex,
      );
      final encoded = ServerProfile.encodeList([profile]);
      final decoded = ServerProfile.decodeList(encoded).single;
      expect(decoded.pinnedCertSha256, sampleHex);

      final cleared = decoded.copyWith(clearPinnedCert: true);
      expect(cleared.pinnedCertSha256, isNull);
      expect(cleared.toJson().containsKey('pinnedCertSha256'), isFalse);

      // httpsUpgradeForRedirect preserves pinnedCertSha256.
      final httpProfile = ServerProfile(
        id: 'p2',
        label: 'Caddy',
        serverUrl: 'http://lab.local',
        originHeader: 'http://lab.local',
        pinnedCertSha256: sampleHex,
      );
      final upgraded = httpProfile.httpsUpgradeForRedirect(308, 'https://lab.local/api/v1/identity');
      expect(upgraded?.pinnedCertSha256, sampleHex);
    });
  });
}
