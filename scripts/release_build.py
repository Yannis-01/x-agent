"""从工作区构建原生发行二进制，并收集明确允许交付的 Git 资产。"""

import json
import os
import subprocess
import sys
import tomllib
from pathlib import Path
from urllib.parse import unquote, urlsplit

from release_assets import MAX_METADATA, ReleaseError, executable_names, package, public_roots, reader, resource_name

ROOT = Path(__file__).resolve().parents[1]
TARGET_PACKAGES = {
    "codeagent-server": "agent-server",
    "codeagent-client": "agent-client-sdk",
    "codeagent-tui": "agent-client-tui",
}


def command_output(*command):
    return subprocess.run(command, cwd=ROOT, check=True, capture_output=True, encoding="utf-8").stdout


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


def cargo_artifacts(messages):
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
            expected = TARGET_PACKAGES.get(name)
            if expected and target["kind"] == ["bin"] and package_name(event["package_id"]) == expected:
                executable = Path(event["executable"])
                if not executable.is_absolute() or name in binaries:
                    raise ReleaseError("Cargo reported an invalid or duplicate release executable")
                binaries[name] = executable
    if not completed or binaries.keys() != TARGET_PACKAGES.keys():
        raise ReleaseError("Cargo did not produce the complete native release executable set")
    return binaries


def build_executables(target, roots, offline):
    command = ["cargo", "+stable", "build", "--release", "--locked", "--bins", "--target", target,
               "--message-format=json-render-diagnostics"]
    if offline:
        command.append("--offline")
    for package_name_value in TARGET_PACKAGES.values():
        command.extend(("-p", package_name_value))
    # 信任根只传给本次编译进程。Cargo 会追踪服务端 option_env 的值变化。
    environment = {**os.environ, "CODEAGENT_PLUGIN_TRUSTED_KEYS": roots.decode().strip()}
    with subprocess.Popen(command, cwd=ROOT, env=environment, stdout=subprocess.PIPE, encoding="utf-8") as process:
        try:
            binaries = cargo_artifacts(process.stdout)
        except BaseException:
            process.stdout.close()
            process.terminate()
            raise
        if process.wait() != 0:
            raise ReleaseError("native Cargo release build failed")
    windows = target.endswith("-windows-msvc")
    return {f"bin/{name}{'.exe' if windows else ''}": path for name, path in binaries.items()}


def source_assets(allow_dirty):
    listing = ["git", "ls-files", "--cached", "-z"]
    if allow_dirty:
        listing.extend(("--others", "--exclude-standard"))
    names = command_output(*listing, "--", "Cargo.lock", "docs/operations-and-delivery.md",
                           "migrations", "commons/contracts/proto/codeagent/v1", "commons/contracts/schemas/codeagent/v1").split("\0")
    assets = {}
    for name in names:
        # Repository ownership changed; published archive paths stay compatible.
        archive_name = name.removeprefix("commons/contracts/") if name.startswith(
            ("commons/contracts/proto/", "commons/contracts/schemas/")
        ) else name
        if resource_name(archive_name):
            assets[archive_name] = ROOT / name
    return assets


def source_state():
    revision = command_output("git", "rev-parse", "HEAD").strip()
    status = command_output("git", "status", "--porcelain=v1", "-z", "--untracked-files=normal")
    return revision, status


def build(output, roots_path, offline=False, allow_dirty=False):
    revision, status = source_state()
    if status and not allow_dirty:
        raise ReleaseError("release build requires a clean Git worktree; use --allow-dirty for a local fixture")
    rustc, target = native_identity()
    with (ROOT / "app/agent-server/Cargo.toml").open("rb") as source:
        version = tomllib.load(source)["package"]["version"]
    with reader(roots_path) as source:
        roots = public_roots(source.read(MAX_METADATA + 1))
    assets = {**source_assets(allow_dirty), **build_executables(target, roots, offline),
              "config/plugin-trust-roots.json": roots, "config/default.yaml": b"{}\n"}
    current_revision, current_status = source_state()
    if current_revision != revision or (current_status and not allow_dirty):
        raise ReleaseError("Git status changed during native compilation")
    package(output, assets, {"version": version, "target": target, "revision": revision,
                              "source_dirty": bool(status or current_status), "rustc": rustc})
