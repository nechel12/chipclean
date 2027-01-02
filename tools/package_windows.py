"""Create and verify the portable bundle without executing or extracting any program."""
from __future__ import annotations

import argparse
import hashlib
import io
from pathlib import Path
import stat
import sys
import zipfile

MEMBERS = ("chipclean-x64.exe", "LICENSE.txt", "THIRD_PARTY_NOTICES.txt")
PORTABLE = "chipclean-windows-x64.zip"
SUMS = "SHA256SUMS.txt"
ASSETS = MEMBERS + (PORTABLE,)
STAMP = (1980, 1, 1, 0, 0, 0)


def sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def read_regular(path: Path) -> bytes:
    if path.is_symlink() or not path.is_file():
        raise ValueError(f"expected regular file: {path.name}")
    return path.read_bytes()


def checksum_manifest(directory: Path) -> bytes:
    return "".join(f"{sha(read_regular(directory / name))}  {name}\n"
                   for name in sorted(ASSETS)).encode("ascii")


def canonical_zip(payloads: list[bytes]) -> bytes:
    # Store rather than deflate: fixed bytes and metadata avoid zlib-specific
    # output. Use the same construction at build time and publication.
    stream = io.BytesIO()
    with zipfile.ZipFile(stream, "w", allowZip64=False) as bundle:
        for name, data in zip(MEMBERS, payloads, strict=True):
            entry = zipfile.ZipInfo(name, STAMP)
            entry.create_system = 3
            entry.external_attr = (stat.S_IFREG | 0o644) << 16
            bundle.writestr(entry, data, compress_type=zipfile.ZIP_STORED)
    return stream.getvalue()


def verify(directory: Path) -> None:
    if directory.is_symlink() or not directory.is_dir():
        raise ValueError("expected an artifact directory")
    if set(x.name for x in directory.iterdir()) != set(ASSETS) | {SUMS}:
        raise ValueError("unexpected or incomplete Windows release files")
    if read_regular(directory / SUMS) != checksum_manifest(directory):
        raise ValueError("Windows artifact checksums do not match")
    with zipfile.ZipFile(directory / PORTABLE) as bundle:
        if bundle.comment or tuple(bundle.namelist()) != MEMBERS:
            raise ValueError("unexpected ZIP members or duplicate names")
        for entry in bundle.infolist():
            content = read_regular(directory / entry.filename)
            if (entry.file_size != len(content) or entry.compress_type != zipfile.ZIP_STORED
                    or entry.date_time != STAMP or entry.is_dir() or entry.comment or entry.extra
                    or entry.create_system != 3 or entry.flag_bits & 0x1
                    or (entry.external_attr >> 16) != (stat.S_IFREG | 0o644)):
                raise ValueError(f"unexpected ZIP member metadata: {entry.filename}")
            if bundle.read(entry) != content:
                raise ValueError(f"ZIP member differs from the separate release file: {entry.filename}")
    # Also disallow bytes outside ZIP members or other noncanonical records.
    if read_regular(directory / PORTABLE) != canonical_zip([read_regular(directory / name) for name in MEMBERS]):
        raise ValueError("ZIP bytes differ from the canonical portable bundle")


def build(executable: Path, license_file: Path, notices: Path, directory: Path) -> None:
    # Freeze all source bytes before creating a new output directory. Never use an existing directory.
    payloads = [read_regular(p) for p in (executable, license_file, notices)]
    if not all(payloads):
        raise ValueError("empty binary or license file")
    directory.mkdir()
    for name, data in zip(MEMBERS, payloads, strict=True):
        (directory / name).write_bytes(data)
    (directory / PORTABLE).write_bytes(canonical_zip(payloads))
    (directory / SUMS).write_bytes(checksum_manifest(directory))
    verify(directory)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    steps = parser.add_subparsers(dest="command", required=True)
    pack = steps.add_parser("build")
    pack.add_argument("executable", type=Path)
    pack.add_argument("license", type=Path)
    pack.add_argument("notices", type=Path)
    pack.add_argument("directory", type=Path)
    check = steps.add_parser("verify")
    check.add_argument("directory", type=Path)
    args = parser.parse_args()
    if args.command == "build":
        build(args.executable, args.license, args.notices, args.directory)
    else:
        verify(args.directory)
    print(f"Verified Windows artifacts: {', '.join(ASSETS + (SUMS,))}")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, zipfile.BadZipFile) as err:
        sys.exit(f"Windows package check failed: {err}")
