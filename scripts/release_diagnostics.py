"""验证发行服务的诊断包生成、下载及摘要。"""

import http.client
import io
import json
import os
import re
import secrets
import subprocess
import zipfile
from hashlib import sha256
from queue import Empty, Queue
from threading import Thread

from release_assets import ReleaseError, parse_json


DIAGNOSTIC_LIMIT = 128 * 1024
STARTED = "CodeAgent listening on http://127.0.0.1:"


def verify_diagnostics(raw, receipt, expected_version):
    if (not isinstance(receipt, dict) or receipt.get("state") != "ready"
            or not 1 <= len(raw) <= DIAGNOSTIC_LIMIT
            or receipt.get("size_bytes") != len(raw)
            or receipt.get("sha256") != sha256(raw).hexdigest()):
        raise ReleaseError("diagnostic archive does not match the export receipt")
    try:
        with zipfile.ZipFile(io.BytesIO(raw)) as archive:
            files = archive.infolist()
            if (sorted(entry.filename for entry in files) != ["diagnostics.json", "manifest.json"]
                    or sum(entry.file_size for entry in files) > DIAGNOSTIC_LIMIT):
                raise ReleaseError("invalid diagnostic archive members")
            payload = archive.read("diagnostics.json")
            manifest = parse_json(archive.read("manifest.json"))
    except (zipfile.BadZipFile, RuntimeError, NotImplementedError) as error:
        raise ReleaseError("unable to read diagnostic archive") from error
    expected = {"format_version": 1, "files": [{
        "name": "diagnostics.json", "size_bytes": len(payload), "sha256": sha256(payload).hexdigest(),
    }]}
    diagnostics = parse_json(payload)
    if manifest != expected or not isinstance(diagnostics, dict):
        raise ReleaseError("diagnostic archive manifest does not match its content")
    if diagnostics.get("server_version") != expected_version:
        raise ReleaseError("running Core version does not match the signed release manifest")


def bound_port(output):
    port = Queue(maxsize=1)

    def listen_for_ready():
        for line in output:
            if line.startswith(STARTED):
                port.put(line.removeprefix(STARTED).strip())
                return
        port.put("")

    Thread(target=listen_for_ready, daemon=True).start()
    try:
        value = port.get(timeout=15)
    except Empty as error:
        raise ReleaseError("diagnostic smoke server did not publish its loopback port") from error
    if not value.isascii() or not value.isdecimal() or len(value) > 5 or not 1 <= int(value) <= 65535:
        raise ReleaseError("invalid diagnostic smoke server address")
    return int(value)


def stop_service(port, bearer):
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=8)
    try:
        connection.request("POST", "/api/v1/status/stop", body=b'{"confirm":true}', headers={
            "Authorization": f"Bearer {bearer}", "Content-Type": "application/json",
        })
        with connection.getresponse() as response:
            if response.status != 202:
                raise ReleaseError("diagnostic smoke server rejected shutdown")
    finally:
        connection.close()


def diagnostic_environment():
    return {key: value for key, value in os.environ.items()
            if key not in {"CLI_INSTALL_DIR", "CODEAGENTCLI_INSTALL_DIR", "CODEAGENT_RELEASE_ROOT"}
            and not key.upper().startswith(("CODEAGENT_", "CODEAGENT3_", "ENTERPRISE_ENDPOINT_PACKAGE_"))}


def diagnostic_request(port, bearer, method, path, status, body=None, limit=DIAGNOSTIC_LIMIT):
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=15)
    try:
        headers = {"Authorization": f"Bearer {bearer}"}
        if body is not None:
            headers["Content-Type"] = "application/json"
            body = json.dumps(body).encode()
        connection.request(method, path, body=body, headers=headers)
        with connection.getresponse() as response:
            if response.status != status:
                raise ReleaseError(f"diagnostic smoke request returned HTTP {response.status}")
            return response.read(limit + 1)
    finally:
        connection.close()


def export_diagnostics(port, bearer):
    endpoint = "/api/v1/diagnostics/export"
    command = {"request_id": secrets.token_hex(12), "idempotency_key": secrets.token_hex(12)}
    confirmation = parse_json(diagnostic_request(port, bearer, "POST", endpoint, 202, command))
    if not isinstance(confirmation, dict) or confirmation.get("state") != "confirmation_required":
        raise ReleaseError("diagnostic smoke did not receive a confirmation")
    token = confirmation.get("confirmation_token")
    if not isinstance(token, str) or re.fullmatch(r"[0-9a-f]{64}", token) is None:
        raise ReleaseError("diagnostic smoke received an invalid confirmation")
    receipt = parse_json(diagnostic_request(port, bearer, "POST", endpoint, 202,
                                            {**command, "confirmation_token": token}))
    if not isinstance(receipt, dict) or not isinstance(receipt.get("export_id"), str):
        raise ReleaseError("diagnostic smoke did not receive an export receipt")
    if re.fullmatch(r"[A-Za-z0-9_-]+", receipt["export_id"]) is None:
        raise ReleaseError("diagnostic smoke received an invalid export identifier")
    path = f"/api/v1/diagnostics/exports/{receipt['export_id']}"
    if receipt.get("download_path") != path:
        raise ReleaseError("diagnostic smoke received an invalid download path")
    return diagnostic_request(port, bearer, "GET", path, 200), receipt


def smoke_diagnostics(server, client, root, expected_version):
    # 只启动本次解包的进程。隔离用户现有的服务、配置和凭据。
    environment = diagnostic_environment()
    bearer = secrets.token_hex(32)
    environment["CODEAGENT_BEARER_TOKEN"] = bearer
    data = root / "diagnostics-service"
    archive = root / "diagnostics.zip"
    with subprocess.Popen([server, "--data-dir", data, "--bind", "127.0.0.1:0"], env=environment,
                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, encoding="utf-8") as process:
        try:
            port = bound_port(process.stdout)
            if client is None:
                raw, receipt = export_diagnostics(port, bearer)
                verify_diagnostics(raw, receipt, expected_version)
            else:
                export = subprocess.run([client, "diagnostics", "export", "--output", archive],
                                        env={**environment, "CODEAGENT_ADDRESS": f"127.0.0.1:{port}"},
                                        input="yes\n", capture_output=True, encoding="utf-8", timeout=15)
                if export.returncode:
                    raise ReleaseError("release command could not export a diagnostic archive")
                with archive.open("rb") as source:
                    verify_diagnostics(source.read(DIAGNOSTIC_LIMIT + 1), parse_json(export.stdout.encode()),
                                       expected_version)
            stop_service(port, bearer)
            if process.wait(timeout=15) != 0:
                raise ReleaseError("diagnostic smoke server did not stop cleanly")
        finally:
            if process.poll() is None:
                process.kill()
