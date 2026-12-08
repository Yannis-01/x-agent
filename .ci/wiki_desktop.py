#!/usr/bin/env python3
"""Build the three Wiki desktop ZIPs inside Jenkins' Core checkout."""
import argparse
import hashlib
import os
import subprocess
import sys
import tomllib
from datetime import UTC, datetime
from pathlib import Path

CORE = Path.cwd().resolve()
sys.path.insert(0, str(CORE / "scripts"))
from release_assets import (
    TUI_REVISION,
    ReleaseError,
    package,
    tui_executable_names,
    valid_release_version,
)
from release_build import TARGET_PACKAGES, cargo_artifacts, command_output, source_state

TARGETS = {
    "windows-x64": ("x86_64-pc-windows-msvc", ("xwin", "build")),
    "linux-x64": ("x86_64-unknown-linux-gnu", ("zigbuild",)),
    "linux-arm64": ("aarch64-unknown-linux-gnu", ("zigbuild",)),
}


def check_source(root, expected):
    toplevel = Path(command_output("git", "rev-parse", "--show-toplevel", workspace=root).strip())
    if toplevel.resolve() != root or source_state(root) != (expected, ""):
        raise ReleaseError(f"{root.name} must be a clean checkout at {expected}")


def compile_product(workspace, toolchain, backend, target, packages, env, cache):
    cargo_target = target if target.endswith("-msvc") else target + ".2.28"
    command = ["cargo", f"+{toolchain}", *backend, "--release", "--locked", "--target", cargo_target,
               "--message-format=json-render-diagnostics"]
    for name, crate in packages.items():
        command.extend(("-p", crate, "--bin", name))
    print(f"{workspace.name}: {' '.join(command)}", flush=True)
    with subprocess.Popen(command, cwd=workspace, stdout=subprocess.PIPE, encoding="utf-8",
                          env={**env, "CARGO_TARGET_DIR": str(cache)}) as process:
        try:
            binaries = cargo_artifacts(process.stdout, packages)
        except BaseException:
            process.stdout.close()
            process.terminate()
            raise
        if process.wait():
            raise ReleaseError(f"{workspace.name} compilation failed for {target}")
    return binaries


def build(tui, core_sha, tui_sha, destination):
    if CORE == tui:
        raise ReleaseError("Core and TUI require separate Git checkouts")
    check_source(CORE, core_sha)
    check_source(tui, tui_sha)
    if not (tui / "Cargo.toml").is_file():
        raise ReleaseError(f"CodeAgentTUI at {tui_sha} has no root Cargo.toml")
    version = tomllib.loads((CORE / "crates/core/bootstrap/Cargo.toml").read_text())["package"]["version"]
    if not valid_release_version(version):
        raise ReleaseError("invalid Core product version")
    tui_toolchain = tomllib.loads((tui / "rust-toolchain.toml").read_text())["toolchain"]["channel"]
    compiler = command_output("rustc", "+stable", "--version").strip()
    print("TUI compiler:", command_output("rustc", "+" + tui_toolchain, "--version", workspace=tui).strip(), flush=True)
    epoch = max(int(command_output("git", "show", "-s", "--format=%ct", "HEAD", workspace=tree)) for tree in (CORE, tui))
    instant = datetime.fromtimestamp(epoch, UTC).isoformat(timespec="seconds").replace("+00:00", "Z")
    core_env = {**os.environ, "CODEAGENT3_VERSION": version, "CODEAGENT_BUILD_COMMIT": core_sha,
                "CODEAGENT_BUILD_TIME": instant}
    cache = Path(os.environ.get("CARGO_TARGET_DIR", "target")).resolve() / "wiki-desktop"
    destination.mkdir(parents=True, exist_ok=False)
    checksums = []
    for platform, (target, backend) in TARGETS.items():
        core_bin = compile_product(CORE, "stable", backend, target, TARGET_PACKAGES,
                                   core_env, cache / "core")
        tui_bin = compile_product(tui, tui_toolchain, backend, target, {"codeagent-tui": "codeagent-tui"},
                                  os.environ, cache / "tui")
        entry, body = tui_executable_names(target)
        output = destination / f"codeagent-{version}-{platform}.zip"
        package(output, {entry: core_bin["codeagent"], body: tui_bin["codeagent-tui"]},
                {"version": version, "target": target, "revision": core_sha, TUI_REVISION: tui_sha,
                 "rustc": compiler, "source_dirty": False}, build_time=instant)
        with output.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        checksums.append(f"{digest}  {output.name}\n")
        print(f"Packaged {output.name} sha256={digest}", flush=True)
    check_source(CORE, core_sha)
    check_source(tui, tui_sha)
    (destination / "SHA256SUMS").write_text("".join(checksums), encoding="ascii")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tui", required=True, type=Path)
    parser.add_argument("--core-sha", required=True)
    parser.add_argument("--tui-sha", required=True)
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    try:
        build(args.tui.resolve(strict=True), args.core_sha, args.tui_sha, args.output)
    except (OSError, ValueError, ReleaseError, subprocess.CalledProcessError) as error:
        sys.exit(str(error))
