# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

from .project import (
    ProjectListCreateAPIEndpoint,
    ProjectDetailAPIEndpoint,
    ProjectArchiveUnarchiveAPIEndpoint,
    ProjectSummaryAPIEndpoint,
)

from .state import (
    StateListCreateAPIEndpoint,
    StateDetailAPIEndpoint,
)

from .issue import (
    WorkspaceIssueAPIEndpoint,
    IssueListCreateAPIEndpoint,
    IssueDetailAPIEndpoint,
    IssueMoveAPIEndpoint,
    IssueReTickAPIEndpoint,
    IssueRunAiAPIEndpoint,
    IssueWaitAPIEndpoint,
    AgentRunYieldAPIEndpoint,
    LabelListCreateAPIEndpoint,
    LabelDetailAPIEndpoint,
    IssueLinkListCreateAPIEndpoint,
    IssueLinkDetailAPIEndpoint,
    IssueCommentListCreateAPIEndpoint,
    IssueCommentDetailAPIEndpoint,
    IssueActivityListAPIEndpoint,
    IssueActivityDetailAPIEndpoint,
    IssueAttachmentListCreateAPIEndpoint,
    IssueAttachmentDetailAPIEndpoint,
    IssueSearchEndpoint,
    IssueAdvancedSearchEndpoint,
    IssueRelationListCreateAPIEndpoint,
    IssueRelationGroupedAPIEndpoint,
    IssueTreeAPIEndpoint,
    IssueRelationRelateAPIEndpoint,
    IssueRelationUnrelateAPIEndpoint,
    IssueWorkpadAPIEndpoint,
)

from .github_pr import (
    GithubPullRequestLinkListCreateAPIEndpoint,
    GithubPullRequestLinkDetailAPIEndpoint,
)

from .git_code_review import (
    GitCodeReviewLinkListCreateAPIEndpoint,
    GitCodeReviewLinkDetailAPIEndpoint,
)

from .cycle import (
    CycleListCreateAPIEndpoint,
    CycleDetailAPIEndpoint,
    CycleIssueListCreateAPIEndpoint,
    CycleIssueDetailAPIEndpoint,
    TransferCycleIssueAPIEndpoint,
    CycleArchiveUnarchiveAPIEndpoint,
)

from .module import (
    ModuleListCreateAPIEndpoint,
    ModuleDetailAPIEndpoint,
    ModuleIssueListCreateAPIEndpoint,
    ModuleIssueDetailAPIEndpoint,
    ModuleArchiveUnarchiveAPIEndpoint,
)

from .member import ProjectMemberListCreateAPIEndpoint, ProjectMemberDetailAPIEndpoint, WorkspaceMemberAPIEndpoint

from .intake import (
    IntakeIssueListCreateAPIEndpoint,
    IntakeIssueDetailAPIEndpoint,
)

from .asset import UserAssetEndpoint, UserServerAssetEndpoint, GenericAssetEndpoint

from .user import UserEndpoint

from .invite import WorkspaceInvitationsViewset

from .sticky import StickyViewSet

from .page import PageListAPIEndpoint, PageDetailAPIEndpoint, PageArchiveAPIEndpoint

from .runner import RunnerDeleteEndpoint, RunnerListAPIEndpoint

from .scheduler import (
    WorkspaceSchedulerDetailAPIEndpoint,
    WorkspaceSchedulerListAPIEndpoint,
    ProjectSchedulerListAPIEndpoint,
    ProjectSchedulerBindingAPIEndpoint,
    ProjectSchedulerDetailAPIEndpoint,
    ProjectSchedulerRunNowAPIEndpoint,
    ProjectSchedulerRunsAPIEndpoint,
)
