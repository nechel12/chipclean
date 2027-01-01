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
        prefix = header + f"FAILED\n\nfailures:\n\n---- {name} stdout ----\n\n"
        panic = f"thread '{name}' (123) panicked at src/core.rs:10:9:\n"
        suffix = f"\n\nfailures:\n    {name}\n\ntest result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured;"
        self.assertEqual(mt.test_status(mt.Process(0, ok, "", 1), name), "PASS")
        for assertion in ("assertion failed: x", "assertion `left == right` failed"):
            out = prefix + panic + assertion + suffix
            self.assertEqual(mt.test_status(mt.Process(101, out, "", 1), name), "KILLED")
            self.assertEqual(mt.test_status(mt.Process(101, out.replace("\n", "\r\n"), "", 1), name),
                             "KILLED")
        for out, err, code in [
            (prefix + "assertion failed: x" + suffix, "", 101),
            (prefix + panic + "arbitrary panic" + suffix + "\nassertion failed: x", "", 101),
            (prefix + panic + "arbitrary panic" + suffix, "assertion failed: x", 101),
            (prefix + panic.replace(name, "unrelated-worker") + "assertion failed: x" + suffix, "", 101),
            (prefix + panic + "assertion failed: x" + suffix, "", -1),
            (prefix.replace(f"---- {name} stdout ----", "---- other stdout ----")
             + panic + "assertion failed: x" + suffix, "", 101),
            (prefix + panic + "assertion failed: x\n"
             + "thread 'unrelated-worker' panicked at fixture.rs:3:4:\n"
             + "assertion failed: other" + suffix, "", 101),
            (ok.replace(name, "different"), "", 0),
            ("running 0 tests", "", 0),
        ]:
            with self.subTest(out=out, code=code):
                self.assertEqual(mt.test_status(mt.Process(code, out, err, 1), name), "ERROR")
        self.assertEqual(mt.test_status(mt.Process(0, ok, "", 1, True), name), "TIMEOUT")

    def test_deadline_clamps_and_prevents_starting_new_children(self):
        budget = mt.Budget(120)
        with patch.object(mt.time, "monotonic", return_value=100):
            self.assertEqual(budget.clamp(60), 20)
            self.assertEqual(budget.clamp(8), 8)
        with patch.object(mt.time, "monotonic", return_value=119), patch.object(mt.subprocess, "Popen") as popen:
            with self.assertRaises(mt.DeadlineExceeded):
                mt.run(["never", "run"], Path("."), {}, 60, budget)
            popen.assert_not_called()

    def test_partial_evidence_records_unstarted_baselines_and_mutants(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            chosen = mt.CASES[0]
            report = {"baseline_status": "PASS", "baseline_tests": {chosen.test: "PASS"},
                      "cases": [{"id": chosen.id, "status": "KILLED"}]}
            counts = mt.checkpoint(directory, report, False)
            self.assertEqual(counts, {"KILLED": 1, "NOT_TESTED": len(mt.CASES) - 1})
            data = json.loads((directory / "mutation-report.json").read_text())
            self.assertFalse(data["final"])
            self.assertEqual(data["baseline_tests"][mt.CASES[1].test], "NOT_TESTED")
            self.assertEqual(len(report["cases"]), 1)  # Checkpoint cannot alter control flow.
            report["cases"].append({"id": mt.CASES[1].id})
            mt.checkpoint(directory, report, True)
            data = json.loads((directory / "mutation-report.json").read_text())
            self.assertTrue(data["final"])
            self.assertEqual(data["counts"]["ERROR"], 1)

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
            for name in ("../outside", "/absolute", "C:/outside", r"..\outside", "link",
                         "file.", "folder /child", "NUL.txt", "a//b", "a//", "note?.txt"):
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
            for names in [("A/one", "a/two"), ("A/one", "A/ONE"), ("file/child", "file"),
                          ("folder", "folder/child")]:
                with self.subTest(aliases=names):
                    with zipfile.ZipFile(archive, "w") as f:
                        for name in names:
                            f.writestr(name, "fixture")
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
