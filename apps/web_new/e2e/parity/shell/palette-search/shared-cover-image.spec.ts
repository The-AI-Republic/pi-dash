// Copyright (c) Pi Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Cover-image absence (NEWFRONT-127). Row: SHELL-105.
// Target alignment (PDASHOSS01-237): project covers were removed from the
// new system entirely, so no request for cover data leaves the shell —
// no cover image, placeholder, shimmer, or default art renders anywhere
// in the shell. No oracle: the old app still renders covers.
import { test, expect } from "../../fixtures";
import { specTags, specTitle } from "../../helpers/tags";

test.describe("cover-image absence", () => {
  test.beforeEach(async ({ driver, seed }) => {
    // Hook-level budget: body setTimeout calls do not extend running hooks.
    test.setTimeout(300_000);
    await driver.openEntry();
    await driver.signInWithPassword(seed.email, seed.password);
  });

  test(
    specTitle(["SHELL-105"], "cards render no cover slot with no stored cover"),
    { tag: specTags(["SHELL-105"]) },
    async ({ driver, seed }) => {
      test.setTimeout(300_000);
      const projectsPath = `/${seed.workspaceSlug}/projects`;

      await test.step("cards render no cover slot with no stored cover", async () => {
        await driver.goToPath(projectsPath);
        await driver.awaitProjectCard(seed.projectName);
        expect(await driver.cardHasCoverImage(seed.projectName)).toBe(false);
        expect(await driver.projectCardCoverShimmerVisible()).toBe(false);
      });
    }
  );
});
