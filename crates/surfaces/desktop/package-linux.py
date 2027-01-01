#!/usr/bin/env python3
"""Package the Linux desktop client and its stdio daemon."""
import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib

desktop = Path(__file__).resolve().parent
repo = desktop.parents[2]

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--desktop", type=Path, default=desktop / "target/release/microcrab-desktop")
    parser.add_argument("--server", type=Path, default=repo / "target/release/microcrab-server")
    parser.add_argument("--agent", type=Path, default=desktop / "daemon-assets/coding.wasm")
    args = parser.parse_args()

    config = json.loads((desktop / "tauri.conf.json").read_text())
    version = config["version"]
    cargo = tomllib.loads((desktop / "Cargo.toml").read_text())["package"]["version"]
    if version != cargo:
        raise SystemExit(f"version mismatch: Tauri {version}, Cargo {cargo}")
    for path in (args.desktop, args.server, args.agent):
        if not path.is_file():
            raise SystemExit(f"missing build input: {path}")

    sys.dont_write_bytecode = True
    spec = importlib.util.spec_from_file_location("microcrab_desktop_frontend", desktop / "build-frontend.py")
    builder = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(builder)
    try:
        builder.verify_dist()
    except builder.BrowserHostError as error:
        raise SystemExit(str(error))

    args.output.mkdir(parents=True, exist_ok=True)
    binary = args.output / f"microcrab-desktop-{version}-linux-x86_64"
    server = args.output / f"microcrab-server-{version}-linux-x86_64"
    deb = args.output / f"microcrab-desktop_{version}_amd64.deb"
    archive = args.output / f"microcrab-desktop-{version}-linux-x86_64.tar.gz"

    def install(src, dst, mode):
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src, dst)
        dst.chmod(mode)

    install(args.desktop, binary, 0o755)
    install(args.server, server, 0o755)

    with tempfile.TemporaryDirectory(prefix="microcrab-package-") as tmp:
        stage = Path(tmp) / "deb"
        stage.mkdir()
        install(args.desktop, stage / "usr/bin/microcrab-desktop", 0o755)
        install(args.server, stage / "usr/lib/microcrab-desktop/microcrab-server", 0o755)
        install(args.agent, stage / "usr/lib/microcrab-desktop/agents/coding.wasm", 0o644)
        app = stage / "usr/share/applications/microcrab-desktop.desktop"
        app.parent.mkdir(parents=True)
        app.write_text(
            "[Desktop Entry]\nType=Application\nName=MicroCrab\n"
            "Comment=MicroCrab Desktop Client\nExec=microcrab-desktop\n"
            "Icon=microcrab-desktop\nTerminal=false\nCategories=Development;Utility;\n"
        )
        for size in ("32x32", "128x128", "256x256"):
            icon = desktop / "icons" / ("icon.png" if size == "256x256" else f"{size}.png")
            install(icon,
                    stage / f"usr/share/icons/hicolor/{size}/apps/microcrab-desktop.png", 0o644)
        control = stage / "DEBIAN"
        control.mkdir()
        installed = sum(p.stat().st_size for p in stage.rglob("*") if p.is_file()) // 1024
        (control / "control").write_text(
            f"Package: microcrab-desktop\nVersion: {version}\nSection: utils\nPriority: optional\n"
            f"Architecture: amd64\nMaintainer: kyle <kia_ziye@hotmail.com>\nInstalled-Size: {installed}\n"
            "Depends: libwebkit2gtk-4.1-0, libgtk-3-0t64 | libgtk-3-0, libsoup-3.0-0, "
            "libayatana-appindicator3-1, libsqlite3-0\n"
            "Recommends: libnotify-bin\n"
            "Description: MicroCrab Desktop Client (Tauri 2)\n"
            " Multi-server and local-daemon desktop client for MicroCrab.\n"
        )
        for p in [stage, *stage.rglob("*")]:
            if p.is_dir():
                p.chmod(0o755)
        subprocess.run(["dpkg-deb", "--root-owner-group", "-Zxz", "--build", str(stage), str(deb)], check=True)

        name = f"microcrab-desktop-{version}-linux-x86_64"
        portable = Path(tmp) / name
        install(args.desktop, portable / "microcrab-desktop", 0o755)
        install(args.server, portable / "microcrab-server", 0o755)
        install(args.agent, portable / "agents/coding.wasm", 0o644)
        with tarfile.open(archive, "w:gz") as tar:
            tar.add(portable, arcname=name)

    manifest = args.output / "SHA256SUMS.txt"
    files = sorted(
        p for p in args.output.iterdir()
        if p.is_file() and p.name.startswith(("microcrab-desktop", "microcrab-server"))
    )
    lines = []
    for p in files:
        with p.open("rb") as f:
            digest = hashlib.file_digest(f, "sha256").hexdigest()
        lines.append(f"{digest}  {p.name}\n")
    tmp_manifest = manifest.with_suffix(".tmp")
    tmp_manifest.write_text("".join(lines))
    os.replace(tmp_manifest, manifest)
    print("".join(lines), end="")

if __name__ == "__main__":
    main()
