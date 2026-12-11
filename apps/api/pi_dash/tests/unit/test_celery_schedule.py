# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

import pytest

from pi_dash.celery import app


pytestmark = pytest.mark.unit


def test_every_scheduled_task_is_registered_by_worker_loader():
    app.loader.import_default_modules()
    # Finalize before snapshotting: the settings-backed entries (cloud_agent,
    # managed_runner, ...) are added by an on_after_finalize hook, so reading
    # beat_schedule earlier silently skips exactly the entries most at risk.
    app.finalize()
    scheduled = {entry["task"] for entry in app.conf.beat_schedule.values()}
    assert not scheduled - set(app.tasks)


def test_generic_git_sync_reuses_legacy_github_beat_schedule_name():
    schedule = app.conf.beat_schedule

    assert "github-issue-sync-every-4h" in schedule
    assert "git-issue-sync-every-4h" not in schedule
    assert (
        schedule["github-issue-sync-every-4h"]["task"]
        == "pi_dash.bgtasks.git_sync_task.sync_all_bindings"
    )
