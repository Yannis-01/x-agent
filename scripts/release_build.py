"""从工作区构建原生发行二进制，并收集明确允许交付的 Git 资产。"""

import json
import os
import subprocess
import sys
import tomllib
import tempfile
from datetime import datetime, timezone
from pathlib import Path
from urllib.parse import unquote, urlsplit

from release_assets import (
    MAX_METADATA, TUI_REVISION, ReleaseError, executable_names, package, public_roots, reader,
    release_timestamp, resource_name, tui_executable_names, valid_release_version, validate_expiration,
    ripgrep_name, vendored_ripgrep,
)

ROOT = Path(__file__).resolve().parents[1]
TARGET_PACKAGES = {"codeagent": "codeagent-core"}

UPDATE_TOOL_PACKAGES = {
    name: "codeagent-plugin-updates-and-operations"
    for name in ("codeagent-launcher", "codeagent-updater")
}

def command_output(*command, workspace=ROOT):
    return subprocess.run(command, cwd=workspace, check=True, capture_output=True, encoding="utf-8").stdout


def rust_identity(verbose_version):
    header, _, remaining = verbose_version.partition("\n")
    details = remaining.splitlines()
    hosts = [line.removeprefix("host: ") for line in details if line.startswith("host: ")]
    if len(hosts) != 1 or not header.startswith("rustc "):
        raise ReleaseError("unexpected rustc verbose version")
    executable_names(hosts[0])
    return header, hosts[0]


def native_identity():
    return rust_identity(command_output("rustc", "+stable", "-vV"))


def package_name(package_id):
    source = urlsplit(package_id)
    if source.scheme != "path+file" or not source.fragment:
        return None
    if "@" in source.fragment:
        return source.fragment.split("@", 1)[0]
    return unquote(source.path.rstrip("/").rsplit("/", 1)[-1])


def cargo_artifacts(messages, targets=TARGET_PACKAGES):
    binaries = {}
    completed = False
    for line in messages:
        event = json.loads(line)
        reason = event.get("reason")
        if reason == "build-finished":
            completed = event.get("success") is True
        elif reason == "compiler-message":
            if rendered := event["message"].get("rendered"):
                print(rendered, file=sys.stderr, end="")
        elif reason == "compiler-artifact" and event.get("executable"):
            target = event["target"]
            name = target["name"]
            expected = targets.get(name)
            if expected and target["kind"] == ["bin"] and package_name(event["package_id"]) == expected:
                executable = Path(event["executable"])
                if not executable.is_absolute() or name in binaries:
                    raise ReleaseError("Cargo reported an invalid or duplicate release executable")
                binaries[name] = executable
    if not completed or binaries.keys() != targets.keys():
        raise ReleaseError("Cargo did not produce the complete native release executable set")
    return binaries


def build_executables(target, roots, revision, build_time, offline, with_update_tools, *, version, target_root=None):
    targets = TARGET_PACKAGES
    if with_update_tools:
        targets = targets | UPDATE_TOOL_PACKAGES
    binaries = compile_binaries(ROOT, target, targets, offline, release_environment(roots, revision, build_time, version),
                                target_root / "cargo" if target_root is not None else None, toolchain="stable")
    suffix = ".exe" if target.endswith("-windows-msvc") else ""
    assets = {f"bin/{name}{suffix}": path for name, path in binaries.items()}
    ripgrep = vendored_ripgrep(target)
    if ripgrep is None:
        raise ReleaseError(f"the vendored ripgrep for {target} is missing from vendor/ripgrep")
    assets[ripgrep_name(target)] = ripgrep
    return assets


def release_environment(roots, revision, build_time, version):
    # Cargo 会追踪服务端 option_env 的值变化。
    return {**os.environ, "CODEAGENT_PLUGIN_TRUSTED_KEYS": roots.decode().strip(),
            "CODEAGENT3_VERSION": version, "CODEAGENT_BUILD_COMMIT": revision,
            "CODEAGENT_BUILD_TIME": build_time}


def compile_binaries(workspace, target, targets, offline, environment, target_dir, *, toolchain=None):
    command = ["cargo"]
    if toolchain is not None:
        command.append(f"+{toolchain}")
    command.extend(("build", "--release", "--locked", "--target", target,
                    "--message-format=json-render-diagnostics"))
    if offline:
        command.append("--offline")
    for package_name_value in dict.fromkeys(targets.values()):
        command.extend(("-p", package_name_value))
    for binary_name in targets:
        command.extend(("--bin", binary_name))
    if target_dir is not None:
        environment = {**environment, "CARGO_TARGET_DIR": str(target_dir)}
    with subprocess.Popen(command, cwd=workspace, env=environment, stdout=subprocess.PIPE, encoding="utf-8") as process:
        try:
            binaries = cargo_artifacts(process.stdout, targets)
        except BaseException:
            process.stdout.close()
            process.terminate()
            raise
        if process.wait() != 0:
            raise ReleaseError("native Cargo release build failed")
    return binaries


def source_assets(allow_dirty):
    listing = ["git", "ls-files", "--cached", "-z"]
    if allow_dirty:
        listing.extend(("--others", "--exclude-standard"))
    names = command_output(*listing, "--", "Cargo.lock", "docs/operations-and-delivery.md",
                           "migrations", "contracts/proto/codeagent/v1", "contracts/schemas/codeagent/v1").split("\0")
    assets = {}
    for name in names:
        # Repository ownership changed; published archive paths stay compatible.
        archive_name = name.removeprefix("contracts/") if name.startswith(
            ("contracts/proto/", "contracts/schemas/")
        ) else name
        if resource_name(archive_name):
            assets[archive_name] = ROOT / name
    return assets


def source_state(workspace=ROOT):
    revision = command_output("git", "rev-parse", "HEAD", workspace=workspace).strip()
    status = command_output("git", "status", "--porcelain=v1", "-z", "--untracked-files=normal", workspace=workspace)
    return revision, status


def build_timestamp():
    epoch = os.environ.get("SOURCE_DATE_EPOCH")
    try:
        instant = datetime.now(timezone.utc) if epoch is None else datetime.fromtimestamp(int(epoch), timezone.utc)
    except (ValueError, OverflowError, OSError) as error:
        raise ReleaseError("invalid SOURCE_DATE_EPOCH for release build") from error
    return instant.isoformat(timespec="seconds").replace("+00:00", "Z")


def build(output, roots_path, offline=False, allow_dirty=False, with_update_tools=False, *,
          product_version=None, expires_at=None, tui_workspace=None):
    revision, status = source_state()
    version = product_version if product_version is not None else os.environ.get("CODEAGENT3_VERSION")
    if version is None:
        with (ROOT / "crates/core/bootstrap/Cargo.toml").open("rb") as source:
            version = tomllib.load(source)["package"]["version"]
    if not valid_release_version(version):
        raise ReleaseError("invalid product version")
    build_time = build_timestamp()
    if expires_at is not None:
        validate_expiration(expires_at, release_timestamp(build_time, "build time"))
    if status and not allow_dirty:
        raise ReleaseError("release build requires a clean Git worktree; use --allow-dirty for a local fixture")
    tui_state = None
    if tui_workspace is not None:
        tui_workspace = Path(tui_workspace).resolve(strict=True)
        tui_root = Path(command_output("git", "rev-parse", "--show-toplevel", workspace=tui_workspace).strip())
        if tui_root.resolve(strict=True) != tui_workspace or tui_workspace == ROOT:
            raise ReleaseError("--tui-workspace must be the root of a separate CodeAgentTUI checkout")
        tui_state = source_state(tui_workspace)
        if tui_state[1] and not allow_dirty:
            raise ReleaseError("TUI release requires a clean CodeAgentTUI checkout")
    rustc, target = native_identity()
    with reader(roots_path) as source:
        roots = public_roots(source.read(MAX_METADATA + 1))
    private = tempfile.TemporaryDirectory(prefix="codeagent-release-build-")
    try:
        target_root = Path(private.name)
        if tui_state is None:
            binaries = build_executables(target, roots, revision, build_time, offline, with_update_tools,
                                         version=version, target_root=target_root)
            assets = {**source_assets(allow_dirty), **binaries,
                      "config/plugin-trust-roots.json": roots, "config/default.yaml": b"{}\n"}
        else:
            core = compile_binaries(ROOT, target, TARGET_PACKAGES, offline,
                                        release_environment(roots, revision, build_time, version),
                                        target_root / "cargo", toolchain="stable")
            tui_environment = dict(os.environ)
            tui_environment.pop("RUSTUP_TOOLCHAIN", None)
            tui = compile_binaries(tui_workspace, target, {"codeagent-tui": "codeagent-tui"}, offline,
                                   tui_environment, target_root / "tui-cargo")
            entry, body = tui_executable_names(target)
            assets = {entry: core["codeagent"], body: tui["codeagent-tui"]}
            # Platform installers copy every member of a desktop package next
            # to the product, so it carries the target's ripgrep as well.
            ripgrep = vendored_ripgrep(target)
            if ripgrep is None:
                raise ReleaseError(f"the vendored ripgrep for {target} is missing from vendor/ripgrep")
            assets[ripgrep_name(target)] = ripgrep
        current_revision, current_status = source_state()
        if current_revision != revision or (current_status and not allow_dirty):
            raise ReleaseError("Git status changed during native compilation")
        metadata = {"version": version, "target": target, "revision": revision,
                    "source_dirty": bool(status or current_status), "rustc": rustc}
        if tui_state is not None:
            current_tui_revision, current_tui_status = source_state(tui_workspace)
            if current_tui_revision != tui_state[0] or (current_tui_status and not allow_dirty):
                raise ReleaseError("CodeAgentTUI changed during native compilation")
            metadata[TUI_REVISION] = tui_state[0]
            metadata["source_dirty"] |= bool(tui_state[1] or current_tui_status)
        package(output, assets, metadata, build_time=build_time, expires_at=expires_at,
                format_version=1 if tui_state is not None else 2)
    finally:
        private.cleanup()
