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
