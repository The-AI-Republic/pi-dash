# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.
from rest_framework import status
from rest_framework.exceptions import APIException


class CloudAgentUnavailableAPI(APIException):
    status_code = status.HTTP_409_CONFLICT
    default_detail = {"error": "Pi Dash Cloud Agent is not currently available", "code": "cloud_agent_unavailable"}
    default_code = "cloud_agent_unavailable"
