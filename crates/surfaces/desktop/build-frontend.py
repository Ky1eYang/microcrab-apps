#!/usr/bin/env python3
"""Build the desktop frontend with the same Browser Host assets as the Web build.

Usage:
  python3 crates/surfaces/desktop/build-frontend.py --assets-dir /path/to/prepared/assets
  python3 crates/surfaces/desktop/build-frontend.py --check

The official Web xtask validates and installs prepared assets into frontend/public.
Vite copies public/ into dist/, which tauri.conf.json embeds in the desktop binary.
"""
import argparse
import base64
import hashlib
import importlib.util
import json
import re
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

sys.dont_write_bytecode = True
desktop = Path(__file__).resolve().parent
repo = desktop.parents[2]
frontend = repo / "microcrab-web/frontend"


def load_runtime():
    spec = importlib.util.spec_from_file_location("microcrab_runtime_bundle", repo / "scripts/package-runtime-bundle.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class BrowserHostError(Exception):
    pass


def verify(directory: Path) -> tuple[str, dict[str, bytes]]:
    """Verify both sandbox tiers and return the expected relative files."""
    sandbox = directory / "browser-host/split"
    runtime = load_runtime()
    try:
        identity, files = runtime.validate_sandbox(sandbox)
        contents = {relative: path.read_bytes() for relative, path in files}
        manifest = sandbox / identity / "manifest.json"
        if manifest.is_symlink() or not manifest.is_file():
            raise BrowserHostError(f"missing browser Host manifest: {manifest}")
        relative = f"browser-host/split/{identity}/manifest.json"
        contents[relative] = manifest.read_bytes()
        if json.loads(contents[relative]) != json.loads(contents["browser-host/split/current.json"]):
            raise BrowserHostError("browser Host manifest differs from current.json")
        if not (directory / "index.html").is_file() and directory.name == "dist":
            raise BrowserHostError(f"missing frontend index: {directory / 'index.html'}")
        return identity, contents
    except BrowserHostError:
        raise
    except (OSError, ValueError, KeyError, TypeError, runtime.BundleError) as error:
        raise BrowserHostError(
            f"browser Host assets are missing or invalid in {directory}: {error}. "
            "Run crates/surfaces/desktop/build-frontend.py --assets-dir <prepared-assets>."
        ) from error


def verify_dist(front: Path = frontend) -> str:
    identity, built = verify(front / "dist")
    public_id, public = verify(front / "public")
    if identity != public_id or built != public:
        raise BrowserHostError("desktop dist browser Host differs from frontend/public; rebuild the frontend")
    return identity


def prepare_legacy_assets(assets: Path, destination: Path, pins_path: Path | None = None) -> Path:
    """Support prepared assets from before cross-platform shell pins.

    Only the single-shell metadata format changes. The official xtask still
    verifies every asset byte against the repository pins.
    """
    pins_path = pins_path or repo / "crates/hosts/browser/split/pins.json"
    pins = json.loads(pins_path.read_text())
    previous = json.loads((assets / "browser-host-assets.json").read_text())
    if previous == pins:
        return assets
    shell = previous.get("shell") if isinstance(previous, dict) else None
    allowed = pins.get("shell")
    if isinstance(shell, str) and isinstance(allowed, list) and shell in allowed:
        upgraded = dict(previous)
        upgraded["shell"] = allowed
        if upgraded == pins:
            for path in assets.iterdir():
                if path.is_symlink() or not path.is_file():
                    raise BrowserHostError(f"unexpected prepared asset: {path}")
            shutil.copytree(assets, destination)
            (destination / "browser-host-assets.json").write_text(json.dumps(upgraded))
            return destination
    return assets



def realm_script_sha256(front: Path = frontend) -> str | None:
    """Compute the CSP sha256 source for the verified browser-host realm bootstrap script."""
    current = front / "dist/browser-host/split/current.json"
    if not current.is_file():
        return None
    identity = json.loads(current.read_text(encoding="utf-8")).get("hash")
    if not isinstance(identity, str):
        return None
    realm = front / "dist/browser-host/split" / identity / "light/realm.html"
    if not realm.is_file():
        return None
    match = re.search(r"<script>(.*?)</script>", realm.read_text(encoding="utf-8"), re.S)
    if not match:
        return None
    digest = base64.b64encode(hashlib.sha256(match.group(1).encode("utf-8")).digest()).decode("ascii")
    return f"'sha256-{digest}'"


def desktop_csp(realm_hash: str | None = None) -> str:
    extra = f" {realm_hash}" if realm_hash else ""
    return (
        "default-src 'self' asset: https://asset.localhost; "
        "img-src 'self' data: blob: asset: https://asset.localhost; "
        "style-src 'self' 'unsafe-inline'; font-src 'self' data:; "
        f"script-src 'self' 'wasm-unsafe-eval' blob:{extra}; worker-src 'self' blob:; "
        "frame-src 'self' blob: data:;"
    )


def apply_desktop_csp(index: Path, realm_hash: str | None = None) -> None:
    """Put the desktop CSP on index.html only.

    Tauri rewrites every embedded .html file when app.security.csp is set, and
    that rewrite changes browser-host realm.html so its pinned SHA-256 fails.
    A meta policy on the application document keeps the same restrictions
    without modifying the hashed browser-host assets. The policy also allows
    blob: scripts and the exact sha256 of the verified realm.html bootstrap
    script because blob: execution realms inherit their creator's CSP.
    """
    text = index.read_text(encoding="utf-8")
    policy = desktop_csp(realm_hash)
    meta_tag = f'<meta http-equiv="Content-Security-Policy" content="{policy}" />'
    existing = re.compile(r'<meta\s+http-equiv="Content-Security-Policy"[^>]*/>')
    if existing.search(text):
        index.write_text(existing.sub(meta_tag, text, count=1), encoding="utf-8")
        return
    needle = '<meta charset="UTF-8" />'
    if needle not in text:
        raise BrowserHostError(f"cannot place desktop CSP in {index}")
    index.write_text(text.replace(needle, f"{needle}\n    {meta_tag}", 1), encoding="utf-8")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--assets-dir", type=Path, help="prepared pinned Browser Host assets")
    parser.add_argument("--check", action="store_true", help="only verify the existing frontend build")
    args = parser.parse_args()
    if args.check and args.assets_dir:
        parser.error("--check cannot be combined with --assets-dir")
    try:
        if not args.check:
            if args.assets_dir:
                with tempfile.TemporaryDirectory(prefix="microcrab-desktop-host-") as tmp:
                    assets = prepare_legacy_assets(args.assets_dir.resolve(), Path(tmp) / "assets")
                    subprocess.run([
                        "cargo", "xtask", "browser-host",
                        "--assets-dir", str(assets),
                        "--source-dir", str(repo / "crates/hosts/browser"),
                        "--install-dir", str(frontend / "public/browser-host"),
                    ], cwd=repo / "microcrab-web", check=True)
            verify(frontend / "public")
            subprocess.run(["npm", "run", "build"], cwd=frontend, check=True)
        apply_desktop_csp(frontend / "dist" / "index.html", realm_script_sha256(frontend))
        identity = verify_dist()
        print(f"desktop frontend browser Host verified: {identity}")
    except (BrowserHostError, OSError, ValueError, subprocess.CalledProcessError) as error:
        raise SystemExit(str(error))


if __name__ == "__main__":
    main()
