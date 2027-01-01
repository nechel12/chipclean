"""Curated Windows mutation tests; run only on a disposable test runner.

No generic mutation operators, arbitrary test filters, or application launch.
The exact Rust unit tests below have been reviewed for pure/synthetic inputs.
"""
from __future__ import annotations

import argparse
from collections import Counter
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import stat
import subprocess
import sys
import tempfile
import time
import zipfile


TARGET = "x86_64-pc-windows-msvc"


@dataclass(frozen=True)
class Case:
    id: str
    file: str
    old: str
    new: str
    test: str
    invariant: str


# Each replacement is a single, exact anchor in production code. If a
# refactor changes that anchor, the result is SKIPPED (the gate fails).
def case(id, module, old, new, test, invariant):
    return Case(id, f"src/core/{module.replace('::', '/')}.rs", old, new,
                f"core::{module}::tests::{test}", invariant)


CASES = (
    case("path-boundary", "path_guard",
         r'path == root || path.starts_with(&format!("{root}\\"))',
         "path == root || path.starts_with(&root)",
         "containment_is_case_insensitive", "Reject sibling names sharing a root prefix."),
    case("selection-stale", "state",
         "approval.selected == self.selected",
         "true",
         "selection_change_requires_a_new_confirmation_even_when_both_were_scanned",
         "Approval must match the current selection even if all rows were scanned."),
    case("downloads-age-stale", "state",
         "self.scanned_downloads_days != Some(downloads_days)",
         "false",
         "changed_downloads_age_rejects_stale_confirmation",
         "Changing the age limit invalidates the plan."),
    case("recycle-consent", "cleaner",
         "    if !consent {",
         "    if !consent && expected != actual {",
         "recycle_bin_requires_explicit_consent_and_same_totals",
         "Matching totals cannot substitute for explicit consent."),
    case("recycle-count", "cleaner",
         "    if expected != actual {",
         "    if expected.bytes != actual.bytes {",
         "recycle_bin_requires_explicit_consent_and_same_totals",
         "Both aggregate fields must match the approved totals."),
    case("unknown-age", "scanner",
         "let Some(modified) = modified else {\n        return false;",
         "let Some(modified) = modified else {\n        return true;",
         "age_filter_keeps_recent_files", "A missing timestamp is not evidence of age."),
    case("plan-record-budget", "scanner",
         "self.records > self.max_records || self.bytes > self.max_bytes",
         "self.bytes > self.max_bytes",
         "manifest_budget_fails_instead_of_truncating_the_approved_list",
         "Exceeding the record cap must reject the entire plan (two invented files)."),
    case("hex-single-digit", "registry_import",
         "token.len() != 2 || !token.bytes().all",
         "token.len() > 2 || !token.bytes().all",
         "rejects_truncated_continuations_and_utf16",
         "Incomplete hex bytes cannot become an import plan."),
    case("reg-continuation", "registry_import",
         "    if pending.is_some() {",
         "    if false && pending.is_some() {",
         "rejects_truncated_continuations_and_utf16",
         "An unfinished continuation or quote rejects the file."),
    case("reg-dword-size", "registry_export",
         "        4 => bytes.len() == 4,",
         "        4 => bytes.len() <= 4,",
         "refuses_malformed_known_types_in_backup",
         "Malformed values must not be backed up as restorable data."),
    case("reg-string-terminator", "registry_export",
         "1 | 2 => bytes.len() >= 2 && bytes.len().is_multiple_of(2) && bytes.ends_with(&[0, 0]),",
         "1 | 2 => bytes.len() >= 2 && bytes.len().is_multiple_of(2),",
         "refuses_malformed_known_types_in_backup",
         "A string missing its terminal NUL is not safely restorable."),
    case("privacy-subtree-policy", "safety",
         "subtree(&path, p) || (recursive && subtree(p, &path))",
         "subtree(&path, p)",
         "recursive_privacy_preview_refuses_protected_descendants_and_whole_keys",
         "A recursive parent cannot bypass the protected descendant policy (strings only)."),
    case("disk-stale-result", "disk_analysis_state",
         "self.result_root.as_deref() == Some(self.selected_root.as_str())",
         "true",
         "result_root_survives_selection_and_empty_scan_is_complete",
         "Results stay associated with the volume that was scanned."),
    case("disk-worker-loss", "disk_analysis_state",
         "Err(TryRecvError::Disconnected) => {\n                    self.failed = true;",
         "Err(TryRecvError::Disconnected) => {\n                    self.completed = true;",
         "dropped_worker_is_not_reported_as_empty_success",
         "A disconnected worker cannot be treated as an empty successful scan."),
    case("community-recursion-flag", "community::rules",
         'Some(flag) if flag.eq_ignore_ascii_case("RECURSE") => true,',
         'Some(flag) if flag.eq_ignore_ascii_case("RECURSE") => false,',
         "separates_directory_components_and_filename_masks",
         "A supported recursive rule must retain its scope and filename filters."),
    case("community-short-name-exclude", "community::rules",
         "p.matches(l) || p.matches(s)",
         "p.matches(l)",
         "mixed_short_and_long_spellings_and_optional_extensions_stay_protected",
         "Exclusions must honor both long and short path components."),
)


def replace_once(source: bytes, old: str, new: str) -> bytes:
    # Git archive may use CRLF on Windows according to the repo attributes.
    newline = "\r\n" if b"\r\n" in source else "\n"
    old_b = old.replace("\n", newline).encode()
    new_b = new.replace("\n", newline).encode()
    if old_b == new_b or source.count(old_b) != 1:
        raise ValueError(f"expected exactly one distinct anchor, found {source.count(old_b)}")
    return source.replace(old_b, new_b, 1)


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


@dataclass
class Process:
    code: int
    out: str
    err: str
    seconds: float
    timed_out: bool = False


def run(args: list[str], cwd: Path, env: dict[str, str], timeout: int) -> Process:
    started = time.monotonic()
    proc = subprocess.Popen(args, cwd=cwd, env=env, stdout=subprocess.PIPE,
                            stderr=subprocess.PIPE)
    timed_out = False
    try:
        out, err = proc.communicate(timeout=timeout)
    except subprocess.TimeoutExpired:
        timed_out = True
        # The child may be cargo and have its own rustc/linker processes.
        # This PID is the process just spawned by this invocation.
        subprocess.run(["taskkill.exe", "/T", "/F", "/PID", str(proc.pid)],
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                       timeout=20, check=False)
        if proc.poll() is None:
            proc.kill()
        out, err = proc.communicate(timeout=20)
    return Process(proc.returncode, out.decode("utf-8", "replace"),
                   err.decode("utf-8", "replace"), round(time.monotonic() - started, 2),
                   timed_out)


def test_status(result: Process, test: str) -> str:
    if result.timed_out:
        return "TIMEOUT"
    # Insist on the exact named test and the harness's complete final summary.
    # A missing test, abort, unrelated panic, loader failure or compile failure
    # is not evidence that a regression assertion detected a mutation.
    if not re.search(r"(?m)^running 1 test\s*$", result.out):
        return "ERROR"
    expected = re.escape(test)
    if (result.code == 0
            and re.search(rf"(?m)^test {expected} \.\.\. ok\s*$", result.out)
            and "test result: ok. 1 passed; 0 failed; 0 ignored;" in result.out):
        return "PASS"
    if (result.code == 101
            and re.search(rf"(?m)^test {expected} \.\.\. FAILED\s*$", result.out)
            and "test result: FAILED. 0 passed; 1 failed; 0 ignored;" in result.out
            and re.search(r"assertion(?: `[^`]+`)? failed(?::|\s|$)", result.out + result.err)):
        return "KILLED"
    return "ERROR"


def build_result(result: Process, target_dir: Path) -> tuple[str, Path | None]:
    if result.timed_out:
        return "TIMEOUT", None
    messages = []
    for line in result.out.splitlines():
        try:
            messages.append(json.loads(line))
        except json.JSONDecodeError:
            continue
    root = [m for m in messages if "chipclean@" in str(m.get("package_id", ""))]
    if result.code:
        # Distinguish a compile failure in the mutated crate from a toolchain,
        # dependency or process failure. Neither is counted as a kill.
        if any(m.get("reason") == "compiler-message" and
               m.get("message", {}).get("level") == "error" for m in root):
            return "NONCOMPILING", None
        return "ERROR", None
    bins = [m for m in root if m.get("reason") == "compiler-artifact"
            and m.get("target", {}).get("name") == "chipclean"
            and m.get("profile", {}).get("test") is True
            and m.get("fresh") is False and m.get("executable")]
    if len(bins) != 1:
        return "ERROR", None
    exe = Path(bins[0]["executable"]).resolve()
    if not exe.is_relative_to(target_dir.resolve()) or exe.suffix.lower() != ".exe" or not exe.is_file():
        return "ERROR", None
    return "PASS", exe


def extract_archive(archive: Path, directory: Path) -> None:
    with zipfile.ZipFile(archive) as source:
        for entry in source.infolist():
            name = PurePosixPath(entry.filename)
            if (name.is_absolute() or ".." in name.parts or "\\" in entry.filename
                    or any(":" in p for p in name.parts)
                    or stat.S_ISLNK(entry.external_attr >> 16)):
                raise ValueError(f"unsafe archive member: {entry.filename}")
        source.extractall(directory)


def write_log(directory: Path, label: str, result: Process) -> None:
    (directory / f"{label}.log").write_text(
        f"exit={result.code} elapsed={result.seconds}s timeout={result.timed_out}\n"
        f"--- stdout ---\n{result.out}\n--- stderr ---\n{result.err}\n", encoding="utf-8")


def cargo_build(project: Path, env: dict[str, str], logs: Path, label: str, timeout: int):
    # All build products are strictly inside our temporary tree. Cleaning only
    # the root crate keeps dependency builds reusable and avoids stale mutant
    # artifacts or coarse timestamp collisions.
    clean = run(["cargo", "clean", "-p", "chipclean", "--target", TARGET, "--offline"],
                project, env, 120)
    write_log(logs, label + "-clean", clean)
    if clean.code or clean.timed_out:
        return ("TIMEOUT" if clean.timed_out else "ERROR"), None
    comp = run(["cargo", "--color", "never",
                "--config", "profile.dev.opt-level=0",
                "--config", 'profile.dev.package."*".opt-level=0',
                "--config", "profile.dev.debug=0",
                "test", "--locked", "--offline", "--target", TARGET,
                "--bin", "chipclean", "--no-run", "--message-format", "json"],
               project, env, timeout)
    write_log(logs, label + "-build", comp)
    return build_result(comp, Path(env["CARGO_TARGET_DIR"]))


def evaluate(repo: Path, logs: Path, selected: tuple[Case, ...], report: dict) -> None:
    env = os.environ.copy()
    # Do not let the runner's inherited target/wrappers change what is compiled.
    for key in ["RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER", "RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS",
                "CARGO_BUILD_TARGET", "RUST_TEST_NOCAPTURE", "RUST_TEST_THREADS"]:
        env.pop(key, None)
    env.update(RUST_BACKTRACE="0", CARGO_INCREMENTAL="1")
    head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo, text=True).strip()
    if subprocess.check_output(["git", "status", "--porcelain", "--untracked-files=no"],
                               cwd=repo).strip():
        raise ValueError("commit tracked changes before running the native mutation check")
    report["source_commit"] = head
    with tempfile.TemporaryDirectory(prefix="chipclean-mutations-") as directory:
        root = Path(directory).resolve()
        project = root / "source"
        project.mkdir()
        archive = root / "source.zip"
        subprocess.run(["git", "archive", "--format=zip", "-o", str(archive), head],
                       cwd=repo, check=True, timeout=120)
        extract_archive(archive, project)
        env["CARGO_TARGET_DIR"] = str(root / "target")
        env["CARGO_BUILD_JOBS"] = "2"
        # Download locked dependencies once; mutant builds themselves are offline.
        fetch = run(["cargo", "fetch", "--locked", "--target", TARGET], project, env, 600)
        write_log(logs, "fetch", fetch)
        if fetch.code or fetch.timed_out:
            raise RuntimeError("locked dependency fetch failed")
        status, executable = cargo_build(project, env, logs, "baseline", 1200)
        if status != "PASS":
            report["baseline_status"] = status
            raise RuntimeError("baseline compilation failed")
        baseline = {}
        for n, test in enumerate(dict.fromkeys(c.test for c in selected)):
            result = run([str(executable), "--exact", test, "--test-threads=1", "--color", "never"],
                         project, env, 60)
            write_log(logs, f"baseline-test-{n:02d}", result)
            baseline[test] = test_status(result, test)
        report["baseline_tests"] = baseline
        report["baseline_status"] = "PASS" if set(baseline.values()) == {"PASS"} else "ERROR"
        if report["baseline_status"] != "PASS":
            raise RuntimeError("at least one exact baseline test did not pass")
        for mutation in selected:
            path = project / mutation.file
            original = path.read_bytes()
            row = {"id": mutation.id, "file": mutation.file, "test": mutation.test,
                   "invariant": mutation.invariant, "original_sha256": sha256(original)}
            report["cases"].append(row)
            try:
                changed = replace_once(original, mutation.old, mutation.new)
            except ValueError as err:
                row.update(status="SKIPPED", detail=str(err))
                print(f"{mutation.id}: SKIPPED ({err})", flush=True)
                continue
            row["mutated_sha256"] = sha256(changed)
            try:
                path.write_bytes(changed)
                status, executable = cargo_build(project, env, logs, mutation.id, 180)
                if status == "PASS":
                    result = run([str(executable), "--exact", mutation.test,
                                  "--test-threads=1", "--color", "never"], project, env, 60)
                    write_log(logs, mutation.id + "-test", result)
                    observed = test_status(result, mutation.test)
                    status = "SURVIVED" if observed == "PASS" else observed
                    row["test_seconds"] = result.seconds
                row["status"] = status
                print(f"{mutation.id}: {status}", flush=True)
                if status in {"TIMEOUT", "ERROR"}:
                    raise RuntimeError(f"{mutation.id} could not complete reliably")
            finally:
                path.write_bytes(original)
                if path.read_bytes() != original:
                    raise RuntimeError("unable to restore disposable source after mutation")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--disposable-windows", action="store_true",
                        help="confirm a disposable Windows VM, never an everyday profile")
    parser.add_argument("--report-dir", type=Path, required=True)
    parsed = parser.parse_args(argv)
    if sys.platform != "win32" or not parsed.disposable_windows:
        parser.error("native mutation checks require an explicitly disposable Windows VM")
    logs = parsed.report_dir.resolve()
    logs.mkdir(parents=True, exist_ok=False)
    report = {"schema": 1, "target": TARGET, "baseline_status": "NOT_TESTED",
              "baseline_tests": {}, "cases": [], "expected_cases": len(CASES)}
    try:
        evaluate(Path(__file__).resolve().parents[2], logs, CASES, report)
    except Exception as err:
        report["error"] = str(err)
        print(f"Mutation check incomplete: {err}", file=sys.stderr)
    finally:
        seen = {row["id"] for row in report["cases"]}
        for row in report["cases"]:
            row.setdefault("status", "ERROR")
        for mutation in CASES:
            if mutation.id not in seen:
                report["cases"].append({"id": mutation.id, "file": mutation.file,
                                        "test": mutation.test, "status": "NOT_TESTED"})
        counts = Counter(row["status"] for row in report["cases"])
        report["counts"] = dict(sorted(counts.items()))
        (logs / "mutation-report.json").write_text(json.dumps(report, indent=2) + "\n",
                                                   encoding="utf-8")
        print(json.dumps(report["counts"], sort_keys=True), flush=True)
    return 0 if (not report.get("error") and report["baseline_status"] == "PASS"
                 and counts == {"KILLED": len(CASES)}) else 1


if __name__ == "__main__":
    sys.exit(main())
