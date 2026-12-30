# Copyright (c) Open Dash contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
"""Stub live-document conversion server for page writes.

Answers ``POST {LIVE_BASE_URL}{LIVE_BASE_PATH}convert-document/`` with a
usable document that keeps the posted HTML, like the contract harness's
LiveDocStub. Without a live server both the Django and Rust backends answer
503 on page writes.
"""

from __future__ import annotations

import argparse
import base64
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class Handler(BaseHTTPRequestHandler):
    def answer(self) -> None:
        length = int(self.headers.get("Content-Length") or 0)
        raw = self.rfile.read(length) if length else b""
        try:
            request = json.loads(raw) if raw else {}
        except ValueError:
            request = {}
        html = request.get("description_html") if isinstance(request, dict) else None
        if not isinstance(html, str) or not html:
            html = "<p></p>"
        payload = json.dumps(
            {
                "description_binary": base64.b64encode(b"journey-live-document").decode("ascii"),
                "description_html": html,
                "description_json": {},
            }
        ).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    do_GET = answer
    do_POST = answer
    do_PUT = answer
    do_PATCH = answer
    do_DELETE = answer

    def log_message(self, *args: object) -> None:
        pass


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--bind", default="127.0.0.1:0")
    args = parser.parse_args()
    host, _, port = args.bind.rpartition(":")
    server = ThreadingHTTPServer((host or "127.0.0.1", int(port)), Handler)
    print(f"listening {host}:{port}", flush=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
