"""Streaming variants of the generated SSE operations."""

import asyncio
import json
import re
import time
from contextlib import aclosing, closing
from dataclasses import dataclass
from typing import Any

import httpx


_RETRYABLE_STATUS = {408, 429, 500, 502, 503, 504}
_LINE_END = re.compile(rb"\r\n|[\r\n]")


@dataclass(frozen=True)
class Frame:
    event: str
    data: Any
    id: str


class Parser:
    def __init__(self, cursor, retry_base):
        self.cursor = cursor
        self.block_id = cursor
        self.retry_base = retry_base
        self.event = ""
        self.lines = []

        self.pending = bytearray()
        self.after_cr = False
        self.first_line = True

    def frames(self, chunk):
        if not chunk:
            return
        start = int(self.after_cr and chunk.startswith(b"\n"))
        self.after_cr = chunk.endswith(b"\r")
        for ending in _LINE_END.finditer(chunk, start):
            self.pending.extend(chunk[start : ending.start()])
            frame = self.end_line()
            if frame is not None:
                yield frame
            start = ending.end()
        self.pending.extend(chunk[start:])

    def end_line(self):
        line = self.pending.decode(
            "utf-8-sig" if self.first_line else "utf-8", errors="replace"
        )
        self.first_line = False
        self.pending.clear()
        return self.feed(line)

    def feed(self, line):
        if line:
            field, _, value = line.partition(":")
            value = value.removeprefix(" ")
            if field == "data":
                self.lines.append(value)
            elif field == "event":
                self.event = value
            elif field == "id" and "\0" not in value:
                self.block_id = value
            elif field == "retry" and value.isascii() and value.isdecimal():
                digits = value.lstrip("0")
                self.retry_base = (
                    30 if len(digits) > 5 else min(int(digits or "0") / 1000, 30)
                )
            return None
        self.cursor = self.block_id
        frame = None
        if self.lines:
            data = "\n".join(self.lines)
            try:
                data = json.loads(data)
            except ValueError:
                pass
            frame = Frame(self.event or "message", data, self.cursor or "")
        self.event = ""
        self.lines.clear()
        return frame


def _request(http, options, cursor):
    headers = {b"Accept": b"text/event-stream"}
    if cursor:
        headers[b"Last-Event-ID"] = cursor.encode("utf-8")
    request = http.build_request(**options, headers=headers)
    if cursor == "":
        request.headers.pop("Last-Event-ID", None)
    return request


def streams(request_options):
    def stream(*, client, max_retries=None, **parameters):
        """Yield SSE frames and reconnect after EOF or a transport failure."""
        options = request_options(**parameters)
        cursor, retries, retry_base = None, 0, 3
        while True:
            parser = Parser(cursor, retry_base)
            try:
                http = client.get_httpx_client()
                with closing(
                    http.send(_request(http, options, cursor), stream=True)
                ) as response:
                    response.raise_for_status()
                    for chunk in response.iter_bytes():
                        yield from parser.frames(chunk)
            except httpx.HTTPStatusError as error:
                if error.response.status_code not in _RETRYABLE_STATUS:
                    raise
            except (
                httpx.NetworkError,
                httpx.ProxyError,
                httpx.TimeoutException,
                httpx.RemoteProtocolError,
            ):
                pass
            if max_retries is not None and retries >= max_retries:
                return
            cursor = parser.cursor
            retry_base = parser.retry_base
            delay = min(retry_base * 2 ** min(retries, 15), 30)
            retries += 1
            time.sleep(delay)

    async def async_stream(*, client, max_retries=None, **parameters):
        """Asynchronously yield SSE frames; aclose or task cancellation releases the response."""
        options = request_options(**parameters)
        cursor, retries, retry_base = None, 0, 3
        while True:
            parser = Parser(cursor, retry_base)
            try:
                http = client.get_async_httpx_client()
                async with aclosing(
                    await http.send(_request(http, options, cursor), stream=True)
                ) as response:
                    response.raise_for_status()
                    async for chunk in response.aiter_bytes():
                        for frame in parser.frames(chunk):
                            yield frame
            except httpx.HTTPStatusError as error:
                if error.response.status_code not in _RETRYABLE_STATUS:
                    raise
            except (
                httpx.NetworkError,
                httpx.ProxyError,
                httpx.TimeoutException,
                httpx.RemoteProtocolError,
            ):
                pass
            if max_retries is not None and retries >= max_retries:
                return
            cursor = parser.cursor
            retry_base = parser.retry_base
            delay = min(retry_base * 2 ** min(retries, 15), 30)
            retries += 1
            await asyncio.sleep(delay)

    return stream, async_stream
