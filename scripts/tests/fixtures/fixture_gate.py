"""仅供门禁使用的公开签名向量和原生发行自检。"""

import argparse
import json
import subprocess
import sys
import tempfile
from hashlib import sha256
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
sys.path.insert(0, str(Path(__file__).resolve().parents[2]))

from test_release_assets import PUBLIC, fixture_keys  # noqa: E402
from release_assets import crypto  # noqa: E402
from release_build import ROOT, native_identity  # noqa: E402


def run(*command):
    subprocess.run(command, check=True, cwd=ROOT)


def fixture_plugin(root, private_key, offline):
    _, target = native_identity()
    arch, suffix = target.split("-", 1)
    platform = {"pc-windows-msvc": "windows", "apple-darwin": "macos", "unknown-linux-gnu": "linux"}[suffix]
    draft = root / "draft"
    draft.mkdir()
    wasm = b"\0asm\1\0\0\0"
    (draft / "plugin.wasm").write_bytes(wasm)
    (draft / "config.json").write_text("{}", encoding="utf-8")
    (draft / "state.json").write_text("{}", encoding="utf-8")
    (draft / "manifest.yaml").write_text(f"""manifest_version: 1
plugin_id: fixture.release
plugin_version: 1.0.0
publisher_id: fixture
key_id: fixture-only
runtime_kind: wasm
target_platforms: [{platform}-{arch}]
host_api_range: '^1.0'
protocol_version: codeagent.v1.worker
capabilities: [{{capability_type: tool, name: fixture.read, service_version: 1}}]
config_schema: config.json
state_schema: state.json
replace_policy: allowlisted
state_migration: none
health_policy: {{window_seconds: 300, error_rate_percent: 5, p95_baseline_multiplier: 2, cooldown_seconds: 60}}
resources: {{memory_bytes: 1048576, fuel: 100000, concurrency: 1, deadline_seconds: 60}}
artifact_sha256: {sha256(wasm).hexdigest()}
""", encoding="utf-8")
    command = ["cargo", "+stable", "run", "--locked", "-p", "agent-plugin-manager", "--bin", "codeagent-plugin-pack"]
    if offline:
        command.append("--offline")
    message = root / "plugin-message.bin"
    signature = root / "plugin.sig"
    package = root / "plugin.zip"
    run(*command, "--", "prepare", draft, message)
    crypto("pkeyutl", "-sign", "-rawin", "-inkey", private_key, "-in", message, "-out", signature)
    run(*command, "--", "assemble", draft, signature, PUBLIC, package)
    run(*command, "--", "verify", package, "fixture-only", PUBLIC)
    return package


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--offline", action="store_true")
    parser.add_argument("--allow-dirty", action="store_true")
    options = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="codeagent-release-gate-") as directory:
        root = Path(directory)
        private_key, public_key = fixture_keys(root)
        roots = root / "plugin-roots.json"
        roots.write_text(json.dumps([{"key_id": "fixture-only", "public_key_hex": PUBLIC}]), encoding="utf-8")
        archive, signature = root / "codeagent.zip", root / "codeagent.zip.sig"
        cli = [sys.executable, "-B", ROOT / "scripts/release.py"]
        command = [*cli, "build", "--plugin-public-keys", roots, "--output", archive]
        if options.offline:
            command.append("--offline")
        if options.allow_dirty:
            command.append("--allow-dirty")
        run(*command)
        message = root / "release-message.bin"
        run(*cli, "signature-request", "--archive", archive, "--output", message)
        run(*cli, "sign", "--archive", archive, "--private-key", private_key, "--public-key", public_key,
            "--signature", signature)
        package = fixture_plugin(root, private_key, options.offline)
        run(*cli, "verify", "--archive", archive, "--public-key", public_key, "--signature", signature,
            "--smoke", "--plugin-smoke-package", package)


if __name__ == "__main__":
    main()
