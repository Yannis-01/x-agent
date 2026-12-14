"""校验 CodeAgent 产品定义，并可对内置示例与反例执行自检。

产品定义是编译期装配输入，格式见 contracts/product-definitions/README.md。
脚本检查必填字段、Schema hash、发布区、来源锁定、插件 ID、重复实现与核心必需插件。

退出码：
    0  定义有效，或 --self-test 的全部预期成立
    1  定义无效，或 --self-test 的预期不成立
    2  参数错误、文件无法读取、TOML/JSON 无法解析或插件清单结构非法
"""

import argparse
import json
import sys
import tomllib
from pathlib import Path

import product_schema_hash


ROOT = Path(__file__).resolve().parents[1]
DEFAULT_CATALOG = ROOT / "contracts" / "core-plugins.json"
DEFAULT_DEFINITION = ROOT / "contracts" / "product-definitions" / "codeagent.blue.toml"
INVALID_FIXTURE = ROOT / "contracts" / "product-definitions" / "fixtures" / "invalid-duplicate-plugin.toml"
INVALID_SCHEMA_HASH_FIXTURE = (
    ROOT / "contracts" / "product-definitions" / "fixtures" / "invalid-schema-hash.toml"
)

RELEASE_ZONES = ("blue", "green")
REQUIRED_PLUGIN_IDS = ("http_server", "storage", "configuration_and_feature_flags")
SOURCE_FIELDS = ("agent_core", "agent_contracts", "agent_cordis", "enterprise_plugins")
MISSING = object()


class InputError(Exception):
    """输入无法读取或解析，退出码为 2。"""


class PluginCatalog(dict):
    """Plugin entries keyed by ID plus the catalog's SSOT metadata."""

    def __init__(self, entries, ssot_sha256, schema_hash):
        super().__init__(entries)
        self.ssot_sha256 = ssot_sha256
        self.schema_hash = schema_hash


def display_path(path):
    try:
        return path.resolve().relative_to(ROOT).as_posix()
    except ValueError:
        return path.as_posix()


def load_toml(path):
    try:
        with path.open("rb") as stream:
            return tomllib.load(stream)
    except FileNotFoundError as error:
        raise InputError(f"{display_path(path)}: file not found") from error
    except OSError as error:
        raise InputError(f"{display_path(path)}: cannot read file: {error.strerror or error}") from error
    except UnicodeDecodeError as error:
        raise InputError(f"{display_path(path)}: file is not valid UTF-8") from error
    except tomllib.TOMLDecodeError as error:
        raise InputError(
            f"{display_path(path)}: TOML parse error at line {error.lineno}, column {error.colno}: {error.msg}"
        ) from error


def load_catalog(path):
    try:
        with path.open("r", encoding="utf-8-sig") as stream:
            document = json.load(stream)
    except FileNotFoundError as error:
        raise InputError(f"{display_path(path)}: file not found") from error
    except OSError as error:
        raise InputError(f"{display_path(path)}: cannot read file: {error.strerror or error}") from error
    except UnicodeDecodeError as error:
        raise InputError(f"{display_path(path)}: file is not valid UTF-8") from error
    except json.JSONDecodeError as error:
        raise InputError(
            f"{display_path(path)}: JSON parse error at line {error.lineno}, column {error.colno}: {error.msg}"
        ) from error

    if not isinstance(document, dict) or not isinstance(document.get("plugins"), list):
        raise InputError(f"{display_path(path)}: expected a JSON object with a 'plugins' array")

    ssot = document.get("ssot")
    if not isinstance(ssot, dict):
        raise InputError(f"{display_path(path)}: expected a 'ssot' object")
    ssot_sha256 = ssot.get("sha256")
    if not isinstance(ssot_sha256, str) or not ssot_sha256.strip():
        raise InputError(f"{display_path(path)}: ssot.sha256 must be a non-empty string")

    catalog = {}
    for index, entry in enumerate(document["plugins"]):
        if not isinstance(entry, dict):
            raise InputError(f"{display_path(path)}: plugins[{index}] must be an object")
        plugin_id = entry.get("plugin_id")
        if not isinstance(plugin_id, str) or not plugin_id:
            raise InputError(f"{display_path(path)}: plugins[{index}].plugin_id must be a non-empty string")
        if plugin_id in catalog:
            raise InputError(f"{display_path(path)}: duplicate plugin_id '{plugin_id}' in the catalog")
        catalog[plugin_id] = entry

    missing = [plugin_id for plugin_id in REQUIRED_PLUGIN_IDS if plugin_id not in catalog]
    if missing:
        raise InputError(f"{display_path(path)}: catalog is missing required plugin(s): {', '.join(missing)}")

    try:
        schema_hash = product_schema_hash.compute_schema_hash(catalog_sha256=ssot_sha256)
    except product_schema_hash.SchemaHashError as error:
        raise InputError(str(error)) from error
    return PluginCatalog(catalog, ssot_sha256, schema_hash)


def catalog_schema_hash(catalog):
    """Return the Schema hash tied to a catalog loaded by load_catalog."""
    value = getattr(catalog, "schema_hash", None)
    if value is not None:
        return value
    try:
        return product_schema_hash.compute_schema_hash(
            catalog_sha256=getattr(catalog, "ssot_sha256", None)
        )
    except product_schema_hash.SchemaHashError as error:
        raise InputError(str(error)) from error


def require_string(table, key, path, problems):
    value = table.get(key, MISSING)
    if value is MISSING:
        problems.append(f"{path}: required field is missing")
        return None
    if not isinstance(value, str) or not value.strip():
        problems.append(f"{path}: expected a non-empty string")
        return None
    return value


def validate_definition(document, catalog):
    problems = []
    if not isinstance(document, dict):
        return ["<root>: expected a TOML table"]

    product = document.get("product", MISSING)
    if product is MISSING:
        problems.append("product: required table is missing")
    elif not isinstance(product, dict):
        problems.append("product: expected a table")
    else:
        require_string(product, "id", "product.id", problems)
        release_zone = require_string(product, "release_zone", "product.release_zone", problems)
        if release_zone is not None and release_zone not in RELEASE_ZONES:
            problems.append(f"product.release_zone: expected 'blue' or 'green', got '{release_zone}'")
        require_string(product, "default_profile", "product.default_profile", problems)

        schema_hash = product.get("schema_hash", MISSING)
        if schema_hash is MISSING:
            problems.append("product.schema_hash: required field is missing")
        elif not isinstance(schema_hash, str) or not schema_hash.strip():
            problems.append("product.schema_hash: expected a non-empty string")
        else:
            expected = catalog_schema_hash(catalog)
            if schema_hash != expected:
                problems.append(
                    "product.schema_hash: does not match the repository Schema hash; "
                    f"expected '{expected}', got '{schema_hash}'"
                )

        artifacts = product.get("artifacts", MISSING)
        if artifacts is MISSING:
            problems.append("product.artifacts: required field is missing")
        elif not isinstance(artifacts, list) or not artifacts:
            problems.append("product.artifacts: expected a non-empty array of artifact names")
        else:
            seen_artifacts = set()
            for index, artifact in enumerate(artifacts):
                path = f"product.artifacts[{index}]"
                if not isinstance(artifact, str) or not artifact.strip():
                    problems.append(f"{path}: expected a non-empty artifact name")
                elif artifact in seen_artifacts:
                    problems.append(f"{path}: duplicate artifact name '{artifact}'")
                else:
                    seen_artifacts.add(artifact)

        require_string(product, "release_channel", "product.release_channel", problems)

    sources = document.get("sources", MISSING)
    if sources is MISSING:
        problems.append("sources: required table is missing")
    elif not isinstance(sources, dict):
        problems.append("sources: expected a table")
    else:
        for field in SOURCE_FIELDS:
            require_string(sources, field, f"sources.{field}", problems)

    plugins = document.get("plugins", MISSING)
    enabled = set()
    if plugins is MISSING:
        problems.append("plugins: required array is missing")
        plugins = []
    elif not isinstance(plugins, list) or not plugins:
        problems.append("plugins: expected a non-empty array of plugin tables")
        plugins = []
    else:
        first_seen = {}
        for index, plugin in enumerate(plugins):
            path = f"plugins[{index}]"
            if not isinstance(plugin, dict):
                problems.append(f"{path}: expected a plugin table")
                continue

            plugin_id = require_string(plugin, "plugin_id", f"{path}.plugin_id", problems)
            implementation = require_string(plugin, "implementation", f"{path}.implementation", problems)
            replaces = plugin.get("replaces", MISSING)
            if replaces is not MISSING:
                replaces = require_string(plugin, "replaces", f"{path}.replaces", problems)
            else:
                replaces = None

            if plugin_id is None:
                continue
            entry = catalog.get(plugin_id)
            if entry is None:
                problems.append(f"{path}.plugin_id: unknown plugin ID '{plugin_id}'")
                continue
            if plugin_id in first_seen:
                problems.append(
                    f"{path}.plugin_id: duplicate plugin ID '{plugin_id}' "
                    f"(first defined at plugins[{first_seen[plugin_id]}].plugin_id)"
                )
                continue
            first_seen[plugin_id] = index

            if entry.get("delivery") == "reserved":
                problems.append(f"{path}.plugin_id: plugin '{plugin_id}' is reserved and cannot be enabled")
                continue
            enabled.add(plugin_id)

            if replaces is not None and implementation is not None and replaces == implementation:
                problems.append(f"{path}.replaces: must name a different default implementation")
            if replaces is not None:
                default_package = entry.get("package")
                if isinstance(default_package, str) and default_package and replaces != default_package:
                    problems.append(
                        f"{path}.replaces: expected default implementation '{default_package}' "
                        f"for plugin '{plugin_id}', got '{replaces}'"
                    )

    for plugin_id in REQUIRED_PLUGIN_IDS:
        if plugin_id not in enabled:
            problems.append(f"plugins: missing required plugin '{plugin_id}'")

    return problems


def run_self_test(catalog_path):
    try:
        catalog = load_catalog(catalog_path)
    except InputError as error:
        print(f"self-test: {error}", file=sys.stderr)
        return 2

    failed = False
    try:
        example_problems = validate_definition(load_toml(DEFAULT_DEFINITION), catalog)
    except InputError as error:
        print(f"self-test: example definition could not be loaded or validated: {error}", file=sys.stderr)
        return 2

    if example_problems:
        failed = True
        print(f"self-test: {display_path(DEFAULT_DEFINITION)} should pass but reported:", file=sys.stderr)
        for problem in example_problems:
            print(f"  {display_path(DEFAULT_DEFINITION)}: {problem}", file=sys.stderr)
    else:
        print(f"self-test: {display_path(DEFAULT_DEFINITION)} passed as expected")

    try:
        fixture_problems = validate_definition(load_toml(INVALID_FIXTURE), catalog)
    except InputError as error:
        print(f"self-test: invalid fixture could not be loaded: {error}", file=sys.stderr)
        return 1

    if not fixture_problems:
        failed = True
        print(f"self-test: {display_path(INVALID_FIXTURE)} should fail but passed", file=sys.stderr)
    elif not any("duplicate plugin ID" in problem for problem in fixture_problems):
        failed = True
        print(f"self-test: {display_path(INVALID_FIXTURE)} failed for an unexpected reason:", file=sys.stderr)
        for problem in fixture_problems:
            print(f"  {display_path(INVALID_FIXTURE)}: {problem}", file=sys.stderr)
    else:
        reason = next(problem for problem in fixture_problems if "duplicate plugin ID" in problem)
        print(f"self-test: {display_path(INVALID_FIXTURE)} failed as expected: {reason}")

    try:
        schema_problems = validate_definition(load_toml(INVALID_SCHEMA_HASH_FIXTURE), catalog)
    except InputError as error:
        print(f"self-test: invalid schema hash fixture could not be loaded: {error}", file=sys.stderr)
        return 1

    if not schema_problems:
        failed = True
        print(f"self-test: {display_path(INVALID_SCHEMA_HASH_FIXTURE)} should fail but passed", file=sys.stderr)
    elif not all("product.schema_hash" in problem for problem in schema_problems):
        failed = True
        print(
            f"self-test: {display_path(INVALID_SCHEMA_HASH_FIXTURE)} failed for an unexpected reason:",
            file=sys.stderr,
        )
        for problem in schema_problems:
            print(f"  {display_path(INVALID_SCHEMA_HASH_FIXTURE)}: {problem}", file=sys.stderr)
    else:
        reason = schema_problems[0]
        expected = catalog_schema_hash(catalog)
        if expected not in reason:
            failed = True
            print(
                f"self-test: schema hash mismatch should report the expected value '{expected}', got: {reason}",
                file=sys.stderr,
            )
        else:
            print(f"self-test: {display_path(INVALID_SCHEMA_HASH_FIXTURE)} failed as expected: {reason}")

    if failed:
        return 1
    print("Self-test passed.")
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description="Validate a CodeAgent product definition.")
    parser.add_argument("definition", nargs="?", type=Path, help="product definition TOML path")
    parser.add_argument(
        "--catalog",
        type=Path,
        default=DEFAULT_CATALOG,
        help="core plugin catalog JSON (default: contracts/core-plugins.json)",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="validate the bundled example and the invalid fixtures",
    )
    args = parser.parse_args(argv)

    if args.self_test:
        if args.definition is not None:
            parser.error("--self-test does not accept a definition path")
        return run_self_test(args.catalog)
    if args.definition is None:
        parser.error("a definition path is required unless --self-test is used")

    try:
        catalog = load_catalog(args.catalog)
        document = load_toml(args.definition)
    except InputError as error:
        print(f"error: {error}", file=sys.stderr)
        return 2

    try:
        problems = validate_definition(document, catalog)
    except InputError as error:
        print(f"error: {error}", file=sys.stderr)
        return 2
    if problems:
        for problem in problems:
            print(f"{display_path(args.definition)}: {problem}", file=sys.stderr)
        return 1

    print(f"{display_path(args.definition)}: product definition is valid.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
