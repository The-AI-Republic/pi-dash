# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.

"""The MinIO export download URL names the uploaded ZIP for any bucket."""

import io
from unittest.mock import patch
from urllib.parse import urlsplit

import boto3
import pytest

from pi_dash.bgtasks import export_task

WORKSPACE = "6d3f9a52-3c1e-4a8e-9a4f-0c3b8f1f2a11"


@pytest.mark.unit
@pytest.mark.parametrize("bucket", ["uploads", "attachments"])
def test_minio_export_url_names_the_object(bucket, settings):
    settings.USE_MINIO = True
    settings.AWS_STORAGE_BUCKET_NAME = bucket
    settings.AWS_S3_ENDPOINT_URL = "http://pi-dash-minio:9000"
    settings.AWS_S3_URL_PROTOCOL = "http:"
    settings.AWS_S3_CUSTOM_DOMAIN = f"localhost:8080/{bucket}"
    settings.AWS_ACCESS_KEY_ID = "access"
    settings.AWS_SECRET_ACCESS_KEY = "secret"

    real_client = boto3.client
    clients = []

    def client(*args, **kwargs):
        made = real_client(*args, region_name="us-east-1", **kwargs)
        made.upload_fileobj = lambda *a, **k: None
        clients.append(made)
        return made

    with (
        patch.object(export_task.boto3, "client", side_effect=client),
        patch.object(export_task, "ExporterHistory") as history,
    ):
        export_task.upload_to_s3(io.BytesIO(b"zip"), WORKSPACE, "abcdef123456", "acme")

    url = urlsplit(history.objects.get.return_value.url)
    assert url.netloc == "localhost:8080"
    assert url.path.startswith(f"/{bucket}/{WORKSPACE}/export-acme-abcdef-")
    assert url.path.endswith(".zip")
