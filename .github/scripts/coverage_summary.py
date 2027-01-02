"""Summarize actual native LLVM export results; reject absent or malformed data."""
from __future__ import annotations

import argparse
from collections import defaultdict
import json
from pathlib import Path
import re
import sys

METRICS = ("lines", "regions", "functions")
# Rust 1.95.0 ships LLVM 22.1.2. Its JSON exporter version is 3.1.0.
EXPORT_VERSION = "3.1.0"
CARGO_LLVM_COV_VERSION = "0.9.4"


def counts(summary: dict, metric: str) -> tuple[int, int]:
    row = summary[metric]
    total, hit = row["count"], row["covered"]
    if (type(total) is not int or type(hit) is not int or
            not 0 <= hit <= total):
        raise ValueError(f"invalid {metric} counts")
    return hit, total


def ratio(hit: int, total: int) -> str:
    if total == 0:
        return "not measured"
    return f"{hit / total * 100:.2f}%"


def summarize(report: dict, root: Path, commit: str) -> str:
    if not re.fullmatch(r"[a-f0-9]{40}", commit):
        raise ValueError("coverage commit must be an exact Git SHA")
    if report.get("type") != "llvm.coverage.json.export" or report.get("version") != EXPORT_VERSION:
        raise ValueError(f"unsupported coverage export: type={report.get('type')!r}, version={report.get('version')!r}; expected LLVM {EXPORT_VERSION}")
    wrapper = report.get("cargo_llvm_cov")
    if not isinstance(wrapper, dict) or wrapper.get("version") != CARGO_LLVM_COV_VERSION:
        raise ValueError(f"expected cargo-llvm-cov {CARGO_LLVM_COV_VERSION} export metadata")
    manifest_path = wrapper.get("manifest_path")
    if not isinstance(manifest_path, str) or Path(manifest_path).resolve() != (root / "Cargo.toml").resolve(strict=True):
        raise ValueError("coverage manifest path does not match the checked-out project")
    data = report["data"]
    if not isinstance(data, list) or len(data) != 1:
        raise ValueError("expected one merged LLVM coverage export")
    coverage = data[0]
    totals = [counts(coverage["totals"], metric) for metric in METRICS]
    if any(total == 0 for _, total in totals):
        raise ValueError("coverage export contains an empty project metric")
    source_root = (root / "src").resolve(strict=True)
    by_area: dict[str, list[int]] = defaultdict(lambda: [0, 0, 0])
    seen: set[str] = set()
    for entry in coverage["files"]:
        filename = Path(entry["filename"])
        path = (root / filename).resolve() if not filename.is_absolute() else filename.resolve()
        try:
            relative = path.relative_to(source_root)
        except ValueError as err:
            raise ValueError("unexpected file outside src/ in project coverage; review scope") from err
        if not path.is_file() or relative.suffix.lower() != ".rs":
            raise ValueError("coverage references a missing or unexpected Rust source")
        name = relative.as_posix().casefold()
        if name in seen:
            raise ValueError("duplicate source file in coverage export")
        seen.add(name)
        area = "src/" if len(relative.parts) == 1 else f"src/{relative.parts[0]}/"
        hit, total = counts(entry["summary"], "lines")
        by_area[area][0] += 1
        by_area[area][1] += hit
        by_area[area][2] += total
    if not seen or sum(v[2] for v in by_area.values()) != totals[0][1] or sum(v[1] for v in by_area.values()) != totals[0][0]:
        raise ValueError("source rows do not match reported line totals")
    lines = ["## Rust coverage on Windows x64 (MSVC)", "",
             f"Source commit: `{commit}` · report schema: LLVM {report['version']} · cargo-llvm-cov {wrapper['version']}",
             "", "| Metric | Covered / instrumented | Coverage |", "| --- | ---: | ---: |"]
    for metric, (hit, total) in zip(METRICS, totals, strict=True):
        lines.append(f"| {metric.capitalize()} | {hit:,} / {total:,} | {ratio(hit, total)} |")
    lines.extend(["", "| Source area | Files | Covered lines / instrumented | Coverage |",
                  "| --- | ---: | ---: | ---: |"])
    for area, (n, hit, total) in sorted(by_area.items()):
        lines.append(f"| `{area}` | {n} | {hit:,} / {total:,} | {ratio(hit, total)} |")
    lines.extend(["", "Scope: the ordinary instrumented Rust unit-test run at the declared minimum toolchain.",
                  "Inline test code in `src/` can contribute to these numbers.",
                  "Third-party libraries are excluded by cargo-llvm-cov's default filters.",
                  "Ignored/destructive tests, non-instrumented runtime paths, manual GUI, UAC, actual system cleanup, and branch coverage are not measured here.",
                  "This is coverage of instrumented code, not a proof of safety or of all runtime behavior."])
    return "\n".join(lines) + "\n"


def main() -> None:
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("report", type=Path)
    cli.add_argument("--root", type=Path, required=True)
    cli.add_argument("--commit", required=True)
    cli.add_argument("--output", type=Path, required=True)
    args = cli.parse_args()
    result = summarize(json.loads(args.report.read_text(encoding="utf-8-sig")), args.root.resolve(), args.commit)
    args.output.write_bytes(result.encode("utf-8"))
    print(result, end="")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, TypeError) as err:
        sys.exit(f"Coverage reporting failed: {err}")
