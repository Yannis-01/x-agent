"""SP-24: a Windows supervisor enforces a short shutdown deadline on its own test job."""
import argparse
import contextlib
import ctypes
from ctypes import wintypes
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile

from check_shared_host_scenarios import Host
from check_shared_execution import Model, Session, eventually, fixture, require
from check_shared_turn_handoff import start_tool, check_tool_ack


@contextlib.contextmanager
def supervisor(child):
    # Unnamed job. Only children started by this test can be attached.
    lib = ctypes.WinDLL("kernel32", use_last_error=True)
    lib.CreateJobObjectW.argtypes = (wintypes.LPVOID, wintypes.LPCWSTR)
    lib.CreateJobObjectW.restype = wintypes.HANDLE
    lib.AssignProcessToJobObject.argtypes = (wintypes.HANDLE, wintypes.HANDLE)
    lib.TerminateJobObject.argtypes = (wintypes.HANDLE, wintypes.UINT)
    lib.CloseHandle.argtypes = (wintypes.HANDLE,)
    job = lib.CreateJobObjectW(None, None)
    if not job:
        raise ctypes.WinError(ctypes.get_last_error())

    def attach(process):
        if not lib.AssignProcessToJobObject(job, int(process._handle)):
            raise ctypes.WinError(ctypes.get_last_error())

    def enforce(helper):
        attach(helper)
        try:
            child.wait(timeout=0.35)
        except subprocess.TimeoutExpired:
            if not lib.TerminateJobObject(job, 81):
                raise ctypes.WinError(ctypes.get_last_error())
            require(child.wait(timeout=12) == 81, "host escaped the test job")
            require(helper.wait(timeout=12) == 81, "restart helper escaped the test job")
            return
        raise AssertionError("the busy owner reported success before the supervisor deadline")

    try:
        attach(child)
        yield enforce
    finally:
        lib.CloseHandle(job)


def restricted_launcher(exe, root):
    # Run the same discovery before and after publishing a real owner. Start
    # only after job assignment, so a fast launcher cannot win the race.
    host = Host(exe, root)
    helper = """
import json, subprocess, sys
sys.stdin.buffer.read(1)
proc = subprocess.run(sys.argv[1:], stdin=subprocess.DEVNULL, capture_output=True, timeout=45)
if proc.returncode:
    print('refused' if b'(os error 5)' in proc.stderr else 'unexpected-error')
else:
    print(json.loads(proc.stdout)['instance_id'])
"""

    def discover():
        with subprocess.Popen([sys.executable, "-I", "-B", "-c", helper, str(exe),
                               "resident-connect", "--data-dir", str(root / "host")],
                              env=host.env, cwd=root, stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
            try:
                with supervisor(child):
                    result, _ = child.communicate(b"1", timeout=55)
                require(child.returncode == 0, "restricted launcher probe failed")
                return result.decode("ascii").strip()
            finally:
                if child.poll() is None:
                    child.kill()
                    child.wait(timeout=10)

    try:
        require(discover() == "refused", "unexpected detached start in a restricted job")
        require(not json.loads(host.command("status"))["running"], "phantom owner")
        owner = host.connect()["instance_id"]
        require(discover() == owner, "same restricted job could not reuse the running owner")
        require(host.connect()["instance_id"] == owner, "client exit replaced the live owner")
    finally:
        host.command("stop")
    print("PASS SP-01/24 restricted Windows job denied cold launch (error 5), no phantom owner, "
          "warm reuse and independent lifetime")


def run(exe, root, model):
    project = root / "project"
    project.mkdir()
    model.tool_delay = 68
    with fixture(exe, root, model) as (host, child):
        session = Session(host, project, "supervisor")
        before = host.request("/api/v1/host/status")
        with supervisor(child) as enforce:
            start_tool(session, model)
            helper = subprocess.Popen([exe, "host", "restart"], env=host.env, cwd=root,
                                      stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                      stderr=subprocess.DEVNULL)
            try:
                eventually(lambda: host.request("/api/v1/host/status")["phase"] == "Draining",
                           "shutdown never reached drain")
                enforce(helper)
            finally:
                if helper.poll() is None:
                    helper.terminate()
                    helper.wait(timeout=12)
        require(not (project / "sp-finish").exists(), "tool completed past the supervisor deadline")
        client = host.connect()
        require(client["address"] == host.address, "endpoint moved after failed shutdown")
        host.request("/api/v2/host/headless", expect=(401, 403))
        host.token = client["token"]
        after = host.request("/api/v1/host/status")
        require(after["boot_id"] != before["boot_id"], "stale boot")
        require(after["execution_recovery"]["previous_shutdown_unconfirmed"], "false clean shutdown")
        with contextlib.closing(sqlite3.connect((root / "host/execution-recovery.db").as_uri()
                                               + "?mode=ro", uri=True)) as db:
            require(not db.execute("SELECT 1 FROM handoff_decision WHERE committed=1").fetchone(),
                    "timeout recorded as committed handoff")
        check_tool_ack(session, model, "unknown")
        print("PASS SP-24 Windows supervisor killed owner, helper and running tool after timeout;"
              " fresh boot, unconfirmed shutdown, no committed switch, review required")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("exe", type=Path)
    parser.add_argument("--scratch", type=Path, required=True)
    args = parser.parse_args()
    require(os.name == "nt", "this scenario requires Windows Job Objects")
    with tempfile.TemporaryDirectory(dir=args.scratch.resolve()) as folder:
        restricted_launcher(args.exe.resolve(), Path(folder))
    with tempfile.TemporaryDirectory(dir=args.scratch.resolve()) as folder, Model() as model:
        run(args.exe.resolve(), Path(folder), model)
