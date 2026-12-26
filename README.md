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
