#!/usr/bin/env python3
import hashlib
import importlib.util
import json
from pathlib import Path
import shutil
import sys
import tempfile
import unittest
from unittest import mock

sys.dont_write_bytecode = True
desktop = Path(__file__).resolve().parent.parent


def load(name, filename):
    spec = importlib.util.spec_from_file_location(name, desktop / filename)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


builder = load("desktop_frontend_builder", "build-frontend.py")
runtime = builder.load_runtime()


def sha(data):
    return hashlib.sha256(data).hexdigest()


def encode(value):
    return json.dumps(value, separators=(",", ":")).encode()


def fixture(front):
    content = {}
    for tier, prefix in runtime.TIER_PREFIX.items():
        records = []
        for name in runtime.REQUIRED_SANDBOX_FILES[tier]:
            path = prefix + name
            data = (tier + ":" + name).encode()
            content[path] = data
            records.append({"path": path, "sha256": sha(data), "size": len(data)})
        content[tier + ".json"] = encode({"schema": 2, "tier": tier, "files": records})
    tiers = {tier: sha(content[tier + ".json"]) for tier in ("light", "python")}
    identity = sha(encode(tiers))
    pointer = encode({"hash": identity, "kind": "browser-host", "schema": 2, "tiers": tiers})
    content["manifest.json"] = pointer
    for kind in ("public", "dist"):
        base = front / kind / "browser-host/split"
        (base / identity).mkdir(parents=True)
        (base / "current.json").write_bytes(pointer)
        for path, data in content.items():
            target = base / identity / path
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(data)
    (front / "dist/index.html").write_text("<html></html>")
    return identity


class BrowserHostTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.front = self.root / "frontend"
        self.identity = fixture(self.front)

    def test_complete_matching_build(self):
        self.assertEqual(builder.verify_dist(self.front), self.identity)

    def test_missing_distribution_assets(self):
        shutil.rmtree(self.front / "dist/browser-host")
        with self.assertRaisesRegex(builder.BrowserHostError, "missing or invalid"):
            builder.verify_dist(self.front)

    def test_missing_tier_file(self):
        tier = self.front / "dist/browser-host/split" / self.identity / "pyodide"
        next(tier.iterdir()).unlink()
        with self.assertRaises(builder.BrowserHostError):
            builder.verify_dist(self.front)

    def test_corrupt_asset(self):
        tier = self.front / "dist/browser-host/split" / self.identity / "light"
        next(tier.iterdir()).write_bytes(b"corrupt")
        with self.assertRaisesRegex(builder.BrowserHostError, "integrity mismatch"):
            builder.verify_dist(self.front)

    def test_symlink_rejected(self):
        tier = self.front / "dist/browser-host/split" / self.identity / "light"
        target = next(tier.iterdir())
        other = self.root / "other"
        shutil.copyfile(target, other)
        target.unlink()
        target.symlink_to(other)
        with self.assertRaises(builder.BrowserHostError):
            builder.verify_dist(self.front)

    def test_stale_distribution(self):
        # A valid but different public build must not be packaged from an old dist.
        base = self.front / "public/browser-host/split"
        old = base / self.identity
        light = json.loads((old / "light.json").read_bytes())
        record = light["files"][0]
        data = b"new public asset"
        (old / record["path"]).write_bytes(data)
        record.update(sha256=sha(data), size=len(data))
        (old / "light.json").write_bytes(encode(light))
        pointer = json.loads((base / "current.json").read_bytes())
        pointer["tiers"]["light"] = sha(encode(light))
        pointer["hash"] = sha(encode(pointer["tiers"]))
        (old / "manifest.json").write_bytes(encode(pointer))
        old.rename(base / pointer["hash"])
        (base / "current.json").write_bytes(encode(pointer))
        with self.assertRaisesRegex(builder.BrowserHostError, "differs"):
            builder.verify_dist(self.front)

    def test_legacy_manifest_is_normalized_on_a_copy(self):
        assets = self.root / "assets"
        assets.mkdir()
        pins = self.root / "pins.json"
        current = {"schema": 2, "shell": ["a" * 64, "b" * 64]}
        pins.write_text(json.dumps(current))
        legacy = json.dumps({"schema": 2, "shell": "a" * 64})
        (assets / "browser-host-assets.json").write_text(legacy)
        (assets / "shell.wasm").write_bytes(b"wasm")
        result = builder.prepare_legacy_assets(assets, self.root / "copy", pins)
        self.assertEqual(json.loads((result / "browser-host-assets.json").read_text()), current)
        self.assertEqual((assets / "browser-host-assets.json").read_text(), legacy)
        (assets / "browser-host-assets.json").write_text(json.dumps({"schema": 2, "shell": "c" * 64}))
        self.assertEqual(builder.prepare_legacy_assets(assets, self.root / "other-copy", pins), assets)

    def test_packaging_rejects_incomplete_frontend_before_writing(self):
        binary = self.root / "binary"
        binary.write_bytes(b"binary")
        output = self.root / "output"
        shutil.rmtree(self.front / "dist/browser-host")
        args = [
            "package-linux.py", "--output", str(output),
            "--desktop", str(binary), "--server", str(binary), "--agent", str(binary),
        ]

        # Run against a copied script layout so the packager resolves this fixture.
        repo = self.root / "repo"
        copied = repo / "crates/surfaces/desktop"
        copied.mkdir(parents=True)
        (repo / "scripts").mkdir()
        shutil.copyfile(builder.repo / "scripts/package-runtime-bundle.py", repo / "scripts/package-runtime-bundle.py")
        for name in ("package-linux.py", "build-frontend.py", "Cargo.toml", "tauri.conf.json"):
            shutil.copyfile(desktop / name, copied / name)
        shutil.copytree(self.front, repo / "microcrab-web/frontend")
        package = load("desktop_package_fixture", str(copied / "package-linux.py"))
        with mock.patch.object(sys, "argv", args):
            with self.assertRaisesRegex(SystemExit, "browser Host assets are missing or invalid"):
                package.main()
        self.assertFalse(output.exists())


if __name__ == "__main__":
    unittest.main()
