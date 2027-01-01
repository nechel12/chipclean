import hashlib
import importlib.util
import io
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

    def test_invalid_font_or_binary_notice_fails(self):
        with self.assertRaises(ValueError):
            n.font_names(b"broken")
        with self.assertRaises(ValueError):
            n.text_file(b"hi\0", "bogus")

if __name__ == "__main__":
    unittest.main()
