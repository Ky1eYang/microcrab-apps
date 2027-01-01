# syntax=docker/dockerfile:1.7
# Two-file self-hosted MicroCrab deployment image (261230-15).
#
# Assembles a single non-root `microcrab-server` runtime serving:
# - HTTP API, both WebSockets, and static Web UI (`/opt/microcrab/public`)
# - Schema-2 split Browser Sandbox (`/opt/microcrab/public/browser-host/split`)
# - Allowlisted client-plugin seeds (`/opt/microcrab/public/plugins`)
# - Seeded Agent WASM Component (`/opt/microcrab/agents/universal.wasm`)
#
# All inputs are pinned immutable GitHub Release archives verified by SHA-256
# and internal manifests before final assembly. Local workstation binaries and
# credentials are never baked into image layers.
#
# Note: Before building from an official release, replace every
# `UNRELEASED_SET_BEFORE_BUILD` value below (or pass `--build-arg`) with the
# exact published version and SHA-256 from each release's `*-SHA256SUMS.txt`.

ARG UBUNTU_IMAGE=ubuntu:24.04

FROM ${UBUNTU_IMAGE} AS assembler

ARG TARGETOS
ARG TARGETARCH
ARG REPO=Ky1eYang/microcrab-apps
ARG RELEASE_BASE_URL=https://github.com/${REPO}/releases/download
ARG SERVER_VERSION=0.9.20
ARG WEB_VERSION=0.7.34
ARG RUNTIME_BUNDLE_VERSION=UNRELEASED_SET_BEFORE_BUILD
ARG SERVER_AMD64_SHA256=UNRELEASED_SET_BEFORE_BUILD
ARG SERVER_ARM64_SHA256=UNRELEASED_SET_BEFORE_BUILD
ARG WEB_ARCHIVE_SHA256=UNRELEASED_SET_BEFORE_BUILD
ARG RUNTIME_BUNDLE_SHA256=UNRELEASED_SET_BEFORE_BUILD

SHELL ["/bin/bash", "-euo", "pipefail", "-c"]

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl python3 \
    && rm -rf /var/lib/apt/lists/*

RUN <<'EOF'
set -euo pipefail

if [ "${TARGETOS:-linux}" != "linux" ]; then
  echo "ERROR: Unsupported TARGETOS='${TARGETOS:-}'; only linux is supported." >&2
  exit 1
fi

case "${TARGETARCH:-}" in
  amd64)
    RUST_TARGET="x86_64-unknown-linux-gnu"
    SERVER_SHA256="${SERVER_AMD64_SHA256}"
    ELF_MACHINE="62"
    ;;
  arm64)
    RUST_TARGET="aarch64-unknown-linux-gnu"
    SERVER_SHA256="${SERVER_ARM64_SHA256}"
    ELF_MACHINE="183"
    ;;
  *)
    echo "ERROR: Unsupported TARGETARCH='${TARGETARCH:-}'; expected amd64 or arm64." >&2
    exit 1
    ;;
esac

if [[ "${RELEASE_BASE_URL}" != https://* ]]; then
  echo "ERROR: RELEASE_BASE_URL must use https://." >&2
  exit 1
fi

validate_version() {
  local label="$1" val="$2"
  if [[ -z "$val" ]] || [[ "$val" == UNRELEASED_* ]]; then
    echo "ERROR: ${label} is not pinned yet (got '${val}'). Set it to the published release version or pass --build-arg." >&2
    exit 1
  fi
  if [[ ! "$val" =~ ^[0-9A-Za-z][0-9A-Za-z._-]*$ ]] || [[ "$val" == *..* ]] || [[ "$val" == *. ]] || [[ "$val" == *.lock ]]; then
    echo "ERROR: Invalid ${label}='${val}'." >&2
    exit 1
  fi
}

validate_sha256() {
  local label="$1" val="$2"
  if [[ -z "$val" ]] || [[ "$val" == UNRELEASED_* ]]; then
    echo "ERROR: ${label} is not pinned yet (got '${val}'). Copy the digest from the release *-SHA256SUMS.txt or pass --build-arg." >&2
    exit 1
  fi
  if [[ ! "$val" =~ ^[0-9a-f]{64}$ ]]; then
    echo "ERROR: Invalid ${label}='${val}'; expected 64 lowercase hex characters." >&2
    exit 1
  fi
}

validate_version "SERVER_VERSION" "${SERVER_VERSION}"
validate_version "WEB_VERSION" "${WEB_VERSION}"
validate_version "RUNTIME_BUNDLE_VERSION" "${RUNTIME_BUNDLE_VERSION}"
validate_sha256 "SERVER_SHA256 (${TARGETARCH})" "${SERVER_SHA256}"
validate_sha256 "WEB_ARCHIVE_SHA256" "${WEB_ARCHIVE_SHA256}"
validate_sha256 "RUNTIME_BUNDLE_SHA256" "${RUNTIME_BUNDLE_SHA256}"

SERVER_STEM="microcrab-server-v${SERVER_VERSION}-${RUST_TARGET}"
WEB_STEM="microcrab-web-v${WEB_VERSION}"
BUNDLE_STEM="microcrab-runtime-bundle-v${RUNTIME_BUNDLE_VERSION}"

mkdir -p /work/dl /work/server /work/web /work/bundle /stage/usr/local/bin /stage/opt/microcrab/public /stage/opt/microcrab/agents /stage/opt/microcrab/notices /stage/opt/microcrab/bundle

curl -fsSL --proto '=https' --retry 3 -o "/work/dl/${SERVER_STEM}.tar.gz" \
  "${RELEASE_BASE_URL}/server-v${SERVER_VERSION}/${SERVER_STEM}.tar.gz"
curl -fsSL --proto '=https' --retry 3 -o "/work/dl/${WEB_STEM}.tar.gz" \
  "${RELEASE_BASE_URL}/web-v${WEB_VERSION}/${WEB_STEM}.tar.gz"
curl -fsSL --proto '=https' --retry 3 -o "/work/dl/${BUNDLE_STEM}.tar.gz" \
  "${RELEASE_BASE_URL}/runtime-bundle-v${RUNTIME_BUNDLE_VERSION}/${BUNDLE_STEM}.tar.gz"

cat > /work/dl/SHA256SUMS <<SUMS
${SERVER_SHA256}  ${SERVER_STEM}.tar.gz
${WEB_ARCHIVE_SHA256}  ${WEB_STEM}.tar.gz
${RUNTIME_BUNDLE_SHA256}  ${BUNDLE_STEM}.tar.gz
SUMS
(cd /work/dl && sha256sum -c SHA256SUMS)

export ELF_MACHINE SERVER_STEM WEB_STEM BUNDLE_STEM
python3 - <<'PY'
import hashlib
import json
import os
import re
import shutil
import struct
import tarfile
from pathlib import Path, PurePosixPath

HEX64_RE = re.compile(r"\A[0-9a-f]{64}\Z")
LEAF_NAME_RE = re.compile(r"\A[a-zA-Z0-9_-][a-zA-Z0-9_.-]*[a-zA-Z0-9_-]\Z")
PLUGIN_ID_RE = re.compile(r"\A[a-z0-9][a-z0-9._-]{0,127}\Z")
COMPONENT_MAGIC = b"\x00asm\x0d\x00\x01\x00"
FORBIDDEN_NAMES = {".microcrab", "config.jsonc", ".env", "instance.sqlite"}
FORBIDDEN_SUFFIXES = (".sqlite", ".sqlite-wal", ".sqlite-shm", ".sqlite-journal", ".key", ".pem")
REQUIRED_SANDBOX_FILES = {
    "light": ("shell.wasm", "shell.mjs", "shell-worker.mjs", "realm.html"),
    "python": (
        "python.mjs",
        "python-worker.mjs",
        "pyodide.mjs",
        "pyodide.asm.js",
        "pyodide.asm.wasm",
        "python_stdlib.zip",
        "pyodide-lock.json",
    ),
}
MAX_MEMBER_BYTES = 128 * 1024 * 1024
MAX_TOTAL_BYTES = 512 * 1024 * 1024


def fail(msg: str) -> None:
    raise SystemExit(f"ERROR: {msg}")


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> tuple[int, str]:
    h = hashlib.sha256()
    total = 0
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            total += len(chunk)
            h.update(chunk)
    return total, h.hexdigest()


def ensure_safe_rel(raw: str) -> Path:
    if not raw or "\x00" in raw or any(ord(ch) < 32 for ch in raw):
        fail(f"unsafe path: {raw!r}")
    if raw.startswith("/") or "\\" in raw or ":" in raw:
        fail(f"absolute or non-POSIX path rejected: {raw!r}")
    p = PurePosixPath(raw)
    if p.is_absolute() or any(part in ("", ".", "..") for part in p.parts):
        fail(f"path traversal rejected: {raw!r}")
    if any(part in FORBIDDEN_NAMES for part in p.parts) or raw.lower().endswith(FORBIDDEN_SUFFIXES):
        fail(f"forbidden private path rejected: {raw!r}")
    return Path(*p.parts)


def safe_extract(archive: Path, dest: Path, strip_prefix: str | None = None) -> None:
    seen: set[str] = set()
    total = 0
    with tarfile.open(archive, "r:gz") as tf:
        for member in tf.getmembers():
            raw = member.name.removeprefix("./")
            if member.isdir():
                if raw and raw != ".":
                    ensure_safe_rel(raw.rstrip("/"))
                continue
            if not member.isfile():
                fail(f"non-regular archive member rejected in {archive.name}: {member.name!r}")
            if strip_prefix is not None:
                prefix = strip_prefix + "/"
                if not raw.startswith(prefix):
                    fail(f"unexpected top-level entry in {archive.name}: {member.name!r}")
                raw = raw[len(prefix):]
            safe = ensure_safe_rel(raw)
            key = safe.as_posix().lower()
            if key in seen:
                fail(f"duplicate archive member rejected in {archive.name}: {member.name!r}")
            seen.add(key)
            if member.size < 0 or member.size > MAX_MEMBER_BYTES:
                fail(f"archive member exceeds size limit in {archive.name}: {member.name!r}")
            if total + member.size > MAX_TOTAL_BYTES:
                fail(f"archive exceeds cumulative size limit: {archive.name}")
            dst = dest / safe
            dst.parent.mkdir(parents=True, exist_ok=True)
            f = tf.extractfile(member)
            if f is None:
                fail(f"unreadable archive member: {member.name!r}")
            with f:
                data = f.read(MAX_MEMBER_BYTES + 1)
            if len(data) > MAX_MEMBER_BYTES:
                fail(f"archive member expanded past limit: {member.name!r}")
            total += len(data)
            if total > MAX_TOTAL_BYTES:
                fail(f"archive expanded past cumulative limit: {archive.name}")
            dst.write_bytes(data)


def read_u32_leb(data: bytes, pos: int, end: int) -> tuple[int, int]:
    res = 0
    shift = 0
    while True:
        if pos >= end or shift >= 35:
            fail("truncated or malformed LEB128 in WASM Component")
        b = data[pos]
        pos += 1
        res |= (b & 0x7F) << shift
        if (b & 0x80) == 0:
            if res > 0xFFFFFFFF:
                fail("u32 overflow in WASM Component")
            return res, pos
        shift += 7


def read_s33_nonneg(data: bytes, pos: int, end: int) -> tuple[int, int]:
    res = 0
    shift = 0
    while True:
        if pos >= end or shift >= 35:
            fail("truncated or malformed s33 in WASM Component")
        b = data[pos]
        pos += 1
        res |= (b & 0x7F) << shift
        shift += 7
        if (b & 0x80) == 0:
            if b & 0x40:
                res -= 1 << shift
            if res < 0 or res > 0xFFFFFFFF:
                fail("invalid s33 type index in WASM Component")
            return res, pos


def parse_component_imports(raw: bytes) -> list[str]:
    if len(raw) < 8 or raw[:8] != COMPONENT_MAGIC:
        fail("WASM artifact is not a valid Component binary")
    pos = 8
    total = len(raw)
    imports: set[str] = set()
    while pos < total:
        sid = raw[pos]
        pos += 1
        slen, pos = read_u32_leb(raw, pos, total)
        end = pos + slen
        if end > total:
            fail(f"truncated WASM Component section {sid}")
        if sid == 10:
            sp = pos
            cnt, sp = read_u32_leb(raw, sp, end)
            for _ in range(cnt):
                if sp >= end:
                    fail("truncated import name tag")
                tag = raw[sp]
                sp += 1
                if tag not in (0x00, 0x01):
                    fail(f"invalid import name discriminator: {tag}")
                nlen, sp = read_u32_leb(raw, sp, end)
                if sp + nlen > end:
                    fail("truncated import name bytes")
                name = raw[sp : sp + nlen].decode("utf-8")
                sp += nlen
                if sp >= end:
                    fail("truncated import extern descriptor")
                kind = raw[sp]
                sp += 1
                if kind == 0x00:
                    if sp >= end or raw[sp] != 0x11:
                        fail("unsupported core extern sort in Component import")
                    sp += 1
                    _, sp = read_u32_leb(raw, sp, end)
                elif kind in (0x01, 0x04, 0x05):
                    _, sp = read_u32_leb(raw, sp, end)
                elif kind == 0x02:
                    if sp >= end:
                        fail("truncated value extern descriptor")
                    vb = raw[sp]
                    if (vb & 0x80) == 0 and (0x73 <= vb <= 0x7F or vb == 0x64):
                        sp += 1
                    else:
                        _, sp = read_s33_nonneg(raw, sp, end)
                elif kind == 0x03:
                    if sp >= end:
                        fail("truncated type extern bound")
                    bound = raw[sp]
                    sp += 1
                    if bound == 0x00:
                        _, sp = read_u32_leb(raw, sp, end)
                    elif bound != 0x01:
                        fail(f"unsupported type extern bound: {bound:#x}")
                else:
                    fail(f"unsupported import extern kind: {kind:#x}")
                imports.add(name)
            if sp != end:
                fail("trailing bytes in Component import section")
        pos = end
    return sorted(imports)


server_stem = os.environ["SERVER_STEM"]
web_stem = os.environ["WEB_STEM"]
bundle_stem = os.environ["BUNDLE_STEM"]
expected_machine = int(os.environ["ELF_MACHINE"])

safe_extract(Path(f"/work/dl/{server_stem}.tar.gz"), Path("/work/server"), strip_prefix=server_stem)
safe_extract(Path(f"/work/dl/{web_stem}.tar.gz"), Path("/work/web"), strip_prefix=web_stem)
safe_extract(Path(f"/work/dl/{bundle_stem}.tar.gz"), Path("/work/bundle"))

# 1. Verify server ELF architecture.
server_bin = Path("/work/server/microcrab-server")
if not server_bin.is_file():
    fail("microcrab-server binary missing from server archive")
header = server_bin.read_bytes()[:20]
if len(header) < 20 or header[:4] != b"\x7fELF" or header[4] != 2 or header[5] != 1:
    fail("microcrab-server is not a 64-bit little-endian ELF executable")
e_machine = struct.unpack_from("<H", header, 18)[0]
if e_machine != expected_machine:
    fail(f"ELF architecture mismatch: expected e_machine={expected_machine}, got {e_machine}")

# 2. Extract pure Web frontend SHA-256 fingerprint.
index_html = Path("/work/web/index.html")
if not index_html.is_file():
    fail("index.html missing from pure Web archive")
m = re.search(r'<meta name="microcrab-frontend-sha256" content="([0-9a-f]{64})"', index_html.read_text(encoding="utf-8"))
if not m:
    fail("missing microcrab-frontend-sha256 meta tag in Web index.html")
web_sha256 = m.group(1)

# 3. Verify runtime bundle manifest, SHA256SUMS, sandbox, agent, plugins, and notices.
broot = Path("/work/bundle")
manifest_path = broot / "runtime-bundle-manifest.json"
sums_path = broot / "SHA256SUMS.txt"
manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
if type(manifest.get("schema")) is not int or manifest.get("schema") != 1 or manifest.get("kind") != "microcrab-runtime-bundle":
    fail("unsupported runtime-bundle-manifest schema/kind")
if manifest.get("web_frontend_sha256") != web_sha256:
    fail(f"Web fingerprint mismatch: archive has {web_sha256}, bundle expects {manifest.get('web_frontend_sha256')}")

expected_files: dict[str, tuple[int, str]] = {}
for item in manifest["files"]:
    rel = ensure_safe_rel(item["path"]).as_posix()
    if rel in expected_files:
        fail(f"duplicate path in runtime-bundle-manifest.json: {rel}")
    sz, sha = item["bytes"], item["sha256"]
    if type(sz) is not int or sz < 0 or not isinstance(sha, str) or not HEX64_RE.match(sha):
        fail(f"invalid manifest file entry: {item!r}")
    expected_files[rel] = (sz, sha)

actual_files = {
    p.relative_to(broot).as_posix()
    for p in broot.rglob("*")
    if p.is_file()
}
meta = {"runtime-bundle-manifest.json", "SHA256SUMS.txt"}
if actual_files - meta != set(expected_files.keys()):
    fail("runtime bundle file set mismatch against manifest")
for rel, (exp_sz, exp_sha) in sorted(expected_files.items()):
    act_sz, act_sha = sha256_file(broot / rel)
    if act_sz != exp_sz or act_sha != exp_sha:
        fail(f"runtime bundle integrity mismatch: {rel}")
if not any(rel.startswith("notices/") for rel in expected_files):
    fail("runtime bundle lacks notices/ license files")

sums_map: dict[str, str] = {}
for line in sums_path.read_text(encoding="utf-8").splitlines():
    if "  " not in line:
        fail(f"malformed SHA256SUMS.txt line: {line!r}")
    digest, rel = line.split("  ", 1)
    ensure_safe_rel(rel)
    if not HEX64_RE.match(digest) or rel in sums_map:
        fail(f"invalid or duplicate SHA256SUMS.txt entry: {rel!r}")
    sums_map[rel] = digest
expected_sums = {rel: sha for rel, (_, sha) in expected_files.items()}
expected_sums["runtime-bundle-manifest.json"] = sha256_file(manifest_path)[1]
if sums_map != expected_sums:
    fail("SHA256SUMS.txt mismatch against runtime bundle contents")

# Validate schema-2 split Browser Sandbox.
sb_root = broot / "browser-host" / "split"
cur_raw = (sb_root / "current.json").read_bytes()
if len(cur_raw) > 64 * 1024:
    fail("sandbox current.json exceeds 64 KiB limit")
cur = json.loads(cur_raw.decode("utf-8"))
if type(cur.get("schema")) is not int or cur.get("schema") != 2 or cur.get("kind") != "browser-host":
    fail("sandbox current.json must declare schema=2 and kind='browser-host'")
tiers = cur.get("tiers")
if not isinstance(tiers, dict) or set(tiers.keys()) != {"light", "python"}:
    fail("sandbox current.json must declare exact tiers 'light' and 'python'")
for k, v in tiers.items():
    if not isinstance(v, str) or not HEX64_RE.match(v):
        fail(f"invalid sandbox tier hash for {k}")
canonical_hash = sha256_bytes(json.dumps({"light": tiers["light"], "python": tiers["python"]}, separators=(",", ":")).encode("utf-8"))
if cur.get("hash") != canonical_hash or manifest.get("sandbox_hash") != canonical_hash:
    fail("sandbox canonical hash mismatch")
for tier_name, prefix in (("light", "light/"), ("python", "pyodide/")):
    tm_path = sb_root / canonical_hash / f"{tier_name}.json"
    tm_raw = tm_path.read_bytes()
    if len(tm_raw) > 64 * 1024 or sha256_bytes(tm_raw) != tiers[tier_name]:
        fail(f"sandbox {tier_name}.json size/hash mismatch")
    tm = json.loads(tm_raw.decode("utf-8"))
    if type(tm.get("schema")) is not int or tm.get("schema") != 2 or tm.get("tier") != tier_name:
        fail(f"sandbox {tier_name}.json schema/tier mismatch")
    files = tm.get("files")
    if not isinstance(files, list) or not (1 <= len(files) <= 32):
        fail(f"sandbox {tier_name}.json files list invalid")
    present: set[str] = set()
    seen_paths: set[str] = set()
    tier_bytes = 0
    for fentry in files:
        fpath = fentry.get("path")
        fsize = fentry.get("size")
        fsha = fentry.get("sha256")
        if not isinstance(fpath, str) or not fpath.startswith(prefix):
            fail(f"invalid sandbox path {fpath!r}")
        if fpath.lower() in seen_paths:
            fail(f"duplicate sandbox path {fpath!r}")
        seen_paths.add(fpath.lower())
        leaf = fpath[len(prefix):]
        if not LEAF_NAME_RE.match(leaf) or ".." in leaf:
            fail(f"invalid sandbox leaf {leaf!r}")
        if type(fsize) is not int or fsize <= 0 or not isinstance(fsha, str) or not HEX64_RE.match(fsha):
            fail(f"invalid sandbox file metadata for {fpath}")
        tier_bytes += fsize
        if tier_bytes > 128 * 1024 * 1024:
            fail(f"sandbox {tier_name} tier exceeds 128 MiB")
        act_sz, act_sha = sha256_file(sb_root / canonical_hash / ensure_safe_rel(fpath))
        if act_sz != fsize or act_sha != fsha:
            fail(f"sandbox file integrity mismatch: {fpath}")
        present.add(fpath)
    for req in REQUIRED_SANDBOX_FILES[tier_name]:
        if prefix + req not in present:
            fail(f"sandbox {tier_name} tier missing required asset: {req}")

# Validate plugins index (no supersedes, no microcrab.fixture).
p_root = broot / "plugins"
p_idx_path = p_root / "current.json"
p_idx = json.loads(p_idx_path.read_text(encoding="utf-8"))
if type(p_idx.get("version")) is not int or p_idx.get("version") != 1 or not isinstance(p_idx.get("plugins"), list):
    fail("plugins/current.json invalid")
if len(p_idx["plugins"]) > 64:
    fail("plugins/current.json exceeds 64 entries")
if "supersedes" in p_idx:
    fail("forbidden top-level supersedes in plugins/current.json")
seen_plugin_ids: set[str] = set()
for pentry in p_idx["plugins"]:
    if not isinstance(pentry, dict):
        fail("plugin entry must be an object")
    if "supersedes" in pentry:
        fail("forbidden supersedes field in plugins/current.json")
    pid = pentry.get("id")
    psha = pentry.get("sha256")
    pfile = pentry.get("file")
    penabled = pentry.get("default_enabled")
    if not isinstance(pid, str) or not PLUGIN_ID_RE.match(pid) or pid == "microcrab.fixture":
        fail(f"forbidden or invalid plugin id: {pid!r}")
    if pid in seen_plugin_ids:
        fail(f"duplicate plugin id: {pid}")
    seen_plugin_ids.add(pid)
    if not isinstance(penabled, bool):
        fail(f"invalid default_enabled for {pid}")
    if not isinstance(psha, str) or not HEX64_RE.match(psha) or pfile != f"{pid}/{psha}/plugin.wasm":
        fail(f"invalid plugin entry for {pid}")
    praw = (p_root / ensure_safe_rel(pfile)).read_bytes()
    parse_component_imports(praw)
    if sha256_bytes(praw) != psha:
        fail(f"plugin digest mismatch for {pid}")
if manifest.get("plugins_index_sha256") != sha256_file(p_idx_path)[1] or manifest.get("plugin_count") != len(p_idx["plugins"]):
    fail("manifest plugin metadata mismatch")

# Validate universal.wasm Component and imports.
agent_meta = manifest.get("agent")
if not isinstance(agent_meta, dict) or agent_meta.get("path") != "agents/universal.wasm":
    fail("manifest agent path invalid")
agent_raw = (broot / "agents" / "universal.wasm").read_bytes()
wit_imports = parse_component_imports(agent_raw)
if not any(imp.startswith("microcrab:agent/") for imp in wit_imports):
    fail("agent WASM lacks microcrab:agent/* import")
if (
    agent_meta.get("bytes") != len(agent_raw)
    or agent_meta.get("sha256") != sha256_bytes(agent_raw)
    or agent_meta.get("wit_imports") != wit_imports
):
    fail("manifest agent metadata mismatch")

# 4. Stage read-only runtime tree.
dst_bin = Path("/stage/usr/local/bin/microcrab-server")
shutil.copyfile(server_bin, dst_bin)
os.chmod(dst_bin, 0o755)

pub = Path("/stage/opt/microcrab/public")
for src in sorted(Path("/work/web").rglob("*")):
    if src.is_file():
        rel = src.relative_to("/work/web")
        dst = pub / rel
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src, dst)
        os.chmod(dst, 0o644)

for sub in ("browser-host/split", "plugins"):
    if (pub / sub).exists():
        fail(f"pure Web archive must not pre-populate {sub}")
    src_root = broot / sub
    for src in sorted(src_root.rglob("*")):
        if src.is_file():
            rel = Path(sub) / src.relative_to(src_root)
            dst = pub / rel
            if dst.exists():
                fail(f"Web/runtime-bundle path collision rejected: {rel.as_posix()}")
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(src, dst)
            os.chmod(dst, 0o644)

dst_agent = Path("/stage/opt/microcrab/agents/universal.wasm")
shutil.copyfile(broot / "agents" / "universal.wasm", dst_agent)
os.chmod(dst_agent, 0o644)

for src in sorted((broot / "notices").rglob("*")):
    if src.is_file():
        dst = Path("/stage/opt/microcrab/notices") / src.relative_to(broot / "notices")
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src, dst)
        os.chmod(dst, 0o644)

for name in ("runtime-bundle-manifest.json", "SHA256SUMS.txt"):
    dst = Path("/stage/opt/microcrab/bundle") / name
    shutil.copyfile(broot / name, dst)
    os.chmod(dst, 0o644)

print(f"Verified and staged MicroCrab server={server_stem}, web={web_sha256[:12]}, sandbox={canonical_hash[:12]}, plugins={len(p_idx['plugins'])}")
PY
EOF

FROM ${UBUNTU_IMAGE} AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates libsqlite3-0 curl \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 --system microcrab \
    && useradd --uid 10001 --gid 10001 --system --home-dir /data --no-create-home --shell /usr/sbin/nologin microcrab \
    && mkdir -p /data/.microcrab \
    && chown -R 10001:10001 /data \
    && chmod 0700 /data/.microcrab

COPY --from=assembler --chown=root:root /stage/usr/local/bin/microcrab-server /usr/local/bin/microcrab-server
COPY --from=assembler --chown=root:root /stage/opt/microcrab /opt/microcrab

RUN if ldd /usr/local/bin/microcrab-server | grep -q 'not found'; then \
      ldd /usr/local/bin/microcrab-server >&2; \
      exit 1; \
    fi

USER 10001:10001
WORKDIR /data

EXPOSE 4096
VOLUME ["/data"]

HEALTHCHECK --interval=30s --timeout=5s --start-period=15s --retries=3 \
  CMD ["curl", "-fsS", "--max-time", "5", "http://127.0.0.1:4096/api/v1/health"]

ENTRYPOINT ["/usr/local/bin/microcrab-server"]
CMD ["--managed", "--listen", "0.0.0.0:4096", "--data-dir", "/data/.microcrab", "--frontend-dir", "/opt/microcrab/public", "--agent", "/opt/microcrab/agents/universal.wasm"]
