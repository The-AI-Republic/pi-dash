# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""Merge the two 0137 leaves: github-sync unique drop + default-project constraint."""

from django.db import migrations


class Migration(migrations.Migration):
    dependencies = [
        ("db", "0137_drop_github_repository_sync_repository_unique"),
        ("db", "0137_project_unique_default_per_workspace"),
    ]

    operations = []
