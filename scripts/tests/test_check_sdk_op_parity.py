import tempfile
import unittest
from pathlib import Path

from scripts.check_sdk_op_parity import ts_ops


class OperationParityTests(unittest.TestCase):
    def parse(self, source):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "sdk.gen.ts"
            path.write_text(source)
            return ts_ops(path)

    def test_mixed_methods_and_literal_quotes(self):
        source = """
        export class Client {
          public list<ThrowOnError>() { return (this.client).get({ url: '/items' }); }
          async events() { return this.client.sse.post({ url: "/events" }); }
        }
        """
        self.assertEqual(self.parse(source), {("GET", "/items"), ("POST", "/events")})

    def test_partial_operation_fails_even_after_valid_operation(self):
        valid = "public list<ThrowOnError>() { return this.client.get({ url: '/items' }); }"
        for partial in ["public missing<ThrowOnError>() {}",
                        "this.client.get({ url: dynamic })",
                        "this.client.unknown({ url: '/missing' })"]:
            with self.subTest(partial=partial), self.assertRaises(ValueError):
                self.parse(valid + partial)
