"""Generate the CodeAgent product manifest from a validated product definition.

产品清单是构建流水线的编译期输出之一，落实 bootstrap.md 第 5.3、5.4 节：
读取产品定义、锁定来源并生成启用插件清单，同时输出 Schema hash 与最小物料
清单。生成前复用 scripts/check_product_definition.py 的校验逻辑，定义无效时
不输出清单。

退出码：
    0  清单已生成，或 --check 通过，或 --self-test 的全部预期成立
    1  产品定义无效、现有清单与生成结果不一致，或 --self-test 的预期不成立
    2  参数错误、文件无法读取、TOML/JSON 无法解析或插件清单结构非法
"""

import argparse
import contextlib
import io
import json
import sys
import tempfile
from pathlib import Path

import check_product_definition as checker

DEFAULT_CATALOG = checker.DEFAULT_CATALOG
DEFAULT_DEFINITION = checker.DEFAULT_DEFINITION
INVALID_FIXTURE = checker.INVALID_FIXTURE
SCHEMA_VERSION = 1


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


def build_manifest(definition_path, catalog_path=DEFAULT_CATALOG):
    """Validate the definition and return the manifest as a plain dictionary."""
    catalog = checker.load_catalog(catalog_path)
    document = checker.load_toml(definition_path)

    problems = checker.validate_definition(document, catalog)
    if problems:
        raise DefinitionValidationError(definition_path, problems)

    product = document["product"]
    plugins = []
    for plugin in document["plugins"]:
        entry = {
            "plugin_id": plugin["plugin_id"],
            "implementation": plugin["implementation"],
            "replaces": plugin.get("replaces"),
        }
        catalog_entry = catalog[plugin["plugin_id"]]
        if "batch" in catalog_entry:
            batch = catalog_entry["batch"]
            if not isinstance(batch, str) or not batch.strip():
                raise checker.InputError(
                    f"{checker.display_path(catalog_path)}: "
                    f"plugin '{plugin['plugin_id']}': batch must be a non-empty string"
                )
            entry["batch"] = batch
        plugins.append(entry)

    return {
        "schema_version": SCHEMA_VERSION,
        "schema_hash": checker.catalog_schema_hash(catalog),
        "product": {
            "id": product["id"],
            "release_zone": product["release_zone"],
            "default_profile": product["default_profile"],
            "artifacts": list(product["artifacts"]),
            "release_channel": product["release_channel"],
        },
        "sources": dict(document["sources"]),
        "plugins": plugins,
        "bill_of_materials": {
            "plugins": [
                {
                    "plugin_id": plugin["plugin_id"],
                    "implementation": plugin["implementation"],
                }
                for plugin in document["plugins"]
            ],
            "sources": {field: document["sources"][field] for field in checker.SOURCE_FIELDS},
        },
        "generated_from": checker.display_path(definition_path),
        "catalog_revision": read_catalog_revision(catalog_path),
    }


def render_manifest(manifest):
    """Render with a fixed key order and a trailing newline for stable diffs."""
    return json.dumps(manifest, indent=2) + "\n"


def write_manifest(path, rendered):
    try:
        path.write_text(rendered, encoding="utf-8", newline="\n")
    except OSError as error:
        raise checker.InputError(
            f"{checker.display_path(path)}: cannot write file: {error.strerror or error}"
        ) from error


def existing_manifest_matches(path, rendered):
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
        manifest = build_manifest(DEFAULT_DEFINITION, catalog_path)
    except checker.InputError as error:
        print(f"self-test: {error}", file=sys.stderr)
        return 2
    except DefinitionValidationError as error:
        print(f"self-test: {checker.display_path(DEFAULT_DEFINITION)} should pass but reported:", file=sys.stderr)
        for problem in error.problems:
            print(f"  {checker.display_path(DEFAULT_DEFINITION)}: {problem}", file=sys.stderr)
        return 1

    expect(
        list(manifest)
        == [
            "schema_version",
            "schema_hash",
            "product",
            "sources",
            "plugins",
            "bill_of_materials",
            "generated_from",
            "catalog_revision",
        ],
        "manifest top-level keys are incomplete",
    )
    expect(manifest.get("schema_version") == SCHEMA_VERSION, "schema_version should be 1")
    expect(
        manifest.get("schema_hash") == checker.catalog_schema_hash(
            checker.load_catalog(catalog_path)
        ),
        "schema_hash should match the repository Schema hash",
    )
    expect(
        manifest.get("product")
        == {
            "id": "codeagent",
            "release_zone": "blue",
            "default_profile": "mvp",
            "artifacts": ["codeagent-core", "codeagent-tui", "codeagent-desktop"],
            "release_channel": "internal",
        },
        "product fields do not match the blue example",
    )
    expect(
        set(manifest.get("sources", {})) == set(checker.SOURCE_FIELDS)
        and all(isinstance(value, str) and value for value in manifest.get("sources", {}).values()),
        "sources should contain the four locked source fields",
    )
    expect(len(manifest.get("plugins", [])) == 29, "blue example should enable 29 plugins")
    expect(
        [plugin.get("plugin_id") for plugin in manifest.get("plugins", [])][:1] == ["core_primitives"],
        "plugin order should follow the product definition",
    )
    expect(
        all(
            set(plugin) == {"plugin_id", "implementation", "replaces"}
            for plugin in manifest.get("plugins", [])
        ),
        "catalog entries without batch should omit the batch field",
    )
    expect(
        all(plugin.get("replaces") is None for plugin in manifest.get("plugins", [])),
        "blue example should not declare replacements",
    )
    expect(
        {plugin.get("plugin_id") for plugin in manifest.get("plugins", [])}
        >= set(checker.REQUIRED_PLUGIN_IDS),
        "manifest should contain every required plugin",
    )
    expect(
        manifest.get("generated_from") == "contracts/product-definitions/codeagent.blue.toml",
        "generated_from should be the definition path relative to the repository root",
    )
    expect(
        manifest.get("catalog_revision") == read_catalog_revision(catalog_path),
        "catalog_revision should come from ssot.revision",
    )
    bom = manifest.get("bill_of_materials")
    expect(isinstance(bom, dict), "bill_of_materials should be an object")
    if isinstance(bom, dict):
        expect(list(bom) == ["plugins", "sources"], "bill_of_materials keys should be fixed")
        expect(
            bom.get("plugins")
            == [
                {
                    "plugin_id": plugin.get("plugin_id"),
                    "implementation": plugin.get("implementation"),
                }
                for plugin in manifest.get("plugins", [])
            ],
            "bill_of_materials.plugins should list every enabled plugin and implementation",
        )
        expect(
            all(
                list(item) == ["plugin_id", "implementation"]
                for item in bom.get("plugins", [])
            ),
            "bill_of_materials.plugins entries should have fixed keys",
        )
        expect(
            list(bom.get("sources", {})) == list(checker.SOURCE_FIELDS),
            "bill_of_materials.sources should follow the locked source order",
        )
        expect(
            bom.get("sources")
            == {field: manifest.get("sources", {}).get(field) for field in checker.SOURCE_FIELDS},
            "bill_of_materials.sources should repeat the locked source versions",
        )

    rendered = render_manifest(manifest)
    expect(rendered.endswith("\n"), "rendered manifest should end with a newline")
    expect(render_manifest(json.loads(rendered)) == rendered, "rendering should be stable")

    with tempfile.TemporaryDirectory(prefix="ca-product-manifest-") as temp_dir:
        manifest_path = Path(temp_dir) / "codeagent.blue.manifest.json"
        manifest_path.write_text(rendered, encoding="utf-8", newline="\n")
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            check_code = main([str(DEFAULT_DEFINITION), "--check", str(manifest_path)])
        expect(check_code == 0, "--check should accept an up-to-date manifest")
        tampered = dict(manifest)
        tampered["schema_hash"] = "0" * 64
        tampered_path = Path(temp_dir) / "codeagent.blue.tampered.json"
        tampered_path.write_text(render_manifest(tampered), encoding="utf-8", newline="\n")
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            check_code = main([str(DEFAULT_DEFINITION), "--check", str(tampered_path)])
        expect(check_code == 1, "--check should reject a manifest with a stale schema_hash")

    if not failed:
        print(f"self-test: {checker.display_path(DEFAULT_DEFINITION)} generated a valid manifest")

    try:
        build_manifest(INVALID_FIXTURE, catalog_path)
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

    try:
        build_manifest(checker.INVALID_SCHEMA_HASH_FIXTURE, catalog_path)
    except DefinitionValidationError as error:
        reason = next(
            (problem for problem in error.problems if "product.schema_hash" in problem),
            None,
        )
        if reason is None:
            failed = True
            print(
                f"self-test: {checker.display_path(checker.INVALID_SCHEMA_HASH_FIXTURE)} "
                "failed for an unexpected reason:",
                file=sys.stderr,
            )
            for problem in error.problems:
                print(
                    f"  {checker.display_path(checker.INVALID_SCHEMA_HASH_FIXTURE)}: {problem}",
                    file=sys.stderr,
                )
        else:
            print(
                f"self-test: {checker.display_path(checker.INVALID_SCHEMA_HASH_FIXTURE)} "
                f"failed as expected: {reason}"
            )
    except checker.InputError as error:
        failed = True
        print(f"self-test: invalid schema hash fixture could not be loaded: {error}", file=sys.stderr)
    else:
        failed = True
        print(
            f"self-test: {checker.display_path(checker.INVALID_SCHEMA_HASH_FIXTURE)} "
            "should fail but passed",
            file=sys.stderr,
        )

    if failed:
        return 1
    print("Self-test passed.")
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description="Generate a CodeAgent product manifest.")
    parser.add_argument("definition", nargs="?", type=Path, help="product definition TOML path")
    parser.add_argument(
        "--catalog",
        type=Path,
        default=DEFAULT_CATALOG,
        help="core plugin catalog JSON (default: contracts/core-plugins.json)",
    )
    parser.add_argument("--output", type=Path, help="write the manifest to this path instead of stdout")
    parser.add_argument("--check", type=Path, help="compare the generated manifest with this file")
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="generate the bundled blue example and reject the invalid fixtures",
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
        manifest = build_manifest(args.definition, args.catalog)
    except DefinitionValidationError as error:
        for problem in error.problems:
            print(f"{checker.display_path(args.definition)}: {problem}", file=sys.stderr)
        return 1
    except checker.InputError as error:
        print(f"error: {error}", file=sys.stderr)
        return 2

    rendered = render_manifest(manifest)
    if args.check is not None:
        try:
            matches = existing_manifest_matches(args.check, rendered)
        except checker.InputError as error:
            print(f"error: {error}", file=sys.stderr)
            return 2
        if not matches:
            print(
                f"product manifest is stale: {checker.display_path(args.check)} "
                "differs from the generated manifest.",
                file=sys.stderr,
            )
            print("Regenerate it from the repository root:", file=sys.stderr)
            print(
                f"  python -B scripts/generate_product_manifest.py "
                f"{checker.display_path(args.definition)} --output {checker.display_path(args.check)}",
                file=sys.stderr,
            )
            return 1
        print(f"{checker.display_path(args.check)}: product manifest is up to date.")
        return 0

    if args.output is not None:
        try:
            write_manifest(args.output, rendered)
        except checker.InputError as error:
            print(f"error: {error}", file=sys.stderr)
            return 2
        print(f"{checker.display_path(args.output)}: product manifest generated.")
        return 0

    sys.stdout.write(rendered)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
