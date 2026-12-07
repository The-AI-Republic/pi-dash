# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""Add ``AgentRun.failure_reason`` (PDASHOSS01-183).

Indexed CharField holding the canonical failure taxonomy value from
``pi_dash.runner.failure.RunFailureReason``. Blank for every non-failed
run; classified at write time in ``finalize_agent_run`` /
``finalize_run_terminal``. Existing failed rows are backfilled by 0041.
"""

from django.db import migrations, models


class Migration(migrations.Migration):
    dependencies = [
        ("runner", "0039_issue_assigned_runner"),
    ]

    operations = [
        migrations.AddField(
            model_name="agentrun",
            name="failure_reason",
            field=models.CharField(blank=True, db_index=True, default="", max_length=64),
        ),
    ]
