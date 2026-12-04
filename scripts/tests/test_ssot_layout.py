import importlib.util
import json
from pathlib import Path
import sys
import tempfile
import unittest
ROOT=Path(__file__).resolve().parents[2]
sys.path.insert(0,str(ROOT/"scripts"))
SPEC=importlib.util.spec_from_file_location("ssot_layout",ROOT/"scripts/check_ssot_layout.py")
CHECKER=importlib.util.module_from_spec(SPEC);SPEC.loader.exec_module(CHECKER)
class SsotLayout(unittest.TestCase):
    def fixture(self):
        temporary=tempfile.TemporaryDirectory();self.addCleanup(temporary.cleanup);root=Path(temporary.name)
        data=json.loads((ROOT/"contracts/core-plugins.json").read_text(encoding="utf-8"));members=[]
        (root/"contracts").mkdir();(root/"contracts/core-plugins.json").write_text(json.dumps(data),encoding="utf-8")
        for directory in data["required_directories"]:(root/directory).mkdir(parents=True,exist_ok=True)
        for item in data["plugins"]:
            (root/"crates/core/plugins"/item["domain"]).mkdir(parents=True,exist_ok=True)
            if item["delivery"]=="reserved":continue
            directory=root/item["directory"];directory.mkdir(parents=True,exist_ok=True)
            (directory/"Cargo.toml").write_text('[package]\nname="'+item["package"]+'"\nversion="0.1.0"\n[package.metadata.codeagent]\nplugin_id="'+item["plugin_id"]+'"\nlogical_plugins=["'+item["plugin_id"]+'"]\n',encoding="utf-8")
            for file in ["src/plugin.rs","src/descriptor.rs","src/plugin/factory.rs","tests/plugin.rs","tests/contract.rs"]:
                path=directory/file;path.parent.mkdir(parents=True,exist_ok=True);path.write_text("",encoding="utf-8")
            members.append((directory,[]))
        return root,data,members
    def test_each_delivered_owner_has_one_real_member_and_reserved_owners_have_none(self):
        root,_,members=self.fixture();self.assertEqual(CHECKER.check_layout(root,members),[])
    def test_missing_lifecycle_suite_is_reported(self):
        root,_,members=self.fixture();(members[0][0]/"tests/plugin.rs").unlink();self.assertTrue(any("tests/plugin.rs" in p for p in CHECKER.check_layout(root,members)))
    def test_nested_implementation_cannot_hide_under_one_l2(self):
        root,_,members=self.fixture();path=members[0][0]/"helper/Cargo.toml";path.parent.mkdir();path.write_text("",encoding="utf-8");self.assertTrue(any("nested implementation" in p for p in CHECKER.check_layout(root,members)))
    def test_reserved_capability_cannot_be_counted_as_an_empty_crate(self):
        root,data,members=self.fixture();item=next(item for item in data["plugins"] if item["delivery"]=="reserved");path=root/item["directory"]/"Cargo.toml";path.parent.mkdir(parents=True);path.write_text("",encoding="utf-8");self.assertTrue(any("reserved capability" in p for p in CHECKER.check_layout(root,members)))
    def test_duplicate_logical_id_is_rejected(self):
        root,data,members=self.fixture();data["plugins"][1]["plugin_id"]=data["plugins"][0]["plugin_id"];(root/"contracts/core-plugins.json").write_text(json.dumps(data),encoding="utf-8");self.assertIn("Core requires unique logical plugin identities", CHECKER.check_layout(root,members))

    def test_http_server_is_required_in_addition_to_the_design_baseline(self):
        root, data, members = self.fixture()
        data["plugins"] = [item for item in data["plugins"] if item["plugin_id"] != "http_server"]
        (root / "contracts/core-plugins.json").write_text(json.dumps(data), encoding="utf-8")
        self.assertIn("Core requires one additional http_server plugin", CHECKER.check_layout(root, members))

    def test_subprocess_identity_is_required_even_when_total_count_is_unchanged(self):
        root, data, members = self.fixture()
        item = next(item for item in data["plugins"] if item["plugin_id"] == "local_subprocess_executor")
        item["plugin_id"] = "unrelated_provider"
        (root / "contracts/core-plugins.json").write_text(json.dumps(data), encoding="utf-8")
        self.assertIn("Core requires one additional local_subprocess_executor plugin", CHECKER.check_layout(root, members))

    def test_storage_is_required_in_addition_to_the_design_baseline(self):
        root, data, members = self.fixture()
        data["plugins"] = [item for item in data["plugins"] if item["plugin_id"] != "storage"]
        (root / "contracts/core-plugins.json").write_text(json.dumps(data), encoding="utf-8")
        self.assertIn("Core requires one additional storage plugin", CHECKER.check_layout(root, members))

    def test_session_controller_is_required_in_addition_to_the_design_baseline(self):
        root, data, members = self.fixture()
        data["plugins"] = [item for item in data["plugins"] if item["plugin_id"] != "session_controller"]
        (root / "contracts/core-plugins.json").write_text(json.dumps(data), encoding="utf-8")
        problems = CHECKER.check_layout(root, members)
        self.assertIn("Core requires one additional session_controller plugin", problems)

    def test_domain_set_is_the_eight_business_domains_plus_declared_root_level_plugins(self):
        root, data, members = self.fixture()
        for item in data["plugins"]:
            if item["plugin_id"] == "session_controller":
                item["domain"] = "undeclared-root-plugin"
                item["directory"] = "crates/core/plugins/undeclared-root-plugin"
        (root / "contracts/core-plugins.json").write_text(json.dumps(data), encoding="utf-8")
        self.assertIn("SSOT requires eight L1 domains plus the declared root-level plugins", CHECKER.check_layout(root, members))

    def test_a_business_domain_cannot_be_dropped(self):
        root, data, members = self.fixture()
        data["plugins"] = [item for item in data["plugins"] if item["domain"] != "observability"]
        (root / "contracts/core-plugins.json").write_text(json.dumps(data), encoding="utf-8")
        self.assertIn("SSOT requires eight L1 domains plus the declared root-level plugins", CHECKER.check_layout(root, members))
