"""Wire conversions shared by the generated v1 and v2 operations."""

from http import HTTPStatus
from urllib.parse import quote


def path_segment(value: str) -> str:
    if value in (".", ".."):
        return value.replace(".", "%2E")
    return quote(value, safe="")


def response_status(code: int) -> HTTPStatus | int:
    try:
        return HTTPStatus(code)
    except ValueError:
        return code
