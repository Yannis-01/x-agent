"""Generate Cargo features from a validated CodeAgent product definition.

Cargo feature 片段落实 bootstrap.md 第 5.2、5.3 节：产品定义在编译期决定
哪些实现进入制品，运行 Profile 只从已编译集合中选择激活范围。生成前复用
scripts/check_product_definition.py 的校验逻辑，定义无效时不输出片段。

退出码：
    0  片段已生成，或 --check 通过，或 --self-test 的全部预期成立
    1  产品定义无效、现有片段与生成结果不一致，或 --self-test 的预期不成立
    2  参数错误、文件无法读取、TOML/JSON 无法解析或插件清单结构非法
"""

import argparse
import json
import re
import sys
import tomllib
from pathlib import Path

import check_product_definition as checker

DEFAULT_CATALOG = checker.DEFAULT_CATALOG
DEFAULT_DEFINITION = checker.DEFAULT_DEFINITION
INVALID_FIXTURE = checker.INVALID_FIXTURE
BARE_KEY = re.compile(r"^[A-Za-z0-9_-]+$")


class DefinitionValidationError(Exception):
    """产品定义未通过 check_product_definition 的校验，退出码为 1。"""

    def __init__(self, definition_path, problems):
        super().__init__(f"{checker.display_path(definition_path)}: product definition is invalid")
        self.definition_path = definition_path
        self.problems = problems


def read_catalog_revision(catalog_path):
    """Read ssot.revision after load_catalog has validated the catalog file."""
    try:
        document = json.loads(catalog_path.read_text(encoding="utf-8-sig"))
    except (OSError, UnicodeDecodeError, json.JSONDecodeError) as error:
        raise checker.InputError(
            f"{checker.display_path(catalog_path)}: cannot read catalog revision: {error}"
        ) from error

    ssot = document.get("ssot") if isinstance(document, dict) else None
    revision = ssot.get("revision") if isinstance(ssot, dict) else None
    if not isinstance(revision, str) or not revision.strip():
        raise checker.InputError(
            f"{checker.display_path(catalog_path)}: ssot.revision must be a non-empty string"
        )
    return revision


def crate_dependency_name(package):
    """Return the Cargo dependency key for an implementation package name."""
    return package.replace("-", "_")


def feature_name(plugin_id):
    return f"plugin_{plugin_id}"


def collect_features(document):
    """Collect enabled plugins in plugin ID order from a validated definition."""
    features = []
    for plugin in document["plugins"]:
        features.append(
            {
                "plugin_id": plugin["plugin_id"],
                "implementation": plugin["implementation"],
                "replaces": plugin.get("replaces"),
            }
        )
    features.sort(key=lambda feature: feature["plugin_id"])
    return features


def build_features(definition_path, catalog_path=DEFAULT_CATALOG):
    """Validate the definition and return the feature model as a plain dictionary."""
    catalog = checker.load_catalog(catalog_path)
    document = checker.load_toml(definition_path)

    problems = checker.validate_definition(document, catalog)
    if problems:
        raise DefinitionValidationError(definition_path, problems)

    product = document["product"]
    return {
        "product_id": product["id"],
        "release_zone": product["release_zone"],
        "generated_from": checker.display_path(definition_path),
        "catalog_revision": read_catalog_revision(catalog_path),
        "plugins": collect_features(document),
    }


def toml_string(value):
    return json.dumps(value)


def toml_key(key):
    if BARE_KEY.fullmatch(key):
        return key
    return json.dumps(key)


def render_features(features):
    """Render with a fixed key order and a trailing newline for stable diffs."""
    plugins = features["plugins"]
    lines = [
        "# 本文件由 scripts/generate_product_features.py 生成，请勿手工编辑。",
        f"# 生成来源：{features['generated_from']}",
        f"# 产品 ID：{features['product_id']}",
        f"# 发布区：{features['release_zone']}",
        f"# Core 插件清单 ssot.revision：{features['catalog_revision']}",
        "",
        "[features]",
        "default = [",
    ]
    for plugin in plugins:
        lines.append(f"    {toml_string(feature_name(plugin['plugin_id']))},")
    lines.append("]")
    lines.append("")
    for plugin in plugins:
        if plugin["replaces"] is not None:
            lines.append(f"# 构建时需移除被替换的默认实现依赖：{plugin['replaces']}。")
        dependency = crate_dependency_name(plugin["implementation"])
        lines.append(
            f"{toml_key(feature_name(plugin['plugin_id']))} = [{toml_string('dep:' + dependency)}]"
        )
    return "\n".join(lines) + "\n"


def write_features(path, rendered):
    try:
        path.write_text(rendered, encoding="utf-8", newline="\n")
    except OSError as error:
        raise checker.InputError(
            f"{checker.display_path(path)}: cannot write file: {error.strerror or error}"
        ) from error


def write_stdout(rendered):
    """Write UTF-8 without newline translation so redirection matches --output."""
    try:
        sys.stdout.reconfigure(encoding="utf-8", newline="\n")
    except AttributeError:
        pass
    sys.stdout.write(rendered)


def existing_features_match(path, rendered):
    try:
        return path.read_text(encoding="utf-8") == rendered
    except FileNotFoundError:
        return False
    except UnicodeDecodeError as error:
        raise checker.InputError(f"{checker.display_path(path)}: file is not valid UTF-8") from error
    except OSError as error:
        raise checker.InputError(
            f"{checker.display_path(path)}: cannot read file: {error.strerror or error}"
        ) from error


def run_self_test(catalog_path):
    failed = False

    def expect(condition, message):
        nonlocal failed
        if not condition:
            failed = True
            print(f"self-test: {message}", file=sys.stderr)

    try:
        features = build_features(DEFAULT_DEFINITION, catalog_path)
    except checker.InputError as error:
        print(f"self-test: {error}", file=sys.stderr)
        return 2
    except DefinitionValidationError as error:
        print(f"self-test: {checker.display_path(DEFAULT_DEFINITION)} should pass but reported:", file=sys.stderr)
        for problem in error.problems:
            print(f"  {checker.display_path(DEFAULT_DEFINITION)}: {problem}", file=sys.stderr)
        return 1

    rendered = render_features(features)
    expect(rendered.endswith("\n"), "rendered features should end with a newline")
    expect("请勿手工编辑" in rendered, "header should mark the snippet as generated")
    expect(features["catalog_revision"] in rendered, "header should include the catalog revision")

    parsed = tomllib.loads(rendered)
    table = parsed.get("features")
    expect(isinstance(table, dict), "snippet should contain a [features] table")
    table = table if isinstance(table, dict) else {}

    names = [feature_name(plugin["plugin_id"]) for plugin in features["plugins"]]
    default = table.get("default")
    expect(isinstance(default, list), "features.default should be an array")
    expect(default == names, "features.default should list every enabled feature in plugin ID order")
    expect(len(table) == len(names) + 1, "feature count should equal the enabled plugin count plus default")

    for plugin in features["plugins"]:
        name = feature_name(plugin["plugin_id"])
        expected = ["dep:" + crate_dependency_name(plugin["implementation"])]
        expect(table.get(name) == expected, f"{name} should enable only its implementation dependency")

    expect(render_features(features) == rendered, "rendering should be stable")

    replacement = {
        "product_id": "codeagent",
        "release_zone": "blue",
        "generated_from": "test/product.toml",
        "catalog_revision": "test-revision",
        "plugins": [
            {
                "plugin_id": "storage",
                "implementation": "acme-storage",
                "replaces": "codeagent-plugin-storage",
            }
        ],
    }
    replacement_rendered = render_features(replacement)
    expect(
        "# 构建时需移除被替换的默认实现依赖：codeagent-plugin-storage。" in replacement_rendered,
        "replaces should add a build-time removal comment",
    )
    replacement_table = tomllib.loads(replacement_rendered)["features"]
    expect(
        replacement_table.get("plugin_storage") == ["dep:acme_storage"],
        "replaces should keep the implementation dependency as the feature value",
    )

    if not failed:
        print(f"self-test: {checker.display_path(DEFAULT_DEFINITION)} generated valid Cargo features")

    try:
        build_features(INVALID_FIXTURE, catalog_path)
    except DefinitionValidationError as error:
        reason = next((problem for problem in error.problems if "duplicate plugin ID" in problem), None)
        if reason is None:
            failed = True
            print(
                f"self-test: {checker.display_path(INVALID_FIXTURE)} failed for an unexpected reason:",
                file=sys.stderr,
            )
            for problem in error.problems:
                print(f"  {checker.display_path(INVALID_FIXTURE)}: {problem}", file=sys.stderr)
        else:
            print(f"self-test: {checker.display_path(INVALID_FIXTURE)} failed as expected: {reason}")
    except checker.InputError as error:
        failed = True
        print(f"self-test: invalid fixture could not be loaded: {error}", file=sys.stderr)
    else:
        failed = True
        print(f"self-test: {checker.display_path(INVALID_FIXTURE)} should fail but passed", file=sys.stderr)

    if failed:
        return 1
    print("Self-test passed.")
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description="Generate Cargo features from a CodeAgent product definition.")
    parser.add_argument("definition", nargs="?", type=Path, help="product definition TOML path")
    parser.add_argument(
        "--catalog",
        type=Path,
        default=DEFAULT_CATALOG,
        help="core plugin catalog JSON (default: contracts/core-plugins.json)",
    )
    parser.add_argument("--output", type=Path, help="write the feature snippet to this path instead of stdout")
    parser.add_argument("--check", type=Path, help="compare the generated snippet with this file")
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="generate the bundled blue example and reject the invalid duplicate-plugin fixture",
    )
    args = parser.parse_args(argv)

    if args.self_test:
        if args.definition is not None or args.output is not None or args.check is not None:
            parser.error("--self-test does not accept a definition path, --output or --check")
        return run_self_test(args.catalog)

    if args.definition is None:
        parser.error("a definition path is required unless --self-test is used")
    if args.output is not None and args.check is not None:
        parser.error("--output and --check cannot be used together")

    try:
        features = build_features(args.definition, args.catalog)
    except DefinitionValidationError as error:
        for problem in error.problems:
            print(f"{checker.display_path(args.definition)}: {problem}", file=sys.stderr)
        return 1
    except checker.InputError as error:
        print(f"error: {error}", file=sys.stderr)
        return 2

    rendered = render_features(features)
    if args.check is not None:
        try:
            matches = existing_features_match(args.check, rendered)
        except checker.InputError as error:
            print(f"error: {error}", file=sys.stderr)
            return 2
        if not matches:
            print(
                f"Cargo feature snippet is stale: {checker.display_path(args.check)} "
                "differs from the generated snippet.",
                file=sys.stderr,
            )
            print("Regenerate it from the repository root:", file=sys.stderr)
            print(
                f"  python -B scripts/generate_product_features.py "
                f"{checker.display_path(args.definition)} --output {checker.display_path(args.check)}",
                file=sys.stderr,
            )
            return 1
        print(f"{checker.display_path(args.check)}: Cargo feature snippet is up to date.")
        return 0

    if args.output is not None:
        try:
            write_features(args.output, rendered)
        except checker.InputError as error:
            print(f"error: {error}", file=sys.stderr)
            return 2
        print(f"{checker.display_path(args.output)}: Cargo feature snippet generated.")
        return 0

    write_stdout(rendered)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
