"""发行冒烟必须核对诊断 ZIP 的回执与内部成员清单。"""

import io
import json
import sys
import unittest
import zipfile
from hashlib import sha256
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from release_assets import ReleaseError  # noqa: E402
from release_diagnostics import diagnostic_environment, verify_diagnostics  # noqa: E402

VERSION = "1.2605.04.01"


def archive_for(payload, *, manifest_digest=None, extra=None):
    draft = io.BytesIO()
    manifest = {"format_version": 1, "files": [{
        "name": "diagnostics.json", "size_bytes": len(payload),
        "sha256": manifest_digest or sha256(payload).hexdigest(),
    }]}
    with zipfile.ZipFile(draft, "w") as archive:
        archive.writestr("diagnostics.json", payload)
        archive.writestr("manifest.json", json.dumps(manifest))
        if extra:
            archive.writestr(extra, "private")
    raw = draft.getvalue()
    return raw, {"state": "ready", "sha256": sha256(raw).hexdigest(), "size_bytes": len(raw)}


class DiagnosticsRelease(unittest.TestCase):
    def test_diagnostic_environment_excludes_all_release_root_aliases(self):
        with patch.dict(
            "os.environ",
            {
                "CLI_INSTALL_DIR": "/host/release",
                "CODEAGENTCLI_INSTALL_DIR": "/legacy/release",
                "CODEAGENT_RELEASE_ROOT": "/host/release",
                "UNRELATED_VARIABLE": "kept",
            },
            clear=False,
        ):
            environment = diagnostic_environment()
        self.assertNotIn("CLI_INSTALL_DIR", environment)
        self.assertNotIn("CODEAGENTCLI_INSTALL_DIR", environment)
        self.assertNotIn("CODEAGENT_RELEASE_ROOT", environment)
        self.assertEqual(environment["UNRELATED_VARIABLE"], "kept")

    def test_accepts_exact_release_receipt_and_archive_members(self):
        verify_diagnostics(*archive_for(b'{"server_version":"1.2605.04.01"}'), VERSION)

    def test_rejects_a_running_binary_with_a_different_version_spelling(self):
        with self.assertRaisesRegex(ReleaseError, "running Core version"):
            verify_diagnostics(*archive_for(b'{"server_version":"1.2605.4.1"}'), VERSION)

    def test_rejects_mismatched_receipt_or_internal_digest(self):
        raw, receipt = archive_for(b"{}")
        with self.assertRaises(ReleaseError):
            verify_diagnostics(raw, {**receipt, "size_bytes": len(raw) + 1}, VERSION)
        with self.assertRaises(ReleaseError):
            verify_diagnostics(*archive_for(b"{}", manifest_digest="0" * 64), VERSION)

    def test_rejects_unexpected_members_and_non_object_data(self):
        with self.assertRaises(ReleaseError):
            verify_diagnostics(*archive_for(b"{}", extra="logs.txt"), VERSION)
        with self.assertRaises(ReleaseError):
            verify_diagnostics(*archive_for(b"[]"), VERSION)
