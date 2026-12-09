# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

# Python imports
import uuid
from datetime import timezone as dt_timezone

# Django imports
from django.http import QueryDict
from django.utils import timezone
from lxml import html
from django.db import IntegrityError

#  Third party imports
from drf_spectacular.utils import extend_schema_field
from rest_framework import serializers

# Module imports
from pi_dash.db.models import (
    Issue,
    IssueType,
    IssueActivity,
    IssueAssignee,
    FileAsset,
    GitCodeReviewLink,
    GithubPullRequestLink,
    IssueComment,
    IssueLabel,
    IssueLink,
    IssueRelation,
    Label,
    ProjectMember,
    State,
    User,
    EstimatePoint,
)
from pi_dash.utils.content_validator import (
    validate_html_content,
    validate_binary_data,
)
from pi_dash.utils.host import issue_web_url
from pi_dash.utils.markdown_converter import markdown_to_html

from .base import BaseSerializer
from .cycle import CycleLiteSerializer, CycleSerializer
from .module import ModuleLiteSerializer, ModuleSerializer
from .state import StateLiteSerializer
from .user import UserLiteSerializer

# Django imports
from django.core.exceptions import ValidationError
from django.core.validators import URLValidator


def _same_uuid(a, b) -> bool:
    """Compare two UUID-ish values by canonical form.

    ``project_id`` reaches the serializer as a raw ``<str:project_id>`` URL
    kwarg, so a non-canonical (uppercase / unhyphenated) UUID must not falsely
    fail an equality check against a canonical DB UUID. Falls back to plain
    string equality when either side is not a parseable UUID.
    """
    try:
        return uuid.UUID(str(a)) == uuid.UUID(str(b))
    except (ValueError, TypeError, AttributeError):
        return str(a) == str(b)


def normalize_description_input(data):
    """Resolve a work-item write body's description to ``description_html``.

    Clients can send the description three ways, in order of precedence:

    * ``description_markdown`` — converted server-side with the shared
      markdown -> Tiptap HTML converter (the one the page endpoints use), so
      headings, nested and task lists, code blocks and tables keep their
      structure. What current ``pidash`` CLIs send.
    * ``description_html`` — stored as given (after the usual sanitising).
    * ``description`` — legacy plain-text/markdown key from older clients,
      converted like ``description_markdown`` when neither key above is set.
      Previously it was silently dropped because ``Issue`` has no such column.

    Returns ``(data, from_markdown)``. ``data`` is unchanged when neither
    markdown key is present, otherwise a copy with both markdown keys removed
    and, when one was used, ``description_html`` set to the converted body;
    ``from_markdown`` says whether that happened. The views call this before
    building the serializer so activity tracking sees the converted HTML, and
    pass ``from_markdown`` as the ``description_from_markdown`` context key;
    :meth:`IssueSerializer.to_internal_value` calls it too, for the other
    write paths.
    """
    if "description_markdown" not in data and "description" not in data:
        return data, False
    data = data.dict() if isinstance(data, QueryDict) else dict(data)
    markdown = data.pop("description_markdown", None)
    legacy = data.pop("description", None)
    if markdown is None and "description_html" not in data and isinstance(legacy, str):
        markdown = legacy
    if markdown is None:
        return data, False
    if not isinstance(markdown, str):
        raise serializers.ValidationError({"description_markdown": "Must be a string."})
    try:
        data["description_html"] = markdown_to_html(markdown)
    except ValueError as exc:
        raise serializers.ValidationError({"description_markdown": str(exc)})
    return data, True


class IssueStateDetailSerializer(serializers.Serializer):
    """Schema of ``IssueSerializer.state_detail``: the state's name and group."""

    name = serializers.CharField()
    group = serializers.CharField()


class IssueSerializer(BaseSerializer):
    """
    Comprehensive work item serializer with full relationship management.

    Handles complete work item lifecycle including assignees, labels, validation,
    and related model updates. Supports dynamic field expansion and HTML content
    processing.
    """

    assignees = serializers.ListField(
        child=serializers.PrimaryKeyRelatedField(queryset=User.objects.values_list("id", flat=True)),
        write_only=True,
        required=False,
    )

    labels = serializers.ListField(
        child=serializers.PrimaryKeyRelatedField(queryset=Label.objects.values_list("id", flat=True)),
        write_only=True,
        required=False,
    )
    type_id = serializers.PrimaryKeyRelatedField(
        source="type", queryset=IssueType.objects.all(), required=False, allow_null=True
    )

    # Absolute, human-clickable web URL for the issue. Built from deployment
    # config (see ``issue_web_url``); omitted from the payload when no web base
    # URL is configured (a missing url is easy for a client to handle, a broken
    # one is not).
    url = serializers.SerializerMethodField()

    # Write-only: resolved into ``description_html`` by
    # ``normalize_description_input`` before field validation, so it never
    # reaches ``validated_data``. Declared so the OpenAPI schema documents it.
    description_markdown = serializers.CharField(
        write_only=True,
        required=False,
        allow_blank=True,
        trim_whitespace=False,
        help_text=(
            "Description as markdown, converted server-side to rich text. Takes "
            "precedence over description_html when both are sent."
        ),
    )

    # Dedicated runner detail (design §14.2, H-6): shown to everyone who
    # can see the issue. The bare ``assigned_runner`` FK rides the model
    # field via ``Meta.exclude`` below, mirroring ``assigned_pod``.
    assigned_runner_detail = serializers.SerializerMethodField()

    # Waiting state (design §14.3) for token/MCP/CLI readers: the
    # ``dispatch_wait`` object of the issue's active QUEUED pinned run,
    # else ``null``. The app serializer exposes the same object under
    # ``agent_status.active_run.dispatch_wait``; v1 has no
    # ``agent_status`` block, so this top-level field is its counterpart.
    # Null on list rows (no per-row query); computed on single-item
    # payloads only (see ``get_dispatch_wait``).
    dispatch_wait = serializers.SerializerMethodField()

    # The state's name and group next to the bare ``state`` UUID
    # (PDASHOSS01-404), so list readers (``pidash issue list --fields
    # state_detail``) can tell a done child from an open one without a
    # second call to the states endpoint. ``state`` is ``select_related``
    # on the list and detail querysets, so this adds no per-row query.
    # ``null`` when the issue has no state.
    state_detail = serializers.SerializerMethodField()

    class Meta:
        model = Issue
        read_only_fields = ["id", "workspace", "project", "updated_by", "updated_at"]
        # ``workpad`` is the agent's per-issue scratchpad. It can grow to several
        # KB of markdown, so exclude it here and expose it through the dedicated
        # workpad endpoint to keep ``GET /work-items/<id>/`` payloads small.
        exclude = ["description_json", "description_stripped", "workpad"]

    #: Read-only blocker keys added by ``to_representation`` for single-item
    #: payloads (see there).
    RELATIONS_SUMMARY_KEYS = ("relations_summary", "has_open_blockers")

    #: Context key carrying the requesting user. When set, single-item
    #: payloads also carry ``relations`` — every relation grouped by type with
    #: identifier, title and state (PDASHOSS01-199), limited to what that user
    #: can see. Without a viewer the block is omitted rather than leaking
    #: titles from projects the caller may not belong to.
    RELATIONS_VIEWER_CONTEXT = "relations_viewer"

    #: Context flag set by the single-issue GETs (detail, by-identifier and
    #: the external-id lookup). Those payloads then carry ``active_run``: the
    #: run occupying the issue's one-active-run slot, with its working branch
    #: and its runner's last heartbeat (PDASHOSS01-407), so ``pidash issue
    #: busy`` can tell an outside agent the branch is owned. ``null`` when no
    #: run is active. Same keys and formats as the Rust API. The value is the
    #: viewer whose runner access decides whether runner metadata is shown.
    ACTIVE_RUN_CONTEXT = "include_active_run"

    def __init__(self, *args, **kwargs):
        # ``BaseSerializer`` consumes ``fields``; remember which plain names
        # were requested so the computed blocker keys honour ``?fields=`` too.
        self._requested_fields = {f for f in (kwargs.get("fields") or []) if isinstance(f, str)}
        super().__init__(*args, **kwargs)
    def to_internal_value(self, data):
        data, from_markdown = normalize_description_input(data)
        self._description_from_markdown = from_markdown or self.context.get("description_from_markdown", False)
        return super().to_internal_value(data)

    def validate(self, data):
        if (
            data.get("start_date", None) is not None
            and data.get("target_date", None) is not None
            and data.get("start_date", None) > data.get("target_date", None)
        ):
            raise serializers.ValidationError("Start date cannot exceed target date")

        # Runner is the only executor (built_engine_as_runner §6): translate
        # ``managed_runner`` / ``cloud_agent`` from older clients to
        # ``local_runner``, pod-level.
        from pi_dash.runner.services.issue_assignment import (
            normalize_issue_executor,
            validate_execution_target,
        )

        # Requester for the E1/E7 checks (design §7.1).
        user = self.context.get("user")
        if user is None and self.context.get("request") is not None:
            user = getattr(self.context["request"], "user", None)
        if user is None:
            user = getattr(self.instance, "created_by", None) if self.instance else None
        # E2 on create reads the context project (no issue yet).
        project_id = self.instance.project_id if self.instance is not None else self.context.get("project_id")
        validate_execution_target(data, issue=self.instance, user=user, project_id=project_id)
        normalize_issue_executor(data, instance=self.instance)

        # ``assigned_pod`` is the pod this issue's agent runs dispatch to. It is
        # optional — omitting it lets ``Issue.save`` resolve the project's default
        # pod. Mirrors the guards the app-tier serializer already enforces.
        if "assigned_pod" in data:
            pod = data["assigned_pod"]  # may be None when clearing the pod
            if pod is not None:
                # Must belong to the issue's *own* project: pods are project-scoped,
                # so accepting any pod would let a caller route this project's runs
                # to another project's runners (a cross-project escape hatch).
                project_id = self.context.get("project_id")
                if project_id is None and self.instance is not None:
                    project_id = self.instance.project_id
                if project_id is not None and not _same_uuid(pod.project_id, project_id):
                    raise serializers.ValidationError({"assigned_pod": "pod is in a different project"})
            # Block changing the pod once a run is active: the run's pod FK is
            # immutable, so the change would only take effect on the next dispatch
            # and silently desync the live run from the issue's routing. Fires on
            # any real change — assign, reassign, or clear — including from the NULL
            # (default-pod) state a live run may already have dispatched onto, so
            # the gate is the value change itself, not "currently has a pod".
            # ``has_active_run`` is checked last so its query only runs on a change.
            if self.instance is not None:
                new_pod_id = pod.id if pod is not None else None
                if str(new_pod_id) != str(self.instance.assigned_pod_id) and self.instance.has_active_run:
                    raise serializers.ValidationError(
                        {"assigned_pod": "cannot reassign pod while the issue has an active run"}
                    )

        # HTML converted from markdown is already sanitised by
        # ``markdown_to_html``; the lxml round-trip below would only wrap it in
        # a ``<div>`` and blank boolean attributes such as task-item ``checked``.
        from_markdown = getattr(self, "_description_from_markdown", False)
        try:
            if data.get("description_html", None) is not None and not from_markdown:
                parsed = html.fromstring(data["description_html"])
                parsed_str = html.tostring(parsed, encoding="unicode")
                data["description_html"] = parsed_str

        except Exception:
            raise serializers.ValidationError("Invalid HTML passed")

        # ``work_type`` must name a registered work type; NULL/"" clears the
        # override back to "inherit the project default". The registry is
        # code-owned, so validating here (not model choices) means a new work
        # type needs no migration.
        if "work_type" in data and not data["work_type"]:
            data["work_type"] = None  # normalize "" to the inherit state
        if data.get("work_type"):
            from pi_dash.prompting.work_types import WORK_TYPES

            if data["work_type"] not in WORK_TYPES:
                raise serializers.ValidationError(
                    {"work_type": f"unknown work type; expected one of {sorted(WORK_TYPES)}"}
                )

        # Validate description content for security
        if data.get("description_html") and not from_markdown:
            is_valid, error_msg, sanitized_html = validate_html_content(data["description_html"])
            if not is_valid:
                raise serializers.ValidationError({"error": "html content is not valid"})
            # Update the data with sanitized HTML if available
            if sanitized_html is not None:
                data["description_html"] = sanitized_html

        if data.get("description_binary"):
            is_valid, error_msg = validate_binary_data(data["description_binary"])
            if not is_valid:
                raise serializers.ValidationError({"description_binary": "Invalid binary data"})

        # Validate assignees are from project
        if data.get("assignees", []):
            data["assignees"] = ProjectMember.objects.filter(
                project_id=self.context.get("project_id"),
                is_active=True,
                role__gte=15,
                member_id__in=data["assignees"],
            ).values_list("member_id", flat=True)

        # Validate labels are from project
        if data.get("labels", []):
            data["labels"] = Label.objects.filter(
                project_id=self.context.get("project_id"), id__in=data["labels"]
            ).values_list("id", flat=True)

        # Check state is from the project only else raise validation error
        if (
            data.get("state")
            and not State.objects.filter(project_id=self.context.get("project_id"), pk=data.get("state").id).exists()
        ):
            raise serializers.ValidationError("State is not valid please pass a valid state_id")

        # Check parent issue is from workspace as it can be cross workspace
        if (
            data.get("parent")
            and not Issue.objects.filter(
                workspace_id=self.context.get("workspace_id"),
                project_id=self.context.get("project_id"),
                pk=data.get("parent").id,
            ).exists()
        ):
            raise serializers.ValidationError("Parent is not valid issue_id please pass a valid issue_id")

        if (
            data.get("estimate_point")
            and not EstimatePoint.objects.filter(
                workspace_id=self.context.get("workspace_id"),
                project_id=self.context.get("project_id"),
                pk=data.get("estimate_point").id,
            ).exists()
        ):
            raise serializers.ValidationError("Estimate point is not valid please pass a valid estimate_point_id")

        return data

    def create(self, validated_data):
        assignees = validated_data.pop("assignees", None)
        labels = validated_data.pop("labels", None)

        project_id = self.context["project_id"]
        workspace_id = self.context["workspace_id"]
        default_assignee_id = self.context["default_assignee_id"]

        issue_type = validated_data.pop("type", None)

        if not issue_type:
            # Get default issue type
            issue_type = IssueType.objects.filter(project_issue_types__project_id=project_id, is_default=True).first()
            issue_type = issue_type

        issue = Issue.objects.create(**validated_data, project_id=project_id, type=issue_type)

        # Issue Audit Users
        created_by_id = issue.created_by_id
        updated_by_id = issue.updated_by_id

        if assignees is not None and len(assignees):
            try:
                IssueAssignee.objects.bulk_create(
                    [
                        IssueAssignee(
                            assignee_id=assignee_id,
                            issue=issue,
                            project_id=project_id,
                            workspace_id=workspace_id,
                            created_by_id=created_by_id,
                            updated_by_id=updated_by_id,
                        )
                        for assignee_id in assignees
                    ],
                    batch_size=10,
                )
            except IntegrityError:
                pass
        else:
            try:
                # Then assign it to default assignee, if it is a valid assignee
                if (
                    default_assignee_id is not None
                    and ProjectMember.objects.filter(
                        member_id=default_assignee_id,
                        project_id=project_id,
                        role__gte=15,
                        is_active=True,
                    ).exists()
                ):
                    IssueAssignee.objects.create(
                        assignee_id=default_assignee_id,
                        issue=issue,
                        project_id=project_id,
                        workspace_id=workspace_id,
                        created_by_id=created_by_id,
                        updated_by_id=updated_by_id,
                    )
            except IntegrityError:
                pass

        if labels is not None and len(labels):
            try:
                IssueLabel.objects.bulk_create(
                    [
                        IssueLabel(
                            label_id=label_id,
                            issue=issue,
                            project_id=project_id,
                            workspace_id=workspace_id,
                            created_by_id=created_by_id,
                            updated_by_id=updated_by_id,
                        )
                        for label_id in labels
                    ],
                    batch_size=10,
                )
            except IntegrityError:
                pass

        if "assigned_runner" in validated_data:
            from django.utils import timezone as dj_timezone

            from pi_dash.runner.services.issue_assignment import apply_execution_target

            actor = self.context.get("user")
            if actor is None and self.context.get("request") is not None:
                actor = getattr(self.context["request"], "user", None)
            apply_execution_target(
                issue,
                new_runner=issue.assigned_runner,
                actor=actor or issue.created_by,
                decided_by=dj_timezone.now(),
            )

        return issue

    def update(self, instance, validated_data):
        assignees = validated_data.pop("assignees", None)
        labels = validated_data.pop("labels", None)

        # Related models
        project_id = instance.project_id
        workspace_id = instance.workspace_id
        created_by_id = instance.created_by_id
        updated_by_id = instance.updated_by_id

        if assignees is not None:
            IssueAssignee.objects.filter(issue=instance).delete()
            try:
                IssueAssignee.objects.bulk_create(
                    [
                        IssueAssignee(
                            assignee_id=assignee_id,
                            issue=instance,
                            project_id=project_id,
                            workspace_id=workspace_id,
                            created_by_id=created_by_id,
                            updated_by_id=updated_by_id,
                        )
                        for assignee_id in assignees
                    ],
                    batch_size=10,
                    ignore_conflicts=True,
                )
            except IntegrityError:
                pass

        if labels is not None:
            IssueLabel.objects.filter(issue=instance).delete()
            try:
                IssueLabel.objects.bulk_create(
                    [
                        IssueLabel(
                            label_id=label_id,
                            issue=instance,
                            project_id=project_id,
                            workspace_id=workspace_id,
                            created_by_id=created_by_id,
                            updated_by_id=updated_by_id,
                        )
                        for label_id in labels
                    ],
                    batch_size=10,
                    ignore_conflicts=True,
                )
            except IntegrityError:
                pass

        # Time updation occues even when other related models are updated
        instance.updated_at = timezone.now()
        result = super().update(instance, validated_data)
        if "assigned_runner" in validated_data:
            from django.utils import timezone as dj_timezone

            from pi_dash.runner.services.issue_assignment import apply_execution_target

            actor = self.context.get("user")
            if actor is None and self.context.get("request") is not None:
                actor = getattr(self.context["request"], "user", None)
            apply_execution_target(
                result,
                new_runner=result.assigned_runner,
                actor=actor or result.created_by,
                decided_by=dj_timezone.now(),
            )
        elif "assigned_pod" in validated_data:
            # §13.1: the issue's pod changed with no runner in the request —
            # the dedicated assignment clears (the old pod's runner can no
            # longer serve it).
            if result.assigned_runner_id is not None:
                from pi_dash.runner.services.issue_assignment import clear_dedicated_runner

                clear_dedicated_runner(
                    result,
                    reason="pod changed",
                    actor=self.context.get("user") or result.created_by,
                    decided_by=None,
                )
        return result

    def get_url(self, obj):
        return issue_web_url(
            obj.workspace.slug if obj.workspace_id else None,
            obj.project.identifier if obj.project_id else None,
            obj.sequence_id,
        )

    def get_assigned_runner_detail(self, obj):
        from pi_dash.runner.services.issue_assignment import assigned_runner_detail

        runner = getattr(obj, "assigned_runner", None)
        if runner is None and getattr(obj, "assigned_runner_id", None):
            from pi_dash.runner.models import Runner

            runner = Runner.objects.filter(pk=obj.assigned_runner_id).first()
        return assigned_runner_detail(runner)

    # Typed for OpenAPI: an untyped method field would be documented as a
    # string, but the value is ``{name, group}`` or ``null``.
    @extend_schema_field(IssueStateDetailSerializer(allow_null=True))
    def get_state_detail(self, obj):
        state = obj.state if obj.state_id else None
        if state is None:
            return None
        return {"name": state.name, "group": state.group}

    def get_dispatch_wait(self, obj):
        if isinstance(self.parent, serializers.ListSerializer):
            return None
        from pi_dash.runner.models import AgentRun, AgentRunStatus
        from pi_dash.runner.services.issue_assignment import build_dispatch_wait

        run = (
            AgentRun.objects.filter(work_item=obj, status=AgentRunStatus.QUEUED)
            .exclude(pinned_runner__isnull=True)
            .order_by("-created_at")
            .first()
        )
        viewer = None
        request = self.context.get("request") if isinstance(self.context, dict) else None
        if request is not None:
            viewer = getattr(request, "user", None)
        return build_dispatch_wait(run, viewer=viewer)

    def to_representation(self, instance):
        data = super().to_representation(instance)
        # Omit ``url`` entirely when no web base URL is configured, rather than
        # emitting ``null`` — keeps the contract "present and absolute, or absent".
        if data.get("url") is None:
            data.pop("url", None)
        if "assignees" in self.fields:
            if "assignees" in self.expand:
                from .user import UserLiteSerializer

                data["assignees"] = UserLiteSerializer(
                    User.objects.filter(
                        pk__in=IssueAssignee.objects.filter(issue=instance).values_list("assignee_id", flat=True)
                    ),
                    many=True,
                ).data
            else:
                data["assignees"] = [
                    str(assignee)
                    for assignee in IssueAssignee.objects.filter(issue=instance).values_list("assignee_id", flat=True)
                ]
        if "labels" in self.fields:
            if "labels" in self.expand:
                data["labels"] = LabelSerializer(
                    Label.objects.filter(
                        pk__in=IssueLabel.objects.filter(issue=instance).values_list("label_id", flat=True)
                    ),
                    many=True,
                ).data
            else:
                data["labels"] = [
                    str(label) for label in IssueLabel.objects.filter(issue=instance).values_list("label_id", flat=True)
                ]

        # Blocker summary (PDASHOSS01-197) — the same picture the agent prompt
        # carries, so ``GET /work-items/<id>/`` and ``pidash issue get`` show it.
        # Single-item payloads only: under a ``ListSerializer`` it would cost
        # several queries per row on the list endpoints.
        if not isinstance(self.parent, serializers.ListSerializer) and (
            not self._requested_fields or self._requested_fields.intersection(self.RELATIONS_SUMMARY_KEYS)
        ):
            from pi_dash.orchestration.blockers import relations_summary

            for key, value in relations_summary(instance).items():
                if not self._requested_fields or key in self._requested_fields:
                    data[key] = value

        viewer = self.context.get(self.RELATIONS_VIEWER_CONTEXT)
        if (
            viewer is not None
            and not isinstance(self.parent, serializers.ListSerializer)
            and (not self._requested_fields or "relations" in self._requested_fields)
        ):
            from pi_dash.core.querysets import member_project_issues
            from pi_dash.orchestration.relations import grouped_relations

            data["relations"] = grouped_relations(instance, member_project_issues(viewer, instance.workspace.slug))

        if (
            self.context.get(self.ACTIVE_RUN_CONTEXT)
            and not isinstance(self.parent, serializers.ListSerializer)
            and (not self._requested_fields or "active_run" in self._requested_fields)
        ):
            # ``null`` (not absent) when idle, so a client can tell an idle
            # issue from a server without the block.
            data["active_run"] = active_run_summary(instance, viewer=self.context.get(self.ACTIVE_RUN_CONTEXT))

        return data


def _utc_isoformat(moment):
    return None if moment is None else moment.astimezone(dt_timezone.utc).isoformat()


#: Statuses before the runner reports the run started: the runner will check
#: out the branch pinned in ``run_config`` at dispatch.
_PRE_START_STATUSES = ("queued", "assigned", "waiting_for_worktree")


def _active_run_branch(run_status, issue_branch, run_config):
    """The active run's working branch, or ``None``. Before the run starts,
    the branch pinned in its ``run_config`` at dispatch wins (that is what the
    assignment sends the runner); once it runs, the issue's
    ``git_work_branch`` wins (a run records the branch it cuts there). Each
    falls back to the other; blank values fall through."""
    branch = (issue_branch or "").strip() or None
    pinned = (run_config or {}).get("git_work_branch") if isinstance(run_config, dict) else None
    pinned = pinned.strip() or None if isinstance(pinned, str) else None
    if run_status in _PRE_START_STATUSES:
        return pinned or branch
    return branch or pinned


def active_run_summary(issue, viewer=None):
    """The ``active_run`` block for one issue, or ``None`` when idle.

    Read from the primary database (``default``) even when the request is
    routed to the read replica: a lagging replica would report a branch as
    free while a run already holds the slot. ``runner_id`` and
    ``runner_last_heartbeat_at`` are ``None`` unless ``viewer`` may view the
    runner (``can_view_runner``)."""
    from pi_dash.orchestration.service import _active_run_for
    from pi_dash.runner.models import Runner
    from pi_dash.runner.services.permissions import can_view_runner

    run = _active_run_for(issue, using="default")
    if run is None:
        return None
    runner = Runner.objects.using("default").filter(pk=run.runner_id).first() if run.runner_id else None
    visible = runner is not None and viewer is not None and can_view_runner(viewer, runner)
    issue_branch = (
        Issue.all_objects.using("default").filter(pk=issue.pk).values_list("git_work_branch", flat=True).first()
    )
    return {
        "id": str(run.id),
        "status": run.status,
        "runner_id": str(run.runner_id) if visible else None,
        "created_at": _utc_isoformat(run.created_at),
        "assigned_at": _utc_isoformat(run.assigned_at),
        "started_at": _utc_isoformat(run.started_at),
        "age_seconds": max(0, int((timezone.now() - run.created_at).total_seconds())),
        "runner_last_heartbeat_at": _utc_isoformat(runner.last_heartbeat_at) if visible else None,
        "branch": _active_run_branch(run.status, issue_branch, run.run_config),
    }


class IssueLiteSerializer(BaseSerializer):
    """
    Lightweight work item serializer for minimal data transfer.

    Provides essential work item identifiers optimized for list views,
    references, and performance-critical operations.
    """

    class Meta:
        model = Issue
        fields = ["id", "sequence_id", "project_id"]
        read_only_fields = fields


class IssueWorkpadSerializer(BaseSerializer):
    """Focused serializer for the agent workpad endpoint.

    Exposes only ``body`` (mapped to ``Issue.workpad``) so the wire format
    stays small and the caller doesn't see unrelated issue fields.
    """

    body = serializers.CharField(source="workpad", allow_blank=True, required=False)

    class Meta:
        model = Issue
        fields = ["body", "updated_at"]
        read_only_fields = ["updated_at"]


class LabelCreateUpdateSerializer(BaseSerializer):
    """
    Serializer for creating and updating work item labels.

    Manages label metadata including colors, descriptions, hierarchy,
    and sorting for work item categorization and filtering.
    """

    class Meta:
        model = Label
        fields = [
            "name",
            "color",
            "description",
            "external_source",
            "external_id",
            "parent",
            "sort_order",
        ]
        read_only_fields = [
            "id",
            "workspace",
            "project",
            "created_by",
            "updated_by",
            "created_at",
            "updated_at",
            "deleted_at",
        ]


class LabelSerializer(BaseSerializer):
    """
    Full serializer for work item labels with complete metadata.

    Provides comprehensive label information including hierarchical relationships,
    visual properties, and organizational data for work item tagging.
    """

    class Meta:
        model = Label
        fields = "__all__"
        read_only_fields = [
            "id",
            "workspace",
            "project",
            "created_by",
            "updated_by",
            "created_at",
            "updated_at",
            "deleted_at",
        ]


class IssueLinkCreateSerializer(BaseSerializer):
    """
    Serializer for creating work item external links with validation.

    Handles URL validation, format checking, and duplicate prevention
    for attaching external resources to work items.
    """

    class Meta:
        model = IssueLink
        fields = ["title", "url", "issue_id"]
        read_only_fields = [
            "id",
            "workspace",
            "project",
            "issue",
            "created_by",
            "updated_by",
            "created_at",
            "updated_at",
        ]

    def validate_url(self, value):
        # Check URL format
        validate_url = URLValidator()
        try:
            validate_url(value)
        except ValidationError:
            raise serializers.ValidationError("Invalid URL format.")

        # Check URL scheme
        if not value.startswith(("http://", "https://")):
            raise serializers.ValidationError("Invalid URL scheme.")

        return value

    # Validation if url already exists
    def create(self, validated_data):
        if IssueLink.objects.filter(url=validated_data.get("url"), issue_id=validated_data.get("issue_id")).exists():
            raise serializers.ValidationError({"error": "URL already exists for this Issue"})
        return IssueLink.objects.create(**validated_data)


class IssueLinkUpdateSerializer(IssueLinkCreateSerializer):
    """
    Serializer for updating work item external links.

    Extends link creation with update-specific validation to prevent
    URL conflicts and maintain link integrity during modifications.
    """

    class Meta(IssueLinkCreateSerializer.Meta):
        model = IssueLink
        fields = IssueLinkCreateSerializer.Meta.fields + [
            "issue_id",
        ]
        read_only_fields = IssueLinkCreateSerializer.Meta.read_only_fields

    def update(self, instance, validated_data):
        if (
            IssueLink.objects.filter(url=validated_data.get("url"), issue_id=instance.issue_id)
            .exclude(pk=instance.id)
            .exists()
        ):
            raise serializers.ValidationError({"error": "URL already exists for this Issue"})

        return super().update(instance, validated_data)


class IssueLinkSerializer(BaseSerializer):
    """
    Full serializer for work item external links.

    Provides complete link information including metadata and timestamps
    for managing external resource associations with work items.
    """

    class Meta:
        model = IssueLink
        fields = "__all__"
        read_only_fields = [
            "id",
            "workspace",
            "project",
            "issue",
            "created_by",
            "updated_by",
            "created_at",
            "updated_at",
        ]


class GithubPullRequestLinkSerializer(BaseSerializer):
    """Read serializer for a GitHub PR linked to a work item.

    All PR-status fields are server-managed (set at attach time and refreshed by
    the GitHub App webhook), so the client only ever supplies ``url`` on create.
    """

    class Meta:
        model = GithubPullRequestLink
        fields = [
            "id",
            "issue",
            "repo_owner",
            "repo_name",
            "pr_number",
            "url",
            "title",
            "state",
            "merged",
            "draft",
            "pr_updated_at",
            "created_at",
            "updated_at",
            "created_by",
        ]
        read_only_fields = fields


class GitCodeReviewLinkSerializer(BaseSerializer):
    """Read serializer for a Git provider code review linked to a work item."""

    class Meta:
        model = GitCodeReviewLink
        fields = [
            "id",
            "issue",
            "provider",
            "host_url",
            "namespace",
            "repo_name",
            "repo_external_id",
            "external_id",
            "external_iid",
            "url",
            "title",
            "state",
            "merged",
            "draft",
            "remote_updated_at",
            "metadata",
            "created_at",
            "updated_at",
            "created_by",
        ]
        read_only_fields = fields


class IssueRelationResponseSerializer(serializers.Serializer):
    """
    Serializer for issue relations response showing grouped relation types.

    Returns issue IDs organized by relation type for efficient client-side processing.
    """

    blocking = serializers.ListField(
        child=serializers.UUIDField(),
        help_text="List of issue IDs that are blocking this issue",
    )
    blocked_by = serializers.ListField(
        child=serializers.UUIDField(),
        help_text="List of issue IDs that this issue is blocked by",
    )
    duplicate = serializers.ListField(
        child=serializers.UUIDField(),
        help_text="List of issue IDs that are duplicates of this issue",
    )
    relates_to = serializers.ListField(
        child=serializers.UUIDField(),
        help_text="List of issue IDs that relate to this issue",
    )
    start_after = serializers.ListField(
        child=serializers.UUIDField(),
        help_text="List of issue IDs that start after this issue",
    )
    start_before = serializers.ListField(
        child=serializers.UUIDField(),
        help_text="List of issue IDs that start before this issue",
    )
    finish_after = serializers.ListField(
        child=serializers.UUIDField(),
        help_text="List of issue IDs that finish after this issue",
    )
    finish_before = serializers.ListField(
        child=serializers.UUIDField(),
        help_text="List of issue IDs that finish before this issue",
    )


class IssueRelationCreateSerializer(serializers.Serializer):
    """
    Serializer for creating issue relations.

    Creates issue relations with the specified relation type and issues.
    Validates relation types and ensures proper issue ID format.
    """

    RELATION_TYPE_CHOICES = [
        ("blocking", "Blocking"),
        ("blocked_by", "Blocked By"),
        ("duplicate", "Duplicate"),
        ("relates_to", "Relates To"),
        ("start_before", "Start Before"),
        ("start_after", "Start After"),
        ("finish_before", "Finish Before"),
        ("finish_after", "Finish After"),
    ]

    relation_type = serializers.ChoiceField(
        choices=RELATION_TYPE_CHOICES,
        required=True,
        help_text="Type of relationship between work items",
    )
    issues = serializers.ListField(
        child=serializers.UUIDField(),
        required=True,
        min_length=1,
        help_text="Array of work item IDs to create relations with",
    )

    def validate_issues(self, value):
        """Validate that issues list is not empty and contains valid UUIDs."""
        if not value:
            raise serializers.ValidationError("At least one issue ID is required.")
        return value


class IssueRelationRemoveSerializer(serializers.Serializer):
    """
    Serializer for removing issue relations.

    Removes existing relationships between work items by specifying
    the related issue ID.
    """

    related_issue = serializers.UUIDField(
        required=True, help_text="ID of the related work item to remove relation with"
    )


class IssueRelationSerializer(BaseSerializer):
    """
    Serializer for issue relationships showing related issue details.

    Provides comprehensive information about related issues including
    project context, sequence ID, and relationship type.
    """

    id = serializers.UUIDField(source="related_issue.id", read_only=True)
    project_id = serializers.UUIDField(source="related_issue.project_id", read_only=True)
    sequence_id = serializers.IntegerField(source="related_issue.sequence_id", read_only=True)
    name = serializers.CharField(source="related_issue.name", read_only=True)
    relation_type = serializers.CharField(read_only=True)
    state_id = serializers.UUIDField(source="related_issue.state.id", read_only=True)
    priority = serializers.CharField(source="related_issue.priority", read_only=True)

    class Meta:
        model = IssueRelation
        fields = [
            "id",
            "project_id",
            "sequence_id",
            "relation_type",
            "name",
            "state_id",
            "priority",
            "created_by",
            "created_at",
            "updated_at",
            "updated_by",
        ]
        read_only_fields = [
            "workspace",
            "project",
            "created_by",
            "created_at",
            "updated_by",
            "updated_at",
        ]


class RelatedIssueSerializer(BaseSerializer):
    """
    Serializer for reverse issue relationships showing issue details.

    Provides comprehensive information about the source issue in a relationship
    including project context, sequence ID, and relationship type.
    """

    id = serializers.UUIDField(source="issue.id", read_only=True)
    project_id = serializers.PrimaryKeyRelatedField(source="issue.project_id", read_only=True)
    sequence_id = serializers.IntegerField(source="issue.sequence_id", read_only=True)
    name = serializers.CharField(source="issue.name", read_only=True)
    type_id = serializers.UUIDField(source="issue.type.id", read_only=True)
    relation_type = serializers.CharField(read_only=True)
    is_epic = serializers.BooleanField(source="issue.type.is_epic", read_only=True)
    state_id = serializers.UUIDField(source="issue.state.id", read_only=True)
    priority = serializers.CharField(source="issue.priority", read_only=True)

    class Meta:
        model = IssueRelation
        fields = [
            "id",
            "project_id",
            "sequence_id",
            "relation_type",
            "name",
            "type_id",
            "is_epic",
            "state_id",
            "priority",
            "created_by",
            "created_at",
            "updated_by",
            "updated_at",
        ]
        read_only_fields = [
            "workspace",
            "project",
            "created_by",
            "created_at",
            "updated_by",
            "updated_at",
        ]


class IssueAttachmentSerializer(BaseSerializer):
    """
    Serializer for work item file attachments.

    Manages file asset associations with work items including metadata,
    storage information, and access control for document management.
    """

    class Meta:
        model = FileAsset
        fields = "__all__"
        read_only_fields = [
            "id",
            "workspace",
            "project",
            "issue",
            "updated_by",
            "updated_at",
        ]


class IssueCommentCreateSerializer(BaseSerializer):
    """
    Serializer for creating work item comments.

    Handles comment creation with JSON and HTML content support,
    access control, and external integration tracking.
    """

    class Meta:
        model = IssueComment
        fields = [
            "comment_json",
            "comment_html",
            "access",
            "external_source",
            "external_id",
            "labels",
            "speaker_type",
            "speaker_label",
            "speaker_agent_run_id",
        ]
        read_only_fields = [
            "id",
            "workspace",
            "project",
            "issue",
            "created_by",
            "updated_by",
            "created_at",
            "updated_at",
            "deleted_at",
            "actor",
            "comment_stripped",
            "edited_at",
        ]


class IssueCommentSerializer(BaseSerializer):
    """
    Full serializer for work item comments with membership context.

    Provides complete comment data including member status, content formatting,
    and edit tracking for collaborative work item discussions.
    """

    is_member = serializers.BooleanField(read_only=True)

    # Absolute web URL of the issue this comment belongs to (there is no
    # per-comment anchor route in the UI). Omitted when no web base URL is
    # configured. See ``issue_web_url``.
    url = serializers.SerializerMethodField()

    class Meta:
        model = IssueComment
        read_only_fields = [
            "id",
            "workspace",
            "project",
            "issue",
            "created_by",
            "updated_by",
            "created_at",
            "updated_at",
        ]
        exclude = ["comment_stripped", "comment_json"]

    def get_url(self, obj):
        return issue_web_url(
            obj.workspace.slug if obj.workspace_id else None,
            obj.project.identifier if obj.project_id else None,
            obj.issue.sequence_id if obj.issue_id else None,
        )

    def to_representation(self, instance):
        data = super().to_representation(instance)
        # Omit ``url`` entirely when unconfigured (see IssueSerializer note).
        if data.get("url") is None:
            data.pop("url", None)
        return data

    def validate(self, data):
        try:
            if data.get("comment_html", None) is not None:
                parsed = html.fromstring(data["comment_html"])
                parsed_str = html.tostring(parsed, encoding="unicode")
                data["comment_html"] = parsed_str

        except Exception:
            raise serializers.ValidationError("Invalid HTML passed")
        return data


class IssueActivitySerializer(BaseSerializer):
    """
    Serializer for work item activity and change history.

    Tracks and represents work item modifications, state changes,
    and user interactions for audit trails and activity feeds.
    """

    class Meta:
        model = IssueActivity
        exclude = ["created_by", "updated_by"]


class CycleIssueSerializer(BaseSerializer):
    """
    Serializer for work items within cycles.

    Provides cycle context for work items including cycle metadata
    and timing information for sprint and iteration management.
    """

    cycle = CycleSerializer(read_only=True)

    class Meta:
        fields = ["cycle"]


class ModuleIssueSerializer(BaseSerializer):
    """
    Serializer for work items within modules.

    Provides module context for work items including module metadata
    and organizational information for feature-based work grouping.
    """

    module = ModuleSerializer(read_only=True)

    class Meta:
        fields = ["module"]


class LabelLiteSerializer(BaseSerializer):
    """
    Lightweight label serializer for minimal data transfer.

    Provides essential label information with visual properties,
    optimized for UI display and performance-critical operations.
    """

    class Meta:
        model = Label
        fields = ["id", "name", "color"]


class IssueExpandSerializer(BaseSerializer):
    """
    Extended work item serializer with full relationship expansion.

    Provides work items with expanded related data including cycles, modules,
    labels, assignees, and states for comprehensive data representation.
    """

    cycle = CycleLiteSerializer(source="issue_cycle.cycle", read_only=True)
    module = ModuleLiteSerializer(source="issue_module.module", read_only=True)

    labels = serializers.SerializerMethodField()
    assignees = serializers.SerializerMethodField()
    state = StateLiteSerializer(read_only=True)
    description = serializers.JSONField(source="description_json", read_only=True)

    def get_labels(self, obj):
        expand = self.context.get("expand", [])
        if "labels" in expand:
            # Use prefetched data
            return LabelLiteSerializer([il.label for il in obj.label_issue.all()], many=True).data
        return [il.label_id for il in obj.label_issue.all()]

    def get_assignees(self, obj):
        expand = self.context.get("expand", [])
        if "assignees" in expand:
            return UserLiteSerializer([ia.assignee for ia in obj.issue_assignee.all()], many=True).data
        return [ia.assignee_id for ia in obj.issue_assignee.all()]

    class Meta:
        model = Issue
        # Exclude the agent workpad — exposed only through the dedicated
        # workpad endpoint to keep expand/list payloads small.
        exclude = ["workpad"]
        read_only_fields = [
            "id",
            "workspace",
            "project",
            "created_by",
            "updated_by",
            "created_at",
            "updated_at",
        ]


class IssueAttachmentUploadSerializer(serializers.Serializer):
    """
    Serializer for work item attachment upload request validation.

    Handles file upload metadata validation including size, type, and external
    integration tracking for secure work item document attachment workflows.
    """

    name = serializers.CharField(help_text="Original filename of the asset")
    type = serializers.CharField(required=False, help_text="MIME type of the file")
    size = serializers.IntegerField(help_text="File size in bytes")
    external_id = serializers.CharField(
        required=False,
        help_text="External identifier for the asset (for integration tracking)",
    )
    external_source = serializers.CharField(
        required=False, help_text="External source system (for integration tracking)"
    )


class IssueSearchSerializer(serializers.Serializer):
    """
    Serializer for work item search result data formatting.

    Provides standardized search result structure including work item identifiers,
    project context, and workspace information for search API responses.
    """

    id = serializers.CharField(required=True, help_text="Issue ID")
    name = serializers.CharField(required=True, help_text="Issue name")
    sequence_id = serializers.CharField(required=True, help_text="Issue sequence ID")
    project__identifier = serializers.CharField(required=True, help_text="Project identifier")
    project_id = serializers.CharField(required=True, help_text="Project ID")
    workspace__slug = serializers.CharField(required=True, help_text="Workspace slug")


class IssueAdvancedSearchStateSerializer(serializers.Serializer):
    name = serializers.CharField(allow_null=True)
    group = serializers.CharField(allow_null=True)


class IssueAdvancedSearchProjectSerializer(serializers.Serializer):
    id = serializers.CharField()
    identifier = serializers.CharField()
    name = serializers.CharField()


class IssueAdvancedSearchResultSerializer(serializers.Serializer):
    """One match from the CLI / agent-oriented work-item search endpoint.

    Shape is optimized for agents / pi-dash CLI consumption: composed
    human identifier (PROJ-42), a plain-text snippet around the match, a
    relevance score, and the timestamps needed to reason about chronology.
    """

    id = serializers.CharField(help_text="Issue UUID")
    sequence_id = serializers.IntegerField(help_text="Per-project sequence number")
    identifier = serializers.CharField(help_text="Composed identifier, e.g. PROJ-42")
    name = serializers.CharField(help_text="Issue title")
    snippet = serializers.CharField(
        allow_blank=True,
        allow_null=True,
        help_text="Plain-text excerpt of description_stripped around the match",
    )
    state = IssueAdvancedSearchStateSerializer(allow_null=True)
    project = IssueAdvancedSearchProjectSerializer()
    workspace_slug = serializers.CharField()
    created_at = serializers.DateTimeField()
    updated_at = serializers.DateTimeField()
    completed_at = serializers.DateTimeField(allow_null=True)
    rank = serializers.FloatField(help_text="ts_rank score (higher = more relevant)")
    url = serializers.CharField(
        required=False,
        allow_null=True,
        help_text=(
            "Absolute, human-clickable web URL for the issue. Omitted when no "
            "deployment web base URL (WEB_URL / APP_BASE_URL) is configured."
        ),
    )


class IssueAdvancedSearchResponseSerializer(serializers.Serializer):
    query = serializers.CharField()
    count = serializers.IntegerField()
    results = IssueAdvancedSearchResultSerializer(many=True)
