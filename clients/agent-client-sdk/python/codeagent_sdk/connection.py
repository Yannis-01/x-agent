"""Connect a v2 client without transferring ownership of a shared process."""

import asyncio
import ipaddress
import json
import os
import re
import subprocess
import sys
import tempfile
import threading
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Literal

import httpx

from .client import AuthenticatedClient
from .factory import _create
from .server import CodeAgentServer, _binary, create_code_agent_server


def _root(path: str | os.PathLike[str] | None) -> Path:
    if path is None:
        path = os.environ.get("CODEAGENT3_CONFIG_DIR")
    if path is None:
        if sys.platform == "win32":
            parent = Path(os.environ["LOCALAPPDATA"])
        elif sys.platform == "darwin":
            parent = Path.home() / "Library/Application Support"
        else:
            parent = Path(
                os.environ.get("XDG_DATA_HOME") or Path.home() / ".local/share"
            )
        path = parent / "codeagent/resident"
    root = Path(path)
    if not root.is_absolute():
        raise ValueError("config_dir must be absolute")
    return root


@dataclass(frozen=True)
class _Grant:
    origin: httpx.URL
    instance: str
    token: str = field(repr=False)
    expiry: int


def _discover(binary: Path, root: Path, *, refresh: bool) -> _Grant:
    command = "resident-refresh" if refresh else "resident-connect"
    reply = subprocess.run(
        [str(binary), command, "--data-dir", str(root)],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        timeout=10 if refresh else 40,
    )
    if reply.returncode == 0 and len(reply.stdout) <= 4096:
        try:
            data = json.loads(reply.stdout)
            if type(data["protocol"]) is not int or data["protocol"] != 1:
                raise ValueError
            address = data["address"]
            host, port = address.rsplit(":", 1)
            ip = ipaddress.ip_address(host.removeprefix("[").removesuffix("]"))
            if not ip.is_loopback or not 0 < int(port) <= 65535:
                raise ValueError
            authority = f"[{ip}]" if ip.version == 6 else str(ip)
            if address != f"{authority}:{int(port)}":
                raise ValueError
            if not all(
                re.fullmatch("[0-9a-fA-F]{64}", data[k])
                for k in ("instance_id", "token")
            ):
                raise ValueError
            if type(data["expiry"]) is not int or data["expiry"] <= time.time():
                raise ValueError
            return _Grant(
                httpx.URL("http://" + address),
                data["instance_id"],
                data["token"],
                data["expiry"],
            )
        except (AttributeError, TypeError, ValueError, KeyError):
            pass
    raise RuntimeError("Shared host discovery failed")


class _SharedAuth(httpx.Auth):
    def __init__(self, binary: Path, root: Path):
        self.binary, self.root = binary, root
        self.grant = _discover(binary, root, refresh=False)
        self.lock = threading.Lock()

    def _authorize(self, request: httpx.Request) -> None:
        with self.lock:
            g = self.grant
            if request.url.copy_with(path="", query=None, fragment=None) != g.origin:
                raise RuntimeError("Shared host origin changed")
            if g.expiry <= time.time() + 5:
                fresh = _discover(self.binary, self.root, refresh=True)
                if fresh.origin != g.origin or fresh.instance != g.instance:
                    raise RuntimeError("Shared host restarted; reconnect explicitly")
                self.grant = fresh
            request.headers["Authorization"] = "Bearer " + self.grant.token

    def sync_auth_flow(self, request):
        self._authorize(request)
        yield request

    async def async_auth_flow(self, request):
        await asyncio.to_thread(self._authorize, request)
        yield request


@dataclass
class Connection:
    client: AuthenticatedClient
    _child: CodeAgentServer | None = field(default=None, repr=False)

    def close(self) -> None:
        pool = self.client._async_client
        if pool is not None and not pool.is_closed:
            raise RuntimeError("Use await connection.aclose() on the async client's event loop")
        try:
            self.client.get_httpx_client().close()
        finally:
            if self._child is not None:
                self._child.close()

    async def aclose(self) -> None:
        try:
            if self.client._async_client is not None:
                await self.client._async_client.aclose()
        finally:
            await asyncio.to_thread(self.close)


def connect(
    *,
    app_id: str,
    api_key: str | None = None,
    mode: Literal["shared", "standalone", "attach"] = "shared",
    config_dir: str | os.PathLike[str] | None = None,
    binary_path: str | os.PathLike[str] | None = None,
    directory: str | None = None,
    base_url: str | None = None,
    token: str | None = None,
) -> Connection:
    """Open a shared v2 client by default. Only standalone owns a child."""
    if not app_id or (api_key is not None and not api_key):
        raise ValueError("app_id and any supplied api_key must be nonempty")
    if mode == "attach":
        if (
            not api_key
            or not base_url
            or not token
            or binary_path is not None
            or config_dir is not None
        ):
            raise ValueError("attach requires only a remote endpoint and credentials")
        return Connection(
            _create(
                "v2",
                base_url,
                token,
                app_id,
                api_key,
                directory,
                None,
                {"httpx_args": {"trust_env": False}},
            )
        )
    if (
        base_url is not None
        or token is not None
        or mode not in ("shared", "standalone")
    ):
        raise ValueError("Use attach for an explicit endpoint")
    root = _root(config_dir)
    binary = _binary(binary_path, os.environ)
    if mode == "standalone":
        root.mkdir(mode=0o700, parents=True, exist_ok=True)
        runs = root / "runs"
        runs.mkdir(mode=0o700, parents=True, exist_ok=True)
        server = create_code_agent_server(
            config_dir=tempfile.mkdtemp(dir=runs, prefix="sdk-"),
            binary_path=binary,
            cwd=directory or os.getcwd(),
            app_id=app_id,
            api_key=api_key or "",
        )
        try:
            client = _local_client(server.url, server.token, app_id, api_key, directory)
            return Connection(client, server)
        except BaseException:
            server.close()
            raise
    auth = _SharedAuth(binary, root)
    return Connection(
        _local_client(str(auth.grant.origin), "", app_id, api_key, directory, auth)
    )


def _local_client(
    base_url: str,
    token: str,
    app_id: str,
    api_key: str | None,
    directory: str | None,
    auth: _SharedAuth | None = None,
) -> AuthenticatedClient:
    # Only the local launcher can supply this credential. Caller-provided URLs
    # must go through the existing SDK admission flow in attach mode.
    options = {"trust_env": False}
    if auth is not None:
        options["auth"] = auth
    headers = {"x-app-id": app_id}
    if token:
        headers["Authorization"] = "Bearer " + token
    with httpx.Client(
        base_url=base_url, headers=headers, timeout=10, **options
    ) as probe:
        hello = probe.post("/api/v1/host/handshake", json={"protocol_range": "v1.0"})
        if hello.status_code in (404, 405):
            if not probe.get("/api/v2/global/health").is_success:
                raise RuntimeError("Legacy host is not ready")
        elif (
            hello.status_code != 200
            or hello.json().get("negotiated_protocol") != "v1.0"
        ):
            raise RuntimeError("Incompatible local host")
    if api_key is not None:
        return _create(
            "v2",
            base_url,
            token,
            app_id,
            api_key,
            directory,
            None,
            {"httpx_args": options},
        )
    return AuthenticatedClient(
        base_url=base_url.rstrip("/") + "/api/v2",
        token=token,
        headers={"x-app-id": app_id},
        directory=directory,
        httpx_args=options,
    )
