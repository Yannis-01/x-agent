#!/usr/bin/env python3
"""Build the three Wiki desktop ZIPs and cross-platform installers inside Jenkins' Core checkout."""

from __future__ import annotations

import argparse
from concurrent.futures import Future, ThreadPoolExecutor
from contextlib import contextmanager
import hashlib
import os
from pathlib import Path
import platform as py_platform
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import tomllib

CI_DIR = Path(__file__).resolve().parent
CORE = Path.cwd().resolve()
_SCRIPTS_DIR = (CORE / "scripts") if (CORE / "scripts").is_dir() else (CI_DIR.parent / "scripts")
for _extra_path in (str(CI_DIR), str(_SCRIPTS_DIR)):
    if _extra_path not in sys.path:
        sys.path.insert(0, _extra_path)

from desktop_common import (  # noqa: E402
    TARGETS,
    ProcessRegistry,
    cargo_jobserver,
    collect_sidecar_assets,
    compile_product,
    core_build_environment,
    detect_cargo_jobs,
    flock_exclusive,
    get_or_build_tui as _common_get_or_build_tui,
    load_installer_builder,
    package_desktop_zip,
    resolve_build_instant,
    resolve_product_version,
    run_cargo_subprocess,
)
from publish_release import publish  # noqa: E402
from release_assets import ReleaseError, valid_release_version  # noqa: E402
from release_build import TARGET_PACKAGES, command_output, source_state  # noqa: E402

_load_installer_builder = load_installer_builder


def check_source(root: Path, expected: str) -> None:
    toplevel = Path(command_output("git", "rev-parse", "--show-toplevel", workspace=root).strip())
    if toplevel.resolve() != root or source_state(root) != (expected, ""):
        raise ReleaseError(f"{root.name} must be a clean checkout at {expected}")


def get_or_build_tui(
    tui_dir: Path,
    tui_sha: str,
    target: str,
    backend: tuple[str, ...],
    tui_toolchain: str,
    tui_rustc: str,
    bin_cache_root: Path,
    tui_target_dir: Path,
    tui_env: dict[str, str],
) -> Path:
    return _common_get_or_build_tui(
        tui_dir,
        tui_sha,
        target,
        backend,
        tui_toolchain,
        tui_rustc,
        bin_cache_root,
        tui_target_dir,
        tui_env,
        compile_fn=compile_product,
    )


def prebuild_windows_installer(win_mod, installer_cache: Path, job_env: dict[str, str]) -> Path:
    win_mod.build_offline_ui(win_mod.INSTALLER_ROOT)
    cmd, run_env, rel_out = win_mod.cargo_build_spec(
        host_is_windows=(os.name == "nt"),
        target=win_mod.WINDOWS_TARGET,
        toolchain="stable",
        locked=(win_mod.INSTALLER_ROOT / "Cargo.lock").is_file(),
        offline=False,
        env=job_env,
        target_dir=installer_cache,
    )
    run_cargo_subprocess(cmd, cwd=win_mod.INSTALLER_ROOT, env=run_env, label="windows-installer")
    installer_ui_exe = installer_cache.resolve() / rel_out / "codeagent-installer-ui.exe"
    if not installer_ui_exe.is_file():
        raise ReleaseError(f"Built installer UI binary missing: {installer_ui_exe}")
    return installer_ui_exe


def prebuild_linux_installer(linux_mod, platform_name: str, installer_cache: Path, job_env: dict[str, str]) -> Path:
    cmd, _rust_target, bin_rel = linux_mod.cargo_build_spec(
        target_platform=platform_name,
        host_system=py_platform.system(),
        host_machine=py_platform.machine(),
        toolchain="stable",
        locked=True,
        offline=False,
    )
    run_env = {**job_env, "CARGO_TARGET_DIR": str(installer_cache.resolve())}
    run_cargo_subprocess(
        cmd,
        cwd=linux_mod.WINDOWS_INSTALLER_ROOT,
        env=run_env,
        label=f"linux-installer-{platform_name}",
    )
    cli_bin = installer_cache.resolve() / bin_rel
    if not cli_bin.is_file():
        raise ReleaseError(f"Built Linux installer CLI binary missing: {cli_bin}")
    return cli_bin


@contextmanager
def cargo_output(cache: Path):
    cache.mkdir(parents=True, exist_ok=True)
    with (cache / ".release-lock").open("a+b") as lease:
        try:
            flock_exclusive(lease, nonblocking=True)
        except BlockingIOError:
            # A simultaneous build needs its own writable Cargo outputs through ZIP creation.
            with tempfile.TemporaryDirectory(prefix="concurrent-", dir=cache) as private:
                yield Path(private)
        else:
            yield cache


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


def check_output_directory(destination: Path) -> None:
    if destination.is_symlink() or (destination.exists() and not destination.is_dir()):
        raise ReleaseError(f"invalid desktop release directory: {destination}")
    if not destination.exists():
        return
    for item in destination.iterdir():
        known = (
            item.name == "SHA256SUMS"
            or is_known_installer_artifact(item.name)
            or any(
                item.name.startswith("codeagent-")
                and item.name.endswith(f"-{platform}.zip")
                and valid_release_version(item.name[len("codeagent-") : -len(f"-{platform}.zip")])
                for platform in TARGETS
            )
        )
        if not known or item.is_symlink() or not item.is_file():
            raise ReleaseError(f"unexpected existing desktop release file: {item.name}")


@contextmanager
def staged_output(destination: Path):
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


def build_packages(
    tui: Path,
    core_sha: str,
    tui_sha: str,
    destination: Path,
    cache: Path,
    sidecar: Path | None = None,
    sidecar_sha: str | None = None,
) -> None:
    if CORE == tui:
        raise ReleaseError("Core and TUI require separate Git checkouts")
    check_source(CORE, core_sha)
    check_source(tui, tui_sha)
    if not (tui / "Cargo.toml").is_file():
        raise ReleaseError(f"CodeAgentTUI at {tui_sha} has no root Cargo.toml")
    sidecar_assets: dict[str, Path] = {}
    if sidecar is not None:
        check_source(sidecar, sidecar_sha)
        sidecar_assets = collect_sidecar_assets(sidecar)
    version = resolve_product_version(CORE)
    tui_toolchain = tomllib.loads((tui / "rust-toolchain.toml").read_text(encoding="utf-8"))["toolchain"]["channel"]
    compiler = command_output("rustc", "+stable", "--version").strip()
    tui_rustc = command_output("rustc", f"+{tui_toolchain}", "-vV", workspace=tui).strip()
    print("TUI compiler:", tui_rustc.splitlines()[0], flush=True)
    instant = resolve_build_instant(CORE, tui, env=os.environ, run_cmd=command_output)

    skip_win = os.environ.get("CODEAGENT_SKIP_WINDOWS_INSTALLER") == "1"
    skip_linux = os.environ.get("CODEAGENT_SKIP_LINUX_INSTALLER") == "1"
    installer_profile = os.environ.get("CODEAGENT_INSTALLER_PROFILE", "external")
    installer_cache = cache / "installer"
    tui_bin_cache = Path(os.environ.get("CI_TUI_BIN_CACHE") or (cache / "tui-bin-cache")).resolve()

    win_mod = None
    if not skip_win:
        win_mod = _load_installer_builder(
            "codeagent_win_installer_build",
            CORE / "packaging/windows-installer/scripts/build_installer.py",
        )
    linux_mod = None
    if not skip_linux:
        linux_mod = _load_installer_builder(
            "codeagent_linux_installer_build",
            CORE / "packaging/linux-installer/scripts/build_installer.py",
        )

    with ProcessRegistry() as proc_registry, cargo_jobserver(os.environ, max_tracks=2) as (
        job_env,
        num_tracks,
        release_track_slot,
    ):
        core_env = core_build_environment(version, core_sha, instant, is_pr=False, base_env=job_env)
        tui_env = dict(job_env)
        tui_env.pop("RUSTUP_TOOLCHAIN", None)

        tui_futures: dict[str, Future] = {p: Future() for p in TARGETS}
        installer_futures: dict[str, Future] = {p: Future() for p in TARGETS}
        package_futures: dict[str, Future] = {}
        cancel_event = threading.Event()

        def fail_unresolved(exc: BaseException) -> None:
            for fut in (*tui_futures.values(), *installer_futures.values()):
                if not fut.done():
                    fut.set_exception(exc)

        def run_track_b() -> None:
            try:
                for platform, (target, backend) in TARGETS.items():
                    if cancel_event.is_set():
                        raise ReleaseError("build cancelled after another track failed")
                    built_tui = get_or_build_tui(
                        tui,
                        tui_sha,
                        target,
                        backend,
                        tui_toolchain,
                        tui_rustc,
                        tui_bin_cache,
                        cache / "tui",
                        tui_env,
                    )
                    tui_futures[platform].set_result(built_tui)
                for platform in TARGETS:
                    if cancel_event.is_set():
                        raise ReleaseError("build cancelled after another track failed")
                    if platform == "windows-x64":
                        inst_bin = prebuild_windows_installer(win_mod, installer_cache, job_env) if not skip_win else None
                    else:
                        inst_bin = (
                            prebuild_linux_installer(linux_mod, platform, installer_cache, job_env)
                            if not skip_linux
                            else None
                        )
                    installer_futures[platform].set_result(inst_bin)
            except BaseException as exc:
                cancel_event.set()
                proc_registry.terminate_all()
                fail_unresolved(exc)
                raise
            finally:
                release_track_slot()

        def package_platform(platform: str, target: str, core_path: Path):
            tui_path = tui_futures[platform].result()
            output = destination / f"codeagent-{version}-{platform}.zip"
            digest = package_desktop_zip(
                output,
                target=target,
                core_bin=core_path,
                tui_bin=tui_path,
                sidecar_assets=sidecar_assets,
                version=version,
                core_sha=core_sha,
                tui_sha=tui_sha,
                compiler=compiler,
                instant=instant,
                source_dirty=False,
                sidecar_sha=sidecar_sha,
            )

            inst_bin = installer_futures[platform].result()
            installer_items: list[tuple[str, str]] = []
            if platform == "windows-x64" and not skip_win:
                try:
                    exe_path, exe_digest = win_mod.build_windows_installer(
                        desktop_zip=output,
                        version=version,
                        profile=installer_profile,
                        output_dir=destination,
                        target_dir=installer_cache,
                        toolchain="stable",
                        skip_cargo_build=True,
                        env=job_env,
                    )
                except win_mod.InstallerBuildError as error:
                    raise ReleaseError(str(error)) from error
                installer_items.append((exe_path.name, f"{exe_digest}  {exe_path.name}\n"))
            elif platform in ("linux-x64", "linux-arm64") and not skip_linux:
                try:
                    run_path, run_digest, install_sh_path = linux_mod.build_linux_installer(
                        target_platform=platform,
                        desktop_zip=output,
                        cli_bin=inst_bin,
                        version=version,
                        profile=installer_profile,
                        output_dir=destination,
                        target_dir=installer_cache,
                        toolchain="stable",
                        skip_cargo_build=True,
                        env=job_env,
                    )
                except linux_mod.LinuxInstallerBuildError as error:
                    raise ReleaseError(str(error)) from error
                installer_items.append((run_path.name, f"{run_digest}  {run_path.name}\n"))
                with install_sh_path.open("rb") as sh_fh:
                    sh_digest = hashlib.file_digest(sh_fh, "sha256").hexdigest()
                installer_items.append((install_sh_path.name, f"{sh_digest}  {install_sh_path.name}\n"))
            return f"{digest}  {output.name}\n", installer_items

        track_b_executor = None
        track_b_future = None
        packager = ThreadPoolExecutor(max_workers=1)
        primary_error: BaseException | None = None
        try:
            if num_tracks >= 2:
                track_b_executor = ThreadPoolExecutor(max_workers=1)
                track_b_future = track_b_executor.submit(run_track_b)
            else:
                run_track_b()

            for platform, (target, backend) in TARGETS.items():
                if cancel_event.is_set():
                    break
                core_bin = compile_product(
                    CORE, "stable", backend, target, TARGET_PACKAGES, core_env, cache / "core"
                )
                package_futures[platform] = packager.submit(
                    package_platform,
                    platform,
                    target,
                    core_bin["codeagent"],
                )
        except BaseException as exc:
            primary_error = exc
            cancel_event.set()
            proc_registry.terminate_all()
            fail_unresolved(exc)
        finally:
            packager.shutdown(wait=True)
            if track_b_executor is not None:
                track_b_executor.shutdown(wait=True)

        if primary_error is not None:
            raise primary_error
        if track_b_future is not None:
            track_b_future.result()

        checksums = []
        recorded_install_scripts: set[str] = set()
        for platform in TARGETS:
            zip_line, inst_items = package_futures[platform].result()
            checksums.append(zip_line)
            for name, sha_line in inst_items:
                if name.startswith("install") and name.endswith(".sh"):
                    if name in recorded_install_scripts:
                        continue
                    recorded_install_scripts.add(name)
                checksums.append(sha_line)

    check_source(CORE, core_sha)
    check_source(tui, tui_sha)
    (destination / "SHA256SUMS").write_text("".join(checksums), encoding="ascii")


def build(tui: Path, core_sha: str, tui_sha: str, destination: Path, sidecar: Path | None = None, sidecar_sha: str | None = None) -> None:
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
        build(
            args.tui.resolve(strict=True),
            args.core_sha,
            args.tui_sha,
            args.output,
            args.sidecar.resolve(strict=True) if args.sidecar else None,
            args.sidecar_sha,
        )
    except (OSError, ValueError, ReleaseError, subprocess.CalledProcessError) as error:
        sys.exit(str(error))
