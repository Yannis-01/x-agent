"""Check the OpenAPI parameter and response shapes supported by the Rust SDK generator."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import export_openapi
import ensure_rust_sdk
import generate_rust_sdk as sdk
import package_rust_sdks
from openapi_sdk_types import METHODS, doc_lines
from generate_rust_sdk import ROOT, check_path_parameter

SCALAR_QUERY_TYPES = {"string", "boolean", "integer", "number"}
RESPONSE_KINDS = {"json", "empty", "sse"}
RESPONSE_CONTENT_TYPES = {"application/json", "text/event-stream"}


def load_public_documents():
    documents = {}
    for name in ("openapi-v1.json", "openapi-v2.json"):
        path = ROOT / "contracts/openapi" / name
        if not path.exists():
            continue
        documents[name] = json.loads(path.read_text(encoding="utf-8"))
    return documents


class PathParameterTests(unittest.TestCase):
    def test_string_path_parameters_are_accepted(self):
        check_path_parameter("op", "id", {"type": "string"})

    def test_non_string_path_parameters_fail_loudly(self):
        for schema in (
            {"type": "integer"},
            {"type": "array", "items": {"type": "string"}},
            {"type": "string", "enum": ["a"]},
            {"$ref": "#/components/schemas/Id"},
        ):
            with self.subTest(schema=schema):
                with self.assertRaisesRegex(ValueError, "unsupported path parameter"):
                    check_path_parameter("op", "id", schema)


class SnapshotGenerationTests(unittest.TestCase):
    def test_alias_cycles_fail_before_publishing_but_recursive_objects_are_valid(self):
        def generate(schemas):
            doc = {"openapi": "3.1.0", "paths": {}, "components": {"schemas": schemas}}
            return dict(sdk.Generator([doc]).files())

        ref = {"$ref": "#/components/schemas/Item"}
        with self.assertRaisesRegex(ValueError, "alias cycle.*Item"):
            generate({"Item": ref})
        with self.assertRaisesRegex(ValueError, "alias cycle"):
            generate({"Item": {"$ref": "#/components/schemas/Other"}, "Other": ref})
        files = generate({"Item": {"type": "object", "properties": {"next": ref}}})
        self.assertIn("Box<", "\n".join(files.values()))

    def test_cached_sdk_checks_qualified_aliases_and_repairs_only_once(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name in ("mod.rs", "v1.rs", "v2.rs", "internal_types.rs"):
                (root / name).touch()
            types = root / "types.rs"
            bad = ("pub mod responses {\n    pub mod example {\n"
                   "        pub type Item =\n            Box<crate::generated::types::responses::example::Item>;\n"
                   "    }\n}\n")
            good = bad.replace("::example::", "::other::")
            types.write_text(good, encoding="utf-8")
            with patch.object(ensure_rust_sdk, "rebuild") as rebuild:
                ensure_rust_sdk.ensure(root)
                rebuild.assert_not_called()
                types.write_text(bad, encoding="utf-8")
                with self.assertRaisesRegex(RuntimeError, "invalid"):
                    ensure_rust_sdk.ensure(root)
                rebuild.assert_called_once()
                rebuild.reset_mock()
                rebuild.side_effect = lambda output: (output / "types.rs").write_text(good, encoding="utf-8")
                ensure_rust_sdk.ensure(root)
                ensure_rust_sdk.ensure(root)
                rebuild.assert_called_once_with(root)

    def test_missing_sdk_propagates_export_failure_without_using_stale_sources(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(subprocess, "run") as run:
            run.side_effect = subprocess.CalledProcessError(1, ["export"])
            with self.assertRaises(subprocess.CalledProcessError):
                ensure_rust_sdk.ensure(Path(tmp))
            run.assert_called_once()

    def test_repair_bootstraps_without_desktop_features_and_uses_only_fresh_snapshots(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(subprocess, "run") as run, \
                patch.object(ensure_rust_sdk, "cargo_artifacts", return_value={"export-openapi": "exporter"}):
            ensure_rust_sdk.rebuild(Path(tmp))
            build, v1, v2, internal, generate = [call.args[0] for call in run.call_args_list]
            self.assertEqual(build[:2], ["cargo", "build"])
            self.assertIn("--no-default-features", build)
            self.assertEqual(build[build.index("--features") + 1], "openapi-export")
            self.assertEqual([v1, v2, internal], [["exporter", v] for v in ("v1", "v2", "internal-types")])
            self.assertEqual([generate[3].name, generate[4].name], ["v1.json", "v2.json"])
            self.assertEqual(generate[generate.index("--internal") + 1].name, "internal-types.json")
            self.assertNotIn("--from-source", generate)

    def test_internal_alias_does_not_confuse_a_public_type_with_itself(self):
        source = ("pub mod responses {\n    pub mod example {\n"
                  "        pub type Item = Box<crate::generated::types::responses::example::Item>;\n"
                  "    }\n}\n")
        self.assertFalse(ensure_rust_sdk.has_self_alias(source, sdk.INTERNAL_TYPES))
        internal = source.replace(sdk.PUBLIC_TYPES, sdk.INTERNAL_TYPES)
        self.assertTrue(ensure_rust_sdk.has_self_alias(internal, sdk.INTERNAL_TYPES))

    def test_pr_exports_share_the_same_dev_profile_without_changing_other_builds(self):
        for event, expected in (("merge_request", "0"), ("push", "1"), ("manual", "1"), ("", "1")):
            with self.subTest(event=event), patch.dict(
                os.environ, CI_EVENT=event, CARGO_PROFILE_DEV_DEBUG="1"
            ), patch.object(export_openapi.subprocess, "check_output", return_value=b"{}") as cargo:
                for name in ("v1", "v2", "internal-types"):
                    self.assertEqual(export_openapi.export_document(name), b"{}")
                    self.assertEqual(cargo.call_args.args[0][-1], name)
                    self.assertIn("--locked", cargo.call_args.args[0])
                    self.assertEqual(cargo.call_args.kwargs["env"]["CARGO_PROFILE_DEV_DEBUG"], expected)
                self.assertEqual(os.environ["CARGO_PROFILE_DEV_DEBUG"], "1")

    def test_missing_and_empty_tags_generate_types_in_common(self):
        paths = {}
        for name, metadata in (("missing", {}), ("empty", {"tags": []})):
            paths[f"/{name}"] = {"get": {
                **metadata, "operationId": f"probe.{name}",
                "x-codeagent-response-kind": "json",
                "responses": {"200": {"description": "OK", "content": {
                    "application/json": {"schema": {"type": "string"}}}}},
            }}
        document = {"openapi": "3.1.0", "paths": paths, "components": {"schemas": {}}}
        with tempfile.TemporaryDirectory() as temp:
            snapshot = Path(temp) / "openapi.json"
            snapshot.write_text(json.dumps(document))
            out = Path(temp) / "gen"
            with patch.object(sys, "argv", ["generate_rust_sdk.py", str(snapshot), str(snapshot),
                                            "--output", str(out)]):
                sdk.main()
            client = (out / "v2.rs").read_text()
            for name in ("Missing", "Empty"):
                self.assertIn(f"responses::common::Probe{name}Response200", client)

    def test_cli_placeholders_are_literal_in_rustdoc(self):
        description = "Use <directory> or [dir]. See [dir](./dir) and `cmd [dir] <name>`."
        self.assertEqual(doc_lines(description), [
            '#[doc = "Use `<directory>` or `[dir]`. See [dir](./dir) and `cmd [dir] <name>`."]'
        ])

    def test_no_arguments_generate_public_sdk_from_default_snapshots_without_cargo(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            snapshots = root / "contracts/openapi"
            snapshots.mkdir(parents=True)
            for version in ("v1", "v2"):
                (snapshots / f"openapi-{version}.json").write_text(json.dumps({
                    "openapi": "3.1.0", "paths": {}, "components": {"schemas": {}},
                }))
            out = root / "gen"
            with patch.object(sdk, "ROOT", root), patch.object(sdk, "OUTPUT", out), patch.object(
                sys, "argv", ["generate_rust_sdk.py"]
            ), patch.object(sdk, "export_document", side_effect=AssertionError("unexpected Cargo invocation")):
                sdk.main()
            self.assertEqual({p.name for p in out.iterdir()}, {"mod.rs", "types.rs", "v1.rs", "v2.rs"})

    def test_snapshots_preserve_public_paths_and_replace_the_internal_module(self):
        operation = {
            "operationId": "workspaces.lookup", "tags": ["workspaces"],
            "parameters": [{"in": "path", "name": "id", "required": True,
                            "schema": {"type": "string"}}],
            "responses": {"200": {"description": "OK", "content": {
                "application/json": {"schema": {"type": "string"}}}}},
            "x-codeagent-response-kind": "json",
        }
        document = {"openapi": "3.1.0", "components": {"schemas": {}},
                    "paths": {"/workspaces/{id}": {"get": operation}}}
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            public = root / "public.json"
            internal = root / "internal.json"
            public.write_text(json.dumps(document))
            operation.update({"operationId": "workspaces.inspect", "x-codeagent-visibility": "internal"})
            internal.write_text(json.dumps(document))
            args = ["generate_rust_sdk.py", str(public), str(public)]
            out = root / "gen"
            with patch.object(sdk, "OUTPUT", out), patch.object(
                sdk, "export_document", side_effect=AssertionError("unexpected Cargo invocation")
            ):
                with patch.object(sys, "argv", args + ["--internal", str(internal)]):
                    sdk.main()
                self.assertIn("pub mod workspaces {", (out / "types.rs").read_text())
                self.assertIn("pub mod workspace {", (out / "internal_types.rs").read_text())
                self.assertNotIn("workspaces.inspect", (out / "v2.rs").read_text())
                full = root / "full"
                full_args = args + ["--edition", "full", "--internal", str(internal), "--output", str(full)]
                with patch.object(sys, "argv", full_args):
                    with self.assertRaisesRegex(ValueError, "Duplicate SDK route"):
                        sdk.main()
                    document["paths"]["/inspect/{id}"] = document["paths"].pop("/workspaces/{id}")
                    internal.write_text(json.dumps(document))
                    sdk.main()
                self.assertIn("pub async fn workspaces_inspect(", (full / "v2.rs").read_text())
                self.assertIn('"/api/v2/inspect/{id}"', (full / "v2.rs").read_text())
                for name in ("v1.rs", "types.rs"):
                    self.assertEqual((out / name).read_bytes(), (full / name).read_bytes())
                self.assertNotIn("workspaces_inspect", (out / "v2.rs").read_text())
                with patch.object(sys, "argv", args):
                    sdk.main()
                self.assertNotIn("pub mod internal;", (out / "types.rs").read_text())
                self.assertFalse((out / "internal_types.rs").exists())


class PackageArchiveTests(unittest.TestCase):
    def test_packages_share_workspace_build_cache_and_use_one_temporary_target(self):
        editions = ("codeagent-sdk", "codeagent-sdk-full")
        for fail in (False, True):
            with self.subTest(fail=fail), tempfile.TemporaryDirectory() as directory:
                root = Path(directory).resolve()
                source = root / "sdk"
                (source / "src").mkdir(parents=True)
                (source / "tests").mkdir()
                (source / "README.md").touch()
                (source / "Cargo.toml").write_text('[package]\nname = "codeagent-sdk"\nversion = "0.1.0"\n')
                (root / "Cargo.lock").touch()
                out = root / "dist"
                out.mkdir()
                previous = out / "codeagent-sdk-0.1.0.crate"
                previous.write_text("previous")
                cache = root / "existing-target"
                cache.mkdir()
                (cache / "keep").touch()
                workspace_target = root / "existing-artifacts"
                targets = []

                def metadata(command, *, cwd, env=None):
                    self.assertEqual(command[:2], ["cargo", "metadata"])
                    if cwd == root:
                        self.assertIn("--locked", command)
                        self.assertIsNone(env)
                        return json.dumps({
                            "target_directory": str(workspace_target),
                            "build_directory": str(cache),
                        }).encode()
                    self.assertEqual(Path(env["CARGO_BUILD_BUILD_DIR"]), cache)
                    return b'{"packages":[{"version":"0.1.0"}]}'

                def run(command, **options):
                    if command[0] == sys.executable:
                        self.assertNotIn("env", options)
                        return
                    self.assertEqual(command[:2], ["cargo", "package"])
                    env = options["env"]
                    target = Path(env["CARGO_TARGET_DIR"])
                    self.assertEqual(Path(env["CARGO_BUILD_BUILD_DIR"]), cache)
                    self.assertEqual(target.parent.parent, out)
                    targets.append(target)
                    package_dir = target / "package"
                    package_dir.mkdir(parents=True, exist_ok=True)
                    name = options["cwd"].name
                    (package_dir / f"{name}-0.1.0.crate").write_text(name)
                    if fail and name == editions[1]:
                        raise subprocess.CalledProcessError(23, command)

                with patch.object(package_rust_sdks, "ROOT", root), patch.object(
                    package_rust_sdks, "SDK", source
                ), patch.object(package_rust_sdks, "run_task", side_effect=run), patch.object(
                    package_rust_sdks.subprocess, "check_output", side_effect=metadata
                ), patch.dict(os.environ, {"CARGO_TARGET_DIR": str(workspace_target), "CARGO_BUILD_BUILD_DIR": str(cache)}):
                    if fail:
                        with self.assertRaises(subprocess.CalledProcessError):
                            package_rust_sdks.package(out)
                        expected = {previous.name: "previous"}
                    else:
                        archives = package_rust_sdks.package(out)
                        self.assertEqual([archive.parent for archive in archives], [out, out])
                        expected = {f"{name}-0.1.0.crate": name for name in editions}

                self.assertEqual(len(targets), 2)
                self.assertEqual(targets[0], targets[1])
                self.assertFalse(targets[0].exists())
                self.assertEqual({archive.name: archive.read_text() for archive in out.iterdir()}, expected)
                self.assertEqual(list(cache.iterdir()), [cache / "keep"])
                self.assertFalse(workspace_target.exists())

    def test_archive_uses_current_paths_and_propagates_failure(self):
        with tempfile.TemporaryDirectory() as temp:
            out = Path(temp)
            (out / "codeagent-sdk-0.0.1.crate").touch()
            archives = [out / f"{name}-0.1.0.crate" for name in ("codeagent-sdk", "codeagent-sdk-full")]
            for archive in archives:
                archive.touch()
            outputs = out / "github-output"
            with patch.object(sys, "argv", ["package", "--out-dir", temp, "--save-dist", "--github-output", str(outputs)]), patch.object(
                package_rust_sdks, "package", return_value=archives
            ), patch.object(package_rust_sdks.subprocess, "run") as save:
                save.return_value.returncode = 53
                self.assertEqual(package_rust_sdks.main(), 53)
                save.assert_called_once_with(["saveDist", *archives], check=False)
            self.assertEqual(outputs.read_text().splitlines(), [
                f"public={archives[0].resolve()}", f"full={archives[1].resolve()}"])


class PublicSurfaceTests(unittest.TestCase):
    def setUp(self):
        self.documents = load_public_documents()
        if not self.documents:
            self.skipTest(
                "contracts/openapi/*.json not generated; run scripts/export_openapi.py"
            )

    def test_path_parameters_are_plain_strings(self):
        for name, document in self.documents.items():
            for path, item in document["paths"].items():
                for verb, op in item.items():
                    if verb not in METHODS:
                        continue
                    parameters = list(item.get("parameters", [])) + list(
                        op.get("parameters", [])
                    )
                    for parameter in parameters:
                        if parameter.get("in") != "path":
                            continue
                        with self.subTest(document=name, operation=op["operationId"]):
                            check_path_parameter(
                                op["operationId"],
                                parameter["name"],
                                parameter.get("schema", {}),
                            )

    def test_query_parameters_stay_scalar_or_arrays_of_scalars(self):
        for name, document in self.documents.items():
            for path, item in document["paths"].items():
                for verb, op in item.items():
                    if verb not in METHODS:
                        continue
                    for parameter in item.get("parameters", []) + op.get("parameters", []):
                        if parameter.get("in") != "query":
                            continue
                        schema = parameter.get("schema", {})
                        with self.subTest(document=name, operation=op["operationId"]):
                            self.assert_query_is_scalar(schema)

    def assert_query_is_scalar(self, schema):
        if "anyOf" in schema:
            for branch in schema["anyOf"]:
                self.assert_query_is_scalar(branch)
            return
        if schema.get("type") == "array":
            self.assert_query_is_scalar(schema.get("items", {}))
            return
        self.assertIn(schema.get("type"), SCALAR_QUERY_TYPES, schema)

    def test_responses_are_json_sse_or_empty(self):
        for name, document in self.documents.items():
            for path, item in document["paths"].items():
                for verb, op in item.items():
                    if verb not in METHODS:
                        continue
                    operation = op["operationId"]
                    self.assertIn(op.get("x-codeagent-response-kind"), RESPONSE_KINDS, operation)
                    for status, response in op.get("responses", {}).items():
                        for content_type in response.get("content") or {}:
                            self.assertIn(
                                content_type,
                                RESPONSE_CONTENT_TYPES,
                                f"{operation} {status}",
                            )


if __name__ == "__main__":
    unittest.main()
