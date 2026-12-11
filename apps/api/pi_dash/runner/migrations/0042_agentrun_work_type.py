# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""Stamp the effective work type on each run (PDASHOSS01-234).

Audit metadata mirroring ``phase_kind``: which work-type guidance the run's
prompt was composed with. Blank on historical rows (they predate the axis).
"""

from django.db import migrations, models


class Migration(migrations.Migration):
    dependencies = [
        ("runner", "0041_backfill_failure_reason"),
    ]

    operations = [
        migrations.AddField(
            model_name="agentrun",
            name="work_type",
            field=models.CharField(blank=True, default="", max_length=32),
        ),
    ]
