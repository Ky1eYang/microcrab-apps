import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

void main() {
  test('Android manifest uses an explicit network security config for LAN HTTP and system CAs', () {
    final manifest = File('android/app/src/main/AndroidManifest.xml').readAsStringSync();
    expect(manifest, contains('android:networkSecurityConfig="@xml/network_security_config"'));
    expect(manifest, isNot(contains('android:usesCleartextTraffic')));

    final config = File('android/app/src/main/res/xml/network_security_config.xml')
        .readAsStringSync()
        .replaceAll(RegExp(r'<!--[\s\S]*?-->'), '');
    expect(config, contains('<base-config cleartextTrafficPermitted="true">'));
    final anchors = RegExp(r'<certificates\s+src="([^"]+)"').allMatches(config).map((m) => m.group(1));
    expect(anchors, ['system']);
    expect(config, isNot(contains('<debug-overrides')));
  });
}
