import 'dart:convert';

import 'package:flutter_test/flutter_test.dart';
import 'package:microcrab_mobile/auth/server_profile.dart';
import 'package:microcrab_mobile/connected/api_client.dart';

class _Http implements HttpTransport {
  _Http(this.status, this.body, {this.throwError = false});
  final int status;
  final String body;
  final bool throwError;
  final List<Uri> uris = [];

  @override
  Future<HttpResponseData> send({
    required String method,
    required Uri uri,
    required Map<String, String> headers,
    String? body,
    Duration timeout = const Duration(seconds: 30),
  }) async {
    uris.add(uri);
    if (throwError) throw Exception('offline');
    return HttpResponseData(statusCode: status, body: this.body);
  }

  @override
  void close() {}
}

void main() {
  final profile = ServerProfile(
    id: 'p1',
    label: 'test',
    serverUrl: 'https://mc.example',
    originHeader: 'https://mc.example',
  );

  Future<bool> probe(_Http http) =>
      MicrocrabApiClient(profile: profile, transport: http).usesLocalAccountLogin();

  test('managed local-account instance is detected via setup/status', () async {
    final http = _Http(200, jsonEncode({'phase': 'ready', 'authority_kind': 'local'}));
    expect(await probe(http), isTrue);
    expect(http.uris.single.path, '/api/v1/setup/status');
  });

  test('managed OIDC instance keeps the OIDC WebView flow', () async {
    expect(
      await probe(_Http(200, jsonEncode({'phase': 'ready', 'authority_kind': 'oidc'}))),
      isFalse,
    );
  });

  test('classic server without setup/status (404) keeps the OIDC WebView flow', () async {
    expect(await probe(_Http(404, 'not found')), isFalse);
  });

  test('malformed body or network failure falls back to the OIDC WebView flow', () async {
    expect(await probe(_Http(200, '<html>')), isFalse);
    expect(await probe(_Http(200, '[]')), isFalse);
    expect(await probe(_Http(0, '', throwError: true)), isFalse);
  });

}
