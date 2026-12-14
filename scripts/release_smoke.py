"""使用已认证的发行快照验证本机构建和服务定义。"""

import json
import os
import shutil
import signal
import subprocess
import tempfile
import threading
import time
from contextlib import contextmanager
from pathlib import Path

from release_assets import (
    MAX_ASSET, TUI_REVISION, ReleaseError, core_executable_name, executable_names, hash_stream, release_bundle,
    tui_executable_names,
)
from release_build import native_identity
from release_diagnostics import diagnostic_environment, smoke_diagnostics


def smoke_command(executable, *arguments, cwd=None, env=None):
    result = subprocess.run([executable, *arguments], cwd=cwd, env=env, capture_output=True,
                            check=False, encoding="utf-8", timeout=30)
    if result.returncode:
        action = arguments[0] if arguments else "(no arguments)"
        raise ReleaseError(f"native release smoke failed for {executable.name} {action}: {result.stderr.strip()}")
    return result.stdout


@contextmanager
def tui_probe_termination():
    requested = False

    def terminate(_signum, _frame):
        # Defer cancellation until Popen has returned the process group we need to stop.
        nonlocal requested
        requested = True

    if os.name != "posix" or threading.current_thread() is not threading.main_thread():
        yield None
        return
    previous = signal.signal(signal.SIGTERM, terminate)
    try:
        yield lambda: requested
    finally:
        signal.signal(signal.SIGTERM, previous)
        if requested:
            raise SystemExit(128 + signal.SIGTERM)


def wait_for_tui_probe(process, timeout, termination_requested):
    if termination_requested is None:
        return process.wait(timeout=timeout)
    deadline = time.monotonic() + timeout
    while not termination_requested():
        remaining = max(0, deadline - time.monotonic())
        try:
            status = process.wait(timeout=min(0.1, remaining))
        except subprocess.TimeoutExpired:
            if remaining == 0:
                raise
        else:
            if not termination_requested():
                return status
    raise SystemExit(128 + signal.SIGTERM)


def tui_forwarding_probe(command, *, cwd, env, timeout=30):
    with (
        tui_probe_termination() as termination_requested,
        tempfile.TemporaryFile(mode="w+", encoding="utf-8") as stderr,
        subprocess.Popen(command, cwd=cwd, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                         stderr=stderr, start_new_session=(os.name == "posix")) as process,
    ):
        try:
            status = wait_for_tui_probe(process, timeout, termination_requested)
        except (subprocess.TimeoutExpired, KeyboardInterrupt, SystemExit) as error:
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
            if not isinstance(error, subprocess.TimeoutExpired):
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
        version = manifest["format_version"]
        core = core_executable_name(manifest)
        tools = (executable_names(target, with_update_tools=True, format_version=version)
                 - executable_names(target, format_version=version))
        binaries = {core} | (tools & manifest["files"].keys())
        environment = diagnostic_environment()
        for name in sorted(binaries):
            binary = root / Path(name).name
            with bundle.open(name) as source, binary.open("xb") as output:
                shutil.copyfileobj(source, output)
            with binary.open("rb") as source:
                if hash_stream(source, MAX_ASSET) != manifest["files"][name]:
                    raise ReleaseError("native smoke executable checksum mismatch")
            binary.chmod(0o700)
            help_text = smoke_command(binary, "--help", env=environment)
            if binary.stem not in help_text:
                raise ReleaseError(f"invalid help output from {binary.name}")
            if version == 2 and name == core and smoke_command(binary, env=environment) != help_text:
                raise ReleaseError("bare Core launch did not display the command help")
        suffix = ".exe" if target.endswith("-windows-msvc") else ""
        server = root / Path(core).name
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
        smoke_diagnostics(server, root, manifest["version"])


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
                       if name.upper() not in {"CODEAGENT_TUI_EXECUTABLE", "CODEAGENT3_SETTINGS_DIR",
                                               "CODEAGENT3_FLAG_SETTINGS_PATH"}}
        environment["CODEAGENT3_TUI_LOG_ENABLED"] = "0"
        environment["CODEAGENT3_CONFIG_DIR"] = str(root / "config")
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
        # UUID validation distinguishes the new session-creation option from the older resume alias.
        status, diagnostic = tui_forwarding_probe([root / tui, "--session-id", "invalid"],
                                                  cwd=root, env=environment)
        if status <= 0 or "codeagent-tui: launch argument 1: invalid value for --session-id" not in diagnostic:
            raise ReleaseError("packaged codeagent-tui does not validate --session-id as a UUID")
        status, diagnostic = tui_forwarding_probe([root / entry, "--output-format", "invalid", "probe"],
                                                  cwd=root, env=environment)
        if status != 2 or "codeagent-tui: launch argument 1: invalid value for --output-format" not in diagnostic:
            raise ReleaseError("packaged codeagent did not forward the output format to its installed TUI")
