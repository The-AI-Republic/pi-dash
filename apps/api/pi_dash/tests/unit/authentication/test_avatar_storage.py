# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""OAuth avatar storage calls are server-to-server.

With the bundled MinIO the browser-facing origin (``localhost:8080``) is not
reachable from inside the container, so the avatar upload, its metadata HEAD
and the old-avatar delete must go to the internal endpoint.
"""

import os
from unittest.mock import MagicMock, patch

import pytest
from django.test import RequestFactory

from pi_dash.authentication.adapter.base import Adapter
from pi_dash.settings.storage import S3Storage

INTERNAL = "http://pi-dash-minio:9000"
MINIO_ENV = {
    "USE_MINIO": "1",
    "AWS_S3_ENDPOINT_URL": INTERNAL,
    "AWS_S3_BUCKET_NAME": "uploads",
    "AWS_ACCESS_KEY_ID": "access",
    "AWS_SECRET_ACCESS_KEY": "secret",
    "AWS_REGION": "us-east-1",
}


class RecordingStorage(S3Storage):
    """The real constructor; the network calls only record the endpoint."""

    endpoints = []

    def upload_file(self, **kwargs):
        self.endpoints.append(self.s3_client.meta.endpoint_url)
        return True

    def get_object_metadata(self, **kwargs):
        self.endpoints.append(self.s3_client.meta.endpoint_url)
        return {}

    def delete_files(self, **kwargs):
        self.endpoints.append(self.s3_client.meta.endpoint_url)
        return True


def adapter():
    instance = Adapter.__new__(Adapter)
    instance.request = RequestFactory().get("/auth/github/callback/", HTTP_HOST="localhost:8080")
    instance.provider = "github"
    instance.get_avatar_download_headers = lambda: {}
    return instance


@pytest.fixture(autouse=True)
def recorded():
    RecordingStorage.endpoints = []
    return RecordingStorage.endpoints


@pytest.mark.unit
@patch.dict(os.environ, MINIO_ENV)
@patch("pi_dash.authentication.adapter.base.S3Storage", RecordingStorage)
class TestAvatarStorageEndpoint:
    @patch("pi_dash.authentication.adapter.base.FileAsset")
    @patch("pi_dash.authentication.adapter.base.requests.get")
    def test_avatar_upload_uses_the_internal_endpoint(self, get, file_asset, recorded, settings):
        settings.ALLOWED_HOSTS = ["localhost"]
        response = MagicMock(headers={"Content-Type": "image/png"}, content=b"png")
        response.iter_content.return_value = [b"png"]
        get.return_value = response

        assert adapter().download_and_upload_avatar("https://avatars.example/u.png", MagicMock()) is not None
        assert recorded == [INTERNAL, INTERNAL]

    @patch("pi_dash.authentication.adapter.base.FileAsset")
    def test_old_avatar_delete_uses_the_internal_endpoint(self, file_asset, recorded, settings):
        settings.ALLOWED_HOSTS = ["localhost"]
        file_asset.objects.get.return_value = MagicMock(asset=MagicMock())
        file_asset.DoesNotExist = type("DoesNotExist", (Exception,), {})

        adapter().delete_old_avatar(MagicMock(avatar_asset=True))
        assert recorded == [INTERNAL]
