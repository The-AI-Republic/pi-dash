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
        # The env examples setup.sh copies (NEWPIDASH-382): root, the Rust
        # stack and live. apps/api's is there to prove it is not copied.
        placeholder = "change-me-generate-with-setup-sh"
        examples = {
            ".env.example": "EXAMPLE_root=1\n",
            "rust-api/.env.example": (
                f"SECRET_KEY={placeholder}\nASSISTANT_ENCRYPTION_KEY={placeholder}\n"
                f"LIVE_SERVER_SECRET_KEY={placeholder}\n"
            ),
            "apps/live/.env.example": 'LIVE_SERVER_SECRET_KEY="secret-key"\n',
            "apps/api/.env.example": "EXAMPLE_api=1\n",
        }
        for rel, text in examples.items():
            (self.tmp / rel).parent.mkdir(parents=True, exist_ok=True)
            (self.tmp / rel).write_text(text)
        (self.tmp / "setup.sh").write_text(SETUP.read_text())
        self.bin = self.tmp / "bin"
        self.bin.mkdir()
        # docker is stubbed: setup.sh runs the compose migrator, which this
        # test does not exercise.
        for tool in ("corepack", "pnpm", "docker"):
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
        rust_env = self.tmp / "rust-api" / ".env"
        rust_env.write_text(rust_env.read_text() + "MY_EDIT=1\n")
        before = rust_env.read_text()
        r = self.run_setup()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(rust_env.read_text(), before)
        self.assertEqual(len(re.findall(r"^SECRET_KEY=", before, re.M)), 1)
        self.assertNotIn(re.search(r'SECRET_KEY="?(\w+)', before).group(1), r.stdout + r.stderr)
        # The Django env file is gone with the native migrator.
        self.assertFalse((self.tmp / "apps" / "api" / ".env").exists())

    def test_rerun_keeps_generated_secrets(self):
        self.assertEqual(self.run_setup().returncode, 0)
        rust_env = self.tmp / "rust-api" / ".env"
        live_env = self.tmp / "apps" / "live" / ".env"
        before = (rust_env.read_text(), live_env.read_text())
        self.assertNotIn("change-me-generate-with-setup-sh", before[0])
        r = self.run_setup()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual((rust_env.read_text(), live_env.read_text()), before)
        # Rust and live share one LIVE_SERVER_SECRET_KEY.
        key = re.search(r"^LIVE_SERVER_SECRET_KEY=(\S+)$", before[0], re.M).group(1)
        self.assertIn(f"LIVE_SERVER_SECRET_KEY={key}", before[1])

    def test_failed_migrator_fails_setup(self):
        (self.bin / "docker").write_text("#!/bin/bash\nexit 3\n")
        r = self.run_setup()
        self.assertNotEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("Nothing else was started", r.stdout + r.stderr)


if __name__ == "__main__":
    unittest.main()
