#!/usr/bin/env python3
"""Mainline release detector, rolling CHANGELOG manager, and release-note extractor for microcrab-apps."""

from __future__ import annotations

import argparse
import dataclasses
import datetime as dt
import json
import re
import subprocess
import sys
import tomllib
from pathlib import Path

ZERO_SHA = "0" * 40
DEFAULT_MAX_PER_UNIT = 5
UNIT_ORDER = ("server", "host", "mobile", "web")


@dataclasses.dataclass(frozen=True)
class UnitSpec:
    unit: str
    package_name: str
    manifest_path: str
    kind: str  # cargo | flutter | npm
    owned_paths: tuple[str, ...]


UNITS: dict[str, UnitSpec] = {
    "server": UnitSpec(
        unit="server",
        package_name="microcrab-server",
        manifest_path="crates/surfaces/server/Cargo.toml",
        kind="cargo",
        owned_paths=(
            "crates/surfaces/server",
            "crates/bootstrap",
            "crates/hosts/protocol",
            "crates/hosts/proxy",
            "crates/hosts/ssh",
        ),
    ),
    "host": UnitSpec(
        unit="host",
        package_name="microcrab-host",
        manifest_path="crates/hosts/host/Cargo.toml",
        kind="cargo",
        owned_paths=(
            "crates/hosts/host",
            "crates/hosts/protocol",
            "crates/bootstrap",
        ),
    ),
    "mobile": UnitSpec(
        unit="mobile",
        package_name="microcrab_mobile",
        manifest_path="crates/surfaces/flutter-mobile/pubspec.yaml",
        kind="flutter",
        owned_paths=("crates/surfaces/flutter-mobile",),
    ),
    "web": UnitSpec(
        unit="web",
        package_name="microcrab-web",
        manifest_path="microcrab-web/frontend/package.json",
        kind="npm",
        owned_paths=(
            "microcrab-web/frontend",
            "crates/hosts/browser",
        ),
    ),
}

MOBILE_THEME_PATH = "crates/surfaces/flutter-mobile/lib/ui/theme.dart"

SEMVER_RE = re.compile(
    r"^(?P<major>0|[1-9]\d*)\.(?P<minor>0|[1-9]\d*)\.(?P<patch>0|[1-9]\d*)"
    r"(?:-(?P<pre>[0-9A-Za-z.-]+))?(?:\+(?P<build>[0-9A-Za-z.-]+))?$"
)
ENTRY_HEADING_RE = re.compile(
    r"^##\s+(?P<unit>server|host|mobile|web)\s+v(?P<version>\S+)(?:\s+\((?P<date>\d{4}-\d{2}-\d{2})\))?\s*$"
)
UNRELEASED_SUB_RE = re.compile(r"^###\s+(?P<unit>\S+)\s*$")
KAPP_VERSION_RE = re.compile(r"""const\s+String\s+kAppVersion\s*=\s*['"]([^'"]+)['"]\s*;""")
PUBSPEC_VERSION_RE = re.compile(r"""^version:\s*['"]?([^\s'"#]+)['"]?\s*$""", re.MULTILINE)


class ChangelogError(RuntimeError):
    """Structured user-facing error."""


@dataclasses.dataclass(frozen=True)
class ParsedVersion:
    raw: str
    semver: str
    major: int
    minor: int
    patch: int
    pre: tuple[str, ...]
    build: str

    def compare_key(self) -> tuple[int, int, int, int, tuple[tuple[int, int | str], ...]]:
        if not self.pre:
            return (self.major, self.minor, self.patch, 1, ())
        parts: list[tuple[int, int | str]] = []
        for token in self.pre:
            if token.isdigit():
                parts.append((0, int(token)))
            else:
                parts.append((1, token))
        return (self.major, self.minor, self.patch, 0, tuple(parts))

    def __lt__(self, other: ParsedVersion) -> bool:
        return self.compare_key() < other.compare_key()

    def __eq__(self, other: object) -> bool:
        if not isinstance(other, ParsedVersion):
            return NotImplemented
        return self.compare_key() == other.compare_key()

    def __gt__(self, other: ParsedVersion) -> bool:
        return self.compare_key() > other.compare_key()


@dataclasses.dataclass
class Entry:
    unit: str
    version: str
    date: str | None
    body: str

    def render(self) -> str:
        header = f"## {self.unit} v{self.version}"
        if self.date:
            header += f" ({self.date})"
        body = self.body.strip("\n")
        return f"{header}\n\n{body}\n" if body else f"{header}\n"


@dataclasses.dataclass
class ParsedChangelog:
    preamble: str
    unreleased_intro: str
    unreleased_sections: dict[str, str]
    entries: list[Entry]


def parse_version(raw: str, label: str = "version") -> ParsedVersion:
    cleaned = raw.strip()
    m = SEMVER_RE.fullmatch(cleaned)
    if not m:
        raise ChangelogError(f"Invalid SemVer {label}: {raw!r}")
    pre_raw = m.group("pre")
    pre = tuple(pre_raw.split(".")) if pre_raw else ()
    for token in pre:
        if not token:
            raise ChangelogError(f"Empty prerelease identifier in {label}: {raw!r}")
    build = m.group("build") or ""
    semver = f"{m.group('major')}.{m.group('minor')}.{m.group('patch')}"
    if pre_raw:
        semver += f"-{pre_raw}"
    return ParsedVersion(
        raw=cleaned,
        semver=semver,
        major=int(m.group("major")),
        minor=int(m.group("minor")),
        patch=int(m.group("patch")),
        pre=pre,
        build=build,
    )


def git(repo_root: Path, *args: str, check: bool = True) -> subprocess.CompletedProcess[str]:
    proc = subprocess.run(
        ["git", *args],
        cwd=repo_root,
        text=True,
        capture_output=True,
        check=False,
    )
    if check and proc.returncode != 0:
        raise ChangelogError(
            f"git {' '.join(args)} failed (exit {proc.returncode}): {proc.stderr.strip()}"
        )
    return proc


def read_file_at(repo_root: Path, rel_path: str, rev: str | None = None) -> str:
    if rev is None:
        path = repo_root / rel_path
        if not path.is_file():
            raise ChangelogError(f"Missing required file: {rel_path}")
        return path.read_text(encoding="utf-8")
    proc = git(repo_root, "show", f"{rev}:{rel_path}")
    return proc.stdout


def read_unit_version(repo_root: Path, spec: UnitSpec, rev: str | None = None) -> ParsedVersion:
    text = read_file_at(repo_root, spec.manifest_path, rev)
    if spec.kind == "cargo":
        data = tomllib.loads(text)
        pkg = data.get("package") or {}
        raw = pkg.get("version")
        if not isinstance(raw, str):
            raise ChangelogError(f"Missing string [package].version in {spec.manifest_path}")
        return parse_version(raw, spec.manifest_path)
    if spec.kind == "npm":
        data = json.loads(text)
        raw = data.get("version")
        if not isinstance(raw, str):
            raise ChangelogError(f"Missing string version in {spec.manifest_path}")
        return parse_version(raw, spec.manifest_path)
    if spec.kind == "flutter":
        m = PUBSPEC_VERSION_RE.search(text)
        if not m:
            raise ChangelogError(f"Missing version field in {spec.manifest_path}")
        return parse_version(m.group(1), spec.manifest_path)
    raise ChangelogError(f"Unsupported unit kind: {spec.kind}")


def check_mobile_theme_parity(repo_root: Path, rev: str | None = None) -> ParsedVersion:
    ver = read_unit_version(repo_root, UNITS["mobile"], rev)
    theme_text = read_file_at(repo_root, MOBILE_THEME_PATH, rev)
    m = KAPP_VERSION_RE.search(theme_text)
    if not m:
        raise ChangelogError(f"Missing kAppVersion constant in {MOBILE_THEME_PATH}")
    theme_ver = m.group(1)
    if theme_ver != ver.semver:
        raise ChangelogError(
            f"mobile version mismatch: {UNITS['mobile'].manifest_path} has {ver.semver!r} "
            f"(raw {ver.raw!r}), but {MOBILE_THEME_PATH} has kAppVersion = {theme_ver!r}"
        )
    return ver


def read_core_rev(repo_root: Path, rev: str | None = None) -> str:
    text = read_file_at(repo_root, "Cargo.toml", rev)
    data = tomllib.loads(text)
    deps = (data.get("workspace") or {}).get("dependencies") or {}
    for name in ("microcrab-session", "microcrab-protocol"):
        entry = deps.get(name)
        if isinstance(entry, dict) and isinstance(entry.get("rev"), str):
            return entry["rev"]
    return "unknown"


def split_unreleased(block: str) -> tuple[str, dict[str, str]]:
    lines = block.splitlines()
    intro_lines: list[str] = []
    sections: dict[str, list[str]] = {}
    current_unit: str | None = None
    for line in lines:
        if line.startswith("### "):
            m = UNRELEASED_SUB_RE.match(line)
            if not m:
                raise ChangelogError(f"Invalid subsection heading under ## Unreleased: {line!r}")
            unit = m.group("unit")
            if unit not in UNITS:
                raise ChangelogError(
                    f"Unknown unit {unit!r} under ## Unreleased; expected one of {', '.join(UNIT_ORDER)}"
                )
            if unit in sections:
                raise ChangelogError(f"Duplicate ### {unit} subsection under ## Unreleased")
            current_unit = unit
            sections[unit] = []
            continue
        if current_unit is None:
            intro_lines.append(line)
        else:
            sections[current_unit].append(line)
    intro = "\n".join(intro_lines).strip("\n")
    rendered_sections = {u: "\n".join(ls).strip("\n") for u, ls in sections.items()}
    return intro, rendered_sections


def parse_changelog(text: str, path_label: str) -> ParsedChangelog:
    normalized = text.replace("\r\n", "\n")
    lines = normalized.split("\n")

    h2_indices = [i for i, line in enumerate(lines) if line.startswith("## ")]
    if not h2_indices:
        raise ChangelogError(f"{path_label}: missing ## Unreleased section")

    preamble = "\n".join(lines[: h2_indices[0]]).strip("\n")
    if not preamble.startswith("# Changelog"):
        raise ChangelogError(f"{path_label}: must start with '# Changelog'")

    first_heading = lines[h2_indices[0]].strip()
    if first_heading != "## Unreleased":
        raise ChangelogError(
            f"{path_label}: first level-2 section must be '## Unreleased', found {first_heading!r}"
        )

    unreleased_end = h2_indices[1] if len(h2_indices) > 1 else len(lines)
    unreleased_intro, unreleased_sections = split_unreleased(
        "\n".join(lines[h2_indices[0] + 1 : unreleased_end])
    )

    entries: list[Entry] = []
    seen: set[tuple[str, str]] = set()
    for pos, idx in enumerate(h2_indices[1:], start=1):
        heading = lines[idx].strip()
        m = ENTRY_HEADING_RE.match(heading)
        if not m:
            raise ChangelogError(
                f"{path_label}: invalid release heading {heading!r}; expected '## <unit> v<semver> (YYYY-MM-DD)'"
            )
        unit = m.group("unit")
        ver = parse_version(m.group("version"), heading)
        date = m.group("date")
        if date:
            dt.date.fromisoformat(date)
        key = (unit, ver.semver)
        if key in seen:
            raise ChangelogError(f"{path_label}: duplicate entry for {unit} v{ver.semver}")
        seen.add(key)
        end = h2_indices[pos + 1] if pos + 1 < len(h2_indices) else len(lines)
        body = "\n".join(lines[idx + 1 : end]).strip("\n")
        entries.append(Entry(unit=unit, version=ver.semver, date=date, body=body))

    return ParsedChangelog(
        preamble=preamble,
        unreleased_intro=unreleased_intro,
        unreleased_sections=unreleased_sections,
        entries=entries,
    )


def parse_archive(text: str, path_label: str) -> tuple[str, list[Entry]]:
    normalized = text.replace("\r\n", "\n")
    lines = normalized.split("\n")
    h2_indices = [i for i, line in enumerate(lines) if line.startswith("## ")]
    if not h2_indices:
        preamble = normalized.strip("\n")
        if not preamble.startswith("# Changelog Archive"):
            raise ChangelogError(f"{path_label}: must start with '# Changelog Archive'")
        return preamble, []

    preamble = "\n".join(lines[: h2_indices[0]]).strip("\n")
    if not preamble.startswith("# Changelog Archive"):
        raise ChangelogError(f"{path_label}: must start with '# Changelog Archive'")

    entries: list[Entry] = []
    seen: set[tuple[str, str]] = set()
    for pos, idx in enumerate(h2_indices):
        heading = lines[idx].strip()
        m = ENTRY_HEADING_RE.match(heading)
        if not m:
            raise ChangelogError(
                f"{path_label}: invalid archive heading {heading!r}; expected '## <unit> v<semver> (YYYY-MM-DD)'"
            )
        unit = m.group("unit")
        ver = parse_version(m.group("version"), heading)
        date = m.group("date")
        if date:
            dt.date.fromisoformat(date)
        key = (unit, ver.semver)
        if key in seen:
            raise ChangelogError(f"{path_label}: duplicate archive entry for {unit} v{ver.semver}")
        seen.add(key)
        end = h2_indices[pos + 1] if pos + 1 < len(h2_indices) else len(lines)
        body = "\n".join(lines[idx + 1 : end]).strip("\n")
        entries.append(Entry(unit=unit, version=ver.semver, date=date, body=body))
    return preamble, entries


def render_changelog(parsed: ParsedChangelog) -> str:
    parts = [parsed.preamble.strip("\n"), ""]
    parts.append("## Unreleased")
    if parsed.unreleased_intro.strip():
        parts.append("")
        parts.append(parsed.unreleased_intro.strip("\n"))
    for unit in UNIT_ORDER:
        if unit in parsed.unreleased_sections and parsed.unreleased_sections[unit].strip():
            parts.append("")
            parts.append(f"### {unit}")
            parts.append("")
            parts.append(parsed.unreleased_sections[unit].strip("\n"))
    for entry in parsed.entries:
        parts.append("")
        parts.append(entry.render().rstrip("\n"))
    return "\n".join(parts) + "\n"


def render_archive(preamble: str, entries: list[Entry]) -> str:
    parts = [preamble.strip("\n")]
    for entry in entries:
        parts.append("")
        parts.append(entry.render().rstrip("\n"))
    return "\n".join(parts) + "\n"


def default_archive_preamble() -> str:
    return (
        "# Changelog Archive\n\n"
        "Historical release notes rolled out from [CHANGELOG.md](../../CHANGELOG.md). "
        "Keep active recent entries bounded in `CHANGELOG.md` using "
        "`python3 .github/scripts/changelog.py roll`."
    )


def cmd_check(args: argparse.Namespace) -> int:
    repo_root = Path(args.repo_root).resolve()
    for unit in UNIT_ORDER:
        ver = read_unit_version(repo_root, UNITS[unit])
        if unit == "mobile":
            check_mobile_theme_parity(repo_root)
        print(f"manifest OK: {unit} = {ver.raw}")

    changelog_path = repo_root / "CHANGELOG.md"
    if not changelog_path.is_file():
        raise ChangelogError("Missing CHANGELOG.md")
    parsed = parse_changelog(changelog_path.read_text(encoding="utf-8"), "CHANGELOG.md")

    counts: dict[str, int] = {u: 0 for u in UNIT_ORDER}
    active_keys: set[tuple[str, str]] = set()
    for entry in parsed.entries:
        counts[entry.unit] += 1
        active_keys.add((entry.unit, entry.version))
    over_limit = [f"{u}={c}" for u, c in counts.items() if c > args.max_per_unit]
    if over_limit:
        raise ChangelogError(
            f"CHANGELOG.md exceeds max {args.max_per_unit} entries per unit ({', '.join(over_limit)}); "
            "run `python3 .github/scripts/changelog.py roll`"
        )

    archive_path = repo_root / "docs/changelog/archive.md"
    archive_count = 0
    if archive_path.is_file():
        _, archive_entries = parse_archive(
            archive_path.read_text(encoding="utf-8"), "docs/changelog/archive.md"
        )
        archive_count = len(archive_entries)
        for entry in archive_entries:
            key = (entry.unit, entry.version)
            if key in active_keys:
                raise ChangelogError(
                    f"Duplicate entry across CHANGELOG.md and docs/changelog/archive.md: {entry.unit} v{entry.version}"
                )

    counts_str = ", ".join(f"{u}={counts[u]}" for u in UNIT_ORDER)
    print(f"changelog OK: active=({counts_str}), max_per_unit={args.max_per_unit}, archived={archive_count}")
    return 0


def cmd_roll(args: argparse.Namespace) -> int:
    repo_root = Path(args.repo_root).resolve()
    dt.date.fromisoformat(args.date)

    changelog_path = repo_root / "CHANGELOG.md"
    if not changelog_path.is_file():
        raise ChangelogError("Missing CHANGELOG.md")
    parsed = parse_changelog(changelog_path.read_text(encoding="utf-8"), "CHANGELOG.md")

    existing_keys = {(e.unit, e.version) for e in parsed.entries}
    promoted: list[Entry] = []
    remaining_unreleased: dict[str, str] = {}
    for unit in UNIT_ORDER:
        body = parsed.unreleased_sections.get(unit, "").strip()
        if not body:
            continue
        ver = read_unit_version(repo_root, UNITS[unit])
        key = (unit, ver.semver)
        if key in existing_keys:
            raise ChangelogError(
                f"Cannot promote ## Unreleased ### {unit}: entry {unit} v{ver.semver} already exists in CHANGELOG.md. "
                "Bump the unit manifest version first or merge the draft lines manually."
            )
        promoted.append(Entry(unit=unit, version=ver.semver, date=args.date, body=body))

    parsed.unreleased_sections = remaining_unreleased
    parsed.entries = promoted + parsed.entries

    counts: dict[str, int] = {u: 0 for u in UNIT_ORDER}
    kept: list[Entry] = []
    rolled_out: list[Entry] = []
    for entry in parsed.entries:
        counts[entry.unit] += 1
        if counts[entry.unit] <= args.max_per_unit:
            kept.append(entry)
        else:
            rolled_out.append(entry)
    parsed.entries = kept

    archive_path = repo_root / "docs/changelog/archive.md"
    if rolled_out:
        if archive_path.is_file():
            archive_preamble, archive_entries = parse_archive(
                archive_path.read_text(encoding="utf-8"), "docs/changelog/archive.md"
            )
        else:
            archive_preamble, archive_entries = default_archive_preamble(), []
        archive_keys = {(e.unit, e.version) for e in archive_entries}
        for entry in rolled_out:
            if (entry.unit, entry.version) in archive_keys:
                raise ChangelogError(
                    f"Cannot archive {entry.unit} v{entry.version}: already present in docs/changelog/archive.md"
                )
        archive_path.parent.mkdir(parents=True, exist_ok=True)
        archive_path.write_text(
            render_archive(archive_preamble, rolled_out + archive_entries), encoding="utf-8"
        )

    changelog_path.write_text(render_changelog(parsed), encoding="utf-8")
    print(f"promoted={len(promoted)} archived={len(rolled_out)}")
    for entry in promoted:
        print(f"  PROMOTE {entry.unit} v{entry.version} ({entry.date})")
    for entry in rolled_out:
        print(f"  ARCHIVE {entry.unit} v{entry.version} ({entry.date or 'undated'})")
    return 0


def commit_exists(repo_root: Path, rev: str) -> bool:
    if not rev or rev == ZERO_SHA:
        return False
    proc = git(repo_root, "cat-file", "-e", f"{rev}^{{commit}}", check=False)
    return proc.returncode == 0


def tag_exists(repo_root: Path, tag: str) -> bool:
    proc = git(repo_root, "rev-parse", "-q", "--verify", f"refs/tags/{tag}", check=False)
    return proc.returncode == 0


def parse_component_list(raw: str) -> list[str]:
    cleaned = raw.strip()
    if not cleaned:
        return []
    if cleaned.lower() == "all":
        return list(UNIT_ORDER)
    selected: list[str] = []
    for item in cleaned.split(","):
        slug = item.strip().lower()
        if not slug:
            continue
        if slug not in UNITS:
            raise ChangelogError(
                f"Unknown component {slug!r}; expected 'all' or comma-separated subset of {', '.join(UNIT_ORDER)}"
            )
        if slug not in selected:
            selected.append(slug)
    return selected


def cmd_detect(args: argparse.Namespace) -> int:
    repo_root = Path(args.repo_root).resolve()
    head_versions: dict[str, ParsedVersion] = {}
    for unit in UNIT_ORDER:
        head_versions[unit] = read_unit_version(repo_root, UNITS[unit], "HEAD")
    check_mobile_theme_parity(repo_root, "HEAD")
    core_rev = read_core_rev(repo_root, "HEAD")

    selected_dispatch = (
        parse_component_list(args.components) if args.event_name == "workflow_dispatch" else []
    )
    release_flags: dict[str, bool] = {u: False for u in UNIT_ORDER}

    if selected_dispatch:
        for unit in selected_dispatch:
            ver = head_versions[unit]
            tag = f"{unit}-v{ver.semver}"
            if tag_exists(repo_root, tag):
                if args.dry_run:
                    print(f"DRY-RUN {unit} v{ver.semver}: tag {tag} already exists; building preview only")
                    release_flags[unit] = True
                else:
                    print(f"SKIP    {unit} v{ver.semver}: tag {tag} already exists")
            else:
                print(f"RELEASE {unit} v{ver.semver}: manual dispatch (tag {tag} absent)")
                release_flags[unit] = True
    else:
        before_rev = (args.before or "").strip()
        if not commit_exists(repo_root, before_rev):
            parent = git(repo_root, "rev-parse", "-q", "--verify", "HEAD~1", check=False)
            if parent.returncode == 0:
                before_rev = parent.stdout.strip()
            else:
                before_rev = ""
        if not before_rev:
            print("No reachable parent commit to diff against; no automatic releases scheduled.")
        else:
            print(f"Comparing manifests: {before_rev[:12]} -> HEAD")
            for unit in UNIT_ORDER:
                spec = UNITS[unit]
                head_ver = head_versions[unit]
                probe = git(repo_root, "cat-file", "-e", f"{before_rev}:{spec.manifest_path}", check=False)
                if probe.returncode != 0:
                    print(f"SKIP    {unit} v{head_ver.semver}: manifest did not exist at {before_rev[:12]}")
                    continue
                before_ver = read_unit_version(repo_root, spec, before_rev)
                if head_ver < before_ver:
                    raise ChangelogError(
                        f"{unit} version decreased: {before_ver.raw} -> {head_ver.raw}"
                    )
                if unit == "mobile" and head_ver == before_ver and head_ver.build != before_ver.build:
                    raise ChangelogError(
                        f"mobile build number changed without SemVer bump: {before_ver.raw} -> {head_ver.raw}"
                    )
                if head_ver == before_ver:
                    print(f"SKIP    {unit} v{head_ver.semver}: unchanged")
                    continue
                tag = f"{unit}-v{head_ver.semver}"
                if tag_exists(repo_root, tag):
                    print(f"SKIP    {unit} v{head_ver.semver}: bumped ({before_ver.semver} -> {head_ver.semver}) but tag {tag} already exists")
                    continue
                print(f"RELEASE {unit} v{head_ver.semver}: bumped ({before_ver.semver} -> {head_ver.semver}), tag {tag}")
                release_flags[unit] = True

    any_release = any(release_flags.values())
    outputs: dict[str, str] = {
        "any_release": "true" if any_release else "false",
        "core_rev": core_rev,
        "mobile_build": head_versions["mobile"].build,
    }
    for unit in UNIT_ORDER:
        outputs[f"release_{unit}"] = "true" if release_flags[unit] else "false"
        outputs[f"{unit}_version"] = head_versions[unit].semver
        outputs[f"{unit}_tag"] = f"{unit}-v{head_versions[unit].semver}"

    if args.github_output:
        out_path = Path(args.github_output)
        with out_path.open("a", encoding="utf-8") as fh:
            for key, value in outputs.items():
                fh.write(f"{key}={value}\n")
    print(f"any_release={outputs['any_release']} core_rev={core_rev[:12]}")
    return 0


def find_changelog_entry(repo_root: Path, unit: str, semver: str) -> tuple[Entry | None, str | None]:
    changelog_path = repo_root / "CHANGELOG.md"
    if changelog_path.is_file():
        parsed = parse_changelog(changelog_path.read_text(encoding="utf-8"), "CHANGELOG.md")
        for entry in parsed.entries:
            if entry.unit == unit and entry.version == semver and entry.body.strip():
                return entry, "CHANGELOG.md"
    archive_path = repo_root / "docs/changelog/archive.md"
    if archive_path.is_file():
        _, entries = parse_archive(archive_path.read_text(encoding="utf-8"), "docs/changelog/archive.md")
        for entry in entries:
            if entry.unit == unit and entry.version == semver and entry.body.strip():
                return entry, "docs/changelog/archive.md"
    return None, None


def find_previous_unit_tag(repo_root: Path, unit: str, target_ver: ParsedVersion) -> str | None:
    prefix = f"{unit}-v"
    proc = git(repo_root, "tag", "--list", f"{prefix}*", check=False)
    if proc.returncode != 0:
        return None
    candidates: list[tuple[ParsedVersion, str]] = []
    for line in proc.stdout.splitlines():
        tag = line.strip()
        if not tag.startswith(prefix):
            continue
        raw_ver = tag[len(prefix) :]
        try:
            ver = parse_version(raw_ver, tag)
        except ChangelogError:
            continue
        if ver < target_ver:
            candidates.append((ver, tag))
    if not candidates:
        return None
    candidates.sort(key=lambda item: item[0].compare_key())
    return candidates[-1][1]


def git_fallback_notes(repo_root: Path, unit: str, target_ver: ParsedVersion) -> str:
    spec = UNITS[unit]
    prev_tag = find_previous_unit_tag(repo_root, unit, target_ver)
    rev_range = f"{prev_tag}..HEAD" if prev_tag else "HEAD"
    limit = [] if prev_tag else ["-n", "15"]
    log_proc = git(
        repo_root,
        "log",
        "--no-merges",
        *limit,
        "--pretty=format:- %s (`%h`)",
        rev_range,
        "--",
        *spec.owned_paths,
        check=False,
    )
    body = log_proc.stdout.strip() if log_proc.returncode == 0 else ""
    if not body:
        fallback = git(repo_root, "log", "-n", "1", "--pretty=format:- %s (`%h`)", "HEAD")
        body = fallback.stdout.strip()
    source_note = (
        f"_No curated `## {unit} v{target_ver.semver}` section found in `CHANGELOG.md`; "
        f"generated from commits in `{rev_range}`._"
    )
    return f"{source_note}\n\n{body}\n"


def render_metadata_footer(metadata: dict[str, object]) -> str:
    lines = ["---", "", "### Build & Provenance", ""]
    field_labels = (
        ("unit", "Unit"),
        ("package", "Package"),
        ("version", "Version"),
        ("tag", "Tag"),
        ("commit", "Apps Commit"),
        ("core_rev", "Pinned `microcrab-core`"),
        ("features", "Features"),
        ("signing", "Android Signing"),
        ("frontend_sha256", "Frontend Fingerprint (`microcrab-frontend-sha256`)"),
        ("built_at_utc", "Built At (UTC)"),
    )
    for key, label in field_labels:
        value = metadata.get(key)
        if value is not None and str(value) != "":
            lines.append(f"- **{label}:** `{value}`")

    targets = metadata.get("targets")
    if isinstance(targets, list) and targets:
        lines.append(f"- **Targets:** {', '.join(f'`{t}`' for t in targets)}")

    checksums_file = metadata.get("sha256sums_file")
    checksum_text = ""
    if isinstance(checksums_file, str) and checksums_file:
        p = Path(checksums_file)
        if p.is_file():
            checksum_text = p.read_text(encoding="utf-8").strip()
    if not checksum_text and isinstance(metadata.get("artifacts"), list):
        rows = []
        for item in metadata["artifacts"]:
            if isinstance(item, dict) and item.get("sha256") and item.get("name"):
                rows.append(f"{item['sha256']}  {item['name']}")
        checksum_text = "\n".join(rows)
    if checksum_text:
        lines.extend(["", "### SHA-256 Checksums", "", "```text", checksum_text, "```"])
    return "\n".join(lines) + "\n"


def cmd_extract(args: argparse.Namespace) -> int:
    repo_root = Path(args.repo_root).resolve()
    unit = args.unit
    ver = parse_version(args.version, "--version")
    entry, source = find_changelog_entry(repo_root, unit, ver.semver)
    if entry is not None:
        header = f"## {UNITS[unit].package_name} v{ver.semver}"
        if entry.date:
            header += f" ({entry.date})"
        notes = f"{header}\n\n{entry.body.strip()}\n"
        print(f"Extracted notes for {unit} v{ver.semver} from {source}")
    else:
        header = f"## {UNITS[unit].package_name} v{ver.semver}"
        notes = f"{header}\n\n{git_fallback_notes(repo_root, unit, ver)}"
        print(f"Generated fallback git-log notes for {unit} v{ver.semver}")

    if args.metadata_json:
        meta = json.loads(Path(args.metadata_json).read_text(encoding="utf-8"))
        notes = f"{notes}\n{render_metadata_footer(meta)}"

    if args.output:
        out_path = Path(args.output)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(notes, encoding="utf-8")
    else:
        sys.stdout.write(notes)
    return 0


def build_parser() -> argparse.ArgumentParser:
    default_root = Path(__file__).resolve().parents[2]
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--repo-root",
        default=str(default_root),
        help="Path to microcrab-apps repository root (defaults to script ancestor)",
    )
    sub = parser.add_subparsers(dest="command", required=True)

    p_check = sub.add_parser("check", help="Validate manifests, mobile kAppVersion, and CHANGELOG window")
    p_check.add_argument("--max-per-unit", type=int, default=DEFAULT_MAX_PER_UNIT)
    p_check.set_defaults(func=cmd_check)

    p_roll = sub.add_parser("roll", help="Promote ## Unreleased drafts and archive entries beyond window")
    p_roll.add_argument("--max-per-unit", type=int, default=DEFAULT_MAX_PER_UNIT)
    p_roll.add_argument("--date", default=dt.date.today().isoformat(), help="Release date YYYY-MM-DD")
    p_roll.set_defaults(func=cmd_roll)

    p_detect = sub.add_parser("detect", help="Detect bumped release units and missing tags on main")
    p_detect.add_argument("--event-name", default="push", choices=("push", "workflow_dispatch"))
    p_detect.add_argument("--before", default="", help="Git SHA before push (push event)")
    p_detect.add_argument("--components", default="", help="'all' or comma-separated unit names")
    p_detect.add_argument("--dry-run", action="store_true")
    p_detect.add_argument("--github-output", default="", help="Optional GITHUB_OUTPUT file path")
    p_detect.set_defaults(func=cmd_detect)

    p_extract = sub.add_parser("extract", help="Extract release notes for one unit version")
    p_extract.add_argument("--unit", required=True, choices=UNIT_ORDER)
    p_extract.add_argument("--version", required=True)
    p_extract.add_argument("--output", default="", help="Write Markdown notes to file instead of stdout")
    p_extract.add_argument("--metadata-json", default="", help="Optional build metadata JSON to append")
    p_extract.set_defaults(func=cmd_extract)

    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        return args.func(args)
    except ChangelogError as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
