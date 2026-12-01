"""Exercise packaged startup against a release catalog with a private CA."""

import shutil
import ssl
import subprocess
import threading
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlsplit

from release_assets import openssl_path


class ReleaseTLSServer(ThreadingHTTPServer):
    def __init__(self, address, handler, context):
        super().__init__(address, handler)
        self.ssl_context = context
        self.handshake_started = None

    def process_request_thread(self, request, client_address):
        try:
            request.settimeout(5)
            if self.handshake_started is not None:
                self.handshake_started.set()
            with self.ssl_context.wrap_socket(request, server_side=True) as secured:
                super().process_request_thread(secured, client_address)
        except (ssl.SSLError, TimeoutError, ConnectionError):
            pass
        finally:
            self.shutdown_request(request)


@contextmanager
def release_tls_server(root, handler, handshake_started=None):
    root.mkdir()
    config = root / "openssl.cnf"
    config.write_text("""[ca_req]
prompt = no
distinguished_name = ca_name
[ca_name]
CN = CodeAgent fixture CA
[server_req]
prompt = no
distinguished_name = server_name
[server_name]
CN = CodeAgent fixture release catalog
[root_ca]
basicConstraints = critical,CA:TRUE
keyUsage = critical,keyCertSign,cRLSign
[server_cert]
basicConstraints = critical,CA:FALSE
extendedKeyUsage = serverAuth
subjectAltName = IP:127.0.0.1
""", encoding="utf-8")
    ca, ca_key = root / "ca.pem", root / "ca.key"
    cert, cert_key, request = root / "server.pem", root / "server.key", root / "server.csr"
    commands = (
        ("req", "-x509", "-newkey", "rsa:2048", "-noenc", "-days", "1", "-config", config,
         "-section", "ca_req", "-extensions", "root_ca", "-keyout", ca_key, "-out", ca),
        ("req", "-newkey", "rsa:2048", "-noenc", "-config", config, "-section", "server_req",
         "-keyout", cert_key, "-out", request),
        ("x509", "-req", "-in", request, "-CA", ca, "-CAkey", ca_key, "-CAcreateserial",
         "-days", "1", "-extfile", config, "-extensions", "server_cert", "-out", cert),
    )
    for command in commands:
        result = subprocess.run([openssl_path(), *map(str, command)], capture_output=True, timeout=15)
        if result.returncode:
            raise RuntimeError(result.stderr.decode(errors="replace"))
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(cert, cert_key)
    with ReleaseTLSServer(("127.0.0.1", 0), handler, context) as server:
        server.handshake_started = handshake_started
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            yield f"https://127.0.0.1:{server.server_port}", ca
        finally:
            server.shutdown()
            worker.join(timeout=5)


def fixture_release_tls(root, executable, environment, expected_version):
    requests = []

    class Catalog(BaseHTTPRequestHandler):
        def do_GET(self):
            target = urlsplit(self.path)
            requests.append((target.path, parse_qs(target.query).get("packageVersion")))
            body = b'{"code":200,"data":{"allowed":false,"requiredUpgradeVersion":"0.0.1"}}'
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *_):
            pass

    excluded = {"NODE_EXTRA_CA_CERTS", "SSL_CERT_FILE", "SSL_CERT_DIR", "CODEAGENT_BEARER_TOKEN"}
    environment = {key: value for key, value in environment.items()
                   if key.upper() not in excluded and not key.upper().startswith("ENTERPRISE_ENDPOINT_PACKAGE_")}
    access = "/package/checkVersionAccess"
    with release_tls_server(root, Catalog) as (url, ca):
        def check(label, *, trusted, endpoint=url, server=executable, **extra):
            data = root / label
            before = len(requests)
            result = subprocess.run(
                [server, "--data-dir", data, "--disable-update"],
                cwd=root, env={**environment, **extra, "CODEAGENT3_ENTRYPOINT": "cli3.x",
                               "CODEAGENT3_VERSION": "0.0.2",
                               "ENTERPRISE_ENDPOINT_PACKAGE_CHECK_VERSION_ACCESS": endpoint + access},
                capture_output=True, encoding="utf-8", timeout=15,
            )
            if trusted:
                ok = (result.returncode == 0 and "灰度授权" in result.stderr and not data.exists()
                      and requests[before:] == [(access, [expected_version])])
            else:
                ok = (result.returncode != 0 and "CODEAGENT_BEARER_TOKEN" in result.stderr
                      and len(requests) == before)
            if not ok:
                raise RuntimeError(f"{label} failed: exit={result.returncode}, stderr={result.stderr!r}")

        extra = root / "额外根.pem"
        shutil.copyfile(ca, extra)
        invalid = root / "invalid.pem"
        invalid.write_bytes(ca.read_bytes() + b"\n-----BEGIN CERTIFICATE-----\n!\n-----END CERTIFICATE-----\n")
        check("unknown-ca", trusted=False)
        check("unicode-ca-path", trusted=True, NODE_EXTRA_CA_CERTS=str(extra))
        check("hostname-mismatch", trusted=False, endpoint=url.replace("127.0.0.1", "localhost"),
              NODE_EXTRA_CA_CERTS=str(extra))
        check("invalid-bundle", trusted=False, NODE_EXTRA_CA_CERTS=str(invalid))
        check("preserved-native-roots", trusted=True, SSL_CERT_FILE=str(ca), NODE_EXTRA_CA_CERTS=str(invalid))

        adjacent = root / "bin" / executable.name
        adjacent.parent.mkdir()
        shutil.copy2(executable, adjacent)
        custom = adjacent.parent / "custom"
        custom.mkdir()
        shutil.copyfile(ca, custom / "cert.pem")
        check("adjacent-ca", trusted=True, server=adjacent, NODE_EXTRA_CA_CERTS=str(invalid))
