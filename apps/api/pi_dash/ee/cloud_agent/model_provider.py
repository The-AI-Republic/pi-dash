# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.
"""CE provider seam; hosted deployments may overlay admission/model routing."""

from pi_dash.cloud_agent.model import resolve_model_for_creator


def resolve_model_for_run(run):
    return resolve_model_for_creator(run)
