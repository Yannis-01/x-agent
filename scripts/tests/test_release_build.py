import io
import json
import sys
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from release_assets import ReleaseError  # noqa: E402
from release_build import ROOT, cargo_artifacts, rust_identity, source_assets  # noqa: E402


class ReleaseBuild(unittest.TestCase):
    def test_moved_repository_contracts_keep_the_published_archive_layout(self):
        descriptor = "commons/contracts/proto/codeagent/v1/descriptor.pb"
        schema = "commons/contracts/schemas/codeagent/v1/common/EventEnvelope.schema.json"
        with patch("release_build.command_output", return_value=f"{descriptor}\0{schema}\0") as listing:
            assets = source_assets(allow_dirty=True)
        self.assertEqual(assets, {
            "proto/codeagent/v1/descriptor.pb": ROOT / descriptor,
            "schemas/codeagent/v1/common/EventEnvelope.schema.json": ROOT / schema,
        })
        self.assertIn("commons/contracts/proto/codeagent/v1", listing.call_args.args)
        self.assertIn("commons/contracts/schemas/codeagent/v1", listing.call_args.args)

    def test_cargo_outputs_come_from_binary_artifacts_for_expected_packages(self):
        targets = {
            'agent-server': 'codeagent-server',
            'agent-client-sdk': 'codeagent-client',
            'agent-client-tui': 'codeagent-tui',
        }
        root = Path.cwd()
        paths = {name: root / 'other-target-directory' / f'{name}.exe' for name in targets.values()}
        messages = [{
            'reason': 'compiler-artifact', 'target': {'name': name, 'kind': ['bin']},
            'package_id': f'path+file:///repo/{package}#0.1.0',
            'executable': str(paths[name]),
        } for package, name in targets.items()]
        messages[2]['package_id'] = 'path+file:///repo/clients/tui#agent-client-tui@0.1.0'
        messages.append({'reason': 'build-finished', 'success': True})
        self.assertEqual(cargo_artifacts(io.StringIO('\n'.join(map(json.dumps, messages)))), paths)
        messages[0]['package_id'] = 'path+file:///repo/unrelated#0.1.0'
        with self.assertRaises(ReleaseError):
            cargo_artifacts(io.StringIO('\n'.join(map(json.dumps, messages))))

    def test_native_target_must_be_reported_by_rustc(self):
        self.assertEqual(rust_identity('rustc 1.100.0\ncommit-hash: example\nhost: aarch64-apple-darwin\n'),
                         ('rustc 1.100.0', 'aarch64-apple-darwin'))
        with self.assertRaises(ReleaseError):
            rust_identity('rustc 1.100.0\nhost: wasm32-wasip1\n')
