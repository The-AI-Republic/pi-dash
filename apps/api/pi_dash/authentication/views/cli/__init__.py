# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

from .device import (
    DeviceCodeStartEndpoint,
    DeviceCodeTokenEndpoint,
    DeviceCodeApproveEndpoint,
    DeviceCodeRevokeEndpoint,
    DeviceMachineTokenEndpoint,
    WorkspaceListEndpoint,
)
from .handoff import (
    DesktopHandoffIssueEndpoint,
    DesktopHandoffRedeemEndpoint,
)

__all__ = [
    "DeviceCodeStartEndpoint",
    "DeviceCodeTokenEndpoint",
    "DeviceCodeApproveEndpoint",
    "DeviceCodeRevokeEndpoint",
    "DeviceMachineTokenEndpoint",
    "WorkspaceListEndpoint",
    "DesktopHandoffIssueEndpoint",
    "DesktopHandoffRedeemEndpoint",
]
