# Microcrab Mobile (Flutter — Android & iOS)

Cross-platform Phase 1 MVP mobile client for **microcrab-server v0.6.19** with **zero server changes**.

## Key Capabilities

- **WebView Cookie Authentication (`HttpOnly`)**: Signs in via `<server>/api/auth/login` in `flutter_inappwebview`, extracts the `HttpOnly` `microcrab_session` cookie from native WebView storage (Android `CookieManager` / iOS `WKHTTPCookieStore` with short polling), and verifies identity via `GET /api/v1/identity`.
- **Configurable `Origin` Header**: Sends a single explicit `Origin` header on every REST request and WebSocket handshake (defaulting to the normalized server URL origin) and distinguishes `403 origin_not_allowed` from `401` session expiry.
- **Server-Owned Chat Only**: Creates server-owned Chat Only sessions by sending `conversation.binding` (`host_flavor: "chat_only"`) on `/api/v1/ws` followed by `POST /api/v1/sessions` (`project_id: null`, `conversation_id`).
- **Session WebSocket v2 (`?protocol=2`)**: Bidirectional `wire.part` (v2) fragmentation/reassembly, `history_lineage` resume, `blocks.page` / `blocks.upsert` rendering, `turn.submit` / `session.interrupt`, `permission.reply`, `round_limit.reply`, and `client_tools.bind` / `client_tools.result` / `client_tools.secret`.
- **Responsive Enterprise Trust UI**: System light/dark themes, compact phone navigation, wide tablet master-detail split pane, foldable hinge avoidance, session search, local pinning, and per-session draft persistence.

## Server Configuration Note (`Origin`)

`microcrab-server` validates the `Origin` header strictly against `auth.allowed_origins` (exact string match; the server's own origin is not automatically added unless listed). Make sure the **Origin Header** configured in the mobile app matches an entry in your server's `auth.allowed_origins`.

## Development & Testing

```bash
flutter pub get
flutter analyze
flutter test
```

## Building Release Binaries

- **Android APK / AAB** (requires Android SDK & Java):
  ```bash
  flutter build apk --release
  ```
- **iOS IPA** (requires macOS with Xcode & CocoaPods):
  ```bash
  flutter build ipa --release
  ```
