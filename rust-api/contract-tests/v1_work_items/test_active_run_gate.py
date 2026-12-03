"""Unit tests for the DIFF-44 transition gate. Needs no backend.

The gate must not look at the response: once the Django half of
PDASHOSS01-407 is in the checkout, a Django read without ``active_run`` has
to fail the contract cases, not select the legacy expectation.
"""

from _harness import diffs

from . import conftest
from .conftest import django_lacks_active_run


def _serializer(tmp_path, text):
    path = tmp_path / "issue.py"
    path.write_text(text)
    return path


def test_django_with_support_in_checkout_requires_the_block(monkeypatch, tmp_path):
    monkeypatch.setenv(diffs.BACKEND_ENV_VAR, "django")
    monkeypatch.delenv(conftest.DJANGO_ACTIVE_RUN_ENV, raising=False)
    path = _serializer(tmp_path, "ACTIVE_RUN_CONTEXT = 'active_run_viewer'\n")
    monkeypatch.setattr(conftest, "DJANGO_ISSUE_SERIALIZER", path)
    assert django_lacks_active_run() is False


def test_django_without_support_in_checkout_pins_the_absence(monkeypatch, tmp_path):
    monkeypatch.setenv(diffs.BACKEND_ENV_VAR, "django")
    monkeypatch.delenv(conftest.DJANGO_ACTIVE_RUN_ENV, raising=False)
    path = _serializer(tmp_path, "class IssueSerializer: ...\n")
    monkeypatch.setattr(conftest, "DJANGO_ISSUE_SERIALIZER", path)
    assert django_lacks_active_run() is True


def test_unreadable_serializer_requires_the_block(monkeypatch, tmp_path):
    monkeypatch.setenv(diffs.BACKEND_ENV_VAR, "django")
    monkeypatch.delenv(conftest.DJANGO_ACTIVE_RUN_ENV, raising=False)
    monkeypatch.setattr(conftest, "DJANGO_ISSUE_SERIALIZER", tmp_path / "missing.py")
    assert django_lacks_active_run() is False


def test_explicit_flag_overrides_the_checkout(monkeypatch, tmp_path):
    monkeypatch.setenv(diffs.BACKEND_ENV_VAR, "django")
    path = _serializer(tmp_path, "class IssueSerializer: ...\n")
    monkeypatch.setattr(conftest, "DJANGO_ISSUE_SERIALIZER", path)
    monkeypatch.setenv(conftest.DJANGO_ACTIVE_RUN_ENV, "1")
    assert django_lacks_active_run() is False
    monkeypatch.setenv(conftest.DJANGO_ACTIVE_RUN_ENV, "0")
    assert django_lacks_active_run() is True


def test_rust_never_takes_the_legacy_path(monkeypatch, tmp_path):
    monkeypatch.setenv(diffs.BACKEND_ENV_VAR, "rust")
    monkeypatch.setenv(conftest.DJANGO_ACTIVE_RUN_ENV, "0")
    assert django_lacks_active_run() is False
