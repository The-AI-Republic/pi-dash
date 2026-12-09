# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

# Module imports
from pi_dash.license.models import Instance
from pi_dash.app.serializers import BaseSerializer
from pi_dash.app.serializers import UserAdminLiteSerializer


class InstanceSerializer(BaseSerializer):
    primary_owner_details = UserAdminLiteSerializer(source="primary_owner", read_only=True)

    class Meta:
        model = Instance
        # The setup proof digest never leaves the server and is never
        # writable through the instance API.
        exclude = ["setup_proof_hash", "setup_proof_issued_at"]
        read_only_fields = ["id", "email", "last_checked_at", "is_setup_done"]
