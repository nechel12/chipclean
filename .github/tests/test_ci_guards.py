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
    def test_windows_build_tree_is_flat_deduplicated_and_keeps_versions(self):
        tree = ("chipclean v0.1.0 (C:\\work\\chipclean)\n"
                "syn v2.0.35 (proc-macro)\n[build-dependencies]\n"
                "cmake v0.1.58\nsyn v2.0.35 (*)\nwin-types v1.0.0-rc.2+meta\n")
        self.assertEqual(wa.windows_packages(tree), {("chipclean", "0.1.0"), ("cmake", "0.1.58"),
                                                    ("syn", "2.0.35"), ("win-types", "1.0.0-rc.2+meta")})
        with self.assertRaises(ValueError):
            wa.windows_packages("serde v1.0.0\n")
        with self.assertRaises(ValueError):
            wa.windows_packages("chipclean v0.1.0\nunexpected output\n")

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
        self.anchor = self.git("rev-parse", "HEAD")
        self.git("update-ref", "refs/remotes/origin/main", self.anchor)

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
        self.assertEqual(release.validate("v1.2.3", self.root, self.anchor),
                         (self.git("rev-parse", "HEAD"), self.git("rev-parse", "refs/tags/v1.2.3")))

    def test_lightweight_and_unsigned_tags(self):
        self.git("tag", "v1.2.3")
        with self.assertRaises(ValueError):
            release.validate("v1.2.3", self.root, self.anchor)
        self.git("tag", "-a", "v1.2.4", "-m", "fixture")
        with self.assertRaises(ValueError):
            release.validate("v1.2.4", self.root, self.anchor)

    def test_wrong_signer_and_key_from_untrusted_commit(self):
        self.git("checkout", "-qb", "candidate")
        self.git("config", "user.signingKey", str(self.other))
        (self.root / release.KEY_PATH).write_bytes(self.other.with_suffix(".pub").read_bytes())
        self.commit()
        self.git("tag", "-s", "v1.2.3", "-m", "fixture")
        self.git("checkout", "--detach", self.anchor)
        with self.assertRaises(subprocess.CalledProcessError):
            release.validate("v1.2.3", self.root, self.anchor)

    def test_valid_signature_outside_policy_commit(self):
        self.git("checkout", "-qb", "candidate")
        self.versions("1.2.4", "1.2.4")
        self.commit()
        self.git("tag", "-s", "v1.2.4", "-m", "fixture")
        self.git("checkout", "--detach", self.anchor)
        with self.assertRaises(subprocess.CalledProcessError):
            release.validate("v1.2.4", self.root, self.anchor)

    def test_lock_version_mismatch_and_tag_alias(self):
        self.versions("1.2.3", "1.2.2")
        self.commit()
        self.anchor = self.git("rev-parse", "HEAD")
        self.git("update-ref", "refs/remotes/origin/main", self.anchor)
        self.git("tag", "-s", "v1.2.3", "-m", "fixture")
        with self.assertRaisesRegex(ValueError, "must agree"):
            release.validate("v1.2.3", self.root, self.anchor)
        self.git("update-ref", "refs/tags/v1.2.4", "refs/tags/v1.2.3")
        with self.assertRaisesRegex(ValueError, "tag name"):
            release.validate("v1.2.4", self.root, self.anchor)

    def test_moving_main_does_not_change_dispatch_trust(self):
        # The branch may advance after a workflow has been dispatched.
        self.git("tag", "-s", "v1.2.3", "-m", "first version")
        self.versions("1.2.4", "1.2.4")
        self.commit()
        self.git("update-ref", "refs/remotes/origin/main", "HEAD")
        self.git("tag", "-s", "v1.2.4", "-m", "later version")
        self.git("checkout", "--detach", self.anchor)
        self.assertEqual(release.validate("v1.2.3", self.root, self.anchor)[0], self.anchor)
        with self.assertRaises(subprocess.CalledProcessError):
            release.validate("v1.2.4", self.root, self.anchor)

    def test_wrong_policy_checkout_refused(self):
        self.git("tag", "-s", "v1.2.3", "-m", "first version")
        self.versions("1.2.4", "1.2.4")
        self.commit()
        with self.assertRaisesRegex(ValueError, "policy checkout"):
            release.validate("v1.2.3", self.root, self.anchor)

    def test_signed_ancestor_of_policy_commit_still_allowed(self):
        previous = self.anchor
        self.git("tag", "-s", "v1.2.3", "-m", "first version")
        self.versions("1.2.4", "1.2.4")
        self.commit()
        self.anchor = self.git("rev-parse", "HEAD")
        self.assertEqual(release.validate("v1.2.3", self.root, self.anchor)[0], previous)


class WorkflowCheckoutTests(unittest.TestCase):
    def test_release_checks_policy_at_dispatch_commit(self):
        workflow = (SCRIPTS.parent / "workflows/release.yml").read_text(encoding="utf-8")
        verify = workflow.split("\n  build:", 1)[0]
        self.assertIn("ref: ${{ github.sha }}", verify)
        self.assertNotIn("ref: main", verify)
        self.assertIn("POLICY_SHA: ${{ github.sha }}", verify)
        self.assertIn('python3 -I .github/scripts/release_tag.py "$RELEASE_TAG" "$POLICY_SHA"', verify)

    def test_audit_policy_and_signed_source_checkout_separate(self):
        workflow = (SCRIPTS.parent / "workflows/security.yml").read_text(encoding="utf-8")
        policy = workflow.split("name: Check out the invoking audit policy", 1)[1].split(
            "name: Check out the source to audit", 1)[0]
        source = workflow.split("name: Check out the source to audit", 1)[1].split(
            "name: Fetch verified cargo-audit", 1)[0]
        self.assertIn("ref: ${{ github.sha }}", policy)
        self.assertNotIn("inputs.source_sha", policy)
        self.assertIn("path: policy", policy)
        self.assertIn("ref: ${{ inputs.source_sha || github.sha }}", source)
        self.assertIn("path: source", source)
        self.assertIn("working-directory: source", workflow)
        self.assertIn("python -I (Join-Path $env:GITHUB_WORKSPACE 'policy/.github/scripts/windows_audit.py')", workflow)
