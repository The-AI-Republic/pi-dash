// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Planning journeys on the web app: create a project, a cycle, a module and
// a page, then edit, archive and delete the page.
import { expect, test } from "@playwright/test";

import { gotoProject, seed, signIn, unique } from "./helpers.js";

test.beforeEach(async ({ page }) => {
  await signIn(page);
});

test("create a project", async ({ page }) => {
  const world = seed();
  const ws = process.env["JOURNEY_WORKSPACE"] ?? world.workspace_slug;
  const name = unique("Journey project");
  const shortCode = `J${Date.now().toString(36).slice(-7)}`.toUpperCase();
  await page.goto(`/${ws}/projects/`);
  const header = page.getByTestId("projects-list-header");
  await expect(header).toBeVisible();
  await header.getByRole("button", { name: "Add Project" }).click();
  const dialog = page.getByRole("dialog", { name: "New project" });
  await expect(dialog).toBeVisible();
  await dialog.getByPlaceholder("Project name").fill(name);
  await dialog.getByPlaceholder("Project ID").fill(shortCode);
  await dialog.getByRole("button", { name: "Create project" }).click();
  await expect(dialog).toBeHidden();
  const card = page.getByTestId("project-card").filter({ hasText: name });
  await expect(card).toBeVisible({ timeout: 30_000 });
});

test("create a cycle", async ({ page }) => {
  const title = unique("Journey cycle");
  await gotoProject(page, "cycles");
  await page.getByRole("button", { name: "Add cycle" }).click();
  const dialog = page.getByRole("dialog", { name: "Create cycle" });
  await expect(dialog).toBeVisible();
  await dialog.getByPlaceholder("Title").fill(title);
  await dialog.getByRole("button", { name: "Create cycle", exact: true }).click();
  await expect(dialog).toBeHidden();
  const row = page.getByTestId("cycle-row").filter({ hasText: title });
  await expect(row).toBeVisible({ timeout: 30_000 });
});

test("create a module", async ({ page }) => {
  const title = unique("Journey module");
  await gotoProject(page, "modules");
  await page.getByTestId("modules-add").click();
  const dialog = page.getByRole("dialog", { name: "Create module" });
  await expect(dialog).toBeVisible();
  await dialog.getByPlaceholder("Title").fill(title);
  await dialog.getByRole("button", { name: "Create Module" }).click();
  await expect(dialog).toBeHidden();
  const row = page.locator(`[data-module-name="${title}"]`);
  await expect(row.first()).toBeVisible({ timeout: 30_000 });
});

test("create, edit, archive and delete a page", async ({ page }) => {
  test.setTimeout(300_000);
  const title = unique("Journey page");
  const body = unique("Journey page body");
  await gotoProject(page, "pages");
  await page.getByTestId("pages-quick-create").click();
  await expect(page).toHaveURL(/\/pages\/[0-9a-f-]{36}$/);

  const titleField = page.locator('[contenteditable="true"][aria-label="Page title"]');
  await expect(titleField).toBeVisible({ timeout: 120_000 });
  await titleField.fill(title);
  await page.waitForTimeout(1500);

  const bodyEditor = page.locator('[contenteditable="true"][aria-label="Page body"]');
  await expect(bodyEditor).toBeVisible({ timeout: 30_000 });
  const bodySave = page
    .waitForResponse(
      (response) => response.request().method() === "PATCH" && response.url().includes("/description/"),
      { timeout: 30_000 }
    )
    .catch(() => null);
  await bodyEditor.fill(body);
  await page.keyboard.press("Control+s");
  await bodySave;
  await page.waitForTimeout(500);

  await page.reload();
  const reloadedTitle = page.locator('[contenteditable="true"][aria-label="Page title"]');
  await expect(reloadedTitle).toBeVisible({ timeout: 120_000 });
  await expect(reloadedTitle).toHaveText(title);
  const reloadedBody = page.locator('[contenteditable="true"][aria-label="Page body"]');
  await expect(reloadedBody).toBeVisible({ timeout: 30_000 });
  await expect(reloadedBody).toContainText(body);

  await page.getByRole("button", { name: "Page options" }).click();
  await page.getByRole("menuitem", { name: "Archive" }).click();
  await expect(page.getByText("This page is archived and read-only.")).toBeVisible({ timeout: 30_000 });

  await page.getByRole("button", { name: "Page options" }).click();
  await page.getByRole("menuitem", { name: "Delete" }).click();
  const dialog = page.getByRole("dialog", { name: "Delete page" });
  await expect(dialog).toBeVisible();
  const confirm = dialog.getByRole("button", { name: "Delete", exact: true });
  await expect(confirm).toBeEnabled({ timeout: 30_000 });
  await confirm.click();
  await expect(page).toHaveURL(/\?type=archived/);
  await expect(page.getByText(title, { exact: false })).toHaveCount(0);
});
