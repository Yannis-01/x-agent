import io
import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from release_assets import ReleaseError  # noqa: E402
from release_build import cargo_artifacts, rust_identity  # noqa: E402


class ReleaseBuild(unittest.TestCase):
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
