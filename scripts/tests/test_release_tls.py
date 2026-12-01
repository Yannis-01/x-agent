import socket
import tempfile
import threading
import time
import unittest
import sys
from http.server import BaseHTTPRequestHandler
from pathlib import Path
from urllib.parse import urlsplit

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from fixtures.release_tls import release_tls_server


class SilentCatalog(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass


class ReleaseTLS(unittest.TestCase):
    def test_server_closes_without_a_client_tls_handshake(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary) / "catalog"
            handshake_started = threading.Event()
            with release_tls_server(root, SilentCatalog, handshake_started) as (url, _):
                target = urlsplit(url)
                connection = socket.create_connection((target.hostname, target.port), timeout=2)
                # 服务端已在工作线程里等待握手，停机不能被这条未握手的连接阻塞。
                self.assertTrue(handshake_started.wait(2), "the server never started the handshake")
                shutdown_started = time.monotonic()
            self.assertLess(time.monotonic() - shutdown_started, 3)
            connection.close()


if __name__ == "__main__":
    unittest.main()
