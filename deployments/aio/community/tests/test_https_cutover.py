# Copyright (c) Open Dash contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
"""Static and scripted checks of the bundle's move to HTTPS.

Run: python -m unittest discover -s deployments/aio/community/tests -p 'test_*.py' -v
Needs PyYAML and bash. `docker` is faked; nothing is started.
"""

import os
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

import yaml

from test_bundle import StartScriptTest

HERE = Path(__file__).resolve().parent
BUNDLE = HERE.parent
OVERRIDE = BUNDLE / "docker-compose.https.yml"
SCRIPT = BUNDLE / "https-cutover.sh"


class HttpsOverrideTest(unittest.TestCase):
    def setUp(self):
        self.aio = yaml.safe_load(OVERRIDE.read_text())["services"]["aio"]
        self.env = self.aio["environment"]

    def test_publishes_http_and_https_for_the_certificate(self):
        ports = [str(p) for p in self.aio["ports"]]
        self.assertTrue(any(p.endswith(":80:80") for p in ports), ports)
        self.assertTrue(any(p.endswith(":443:443") for p in ports), ports)

    def test_canonical_origin_is_https_on_the_domain(self):
        self.assertEqual(self.env["APP_PROTOCOL"], "https")
        self.assertRegex(self.env["WEB_URL"], r"^https://\$\{DOMAIN_NAME:\?")
        self.assertRegex(self.env["SITE_ADDRESS"], r"^\$\{DOMAIN_NAME:\?")

    def test_upload_urls_are_signed_https(self):
        # Caddy talks plain HTTP to the API, so the scheme must be forced or
        # signed upload URLs would be http:// on an https page.
        self.assertEqual(str(self.env["MINIO_ENDPOINT_SSL"]), "1")

    def test_certificates_survive_a_restart(self):
        mounts = [str(v) for v in self.aio["volumes"]]
        self.assertIn("caddy_data:/root/.local/share/caddy", mounts)
        self.assertIn("caddy_data", yaml.safe_load(OVERRIDE.read_text())["volumes"])


class StartScriptHttpsTest(unittest.TestCase):
    """start.sh with the override's environment."""

    BASE_ENV = StartScriptTest.BASE_ENV
    run_env_rewrite = StartScriptTest.run_env_rewrite

    HTTPS = {
        "DOMAIN_NAME": "pidash.example.com",
        "APP_PROTOCOL": "https",
        "WEB_URL": "https://pidash.example.com",
        "SITE_ADDRESS": "pidash.example.com",
        "MINIO_ENDPOINT_SSL": "1",
        "CERT_EMAIL": "email ops@example.com",
    }

    def test_https_origin_allows_no_http_origin(self):
        env = self.run_env_rewrite(self.HTTPS)
        origins = env["CORS_ALLOWED_ORIGINS"].split(",")
        self.assertIn("https://pidash.example.com", origins)
        # Any http: origin turns the Secure flag off on the session cookie.
        self.assertFalse([o for o in origins if o.startswith("http:")], origins)

    def test_tls_settings_reach_the_proxy_and_api(self):
        env = self.run_env_rewrite(self.HTTPS)
        self.assertEqual(env["MINIO_ENDPOINT_SSL"], "1")
        # Left to the container environment: the export would split it.
        self.assertNotIn("CERT_EMAIL", env)
        self.assertEqual(env["SITE_ADDRESS"], "pidash.example.com")

    def test_http_bundle_is_unchanged(self):
        env = self.run_env_rewrite({"WEB_URL": "http://localhost:8080"})
        self.assertEqual(env["MINIO_ENDPOINT_SSL"], "0")
        self.assertIn("http://localhost:8080", env["CORS_ALLOWED_ORIGINS"].split(","))


class CutoverScriptTest(unittest.TestCase):
    def run_script(self, *args, env_file=""):
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            bundle = tmp / "bundle"
            bundle.mkdir()
            (bundle / ".env").write_text(env_file)
            log = tmp / "docker.log"
            fake = tmp / "bin" / "docker"
            fake.parent.mkdir()
            fake.write_text(f'#!/bin/sh\necho "$*" >> "{log}"\n')
            fake.chmod(fake.stat().st_mode | stat.S_IEXEC)
            proc = subprocess.run(
                ["bash", str(SCRIPT), *args],
                env={"PATH": f"{fake.parent}:{os.environ['PATH']}", "PI_DASH_BUNDLE_DIR": str(bundle)},
                capture_output=True,
                text=True,
            )
            calls = log.read_text().splitlines() if log.exists() else []
            return proc, calls, (bundle / ".env").read_text()

    def test_refuses_without_a_public_domain(self):
        for args in ((), ("localhost",), ("127.0.0.1",), ("bad domain",)):
            proc, calls, _ = self.run_script(*args)
            self.assertNotEqual(proc.returncode, 0, args)
            self.assertEqual(calls, [], args)

    def test_switches_the_bundle_then_invalidates(self):
        proc, calls, env_file = self.run_script(
            "pidash.example.com", "--email", "ops@example.com", env_file="APP_RELEASE=v1\nDOMAIN_NAME=localhost\n"
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("DOMAIN_NAME=pidash.example.com", env_file.splitlines())
        self.assertIn("CERT_EMAIL=email ops@example.com", env_file.splitlines())
        self.assertIn("APP_RELEASE=v1", env_file.splitlines())
        self.assertNotIn("DOMAIN_NAME=localhost", env_file.splitlines())
        up = [c for c in calls if " up " in f" {c} "]
        self.assertEqual(len(up), 1, calls)
        self.assertIn("-f docker-compose.yml -f docker-compose.https.yml", up[0])
        cutover = [c for c in calls if "https_cutover" in c]
        self.assertEqual(len(cutover), 1, calls)
        self.assertIn("--yes", cutover[0])
        # The AIO image is Rust-only: no Python, no manage.py.
        self.assertIn("pidash-api ops https_cutover", cutover[0])
        self.assertNotIn("python", cutover[0])
        # The config switch happens first: nothing new is issued over HTTP.
        self.assertLess(calls.index(up[0]), calls.index(cutover[0]))
        self.assertIn("pidash auth login --url https://pidash.example.com", proc.stdout)


if __name__ == "__main__":
    unittest.main()
