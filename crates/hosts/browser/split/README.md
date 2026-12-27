# Split Browser Host resource selection

The schema 2 candidate uses an independent Rust shell and stock Python.
[Reviewed hashes](pins.json) cover the source archives, build tool, generated
license inventory, transformed WASM and all eight upstream Python files.
[Cargo.lock](adapter/Cargo.lock) fixes the dependency resolution.
The adapter is a build-only wrapper owned by the Browser Host resource carrier.

## Explicit inputs

Prepare a private input directory outside the source tree. Use these exact names.

| Local input | Source | Selection and license review |
| --- | --- | --- |
| `v0.5.1` | [wasmsh v0.5.1 tarball](https://codeload.github.com/mayflower/wasmsh/tar.gz/refs/tags/v0.5.1) | Apache-2.0. The tagged workspace declares 0.5.0. Extract only workspace metadata, crates and LICENSE. |
| `binaryen-132.0.0.tgz` | [Binaryen npm archive](https://registry.npmjs.org/binaryen/-/binaryen-132.0.0.tgz) | Apache-2.0. Build tool only. |
| `pyodide-0.29.3.tgz` | [Pyodide npm archive](https://registry.npmjs.org/pyodide/-/pyodide-0.29.3.tgz) | MPL-2.0. Select only the module, Emscripten glue, WASM, lock and standard library. Exclude Node dependencies, source maps and console pages. |
| Three exact `.whl` names in `pins.json` | [Pyodide 0.29.3 distribution](https://cdn.jsdelivr.net/pyodide/v0.29.3/full/) followed by the lock filename | Use the stock distribution hashes. Leave all other lock entries unavailable. |

Both npm archive SHA-512 values matched their npm integrity records.
The 61 Cargo dependencies resolve to 13 Apache-2.0 wasmsh crates, 24
MIT/Apache alternatives, four MIT, one Unlicense/MIT, 18 Unicode-3.0 and
one MIT/Apache alternative with Unicode-3.0. Select MIT where offered.
The recipe rejects unreviewed license expressions and changes to the sorted
`[name, version, license]` inventory. Preserve upstream notices and identify
the [runtime callbacks, dirty paths and typed filesystem changes](adapter/wasmsh.patch).

The stock lock reports `0.28.0.dev0`. Pin its complete bytes alongside
the **stock** interpreter, Python 3.13.2, wasm32, Emscripten 4.0.9 and
ABI `2025_0`. Validate the loaded versions and run the native NumPy extension.
The legacy custom distribution's metadata exception remains confined to schema 1.

| Archive | Packed bytes | ZIP entries | Expanded bytes | License evidence in the selection |
| --- | ---: | ---: | ---: | --- |
| python_stdlib.zip | 2423989 | 579 | 9164491 | [CPython 3.13.2 terms and bundled notices](https://github.com/python/cpython/blob/v3.13.2/LICENSE). Select the PSF alternative in urllib/robotparser.py. |
| micropip 0.11.0 | 115409 | 45 | 382683 | MPL-2.0 and vendored packaging under the BSD option |
| packaging 24.2 | 71930 | 24 | 256598 | BSD option. SPDX identifier lists are package metadata. |
| NumPy 2.2.5 | 3103966 | 380 | 11351805 | BSD, including the BSD alternative for random, masked array notices and zlib header license. No separate bundled .libs directory. |

No GPL-only dependency was identified in the reviewed Cargo graph, npm
metadata, standard library scan or wheel notices. This inventory covers
the candidate selection. Preserve the wheel notices, CPython and toolchain
notices and applicable MPL source references when preparing redistribution.
The binary scan does not independently reconstruct every linked object.
Review any change of bytes before updating the pins.

## Reproduce and verify

Use Node 24, Git, tar, Rust 1.100.1 with the wasm32-unknown-unknown target
and a new build directory. Run from the superproject. `pins.json` records the
reviewed `rustc 1.100.1` `shell.wasm` digests for both Windows x86-64
(`445d1577…`) and Linux x86-64 (`6b934310…`); builds on other hosts must match
one of those reviewed digests to stage.
Only explicit dependency setup may append `--fetch` to the first command.
All regular builds use the locked offline Cargo graph.

```sh
node microcrab-apps/crates/hosts/browser/split/prepare.mjs <inputs> <new-build>
cargo xtask frontend browser-host --assets-dir <new-build>/assets --install-dir <isolated>
cargo xtask test frontend -p microcrab-xtask
cargo xtask frontend test-host
node microcrab-apps/microcrab-web/frontend/scripts/verify-split-host.mjs <isolated>/split
node microcrab-apps/microcrab-web/frontend/scripts/python-and-cleanup-fixture.mjs <isolated>/split
```

The isolated recipe builds the patched crates beneath the wrapper workspace
to keep Cargo package identities relative. It remaps build, sysroot (`rust-src`) and registry paths,
uses the [release profile](adapter/Cargo.toml.in), and transforms only
`broker.invoke` with Asyncify. Never select a different output on hash failure.
Review `licenses.json` in the build directory. It stays outside the served set.

The Web xtask accepts only the reviewed inventory. It hashes the canonical
light and Python manifests, then hashes the two named digests for the installation
ID. The trusted [loader](installation.mjs) belongs in Web application code.
It reads the same-origin pointer once per attachment and returns verified
byte maps. The shell and Python boot modules run in separate opaque-realm
Workers. The Python bootstrap accepts verified assets only. The browser
fixture uses local Playwright, Chrome and Firefox (optional `FIREFOX_EXECUTABLE`),
routes browser requests locally and runs no application Server. Use Node
24 with TypeScript stripping for the existing Wisp peer fixture. Only that
peer forwards traffic, exclusively to a temporary loopback HTTP listener.
The projectless Web client uses schema 2.
A staged installation alone does not update the trusted Web bundle.

## Startup and shared workspace fixtures

The [trusted entry](start.mjs) reuses the Browser Host Supervisor, frame
handling, network broker and capture implementation. The verified light
manifest contains the realm HTML, classic [Worker](shell-worker.mjs), bridge
and WASM. The Worker imports the verified bridge through a local blob. The
standalone adapter exposes typed directory access for restoring and comparing
the shell filesystem. Newlines in names and binary content survive a round trip.

The fixture bundles the trusted entry and the Web transport separately with
the installed esbuild, without minification. It includes both startup graphs
and their static chunks in
the gzip level 9 sum with every light asset and requires less than 1000000
bytes. Runtime tests load the client’s actual dynamic Host chunk to share
the same OPFS owner map with Settings. The trusted code ships with the Web client and is measured separately
from the immutable resource ID. Rerun after changes to either graph.

[OpfsWorkspaceStore](opfs.mjs) uses one nonblocking Web Lock per digest of
backend, account and browser ID, shared by local attachments. While a shell
owns the workspace, conflicting writes fail explicitly. Shell launch takes
a fresh committed view. The adapter marks affected MemoryFs paths, drains
them at command boundaries and waits for the trusted Supervisor to commit
the batch against the view revision. A later interruption preserves earlier
acknowledged changes. A pending command has no implied rollback or replay.
The process retains ownership until persistence and realm termination settle.
A workspace clear rejects concurrent work, switches the committed generation
before reclamation and retains the receipt ledger. Old mounts must reopen.
Settings can clear files, Python packages or both. A full reset commits both
logical clears in one IndexedDB transaction. Sweep only unreferenced objects
under the same writer lock. A fresh admitted request renews the attachment
while previously held mounts remain invalid.

## Python lifecycle and recovery

Local attachments with the same physical owner and installation share one
pool. Only the active invocation may use the HTTP broker. On termination,
cancel its requests and wait for both the termination acknowledgment and
pending work before releasing the writer. Discard a used interpreter. A
failed standby may be replaced before dispatch. Never replay a command.

The trusted store hashes each new wheel, verifies its staged bytes and
rechecks content on restore. Supply explicit wheels including dependencies.
Restore offline and reject unsatisfied runtime dependencies before publication.
Python publishes a complete validated file batch. Transfer the committed
changes to the shell in bounded pages before allowing any continuation.
If synchronization fails, stop the shell and reopen from committed storage.

The [recovery fixture](../../../../microcrab-web/frontend/scripts/python-recovery-fixture.mjs)
runs with the Python and cleanup script above. It uses disposable origins,
local wheels, injected failures and intercepted network destinations.

The Web client allocates the stable browser and logical workspace IDs in
one transaction in `microcrab.browser-host.identity.v1`, seeded by existing
IDs. A participant does not take the writer lock. An approved primary or
a recovery request for its fresh lease can activate the mount. Only the
new OPFS directory and `microcrab.browser-host.shared.v1` store shared data. The existing per-conversation
`microcrab.browser-host.v1` database stays separate. Never merge or delete
those records when opening a shared attachment. The logical grant keeps
its own workspace ID and binding-scoped receipts. The
[shared workspace fixture](../../../../microcrab-web/frontend/scripts/shared-workspace-fixture.mjs)
uses fresh isolated browser contexts and disposable data for crash,
corruption, cancellation, quota and lost-response tests.

## Network fixture

Inject the [Web transport](../../../../microcrab-web/frontend/src/client/http-transport.ts)
when preparing the candidate. Settings are read once per request after broker
admission. The Wisp implementation loads on demand and keeps proxy credentials
outside the execution realm. The [network fixture](../../../../microcrab-web/frontend/scripts/host-network-fixture.mjs)
runs under the same offline script. It checks direct Fetch, shell curl and
wget, Wisp handshake modes, failed destinations, authentication, binary
bodies, redirects, stream cancellation and wire counts. Positive proxy HTTP
uses the transport directly below the HTTPS-only Host. A separate overflow
case supplies that transport's real response stream to the Host reader.
The direct and proxied cases both reject 4194305 bytes. The unavailable
proxy, rejected credentials and failed streams must cause no direct replay.

### Certificate and policy checks

Run the same Node command with `MICROCRAB_TEST_WISP_HTTPS=1` for the
[optional HTTPS fixture](../../../../microcrab-web/frontend/scripts/host-https-fixture.mjs).
Each browser sends only GET / to example.com through each Wisp version,
with the production Epoxy certificate checks enabled. A temporary loopback
relay accepts only this fixed upstream. It uses an unauthenticated HTTP
CONNECT proxy from HTTPS_PROXY when present. The normal resource fixture
stays offline.

For the [Server policy fixture](../../../surfaces/server/src/manager/host_tests/browser_policy.rs),
run from the superproject with these process-local test inputs set to
absolute paths. Use a 16 MiB RUST_MIN_STACK on Windows and set
FIREFOX_EXECUTABLE when using a separate Playwright browser installation.

| Environment | Input |
| --- | --- |
| MICROCRAB_TEST_UNIVERSAL_COMPONENT | target/root-build/core/universal.wasm |
| MICROCRAB_TEST_BROWSER_DRIVER | microcrab-apps/microcrab-web/frontend/scripts/host-policy-fixture.mjs |
| MICROCRAB_TEST_BROWSER_SPLIT | The isolated split directory containing current.json |

```text
cargo xtask integration setup
cargo xtask integration metadata
cargo xtask integration test --ignored -p microcrab-server --all-features --filter split_browser_network_policy
```

This uses a scripted model, actual Universal Component and normal Session
permission handling. A private pipe carries serialized Host frames to the
[isolated client](../../../../microcrab-web/frontend/scripts/host-policy-fixture.mjs).
The synthetic HTTPS destination is intercepted. Assert process launch and
wire counts independently. Wisp peers refuse the external destination in
this test. The separate opt-in HTTPS fixture checks actual TLS success.
