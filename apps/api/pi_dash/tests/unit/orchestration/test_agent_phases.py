# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""Tests for ``pi_dash.orchestration.agent_phases``.

The registry is the source of truth for which states tick and which
prompt template each ticking phase uses. Coverage is exhaustive over
every ``StateGroup`` value so adding a new group later is forced to
also decide whether it ticks.
"""

from __future__ import annotations

import pytest

from pi_dash.db.models.state import StateGroup
from pi_dash.orchestration import agent_phases
from pi_dash.prompting.models import PromptTemplate


class _StubState:
    def __init__(self, group: str, name: str):
        self.group = group
        self.name = name


@pytest.mark.unit
def test_phases_contains_started_in_progress():
    cfg = agent_phases.PHASES[StateGroup.STARTED.value]
    assert cfg.state_name == "In Progress"
    assert cfg.template_name == PromptTemplate.DEFAULT_NAME
    assert cfg.fresh_session_on_entry is False
    assert cfg.disarm_on_completed is True


@pytest.mark.unit
def test_phases_contains_review_in_review():
    cfg = agent_phases.PHASES[StateGroup.REVIEW.value]
    assert cfg.state_name == "In Review"
    assert cfg.template_name == "review"
    assert cfg.fresh_session_on_entry is True
    assert cfg.disarm_on_completed is True


@pytest.mark.unit
def test_is_ticking_state_true_for_review_in_review():
    state = _StubState(StateGroup.REVIEW.value, "In Review")
    assert agent_phases.is_ticking_state(state) is True


@pytest.mark.unit
def test_template_name_for_review_in_review_is_review():
    name = agent_phases.template_name_for(
        _StubState(StateGroup.REVIEW.value, "In Review")
    )
    assert name == "review"


@pytest.mark.unit
def test_is_ticking_state_true_for_started_in_progress():
    state = _StubState(StateGroup.STARTED.value, "In Progress")
    assert agent_phases.is_ticking_state(state) is True


@pytest.mark.unit
def test_phases_contains_test_in_test():
    cfg = agent_phases.PHASES[StateGroup.TEST.value]
    assert cfg.state_name == "In Test"
    assert cfg.template_name == "test"
    # Entering In Test from a different ticking phase must start a fresh
    # session so the `test` body lands as the actual system prompt.
    assert cfg.fresh_session_on_entry is True
    assert cfg.disarm_on_completed is True


@pytest.mark.unit
def test_is_ticking_state_true_for_test_in_test():
    # In Test is a first-class ticking phase (PDASHOSS01-80) — moving an
    # issue there wakes the agent, exactly like In Progress / In Review.
    state = _StubState(StateGroup.TEST.value, "In Test")
    assert agent_phases.is_ticking_state(state) is True


@pytest.mark.unit
def test_template_name_for_test_in_test_is_test():
    name = agent_phases.template_name_for(
        _StubState(StateGroup.TEST.value, "In Test")
    )
    assert name == "test"


@pytest.mark.unit
def test_is_ticking_state_false_for_test_with_custom_name():
    # A custom workspace state name in the test group still does not tick.
    state = _StubState(StateGroup.TEST.value, "QA")
    assert agent_phases.is_ticking_state(state) is False


@pytest.mark.unit
def test_is_ticking_state_false_for_started_with_custom_name():
    # Workspaces with custom state names within a ticking group still
    # do not tick — the registry pins the literal state name per group.
    state = _StubState(StateGroup.STARTED.value, "Doing")
    assert agent_phases.is_ticking_state(state) is False


@pytest.mark.unit
def test_is_ticking_state_false_for_none():
    assert agent_phases.is_ticking_state(None) is False


@pytest.mark.unit
@pytest.mark.parametrize(
    "group",
    [
        g.value
        for g in StateGroup
        if g.value not in agent_phases.PHASES
    ],
)
def test_is_ticking_state_false_for_unregistered_groups(group):
    # All non-registered groups stay non-ticking — backlog, unstarted,
    # completed, cancelled, triage today.
    assert agent_phases.is_ticking_state(_StubState(group, "any")) is False


@pytest.mark.unit
def test_phase_config_for_returns_started_config():
    cfg = agent_phases.phase_config_for(
        _StubState(StateGroup.STARTED.value, "In Progress")
    )
    assert cfg is not None
    assert cfg.state_name == "In Progress"


@pytest.mark.unit
def test_phase_config_for_none_when_state_is_none():
    assert agent_phases.phase_config_for(None) is None


@pytest.mark.unit
def test_phase_config_for_none_when_state_name_doesnt_match():
    cfg = agent_phases.phase_config_for(
        _StubState(StateGroup.STARTED.value, "Doing")
    )
    assert cfg is None


@pytest.mark.unit
def test_template_name_for_started_in_progress_is_coding_task():
    name = agent_phases.template_name_for(
        _StubState(StateGroup.STARTED.value, "In Progress")
    )
    assert name == PromptTemplate.DEFAULT_NAME == "coding-task"


@pytest.mark.unit
def test_template_name_for_unregistered_state_falls_back_to_default():
    name = agent_phases.template_name_for(
        _StubState(StateGroup.COMPLETED.value, "Done")
    )
    assert name == PromptTemplate.DEFAULT_NAME


@pytest.mark.unit
def test_every_phase_owns_a_distinct_interval_column():
    """Cadence is per stage (rhythm differs), budget is one pool per issue.
    Each phase resolves its own interval column; there is no per-phase cap
    column any more."""
    from pi_dash.orchestration.agent_phases import CADENCE_FIELDS, PHASES

    keys = [cfg.cadence_key for cfg in PHASES.values()]
    assert len(set(keys)) == len(keys)
    for key in keys:
        assert key in CADENCE_FIELDS
    columns = [CADENCE_FIELDS[k].project_interval for k in keys]
    assert len(set(columns)) == len(columns)
    for fields in CADENCE_FIELDS.values():
        assert not hasattr(fields, "ticker_max_ticks")
        assert not hasattr(fields, "project_max_ticks")


@pytest.mark.unit
def test_cadence_fields_for_unregistered_state_falls_back_to_impl():
    from pi_dash.orchestration.agent_phases import (
        CADENCE_FIELDS,
        cadence_fields_for,
    )

    class _S:
        group = "review"
        name = "Peer Review"  # custom name — not the registered state

    assert cadence_fields_for(_S()) is CADENCE_FIELDS["impl"]
    assert cadence_fields_for(None) is CADENCE_FIELDS["impl"]


@pytest.mark.unit
def test_hand_off_phases_do_not_auto_pause_on_cap():
    """In Review and In Test hand back to a human on cap exhaustion; only
    the implementation phase auto-Pauses. Declared on ``PhaseConfig`` so a
    phase added later must answer for itself instead of inheriting a
    silently-wrong default."""
    from pi_dash.orchestration.agent_phases import PHASES, auto_pauses_on_cap

    assert PHASES["started"].auto_pause_on_cap is True
    assert PHASES["review"].auto_pause_on_cap is False
    assert PHASES["test"].auto_pause_on_cap is False

    class _S:
        def __init__(self, group, name):
            self.group, self.name = group, name

    assert auto_pauses_on_cap(_S("started", "In Progress")) is True
    assert auto_pauses_on_cap(_S("test", "In Test")) is False
    # A non-ticking state never reaches the cap path.
    assert auto_pauses_on_cap(_S("completed", "Done")) is False
