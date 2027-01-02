# Mutation testing

The current suite targets a short list of safety decisions in production Rust, not a random percentage of the project. Each mutation changes one recorded expression in a disposable copy of a committed source tree, compiles the test harness and runs only the exact, reviewed test in the case. A mutant never runs the application entry point or the entire test suite.

## Run

Use the **Mutation tests** workflow in GitHub Actions on the commit to inspect. Pull requests changing the workflow, runner or its tests also run it. Do not start it on a machine that has personal files or settings. For a manually provisioned disposable Windows x64 VM with Git, Python 3.11+ and the MSVC Rust toolchain:

```powershell
python -I .github/scripts/mutation_tests.py --disposable-windows --report-dir mutation-results
```

The runner reads committed tracked files with Git archive, rejects aliased or unsupported archive paths, downloads the locked dependencies once and compiles mutants offline. Its work budget is 60 minutes across all subprocesses; partial results are checkpointed before cleanup so an unfinished run does not erase the evidence already collected. Its temporary source and build products are removed by the temporary-directory owner. The artifact contains only logs and the report, never a compiled mutant. Do not install or upload mutant executables. All selected tests are pure decisions or use invented fixture files in a temporary directory; do not extend the allowlist with a fixture touching the actual registry, services, tasks, user files, or a network endpoint.

## Read the report

- **KILLED:** the exact test passed on the unmodified commit and produced an assertion failure on the compiled mutant.
- **SURVIVED:** the same exact test still passed. Improve the fixture or explain why the mutation has no observable effect.
- **NONCOMPILING:** the mutated crate has a compiler error. This is not a detection.
- **TIMEOUT / ERROR:** execution could not establish a result. An unrelated panic, a missing test, a loader failure and a failed dependency fetch are not detections.
- **SKIPPED:** the recorded replacement is no longer unique or does not match; review the refactor and the selected test.
- **NOT_TESTED:** execution stopped before the case was reached.

The check succeeds only when the unmodified baseline and all recorded mutation detections succeed. The JSON report records the source commit, exact test names, source hashes, counts and whether the report is final; per-case logs include the compiler and test output. The cases cover selected file scope and consent, stale approval, bounded plans, strict registry data formats and read-only policies, community rule constraints, and disk-result state. They do not measure comprehensive behavioral coverage. The separate Coverage workflow measures executed Rust lines without injecting faults.
