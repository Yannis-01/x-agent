import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from check_test_layout import check_layout  # noqa: E402


class TestLayoutTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.write("Cargo.toml", '[workspace]\nmembers = ["kernel/sample"]\n')

    def write(self, name, source=""):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(source, encoding="utf-8")

    def test_accepts_split_suites_helpers_and_conditional_declarations(self):
        self.write("kernel/sample/src/lib.rs", '#[cfg(test)]\n#[path = "../tests/unit/tests.rs"]\nmod tests;\n')
        self.write("kernel/sample/tests/unit/tests.rs", "mod lifecycle;\n")
        self.write("kernel/sample/tests/unit/lifecycle.rs", "#[tokio::test]\nasync fn works() {}\n")
        self.write("kernel/sample/tests/public_api.rs", '#[path = "public_api/cases.rs"]\nmod cases;\n')
        self.write("kernel/sample/tests/public_api/cases.rs", "#[test]\nfn works() {}\n")
        self.write("kernel/sample/tests/fixtures/program.rs")
        self.write("scripts/tests/test_delivery.py")
        self.write("scripts/tests/fixtures/pipeline.py")
        self.write("contracts/proto/tests/test_worker_contract.py")
        self.write("contracts/schemas/tests/test_registry.py")
        self.assertEqual([], check_layout(self.root))

    def test_rejects_unit_test_files_and_helpers_under_src(self):
        paths = [
            "kernel/sample/src/tests.rs",
            "kernel/sample/src/feature/tests.rs",
            "kernel/sample/src/feature/tests/helper.rs",
        ]
        for path in paths:
            self.write(path)
        self.assertEqual(
            sorted(paths),
            [issue.split(": ", 1)[0] for issue in check_layout(self.root)],
        )

    def test_reports_rust_tests_outside_their_unit_suite(self):
        self.write("kernel/sample/src/lib.rs", "#[cfg(test)]\nmod tests {\n#[test]\nfn a() {}\n}\n")
        self.write("kernel/sample/src/model_tests.rs", "#[test]\nfn b() {}\n")
        self.write("kernel/sample/tests/unregistered/cases.rs")
        problems = check_layout(self.root)
        self.assertTrue(any("src/lib.rs" in line for line in problems), problems)
        self.assertTrue(any("src/model_tests.rs" in line for line in problems), problems)
        self.assertTrue(any("tests/unregistered/cases.rs" in line for line in problems), problems)

    def test_reports_nested_suite_files_no_module_declares(self):
        self.write("kernel/sample/tests/integration.rs", '#[path = "integration/a.rs"]\nmod a;\nmod b;\n')
        self.write("kernel/sample/tests/integration/a.rs", '#[path = "a/inner.rs"]\n#[cfg(unix)]\nmod inner;\n')
        self.write("kernel/sample/tests/integration/a/inner.rs", "mod deeper;\n")
        self.write("kernel/sample/tests/integration/a/deeper.rs")
        self.write("kernel/sample/tests/integration/a/inner/deeper.rs")
        # crate 根里的 `mod b;` 找的是 tests/b.rs，不会找到 tests/integration/b.rs。
        self.write("kernel/sample/tests/integration/b.rs")
        self.write("kernel/sample/tests/integration/forgotten.rs")
        self.assertEqual(
            [
                "kernel/sample/tests/integration/a/inner/deeper.rs",
                "kernel/sample/tests/integration/b.rs",
                "kernel/sample/tests/integration/forgotten.rs",
            ],
            [issue.split(": ", 1)[0] for issue in check_layout(self.root)],
        )

    def test_reports_rust_fixtures_and_shared_helpers_outside_tests(self):
        self.write("kernel/sample/src/test_worker.rs.txt")
        self.write("kernel/sample/tests/public_api.rs")
        self.write("kernel/sample/tests/public_api/model_worker.rs.txt")
        self.write("kernel/sample/test_support/wasi_component.rs")
        self.assertEqual(3, len(check_layout(self.root)))

    def test_reports_standalone_tests_hidden_in_support_directories(self):
        paths = [
            "scripts/tests/fixtures/test_hidden.py",
        ]
        for path in paths:
            self.write(path)
        self.assertEqual(
            [issue.split(": ", 1)[0] for issue in check_layout(self.root)], paths
        )

    def test_reports_unregistered_python_suites(self):
        self.write("scripts/test_delivery.py")
        self.write("scripts/tests/delivery.py")
        self.write("contracts/proto/tests/test_bad-name.py")
        self.write("contracts/schemas/tests/test_bad-name.py")
        problems = check_layout(self.root)
        for path in (
            "scripts/test_delivery.py",
            "scripts/tests/delivery.py",
            "contracts/proto/tests/test_bad-name.py",
            "contracts/schemas/tests/test_bad-name.py",
        ):
            self.assertTrue(any(line.startswith(path) for line in problems), problems)


if __name__ == "__main__":
    unittest.main()
