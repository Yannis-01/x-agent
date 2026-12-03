import json
import re
import unittest
from pathlib import Path
from urllib.parse import unquote, urldefrag, urljoin


ROOT = Path(__file__).resolve().parents[1] / "codeagent" / "v1"
BASE_URI = "https://codeagent/schemas/codeagent/v1/"
DRAFT = "https://json-schema.org/draft/2020-12/schema"
REQUIRED_SCHEMAS = {
    "common/DurableEvent",
    "common/TransientSignal",
    "common/EventEnvelope",
    "common/ErrorObject",
    "client/CreateSession",
    "client/SubmitTurn",
    "client/CancelTurn",
    "client/ResumeTurn",
    "client/ApprovalDecision",
    "client/ApprovalRenewal",
    "client/ApprovalRenewalPage",
    "client/ApprovalRenewalReceipt",
    "client/PendingRuntimeApproval",
    "client/EventBatch",
    "client/SessionLifecycleCommand",
    "client/SessionLifecycleReceipt",
    "client/DeleteSession",
    "client/DeleteReport",
    "client/ExportSession",
    "client/SessionExport",
    "client/SessionSnapshot",
    "client/SessionArtifactPage",
    "client/BrowserWebSocketTicket",
    "client/DiagnosticsExportCommand",
    "client/DiagnosticsExportReceipt",
    "client/ModelCredentialStatus",
    "client/ModelCredentialRotate",
    "client/ModelCredentialReceipt",
    "client/ProfileStatus",
    "client/ProfileChange",
    "client/ProfileChangeReceipt",
    "client/SessionCatalogPage",
    "client/NotificationPage",
    "client/NotificationAcknowledgement",
    "client/NotificationAckReceipt",
    "client/PluginRuntime",
    "client/PluginChange",
    "client/PluginChangeReceipt",
    "client/PluginEmergencyRevocation",
    "client/PluginEmergencyRevocationReceipt",
    "client/CreateBackup",
    "client/BackupReport",
    "client/SessionBackupStatus",
    "client/RecoveryReport",
    "client/ServiceStatus",
    "client/ManualHealthReport",
    "client/OperatorMaintenanceCommand",
    "client/OperatorMaintenanceState",
    "client/OperatorMaintenanceConfirmation",
    "client/CreateBranch",
    "client/BranchReceipt",
        "client/SkillList",
    "client/Skill",
    "client/SkillExists",
    "client/SkillEnable",
    "client/SkillState",
    "client/SkillValidate",
    "client/ValidationIssue",
    "client/ValidationReport",
    "client/SkillValidateResponse",
    "client/SkillDetail",
    "client/DeleteReceipt",
    "client/Command",
    "client/CommandList",
    "client/CommandAll",
    "plugin/CertificationReport",
    "plugin/CertificationReceipt",
}


def _unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"Duplicate JSON object key: {key}")
        result[key] = value
    return result


def _references(value):
    if isinstance(value, dict):
        if "$ref" in value:
            yield value["$ref"]
        for child in value.values():
            yield from _references(child)
    elif isinstance(value, list):
        for child in value:
            yield from _references(child)


class RegistryTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.registry = {
            str(path.relative_to(ROOT).as_posix()).removesuffix(".schema.json"):
            json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=_unique_object)
            for path in ROOT.glob("*/*.schema.json")
        }

    def test_v1_registry_metadata_and_local_references(self):
        self.assertEqual(set(), REQUIRED_SCHEMAS - self.registry.keys())
        by_id = {schema["$id"]: schema for schema in self.registry.values()}
        self.assertEqual(len(self.registry), len(by_id))
        for name, schema in self.registry.items():
            with self.subTest(name=name):
                self.assertEqual(BASE_URI + name + ".schema.json", schema["$id"])
                self.assertEqual(DRAFT, schema["$schema"])
                self.assertEqual(name.split("/")[-1], schema["title"])
                self.assertEqual("1.0.0", schema["version"])
                self.assertEqual("object", schema["type"])
                self.assertIs(schema["additionalProperties"], False)
                self.assertIs(schema["x-codeagent-compatibility"]["additive_fields_optional"], True)
                self.assertIs(schema["x-codeagent-compatibility"]["breaking_fields_require_major"], True)

                self.assertTrue(set(schema["required"]) <= schema["properties"].keys())
                for ref in _references(schema):
                    uri, fragment = urldefrag(urljoin(schema["$id"], ref))
                    target = by_id[uri]
                    if fragment:
                        self.assertTrue(fragment.startswith("/"))
                        for key in unquote(fragment[1:]).split("/"):
                            target = target[key.replace("~1", "/").replace("~0", "~")]
                    self.assertIsInstance(target, dict)

    def test_recovery_report_permits_only_bounded_optional_plugin_evidence(self):
        schema = self.registry["client/RecoveryReport"]
        self.assertNotIn("plugin_recovery_issues", schema["required"])
        issues = schema["properties"]["plugin_recovery_issues"]
        self.assertEqual(64, issues["maxItems"])
        self.assertEqual("#/$defs/pluginRecoveryIssue", issues["items"]["$ref"])
        item = schema["$defs"]["pluginRecoveryIssue"]
        self.assertEqual({"plugin_id", "version", "code"}, set(item["required"]))
        self.assertIs(item["additionalProperties"], False)
        self.assertEqual(
            {
                "worker_startup_failed",
                "worker_package_unavailable",
                "wasi_startup_failed",
                "wasi_package_unavailable",
            },
            set(item["properties"]["code"]["enum"]),
        )

    def test_event_variants_have_disjoint_positions_and_shared_fields(self):
        durable = self.registry["common/DurableEvent"]
        transient = self.registry["common/TransientSignal"]
        envelope = self.registry["common/EventEnvelope"]
        shared = {"event_id", "event_type", "event_version", "durability",
                  "session_id", "occurred_at", "payload"}
        for schema, durability, positions in (
            (durable, "durable", {"sequence", "cursor"}),
            (transient, "transient", {"stream_sequence"}),
        ):
            self.assertEqual(shared | positions, set(schema["required"]))
            self.assertEqual(shared | positions | {"turn_id"}, schema["properties"].keys())
            self.assertEqual(durability, schema["properties"]["durability"]["const"])
        for key in shared - {"durability"} | {"turn_id"}:
            self.assertEqual(durable["properties"][key], transient["properties"][key])
        self.assertEqual(
            [{"$ref": "DurableEvent.schema.json"}, {"$ref": "TransientSignal.schema.json"}],
            envelope["oneOf"],
        )
        cursor = durable["$defs"]["cursor"]["pattern"]
        for valid in ("session-1:0", "session-1:9223372036854775807"):
            self.assertIsNotNone(re.search(cursor, valid))
        for invalid in ("", ":1", "session-1:-1", "session-1:1:2", "session-1:1\n"):
            self.assertIsNone(re.search(cursor, invalid))

    def test_requests_require_identity_and_protect_versions(self):
        for name, fields in (
            ("CreateSession", {"workspace_id", "title", "config_profile"}),
            ("SubmitTurn", {"session_id", "input", "client_capabilities"}),
            ("CancelTurn", {"turn_id", "reason", "state_version"}),
            ("ResumeTurn", {"turn_id", "state_version"}),
            ("ApprovalDecision", {"approval_id", "decision", "turn_state_version"}),
            ("ApprovalRenewal", {"turn_state_version"}),
        ):
            with self.subTest(name=name):
                schema = self.registry["client/" + name]
                self.assertEqual(fields | {"request_id", "idempotency_key"}, set(schema["required"]))
                for field in fields & {"state_version", "turn_state_version"}:
                    self.assertEqual(0, schema["properties"][field]["minimum"])
                    self.assertEqual(2**63 - 1, schema["properties"][field]["maximum"])

    def test_batch_references_durable_event_and_requires_continuation(self):
        batch = self.registry["client/EventBatch"]
        self.assertEqual({"$ref": "../common/DurableEvent.schema.json"},
                         batch["properties"]["events"]["items"])
        self.assertEqual({"properties": {"has_more": {"const": True}}}, batch["if"])
        self.assertEqual(["next_cursor"], batch["then"]["required"])
        self.assertEqual({"$ref": "../common/DurableEvent.schema.json#/$defs/cursor"},
                         batch["then"]["properties"]["next_cursor"])

    def test_diagnostic_export_reuses_command_ids_and_separates_preview_from_archive(self):
        command = self.registry["client/DiagnosticsExportCommand"]
        self.assertEqual({"request_id", "idempotency_key"}, set(command["required"]))
        receipt = self.registry["client/DiagnosticsExportReceipt"]
        preview, ready = receipt["oneOf"]
        self.assertEqual(["confirmation_token"], preview["required"])
        self.assertEqual({"export_id", "download_path", "sha256", "size_bytes"}, set(ready["required"]))
        self.assertEqual({"required": ["confirmation_token"]}, ready["not"])
        self.assertEqual(128 * 1024, receipt["properties"]["size_bytes"]["maximum"])
        path = receipt["properties"]["download_path"]["pattern"]
        digest = "a" * 64
        self.assertIsNotNone(re.fullmatch(path, f"/api/v1/diagnostics/exports/{digest}"))
        self.assertIsNone(re.fullmatch(path, f"http://localhost/api/v1/diagnostics/exports/{digest}"))

    def test_session_snapshot_keeps_the_retention_deadline_optional(self):
        snapshot = self.registry["client/SessionSnapshot"]
        field = "retention_until_unix_seconds"
        self.assertNotIn(field, snapshot["required"])
        self.assertEqual("integer", snapshot["properties"][field]["type"])

    def test_model_credential_requires_one_phase_and_never_echoes_the_credential(self):
        command = self.registry["client/ModelCredentialRotate"]
        preview, confirm = command["oneOf"]
        self.assertEqual(["credential"], preview["required"])
        self.assertEqual({"required": ["confirmation_token"]}, preview["not"])
        self.assertEqual(["confirmation_token"], confirm["required"])
        self.assertEqual({"required": ["credential"]}, confirm["not"])
        self.assertEqual(1024, command["properties"]["credential"]["maxLength"])
        status = self.registry["client/ModelCredentialStatus"]
        self.assertEqual({"active_version"}, status["properties"].keys())
        receipt = self.registry["client/ModelCredentialReceipt"]
        self.assertEqual({"state", "version", "confirmation_token"}, receipt["properties"].keys())

    def test_profile_receipt_distinguishes_a_preview_from_a_persisted_snapshot(self):
        gate = self.registry["client/ProfileChange"]
        self.assertEqual({"request_id", "idempotency_key", "expected_revision"}, set(gate["required"]))
        self.assertEqual(1, gate["properties"]["expected_revision"]["minimum"])
        self.assertEqual(65536, gate["properties"]["yaml"]["maxLength"])
        receipt = self.registry["client/ProfileChangeReceipt"]
        preview, committed = receipt["oneOf"]
        self.assertEqual({"confirmation_token", "expires_in_seconds", "fields"}, set(preview["required"]))
        self.assertEqual(["snapshot_id"], committed["required"])
        self.assertEqual({"required": ["snapshot_id"]}, preview["not"])
        status = self.registry["client/ProfileStatus"]
        self.assertIn("previous_snapshot_id", status["required"])
        self.assertNotIn("token", status["properties"])

    def test_service_status_keeps_observations_and_backup_history_optional(self):
        status = self.registry["client/ServiceStatus"]
        self.assertEqual(
            {"status", "active_sessions", "last_successful_full_backup_unix_seconds", "can_stop"},
            set(status["required"]),
        )
        self.assertEqual(
            {"backup_retention_days", "last_backup_recovery", "observations", "desktop_notification_delivery",
             "can_create_backup", "can_logout", "storage_fault"},
            status["properties"].keys() - set(status["required"]),
        )
        self.assertEqual("boolean", status["properties"]["can_create_backup"]["type"])
        self.assertEqual(
            {"corrupt", "disk_full", "critical_schema_missing"},
            set(status["properties"]["storage_fault"]["enum"]),
        )
        timing = status["$defs"]["backup_recovery_timing"]
        self.assertEqual(set(timing["properties"]), set(timing["required"]))
        self.assertEqual({"const": "read_only_maintenance"}, timing["properties"]["reached"])

    def test_event_delivery_is_an_optional_identity_free_aggregate(self):
        status = self.registry["client/ServiceStatus"]
        observations = status["$defs"]["observations"]
        self.assertNotIn("event_delivery", observations["required"])
        self.assertEqual({"$ref": "#/$defs/event_delivery"},
                         observations["properties"]["event_delivery"])
        for name, fields, reference in (
            ("event_delivery", {"sse", "native_websocket", "browser_websocket"},
             "#/$defs/event_delivery_transport"),
            ("event_delivery_transport", {"active_connections", "sampled_connections",
                                          "pending_durable_events", "max_pending_durable_events"},
             "#/$defs/count"),
        ):
            shape = status["$defs"][name]
            self.assertEqual(fields, set(shape["required"]))
            self.assertEqual({field: {"$ref": reference} for field in fields}, shape["properties"])
            self.assertIs(shape["additionalProperties"], False)

    def test_manual_health_external_dependency_preserves_unconfigured_and_probe_results(self):
        health = self.registry["client/ManualHealthReport"]
        self.assertIn("external_dependencies", health["required"])
        self.assertEqual({"const": "not_checked"}, health["properties"]["external_dependencies"])
        self.assertNotIn("model_dependency", health["required"])
        self.assertEqual({"healthy", "unavailable", "timed_out"},
                         set(health["properties"]["model_dependency"]["enum"]))

    def test_error_requires_request_identity_and_allows_json_details(self):
        error = self.registry["common/ErrorObject"]
        self.assertIn("request_id", error["required"])
        for field in ("instance", "request_id"):
            self.assertEqual(["string", "null"], error["properties"][field]["type"])
        self.assertEqual({"type": "object"}, error["properties"]["details"])
        status = error["properties"]["status"]
        self.assertEqual((100, 599), (status["minimum"], status["maximum"]))

    def test_cursor_problem_pairs_existing_snapshot_and_cursor_contracts(self):
        error = self.registry["common/ErrorObject"]
        self.assertIn("session_recovery_required", error["properties"]["code"]["enum"])
        self.assertTrue({"snapshot", "cursor"}.isdisjoint(error["required"]))
        self.assertEqual("../client/SessionSnapshot.schema.json",
                         error["properties"]["snapshot"]["$ref"])
        self.assertEqual("DurableEvent.schema.json#/$defs/cursor",
                         error["properties"]["cursor"]["$ref"])
        self.assertEqual({"snapshot": ["cursor"], "cursor": ["snapshot"]},
                         error["dependentRequired"])
        recovery = error["dependentSchemas"]["snapshot"]
        self.assertEqual({"const": False}, recovery["properties"]["retryable"])
        # Session 隔离和游标失效都可返回 409，只有后者可以携带恢复快照。
        self.assertEqual({(400, "validation"), (409, "conflict")}, {
            (variant["properties"]["status"]["const"], variant["properties"]["code"]["const"])
            for variant in recovery["oneOf"]
        })

    def test_worker_resources_are_optional_and_share_the_same_host_contract(self):
        runtime = self.registry["client/PluginRuntime"]
        worker = runtime["properties"]["worker_health"]
        manual = self.registry["client/ManualHealthReport"]["properties"]["plugins"]["items"]
        for projection in (worker, manual):
            self.assertNotIn("resources", projection["required"])
        self.assertEqual({"$ref": "#/$defs/worker_resources"}, worker["properties"]["resources"])
        self.assertEqual({"$ref": "PluginRuntime.schema.json#/$defs/worker_resources"},
                         manual["properties"]["resources"])
        self.assertEqual({"const": "ready"},
                         worker["dependentSchemas"]["resources"]["properties"]["connection"])
        requirements = manual["dependentSchemas"]["resources"]["properties"]
        self.assertEqual({"type": "string"}, requirements["version"])
        self.assertEqual({"not_checked", "not_selected"}, set(requirements["status"]["not"]["enum"]))
        resource = runtime["$defs"]["worker_resources"]
        self.assertEqual(1, resource["minProperties"])
        self.assertIs(resource["additionalProperties"], False)
        self.assertEqual({"cpu_millis", "resident_memory_bytes", "disk_used_bytes", "active_calls"},
                         resource["properties"].keys())
        for name, shape in resource["properties"].items():
            self.assertEqual(
                {"type": "integer", "minimum": 0, "maximum": 2**(32 if name == "active_calls" else 64) - 1},
                shape,
            )

    def test_worker_fault_never_includes_untrusted_detail(self):
        runtime = self.registry["client/PluginRuntime"]
        worker = runtime["properties"]["worker_health"]
        manual = self.registry["client/ManualHealthReport"]["properties"]["plugins"]["items"]
        self.assertNotIn("last_fault", worker["required"])
        self.assertNotIn("last_fault", manual["required"])
        self.assertEqual({"$ref": "#/$defs/worker_fault"}, worker["properties"]["last_fault"])
        self.assertEqual({"$ref": "PluginRuntime.schema.json#/$defs/worker_fault"},
                         manual["properties"]["last_fault"])
        schema = runtime["$defs"]["worker_fault"]
        self.assertEqual({"code", "origin", "observed_at_unix_seconds"}, set(schema["required"]))
        self.assertEqual(set(schema["required"]), schema["properties"].keys())
        self.assertIs(schema["additionalProperties"], False)
        guest = set(schema["then"]["properties"]["code"]["enum"])
        host = set(schema["else"]["properties"]["code"]["enum"])
        self.assertEqual(set(schema["properties"]["code"]["enum"]), guest | host)
        self.assertFalse(guest & host)

    def test_worker_dependencies_are_optional_host_assembly_results(self):
        runtime = self.registry["client/PluginRuntime"]
        worker = runtime["properties"]["worker_health"]
        manual = self.registry["client/ManualHealthReport"]["properties"]["plugins"]["items"]
        self.assertNotIn("dependencies", worker["required"])
        self.assertNotIn("dependencies", manual["required"])
        self.assertEqual({"$ref": "#/$defs/worker_dependencies"},
                         worker["properties"]["dependencies"])
        self.assertEqual({"$ref": "PluginRuntime.schema.json#/$defs/worker_dependencies"},
                         manual["properties"]["dependencies"])
        schema = runtime["$defs"]["worker_dependencies"]
        self.assertEqual({"state", "bound_services", "missing_optional_services"},
                         set(schema["required"]))
        self.assertIs(schema["additionalProperties"], False)
        self.assertEqual({"const": "ready"},
                         worker["dependentSchemas"]["dependencies"]["properties"]["connection"])
        self.assertEqual({"not": {"const": "healthy"}},
                         manual["dependentSchemas"]["dependencies"]["then"]["properties"]["status"])
        self.assertEqual({"minimum": 1}, schema["then"]["properties"]["missing_optional_services"])
        self.assertEqual({"const": 0}, schema["else"]["properties"]["missing_optional_services"])
