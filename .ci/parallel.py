"""Run the CI branches with a shared GNU FIFO jobserver on Linux."""
import os
from pathlib import Path
import signal
import subprocess
import sys
import time


PLATFORMS = ("linux-x86_64", "linux-arm64", "windows-x86_64")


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


def main():
    requested, temp, release_script, gate_script = sys.argv[1:]
    temp = Path(temp).resolve()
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

    pending = [*PLATFORMS, "botgate"]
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
            print(f"=== [Parallel] three releases + BotGate ({jobs} shared Cargo jobs) ===", flush=True)
            while pending or active:
                if cancelled:
                    return cancelled
                while slots and pending:
                    name = pending.pop(0)
                    if name == "botgate":
                        cmd = ["bash", gate_script, str(temp)]
                        output = gate_log
                    else:
                        cmd = ["bash", release_script, name, str(temp)]
                        output = None
                    active[name] = subprocess.Popen(
                        cmd, env=env, stdout=output, stderr=subprocess.STDOUT, start_new_session=True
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
