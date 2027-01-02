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

## web v0.7.35 (2027-01-02)

- Generalized domain-specific and default-impersonating input placeholders across `microcrab-web` (`zh-CN`/`en`), removed redundant component-level `::placeholder` overrides, and added a WCAG AA-compliant `--text-placeholder` design token (`--microcrab-text-placeholder` in sandboxed plugin webviews with an explicit `@media (forced-colors: active)` `GrayText` override) for clearer visual separation from typed values (`270102-2`).

## server v0.9.20 (2027-01-01)

- Verified stored shared provider header values after edits and simplified catalog assertions in existing instance tests (261230-29).

- Compressed self-hosting instance test suites (`261230-28`, test-only changes, zero production changes): replaced `Notify`/`AtomicBool` `MockGate` with a single-use buffered `oneshot` arrival/release pair in `instance::test_support`, simplified `ops_tests.rs` turn/fork/reopen helpers, deduplicated invalid-upload and default-switch setup in `agent_tests.rs`, and compressed `provider_tests.rs` while adding a fixture-local post-demotion SQLite trigger rollback proof and explicit personal `model_selection` preservation checks.

- Consolidated self-hosting test suites (`261230-27`, test-only changes, zero production changes): shared `setup_ready_local_sqlite` and gated mock provider helpers in `instance::test_support`, moved the 16-entry `RUNTIME_ENTRIES` allowlist into `tests/binary/managed.rs` via `prepare_instance_paths`, upgraded the retained-limits test to hold a genuine in-flight turn across ceiling lowering, added `POST /api/v1/sessions/{id}/fork` verification on the reopened historical `seed_sha` Session in the ignored `shared_agent` test, deleted `legacy_reference_overview_usage` in favor of fixed literal window assertions, and merged overlapping declarations across `storage::binding`, `auth::local`, `config::tests`, and `tests/binary/managed.rs` (`68 → 56` declarations).
- Dispatched `/api/auth/*`, `/api`, `/api/*`, `/v1`, `/v1/*`, and static frontend assets from `managed_router`'s `.fallback_service` so `axum` 0.8 preserves clean inner `MatchedPath` and `UrlParams` for REST and `Path<T>` endpoints while retaining exact setup/instance route precedence; expanded `instance::store::RUNTIME_ENTRIES` with the nine owned `Application`/`Manager`/SSH top-level entries (`projects.json`, `sessions`, `deleted-sessions`, `attachment-staging`, `host-connections.json`, `host-bins`, `model-metadata.json`, `conversation-flavors`, `ssh`) so managed restarts recover cleanly without weakening uninitialized, unknown-entry, or declarative-config rejections (`261230-26`).
- Consolidated shared HTTP/cookie/fixture/loopback-provider helpers into `instance::test_support`, removed test-only forwarders `manager::assembly::check_retained_limits_for_test` and `Config::default_provider_id`, removed one-off `overview_timing` output while adding independent literal counter assertions in `manager/dashboard/report.rs`, extended the ignored `shared_agent` test to cold-reopen a real historical Session pinned to `seed_sha` alongside a fresh `v2_sha` Session, and added a real-Session retained-limits journey across in-memory work, `session.fork`, and cold reopen (`261230-25`).
- Extracted shared `UsageAggregate` and `base_coverage` in `manager/dashboard/report.rs` so `Manager::instance_dashboard_overview` accumulates `total` and `series` directly in one pass without empty metadata catalogs, pricing lookups, discarded protocol/model maps, or `strip_pricing`, leaving personal dashboard outputs unchanged; added comparator, SQLite `EXPLAIN QUERY PLAN`, live-outage, and retained-limit regression tests (`261230-21`).
- Split `InstanceStore` into coherent sibling modules (`schema`, `ops`, `auth`, `catalog`, `setup`), introduced `ActingAdmin` and shared `require_acting_admin`/`finish_live_refresh` route helpers across instance catalog routes, removed duplicate `validate_media_capability()` checks after `validate_transport_route()`, removed the unproduced `Option` branch in `decode_shared_provider`, collapsed duplicate stale-revision match arms in `upsert_shared_agent`, updated the obsolete `instance.rs` doc comment, and switched `manager/model.rs::default_selection` to single-snapshot `Config::default_provider_and_model()` (`261230-20`).
- Migrated installation binding, local account, and OIDC policy tests off six crate-private test-only helpers onto production setup transactions (`begin_setup_apply`, `complete_setup_apply`, `claim_setup_local`, `claim_setup_oidc`), deleted the six unused helpers (`prepare_storage_binding`, `mark_storage_binding_bound`, `activate_storage_binding`, `lookup_storage_binding`, `create_initial_local_account`, `claim_initial_oidc_policy`) plus unused `BindingStatus::parse`, and isolated the asset-dependent `shared_agent` Component test behind an explicit `#[ignore]` fixture gate requiring `MICROCRAB_TEST_UNIVERSAL_COMPONENT` without silent early-return passes (`261230-19`).
- Superseded the former active default row and persisted a next revision with `is_default = 0` inside the same `IMMEDIATE` transaction whenever switching defaults in `shared_providers` or `shared_agents`, protecting newer defaults from stale-revision overwrites while retaining the former default's config/blob/source metadata; also fixed stale `Option<Provider>` access in `manager/host_tests/direct.rs` test under `--all-features` (`261230-18`).
- Fixed retired-session background cleanup failures (`"Deleted session cleanup failed"` toast and stuck `retired` SQLite rows after deleting active sessions with 1..15 model calls or unsettled client-tool calls): preserved typed `Error::Closed` in `microcrab-core` (`microcrab-creator 0.7.14`: `UsageLedger`, `UsageAuditor` with real-error priority over `SESSION_RETIRED_AUDIT_SENTINEL`, and `DisplayRecorder` without firing `failed` callbacks on retirement) and mapped `StoreError::SessionRetired` to `Error::Closed` in `client_tools` with `discard_snapshot` tolerance in `cleanup.rs` while still settling in-memory producers and waiters (`261230-16`).
- Added Unix `SIGTERM` graceful shutdown handling alongside `SIGINT` in both managed and declarative servers, stopped creating `<work_dir>/.microcrab` or mutating existing `data_dir`/`frontend_dir` when starting with explicit `--config` and `--work-dir`, mounted `/api/v1/health` in managed mode across `draft`/`degraded`/`ready` phases, and added two-file self-hosting Docker delivery (`Dockerfile`, `compose.yaml`, operator `README.md`) (`261230-15`).
- Added non-identifying cross-owner aggregate queries (`read_all_dashboard_events`, `count_sessions_aggregate`) across Memory, File, SQLite, and PostgreSQL, `instance.sqlite` Schema v8 (`instance_limits`) with live `active_limit_ceilings()`, `/api/v1/instance/{overview,limits}`, and paginated `/api/v1/instance/receipts` with `has_more`/`next_before_seq` (no user directory, per-user breakdowns, named sessions, or log export) (`261230-13`).
- Added optional shared provider startup (`261230-5`), decoupled first-visit `/api/v1/setup/*` activation with AES-256-GCM instance keyring (`instance.sqlite` v5, `261230-6`), business-storage outage-tolerant `Degraded` management and same-target repair (`261230-8`), Instance Console settings/OIDC replacement with atomic `instance_change_receipts` (v6, `261230-9`), live shared provider administration (`261230-10`), and shared Agent WASM upload/probing/lifecycle (v7, `261230-11`).

- Added OIDC group-based instance authority (`instance.sqlite` `user_version = 4` with `oidc_group_policy`, `oidc_login_grants`, `oidc_policy_test_evidence`, and stepwise locked `1 → 2 → 3 → 4` migration), top-level case-sensitive group claim evaluation rejecting missing/malformed/non-string/truncated/overage claims, draft-only policy test evidence callbacks, atomic revision-checked policy replacement invalidating stale admin grants and in-flight callbacks, same-identity loss-of-membership downgrade preserving ordinary access, and `effective_role` reporting on `GET /api/auth/session` (`261230-4`).
- Added initial local administrator creation (`instance.sqlite` `user_version = 3` with `local_account`, `local_browser_grants`, and atomic `draft → configuring` claim), salted Argon2id password hashing (OWASP cost parameters, bounded verification concurrency, dummy-hash timing equalization), `POST /api/auth/local/login` and `POST /api/auth/local/password` with same-origin CSRF checks and bounded throttling, persistent local grant revocation on logout/password change, and `cookie_secure: false` support for plain HTTP LAN origins (`261230-3`).
- Upgraded business storage formats cleanly under Option A (no legacy business-store shims): SQLite/PostgreSQL `store_meta` format `3 → 4` with optional 16-byte `installation_id`/`binding_id`/`binding_operation_id` receipt columns and all-NULL-or-all-16-byte `CHECK`, File `meta.json` format `2 → 3` with optional `binding`, and `instance.sqlite` `user_version` `1 → 2` with `storage_binding` and locked transactional migration (`261230-2`).
- Removed exact 30-table set equality and verbatim DDL/`verify_catalog` checks in `storage/sqlite.rs` and `storage/postgres.rs` and verbatim `sqlite_master` SQL text checks in `instance/store.rs` (keeping 3 trigger-name existence checks on `instance.sqlite`), added zero-write `storage::binding` probing/atomic binding/observation (SQLite/File/PostgreSQL `pg_namespace`+`pg_class`+privilege inspection and `pg_advisory_xact_lock`), managed `--data-dir`/`--frontend-dir` flags, runtime allowlist expansion, and rollback-journal recovery (`261230-2`).
- Added optional, non-listening `--prepare-instance` for a separate local instance store. Managed preparation checks the exclusive deployment lock, schema, namespace and startup evidence without opening business storage (`261230-1`).

## web v0.7.34 (2027-01-01)

- Added the Web plugin tool tree (`270101-1..4`): additive `microcrab:client-plugin` WIT `0.4.1` (`tool-tree` interface, `local-tool-tree`/`network-tool-tree`/`dual-network-tool-tree` worlds, retained unmodified `0.4.0` linkage), path-based `plugin` tool dispatch (`list`/`describe`/`call`) with executor-local same-epoch rebind state machine and strict ordering, and `plugins` SessionState change publication with safe catalog cutover.
- Verified console data and Google provider options during managed setup, consolidated repeated browser checks and covered superseded settings reads. Removed duplicate Provider invalidation on unmount (261230-29).

- Preserved active user navigation during startup in `state/store.ts` (`261230-28`): removed the late replay of a captured `route.dashboard`, synchronized `initialDashboard` in `connect()` whenever route fields differ, and read `sessionId` live from `location` inside `bootstrap`; removed the unused `null` parameter and forwarding `resetForm` wrapper in `InstanceProvidersView.tsx`.
- Strengthened and reduced self-hosting browser suites (`261230-28`): fixed lazy `RemoteConnectDialog` `.count()` race in `tests/host-fixture.ts` (restoring the 3 `auth.spec.ts` expiry/return tests), eliminated `waitForTimeout` sleeps across `F3`–`F5` while restoring `F4`'s pre-release `401` notification assertion, shared `applyReviewAndVerifyReady` across `L1`/`L2`, added `L1` bootstrap nav/reconnect/focus/scroll/socket-frame/semantic-history checks, and replaced `L2` request counting with `waitForResponse` correlation, fresh catalog readbacks, redacted canary checks, and rendered receipt verification.

- Fixed three self-hosting console defects (`261230-27`): invalidated in-flight provider `GET` requests on `403`/`401` authority loss (`InstanceProvidersView`), separated catalog `has_default` from explicit user `is_defaultChoice` so refreshes and read-before-edit races never promote a non-default row, and cleared `InstanceSettingsView` immediately on `403`/`401` before a held peer settles while continuing to observe the peer for a `401`.
- Replaced overlapping browser doubles (`instance-providers.spec.ts` retired; `setup-resume.spec.ts`, `instance-console-guards.spec.ts`, and `auth.spec.ts` return-record cases consolidated `21 → 9` declarations) with two real Server-served `--managed` journeys (`L1`/`L2` via `playwright.managed.config.ts`) plus controlled `F1`–`F5` and `A1`–`A2` suites (`261230-27`).
- Unified `hasAuthReturn` and `takeAuthReturn` over one internal validator in `client/auth.ts`, accepted exact nested dashboard routes and supported aliases via `dashboard-route.ts` while rejecting unknown children, and replaced the six `onUnauthorizedRef`+`useEffect` pairs across instance console views with a render-scoped `useCallback` bound to `owner` and `apiBase` in `DashboardPage` (`261230-24`).
- Preserved HTTP `401` session re-verification in `InstanceSettingsView.load` when the companion settings/status read rejects or remains pending by observing fulfilled responses via `Promise.allSettled` with a per-request single-fire guard (`261230-23`).
- Defaulted existing keyless provider edits to `api_key_mode: "unchanged"` in `InstanceProvidersView` so unrelated edits do not submit empty `replace` requests, and cleared all visible editor fields through a stable `clearEditorFields(false)` helper on `403`/`401` and unmount without destabilizing `clearPrivilegedState` (`261230-22`).
- Hoisted the repeated administrator fallback guard across all six instance console tabs in `DashboardPage`, reused `apiUrl`/`parseJsonSafe` from `client/setup.ts` in `client/instance.ts`, and added owner-scoped `confirmInstanceUnauthorized` re-verification on current-sequence `401` responses while keeping `403` clearing privileged state without logging out or touching IndexedDB vault seeds (`261230-20`).
- Preserved `max_request_bytes` and `google_function_response_media` across unrelated edits in `InstanceProvidersView`, clearing `google_function_response_media` to `false` on explicit protocol switches away from `google` (`261230-18`).
- Resumed existing managed setup for authenticated instance administrators (`effective_role.role === "admin"`) arriving at `/` before opening business WebSockets, gated the `/login` setup status re-probe to authenticated admins lacking draft details, respected explicit `?signed_out=1` logout holds, surfaced failure details attached to `binding` apply operations, guarded `handleCheckOperation` against stale responses, checked live `ready` status before clearing pending apply operations or redirecting after `completed`, and cleared stale storage/provider success banners on unsaved field edits (`261230-17`).
- Added admin-only Instance Overview (`#/dashboard/instance/overview`), Global Limits (`#/dashboard/instance/limits`), and paginated Change History (`#/dashboard/instance/history`) views with unavailable-vs-zero semantics (`261230-13`).
- Removed bundled client-plugin `supersedes` predecessor chains and automatic startup upgrades from `microcrab-web` (`0.7.20`) and `microcrab-xtask` (`0.6.22`); `current.json` (version 1) now carries only `id`, `file`, `sha256`, and `default_enabled`, rejects `supersedes`, and seeds fresh browsers once without overwriting installed or tombstoned plugins (`261230-12`).
- Added first-visit managed setup wizard (`src/setup.tsx`) and Local Account login UI (`src/login.tsx`), plus admin-only Instance Management console views for settings/storage/OIDC (`#/dashboard/instance/settings`), shared providers (`#/dashboard/instance/providers`), and shared Agent WASM components (`#/dashboard/instance/agents`) (`261230-7`, `261230-9`, `261230-10`, `261230-11`).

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

## host v0.6.20 (2026-12-25)

- Aligned standalone `microcrab-host` daemon (`ws` + `grpc` dual carriers) with `microcrab-apps` mainline integration and refreshed pinned `microcrab-core` dependencies.
