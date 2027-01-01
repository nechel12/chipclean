"""Generate offline Windows license notices from the exact Cargo.lock and verified .crates.

No archives are extracted and no build scripts are run. Fetch the locked dependencies first.
"""
from __future__ import annotations

import argparse
import collections
import difflib
import hashlib
import io
import json
import os
from pathlib import Path, PurePosixPath
import re
import struct
import subprocess
import sys
import tarfile
import tomllib

TARGET = "x86_64-pc-windows-msvc"
GRAPH_RECORD = Path("docs/third-party/windows-native-graph.json")
REQUIRED_FEATURE_PACKAGES = {"egui-phosphor", "epaint_default_fonts", "libsqlite3-sys"}
REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"
MAX_TEXT = 2 * 1024 * 1024
LICENSE_NAME = re.compile(r"^(?:(?:license|licence|copying|notices?|copyright|unlicense|ofl|ufl)(?:$|[._-])|.*-(?:license|licence)(?:$|[._-]))", re.I)
TREE_LINE = re.compile(r"([a-zA-Z0-9][a-zA-Z0-9_-]*) v([0-9]+\.[0-9]+\.[0-9]+(?:-[a-zA-Z0-9.-]+)?(?:\+[a-zA-Z0-9.-]+)?)(?:\s+.*)?")

def sha(data):
    return hashlib.sha256(data).hexdigest()

def graph(tree):
    result = set()
    for line in tree.splitlines():
        line = line.strip()
        if not line or line == "[build-dependencies]":
            continue
        match = TREE_LINE.fullmatch(line)
        if not match:
            raise ValueError(f"unrecognized cargo tree row: {line!r}")
        result.add(match.groups())
    if sum(name == "chipclean" for name, _ in result) != 1 or len(result) < 2:
        raise ValueError("incomplete Windows dependency graph")
    return sorted(item for item in result if item[0] != "chipclean")

def resolved_graph(tree):
    rows = []
    features = collections.defaultdict(set)
    for raw in tree.splitlines():
        if not raw.strip() or raw.strip() == "[build-dependencies]":
            continue
        if "|" not in raw:
            raise ValueError(f"missing resolved Cargo features: {raw!r}")
        name, flags = raw.rsplit("|", 1)
        match = TREE_LINE.fullmatch(name.strip())
        if not match:
            raise ValueError(f"unrecognized Cargo package: {name!r}")
        flags = flags.removesuffix(" (*)").strip()
        features[match[1]].update(x for x in flags.split(",") if x)
        rows.append(name.strip())
    packages = graph("\n".join(rows))
    required = {name: sorted(features[name]) for name in sorted(REQUIRED_FEATURE_PACKAGES)}
    validate_features(packages, required)
    return packages, required


def checked_graph(tree):
    return resolved_graph(tree)[0]


def validate_features(packages, required):
    if set(required) != REQUIRED_FEATURE_PACKAGES or not REQUIRED_FEATURE_PACKAGES <= {n for n, _ in packages}:
        raise ValueError("review a change to bundled fonts or SQLite")
    for flags in required.values():
        if not isinstance(flags, list) or not all(isinstance(f, str) and f for f in flags) or flags != sorted(set(flags)):
            raise ValueError("invalid recorded feature list")
    phosphor = set(required["egui-phosphor"])
    if "regular" not in phosphor or phosphor - {"default", "regular"}:
        raise ValueError("review enabled Phosphor font variants")
    sqlite = required["libsqlite3-sys"]
    if "bundled" not in sqlite or any("sqlcipher" in f for f in sqlite):
        raise ValueError("review the bundled SQLite variant")


def graph_record(root, packages, features):
    validate_features(packages, features)
    return {"schema": 1, "host": TARGET, "target": TARGET,
            "cargo_lock_sha256": sha((root/"Cargo.lock").read_bytes()),
            "cargo_manifest_sha256": sha((root/"Cargo.toml").read_bytes()),
            "packages": [list(row) for row in packages], "required_features": features}


def graph_record_bytes(record):
    return (json.dumps(record, indent=2, sort_keys=True, ensure_ascii=False) + "\n").encode()


def read_recorded_graph(root, data):
    record = json.loads(data)
    rows = record["packages"]
    if not isinstance(rows, list) or not rows:
        raise ValueError("empty recorded native graph")
    packages = []
    for row in rows:
        if (not isinstance(row, list) or len(row) != 2 or not all(isinstance(x, str) for x in row)
                or TREE_LINE.fullmatch(f"{row[0]} v{row[1]}") is None
                or row[0] == "chipclean" or any(c.isspace() for x in row for c in x)):
            raise ValueError("invalid recorded package identity")
        packages.append(tuple(row))
    if packages != sorted(set(packages)):
        raise ValueError("recorded package list must be sorted and unique")
    expected = graph_record(root, packages, record["required_features"])
    if record != expected or data != graph_record_bytes(expected):
        raise ValueError("recorded native graph does not match the manifest, lock, host or canonical format")
    return packages


def rust_host(root):
    info = subprocess.check_output(["rustc", "-vV"], cwd=root).decode()
    hosts = [line.removeprefix("host: ") for line in info.splitlines() if line.startswith("host: ")]
    if len(hosts) != 1:
        raise ValueError("cannot identify the Rust build host")
    return hosts[0]

def checked_archive(node, cache):
    name, version = node["name"], node["version"]
    if node.get("source") != REGISTRY or not re.fullmatch(r"[a-f0-9]{64}", node.get("checksum", "")):
        raise ValueError(f"unsupported or unpinned package: {name} {version}")
    for path in sorted(cache.glob(f"*/{name}-{version}.crate")):
        data = path.read_bytes()
        if sha(data) == node["checksum"]:
            return data
    raise ValueError(f"missing checksum-matching .crate: {name} {version}; run cargo fetch --locked --target {TARGET}")

def text_file(data, label):
    if not data or len(data) > MAX_TEXT or b"\0" in data:
        raise ValueError(f"invalid or oversized notice: {label}")
    try:
        text = data.decode("utf-8-sig").replace("\r\n", "\n").replace("\r", "\n")
    except UnicodeError as err:
        raise ValueError(f"non-UTF-8 notice {label}; review manually") from err
    if not text.strip():
        raise ValueError(f"empty notice: {label}")
    return text if text.endswith("\n") else text + "\n"

def font_names(data):
    """Preserve copyright and licensing fields from verified, bundled TrueType fonts."""
    if len(data) < 12:
        raise ValueError("short font directory")
    count = struct.unpack_from(">H", data, 4)[0]
    table = None
    for i in range(count):
        tag, _, start, size = struct.unpack_from(">4sIII", data, 12 + 16*i)
        if tag == b"name":
            if start + size > len(data):
                raise ValueError("font name table outside file")
            table = data[start:start+size]
            break
    if table is None:
        raise ValueError("font has no name table")
    _, count, offset = struct.unpack_from(">HHH", table)
    result = set()
    for i in range(count):
        platform, encoding, _lang, name_id, length, start = struct.unpack_from(">HHHHHH", table, 6+12*i)
        if name_id not in {0, 13, 14}:
            continue
        if offset+start+length > len(table):
            raise ValueError("font name outside name table")
        raw = table[offset+start:offset+start+length]
        if platform in {0, 3}:
            value = raw.decode("utf-16-be")
        elif platform == 1 and encoding == 0:
            value = raw.decode("mac_roman")
        else:
            raise ValueError("unrecognized font-name encoding; review the bundled font")
        if value.strip():
            result.add((name_id, value.strip()))
    return "".join(f"name ID {idx}: {v}\n" for idx,v in sorted(result))

def collect_archive(data, node):
    """Read (never extract) checked crate members. Reject malformed or ambiguous paths."""
    name, version = node["name"], node["version"]
    prefix = f"{name}-{version}/"
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as archive:
        by_path = {}
        for file in archive:
            if not file.name.startswith(prefix):
                raise ValueError(f"unexpected crate entry: {name} {file.name}")
            path = file.name[len(prefix):]
            if not file.isfile():
                continue
            if (not path or path in by_path or "\\" in path or
                    any(part in {"", ".", ".."} for part in path.split("/"))):
                raise ValueError(f"ambiguous crate path: {name} {path}")
            by_path[path] = file

        def read(path, limit=MAX_TEXT):
            member = by_path[path]
            if member.size > limit:
                raise ValueError(f"oversized entry: {name} {path}")
            return archive.extractfile(member).read()

        def prefix_bytes(path, limit):
            return archive.extractfile(by_path[path]).read(limit)

        manifest = tomllib.loads(read("Cargo.toml").decode())["package"]
        if (manifest["name"], manifest["version"]) != (name, version):
            raise ValueError("Cargo.lock identity does not match the archive")
        records = {}
        root_license = False
        declared_file = manifest.get("license-file", "").removeprefix("./")
        if declared_file and declared_file not in by_path:
            raise ValueError(f"declared license file absent: {name} {declared_file}")
        for path in sorted(by_path):
            p = PurePosixPath(path)
            if (LICENSE_NAME.match(p.name) or path == declared_file or
                    any(x.lower() in {"licenses", "licences", "notices"} for x in p.parts[:-1]) or
                    (name == "epaint_default_fonts" and path == "fonts/Hack-Regular.txt")):
                records[path] = text_file(read(path), f"{name}:{path}")
                root_license |= len(p.parts) == 1 or path == declared_file
        vcs = (json.loads(read(".cargo_vcs_info.json"))["git"].get("sha1")
               if ".cargo_vcs_info.json" in by_path else None)

        if name in {"accesskit", "accesskit_consumer", "accesskit_windows", "accesskit_winit"}:
            # Their upstream root MIT file omits copyright lines carried in the source files.
            heads = set()
            for path in sorted(k for k in by_path if k.startswith("src/") and k.endswith(".rs")):
                head = prefix_bytes(path, 8192).decode("utf-8", errors="ignore")
                heads.update(line[3:].strip() for line in head.splitlines() if line.startswith("// Copyright "))
            if not heads:
                raise ValueError(f"review changed copyright notices in {name}")
            records["src/*.rs (source copyright notices)"] = "\n".join(sorted(heads)) + "\n"

        # These are actually compiled in the application, not generic fonts installed on Windows.
        if name == "epaint_default_fonts":
            expected = {"Hack-Regular.ttf": "Hack-Regular.txt", "NotoEmoji-Regular.ttf": "OFL.txt",
                        "Ubuntu-Light.ttf": "UFL.txt", "emoji-icon-font.ttf": "emoji-icon-font-mit-license.txt"}
            if {k for k in by_path if k.startswith("fonts/") and k.lower().endswith(".ttf")} != {"fonts/"+k for k in expected}:
                raise ValueError("changed epaint fonts: review their terms before packaging")
            for font, notice in expected.items():
                if "fonts/"+notice not in records:
                    raise ValueError(f"no notice for bundled font {font}")
                metadata = font_names(read("fonts/"+font))
                if metadata:
                    records["fonts/"+font+" (name table)"] = metadata
        if name == "khronos_api":
            # The Windows GL bindings are generated from these API registries.
            for path in ("api/xml/gl.xml", "api/xml/wgl.xml"):
                header = prefix_bytes(path, 16000).decode("utf-8")
                match = re.search(r"<comment>\s*(.*?)\s*</comment>", header, re.S)
                if not match or "Copyright" not in match[1]:
                    raise ValueError(f"review changed Khronos registry copyright: {path}")
                records[path + " (registry header)"] = match[1] + "\n"
        if name == "libsqlite3-sys":
            # Cargo enables bundled SQLite (not SQLCipher); preserve the source declaration too.
            path = "sqlite3/sqlite3.c"
            header = prefix_bytes(path, 16000).decode("utf-8")
            match = re.search(r"^\*\* The author disclaims copyright.*?^\*\*    May you share freely, never taking more than you give\.$", header, re.M | re.S)
            if not match:
                raise ValueError("review changed SQLite source declaration")
            records[path + " (source declaration)"] = re.sub(r"^\*\* ?", "", match[0], flags=re.M) + "\n"
        font_sha = None
        if name == "egui-phosphor":
            data = read("res/Phosphor.ttf")
            font_sha = sha(data)
            records["res/Phosphor.ttf (name table)"] = font_names(data)
        return manifest, vcs, root_license, records, font_sha

def supplement(s, folder):
    name = s["local"]
    if PurePosixPath(name).name != name or "\\" in name:
        raise ValueError("invalid supplemental file name")
    data = (folder/"supplements"/name).read_bytes()
    git_id = hashlib.sha1(b"blob "+str(len(data)).encode()+b"\0"+data, usedforsecurity=False).hexdigest()
    if sha(data) != s["sha256"] or git_id != s["git_blob"]:
        raise ValueError(f"checksum mismatch for supplement {name}")
    url = f'https://github.com/{s["repo"]}/blob/{s["ref"]}/{s["path"]}'
    return url, text_file(data, name)

def render(root, cache, packages):
    lock = (root/"Cargo.lock").read_bytes()
    nodes = collections.defaultdict(list)
    for p in tomllib.loads(lock.decode())["package"]:
        nodes[p["name"], p["version"]].append(p)
    folder = root/"docs/third-party"
    cfg = json.loads((folder/"sources.json").read_text(encoding="utf-8"))
    by_ref = collections.defaultdict(list)
    for source in cfg["sources"]:
        by_ref[source["ref"]].append(source)
    parts = ["ChipClean | Third-party notices for the Windows x64 build", "",
             "Native build host and target: " + TARGET, "Cargo.lock SHA-256: " + sha(lock),
             f"External package versions in Cargo's Windows normal/build graph: {len(packages)}",
             "This is a conservative inventory: it includes build tools and proc macros,",
             "not a claim that every listed package is linked into the executable.",
             "Build input: native Windows Cargo tree --locked --offline --target x86_64-pc-windows-msvc --edges normal,build.",
             "Build/proc-macro dependencies follow the Windows host, not a Linux cross-compilation host.",
             "License expressions are the upstream crates' declarations, not ChipClean's license.",
             "Local Segoe UI files are not included. Separately downloaded Winapp2 rules and",
             "the project's tweak catalog are not licensed by this document.", "",
             "Fonts: Hack Regular (Hack-Regular.txt); Noto Emoji (OFL.txt); Ubuntu Light (UFL.txt);",
             "emoji-icon-font (emoji-icon-font-mit-license.txt); Phosphor Regular (upstream icon MIT).",
             "SQLite: the bundled sqlite3.c declaration is listed with libsqlite3-sys.", "",
             "Package index (notice IDs refer to the full texts below)", ""]
    texts = {}
    refs = set()
    for n,v in packages:
        if len(nodes[n,v]) != 1:
            raise ValueError(f"missing or ambiguous locked package: {n} {v}")
        node = nodes[n,v][0]
        manifest, vcs, has_root, records, font_sha = collect_archive(checked_archive(node, cache), node)
        key = f"{n}@{v}"
        extras = cfg["missing_package_roots"].get(key)
        if extras:
            if vcs != extras or extras not in by_ref:
                raise ValueError(f"review upstream revision for {key}")
            for s in by_ref[extras]:
                link, content = supplement(s, folder)
                records[link] = content
            refs.add(key)
            has_root = True
        if key == cfg["phosphor"]["package"]:
            font = cfg["phosphor"]
            if font_sha != font["font_sha256"]:
                raise ValueError("bundled Phosphor font changed; check the upstream match")
            if not by_ref.get(font["ref"]):
                raise ValueError("missing upstream Phosphor font license")
            for s in by_ref[font["ref"]]:
                link, content = supplement(s, folder)
                records[link + " (Phosphor Regular font)"] = content
            refs.add(key)
        elif n == "egui-phosphor":
            raise ValueError("review the updated icon crate/font against its upstream release")
        if not records or not has_root:
            raise ValueError(f"review a missing root license for {key}")
        expression = manifest.get("license") or manifest.get("license-file") or "(not declared)"
        parts.extend([f"{n} {v} | declared: {expression}",
                      f"  https://crates.io/crates/{n}/{v} | .crate SHA-256 {node['checksum']}"])
        for path, content in sorted(records.items()):
            digest = sha(content.encode())
            texts[digest] = content
            parts.append(f"  {digest} | {path}")
    if refs != set(cfg["missing_package_roots"]) | {cfg["phosphor"]["package"]}:
        raise ValueError("unused supplemental records: update the mapping after dependency changes")
    parts += ["", f"Complete notices ({len(texts)} distinct texts; IDs hash UTF-8 with LF line endings)", ""]
    for digest, content in sorted(texts.items()):
        parts.extend(["="*72, digest, "", content])
    return "\n".join(parts).encode("utf-8")

def mismatch_diagnostics(directory, generated, committed, tree, root):
    """Keep the exact verified candidate and evidence without accepting a stale notice."""
    directory.mkdir(parents=True, exist_ok=True)
    (directory/"native-generated-notices.txt").write_bytes(generated)
    (directory/"cargo-tree-windows.txt").write_bytes(tree.encode("utf-8"))
    lock = (root/"Cargo.lock").read_bytes()
    package_rows = checked_graph(tree)
    report = {
        "target": TARGET,
        "lock_sha256": sha(lock),
        "lock_bytes": len(lock),
        "lock_crlf_count": lock.count(b"\r\n"),
        "committed_sha256": sha(committed) if committed is not None else None,
        "generated_sha256": sha(generated),
        "committed_bytes": len(committed) if committed is not None else None,
        "generated_bytes": len(generated),
        "resolved_package_versions": package_rows,
        "python_version": sys.version.split()[0],
        "cargo_version": subprocess.check_output(["cargo", "--version"], cwd=root).decode().strip(),
    }
    (directory/"notice-diagnostic.json").write_bytes((json.dumps(report, indent=2, ensure_ascii=False)+"\n").encode())
    if committed is not None:
        delta = list(difflib.unified_diff(
            committed.decode("utf-8").splitlines(keepends=True),
            generated.decode("utf-8").splitlines(keepends=True),
            fromfile="committed", tofile="native-generated",
        ))
        (directory/"native-notices.diff").write_bytes("".join(delta).encode("utf-8"))
        print(f"Native notice diagnostic: {len(package_rows)} external package versions; lock SHA-256 {report['lock_sha256']}")
        if delta:
            print("Notice difference (first 80 lines; full diff is retained):")
            print("".join(delta[:80]), end="")


def main(argv=None):
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--check", action="store_true", help="compare rather than overwrite")
    cli.add_argument("--output", type=Path, default=Path("THIRD_PARTY_NOTICES.txt"))
    cli.add_argument("--root", type=Path, help="source checkout to verify (defaults to this repository)")
    cli.add_argument("--diagnostic-dir", type=Path, help="retain the exact candidate and graph on a check mismatch")
    cli.add_argument("--recorded-native-graph", action="store_true",
                     help="offline off-host review only: reproduce the recorded Windows graph, not native CI")
    args = cli.parse_args(argv)
    root = args.root.resolve() if args.root else Path(__file__).resolve().parents[1]
    out = args.output if args.output.is_absolute() else root/args.output
    record_path = root/GRAPH_RECORD
    host = rust_host(root)
    tree = None
    if args.recorded_native_graph:
        if not args.check or host == TARGET:
            raise ValueError("recorded graph mode is only for --check on a non-native host")
        record_bytes = record_path.read_bytes()
        packages = read_recorded_graph(root, record_bytes)
        print(f"Off-host review ({host}): reproducing recorded native Windows dependency notices, not measuring the native graph.")
    else:
        if host != TARGET:
            raise ValueError("authoritative notice generation requires native Windows x64 MSVC; use --check --recorded-native-graph for off-host review")
        tree = subprocess.check_output(["cargo","tree","--locked","--offline","--color","never",
            "--target",TARGET,"--edges","normal,build","--prefix","none","--format","{p}|{f}"],cwd=root).decode()
        packages, features = resolved_graph(tree)
        record_bytes = graph_record_bytes(graph_record(root, packages, features))
    cache = Path(os.environ.get("CARGO_HOME") or Path.home()/".cargo")/"registry/cache"
    result = render(root, cache, packages)
    if args.check:
        committed = out.read_bytes() if out.is_file() else None
        recorded = record_path.read_bytes() if record_path.is_file() else None
        if committed != result or recorded != record_bytes:
            if args.diagnostic_dir is not None and tree is not None:
                mismatch_diagnostics(args.diagnostic_dir, result, committed, tree, root)
                (args.diagnostic_dir/"windows-native-graph.json").write_bytes(record_bytes)
                if recorded is not None:
                    (args.diagnostic_dir/"committed-native-graph.json").write_bytes(recorded)
            current = sha(committed) if committed is not None else "missing"
            raise ValueError(f"notices or native graph are stale or absent (committed {current}, generated {sha(result)})")
    else:
        record_path.write_bytes(record_bytes)
        out.write_bytes(result)
    print(f"{out.name}: {len(result)} bytes, SHA-256 {sha(result)}")

if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, TypeError, struct.error, tarfile.TarError, subprocess.CalledProcessError) as err:
        sys.exit(f"Notice check failed: {err}")
