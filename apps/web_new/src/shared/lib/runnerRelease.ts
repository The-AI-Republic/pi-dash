// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// The one runner release every install command on the site points at. The
// tag is immutable: each release stamps its own install.sh / install.ps1
// with its tag and archive digests, and they verify the release's signed
// manifest before installing anything. Never point at releases/latest,
// which may resolve to a platform release. Bump the tag once a newer
// signed runner release is published. New installs use the opendash-v tag;
// the same release is also published as pidash-v for installed runners
// (docs/wiki/15-releasing.md).

export const RUNNER_RELEASE_TAG = "opendash-v0.1.39";

export const RUNNER_RELEASE_BASE = `https://github.com/The-AI-Republic/pi-dash/releases/download/${RUNNER_RELEASE_TAG}`;

// The Windows MSI ships on the pidash line only (rename design rev 5: the
// opendash-v release has no MSI yet), so its link names the same version's
// pidash-v tag.
export const RUNNER_MSI_RELEASE_BASE = RUNNER_RELEASE_BASE.replace(
  `/download/${RUNNER_RELEASE_TAG}`,
  `/download/${RUNNER_RELEASE_TAG.replace(/^opendash-v/, "pidash-v")}`
);
