# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

from .user import UserLiteSerializer
from .workspace import WorkspaceLiteSerializer
from .project import (
    ProjectSerializer,
    ProjectLiteSerializer,
    ProjectCreateSerializer,
    ProjectUpdateSerializer,
)
from .issue import (
    IssueSerializer,
    LabelCreateUpdateSerializer,
    LabelSerializer,
    IssueLinkSerializer,
    GitCodeReviewLinkSerializer,
    GithubPullRequestLinkSerializer,
    IssueCommentSerializer,
    IssueAttachmentSerializer,
    IssueActivitySerializer,
    IssueExpandSerializer,
    IssueLiteSerializer,
    IssueWorkpadSerializer,
    IssueAttachmentUploadSerializer,
    IssueSearchSerializer,
    IssueAdvancedSearchResultSerializer,
    IssueAdvancedSearchResponseSerializer,
    IssueCommentCreateSerializer,
    IssueLinkCreateSerializer,
    IssueLinkUpdateSerializer,
    IssueRelationCreateSerializer,
    IssueRelationResponseSerializer,
    IssueRelationSerializer,
    RelatedIssueSerializer,
)
from .state import StateLiteSerializer, StateSerializer
from .cycle import (
    CycleSerializer,
    CycleIssueSerializer,
    CycleLiteSerializer,
    CycleIssueRequestSerializer,
    TransferCycleIssueRequestSerializer,
    CycleCreateSerializer,
    CycleUpdateSerializer,
)
from .module import (
    ModuleSerializer,
    ModuleIssueSerializer,
    ModuleLiteSerializer,
    ModuleIssueRequestSerializer,
    ModuleCreateSerializer,
    ModuleUpdateSerializer,
)
from .intake import (
    IntakeIssueSerializer,
    IntakeIssueCreateSerializer,
    IntakeIssueUpdateSerializer,
)
from .estimate import EstimateSerializer, EstimatePointSerializer
from .asset import (
    UserAssetUploadSerializer,
    AssetUpdateSerializer,
    GenericAssetUploadSerializer,
    GenericAssetUpdateSerializer,
    FileAssetSerializer,
)
from .invite import WorkspaceInviteSerializer
from .member import ProjectMemberSerializer
from .sticky import StickySerializer
from .page import (
    PageLiteSerializer,
    PageDetailSerializer,
    PageCreateSerializer,
    PageUpdateSerializer,
)
from .scheduler import (
    SchedulerAPISerializer,
    SchedulerBindingAPISerializer,
    SchedulerRunAPISerializer,
)
