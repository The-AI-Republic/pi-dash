"""Compiled-template endpoint (PIDASHCONV-18, D-04).

Route (apps/api/pi_dash/prompting/urls.py):
  GET /api/workspaces/<slug>/prompts/<kind>/compiled?scope=

Also pins the installed-runner wire surface: the compiled coding-task
template carries the CLI instructions (pidash-cli section), which
installed runners consume once the run render fills `{{ cli }}`.
"""

from _harness.diffs import is_rust


def _compiled_url(tenant, kind, scope=None):
    url = (f"/api/workspaces/{tenant['workspace']['slug']}"
           f"/prompts/{kind}/compiled")
    return url + (f"?scope={scope}" if scope else "")


def test_compiled_shape(api, tenant_a, auth_a):
    r = api.get(_compiled_url(tenant_a, "coding-task"), headers=auth_a)
    assert r.status_code == 200, r.text
    body = r.json()
    assert body["kind"] == "coding-task"
    assert body["scope"] == "user"
    assert "{{ issue.identifier }}" in body["template_body"]
    # The per-section breakdown lives on the section-list endpoint.
    assert "sections" not in body


def test_compiled_runner_wire_compat(api, tenant_a, auth_a):
    """Installed runners execute the compiled prompt: the CLI wire docs
    (pidash-cli section) must ship inside it byte-identically."""
    r = api.get(_compiled_url(tenant_a, "coding-task"), headers=auth_a)
    assert r.status_code == 200, r.text
    template = r.json()["template_body"]
    # DIFF-61 (#3716): Rust sections write the CLI as `{{ cli }}`, which
    # the run render fills per runner version (`pidash` before 0.1.38,
    # `opendash` from it). The compiled body is the raw template, so it
    # carries the placeholder, never a literal CLI name.
    cli = "{{ cli }}" if is_rust() else "pidash"
    assert f"{cli} issue get" in template
    assert f"{cli} run yield" in template
    if is_rust():
        assert "pidash issue get" not in template
        # DIFF-61: the rewritten core points at on-demand `{{ cli }} docs`
        # and quotes the render-time freshness anchor.
        assert "{{ cli }} docs <topic>" in template
        assert "run.rendered_at" in template


def test_compiled_dedicated_runner_block(api, tenant_a, auth_a):
    """PDASHOSS01-350 (design §14.8): the pidash-cli section documents
    dedicated runners — when a dedicated runner is appropriate, the
    refusal/options behaviour, and that a sub-issue does not inherit
    its parent's runner."""
    r = api.get(_compiled_url(tenant_a, "coding-task"), headers=auth_a)
    assert r.status_code == 200, r.text
    template = r.json()["template_body"]
    if is_rust():
        # DIFF-61: the lean core dropped the long-form pods block; the
        # generated refusal and `pidash docs` own it now.
        assert "#### Pods and dedicated runners" not in template
        assert "--runner <name-or-UUID>" not in template
        assert "Commands that manage the runner itself are refused inside a run" in template
        return
    assert "#### Pods and dedicated runners" in template
    for fragment in (
        "--runner <name-or-UUID>",
        "--clear-runner",
        "--pod-once",
        "--assignable-for",
        "dispatch_wait",
        "There is no release for a dedicated run.",
        "A sub-issue does **not** inherit its parent's runner",
    ):
        assert fragment in template, fragment


def test_compiled_context_md_block(api, tenant_a, auth_a):
    """PIDASHCONV-1534: the pidash-cli section carries the two-tier
    context.md block (Django main e89aba75b, PDASHOSS01-161)."""
    r = api.get(_compiled_url(tenant_a, "coding-task"), headers=auth_a)
    assert r.status_code == 200, r.text
    template = r.json()["template_body"]
    if is_rust():
        # DIFF-61: the `context.md` block moved to `pidash docs`; the
        # core keeps one index line.
        assert "### Working context files (`context.md`)" not in template
        assert "`context`: the `context.md` files" in template
        return
    assert "### Working context files (`context.md`)" in template


def test_compiled_scheduler_write_commands(api, tenant_a, auth_a):
    """PIDASHCONV-1667: the pidash-cli section documents the scheduler
    writes (Django main 7d64d46ad, PDASHOSS01-278 + PDASHOSS01-318), not
    the old read-only text."""
    r = api.get(_compiled_url(tenant_a, "coding-task"), headers=auth_a)
    assert r.status_code == 200, r.text
    template = r.json()["template_body"]
    if is_rust():
        # DIFF-61: the scheduler reference moved to `pidash docs`; the
        # core keeps one index line.
        assert "#### Schedulers\n" not in template
        assert "{{ cli }} scheduler update" not in template
        assert "pidash scheduler update" not in template
        assert "- `scheduler`: view or change scheduled automation" in template
        return
    assert "#### Schedulers\n" in template
    assert "#### Schedulers (read-only)" not in template
    assert "There is no write access" not in template
    for command in (
        "pidash scheduler update",
        "pidash scheduler run-now",
        "pidash scheduler create",
        "pidash scheduler edit",
        "pidash scheduler delete",
        "pidash scheduler install",
        "pidash scheduler uninstall",
    ):
        assert command in template, command
    assert "`is_builtin`" in template


def test_compiled_unknown_kind_400(api, tenant_a, auth_a):
    r = api.get(_compiled_url(tenant_a, "bogus"), headers=auth_a)
    assert r.status_code == 400, r.text


def test_compiled_unknown_workspace_404(api, auth_a):
    r = api.get(
        "/api/workspaces/no-such-workspace-ct18/prompts/coding-task/compiled",
        headers=auth_a,
    )
    assert r.status_code == 404, r.text


def test_compiled_anonymous_denied(api, tenant_a):
    r = api.get(_compiled_url(tenant_a, "coding-task"))
    assert r.status_code == 401, r.text


def test_compiled_outsider_forbidden(api, tenant_a, auth_b):
    r = api.get(_compiled_url(tenant_a, "coding-task"), headers=auth_b)
    assert r.status_code == 403, r.text


def test_compiled_tenant_isolation(api, tenant_a, tenant_b, auth_b):
    r = api.get(_compiled_url(tenant_a, "coding-task"), headers=auth_b)
    assert r.status_code == 403, r.text
    r = api.get(_compiled_url(tenant_b, "coding-task"), headers=auth_b)
    assert r.status_code == 200, r.text


def test_compiled_dual_compilation_with_user_override(api, seed, tenant_a,
                                                      auth_a):
    seed.override(tenant_a["workspace"]["id"], "implementation", "MINE ONLY",
                  user_id=tenant_a["user"]["id"])
    r = api.get(_compiled_url(tenant_a, "coding-task", scope="user"),
                headers=auth_a)
    assert r.status_code == 200, r.text
    body = r.json()
    assert "MINE ONLY" in body["template_body"]
    assert "automatic_template_body" in body
    assert "MINE ONLY" not in body["automatic_template_body"]


def test_compiled_no_dual_without_user_override(api, tenant_a, auth_a):
    r = api.get(_compiled_url(tenant_a, "coding-task", scope="user"),
                headers=auth_a)
    assert r.status_code == 200, r.text
    assert "automatic_template_body" not in r.json()


def test_compiled_workspace_scope_ignores_user_override(api, seed, tenant_a,
                                                        auth_a):
    seed.override(tenant_a["workspace"]["id"], "implementation", "MINE ONLY",
                  user_id=tenant_a["user"]["id"])
    r = api.get(_compiled_url(tenant_a, "coding-task", scope="workspace"),
                headers=auth_a)
    assert r.status_code == 200, r.text
    body = r.json()
    assert body["scope"] == "workspace"
    assert "MINE ONLY" not in body["template_body"]
    assert "automatic_template_body" not in body
