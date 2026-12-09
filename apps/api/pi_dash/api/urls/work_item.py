# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

from django.urls import path

from pi_dash.api.views import (
    GitCodeReviewLinkListCreateAPIEndpoint,
    GitCodeReviewLinkDetailAPIEndpoint,
    GithubPullRequestLinkListCreateAPIEndpoint,
    GithubPullRequestLinkDetailAPIEndpoint,
    IssueListCreateAPIEndpoint,
    IssueDetailAPIEndpoint,
    IssueMoveAPIEndpoint,
    IssueReTickAPIEndpoint,
    IssueRunAiAPIEndpoint,
    IssueWaitAPIEndpoint,
    AgentRunYieldAPIEndpoint,
    IssueLinkListCreateAPIEndpoint,
    IssueLinkDetailAPIEndpoint,
    IssueCommentListCreateAPIEndpoint,
    IssueCommentDetailAPIEndpoint,
    IssueActivityListAPIEndpoint,
    IssueActivityDetailAPIEndpoint,
    IssueAttachmentListCreateAPIEndpoint,
    IssueAttachmentDetailAPIEndpoint,
    WorkspaceIssueAPIEndpoint,
    IssueSearchEndpoint,
    IssueAdvancedSearchEndpoint,
    IssueRelationListCreateAPIEndpoint,
    IssueRelationGroupedAPIEndpoint,
    IssueTreeAPIEndpoint,
    IssueRelationRelateAPIEndpoint,
    IssueRelationUnrelateAPIEndpoint,
    IssueWorkpadAPIEndpoint,
)

# Deprecated url patterns
old_url_patterns = [
    path(
        "workspaces/<str:slug>/issues/search/",
        IssueSearchEndpoint.as_view(http_method_names=["get"]),
        name="issue-search",
    ),
    path(
        "workspaces/<str:slug>/issues/<str:project_identifier>-<str:issue_identifier>/",
        WorkspaceIssueAPIEndpoint.as_view(http_method_names=["get"]),
        name="issue-by-identifier",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/issues/",
        IssueListCreateAPIEndpoint.as_view(http_method_names=["get", "post"]),
        name="issue",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/issues/<uuid:pk>/",
        IssueDetailAPIEndpoint.as_view(http_method_names=["get", "patch", "delete"]),
        name="issue",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/issues/<uuid:issue_id>/links/",
        IssueLinkListCreateAPIEndpoint.as_view(http_method_names=["get", "post"]),
        name="link",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/issues/<uuid:issue_id>/links/<uuid:pk>/",
        IssueLinkDetailAPIEndpoint.as_view(http_method_names=["get", "patch", "delete"]),
        name="link",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/issues/<uuid:issue_id>/comments/",
        IssueCommentListCreateAPIEndpoint.as_view(http_method_names=["get", "post"]),
        name="comment",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/issues/<uuid:issue_id>/comments/<uuid:pk>/",
        IssueCommentDetailAPIEndpoint.as_view(http_method_names=["get", "patch", "delete"]),
        name="comment",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/issues/<uuid:issue_id>/activities/",
        IssueActivityListAPIEndpoint.as_view(http_method_names=["get"]),
        name="activity",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/issues/<uuid:issue_id>/activities/<uuid:pk>/",
        IssueActivityDetailAPIEndpoint.as_view(http_method_names=["get"]),
        name="activity",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/issues/<uuid:issue_id>/issue-attachments/",
        IssueAttachmentListCreateAPIEndpoint.as_view(http_method_names=["get", "post"]),
        name="attachment",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/issues/<uuid:issue_id>/issue-attachments/<uuid:pk>/",
        IssueAttachmentDetailAPIEndpoint.as_view(http_method_names=["get", "patch", "delete"]),
        name="issue-attachment",
    ),
]

# New url patterns with work-items as the prefix
new_url_patterns = [
    path(
        "workspaces/<str:slug>/work-items/search/",
        IssueSearchEndpoint.as_view(http_method_names=["get"]),
        name="work-item-search",
    ),
    path(
        "workspaces/<str:slug>/work-items/search/advanced/",
        IssueAdvancedSearchEndpoint.as_view(http_method_names=["get"]),
        name="work-item-search-advanced",
    ),
    path(
        "workspaces/<str:slug>/work-items/<str:project_identifier>-<str:issue_identifier>/",
        WorkspaceIssueAPIEndpoint.as_view(http_method_names=["get"]),
        name="work-item-by-identifier",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/work-items/",
        IssueListCreateAPIEndpoint.as_view(http_method_names=["get", "post"]),
        name="work-item-list",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/work-items/<uuid:pk>/",
        IssueDetailAPIEndpoint.as_view(http_method_names=["get", "patch", "delete"]),
        name="work-item-detail",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/work-items/<uuid:pk>/move/",
        IssueMoveAPIEndpoint.as_view(http_method_names=["post"]),
        name="work-item-move",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/work-items/<uuid:pk>/re-tick/",
        IssueReTickAPIEndpoint.as_view(http_method_names=["post"]),
        name="work-item-re-tick",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/work-items/<uuid:pk>/wait/",
        IssueWaitAPIEndpoint.as_view(http_method_names=["post"]),
        name="work-item-wait",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/work-items/<uuid:pk>/run-ai/",
        IssueRunAiAPIEndpoint.as_view(http_method_names=["post"]),
        name="work-item-run-ai",
    ),
    path(
        "workspaces/<str:slug>/agent-runs/<uuid:run_id>/yield/",
        AgentRunYieldAPIEndpoint.as_view(http_method_names=["post"]),
        name="agent-run-yield",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/work-items/<uuid:issue_id>/links/",
        IssueLinkListCreateAPIEndpoint.as_view(http_method_names=["get", "post"]),
        name="work-item-link-list",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/work-items/<uuid:issue_id>/links/<uuid:pk>/",
        IssueLinkDetailAPIEndpoint.as_view(http_method_names=["get", "patch", "delete"]),
        name="work-item-link-detail",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/work-items/<uuid:issue_id>/comments/",
        IssueCommentListCreateAPIEndpoint.as_view(http_method_names=["get", "post"]),
        name="work-item-comment-list",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/work-items/<uuid:issue_id>/comments/<uuid:pk>/",
        IssueCommentDetailAPIEndpoint.as_view(http_method_names=["get", "patch", "delete"]),
        name="work-item-comment-detail",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/work-items/<uuid:issue_id>/activities/",
        IssueActivityListAPIEndpoint.as_view(http_method_names=["get"]),
        name="work-item-activity-list",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/work-items/<uuid:issue_id>/activities/<uuid:pk>/",
        IssueActivityDetailAPIEndpoint.as_view(http_method_names=["get"]),
        name="work-item-activity-detail",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/work-items/<uuid:issue_id>/attachments/",
        IssueAttachmentListCreateAPIEndpoint.as_view(http_method_names=["get", "post"]),
        name="work-item-attachment-list",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/work-items/<uuid:issue_id>/attachments/<uuid:pk>/",
        IssueAttachmentDetailAPIEndpoint.as_view(http_method_names=["get", "patch", "delete"]),
        name="work-item-attachment-detail",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/work-items/<uuid:issue_id>/relations/",
        IssueRelationListCreateAPIEndpoint.as_view(http_method_names=["get", "post"]),
        name="work-item-relation-list",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/work-items/<uuid:issue_id>/relations/grouped/",
        IssueRelationGroupedAPIEndpoint.as_view(http_method_names=["get"]),
        name="work-item-relation-grouped",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/work-items/<uuid:issue_id>/relations/relate/",
        IssueRelationRelateAPIEndpoint.as_view(http_method_names=["post"]),
        name="work-item-relation-relate",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/work-items/<uuid:issue_id>/relations/unrelate/",
        IssueRelationUnrelateAPIEndpoint.as_view(http_method_names=["post"]),
        name="work-item-relation-unrelate",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/work-items/<uuid:issue_id>/tree/",
        IssueTreeAPIEndpoint.as_view(http_method_names=["get"]),
        name="work-item-tree",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/work-items/<uuid:issue_id>/workpad/",
        IssueWorkpadAPIEndpoint.as_view(http_method_names=["get", "patch"]),
        name="work-item-workpad",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/work-items/<uuid:issue_id>/github/pull-requests/",
        GithubPullRequestLinkListCreateAPIEndpoint.as_view(http_method_names=["get", "post"]),
        name="work-item-github-pr-list",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/work-items/<uuid:issue_id>/github/pull-requests/<uuid:pk>/",
        GithubPullRequestLinkDetailAPIEndpoint.as_view(http_method_names=["delete"]),
        name="work-item-github-pr-detail",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/work-items/<uuid:issue_id>/code-reviews/",
        GitCodeReviewLinkListCreateAPIEndpoint.as_view(http_method_names=["get", "post"]),
        name="work-item-code-review-list",
    ),
    path(
        "workspaces/<str:slug>/projects/<str:project_id>/work-items/<uuid:issue_id>/code-reviews/<uuid:pk>/",
        GitCodeReviewLinkDetailAPIEndpoint.as_view(http_method_names=["delete"]),
        name="work-item-code-review-detail",
    ),
]

urlpatterns = old_url_patterns + new_url_patterns
