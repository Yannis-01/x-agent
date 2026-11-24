import sys
import tempfile
import unittest
import zipfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from release_assets import (  # noqa: E402
    SIGN_DOMAIN, ReleaseError, package, public_roots, sign_archive, signature_request, verify_archive,
)

# RFC 8032 已公开的向量，不用于发行。夹具只写临时目录。
SEED = bytes.fromhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
PUBLIC = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"


def fixture_keys(root):
    private = root / "fixture-key.der"
    public = root / "fixture-pub.der"
    private.write_bytes(bytes.fromhex("302e020100300506032b657004220420") + SEED)
    public.write_bytes(bytes.fromhex("302a300506032b6570032100") + bytes.fromhex(PUBLIC))
    return private, public


class ReleaseAssets(unittest.TestCase):
    def assets(self):
        from hashlib import sha256

        descriptor = b"synthetic descriptor bytes"
        roots = b'[{"key_id":"fixture-only","public_key_hex":"' + PUBLIC.encode() + b'"}]'
        return {
            "bin/codeagent-server.exe": b"server-fixture",
            "bin/codeagent-client.exe": b"client-fixture",
            "bin/codeagent-tui.exe": b"tui-fixture",
            "config/default.yaml": b"{}\n",
            "config/plugin-trust-roots.json": public_roots(roots),
            "migrations/001_base.sql": b"CREATE TABLE fixture (id INTEGER);",
            "proto/codeagent/v1/descriptor.pb": descriptor,
            "proto/codeagent/v1/descriptor.sha256": f"{sha256(descriptor).hexdigest()}  descriptor.pb\n".encode(),
            "proto/codeagent/v1/worker/worker.proto": b'syntax = "proto3";',
            "schemas/codeagent/v1/common/EventEnvelope.schema.json": b"{}",
            "docs/operations-and-delivery.md": b"fixture",
            "Cargo.lock": b"fixture",
        }

    def metadata(self):
        return {"target": "x86_64-pc-windows-msvc", "version": "0.1.0", "revision": "c" * 40,
                "source_dirty": False, "rustc": "rustc 1.100.0"}

    def test_deterministic_bundle_requires_an_independent_public_key_and_valid_signature(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            left, right = root / "a.zip", root / "b.zip"
            assets = self.assets()
            package(left, assets, self.metadata())
            package(right, dict(reversed(list(assets.items()))), self.metadata())
            self.assertEqual(left.read_bytes(), right.read_bytes())
            private, public = fixture_keys(root)
            signature = root / "a.zip.sig"
            sign_archive(left, private, public, signature)
            manifest = verify_archive(left, signature, public)
            self.assertEqual(manifest["target"], "x86_64-pc-windows-msvc")
            other_public = root / "other-fixture-public.der"
            other_public.write_bytes(bytes.fromhex("302a300506032b65700321003d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c"))
            with self.assertRaises(ReleaseError):
                verify_archive(left, signature, other_public)
            with zipfile.ZipFile(right, "a") as archive:
                archive.writestr("unexpected.txt", "tampered")
            with self.assertRaises(ReleaseError):
                verify_archive(right, signature, public)
            with self.assertRaises(ReleaseError):
                package(left, assets, self.metadata())

    def test_packaging_rejects_unapproved_paths_and_wrong_descriptor_digest(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary, "unsigned.zip")
            for extra in ["../private.pem", "config/internal.key", "BIN/codeagent-client.exe"]:
                assets = self.assets()
                assets[extra] = b"should not enter an artifact"
                with self.assertRaises(ReleaseError):
                    package(path, assets, self.metadata())
                self.assertFalse(path.exists())
            assets = self.assets()
            assets["proto/codeagent/v1/descriptor.pb"] = b"descriptor differs from the pin"
            with self.assertRaises(ReleaseError):
                package(path, assets, self.metadata())

    def test_signing_request_is_bound_to_exact_archive_and_validation_keeps_a_private_snapshot(self):
        from hashlib import sha256

        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            archive = root / "codeagent.zip"
            package(archive, self.assets(), self.metadata())
            message = root / "request.bin"
            signature_request(archive, message)
            self.assertEqual(message.read_bytes(), SIGN_DOMAIN + sha256(archive.read_bytes()).digest())
            with self.assertRaises(ReleaseError):
                signature_request(archive, message)
            private, public = fixture_keys(root)
            signature = root / "release.sig"
            sign_archive(archive, private, public, signature)

            def smoke(snapshot, manifest):
                archive.write_bytes(b"changed during validation")
                self.assertEqual(manifest["target"], self.metadata()["target"])
                with zipfile.ZipFile(snapshot) as bundle:
                    self.assertEqual(bundle.read("bin/codeagent-server.exe"), b"server-fixture")

            verify_archive(archive, signature, public, smoke)
            with self.assertRaises(ReleaseError):
                verify_archive(archive, signature, public)


if __name__ == "__main__":
    unittest.main()
