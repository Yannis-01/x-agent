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
import uuid

from observe_bootstrap_static_routes import observe_static_routes


TYPED_FAILURES = {
    "startup_failure": "Open(AddrInUse)",
    "missing_dependency": "Plan(MissingProvider)",
}


def capture(binary, output, paths, bearer, scenario, timeout):
    output.mkdir(parents=True)
    temporary = output / "temp"
    temporary.mkdir()
    env = dict(os.environ, TEMP=str(temporary), TMP=str(temporary), TMPDIR=str(temporary),
               PRODUCT_HOST_EXIT_AFTER_SECS="8", CODEAGENT_BOOTSTRAP_ACCEPTANCE_TRACE="1")
    env.pop("PRODUCT_HOST_ACCEPTANCE_FAILURE", None)
    if scenario in TYPED_FAILURES:
        env["PRODUCT_HOST_ACCEPTANCE_FAILURE"] = scenario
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
    inventories = [
        json.loads(line.removeprefix("bootstrap-acceptance-inventory "))
        for line in diagnostic.splitlines() if line.startswith("bootstrap-acceptance-inventory ")
    ]
    if scenario == "normal":
        if len(inventories) == 1:
            result["inventory"] = inventories[0]
        else:
            result["inventory_error"] = f"expected one readiness inventory, got {len(inventories)}"
    if (result["ready"] and result["exit_code"] == 0
            and "product host stopped" in stdout.read_text(encoding="utf-8", errors="replace")):
        result.update(error=None, terminal="stopped")
    elif result["ready"] and result["exit_code"] != 0 and "Failed(ReleaseInstance)" in diagnostic:
        result.update(error="ReleaseInstance", terminal="process_failed")
    elif scenario in TYPED_FAILURES and not result["ready"] and result["exit_code"] != 0:
        expected = TYPED_FAILURES[scenario]
        if f"product acceptance failure {expected}" in diagnostic.splitlines():
            result.update(error=expected, terminal="process_failed")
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
    for host in ("reference", "candidate"):
        parser.add_argument(f"--{host}-core-revision", required=True,
                            help="full Core commit from that artifact's build record")
    args = parser.parse_args()
    revisions = (args.reference_core_revision, args.candidate_core_revision)
    if any(not re.fullmatch(r"[0-9a-f]{40}", revision) for revision in revisions):
        parser.error("expected full Core commits")
    if revisions[0] != revisions[1]:
        parser.error("release artifacts must use the same Core commit")
    paths = json.loads(args.paths.read_text(encoding="utf-8-sig"))
    bearer = os.environ.get(args.bearer_env) if args.bearer_env else None
    if args.bearer_env and not bearer:
        parser.error("selected bearer environment variable is empty or missing")
    artifacts = {}
    for name in ("reference", "candidate"):
        binary = getattr(args, name).resolve(strict=True)
        with binary.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        artifacts[name] = binary, digest
    if artifacts["reference"][1] == artifacts["candidate"][1]:
        parser.error("reference and candidate must be distinct release artifacts")

    args.output.mkdir(parents=True)
    captures = {}
    for name, (binary, digest) in artifacts.items():
        capture_dir = args.output.resolve() / name
        captures[name] = {"provenance": {
            "core_revision": getattr(args, f"{name}_core_revision"), "artifact_sha256": digest,
            "host": "default" if name == "reference" else "custom",
            "execution_id": uuid.uuid4().hex,
        }, "scenarios": {}}
        for scenario in ("normal", *TYPED_FAILURES, "shutdown_failure"):
            captures[name]["scenarios"][scenario] = capture(
                binary, capture_dir / scenario, paths, bearer, scenario, 120
            )
    with (args.output / "capture.json").open("x", encoding="utf-8") as stream:
        json.dump(captures, stream, indent=2, sort_keys=True)
    return int(any(
        result.get("route_error") or result.get("inventory_error") or "terminal" not in result
        or result.get("port_rebound") is False
        or result["ready"] != (scenario not in TYPED_FAILURES)
        or (result["exit_code"] == 0) != (scenario == "normal")
        for host in captures.values() for scenario, result in host["scenarios"].items()
    ))


if __name__ == "__main__":
    raise SystemExit(main())
