# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

from django.contrib import admin

# NOTE: ``django.contrib.admin`` is not in ``INSTALLED_APPS`` and the root
# URLconf mounts no ``admin/`` route, so Django never autodiscovers this
# module and nothing here is reachable at runtime (``/admin/runner/runner/``
# returns 404). ``manage.py check`` registers no ``admin.E###`` checks either,
# so it cannot validate these classes. The declarations are kept because they
# encode the intended columns/filters, but treat any acceptance criterion
# phrased as "visible in admin" as unmet until an admin surface is mounted.

from pi_dash.runner.models import (
    AgentChatApprovalRequest,
    AgentChatEvent,
    AgentChatMessage,
    AgentChatSession,
    AgentRun,
    AgentRunEvent,
    ApprovalRequest,
    DevMachine,
    EngineCredential,
    EngineCredentialRevokeReason,
    MachineToken,
    Runner,
    RunnerForceRefresh,
    RunnerSession,
)


@admin.register(DevMachine)
class DevMachineAdmin(admin.ModelAdmin):
    list_display = (
        "id",
        "owner",
        "host_label",
        "visibility",
        "last_seen_at",
        "revoked_at",
    )
    list_filter = ("visibility", "revoked_at")
    search_fields = ("owner__email", "host_label", "label")
    readonly_fields = ("created_at", "updated_at")


@admin.register(Runner)
class RunnerAdmin(admin.ModelAdmin):
    list_display = (
        "name",
        "owner",
        "workspace",
        "dev_machine",
        "visibility",
        "status",
        "provisioning",
        "runner_version",
        "codex_version",
        "host_label",
        "refresh_token_generation",
        "last_heartbeat_at",
        "revoked_at",
    )
    list_filter = ("status", "visibility", "provisioning", "workspace")
    search_fields = ("name", "owner__email", "host_label")

    @admin.display(description="codex version")
    def codex_version(self, obj):
        # Support's "which build is this user on" signal (design §15.1). The
        # engine version is whitelisted into ``dev_metadata.codex_version`` at
        # session open (see ``session_service._merge_dev_metadata``).
        if isinstance(obj.dev_metadata, dict):
            return obj.dev_metadata.get("codex_version") or "—"
        return "—"
    readonly_fields = (
        "refresh_token_hash",
        "refresh_token_fingerprint",
        "previous_refresh_token_hash",
        "enrollment_token_hash",
        "enrollment_token_fingerprint",
        "enrolled_at",
        "created_at",
    )


@admin.register(RunnerSession)
class RunnerSessionAdmin(admin.ModelAdmin):
    list_display = (
        "id",
        "runner",
        "protocol_version",
        "created_at",
        "last_seen_at",
        "revoked_at",
        "revoked_reason",
    )
    list_filter = ("revoked_reason",)


@admin.register(RunnerForceRefresh)
class RunnerForceRefreshAdmin(admin.ModelAdmin):
    list_display = ("runner", "min_rtg", "reason", "created_at")


@admin.register(MachineToken)
class MachineTokenAdmin(admin.ModelAdmin):
    list_display = (
        "id",
        "user",
        "dev_machine",
        "workspace",
        "host_label",
        "is_service",
        "created_at",
        "last_used_at",
        "revoked_at",
    )
    list_filter = ("is_service",)
    search_fields = ("user__email", "host_label", "dev_machine__host_label")
    readonly_fields = ("token_hash", "token_fingerprint", "created_at")


@admin.register(EngineCredential)
class EngineCredentialAdmin(admin.ModelAdmin):
    """Engine credentials (built_engine_as_runner §4.3). Read-only except
    for the revoke action, which goes through the service so the machine's
    sign-in state and the audit log follow."""

    list_display = (
        "id",
        "user",
        "dev_machine",
        "fingerprint",
        "created_at",
        "expires_at",
        "last_used_at",
        "revoked_at",
        "revoked_reason",
    )
    list_filter = ("revoked_reason",)
    search_fields = ("user__email", "dev_machine__host_label", "fingerprint")
    readonly_fields = (
        "user",
        "dev_machine",
        "token_hash",
        "fingerprint",
        "created_at",
        "expires_at",
        "last_used_at",
        "revoked_at",
        "revoked_reason",
    )
    actions = ["revoke_selected"]

    def has_add_permission(self, request):
        return False

    @admin.action(description="Revoke selected engine credentials")
    def revoke_selected(self, request, queryset):
        from pi_dash.runner.services.engine_credentials import revoke_engine_credential

        count = 0
        for credential in queryset.filter(revoked_at__isnull=True).select_related("dev_machine"):
            if revoke_engine_credential(credential.dev_machine, reason=EngineCredentialRevokeReason.ADMIN):
                count += 1
        self.message_user(request, f"Revoked {count} engine credential(s).")


@admin.register(AgentRun)
class AgentRunAdmin(admin.ModelAdmin):
    list_display = (
        "id",
        "status",
        "runner",
        "owner",
        "llm_model",
        "total_tokens",
        "started_at",
        "ended_at",
    )
    list_filter = ("status",)
    search_fields = ("id", "runner__name", "llm_model")


@admin.register(AgentRunEvent)
class AgentRunEventAdmin(admin.ModelAdmin):
    list_display = ("id", "agent_run", "seq", "kind", "created_at")
    list_filter = ("kind",)


@admin.register(ApprovalRequest)
class ApprovalRequestAdmin(admin.ModelAdmin):
    list_display = ("id", "agent_run", "kind", "status", "requested_at", "decided_at")
    list_filter = ("status", "kind")


@admin.register(AgentChatSession)
class AgentChatSessionAdmin(admin.ModelAdmin):
    list_display = (
        "id",
        "runner",
        "created_by",
        "status",
        "active_turn_id",
        "last_message_at",
        "closed_at",
    )
    list_filter = ("status", "agent_kind")
    search_fields = ("id", "runner__name", "created_by__email")


@admin.register(AgentChatMessage)
class AgentChatMessageAdmin(admin.ModelAdmin):
    list_display = ("id", "session", "role", "status", "seq", "created_at")
    list_filter = ("role", "status")


@admin.register(AgentChatEvent)
class AgentChatEventAdmin(admin.ModelAdmin):
    list_display = ("id", "session", "seq", "kind", "created_at")
    list_filter = ("kind",)


@admin.register(AgentChatApprovalRequest)
class AgentChatApprovalRequestAdmin(admin.ModelAdmin):
    list_display = ("id", "session", "kind", "status", "requested_at", "decided_at")
    list_filter = ("status", "kind")
