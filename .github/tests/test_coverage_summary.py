"""Report fixtures contain measurements of synthetic files, never guessed project metrics."""
import importlib.util
from pathlib import Path
import tempfile
import unittest

script = Path(__file__).resolve().parents[1] / "scripts/coverage_summary.py"
spec = importlib.util.spec_from_file_location("coverage_summary", script)
c = importlib.util.module_from_spec(spec)
spec.loader.exec_module(c)


class CoverageSummaryTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        (self.root / "src/core").mkdir(parents=True)
        (self.root / "Cargo.toml").write_text('[package]\\nname="fixture"\\n')
        for relative in ("src/main.rs", "src/core/example.rs"):
            (self.root / relative).write_text("// fixture\n")
        self.report = {"type": "llvm.coverage.json.export", "version": "3.1.0",
                       "cargo_llvm_cov": {"version": "0.9.4", "manifest_path": str(self.root / "Cargo.toml")},
                       "data": [
            {"totals": {"lines": {"count": 10, "covered": 7},
                        "regions": {"count": 15, "covered": 9},
                        "functions": {"count": 4, "covered": 2}},
             "files": [
                 {"filename": str(self.root / "src/main.rs"), "summary": {"lines": {"count": 5, "covered": 3}}},
                 {"filename": str(self.root / "src/core/example.rs"), "summary": {"lines": {"count": 5, "covered": 4}}}
             ]}
        ]}

    def render(self):
        return c.summarize(self.report, self.root, "1" * 40)

    def test_exact_counts_and_scope(self):
        output = self.render()
        for row in ("| Lines | 7 / 10 | 70.00% |", "| Regions | 9 / 15 | 60.00% |",
                    "| Functions | 2 / 4 | 50.00% |", "| `src/core/` | 1 | 4 / 5 | 80.00% |",
                    "Inline test code", "branch coverage are not measured"):
            self.assertIn(row, output)

    def test_exact_pinned_export_schema_and_wrapper_required(self):
        self.assertIn("LLVM 3.1.0 · cargo-llvm-cov 0.9.4", self.render())
        for bad in ("2.0.1", "3.2.0", 3, None):
            self.report["version"] = bad
            with self.assertRaisesRegex(ValueError, "unsupported coverage export"):
                self.render()
        self.report["version"] = "3.1.0"
        self.report["cargo_llvm_cov"]["version"] = "0.9.3"
        with self.assertRaisesRegex(ValueError, "export metadata"):
            self.render()
        self.report["cargo_llvm_cov"]["version"] = "0.9.4"
        self.report["cargo_llvm_cov"]["manifest_path"] = str(self.root / "other/Cargo.toml")
        with self.assertRaisesRegex(ValueError, "manifest path"):
            self.render()
        self.report.pop("cargo_llvm_cov")
        with self.assertRaisesRegex(ValueError, "export metadata"):
            self.render()

    def test_empty_or_invalid_export_rejected(self):
        self.report["data"][0]["totals"]["lines"] = {"count": 0, "covered": 0}
        with self.assertRaises(ValueError):
            self.render()
        self.report["data"][0]["totals"]["lines"] = {"count": 1, "covered": 2}
        with self.assertRaises(ValueError):
            self.render()

    def test_missing_or_unexpected_source_rejected(self):
        self.report["data"][0]["files"][0]["filename"] = str(self.root / "external.rs")
        with self.assertRaisesRegex(ValueError, "outside src"):
            self.render()
        self.report["data"][0]["files"][0]["filename"] = str(self.root / "src/missing.rs")
        with self.assertRaisesRegex(ValueError, "missing or unexpected"):
            self.render()

    def test_source_rows_must_match_totals(self):
        self.report["data"][0]["files"].pop()
        with self.assertRaisesRegex(ValueError, "totals"):
            self.render()

    def test_duplicate_rows_rejected(self):
        self.report["data"][0]["files"].append(self.report["data"][0]["files"][0].copy())
        with self.assertRaisesRegex(ValueError, "duplicate"):
            self.render()


if __name__ == "__main__":
    unittest.main()
