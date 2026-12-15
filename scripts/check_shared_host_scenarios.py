"""Black-box host tests. Run outside Cargo's Windows job with an explicit Core executable.

Every sample uses isolated temporary storage. No model/provider or personal workspace is used.
The matrix reports observations, never inferred capacity or pass thresholds.
"""
import argparse
import concurrent.futures
import contextlib
import http.client
import json
import os
import socket
from pathlib import Path
import statistics
import subprocess
import tempfile
import time
from urllib.parse import urlencode


def require(condition, label):
    if not condition:
        raise AssertionError(label)


class Host:
    def __init__(self, exe, root):
        self.exe = exe
        self.root = root
        self.env = dict(os.environ, CODEAGENT3_CONFIG_DIR=str(root / "host"))
        for key in ("CODEAGENT_SERVER_URL", "CODEAGENT_RUNTIME_DIR", "CODEAGENT_RUNTIME_ALL_DIR"):
            self.env.pop(key, None)

    def command(self, *args, ok=True):
        proc = subprocess.run(
            [self.exe, *args], env=self.env, cwd=self.root, capture_output=True,
            stdin=subprocess.DEVNULL, timeout=100,
        )
        require((proc.returncode == 0) == ok, f"{args[0]} failed with exit {proc.returncode}")
        return proc.stdout

    def connect(self):
        client = json.loads(self.command("resident-connect", "--data-dir", str(self.root / "host")))
        require(isinstance(client, dict), "discovery timed out without an authenticated owner")
        return client

    def start(self):
        with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
            clients = list(pool.map(lambda _: self.connect(), range(8)))
        require(len({c["instance_id"] for c in clients}) == 1, "split ownership")
        require(len({c["address"] for c in clients}) == 1, "split endpoint")
        self.address = clients[0]["address"]
        self.token = clients[0]["token"]
        self.origin = "http://" + self.address
        require(all("browser_issuer" not in c for c in clients), "issuer in SDK reply")

    def request(self, path, body=None, auth=True, headers=None, expect=(200,)):
        connection = http.client.HTTPConnection(self.address, timeout=15)
        try:
            fields = {"Authorization": "Bearer " + self.token} if auth else {}
            if body is not None:
                fields["Content-Type"] = "application/json"
            fields.update(headers or {})
            connection.request(
                "GET" if body is None else "POST", path,
                json.dumps(body) if body is not None else None, headers=fields,
            )
            response = connection.getresponse()
            payload = response.read()
            require(response.status in expect, f"{path.split('?')[0]} HTTP {response.status}, expected {expect}")
            if payload and "application/json" in response.getheader("Content-Type", ""):
                return json.loads(payload)
            return payload
        finally:
            connection.close()

    def session(self, directory, name, **kwargs):
        return self.request(
            "/api/v2/session?" + urlencode({"directory": str(directory)}),
            {"title": name}, expect=(200, 201), **kwargs,
        )["id"]


def browser(host, workspace):
    qs = "?" + urlencode({"directory": str(workspace)})
    reply = host.request("/api/v2/web/start" + qs, {})
    require(reply["displayUrl"] == host.origin + "/web" and reply["ready"], "wrong web origin")
    page = host.request("/web", auth=False)
    require(b"/web/client.js" in page and host.token.encode() not in page, "public shell")
    host.request("/api/v2/session" + qs, auth=False, expect=(401, 403))
    host.request("/api/v1/auth/browser/issue", {}, expect=(401, 403))
    device, nonce = host.command("host", "web-code").decode().strip().split("|")
    grant = {"device_id": device, "nonce": nonce}
    redeem = "/api/v1/auth/browser/redeem"
    host.request(redeem, grant, auth=False, headers={"Origin": "http://localhost:1"}, expect=(403,))
    origin = {"Origin": host.origin}
    browser = host.request(redeem, grant, auth=False, headers=origin)
    host.request(redeem, grant, auth=False, headers=origin, expect=(401, 403))
    same = dict(origin, Authorization="Bearer " + browser["token"])
    host.request("/api/v2/session" + qs, {"title": "without-proof"}, auth=False, headers=same, expect=(403,))
    same["X-CodeAgent-CSRF"] = browser["csrf_token"]
    host.request("/api/v1/host/stop", {"boot_id": "0" * 32, "lifecycle_revision": 0, "confirm": True}, auth=False, headers=same, expect=(401, 403))
    first = host.session(workspace, "browser", auth=False, headers=same)
    require(first in json.dumps(host.request("/api/v2/session" + qs)), "browser -> native")
    second = host.session(workspace, "native")
    require(second in json.dumps(host.request("/api/v2/session" + qs, auth=False, headers=same)), "native -> browser")
    host.request("/api/v2/session/" + second + "/message" + qs, auth=False, headers=same)
    host.request("/api/v2/session/status" + qs, auth=False, headers=same)
    host.command("host", "restart")
    next_client = host.connect()
    require(next_client["address"] == host.address, "endpoint changed across restart")
    host.token = next_client["token"]
    host.request("/api/v2/session" + qs, auth=False, headers=same, expect=(401, 403))
    require(first in json.dumps(host.request("/api/v2/session" + qs)), "lost sessions after restart")
    print("PASS browser pairing, single use, CSRF, authority separation and shared sessions", flush=True)


class Subscription:
    def __init__(self, host, directory, cursor=None):
        self.connection = http.client.HTTPConnection(host.address, timeout=13)
        fields = {"Authorization": "Bearer " + host.token, "X-CodeAgent-Event-Cursor":"v1", "Accept":"text/event-stream"}
        if cursor:
            fields["Last-Event-ID"] = cursor
        self.connection.request("GET", "/api/v2/event?" + urlencode({"directory": str(directory)}), headers=fields)
        self.stream = self.connection.getresponse()
        try:
            require(self.stream.status == 200, f"SSE {self.stream.status}")
            self.cursor = self.read_until(None)
        except BaseException:
            self.close()
            raise

    def read_until(self, identifier):
        deadline = time.monotonic() + 18
        cursor = None
        matched = False
        while time.monotonic() < deadline:
            line = self.stream.readline(1048577)
            require(line and len(line) < 1048577, "unexpected EOF or oversized event")
            if line.startswith(b"id:"):
                cursor = line[3:].strip().decode()
            if line.startswith(b"data:"):
                matched = identifier is None or identifier.encode() in line
            if not line.strip() and matched and cursor:
                return cursor
        raise TimeoutError("expected journal event missing")

    def close(self):
        self.stream.close()
        self.connection.close()


def sample(host, dirs, clients, iteration):
    # A real consumer can watch one workspace at a time. Rotate through
    # every directory when there are fewer readers than workspaces.
    elapsed = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=clients) as pool:
        for offset in range(0, len(dirs), clients):
            views = [dirs[(offset + i) % len(dirs)] for i in range(clients)]
            with contextlib.ExitStack() as stack:
                def subscribe(d):
                    stream = Subscription(host, d)
                    stack.callback(stream.close)
                    return stream
                streams = list(pool.map(subscribe, views))
                # Hold one subscriber without reading, and disconnect another.
                # Healthy subscribers must see the same mutation before either returns.
                saved = streams[0].cursor
                streams[0].close()
                start = time.monotonic()
                unique = list(dict.fromkeys(views))
                ids = dict(zip(unique, pool.map(
                    lambda d: host.session(d, f"scope-{d.name}-{iteration}"), unique
                )))
                def read(i):
                    streams[i].read_until(ids[views[i]])
                list(pool.map(read, range(2, clients)))
                if clients > 1:
                    read(1)
                replay = Subscription(host, views[0], saved)
                stack.callback(replay.close)
                replay.read_until(ids[views[0]])
                elapsed.append(round((time.monotonic()-start)*1000, 1))
    return elapsed


def pressure(host, directory):
    """Spend the actual stream budget, then prove recovery without a host restart."""
    with contextlib.ExitStack() as stack:
        def connect():
            subscription = Subscription(host, directory)
            stack.callback(subscription.close)
            return subscription

        streams = [connect() for _ in range(64)]
        path = "/api/v2/event?" + urlencode({"directory": str(directory)})
        host.request(path, headers={"Accept": "text/event-stream"}, expect=(429,))
        sid = host.session(directory, "quota-is-not-admission")
        streams[-1].read_until(sid)
        for stream in streams[:32]:
            stream.close()
        # Publish after the disconnects to flush sockets and free the permits.
        marker = host.session(directory, "flush")
        streams[-1].read_until(marker)
        replacement = connect()
        final = host.session(directory, "quota-recovered")
        streams[-1].read_until(final)
        replacement.read_until(final)
    print("PASS 64 subscriptions, overflow refused, healthy subscriber and released slot", flush=True)


@contextlib.contextmanager
def fixture_lock(path):
    """Hold a real OS byte/file lock on this test host only."""
    with path.open("r+b") as file:
        if os.name == "nt":
            import msvcrt
            msvcrt.locking(file.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(file, fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield


def disappearing_owner(host):
    # A departing host has already withdrawn discovery but still holds the
    # owner lock. Release it only after a real launcher is waiting under its lock.
    root = host.root / "host"
    policy = root / "host.json"
    policy.write_text(json.dumps({"host": {"idle_exit_enabled": True, "idle_grace_seconds": 0}}))
    try:
        deadline = time.monotonic() + 30
        while json.loads(host.command("status"))["running"]:
            require(time.monotonic() < deadline, "background owner did not exit when idle")
            time.sleep(0.1)
    finally:
        policy.write_text("{}")
    with concurrent.futures.ThreadPoolExecutor(max_workers=1) as pool:
        with fixture_lock(root / "service.lock"):
            waiting = pool.submit(host.connect)
            deadline = time.monotonic() + 10
            while True:
                require(not waiting.done(), "launcher ignored the lock or abandoned discovery")
                try:
                    with fixture_lock(root / "service-lifecycle.lock"):
                        pass
                except (BlockingIOError, PermissionError):
                    break
                require(time.monotonic() < deadline, "launcher never acquired its lifecycle lock")
                time.sleep(0.025)
            time.sleep(0.35)
            require(not waiting.done(), "launcher stopped waiting for the active owner")
        client = waiting.result()
    require(client["address"] == host.address, "disappearing owner changed the endpoint")
    host.token = client["token"]
    print("PASS owner released its lock between discovery and handshake", flush=True)


def idle_races(host, directory):
    """Use process launches near the polling boundary, then check persistent history."""
    policy = host.root / "host" / "host.json"
    original = host.address
    markers = []
    for delay in (0.95, 1.2, 1.45, 1.65):
        session_id = host.session(directory, f"before-idle-{delay}")
        markers.append(session_id)
        print(f"idle race delay_s={delay}", flush=True)
        policy.write_text(json.dumps({"host": {"idle_exit_enabled": True, "idle_grace_seconds": 1}}))
        time.sleep(delay)
        # Stop future idle cycles only after sending the competing opens.
        try:
            with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
                futures = [pool.submit(host.connect) for _ in range(8)]
                time.sleep(0.1)
                policy.write_text("{}")
                clients = [future.result() for future in futures]
        finally:
            policy.write_text("{}")
        require({c["address"] for c in clients} == {original}, "endpoint moved during idle exit")
        require(len({c["instance_id"] for c in clients}) == 1, "competing instance on idle exit")
        host.token = clients[0]["token"]
        sessions = host.request("/api/v2/session?" + urlencode({"directory": str(directory)}))
        require(all(s in json.dumps(sessions) for s in markers), "accepted write lost across idle exit")
        require(json.loads(host.command("status"))["desired_running"], "idle exit became a manual stop")
    print("PASS 4 idle boundary waves with 8 processes, stable endpoint and durable sessions", flush=True)


def run():
    parser = argparse.ArgumentParser()
    parser.add_argument("binary", type=Path)
    parser.add_argument("--scratch", type=Path, help="Short local parent for temporary projects on Windows")
    parser.add_argument("--matrix", action="store_true")
    parser.add_argument("--pressure", action="store_true")
    parser.add_argument("--repeat", type=int, default=1)
    args = parser.parse_args()
    require(args.repeat > 0, "repeat must be positive")
    with tempfile.TemporaryDirectory(prefix="sp-", dir=args.scratch) as tmp:
        base = Path(tmp).resolve()
        host = Host(args.binary.resolve(strict=True), base)
        workspaces = [base / f"project-{i}" for i in range(16)]
        for d in workspaces:
            d.mkdir()
        try:
            host.start()
            print("PASS 8 competing launchers", flush=True)
            browser(host, workspaces[0])
            clean = base / "offline"
            for args_offline in (["--help"], ["--version"], ["-p", "x", "--execution-mode", "bad"]):
                proc = subprocess.run(
                    [host.exe, *args_offline], cwd=base, capture_output=True, timeout=20,
                    env=dict(host.env, CODEAGENT3_CONFIG_DIR=str(clean)), stdin=subprocess.DEVNULL,
                )
                require((proc.returncode == 0) == (len(args_offline) == 1), "offline status")
                require(not clean.exists(), "offline command created host state")
            print("PASS offline commands without storage", flush=True)
            for count in ((1, 4, 16) if args.matrix else (1,)):
                for readers in ((1, 8, 32) if args.matrix else (2,)):
                    timings = []
                    for i in range(args.repeat):
                        timings.extend(sample(host, workspaces[:count], readers, i))
                    print(f"PASS workspaces={count} clients={readers} rounds={len(timings)} "
                          f"median_ms={statistics.median(timings):.1f} max_ms={max(timings)}", flush=True)
            if args.pressure:
                pressure(host, workspaces[0])
                disappearing_owner(host)
                idle_races(host, workspaces[-1])
            host.command("stop")
            # Never connect to or shut down a different owner of the saved port.
            address, port = host.address.rsplit(":", 1)
            with socket.socket() as stranger:
                stranger.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
                stranger.bind((address, int(port)))
                stranger.listen()
                host.command("start", "--data-dir", str(base / "host"), ok=False)
                stranger.settimeout(0.2)
                try:
                    foreign, _ = stranger.accept()
                except TimeoutError:
                    pass
                else:
                    foreign.close()
                    raise AssertionError("contacted a stranger on the saved port")
            host.command("start", "--data-dir", str(base / "host"))
            host.command("stop", "--data-dir", str(base / "host"))
            print("PASS occupied port then restart", flush=True)
        finally:
            stopped = json.loads(host.command("stop", "--data-dir", str(base / "host")))
            require(not stopped["running"], "host still running")
            # The instance lock is released before the OS closes the process CWD.
            if os.name == "nt":
                deadline = time.monotonic() + 10
                while True:
                    try:
                        (base / "host").rename(base / "finished")
                        break
                    except PermissionError:
                        if time.monotonic() > deadline:
                            raise
                        time.sleep(0.05)


if __name__ == "__main__":
    run()
