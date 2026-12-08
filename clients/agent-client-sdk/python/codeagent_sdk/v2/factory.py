from typing import Any

from ..factory import _create
from .client import AuthenticatedClient


def create_client(
    base_url: str,
    token: str,
    app_id: str,
    api_key: str,
    directory: str | None = None,
    **kwargs: Any,
) -> AuthenticatedClient:
    return _create("v2", base_url, token, app_id, api_key, directory, kwargs)
