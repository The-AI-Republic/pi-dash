# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""Invalidate everything issued over plain HTTP, after a move to HTTPS.

Usage (once the instance answers on its https:// origin)::

    python manage.py https_cutover --yes

Signs every browser out, expires pending approvals, revokes machine
credentials and closes runner/machine control sessions. Each computer then
signs in again with ``pidash auth login --url https://<host> --force``.
Prints a JSON summary of what it revoked. Safe to run again.
"""

from __future__ import annotations

import json

from django.conf import settings
from django.core.management.base import BaseCommand, CommandError

from pi_dash.runner.services.https_cutover import run_https_cutover


class Command(BaseCommand):
    help = "After switching to HTTPS: end every session, approval and machine credential issued over HTTP."

    def add_arguments(self, parser):
        parser.add_argument(
            "--yes",
            action="store_true",
            help="Confirm: every user and every computer has to sign in again.",
        )

    def handle(self, *args, yes: bool = False, **options):
        origin = str(getattr(settings, "WEB_URL", "") or "")
        if not origin.lower().startswith("https://"):
            raise CommandError(
                f"WEB_URL is {origin or '(unset)'!s}; switch the instance to its https:// origin first, then run this."
            )
        if not yes:
            raise CommandError("This signs out every user and computer. Re-run with --yes to proceed.")
        result = run_https_cutover()
        self.stdout.write(json.dumps({"origin": origin, **result.as_dict()}))
