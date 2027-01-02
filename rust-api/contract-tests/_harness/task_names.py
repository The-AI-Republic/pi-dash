"""Background job names across the Open Dash rename (PDASHOSS01-527).

Rust enqueues under ``open_dash.bgtasks.*`` (OPENDASH-502, frozen identifier
A1) while the Django upstream still publishes ``pi_dash.bgtasks.*``, and the
Rust worker resolves either spelling (``registered_name`` in
``rust-api/crates/jobs/src/worker.rs``). A suite that observes a job on the
broker or in ``rust_job_queue`` must therefore accept both spellings, or it
silently sees nothing after the next rename: that is what turned
app_issues, auth_oauth, auth_session and api_assets_stickies_intake red on
main at once.

Observers name the job once in the Open Dash spelling and match through
``spellings``/``matches``; ``rust_matrix.py check`` rejects a legacy literal
in an HTTP suite outside the publisher allowlist.
"""

from __future__ import annotations

NAMESPACE = "open_dash."
LEGACY_NAMESPACE = "pi_dash."


def spellings(name: str) -> tuple[str, str]:
    """``(open_dash.<rest>, pi_dash.<rest>)`` for a job name in either spelling."""
    for prefix in (NAMESPACE, LEGACY_NAMESPACE):
        if name.startswith(prefix):
            rest = name[len(prefix):]
            return NAMESPACE + rest, LEGACY_NAMESPACE + rest
    raise ValueError(f"not a background job name: {name!r}")


def matches(task: str | None, name: str) -> bool:
    """Whether an observed ``task`` is ``name`` in either spelling."""
    return task in spellings(name)
