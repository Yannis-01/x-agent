import importlib.util
import os
import re
from pathlib import Path
import tempfile
import tomllib
import unittest

SPEC = importlib.util.spec_from_file_location("plugin_boundaries", Path(__file__).parents[1] / "check_plugin_boundaries.py")
CHECKER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CHECKER)


class PluginBoundaries(unittest.TestCase):
    def fixture(self, dependency, section="dependencies", owner="crates/core/plugins/context-management/consumer"):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        # The workspace sits beside the Cordis sibling the way the real checkouts do.
        root = Path(temp.name) / "CodeAgent"
        root.mkdir()
        members = [owner, "crates/core/plugins/model-management/provider", "crates/core/contracts/service"]
        (root / "Cargo.toml").write_text('[workspace]\nmembers = ' + repr(members).replace("'", '"'), encoding="utf-8")
        for name in members:
            crate = root / name
            (crate / "src").mkdir(parents=True)
            (crate / "src/plugin.rs").write_text("", encoding="utf-8")
            (crate / "src/lib.rs").write_text("", encoding="utf-8")
            (crate / "Cargo.toml").write_text('[package]\nname="' + ("codeagent-plugin-" + crate.name if name.startswith("crates/core/plugins/") else crate.name) + '"\nversion="0.1.0"\n', encoding="utf-8")
            if name.startswith("crates/core/plugins/"):
                with (crate / "Cargo.toml").open("a", encoding="utf-8") as output:
                    domain = Path(name).parts[3]
                    output.write(f'\n[package.metadata.codeagent]\ndomain="{domain}"\nplugin_id="{crate.name.replace(chr(45),chr(95))}"\nlogical_plugins=["{crate.name.replace(chr(45),chr(95))}"]\n')
        def canonical_dependency(match):
            path=match[1]
            if path.endswith("model-management/provider"):
                target=root/"crates/core/plugins/model-management/provider"
            elif path.endswith("/service") or path == "service":
                target=root/"crates/core/contracts/service"
            else:
                return match[0]
            return 'path="'+os.path.relpath(target,root/owner).replace("\\","/")+'"'
        dependency=re.sub(r'path\s*=\s*"([^"]+)"',canonical_dependency,dependency)
        if 'model-management/provider' in dependency and 'package=' not in dependency:
            dependency=dependency.replace('{', '{ package="codeagent-plugin-provider",',1)
        manifest = root / owner / "Cargo.toml"
        with manifest.open("a", encoding="utf-8") as output:
            output.write(f"\n[{section}]\n{dependency}\n")
        return root

    def sibling(self, root, name="CodeAgent-Cordis"):
        crate = root.parent / name / "crates/cordis/cordis-rs"
        (crate / "src").mkdir(parents=True)
        (crate / "src/lib.rs").write_text("", encoding="utf-8")
        (crate / "Cargo.toml").write_text('[package]\nname="cordis-rs"\nversion="0.2.0"\nedition="2024"\n', encoding="utf-8")

    def test_rejects_target_specific_implementation_dependency(self):
        root = self.fixture('provider = { path="../../model-management/provider" }', 'target.\'cfg(windows)\'.dependencies')
        self.assertTrue(any("consumer" in item and "production dependency provider" in item
                            and "model-management/provider" in item for item in CHECKER.check_boundaries(root)))

    def test_accepts_contract_and_dev_fixture_dependencies(self):
        root = self.fixture('service = { path="../../../crates/core/contracts/service" }')
        manifest = root / "crates/core/plugins/context-management/consumer/Cargo.toml"
        with manifest.open("a", encoding="utf-8") as output:
            output.write('\n[dev-dependencies]\nprovider = { package="codeagent-plugin-provider", path="../../model-management/provider" }\n')
        self.assertEqual(CHECKER.check_boundaries(root), [])

    def test_contract_cannot_hide_an_implementation_dependency(self):
        root = self.fixture('provider = { path="../../../crates/core/plugins/model-management/provider" }', owner="crates/core/contracts/consumer")
        self.assertTrue(any("crates/core/contracts/consumer" in item and "shared code must not depend" in item
                            and "model-management/provider" in item for item in CHECKER.check_boundaries(root)))

    def test_host_cannot_own_plugin_lifecycle(self):
        root = self.fixture('', owner="apps/host")
        (root / "apps/host/src/lib.rs").write_text("use cordis_kernel::Plugin; impl Plugin for Business {}", encoding="utf-8")
        self.assertTrue(any("apps/host/src/lib.rs" in item and "Cordis lifecycle" in item
                            for item in CHECKER.check_boundaries(root)))

    def test_published_tutorial_can_demonstrate_plugin_lifecycle(self):
        root = self.fixture('', owner="examples/plugins/example")
        (root / "examples/plugins/example/src/lib.rs").write_text("impl Plugin for Example {}", encoding="utf-8")
        self.assertEqual(CHECKER.check_boundaries(root), [])

    def test_rejects_flat_plugin_directory(self):
        root = self.fixture('', owner="crates/core/plugins/consumer")
        self.assertTrue(any("business-domain" in problem for problem in CHECKER.check_boundaries(root)))

    def test_domain_metadata_must_follow_the_directory(self):
        root = self.fixture('')
        manifest = root / "crates/core/plugins/context-management/consumer/Cargo.toml"
        manifest.write_text(manifest.read_text(encoding="utf-8").replace('domain="context-management"', 'domain="infrastructure"'), encoding="utf-8")
        self.assertTrue(any("must match" in problem for problem in CHECKER.check_boundaries(root)))

    def test_wire_cannot_depend_on_domain_or_runtime_ports(self):
        root = self.fixture('service = { path="../service" }', owner="crates/core/wire/core-wire")
        self.assertTrue(any("wire DTOs" in problem for problem in CHECKER.check_boundaries(root)))

    def test_cordis_git_dependency_requires_the_supported_repository(self):
        root = self.fixture('cordis-rs = { workspace=true }', owner="crates/core/contracts/consumer")
        self.sibling(root)
        git = '{ git="ssh://git@atomgit.com/rit-cac/CodeAgent-Cordis.git", tag="v0.2.0" }'
        with (root / "Cargo.toml").open("a", encoding="utf-8") as output:
            output.write('\n[workspace.dependencies]\ncordis-rs = ' + git + '\n')
        self.assertEqual(CHECKER.check_boundaries(root), [])
        original = (root / "Cargo.toml").read_text(encoding="utf-8")
        for replaced, expected in (
            ('{ path="../CodeAgent-Cordis/crates/cordis/cordis-rs" }', "leaves the workspace"),
            ('{ git="https://example.com/other/cordis.git" }', "must come from the Cordis framework repository"),
        ):
            (root / "Cargo.toml").write_text(original.replace(git, replaced), encoding="utf-8")
            self.assertTrue(any("crates/core/contracts/consumer" in item and expected in item
                                for item in CHECKER.check_boundaries(root)), replaced)

    def test_only_flaghub_package_can_use_its_repository_at_a_full_revision(self):
        root = self.fixture('flags = { workspace=true }', owner="crates/common/consumer")
        manifest = root / "Cargo.toml"
        original = manifest.read_text(encoding="utf-8")
        source = 'git="ssh://git@gitcode.com/liyongqin/FlagHubSDK.git"'
        revision = 'rev="eaa46c4cdf7422e4f9aca1294cb96881145f47f5"'
        package = 'package="codeagent-flaghub-sdk"'
        for declaration, expected in (
            (f"{package}, {source}, {revision}", None),
            (f"{package}, {source}", "full commit SHA"),
            (f'{package}, {source}, rev="eaa46c4"', "full commit SHA"),
            (f'{package}, {source}, branch="main"', "full commit SHA"),
            (f'{package}, {source}, tag="v0.1.3"', "full commit SHA"),
            (f'{package}, git="ssh://git@gitcode.com/other/FlagHubSDK.git", {revision}', "FlagHubSDK repository"),
            (f'package="unrelated", {source}, {revision}', "not an approved external git dependency"),
            (f'{package}, version="0.1.3"', "FlagHubSDK repository"),
        ):
            with self.subTest(declaration=declaration):
                manifest.write_text(original + f'\n[workspace.dependencies]\nflags = {{ {declaration} }}\n',
                                    encoding="utf-8")
                problems = CHECKER.check_boundaries(root)
                if expected is None:
                    self.assertEqual(problems, [])
                else:
                    self.assertTrue(any(expected in problem for problem in problems), problems)

    def test_flaghub_sdk_cannot_replace_the_pinned_checkout(self):
        root = self.fixture('codeagent-flaghub-sdk = { workspace=true }', owner="crates/common/consumer")
        replacement = root / "replacement"
        (replacement / "src").mkdir(parents=True)
        (replacement / "src/lib.rs").write_text("", encoding="utf-8")
        (replacement / "Cargo.toml").write_text(
            '[package]\nname="codeagent-flaghub-sdk"\nversion="0.1.3"\n', encoding="utf-8")
        with (root / "Cargo.toml").open("a", encoding="utf-8") as output:
            output.write(
                '\n[workspace.dependencies]\n'
                'codeagent-flaghub-sdk = { git="ssh://git@gitcode.com/liyongqin/FlagHubSDK.git", '
                'rev="eaa46c4cdf7422e4f9aca1294cb96881145f47f5" }\n'
                '[patch."ssh://git@gitcode.com/liyongqin/FlagHubSDK.git"]\n'
                'codeagent-flaghub-sdk = { path="replacement" }\n'
            )
        self.assertTrue(any("FlagHubSDK cannot use a patched source" in problem
                            for problem in CHECKER.check_boundaries(root)))

    def test_client_cannot_depend_on_the_cordis_repository(self):
        root = self.fixture('cordis-rs = { workspace=true }', owner="clients/example")
        with (root / "Cargo.toml").open("a", encoding="utf-8") as output:
            output.write('\n[workspace.dependencies]\ncordis-rs = { git="ssh://git@atomgit.com/rit-cac/CodeAgent-Cordis.git", tag="v0.2.0" }\n')
        self.assertTrue(any("clients must use" in problem for problem in CHECKER.check_boundaries(root)))

    def test_wire_cannot_inherit_a_local_dependency_disguised_as_serde(self):
        root = self.fixture('serde = { workspace=true }', owner="crates/core/wire/core-wire")
        with (root / "Cargo.toml").open("a", encoding="utf-8") as output:
            output.write('\n[workspace.dependencies]\nserde = { package="service", path="crates/core/contracts/service" }\n')
        self.assertTrue(any("wire DTOs" in problem for problem in CHECKER.check_boundaries(root)))

    def test_client_cannot_depend_on_a_business_plugin(self):
        root = self.fixture('provider = { path="../../crates/core/plugins/model-management/provider" }', owner="clients/example")
        self.assertTrue(any("clients must use" in problem for problem in CHECKER.check_boundaries(root)))

    def test_implicit_cargo_member_is_checked(self):
        root = self.fixture('provider = { path="../../crates/core/plugins/model-management/provider" }', owner="apps/host")
        (root / "Cargo.toml").write_text('[workspace]\nmembers=["apps/host"]\n', encoding="utf-8")
        (root / "crates/core/plugins/model-management/provider/src/lib.rs").write_text(
            'use cordis_kernel::Plugin as Adapter; impl Adapter for Business {}', encoding="utf-8")
        self.assertTrue(any("model-management/provider/src/lib.rs" in item and "Cordis lifecycle" in item
                            for item in CHECKER.check_boundaries(root)))

    def test_excluded_member_is_not_scanned(self):
        root = self.fixture('', owner="apps/host")
        (root / "Cargo.toml").write_text('[workspace]\nmembers=["apps/host"]\nexclude=["crates/core/plugins/model-management/provider"]\n', encoding="utf-8")
        (root / "crates/core/plugins/model-management/provider/src/lib.rs").write_text('impl Plugin for Business {}', encoding="utf-8")
        self.assertEqual(CHECKER.check_boundaries(root), [])

    def test_wire_uses_the_actual_package_name_after_renaming(self):
        root = self.fixture('serde = { package="reqwest", version="0.12" }', owner="crates/core/wire/core-wire")
        self.assertTrue(any("wire DTOs" in item and "reqwest" in item for item in CHECKER.check_boundaries(root)))

    def test_imported_plugin_alias_cannot_hide_in_a_business_module(self):
        root = self.fixture('')
        (root / "crates/core/plugins/context-management/consumer/src/lib.rs").write_text(
            'use cordis_kernel::{Plugin as Adapter, Service}; impl Adapter for Business {}', encoding="utf-8")
        self.assertTrue(any("consumer/src/lib.rs" in item and "Cordis lifecycle" in item for item in CHECKER.check_boundaries(root)))

    def test_examples_in_comments_and_raw_strings_are_not_implementations(self):
        root = self.fixture('', owner="apps/host")
        (root / "apps/host/src/lib.rs").write_text(
            '// impl Plugin for Example {}\n/* outer /* impl Plugin for Example {} */ end */\n'
            'const EXAMPLE: &str = r###"impl Plugin for Example {}"###;\n', encoding="utf-8")
        self.assertEqual(CHECKER.check_boundaries(root), [])

    def test_jenkins_contract_tasks_follow_the_canonical_contract_directories(self):
        config = tomllib.loads((CHECKER.ROOT / "bot-gate.toml").read_text(encoding="utf-8"))
        tasks = {task["name"]: task for task in config["tasks"]}
        for name, directory in (("schema-contracts", "schemas"), ("proto-contracts", "proto")):
            expected = f"contracts/{directory}/tests"
            self.assertIn(name, config["custom"]["tasks"])
            self.assertEqual(tasks[name]["args"][-2:], ["-s", expected])
            self.assertTrue((CHECKER.ROOT / expected).is_dir())
        self.assertIn("plugin-boundaries", config["custom"]["tasks"])

    def test_custom_cargo_library_and_binary_entry_are_scanned(self):
        for kind in ("lib", "[bin]"):
            with self.subTest(kind=kind):
                root = self.fixture('', owner="apps/host")
                crate = root / "apps/host"
                with (crate / "Cargo.toml").open("a", encoding="utf-8") as output:
                    output.write(f'\n[{kind}]\nname="host"\npath="server.rs"\n')
                (crate / "server.rs").write_text('impl cordis_kernel::Plugin for Business {}', encoding="utf-8")
                self.assertTrue(any("apps/host/server.rs" in item and "Cordis lifecycle" in item
                                    for item in CHECKER.check_boundaries(root)))

    def test_unrelated_plugin_traits_are_allowed(self):
        root = self.fixture('', owner="apps/host")
        (root / "apps/host/src/lib.rs").write_text(
            'use other_crate::Plugin; impl Plugin for Business {} impl other_crate::Plugin for Other {}', encoding="utf-8")
        self.assertEqual(CHECKER.check_boundaries(root), [])

    def test_legacy_build_dependency_tables_are_checked(self):
        for section in ("build_dependencies", "target.'cfg(windows)'.build_dependencies"):
            with self.subTest(section=section):
                root = self.fixture('provider = { path="../../model-management/provider" }', section)
                self.assertTrue(any("production dependency provider" in item and "model-management/provider" in item
                                    for item in CHECKER.check_boundaries(root)))

    def test_absolute_cordis_trait_path_is_checked(self):
        root = self.fixture('', owner="apps/host")
        (root / "apps/host/src/lib.rs").write_text('impl ::cordis_kernel::Plugin for Business {}', encoding="utf-8")
        self.assertTrue(any("apps/host/src/lib.rs" in item and "Cordis lifecycle" in item for item in CHECKER.check_boundaries(root)))

    def test_sibling_modules_do_not_share_trait_imports(self):
        root = self.fixture('', owner="apps/host")
        (root / "apps/host/src/lib.rs").write_text(
            'mod framework { use cordis_kernel::Plugin; fn bound<T: Plugin>() {} } '
            'mod business { trait Plugin {} struct Business; impl Plugin for Business {} }', encoding="utf-8")
        self.assertEqual(CHECKER.check_boundaries(root), [])
        (root / "apps/host/src/lib.rs").write_text(
            'mod framework { use ::cordis_kernel::Plugin as Adapter; impl Adapter for Business {} }', encoding="utf-8")
        self.assertTrue(any("apps/host/src/lib.rs" in item and "Cordis lifecycle" in item for item in CHECKER.check_boundaries(root)))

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
                root = self.fixture('', owner="apps/host")
                crate = root / "apps/host"
                with (crate / "Cargo.toml").open("a", encoding="utf-8") as output:
                    output.write(f'\n[lib]\npath="server.rs"\ncrate-type=["{kind}"]\n')
                (crate / "server.rs").write_text('impl cordis_kernel::Plugin for Business {}', encoding="utf-8")
                self.assertTrue(any("apps/host/server.rs" in problem for problem in CHECKER.check_boundaries(root)))

    def test_trait_reexports_cannot_move_lifecycle_into_business_modules(self):
        root = self.fixture('')
        source = root / "crates/core/plugins/context-management/consumer/src"
        (source / "lib.rs").write_text('mod prelude; mod facade; mod business;', encoding="utf-8")
        (source / "prelude.rs").write_text('pub use cordis_plugin_sdk::Plugin as Adapter;', encoding="utf-8")
        (source / "facade.rs").write_text('pub use crate::prelude::Adapter as Lifecycle;', encoding="utf-8")
        (source / "business.rs").write_text('use crate::facade::Lifecycle; impl Lifecycle for Business {}', encoding="utf-8")
        self.assertTrue(any("business.rs" in item for item in CHECKER.check_boundaries(root)))

    def test_wire_rejects_a_local_serde_patch(self):
        root = self.fixture('serde="1"', owner="crates/core/wire/core-wire")
        replacement = root / "replacement"
        (replacement / "src").mkdir(parents=True)
        (replacement / "src/lib.rs").write_text('', encoding="utf-8")
        (replacement / "Cargo.toml").write_text('[package]\nname="serde"\nversion="1.0.0"\n', encoding="utf-8")
        with (root / "Cargo.toml").open("a", encoding="utf-8") as target:
            target.write('\n[patch.crates-io]\nserde={path="replacement"}\n')
        self.assertTrue(any("patched source" in item for item in CHECKER.check_boundaries(root)))

    def test_root_package_and_submembers_are_checked(self):
        root = self.fixture('')
        with (root / "Cargo.toml").open("a", encoding="utf-8") as target:
            target.write('\n[package]\nname="root-package"\nversion="0.1.0"\n')
        (root / "src").mkdir()
        (root / "src/lib.rs").write_text('impl cordis_rs::Plugin for Business {}', encoding="utf-8")
        self.assertTrue(any("src/lib.rs" in item for item in CHECKER.check_boundaries(root)))
