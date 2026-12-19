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
    return ListenableBuilder(
      listenable: controller,
      builder: (context, _) {
        return MaterialApp(
          title: 'MicroCrab',
          debugShowCheckedModeBanner: false,
          theme: McTheme.light(),
          darkTheme: McTheme.dark(),
          themeMode: controller.themeMode,
          home: switch (controller.authStage) {
            AppAuthStage.loading => const _LaunchPlaceholder(),
            AppAuthStage.signedOut => ServerLoginScreen(
                controller: controller,
                loginLauncher: loginLauncher,
              ),
            AppAuthStage.authenticated => WorkspaceShell(controller: controller),
          },
        );
      },
    );
  }
}

class _LaunchPlaceholder extends StatelessWidget {
  const _LaunchPlaceholder();

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    return Scaffold(
      backgroundColor: t.canvas,
      body: Center(
        child: SizedBox(
          width: 24,
          height: 24,
          child: CircularProgressIndicator(
            strokeWidth: 2,
            color: t.inkSecondary,
          ),
        ),
      ),
    );
  }
}
