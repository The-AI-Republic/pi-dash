"""Contract tests: project-level GitHub binding (bind/status/toggle/unbind).

Paths (``app/urls/integration.py``):
  POST   /api/workspaces/<slug>/projects/<id>/github/bind/
  GET    /api/workspaces/<slug>/projects/<id>/github/
  PATCH  /api/workspaces/<slug>/projects/<id>/github/
  DELETE /api/workspaces/<slug>/projects/<id>/github/

Bind verification calls api.github.com, so the suite pins the offline
branches (validation 400s, not-connected 409, permission 403s) plus the full
status/toggle/unbind lifecycle on SQL-seeded ``github_repository_syncs``
rows. The bind-success shape is covered by the Django test-client suite with
a mocked client; the success-path column contract is the seeded row itself.
"""

from __future__ import annotations

import pytest

from _harness.diffs import expect

from .conftest import ANON, DENIED, proj_url


def _dual_write_binding(seeder, world):
    """Mid-sunset state (DIFF-77): the legacy sync and the git binding.

    Django's github routes read the legacy GithubRepositorySync; Rust's read
    the generic git binding (PDASHOSS01-358). A project bound during the
    dual-write sunset carries both rows.
    """
    ws_id, proj_id = world["workspace"]["id"], world["project"]["id"]
    owner_id = world["owner"]["id"]
    wi = seeder.create_workspace_integration(ws_id, owner_id)
    sync = seeder.create_github_repo_sync(ws_id, proj_id, owner_id, wi["id"])
    account = seeder.create_git_provider_account(ws_id)
    repo = seeder.create_git_repository()
    binding = seeder.create_git_binding(ws_id, proj_id, owner_id, repo["id"], account["id"])
    return sync, binding, repo


pytestmark = pytest.mark.contract


def test_bind_missing_url(admin, world):
    response = admin.post(proj_url(world, "github", "bind"), json={})
    assert response.status_code == 400
    assert response.json() == {"error": "repo_url is required"}


def test_bind_non_github_url(admin, world):
    response = admin.post(
        proj_url(world, "github", "bind"), json={"repo_url": "https://gitlab.com/o/r"}
    )
    assert response.status_code == 400
    assert response.json() == {
        "error": "Only github.com URLs are supported (e.g. https://github.com/owner/repo)"
    }


def test_bind_not_connected(admin, world):
    response = admin.post(
        proj_url(world, "github", "bind"), json={"repo_url": "https://github.com/o/r"}
    )
    assert response.status_code == 409
    assert response.json() == {"error": "Workspace GitHub integration is not connected"}


def test_bind_member_denied(member_client, world):
    response = member_client.post(
        proj_url(world, "github", "bind"), json={"repo_url": "https://github.com/o/r"}
    )
    assert response.status_code == 403
    assert response.json() == DENIED


def test_bind_cross_tenant_project_denied(other_admin, world, other_world):
    response = other_admin.post(
        proj_url(world, "github", "bind"), json={"repo_url": "https://github.com/o/r"}
    )
    assert response.status_code == 403
    assert response.json() == DENIED


def test_status_unbound(admin, world):
    response = admin.get(proj_url(world, "github"))
    assert response.status_code == 200
    assert response.json() == {"bound": False}


def test_status_cross_tenant_project_does_not_leak(admin, world, other_world):
    # PROJECT-level permission runs before the view: a project from another
    # tenant is denied, never leaked.
    response = admin.get(
        f"/api/workspaces/{world['workspace']['slug']}"
        f"/projects/{other_world['project']['id']}/github/"
    )
    assert response.status_code == 403
    assert response.json() == DENIED


def test_status_bound_shape(admin, world, seeder, db):
    sync, binding, repo = _dual_write_binding(seeder, world)
    git_repo = db.fetchone(
        "SELECT external_id, namespace, name, web_url FROM git_repositories WHERE id = %s",
        (repo["id"],),
    )
    response = admin.get(proj_url(world, "github"))
    assert response.status_code == 200
    # DIFF-77: Django renders the legacy sync, Rust the git binding.
    assert response.json() == expect(
        "DIFF-77",
        django={
            "bound": True,
            "id": sync["id"],
            "repository": {
                "id": sync["repository_id"],
                "owner": sync["owner"],
                "name": sync["name"],
                "url": sync["url"],
            },
            "is_sync_enabled": False,
            "last_synced_at": None,
            "last_sync_error": "",
        },
        rust={
            "bound": True,
            "id": binding["id"],
            "repository": {
                "id": git_repo["external_id"],
                "owner": git_repo["namespace"],
                "name": git_repo["name"],
                "url": git_repo["web_url"],
            },
            "is_sync_enabled": False,
            "last_synced_at": None,
            "last_sync_error": "",
        },
    )


def _legacy_only_sync(seeder, world):
    """A project whose only GitHub row is the legacy sync (DIFF-77).

    Django still reads it; Rust reads only the generic git binding and must
    not fall back to the legacy row (for example after a Rust unbind, which
    leaves it in place).
    """
    wi = seeder.create_workspace_integration(world["workspace"]["id"], world["owner"]["id"])
    return seeder.create_github_repo_sync(
        world["workspace"]["id"], world["project"]["id"], world["owner"]["id"], wi["id"]
    )


def test_status_legacy_only(admin, world, seeder):
    sync = _legacy_only_sync(seeder, world)
    response = admin.get(proj_url(world, "github"))
    assert response.status_code == 200
    # DIFF-77: Django renders the legacy sync; Rust ignores it.
    assert response.json() == expect(
        "DIFF-77",
        django={
            "bound": True,
            "id": sync["id"],
            "repository": {
                "id": sync["repository_id"],
                "owner": sync["owner"],
                "name": sync["name"],
                "url": sync["url"],
            },
            "is_sync_enabled": False,
            "last_synced_at": None,
            "last_sync_error": "",
        },
        rust={"bound": False},
    )


def test_patch_legacy_only(admin, world, seeder, db):
    sync = _legacy_only_sync(seeder, world)

    def legacy_enabled():
        return db.fetchval(
            "SELECT is_sync_enabled FROM github_repository_syncs WHERE id = %s", (sync["id"],)
        )

    enabled = admin.patch(proj_url(world, "github"), json={"enabled": True})
    # DIFF-77: Django toggles the legacy sync; Rust has no binding to toggle
    # and leaves the legacy row as seeded.
    assert (enabled.status_code, enabled.json()) == expect(
        "DIFF-77",
        django=(200, {"is_sync_enabled": True}),
        rust=(404, {"error": "No GitHub binding for this project"}),
    )
    assert legacy_enabled() is expect("DIFF-77", django=True, rust=False)

    db.execute(
        "UPDATE github_repository_syncs SET is_sync_enabled = true WHERE id = %s", (sync["id"],)
    )
    disabled = admin.patch(proj_url(world, "github"), json={"enabled": False})
    assert (disabled.status_code, disabled.json()) == expect(
        "DIFF-77",
        django=(200, {"is_sync_enabled": False}),
        rust=(404, {"error": "No GitHub binding for this project"}),
    )
    assert legacy_enabled() is expect("DIFF-77", django=False, rust=True)


def test_status_guest_reads(guest_client, world):
    response = guest_client.get(proj_url(world, "github"))
    assert response.status_code == 200
    assert response.json() == {"bound": False}


def test_patch_requires_bool(admin, world):
    response = admin.patch(proj_url(world, "github"), json={"enabled": "yes"})
    assert response.status_code == 400
    assert response.json() == {"error": "enabled (bool) is required"}


def test_patch_without_binding(admin, world):
    response = admin.patch(proj_url(world, "github"), json={"enabled": True})
    assert response.status_code == 404
    assert response.json() == {"error": "No GitHub binding for this project"}


def test_patch_toggle_roundtrip(admin, world, seeder, db):
    sync, binding, _repo = _dual_write_binding(seeder, world)

    def toggles():
        return (
            db.fetchval(
                "SELECT is_sync_enabled FROM github_repository_syncs WHERE id = %s", (sync["id"],)
            ),
            db.fetchval(
                "SELECT is_sync_enabled FROM git_repository_bindings WHERE id = %s", (binding["id"],)
            ),
        )

    enabled = admin.patch(proj_url(world, "github"), json={"enabled": True})
    assert enabled.status_code == 200
    assert enabled.json() == {"is_sync_enabled": True}
    assert admin.get(proj_url(world, "github")).json()["is_sync_enabled"] is True
    # DIFF-77: Django toggles the legacy sync and mirrors it onto the git
    # binding; Rust toggles only the binding and leaves the legacy row as
    # seeded (false).
    assert toggles() == expect("DIFF-77", django=(True, True), rust=(False, True))

    # Arm the legacy row so the disable proves which side writes it: Django
    # clears it, Rust must leave it alone.
    db.execute(
        "UPDATE github_repository_syncs SET is_sync_enabled = true WHERE id = %s", (sync["id"],)
    )
    disabled = admin.patch(proj_url(world, "github"), json={"enabled": False})
    assert disabled.status_code == 200
    assert disabled.json() == {"is_sync_enabled": False}
    assert toggles() == expect("DIFF-77", django=(False, False), rust=(True, False))


def test_patch_member_denied(member_client, world):
    response = member_client.patch(proj_url(world, "github"), json={"enabled": True})
    assert response.status_code == 403
    assert response.json() == DENIED


def test_delete_unbound(admin, world):
    response = admin.delete(proj_url(world, "github"))
    assert response.status_code == 200
    assert response.json() == {"bound": False}


def test_delete_bound_unbinds(admin, world, seeder):
    wi = seeder.create_workspace_integration(world["workspace"]["id"], world["owner"]["id"])
    seeder.create_github_repo_sync(
        world["workspace"]["id"], world["project"]["id"], world["owner"]["id"], wi["id"]
    )
    response = admin.delete(proj_url(world, "github"))
    assert response.status_code == 200
    assert response.json() == {"bound": False}
    assert admin.get(proj_url(world, "github")).json() == {"bound": False}


def test_delete_legacy_sync_soft_deletes_sync_bindings_and_children(admin, world, seeder, db):
    """PIDASHCONV-1466: legacy-sync DELETE soft-deletes the sync, the git
    bindings and every issue/comment child sync together.

    Django runs the whole unbind in one ``transaction.atomic()`` so the
    §6.8 lock rows release atomically with the unbind; a mid-unbind
    failure must leave the sync live, never half-unbind the project.
    Failure injection is impossible over HTTP, so this pins the joint
    success path on both backends.
    """
    ws_id, proj_id = world["workspace"]["id"], world["project"]["id"]
    owner_id = world["owner"]["id"]
    wi = seeder.create_workspace_integration(ws_id, owner_id)
    sync = seeder.create_github_repo_sync(ws_id, proj_id, owner_id, wi["id"])
    account = seeder.create_git_provider_account(ws_id)
    repo = seeder.create_git_repository()
    binding = seeder.create_git_binding(ws_id, proj_id, owner_id, repo["id"], account["id"])
    issue = seeder.create_issue(ws_id, proj_id, name="sync issue", sequence_id=201)
    comment = seeder.create_comment(ws_id, proj_id, issue["id"], owner_id)
    ghi = seeder.create_github_issue_sync(ws_id, proj_id, sync["id"], issue["id"])
    ghc = seeder.create_github_comment_sync(ws_id, proj_id, ghi["id"], comment["id"])
    gi = seeder.create_git_issue_sync(ws_id, proj_id, binding["id"], issue["id"])
    gc = seeder.create_git_comment_sync(ws_id, proj_id, gi["id"], comment["id"])

    response = admin.delete(proj_url(world, "github"))
    assert response.status_code == 200
    assert response.json() == {"bound": False}

    for table, row_id in (
        ("git_repository_bindings", binding["id"]),
        ("git_issue_syncs", gi["id"]),
        ("git_comment_syncs", gc["id"]),
    ):
        assert (
            db.fetchval(f"SELECT deleted_at FROM {table} WHERE id = %s", (row_id,)) is not None
        ), table
    # DIFF-77: Rust's unbind leaves the legacy github_* rows as they were;
    # Django soft-deletes them with the git rows.
    for table, row_id in (
        ("github_repository_syncs", sync["id"]),
        ("github_issue_syncs", ghi["id"]),
        ("github_comment_syncs", ghc["id"]),
    ):
        row = db.fetchone(f"SELECT deleted_at FROM {table} WHERE id = %s", (row_id,))
        assert row is not None, f"{table} row was hard-deleted"
        assert (row["deleted_at"] is not None) is expect("DIFF-77", django=True, rust=False), table


def test_delete_member_denied(member_client, world):
    response = member_client.delete(proj_url(world, "github"))
    assert response.status_code == 403
    assert response.json() == DENIED


def test_anonymous_rejected(anon, world):
    for response in (
        anon.get(proj_url(world, "github")),
        anon.post(proj_url(world, "github", "bind"), json={}),
        anon.patch(proj_url(world, "github"), json={}),
        anon.delete(proj_url(world, "github")),
    ):
        assert response.status_code == 401
        assert response.json() == ANON
