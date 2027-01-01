#!/usr/bin/env python3
"""Self-tests for scripts/package-runtime-bundle.py (261230-14)."""

from __future__ import annotations

import hashlib
import io
import json
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent / "package-runtime-bundle.py"
COMP = b"\x00asm\x0d\x00\x01\x00"


def uleb(n: int) -> bytes:
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        if n:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)


def make_component(imports: list[str], exports: list[str] | None = None) -> bytes:
    buf = bytearray(COMP)
    if imports:
        sec = bytearray(uleb(len(imports)))
        for name in imports:
            raw = name.encode("utf-8")
            sec.append(0x00)  # plain name tag
            sec.extend(uleb(len(raw)))
            sec.extend(raw)
            sec.append(0x01)  # func extern kind
            sec.extend(uleb(0))  # type index 0
        buf.append(10)  # Component Model import section
        buf.extend(uleb(len(sec)))
        buf.extend(sec)
    if exports:
        sec = bytearray()
        for name in exports:
            sec.extend(name.encode("utf-8"))
        buf.append(11)  # Export section
        buf.extend(uleb(len(sec)))
        buf.extend(sec)
    return bytes(buf)


FAKE_AGENT = make_component(["microcrab:agent/runtime@0.13.3", "microcrab:auxiliary/vault@0.12.1"])
FAKE_PLUGIN = make_component(["microcrab:client-plugin/view-types@0.4.0"])


def sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def run_cli(*args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(SCRIPT), *args],
        text=True,
        capture_output=True,
        check=False,
    )


def write_tier(tier_dir: Path, tier: str, prefix: str, names: tuple[str, ...]) -> str:
    files = []
    for name in names:
        data = f"{tier}-{name}".encode("utf-8")
        dst = tier_dir / prefix / name
        dst.parent.mkdir(parents=True, exist_ok=True)
        dst.write_bytes(data)
        files.append({"path": f"{prefix}{name}", "size": len(data), "sha256": sha(data)})
    raw = json.dumps({"schema": 2, "tier": tier, "files": files}, indent=2).encode("utf-8")
    (tier_dir / f"{tier}.json").write_bytes(raw)
    return sha(raw)


def build_inputs(root: Path) -> dict[str, Path]:
    sandbox = root / "sandbox"
    tmp_tier = root / "_tmp_tier"
    light_hash = write_tier(
        tmp_tier, "light", "light/", ("shell.wasm", "shell.mjs", "shell-worker.mjs", "realm.html")
    )
    python_hash = write_tier(
        tmp_tier,
        "python",
        "pyodide/",
        (
            "python.mjs",
            "python-worker.mjs",
            "pyodide.mjs",
            "pyodide.asm.js",
            "pyodide.asm.wasm",
            "python_stdlib.zip",
            "pyodide-lock.json",
        ),
    )
    canonical = json.dumps({"light": light_hash, "python": python_hash}, separators=(",", ":"))
    h = sha(canonical.encode("utf-8"))
    sandbox.mkdir(parents=True, exist_ok=True)
    tier = sandbox / h
    tmp_tier.rename(tier)
    (sandbox / "current.json").write_text(
        json.dumps(
            {
                "schema": 2,
                "kind": "browser-host",
                "hash": h,
                "tiers": {"light": light_hash, "python": python_hash},
            }
        ),
        encoding="utf-8",
    )

    agent = root / "universal.wasm"
    agent.write_bytes(FAKE_AGENT)

    plugins = root / "plugins"
    p_sha = sha(FAKE_PLUGIN)
    p_rel = f"microcrab.variables-injector/{p_sha}/plugin.wasm"
    (plugins / p_rel).parent.mkdir(parents=True)
    (plugins / p_rel).write_bytes(FAKE_PLUGIN)
    (plugins / "current.json").write_text(
        json.dumps(
            {
                "version": 1,
                "plugins": [
                    {
                        "id": "microcrab.variables-injector",
                        "file": p_rel,
                        "sha256": p_sha,
                        "default_enabled": True,
                    }
                ],
            }
        ),
        encoding="utf-8",
    )

    notices = root / "notices"
    notices.mkdir()
    (notices / "LICENSE").write_text("MIT\n", encoding="utf-8")

    return {"sandbox": sandbox, "agent": agent, "plugins": plugins, "notices": notices, "tier": tier}


def main() -> int:
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        inp = build_inputs(root)
        out = root / "staged"
        archive = root / "runtime.tar.gz"
        web_sha = sha(b"web")
        base = [
            "--sandbox-dir", str(inp["sandbox"]),
            "--agent-wasm", str(inp["agent"]),
            "--plugins-dir", str(inp["plugins"]),
            "--licenses-dir", str(inp["notices"]),
            "--bundle-version", "0.1.0-test",
            "--server-compat", ">=0.9.9",
            "--web-sha256", web_sha,
            "--agent-version", "0.6.22",
            "--host-browser-version", "0.6.23",
        ]

        ok = run_cli("stage", "--out-dir", str(out), "--archive", str(archive), "--plugin-allowlist", "microcrab.variables-injector", *base)
        assert ok.returncode == 0, ok.stderr
        assert run_cli("verify", str(out)).returncode == 0
        assert run_cli("verify", str(archive)).returncode == 0
        manifest = json.loads((out / "runtime-bundle-manifest.json").read_text(encoding="utf-8"))
        assert manifest["agent"]["wit_imports"] == [
            "microcrab:agent/runtime@0.13.3",
            "microcrab:auxiliary/vault@0.12.1",
        ]

        def expect_fail(name: str, args: list[str], needle: str) -> None:
            r = run_cli(*args)
            assert r.returncode != 0 and needle in r.stderr, f"{name}: rc={r.returncode} stderr={r.stderr!r}"

        # 1. Core module rejected.
        core = root / "core.wasm"
        core.write_bytes(b"\x00asm\x01\x00\x00\x00")
        expect_fail("core", ["stage", "--out-dir", str(root / "n1"), *base[:3], str(core), *base[4:]], "Component")

        # 2. Export-only WASM with microcrab:agent string rejected (must be in Import section).
        exp_only = root / "exp.wasm"
        exp_only.write_bytes(make_component([], exports=["microcrab:agent/runtime@0.13.3"]))
        expect_fail("export-only", ["stage", "--out-dir", str(root / "n2"), *base[:3], str(exp_only), *base[4:]], "microcrab:agent/")

        # 3. Truncated Component rejected.
        trunc = root / "trunc.wasm"
        trunc.write_bytes(COMP + b"\x0a\x20\x01")
        expect_fail("truncated", ["stage", "--out-dir", str(root / "n3"), *base[:3], str(trunc), *base[4:]], "truncated")

        # 4. Incomplete Sandbox tier rejected.
        py_bak = (inp["tier"] / "python.json").read_bytes()
        (inp["tier"] / "python.json").unlink()
        expect_fail("missing-python-tier", ["stage", "--out-dir", str(root / "n4"), *base], "python.json")
        (inp["tier"] / "python.json").write_bytes(py_bak)

        # 5. Forbidden microcrab.fixture rejected even when omitted from explicit allowlist.
        idx_bak = (inp["plugins"] / "current.json").read_bytes()
        idx_fix = json.loads(idx_bak)
        idx_fix["plugins"].append(
            {"id": "microcrab.fixture", "file": f"microcrab.fixture/{sha(b'x')}/plugin.wasm", "sha256": sha(b"x"), "default_enabled": False}
        )
        (inp["plugins"] / "current.json").write_text(json.dumps(idx_fix), encoding="utf-8")
        expect_fail("fixture-even-unlisted", ["stage", "--out-dir", str(root / "n5"), "--plugin-allowlist", "microcrab.variables-injector", *base], "microcrab.fixture")

        # 6. Forbidden supersedes rejected (entry and top-level).
        idx_sup = json.loads(idx_bak)
        idx_sup["plugins"][0]["supersedes"] = [sha(b"old")]
        (inp["plugins"] / "current.json").write_text(json.dumps(idx_sup), encoding="utf-8")
        expect_fail("supersedes-entry", ["stage", "--out-dir", str(root / "n6"), *base], "supersedes")
        idx_top = json.loads(idx_bak)
        idx_top["supersedes"] = []
        (inp["plugins"] / "current.json").write_text(json.dumps(idx_top), encoding="utf-8")
        expect_fail("supersedes-top", ["stage", "--out-dir", str(root / "n6b"), *base], "supersedes")
        (inp["plugins"] / "current.json").write_bytes(idx_bak)

        # 7. Empty notices directory rejected.
        empty_notices = root / "empty_notices"
        empty_notices.mkdir()
        expect_fail("empty-notices", ["stage", "--out-dir", str(root / "n7"), *base[:7], str(empty_notices), *base[8:]], "notices")

        # 8. Private .env file rejected.
        (inp["notices"] / ".env").write_text("SECRET=1\n", encoding="utf-8")
        expect_fail("private-env", ["stage", "--out-dir", str(root / "n8"), *base], "forbidden")
        (inp["notices"] / ".env").unlink()

        # 9. Missing allowlisted plugin rejected.
        expect_fail("missing-allowlisted", ["stage", "--out-dir", str(root / "n9"), "--plugin-allowlist", "microcrab.missing", *base], "missing")

        # 10. Tampered manifest metadata rejected by verify.
        bad_m = json.loads((out / "runtime-bundle-manifest.json").read_text(encoding="utf-8"))
        m_bak = (out / "runtime-bundle-manifest.json").read_bytes()
        bad_m["plugin_count"] = 99
        (out / "runtime-bundle-manifest.json").write_bytes(json.dumps(bad_m).encode("utf-8"))
        expect_fail("bad-manifest-count", ["verify", str(out)], "plugin_count")
        (out / "runtime-bundle-manifest.json").write_bytes(m_bak)

        # 11. Tampered SHA256SUMS.txt rejected.
        sums_bak = (out / "SHA256SUMS.txt").read_bytes()
        (out / "SHA256SUMS.txt").write_text("malformed-line\n", encoding="utf-8")
        expect_fail("bad-sums", ["verify", str(out)], "malformed")
        (out / "SHA256SUMS.txt").write_bytes(sums_bak)

        # 12. Tampered file rejected by verify.
        (out / "agents" / "universal.wasm").write_bytes(b"tampered")
        expect_fail("tampered-file", ["verify", str(out)], "integrity mismatch")

        # 13. Path traversal archive rejected.
        bad_tar = root / "traversal.tar.gz"
        with tarfile.open(bad_tar, "w:gz") as tf:
            info = tarfile.TarInfo("../escape")
            info.size = 4
            tf.addfile(info, io.BytesIO(b"evil"))
        expect_fail("traversal", ["verify", str(bad_tar)], "traversal")

        # 14. Duplicate archive entry rejected.
        dup_tar = root / "dup.tar.gz"
        with tarfile.open(dup_tar, "w:gz") as tf:
            for body in (b"aaaa", b"bbbb"):
                info = tarfile.TarInfo("a/file.txt")
                info.size = len(body)
                tf.addfile(info, io.BytesIO(body))
        expect_fail("duplicate-tar", ["verify", str(dup_tar)], "duplicate")

        # 15. Component section-10 imports (0x00..0x05, s33 valtype, negative s33 rejection) and case-collision tar.
        import importlib.util
        spec = importlib.util.spec_from_file_location("prb", SCRIPT)
        assert spec and spec.loader
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        type_sec = bytearray(uleb(7))
        for tname, desc in [
            ("tool-output", bytes([0x03, 0x00]) + uleb(10)),
            ("my-resource", bytes([0x03, 0x01])),
            ("my-val-prim", bytes([0x02, 0x73])),
            ("my-val-s33", bytes([0x02, 0x05])),
            ("my-core-mod", bytes([0x00, 0x11]) + uleb(2)),
            ("my-component", bytes([0x04]) + uleb(1)),
            ("my-instance", bytes([0x05]) + uleb(3)),
        ]:
            raw = tname.encode("utf-8")
            type_sec.append(0x00)
            type_sec.extend(uleb(len(raw)))
            type_sec.extend(raw)
            type_sec.extend(desc)
        type_comp = bytearray(COMP)
        type_comp.append(10)
        type_comp.extend(uleb(len(type_sec)))
        type_comp.extend(type_sec)
        parsed_types = mod.parse_component_imports(bytes(type_comp))
        assert parsed_types == [
            "my-component",
            "my-core-mod",
            "my-instance",
            "my-resource",
            "my-val-prim",
            "my-val-s33",
            "tool-output",
        ], parsed_types

        # Negative s33 valtype rejected.
        neg_sec = bytearray(uleb(1))
        neg_sec.append(0x00)
        neg_sec.extend(uleb(1))
        neg_sec.extend(b"x")
        neg_sec.extend(bytes([0x02, 0x7F]))  # primitive 0x7F is ok; test negative s33 via 0x80 0x7F (-128)
        neg_sec[-1:] = bytes([0x80, 0x7F])
        neg_comp = bytearray(COMP)
        neg_comp.append(10)
        neg_comp.extend(uleb(len(neg_sec)))
        neg_comp.extend(neg_sec)
        try:
            mod.parse_component_imports(bytes(neg_comp))
        except mod.BundleError:
            pass
        else:
            raise AssertionError("negative s33 valtype should have been rejected")

        # Case-colliding archive entries rejected.
        case_tar = root / "case.tar.gz"
        with tarfile.open(case_tar, "w:gz") as tf:
            for nm in ("a/File.txt", "a/file.txt"):
                info = tarfile.TarInfo(nm)
                info.size = 1
                tf.addfile(info, io.BytesIO(b"x"))
        expect_fail("case-collision-tar", ["verify", str(case_tar)], "duplicate")

        # Trailing newline in --web-sha256 rejected (\Z, not $).
        expect_fail(
            "web-sha-newline",
            ["stage", "--out-dir", str(root / "n10"), *base[:13], web_sha + "\n", *base[14:]],
            "64-hex",
        )

    print("package-runtime-bundle self-tests PASSED (positive + 16 negative + full type-import checks)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
