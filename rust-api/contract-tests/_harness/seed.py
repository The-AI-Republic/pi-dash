"""Raw-SQL row factories for contract suites. No ORM, no Django imports.

``Seed`` tracks created rows so a test can delete exactly what it made;
``Seeder``/``SeedTracker`` are the newer factories (every ``create_*``
registers its row with the tracker so teardown deletes exactly what the
suite created, in reverse order). Column lists mirror the Django models;
if a model gains a NOT NULL column without a database default, the
matching factory must grow a value.

Extend this module; never fork per-domain copies.
"""

from __future__ import annotations

import base64
import hashlib
import json
import random
import secrets
import uuid
from datetime import datetime, timedelta, timezone
from typing import Any

from psycopg.rows import dict_row
from psycopg.types.json import Json

from . import djangocrypto

from .db import insert_row
from .tokens import fingerprint as token_fingerprint
from .tokens import hash_token


def _now():
    return datetime.now(timezone.utc)


def _uid() -> str:
    return str(uuid.uuid4())


def _tag(prefix: str) -> str:
    return f"{prefix}-{uuid.uuid4().hex[:10]}"


PASSWORD = "contract-test-pass-1"


def make_password(password: str = PASSWORD, iterations: int = 600000) -> str:
    """Django-compatible ``pbkdf2_sha256`` hash built with stdlib only."""
    salt = secrets.token_hex(12)[:22]
    digest = hashlib.pbkdf2_hmac("sha256", password.encode(), salt.encode(), iterations)
    return f"pbkdf2_sha256${iterations}${salt}${base64.b64encode(digest).decode()}"


class Seed:
    """Tracks created rows so a test can delete exactly what it made."""

    def __init__(self, conn):
        self.conn = conn
        self._rows: list[tuple[str, str, str]] = []

    def _insert(self, table: str, **cols) -> str:
        row_id = cols.get("id", _uid())
        cols.setdefault("id", row_id)
        # Quote identifiers: columns like states.group are reserved words.
        names = ", ".join(f'"{c}"' for c in cols)
        placeholders = ", ".join(["%s"] * len(cols))
        with self.conn.cursor() as cur:
            cur.execute(
                f"INSERT INTO {table} ({names}) VALUES ({placeholders})",
                list(cols.values()),
            )
        self._rows.append((table, "id", row_id))
        return row_id

    def track(self, table: str, idcol: str, row_id: str) -> str:
        """Track a row the server created (e.g. via the API) for cleanup."""
        self._rows.append((table, idcol, row_id))
        return row_id

    def tracked_ids(self, table: str) -> list[str]:
        """Row ids this Seed inserted or tracked for *table*.

        Lets a domain fixture sweep its own server-created side rows
        (scoped to its workspaces) before :meth:`cleanup` runs.
        """
        return [row_id for t, _, row_id in self._rows if t == table]

    def cleanup(self):
        users = [
            row_id for table, _, row_id in self._rows if table == "users"
        ]
        workspaces = [
            row_id for table, _, row_id in self._rows if table == "workspaces"
        ]
        with self.conn.cursor() as cur:
            # The server mints rows the suite never inserted (device-code
            # rows stamped on approve, APITokens on poll, dev machines and
            # machine tokens on exchange). Sweep those first so the
            # tracked deletes below do not hit foreign keys.
            if users or workspaces:
                cur.execute(
                    "DELETE FROM cli_device_codes WHERE user_id = ANY(%s)"
                    " OR workspace_id = ANY(%s)",
                    (users, workspaces),
                )
                cur.execute(
                    "DELETE FROM api_tokens WHERE user_id = ANY(%s)", (users,)
                )
                cur.execute(
                    "DELETE FROM sessions WHERE user_id = ANY(%s)", (users,)
                )
                cur.execute(
                    "DELETE FROM machine_token WHERE user_id = ANY(%s)"
                    " OR workspace_id = ANY(%s)",
                    (users, workspaces),
                )
                cur.execute(
                    "DELETE FROM engine_credential WHERE user_id = ANY(%s)",
                    (users,),
                )
                # Bound dev machines (runner.dev_machine_id) and live
                # state (runner_live_state.runner_id) reference rows the
                # tracked deletes below remove later; sweep every table
                # keyed on runner (or on issues/runner joins) for owned
                # runners first so neither the dev_machine nor the runner
                # delete can hit foreign keys.
                for table, col in (
                    ("runner_live_state", "runner_id"),
                    ("runner_session", "runner_id"),
                    ("runner_force_refresh", "runner_id"),
                    ("agent_run", "runner_id"),
                    ("agent_run", "pinned_runner_id"),
                    ("agent_chat_session", "runner_id"),
                    ("issues", "assigned_runner_id"),
                ):
                    cur.execute(
                        f"DELETE FROM {table} WHERE {col} IN "
                        "(SELECT id FROM runner WHERE owner_id = ANY(%s))",
                        (users,),
                    )
                cur.execute(
                    "DELETE FROM runner WHERE owner_id = ANY(%s)", (users,)
                )
                cur.execute(
                    "DELETE FROM dev_machine WHERE owner_id = ANY(%s)",
                    (users,),
                )
            # Domain rows the server (or the suite via the API) may have
            # created without Seed tracking them: views POSTed then
            # soft-deleted via the API still carry the workspace FK, as do
            # favorites and modules. Sweep them so the tracked deletes
            # below never hit foreign keys. (Projects/members stay
            # tracked-only: other suites hang pods/runners off them.)
            if workspaces:
                cur.execute(
                    "DELETE FROM module_user_properties"
                    " WHERE workspace_id = ANY(%s)",
                    (workspaces,),
                )
                cur.execute(
                    "DELETE FROM module_links WHERE workspace_id = ANY(%s)",
                    (workspaces,),
                )
                cur.execute(
                    "DELETE FROM module_issues WHERE workspace_id = ANY(%s)",
                    (workspaces,),
                )
                cur.execute(
                    "DELETE FROM module_members WHERE workspace_id = ANY(%s)",
                    (workspaces,),
                )
                cur.execute(
                    "DELETE FROM modules WHERE workspace_id = ANY(%s)",
                    (workspaces,),
                )
                # Cycles the suite POSTs through the API (e.g. the DST
                # create cases) are untracked and hold the project FK.
                cur.execute(
                    "DELETE FROM cycle_user_properties"
                    " WHERE workspace_id = ANY(%s)",
                    (workspaces,),
                )
                cur.execute(
                    "DELETE FROM cycle_issues WHERE workspace_id = ANY(%s)",
                    (workspaces,),
                )
                cur.execute(
                    "DELETE FROM draft_issue_cycles WHERE workspace_id = ANY(%s)",
                    (workspaces,),
                )
                cur.execute(
                    "DELETE FROM cycles WHERE workspace_id = ANY(%s)",
                    (workspaces,),
                )
                cur.execute(
                    "DELETE FROM user_favorites WHERE workspace_id = ANY(%s)",
                    (workspaces,),
                )
                cur.execute(
                    "DELETE FROM user_recent_visits WHERE workspace_id = ANY(%s)",
                    (workspaces,),
                )
                # A worker next to the backend (Celery on Django, pidash-api
                # worker on Rust) lands activity/subscriber/notification rows
                # for the suite's own writes after the suite ran. Their
                # issue FKs are non-cascading (IssueActivity is DO_NOTHING),
                # so they must go before DELETE FROM issues or teardown
                # fails with an issue_activities FK violation. Leaf tables
                # first: activities reference issue_comments too.
                cur.execute(
                    "DELETE FROM issue_activities WHERE issue_id IN "
                    "(SELECT id FROM issues WHERE workspace_id = ANY(%s))",
                    (workspaces,),
                )
                cur.execute(
                    "DELETE FROM issue_mentions WHERE issue_id IN "
                    "(SELECT id FROM issues WHERE workspace_id = ANY(%s))",
                    (workspaces,),
                )
                cur.execute(
                    "DELETE FROM issue_subscribers WHERE issue_id IN "
                    "(SELECT id FROM issues WHERE workspace_id = ANY(%s))",
                    (workspaces,),
                )
                cur.execute(
                    "DELETE FROM intake_issues WHERE issue_id IN "
                    "(SELECT id FROM issues WHERE workspace_id = ANY(%s))",
                    (workspaces,),
                )
                cur.execute(
                    "DELETE FROM notifications WHERE workspace_id = ANY(%s)",
                    (workspaces,),
                )
                cur.execute(
                    "DELETE FROM issue_comments WHERE workspace_id = ANY(%s)",
                    (workspaces,),
                )
                cur.execute(
                    "DELETE FROM issue_assignees WHERE workspace_id = ANY(%s)",
                    (workspaces,),
                )
                cur.execute(
                    "DELETE FROM issue_labels WHERE workspace_id = ANY(%s)",
                    (workspaces,),
                )
                cur.execute(
                    "DELETE FROM issues WHERE workspace_id = ANY(%s)",
                    (workspaces,),
                )
                cur.execute(
                    "DELETE FROM issue_views WHERE workspace_id = ANY(%s)",
                    (workspaces,),
                )
            for table, idcol, row_id in reversed(self._rows):
                if table == "sessions":
                    # Forged sessions may already be flushed server-side.
                    cur.execute(
                        "DELETE FROM sessions WHERE session_key = %s",
                        (row_id,),
                    )
                    continue
                cur.execute(
                    f"DELETE FROM {table} WHERE {idcol} = %s", (row_id,)
                )
        self._rows.clear()

    # -- identity ------------------------------------------------------
    def user(self, *, email=None, password="contract-pw-80", suffix=None,
             user_timezone="UTC"):
        sfx = suffix or uuid.uuid4().hex[:8]
        email = email or f"ct80-{sfx}@example.com"
        return {
            "id": self._insert(
                "users",
                password=password,
                username=f"ct80-{sfx}",
                email=email,
                first_name="Contract",
                last_name="Test",
                avatar="",
                date_joined=_now(),
                created_at=_now(),
                updated_at=_now(),
                last_location="",
                created_location="",
                is_superuser=False,
                is_managed=False,
                is_password_expired=False,
                is_active=True,
                is_staff=False,
                is_email_verified=True,
                is_password_autoset=False,
                token=uuid.uuid4().hex,
                user_timezone=user_timezone,
                last_login_ip="127.0.0.1",
                last_logout_ip="",
                last_login_medium="",
                last_login_uagent="contract-tests",
                is_bot=False,
                display_name=f"Contract {sfx}",
                is_email_valid=True,
                is_password_reset_required=False,
            ),
            "email": email,
            "password": password,
        }

    def workspace(self, owner_id, *, slug=None, name=None):
        slug = slug or _tag("ct80ws")
        return {
            "id": self._insert(
                "workspaces",
                name=name or f"CT80 {slug}",
                slug=slug,
                owner_id=owner_id,
                timezone="UTC",
                background_color="#4A90D9",
                created_at=_now(),
                updated_at=_now(),
            ),
            "slug": slug,
        }

    def member(self, workspace_id, user_id, *, role=20, active=True):
        return self._insert(
            "workspace_members",
            role=role,
            member_id=user_id,
            workspace_id=workspace_id,
            view_props="{}",
            default_props="{}",
            issue_props="{}",
            is_active=active,
            explored_features="{}",
            getting_started_checklist="{}",
            tips="{}",
            created_at=_now(),
            updated_at=_now(),
        )

    def tenant(self, *, role=20):
        """One user + one workspace + active membership. Returns dict."""
        u = self.user()
        w = self.workspace(u["id"])
        self.member(w["id"], u["id"], role=role)
        return {"user": u, "workspace": w}

    # -- tokens / sessions ----------------------------------------------
    def api_token(self, user_id, workspace_id=None, *, active=True,
                  description="", prefix="pi_dash_api_"):
        raw = prefix + uuid.uuid4().hex
        self._insert(
            "api_tokens",
            token=raw,
            label=f"ct80 {uuid.uuid4().hex[:6]}",
            user_type=0,
            user_id=user_id,
            workspace_id=workspace_id,
            description=description,
            is_active=active,
            is_service=False,
            allowed_rate_limit="60/min",
            created_at=_now(),
            updated_at=_now(),
        )
        return raw

    def session_cookie(self, user_id, password, secret,
                       cookie_name="session-id"):
        key = "".join(
            secrets.choice("abcdefghijklmnopqrstuvwxyz0123456789")
            for _ in range(32)
        )
        payload = djangocrypto.login_session_cookie(user_id, password, secret)
        expire = datetime.now(timezone.utc) + timedelta(days=7)
        with self.conn.cursor() as cur:
            cur.execute(
                "INSERT INTO sessions (session_key, session_data, expire_date,"
                " user_id) VALUES (%s, %s, %s, %s)",
                (key, payload, expire, str(user_id)),
            )
        self._rows.append(("sessions", "session_key", key))
        return {cookie_name: key}

    def machine_token(self, user_id, workspace_id, dev_machine_id,
                      secret, *, host_label="ct80-host", raw=None,
                      expires_in_days=60, revoked_at=None):
        raw = raw or ("mt_" + secrets.token_urlsafe(32))
        if expires_in_days is None:
            expires_at = None
        else:
            expires_at = _now() + timedelta(days=expires_in_days)
        self._insert(
            "machine_token",
            user_id=user_id,
            workspace_id=workspace_id,
            dev_machine_id=dev_machine_id,
            host_label=host_label,
            token_hash=djangocrypto.machine_token_hash(raw, secret),
            token_fingerprint=djangocrypto.machine_token_fingerprint(raw),
            label=f"machine: {host_label[:96]}",
            is_service=True,
            created_at=_now(),
            expires_at=expires_at,
            revoked_at=revoked_at,
            last_used_at=None,
        )
        return raw

    def engine_credential(self, user_id, dev_machine_id, secret,
                          *, expires_in_days=14, revoked_at=None,
                          revoked_reason=""):
        """Seed an engine credential row (hash via stdlib HMAC)."""
        raw = "ec_" + secrets.token_urlsafe(32)
        token_hash = hash_token(raw, secret)
        expires_at = _now() + timedelta(days=expires_in_days)
        self._insert(
            "engine_credential",
            user_id=user_id,
            dev_machine_id=dev_machine_id,
            token_hash=token_hash,
            fingerprint=token_fingerprint(raw),
            created_at=_now(),
            expires_at=expires_at,
            last_used_at=None,
            revoked_at=revoked_at,
            revoked_reason=revoked_reason,
        )
        return raw

    # -- device codes ----------------------------------------------------
    def device_code(self, *, device_code=None, user_code=None, user_id=None,
                    workspace_id=None, approved=False, denied=False,
                    consumed=False, expires_in_seconds=600,
                    scope="cli", dev_machine_id=None,
                    interactive_approval=False, api_token_id=None):
        device_code = device_code or secrets.token_urlsafe(32)[:48]
        user_code = user_code or (
            "".join(secrets.choice("BCDFGHJKLMNPQRSTVWXZ23456789")
                    for _ in range(8))[:4]
            + "-"
            + "".join(secrets.choice("BCDFGHJKLMNPQRSTVWXZ23456789")
                      for _ in range(8))[:4]
        )
        expire = datetime.now(timezone.utc) + timedelta(
            seconds=expires_in_seconds
        )
        self._insert(
            "cli_device_codes",
            device_code=device_code,
            user_code=user_code,
            user_id=user_id,
            workspace_id=workspace_id,
            approved=approved,
            denied=denied,
            consumed=consumed,
            expires_at=expire,
            created_at=_now(),
            updated_at=_now(),
            scope=scope,
            dev_machine_id=dev_machine_id,
            interactive_approval=interactive_approval,
            api_token_id=api_token_id,
        )
        return {"device_code": device_code, "user_code": user_code}

    # -- runner chain ------------------------------------------------------
    def project(self, workspace_id, *, identifier=None):
        identifier = identifier or _tag("CT80")[:12].upper()
        return self._insert(
            "projects",
            name=f"CT80 {identifier}",
            description="",
            context="",
            network=0,
            identifier=identifier,
            workspace_id=workspace_id,
            cycle_view=False,
            module_view=False,
            issue_views_view=False,
            page_view=False,
            intake_view=False,
            archive_in=30,
            close_in=30,
            logo_props="{}",
            is_time_tracking_enabled=False,
            is_issue_type_enabled=False,
            guest_view_all_features=False,
            timezone="UTC",
            members_can_edit_states=False,
            repo_url="",
            base_branch="",
            agent_default_interval_seconds=0,
            agent_default_max_ticks=0,
            agent_ticking_enabled=False,
            is_default=False,
            agent_review_default_interval_seconds=0,
            default_agent_executor="",
            dedicated_runner_lost_action="fail_to_backlog",
            agent_test_default_interval_seconds=0,
            default_work_type="software",
            created_at=_now(),
            updated_at=_now(),
        )

    def pod(self, workspace_id, project_id):
        return self._insert(
            "pod",
            name=f"ct80-pod-{uuid.uuid4().hex[:6]}",
            description="",
            is_default=True,
            workspace_id=workspace_id,
            project_id=project_id,
            created_at=_now(),
            updated_at=_now(),
        )

    def dev_machine(self, owner_id, *, host_label="ct80-host",
                    engine_sign_in_state="never",
                    engine_credential_expires_at=None,
                    engine_auto_pause_reason="", revoked_at=None):
        return self._insert(
            "dev_machine",
            host_label=host_label,
            label=host_label[:128],
            visibility=0,
            owner_id=owner_id,
            provisioning="manual",
            created_at=_now(),
            updated_at=_now(),
            engine_paused_by_owner=False,
            engine_auto_pause_reason=engine_auto_pause_reason,
            engine_team_runs=False,
            engine_sign_in_state=engine_sign_in_state,
            engine_credential_expires_at=engine_credential_expires_at,
            engine_state="{}",
            engine_state_reported_at=None,
            merged_into_id=None,
            merge_result="{}",
            revoked_at=revoked_at,
            last_seen_at=None,
        )

    def runner(self, owner_id, workspace_id, pod_id, *, name=None,
               dev_machine_id=None):
        return self._insert(
            "runner",
            name=name or f"ct80-runner-{uuid.uuid4().hex[:6]}",
            host_label="",
            refresh_token_hash="",
            refresh_token_fingerprint="",
            refresh_token_generation=0,
            previous_refresh_token_hash="",
            access_token_signing_key_version=1,
            enrollment_token_hash="",
            enrollment_token_fingerprint="",
            revoked_reason="",
            dev_metadata="{}",
            provisioning="manual",
            capabilities="[]",
            status="offline",
            os="",
            arch="",
            runner_version="",
            protocol_version=1,
            owner_id=owner_id,
            workspace_id=workspace_id,
            pod_id=pod_id,
            dev_machine_id=dev_machine_id,
            visibility=0,
            created_at=_now(),
            updated_at=_now(),
        )

    # -- app views + search (PIDASHCONV-87) -------------------------------
    def project_member(self, project_id, workspace_id, user_id, *, role=20,
                       active=True):
        """Project membership row. Roles mirror ROLE: 20 admin, 15 member,
        5 guest."""
        return self._insert(
            "project_members",
            role=role,
            member_id=user_id,
            project_id=project_id,
            workspace_id=workspace_id,
            view_props="{}",
            default_props="{}",
            sort_order=65535,
            preferences="{}",
            is_active=active,
            created_at=_now(),
            updated_at=_now(),
        )

    def issue_view(self, workspace_id, owner_id, *, project_id=None,
                   name=None, access=1, locked=False):
        """An IssueView row. created_by_id mirrors owned_by_id the way
        API-created rows look (crum stamps the request user)."""
        return self._insert(
            "issue_views",
            name=name or f"CT87 view {uuid.uuid4().hex[:6]}",
            description="",
            query="{}",
            filters="{}",
            display_filters="{}",
            display_properties="{}",
            logo_props="{}",
            rich_filters="{}",
            access=access,
            sort_order=65535,
            is_locked=locked,
            owned_by_id=owner_id,
            created_by_id=owner_id,
            workspace_id=workspace_id,
            project_id=project_id,
            created_at=_now(),
            updated_at=_now(),
        )

    def issue(self, workspace_id, project_id, *, name=None,
              description="", sequence_id=None, state_id=None,
              completed_at=None, archived_at=None):
        """A minimal issue row with FTS-visible text columns set."""
        cols = dict(
            name=name or f"CT87 issue {uuid.uuid4().hex[:6]}",
            description_json="{}",
            description_html=f"<p>{description}</p>" if description else "<p></p>",
            description_stripped=description or None,
            priority="none",
            sequence_id=sequence_id if sequence_id is not None else 1,
            state_id=state_id,
            project_id=project_id,
            workspace_id=workspace_id,
            sort_order=65535,
            is_draft=False,
            git_work_branch="",
            workpad="",
            complexity_score=0,
            created_at=_now(),
            updated_at=_now(),
        )
        if completed_at is not None:
            cols["completed_at"] = completed_at
        if archived_at is not None:
            cols["archived_at"] = archived_at
        return self._insert("issues", **cols)

    def favorite_view(self, workspace_id, user_id, view_id, *,
                      project_id=None):
        """A UserFavorite row pointing at a view (entity_type='view')."""
        return self._insert(
            "user_favorites",
            entity_type="view",
            entity_identifier=view_id,
            user_id=user_id,
            workspace_id=workspace_id,
            project_id=project_id,
            is_folder=False,
            sequence=65535,
            created_at=_now(),
            updated_at=_now(),
        )

    def issue_comment(self, workspace_id, project_id, issue_id, *,
                      text="contract comment", actor_id=None):
        return self._insert(
            "issue_comments",
            comment_stripped=text,
            comment_json="{}",
            comment_html=f"<p>{text}</p>",
            attachments="{}",
            labels="{}",
            access="EXTERNAL",
            issue_id=issue_id,
            project_id=project_id,
            workspace_id=workspace_id,
            actor_id=actor_id,
            speaker_type="human",
            speaker_label="",
            created_at=_now(),
            updated_at=_now(),
        )

    # -- states ----------------------------------------------------------
    def state(self, project_id, workspace_id, *, name="Todo",
              group="unstarted"):
        return self._insert(
            "states",
            name=name,
            description="",
            color="#4A90D9",
            slug="",
            project_id=project_id,
            workspace_id=workspace_id,
            sequence=65535,
            group=group,
            default=False,
            is_triage=False,
            created_at=_now(),
            updated_at=_now(),
        )

    def issue_relation(self, workspace_id, project_id, issue_id,
                       related_issue_id, *, relation_type="blocked_by"):
        return self._insert(
            "issue_relations",
            issue_id=issue_id,
            related_issue_id=related_issue_id,
            relation_type=relation_type,
            project_id=project_id,
            workspace_id=workspace_id,
            created_at=_now(),
            updated_at=_now(),
        )

    # -- prompting + scheduler (PIDASHCONV-18, D-04) -----------------------
    def override(self, workspace_id, section_key, body, *, user_id=None,
                 active=True, version=1, needs_attention=False,
                 updated_by_id=None):
        """A prompt_section_override row. user_id None = workspace-level."""
        return self._insert(
            "prompt_section_override",
            workspace_id=workspace_id,
            user_id=user_id,
            section_key=section_key,
            body=body,
            is_active=active,
            version=version,
            needs_attention=needs_attention,
            updated_by_id=updated_by_id,
            created_at=_now(),
            updated_at=_now(),
        )

    def scheduler(self, workspace_id, *, slug=None, prompt="Scan repo.",
                  source="builtin"):
        slug = slug or _tag("ct18sched")
        return self._insert(
            "schedulers",
            workspace_id=workspace_id,
            slug=slug,
            name=f"CT18 {slug}",
            description="contract scheduler",
            prompt=prompt,
            source=source,
            is_enabled=True,
            color="#3b82f6",
            created_at=_now(),
            updated_at=_now(),
        )

    def scheduler_binding(self, workspace_id, project_id, scheduler_id,
                          actor_id, *, dtstart=None):
        return self._insert(
            "scheduler_bindings",
            workspace_id=workspace_id,
            project_id=project_id,
            scheduler_id=scheduler_id,
            actor_id=actor_id,
            dtstart=dtstart or _now(),
            tzid="UTC",
            rrule="",
            rdates="[]",
            exdates="[]",
            extra_context="",
            enabled=True,
            last_error="",
            outcome_mode="create_issue",
            created_at=_now(),
            updated_at=_now(),
        )

    # -- modules (PIDASHCONV-86, D-28) ------------------------------------
    def module(self, workspace_id, project_id, *, name=None,
               status="planned", archived_at=None, sort_order=65535):
        """A minimal modules row."""
        return self._insert(
            "modules",
            name=name or f"CT86 module {uuid.uuid4().hex[:6]}",
            description="",
            view_props="{}",
            sort_order=sort_order,
            status=status,
            logo_props="{}",
            archived_at=archived_at,
            project_id=project_id,
            workspace_id=workspace_id,
            created_at=_now(),
            updated_at=_now(),
        )

    def module_member(self, workspace_id, project_id, module_id, member_id):
        return self._insert(
            "module_members",
            module_id=module_id,
            member_id=member_id,
            project_id=project_id,
            workspace_id=workspace_id,
            created_at=_now(),
            updated_at=_now(),
        )

    def module_issue(self, workspace_id, project_id, module_id, issue_id,
                     *, created_at=None):
        return self._insert(
            "module_issues",
            module_id=module_id,
            issue_id=issue_id,
            project_id=project_id,
            workspace_id=workspace_id,
            created_at=created_at or _now(),
            updated_at=created_at or _now(),
        )

    def label(self, workspace_id, project_id, *, name=None):
        """A minimal labels row (project-scoped)."""
        return self._insert(
            "labels",
            name=name or f"CT1199 label {uuid.uuid4().hex[:6]}",
            description="",
            color="#ffffff",
            sort_order=65535,
            project_id=project_id,
            workspace_id=workspace_id,
            created_at=_now(),
            updated_at=_now(),
        )

    def issue_assignee(self, workspace_id, project_id, issue_id, assignee_id,
                       *, created_at=None):
        """A link row in ``issue_assignees`` (Django ``IssueAssignee``)."""
        return self._insert(
            "issue_assignees",
            assignee_id=assignee_id,
            issue_id=issue_id,
            project_id=project_id,
            workspace_id=workspace_id,
            created_at=created_at or _now(),
            updated_at=created_at or _now(),
        )

    def issue_label(self, workspace_id, project_id, issue_id, label_id,
                    *, created_at=None):
        """A link row in ``issue_labels`` (Django ``IssueLabel``)."""
        return self._insert(
            "issue_labels",
            label_id=label_id,
            issue_id=issue_id,
            project_id=project_id,
            workspace_id=workspace_id,
            created_at=created_at or _now(),
            updated_at=created_at or _now(),
        )

    def module_link(self, workspace_id, project_id, module_id, *, title="Docs",
                    url=None):
        return self._insert(
            "module_links",
            title=title,
            url=url or f"http://example.com/{uuid.uuid4().hex[:8]}",
            metadata="{}",
            module_id=module_id,
            project_id=project_id,
            workspace_id=workspace_id,
            created_at=_now(),
            updated_at=_now(),
        )

    def favorite_module(self, workspace_id, project_id, user_id, module_id):
        """A UserFavorite row pointing at a module (entity_type='module')."""
        return self._insert(
            "user_favorites",
            entity_type="module",
            entity_identifier=module_id,
            user_id=user_id,
            workspace_id=workspace_id,
            project_id=project_id,
            is_folder=False,
            sequence=65535,
            created_at=_now(),
            updated_at=_now(),
        )

    def module_user_properties(self, workspace_id, project_id, module_id,
                               user_id):
        return self._insert(
            "module_user_properties",
            filters='{"priority": null}',
            display_filters="{}",
            display_properties="{}",
            rich_filters="{}",
            module_id=module_id,
            project_id=project_id,
            user_id=user_id,
            workspace_id=workspace_id,
            created_at=_now(),
            updated_at=_now(),
        )


"""Organisation seeding: users, workspaces, memberships, projects.

Column lists mirror the Django schema (``users``, ``workspaces``,
``workspace_members``, ``projects``, ``project_members``). Rows are inserted
with raw SQL, which bypasses model ``post_save`` signals by design: no
builtin schedulers are seeded and no default pod is created, so each test
sees exactly the rows it inserted.

Roles: ADMIN=20, MEMBER=15, GUEST=5.
"""

ADMIN = 20
MEMBER = 15
GUEST = 5


def ensure_setup_done(conn) -> None:
    """Upsert the ``instances`` row with ``is_setup_done=True``.

    Auth endpoints refuse with ``INSTANCE_NOT_CONFIGURED`` until setup is
    done; every auth suite ensures it per test so one suite's
    not-configured case cannot leak into the next test.
    """
    with conn.cursor() as cur:
        cur.execute("SELECT id FROM instances LIMIT 1")
        if cur.fetchone() is None:
            now = now_iso()
            cur.execute(
                """INSERT INTO instances (id, created_at, updated_at,
                    instance_name, instance_id, current_version, domain,
                    last_checked_at, is_telemetry_enabled, is_support_required,
                    is_setup_done, is_signup_screen_visited, is_verified,
                    is_test, is_current_version_deprecated, edition)
                VALUES (%s,%s,%s,'contract-tests',%s,'1.0.0',
                    'http://localhost',%s,true,true,true,false,false,false,
                    false,'PI_DASH_COMMUNITY')""",
                (new_id(), now, now, new_id(), now),
            )
        else:
            cur.execute("UPDATE instances SET is_setup_done = true")


def now_iso() -> str:
    return datetime.now(timezone.utc).isoformat()


def new_id() -> str:
    return str(uuid.uuid4())


def create_user(conn, *, email: str, username: str, password_field: str) -> dict:
    uid = new_id()
    now = now_iso()
    conn.execute(
        """INSERT INTO users (id, password, username, first_name, last_name,
            avatar, date_joined, created_at, updated_at, last_location,
            created_location, is_superuser, is_managed, is_password_expired,
            is_active, is_staff, is_email_verified, is_password_autoset, token,
            user_timezone, last_login_ip, last_logout_ip, last_login_medium,
            last_login_uagent, is_bot, display_name, is_email_valid,
            is_password_reset_required, email)
        VALUES (%s,%s,%s,'First','Last','',%s,%s,%s,'','',false,false,false,
            true,false,false,false,'tok','UTC','','','','ua',false,
            'Display','t',false,%s)""",
        (uid, password_field, username, now, now, now, email),
    )
    return {"id": uid, "email": email, "password_field": password_field}


def create_workspace(conn, *, slug: str, name: str, owner_id: str) -> dict:
    wid = new_id()
    now = now_iso()
    conn.execute(
        """INSERT INTO workspaces (id, name, slug, owner_id, timezone,
            background_color, created_at, updated_at)
        VALUES (%s,%s,%s,%s,'UTC','#ffffff',%s,%s)""",
        (wid, name, slug, owner_id, now, now),
    )
    return {"id": wid, "slug": slug}


def add_workspace_member(
    conn, *, workspace_id: str, user_id: str, role: int, active: bool = True
) -> str:
    mid = new_id()
    now = now_iso()
    conn.execute(
        """INSERT INTO workspace_members (id, role, member_id, workspace_id,
            view_props, default_props, issue_props, is_active,
            explored_features, getting_started_checklist, tips,
            created_at, updated_at)
        VALUES (%s,%s,%s,%s,'{}','{}','{}',%s,'{}','{}','{}',%s,%s)""",
        (mid, role, user_id, workspace_id, active, now, now),
    )
    return mid


def create_project(
    conn, *, workspace_id: str, identifier: str, name: str, created_by_id: str
) -> dict:
    pid = new_id()
    now = now_iso()
    # default_work_type: Project.save() writes "general" for a project
    # with no repo_url (and "software" with one); this seed has none.
    conn.execute(
        """INSERT INTO projects (id, name, description, context, network, identifier,
            workspace_id, cycle_view, module_view, issue_views_view, page_view,
            intake_view, archive_in, close_in, logo_props,
            is_time_tracking_enabled, is_issue_type_enabled,
            guest_view_all_features, timezone, members_can_edit_states,
            repo_url, base_branch, agent_default_interval_seconds,
            agent_default_max_ticks, agent_ticking_enabled, is_default,
            agent_review_default_interval_seconds, default_agent_executor,
            dedicated_runner_lost_action,
            agent_test_default_interval_seconds, created_at, updated_at,
            created_by_id, default_work_type)
        VALUES (%s,%s,'Seeded for contract tests','',1,%s,%s,
            true,true,true,true,true,30,30,'{}',
            true,true,false,'UTC',true,'','main',60,10,true,false,
            60,'local_runner','fail_to_backlog',60,%s,%s,%s,'general')""",
        (pid, name, identifier, workspace_id, now, now, created_by_id),
    )
    return {"id": pid, "identifier": identifier}


def create_api_token(conn, *, user_id: str, workspace_id: str | None = None) -> str:
    """Insert an ``api_tokens`` row; return the raw ``X-Api-Key`` value.

    api-v1 (``pi_dash.api``) authenticates only via ``APIKeyAuthentication``,
    so contract suites for those endpoints auth with per-user tokens rather
    than session cookies.
    """
    tok = "pi_dash_api_" + uuid.uuid4().hex
    now = now_iso()
    conn.execute(
        """INSERT INTO api_tokens (id, token, label, description, is_active,
            user_type, user_id, workspace_id, is_service, allowed_rate_limit,
            created_at, updated_at)
        VALUES (%s,%s,'contract-test','seeded for contract tests',true,
            0,%s,%s,false,'100000/min',%s,%s)""",
        (new_id(), tok, user_id, workspace_id, now, now),
    )
    return tok


def add_project_member(
    conn,
    *,
    project_id: str,
    workspace_id: str,
    user_id: str,
    role: int,
    active: bool = True,
) -> str:
    mid = new_id()
    now = now_iso()
    conn.execute(
        """INSERT INTO project_members (id, role, project_id, workspace_id,
            member_id, view_props, default_props, sort_order, preferences,
            is_active, created_at, updated_at)
        VALUES (%s,%s,%s,%s,%s,'{}','{}',65535,'{}',%s,%s,%s)""",
        (mid, role, project_id, workspace_id, user_id, active, now, now),
    )
    return mid
class SeedTracker:
    """Remembers (table, id) pairs in creation order for teardown."""

    def __init__(self, db):
        self.db = db
        self.rows: list[tuple[str, str]] = []

    def add(self, table: str, row_id: str):
        self.rows.append((table, row_id))

    # Rows Django creates as side effects of the black-box flow (never seeded,
    # so never tracked): signing a user in through /auth/sign-in/ creates
    # their profile row, which FK-blocks the tracked user delete. Purge them
    # first so teardown leaves zero orphans.
    _DEPENDENTS = {"users": [("profiles", "user_id")]}

    def _tracked_ids(self, table: str) -> list[str]:
        return [row_id for tracked_table, row_id in self.rows if tracked_table == table]

    def _delete_untracked(self, sql: str, params: tuple):
        # An empty IN list matches nothing: skip instead of emitting `IN ()`.
        if not params:
            return
        try:
            self.db.execute(sql, params)
        except Exception:
            pass

    def _purge_side_rows(self):
        """Delete server-created rows that belong to this test's world.

        API writes (created pages, "(Copy)" duplicates and their
        ``project_pages`` links, favorites, versions, ``page_logs``) reference the seeded
        users/workspaces/projects/pages but are never tracked, so the
        per-row delete below cannot see them — and their FKs can even block
        it. Every world is unique per test (unique tag), so "untracked rows
        referencing tracked ids" is exactly this test's side effects.
        """
        users = self._tracked_ids("users")
        workspaces = self._tracked_ids("workspaces")
        projects = self._tracked_ids("projects")
        pages = self._tracked_ids("pages")
        favorites = self._tracked_ids("user_favorites")
        links = self._tracked_ids("project_pages")
        versions = self._tracked_ids("page_versions")

        def placeholders(ids: list[str]) -> str:
            return ",".join(["%s"] * len(ids))

        if projects:
            self._delete_untracked(
                f"DELETE FROM project_pages WHERE project_id IN ({placeholders(projects)})"
                + (f" AND id NOT IN ({placeholders(links)})" if links else ""),
                tuple(projects) + tuple(links),
            )
        if users or projects:
            conditions: list[str] = []
            params: list[str] = []
            if users:
                conditions.append(f"user_id IN ({placeholders(users)})")
                params.extend(users)
            if projects:
                conditions.append(f"project_id IN ({placeholders(projects)})")
                params.extend(projects)
            not_tracked = f" AND id NOT IN ({placeholders(favorites)})" if favorites else ""
            self._delete_untracked(
                f"DELETE FROM user_favorites WHERE ({' OR '.join(conditions)}){not_tracked}",
                tuple(params) + tuple(favorites),
            )
        if pages:
            not_tracked = f" AND id NOT IN ({placeholders(versions)})" if versions else ""
            self._delete_untracked(
                f"DELETE FROM page_versions WHERE page_id IN ({placeholders(pages)}){not_tracked}",
                tuple(pages) + tuple(versions),
            )
            # page_transaction (eager or worker) logs to page_logs, whose FK
            # would otherwise block the page delete below.
            self._delete_untracked(
                f"DELETE FROM page_logs WHERE page_id IN ({placeholders(pages)})",
                tuple(pages),
            )
        if workspaces or users:
            # API-created pages ("Created page", "(Copy)" duplicates) belong to
            # this test's workspace / users but are never tracked; their
            # owned_by FK would otherwise block the tracked user deletes.
            conditions, params = [], []
            if workspaces:
                conditions.append(f"workspace_id IN ({placeholders(workspaces)})")
                params.extend(workspaces)
            if users:
                conditions.append(f"owned_by_id IN ({placeholders(users)})")
                params.extend(users)
                conditions.append(f"created_by_id IN ({placeholders(users)})")
                params.extend(users)
            not_tracked = f" AND id NOT IN ({placeholders(pages)})" if pages else ""
            self._delete_untracked(
                f"DELETE FROM pages WHERE ({' OR '.join(conditions)}){not_tracked}",
                tuple(params) + tuple(pages),
            )

    def cleanup(self):
        self._purge_side_rows()
        for table, row_id in reversed(self.rows):
            for dependent, column in self._DEPENDENTS.get(table, ()):
                try:
                    self.db.execute(f"DELETE FROM {dependent} WHERE {column} = %s", (row_id,))
                except Exception:
                    pass
            try:
                self.db.execute(f"DELETE FROM {table} WHERE id = %s", (row_id,))
            except Exception:
                pass
        self.rows.clear()


class Seeder:
    def __init__(self, db, tracker: SeedTracker, tag: str, secret_key: str = ""):
        self.db = db
        self.track = tracker
        self.tag = tag
        # Django SECRET_KEY of the backend under test. Runner-domain
        # factories (PIDASHCONV-97) recompute server-side token hashes.
        self.secret_key = secret_key
        self._n = 0

    def _slug(self, prefix: str) -> str:
        self._n += 1
        return f"{prefix}-{self.tag}-{self._n}".lower().replace("_", "-")[:44]

    def _put(self, table: str, row_id: str):
        self.track.add(table, row_id)
        return row_id

    # -- foundation ------------------------------------------------------
    def ensure_instance(self):
        """The sign-in views refuse when no set-up Instance exists.

        Never modifies an existing row: on a real checkout the instance is
        already there; on a fresh one we insert a minimal set-up marker.
        """
        if self.db.fetchval("SELECT COUNT(*) FROM instances") == 0:
            self.db.execute(
                """INSERT INTO instances
                   (id, instance_name, instance_id, current_version, edition,
                    domain, last_checked_at, is_telemetry_enabled,
                    is_support_required, is_setup_done, is_signup_screen_visited,
                    is_verified, is_test, is_current_version_deprecated,
                    created_at, updated_at)
                   VALUES (%s,%s,%s,%s,%s,%s,now(),false,false,true,false,false,false,false,now(),now())""",
                (_uid(), f"contract-{self.tag}", f"contract-{self.tag}", "0.0.0-contract", "PI_DASH_COMMUNITY", ""),
            )

    def create_user(self, *, email: str | None = None, password: str = PASSWORD) -> dict[str, Any]:
        self._n += 1
        email = email or f"contract-{self.tag}-{self._n}@example.com"
        user_id = _uid()
        self.db.execute(
            """INSERT INTO users
               (id, password, email, username, display_name, first_name, last_name,
                avatar, date_joined, created_at, updated_at, last_location,
                created_location, is_superuser, is_managed, is_password_expired,
                is_active, is_staff, is_email_verified, is_password_autoset,
                is_password_reset_required, token, last_active, last_login_ip,
                last_logout_ip, last_login_medium, last_login_uagent, is_bot,
                user_timezone, is_email_valid)
               VALUES (%s,%s,%s,%s,'','','','',now(),now(),now(),'','',
                       false,false,false,true,false,false,false,false,'',now(),'','',
                       'email','',false,'UTC',true)""",
            (user_id, make_password(password), email, f"contract_{self.tag}_{self._n}"),
        )
        self._put("users", user_id)
        return {"id": user_id, "email": email, "password": password}

    def create_workspace(self, owner_id: str, *, name: str | None = None) -> dict[str, Any]:
        ws_id = _uid()
        slug = self._slug("ws")
        self.db.execute(
            """INSERT INTO workspaces
               (id, name, owner_id, slug, timezone, background_color, created_at, updated_at)
               VALUES (%s,%s,%s,%s,'UTC','#ffffff',now(),now())""",
            (ws_id, name or f"Contract WS {self.tag}", owner_id, slug),
        )
        self._put("workspaces", ws_id)
        return {"id": ws_id, "slug": slug}

    def create_project(self, workspace_id: str, *, name: str | None = None) -> dict[str, Any]:
        project_id = _uid()
        self._n += 1
        project_identifier = f"CT{self._n % 100000:05d}"
        self.db.execute(
            """INSERT INTO projects
               (id, name, description, context, network, workspace_id, identifier,
                module_view, cycle_view, issue_views_view, page_view, intake_view,
                is_time_tracking_enabled, is_issue_type_enabled, is_default,
                guest_view_all_features, members_can_edit_states,
                archive_in, close_in, logo_props, timezone, repo_url, base_branch,
                agent_default_interval_seconds, agent_default_max_ticks,
                agent_review_default_interval_seconds, agent_test_default_interval_seconds,
                agent_ticking_enabled, default_agent_executor,
                dedicated_runner_lost_action, default_work_type,
                created_at, updated_at)
               VALUES (%s,%s,'','',2,%s,%s,
                       false,false,false,true,false,
                       false,false,false,
                       false,true,
                       0,0,'{}','UTC','','main',
                       10800,10,10800,10800,
                       true,'local_runner','fail_to_backlog','software',
                       now(),now())""",
            (
                project_id,
                # Unique per project within a workspace (partial unique index
                # on name where deleted_at is null): tests seeding a second
                # project in the same workspace share one tag, so the counter
                # disambiguates.
                name or f"Contract Project {self.tag}-{self._n}",
                workspace_id,
                project_identifier,
            ),
        )
        self._put("projects", project_id)
        # The identifier is part of the return (added for PIDASHCONV-97,
        # whose daemon create-flow addresses projects by identifier);
        # existing callers using only ["id"] are unaffected.
        return {"id": project_id, "identifier": project_identifier}

    # -- space domain ----------------------------------------------------
    def create_board(
        self,
        workspace_id: str,
        project_id: str,
        anchor: str | None = None,
        *,
        comments: bool = True,
        reactions: bool = True,
        votes: bool = True,
        intake_id: str | None = None,
    ) -> dict[str, Any]:
        board_id = _uid()
        anchor = anchor or secrets.token_hex(16)
        self.db.execute(
            """INSERT INTO deploy_boards
               (id, workspace_id, project_id, entity_identifier, entity_name, anchor,
                is_comments_enabled, is_reactions_enabled, intake_id, is_votes_enabled,
                view_props, is_activity_enabled, is_disabled, created_at, updated_at)
               VALUES (%s,%s,%s,%s,'project',%s,%s,%s,%s,%s,'{}',true,false,now(),now())""",
            (board_id, workspace_id, project_id, project_id, anchor, comments, reactions, intake_id, votes),
        )
        self._put("deploy_boards", board_id)
        return {"id": board_id, "anchor": anchor}

    def create_state(self, workspace_id: str, project_id: str, *, name: str = "Backlog", group: str = "backlog") -> dict[str, Any]:
        state_id = _uid()
        self.db.execute(
            """INSERT INTO states
               (id, workspace_id, project_id, name, description, color, slug,
                sequence, "group", is_triage, "default", created_at, updated_at)
               VALUES (%s,%s,%s,%s,'','#ff0000','',65535,%s,false,false,now(),now())""",
            (state_id, workspace_id, project_id, name, group),
        )
        self._put("states", state_id)
        return {"id": state_id}

    def create_issue(
        self,
        workspace_id: str,
        project_id: str,
        state_id: str | None = None,
        *,
        name: str = "Contract issue",
        priority: str = "none",
        sequence_id: int = 1,
    ) -> dict[str, Any]:
        issue_id = _uid()
        self.db.execute(
            """INSERT INTO issues
               (id, workspace_id, project_id, state_id, name, description_json,
                description_html, priority, complexity_score, sequence_id, sort_order,
                is_draft, git_work_branch, workpad, created_at, updated_at)
               VALUES (%s,%s,%s,%s,%s,'{}','<p></p>',%s,0,%s,65535,false,'','',now(),now())""",
            (issue_id, workspace_id, project_id, state_id, name, priority, sequence_id),
        )
        self._put("issues", issue_id)
        return {"id": issue_id}

    def create_comment(
        self, workspace_id: str, project_id: str, issue_id: str, actor_id: str, *, access: str = "EXTERNAL"
    ) -> dict[str, Any]:
        comment_id = _uid()
        self.db.execute(
            """INSERT INTO issue_comments
               (id, workspace_id, project_id, comment_stripped, comment_json, comment_html,
                attachments, labels, issue_id, actor_id, access, speaker_type, speaker_label,
                created_at, updated_at)
               VALUES (%s,%s,%s,'test comment','{}','<p>test comment</p>',
                       '{}','{}',%s,%s,%s,'human','',now(),now())""",
            (comment_id, workspace_id, project_id, issue_id, actor_id, access),
        )
        self._put("issue_comments", comment_id)
        return {"id": comment_id}

    def create_issue_reaction(self, workspace_id: str, project_id: str, issue_id: str, actor_id: str, *, reaction: str = "heart") -> dict[str, Any]:
        reaction_id = _uid()
        self.db.execute(
            """INSERT INTO issue_reactions
               (id, workspace_id, project_id, actor_id, issue_id, reaction, created_at, updated_at)
               VALUES (%s,%s,%s,%s,%s,%s,now(),now())""",
            (reaction_id, workspace_id, project_id, actor_id, issue_id, reaction),
        )
        self._put("issue_reactions", reaction_id)
        return {"id": reaction_id}

    def create_comment_reaction(
        self, workspace_id: str, project_id: str, comment_id: str, actor_id: str, *, reaction: str = "heart"
    ) -> dict[str, Any]:
        reaction_id = _uid()
        self.db.execute(
            """INSERT INTO comment_reactions
               (id, workspace_id, project_id, actor_id, comment_id, reaction, created_at, updated_at)
               VALUES (%s,%s,%s,%s,%s,%s,now(),now())""",
            (reaction_id, workspace_id, project_id, actor_id, comment_id, reaction),
        )
        self._put("comment_reactions", reaction_id)
        return {"id": reaction_id}

    def create_vote(self, workspace_id: str, project_id: str, issue_id: str, actor_id: str, *, vote: int = 1) -> dict[str, Any]:
        vote_id = _uid()
        self.db.execute(
            """INSERT INTO issue_votes
               (id, workspace_id, project_id, issue_id, actor_id, vote, created_at, updated_at)
               VALUES (%s,%s,%s,%s,%s,%s,now(),now())""",
            (vote_id, workspace_id, project_id, issue_id, actor_id, vote),
        )
        self._put("issue_votes", vote_id)
        return {"id": vote_id}

    def create_cycle(
        self, workspace_id: str, project_id: str, owner_id: str, *, name: str = "Contract cycle"
    ) -> dict[str, Any]:
        cycle_id = _uid()
        self.db.execute(
            """INSERT INTO cycles
               (id, workspace_id, project_id, name, description, owned_by_id, view_props,
                sort_order, progress_snapshot, logo_props, timezone, version, created_at, updated_at)
               VALUES (%s,%s,%s,%s,'',%s,'{}',65535,'{}','{}','UTC',1,now(),now())""",
            (cycle_id, workspace_id, project_id, name, owner_id),
        )
        self._put("cycles", cycle_id)
        return {"id": cycle_id}

    def create_cycle_issue(
        self,
        workspace_id: str,
        project_id: str,
        cycle_id: str,
        issue_id: str,
        *,
        created_at: str = "2024-01-01T00:00:00+00:00",
    ) -> dict[str, Any]:
        link_id = _uid()
        self.db.execute(
            """INSERT INTO cycle_issues
               (id, workspace_id, project_id, cycle_id, issue_id, created_at, updated_at)
               VALUES (%s,%s,%s,%s,%s,%s::timestamptz,%s::timestamptz)""",
            (link_id, workspace_id, project_id, cycle_id, issue_id, created_at, created_at),
        )
        self._put("cycle_issues", link_id)
        return {"id": link_id}

    def create_module(self, workspace_id: str, project_id: str, *, name: str = "Contract module") -> dict[str, Any]:
        module_id = _uid()
        self.db.execute(
            """INSERT INTO modules
               (id, workspace_id, project_id, name, description, status, view_props,
                sort_order, logo_props, created_at, updated_at)
               VALUES (%s,%s,%s,%s,'','planned','{}',65535,'{}',now(),now())""",
            (module_id, workspace_id, project_id, name),
        )
        self._put("modules", module_id)
        return {"id": module_id}

    def create_label(self, workspace_id: str, project_id: str, *, name: str = "bug") -> dict[str, Any]:
        label_id = _uid()
        self.db.execute(
            """INSERT INTO labels
               (id, workspace_id, project_id, name, description, color, sort_order,
                created_at, updated_at)
               VALUES (%s,%s,%s,%s,'','',65535,now(),now())""",
            (label_id, workspace_id, project_id, name),
        )
        self._put("labels", label_id)
        return {"id": label_id}

    def create_page_label(
        self, workspace_id: str, page_id: str, label_id: str
    ) -> dict[str, Any]:
        """A live ``page_labels`` join row.

        Matches the write path's ``bulk_create`` shape (audit ids come from
        the page server-side; the read annotations only look at ``label_id``).
        """
        row_id = _uid()
        self.db.execute(
            """INSERT INTO page_labels
               (id, workspace_id, page_id, label_id, deleted_at, created_at, updated_at)
               VALUES (%s,%s,%s,%s,NULL,now(),now())""",
            (row_id, workspace_id, page_id, label_id),
        )
        self._put("page_labels", row_id)
        return {"id": row_id}

    def create_asset(
        self,
        workspace_id: str,
        project_id: str,
        user_id: str,
        *,
        entity_type: str = "ISSUE_DESCRIPTION",
        uploaded: bool = True,
    ) -> dict[str, Any]:
        asset_id = _uid()
        key = f"{workspace_id}/{asset_id}-contract.png"
        self.db.execute(
            """INSERT INTO file_assets
               (id, attributes, asset, user_id, workspace_id, project_id,
                entity_type, is_deleted, is_archived, size, is_uploaded,
                created_at, updated_at)
               VALUES (%s,'{}',%s,%s,%s,%s,%s,false,false,10,%s,now(),now())""",
            (asset_id, key, user_id, workspace_id, project_id, entity_type, uploaded),
        )
        self._put("file_assets", asset_id)
        return {"id": asset_id, "key": key}

    def create_intake(
        self, workspace_id: str, project_id: str, *, name: str = "Contract intake",
        is_default: bool = False,
    ) -> dict[str, Any]:
        intake_id = _uid()
        self.db.execute(
            """INSERT INTO intakes
               (id, workspace_id, project_id, name, description, is_default,
                view_props, logo_props, created_at, updated_at)
               VALUES (%s,%s,%s,%s,'',%s,'{}','{}',now(),now())""",
            (intake_id, workspace_id, project_id, name, is_default),
        )
        self._put("intakes", intake_id)
        return {"id": intake_id}

    def create_intake_issue(
        self, workspace_id: str, project_id: str, intake_id: str, issue_id: str, *, status: int = -2
    ) -> dict[str, Any]:
        bridge_id = _uid()
        self.db.execute(
            """INSERT INTO intake_issues
               (id, workspace_id, project_id, intake_id, issue_id, status, source,
                extra, created_at, updated_at)
               VALUES (%s,%s,%s,%s,%s,%s,'IN_APP','{}',now(),now())""",
            (bridge_id, workspace_id, project_id, intake_id, issue_id, status),
        )
        self._put("intake_issues", bridge_id)
        return {"id": bridge_id}

    # -- pages domain (D-30, PIDASHCONV-88) ----------------------------------
    # Column lists mirror apps/api/pi_dash/db/models/page.py,
    # project.py (ProjectMember) and favorite.py (UserFavorite).
    def create_project_member(
        self, workspace_id: str, project_id: str, user_id: str, *, role: int = 20
    ) -> dict[str, Any]:
        """Project membership row: every authenticated pages case needs one.

        ``role`` follows ``app/permissions/base.py`` ROLE: 20 ADMIN,
        15 MEMBER, 5 GUEST.
        """
        member_id = _uid()
        self.db.execute(
            """INSERT INTO project_members
               (id, workspace_id, project_id, member_id, role, view_props, default_props,
                preferences, sort_order, is_active, created_at, updated_at)
               VALUES (%s,%s,%s,%s,%s,'{}','{}','{}',65535,true,now(),now())""",
            (member_id, workspace_id, project_id, user_id, role),
        )
        self._put("project_members", member_id)
        return {"id": member_id, "role": role}

    def create_page(
        self,
        workspace_id: str,
        owner_id: str,
        *,
        name: str = "Contract page",
        access: int = 0,
        parent_id: str | None = None,
        description_html: str = "<p></p>",
        description_binary: bytes | None = None,
        description_json: dict | None = None,
        archived: bool = False,
        locked: bool = False,
    ) -> dict[str, Any]:
        """A ``pages`` row. The caller links it to a project with
        ``link_page_project`` — the list/retrieve querysets only see linked
        pages (``.filter(project=True)``), so the link is part of the world.
        """
        page_id = _uid()
        self.db.execute(
            """INSERT INTO pages
               (id, name, description_json, description_binary, description_html,
                owned_by_id, access, workspace_id, color, parent_id, archived_at,
                is_locked, view_props, logo_props, is_global, sort_order,
                created_by_id, created_at, updated_at)
               VALUES (%s,%s,CAST(%s AS jsonb),%s,%s,%s,%s,%s,'',%s,
                       CASE WHEN %s THEN CURRENT_DATE ELSE NULL END,
                       %s,'{"full_width": false}','{}',false,65535,%s,now(),now())""",
            (
                page_id, name, json.dumps({} if description_json is None else description_json),
                description_binary, description_html,
                owner_id, access, workspace_id, parent_id,
                archived, locked, owner_id,
            ),
        )
        self._put("pages", page_id)
        return {"id": page_id, "name": name, "access": access}

    def link_page_project(
        self, workspace_id: str, project_id: str, page_id: str, *, by_id: str | None = None
    ) -> dict[str, Any]:
        bridge_id = _uid()
        self.db.execute(
            """INSERT INTO project_pages
               (id, workspace_id, project_id, page_id, created_by_id, updated_by_id,
                deleted_at, created_at, updated_at)
               VALUES (%s,%s,%s,%s,%s,%s,NULL,now(),now())""",
            (bridge_id, workspace_id, project_id, page_id, by_id, by_id),
        )
        self._put("project_pages", bridge_id)
        return {"id": bridge_id}

    def create_favorite(
        self, workspace_id: str, project_id: str, user_id: str, page_id: str
    ) -> dict[str, Any]:
        fav_id = _uid()
        self.db.execute(
            """INSERT INTO user_favorites
               (id, entity_type, entity_identifier, user_id, workspace_id, project_id,
                is_folder, sequence, created_at, updated_at)
               VALUES (%s,'page',%s,%s,%s,%s,false,65535,now(),now())""",
            (fav_id, page_id, user_id, workspace_id, project_id),
        )
        self._put("user_favorites", fav_id)
        return {"id": fav_id}

    def create_page_version(
        self, workspace_id: str, page_id: str, owner_id: str, *, description_html: str = "<p>v1</p>"
    ) -> dict[str, Any]:
        version_id = _uid()
        self.db.execute(
            """INSERT INTO page_versions
               (id, workspace_id, page_id, last_saved_at, description_html,
                description_json, sub_pages_data, owned_by_id, created_at, updated_at)
               VALUES (%s,%s,%s,now(),%s,'{}','{}',%s,now(),now())""",
            (version_id, workspace_id, page_id, description_html, owner_id),
        )
        self._put("page_versions", version_id)
        return {"id": version_id, "description_html": description_html}

    # -- shared membership (dispatch D-11, PIDASHCONV-22) -----------------------
    # Column lists mirror apps/api/pi_dash/db/models/workspace.py
    # (WorkspaceMember).
    def create_workspace_member(
        self, workspace_id: str, user_id: str, *, role: int = 20
    ) -> dict[str, Any]:
        """Workspace membership row: ``is_workspace_member`` gates dispatch
        execution on it (``core/permissions.py``).

        ``role`` follows ``app/permissions/base.py`` ROLE: 20 ADMIN,
        15 MEMBER, 5 GUEST.
        """
        member_id = _uid()
        self.db.execute(
            """INSERT INTO workspace_members
               (id, workspace_id, member_id, role, company_role, view_props, default_props,
                issue_props, is_active, deleted_at, explored_features,
                getting_started_checklist, tips, created_at, updated_at)
               VALUES (%s,%s,%s,%s,NULL,'{}','{}','{}',true,NULL,'{}','{}','{}',now(),now())""",
            (member_id, workspace_id, user_id, role),
        )
        self._put("workspace_members", member_id)
        return {"id": member_id, "role": role}

    # -- app integrations (D-33, PIDASHCONV-91) -------------------------------
    # Column lists mirror apps/api/pi_dash/app/models/. Factories for the
    # github PAT / github app / project-bind / generic-git / webhook surface.
    # Extended here (never a per-domain fork).

    def create_api_token(
        self, user_id: str, workspace_id: str | None = None, *, label: str = "contract"
    ) -> dict[str, Any]:
        token_id = _uid()
        token = f"contract-{self.tag}-{token_id[:8]}"
        self.db.execute(
            """INSERT INTO api_tokens
               (id, token, label, user_type, user_id, workspace_id, description,
                is_active, is_service, allowed_rate_limit, created_at, updated_at)
               VALUES (%s,%s,%s,0,%s,%s,'',true,false,'100000/minute',now(),now())""",
            (token_id, token, label, user_id, workspace_id),
        )
        self._put("api_tokens", token_id)
        return {"id": token_id, "token": token}

    def ensure_github_integration(self) -> dict[str, Any]:
        """Shared ``integrations`` row (provider=github), never tracked.

        The views get-or-create this row themselves; the suite only needs it
        present for ``workspace_integrations`` seeds. Mirrors
        ``ensure_instance``: leave the shared row behind.
        """
        row = self.db.fetchone("SELECT id FROM integrations WHERE provider = 'github'")
        if row is not None:
            return {"id": str(row["id"])}
        integration_id = _uid()
        self.db.execute(
            """INSERT INTO integrations
               (id, title, provider, network, description, author,
                webhook_url, webhook_secret, redirect_url, metadata,
                verified, created_at, updated_at)
               VALUES (%s,'GitHub','github',2,
                       '{"summary": "Mirror GitHub issues into Pi Dash projects."}',
                       '','','','','{}',true,now(),now())""",
            (integration_id,),
        )
        return {"id": integration_id}

    def ensure_github_app_config(self) -> dict[str, str]:
        """Upsert the db-sourced GitHub App identity keys, never tracked.

        Secrets (private key, webhook secret, client secret) are env-sourced
        and must be set on the server under test instead; without them the
        app endpoints answer 409. Values here are inert dummies.
        """
        values = {
            "GITHUB_APP_ID": "contract-91-app-id",
            "GITHUB_APP_SLUG": "contract-91-app-slug",
            "GITHUB_APP_CLIENT_ID": "contract-91-client-id",
        }
        for key, value in values.items():
            self.db.execute(
                """INSERT INTO instance_configurations
                   (id, key, value, category, is_encrypted, created_at, updated_at)
                   VALUES (%s,%s,%s,'GITHUB',false,now(),now())
                   ON CONFLICT (key) DO UPDATE
                   SET value = EXCLUDED.value, updated_at = now()""",
                (_uid(), key, value),
            )
        return values

    def create_workspace_integration(
        self, workspace_id: str, actor_id: str, *, connected: bool = False
    ) -> dict[str, Any]:
        """Seed a ``workspace_integrations`` row for the github provider.

        ``connected=True`` stores a non-empty token so status reads
        ``connected:true`` without ever calling GitHub; the token is an inert
        dummy (decrypting views are covered through their 409 paths instead).
        """
        integration = self.ensure_github_integration()
        token = self.create_api_token(actor_id, workspace_id, label="github-integration-shim")
        wi_id = _uid()
        if connected:
            config = (
                '{"auth_type": "pat", "token": "contract91-seeded-token", '
                '"github_user_login": "contract-octocat", '
                '"verified_at": "2026-01-01T00:00:00+00:00"}'
            )
        else:
            config = "{}"
        self.db.execute(
            """INSERT INTO workspace_integrations
               (id, metadata, config, actor_id, api_token_id,
                integration_id, workspace_id, created_at, updated_at)
               VALUES (%s,'{}',%s,%s,%s,%s,%s,now(),now())""",
            (wi_id, config, actor_id, token["id"], integration["id"], workspace_id),
        )
        self._put("workspace_integrations", wi_id)
        return {"id": wi_id}

    def create_webhook(
        self, workspace_id: str, *, url: str | None = None, is_active: bool = True
    ) -> dict[str, Any]:
        hook_id = _uid()
        hook_url = url or f"https://example.com/hook/{self.tag}-{self._n + 1}"
        self.db.execute(
            """INSERT INTO webhooks
               (id, url, is_active, secret_key, project, issue, module, cycle,
                issue_comment, is_internal, version, workspace_id,
                created_at, updated_at)
               VALUES (%s,%s,%s,%s,false,true,false,false,false,false,'v1',%s,now(),now())""",
            (hook_id, hook_url, is_active, f"pi_dash_wh_contract{self._n + 1:06d}", workspace_id),
        )
        self._put("webhooks", hook_id)
        return {"id": hook_id, "url": hook_url}

    def create_webhook_log(self, workspace_id: str, webhook_id: str) -> dict[str, Any]:
        log_id = _uid()
        self.db.execute(
            """INSERT INTO webhook_logs
               (id, event_type, request_method, request_headers, request_body,
                response_status, response_headers, response_body, retry_count,
                webhook, workspace_id, created_at, updated_at)
               VALUES (%s,'push','POST','{}','{}','200','{}','{}',0,%s,%s,now(),now())""",
            (log_id, webhook_id, workspace_id),
        )
        self._put("webhook_logs", log_id)
        return {"id": log_id}

    def create_git_provider_account(
        self, workspace_id: str, *, provider: str = "github", login: str = "contract-octocat"
    ) -> dict[str, Any]:
        account_id = _uid()
        host = "https://github.com" if provider == "github" else "https://gitlab.com"
        self.db.execute(
            """INSERT INTO git_provider_accounts
               (id, provider, host_url, auth_type, external_account_id,
                external_account_login, display_name, capabilities,
                credential_config, status, verified_at, last_check_error,
                metadata, workspace_id, created_at, updated_at)
               VALUES (%s,%s,%s,'pat',%s,%s,%s,'{}','{}','connected',now(),'', '{}',%s,now(),now())""",
            (account_id, provider, host, f"contract:{account_id[:8]}", login, login, workspace_id),
        )
        self._put("git_provider_accounts", account_id)
        return {"id": account_id}

    def create_github_repo_sync(
        self, workspace_id: str, project_id: str, actor_id: str, wi_id: str
    ) -> dict[str, Any]:
        """Seed a bound ``github_repositories`` + ``github_repository_syncs`` pair."""
        repo_id = _uid()
        repository_id = random.randint(10_000_000, 99_999_999)
        owner, name = f"contract-owner-{self.tag[:6]}", f"contract-repo-{self._n + 1}"
        self.db.execute(
            """INSERT INTO github_repositories
               (id, name, url, config, repository_id, owner,
                project_id, workspace_id, created_at, updated_at)
               VALUES (%s,%s,%s,'{}',%s,%s,%s,%s,now(),now())""",
            (
                repo_id,
                name,
                f"https://github.com/{owner}/{name}",
                repository_id,
                owner,
                project_id,
                workspace_id,
            ),
        )
        self._put("github_repositories", repo_id)
        sync_id = _uid()
        self.db.execute(
            """INSERT INTO github_repository_syncs
               (id, credentials, actor_id, project_id, repository_id,
                workspace_id, workspace_integration_id,
                is_sync_enabled, last_sync_error, created_at, updated_at)
               VALUES (%s,'{}',%s,%s,%s,%s,%s,false,'',now(),now())""",
            (sync_id, actor_id, project_id, repo_id, workspace_id, wi_id),
        )
        self._put("github_repository_syncs", sync_id)
        return {
            "id": sync_id,
            "repository_id": repository_id,
            "owner": owner,
            "name": name,
            "url": f"https://github.com/{owner}/{name}",
        }

    def create_git_repository_binding(
        self,
        workspace_id: str,
        project_id: str,
        account_id: str,
        actor_id: str,
        *,
        last_synced_at: str | None = None,
    ) -> dict[str, Any]:
        """Seed a ``git_repositories`` + ``git_repository_bindings`` pair."""
        repo_id = _uid()
        full = f"contract-owner-{self.tag[:6]}/contract-repo-{self._n + 1}"
        self.db.execute(
            """INSERT INTO git_repositories
               (id, provider, host_url, external_id, namespace, name, full_name,
                web_url, clone_url_http, clone_url_ssh, default_branch,
                is_private, metadata, created_at, updated_at)
               VALUES (%s,'github','https://github.com',%s,%s,%s,%s,
                       %s,%s,%s,'main',false,'{}',now(),now())""",
            (
                repo_id,
                f"contract:{repo_id[:8]}",
                f"contract-owner-{self.tag[:6]}",
                f"contract-repo-{self._n + 1}",
                full,
                f"https://github.com/{full}",
                f"https://github.com/{full}.git",
                f"git@github.com:{full}.git",
            ),
        )
        self._put("git_repositories", repo_id)
        binding_id = _uid()
        self.db.execute(
            """INSERT INTO git_repository_bindings
               (id, project_id, workspace_id, repository_id, provider_account_id,
                actor_id, is_sync_enabled, clone_auth_mode, last_synced_at,
                last_sync_error, metadata, created_at, updated_at)
               VALUES (%s,%s,%s,%s,%s,%s,false,'runner_managed',%s,'','{}',now(),now())""",
            (binding_id, project_id, workspace_id, repo_id, account_id, actor_id, last_synced_at),
        )
        self._put("git_repository_bindings", binding_id)
        return {"id": binding_id, "repository_id": repo_id}

    def create_github_app_installation(self, wi_id: str) -> dict[str, Any]:
        """Seed a ``github_app_installations`` row with a unique install id.

        Also seeds the ``git_provider_accounts`` row the 0173 backfill
        would produce, so the suite passes on both backends during the
        3/6 migration (Django reads legacy; Rust reads generic).
        """
        installation_id = random.randint(1_000_000, 9_999_999)
        row_id = _uid()
        self.db.execute(
            """INSERT INTO github_app_installations
               (id, workspace_integration_id, installation_id,
                account_login, account_type, repository_selection,
                repository_count, permissions, events, last_check_error,
                created_at, updated_at)
               VALUES (%s,%s,%s,'contract-octocat','Organization','selected',
                       3,'{}','[]','',now(),now())""",
            (row_id, wi_id, installation_id),
        )
        workspace_row = self.db.fetchone(
            "SELECT workspace_id FROM workspace_integrations WHERE id = %s", (wi_id,)
        )
        account_id = _uid()
        self.db.execute(
            """INSERT INTO git_provider_accounts
               (id, workspace_id, provider, host_url, auth_type,
                external_account_id, external_account_login, display_name,
                capabilities, credential_config, workspace_integration_id,
                status, metadata, last_check_error, created_at, updated_at)
               VALUES (%s,%s,'github','https://github.com','github_app',
                       %s,'contract-octocat','contract-octocat',
                       '{"read_repositories": true, "read_issues": true, "write_comments": false, "manage_webhooks": true, "clone": false}',
                       %s, %s, 'connected',
                       '{"account_type": "Organization", "repository_count": 3, "permissions": {}, "events": [], "repository_selection": "selected", "installed_at": null, "suspended_at": null}',
                       '', now(), now())""",
            (
                account_id,
                workspace_row["workspace_id"],
                str(installation_id),
                f'{{"auth_type": "github_app", "host_url": "https://github.com", "installation_id": {installation_id}}}',
                wi_id,
            ),
        )
        self._put("git_provider_accounts", account_id)
        self._put("github_app_installations", row_id)
        return {"id": row_id, "installation_id": installation_id}

    def create_git_repository(self) -> dict[str, Any]:
        """Seed a ``git_repositories`` row (unique external_id/full_name)."""
        repo_id = _uid()
        external_id = f"contract-{self.tag}-{self._n + 1}"
        name = f"contract-repo-{self.tag}-{self._n + 1}"
        full_name = f"contract-owner/{name}"
        self.db.execute(
            """INSERT INTO git_repositories
               (id, provider, host_url, external_id, namespace, name, full_name,
                web_url, clone_url_http, clone_url_ssh, default_branch,
                is_private, metadata, created_at, updated_at)
               VALUES (%s,'github','https://github.com',%s,'contract-owner',%s,%s,
                       %s,%s,'git@github.com:contract-owner/x.git',
                       'main',false,'{}',now(),now())""",
            (
                repo_id,
                external_id,
                name,
                full_name,
                f"https://github.com/{full_name}",
                f"https://github.com/{full_name}.git",
            ),
        )
        self._put("git_repositories", repo_id)
        return {"id": repo_id}

    def create_git_binding(
        self, workspace_id: str, project_id: str, actor_id: str, repository_id: str, account_id: str
    ) -> dict[str, Any]:
        """Seed a ``git_repository_bindings`` row for the project."""
        binding_id = _uid()
        self.db.execute(
            """INSERT INTO git_repository_bindings
               (id, project_id, workspace_id, repository_id, provider_account_id,
                actor_id, created_by_id, updated_by_id, is_sync_enabled,
                clone_auth_mode, last_sync_error, metadata, created_at, updated_at)
               VALUES (%s,%s,%s,%s,%s,%s,%s,%s,false,'public','',
                       '{"raw_url": "https://github.com/contract-owner/x"}',
                       now(),now())""",
            (binding_id, project_id, workspace_id, repository_id, account_id, actor_id, actor_id, actor_id),
        )
        self._put("git_repository_bindings", binding_id)
        return {"id": binding_id}

    def create_git_issue_sync(
        self, workspace_id: str, project_id: str, binding_id: str, issue_id: str, *, deleted: bool = False
    ) -> dict[str, Any]:
        """Seed a ``git_issue_syncs`` row (``deleted=True`` soft-deletes it)."""
        sync_id = _uid()
        iid = f"{random.randint(100_000, 999_999)}"
        self.db.execute(
            """INSERT INTO git_issue_syncs
               (id, binding_id, issue_id, project_id, workspace_id, provider,
                external_id, external_iid, web_url, remote_state, metadata,
                deleted_at, created_at, updated_at)
               VALUES (%s,%s,%s,%s,%s,'github',%s,%s,
                       'https://github.com/contract-owner/x/issues/1','open','{}',
                       %s,now(),now())""",
            (
                sync_id,
                binding_id,
                issue_id,
                project_id,
                workspace_id,
                iid,
                iid,
                None,
            ),
        )
        if deleted:
            self.db.execute("UPDATE git_issue_syncs SET deleted_at = now() WHERE id = %s", (sync_id,))
        self._put("git_issue_syncs", sync_id)
        return {"id": sync_id}

    def create_git_comment_sync(
        self, workspace_id: str, project_id: str, issue_sync_id: str, comment_id: str, *, deleted: bool = False
    ) -> dict[str, Any]:
        """Seed a ``git_comment_syncs`` row (``deleted=True`` soft-deletes it)."""
        sync_id = _uid()
        self.db.execute(
            """INSERT INTO git_comment_syncs
               (id, issue_sync_id, comment_id, project_id, workspace_id,
                provider, external_id, metadata, deleted_at, created_at, updated_at)
               VALUES (%s,%s,%s,%s,%s,'github',%s,'{}',%s,now(),now())""",
            (
                sync_id,
                issue_sync_id,
                comment_id,
                project_id,
                workspace_id,
                f"{random.randint(100_000, 999_999)}",
                None,
            ),
        )
        if deleted:
            self.db.execute("UPDATE git_comment_syncs SET deleted_at = now() WHERE id = %s", (sync_id,))
        self._put("git_comment_syncs", sync_id)
        return {"id": sync_id}

    def create_github_issue_sync(
        self, workspace_id: str, project_id: str, sync_id: str, issue_id: str, *, deleted: bool = False
    ) -> dict[str, Any]:
        """Seed a ``github_issue_syncs`` row (``deleted=True`` soft-deletes it)."""
        row_id = _uid()
        self.db.execute(
            """INSERT INTO github_issue_syncs
               (id, repository_sync_id, issue_id, project_id, workspace_id,
                repo_issue_id, github_issue_id, issue_url, metadata,
                deleted_at, created_at, updated_at)
               VALUES (%s,%s,%s,%s,%s,%s,%s,
                       'https://github.com/contract-owner/x/issues/1','{}',
                       %s,now(),now())""",
            (
                row_id,
                sync_id,
                issue_id,
                project_id,
                workspace_id,
                random.randint(1_000_000, 9_999_999),
                random.randint(1_000_000, 9_999_999),
                None,
            ),
        )
        if deleted:
            self.db.execute("UPDATE github_issue_syncs SET deleted_at = now() WHERE id = %s", (row_id,))
        self._put("github_issue_syncs", row_id)
        return {"id": row_id}

    def create_github_comment_sync(
        self, workspace_id: str, project_id: str, issue_sync_id: str, comment_id: str, *, deleted: bool = False
    ) -> dict[str, Any]:
        """Seed a ``github_comment_syncs`` row (``deleted=True`` soft-deletes it)."""
        row_id = _uid()
        self.db.execute(
            """INSERT INTO github_comment_syncs
               (id, issue_sync_id, comment_id, project_id, workspace_id,
                repo_comment_id, deleted_at, created_at, updated_at)
               VALUES (%s,%s,%s,%s,%s,%s,%s,now(),now())""",
            (
                row_id,
                issue_sync_id,
                comment_id,
                project_id,
                workspace_id,
                random.randint(1_000_000, 9_999_999),
                None,
            ),
        )
        if deleted:
            self.db.execute("UPDATE github_comment_syncs SET deleted_at = now() WHERE id = %s", (row_id,))
        self._put("github_comment_syncs", row_id)
        return {"id": row_id}

    # -- api-v1 work items (PIDASHCONV-76) ---------------------------------
    # api-v1 authenticates with ``X-Api-Key`` (APIKeyAuthentication against
    # ``api_tokens``). These factories cover the work-items domain surface
    # (links, relations, attachments, pages, activity, PR/review links,
    # pods, agent runs); shared membership/token/page factories live above.
    def create_issue_link(
        self, workspace_id: str, project_id: str, issue_id: str, *, url: str = "https://example.com/spec"
    ) -> dict[str, Any]:
        link_id = _uid()
        self.db.execute(
            """INSERT INTO issue_links
               (id, title, url, issue_id, project_id, workspace_id, metadata,
                created_at, updated_at)
               VALUES (%s,'Contract link',%s,%s,%s,%s,'{}',now(),now())""",
            (link_id, url, issue_id, project_id, workspace_id),
        )
        self._put("issue_links", link_id)
        return {"id": link_id}

    def create_issue_relation(
        self,
        workspace_id: str,
        project_id: str,
        issue_id: str,
        related_issue_id: str,
        *,
        relation_type: str = "relates_to",
    ) -> dict[str, Any]:
        relation_id = _uid()
        self.db.execute(
            """INSERT INTO issue_relations
               (id, relation_type, issue_id, project_id, related_issue_id,
                workspace_id, created_at, updated_at)
               VALUES (%s,%s,%s,%s,%s,%s,now(),now())""",
            (relation_id, relation_type, issue_id, project_id, related_issue_id, workspace_id),
        )
        self._put("issue_relations", relation_id)
        return {"id": relation_id}

    def create_issue_attachment(
        self, workspace_id: str, project_id: str, issue_id: str, *, asset: str = "contract-asset"
    ) -> dict[str, Any]:
        # The attachment endpoints read ``file_assets`` (entity
        # ``ISSUE_ATTACHMENT``), not the legacy ``issue_attachments`` table.
        attachment_id = _uid()
        self.db.execute(
            """INSERT INTO file_assets
               (id, attributes, asset, entity_type, is_deleted, is_archived,
                is_uploaded, issue_id, project_id, workspace_id, size,
                created_at, updated_at)
               VALUES (%s,'{}',%s,'ISSUE_ATTACHMENT',false,false,true,%s,%s,%s,10,now(),now())""",
            (attachment_id, asset, issue_id, project_id, workspace_id),
        )
        self._put("file_assets", attachment_id)
        return {"id": attachment_id}

    def link_page_to_project(self, page_id: str, project_id: str, workspace_id: str) -> dict[str, Any]:
        # Page reads scope to the project through ``project_pages``.
        row_id = _uid()
        self.db.execute(
            """INSERT INTO project_pages
               (id, page_id, project_id, workspace_id, created_at, updated_at)
               VALUES (%s,%s,%s,%s,now(),now())""",
            (row_id, page_id, project_id, workspace_id),
        )
        self._put("project_pages", row_id)
        return {"id": row_id}

    def create_issue_activity(
        self,
        workspace_id: str,
        project_id: str,
        issue_id: str,
        *,
        verb: str = "created",
        comment: str = "contract activity",
        actor_id: str | None = None,
    ) -> dict[str, Any]:
        activity_id = _uid()
        self.db.execute(
            """INSERT INTO issue_activities
               (id, verb, comment, attachments, issue_id, project_id, workspace_id,
                actor_id, created_at, updated_at)
               VALUES (%s,%s,%s,'{}',%s,%s,%s,%s,now(),now())""",
            (activity_id, verb, comment, issue_id, project_id, workspace_id, actor_id),
        )
        self._put("issue_activities", activity_id)
        return {"id": activity_id}

    def create_github_pr_link(
        self, workspace_id: str, project_id: str, issue_id: str, *, pr_number: int = 7
    ) -> dict[str, Any]:
        link_id = _uid()
        self.db.execute(
            """INSERT INTO github_pull_request_links
               (id, repo_owner, repo_name, pr_number, url, title, state, merged,
                draft, issue_id, project_id, workspace_id, created_at, updated_at)
               VALUES (%s,'contract-owner','contract-repo',%s,'https://github.com/contract-owner/contract-repo/pull/7',
                       'Contract PR','open',false,false,%s,%s,%s,now(),now())""",
            (link_id, pr_number, issue_id, project_id, workspace_id),
        )
        self._put("github_pull_request_links", link_id)
        return {"id": link_id}

    def create_code_review_link(
        self, workspace_id: str, project_id: str, issue_id: str, *, external_iid: str = "7"
    ) -> dict[str, Any]:
        link_id = _uid()
        self.db.execute(
            """INSERT INTO git_code_review_links
               (id, provider, host_url, namespace, repo_name, repo_external_id,
                external_id, external_iid, url, title, state, merged, draft, metadata,
                issue_id, project_id, workspace_id, created_at, updated_at)
               VALUES (%s,'github','https://github.com','contract-owner','contract-repo','',
                       'contract-e1',%s,'https://github.com/contract-owner/contract-repo/pull/7',
                       'Contract review','open',false,false,'{}',%s,%s,%s,now(),now())""",
            (link_id, external_iid, issue_id, project_id, workspace_id),
        )
        self._put("git_code_review_links", link_id)
        return {"id": link_id}

    def create_pod(
        self,
        workspace_id: str,
        project_id: str,
        *,
        name: str = "Contract pod",
        # The runner daemon (PIDASHCONV-97) routes RunnerCreate through the
        # project's default pod; every other suite seeds non-default pods.
        is_default: bool = False,
    ) -> dict[str, Any]:
        pod_id = _uid()
        self.db.execute(
            """INSERT INTO pod
               (id, name, description, is_default, workspace_id, project_id,
                created_at, updated_at)
               VALUES (%s,%s,'',%s,%s,%s,now(),now())""",
            (pod_id, name, is_default, workspace_id, project_id),
        )
        self._put("pod", pod_id)
        # "name" is part of the return (added for PIDASHCONV-97, whose
        # suite pins daemon payloads against the seeded pod name);
        # existing callers using only ["id"] are unaffected.
        return {"id": pod_id, "name": name}

    def create_agent_run(
        self,
        workspace_id: str,
        created_by_id: str,
        pod_id: str,
        work_item_id: str | None,
        *,
        status: str = "running",
        # A scheduler run (PDASHOSS01-276) passes work_item_id=None plus
        # its binding; trigger follows, as dispatch_scheduler_run sets it.
        scheduler_binding_id: str | None = None,
    ) -> dict[str, Any]:
        run_id = _uid()
        trigger = "scheduler" if scheduler_binding_id else "human"
        self.db.execute(
            """INSERT INTO agent_run
               (id, status, prompt, run_config, required_capabilities, thread_id,
                error_details, failure_reason, workspace_id, work_item_id, pod_id, created_by_id, llm_model,
                trigger, executor_kind, dispatch_attempts,
                cancel_reason, tool_plan, phase_kind, agent_metadata,
                usage, pin_kind, scheduler_binding_id, created_at)
               VALUES (%s,%s,'contract prompt','{}','{}','contract-thread','{}','',
                       %s,%s,%s,%s,'contract-model', %s, 'local_runner', 0,
                       '', '{}', 'work', '{}', '{"input": 0, "output": 0, "total": 0}', 'locality',
                       %s, now())""",
            (
                run_id, status, workspace_id, work_item_id, pod_id, created_by_id,
                trigger, scheduler_binding_id,
            ),
        )
        self._put("agent_run", run_id)
        return {"id": run_id}

    def create_scheduler_binding(
        self, workspace_id: str, project_id: str, actor_id: str
    ) -> dict[str, Any]:
        """A workspace scheduler installed (enabled) on the project."""
        scheduler_id = _uid()
        self.db.execute(
            """INSERT INTO schedulers
               (id, workspace_id, slug, name, description, prompt, source,
                is_enabled, color, created_at, updated_at)
               VALUES (%s,%s,%s,%s,'contract scheduler','Scan the project.',
                       'manifest', true, '#3b82f6', now(), now())""",
            (scheduler_id, workspace_id, self._slug("ct-sched"), "Contract scheduler"),
        )
        self._put("schedulers", scheduler_id)
        binding_id = _uid()
        self.db.execute(
            """INSERT INTO scheduler_bindings
               (id, workspace_id, project_id, scheduler_id, actor_id, dtstart,
                tzid, rrule, rdates, exdates, extra_context, enabled, last_error,
                outcome_mode, created_at, updated_at)
               VALUES (%s,%s,%s,%s,%s,now(),'UTC','FREQ=HOURLY','[]','[]','',
                       true,'','create_issue',now(),now())""",
            (binding_id, workspace_id, project_id, scheduler_id, actor_id),
        )
        self._put("scheduler_bindings", binding_id)
        return {"id": binding_id, "scheduler_id": scheduler_id}

    # -- runner daemon domain (PIDASHCONV-97) --------------------------------
    # Factories for the daemon-facing runner API (``/api/v1/runner/``):
    # runners, dev machines, machine tokens, daemon runs and chat rows.
    # Column lists mirror the live schema; token hashes recompute the
    # server-side scheme via ``_harness.tokens`` (needs ``secret_key``).
    # Extended here, never a per-domain fork.

    def create_member(self, workspace_id: str, user_id: str, *, role: int = 15) -> dict[str, Any]:
        """Active workspace membership (``is_workspace_member`` requires it).

        Same row as :meth:`create_workspace_member`, with the member-role
        default the runner suite seeds with.
        """
        return self.create_workspace_member(workspace_id, user_id, role=role)

    def create_dev_machine(
        self, owner_id: str, *, host_label: str | None = None, provisioning: str = "manual"
    ) -> dict[str, Any]:
        machine_id = _uid()
        host_label = host_label or f"host-{self.tag}"[:200]
        self.db.execute(
            """INSERT INTO dev_machine
               (id, owner_id, host_label, label, visibility, provisioning,
                created_at, updated_at)
               VALUES (%s,%s,%s,%s,0,%s,now(),now())""",
            (machine_id, owner_id, host_label, host_label[:128], provisioning),
        )
        self._put("dev_machine", machine_id)
        return {"id": machine_id, "host_label": host_label}

    def create_machine_token(
        self,
        user_id: str,
        workspace_id: str,
        raw: str,
        *,
        host_label: str = "contract-host",
        dev_machine_id: str | None = None,
    ) -> dict[str, Any]:
        """Seed an ``mt_`` token whose hash matches the server's scheme.

        Requires the test ``SECRET_KEY`` to equal the server's (see
        ``_harness.tokens``); the HTTP assertions that follow are still real.
        """
        token_id = _uid()
        self.db.execute(
            """INSERT INTO machine_token
               (id, user_id, workspace_id, dev_machine_id, host_label,
                token_hash, token_fingerprint, label, is_service, created_at)
               VALUES (%s,%s,%s,%s,%s,%s,%s,'contract-test',true,now())""",
            (
                token_id,
                user_id,
                workspace_id,
                dev_machine_id,
                host_label,
                hash_token(raw, self.secret_key),
                token_fingerprint(raw),
            ),
        )
        self._put("machine_token", token_id)
        return {"id": token_id, "token": raw}

    def enroll_runner(
        self,
        owner_id: str,
        workspace_id: str,
        pod_id: str,
        enrollment_raw: str,
        *,
        name: str | None = None,
    ) -> dict[str, Any]:
        """An unenrolled runner row holding a known one-time enrollment token."""
        self._n += 1
        runner_id = _uid()
        runner_name = name or f"runner-{self.tag}-{self._n}"[:120]
        self.db.execute(
            """INSERT INTO runner
               (id, owner_id, workspace_id, pod_id, name, host_label,
                provisioning, visibility, status, capabilities,
                os, arch, runner_version,
                refresh_token_hash, refresh_token_fingerprint,
                refresh_token_generation, previous_refresh_token_hash,
                access_token_signing_key_version,
                enrollment_token_hash, enrollment_token_fingerprint,
                enrolled_at, revoked_at, revoked_reason,
                dev_machine_id, dev_metadata, protocol_version,
                created_at, updated_at)
               VALUES (%s,%s,%s,%s,%s,'', 'manual',0,'offline','[]',
                       '','','',
                       '','',0,'',1,
                       %s,%s,
                       NULL,NULL,'',
                       NULL,'{}',1,
                       now(),now())""",
            (
                runner_id,
                owner_id,
                workspace_id,
                pod_id,
                runner_name,
                hash_token(enrollment_raw, self.secret_key),
                token_fingerprint(enrollment_raw),
            ),
        )
        self._put("runner", runner_id)
        return {"id": runner_id, "name": runner_name, "enrollment_token": enrollment_raw}

    def create_daemon_run(
        self,
        owner_id: str,
        workspace_id: str,
        pod_id: str,
        runner_id: str,
        *,
        status: str = "assigned",
    ) -> dict[str, Any]:
        """A daemon-owned run row (``agent_run`` with a runner binding).

        Named apart from :meth:`create_agent_run` (the work-item-bound
        factory owned by the dispatch suite): same table, disjoint columns.
        """
        run_id = _uid()
        self.db.execute(
            """INSERT INTO agent_run
               (id, workspace_id, owner_id, created_by_id, pod_id, runner_id,
                status, prompt, trigger, executor_kind, run_config,
                required_capabilities, thread_id, agent_metadata, tool_plan,
                usage, dispatch_attempts, error_details, failure_reason,
                llm_model,
                cancel_reason, phase_kind, pin_kind, work_type,
                created_at)
               VALUES (%s,%s,%s,%s,%s,%s,
                       %s,'','direct','local_runner','{}',
                       '[]','{}','{}','{}',
                       '{}',0,'{}','','',
                       '','','locality','',
                       now())""",
            (run_id, workspace_id, owner_id, owner_id, pod_id, runner_id, status),
        )
        self._put("agent_run", run_id)
        return {"id": run_id, "status": status}

    def create_chat_session(
        self,
        workspace_id: str,
        runner_id: str,
        pod_id: str,
        created_by_id: str,
        *,
        status: str = "open",
    ) -> dict[str, Any]:
        session_id = _uid()
        self.db.execute(
            """INSERT INTO agent_chat_session
               (id, workspace_id, runner_id, created_by_id, pod_id,
                status, agent_kind, local_thread_id, local_session_id,
                cwd, model, active_turn_id, close_requested, error,
                created_at, updated_at)
               VALUES (%s,%s,%s,%s,%s,%s,'','','','','','',false,'',now(),now())""",
            (session_id, workspace_id, runner_id, created_by_id, pod_id, status),
        )
        self._put("agent_chat_session", session_id)
        return {"id": session_id}

    def create_chat_message(
        self,
        session_id: str,
        *,
        role: str = "user",
        content: str = "hello",
        msg_status: str = "completed",
        seq: int = 1,
    ) -> dict[str, Any]:
        message_id = _uid()
        self.db.execute(
            """INSERT INTO agent_chat_message
               (id, session_id, role, content, content_parts, status,
                local_item_id, local_turn_id, seq, created_at)
               VALUES (%s,%s,%s,%s,'[]',%s,'','',%s,now())""",
            (message_id, session_id, role, content, msg_status, seq),
        )
        self._put("agent_chat_message", message_id)
        return {"id": message_id}


# --- PIDASHCONV-83 (app project/state/estimate oracle) ---
# Union with the baseline above (see workpad for the full rationale).
def _now_iso() -> str:
    return datetime.now(timezone.utc).isoformat()


def _tag8() -> str:
    return uuid.uuid4().hex[:8]


# 600000 matches Django 4.2's PBKDF2PasswordHasher. Task suites seed unusable
# passwords; HTTP suites seed a known one (sessions are forged, never verified).
PBKDF2_ITERATIONS = 600000


def password_hash(password: str) -> str:
    salt = secrets.token_hex(11)[:22]
    digest = hashlib.pbkdf2_hmac("sha256", password.encode(), salt.encode(), PBKDF2_ITERATIONS)
    return "pbkdf2_sha256$%d$%s$%s" % (
        PBKDF2_ITERATIONS, salt, base64.b64encode(digest).decode("ascii").strip())


def user(conn, username: str, **over) -> dict:
    tag = _tag8()
    values = {
        "username": f"{username}-{tag}",
        "email": f"{username}-{tag}@example.com",
        "password": password_hash("contract-suite-password"),
        "display_name": username,
        "first_name": "",
        "last_name": "",
        "avatar": "",
        "date_joined": _now_iso(),
        "is_active": True,
        "last_location": "",
        "created_location": "",
        "is_superuser": False,
        "is_managed": False,
        "is_password_expired": False,
        "is_staff": False,
        "is_email_verified": False,
        "is_password_autoset": False,
        "token": "",
        "user_timezone": "UTC",
        "last_login_ip": "127.0.0.1",
        "last_logout_ip": "127.0.0.1",
        "last_login_medium": "email",
        "last_login_uagent": "",
        "is_bot": False,
        "is_email_valid": True,
        "is_password_reset_required": False,
    }
    values.update(over)
    return insert_row(conn, "users", values)


def workspace(conn, slug: str, owner_id, **over) -> dict:
    values = {
        "name": f"contract {slug}",
        "slug": f"{slug}-{uuid.uuid4().hex[:8]}",
        "owner_id": str(owner_id),
        "timezone": "UTC",
        "background_color": "#FFFFFF",
    }
    values.update(over)
    return insert_row(conn, "workspaces", values)


def webhook(conn, workspace_id, url: str, **flags) -> dict:
    values = {
        "workspace_id": str(workspace_id),
        "url": url,
        "is_active": True,
        "secret_key": uuid.uuid4().hex,
        "project": False,
        "issue": False,
        "module": False,
        "cycle": False,
        "issue_comment": False,
        "is_internal": False,
        "version": "v1",
    }
    values.update(flags)
    return insert_row(conn, "webhooks", values)


def issue_chain(conn, slug: str) -> dict:
    """user → workspace → project → state → issue. Returns dict of rows.

    Every NOT NULL projects/states/issues column without a database
    default must be present (Django field ``default=`` is Python-side
    only). Values mirror the model defaults in db/models/{project,
    state, issue}.py.
    """
    owner = user(conn, f"contract-{slug}-owner")
    ws = workspace(conn, f"contract{slug}", owner["id"])
    project = insert_row(
        conn,
        "projects",
        {
            "workspace_id": str(ws["id"]),
            "name": f"contract {slug}",
            "description": "",
            "context": "",
            "identifier": "CT",
            "network": 2,
            "module_view": False,
            "cycle_view": False,
            "issue_views_view": False,
            "page_view": True,
            "intake_view": False,
            "is_time_tracking_enabled": False,
            "is_issue_type_enabled": False,
            "is_default": False,
            "guest_view_all_features": False,
            "members_can_edit_states": True,
            "archive_in": 0,
            "close_in": 0,
            "logo_props": {},
            "timezone": "UTC",
            "repo_url": "",
            "base_branch": "main",
            "agent_default_interval_seconds": 10800,
            "agent_default_max_ticks": 10,
            "agent_review_default_interval_seconds": 10800,
            "agent_test_default_interval_seconds": 10800,
            "agent_ticking_enabled": True,
            "default_agent_executor": "local_runner",
            "dedicated_runner_lost_action": "fail_to_backlog",
        },
    )
    state = insert_row(
        conn,
        "states",
        {
            "project_id": str(project["id"]),
            "workspace_id": str(ws["id"]),
            "name": "Contract",
            "description": "",
            "color": "#000000",
            "slug": "",
            "group": "backlog",
            "sequence": 65535,
            "is_triage": False,
            "default": False,
        },
    )
    issue = insert_row(
        conn,
        "issues",
        {
            "workspace_id": str(ws["id"]),
            "project_id": str(project["id"]),
            "state_id": str(state["id"]),
            "name": "contract issue",
            "description_json": {},
            "description_html": "<p></p>",
            "priority": "none",
            "complexity_score": 0,
            "sequence_id": 1,
            "is_draft": False,
            "sort_order": 65535,
            "git_work_branch": "",
            "workpad": "",
        },
    )
    return {"owner": owner, "workspace": ws, "project": project,
            "state": state, "issue": issue}


def bulk_issues(conn, slug: str, n: int) -> dict:
    """One workspace with ``n`` live issues for the version backfills.

    PIDASHCONV-1294: the description-version sync writes one multi-row
    INSERT per workspace group, so the bind-param cap only bites with
    thousands of live issues in a single workspace. Seeds via
    ``issue_chain`` plus full-row duplication (``issues`` carries no
    unique constraints, so copies are safe). Every issue gets
    ``created_by_id`` so owner resolution never needs the project-admin
    fallback. Returns the chain plus ``pre_total`` (live issues present
    before seeding, for the sync ``offset``).
    """
    with conn.cursor(row_factory=dict_row) as cur:
        cur.execute("SELECT COUNT(*) AS n FROM issues WHERE deleted_at IS NULL")
        pre_total = cur.fetchone()["n"]
    chain = issue_chain(conn, slug)
    owner_id = chain["owner"]["id"]
    project_member(conn, chain["project"]["id"], chain["workspace"]["id"], owner_id)
    with conn.cursor() as cur:
        cur.execute(
            "UPDATE issues SET created_by_id = %s::uuid WHERE id = %s::uuid",
            (str(owner_id), str(chain["issue"]["id"])),
        )
        cur.execute(
            "SELECT * FROM issues WHERE id = %s::uuid", (str(chain["issue"]["id"]),)
        )
        cols = [d.name for d in cur.description]
        template = dict(zip(cols, cur.fetchone()))
    col_sql = ", ".join(f'"{c}"' for c in cols)
    placeholders = ", ".join(["%s"] * len(cols))
    batch = []
    for _ in range(n - 1):
        row = dict(template)
        row["id"] = uuid.uuid4()
        batch.append(
            tuple(Json(v) if isinstance(v, dict) else v for v in (row[c] for c in cols))
        )
    with conn.cursor() as cur:
        cur.executemany(
            f"INSERT INTO issues ({col_sql}) VALUES ({placeholders})", batch
        )
    chain["pre_total"] = pre_total
    return chain


# ---------------------------------------------------------------------------
# Cycle / module / comment / intake seeds (PIDASHCONV-1105 webhooks fan-out)
# ---------------------------------------------------------------------------

def cycle(conn, workspace_id, project_id, owned_by_id, name="C1", **extra) -> dict:
    values = {
        "workspace_id": str(workspace_id),
        "project_id": str(project_id),
        "owned_by_id": str(owned_by_id),
        "name": name,
        "description": "",
        "logo_props": {},
        "progress_snapshot": {},
        "sort_order": 65535,
        "timezone": "UTC",
        "version": 1,
        "view_props": {},
    }
    values.update(extra)
    return insert_row(conn, "cycles", values)


def cycle_issue(conn, workspace_id, project_id, cycle_id, issue_id, **extra) -> dict:
    values = {
        "workspace_id": str(workspace_id),
        "project_id": str(project_id),
        "cycle_id": str(cycle_id),
        "issue_id": str(issue_id),
    }
    values.update(extra)
    return insert_row(conn, "cycle_issues", values)


def module(conn, workspace_id, project_id, name="M1", **extra) -> dict:
    values = {
        "workspace_id": str(workspace_id),
        "project_id": str(project_id),
        "name": name,
        "description": "",
        "logo_props": {},
        "sort_order": 65535,
        "status": "planned",
        "view_props": {},
    }
    values.update(extra)
    return insert_row(conn, "modules", values)


def module_issue(conn, workspace_id, project_id, module_id, issue_id, **extra) -> dict:
    values = {
        "workspace_id": str(workspace_id),
        "project_id": str(project_id),
        "module_id": str(module_id),
        "issue_id": str(issue_id),
    }
    values.update(extra)
    return insert_row(conn, "module_issues", values)


def issue_comment(conn, workspace_id, project_id, issue_id, **extra) -> dict:
    values = {
        "workspace_id": str(workspace_id),
        "project_id": str(project_id),
        "issue_id": str(issue_id),
        "access": "EXTERNAL",
        "attachments": [],
        "comment_html": "<p>hi</p>",
        "comment_json": {},
        "comment_stripped": "hi",
        "labels": [],
        "speaker_label": "",
        "speaker_type": "human",
    }
    values.update(extra)
    return insert_row(conn, "issue_comments", values)


def intake(conn, workspace_id, project_id, name="intake", is_default=True, **extra) -> dict:
    values = {
        "workspace_id": str(workspace_id),
        "project_id": str(project_id),
        "name": name,
        "description": "",
        "is_default": is_default,
        "logo_props": {},
        "view_props": {},
    }
    values.update(extra)
    return insert_row(conn, "intakes", values)


def intake_issue(conn, workspace_id, project_id, intake_id, issue_id, **extra) -> dict:
    values = {
        "workspace_id": str(workspace_id),
        "project_id": str(project_id),
        "intake_id": str(intake_id),
        "issue_id": str(issue_id),
        "extra": {},
        "status": 1,
    }
    values.update(extra)
    return insert_row(conn, "intake_issues", values)


def email_log(conn, receiver_id, actor_id, entity_id: str, **extra) -> dict:
    values = {
        "receiver_id": str(receiver_id),
        "triggered_by_id": str(actor_id),
        "entity_identifier": entity_id,
        "entity_name": "issue",
        "entity": "issue",
        # activity_time is required: the send task parses it for the
        # template and raises without it. ISO text (not datetime): this
        # dict is stored via Json(), which cannot serialize datetimes.
        "data": {
            "issue_activity": {
                "field": "state",
                "old_value": "a",
                "new_value": "b",
                "activity_time": _now_iso(),
            }
        },
    }
    values.update(extra)
    return insert_row(conn, "email_notification_logs", values)


def workspace_member(conn, workspace_id, user_id, role: int = 20, **over) -> dict:
    values = {
        "workspace_id": str(workspace_id),
        "member_id": str(user_id),
        "role": role,
        "is_active": True,
        "view_props": {},
        "default_props": {},
        "issue_props": {},
        "explored_features": {},
        "getting_started_checklist": {},
        "tips": {},
    }
    values.update(over)
    return insert_row(conn, "workspace_members", values)


def project(conn, workspace_id, name: str = "Contract Project", **over) -> dict:
    tag = _tag8()
    values = {
        "name": "%s %s" % (name, tag),
        "identifier": "CP%s" % tag.upper(),
        "description": "",
        "context": "",
        "network": 0,
        "workspace_id": str(workspace_id),
        "cycle_view": False,
        "module_view": False,
        "issue_views_view": False,
        "page_view": False,
        "intake_view": False,
        "archive_in": 0,
        "close_in": 0,
        "logo_props": {},
        "is_time_tracking_enabled": False,
        "is_issue_type_enabled": False,
        "guest_view_all_features": False,
        "timezone": "UTC",
        "members_can_edit_states": False,
        "repo_url": "",
        "base_branch": "",
        "agent_default_interval_seconds": 0,
        "agent_default_max_ticks": 0,
        "agent_ticking_enabled": False,
        "is_default": False,
        "agent_review_default_interval_seconds": 0,
        "default_agent_executor": "",
        "dedicated_runner_lost_action": "fail_to_backlog",
        "agent_test_default_interval_seconds": 0,
        "default_work_type": "software",
    }
    values.update(over)
    return insert_row(conn, "projects", values)


def project_member(
    conn, project_id, workspace_id, user_id, role: int = 20, **over
) -> dict:
    values = {
        "project_id": str(project_id),
        "workspace_id": str(workspace_id),
        "member_id": str(user_id),
        "role": role,
        "is_active": True,
        "view_props": {},
        "default_props": {},
        "preferences": {},
        "sort_order": 0.0,
    }
    values.update(over)
    return insert_row(conn, "project_members", values)


def issue_subscriber(conn, project_id, workspace_id, issue_id, user_id, **over) -> dict:
    """One ``issue_subscribers`` row (PIDASHCONV-1276 closed_to oracle)."""
    values = {
        "project_id": str(project_id),
        "workspace_id": str(workspace_id),
        "issue_id": str(issue_id),
        "subscriber_id": str(user_id),
    }
    values.update(over)
    return insert_row(conn, "issue_subscribers", values)


def notification_preference(conn, user_id, **over) -> dict:
    """One ``user_notification_preferences`` row, all flags on (PIDASHCONV-1276).

    ``notifications`` looks the row up with ``.get(user_id=...)`` — a
    missing row raises inside the task's broad ``except`` and no
    notification is written — so every notified subscriber needs one.
    """
    values = {
        "user_id": str(user_id),
        "property_change": True,
        "state_change": True,
        "comment": True,
        "mention": True,
        "issue_completed": True,
    }
    values.update(over)
    return insert_row(conn, "user_notification_preferences", values)


def project_user_property(conn, project_id, workspace_id, user_id, **over) -> dict:
    values = {
        "project_id": str(project_id),
        "workspace_id": str(workspace_id),
        "user_id": str(user_id),
        "display_properties": {},
        "display_filters": {},
        "filters": {},
        "rich_filters": {},
        "preferences": {},
        "sort_order": 0.0,
    }
    values.update(over)
    return insert_row(conn, "project_user_properties", values)


def state(
    conn, project_id, workspace_id, name: str = "Contract State", **over
) -> dict:
    tag = _tag8()
    values = {
        "name": "%s %s" % (name, tag),
        "description": "",
        "color": "#000000",
        "slug": "ct-state-%s" % tag,
        "project_id": str(project_id),
        "workspace_id": str(workspace_id),
        "sequence": 1.0,
        "group": "unstarted",
        "default": False,
        "is_triage": False,
    }
    values.update(over)
    return insert_row(conn, "states", values)


def estimate(conn, project_id, workspace_id, name: str = "Contract Estimate", **over) -> dict:
    tag = _tag8()
    values = {
        "name": "%s %s" % (name, tag),
        "description": "",
        "project_id": str(project_id),
        "workspace_id": str(workspace_id),
        "type": "points",
        "last_used": False,
    }
    values.update(over)
    return insert_row(conn, "estimates", values)


def estimate_point(
    conn, estimate_id, project_id, workspace_id, key: int = 1, value: str = "1", **over
) -> dict:
    values = {
        "estimate_id": str(estimate_id),
        "project_id": str(project_id),
        "workspace_id": str(workspace_id),
        "key": key,
        "value": value,
        "description": "",
    }
    values.update(over)
    return insert_row(conn, "estimate_points", values)


def project_invite(conn, project_id, workspace_id, email: str | None = None, **over) -> dict:
    tag = _tag8()
    values = {
        "email": email or "invite-%s@example.com" % tag,
        "accepted": False,
        "token": uuid.uuid4().hex,
        "role": 15,
        "project_id": str(project_id),
        "workspace_id": str(workspace_id),
    }
    values.update(over)
    return insert_row(conn, "project_member_invites", values)


def workspace_invite(conn, workspace_id, email: str | None = None, **over) -> dict:
    """One WorkspaceMemberInvite row (PIDASHCONV-1104).

    Mirrors ``project_invite`` for the workspace table (no project_id).
    Pass ``created_by_id=`` to pin the invite-task audit wipe: the worker's
    ``invite.save()`` NULLs both audit columns.
    """
    tag = _tag8()
    values = {
        "email": email or "invite-%s@example.com" % tag,
        "accepted": False,
        "token": uuid.uuid4().hex,
        "role": 15,
        "workspace_id": str(workspace_id),
    }
    values.update(over)
    return insert_row(conn, "workspace_member_invites", values)
