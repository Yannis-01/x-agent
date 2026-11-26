import importlib.util
from pathlib import Path
import tempfile
import tomllib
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
            (crate / "src/lib.rs").write_text("", encoding="utf-8")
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
        self.assertTrue(any("consumer" in item and "production dependency provider" in item
                            and "model-management/provider" in item for item in CHECKER.check_boundaries(root)))

    def test_accepts_contract_and_dev_fixture_dependencies(self):
        root = self.fixture('service = { path="../../../commons/contracts/service" }')
        manifest = root / "plugins/context-management/consumer/Cargo.toml"
        with manifest.open("a", encoding="utf-8") as output:
            output.write('\n[dev-dependencies]\nprovider = { path="../../model-management/provider" }\n')
        self.assertEqual(CHECKER.check_boundaries(root), [])

    def test_contract_cannot_hide_an_implementation_dependency(self):
        root = self.fixture('provider = { path="../../../plugins/model-management/provider" }', owner="commons/contracts/consumer")
        self.assertTrue(any("commons/contracts/consumer" in item and "shared code must not depend" in item
                            and "model-management/provider" in item for item in CHECKER.check_boundaries(root)))

    def test_host_cannot_own_plugin_lifecycle(self):
        root = self.fixture('', owner="app/host")
        (root / "app/host/src/lib.rs").write_text("use cordis_kernel::Plugin; impl Plugin for Business {}", encoding="utf-8")
        self.assertTrue(any("app/host/src/lib.rs" in item and "Cordis lifecycle" in item
                            for item in CHECKER.check_boundaries(root)))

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
            output.write('\n[workspace.dependencies]\nserde = { package="service", path="commons/contracts/service" }\n')
        self.assertTrue(any("wire DTOs" in problem for problem in CHECKER.check_boundaries(root)))

    def test_client_cannot_depend_on_a_business_plugin(self):
        root = self.fixture('provider = { path="../../plugins/model-management/provider" }', owner="clients/example")
        self.assertTrue(any("clients must use" in problem for problem in CHECKER.check_boundaries(root)))

    def test_implicit_cargo_member_is_checked(self):
        root = self.fixture('provider = { path="../../plugins/model-management/provider" }', owner="app/host")
        (root / "Cargo.toml").write_text('[workspace]\nmembers=["app/host"]\n', encoding="utf-8")
        (root / "plugins/model-management/provider/src/lib.rs").write_text(
            'use cordis_kernel::Plugin as Adapter; impl Adapter for Business {}', encoding="utf-8")
        self.assertTrue(any("model-management/provider/src/lib.rs" in item and "Cordis lifecycle" in item
                            for item in CHECKER.check_boundaries(root)))

    def test_excluded_member_is_not_scanned(self):
        root = self.fixture('', owner="app/host")
        (root / "Cargo.toml").write_text('[workspace]\nmembers=["app/host"]\nexclude=["plugins/model-management/provider"]\n', encoding="utf-8")
        (root / "plugins/model-management/provider/src/lib.rs").write_text('impl Plugin for Business {}', encoding="utf-8")
        self.assertEqual(CHECKER.check_boundaries(root), [])

    def test_wire_uses_the_actual_package_name_after_renaming(self):
        root = self.fixture('serde = { package="reqwest", version="0.12" }', owner="commons/contracts/wire")
        self.assertTrue(any("wire DTOs" in item and "reqwest" in item for item in CHECKER.check_boundaries(root)))

    def test_imported_plugin_alias_cannot_hide_in_a_business_module(self):
        root = self.fixture('')
        (root / "plugins/context-management/consumer/src/lib.rs").write_text(
            'use cordis_kernel::{Plugin as Adapter, Service}; impl Adapter for Business {}', encoding="utf-8")
        self.assertTrue(any("consumer/src/lib.rs" in item and "Cordis lifecycle" in item for item in CHECKER.check_boundaries(root)))

    def test_examples_in_comments_and_raw_strings_are_not_implementations(self):
        root = self.fixture('', owner="app/host")
        (root / "app/host/src/lib.rs").write_text(
            '// impl Plugin for Example {}\n/* outer /* impl Plugin for Example {} */ end */\n'
            'const EXAMPLE: &str = r###"impl Plugin for Example {}"###;\n', encoding="utf-8")
        self.assertEqual(CHECKER.check_boundaries(root), [])

    def test_jenkins_contract_tasks_follow_the_canonical_contract_directories(self):
        config = tomllib.loads((CHECKER.ROOT / "bot-gate.toml").read_text(encoding="utf-8"))
        tasks = {task["name"]: task for task in config["tasks"]}
        for name, directory in (("schema-contracts", "schemas"), ("proto-contracts", "proto")):
            expected = f"commons/contracts/{directory}/tests"
            self.assertIn(name, config["custom"]["tasks"])
            self.assertEqual(tasks[name]["args"][-2:], ["-s", expected])
            self.assertTrue((CHECKER.ROOT / expected).is_dir())
        self.assertIn("plugin-boundaries", config["custom"]["tasks"])

    def test_custom_cargo_library_and_binary_entry_are_scanned(self):
        for kind in ("lib", "[bin]"):
            with self.subTest(kind=kind):
                root = self.fixture('', owner="app/host")
                crate = root / "app/host"
                with (crate / "Cargo.toml").open("a", encoding="utf-8") as output:
                    output.write(f'\n[{kind}]\nname="host"\npath="server.rs"\n')
                (crate / "server.rs").write_text('impl cordis_kernel::Plugin for Business {}', encoding="utf-8")
                self.assertTrue(any("app/host/server.rs" in item and "Cordis lifecycle" in item
                                    for item in CHECKER.check_boundaries(root)))

    def test_unrelated_plugin_traits_are_allowed(self):
        root = self.fixture('', owner="app/host")
        (root / "app/host/src/lib.rs").write_text(
            'use other_crate::Plugin; impl Plugin for Business {} impl other_crate::Plugin for Other {}', encoding="utf-8")
        self.assertEqual(CHECKER.check_boundaries(root), [])

    def test_legacy_build_dependency_tables_are_checked(self):
        for section in ("build_dependencies", "target.'cfg(windows)'.build_dependencies"):
            with self.subTest(section=section):
                root = self.fixture('provider = { path="../../model-management/provider" }', section)
                self.assertTrue(any("production dependency provider" in item and "model-management/provider" in item
                                    for item in CHECKER.check_boundaries(root)))

    def test_absolute_cordis_trait_path_is_checked(self):
        root = self.fixture('', owner="app/host")
        (root / "app/host/src/lib.rs").write_text('impl ::cordis_kernel::Plugin for Business {}', encoding="utf-8")
        self.assertTrue(any("app/host/src/lib.rs" in item and "Cordis lifecycle" in item for item in CHECKER.check_boundaries(root)))

    def test_sibling_modules_do_not_share_trait_imports(self):
        root = self.fixture('', owner="app/host")
        (root / "app/host/src/lib.rs").write_text(
            'mod framework { use cordis_kernel::Plugin; fn bound<T: Plugin>() {} } '
            'mod business { trait Plugin {} struct Business; impl Plugin for Business {} }', encoding="utf-8")
        self.assertEqual(CHECKER.check_boundaries(root), [])
        (root / "app/host/src/lib.rs").write_text(
            'mod framework { use ::cordis_kernel::Plugin as Adapter; impl Adapter for Business {} }', encoding="utf-8")
        self.assertTrue(any("app/host/src/lib.rs" in item and "Cordis lifecycle" in item for item in CHECKER.check_boundaries(root)))

    def test_function_and_block_imports_do_not_escape_their_scope(self):
        for source in (
            "fn local() { use cordis_kernel::Plugin; } trait Plugin {} impl Plugin for Business {}",
            "fn outer() { { use cordis_kernel::Plugin; } impl Plugin for Business {} }",
        ):
            self.assertFalse(CHECKER.implements_plugin(source, {"cordis_kernel"}))
        self.assertTrue(CHECKER.implements_plugin(
            "fn local() { use cordis_kernel::Plugin as Adapter; impl Adapter for Business {} }",
            {"cordis_kernel"}))
        self.assertTrue(CHECKER.implements_plugin(
            "use cordis_kernel::Plugin; fn local() { impl Plugin for Business {} }",
            {"cordis_kernel"}))

    def test_top_level_grouped_import_trees_are_expanded(self):
        for source in (
            "use {cordis_kernel::Plugin as Adapter}; impl Adapter for Business {}",
            "use {other::Thing, cordis_kernel::{Plugin as Adapter, Service}}; impl Adapter for Business {}",
            "use {::cordis_kernel::{self as framework}}; impl framework::Plugin for Business {}",
        ):
            self.assertTrue(CHECKER.implements_plugin(source, {"cordis_kernel"}), source)

    def test_custom_dynamic_and_static_library_entries_are_scanned(self):
        for kind in ("cdylib", "staticlib", "dylib"):
            with self.subTest(kind=kind):
                root = self.fixture('', owner="app/host")
                crate = root / "app/host"
                with (crate / "Cargo.toml").open("a", encoding="utf-8") as output:
                    output.write(f'\n[lib]\npath="server.rs"\ncrate-type=["{kind}"]\n')
                (crate / "server.rs").write_text('impl cordis_kernel::Plugin for Business {}', encoding="utf-8")
                self.assertTrue(any("app/host/server.rs" in problem for problem in CHECKER.check_boundaries(root)))
