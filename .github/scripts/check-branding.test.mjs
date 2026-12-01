/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */

// Tests for the user-facing branding check. Run with:
//   node --test .github/scripts/check-branding.test.mjs
import { test } from "node:test";
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import path from "node:path";

import { findBrandingHits, inScope, isLegalNotice, scanFile } from "./check-branding.mjs";

const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "..");

test("flags the upstream product name in UI text, any capitalisation", () => {
  for (const line of [
    'title: "Welcome to Plane"',
    "<p>Plane workspace</p>",
    "// PLane",
    "echo 'Installing PLANE'",
    "Plane's sidebar",
  ]) {
    assert.equal(findBrandingHits(line).length, 1, line);
  }
});

test("flags upstream hosts and image owners", () => {
  assert.equal(findBrandingHits('href="https://docs.plane.so/x"').length, 1);
  assert.equal(findBrandingHits("image: makeplane/plane-frontend").length, 1);
});

test("leaves ordinary English and infrastructure terms alone", () => {
  for (const line of [
    "Modals exist on a different plane",
    "control plane and data plane",
    "Proudly made on Planet Earth",
    "Different Planes of stacking",
    "planEstimateUpdate(before, after)",
    "airplane mode",
  ]) {
    assert.deepEqual(findBrandingHits(line), [], line);
  }
});

test("treats legal notices as untouchable, never as hits", () => {
  for (const line of [
    " * Copyright (c) 2023-present Plane Software, Inc. and contributors",
    "# SPDX-License-Identifier: AGPL-3.0-only (originally from Plane)",
    "Licensed under AGPL-3.0; portions derived from Plane.",
  ]) {
    assert.ok(isLegalNotice(line), line);
    assert.deepEqual(scanFile("apps/web/x.tsx", line), [], line);
  }
});

test("legal notice files and docs are out of scope; UI text and scripts are in", () => {
  for (const p of [
    "LICENSE.txt",
    "COPYRIGHT.txt",
    "README.md",
    "README.ja.md",
    "apps/web/NOTICE",
    "apps/web_new/checks/check-similarity.mjs",
    "rust-api/crates/db/src/lib.rs",
    "apps/web/app/assets/onboarding/issues.webp",
    "packages/tailwind-config/AGENTS.md",
  ]) {
    assert.equal(inScope(p), false, p);
  }
  for (const p of [
    "apps/web/core/components/modules/gantt-chart/modules-list-layout.tsx",
    "apps/web_new/src/routes/god-mode/index.tsx",
    "apps/admin/app/root.tsx",
    "packages/i18n/src/locales/en/translations.json",
    "apps/api/templates/emails/invitations/project_invitation.html",
    "setup.sh",
    "runner/install.ps1",
    "deployments/aio/community/start.sh",
  ]) {
    assert.equal(inScope(p), true, p);
  }
});

test("reports file, line number and text for each hit", () => {
  const hits = scanFile("apps/web/a.tsx", "ok\n// Plane imports\nfine");
  assert.deepEqual(hits, [{ file: "apps/web/a.tsx", line: 2, text: "// Plane imports" }]);
});

test("the repository has no upstream branding in UI text and scripts", () => {
  // Exits non-zero and lists every hit when the tree is not clean.
  const out = execFileSync(process.execPath, [".github/scripts/check-branding.mjs"], {
    cwd: repoRoot,
    encoding: "utf8",
  });
  assert.match(out, /no upstream branding/);
});
