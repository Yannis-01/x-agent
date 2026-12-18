#!/usr/bin/env python3
"""Build the three Wiki desktop ZIPs inside Jenkins' Core checkout."""
import argparse
from contextlib import contextmanager
import fcntl
import hashlib
import importlib.util
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
from datetime import UTC, datetime
from pathlib import Path

CORE = Path.cwd().resolve()
sys.path.insert(0, str(CORE / "scripts"))
from release_assets import (
    SIDECAR_REVISION, TUI_REVISION,
    ReleaseError,
    package,
    tui_executable_names,
    valid_release_version,
)
from release_build import TARGET_PACKAGES, cargo_artifacts, command_output, source_state
from publish_release import publish
from package_desktop import collect_sidecar_assets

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


@contextmanager
def cargo_output(cache):
    cache.mkdir(parents=True, exist_ok=True)
    with (cache / ".release-lock").open("a+b") as lease:
        try:
            fcntl.flock(lease, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            # A simultaneous build needs its own writable Cargo outputs through ZIP creation.
            with tempfile.TemporaryDirectory(prefix="concurrent-", dir=cache) as private:
                yield Path(private)
        else:
            yield cache


def _load_installer_builder(module_name: str, script_path: Path):
    spec = importlib.util.spec_from_file_location(module_name, script_path)
    if not spec or not spec.loader:
        raise ReleaseError(f"Unable to load installer builder: {script_path}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def is_known_installer_artifact(name: str) -> bool:
    if re.fullmatch(r"install(?:-[A-Za-z0-9._-]+)?\.sh", name):
        return True
    if name.endswith(".exe.sha256") or name.endswith(".run.sha256"):
        name = name[: -len(".sha256")]
    if name.startswith("CodeAgent-Setup-") and name.endswith("-x64.exe"):
        middle = name[len("CodeAgent-Setup-") : -len("-x64.exe")]
    elif name.startswith("CodeAgent-Setup-") and (
        name.endswith("-linux-x64.run") or name.endswith("-linux-arm64.run")
    ):
        suffix = "-linux-x64.run" if name.endswith("-linux-x64.run") else "-linux-arm64.run"
        middle = name[len("CodeAgent-Setup-") : -len(suffix)]
    else:
        return False
    if valid_release_version(middle):
        return True
    # Also permit profile-tagged installers such as `CodeAgent-Setup-2.4.0-airgap-x64.exe`
    # or `CodeAgent-Setup-2.4.0-airgap-linux-x64.run`.
    head, sep, tail = middle.rpartition("-")
    return bool(sep and tail and valid_release_version(head))


def check_output_directory(destination):
    if destination.is_symlink() or (destination.exists() and not destination.is_dir()):
        raise ReleaseError(f"invalid desktop release directory: {destination}")
    if not destination.exists():
        return
    for item in destination.iterdir():
        known = item.name == "SHA256SUMS" or is_known_installer_artifact(item.name) or any(
            item.name.startswith("codeagent-") and item.name.endswith(f"-{platform}.zip")
            and valid_release_version(item.name[len("codeagent-"):-len(f"-{platform}.zip")])
            for platform in TARGETS
        )
        if not known or item.is_symlink() or not item.is_file():
            raise ReleaseError(f"unexpected existing desktop release file: {item.name}")


@contextmanager
def staged_output(destination):
    destination.parent.mkdir(parents=True, exist_ok=True)
    staging = Path(tempfile.mkdtemp(prefix=".wiki-release-", dir=destination.parent))
    published = False
    try:
        product = staging / "product"
        product.mkdir()
        yield product
        publish(staging, destination, check_existing=check_output_directory)
        published = True
    finally:
        # Keep the old set if the filesystem also refused the rollback rename.
        if published or not (staging / "previous").exists():
            shutil.rmtree(staging)


def build_packages(tui, core_sha, tui_sha, destination, cache, sidecar=None, sidecar_sha=None):
    if CORE == tui:
        raise ReleaseError("Core and TUI require separate Git checkouts")
    check_source(CORE, core_sha)
    check_source(tui, tui_sha)
    if not (tui / "Cargo.toml").is_file():
        raise ReleaseError(f"CodeAgentTUI at {tui_sha} has no root Cargo.toml")
    sidecar_assets = {}
    if sidecar is not None:
        check_source(sidecar, sidecar_sha)
        sidecar_assets = collect_sidecar_assets(sidecar)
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
    checksums = []
    recorded_install_scripts: set[str] = set()
    for platform, (target, backend) in TARGETS.items():
        core_bin = compile_product(CORE, "stable", backend, target, TARGET_PACKAGES,
                                   core_env, cache / "core")
        tui_bin = compile_product(tui, tui_toolchain, backend, target, {"codeagent-tui": "codeagent-tui"},
                                  os.environ, cache / "tui")
        entry, body = tui_executable_names(target)
        output = destination / f"codeagent-{version}-{platform}.zip"
        assets = {entry: core_bin["codeagent"], body: tui_bin["codeagent-tui"], **sidecar_assets}
        metadata = {"version": version, "target": target, "revision": core_sha, TUI_REVISION: tui_sha,
                    "rustc": compiler, "source_dirty": False}
        if sidecar_sha:
            metadata[SIDECAR_REVISION] = sidecar_sha
        package(output, assets, metadata, build_time=instant)
        with output.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        checksums.append(f"{digest}  {output.name}\n")
        print(f"Packaged {output.name} sha256={digest}", flush=True)

        if platform == "windows-x64" and os.environ.get("CODEAGENT_SKIP_WINDOWS_INSTALLER") != "1":
            win_mod = _load_installer_builder(
                "codeagent_win_installer_build",
                CORE / "packaging/windows-installer/scripts/build_installer.py",
            )
            try:
                exe_path, exe_digest = win_mod.build_windows_installer(
                    desktop_zip=output,
                    version=version,
                    profile=os.environ.get("CODEAGENT_INSTALLER_PROFILE", "external"),
                    output_dir=destination,
                    target_dir=cache / "windows-installer",
                    toolchain="stable",
                )
            except win_mod.InstallerBuildError as error:
                raise ReleaseError(str(error)) from error
            checksums.append(f"{exe_digest}  {exe_path.name}\n")

        if platform in ("linux-x64", "linux-arm64") and os.environ.get("CODEAGENT_SKIP_LINUX_INSTALLER") != "1":
            linux_mod = _load_installer_builder(
                "codeagent_linux_installer_build",
                CORE / "packaging/linux-installer/scripts/build_installer.py",
            )
            try:
                run_path, run_digest, install_sh_path = linux_mod.build_linux_installer(
                    target_platform=platform,
                    desktop_zip=output,
                    version=version,
                    profile=os.environ.get("CODEAGENT_INSTALLER_PROFILE", "external"),
                    output_dir=destination,
                    target_dir=cache / f"linux-installer-{platform}",
                    toolchain="stable",
                )
            except linux_mod.LinuxInstallerBuildError as error:
                raise ReleaseError(str(error)) from error
            checksums.append(f"{run_digest}  {run_path.name}\n")
            if install_sh_path.name not in recorded_install_scripts:
                with install_sh_path.open("rb") as sh_fh:
                    sh_digest = hashlib.file_digest(sh_fh, "sha256").hexdigest()
                checksums.append(f"{sh_digest}  {install_sh_path.name}\n")
                recorded_install_scripts.add(install_sh_path.name)
    check_source(CORE, core_sha)
    check_source(tui, tui_sha)
    (destination / "SHA256SUMS").write_text("".join(checksums), encoding="ascii")


def build(tui, core_sha, tui_sha, destination, sidecar=None, sidecar_sha=None):
    cache = Path(os.environ.get("CARGO_TARGET_DIR", "target")).resolve() / "wiki-desktop"
    with staged_output(destination) as product, cargo_output(cache) as target:
        build_packages(tui, core_sha, tui_sha, product, target, sidecar, sidecar_sha)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tui", required=True, type=Path)
    parser.add_argument("--core-sha", required=True)
    parser.add_argument("--tui-sha", required=True)
    parser.add_argument("--sidecar", type=Path)
    parser.add_argument("--sidecar-sha")
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    if (args.sidecar is None) != (args.sidecar_sha is None):
        parser.error("--sidecar and --sidecar-sha must be provided together")
    try:
        build(args.tui.resolve(strict=True), args.core_sha, args.tui_sha, args.output,
              args.sidecar.resolve(strict=True) if args.sidecar else None, args.sidecar_sha)
    except (OSError, ValueError, ReleaseError, subprocess.CalledProcessError) as error:
        sys.exit(str(error))
