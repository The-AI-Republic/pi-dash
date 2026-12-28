"""The AIO start script writes operator values to the env file verbatim.

Runs a copy of ``deployments/aio/community/start.sh`` against a copy of
``variables.env`` (the image's ``open_dash.env``), with supervisord swapped for
a dump of the environment it would have started with. Checks that values
holding characters ``sed`` treats specially (``&``, ``|``, ``\\``), as a
database password may, are written unchanged. Run:
``python -m pytest apps/proxy/tests``.
"""

import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

AIO = Path(__file__).resolve().parents[3] / "deployments" / "aio" / "community"
SUPERVISORD = "/usr/bin/supervisord -c /etc/supervisor/conf.d/supervisor.conf"

REQUIRED = {
    "DOMAIN_NAME": "pidash.example.com",
    "DATABASE_URL": "postgresql://u:p@db:5432/pidash",
    "REDIS_URL": "redis://redis:6379",
    "AMQP_URL": "amqp://u:p@mq:5672/",
    "AWS_REGION": "us-east-1",
    "AWS_ACCESS_KEY_ID": "key",
    "AWS_SECRET_ACCESS_KEY": "secret",
    "AWS_S3_BUCKET_NAME": "uploads",
    "SECRET_KEY": "s" * 64,
    "LIVE_SERVER_SECRET_KEY": "l" * 64,
    "ASSISTANT_ENCRYPTION_KEY": "a" * 44,
}


class AioStartEnvTest(unittest.TestCase):
    def run_start(self, **extra):
        work = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, work)
        script = (AIO / "start.sh").read_text()
        self.assertIn(SUPERVISORD, script)
        script = script.replace(SUPERVISORD, 'env -0 > "$ENV_DUMP"')
        (work / "start.sh").write_text(script)
        shutil.copy(AIO / "variables.env", work / "open_dash.env")
        bin_dir = work / "bin"
        bin_dir.mkdir()
        (bin_dir / "clear").write_text("#!/bin/sh\n")
        (bin_dir / "clear").chmod(0o755)
        # start.sh migrates before supervisord; stand in for the migrator.
        (bin_dir / "pidash-api").write_text("#!/bin/sh\n")
        (bin_dir / "pidash-api").chmod(0o755)
        dump = work / "env.dump"
        env = {
            "PATH": f"{bin_dir}{os.pathsep}{os.environ['PATH']}",
            "ENV_DUMP": str(dump),
            **REQUIRED,
            **extra,
        }
        result = subprocess.run(
            ["bash", str(work / "start.sh")],
            cwd=work,
            env=env,
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
        )
        output = result.stdout + result.stderr
        self.assertEqual(0, result.returncode, msg=output)
        self.env_file = (work / "open_dash.env").read_text()
        pairs = dump.read_text().split("\0")
        return dict(p.split("=", 1) for p in pairs if "=" in p)

    def test_sed_special_characters_are_written_verbatim(self):
        url = "postgresql://u:p&a|b@db:5432/pidash"
        env = self.run_start(DATABASE_URL=url)
        self.assertIn(f"\nDATABASE_URL={url}\n", self.env_file)
        self.assertEqual(env["DATABASE_URL"], url)

    def test_backslash_is_written_verbatim_to_the_env_file(self):
        # The export's xargs drops backslashes for every key (it always
        # has); the file write itself must keep them.
        url = "postgresql://u:p\\q@db:5432/pidash"
        self.run_start(DATABASE_URL=url)
        self.assertIn(f"\nDATABASE_URL={url}\n", self.env_file)


if __name__ == "__main__":
    unittest.main()
