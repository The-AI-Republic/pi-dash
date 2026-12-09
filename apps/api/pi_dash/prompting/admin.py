# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

from django import forms
from django.contrib import admin

from pi_dash.prompting.models import PromptSectionOverride, PromptTemplate


class PromptTemplateForm(forms.ModelForm):
    class Meta:
        model = PromptTemplate
        fields = "__all__"
        widgets = {
            "body": forms.Textarea(attrs={"rows": 40, "cols": 120, "class": "vLargeTextField"}),
        }


@admin.register(PromptTemplate)
class PromptTemplateAdmin(admin.ModelAdmin):
    form = PromptTemplateForm
    list_display = ("name", "workspace", "is_active", "version", "updated_at")
    list_filter = ("name", "is_active", "workspace")
    search_fields = ("name", "workspace__slug")
    readonly_fields = ("id", "created_at", "updated_at", "version", "updated_by")

    def get_readonly_fields(self, request, obj=None):
        ro = list(super().get_readonly_fields(request, obj))
        if obj and obj.is_global_default:
            # Guard the global default against accidental workspace-admin edits;
            # superusers still edit via shell or the management command.
            if not request.user.is_superuser:
                ro.extend(["workspace", "name", "body", "is_active"])
        return ro

    def save_model(self, request, obj, form, change):
        # Populate the audit field — the admin is currently the only surface
        # that edits templates, so this is where ``updated_by`` gets set until
        # a dedicated REST endpoint lands.
        obj.updated_by = request.user
        super().save_model(request, obj, form, change)


@admin.register(PromptSectionOverride)
class PromptSectionOverrideAdmin(admin.ModelAdmin):
    list_display = (
        "section_key",
        "workspace",
        "user",
        "is_active",
        "version",
        "needs_attention",
        "updated_at",
    )
    list_filter = ("section_key", "is_active", "needs_attention", "workspace")
    search_fields = ("section_key", "workspace__slug", "user__email")
    readonly_fields = ("id", "created_at", "updated_at", "version", "updated_by")
