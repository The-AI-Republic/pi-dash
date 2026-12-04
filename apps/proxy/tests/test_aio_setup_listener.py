"""The AIO proxy serves the first-admin claim only on the setup listener.

Runs the real ``caddy`` binary (``CADDY_BIN`` or ``caddy`` on PATH) against
a copy of ``apps/proxy/Caddyfile.aio.ce`` whose API upstream
(``localhost:3004``) points at a stub on a free port, then checks which
listener lets a claim through. Run: ``python -m pytest apps/proxy/tests``.
"""

import http.client
import http.server
import os
import shutil
import socket
import subprocess
import tempfile
import threading
import time
import unittest
from pathlib import Path

CADDYFILE = Path(__file__).resolve().parents[1] / "Caddyfile.aio.ce"
CADDY = os.environ.get("CADDY_BIN") or shutil.which("caddy")
API_UPSTREAM = "localhost:3004"
CLAIM = "/api/instances/admins/sign-up/"


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class StubApi(http.server.BaseHTTPRequestHandler):
    seen = []

    def _answer(self):
        length = int(self.headers.get("Content-Length") or 0)
        self.rfile.read(length)
        StubApi.seen.append((self.command, self.path))
        body = b"upstream"
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    do_GET = do_POST = _answer

    def log_message(self, *args):
        pass


# REQUIRE_CADDY=1 turns a missing binary into a failure instead of a skip,
# for a job that must not report green without running these checks.
if not CADDY and os.environ.get("REQUIRE_CADDY") == "1":
    raise RuntimeError("caddy binary not found (set CADDY_BIN); REQUIRE_CADDY=1")


@unittest.skipUnless(CADDY, "caddy binary not found (set CADDY_BIN)")
class AioSetupListenerTest(unittest.TestCase):
    allowed_peers = None  # default of the Caddyfile

    @classmethod
    def setUpClass(cls):
        cls.upstream = http.server.ThreadingHTTPServer(("127.0.0.1", 0), StubApi)
        threading.Thread(target=cls.upstream.serve_forever, daemon=True).start()
        cls.public_port = free_port()
        cls.setup_port = free_port()
        cls.workdir = tempfile.mkdtemp()
        text = CADDYFILE.read_text()
        assert API_UPSTREAM in text, "the AIO snippet's API upstream moved; update this test"
        config = Path(cls.workdir) / "Caddyfile"
        config.write_text(text.replace(API_UPSTREAM, f"127.0.0.1:{cls.upstream.server_address[1]}"))
        env = {
            **os.environ,
            "HOME": cls.workdir,
            "XDG_DATA_HOME": cls.workdir,
            "XDG_CONFIG_HOME": cls.workdir,
            "SITE_ADDRESS": f"http://:{cls.public_port}",
            "SETUP_SITE_ADDRESS": f"http://:{cls.setup_port}",
            "FILE_SIZE_LIMIT": "5242880",
            "BUCKET_NAME": "uploads",
        }
        if cls.allowed_peers is not None:
            env["SETUP_ALLOWED_PEERS"] = cls.allowed_peers
        cls.caddy = subprocess.Popen(
            [CADDY, "run", "--adapter", "caddyfile", "--config", str(config)],
            env=env,
            cwd=cls.workdir,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
        )
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            if cls.caddy.poll() is not None:
                raise RuntimeError("caddy exited: " + cls.caddy.stderr.read().decode()[-2000:])
            try:
                # Both sites load from one config, so the setup listener is
                # up once the public one is (or missing, which the tests catch).
                socket.create_connection(("127.0.0.1", cls.public_port), timeout=0.2).close()
                return
            except OSError:
                time.sleep(0.1)
        raise RuntimeError("caddy did not start listening")

    @classmethod
    def tearDownClass(cls):
        cls.caddy.terminate()
        cls.caddy.wait(timeout=10)
        cls.upstream.shutdown()
        cls.upstream.server_close()
        shutil.rmtree(cls.workdir, ignore_errors=True)

    def setUp(self):
        StubApi.seen.clear()

    def request(self, port, method, path):
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
        try:
            body = "email=a%40b.c" if method == "POST" else None
            headers = {"Host": "localhost", "Content-Type": "application/x-www-form-urlencoded"}
            conn.request(method, path, body=body, headers=headers)
            resp = conn.getresponse()
            return resp.status, resp.read()
        finally:
            conn.close()


class PublicListenerTest(AioSetupListenerTest):
    def test_claim_denied_on_public_listener(self):
        variants = [
            CLAIM,
            CLAIM.rstrip("/"),
            CLAIM + "?next_path=/",
            "/API/Instances/Admins/Sign-Up/",
            "//api//instances/admins/sign-up/",
            "/api/instances/admins/sign%2Dup/",
            "/api/instances/x/../admins/sign-up/",
            "/api/instances/./admins/sign-up/",
        ]
        for path in variants:
            for method in ("POST", "GET"):
                with self.subTest(path=path, method=method):
                    status, _ = self.request(self.public_port, method, path)
                    self.assertEqual(status, 403)
        self.assertEqual(StubApi.seen, [], "no claim request may reach the API from the public listener")

    def test_rest_of_the_api_still_served_on_public_listener(self):
        for path in (
            "/api/instances/",
            "/api/instances/admins/sign-in/",
            "/api/instances/admins/sign-up-screen-visited/",
        ):
            with self.subTest(path=path):
                status, body = self.request(self.public_port, "POST" if "sign-in" in path else "GET", path)
                self.assertEqual((status, body), (200, b"upstream"))

    def test_claim_reaches_api_on_setup_listener(self):
        status, body = self.request(self.setup_port, "POST", CLAIM)
        self.assertEqual((status, body), (200, b"upstream"))
        self.assertEqual(StubApi.seen, [("POST", CLAIM)])


class SetupListenerPeerFilterTest(AioSetupListenerTest):
    # 127.0.0.1 is not in this list, so every request the test makes comes
    # from a peer the setup listener must refuse.
    allowed_peers = "192.0.2.1/32"

    def test_setup_listener_refuses_peers_outside_the_allow_list(self):
        for path in (CLAIM, "/api/instances/", "/god-mode/"):
            with self.subTest(path=path):
                status, _ = self.request(self.setup_port, "POST" if path == CLAIM else "GET", path)
                self.assertEqual(status, 403)
        self.assertEqual(StubApi.seen, [])

    def test_peer_filter_uses_the_socket_address_not_forwarded_headers(self):
        conn = http.client.HTTPConnection("127.0.0.1", self.setup_port, timeout=5)
        try:
            conn.request("POST", CLAIM, body="", headers={"X-Forwarded-For": "192.0.2.1", "X-Real-IP": "192.0.2.1"})
            self.assertEqual(conn.getresponse().status, 403)
        finally:
            conn.close()
        self.assertEqual(StubApi.seen, [])


del AioSetupListenerTest

if __name__ == "__main__":
    unittest.main()
