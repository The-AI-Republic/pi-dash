# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""Exit 0 only when the instance can actually serve requests.

"Ready" means: the database answers, every migration is applied, the cache
answers, and (when asked) the given HTTP endpoints return 2xx. A migration
that failed leaves its migration unapplied, so a failed migration can never be
reported as ready. Nothing is cached between checks, so the first check after
the fault is fixed reports ready without restarting anything.

Used by the self-host installer and the all-in-one image health check:

    python manage.py check_readiness [--http URL ...] [--wait SECONDS]
"""

import time
import urllib.error
import urllib.request
import uuid

from django.core.cache import cache
from django.core.management.base import BaseCommand, CommandError
from django.db import DEFAULT_DB_ALIAS, connections
from django.db.migrations.executor import MigrationExecutor

# Names shown in the "not ready" message; the full list can be long after an
# upgrade, and the first few are enough to find the failing app.
MAX_LISTED_MIGRATIONS = 5


def _describe(exc):
    # The exception type and first line only: driver messages can carry the
    # connection string on later lines.
    first_line = str(exc).strip().splitlines()[0] if str(exc).strip() else ""
    return f"{type(exc).__name__}: {first_line}" if first_line else type(exc).__name__


def check_database():
    """Return a problem string, or ``None`` when the database answers."""
    connection = connections[DEFAULT_DB_ALIAS]
    try:
        connection.ensure_connection()
        with connection.cursor() as cursor:
            cursor.execute("SELECT 1")
    except Exception as exc:  # any driver error means "not ready"
        return f"database unreachable ({_describe(exc)})"
    finally:
        # Fresh connection per check so a recovered database is seen at once.
        connection.close()
    return None


def pending_migrations():
    """Return ``app.name`` for every migration not yet applied."""
    connection = connections[DEFAULT_DB_ALIAS]
    try:
        executor = MigrationExecutor(connection)
        targets = executor.loader.graph.leaf_nodes()
        plan = executor.migration_plan(targets)
    finally:
        connection.close()
    return [f"{migration.app_label}.{migration.name}" for migration, _backwards in plan]


def check_cache():
    """Return a problem string, or ``None`` when the cache round-trips."""
    key = f"readiness-probe:{uuid.uuid4().hex}"
    try:
        cache.set(key, "1", timeout=10)
        value = cache.get(key)
        cache.delete(key)
    except Exception as exc:
        return f"cache unreachable ({_describe(exc)})"
    if value != "1":
        return "cache did not return the value it was given"
    return None


def check_http(url):
    """Return a problem string, or ``None`` when ``url`` answers 2xx."""
    try:
        with urllib.request.urlopen(url, timeout=5) as response:
            status = response.status
    except urllib.error.HTTPError as exc:
        return f"{url} returned HTTP {exc.code}"
    except Exception as exc:
        return f"{url} unreachable ({_describe(exc)})"
    if not 200 <= status < 300:
        return f"{url} returned HTTP {status}"
    return None


def collect_problems(http_urls):
    """Every reason the instance is not ready; empty means ready."""
    problem = check_database()
    if problem:
        # Migration state cannot be read without a database.
        return [problem]

    problems = []
    try:
        pending = pending_migrations()
    except Exception as exc:
        problems.append(f"migration state unreadable ({_describe(exc)})")
    else:
        if pending:
            listed = ", ".join(pending[:MAX_LISTED_MIGRATIONS])
            more = len(pending) - MAX_LISTED_MIGRATIONS
            suffix = f" and {more} more" if more > 0 else ""
            problems.append(f"{len(pending)} unapplied migration(s): {listed}{suffix}")

    problem = check_cache()
    if problem:
        problems.append(problem)

    for url in http_urls:
        problem = check_http(url)
        if problem:
            problems.append(problem)
    return problems


class Command(BaseCommand):
    help = (
        "Exit 0 only when the database answers, all migrations are applied, "
        "the cache answers and every --http URL returns 2xx."
    )

    def add_arguments(self, parser):
        parser.add_argument(
            "--http",
            dest="http_urls",
            action="append",
            default=[],
            metavar="URL",
            help="Also require this URL to answer 2xx (repeatable).",
        )
        parser.add_argument(
            "--wait",
            type=int,
            default=0,
            metavar="SECONDS",
            help="Keep checking for up to SECONDS before reporting not ready.",
        )
        parser.add_argument(
            "--interval",
            type=int,
            default=3,
            metavar="SECONDS",
            help="Pause between checks while waiting (default 3).",
        )

    def handle(self, *args, **options):
        http_urls = options["http_urls"]
        wait = max(options["wait"], 0)
        interval = max(options["interval"], 1)

        waited = 0
        while True:
            problems = collect_problems(http_urls)
            if not problems:
                self.stdout.write(self.style.SUCCESS("ready"))
                return
            if waited >= wait:
                break
            if options["verbosity"] > 1:
                self.stderr.write("not ready yet: " + "; ".join(problems))
            time.sleep(interval)
            waited += interval

        raise CommandError("not ready: " + "; ".join(problems))
