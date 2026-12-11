# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

# third party
from rest_framework.permissions import AllowAny
from rest_framework import status
from rest_framework.response import Response

from pi_dash.db.models import DeployBoard, Project

from .base import BaseAPIView
from pi_dash.space.serializer.project import ProjectLiteSerializer


class ProjectMetaDataEndpoint(BaseAPIView):
    permission_classes = [AllowAny]

    def get(self, request, anchor):
        try:
            deploy_board = DeployBoard.objects.get(anchor=anchor, entity_name="project")
        except DeployBoard.DoesNotExist:
            return Response({"error": "Project is not published"}, status=status.HTTP_404_NOT_FOUND)

        try:
            project_id = deploy_board.entity_identifier
            project = Project.objects.get(id=project_id)
        except Project.DoesNotExist:
            return Response({"error": "Project is not published"}, status=status.HTTP_404_NOT_FOUND)

        serializer = ProjectLiteSerializer(project)
        return Response(serializer.data, status=status.HTTP_200_OK)
