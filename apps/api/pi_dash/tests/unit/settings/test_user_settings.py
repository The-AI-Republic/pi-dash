# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""The namespaced user-settings seam.

The property worth protecting: ``Profile.settings`` is writable through the
profile API by every authenticated user, so it must accept *only* what the
running build declares. An unvalidated bag is an unbounded per-user JSON store,
not a settings field.
"""

from __future__ import annotations

import pytest

from pi_dash.core import user_settings as core_user_settings
from pi_dash.ee.settings import user_settings

pytestmark = pytest.mark.unit


def _declare(monkeypatch, schema):
    monkeypatch.setattr(user_settings, "known_settings_schema", lambda: schema)


class _Profile:
    def __init__(self, settings=None):
        self.settings = settings


# --------------------------------------------------------------------------- #
# CE declares nothing
# --------------------------------------------------------------------------- #


def test_ce_declares_no_namespaces():
    # The bag exists but nothing may go in it until a build says otherwise.
    assert user_settings.known_settings_schema() == {}


def test_ce_schema_comes_from_the_non_overlayed_oss_declaration(monkeypatch):
    """Downstream builds need a stable public declaration they can extend."""
    public = {"notifications": {"daily_digest": False}}
    monkeypatch.setattr(core_user_settings, "base_settings_schema", lambda: public)

    assert user_settings.known_settings_schema() == public


def test_every_write_is_refused_when_nothing_is_declared():
    with pytest.raises(ValueError):
        user_settings.validate_settings_patch({"openhub": {"apps_enabled": True}})


def test_an_empty_patch_is_accepted():
    assert user_settings.validate_settings_patch({}) == {}


# --------------------------------------------------------------------------- #
# Validation is a closed allow-list
# --------------------------------------------------------------------------- #


def test_a_declared_namespace_and_key_round_trips(monkeypatch):
    _declare(monkeypatch, {"openhub": {"apps_enabled": False}})
    assert user_settings.validate_settings_patch({"openhub": {"apps_enabled": True}}) == {
        "openhub": {"apps_enabled": True}
    }


def test_an_undeclared_namespace_is_refused(monkeypatch):
    _declare(monkeypatch, {"openhub": {"apps_enabled": False}})
    with pytest.raises(ValueError, match="unknown settings namespace"):
        user_settings.validate_settings_patch({"attacker": {"blob": "x" * 100}})


def test_an_undeclared_key_inside_a_known_namespace_is_refused(monkeypatch):
    # The namespace being legitimate must not make it an open bucket.
    _declare(monkeypatch, {"openhub": {"apps_enabled": False}})
    with pytest.raises(ValueError, match="unknown settings key"):
        user_settings.validate_settings_patch({"openhub": {"apps_enabled": True, "junk": 1}})


@pytest.mark.parametrize("bad", ["a string", 42, ["a", "list"], None])
def test_a_non_object_payload_is_refused(bad):
    with pytest.raises(ValueError, match="must be an object"):
        user_settings.validate_settings_patch(bad)


def test_a_non_object_namespace_value_is_refused(monkeypatch):
    _declare(monkeypatch, {"openhub": {"apps_enabled": False}})
    with pytest.raises(ValueError, match="must be an object"):
        user_settings.validate_settings_patch({"openhub": "yes"})


# --------------------------------------------------------------------------- #
# ...of names *and* values
# --------------------------------------------------------------------------- #


def test_a_value_of_the_wrong_type_is_refused(monkeypatch):
    # Allow-listing key names alone still leaves the bag an unbounded per-user
    # JSON store: the name is declared, so anything may sit under it.
    _declare(monkeypatch, {"openhub": {"apps_enabled": False}})
    with pytest.raises(ValueError, match="must be of type bool"):
        user_settings.validate_settings_patch({"openhub": {"apps_enabled": "x" * 10_000}})


def test_a_bool_is_not_accepted_for_an_int_key(monkeypatch):
    # bool subclasses int, so a naive isinstance check lets True through as 1.
    _declare(monkeypatch, {"ns": {"count": 0}})
    with pytest.raises(ValueError, match="must be of type int"):
        user_settings.validate_settings_patch({"ns": {"count": True}})


def test_an_int_is_not_accepted_for_a_bool_key(monkeypatch):
    _declare(monkeypatch, {"ns": {"on": False}})
    with pytest.raises(ValueError, match="must be of type bool"):
        user_settings.validate_settings_patch({"ns": {"on": 1}})


def test_an_int_is_accepted_for_a_float_key(monkeypatch):
    _declare(monkeypatch, {"ns": {"ratio": 1.0}})
    assert user_settings.validate_settings_patch({"ns": {"ratio": 2}}) == {"ns": {"ratio": 2}}


def test_a_container_is_refused_for_an_untyped_key(monkeypatch):
    # A None default declares no type, so scalars pass and containers — the
    # shapes that grow without bound — do not.
    _declare(monkeypatch, {"ns": {"anything": None}})
    assert user_settings.validate_settings_patch({"ns": {"anything": "ok"}}) == {"ns": {"anything": "ok"}}
    with pytest.raises(ValueError, match="must be a scalar"):
        user_settings.validate_settings_patch({"ns": {"anything": {"nested": "object"}}})


def test_an_oversized_payload_is_refused(monkeypatch):
    # Types alone do not bound size: a str-typed key accepts a megabyte of str.
    _declare(monkeypatch, {"ns": {"note": ""}})
    oversized = "x" * (user_settings.MAX_SETTINGS_PATCH_BYTES + 1)
    with pytest.raises(ValueError, match="too large"):
        user_settings.validate_settings_patch({"ns": {"note": oversized}})


# --------------------------------------------------------------------------- #
# Merge semantics
# --------------------------------------------------------------------------- #


def test_extending_a_schema_preserves_public_namespaces_and_merges_shared_ones():
    public = {
        "notifications": {"daily_digest": False},
        "assistant": {"public_tools": True},
    }
    private = {
        "openhub": {"apps_enabled": False},
        "assistant": {"private_models": True},
    }

    assert core_user_settings.extend_settings_schema(public, private) == {
        "notifications": {"daily_digest": False},
        "assistant": {"public_tools": True, "private_models": True},
        "openhub": {"apps_enabled": False},
    }


def test_extending_a_schema_does_not_mutate_either_input():
    public = {"assistant": {"public_tools": True}}
    private = {"assistant": {"private_models": True}}

    core_user_settings.extend_settings_schema(public, private)

    assert public == {"assistant": {"public_tools": True}}
    assert private == {"assistant": {"private_models": True}}


def test_extending_a_schema_rejects_a_key_owned_by_both_builds():
    with pytest.raises(ValueError, match="settings schema collision.*apps_enabled"):
        core_user_settings.extend_settings_schema(
            {"openhub": {"apps_enabled": True}},
            {"openhub": {"apps_enabled": False}},
        )


def test_patching_one_namespace_leaves_the_others_intact():
    # The failure this guards: two surfaces patching different namespaces and
    # silently dropping each other's values.
    stored = {"openhub": {"apps_enabled": True}, "other": {"k": 1}}
    merged = user_settings.merge_settings(stored, {"other": {"k": 2}})
    assert merged == {"openhub": {"apps_enabled": True}, "other": {"k": 2}}


def test_merging_into_an_empty_bag_works():
    assert user_settings.merge_settings(None, {"openhub": {"apps_enabled": True}}) == {
        "openhub": {"apps_enabled": True}
    }


def test_merge_does_not_mutate_the_stored_bag():
    stored = {"openhub": {"apps_enabled": False}}
    user_settings.merge_settings(stored, {"openhub": {"apps_enabled": True}})
    assert stored == {"openhub": {"apps_enabled": False}}


def test_a_corrupt_namespace_value_is_dropped_rather_than_crashing():
    # Hand-edited or legacy rows must not break every subsequent write.
    merged = user_settings.merge_settings({"bad": "not-a-dict"}, {"openhub": {"apps_enabled": True}})
    assert merged == {"openhub": {"apps_enabled": True}}


# --------------------------------------------------------------------------- #
# Reads fall back to declared defaults
# --------------------------------------------------------------------------- #


def test_an_unset_key_reads_as_its_declared_default(monkeypatch):
    _declare(monkeypatch, {"openhub": {"apps_enabled": False}})
    assert user_settings.get_setting(_Profile({}), "openhub", "apps_enabled") is False


def test_a_stored_value_wins_over_the_default(monkeypatch):
    _declare(monkeypatch, {"openhub": {"apps_enabled": False}})
    profile = _Profile({"openhub": {"apps_enabled": True}})
    assert user_settings.get_setting(profile, "openhub", "apps_enabled") is True


def test_a_stored_false_is_not_mistaken_for_unset(monkeypatch):
    # `in` rather than truthiness: an explicit False must not fall back to a
    # default that happens to be True.
    _declare(monkeypatch, {"openhub": {"apps_enabled": True}})
    profile = _Profile({"openhub": {"apps_enabled": False}})
    assert user_settings.get_setting(profile, "openhub", "apps_enabled") is False


def test_reading_an_undeclared_key_is_none_not_an_error(monkeypatch):
    _declare(monkeypatch, {"openhub": {"apps_enabled": False}})
    assert user_settings.get_setting(_Profile({}), "nope", "whatever") is None


def test_a_missing_bag_reads_as_defaults(monkeypatch):
    _declare(monkeypatch, {"openhub": {"apps_enabled": False}})
    assert user_settings.get_setting(_Profile(None), "openhub", "apps_enabled") is False
