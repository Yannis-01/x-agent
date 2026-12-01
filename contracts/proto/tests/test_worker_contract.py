"""检查 Worker v1 字段编号、RPC 形状与可选的 protoc 编译结果。"""

import hashlib
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[3]
PROTO_ROOT = ROOT / "contracts/proto"
V1 = PROTO_ROOT / "codeagent" / "v1"
BASELINE = ROOT / "docs" / "detailed-design-contracts-protocols.md"
WORKER = V1 / "worker" / "worker.proto"
PROTOC = os.environ.get("PROTOC") or shutil.which("protoc")
FIELDS = re.compile(
    r"^\s*(?:(optional|repeated)\s+)?([.\w]+|map<\w+,\s*\w+>)"
    r"\s+(\w+)\s*=\s*(\d+)\s*;",
    re.MULTILINE,
)
METHODS = re.compile(
    r"\brpc\s+(\w+)\((stream\s+)?(\w+)\)\s+"
    r"returns\s+\((stream\s+)?(\w+)\)\s*;",
)


def without_comments(source):
    return re.sub(r"//[^\n]*", "", source)


def message_fields(source):
    messages = {}
    for name, body in re.findall(r"\bmessage\s+(\w+)\s*\{([^{}]*)\}", source):
        fields = {}
        for qualifier, kind, field, number in FIELDS.findall(body):
            if field in fields or int(number) in {value[2] for value in fields.values()}:
                raise ValueError(f"重复的字段名称或编号: {name}.{field} = {number}")
            fields[field] = (qualifier, re.sub(r"\s+", "", kind), int(number))
        messages[name] = fields
    return messages


class WorkerContractTests(unittest.TestCase):
    def test_release_descriptor_digest_matches_binary(self):
        binary = V1 / "descriptor.pb"
        checksum = (V1 / "descriptor.sha256").read_text(encoding="ascii")
        expected = hashlib.sha256(binary.read_bytes()).hexdigest()
        self.assertEqual(f"{expected}  {binary.name}\n", checksum)

    def test_worker_v1_keeps_the_documented_wire_fields(self):
        design = BASELINE.read_text(encoding="utf-8")
        snippet = next(block for block in re.findall(r"```proto\s*([\s\S]*?)```", design)
                       if "package codeagent.v1.worker;" in block)
        baseline_messages = message_fields(snippet)
        self.assertGreaterEqual(len(baseline_messages), 12)
        actual_messages = message_fields(without_comments(WORKER.read_text(encoding="utf-8")))
        for message, expected_fields in baseline_messages.items():
            with self.subTest(message=message):
                actual_fields = actual_messages[message]
                for field, expected in expected_fields.items():
                    self.assertEqual(expected, actual_fields[field], field)
                latest_number = max(value[2] for value in expected_fields.values())
                for field in actual_fields.keys() - expected_fields.keys():
                    qualifier, _, number = actual_fields[field]
                    self.assertEqual("optional", qualifier, field)
                    self.assertGreater(number, latest_number, field)

    def test_worker_rpc_shapes(self):
        source = without_comments(WORKER.read_text(encoding="utf-8"))
        self.assertIn("service Worker", source)
        actual = METHODS.findall(source)
        self.assertCountEqual([
            ("Handshake", "", "HandshakeRequest", "", "HandshakeResponse"),
            ("Capabilities", "", "CapabilitiesRequest", "", "CapabilitiesResponse"),
            ("Invoke", "", "InvokeRequest", "", "InvokeResponse"),
            ("InvokeStream", "", "InvokeRequest", "stream ", "InvokeChunk"),
            ("InvokeStatefulText", "", "StatefulTextRequest", "", "StatefulTextResponse"),
            ("Cancel", "", "CancelRequest", "", "CancelResponse"),
            ("Health", "", "HealthRequest", "", "HealthReport"),
            ("MigrateState", "", "StateMigrationRequest", "", "StateMigrationResponse"),
            ("RestoreState", "", "StateRestoreRequest", "", "StateRestoreResponse"),
            ("Shutdown", "", "ShutdownRequest", "", "ShutdownResponse"),
        ], actual)
        messages = message_fields(source)
        for _, _, request, _, response in actual:
            self.assertIn(request, messages)
            self.assertIn(response, messages)

    def test_state_migration_fields_preserve_digest_only_protocol_numbers(self):
        messages = message_fields(without_comments(WORKER.read_text(encoding="utf-8")))
        request = messages["StateMigrationRequest"]
        response = messages["StateMigrationResponse"]
        for name, kind, number in [
            ("input_state", "bytes", 7),
            ("candidate_schema_digest", "string", 8),
            ("candidate_package_digest", "string", 9),
            ("source_schema_digest", "string", 10),
            ("source_package_digest", "string", 11),
        ]:
            self.assertEqual(("optional", kind, number), request.get(name), name)
        for name, kind, number in [
            ("output_state", "bytes", 5),
            ("candidate_package_digest", "string", 6),
            ("candidate_schema_digest", "string", 7),
        ]:
            self.assertEqual(("optional", kind, number), response.get(name), name)
        self.assertEqual(("", "string", 4), request["state_digest"])
        self.assertEqual(("", "string", 2), response["state_digest"])

    def test_state_restore_distinguishes_missing_and_initial_revision(self):
        messages = message_fields(without_comments(WORKER.read_text(encoding="utf-8")))
        self.assertEqual(("optional", "uint64", 6), messages["StateRestoreRequest"]["activation_revision"])
        self.assertEqual(("optional", "uint64", 7), messages["StateRestoreResponse"]["activation_revision"])

    def test_namespaces_match_their_protocol_directory(self):
        for domain in ("common", "plugin", "worker", "client"):
            sources = list((V1 / domain).glob("*.proto"))
            self.assertTrue(sources, domain)
            for path in sources:
                source = without_comments(path.read_text(encoding="utf-8"))
                self.assertRegex(source, r'^\s*syntax\s*=\s*"proto3";')
                packages = re.findall(r"\bpackage\s+([.\w]+)\s*;", source)
                self.assertEqual([f"codeagent.v1.{domain}"], packages)

    @unittest.skipUnless(PROTOC, "未发现 protoc，跳过编译与二进制互操作测试")
    def test_protoc_builds_repeatable_descriptors_and_encodes_bytes_losslessly(self):
        sources = [file.relative_to(PROTO_ROOT).as_posix() for file in sorted(V1.glob("*/*.proto"))]
        self.assertTrue(sources)
        with tempfile.TemporaryDirectory() as temp:
            first, second = (Path(temp) / name for name in ("first.pb", "second.pb"))
            for output in (first, second):
                subprocess.run([
                    PROTOC, "-I.", "--include_imports", f"--descriptor_set_out={output.as_posix()}", *sources,
                ], cwd=PROTO_ROOT, check=True, capture_output=True)
            self.assertGreater(first.stat().st_size, 0)
            self.assertEqual(first.read_bytes(), second.read_bytes())
        result = subprocess.run([
            PROTOC, "-I.", "--encode=codeagent.v1.worker.HandshakeRequest",
            "codeagent/v1/worker/worker.proto",
        ], cwd=PROTO_ROOT, input=b'launch_nonce: "\\000\\377"\n', check=True, capture_output=True)
        self.assertEqual(bytes([0x3A, 0x02, 0x00, 0xFF]), result.stdout)


if __name__ == "__main__":
    unittest.main()
