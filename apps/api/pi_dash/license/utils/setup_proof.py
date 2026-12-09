# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""One-time setup proof for the first-admin claim.

The proof is a high-entropy random token. The server keeps only its SHA-256
hex digest on the instance row, so a database read does not reveal a usable
proof. A plain digest (no salt, no slow hash) is enough because the token
carries 256 bits of entropy and is never chosen by a person.
"""

import hashlib
import hmac
import secrets

PROOF_BYTES = 32


def new_setup_proof():
    """Return a fresh proof and the digest to store for it."""
    proof = secrets.token_urlsafe(PROOF_BYTES)
    return proof, digest_setup_proof(proof)


def digest_setup_proof(proof):
    return hashlib.sha256(proof.encode("utf-8")).hexdigest()


def setup_proof_matches(submitted, stored_digest):
    """Constant-time check of a submitted proof against the stored digest.

    A missing proof, or no issued proof, never matches.
    """
    if not submitted or not stored_digest or not isinstance(submitted, str):
        return False
    return hmac.compare_digest(digest_setup_proof(submitted), stored_digest)
