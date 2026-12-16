import hashlib
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from generate_product_build_report import main


class ProductBuildReportTest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.directory = Path(temporary.name)
        registry = "registry+https://github.com/rust-lang/crates.io-index"
        git = "git+https://example.invalid/plugin?rev=" + "a" * 40 + "#" + "a" * 40
        inputs = [
            ("product", "0.1.0", None),
            ("plugin", "1.0.0", git),
            ("helper", "2.0.0", registry),
            ("helper", "1.0.0", registry),
            ("dev-only", "1.0.0", registry),
        ]
        ids = [f"{name}@{version}" for name, version, _ in inputs]
        root, plugin, build, normal, dev = ids
        self.metadata = {
            "version": 1,
            "workspace_root": str(self.directory),
            "workspace_members": [root],
            "packages": [
                {"id": key, "name": name, "version": version, "source": source,
                 "manifest_path": str(self.directory / name / "Cargo.toml")}
                for key, (name, version, source) in zip(ids, inputs)
            ],
            "resolve": {"nodes": [
                {"id": key, "features": ["z", "a"] if key == root else [], "deps": []}
                for key in ids
            ]},
        }
        self.metadata["resolve"]["nodes"][0]["deps"] = [
            {"pkg": key, "dep_kinds": [{"kind": kind}]}
            for key, kind in [(dev, "dev"), (build, "build"), (plugin, None)]
        ]
        self.metadata["resolve"]["nodes"][1]["deps"] = [
            {"pkg": normal, "dep_kinds": [{"kind": None}]}
        ]
        self.lock = self.directory / "Cargo.lock"
        self.lock.write_text("version = 4\n" + "".join(
            f'\n[[package]]\nname = "{name}"\nversion = "{version}"\n'
            + (f'source = "{source}"\n' if source else "")
            + (f'checksum = "{"b" * 64}"\n' if source == registry else "")
            for name, version, source in inputs
        ), encoding="utf-8")
        manifest = {
            "schema_version": 1, "schema_hash": "f" * 64, "catalog_revision": "fixture",
            "product": {"id": "fixture", "release_zone": "blue", "artifacts": ["core"]},
            "sources": {"enterprise_plugins": git},
            "plugins": [{"plugin_id": "test", "implementation": "plugin"},
                        {"plugin_id": "disabled", "implementation": "dev-only"}],
        }
        (self.directory / "manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
        (self.directory / "core.exe").write_bytes(b"fixture artifact\x00")

    def run_generator(self, output="report", artifact_id="core", extra=()):
        metadata_path = self.directory / "metadata.json"
        metadata_path.write_text(json.dumps(self.metadata), encoding="utf-8")
        return main([
            "--metadata", str(metadata_path), "--lock", str(self.lock),
            "--manifest", str(self.directory / "manifest.json"),
            "--artifact", str(self.directory / "core.exe"), "--artifact-id", artifact_id,
            "--output", str(self.directory / output), "--package", "product",
            "--target", "x86_64-pc-windows-msvc", "--build-command", "cargo build --release --locked",
            *extra,
        ])

    def test_reachable_graph_and_report_hashes(self):
        self.assertEqual(self.run_generator(), 0)
        sbom_bytes = (self.directory / "report/sbom.json").read_bytes()
        sbom = json.loads(sbom_bytes)
        report = json.loads((self.directory / "report/build-report.json").read_bytes())
        self.assertNotIn("local_fixture", report)
        self.assertNotIn("local_core", report)
        components = sbom["components"]
        self.assertEqual({(p["name"], p["version"]) for p in components}, {
            ("product", "0.1.0"), ("plugin", "1.0.0"), ("helper", "1.0.0"), ("helper", "2.0.0")
        })
        root = next(p for p in components if p["id"] == sbom["root"])
        self.assertEqual(root["features"], ["a", "z"])
        self.assertEqual({tuple(d["kinds"]) for d in root["dependencies"]}, {("normal",), ("build",)})
        self.assertEqual(report["plugins"][1]["resolved_components"], [])
        self.assertEqual(len(report["plugins"][0]["resolved_components"]), 1)
        self.assertEqual(report["sbom"]["sha256"], hashlib.sha256(sbom_bytes).hexdigest())
        self.assertEqual(report["artifact"]["sha256"], hashlib.sha256(b"fixture artifact\x00").hexdigest())
        self.assertEqual(report["artifact"]["size"], len(b"fixture artifact\x00"))
        self.assertEqual(self.run_generator("second"), 0)
        for filename in ("sbom.json", "build-report.json"):
            self.assertEqual((self.directory / "report" / filename).read_bytes(),
                             (self.directory / "second" / filename).read_bytes())
        self.assertEqual(self.run_generator(), 1)
        self.assertEqual((self.directory / "report/sbom.json").read_bytes(), sbom_bytes)

    def test_mismatched_lock_and_undeclared_artifact_leave_no_outputs(self):
        self.assertEqual(self.run_generator(artifact_id="desktop"), 1)
        text = self.lock.read_text(encoding="utf-8").replace("2.0.0", "9.0.0")
        self.lock.write_text(text, encoding="utf-8")
        self.assertEqual(self.run_generator(), 1)
        self.assertFalse((self.directory / "report").exists())

    def test_external_path_dependency_is_rejected(self):
        root = self.metadata["packages"][0]
        root["manifest_path"] = str(self.directory.parent / "Cargo.toml")
        self.assertEqual(self.run_generator(), 1)
        self.assertFalse((self.directory / "report").exists())

    def test_opt_in_records_checkout_and_limits_external_paths(self):
        self.metadata["workspace_root"] = str(self.directory / "product")
        core = self.directory / "core"
        bootstrap = core / "crates" / "bootstrap"
        bootstrap.mkdir(parents=True)

        def git(*args):
            return subprocess.run(
                ["git", "-C", str(core), *args], check=True, capture_output=True, text=True,
            ).stdout.strip()

        git("init")
        git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
            "-c", "commit.gpgsign=false", "commit", "--allow-empty", "-m", "fixture")
        dependency = self.metadata["packages"][1]
        git_source = dependency["source"]
        dependency.update(source=None, manifest_path=str(bootstrap / "Cargo.toml"))
        lock_text = self.lock.read_text(encoding="utf-8").replace(f'source = "{git_source}"\n', "")
        self.lock.write_text(lock_text, encoding="utf-8")

        self.assertEqual(self.run_generator(), 1)
        self.assertEqual(self.run_generator(extra=("--local-core-root", str(bootstrap))), 1)
        cwd_with_parent = bootstrap / ".." / ".."
        extra = ("--local-core-root", str(cwd_with_parent))
        self.assertEqual(self.run_generator(extra=extra), 0)
        report = json.loads((self.directory / "report/build-report.json").read_bytes())
        self.assertIs(report["local_fixture"], True)
        self.assertEqual(report["local_core"], {
            "root": str(core.resolve()), "revision": git("rev-parse", "HEAD"),
        })
        self.assertEqual(report["plugins"][0]["resolved_components"], [
            "local-core:crates/bootstrap/Cargo.toml#plugin@1.0.0",
        ])

        dependency["manifest_path"] = str(self.directory / "core-other" / "Cargo.toml")
        self.assertEqual(self.run_generator("blocked", extra=extra), 1)
        self.assertFalse((self.directory / "blocked").exists())
