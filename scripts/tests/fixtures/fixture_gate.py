"""仅供门禁使用的公开签名向量和原生发行自检。"""

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
from hashlib import sha256
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
sys.path.insert(0, str(Path(__file__).resolve().parents[2]))

from test_release_assets import PUBLIC, fixture_keys  # noqa: E402
from release_assets import CLI_ALIAS, MAX_ASSET, crypto, hash_stream, release_bundle  # noqa: E402
from release_build import ROOT, native_identity  # noqa: E402
from release_smoke import smoke_cli_alias  # noqa: E402
from release_tls import fixture_release_tls  # noqa: E402

FIXTURE_VERSION = "1.2605.04.01"


def run(*command, timeout=None, stage="release fixture"):
    try:
        subprocess.run(command, check=True, cwd=ROOT, timeout=timeout)
    except subprocess.TimeoutExpired as error:
        raise RuntimeError(f"{stage} timed out after {timeout} seconds") from error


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
    command = ["cargo", "+stable", "run", "--locked", "-p", "codeagent-plugin-extension-management", "--bin", "codeagent-plugin-pack"]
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


def fixture_first_install(root, archive, signature, expected_version):
    suffix = ".exe" if os.name == "nt" else ""
    updater = root / f"codeagent-updater{suffix}"
    with release_bundle(archive) as package, package.open(f"bin/{updater.name}") as source:
        with updater.open("xb") as destination:
            shutil.copyfileobj(source, destination)
    updater.chmod(0o700)
    release_root = root / "Installed CodeAgent"
    run(updater, "install", "--root", release_root, "--archive", archive, "--signature", signature,
        "--public-key", PUBLIC, timeout=60, stage="first product installation")
    installed = release_root / "bin"
    root_variables = {"CODEAGENT_RELEASE_ROOT", "CODEAGENTCLI_INSTALL_DIR", "CLI_INSTALL_DIR"}
    environment = {name: value for name, value in os.environ.items() if name.upper() not in root_variables}
    result = subprocess.run(
        [installed / updater.name, "check"],
        cwd=root, env=environment, check=True, capture_output=True, encoding="utf-8", timeout=15,
    )
    report = json.loads(result.stdout)
    current = report["current"]
    if report["phase"] != "COMMITTED" or not current or current["version"] != expected_version:
        raise RuntimeError("the signed first installation did not commit a current build")
    version_dir = release_root / "versions" / current["version"] / current["commitId"]
    pointer = json.loads((release_root / "current.json").read_text(encoding="utf-8"))
    if Path(pointer["path"]).resolve(strict=True) != version_dir.resolve(strict=True):
        raise RuntimeError("the installed version pointer does not name the published directory")
    cli_name = f"{CLI_ALIAS}{suffix}"
    with release_bundle(archive) as package, package.open(f"bin/{cli_name}") as archived:
        expected_cli_digest = hash_stream(archived, MAX_ASSET)
    cli = version_dir / "bin" / cli_name
    with cli.open("rb") as installed_cli:
        if hash_stream(installed_cli, MAX_ASSET) != expected_cli_digest:
            raise RuntimeError("the installed product CLI does not match the signed archive")
    smoke_cli_alias(cli, root / "installed auth data", expected_version)
    launcher = installed / f"codeagent-launcher{suffix}"
    if os.name != "nt":
        launch_link = root / "launcher-link"
        launch_link.symlink_to(launcher)
        launcher = launch_link
    subprocess.run([launcher, "--", "--health-check"],
                   cwd=root, env=environment, check=True, timeout=15)
    if (installed / "updates").exists() or (installed / "versions").exists():
        raise RuntimeError("the stable launcher treated its bin directory as an installation")
    lookup = subprocess.check_output(
        [updater, "check"], cwd=root, env={**environment, "CLI_INSTALL_DIR": str(release_root)},
        encoding="utf-8", timeout=15,
    )
    if json.loads(lookup)["current"] != current:
        raise RuntimeError("the installer-provided root does not select the installed release")
    server = (release_root / "versions" / current["version"] / current["commitId"]
              / "bin" / f"codeagent-server{suffix}")
    fixture_legacy_launcher(root, installed / f"codeagent-launcher{suffix}", server, current, environment)
    fixture_release_tls(root / "private catalog TLS", server, environment, expected_version)
    data = (root / "retained service data").resolve()
    data.mkdir()
    preview = subprocess.check_output(
        [server, "service-definition", "--data-dir", data, "--release-root", release_root],
        cwd=ROOT, encoding="utf-8", timeout=15,
    )
    if f"codeagent-launcher{suffix}" not in preview or "--root" not in preview:
        raise RuntimeError("service definition misses the stable launcher or its release root")
    subprocess.run([updater, "uninstall"], cwd=root, check=True, timeout=30,
                   env={**environment, "CODEAGENTCLI_INSTALL_DIR": str(release_root),
                        "CLI_INSTALL_DIR": str(root / "different release")})
    if release_root.exists():
        raise RuntimeError("product uninstallation did not remove the release root")


def fixture_legacy_launcher(root, launcher, server, current, environment):
    legacy = root / "旧版 CodeAgent"
    build = {**current, "commitId": current["commitId"][:7]}
    version = legacy / "versions" / build["version"] / build["commitId"]
    version_bin = version / "bin"
    version_bin.mkdir(parents=True)
    bin_dir = legacy / "bin"
    bin_dir.mkdir()
    local_launcher = bin_dir / launcher.name
    legacy_name = f"codeagent-core{server.suffix}"
    versioned_core = version_bin / legacy_name
    shutil.copy2(launcher, local_launcher)
    shutil.copy2(server, versioned_core)
    marker = version / "install.complete"
    marker.write_bytes(b"ok")
    (legacy / "current.json").write_text(json.dumps(build), encoding="utf-8")
    # Match the launcher's installed entry point with no trust file or explicit install root.
    environment = {**environment, "PATH": str(root / "unused PATH")}
    subprocess.run([local_launcher, "--", "--health-check"], cwd=root, env=environment,
                   check=True, timeout=20)

    marker.unlink()
    versioned_core.write_bytes(b"incomplete version")
    shutil.copy2(server, bin_dir / legacy_name)
    subprocess.run([local_launcher, "--root", legacy, "--", "--health-check"], cwd=root,
                   env=environment, check=True, timeout=20)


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
        extension = "tar.zst" if os.name != "nt" and shutil.which("zstd") else "zip"
        archive = root / f"codeagent.{extension}"
        signature = root / f"codeagent.{extension}.sig"
        cli = [sys.executable, "-B", ROOT / "scripts/release.py"]
        command = [*cli, "build", "--with-update-tools", "--product-version", FIXTURE_VERSION,
                   "--expires-at", "2099-12-31T23:59:59Z",
                   "--plugin-public-keys", roots, "--output", archive]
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
        if not options.allow_dirty:
            fixture_first_install(root, archive, signature, FIXTURE_VERSION)


if __name__ == "__main__":
    main()
