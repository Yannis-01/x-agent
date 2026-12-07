"""在已登录的用户会话中验收 CodeAgent 原生服务注册及生命周期。"""

import argparse
import ctypes
import errno
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from release_assets import ReleaseError


HOST = "127.0.0.1"
DIRECT_RECEIPT = "service-registration-v1.sha256"
RELEASE_RECEIPT = "service-registration-v2.json"
COMMAND_TIMEOUT = 110


def native_user_session(platform):
    if platform == "win32":
        session = ctypes.c_uint32()
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        if kernel.ProcessIdToSessionId(os.getpid(), ctypes.byref(session)) and session.value:
            return
        raise ReleaseError("Windows acceptance requires a logged-in user session")
    if platform == "darwin":
        probe = ["/bin/launchctl", "print", f"gui/{os.getuid()}"]
    elif platform.startswith("linux"):
        if not Path("/usr/bin/secret-tool").is_file():
            raise ReleaseError("Linux acceptance requires /usr/bin/secret-tool")
        probe = ["/usr/bin/systemctl", "--user", "show", "--property=Version", "--value"]
    else:
        raise ReleaseError("native service acceptance is unavailable on this platform")
    # 管理器诊断可能输出整个用户环境。探测只使用退出码。
    try:
        result = subprocess.run(probe, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=10, check=False)
    except (OSError, subprocess.TimeoutExpired) as error:
        raise ReleaseError("the native user session manager is unavailable") from error
    if result.returncode:
        raise ReleaseError("the native user session manager is unavailable")


def available_port():
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as listener:
        listener.bind((HOST, 0))
        return listener.getsockname()[1]


def require_closed_port(port):
    deadline = time.monotonic() + 5
    refused = {errno.ECONNREFUSED, getattr(errno, "WSAECONNREFUSED", errno.ECONNREFUSED)}
    while time.monotonic() < deadline:
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as client:
            client.settimeout(0.5)
            if client.connect_ex((HOST, port)) in refused:
                return
        time.sleep(0.1)
    raise ReleaseError("fixture loopback listener is still reachable")


class Fixture:
    def __init__(self, server, probe, root, port, release_root=None):
        self.server = server
        self.probe = probe
        self.data = root / "data"
        self.port = port
        self.bind = f"{HOST}:{port}"
        self.release_options = ("--release-root", release_root) if release_root else ()
        self.receipt = self.data / (RELEASE_RECEIPT if release_root else DIRECT_RECEIPT)
        self.pending_device_logout = False
        # 仅使用此验收端口对应的系统凭据，不继承开发会话的令牌或配置。
        self.environment = {key: value for key, value in os.environ.items()
                            if not key.upper().startswith("CODEAGENT_")}

    @staticmethod
    def run(executable, args, environment, operation):
        try:
            result = subprocess.run([executable, *args], env=environment, capture_output=True, check=False,
                                    encoding="utf-8", errors="replace", timeout=COMMAND_TIMEOUT)
        except (OSError, subprocess.TimeoutExpired) as error:
            raise ReleaseError(f"{operation} could not complete") from error
        if result.returncode:
            raise ReleaseError(f"{operation} returned unexpected exit code {result.returncode}")
        return result.stdout

    def service(self, action, *args):
        return self.run(self.server, [action, "--data-dir", self.data, *args], self.environment,
                        action)

    def probe_api(self, *args):
        return self.run(self.probe, [self.bind, self.data.parent, *args], self.environment,
                        " ".join(args[:2]))

    def install(self):
        self.service("service-install", *self.release_options, "--bind", self.bind)

    def await_state(self, wanted, *, held, seconds):
        deadline = time.monotonic() + seconds
        while True:
            status = json_object(self.service("service-status"), "service-status")
            state = status.get("last_state") or {}
            last = state.get("state") if isinstance(state, dict) else None
            if status.get("registered") is not True:
                raise ReleaseError("fixture native registration was not verified")
            if last == wanted and status.get("instance_lock_held") is held:
                if wanted == "Ready":
                    # 托管实例进入 Ready 前已发布令牌。随后验证身份失败也需要尝试注销。
                    self.pending_device_logout = True
                return
            if last in ("StartupFailed", "Maintenance") or time.monotonic() >= deadline:
                raise ReleaseError(f"fixture did not reach {wanted} (last state: {last})")
            time.sleep(0.25)

    def stop(self):
        self.revoke_test_device()
        self.service("service-stop")
        self.await_state("Stopped", held=False, seconds=95)
        require_closed_port(self.port)

    def assert_managed_auth(self):
        status = json_object(self.probe_api("server", "status"), "server status")
        if status.get("status") != "ready" or status.get("can_stop") is not False:
            raise ReleaseError("fixture did not authenticate as an ordinary managed device")

    def assert_session(self, session, title, *, settling=False):
        deadline = time.monotonic() + (5 if settling else 0)
        while True:
            snapshot = json_object(self.probe_api("session", "get", session), "session get")
            if snapshot.get("id") != session:
                raise ReleaseError("fixture session could not be read")
            if snapshot.get("title") == title:
                return
            if time.monotonic() >= deadline:
                raise ReleaseError("fixture session title was not persisted")
            time.sleep(0.1)

    def revoke_test_device(self):
        if self.pending_device_logout:
            self.probe_api("credential", "logout")
            self.pending_device_logout = False

    def cleanup(self):
        try:
            self.revoke_test_device()
        finally:
            # 注册可能已由平台接受，但尚未写入收据。仅用完全相同的定义修复后再卸载。
            if not self.receipt.is_file():
                self.install()
            self.service("service-uninstall", *self.release_options)
            if self.receipt.exists():
                raise ReleaseError("fixture registration receipt remains")
            require_closed_port(self.port)


def json_object(raw, operation):
    try:
        value = json.loads(raw)
    except ValueError as error:
        raise ReleaseError(f"{operation} did not return a valid JSON object") from error
    if not isinstance(value, dict):
        raise ReleaseError(f"{operation} did not return a valid JSON object")
    return value


def verify_service(server, probe, *, platform, release_root=None):
    port = available_port()
    root = Path(tempfile.mkdtemp(prefix="codeagent-native-service-")).resolve()
    fixture = Fixture(server, probe, root, port, release_root)
    try:
        fixture.install()
        if platform == "darwin":
            # LaunchAgent 的 RunAtLoad 在注册后立即启动。先正常停止，再验证显式启动。
            fixture.await_state("Ready", held=True, seconds=60)
            fixture.assert_managed_auth()
            fixture.stop()
        fixture.service("service-start")
        fixture.await_state("Ready", held=True, seconds=60)
        fixture.assert_managed_auth()
        title = "Native service acceptance"
        created = json_object(fixture.probe_api("session", "create", title), "session create")
        session = created.get("id")
        if not isinstance(session, str) or not session.strip():
            raise ReleaseError("fixture session receipt has no session identity")
        fixture.assert_session(session, title, settling=True)
        fixture.stop()
        fixture.service("service-start")
        fixture.await_state("Ready", held=True, seconds=60)
        fixture.assert_managed_auth()
        fixture.assert_session(session, title)
        fixture.stop()
    finally:
        try:
            fixture.cleanup()
        except ReleaseError as error:
            raise ReleaseError(f"fixture cleanup failed ({error}); data retained at {fixture.data}") from error
        # 清理只接受脚本刚创建的原始临时根，避免解析后的文件系统重定向。
        if root.resolve() != root or root.parent != Path(tempfile.gettempdir()).resolve():
            raise ReleaseError(f"fixture path changed; data retained at {fixture.data}")
        shutil.rmtree(root)
    return {"state": "passed", "platform": platform, "registration_removed": True}


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--execute", action="store_true", help="allow real registration in the current user session")
    parser.add_argument("--server", type=Path, required=True, help="trusted codeagent executable")
    parser.add_argument("--probe", type=Path, required=True, help="native-service-probe fixture executable")
    parser.add_argument("--release-root", type=Path, help="dedicated signed first-install root for launcher registration")
    options = parser.parse_args(argv)
    if not options.execute:
        parser.error("--execute is required to register a native fixture")
    try:
        server, probe = (path.resolve(strict=True) for path in (options.server, options.probe))
        if not server.is_file() or not probe.is_file():
            raise ReleaseError("the service and probe executables must be existing files")
        native_user_session(sys.platform)
        release_root = options.release_root.resolve(strict=True) if options.release_root else None
        report = verify_service(server, probe, platform=sys.platform, release_root=release_root)
    except (ReleaseError, OSError) as error:
        parser.exit(1, f"{error}\n")
    print(json.dumps(report))


if __name__ == "__main__":
    main()
