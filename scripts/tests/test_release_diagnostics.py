"""发行冒烟必须核对诊断 ZIP 的回执与内部成员清单。"""

import io
import json
import sys
import unittest
import zipfile
from hashlib import sha256
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from release_assets import ReleaseError  # noqa: E402
from release_diagnostics import verify_diagnostics  # noqa: E402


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
    def test_accepts_exact_release_receipt_and_archive_members(self):
        verify_diagnostics(*archive_for(b'{"server_version":"0.1.0"}'))

    def test_rejects_mismatched_receipt_or_internal_digest(self):
        raw, receipt = archive_for(b"{}")
        with self.assertRaises(ReleaseError):
            verify_diagnostics(raw, {**receipt, "size_bytes": len(raw) + 1})
        with self.assertRaises(ReleaseError):
            verify_diagnostics(*archive_for(b"{}", manifest_digest="0" * 64))

    def test_rejects_unexpected_members_and_non_object_data(self):
        with self.assertRaises(ReleaseError):
            verify_diagnostics(*archive_for(b"{}", extra="logs.txt"))
        with self.assertRaises(ReleaseError):
            verify_diagnostics(*archive_for(b"[]"))
