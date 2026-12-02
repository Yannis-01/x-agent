#!/usr/bin/env python3
"""Compare HTTP operation sets between the TS SDK and the Rust SDK.

SSE endpoints are normalized to their underlying HTTP verb so that TS
`client.sse.get(...)` compares equal to Rust `("GET", "/event")`.

Usage:
  python check_sdk_op_parity.py \
      --ts <CodeAgentCLI>/packages/sdk/typescript/src \
      --rust <host-repo>/clients/agent-client-sdk/rust/src/gen
"""
import argparse
import re
import sys
from pathlib import Path

VERB = r"get|post|put|patch|delete|head|options|connect|trace"


def ts_ops(path: Path):
    src = path.read_text(encoding="utf-8")
    # Scan method declarations and transport calls independently. A change to
    # either spelling must not silently remove an operation from the comparison.
    token = re.compile(
        r"(?P<comment>/\*[\s\S]*?\*/|//[^\n]*)"
        r"|(?P<method>\bpublic\s+(?:async\s+)?(?P<name>\w+)\s*<\s*ThrowOnError\b)"
        rf"|(?P<call>(?:\)|\bclient)\s*\.\s*(?:sse\s*\.\s*)?(?P<verb>{VERB})(?:\s*\.\s*sse)?\s*(?=[<(]))"
        r"|(?P<url>\burl\s*:\s*(?P<quote>['\"])(?P<route>/[^'\"\r\n]*)(?P=quote))"
        r"|(?P<string>\"(?:\\.|[^\"\\])*\"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`)"
    )
    ops = set()
    method = verb = None
    for match in token.finditer(src):
        if match.group("method"):
            if method or verb:
                raise ValueError(f"{path}: incomplete operation {method or verb}")
            method = match.group("name")
        elif match.group("call"):
            if verb:
                raise ValueError(f"{path}: missing literal URL for {verb}")
            verb = match.group("verb").upper()
        elif match.group("url"):
            if verb is None:
                raise ValueError(f"{path}: no HTTP method for {match.group('route')}")
            ops.add((verb, match.group("route")))
            method = verb = None
    if method or verb:
        raise ValueError(f"{path}: incomplete operation {method or verb}")
    return ops


def rust_ops(path: Path):
    text = path.read_text(encoding="utf-8")
    ops = set()
    for m in re.finditer(
        r'\(\s*"([^"]+)"\s*,\s*"([A-Z]+)"\s*,\s*"([^"]+)"\s*,?\s*\)', text
    ):
        ops.add((m.group(2), m.group(3).replace("/api/v1", "").replace("/api/v2", "")))
    return ops


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--ts", required=True, type=Path, help="packages/sdk/typescript/src")
    ap.add_argument("--rust", required=True, type=Path, help=".../agent-client-sdk/rust/src/gen")
    args = ap.parse_args()

    rc = 0
    for ver in ("v1", "v2"):
        ts = ts_ops(args.ts / ver / "gen" / "sdk.gen.ts")
        rs = rust_ops(args.rust / f"{ver}.rs")
        only_ts, only_rs = sorted(ts - rs), sorted(rs - ts)
        print(f"{ver}: TS={len(ts)} Rust={len(rs)} onlyTS={len(only_ts)} onlyRust={len(only_rs)}")
        for o in only_ts:
            print(f"  only TS  : {o}")
        for o in only_rs:
            print(f"  only Rust: {o}")
        if not ts or not rs:
            raise ValueError(f"{ver}: empty operation set; check source format")
        if only_ts or only_rs:
            rc = 1
    return rc


if __name__ == "__main__":
    sys.exit(main())
