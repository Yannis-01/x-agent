"""检查 Cargo、Node.js 和 Python 的测试文件是否位于各自的发现目录。"""

import re
import tomllib
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
RUST_TEST = re.compile(r"^[ \t]*#\[(?:[A-Za-z_][A-Za-z0-9_]*::)*test\s*(?:\(|\])", re.MULTILINE)
PYTHON_TEST = re.compile(r"test_[a-z0-9_]+\.py")
RUST_SUITE = re.compile(r"[a-z][a-z0-9_]*\.rs")
SUPPORT_DIRECTORIES = {"fixtures", "support"}
RUST_TEST_SUBDIRECTORIES = SUPPORT_DIRECTORIES | {"unit"}
RUST_MOD = re.compile(
    r"((?:^[ \t]*#\[[^\n]*\][ \t]*\n)*)^[ \t]*(?:pub(?:\([^)]*\))?[ \t]+)?mod[ \t]+(?:r#)?(\w+)[ \t]*;",
    re.MULTILINE,
)
RUST_PATH_ATTRIBUTE = re.compile(r'#\[path\s*=\s*"([^"]+)"\]')


def declared_rust_modules(roots):
    """按 rustc 的模块文件查找规则，返回从这些 crate 根可达的全部源文件。"""
    declared = set()
    pending = [(root, True) for root in roots]
    while pending:
        path, owns_directory = pending.pop()
        path = path.resolve()
        if path in declared or not path.is_file():
            continue
        declared.add(path)
        # crate 根、mod.rs 和经 #[path] 加载的文件在自己所在目录找子模块，其余文件在同名子目录找。
        children = path.parent if owns_directory else path.parent / path.stem
        for attributes, name in RUST_MOD.findall(path.read_text(encoding="utf-8-sig")):
            explicit = RUST_PATH_ATTRIBUTE.search(attributes)
            if explicit:
                pending.append((path.parent / explicit.group(1), True))
            else:
                pending.append((children / f"{name}.rs", False))
                pending.append((children / name / "mod.rs", True))
    return declared


def check_layout(root):
    problems = []

    def problem(path, description):
        problems.append(f"{path.relative_to(root).as_posix()}: {description}")

    with (root / "Cargo.toml").open("rb") as manifest:
        members = tomllib.load(manifest)["workspace"]["members"]

    for member_pattern in members:
        for member in root.glob(member_pattern):
            source = member / "src"
            for path in source.rglob("*.rs"):
                relative = path.relative_to(source)
                if ("tests" in relative.parts[:-1] or path.name == "tests.rs"
                        or path.stem.endswith(("_test", "_tests"))
                        or RUST_TEST.search(path.read_text(encoding="utf-8-sig"))):
                    problem(path, "Rust tests and their helper modules belong under the crate's tests/ directory")

            integration = member / "tests"
            declared = declared_rust_modules(integration.glob("*.rs"))
            for path in integration.rglob("*.rs"):
                parts = path.relative_to(integration).parts
                if len(parts) == 1 and not RUST_SUITE.fullmatch(path.name):
                    problem(path, "Cargo integration suites use tests/<snake_case>.rs")
                elif len(parts) > 1 and parts[0] not in RUST_TEST_SUBDIRECTORIES:
                    if not (integration / f"{parts[0]}.rs").is_file():
                        problem(path, "nested integration tests need a matching top-level suite")
                    elif path.resolve() not in declared:
                        problem(path, "nested integration tests must be declared as a module of a suite, or Cargo never compiles them")

            for path in source.rglob("*.rs.txt"):
                problem(path, "standalone Rust fixture programs belong in tests/fixtures/")
            for path in integration.rglob("*.rs.txt"):
                if path.relative_to(integration).parts[0] != "fixtures":
                    problem(path, "standalone Rust fixture programs belong in tests/fixtures/")
            for path in (member / "test_support").rglob("*.rs"):
                problem(path, "shared Rust test helpers belong in tests/support/")

    for package in ("scripts", "contracts/proto", "contracts/schemas"):
        directory = root / package
        for path in directory.rglob("*.py"):
            parts = path.relative_to(directory).parts
            if parts[0] == "tests":
                if (len(parts) > 2 and parts[1] in SUPPORT_DIRECTORIES
                        and not path.name.startswith("test_")):
                    continue
                if len(parts) != 2 or not (PYTHON_TEST.fullmatch(path.name) or path.name == "__init__.py"):
                    problem(path, "unittest entries use tests/test_<snake_case>.py")
            elif path.name.startswith("test_"):
                problem(path, "unittest test entries belong in tests/")

    return sorted(problems)


if __name__ == "__main__":
    violations = check_layout(ROOT)
    for violation in violations:
        print(violation)
    if violations:
        raise SystemExit(1)
    print("Test file layout is valid.")
