# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.

"""Form-login Views (sign-in / sign-up / sign-out).

A token-less form POST hits the custom CSRF_FAILURE_VIEW: HTTP 200 with
the csrf_failure template. The redirect branches behind a valid token are
covered too, via a token primed from GET /auth/get-csrf-token/ (public on
both backends): every outcome is a 302 — errors to the admin base with
error_code/error_message query params, success to <base>/general/.
"""


def _assert_csrf_failure(res):
    assert res.status_code == 200
    assert "text/html" in res.headers["content-type"]
    assert "CSRF Verification Failed" in res.text
    assert "templates/csrf_failure.html" in res.text


def test_signin_without_csrf_token(anon_api):
    res = anon_api.post(
        "/api/instances/admins/sign-in/",
        data={"email": "admin@example.com", "password": "ContractPass123!"},
    )
    _assert_csrf_failure(res)


def test_signup_without_csrf_token(anon_api):
    res = anon_api.post(
        "/api/instances/admins/sign-up/",
        data={"email": "fresh@example.com", "password": "SomeStrongPass123!", "first_name": "Fresh"},
    )
    _assert_csrf_failure(res)


def test_signout_without_csrf_token(admin_api):
    res = admin_api.post("/api/instances/admins/sign-out/")
    _assert_csrf_failure(res)


# ---------------------------------------------------------------------------
# Behind-token redirect branches (PIDASHCONV-827).
# ---------------------------------------------------------------------------

import hashlib
import re
import secrets
import threading

import httpx
import pytest

from _harness import admin_client
from _harness.diffs import expect, is_rust
from _harness.redirects import assert_error_redirect, assert_success_redirect, query_of
from _harness.settings import base_url

STRONG_PASSWORD = "Fresh-Strong-Pass-9!x"  # zxcvbn >= 3 on both estimators


def _admin_base():
    return base_url() + "/god-mode/"


def _primed_client(cookies=None):
    """Browser-like client: CSRF cookie jar + X-CSRFToken header set."""
    client = httpx.Client(base_url=base_url(), timeout=15, follow_redirects=False)
    if cookies:
        client.cookies.update(cookies)
    res = client.get("/auth/get-csrf-token/")
    assert res.status_code == 200, f"CSRF priming failed: {res.status_code}"
    client.headers["X-CSRFToken"] = res.json()["csrf_token"]
    return client


def _cookie_from(res, name):
    for raw in res.headers.get_list("set-cookie"):
        if raw.startswith(name + "="):
            return raw.split(";", 1)[0].split("=", 1)[1]
    raise AssertionError(f"no {name} cookie in {res.headers.get_list('set-cookie')!r}")


def _issue_setup_proof(db, instance_id):
    """What `manage.py rotate_setup_proof` stores: only the SHA-256 hex
    digest of a fresh token. Returns the token (the operator's copy)."""
    proof = secrets.token_urlsafe(32)
    with db.connect() as conn:
        with conn.cursor() as cur:
            cur.execute(
                "update instances set setup_proof_hash = %s, setup_proof_issued_at = now() where id = %s;",
                (hashlib.sha256(proof.encode()).hexdigest(), instance_id),
            )
        conn.commit()
    return proof


def _stored_proof(db):
    with db.connect() as conn:
        with conn.cursor() as cur:
            cur.execute("SELECT setup_proof_hash, setup_proof_issued_at FROM instances;")
            return cur.fetchone()


@pytest.fixture
def bare_world(db):
    """Instance with no admin yet and an issued setup proof: sign-up's happy path."""
    instance = db.make_instance()
    return {"db": db, "instance": instance, "proof": _issue_setup_proof(db, instance["id"])}


@pytest.fixture
def empty_db(db):
    """No instance at all (clean_db already wiped everything)."""
    return {"db": db}


def test_signup_success_creates_admin_and_logs_in(bare_world):
    db = bare_world["db"]
    client = _primed_client()
    res = client.post(
        "/api/instances/admins/sign-up/",
        data={
            "setup_proof": bare_world["proof"],
            "email": "Fresh@Example.COM",
            "password": STRONG_PASSWORD,
            "first_name": "Fresh",
            "last_name": "Signup",
            "company_name": "Acme",
            "is_telemetry_enabled": "False",
        },
    )
    location = assert_success_redirect(res, base=_admin_base())
    assert location == _admin_base() + "general/"
    session_key = _cookie_from(res, "admin-session-id")
    _cookie_from(res, "csrftoken")  # login() rotates the CSRF secret
    with db.connect() as conn:
        with conn.cursor() as cur:
            cur.execute(
                "SELECT id, email, first_name, last_name, display_name,"
                " is_password_autoset, token, last_login_time, last_login_ip,"
                " last_login_uagent, last_login FROM users WHERE email = %s;",
                ("fresh@example.com",),
            )
            user = cur.fetchone()
            assert user is not None
            (uid, email, first, last, display, autoset, token, login_time, login_ip, uagent, last_login) = user
            assert (email, first, last, display) == ("fresh@example.com", "Fresh", "Signup", "fresh")
            assert autoset is False
            assert re.fullmatch(r"[0-9a-f]{64}", token)
            assert login_time is not None
            assert login_ip == "127.0.0.1"
            assert uagent.startswith("python-httpx")
            # login() fired user_logged_in -> update_last_login.
            assert last_login is not None
            cur.execute("SELECT company_name, background_color FROM profiles WHERE user_id = %s;", (uid,))
            profile = cur.fetchone()
            assert profile[0] == "Acme"
            assert re.fullmatch(r"#[0-9a-fA-F]{6}", profile[1])
            cur.execute("SELECT COUNT(*) FROM user_notification_preferences WHERE user_id = %s;", (uid,))
            assert cur.fetchone()[0] == 1
            cur.execute(
                "SELECT role, is_verified, created_by_id FROM instance_admins WHERE user_id = %s;",
                (uid,),
            )
            assert cur.fetchone() == (20, False, None)
            cur.execute(
                "SELECT is_setup_done, instance_name, is_telemetry_enabled FROM instances WHERE id = %s;",
                (bare_world["instance"]["id"],),
            )
            assert cur.fetchone() == (True, "Acme", False)
    with admin_client(session_key) as authed:
        body = authed.get("/api/instances/admins/session/").json()
        assert body["is_authenticated"] is True
        assert body["user"]["email"] == "fresh@example.com"


def test_signup_nulls_both_instance_audit_columns(bare_world):
    # The sign-up instance.save() runs while still anonymous
    # (admin.py:234, before user_login at :237), so Django NULLs both
    # audit columns on the pre-existing row (db/models/base.py:31-33).
    db = bare_world["db"]
    prior = db.make_user("priorauthor@example.com")
    with db.connect() as conn:
        with conn.cursor() as cur:
            cur.execute(
                "update instances set created_by_id = %s, updated_by_id = %s where id = %s;",
                (prior["id"], prior["id"], bare_world["instance"]["id"]),
            )
        conn.commit()
    client = _primed_client()
    res = client.post(
        "/api/instances/admins/sign-up/",
        data={
            "setup_proof": bare_world["proof"],
            "email": "auditnull@example.com",
            "password": STRONG_PASSWORD,
            "first_name": "Audit",
            "company_name": "Acme",
        },
    )
    assert_success_redirect(res, base=_admin_base())
    with db.connect() as conn:
        with conn.cursor() as cur:
            cur.execute("select created_by_id, updated_by_id from instances;")
            assert cur.fetchone() == (None, None)


def test_signup_minimal_form_uses_defaults(bare_world):
    db = bare_world["db"]
    client = _primed_client()
    res = client.post(
        "/api/instances/admins/sign-up/",
        data={"setup_proof": bare_world["proof"], "email": "plain@example.com", "password": STRONG_PASSWORD, "first_name": "Plain"},
    )
    assert_success_redirect(res, base=_admin_base())
    with db.connect() as conn:
        with conn.cursor() as cur:
            cur.execute("SELECT is_telemetry_enabled, instance_name FROM instances;")
            # DIFF-78: the new system's telemetry is opt-in (a missing
            # is_telemetry_enabled stores off); the frozen Django stores its
            # old "True" default. Missing company_name is stored verbatim.
            assert cur.fetchone() == (expect("DIFF-78", django=True, rust=False), "")


def test_signup_missing_fields_echoes_payload(bare_world):
    from urllib.parse import parse_qs, urlparse

    client = _primed_client()
    res = client.post("/api/instances/admins/sign-up/", data={"setup_proof": bare_world["proof"], "email": "a@example.com"})
    location = assert_error_redirect(res, base=_admin_base(), error_code=5155)
    # keep_blank_values: the "" last_name/company_name echoes are in the URL.
    params = {k: v[0] for k, v in parse_qs(urlparse(location).query, keep_blank_values=True).items()}
    assert params == {
        "error_code": "5155",
        "error_message": "REQUIRED_ADMIN_EMAIL_PASSWORD_FIRST_NAME",
        "email": "a@example.com",
        "first_name": "False",
        "last_name": "",
        "company_name": "",
        # DIFF-78: the new system echoes its parsed opt-in (off); the frozen
        # Django echoes its old "True" default.
        "is_telemetry_enabled": expect("DIFF-78", django="True", rust="False"),
    }


def test_signup_weak_password(bare_world):
    client = _primed_client()
    res = client.post(
        "/api/instances/admins/sign-up/",
        data={"setup_proof": bare_world["proof"], "email": "weak@example.com", "password": "password", "first_name": "Weak"},
    )
    location = assert_error_redirect(res, base=_admin_base(), error_code=5021)
    assert query_of(location)["email"] == "weak@example.com"


def test_signup_existing_user(bare_world):
    db = bare_world["db"]
    db.make_user("dup@example.com")
    client = _primed_client()
    res = client.post(
        "/api/instances/admins/sign-up/",
        data={"setup_proof": bare_world["proof"], "email": "Dup@Example.COM", "password": STRONG_PASSWORD, "first_name": "Dup"},
    )
    location = assert_error_redirect(res, base=_admin_base(), error_code=5180)
    assert query_of(location)["email"] == "dup@example.com"


def test_signup_invalid_email(bare_world):
    client = _primed_client()
    res = client.post(
        "/api/instances/admins/sign-up/",
        data={"setup_proof": bare_world["proof"], "email": "not-an-email", "password": STRONG_PASSWORD, "first_name": "Bad"},
    )
    assert_error_redirect(res, base=_admin_base(), error_code=5160)


def test_signup_second_admin_rejected(world):
    client = _primed_client()
    res = client.post(
        "/api/instances/admins/sign-up/",
        data={"email": "second@example.com", "password": STRONG_PASSWORD, "first_name": "Second"},
    )
    location = assert_error_redirect(res, base=_admin_base(), error_code=5150)
    assert query_of(location) == {"error_code": "5150", "error_message": "ADMIN_ALREADY_EXIST"}


def test_signup_no_instance(empty_db):
    client = _primed_client()
    res = client.post(
        "/api/instances/admins/sign-up/",
        data={"email": "x@example.com", "password": STRONG_PASSWORD, "first_name": "X"},
    )
    assert_error_redirect(res, base=_admin_base(), error_code=5000)


def _claim_rows(db, email):
    with db.connect() as conn:
        with conn.cursor() as cur:
            cur.execute("SELECT COUNT(*) FROM users WHERE email = %s;", (email,))
            users = cur.fetchone()[0]
            cur.execute("SELECT COUNT(*) FROM instance_admins;")
            admins = cur.fetchone()[0]
            cur.execute("SELECT is_setup_done, instance_name FROM instances;")
            instance = cur.fetchone()
    return users, admins, instance


@pytest.mark.parametrize(
    "posted, stored",
    [("true", True), ("on", True), ("false", False), ("banana", False), ("", False)],
)
def test_signup_telemetry_is_opt_in(bare_world, posted, stored):
    # Only an explicit yes (any case) opts in; anything else is off and the
    # sign-up still succeeds (lowercase values used to 500 after commit).
    db = bare_world["db"]
    client = _primed_client()
    res = client.post(
        "/api/instances/admins/sign-up/",
        data={
            "setup_proof": bare_world["proof"],
            "email": "tele@example.com",
            "password": STRONG_PASSWORD,
            "first_name": "Tele",
            "is_telemetry_enabled": posted,
        },
    )
    if not is_rust():
        # DIFF-78: the frozen Django saves the raw form value into the
        # boolean column; anything but Python's exact "True"/"False"
        # spellings fails model validation and the sign-up 500s.
        assert res.status_code == 500, res.text[:300]
        return
    assert_success_redirect(res, base=_admin_base())
    with db.connect() as conn:
        with conn.cursor() as cur:
            cur.execute("SELECT is_setup_done, is_telemetry_enabled FROM instances;")
            assert cur.fetchone() == (True, stored)


def test_signup_error_echoes_parsed_telemetry(bare_world):
    client = _primed_client()
    res = client.post(
        "/api/instances/admins/sign-up/",
        data={"setup_proof": bare_world["proof"], "email": "a@example.com", "is_telemetry_enabled": "on"},
    )
    location = assert_error_redirect(res, base=_admin_base(), error_code=5155)
    # DIFF-78: the new system echoes the parsed opt-in; the frozen Django
    # echoes the raw value.
    assert query_of(location)["is_telemetry_enabled"] == expect("DIFF-78", django="on", rust="True")


# Claim rows for an email plus the instance row, when nothing was written:
# no user, no admin, the seeded instance name (make_instance seeds
# is_setup_done=True; only the name tells a claim happened).
UNTOUCHED = (0, 0, (True, "Contract Instance"))


def test_signup_missing_user_agent_is_500_and_rolls_back(bare_world):
    # last_login_uagent is NOT NULL, so user.save() raises mid-claim. The
    # whole claim rolls back: no user, no admin, the proof still valid, and
    # a retry with a User-Agent claims the instance.
    db = bare_world["db"]
    client = _primed_client()
    del client.headers["user-agent"]
    payload = {
        "setup_proof": bare_world["proof"],
        "email": "noua@example.com",
        "password": STRONG_PASSWORD,
        "first_name": "NoUa",
    }
    res = client.post("/api/instances/admins/sign-up/", data=payload)
    assert res.status_code == 500
    assert _claim_rows(db, "noua@example.com") == UNTOUCHED
    retry = _primed_client().post("/api/instances/admins/sign-up/", data=payload)
    assert_success_redirect(retry, base=_admin_base())
    assert _claim_rows(db, "noua@example.com")[:2] == (1, 1)


# ---------------------------------------------------------------------------
# One-time setup proof (PDASHOSS01-390).
# ---------------------------------------------------------------------------

INVALID_SETUP_PROOF = 5195


def _claim_payload(email, proof=None):
    data = {"email": email, "password": STRONG_PASSWORD, "first_name": "Claim"}
    if proof is not None:
        data["setup_proof"] = proof
    return data


@pytest.mark.parametrize("proof", [None, "", "not-the-proof"], ids=["missing", "empty", "wrong"])
def test_signup_without_the_setup_proof_is_rejected(bare_world, proof):
    db = bare_world["db"]
    res = _primed_client().post("/api/instances/admins/sign-up/", data=_claim_payload("noproof@example.com", proof))
    location = assert_error_redirect(res, base=_admin_base(), error_code=INVALID_SETUP_PROOF)
    assert query_of(location) == {"error_code": "5195", "error_message": "INVALID_SETUP_PROOF"}
    assert _claim_rows(db, "noproof@example.com") == UNTOUCHED
    # A failed attempt does not burn the proof.
    assert _stored_proof(db)[0] is not None


def test_signup_proof_check_precedes_field_and_user_checks(bare_world):
    # Without the proof nothing about existing users leaks: an existing
    # email or missing fields still answer INVALID_SETUP_PROOF.
    db = bare_world["db"]
    db.make_user("taken@example.com")
    client = _primed_client()
    res = client.post("/api/instances/admins/sign-up/", data=_claim_payload("taken@example.com", "wrong"))
    assert_error_redirect(res, base=_admin_base(), error_code=INVALID_SETUP_PROOF)
    res = client.post("/api/instances/admins/sign-up/", data={"setup_proof": "wrong"})
    assert_error_redirect(res, base=_admin_base(), error_code=INVALID_SETUP_PROOF)


def test_signup_without_an_issued_proof_is_rejected(db):
    db.make_instance()
    res = _primed_client().post("/api/instances/admins/sign-up/", data=_claim_payload("nobody@example.com", "anything"))
    assert_error_redirect(res, base=_admin_base(), error_code=INVALID_SETUP_PROOF)


def test_signup_consumes_the_proof(bare_world):
    db = bare_world["db"]
    res = _primed_client().post(
        "/api/instances/admins/sign-up/", data=_claim_payload("first@example.com", bare_world["proof"])
    )
    assert_success_redirect(res, base=_admin_base())
    assert _stored_proof(db) == (None, None)
    # Claim after setup: the used proof gets ADMIN_ALREADY_EXIST.
    res = _primed_client().post(
        "/api/instances/admins/sign-up/", data=_claim_payload("again@example.com", bare_world["proof"])
    )
    assert_error_redirect(res, base=_admin_base(), error_code=5150)
    assert _claim_rows(db, "again@example.com")[:2] == (0, 1)


def test_signup_rotation_invalidates_the_old_proof(bare_world):
    db = bare_world["db"]
    old = bare_world["proof"]
    new = _issue_setup_proof(db, bare_world["instance"]["id"])
    client = _primed_client()
    res = client.post("/api/instances/admins/sign-up/", data=_claim_payload("rot@example.com", old))
    assert_error_redirect(res, base=_admin_base(), error_code=INVALID_SETUP_PROOF)
    res = client.post("/api/instances/admins/sign-up/", data=_claim_payload("rot@example.com", new))
    assert_success_redirect(res, base=_admin_base())


def test_concurrent_claims_create_exactly_one_admin(bare_world):
    # The claim locks the instance row: concurrent claims serialize, the
    # first wins, the rest see its admin and answer ADMIN_ALREADY_EXIST.
    db = bare_world["db"]
    contenders = 6
    clients = [_primed_client() for _ in range(contenders)]
    barrier = threading.Barrier(contenders)
    results = [None] * contenders

    def claim(n):
        barrier.wait()
        results[n] = clients[n].post(
            "/api/instances/admins/sign-up/",
            data=_claim_payload(f"racer{n}@example.com", bare_world["proof"]),
        )

    threads = [threading.Thread(target=claim, args=(n,)) for n in range(contenders)]
    for t in threads:
        t.start()
    for t in threads:
        t.join(timeout=60)
    codes = sorted(query_of(r.headers["location"]).get("error_code", "ok") for r in results)
    assert all(r.status_code == 302 for r in results), [r.status_code for r in results]
    assert codes == ["5150"] * (contenders - 1) + ["ok"], codes
    with db.connect() as conn:
        with conn.cursor() as cur:
            cur.execute("SELECT COUNT(*) FROM instance_admins;")
            assert cur.fetchone()[0] == 1
            cur.execute("SELECT COUNT(*) FROM users WHERE email LIKE 'racer%%@example.com';")
            assert cur.fetchone()[0] == 1


def test_instance_api_never_exposes_the_proof_digest(bare_world, anon_api):
    body = anon_api.get("/api/instances/").json()
    assert "setup_proof_hash" not in body["instance"]
    assert "setup_proof_issued_at" not in body["instance"]


def test_signin_success(world):
    db = world["db"]
    client = _primed_client()
    res = client.post(
        "/api/instances/admins/sign-in/",
        data={"email": "ADMIN@example.com", "password": world["admin"]["password"]},
    )
    location = assert_success_redirect(res, base=_admin_base())
    assert location == _admin_base() + "general/"
    session_key = _cookie_from(res, "admin-session-id")
    with db.connect() as conn:
        with conn.cursor() as cur:
            cur.execute(
                "SELECT last_login_time, last_login_ip, last_login FROM users WHERE email = %s;",
                ("admin@example.com",),
            )
            login_time, login_ip, last_login = cur.fetchone()
            assert login_time is not None
            assert login_ip == "127.0.0.1"
            # login() fired user_logged_in -> update_last_login.
            assert last_login is not None
    with admin_client(session_key) as authed:
        body = authed.get("/api/instances/admins/session/").json()
        assert body["is_authenticated"] is True
        assert body["user"]["email"] == "admin@example.com"


def test_signin_wrong_password(world):
    client = _primed_client()
    res = client.post(
        "/api/instances/admins/sign-in/",
        data={"email": "admin@example.com", "password": "WrongPass123!"},
    )
    location = assert_error_redirect(res, base=_admin_base(), error_code=5175)
    assert query_of(location)["email"] == "admin@example.com"


def test_signin_unknown_user(world):
    client = _primed_client()
    res = client.post(
        "/api/instances/admins/sign-in/",
        data={"email": "ghost@example.com", "password": "Whatever123!"},
    )
    assert_error_redirect(res, base=_admin_base(), error_code=5185)


def test_signin_inactive_user(world):
    world["db"].make_user("sleeper@example.com", is_active=False)
    client = _primed_client()
    res = client.post(
        "/api/instances/admins/sign-in/",
        data={"email": "sleeper@example.com", "password": "ContractPass123!"},
    )
    location = assert_error_redirect(res, base=_admin_base(), error_code=5190)
    # ADMIN_USER_DEACTIVATED carries no payload.
    assert query_of(location) == {"error_code": "5190", "error_message": "ADMIN_USER_DEACTIVATED"}


def test_signin_valid_non_admin_fails_auth(world):
    # A valid user without an InstanceAdmin row fails with
    # ADMIN_AUTHENTICATION_FAILED, not 403.
    client = _primed_client()
    res = client.post(
        "/api/instances/admins/sign-in/",
        data={"email": "member@example.com", "password": "ContractPass123!"},
    )
    assert_error_redirect(res, base=_admin_base(), error_code=5175)


def test_signin_missing_fields(world):
    client = _primed_client()
    res = client.post("/api/instances/admins/sign-in/", data={"email": "admin@example.com"})
    location = assert_error_redirect(res, base=_admin_base(), error_code=5170)
    assert query_of(location)["email"] == "admin@example.com"


def test_signin_invalid_email(world):
    client = _primed_client()
    res = client.post(
        "/api/instances/admins/sign-in/", data={"email": "not-an-email", "password": "x"}
    )
    assert_error_redirect(res, base=_admin_base(), error_code=5160)


def test_signin_no_instance(empty_db):
    client = _primed_client()
    res = client.post(
        "/api/instances/admins/sign-in/",
        data={"email": "x@example.com", "password": "x"},
    )
    assert_error_redirect(res, base=_admin_base(), error_code=5000)


def test_signin_accepts_form_field_token(world):
    # The csrfmiddlewaretoken POST field (not the header) also passes the
    # gate: this client primes the cookie but sends no X-CSRFToken header.
    raw = httpx.Client(base_url=base_url(), timeout=15, follow_redirects=False)
    token = raw.get("/auth/get-csrf-token/").json()["csrf_token"]
    res = raw.post(
        "/api/instances/admins/sign-in/",
        data={
            "email": "admin@example.com",
            "password": "WrongPass123!",
            "csrfmiddlewaretoken": token,
        },
    )
    # 5175 proves the gate passed and the view ran.
    assert_error_redirect(res, base=_admin_base(), error_code=5175)


def test_signout_with_token_logs_out(world):
    db = world["db"]
    client = _primed_client(cookies={"admin-session-id": world["admin_key"]})
    res = client.post("/api/instances/admins/sign-out/", data={})
    assert res.status_code == 302
    assert res.headers["location"] == _admin_base().rstrip("/")
    assert res.headers["content-type"] == "text/html; charset=utf-8"
    with db.connect() as conn:
        with conn.cursor() as cur:
            cur.execute(
                "SELECT last_logout_time FROM users WHERE email = %s;", ("admin@example.com",)
            )
            assert cur.fetchone()[0] is not None
    # The flushed session no longer authenticates.
    with admin_client(world["admin_key"]) as stale:
        assert stale.get("/api/instances/admins/session/").json() == {"is_authenticated": False}


def test_signout_anonymous_with_token_still_redirects(anon_api):
    client = _primed_client()
    res = client.post("/api/instances/admins/sign-out/", data={})
    assert res.status_code == 302
    assert res.headers["location"] == _admin_base().rstrip("/")
    assert res.headers["content-type"] == "text/html; charset=utf-8"


# ---------------------------------------------------------------------------
# Origin verification (NEWPIDASH-40)
#
# ``CsrfViewMiddleware.process_view`` verifies ``Origin`` before the token
# (``_origin_verified``): an Origin that is neither the request's own
# ``scheme://host`` nor in ``CSRF_TRUSTED_ORIGINS`` is rejected even when
# the cookie and the request token match. These plain Views answer the
# ``csrf_failure`` page (200), byte-identical to the token-less reference —
# mirroring auth_session/test_csrf.py's plain-view cases (NEWPIDASH-12).
# ---------------------------------------------------------------------------

EVIL_ORIGIN = "https://evil.example"

ADMIN_FORM_POSTS = [
    (
        "/api/instances/admins/sign-in/",
        {"email": "admin@example.com", "password": "ContractPass123!"},
    ),
    (
        "/api/instances/admins/sign-up/",
        {
            "email": "fresh@example.com",
            "password": STRONG_PASSWORD,
            "first_name": "Fresh",
        },
    ),
    ("/api/instances/admins/sign-out/", {}),
]


def _admin_session_set(res) -> bool:
    return any(
        c.startswith("admin-session-id=") for c in res.headers.get_list("set-cookie")
    )


@pytest.mark.parametrize(("path", "form"), ADMIN_FORM_POSTS)
def test_admin_form_cross_origin_with_valid_token_hits_failure_page(world, path, form):
    # Reference page: the same View's CSRF failure for a token-less POST.
    bare = _primed_client()
    bare.headers.pop("X-CSRFToken")
    reference = bare.post(path, data=form)
    assert reference.status_code == 200, reference.text[:200]
    assert "templates/csrf_failure.html" in reference.text

    res = _primed_client().post(path, data=form, headers={"Origin": EVIL_ORIGIN})
    assert res.status_code == 200, (res.status_code, res.headers.get("location"))
    assert res.headers["content-type"] == "text/html; charset=utf-8"
    assert res.content == reference.content
    assert not _admin_session_set(res), res.headers.get_list("set-cookie")


def test_signin_cross_origin_does_not_sign_in(world):
    client = _primed_client()
    res = client.post(
        "/api/instances/admins/sign-in/",
        data={"email": "admin@example.com", "password": "ContractPass123!"},
        headers={"Origin": EVIL_ORIGIN},
    )
    assert res.status_code == 200
    assert "location" not in res.headers
    assert client.get("/api/instances/admins/session/").json() == {"is_authenticated": False}


def test_signout_cross_origin_keeps_the_session(world):
    client = _primed_client(cookies={"admin-session-id": world["admin_key"]})
    res = client.post("/api/instances/admins/sign-out/", headers={"Origin": EVIL_ORIGIN})
    assert res.status_code == 200, (res.status_code, res.headers.get("location"))
    assert "templates/csrf_failure.html" in res.text
    # The view never ran, so the session still authenticates.
    assert (
        client.get("/api/instances/admins/session/").json()["is_authenticated"] is True
    )


def test_signin_same_origin_succeeds(world):
    res = _primed_client().post(
        "/api/instances/admins/sign-in/",
        data={"email": "admin@example.com", "password": "ContractPass123!"},
        headers={"Origin": base_url()},
    )
    assert res.status_code == 302, res.text[:200]
    assert res.headers["location"] == _admin_base() + "general/"
    assert _admin_session_set(res)
