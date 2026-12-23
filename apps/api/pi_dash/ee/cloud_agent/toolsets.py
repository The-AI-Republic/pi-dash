# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.
"""CE seam for extra Cloud Agent toolsets; hosted deployments may overlay it.

A run's tools come from its immutable ``tool_plan`` — a closed catalog of names
Pi Dash knows in advance. Some deployments can additionally offer tools that
are *not* knowable at plan time: discovered per-user, from an external service,
at connect time. Those cannot go in the plan (their names do not exist yet, and
a name landing in ``required_tools`` would make an unrelated external change
fail runs), so they arrive here instead.

CE returns nothing. A build that overlays this owns three obligations:

* **Admit only what the run's plan allows.** The plan carries the operator's
  and user's decision; this seam must not widen it.
* **Degrade, never fail.** Wrap in a resilient toolset so an outage costs the
  run its extra tools, not the run.
* **Say what was dropped.** Losing a capability silently is nearly as bad as
  losing the run — report it on the run's event stream.

Called once per run, before the agent starts.
"""


def extra_toolsets_enabled_for(user) -> bool:
    """Whether ``user`` has opted in to the extra toolsets (CE: nobody has).

    Read once at run creation and snapshotted onto the plan, not consulted at
    execution time: a run should execute under the policy it was admitted with,
    the same reason ``executor_kind`` is snapshotted. A preference flipped
    mid-flight applies to the next run, not this one.
    """
    return False


def resolve_extra_toolsets_for_run(run):
    """Return additional pydantic-ai toolsets for ``run`` (CE: none)."""
    return []


def extra_toolsets_schema_tool() -> str:
    """Name of the tool that fetches a deferred tool schema (CE: none).

    A deployment may list its extra tools by name with a placeholder schema and
    make the agent fetch the real one before calling — cheaper than loading
    every schema into a prompt that mostly will not use them. The tool that
    does the fetching is that deployment's own, so it cannot be named in the
    shared prompt: this returns it, and the section renders that instruction
    only when there is a name to give. A deployment whose tools arrive with
    full schemas keeps the default and the instruction disappears.
    """
    return ""
