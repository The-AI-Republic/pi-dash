# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""``check_readiness`` reports ready only when migrations and services are up.

The installer and the all-in-one image both rely on this command's exit code,
so the cases below pin the contract: any unapplied migration (which is what a
failed ``migrate`` leaves behind) or unreachable service is "not ready", and
the very next check after the fault is fixed is "ready".
"""

from io import StringIO
from unittest import mock

import pytest
from django.core.management import call_command
from django.core.management.base import CommandError

MODULE = "pi_dash.db.management.commands.check_readiness"


@pytest.fixture
def services_up():
    """Every probe healthy; individual tests break one at a time."""
    with (
        mock.patch(f"{MODULE}.check_database", return_value=None) as db,
        mock.patch(f"{MODULE}.pending_migrations", return_value=[]) as migrations,
        mock.patch(f"{MODULE}.check_cache", return_value=None) as cache,
        mock.patch(f"{MODULE}.check_http", return_value=None) as http,
        mock.patch(f"{MODULE}.time.sleep", return_value=None) as sleep,
    ):
        yield {
            "db": db,
            "migrations": migrations,
            "cache": cache,
            "http": http,
            "sleep": sleep,
        }


def run(*args):
    out, err = StringIO(), StringIO()
    call_command("check_readiness", *args, stdout=out, stderr=err)
    return out.getvalue(), err.getvalue()


@pytest.mark.unit
class TestCheckReadiness:
    def test_ready_when_everything_is_up(self, services_up):
        out, _ = run()
        assert "ready" in out.lower()

    def test_failed_migration_is_never_ready(self, services_up):
        services_up["migrations"].return_value = ["db.0999_broken"]

        with pytest.raises(CommandError) as excinfo:
            run()

        assert "db.0999_broken" in str(excinfo.value)

    def test_failed_migration_stays_unready_for_the_whole_wait(self, services_up):
        services_up["migrations"].return_value = ["db.0999_broken"]

        with pytest.raises(CommandError):
            run("--wait", "30", "--interval", "5")

        # It kept checking instead of giving up (or passing) early.
        assert services_up["migrations"].call_count > 1

    def test_recovers_once_the_migration_is_fixed(self, services_up):
        services_up["migrations"].return_value = ["db.0999_broken"]
        with pytest.raises(CommandError):
            run()

        services_up["migrations"].return_value = []
        out, _ = run()
        assert "ready" in out.lower()

    def test_wait_recovers_without_restart(self, services_up):
        services_up["migrations"].side_effect = [
            ["db.0999_broken"],
            ["db.0999_broken"],
            [],
        ]

        out, _ = run("--wait", "60", "--interval", "1")

        assert "ready" in out.lower()
        assert services_up["migrations"].call_count == 3

    def test_unreachable_database_is_not_ready(self, services_up):
        services_up["db"].return_value = "database: connection refused"

        with pytest.raises(CommandError) as excinfo:
            run()

        assert "database" in str(excinfo.value)
        # No migration check is attempted against a database we cannot reach.
        services_up["migrations"].assert_not_called()

    def test_unreachable_cache_is_not_ready(self, services_up):
        services_up["cache"].return_value = "cache: timeout"

        with pytest.raises(CommandError) as excinfo:
            run()

        assert "cache" in str(excinfo.value)

    def test_http_probe_only_runs_when_requested(self, services_up):
        run()
        services_up["http"].assert_not_called()

        run("--http", "http://localhost:8000/")
        services_up["http"].assert_called_once_with("http://localhost:8000/")

    def test_failing_http_probe_is_not_ready(self, services_up):
        services_up["http"].return_value = "http://localhost:8000/: HTTP 502"

        with pytest.raises(CommandError) as excinfo:
            run("--http", "http://localhost:8000/")

        assert "502" in str(excinfo.value)


@pytest.mark.unit
class TestPendingMigrations:
    """The real migration probe, against a stubbed migration executor."""

    def test_lists_unapplied_migrations(self):
        from pi_dash.db.management.commands import check_readiness

        migration = mock.Mock(app_label="db", spec=["app_label", "name"])
        migration.name = "0999_broken"
        executor = mock.Mock()
        executor.loader.graph.leaf_nodes.return_value = [("db", "0999_broken")]
        executor.migration_plan.return_value = [(migration, False)]

        with mock.patch(f"{MODULE}.MigrationExecutor", return_value=executor):
            assert check_readiness.pending_migrations() == ["db.0999_broken"]

    def test_empty_when_fully_migrated(self):
        from pi_dash.db.management.commands import check_readiness

        executor = mock.Mock()
        executor.migration_plan.return_value = []

        with mock.patch(f"{MODULE}.MigrationExecutor", return_value=executor):
            assert check_readiness.pending_migrations() == []
