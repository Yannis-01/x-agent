from importlib import metadata
from typing import Any

import httpx

from .client import AuthenticatedClient


def _sdk_version() -> str | None:
    try:
        return metadata.version("codeagent3")
    except metadata.PackageNotFoundError:
        return None


def _create(
    api: str,
    base_url: str,
    token: str,
    app_id: str,
    api_key: str,
    directory: str | None,
    admission_timeout: float | httpx.Timeout | None,
    kwargs: dict[str, Any],
) -> AuthenticatedClient:
    if not app_id or not api_key:
        raise ValueError(
            "appId and apiKey are required. Provide them either when creating the server or when calling server.client({ appId, apiKey })"
        )
    base = base_url.rstrip("/")
    if not base.endswith(f"/api/{api}"):
        base += f"/api/{api}"
    headers = httpx.Headers(kwargs.pop("headers", {}))
    headers.update(
        {
            "x-app-id": app_id,
            "User-Agent": f"codeagent-sdk/{_sdk_version() or 'unknown'}",
        }
    )
    client = AuthenticatedClient(
        base_url=base, token=token, headers=dict(headers), directory=directory, **kwargs
    )
    if admission_timeout is None:
        admission_timeout = client.timeout if client.timeout is not None else 5.0
    http = client.get_httpx_client()
    try:
        response = http.post(
            "auth/validate",
            json={"appId": app_id, "apiKey": api_key},
            follow_redirects=False,
            timeout=admission_timeout,
        )
        if not response.is_success:
            raise ValueError(
                f"SDK credential validation returned HTTP {response.status_code}"
            )
        result = response.json()
        if not isinstance(result, dict) or result.get("success") is not True:
            raise ValueError(
                result.get("message")
                if isinstance(result, dict)
                else "Invalid credential validation response"
            )
    except BaseException:
        http.close()
        raise
    return client


def create_client(
    base_url: str,
    token: str,
    app_id: str,
    api_key: str,
    directory: str | None = None,
    *,
    admission_timeout: float | httpx.Timeout | None = None,
    **kwargs: Any,
) -> AuthenticatedClient:
    return _create(
        "v1", base_url, token, app_id, api_key, directory, admission_timeout, kwargs
    )
