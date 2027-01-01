# Browser plugin tools and MCP bridge

The frontend owns client plugin tools and their generic Store adapter. This
contract adds no Core Session schema field.

## Discovery and execution

`CLIENT_TOOL_DEFINITIONS` retains first-party questions and todos and adds one
`plugin` meta-tool. The frontend injects a compact `plugins` external variable as a
visible, persisted, client-owned value into every frozen input operation through
`ClientPlugins.preprocess`. It contains at most 32 enabled, ready tool providers:
ID, bounded name/description, version, and a 16-lowercase-hex artifact reference.
The reference is bound to the exact component SHA-256 in a host-only persisted
owner/server/plugin-scoped ledger. It contains no
server endpoints or credentials. Plugin preprocessing cannot overwrite this value.
Unknown admissions reuse the same cached input bytes; bypass and no-registry paths
share the 128-operation bound and cache. Core permits visible/persisted,
invisible/persisted, and invisible/ephemeral custom variables; visible/ephemeral
input is rejected during real inbox admission. The compact non-sensitive summary
therefore persists as the last submitted observation and is refreshed (including
to an empty inventory) on each new input operation. Frozen admitted input/history
retains its original summary. The summary never grants plugin/tool/network
authority: dispatch still checks live owner, enablement, artifact and target pins.

New catalogs use one flat closed object schema for `plugin`: `plugin`, `artifact`,
`action`, `server`, `tool`, `pin`, `arguments`, `config_pin`, `schema_pin`, `cursor`, `limit`.
Only the first three fields are globally required; runtime action validators keep the
same conditional requirements, mutual exclusions, exact pins and bounds. Flattening
removes conditional `oneOf`/Boolean-false branches from the advertised schema; it is
a compatibility mitigation, not proof of the cause of all-null arguments. Browser
semantic checks still reject invalid action combinations before effects, potentially
after normal permission admission. Only the exact current bound schema receives short artifact references.
Frozen legacy and unrecognized schemas receive full SHA-256 references on new inputs.
New definitions never rewrite a frozen Context epoch.

A plugin's release `version` is descriptive, code-side update metadata. It does not
identify executable bytes, authorize effects, select automatic updates, or impose a
framework release-version gate. Runtime artifact identity is the full SHA-256 of
the installed WASM Component; changing bytes changes that identity even when the
plugin ID and release version stay the same. Plugin IDs retain their namespace and
target-selection role. Supported WIT ABI and storage/schema versions are separate
compatibility contracts and remain validated independently.

The host-only IndexedDB settings ledger retains at most 8192 immutable
`plugin-ID:short-reference -> full-SHA256 | ambiguous` bindings. Registration is an
atomic transaction across tabs, before a provider can advertise its reference.
Ordinary remove/reset/replacement never clears or reassigns a binding. Known
collisions persist as ambiguity tombstones and exclude that provider from short
model inventory, with a concrete diagnostic; explicit full64 compatibility dispatch
remains possible. Storage corruption, quota exhaustion and unavailable storage fail
closed without eviction. Short dispatch rereads the binding and fences awaited reads
against instance, Session and history changes before any guest effect.

The browser ledger stores canonical resolution separately from immutable admitted
model arguments. Server call arguments/history retain their original reference text;
they are not silently rewritten or re-admitted. New/draft and known current-catalog
Sessions advertise short artifacts. A selected Session whose actual frozen plugin
schema is legacy64-only or unknown conservatively receives full artifact inventory
on new input operations, resolved from the same installed exact provider. This
compatibility projection does not change tool definitions or already prepared input;
release numbers never select it. Whole browser site-data deletion is
an explicit authority/data loss boundary, not a reference migration mechanism.

`list` without a server aggregates enabled, authorized servers' tool summaries in
bounded pages. `limit` caps total summaries per page (default20, maximum32), not each
server's contribution. Discovery failures are explicit per-server errors while
successful peers remain available. `describe(server)` is graceful paged server tool
discovery; `describe(server, tool)` returns its exact schema and 16-hex informational
config/schema pins plus `call_pin`.

Use `call(pin, arguments)` with required plugin ID and short artifact reference;
redundant server/tool/config/schema fields with pin are rejected. Legacy pinless
exact server/tool/config/schema calls and full64 artifacts remain accepted for
retained inputs and generic providers. Short config/schema legacy values require a
unique exact retained observation; full internal identities are checked before any
effect. A short reference never guesses another target. Generic providers can use
a stable `default` service ID. A plugin with views alone is not a tool provider and
stays compatible. Delegated sessions cannot borrow the selected main Session's
registry or grants; absent their own registry, plugin calls fail.

The existing controller remains the sole execution-lease owner. Its external
adapter receives immutable invocation metadata and AbortSignal. It preserves
cancellation, deadline, no replay, durable reconciliation, and the 64-KiB result
budget. The registry also remembers bounded invocation IDs and rejects duplicates.
A nonpositive `deadline_ms` means no external invocation deadline: dispatch and
asynchronous context checks remain live until completion or explicit cancellation,
and no expiry timer is armed. Positive deadlines expire normally. Individual Host
HTTP effects use the plugin's Host-owned `request_timeout_ms` preference: default
10000 ms, integer bounds10000–300000 ms. Plugin manager → select any plugin →
HTTP request timeout (seconds) → Save timeout configures10–300 seconds;120 seconds
is suggested for long requests. The preference is public Host configuration, stored
per server origin, authenticated owner and plugin id; it survives reload, artifact
replacement and local-data reset/removal, independently of guest KV and endpoint
credentials. No plugin-specific Host branch or declared SettingPage is required.

The optional additive JSON context field `host_http_timeout_ms` exposes the trusted
invocation snapshot without changing WIT ABI0.4. Direct `net.http` and configured
resource HTTP GET/POST share one registry timer. Guests must snapshot this value
with each pending HTTP task, so their observational retention cannot expire before
that task's original Host deadline. A preference edit affects future invocations;
it never shortens an in-flight request. The Host uses its own captured context,
never a guest payload or returned Worker context, as timer authority. Existing
positive tool deadlines still cap HTTP and cancellation cleanup keeps its separate
one-second bound. Non-HTTP effects retain10 seconds; synchronous Worker calls,
mutation ACK observation and WebSocket limits are independent. Timeout replies retain
`plugin host effect exceeded <effective-ms>ms deadline`. No deadline or cancellation
permits automatic replay or grants additional endpoint/owner authority.

The maintained Zig MCP Bridge declares `sidebar` and `setting-page`: Sidebar is
observation-only, while SettingPage owns server configuration. It contributes no
Session tab or expanded page. The maintained Zig Variables Injector declares only
`sidebar` and `expanded-page`; it has no plugin parameters or SettingPage.
A missing Session is reported before any State import. The separate Rust fixture
exercises generic Component behavior and metadata-bearing Core module import.

## Participation and private dispatch

New catalogs include the first-party `request_secret` human interaction beside
questions/todos. Registry declarations distinguish human replies from ordinary plugin
producer work. Every authenticated same-owner bound participant may submit/decline an
exact pending human request; only the current executor runs ordinary plugin calls or
submits producer output. Public records retain original placeholders and sanitized
receipts. The exact live executor retrieves resolved arguments through the private
`client_tools.arguments` response immediately before dispatch; that value is not placed
in application state, bind snapshots or generic history. Cancellation revokes retrieval.

Secret input uses uncontrolled masked DOM fields, dedicated operation UUIDs and
read-only operation observation after unknown acknowledgements. Public completion means
the private write finished, not that an ephemeral value survives restart. Framework
literal output masking does not make downstream guest memory or external endpoints a
certified transient store; authorized guests may retain their own argument copies.

## Explicit versioned ABI

The runtime supports `microcrab:client-plugin@0.4.0` and additive `@0.4.1`, defined
by the single canonical `crates/client/plugins/wit/client-plugin.wit` (byte-identical
to the Zig mirror). Maintained unmodified `0.4.0` guests remain supported alongside
`0.4.1` guests; a single Component must never mix `@0.4.0` and `@0.4.1` imports or
exports. `view-target` includes `setting-page`. Both visual-only worlds and optional
tool worlds support settings surfaces; adding a target does not grant State,
resource, network or tool authority.

The optional `tool-plugin` world adds `start-tool` and `cancel-tool`; both must be
present together. ABI `0.4.1` adds the optional typed `tool-tree` export interface
(`local-tool-tree`, `network-tool-tree`, `dual-network-tool-tree`). New sessions
select the flat path-tree `plugin` schema (`action`: `list` | `describe` | `call`,
`path`, optional `cursor`/`limit`/`arguments`) strictly at `session.create` when
default-enabled tool providers support `tool-tree@0.4.1`; if any default-enabled
tool provider is legacy-only `0.4.0`, the legacy `PLUGIN_META_TOOL_DEFINITION`
catalog is retained and `legacyToolUpgradeNotice` names the providers requiring
upgrade. Both tree and legacy short16 schemas satisfy `supportsShortPluginArtifacts`.
The memory-only binding state machine partitions by full executor/session/history
scope, requires strictly earlier settled `describe` observations (handling real
Server `error: null` payloads), restricts `prepare`/`execute`/cleanup HTTP to the
admitted target's grants, clips structured errors safely within 4,000 UTF-16 code
units, and publishes coalesced same-identity change hints through the existing
`plugins` variable using `state.inspection`, `session.variables.patch`, and
`session.variables.operation` (`queued` | `applied` | `rejected` | `unknown`,
`variable_conflict` CAS retry). Visual-only worlds do not gain mandatory tool exports. The inspector validates actual imports, export names, and
`tool-tree@0.4.1` function/record/variant signatures, and the Worker binds exact
imports for the Component's declared ABI version. Production instantiation and WASM
execution remain in a dedicated Worker. Type-only imports never grant effect
capabilities.

HTML `render-view` envelopes may declare `view_state: {"$ref":"state"}` to bind
an explicit plugin variable subtree. Only an exact single-key root object is a
binding; objects with additional keys and nested `$ref` objects remain literal JSON.
Paths must be nonempty, at most512 characters, resolve through own properties,
and exclude prototype segments and the whole Vars root. A missing path is an error;
explicit JSON null is valid. Each variable update validates all mounted projections
before committing: the existing64-KiB/depth24/4096-node HTML message limits apply.
Ordinary `vars_patch` updates then push the projection through the existing channel
without a structural render or document replacement. Keep `rerender:false` when only
projection data changes. HTML BlockSlot `view_state` remains literal.

Installed 0.2/0.3 Components fail with a concrete unsupported-import diagnostic.
Their bytes, preferences and KV remain retained; startup never silently upgrades an
unsupported ABI through bundled predecessor repair. Explicit owner replacement is
required, and no mutation is replayed to migrate an old guest.

From the Frontend repository root, run `npm --prefix frontend run test:plugin-abi`
and `npm --prefix frontend run test:browser -- tests/client-plugin-tool-tree-abi.spec.ts --workers=1`.
The gate exercises the current Zig Variables Injector and MCP Bridge and the Rust
behavioral fixture through the inspector, jco instantiation, typed manifests,
renders and tool exports. A current Component with an unsupported import must
retain its bytes, preferences and KV without executing effects, even when the
bundled index lists its digest as a predecessor. Use the documented
MICROCRAB_TEST_PLUGIN_DIR override to select the three built files. No archive
of earlier ABIs is needed.

`start-tool(request,ctx)` returns an immediate `PluginResult.tool_completion` with
`pending`, `completed`, or `failed`. Imports still queue request IDs. Their results
arrive through `on-phase("event-result",...)`; the guest can issue the next request
or return a terminal completion. The serial worker queue is released after the
synchronous start acknowledgement, before the tool promise is awaited.
Completions echo the full host-owned `tool_invocation`: invocation, parent/current
Session, call, catalog digest, epoch, turn/round, history anchor, artifact,
worker generation, history generation, and deadline. The registry rechecks origin
freshness at event dequeue and fences late responses, history resets, replacement,
disablement, owner/Session changes, and cancellation.

Model tool dispatch grants no hidden surface authority. State writes, plugin KV
writes, conversation decorations, and resource configuration require an explicit
owner surface action. Model-triggered network work requires an exact configured
resource reference. Actual component imports remain necessary independently.

## Resource configuration and credentials

The generic `resources` import provides queued `resource-list` and
`resource-configure`. Together with the actual `net` Component import it lets any
plugin use owner-approved HTTP(S) endpoints, even outside its static
`network_origins`. The authenticated owner's explicit surface action is required to
configure a grant. A grant binds the application server origin, owner, plugin ID,
exact artifact digest, resource ID, exact full URL (including path and query),
allowed HTTP methods, and `config_pin` revision. No endpoint prefixes or wildcards
are granted; endpoint changes never inherit another endpoint's credential.

`resource-configure` optionally takes `methods`, a nonempty distinct uppercase
list drawn from `GET`, `HEAD`, `POST`, `PUT`, `PATCH`, `DELETE`, and `OPTIONS`.
An enabled resource supplied with this field requires a separate localized Host
approval showing the plugin, exact endpoint and methods, but not the authorization
header. Decline, scope retirement, or the 60-second approval deadline cannot save
that draft. Missing `methods` means `['POST']`, with the established explicit
Add/Update action (no additional prompt) for legacy MCP and Output Translator.
`resource-list` reports approved methods, never the saved credential. `net.request`
`http` requests use `resource`, `config_pin`, and the desired `method` (default
`POST` for resources). If supplied, `url` must be exactly the stored URL. A
registered grant allows follow-up requests in the original current scope without
another click; model tool dispatch cannot configure it or use direct-origin egress.
Existing static `network_origins` requests retain their original policy.

Configuration and authorization persist in browser LocalStorage under the exact
application-server/owner/plugin namespace. Persisted credentials are host-owned and
are not returned by the resource import or included in model inventories, projected
HTML view_state, Vars, histories, logs or diagnostics. The user-approved HTML form
may temporarily contain a newly entered password and send it in one fenced save
action; DOM and guest transient buffers are immediately cleared after queuing. Guest
HTML can observe that new input; this grants no readback of saved credentials.
Blank authorization keeps the credential only for
the same endpoint; the explicit Clear credential selector removes it. Disable,
remove, reconfiguration, and cross-tab LocalStorage changes revoke in-flight
network work. Replacing plugin bytes preserves saved configuration/credentials but
revokes executable grants until the owner explicitly authorizes the new artifact.
Corrupt storage and unavailable/quota-exceeded LocalStorage produce bounded
errors; the existing destructive plugin local-data reset clears resource storage
without needing to parse it.

Browser fetch uses CORS, rejects redirects, omits cookies and browser HTTP-auth
credentials, and sends no referrer or frontend login token. Mixed-content rules
still apply; an HTTPS application generally cannot connect to a plain HTTP server.

### Incremental SSE

Set `response_mode: "sse"` on an `http` request with an exact configured resource;
`response_id` (the separate MCP JSON-RPC matching mode) must be absent. The Host
requests `Accept: text/event-stream`. Each complete data event arrives through
`on-phase("event-result", ...)` as `{request_id,ok:true,value:{type:"sse-event",event,data,id?}}`.
Unnamed events use `message`; multiline data uses LF; `id` is the last valid SSE
ID once set. A stream is not an EventSource and does not automatically reconnect.
SSE wire bytes are capped at 2 MiB, frames at 64 KiB, and events at 4096. There is
one active stream per plugin Worker. The first frame is delivered at least 500 ms
after response headers, and the next at least 500 ms after the previous Worker
acknowledgement, without dropping frames. Comments do not generate callbacks. Incomplete trailing
frames at EOF are discarded. The stream response excludes credential headers and
redacts literal echoes of the saved authorization value and conventional token;
this is not detection of encoded, split or transformed secrets, so approve only
trusted endpoints.

Normal EOF returns one usual terminal `{request_id,ok:true,value:{status,headers,body:""}}`
after all delivered frames. Non-2xx responses return that status without any
frames; 2xx without an SSE body is an error. Current-scope transport, parsing,
quota and timeout failures use the usual `{request_id,ok:false,error}`. The plugin
HTTP timeout is an absolute deadline for fetch, frame delivery and EOF (10 seconds
by default; owner adjustable up to 300); a model invocation can shorten it further.
Session/history/owner/surface/tool retirement aborts the original request and drops
stale callbacks; revoking or reconfiguring the resource aborts and fences its frames.
No effect is replayed, no network is delegated to the Server, and ABI 0.4 is unchanged.

## MCP service contract

`microcrab-client-plugin-mcp-bridge` owns initialization, protocol negotiation,
multiple configured services, JSON-RPC identities, session headers, pagination,
exact schema discovery, argument object checks, calls, and cancellation notifications.
The browser frontend core contains only generic plugin/resource/transport owners.
The guest supports negotiated versions `2025-11-25`, `2025-06-18`, and `2025-03-26`.
Each invocation initializes its exact configured server explicitly; no request is
retried or rerouted. Notifications require HTTP 202/204 acknowledgements.

POST responses negotiate JSON and SSE. The generic reader incrementally decodes
UTF-8, handles LF, CR, and split CRLF framing, limits response data to 2 MiB and
4096 data events, and cancels the reader immediately after the exact matching RPC
response. It does not wait for a live stream to close. Server requests and mismatched
response IDs are rejected. No background GET stream is opened. Abort/deadline
cancels transport; the guest can send one separate best-effort cancellation
notification under one second of host cleanup authority. This never retries the
original tool effect. A dispatched call with a transport/protocol failure reports
an unknown outcome; upstream RPC errors are sanitized and retain known rejection.

Remote catalogs are bounded to 100 pages, 1000 unique tools, and 2 MiB per server.
Repeated or invalid remote cursors and duplicate names fail. Hub pages contain at
most `limit` tool summaries, with explicit empty/error server entries consuming no
tool budget. Aggregate discovery sorts at most32 resources by ID and refreshes each
sequentially per page. Only the current server retains its bounded full catalog;
across servers the operation retains at most32 requested summaries plus32 full
fingerprint/count/error records. It performs no background discovery.

A separate FIFO256 scoped cursor map retains full inventory/config/catalog digests.
Model cursors are 16-hex opaque references, with no raw revision or full digest
serialized inside them. Full inventory and scope validate before network; refreshed
catalog fingerprints validate before a page is returned. Changes in config, enabled
inventory, remote catalogs or errors, Context/history/Session scope, worker restart,
eviction or known collisions reject stale pagination. Model-facing config/schema/
catalog pins are informational16; tool schemas retain full internal SHA-256 and are
revalidated immediately before an effect. Host network grants compare exact revision
identifiers, never truncated hashes.

The guest retains at most 256 described call references in FIFO order, bound to
Session/parent, artifact/worker generation, history generation, Context epoch, and
catalog identity. Each short reference maps to the exact server, tool, full config
revision and full schema SHA-256. Calls contact only that server, refresh its schema,
and verify its full digest before `tools/call`. Unknown, expired, conflicting or ambiguous
references fail without dispatch; short-hash collisions never choose a candidate by
iteration order. Worker restart or eviction requires another explicit `describe`;
there is no automatic rediscovery/retry of effects. The short reference is neither
a shortened WASM identity nor a resource authorization grant. Results reserve room
below the existing durable bridge budget; oversized results fail without replay.

The Zig bridge requires an object input schema and an object argument envelope.
It forwards the argument object unchanged. The selected MCP server validates
schema keywords, required parameters, value types and extra properties. The bridge
never treats a changed schema or configuration as authorization to use a new pin.
It does not inject defaults, coerce values or fetch remote schema references.

## Build and acceptance

From the superproject root, build and stage the maintained Zig plugins with:

```sh
cargo xtask wasm zig-plugins -p variables-injector -p mcp-bridge --install-dir microcrab-apps/microcrab-web/frontend/public/plugins
```

Use `--frontend-plugins PATH` to select a different Zig checkout. Omit
`--install-dir` for a build and validation without installation. Optimization
defaults to ReleaseSmall. Zig registrations own IDs, worlds and assets, with
cache-generated HTML. Direct `zig build install-frontend`
aggregates both approved public directories; an explicit destination replaces these
defaults. Installation preserves unrelated entries/defaults, verifies immutable bytes,
and atomically merges one bounded pointer per destination under locks. Bundled
indexes emit only `id`, `file`, `sha256`, and `default_enabled` (no `supersedes`
predecessor chains or automatic browser upgrades); fresh browsers seed defaults
once without overwriting installed or removed plugins. The legacy `wasm plugins` Rust package entry remains
for explicit behavioral fixtures and compatibility, never an implicit concurrent
publisher. Generated bytes remain ignored release inputs, not source commits.

Zig native tests cover protocol, pins/cursors, schema pass-through, operation cleanup,
history/projection budgets and secret clearing. `frontend/tests/zig-mcp-bridge.spec.ts`
uses the real Zig Component and Worker for protocol/UI/cancellation/history gates;
`frontend/tests/client-plugin-packaged-mcp.spec.ts` consumes the actual assembled app.

The packaged MCP suite compares the served index, selected
Component bytes and digest to the expected assembled directory. The default is
`frontend/public/plugins`. Isolated preview configurations can set Playwright
`metadata.packagedPluginDir` to the absolute candidate plugin directory. Variables Injector uses
its own identity and never inherits a Viewer installation or preferences.
Retire the Viewer entry from a staged copy of the distribution index before
assembly. Preserve all unrelated records and owner-installed bytes.

For test setup, copy the selected Zig outputs from
`target/root-build/zig-plugins/bin/` into the test fixture directory. Rename
`variables_injector.component.wasm` to `variables-injector.wasm` and
`mcp_bridge.component.wasm` to `mcp-bridge.wasm`. Apply the same convention to
output-translator, prompt-redactor and the external-speaker-test fixture for
the full suite. Include the Rust fixture as `fixture.wasm`. Verify each digest
against the selected build. Point `MICROCRAB_TEST_PLUGIN_DIR` at this directory.

The opt-in External Speaker Test fixture uses the existing resource, storage
and network imports. The current Session shortcut uses the connected Server
origin. A remote destination requires its exact advertised A2A RPC address
and fresh POST consent. The Host applies the same grant to `message/send`,
`tasks/resubscribe`, `tasks/get`, explicit operation checks and dialogue close.
Older Inbox grants remain available for removal. The guest waits for Host
storage confirmation of the operation UUID before sending. Separate sidebar
and expanded-page state bindings update the mounted HTML as replies arrive.

Stage `external-speaker-test` to `frontend/public/plugins` and set
`MICROCRAB_TEST_SPEAKER_COMPONENT` to the absolute path of
`external_speaker_test.component.wasm`. Run `npm run test:browser --
tests/zig-speaker-relay.spec.ts --workers=1` from `frontend`. The suite checks
that the served index selects those exact bytes with the default disabled,
then enables the fixture for the test. It exercises the real Worker with
same-origin and loopback Browser and Wisp v1/v2 peers, lost acknowledgements,
manual recovery, grant replacement and stream retirement.

Native MCP tests cover RPC identity/unknown outcomes, pagination, schema pins, and
argument envelopes. `frontend/tests/client-plugin-tool-hub.spec.ts` exercises
LocalStorage/grant isolation, artifact replacement, revocation, incremental live
SSE, a maintained real component/worker asynchronous invocation, two-server MCP
handshake/pagination/calls, schema/config pins, argument pass-through, cancellation,
no replay, and frozen input caching. Run the ABI gate above for unsupported-import
rejection. Run `npm run check` and `npm run build` from the Frontend repository
root to check TypeScript and build the production application.
