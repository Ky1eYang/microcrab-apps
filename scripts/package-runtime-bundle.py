#!/usr/bin/env python3
"""Stage, safely extract, and verify the companion MicroCrab runtime bundle (261230-14).

Packages allowlisted split Browser Sandbox (schema 2, installation.mjs parity),
verified Agent WASM Component (real binary section framing + import-section parsing),
allowlisted client plugins (no microcrab.fixture, no supersedes), required license/notice
files, runtime-bundle-manifest.json, and SHA256SUMS.txt.
Never modifies the standalone 2-file pure Web release job.
"""

from __future__ import annotations

import argparse
import gzip
import hashlib
import json
import os
import re
import shutil
import sys
import tarfile
import tempfile
from pathlib import Path

COMPONENT_MAGIC = b"\x00asm\x0d\x00\x01\x00"
HEX64_RE = re.compile(r"\A[0-9a-f]{64}\Z")
LEAF_NAME_RE = re.compile(r"\A[a-zA-Z0-9_-][a-zA-Z0-9_.-]*[a-zA-Z0-9_-]\Z")
PLUGIN_ID_RE = re.compile(r"\A[a-z0-9][a-z0-9._-]{0,127}\Z")
MANIFEST_LIMIT = 64 * 1024
TIER_TOTAL_LIMIT = 128 * 1024 * 1024
MAX_ARCHIVE_MEMBER_BYTES = 128 * 1024 * 1024
MAX_ARCHIVE_TOTAL_BYTES = 512 * 1024 * 1024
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
TIER_PREFIX = {"light": "light/", "python": "pyodide/"}


class BundleError(RuntimeError):
    pass


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> tuple[int, str]:
    h = hashlib.sha256()
    total = 0
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            total += len(chunk)
            h.update(chunk)
    return total, h.hexdigest()


def ensure_safe_rel(rel: str) -> Path:
    if (
        not rel
        or "\x00" in rel
        or any(ord(ch) < 32 for ch in rel)
        or rel.startswith("/")
        or "\\" in rel
        or ":" in rel
    ):
        raise BundleError(f"unsafe relative path: {rel!r}")
    p = Path(rel)
    if p.is_absolute() or any(part in ("", ".", "..") for part in p.parts):
        raise BundleError(f"path traversal rejected: {rel!r}")
    for part in p.parts:
        if part in FORBIDDEN_NAMES or part.endswith(FORBIDDEN_SUFFIXES):
            raise BundleError(f"forbidden private/config file in bundle: {rel!r}")
    return p


def ensure_ordinary_chain(root: Path, rel: Path, label: str) -> Path:
    if not root.is_dir() or root.is_symlink():
        raise BundleError(f"expected ordinary root directory for {label}: {root}")
    cur = root
    for idx, part in enumerate(rel.parts):
        cur = cur / part
        if cur.is_symlink():
            raise BundleError(f"symlink rejected for {label}: {cur}")
        if idx < len(rel.parts) - 1:
            if not cur.is_dir():
                raise BundleError(f"missing parent directory for {label}: {cur}")
        elif not cur.is_file():
            raise BundleError(f"expected ordinary file for {label}: {cur}")
    return cur


def ensure_ordinary_file(path: Path, label: str) -> None:
    if path.is_symlink() or not path.is_file():
        raise BundleError(f"expected ordinary file for {label}: {path}")


def _read_u32_leb(data: bytes, pos: int, end: int | None = None) -> tuple[int, int]:
    limit = len(data) if end is None else end
    result = 0
    shift = 0
    while True:
        if pos >= limit or shift >= 35:
            raise BundleError("truncated or malformed LEB128 integer in WASM Component")
        byte = data[pos]
        pos += 1
        result |= (byte & 0x7F) << shift
        if (byte & 0x80) == 0:
            if result > 0xFFFFFFFF:
                raise BundleError("u32 overflow in WASM Component")
            return result, pos
        shift += 7


def _read_component_name(data: bytes, pos: int, end: int) -> tuple[str, int]:
    if pos >= end:
        raise BundleError("truncated import name tag in WASM Component")
    tag = data[pos]
    pos += 1
    if tag not in (0x00, 0x01):
        raise BundleError(f"invalid import name discriminator in WASM Component: {tag}")
    nlen, pos = _read_u32_leb(data, pos, end)
    if pos + nlen > end:
        raise BundleError("truncated import name bytes in WASM Component")
    try:
        name = data[pos : pos + nlen].decode("utf-8")
    except UnicodeDecodeError as err:
        raise BundleError("invalid UTF-8 import name in WASM Component") from err
    return name, pos + nlen


def _read_s33_nonneg(data: bytes, pos: int, end: int) -> tuple[int, int]:
    result = 0
    shift = 0
    while True:
        if pos >= end or shift >= 35:
            raise BundleError("truncated or malformed s33 integer in WASM Component")
        byte = data[pos]
        pos += 1
        result |= (byte & 0x7F) << shift
        shift += 7
        if (byte & 0x80) == 0:
            if (byte & 0x40) != 0:
                result -= 1 << shift
            if result < 0 or result > 0xFFFFFFFF:
                raise BundleError("invalid s33 type index in WASM Component")
            return result, pos


def parse_component_imports(wasm_bytes: bytes) -> list[str]:
    """Validate Component binary section framing and extract names from Import section (id=10)."""
    if len(wasm_bytes) < 8 or wasm_bytes[:8] != COMPONENT_MAGIC:
        raise BundleError("WASM artifact is not a valid Component binary")
    pos = 8
    total = len(wasm_bytes)
    imports: set[str] = set()
    while pos < total:
        sec_id = wasm_bytes[pos]
        pos += 1
        sec_len, pos = _read_u32_leb(wasm_bytes, pos)
        sec_end = pos + sec_len
        if sec_end > total:
            raise BundleError(f"truncated section (id={sec_id}) in WASM Component")
        if sec_id == 10:  # Component Model Import section
            sp = pos
            count, sp = _read_u32_leb(wasm_bytes, sp, sec_end)
            for _ in range(count):
                name, sp = _read_component_name(wasm_bytes, sp, sec_end)
                if sp >= sec_end:
                    raise BundleError("truncated import extern descriptor in WASM Component")
                kind = wasm_bytes[sp]
                sp += 1
                if kind == 0x00:  # core module
                    if sp >= sec_end:
                        raise BundleError("truncated core module extern desc")
                    sub = wasm_bytes[sp]
                    sp += 1
                    if sub != 0x11:
                        raise BundleError(f"unsupported core extern sort {sub:#x} in WASM Component")
                    _, sp = _read_u32_leb(wasm_bytes, sp, sec_end)
                elif kind in (0x01, 0x04, 0x05):  # func, component, instance
                    _, sp = _read_u32_leb(wasm_bytes, sp, sec_end)
                elif kind == 0x02:  # value valtype
                    if sp >= sec_end:
                        raise BundleError("truncated value extern descriptor in WASM Component")
                    vb = wasm_bytes[sp]
                    if (vb & 0x80) == 0 and (0x73 <= vb <= 0x7F or vb == 0x64):
                        sp += 1  # primitive valtype (incl. error-context)
                    else:
                        _, sp = _read_s33_nonneg(wasm_bytes, sp, sec_end)
                elif kind == 0x03:  # type bound
                    if sp >= sec_end:
                        raise BundleError("truncated type extern bound in WASM Component")
                    bound = wasm_bytes[sp]
                    sp += 1
                    if bound == 0x00:  # eq
                        _, sp = _read_u32_leb(wasm_bytes, sp, sec_end)
                    elif bound == 0x01:  # sub resource
                        pass
                    else:
                        raise BundleError(f"unsupported type extern bound {bound:#x} in WASM Component")
                else:
                    raise BundleError(f"unsupported import extern kind {kind:#x} in WASM Component")
                if sp > sec_end:
                    raise BundleError("import entry overran section 10 boundary")
                imports.add(name)
            if sp != sec_end:
                raise BundleError("trailing unparsed bytes in Component import section")
        pos = sec_end
    return sorted(imports)


def validate_component_framing(wasm_bytes: bytes, label: str) -> list[str]:
    try:
        return parse_component_imports(wasm_bytes)
    except BundleError as err:
        raise BundleError(f"{label}: {err}") from err


def copy_file(src: Path, dst: Path) -> tuple[int, str]:
    ensure_ordinary_file(src, str(src))
    dst.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(src, dst)
    os.chmod(dst, 0o644)
    return sha256_file(dst)


def walk_files(root: Path) -> list[Path]:
    if not root.is_dir() or root.is_symlink():
        raise BundleError(f"expected ordinary directory: {root}")
    out: list[Path] = []
    for dirpath, dirnames, filenames in os.walk(root, followlinks=False):
        dp = Path(dirpath)
        for d in dirnames:
            if (dp / d).is_symlink():
                raise BundleError(f"symlink directory forbidden: {dp / d}")
            if d in FORBIDDEN_NAMES:
                raise BundleError(f"forbidden directory in input: {dp / d}")
        for name in filenames:
            fp = dp / name
            if fp.is_symlink():
                raise BundleError(f"symlink file forbidden: {fp}")
            if name in FORBIDDEN_NAMES or name.endswith(FORBIDDEN_SUFFIXES):
                raise BundleError(f"forbidden private/config file in input: {fp}")
            out.append(fp)
    out.sort()
    return out


def validate_sandbox(sandbox_dir: Path) -> tuple[str, list[tuple[str, Path]]]:
    cur_path = ensure_ordinary_chain(sandbox_dir, Path("current.json"), "sandbox current.json")
    cur_raw = cur_path.read_bytes()
    if len(cur_raw) > MANIFEST_LIMIT:
        raise BundleError("sandbox current.json exceeds 64 KiB limit")
    try:
        cur = json.loads(cur_raw.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as err:
        raise BundleError(f"sandbox current.json malformed: {err}") from err

    if (
        not isinstance(cur, dict)
        or type(cur.get("schema")) is not int
        or cur.get("schema") != 2
        or cur.get("kind") != "browser-host"
    ):
        raise BundleError("sandbox current.json must declare schema=2 and kind='browser-host'")
    h = cur.get("hash")
    tiers = cur.get("tiers")
    if not isinstance(h, str) or not HEX64_RE.match(h) or not isinstance(tiers, dict):
        raise BundleError("sandbox current.json missing valid hash or tiers object")
    light_hash = tiers.get("light")
    python_hash = tiers.get("python")
    if (
        not isinstance(light_hash, str)
        or not HEX64_RE.match(light_hash)
        or not isinstance(python_hash, str)
        or not HEX64_RE.match(python_hash)
    ):
        raise BundleError("sandbox current.json tiers must contain 64-hex light and python digests")
    canonical_id = json.dumps({"light": light_hash, "python": python_hash}, separators=(",", ":"))
    if sha256_bytes(canonical_id.encode("utf-8")) != h:
        raise BundleError("sandbox current.json hash does not match canonical tiers digest")

    tier_dir = sandbox_dir / h
    if not tier_dir.is_dir() or tier_dir.is_symlink():
        raise BundleError(f"sandbox tier directory missing or symlinked: {h}")

    staged: list[tuple[str, Path]] = [("browser-host/split/current.json", cur_path)]
    seen_bundle: set[str] = {"browser-host/split/current.json"}
    for tier_name in ("light", "python"):
        manifest_path = ensure_ordinary_chain(
            sandbox_dir, Path(h) / f"{tier_name}.json", f"sandbox {tier_name}.json"
        )
        m_raw = manifest_path.read_bytes()
        if len(m_raw) > MANIFEST_LIMIT:
            raise BundleError(f"sandbox {tier_name}.json exceeds 64 KiB limit")
        if sha256_bytes(m_raw) != tiers[tier_name]:
            raise BundleError(f"sandbox {tier_name}.json SHA-256 does not match tiers.{tier_name}")
        try:
            data = json.loads(m_raw.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError) as err:
            raise BundleError(f"sandbox {tier_name}.json malformed: {err}") from err
        files = data.get("files") if isinstance(data, dict) else None
        if (
            not isinstance(data, dict)
            or type(data.get("schema")) is not int
            or data.get("schema") != 2
            or data.get("tier") != tier_name
            or not isinstance(files, list)
            or not files
            or len(files) > 32
        ):
            raise BundleError(f"unexpected {tier_name}.json manifest structure")
        prefix = TIER_PREFIX[tier_name]
        seen_paths: set[str] = set()
        present_names: set[str] = set()
        total_size = 0
        for rec in files:
            if not isinstance(rec, dict):
                raise BundleError(f"sandbox {tier_name}.json file record must be an object")
            rel_name = rec.get("path")
            expected_size = rec.get("size")
            expected_sha = rec.get("sha256")
            if (
                not isinstance(rel_name, str)
                or not rel_name.startswith(prefix)
                or not LEAF_NAME_RE.match(rel_name[len(prefix) :])
                or rel_name.lower() in seen_paths
                or not isinstance(expected_size, int)
                or isinstance(expected_size, bool)
                or expected_size <= 0
                or not isinstance(expected_sha, str)
                or not HEX64_RE.match(expected_sha)
            ):
                raise BundleError(f"unsafe {tier_name} asset record: {rec!r}")
            total_size += expected_size
            if total_size > TIER_TOTAL_LIMIT:
                raise BundleError(f"sandbox {tier_name} tier exceeds 128 MiB limit")
            seen_paths.add(rel_name.lower())
            present_names.add(rel_name)
            safe_rel = ensure_safe_rel(rel_name)
            src = ensure_ordinary_chain(tier_dir, safe_rel, f"sandbox {rel_name}")
            actual_size, actual_sha = sha256_file(src)
            if actual_size != expected_size or actual_sha != expected_sha:
                raise BundleError(
                    f"sandbox integrity mismatch for {rel_name}: expected ({expected_size}, {expected_sha}), got ({actual_size}, {actual_sha})"
                )
            bundle_rel = f"browser-host/split/{h}/{safe_rel.as_posix()}"
            if bundle_rel not in seen_bundle:
                staged.append((bundle_rel, src))
                seen_bundle.add(bundle_rel)
        for req in REQUIRED_SANDBOX_FILES[tier_name]:
            if prefix + req not in present_names:
                raise BundleError(f"sandbox {tier_name} tier missing required asset: {req}")
        rel_m = f"browser-host/split/{h}/{tier_name}.json"
        staged.append((rel_m, manifest_path))
        seen_bundle.add(rel_m)
    return h, staged


def validate_plugins(
    plugins_dir: Path,
    allowlist: set[str] | None,
) -> tuple[list[dict], list[tuple[str, Path]]]:
    idx_path = ensure_ordinary_chain(plugins_dir, Path("current.json"), "plugins current.json")
    try:
        idx = json.loads(idx_path.read_text(encoding="utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as err:
        raise BundleError(f"plugins current.json malformed: {err}") from err
    if (
        not isinstance(idx, dict)
        or type(idx.get("version")) is not int
        or idx.get("version") != 1
        or not isinstance(idx.get("plugins"), list)
    ):
        raise BundleError("plugins current.json must have version=1 and plugins array")
    if "supersedes" in idx:
        raise BundleError("forbidden top-level 'supersedes' field in plugins current.json")
    plugins = idx["plugins"]
    if len(plugins) > 64:
        raise BundleError("plugins current.json exceeds 64 entries")
    seen_ids: set[str] = set()
    staged: list[tuple[str, Path]] = []
    sanitized: list[dict] = []
    for entry in plugins:
        if not isinstance(entry, dict):
            raise BundleError("plugin entry must be an object")
        if "supersedes" in entry:
            raise BundleError("forbidden 'supersedes' field in plugins current.json")
        pid = entry.get("id")
        sha = entry.get("sha256")
        file_rel = entry.get("file")
        enabled = entry.get("default_enabled")
        if not isinstance(pid, str) or not PLUGIN_ID_RE.match(pid):
            raise BundleError(f"invalid plugin id: {pid!r}")
        if pid == "microcrab.fixture":
            raise BundleError("forbidden test fixture 'microcrab.fixture' in runtime bundle")
        if allowlist is not None and pid not in allowlist:
            continue
        if pid in seen_ids:
            raise BundleError(f"duplicate plugin id: {pid}")
        seen_ids.add(pid)
        if not isinstance(sha, str) or not HEX64_RE.match(sha):
            raise BundleError(f"invalid plugin sha256 for {pid}")
        if not isinstance(enabled, bool):
            raise BundleError(f"invalid default_enabled for {pid}")
        expected_file = f"{pid}/{sha}/plugin.wasm"
        if file_rel != expected_file:
            raise BundleError(f"invalid plugin path for {pid}: {file_rel!r}")
        src = ensure_ordinary_chain(plugins_dir, ensure_safe_rel(file_rel), f"plugin {pid}")
        raw = src.read_bytes()
        validate_component_framing(raw, f"plugin {pid}")
        actual_sha = sha256_bytes(raw)
        if actual_sha != sha:
            raise BundleError(f"plugin {pid} sha256 mismatch: expected {sha}, got {actual_sha}")
        sanitized.append(
            {
                "id": pid,
                "file": expected_file,
                "sha256": sha,
                "default_enabled": enabled,
            }
        )
        staged.append((f"plugins/{expected_file}", src))
    if allowlist is not None:
        missing = sorted(allowlist - seen_ids)
        if missing:
            raise BundleError(f"allowlisted plugins missing from source index: {missing}")
    sanitized.sort(key=lambda r: r["id"])
    return sanitized, staged


def write_deterministic_tar_gz(stage_dir: Path, archive_path: Path) -> tuple[int, str]:
    archive_path.parent.mkdir(parents=True, exist_ok=True)
    with archive_path.open("wb") as raw_out:
        with gzip.GzipFile(filename="", mode="wb", fileobj=raw_out, mtime=0) as gz:
            with tarfile.open(fileobj=gz, mode="w", format=tarfile.PAX_FORMAT) as tf:
                for fp in walk_files(stage_dir):
                    rel = fp.relative_to(stage_dir).as_posix()
                    info = tarfile.TarInfo(name=rel)
                    st = fp.stat()
                    info.size = st.st_size
                    info.mode = 0o644
                    info.uid = 0
                    info.gid = 0
                    info.uname = ""
                    info.gname = ""
                    info.mtime = 0
                    with fp.open("rb") as f:
                        tf.addfile(info, f)
    return sha256_file(archive_path)


def safe_extract_tar(archive_path: Path, dest_dir: Path) -> None:
    ensure_ordinary_file(archive_path, "archive")
    if dest_dir.is_symlink():
        raise BundleError(f"destination directory cannot be a symlink: {dest_dir}")
    dest_dir.mkdir(parents=True, exist_ok=True)
    seen_lower: set[str] = set()
    total_bytes = 0
    with tarfile.open(archive_path, mode="r:gz") as tf:
        for member in tf.getmembers():
            if member.isdir():
                safe_name = member.name.rstrip("/")
                if safe_name and safe_name != ".":
                    ensure_safe_rel(safe_name)
                continue
            if not member.isfile():
                raise BundleError(f"non-regular archive entry rejected: {member.name!r}")
            norm_name = member.name.removeprefix("./")
            safe = ensure_safe_rel(norm_name)
            key = safe.as_posix().lower()
            if key in seen_lower:
                raise BundleError(f"duplicate archive entry rejected: {member.name!r}")
            seen_lower.add(key)
            if member.size < 0 or member.size > MAX_ARCHIVE_MEMBER_BYTES:
                raise BundleError(f"archive member exceeds size limit: {member.name!r}")
            if total_bytes + member.size > MAX_ARCHIVE_TOTAL_BYTES:
                raise BundleError("archive exceeds cumulative extracted size limit")
            cur = dest_dir
            for part in safe.parts[:-1]:
                cur = cur / part
                if cur.is_symlink():
                    raise BundleError(f"symlink directory in destination rejected: {cur}")
            dst = dest_dir / safe
            if dst.is_symlink():
                raise BundleError(f"symlink file in destination rejected: {dst}")
            dst.parent.mkdir(parents=True, exist_ok=True)
            extracted = tf.extractfile(member)
            if extracted is None:
                raise BundleError(f"unreadable archive entry: {member.name!r}")
            with extracted:
                data = extracted.read(MAX_ARCHIVE_MEMBER_BYTES + 1)
            if len(data) > MAX_ARCHIVE_MEMBER_BYTES:
                raise BundleError(f"archive member expanded beyond size limit: {member.name!r}")
            total_bytes += len(data)
            if total_bytes > MAX_ARCHIVE_TOTAL_BYTES:
                raise BundleError("archive expanded beyond cumulative extracted size limit")
            dst.write_bytes(data)


def stage_bundle(args: argparse.Namespace) -> None:
    out_dir = Path(args.out_dir).resolve()
    if out_dir.exists():
        raise BundleError(f"output directory already exists (refusing overwrite): {out_dir}")
    if args.plugin_allowlist is None:
        allowlist = None
    else:
        parsed = {s.strip() for s in args.plugin_allowlist.split(",") if s.strip()}
        if not parsed:
            raise BundleError("--plugin-allowlist cannot be empty/whitespace")
        if "microcrab.fixture" in parsed:
            raise BundleError("microcrab.fixture cannot be allowlisted in runtime bundle")
        allowlist = parsed

    sandbox_hash, sandbox_files = validate_sandbox(Path(args.sandbox_dir).resolve())

    agent_path = Path(args.agent_wasm).resolve()
    ensure_ordinary_file(agent_path, "agent WASM")
    agent_bytes = agent_path.read_bytes()
    wit_imports = validate_component_framing(agent_bytes, "agent WASM")
    if not any(imp.startswith("microcrab:agent/") for imp in wit_imports):
        raise BundleError("agent WASM lacks any versioned microcrab:agent/* WIT import")

    plugin_entries, plugin_files = validate_plugins(Path(args.plugins_dir).resolve(), allowlist)

    licenses_dir = Path(args.licenses_dir).resolve()
    license_files = walk_files(licenses_dir)
    if not license_files:
        raise BundleError("licenses directory is empty; redistribution notices are required")

    if not HEX64_RE.match(args.web_sha256):
        raise BundleError("--web-sha256 must be a lowercase 64-hex SHA-256")

    out_dir.mkdir(parents=True, exist_ok=False)
    manifest_files: list[dict] = []

    for rel, src in sandbox_files:
        sz, digest = copy_file(src, out_dir / ensure_safe_rel(rel))
        manifest_files.append({"path": rel, "bytes": sz, "sha256": digest})

    agent_rel = "agents/universal.wasm"
    agent_sz, agent_sha = copy_file(agent_path, out_dir / agent_rel)
    manifest_files.append({"path": agent_rel, "bytes": agent_sz, "sha256": agent_sha})

    plugins_index_bytes = (
        json.dumps({"version": 1, "plugins": plugin_entries}, indent=2, sort_keys=True) + "\n"
    ).encode("utf-8")
    idx_dst = out_dir / "plugins" / "current.json"
    idx_dst.parent.mkdir(parents=True, exist_ok=True)
    idx_dst.write_bytes(plugins_index_bytes)
    manifest_files.append(
        {
            "path": "plugins/current.json",
            "bytes": len(plugins_index_bytes),
            "sha256": sha256_bytes(plugins_index_bytes),
        }
    )
    for rel, src in plugin_files:
        sz, digest = copy_file(src, out_dir / ensure_safe_rel(rel))
        manifest_files.append({"path": rel, "bytes": sz, "sha256": digest})

    for fp in license_files:
        rel_l = f"notices/{fp.relative_to(licenses_dir).as_posix()}"
        sz, digest = copy_file(fp, out_dir / ensure_safe_rel(rel_l))
        manifest_files.append({"path": rel_l, "bytes": sz, "sha256": digest})

    manifest_files.sort(key=lambda r: r["path"])
    manifest = {
        "schema": 1,
        "kind": "microcrab-runtime-bundle",
        "bundle_version": args.bundle_version,
        "server_compat": args.server_compat,
        "web_frontend_sha256": args.web_sha256,
        "host_browser_version": args.host_browser_version,
        "sandbox_hash": sandbox_hash,
        "agent": {
            "path": agent_rel,
            "version": args.agent_version,
            "bytes": agent_sz,
            "sha256": agent_sha,
            "wit_imports": wit_imports,
        },
        "plugins_index_sha256": sha256_bytes(plugins_index_bytes),
        "plugin_count": len(plugin_entries),
        "files": manifest_files,
    }
    manifest_bytes = (json.dumps(manifest, indent=2, sort_keys=True) + "\n").encode("utf-8")
    (out_dir / "runtime-bundle-manifest.json").write_bytes(manifest_bytes)

    sum_lines = [f"{r['sha256']}  {r['path']}" for r in manifest_files]
    sum_lines.append(f"{sha256_bytes(manifest_bytes)}  runtime-bundle-manifest.json")
    sum_lines.sort(key=lambda line: line.split("  ", 1)[1])
    (out_dir / "SHA256SUMS.txt").write_text("\n".join(sum_lines) + "\n", encoding="utf-8")

    if args.archive:
        arch = Path(args.archive).resolve()
        if arch.exists():
            raise BundleError(f"archive already exists (refusing overwrite): {arch}")
        arch_sz, arch_sha = write_deterministic_tar_gz(out_dir, arch)
        print(f"Created runtime bundle archive: {arch} ({arch_sz} bytes, sha256={arch_sha})")
    print(f"Staged runtime bundle: {out_dir} ({len(manifest_files)} files)")


def verify_dir(root: Path) -> None:
    manifest_path = ensure_ordinary_chain(
        root, Path("runtime-bundle-manifest.json"), "runtime-bundle-manifest.json"
    )
    sums_path = ensure_ordinary_chain(root, Path("SHA256SUMS.txt"), "SHA256SUMS.txt")
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as err:
        raise BundleError(f"runtime-bundle-manifest.json malformed: {err}") from err
    if (
        not isinstance(manifest, dict)
        or type(manifest.get("schema")) is not int
        or manifest.get("schema") != 1
        or manifest.get("kind") != "microcrab-runtime-bundle"
    ):
        raise BundleError("unsupported runtime bundle manifest schema/kind")
    web_sha = manifest.get("web_frontend_sha256")
    if not isinstance(web_sha, str) or not HEX64_RE.match(web_sha):
        raise BundleError("manifest web_frontend_sha256 invalid")
    entries = manifest.get("files")
    if not isinstance(entries, list) or not entries:
        raise BundleError("manifest files list missing or empty")

    expected_paths: dict[str, tuple[int, str]] = {}
    for item in entries:
        if not isinstance(item, dict) or not {"path", "bytes", "sha256"}.issubset(item.keys()):
            raise BundleError(f"invalid manifest entry: {item!r}")
        rel = ensure_safe_rel(item["path"]).as_posix()
        if rel in expected_paths:
            raise BundleError(f"duplicate manifest entry path: {rel!r}")
        sz = item["bytes"]
        sha = item["sha256"]
        if (
            not isinstance(sz, int)
            or isinstance(sz, bool)
            or sz < 0
            or not isinstance(sha, str)
            or not HEX64_RE.match(sha)
        ):
            raise BundleError(f"invalid manifest entry: {item!r}")
        expected_paths[rel] = (sz, sha)

    actual_files = {fp.relative_to(root).as_posix() for fp in walk_files(root)}
    meta_files = {"runtime-bundle-manifest.json", "SHA256SUMS.txt"}
    if actual_files - meta_files != set(expected_paths.keys()):
        extra = sorted((actual_files - meta_files) - set(expected_paths.keys()))
        missing = sorted(set(expected_paths.keys()) - (actual_files - meta_files))
        raise BundleError(f"bundle file set mismatch: extra={extra}, missing={missing}")

    for rel, (exp_sz, exp_sha) in sorted(expected_paths.items()):
        act_sz, act_sha = sha256_file(root / rel)
        if act_sz != exp_sz or act_sha != exp_sha:
            raise BundleError(f"file integrity mismatch for {rel}")

    if not any(rel.startswith("notices/") for rel in expected_paths):
        raise BundleError("runtime bundle lacks notices/ license files")

    sandbox_hash, _ = validate_sandbox(root / "browser-host" / "split")
    if manifest.get("sandbox_hash") != sandbox_hash:
        raise BundleError("manifest sandbox_hash does not match verified sandbox")

    agent_meta = manifest.get("agent")
    if not isinstance(agent_meta, dict) or not isinstance(agent_meta.get("path"), str):
        raise BundleError("manifest agent section missing")
    agent_rel = ensure_safe_rel(agent_meta["path"]).as_posix()
    if agent_rel != "agents/universal.wasm" or agent_rel not in expected_paths:
        raise BundleError(f"manifest agent path invalid: {agent_rel!r}")
    agent_bytes = (root / agent_rel).read_bytes()
    wit_imports = validate_component_framing(agent_bytes, "agent WASM")
    if not any(imp.startswith("microcrab:agent/") for imp in wit_imports):
        raise BundleError("agent WASM lacks microcrab:agent/* WIT import")
    if (
        agent_meta.get("bytes") != len(agent_bytes)
        or agent_meta.get("sha256") != sha256_bytes(agent_bytes)
        or agent_meta.get("wit_imports") != wit_imports
    ):
        raise BundleError("manifest agent metadata does not match verified agent bytes/imports")

    plugin_entries, _ = validate_plugins(root / "plugins", None)
    plugins_idx_sha = sha256_file(root / "plugins" / "current.json")[1]
    if manifest.get("plugins_index_sha256") != plugins_idx_sha:
        raise BundleError("manifest plugins_index_sha256 does not match plugins/current.json")
    if manifest.get("plugin_count") != len(plugin_entries):
        raise BundleError("manifest plugin_count does not match verified plugins")

    sums_map: dict[str, str] = {}
    try:
        sums_text = sums_path.read_text(encoding="utf-8")
    except UnicodeDecodeError as err:
        raise BundleError(f"SHA256SUMS.txt is not valid UTF-8: {err}") from err
    for line in sums_text.splitlines():
        if "  " not in line:
            raise BundleError(f"malformed SHA256SUMS.txt line: {line!r}")
        digest, rel = line.split("  ", 1)
        ensure_safe_rel(rel)
        if not HEX64_RE.match(digest):
            raise BundleError(f"invalid digest in SHA256SUMS.txt for {rel!r}")
        if rel in sums_map:
            raise BundleError(f"duplicate entry in SHA256SUMS.txt: {rel!r}")
        sums_map[rel] = digest
    expected_sums = {rel: sha for rel, (_, sha) in expected_paths.items()}
    expected_sums["runtime-bundle-manifest.json"] = sha256_file(manifest_path)[1]
    if sums_map != expected_sums:
        raise BundleError("SHA256SUMS.txt does not match verified bundle files")


def verify_bundle(target: str) -> None:
    p = Path(target).resolve()
    if p.is_dir():
        verify_dir(p)
        print(f"Verified runtime bundle directory: {p}")
        return
    ensure_ordinary_file(p, "runtime bundle archive")
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        safe_extract_tar(p, root)
        verify_dir(root)
    print(f"Verified runtime bundle archive: {p}")


def main() -> int:
    parser = argparse.ArgumentParser(description="Stage, extract, or verify MicroCrab runtime bundle")
    sub = parser.add_subparsers(dest="cmd", required=True)

    sp = sub.add_parser("stage")
    sp.add_argument("--out-dir", required=True)
    sp.add_argument("--archive", default="")
    sp.add_argument("--sandbox-dir", required=True)
    sp.add_argument("--agent-wasm", required=True)
    sp.add_argument("--plugins-dir", required=True)
    sp.add_argument("--licenses-dir", required=True)
    sp.add_argument("--bundle-version", required=True)
    sp.add_argument("--server-compat", required=True)
    sp.add_argument("--web-sha256", required=True)
    sp.add_argument("--agent-version", required=True)
    sp.add_argument("--host-browser-version", required=True)
    sp.add_argument("--plugin-allowlist", default=None)

    vp = sub.add_parser("verify")
    vp.add_argument("target")

    ep = sub.add_parser("extract")
    ep.add_argument("archive")
    ep.add_argument("dest")

    args = parser.parse_args()
    try:
        if args.cmd == "stage":
            stage_bundle(args)
        elif args.cmd == "extract":
            safe_extract_tar(Path(args.archive).resolve(), Path(args.dest).resolve())
            print(f"Safely extracted archive to: {args.dest}")
        else:
            verify_bundle(args.target)
    except BundleError as err:
        print(f"ERROR: {err}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
