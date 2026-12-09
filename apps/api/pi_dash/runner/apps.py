# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

from django.apps import AppConfig


class RunnerConfig(AppConfig):
    name = "pi_dash.runner"
    label = "runner"
    verbose_name = "Pi Dash Runner"
    default_auto_field = "django.db.models.BigAutoField"

    def ready(self):
        # Import for side effects: registers post_save(Project) handler that
        # auto-creates a default pod per new project. See runner/signals.py.
        from pi_dash.runner import signals  # noqa: F401
        from pi_dash.cloud_agent import checks  # noqa: F401
        from pi_dash.managed_runner import checks as managed_checks  # noqa: F401
