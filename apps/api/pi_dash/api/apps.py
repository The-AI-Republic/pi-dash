# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

from django.apps import AppConfig


class ApiConfig(AppConfig):
    name = "pi_dash.api"

    def ready(self):
        # Import authentication extensions to register them with drf-spectacular
        try:
            import pi_dash.utils.openapi.auth  # noqa
        except ImportError:
            pass
