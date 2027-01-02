"""Portable-package fixtures; tests contain no executable code or real user data."""
import importlib.util
from pathlib import Path
import tempfile
import unittest
import warnings
import zipfile

spec = importlib.util.spec_from_file_location("package_windows", Path(__file__).with_name("package_windows.py"))
p = importlib.util.module_from_spec(spec)
spec.loader.exec_module(p)


class PackageTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.sources = [self.root / name for name in ("fixture.exe", "license", "notices")]
        for path, data in zip(self.sources, [b"Binary fixture", b"License fixture\n", b"Notices fixture\n"], strict=True):
            path.write_bytes(data)
        self.output = self.root / "artifacts"
        p.build(*self.sources, self.output)

    def test_exact_members_and_checksums(self):
        p.verify(self.output)
        with zipfile.ZipFile(self.output / p.PORTABLE) as bundle:
            self.assertEqual(tuple(bundle.namelist()), p.MEMBERS)
            for name, original in zip(p.MEMBERS, self.sources, strict=True):
                self.assertEqual(bundle.read(name), original.read_bytes())
        self.assertEqual((self.output / p.SUMS).read_bytes(), p.checksum_manifest(self.output))

    def test_reproducibility(self):
        other = self.root / "other"
        p.build(*self.sources, other)
        for name in p.ASSETS + (p.SUMS,):
            self.assertEqual((self.output / name).read_bytes(), (other / name).read_bytes())

    def test_no_overwriting_existing_directory(self):
        with self.assertRaises(FileExistsError):
            p.build(*self.sources, self.output)
        p.verify(self.output)

    def test_tampered_standalone_file(self):
        (self.output / p.MEMBERS[0]).write_bytes(b"Changed")
        with self.assertRaisesRegex(ValueError, "checksums"):
            p.verify(self.output)
        (self.output / p.SUMS).write_bytes(p.checksum_manifest(self.output))
        with self.assertRaises(ValueError):
            p.verify(self.output)

    def test_extra_or_duplicate_zip_member_even_with_updated_checksums(self):
        with warnings.catch_warnings():
            warnings.simplefilter("ignore", UserWarning)
            with zipfile.ZipFile(self.output / p.PORTABLE, "a") as bundle:
                bundle.writestr(p.MEMBERS[0], b"changed")
        (self.output / p.SUMS).write_bytes(p.checksum_manifest(self.output))
        with self.assertRaisesRegex(ValueError, "ZIP members"):
            p.verify(self.output)

    def test_embedded_or_trailing_extra_zip_bytes_refused(self):
        path = self.output / p.PORTABLE
        path.write_bytes(path.read_bytes() + b"extra fixture")
        (self.output / p.SUMS).write_bytes(p.checksum_manifest(self.output))
        with self.assertRaisesRegex(ValueError, "canonical portable bundle"):
            p.verify(self.output)

    def test_extra_or_missing_release_file(self):
        extra = self.output / "unexpected.txt"
        extra.write_text("fixture")
        with self.assertRaisesRegex(ValueError, "release files"):
            p.verify(self.output)
        extra.unlink()
        (self.output / p.MEMBERS[1]).unlink()
        with self.assertRaisesRegex(ValueError, "release files"):
            p.verify(self.output)



class PackageWorkflowTests(unittest.TestCase):
    def test_release_uses_dispatch_policy_and_compares_signed_license_files(self):
        root = Path(__file__).resolve().parents[1]
        ci = (root / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        policy = ci.split("name: Check out release packaging policy", 1)[1].split(
            "name: Verify native Windows dependency notices", 1)[0]
        self.assertIn("ref: ${{ github.sha }}", policy)
        self.assertIn("path: release-policy", policy)
        self.assertIn("release-policy/tools", ci)
        self.assertIn("python -I (Join-Path $tools 'build_notices.py') --root $env:GITHUB_WORKSPACE --check", ci)
        release = (root / ".github/workflows/release.yml").read_text(encoding="utf-8")
        publish = release.split("\n  publish:", 1)[1]
        self.assertIn("ref: ${{ github.sha }}", publish)
        self.assertIn("python3 -I tools/package_windows.py verify artifacts", publish)
        for source, asset in (("LICENSE", "LICENSE.txt"), ("THIRD_PARTY_NOTICES.txt", "THIRD_PARTY_NOTICES.txt")):
            self.assertIn(f'git show "${{SOURCE_SHA}}:{source}"', publish)
            self.assertIn(f"artifacts/{asset}", publish)
        self.assertIn("gh release create", publish)


if __name__ == "__main__":
    unittest.main()
