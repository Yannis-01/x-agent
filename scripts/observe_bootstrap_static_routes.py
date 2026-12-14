"""Collect read-only method inventories from a running loopback release host."""

import argparse
import http.client
import json
import os
from pathlib import Path


def observe_static_routes(port, paths, timeout=5, *, bearer=None):
    if not paths or len(paths) != len(set(paths)):
        raise ValueError("route paths must be nonempty and unique")
    headers = {"Authorization": f"Bearer {bearer}"} if bearer else {}
    observations = {}
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    try:
        for path in sorted(paths):
            if not path.startswith("/") or path.startswith("//") or any(
                char in path for char in "{}?#\r\n "
            ):
                raise ValueError(f"expected a concrete route path: {path!r}")
            connection.request("OPTIONS", path, headers=headers)
            response = connection.getresponse()
            allow = response.getheader("Allow")
            response.read()
            if response.status == 405 and allow:
                observations[path] = sorted({method.strip() for method in allow.split(",")})
            elif response.status == 404:
                observations[path] = []
            else:
                raise ValueError(f"{path}: inconclusive OPTIONS response ({response.status})")
    finally:
        connection.close()
    return observations


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("port", type=int)
    parser.add_argument("paths", type=Path, help="JSON array of concrete paths")
    parser.add_argument("--bearer-env", help="environment variable containing the loopback bearer")
    args = parser.parse_args()
    bearer = os.environ.get(args.bearer_env) if args.bearer_env else None
    if args.bearer_env and not bearer:
        parser.error("selected bearer environment variable is empty or missing")
    try:
        print(json.dumps(observe_static_routes(args.port, json.loads(
            args.paths.read_text(encoding="utf-8-sig")
        ), bearer=bearer), indent=2, sort_keys=True))
    except (OSError, TypeError, ValueError, http.client.HTTPException) as error:
        parser.exit(2, f"{error}\n")


if __name__ == "__main__":
    main()
