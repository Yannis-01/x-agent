"""原生安装包构建、离线签名和交付校验入口。"""

import argparse
import json
import subprocess
import sys
from functools import partial
from pathlib import Path

from release_assets import (
    LINUX_INSTALLER_DOMAINS, WINDOWS_INSTALLER_DOMAINS, ReleaseError, installer_signature_request, sign_archive,
    signature_request, verify_archive,
)
from release_build import build
from release_smoke import native_smoke


def arguments(argv):
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    build_parser = commands.add_parser("build", help="build native binaries and stage a ZIP or Unix tar.zst")
    build_parser.add_argument("--plugin-public-keys", required=True, type=Path)
    build_parser.add_argument("--output", required=True, type=Path)
    build_parser.add_argument("--product-version", help="product version to embed and package (defaults to CODEAGENT3_VERSION or the Core crate version)")
    build_parser.add_argument("--expires-at", help="signed release deadline in UTC RFC 3339 seconds")
    build_parser.add_argument("--offline", action="store_true")
    build_parser.add_argument("--with-update-tools", action="store_true", help="include updater and launcher for first installation")
    build_parser.add_argument("--tui-workspace", type=Path, help="build a standalone TUI package from this CodeAgentTUI checkout")
    build_parser.add_argument("--core-only", action="store_true", help="build a v2 service package for upgraded launchers")
    build_parser.add_argument("--allow-dirty", action="store_true", help="allow a local fixture build from a dirty worktree")

    request = commands.add_parser("signature-request", help="write the message for an offline Ed25519 signing tool")
    request.add_argument("--archive", required=True, type=Path)
    request.add_argument("--output", required=True, type=Path)

    installer_request = commands.add_parser(
        "installer-signature-request",
        help="write the target-bound Ed25519 signing message for a legacy installer",
    )
    installer_request.add_argument("--installer", required=True, type=Path)
    installer_request.add_argument("--target", required=True, choices=[*LINUX_INSTALLER_DOMAINS, *WINDOWS_INSTALLER_DOMAINS])
    installer_request.add_argument("--output", required=True, type=Path)

    sign = commands.add_parser("sign", help="sign using an existing local Ed25519 private key")
    sign.add_argument("--archive", required=True, type=Path)
    sign.add_argument("--private-key", required=True, type=Path)
    sign.add_argument("--public-key", required=True, type=Path)
    sign.add_argument("--signature", required=True, type=Path)

    verify = commands.add_parser("verify", help="verify a release archive with an independently trusted Ed25519 public key")
    verify.add_argument("--archive", required=True, type=Path)
    verify.add_argument("--public-key", required=True, type=Path)
    verify.add_argument("--signature", required=True, type=Path)
    verify.add_argument("--smoke", action="store_true")
    verify.add_argument("--plugin-smoke-package", type=Path)
    options = parser.parse_args(argv)
    if options.command == "build" and options.tui_workspace is not None and options.with_update_tools:
        parser.error("--with-update-tools applies to the Core package")
    if options.command == "build" and options.tui_workspace is not None and options.core_only:
        parser.error("--core-only applies to the Core package")
    if options.command == "verify" and options.plugin_smoke_package is not None and not options.smoke:
        parser.error("--plugin-smoke-package requires --smoke")
    return options


def main(argv=None):
    options = arguments(argv)
    try:
        if options.command == "build":
            build(options.output, options.plugin_public_keys, options.offline, options.allow_dirty,
                  options.with_update_tools, product_version=options.product_version, expires_at=options.expires_at,
                  tui_workspace=options.tui_workspace, core_only=options.core_only)
        elif options.command == "signature-request":
            signature_request(options.archive, options.output)
        elif options.command == "installer-signature-request":
            installer_signature_request(options.installer, options.target, options.output)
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
