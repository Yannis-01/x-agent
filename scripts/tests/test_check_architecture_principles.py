import importlib.util
from pathlib import Path
import tempfile
import unittest

SCRIPT = Path(__file__).parents[1] / "check_architecture_principles.py"
SPEC = importlib.util.spec_from_file_location("architecture_principles", SCRIPT)
CHECKER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CHECKER)

PORTS = """
pub trait ModelPort: Send + Sync {}
pub trait ToolPort: Send + Sync {}
pub trait RunStore: Send + Sync {}
pub trait EventSink: Send + Sync {}
"""
IDENTITIES = """
id_type!(ConversationId);
id_type!(TurnId);
id_type!(RunId);
id_type!(CallId);
pub struct Revision(pub u64);
"""
SPEC_MANIFEST = """
[package]
name = "agent-core-spec"
[dependencies]
tokio = { version = "1", default-features = false, features = ["sync"] }
"""
KERNEL_MANIFEST = """
[package]
name = "agent-core-kernel"
[dependencies]
agent-core-spec.workspace = true
tokio = { version = "1", default-features = false, features = ["sync"] }
"""


def dependency(name, kind=None, features=("sync",), defaults=False):
    return {"name": name, "kind": kind, "features": list(features),
            "uses_default_features": defaults}


def build_fixture(directory, *, ports=PORTS, identities=IDENTITIES,
                    spec_manifest=SPEC_MANIFEST, kernel_manifest=KERNEL_MANIFEST):
    root = Path(directory) / "AgentCore"
    spec_dir = Path(directory) / "CodeAgentContracts/crates/agent-core-spec"
    kernel_dir = root / "crates/common/agent-core-kernel"
    ports_path = spec_dir / "src/agent_kernel/runtime/ports.rs"
    ports_path.parent.mkdir(parents=True, exist_ok=True)
    ports_path.write_text(ports, encoding="utf-8")
    ids_path = spec_dir / "src/ids.rs"
    ids_path.write_text(identities, encoding="utf-8")
    spec_manifest_path = spec_dir / "Cargo.toml"
    spec_manifest_path.write_text(spec_manifest, encoding="utf-8")
    kernel_dir.mkdir(parents=True, exist_ok=True)
    kernel_manifest_path = kernel_dir / "Cargo.toml"
    kernel_manifest_path.write_text(kernel_manifest, encoding="utf-8")
    packages = [
        {
            "name": "agent-core-spec",
            "source": CHECKER.CONTRACTS_SOURCE + "a" * 40,
            "manifest_path": str(spec_manifest_path),
            "dependencies": [dependency("tokio")],
        },
        {
            "name": "agent-core-kernel",
            "source": None,
            "manifest_path": str(kernel_manifest_path),
            "dependencies": [dependency("agent-core-spec"), dependency("tokio")],
        },
    ]
    return root, packages, ids_path


def rules(issues):
    return sorted(issue["rule"] for issue in issues)


class ArchitecturePrinciplesTests(unittest.TestCase):
    def test_reviewed_baseline_passes(self):
        with tempfile.TemporaryDirectory() as directory:
            root, packages, _ = build_fixture(directory)
            self.assertEqual(CHECKER.check_architecture(packages, root), [])

    def test_required_port_must_stay_in_the_protocol_ports_module(self):
        with tempfile.TemporaryDirectory() as directory:
            root, packages, _ = build_fixture(
                directory, ports=PORTS.replace("pub trait EventSink: Send + Sync {}\n", ""))
            issues = CHECKER.check_architecture(packages, root)
            self.assertEqual(rules(issues), ["port-missing"])
            self.assertIn("EventSink", issues[0]["message"])

    def test_policy_service_is_rejected_anywhere_in_the_protocol(self):
        with tempfile.TemporaryDirectory() as directory:
            root, packages, ids = build_fixture(directory)
            ids.write_text(IDENTITIES + "pub trait PolicyService {}\n", encoding="utf-8")
            self.assertEqual(rules(CHECKER.check_architecture(packages, root)), ["fifth-port"])

    def test_unreviewed_helper_in_ports_module_is_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            root, packages, _ = build_fixture(directory, ports=PORTS + "pub trait AuditHelper {}\n")
            self.assertEqual(rules(CHECKER.check_architecture(packages, root)), ["unapproved-port"])

    def test_new_port_trait_outside_ports_module_is_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            root, packages, ids = build_fixture(directory)
            ids.write_text(IDENTITIES + "pub trait AuditPort {}\n", encoding="utf-8")
            self.assertEqual(rules(CHECKER.check_architecture(packages, root)), ["unapproved-port"])

    def test_missing_execution_identity_is_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            root, packages, _ = build_fixture(
                directory, identities=IDENTITIES.replace("id_type!(CallId);\n", ""))
            self.assertEqual(rules(CHECKER.check_architecture(packages, root)), ["id-missing"])

    def test_unreviewed_dependency_is_rejected_even_for_tests(self):
        with tempfile.TemporaryDirectory() as directory:
            root, packages, _ = build_fixture(directory)
            packages[0]["dependencies"].append(dependency("axum", "dev"))
            issues = CHECKER.check_architecture(packages, root)
            self.assertEqual(rules(issues), ["unapproved-dependency"])
            self.assertIn("dev dependency axum", issues[0]["message"])

    def test_kernel_must_depend_on_protocol(self):
        with tempfile.TemporaryDirectory() as directory:
            root, packages, _ = build_fixture(directory)
            packages[1]["dependencies"] = [dependency("tokio")]
            self.assertEqual(rules(CHECKER.check_architecture(packages, root)),
                             ["dependency-direction"])

    def test_protocol_must_not_depend_on_kernel(self):
        with tempfile.TemporaryDirectory() as directory:
            root, packages, _ = build_fixture(directory)
            packages[0]["dependencies"].append(dependency("agent-core-kernel"))
            self.assertEqual(rules(CHECKER.check_architecture(packages, root)),
                             ["dependency-direction", "unapproved-dependency"])

    def test_tokio_transport_features_are_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            root, packages, _ = build_fixture(directory)
            packages[0]["dependencies"] = [dependency("tokio", features=("sync", "net"))]
            self.assertEqual(rules(CHECKER.check_architecture(packages, root)), ["runtime-purity"])

    def test_tokio_default_features_are_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            root, packages, _ = build_fixture(directory)
            packages[0]["dependencies"] = [dependency("tokio", defaults=True)]
            self.assertEqual(rules(CHECKER.check_architecture(packages, root)), ["runtime-purity"])

    def test_tokio_alias_with_extra_features_is_rejected(self):
        # 别名（含 workspace 继承）经 Cargo 解析后 name 仍是 tokio，features 带 rt
        with tempfile.TemporaryDirectory() as directory:
            root, packages, _ = build_fixture(directory)
            packages[1]["dependencies"] = [dependency("agent-core-spec"),
                                           dependency("tokio", features=("sync", "rt"))]
            self.assertIn("runtime-purity", rules(CHECKER.check_architecture(packages, root)))

    def test_tokio_alias_pure_passes(self):
        with tempfile.TemporaryDirectory() as directory:
            root, packages, _ = build_fixture(directory)
            packages[1]["dependencies"] = [dependency("agent-core-spec"),
                                           dependency("tokio", features=("sync",))]
            self.assertNotIn("runtime-purity", rules(CHECKER.check_architecture(packages, root)))

    def test_protocol_must_resolve_to_locked_contracts_commit(self):
        with tempfile.TemporaryDirectory() as directory:
            root, packages, _ = build_fixture(directory)
            packages[0]["source"] = None
            self.assertEqual(rules(CHECKER.check_architecture(packages, root)), ["crate-ownership"])

    def test_duplicate_locked_protocol_packages_are_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            root, packages, _ = build_fixture(directory)
            packages.append(dict(packages[0]))
            self.assertEqual(rules(CHECKER.check_architecture(packages, root)), ["package-resolution"])


if __name__ == "__main__":
    unittest.main()
