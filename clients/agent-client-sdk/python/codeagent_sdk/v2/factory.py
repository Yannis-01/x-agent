from typing import Any

import httpx

from ..factory import _create
from .client import AuthenticatedClient


def create_client(
    base_url: str,
    token: str,
    app_id: str = "",
    api_key: str = "",
    directory: str | None = None,
    *,
    admission_timeout: float | httpx.Timeout | None = None,
    **kwargs: Any,
) -> AuthenticatedClient:
    return _create(
        "v2", base_url, token, app_id, api_key, directory, admission_timeout, kwargs
    )
