# Windows third-party notices

[THIRD_PARTY_NOTICES.txt](../../THIRD_PARTY_NOTICES.txt) records the source crate and upstream terms for the Windows x64 Cargo **normal/build** dependency graph. Its package index points to full copyright and license texts. Identical texts appear once. The result is a conservative build inventory, not a byte-level map of which compiled functions survive linking.

The file is generated from verified, locked crates. The resolver is offline and compiles nothing. The authoritative graph uses the **native Windows x64 MSVC host and target**: Cargo resolves build tools and proc macros for the host, so a Linux cross-build can differ even with the same target and lock. For this lock, jobserver 0.1.35 selects getrandom on Windows, libc on Unix. To regenerate from the repository root on Windows x64 with Python 3.11+ and Cargo:

```sh
cargo fetch --locked --target x86_64-pc-windows-msvc
python tools/build_notices.py
python tools/build_notices.py --check
python tools/test_build_notices.py
```

Generate and check it on the **native Windows x64 release runner** before distribution. A normal CI run checks before compiling, and every packaging run checks again afterwards. A mismatch fails CI and retains the exact generated candidate, resolved graph, file hashes and unified diff in a separate `windows-notice-diagnostics` artifact. Review those differences; do not approve a new hash alone. The committed [native graph record](windows-native-graph.json) binds the native package inventory and relevant font/SQLite features to the exact Cargo.toml and Cargo.lock SHA-256. Native CI compares it against its real resolved graph as well as the entire notice. On a non-Windows host, you may inspect and reproduce the recorded notices from the same verified crate archives with `python tools/build_notices.py --check --recorded-native-graph`; this mode is rejected on the native release host and does not replace a real native CI check. Fetch the listed crate versions first. A change to Cargo.lock, bundled fonts, SQLite configuration, a crate's license or its source revision needs a fresh review. For a dependency, manifest or lock change, regenerate on the native host and commit both the reviewed graph record and notice. Keep ChipClean's own [Apache license](../../LICENSE) with the distributed program as well; this notice does not replace it.

## Where the texts come from

- The generator checks each published archive against its SHA-256 in Cargo.lock before reading it; it does not unpack files or execute crate code. It reads packaged license, copyright and notice files. Absent root licenses are recovered from the same upstream revision recorded by the published crate. Reviewed supplemental files, source revisions, Git blob IDs and SHA-256 values are in [sources.json](sources.json). The generator stops for missing evidence rather than supplying a generic license.
- In addition to crate licenses, the file includes the four epaint font notices, the Phosphor Regular icon font's upstream MIT notice, font name-table copyright entries, the bundled SQLite source declaration, and the GL/WGL registry headers. The current Phosphor font is byte-for-byte identical to [the upstream v2.1.1 font](https://github.com/phosphor-icons/web/blob/9634e6f3bccabbc1bf2c59dc283abd283d00946d/src/regular/Phosphor.ttf); the Rust wrapper's own MIT license is not automatically the font attribution.
- The package index links to each exact version's crates.io source and records its archive digest, including the MPL-2.0 option-ext crate. Obtain the upstream source form from those versioned links; retain the corresponding terms and notices.
- Segoe UI is read from the user's Windows installation. No Segoe font is copied here or packaged. Rules downloaded separately are not part of this inventory.
- Resolving dependency notices does not establish a right to distribute the existing Reg Organizer-derived tweak catalog. That is a separate release decision; do not treat a successful notice check as legal clearance.

## По-русски

[Ведомость](../../THIRD_PARTY_NOTICES.txt) перечисляет исходные пакеты Windows x64 и полные тексты лицензий и уведомлений, включая встроенные шрифты. Здесь есть и инструменты сборки: список не означает, что весь код каждого пакета попал в EXE. Команды выше пересобирают ведомость без исполнения кода сторонних пакетов именно на Windows x64 MSVC. При кросс-сборке Linux зависимости инструментов сборки могут отличаться; проверка сохранённого Windows-графа на другом хосте возможна только как отдельная проверка воспроизводимости, а не как замена нативного CI. Лицензия ChipClean не подменяет лицензии зависимостей. Segoe UI берётся из установленной Windows и не поставляется с программой. Право распространять каталог твиков проверяется отдельно.
