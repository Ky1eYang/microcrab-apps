# microcrab-apps

Official application surfaces and Host carriers built on
[`microcrab-core`](https://github.com/Ky1eYang/microcrab-core). This repository
provides the authenticated HTTP/WebSocket session server, native workspace Host
daemon and remote carriers, integrated React browser UI, and Flutter mobile client.

## Layout

- [`crates/surfaces/server`](crates/surfaces/server) (`microcrab-server`):
  authenticated project and session APIs, incremental WebSocket streaming, A2A
  external speaker endpoints, durable storage adapters (SQLite, File, PostgreSQL),
  and static web asset serving.
- [`crates/surfaces/flutter-mobile`](crates/surfaces/flutter-mobile) (`microcrab_mobile`):
  Flutter mobile client with isolated Android projectless sandbox execution.
- [`crates/hosts/host`](crates/hosts/host) (`microcrab-host`):
  native workspace filesystem and process daemon over authenticated WebSocket,
  gRPC, and SSH stdio proxy carriers.
- [`crates/hosts/protocol`](crates/hosts/protocol), [`crates/hosts/proxy`](crates/hosts/proxy), [`crates/hosts/browser`](crates/hosts/browser), [`crates/hosts/ssh`](crates/hosts/ssh):
  Host wire framing, Server-side `HostProxy`, browser sandbox Host runtime sources,
  and pure-Rust ProxySSH connector.
- [`crates/bootstrap`](crates/bootstrap) (`microcrab-app-bootstrap`):
  shared Agent discovery and Session assembly helpers.
- [`microcrab-web`](microcrab-web/README.md):
  React/TypeScript browser interface, canonical client-plugin WIT/runtime, and
  browser Host asset packaging.

## Quick Start

1. Copy [`config.example.jsonc`](config.example.jsonc) to `.microcrab/config.jsonc`
   and configure your public origin, OIDC client, model provider credentials,
   storage backend, and prepared `.wasm` Agent paths. (For local loopback runs
   using the built-in development OIDC issuer, start from
   [`crates/surfaces/server/config.example.jsonc`](crates/surfaces/server/config.example.jsonc)
   and build with `--features dev`.) Relative paths in configuration resolve from
   the Server's startup working directory.
2. Start the Server and, for native workspace Projects, the local Host daemon:

```sh
# Terminal 1: Authenticated session server
cargo run -p microcrab-server

# Terminal 2: Scoped local workspace Host daemon (prints pairing token / ready info)
cargo run -p microcrab-host -- --require-token
```

3. Open the configured listener in a browser (with [`microcrab-web`](microcrab-web/README.md)
   built into `public/` or pointed to via `frontend_dir`), sign in, and either
   start a projectless Browser Sandbox conversation or pair a native Host Project.

### Two-file Docker self-hosting (`261230-15`)

A clean directory containing only [`Dockerfile`](Dockerfile) and
[`compose.yaml`](compose.yaml) runs a single non-root `microcrab-server`
container serving HTTP APIs, both WebSockets, the static Web UI, schema-2 split
Browser Sandbox resources, seeded Agent WASM, and client-plugin seeds — with no
local compilation, sidecar web server, native Host daemon, or required external
database.

Before building from official releases, pin the immutable release versions and
exact SHA-256 digests (from each release's `*-SHA256SUMS.txt`) inside
`Dockerfile` or under `build.args` in `compose.yaml`. Unpinned
`UNRELEASED_SET_BEFORE_BUILD` placeholders fail closed during image assembly.
Local workstation binaries and credentials are never baked into image layers.

```sh
docker compose up -d --build
```

- **Default binding & first-access exposure risk:** Compose binds
  `127.0.0.1:4096:4096` by default. On a fresh volume, the **first visitor who
  completes the setup transaction claims the administrator identity** (there is
  no setup code or terminal step). Keep the port on loopback or behind a trusted
  proxy/VPN until setup finishes. If you expose `4096:4096` on a LAN or NAS,
  restrict access before claiming the instance.
- **Identity modes:** Choose either **Local Account** (single initial
  administrator with Argon2id hashing) or **External OIDC** (instance admin
  authority is granted strictly by verified group membership). For plain HTTP
  LAN access with Local Account, `cookie_secure: false` is allowed, though
  placing the container behind an HTTPS reverse proxy with `cookie_secure: true`
  is strongly recommended.
- **Storage & optional provider:** SQLite inside `/data/.microcrab` is the
  default business store. Teams may select an external **PostgreSQL** database
  during setup or later. Shared model providers are optional at startup and can
  be skipped during first-visit setup and configured later in **Instance
  Management → Shared Providers**.
- **External Host pairing:** Native workspace Projects remain external; pair a
  `microcrab-host` daemon against your Server's public origin after setup.
- **Explicit unattended `--config` mode:** To bypass first-visit setup and run
  declaratively, mount your `config.jsonc` read-only (readable by container UID
  `10001`) at `/run/microcrab/config.jsonc:ro` and override `command:` in
  `compose.yaml` to
  `["--work-dir", "/opt/microcrab", "--config", "/run/microcrab/config.jsonc"]`.
  Set `"listen": "0.0.0.0:4096"` (the default `127.0.0.1:4096` is unreachable
  from outside the container) and `"data_dir": "/data/.microcrab"`. `--config`
  and `--managed` are mutually exclusive: a missing or malformed config fails
  closed, and `require_declarative_root` rejects a `/data/.microcrab` volume
  previously initialized by `--managed`.
- **Offline image transfer:** Export on a connected host with
  `docker save microcrab-server:local -o microcrab-server.tar` and import on an
  air-gapped host with `docker load -i microcrab-server.tar`.
- **Coordinated backups & outage behavior:** Back up the entire `/data/.microcrab`
  volume consistently (`instance.sqlite`, local keyring files, managed Agent
  blobs, and default business SQLite/File data) together with a coordinated dump
  of any external PostgreSQL database. Never treat an unreachable business store
  or missing volume as a fresh installation; preserve the existing volume and
  diagnose/repair in **Instance Management**.
- **Browser-side Vault seed warning (`CallerComposite`):** Local Vault seeds
  are stored in browser IndexedDB (`microcrab.vault-local.v1`) scoped to
  `(normalizedApiBase, owner)`. Changing the Server's public origin, scheme, or
  port causes `caller_key_mismatch` for prior sessions. **Server backups do not
  include browser-side IndexedDB Vault seeds.**

### Managed instance preparation

For an isolated managed root outside Docker, a Server built with
`storage-sqlite` supports
`microcrab-server --prepare-instance --work-dir ./new-instance` and
`microcrab-server --managed [--listen <ADDR>] [--data-dir <DIR>] [--frontend-dir <DIR>] [--agent <PATH>]`.
`--prepare-instance` creates a private `.microcrab/instance.sqlite` draft or
checks an existing one, prints the local phase and exits without opening a
listener or business database.

Keep managed roots separate from explicit `--config` quick starts. Never
combine `--prepare-instance` or `--managed` with `--config`. On a recovery
diagnostic preserve the entire volume and restore a consistent backup before
retrying. Deleting `instance.sqlite` loses the installation identity.

### External Speaker replies

To accept external A2A messages on a Project-bound root Session:

1. Enable **Allow external messaging** in **Project → External Messaging** and
   provision a speaker key.
2. Copy the Session's Agent Card discovery URL
   (`GET /api/v1/a2a/sessions/{session_id}/.well-known/agent-card.json`) and
   JSON-RPC endpoint (`POST /api/v1/a2a/sessions/{session_id}`).
3. Authenticate requests with `Authorization: Bearer <speaker-key>` and submit
   A2A `message/send` or `message/stream` JSON-RPC calls, then inspect or stream
   committed `reply_external_dialogue` artifacts via `tasks/get` or
   `tasks/resubscribe`.

## Development and Documentation

Workspace integration builds, offline verification gates, acceptance harnesses,
and full HTTP/WebSocket/Host/storage specifications are maintained in the
MicroCrab superproject root (`README.md` and `docs/`).

## License

[MIT](LICENSE).
