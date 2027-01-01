import 'package:material_ui/material_ui.dart';
import 'package:flutter_inappwebview/flutter_inappwebview.dart';

import 'cookie_extractor.dart';
import 'server_profile.dart';
import 'tls_pin.dart';

/// Embedded WebView login screen for microcrab-server.
///
/// Navigates to `<server>/api/auth/login` and extracts the `HttpOnly`
/// `microcrab_session` cookie from native WebView cookie storage after the
/// OIDC/dev callback redirects back to the server origin.
class WebViewLoginPage extends StatefulWidget {
  const WebViewLoginPage({
    super.key,
    required this.profile,
    required this.cookieExtractor,
    required this.verifyIdentity,
    this.localAccountLogin = false,
  });

  final ServerProfile profile;
  final CookieExtractor cookieExtractor;
  final Future<IdentityInfo> Function(String cookieToken) verifyIdentity;

  /// Managed instances with a Local Account have no /api/auth/login redirect
  /// (404); their sign-in form lives on the Web login page /login.
  final bool localAccountLogin;

  @override
  State<WebViewLoginPage> createState() => _WebViewLoginPageState();
}

class _WebViewLoginPageState extends State<WebViewLoginPage> {
  bool _checking = false;
  bool _completed = false;
  double _progress = 0;
  String? _errorBanner;
  InAppWebViewController? _controller;

  Uri get _loginUri => widget.profile.endpointUri(
        widget.localAccountLogin ? '/login' : '/api/auth/login',
      );

  Future<void> _checkCookieAndFinish(Uri? currentUri) async {
    if (_checking || _completed) return;

    if (currentUri != null &&
        currentUri.host == widget.profile.baseUri.host &&
        currentUri.queryParameters.containsKey('auth_error')) {
      final err = currentUri.queryParameters['auth_error'];
      if (mounted) {
        setState(() {
          _errorBanner = 'Authentication failed: $err';
        });
      }
      return;
    }

    // Only poll when back on the microcrab server host.
    if (currentUri != null && currentUri.host != widget.profile.baseUri.host) {
      return;
    }

    _checking = true;
    try {
      final coordinator = CookiePollingCoordinator(
        cookieExtractor: widget.cookieExtractor,
        verifyIdentity: widget.verifyIdentity,
      );
      final verified = await coordinator.pollAndVerify(widget.profile.baseUri);
      if (verified != null && mounted && !_completed) {
        _completed = true;
        Navigator.of(context).pop(verified);
      }
    } on ApiException catch (e) {
      if (mounted) {
        setState(() {
          _errorBanner = e.isOriginNotAllowed
              ? '403 origin_not_allowed: Server rejected Origin "${widget.profile.normalizedOrigin}". '
                  'Update the Origin setting or add it to auth.allowed_origins on the server.'
              : e.message;
        });
      }
    } finally {
      _checking = false;
    }
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    return Scaffold(
      appBar: AppBar(
        title: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text('Sign in — ${widget.profile.label.isEmpty ? widget.profile.baseUri.host : widget.profile.label}'),
            Text(
              widget.profile.serverUrl,
              style: theme.textTheme.bodySmall,
            ),
          ],
        ),
        actions: [
          IconButton(
            tooltip: 'Reload',
            icon: const Icon(Icons.refresh),
            onPressed: () => _controller?.reload(),
          ),
        ],
        bottom: _progress < 1.0
            ? PreferredSize(
                preferredSize: const Size.fromHeight(2),
                child: LinearProgressIndicator(value: _progress),
              )
            : null,
      ),
      body: Column(
        children: [
          if (_errorBanner != null)
            MaterialBanner(
              content: Text(_errorBanner!),
              backgroundColor: theme.colorScheme.errorContainer,
              actions: [
                TextButton(
                  onPressed: () => setState(() => _errorBanner = null),
                  child: const Text('Dismiss'),
                ),
              ],
            ),
          Expanded(
            child: InAppWebView(
              initialUrlRequest: URLRequest(url: WebUri.uri(_loginUri)),
              initialSettings: InAppWebViewSettings(
                javaScriptEnabled: true,
                thirdPartyCookiesEnabled: true,
                sharedCookiesEnabled: true,
              ),
              onWebViewCreated: (controller) => _controller = controller,
              // Strictly enforce platform CA trust except for the configured
              // server's exact host:port + confirmed SHA-256 leaf cert pin.
              // External IdPs always require platform CA trust. Fails closed
              // when certificate DER bytes are unavailable.
              onReceivedServerTrustAuthRequest: (_, challenge) async {
                final space = challenge.protectionSpace;
                final port = space.port;
                final targetUri = Uri(
                  scheme: space.protocol ?? 'https',
                  host: space.host,
                  port: (port != null && port > 0) ? port : 443,
                );
                final derBytes = space.sslCertificate?.x509Certificate?.encoded;
                if (matchesPinnedCertBytes(derBytes, targetUri, widget.profile)) {
                  return ServerTrustAuthResponse(
                    action: ServerTrustAuthResponseAction.PROCEED,
                  );
                }
                return ServerTrustAuthResponse(
                  action: ServerTrustAuthResponseAction.CANCEL,
                );
              },
              onProgressChanged: (_, progress) {
                if (mounted) {
                  setState(() => _progress = progress / 100.0);
                }
              },
              onLoadStop: (_, url) => _checkCookieAndFinish(url?.uriValue),
              onUpdateVisitedHistory: (_, url, _) => _checkCookieAndFinish(url?.uriValue),
            ),
          ),
        ],
      ),
    );
  }
}
