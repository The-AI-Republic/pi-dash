# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.

"""The contributor `./setup.sh` must be safe to re-run.

Run:  python3 -m unittest discover -s deployments/quickstart/tests
"""

import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[3]
SETUP = REPO / "setup.sh"


class DevSetupRerunTest(unittest.TestCase):
    """The contributor `./setup.sh` must not clobber env files on rerun."""

    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="pidash-setup-"))
        for svc in ("", "web", "api", "space", "admin", "live"):
            d = self.tmp / "apps" / svc if svc else self.tmp
            d.mkdir(parents=True, exist_ok=True)
            (d / ".env.example").write_text(f"EXAMPLE_{svc or 'root'}=1\n")
        (self.tmp / "setup.sh").write_text(SETUP.read_text())
        self.bin = self.tmp / "bin"
        self.bin.mkdir()
        for tool in ("corepack", "pnpm"):
            f = self.bin / tool
            f.write_text("#!/bin/bash\nexit 0\n")
            f.chmod(0o755)

    def run_setup(self):
        return subprocess.run(
            ["bash", "setup.sh"], cwd=self.tmp, capture_output=True, text=True,
            env={"PATH": f"{self.bin}:{os.environ['PATH']}", "HOME": str(self.tmp)},
        )

    def test_rerun_keeps_env_and_secret_key(self):
        self.assertEqual(self.run_setup().returncode, 0)
        api_env = self.tmp / "apps" / "api" / ".env"
        api_env.write_text(api_env.read_text() + "MY_EDIT=1\n")
        before = api_env.read_text()
        r = self.run_setup()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(api_env.read_text(), before)
        self.assertEqual(len(re.findall(r"^SECRET_KEY=", before, re.M)), 1)
        self.assertNotIn(re.search(r'SECRET_KEY="?(\w+)', before).group(1), r.stdout + r.stderr)


if __name__ == "__main__":
    unittest.main()
