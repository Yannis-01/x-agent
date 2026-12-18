#!/usr/bin/env python3
"""Unified PR & Release desktop ZIP builder (Core + cached TUI), aligned with .ci/wiki_desktop.py."""

import argparse
from datetime import UTC, datetime
import hashlib
import importlib.util
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import tomllib

CORE = Path.cwd().resolve()
sys.path.insert(0, str(CORE / "scripts"))
from release_assets import TUI_REVISION, ReleaseError, package, tui_executable_names, valid_release_version
from release_build import TARGET_PACKAGES, cargo_artifacts, command_output, source_state

TARGETS = {
    "windows-x64": ("x86_64-pc-windows-msvc", ("xwin", "build")),
    "linux-x64": ("x86_64-unknown-linux-gnu", ("zigbuild",)),
    "linux-arm64": ("aarch64-unknown-linux-gnu", ("zigbuild",)),
}


def compile_product(workspace, toolchain, backend, target, packages, env, cache):
    cargo_target = target if target.endswith("-msvc") else target + ".2.28"
    command = [
        "cargo", f"+{toolchain}", *backend, "--release", "--locked",
        "--target", cargo_target, "--message-format=json-render-diagnostics",
    ]
    for name, crate in packages.items():
        command.extend(("-p", crate, "--bin", name))
    print(f"{workspace.name}: {' '.join(command)}", flush=True)
    cache.mkdir(parents=True, exist_ok=True)
    with subprocess.Popen(
        command, cwd=workspace, stdout=subprocess.PIPE, encoding="utf-8",
        env={**env, "CARGO_TARGET_DIR": str(cache)},
    ) as proc:
        try:
            binaries = cargo_artifacts(proc.stdout, packages)
        except BaseException:
            proc.stdout.close()
            proc.terminate()
            raise
        if proc.wait():
            raise ReleaseError(f"{workspace.name} compilation failed for {target}")
    return binaries


def get_or_build_tui(tui_dir, tui_sha, target, backend, tui_toolchain, bin_cache_root, target_root):
    import fcntl

    suffix = ".exe" if target.endswith("-msvc") else ""
    cached = bin_cache_root / tui_sha / target / tui_toolchain / f"codeagent-tui{suffix}"
    if cached.is_file() and cached.stat().st_size > 0:
        print(f"[tui-bin-cache] hit {cached}", flush=True)
        return cached

    cached.parent.mkdir(parents=True, exist_ok=True)
    lock_file = cached.parent / ".build.lock"
    with lock_file.open("a+b") as lf:
        fcntl.flock(lf, fcntl.LOCK_EX)
        if cached.is_file() and cached.stat().st_size > 0:
            print(f"[tui-bin-cache] hit {cached}", flush=True)
            return cached
        built = compile_product(
            tui_dir, tui_toolchain, backend, target,
            {"codeagent-tui": "codeagent-tui"}, os.environ,
            target_root / "tui" / target,
        )["codeagent-tui"]
        with tempfile.NamedTemporaryFile(dir=cached.parent, delete=False) as tf:
            tmp = Path(tf.name)
        try:
            shutil.copy2(built, tmp)
            if not suffix:
                os.chmod(tmp, 0o755)
            tmp.replace(cached)
        finally:
            tmp.unlink(missing_ok=True)
        print(f"[tui-bin-cache] built {cached}", flush=True)
        return cached


def core_build_environment(version, revision, build_time, *, is_pr):
    env = {**os.environ, "CODEAGENT3_VERSION": version}
    # Legacy hosts still embed CODEAGENT_BUILD_* in core-bootstrap. For PRs
    # only the codeagent binary should depend on the changing revision/time.
    host, pr = "CODEAGENT_BUILD", "CODEAGENT_PR_BUILD"
    prefix, unused = (pr, host) if is_pr else (host, pr)
    env.pop(f"{unused}_COMMIT", None)
    env.pop(f"{unused}_TIME", None)
    env[f"{prefix}_COMMIT"] = revision
    env[f"{prefix}_TIME"] = build_time
    return env


def collect_sidecar_assets(sidecar_dir):
    """Collect the TypeScript runtime source files of the plugin host unit for the ZIP.

    Core starts resources/sidecar/core/src/main.ts directly. Each package keeps its
    directory name so the relative imports between core, adapter-codeagent and protocol
    resolve the same way as in the AgentPluginHost checkout.

    TODO: CI build integration is not complete yet. This builder can collect
    resources when CI_SIDECAR_DIR points to an AgentPluginHost checkout, but the
    CI platform currently rejects a sidecar source key, so CI ZIPs skip
    resources/sidecar. The production release entry (.ci/wiki_desktop.py) also
    still packages only Core and TUI. Platform support must provide the sidecar
    checkout, and wiki_desktop must merge this helper's assets into its ZIP.
    """
    assets = {}
    for package in ("core", "adapter-codeagent", "protocol"):
        source = sidecar_dir / "ts-runtime" / "packages" / package
        manifest = source / "package.json"
        if not manifest.is_file() or not (source / "src").is_dir():
            sys.exit(f"Missing {package} in the mounted AgentPluginHost source")
        for file in (source / "src").rglob("*"):
            if not file.is_file():
                continue
            relative = file.relative_to(source)
            relative_name = relative.as_posix()
            assets[f"resources/sidecar/{package}/{relative_name}"] = file
        assets[f"resources/sidecar/{package}/package.json"] = manifest
    return assets


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--platform", choices=sorted(TARGETS), required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument(
        "--with-windows-installer",
        action="store_true",
        help="Also cross-compile CodeAgent-Setup-<version>-x64.exe from the Windows desktop ZIP",
    )
    parser.add_argument(
        "--with-linux-installer",
        action="store_true",
        help="Also build CodeAgent-Setup-<version>-linux-{x64,arm64}.run and install.sh from the Linux desktop ZIP",
    )
    parser.add_argument(
        "--installer-profile",
        default=os.environ.get("CODEAGENT_INSTALLER_PROFILE", "external"),
        help="Installer profile directory name under packaging/windows-installer/profiles/",
    )
    args = parser.parse_args()

    tui_dir = Path(os.environ.get("CI_TUI_DIR") or "").resolve()
    tui_sha = os.environ.get("CI_TUI_SHA", "").strip()
    bin_cache = Path(os.environ.get("CI_TUI_BIN_CACHE") or (CORE / "tmp/ci/tui-bin-cache")).resolve()
    if not tui_dir.is_dir() or not (tui_dir / "Cargo.toml").is_file() or len(tui_sha) != 40:
        sys.exit("Missing mounted TUI source (CI_TUI_DIR / CI_TUI_SHA); ensure tui.ref is configured in .ci/ci.yml")

    sidecar_dir = Path(os.environ.get("CI_SIDECAR_DIR") or "").resolve() if os.environ.get("CI_SIDECAR_DIR") else None
    if sidecar_dir and (not sidecar_dir.is_dir() or not (sidecar_dir / "ts-runtime/packages/core/package.json").is_file()):
        sys.exit("Invalid AgentPluginHost source (CI_SIDECAR_DIR); expected ts-runtime/packages/core/package.json")

    event = os.environ.get("CI_EVENT", "manual")
    head_sha, dirty = source_state(CORE)
    is_pr = event == "merge_request"
    if not is_pr and dirty:
        sys.exit("Non-PR release build requires a clean Git checkout")

    core_sha = os.environ.get("CI_HEAD_SHA") or head_sha
    version = tomllib.loads((CORE / "crates/core/bootstrap/Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]
    if not valid_release_version(version):
        sys.exit("Invalid Core product version")
    tui_toolchain = tomllib.loads((tui_dir / "rust-toolchain.toml").read_text(encoding="utf-8"))["toolchain"]["channel"]
    compiler = command_output("rustc", "+stable", "--version").strip()
    instant = datetime.now(UTC).isoformat(timespec="seconds").replace("+00:00", "Z")

    target, backend = TARGETS[args.platform]
    target_root = Path(os.environ.get("CARGO_TARGET_DIR", "target")).resolve() / "desktop-zip"
    core_env = core_build_environment(version, core_sha, instant, is_pr=is_pr)
    core_bin = compile_product(CORE, "stable", backend, target, TARGET_PACKAGES, core_env, target_root / "core" / args.platform)
    tui_bin = get_or_build_tui(tui_dir, tui_sha, target, backend, tui_toolchain, bin_cache, target_root)

    entry, body = tui_executable_names(target)
    args.output.mkdir(parents=True, exist_ok=True)
    zip_path = args.output / f"codeagent-{version}-{args.platform}.zip"
    zip_path.unlink(missing_ok=True)
    meta = {
        "version": version,
        "target": target,
        "revision": core_sha,
        TUI_REVISION: tui_sha,
        "rustc": compiler,
        "source_dirty": bool(dirty),
    }
    assets = {entry: core_bin["codeagent"], body: tui_bin}
    if sidecar_dir:
        assets.update(collect_sidecar_assets(sidecar_dir))
    else:
        print("[sidecar] CI_SIDECAR_DIR not set; skipping sidecar resources", flush=True)
    package(zip_path, assets, meta, build_time=instant)
    with zip_path.open("rb") as fh:
        digest = hashlib.file_digest(fh, "sha256").hexdigest()
    print(f"Packaged {zip_path.name} ({zip_path.stat().st_size} bytes) sha256={digest}", flush=True)

    if args.with_windows_installer and args.platform == "windows-x64":
        win_script = CORE / "packaging/windows-installer/scripts/build_installer.py"
        spec = importlib.util.spec_from_file_location("codeagent_win_installer_build", win_script)
        assert spec and spec.loader
        win_mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(win_mod)
        win_mod.build_windows_installer(
            desktop_zip=zip_path,
            version=version,
            profile=args.installer_profile,
            output_dir=args.output,
            target_dir=target_root / "windows-installer",
            toolchain="stable",
        )

    if args.with_linux_installer and args.platform in ("linux-x64", "linux-arm64"):
        linux_script = CORE / "packaging/linux-installer/scripts/build_installer.py"
        spec = importlib.util.spec_from_file_location("codeagent_linux_installer_build", linux_script)
        assert spec and spec.loader
        linux_mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(linux_mod)
        linux_mod.build_linux_installer(
            target_platform=args.platform,
            desktop_zip=zip_path,
            version=version,
            profile=args.installer_profile,
            output_dir=args.output,
            target_dir=target_root / f"linux-installer-{args.platform}",
            toolchain="stable",
        )


if __name__ == "__main__":
    main()
