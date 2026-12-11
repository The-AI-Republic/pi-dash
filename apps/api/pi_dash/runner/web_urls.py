# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""Web-app facing runner API (session auth) — mounted under ``/api/runners/``."""

from django.urls import path

from pi_dash.runner.views import (
    AgentChatApprovalDecideEndpoint,
    AgentChatApprovalListEndpoint,
    AgentChatCancelEndpoint,
    AgentChatCloseEndpoint,
    AgentChatMessageListEndpoint,
    AgentChatSessionDetailEndpoint,
    AgentChatSessionListEndpoint,
    AgentChatWarmEndpoint,
    AgentReTickEndpoint,
    AgentRunCancelEndpoint,
    AgentRunDetailEndpoint,
    AgentRunListEndpoint,
    AgentRunReleasePinEndpoint,
    ApprovalDecideEndpoint,
    ApprovalListEndpoint,
    DevMachineDeleteEndpoint,
    DevMachineListEndpoint,
    DevMachineRevokeEndpoint,
    DevMachineRotateEndpoint,
    MachineCreateRunnerEndpoint,
    MachineCreateRunnerStatusEndpoint,
    MachineTokenTicketEndpoint,
    PodDetailEndpoint,
    PodListEndpoint,
    ProjectListEndpoint,
    RunnerDetailEndpoint,
    RunnerInviteEndpoint,
    RunnerListEndpoint,
    RunnerPauseEndpoint,
    RunnerResumeEndpoint,
    RunnerReviveEndpoint,
    RunnerRevokeEndpoint,
    RunnerSampleEndpoint,
    chat_event_stream,
)

urlpatterns = [
    path("", RunnerListEndpoint.as_view(), name="runner-list"),
    path("dev-machines/", DevMachineListEndpoint.as_view(), name="dev-machine-list"),
    path(
        "dev-machines/<uuid:machine_id>/revoke/",
        DevMachineRevokeEndpoint.as_view(),
        name="dev-machine-revoke",
    ),
    path(
        "dev-machines/<uuid:machine_id>/rotate/",
        DevMachineRotateEndpoint.as_view(),
        name="dev-machine-rotate",
    ),
    # Cloud-driven runner creation on a connected dev machine.
    path(
        "dev-machines/<uuid:machine_id>/create-runner/",
        MachineCreateRunnerEndpoint.as_view(),
        name="dev-machine-create-runner",
    ),
    path(
        "dev-machines/<uuid:machine_id>/create-runner/<uuid:request_id>/",
        MachineCreateRunnerStatusEndpoint.as_view(),
        name="dev-machine-create-runner-status",
    ),
    # Hard-delete a dev-machine connection (destructive counterpart to
    # revoke). Bare ``<machine_id>/`` — the action routes above carry an
    # extra path segment, so they still match first.
    path(
        "dev-machines/<uuid:machine_id>/",
        DevMachineDeleteEndpoint.as_view(),
        name="dev-machine-delete",
    ),
    # Deprecated token-mint route retained only to return a clear 410.
    # New runners are created by `pidash runner add` through the
    # API-token authenticated v1 endpoint.
    path(
        "invites/",
        RunnerInviteEndpoint.as_view(),
        name="runner-invite",
    ),
    path(
        "machine-tokens/<uuid:workspace_id>/tickets/",
        MachineTokenTicketEndpoint.as_view(),
        name="machine-token-ticket",
    ),
    path(
        "<uuid:runner_id>/",
        RunnerDetailEndpoint.as_view(),
        name="runner-detail",
    ),
    path(
        "<uuid:runner_id>/pause/",
        RunnerPauseEndpoint.as_view(),
        name="runner-pause",
    ),
    path(
        "<uuid:runner_id>/resume/",
        RunnerResumeEndpoint.as_view(),
        name="runner-resume",
    ),
    path(
        "<uuid:runner_id>/revoke/",
        RunnerRevokeEndpoint.as_view(),
        name="runner-revoke",
    ),
    path(
        "<uuid:runner_id>/sample/",
        RunnerSampleEndpoint.as_view(),
        name="runner-sample",
    ),
    path(
        "<uuid:runner_id>/revive/",
        RunnerReviveEndpoint.as_view(),
        name="runner-revive",
    ),
    # Pods
    path("pods/", PodListEndpoint.as_view(), name="pod-list"),
    path(
        "pods/<uuid:pod_id>/",
        PodDetailEndpoint.as_view(),
        name="pod-detail",
    ),
    # Projects (read-only, scoped to caller's workspaces).
    path("projects/", ProjectListEndpoint.as_view(), name="project-list"),
    # Runs
    path("runs/", AgentRunListEndpoint.as_view(), name="runner-runs"),
    path("re-tick/", AgentReTickEndpoint.as_view(), name="runner-re-tick"),
    path(
        "runs/<uuid:run_id>/",
        AgentRunDetailEndpoint.as_view(),
        name="runner-run-detail",
    ),
    path(
        "runs/<uuid:run_id>/cancel/",
        AgentRunCancelEndpoint.as_view(),
        name="runner-run-cancel",
    ),
    path(
        "runs/<uuid:run_id>/release-pin/",
        AgentRunReleasePinEndpoint.as_view(),
        name="runner-run-release-pin",
    ),
    path(
        "approvals/",
        ApprovalListEndpoint.as_view(),
        name="runner-approvals",
    ),
    path(
        "approvals/<uuid:approval_id>/decide/",
        ApprovalDecideEndpoint.as_view(),
        name="runner-approval-decide",
    ),
    # Direct runner chat
    path(
        "chat/sessions/",
        AgentChatSessionListEndpoint.as_view(),
        name="runner-chat-sessions",
    ),
    path(
        "chat/sessions/<uuid:session_id>/",
        AgentChatSessionDetailEndpoint.as_view(),
        name="runner-chat-session-detail",
    ),
    path(
        "chat/sessions/<uuid:session_id>/messages/",
        AgentChatMessageListEndpoint.as_view(),
        name="runner-chat-messages",
    ),
    path(
        "chat/sessions/<uuid:session_id>/warm/",
        AgentChatWarmEndpoint.as_view(),
        name="runner-chat-warm",
    ),
    path(
        "chat/sessions/<uuid:session_id>/events/",
        chat_event_stream,
        name="runner-chat-events",
    ),
    path(
        "chat/sessions/<uuid:session_id>/cancel/",
        AgentChatCancelEndpoint.as_view(),
        name="runner-chat-cancel",
    ),
    path(
        "chat/sessions/<uuid:session_id>/close/",
        AgentChatCloseEndpoint.as_view(),
        name="runner-chat-close",
    ),
    path(
        "chat/approvals/",
        AgentChatApprovalListEndpoint.as_view(),
        name="runner-chat-approvals",
    ),
    path(
        "chat/approvals/<uuid:approval_id>/decide/",
        AgentChatApprovalDecideEndpoint.as_view(),
        name="runner-chat-approval-decide",
    ),
]
