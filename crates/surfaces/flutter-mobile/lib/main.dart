import 'dart:async';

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

class MicrocrabApp extends StatefulWidget {
  const MicrocrabApp({
    super.key,
    required this.controller,
    this.loginLauncher,
  });

  final AppController controller;
  final WebViewLoginLauncher? loginLauncher;

  @override
  State<MicrocrabApp> createState() => _MicrocrabAppState();
}

class _MicrocrabAppState extends State<MicrocrabApp> with WidgetsBindingObserver {
  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    super.dispose();
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.resumed) {
      unawaited(widget.controller.handleAppResumed());
    }
  }

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: widget.controller,
      builder: (context, _) {
        return MaterialApp(
          title: 'MicroCrab',
          debugShowCheckedModeBanner: false,
          theme: McTheme.light(),
          darkTheme: McTheme.dark(),
          themeMode: widget.controller.themeMode,
          home: switch (widget.controller.authStage) {
            AppAuthStage.loading => const _LaunchPlaceholder(),
            AppAuthStage.signedOut => ServerLoginScreen(
                controller: widget.controller,
                loginLauncher: widget.loginLauncher,
              ),
            AppAuthStage.authenticated => WorkspaceShell(controller: widget.controller),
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
