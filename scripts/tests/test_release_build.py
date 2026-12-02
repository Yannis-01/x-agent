import io
import json
import sys
import tomllib
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from release_assets import ReleaseError  # noqa: E402
from release_build import ROOT, TARGET_PACKAGES, build_timestamp, cargo_artifacts, rust_identity, source_assets  # noqa: E402


class ReleaseBuild(unittest.TestCase):
    def test_release_build_uses_a_private_cargo_target_directory(self):
        from release_build import build_executables
        import tempfile

        target_root = Path(tempfile.gettempdir()).resolve() / "codeagent-private-release"

        with patch("release_build.subprocess.Popen") as popen, patch("release_build.cargo_artifacts", return_value={}):
            popen.return_value.__enter__.return_value.wait.return_value = 0
            build_executables(
                "aarch64-apple-darwin", b"roots", "a" * 40, "2026-01-01T00:00:00Z",
                True, False, version="1.0.0", target_root=target_root,
            )
        environment = popen.call_args.kwargs["environment"] if "environment" in popen.call_args.kwargs else popen.call_args.kwargs["env"]
        self.assertEqual(Path(environment["CARGO_TARGET_DIR"]), target_root / "cargo")

    def test_build_time_can_be_fixed_for_reproducible_builds(self):
        with patch.dict("os.environ", {"SOURCE_DATE_EPOCH": "946684800"}):
            self.assertEqual(build_timestamp(), "2000-01-01T00:00:00Z")
        with patch.dict("os.environ", {"SOURCE_DATE_EPOCH": "not-a-timestamp"}):
            with self.assertRaises(ReleaseError):
                build_timestamp()

    def test_moved_repository_contracts_keep_the_published_archive_layout(self):
        descriptor = "contracts/proto/codeagent/v1/descriptor.pb"
        schema = "contracts/schemas/codeagent/v1/common/EventEnvelope.schema.json"
        with patch("release_build.command_output", return_value=f"{descriptor}\0{schema}\0") as listing:
            assets = source_assets(allow_dirty=True)
        self.assertEqual(assets, {
            "proto/codeagent/v1/descriptor.pb": ROOT / descriptor,
            "schemas/codeagent/v1/common/EventEnvelope.schema.json": ROOT / schema,
        })
        self.assertIn("contracts/proto/codeagent/v1", listing.call_args.args)
        self.assertIn("contracts/schemas/codeagent/v1", listing.call_args.args)

    def test_cargo_outputs_come_from_binary_artifacts_for_expected_packages(self):
        targets = {
            'codeagent': 'codeagent-core',
            'codeagent-server': 'codeagent-core',
            'codeagent-client': 'core-sdk',
            'codeagent-tui': 'agent-client-tui',
        }
        root = Path.cwd()
        paths = {name: root / 'other-target-directory' / f'{name}.exe' for name in targets}
        messages = [{
            'reason': 'compiler-artifact', 'target': {'name': name, 'kind': ['bin']},
            'package_id': f'path+file:///repo/{package}#0.1.0',
            'executable': str(paths[name]),
        } for name, package in targets.items()]
        messages[-1]['package_id'] = 'path+file:///repo/clients/tui#agent-client-tui@0.1.0'
        messages.append({'reason': 'build-finished', 'success': True})
        self.assertEqual(cargo_artifacts(io.StringIO('\n'.join(map(json.dumps, messages)))), paths)
        messages[0]['package_id'] = 'path+file:///repo/unrelated#0.1.0'
        with self.assertRaises(ReleaseError):
            cargo_artifacts(io.StringIO('\n'.join(map(json.dumps, messages))))

    def test_build_discovers_cli_alias_by_default_but_can_omit_it_for_legacy_tools(self):
        from release_build import build_executables

        with (patch("release_build.subprocess.Popen") as popen,
              patch("release_build.cargo_artifacts", return_value={}) as artifacts):
            popen.return_value.__enter__.return_value.wait.return_value = 0
            for options, expected in [({}, True), ({"with_cli_alias": False}, False)]:
                build_executables("aarch64-apple-darwin", b"roots", "a" * 40,
                                  "2026-01-01T00:00:00Z", True, False,
                                  version="1.0.0", **options)
                self.assertEqual("codeagent" in artifacts.call_args.args[1], expected)
                self.assertIn("codeagent-server", artifacts.call_args.args[1])

    def test_native_target_must_be_reported_by_rustc(self):
        self.assertEqual(rust_identity('rustc 1.100.0\ncommit-hash: example\nhost: aarch64-apple-darwin\n'),
                         ('rustc 1.100.0', 'aarch64-apple-darwin'))
        with self.assertRaises(ReleaseError):
            rust_identity('rustc 1.100.0\nhost: wasm32-wasip1\n')

    def test_release_packages_match_the_real_workspace_binary_owners(self):
        owners = {}
        for relative in ("apps/server", "crates/core/contracts/core-sdk", "clients/tui"):
            crate = ROOT / relative
            manifest = tomllib.loads((crate / "Cargo.toml").read_text(encoding="utf-8"))
            package = manifest["package"]["name"]
            for binary in manifest.get("bin", []):
                owners[binary["name"]] = package
            if (crate / "src/main.rs").exists() and not manifest.get("bin"):
                owners[package] = package
            for source in (crate / "src/bin").glob("*.rs"):
                owners[source.stem] = package
        for binary, package in TARGET_PACKAGES.items():
            self.assertEqual(package, owners[binary])
