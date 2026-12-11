// Copyright (c) Pi Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Oracle scenarios (NEWFRONT-389): emblem artwork on the General tab —
// the emblem picker swaps the project mark and it persists through the
// normal save. Rows: PSET-007.
//
// Observed behavior notes: the emblem opens an emoji/material picker and
// marks the form dirty without saving on its own. Cover artwork was
// removed from the new system (PDASHOSS01-237): no cover control, gallery,
// upload or search renders, so the former cover gallery/upload/failure
// scenarios are gone and only the emblem scenario remains.
import { test, expect } from "../fixtures";
import {
  parityProjectIdentifier,
  serverCleanupProject,
  serverCreateProjectWithFlags,
  serverProjectRecord,
  signInSession,
} from "../helpers/api";
import { specTags, specTitle } from "../helpers/tags";

test(
  specTitle(["PSET-007"], "emblem picker swaps the mark and the save persists it"),
  { tag: specTags(["PSET-007"]) },
  async ({ driver, seed }) => {
    const tag = `NF389 emblem ${Date.now()}`;
    const session = await signInSession(seed.email, seed.password);
    const projectId = await serverCreateProjectWithFlags(
      seed.workspaceSlug,
      `${tag} project`,
      parityProjectIdentifier("N389"),
      {},
      session
    );
    try {
      await driver.rulesEnsureSignedIn(seed.email, seed.password, seed.workspaceSlug);
      await driver.settingsGeneralOpen(seed.workspaceSlug, projectId);

      await driver.settingsGeneralEmblemOpen();
      expect(await driver.settingsGeneralEmblemPickerVisible()).toBe(true);
      await driver.settingsGeneralEmblemPick("🚀");
      await driver.settingsGeneralSave();
      // The mark persists as decimal unified codepoints ("128640" for
      // U+1F680), not the raw character.
      const unified = [..."🚀"].map((part) => String(part.codePointAt(0))).join("-");
      await expect
        .poll(
          async () =>
            JSON.stringify((await serverProjectRecord(seed.workspaceSlug, projectId, session))["logo_props"] ?? ""),
          { timeout: 30_000 }
        )
        .toContain(unified);
    } finally {
      await serverCleanupProject(seed.workspaceSlug, projectId, session);
    }
  }
);
