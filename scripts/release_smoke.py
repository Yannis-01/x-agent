"""使用已认证的发行快照验证本机构建和服务定义。"""

import json
import os
import shutil
import signal
import subprocess
import tempfile
from pathlib import Path

from release_assets import (
    MAX_ASSET, TUI_REVISION, ReleaseError, executable_names, hash_stream, release_bundle,
    tui_executable_names,
)
from release_build import native_identity
from release_diagnostics import smoke_diagnostics


def smoke_command(executable, *arguments, cwd=None, env=None):
    result = subprocess.run([executable, *arguments], cwd=cwd, env=env, capture_output=True,
                            check=False, encoding="utf-8", timeout=30)
    if result.returncode:
        raise ReleaseError(f"native release smoke failed for {executable.name} {arguments[0]}: {result.stderr.strip()}")
    return result.stdout


def tui_forwarding_probe(command, *, cwd, env, timeout=30):
    with (
        tempfile.TemporaryFile(mode="w+", encoding="utf-8") as stderr,
        subprocess.Popen(command, cwd=cwd, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                         stderr=stderr, start_new_session=(os.name == "posix")) as process,
    ):
        try:
            status = process.wait(timeout=timeout)
        except (subprocess.TimeoutExpired, KeyboardInterrupt) as error:
            try:
                if os.name == "nt":
                    if process.poll() is None:
                        taskkill = Path(os.environ["SystemRoot"]) / "System32/taskkill.exe"
                        subprocess.run([taskkill, "/PID", str(process.pid), "/T", "/F"],
                                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=10, check=True)
                else:
                    try:
                        os.killpg(process.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
            finally:
                if process.poll() is None:
                    process.kill()
                process.wait()
            if isinstance(error, KeyboardInterrupt):
                raise
            raise ReleaseError("packaged codeagent timed out while forwarding the session argument") from error
        stderr.seek(0)
        return status, stderr.read()


def native_smoke(snapshot, manifest, plugin_package=None):
    target = manifest["target"]
    if target != native_identity()[1]:
        raise ReleaseError("native smoke requires the release to match this host")
    if TUI_REVISION in manifest:
        if plugin_package is not None:
            raise ReleaseError("plugin installation requires a Core release")
        smoke_tui(snapshot, manifest)
        return
    with tempfile.TemporaryDirectory(prefix="codeagent-release-") as directory, release_bundle(snapshot) as bundle:
        root = Path(directory).resolve()
        binaries = executable_names(target, with_update_tools=True) & manifest["files"].keys()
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


def smoke_tui(snapshot, manifest):
    entry, tui = tui_executable_names(manifest["target"])
    with tempfile.TemporaryDirectory(prefix="codeagent-tui-release-") as directory, release_bundle(snapshot) as bundle:
        root = Path(directory).resolve()
        for name in (entry, tui):
            path = root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            with bundle.open(name) as source, path.open("xb") as destination:
                digest = hash_stream(source, MAX_ASSET, destination)
            if digest != manifest["files"][name]:
                raise ReleaseError("native TUI smoke executable checksum mismatch")
            path.chmod(0o755)
        environment = {name: value for name, value in os.environ.items()
                       if name.upper() != "CODEAGENT_TUI_EXECUTABLE"}
        environment["CODEAGENT3_TUI_LOG_ENABLED"] = "0"
        version = smoke_command(root / entry, "--version", cwd=root, env=environment)
        if version.strip() != f'{manifest["version"]} (CodeAgent)':
            raise ReleaseError("invalid version from the packaged codeagent command")
        if not smoke_command(root / tui, "--version", cwd=root, env=environment).startswith("codeagent-tui "):
            raise ReleaseError("invalid version from the packaged TUI")
        # --sessions predates the session aliases and is parsed before terminal setup.
        status, diagnostic = tui_forwarding_probe([root / entry, "--sessions"], cwd=root, env=environment)
        if status != 2 or not any(
            f"codeagent-tui: launch argument 1: {flag} requires a value" in diagnostic
            for flag in ("--sessions", "--session-id")
        ):
            raise ReleaseError("packaged codeagent did not forward the session argument to its installed TUI")
        # Check the product alias on the packaged TUI before it enters the terminal.
        result = subprocess.run([root / tui, "--session-id"], cwd=root, env=environment,
                                capture_output=True, encoding="utf-8", timeout=30)
        if (result.returncode <= 0
                or "codeagent-tui: launch argument 1: --session-id requires a value" not in result.stderr):
            raise ReleaseError("packaged codeagent-tui does not support the --session-id launch option")
