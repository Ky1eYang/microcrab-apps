# microcrab-apps

Application hosts for the [microcrab core runtime](https://github.com/Ky1eYang/microcrab-core).
The Rust workspace contains an authenticated HTTP/WebSocket server, Host protocol/proxy/browser carriers, and the Host daemon executable.

## Layout

- [`crates/surfaces/server`](crates/surfaces/server) (`microcrab-server`):
  authentication, project/session APIs, streaming, persistence assembly, and
  static web asset serving.
- [`crates/hosts/host`](crates/hosts/host) (`microcrab-host`):
  native filesystem/process access over authenticated WebSocket and gRPC carriers.
- [`crates/hosts/protocol`](crates/hosts/protocol) (`microcrab-host-protocol`), [`crates/hosts/proxy`](crates/hosts/proxy) (`microcrab-host-proxy`), [`crates/hosts/browser`](crates/hosts/browser) (`microcrab-host-browser`):
  wire framing, Server-side `HostProxy` adapter, and browser sandbox Host assets.
- [`crates/bootstrap`](crates/bootstrap) (`microcrab-app-bootstrap`): pure Session
  assembly helpers.
- [`dev`](dev): source-only integration and browser acceptance tooling.

`Cargo.toml` pins Core packages to one Core `git`/`rev`, and the committed
lockfile pins their resolved source. Switching to `crates.io` consumption
remains deferred (`v0.6.3`).

## Development

Use a recent stable Rust toolchain supporting edition 2024 and your platform's
native build tools. Windows builds expect `rust-lld.exe` on `PATH` and the Windows
SDK for SQLite.

```sh
git clone git@github.com:Ky1eYang/microcrab-apps.git
cd microcrab-apps
cargo fetch --locked
cargo fmt --all -- --check
cargo test --workspace --all-features --locked --offline -- --test-threads=1
```

Runtime acceptance also requires prepared Agent components and, for browser flows,
the integrated [`microcrab-web`](microcrab-web/README.md) UI.
Prepare Zig Coding and Rust Universal through the superproject build and supply
their paths explicitly. Deploy frontend build output into `public/` or set
`frontend_dir` in the server config.

## Run

Copy the annotated [startup template](config.example.jsonc) to
`.microcrab/config.jsonc`. Set your actual public origin, external OIDC client,
provider model/credentials and prepared Agent paths before starting:

```sh
cargo run --locked --offline -p microcrab-server
cargo run --locked --offline -p microcrab-host -- --help
```

The template uses external OIDC and does not require the `dev` feature. For local
loopback development only, the separate [development example](crates/surfaces/server/config.example.jsonc)
uses the built-in issuer and requires `--features dev`.

All relative paths resolve from the server's startup working directory, not from
the configuration file's directory. `--config PATH` selects an explicit JSONC
file. Legacy `.microcrab/config.json` is considered only when the default JSONC
file is absent. The optional external TOML provider catalog is a distinct advanced
input; it is not the Server startup configuration. Each native Project requires
authenticated Host attachment.

Rust embedders can prepare an opt-in provider image hosting route with an injected uploader; ordinary Server model traffic remains inline.

Bridge token mode has no pairing-token time limit. `--require-token` generates a
code that remains valid until the first successful pairing (across all workspaces
served by that Bridge) or until the process stops. `--token TOKEN` uses an exact,
reusable token for that process. Descriptor preflight and rejected pair attempts
do not consume a generated token. Connection handshake, resume-credential and
controller-lease timeouts still apply.

Native Host attachment requires a Bridge that supports authenticated descriptor
preflight. Keep the Bridge and Server compatible. Each Project pins its Host
identity and capabilities. For a mismatch, connect a compatible Host or use a
different workspace. Selecting the same Host workspace follows duplicate
Project detection. Deleting a Project also deletes its Sessions.

Use `project.host_watch` on the authenticated global `/api/v1/ws` to observe the
selected Project. Send `project_id` and a fresh UUID `subscription_id`; the result
contains that ID, `sequence: 0`, and `summary`. Later `project_host_event` frames
for that ID carry the next sequence and a replacement summary; an omitted summary
ends the observation without closing the socket. A second watch replaces the first;
`project.host_unwatch` removes only the matching subscription. A gap or reconnect
requires a new baseline. The watch does not own a Host route or relay.

`GET /api/v1/projects/{project_id}/host-state` remains an owner-scoped, on-demand
read of the published route for startup/recovery and explicit diagnostics; do not
poll it when the global watcher is available. `carrier_mode` is `server_direct_grpc`, `server_direct_outbound`,
`browser_relay`, `embedded`, or `detached`. For a connected native route,
`descriptor` supplies Host/workspace identity, root, platform, tool capabilities
and supported primitives; otherwise it is `null`. A detached route can retain
its last `connection_generation` for diagnostics. Top-level `ready` includes the
Server admission gate; nested `readiness` is RemoteHost evidence. The response
provides no browser relay release witness or execution grant. Whether a tab owns
the live relay depends on that tab's own exact relay generation.

Automatic saved-address resume can set `only_if_unattached: true` on gRPC connect,
WebSocket outbound start, or browser relay attach without supplying new pairing
or legacy binding authority. If a connected route won the race, the Server returns
`host_route_observation_changed` (HTTP 409 on HTTP routes); read Host state again
instead of retrying or falling back. Explicit Connect retains its existing behavior.
A gRPC connect or WebSocket outbound start that reuses the already-connected
Server-direct route returns `observed_existing: true` with its current generation.
This is an observation, not a new attachment or a relay release witness.

`GET /api/v1/sessions/operations/{operation_id}` looks up the authenticated
owner's `session.create` receipt by UUID. A known receipt returns HTTP 200 with
`status` and `result`. An `accepted` receipt is in progress, a `completed`
receipt contains the original create response in `result`, and a `failed`
receipt contains the failure in `result.error`. An unfinished receipt from a
previous Server instance is observed as `interrupted`. HTTP 404
`operation_not_found` means no matching receipt is visible, including while
validation and discovery run before receipt publication. Use the original
operation ID to observe an uncertain create outcome without submitting it again.

`GET /api/v1/sessions/{session_id}/executions` reads retained execution metadata
without opening a Session. The response includes `items`, `next_cursor`, and a
`witness` with `session_id`, `history_lineage`, `history_epoch`, `rows_revision`,
and `dormant` (the page came from persisted history, not a live runtime). Compare
the witness to the selected Session and history before displaying it. To continue
paging on the same observation, pass `witness.rows_revision` as the opaque
`expected_revision`. A changed selection or retained row returns HTTP 409 with
`execution_history_changed`; discard the old pages and start with cursor zero
without a precondition. Requests without a precondition retain numeric cursor
paging, but do not guarantee consistency between pages.

The Server may include an optional `presentation` hint on selected tool calls
and results, live tool events, native execution rows, and approval requests.
A trusted runtime observation can identify `coding-file`, `message-receipt`, or
`view-image`; retained framework image carriers can also establish `view-image`
for historical calls. Unproven tools have no hint, and an observation without an
execution reservation can label only its own live event. This field is for display
only: it does not change arguments, tool output, retained audit evidence, execution
identity, or permission checks.

### External Speaker A2A (v0.3.0)

In **Project → External Messaging**, explicitly enable **Allow external messaging**
for the bound Project. Projects start off, including upgrades with retained sender
keys; projectless Sessions cannot opt in. Disabled Projects reject all A2A requests
(AgentCard, JSON-RPC, and SSE), and keys cannot be revealed while off. Disabling
keeps keys, admitted inputs, and committed reply bytes. Re-enabling resumes access
only for still-effective credential incarnations; remove or rotate keys for
permanent revocation. A flag change is rejected without writing if an affected Turn
or activation is busy. Configuration acknowledgement is separate from Session
catalog application.

Only an enabled Project's eligible root Session advertises `reply_external_dialogue`.
Sessions with a live `reply_external_speaker` catalog cannot reopen; start a new
Session. A retained continuation whose catalog no longer matches the Project needs
explicit settlement or recovery, not replay under a different catalog.

Each eligible root Session exposes a strict, Session-scoped **A2A v0.3.0**
(JSON-RPC 2.0 + SSE) interface under `/api/v1/a2a/sessions/{session_id}` (no
global agent directory is exposed):

- `GET /api/v1/a2a/sessions/{session_id}/.well-known/agent-card.json` — returns
  the Session's A2A v0.3.0 `AgentCard` (using the configured `public_origin`,
  falling back to `auth.redirect_uri` origin or `auth.allowed_origins[0]`).
- `POST /api/v1/a2a/sessions/{session_id}` — A2A JSON-RPC 2.0 endpoint supporting:
  - `message/send` (`application/json`): validates `role: "user"` and `text/plain`
    `Part` (`kind: "text"`), derives a deterministic UUIDv5 idempotency key from
    `(session_id, credential_incarnation, messageId)` (or uses an explicit UUID
    `Idempotency-Key` header), enqueues the input, and returns a `Task`
    (`Task.id = dialogue_id`, `contextId = session_id`). When
    `configuration.blocking` is `true`, waits up to the server timeout for
    terminal settlement before returning the current `Task`.
  - `message/stream` (`text/event-stream`): idempotently enqueues and streams
    standard A2A JSON-RPC 2.0 SSE responses (`id: <cursor>\ndata: {...}\n\n`,
    default `message` event with no custom `event:` line).
  - `tasks/get` (`application/json`): side-effect-free snapshot read by
    `params.id` (`dialogue_id`), returning the `Task` with explicit
    `reply_external_dialogue` `artifacts` and terminal `status.metadata.microcrab_reason`.
  - `tasks/resubscribe` (`text/event-stream`): side-effect-free SSE stream
    subscription with `Last-Event-ID` cursor replay and UTF-8 byte-level
    `TaskArtifactUpdateEvent` fragmentation (`artifactId: "reply-<index>"`,
    `append`, `lastChunk`).
  - `tasks/cancel` returns JSON-RPC `-32002 TaskNotCancelable`; push notification
    methods return `-32003 PushNotificationNotSupported`.

All A2A routes require a valid speaker Bearer token; owner cookies are never
accepted. Missing Sessions, disabled Projects, ineligible Sessions, or invalid
Bearers all return unified HTTP `404` before JSON-RPC body parsing (anti-enumeration).
`tasks/get` and `tasks/resubscribe` require the exact initiating credential
incarnation; cross-speaker or rotated-key reads return JSON-RPC
`-32001 TaskNotFound`. For browser requests, only exact `auth.allowed_origins`
are accepted and granted route-local CORS without `Access-Control-Allow-Credentials`
or wildcards. Native clients may omit `Origin`.

Optional acceptance tooling uses `npm install` and
`python -m pip install -r dev/requirements.txt`. Its browser fixtures require
separately prepared runtime assets; `npm run test:poll` runs the standalone polling
utility tests.

## Contributing

Open a focused issue or pull request and include relevant verification. Preserve
authenticated owner isolation, permission boundaries and exact operation receipts.
Never commit credentials, private runtime state or generated assets.

## License

[MIT](LICENSE).
