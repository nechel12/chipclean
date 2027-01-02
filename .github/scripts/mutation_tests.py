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
from pathlib import Path
import re
import stat
import subprocess
import sys
import tempfile
import time
import zipfile


TARGET = "x86_64-pc-windows-msvc"
# The Actions job allows 75 minutes. Keep at least 12 minutes for setup,
# process teardown, deleting the temporary target, reporting and uploading.
MAX_WORK_SECONDS = 60 * 60


class DeadlineExceeded(RuntimeError):
    pass


@dataclass(frozen=True)
class Budget:
    deadline: float

    def clamp(self, timeout: int) -> float:
        remaining = self.deadline - time.monotonic()
        if remaining <= 1:
            raise DeadlineExceeded("overall mutation time budget exhausted")
        return min(timeout, remaining)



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
    case("recycle-bytes", "cleaner",
         "    if expected != actual {",
         "    if expected.items != actual.items {",
         "recycle_consent_does_not_cover_a_byte_change_with_the_same_item_count",
         "The approved byte count cannot change while the number of items stays constant."),
    case("plan-byte-budget", "scanner",
         "self.records > self.max_records || self.bytes > self.max_bytes",
         "self.records > self.max_records",
         "plan_budget_accepts_exact_limits_and_never_resumes_after_rejection",
         "Exceeding only the byte limit must invalidate the plan."),
    case("plan-sticky-budget", "scanner",
         "self.exceeded |= self.records > self.max_records || self.bytes > self.max_bytes;",
         "self.exceeded = self.records > self.max_records || self.bytes > self.max_bytes;",
         "plan_budget_accepts_exact_limits_and_never_resumes_after_rejection",
         "An invalidated partial plan cannot become approved by raising its limit."),
    case("future-file-age", "scanner",
         "Ok(age) => age.as_secs() >= u64::from(days) * 86_400,\n        Err(_) => false,",
         "Ok(age) => age.as_secs() >= u64::from(days) * 86_400,\n        Err(_) => true,",
         "scan_age_refuses_future_times_and_distinguishes_either_side_of_a_week",
         "A timestamp later than the current clock is not eligible even at a zero-day threshold."),
    case("duplicate-reg-view", "registry_import",
         "if found.replace(view).is_some() {",
         "if found.replace(view).is_some_and(|previous| previous != view) {",
         "view_metadata_is_unique_known_and_confined_to_the_header",
         "Even a duplicate identical registry-view marker is ambiguous."),
    case("legacy-backup-number", "reg_file",
         "prefix.len() >= 3",
         "prefix.len() >= 2",
         "cleanup_origin_uses_whole_markers_directory_components_and_numbered_reg_names",
         "Only the documented numbered naming convention identifies a legacy candidate."),
    case("strict-reg-utf8-bom", "reg_file",
         "return Ok(std::str::from_utf8(&bytes[3..])?.to_owned());",
         "return Ok(String::from_utf8_lossy(&bytes[3..]).into_owned());",
         "strict_decoder_preserves_non_bmp_text_and_rejects_malformed_bom_payloads",
         "A malformed UTF-8 BOM payload cannot turn into a restorable replacement string."),
    case("strict-reg-utf16-endian", "reg_file",
         "if little {\n                    u16::from_le_bytes(*pair)\n                } else {\n                    u16::from_be_bytes(*pair)\n                }",
         "if little {\n                    u16::from_le_bytes(*pair)\n                } else {\n                    u16::from_le_bytes(*pair)\n                }",
         "strict_decoder_preserves_non_bmp_text_and_rejects_malformed_bom_payloads",
         "Big-endian UTF-16 must be decoded in its declared byte order."),
    case("reg-qword-width", "registry_export",
         "        11 => bytes.len() == 8,",
         "        11 => bytes.len() <= 8,",
         "typed_backup_payloads_require_exact_widths_and_complete_terminators",
         "A short QWORD cannot become executable restore data."),
    case("path-ads", "path_guard",
         "matches!(*unit, 0 | 42 | 58 | 63)",
         "matches!(*unit, 0 | 42 | 63)",
         "lexical_prefixes_require_a_local_root_and_unambiguous_names",
         "A path component cannot redirect name resolution into a NTFS alternate stream."),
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


def run(args: list[str], cwd: Path, env: dict[str, str], timeout: int, budget: Budget) -> Process:
    timeout = budget.clamp(timeout)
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
        try:
            subprocess.run(["taskkill.exe", "/T", "/F", "/PID", str(proc.pid)],
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                           timeout=20, check=False)
        except (OSError, subprocess.TimeoutExpired):
            pass
        if proc.poll() is None:
            proc.kill()
        try:
            out, err = proc.communicate(timeout=20)
        except subprocess.TimeoutExpired as original:
            # Descendant handles may keep the inherited pipes open after the
            # direct child exits. Do not start another case in that situation.
            out, err = original.output or b"", original.stderr or b""
            # A pipe reader thread may still hold its stream lock. Closing
            # that stream here can itself block indefinitely on Windows.
    return Process(proc.returncode if proc.returncode is not None else -1, out.decode("utf-8", "replace"),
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
            and exact_assertion_panic(result.out, test)):
        return "KILLED"
    return "ERROR"


def exact_assertion_panic(stdout: str, test: str) -> bool:
    # Rust's harness captures the failing test's output between its own
    # delimiter and the final failed-test list. A stray assertion diagnostic
    # elsewhere (or an assertion in another thread) is not a detection.
    expected = re.escape(test)
    sections = re.findall(
        rf"(?ms)^---- {expected} stdout ----\r?\n(.*?)^failures:[ \t]*\r?$", stdout)
    if len(sections) != 1:
        return False
    section = sections[0]
    if re.search(r"(?m)^---- .* stdout ----", section):
        return False
    panics = re.findall(r"(?m)^thread '[^'\r\n]+'(?: \(\d+\))? panicked at ", section)
    if len(panics) != 1:
        return False
    return bool(re.search(
        rf"(?m)^thread '{expected}'(?: \(\d+\))? panicked at [^\r\n]+:\r?\n"
        r"assertion(?: `[^`\r\n]+`)? failed(?::|[ \t]*\r?$)",
        section))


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


def archive_parts(name: str) -> tuple[str, ...]:
    if name.endswith("//"):
        raise ValueError(f"unsafe archive member: {name}")
    parts = tuple(name.rstrip("/").split("/"))
    bad = '<>:"/\\|?*'
    for part in parts:
        stem = part.split(".", 1)[0].rstrip(" ").casefold()
        reserved = stem in {"con", "prn", "aux", "nul", "conin$", "conout$"} or bool(
            re.fullmatch(r"(?:com|lpt)[1-9¹²³]", stem))
        if (not part or part in {".", ".."} or part.endswith((" ", "."))
                or any(c in bad or ord(c) < 32 for c in part) or reserved):
            raise ValueError(f"unsafe archive member: {name}")
    return parts


def extract_archive(archive: Path, directory: Path) -> None:
    with zipfile.ZipFile(archive) as source:
        explicit: set[tuple[str, ...]] = set()
        prefixes: dict[tuple[str, ...], tuple[str, ...]] = {}
        files: set[tuple[str, ...]] = set()
        # Validate all members before extracting even one file. Windows names
        # can alias by case, trailing punctuation and device names.
        for entry in source.infolist():
            parts = archive_parts(entry.filename)
            key = tuple(p.casefold() for p in parts)
            mode = stat.S_IFMT(entry.external_attr >> 16)
            if (mode not in {0, stat.S_IFREG, stat.S_IFDIR}
                    or key in explicit or (key in prefixes and not entry.is_dir())):
                raise ValueError(f"unsafe or duplicate archive member: {entry.filename}")
            for n in range(1, len(parts) + 1):
                prefix = key[:n]
                if prefix in files or prefixes.setdefault(prefix, parts[:n]) != parts[:n]:
                    raise ValueError(f"aliased archive member: {entry.filename}")
            explicit.add(key)
            if not entry.is_dir():
                files.add(key)
        source.extractall(directory)


def write_log(directory: Path, label: str, result: Process) -> None:
    (directory / f"{label}.log").write_text(
        f"exit={result.code} elapsed={result.seconds}s timeout={result.timed_out}\n"
        f"--- stdout ---\n{result.out}\n--- stderr ---\n{result.err}\n", encoding="utf-8")


def cargo_build(project: Path, env: dict[str, str], logs: Path, label: str, timeout: int, budget: Budget):
    # All build products are strictly inside our temporary tree. Cleaning only
    # the root crate keeps dependency builds reusable and avoids stale mutant
    # artifacts or coarse timestamp collisions.
    clean = run(["cargo", "clean", "-p", "chipclean", "--target", TARGET, "--offline"],
                project, env, 120, budget)
    write_log(logs, label + "-clean", clean)
    if clean.code or clean.timed_out:
        return ("TIMEOUT" if clean.timed_out else "ERROR"), None
    comp = run(["cargo", "--color", "never",
                "--config", "profile.dev.opt-level=0",
                "--config", 'profile.dev.package."*".opt-level=0',
                "--config", "profile.dev.debug=0",
                "test", "--locked", "--offline", "--target", TARGET,
                "--bin", "chipclean", "--no-run", "--message-format", "json"],
               project, env, timeout, budget)
    write_log(logs, label + "-build", comp)
    return build_result(comp, Path(env["CARGO_TARGET_DIR"]))


def evaluate(repo: Path, logs: Path, selected: tuple[Case, ...], report: dict, budget: Budget) -> None:
    env = os.environ.copy()
    # Do not let the runner's inherited target/wrappers change what is compiled.
    for key in ["RUSTC", "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER", "RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS",
                "CARGO_BUILD_RUSTC", "CARGO_BUILD_RUSTC_WRAPPER", "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
                "CARGO_BUILD_RUSTFLAGS", "CARGO_BUILD_TARGET", "CARGO_BUILD_BUILD_DIR", "CARGO_BUILD_TARGET_DIR",
                "RUST_TEST_NOCAPTURE", "RUST_TEST_THREADS"]:
        env.pop(key, None)
    env.update(RUST_BACKTRACE="0", CARGO_INCREMENTAL="1")
    commit = run(["git", "rev-parse", "HEAD"], repo, env, 30, budget)
    if commit.code or commit.timed_out or not re.fullmatch(r"[a-f0-9]{40}", commit.out.strip()):
        raise RuntimeError("could not identify the source commit")
    head = commit.out.strip()
    status = run(["git", "status", "--porcelain", "--untracked-files=no"], repo, env, 30, budget)
    if status.code or status.timed_out or status.out.strip():
        raise ValueError("commit tracked changes before running the native mutation check")
    report["source_commit"] = head
    checkpoint(logs, report, False)
    with tempfile.TemporaryDirectory(prefix="chipclean-mutations-") as directory:
        root = Path(directory).resolve()
        project = root / "source"
        project.mkdir()
        archive = root / "source.zip"
        archived = run(["git", "archive", "--format=zip", "-o", str(archive), head],
                       repo, env, 120, budget)
        write_log(logs, "archive", archived)
        if archived.code or archived.timed_out:
            raise RuntimeError("could not copy the committed source")
        extract_archive(archive, project)
        env["CARGO_TARGET_DIR"] = str(root / "target")
        env["CARGO_BUILD_JOBS"] = "2"
        # Download locked dependencies once; mutant builds themselves are offline.
        fetch = run(["cargo", "fetch", "--locked", "--target", TARGET], project, env, 600, budget)
        write_log(logs, "fetch", fetch)
        if fetch.code or fetch.timed_out:
            raise RuntimeError("locked dependency fetch failed")
        status, executable = cargo_build(project, env, logs, "baseline", 1200, budget)
        if status != "PASS":
            report["baseline_status"] = status
            checkpoint(logs, report, False)
            raise RuntimeError("baseline compilation failed")
        baseline = report["baseline_tests"]
        for n, test in enumerate(dict.fromkeys(c.test for c in selected)):
            result = run([str(executable), "--exact", test, "--test-threads=1", "--color", "never"],
                         project, env, 60, budget)
            write_log(logs, f"baseline-test-{n:02d}", result)
            baseline[test] = test_status(result, test)
            checkpoint(logs, report, False)
            if baseline[test] in {"TIMEOUT", "ERROR"}:
                report["baseline_status"] = baseline[test]
                raise RuntimeError(f"could not establish baseline for {test}")
        report["baseline_status"] = "PASS" if set(baseline.values()) == {"PASS"} else "ERROR"
        checkpoint(logs, report, False)
        if report["baseline_status"] != "PASS":
            raise RuntimeError("at least one exact baseline test did not pass")
        for mutation in selected:
            budget.clamp(1)
            path = project / mutation.file
            original = path.read_bytes()
            row = {"id": mutation.id, "file": mutation.file, "test": mutation.test,
                   "invariant": mutation.invariant, "original_sha256": sha256(original)}
            report["cases"].append(row)
            checkpoint(logs, report, False)
            try:
                changed = replace_once(original, mutation.old, mutation.new)
            except ValueError as err:
                row.update(status="SKIPPED", detail=str(err))
                print(f"{mutation.id}: SKIPPED ({err})", flush=True)
                checkpoint(logs, report, False)
                continue
            row["mutated_sha256"] = sha256(changed)
            try:
                path.write_bytes(changed)
                status, executable = cargo_build(project, env, logs, mutation.id, 180, budget)
                if status == "PASS":
                    result = run([str(executable), "--exact", mutation.test,
                                  "--test-threads=1", "--color", "never"], project, env, 60, budget)
                    write_log(logs, mutation.id + "-test", result)
                    observed = test_status(result, mutation.test)
                    status = "SURVIVED" if observed == "PASS" else observed
                    row["test_seconds"] = result.seconds
                row["status"] = status
                checkpoint(logs, report, False)
                print(f"{mutation.id}: {status}", flush=True)
                if status in {"TIMEOUT", "ERROR"}:
                    raise RuntimeError(f"{mutation.id} could not complete reliably")
            except DeadlineExceeded as err:
                row.update(status="TIMEOUT", detail=str(err))
                checkpoint(logs, report, False)
                raise
            finally:
                path.write_bytes(original)
                if path.read_bytes() != original:
                    raise RuntimeError("unable to restore disposable source after mutation")


def checkpoint(logs: Path, report: dict, final: bool) -> Counter:
    # Preserve evidence incrementally, before potentially lengthy Windows
    # temporary-directory cleanup and even if the outer job is cancelled.
    baseline = dict(report["baseline_tests"])
    for mutation in CASES:
        baseline.setdefault(mutation.test, "NOT_TESTED")
    rows = [dict(row) for row in report["cases"]]
    for row in rows:
        row.setdefault("status", "ERROR" if final else "IN_PROGRESS")
    seen = {row["id"] for row in rows}
    for mutation in CASES:
        if mutation.id not in seen:
            rows.append({"id": mutation.id, "file": mutation.file, "test": mutation.test,
                         "invariant": mutation.invariant, "status": "NOT_TESTED"})
    counts = Counter(row["status"] for row in rows)
    snapshot = {**report, "baseline_tests": baseline, "cases": rows,
                "counts": dict(sorted(counts.items())), "final": final}
    temp = logs / "mutation-report.json.part"
    temp.write_text(json.dumps(snapshot, indent=2) + "\n", encoding="utf-8")
    temp.replace(logs / "mutation-report.json")
    return counts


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
              "baseline_tests": {}, "cases": [], "expected_cases": len(CASES),
              "work_budget_seconds": MAX_WORK_SECONDS}
    budget = Budget(time.monotonic() + MAX_WORK_SECONDS)
    checkpoint(logs, report, False)
    try:
        evaluate(Path(__file__).resolve().parents[2], logs, CASES, report, budget)
    except Exception as err:
        if isinstance(err, DeadlineExceeded) and report["baseline_status"] == "NOT_TESTED" and report["baseline_tests"]:
            report["baseline_status"] = "TIMEOUT"
        report["error"] = str(err)
        print(f"Mutation check incomplete: {err}", file=sys.stderr)
    finally:
        counts = checkpoint(logs, report, True)
        print(json.dumps(dict(sorted(counts.items())), sort_keys=True), flush=True)
    return 0 if (not report.get("error") and report["baseline_status"] == "PASS"
                 and counts == {"KILLED": len(CASES)}) else 1


if __name__ == "__main__":
    sys.exit(main())
