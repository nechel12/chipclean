# Supported Winapp2 rules

Community rules are currently **scan-only**. The app does not run cleanup for these sections until a per-object execution plan has been reviewed.

ChipClean reads Winapp2 as data. It evaluates a subset of the upstream [file rule format](https://github.com/MoscaDotTo/Winapp2/blob/f967330a5cf0e701954fb51726e85722d0d36487/winapp2ool/handlers/winapp2/fileKeyParams2/fileKeyParams2.vb) and [exclusion format](https://github.com/MoscaDotTo/Winapp2/blob/f967330a5cf0e701954fb51726e85722d0d36487/winapp2ool/handlers/winapp2/excludeKeyParams2/excludeKeyParams2.vb). No Winapp2 database is bundled.

- `FileKeyN=directory|mask1;mask2` matches files immediately inside each matching directory. `|RECURSE` adds subdirectories. A directory matching a filename mask is not itself a file. `*.*` also matches names without extensions.
- `RegKeyN=HKCU\path|name` (or `HKLM`) targets a named value only. Bare keys, registry wildcards and whole-subtree operations are not implemented.
- `ExcludeKeyN=FILE|directory|name` and `PATH|directory|mask` are case-insensitive. The directory can end in `\`; multiple masks are separated by `;`. ChipClean also protects matching names in descendants. A directory exclusion without a mask protects the directory and everything below it. A `REG` exclusion protects the specified key and descendants, even when it names only one value. This can leave extra data untouched.
- `Detect` supports registry-key existence; `DetectFile` supports local paths. Multiple supported detectors are alternatives. No detector means that the entry is eligible, not automatically selected. Only recognized Windows known folders are expanded; an unresolved location disables the affected section.
- If a section contains an unsupported or malformed directive, **the entire section is skipped**, not just the unrecognized line. Examples include `REMOVESELF`, `REGEX`, `DetectOS`, commands, duplicate keys and unknown exclusion types. The load result reports the count and names the first skipped section. A recognized section can still be absent because no detection condition matches the machine.

The database limit is 20 MiB for downloads and local files. Validation checks encoding and section syntax before replacing a downloaded database; it does not run cleanup rules or check which applications are installed.
