# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.

"""First-admin claim: one-time setup proof, atomic claim, proof rotation.

The claim (``POST /api/instances/admins/sign-up/``) must carry the setup
proof that ``manage.py rotate_setup_proof`` printed on the operator's
terminal. The proof is single use, a rotation invalidates the previous one,
and two racing claims can never both create an admin.
"""

import io
import sys
import threading
import time
import uuid
from unittest.mock import patch
from urllib.parse import parse_qs, urlparse

import pytest
from django.core.management import CommandError, call_command
from django.core.signals import got_request_exception
from django.db import connection
from django.test import Client
from django.utils import timezone
from django.views.debug import ExceptionReporter

from pi_dash.db.models import Profile, User
from pi_dash.license.models import Instance, InstanceAdmin

SIGN_UP_URL = "/api/instances/admins/sign-up/"
STRONG_PASSWORD = "c0rrect-Horse-battery-staple-91"

INVALID_SETUP_PROOF = "5195"
ADMIN_ALREADY_EXIST = "5150"


class _Terminal(io.StringIO):
    """A stdout that reports itself as an interactive terminal."""

    def isatty(self):
        return True


def _issue_proof():
    out = _Terminal()
    call_command("rotate_setup_proof", stdout=out)
    lines = [line.strip() for line in out.getvalue().splitlines() if line.strip()]
    # The proof is the only line made of URL-safe token characters, long.
    proofs = [line for line in lines if len(line) >= 40 and " " not in line]
    assert len(proofs) == 1, out.getvalue()
    return proofs[0]


def _claim(client, proof, email="owner@example.com", **extra):
    data = {
        "email": email,
        "password": STRONG_PASSWORD,
        "first_name": "Owner",
        "company_name": "Acme",
    }
    if proof is not None:
        data["setup_proof"] = proof
    data.update(extra)
    return client.post(SIGN_UP_URL, data, HTTP_USER_AGENT="pytest")


def _error_code(response):
    assert response.status_code == 302, response.status_code
    query = parse_qs(urlparse(response["Location"]).query)
    return query.get("error_code", [None])[0]


def _make_instance():
    return Instance.objects.create(
        instance_name="Unclaimed",
        instance_id=str(uuid.uuid4()),
        current_version="1.0.0",
        domain="http://localhost",
        last_checked_at=timezone.now(),
        is_setup_done=False,
    )


@pytest.fixture
def unclaimed_instance(db):
    return _make_instance()


@pytest.fixture
def client():
    return Client()


@pytest.mark.contract
class TestSetupProofRequired:
    def test_missing_proof_is_rejected(self, client, unclaimed_instance):
        _issue_proof()
        assert _error_code(_claim(client, None)) == INVALID_SETUP_PROOF
        assert not User.objects.filter(email="owner@example.com").exists()
        assert not InstanceAdmin.objects.exists()

    def test_wrong_proof_is_rejected(self, client, unclaimed_instance):
        _issue_proof()
        assert _error_code(_claim(client, "not-the-proof")) == INVALID_SETUP_PROOF
        assert not InstanceAdmin.objects.exists()

    def test_claim_without_an_issued_proof_is_rejected(self, client, unclaimed_instance):
        assert _error_code(_claim(client, "anything-at-all")) == INVALID_SETUP_PROOF
        assert not InstanceAdmin.objects.exists()

    def test_proof_check_runs_before_user_lookup(self, client, unclaimed_instance):
        """Without the proof, the response must not reveal registered emails."""
        _issue_proof()
        User.objects.create(email="taken@example.com", username=uuid.uuid4().hex)
        assert _error_code(_claim(client, "wrong", email="taken@example.com")) == INVALID_SETUP_PROOF

    def test_valid_proof_claims_and_consumes(self, client, unclaimed_instance):
        proof = _issue_proof()
        response = _claim(client, proof)
        assert response.status_code == 302
        assert response["Location"].endswith("general/")
        assert proof not in response["Location"]

        unclaimed_instance.refresh_from_db()
        assert unclaimed_instance.is_setup_done is True
        assert unclaimed_instance.setup_proof_hash is None
        user = User.objects.get(email="owner@example.com")
        assert InstanceAdmin.objects.filter(user=user, instance=unclaimed_instance).count() == 1
        assert Profile.objects.filter(user=user).count() == 1

    def test_proof_is_stored_only_as_a_hash(self, unclaimed_instance):
        proof = _issue_proof()
        unclaimed_instance.refresh_from_db()
        assert unclaimed_instance.setup_proof_hash
        assert proof not in unclaimed_instance.setup_proof_hash
        assert unclaimed_instance.setup_proof_issued_at is not None

    def test_instance_api_never_exposes_the_digest(self, client, unclaimed_instance):
        from pi_dash.license.api.serializers import InstanceSerializer

        _issue_proof()
        unclaimed_instance.refresh_from_db()
        data = InstanceSerializer(unclaimed_instance).data
        assert "setup_proof_hash" not in data
        assert "setup_proof_issued_at" not in data
        assert unclaimed_instance.setup_proof_hash not in str(data)

    def test_failed_validation_keeps_the_proof_usable(self, client, unclaimed_instance):
        proof = _issue_proof()
        assert _error_code(_claim(client, proof, password="weak")) == "5021"
        assert _error_code(_claim(client, proof)) is None
        assert InstanceAdmin.objects.count() == 1

    def test_reused_proof_is_rejected(self, client, unclaimed_instance):
        proof = _issue_proof()
        assert _error_code(_claim(client, proof)) is None
        # Even if the admin row were gone, the consumed proof stays dead.
        InstanceAdmin.objects.all().delete()
        Instance.objects.filter(pk=unclaimed_instance.pk).update(is_setup_done=False)
        assert _error_code(_claim(Client(), proof, email="second@example.com")) == INVALID_SETUP_PROOF
        assert not User.objects.filter(email="second@example.com").exists()

    def test_claim_after_setup_is_rejected(self, client, unclaimed_instance):
        proof = _issue_proof()
        assert _error_code(_claim(client, proof)) is None
        assert _error_code(_claim(Client(), proof, email="late@example.com")) == ADMIN_ALREADY_EXIST
        assert not User.objects.filter(email="late@example.com").exists()


@pytest.mark.contract
class TestAtomicClaim:
    def test_mid_claim_failure_leaves_nothing_behind(self, unclaimed_instance):
        proof = _issue_proof()
        client = Client(raise_request_exception=False)
        with patch(
            "pi_dash.license.api.views.admin.InstanceAdmin.objects.create",
            side_effect=RuntimeError("boom"),
        ):
            response = _claim(client, proof)
        assert response.status_code == 500

        unclaimed_instance.refresh_from_db()
        assert unclaimed_instance.is_setup_done is False
        assert unclaimed_instance.setup_proof_hash is not None
        assert not User.objects.filter(email="owner@example.com").exists()
        assert not Profile.objects.exists()

        # The same proof still works once the failure is gone.
        assert _error_code(_claim(Client(), proof)) is None
        assert InstanceAdmin.objects.count() == 1

    def test_crash_report_never_contains_the_proof_or_password(self, unclaimed_instance, settings):
        """A claim that 500s leaves the proof live, so the error report
        (the mail to ADMINS, Sentry, logs) must not carry it in clear."""
        settings.DEBUG = False
        proof = _issue_proof()
        reports = []

        def capture(sender, request, **kwargs):
            exc_info = sys.exc_info()
            for is_email in (True, False):
                reporter = ExceptionReporter(request, *exc_info, is_email=is_email)
                reports.append(reporter.get_traceback_text())
                reports.append(reporter.get_traceback_html())

        got_request_exception.connect(capture)
        try:
            with patch(
                "pi_dash.license.api.views.admin.Profile.objects.create",
                side_effect=RuntimeError("boom"),
            ):
                response = _claim(Client(raise_request_exception=False), proof)
        finally:
            got_request_exception.disconnect(capture)

        assert response.status_code == 500
        assert reports
        for report in reports:
            assert "boom" in report
            assert proof not in report
            assert STRONG_PASSWORD not in report

    @pytest.mark.django_db(transaction=True)
    def test_concurrent_claims_create_exactly_one_admin(self):
        _make_instance()
        proof = _issue_proof()
        barrier = threading.Barrier(2)
        results = {}

        def slow_strength_check(password):
            # Widen the window between "no admin yet" and the writes.
            time.sleep(0.5)
            return {"score": 4}

        def claim(email):
            try:
                barrier.wait()
                results[email] = _error_code(_claim(Client(), proof, email=email))
            finally:
                connection.close()

        with patch("pi_dash.license.api.views.admin.zxcvbn", side_effect=slow_strength_check):
            threads = [threading.Thread(target=claim, args=(e,)) for e in ("a@example.com", "b@example.com")]
            for t in threads:
                t.start()
            for t in threads:
                t.join(timeout=30)

        assert sorted(results.values(), key=str) == sorted([None, ADMIN_ALREADY_EXIST], key=str), results
        assert InstanceAdmin.objects.count() == 1
        assert User.objects.filter(email__in=["a@example.com", "b@example.com"]).count() == 1


@pytest.mark.contract
class TestRotateSetupProof:
    def test_rotation_invalidates_the_old_proof(self, client, unclaimed_instance):
        old = _issue_proof()
        new = _issue_proof()
        assert old != new
        assert _error_code(_claim(client, old)) == INVALID_SETUP_PROOF
        assert _error_code(_claim(client, new)) is None

    def test_refuses_a_non_interactive_stdout(self, unclaimed_instance):
        out = io.StringIO()
        with pytest.raises(CommandError):
            call_command("rotate_setup_proof", stdout=out)
        assert out.getvalue() == ""
        unclaimed_instance.refresh_from_db()
        assert unclaimed_instance.setup_proof_hash is None

    def test_refuses_once_setup_is_done(self, client, unclaimed_instance):
        proof = _issue_proof()
        assert _error_code(_claim(client, proof)) is None
        with pytest.raises(CommandError):
            call_command("rotate_setup_proof", stdout=_Terminal())
        unclaimed_instance.refresh_from_db()
        assert unclaimed_instance.setup_proof_hash is None

    def test_refuses_without_an_instance(self, db):
        with pytest.raises(CommandError):
            call_command("rotate_setup_proof", stdout=_Terminal())


SETUP_ORIGIN = "http://localhost:8090"
PUBLIC_ORIGIN = "http://public.example"


@pytest.mark.contract
class TestSetupRedirects:
    """The claim redirects to SETUP_BASE_URL, so the operator stays on the
    setup listener: a rejected claim returns to the setup form, and a
    successful one lands where its session cookie was set."""

    @pytest.fixture(autouse=True)
    def _origins(self, settings):
        settings.WEB_URL = PUBLIC_ORIGIN
        settings.ADMIN_BASE_URL = None
        settings.SETUP_BASE_URL = SETUP_ORIGIN

    def test_rejected_claim_returns_to_the_setup_listener(self, client, unclaimed_instance):
        _issue_proof()
        location = _claim(client, "not-the-proof")["Location"]
        assert location.startswith(SETUP_ORIGIN + "/god-mode/?"), location

    def test_failed_validation_returns_to_the_setup_listener(self, client, unclaimed_instance):
        proof = _issue_proof()
        location = _claim(client, proof, password="weak")["Location"]
        assert location.startswith(SETUP_ORIGIN + "/god-mode/?"), location
        assert "error_code=" in location

    def test_successful_claim_stays_on_the_setup_listener(self, client, unclaimed_instance):
        proof = _issue_proof()
        assert _claim(client, proof)["Location"] == SETUP_ORIGIN + "/god-mode/general/"

    def test_claim_after_setup_returns_to_the_setup_listener(self, client, unclaimed_instance):
        _claim(client, _issue_proof())
        location = _claim(Client(), "anything", email="late@example.com")["Location"]
        assert location.startswith(SETUP_ORIGIN + "/god-mode/?"), location
        assert _error_code(_claim(Client(), "x", email="y@example.com")) == ADMIN_ALREADY_EXIST

    def test_trailing_slash_is_tolerated(self, client, unclaimed_instance, settings):
        settings.SETUP_BASE_URL = SETUP_ORIGIN + "/"
        location = _claim(client, "nope")["Location"]
        assert location.startswith(SETUP_ORIGIN + "/god-mode/?"), location

    def test_unset_falls_back_to_the_admin_url(self, client, unclaimed_instance, settings):
        settings.SETUP_BASE_URL = None
        location = _claim(client, "nope")["Location"]
        assert location.startswith(PUBLIC_ORIGIN + "/god-mode/?"), location

    def test_sign_in_still_uses_the_admin_url(self, client, unclaimed_instance):
        response = client.post(
            "/api/instances/admins/sign-in/",
            {"email": "nobody@example.com", "password": "x"},
        )
        assert response["Location"].startswith(PUBLIC_ORIGIN + "/god-mode/?"), response["Location"]
