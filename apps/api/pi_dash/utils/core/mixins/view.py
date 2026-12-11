# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""
Mixins for Django REST Framework views.
"""


class ReadReplicaControlMixin:
    """
    Mixin to control read replica usage in DRF views.
    Set use_read_replica = True/False to route read operations to
    replica/primary database. Works with ReadReplicaRoutingMiddleware.
    Usage:
        class MyViewSet(ReadReplicaControlMixin, ModelViewSet):
            use_read_replica = True  # Use replica for GET requests
    Note:
        - Only affects GET, HEAD, OPTIONS requests
        - Write operations always use primary database
        - Defaults to True for safe replica usage
    """

    use_read_replica: bool = True
