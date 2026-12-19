import 'package:material_ui/material_ui.dart';

import 'auth/cookie_extractor.dart';
import 'auth/credential_store.dart';
import 'connected/app_controller.dart';
import 'ui/screens/server_login_screen.dart';
import 'ui/screens/workspace_shell.dart';
import 'ui/theme.dart';

void main() {
  WidgetsFlutterBinding.ensureInitialized();
  final controller = AppController(
    credentialStore: SecureCredentialStore(),
    cookieExtractor: InAppWebViewCookieExtractor(),
  )..initialize();
  runApp(MicrocrabApp(controller: controller));
}

class MicrocrabApp extends StatelessWidget {
  const MicrocrabApp({
    super.key,
    required this.controller,
    this.loginLauncher,
  });

  final AppController controller;
  final WebViewLoginLauncher? loginLauncher;

  @override
  Widget build(BuildContext context) {
    return MaterialApp(
      title: 'Microcrab',
      debugShowCheckedModeBanner: false,
      theme: EnterpriseTrustTheme.light(),
      darkTheme: EnterpriseTrustTheme.dark(),
      themeMode: ThemeMode.system,
      home: ListenableBuilder(
        listenable: controller,
        builder: (context, _) {
          switch (controller.authStage) {
            case AppAuthStage.loading:
              return const Scaffold(
                body: Center(child: CircularProgressIndicator()),
              );
            case AppAuthStage.signedOut:
              return ServerLoginScreen(
                controller: controller,
                loginLauncher: loginLauncher,
              );
            case AppAuthStage.authenticated:
              return WorkspaceShell(controller: controller);
          }
        },
      ),
    );
  }
}
