# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

import os
from unittest.mock import Mock, patch
import pytest
from pi_dash.settings.storage import S3Storage


@pytest.mark.unit
class TestS3StorageSignedURLExpiration:
    """Test the configurable signed URL expiration in S3Storage"""

    @patch.dict(os.environ, {}, clear=True)
    @patch("pi_dash.settings.storage.boto3")
    def test_default_expiration_without_env_variable(self, mock_boto3):
        """Test that default expiration is 3600 seconds when env variable is not set"""
        # Mock the boto3 client
        mock_boto3.client.return_value = Mock()

        # Create S3Storage instance without SIGNED_URL_EXPIRATION env variable
        storage = S3Storage()

        # Assert default expiration is 3600
        assert storage.signed_url_expiration == 3600

    @patch.dict(os.environ, {"SIGNED_URL_EXPIRATION": "30"}, clear=True)
    @patch("pi_dash.settings.storage.boto3")
    def test_custom_expiration_with_env_variable(self, mock_boto3):
        """Test that expiration is read from SIGNED_URL_EXPIRATION env variable"""
        # Mock the boto3 client
        mock_boto3.client.return_value = Mock()

        # Create S3Storage instance with SIGNED_URL_EXPIRATION=30
        storage = S3Storage()

        # Assert expiration is 30
        assert storage.signed_url_expiration == 30

    @patch.dict(os.environ, {"SIGNED_URL_EXPIRATION": "300"}, clear=True)
    @patch("pi_dash.settings.storage.boto3")
    def test_custom_expiration_multiple_values(self, mock_boto3):
        """Test that expiration works with different custom values"""
        # Mock the boto3 client
        mock_boto3.client.return_value = Mock()

        # Create S3Storage instance with SIGNED_URL_EXPIRATION=300
        storage = S3Storage()

        # Assert expiration is 300
        assert storage.signed_url_expiration == 300

    @patch.dict(
        os.environ,
        {
            "AWS_ACCESS_KEY_ID": "test-key",
            "AWS_SECRET_ACCESS_KEY": "test-secret",
            "AWS_S3_BUCKET_NAME": "test-bucket",
            "AWS_REGION": "us-east-1",
        },
        clear=True,
    )
    @patch("pi_dash.settings.storage.boto3")
    def test_generate_presigned_post_uses_default_expiration(self, mock_boto3):
        """Test that generate_presigned_post uses the configured default expiration"""
        # Mock the boto3 client and its response
        mock_s3_client = Mock()
        mock_s3_client.generate_presigned_post.return_value = {
            "url": "https://test-url.com",
            "fields": {},
        }
        mock_boto3.client.return_value = mock_s3_client

        # Create S3Storage instance
        storage = S3Storage()

        # Call generate_presigned_post without explicit expiration
        storage.generate_presigned_post("test-object", "image/png", 1024)

        # Assert that the boto3 method was called with the default expiration (3600)
        mock_s3_client.generate_presigned_post.assert_called_once()
        call_kwargs = mock_s3_client.generate_presigned_post.call_args[1]
        assert call_kwargs["ExpiresIn"] == 3600

    @patch.dict(
        os.environ,
        {
            "AWS_ACCESS_KEY_ID": "test-key",
            "AWS_SECRET_ACCESS_KEY": "test-secret",
            "AWS_S3_BUCKET_NAME": "test-bucket",
            "AWS_REGION": "us-east-1",
            "SIGNED_URL_EXPIRATION": "60",
        },
        clear=True,
    )
    @patch("pi_dash.settings.storage.boto3")
    def test_generate_presigned_post_uses_custom_expiration(self, mock_boto3):
        """Test that generate_presigned_post uses custom expiration from env variable"""
        # Mock the boto3 client and its response
        mock_s3_client = Mock()
        mock_s3_client.generate_presigned_post.return_value = {
            "url": "https://test-url.com",
            "fields": {},
        }
        mock_boto3.client.return_value = mock_s3_client

        # Create S3Storage instance with SIGNED_URL_EXPIRATION=60
        storage = S3Storage()

        # Call generate_presigned_post without explicit expiration
        storage.generate_presigned_post("test-object", "image/png", 1024)

        # Assert that the boto3 method was called with custom expiration (60)
        mock_s3_client.generate_presigned_post.assert_called_once()
        call_kwargs = mock_s3_client.generate_presigned_post.call_args[1]
        assert call_kwargs["ExpiresIn"] == 60

    @patch.dict(
        os.environ,
        {
            "AWS_ACCESS_KEY_ID": "test-key",
            "AWS_SECRET_ACCESS_KEY": "test-secret",
            "AWS_S3_BUCKET_NAME": "test-bucket",
            "AWS_REGION": "us-east-1",
        },
        clear=True,
    )
    @patch("pi_dash.settings.storage.boto3")
    def test_generate_presigned_url_uses_default_expiration(self, mock_boto3):
        """Test that generate_presigned_url uses the configured default expiration"""
        # Mock the boto3 client and its response
        mock_s3_client = Mock()
        mock_s3_client.generate_presigned_url.return_value = "https://test-url.com"
        mock_boto3.client.return_value = mock_s3_client

        # Create S3Storage instance
        storage = S3Storage()

        # Call generate_presigned_url without explicit expiration
        storage.generate_presigned_url("test-object")

        # Assert that the boto3 method was called with the default expiration (3600)
        mock_s3_client.generate_presigned_url.assert_called_once()
        call_kwargs = mock_s3_client.generate_presigned_url.call_args[1]
        assert call_kwargs["ExpiresIn"] == 3600

    @patch.dict(
        os.environ,
        {
            "AWS_ACCESS_KEY_ID": "test-key",
            "AWS_SECRET_ACCESS_KEY": "test-secret",
            "AWS_S3_BUCKET_NAME": "test-bucket",
            "AWS_REGION": "us-east-1",
            "SIGNED_URL_EXPIRATION": "30",
        },
        clear=True,
    )
    @patch("pi_dash.settings.storage.boto3")
    def test_generate_presigned_url_uses_custom_expiration(self, mock_boto3):
        """Test that generate_presigned_url uses custom expiration from env variable"""
        # Mock the boto3 client and its response
        mock_s3_client = Mock()
        mock_s3_client.generate_presigned_url.return_value = "https://test-url.com"
        mock_boto3.client.return_value = mock_s3_client

        # Create S3Storage instance with SIGNED_URL_EXPIRATION=30
        storage = S3Storage()

        # Call generate_presigned_url without explicit expiration
        storage.generate_presigned_url("test-object")

        # Assert that the boto3 method was called with custom expiration (30)
        mock_s3_client.generate_presigned_url.assert_called_once()
        call_kwargs = mock_s3_client.generate_presigned_url.call_args[1]
        assert call_kwargs["ExpiresIn"] == 30

    @patch.dict(
        os.environ,
        {
            "AWS_ACCESS_KEY_ID": "test-key",
            "AWS_SECRET_ACCESS_KEY": "test-secret",
            "AWS_S3_BUCKET_NAME": "test-bucket",
            "AWS_REGION": "us-east-1",
            "SIGNED_URL_EXPIRATION": "30",
        },
        clear=True,
    )
    @patch("pi_dash.settings.storage.boto3")
    def test_explicit_expiration_overrides_default(self, mock_boto3):
        """Test that explicit expiration parameter overrides the default"""
        # Mock the boto3 client and its response
        mock_s3_client = Mock()
        mock_s3_client.generate_presigned_url.return_value = "https://test-url.com"
        mock_boto3.client.return_value = mock_s3_client

        # Create S3Storage instance with SIGNED_URL_EXPIRATION=30
        storage = S3Storage()

        # Call generate_presigned_url with explicit expiration=120
        storage.generate_presigned_url("test-object", expiration=120)

        # Assert that the boto3 method was called with explicit expiration (120)
        mock_s3_client.generate_presigned_url.assert_called_once()
        call_kwargs = mock_s3_client.generate_presigned_url.call_args[1]
        assert call_kwargs["ExpiresIn"] == 120


@pytest.mark.unit
class TestS3StorageEndpointSelection:
    """Test how ``is_server`` and ``request`` choose the MinIO endpoint used to
    sign presigned URLs."""

    _MINIO_ENV = {
        "AWS_ACCESS_KEY_ID": "test-key",
        "AWS_SECRET_ACCESS_KEY": "test-secret",
        "AWS_S3_BUCKET_NAME": "test-bucket",
        "AWS_REGION": "us-east-1",
        "AWS_S3_ENDPOINT_URL": "http://pi-dash-minio:9000",
        "USE_MINIO": "1",
    }

    def _make_request(self, host="public.example.com", scheme="https"):
        request = Mock()
        request.get_host.return_value = host
        request.scheme = scheme
        return request

    @patch.dict(os.environ, _MINIO_ENV, clear=True)
    @patch("pi_dash.settings.storage.boto3")
    def test_is_server_kwarg_is_accepted(self, mock_boto3):
        """Regression: constructing with ``is_server=True`` must not raise.

        The API-key asset endpoints call ``S3Storage(request=..., is_server=True)``;
        before this parameter existed every such call raised ``TypeError``.
        """
        mock_boto3.client.return_value = Mock()

        storage = S3Storage(request=self._make_request(), is_server=True)

        assert storage.is_server is True

    @patch.dict(os.environ, _MINIO_ENV, clear=True)
    @patch("pi_dash.settings.storage.boto3")
    def test_server_signs_against_internal_endpoint(self, mock_boto3):
        """``is_server=True`` signs against the internal endpoint even with a request."""
        mock_boto3.client.return_value = Mock()

        S3Storage(request=self._make_request(), is_server=True)

        endpoint = mock_boto3.client.call_args[1]["endpoint_url"]
        assert endpoint == "http://pi-dash-minio:9000"

    @patch.dict(os.environ, _MINIO_ENV, clear=True)
    @patch("pi_dash.settings.storage.boto3")
    def test_client_signs_against_request_host(self, mock_boto3):
        """A non-server request signs against the public host the client reached."""
        mock_boto3.client.return_value = Mock()

        S3Storage(request=self._make_request(host="public.example.com", scheme="https"))

        endpoint = mock_boto3.client.call_args[1]["endpoint_url"]
        assert endpoint == "https://public.example.com"

    @patch.dict(os.environ, _MINIO_ENV, clear=True)
    @patch("pi_dash.settings.storage.boto3")
    def test_no_request_falls_back_to_internal_endpoint(self, mock_boto3):
        """With no request the internal endpoint is used regardless of is_server."""
        mock_boto3.client.return_value = Mock()

        S3Storage()

        endpoint = mock_boto3.client.call_args[1]["endpoint_url"]
        assert endpoint == "http://pi-dash-minio:9000"

    @patch.dict(os.environ, _MINIO_ENV, clear=True)
    def test_browser_client_signs_path_style_against_request_origin(self):
        """MinIO mode signs browser URLs path-style on the origin the browser used.

        The proxy forwards ``/<bucket>`` and ``/<bucket>/*`` on that origin to
        MinIO, so the bucket must be in the path, never a subdomain. Pinned
        explicitly so a botocore default change cannot move it.
        """
        storage = S3Storage(request=self._make_request(host="localhost:8080", scheme="http"))

        assert storage.s3_client.meta.config.s3["addressing_style"] == "path"
        post = storage.generate_presigned_post("ws/file.png", "image/png", 1024)
        assert post["url"] == "http://localhost:8080/test-bucket"
        url = storage.generate_presigned_url("ws/file.png")
        assert url.startswith("http://localhost:8080/test-bucket/ws/file.png?")

    @patch.dict(os.environ, _MINIO_ENV, clear=True)
    def test_server_client_uses_path_style_internal_endpoint(self):
        """Server-side calls go to the internal endpoint, path-style."""
        storage = S3Storage(request=self._make_request(), is_server=True)

        assert storage.s3_client.meta.config.s3["addressing_style"] == "path"
        assert storage.s3_client.meta.endpoint_url == "http://pi-dash-minio:9000"
        url = storage.generate_presigned_url("ws/file.png")
        assert url.startswith("http://pi-dash-minio:9000/test-bucket/ws/file.png?")
