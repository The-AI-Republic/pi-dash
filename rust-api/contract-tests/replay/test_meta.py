# Copyright (c) 2023-present AI Republic, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.

"""Replay static guards (PIDASHCONV-823).

Needs no live backends: pins the replay's copies of Rust-owned strings
(queue DDL, shadow volatile allowlist) against the Rust source, and
validates the corpus manifests (placeholders, captures, auth, reasons
shape). Runs in every environment, including bare ``pytest``.
"""

import re
import string
from pathlib import Path

from . import effects
from .compare import _pin_equal
from . import snapshot as snapshot_mod
from .corpus import ALL_SESSIONS
from .corpus import reasons
from .corpus import world as world_seed

REPO_ROOT = Path(__file__).resolve().parent.parent.parent
# The queue and schedule DDL moved into the native migrator with
# NEWPIDASH-380 (rust-api/crates/migration/src/ensure.rs).
QUEUE_RS = REPO_ROOT / "crates" / "migration" / "src" / "ensure.rs"
SCHEDULE_RS = QUEUE_RS
SHADOW_RS = REPO_ROOT / "crates" / "api" / "src" / "edge_shadow.rs"

FAKE_WORLD = {
    "users": {key: {"id": "u"} for key in (*world_seed.USER_KEYS,)},
    "workspaces": {"ws": {"slug": "w", "id": "w"}, "other": {"slug": "o", "id": "o"}},
    "projects": {"main": {"id": "p"}, "other": {"id": "q"}},
    "states": {"backlog": {"id": "s"}, "completed": {"id": "s"}, "cancelled": {"id": "s"}},
    "api_token": "tok",
}
WORLD_KEYS = set(world_seed.template_context(FAKE_WORLD))

HTTP_METHODS = {"GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"}


def _rust_string_literal(source: str, fn_name: str) -> str:
    """Extract a ``&'static str`` return literal, applying ``\\`` continuations."""
    match = re.search(
        r"fn " + re.escape(fn_name) + r"\(\) -> &'static str \{\s*\"(?P<body>(?:[^\"\\]|\\.)*)\"",
        source,
        re.DOTALL,
    )
    assert match, f"{fn_name} literal not found"
    body = match.group("body")
    # Rust `\` + newline + leading whitespace collapses to nothing.
    return re.sub(r"\\\n\s*", "", body)


def test_queue_ddl_matches_rust_source():
    queue_src = QUEUE_RS.read_text()
    assert _rust_string_literal(queue_src, "ensure_schema_sql") == snapshot_mod.QUEUE_TABLE_DDL
    assert (
        _rust_string_literal(queue_src, "ensure_claim_index_sql")
        == snapshot_mod.QUEUE_INDEX_DDL
    )
    schedule_src = SCHEDULE_RS.read_text()
    assert (
        _rust_string_literal(schedule_src, "ensure_schedule_schema_sql")
        == snapshot_mod.SCHEDULE_TABLE_DDL
    )


def _rust_str_list(source: str, const_name: str) -> set[str]:
    match = re.search(
        r"pub const " + re.escape(const_name) + r": &\[[^\]]*\] = &\[(?P<body>[^\]]*)\]",
        source,
        re.DOTALL,
    )
    assert match, f"{const_name} not found"
    return set(re.findall(r'"([^"]*)"', match.group("body")))


def test_volatile_mirrors_match_shadow():
    shadow_src = SHADOW_RS.read_text()
    assert _rust_str_list(shadow_src, "VOLATILE_JSON_KEYS") == set(effects.VOLATILE_JSON_KEYS)
    assert _rust_str_list(shadow_src, "VOLATILE_QUERY_PARAMS") == set(
        effects.VOLATILE_QUERY_PARAMS
    )


def _placeholders(node) -> set[str]:
    found = set()

    def walk(value):
        if isinstance(value, str):
            for _, field_name, _, _ in string.Formatter().parse(value):
                if field_name:
                    found.add(field_name.split(".")[0].split("[")[0])
        elif isinstance(value, dict):
            for key, item in value.items():
                walk(key)
                walk(item)
        elif isinstance(value, (list, tuple)):
            for item in value:
                walk(item)

    walk(node)
    return found


def _check_known_status(label: str, req) -> None:
    """A status pin's shape, plus the pins that keep its response checked.

    The bodies of a status split differ in kind, so the pin is only
    coherent with skip_body (+ presence pins).
    """
    if req.known_status is None:
        return
    entry = req.known_status
    assert (
        isinstance(entry, (list, tuple))
        and len(entry) == 3
        and re.fullmatch(r"(PIDASHCONV|NEWPIDASH|PDASHOSS01|OPENDASH)-\d+", entry[0])
        and isinstance(entry[1], int)
        and isinstance(entry[2], int)
        and entry[1] != entry[2]
        and req.expect_status in (None, entry[1])
    ), f"{label}: bad known status {entry!r}"
    assert req.skip_body, f"{label}: known_status needs skip_body"
    # skip_body skips both the body and the content-type compare; these
    # pins are all that still check the response under a status split.
    assert req.body_contains, f"{label}: known_status needs body_contains"
    assert any(
        str(h[0]).lower() == "content-type" for h in req.known_headers or []
    ), f"{label}: known_status needs a known_headers content-type pin"


def test_corpus_manifests_valid():
    names = [s.name for s in ALL_SESSIONS]
    assert len(names) == len(set(names)), "duplicate session names"
    assert names, "corpus is empty"
    for sess in ALL_SESSIONS:
        assert sess.domain, f"{sess.name}: no domain"
        assert sess.source, f"{sess.name}: no source provenance"
        assert sess.requests, f"{sess.name}: no requests"
        for user in sess.auth_users:
            base = user.split(":", 1)[1] if user.startswith("admin:") else user
            assert base in (*world_seed.USER_KEYS, "api_key"), (
                f"{sess.name}: unknown auth user {user!r}"
            )
        if sess.seed is not None:
            assert callable(sess.seed), f"{sess.name}: seed is not callable"
        if sess.setup is not None:
            assert callable(sess.setup), f"{sess.name}: setup is not callable"
            assert sess.setup_keys, (
                f"{sess.name}: setup without setup_keys declares nothing"
            )
        for task, issue in (sess.known_absent_jobs or {}).items():
            assert "." in task, f"{sess.name}: bad pinned task {task!r}"
            assert re.fullmatch(r"(PIDASHCONV|NEWPIDASH|PDASHOSS01|OPENDASH)-\d+", issue), (
                f"{sess.name}: pinned {task} must name its fix issue"
            )
        for entry in sess.db_cell_refs or []:
            assert (
                isinstance(entry, (list, tuple))
                and len(entry) == 4
                and re.fullmatch(r"[a-z_]+", entry[0])
                and re.fullmatch(r"[a-z_]+", entry[1])
                and re.fullmatch(r"[a-z_]+", entry[2])
                and isinstance(entry[3], str)
            ), f"{sess.name}: bad db cell ref {entry!r}"
        for field_name in ("known_extra_rows", "known_rust_extra_rows"):
            for entry in getattr(sess, field_name) or []:
                assert (
                    isinstance(entry, (list, tuple))
                    and len(entry) == 3
                    and re.fullmatch(r"[a-z_]+", entry[0])
                    and re.fullmatch(r"(PIDASHCONV|NEWPIDASH|PDASHOSS01|OPENDASH)-\d+", entry[1])
                    and isinstance(entry[2], dict)
                    and entry[2]
                ), f"{sess.name}: bad {field_name} {entry!r}"
        for entry in list(sess.known_cell_diffs or []) + [
            pin for req in sess.requests for pin in (req.known_cell_diffs or [])
        ]:
            assert (
                isinstance(entry, (list, tuple))
                and len(entry) == 6
                and re.fullmatch(r"[a-z_]+", entry[0])
                and re.fullmatch(r"(PIDASHCONV|NEWPIDASH|PDASHOSS01|OPENDASH)-\d+", entry[1])
                and isinstance(entry[2], dict)
                and entry[2]
                and re.fullmatch(r"[a-z_]+", entry[3])
                and entry[3] not in entry[2]
                and not _pin_equal(entry[4], entry[5])
            ), f"{sess.name}: bad known cell diff {entry!r}"
        for task, refs in (sess.payload_row_refs or {}).items():
            assert isinstance(refs, (list, tuple)), f"{sess.name}: bad row refs for {task}"
            for ref in refs:
                assert (
                    isinstance(ref, (list, tuple))
                    and len(ref) == 2
                    and (ref[0].startswith("args/") or ref[0].startswith("kwargs/"))
                    and re.fullmatch(r"[a-z_]+", ref[1])
                ), f"{sess.name}: bad row ref {ref!r} for {task}"
        value_diff_maps = [("session", sess.payload_value_diffs or {})]
        for index, req in enumerate(sess.requests):
            if req.payload_value_diffs:
                value_diff_maps.append((f"request {index}", req.payload_value_diffs))
        for owner, diff_map in value_diff_maps:
            for task, refs in diff_map.items():
                assert isinstance(refs, (list, tuple)), (
                    f"{sess.name}: bad value diffs for {task} ({owner})"
                )
                for ref in refs:
                    assert (
                        isinstance(ref, (list, tuple))
                        and len(ref) == 4
                        and (ref[0].startswith("args/") or ref[0].startswith("kwargs/"))
                        and re.fullmatch(r"(PIDASHCONV|NEWPIDASH|PDASHOSS01|OPENDASH)-\d+", ref[1])
                        and ref[2] != ref[3]
                    ), f"{sess.name}: bad value diff {ref!r} for {task} ({owner})"
        # Pin values render as templates: every placeholder must be a
        # world/static/setup key or a capture this session declares.
        pin_allowed = (
            set(WORLD_KEYS)
            | set(sess.static_context or {})
            | set(sess.setup_keys or ())
            | {name for req in sess.requests for name in (req.capture or {})}
        )
        for owner, diff_map in value_diff_maps:
            for task, refs in diff_map.items():
                for ref in refs:
                    for side_value in ref[2:4]:
                        for placeholder in _placeholders(side_value):
                            # Pin values are matched strings: only
                            # identifier-shaped {names} count (a headers
                            # repr's {'Content-Length': ...} keys are not
                            # placeholders).
                            if not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", placeholder):
                                continue
                            assert placeholder in pin_allowed, (
                                f"{sess.name}: value diff {ref!r} for {task} ({owner}) "
                                f"names unknown {{{placeholder}}}"
                            )
        for task, refs in (sess.payload_db_values or {}).items():
            assert isinstance(refs, (list, tuple)), f"{sess.name}: bad db values for {task}"
            for ref in refs:
                assert (
                    isinstance(ref, (list, tuple))
                    and len(ref) == 3
                    and (ref[0].startswith("args/") or ref[0].startswith("kwargs/"))
                    and re.fullmatch(r"[a-z_]+", ref[1])
                    and re.fullmatch(r"[a-z_]+", ref[2])
                ), f"{sess.name}: bad db value {ref!r} for {task}"
        for field_name in ("payload_reset_tokens", "payload_magic_codes"):
            for task, refs in (getattr(sess, field_name) or {}).items():
                assert isinstance(refs, (list, tuple)), (
                    f"{sess.name}: bad {field_name} for {task}"
                )
                for ref in refs:
                    assert (
                        isinstance(ref, (list, tuple))
                        and len(ref) == 2
                        and (ref[0].startswith("args/") or ref[0].startswith("kwargs/"))
                        and (ref[1].startswith("args/") or ref[1].startswith("kwargs/"))
                    ), f"{sess.name}: bad {field_name} {ref!r} for {task}"
        available = (
            set(WORLD_KEYS) | set(sess.static_context or {}) | set(sess.setup_keys or ())
        )
        for index, req in enumerate(sess.requests):
            label = f"{sess.name} request {index} {req.method} {req.path}"
            assert req.method in HTTP_METHODS, f"{label}: bad method"
            assert req.path.startswith("/"), f"{label}: path must be absolute"
            assert req.route_template().startswith("/"), f"{label}: bad route"
            # Coverage claims ride on route_template(): it must be the
            # path's shape (same segments; route params where the path
            # has values), else a typo claims a pair never hit.
            route_segs = req.route_template().split("?", 1)[0].split("/")
            path_segs = req.path.split("?", 1)[0].split("/")
            assert len(route_segs) == len(path_segs), (
                f"{label}: route {req.route_template()!r} is not "
                f"the shape of path {req.path!r}"
            )
            for route_seg, path_seg in zip(route_segs, path_segs):
                assert route_seg == path_seg or re.fullmatch(
                    r"\{[^{}]*\}", route_seg
                ), (
                    f"{label}: route {req.route_template()!r} is not "
                    f"the shape of path {req.path!r}"
                )
            for placeholder in _placeholders(
                [req.path, req.params, req.headers, req.json, req.form,
                 req.cookies, req.files]
            ):
                assert placeholder in available, (
                    f"{label}: {{{placeholder}}} is neither a world key "
                    f"({sorted(WORLD_KEYS)}) nor captured earlier "
                    f"({sorted(available - WORLD_KEYS)})"
                )
            if req.auth not in (*sess.auth_users, "anonymous", "api_key"):
                assert req.auth.startswith("cookie:"), f"{label}: bad auth {req.auth!r}"
                cap = req.auth.split(":", 1)[1]
                assert cap in available - WORLD_KEYS, (
                    f"{label}: auth cookie capture {cap!r} not captured earlier"
                )
            for name, pointer in (req.capture or {}).items():
                assert name not in available, f"{label}: capture {name!r} reused"
                assert pointer, f"{label}: empty pointer for {name!r}"
                if pointer.startswith("@cookie:") or pointer.startswith("@header:"):
                    assert len(pointer.split(":", 1)[1]) > 0, f"{label}: bad {pointer!r}"
                else:
                    assert all(part for part in pointer.split("/")), (
                        f"{label}: bad pointer {pointer!r}"
                    )
                available.add(name)
            if req.expect_status is not None:
                assert 100 <= req.expect_status <= 599, f"{label}: bad expect_status"
            for entry in req.known_job_shapes or []:
                assert (
                    isinstance(entry, (list, tuple))
                    and len(entry) == 4
                    and "." in entry[0]
                    and re.fullmatch(r"(PIDASHCONV|NEWPIDASH|PDASHOSS01|OPENDASH)-\d+", entry[1])
                    and isinstance(entry[2], dict)
                    and entry[2]
                    and isinstance(entry[3], dict)
                    and entry[3]
                    and entry[2] != entry[3]
                ), f"{label}: bad known job shape {entry!r}"
            for task, issue in (req.known_absent_jobs or {}).items():
                assert "." in task, f"{label}: bad pinned task {task!r}"
                assert re.fullmatch(r"(PIDASHCONV|NEWPIDASH|PDASHOSS01|OPENDASH)-\d+", issue), (
                    f"{label}: pinned {task} must name its fix issue"
                )
            for entry in req.known_django_extra_jobs or []:
                assert (
                    isinstance(entry, (list, tuple))
                    and len(entry) == 3
                    and "." in entry[0]
                    and re.fullmatch(r"(PIDASHCONV|NEWPIDASH|PDASHOSS01|OPENDASH)-\d+", entry[1])
                    and isinstance(entry[2], dict)
                    and entry[2]
                    and entry[2].get("task") == entry[0]
                ), f"{label}: bad known django extra job {entry!r}"
            for entry in req.known_headers or []:
                assert (
                    isinstance(entry, (list, tuple))
                    and len(entry) == 4
                    and re.fullmatch(r"[A-Za-z][A-Za-z0-9-]*", entry[0])
                    and re.fullmatch(r"(PIDASHCONV|NEWPIDASH|PDASHOSS01|OPENDASH)-\d+", entry[1])
                    and (entry[2] is None or isinstance(entry[2], str))
                    and (entry[3] is None or isinstance(entry[3], str))
                    and entry[2] != entry[3]
                ), f"{label}: bad known header {entry!r}"
            for entry in req.known_body_diffs or []:
                assert (
                    isinstance(entry, (list, tuple))
                    and len(entry) == 4
                    and isinstance(entry[0], str)
                    and re.fullmatch(r"[^/ ]+(/([^/ ]+))*", entry[0])
                    and re.fullmatch(r"(PIDASHCONV|NEWPIDASH|PDASHOSS01|OPENDASH)-\d+", entry[1])
                    and not _pin_equal(entry[2], entry[3])
                ), f"{label}: bad known body diff {entry!r}"
            for entry in req.known_body_aliases or []:
                assert (
                    isinstance(entry, (list, tuple))
                    and len(entry) in (4, 5)
                    and isinstance(entry[0], str)
                    and re.fullmatch(r"[^/ ]+(/([^/ ]+))*", entry[0])
                    and isinstance(entry[1], str)
                    and re.fullmatch(r"[^/ ]+(/([^/ ]+))*", entry[1])
                    and entry[0] != entry[1]
                    and re.fullmatch(r"(PIDASHCONV|NEWPIDASH|PDASHOSS01|OPENDASH)-\d+", entry[2])
                ), f"{label}: bad known body alias {entry!r}"
            _check_known_status(label, req)
            for entry in req.body_contains or []:
                assert (
                    isinstance(entry, (list, tuple))
                    and len(entry) == 2
                    and isinstance(entry[0], str)
                    and entry[0]
                    and isinstance(entry[1], str)
                    and entry[1]
                ), f"{label}: bad body contains {entry!r}"
            # httpx replaces a query string embedded in the path with the
            # (possibly empty) params dict, so an inline "?a=b" silently
            # never reaches either server.
            assert "?" not in req.path, f"{label}: put the query in params, not the path"
            for entry in req.known_body_blanks or []:
                assert (
                    isinstance(entry, (list, tuple))
                    and len(entry) == 2
                    and isinstance(entry[0], str)
                    and re.fullmatch(r"[^/ ]+(/([^/ ]+))*", entry[0])
                    and re.fullmatch(r"DIFF-\d+", entry[1])
                    and f"| {entry[1]} |" in _ledger_text()
                ), f"{label}: bad known body blank {entry!r} (ledger row must exist)"
            for entry in req.body_lacks or []:
                assert isinstance(entry, str) and entry, (
                    f"{label}: bad body lacks {entry!r}"
                )
            if req.body_contains:
                assert req.skip_body or req.known_body_blanks, (
                    f"{label}: body_contains needs skip_body or known_body_blanks"
                )
            if req.skip_body:
                assert not (
                    req.known_body_diffs or req.body_blank_paths or req.body_regex_blanks
                    or req.known_body_aliases or req.known_body_blanks
                ), f"{label}: skip_body with JSON-subtree pins is contradictory"
            bodies = sum(
                [req.json is not None, req.raw_body is not None, bool(req.form),
                 bool(req.files)]
            )
            assert bodies <= 1, f"{label}: json, raw_body, form and files are exclusive"
            if req.auth.startswith("admin:"):
                assert req.auth in sess.auth_users, (
                    f"{label}: {req.auth!r} needs an auth_users entry"
                )


def _sessions_ctx(django_users: set, rust_users: set, captures=None):
    from . import compare

    present = {"django": set(django_users), "rust": set(rust_users)}
    return compare.CompareContext(
        captures=dict(captures or {}),
        row_exists=lambda side, table, value: (
            table == "users" and str(value) in present[side]
        ),
    )


def _sessions_snap(*user_ids):
    return {
        "sessions": [
            {"session_key": f"key-{u}", "user_id": u, "session_data": "x"}
            for u in user_ids
        ]
    }


def test_sessions_created_user_ids_match_by_count():
    """View-created users (sign-up) mint different uuids per backend.

    Unknown ids that exist as users rows on their own side compare by
    count; anything else (bogus ids, one-side-only sign-ins) still fails.
    """
    from . import compare

    captures = {"member": ("u-member", "u-member")}
    dj = compare.normalise_snapshot(
        _sessions_snap("u-member", "u-dj-new"),
        "django",
        _sessions_ctx({"u-member", "u-dj-new"}, {"u-member", "u-rs-new"}, captures),
    )
    rs = compare.normalise_snapshot(
        _sessions_snap("u-member", "u-rs-new"),
        "rust",
        _sessions_ctx({"u-member", "u-dj-new"}, {"u-member", "u-rs-new"}, captures),
    )
    assert dj["sessions"] == [{"user_id": "{member}"}, {"user_id": "{created_user}"}]
    assert compare.compare_db(dj, rs) == []


def test_sessions_bogus_and_lopsided_ids_still_fail():
    from . import compare

    ctx = _sessions_ctx({"u-member"}, {"u-member"})
    dj = compare.normalise_snapshot(_sessions_snap("u-member", "u-bogus"), "django", ctx)
    rs = compare.normalise_snapshot(_sessions_snap("u-member"), "rust", ctx)
    assert compare.compare_db(dj, rs) != []
    same = compare.normalise_snapshot(_sessions_snap("u-member"), "django", ctx)
    assert compare.compare_db(same, rs) == []


def _mint_token_inline(user_id, password_field, last_login, email, secret, ts):
    """Independent Django-4.2 reset-token recipe (test oracle for effects)."""
    import base64
    import hashlib
    import hmac

    alphabet = "0123456789abcdefghijklmnopqrstuvwxyz"
    b36 = ""
    number = ts
    while number:
        number, remainder = divmod(number, 36)
        b36 = alphabet[remainder] + b36
    login_ts = "" if last_login is None else str(last_login)
    value = f"{user_id}{password_field}{login_ts}{ts}{email}"
    key = hashlib.sha256(
        ("django.contrib.auth.tokens.PasswordResetTokenGenerator" + secret).encode()
    ).digest()
    digest = hmac.new(key, msg=value.encode(), digestmod=hashlib.sha256).hexdigest()[::2]
    uidb64 = base64.urlsafe_b64encode(str(user_id).encode()).rstrip(b"=").decode()
    return uidb64, f"{b36}-{digest}"


def test_reset_token_validator_accepts_fresh_rejects_rest():
    import calendar
    import time
    from datetime import datetime

    from . import effects

    epoch2001 = calendar.timegm(datetime(2001, 1, 1).utctimetuple())
    now_ts = int(time.time()) - epoch2001
    uid, token = _mint_token_inline(
        "u-1", "pbkdf2$hash", None, "u@example.com", "s3cret", now_ts
    )
    assert effects.decode_reset_uid(uid) == "u-1"
    assert effects.validate_reset_token(
        token, "u-1", "pbkdf2$hash", None, "u@example.com", "s3cret"
    )
    # Tampered HMAC, wrong user row, expired stamp, garbage: all invalid.
    assert not effects.validate_reset_token(
        token[:-1] + ("0" if token[-1] != "0" else "1"),
        "u-1",
        "pbkdf2$hash",
        None,
        "u@example.com",
        "s3cret",
    )
    assert not effects.validate_reset_token(
        token, "u-2", "pbkdf2$hash", None, "u@example.com", "s3cret"
    )
    old_uid, old_token = _mint_token_inline(
        "u-1",
        "pbkdf2$hash",
        None,
        "u@example.com",
        "s3cret",
        now_ts - effects.RESET_TOKEN_TIMEOUT_SECONDS - 1,
    )
    assert effects.decode_reset_uid(old_uid) == "u-1"
    assert not effects.validate_reset_token(
        old_token, "u-1", "pbkdf2$hash", None, "u@example.com", "s3cret"
    )
    assert not effects.validate_reset_token(
        "bogus-token", "u-1", "pbkdf2$hash", None, "u@example.com", "s3cret"
    )
    assert effects.decode_reset_uid("!!!") is None


def test_blank_valid_tokens_only_blanks_valid():
    import calendar
    import time
    from datetime import datetime

    from . import compare
    from . import effects

    epoch2001 = calendar.timegm(datetime(2001, 1, 1).utctimetuple())
    now_ts = int(time.time()) - epoch2001
    row = {
        "id": "u-1",
        "password": "pbkdf2$hash",
        "last_login": None,
        "email": "u@example.com",
    }
    uid, token = _mint_token_inline(
        "u-1", "pbkdf2$hash", None, "u@example.com", "s3cret", now_ts
    )
    task = "pi_dash.bgtasks.forgot_password_task.forgot_password"
    ctx = compare.CompareContext(
        payload_reset_tokens={task: [("args/2", "args/3")]},
        db_row=lambda side, table, value: dict(row) if value == "u-1" else None,
        secret_key="s3cret",
    )
    args = ["N", "u@example.com", uid, token, "http://localhost"]
    blanked, _ = compare._blank_valid_tokens(list(args), {}, task, "django", ctx)
    assert blanked[3] == effects.VOLATILE_PLACEHOLDER
    assert blanked[:3] == args[:3]
    # A token minted for another user stays put (fails the compare loudly).
    _, other = _mint_token_inline(
        "u-2", "pbkdf2$hash", None, "u@example.com", "s3cret", now_ts
    )
    kept, _ = compare._blank_valid_tokens(
        ["N", "u@example.com", uid, other, "http://localhost"], {}, task, "django", ctx
    )
    assert kept[3] == other


def test_blank_value_diffs_exact_match_only():
    """Pinned payload scalars blank only on exact per-side match."""
    import json

    from . import compare
    from . import effects

    task = "pi_dash.bgtasks.issue_activities_task.issue_activity"
    ctx = compare.CompareContext(
        payload_value_diffs={
            task: [
                ("kwargs/current_instance/sequence_id", "PIDASHCONV-897", 3, 908),
                ("kwargs/plain", "PIDASHCONV-897", "a", "b"),
            ]
        },
    )
    # Nested-JSON descent: the int blanks, siblings survive, and the
    # re-serialized string stays canonical (sort_keys, compact).
    kwargs = {"current_instance": json.dumps({"sequence_id": 3, "name": "t"})}
    _, blanked = compare._blank_value_diffs([], dict(kwargs), task, "django", ctx)
    assert json.loads(blanked["current_instance"]) == {
        "sequence_id": effects.VOLATILE_PLACEHOLDER,
        "name": "t",
    }
    assert blanked["current_instance"] == json.dumps(
        json.loads(blanked["current_instance"]), sort_keys=True, separators=(",", ":")
    )
    # Wrong side value stays put (fails the compare loudly).
    kwargs = {"current_instance": json.dumps({"sequence_id": 4, "name": "t"})}
    _, kept = compare._blank_value_diffs([], dict(kwargs), task, "django", ctx)
    assert json.loads(kept["current_instance"])["sequence_id"] == 4
    # Rust side blanks its own pinned value only.
    kwargs = {"current_instance": json.dumps({"sequence_id": 908, "name": "t"})}
    _, rblanked = compare._blank_value_diffs([], dict(kwargs), task, "rust", ctx)
    assert json.loads(rblanked["current_instance"])["sequence_id"] == (
        effects.VOLATILE_PLACEHOLDER
    )
    # Plain (non-nested) pointer, and an unresolved pointer skips.
    _, pblanked = compare._blank_value_diffs([], {"plain": "a"}, task, "django", ctx)
    assert pblanked["plain"] == effects.VOLATILE_PLACEHOLDER
    _, skipped = compare._blank_value_diffs([], {"other": 1}, task, "django", ctx)
    assert skipped == {"other": 1}


def test_blank_value_diffs_render_pin_templates():
    """Pin values render {placeholders}; literals pass through as-is."""
    from . import compare
    from . import effects

    task = "pi_dash.bgtasks.logger_task.process_logs"
    ctx = compare.CompareContext(
        payload_value_diffs={
            task: [
                ("kwargs/mongo_log/created_by", "PIDASHCONV-937", "{admin}", None),
                ("kwargs/plain", "PIDASHCONV-937", "a{b", "c"),
            ]
        },
        pin_ctx={"admin": "admin-id"},
    )
    _, blanked = compare._blank_value_diffs(
        [], {"mongo_log": {"created_by": "admin-id"}}, task, "django", ctx
    )
    assert blanked["mongo_log"]["created_by"] == effects.VOLATILE_PLACEHOLDER
    # The unrendered literal no longer matches once templates apply.
    _, kept = compare._blank_value_diffs(
        [], {"mongo_log": {"created_by": "{admin}"}}, task, "django", ctx
    )
    assert kept["mongo_log"]["created_by"] == "{admin}"
    # A brace literal that is not a template matches as-is.
    _, lit = compare._blank_value_diffs([], {"plain": "a{b"}, task, "django", ctx)
    assert lit["plain"] == effects.VOLATILE_PLACEHOLDER
    # Unknown placeholders never match (the manifest test rejects
    # them statically; at runtime they compare as literals).
    ctx2 = compare.CompareContext(
        payload_value_diffs={task: [("kwargs/plain", "PIDASHCONV-937", "{nope}", "c")]},
        pin_ctx={"admin": "admin-id"},
    )
    _, kept2 = compare._blank_value_diffs([], {"plain": "x"}, task, "django", ctx2)
    assert kept2 == {"plain": "x"}
    # A brace-wrapped matched string (a headers repr) substitutes
    # only the placeholders the context defines.
    assert compare._render_pin_value(
        "{'X-Api-Key': '{api_token}', 'X-Other': '{nope}'}",
        {"api_token": "tok"},
    ) == "{'X-Api-Key': 'tok', 'X-Other': '{nope}'}"


def test_blank_process_logs_echo_mirrors_body_blanks():
    """The response echo gets the request's body blanks, nothing more."""
    import json

    from . import compare
    from . import effects

    body = {"asset_url": "/x/1/", "name": "n", "upload_data": {"fields": {"key": "k"}}}
    kwargs = {
        "log_data": {"response_body": json.dumps(body), "path": "/p/"},
        "mongo_log": {"response_body": json.dumps(body)},
    }
    ctx = compare.CompareContext(
        body_blank_paths=["asset_url", "upload_data/fields/key"],
    )
    blanked = compare._blank_process_logs_echo(kwargs, ctx)
    assert json.loads(blanked["log_data"]["response_body"]) == {
        "asset_url": effects.VOLATILE_PLACEHOLDER,
        "name": "n",
        "upload_data": {"fields": {"key": effects.VOLATILE_PLACEHOLDER}},
    }
    assert json.loads(blanked["mongo_log"]["response_body"])["name"] == "n"
    # Canonical re-serialization (matches the nested-JSON blankers).
    assert blanked["log_data"]["response_body"] == json.dumps(
        json.loads(blanked["log_data"]["response_body"]),
        sort_keys=True,
        separators=(",", ":"),
    )
    # Siblings survive; the input is not mutated.
    assert blanked["log_data"]["path"] == "/p/"
    assert json.loads(kwargs["log_data"]["response_body"])["asset_url"] == "/x/1/"
    # Non-JSON and missing echoes pass through untouched.
    other = {"log_data": {"response_body": "<html>500</html>"}, "mongo_log": {}}
    assert compare._blank_process_logs_echo(other, ctx) == other
    assert compare._blank_process_logs_echo({"log_data": {}}, ctx) == {"log_data": {}}
    # skip_body: both echoes blank wholesale.
    free = compare.CompareContext(echo_free_pass=True)
    freed = compare._blank_process_logs_echo(kwargs, free)
    assert freed["log_data"]["response_body"] == effects.VOLATILE_PLACEHOLDER
    assert freed["mongo_log"]["response_body"] == effects.VOLATILE_PLACEHOLDER


def _process_logs_pair(tok_id, apikey_val, body, resp, host_port):
    """One process_logs payload in the Django str(dict) headers shape."""
    hdrs = (
        "{'Content-Length': '41', 'Content-Type': 'application/json', "
        f"'Host': '127.0.0.1:{host_port}', 'X-Api-Key': '{apikey_val}', "
        "'X-Foo': 'visible', 'User-Agent': 'httpx/0.28'}"
    )
    section = {
        "token_identifier": tok_id,
        "path": "/api/x/",
        "method": "POST",
        "query_params": "",
        "headers": hdrs,
        "body": body,
        "response_body": resp,
        "response_code": 201,
        "ip_address": "127.0.0.1",
        "user_agent": "httpx/0.28",
    }
    return {"log_data": dict(section), "mongo_log": dict(section)}


def _process_logs_normalise(kwargs, side):
    """Full process_logs normalisation chain, as the normalisers run it."""
    from . import compare

    ctx = compare.CompareContext()
    kwargs = compare._blank_topology_hosts(kwargs)
    kwargs = compare._sub_process_logs_scalars(kwargs, {})
    kwargs = compare._blank_process_logs_echo(kwargs, ctx)
    return compare._canonical_process_logs_diff20(kwargs, side)


def test_canonical_process_logs_diff20_equalises_fixed_vs_old():
    """DIFF-20: Django-raw and Rust hashed/redacted/None compare equal."""
    import hashlib

    from . import compare
    from . import effects

    tok = "mt_" + "a" * 43
    hashed = hashlib.sha256(tok.encode()).hexdigest()[:32]
    assert compare._is_hashed_token_id(hashed)
    assert not compare._is_hashed_token_id(tok)
    dj = _process_logs_normalise(
        _process_logs_pair(tok, tok, '{"t": 1}', '{"id": "x"}', 18223), "django"
    )
    rs = _process_logs_normalise(
        _process_logs_pair(hashed, "[REDACTED]", None, None, 18225), "rust"
    )
    assert dj == rs
    # Non-sensitive headers still compare strictly.
    assert "'X-Foo': 'visible'" in dj["log_data"]["headers"]
    assert "'Content-Type': 'application/json'" in dj["log_data"]["headers"]
    # Sensitive values are redacted on both sides; token ids blanked.
    assert "'X-Api-Key': '[REDACTED]'" in dj["log_data"]["headers"]
    assert tok not in dj["log_data"]["headers"]
    assert dj["log_data"]["token_identifier"] == effects.VOLATILE_PLACEHOLDER
    assert rs["log_data"]["token_identifier"] == effects.VOLATILE_PLACEHOLDER
    assert dj["log_data"]["body"] == effects.VOLATILE_PLACEHOLDER
    assert dj["log_data"]["response_body"] == effects.VOLATILE_PLACEHOLDER
    assert dj == rs


def test_canonical_process_logs_diff20_fails_loudly_on_leak():
    """A Rust raw key (or fixed Django) must not normalise to a match."""
    import hashlib

    from . import compare

    tok = "mt_" + "b" * 43
    hashed = hashlib.sha256(tok.encode()).hexdigest()[:32]
    dj = _process_logs_normalise(
        _process_logs_pair(tok, tok, '{"t": 1}', '{"id": "x"}', 18223), "django"
    )
    # Rust storing the raw key again: left in place, still diverges.
    rs_raw = _process_logs_normalise(
        _process_logs_pair(tok, tok, '{"t": 1}', '{"id": "x"}', 18225), "rust"
    )
    assert rs_raw != dj
    assert rs_raw["log_data"]["token_identifier"] == tok
    # Django already hashed (PDASHOSS01-371 landed): left in place.
    dj_hashed = _process_logs_normalise(
        _process_logs_pair(hashed, "[REDACTED]", None, None, 18223), "django"
    )
    assert dj_hashed["log_data"]["token_identifier"] == hashed
    assert compare._canonical_process_logs_diff20(
        {"log_data": {"token_identifier": None}, "mongo_log": {}}, "rust"
    ) == {"log_data": {"token_identifier": None}, "mongo_log": {}}


def test_sub_header_tokens_only_long_values():
    """Token captures substitute inside headers reprs; short ones do not."""
    from . import compare
    from . import effects

    headers = (
        "{'Content-Length': '85', 'Host': 'h', "
        "'X-Api-Key': 'bridge-token-abcdef'}"
    )
    flat = {"bridge-token-abcdef": "{bridge}", "short": "{s}", "h": "{host}"}
    assert compare._sub_header_tokens(headers, flat) == (
        "{'Content-Length': '85', 'Host': 'h', 'X-Api-Key': '{bridge}'}"
    )
    kwargs = {
        "log_data": {"headers": headers, "path": "/api/x/bridge-token-abcdef/"},
        "mongo_log": {"other": 1},
    }
    subbed = compare._sub_process_logs_scalars(kwargs, flat)
    # Token substituted, length value blanked, length key kept.
    assert subbed["log_data"]["headers"] == (
        "{'Content-Length': '%s', 'Host': 'h', 'X-Api-Key': '{bridge}'}" % effects.VOLATILE_PLACEHOLDER
    )
    assert subbed["log_data"]["path"] == "/api/x/{bridge}/"
    assert subbed["mongo_log"] == {"other": 1}
    # The input tree is not mutated.
    assert "bridge-token-abcdef" in kwargs["log_data"]["headers"]


def test_blank_db_values_only_blanks_stored():
    """A queued secret blanks only when its side stored it."""
    from . import compare
    from . import effects

    task = "pi_dash.bgtasks.workspace_invitation_task.workspace_invitation"
    stored = {"django": {"tok-d"}, "rust": {"tok-r"}}
    ctx = compare.CompareContext(
        payload_db_values={task: [("args/2", "workspace_member_invites", "token")]},
        db_value_exists=lambda side, table, column, value: value in stored[side],
    )
    args = ["n@example.com", "ws", "tok-d"]
    blanked, _ = compare._blank_db_values(list(args), {}, task, "django", ctx)
    assert blanked[2] == effects.VOLATILE_PLACEHOLDER
    assert blanked[:2] == args[:2]
    # A token the side never stored stays put (fails loudly).
    kept, _ = compare._blank_db_values(
        ["n@example.com", "ws", "tok-r"], {}, task, "django", ctx
    )
    assert kept[2] == "tok-r"
    # Unresolved pointer skips.
    skipped, _ = compare._blank_db_values(["n@example.com"], {}, task, "django", ctx)
    assert skipped == ["n@example.com"]


def test_known_body_alias_keys_removed_after_assert():
    """A key-alias pin asserts exact bytes, then removes both keys."""
    from types import SimpleNamespace

    from . import compare

    def resp(body: dict):
        import json

        raw = json.dumps(body).encode()
        return SimpleNamespace(
            status_code=404,
            headers={},
            content=raw,
            text=raw.decode(),
            json=lambda: json.loads(raw),
        )

    ctx = compare.CompareContext()
    alias = [("detail", "Detail", "PIDASHCONV-901", "No X matches the given query.")]
    assert (
        compare.compare_response(
            resp({"detail": "No X matches the given query."}),
            resp({"Detail": "No X matches the given query."}),
            ctx,
            known_body_aliases=alias,
        )
        is None
    )
    # Either side changing value or key fails loudly.
    assert (
        compare.compare_response(
            resp({"Detail": "something else"}),
            resp({"detail": "No X matches the given query."}),
            compare.CompareContext(),
            known_body_aliases=alias,
        )
        is not None
    )
    assert (
        compare.compare_response(
            resp({"Detail": "No X matches the given query."}),
            resp({"Detail": "No X matches the given query."}),
            compare.CompareContext(),
            known_body_aliases=alias,
        )
        is not None
    )


def test_known_body_alias_split_values():
    """A 5-tuple alias pins different values under different keys."""
    from types import SimpleNamespace

    from . import compare

    def resp(body: dict):
        import json

        raw = json.dumps(body).encode()
        return SimpleNamespace(
            status_code=404,
            headers={},
            content=raw,
            text=raw.decode(),
            json=lambda: json.loads(raw),
        )

    alias = [
        ("detail", "Detail", "PIDASHCONV-907",
         "No Sticky matches the given query.", "Not found."),
    ]
    assert (
        compare.compare_response(
            resp({"detail": "No Sticky matches the given query."}),
            resp({"Detail": "Not found."}),
            compare.CompareContext(),
            known_body_aliases=alias,
        )
        is None
    )
    # Either side changing its pinned value fails loudly.
    assert (
        compare.compare_response(
            resp({"detail": "No Sticky matches the given query."}),
            resp({"Detail": "No Sticky matches the given query."}),
            compare.CompareContext(),
            known_body_aliases=alias,
        )
        is not None
    )


def test_sink_base_blanks_per_side_but_path_still_compares():
    """Each side's own webhook sink base blanks; the rest compares."""
    from types import SimpleNamespace

    from . import compare

    def resp(body: dict):
        import json

        raw = json.dumps(body).encode()
        return SimpleNamespace(
            status_code=200,
            headers={},
            content=raw,
            text=raw.decode(),
            json=lambda: json.loads(raw),
        )

    def ctx():
        return compare.CompareContext(
            django_webhook_base="http://127.0.0.1:18131",
            rust_webhook_base="http://127.0.0.1:18132",
        )

    assert (
        compare.compare_response(
            resp([{"url": "http://127.0.0.1:18131/hook/replay-ws"}]),
            resp([{"url": "http://127.0.0.1:18132/hook/replay-ws"}]),
            ctx(),
        )
        is None
    )
    # A different path after the base still fails loudly.
    assert (
        compare.compare_response(
            resp([{"url": "http://127.0.0.1:18131/hook/replay-ws"}]),
            resp([{"url": "http://127.0.0.1:18132/hook/other"}]),
            ctx(),
        )
        is not None
    )


def test_blank_valid_magic_only_blanks_matching():
    """A queued magic code blanks only when it equals the stored token."""
    import json

    from . import compare
    from . import effects

    class _FakeRedis:
        def __init__(self, rows):
            self.rows = rows

        def get(self, key):
            value = self.rows.get(key)
            return json.dumps(value) if value is not None else None

        def close(self):
            pass

    task = "pi_dash.bgtasks.magic_link_code_task.magic_link"
    rows = {"magic_u@example.com": {"current_attempt": 0, "email": "u", "token": "492151"}}
    ctx = compare.CompareContext(
        payload_magic_codes={task: [("args/0", "args/2")]},
        redis_for=lambda side: _FakeRedis(rows),
    )
    args = ["u@example.com", "magic_u@example.com", "492151"]
    blanked, _ = compare._blank_valid_magic(list(args), {}, task, "django", ctx)
    assert blanked[2] == effects.VOLATILE_PLACEHOLDER
    assert blanked[:2] == args[:2]
    # Stored/queued split stays put (fails the compare loudly).
    split, _ = compare._blank_valid_magic(
        ["u@example.com", "magic_u@example.com", "000000"], {}, task, "django", ctx
    )
    assert split[2] == "000000"
    # Missing row stays put too.
    missing, _ = compare._blank_valid_magic(
        ["nobody@example.com", "magic_nobody@example.com", "492151"],
        {},
        task,
        "django",
        ctx,
    )
    assert missing[2] == "492151"


def test_set_cookie_parses_each_line_and_blanks_expires():
    """Two Set-Cookie lines stay separate; expires values blank.

    httpx folds repeated headers into one comma-joined string; parsing
    that as one cookie glues attributes across cookies. Expires is
    now()+max-age per backend (seconds apart), while Max-Age is the
    configured duration and still compares exactly.
    """
    import httpx

    from .compare import _parse_set_cookie

    headers = httpx.Headers(
        [
            (
                b"set-cookie",
                b"csrftoken=C1; expires=Sun, 10 Oct 2027 00:50:26 GMT; "
                b"Max-Age=31449600; Path=/; SameSite=Lax; HttpOnly",
            ),
            (
                b"set-cookie",
                b"session-id=S1; expires=Sun, 18 Oct 2026 00:50:26 GMT; "
                b"Max-Age=604800; Path=/; SameSite=Lax; HttpOnly",
            ),
        ]
    )
    assert _parse_set_cookie(headers) == [
        (
            "csrftoken",
            "HttpOnly; Max-Age=31449600; Path=/; SameSite=Lax; "
            "expires=<replay-volatile>",
        ),
        (
            "session-id",
            "HttpOnly; Max-Age=604800; Path=/; SameSite=Lax; "
            "expires=<replay-volatile>",
        ),
    ]
    assert _parse_set_cookie(httpx.Headers([])) == []


def _ledger_text() -> str:
    """The differences ledger every DIFF-n citation must name a row of."""
    from pathlib import Path

    path = Path(__file__).resolve().parents[3] / ".ai_design/validation/differences.md"
    return path.read_text()


def test_presence_pins_run_on_a_compared_body():
    """A redesign blank keeps the rest of the body and its presence pins live."""
    import json

    from . import compare

    ctx = compare.CompareContext()
    dj = _fake_response(
        200,
        json.dumps({"kind": "coding-task", "sections": [{"key": "a", "body": "X"}]}).encode(),
        {"content-type": "application/json"},
    )
    rs = _fake_response(
        200,
        json.dumps({"kind": "coding-task", "sections": [{"key": "b", "body": "X"}]}).encode(),
        {"content-type": "application/json"},
    )
    assert compare.compare_response(dj, rs, ctx) is not None
    pins = [('"body": "X"', '"body": "X"')]
    assert (
        compare.compare_response(dj, rs, ctx, blank_paths=["sections"], body_contains=pins)
        is None
    )
    # The override vanishing from one side fails loudly.
    lost = _fake_response(
        200,
        json.dumps({"kind": "coding-task", "sections": [{"key": "b", "body": "Y"}]}).encode(),
        {"content-type": "application/json"},
    )
    error = compare.compare_response(
        dj, lost, ctx, blank_paths=["sections"], body_contains=pins
    )
    assert error is not None and "Rust body lacks" in error
    # Fields outside the blanked subtree still compare.
    other = _fake_response(
        200,
        json.dumps({"kind": "review", "sections": [{"key": "b", "body": "X"}]}).encode(),
        {"content-type": "application/json"},
    )
    error = compare.compare_response(
        dj, other, ctx, blank_paths=["sections"], body_contains=pins
    )
    assert error is not None and "kind" in error


def test_absence_pins_fail_when_either_side_leaks():
    """A body_lacks pin fails on whichever side shows the text, blanked or not."""
    import json

    from . import compare

    ctx = compare.CompareContext()

    def resp(body):
        return _fake_response(
            200,
            json.dumps({"sections": [{"key": "implementation", "body": body}]}).encode(),
            {"content-type": "application/json"},
        )

    mine, leak = resp("Mine"), resp("Mine ADMIN-ONLY-MARKER")
    lacks = ["ADMIN-ONLY-MARKER"]
    assert compare.compare_response(mine, mine, ctx, body_lacks=lacks) is None
    error = compare.compare_response(
        mine, leak, ctx, blank_paths=["sections"], body_lacks=lacks
    )
    assert error is not None and "Rust body contains" in error
    error = compare.compare_response(leak, mine, ctx, skip_body=True, body_lacks=lacks)
    assert error is not None and "Django body contains" in error


def test_known_blanks_require_matching_json_kinds():
    """A redesign blank hides a subtree's bytes, never its JSON type."""
    import json

    from . import compare

    def resp(body):
        return _fake_response(200, json.dumps(body).encode(), {"content-type": "application/json"})

    text = resp({"prompt": "Do the task.", "sections": [{"key": "a"}]})
    other_text = resp({"prompt": "Different task text.", "sections": []})
    assert compare.known_blank_kind_mismatch(text, other_text, ["prompt", "sections"]) is None
    wrapped = resp({"prompt": {"text": "Do the task."}, "sections": [{"key": "a"}]})
    error = compare.known_blank_kind_mismatch(text, wrapped, ["prompt", "sections"])
    assert error is not None and "prompt" in error and "Rust" in error
    keyed = resp({"prompt": "Do the task.", "sections": {"a": {}}})
    error = compare.known_blank_kind_mismatch(text, keyed, ["prompt", "sections"])
    assert error is not None and "sections" in error


def _fake_response(status: int, body: bytes, headers=None):
    import httpx

    return httpx.Response(status, content=body, headers=list((headers or {}).items()))


def test_known_body_pin_passes_exact_and_fails_on_change():
    """Exact per-side body pins excuse the divergence but stay loud."""
    import json

    from . import compare

    ctx = compare.CompareContext()
    dj = _fake_response(
        400,
        json.dumps({"error_code": 5102, "email": "a@x.com"}).encode(),
        {"content-type": "application/json"},
    )
    rs = _fake_response(
        400,
        json.dumps({"error_code": 5102, "email": "magic_a@x.com"}).encode(),
        {"content-type": "application/json"},
    )
    pin = [("email", "PIDASHCONV-881", "a@x.com", "magic_a@x.com")]
    assert compare.compare_response(dj, rs, ctx, known_body=pin) is None
    # Unpinned, the same pair fails.
    assert compare.compare_response(dj, rs, ctx) is not None
    # Fix landed (Rust returns the bare address): the pin fails loudly.
    fixed = _fake_response(
        400,
        json.dumps({"error_code": 5102, "email": "a@x.com"}).encode(),
        {"content-type": "application/json"},
    )
    error = compare.compare_response(dj, fixed, ctx, known_body=pin)
    assert error is not None and "PIDASHCONV-881" in error
    # Django changed: loud too.
    other = _fake_response(
        400,
        json.dumps({"error_code": 5102, "email": "b@x.com"}).encode(),
        {"content-type": "application/json"},
    )
    error = compare.compare_response(other, rs, ctx, known_body=pin)
    assert error is not None and "Django body changed" in error


def test_known_body_pin_absent_side_is_exact():
    """ABSENT pins a key one side lacks: both halves stay exact."""
    import json

    from . import compare
    from .session import ABSENT

    def resp(body):
        return _fake_response(
            200, json.dumps(body).encode(), {"content-type": "application/json"}
        )

    ctx = compare.CompareContext()
    dj = resp([{"id": "p1", "name": "Page"}])
    rs = resp([{"id": "p1", "name": "Page", "project_status": "active"}])
    pin = [("0/project_status", "NEWPIDASH-240", ABSENT, "active")]
    assert compare.compare_response(dj, rs, ctx, known_body=pin) is None
    # Unpinned, the extra Rust key fails.
    assert compare.compare_response(dj, rs, ctx) is not None
    # Django starts sending the key: loud.
    error = compare.compare_response(rs, rs, ctx, known_body=pin)
    assert error is not None and "Django body changed" in error
    # Rust drops the key, or sends another value: loud.
    error = compare.compare_response(dj, dj, ctx, known_body=pin)
    assert error is not None and "NEWPIDASH-240" in error
    other = resp([{"id": "p1", "name": "Page", "project_status": "archived"}])
    error = compare.compare_response(dj, other, ctx, known_body=pin)
    assert error is not None and "NEWPIDASH-240" in error
    # The rest of the element still compares.
    renamed = resp([{"id": "p1", "name": "Other", "project_status": "active"}])
    assert compare.compare_response(dj, renamed, ctx, known_body=pin) is not None


def test_known_body_absent_pins_on_array_indices_are_order_free():
    """Several ABSENT pins on one array check the original indices."""
    import json

    from . import compare
    from .session import ABSENT

    def resp(body):
        return _fake_response(
            200, json.dumps(body).encode(), {"content-type": "application/json"}
        )

    ctx = compare.CompareContext()
    dj = resp([0])
    rs = resp([0, "a", "b"])
    pins = [
        ("1", "NEWPIDASH-241", ABSENT, "a"),
        ("2", "NEWPIDASH-241", ABSENT, "b"),
    ]
    assert compare.compare_response(dj, rs, ctx, known_body=pins) is None
    assert compare.compare_response(dj, rs, ctx, known_body=pins[::-1]) is None
    # Every pin still checks its own original entry.
    wrong = resp([0, "a", "c"])
    error = compare.compare_response(dj, wrong, ctx, known_body=pins)
    assert error is not None and "Rust body changed" in error


def test_known_body_absent_deletes_resolve_on_the_original_body():
    """ABSENT deletes resolve against the received body, not the pointer text.

    Negative indices and non-ASCII digit keys name the same entries the
    pin check read; deleting them must not leave one behind or raise.
    """
    import json

    from . import compare
    from .session import ABSENT

    def resp(body):
        return _fake_response(
            200, json.dumps(body).encode(), {"content-type": "application/json"}
        )

    ctx = compare.CompareContext()
    pins = [
        ("-3", "NEWPIDASH-241", ABSENT, "a"),
        ("1", "NEWPIDASH-241", ABSENT, "b"),
        ("-1", "NEWPIDASH-241", ABSENT, "c"),
    ]
    assert compare.compare_response(resp([]), resp(["a", "b", "c"]), ctx, known_body=pins) is None
    assert (
        compare.compare_response(resp([]), resp(["a", "b", "c"]), ctx, known_body=pins[::-1])
        is None
    )
    # An object key spelt with a superscript digit is a key, not an index.
    key_pin = [("\u00b2", "NEWPIDASH-241", ABSENT, 1)]
    assert compare.compare_response(resp({}), resp({"\u00b2": 1}), ctx, known_body=key_pin) is None


def test_body_directives_resolve_on_the_original_body():
    """Aliases and blank paths resolve before any ABSENT entry is deleted.

    Deleting Rust's extra entry first would shift ``1/new`` to index 0
    and report a false regression on a matching pair.
    """
    import json

    from . import compare
    from .session import ABSENT

    def resp(body):
        return _fake_response(
            200, json.dumps(body).encode(), {"content-type": "application/json"}
        )

    ctx = compare.CompareContext()
    dj = resp([{"old": 1, "at": "x"}])
    rs = resp(["extra", {"new": 1, "at": "x"}])
    pins = [("-2", "NEWPIDASH-241", ABSENT, "extra")]
    aliases = [("0/old", "1/new", "NEWPIDASH-241", 1)]
    assert (
        compare.compare_response(dj, rs, ctx, known_body=pins, known_body_aliases=aliases)
        is None
    )
    # An alias still checks its own original entry on each side.
    wrong = resp(["extra", {"new": 2, "at": "x"}])
    error = compare.compare_response(dj, wrong, ctx, known_body=pins, known_body_aliases=aliases)
    assert error is not None and "Rust changed" in error
    # A blank path resolves on the received bodies too: Rust's index 0
    # is the string "extra", so ``0/at`` must not reach the entry the
    # ABSENT delete would shift into its place.
    error = compare.compare_response(
        dj, rs, ctx, known_body=pins, known_body_aliases=aliases, blank_paths=["0/at"]
    )
    assert error is not None and "missing on rust" in error


def test_manifest_pin_sides_differ_by_type():
    """The manifest check uses the comparator's type-strict equality.

    Django ``false`` against Rust ``0`` is a real divergence the
    comparator can tell apart, so a pin for it is not "both sides equal".
    """
    assert not _pin_equal(False, 0)
    assert not _pin_equal(0, 0.0)
    assert _pin_equal("x", "x")


def test_known_body_absent_is_not_a_json_string():
    """A pin of the sentinel's spelling is an ordinary string pin."""
    import json

    from . import compare
    from .session import ABSENT

    def resp(body):
        return _fake_response(
            200, json.dumps(body).encode(), {"content-type": "application/json"}
        )

    ctx = compare.CompareContext()
    text = "<replay-absent>"
    dj = resp({"k": text})
    rs = resp({"k": "other"})
    pin = [("k", "NEWPIDASH-241", text, "other")]
    assert compare.compare_response(dj, rs, ctx, known_body=pin) is None
    # A missing key does not satisfy a string pin.
    error = compare.compare_response(resp({}), rs, ctx, known_body=pin)
    assert error is not None and "Django body changed" in error
    assert not isinstance(ABSENT, str)


def test_known_job_shapes_share_task_and_consume_one_each():
    """Two same-task shape pins each excuse exactly one job per side."""
    from . import compare

    task = "pi_dash.bgtasks.deletion_task.soft_delete_related_objects"

    def job(model, pk, positional):
        args = ["db", model, pk] + ([None] if positional else [])
        return {
            "task": task, "args": args,
            "kwargs": {} if positional else {"using": None},
            "eta": None, "retries": 0, "queue": "celery",
        }

    dj = [job("issue", "i1", False), job("intakeissue", "ii1", False)]
    rs = [job("issue", "i1", True), job("intakeissue", "ii1", True)]
    pins = [
        (task, "PIDASHCONV-913", job("issue", "i1", False),
         job("issue", "i1", True)),
        (task, "PIDASHCONV-913", job("intakeissue", "ii1", False),
         job("intakeissue", "ii1", True)),
    ]
    assert compare.compare_jobs(dj, rs, known_shapes=pins) is None
    # Unpinned, the same pair fails.
    assert compare.compare_jobs(dj, rs) is not None
    # Fix landed on one enqueue (Rust sends the kwarg shape): loud.
    fixed = [job("issue", "i1", False), job("intakeissue", "ii1", True)]
    error = compare.compare_jobs(dj, fixed, known_shapes=pins)
    assert error is not None and "PIDASHCONV-913" in error
    # An extra unpinned job on one side still fails (leftovers compare).
    extra = rs + [job("page", "p1", True)]
    assert compare.compare_jobs(dj, extra, known_shapes=pins) is not None


def test_known_django_extra_jobs_consume_one_each():
    """A one-sided Django pin excuses exactly the Django surplus, nothing else."""
    from . import compare

    task = "pi_dash.bgtasks.deletion_task.soft_delete_related_objects"

    def job(model):
        return {
            "task": task,
            "args": ["db", model, "{row:x}"],
            "kwargs": {"using": None},
            "eta": None,
            "retries": 0,
            "queue": "celery",
        }

    generic = job("gitcodereviewlink")
    legacy = job("githubpullrequestlink")
    dj = [generic, legacy]
    rs = [generic]
    pin = [(task, "NEWPIDASH-229", dict(legacy))]
    # The Django surplus is excused; the shared generic job still compares.
    assert compare.compare_jobs(dj, rs, django_extra=pin) is None
    # Unpinned, the same pair fails.
    assert compare.compare_jobs(dj, rs) is not None
    # Rust emitting the legacy job too leaves a rust-only leftover: loud.
    assert compare.compare_jobs(dj, rs + [legacy], django_extra=pin) is not None
    # Django stopping emitting it breaks the pin loudly.
    error = compare.compare_jobs([generic], rs, django_extra=pin)
    assert error is not None and "NEWPIDASH-229" in error
    # Bytes changed on Django breaks the pin loudly.
    changed = [generic, {**legacy, "args": ["db", "githubpullrequestlink", "other"]}]
    error = compare.compare_jobs(changed, rs, django_extra=pin)
    assert error is not None and "NEWPIDASH-229" in error


def test_known_cell_diff_blanks_exact_and_fails_on_change():
    """Cell pins excuse one cell of matched rows, nothing else."""
    from . import compare
    from . import effects

    pin = [("issues", "PIDASHCONV-882", {"name": "Inbox idea"}, "description_stripped", "", None)]
    dj = {"issues": [{"id": "1", "name": "Inbox idea", "description_stripped": ""}]}
    rs = {"issues": [{"id": "1", "name": "Inbox idea", "description_stripped": None}]}
    dj_norm = compare.normalise_snapshot(
        dj, "django", compare.CompareContext(cell_diffs=pin)
    )
    rs_norm = compare.normalise_snapshot(rs, "rust", compare.CompareContext(cell_diffs=pin))
    assert compare.compare_db(dj_norm, rs_norm) == []
    # Unpinned, the same pair fails.
    assert (
        compare.compare_db(
            compare.normalise_snapshot(dj, "django", compare.CompareContext()),
            compare.normalise_snapshot(rs, "rust", compare.CompareContext()),
        )
        != []
    )
    # Fix landed (Rust stores ''): the pin no longer matches → loud.
    fixed = {"issues": [{"id": "1", "name": "Inbox idea", "description_stripped": ""}]}
    assert (
        compare.compare_db(
            dj_norm,
            compare.normalise_snapshot(fixed, "rust", compare.CompareContext(cell_diffs=pin)),
        )
        != []
    )
    # Other rows are untouched by the pin.
    other = {"issues": [{"id": "2", "name": "Other", "description_stripped": None}]}
    other_norm = compare.normalise_snapshot(
        other, "rust", compare.CompareContext(cell_diffs=pin)
    )
    assert other_norm["issues"][0]["description_stripped"] is None
    assert effects.VOLATILE_PLACEHOLDER in dj_norm["issues"][0].values()


def test_known_cell_diff_fails_when_the_null_side_gets_a_timestamp():
    """A pinned NULL timestamp must stay NULL, not normalise into the blank."""
    from . import compare

    pin = [("runner", "NEWPIDASH-241", {"name": "rp-roff"}, "last_heartbeat_at",
            "<replay-volatile>", None)]
    stamp = "2026-11-29T00:00:00+00:00"
    dj = {"runner": [{"name": "rp-roff", "last_heartbeat_at": stamp}]}
    rs_ok = {"runner": [{"name": "rp-roff", "last_heartbeat_at": None}]}
    rs_bad = {"runner": [{"name": "rp-roff", "last_heartbeat_at": stamp}]}

    def norm(snap, side):
        ctx = compare.CompareContext(
            cell_diffs=pin, timestamp_columns={"runner": ("last_heartbeat_at",)}
        )
        return compare.normalise_snapshot(snap, side, ctx)

    assert compare.compare_db(norm(dj, "django"), norm(rs_ok, "rust")) == []
    assert compare.compare_db(norm(dj, "django"), norm(rs_bad, "rust")) != []
    # Django dropping its stamp is loud too.
    assert compare.compare_db(norm(rs_ok, "django"), norm(rs_ok, "rust")) != []


def test_pins_keep_booleans_apart_from_numbers():
    """A pinned 0 refuses false (and 1 refuses true), in body and cell pins."""
    import json

    from . import compare

    ctx = compare.CompareContext()

    def resp(value):
        return _fake_response(
            201, json.dumps({"assignment_protocol": value}).encode(),
            {"content-type": "application/json"},
        )

    pin = [("assignment_protocol", "NEWPIDASH-241", 0, 0)]
    assert compare.compare_response(resp(0), resp(0), ctx, known_body=pin) is None
    error = compare.compare_response(resp(0), resp(False), ctx, known_body=pin)
    assert error is not None and "Rust body changed" in error
    pin1 = [("assignment_protocol", "NEWPIDASH-241", 1, 1)]
    assert compare.compare_response(resp(True), resp(1), ctx, known_body=pin1) is not None
    cell = [("runner", "NEWPIDASH-241", {"name": "r"}, "flag", 0, 0)]
    dj = compare.normalise_snapshot({"runner": [{"name": "r", "flag": 0}]}, "django",
                                    compare.CompareContext(cell_diffs=cell))
    rs = compare.normalise_snapshot({"runner": [{"name": "r", "flag": False}]}, "rust",
                                    compare.CompareContext(cell_diffs=cell))
    assert compare.compare_db(dj, rs) != []



def test_pins_keep_integers_apart_from_floats():
    """A pinned 0 refuses 0.0 (the daemon decodes it as an integer)."""
    import json

    from . import compare

    ctx = compare.CompareContext()

    def resp(raw: bytes):
        return _fake_response(201, raw, {"content-type": "application/json"})

    pin = [("assignment_protocol", "NEWPIDASH-241", 0, 0)]
    int_body = json.dumps({"assignment_protocol": 0}).encode()
    float_body = b'{"assignment_protocol": 0.0}'
    assert compare.compare_response(resp(int_body), resp(int_body), ctx, known_body=pin) is None
    error = compare.compare_response(resp(int_body), resp(float_body), ctx, known_body=pin)
    assert error is not None and "Rust body changed" in error
    # A float pin still matches a float.
    fpin = [("ratio", "NEWPIDASH-241", 0.5, 0.5)]
    half = b'{"ratio": 0.5}'
    assert compare.compare_response(resp(half), resp(half), ctx, known_body=fpin) is None
    cell = [("runner", "NEWPIDASH-241", {"name": "r"}, "flag", 0, 0)]
    dj = compare.normalise_snapshot({"runner": [{"name": "r", "flag": 0}]}, "django",
                                    compare.CompareContext(cell_diffs=cell))
    rs = compare.normalise_snapshot({"runner": [{"name": "r", "flag": 0.0}]}, "rust",
                                    compare.CompareContext(cell_diffs=cell))
    assert compare.compare_db(dj, rs) != []

def test_body_blank_paths_blank_presence_and_fail_on_missing():
    """Blank paths excuse volatile subtrees but never dropped fields."""
    import json

    from . import compare

    ctx = compare.CompareContext()
    dj = _fake_response(
        200,
        json.dumps({"asset_id": "a", "key": "ws/111-shot.png"}).encode(),
        {"content-type": "application/json"},
    )
    rs = _fake_response(
        200,
        json.dumps({"asset_id": "b", "key": "ws/222-shot.png"}).encode(),
        {"content-type": "application/json"},
    )
    # Unblanked, the ids and keys fail.
    assert compare.compare_response(dj, rs, ctx) is not None
    # Blanked, only the stable leaf compares.
    assert compare.compare_response(dj, rs, ctx, blank_paths=["asset_id", "key"]) is None
    # A path missing on one side fails loudly (never a silent excuse).
    dropped = _fake_response(
        200,
        json.dumps({"asset_id": "b"}).encode(),
        {"content-type": "application/json"},
    )
    error = compare.compare_response(dj, dropped, ctx, blank_paths=["key"])
    assert error is not None and "key" in error and "rust" in error


def test_skip_body_skips_scaffolding_but_enforces_contains():
    """skip_body excuses framework 500 pages, never a different failure."""
    from . import compare

    ctx = compare.CompareContext()
    dj = _fake_response(
        500,
        b"<html><title>AttributeError\n at /api/x</title>...18223...</html>",
        {"content-type": "text/html; charset=utf-8"},
    )
    rs = _fake_response(
        500,
        b'{"error":"Something went wrong please try again later"}',
        {"content-type": "application/json"},
    )
    # Unskipped, content-type + bytes fail.
    assert compare.compare_response(dj, rs, ctx) is not None
    pins = [("<title>AttributeError", "Something went wrong")]
    assert (
        compare.compare_response(dj, rs, ctx, skip_body=True, body_contains=pins)
        is None
    )
    # A side that stops failing the pinned way fails loudly.
    other = _fake_response(
        500,
        b'{"error":"Something went wrong please try again later"}',
        {"content-type": "application/json"},
    )
    error = compare.compare_response(
        other, rs, ctx, skip_body=True, body_contains=pins
    )
    assert error is not None and "Django body lacks" in error
    # Status still compares under the skip.
    ok = _fake_response(200, b"{}", {"content-type": "application/json"})
    error = compare.compare_response(ok, rs, ctx, skip_body=True, body_contains=pins)
    assert error is not None and "status differs" in error


def test_known_status_manifest_requires_body_and_media_type_pins():
    """A status pin without its body or content-type pin is refused.

    compare_response skips the body compare under skip_body and replaces
    the status compare with the pin, so the body_contains pins and the
    known_headers Content-Type pin are all that still check the response.
    """
    import pytest

    from .session import Request

    full = dict(
        known_status=("NEWPIDASH-259", 500, 200),
        known_headers=[("content-type", "NEWPIDASH-259", "text/html", "application/json")],
        skip_body=True,
        body_contains=[("<title>RunnerOfflineError", '"status":"closed"')],
    )
    _check_known_status("ok", Request("POST", "/x/", **full))
    broken = {
        "skip_body": dict(full, skip_body=False),
        "body_contains": dict(full, body_contains=[]),
        "known_headers": dict(full, known_headers=[]),
        "other header only": dict(
            full, known_headers=[("location", "NEWPIDASH-259", None, "/y/")]
        ),
    }
    for name, kwargs in broken.items():
        with pytest.raises(AssertionError):
            _check_known_status(name, Request("POST", "/x/", **kwargs))


def test_known_status_pin_passes_exact_and_fails_on_change():
    """A status pin excuses one documented divergence, never another."""
    from . import compare

    ctx = compare.CompareContext()
    dj = _fake_response(
        500,
        b"<html><title>RunnerOfflineError at /x</title></html>",
        {"content-type": "text/html; charset=utf-8"},
    )
    rs = _fake_response(
        200, b'{"status":"closed"}', {"content-type": "application/json"}
    )
    pins = [("<title>RunnerOfflineError", '"status":"closed"')]
    # Unpinned, the status gap fails.
    error = compare.compare_response(dj, rs, ctx, skip_body=True, body_contains=pins)
    assert error is not None and "status differs" in error
    status = ("NEWPIDASH-259", 500, 200)
    assert (
        compare.compare_response(
            dj, rs, ctx, skip_body=True, body_contains=pins, known_status=status
        )
        is None
    )
    # Django fixed (answers 200 too): the pin fails loudly.
    fixed = _fake_response(
        200, b'{"status":"closed"}', {"content-type": "application/json"}
    )
    error = compare.compare_response(
        fixed, rs, ctx, skip_body=True, body_contains=pins, known_status=status
    )
    assert error is not None and "Django answered 200" in error
    # Rust regressed to a 500: the pin fails loudly.
    broken = _fake_response(
        500, b'{"error":"Something went wrong"}', {"content-type": "application/json"}
    )
    error = compare.compare_response(
        dj, broken, ctx, skip_body=True, body_contains=pins, known_status=status
    )
    assert error is not None and "Rust answered 500" in error


def test_db_jsonb_nested_timestamps_blank_but_null_still_compares():
    """TIMESTAMP_JSON_KEYS apply inside JSONB DB cells (chat_timing)."""
    from . import compare

    ctx = compare.CompareContext()
    dj = {"agent_chat_event": [
        {"id": "a", "payload": {"stage": "x", "recorded_at": "2026-10-11T04:00:00+00:00"}},
    ]}
    rs = {"agent_chat_event": [
        {"id": "a", "payload": {"stage": "x", "recorded_at": "2026-10-11T04:00:01+00:00"}},
    ]}
    dj_norm = compare.normalise_snapshot(dj, "django", ctx)
    rs_norm = compare.normalise_snapshot(rs, "rust", ctx)
    assert compare.compare_db(dj_norm, rs_norm) == []
    # A missing stamp (null vs stamped) still fails.
    rs_null = {"agent_chat_event": [
        {"id": "a", "payload": {"stage": "x", "recorded_at": None}},
    ]}
    rs_null_norm = compare.normalise_snapshot(rs_null, "rust", ctx)
    assert compare.compare_db(dj_norm, rs_null_norm) != []


def test_soft_delete_slug_blanks_epoch_suffix_only():
    """workspaces.slug __epoch suffix blanks; prefix/live/garbage compare."""
    import time

    from . import compare

    now = int(time.time())
    ctx = compare.CompareContext()
    dj = {"workspaces": [
        {"id": "w", "slug": f"rp-wsa__{now - 1}", "name": "Acme Full"},
        {"id": "l", "slug": "replay-ws", "name": "Replay WS"},
    ]}
    rs = {"workspaces": [
        {"id": "w", "slug": f"rp-wsa__{now}", "name": "Acme Full"},
        {"id": "l", "slug": "replay-ws", "name": "Replay WS"},
    ]}
    dj_norm = compare.normalise_snapshot(dj, "django", ctx)
    rs_norm = compare.normalise_snapshot(rs, "rust", ctx)
    assert compare.compare_db(dj_norm, rs_norm) == []
    # The prefix still compares: a backend that deleted the wrong
    # workspace still fails.
    rs_wrong = {"workspaces": [
        {"id": "w", "slug": f"rp-wsb__{now}", "name": "Acme Full"},
        {"id": "l", "slug": "replay-ws", "name": "Replay WS"},
    ]}
    rs_wrong_norm = compare.normalise_snapshot(rs_wrong, "rust", ctx)
    assert compare.compare_db(dj_norm, rs_wrong_norm) != []
    # Live slugs without the suffix compare exactly.
    rs_live = {"workspaces": [
        {"id": "w", "slug": f"rp-wsa__{now}", "name": "Acme Full"},
        {"id": "l", "slug": "replay-other", "name": "Replay WS"},
    ]}
    rs_live_norm = compare.normalise_snapshot(rs_live, "rust", ctx)
    assert compare.compare_db(dj_norm, rs_live_norm) != []
    # An implausible suffix (epoch 0, never a real deletion) stays raw
    # and fails loudly instead of blanking.
    dj_zero = {"workspaces": [
        {"id": "w", "slug": "rp-wsa__0", "name": "Acme Full"},
        {"id": "l", "slug": "replay-ws", "name": "Replay WS"},
    ]}
    dj_zero_norm = compare.normalise_snapshot(dj_zero, "django", ctx)
    assert compare.compare_db(dj_zero_norm, rs_norm) != []
    # A far-future suffix (year 2100, never a real deletion either)
    # likewise stays raw instead of blanking.
    dj_future = {"workspaces": [
        {"id": "w", "slug": "rp-wsa__4102444800", "name": "Acme Full"},
        {"id": "l", "slug": "replay-ws", "name": "Replay WS"},
    ]}
    dj_future_norm = compare.normalise_snapshot(dj_future, "django", ctx)
    assert compare.compare_db(dj_future_norm, rs_norm) != []


def test_fernet_decrypt_round_trip_and_rejects_garbage():
    """License ciphertext decrypts under Django's key schedule only."""
    import base64
    import hashlib

    from cryptography.fernet import Fernet

    from . import effects

    secret = "test-secret-key"
    dk = hashlib.pbkdf2_hmac("sha256", secret.encode(), b"salt", 100000)
    token = Fernet(base64.urlsafe_b64encode(dk)).encrypt(b"fresh").decode()
    assert effects.fernet_decrypt(token, secret) == "fresh"
    # Same plaintext encrypts differently every time (random IV).
    other = Fernet(base64.urlsafe_b64encode(dk)).encrypt(b"fresh").decode()
    assert other != token
    assert effects.fernet_decrypt(other, secret) == "fresh"
    # Garbage, empty, and wrong-key cells stay raw (compare loudly).
    assert effects.fernet_decrypt("old", secret) is None
    assert effects.fernet_decrypt("", secret) is None
    assert effects.fernet_decrypt(token, "wrong-secret") is None
    assert effects.fernet_decrypt(token, "") is None


def test_fernet_direct_decrypts_frozen_hex_cells():
    """Assistant-schedule columns decrypt raw-key ciphertext, hex or str."""
    from cryptography.fernet import Fernet

    from . import compare, effects

    key = Fernet.generate_key().decode()
    token = Fernet(key.encode()).encrypt(b"test-key-123")
    assert effects.fernet_decrypt_direct(token.hex(), [key]) == "test-key-123"
    assert effects.fernet_decrypt_direct(token, [key]) == "test-key-123"
    assert effects.fernet_decrypt_direct(token.hex(), ["bogus"]) is None
    assert effects.fernet_decrypt_direct("deadbeef", [key]) is None
    assert effects.fernet_decrypt_direct(None, [key]) is None
    # End to end through normalise_snapshot: two encryptions of the
    # same secret compare equal with no is_encrypted flag involved.
    other = Fernet(key.encode()).encrypt(b"test-key-123").hex()
    table = "assistant_llmconfig"
    tuned = compare.CompareContext(
        encrypted_columns={table: [("api_key_encrypted", "assistant")]},
        assistant_encryption_keys=key,
    )
    dj = {table: [{"id": "1", "api_key_encrypted": token.hex()}]}
    rs = {table: [{"id": "1", "api_key_encrypted": other}]}
    assert token.hex() != other
    assert (
        compare.compare_db(
            compare.normalise_snapshot(dj, "django", tuned),
            compare.normalise_snapshot(rs, "rust", tuned),
        )
        == []
    )


def test_encrypted_columns_decrypt_flagged_rows_only():
    """Encrypted columns compare decrypted plaintext, nothing else."""
    import base64
    import hashlib

    from cryptography.fernet import Fernet

    from . import compare

    secret = "test-secret-key"
    dk = hashlib.pbkdf2_hmac("sha256", secret.encode(), b"salt", 100000)
    cipher = Fernet(base64.urlsafe_b64encode(dk))
    dj_ct = cipher.encrypt(b"fresh").decode()
    rs_ct = cipher.encrypt(b"fresh").decode()
    assert dj_ct != rs_ct
    table = "instance_configurations"
    tuned = compare.CompareContext(
        encrypted_columns={table: ["value"]}, secret_key=secret
    )
    dj = {table: [{"id": "1", "key": "S", "value": dj_ct, "is_encrypted": True}]}
    rs = {table: [{"id": "1", "key": "S", "value": rs_ct, "is_encrypted": True}]}
    dj_norm = compare.normalise_snapshot(dj, "django", tuned)
    rs_norm = compare.normalise_snapshot(rs, "rust", tuned)
    assert compare.compare_db(dj_norm, rs_norm) == []
    assert dj_norm[table][0]["value"] == "fresh"
    # Unflagged rows still compare raw.
    plain = {table: [{"id": "2", "key": "P", "value": "new", "is_encrypted": False}]}
    assert (
        compare.normalise_snapshot(plain, "django", tuned)[table][0]["value"]
        == "new"
    )
    # A plaintext seed under a true flag stays raw on both sides.
    seed = {table: [{"id": "3", "key": "S", "value": "old", "is_encrypted": True}]}
    assert (
        compare.normalise_snapshot(seed, "django", tuned)[table][0]["value"]
        == "old"
    )


def test_process_logs_time_paths_blank_stamps_but_keep_null():
    """process_logs mongo_log now() stamps blank; null/garbage still fail.

    NEWPIDASH-58: both backends mint their own now (Django
    microseconds, Rust seconds), so the corpus blanks the two stamps
    via payload_time_paths. auth_engine_grant failed req7 without
    the map even though auth_device_lifecycle carried it.
    """
    from datetime import datetime, timezone

    from . import compare

    start = datetime(2026, 11, 6, 18, 26, 15, tzinfo=timezone.utc)
    paths = ["kwargs/mongo_log/created_at", "kwargs/mongo_log/updated_at"]
    dj = {"kwargs": {"mongo_log": {
        "created_at": "2026-11-06T18:26:15.356039+00:00",
        "updated_at": "2026-11-06T18:26:15.356042+00:00",
    }}}
    rs = {"kwargs": {"mongo_log": {
        "created_at": "2026-11-06T18:26:15+00:00",
        "updated_at": "2026-11-06T18:26:15+00:00",
    }}}
    assert compare._blank_time_paths(dj, paths, start) == {
        "kwargs": {"mongo_log": {
            "created_at": effects.VOLATILE_PLACEHOLDER,
            "updated_at": effects.VOLATILE_PLACEHOLDER,
        }},
    }
    assert compare._blank_time_paths(rs, paths, start) == {
        "kwargs": {"mongo_log": {
            "created_at": effects.VOLATILE_PLACEHOLDER,
            "updated_at": effects.VOLATILE_PLACEHOLDER,
        }},
    }
    # A missing stamp (null vs stamped) is left in place and fails.
    assert compare._blank_time_paths(
        {"kwargs": {"mongo_log": {"created_at": None}}}, paths, start
    ) == {"kwargs": {"mongo_log": {"created_at": None}}}
    # Garbage timestamps are left in place and fail loudly.
    assert compare._blank_time_paths(
        {"kwargs": {"mongo_log": {"created_at": "1970-01-01T00:00:00+00:00"}}},
        paths,
        start,
    ) == {"kwargs": {"mongo_log": {"created_at": "1970-01-01T00:00:00+00:00"}}}
    # The engine-grant session carries the map (regression pin).
    by_name = {sess.name: sess for sess in ALL_SESSIONS}
    grant = by_name["auth_engine_grant"].payload_time_paths
    assert grant.get("pi_dash.bgtasks.logger_task.process_logs") == [
        "kwargs/mongo_log/created_at",
        "kwargs/mongo_log/updated_at",
    ]


def test_runner_web_patch_deleted_runner_pins_404():
    """PATCH on a deleted runner pins 404 (lookup precedes validation).

    NEWPIDASH-58 (run 42446993323 req56): the owner-engine-controls
    request PATCHes rdel_id with an invalid pod_dispatch and expected
    400, but Django looks the runner up first and answers 404
    {"error":"not found"} because the runner was deleted earlier in
    the session (the DELETE request above). Rust does the same
    (manage.rs runner_patch calls get_runner before reading the
    body), so 404 is the only correct expectation.
    """
    by_name = {sess.name: sess for sess in ALL_SESSIONS}
    sess = by_name["runner_web_lifecycle"]
    matches = [
        r
        for r in sess.requests
        if r.method == "PATCH"
        and "rdel_id" in r.path
        and r.json == {"pod_dispatch": "sometimes"}
    ]
    assert matches, "no pod_dispatch probe on rdel_id found"
    assert all(r.expect_status == 404 for r in matches)


def test_reasons_shape():
    seen = set()
    for bucket in ("MISSING_FIX", "EXCLUDED", "OWNED_UNCOVERED"):
        entries = getattr(reasons, bucket)
        assert isinstance(entries, dict), f"{bucket} is not a dict"
        for key, reason in entries.items():
            assert isinstance(key, tuple) and len(key) == 2, f"{bucket}: bad key {key!r}"
            shape, method = key
            assert shape.startswith("/"), f"{bucket}: bad shape {shape!r}"
            assert method in effects.WRITE_METHODS, f"{bucket}: bad method {method!r}"
            assert isinstance(reason, str) and reason.strip(), (
                f"{bucket}: empty reason for {key!r}"
            )
            assert key not in seen, f"{key!r} listed in two buckets"
            seen.add(key)
