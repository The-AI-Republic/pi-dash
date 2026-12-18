# Copyright (c) Pi Dash contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.

"""Behaviour tests for the pilot scripts in deployments/pilot.

Docker and curl are replaced by fakes on PATH and ./setup.sh by a stub in a
throwaway git checkout, so these run anywhere with bash, git and python3:

    python3 -m unittest discover -v -s deployments/pilot/tests
"""

import os
import shutil
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[3]
PILOT = REPO / "deployments" / "pilot"
SECRET = "f00dfeedcafe0123456789abcdef0123456789abcdef0123456789abcdef0123"

# Every call is logged, one argv per line. Behaviour is chosen with FAKE_*.
FAKE_DOCKER = r"""#!/bin/bash
all="$*"; printf '%s\n' "${all//$'\n'/ }" >> "$FAKE_LOG"
case "$1" in
  info) [ -n "$FAKE_NO_DAEMON" ] && exit 1; echo 8589934592; exit 0 ;;
  version) echo "27.3.1"; exit 0 ;;
  build|push|tag) exit 0 ;;
  image) [ -n "$FAKE_NO_IMAGE" ] && exit 1; exit 0 ;;
  inspect) echo "${FAKE_HEALTH:-healthy}"; exit 0 ;;
  ps) [ -n "$FAKE_RUNNING" ] && echo "c0ffee"; exit 0 ;;
  volume)
    case "$2" in
      ls) for v in ${FAKE_VOLUMES-pidash-quickstart_pgdata}; do echo "$v"; done ;;
      inspect)
        if [ "$3" = "-f" ]; then echo "${5#pidash-quickstart_}"; exit 0; fi
        case " ${FAKE_MISSING_VOLUMES:-} " in *" $3 "*) exit 1 ;; esac ;;
    esac
    exit 0 ;;
  run)
    # Emulate the tar container: find the /backup and /data mounts.
    dir=""; vol=""
    for a in "$@"; do
      case "$a" in
        *:/backup|*:/backup:ro) dir="${a%%:/backup*}" ;;
        *:/data|*:/data:ro) vol="${a%%:/data*}" ;;
      esac
    done
    case "$*" in
      *" tar -tzf "*)
        for v in ${FAKE_BAD_ARCHIVES:-}; do case "$*" in *"/backup/$v.tgz"*) exit 2 ;; esac; done
        exit 0 ;;
      *"-xzf"*)
        if [ -n "${FAKE_DATA_ROOT:-}" ]; then
          # Run the restore script for real, with $FAKE_DATA_ROOT as /data.
          while [ $# -gt 0 ] && [ "$1" != "-c" ]; do shift; done
          script="$2"; archive="$4"
          sh -c "${script//\/data/$FAKE_DATA_ROOT}" _ "$dir${archive#/backup}" || exit $?
        fi
        touch "$FAKE_LOG.restored"; exit 0 ;;
      *" -czf - "*)
        # The archive goes to stdout; the host shell writes the file.
        [ -n "${FAKE_BACKUP_FAIL:-}" ] && { printf 'partial'; exit 1; }
        printf 'FAKE-TGZ %s\n' "$vol"; exit 0 ;;
    esac
    # A container writing into a bind mount runs as its root: on a native
    # Linux host the file is root-owned and the invoking user cannot chmod it.
    for a in "$@"; do
      case "$a" in /backup/*) echo "fake docker: $a would be owned by root on the host" >&2; exit 1 ;; esac
    done
    exit 0 ;;
esac
if [ "$1" = "compose" ]; then
  [ -n "$FAKE_NO_COMPOSE" ] && exit 1
  if [ -n "$FAKE_APP" ]; then
    # Run manage.sh's in-container script here, with $FAKE_APP as /app.
    while [ $# -gt 0 ] && [ "$1" != "-c" ]; do shift; done
    script="$2"; shift 3
    exec bash -c "${script//\/app/$FAKE_APP}" _ "$@"
  fi
  case "$*" in
    *" version"*) echo "2.29.0"; exit 0 ;;
    *" ps -q aio"*) echo "aio123"; exit 0 ;;
    *" port aio "*)
      [ -n "${FAKE_SETUP_PUBLISH-127.0.0.1:8090}" ] || { echo "no port 8090/tcp for container aio" >&2; exit 1; }
      echo "${FAKE_SETUP_PUBLISH-127.0.0.1:8090}"; exit 0 ;;
    *healthcheck.sh*) echo "${FAKE_HEALTHCHECK:-ready}"; exit 0 ;;
    *rotate_setup_proof*)
      if [ -n "$FAKE_PROOF_LEAK" ]; then echo "Setup proof: abc"; exit 0; fi
      echo "CommandError: Refusing to print a setup proof to a non-interactive output." >&2; exit 1 ;;
    *InstanceAdmin*)
      if [ -e "$FAKE_LOG.restored" ] && [ -n "${FAKE_ADMINS_AFTER_RESTORE:-}" ]; then
        echo "SMOKE_RESULT=$FAKE_ADMINS_AFTER_RESTORE"
      else
        echo "SMOKE_RESULT=${FAKE_ADMINS-1}"
      fi ;;
    *is_telemetry_enabled*) echo "SMOKE_RESULT=${FAKE_TELEMETRY:-off}" ;;
    *Workspace*) echo "SMOKE_RESULT=${FAKE_WORKSPACES:-1}" ;;
    *Runner*) echo "SMOKE_RESULT=${FAKE_RUNNERS:-1}" ;;
    *pidash_sample*) echo "SMOKE_RESULT=${FAKE_SAMPLES:-1}" ;;
  esac
  exit 0
fi
exit 0
"""

FAKE_CURL = r"""#!/bin/bash
printf 'curl %s\n' "$*" >> "$FAKE_LOG"
url="${@: -1}"
case "$url" in
  */api/instances/admins/sign-up/) echo -n "${FAKE_SIGNUP:-403}" ;;
  */god-mode/) printf '%s\n' "$url" >> "$FAKE_LOG.setup_urls"; echo -n "${FAKE_SETUP:-200}" ;;
  */api/instances/) echo -n "${FAKE_API:-200}" ;;
  *) echo -n 000 ;;
esac
"""

# Stands in for ./setup.sh: logs what the quickstart was given. It has the
# same `quickstart` subcommand dispatch as the real one (OSS PR 4).
FAKE_SETUP = r"""#!/bin/bash
if [ "${1:-}" != "quickstart" ]; then exit 64; fi
printf 'setup.sh %s APP_RELEASE=%s PI_DASH_HTTP_PORT=%s COMPOSE=%s\n' \
  "$*" "$APP_RELEASE" "$PI_DASH_HTTP_PORT" "$PIDASH_QUICKSTART_COMPOSE" >> "$FAKE_LOG"
[ -n "$FAKE_QS_FAIL" ] && exit 1
exit 0
"""

PILOT_SCRIPTS = ("smoke.sh", "build-images.sh", "quickstart.sh", "volumes.sh", "manage.sh")
# What the pilot scripts need from the pinned checkout (smoke.sh PREREQS):
# the AIO bundle and image with its readiness HEALTHCHECK, and ./setup.sh's
# quickstart subcommand with the script it runs.
PREREQ_FILES = (
    "deployments/aio/community/docker-compose.yml",
    "deployments/aio/community/Dockerfile",
    "deployments/aio/community/healthcheck.sh",
    "setup.sh",
    "deployments/quickstart/quickstart.sh",
    "apps/api/pi_dash/db/management/commands/check_readiness.py",
)

ALL_STEPS = [
    "preflight", "checkout", "build", "quickstart", "readiness", "setup_guard",
    "telemetry", "first_admin", "checklist", "runner", "sample", "backup_restore",
]


def write_exe(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    path.chmod(0o755)


def git(cwd, *args):
    return subprocess.run(
        ["git", "-C", str(cwd), *args], check=True, capture_output=True, text=True,
        env={**os.environ, "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@example.com",
             "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@example.com"},
    ).stdout.strip()


class PilotTestBase(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="pidash-pilot-"))
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.bin = self.tmp / "bin"
        write_exe(self.bin / "docker", FAKE_DOCKER)
        write_exe(self.bin / "curl", FAKE_CURL)
        self.log = self.tmp / "calls.log"
        self.qs_home = self.tmp / "qs"
        self.qs_home.mkdir(mode=0o700)
        (self.qs_home / "pidash.env").write_text(f"SECRET_KEY={SECRET}\nPOSTGRES_PASSWORD={SECRET}\n")
        self.checkout = self.make_checkout()
        self.sha = git(self.checkout, "rev-parse", "HEAD")
        self.env = {
            "PATH": f"{self.bin}:{os.environ['PATH']}",
            "HOME": str(self.tmp / "home"),
            "FAKE_LOG": str(self.log),
            "PIDASH_QUICKSTART_HOME": str(self.qs_home),
            "PIDASH_SMOKE_POLL": "0",
            "PIDASH_SMOKE_API_TIMEOUT": "0",
        }

    def make_checkout(self):
        """A git checkout with the real pilot scripts and stub everything else."""
        co = self.tmp / "checkout"
        for name in PILOT_SCRIPTS:
            write_exe(co / "deployments/pilot" / name, (PILOT / name).read_text())
        write_exe(co / "setup.sh", FAKE_SETUP)
        aio = co / "deployments/aio/community"
        aio.mkdir(parents=True)
        (aio / "Dockerfile").write_text(
            'FROM scratch\nCOPY healthcheck.sh /app/healthcheck.sh\nHEALTHCHECK CMD ["/app/healthcheck.sh"]\n')
        write_exe(aio / "healthcheck.sh", "#!/bin/sh\necho ready\n")
        (aio / "docker-compose.yml").write_text(
            'services:\n  aio:\n    ports:\n      - "127.0.0.1:${PI_DASH_HTTP_PORT:-8080}:80"\n'
            '      - "127.0.0.1:8090:8090"\n')
        write_exe(co / "deployments/quickstart/quickstart.sh", "#!/bin/bash\n")
        cmd = co / "apps/api/pi_dash/db/management/commands/check_readiness.py"
        cmd.parent.mkdir(parents=True)
        cmd.write_text("# stub of the readiness command (OSS PR 5)\n")
        (aio / "variables.env").write_text("APP_RELEASE=stable\nAPI_BASE_URL=http://x\nSITE_ADDRESS=:80\n")
        (co / "apps/proxy").mkdir(parents=True)
        (co / "apps/proxy/Caddyfile.aio.ce").write_text(":80\n")
        (co / ".gitignore").write_text("deployments/aio/community/dist/\n")
        git(co.parent, "init", "-q", str(co))
        git(co, "add", "-A")
        git(co, "commit", "-q", "-m", "pin")
        return co

    def calls(self):
        return self.log.read_text().splitlines() if self.log.exists() else []

    def run_script(self, name, *args, extra=None, timeout=60):
        return subprocess.run(
            ["bash", str(self.checkout / "deployments/pilot" / name), *args],
            env=dict(self.env, **(extra or {})), capture_output=True, text=True,
            timeout=timeout, cwd=self.tmp,
        )


class SmokeTest(PilotTestBase):
    def smoke(self, *args, extra=None):
        self.results = self.tmp / "results"
        return self.run_script(
            "smoke.sh", "--commit", self.sha, "--results", str(self.results),
            "--operator-timeout", "0", "--ready-timeout", "0", *args, extra=extra,
        )

    def statuses(self):
        rows = (self.results / "results.tsv").read_text().splitlines()[1:]
        return {r.split("\t")[0]: r.split("\t")[1] for r in rows}

    # --- arguments and dry run ------------------------------------------

    def test_requires_full_commit_sha(self):
        for bad in ("", "abc123", self.sha[:12], self.sha.upper()):
            r = self.run_script("smoke.sh", "--commit", bad, "--dry-run")
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("40-character", r.stderr)
        self.assertEqual(self.calls(), [])

    def test_rejects_unknown_step(self):
        r = self.run_script("smoke.sh", "--commit", self.sha, "--only", "build,nope", "--dry-run")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("unknown step", r.stderr)

    def test_dry_run_plans_every_step_and_runs_nothing(self):
        r = self.run_script("smoke.sh", "--commit", self.sha, "--dry-run",
                            "--fresh-clone", str(self.tmp / "fresh"))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        for step in ALL_STEPS:
            self.assertIn(f"== {step}", r.stdout)
        self.assertIn(f"git -C {self.tmp / 'fresh'} fetch -q --depth 1 origin {self.sha}", r.stdout)
        self.assertIn(f"build-images.sh {self.tmp / 'fresh'} pilot-{self.sha[:12]}", r.stdout)
        self.assertIn("Dry run complete.", r.stdout)
        self.assertEqual(self.calls(), [], "a dry run must not call docker, curl or setup.sh")
        self.assertFalse((self.tmp / "fresh").exists())
        self.assertEqual(list(self.tmp.glob("pilot-smoke-*")), [])

    # --- full run --------------------------------------------------------

    def test_full_run_passes_and_records_timings(self):
        r = self.smoke()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("RESULT: PASS", r.stdout)
        self.assertEqual(self.statuses(), {s: "PASS" for s in ALL_STEPS})
        for row in (self.results / "results.tsv").read_text().splitlines()[1:]:
            self.assertRegex(row.split("\t")[2], r"^\d+$")
        summary = (self.results / "summary.md").read_text()
        self.assertIn(self.sha, summary)
        self.assertIn("| backup_restore | PASS |", summary)
        self.assertFalse((self.results / "backup").exists(), "the backup holds secrets; removed after the rehearsal")

    def test_default_results_go_outside_the_checkout(self):
        # Results may hold a kept backup with secrets; never inside the git tree.
        state = self.tmp / "state"
        r = subprocess.run(
            ["bash", str(self.checkout / "deployments/pilot/smoke.sh"), "--commit", self.sha,
             "--only", "preflight,checkout"],
            env=dict(self.env, XDG_STATE_HOME=str(state)), capture_output=True, text=True,
            timeout=60, cwd=self.checkout,
        )
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(git(self.checkout, "status", "--porcelain", "--untracked-files=all"), "")
        runs = list((state / "pidash/pilot-smoke").glob("*/summary.md"))
        self.assertEqual(len(runs), 1, r.stdout)
        self.assertIn(str(runs[0]), r.stdout)

    def test_default_results_without_xdg_state_home(self):
        r = subprocess.run(
            ["bash", str(self.checkout / "deployments/pilot/smoke.sh"), "--commit", self.sha,
             "--only", "preflight"],
            env=self.env, capture_output=True, text=True, timeout=60, cwd=self.checkout,
        )
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        home = Path(self.env["HOME"])
        self.assertEqual(len(list((home / ".local/state/pidash/pilot-smoke").glob("*/results.tsv"))), 1)

    def test_never_publishes_and_never_prints_secrets(self):
        r = self.smoke()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        for call in self.calls():
            self.assertFalse(call.startswith(("push", "tag ", "login", "buildx")), call)
        self.assertNotIn(SECRET, r.stdout + r.stderr)
        self.assertNotIn(SECRET, (self.results / "summary.md").read_text())

    def test_quickstart_uses_aio_bundle_and_pinned_images(self):
        r = self.smoke("--only", "quickstart", "--port", "18080")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        qs = [c for c in self.calls() if c.startswith("setup.sh")]
        self.assertEqual(len(qs), 1)
        self.assertIn("setup.sh quickstart --port 18080", qs[0])
        self.assertIn(f"APP_RELEASE=pilot-{self.sha[:12]}", qs[0])
        self.assertIn("PI_DASH_HTTP_PORT=18080", qs[0])
        self.assertIn("deployments/aio/community/docker-compose.yml", qs[0])

    # --- failures --------------------------------------------------------

    def test_checkout_not_at_pin_fails_and_stops(self):
        (self.checkout / "x").write_text("x")
        git(self.checkout, "add", "x")
        git(self.checkout, "commit", "-q", "-m", "moved")
        r = self.smoke()
        self.assertEqual(r.returncode, 1)
        self.assertIn("not the pin", r.stdout)
        st = self.statuses()
        self.assertEqual(st["checkout"], "FAIL")
        self.assertEqual(st["build"], "NOT RUN")
        self.assertFalse(any(c.startswith("build") for c in self.calls()))

    def test_checkout_with_local_changes_fails(self):
        (self.checkout / "setup.sh").write_text(FAKE_SETUP + "# edited\n")
        r = self.smoke("--only", "checkout")
        self.assertEqual(r.returncode, 1)
        self.assertIn("local changes", r.stdout)

    def test_preflight_requires_compose(self):
        r = self.smoke(extra={"FAKE_NO_COMPOSE": "1"})
        self.assertEqual(r.returncode, 1)
        self.assertEqual(self.statuses()["preflight"], "FAIL")
        self.assertFalse(any(c.startswith("build") for c in self.calls()))

    def test_readiness_timeout_reports_why(self):
        r = self.smoke(extra={"FAKE_HEALTH": "unhealthy", "FAKE_HEALTHCHECK": "not ready: unapplied migrations"})
        self.assertEqual(r.returncode, 1)
        st = self.statuses()
        self.assertEqual(st["readiness"], "FAIL")
        self.assertEqual(st["setup_guard"], "NOT RUN")
        self.assertIn("unapplied migrations", r.stdout)

    def test_readiness_detail_redacts_urls_and_credentials(self):
        # summary.md is meant to be pasted into a public pilot feedback issue.
        leak = f"not ready: database postgresql://pi_dash:{SECRET}@pi-dash-db:5432/pi_dash password={SECRET}"
        r = self.smoke(extra={"FAKE_HEALTH": "unhealthy", "FAKE_HEALTHCHECK": leak})
        self.assertEqual(r.returncode, 1)
        self.assertNotIn(SECRET, r.stdout)
        self.assertNotIn(SECRET, (self.results / "results.tsv").read_text())
        self.assertNotIn(SECRET, (self.results / "summary.md").read_text())
        self.assertIn("not ready: database <url>", r.stdout)

    def test_setup_listener_server_error_is_not_an_answer(self):
        r = self.smoke("--only", "setup_guard", extra={"FAKE_SETUP": "500"})
        self.assertEqual(r.returncode, 1)
        self.assertIn("answered 500", r.stdout)

    def test_readiness_needs_healthcheck_ready(self):
        r = self.smoke("--only", "readiness", extra={"FAKE_HEALTHCHECK": "not ready: cache"})
        self.assertEqual(r.returncode, 1)
        self.assertIn("not ready: cache", r.stdout)

    def test_readiness_needs_api(self):
        r = self.smoke("--only", "readiness", extra={"FAKE_API": "502"})
        self.assertEqual(r.returncode, 1)
        self.assertIn("does not answer 2xx", r.stdout)

    def test_public_sign_up_must_be_refused(self):
        r = self.smoke("--only", "setup_guard", extra={"FAKE_SIGNUP": "200"})
        self.assertEqual(r.returncode, 1)
        self.assertIn("expected 403", r.stdout)

    def test_setup_listener_must_answer(self):
        r = self.smoke("--only", "setup_guard", extra={"FAKE_SETUP": "000"})
        self.assertEqual(r.returncode, 1)
        self.assertIn("setup listener does not answer", r.stdout)

    def test_setup_proof_must_not_reach_a_pipe(self):
        r = self.smoke("--only", "setup_guard", extra={"FAKE_PROOF_LEAK": "1"})
        self.assertEqual(r.returncode, 1)
        self.assertIn("did not refuse", r.stdout)
        self.assertNotIn("abc", r.stdout)

    def test_telemetry_must_be_off_by_default(self):
        r = self.smoke("--only", "telemetry", extra={"FAKE_TELEMETRY": "on"})
        self.assertEqual(r.returncode, 1)
        self.assertIn("must be opt-in", r.stdout)

    def test_operator_step_times_out_and_later_ones_do_not_run(self):
        r = self.smoke(extra={"FAKE_RUNNERS": "0"})
        self.assertEqual(r.returncode, 1)
        st = self.statuses()
        self.assertEqual(st["checklist"], "PASS")
        self.assertEqual(st["runner"], "FAIL")
        self.assertEqual(st["sample"], "NOT RUN")
        self.assertEqual(st["backup_restore"], "PASS")

    def test_sample_must_reach_done(self):
        r = self.smoke("--only", "sample", extra={"FAKE_SAMPLES": "0"})
        self.assertEqual(r.returncode, 1)
        self.assertIn("timed out waiting for: the sample ticket", r.stdout)

    def test_no_operator_is_partial_not_pass(self):
        r = self.smoke("--no-operator")
        self.assertEqual(r.returncode, 2, r.stdout + r.stderr)
        self.assertIn("PARTIAL", r.stdout)
        st = self.statuses()
        for s in ("first_admin", "checklist", "runner", "sample"):
            self.assertEqual(st[s], "SKIP")
        self.assertEqual(st["readiness"], "PASS")

    def test_backup_restore_fails_on_unreadable_admin_count(self):
        r = self.smoke("--only", "backup_restore", extra={"FAKE_ADMINS": ""})
        self.assertEqual(r.returncode, 1)
        self.assertIn("admins before restore: ?", r.stdout)

    def test_backup_restore_fails_when_admins_differ_and_keeps_backup(self):
        r = self.smoke("--only", "backup_restore", extra={"FAKE_ADMINS_AFTER_RESTORE": "0"})
        self.assertEqual(r.returncode, 1)
        self.assertIn("admins before restore: 1, after: 0", r.stdout)
        # Kept for the operator to inspect, and they are told it holds secrets.
        self.assertTrue((self.results / "backup").is_dir())
        self.assertIn(f"backup kept at {self.results / 'backup'}", r.stdout)
        self.assertIn("secrets", r.stdout)

    # --- prerequisites in the pinned checkout ----------------------------

    def remove_and_commit(self, rel):
        git(self.checkout, "rm", "-q", rel)
        git(self.checkout, "commit", "-q", "-m", f"drop {rel}")
        self.sha = git(self.checkout, "rev-parse", "HEAD")

    def test_checkout_fails_without_compose_bundle(self):
        self.remove_and_commit("deployments/aio/community/docker-compose.yml")
        r = self.smoke()
        self.assertEqual(r.returncode, 1)
        st = self.statuses()
        self.assertEqual(st["checkout"], "FAIL")
        self.assertEqual(st["build"], "NOT RUN")
        self.assertIn("deployments/aio/community/docker-compose.yml", r.stdout)
        self.assertFalse(any(c.startswith("build") for c in self.calls()), "no build without the bundle")

    def test_checkout_fails_without_quickstart(self):
        self.remove_and_commit("deployments/quickstart/quickstart.sh")
        r = self.smoke("--only", "checkout")
        self.assertEqual(r.returncode, 1)
        self.assertIn("deployments/quickstart/quickstart.sh", r.stdout)

    def test_checkout_fails_when_setup_sh_has_no_quickstart(self):
        # quickstart.sh runs `./setup.sh quickstart`; the gate checks that.
        (self.checkout / "setup.sh").write_text("#!/bin/bash\necho 'usage: setup.sh'\n")
        git(self.checkout, "commit", "-q", "-am", "old setup.sh")
        self.sha = git(self.checkout, "rev-parse", "HEAD")
        r = self.smoke("--only", "checkout")
        self.assertEqual(r.returncode, 1)
        self.assertIn("setup.sh has no quickstart subcommand", r.stdout)

    def test_checkout_fails_without_setup_sh(self):
        self.remove_and_commit("setup.sh")
        r = self.smoke("--only", "checkout")
        self.assertEqual(r.returncode, 1)
        self.assertIn("missing setup.sh", r.stdout)

    def test_checkout_fails_without_aio_healthcheck(self):
        # Readiness polls the aio container's health and runs /app/healthcheck.sh.
        self.remove_and_commit("deployments/aio/community/healthcheck.sh")
        r = self.smoke("--only", "checkout")
        self.assertEqual(r.returncode, 1)
        self.assertIn("deployments/aio/community/healthcheck.sh", r.stdout)

    def test_checkout_fails_when_image_has_no_healthcheck(self):
        df = self.checkout / "deployments/aio/community/Dockerfile"
        df.write_text("FROM scratch\n")
        git(self.checkout, "commit", "-q", "-am", "no HEALTHCHECK")
        self.sha = git(self.checkout, "rev-parse", "HEAD")
        r = self.smoke("--only", "checkout")
        self.assertEqual(r.returncode, 1)
        self.assertIn("Dockerfile has no HEALTHCHECK", r.stdout)

    def test_checkout_fails_when_bundle_does_not_publish_setup_port(self):
        compose = self.checkout / "deployments/aio/community/docker-compose.yml"
        compose.write_text(compose.read_text().replace('      - "127.0.0.1:8090:8090"\n', ""))
        git(self.checkout, "commit", "-q", "-am", "no setup port")
        self.sha = git(self.checkout, "rev-parse", "HEAD")
        r = self.smoke("--only", "checkout")
        self.assertEqual(r.returncode, 1)
        self.assertIn("does not publish the setup listener", r.stdout)

    def test_checkout_fails_without_check_readiness_command(self):
        # The guide runs `manage.sh check_readiness` (OSS PR 5).
        self.remove_and_commit("apps/api/pi_dash/db/management/commands/check_readiness.py")
        r = self.smoke("--only", "checkout")
        self.assertEqual(r.returncode, 1)
        self.assertIn("check_readiness.py", r.stdout)

    def test_prereq_text_in_comments_does_not_count(self):
        # Commented-out lines must not satisfy the gate.
        (self.checkout / "setup.sh").write_text(
            '#!/bin/bash\n# TODO: if [ "${1:-}" = "quickstart" ]; then ...\necho usage\n')
        df = self.checkout / "deployments/aio/community/Dockerfile"
        df.write_text('FROM scratch\n# HEALTHCHECK CMD ["/app/healthcheck.sh"]\n')
        compose = self.checkout / "deployments/aio/community/docker-compose.yml"
        compose.write_text(compose.read_text().replace(
            '      - "127.0.0.1:8090:8090"\n', '      # - "127.0.0.1:8090:8090"\n'))
        git(self.checkout, "commit", "-q", "-am", "commented out")
        self.sha = git(self.checkout, "rev-parse", "HEAD")
        r = self.smoke("--only", "checkout")
        self.assertEqual(r.returncode, 1)
        self.assertIn("setup.sh has no quickstart subcommand", r.stdout)
        self.assertIn("Dockerfile has no HEALTHCHECK", r.stdout)
        self.assertIn("does not publish the setup listener", r.stdout)

    def test_check_prereqs_mode(self):
        r = self.run_script("smoke.sh", "--check-prereqs")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.remove_and_commit("deployments/aio/community/docker-compose.yml")
        r = self.run_script("smoke.sh", "--check-prereqs")
        self.assertEqual(r.returncode, 1)
        self.assertIn("deployments/aio/community/docker-compose.yml", r.stderr)
        self.assertEqual(self.calls(), [])

    # --- setup listener port comes from the running bundle -------------

    def test_setup_guard_uses_published_setup_port(self):
        r = self.smoke("--only", "setup_guard", extra={"FAKE_SETUP_PUBLISH": "127.0.0.1:18090"})
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertTrue(any(" port aio 8090" in c for c in self.calls()))
        urls = Path(str(self.log) + ".setup_urls").read_text().split()
        self.assertEqual(urls, ["http://127.0.0.1:18090/god-mode/"])

    def test_setup_guard_fails_when_setup_port_not_published(self):
        r = self.smoke("--only", "setup_guard", extra={"FAKE_SETUP_PUBLISH": ""})
        self.assertEqual(r.returncode, 1)
        self.assertIn("does not publish the setup listener", r.stdout)

    def test_setup_guard_refuses_setup_port_beyond_loopback(self):
        r = self.smoke("--only", "setup_guard", extra={"FAKE_SETUP_PUBLISH": "0.0.0.0:8090"})
        self.assertEqual(r.returncode, 1)
        self.assertIn("not on loopback", r.stdout)

    def test_first_admin_hint_uses_published_setup_port(self):
        r = self.smoke("--only", "first_admin", extra={"FAKE_SETUP_PUBLISH": "127.0.0.1:18090"})
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("http://127.0.0.1:18090/god-mode/", r.stdout)
        self.assertIn("ssh -L 18090:127.0.0.1:18090", r.stdout)


class RealTreeTest(unittest.TestCase):
    """The real smoke.sh against this repository, not a stub checkout.

    Passes before and after the prerequisites land: it checks that the
    prerequisite check reports exactly what this tree is missing. The hard
    merge gate is the CI step that runs `smoke.sh --check-prereqs`.
    """

    def test_check_prereqs_matches_this_tree(self):
        # smoke.sh is the one source of truth for what a prerequisite is; this
        # only checks that it reports this tree's missing files and that a
        # pass means none are missing.
        r = subprocess.run(["bash", str(PILOT / "smoke.sh"), "--check-prereqs"],
                           capture_output=True, text=True, timeout=60)
        missing = [f for f in PREREQ_FILES if not (REPO / f).is_file()]
        for f in PREREQ_FILES:
            if f in missing:
                self.assertIn(f"missing {f}", r.stderr)
            else:
                self.assertNotIn(f"missing {f}", r.stderr)
        if missing:
            self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        if r.returncode == 0:
            self.assertEqual(missing, [])

    def test_guide_commands_are_executable(self):
        # The guide runs these as `deployments/pilot/<name> ...`, not via bash.
        guide = (REPO / "docs/pilot/README.md").read_text()
        for name in ("smoke.sh", "build-images.sh", "quickstart.sh", "volumes.sh", "manage.sh"):
            if f"deployments/pilot/{name}" in guide:
                self.assertTrue(os.access(PILOT / name, os.X_OK), f"{name} is not executable")

    def test_scripts_reference_the_checked_compose_path(self):
        for name in ("smoke.sh", "quickstart.sh", "manage.sh"):
            self.assertIn("deployments/aio/community/docker-compose.yml", (PILOT / name).read_text(), name)


class BuildImagesTest(PilotTestBase):
    def test_builds_every_image_locally_with_pilot_tag(self):
        r = self.run_script("build-images.sh", str(self.checkout), "pilot-abc123")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        builds = [c for c in self.calls() if c.startswith("build ")]
        names = [c.split()[2] for c in builds]
        self.assertEqual(names, [f"airepublic/pi-dash-{n}:pilot-abc123" for n in (
            "backend", "frontend", "web-new", "space", "admin", "live", "proxy", "aio-community")])
        self.assertIn("--build-arg PI_DASH_VERSION=pilot-abc123", builds[-1])
        self.assertFalse(any(c.startswith(("push", "tag")) for c in self.calls()))
        env = (self.checkout / "deployments/aio/community/dist/pi_dash.env").read_text().splitlines()
        self.assertEqual([l for l in env if l.startswith("APP_RELEASE=")], ["APP_RELEASE=pilot-abc123"])
        self.assertIn("API_BASE_URL=http://localhost:3004", env)
        self.assertIn("APP_VERSION=pilot-abc123", env)
        self.assertTrue((self.checkout / "deployments/aio/community/dist/Caddyfile").exists())

    def test_refuses_a_release_like_tag(self):
        for tag in ("stable", "v1.0.0", "latest", "pilot-"):
            r = self.run_script("build-images.sh", str(self.checkout), tag)
            self.assertNotEqual(r.returncode, 0, tag)
        self.assertEqual(self.calls(), [])


class QuickstartWrapperTest(PilotTestBase):
    def test_refuses_without_local_image(self):
        r = self.run_script("quickstart.sh", extra={"FAKE_NO_IMAGE": "1"})
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("build-images.sh", r.stderr)
        self.assertFalse(any(c.startswith("setup.sh") for c in self.calls()))

    def test_passes_tag_port_and_bundle(self):
        r = self.run_script("quickstart.sh", "--port", "9090")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        qs = [c for c in self.calls() if c.startswith("setup.sh")][0]
        self.assertIn(f"APP_RELEASE=pilot-{self.sha[:12]}", qs)
        self.assertIn("PI_DASH_HTTP_PORT=9090", qs)


class VolumesTest(PilotTestBase):
    VOLS = "pidash-quickstart_pgdata pidash-quickstart_uploads"

    def test_refuses_while_running(self):
        for action in ("backup", "restore"):
            r = self.run_script("volumes.sh", action, str(self.tmp / "b"), extra={"FAKE_RUNNING": "1"})
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("stop them first", r.stderr)
        self.assertFalse(any(c.startswith("run ") for c in self.calls()))

    def test_backup_then_restore(self):
        b = self.tmp / "b"
        r = self.run_script("volumes.sh", "backup", str(b), extra={"FAKE_VOLUMES": self.VOLS})
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(stat.S_IMODE(b.stat().st_mode), 0o700)
        self.assertEqual(stat.S_IMODE((b / "pidash.env").stat().st_mode), 0o600)
        self.assertTrue((b / "pidash-quickstart_pgdata.tgz").exists())
        self.assertEqual((b / "volumes.list").read_text().split("\n")[0],
                         "pidash-quickstart_pgdata pgdata")
        self.assertNotIn(SECRET, r.stdout + r.stderr)

        # A new machine: no settings file and no volumes yet.
        (self.qs_home / "pidash.env").unlink()
        r = self.run_script("volumes.sh", "restore", str(b),
                            extra={"FAKE_MISSING_VOLUMES": "pidash-quickstart_uploads"})
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        creates = [c for c in self.calls() if c.startswith("volume create")]
        self.assertEqual(creates, [
            "volume create --label com.docker.compose.project=pidash-quickstart "
            "--label com.docker.compose.volume=uploads pidash-quickstart_uploads"])
        restores = [c for c in self.calls() if c.startswith("run ") and "-xzf" in c]
        self.assertEqual(len(restores), 2)
        self.assertIn(SECRET, (self.qs_home / "pidash.env").read_text())

    def test_restore_passes_archive_path_as_an_argument(self):
        # The volume name from volumes.list never becomes shell code in the
        # restore container.
        b = self.tmp / "b"
        b.mkdir()
        (b / "volumes.list").write_text("pidash-quickstart_x'$(touch${IFS}pwned)' x\n")
        (b / "pidash-quickstart_x'$(touch${IFS}pwned)'.tgz").write_text("")
        r = self.run_script("volumes.sh", "restore", str(b))
        restore = [c for c in self.calls() if c.startswith("run ") and "-xzf" in c]
        self.assertEqual(len(restore), 1, r.stdout + r.stderr)
        self.assertNotIn("/backup/", restore[0].split(" sh -c ", 1)[1].split(" _ ", 1)[0])
        self.assertTrue(restore[0].endswith(" _ /backup/pidash-quickstart_x'$(touch${IFS}pwned)'.tgz"))

    def test_backup_ignores_stale_list_from_failed_run(self):
        b = self.tmp / "b"
        b.mkdir(mode=0o700)
        (b / "volumes.list.tmp").write_text("pidash-quickstart_gone gone\n")
        r = self.run_script("volumes.sh", "backup", str(b))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual((b / "volumes.list").read_text(), "pidash-quickstart_pgdata pgdata\n")

    def test_restore_checks_every_archive_before_touching_a_volume(self):
        b = self.tmp / "b"
        r = self.run_script("volumes.sh", "backup", str(b), extra={"FAKE_VOLUMES": self.VOLS})
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        r = self.run_script("volumes.sh", "restore", str(b),
                            extra={"FAKE_BAD_ARCHIVES": "pidash-quickstart_uploads"})
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("pidash-quickstart_uploads.tgz", r.stderr)
        self.assertFalse(any(c.startswith("run ") and "-xzf" in c for c in self.calls()),
                         "no volume may be emptied when any archive is unreadable")

    def test_backup_archives_belong_to_the_invoking_user(self):
        # The archive is streamed out of the container and written by this
        # shell, so it is the operator's file (mode 600) on any Docker host,
        # never one root owns in the bind mount.
        b = self.tmp / "b"
        r = self.run_script("volumes.sh", "backup", str(b), extra={"FAKE_VOLUMES": self.VOLS})
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        for v in self.VOLS.split():
            a = b / f"{v}.tgz"
            self.assertEqual(a.read_text(), f"FAKE-TGZ {v}\n")
            self.assertEqual(a.stat().st_uid, os.getuid())
            self.assertEqual(stat.S_IMODE(a.stat().st_mode), 0o600)
        backups = [c for c in self.calls() if c.startswith("run ") and "-czf" in c]
        self.assertEqual(len(backups), 2)
        self.assertFalse(any(":/backup" in c for c in backups), backups)

    def test_failed_backup_leaves_no_archive_or_list(self):
        b = self.tmp / "b"
        r = self.run_script("volumes.sh", "backup", str(b), extra={"FAKE_BACKUP_FAIL": "1"})
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("backing up pidash-quickstart_pgdata failed", r.stderr)
        self.assertEqual(sorted(p.name for p in b.iterdir() if p.suffix in (".tgz", ".partial")), [])
        self.assertFalse((b / "volumes.list").exists())

    def _real_backup(self, content):
        """A backup dir with one real archive of a file named 'new'."""
        b = self.tmp / "b"
        src = self.tmp / "src"
        b.mkdir(mode=0o700)
        src.mkdir()
        (src / "new").write_text(content)
        subprocess.run(["tar", "-C", str(src), "-czf", str(b / "pidash-quickstart_pgdata.tgz"), "."],
                       check=True)
        (b / "volumes.list").write_text("pidash-quickstart_pgdata pgdata\n")
        data = self.tmp / "data"
        data.mkdir()
        (data / "old").write_text("old")
        (data / ".hidden").write_text("old")
        return b, data

    def test_restore_replaces_volume_contents(self):
        b, data = self._real_backup("new")
        r = self.run_script("volumes.sh", "restore", str(b), extra={"FAKE_DATA_ROOT": str(data)})
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(sorted(p.name for p in data.iterdir()), ["new"])

    def test_failed_extract_keeps_current_volume_data(self):
        # tar -tzf passed, but extraction fails (here: a truncated archive;
        # on a host, a full disk). The volume keeps what it had.
        b, data = self._real_backup("x" * 200000)
        a = b / "pidash-quickstart_pgdata.tgz"
        a.write_bytes(a.read_bytes()[:-40])
        r = self.run_script("volumes.sh", "restore", str(b), extra={"FAKE_DATA_ROOT": str(data)})
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("restoring pidash-quickstart_pgdata failed", r.stderr)
        self.assertEqual(sorted(p.name for p in data.iterdir()), [".hidden", "old"])

    def test_backup_without_volumes_fails(self):
        r = self.run_script("volumes.sh", "backup", str(self.tmp / "b"), extra={"FAKE_VOLUMES": ""})
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("no volumes", r.stderr)


class ManageTest(PilotTestBase):
    """manage.sh's in-container script, run here with a fake /app."""

    def test_env_file_values_are_taken_literally(self):
        app = self.tmp / "app"
        (app / "backend").mkdir(parents=True)
        (app / "pi_dash.env").write_text(
            "# comment\n\nSPACED=hello world\nDOLLAR=$HOME/x\nGLOB=*\nQUOTE=it's\n"
            "EMPTY=\nbad key=1\nLAST=no-newline")
        write_exe(self.bin / "python", "#!/bin/bash\n"
                  "printf 'args=%s\\n' \"$*\"\n"
                  "for k in SPACED DOLLAR GLOB QUOTE EMPTY LAST; do printf '%s=[%s]\\n' \"$k\" \"${!k-unset}\"; done\n")
        r = self.run_script("manage.sh", "check_readiness", "--verbose", extra={"FAKE_APP": str(app)})
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        out = r.stdout.splitlines()
        self.assertIn("args=manage.py check_readiness --verbose", out)
        self.assertIn("SPACED=[hello world]", out)
        self.assertIn("DOLLAR=[$HOME/x]", out)
        self.assertIn("GLOB=[*]", out)
        self.assertIn("QUOTE=[it's]", out)
        self.assertIn("EMPTY=[]", out)
        self.assertIn("LAST=[no-newline]", out)


if __name__ == "__main__":
    unittest.main()
