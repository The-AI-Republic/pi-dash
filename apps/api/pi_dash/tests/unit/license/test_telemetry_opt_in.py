# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.

"""Telemetry is opt-in: a fresh instance starts off, and only an explicit
opt-in on the admin sign-up form turns it on."""

import importlib
from io import StringIO
from unittest import mock

import pytest
from django.apps import apps as django_apps
from django.core.management import call_command
from django.test import Client
from django.utils import timezone

from pi_dash.license.models import Instance, InstanceAdmin

pytestmark = pytest.mark.django_db

SIGN_UP_URL = "/api/instances/admins/sign-up/"
STRONG_PASSWORD = "Correct Horse Battery Staple 99!x"


@pytest.fixture(autouse=True)
def _local_cache():
    # The sign-up view clears the cached instance payload; keep that
    # in-process so the test needs no Redis.
    from django.core.cache.backends.locmem import LocMemCache

    with mock.patch("pi_dash.utils.cache.cache", LocMemCache("telemetry-test", {})):
        yield


def _make_instance(**overrides):
    fields = {
        "instance_name": "Fresh",
        "instance_id": "telemetry-test",
        "current_version": "v1.0.0",
        "last_checked_at": timezone.now(),
    }
    fields.update(overrides)
    return Instance.objects.create(**fields)


def _sign_up(**extra):
    data = {"email": "owner@example.com", "password": STRONG_PASSWORD, "first_name": "Owner"}
    data.update(extra)
    return Client(HTTP_USER_AGENT="pytest").post(SIGN_UP_URL, data=data)


def test_model_default_is_off():
    assert _make_instance().is_telemetry_enabled is False


def test_register_instance_starts_off():
    with (
        mock.patch(
            "pi_dash.license.management.commands.register_instance.Command.check_for_current_version",
            return_value="v1.0.0",
        ),
        mock.patch(
            "pi_dash.license.management.commands.register_instance.Command.check_for_latest_version",
            return_value="v1.0.0",
        ),
        mock.patch("pi_dash.license.management.commands.register_instance.instance_traces"),
    ):
        call_command("register_instance", "machine-signature", stdout=StringIO())
    instance = Instance.objects.get()
    assert instance.is_setup_done is False
    assert instance.is_telemetry_enabled is False


@pytest.mark.parametrize(
    "value, expected",
    [
        (None, False),
        ("", False),
        ("False", False),
        ("false", False),
        ("0", False),
        ("off", False),
        ("garbage", False),
        ("True", True),
        ("true", True),
        (" TRUE ", True),
        ("1", True),
        ("on", True),
    ],
)
def test_parse_telemetry_opt_in(value, expected):
    from pi_dash.license.api.views.admin import parse_telemetry_opt_in

    assert parse_telemetry_opt_in(value) is expected


@pytest.mark.parametrize(
    "posted, expected",
    [
        ({}, False),
        ({"is_telemetry_enabled": "False"}, False),
        ({"is_telemetry_enabled": "false"}, False),
        ({"is_telemetry_enabled": "True"}, True),
    ],
)
def test_sign_up_stores_only_explicit_opt_in(posted, expected):
    _make_instance()
    response = _sign_up(**posted)
    assert response.status_code == 302
    assert InstanceAdmin.objects.count() == 1
    instance = Instance.objects.get()
    assert instance.is_setup_done is True
    assert instance.is_telemetry_enabled is expected


def test_sign_up_error_echoes_off_when_omitted():
    from urllib.parse import parse_qs, urlparse

    _make_instance()
    response = Client(HTTP_USER_AGENT="pytest").post(SIGN_UP_URL, data={"email": "a@example.com"})
    assert response.status_code == 302
    query = parse_qs(urlparse(response["Location"]).query, keep_blank_values=True)
    assert query["error_code"] == ["5155"]
    assert query["is_telemetry_enabled"] == ["False"]


def test_backfill_turns_off_unclaimed_instances_only():
    migration = importlib.import_module("pi_dash.license.migrations.0007_instance_telemetry_opt_in")
    unclaimed = _make_instance(instance_id="unclaimed", is_telemetry_enabled=True)
    claimed = _make_instance(instance_id="claimed", is_telemetry_enabled=True, is_setup_done=True)

    migration.turn_off_unclaimed_telemetry(django_apps, None)

    unclaimed.refresh_from_db()
    claimed.refresh_from_db()
    assert unclaimed.is_telemetry_enabled is False
    assert claimed.is_telemetry_enabled is True
