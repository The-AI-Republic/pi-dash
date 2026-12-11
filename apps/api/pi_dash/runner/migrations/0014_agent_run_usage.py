# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

from django.db import migrations, models


class Migration(migrations.Migration):
    dependencies = [
        ("runner", "0013_agent_chat"),
    ]

    operations = [
        migrations.AddField(
            model_name="agentrun",
            name="input_tokens",
            field=models.BigIntegerField(blank=True, null=True),
        ),
        migrations.AddField(
            model_name="agentrun",
            name="llm_model",
            field=models.CharField(blank=True, default="", max_length=128),
        ),
        migrations.AddField(
            model_name="agentrun",
            name="output_tokens",
            field=models.BigIntegerField(blank=True, null=True),
        ),
        migrations.AddField(
            model_name="agentrun",
            name="total_tokens",
            field=models.BigIntegerField(blank=True, null=True),
        ),
        migrations.AddField(
            model_name="runnerlivestate",
            name="llm_model",
            field=models.CharField(blank=True, max_length=128, null=True),
        ),
    ]
