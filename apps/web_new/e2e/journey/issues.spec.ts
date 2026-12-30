// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Work-item journeys on the web app: create, edit, change state, assign,
// comment, relate, attach and delete.
import { expect, test } from "@playwright/test";

import { createIssueViaUi, openIssue, seed, signIn, unique } from "./helpers.js";

test.beforeEach(async ({ page }) => {
  await signIn(page);
});

test("create and edit a work item", async ({ page }) => {
  const world = seed();
  const memberName = process.env["JOURNEY_MEMBER_NAME"] ?? world.member_name;
  const title = unique("Journey issue");
  const key = await createIssueViaUi(page, title);
  await openIssue(page, key);

  const newTitle = `${title} edited`;
  const titleField = page.getByLabel("Title");
  await expect(titleField).toBeVisible();
  const titleSave = page
    .waitForResponse(
      (response) => ["PATCH", "PUT"].includes(response.request().method()) && response.url().includes("/work-items/"),
      { timeout: 20_000 }
    )
    .catch(() => null);
  await titleField.fill(newTitle);
  await titleField.blur();
  await titleSave;
  await page.reload();
  await expect(page.getByLabel("Title")).toHaveValue(newTitle);

  const description = unique("Journey description");
  const addDescription = page.getByRole("button", { name: "Add a description" });
  if ((await addDescription.count()) > 0) await addDescription.click();
  const editor = page.locator('[contenteditable="true"][aria-label="Description"]');
  await expect(editor).toBeVisible();
  const bodySave = page
    .waitForResponse(
      (response) => ["PATCH", "PUT"].includes(response.request().method()) && response.url().includes("/work-items/"),
      { timeout: 20_000 }
    )
    .catch(() => null);
  await editor.fill(description);
  await editor.blur();
  await bodySave;
  await page.reload();
  await expect(page.getByText(description, { exact: false })).toBeVisible();

  const sidebar = page.locator('aside[aria-label="Properties"]');
  await sidebar
    .getByRole("button", { name: /^(Set state|Backlog|Todo|In Progress|In Review|Done|Cancelled)$/ })
    .click();
  const states = page.getByRole("listbox", { name: "States" });
  await expect(states).toBeVisible();
  await states.getByRole("option", { name: /In Progress/ }).click();
  await expect(sidebar.getByRole("button", { name: "In Progress" })).toBeVisible();

  await sidebar.getByRole("button", { name: "Add assignees" }).click();
  const members = page.getByRole("listbox", { name: "Members" });
  await expect(members).toBeVisible();
  await members.getByRole("option", { name: new RegExp(memberName) }).click();
  await page.keyboard.press("Escape");
  await expect(sidebar.getByRole("button", { name: new RegExp(memberName) })).toBeVisible();
});

test("comment on a work item", async ({ page }) => {
  const key = await createIssueViaUi(page, unique("Journey comment issue"));
  await openIssue(page, key);
  const body = unique("Journey comment body");
  const composer = page.locator('form[aria-label="Add comment"]');
  const editor = composer.locator('[contenteditable="true"][aria-label="Add comment"]');
  await expect(editor).toBeVisible();
  await editor.fill(body);
  await composer.getByRole("button", { name: "Comment", exact: true }).click();
  await expect(page.getByRole("article").filter({ hasText: body })).toBeVisible();
});

test("relate two work items", async ({ page }) => {
  const firstTitle = unique("Journey relation source");
  const firstKey = await createIssueViaUi(page, firstTitle);
  const secondTitle = unique("Journey relation target");
  const secondKey = await createIssueViaUi(page, secondTitle);
  await openIssue(page, firstKey);
  await page.locator('[data-widget-action="Add relation"]').click();
  await page.getByRole("menuitem", { name: "Relates to" }).click();
  const dialog = page.getByRole("dialog", { name: "Add relates to" });
  await expect(dialog).toBeVisible();
  await dialog.getByPlaceholder("Search by name or identifier").fill(secondTitle);
  await dialog.getByRole("option", { name: new RegExp(secondTitle) }).click();
  await dialog.getByRole("button", { name: "Add selected work items" }).click();
  await expect(dialog).toBeHidden();
  const group = page.getByTestId("relation-group-relates_to");
  await expect(group).toBeVisible();
  await expect(group).toContainText(secondKey);
});

test("attach and delete a work item attachment", async ({ page }) => {
  const key = await createIssueViaUi(page, unique("Journey attachment issue"));
  await openIssue(page, key);
  const fileName = "journey-note.txt";
  const chooserPromise = page.waitForEvent("filechooser");
  await page.locator('[data-widget-action="Attach"]').click();
  const chooser = await chooserPromise;
  await chooser.setFiles({
    name: fileName,
    mimeType: "text/plain",
    buffer: Buffer.from("journey attachment\n", "utf8"),
  });
  const widget = page.locator('section[aria-label="Attachments"]');
  await expect(widget.getByText(fileName, { exact: false }).first()).toBeVisible({ timeout: 60_000 });
  await widget.getByRole("button", { name: `Actions for ${fileName}` }).click();
  await page.getByRole("menuitem", { name: "Delete" }).click();
  const dialog = page.getByRole("dialog", { name: "Delete attachment" });
  await expect(dialog).toBeVisible();
  await dialog.getByRole("button", { name: "Delete", exact: true }).click();
  await expect(dialog).toBeHidden();
  await expect(widget.getByText(fileName, { exact: false })).toHaveCount(0);
});

test("delete a work item", async ({ page }) => {
  const title = unique("Journey delete issue");
  const key = await createIssueViaUi(page, title);
  await openIssue(page, key);
  await page.getByTestId("detail-menu-trigger").click();
  await page.getByRole("menuitem", { name: "Delete" }).click();
  const dialog = page.getByRole("dialog", { name: "Delete work item" });
  await expect(dialog).toBeVisible();
  await dialog.getByRole("button", { name: "Delete", exact: true }).click();
  await expect(page).toHaveURL(/\/projects\/[0-9a-f-]+\/issues$/);
  await expect(page.getByRole("article").filter({ hasText: title })).toHaveCount(0);
});
