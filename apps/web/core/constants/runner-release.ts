/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */

/**
 * The one runner release every pidash install command in the app points at.
 * The tag is immutable: each release stamps its own install.sh / install.ps1
 * with its tag and archive digests, and they verify the release's signed
 * manifest before installing anything. Never use releases/latest, which can
 * resolve to a platform release. Bump the tag once a newer signed runner
 * release is published.
 */
export const RUNNER_RELEASE_TAG = "pidash-v0.1.38";

export const RUNNER_RELEASE_BASE = `https://github.com/The-AI-Republic/pi-dash/releases/download/${RUNNER_RELEASE_TAG}`;
