import 'dart:async';

import 'package:flutter_secure_storage/flutter_secure_storage.dart';

/// Global test bootstrap.
///
/// In widget tests (testWidgets, fake async) an unmocked
/// flutter_secure_storage method-channel call never completes, so any widget
/// test whose controller derives the caller Vault key (after a session
/// subscribed frame) hangs until the runner is killed. Route secure storage
/// to the in-memory test platform for every test file.
Future<void> testExecutable(FutureOr<void> Function() testMain) async {
  FlutterSecureStorage.setMockInitialValues(<String, String>{});
  await testMain();
}
