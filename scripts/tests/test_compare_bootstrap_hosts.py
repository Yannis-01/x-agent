import copy
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from compare_bootstrap_hosts import normalize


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
