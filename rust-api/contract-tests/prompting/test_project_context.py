"""Prompt previews use project_context with the description fallback (PDASHOSS01-294).

Django has no project_context field (DIFF-85); these cases pin the Rust
behaviour only.
"""

import pytest

from _harness.diffs import is_rust

pytestmark = pytest.mark.contract


def _preview_url(tenant, kind):
    return (f"/api/workspaces/{tenant['workspace']['slug']}"
            f"/prompts/{kind}/preview")


def _set_context(seed, project_id, context):
    with seed.conn.cursor() as cur:
        cur.execute(
            "UPDATE projects SET settings = %s::jsonb WHERE id = %s",
            ('{"project_context": "%s"}' % context.replace('"', '\\"'),
             project_id),
        )


def test_preview_uses_context_and_hides_description(api, seed, tenant_a,
                                                    project_a, issue_a,
                                                    write_a):
    if not is_rust():
        pytest.skip("project_context is Rust-only (DIFF-85)")
    with seed.conn.cursor() as cur:
        cur.execute(
            "UPDATE projects SET description = %s WHERE id = %s",
            ("Human summary only.", project_a),
        )
    _set_context(seed, project_a, "Never push to main.")
    for kind in ("coding-task", "review", "test"):
        r = api.post(_preview_url(tenant_a, kind), headers=write_a,
                     json={"issue_id": str(issue_a)})
        assert r.status_code == 200, r.text
        prompt = r.json()["prompt"]
        assert "Never push to main." in prompt
        assert "Human summary only." not in prompt


def test_preview_falls_back_to_description_when_unset(api, seed, tenant_a,
                                                      project_a, issue_a,
                                                      write_a):
    if not is_rust():
        pytest.skip("project_context is Rust-only (DIFF-85)")
    with seed.conn.cursor() as cur:
        cur.execute(
            "UPDATE projects SET description = %s, settings = '{}'::jsonb "
            "WHERE id = %s",
            ("Human summary only.", project_a),
        )
    for kind in ("coding-task", "review", "test"):
        r = api.post(_preview_url(tenant_a, kind), headers=write_a,
                     json={"issue_id": str(issue_a)})
        assert r.status_code == 200, r.text
        assert "Human summary only." in r.json()["prompt"]


def test_preview_empty_context_hides_description(api, seed, tenant_a,
                                                 project_a, issue_a, write_a):
    if not is_rust():
        pytest.skip("project_context is Rust-only (DIFF-85)")
    with seed.conn.cursor() as cur:
        cur.execute(
            "UPDATE projects SET description = %s WHERE id = %s",
            ("Human summary only.", project_a),
        )
    _set_context(seed, project_a, "")
    r = api.post(_preview_url(tenant_a, "coding-task"), headers=write_a,
                 json={"issue_id": str(issue_a)})
    assert r.status_code == 200, r.text
    prompt = r.json()["prompt"]
    assert "Human summary only." not in prompt
    assert "Project context:" not in prompt


def test_scheduler_preview_labels_project_context(api, seed, tenant_a,
                                                  project_a, binding_a,
                                                  write_a):
    if not is_rust():
        pytest.skip("project_context is Rust-only (DIFF-85)")
    with seed.conn.cursor() as cur:
        cur.execute(
            "UPDATE projects SET description = %s WHERE id = %s",
            ("Human summary only.", project_a),
        )
    _set_context(seed, project_a, "Never push to main.")
    r = api.post(_preview_url(tenant_a, "scheduler"), headers=write_a,
                 json={"binding_id": str(binding_a)})
    assert r.status_code == 200, r.text
    prompt = r.json()["prompt"]
    assert "- Project context: Never push to main." in prompt
    assert "Human summary only." not in prompt
