# Copyright (c) Open Dash contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
"""Browser upload and download through the AIO proxy, against real MinIO.

Signs with the backend's own S3Storage, exactly as an upload request on the
canonical origin would, then acts as the browser: a multipart POST of the
presigned fields to the bucket root (also of a file at exactly
FILE_SIZE_LIMIT), and a GET of the signed URL, which must come back
sandboxed. Unsigned GETs under the bucket path are the web app's (a
workspace may share the bucket's name), never MinIO's. The same
round trip then runs through a byte-for-byte TCP forward on another local
port, which is what an SSH forward (``ssh -L``) gives a browser.

Needs a running proxy (``--origin``) that serves apps/proxy/Caddyfile.aio.ce
and MinIO behind it with the bucket already created, and the backend's
requirements installed. The storage settings come from the environment:
USE_MINIO=1, AWS_ACCESS_KEY_ID, AWS_SECRET_ACCESS_KEY, AWS_S3_BUCKET_NAME,
AWS_REGION, AWS_S3_ENDPOINT_URL (the internal endpoint), ALLOWED_HOSTS and
FILE_SIZE_LIMIT (default 5242880).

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


def fetch(request):
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            return response.status, response.headers, response.read()
    except urllib.error.HTTPError as error:
        return error.code, error.headers, error.read()


def status_of(request):
    code, _, body = fetch(request)
    return code, body


def from_minio(headers):
    # MinIO stamps every response, errors included, with a request id.
    return "x-amz-request-id" in {name.lower() for name in headers}


def post_object(storage, key, content, signed_size):
    post = storage.generate_presigned_post(key, "image/png", signed_size)
    body, content_type = multipart(post["fields"], "photo.png", content, "image/png")
    code, text = status_of(
        urllib.request.Request(post["url"], data=body, method="POST", headers={"Content-Type": content_type})
    )
    return post, code, text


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

    post, code, text = post_object(storage, key, content, len(content))
    expect(post["url"] == f"{origin}/{bucket}", f"{label}: POST target {post['url']} is not the bucket root")
    expect(code == 204, f"{label}: presigned POST returned {code}: {text[:300]!r}")

    url = storage.generate_presigned_url(key)
    expect(url.startswith(f"{origin}/{bucket}/{key}?"), f"{label}: signed GET is not path-style on {origin}")
    code, headers, got = fetch(urllib.request.Request(url))
    expect(code == 200 and got == content, f"{label}: signed GET returned {code}, {len(got)} bytes")
    csp = headers.get("Content-Security-Policy", "")
    expect("sandbox" in csp and "default-src 'none'" in csp, f"{label}: object not sandboxed, CSP {csp!r}")
    expect(headers.get("X-Content-Type-Options") == "nosniff", f"{label}: object served without nosniff")

    for path in (f"/{bucket}/{key}", f"/{bucket}", f"/{bucket}/projects"):
        code, headers, got = fetch(urllib.request.Request(f"{origin}{path}"))
        expect(not from_minio(headers), f"{label}: unsigned GET {path} reached MinIO ({code})")
        expect(got != content, f"{label}: unsigned GET {path} returned the object")
    tampered = url[:-1] + ("0" if url[-1] != "0" else "1")  # last hex digit of X-Amz-Signature
    code, _ = status_of(urllib.request.Request(tampered))
    expect(code == 403, f"{label}: tampered signature returned {code}")

    # The multipart envelope must fit through the proxy for a file at the
    # limit; the signed policy, not the proxy, refuses anything larger.
    limit = int(os.environ.get("FILE_SIZE_LIMIT", "5242880"))
    _, code, text = post_object(storage, f"aio-e2e/{uuid.uuid4().hex}-limit.png", secrets.token_bytes(limit), limit)
    expect(code == 204, f"{label}: POST of a file at FILE_SIZE_LIMIT returned {code}: {text[:300]!r}")
    big = secrets.token_bytes(limit + 1)
    _, code, text = post_object(storage, f"aio-e2e/{uuid.uuid4().hex}-big.png", big, limit)
    expect(code == 400 and b"EntityTooLarge" in text, f"{label}: POST over the signed limit returned {code}")

    # Server-side calls use the internal endpoint, not the browser origin.
    server = S3Storage(request=browser_request(origin), is_server=True)
    expect(server.s3_client.meta.endpoint_url == os.environ["AWS_S3_ENDPOINT_URL"], f"{label}: server endpoint")
    metadata = server.get_object_metadata(key)
    expect(metadata and metadata["ContentLength"] == len(content), f"{label}: internal HEAD failed: {metadata}")
    print(
        f"PASS {label}: POST {post['url']} 204 (also at FILE_SIZE_LIMIT, 400 above it), signed GET 200 "
        "sandboxed, unsigned GETs not MinIO's, tampered 403, internal HEAD ok"
    )


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


def loopback_redirect(origin):
    """http://127.0.0.1:<port> sends reads to the canonical origin, never writes."""
    parts = urlsplit(origin)
    loopback = f"{parts.scheme}://127.0.0.1:{parts.port or 80}"
    opener = urllib.request.build_opener(NoRedirect)
    target = "/projects/x?tab=1"
    for method in ("GET", "HEAD"):
        try:
            opener.open(urllib.request.Request(f"{loopback}{target}", method=method), timeout=30)
            fail(f"{method} on {loopback} was not redirected")
        except urllib.error.HTTPError as error:
            expect(error.code == 302, f"{method} on {loopback} returned {error.code}")
            location = error.headers.get("Location")
            expect(location == f"{origin}{target}", f"{method} on {loopback} redirected to {location}")
    try:
        code = opener.open(urllib.request.Request(f"{loopback}/api/", data=b"x", method="POST"), timeout=30).status
    except urllib.error.HTTPError as error:
        code = error.code
    expect(code != 302, f"POST on {loopback} was redirected (the body would be dropped)")
    print(f"PASS GET and HEAD on {loopback} redirect to {origin} with path and query; POST is not redirected")


def canonical_host_only():
    """S3Storage refuses Host headers outside ALLOWED_HOSTS before anything is signed."""
    from django.core.exceptions import DisallowedHost

    from pi_dash.settings.storage import S3Storage

    try:
        S3Storage(request=browser_request("http://attacker.example:8080"))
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
    parser.add_argument(
        "--loopback-redirect",
        action="store_true",
        help="also check that http://127.0.0.1:<port> redirects to the origin (REDIRECT_LOOPBACK_IP=1)",
    )
    args = parser.parse_args()
    origin = args.origin.rstrip("/")
    django_setup()
    canonical_host_only()
    roundtrip(origin, "loopback")
    if args.loopback_redirect:
        loopback_redirect(origin)
    parts = urlsplit(origin)
    forward = Forward(parts.hostname, parts.port or 80)
    roundtrip(f"{parts.scheme}://{parts.hostname}:{forward.port}", "forwarded port")


if __name__ == "__main__":
    main()
