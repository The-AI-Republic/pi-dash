"""Unit tests for the job-name spellings helper (PDASHOSS01-527). No backend."""

import pytest

from _harness.task_names import matches, spellings

NAME = "open_dash.bgtasks.issue_activities_task.issue_activity"
LEGACY = "pi_dash.bgtasks.issue_activities_task.issue_activity"


def test_spellings_from_either_namespace():
    assert spellings(NAME) == (NAME, LEGACY)
    assert spellings(LEGACY) == (NAME, LEGACY)
    assert spellings("open_dash.license.bgtasks.x.y") == (
        "open_dash.license.bgtasks.x.y",
        "pi_dash.license.bgtasks.x.y",
    )


def test_matches_both_spellings_only():
    assert matches(NAME, NAME)
    assert matches(LEGACY, NAME)
    assert not matches("open_dash.bgtasks.issue_activities_task.other", NAME)
    assert not matches(None, NAME)


def test_rejects_non_job_names():
    with pytest.raises(ValueError):
        spellings("issue_activity")
