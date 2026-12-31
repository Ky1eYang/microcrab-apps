# Microcrab Mobile (Flutter — Android & iOS)

Cross-platform mobile client (Android & iOS) for **microcrab-server 0.7.1**.

## Key Capabilities

- **WebView Cookie Authentication (`HttpOnly`)**: Signs in via `<server>/api/auth/login` in `flutter_inappwebview`, extracts the `HttpOnly` `microcrab_session` cookie from native WebView storage (Android `CookieManager` / iOS `WKHTTPCookieStore` with short polling), and verifies identity via `GET /api/v1/identity`.
- **Per-Server SHA-256 TLS Certificate Pinning**: Enforces strict platform CA trust across HTTP, WebSocket, and WebView requests by default (including external OIDC/IdP pages). An optional SHA-256 leaf DER certificate fingerprint may be configured per Server profile and matches only that Server's normalized `host:port`. Cleartext HTTP→HTTPS `301`/`308` upgrade probes send no `Cookie` header until HTTPS identity succeeds and reject cross-host upgrades, downgrades, and redirect loops.
- **Configurable `Origin` Header**: Sends a single explicit `Origin` header on every REST request and WebSocket handshake (defaulting to the normalized server URL origin) and distinguishes `403 origin_not_allowed` from `401` session expiry.
- **Isolated Android Sandbox (`android_sandbox`)**: On Android, creates projectless conversations using `host_flavor: "android_sandbox"` over `/api/v1/ws` (`conversation.binding` / `conversation.attach`) backed by the native Kotlin `AndroidHostChannelHandler` (`com.microcrab/android_host`) and the unprivileged `IsolatedL2Service` (`android:isolatedProcess="true"`). Workspace identity is strictly scoped by `(profileId, ownerId)`. On iOS, projectless `android_sandbox` creation is disabled while Project sessions and read-only viewing of existing sandbox sessions remain available.
- **Session WebSocket v2 (`?protocol=2`)**: Bidirectional `wire.part` (v2) fragmentation/reassembly, `history_lineage` resume, `blocks.page` / `blocks.upsert` rendering, `turn.submit` / `session.slash` (respecting `allow_while_busy`) / `session.interrupt`, retained `operation_id` on uncertain retries, `permission.reply`, `round_limit.reply`, `client_tools.bind` / `client_tools.result` / `client_tools.secret`, and `client_tools.decision` / `client_tools.secret_operation` recovery helpers.
- **Consistent Trace Pagination**: Display observation queries freeze the first page's `high_water` and `history_lineage` and advance `after` through empty filtered pages until completion. Execution history queries paginate with `expected_revision` and restart cleanly on `execution_history_changed`. Stale responses after session or lineage changes are discarded.
- **Responsive Enterprise Trust UI**: System light/dark themes, compact phone navigation, wide tablet master-detail split pane, foldable hinge avoidance, session search, local pinning, and per-session draft persistence.

## Server Configuration Note (`Origin`)

`microcrab-server` validates the `Origin` header strictly against `auth.allowed_origins` (exact string match; the server's own origin is not automatically added unless listed). Make sure the **Origin Header** configured in the mobile app matches an entry in your server's `auth.allowed_origins`.

## Android Network Security

The main manifest references `android/app/src/main/res/xml/network_security_config.xml`, which applies to release builds (minimum SDK 29). Cleartext HTTP is explicitly permitted because users can connect to arbitrary LAN or development servers, and Android network security domain rules cannot restrict cleartext traffic to private IP ranges. Use HTTPS for any server outside a trusted local network.

HTTPS traffic on the Android platform, including the login WebView, trusts only system CAs, not user-installed CAs. The Dart HTTP and WebSocket clients retain strict certificate validation and optional SHA-256 certificate pinning.

## Development & Testing

```bash
flutter pub get --enforce-lockfile
flutter analyze
flutter test
```

Requires Flutter `>= 3.47.0` / Dart `>= 3.14.3` (matching `pubspec.yaml`).

## Building Release Binaries

- **Android APK / AAB** (requires Android SDK & Java):
  ```bash
  flutter build apk --release
  ```
- **iOS IPA** (requires macOS with Xcode & CocoaPods):
  ```bash
  flutter build ipa --release
  ```
