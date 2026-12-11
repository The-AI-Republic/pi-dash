# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""The first-run sample ticket (PDASHOSS01-395).

Starting the sample gives a project one sample issue, pinned to the runner
the person just enrolled, and one run on it. The run's ``assign`` frame
carries ``sample = {file_name, expected_content}``; a runner that knows the
field launches the agent under its sample policy (fresh process and session,
explicit permissions that override local agent config) and checks the output
itself. Its completion reports ``done_payload.sample_result``.

Once that result is verified (here, again, against the spec this server
sent), the content is posted on the issue and the issue moves to Done
(owner decision for the self-host epic). Anything else leaves the issue
where it is, with a comment saying why.

Dedupe: a project has at most one live sample issue (``external_source`` /
``external_id`` mark it), and a repeated start on a runner returns that
runner's run already in flight, or its run that already passed, instead of
starting another. A run in flight on another runner of the project refuses
the start (409 ``sample_running_elsewhere``). Any other start (after a
failure, or on a runner that has not passed yet) starts a new run on the
same issue and puts the issue back in its non-ticking start state.
"""

from __future__ import annotations

import hashlib
import logging
from dataclasses import dataclass
from typing import Any, Optional

from django.db import transaction
from django.utils.html import format_html

logger = logging.getLogger(__name__)

#: ``Issue.external_source`` of the sample issue; ``external_id`` is the
#: project id, so the pair names the one sample issue of a project.
SAMPLE_EXTERNAL_SOURCE = "pidash_sample"

#: What the sample run must produce. One plain file name (the runner
#: rejects anything else) and one short line of text.
SAMPLE_FILE_NAME = "hello-pidash.txt"
SAMPLE_EXPECTED_CONTENT = "Hello from Pi Dash!"

SAMPLE_ISSUE_TITLE = "Sample ticket: write hello-pidash.txt"

SAMPLE_ISSUE_DESCRIPTION_HTML = (
    "<p>This is the Pi Dash sample ticket. It checks that your runner can take"
    " work: the agent writes one file, <code>hello-pidash.txt</code>, into the"
    " runner's working directory, and the runner checks the file itself.</p>"
    "<p>The working directory is where the run happens. It is not a security"
    " boundary.</p>"
    "<p>When the check passes, the file's content is posted here and this"
    " ticket moves to Done.</p>"
)

#: Plain prompt: no Pi Dash CLI and no git steps. The runner's sample policy,
#: not this text, is what limits the agent.
SAMPLE_PROMPT = (
    "This is the Pi Dash sample ticket.\n\n"
    f"Create a file named {SAMPLE_FILE_NAME} in the current working directory."
    " It must contain exactly this one line:\n\n"
    f"{SAMPLE_EXPECTED_CONTENT}\n\n"
    "Do not create, change or delete any other file, do not run commands and"
    " do not use the network. When the file is written, you are done."
)


def sample_spec() -> dict:
    """The ``sample`` object sent on the ``assign`` frame."""
    return {"file_name": SAMPLE_FILE_NAME, "expected_content": SAMPLE_EXPECTED_CONTENT}


class SampleStartError(Exception):
    """A start the server refuses. ``status`` is the HTTP status."""

    def __init__(self, status: int, code: str, message: str):
        super().__init__(message)
        self.status = status
        self.code = code
        self.message = message


@dataclass
class SampleStart:
    issue: Any
    run: Any
    created: bool


def _is_project_member(user, project) -> bool:
    from pi_dash.db.models import ProjectMember

    return ProjectMember.objects.filter(project=project, member=user, is_active=True, role__gte=15).exists()


#: The sample launch policy version a runner must report (``sample_policy``
#: in its Hello, kept in ``dev_metadata``). A runner without it ignores the
#: ``sample`` field and would run the prompt under the operator's own agent
#: config.
SAMPLE_POLICY_VERSION = 1


def runner_applies_sample_policy(runner) -> bool:
    metadata = runner.dev_metadata if isinstance(runner.dev_metadata, dict) else {}
    version = metadata.get("sample_policy")
    return type(version) is int and version >= SAMPLE_POLICY_VERSION


def _initial_state(project):
    """A state that does not tick: the sample run is a direct run, and an
    issue in a ticking state would also get the normal agent run.

    Backlog first ("Paused" is in the unstarted group and reads as a stopped
    issue). ``State.objects`` already leaves out hidden states.
    """
    from pi_dash.db.models import State

    states = State.objects.filter(project=project, is_triage=False)
    for group in ("backlog", "unstarted"):
        state = states.filter(group=group).order_by("-default", "sequence").first()
        if state is not None:
            return state
    return None


def _done_state(project):
    from pi_dash.db.models import State

    states = State.objects.filter(project=project, group="completed")
    return states.filter(name="Done").first() or states.order_by("sequence").first()


def _latest_reusable_run(issue, runner):
    """The run a repeated start on ``runner`` should return: its run in
    flight, else its run whose sample already passed. ``None`` means start a
    new run. A run in flight on another runner refuses the start: the issue
    takes one run at a time, and that run is not this person's to see.

    "Passed" is this server's own check (:func:`verified_result`), not the
    runner's ``verified`` flag alone: a completed run whose result the
    server rejected must not block the next start.
    """
    from pi_dash.runner.models import AgentRun, AgentRunStatus
    from pi_dash.runner.services.matcher import NON_TERMINAL_STATUSES

    active = AgentRun.objects.filter(work_item=issue, status__in=NON_TERMINAL_STATUSES).order_by("-created_at").first()
    if active is not None:
        if active.pinned_runner_id == runner.pk:
            return active
        raise SampleStartError(
            409,
            "sample_running_elsewhere",
            "the sample is already running on another runner of this project; try again when it ends",
        )
    candidates = AgentRun.objects.filter(
        work_item=issue,
        pinned_runner=runner,
        status=AgentRunStatus.COMPLETED,
        done_payload__sample_result__verified=True,
    ).order_by("-created_at")
    for run in candidates:
        if verified_result(run)[0] is not None:
            return run
    return None


def start_sample(user, runner_id) -> SampleStart:
    """Start (or return) the sample run for the project of ``runner_id``.

    Raises :class:`SampleStartError` for a start the server refuses.
    """
    from pi_dash.db.models import Project
    from pi_dash.db.models.issue import Issue
    from pi_dash.runner.models import AgentRun, PinKind, Runner
    from pi_dash.runner.services.issue_assignment import runner_is_offline, runner_paused_reason
    from pi_dash.runner.services.permissions import can_manage_runner, can_view_runner
    from pi_dash.core.agent_execution import AgentExecutorKind
    from pi_dash.cloud_agent.creation import dispatch_after_commit

    runner = Runner.objects.select_related("pod__project", "dev_machine").filter(pk=runner_id).first()
    if runner is None or not can_view_runner(user, runner):
        raise SampleStartError(404, "runner_not_found", "runner not found")
    if not can_manage_runner(user, runner):
        raise SampleStartError(403, "forbidden", "only the runner's owner can run the sample on it")
    if runner.is_revoked:
        raise SampleStartError(409, "runner_revoked", "runner has been revoked")
    if runner.pod_id is None:
        raise SampleStartError(409, "runner_has_no_pod", "runner is not in a project's pod")
    project = runner.pod.project
    if not _is_project_member(user, project):
        raise SampleStartError(403, "not_project_member", "you are not a member of the runner's project")

    with transaction.atomic():
        # One sample issue per project: serialise starts on the project row.
        Project.objects.select_for_update().filter(pk=project.pk).first()
        issue = Issue.objects.filter(
            project=project,
            external_source=SAMPLE_EXTERNAL_SOURCE,
            external_id=str(project.pk),
        ).first()
        if issue is not None:
            existing = _latest_reusable_run(issue, runner)
            if existing is not None:
                return SampleStart(issue=issue, run=existing, created=False)

        # Only a new run needs the runner to be taking work now.
        paused = runner_paused_reason(runner)
        if paused is not None:
            raise SampleStartError(409, "runner_paused", "the runner is paused; resume it to run the sample")
        if runner_is_offline(runner):
            raise SampleStartError(409, "runner_offline", "the runner is offline; start it to run the sample")
        if not runner_applies_sample_policy(runner):
            raise SampleStartError(
                409,
                "runner_outdated",
                "the runner's Pi Dash CLI is too old to run the sample safely; update it and try again",
            )

        if issue is None:
            state = _initial_state(project)
            issue = Issue.objects.create(
                project=project,
                workspace_id=project.workspace_id,
                name=SAMPLE_ISSUE_TITLE,
                description_html=SAMPLE_ISSUE_DESCRIPTION_HTML,
                state=state,
                priority="none",
                created_by=user,
                updated_by=user,
                assigned_runner=runner,
                assigned_pod=runner.pod,
                external_source=SAMPLE_EXTERNAL_SOURCE,
                external_id=str(project.pk),
            )
        else:
            if issue.assigned_runner_id != runner.pk:
                # A later start from another runner of the project: the
                # sample runs where the person asked, not where it ran before.
                issue.assigned_runner = runner
                issue.assigned_pod = runner.pod
                issue.save(update_fields=["assigned_runner", "assigned_pod", "updated_at"])
            # Back to the start state: after a failure the issue may have
            # been moved into a ticking state, and after a pass on another
            # runner it is Done.
            start_state = _initial_state(project)
            if start_state is not None:
                _set_state(issue, start_state)

        run = AgentRun.objects.create(
            workspace_id=project.workspace_id,
            created_by=user,
            pod=runner.pod,
            prompt=SAMPLE_PROMPT,
            prompt_manifest=None,
            run_config={"sample": sample_spec()},
            required_capabilities=[],
            work_item=issue,
            executor_kind=AgentExecutorKind.LOCAL_RUNNER,
            tool_plan={},
            pinned_runner=runner,
            pin_kind=PinKind.DEDICATED,
        )
        dispatch_after_commit(run.id)
    return SampleStart(issue=issue, run=run, created=True)


# ---------------------------------------------------------------------------
# Completion
# ---------------------------------------------------------------------------


def _normalize(text: str) -> str:
    # Trailing line endings are not significant (the runner's rule too).
    return text.rstrip("\r\n")


def verified_result(run) -> tuple[Optional[dict], str]:
    """``(result, "")`` when the run's reported sample result matches the
    spec this server sent, else ``(None, why)``."""
    spec = (run.run_config or {}).get("sample") or {}
    payload = run.done_payload if isinstance(run.done_payload, dict) else {}
    result = payload.get("sample_result")
    if not isinstance(result, dict):
        return None, (
            "The runner did not report a checked result. Update the Pi Dash CLI on"
            " the runner's machine and run the sample again."
        )
    content = result.get("content")
    if result.get("verified") is not True or not isinstance(content, str):
        return None, "The runner did not confirm the output file."
    if result.get("file_name") != spec.get("file_name"):
        return None, "The runner reported a different file than the sample asked for."
    if _normalize(content) != _normalize(str(spec.get("expected_content") or "")):
        return None, "The reported file content is not the text the sample asked for."
    if result.get("sha256") != hashlib.sha256(content.encode()).hexdigest():
        return None, "The reported checksum does not match the reported content."
    return result, ""


def _post_comment(issue, html: str) -> None:
    from pi_dash.db.models.issue import IssueComment
    from pi_dash.orchestration.workpad import get_agent_system_user

    IssueComment.objects.create(
        issue=issue,
        project_id=issue.project_id,
        workspace_id=issue.workspace_id,
        actor=get_agent_system_user(),
        comment_html=html,
        speaker_type=IssueComment.SpeakerType.SYSTEM,
    )


def _set_state(issue, new) -> None:
    from pi_dash.db.models.issue import IssueActivity
    from pi_dash.orchestration.workpad import get_agent_system_user

    if issue.state_id == new.pk:
        return
    old = issue.state
    issue.state = new
    issue.save(update_fields=["state", "completed_at", "updated_at"])
    IssueActivity.objects.create(
        issue=issue,
        actor=get_agent_system_user(),
        verb="updated",
        old_value=old.name if old is not None else None,
        new_value=new.name,
        field="state",
        project_id=issue.project_id,
        workspace_id=issue.workspace_id,
        comment="updated the state to",
        old_identifier=old.id if old is not None else None,
        new_identifier=new.id,
        epoch=1,
    )


def _move_to_done(issue) -> None:
    done = _done_state(issue.project)
    if done is not None:
        _set_state(issue, done)


def apply_sample_result(run) -> None:
    """Terminal hook for a sample run (called once per run, from
    ``apply_terminal_effects``). Failures already get the generic failure
    comment; this handles COMPLETED, and says why for the other endings
    (blocked, cancelled, refused) that get no comment otherwise."""
    from pi_dash.runner.models import AgentRunStatus

    if not (run.run_config or {}).get("sample") or run.work_item_id is None:
        return
    issue = run.work_item
    if run.status in (AgentRunStatus.BLOCKED, AgentRunStatus.CANCELLED, AgentRunStatus.REFUSED):
        _post_comment(
            issue,
            format_html(
                "<p>The sample run ended without a result ({}). Run the sample again to retry.</p>",
                run.status,
            ),
        )
        return
    if run.status != AgentRunStatus.COMPLETED:
        return
    result, why = verified_result(run)
    if result is None:
        _post_comment(
            issue,
            format_html(
                "<p>The sample run finished, but its result could not be confirmed. {}</p>",
                why,
            ),
        )
        return
    _post_comment(
        issue,
        format_html(
            "<p>The sample passed. The runner checked <code>{}</code> in its working"
            " directory and found:</p><pre><code>{}</code></pre><p>sha256: <code>{}</code></p>",
            result["file_name"],
            result["content"],
            result["sha256"],
        ),
    )
    _move_to_done(issue)
