# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

from .approvals import ApprovalDecideEndpoint, ApprovalListEndpoint
from .chat import (
    AgentChatApprovalDecideEndpoint,
    AgentChatApprovalListEndpoint,
    AgentChatCancelEndpoint,
    AgentChatCloseEndpoint,
    AgentChatMessageListEndpoint,
    AgentChatSessionDetailEndpoint,
    AgentChatSessionListEndpoint,
    AgentChatWarmEndpoint,
    ChatApprovalEndpoint,
    ChatClosedEndpoint,
    ChatEventEndpoint,
    ChatFailedEndpoint,
    ChatMessageCompleteEndpoint,
    ChatMessageStartedEndpoint,
    ChatStartedEndpoint,
    chat_event_stream,
)
from .desktop import DesktopEnrollEndpoint
from .engine import (
    EngineCredentialRevokeEndpoint,
    EngineModelTokenEndpoint,
    EngineProfileEndpoint,
)
from .machines import (
    DaemonDevMachineEndpoint,
    DevMachineMergeEndpoint,
    DevMachineReplaceCandidatesEndpoint,
)
from .enrollment import (
    MachineTokenRedeemEndpoint,
    MachineTokenTicketEndpoint,
    RunnerCreateEndpoint,
    RunnerEnrollEndpoint,
    RunnerInviteEndpoint,
    RunnerRefreshEndpoint,
    RunnerReviveEndpoint,
    RunnerSelfRevokeEndpoint,
)
from .metrics import MetricsEndpoint
from .pods import PodDetailEndpoint, PodListEndpoint
from .projects import ProjectListEndpoint
from .register import HealthEndpoint
from .run_endpoints import (
    RunAcceptEndpoint,
    RunApprovalEndpoint,
    RunAwaitingReauthEndpoint,
    RunCancelledEndpoint,
    RunCompletedEndpoint,
    RunEventEndpoint,
    RunFailedEndpoint,
    RunPausedEndpoint,
    RunQueuedEndpoint,
    RunResumedEndpoint,
    RunStartedEndpoint,
    RunStreamUpgradeEndpoint,
)
from .runners import (
    DevMachineDeleteEndpoint,
    DevMachineListEndpoint,
    DevMachineRevokeEndpoint,
    DevMachineRotateEndpoint,
    RunnerDetailEndpoint,
    RunnerListEndpoint,
    RunnerPauseEndpoint,
    RunnerSampleEndpoint,
    RunnerResumeEndpoint,
    RunnerRevokeEndpoint,
)
from .runs import (
    AgentReTickEndpoint,
    AgentRunCancelEndpoint,
    AgentRunDetailEndpoint,
    AgentRunListEndpoint,
    AgentRunReleasePinEndpoint,
)
from .machine_commands import (
    MachineCommandResultEndpoint,
    MachineCreateRunnerEndpoint,
    MachineCreateRunnerStatusEndpoint,
)
from .machine_sessions import (
    MachineSessionDeleteEndpoint,
    MachineSessionOpenEndpoint,
    machine_session_poll,
)
from .sessions import (
    RunnerSessionDeleteEndpoint,
    RunnerSessionOpenEndpoint,
    runner_session_poll,
)

__all__ = [
    "DaemonDevMachineEndpoint",
    "DevMachineMergeEndpoint",
    "DevMachineReplaceCandidatesEndpoint",
    "EngineCredentialRevokeEndpoint",
    "EngineModelTokenEndpoint",
    "EngineProfileEndpoint",
    "ApprovalDecideEndpoint",
    "ApprovalListEndpoint",
    "AgentChatApprovalDecideEndpoint",
    "AgentChatApprovalListEndpoint",
    "AgentChatCancelEndpoint",
    "AgentChatCloseEndpoint",
    "AgentChatMessageListEndpoint",
    "AgentChatSessionDetailEndpoint",
    "AgentChatSessionListEndpoint",
    "AgentChatWarmEndpoint",
    "ChatApprovalEndpoint",
    "ChatClosedEndpoint",
    "ChatEventEndpoint",
    "ChatFailedEndpoint",
    "ChatMessageCompleteEndpoint",
    "ChatMessageStartedEndpoint",
    "ChatStartedEndpoint",
    "chat_event_stream",
    "MachineTokenRedeemEndpoint",
    "MachineTokenTicketEndpoint",
    "DesktopEnrollEndpoint",
    "RunnerCreateEndpoint",
    "RunnerEnrollEndpoint",
    "RunnerInviteEndpoint",
    "RunnerRefreshEndpoint",
    "RunnerReviveEndpoint",
    "RunnerRevokeEndpoint",
    "RunnerSelfRevokeEndpoint",
    "HealthEndpoint",
    "MetricsEndpoint",
    "PodDetailEndpoint",
    "PodListEndpoint",
    "ProjectListEndpoint",
    "DevMachineDeleteEndpoint",
    "DevMachineListEndpoint",
    "DevMachineRevokeEndpoint",
    "DevMachineRotateEndpoint",
    "RunnerDetailEndpoint",
    "RunnerListEndpoint",
    "RunnerPauseEndpoint",
    "RunnerSampleEndpoint",
    "RunnerResumeEndpoint",
    "AgentReTickEndpoint",
    "AgentRunCancelEndpoint",
    "AgentRunDetailEndpoint",
    "AgentRunListEndpoint",
    "AgentRunReleasePinEndpoint",
    "RunAcceptEndpoint",
    "RunApprovalEndpoint",
    "RunAwaitingReauthEndpoint",
    "RunCancelledEndpoint",
    "RunCompletedEndpoint",
    "RunEventEndpoint",
    "RunFailedEndpoint",
    "RunPausedEndpoint",
    "RunQueuedEndpoint",
    "RunResumedEndpoint",
    "RunStartedEndpoint",
    "RunStreamUpgradeEndpoint",
    "RunnerSessionDeleteEndpoint",
    "RunnerSessionOpenEndpoint",
    "runner_session_poll",
    "MachineSessionDeleteEndpoint",
    "MachineSessionOpenEndpoint",
    "machine_session_poll",
    "MachineCommandResultEndpoint",
    "MachineCreateRunnerEndpoint",
    "MachineCreateRunnerStatusEndpoint",
]
