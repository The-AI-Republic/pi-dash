# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

from django.urls import path

from pi_dash.loop.views import AutoPMJobEndpoint, AutoPMSettingsEndpoint

urlpatterns = [
    path("users/me/auto-pm/", AutoPMSettingsEndpoint.as_view(), name="auto-pm-settings"),
    path("users/me/auto-pm/jobs/<str:slug>/", AutoPMJobEndpoint.as_view(), name="auto-pm-job"),
]
