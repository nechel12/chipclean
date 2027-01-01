# Contributing to ChipClean

Read the [Code of Conduct](CODE_OF_CONDUCT.md) before opening an issue or a pull request.

## Report a bug

Include the release tag or exact commit, Windows version, section of the application, expected result and what happened. A minimal example using invented filenames or registry entries is usually more useful than a full log. Do not attach real registry exports, snapshots, usernames or unredacted logs. Use the [security policy](SECURITY.md) for private reports of a security issue.

## Change and test

ChipClean targets Windows x64. See the [build instructions](README.md#build-from-source) for the toolchain. Test in a disposable Windows VM or on temporary synthetic fixtures; do not clean a workstation or change its registry as a test.

- `src/core/`: scans, cleanup plans, rollback, registry operations and scheduling.
- `src/win/`: Windows API bindings and helpers.
- `src/ui/`: egui pages. Check user-facing labels in both languages.
- `src/i18n.rs`: language selection and shared translations.
- `src/core/tweaks_data.rs`: catalog entries. For additions, cite an independent, redistributable source and explain how to restore the previous setting. Do not copy descriptions or entries from another product merely because its configuration can be read.

Use the committed lockfile:

```powershell
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
```

Open a focused pull request with the observed problem, the change and the checks you ran. List any scenarios that still need a Windows test. If a change can delete or overwrite data, include a regression test that checks what must remain untouched. AI-assisted changes still need review before merging.

See [RELEASING.md](RELEASING.md) for the release process.
