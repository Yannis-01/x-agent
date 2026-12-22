#!/usr/bin/env python3
"""Shared desktop release & CI packaging primitives for `.ci/package_desktop.py` and `.ci/wiki_desktop.py`."""

from __future__ import annotations

from contextlib import contextmanager
from datetime import UTC, datetime
import hashlib
import importlib.util
import os
from pathlib import Path
import random
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import tomllib

try:
    import fcntl
except ImportError:  # Windows host
    fcntl = None  # type: ignore[assignment]

_CI_DIR = Path(__file__).resolve().parent
_REPO_ROOT = _CI_DIR.parent
for _extra in (str(_CI_DIR), str(_REPO_ROOT / "scripts")):
    if _extra not in sys.path:
        sys.path.insert(0, _extra)

from release_assets import (  # noqa: E402
    SIDECAR_REVISION,
    TUI_REVISION,
    ReleaseError,
    package,
    ripgrep_name,
    tui_executable_names,
    valid_release_version,
    vendored_ripgrep,
)
from release_build import cargo_artifacts, command_output  # noqa: E402

TARGETS: dict[str, tuple[str, tuple[str, ...]]] = {
    "windows-x64": ("x86_64-pc-windows-msvc", ("xwin", "build")),
    "linux-x64": ("x86_64-unknown-linux-gnu", ("zigbuild",)),
    "linux-arm64": ("aarch64-unknown-linux-gnu", ("zigbuild",)),
}

_REGISTRY_STACK_LOCK = threading.Lock()
_SCOPED_REGISTRIES: list[ProcessRegistry] = []

_BUILDER_CACHE_LOCK = threading.Lock()
_BUILDER_CACHE: dict[tuple[str, Path], object] = {}

# cargo-xwin 每次启动都会在共享缓存目录里先删后建 clang-cl 符号链接；Core 与 TUI 双轨
# 同时交叉编译 Windows 时两个进程会互相删掉对方刚建的链接，在编译开始前就失败。
# 该失败发生在任何编译产物写入之前，重试是安全且廉价的。
XWIN_SETUP_RACE_MARKER = "Failed to setup clang-cl symlink"
XWIN_SETUP_ATTEMPTS = 3


class XwinSetupRace(ReleaseError):
    """cargo-xwin lost the shared clang-cl symlink to a concurrent cargo-xwin process."""


def flock_exclusive(file_obj, *, nonblocking: bool = False) -> None:
    """Acquire an exclusive `flock` when POSIX `fcntl.flock` is available."""
    if fcntl is None or not hasattr(fcntl, "flock"):
        return
    flags = fcntl.LOCK_EX | (fcntl.LOCK_NB if nonblocking else 0)
    fcntl.flock(file_obj, flags)


class ProcessRegistry:
    """Scoped, thread-safe tracker for child processes spawned during a build."""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._procs: set[subprocess.Popen] = set()

    def __enter__(self) -> ProcessRegistry:
        with _REGISTRY_STACK_LOCK:
            _SCOPED_REGISTRIES.append(self)
        return self

    def __exit__(self, exc_type, exc, tb) -> None:
        with _REGISTRY_STACK_LOCK:
            if self in _SCOPED_REGISTRIES:
                _SCOPED_REGISTRIES.remove(self)

    def register(self, proc: subprocess.Popen) -> None:
        with self._lock:
            self._procs.add(proc)

    def unregister(self, proc: subprocess.Popen) -> None:
        with self._lock:
            self._procs.discard(proc)

    def terminate_all(self) -> None:
        with self._lock:
            procs = list(self._procs)
        for proc in procs:
            if proc.poll() is None:
                try:
                    proc.terminate()
                except OSError:
                    pass


@contextmanager
def _tracked_process(proc: subprocess.Popen):
    with _REGISTRY_STACK_LOCK:
        registries = list(_SCOPED_REGISTRIES)
    for reg in registries:
        reg.register(proc)
    try:
        yield proc
    finally:
        for reg in registries:
            reg.unregister(proc)


def detect_cargo_jobs(env=None) -> int:
    env = os.environ if env is None else env
    if hasattr(os, "sched_getaffinity"):
        try:
            cpus = len(os.sched_getaffinity(0))
        except OSError:
            cpus = os.cpu_count() or 8
    else:
        cpus = os.cpu_count() or 8
    raw = (env.get("CARGO_BUILD_JOBS") or "").strip()
    if not raw or raw == "default":
        return max(1, cpus)
    jobs = int(raw)
    if jobs < 0:
        jobs = max(1, cpus + jobs)
    return max(1, jobs)


@contextmanager
def cargo_jobserver(base_env=None, *, max_tracks: int = 2):
    """Share `CARGO_BUILD_JOBS` slots across parallel Cargo tracks via a GNU FIFO jobserver."""
    base = os.environ if base_env is None else base_env
    if "--jobserver-auth=" in base.get("CARGO_MAKEFLAGS", "") or "--jobserver-auth=" in base.get("MAKEFLAGS", ""):
        inherited = dict(base)
        inherited.pop("CARGO_BUILD_JOBS", None)
        yield inherited, max_tracks, (lambda: None)
        return
    jobs = detect_cargo_jobs(base)
    if not hasattr(os, "mkfifo") or jobs < 2 or max_tracks < 2:
        yield dict(base), 1, (lambda: None)
        return
    tracks = min(max_tracks, jobs)
    with tempfile.TemporaryDirectory(prefix="wiki-jobserver-") as tmp:
        fifo = Path(tmp) / "jobserver.fifo"
        os.mkfifo(fifo, 0o600)
        tokens = open(fifo, "r+b", buffering=0)
        release_lock = threading.Lock()
        released = False

        def release_track_slot() -> None:
            nonlocal released
            with release_lock:
                if released:
                    return
                released = True
                try:
                    tokens.write(b"+")
                except (OSError, ValueError):
                    pass

        try:
            spare = jobs - tracks
            if spare:
                if spare > os.fpathconf(tokens.fileno(), "PC_PIPE_BUF"):
                    raise ValueError("job budget is too large for this FIFO")
                tokens.write(b"+" * spare)
            flags = f"-j --jobserver-auth=fifo:{fifo}"
            env = {**base, "CARGO_MAKEFLAGS": flags, "MAKEFLAGS": flags}
            env.pop("CARGO_BUILD_JOBS", None)
            print(f"[jobserver] {jobs} shared Cargo slots across {tracks} tracks", flush=True)
            yield env, tracks, release_track_slot
        finally:
            with release_lock:
                released = True
                try:
                    tokens.close()
                except OSError:
                    pass


def compile_product(workspace, toolchain, backend, target, packages, env, cache):
    cargo_target = target if target.endswith("-msvc") else target + ".2.28"
    command = [
        "cargo",
        f"+{toolchain}",
        *backend,
        "--release",
        "--locked",
        "--target",
        cargo_target,
        "--message-format=json-render-diagnostics",
    ]
    for name, crate in packages.items():
        command.extend(("-p", crate, "--bin", name))
    print(f"{workspace.name}: {' '.join(command)}", flush=True)
    cache.mkdir(parents=True, exist_ok=True)
    build_env = {**env, "CARGO_TARGET_DIR": str(cache)}
    attempts = XWIN_SETUP_ATTEMPTS if backend[:1] == ("xwin",) else 1
    for attempt in range(1, attempts + 1):
        try:
            return _run_compile(command, workspace, build_env, packages, target)
        except XwinSetupRace:
            if attempt == attempts:
                raise
            delay = random.uniform(1.0, 3.0) * attempt
            print(
                f"[xwin] {workspace.name}: clang-cl symlink setup raced with a parallel cargo-xwin; "
                f"retrying in {delay:.1f}s ({attempt}/{attempts - 1})",
                flush=True,
            )
            time.sleep(delay)
    raise AssertionError("unreachable")


def _run_compile(command, workspace, env, packages, target):
    raced = threading.Event()

    def forward_stderr(stream) -> None:
        # 保持 cargo 诊断实时输出，同时识别 cargo-xwin 的符号链接竞争。
        for line in stream:
            if XWIN_SETUP_RACE_MARKER in line:
                raced.set()
            sys.stderr.write(line)
            sys.stderr.flush()

    with subprocess.Popen(
        command,
        cwd=workspace,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        encoding="utf-8",
        errors="replace",
        env=env,
    ) as process:
        forwarder = threading.Thread(target=forward_stderr, args=(process.stderr,), daemon=True)
        forwarder.start()
        with _tracked_process(process):
            try:
                binaries = cargo_artifacts(process.stdout, packages)
            except ReleaseError:
                if process.poll() is None:
                    if process.stdout is not None:
                        process.stdout.close()
                    process.terminate()
                process.wait()
                forwarder.join()
                if raced.is_set():
                    raise XwinSetupRace(f"{workspace.name} cargo-xwin setup raced for {target}") from None
                raise
            except BaseException:
                if process.stdout is not None:
                    process.stdout.close()
                process.terminate()
                raise
        returncode = process.wait()
        forwarder.join()
        if returncode:
            if raced.is_set():
                raise XwinSetupRace(f"{workspace.name} cargo-xwin setup raced for {target}")
            raise ReleaseError(f"{workspace.name} compilation failed for {target}")
    return binaries


def run_cargo_subprocess(command: list[str], *, cwd: Path, env: dict[str, str], label: str) -> None:
    print(f"[cargo] {label}: {' '.join(command)}", flush=True)
    with subprocess.Popen(command, cwd=cwd, env=env) as process:
        with _tracked_process(process):
            try:
                rc = process.wait()
            except BaseException:
                process.terminate()
                process.wait()
                raise
    if rc:
        raise ReleaseError(f"{label} failed with exit code {rc}")


def tui_cache_binary_path(
    bin_cache_root: Path,
    tui_sha: str,
    target: str,
    tui_toolchain: str,
    tui_rustc: str,
) -> Path:
    suffix = ".exe" if target.endswith("-msvc") else ""
    compiler_tag = hashlib.sha256(tui_rustc.encode("utf-8")).hexdigest()[:12]
    return bin_cache_root / tui_sha / target / f"{tui_toolchain}-{compiler_tag}" / f"codeagent-tui{suffix}"


def get_or_build_tui(
    tui_dir: Path,
    tui_sha: str,
    target: str,
    backend: tuple[str, ...],
    tui_toolchain: str,
    tui_rustc: str,
    bin_cache_root: Path,
    tui_target_dir: Path,
    tui_env: dict[str, str] | None = None,
    *,
    compile_fn=compile_product,
) -> Path:
    """Return a cached TUI binary keyed by `(tui_sha, target, toolchain, rustc -vV)`, building on miss."""
    suffix = ".exe" if target.endswith("-msvc") else ""
    cached = tui_cache_binary_path(bin_cache_root, tui_sha, target, tui_toolchain, tui_rustc)
    if cached.is_file() and cached.stat().st_size > 0:
        print(f"[tui-bin-cache] hit {cached}", flush=True)
        return cached

    cached.parent.mkdir(parents=True, exist_ok=True)
    lock_file = cached.parent / ".build.lock"
    with lock_file.open("a+b") as lf:
        flock_exclusive(lf)
        if cached.is_file() and cached.stat().st_size > 0:
            print(f"[tui-bin-cache] hit {cached}", flush=True)
            return cached
        clean_env = dict(os.environ if tui_env is None else tui_env)
        clean_env.pop("RUSTUP_TOOLCHAIN", None)
        built = compile_fn(
            tui_dir,
            tui_toolchain,
            backend,
            target,
            {"codeagent-tui": "codeagent-tui"},
            clean_env,
            tui_target_dir,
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


def core_build_environment(
    version: str,
    revision: str,
    build_time: str,
    *,
    is_pr: bool,
    base_env: dict[str, str] | None = None,
) -> dict[str, str]:
    source_env = os.environ if base_env is None else base_env
    env = {**source_env, "CODEAGENT3_VERSION": version}
    # Legacy hosts still embed CODEAGENT_BUILD_* in core-bootstrap. For PRs
    # only the codeagent binary should depend on the changing revision/time.
    host, pr = "CODEAGENT_BUILD", "CODEAGENT_PR_BUILD"
    prefix, unused = (pr, host) if is_pr else (host, pr)
    env.pop(f"{unused}_COMMIT", None)
    env.pop(f"{unused}_TIME", None)
    env[f"{prefix}_COMMIT"] = revision
    env[f"{prefix}_TIME"] = build_time
    return env


def resolve_product_version(core_root: Path) -> str:
    manifest = core_root / "crates/core/bootstrap/Cargo.toml"
    version = tomllib.loads(manifest.read_text(encoding="utf-8"))["package"]["version"]
    if not valid_release_version(version):
        raise ReleaseError("invalid Core product version")
    return version


def resolve_build_instant(
    *trees: Path,
    env: dict[str, str] | None = None,
    run_cmd=command_output,
) -> str:
    source_env = os.environ if env is None else env
    epoch_env = (source_env.get("SOURCE_DATE_EPOCH") or "").strip()
    if epoch_env:
        epoch = int(epoch_env)
    else:
        epoch = max(
            int(run_cmd("git", "show", "-s", "--format=%ct", "HEAD", workspace=tree))
            for tree in trees
        )
    return datetime.fromtimestamp(epoch, UTC).isoformat(timespec="seconds").replace("+00:00", "Z")


def collect_sidecar_assets(sidecar_dir: Path) -> dict[str, Path]:
    """Collect the TypeScript runtime source files of the plugin host unit for the desktop ZIP.

    Core starts `resources/sidecar/core/src/main.ts` directly. Each package keeps its
    directory name so relative imports between `core`, `adapter-codeagent`, and `protocol`
    resolve identically to the `AgentPluginHost` checkout. Used by both `.ci/wiki_desktop.py`
    and `.ci/package_desktop.py` (whenever `CI_SIDECAR_DIR` / `--sidecar` is mounted).
    """
    assets: dict[str, Path] = {}
    for pkg in ("core", "adapter-codeagent", "protocol"):
        source = sidecar_dir / "ts-runtime" / "packages" / pkg
        manifest = source / "package.json"
        if not manifest.is_file() or not (source / "src").is_dir():
            raise ReleaseError(f"Missing {pkg} in the mounted AgentPluginHost source")
        for file in (source / "src").rglob("*"):
            if not file.is_file():
                continue
            relative_name = file.relative_to(source).as_posix()
            assets[f"resources/sidecar/{pkg}/{relative_name}"] = file
        assets[f"resources/sidecar/{pkg}/package.json"] = manifest
    return assets


def package_desktop_zip(
    output: Path,
    *,
    target: str,
    core_bin: Path,
    tui_bin: Path,
    sidecar_assets: dict[str, Path] | None,
    version: str,
    core_sha: str,
    tui_sha: str,
    compiler: str,
    instant: str,
    source_dirty: bool = False,
    sidecar_sha: str | None = None,
) -> str:
    """Assemble a reproducible desktop ZIP and return its lowercase SHA-256 hex digest."""
    entry, body = tui_executable_names(target)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.unlink(missing_ok=True)
    assets: dict[str, Path] = {entry: core_bin, body: tui_bin}
    # The platform installers copy every member of this package next to the
    # product, so Glob and Grep get the ripgrep built for this target.
    ripgrep = vendored_ripgrep(target)
    if ripgrep is None:
        raise ReleaseError(f"the vendored ripgrep for {target} is missing from vendor/ripgrep")
    assets[ripgrep_name(target)] = ripgrep
    if sidecar_assets:
        assets.update(sidecar_assets)
    metadata: dict[str, object] = {
        "version": version,
        "target": target,
        "revision": core_sha,
        TUI_REVISION: tui_sha,
        "rustc": compiler,
        "source_dirty": bool(source_dirty),
    }
    if sidecar_sha:
        metadata[SIDECAR_REVISION] = sidecar_sha
    package(output, assets, metadata, build_time=instant)
    with output.open("rb") as fh:
        digest = hashlib.file_digest(fh, "sha256").hexdigest()
    print(f"Packaged {output.name} ({output.stat().st_size} bytes) sha256={digest}", flush=True)
    return digest


def load_installer_builder(module_name: str, script_path: Path):
    """Load and cache an installer `build_installer.py` module by resolved file path."""
    resolved = script_path.resolve()
    key = (module_name, resolved)
    with _BUILDER_CACHE_LOCK:
        cached = _BUILDER_CACHE.get(key)
        if cached is not None:
            return cached
        spec = importlib.util.spec_from_file_location(module_name, resolved)
        if not spec or not spec.loader:
            raise ReleaseError(f"Unable to load installer builder: {resolved}")
        module = importlib.util.module_from_spec(spec)
        sys.modules[module_name] = module
        spec.loader.exec_module(module)
        _BUILDER_CACHE[key] = module
        return module
