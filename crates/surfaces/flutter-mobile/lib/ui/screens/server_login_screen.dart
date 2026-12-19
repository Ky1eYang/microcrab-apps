import 'package:material_ui/material_ui.dart';

import '../../auth/cookie_extractor.dart';
import '../../auth/server_profile.dart';
import '../../auth/webview_login_page.dart';
import '../../connected/app_controller.dart';
import '../theme.dart';

typedef WebViewLoginLauncher = Future<VerifiedWebViewLogin?> Function(
  BuildContext context,
  ServerProfile profile,
);

/// Multi-server setup and WebView login screen.
///
/// Clearly distinguishes `403 origin_not_allowed` (guiding the user to check
/// the Origin setting or server `auth.allowed_origins`) from `401` expired
/// session prompts.
class ServerLoginScreen extends StatefulWidget {
  const ServerLoginScreen({
    super.key,
    required this.controller,
    this.loginLauncher,
  });

  final AppController controller;
  final WebViewLoginLauncher? loginLauncher;

  @override
  State<ServerLoginScreen> createState() => _ServerLoginScreenState();
}

class _ServerLoginScreenState extends State<ServerLoginScreen> {
  final TextEditingController _labelController = TextEditingController();
  final TextEditingController _urlController = TextEditingController();
  final TextEditingController _originController = TextEditingController();
  bool _originEditedManually = false;
  bool _signingIn = false;
  String? _validationError;

  @override
  void initState() {
    super.initState();
    _syncFromActiveProfile();
  }

  void _syncFromActiveProfile() {
    final active = widget.controller.activeProfile;
    if (active != null) {
      _labelController.text = active.label;
      _urlController.text = active.serverUrl;
      _originController.text = active.originHeader;
      _originEditedManually =
          active.originHeader != ServerProfile.deriveDefaultOrigin(active.serverUrl);
    }
  }

  @override
  void dispose() {
    _labelController.dispose();
    _urlController.dispose();
    _originController.dispose();
    super.dispose();
  }

  void _onServerUrlChanged(String value) {
    if (!_originEditedManually) {
      _originController.text = ServerProfile.deriveDefaultOrigin(value);
    }
  }

  Future<void> _handleSignIn() async {
    final rawUrl = _urlController.text.trim();
    if (rawUrl.isEmpty) {
      setState(() => _validationError = 'Enter a microcrab server URL.');
      return;
    }
    final normalizedUrl = ServerProfile.normalizeServerUrl(rawUrl);
    final uri = Uri.tryParse(normalizedUrl);
    if (uri == null || !uri.hasScheme || uri.host.isEmpty) {
      setState(() => _validationError = 'Enter a valid http:// or https:// URL.');
      return;
    }

    setState(() {
      _validationError = null;
      _signingIn = true;
    });

    try {
      final existing = widget.controller.activeProfile;
      final profile = await widget.controller.upsertServerProfile(
        id: existing != null && existing.serverUrl == normalizedUrl ? existing.id : null,
        label: _labelController.text,
        serverUrl: normalizedUrl,
        originHeader: _originController.text,
      );

      if (!mounted) return;

      // Probe for a no-auth server first (GET /api/v1/identity without Cookie).
      final probe = await widget.controller.tryDirectConnectWithoutCookie(profile);
      if (probe != NoAuthProbeResult.loginRequired) {
        // connected: workspace entered directly.
        // failed: diagnostic is shown via controller.authErrorMessage.
        return;
      }
      if (!mounted) return;

      final VerifiedWebViewLogin? verified;
      if (widget.loginLauncher != null) {
        verified = await widget.loginLauncher!(context, profile);
      } else {
        verified = await Navigator.of(context).push<VerifiedWebViewLogin>(
          MaterialPageRoute(
            builder: (_) => WebViewLoginPage(
              profile: profile,
              cookieExtractor: widget.controller.cookieExtractor,
              verifyIdentity: (cookie) =>
                  widget.controller.verifyCookieForProfile(profile, cookie),
            ),
          ),
        );
      }

      if (verified != null && mounted) {
        await widget.controller.completeWebViewLogin(profile, verified);
      }
    } finally {
      if (mounted) {
        setState(() => _signingIn = false);
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    final tokens = EnterpriseTrustTheme.of(context);
    final authKind = widget.controller.authErrorKind;
    final authMessage = widget.controller.authErrorMessage;

    return Scaffold(
      body: SafeArea(
        child: Center(
          child: SingleChildScrollView(
            padding: const EdgeInsets.all(24),
            child: ConstrainedBox(
              constraints: const BoxConstraints(maxWidth: 460),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  Row(
                    children: [
                      Container(
                        width: 40,
                        height: 40,
                        decoration: BoxDecoration(
                          color: tokens.accent.withValues(alpha: 0.12),
                          borderRadius: BorderRadius.circular(10),
                          border: Border.all(color: tokens.accent.withValues(alpha: 0.35)),
                        ),
                        child: Icon(Icons.hub_outlined, color: tokens.accent),
                      ),
                      const SizedBox(width: 12),
                      Expanded(
                        child: Column(
                          crossAxisAlignment: CrossAxisAlignment.start,
                          children: [
                            Text(
                              'Microcrab Mobile',
                              style: Theme.of(context).textTheme.titleLarge?.copyWith(
                                    fontWeight: FontWeight.w700,
                                  ),
                            ),
                            Text(
                              'Connect to microcrab-server v0.6.19',
                              style: Theme.of(context).textTheme.bodySmall?.copyWith(
                                    color: tokens.inkSecondary,
                                  ),
                            ),
                          ],
                        ),
                      ),
                    ],
                  ),
                  const SizedBox(height: 20),
                  if (authMessage != null) ...[
                    _AuthDiagnosticCard(kind: authKind, message: authMessage),
                    const SizedBox(height: 16),
                  ],
                  if (widget.controller.profiles.isNotEmpty) ...[
                    Text(
                      'Saved Servers',
                      style: Theme.of(context).textTheme.labelMedium?.copyWith(
                            color: tokens.inkSecondary,
                            fontWeight: FontWeight.w600,
                          ),
                    ),
                    const SizedBox(height: 8),
                    Wrap(
                      spacing: 8,
                      runSpacing: 8,
                      children: [
                        for (final p in widget.controller.profiles)
                          ChoiceChip(
                            label: Text(p.label),
                            selected: widget.controller.activeProfile?.id == p.id,
                            onSelected: (_) {
                              setState(() {
                                _labelController.text = p.label;
                                _urlController.text = p.serverUrl;
                                _originController.text = p.originHeader;
                                _originEditedManually = true;
                              });
                              widget.controller.selectServerProfile(p);
                            },
                          ),
                      ],
                    ),
                    const SizedBox(height: 16),
                  ],
                  Card(
                    child: Padding(
                      padding: const EdgeInsets.all(16),
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.stretch,
                        children: [
                          TextField(
                            key: const Key('server-label-field'),
                            controller: _labelController,
                            decoration: const InputDecoration(
                              labelText: 'Server Label (optional)',
                              hintText: 'Production / Office',
                            ),
                          ),
                          const SizedBox(height: 12),
                          TextField(
                            key: const Key('server-url-field'),
                            controller: _urlController,
                            keyboardType: TextInputType.url,
                            autocorrect: false,
                            onChanged: _onServerUrlChanged,
                            decoration: const InputDecoration(
                              labelText: 'Server URL',
                              hintText: 'http://192.168.x.x:4096 or https://crab.example.com',
                              helperText:
                                  'LAN IPs / localhost without a scheme default to http://; public domains default to https://.',
                              helperMaxLines: 2,
                            ),
                          ),
                          const SizedBox(height: 12),
                          TextField(
                            key: const Key('server-origin-field'),
                            controller: _originController,
                            keyboardType: TextInputType.url,
                            autocorrect: false,
                            onChanged: (_) => _originEditedManually = true,
                            decoration: const InputDecoration(
                              labelText: 'Origin Header',
                              hintText: 'https://crab.example.com',
                              helperText:
                                  'Must match an entry in server auth.allowed_origins verbatim.',
                              helperMaxLines: 2,
                            ),
                          ),
                          if (_validationError != null) ...[
                            const SizedBox(height: 10),
                            Text(
                              _validationError!,
                              style: TextStyle(color: tokens.danger, fontSize: 12.5),
                            ),
                          ],
                          const SizedBox(height: 16),
                          FilledButton.icon(
                            key: const Key('sign-in-button'),
                            onPressed: _signingIn ? null : _handleSignIn,
                            icon: _signingIn
                                ? const SizedBox(
                                    width: 16,
                                    height: 16,
                                    child: CircularProgressIndicator(strokeWidth: 2),
                                  )
                                : const Icon(Icons.login),
                            label: Text(_signingIn ? 'Connecting...' : 'Connect / Sign in'),
                          ),
                        ],
                      ),
                    ),
                  ),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class _AuthDiagnosticCard extends StatelessWidget {
  const _AuthDiagnosticCard({
    required this.kind,
    required this.message,
  });

  final AuthFailureKind? kind;
  final String message;

  @override
  Widget build(BuildContext context) {
    final tokens = EnterpriseTrustTheme.of(context);
    final isOrigin = kind == AuthFailureKind.originNotAllowed;
    final isNetwork = kind == AuthFailureKind.network;
    final isServer = kind == AuthFailureKind.serverError;
    final color = isOrigin ? tokens.danger : tokens.warning;
    final String title;
    if (isOrigin) {
      title = 'Origin Not Allowed (403)';
    } else if (isNetwork) {
      title = 'Cannot Reach Server';
    } else if (isServer) {
      title = 'Server Error';
    } else {
      title = 'Session Expired (401)';
    }

    return Card(
      key: ValueKey(isOrigin ? 'origin-error-banner' : 'auth-error-banner'),
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(12),
        side: BorderSide(color: color.withValues(alpha: 0.6)),
      ),
      child: Padding(
        padding: const EdgeInsets.all(14),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            StatusBadge(
              label: title,
              color: color,
              icon: isOrigin
                  ? Icons.shield_outlined
                  : (isNetwork ? Icons.wifi_off_outlined : Icons.lock_clock_outlined),
            ),
            const SizedBox(height: 8),
            Text(message, style: Theme.of(context).textTheme.bodySmall),
          ],
        ),
      ),
    );
  }
}
