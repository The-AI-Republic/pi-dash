# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

from .project import (
    ProjectDeployBoardPublicSettingsEndpoint,
    WorkspaceProjectDeployBoardEndpoint,
    WorkspaceProjectAnchorEndpoint,
    ProjectMembersEndpoint,
)

from .issue import (
    IssueCommentPublicViewSet,
    IssueReactionPublicViewSet,
    CommentReactionPublicViewSet,
    IssueVotePublicViewSet,
    IssueRetrievePublicEndpoint,
    ProjectIssuesPublicEndpoint,
)

from .intake import IntakeIssuePublicViewSet

from .cycle import ProjectCyclesEndpoint

from .module import ProjectModulesEndpoint

from .state import ProjectStatesEndpoint

from .label import ProjectLabelsEndpoint

from .asset import EntityAssetEndpoint, AssetRestoreEndpoint, EntityBulkAssetEndpoint

from .meta import ProjectMetaDataEndpoint
