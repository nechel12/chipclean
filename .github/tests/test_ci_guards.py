"""Read-only policy tests against fake graphs and disposable local Git repositories."""

from __future__ import annotations

import importlib.util
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parents[1] / "scripts"


def module(name):
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / f"{name}.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


release = module("release_tag")
wa = module("windows_audit")


class AuditTests(unittest.TestCase):
    def test_dependency_reachable_via_target_filtered_edges(self):
        meta = {"workspace_members": ["app"], "packages": [
            {"id": x, "name": x, "version": "1"} for x in ["app", "build", "win", "linux"]
        ], "resolve": {"nodes": [
            {"id": "app", "deps": [{"pkg": "build"}]},
            {"id": "build", "deps": [{"pkg": "win"}]}, {"id": "win", "deps": []},
        ]}}
        self.assertEqual(wa.windows_packages(meta), {("app", "1"), ("build", "1"), ("win", "1")})
        meta["resolve"]["nodes"].pop()
        with self.assertRaises(KeyError):
            wa.windows_packages(meta)

    def test_vulnerabilities_and_warnings_are_distinct(self):
        def row(name):
            return {"package": {"name": name, "version": "1"}, "advisory": {"id": "TEST-001"}}
        data = {"vulnerabilities": {"list": [row("win"), row("other")], "count": 2},
                "warnings": {"unmaintained": [row("win")], "unsound": [row("win")],
                             "yanked": [{"package": {"name": "other", "version": "1"}}]}}
        checks = wa.classify(data, {("win", "1")})
        self.assertEqual([wa.blocks(k, r) for k, r, _ in checks], [True, False, False, True, False])
        self.assertTrue(checks[-1][-1].startswith("yanked:"))

    def test_incomplete_report_is_not_clean(self):
        with self.assertRaises(ValueError):
            list(wa.entries({"vulnerabilities": {"list": [], "count": 1}, "warnings": {}}))

    def test_semver(self):
        for good in ("v0.1.1", "v2.0.0-rc.2", "v1.2.3-beta-1"):
            self.assertIsNotNone(release.VERSION.fullmatch(good))
        for bad in ("v01.2.3", "v1.2.3-00", "main", "v1.2", "v1.2.3/foo"):
            self.assertIsNone(release.VERSION.fullmatch(bad))


class TagTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        base = Path(self.temp.name)
        self.root = base / "repo"
        self.root.mkdir()
        self.trusted = base / "fixture-signing"
        self.other = base / "fixture-other"
        for key in (self.trusted, self.other):
            subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(key)], check=True)
        self.git("init", "--quiet", "-b", "main")
        self.git("config", "user.name", "Release Fixture")
        self.git("config", "user.email", "fixture@example.invalid")
        self.git("config", "gpg.format", "ssh")
        self.git("config", "user.signingKey", str(self.trusted))
        (self.root / "docs").mkdir()
        (self.root / release.KEY_PATH).write_bytes(self.trusted.with_suffix(".pub").read_bytes())
        self.versions("1.2.3", "1.2.3")
        self.commit()
        self.git("update-ref", release.MAIN, "HEAD")

    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.root, stderr=subprocess.PIPE).decode().strip()

    def versions(self, manifest, lock):
        (self.root / "Cargo.toml").write_text(f'[package]\nname="chipclean"\nversion="{manifest}"\n')
        (self.root / "Cargo.lock").write_text(f'[[package]]\nname="chipclean"\nversion="{lock}"\n')

    def commit(self):
        self.git("add", ".")
        self.git("commit", "-qm", "Synthetic release fixture")

    def test_signed_matching_tag(self):
        self.git("tag", "-s", "v1.2.3", "-m", "fixture")
        self.assertEqual(release.validate("v1.2.3", self.root),
                         (self.git("rev-parse", "HEAD"), self.git("rev-parse", "refs/tags/v1.2.3")))

    def test_lightweight_and_unsigned_tags(self):
        self.git("tag", "v1.2.3")
        with self.assertRaises(ValueError):
            release.validate("v1.2.3", self.root)
        self.git("tag", "-a", "v1.2.4", "-m", "fixture")
        with self.assertRaises(ValueError):
            release.validate("v1.2.4", self.root)

    def test_wrong_signer_and_key_from_untrusted_commit(self):
        self.git("checkout", "-qb", "candidate")
        self.git("config", "user.signingKey", str(self.other))
        (self.root / release.KEY_PATH).write_bytes(self.other.with_suffix(".pub").read_bytes())
        self.commit()
        self.git("tag", "-s", "v1.2.3", "-m", "fixture")
        with self.assertRaises(subprocess.CalledProcessError):
            release.validate("v1.2.3", self.root)

    def test_valid_signature_outside_main(self):
        self.git("checkout", "-qb", "candidate")
        self.versions("1.2.4", "1.2.4")
        self.commit()
        self.git("tag", "-s", "v1.2.4", "-m", "fixture")
        with self.assertRaises(subprocess.CalledProcessError):
            release.validate("v1.2.4", self.root)

    def test_lock_version_mismatch_and_tag_alias(self):
        self.versions("1.2.3", "1.2.2")
        self.commit()
        self.git("update-ref", release.MAIN, "HEAD")
        self.git("tag", "-s", "v1.2.3", "-m", "fixture")
        with self.assertRaisesRegex(ValueError, "must agree"):
            release.validate("v1.2.3", self.root)
        self.git("update-ref", "refs/tags/v1.2.4", "refs/tags/v1.2.3")
        with self.assertRaisesRegex(ValueError, "tag name"):
            release.validate("v1.2.4", self.root)
