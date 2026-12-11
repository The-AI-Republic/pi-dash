# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

from django.apps import AppConfig


class AssistantConfig(AppConfig):
    default_auto_field = "django.db.models.BigAutoField"
    name = "pi_dash.assistant"
    label = "assistant"
    verbose_name = "AI Assistant"

    def ready(self):
        # Register tools onto the module-level agent at import time.
        from pi_dash.assistant import tools  # noqa: F401
