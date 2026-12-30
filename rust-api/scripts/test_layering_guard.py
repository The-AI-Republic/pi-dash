#!/usr/bin/env python3
"""Unit tests for layering_guard.py (pure stdlib, temporary trees only)."""

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent / "layering_guard.py"


def run(root, allow, *mode):
    return subprocess.run(
        [sys.executable, str(SCRIPT), "--root", str(root),
         "--allowlist", str(allow), *mode],
        capture_output=True, text=True,
    )


HANDLER_SRC = """\
use pidash_services::domain::issues::partial_update;
use pidash_services::read::DecodedIssue;

pub async fn update(pool: &sqlx::PgPool) {
    let _ = pidash_services::read::fetch_one(pool).await;
    let _ = Entity::find().all(pool).await;
    let _ = pool.begin().await;
    let _ = pidash_services::domain::issues::partial_update(pool).await;
    let _ = pidash_storage::put(pool).await;
}

async fn actor() {}

#[cfg(test)]
mod tests {
    async fn t(pool: &sqlx::PgPool) {
        let _ = Entity::find().all(pool).await;
    }
}
"""


class LayeringGuardTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name) / "rust-api"
        self.allow = self.root / "scripts" / "layering_allowlist.txt"
        self.src = self.root / "crates" / "api" / "src"
        self.src.mkdir(parents=True)
        self.allow.parent.mkdir(parents=True)
        (self.src / "app_issues").mkdir()
        self._write("app_issues/handlers.rs", HANDLER_SRC)

    def tearDown(self):
        self._tmp.cleanup()

    def _write(self, rel, text):
        path = self.src / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")

    def _seed(self):
        result = run(self.root, self.allow, "--seed")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.allow.write_text(result.stdout, encoding="utf-8")

    def test_seed_then_check_passes_and_ignores_tests(self):
        self._seed()
        text = self.allow.read_text(encoding="utf-8")
        self.assertIn("app_issues/handlers.rs | R1_DB | 2", text)
        self.assertIn("app_issues/handlers.rs | R2_DOMAIN | 2", text)
        self.assertIn("app_issues/handlers.rs | R3_READ | 1", text)
        self.assertIn("app_issues/handlers.rs | R4_OUTSIDE | 1", text)
        self.assertIn("TOTAL | R7_DEFS | 1", text)
        result = run(self.root, self.allow, "--check")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_count_above_allowlist_fails(self):
        self._seed()
        self._write("app_issues/handlers.rs",
                    HANDLER_SRC + "\nasync fn more(pool: &sqlx::PgPool) {"
                    " let _ = Entity::find().all(pool).await; }\n")
        result = run(self.root, self.allow, "--check")
        self.assertEqual(result.returncode, 1)
        self.assertIn("above allowlist", result.stderr)

    def test_count_below_allowlist_fails_until_lowered(self):
        self._seed()
        self._write("app_issues/handlers.rs", HANDLER_SRC.replace(
            "    let _ = Entity::find().all(pool).await;\n", ""))
        result = run(self.root, self.allow, "--check")
        self.assertEqual(result.returncode, 1)
        self.assertIn("below allowlist", result.stderr)

    def test_new_file_with_violations_fails(self):
        self._seed()
        self._write("app_issues/new.rs",
                    "async fn x(pool: &sqlx::PgPool) {"
                    " let _ = Entity::find().all(pool).await; }\n")
        result = run(self.root, self.allow, "--check")
        self.assertEqual(result.returncode, 1)
        self.assertIn("has no allowlist entry", result.stderr)

    def test_exempt_directory_is_not_scanned(self):
        self._seed()
        self._write("middleware/auth.rs",
                    "async fn x(pool: &sqlx::PgPool) {"
                    " let _ = Entity::find().all(pool).await; }\n")
        result = run(self.root, self.allow, "--check")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_r7_counts_plumbing_in_exempt_directories(self):
        self._seed()
        self._write("middleware/auth.rs",
                    "pub struct Denial;\n"
                    "pub async fn actor() {}\n"
                    "pub const PROJECT_ADMIN: i32 = 15;\n")
        result = run(self.root, self.allow, "--check")
        self.assertEqual(result.returncode, 1)
        self.assertIn("TOTAL: R7_DEFS is 4, above allowlist 1", result.stderr)

    def test_r3_counts_aliased_and_glob_imports(self):
        self._seed()
        self._write("app_issues/handlers.rs",
                    "use pidash_services::read::load_issue as load;\n"
                    "use pidash_services::read::{fetch_one as fetch};\n"
                    "use pidash_services::read::*;\n"
                    "pub async fn x(pool: &sqlx::PgPool) {\n"
                    "    let _ = load(pool).await;\n"
                    "    let _ = fetch(pool).await;\n"
                    "    let _ = exported_loader(pool).await;\n"
                    "}\n")
        read = self.root / "crates" / "services" / "src" / "read"
        read.mkdir(parents=True)
        (read / "mod.rs").write_text(
            "pub fn exported_loader(pool: &sqlx::PgPool) {}\n",
            encoding="utf-8")
        result = run(self.root, self.allow, "--check")
        self.assertEqual(result.returncode, 1)
        self.assertIn("R3_READ count 3 is above allowlist 1", result.stderr)

    def test_operations_rules_are_zero_outside_legacy(self):
        self._seed()
        ops = self.root / "crates" / "services" / "src" / "operations"
        (ops / "legacy").mkdir(parents=True)
        (ops / "issue.rs").write_text(
            "use axum::StatusCode;\nuse crate::app_issues::render;\n",
            encoding="utf-8")
        (ops / "legacy" / "old.rs").write_text(
            "use axum::StatusCode;\nuse crate::app_issues::render;\n",
            encoding="utf-8")
        result = run(self.root, self.allow, "--check")
        self.assertEqual(result.returncode, 1)
        self.assertIn("issue.rs: R5_HTTP count 2 (must be zero)", result.stderr)
        self.assertIn("issue.rs: R6_FRONTEND count 1 (must be zero)", result.stderr)
        self.assertNotIn("legacy/old.rs", result.stderr)
        self.assertIn("layering_guard_operations_rules=on", result.stdout)
        # Once the offending file moves under legacy/, the check passes.
        (ops / "legacy" / "issue.rs").write_text(
            (ops / "issue.rs").read_text(encoding="utf-8"), encoding="utf-8")
        (ops / "issue.rs").unlink()
        result = run(self.root, self.allow, "--check")
        self.assertEqual(result.returncode, 0, result.stderr)


if __name__ == "__main__":
    unittest.main(verbosity=2)
