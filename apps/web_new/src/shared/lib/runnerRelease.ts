// Copyright (c) Pi Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// The one runner release every install command on the site points at.
// Never point at releases/latest, which may resolve to a platform release.
//
// What makes the pin safe lives in the runner release, not here: the
// release workflow (.github/workflows/release.yml) stamps that release's
// install.sh / install.ps1 with its tag and the SHA-256 of every archive,
// and the wrappers (runner/install.sh, runner/install.ps1) check the
// release's Sigstore-signed manifest before installing anything. The
// scheduled web-new-runner-release workflow (checks/check-runner-release.mjs)
// checks exactly that against the published assets of this tag: the
// release exists, carries both wrappers stamped with this tag, the MSI and
// the signed manifest, and the manifest verifies for them.
//
// When to bump: that check also fails once a newer signed pidash-v release
// is published, so security fixes in a newer runner reach the site. Bump
// the tag here, in the parity scenarios that quote it
// (e2e/parity/cloud/docs.spec.ts, downloads.spec.ts and
// e2e/parity/drivers/web-new-marketing.test.ts), and in the old
// frontend and READMEs that carry the same pin.

export const RUNNER_RELEASE_TAG = "pidash-v0.1.38";

export const RUNNER_RELEASE_BASE = `https://github.com/The-AI-Republic/pi-dash/releases/download/${RUNNER_RELEASE_TAG}`;

/** How to check an installer against the signed manifest before running it, as of the pinned tag. */
export const RUNNER_VERIFY_GUIDE_URL = `https://github.com/The-AI-Republic/pi-dash/blob/${RUNNER_RELEASE_TAG}/release/verify/README.md`;
