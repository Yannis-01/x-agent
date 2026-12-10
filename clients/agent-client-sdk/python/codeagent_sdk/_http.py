"""Wire conversions shared by the generated v1 and v2 operations."""

import json
import re
from http import HTTPStatus
from urllib.parse import quote

from .types import UNSET


def path_segment(value: str) -> str:
    if value in (".", ".."):
        return value.replace(".", "%2E")
    return quote(value, safe="")


def response_status(code: int) -> HTTPStatus | int:
    try:
        return HTTPStatus(code)
    except ValueError:
        return code


def _query_pairs(query):
    """Encode objects as deepObject fields and arrays as repeated keys."""
    pairs = []
    for name, value in (query or {}).items():
        if isinstance(value, dict):
            fields = ((f"{name}[{key}]", item) for key, item in value.items())
        elif isinstance(value, (list, tuple)):
            fields = ((name, item) for item in value)
        else:
            fields = [(name, value)]
        for key, item in fields:
            if item is None:
                continue
            if not isinstance(item, (str, int, float)):
                raise ValueError(f"Expected a scalar query parameter for {key}")
            pairs.append((key, item))
    return pairs


def operation_request(operation_id, descriptor, path, query, body):
    """Build a version-relative request from a host operation descriptor."""

    method, template = descriptor
    if (
        method not in {"GET", "POST", "PUT", "PATCH", "DELETE", "HEAD"}
        or not template.startswith("/")
        or template.startswith("//")
        or any(c in template for c in "?#%\\")
        or any(s in {".", ".."} for s in template.split("/"))
    ):
        raise ValueError("Invalid operation route")

    def segment(match):
        value = (path or {}).get(match.group(1))
        if not isinstance(value, (str, int, float)) or str(value) in {"", ".", ".."}:
            raise ValueError(f"Invalid path parameter {match.group(1)}")
        return path_segment(
            str(value).lower() if isinstance(value, bool) else str(value)
        )

    request = {
        "method": method,
        "url": re.sub(r"\{([^{}]+)\}", segment, template),
        "params": _query_pairs(query),
        "headers": {"x-codeagent-operation-id": path_segment(operation_id)},
    }
    if body is not UNSET:
        request["content"] = json.dumps(body).encode()
        request["headers"]["Content-Type"] = "application/json"
    return request
