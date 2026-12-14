import sys
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from threading import Thread

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observe_bootstrap_static_routes import observe_static_routes


class OptionsHandler(BaseHTTPRequestHandler):
    def do_OPTIONS(self):
        if self.path == "/health":
            self.send_response(405)
            self.send_header("Allow", "HEAD, GET")
        elif self.path == "/unobservable":
            self.send_response(204)
        else:
            self.send_response(404)
        self.end_headers()

    def log_message(self, *_):
        pass


class StaticRouteObservation(unittest.TestCase):
    def setUp(self):
        self.server = HTTPServer(("127.0.0.1", 0), OptionsHandler)
        self.port = self.server.server_port
        thread = Thread(target=self.server.serve_forever, kwargs={"poll_interval": 0.01})
        thread.start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(thread.join)
        self.addCleanup(self.server.shutdown)

    def test_observes_methods_and_missing_paths(self):
        self.assertEqual(observe_static_routes(self.port, ["/health", "/missing"]), {
            "/health": ["GET", "HEAD"], "/missing": [],
        })

    def test_rejects_inconclusive_response(self):
        with self.assertRaisesRegex(ValueError, "inconclusive OPTIONS response"):
            observe_static_routes(self.port, ["/unobservable"])
