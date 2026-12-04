"""Run the CI branches with a shared GNU FIFO jobserver on Linux."""
import os
from pathlib import Path
import signal
import subprocess
import sys
import time


RELEASE_NAMES = {
    "linux-x86_64": "Linux x86_64 Release Build",
    "linux-arm64": "Linux ARM64 Release Build",
    "windows-x86_64": "Windows x86_64 Release Build (.exe)",
}


def signal_group(pid, signum):
    try:
        os.killpg(pid, signum)
        return True
    except ProcessLookupError:
        return False


def stop_workers(processes):
    groups = [proc.pid for proc in processes if signal_group(proc.pid, signal.SIGTERM)]
    deadline = time.monotonic() + 2
    while groups and time.monotonic() < deadline:
        for proc in processes:
            proc.poll()
        groups = [pid for pid in groups if signal_group(pid, 0)]
        if groups:
            time.sleep(0.05)
    for pid in groups:
        signal_group(pid, signal.SIGKILL)
    for proc in processes:
        proc.wait()


def cache_paths(directory):
    # Cargo needs both its destination and every symlink used to reach it.
    paths = {directory.resolve()}
    pending = [directory.absolute()]
    while pending:
        path = pending.pop()
        for entry in (path, *path.parents):
            if entry.is_symlink():
                link = entry.parent.resolve() / entry.name
                if link not in paths:
                    paths.add(link)
                    pending.append(link.parent / os.readlink(link))
    return paths


def main():
    requested, temp, release_script, gate_script = sys.argv[1:]
    temp = Path(temp).resolve()
    gate_output = Path(os.environ["GATE_OUT_DIR"]).absolute()
    # rm may unlink the final symlink itself, and BotGate writes to the output.
    gate_paths = {gate_output.parent.resolve() / gate_output.name, gate_output.resolve()}
    cargo_target = Path(os.environ.get("CARGO_TARGET_DIR") or "target")
    for directory in (cargo_target, *(cargo_target / name for name in RELEASE_NAMES)):
        for cache in cache_paths(directory):
            for gate in gate_paths:
                if gate == cache or gate in cache.parents or cache in gate.parents:
                    print(f"BotGate output {gate} overlaps Cargo target {cache}", file=sys.stderr)
                    return 2

    cpus = len(os.sched_getaffinity(0))
    jobs = cpus if requested == "default" else int(requested)
    if jobs < 0:
        jobs = max(1, cpus + jobs)
    if jobs < 1:
        raise ValueError("Cargo build jobs must be positive")

    cancelled = 0

    def cancel(signum, _frame):
        nonlocal cancelled
        cancelled = 128 + signum

    for sig in (signal.SIGHUP, signal.SIGINT, signal.SIGTERM):
        signal.signal(sig, cancel)

    fifo = temp / "jobserver.fifo"
    os.mkfifo(fifo, 0o600)
    flags = f"-j --jobserver-auth=fifo:{fifo}"
    env = {**os.environ, "CARGO_MAKEFLAGS": flags, "MAKEFLAGS": flags}
    env.pop("CARGO_BUILD_JOBS", None)  # Explicit per-process limits override the shared budget.

    platforms = ("windows-x86_64",) if os.environ.get("CI_EVENT") == "merge_request" else tuple(RELEASE_NAMES)
    commands = {
        platform: ["bash", "-c", 'runWithLog "$@"', "runWithLog", "--name",
                   RELEASE_NAMES[platform], f"cargo-build-{platform}.log",
                   "bash", release_script, platform, temp]
        for platform in platforms
    }
    commands["botgate"] = ["bash", gate_script, temp]
    commands["saveDist"] = ["saveDist", *(temp / "dist" / platform for platform in platforms)]
    pending = [*platforms, "botgate"]
    releases_remaining = len(platforms)
    active = {}
    # GNU jobserver clients receive one implicit slot from their launcher.
    # Reserve a slot per running branch, publishing any spare slots to the FIFO.
    slots = min(len(pending), jobs)
    try:
        with open(fifo, "r+b", buffering=0) as tokens, (temp / "botgate-console.log").open("wb") as gate_log:
            spare = jobs - slots
            if spare:
                if spare > os.fpathconf(tokens.fileno(), "PC_PIPE_BUF"):
                    raise ValueError("job budget is too large for this FIFO")
                tokens.write(b"+" * spare)
            print(f"=== [Parallel] Release: {', '.join(platforms)} + BotGate ({jobs} shared Cargo jobs) ===", flush=True)
            while pending or active:
                if cancelled:
                    return cancelled
                while slots and pending:
                    name = pending.pop(0)
                    output = gate_log if name == "botgate" else None
                    # Separate groups let stop_workers terminate each branch and its children.
                    # A SIGKILL to the script's group alone would leave those branches alive.
                    # Jenkins force-cancels the outer bwrap sandbox; its PID namespace reaps them all.
                    active[name] = subprocess.Popen(
                        commands[name], env=env, stdout=output, stderr=subprocess.STDOUT, start_new_session=True
                    )
                    slots -= 1
                for name, proc in list(active.items()):
                    rc = proc.poll()
                    if rc is None:
                        continue
                    if rc < 0:
                        rc = 128 - rc
                    if name == "botgate":
                        if rc:
                            stop_workers([proc])
                        (temp / "gate.worker").write_text(f"{rc}\n")
                    elif rc:
                        return rc
                    elif name in platforms:
                        releases_remaining -= 1
                        if releases_remaining == 0:
                            # Publish the selected releases as soon as they finish, independently of BotGate.
                            pending.insert(0, "saveDist")
                    del active[name]
                    # Start a pending branch in this slot, or let the remaining
                    # Cargo processes borrow it immediately for their next unit.
                    if slots < len(pending):
                        slots += 1
                    else:
                        tokens.write(b"+")
                    print(f"[Parallel] {name} finished (exit {rc})", flush=True)
                if active:
                    time.sleep(0.05)
        return cancelled
    finally:
        stop_workers(list(active.values()))
        fifo.unlink(missing_ok=True)


if __name__ == "__main__":
    sys.exit(main())
