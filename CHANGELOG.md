# Changelog

Rolling release notes for the four independently versioned release units in `microcrab-apps`:
`server` (`microcrab-server`), `host` (`microcrab-host`), `mobile` (`microcrab_mobile`), and `web` (`microcrab-web`).

Each unit keeps at most the **5 most recent releases** in this file. Older entries are rolled into
[docs/changelog/archive.md](docs/changelog/archive.md) locally with:

```sh
python3 .github/scripts/changelog.py roll
```

Draft upcoming notes under `## Unreleased` using `### server`, `### host`, `### mobile`, or `### web`.
When a unit manifest version is bumped on `main`, `.github/workflows/release.yml` extracts its
matching `## <unit> v<ver>` section (falling back to path-scoped Git commits if absent).

## Unreleased

## web v0.7.4 (2026-12-28)

- Removed root `html { scrollbar-gutter: stable }` clipping against `100dvw` app shells (`.shell`, `.sb-dashboard-root` switched to `width: 100%`) so translucent panel scrollbars stay unclipped and visible while scrolling across viewport, fractional-DPI, and zoom scales (`261227-6`).

## web v0.7.3 (2026-12-27)

- Redesigned the composer Context Window Token Usage popover (`context-usage.ts`, `ContextUsagePanel.tsx`) to estimate per-category context token breakdown from byte shares via largest-remainder allocation, display occupancy water-level badges and remaining window capacity, and summarize session totals (`261227-5`).
- Added cross-host `rustc 1.100.1` reviewed `shell.wasm` pins (Windows and Linux) and `rust-src` sysroot path remapping in `prepare.mjs` and `microcrab-xtask` (`microcrab-host-browser 0.6.22`, `microcrab-xtask 0.6.21`, `261227-4`).

## server v0.7.3 (2026-12-26)

- Updated pinned `microcrab-core` (`microcrab-generate-transport 0.7.2`, `microcrab-session 0.7.3`) for OpenAI Responses gateway SSE compatibility (reminted terminal item IDs and mislabeled `response.*` event headers) and superseding prepared retries when switching models after a failed turn.

## mobile v0.6.26 (2026-12-26)

- Added bounded 50-entry session diagnostics, unknown/malformed event handling, top-level WS `error` code/message reporting, and Trace `Session diagnostics` plus zero-turn `audit_unavailable` empty state.
- Ordered `android_sandbox` `PUT /runtime` after `client_tools.bind`, deduplicated concurrent/re-entry runtime opens, preserved Web `browser_sandbox` and foreign-device sandboxes read-only, and added offline project host notices.
- Added nested slash catalog parsing, ephemeral/rejected-only `session.slash` feedback (no `result.content` fallback), diagnostic-only advisory `control_model` failures, reconnect diagnostic retention, and `hostDetached` clearing on sandbox recovery.

## web v0.7.2 (2026-12-26)

- Rendered `RequestAudit` metadata and actual `ended_at_ms` durations for Trace `model-request` entries and preserved intra-word underscores in `plainSummary`.
- Added durable-block and `ownSubmissionRan` guards preventing false `History changed` banners on first turns and model-switch `history.reset`, suppressed idle reasonless `cancelled` plugin variant badges, and deduplicated concurrent `openHostSession` (`PUT /runtime`) calls.
- Added `BroadcastChannel` + Web Locks `{ steal: true }` OPFS Browser Sandbox takeover coordination (`microcrab-host-browser 0.6.21`, retaining pinned `shell.wasm` `445d1577...`).

## server v0.7.2 (2026-12-26)

- Integrated A2A `0.3.0` external speaker endpoints, `HostFlavor::AndroidSandbox` session binding, and 30-table relational storage IR (`storage-file`, `storage-sqlite`, `storage-postgres`).
- Updated pinned `microcrab-core` (`8180976`) for Sans-FS two-tier runtime alignment and refreshed lockfile dependencies.

## mobile v0.6.25 (2026-12-25)

- Added isolated Android L2 sandbox host (`android_l2_host`, `IsolatedL2Service`) over `android_sandbox` flavor with profile/owner-scoped identity storage.
- Added per-Server SHA-256 TLS certificate pinning, cookieless HTTP-to-HTTPS upgrade probes, session WebSocket v2 (`?protocol=2`), and consistent trace pagination.

## web v0.7.1 (2026-12-25)

- Added read-only view and status banner for remote `android_sandbox` mobile sessions alongside projectless Browser Sandbox and native Host Project workflows.
- Updated frontend lockfile and architecture checks for `microcrab-apps` mainline integration.

## host v0.6.20 (2026-12-25)

- Aligned standalone `microcrab-host` daemon (`ws` + `grpc` dual carriers) with `microcrab-apps` mainline integration and refreshed pinned `microcrab-core` dependencies.
