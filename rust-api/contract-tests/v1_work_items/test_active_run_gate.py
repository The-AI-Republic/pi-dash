"""Unit tests for the DIFF-44 transition gate. Needs no backend.

The gate must not infer Django's support from anything a Django change could
remove together with the block (the response, the serializer source). The
legacy expectation is taken only on an explicit
``PIDASH_CONTRACT_DJANGO_ACTIVE_RUN=0`` (a pre-#3493 Django checkout); by
default, and in CI, the block is required.
"""

from pathlib import Path

from _harness import diffs

from . import conftest
from .conftest import django_lacks_active_run

WORKFLOWS = Path(__file__).resolve().parents[3] / ".github" / "workflows"
# The job that runs this suite in CI. The Django oracle workflow the guard
# used to read (rust-api-contract-tests-v1-work-items.yml) was retired in
# #3685, so the guard now covers every workflow instead of one file name.
SUITE_WORKFLOW = WORKFLOWS / "rust-api-contract-rust.yml"


def test_django_requires_the_block_by_default(monkeypatch):
    monkeypatch.setenv(diffs.BACKEND_ENV_VAR, "django")
    monkeypatch.delenv(conftest.DJANGO_ACTIVE_RUN_ENV, raising=False)
    assert django_lacks_active_run() is False


def test_gate_does_not_read_the_django_source(monkeypatch):
    # A Django change that drops both the block and any marker in the
    # serializer must still fail the contract cases.
    monkeypatch.setenv(diffs.BACKEND_ENV_VAR, "django")
    monkeypatch.delenv(conftest.DJANGO_ACTIVE_RUN_ENV, raising=False)
    assert not hasattr(conftest, "DJANGO_ISSUE_SERIALIZER")
    assert django_lacks_active_run() is False


def test_unrecognised_flag_value_requires_the_block(monkeypatch):
    monkeypatch.setenv(diffs.BACKEND_ENV_VAR, "django")
    monkeypatch.setenv(conftest.DJANGO_ACTIVE_RUN_ENV, "maybe")
    assert django_lacks_active_run() is False


def test_explicit_flag_selects_the_expectation(monkeypatch):
    monkeypatch.setenv(diffs.BACKEND_ENV_VAR, "django")
    monkeypatch.setenv(conftest.DJANGO_ACTIVE_RUN_ENV, "1")
    assert django_lacks_active_run() is False
    monkeypatch.setenv(conftest.DJANGO_ACTIVE_RUN_ENV, "0")
    assert django_lacks_active_run() is True


def test_rust_never_takes_the_legacy_path(monkeypatch):
    monkeypatch.setenv(diffs.BACKEND_ENV_VAR, "rust")
    monkeypatch.setenv(conftest.DJANGO_ACTIVE_RUN_ENV, "0")
    assert django_lacks_active_run() is False


def test_ci_job_requires_the_block_on_django():
    # The Django half (#3493) is on main, so no CI job may opt out: a Django
    # read that drops active_run has to fail CI. Scan every workflow so a
    # rename or a new job cannot slip the opt-out past this guard.
    assert SUITE_WORKFLOW.is_file(), f"missing {SUITE_WORKFLOW}"
    workflows = sorted(WORKFLOWS.glob("*.y*ml"))
    opted_out = [
        p.name
        for p in workflows
        if conftest.DJANGO_ACTIVE_RUN_ENV in p.read_text(encoding="utf-8")
    ]
    assert opted_out == []
