import importlib.util
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from unittest import mock


spec = importlib.util.spec_from_file_location("mr_gate_cargo", Path(__file__).resolve().parents[2] / ".ci/mr_gate_cargo.py")
cargo = importlib.util.module_from_spec(spec)
spec.loader.exec_module(cargo)


class CargoDiagnostics(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def create_report(self, checkout, *, finished=True, success=False, extra_targets=(), artifacts=(),
                      component="clippy", extra_artifacts=(), extra_events=()):
        output = checkout / ".botgate"
        (output / "logs").mkdir(parents=True)
        message = {"reason": "compiler-message", "manifest_path": str(checkout / "Cargo.toml"),
                   "target": {"kind": ["lib"], "name": "app", "test": True},
                   "message": {"message": "unused value", "level": "error", "code": {"code": "E0308"},
                               "spans": [{"is_primary": True, "file_name": str(checkout / "src/lib.rs"),
                                          "line_start": 12, "column_start": 4}]}}
        line = (json.dumps(message) + "\n").encode()
        events = [("stdout", line[:20]), ("stderr", b"cargo output"), ("stdout", line[20:] + line)]
        extra = list(extra_events) + [dict(message, target=target) for target in extra_targets]
        compile_artifacts = [(target, test, [f"target/debug/deps/lib{target['name']}-0123.rmeta"])
                             for target, test in artifacts]
        extra += [{"reason": "compiler-artifact", "manifest_path": message["manifest_path"],
                   "target": target, "profile": {"test": test}, "filenames": filenames}
                  for target, test, filenames in [*compile_artifacts, *extra_artifacts]]
        if finished:
            extra.append({"reason": "build-finished", "success": success})
        events.extend(("stdout", (json.dumps(event) + "\n").encode()) for event in extra)
        with (output / "logs/clippy.log").open("wb") as log:
            log.write(b"step: clippy\n\n[stdout]\n\n[stderr]\n\n")
            for seq, (stream, chunk) in enumerate(events):
                log.write(f"[event seq={seq} stream={stream} at=2026-01-01T00:00:00Z]\n".encode() + chunk + b"\n")
            log.write(b"\nexit_code: Some(101)\n")
        step = {"name": component, "component": component, "phase": "run", "rawLog": ".botgate/logs/clippy.log",
                "command": ["cargo", "clippy", "--all-targets", "--message-format=json"],
                "diagnostics": [{"message": "error: could not compile `app` due to 1 previous error"},
                                {"file": "Cargo.toml", "message": "unused workspace dependency"}]}
        return {"steps": [step]}, output

    def test_doc_coverage_requires_the_target_rustdoc_index_or_a_successful_run(self):
        app = {"kind": ["lib"], "name": "app", "test": True}
        for i, (outputs, finished_ok, step_ok, expected) in enumerate([
            (["target/debug/build/app/hash/out/libapp-hash.rmeta"], False, False, False),
            (["target/doc/other/index.html"], False, False, False),
            (["target/doc/app/index.html"], False, False, True),
            ([], True, True, True),
            ([], True, False, False),
        ]):
            with self.subTest(outputs=outputs, finished_ok=finished_ok, step_ok=step_ok):
                report, out = self.create_report(self.root / str(i), success=finished_ok, component="doc-check",
                                                 extra_artifacts=[(app, False, outputs)])
                step = report["steps"][0]
                step.update(command="cargo doc --no-deps --message-format=json",
                            status="passed" if step_ok else "failed", exitCode=0 if step_ok else 101)
                finding = cargo.detailed_diagnostics(step, out, out.parent)[0]
                self.assertEqual(cargo.absence_observed(finding, step), expected)

    def test_dropped_log_event_cannot_certify_a_completed_comparison(self):
        current, a = self.create_report(self.root / "current", success=True)
        baseline, b = self.create_report(self.root / "base", success=True)
        path = b / "logs/clippy.log"
        log = path.read_bytes()
        start, end = log.index(b"[event seq=1"), log.index(b"[event seq=2")
        path.write_bytes(log[:start] + log[end:])  # Drop a stderr frame. Cargo stdout remains valid JSON.
        cargo.enrich_reports(current, baseline, a, b, a.parent, b.parent)
        self.assertIn("comparisonUnavailable", current["steps"][0])
        self.assertNotIn("cargoCoverage", baseline["steps"][0])

    def test_warning_policy_failure_keeps_successful_cargo_coverage(self):
        for index, (status, exit_code, failure, expected) in enumerate([
            ("failed", 0, "code-failure", True),
            ("failed", 101, "code-failure", False),
            ("timed-out", 0, "timeout", False),
            ("failed", 0, "infra-blocked", False),
        ]):
            with self.subTest(status=status, exit_code=exit_code, failure=failure):
                report, out = self.create_report(self.root / str(index), success=True)
                step = report["steps"][0]
                step.update(status=status, exitCode=exit_code, failureClass=failure)
                rows = cargo.detailed_diagnostics(step, out, out.parent)
                self.assertEqual(step["cargoCoverage"]["success"], expected)
                self.assertEqual(cargo.absence_observed(rows[-1], step), expected)

    @unittest.skipUnless(shutil.which("cargo"), "validates workspace selection with real Cargo metadata")
    def test_workspace_doc_expansion_allows_added_members_but_preserves_policy_and_scope(self):
        commands = []
        for folder, names in (("base", ["app"]), ("current", ["app", "kernel"])):
            checkout = self.root / folder
            checkout.mkdir()
            (checkout / "Cargo.toml").write_text(
                '[workspace]\nresolver="2"\nmembers=' + json.dumps(names) + '\n')
            for name in names:
                package = checkout / name
                (package / "src").mkdir(parents=True)
                (package / "Cargo.toml").write_text(
                    f'[package]\nname="{name}"\nversion="0.1.0"\nedition="2021"\n')
                (package / "src/lib.rs").write_text("pub fn value() {}\n")
            subprocess.run(["cargo", "generate-lockfile", "--offline"], cwd=checkout,
                           check=True, capture_output=True)
            report, output = self.create_report(checkout, component="doc-check", success=True)
            step = report["steps"][0]
            command = ["cargo", "doc", "--no-deps", "--locked", "--message-format=json"]
            for name in names:
                command.extend(["-p", name])
            step["command"] = " ".join(command)
            canonical = cargo.workspace_doc_command(step, checkout)
            self.assertIsNotNone(canonical)
            commands.append((report, output, checkout, canonical))
        base, old_out, old_root, old_command = commands[0]
        current, out, root, command = commands[1]
        self.assertEqual(old_command, command)
        cargo.enrich_reports(current, base, out, old_out, root, old_root, workspace=True)
        self.assertEqual(current["steps"][0]["cargoWorkspaceCommand"], command)
        self.assertEqual(base["steps"][0]["cargoWorkspaceCommand"], command)

        step = current["steps"][0]
        original = step["command"]
        step["command"] += " --all-features"
        self.assertNotEqual(cargo.workspace_doc_command(step, root), command)
        for invalid in [original.replace(" -p kernel", ""), original + " --exclude app",
                        original + " -p kernel", original + " --manifest-path Cargo.toml"]:
            step["command"] = invalid
            self.assertIsNone(cargo.workspace_doc_command(step, root))
        step["command"] = original
        # Package-scoped runs must not acquire workspace authority from a report.
        cargo.enrich_reports(current, base, out, old_out, root, old_root)
        self.assertNotIn("cargoWorkspaceCommand", step)

    def test_unavailable_metadata_cannot_certify_workspace_command(self):
        step = {"command": "cargo doc --no-deps -p app"}
        for failure in (OSError("missing cargo"), subprocess.TimeoutExpired("cargo metadata", 30)):
            with self.subTest(failure=type(failure).__name__):
                with mock.patch.object(cargo.subprocess, "check_output", side_effect=failure):
                    self.assertIsNone(cargo.workspace_doc_command(step, self.root))

    def test_source_diagnostics_replace_cargo_summary_and_preserve_manifest_warning(self):
        report, output = self.create_report(self.root)
        findings = cargo.detailed_diagnostics(report["steps"][0], output, self.root)
        self.assertEqual([(d.get("file"), d.get("line"), d.get("code")) for d in findings],
                         [("src/lib.rs", 12, "E0308"), ("Cargo.toml", None, None)])

    def test_missing_docs_symbol_does_not_duplicate_rustdoc_or_lose_target_coverage(self):
        message = "missing documentation for a function"
        source = str(self.root / "src/lib.rs")
        event = {"reason": "compiler-message", "manifest_path": str(self.root / "Cargo.toml"),
                 "target": {"kind": ["lib"], "name": "app"},
                 "message": {"message": message, "level": "warning", "code": {"code": "missing_docs"},
                             "spans": [{"is_primary": True, "file_name": source,
                                        "line_start": 16, "column_start": 1}]}}
        report, output = self.create_report(self.root, component="doc-check", extra_events=[event])
        step = report["steps"][0]
        item = dict(file=source, line=16, column=1, code="missing_docs", level="warning",
                    message=message + ": `new_fn`")
        step["diagnostics"].extend([item, dict(item, line=17), dict(item, level="error")])
        docs = [d for d in cargo.detailed_diagnostics(step, output, self.root) if d.get("code") == "missing_docs"]
        self.assertEqual([(d["line"], d["level"]) for d in docs], [(16, "warning"), (17, "warning"), (16, "error")])
        self.assertTrue(docs[0]["cargoTargets"])
        self.assertEqual(docs[0]["message"], message)

    def test_generated_spans_use_own_workspace_package_and_relative_output_on_both_sides(self):
        current, base = self.root / "pr", self.root / "master"
        targets = [current / "target", self.root / "external-cache" / "baseline"]
        logical = "crates/wire/$OUT_DIR/proto/service.rs"

        def capture(checkout, target, tag, use_relative):
            owner = checkout / "crates/wire"
            package = f"path+{owner.as_uri()}#0.1.0"
            out = target / "debug/build/wire" / tag / "out"
            foreign_out = target / "debug/build/foreign/other/out"

            def source(path, package_id=package, manifest=owner / "Cargo.toml"):
                return {"reason": "compiler-message", "manifest_path": str(manifest), "package_id": package_id,
                        "target": {"name": "wire", "kind": ["lib"]}, "message": {"message": "undocumented",
                            "level": "warning", "code": {"code": "missing_docs"}, "spans": [{"is_primary": True,
                            "file_name": str(path), "line_start": 9, "column_start": 1}]}}

            generated = out / "proto/service.rs"
            events = [{"reason": "build-script-executed", "package_id": package, "out_dir": str(out)},
                      {"reason": "build-script-executed", "package_id": "registry+foreign", "out_dir": str(foreign_out)},
                      source(Path("target") / generated.relative_to(target) if use_relative else generated),
                      source(foreign_out / "other.rs"),
                      source(generated, "registry+foreign", self.root / "registry/foreign/Cargo.toml")]
            report, output = self.create_report(checkout, extra_events=events)
            step = report["steps"][0]
            rows = cargo.detailed_diagnostics(step, output, checkout, target)
            self.assertEqual([r["file"] for r in rows if r.get("code") == "missing_docs"], [logical])
            self.assertEqual(step["cargoGeneratedFiles"], {logical: [{"root": str(out.resolve()), "path": "proto/service.rs"}]})
            return next(r for r in rows if r.get("code") == "missing_docs")

        old = capture(base, targets[1], "differing-hash", False)
        new = capture(current, targets[0], "local-hash", True)
        self.assertEqual(old, new)

    def test_ignore_generated_source_paths_from_native_report(self):
        current, a = self.create_report(self.root / "current")
        base, b = self.create_report(self.root / "base", finished=False)
        for report in (current, base):
            report["steps"][0]["cargoGeneratedFiles"] = {"x": [{"root": "/etc", "path": "passwd"}]}
        cargo.enrich_reports(current, base, a, b, a.parent, b.parent)
        self.assertEqual(current["steps"][0]["cargoGeneratedFiles"], {})
        self.assertNotIn("cargoGeneratedFiles", base["steps"][0])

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

    def test_same_source_is_deduplicated_with_all_target_identities_across_checkouts(self):
        lib = {"kind": ["lib"], "name": "app", "test": True}
        cli = {"kind": ["bin"], "name": "app", "test": True}
        current, a = self.create_report(self.root / "current", extra_targets=[cli, lib], success=True)
        base, b = self.create_report(self.root / "base", artifacts=[(lib, False), (lib, True)])
        cargo.enrich_reports(current, base, a, b, a.parent, b.parent)
        now, old = current["steps"][0], base["steps"][0]
        source, native = now["diagnostics"]
        self.assertEqual(len(source["cargoTargets"]), 2)
        self.assertNotIn("cargoTargets", native)
        self.assertEqual(old["diagnostics"][0]["cargoTargets"], old["cargoCoverage"]["completedTargets"])
        self.assertFalse(cargo.absence_observed(source, old))  # The bin was never checked on master.
        self.assertTrue(cargo.absence_observed(old["diagnostics"][0], now))
        # This one diagnostic was observed only on the lib, which finished even though Cargo failed.
        self.assertTrue(cargo.absence_observed(old["diagnostics"][0], old))
        json.dumps([now, old])

    def test_early_failure_after_only_one_build_variant_is_not_completed_coverage(self):
        lib = {"kind": ["lib"], "name": "app", "test": True}
        for index, artifacts in enumerate(([], [(lib, False)], [(lib, True)])):
            with self.subTest(artifacts=artifacts):
                report, out = self.create_report(self.root / str(index), artifacts=artifacts)
                step = report["steps"][0]
                source = cargo.detailed_diagnostics(step, out, out.parent)[0]
                self.assertEqual(step["cargoCoverage"]["observedTargets"], source["cargoTargets"])
                self.assertFalse(cargo.absence_observed(source, step))
                self.assertFalse(cargo.absence_observed(source, {}))


if __name__ == "__main__":
    unittest.main()
