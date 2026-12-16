# Copyright (c) Open Dash contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
"""The community installer's credential probe (install.sh CREDENTIAL_PROBE).

The probe is bash that runs in a one-off `api` container and logs in with
the app's own `pidash-api migrate status`. Here it runs against a stub
`pidash-api` on PATH that prints what the real binary prints for each case
(the PostgreSQL server's own rejection text), so the URL parsing, the
classification and the timeout are covered without Docker. The real login
against real PostgreSQL volumes is credential-preflight-e2e.sh.

Run: python -m unittest discover -s deployments/checks -p '*_test.py'
"""

import os
import re
import stat
import subprocess
import tempfile
import unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
INSTALL_SH = os.path.join(ROOT, "deployments", "cli", "community", "install.sh")


def probe_source():
    with open(INSTALL_SH, encoding="utf-8") as handle:
        text = handle.read()
    match = re.search(r"<<'PROBE'[^\n]*\n(.*?)\nPROBE\n", text, re.S)
    if match is None:
        raise AssertionError("install.sh has no <<'PROBE' heredoc")
    return match.group(1)


# The stub answers from $STUB_ANSWERS: one "exit-code<TAB>output" line per
# call, the last line repeating. Each call is logged to $STUB_LOG.
STUB = """#!/bin/bash
echo "$*" >> "$STUB_LOG"
n=$(wc -l < "$STUB_LOG")
line=$(sed -n "${n}p" "$STUB_ANSWERS")
[ -n "$line" ] || line=$(tail -n 1 "$STUB_ANSWERS")
printf '%b\\n' "${line#*$'\\t'}" >&2
exit "${line%%$'\\t'*}"
"""

# What `pidash-api migrate status` prints: its error in Debug form, so the
# server's quotes arrive escaped.
def cli_error(text):
    return 'Error: Db("Connection Error: ' + text.replace('"', '\\"') + '")'


AUTH_REJECTED = cli_error('error returned from database: password authentication failed for user "pi-dash"')
REFUSED = cli_error("error communicating with database: Connection refused (os error 111)")


class CredentialProbeTest(unittest.TestCase):
    def run_probe(self, answers, database_url="postgresql://open-dash:open-dash@open-dash-db/open-dash",
                  services="db", seconds="120"):
        tmp = tempfile.mkdtemp(prefix="pidash-probe-")
        stub = os.path.join(tmp, "pidash-api")
        with open(stub, "w") as handle:
            handle.write(STUB)
        os.chmod(stub, os.stat(stub).st_mode | stat.S_IEXEC)
        with open(os.path.join(tmp, "answers"), "w") as handle:
            handle.write("\n".join(answers) + "\n")
        log = os.path.join(tmp, "calls")
        open(log, "w").close()
        env = {
            "PATH": f"{tmp}:{os.environ['PATH']}",
            "STUB_ANSWERS": os.path.join(tmp, "answers"),
            "STUB_LOG": log,
            "CREDENTIAL_CHECK_SERVICES": services,
            "CREDENTIAL_CHECK_SECONDS": seconds,
        }
        if database_url is not None:
            env["DATABASE_URL"] = database_url
        result = subprocess.run(["bash", "-s"], input=probe_source(), capture_output=True, text=True,
                                env=env, timeout=60)
        with open(log) as handle:
            calls = handle.read().splitlines()
        lines = [line.split("\t") for line in result.stdout.splitlines() if line.startswith("credential-check\t")]
        return result, lines, calls

    def test_ok_when_the_app_logs_in(self):
        result, lines, calls = self.run_probe(["0\t{}"])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(lines, [["credential-check", "OK", "PostgreSQL", ""]])
        self.assertEqual(calls, ["migrate status"])

    def test_refused_password_is_a_mismatch_with_the_servers_reason(self):
        _, lines, _ = self.run_probe([f"1\t{AUTH_REJECTED}"])
        self.assertEqual(lines, [["credential-check", "MISMATCH", "PostgreSQL",
                                  'password authentication failed for user "pi-dash"']])

    def test_each_server_rejection_is_a_mismatch(self):
        for text in ('role "pi-dash" does not exist', 'database "pi-dash" does not exist',
                     'role "pi-dash" is not permitted to log in',
                     'no pg_hba.conf entry for host "172.18.0.4", user "pi-dash"',
                     'permission denied for database "pi-dash"'):
            _, lines, _ = self.run_probe([f"1\t{cli_error('error returned from database: ' + text)}"])
            self.assertEqual(lines[0][1], "MISMATCH", text)
            self.assertTrue(text.startswith(lines[0][3].split(",")[0]), (text, lines))

    def test_retries_a_database_that_is_not_up_yet(self):
        result, lines, calls = self.run_probe([f"1\t{REFUSED}", f"1\t{REFUSED}", "0\t{}"])
        self.assertEqual(lines, [["credential-check", "OK", "PostgreSQL", ""]], result.stderr)
        self.assertEqual(len(calls), 3)

    def test_gives_up_as_not_ready_after_the_deadline(self):
        _, lines, _ = self.run_probe([f"1\t{REFUSED}"], seconds="1")
        self.assertEqual(lines, [["credential-check", "NOTREADY", "PostgreSQL", "no answer within 1s"]])

    def test_a_failure_after_login_is_not_a_credential_problem(self):
        _, lines, _ = self.run_probe(["1\tDatabase has migrations newer than this binary; use the matching release"])
        self.assertEqual(lines[0][1], "OK")

    def test_skips_an_external_database(self):
        _, lines, calls = self.run_probe(["0\t{}"], database_url="postgresql://u:p@db.example.com:5432/x")
        self.assertEqual(lines, [["credential-check", "SKIP", "PostgreSQL", "external host db.example.com"]])
        self.assertEqual(calls, [])

    def test_finds_the_host_after_a_password_with_at_signs(self):
        _, lines, _ = self.run_probe(["0\t{}"], database_url="postgresql://u:p%40ss@word@open-dash-db:5432/x")
        self.assertEqual(lines[0][1], "OK")

    def test_skips_without_a_host(self):
        _, lines, _ = self.run_probe(["0\t{}"], database_url=None)
        self.assertEqual(lines, [["credential-check", "SKIP", "PostgreSQL", "no host set"]])

    def test_checks_nothing_unless_asked_for_the_database(self):
        _, lines, calls = self.run_probe(["0\t{}"], services="")
        self.assertEqual((lines, calls), ([], []))


if __name__ == "__main__":
    unittest.main()
