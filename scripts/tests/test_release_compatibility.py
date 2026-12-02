"""发行沿革、迁移前缀和跨版本运行协调测试。"""

import sqlite3
import sys
import tempfile
import unittest
from hashlib import sha256
from pathlib import Path
from unittest.mock import patch

from test_release_assets import PUBLIC, fixture_keys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from release_assets import ReleaseError, canonical, crypto, package, public_roots, sign_archive  # noqa: E402
from release_compatibility import (  # noqa: E402
    ReleaseInput, lineage_message, release_artifact, target_anchor, validate_lineage, verify,
)
from release_key_transition import KeyTransition, transition_message  # noqa: E402
from release_compatibility_protocol import compare_contracts  # noqa: E402
from release_compatibility_runtime import extract_executables, migration_plan, subscribes_to_branch, verify_database  # noqa: E402


TARGET = "x86_64-pc-windows-msvc"


def assets(label):
    descriptor = b"fixture descriptor"
    roots = canonical([{"key_id": "fixture", "public_key_hex": PUBLIC}])
    return {
        **{f"bin/codeagent-{name}.exe": f"{label}-{name}".encode()
           for name in ("server", "client", "tui")},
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


def signed_archive(root, label, version, revision, private, public, *, dirty=False, bundle=None,
                   expires_at="2099-12-31T23:59:59Z"):
    archive, signature = root / f"{label}.zip", root / f"{label}.sig"
    package(archive, bundle or assets(label), {
        "target": TARGET, "version": version, "revision": revision, "source_dirty": dirty,
        "rustc": "rustc 1.100.0",
    }, expires_at=expires_at)
    sign_archive(archive, private, public, signature)
    return ReleaseInput(archive, signature, public)


def signed_lineage(root, relation, private):
    statement, signature = root / "lineage.json", root / "lineage.sig"
    statement.write_bytes(canonical(relation))
    request = root / "lineage.bin"
    request.write_bytes(lineage_message(statement.read_bytes()))
    crypto("pkeyutl", "-sign", "-rawin", "-inkey", private, "-in", request, "-out", signature)
    return statement, signature


def signed_transition(root, identity, private):
    statement, signature = root / "trust-transition.json", root / "trust-transition.sig"
    statement.write_bytes(canonical(identity))
    signature.unlink(missing_ok=True)
    request = root / "transition.bin"
    request.write_bytes(transition_message(statement.read_bytes()))
    crypto("pkeyutl", "-sign", "-rawin", "-inkey", private, "-in", request, "-out", signature)
    return KeyTransition(statement, signature)


def signing_key_pair(root):
    private, public = root / "next-test-private.pem", root / "next-test-public.pem"
    crypto("genpkey", "-algorithm", "ED25519", "-out", private)
    crypto("pkey", "-in", private, "-pubout", "-out", public)
    return private, public


def proof_identity(release):
    return {
        "version": release.manifest["version"],
        "archive_sha256": release.digest,
        "signing_key_sha256": release.signing_key.sha256,
    }


class ReleaseCompatibility(unittest.TestCase):
    def test_signed_compatibility_inputs_can_add_the_product_cli(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            private, public = fixture_keys(root)
            predecessor = signed_archive(root, "previous", "1.0.0", "a" * 40, private, public)
            current = signed_archive(root, "current", "1.1.0", "b" * 40, private, public,
                                     bundle={**assets("current"), "bin/codeagent.exe": b"product cli"})
            relation = {
                "format_version": 1,
                "candidate_sha256": sha256(current.archive.read_bytes()).hexdigest(),
                "previous_sha256": sha256(predecessor.archive.read_bytes()).hexdigest(),
            }
            statement, signature = signed_lineage(root, relation, private)
            with release_artifact(current) as new, release_artifact(predecessor) as old:
                self.assertEqual(validate_lineage(statement, signature, new.signing_key.path, new, old), "adjacent")
                self.assertNotIn("codeagent", extract_executables(old.snapshot, old.manifest, root / "old"))
                files = extract_executables(new.snapshot, new.manifest, root / "new")
                self.assertEqual(files["codeagent"].read_bytes(), b"product cli")

    def test_candidate_delivery_budget_does_not_apply_to_offline_reads(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            private, public = fixture_keys(root)
            current = signed_archive(root, "candidate", "2.0.0", "a" * 40, private, public)
            size = current.archive.stat().st_size
            with patch("release_compatibility.MAX_ARCHIVE", size - 1):
                # 候选包按在线交付预算读取，超限在验签前拒绝。
                with self.assertRaisesRegex(ReleaseError, "exceeds its byte budget"):
                    with release_artifact(current, delivery=True):
                        pass
                # 前一版可能早于在线预算，离线核验仍按原有预算读取。
                with release_artifact(current) as release:
                    self.assertEqual(release.manifest["version"], "2.0.0")

    def test_candidate_expiring_during_runtime_checks_does_not_get_a_passed_report(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            private, public = fixture_keys(root)
            archive = signed_archive(root, "candidate", "1.0.0", "a" * 40, private, public)
            statement, signature = signed_lineage(root, {
                "format_version": 1,
                "candidate_sha256": sha256(archive.archive.read_bytes()).hexdigest(),
                "previous_sha256": None,
            }, private)
            report = root / "report.json"
            validity = [None, ReleaseError("candidate expired during runtime checks")]
            with (patch("release_compatibility.native_identity", return_value=("Windows", TARGET)),
                  patch("release_compatibility.check_protobuf", return_value={}),
                  patch("release_compatibility.exercise_runtime", return_value=["native"]),
                  patch("release_compatibility.require_release_validity", side_effect=validity)):
                with self.assertRaisesRegex(ReleaseError, "expired during runtime"):
                    verify(archive, None, statement, signature, report,
                           first_release_sha256=sha256(archive.archive.read_bytes()).hexdigest())
            self.assertFalse(report.exists())

    def test_publication_requires_a_signed_candidate_expiration(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            private, public = fixture_keys(root)
            archive = signed_archive(root, "legacy", "1.0.0", "a" * 40, private, public, expires_at=None)
            statement, signature = signed_lineage(root, {
                "format_version": 1, "candidate_sha256": sha256(archive.archive.read_bytes()).hexdigest(),
                "previous_sha256": None,
            }, private)
            report = root / "report.json"
            with self.assertRaisesRegex(ReleaseError, "missing a signed expiration"):
                verify(archive, None, statement, signature, report)
            self.assertFalse(report.exists())

    def test_valid_signature_and_lineage_cannot_skip_the_official_predecessor(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            private, public = fixture_keys(root)
            skipped = signed_archive(root, "skipped", "1.1.0", "a" * 40, private, public)
            official = signed_archive(root, "official", "1.2.0", "b" * 40, private, public, expires_at=None)
            current = signed_archive(root, "current", "1.3.0", "c" * 40, private, public)
            anchor = sha256(official.archive.read_bytes()).hexdigest()
            relation = {
                "format_version": 1,
                "candidate_sha256": sha256(current.archive.read_bytes()).hexdigest(),
                "previous_sha256": sha256(skipped.archive.read_bytes()).hexdigest(),
            }
            lineage, signature = signed_lineage(root, relation, private)
            report = root / "report.json"
            with (patch("release_compatibility.native_identity", return_value=("Windows", TARGET)),
                  patch("release_compatibility.check_protobuf", return_value={}) as protocol,
                  patch("release_compatibility.exercise_runtime", return_value=["native"]) as runtime):
                with self.assertRaisesRegex(ReleaseError, "official predecessor"):
                    verify(current, skipped, lineage, signature, report, expected_previous_sha256=anchor)
                with self.assertRaisesRegex(ReleaseError, "official predecessor"):
                    verify(current, skipped, lineage, signature, report)
                protocol.assert_not_called()
                runtime.assert_not_called()
                self.assertFalse(report.exists())
                signature.unlink()
                lineage, signature = signed_lineage(root, {**relation, "previous_sha256": anchor}, private)
                verify(current, official, lineage, signature, report, expected_previous_sha256=anchor)
                self.assertIn(f'"previous_anchor_sha256":"{anchor}"'.encode(), report.read_bytes())
                runtime.assert_called_once()

    def test_release_anchor_mapping_is_exact_and_rejects_duplicates(self):
        linux = "x86_64-unknown-linux-gnu"
        anchors = canonical({TARGET: "a" * 64, linux: "b" * 64}).decode()
        self.assertEqual(target_anchor(anchors, TARGET), "a" * 64)
        self.assertEqual(target_anchor(anchors, linux), "b" * 64)
        self.assertIsNone(target_anchor(anchors, "aarch64-apple-darwin"))
        self.assertIsNone(target_anchor("", TARGET))
        for invalid in [
            f'{{"{TARGET}":"{"a" * 64}","{TARGET}":"{"b" * 64}"}}',
            canonical({TARGET: None}).decode(),
            canonical({linux: "not-a-digest"}).decode(),
            canonical({"windows": "a" * 64}).decode(),
        ]:
            with self.subTest(invalid=invalid), self.assertRaises(ReleaseError):
                target_anchor(invalid, TARGET)

    def test_rotated_key_requires_the_predecessor_to_authorize_the_exact_transition(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            old_private, old_public = fixture_keys(root)
            new_private, new_public = signing_key_pair(root)
            previous = signed_archive(root, "previous", "1.2605.04.09", "a" * 40, old_private, old_public)
            current = signed_archive(root, "current", "1.2605.04.10", "b" * 40, new_private, new_public)
            with release_artifact(current) as new, release_artifact(previous) as old:
                relation = {"format_version": 1, "candidate_sha256": new.digest, "previous_sha256": old.digest}
                transition = {
                    "format_version": 1, "target": TARGET,
                    "previous": proof_identity(old), "candidate": proof_identity(new),
                }
            lineage, signature = signed_lineage(root, relation, new_private)
            report = root / "report.json"
            anchor = {"expected_previous_sha256": relation["previous_sha256"]}
            with (patch("release_compatibility.native_identity", return_value=("Windows", TARGET)),
                  patch("release_compatibility.check_protobuf", return_value={}),
                  patch("release_compatibility.exercise_runtime", return_value=["native"]) as runtime):
                with self.assertRaisesRegex(ReleaseError, "transition"):
                    verify(current, previous, lineage, signature, report, **anchor)
                self_signed = signed_transition(root, transition, new_private)
                with self.assertRaisesRegex(ReleaseError, "previous release key"):
                    verify(current, previous, lineage, signature, report, transition=self_signed, **anchor)
                for changed in [
                    {"previous": {**transition["previous"], "version": "1.2605.4.9"}},
                    {"candidate": {**transition["candidate"], "archive_sha256": "a" * 64}},
                    {"candidate": {**transition["candidate"], "signing_key_sha256": "a" * 64}},
                    {"previous": {**transition["previous"], "archive_sha256": "b" * 64}},
                    {"previous": {**transition["previous"], "signing_key_sha256": "c" * 64}},
                    {"target": "x86_64-unknown-linux-gnu"},
                ]:
                    confirmation = signed_transition(root, {**transition, **changed}, old_private)
                    with self.assertRaisesRegex(ReleaseError, "transition"):
                        verify(current, previous, lineage, signature, report, transition=confirmation, **anchor)
                runtime.assert_not_called()
                confirmation = signed_transition(root, transition, old_private)
                verify(current, previous, lineage, signature, report, transition=confirmation, **anchor)
                self.assertIn(b'"signing_root":"rotated"', report.read_bytes())
                runtime.assert_called_once()

    def test_calendar_lineage_compares_numbers_and_rejects_equal_aliases(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            private, public = fixture_keys(root)
            current = signed_archive(root, "current", "1.2605.04.10", "c" * 40, private, public)
            with release_artifact(current) as candidate:
                for label, version, revision in [
                    ("numeric-predecessor", "1.2605.04.9", "a" * 40),
                    ("semver-predecessor", "1.9.9", "b" * 40),
                    ("equal-alias", "1.2605.4.010", "d" * 40),
                ]:
                    previous = signed_archive(root, label, version, revision, private, public)
                    with release_artifact(previous) as old:
                        statement, signature = signed_lineage(root, {
                            "format_version": 1, "candidate_sha256": candidate.digest,
                            "previous_sha256": old.digest,
                        }, private)
                        if label == "equal-alias":
                            with self.assertRaisesRegex(ReleaseError, "older stable release"):
                                validate_lineage(statement, signature, public, candidate, old)
                        else:
                            self.assertEqual(validate_lineage(statement, signature, public, candidate, old), "adjacent")
                        signature.unlink()

    def test_calendar_prerelease_is_ineligible_for_stable_lineage(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            private, public = fixture_keys(root)
            for label in ("prod", "alpha"):
                candidate = signed_archive(root, label, f"{label}-1.2605.04.10", "a" * 40, private, public)
                with self.assertRaisesRegex(ReleaseError, "stable release"), release_artifact(candidate):
                    self.fail("the prerelease was accepted")

    def test_same_root_and_explicit_bootstrap_have_separate_proofs(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            private, public = fixture_keys(root)
            previous = signed_archive(root, "previous", "1.2.0", "a" * 40, private, public)
            current = signed_archive(root, "current", "1.3.0", "b" * 40, private, public)
            # DER 与另一份 PEM 表示同一个公钥，应按公钥身份判断同根。
            pem = root / "same-root.pem"
            crypto("pkey", "-pubin", "-inform", "DER", "-in", public, "-out", pem)
            current = ReleaseInput(current.archive, current.signature, pem)
            with release_artifact(current) as new, release_artifact(previous) as old:
                relation = {"format_version": 1, "candidate_sha256": new.digest, "previous_sha256": old.digest}
            with (patch("release_compatibility.native_identity", return_value=("Windows", TARGET)),
                  patch("release_compatibility.check_protobuf", return_value={}),
                  patch("release_compatibility.exercise_runtime", return_value=["native"]) as runtime):
                lineage, signature = signed_lineage(root, relation, private)
                report = root / "adjacent.json"
                verify(current, previous, lineage, signature, report,
                       expected_previous_sha256=relation["previous_sha256"])
                self.assertIn(b'"signing_root":"unchanged"', report.read_bytes())
                signature.unlink()
                lineage, signature = signed_lineage(root, {**relation, "previous_sha256": None}, private)
                with self.assertRaisesRegex(ReleaseError, "first release"):
                    verify(current, None, lineage, signature, root / "genesis.json")
                with self.assertRaisesRegex(ReleaseError, "first release"):
                    verify(current, None, lineage, signature, root / "genesis.json",
                           first_release_sha256="f" * 64)
                with self.assertRaisesRegex(ReleaseError, "predecessor archive"):
                    verify(current, None, lineage, signature, root / "genesis.json",
                           first_release_sha256=relation["candidate_sha256"],
                           expected_previous_sha256=relation["previous_sha256"])
                report = root / "genesis.json"
                verify(current, None, lineage, signature, report,
                       first_release_sha256=relation["candidate_sha256"])
                self.assertIn(b'"signing_root":"bootstrap"', report.read_bytes())
                self.assertEqual(runtime.call_count, 2)

    def test_first_release_requires_a_distinct_signed_proof_bound_to_the_candidate(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            private, public = fixture_keys(root)
            current = signed_archive(root, "current", "1.0.0", "a" * 40, private, public)
            with release_artifact(current) as release:
                relation = {"format_version": 1, "candidate_sha256": release.digest, "previous_sha256": None}
                statement, signature = signed_lineage(root, relation, private)
                self.assertEqual(validate_lineage(statement, signature, public, release, None), "first-release")
                statement.write_bytes(canonical({**relation, "candidate_sha256": "1" * 64}))
                with self.assertRaises(ReleaseError):
                    validate_lineage(statement, signature, public, release, None)

    def test_signed_predecessor_is_exact_and_distinct_from_the_candidate(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            private, public = fixture_keys(root)
            previous = signed_archive(root, "previous", "1.2.0", "a" * 40, private, public)
            current = signed_archive(root, "current", "1.3.0", "b" * 40, private, public)
            replay = signed_archive(root, "relabelled", "1.2.0", "c" * 40, private, public, bundle=assets("current"))
            with release_artifact(current) as new, release_artifact(previous) as old:
                relation = {"format_version": 1, "candidate_sha256": new.digest, "previous_sha256": old.digest}
                statement, signature = signed_lineage(root, relation, private)
                self.assertEqual(validate_lineage(statement, signature, public, new, old), "adjacent")
                with self.assertRaises(ReleaseError):
                    validate_lineage(statement, signature, public, new, None)
                with release_artifact(replay) as duplicate:
                    relation["previous_sha256"] = duplicate.digest
                    statement, signature = signed_lineage(root, relation, private)
                    with self.assertRaises(ReleaseError):
                        validate_lineage(statement, signature, public, new, duplicate)

    def test_source_dirty_artifact_is_not_eligible_for_release_compatibility(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            private, public = fixture_keys(root)
            candidate = signed_archive(root, "dirty", "1.0.0", "a" * 40, private, public, dirty=True)
            with self.assertRaises(ReleaseError):
                with release_artifact(candidate):
                    self.fail("dirty package was accepted")

    def test_migration_history_requires_an_identical_prefix(self):
        old = {"migrations/001_base.sql": "a", "migrations/003_events.sql": "b"}
        current = {**old, "migrations/004_more.sql": "c"}
        self.assertEqual(migration_plan(old, current), [4])
        self.assertEqual(migration_plan(old, old), [])
        for invalid in [
            {"migrations/001_base.sql": "d", "migrations/003_events.sql": "b"},
            {**old, "migrations/002_middle.sql": "d"},
            {"migrations/001_base.sql": "a", "migrations/003_removed.sql": "b"},
            {"migrations/001_base.sql": "a"},
        ]:
            with self.subTest(invalid=invalid), self.assertRaises(ReleaseError):
                migration_plan(old, invalid)

    def test_runtime_database_checks_migration_versions_and_sha384(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            (root / "db").mkdir()
            with sqlite3.connect(root / "db/codeagent.sqlite") as database:
                database.execute("CREATE TABLE _sqlx_migrations (version, checksum, success)")
                database.execute("INSERT INTO _sqlx_migrations VALUES (1, X'A1', true)")
            database.close()
            verify_database(root, {1: "a1"})
            with self.assertRaises(ReleaseError):
                verify_database(root, {1: "a1", 2: "32"})
            with self.assertRaises(ReleaseError):
                verify_database(root, {1: "b2"})

    def test_existing_protobuf_field_and_rpc_shape_survives_additive_changes(self):
        field = ("id", 9, "", 1, None, False, "", "id")
        optional = ("added", 9, "", 1, None, False, "", "added")
        required = ("added", 9, "", 2, None, False, "", "added")
        response_type = ".codeagent.v1.test.Result"
        name = ".codeagent.v1.test.Input"
        method = ".codeagent.v1.test.Phase.Handle"
        previous = {
            "files": {"wire.proto": ("codeagent.v1.test", "proto3")},
            "messages": {name: (False, {1: field})},
            "enums": {".codeagent.v1.test.State": {("UNKNOWN", 0)}},
            "methods": {method: (name, response_type, False, False)},
        }
        compare_contracts(previous, {**previous, "messages": {name: (False, {1: field, 2: optional})}}, 2)
        for incompatible in [
            {"messages": {name: (False, {1: field, 2: required})}},
            {"messages": {name: (False, {2: field})}},
            {"methods": {method: (name, response_type, True, False)}},
            {"enums": {".codeagent.v1.test.State": {("UNKNOWN", 1)}}},
        ]:
            with self.subTest(incompatible=incompatible), self.assertRaises(ReleaseError):
                compare_contracts(previous, {**previous, **incompatible}, 2)

    def test_live_envelope_must_identify_the_new_committed_branch(self):
        event = {
            "event_type": "BranchCreated", "session_id": "session-a", "event_version": 1,
            "sequence": 5, "cursor": "session-a:5", "durability": "durable",
            "event_id": "ev", "payload": {"branch_id": "branch-b"},
        }
        self.assertTrue(subscribes_to_branch(event, "session-a", "branch-b", 4))
        self.assertFalse(subscribes_to_branch(event, "session-a", "branch-b", 5))
        for values in [{"event_type": "ToolCompleted"}, {"cursor": None}, {"session_id": "session-other"},
                       {"payload": {"branch_id": "branch-other"}}, {"durability": "transient"}]:
            with self.subTest(values=values):
                self.assertFalse(subscribes_to_branch({**event, **values}, "session-a", "branch-b", 4))


if __name__ == "__main__":
    unittest.main()
