// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Shared helpers for the journey specs: read the seeded world, sign in, create
// and open work items. Data names carry a per-run suffix so repeated runs on
// one database never collide.
import { readFileSync } from "node:fs";
import { expect, type Page } from "@playwright/test";

export interface JourneySeed {
  email: string;
  member_name: string;
  workspace_slug: string;
  project_id: string;
  project_identifier: string;
  other_project_identifier: string;
}

export function seed(): JourneySeed {
  const file = process.env["JOURNEY_SEED_FILE"] ?? "";
  if (file === "") throw new Error("JOURNEY_SEED_FILE is not set");
  return JSON.parse(readFileSync(file, "utf8")) as JourneySeed;
}

const RUN = `${Date.now().toString(36)}${Math.floor(Math.random() * 1000)}`;
let counter = 0;

export function unique(label: string): string {
  counter += 1;
  return `${label} ${RUN} ${counter}`;
}

export async function signIn(page: Page): Promise<void> {
  const world = seed();
  const email = process.env["JOURNEY_EMAIL"] ?? world.email;
  const password = process.env["JOURNEY_PASSWORD"];
  if (password === undefined || password === "") throw new Error("JOURNEY_PASSWORD is not set");
  const ws = process.env["JOURNEY_WORKSPACE"] ?? world.workspace_slug;
  await page.goto("/sign-in");
  await expect(page.getByRole("heading", { name: "Sign in to Open Dash" })).toBeVisible();
  await page.getByLabel("Work email").fill(email);
  await page.getByRole("button", { name: "Continue" }).click();
  await expect(page.getByLabel("Password", { exact: true })).toBeVisible();
  await page.getByLabel("Password", { exact: true }).fill(password);
  await page.getByRole("button", { name: "Sign in", exact: true }).click();
  await expect(page).toHaveURL(new RegExp(`/${ws}(?:/|$)`), { timeout: 30_000 });
}

export async function gotoProject(page: Page, section = "issues"): Promise<void> {
  const world = seed();
  const ws = process.env["JOURNEY_WORKSPACE"] ?? world.workspace_slug;
  const projectId = process.env["JOURNEY_PROJECT_ID"] ?? world.project_id;
  await page.goto(`/${ws}/projects/${projectId}/${section}`);
}

export async function openIssue(page: Page, key: string): Promise<void> {
  const world = seed();
  const ws = process.env["JOURNEY_WORKSPACE"] ?? world.workspace_slug;
  await page.goto(`/${ws}/browse/${key}`);
  await expect(page.getByTestId("issue-detail-root")).toBeVisible();
}

export async function createIssueViaUi(page: Page, title: string): Promise<string> {
  await gotoProject(page, "issues");
  const add = page.getByRole("button", { name: "Add work item" }).first();
  await expect(add).toBeVisible();
  await add.click();
  const dialog = page.getByRole("dialog", { name: "Create new work item" });
  await expect(dialog).toBeVisible();
  await dialog.getByPlaceholder("Title").fill(title);
  await dialog.getByRole("button", { name: "Save", exact: true }).click();
  await expect(dialog).toBeHidden();
  const row = page.getByRole("article").filter({ hasText: title }).first();
  await expect(row).toBeVisible();
  const anchor = row.locator('a[data-row-anchor="true"]');
  // The optimistic row shows "<title>, saving" until the server assigns the
  // identifier; wait for the saved row before reading its key.
  await expect(anchor).not.toHaveAttribute("aria-label", /, saving$/);
  const key = await anchor.getAttribute("aria-label");
  if (key === null || key.trim() === "") throw new Error(`no identifier for ${title}`);
  return key.trim();
}
