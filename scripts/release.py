"""原生安装包构建、离线签名和交付校验入口。"""

import argparse
import json
import subprocess
import sys
from functools import partial
from pathlib import Path

from release_assets import ReleaseError, sign_archive, signature_request, verify_archive
from release_build import build
from release_smoke import native_smoke


def arguments(argv):
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    build_parser = commands.add_parser("build", help="build the native binaries and stage a deterministic ZIP")
    build_parser.add_argument("--plugin-public-keys", required=True, type=Path)
    build_parser.add_argument("--output", required=True, type=Path)
    build_parser.add_argument("--offline", action="store_true")
    build_parser.add_argument("--allow-dirty", action="store_true", help="allow a local fixture build from a dirty worktree")

    request = commands.add_parser("signature-request", help="write the message for an offline Ed25519 signing tool")
    request.add_argument("--archive", required=True, type=Path)
    request.add_argument("--output", required=True, type=Path)

    sign = commands.add_parser("sign", help="sign using an existing local Ed25519 private key")
    sign.add_argument("--archive", required=True, type=Path)
    sign.add_argument("--private-key", required=True, type=Path)
    sign.add_argument("--public-key", required=True, type=Path)
    sign.add_argument("--signature", required=True, type=Path)

    verify = commands.add_parser("verify", help="verify a ZIP with an independently trusted Ed25519 public key")
    verify.add_argument("--archive", required=True, type=Path)
    verify.add_argument("--public-key", required=True, type=Path)
    verify.add_argument("--signature", required=True, type=Path)
    verify.add_argument("--smoke", action="store_true")
    verify.add_argument("--plugin-smoke-package", type=Path)
    options = parser.parse_args(argv)
    if options.command == "verify" and options.plugin_smoke_package is not None and not options.smoke:
        parser.error("--plugin-smoke-package requires --smoke")
    return options


def main(argv=None):
    options = arguments(argv)
    try:
        if options.command == "build":
            build(options.output, options.plugin_public_keys, options.offline, options.allow_dirty)
        elif options.command == "signature-request":
            signature_request(options.archive, options.output)
        elif options.command == "sign":
            sign_archive(options.archive, options.private_key, options.public_key, options.signature)
        else:
            smoke = partial(native_smoke, plugin_package=options.plugin_smoke_package) if options.smoke else None
            report = verify_archive(options.archive, options.signature, options.public_key, smoke)
            print(json.dumps(report, ensure_ascii=True, sort_keys=True))
    except (ReleaseError, OSError, ValueError, subprocess.SubprocessError) as error:
        print(f"CodeAgent release failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
