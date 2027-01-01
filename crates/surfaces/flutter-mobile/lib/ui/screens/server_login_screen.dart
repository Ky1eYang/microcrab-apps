import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../../auth/cookie_extractor.dart';
import '../../auth/server_profile.dart';
import '../../auth/tls_pin.dart';
import '../../auth/webview_login_page.dart';
import '../../connected/api_client.dart';
import '../../connected/app_controller.dart';
import '../theme.dart';
import 'error_banner.dart';

typedef WebViewLoginLauncher = Future<VerifiedWebViewLogin?> Function(
  BuildContext context,
  ServerProfile profile,
);

/// Frameless server connection & authentication onboarding screen (Section 4.4)
/// with PopScope handling: returns to workspace if opened via Switch server,
/// otherwise requires double-back within 2s to exit.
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
  final _formKey = GlobalKey<FormState>();
  final _labelController = TextEditingController();
  final _urlController = TextEditingController();
  final _originController = TextEditingController();
  final _tlsPinController = TextEditingController();

  bool _originEditedManually = false;
  bool _showAdvanced = false;
  bool _submitting = false;
  DateTime? _lastBackPressedAt;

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
      _tlsPinController.text = active.pinnedCertSha256 != null
          ? formatCertFingerprint(active.pinnedCertSha256!)
          : '';
    } else {
      _labelController.text = 'My MicroCrab';
      _urlController.text = 'http://';
      _originController.text = '';
      _tlsPinController.text = '';
    }
  }

  @override
  void dispose() {
    _labelController.dispose();
    _urlController.dispose();
    _originController.dispose();
    _tlsPinController.dispose();
    super.dispose();
  }

  void _onServerUrlChanged(String value) {
    if (_originEditedManually) return;
    final derived = ServerProfile.deriveDefaultOrigin(value);
    if (derived.isNotEmpty) {
      _originController.text = derived;
    }
  }

  void _handleBack(bool didPop) {
    if (didPop) return;
    if (widget.controller.canReturnToWorkspace) {
      widget.controller.cancelServerSwitcher();
      return;
    }
    final now = DateTime.now();
    if (_lastBackPressedAt != null &&
        now.difference(_lastBackPressedAt!) < const Duration(seconds: 2)) {
      _lastBackPressedAt = null;
      SystemNavigator.pop();
      return;
    }
    _lastBackPressedAt = now;
    showMcToast(context, 'Press back again to exit');
  }

  Future<void> _startSignIn() async {
    if (!_formKey.currentState!.validate() || _submitting) return;
    setState(() => _submitting = true);
    try {
      final rawPin = _tlsPinController.text.trim();
      final normalizedPin = rawPin.isEmpty ? null : normalizeCertFingerprint(rawPin);
      final profile = await widget.controller.upsertServerProfile(
        id: widget.controller.activeProfile?.id,
        label: _labelController.text,
        serverUrl: _urlController.text,
        originHeader: _originController.text,
        pinnedCertSha256: normalizedPin,
        clearPinnedCert: rawPin.isEmpty,
      );
      if (!mounted) return;

      final probe = await widget.controller.tryDirectConnectWithoutCookie(profile);
      if (probe != NoAuthProbeResult.loginRequired || !mounted) return;

      // The probe may have upgraded an http:// profile to https:// (same-host 301/308).
      final active = widget.controller.activeProfile;
      final loginProfile = active != null && active.id == profile.id ? active : profile;
      final launcher = widget.loginLauncher ?? _defaultWebViewLauncher;
      final verified = await launcher(context, loginProfile);
      if (verified != null && mounted) {
        await widget.controller.completeWebViewLogin(loginProfile, verified);
      }
    } finally {
      if (mounted) setState(() => _submitting = false);
    }
  }

  Future<VerifiedWebViewLogin?> _defaultWebViewLauncher(
    BuildContext context,
    ServerProfile profile,
  ) async {
    final controller = widget.controller;
    // Managed self-hosting instances with a Local Account: open the Web login
    // page (/login) instead of the OIDC redirect (/api/auth/login, 404).
    final probe = MicrocrabApiClient(profile: profile);
    bool localAccountLogin;
    try {
      localAccountLogin = await probe.usesLocalAccountLogin();
    } finally {
      probe.close();
    }
    if (!context.mounted) return null;
    return Navigator.of(context).push<VerifiedWebViewLogin>(
      MaterialPageRoute(
        builder: (_) => WebViewLoginPage(
          profile: profile,
          cookieExtractor: controller.cookieExtractor,
          verifyIdentity: (token) => controller.verifyCookieForProfile(profile, token),
          localAccountLogin: localAccountLogin,
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);

    return PopScope(
      canPop: false,
      onPopInvokedWithResult: (didPop, _) => _handleBack(didPop),
      child: Scaffold(
        appBar: widget.controller.canReturnToWorkspace
            ? AppBar(
                leading: IconButton(
                  key: const Key('server-login-back-button'),
                  tooltip: 'Back',
                  icon: const Icon(Icons.arrow_back),
                  onPressed: widget.controller.cancelServerSwitcher,
                ),
                title: const Text('Servers'),
              )
            : null,
        body: SafeArea(
          child: Center(
            child: SingleChildScrollView(
              padding: const EdgeInsets.symmetric(horizontal: 24, vertical: 32),
              child: ConstrainedBox(
                constraints: const BoxConstraints(maxWidth: 440),
                child: Form(
                  key: _formKey,
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: [
                      Text(
                        'MicroCrab',
                        textAlign: TextAlign.center,
                        style: TextStyle(
                          fontSize: 22,
                          height: 30 / 22,
                          fontWeight: FontWeight.w600,
                          color: t.inkPrimary,
                        ),
                      ),
                      const SizedBox(height: 6),
                      Text(
                        'Connect to microcrab-server',
                        textAlign: TextAlign.center,
                        style: TextStyle(fontSize: 14, color: t.inkSecondary),
                      ),
                      const SizedBox(height: 28),
                      Text(
                        'Server URL',
                        style: TextStyle(
                          fontSize: 13,
                          fontWeight: FontWeight.w500,
                          color: t.inkPrimary,
                        ),
                      ),
                      const SizedBox(height: 6),
                      TextFormField(
                        key: const Key('server-url-field'),
                        controller: _urlController,
                        onChanged: _onServerUrlChanged,
                        keyboardType: TextInputType.url,
                        autocorrect: false,
                        style: TextStyle(
                          fontFamily: 'monospace',
                          fontFamilyFallback: kMonoFontFallback,
                          fontSize: 14,
                          color: t.inkPrimary,
                        ),
                        decoration: const InputDecoration(
                          hintText: 'http://192.168.1.50:4096',
                        ),
                        validator: (v) {
                          final trimmed = v?.trim() ?? '';
                          if (trimmed.isEmpty || trimmed == 'https://' || trimmed == 'http://') {
                            return 'Enter your microcrab-server URL';
                          }
                          final uri = Uri.tryParse(ServerProfile.normalizeServerUrl(trimmed));
                          if (uri == null || uri.host.isEmpty) {
                            return 'Enter a valid URL or host:port';
                          }
                          return null;
                        },
                      ),
                      const SizedBox(height: 6),
                      Text(
                        'LAN IPs default to http:// when no scheme is entered.',
                        style: TextStyle(fontSize: 12, color: t.inkSecondary),
                      ),
                      const SizedBox(height: 16),
                      InkWell(
                        key: const Key('server-advanced-toggle'),
                        onTap: () => setState(() => _showAdvanced = !_showAdvanced),
                        borderRadius: BorderRadius.circular(McRadius.xs),
                        child: Padding(
                          padding: const EdgeInsets.symmetric(vertical: 6),
                          child: Row(
                            children: [
                              Icon(
                                _showAdvanced
                                    ? Icons.keyboard_arrow_down
                                    : Icons.keyboard_arrow_right,
                                size: 18,
                                color: t.inkSecondary,
                              ),
                              const SizedBox(width: 4),
                              Expanded(
                                child: Text(
                                  'Advanced (label, Origin, TLS pin)',
                                  overflow: TextOverflow.ellipsis,
                                  style: TextStyle(fontSize: 13, color: t.inkSecondary),
                                ),
                              ),
                            ],
                          ),
                        ),
                      ),
                      if (_showAdvanced) ...[
                        const SizedBox(height: 10),
                        Text(
                          'Server label',
                          style: TextStyle(
                            fontSize: 13,
                            fontWeight: FontWeight.w500,
                            color: t.inkPrimary,
                          ),
                        ),
                        const SizedBox(height: 6),
                        TextFormField(
                          key: const Key('server-label-field'),
                          controller: _labelController,
                          decoration: const InputDecoration(hintText: 'Office Server'),
                        ),
                        const SizedBox(height: 12),
                        Text(
                          'Origin header',
                          style: TextStyle(
                            fontSize: 13,
                            fontWeight: FontWeight.w500,
                            color: t.inkPrimary,
                          ),
                        ),
                        const SizedBox(height: 6),
                        TextFormField(
                          key: const Key('server-origin-field'),
                          controller: _originController,
                          onChanged: (_) => _originEditedManually = true,
                          keyboardType: TextInputType.url,
                          autocorrect: false,
                          style: TextStyle(
                            fontFamily: 'monospace',
                            fontFamilyFallback: kMonoFontFallback,
                            fontSize: 13,
                            color: t.inkPrimary,
                          ),
                          decoration: const InputDecoration(
                            hintText: 'https://microcrab.example.com',
                          ),
                        ),
                        const SizedBox(height: 12),
                        Text(
                          'Pinned certificate SHA-256 (optional)',
                          style: TextStyle(
                            fontSize: 13,
                            fontWeight: FontWeight.w500,
                            color: t.inkPrimary,
                          ),
                        ),
                        const SizedBox(height: 6),
                        TextFormField(
                          key: const Key('server-tls-pin-field'),
                          controller: _tlsPinController,
                          autocorrect: false,
                          style: TextStyle(
                            fontFamily: 'monospace',
                            fontFamilyFallback: kMonoFontFallback,
                            fontSize: 12,
                            color: t.inkPrimary,
                          ),
                          decoration: InputDecoration(
                            hintText: 'AA:BB:CC:... (64 hex chars)',
                            suffixIcon: IconButton(
                              key: const Key('server-tls-pin-clear'),
                              tooltip: 'Clear pin',
                              icon: const Icon(Icons.clear, size: 18),
                              onPressed: () => setState(() => _tlsPinController.clear()),
                            ),
                          ),
                          validator: (v) {
                            final trimmed = v?.trim() ?? '';
                            if (trimmed.isEmpty) return null;
                            if (normalizeCertFingerprint(trimmed) == null) {
                              return 'Enter a valid 64-hex SHA-256 certificate fingerprint';
                            }
                            return null;
                          },
                        ),
                        const SizedBox(height: 4),
                        Text(
                          'Optional. Required only for self-signed servers; matches this server host:port only.',
                          style: TextStyle(fontSize: 11.5, color: t.inkSecondary),
                        ),
                      ],
                      const SizedBox(height: 20),
                      SizedBox(
                        height: 46,
                        child: FilledButton(
                          key: const Key('sign-in-button'),
                          onPressed: _submitting ? null : _startSignIn,
                          child: _submitting
                              ? SizedBox(
                                  width: 18,
                                  height: 18,
                                  child: CircularProgressIndicator(
                                    strokeWidth: 2,
                                    color: t.onActionFill,
                                  ),
                                )
                              : const Text('Connect'),
                        ),
                      ),
                      if (widget.controller.authErrorMessage != null) ...[
                        const SizedBox(height: 16),
                        _AuthErrorDiagnostic(
                          kind: widget.controller.authErrorKind,
                          message: widget.controller.authErrorMessage!,
                        ),
                      ],
                      if (widget.controller.profiles.isNotEmpty) ...[
                        const SizedBox(height: 28),
                        Text(
                          'Saved servers',
                          style: TextStyle(
                            fontSize: 13,
                            fontWeight: FontWeight.w500,
                            color: t.inkSecondary,
                          ),
                        ),
                        const SizedBox(height: 8),
                        for (var i = 0; i < widget.controller.profiles.length; i++) ...[
                          if (i > 0) Divider(height: 1, color: t.hairline),
                          _SavedServerRow(
                            profile: widget.controller.profiles[i],
                            onTap: () => widget.controller
                                .selectServerProfile(widget.controller.profiles[i]),
                            onDelete: () => widget.controller
                                .removeServerProfile(widget.controller.profiles[i].id),
                          ),
                        ],
                      ],
                    ],
                  ),
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class _SavedServerRow extends StatelessWidget {
  const _SavedServerRow({
    required this.profile,
    required this.onTap,
    required this.onDelete,
  });

  final ServerProfile profile;
  final VoidCallback onTap;
  final VoidCallback onDelete;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    return InkWell(
      onTap: onTap,
      borderRadius: BorderRadius.circular(McRadius.sm),
      child: Padding(
        padding: const EdgeInsets.symmetric(vertical: 10),
        child: Row(
          children: [
            Icon(Icons.dns_outlined, size: 18, color: t.inkSecondary),
            const SizedBox(width: 10),
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(
                    profile.label,
                    style: TextStyle(
                      fontSize: 15,
                      fontWeight: FontWeight.w500,
                      color: t.inkPrimary,
                    ),
                  ),
                  Text(
                    profile.serverUrl,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(
                      fontFamily: 'monospace',
                      fontFamilyFallback: kMonoFontFallback,
                      fontSize: 12,
                      color: t.inkSecondary,
                    ),
                  ),
                ],
              ),
            ),
            IconButton(
              tooltip: 'Remove server',
              icon: Icon(Icons.delete_outline, size: 18, color: t.inkTertiary),
              onPressed: onDelete,
            ),
            Icon(Icons.chevron_right, size: 18, color: t.inkTertiary),
          ],
        ),
      ),
    );
  }
}

class _AuthErrorDiagnostic extends StatelessWidget {
  const _AuthErrorDiagnostic({
    required this.kind,
    required this.message,
  });

  final AuthFailureKind? kind;
  final String message;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    final isOrigin = kind == AuthFailureKind.originNotAllowed;
    final title = switch (kind) {
      AuthFailureKind.originNotAllowed => 'Origin Not Allowed (403)',
      AuthFailureKind.unauthenticated => 'Sign-in Required (401)',
      AuthFailureKind.network => 'Cannot Reach Server',
      _ => 'Connection Failed',
    };
    final color = isOrigin ? t.warning : t.danger;

    return Container(
      key: isOrigin ? const ValueKey('origin-error-banner') : const ValueKey('auth-error-banner'),
      padding: const EdgeInsets.all(12),
      decoration: BoxDecoration(
        color: t.surface,
        borderRadius: BorderRadius.circular(McRadius.sm),
      ),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Padding(
            padding: const EdgeInsets.only(top: 1),
            child: Icon(
              isOrigin ? Icons.shield_outlined : Icons.error_outline,
              size: 18,
              color: color,
            ),
          ),
          const SizedBox(width: 10),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(
                  title,
                  style: TextStyle(
                    fontSize: 13,
                    fontWeight: FontWeight.w600,
                    color: color,
                  ),
                ),
                const SizedBox(height: 4),
                Text(
                  message,
                  style: TextStyle(fontSize: 13, height: 19 / 13, color: t.inkPrimary),
                ),
              ],
            ),
          ),
        ],
      ),
    );
  }
}
