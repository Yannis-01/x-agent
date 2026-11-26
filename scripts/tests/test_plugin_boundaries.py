import importlib.util
from pathlib import Path
import tempfile
import unittest

SPEC = importlib.util.spec_from_file_location("plugin_boundaries", Path(__file__).parents[1] / "check_plugin_boundaries.py")
CHECKER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CHECKER)


class PluginBoundaries(unittest.TestCase):
    def fixture(self, dependency, section="dependencies", owner="plugins/consumer"):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        members = [owner, "plugins/provider", "commons/contracts/service"]
        (root / "Cargo.toml").write_text('[workspace]\nmembers = ' + repr(members).replace("'", '"'), encoding="utf-8")
        for name in members:
            crate = root / name
            (crate / "src").mkdir(parents=True)
            (crate / "src/plugin.rs").write_text("", encoding="utf-8")
            (crate / "Cargo.toml").write_text('[package]\nname="' + crate.name + '"\nversion="0.1.0"\n', encoding="utf-8")
        manifest = root / owner / "Cargo.toml"
        with manifest.open("a", encoding="utf-8") as output:
            output.write(f"\n[{section}]\n{dependency}\n")
        return root

    def test_rejects_target_specific_implementation_dependency(self):
        root = self.fixture('provider = { path="../provider" }', 'target.\'cfg(windows)\'.dependencies')
        self.assertTrue(CHECKER.check_boundaries(root))

    def test_accepts_contract_and_dev_fixture_dependencies(self):
        root = self.fixture('service = { path="../../commons/contracts/service" }')
        manifest = root / "plugins/consumer/Cargo.toml"
        with manifest.open("a", encoding="utf-8") as output:
            output.write('\n[dev-dependencies]\nprovider = { path="../provider" }\n')
        self.assertEqual(CHECKER.check_boundaries(root), [])

    def test_contract_cannot_hide_an_implementation_dependency(self):
        root = self.fixture('provider = { path="../../../plugins/provider" }', owner="commons/contracts/consumer")
        self.assertTrue(CHECKER.check_boundaries(root))

    def test_host_cannot_own_plugin_lifecycle(self):
        root = self.fixture('', owner="app/host")
        (root / "app/host/src/lib.rs").write_text("impl Plugin for Business {}", encoding="utf-8")
        self.assertTrue(CHECKER.check_boundaries(root))

    def test_published_tutorial_can_demonstrate_plugin_lifecycle(self):
        root = self.fixture('', owner="codeagent-plugin-tutorial/example")
        (root / "codeagent-plugin-tutorial/example/src/lib.rs").write_text("impl Plugin for Example {}", encoding="utf-8")
        self.assertEqual(CHECKER.check_boundaries(root), [])
