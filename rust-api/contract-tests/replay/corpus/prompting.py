# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.

"""Corpus: prompting write flows (PIDASHCONV-823).

Built from the ``prompting`` contract suite: test_section_write.py
(workspace/user overrides, version bumps, locked sections, jinja and
variable validation, delete-to-default) and test_preview.py (prompt
rendering per kind, relationships, drafts, scope gates). The seed
reuses the domain's ``Seed`` factories (project, states, issues,
relations, scheduler binding, one admin-only override).
"""

from ..session import Request, Session
from ._csrf import csrf as _csrf
from ._csrf import prime as _prime

_BASE = "/api/workspaces/{ws}/prompt-sections"
_MISSING = "00000000-0000-0000-0000-000000000000"

# DIFF-54 (lean agent workflow, #3403): the issue-run recipes (coding-task,
# review, test) are composed from different sections on each backend, and
# the Rust section files no longer mirror the Django tree, so neither
# side's section list or rendered prompt is an oracle for the other's.
# Those subtrees blank on the requests that return them; every other key
# still compares, and presence pins require the behaviour the request
# exercises (the override just written, the draft being previewed) on
# both sides. The DB, jobs and sinks compare fully. The trade-off: a Rust-
# or Django-only change to a section's text, or to the section order, does
# not fail the replay; the contract suite pins each backend's own section
# order (prompting/test_section_list.py) and the rendered fixtures do the
# Rust text (rust-api/fixtures/prompting/rendered/).
_DIFF54_SECTIONS = [("sections", "DIFF-54")]
_DIFF54_PROMPT = [("prompt", "DIFF-54")]
# DIFF-61 (lean pidash-cli core and This-run block): the scheduler recipe
# keeps its sections, but Rust renders the lean pidash-cli core and a
# leading This-run block, so its prompt is not Django's either. The
# preview's per-render run id lives inside the blanked prompt.
_DIFF61_PROMPT = [("prompt", "DIFF-61")]


# The implementation section's resolved body in a section list (both
# backends render compact JSON, key first, body fourth): the override
# just written, or the default after the delete.
# (Pins render as templates, so the literal brace is doubled once more.)
_IMPLEMENTATION_BODY = (
    '{{{{"key":"implementation","title":"Implementation & validation",'
    '"customizable":"overridable","body":"{}'
)
_DEFAULT_IMPLEMENTATION_START = "## Step 2 — Implementation and validation"


_ADMIN_MARKER = "ADMIN-ONLY-MARKER"


def _user_source(user: str) -> str:
    """The resolved section's `source` for a personal override.

    The prompts UI recognises a personal override by the `user:` prefix,
    so the blanked section list must still label the caller's override
    as theirs. The caller has exactly one personal override (on
    `implementation`), so this label can only come from that row.
    """
    return '"source":"user:' + user + '"'


def _admin_user_list() -> Request:
    """The admin's user-scope list: their seeded override must resolve."""
    return Request(
        "GET", _BASE,
        params={"kind": "coding-task", "scope": "user"},
        route="/api/workspaces/{}/prompt-sections",
        auth="admin", expect_status=200,
        known_body_blanks=_DIFF54_SECTIONS,
        body_contains=(
            _both(_IMPLEMENTATION_BODY.format(_ADMIN_MARKER))
            + _both(_user_source("{admin}"))
        ),
    )


def _both(text: str) -> list:
    """One presence pin that must hold on each side."""
    return [(text, text)]


def _preview(kind: str) -> str:
    return "/api/workspaces/{ws}/prompts/" + kind + "/preview"


def _seed_extras(conn) -> None:
    from _harness.seed import Seed

    with conn.cursor() as cur:
        cur.execute("SELECT id FROM workspaces WHERE slug = 'replay-ws'")
        ws_id = str(cur.fetchone()[0])
        cur.execute("SELECT id FROM workspaces WHERE slug = 'replay-other'")
        other_ws = str(cur.fetchone()[0])
        cur.execute("SELECT id FROM users WHERE email = 'replay-admin@example.com'")
        admin_id = str(cur.fetchone()[0])
    seed = Seed(conn)
    project = seed.project(ws_id)
    with conn.cursor() as cur:
        cur.execute(
            "UPDATE projects SET description = %s WHERE id = %s",
            ("Reject stubs; run two independent review passes.", project),
        )
    todo = seed.state(project, ws_id)
    seed.issue(ws_id, project, name="Prompting plain", state_id=todo)
    handler = seed.issue(ws_id, project, name="Handler", sequence_id=11, state_id=todo)
    blocker = seed.issue(ws_id, project, name="Model layer", sequence_id=12, state_id=todo)
    dependent = seed.issue(ws_id, project, name="Follow-up", sequence_id=13, state_id=todo)
    seed.issue_relation(ws_id, project, handler, blocker)
    seed.issue_relation(ws_id, project, dependent, handler)
    intest = seed.state(project, ws_id, name="In Test", group="test")
    seed.issue(ws_id, project, name="Port the parser", state_id=intest)
    other_project = seed.project(other_ws)
    other_state = seed.state(other_project, other_ws)
    seed.issue(other_ws, other_project, name="Foreign", state_id=other_state)
    sched = seed.scheduler(ws_id)
    seed.scheduler_binding(ws_id, project, sched, admin_id)
    seed.override(ws_id, "implementation", _ADMIN_MARKER, user_id=admin_id)
    conn.commit()


def _setup(world, config) -> dict:
    import psycopg

    with psycopg.connect(config.django_db) as conn, conn.cursor() as cur:
        cur.execute("SELECT id FROM workspaces WHERE slug = 'replay-ws'")
        ws_id = str(cur.fetchone()[0])
        out = {}
        for name, key in (
            ("Prompting plain", "issue"),
            ("Handler", "handler"),
            ("Port the parser", "parser"),
        ):
            cur.execute(
                "SELECT i.id FROM issues i JOIN projects p ON p.id = i.project_id"
                " WHERE p.workspace_id = %s AND i.name = %s",
                (ws_id, name),
            )
            out[key] = str(cur.fetchone()[0])
        cur.execute("SELECT id FROM workspaces WHERE slug = 'replay-other'")
        other_ws = str(cur.fetchone()[0])
        cur.execute(
            "SELECT i.id FROM issues i JOIN projects p ON p.id = i.project_id"
            " WHERE p.workspace_id = %s AND i.name = 'Foreign'",
            (other_ws,),
        )
        out["foreign_issue"] = str(cur.fetchone()[0])
        cur.execute(
            "SELECT b.id, s.slug, p.name, p.identifier FROM scheduler_bindings b"
            " JOIN schedulers s ON s.id = b.scheduler_id"
            " JOIN projects p ON p.id = b.project_id"
            " WHERE b.workspace_id = %s",
            (ws_id,),
        )
        binding, sched_slug, project_name, project_identifier = cur.fetchone()
        out["binding"] = str(binding)
        # The scheduler preview pins its framing to the seeded binding.
        out["sched_slug"] = sched_slug
        out["project_name"] = project_name
        out["project_identifier"] = project_identifier
    return out


SESSIONS = (
    Session(
        name="prompting_lifecycle",
        domain="prompting",
        source="prompting/test_section_write.py, test_preview.py",
        auth_users=("admin", "member", "outsider"),
        seed=_seed_extras,
        setup=_setup,
        setup_keys=(
            "issue", "handler", "parser", "foreign_issue", "binding",
            "sched_slug", "project_name", "project_identifier",
        ),
        requests=(
            # One CSRF prime for the whole session: no login/logout
            # rotates the secret in this flow, and 30+ anonymous
            # primes would trip the 30/min anonymous throttle.
            _prime("p0"),
            # -- section writes: workspace override lifecycle --
            Request(
                "PUT", _BASE + "/implementation",
                route="/api/workspaces/{}/prompt-sections/{}",
                json={"scope": "workspace", "body": "Custom workspace guidance."},
                auth="admin", capture={"ov_ws": "id"}, expect_status=200,
                **_csrf("p0"),
            ),
            Request(
                "GET", _BASE,
                params={"kind": "coding-task", "scope": "workspace"},
                route="/api/workspaces/{}/prompt-sections",
                auth="admin", expect_status=200,
                known_body_blanks=_DIFF54_SECTIONS,
                # The workspace list resolves the workspace override just
                # written (no user overrides at workspace scope).
                body_contains=_both(_IMPLEMENTATION_BODY.format("Custom workspace guidance.")),
                body_lacks=[_ADMIN_MARKER],
            ),
            Request(
                "PUT", _BASE + "/implementation",
                route="/api/workspaces/{}/prompt-sections/{}",
                json={"scope": "workspace", "body": "v1"},
                auth="admin", capture={"ov_v1": "id"}, expect_status=200,
                **_csrf("p0"),
            ),
            Request(
                "PUT", _BASE + "/implementation",
                route="/api/workspaces/{}/prompt-sections/{}",
                json={"scope": "workspace", "body": "v2"},
                auth="admin", capture={"ov_v2": "id"}, expect_status=200,
                **_csrf("p0"),
            ),
            # -- section writes: roles, locked sections, validation --
            Request(
                "PUT", _BASE + "/implementation",
                route="/api/workspaces/{}/prompt-sections/{}",
                json={"scope": "workspace", "body": "nope"},
                auth="member", expect_status=403,
                **_csrf("p0"),
            ),
            Request(
                "PUT", _BASE + "/implementation",
                route="/api/workspaces/{}/prompt-sections/{}",
                json={"scope": "user", "body": "My personal guidance."},
                auth="member", capture={"ov_user": "id"}, expect_status=200,
                **_csrf("p0"),
            ),
            # The member's list resolves their own user override as the
            # implementation body, while the admin's seeded user
            # override stays invisible to them.
            Request(
                "GET", _BASE,
                params={"kind": "coding-task", "scope": "user"},
                route="/api/workspaces/{}/prompt-sections",
                auth="member", expect_status=200,
                known_body_blanks=_DIFF54_SECTIONS,
                body_contains=(
                    _both(_IMPLEMENTATION_BODY.format("My personal guidance."))
                    + _both(_user_source("{member}"))
                ),
                body_lacks=[_ADMIN_MARKER],
            ),
            # The admin's own user override outranks the workspace
            # override (v2) in their user-scope list.
            _admin_user_list(),
            Request(
                "PUT", _BASE + "/pidash-cli",
                route="/api/workspaces/{}/prompt-sections/{}",
                json={"scope": "workspace", "body": "hack the cli docs"},
                auth="admin", expect_status=403,
                **_csrf("p0"),
            ),
            Request(
                "PUT", _BASE + "/pidash-cli",
                route="/api/workspaces/{}/prompt-sections/{}",
                json={"scope": "user", "body": "hack the cli docs"},
                auth="admin", expect_status=403,
                **_csrf("p0"),
            ),
            Request(
                "PUT", _BASE + "/implementation",
                route="/api/workspaces/{}/prompt-sections/{}",
                json={"scope": "workspace", "body": "{{% if x %}}unclosed"},
                auth="admin", expect_status=400,
                # Non-divergence (no issue; cf. the 204 content-type
                # rule): both sides echo their own template engine's
                # diagnostic (Jinja2 vs mini-jinja), which cannot match
                # byte for byte. Status + error code still compare;
                # the suites pin the status only.
                body_blank_paths=["detail"],
                **_csrf("p0"),
            ),
            Request(
                "PUT", _BASE + "/implementation",
                route="/api/workspaces/{}/prompt-sections/{}",
                # Braces doubled: .format() collapses them back to one pair.
                json={"scope": "workspace", "body": "{{{{ totally_unknown }}}}"},
                auth="admin", expect_status=400,
                # Non-divergence, same engine-diagnostic class as above:
                # Jinja2 vs mini-jinja undefined-variable text.
                body_blank_paths=["detail"],
                **_csrf("p0"),
            ),
            Request(
                "PUT", _BASE + "/implementation",
                route="/api/workspaces/{}/prompt-sections/{}",
                json={"scope": "workspace"},
                auth="admin", expect_status=400,
                **_csrf("p0"),
            ),
            Request(
                "PUT", _BASE + "/no-such-section",
                route="/api/workspaces/{}/prompt-sections/{}",
                json={"scope": "workspace", "body": "x"},
                auth="admin", expect_status=404,
                **_csrf("p0"),
            ),
            Request(
                "PUT", _BASE + "/implementation",
                route="/api/workspaces/{}/prompt-sections/{}",
                json={"scope": "workspace", "body": "x"},
                auth="anonymous", expect_status=401,
            ),
            Request(
                "PUT", _BASE + "/implementation",
                route="/api/workspaces/{}/prompt-sections/{}",
                json={"scope": "workspace", "body": "cross-tenant write"},
                auth="outsider", expect_status=403,
                **_csrf("p0"),
            ),
            # -- section delete: revert to default, then 404 --
            Request(
                "DELETE", _BASE + "/implementation",
                params={"scope": "workspace"},
                route="/api/workspaces/{}/prompt-sections/{}",
                auth="admin", expect_status=204,
                **_csrf("p0"),
            ),
            Request(
                "GET", _BASE,
                params={"kind": "coding-task", "scope": "workspace"},
                route="/api/workspaces/{}/prompt-sections",
                auth="admin", expect_status=200,
                known_body_blanks=_DIFF54_SECTIONS,
                # Delete-to-default: the section resolves to its default.
                body_contains=_both(_IMPLEMENTATION_BODY.format(_DEFAULT_IMPLEMENTATION_START)),
                body_lacks=[_ADMIN_MARKER],
            ),
            # ... while the admin's own user override survives the
            # workspace delete and still wins in their user-scope list.
            _admin_user_list(),
            Request(
                "DELETE", _BASE + "/implementation",
                params={"scope": "workspace"},
                route="/api/workspaces/{}/prompt-sections/{}",
                auth="admin", expect_status=404,
                **_csrf("p0"),
            ),
            Request(
                "DELETE", _BASE + "/implementation",
                params={"scope": "workspace"},
                route="/api/workspaces/{}/prompt-sections/{}",
                auth="outsider", expect_status=403,
                **_csrf("p0"),
            ),
            # -- preview renders per kind (prompt blanked; presence pins) --
            Request(
                "POST", _preview("coding-task"),
                route="/api/workspaces/{}/prompts/{}/preview",
                json={"issue_id": "{issue}"},
                auth="admin", expect_status=200,
                known_body_blanks=_DIFF54_PROMPT,
                body_contains=_both("Prompting plain"),
                # The preview renders workspace scope: the admin's own
                # user override must not leak into it.
                body_lacks=[_ADMIN_MARKER],
                **_csrf("p0"),
            ),
            Request(
                "POST", _preview("coding-task"),
                route="/api/workspaces/{}/prompts/{}/preview",
                json={"issue_id": "{handler}"},
                auth="admin", expect_status=200,
                known_body_blanks=_DIFF54_PROMPT,
                # Both relationship directions and the open-blocker
                # warning (prompting/test_preview.py relationships case).
                body_contains=_both("Blocked by (must be done first):")
                + _both("-12: Model layer (Todo)")
                + _both("-12 is still open")
                + _both("Blocking (waiting on this item):")
                + _both("-13: Follow-up"),
                **_csrf("p0"),
            ),
            Request(
                "POST", _preview("review"),
                route="/api/workspaces/{}/prompts/{}/preview",
                json={"issue_id": "{issue}"},
                auth="admin", expect_status=200,
                known_body_blanks=_DIFF54_PROMPT,
                body_contains=_both("Prompting plain")
                # The review recipe, not another kind's.
                + _both("reviewing the work product"),
                **_csrf("p0"),
            ),
            Request(
                "POST", _preview("test"),
                route="/api/workspaces/{}/prompts/{}/preview",
                json={"issue_id": "{parser}"},
                auth="admin", expect_status=200,
                known_body_blanks=_DIFF54_PROMPT,
                # The test recipe: its project block carries the project
                # description, worded per side (DIFF-54).
                body_contains=_both("Port the parser")
                + _both("Reject stubs; run two independent review passes.")
                + [(
                    "Project-level instructions in the description apply to this test pass",
                    "Project-level instructions in the description apply to this test as well",
                )],
                **_csrf("p0"),
            ),
            Request(
                "POST", _preview("scheduler"),
                route="/api/workspaces/{}/prompts/{}/preview",
                json={"binding_id": "{binding}"},
                auth="admin", expect_status=200,
                known_body_blanks=_DIFF61_PROMPT,
                # The shared scheduler-intro framing for the seeded
                # binding (scheduler, purpose, project, run id) plus the
                # task; Rust also opens with its This-run block (DIFF-61).
                body_contains=_both("Scan repo.")
                + _both("woken by a **scheduled job**")
                + _both("- Scheduler: CT18 {sched_slug} (`{sched_slug}`)")
                + _both("- Purpose: contract scheduler")
                + _both("- Project: {project_name} ({project_identifier})")
                + _both("- Run id: ")
                + [("Scheduled-run context:", "- Project: `{project_identifier}`; run id: `")],
                **_csrf("p0"),
            ),
            # -- preview validation --
            Request(
                "POST", _preview("coding-task"),
                route="/api/workspaces/{}/prompts/{}/preview",
                json={},
                auth="admin", expect_status=400,
                **_csrf("p0"),
            ),
            Request(
                "POST", _preview("scheduler"),
                route="/api/workspaces/{}/prompts/{}/preview",
                json={},
                auth="admin", expect_status=400,
                **_csrf("p0"),
            ),
            Request(
                "POST", _preview("coding-task"),
                route="/api/workspaces/{}/prompts/{}/preview",
                json={"issue_id": _MISSING},
                auth="admin", expect_status=404,
                **_csrf("p0"),
            ),
            Request(
                "POST", _preview("coding-task"),
                route="/api/workspaces/{}/prompts/{}/preview",
                json={"issue_id": "{foreign_issue}"},
                auth="admin", expect_status=404,
                **_csrf("p0"),
            ),
            Request(
                "POST", _preview("scheduler"),
                route="/api/workspaces/{}/prompts/{}/preview",
                json={"binding_id": _MISSING},
                auth="admin", expect_status=404,
                **_csrf("p0"),
            ),
            Request(
                "POST", _preview("bogus"),
                route="/api/workspaces/{}/prompts/{}/preview",
                json={"issue_id": "{issue}"},
                auth="admin", expect_status=400,
                **_csrf("p0"),
            ),
            # -- preview gates --
            Request(
                "POST", _preview("coding-task"),
                route="/api/workspaces/{}/prompts/{}/preview",
                json={"issue_id": "{issue}"},
                auth="member", expect_status=403,
                **_csrf("p0"),
            ),
            Request(
                "POST", _preview("coding-task"),
                route="/api/workspaces/{}/prompts/{}/preview",
                json={"issue_id": "{issue}", "scope": "user"},
                auth="member", expect_status=200,
                known_body_blanks=_DIFF54_PROMPT,
                body_contains=_both("My personal guidance."),
                # The member's preview must not render the admin's
                # user override (cross-user leak; the blank hides it).
                body_lacks=[_ADMIN_MARKER],
                **_csrf("p0"),
            ),
            Request(
                "POST", _preview("coding-task"),
                route="/api/workspaces/{}/prompts/{}/preview",
                json={"issue_id": "{issue}"},
                auth="anonymous", expect_status=401,
            ),
            Request(
                "POST", _preview("coding-task"),
                route="/api/workspaces/{}/prompts/{}/preview",
                json={"issue_id": "{issue}"},
                auth="outsider", expect_status=403,
                **_csrf("p0"),
            ),
            # -- preview drafts --
            Request(
                "POST", _preview("coding-task"),
                route="/api/workspaces/{}/prompts/{}/preview",
                json={"issue_id": "{issue}", "section_key": "implementation",
                      "body": "DRAFT-PREVIEW-MARKER"},
                auth="admin", expect_status=200,
                known_body_blanks=_DIFF54_PROMPT,
                body_contains=_both("DRAFT-PREVIEW-MARKER"),
                **_csrf("p0"),
            ),
            Request(
                "POST", _preview("coding-task"),
                route="/api/workspaces/{}/prompts/{}/preview",
                json={"issue_id": "{issue}", "section_key": "pidash-cli",
                      "body": "SHOULD-BE-BLOCKED"},
                auth="admin", expect_status=403,
                **_csrf("p0"),
            ),
            Request(
                "POST", _preview("coding-task"),
                route="/api/workspaces/{}/prompts/{}/preview",
                json={"issue_id": "{issue}", "section_key": "implementation"},
                auth="admin", expect_status=400,
                **_csrf("p0"),
            ),
            Request(
                "POST", _preview("coding-task"),
                route="/api/workspaces/{}/prompts/{}/preview",
                json={"issue_id": "{issue}", "section_key": "scheduler-task",
                      "body": "not part of this kind"},
                auth="admin", expect_status=400,
                **_csrf("p0"),
            ),
        ),
    ),
)
