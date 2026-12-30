# Copyright (c) 2023-present AI Republic, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.

"""Behaviour tests for `./setup.sh quickstart`.

Docker is replaced by a fake on PATH, so these run anywhere with bash and
python3:  python3 -m unittest discover -s deployments/quickstart/tests
"""

import os
import re
import signal
import socket
import stat
import subprocess
import tempfile
import time
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[3]
SETUP = REPO / "setup.sh"
SECRET_KEYS = (
    "SECRET_KEY",
    "LIVE_SERVER_SECRET_KEY",
    "POSTGRES_PASSWORD",
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
)

# Fake docker. Every call is logged (one argv per line). `compose ... up`
# behaviour is chosen by FAKE_UP: ok, hang (until killed), leak (prints the
# env files it was given and a signed URL, like a noisy container log).
FAKE_DOCKER = r"""#!/bin/bash
printf '%s\n' "$*" >> "$FAKE_LOG"
if [ "$1" = "info" ]; then
  [ -n "$FAKE_NO_DAEMON" ] && { echo "Cannot connect to the Docker daemon" >&2; exit 1; }
  case "$*" in
    *MemTotal*) echo "${FAKE_MEM:-8589934592}" ;;
    *DockerRootDir*) echo "${FAKE_ROOT:-/nonexistent-docker-root}" ;;
  esac
  exit 0
fi
if [ "$1" = "volume" ]; then
  [ -n "$FAKE_VOLUMES" ] && echo "opendash-quickstart_pgdata"
  exit 0
fi
if [ "$1" = "compose" ]; then
  [ -n "$FAKE_NO_COMPOSE" ] && { echo "docker: 'compose' is not a docker command." >&2; exit 1; }
  case "$*" in
    *" version"*) echo "Docker Compose version v2.29.0"; exit 0 ;;
    *" ps "*) [ -f "$FAKE_RUNNING" ] && echo "abc123"; exit 0 ;;
    *" up "*)
      case "${FAKE_UP:-ok}" in
        hang) echo "starting"; touch "$FAKE_RUNNING"; while :; do sleep 0.1; done ;;
        leak)
          prev=""
          for a in "$@"; do
            [ "$prev" = "--env-file" ] && { cat "$a"; cat "$a" >&2; }
            prev="$a"
          done
          echo "GET /uploads/a.png?X-Amz-Credential=AKIAEXAMPLE%2F2026&X-Amz-Signature=deadbeefcafe0123 200"
          ;;
      esac
      touch "$FAKE_RUNNING"; exit 0 ;;
  esac
  exit 0
fi
exit 0
"""


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def lock_id(pid):
    """What quickstart writes into its lock: pid and process start time."""
    start = subprocess.run(["ps", "-o", "lstart=", "-p", str(pid)],
                           capture_output=True, text=True).stdout
    return f"{pid} {' '.join(start.split())}"


def read_env(path):
    out = {}
    for line in Path(path).read_text().splitlines():
        if "=" in line and not line.startswith("#"):
            k, v = line.split("=", 1)
            out[k] = v
    return out


class QuickstartTest(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="pidash-qs-"))
        self.bin = self.tmp / "bin"
        self.bin.mkdir()
        fake = self.bin / "docker"
        fake.write_text(FAKE_DOCKER)
        fake.chmod(0o755)
        self.home = self.tmp / "install"
        self.log = self.tmp / "docker.log"
        self.port = free_port()
        self.env = {
            "PATH": f"{self.bin}:{os.environ['PATH']}",
            "HOME": str(self.tmp / "home"),
            "PIDASH_QUICKSTART_HOME": str(self.home),
            "PIDASH_QUICKSTART_MIN_DISK_MB": "1",
            "FAKE_LOG": str(self.log),
            "FAKE_RUNNING": str(self.tmp / "running"),
        }

    def run_qs(self, *args, extra=None, timeout=30):
        env = dict(self.env, **(extra or {}))
        return subprocess.run(
            ["bash", str(SETUP), "quickstart", "--port", str(self.port), *args],
            env=env, capture_output=True, text=True, timeout=timeout, cwd=self.tmp,
        )

    def env_file(self):
        return self.home / "opendash.env"

    def docker_calls(self):
        return self.log.read_text().splitlines() if self.log.exists() else []

    # --- preflight -------------------------------------------------------

    def assert_preflight_fails(self, needle, extra):
        r = self.run_qs(extra=extra)
        self.assertNotEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn(needle, (r.stdout + r.stderr).lower())
        self.assertFalse(self.home.exists(), "preflight failure must not write anything")
        self.assertFalse(any(" up " in c for c in self.docker_calls()))

    def test_preflight_requires_compose(self):
        self.assert_preflight_fails("compose", {"FAKE_NO_COMPOSE": "1"})

    def test_preflight_requires_daemon(self):
        self.assert_preflight_fails("daemon", {"FAKE_NO_DAEMON": "1"})

    def test_preflight_requires_memory(self):
        self.assert_preflight_fails("memory", {"FAKE_MEM": str(1024 ** 3)})

    def test_preflight_requires_disk(self):
        self.assert_preflight_fails("disk", {"PIDASH_QUICKSTART_MIN_DISK_MB": str(10 ** 12)})

    def test_preflight_rejects_unsupported_arch(self):
        uname = self.bin / "uname"
        uname.write_text('#!/bin/bash\necho riscv64\n')
        uname.chmod(0o755)
        self.assert_preflight_fails("architecture", {})

    def test_preflight_rejects_busy_port(self):
        with socket.socket() as s:
            s.bind(("127.0.0.1", self.port))
            s.listen()
            self.assert_preflight_fails(str(self.port), {})

    def test_refuses_install_dir_inside_checkout(self):
        r = self.run_qs(extra={"PIDASH_QUICKSTART_HOME": str(REPO / ".pidash-qs-test")})
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("outside", (r.stdout + r.stderr).lower())
        self.assertFalse((REPO / ".pidash-qs-test").exists())

    # --- secrets and files ----------------------------------------------

    def test_first_run_creates_owner_only_secrets(self):
        r = self.run_qs()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(stat.S_IMODE(self.home.stat().st_mode), 0o700)
        self.assertEqual(stat.S_IMODE(self.env_file().stat().st_mode), 0o600)
        env = read_env(self.env_file())
        for key in SECRET_KEYS:
            self.assertRegex(env.get(key, ""), r"^[0-9a-f]{40,}$", key)
        self.assertEqual(len({env[k] for k in SECRET_KEYS}), len(SECRET_KEYS))
        self.assertIn(env["POSTGRES_PASSWORD"], env["DATABASE_URL"])
        self.assertEqual(env["WEB_URL"], f"http://localhost:{self.port}")
        # The active system has no message broker (NEWPIDASH-383).
        self.assertNotIn("RABBITMQ_PASSWORD", env)
        self.assertNotIn("AMQP_URL", env)
        # The assistant key is a Fernet key, not hex.
        self.assertRegex(env.get("ASSISTANT_ENCRYPTION_KEY", ""), r"^[A-Za-z0-9_-]{43}=$")

    def test_publishes_on_loopback_only(self):
        # The default stack publishes the proxy on every interface; the
        # quickstart adds an override that replaces those ports with ones on
        # LISTEN_ADDRESS, and sets that to 127.0.0.1. A fresh install's
        # god-mode page is open until someone creates the admin.
        override = REPO / "deployments/quickstart/loopback.compose.yml"
        text = override.read_text()
        self.assertIn("  proxy:\n    ports: !override\n", text)
        entries = text.split("ports: !override\n", 1)[1].split("      - ")[1:]
        self.assertEqual(sorted(re.search(r"target: (\d+)", e).group(1) for e in entries), ["443", "80"])
        for entry in entries:
            self.assertIn("host_ip: ${LISTEN_ADDRESS:-127.0.0.1}\n", entry)
        r = self.run_qs()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(read_env(self.env_file())["LISTEN_ADDRESS"], "127.0.0.1")
        self.assertIn("127.0.0.1", r.stdout)
        up = [c for c in self.docker_calls() if c.startswith("compose") and " up " in c]
        self.assertTrue(up)
        for call in up:
            self.assertIn(f"-f {REPO}/deployments/cli/community/docker-compose.yml -f {override}", call)

    def test_preflight_requires_compose_with_override_support(self):
        self.bin.joinpath("docker").write_text(FAKE_DOCKER.replace("v2.29.0", "v2.24.3"))
        self.assert_preflight_fails("2.24.4", {})

    def test_loopback_is_added_on_rerun_and_a_chosen_address_is_kept(self):
        self.home.mkdir(mode=0o700)
        self.env_file().write_text("APP_DOMAIN=localhost\n")
        self.env_file().chmod(0o600)
        self.assertEqual(self.run_qs().returncode, 0)
        self.assertEqual(read_env(self.env_file())["LISTEN_ADDRESS"], "127.0.0.1")
        text = self.env_file().read_text().replace("LISTEN_ADDRESS=127.0.0.1", "LISTEN_ADDRESS=0.0.0.0")
        self.env_file().write_text(text)
        r = self.run_qs()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(read_env(self.env_file())["LISTEN_ADDRESS"], "0.0.0.0")
        self.assertIn("0.0.0.0", r.stdout)

    def test_secrets_never_in_argv_or_output(self):
        r = self.run_qs()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        env = read_env(self.env_file())
        seen = r.stdout + r.stderr + self.log.read_text()
        for key in (*SECRET_KEYS, "ASSISTANT_ENCRYPTION_KEY"):
            self.assertNotIn(env[key], seen, key)

    def test_rerun_keeps_secrets_and_volumes(self):
        self.assertEqual(self.run_qs().returncode, 0)
        first = read_env(self.env_file())
        r = self.run_qs()  # stack now "running": port check is skipped
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        kept = (*SECRET_KEYS, "ASSISTANT_ENCRYPTION_KEY")
        self.assertEqual({k: read_env(self.env_file())[k] for k in kept},
                         {k: first[k] for k in kept})
        calls = self.docker_calls()
        compose = [c for c in calls if c.startswith("compose") and c != "compose version"]
        self.assertTrue(all("-p opendash-quickstart" in c for c in compose), compose)
        for c in calls:
            self.assertNotRegex(c, r"\bdown\b|volume (rm|prune)|--volumes|-v\b|"
                                   r"--renew-anon-volumes|system prune")

    def test_partial_file_keeps_existing_and_fills_missing(self):
        self.home.mkdir(mode=0o755)
        self.env_file().write_text("SECRET_KEY=" + "ab" * 32 + "\nPOSTGRES_PASSWORD=" + "cd" * 32 + "\n")
        self.env_file().chmod(0o644)
        r = self.run_qs()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        env = read_env(self.env_file())
        self.assertEqual(env["SECRET_KEY"], "ab" * 32)
        self.assertEqual(env["POSTGRES_PASSWORD"], "cd" * 32)
        self.assertRegex(env["AWS_SECRET_ACCESS_KEY"], r"^[0-9a-f]{64}$")
        self.assertEqual(stat.S_IMODE(self.home.stat().st_mode), 0o700)
        self.assertEqual(stat.S_IMODE(self.env_file().stat().st_mode), 0o600)

    def test_lost_secrets_with_existing_volumes_fails_closed(self):
        r = self.run_qs(extra={"FAKE_VOLUMES": "1"})
        self.assertNotEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("data volumes", r.stdout + r.stderr)
        self.assertFalse(self.env_file().exists())
        self.assertFalse(any(" up " in c for c in self.docker_calls()))

    def test_malformed_stored_secret_fails_closed(self):
        self.home.mkdir(mode=0o700)
        self.env_file().write_text("POSTGRES_PASSWORD=$(touch /tmp/pwned-qs)\n")
        r = self.run_qs()
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("POSTGRES_PASSWORD", r.stdout + r.stderr)
        self.assertIn("$(touch /tmp/pwned-qs)", self.env_file().read_text())
        self.assertFalse(any(" up " in c for c in self.docker_calls()))

    def test_redacts_secrets_and_signed_urls_from_compose_output(self):
        r = self.run_qs(extra={"FAKE_UP": "leak"})
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        env = read_env(self.env_file())
        out = r.stdout + r.stderr
        self.assertIn("[redacted]", out)
        for key in SECRET_KEYS:
            self.assertNotIn(env[key], out, key)
        self.assertNotIn("deadbeefcafe0123", out)
        self.assertNotIn("AKIAEXAMPLE", out)

    def test_rerun_keeps_hand_edited_settings(self):
        self.assertEqual(self.run_qs().returncode, 0)
        first = read_env(self.env_file())
        text = self.env_file().read_text()
        text = text.replace("APP_DOMAIN=localhost", "APP_DOMAIN=pi.example.com")
        text = re.sub(r"(?m)^CORS_ALLOWED_ORIGINS=.*$",
                      "CORS_ALLOWED_ORIGINS=https://pi.example.com", text)
        self.env_file().write_text(text + "CERT_EMAIL=ops@example.com\n")
        r = self.run_qs()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        env = read_env(self.env_file())
        self.assertEqual(env["APP_DOMAIN"], "pi.example.com")
        self.assertEqual(env["CORS_ALLOWED_ORIGINS"], "https://pi.example.com")
        self.assertEqual(env["CERT_EMAIL"], "ops@example.com")
        self.assertEqual({k: env[k] for k in SECRET_KEYS}, {k: first[k] for k in SECRET_KEYS})

    def test_commented_out_key_is_written_again(self):
        # A comment that mentions a key (here a disabled SECRET_KEY line) must
        # not stop the real key from being written on the next run.
        self.assertEqual(self.run_qs().returncode, 0)
        text = re.sub(r"(?m)^SECRET_KEY=", "# old SECRET_KEY=", self.env_file().read_text())
        text = re.sub(r"(?m)^APP_DOMAIN=", "# was APP_DOMAIN=", text)
        self.env_file().write_text(text)
        r = self.run_qs()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        env = read_env(self.env_file())
        self.assertRegex(env.get("SECRET_KEY", ""), r"^[0-9a-f]{64}$")
        self.assertEqual(env.get("APP_DOMAIN"), "localhost")

    def test_port_change_keeps_custom_urls_and_moves_default_ones(self):
        self.assertEqual(self.run_qs().returncode, 0)
        text = re.sub(r"(?m)^CORS_ALLOWED_ORIGINS=.*$",
                      "CORS_ALLOWED_ORIGINS=https://pi.example.com", self.env_file().read_text())
        self.env_file().write_text(text)
        (self.tmp / "running").unlink()
        new_port = free_port()
        self.port = new_port
        r = self.run_qs()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        env = read_env(self.env_file())
        self.assertEqual(env["LISTEN_HTTP_PORT"], str(new_port))
        self.assertEqual(env["WEB_URL"], f"http://localhost:{new_port}")
        self.assertEqual(env["CORS_ALLOWED_ORIGINS"], "https://pi.example.com")

    def test_port_change_on_running_stack_checks_the_new_port(self):
        self.assertEqual(self.run_qs().returncode, 0)
        old_port = self.port
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            s.listen()
            self.port = s.getsockname()[1]
            r = self.run_qs()
        self.assertNotEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn(str(self.port), r.stdout + r.stderr)
        self.assertEqual(read_env(self.env_file())["LISTEN_HTTP_PORT"], str(old_port))

    def test_docker_root_disk_is_checked_when_on_this_host(self):
        root = self.tmp / "docker-root"
        root.mkdir()
        df = self.bin / "df"  # the Docker root is nearly full; the install home is not
        df.write_text('#!/bin/bash\n'
                      'if [ "${@: -1}" = "$FAKE_ROOT" ]; then\n'
                      '  echo "Filesystem 1024-blocks Used Available Capacity Mounted"\n'
                      '  echo "/dev/x 100000 99000 1000 99% /x"; exit 0\nfi\n'
                      f'exec {subprocess.run(["bash", "-c", "command -v df"], capture_output=True, text=True).stdout.strip()} "$@"\n')
        df.chmod(0o755)
        r = self.run_qs(extra={"FAKE_ROOT": str(root), "PIDASH_QUICKSTART_MIN_DISK_MB": "100"})
        self.assertNotEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn(f"disk space at {root}", r.stdout + r.stderr)

    def test_docker_root_inside_a_vm_is_reported_not_silently_skipped(self):
        r = self.run_qs()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("/nonexistent-docker-root", r.stdout + r.stderr)
        self.assertIn("could not check", (r.stdout + r.stderr).lower())

    def test_missing_parent_dirs_follow_the_users_umask(self):
        home = self.tmp / "xdg" / "share" / "install"
        r = subprocess.run(
            ["bash", str(SETUP), "quickstart", "--port", str(self.port)],
            env=dict(self.env, PIDASH_QUICKSTART_HOME=str(home)),
            capture_output=True, text=True, timeout=30, cwd=self.tmp, umask=0o022,
        )
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(stat.S_IMODE((self.tmp / "xdg").stat().st_mode), 0o755)
        self.assertEqual(stat.S_IMODE((self.tmp / "xdg" / "share").stat().st_mode), 0o755)
        self.assertEqual(stat.S_IMODE(home.stat().st_mode), 0o700)

    # --- interrupt and resume -------------------------------------------

    def test_interrupt_then_rerun_resumes(self):
        env = dict(self.env, FAKE_UP="hang")
        p = subprocess.Popen(
            ["bash", str(SETUP), "quickstart", "--port", str(self.port)],
            env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
            cwd=self.tmp, start_new_session=True,
        )
        deadline = time.time() + 20
        while time.time() < deadline and not (self.tmp / "running").exists():
            time.sleep(0.05)
        self.assertTrue((self.tmp / "running").exists(), "compose up never started")
        os.killpg(p.pid, signal.SIGINT)
        out, _ = p.communicate(timeout=20)
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("re-run", out.lower())
        first = read_env(self.env_file())
        leftovers = [f.name for f in self.home.iterdir() if f.name != "opendash.env"]
        self.assertEqual(leftovers, [], "temp files or lock left behind")

        r = self.run_qs()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        again = read_env(self.env_file())
        self.assertEqual({k: again[k] for k in SECRET_KEYS}, {k: first[k] for k in SECRET_KEYS})

    def make_lock(self, holder):
        self.home.mkdir(mode=0o700)
        lock = self.home / ".lock"
        os.symlink(holder, lock)
        return lock

    def test_stale_lock_from_killed_run_is_taken_over(self):
        lock = self.make_lock("999999 Mon Jan  1 00:00:00 2024")
        r = self.run_qs()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertFalse(os.path.lexists(lock))

    def test_lock_with_reused_pid_is_taken_over(self):
        # The recorded pid is alive (this test) but is a different process now.
        lock = self.make_lock(f"{os.getpid()} Mon Jan  1 00:00:00 2024")
        r = self.run_qs()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertFalse(os.path.lexists(lock))

    def test_live_lock_blocks_second_run(self):
        lock = self.make_lock(lock_id(os.getpid()))
        r = self.run_qs()
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("already running", (r.stdout + r.stderr).lower())
        self.assertTrue(os.path.lexists(lock))
        self.assertFalse(self.env_file().exists())

    def test_concurrent_takeover_of_stale_lock_lets_one_run_in(self):
        for attempt in range(8):
            with self.subTest(attempt=attempt):
                if self.home.exists():
                    subprocess.run(["rm", "-rf", str(self.home)], check=True)
                self.log.unlink(missing_ok=True)
                self.make_lock("999999 Mon Jan  1 00:00:00 2024")
                env = dict(self.env, FAKE_UP="hang")
                procs = [subprocess.Popen(
                    ["bash", str(SETUP), "quickstart", "--port", str(self.port)],
                    env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                    text=True, cwd=self.tmp, start_new_session=True,
                ) for _ in range(3)]
                # Wait for the winner (a slow runner can take more than a
                # second or two to get through preflight), then give any
                # second run that wrongly got past the lock time to show up.
                deadline = time.monotonic() + 15
                while time.monotonic() < deadline and not any(" up " in c for c in self.docker_calls()):
                    time.sleep(0.1)
                time.sleep(1.5)
                ups = sum(" up " in c for c in self.docker_calls())
                for p in procs:
                    if p.poll() is None:
                        os.killpg(p.pid, signal.SIGINT)
                    p.communicate(timeout=20)
                self.assertEqual(ups, 1, "exactly one run may hold the lock")

    def test_never_reports_ready(self):
        r = self.run_qs()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertNotRegex(r.stdout.lower(), r"\bis ready\b|ready to use")

    # --- first admin (PDASHOSS01-390 setup code) ---------------------------

    def test_first_run_says_how_to_create_the_admin(self):
        r = self.run_qs()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("./setup.sh quickstart --setup-code", r.stdout)
        self.assertIn(f"http://localhost:{self.port}/god-mode/", r.stdout)

    def test_setup_code_runs_the_rotation_in_the_api_container(self):
        self.assertEqual(self.run_qs().returncode, 0)
        self.log.unlink()
        r = self.run_qs("--setup-code")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        calls = self.docker_calls()
        self.assertEqual(len(calls), 1, calls)
        call = calls[0]
        self.assertIn("compose -p opendash-quickstart", call)
        self.assertIn("loopback.compose.yml", call)
        self.assertIn(f"--env-file {self.env_file()}", call)
        self.assertTrue(call.endswith("exec api pidash-api ops instance rotate-setup-proof"), call)

    def test_setup_code_before_an_install_fails_without_docker(self):
        r = self.run_qs("--setup-code")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("run ./setup.sh quickstart first", r.stderr)
        self.assertEqual(self.docker_calls(), [])
        self.assertFalse(self.env_file().exists())


if __name__ == "__main__":
    unittest.main()
