// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Oracle scenarios (NEWFRONT-393): the estimates settings entry. The
// estimates tab gates on project admin and embeds the shared component
// (loader, illustrated empty state with a creation action, active system
// with deletion only and no edit affordance in OSS per EST-014,
// read-only archived systems, enable switch owning the active reference).
// The retired github sync tab (NEWPIDASH-442) no longer has scenarios:
// its page forwards to General settings.
// Rows: PSET-049.
import { test, expect } from "../fixtures";
import {
  parityProjectIdentifier,
  serverAddProjectMembers,
  serverCleanupProject,
  serverCompleteOnboarding,
  serverCreateArchivedEstimate,
  serverCreateProjectWithFlags,
  serverEstimatesList,
  serverProjectEstimateId,
  serverProvisionWorkspaceMember,
  signInSession,
} from "../helpers/api";
import { specTags, specTitle } from "../helpers/tags";

test(
  specTitle(["PSET-049"], "estimates entry runs loader, empty-create, active delete-only and archived read-only"),
  { tag: specTags(["PSET-049"]) },
  async ({ driver, seed }) => {
    const tag = `NF393 est ${Date.now()}`;
    const session = await signInSession(seed.email, seed.password);
    const projectId = await serverCreateProjectWithFlags(
      seed.workspaceSlug,
      `${tag} project`,
      parityProjectIdentifier("N393"),
      {},
      session
    );
    try {
      await driver.rulesEnsureSignedIn(seed.email, seed.password, seed.workspaceSlug);

      await test.step("a loader covers the section while the list fetch is held", async () => {
        await driver.estimatesDelayListFetch(3_000);
        const opened = driver.estimatesOpenSettings(seed.workspaceSlug, projectId);
        await expect.poll(() => driver.estimatesSkeletonVisible(), { timeout: 30_000 }).toBe(true);
        await opened;
      });

      await test.step("the empty state offers creation", async () => {
        expect(await driver.estimatesEmptyVisible()).toBe(true);
        expect(await driver.estimatesCreateDialogOpen()).toBe(false);
        await driver.estimatesEmptyAddClick();
        await expect.poll(() => driver.estimatesCreateDialogOpen(), { timeout: 20_000 }).toBe(true);
      });

      let createdId = "";
      await test.step("creating through the dialog yields an active system with deletion only", async () => {
        await driver.estimatesPickStarter("Custom");
        await driver.estimatesSubmit();
        expect(await driver.estimatesDialogOpen()).toBe(false);
        const systems = await serverEstimatesList(seed.workspaceSlug, projectId, session);
        expect(systems).toHaveLength(1);
        expect(systems[0]?.name ?? "").not.toBe("");
        createdId = systems[0]?.id ?? "";
        expect(createdId).not.toBe("");
        // The list refetch lands after the dialog closes (same as the
        // states create in PSET-029), so poll for the active row.
        await expect
          .poll(() => driver.estimatesActiveSystemName(), { timeout: 20_000 })
          .toContain(systems[0]?.name ?? "");
        // OSS shape per the estimates area (EST-014): the active row
        // carries a single delete control and no edit affordance.
        expect(await driver.estimatesActiveRowButtonCount()).toBe(1);
        expect(await driver.estimatesEditDeleteActiveRowEditControlVisible()).toBe(false);
        await driver.estimatesActiveRowDeleteClick();
        await expect
          .poll(() => driver.estimatesEditDeleteConfirmDialogTitle(), { timeout: 20_000 })
          .toContain("Delete");
        expect(await driver.estimatesEditDeleteConfirmDialogTitle()).not.toMatch(/update/i);
        await driver.estimatesConfirmDialogCancel();
        expect(await driver.estimatesConfirmDialogOpen()).toBe(false);
        expect((await serverEstimatesList(seed.workspaceSlug, projectId, session)).map((row) => row.id)).toContain(
          systems[0]?.id
        );
      });

      await test.step("archived systems list read-only", async () => {
        const archivedName = `${tag} old`;
        await serverCreateArchivedEstimate(seed.workspaceSlug, projectId, archivedName, ["1", "2"], session);
        await driver.estimatesOpenSettings(seed.workspaceSlug, projectId);
        expect(await driver.estimatesArchivedSectionVisible()).toBe(true);
        expect(await driver.estimatesArchivedNames()).toContain(archivedName);
        expect(await driver.estimatesArchivedRowButtonCount(archivedName)).toBe(0);
      });

      await test.step("the enable switch sets and clears the active reference", async () => {
        // The switch links the store's current active id (the created
        // system), not list position: an archived system now shares the
        // list, so the id captured at creation is the expectation.
        expect(createdId).not.toBe("");
        expect(await serverProjectEstimateId(seed.workspaceSlug, projectId, session)).toBeNull();
        expect(await driver.estimatesEnableSwitchOn()).toBe(false);
        await driver.estimatesEnableSwitchToggle();
        await expect.poll(() => driver.lastToast(), { timeout: 20_000 }).toContain("enabled");
        await expect
          .poll(() => serverProjectEstimateId(seed.workspaceSlug, projectId, session), { timeout: 20_000 })
          .toBe(createdId);
        await driver.estimatesEnableSwitchToggle();
        await expect.poll(() => driver.lastToast(), { timeout: 20_000 }).toContain("disabled");
        await expect
          .poll(() => serverProjectEstimateId(seed.workspaceSlug, projectId, session), { timeout: 20_000 })
          .toBeNull();
      });
    } finally {
      await serverCleanupProject(seed.workspaceSlug, projectId, session);
    }
  }
);

test(
  specTitle(["PSET-049"], "non-admin members get no estimates settings"),
  { tag: specTags(["PSET-049"]) },
  async ({ driver, seed }) => {
    const tag = `NF393 estdeny ${Date.now()}`;
    const session = await signInSession(seed.email, seed.password);
    const member = await serverProvisionWorkspaceMember(seed.workspaceSlug, "nf393estdeny", session);
    await serverCompleteOnboarding(member.session);
    const projectId = await serverCreateProjectWithFlags(
      seed.workspaceSlug,
      `${tag} project`,
      parityProjectIdentifier("N393"),
      {},
      session
    );
    await serverAddProjectMembers(seed.workspaceSlug, projectId, [{ memberId: member.userId, role: 15 }], session);
    try {
      await driver.rulesEnsureSignedIn(member.email, member.password, seed.workspaceSlug);
      await driver.estimatesOpenSettings(seed.workspaceSlug, projectId);
      expect(await driver.estimatesNotAuthorized()).toBe(true);
      expect(await driver.estimatesEnableSwitchVisible()).toBe(false);
    } finally {
      await serverCleanupProject(seed.workspaceSlug, projectId, session);
    }
  }
);
