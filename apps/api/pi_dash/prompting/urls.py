# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

from django.urls import path

from pi_dash.prompting.views import (
    PromptCompiledEndpoint,
    PromptPreviewEndpoint,
    PromptSectionDetailEndpoint,
    PromptSectionListEndpoint,
)

app_name = "prompting"

urlpatterns = [
    path(
        "workspaces/<slug:slug>/prompt-sections",
        PromptSectionListEndpoint.as_view(),
        name="prompt-section-list",
    ),
    path(
        "workspaces/<slug:slug>/prompt-sections/<str:section_key>",
        PromptSectionDetailEndpoint.as_view(),
        name="prompt-section-detail",
    ),
    path(
        "workspaces/<slug:slug>/prompts/<str:kind>/compiled",
        PromptCompiledEndpoint.as_view(),
        name="prompt-compiled",
    ),
    path(
        "workspaces/<slug:slug>/prompts/<str:kind>/preview",
        PromptPreviewEndpoint.as_view(),
        name="prompt-preview",
    ),
]
