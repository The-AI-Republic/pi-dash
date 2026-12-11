# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.
"""The two v1 work item link endpoints must build their read queryset in one place.

``IssueLinkListCreateAPIEndpoint`` and ``IssueLinkDetailAPIEndpoint`` used to
carry identical copies of ``get_queryset`` (scoping plus the conditional
``expand=issue`` join). Two copies drift apart; one shared definition cannot.
The behaviour itself is covered by
``tests/contract/api/test_issue_expand_state_detail.py``.
"""

import pytest

from pi_dash.api.views.issue import (
    IssueLinkDetailAPIEndpoint,
    IssueLinkListCreateAPIEndpoint,
    IssueLinkQuerysetMixin,
)


@pytest.mark.unit
@pytest.mark.parametrize("endpoint", [IssueLinkListCreateAPIEndpoint, IssueLinkDetailAPIEndpoint])
def test_link_endpoints_share_one_queryset_definition(endpoint):
    assert issubclass(endpoint, IssueLinkQuerysetMixin)
    assert endpoint.get_queryset is IssueLinkQuerysetMixin.get_queryset
