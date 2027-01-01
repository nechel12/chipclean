"""Report the full lockfile and fail on RustSec findings in the Windows build graph."""

from __future__ import annotations

import json
import re
import subprocess
import sys
import tempfile
from pathlib import Path

TARGET = "x86_64-pc-windows-msvc"


def windows_packages(tree: str) -> set[tuple[str, str]]:
    """Parse Cargo's flat, feature-resolved normal/build graph, without dev edges."""
    packages = set()
    form = re.compile(r"([A-Za-z0-9][A-Za-z0-9_-]*) v(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?)(?:\s+.*)?")
    for raw in tree.splitlines():
        line = raw.strip()
        if not line or line == "[build-dependencies]" or line.startswith("(*) "):
            continue
        row = form.fullmatch(line)
        if not row:
            raise ValueError(f"unrecognized cargo tree output: {line!r}")
        packages.add((row[1], row[2]))
    if sum(name == "chipclean" for name, _ in packages) != 1:
        raise ValueError("the Windows dependency tree must include the ChipClean package")
    return packages


def entries(report: dict):
    vulnerabilities = report["vulnerabilities"]
    vulns = vulnerabilities["list"]
    if not isinstance(vulns, list) or vulnerabilities["count"] != len(vulns):
        raise ValueError("incomplete cargo-audit vulnerability report")
    for vuln in vulns:
        yield "vulnerability", vuln
    for kind, warnings in report["warnings"].items():
        if not isinstance(warnings, list):
            raise ValueError("incomplete cargo-audit warnings")
        for warning in warnings:
            yield kind, warning


def classify(report: dict, packages: set[tuple[str, str]]) -> list[tuple[str, bool, str]]:
    results = []
    for kind, entry in entries(report):
        name, version = entry["package"]["name"], entry["package"]["version"]
        advisory = entry.get("advisory") or {}
        label = f"{advisory.get('id', kind)}: {name} {version}"
        reachable = (name, version) in packages
        results.append((kind, reachable, label))
    return results


def blocks(kind: str, reachable: bool) -> bool:
    # RustSec marks unsoundness informational; treat it as a failure within the release build graph.
    return reachable and kind in {"vulnerability", "unsound"}


def audit(exe: Path, lock: Path, cwd: Path, *extra: str) -> dict:
    args = [str(exe), "audit", "--json", "--file", str(lock), *extra]
    proc = subprocess.run(args, cwd=cwd, stdout=subprocess.PIPE, check=False)
    report = json.loads(proc.stdout)
    rows = list(entries(report))
    # A failed scanner, missing lockfile/database or invalid response is not a pass.
    if proc.returncode not in (0, 1) or (proc.returncode and not rows):
        raise RuntimeError(f"cargo-audit failed ({proc.returncode}); no usable results")
    if not isinstance(report.get("database", {}).get("advisory-count"), int) or report["database"]["advisory-count"] <= 0:
        raise ValueError("missing or empty RustSec advisory database")
    return report


def main(executable: str) -> int:
    root = Path.cwd()
    lock = (root / "Cargo.lock").resolve(strict=True)
    tree = subprocess.check_output([
        "cargo", "tree", "--locked", "--color", "never", "--target", TARGET, "--edges", "normal,build",
        "--prefix", "none", "--format", "{p}",
    ], cwd=root).decode("utf-8")
    included = windows_packages(tree)
    exe = Path(executable).resolve(strict=True)
    # A PR's .cargo/audit.toml must not silently waive advisories. Keep Cargo's
    # home DB between runs, but run the audit outside the source checkout.
    with tempfile.TemporaryDirectory() as tmp:
        full = audit(exe, lock, Path(tmp))
        target = audit(exe, lock, Path(tmp), "--no-fetch", "--target-os", "windows", "--target-arch", "x86_64")
    print(f"Full Cargo.lock ({full['database']['advisory-count']} advisories in database):")
    full_rows = classify(full, included)
    for kind, reachable, label in full_rows:
        print(f"  {kind} | {'normal/build graph' if reachable else 'outside Windows build graph'} | {label}")
    if not full_rows:
        print("  no findings")
    print(f"Windows x64: {len(included)} package versions in the Windows normal/build graph; OS/architecture applicability checked.")
    problems = []
    for kind, reachable, label in classify(target, included):
        if reachable:
            blocking = blocks(kind, reachable)
            print(f"  {'FAIL' if blocking else 'warning'} | {kind} | {label}")
            if blocking:
                problems.append(label)
    print(f"{len(problems)} blocking Windows findings. Full lockfile warnings are listed above.")
    return int(bool(problems))


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1]))
    except (ValueError, KeyError, OSError, RuntimeError, subprocess.CalledProcessError) as err:
        raise SystemExit(f"Audit failed: {err}") from err
