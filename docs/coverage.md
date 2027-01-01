# Native Windows coverage

[Coverage workflow](https://github.com/nechel12/chipclean/actions/workflows/coverage.yml)

Coverage is measured by running the ordinary instrumented Rust tests on a Windows x64 MSVC hosted runner with Rust 1.95.0 and its LLVM tools. This is separate from the release build: the job does not publish binaries or require a paid coverage service.

The job summary and `windows-rust-coverage` artifact contain the exact commit, toolchain version, LLVM export and line/region/function totals. The line breakdown is grouped by source directory. Use the actual report for the exact commit; no static percentage is maintained in README. Rust 1.95.0 uses LLVM 22.1.2, whose JSON export schema is 3.1.0; the reporter also checks the pinned cargo-llvm-cov version and manifest path. A failed or absent summary is not a successful coverage measurement. The workflow retains any raw export, compiler version and diagnostics even on a reporting failure, so the exact data can be investigated.

Coverage includes instrumented inline unit-test code. The usual cargo-llvm-cov filename filters exclude dependencies and standalone test/example paths. Ignored tests (including destructive Recycle Bin and live-registry tests) are not run by this workflow. Branch coverage, manual UI, actual scheduled background cleanup, UAC behavior and other uninstrumented Windows runtime behavior are not measured. The report is not a release safety certificate.

## Reproduce in a disposable Windows VM

```powershell
rustup toolchain install 1.95.0 --profile minimal --component llvm-tools-preview
# Obtain the pinned cargo-llvm-cov v0.9.4 binary as verified in the Coverage workflow.
New-Item -ItemType Directory -Path coverage
cargo +1.95.0 llvm-cov --locked --target x86_64-pc-windows-msvc --no-cfg-coverage --json --summary-only --output-path coverage/llvm-cov.json
$commit = git rev-parse HEAD
python .github/scripts/coverage_summary.py coverage/llvm-cov.json --root . --commit $commit --output coverage/summary.md
```

[Cargo llvm-cov documentation](https://github.com/taiki-e/cargo-llvm-cov/tree/v0.9.4) explains the normal filename filters. Do not run OS-facing test fixtures on a personal daily-use profile.
