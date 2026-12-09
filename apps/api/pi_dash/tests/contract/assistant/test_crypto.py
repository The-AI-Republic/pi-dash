# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

import pytest
from cryptography.fernet import Fernet

from pi_dash.assistant import crypto
from pi_dash.assistant.errors import AssistantNotConfigured
from pi_dash.tests.contract.assistant.conftest import FakeKMS


def test_roundtrip(kms_crypto):
    token = crypto.encrypt("sk-secret")
    assert token != b"sk-secret"
    assert b"sk-secret" not in token  # ciphertext is opaque, no plaintext
    assert crypto.decrypt(token) == "sk-secret"


def test_reencrypt_roundtrips(kms_crypto):
    token = crypto.encrypt("sk-rotate")
    rotated = crypto.rotate(token)
    assert rotated != token
    assert crypto.decrypt(rotated) == "sk-rotate"


def test_missing_key_raises(settings, monkeypatch):
    settings.ASSISTANT_KMS_KEY_ID = ""
    monkeypatch.setattr(crypto, "_backend", crypto.AwsKmsBackend(client=FakeKMS()))
    assert not crypto.is_configured()
    with pytest.raises(AssistantNotConfigured):
        crypto.encrypt("x")


def test_fernet_roundtrip(settings, monkeypatch):
    settings.ASSISTANT_CRYPTO_BACKEND = "fernet"
    settings.ASSISTANT_ENCRYPTION_KEY = Fernet.generate_key().decode()
    monkeypatch.setattr(crypto, "_backend", None)

    token = crypto.encrypt("sk-local")
    assert token != b"sk-local"
    assert b"sk-local" not in token
    assert crypto.decrypt(token) == "sk-local"


def test_fernet_rotate_uses_first_key(settings, monkeypatch):
    old_key = Fernet.generate_key().decode()
    new_key = Fernet.generate_key().decode()

    settings.ASSISTANT_CRYPTO_BACKEND = "fernet"
    settings.ASSISTANT_ENCRYPTION_KEY = old_key
    monkeypatch.setattr(crypto, "_backend", None)
    token = crypto.encrypt("sk-rotate-local")

    settings.ASSISTANT_ENCRYPTION_KEY = f"{new_key},{old_key}"
    monkeypatch.setattr(crypto, "_backend", None)
    rotated = crypto.rotate(token)
    assert crypto.decrypt(rotated) == "sk-rotate-local"

    settings.ASSISTANT_ENCRYPTION_KEY = old_key
    monkeypatch.setattr(crypto, "_backend", None)
    with pytest.raises(AssistantNotConfigured):
        crypto.decrypt(rotated)


def test_unknown_backend_raises(settings, monkeypatch):
    settings.ASSISTANT_CRYPTO_BACKEND = "gcp-kms"  # not implemented
    monkeypatch.setattr(crypto, "_backend", None)  # force re-selection
    with pytest.raises(AssistantNotConfigured):
        crypto.get_backend()


def test_decrypt_with_wrong_key_raises(settings, kms_crypto):
    token = crypto.encrypt("sk-secret")
    # A different CMK cannot decrypt a ciphertext minted under another key.
    settings.ASSISTANT_KMS_KEY_ID = "arn:aws:kms:us-west-2:000000000000:key/other-cmk"
    with pytest.raises(AssistantNotConfigured):
        crypto.decrypt(token)


def test_decrypt_empty_returns_empty(kms_crypto):
    assert crypto.decrypt(b"") == ""
