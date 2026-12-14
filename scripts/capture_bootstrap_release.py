"""Capture two scaffolded product releases using isolated data and loopback ports."""
import argparse
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import socket
import subprocess
import time

from observe_bootstrap_static_routes import observe_static_routes


def capture(binary, output, paths, bearer, scenario, timeout):
    output.mkdir(parents=True)
    temporary = output / "temp"
    temporary.mkdir()
    env = dict(os.environ, TEMP=str(temporary), TMP=str(temporary), TMPDIR=str(temporary),
               PRODUCT_HOST_EXIT_AFTER_SECS="8", CODEAGENT_BOOTSTRAP_ACCEPTANCE_TRACE="1")
    if scenario == "startup_failure":
        # Deny scaffold data directory creation before Core assembly begins.
        blocked = temporary / "file"
        blocked.touch()
        env.update(TEMP=str(blocked), TMP=str(blocked), TMPDIR=str(blocked))
    stdout = output / "stdout.log"
    stderr = output / "stderr.log"
    result = {"scenario": scenario, "ready": False}
    port = None
    with stdout.open("wb") as out, stderr.open("wb") as err:
        process = subprocess.Popen([str(binary)], cwd=output, env=env, stdout=out, stderr=err)
        try:
            deadline = time.monotonic() + timeout
            while process.poll() is None and time.monotonic() < deadline:
                match = re.search(r"product host listening on http://127\.0\.0\.1:(\d+)",
                                  stdout.read_text(encoding="utf-8", errors="replace"))
                if match:
                    port = int(match[1])
                    result["ready"] = True
                    break
                time.sleep(0.05)
            if result["ready"] and scenario == "shutdown_failure":
                statuses = list(temporary.glob("*/service-status.json"))
                if len(statuses) != 1:
                    raise ValueError("expected one live service-status.json in the private temp root")
                statuses[0].unlink()
                statuses[0].mkdir()
            if result["ready"] and scenario == "normal":
                try:
                    result["static_routes"] = observe_static_routes(port, paths, bearer=bearer)
                except (OSError, ValueError, http.client.HTTPException) as error:
                    result["route_error"] = str(error)
            result["exit_code"] = process.wait(timeout=max(deadline - time.monotonic(), 0.1))
        finally:
            if process.poll() is None:
                process.kill()
                process.wait()
    diagnostic = stderr.read_text(encoding="utf-8", errors="replace")
    result["events"] = [
        json.loads(line.removeprefix("bootstrap-acceptance "))
        for line in diagnostic.splitlines() if line.startswith("bootstrap-acceptance ")
    ]
    if (result["ready"] and result["exit_code"] == 0
            and "product host stopped" in stdout.read_text(encoding="utf-8", errors="replace")):
        result.update(error=None, terminal="stopped")
    elif result["ready"] and result["exit_code"] != 0 and "Failed(ReleaseInstance)" in diagnostic:
        result.update(error="ReleaseInstance", terminal="process_failed")
    elif (
        scenario == "startup_failure"
        and not result["ready"]
        and result["exit_code"] != 0
        and str(blocked) in diagnostic.replace(chr(92) * 2, chr(92))
    ):
        result.update(error="temp_directory_creation", terminal="process_failed")
    if port is not None:
        with socket.socket() as listener:
            try:
                listener.bind(("127.0.0.1", port))
                result["port_rebound"] = True
            except OSError:
                result["port_rebound"] = False
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reference", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("paths", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--bearer-env")
    args = parser.parse_args()
    paths = json.loads(args.paths.read_text(encoding="utf-8-sig"))
    bearer = os.environ.get(args.bearer_env) if args.bearer_env else None
    if args.bearer_env and not bearer:
        parser.error("selected bearer environment variable is empty or missing")
    args.output.mkdir(parents=True)
    captures = {}
    for name in ("reference", "candidate"):
        binary = getattr(args, name).resolve(strict=True)
        capture_dir = args.output.resolve() / name
        with binary.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        captures[name] = {"sha256": digest, "scenarios": {}}
        for scenario in ("normal", "startup_failure", "shutdown_failure"):
            captures[name]["scenarios"][scenario] = capture(
                binary, capture_dir / scenario, paths, bearer, scenario, 120
            )
    with (args.output / "capture.json").open("x", encoding="utf-8") as stream:
        json.dump(captures, stream, indent=2, sort_keys=True)
    return int(any(
        result.get("route_error") or "terminal" not in result
        or result.get("port_rebound") is False
        or result["ready"] != (scenario != "startup_failure")
        or (result["exit_code"] == 0) != (scenario == "normal")
        for host in captures.values() for scenario, result in host["scenarios"].items()
    ))


if __name__ == "__main__":
    raise SystemExit(main())
