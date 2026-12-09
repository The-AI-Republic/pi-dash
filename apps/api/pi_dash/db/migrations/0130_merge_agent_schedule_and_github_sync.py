# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

from django.db import migrations


class Migration(migrations.Migration):
    dependencies = [
        ("db", "0128_relax_github_repository_sync_unique_together"),
        ("db", "0129_backfill_agent_schedules"),
    ]

    operations = []
