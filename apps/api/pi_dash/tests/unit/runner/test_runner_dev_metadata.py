# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

import pytest

from pi_dash.runner.services.session_service import _merge_dev_metadata


@pytest.mark.unit
def test_merge_dev_metadata_updates_working_dir_and_preserves_other_keys():
    current = {"editor": "codex", "working_dir": "/old/path"}

    result = _merge_dev_metadata(current, {"working_dir": "/new/path"})

    assert result == {"editor": "codex", "working_dir": "/new/path"}
    assert current == {"editor": "codex", "working_dir": "/old/path"}


@pytest.mark.unit
def test_merge_dev_metadata_distinguishes_omitted_from_explicit_empty_working_dir():
    current = {"editor": "codex", "working_dir": "/stale/path"}

    assert _merge_dev_metadata(current, {}) == current
    assert _merge_dev_metadata(current, {"working_dir": ""}) == {"editor": "codex"}


@pytest.mark.unit
def test_merge_dev_metadata_recovers_from_non_object_json_and_limits_path_length():
    result = _merge_dev_metadata(["unexpected"], {"working_dir": "x" * 2048})

    assert result == {"working_dir": "x" * 1024}


@pytest.mark.unit
def test_merge_dev_metadata_records_the_sample_policy_and_clears_it_when_omitted():
    # A runner that applies the sample launch policy says so in every Hello;
    # one that omits it (older, or downgraded) must lose the flag.
    current = {"working_dir": "/w"}

    recorded = _merge_dev_metadata(current, {"sample_policy": 1})
    assert recorded == {"working_dir": "/w", "sample_policy": 1}
    assert _merge_dev_metadata(recorded, {}) == {"working_dir": "/w"}
    assert _merge_dev_metadata(recorded, {"sample_policy": "1"}) == {"working_dir": "/w"}
    assert _merge_dev_metadata(recorded, {"sample_policy": True}) == {"working_dir": "/w"}
    assert _merge_dev_metadata(recorded, {"sample_policy": 0}) == {"working_dir": "/w"}
