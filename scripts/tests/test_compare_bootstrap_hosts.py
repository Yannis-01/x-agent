import copy
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from compare_bootstrap_hosts import normalize, validate_release_pair


class BootstrapHostComparison(unittest.TestCase):
    def observation(self):
        return {
            "plugins": {
                "storage": {"requires": [], "provides": ["store"]},
                "runtime": {"requires": ["store"], "provides": []},
            },
            "routes": [["GET", "/health"]],
            "scenarios": {
                "normal": {
                    "error": None, "terminal": "stopped",
                    "mount": ["storage", "runtime"],
                    "ready": ["storage", "runtime"],
                    "retire": ["runtime", "storage"],
                },
                "startup_failure": {"error": "open", "terminal": "stopped"},
                "missing_dependency": {"error": "plan", "terminal": "stopped"},
            },
        }

    def test_route_changes_are_visible(self):
        reference = self.observation()
        candidate = copy.deepcopy(reference)
        candidate["routes"].append(["POST", "/fixture"])
        self.assertNotEqual(normalize(reference)["routes"], normalize(candidate)["routes"])

    def test_missing_plugin_observation_is_rejected(self):
        observation = self.observation()
        observation["scenarios"]["normal"]["mount"].pop()
        with self.assertRaisesRegex(ValueError, "mount does not cover every plugin"):
            normalize(observation)

    def test_dependency_order_is_checked_in_each_phase(self):
        for phase in ("mount", "ready", "retire"):
            with self.subTest(phase=phase):
                observation = self.observation()
                observation["scenarios"]["normal"][phase].reverse()
                with self.assertRaisesRegex(ValueError, f"{phase}: dependency store"):
                    normalize(observation)

    def test_failure_must_record_an_error_and_terminal_state(self):
        for key in ("error", "terminal"):
            with self.subTest(key=key):
                observation = self.observation()
                observation["scenarios"]["startup_failure"][key] = None
                with self.assertRaisesRegex(ValueError, "startup_failure: missing"):
                    normalize(observation)

    def release_observation(self):
        observation = self.observation()
        observation["provenance"] = {
            "host": "default", "core_revision": "a" * 40,
            "artifact_sha256": "b" * 64, "execution_id": "c" * 32,
        }
        observation["scenarios"]["startup_failure"]["error"] = "Open(AddrInUse)"
        observation["scenarios"]["missing_dependency"]["error"] = "Plan(MissingProvider)"
        observation["inventory"] = {
            "plugins": {
                "storage": {"dependencies": []},
                "runtime": {"dependencies": [
                    {"providers": ["storage"], "required": True, "service": "store"},
                ]},
            },
            "routes": [{"method": "GET", "path": "/plugin"}],
            "direct_routes": [["GET", "/health"], ["HEAD", "/health"]],
        }
        observation["static_routes"] = {"/health": ["HEAD", "GET"], "/missing": []}
        observation["scenarios"]["shutdown_failure"] = {
            "error": "release_instance", "terminal": "shutdown_failed",
        }
        for name, scenario in observation["scenarios"].items():
            scenario["exit_code"] = 0 if name == "normal" else 1
        normal = observation["scenarios"]["normal"]
        normal["events"] = [
            {"phase": phase, "plugin": plugin}
            for phase in ("mount", "ready", "retire") for plugin in normal.pop(phase)
        ]
        return observation

    def test_release_requires_authoritative_direct_routes(self):
        observation = self.release_observation()
        del observation["inventory"]["direct_routes"]
        with self.assertRaisesRegex(ValueError, "runtime direct route inventory"):
            normalize(observation, release=True)

    def test_release_compares_unsampled_route_templates(self):
        reference = self.release_observation()
        candidate = copy.deepcopy(reference)
        candidate["inventory"]["direct_routes"].append(["POST", "/items/{id}"])
        reference, candidate = (normalize(x, release=True) for x in (reference, candidate))
        self.assertEqual(reference["static_routes"], candidate["static_routes"])
        self.assertNotEqual(reference["direct_routes"], candidate["direct_routes"])

    def test_release_reports_static_route_and_shutdown_drift(self):
        reference = self.release_observation()
        candidate = copy.deepcopy(reference)
        candidate["static_routes"]["/health"].remove("HEAD")
        candidate["scenarios"]["shutdown_failure"]["terminal"] = "stale"
        reference, candidate = (normalize(x, release=True) for x in (reference, candidate))
        self.assertNotEqual(reference["static_routes"], candidate["static_routes"])
        self.assertNotEqual(reference["scenarios"], candidate["scenarios"])

    def test_release_requires_failure_exit_and_all_lifecycle_phases(self):
        observation = self.release_observation()
        observation["scenarios"]["shutdown_failure"]["exit_code"] = 0
        with self.assertRaisesRegex(ValueError, "shutdown_failure: unexpected process exit code"):
            normalize(observation, release=True)
        observation["scenarios"]["shutdown_failure"]["exit_code"] = 1
        observation["scenarios"]["normal"]["events"].pop()
        with self.assertRaisesRegex(ValueError, "retire does not cover every plugin"):
            normalize(observation, release=True)

    def test_release_rejects_out_of_order_events_and_retains_sequence(self):
        observation = self.release_observation()
        self.assertEqual(
            normalize(observation, release=True, include_order=True)["order"]["retire"],
            ["runtime", "storage"],
        )
        events = observation["scenarios"]["normal"]["events"]
        events[0], events[2] = events[2], events[0]
        with self.assertRaisesRegex(ValueError, "ready: previous lifecycle event"):
            normalize(observation, release=True)

    def test_release_pair_requires_same_revision_and_separate_executions(self):
        reference = self.release_observation()
        candidate = copy.deepcopy(reference)
        candidate["provenance"].update(host="custom", artifact_sha256="d" * 64,
                                       execution_id="e" * 32)
        validate_release_pair(reference, candidate)
        for key, value in (("host", "default"), ("core_revision", "f" * 40),
                           ("artifact_sha256", "b" * 64), ("execution_id", "c" * 32)):
            with self.subTest(key=key):
                invalid = copy.deepcopy(candidate)
                invalid["provenance"][key] = value
                with self.assertRaises(ValueError):
                    validate_release_pair(reference, invalid)

    def test_release_rejects_a_scaffold_io_failure_as_core_startup_failure(self):
        observation = self.release_observation()
        observation["scenarios"]["startup_failure"]["error"] = "temp_directory_creation"
        with self.assertRaisesRegex(ValueError, "expected typed failure"):
            normalize(observation, release=True)

    def test_runtime_inventory_uses_lifecycle_ids_and_tracks_route_owner(self):
        observation = self.release_observation()
        observation["inventory"] = {
            "plugins": {
                "storage": {"implementation": "store-impl", "provides": ["store"], "dependencies": []},
                "runtime": {"implementation": "custom-impl", "provides": [], "dependencies": [
                    {"service": "store", "required": True, "providers": ["storage"]},
                ]},
            },
            "routes": [{"method": "POST", "path": "/custom", "owner": "custom-impl"}],
            "direct_routes": [["GET", "/health"], ["HEAD", "/health"]],
        }
        del observation["plugins"], observation["routes"]
        result = normalize(observation, release=True)
        self.assertEqual(result["routes"], [("POST", "/custom")])
        self.assertEqual(result["route_registrations"][0]["owner"], "custom-impl")
        events = observation["scenarios"]["normal"]["events"]
        events[-1], events[-2] = events[-2], events[-1]
        with self.assertRaisesRegex(ValueError, "retire: dependency store"):
            normalize(observation, release=True)
