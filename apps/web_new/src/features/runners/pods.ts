// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Pod form rules (NEWFRONT-542, RUN-013/RUN-014/RUN-015). A pod name is
// stored with its project's identifier in front, so every dialog edits the
// bare suffix and lets the server put the prefix back. The update payload
// is the difference between the form and the stored row — an unchanged
// form sends nothing at all.

import { isApiError, type ApiError, type Pod, type PodPatch } from "@open-dash/api-client";

/** Separator the server inserts between the project identifier and the suffix. */
export const POD_NAME_SEPARATOR = "_";

/** Problem texts a name can raise before the server sees it. */
export const POD_NAME_REQUIRED = "Name is required.";
export const POD_PROJECT_REQUIRED = "Pick a project.";

/** Something went wrong, shown as the toast title (parity pins this word). */
export const POD_ERROR_TITLE = "Error!";
export const POD_CREATE_FAILED = "Could not create the pod.";
export const POD_UPDATE_FAILED = "Could not update the pod.";
export const POD_DELETE_FAILED = "Failed to delete pod";

/**
 * The editable fraction of a pod name: everything after `{identifier}_`.
 * A name without the prefix (a project renamed since creation) is shown
 * whole rather than mangled.
 */
export function podNameSuffix(name: string, projectIdentifier: string): string {
  const prefix = `${projectIdentifier}${POD_NAME_SEPARATOR}`;
  return name.startsWith(prefix) ? name.slice(prefix.length) : name;
}

/** The stored name a suffix produces once the server re-prefixes it. */
export function podNameWithPrefix(suffix: string, projectIdentifier: string): string {
  return `${projectIdentifier}${POD_NAME_SEPARATOR}${suffix}`;
}

/** Trimmed name, or the message that blocks submission. */
export function validatePodName(raw: string): { value: string } | { error: string } {
  const value = raw.trim();
  return value === "" ? { error: POD_NAME_REQUIRED } : { value };
}

/** The create-pod body; `description` is omitted when left blank. */
export interface PodDraft {
  projectId: string;
  name: string;
  description: string;
}

export type PodDraftErrors = Partial<Record<"projectId" | "name", string>>;

/** Field messages for a create submission; empty means it may be sent. */
export function validatePodDraft(draft: Pick<PodDraft, "projectId" | "name">): PodDraftErrors {
  const errors: PodDraftErrors = {};
  if (draft.projectId.trim() === "") errors.projectId = POD_PROJECT_REQUIRED;
  const name = validatePodName(draft.name);
  if ("error" in name) errors.name = name.error;
  return errors;
}

/** The stored values an edit dialog starts from. */
export interface PodEditSeed {
  name: string;
  description: string;
  isDefault: boolean;
}

export function seedPodEdit(pod: Pod): PodEditSeed {
  return {
    name: podNameSuffix(pod.name, pod.project_identifier),
    description: pod.description,
    isDefault: pod.is_default,
  };
}

/**
 * The PATCH body for an edited pod, or `null` when nothing changed. Names
 * and descriptions compare trimmed; a blank description is sent as such so
 * the user can clear one.
 */
export function podUpdatePatch(seed: PodEditSeed, draft: PodEditSeed): PodPatch | null {
  const patch: PodPatch = {};
  const name = draft.name.trim();
  if (name !== seed.name.trim()) patch.name = name;
  const description = draft.description.trim();
  if (description !== seed.description.trim()) patch.description = description;
  if (draft.isDefault !== seed.isDefault) patch.is_default = draft.isDefault;
  return Object.keys(patch).length === 0 ? null : patch;
}

/** Why the server refused a pod deletion, in the words a person can act on. */
export const POD_DELETE_GUARDS: Readonly<Record<string, string>> = {
  pod_has_runners: "This pod's runners must be moved or revoked before it can be deleted.",
  pod_has_active_runs: "This pod has active runs. Cancel them or wait for them to finish before deleting it.",
  default_pod_undeletable: "This is the project's default pod. Make another pod the default first.",
};

/**
 * The refusal sentence a server response carried, if any. Pod endpoints
 * answer with `{"error": "..."}`, so the text lives on the body. A failure
 * that never reached a server (`status` 0: offline, timeout, abort) has
 * only a transport message and no refusal to quote.
 */
function serverRefusalText(error: ApiError): string | null {
  const body = error.body;
  if (typeof body === "object" && body !== null && !Array.isArray(body)) {
    const said = (body as Record<string, unknown>)["error"];
    if (typeof said === "string" && said.trim() !== "") return said.trim();
  }
  if (error.status > 0 && error.message.trim() !== "") return error.message.trim();
  return null;
}

/**
 * The guard code a refusal names. The shared client passes a server code
 * through `code` only for some body shapes; pod refusals carry it beside
 * `error`, so read the body as well before giving up.
 */
function refusalCode(error: ApiError): string | null {
  if (Object.hasOwn(POD_DELETE_GUARDS, error.code)) return error.code;
  const body = error.body;
  if (typeof body === "object" && body !== null && !Array.isArray(body)) {
    const code = (body as Record<string, unknown>)["code"];
    if (typeof code === "string" && Object.hasOwn(POD_DELETE_GUARDS, code)) return code;
  }
  return null;
}

/**
 * The sentence to show for a failed pod deletion: the guard that fired
 * when we recognize its code, otherwise whatever the server said, and
 * finally the generic message.
 */
export function podDeleteErrorMessage(error: unknown): string {
  if (isApiError(error)) {
    const code = refusalCode(error);
    if (code !== null) return POD_DELETE_GUARDS[code] as string;
    const said = serverRefusalText(error);
    if (said !== null) return said;
  }
  return POD_DELETE_FAILED;
}

/**
 * The same choice for create and edit failures: a server's refusal when it
 * said one, otherwise the caller's own sentence. A dropped connection has
 * nothing to do with the form, so it keeps the generic message.
 */
export function podWriteErrorMessage(error: unknown, fallback: string): string {
  if (isApiError(error)) {
    const said = serverRefusalText(error);
    if (said !== null) return said;
  }
  return fallback;
}
