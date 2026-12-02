# Copyright (c) Pi Dash contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
"""Static checks of the AIO compose bundle, its proxy routes and start.sh.

Run: python -m unittest discover -s deployments/aio/community/tests -p 'test_*.py' -v
Needs PyYAML and bash.
"""

import os
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

import yaml

HERE = Path(__file__).resolve().parent
BUNDLE = HERE.parent
ROOT = BUNDLE.parents[2]
COMPOSE = BUNDLE / "docker-compose.yml"
CADDYFILE = ROOT / "apps" / "proxy" / "Caddyfile.aio.ce"
DEPENDENCIES = ("pi-dash-db", "pi-dash-redis", "pi-dash-mq", "pi-dash-minio")


def load_compose():
    return yaml.safe_load(COMPOSE.read_text())


class ComposeBundleTest(unittest.TestCase):
    def setUp(self):
        self.compose = load_compose()
        self.services = self.compose["services"]

    def test_has_its_own_compose_project(self):
        self.assertEqual(self.compose.get("name"), "pi-dash-aio")

    def test_runs_every_dependency_locally(self):
        for name in ("aio", "pi-dash-bucket", *DEPENDENCIES):
            self.assertIn(name, self.services)

    def test_every_image_is_pinned(self):
        for name, service in self.services.items():
            image = service["image"]
            repository, _, tag = image.split("@")[0].rpartition(":")
            self.assertTrue(repository and tag, f"{name}: {image} has no tag")
            self.assertNotIn(tag, ("latest", "stable"), f"{name}: {image} floats")
        for name in ("pi-dash-minio", "pi-dash-bucket"):
            self.assertRegex(self.services[name]["image"], r"@sha256:[0-9a-f]{64}$")

    def test_aio_release_must_be_chosen(self):
        self.assertIn("${APP_RELEASE:?", self.services["aio"]["image"])

    def test_only_the_proxy_is_published_and_only_on_loopback(self):
        for name, service in self.services.items():
            if name != "aio":
                self.assertNotIn("ports", service, f"{name} must not publish ports")
        ports = self.services["aio"]["ports"]
        self.assertEqual(len(ports), 1)
        self.assertTrue(str(ports[0]).startswith("127.0.0.1:"), ports[0])
        self.assertTrue(str(ports[0]).endswith(":80"), ports[0])

    def test_state_lives_in_named_volumes(self):
        volumes = self.compose["volumes"]
        for name in DEPENDENCIES:
            mounts = self.services[name].get("volumes", [])
            self.assertEqual(len(mounts), 1, name)
            self.assertIn(mounts[0].split(":")[0], volumes, name)

    def test_aio_uses_local_minio_with_a_separate_internal_endpoint(self):
        env = self.services["aio"]["environment"]
        self.assertEqual(str(env["USE_MINIO"]), "1")
        self.assertEqual(env["AWS_S3_ENDPOINT_URL"], "http://pi-dash-minio:9000")
        self.assertEqual(env["MINIO_UPSTREAM"], "pi-dash-minio:9000")
        self.assertEqual(env["AWS_S3_BUCKET_NAME"], "${AWS_S3_BUCKET_NAME:-uploads}")
        for key in ("DATABASE_URL", "REDIS_URL", "AMQP_URL"):
            self.assertRegex(env[key], r"@?pi-dash-(db|redis|mq):", key)

    def test_canonical_origin_is_loopback_by_default(self):
        env = self.services["aio"]["environment"]
        self.assertEqual(env["DOMAIN_NAME"], "${DOMAIN_NAME:-localhost}")
        self.assertEqual(env["WEB_URL"], "http://${DOMAIN_NAME:-localhost}:${PI_DASH_HTTP_PORT:-8080}")
        # Django rejects other Host headers, so browser URLs are only ever
        # signed for the canonical host.
        self.assertEqual(env["ALLOWED_HOSTS"], "${DOMAIN_NAME:-localhost},localhost")
        self.assertIn("${PI_DASH_HTTP_PORT:-8080}", self.services["aio"]["ports"][0])

    def test_the_loopback_address_is_sent_to_the_canonical_origin(self):
        # The port is published on 127.0.0.1; a browser there is redirected
        # to WEB_URL instead of getting 400 DisallowedHost.
        self.assertTrue(self.services["aio"]["ports"][0].startswith("127.0.0.1:"))
        self.assertEqual(self.services["aio"]["environment"]["REDIRECT_LOOPBACK_IP"], "1")

    def test_secrets_are_required_not_defaulted(self):
        env = self.services["aio"]["environment"]
        for key in ("SECRET_KEY", "LIVE_SERVER_SECRET_KEY", "AWS_SECRET_ACCESS_KEY"):
            self.assertRegex(str(env[key]), r"^\$\{[A-Z_]+:\?", key)

    def test_aio_starts_after_dependencies_and_bucket(self):
        depends = self.services["aio"]["depends_on"]
        for name in ("pi-dash-db", "pi-dash-redis", "pi-dash-mq"):
            self.assertEqual(depends[name]["condition"], "service_healthy", name)
            self.assertIn("healthcheck", self.services[name], name)
        self.assertEqual(depends["pi-dash-bucket"]["condition"], "service_completed_successfully")

    def test_bucket_bootstrap_is_idempotent_and_keeps_secrets_out_of_arguments(self):
        bucket = self.services["pi-dash-bucket"]
        command = " ".join(bucket["entrypoint"]) + " " + " ".join(bucket.get("command", []))
        self.assertRegex(command, r"mc mb (-p|--ignore-existing)")
        self.assertNotIn("AWS_SECRET_ACCESS_KEY", command)
        self.assertNotIn("alias set", command)
        self.assertIn("MC_HOST_local", bucket["environment"])
        self.assertEqual(bucket.get("restart"), "on-failure")

    def test_broker_keeps_its_node_name_across_recreation(self):
        # RabbitMQ keys its state directory by node name, which defaults to
        # the container hostname; a recreated container must reopen it.
        broker = self.services["pi-dash-mq"]
        self.assertEqual(broker.get("hostname"), "pi-dash-mq")

    def test_bucket_secret_constraint_is_documented(self):
        # MC_HOST_local carries the secret unencoded in a URL.
        self.assertIn("URL-safe", COMPOSE.read_text().split("services:")[0])

    def test_url_secrets_constraint_is_documented(self):
        # DATABASE_URL, AMQP_URL and MC_HOST_local carry these unencoded.
        header = COMPOSE.read_text().split("services:")[0]
        readme = (BUNDLE / "README.md").read_text()
        for key in ("POSTGRES_PASSWORD", "RABBITMQ_PASSWORD", "AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY"):
            self.assertRegex(header, rf"{key}[^.]*URL-safe|URL-safe[^.]*{key}", key)
            self.assertRegex(readme, rf"`{key}`[^.]*URL-safe|URL-safe[^.]*`{key}`", key)


class AioReleaseCompatibilityTest(unittest.TestCase):
    """Images built before the bundle existed are refused before aio starts."""

    def setUp(self):
        self.services = load_compose()["services"]
        self.check = self.services["pi-dash-aio-check"]

    def test_check_runs_the_chosen_aio_image_before_aio(self):
        self.assertEqual(self.check["image"], self.services["aio"]["image"])
        self.assertEqual(self.check.get("restart"), "no")
        self.assertNotIn("ports", self.check)
        depends = self.services["aio"]["depends_on"]
        self.assertEqual(depends["pi-dash-aio-check"]["condition"], "service_completed_successfully")

    def run_marker_step(self, backend_marker):
        # The Dockerfile step that writes the contract, run against a fake
        # copied backend: the contract follows the backend's own capability
        # file, not the wrapper being rebuilt with an older PI_DASH_VERSION.
        dockerfile = (BUNDLE / "Dockerfile").read_text()
        steps = [line for line in dockerfile.splitlines() if line.startswith("RUN ") and "/app/compose-bundle" in line]
        self.assertEqual(len(steps), 1, steps)
        with tempfile.TemporaryDirectory() as tmp:
            backend = Path(tmp) / "backend" / "pi_dash"
            backend.mkdir(parents=True)
            if backend_marker is not None:
                (backend / "aio_compose_bundle").write_text(backend_marker)
            out = Path(tmp) / "compose-bundle"
            script = steps[0][4:].replace("/app/backend", str(backend.parent)).replace("/app/compose-bundle", str(out))
            result = subprocess.run(["sh", "-c", script], capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            return out.read_text() if out.exists() else None

    def test_image_declares_the_contract_only_for_a_capable_backend(self):
        self.assertEqual(self.run_marker_step("1\n"), "1\n")
        self.assertIsNone(self.run_marker_step(None))
        self.assertIsNone(self.run_marker_step("0\n"))

    def test_backend_ships_its_capability_file(self):
        # Dockerfile.api copies pi_dash/ to /code, which the AIO image copies
        # to /app/backend.
        self.assertEqual((ROOT / "apps/api/pi_dash/aio_compose_bundle").read_text(), "1\n")
        self.assertIn("COPY pi_dash pi_dash/", (ROOT / "apps/api/Dockerfile.api").read_text())

    def run_check(self, marker):
        # The check exactly as Compose hands it to /bin/sh ($$ is a literal $).
        script = self.check["command"][0].replace("$$", "$")
        self.assertEqual(self.check["entrypoint"], ["/bin/sh", "-c"])
        self.assertIn("/app/compose-bundle", script)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "compose-bundle"
            if marker is not None:
                path.write_text(marker)
            script = script.replace("/app/compose-bundle", str(path))
            env = {"PATH": os.environ["PATH"], **{k: str(v) for k, v in self.check["environment"].items()}}
            env["APP_RELEASE"] = "v1.2.3"
            return subprocess.run(
                ["sh", "-c", script],
                env=env,
                capture_output=True,
                text=True,
            )

    def test_an_image_without_the_contract_is_refused_clearly(self):
        for marker in (None, "0\n"):
            result = self.run_check(marker)
            self.assertNotEqual(result.returncode, 0, marker)
            self.assertIn("airepublic/pi-dash-aio-community:v1.2.3", result.stderr)
            self.assertIn("APP_RELEASE", result.stderr)

    def test_an_image_with_the_contract_passes(self):
        result = self.run_check("1\n")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_quick_start_names_the_first_supported_release(self):
        readme = (BUNDLE / "README.md").read_text()
        section = readme[readme.index("## Compose Bundle") : readme.index("## Prerequisites")]
        self.assertIn("first supported release", section)
        self.assertIn("pi-dash-aio-check", section)


class E2EOverrideTest(unittest.TestCase):
    def test_bind_mounts_resolve_from_the_bundle_directory(self):
        # Compose resolves every file's relative paths from the first file's
        # directory; a missing source is created as an empty directory.
        override = yaml.safe_load((HERE / "e2e.override.yml").read_text())
        for name, service in override["services"].items():
            for volume in service.get("volumes", []):
                source = volume.split(":")[0]
                if source.startswith("."):
                    path = (BUNDLE / source).resolve()
                    self.assertTrue(path.is_file(), f"{name}: {source} -> {path}")

    def test_stand_in_serves_the_loopback_redirect_like_the_bundle(self):
        override = yaml.safe_load((HERE / "e2e.override.yml").read_text())
        env = override["services"]["proxy-under-test"]["environment"]
        self.assertEqual(env["REDIRECT_LOOPBACK_IP"], "1")
        self.assertEqual(env["DOMAIN_NAME"], "localhost")
        self.assertEqual(env["WEB_URL"], "http://localhost:${PI_DASH_HTTP_PORT:-8080}")
        self.assertIn("--loopback-redirect", (HERE / "e2e.sh").read_text())


class ProxyBucketRouteTest(unittest.TestCase):
    def setUp(self):
        self.text = CADDYFILE.read_text()

    def block(self, opener):
        match = re.search(r"\n(\s*)" + re.escape(opener) + r" \{\n(.*?)\n\1\}", self.text, re.S)
        self.assertIsNotNone(match, f"no {opener} block")
        return match.group(2)

    def test_uploads_are_posts_to_the_bucket_root(self):
        matcher = self.block("@object_upload")
        self.assertIn("method POST", matcher)
        self.assertRegex(matcher, r"path /\{\$BUCKET_NAME\}\n")
        self.assertIn('expression `{env.USE_MINIO} == "1"`', matcher)

    def test_downloads_need_a_signature(self):
        # A workspace slug equal to the bucket name keeps its pages: only
        # signed object requests go to MinIO.
        matcher = self.block("@object_download")
        self.assertIn("method GET HEAD", matcher)
        self.assertIn("path /{$BUCKET_NAME}/*", matcher)
        self.assertIn("query X-Amz-Signature=*", matcher)
        self.assertIn('expression `{env.USE_MINIO} == "1"`', matcher)

    def test_both_route_to_minio_unchanged_and_sandboxed(self):
        for name in ("&(object_upload)", "&(object_download)"):
            upstream = self.block(name)
            self.assertIn("reverse_proxy {$MINIO_UPSTREAM:pi-dash-minio:9000}", upstream, name)
            for directive in ("header_up", "rewrite", "uri ", "handle_path", "strip_prefix"):
                self.assertNotIn(directive, upstream, name)
            # Objects are untrusted: an SVG or HTML opened as a document must
            # not run script on the application origin.
            csp = re.search(r'header_down Content-Security-Policy "([^"]*)"', upstream)
            self.assertIsNotNone(csp, name)
            self.assertIn("sandbox", csp.group(1), name)
            self.assertIn("default-src 'none'", csp.group(1), name)
            self.assertIn("header_down X-Content-Type-Options nosniff", upstream, name)

    def test_upload_body_limit_leaves_room_for_the_multipart_envelope(self):
        # The signed policy caps the file itself; the proxy caps the whole
        # request, so the upload route gets the larger envelope limit.
        snippet = self.text[self.text.index("(pi_dash_proxy)") :]
        self.assertRegex(snippet, r"request_body @not_object_upload \{\n\s*max_size \{\$FILE_SIZE_LIMIT\}")
        # A default keeps the shipped Caddyfile valid where start.sh has not
        # set the key (self-host-checks validates it with FILE_SIZE_LIMIT only).
        self.assertIn("max_size {$OBJECT_UPLOAD_MAX_SIZE:6291456}", self.block("&(object_upload)"))
        not_upload = self.block("@not_object_upload")
        for condition in ("method POST", "path /{$BUCKET_NAME}", 'expression `{env.USE_MINIO} == "1"`'):
            self.assertIn(condition, not_upload)

    def test_route_wins_over_every_app_route(self):
        # Caddy sorts `handle` blocks by path length, so a bucket named like
        # an app route (`api`) would lose to it. `invoke` runs before any
        # `handle`, whatever the bucket is called.
        snippet = self.text[self.text.index("(pi_dash_proxy)") :]
        self.assertIn("invoke @object_upload object_upload", snippet)
        self.assertIn("invoke @object_download object_download", snippet)
        self.assertNotIn("handle @object_", self.text)


class ProxyLoopbackRedirectTest(unittest.TestCase):
    def test_loopback_ip_redirects_to_the_web_url(self):
        text = CADDYFILE.read_text()
        snippet = text[text.index("(pi_dash_proxy)") :]
        matcher = re.search(r"@loopback_ip \{\n(.*?)\n\s*\}", snippet, re.S)
        self.assertIsNotNone(matcher)
        self.assertIn("host 127.0.0.1", matcher.group(1))
        # Opt-in (the compose bundle), and never a loop when 127.0.0.1 is
        # itself the canonical host.
        self.assertIn('{env.REDIRECT_LOOPBACK_IP} == "1"', matcher.group(1))
        self.assertIn('{env.DOMAIN_NAME} != "127.0.0.1"', matcher.group(1))
        self.assertIn("redir @loopback_ip {$WEB_URL}{uri}", snippet)

    def test_only_reads_are_redirected(self):
        # A 302 turns a POST into a body-less GET; writes get Django's 400.
        text = CADDYFILE.read_text()
        snippet = text[text.index("(pi_dash_proxy)") :]
        matcher = re.search(r"@loopback_ip \{\n(.*?)\n\s*\}", snippet, re.S)
        self.assertIn("method GET HEAD", matcher.group(1))


class StartScriptTest(unittest.TestCase):
    """start.sh's env rewrite, sourced so supervisord does not start."""

    BASE_ENV = {
        "DOMAIN_NAME": "localhost",
        "DATABASE_URL": "postgresql://u:p@pi-dash-db:5432/pi_dash",
        "REDIS_URL": "redis://pi-dash-redis:6379/",
        "AMQP_URL": "amqp://u:p@pi-dash-mq:5672/pi_dash",
        "AWS_REGION": "us-east-1",
        "AWS_ACCESS_KEY_ID": "key",
        "AWS_SECRET_ACCESS_KEY": "secret",
        "AWS_S3_BUCKET_NAME": "uploads",
        "SECRET_KEY": "s",
        "LIVE_SERVER_SECRET_KEY": "l",
    }

    def run_env_rewrite(self, extra):
        with tempfile.TemporaryDirectory() as tmp:
            shutil.copy(BUNDLE / "variables.env", Path(tmp) / "pi_dash.env")
            env = {"PATH": os.environ["PATH"], **self.BASE_ENV, **extra}
            subprocess.run(
                ["bash", "-ec", f'source "{BUNDLE / "start.sh"}"; update_env_file'],
                cwd=tmp,
                env=env,
                check=True,
                capture_output=True,
            )
            pairs = {}
            for line in (Path(tmp) / "pi_dash.env").read_text().splitlines():
                if "=" in line and not line.startswith("#"):
                    key, _, value = line.partition("=")
                    pairs[key] = value
            return pairs

    def test_minio_mode_is_kept(self):
        env = self.run_env_rewrite({"USE_MINIO": "1", "AWS_S3_ENDPOINT_URL": "http://pi-dash-minio:9000"})
        self.assertEqual(env["USE_MINIO"], "1")
        self.assertEqual(env["AWS_S3_ENDPOINT_URL"], "http://pi-dash-minio:9000")

    def test_external_s3_stays_the_default(self):
        env = self.run_env_rewrite({})
        self.assertEqual(env["USE_MINIO"], "0")
        self.assertEqual(env["AWS_S3_ENDPOINT_URL"], "https://s3.us-east-1.amazonaws.com")

    def test_canonical_origin_with_a_port(self):
        env = self.run_env_rewrite({"WEB_URL": "http://localhost:8080"})
        self.assertEqual(env["WEB_URL"], "http://localhost:8080")
        self.assertIn("http://localhost:8080", env["CORS_ALLOWED_ORIGINS"].split(","))

    def test_upload_envelope_limit_is_the_file_limit_plus_one_mib(self):
        self.assertEqual(self.run_env_rewrite({})["OBJECT_UPLOAD_MAX_SIZE"], str(5242880 + 1048576))
        env = self.run_env_rewrite({"FILE_SIZE_LIMIT": "10485760"})
        self.assertEqual(env["OBJECT_UPLOAD_MAX_SIZE"], str(10485760 + 1048576))

    def test_upload_envelope_limit_reads_the_file_limit_as_decimal(self):
        # Django parses FILE_SIZE_LIMIT as decimal; bash would read 0-prefixed
        # values as octal (08000000 aborts, 010000000 is 2097152).
        for value in ("08000000", "010000000"):
            env = self.run_env_rewrite({"FILE_SIZE_LIMIT": value})
            self.assertEqual(env["OBJECT_UPLOAD_MAX_SIZE"], str(int(value) + 1048576), value)

    def test_header_prints_without_a_terminal(self):
        # `docker compose up -d` gives the entrypoint no TTY and no TERM.
        result = subprocess.run(
            ["bash", "-ec", f'source "{BUNDLE / "start.sh"}"; print_header; echo after-header'],
            env={"PATH": os.environ["PATH"]},
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("after-header", result.stdout)

    def test_origin_defaults_to_the_domain(self):
        env = self.run_env_rewrite({})
        self.assertEqual(env["WEB_URL"], "http://localhost")

    def test_web_url_must_be_a_bare_origin(self):
        # WEB_URL is written into pi_dash.env by sed and becomes a CORS origin,
        # so anything but scheme://host[:port] is refused before it is written.
        for value in ("http://localhost:8080/app", "localhost:8080", "http://a|b", "http://a&b", "ftp://x"):
            with self.assertRaises(subprocess.CalledProcessError, msg=value):
                self.run_env_rewrite({"WEB_URL": value})
        for value in ("http://localhost:8080", "https://pi.example.com", "http://[::1]:8080"):
            self.assertEqual(self.run_env_rewrite({"WEB_URL": value})["WEB_URL"], value)


class WorkflowTest(unittest.TestCase):
    WORKFLOW = ROOT / ".github" / "workflows" / "aio-bundle-checks.yml"

    def setUp(self):
        self.workflow = yaml.safe_load(self.WORKFLOW.read_text())

    def test_token_is_read_only(self):
        self.assertEqual(self.workflow["permissions"], {"contents": "read"})

    def test_runs_when_a_backend_file_the_bundle_relies_on_changes(self):
        # PyYAML reads the bare `on:` key as True.
        triggers = self.workflow[True]
        for event in ("pull_request", "push"):
            paths = triggers[event]["paths"]
            for path in (
                "apps/api/pi_dash/settings/storage.py",
                "apps/api/pi_dash/authentication/adapter/base.py",
                "apps/api/pi_dash/bgtasks/export_task.py",
                "apps/api/pi_dash/aio_compose_bundle",
            ):
                self.assertIn(path, paths, f"{event}: {path}")


if __name__ == "__main__":
    unittest.main()
