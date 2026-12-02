"""使用已认证的发行快照验证本机构建和服务定义。"""

import json
import shutil
import subprocess
import tempfile
from pathlib import Path

from release_assets import CLI_ALIAS, MAX_ASSET, ReleaseError, executable_names, hash_stream, parse_json, release_bundle
from release_build import native_identity
from release_diagnostics import smoke_diagnostics


def smoke_command(executable, *arguments, expected_code=0):
    result = subprocess.run([executable, *arguments], capture_output=True, check=False, encoding="utf-8", timeout=30)
    if result.returncode != expected_code:
        raise ReleaseError(f"native release smoke failed for {executable.name} {arguments[0]}: {result.stderr.strip()}")
    return result.stdout


def smoke_cli_alias(executable, data, version):
    version_reply = parse_json(smoke_command(executable, "--output-format=json", "--version").encode())
    if version_reply != {
        "ok": True, "command_id": "flag.version", "data": {"product": "CodeAgent", "version": version},
    }:
        raise ReleaseError("product CLI version does not match the signed release manifest")
    status = parse_json(smoke_command(
        executable, "--output-format=json", "auth", "status", "--data-dir", data,
    ).encode())
    if status != {
        "ok": True, "command_id": "auth.status", "data": {"provider_available": False, "session": None},
    }:
        raise ReleaseError("product CLI could not read signed-out status in an isolated directory")
    login = parse_json(smoke_command(
        executable, "--output-format=json", "auth", "login", "--data-dir", data, expected_code=2,
    ).encode())
    if login != {
        "ok": False,
        "error": {"code": "cli.execution_failed", "message": "platform login provider unavailable"},
    }:
        raise ReleaseError("product CLI login did not report the missing platform provider")


def native_smoke(snapshot, manifest, plugin_package=None):
    target = manifest["target"]
    if target != native_identity()[1]:
        raise ReleaseError("native smoke requires the release to match this host")
    with tempfile.TemporaryDirectory(prefix="codeagent-release-") as directory, release_bundle(snapshot) as bundle:
        root = Path(directory).resolve()
        binaries = executable_names(target, with_update_tools=True, with_cli_alias=True) & manifest["files"].keys()
        for name in sorted(binaries):
            binary = root / Path(name).name
            with bundle.open(name) as source, binary.open("xb") as output:
                shutil.copyfileobj(source, output)
            with binary.open("rb") as source:
                if hash_stream(source, MAX_ASSET) != manifest["files"][name]:
                    raise ReleaseError("native smoke executable checksum mismatch")
            binary.chmod(0o700)
            if binary.stem not in smoke_command(binary, "--help"):
                raise ReleaseError(f"invalid help output from {binary.name}")
        suffix = ".exe" if target.endswith("-windows-msvc") else ""
        server = root / f"codeagent-server{suffix}"
        data = root / "fixture-data"
        if f"bin/{CLI_ALIAS}{suffix}" in binaries:
            smoke_cli_alias(root / f"{CLI_ALIAS}{suffix}", root / "auth-data", manifest["version"])
        # 只生成平台定义。冒烟阶段不注册、启动或停止宿主系统服务。
        definition = smoke_command(server, "service-definition", "--data-dir", data)
        marker = "<Task " if suffix else "[Service]" if target.endswith("-linux-gnu") else "<plist "
        if marker not in definition or "--data-dir" not in definition:
            raise ReleaseError("service definition does not contain the expected native launch configuration")
        if plugin_package is not None:
            result = smoke_command(server, "install-plugin", "--data-dir", data, "--package", plugin_package.resolve())
            if json.loads(result).get("disposition") != "installed":
                raise ReleaseError("signed plugin smoke did not install into the isolated data directory")
        smoke_diagnostics(server, root / f"codeagent-client{suffix}", root, manifest["version"])
