# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

import pytest
from pi_dash.app.serializers import LabelSerializer
from pi_dash.db.models import Project, Label


@pytest.mark.unit
class TestLabelSerializer:
    """Test the LabelSerializer"""

    @pytest.mark.django_db
    def test_label_serializer_create_valid_data(self, db, workspace):
        """Test creating a label with valid data"""
        project = Project.objects.create(name="Test Project", identifier="TEST", workspace=workspace)

        serializer = LabelSerializer(
            data={"name": "Test Label"},
            context={"project_id": project.id},
        )
        assert serializer.is_valid()
        assert serializer.errors == {}
        serializer.save(project_id=project.id)

        label = Label.objects.all().first()
        assert label.name == "Test Label"
        assert label.project == project
        assert label

    @pytest.mark.django_db
    def test_label_serializer_create_duplicate_name(self, db, workspace):
        """Test creating a label with a duplicate name"""
        project = Project.objects.create(name="Test Project", identifier="TEST", workspace=workspace)

        Label.objects.create(name="Test Label", project=project)

        serializer = LabelSerializer(data={"name": "Test Label"}, context={"project_id": project.id})
        assert not serializer.is_valid()
        assert serializer.errors == {"name": ["LABEL_NAME_ALREADY_EXISTS"]}
