"""Guards for the Rust SDK generator's supported OpenAPI surface.

Covers the parity decisions recorded in docs/sdk/rust-sdk-ts-parity-gap.md:

- GAP-4: the public operation set carries no object-valued query parameters,
  so the deepObject serializer stays a defensive one-level implementation.
- GAP-5: path parameters must be plain strings; the generator fails loudly.
- GAP-6: responses are only `application/json`, `text/event-stream` or empty,
  so no text/blob/stream parseAs branch is needed in the runtime.
"""
import json
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from generate_openapi_wire import METHODS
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
