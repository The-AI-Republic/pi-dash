# Copyright (c) Open Dash contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
"""Seed the journey suite's world into a migrated scratch database.

Seeds one workspace with a project, workflow states, an admin user (for the
web and the CLI) and a second member (for assignee pickers), an API token and a second
project for the move flows. Everything is written with
the repo's shared contract harness (``rust-api/contract-tests/_harness``),
against the checkout named by ``JOURNEY_TARGET_REPO`` (default: the checkout
this script lives in).

Environment:
  DATABASE_URL        scratch database of the stack under test
  JOURNEY_SEED_FILE   where to write the seeded world as JSON
  JOURNEY_TARGET_REPO checkout whose ``_harness`` is used (optional)
"""

from __future__ import annotations

import json
import os
import sys
import uuid
from pathlib import Path


def _add_harness_path() -> None:
    here = Path(__file__).resolve()
    suite_repo = here.parents[3]  # rust-api/scripts/journey/seed.py -> repo root
    target = Path(os.environ.get("JOURNEY_TARGET_REPO") or suite_repo).resolve()
    candidates = [target / "rust-api" / "contract-tests", suite_repo / "rust-api" / "contract-tests"]
    for candidate in candidates:
        if (candidate / "_harness" / "seed.py").is_file():
            sys.path.insert(0, str(candidate))
            return
    raise SystemExit("journey seed: no contract-tests/_harness found (set JOURNEY_TARGET_REPO)")


_add_harness_path()

from _harness.db import LazyDatabase  # noqa: E402
from _harness.seed import PASSWORD, Seeder, SeedTracker  # noqa: E402

ADMIN_EMAIL = "journey-admin@example.test"
MEMBER_EMAIL = "journey-member@example.test"
ADMIN_NAME = "Journey Admin"
MEMBER_NAME = "Journey Member"

STATES = [
    ("Backlog", "backlog", True),
    ("Todo", "unstarted", False),
    ("In Progress", "started", False),
    ("In Review", "review", False),
    ("Done", "completed", False),
    ("Cancelled", "cancelled", False),
]


def seed_profile(db, user_id: str) -> None:
    """Create an onboarded profile so the web app skips the onboarding funnel."""
    db.execute(
        """INSERT INTO profiles (created_at, updated_at, id, theme,
            is_tour_completed, onboarding_step, is_onboarded,
            billing_address_country, has_billing_address, company_name,
            user_id, is_mobile_onboarded, mobile_onboarding_step,
            mobile_timezone_auto_set, language, is_smooth_cursor_enabled,
            start_of_the_week, is_app_rail_docked, background_color, goals,
            has_marketing_email_consent, is_navigation_tour_completed,
            is_subscribed_to_changelog, notification_view_mode,
            product_tour, settings)
           VALUES (now(), now(), %s, '{}', true,
            '{"profile_complete": true, "workspace_create": true, '
            '"workspace_join": true, "workspace_invite": true}', true,
            'INDIA', false, '', %s, false, '{}', false, 'en', false, 0, true,
            '#ffffff', '{}', false, true, false, 'full',
            '{"work_items": false, "cycles": false, "modules": false, '
            '"intake": false, "pages": false}', '{}')""",
        (str(uuid.uuid4()), user_id),
    )


def main() -> int:
    database_url = os.environ.get("DATABASE_URL")
    if not database_url:
        raise SystemExit("journey seed: DATABASE_URL is not set")
    out_file = os.environ.get("JOURNEY_SEED_FILE")
    if not out_file:
        raise SystemExit("journey seed: JOURNEY_SEED_FILE is not set")

    password = os.environ.get("JOURNEY_PASSWORD") or PASSWORD
    seed_api_token = os.environ.get("JOURNEY_SEED_API_TOKEN")

    db = LazyDatabase(database_url)
    tracker = SeedTracker(db)
    seeder = Seeder(db, tracker, tag="jrn")
    try:
        seeder.ensure_instance()

        admin = seeder.create_user(email=ADMIN_EMAIL, password=password)
        member = seeder.create_user(email=MEMBER_EMAIL, password=password)
        seed_profile(db, admin["id"])
        seed_profile(db, member["id"])
        db.execute("UPDATE users SET display_name = %s WHERE id = %s", (ADMIN_NAME, admin["id"]))
        db.execute("UPDATE users SET display_name = %s WHERE id = %s", (MEMBER_NAME, member["id"]))

        workspace = seeder.create_workspace(admin["id"], name="Journey Workspace")
        seeder.create_workspace_member(workspace["id"], admin["id"], role=20)
        seeder.create_workspace_member(workspace["id"], member["id"], role=15)

        project = seeder.create_project(workspace["id"], name="Journey Project")
        other_project = seeder.create_project(workspace["id"], name="Journey Destination")
        for p in (project, other_project):
            seeder.create_project_member(workspace["id"], p["id"], admin["id"], role=20)
            seeder.create_project_member(workspace["id"], p["id"], member["id"], role=15)
            # The shared seeder defaults the optional views off; the journey
            # suite exercises cycles, modules, issues and pages, so every
            # feature the seeded projects are expected to offer is on.
            db.execute(
                "UPDATE projects SET cycle_view = true, module_view = true, "
                "issue_views_view = true, page_view = true, intake_view = true WHERE id = %s",
                (p["id"],),
            )

        states: dict[str, str] = {}
        for index, (name, group, is_default) in enumerate(STATES, start=1):
            state = seeder.create_state(workspace["id"], project["id"], name=name, group=group)
            db.execute(
                'UPDATE states SET sequence = %s, "default" = %s WHERE id = %s',
                (index, is_default, state["id"]),
            )
            states[name] = state["id"]
        # The destination project needs its own workflow states (move keeps
        # the issue's state by name, creating it when absent).
        for index, (name, group, is_default) in enumerate(STATES, start=1):
            state = seeder.create_state(workspace["id"], other_project["id"], name=name, group=group)
            db.execute(
                'UPDATE states SET sequence = %s, "default" = %s WHERE id = %s',
                (index, is_default, state["id"]),
            )

        token = seeder.create_api_token(admin["id"], workspace["id"], label="journey")
        if seed_api_token:
            db.execute("UPDATE api_tokens SET token = %s WHERE id = %s", (seed_api_token, token["id"]))

        world = {
            "email": ADMIN_EMAIL,
            "admin_name": ADMIN_NAME,
            "admin_id": admin["id"],
            "member_email": MEMBER_EMAIL,
            "member_name": MEMBER_NAME,
            "member_id": member["id"],
            "workspace_id": workspace["id"],
            "workspace_slug": workspace["slug"],
            "workspace_name": "Journey Workspace",
            "project_id": project["id"],
            "project_identifier": project["identifier"],
            "project_name": "Journey Project",
            "other_project_id": other_project["id"],
            "other_project_identifier": other_project["identifier"],
            "other_project_name": "Journey Destination",
            "states": states,
        }
        Path(out_file).write_text(json.dumps(world, indent=2) + "\n", encoding="utf-8")
        print(f"journey seed: seeded workspace {workspace['slug']} project {project['identifier']}")
        return 0
    finally:
        db.close()


if __name__ == "__main__":
    raise SystemExit(main())
