# ChipClean

**English** | [Русский](README.ru.md)

[![Windows CI](https://github.com/nechel12/chipclean/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/nechel12/chipclean/actions/workflows/ci.yml)
[![GitHub release](https://img.shields.io/github/v/release/nechel12/chipclean)](https://github.com/nechel12/chipclean/releases/latest)
[![Release asset downloads](https://img.shields.io/github/downloads/nechel12/chipclean/total)](https://github.com/nechel12/chipclean/releases)
[![Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE)

ChipClean is a Windows desktop utility for finding files that take up space and inspecting the registry, startup entries and scheduled tasks. It is written in Rust with egui. Start with a scan: you can read the results and close the app without starting cleanup.

[Download for Windows x64](https://github.com/nechel12/chipclean/releases/latest) · [Changelog](CHANGELOG.md) · [Report a security concern](SECURITY.md)

## Which build?

- [v0.1.1](https://github.com/nechel12/chipclean/releases/tag/v0.1.1) is the published build at the time of this revision. The **Unreleased** section of the changelog describes source changes that are not in that download, including expanded registry checks and a read-only view of registry permissions. The v0.1.1 tag still declares Cargo package version 0.1.0, so version information from that binary may say 0.1.0; include the release tag when reporting an issue.
- This is pre-1.0 software. Prefer a disposable Windows VM for testing actions that change files, registry entries or services. Do not rely on the current release to apply community cleanup rules to important data, or on rollback to recover all deletions.

## Download and first scan

1. Open **Assets** on the [release page](https://github.com/nechel12/chipclean/releases/latest). Future builds using the current source will include `chipclean-windows-x64.zip` (the executable and license notices). The older v0.1.1 release has no portable ZIP: use `chipclean-x64.exe`. No installer is needed. Download `SHA256SUMS.txt` alongside the chosen file.
2. Run `Get-FileHash .\chipclean-windows-x64.zip -Algorithm SHA256` in PowerShell (or specify `chipclean-x64.exe` for the separate executable). Compare the entire hash with the matching line in `SHA256SUMS.txt`. Then extract the ZIP if you downloaded it. A match checks the download against the published file; it is not a Windows publisher signature.
3. Use a fully updated Windows 10 x64 or Windows 11 x64 system for testing. Older Windows 10 builds are not verified; the development source uses newer Windows APIs. Launch the executable. It requests administrator access at startup. In **System Cleanup** (Очистка системы), select a cache category and choose **Scan** (Сканировать). Review the category totals before deciding whether to clean anything. Leave Downloads, the Recycle Bin and background cleanup off for a first test.

## What you can inspect

| Area | What to look for |
| --- | --- |
| System cleanup and disk analysis | Temporary files, browser caches, logs, volume usage and the largest files. A large file is not necessarily disposable. |
| Registry | Scan for stale entries, browse keys and values, preview `.reg` imports and compare registry snapshots. A finding is a candidate for review, not proof that the entry is unused. |
| Startup and installed apps | Review startup entries, services, scheduled tasks, installed programs and traces left after uninstalling. Disabling a service can affect Windows or other software. |
| Privacy and community rules | Inspect proposed cleanup of browser data or local history. Optional [Winapp2](https://github.com/MoscaDotTo/Winapp2) rules describe paths and registry entries; the download requires a network connection. Do not assume the whole Winapp2 format is supported. |
| Tweaks and rollback | Inspect Windows settings and the backups or quarantined items ChipClean has actually recorded. A registry export does not back up personal files. |

Logs, the operations journal and backups are stored locally. Logs may contain usernames, paths and registry keys. Do not upload unedited logs or registry snapshots from a personal machine. Scheduled cleanup, if enabled, is unattended: the interactive confirmation screen is not shown for each run. The scheduled task now runs without elevation and is limited to temporary profile files older than seven days and reviewed browser/shader caches. If a scheduled task has an unknown owner or points to another installation, ChipClean leaves it unchanged; check the task in Windows Task Scheduler. Startup Run/RunOnce entries and Startup folders are read-only in the administrator window until the dedicated user-mode workflow is available. Existing recovery records are retained. Redirected profile Startup folders are not scanned. The legacy File Explorer .reg context menu entry is not installed or removed by this build; open the file manually in the registry editor. ChipClean requires the same interactive Windows account before opening profile data; alternate-account elevation or an unavailable ordinary desktop shell is not supported. Task and service changes require a fresh exact configuration review; unsupported definitions and recovery conflicts remain read-only.

## Build from source

On Windows x64, install [Rust](https://rustup.rs/) and the MSVC C++ build tools with a Windows SDK. The project declares Rust 1.95 as its minimum. From the repository root:

```powershell
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
```

The local build is `target\release\chipclean.exe`; **chipclean-x64.exe** is its name in release assets. Run tests that exercise Windows features in an isolated environment, not against your everyday profile.

## Project

[Contributing](CONTRIBUTING.md) · [Code of Conduct](CODE_OF_CONDUCT.md) · [Release and tag verification](RELEASING.md)

## License

ChipClean's own code is licensed under [Apache-2.0](LICENSE). Dependencies, fonts and optional Winapp2 rules have their own licenses. For the planned Windows build, see the [third-party notices](THIRD_PARTY_NOTICES.txt) and how they are [generated](docs/third-party/README.md). The current tweak catalog identifies Reg Organizer configuration as its source; permission to redistribute that data under Apache-2.0 has not been established here. The legacy catalogue is read-only while a documented per-user replacement is prepared. No settings are reset and old backups are not removed.
