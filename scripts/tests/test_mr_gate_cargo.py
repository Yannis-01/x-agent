import importlib.util
import json
from pathlib import Path
import tempfile
import unittest


spec = importlib.util.spec_from_file_location("mr_gate_cargo", Path(__file__).resolve().parents[2] / ".ci/mr_gate_cargo.py")
cargo = importlib.util.module_from_spec(spec)
spec.loader.exec_module(cargo)


class CargoDiagnostics(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def create_report(self, checkout, *, finished=True):
        output = checkout / ".botgate"
        (output / "logs").mkdir(parents=True)
        message = {"reason": "compiler-message", "manifest_path": str(checkout / "Cargo.toml"),
                   "message": {"message": "unused value", "level": "error", "code": {"code": "E0308"},
                               "spans": [{"is_primary": True, "file_name": str(checkout / "src/lib.rs"),
                                          "line_start": 12, "column_start": 4}]}}
        line = (json.dumps(message) + "\n").encode()
        events = [("stdout", line[:20]), ("stderr", b"cargo output"), ("stdout", line[20:] + line)]
        if finished:
            events.append(("stdout", b'{"reason":"build-finished","success":false}\n'))
        with (output / "logs/clippy.log").open("wb") as log:
            log.write(b"step: clippy\n\n[stdout]\n\n[stderr]\n\n")
            for seq, (stream, chunk) in enumerate(events):
                log.write(f"[event seq={seq} stream={stream} at=2026-01-01T00:00:00Z]\n".encode() + chunk + b"\n")
            log.write(b"\nexit_code: Some(101)\n")
        step = {"name": "clippy", "component": "clippy", "phase": "run", "rawLog": ".botgate/logs/clippy.log",
                "diagnostics": [{"message": "error: could not compile `app` due to 1 previous error"},
                                {"file": "Cargo.toml", "message": "unused workspace dependency"}]}
        return {"steps": [step]}, output

    def test_source_diagnostics_replace_cargo_summary_and_preserve_manifest_warning(self):
        report, output = self.create_report(self.root)
        findings = cargo.detailed_diagnostics(report["steps"][0], output, self.root)
        self.assertEqual([(d.get("file"), d.get("line"), d.get("code")) for d in findings],
                         [("src/lib.rs", 12, "E0308"), ("Cargo.toml", None, None)])

    def test_incomplete_side_does_not_turn_current_source_diagnostics_into_new_findings(self):
        current, a = self.create_report(self.root / "current")
        baseline, b = self.create_report(self.root / "base", finished=False)
        cargo.enrich_reports(current, baseline, a, b, a.parent, b.parent)
        self.assertIn("comparisonUnavailable", current["steps"][0])
        self.assertEqual(current["steps"][0]["diagnostics"][0]["code"], "E0308")

    def test_package_relative_spans_keep_their_workspace_identity(self):
        for name in ("alpha", "beta"):
            package = self.root / "crates" / name
            (package / "src").mkdir(parents=True)
            (package / "src/lib.rs").touch()
            self.assertEqual(cargo.workspace_path("src/lib.rs", self.root, package / "Cargo.toml"),
                             f"crates/{name}/src/lib.rs")


if __name__ == "__main__":
    unittest.main()
