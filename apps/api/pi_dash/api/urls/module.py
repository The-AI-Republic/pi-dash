# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

from django.urls import path

from pi_dash.api.views import (
    ModuleListCreateAPIEndpoint,
    ModuleDetailAPIEndpoint,
    ModuleIssueListCreateAPIEndpoint,
    ModuleIssueDetailAPIEndpoint,
    ModuleArchiveUnarchiveAPIEndpoint,
)

urlpatterns = [
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/modules/",
        ModuleListCreateAPIEndpoint.as_view(http_method_names=["get", "post"]),
        name="modules",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/modules/<uuid:pk>/",
        ModuleDetailAPIEndpoint.as_view(http_method_names=["get", "patch", "delete"]),
        name="modules-detail",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/modules/<uuid:module_id>/module-issues/",
        ModuleIssueListCreateAPIEndpoint.as_view(http_method_names=["get", "post"]),
        name="module-issues",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/modules/<uuid:module_id>/module-issues/<uuid:issue_id>/",
        ModuleIssueDetailAPIEndpoint.as_view(http_method_names=["delete"]),
        name="module-issues-detail",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/modules/<uuid:pk>/archive/",
        ModuleArchiveUnarchiveAPIEndpoint.as_view(http_method_names=["post"]),
        name="module-archive",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/archived-modules/",
        ModuleArchiveUnarchiveAPIEndpoint.as_view(http_method_names=["get"]),
        name="module-archive-list",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/archived-modules/<uuid:pk>/unarchive/",
        ModuleArchiveUnarchiveAPIEndpoint.as_view(http_method_names=["delete"]),
        name="module-unarchive",
    ),
]
