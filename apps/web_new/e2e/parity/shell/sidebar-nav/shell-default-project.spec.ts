// Copyright (c) Pi Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// New-feature scenarios (NEWPIDASH-234, DIFF-72): the workspace default
// project is pinned to the top of the sidebar until the member reorders,
// shows a "(default) " prefix on visible names, and offers no delete
// action. No parity-inventory row covers this feature (the inventory
// lists pre-feature rows only), so these titles carry no row tags.
//
// Observed behavior notes: on the new app the sidebar leads with the
// default project while its stored order would rank the freshest join
// first; the default's visible names carry the prefix (sidebar row,
// card, switcher, tab strip); the settings danger zone keeps the default
// project's Delete with a "cannot be deleted" hint instead of a working
// one, and the archived default's card offers Restore without Delete.
// The old app shows raw names in stored order and offers the delete as
// usual (the server still answers 400 only at submit). PSET-012 already
// pins the server-side refusal on both stacks.
import { test, expect } from "../../fixtures";
import {
  patchUserProperties,
  parityProjectIdentifier,
  serverCleanupProject,
  serverCreateApiToken,
  serverCreateProjectWithFlags,
  serverDeleteApiToken,
  serverDeleteProjectV1Raw,
  serverProjectFetchStatus,
  serverProjects,
  signInSession,
} from "../../helpers/api";

async function findDefaultProject(
  workspaceSlug: string,
  session: Awaited<ReturnType<typeof signInSession>>
): Promise<{ id: string; name: string }> {
  const projects = await serverProjects(workspaceSlug, session);
  for (const project of projects) {
    const fetched = await serverProjectFetchStatus(workspaceSlug, project.id, session);
    if (fetched.record?.["is_default"] === true) {
      return { id: project.id, name: (fetched.record["name"] as string | undefined) ?? project.name };
    }
  }
  throw new Error("[parity] the seed carries no default project for the default-project scenario.");
}

test("the sidebar pins the default project first and prefixes its names (DIFF-72)", async ({
  driver,
  seed,
}) => {
  const tag = `NF234 def ${Date.now()}`;
  const secondName = `${tag} project`;
  const session = await signInSession(seed.email, seed.password);
  const defaultProject = await findDefaultProject(seed.workspaceSlug, session);
  const secondId = await serverCreateProjectWithFlags(
    seed.workspaceSlug,
    secondName,
    parityProjectIdentifier("NF234"),
    {},
    session
  );
  // Uncapped baseline: an interrupted overflow run may have left a cap.
  await patchUserProperties(seed.workspaceSlug, session, { navigation_project_limit: 10 });
  try {
    await driver.rulesEnsureSignedIn(seed.email, seed.password, seed.workspaceSlug);

    await test.step("the projects group lists the default first on the new app", async () => {
      await driver.openWorkspaceHome(seed.workspaceSlug);
      await expect.poll(() => driver.sidebarLinkTexts(), { timeout: 60_000 }).toContain(secondName);
      const two = (await driver.sidebarLinkTexts()).filter((link) =>
        [defaultProject.name, secondName].includes(link)
      );
      if (driver.target === "web_new") {
        expect(two).toEqual([defaultProject.name, secondName]);
      } else {
        // The old sidebar has no pin: the freshly joined project sorts first.
        expect(two).toEqual([secondName, defaultProject.name]);
      }
    });

    await test.step("only the new app prefixes the default project's names", async () => {
      const prefixed = `(default) ${defaultProject.name}`;
      if (driver.target === "web_new") {
        await expect.poll(() => driver.hasVisibleText(prefixed), { timeout: 30_000 }).toBe(true);
      } else {
        await expect.poll(() => driver.hasVisibleText(prefixed), { timeout: 30_000 }).toBe(false);
        await expect.poll(() => driver.sidebarLinkTexts(), { timeout: 30_000 }).toContain(defaultProject.name);
      }
    });
  } finally {
    await serverCleanupProject(seed.workspaceSlug, secondId, session);
  }
});

test("the default project's delete is disabled with its reason, not offered (DIFF-72)", async ({
  driver,
  seed,
}) => {
  const session = await signInSession(seed.email, seed.password);
  const defaultProject = await findDefaultProject(seed.workspaceSlug, session);
  await driver.rulesEnsureSignedIn(seed.email, seed.password, seed.workspaceSlug);
  await driver.settingsGeneralOpen(seed.workspaceSlug, defaultProject.id);

  const zone = driver.page.getByTestId("general-danger-zone");
  const del = zone.getByRole("button", { name: "Delete", exact: true });
  if (driver.target === "web_new") {
    // The default project's delete stays visible but disabled with its reason.
    await expect(del).toBeDisabled({ timeout: 30_000 });
    await expect(driver.page.getByText("The default project cannot be deleted.")).toBeVisible({ timeout: 30_000 });
  } else {
    // The old app offers it as usual; the server refuses only at submit (PSET-012).
    await expect(del).toBeEnabled({ timeout: 30_000 });
  }
});

test("the v1 delete path refuses the default project with 400 (DIFF-72)", async ({
  driver,
  seed,
}) => {
  // New-app stack only: the old stack's v1 default-delete answer is not
  // pinned anywhere, and this spec pins the new server's refusal (the app
  // path is PSET-012 on both stacks).
  test.skip(driver.target !== "web_new");
  const session = await signInSession(seed.email, seed.password);
  const defaultProject = await findDefaultProject(seed.workspaceSlug, session);
  const minted = await serverCreateApiToken(session, { label: "NF234 v1 default-delete" });
  try {
    const attempt = await serverDeleteProjectV1Raw(seed.workspaceSlug, defaultProject.id, minted.token);
    expect(attempt.status).toBe(400);
    expect(attempt.body).toContain("Default project cannot be deleted");
    expect((await serverProjectFetchStatus(seed.workspaceSlug, defaultProject.id, session)).status).toBe(200);
  } finally {
    await serverDeleteApiToken(minted.id, session);
  }
});

test("the archived default's card offers restore without delete (DIFF-72)", async ({ driver, seed }) => {
  // New-app only: the old app's archived Restore + Delete footer is pinned
  // by SHELL-038, and the old app offers the default's delete as usual.
  test.skip(driver.target !== "web_new");
  const session = await signInSession(seed.email, seed.password);
  const defaultProject = await findDefaultProject(seed.workspaceSlug, session);
  await driver.rulesEnsureSignedIn(seed.email, seed.password, seed.workspaceSlug);
  // Archive the default (new-app danger-zone path), then read its card.
  await driver.settingsGeneralOpenArchive(seed.workspaceSlug, defaultProject.id);
  await driver.confirmArchive();
  await expect.poll(() => driver.isToastVisible("has been archived successfully"), { timeout: 30_000 }).toBe(true);
  await driver.openArchivedProjects(seed.workspaceSlug);
  await driver.awaitProjectCard(defaultProject.name);
  const escaped = defaultProject.name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const card = driver.page
    .locator('[data-testid="project-card"]')
    .filter({ has: driver.page.getByRole("heading", { name: new RegExp(`^\\(default\\) ${escaped}$`) }) })
    .first();
  await expect(card.getByRole("button", { name: "Restore", exact: true })).toBeVisible({ timeout: 30_000 });
  await expect(card.getByRole("button", { name: "Delete", exact: true })).toHaveCount(0);
  // Restore so the seed workspace keeps its default project unarchived.
  await driver.clickCardRestore(defaultProject.name);
  await driver.confirmRestore();
});
