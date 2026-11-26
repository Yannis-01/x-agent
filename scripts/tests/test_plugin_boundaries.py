import importlib.util
from pathlib import Path
import tempfile
import unittest

SPEC = importlib.util.spec_from_file_location("plugin_boundaries", Path(__file__).parents[1] / "check_plugin_boundaries.py")
CHECKER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CHECKER)


class PluginBoundaries(unittest.TestCase):
    def fixture(self, dependency, section="dependencies", owner="plugins/context-management/consumer"):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        members = [owner, "plugins/model-management/provider", "commons/contracts/service"]
        (root / "Cargo.toml").write_text('[workspace]\nmembers = ' + repr(members).replace("'", '"'), encoding="utf-8")
        for name in members:
            crate = root / name
            (crate / "src").mkdir(parents=True)
            (crate / "src/plugin.rs").write_text("", encoding="utf-8")
            (crate / "Cargo.toml").write_text('[package]\nname="' + crate.name + '"\nversion="0.1.0"\n', encoding="utf-8")
            if name.startswith("plugins/"):
                with (crate / "Cargo.toml").open("a", encoding="utf-8") as output:
                    domain = Path(name).parts[1]
                    output.write(f'\n[package.metadata.codeagent]\ndomain="{domain}"\nlogical_plugins=["example"]\n')
        manifest = root / owner / "Cargo.toml"
        with manifest.open("a", encoding="utf-8") as output:
            output.write(f"\n[{section}]\n{dependency}\n")
        return root

    def test_rejects_target_specific_implementation_dependency(self):
        root = self.fixture('provider = { path="../../model-management/provider" }', 'target.\'cfg(windows)\'.dependencies')
        self.assertTrue(CHECKER.check_boundaries(root))

    def test_accepts_contract_and_dev_fixture_dependencies(self):
        root = self.fixture('service = { path="../../../commons/contracts/service" }')
        manifest = root / "plugins/context-management/consumer/Cargo.toml"
        with manifest.open("a", encoding="utf-8") as output:
            output.write('\n[dev-dependencies]\nprovider = { path="../../model-management/provider" }\n')
        self.assertEqual(CHECKER.check_boundaries(root), [])

    def test_contract_cannot_hide_an_implementation_dependency(self):
        root = self.fixture('provider = { path="../../../plugins/model-management/provider" }', owner="commons/contracts/consumer")
        self.assertTrue(CHECKER.check_boundaries(root))

    def test_host_cannot_own_plugin_lifecycle(self):
        root = self.fixture('', owner="app/host")
        (root / "app/host/src/lib.rs").write_text("impl Plugin for Business {}", encoding="utf-8")
        self.assertTrue(CHECKER.check_boundaries(root))

    def test_published_tutorial_can_demonstrate_plugin_lifecycle(self):
        root = self.fixture('', owner="codeagent-plugin-tutorial/example")
        (root / "codeagent-plugin-tutorial/example/src/lib.rs").write_text("impl Plugin for Example {}", encoding="utf-8")
        self.assertEqual(CHECKER.check_boundaries(root), [])

    def test_rejects_flat_plugin_directory(self):
        root = self.fixture('', owner="plugins/consumer")
        self.assertTrue(any("business-domain" in problem for problem in CHECKER.check_boundaries(root)))

    def test_domain_metadata_must_follow_the_directory(self):
        root = self.fixture('')
        manifest = root / "plugins/context-management/consumer/Cargo.toml"
        manifest.write_text(manifest.read_text(encoding="utf-8").replace('domain="context-management"', 'domain="infrastructure"'), encoding="utf-8")
        self.assertTrue(any("must match" in problem for problem in CHECKER.check_boundaries(root)))

    def test_wire_cannot_depend_on_domain_or_runtime_ports(self):
        root = self.fixture('service = { path="../service" }', owner="commons/contracts/wire")
        self.assertTrue(any("wire DTOs" in problem for problem in CHECKER.check_boundaries(root)))

    def test_framework_cannot_depend_on_public_business_contracts(self):
        root = self.fixture('service = { path="../../commons/contracts/service" }', owner="kernel/cordis-kernel")
        self.assertTrue(any("Cordis framework" in problem for problem in CHECKER.check_boundaries(root)))

    def test_wire_cannot_inherit_a_local_dependency_disguised_as_serde(self):
        root = self.fixture('serde = { workspace=true }', owner="commons/contracts/wire")
        with (root / "Cargo.toml").open("a", encoding="utf-8") as output:
            output.write('\n[workspace.dependencies]\nserde = { path="commons/contracts/service" }\n')
        self.assertTrue(any("wire DTOs" in problem for problem in CHECKER.check_boundaries(root)))

    def test_client_cannot_depend_on_a_business_plugin(self):
        root = self.fixture('provider = { path="../../plugins/model-management/provider" }', owner="clients/example")
        self.assertTrue(any("clients must use" in problem for problem in CHECKER.check_boundaries(root)))
