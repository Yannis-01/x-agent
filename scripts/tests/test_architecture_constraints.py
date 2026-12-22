import importlib.util
import json
from pathlib import Path
import tempfile
import unittest

SCRIPTS = Path(__file__).parents[1]
SPEC = importlib.util.spec_from_file_location("architecture_constraints", SCRIPTS / "check_architecture_constraints.py")
AC = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(AC)
DP_SPEC = importlib.util.spec_from_file_location("domain_purity", SCRIPTS / "check_domain_purity.py")
DP = importlib.util.module_from_spec(DP_SPEC)
DP_SPEC.loader.exec_module(DP)


def fixture_workspace(directory, members):
    root = Path(directory) / "AgentCore"
    root.mkdir()
    names = list(members)
    (root / "Cargo.toml").write_text(
        '[workspace]\nresolver = "3"\nmembers = ' + json.dumps(names) + '\n[workspace.dependencies]\n',
        encoding="utf-8")
    for name, (layer_dir, deps) in members.items():
        crate = root / name
        (crate / "src").mkdir(parents=True)
        (crate / "src/lib.rs").write_text("", encoding="utf-8")
        package = "codeagent-plugin-" + Path(name).name if "/plugins/" in name else Path(name).name
        manifest = '[package]\nname = "' + package + '"\nversion = "0.1.0"\nedition = "2024"\n'
        if "/plugins/" in name:
            domain = Path(name).parts[3]
            manifest += ('\n[package.metadata.codeagent]\ndomain="' + domain + '"\n'
                         'plugin_id="' + Path(name).name.replace("-", "_") + '"\n'
                         'logical_plugins=["' + Path(name).name.replace("-", "_") + '"]\n')
        if deps:
            manifest += "\n[dependencies]\n"
            for dep_name, dep_path in deps.items():
                manifest += dep_name + ' = { path = "' + dep_path + '" }\n'
        (crate / "Cargo.toml").write_text(manifest, encoding="utf-8")
    return root


class LayerMatrix(unittest.TestCase):
    def test_bootstrap_support_crates_are_runtime(self):
        self.assertEqual(AC.layer_of(Path("crates/core/bootstrap-plan")), "runtime")
        self.assertEqual(AC.layer_of(Path("crates/core/bootstrap-agent-kernel")), "runtime")
        self.assertEqual(AC.layer_of(Path("CodeAgent-Cordis/cordis-rs")), "cordis")

    def test_plugin_to_plugin_edge_is_reported(self):
        with tempfile.TemporaryDirectory() as directory:
            root = fixture_workspace(directory, {
                "crates/core/plugins/tools-and-extensions/tool-fs": ("plugin", {"codeagent-plugin-tool-runtime": "../tool-runtime"}),
                "crates/core/plugins/tools-and-extensions/tool-runtime": ("plugin", {}),
            })
            findings, active = AC.check(root, [])
            keys = {f["key"] for f in findings}
            self.assertIn("layer-edge:crates/core/plugins/tools-and-extensions/tool-fs->crates/core/plugins/tools-and-extensions/tool-runtime", keys)
            self.assertTrue(active)

    def test_unresolved_root_still_sees_in_repo_path_dependencies(self):
        # A caller passing an unresolved root (e.g. through a symlink or `..`)
        # must not make every in-repo dependency look external. Reproduce by
        # feeding a path that only differs from the real one by a `..` hop.
        with tempfile.TemporaryDirectory() as directory:
            root = fixture_workspace(directory, {
                "crates/core/plugins/tools-and-extensions/tool-fs": ("plugin", {"codeagent-plugin-tool-runtime": "../tool-runtime"}),
                "crates/core/plugins/tools-and-extensions/tool-runtime": ("plugin", {}),
            })
            unresolved = root / "crates" / ".."
            self.assertNotEqual(unresolved.resolve(), unresolved)  # genuinely non-canonical
            edges = AC.production_edges(unresolved)
            targets = {t.as_posix() for _, t, _ in edges}
            self.assertIn("crates/core/plugins/tools-and-extensions/tool-runtime", targets, edges)

    def test_registered_gap_passes_and_stale_registration_fails(self):
        with tempfile.TemporaryDirectory() as directory:
            root = fixture_workspace(directory, {
                "crates/core/plugins/tools-and-extensions/tool-fs": ("plugin", {"codeagent-plugin-tool-runtime": "../tool-runtime"}),
                "crates/core/plugins/tools-and-extensions/tool-runtime": ("plugin", {}),
            })
            key = "layer-edge:crates/core/plugins/tools-and-extensions/tool-fs->crates/core/plugins/tools-and-extensions/tool-runtime"
            findings, active = AC.check(root, [{"key": key, "design_ref": "§7"}])
            self.assertEqual(active, [])
            findings, active = AC.check(root, [{"key": key, "design_ref": "§7"},
                                               {"key": "layer-edge:gone->gone", "design_ref": "§7"}])
            self.assertEqual([f["rule"] for f in active], ["stale-exception"])

    def test_contract_to_plugin_edge_is_reported(self):
        with tempfile.TemporaryDirectory() as directory:
            root = fixture_workspace(directory, {
                "crates/core/contracts/service": ("contract", {"codeagent-plugin-tool-runtime": "../../plugins/tools-and-extensions/tool-runtime"}),
                "crates/core/plugins/tools-and-extensions/tool-runtime": ("plugin", {}),
            })
            findings, _ = AC.check(root, [])
            self.assertTrue(any(f["rule"] == "layer-edge" and "contracts/service" in f["key"] for f in findings))


class DomainPurity(unittest.TestCase):
    def test_banned_dependency_is_reported(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            crate = root / DP.SESSION
            (crate / "src").mkdir(parents=True)
            (crate / "src/lib.rs").write_text("", encoding="utf-8")
            (crate / "Cargo.toml").write_text(
                '[package]\nname="codeagent-plugin-session-management"\nversion="0.1.0"\n'
                '[dependencies]\nrusqlite = "0.32"\n', encoding="utf-8")
            for other in (DP.PERMISSION, DP.APPROVAL):
                (root / other / "src").mkdir(parents=True)
                (root / other / "Cargo.toml").write_text('[package]\nname="p"\nversion="0.1.0"\n', encoding="utf-8")
            findings = DP.check(root)
            self.assertTrue(any(f["key"] == "domain-purity:session:rusqlite" for f in findings))

    def test_test_files_do_not_count_as_production_content(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            crate = root / DP.SESSION
            (crate / "src").mkdir(parents=True)
            (crate / "tests").mkdir(parents=True)
            (crate / "Cargo.toml").write_text('[package]\nname="s"\nversion="0.1.0"\n', encoding="utf-8")
            (crate / "tests/brand.rs").write_text('"CodeAgent — an interactive CLI"', encoding="utf-8")
            for other in (DP.PERMISSION, DP.APPROVAL):
                (root / other / "src").mkdir(parents=True)
                (root / other / "Cargo.toml").write_text('[package]\nname="x"\nversion="0.1.0"\n', encoding="utf-8")
            findings = DP.check(root)
            # 测试目录的内容不算违规
            self.assertFalse(any(f["rule"] == "domain-purity:brand-prompt" for f in findings))
            # 同一段内容放进生产目录则必须报，且带文件与命中数
            (crate / "src/brand.rs").write_text('"CodeAgent — an interactive CLI"', encoding="utf-8")
            findings = DP.check(root)
            hit = [f for f in findings if f["rule"] == "domain-purity:brand-prompt"]
            self.assertEqual(len(hit), 1)
            self.assertTrue(hit[0]["file"].endswith("src/brand.rs"))
            self.assertEqual(hit[0]["hits"], 1)

    def test_renamed_dependency_package_is_resolved_for_banned_check(self):
        # `db = { package = "sqlx" }` depends on sqlx even though the key says db
        manifest = {"dependencies": {"db": {"package": "sqlx", "version": "0.8"},
                                     "rusqlite": "0.31",
                                     "tokio": {"version": "1"}}}
        names = DP.production_dependency_names(manifest)
        self.assertIn("sqlx", names)
        self.assertIn("rusqlite", names)
        self.assertIn("tokio", names)
        self.assertNotIn("db", names)

    def test_weak_digest_is_reported(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for crate in (DP.SESSION, DP.PERMISSION):
                (root / crate / "src").mkdir(parents=True)
                (root / crate / "Cargo.toml").write_text('[package]\nname="x"\nversion="0.1.0"\n', encoding="utf-8")
            approval = root / DP.APPROVAL / "src"
            approval.mkdir(parents=True)
            (root / DP.APPROVAL / "Cargo.toml").write_text('[package]\nname="a"\nversion="0.1.0"\n', encoding="utf-8")
            (approval / "ask.rs").write_text("let h = DefaultHasher::new();", encoding="utf-8")
            findings = DP.check(root)
            hit = [f for f in findings if f["rule"] == "domain-purity:weak-digest"]
            self.assertEqual(len(hit), 1)
            self.assertTrue(hit[0]["file"].endswith("ask.rs"))
            self.assertEqual(hit[0]["hits"], 1)


class RegistryIntegrity(unittest.TestCase):
    def test_every_registered_entry_has_a_design_reference(self):
        registry = json.loads((SCRIPTS / "architecture_exceptions.json").read_text(encoding="utf-8"))
        for entry in registry["exceptions"]:
            self.assertTrue(entry.get("design_ref"), entry["key"])
            self.assertTrue(entry.get("gap"), entry["key"])

    def test_registry_keys_are_unique(self):
        registry = json.loads((SCRIPTS / "architecture_exceptions.json").read_text(encoding="utf-8"))
        keys = [entry["key"] for entry in registry["exceptions"]]
        self.assertEqual(len(keys), len(set(keys)))


if __name__ == "__main__":
    unittest.main()
