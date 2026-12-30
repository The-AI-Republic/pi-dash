// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// First-run setup checklist (self-host guided setup): the pure half.
// The checklist keeps no progress of its own. Each step is "done" when
// the server already holds what it asks for, so a reload, a second tab
// or a resubmit lands on the same answer: the account's workspace, its
// oldest joined project, and that project's default pod (which the
// server creates with the project). setupChecklistApi.ts reads that
// state and runs the reuse-first writes.
import type { Pod, PodList, Project, ProjectList, Workspace, WorkspaceList } from "@open-dash/api-client";

export type SetupStepId = "workspace" | "project" | "pod";

/** Steps in the order the checklist walks them. */
export const SETUP_STEP_ORDER: readonly SetupStepId[] = ["workspace", "project", "pod"];

export type SetupStepStatus = "done" | "current" | "pending";

export interface SetupStep {
  id: SetupStepId;
  status: SetupStepStatus;
}

/** What the server holds for each step; null where nothing qualifies yet. */
export interface SetupSnapshot {
  workspace: Workspace | null;
  project: Project | null;
  pod: Pod | null;
}

export const EMPTY_SETUP_SNAPSHOT: SetupSnapshot = { workspace: null, project: null, pod: null };

/** Workspace roles as the server stores them. Guests cannot add projects. */
const ROLE_MEMBER = 15;

/**
 * The workspace the checklist builds in: one the account can add a
 * project to, highest role first, then by slug so every read picks the
 * same row whatever order the list arrives in.
 */
export function pickSetupWorkspace(rows: WorkspaceList): Workspace | null {
  const eligible = rows.filter((row) => row.role >= ROLE_MEMBER);
  eligible.sort((a, b) => b.role - a.role || a.slug.localeCompare(b.slug));
  return eligible[0] ?? null;
}

/** The project the checklist reuses: the oldest one the account has joined that is not archived. */
export function pickSetupProject(rows: ProjectList): Project | null {
  const eligible = rows.filter((row) => row.archived_at === null && row.member_role !== null);
  eligible.sort((a, b) => a.created_at.localeCompare(b.created_at) || a.id.localeCompare(b.id));
  return eligible[0] ?? null;
}

/** The project's default pod. The checklist only ever reads it; it never creates a pod. */
export function pickDefaultPod(rows: PodList, projectId: string): Pod | null {
  return rows.find((row) => row.is_default && row.project === projectId) ?? null;
}

function isStepSatisfied(id: SetupStepId, snapshot: SetupSnapshot): boolean {
  switch (id) {
    case "workspace":
      return snapshot.workspace !== null;
    case "project":
      return snapshot.project !== null;
    case "pod":
      return snapshot.pod !== null;
  }
}

/** Every step's status: done where the server has it, the first gap current, the rest pending. */
export function deriveSetupSteps(snapshot: SetupSnapshot): SetupStep[] {
  let gapSeen = false;
  return SETUP_STEP_ORDER.map((id) => {
    if (!gapSeen && isStepSatisfied(id, snapshot)) return { id, status: "done" };
    const status: SetupStepStatus = gapSeen ? "pending" : "current";
    gapSeen = true;
    return { id, status };
  });
}

/** The step to resume at, or null once every step is done. */
export function currentSetupStep(snapshot: SetupSnapshot): SetupStepId | null {
  return deriveSetupSteps(snapshot).find((step) => step.status === "current")?.id ?? null;
}

/** Longest project code the checklist proposes; the server stores up to 12. */
export const SETUP_PROJECT_IDENTIFIER_SUGGESTED_LENGTH = 10;
export const SETUP_PROJECT_IDENTIFIER_MAX_LENGTH = 12;
export const SETUP_PROJECT_NAME_MAX_LENGTH = 255;

const PROJECT_IDENTIFIER_PATTERN = /^[\p{Lu}\p{Lo}\p{N}]+$/u;

/** Suggest a project code from its name: letters and digits only, upper case, trimmed to length. */
export function deriveSetupProjectIdentifier(name: string): string {
  return name
    .toUpperCase()
    .replace(/[^\p{L}\p{N}]/gu, "")
    .slice(0, SETUP_PROJECT_IDENTIFIER_SUGGESTED_LENGTH);
}

export function validateSetupProjectName(name: string): string | null {
  if (name.trim() === "") return "Give the project a name.";
  if (name.length > SETUP_PROJECT_NAME_MAX_LENGTH) {
    return `Keep the project name under ${SETUP_PROJECT_NAME_MAX_LENGTH + 1} characters.`;
  }
  return null;
}

export function validateSetupProjectIdentifier(identifier: string): string | null {
  if (identifier === "") return "Give the project a short code.";
  if (identifier.length > SETUP_PROJECT_IDENTIFIER_MAX_LENGTH) {
    return `Use at most ${SETUP_PROJECT_IDENTIFIER_MAX_LENGTH} characters for the code.`;
  }
  if (!PROJECT_IDENTIFIER_PATTERN.test(identifier)) return "Use capital letters and digits only for the code.";
  return null;
}

/** The finished checklist's link to the workspace; the slug is encoded so it stays one same-site path segment. */
export function setupWorkspaceHref(slug: string): string {
  return `/${encodeURIComponent(slug)}/`;
}
