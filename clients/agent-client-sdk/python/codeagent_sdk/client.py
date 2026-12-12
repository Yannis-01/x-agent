"""HTTP clients shared by the v1 and v2 generated bindings."""

import inspect
import ssl
from contextlib import AsyncExitStack
from typing import Any, TypeVar

import httpx
from attrs import define, evolve, field


from ._http import operation_request, path_segment
from .types import UNSET


_ClientT = TypeVar("_ClientT", bound="Client")


def _operation_url(operation_id: str) -> str:
    if operation_id in {"", ".", ".."}:
        raise ValueError("Invalid operation ID")
    return "/sdk/operations/" + path_segment(operation_id)


def _async_hook(hook):
    async def run(value):
        result = hook(value)
        if inspect.isawaitable(result):
            await result

    return run


@define(kw_only=True)
class Client:
    base_url: str
    cookies: dict[str, str] = field(factory=dict)
    headers: dict[str, str] = field(factory=dict)
    timeout: httpx.Timeout | None = None
    verify_ssl: str | bool | ssl.SSLContext = True
    follow_redirects: bool = False
    httpx_args: dict[str, Any] = field(factory=dict)
    raise_on_unexpected_status: bool = False
    _directory: str | None = field(default=None, repr=False)
    _client: httpx.Client | None = field(default=None, init=False, repr=False)
    _pending_sync_close: httpx.Client | None = field(
        default=None, init=False, repr=False
    )
    _owns_client: bool = field(default=False, init=False, repr=False)
    _async_scopes: int = field(default=0, init=False, repr=False)
    _sync_scopes: int = field(default=0, init=False, repr=False)
    _async_client: httpx.AsyncClient | None = field(
        default=None, init=False, repr=False
    )

    _owned_async_client: httpx.AsyncClient | None = field(
        default=None, init=False, repr=False
    )

    def call(self, operation_id: str, *, path=None, query=None, body=UNSET):
        """Resolve a versioned operation and return its decoded JSON response."""
        http = self.get_httpx_client()
        descriptor = http.get(_operation_url(operation_id)).raise_for_status().json()
        response = http.request(**operation_request(operation_id, descriptor, path, query, body))
        response.raise_for_status()
        return response.json() if response.content else None

    async def call_async(self, operation_id: str, *, path=None, query=None, body=UNSET):
        """Asynchronously resolve and call a versioned JSON operation."""
        http = self.get_async_httpx_client()
        lookup = await http.get(_operation_url(operation_id))
        descriptor = lookup.raise_for_status().json()
        response = await http.request(
            **operation_request(operation_id, descriptor, path, query, body)
        )
        response.raise_for_status()
        return response.json() if response.content else None

    def with_headers(self: _ClientT, headers: dict[str, str]) -> _ClientT:
        merged = httpx.Headers(self.headers)
        merged.update(headers)
        return evolve(self, headers=dict(merged))

    def with_cookies(self: _ClientT, cookies: dict[str, str]) -> _ClientT:
        return evolve(self, cookies={**self.cookies, **cookies})

    def with_timeout(self: _ClientT, timeout: httpx.Timeout) -> _ClientT:
        return evolve(self, timeout=timeout)

    def set_httpx_client(self: _ClientT, client: httpx.Client) -> _ClientT:
        if self._client is client:
            return self
        if self._client is not None and (
            self._owns_client or self._pending_sync_close is self._client
        ):
            self._client.close()
        self._pending_sync_close = None
        self._owns_client = False
        self._client = client
        return self

    def set_async_httpx_client(
        self: _ClientT, async_client: httpx.AsyncClient
    ) -> _ClientT:
        self._async_client = async_client
        return self

    def _inject_directory(self, request: httpx.Request) -> None:
        base = httpx.URL(self.base_url)
        url = request.url
        if (
            (base.scheme, base.raw_host, base.port)
            == (url.scheme, url.raw_host, url.port)
            and self._directory
            and "directory" not in request.url.params
            and "workspace" not in request.url.params
            and "x-codeagent-directory" not in request.headers
            and "x-opencode-directory" not in request.headers
        ):
            request.url = request.url.copy_merge_params({"directory": self._directory})

    async def _async_directory(self, request: httpx.Request) -> None:
        self._inject_directory(request)

    def _options(self, asynchronous: bool) -> dict[str, Any]:
        options = dict(self.httpx_args)
        headers = httpx.Headers(self.headers)
        if isinstance(self, AuthenticatedClient):
            headers[self.auth_header_name] = (
                f"{self.prefix} {self.token}" if self.prefix else self.token
            )
        hooks = {}
        for event, callbacks in (options.get("event_hooks") or {}).items():
            if asynchronous:
                hooks[event] = [_async_hook(callback) for callback in callbacks]
            else:
                hooks[event] = [
                    callback
                    for callback in callbacks
                    if not inspect.iscoroutinefunction(callback)
                    and not inspect.iscoroutinefunction(
                        getattr(callback, "__call__", None)
                    )
                ]
        if self._directory:
            hooks.setdefault("request", []).append(
                self._async_directory if asynchronous else self._inject_directory
            )
        options["event_hooks"] = hooks
        return dict(
            base_url=self.base_url,
            cookies=self.cookies,
            headers=headers,
            timeout=self.timeout,
            verify=self.verify_ssl,
            follow_redirects=self.follow_redirects,
            **options,
        )

    def get_httpx_client(self) -> httpx.Client:
        if self._client is None:
            self._client = httpx.Client(**self._options(False))
            self._owns_client = True
        return self._client

    def get_async_httpx_client(self) -> httpx.AsyncClient:
        if self._async_client is None:
            self._async_client = httpx.AsyncClient(**self._options(True))
            self._owned_async_client = self._async_client
        return self._async_client

    def __enter__(self: _ClientT) -> _ClientT:
        self.get_httpx_client()
        self._sync_scopes += 1
        return self

    def __exit__(self, *exc):
        self._sync_scopes -= 1
        if not self._sync_scopes:
            if self._async_scopes:
                self._pending_sync_close = self._client
            else:
                self.get_httpx_client().close()

    async def __aenter__(self: _ClientT) -> _ClientT:
        self.get_async_httpx_client()
        self._async_scopes += 1
        return self

    async def __aexit__(self, *exc):
        self._async_scopes -= 1
        if self._async_scopes:
            return
        active = self.get_async_httpx_client()
        async with AsyncExitStack() as cleanup:
            if (
                not self._sync_scopes
                and self._client is not None
                and (self._owns_client or self._pending_sync_close is self._client)
            ):
                self._pending_sync_close = None
                cleanup.callback(self._client.close)
            if (
                self._owned_async_client is not None
                and self._owned_async_client is not active
            ):
                cleanup.push_async_callback(self._owned_async_client.aclose)
            cleanup.push_async_callback(active.aclose)
        self._owned_async_client = None


@define(kw_only=True)
class AuthenticatedClient(Client):
    token: str = field(repr=False)
    prefix: str = "Bearer"
    auth_header_name: str = "Authorization"
