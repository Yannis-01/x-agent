#!/usr/bin/env python3
"""Run a one-off Cargo command with a temporary target and build directory."""

import argparse
from contextlib import suppress
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def cargo_environment(target: Path, *, build_dir: Path | None = None):
    directory = str(target.resolve())
    build = str(build_dir.resolve()) if build_dir is not None else directory
    return {**os.environ, "CARGO_TARGET_DIR": directory, "CARGO_BUILD_BUILD_DIR": build}


def run_task(command, *, cwd=None, env=None, check=False):
    if os.name != "posix":
        return subprocess.run(command, cwd=cwd, env=env, check=check)

    # A cancelled Cargo command can leave compiler children behind. Keep them
    # in a task-owned process group so they stop before its directory is removed.
    with subprocess.Popen(command, cwd=cwd, env=env, start_new_session=True) as process:
        try:
            returncode = process.wait()
        except (KeyboardInterrupt, SystemExit):
            if process.returncode is None:
                with suppress(ProcessLookupError):
                    os.killpg(process.pid, signal.SIGKILL)
            process.wait()
            raise
    result = subprocess.CompletedProcess(command, returncode)
    if check:
        result.check_returncode()
    return result


def exit_on_termination(signum, _frame):
    raise SystemExit(128 + signum)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cargo_args", nargs=argparse.REMAINDER, help="Cargo subcommand and arguments")
    args = parser.parse_args(argv).cargo_args
    if args[:1] == ["--"]:
        args = args[1:]
    if not args:
        parser.error("a Cargo subcommand is required")
    for option in args:
        if option == "--":
            break
        if option == "--target-dir" or option.startswith("--target-dir="):
            parser.error("the task creates its own target directory")

    parent = ROOT / "tmp"
    parent.mkdir(exist_ok=True)
    try:
        with tempfile.TemporaryDirectory(prefix="cargo-task-", dir=parent) as directory:
            result = run_task(["cargo", *args], env=cargo_environment(Path(directory)))
            return result.returncode if result.returncode >= 0 else 128 - result.returncode
    except KeyboardInterrupt:
        return 130


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, exit_on_termination)
    sys.exit(main())
