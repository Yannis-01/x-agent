"""Launch and own a private Core process."""

import atexit
import json
import math
import os
import platform
import signal
import time
import subprocess
import sys
import threading
import warnings
from collections.abc import Mapping
from concurrent.futures import Future, TimeoutError as FutureTimeout
from dataclasses import dataclass, field
from importlib import metadata
from pathlib import Path
from typing import Literal

import httpx

from .client import AuthenticatedClient
from .factory import _sdk_version, create_client

ApiVersion = Literal["v1", "v2"]


def _binary(explicit, env):
    machine = platform.machine().lower()
    key = {
        ("linux", "x86_64"): "linux-x64",
        ("linux", "aarch64"): "linux-arm64",
        ("win32", "amd64"): "win32-x64",
        ("win32", "x86_64"): "win32-x64",
    }.get((sys.platform, machine))
    relative = Path("codeagent_sdk/bin") / (
        "codeagentcli.exe" if os.name == "nt" else "codeagentcli"
    )
    candidates = []
    if key:
        package = "codeagent3-runtime-" + key
        try:
            runtime = metadata.distribution(package)
        except metadata.PackageNotFoundError:
            pass
        else:
            candidates.append(Path(runtime.locate_file(relative)))
            sdk_version = _sdk_version()
            if sdk_version and runtime.version and sdk_version != runtime.version:
                warnings.warn(
                    f"[codeagent3] Version mismatch: SDK v{sdk_version} vs runtime v{runtime.version} ({package}). Consider aligning versions.",
                    stacklevel=3,
                )
    override = explicit if explicit is not None else env.get("CODEAGENT_BINARY_PATH")
    if override is not None:
        candidates = [Path(override)]
    else:
        candidates.append(Path(__file__).resolve().parents[1] / relative)
    for path in candidates:
        if path.is_file():
            return path.resolve()
    attempted = ", ".join(str(path.absolute()) for path in candidates)
    raise FileNotFoundError(
        f"Core executable not found at {attempted}. "
        "Set CODEAGENT_BINARY_PATH to a Core executable, install the matching "
        f"codeagent3 runtime wheel, or check the bundled executable at {relative.as_posix()}"
    )


def _stop(process, *, process_group=False):
    if process_group:
        # start_new_session makes the child PID the process group ID.
        try:
            deadline = time.monotonic() + 5
            pending_signal = signal.SIGTERM
            while time.monotonic() < deadline:
                process.poll()  # Reap the leader even if descendants remain.
                try:
                    os.killpg(process.pid, pending_signal)
                    pending_signal = 0  # Probe the group during the grace period.
                except PermissionError:
                    # Darwin can return EPERM while the last member is exiting.
                    pass
                time.sleep(0.05)
            os.killpg(process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        process.wait(5)
        return
    if process.poll() is not None:
        return
    if os.name == "nt":
        subprocess.run(
            ["taskkill", "/pid", str(process.pid), "/T", "/F"], capture_output=True
        )
    else:
        process.terminate()
    try:
        process.wait(5)
    except subprocess.TimeoutExpired:
        process.kill()
        process.wait(5)


@dataclass
class CodeAgentServer:
    url: str
    token: str = field(repr=False)
    config_dir: str
    process: subprocess.Popen[str] = field(repr=False)
    _app_id: str = field(default="", repr=False)
    _api_key: str = field(default="", repr=False)
    _owns_group: bool = field(default=False, init=False, repr=False, compare=False)
    _closed: bool = field(default=False, init=False, repr=False, compare=False)
    _lock: threading.Lock = field(
        default_factory=threading.Lock, init=False, repr=False, compare=False
    )

    @property
    def base_url(self) -> str:
        return self.url

    @property
    def pid(self) -> int:
        return self.process.pid

    def client(
        self,
        version: ApiVersion = "v1",
        *,
        app_id: str | None = None,
        api_key: str | None = None,
        admission_timeout: float | httpx.Timeout | None = None,
    ) -> AuthenticatedClient:
        if version not in ("v1", "v2"):
            raise ValueError("version must be v1 or v2")
        from .v2 import create_client as create_v2

        return (create_client if version == "v1" else create_v2)(
            self.url,
            self.token,
            self._app_id if app_id is None else app_id,
            self._api_key if api_key is None else api_key,
            admission_timeout=admission_timeout,
        )

    def close(self) -> None:
        with self._lock:
            if self._closed:
                return
            _stop(self.process, process_group=self._owns_group)
            self._closed = True
            atexit.unregister(self.close)


@dataclass
class CodeAgentApp:
    client: AuthenticatedClient
    server: CodeAgentServer


def _read_stdout(pipe, ready):
    try:
        with pipe:
            for line in pipe:
                try:
                    data = json.loads(line)
                except ValueError:
                    continue
                if (
                    not isinstance(data, dict)
                    or data.get("type") != "codeagent.server.ready"
                ):
                    continue
                auth = data.get("auth")
                token = auth.get("token") if isinstance(auth, dict) else None
                url = data.get("base_url")
                if (
                    not isinstance(url, str)
                    or not url.strip()
                    or not isinstance(token, str)
                    or not token.strip()
                ):
                    raise ValueError(
                        "Invalid Core ready message: missing base_url or token"
                    )
                ready.set_result((url, token))
                while pipe.read(65536):
                    pass
                break
    except Exception as error:
        if not ready.done():
            ready.set_exception(error)
    finally:
        if not ready.done():
            ready.set_exception(RuntimeError("Core exited before ready"))


def create_code_agent_server(
    *,
    cwd: str | os.PathLike[str],
    config_dir: str | os.PathLike[str],
    binary_path: str | os.PathLike[str] | None = None,
    binary_args: list[str] | None = None,
    env: Mapping[str, str | None] | None = None,
    host: str = "127.0.0.1",
    port: int = 0,
    timeout: float = 20,
    app_id: str = "",
    api_key: str = "",
    skip_safe_check: bool = False,
) -> CodeAgentServer:
    if not math.isfinite(timeout) or timeout <= 0:
        raise ValueError("timeout must be finite and positive")
    child_env = os.environ.copy()
    for name, value in (env or {}).items():
        if value is None:
            child_env.pop(name, None)
        else:
            child_env[name] = value
    binary = _binary(binary_path, child_env)
    configured_ca = Path(child_env.get("NODE_EXTRA_CA_CERTS", ""))
    if configured_ca.is_file():
        child_env["NODE_EXTRA_CA_CERTS"] = str(configured_ca.resolve())
    else:
        for parent in (binary.parent, binary.parent.parent):
            cert = parent / "custom/cert.pem"
            if cert.is_file():
                child_env["NODE_EXTRA_CA_CERTS"] = str(cert)
                break
    config = str(Path(config_dir).resolve())
    args = [
        str(binary),
        *(binary_args or []),
        "serve",
        "--host",
        host,
        "--port",
        str(port),
        "--config-dir",
        config,
    ]
    if skip_safe_check:
        args.append("--skip-safe-check")
    process = subprocess.Popen(
        args,
        cwd=cwd,
        start_new_session=os.name == "posix",
        env=child_env,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    ready = Future()
    diagnostics = []
    started = threading.Event()

    def drain_stderr():
        with process.stderr as pipe:
            while chunk := pipe.buffer.read1(65536):
                if not started.is_set():
                    diagnostics.append(chunk)

    stderr = threading.Thread(target=drain_stderr, daemon=True)
    try:
        stderr.start()
        threading.Thread(
            target=_read_stdout, args=(process.stdout, ready), daemon=True
        ).start()
        url, token = ready.result(timeout=timeout)
        started.set()
        diagnostics.clear()
        server = CodeAgentServer(url, token, config, process, app_id, api_key)
        server._owns_group = os.name == "posix"
        atexit.register(server.close)
        return server
    except BaseException as error:
        _stop(process, process_group=os.name == "posix")
        if stderr.ident is not None:
            stderr.join(timeout=1)
        if isinstance(error, (FutureTimeout, ValueError, RuntimeError)):
            message = (
                "Core readiness timed out"
                if isinstance(error, FutureTimeout)
                else str(error)
            )
            detail = b"".join(diagnostics).decode("utf-8", "replace").strip()
            exception = (
                TimeoutError if isinstance(error, FutureTimeout) else type(error)
            )
            raise exception(f"{message}\n{detail}".rstrip()) from error
        raise


def create_code_agent(
    *,
    version: ApiVersion = "v1",
    app_id: str = "",
    api_key: str = "",
    admission_timeout: float | httpx.Timeout | None = None,
    **options,
) -> CodeAgentApp:
    server = create_code_agent_server(app_id=app_id, api_key=api_key, **options)
    try:
        return CodeAgentApp(
            server.client(version, admission_timeout=admission_timeout), server
        )
    except BaseException:
        server.close()
        raise
