# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

# Third party imports
from rest_framework import serializers

# Python imports
import re

# Module imports
from .base import BaseSerializer, DynamicBaseSerializer
from django.db.models import Max
from pi_dash.app.serializers.workspace import WorkspaceLiteSerializer
from pi_dash.app.serializers.user import UserLiteSerializer, UserAdminLiteSerializer
from pi_dash.db.models import (
    Project,
    ProjectMember,
    ProjectMemberInvite,
    ProjectIdentifier,
    DeployBoard,
    ProjectPublicMember,
    IssueSequence,
)
from pi_dash.db.models.issue_agent_ticker import INFINITE_MAX_TICKS
from pi_dash.utils.content_validator import (
    validate_html_content,
)

# Agent ticking policy bounds. ``INFINITE_MAX_TICKS`` (``-1``) is the
# infinite-pool sentinel, imported from the ticker model so the two can never
# drift; the floor on cadence keeps a project from arming a clock that re-runs
# an agent faster than the ticker's own one-minute scan can service it.
MIN_CADENCE_SECONDS = 60


def _validate_cadence_seconds(interval):
    if interval < MIN_CADENCE_SECONDS:
        raise serializers.ValidationError(detail="AGENT_CADENCE_TOO_SHORT")

    return interval


class ProjectSerializer(BaseSerializer):
    workspace_detail = WorkspaceLiteSerializer(source="workspace", read_only=True)
    inbox_view = serializers.BooleanField(read_only=True, source="intake_view")
    agent_executor_options = serializers.SerializerMethodField()

    def get_agent_executor_options(self, project):
        from pi_dash.core.agent_execution import agent_executor_options

        request = self.context.get("request")
        user = getattr(request, "user", None) if request else None
        return agent_executor_options(project, user=user if user and user.is_authenticated else None)

    class Meta:
        model = Project
        fields = "__all__"
        read_only_fields = ["workspace", "deleted_at"]

    def validate_default_work_type(self, default_work_type):
        # Same rule as the external serializers: a registered key or blank
        # (``Project.save`` resolves the default at creation). Without this,
        # the web settings form could store any string and every inheriting
        # issue would silently compose with the fallback work type.
        if default_work_type:
            from pi_dash.prompting.work_types import WORK_TYPES

            if default_work_type not in WORK_TYPES:
                raise serializers.ValidationError(f"unknown work type; expected one of {sorted(WORK_TYPES)}")
        return default_work_type

    def validate_name(self, name):
        project_id = self.instance.id if self.instance else None
        workspace_id = self.context["workspace_id"]

        if re.match(Project.FORBIDDEN_IDENTIFIER_CHARS_PATTERN, name):
            raise serializers.ValidationError(detail="PROJECT_NAME_CANNOT_CONTAIN_SPECIAL_CHARACTERS")

        project = Project.objects.filter(name=name, workspace_id=workspace_id)

        if project_id:
            project = project.exclude(id=project_id)

        if project.exists():
            raise serializers.ValidationError(
                detail="PROJECT_NAME_ALREADY_EXIST",
            )

        return name

    def validate_identifier(self, identifier):
        project_id = self.instance.id if self.instance else None
        workspace_id = self.context["workspace_id"]

        if re.match(Project.FORBIDDEN_IDENTIFIER_CHARS_PATTERN, identifier):
            raise serializers.ValidationError(detail="PROJECT_IDENTIFIER_CANNOT_CONTAIN_SPECIAL_CHARACTERS")

        project = Project.objects.filter(identifier=identifier, workspace_id=workspace_id)

        if project_id:
            project = project.exclude(id=project_id)

        if project.exists():
            raise serializers.ValidationError(
                detail="PROJECT_IDENTIFIER_ALREADY_EXIST",
            )

        return identifier

    def validate_agent_default_max_ticks(self, max_ticks):
        """Guard the per-work-item run pool.

        ``-1`` is the infinite sentinel (``IssueAgentTicker.INFINITE_MAX_TICKS``);
        anything else must leave at least one run in the pool. ``0`` would arm a
        clock that can never fire, and other negatives would read as infinite in
        some code paths and as exhausted in others.
        """
        if max_ticks != INFINITE_MAX_TICKS and max_ticks < 1:
            raise serializers.ValidationError(detail="AGENT_MAX_TICKS_MUST_BE_POSITIVE_OR_INFINITE")

        return max_ticks

    def validate_agent_default_interval_seconds(self, interval):
        return _validate_cadence_seconds(interval)

    def validate_agent_review_default_interval_seconds(self, interval):
        return _validate_cadence_seconds(interval)

    def validate_agent_test_default_interval_seconds(self, interval):
        return _validate_cadence_seconds(interval)

    def validate(self, data):
        # Runner is the only executor (built_engine_as_runner §6). Older
        # clients still send ``cloud_agent`` / ``managed_runner``; store
        # ``local_runner`` and let the project's default pod decide who runs.
        if "default_agent_executor" in data:
            from pi_dash.core.agent_execution import normalize_executor_write

            data["default_agent_executor"] = normalize_executor_write(data["default_agent_executor"])
        if self.instance and self.instance.is_default and data.get("is_default") is False:
            raise serializers.ValidationError(
                "Default project cannot be unset without assigning another default project."
            )

        # Validate description content for security
        if "description_html" in data and data["description_html"]:
            is_valid, error_msg, sanitized_html = validate_html_content(str(data["description_html"]))
            # Update the data with sanitized HTML if available
            if sanitized_html is not None:
                data["description_html"] = sanitized_html

            if not is_valid:
                raise serializers.ValidationError({"error": "html content is not valid"})

        return data

    def create(self, validated_data):
        workspace_id = self.context["workspace_id"]

        project = Project.objects.create(**validated_data, workspace_id=workspace_id)

        ProjectIdentifier.objects.create(name=project.identifier, project=project, workspace_id=workspace_id)

        return project


class ProjectLiteSerializer(BaseSerializer):
    class Meta:
        model = Project
        fields = [
            "id",
            "identifier",
            "name",
            "cover_image",
            "cover_image_url",
            "logo_props",
            "description",
            "is_default",
        ]
        read_only_fields = fields


class ProjectListSerializer(DynamicBaseSerializer):
    is_favorite = serializers.BooleanField(read_only=True)
    sort_order = serializers.FloatField(read_only=True)
    member_role = serializers.IntegerField(read_only=True)
    anchor = serializers.CharField(read_only=True)
    members = serializers.SerializerMethodField()
    cover_image_url = serializers.CharField(read_only=True)
    inbox_view = serializers.BooleanField(read_only=True, source="intake_view")
    next_work_item_sequence = serializers.SerializerMethodField()
    agent_executor_options = serializers.SerializerMethodField()

    def get_agent_executor_options(self, project):
        from pi_dash.core.agent_execution import agent_executor_options

        request = self.context.get("request")
        user = getattr(request, "user", None) if request else None
        return agent_executor_options(project, user=user if user and user.is_authenticated else None)

    def get_members(self, obj):
        project_members = getattr(obj, "members_list", None)
        if project_members is not None:
            # Filter members by the project ID
            return [member.member_id for member in project_members if member.is_active and not member.member.is_bot]
        return []

    def get_next_work_item_sequence(self, obj):
        """Get the next sequence ID that will be assigned to a new issue"""
        max_sequence = IssueSequence.objects.filter(project_id=obj.id).aggregate(max_seq=Max("sequence"))["max_seq"]
        return (max_sequence + 1) if max_sequence else 1

    class Meta:
        model = Project
        fields = "__all__"


class ProjectDetailSerializer(BaseSerializer):
    # workspace = WorkSpaceSerializer(read_only=True)
    default_assignee = UserLiteSerializer(read_only=True)
    project_lead = UserLiteSerializer(read_only=True)
    is_favorite = serializers.BooleanField(read_only=True)
    sort_order = serializers.FloatField(read_only=True)
    member_role = serializers.IntegerField(read_only=True)
    anchor = serializers.CharField(read_only=True)
    agent_executor_options = serializers.SerializerMethodField()

    def get_agent_executor_options(self, project):
        from pi_dash.core.agent_execution import agent_executor_options

        request = self.context.get("request")
        user = getattr(request, "user", None) if request else None
        return agent_executor_options(project, user=user if user and user.is_authenticated else None)

    class Meta:
        model = Project
        fields = "__all__"


class ProjectMemberSerializer(BaseSerializer):
    workspace = WorkspaceLiteSerializer(read_only=True)
    project = ProjectLiteSerializer(read_only=True)
    member = UserLiteSerializer(read_only=True)

    class Meta:
        model = ProjectMember
        fields = "__all__"


class ProjectMemberPreferenceSerializer(BaseSerializer):
    class Meta:
        model = ProjectMember
        fields = ["preferences", "project_id", "member_id", "workspace_id"]

    def validate_preferences(self, value):
        preferences = self.instance.preferences

        preferences.update(value)
        return preferences


class ProjectMemberAdminSerializer(BaseSerializer):
    workspace = WorkspaceLiteSerializer(read_only=True)
    project = ProjectLiteSerializer(read_only=True)
    member = UserAdminLiteSerializer(read_only=True)

    class Meta:
        model = ProjectMember
        fields = "__all__"


class ProjectMemberRoleSerializer(DynamicBaseSerializer):
    original_role = serializers.IntegerField(source="role", read_only=True)

    class Meta:
        model = ProjectMember
        fields = ("id", "role", "member", "project", "original_role", "created_at")
        read_only_fields = ["original_role", "created_at"]


class ProjectMemberInviteSerializer(BaseSerializer):
    project = ProjectLiteSerializer(read_only=True)
    workspace = WorkspaceLiteSerializer(read_only=True)

    class Meta:
        model = ProjectMemberInvite
        fields = "__all__"


class ProjectIdentifierSerializer(BaseSerializer):
    class Meta:
        model = ProjectIdentifier
        fields = "__all__"


class ProjectMemberLiteSerializer(BaseSerializer):
    member = UserLiteSerializer(read_only=True)
    is_subscribed = serializers.BooleanField(read_only=True)

    class Meta:
        model = ProjectMember
        fields = ["member", "id", "is_subscribed"]
        read_only_fields = fields


class DeployBoardSerializer(BaseSerializer):
    project_details = ProjectLiteSerializer(read_only=True, source="project")
    workspace_detail = WorkspaceLiteSerializer(read_only=True, source="workspace")

    class Meta:
        model = DeployBoard
        fields = "__all__"
        read_only_fields = ["workspace", "project", "anchor"]


class ProjectPublicMemberSerializer(BaseSerializer):
    class Meta:
        model = ProjectPublicMember
        fields = "__all__"
        read_only_fields = ["workspace", "project", "member"]
