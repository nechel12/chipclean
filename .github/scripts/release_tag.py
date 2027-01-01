"""Validate an existing SSH-signed tag without executing code from the tag."""

from __future__ import annotations

import os
import re
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path

KEY_PATH = "docs/chipclean-release.pub"
NUMBER = r"(?:0|[1-9][0-9]*)"
PRERELEASE_ID = rf"(?:{NUMBER}|[0-9A-Za-z-]*[A-Za-z-][0-9A-Za-z-]*)"
VERSION = re.compile(rf"v{NUMBER}\.{NUMBER}\.{NUMBER}(?:-{PRERELEASE_ID}(?:\.{PRERELEASE_ID})*)?")
SHA = re.compile(r"[0-9a-f]{40}")


def git(*args: str, root: Path) -> bytes:
    return subprocess.check_output(["git", *args], cwd=root)


def validate(tag: str, root: Path, policy_commit: str) -> tuple[str, str]:
    if not SHA.fullmatch(policy_commit) or git("rev-parse", "HEAD", root=root).decode().strip() != policy_commit:
        raise ValueError("the policy checkout must match the invoking immutable commit")
    if len(tag) > 128 or not VERSION.fullmatch(tag):
        raise ValueError("expected vMAJOR.MINOR.PATCH with an optional SemVer pre-release")
    ref = f"refs/tags/{tag}"
    if git("cat-file", "-t", ref, root=root).strip() != b"tag":
        raise ValueError("release tags must be annotated and signed")
    obj = git("rev-parse", "--verify", ref, root=root).decode().strip()
    if not SHA.fullmatch(obj):
        raise ValueError("unexpected Git object id")
    raw = git("cat-file", "tag", obj, root=root)
    headers, sep, body = raw.partition(b"\n\n")
    h = dict(line.split(b" ", 1) for line in headers.splitlines())
    if not sep or h.get(b"type") != b"commit" or h.get(b"tag") != tag.encode():
        raise ValueError("the tag name and direct commit target must match")
    if not body.rstrip().endswith(b"-----END SSH SIGNATURE-----"):
        raise ValueError("expected an SSH tag signature")
    commit = h.get(b"object", b"").decode("ascii")
    if not SHA.fullmatch(commit) or git("cat-file", "-t", commit, root=root).strip() != b"commit":
        raise ValueError("invalid tag target")
    # Anchor trust to the invoking protected-main commit, not a moving ref
    # or the file in the release tag.
    key = git("show", f"{policy_commit}:{KEY_PATH}", root=root).decode("ascii").strip()
    if "\n" in key or not re.fullmatch(r"ssh-ed25519 [0-9A-Za-z+/]+={0,2}(?: [^\r\n]+)?", key):
        raise ValueError("invalid pinned SSH release key")
    with tempfile.TemporaryDirectory() as temp:
        signers = Path(temp, "allowed_signers")
        signers.write_text("chipclean-release " + key + "\n", encoding="ascii")
        git("-c", "gpg.format=ssh", "-c", f"gpg.ssh.allowedSignersFile={signers}",
            "-c", "gpg.minTrustLevel=fully", "verify-tag", obj, root=root)
    git("merge-base", "--is-ancestor", commit, policy_commit, root=root)
    # Parse TOML as data; do not invoke Cargo or any build script from the tag.
    manifest = tomllib.loads(git("show", f"{commit}:Cargo.toml", root=root).decode())
    lock = tomllib.loads(git("show", f"{commit}:Cargo.lock", root=root).decode())
    version = tag[1:]
    roots = [p for p in lock["package"] if p["name"] == "chipclean" and p.get("source") is None]
    if (manifest["package"]["name"] != "chipclean" or manifest["package"]["version"] != version
            or len(roots) != 1 or roots[0]["version"] != version):
        raise ValueError("release tag, Cargo.toml and local ChipClean package in Cargo.lock must agree")
    return commit, obj


if __name__ == "__main__":
    try:
        commit, obj = validate(sys.argv[1], Path.cwd(), sys.argv[2])
        print(f"Verified {sys.argv[1]}: tag object {obj}, source commit {commit}")
        if out := os.getenv("GITHUB_OUTPUT"):
            with open(out, "a", encoding="utf-8") as out_file:
                out_file.write(f"commit={commit}\nobject={obj}\n")
    except (ValueError, KeyError, IndexError, OSError, subprocess.CalledProcessError) as err:
        raise SystemExit(f"Release refused: {err}") from err
