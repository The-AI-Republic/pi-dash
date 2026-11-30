# Copyright (c) Pi Dash contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
"""Browser upload and download through the AIO proxy, against real MinIO.

Signs with the backend's own S3Storage, exactly as an upload request on the
canonical origin would, then acts as the browser: a multipart POST of the
presigned fields to the bucket root, and a GET of the signed URL. The same
round trip then runs through a byte-for-byte TCP forward on another local
port, which is what an SSH forward (``ssh -L``) gives a browser.

Needs a running proxy (``--origin``) that serves apps/proxy/Caddyfile.aio.ce
and MinIO behind it with the bucket already created, and the backend's
requirements installed. The storage settings come from the environment:
USE_MINIO=1, AWS_ACCESS_KEY_ID, AWS_SECRET_ACCESS_KEY, AWS_S3_BUCKET_NAME,
AWS_REGION, AWS_S3_ENDPOINT_URL (the internal endpoint) and ALLOWED_HOSTS.

Run: python deployments/aio/community/tests/storage_roundtrip.py --origin http://localhost:8080
"""

import argparse
import os
import secrets
import socket
import sys
import threading
import urllib.error
import urllib.request
import uuid
from pathlib import Path
from urllib.parse import urlsplit

ROOT = Path(__file__).resolve().parents[4]


def django_setup():
    sys.path.insert(0, str(ROOT / "apps" / "api"))
    os.environ.setdefault("DJANGO_SETTINGS_MODULE", "pi_dash.settings.test")
    import django

    django.setup()


class Forward:
    """``ssh -L``-style forward: 127.0.0.1:<port> to the origin, bytes unchanged."""

    def __init__(self, target_host, target_port):
        self.target = (target_host, target_port)
        self.server = socket.create_server(("127.0.0.1", 0))
        self.port = self.server.getsockname()[1]
        threading.Thread(target=self._accept, daemon=True).start()

    def _accept(self):
        while True:
            client, _ = self.server.accept()
            upstream = socket.create_connection(self.target)
            for src, dst in ((client, upstream), (upstream, client)):
                threading.Thread(target=self._pipe, args=(src, dst), daemon=True).start()

    @staticmethod
    def _pipe(src, dst):
        try:
            while data := src.recv(65536):
                dst.sendall(data)
        except OSError:
            pass
        finally:
            for sock in (src, dst):
                try:
                    sock.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass


def multipart(fields, filename, content, content_type):
    boundary = uuid.uuid4().hex
    parts = []
    for name, value in fields.items():
        parts.append(f'--{boundary}\r\nContent-Disposition: form-data; name="{name}"\r\n\r\n{value}\r\n'.encode())
    parts.append(
        f'--{boundary}\r\nContent-Disposition: form-data; name="file"; filename="{filename}"\r\n'
        f"Content-Type: {content_type}\r\n\r\n".encode()
        + content
        + b"\r\n"
    )
    parts.append(f"--{boundary}--\r\n".encode())
    return b"".join(parts), f"multipart/form-data; boundary={boundary}"


def status_of(request):
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            return response.status, response.read()
    except urllib.error.HTTPError as error:
        return error.code, error.read()


def browser_request(origin):
    """The Django request an upload call on ``origin`` would carry."""
    from django.test import RequestFactory

    parts = urlsplit(origin)
    return RequestFactory().get("/api/", HTTP_HOST=parts.netloc, secure=parts.scheme == "https")


def roundtrip(origin, label):
    from pi_dash.settings.storage import S3Storage

    storage = S3Storage(request=browser_request(origin))
    bucket = os.environ["AWS_S3_BUCKET_NAME"]
    key = f"aio-e2e/{uuid.uuid4().hex}-photo.png"
    content = secrets.token_bytes(2048)

    post = storage.generate_presigned_post(key, "image/png", len(content))
    expect(post["url"] == f"{origin}/{bucket}", f"{label}: POST target {post['url']} is not the bucket root")
    body, content_type = multipart(post["fields"], "photo.png", content, "image/png")
    code, text = status_of(
        urllib.request.Request(post["url"], data=body, method="POST", headers={"Content-Type": content_type})
    )
    expect(code == 204, f"{label}: presigned POST returned {code}: {text[:300]!r}")

    url = storage.generate_presigned_url(key)
    expect(url.startswith(f"{origin}/{bucket}/{key}?"), f"{label}: signed GET is not path-style on {origin}")
    code, got = status_of(urllib.request.Request(url))
    expect(code == 200 and got == content, f"{label}: signed GET returned {code}, {len(got)} bytes")

    code, _ = status_of(urllib.request.Request(f"{origin}/{bucket}/{key}"))
    expect(code == 403, f"{label}: unsigned GET returned {code}, bucket must stay private")
    tampered = url[:-1] + ("0" if url[-1] != "0" else "1")  # last hex digit of X-Amz-Signature
    code, _ = status_of(urllib.request.Request(tampered))
    expect(code == 403, f"{label}: tampered signature returned {code}")

    # Server-side calls use the internal endpoint, not the browser origin.
    server = S3Storage(request=browser_request(origin), is_server=True)
    expect(server.s3_client.meta.endpoint_url == os.environ["AWS_S3_ENDPOINT_URL"], f"{label}: server endpoint")
    metadata = server.get_object_metadata(key)
    expect(metadata and metadata["ContentLength"] == len(content), f"{label}: internal HEAD failed: {metadata}")
    print(f"PASS {label}: POST {post['url']} 204, signed GET 200, unsigned 403, internal HEAD ok")


def canonical_host_only():
    """Django refuses Host headers outside ALLOWED_HOSTS before anything is signed."""
    from django.core.exceptions import DisallowedHost

    try:
        browser_request("http://attacker.example:8080").get_host()
    except DisallowedHost:
        print("PASS a non-canonical Host header is refused before signing")
        return
    fail("a non-canonical Host header was accepted; set ALLOWED_HOSTS to the canonical host")


def expect(condition, message):
    if not condition:
        fail(message)


def fail(message):
    print(f"FAIL {message}")
    sys.exit(1)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--origin", required=True, help="canonical origin served by the proxy, e.g. http://localhost:8080"
    )
    args = parser.parse_args()
    origin = args.origin.rstrip("/")
    django_setup()
    canonical_host_only()
    roundtrip(origin, "loopback")
    parts = urlsplit(origin)
    forward = Forward(parts.hostname, parts.port or 80)
    roundtrip(f"{parts.scheme}://{parts.hostname}:{forward.port}", "forwarded port")


if __name__ == "__main__":
    main()
