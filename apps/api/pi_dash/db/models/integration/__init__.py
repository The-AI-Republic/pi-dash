# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

from .base import Integration, WorkspaceIntegration
from .github import (
    GithubAppInstallation,
    GithubAppInstallSession,
    GithubPullRequestLink,
    GithubWebhookDelivery,
    GithubRepository,
    GithubRepositorySync,
    GithubIssueSync,
    GithubCommentSync,
)
from .git import (
    GitProviderAccount,
    GitProviderInstallSession,
    GitRepository,
    GitRepositoryBinding,
    GitIssueSync,
    GitCommentSync,
    GitCodeReviewLink,
    GitWebhookDelivery,
    GitWebhookRegistration,
)
from .slack import SlackProjectSync
