// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// First-run setup checklist: server reads and reuse-first writes.
//
// Every write re-reads the server before it creates anything and
// re-reads again when the create fails, so the checklist converges on
// one workspace and one project however often it is submitted:
//   - a double submit in one page shares the in-flight write;
//   - a reload, a second tab or a resubmit finds the row the first
//     submit made and reuses it;
//   - a create whose answer was lost (it landed, the reply did not)
//     shows up on the follow-up read and is reused, not retried.
// The default pod is never written: the server makes it with the
// project, and the checklist only reads it.
import {
  checkInstanceWorkspaceSlug,
  createInstanceWorkspace,
  createProject,
  isApiError,
  listPods,
  listProjects,
  listWorkspaces,
  type ApiClient,
  type InstanceWorkspaceCreateInput,
  type Project,
  type Workspace,
} from "@open-dash/api-client";
import { mutationOptions, queryOptions, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type { QueryClient } from "@tanstack/react-query";

import { getAppClient } from "../../core/api/client.js";
import { notifyError } from "../../shared/shell/index.js";
import { adminKeys } from "./queries.js";
import {
  EMPTY_SETUP_SNAPSHOT,
  pickDefaultPod,
  pickSetupProject,
  pickSetupWorkspace,
  type SetupSnapshot,
} from "./setupChecklist.js";
import { isRestrictedWorkspaceSlug, WorkspaceSlugProbeError, WorkspaceSlugTakenError } from "./workspaceCreate.js";

export const setupChecklistKeys = {
  snapshot: ["admin", "setup", "snapshot"],
} as const;

export const SETUP_WORKSPACE_FAILED_TITLE = "Workspace not created";
export const SETUP_WORKSPACE_FAILED_MESSAGE = "Nothing changed on the server that the checklist can see. Try again.";
export const SETUP_PROJECT_FAILED_TITLE = "Project not created";
export const SETUP_PROJECT_FAILED_MESSAGE = "Nothing changed on the server that the checklist can see. Try again.";
export const SETUP_PROBE_FAILED_MESSAGE = "The workspace address could not be checked. Nothing was created. Try again.";

/**
 * Where the checklist sends an admin with no app session: the sign-in
 * entry (/), which keeps `next_path` and comes back here afterwards.
 */
export const SETUP_APP_SIGN_IN_HREF = "/?next_path=%2Fgod-mode%2Fsetup%2F";

/**
 * The checklist's reads and writes are the app's own workspace, project
 * and pod endpoints, which take the app session. God Mode sign-in sets
 * only the admin session, so an admin who came straight from God Mode
 * gets a 401 here until they also sign in to the app.
 */
export class SetupAppSessionMissingError extends Error {
  constructor(options?: { cause?: unknown }) {
    super("The checklist needs an app session; God Mode sign-in alone is not enough.", options);
    this.name = "SetupAppSessionMissingError";
  }
}

function isUnauthorized(error: unknown): boolean {
  return isApiError(error) && error.status === 401;
}

/** Read what the server already holds for each step, stopping at the first gap. */
export async function readSetupSnapshot(client: ApiClient): Promise<SetupSnapshot> {
  let workspaces: Awaited<ReturnType<typeof listWorkspaces>>;
  try {
    workspaces = await listWorkspaces(client);
  } catch (error) {
    if (isUnauthorized(error)) throw new SetupAppSessionMissingError({ cause: error });
    throw error;
  }
  const workspace = pickSetupWorkspace(workspaces);
  if (workspace === null) return EMPTY_SETUP_SNAPSHOT;
  const project = pickSetupProject(await listProjects(client, workspace.slug));
  if (project === null) return { workspace, project: null, pod: null };
  const pod = pickDefaultPod(await listPods(client, { projectId: project.id }), project.id);
  return { workspace, project, pod };
}

export interface EnsureOutcome<T> {
  row: T;
  /** False when an existing row was reused and nothing was written. */
  created: boolean;
}

const inFlight = new Map<string, Promise<unknown>>();

/** Share one in-flight write per key, so a double submit sends one request. */
function singleFlight<T>(key: string, run: () => Promise<T>): Promise<T> {
  const pending = inFlight.get(key);
  if (pending !== undefined) return pending as Promise<T>;
  const started = run().finally(() => inFlight.delete(key));
  inFlight.set(key, started);
  return started;
}

/** Test seam: forget in-flight writes, as a page reload does. */
export function resetSetupSingleFlight(): void {
  inFlight.clear();
}

async function readWorkspace(client: ApiClient): Promise<Workspace | null> {
  return pickSetupWorkspace(await listWorkspaces(client));
}

async function readProject(client: ApiClient, slug: string): Promise<Project | null> {
  return pickSetupProject(await listProjects(client, slug));
}

/**
 * The read after a failed create. When that read fails too, the create's
 * own error is the one worth reporting, so a failed re-read counts as
 * "nothing landed".
 */
async function rereadAfterFailedCreate<T>(read: () => Promise<T | null>): Promise<T | null> {
  try {
    return await read();
  } catch {
    return null;
  }
}

/** Reuse the account's workspace when it has one; create it otherwise. */
export function ensureSetupWorkspace(
  client: ApiClient,
  input: InstanceWorkspaceCreateInput
): Promise<EnsureOutcome<Workspace>> {
  return singleFlight("workspace", async () => {
    const existing = await readWorkspace(client);
    if (existing !== null) return { row: existing, created: false };
    let available: boolean;
    try {
      available = (await checkInstanceWorkspaceSlug(client, input.slug)).status;
    } catch {
      throw new WorkspaceSlugProbeError(input.slug);
    }
    if (!available || isRestrictedWorkspaceSlug(input.slug)) throw new WorkspaceSlugTakenError(input.slug);
    try {
      await createInstanceWorkspace(client, input);
    } catch (error) {
      const landed = await rereadAfterFailedCreate(() => readWorkspace(client));
      if (landed !== null) return { row: landed, created: false };
      // Another account took the slug between the probe and the create.
      if (isApiError(error) && error.status === 409) throw new WorkspaceSlugTakenError(input.slug);
      throw error;
    }
    const created = await readWorkspace(client);
    if (created === null) throw new Error("The new workspace is not visible to this account.");
    return { row: created, created: true };
  });
}

export interface SetupProjectInput {
  name: string;
  identifier: string;
}

/** Reuse the workspace's project when it has one; create it otherwise. */
export function ensureSetupProject(
  client: ApiClient,
  slug: string,
  input: SetupProjectInput
): Promise<EnsureOutcome<Project>> {
  return singleFlight(`project:${slug}`, async () => {
    const existing = await readProject(client, slug);
    if (existing !== null) return { row: existing, created: false };
    try {
      await createProject(client, slug, { name: input.name, identifier: input.identifier });
    } catch (error) {
      const landed = await rereadAfterFailedCreate(() => readProject(client, slug));
      if (landed !== null) return { row: landed, created: false };
      throw error;
    }
    const created = await readProject(client, slug);
    if (created === null) throw new Error("The new project is not visible to this account.");
    return { row: created, created: true };
  });
}

export function setupSnapshotQueryOptions(client: ApiClient) {
  return queryOptions({
    queryKey: setupChecklistKeys.snapshot,
    queryFn: () => readSetupSnapshot(client),
    retry: false,
    refetchOnWindowFocus: true,
  });
}

/** The checklist's server state; refetches on focus so another tab's work shows up. */
export function useSetupSnapshot() {
  return useQuery(setupSnapshotQueryOptions(getAppClient()));
}

async function refreshAfterWrite(queryClient: QueryClient): Promise<void> {
  await Promise.all([
    queryClient.invalidateQueries({ queryKey: setupChecklistKeys.snapshot }),
    queryClient.invalidateQueries({ queryKey: adminKeys.workspaces }),
    queryClient.invalidateQueries({ queryKey: adminKeys.bootstrap }),
  ]);
}

export function ensureSetupWorkspaceMutationOptions(client: ApiClient, queryClient: QueryClient) {
  return mutationOptions({
    mutationFn: (input: InstanceWorkspaceCreateInput) => ensureSetupWorkspace(client, input),
    onError: (error: unknown) => {
      if (error instanceof WorkspaceSlugTakenError) return;
      notifyError(
        SETUP_WORKSPACE_FAILED_TITLE,
        error instanceof WorkspaceSlugProbeError ? SETUP_PROBE_FAILED_MESSAGE : SETUP_WORKSPACE_FAILED_MESSAGE
      );
    },
    onSettled: () => refreshAfterWrite(queryClient),
  });
}

export function useEnsureSetupWorkspace() {
  return useMutation(ensureSetupWorkspaceMutationOptions(getAppClient(), useQueryClient()));
}

export function ensureSetupProjectMutationOptions(client: ApiClient, queryClient: QueryClient) {
  return mutationOptions({
    mutationFn: ({ slug, input }: { slug: string; input: SetupProjectInput }) =>
      ensureSetupProject(client, slug, input),
    onError: () => notifyError(SETUP_PROJECT_FAILED_TITLE, SETUP_PROJECT_FAILED_MESSAGE),
    onSettled: () => refreshAfterWrite(queryClient),
  });
}

export function useEnsureSetupProject() {
  return useMutation(ensureSetupProjectMutationOptions(getAppClient(), useQueryClient()));
}
