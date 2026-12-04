"""Per-operation essentials: the live document must match FX-OPENAPI-04.

``rust-api/fixtures/v1_openapi/FX-OPENAPI-04.doc_essentials.json`` pins, for
every ``/api/v1/`` path x method, the ``operationId``, ``tags``, ``summary``,
``parameters`` and ``responses`` Django renders. The Rust document is built
from that fixture (``OPERATIONS_JSON`` in
``rust-api/crates/services/src/v1_openapi/doc.rs``), so the fixture is only as
good as its capture. Running this test against Django proves the capture is
current; running it against Rust proves the port serves what was captured.

Comparison is on parsed values, as for the route golden: key and path order
are not part of the contract (byte identity is not required of the port).

When Django legitimately changes an operation, re-capture the fixture from the
live document (TRACE.md, FX-OPENAPI-04), regenerate ``OPERATIONS_JSON``, and
review the diff; never blanket-update to chase green.
"""

import json
from pathlib import Path

import pytest

FIXTURE = (
    Path(__file__).resolve().parents[2]
    / "fixtures"
    / "v1_openapi"
    / "FX-OPENAPI-04.doc_essentials.json"
)
ESSENTIAL_KEYS = ("operationId", "tags", "summary", "parameters", "responses")


def essentials(doc: dict) -> dict:
    """``{path: {method: {key: value-or-None}}}`` for every operation in ``doc``."""
    return {
        path: {
            method: {k: op.get(k) for k in ESSENTIAL_KEYS} for method, op in ops.items()
        }
        for path, ops in doc["paths"].items()
    }


@pytest.fixture(scope="module")
def pinned() -> dict:
    return json.loads(FIXTURE.read_text())["operations"]


@pytest.mark.contract
def test_operation_set_matches_fixture(doc, pinned):
    live = {(p, m) for p, ops in doc["paths"].items() for m in ops}
    want = {(p, m) for p, ops in pinned.items() for m in ops}
    assert sorted(live - want) == [], (
        "operations served but not pinned in FX-OPENAPI-04"
    )
    assert sorted(want - live) == [], (
        "operations pinned in FX-OPENAPI-04 but not served"
    )


@pytest.mark.contract
def test_operation_essentials_match_fixture(doc, pinned):
    live = essentials(doc)
    mismatched = [
        (path, method, key)
        for path, ops in pinned.items()
        for method, op in ops.items()
        if method in live.get(path, {})
        for key in ESSENTIAL_KEYS
        if live[path][method][key] != op.get(key)
    ]
    assert mismatched == []
