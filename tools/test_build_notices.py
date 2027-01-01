import hashlib
import importlib.util
import io
import json
from unittest.mock import patch
from pathlib import Path
import tarfile
import tempfile
import unittest

SCRIPT = Path(__file__).with_name("build_notices.py")
spec = importlib.util.spec_from_file_location("build_notices", SCRIPT)
n = importlib.util.module_from_spec(spec)
spec.loader.exec_module(n)

class Notices(unittest.TestCase):
    def archive(self, files):
        stream = io.BytesIO()
        with tarfile.open(fileobj=stream, mode="w:gz") as t:
            for path, data in files:
                row = tarfile.TarInfo(path)
                row.size = len(data)
                t.addfile(row, io.BytesIO(data))
        return stream.getvalue()

    def fixture(self):
        manifest = b'[package]\nname="demo"\nversion="1.2.3"\nlicense="MIT"\n'
        return [("demo-1.2.3/Cargo.toml", manifest), ("demo-1.2.3/LICENSE", b"Keep the author's notice.\r\n")]

    def test_graph_requires_root_and_keeps_parallel_versions(self):
        rows="chipclean v0.1.0 (/project)\ndemo v1.2.3\ndemo v1.2.3 (*)\n[build-dependencies]\ndemo v2.0.0-beta.1+win"
        self.assertEqual(n.graph(rows), [("demo","1.2.3"),("demo","2.0.0-beta.1+win")])
        for bad in ["demo v1.2.3", rows+"\ntruncated ??"]:
            with self.assertRaises(ValueError):
                n.graph(bad)

    def test_changed_font_or_sqlite_features_need_review(self):
        rows = ("chipclean v0.1.0 (/path)|\nepaint_default_fonts v0.36.2|\n"
                "egui-phosphor v0.14.0|default,regular\nlibsqlite3-sys v0.41.0|bundled,cc")
        self.assertEqual(len(n.checked_graph(rows)), 3)
        for bad in (rows.replace("regular", "regular,fill"), rows.replace("bundled,cc", "bundled,sqlcipher")):
            with self.assertRaises(ValueError):
                n.checked_graph(bad)

    def test_reg_archive_sha_and_source_required(self):
        data=self.archive(self.fixture())
        with tempfile.TemporaryDirectory() as d:
            cache=Path(d); (cache/"registry-a").mkdir()
            filename=cache/"registry-a/demo-1.2.3.crate";filename.write_bytes(data)
            row={"name":"demo","version":"1.2.3","source":n.REGISTRY,"checksum":n.sha(data)}
            self.assertEqual(n.checked_archive(row,cache),data)
            filename.write_bytes(data+b"x")
            with self.assertRaises(ValueError):
                n.checked_archive(row,cache)
            with self.assertRaises(ValueError):
                n.checked_archive({**row,"source":"git+other"},cache)

    def test_names_and_declared_licence_problem_are_not_silently_ignored(self):
        row={"name":"demo","version":"1.2.3"}
        for extra in ["demo-1.2.3/../LICENSE","demo-1.2.3/LICENSE","other-1.2.3/LICENSE"]:
            with self.assertRaises(ValueError):
                n.collect_archive(self.archive(self.fixture()+[(extra,b"x")]),row)
        manifest,_,has_root,notices,_=n.collect_archive(self.archive(self.fixture()),row)
        self.assertTrue(has_root)
        self.assertEqual(manifest["license"],"MIT")
        self.assertEqual(notices["LICENSE"],"Keep the author's notice.\n")

    def test_supplement_verifies_both_pinned_digests(self):
        data=b"Original license."
        with tempfile.TemporaryDirectory() as d:
            root=Path(d);(root/"supplements").mkdir()
            (root/"supplements/source").write_bytes(data)
            git=hashlib.sha1(b"blob 17\0"+data,usedforsecurity=False).hexdigest()
            s={"repo":"example/test","ref":"a"*40,"path":"LICENSE","local":"source","git_blob":git,"sha256":n.sha(data)}
            self.assertEqual(n.supplement(s,root)[1],"Original license.\n")
            for upd in [{"git_blob":"0"*40},{"sha256":"0"*64},{"local":"../source"}]:
                with self.assertRaises(ValueError):
                    n.supplement({**s,**upd},root)

    def test_cross_platform_license_newlines_are_canonical(self):
        forms = [b"Text\nLine\n", b"Text\r\nLine\r\n", b"Text\rLine\r",
                 b"\xef\xbb\xbfText\r\nLine"]
        self.assertEqual({n.text_file(f, "fixture") for f in forms}, {"Text\nLine\n"})
        self.assertEqual(len({n.sha(n.text_file(f, "fixture").encode()) for f in forms}), 1)

    def test_native_graph_record_is_bound_to_inputs_and_features(self):
        tree = ("chipclean v0.1.0 (/fixture)|\nepaint_default_fonts v0.36.2|\n"
                "egui-phosphor v0.14.0|default,regular\nlibsqlite3-sys v0.41.0|bundled,cc\n")
        packages, features = n.resolved_graph(tree)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root/"Cargo.lock").write_bytes(b"fixture lock\n")
            (root/"Cargo.toml").write_bytes(b"fixture manifest\n")
            snap = n.graph_record(root, packages, features)
            raw = n.graph_record_bytes(snap)
            self.assertEqual(n.read_recorded_graph(root, raw), packages)
            for changed in (
                {**snap, "host": "x86_64-unknown-linux-gnu"},
                {**snap, "packages": list(reversed(snap["packages"]))},
                {**snap, "packages": snap["packages"]+[snap["packages"][0]]},
                {**snap, "required_features": {**features, "egui-phosphor": ["fill"]}},
            ):
                with self.assertRaises(ValueError):
                    n.read_recorded_graph(root, n.graph_record_bytes(changed))
            (root/"Cargo.toml").write_bytes(b"changed manifest\n")
            with self.assertRaisesRegex(ValueError, "recorded native graph"):
                n.read_recorded_graph(root, raw)

    def test_recorded_graph_mode_cannot_replace_native_check(self):
        with patch.object(n, "rust_host", return_value=n.TARGET):
            with self.assertRaisesRegex(ValueError, "only for --check on a non-native host"):
                n.main(["--check", "--recorded-native-graph"])
        with patch.object(n, "rust_host", return_value="x86_64-unknown-linux-gnu"):
            with self.assertRaisesRegex(ValueError, "requires native Windows"):
                n.main(["--check"])
            with self.assertRaisesRegex(ValueError, "only for --check"):
                n.main(["--recorded-native-graph"])

    def test_notice_mismatch_retains_exact_candidate_and_graph(self):
        tree = ("chipclean v0.1.0 (/fixture)|\nepaint_default_fonts v0.36.2|\n"
                "egui-phosphor v0.14.0|default,regular\nlibsqlite3-sys v0.41.0|bundled,cc\n")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root/"Cargo.lock").write_bytes(b"fixture\n")
            diagnostics = root/"diagnostics"
            with patch.object(n.subprocess, "check_output", return_value=b"cargo fixture 1.95.0\n"):
                n.mismatch_diagnostics(diagnostics, b"native\n", b"committed\n", tree, root)
            self.assertEqual((diagnostics/"native-generated-notices.txt").read_bytes(), b"native\n")
            self.assertEqual((diagnostics/"cargo-tree-windows.txt").read_bytes(), tree.encode())
            report = json.loads((diagnostics/"notice-diagnostic.json").read_bytes())
            self.assertEqual(report["generated_sha256"], n.sha(b"native\n"))
            self.assertEqual(report["lock_sha256"], n.sha(b"fixture\n"))
            self.assertEqual(len(report["resolved_package_versions"]), 3)
            diff = (diagnostics/"native-notices.diff").read_text()
            self.assertIn("-committed", diff)
            self.assertIn("+native", diff)

    def test_invalid_font_or_binary_notice_fails(self):
        with self.assertRaises(ValueError):
            n.font_names(b"broken")
        with self.assertRaises(ValueError):
            n.text_file(b"hi\0", "bogus")

if __name__ == "__main__":
    unittest.main()
