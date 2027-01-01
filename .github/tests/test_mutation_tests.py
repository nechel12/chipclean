import importlib.util
import json
import stat
import tempfile
import zipfile
import sys
import unittest
from pathlib import Path
from unittest.mock import patch


SCRIPT = Path(__file__).resolve().parents[1] / "scripts" / "mutation_tests.py"
spec = importlib.util.spec_from_file_location("mutation_tests", SCRIPT)
mt = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = mt
spec.loader.exec_module(mt)


class RunnerTests(unittest.TestCase):
    def test_exact_anchors_reject_absent_duplicate_and_noop(self):
        for source, old, new in [(b"ab", "x", "y"), (b"xx", "x", "y"), (b"x", "x", "x")]:
            with self.assertRaises(ValueError):
                mt.replace_once(source, old, new)
        self.assertEqual(mt.replace_once(b"a\r\nb", "a\nb", "c\nd"), b"c\r\nd")

    def test_manifest_has_unique_cases_and_exact_anchors(self):
        root = SCRIPT.parents[2]
        self.assertEqual(len({case.id for case in mt.CASES}), len(mt.CASES))
        for case in mt.CASES:
            with self.subTest(case=case.id):
                data = (root / case.file).read_bytes()
                self.assertNotEqual(data, mt.replace_once(data, case.old, case.new))
                self.assertIn(f"fn {case.test.rsplit('::', 1)[1]}(".encode(), data)

    def test_kills_only_assertion_failure_with_exact_test(self):
        name = "core::tests::decision"
        header = f"\nrunning 1 test\ntest {name} ... "
        ok = header + "ok\n\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured;"
        bad = header + "FAILED\n\ntest result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured;"
        self.assertEqual(mt.test_status(mt.Process(0, ok, "", 1), name), "PASS")
        self.assertEqual(mt.test_status(mt.Process(101, bad + "\nassertion failed: x", "", 1), name), "KILLED")
        self.assertEqual(mt.test_status(mt.Process(101, bad + "\nassertion `left == right` failed", "", 1), name), "KILLED")
        for out, code in [(bad, 101), (bad + "\nassertion failed: x", -1),
                          (ok.replace(name, "different"), 0), ("running 0 tests", 0)]:
            self.assertEqual(mt.test_status(mt.Process(code, out, "", 1), name), "ERROR")
        self.assertEqual(mt.test_status(mt.Process(0, ok, "", 1, True), name), "TIMEOUT")

    def test_compile_failure_is_not_a_kill_and_must_be_fresh(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            exe = directory / "synthetic-harness.exe"
            exe.write_bytes(b"fixture only, never executed")
            root = "path+file:///fixture/source#chipclean@0.1.0"
            event = {"reason": "compiler-artifact", "package_id": root,
                     "target": {"name": "chipclean"}, "profile": {"test": True},
                     "fresh": False, "executable": str(exe)}
            result = lambda code, msg: mt.Process(code, json.dumps(msg), "", 1)
            self.assertEqual(mt.build_result(result(0, event), directory),
                             ("PASS", exe.resolve()))
            self.assertEqual(mt.build_result(result(0, {**event, "fresh": True}), directory),
                             ("ERROR", None))
            error = {"reason": "compiler-message", "package_id": root,
                     "message": {"level": "error"}}
            self.assertEqual(mt.build_result(result(101, error), directory),
                             ("NONCOMPILING", None))
            self.assertEqual(mt.build_result(result(101, {**error, "package_id": "dep"}), directory),
                             ("ERROR", None))
            self.assertEqual(mt.build_result(mt.Process(1, "", "", 10, True), directory),
                             ("TIMEOUT", None))

    def test_archive_rejects_escape_and_symlink(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            archive = root / "files.zip"
            out = root / "unpacked"
            for name in ("../outside", "/absolute", "C:/outside", r"..\outside", "link"):
                with self.subTest(name=name):
                    with zipfile.ZipFile(archive, "w") as f:
                        entry = zipfile.ZipInfo(name)
                        if name == "link":
                            entry.create_system = 3
                            entry.external_attr = (stat.S_IFLNK | 0o777) << 16
                        f.writestr(entry, "fixture")
                    with self.assertRaises(ValueError):
                        mt.extract_archive(archive, out)
                    self.assertFalse(out.exists())
            with zipfile.ZipFile(archive, "w") as f:
                f.writestr("src/example.rs", "fixture")
            mt.extract_archive(archive, out)
            self.assertEqual((out / "src/example.rs").read_text(), "fixture")

    def test_non_native_or_unconfirmed_invocation_is_refused(self):
        with patch.object(mt.sys, "platform", "win32"):
            with self.assertRaises(SystemExit):
                mt.main(["--report-dir", "unused"])
        with patch.object(mt.sys, "platform", "linux"):
            with self.assertRaises(SystemExit):
                mt.main(["--disposable-windows", "--report-dir", "unused"])


if __name__ == "__main__":
    unittest.main()
